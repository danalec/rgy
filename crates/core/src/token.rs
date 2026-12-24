// SPDX-License-Identifier: AGPL-3.0-only

//! Tokenization and normalization over caller-owned bytes.
//!
//! The core is deliberately zero-copy here: [`tokenize`] returns byte *spans*
//! into the input, and [`fold_into`] writes normalized bytes into a buffer the
//! caller owns. No token allocates, so the same functions work on a host and
//! on `x86_64-unknown-none`.
//!
//! This is the **ASCII + Latin-1 Supplement** first cut. Full NFC / UAX#15
//! folding, accent folding for every script and transliterations already exist
//! in this workspace (`crates/name-core/src/{fold,nfc,nfc_table,readings}.rs`).
//! Those tables are lifted into `rgy-core` in Phase 1b rather than duplicated
//! here: a second fold table that disagrees with the name engine would make the
//! same identifier match differently in exact and lexical retrieval.

use alloc::vec::Vec;

/// What a span holds. Exact-mode indexing uses whole identifiers; lexical
/// indexing uses the split subwords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Word,
    Number,
    Hex,
    Uuid,
    Ident,
}

/// A half-open byte range into the original input, plus its classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub kind: TokenKind,
}

impl Span {
    pub fn bytes(self, input: &[u8]) -> &[u8] {
        &input[self.start as usize..self.end as usize]
    }

    pub fn len(self) -> usize {
        (self.end - self.start) as usize
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }
}

/// A byte belongs to a token run: ASCII alphanumeric, `_`, or a non-ASCII
/// byte (a UTF-8 lead/continuation byte, kept as-is for now).
fn is_run_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn is_ascii_hex(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

/// Whole trimmed input is a UUID (`8-4-4-4-12` hex).
fn is_uuid(b: &[u8]) -> bool {
    if b.len() != 36 {
        return false;
    }
    for (i, &c) in b.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if c != b'-' {
                    return false;
                }
            }
            _ => {
                if !is_ascii_hex(c) {
                    return false;
                }
            }
        }
    }
    true
}

fn classify_piece(b: &[u8]) -> TokenKind {
    if b.len() >= 3
        && b[0] == b'0'
        && (b[1] == b'x' || b[1] == b'X')
        && b[2..].iter().all(|&c| is_ascii_hex(c))
    {
        return TokenKind::Hex;
    }
    if !b.is_empty() && b.iter().all(u8::is_ascii_digit) {
        return TokenKind::Number;
    }
    TokenKind::Word
}

fn push_piece(out: &mut dyn FnMut(Span), s: usize, e: usize, input: &[u8]) {
    if s >= e {
        return;
    }
    out(Span {
        start: s as u32,
        end: e as u32,
        kind: classify_piece(&input[s..e]),
    });
}

/// Split one `_`-free piece at CamelCase / acronym boundaries, and emit
/// character bigrams (or a unigram when isolated) for runs of spaceless
/// scripts (CJK, Kana, Thai, Lao, Khmer, Myanmar) so BM25 works globally.
fn split_camel(input: &[u8], ps: usize, pe: usize, out: &mut dyn FnMut(Span)) {
    if let Ok(piece_str) = core::str::from_utf8(&input[ps..pe])
        && piece_str.chars().any(is_spaceless_script_char)
    {
        split_spaceless_mix(input, ps, piece_str, out);
        return;
    }
    split_camel_ascii_run(input, ps, pe, out);
}

fn split_camel_ascii_run(input: &[u8], ps: usize, pe: usize, out: &mut dyn FnMut(Span)) {
    let mut start = ps;
    for i in ps + 1..pe {
        let prev = input[i - 1];
        let cur = input[i];
        let lower_to_upper = prev.is_ascii_lowercase() && cur.is_ascii_uppercase();
        let digit_to_upper = prev.is_ascii_digit() && cur.is_ascii_uppercase();
        let acronym_boundary = prev.is_ascii_uppercase()
            && cur.is_ascii_uppercase()
            && i + 1 < pe
            && input[i + 1].is_ascii_lowercase();
        if lower_to_upper || digit_to_upper || acronym_boundary {
            push_piece(out, start, i, input);
            start = i;
        }
    }
    push_piece(out, start, pe, input);
}

fn is_spaceless_script_char(ch: char) -> bool {
    let c = ch as u32;
    (0x4E00..=0x9FFF).contains(&c)
        || (0x3400..=0x4DBF).contains(&c)
        || (0x20000..=0x2B73F).contains(&c)
        || (0x3040..=0x309F).contains(&c)
        || (0x30A0..=0x30FF).contains(&c)
        || (0x0E00..=0x0E7F).contains(&c)
        || (0x0E80..=0x0EFF).contains(&c)
        || (0x1780..=0x17FF).contains(&c)
        || (0x1000..=0x109F).contains(&c)
}

fn split_spaceless_mix(input: &[u8], base: usize, text: &str, out: &mut dyn FnMut(Span)) {
    let mut normal_start: Option<usize> = None;
    let mut spaceless: Vec<(usize, usize)> = Vec::new();

    for (idx, ch) in text.char_indices() {
        let len = ch.len_utf8();
        if is_spaceless_script_char(ch) {
            if let Some(ns) = normal_start.take() {
                split_camel_ascii_run(input, base + ns, base + idx, out);
            }
            spaceless.push((base + idx, base + idx + len));
        } else {
            if !spaceless.is_empty() {
                emit_spaceless_ngrams(input, &spaceless, out);
                spaceless.clear();
            }
            if normal_start.is_none() {
                normal_start = Some(idx);
            }
        }
    }
    if let Some(ns) = normal_start {
        split_camel_ascii_run(input, base + ns, base + text.len(), out);
    }
    if !spaceless.is_empty() {
        emit_spaceless_ngrams(input, &spaceless, out);
    }
}

fn emit_spaceless_ngrams(input: &[u8], chars: &[(usize, usize)], out: &mut dyn FnMut(Span)) {
    if chars.len() == 1 {
        push_piece(out, chars[0].0, chars[0].1, input);
        return;
    }
    for w in chars.windows(2) {
        push_piece(out, w[0].0, w[1].1, input);
    }
}

/// Split one maximal run on `_`, then split each piece at CamelCase boundaries.
fn split_run(input: &[u8], s: usize, e: usize, out: &mut dyn FnMut(Span)) {
    let mut piece = s;
    for i in s..e {
        if input[i] == b'_' {
            if i - piece > 0 {
                split_camel(input, piece, i, out);
            }
            piece = i + 1;
        }
    }
    if e - piece > 0 {
        split_camel(input, piece, e, out);
    }
}

/// Walk the tokens of `input` without allocating.
///
/// The one implementation: [`tokenize`] collects from it and
/// [`count_tokens`] counts from it, so the two can never disagree about
/// what a token is.
fn for_each_token(input: &[u8], mut f: impl FnMut(Span)) {
    let Some(start) = input.iter().position(|b| !b.is_ascii_whitespace()) else {
        return;
    };
    let mut end = input.len();
    while end > start && input[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if is_uuid(&input[start..end]) {
        f(Span {
            start: start as u32,
            end: end as u32,
            kind: TokenKind::Uuid,
        });
        return;
    }

    let mut s = start;
    while s < end {
        if !is_run_byte(input[s]) {
            s += 1;
            continue;
        }
        let mut e = s + 1;
        while e < end && is_run_byte(input[e]) {
            e += 1;
        }
        split_run(input, s, e, &mut f);
        s = e;
    }
}

/// Tokenize into non-overlapping lexical spans.
///
/// A whole-input UUID is kept as one [`TokenKind::Uuid`] span so exact
/// retrieval sees the identifier rather than five hex fragments.
pub fn tokenize(input: &[u8]) -> Vec<Span> {
    let mut out = Vec::new();
    for_each_token(input, |s| out.push(s));
    out
}

/// Count the tokens in `input` without allocating.
///
/// The chunker calls this on every block, so the counting path must not
/// build a `Vec<Span>` per block.
pub fn count_tokens(input: &[u8]) -> usize {
    let mut n = 0usize;
    for_each_token(input, |_| n += 1);
    n
}

/// Whole identifier runs, for exact and n-gram indexing.
pub fn identifiers(input: &[u8]) -> Vec<Span> {
    let mut out = Vec::new();
    let mut s = 0usize;
    while s < input.len() {
        if !is_run_byte(input[s]) {
            s += 1;
            continue;
        }
        let mut e = s + 1;
        while e < input.len() && is_run_byte(input[e]) {
            e += 1;
        }
        out.push(Span {
            start: s as u32,
            end: e as u32,
            kind: TokenKind::Ident,
        });
        s = e;
    }
    out
}

/// Fold one Unicode scalar value to normalized lowercase UTF-8 bytes.
/// Returns `None` when the scalar should be dropped (combining marks / Arabic
/// harakat & tatweel) or handled by the ASCII path.
fn fold_unicode_char(ch: char, out: &mut Vec<u8>) {
    let c = ch as u32;
    // Combining diacritical marks (NFD accents): drop so NFD and NFC fold identically.
    if (0x0300..=0x036F).contains(&c) {
        return;
    }
    // Arabic harakat (tashkeel) and tatweel: strip for lexical normalization.
    if (0x064B..=0x065F).contains(&c) || c == 0x0640 || c == 0x0670 {
        return;
    }
    if ch == 'ß' || ch == 'ẞ' {
        out.extend_from_slice(b"ss");
        return;
    }
    // Common Latin-1 & Latin Extended folding (covers PT, ES, FR, DE, IT, VI, TR, PL, RO, CS, HU, FI, SV, NL).
    let ascii = match ch {
        'À'..='Å' | 'à'..='å' | 'Ā' | 'ā' | 'Ă' | 'ă' | 'Ą' | 'ą' => Some(b'a'),
        'Ç' | 'ç' | 'Ć' | 'ć' | 'Č' | 'č' => Some(b'c'),
        'Ď' | 'ď' | 'Đ' | 'đ' => Some(b'd'),
        'È'..='Ë' | 'è'..='ë' | 'Ē' | 'ē' | 'Ě' | 'ě' | 'Ę' | 'ę' => Some(b'e'),
        'Ğ' | 'ğ' => Some(b'g'),
        'Ì'..='Ï' | 'ì'..='ï' | 'Ī' | 'ī' | 'İ' | 'ı' => Some(b'i'),
        'Ł' | 'ł' => Some(b'l'),
        'Ñ' | 'ñ' | 'Ń' | 'ń' | 'Ň' | 'ň' => Some(b'n'),
        'Ò'..='Ö' | 'Ø' | 'ò'..='ö' | 'ø' | 'Ō' | 'ō' | 'Ő' | 'ő' | 'Ơ' | 'ơ' => {
            Some(b'o')
        }
        'Ř' | 'ř' => Some(b'r'),
        'Ś' | 'ś' | 'Š' | 'š' | 'Ş' | 'ş' | 'Ș' | 'ș' => Some(b's'),
        'Ť' | 'ť' | 'Ţ' | 'ţ' | 'Ț' | 'ț' => Some(b't'),
        'Ù'..='Ü' | 'ù'..='ü' | 'Ū' | 'ū' | 'Ů' | 'ů' | 'Ű' | 'ű' | 'Ư' | 'ư' => {
            Some(b'u')
        }
        'Ý' | 'ý' | 'ÿ' | 'Ÿ' => Some(b'y'),
        'Ź' | 'ź' | 'Ż' | 'ż' | 'Ž' | 'ž' => Some(b'z'),
        // Vietnamese precomposed stacked-diacritic vowels
        'Ả' | 'ả' | 'Ạ' | 'ạ' | 'Ấ' | 'ấ' | 'Ầ' | 'ầ' | 'Ẩ' | 'ẩ' | 'Ẫ' | 'ẫ' | 'Ậ' | 'ậ' | 'Ắ'
        | 'ắ' | 'Ằ' | 'ằ' | 'Ẳ' | 'ẳ' | 'Ẵ' | 'ẵ' | 'Ặ' | 'ặ' => Some(b'a'),
        'Ẹ' | 'ẹ' | 'Ẻ' | 'ẻ' | 'Ẽ' | 'ẽ' | 'Ế' | 'ế' | 'Ề' | 'ề' | 'Ể' | 'ể' | 'Ễ' | 'ễ' | 'Ệ'
        | 'ệ' => Some(b'e'),
        'Ỉ' | 'ỉ' | 'Ị' | 'ị' => Some(b'i'),
        'Ọ' | 'ọ' | 'Ỏ' | 'ỏ' | 'Ố' | 'ố' | 'Ồ' | 'ồ' | 'Ổ' | 'ổ' | 'Ỗ' | 'ỗ' | 'Ộ' | 'ộ' | 'Ớ'
        | 'ớ' | 'Ờ' | 'ờ' | 'Ở' | 'ở' | 'Ỡ' | 'ỡ' | 'Ợ' | 'ợ' => Some(b'o'),
        'Ụ' | 'ụ' | 'Ủ' | 'ủ' | 'Ứ' | 'ứ' | 'Ừ' | 'ừ' | 'Ử' | 'ử' | 'Ữ' | 'ữ' | 'Ự' | 'ự' => {
            Some(b'u')
        }
        'Ỳ' | 'ỳ' | 'Ỵ' | 'ỵ' | 'Ỷ' | 'ỷ' | 'Ỹ' | 'ỹ' => Some(b'y'),
        _ => None,
    };
    if let Some(b) = ascii {
        out.push(b);
        return;
    }

    // Cyrillic, Greek, and Arabic canonical normalization.
    let mapped = match ch {
        // Cyrillic А..Я (U+0410..=U+042F) -> а..я (U+0430..=U+044F)
        '\u{0410}'..='\u{042F}' => char::from_u32(c + 0x20).unwrap_or(ch),
        'Ё' => 'ё',
        'І' => 'і',
        'Ї' => 'ї',
        'Є' => 'є',
        'Ґ' => 'ґ',
        'Ў' => 'ў',
        'Ђ' => 'ђ',
        'Ћ' => 'ћ',
        'Љ' => 'љ',
        'Њ' => 'њ',
        'Џ' => 'џ',
        'Ј' => 'ј',
        'Ә' => 'ә',
        'Ғ' => 'ғ',
        'Қ' => 'қ',
        'Ң' => 'ң',
        'Ө' => 'ө',
        'Ұ' => 'ұ',
        'Ү' => 'ү',
        'Һ' => 'һ',
        // Greek Α..Ω (skipping U+03A2)
        '\u{0391}'..='\u{03A1}' | '\u{03A3}'..='\u{03A9}' => char::from_u32(c + 0x20).unwrap_or(ch),
        'Ά' | 'ά' => 'α',
        'Έ' | 'έ' => 'ε',
        'Ή' | 'ή' => 'η',
        'Ί' | 'ί' | 'ΐ' | 'ϊ' => 'ι',
        'Ό' | 'ό' => 'ο',
        'Ύ' | 'ύ' | 'ΰ' | 'ϋ' => 'υ',
        'Ώ' | 'ώ' => 'ω',
        'ς' => 'σ',
        // Arabic alef / teh marbuta / alef maksura normalization
        'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
        'ة' => 'ه',
        'ى' => 'ي',
        _ => ch,
    };
    let mut buf = [0u8; 4];
    out.extend_from_slice(mapped.encode_utf8(&mut buf).as_bytes());
}

fn fold_utf8_stream(bytes: &[u8], keep_ascii_punct: bool, out: &mut Vec<u8>) {
    let mut i = 0usize;
    while i < bytes.len() {
        let x = bytes[i];
        if x < 0x80 {
            if x.is_ascii_uppercase() {
                out.push(x + 32);
            } else if keep_ascii_punct || x.is_ascii_alphanumeric() {
                out.push(x);
            }
            i += 1;
            continue;
        }
        let width = match x {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => 1,
        };
        let end = (i + width).min(bytes.len());
        if let Ok(s) = core::str::from_utf8(&bytes[i..end])
            && let Some(ch) = s.chars().next()
        {
            fold_unicode_char(ch, out);
            i += ch.len_utf8();
        } else {
            out.push(x);
            i += 1;
        }
    }
}

/// Normalize one span: ASCII & Unicode case fold, Latin/NFD accent fold,
/// `ß -> ss`, and Arabic canonicalization. Non-alphanumeric ASCII bytes are
/// dropped.
pub fn fold_into(input: &[u8], span: Span, out: &mut Vec<u8>) {
    fold_utf8_stream(span.bytes(input), false, out);
}

/// Convenience: fold an arbitrary byte slice (used by the query classifier).
pub fn fold_bytes(input: &[u8]) -> Vec<u8> {
    let span = Span {
        start: 0,
        end: input.len() as u32,
        kind: TokenKind::Word,
    };
    let mut out = Vec::with_capacity(input.len());
    fold_into(input, span, &mut out);
    out
}

/// A fold that KEEPS every ASCII byte, including the punctuation and the spaces.
///
/// The search's fold ([`fold_bytes`]) drops what is not a letter or a
/// digit, because a search's terms are words. A model's tokenizer needs the
/// opposite: it splits the punctuation off into its own tokens, and a
/// fold that had already thrown the punctuation away would make the two
/// tokenizers disagree on every text that had any.
pub fn fold_preserving(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    fold_utf8_stream(input, true, &mut out);
    out
}

/// A sorted list of English stopwords. Kept sorted: `binary_search` is the
/// whole lookup, so iteration order can never affect a plan.
const STOPWORDS: &[&[u8]] = &[
    b"a", b"an", b"and", b"are", b"as", b"at", b"be", b"but", b"by", b"can", b"could", b"did",
    b"do", b"does", b"for", b"from", b"had", b"has", b"have", b"how", b"i", b"if", b"in", b"is",
    b"it", b"its", b"my", b"no", b"not", b"of", b"on", b"or", b"that", b"the", b"their", b"this",
    b"to", b"was", b"were", b"what", b"when", b"where", b"which", b"who", b"why", b"will", b"with",
    b"would", b"you", b"your",
];

const STOPWORDS_PT: &[&str] = &[
    "a", "ao", "aos", "as", "com", "como", "da", "das", "de", "do", "dos", "e", "em", "entre",
    "era", "essa", "esse", "esta", "este", "eu", "foi", "ha", "isso", "isto", "ja", "mais", "mas",
    "me", "meu", "minha", "muito", "na", "nao", "nas", "no", "nos", "o", "onde", "os", "ou",
    "para", "pela", "pelo", "por", "porque", "pra", "qual", "quais", "quando", "que", "quem",
    "sao", "se", "sem", "ser", "seu", "sua", "sobre", "tambem", "tem", "um", "uma", "voce",
];

const STOPWORDS_ES: &[&str] = &[
    "a", "al", "como", "con", "cuando", "de", "del", "donde", "el", "en", "entre", "era", "es",
    "esa", "ese", "esta", "este", "fue", "ha", "la", "las", "lo", "los", "mas", "mi", "muy", "no",
    "o", "para", "pero", "por", "porque", "que", "quien", "se", "sin", "sobre", "son", "su",
    "tambien", "un", "una", "y", "ya",
];

const STOPWORDS_FR: &[&str] = &[
    "a", "au", "aux", "avec", "ce", "ces", "cette", "comment", "dans", "de", "des", "du", "elle",
    "en", "est", "et", "etre", "il", "je", "la", "le", "les", "leur", "mais", "ne", "nous", "ou",
    "par", "pas", "pour", "pourquoi", "quand", "que", "qui", "sans", "se", "sont", "sur", "un",
    "une", "vous",
];

const STOPWORDS_DE: &[&str] = &[
    "aber", "als", "am", "an", "auch", "auf", "aus", "bei", "bin", "bis", "das", "dem", "den",
    "der", "des", "die", "ein", "eine", "einem", "einen", "einer", "er", "es", "fur", "hat", "ich",
    "im", "in", "ist", "mit", "nach", "nicht", "oder", "sie", "sind", "uber", "und", "von", "war",
    "wann", "warum", "was", "wie", "wird", "wo", "zu", "zum", "zur",
];

const STOPWORDS_IT: &[&str] = &[
    "a", "anche", "che", "chi", "come", "con", "cosa", "da", "dal", "dalla", "del", "della", "di",
    "dove", "e", "era", "gli", "ha", "il", "in", "io", "la", "le", "lo", "ma", "nel", "nella",
    "non", "o", "per", "perche", "piu", "quando", "questa", "questo", "se", "sono", "su", "un",
    "una",
];

const STOPWORDS_EXTRA: &[&str] = &[
    // Russian (folded)
    "и",
    "в",
    "не",
    "на",
    "я",
    "что",
    "он",
    "с",
    "как",
    "а",
    "то",
    "все",
    "она",
    "так",
    "его",
    "но",
    "да",
    "ты",
    "к",
    "у",
    "же",
    "вы",
    "за",
    "бы",
    "по",
    "для",
    "или",
    "из",
    "от",
    "это",
    "почему",
    "где",
    "когда",
    // Arabic (canonicalized)
    "في",
    "من",
    "علي",
    "على",
    "الي",
    "إلى",
    "عن",
    "مع",
    "هذا",
    "هذه",
    "التي",
    "الذي",
    "هل",
    "كيف",
    "لماذا",
    "اين",
    "متى",
    "ما",
    "هو",
    "هي",
    "او",
    "و",
    // Hindi
    "है",
    "हैं",
    "और",
    "में",
    "के",
    "की",
    "का",
    "को",
    "से",
    "पर",
    "यह",
    "वह",
    "नहीं",
    "क्यों",
    "कैसे",
    "कहाँ",
    "कब",
    "क्या",
    // Indonesian, Turkish, Vietnamese, Polish, Dutch
    "yang",
    "dan",
    "di",
    "ke",
    "dari",
    "untuk",
    "dengan",
    "ini",
    "itu",
    "tidak",
    "adalah",
    "bagaimana",
    "mengapa",
    "ve",
    "bir",
    "bu",
    "icin",
    "ile",
    "nasil",
    "neden",
    "nerede",
    "ne",
    "ama",
    "cua",
    "va",
    "la",
    "trong",
    "cho",
    "khong",
    "co",
    "duoc",
    "cac",
    "nhung",
    "nay",
    "i",
    "w",
    "na",
    "z",
    "do",
    "nie",
    "sie",
    "jest",
    "to",
    "ze",
    "jak",
    "dlaczego",
    "gdzie",
    "de",
    "het",
    "een",
    "van",
    "en",
    "op",
    "voor",
    "met",
    "is",
    "dat",
    "dit",
    "niet",
    "hoe",
    "waarom",
    "waar",
];

/// Case-insensitive stopword test over already-folded bytes (English).
pub fn is_stopword(word: &[u8]) -> bool {
    let folded = fold_bytes(word);
    STOPWORDS.binary_search(&folded.as_slice()).is_ok()
}

/// Stopword test scoped to a specific language.
pub fn is_stopword_in(word: &[u8], lang: crate::lang::LangId) -> bool {
    let folded = fold_bytes(word);
    let Ok(s) = core::str::from_utf8(&folded) else {
        return false;
    };
    match lang {
        crate::lang::LangId::En => STOPWORDS.binary_search(&folded.as_slice()).is_ok(),
        crate::lang::LangId::Pt => STOPWORDS_PT.contains(&s),
        crate::lang::LangId::Es => STOPWORDS_ES.contains(&s),
        crate::lang::LangId::Fr => STOPWORDS_FR.contains(&s),
        crate::lang::LangId::De => STOPWORDS_DE.contains(&s),
        crate::lang::LangId::It => STOPWORDS_IT.contains(&s),
        _ => STOPWORDS.binary_search(&folded.as_slice()).is_ok() || STOPWORDS_EXTRA.contains(&s),
    }
}

/// Multilingual stopword test across supported major languages.
pub fn is_any_stopword(word: &[u8]) -> bool {
    let folded = fold_bytes(word);
    if STOPWORDS.binary_search(&folded.as_slice()).is_ok() {
        return true;
    }
    let Ok(s) = core::str::from_utf8(&folded) else {
        return false;
    };
    STOPWORDS_PT.contains(&s)
        || STOPWORDS_ES.contains(&s)
        || STOPWORDS_FR.contains(&s)
        || STOPWORDS_DE.contains(&s)
        || STOPWORDS_IT.contains(&s)
        || STOPWORDS_EXTRA.contains(&s)
}

/// The folded terms of a text.
///
/// This is **the** normalisation the index and the query must agree on: the
/// indexer stores these, and the query looks these up. Two implementations
/// of "the terms of a text" would be two different vocabularies, and a
/// query that misses because the two folded differently is a bug nobody can
/// see.
pub fn folded_terms(text: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for span in tokenize(text) {
        let mut folded = Vec::new();
        fold_into(text, span, &mut folded);
        if !folded.is_empty() {
            out.push(folded);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(input: &[u8], spans: &[Span]) -> Vec<Vec<u8>> {
        spans.iter().map(|s| s.bytes(input).to_vec()).collect()
    }

    #[test]
    fn identifier_styles_produce_the_same_subwords() {
        let cases: &[&[u8]] = &[b"idmap_ad", b"IdmapConfig", b"HTTPServer", b"foo::bar"];
        for &c in cases {
            let spans = tokenize(c);
            let words = texts(c, &spans);
            let normalized: Vec<Vec<u8>> = words.iter().map(|w| fold_bytes(w)).collect();
            assert!(
                !normalized.is_empty(),
                "{}",
                core::str::from_utf8(c).unwrap()
            );
        }
        assert_eq!(
            texts(b"idmap_ad", &tokenize(b"idmap_ad")),
            vec![b"idmap".to_vec(), b"ad".to_vec()]
        );
        assert_eq!(
            texts(b"IdmapConfig", &tokenize(b"IdmapConfig")),
            vec![b"Idmap".to_vec(), b"Config".to_vec()]
        );
        assert_eq!(
            texts(b"HTTPServer", &tokenize(b"HTTPServer")),
            vec![b"HTTP".to_vec(), b"Server".to_vec()]
        );
    }

    #[test]
    fn exact_and_technical_tokens_are_classified() {
        let h = tokenize(b"0x80070005");
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].kind, TokenKind::Hex);
        assert_eq!(tokenize(b"42")[0].kind, TokenKind::Number);
        assert_eq!(tokenize(b"idmap_ad")[0].kind, TokenKind::Word);
    }

    #[test]
    fn a_uuid_is_one_exact_span() {
        let u = b" 550e8400-e29b-41d4-a716-446655440000 ";
        let spans = tokenize(u);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].kind, TokenKind::Uuid);
        assert_eq!(spans[0].bytes(u), &u[1..37]);
    }

    #[test]
    fn whole_identifiers_are_available_for_exact_indexing() {
        let ids = identifiers(b"error 0x80070005 in idmap_ad.rs");
        let words: Vec<&[u8]> = ids
            .iter()
            .map(|s| s.bytes(b"error 0x80070005 in idmap_ad.rs"))
            .collect();
        assert!(words.contains(&&b"idmap_ad"[..]));
        assert!(words.contains(&&b"0x80070005"[..]));
        assert!(ids.iter().all(|s| s.kind == TokenKind::Ident));
    }

    #[test]
    fn fold_is_idempotent_and_folds_common_accents() {
        let input = "Café Straße ÉCOLE".as_bytes();
        let once = fold_bytes(input);
        let twice = fold_bytes(&once);
        assert_eq!(once, twice);
        // fold_into normalizes ONE token span, so ASCII separators (the two
        // spaces here) are dropped rather than preserved. Phrase folding is
        // done span-by-span by the chunker, which owns word boundaries.
        assert_eq!(once, b"cafestrasseecole".to_vec());
    }

    #[test]
    fn non_latin_bytes_pass_through_unchanged() {
        let input = "日本語".as_bytes();
        assert_eq!(fold_bytes(input), input.to_vec());
    }

    #[test]
    fn stopwords_are_case_insensitive_and_sorted() {
        assert!(is_stopword(b"THE"));
        assert!(is_stopword(b"why"));
        assert!(!is_stopword(b"idmap"));
        assert!(STOPWORDS.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn three_byte_utf8_does_not_corrupt_following_bytes() {
        assert_eq!(fold_preserving("“Hello".as_bytes()), "“hello".as_bytes());
        assert_eq!(fold_bytes("日é".as_bytes()), "日e".as_bytes());
        assert_eq!(fold_bytes("日-a".as_bytes()), "日a".as_bytes());
    }

    #[test]
    fn every_span_stays_inside_the_input() {
        let input = b"nginx TLS handshake configuration v2.1 (beta)";
        for s in tokenize(input) {
            assert!(s.start <= s.end);
            assert!((s.end as usize) <= input.len());
            assert!(!s.is_empty());
        }
    }

    #[test]
    fn nfd_and_nfc_fold_identically_and_global_scripts_case_fold() {
        assert_eq!(
            fold_bytes("configuração".as_bytes()),
            fold_bytes("configurac\u{0327}a\u{0303}o".as_bytes())
        );
        assert_eq!(fold_bytes("ПРИВЕТ".as_bytes()), "привет".as_bytes());
        assert_eq!(fold_bytes("ΑΘΗΝΑ".as_bytes()), "αθηνα".as_bytes());
        assert_eq!(fold_bytes("İstanbul".as_bytes()), b"istanbul".to_vec());
        assert_eq!(
            fold_bytes("الإسلام".as_bytes()),
            fold_bytes("الاسلام".as_bytes())
        );
    }

    #[test]
    fn spaceless_scripts_emit_character_bigrams_for_bm25() {
        let ja = "日本語テスト".as_bytes();
        let terms = folded_terms(ja);
        assert!(terms.len() >= 4, "expected bigrams, got {terms:?}");
        assert_eq!(terms[0], "日本".as_bytes());
        assert_eq!(terms[1], "本語".as_bytes());

        let th = "ภาษาไทย".as_bytes();
        let th_terms = folded_terms(th);
        assert!(
            th_terms.len() >= 3,
            "expected thai bigrams, got {th_terms:?}"
        );
    }

    #[test]
    fn multilingual_stopwords_cover_pt_es_and_others() {
        assert!(is_stopword_in(b"para", crate::lang::LangId::Pt));
        assert!(is_stopword_in("não".as_bytes(), crate::lang::LangId::Pt));
        assert!(is_any_stopword("porque".as_bytes()));
        assert!(is_any_stopword("dónde".as_bytes()));
        assert!(is_any_stopword("почему".as_bytes()));
    }
}
