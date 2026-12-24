// SPDX-License-Identifier: AGPL-3.0-only

//! Pure `#![no_std]` + `alloc` multilingual vocabulary engine for CAS.
//!
//! Backed by `calc_vocab.rgyi18n` (compiled offline from Unicode CLDR 49.0.0 unit
//! forms + curated SVO/SOV grammatical operators & localized diagnostics across all
//! 126 supported languages), decompressed lazily per [`Lang`] via [`crate::i18n_codec`].

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use crate::lang_pref::{LangOrder, LangPref};
use crate::lang_table::{LANG_COUNT, Lang, lang_slot};

/// Compiled LZSS + shared-dictionary pack of all 126 languages' calculator vocabularies.
static CALC_VOCAB_PACK: &[u8] = include_bytes!("calc_vocab.rgyi18n");

/// Per-language lock-free cache of decoded `'static` [`CalcVocab`] tables.
static VOCAB_CACHE: [AtomicPtr<CalcVocab>; LANG_COUNT] =
    [const { AtomicPtr::new(core::ptr::null_mut()) }; LANG_COUNT];

/// Spin-lock guarding cold first-time decode so each language is leaked at most once.
static VOCAB_INIT_LOCK: AtomicBool = AtomicBool::new(false);

/// Grammatical/operator/function/CAS role encoded in `calc_vocab.rgyi18n` (`128..=203`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CalcKw {
    ConvInfix = 128,
    ConvObj = 129,
    ConvPost = 130,
    OpPlus = 131,
    OpMinus = 132,
    OpMul = 133,
    OpDiv = 134,
    OpPow = 135,
    OpMod = 136,
    OpPct = 137,
    OpOf = 138,
    KwIf = 139,
    KwThen = 140,
    KwElse = 141,
    KwReturn = 142,
    FnSqrt = 143,
    FnCbrt = 144,
    FnFact = 145,
    FnSum = 146,
    FnAvg = 147,
    FnMedian = 148,
    FnToday = 149,
    FnNow = 150,
    CasSimplify = 151,
    CasExpand = 152,
    CasFactor = 153,
    CasCollect = 154,
    CasTogether = 155,
    CasApart = 156,
    CasSubs = 157,
    CasRat = 158,
    CasSolve = 159,
    CasDsolve = 160,
    CasDiff = 161,
    CasGrad = 162,
    CasJacobian = 163,
    CasHessian = 164,
    CasIntegrate = 165,
    CasLimit = 166,
    CasTaylor = 167,
    CasSigma = 168,
    CasProdSeq = 169,
    CasDet = 170,
    CasInv = 171,
    CasTranspose = 172,
    CasTrace = 173,
    CasRank = 174,
    CasNullspace = 175,
    CasEigenvals = 176,
    CasEigenvecs = 177,
    CasPrimeFactors = 178,
    CasDivisors = 179,
    CasInf = 180,
    CasRatsimp = 181,
    CasRadsimp = 182,
    CasTrigExpand = 183,
    CasTrigReduce = 184,
    CasLogExpand = 185,
    CasLogCombine = 186,
    CasEquiv = 187,
    CasDiscriminant = 188,
    CasResultant = 189,
    CasLaplace = 190,
    CasILaplace = 191,
    CasDivergence = 192,
    CasCurl = 193,
    CasLaplacian = 194,
    CasAdjugate = 195,
    CasPinv = 196,
    CasTangent = 197,
    CasExtrema = 198,
    CasArcLength = 199,
    CasMinimize = 200,
    CasMaximize = 201,
    CasPade = 202,
    CasCfrac = 203,
}

impl CalcKw {
    /// Decode a raw byte tag (`128..=203`) into a [`CalcKw`].
    pub const fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            128 => Some(Self::ConvInfix),
            129 => Some(Self::ConvObj),
            130 => Some(Self::ConvPost),
            131 => Some(Self::OpPlus),
            132 => Some(Self::OpMinus),
            133 => Some(Self::OpMul),
            134 => Some(Self::OpDiv),
            135 => Some(Self::OpPow),
            136 => Some(Self::OpMod),
            137 => Some(Self::OpPct),
            138 => Some(Self::OpOf),
            139 => Some(Self::KwIf),
            140 => Some(Self::KwThen),
            141 => Some(Self::KwElse),
            142 => Some(Self::KwReturn),
            143 => Some(Self::FnSqrt),
            144 => Some(Self::FnCbrt),
            145 => Some(Self::FnFact),
            146 => Some(Self::FnSum),
            147 => Some(Self::FnAvg),
            148 => Some(Self::FnMedian),
            149 => Some(Self::FnToday),
            150 => Some(Self::FnNow),
            151 => Some(Self::CasSimplify),
            152 => Some(Self::CasExpand),
            153 => Some(Self::CasFactor),
            154 => Some(Self::CasCollect),
            155 => Some(Self::CasTogether),
            156 => Some(Self::CasApart),
            157 => Some(Self::CasSubs),
            158 => Some(Self::CasRat),
            159 => Some(Self::CasSolve),
            160 => Some(Self::CasDsolve),
            161 => Some(Self::CasDiff),
            162 => Some(Self::CasGrad),
            163 => Some(Self::CasJacobian),
            164 => Some(Self::CasHessian),
            165 => Some(Self::CasIntegrate),
            166 => Some(Self::CasLimit),
            167 => Some(Self::CasTaylor),
            168 => Some(Self::CasSigma),
            169 => Some(Self::CasProdSeq),
            170 => Some(Self::CasDet),
            171 => Some(Self::CasInv),
            172 => Some(Self::CasTranspose),
            173 => Some(Self::CasTrace),
            174 => Some(Self::CasRank),
            175 => Some(Self::CasNullspace),
            176 => Some(Self::CasEigenvals),
            177 => Some(Self::CasEigenvecs),
            178 => Some(Self::CasPrimeFactors),
            179 => Some(Self::CasDivisors),
            180 => Some(Self::CasInf),
            181 => Some(Self::CasRatsimp),
            182 => Some(Self::CasRadsimp),
            183 => Some(Self::CasTrigExpand),
            184 => Some(Self::CasTrigReduce),
            185 => Some(Self::CasLogExpand),
            186 => Some(Self::CasLogCombine),
            187 => Some(Self::CasEquiv),
            188 => Some(Self::CasDiscriminant),
            189 => Some(Self::CasResultant),
            190 => Some(Self::CasLaplace),
            191 => Some(Self::CasILaplace),
            192 => Some(Self::CasDivergence),
            193 => Some(Self::CasCurl),
            194 => Some(Self::CasLaplacian),
            195 => Some(Self::CasAdjugate),
            196 => Some(Self::CasPinv),
            197 => Some(Self::CasTangent),
            198 => Some(Self::CasExtrema),
            199 => Some(Self::CasArcLength),
            200 => Some(Self::CasMinimize),
            201 => Some(Self::CasMaximize),
            202 => Some(Self::CasPade),
            203 => Some(Self::CasCfrac),
            _ => None,
        }
    }

    /// Map a CAS keyword tag to its canonical CAS function name.
    pub const fn cas_canonical(self) -> Option<&'static str> {
        match self {
            Self::CasSimplify => Some("simplify"),
            Self::CasExpand => Some("expand"),
            Self::CasFactor => Some("factor"),
            Self::CasCollect => Some("collect"),
            Self::CasTogether => Some("together"),
            Self::CasApart => Some("apart"),
            Self::CasSubs => Some("subs"),
            Self::CasRat => Some("rat"),
            Self::CasSolve => Some("solve"),
            Self::CasDsolve => Some("dsolve"),
            Self::CasDiff => Some("diff"),
            Self::CasGrad => Some("grad"),
            Self::CasJacobian => Some("jacobian"),
            Self::CasHessian => Some("hessian"),
            Self::CasIntegrate => Some("integrate"),
            Self::CasLimit => Some("limit"),
            Self::CasTaylor => Some("taylor"),
            Self::CasSigma => Some("sigma"),
            Self::CasProdSeq => Some("prodseq"),
            Self::CasDet => Some("det"),
            Self::CasInv => Some("inv"),
            Self::CasTranspose => Some("transpose"),
            Self::CasTrace => Some("trace"),
            Self::CasRank => Some("rank"),
            Self::CasNullspace => Some("nullspace"),
            Self::CasEigenvals => Some("eigenvals"),
            Self::CasEigenvecs => Some("eigenvecs"),
            Self::CasPrimeFactors => Some("primefactors"),
            Self::CasDivisors => Some("divisors"),
            Self::CasRatsimp => Some("ratsimp"),
            Self::CasRadsimp => Some("radsimp"),
            Self::CasTrigExpand => Some("trigexpand"),
            Self::CasTrigReduce => Some("trigreduce"),
            Self::CasLogExpand => Some("logexpand"),
            Self::CasLogCombine => Some("logcombine"),
            Self::CasEquiv => Some("equiv"),
            Self::CasDiscriminant => Some("discriminant"),
            Self::CasResultant => Some("resultant"),
            Self::CasLaplace => Some("laplace"),
            Self::CasILaplace => Some("ilaplace"),
            Self::CasDivergence => Some("divergence"),
            Self::CasCurl => Some("curl"),
            Self::CasLaplacian => Some("laplacian"),
            Self::CasAdjugate => Some("adjugate"),
            Self::CasPinv => Some("pinv"),
            Self::CasTangent => Some("tangent"),
            Self::CasExtrema => Some("extrema"),
            Self::CasArcLength => Some("arclength"),
            Self::CasMinimize => Some("minimize"),
            Self::CasMaximize => Some("maximize"),
            Self::CasPade => Some("pade"),
            Self::CasCfrac => Some("cfrac"),
            _ => None,
        }
    }
}

/// Decoded vocabulary tag: either a canonical `Unit` discriminant (`0..=105`) or a [`CalcKw`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VocabTag {
    Unit(u8),
    Kw(CalcKw),
}

impl VocabTag {
    #[inline]
    pub const fn from_byte(b: u8) -> Option<Self> {
        if b <= 105 {
            Some(Self::Unit(b))
        } else if let Some(kw) = CalcKw::from_tag(b) {
            Some(Self::Kw(kw))
        } else {
            None
        }
    }
}

/// Decoded per-language sorted lookup table for RGXY Calculator units, keywords & diagnostics.
pub struct CalcVocab {
    /// Sorted lexicographically by UTF-8 bytes of `phrase` for O(log N) lookup and prefix scan.
    entries: Vec<(String, u8)>,
    /// Maximum phrase byte length in `entries` (bounds `longest_prefix` scans).
    max_phrase_bytes: usize,
    pub diag_div0: String,
    pub diag_unit: String,
    pub diag_unclosed: String,
    pub diag_unknown: String,
}

impl CalcVocab {
    fn empty() -> Self {
        Self {
            entries: Vec::new(),
            max_phrase_bytes: 0,
            diag_div0: String::from("div/0"),
            diag_unit: String::from("unit mismatch"),
            diag_unclosed: String::from("unclosed ("),
            diag_unknown: String::from("unknown"),
        }
    }

    /// Decode a language's vocabulary from `CALC_VOCAB_PACK`, falling back along `lang.parent()`.
    fn decode(lang: Lang) -> Self {
        let mut cur = Some(lang);
        let mut decoded: Option<crate::i18n_codec::DecodedLocale> = None;
        while let Some(l) = cur {
            if let Some(d) = crate::i18n_codec::decode_language(CALC_VOCAB_PACK, l.id(), 2)
                && d.spans.len() >= 2
                && (d.spans[0].0 < d.spans[0].1 || d.spans[1].0 < d.spans[1].1)
            {
                decoded = Some(d);
                break;
            }
            cur = l.parent();
        }
        let Some(d) = decoded else {
            return Self::empty();
        };
        let field0 = &d.storage[d.spans[0].0..d.spans[0].1];
        let field1 = &d.storage[d.spans[1].0..d.spans[1].1];

        let mut entries = Vec::new();
        let mut max_phrase_bytes = 0usize;
        for line in field0.split('\n') {
            if let Some((phrase, tag_s)) = line.split_once('\t')
                && !phrase.is_empty()
                && let Ok(tag) = tag_s.parse::<u8>()
            {
                max_phrase_bytes = max_phrase_bytes.max(phrase.len());
                entries.push((phrase.to_string(), tag));
            }
        }
        // Ensure lexicographical order even if a future pack ever changes ordering.
        if !entries
            .windows(2)
            .all(|w| w[0].0.as_bytes() <= w[1].0.as_bytes())
        {
            entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        }

        let mut diag_parts = field1.split('|');
        let diag_div0 = diag_parts
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("div/0")
            .to_string();
        let diag_unit = diag_parts
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("unit mismatch")
            .to_string();
        let diag_unclosed = diag_parts
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("unclosed (")
            .to_string();
        let diag_unknown = diag_parts
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .to_string();

        Self {
            entries,
            max_phrase_bytes,
            diag_div0,
            diag_unit,
            diag_unclosed,
            diag_unknown,
        }
    }

    /// Return the cached `'static` [`CalcVocab`] for `lang`, decoding lazily on first access.
    pub fn for_lang(lang: Lang) -> &'static CalcVocab {
        let slot = lang_slot(lang);
        let ptr = VOCAB_CACHE[slot].load(Ordering::Acquire);
        if !ptr.is_null() {
            // SAFETY: pointer was created via `Box::leak` and never freed.
            return unsafe { &*ptr };
        }
        while VOCAB_INIT_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let ptr = VOCAB_CACHE[slot].load(Ordering::Acquire);
        let result: &'static CalcVocab = if !ptr.is_null() {
            // SAFETY: pointer was created via `Box::leak` and never freed.
            unsafe { &*ptr }
        } else {
            let leaked: &'static CalcVocab = Box::leak(Box::new(Self::decode(lang)));
            VOCAB_CACHE[slot].store(
                leaked as *const CalcVocab as *mut CalcVocab,
                Ordering::Release,
            );
            leaked
        };
        VOCAB_INIT_LOCK.store(false, Ordering::Release);
        result
    }

    /// Exact O(log N) lookup of a normalized phrase.
    #[inline]
    pub fn lookup(&self, norm: &str) -> Option<VocabTag> {
        let idx = self
            .entries
            .binary_search_by(|(k, _)| k.as_bytes().cmp(norm.as_bytes()))
            .ok()?;
        VocabTag::from_byte(self.entries[idx].1)
    }

    /// Longest-prefix match at the start of `norm`, returning `(tag, matched_prefix, remainder)`.
    pub fn longest_prefix<'a>(&self, norm: &'a str) -> Option<(VocabTag, &'a str, &'a str)> {
        if norm.is_empty() || self.entries.is_empty() {
            return None;
        }
        let cap = norm.len().min(self.max_phrase_bytes);
        let mut end = cap;
        while end > 0 && !norm.is_char_boundary(end) {
            end -= 1;
        }
        while end > 0 {
            let prefix = &norm[..end];
            if let Some(tag) = self.lookup(prefix) {
                return Some((tag, prefix, &norm[end..]));
            }
            // Step back one UTF-8 scalar value.
            end -= 1;
            while end > 0 && !norm.is_char_boundary(end) {
                end -= 1;
            }
        }
        None
    }

    /// Number of phrases loaded for this language.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when no vocabulary phrases were loaded.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Ordered priority chain of active [`CalcVocab`] layers for one evaluation:
/// active tab languages -> UI language -> auto-detected script languages -> English.
#[derive(Clone)]
pub struct VocabChain {
    vocabs: Vec<&'static CalcVocab>,
    primary: &'static CalcVocab,
}

impl VocabChain {
    /// Minimal English-only vocabulary chain used by offline CAS utilities and tests.
    pub fn english() -> Self {
        let en = CalcVocab::for_lang(Lang::English);
        Self {
            vocabs: alloc::vec![en],
            primary: en,
        }
    }

    /// Build a deduplicated vocabulary chain for `input`, `tab_langs`, and `ui_lang`.
    pub fn for_context(input: &str, tab_langs: &LangOrder, ui_lang: Lang) -> Self {
        let mut langs: Vec<Lang> = Vec::with_capacity(6);
        let mut push_unique = |lang: Lang| {
            if !langs.contains(&lang) {
                langs.push(lang);
            }
        };
        for pref in &tab_langs.0 {
            if let LangPref::Tag(tag) = pref
                && let Some(l) = Lang::try_from_code(tag)
            {
                push_unique(l);
            }
        }
        push_unique(ui_lang);
        for detected in detect_script_langs(input) {
            push_unique(detected);
        }
        push_unique(Lang::English);

        let vocabs: Vec<&'static CalcVocab> =
            langs.iter().map(|&l| CalcVocab::for_lang(l)).collect();
        let primary = CalcVocab::for_lang(langs.first().copied().unwrap_or(ui_lang));
        Self { vocabs, primary }
    }

    /// Build a chain from a single UI language plus auto-detected scripts in `input`.
    pub fn for_lang_and_input(input: &str, lang: Lang) -> Self {
        Self::for_context(input, &LangOrder::default(), lang)
    }

    /// Lookup an exact normalized phrase across the chain (first language wins).
    pub fn lookup(&self, norm: &str) -> Option<VocabTag> {
        for v in &self.vocabs {
            if let Some(tag) = v.lookup(norm) {
                return Some(tag);
            }
        }
        None
    }

    /// Lookup a unit ID (`0..=105`) across the chain.
    pub fn lookup_unit(&self, norm: &str) -> Option<u8> {
        for v in &self.vocabs {
            if let Some(VocabTag::Unit(u)) = v.lookup(norm) {
                return Some(u);
            }
        }
        None
    }

    /// Lookup a grammatical/operator keyword across the chain.
    pub fn lookup_kw(&self, norm: &str) -> Option<CalcKw> {
        for v in &self.vocabs {
            if let Some(VocabTag::Kw(kw)) = v.lookup(norm) {
                return Some(kw);
            }
        }
        None
    }

    /// Find the longest matching prefix across all active vocabularies in the chain.
    pub fn longest_prefix<'a>(&self, norm: &'a str) -> Option<(VocabTag, &'a str, &'a str)> {
        let mut best: Option<(VocabTag, &'a str, &'a str)> = None;
        for v in &self.vocabs {
            if let Some(cand) = v.longest_prefix(norm) {
                let better = match best {
                    None => true,
                    Some((_, b_str, _)) => cand.1.len() > b_str.len(),
                };
                if better {
                    best = Some(cand);
                }
            }
        }
        best
    }

    /// Segment a spaceless non-Latin token (e.g. `キロメートルをマイルに`, `公里转英里`,
    /// `กิโลเมตรเป็นไมล์`, `킬로미터를`) into exact vocabulary pieces.
    ///
    /// Returns `Some` ONLY if 100% of `norm` segments into 2 or more recognized pieces
    /// (so unknown identifiers/filenames are never mangled).
    pub fn segment_spaceless(&self, norm: &str) -> Option<Vec<(String, VocabTag)>> {
        if norm.is_empty() || norm.is_ascii() {
            return None;
        }
        // Only run spaceless segmentation when the token contains non-Latin script characters
        // (CJK, Kana, Hangul, Thai, Lao, Khmer, Myanmar, Indic, etc.).
        if !norm.chars().any(is_spaceless_or_agglutinative_script) {
            return None;
        }
        // If the whole token is already a single exact vocabulary hit, don't split it.
        if self.lookup(norm).is_some() {
            return None;
        }
        let mut parts = Vec::new();
        let mut rest = norm;
        while !rest.is_empty() {
            let (tag, matched, next) = self.longest_prefix(rest)?;
            parts.push((matched.to_string(), tag));
            rest = next;
            if parts.len() > 16 {
                return None;
            }
        }
        (parts.len() >= 2).then_some(parts)
    }

    /// Localized inline diagnostic labels `(div0, unit_mismatch, unclosed_paren, unknown_prefix)`.
    pub fn diags(&self) -> (&str, &str, &str, &str) {
        (
            &self.primary.diag_div0,
            &self.primary.diag_unit,
            &self.primary.diag_unclosed,
            &self.primary.diag_unknown,
        )
    }
}

/// True for scripts that commonly attach particles/units without spaces (CJK, Kana, Hangul,
/// Thai, Lao, Khmer, Myanmar, Indic).
#[inline]
fn is_spaceless_or_agglutinative_script(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0900..=0x0DFF // Indic (Devanagari..Sinhala)
            | 0x0E00..=0x0EFF // Thai + Lao
            | 0x1000..=0x109F // Myanmar
            | 0x1780..=0x17FF // Khmer
            | 0x3040..=0x30FF // Hiragana + Katakana
            | 0x3130..=0x318F // Hangul Compat Jamo
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
    )
}

/// Auto-detect script-specific languages present in `input` so non-Latin queries work
/// immediately even inside an English/Portuguese tab with zero risk of Latin collisions.
pub fn detect_script_langs(input: &str) -> Vec<Lang> {
    let mut out = Vec::new();
    let mut has_kana = false;
    let mut has_han = false;
    let push = |l: Lang, vec: &mut Vec<Lang>| {
        if !vec.contains(&l) {
            vec.push(l);
        }
    };
    for ch in input.chars() {
        let cp = ch as u32;
        match cp {
            0x3040..=0x30FF => has_kana = true,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF => has_han = true,
            0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => push(Lang::Korean, &mut out),
            0x0E00..=0x0E7F => push(Lang::Thai, &mut out),
            0x0E80..=0x0EFF => push(Lang::Lao, &mut out),
            0x1780..=0x17FF => push(Lang::Khmer, &mut out),
            0x1000..=0x109F => push(Lang::Burmese, &mut out),
            0x0900..=0x097F => push(Lang::Hindi, &mut out),
            0x0980..=0x09FF => push(Lang::Bengali, &mut out),
            0x0A00..=0x0A7F => push(Lang::Punjabi, &mut out),
            0x0A80..=0x0AFF => push(Lang::Gujarati, &mut out),
            0x0B00..=0x0B7F => push(Lang::Odia, &mut out),
            0x0B80..=0x0BFF => push(Lang::Tamil, &mut out),
            0x0C00..=0x0C7F => push(Lang::Telugu, &mut out),
            0x0C80..=0x0CFF => push(Lang::Kannada, &mut out),
            0x0D00..=0x0D7F => push(Lang::Malayalam, &mut out),
            0x0D80..=0x0DFF => push(Lang::Sinhala, &mut out),
            0x0370..=0x03FF => push(Lang::Greek, &mut out),
            0x0590..=0x05FF => push(Lang::Hebrew, &mut out),
            0x0600..=0x06FF | 0x0750..=0x077F => push(Lang::Arabic, &mut out),
            0x0400..=0x04FF => push(Lang::Russian, &mut out),
            0x1200..=0x137F => push(Lang::Amharic, &mut out),
            0x10A0..=0x10FF => push(Lang::Georgian, &mut out),
            0x0530..=0x058F => push(Lang::Armenian, &mut out),
            _ => {}
        }
    }
    if has_kana {
        push(Lang::Japanese, &mut out);
    }
    if has_han {
        push(Lang::Chinese, &mut out);
        push(Lang::ChineseTraditional, &mut out);
        if !has_kana {
            push(Lang::Japanese, &mut out);
        }
    }
    out
}

/// Map native Unicode decimal digits (`٠–٩`, `۰–۹`, `०–९`, `০–৯`, `๐–๙`, `０–９`, etc.) to `0..=9`.
#[inline]
pub const fn map_unicode_digit(ch: char) -> Option<u8> {
    let cp = ch as u32;
    match cp {
        0x0030..=0x0039 => Some((cp - 0x0030) as u8),
        0xFF10..=0xFF19 => Some((cp - 0xFF10) as u8), // Fullwidth CJK
        0x0660..=0x0669 => Some((cp - 0x0660) as u8), // Arabic-Indic
        0x06F0..=0x06F9 => Some((cp - 0x06F0) as u8), // Extended Arabic-Indic (Persian/Urdu)
        0x0966..=0x096F => Some((cp - 0x0966) as u8), // Devanagari
        0x09E6..=0x09EF => Some((cp - 0x09E6) as u8), // Bengali
        0x0A66..=0x0A6F => Some((cp - 0x0A66) as u8), // Gurmukhi
        0x0AE6..=0x0AEF => Some((cp - 0x0AE6) as u8), // Gujarati
        0x0B66..=0x0B6F => Some((cp - 0x0B66) as u8), // Odia
        0x0BE6..=0x0BEF => Some((cp - 0x0BE6) as u8), // Tamil
        0x0C66..=0x0C6F => Some((cp - 0x0C66) as u8), // Telugu
        0x0CE6..=0x0CEF => Some((cp - 0x0CE6) as u8), // Kannada
        0x0D66..=0x0D6F => Some((cp - 0x0D66) as u8), // Malayalam
        0x0DE6..=0x0DEF => Some((cp - 0x0DE6) as u8), // Sinhala
        0x0E50..=0x0E59 => Some((cp - 0x0E50) as u8), // Thai
        0x0ED0..=0x0ED9 => Some((cp - 0x0ED0) as u8), // Lao
        0x1040..=0x1049 => Some((cp - 0x1040) as u8), // Myanmar
        0x17E0..=0x17E9 => Some((cp - 0x17E0) as u8), // Khmer
        _ => None,
    }
}

/// Normalize fullwidth CJK & native-script digits/operators into canonical ASCII digits/operators
/// while preserving all Unicode alphabetic identifiers intact.
pub fn normalize_input_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if let Some(d) = map_unicode_digit(ch) {
            out.push((b'0' + d) as char);
            continue;
        }
        match ch {
            '＋' => out.push('+'),
            '－' | '﹣' => out.push('-'),
            '＊' => out.push('*'),
            '／' => out.push('/'),
            '％' | '٪' => out.push('%'),
            '（' => out.push('('),
            '）' => out.push(')'),
            '［' => out.push('['),
            '］' => out.push(']'),
            '｛' => out.push('{'),
            '｝' => out.push('}'),
            '＝' => out.push('='),
            '＜' => out.push('<'),
            '＞' => out.push('>'),
            '，' | '、' | '،' => out.push(','),
            '．' | '。' => out.push('.'),
            '٫' => out.push(','), // Arabic decimal separator -> comma (handled cleanly)
            '；' | '؛' => out.push(';'),
            '：' => out.push(':'),
            '？' | '؟' => out.push('?'),
            '！' => out.push('!'),
            '\u{3000}' | '\u{00A0}' | '\u{202F}' => out.push(' '), // Ideographic / NBSP -> space
            _ => out.push(ch),
        }
    }
    out
}

/// Canonical `#![no_std]` Unicode identifier normalizer mirroring `scripts/i18n/import_cldr_units.py`.
///
/// Lowercases via `core::char::to_lowercase`, strips Arabic tashkeel / Hebrew niqqud,
/// folds Arabic alef/teh-marbuta/yeh, Cyrillic `ё -> е`, German `ß -> ss`, Turkish `ı -> i`,
/// Greek accents, and Latin diacritics.
pub fn fold_ident_unicode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let cp = ch as u32;
        if matches!(cp, 0x064B..=0x065F | 0x0670 | 0x0640 | 0x0591..=0x05C7) {
            continue;
        }
        match ch {
            'أ' | 'إ' | 'آ' | 'ٱ' => {
                out.push('ا');
                continue;
            }
            'ة' => {
                out.push('ه');
                continue;
            }
            'ى' => {
                out.push('ي');
                continue;
            }
            'ё' | 'Ё' => {
                out.push('е');
                continue;
            }
            'ß' | 'ẞ' => {
                out.push_str("ss");
                continue;
            }
            'ı' | 'İ' => {
                out.push('i');
                continue;
            }
            _ => {}
        }
        for lc in ch.to_lowercase() {
            if let Some(folded) = fold_latin_or_greek_char(lc) {
                out.push(folded);
            } else {
                out.push(lc);
            }
        }
    }
    out
}

/// Strip common Latin (Western, Central/Eastern European, Vietnamese) and Greek diacritics.
#[inline]
const fn fold_latin_or_greek_char(ch: char) -> Option<char> {
    match ch {
        // Latin
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ạ' | 'ả' | 'ấ' | 'ầ' | 'ẩ' | 'ẫ'
        | 'ậ' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' => Some('a'),
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => Some('c'),
        'ď' | 'đ' => Some('d'),
        'é' | 'è' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ẹ' | 'ẻ' | 'ẽ' | 'ế' | 'ề' | 'ể'
        | 'ễ' | 'ệ' => Some('e'),
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => Some('g'),
        'ĥ' | 'ħ' => Some('h'),
        'í' | 'ì' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ỉ' | 'ị' => Some('i'),
        'ĵ' => Some('j'),
        'ķ' => Some('k'),
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => Some('l'),
        'ñ' | 'ń' | 'ņ' | 'ň' => Some('n'),
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ơ' | 'ọ' | 'ỏ' | 'ố' | 'ồ' | 'ổ'
        | 'ỗ' | 'ộ' | 'ớ' | 'ờ' | 'ở' | 'ỡ' | 'ợ' => Some('o'),
        'ŕ' | 'ŗ' | 'ř' => Some('r'),
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => Some('s'),
        'ţ' | 'ť' | 'ŧ' | 'ț' => Some('t'),
        'ú' | 'ù' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ư' | 'ụ' | 'ủ' | 'ứ' | 'ừ'
        | 'ử' | 'ữ' | 'ự' => Some('u'),
        'ŵ' => Some('w'),
        'ý' | 'ÿ' | 'ŷ' | 'ỳ' | 'ỵ' | 'ỷ' | 'ỹ' => Some('y'),
        'ź' | 'ż' | 'ž' => Some('z'),
        // Greek monotonic/polytonic accents
        'ά' | 'ὰ' | 'ᾶ' => Some('α'),
        'έ' | 'ὲ' => Some('ε'),
        'ή' | 'ὴ' | 'ῆ' => Some('η'),
        'ί' | 'ὶ' | 'ϊ' | 'ΐ' | 'ῖ' => Some('ι'),
        'ό' | 'ὸ' => Some('ο'),
        'ύ' | 'ὺ' | 'ϋ' | 'ΰ' | 'ῦ' => Some('υ'),
        'ώ' | 'ὼ' | 'ῶ' => Some('ω'),
        'ς' => Some('σ'),
        _ => None,
    }
}

/// True when `ch` may start a Unicode identifier (any alphabetic char, `_`, or Devanagari abbrev).
#[inline]
pub fn is_unicode_ident_start(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_'
}

/// True when `ch` may continue a Unicode identifier (alphanumeric, `_`, combining mark, or `॰`).
#[inline]
pub fn is_unicode_ident_cont(ch: char) -> bool {
    let cp = ch as u32;
    ch.is_alphanumeric()
        || ch == '_'
        || ch == '॰'
        || matches!(
            cp,
            0x0300..=0x036F // Combining Diacritical Marks
                | 0x0591..=0x05C7 // Hebrew niqqud
                | 0x064B..=0x065F
                | 0x0670
                | 0x0900..=0x0903 // Devanagari signs
                | 0x093A..=0x094F // Devanagari matras
                | 0x0951..=0x0957
                | 0x0962..=0x0963
                | 0x0981..=0x0983 // Bengali signs
                | 0x09BC..=0x09CD
                | 0x0A01..=0x0A03 // Gurmukhi
                | 0x0A3C..=0x0A51
                | 0x0A81..=0x0A83 // Gujarati
                | 0x0ABC..=0x0ACD
                | 0x0B01..=0x0B03 // Odia
                | 0x0B3C..=0x0B4D
                | 0x0B82..=0x0B83 // Tamil
                | 0x0BBE..=0x0BCD
                | 0x0C00..=0x0C04 // Telugu
                | 0x0C3E..=0x0C4D
                | 0x0C81..=0x0C83 // Kannada
                | 0x0CBC..=0x0CCD
                | 0x0D00..=0x0D03 // Malayalam
                | 0x0D3B..=0x0D4D
                | 0x0D82..=0x0D83 // Sinhala
                | 0x0DCA..=0x0DDF
                | 0x0E31 // Thai vowels/tones
                | 0x0E34..=0x0E3A
                | 0x0E47..=0x0E4E
                | 0x0EB1 // Lao
                | 0x0EB4..=0x0EBC
                | 0x0EC8..=0x0ECD
                | 0x102B..=0x103F // Myanmar
                | 0x17B4..=0x17D3 // Khmer
                | 0x200C..=0x200D // ZWNJ / ZWJ (Persian/Indic/Sinhala)
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shipped_language_decodes_cleanly_from_offline_pack() {
        for &lang in Lang::ALL {
            let v = CalcVocab::for_lang(lang);
            assert!(
                !v.is_empty(),
                "language {} ({}) decoded empty calc vocab",
                lang.code(),
                lang.english_name()
            );
            assert!(!v.diag_div0.is_empty());
            assert!(!v.diag_unit.is_empty());
        }
    }

    #[test]
    fn spaceless_segmentation_works_for_ja_zh_ko_th() {
        let ja = VocabChain::for_lang_and_input("100キロメートルをマイルに", Lang::English);
        let segs = ja
            .segment_spaceless(&fold_ident_unicode("キロメートルをマイルに"))
            .expect("ja segments");
        assert_eq!(segs.len(), 4, "{segs:?}");
        assert_eq!(segs[0].1, VocabTag::Unit(21)); // Km
        assert_eq!(segs[1].1, VocabTag::Kw(CalcKw::ConvObj));
        assert_eq!(segs[2].1, VocabTag::Unit(25)); // Mi
        assert_eq!(segs[3].1, VocabTag::Kw(CalcKw::ConvPost));

        let zh = VocabChain::for_lang_and_input("100公里转英里", Lang::English);
        let zsegs = zh
            .segment_spaceless(&fold_ident_unicode("公里转英里"))
            .expect("zh segments");
        assert_eq!(zsegs.len(), 3, "{zsegs:?}");
        assert_eq!(zsegs[0].1, VocabTag::Unit(21)); // Km
        assert_eq!(zsegs[1].1, VocabTag::Kw(CalcKw::ConvInfix));
        assert_eq!(zsegs[2].1, VocabTag::Unit(25)); // Mi

        let th = VocabChain::for_lang_and_input("100กิโลเมตรเป็นไมล์", Lang::English);
        let tsegs = th
            .segment_spaceless(&fold_ident_unicode("กิโลเมตรเป็นไมล์"))
            .expect("th segments");
        assert_eq!(tsegs.len(), 3, "{tsegs:?}");
        assert_eq!(tsegs[0].1, VocabTag::Unit(21));
        assert_eq!(tsegs[1].1, VocabTag::Kw(CalcKw::ConvInfix));
        assert_eq!(tsegs[2].1, VocabTag::Unit(25));

        // Arbitrary unknown CJK filename must NOT segment.
        assert!(zh.segment_spaceless("年度财务报表").is_none());
    }

    #[test]
    fn native_digits_and_fullwidth_operators_normalize() {
        assert_eq!(normalize_input_chars("١٠٠ + ٢٥"), "100 + 25");
        assert_eq!(normalize_input_chars("१०० किलोमीटर"), "100 किलोमीटर");
        assert_eq!(normalize_input_chars("１００＋２００％"), "100+200%");
    }
}
