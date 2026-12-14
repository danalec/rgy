// SPDX-License-Identifier: Apache-2.0

//! Deterministic language detection and corpus language profiles.
//!
//! Pure `no_std` + `alloc` integer arithmetic: no external crate, no clock,
//! no hash map iteration. The same bytes produce the same [`LangDetection`]
//! on every host and target.
//!
//! # Two-layer design
//!
//! 1. **Script fast-path** — Unicode ranges that belong uniquely (or
//!    predominantly) to one major language (Japanese Kana, Korean Hangul,
//!    Chinese Han, Thai, Lao, Khmer, Myanmar, Bengali, Gurmukhi/Punjabi,
//!    Gujarati, Oriya, Tamil, Telugu, Kannada, Malayalam, Sinhala, Greek,
//!    Hebrew, Amharic, Georgian, Armenian).
//! 2. **Shared-script discrimination** — compact static profiles of
//!    diagnostic characters, function words, and character trigrams for the
//!    four shared scripts: Latin, Arabic, Cyrillic, and Devanagari.
//!
//! Source code is isolated as [`LangId::Code`] so English keywords in source
//! trees do not skew the natural-language majority profile of a user's
//! documents.

use alloc::string::String;
use alloc::vec::Vec;

/// Bit flag: the chunk looks code-heavy even if mixed with comments/prose.
pub const LANG_FLAG_CODE_HEAVY: u8 = 1 << 0;
/// Bit flag: multiple languages had comparable scores in the chunk.
pub const LANG_FLAG_MIXED: u8 = 1 << 1;
/// Bit flag: Brazilian Portuguese lexical/orthographic markers dominated.
pub const LANG_FLAG_PT_BR: u8 = 1 << 2;

/// Compact language identifier stored in `ChunkRecord128` and manifests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u16)]
pub enum LangId {
    #[default]
    Unknown = 0,
    Code = 1,

    // Latin-script languages
    En = 2,
    Pt = 3,
    Es = 4,
    Fr = 5,
    De = 6,
    It = 7,
    Id = 8,
    Vi = 9,
    Tr = 10,
    Pl = 11,
    Nl = 12,
    Ro = 13,
    Cs = 14,
    Sv = 15,
    Hu = 16,
    Fi = 17,
    Sw = 18,
    Tl = 19,
    Ha = 20,
    Yo = 21,
    Uz = 22,
    Az = 23,

    // East & Southeast Asian scripts
    Zh = 30,
    Ja = 31,
    Ko = 32,
    Th = 33,
    Lo = 34,
    Km = 35,
    My = 36,

    // South Asian / Brahmic scripts
    Hi = 40,
    Mr = 41,
    Ne = 42,
    Bn = 43,
    Pa = 44,
    Ta = 45,
    Te = 46,
    Gu = 47,
    Kn = 48,
    Ml = 49,
    Or = 50,
    Si = 51,

    // Arabic-script languages
    Ar = 60,
    Fa = 61,
    Ur = 62,
    Ps = 63,

    // Cyrillic-script languages
    Ru = 70,
    Uk = 71,
    Be = 72,
    Bg = 73,
    Sr = 74,
    Kk = 75,
    Mn = 76,

    // Other major scripts
    El = 80,
    He = 81,
    Am = 82,
    Ka = 83,
    Hy = 84,
}

impl LangId {
    /// All natural languages known to this module, ordered by code id.
    pub const ALL_NATURAL: &'static [LangId] = &[
        Self::En,
        Self::Pt,
        Self::Es,
        Self::Fr,
        Self::De,
        Self::It,
        Self::Id,
        Self::Vi,
        Self::Tr,
        Self::Pl,
        Self::Nl,
        Self::Ro,
        Self::Cs,
        Self::Sv,
        Self::Hu,
        Self::Fi,
        Self::Sw,
        Self::Tl,
        Self::Ha,
        Self::Yo,
        Self::Uz,
        Self::Az,
        Self::Zh,
        Self::Ja,
        Self::Ko,
        Self::Th,
        Self::Lo,
        Self::Km,
        Self::My,
        Self::Hi,
        Self::Mr,
        Self::Ne,
        Self::Bn,
        Self::Pa,
        Self::Ta,
        Self::Te,
        Self::Gu,
        Self::Kn,
        Self::Ml,
        Self::Or,
        Self::Si,
        Self::Ar,
        Self::Fa,
        Self::Ur,
        Self::Ps,
        Self::Ru,
        Self::Uk,
        Self::Be,
        Self::Bg,
        Self::Sr,
        Self::Kk,
        Self::Mn,
        Self::El,
        Self::He,
        Self::Am,
        Self::Ka,
        Self::Hy,
    ];

    /// Numeric representation stored on disk.
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// Decode a stored numeric id.
    pub const fn from_u16(v: u16) -> Self {
        match v {
            1 => Self::Code,
            2 => Self::En,
            3 => Self::Pt,
            4 => Self::Es,
            5 => Self::Fr,
            6 => Self::De,
            7 => Self::It,
            8 => Self::Id,
            9 => Self::Vi,
            10 => Self::Tr,
            11 => Self::Pl,
            12 => Self::Nl,
            13 => Self::Ro,
            14 => Self::Cs,
            15 => Self::Sv,
            16 => Self::Hu,
            17 => Self::Fi,
            18 => Self::Sw,
            19 => Self::Tl,
            20 => Self::Ha,
            21 => Self::Yo,
            22 => Self::Uz,
            23 => Self::Az,
            30 => Self::Zh,
            31 => Self::Ja,
            32 => Self::Ko,
            33 => Self::Th,
            34 => Self::Lo,
            35 => Self::Km,
            36 => Self::My,
            40 => Self::Hi,
            41 => Self::Mr,
            42 => Self::Ne,
            43 => Self::Bn,
            44 => Self::Pa,
            45 => Self::Ta,
            46 => Self::Te,
            47 => Self::Gu,
            48 => Self::Kn,
            49 => Self::Ml,
            50 => Self::Or,
            51 => Self::Si,
            60 => Self::Ar,
            61 => Self::Fa,
            62 => Self::Ur,
            63 => Self::Ps,
            70 => Self::Ru,
            71 => Self::Uk,
            72 => Self::Be,
            73 => Self::Bg,
            74 => Self::Sr,
            75 => Self::Kk,
            76 => Self::Mn,
            80 => Self::El,
            81 => Self::He,
            82 => Self::Am,
            83 => Self::Ka,
            84 => Self::Hy,
            _ => Self::Unknown,
        }
    }

    /// Short canonical ISO 639-1 tag (or `"und"` / `"code"`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unknown => "und",
            Self::Code => "code",
            Self::En => "en",
            Self::Pt => "pt",
            Self::Es => "es",
            Self::Fr => "fr",
            Self::De => "de",
            Self::It => "it",
            Self::Id => "id",
            Self::Vi => "vi",
            Self::Tr => "tr",
            Self::Pl => "pl",
            Self::Nl => "nl",
            Self::Ro => "ro",
            Self::Cs => "cs",
            Self::Sv => "sv",
            Self::Hu => "hu",
            Self::Fi => "fi",
            Self::Sw => "sw",
            Self::Tl => "tl",
            Self::Ha => "ha",
            Self::Yo => "yo",
            Self::Uz => "uz",
            Self::Az => "az",
            Self::Zh => "zh",
            Self::Ja => "ja",
            Self::Ko => "ko",
            Self::Th => "th",
            Self::Lo => "lo",
            Self::Km => "km",
            Self::My => "my",
            Self::Hi => "hi",
            Self::Mr => "mr",
            Self::Ne => "ne",
            Self::Bn => "bn",
            Self::Pa => "pa",
            Self::Ta => "ta",
            Self::Te => "te",
            Self::Gu => "gu",
            Self::Kn => "kn",
            Self::Ml => "ml",
            Self::Or => "or",
            Self::Si => "si",
            Self::Ar => "ar",
            Self::Fa => "fa",
            Self::Ur => "ur",
            Self::Ps => "ps",
            Self::Ru => "ru",
            Self::Uk => "uk",
            Self::Be => "be",
            Self::Bg => "bg",
            Self::Sr => "sr",
            Self::Kk => "kk",
            Self::Mn => "mn",
            Self::El => "el",
            Self::He => "he",
            Self::Am => "am",
            Self::Ka => "ka",
            Self::Hy => "hy",
        }
    }

    /// Whether this id represents a human natural language (excludes `Unknown` and `Code`).
    pub const fn is_natural(self) -> bool {
        !matches!(self, Self::Unknown | Self::Code)
    }

    /// Script family shared across languages using the same writing system.
    pub const fn script_family(self) -> ScriptFamily {
        match self {
            Self::Unknown => ScriptFamily::Unknown,
            Self::Code => ScriptFamily::Code,
            Self::En
            | Self::Pt
            | Self::Es
            | Self::Fr
            | Self::De
            | Self::It
            | Self::Id
            | Self::Vi
            | Self::Tr
            | Self::Pl
            | Self::Nl
            | Self::Ro
            | Self::Cs
            | Self::Sv
            | Self::Hu
            | Self::Fi
            | Self::Sw
            | Self::Tl
            | Self::Ha
            | Self::Yo
            | Self::Uz
            | Self::Az => ScriptFamily::Latin,
            Self::Zh | Self::Ja | Self::Ko => ScriptFamily::EastAsian,
            Self::Th | Self::Lo | Self::Km | Self::My => ScriptFamily::SoutheastAsian,
            Self::Hi
            | Self::Mr
            | Self::Ne
            | Self::Bn
            | Self::Pa
            | Self::Ta
            | Self::Te
            | Self::Gu
            | Self::Kn
            | Self::Ml
            | Self::Or
            | Self::Si => ScriptFamily::Indic,
            Self::Ar | Self::Fa | Self::Ur | Self::Ps => ScriptFamily::Arabic,
            Self::Ru | Self::Uk | Self::Be | Self::Bg | Self::Sr | Self::Kk | Self::Mn => {
                ScriptFamily::Cyrillic
            }
            Self::El | Self::He | Self::Am | Self::Ka | Self::Hy => ScriptFamily::Other,
        }
    }

    /// Whether this language is CJK or Southeast Asian unspaced script (`Zh/Ja/Ko/Th/Lo/Km/My`).
    pub const fn is_cjk_or_unspaced(self) -> bool {
        matches!(
            self,
            Self::Zh | Self::Ja | Self::Ko | Self::Th | Self::Lo | Self::Km | Self::My
        )
    }

    /// Parse a BCP-47 / ISO 639-1 tag such as `pt-BR`, `pt_PT`, `en-US`, `zh-Hans`, `fil`.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            return None;
        }
        let head = trimmed.split(['-', '_']).next().unwrap_or("");
        let mut lower = [0u8; 8];
        if head.len() > lower.len() {
            return None;
        }
        for (i, b) in head.bytes().enumerate() {
            lower[i] = b.to_ascii_lowercase();
        }
        let sub = core::str::from_utf8(&lower[..head.len()]).ok()?;
        Some(match sub {
            "code" => Self::Code,
            "en" => Self::En,
            "pt" => Self::Pt,
            "es" => Self::Es,
            "fr" => Self::Fr,
            "de" => Self::De,
            "it" => Self::It,
            "id" | "ms" => Self::Id,
            "vi" => Self::Vi,
            "tr" => Self::Tr,
            "pl" => Self::Pl,
            "nl" => Self::Nl,
            "ro" => Self::Ro,
            "cs" => Self::Cs,
            "sv" => Self::Sv,
            "hu" => Self::Hu,
            "fi" => Self::Fi,
            "sw" => Self::Sw,
            "tl" | "fil" => Self::Tl,
            "ha" => Self::Ha,
            "yo" => Self::Yo,
            "uz" => Self::Uz,
            "az" => Self::Az,
            "zh" => Self::Zh,
            "ja" => Self::Ja,
            "ko" => Self::Ko,
            "th" => Self::Th,
            "lo" => Self::Lo,
            "km" => Self::Km,
            "my" => Self::My,
            "hi" => Self::Hi,
            "mr" => Self::Mr,
            "ne" => Self::Ne,
            "bn" => Self::Bn,
            "pa" => Self::Pa,
            "ta" => Self::Ta,
            "te" => Self::Te,
            "gu" => Self::Gu,
            "kn" => Self::Kn,
            "ml" => Self::Ml,
            "or" => Self::Or,
            "si" => Self::Si,
            "ar" => Self::Ar,
            "fa" => Self::Fa,
            "ur" => Self::Ur,
            "ps" => Self::Ps,
            "ru" => Self::Ru,
            "uk" => Self::Uk,
            "be" => Self::Be,
            "bg" => Self::Bg,
            "sr" => Self::Sr,
            "kk" => Self::Kk,
            "mn" => Self::Mn,
            "el" => Self::El,
            "he" | "iw" => Self::He,
            "am" => Self::Am,
            "ka" => Self::Ka,
            "hy" => Self::Hy,
            _ => return None,
        })
    }
}

/// Broad writing-system family for cross-script / same-script ranking signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScriptFamily {
    Unknown,
    Code,
    Latin,
    EastAsian,
    SoutheastAsian,
    Indic,
    Arabic,
    Cyrillic,
    Other,
}

/// Result of language detection for a chunk or query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LangDetection {
    pub lang: LangId,
    /// Confidence in 0..=255 (Q0.8).
    pub confidence_q8: u8,
    pub flags: u8,
}

#[derive(Default)]
struct ScriptCounts {
    latin: u32,
    han: u32,
    kana: u32,
    hangul: u32,
    thai: u32,
    lao: u32,
    khmer: u32,
    myanmar: u32,
    devanagari: u32,
    bengali: u32,
    gurmukhi: u32,
    gujarati: u32,
    oriya: u32,
    tamil: u32,
    telugu: u32,
    kannada: u32,
    malayalam: u32,
    sinhala: u32,
    arabic: u32,
    cyrillic: u32,
    greek: u32,
    hebrew: u32,
    ethiopic: u32,
    georgian: u32,
    armenian: u32,
    total_letters: u32,
}

impl ScriptCounts {
    fn count(text: &str) -> Self {
        let mut s = Self::default();
        for ch in text.chars() {
            let c = ch as u32;
            if !ch.is_alphabetic() {
                continue;
            }
            s.total_letters += 1;
            match c {
                0x0041..=0x024F | 0x1E00..=0x1EFF => s.latin += 1,
                0x3040..=0x30FF | 0x31F0..=0x31FF => s.kana += 1,
                0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => s.hangul += 1,
                0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2B73F => s.han += 1,
                0x0E00..=0x0E7F => s.thai += 1,
                0x0E80..=0x0EFF => s.lao += 1,
                0x1780..=0x17FF => s.khmer += 1,
                0x1000..=0x109F => s.myanmar += 1,
                0x0900..=0x097F => s.devanagari += 1,
                0x0980..=0x09FF => s.bengali += 1,
                0x0A00..=0x0A7F => s.gurmukhi += 1,
                0x0A80..=0x0AFF => s.gujarati += 1,
                0x0B00..=0x0B7F => s.oriya += 1,
                0x0B80..=0x0BFF => s.tamil += 1,
                0x0C00..=0x0C7F => s.telugu += 1,
                0x0C80..=0x0CFF => s.kannada += 1,
                0x0D00..=0x0D7F => s.malayalam += 1,
                0x0D80..=0x0DFF => s.sinhala += 1,
                0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF => s.arabic += 1,
                0x0400..=0x052F => s.cyrillic += 1,
                0x0370..=0x03FF | 0x1F00..=0x1FFF => s.greek += 1,
                0x0590..=0x05FF => s.hebrew += 1,
                0x1200..=0x137F => s.ethiopic += 1,
                0x10A0..=0x10FF => s.georgian += 1,
                0x0530..=0x058F => s.armenian += 1,
                _ => {}
            }
        }
        s
    }
}

fn looks_like_code(text: &str) -> bool {
    if text.len() < 12 {
        return false;
    }
    let bytes = text.as_bytes();
    let mut syntax_chars = 0usize;
    let mut words = 0usize;
    let mut in_word = false;
    for &b in bytes {
        if matches!(
            b,
            b'{' | b'}' | b';' | b'[' | b']' | b'=' | b'<' | b'>' | b'_'
        ) {
            syntax_chars += 1;
        }
        if b.is_ascii_alphanumeric() {
            if !in_word {
                words += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    let mut code_markers = 0usize;
    for marker in [
        "::", "->", "=>", "fn ", "pub ", "let ", "const ", "import ", "export ", "#include",
        "def ", "class ", "return ", "struct ", "impl ", "async ", "await ",
    ] {
        if text.contains(marker) {
            code_markers += 1;
        }
    }
    let non_ascii_letters = text
        .chars()
        .filter(|c| !c.is_ascii() && c.is_alphabetic())
        .count();
    if non_ascii_letters >= 4 && code_markers == 0 {
        return false;
    }
    (code_markers >= 2 && syntax_chars >= 2)
        || (syntax_chars >= 6 && syntax_chars * 10 >= words.max(1) * 4 && non_ascii_letters == 0)
}

/// Detect the primary language of a chunk body.
pub fn detect(bytes: &[u8]) -> LangDetection {
    detect_inner(bytes, false)
}

/// Detect the language of a short user query (disables source-code heuristic).
pub fn detect_query(bytes: &[u8]) -> LangDetection {
    detect_inner(bytes, true)
}

fn detect_inner(bytes: &[u8], is_query: bool) -> LangDetection {
    let Ok(raw) = core::str::from_utf8(bytes) else {
        return LangDetection::default();
    };
    let text = raw.trim();
    if text.is_empty() {
        return LangDetection::default();
    }

    if !is_query && looks_like_code(text) {
        return LangDetection {
            lang: LangId::Code,
            confidence_q8: 220,
            flags: LANG_FLAG_CODE_HEAVY,
        };
    }

    let sc = ScriptCounts::count(text);
    if sc.total_letters == 0 {
        return LangDetection::default();
    }

    // Layer 1: Unique / strongly diagnostic scripts.
    if sc.kana > 0 && (sc.kana + sc.han) * 2 >= sc.total_letters {
        return LangDetection {
            lang: LangId::Ja,
            confidence_q8: 245,
            flags: 0,
        };
    }
    if sc.hangul * 3 >= sc.total_letters {
        return LangDetection {
            lang: LangId::Ko,
            confidence_q8: 245,
            flags: 0,
        };
    }
    if sc.han > 0 && sc.han * 2 >= sc.total_letters && sc.kana == 0 && sc.hangul == 0 {
        return LangDetection {
            lang: LangId::Zh,
            confidence_q8: 240,
            flags: 0,
        };
    }

    let unique_scripts: &[(u32, LangId)] = &[
        (sc.thai, LangId::Th),
        (sc.lao, LangId::Lo),
        (sc.khmer, LangId::Km),
        (sc.myanmar, LangId::My),
        (sc.bengali, LangId::Bn),
        (sc.gurmukhi, LangId::Pa),
        (sc.gujarati, LangId::Gu),
        (sc.oriya, LangId::Or),
        (sc.tamil, LangId::Ta),
        (sc.telugu, LangId::Te),
        (sc.kannada, LangId::Kn),
        (sc.malayalam, LangId::Ml),
        (sc.sinhala, LangId::Si),
        (sc.greek, LangId::El),
        (sc.hebrew, LangId::He),
        (sc.ethiopic, LangId::Am),
        (sc.georgian, LangId::Ka),
        (sc.armenian, LangId::Hy),
    ];
    for &(count, lang) in unique_scripts {
        if count * 2 >= sc.total_letters {
            return LangDetection {
                lang,
                confidence_q8: 245,
                flags: 0,
            };
        }
    }

    // Layer 2: Shared scripts.
    if sc.arabic * 2 >= sc.total_letters {
        return detect_arabic(text);
    }
    if sc.cyrillic * 2 >= sc.total_letters {
        return detect_cyrillic(text);
    }
    if sc.devanagari * 2 >= sc.total_letters {
        return detect_devanagari(text);
    }
    if sc.latin * 2 >= sc.total_letters {
        return detect_latin(text, is_query);
    }

    LangDetection::default()
}

fn detect_arabic(text: &str) -> LangDetection {
    let mut fa = 0i32;
    let mut ur = 0i32;
    let mut ps = 0i32;
    let mut ar = 2i32;

    for ch in text.chars() {
        match ch {
            'پ' | 'چ' | 'ژ' | 'گ' => {
                fa += 8;
                ur += 6;
            }
            'ی' | 'ک' => {
                fa += 3;
                ur += 3;
            }
            'ٹ' | 'ڈ' | 'ڑ' | 'ے' | 'ں' | 'ہ' | 'ھ' => ur += 10,
            'ټ' | 'ډ' | 'ړ' | 'ږ' | 'ښ' | 'ځ' | 'څ' | 'ڼ' | 'ۍ' | 'ې' => ps += 14,
            'ة' | 'ى' | 'أ' | 'إ' | 'آ' | 'ء' => ar += 4,
            _ => {}
        }
    }
    for w in ["است", "می", "های", "این", "برای", "که", "را", "شد"] {
        if text.contains(w) {
            fa += 6;
        }
    }
    for w in ["ہے", "ہیں", "اور", "میں", "کے", "کا", "کی", "کو"] {
        if text.contains(w) {
            ur += 8;
        }
    }
    for w in ["في", "من", "على", "إلى", "هذا", "التي", "الذي", "ال", "عن"]
    {
        if text.contains(w) {
            ar += 4;
        }
    }

    let scores = [
        (LangId::Ar, ar),
        (LangId::Fa, fa),
        (LangId::Ur, ur),
        (LangId::Ps, ps),
    ];
    pick_winner(&scores, 0)
}

fn detect_cyrillic(text: &str) -> LangDetection {
    let lower = text.to_lowercase();
    let mut ru = 2i32;
    let mut uk = 0i32;
    let mut be = 0i32;
    let mut bg = 0i32;
    let mut sr = 0i32;
    let mut kk = 0i32;
    let mut mn = 0i32;

    for ch in lower.chars() {
        match ch {
            'ї' | 'є' | 'ґ' => uk += 14,
            'і' => {
                uk += 6;
                be += 6;
                kk += 4;
            }
            'ў' => be += 16,
            'ђ' | 'ћ' | 'љ' | 'њ' | 'џ' | 'ј' => sr += 14,
            'ә' | 'ғ' | 'қ' | 'ң' | 'ұ' | 'ү' | 'һ' => kk += 14,
            'ө' => {
                kk += 8;
                mn += 10;
            }
            'ъ' => bg += 5,
            'ы' | 'э' | 'ё' => ru += 5,
            'щ' => {
                ru += 2;
                bg += 4;
            }
            _ => {}
        }
    }
    for w in ["и", "в", "не", "на", "что", "это", "для", "как", "по"] {
        if has_word_unicode(&lower, w) {
            ru += 5;
        }
    }
    for w in ["ще", "съм", "българия", "които", "защо", "много", "това"]
    {
        if has_word_unicode(&lower, w) {
            bg += 10;
        }
    }
    for w in ["що", "який", "це", "але", "від", "про", "при", "як"] {
        if has_word_unicode(&lower, w) {
            uk += 8;
        }
    }
    for w in ["бид", "байна", "энэ", "бол", "гэдэг", "тухай"] {
        if has_word_unicode(&lower, w) {
            mn += 12;
        }
    }

    let scores = [
        (LangId::Ru, ru),
        (LangId::Uk, uk),
        (LangId::Be, be),
        (LangId::Bg, bg),
        (LangId::Sr, sr),
        (LangId::Kk, kk),
        (LangId::Mn, mn),
    ];
    pick_winner(&scores, 0)
}

fn detect_devanagari(text: &str) -> LangDetection {
    let mut hi = 2i32;
    let mut mr = 0i32;
    let mut ne = 0i32;

    if text.contains('ळ') {
        mr += 14;
    }
    for w in ["आहे", "आहेत", "नाही", "म्हणून", "आणि", "मराठी", "यांनी"]
    {
        if text.contains(w) {
            mr += 10;
        }
    }
    for w in ["छ", "छन्", "गर्न", "भएको", "नेपाल", "रहेको", "होइन"]
    {
        if text.contains(w) {
            ne += 10;
        }
    }
    for w in ["है", "हैं", "और", "में", "के", "की", "का", "नहीं", "कैसे"]
    {
        if text.contains(w) {
            hi += 6;
        }
    }

    let scores = [(LangId::Hi, hi), (LangId::Mr, mr), (LangId::Ne, ne)];
    pick_winner(&scores, 0)
}

fn has_word_unicode(lower: &str, target: &str) -> bool {
    lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w == target)
}

const LATIN_LANGS: &[LangId] = &[
    LangId::En,
    LangId::Pt,
    LangId::Es,
    LangId::Fr,
    LangId::De,
    LangId::It,
    LangId::Id,
    LangId::Vi,
    LangId::Tr,
    LangId::Pl,
    LangId::Nl,
    LangId::Ro,
    LangId::Cs,
    LangId::Sv,
    LangId::Hu,
    LangId::Fi,
    LangId::Sw,
    LangId::Tl,
    LangId::Ha,
    LangId::Yo,
    LangId::Uz,
    LangId::Az,
];

fn latin_slot(lang: LangId) -> Option<usize> {
    LATIN_LANGS.iter().position(|&l| l == lang)
}

struct LatinProfile {
    lang: LangId,
    words: &'static [&'static str],
    trigrams: &'static [&'static str],
}

const LATIN_PROFILES: &[LatinProfile] = &[
    LatinProfile {
        lang: LangId::En,
        words: &[
            "the", "and", "of", "to", "in", "is", "for", "that", "with", "this", "are", "from",
            "why", "how", "what", "where", "when", "does", "did", "was", "were", "have", "has",
            "not", "you", "your", "can", "will", "about", "which",
        ],
        trigrams: &[
            "the", "ing", "and", "ion", "tio", "ent", "ati", "for", "her", "ter", "tha", "ere",
            "ate", "his", "con", "ver",
        ],
    },
    LatinProfile {
        lang: LangId::Pt,
        words: &[
            "de",
            "do",
            "da",
            "dos",
            "das",
            "em",
            "no",
            "na",
            "nos",
            "nas",
            "um",
            "uma",
            "uns",
            "umas",
            "para",
            "com",
            "por",
            "não",
            "nao",
            "que",
            "como",
            "onde",
            "quando",
            "porque",
            "qual",
            "quais",
            "você",
            "voce",
            "está",
            "são",
            "sao",
            "foi",
            "fatura",
            "relatório",
            "relatorio",
            "configuração",
            "também",
            "tambem",
            "então",
            "entao",
            "sobre",
            "pelo",
            "pela",
            "mais",
            "muito",
            "sem",
            "isso",
            "isto",
        ],
        trigrams: &[
            "ção", "çõe", "ões", "ãos", "não", "ent", "ara", "par", "com", "que", "ado", "ida",
            "inh", "lho", "nha", "est", "dos", "das",
        ],
    },
    LatinProfile {
        lang: LangId::Es,
        words: &[
            "el", "la", "los", "las", "un", "una", "del", "en", "por", "para", "con", "que", "es",
            "son", "está", "como", "cómo", "donde", "dónde", "cuando", "porque", "pero", "más",
            "sin", "sobre", "también", "muy", "entre", "desde", "todo", "esta", "este",
        ],
        trigrams: &[
            "ció", "ión", "ent", "est", "los", "las", "que", "con", "par", "del", "ada", "ado",
            "ido", "ero", "ien", "ue ",
        ],
    },
    LatinProfile {
        lang: LangId::Fr,
        words: &[
            "le", "la", "les", "des", "du", "un", "une", "et", "est", "dans", "pour", "avec",
            "sur", "pas", "que", "qui", "nous", "vous", "mais", "sont", "cette", "cet", "aux",
            "comment", "pourquoi", "où", "quand", "très", "être", "avoir",
        ],
        trigrams: &[
            "ent", "les", "des", "ion", "ait", "ous", "our", "que", "pou", "dans", "eau", "eux",
            "ement", "ant",
        ],
    },
    LatinProfile {
        lang: LangId::De,
        words: &[
            "der", "die", "das", "und", "ist", "in", "den", "von", "zu", "mit", "für", "auf",
            "nicht", "ein", "eine", "einer", "dem", "des", "wie", "warum", "wann", "wo", "sind",
            "wird", "auch", "noch", "aber", "oder", "über",
        ],
        trigrams: &[
            "der", "die", "und", "ich", "ein", "sch", "che", "ung", "gen", "ver", "ber", "eit",
            "ter", "auf", "mit",
        ],
    },
    LatinProfile {
        lang: LangId::It,
        words: &[
            "il", "lo", "la", "gli", "le", "un", "una", "di", "del", "della", "che", "non", "per",
            "con", "sono", "come", "dove", "quando", "perché", "anche", "questo", "questa", "nel",
            "nella", "più", "dal", "dalla",
        ],
        trigrams: &[
            "che", "per", "zio", "one", "ell", "lla", "gli", "con", "ent", "ato", "ita", "del",
            "non", "chi",
        ],
    },
    LatinProfile {
        lang: LangId::Id,
        words: &[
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
            "ada",
            "adalah",
            "pada",
            "juga",
            "akan",
            "bisa",
            "atau",
            "dalam",
            "bagaimana",
            "mengapa",
            "kapan",
            "dimana",
            "mereka",
            "kami",
            "kita",
            "sudah",
            "saya",
        ],
        trigrams: &[
            "ang", "yan", "kan", "ber", "men", "pen", "nya", "dan", "ter", "ada", "ata", "eng",
            "tid", "dak",
        ],
    },
    LatinProfile {
        lang: LangId::Vi,
        words: &[
            "của", "và", "là", "trong", "cho", "không", "có", "được", "các", "những", "này", "khi",
            "như", "về", "từ", "tại", "với", "người", "cách", "làm", "sao", "để",
        ],
        trigrams: &[
            "ng ", "nh ", "ch ", "khô", "ông", "của", "ười", "ược", "тро", "nhữ", "iến", "ành",
        ],
    },
    LatinProfile {
        lang: LangId::Tr,
        words: &[
            "ve",
            "bir",
            "bu",
            "için",
            "ile",
            "olan",
            "olarak",
            "gibi",
            "daha",
            "nasıl",
            "neden",
            "nerede",
            "ne",
            "var",
            "yok",
            "ama",
            "veya",
            "çok",
            "kadar",
            "üzerinde",
        ],
        trigrams: &[
            "lar", "ler", "bir", "ini", "yor", "dak", "dek", "iç", "ğ", "ş", "ı", "üz", "eri",
            "ara",
        ],
    },
    LatinProfile {
        lang: LangId::Pl,
        words: &[
            "i", "w", "na", "z", "do", "nie", "się", "jest", "to", "że", "jak", "dlaczego",
            "gdzie", "kiedy", "dla", "od", "przez", "oraz", "ale", "czy", "są", "być",
        ],
        trigrams: &[
            "nie", "prz", "rze", "czy", "jest", "się", "dzi", "ści", "owa", "ego", "ych", "wie",
        ],
    },
    LatinProfile {
        lang: LangId::Nl,
        words: &[
            "de", "het", "een", "van", "en", "in", "op", "voor", "met", "is", "dat", "dit", "niet",
            "zijn", "aan", "hoe", "waarom", "wanneer", "waar", "ook", "maar", "omdat",
        ],
        trigrams: &[
            "een", "het", "van", "aar", "oor", "ijd", "sch", "aan", "ver", "ing", "ijk", "die",
        ],
    },
    LatinProfile {
        lang: LangId::Ro,
        words: &[
            "și", "în", "de", "la", "cu", "pe", "din", "pentru", "care", "este", "sunt", "sau",
            "cum", "unde", "când", "mai", "fost", "această", "acest", "nu",
        ],
        trigrams: &[
            "rea", "ent", "are", "lor", "din", "pen", "ntr", "est", "eșt", "ție", "ând",
        ],
    },
    LatinProfile {
        lang: LangId::Cs,
        words: &[
            "a", "v", "na", "se", "je", "to", "pro", "s", "z", "do", "že", "jak", "proč", "kde",
            "kdy", "ale", "nebo", "jsou", "není", "jako", "také",
        ],
        trigrams: &[
            "pro", "pre", "pře", "ost", "ní ", "ení", "ová", "jak", "kte", "ter",
        ],
    },
    LatinProfile {
        lang: LangId::Sv,
        words: &[
            "och", "att", "det", "som", "är", "på", "för", "med", "till", "av", "inte", "om",
            "har", "var", "hur", "varför", "när", "från", "eller", "men", "ett", "kan", "vi", "i",
            "en",
        ],
        trigrams: &[
            "och", "att", "det", "för", "som", "ing", "ade", "het", "lla", "med", "var", "ern",
        ],
    },
    LatinProfile {
        lang: LangId::Hu,
        words: &[
            "a", "az", "és", "hogy", "nem", "egy", "van", "is", "mint", "vagy", "de", "mert",
            "miért", "hogyan", "hol", "mikor", "ezt", "azt", "volt", "lesz",
        ],
        trigrams: &[
            "ogy", "hog", "egy", "nak", "nek", "ban", "ben", "ség", "val", "vel", "ért",
        ],
    },
    LatinProfile {
        lang: LangId::Fi,
        words: &[
            "ja", "on", "ei", "että", "se", "kun", "mutta", "tai", "kuin", "miten", "miksi",
            "missä", "milloin", "oli", "ole", "ovat", "myös", "tämä", "sen",
        ],
        trigrams: &[
            "tta", "ttä", "ssa", "ssä", "sta", "stä", "lla", "llä", "nen", "ise", "min",
        ],
    },
    LatinProfile {
        lang: LangId::Sw,
        words: &[
            "na", "ya", "wa", "kwa", "katika", "ni", "la", "za", "au", "lakini", "kama", "hii",
            "hiyo", "watu", "kuwa", "kwamba", "vipi", "wapi", "lini", "kwanini",
        ],
        trigrams: &[
            "kwa", "ika", "kat", "ati", "ana", "amb", "mba", "waf", "hii", "ngu",
        ],
    },
    LatinProfile {
        lang: LangId::Tl,
        words: &[
            "ang", "ng", "sa", "na", "at", "ay", "mga", "ito", "iyan", "para", "hindi", "oo",
            "bakit", "paano", "saan", "kailan", "kung", "dahil", "pero", "naman",
        ],
        trigrams: &[
            "ang", "mga", "nag", "pag", "hin", "ind", "aan", "ung", "ino", "ano",
        ],
    },
    LatinProfile {
        lang: LangId::Ha,
        words: &[
            "da", "na", "ne", "ce", "ba", "a", "su", "ya", "ta", "wani", "wata", "cikin", "don",
            "saboda", "yaya", "ina", "yaushe", "kuma", "amma",
        ],
        trigrams: &["iki", "cik", "abo", "bod", "yan", "wan", "kuma", "ina"],
    },
    LatinProfile {
        lang: LangId::Yo,
        words: &[
            "ti", "ni", "si", "ati", "fun", "ko", "ki", "ṣe", "bi", "nitori", "bawo", "nibo",
            "igba", "awọn", "ẹ", "ọ",
        ],
        trigrams: &["ṣe", "awọ", "nit", "ori", "fun", "ati", "nibo", "bawo"],
    },
    LatinProfile {
        lang: LangId::Uz,
        words: &[
            "va", "bu", "uchun", "bilan", "ham", "edi", "bir", "ekan", "qanday", "nega", "qayerda",
            "qachon", "bo‘lib", "bo'lib", "yo‘q", "bor",
        ],
        trigrams: &[
            "uch", "chu", "hun", "lan", "bil", "gan", "lar", "qan", "day",
        ],
    },
    LatinProfile {
        lang: LangId::Az,
        words: &[
            "və", "bu", "bir", "üçün", "ilə", "olan", "kimi", "daha", "necə", "niyə", "harada",
            "nə", "var", "yox", "amma", "əgər", "çox",
        ],
        trigrams: &["üçü", "çün", "lər", "lar", "ını", "ini", "nec", "har"],
    },
];

fn detect_latin(text: &str, is_query: bool) -> LangDetection {
    let lower = text.to_lowercase();
    let mut scores = [0i32; LATIN_LANGS.len()];
    let mut pt_br_markers = 0i32;
    let mut pt_pt_markers = 0i32;

    // Diagnostic diacritics and unique character signals.
    for ch in lower.chars() {
        match ch {
            'ã' | 'õ' => {
                if let Some(i) = latin_slot(LangId::Pt) {
                    scores[i] += 14;
                }
            }
            'ç' => {
                if let Some(i) = latin_slot(LangId::Pt) {
                    scores[i] += 6;
                }
                if let Some(i) = latin_slot(LangId::Fr) {
                    scores[i] += 4;
                }
                if let Some(i) = latin_slot(LangId::Tr) {
                    scores[i] += 4;
                }
            }
            'ñ' | '¿' | '¡' => {
                if let Some(i) = latin_slot(LangId::Es) {
                    scores[i] += 16;
                }
            }
            'œ' | 'ù' | 'û' | 'è' => {
                if let Some(i) = latin_slot(LangId::Fr) {
                    scores[i] += 8;
                }
            }
            'ß' => {
                if let Some(i) = latin_slot(LangId::De) {
                    scores[i] += 16;
                }
            }
            'ä' | 'ö' => {
                if let Some(i) = latin_slot(LangId::De) {
                    scores[i] += 5;
                }
                if let Some(i) = latin_slot(LangId::Fi) {
                    scores[i] += 5;
                }
                if let Some(i) = latin_slot(LangId::Sv) {
                    scores[i] += 5;
                }
                if let Some(i) = latin_slot(LangId::Hu) {
                    scores[i] += 4;
                }
            }
            'ü' => {
                if let Some(i) = latin_slot(LangId::De) {
                    scores[i] += 6;
                }
                if let Some(i) = latin_slot(LangId::Tr) {
                    scores[i] += 4;
                }
                if let Some(i) = latin_slot(LangId::Hu) {
                    scores[i] += 4;
                }
            }
            'å' => {
                if let Some(i) = latin_slot(LangId::Sv) {
                    scores[i] += 14;
                }
            }
            'ă' | 'đ' | 'ơ' | 'ư' | 'ệ' | 'ề' | 'ậ' | 'ồ' | 'ờ' | 'ử' | 'ữ' | 'ả' | 'ạ' => {
                if let Some(i) = latin_slot(LangId::Vi) {
                    scores[i] += 14;
                }
            }
            'ğ' | 'ı' | 'ş' => {
                if let Some(i) = latin_slot(LangId::Tr) {
                    scores[i] += 14;
                }
            }
            'ə' => {
                if let Some(i) = latin_slot(LangId::Az) {
                    scores[i] += 16;
                }
            }
            'ł' | 'ń' | 'ś' | 'ź' | 'ż' | 'ą' | 'ę' => {
                if let Some(i) = latin_slot(LangId::Pl) {
                    scores[i] += 14;
                }
            }
            'ș' | 'ț' => {
                if let Some(i) = latin_slot(LangId::Ro) {
                    scores[i] += 16;
                }
            }
            'ř' | 'ě' | 'ů' | 'č' => {
                if let Some(i) = latin_slot(LangId::Cs) {
                    scores[i] += 14;
                }
            }
            'ő' | 'ű' => {
                if let Some(i) = latin_slot(LangId::Hu) {
                    scores[i] += 16;
                }
            }
            'ẹ' | 'ọ' | 'ṣ' => {
                if let Some(i) = latin_slot(LangId::Yo) {
                    scores[i] += 16;
                }
            }
            _ => {}
        }
    }

    // PT-BR vs PT-PT optional variant signals (both classify as LangId::Pt).
    for br in [
        "você",
        "voce",
        "vocês",
        "arquivo",
        "arquivos",
        "celular",
        "ônibus",
        "relatório",
        "fatura",
        "projeto",
        "atualização",
        "usuário",
        "tela",
        "configuração",
        "está",
        "tá",
        "pra",
        "brasileiro",
        "brasil",
        "reais",
        "r$",
    ] {
        if has_word_unicode(&lower, br) {
            pt_br_markers += 2;
        }
    }
    for pt in [
        "ficheiro",
        "ficheiros",
        "ecrã",
        "telemóvel",
        "autocarro",
        "comboio",
        "actualização",
        "utilizador",
        "facto",
        "portugal",
        "lisboa",
    ] {
        if has_word_unicode(&lower, pt) {
            pt_pt_markers += 2;
        }
    }

    // Word matches (weighted higher for short queries too).
    let word_weight = if is_query { 9 } else { 7 };
    for word in lower.split(|c: char| !c.is_alphabetic()) {
        if word.is_empty() {
            continue;
        }
        for profile in LATIN_PROFILES {
            if profile.words.contains(&word)
                && let Some(idx) = latin_slot(profile.lang)
            {
                scores[idx] += word_weight;
            }
        }
    }

    // Trigram matches on character stream (captures morphology like -ção, -ing, -ung).
    let padded = alloc::format!(" {lower} ");
    let chars: Vec<char> = padded.chars().collect();
    if chars.len() >= 3 {
        let mut tri = String::with_capacity(12);
        for w in chars.windows(3) {
            tri.clear();
            tri.push(w[0]);
            tri.push(w[1]);
            tri.push(w[2]);
            for profile in LATIN_PROFILES {
                if profile.trigrams.contains(&tri.as_str())
                    && let Some(idx) = latin_slot(profile.lang)
                {
                    scores[idx] += 3;
                }
            }
        }
    }

    // Slight tie-breaker for English when ASCII-only technical words leave scores zero.
    let pairs: Vec<(LangId, i32)> = LATIN_LANGS.iter().copied().zip(scores).collect();
    let mut det = pick_winner(&pairs, 0);
    if det.lang == LangId::Pt && pt_br_markers > pt_pt_markers {
        det.flags |= LANG_FLAG_PT_BR;
    }
    det
}

fn pick_winner(scores: &[(LangId, i32)], base_flags: u8) -> LangDetection {
    let mut best_lang = LangId::Unknown;
    let mut best_score = 0i32;
    let mut second_score = 0i32;

    for &(lang, score) in scores {
        if score > best_score {
            second_score = best_score;
            best_score = score;
            best_lang = lang;
        } else if score > second_score {
            second_score = score;
        }
    }

    if best_score <= 0 {
        return LangDetection::default();
    }

    let margin = best_score - second_score;
    let mut flags = base_flags;
    if second_score > 0 && margin * 4 < best_score {
        flags |= LANG_FLAG_MIXED;
    }
    let conf = if margin >= 20 {
        245
    } else {
        ((margin * 220 / best_score.max(1)).clamp(90, 240)) as u8
    };
    LangDetection {
        lang: best_lang,
        confidence_q8: conf,
        flags,
    }
}

/// Aggregated language distribution across an indexed corpus.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LangProfile {
    /// Natural languages sorted descending by chunk count (tie-broken by `LangId`).
    pub counts: Vec<(LangId, u64)>,
    /// Number of chunks classified as source code.
    pub code_chunks: u64,
    /// Total chunks inspected.
    pub total_chunks: u64,
}

impl LangProfile {
    /// Build a profile from `(lang, weight)` pairs (for example `(chunk.lang, 1)`).
    pub fn from_pairs(items: impl IntoIterator<Item = (LangId, u64)>) -> Self {
        let mut counts: Vec<(LangId, u64)> = Vec::new();
        let mut code_chunks = 0u64;
        let mut total_chunks = 0u64;

        for (lang, weight) in items {
            let w = weight.max(1);
            total_chunks = total_chunks.saturating_add(w);
            if lang == LangId::Code {
                code_chunks = code_chunks.saturating_add(w);
                continue;
            }
            if !lang.is_natural() {
                continue;
            }
            match counts.iter_mut().find(|(l, _)| *l == lang) {
                Some((_, c)) => *c = c.saturating_add(w),
                None => counts.push((lang, w)),
            }
        }

        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Self {
            counts,
            code_chunks,
            total_chunks,
        }
    }

    /// Natural-language chunks total (excluding `Code` and `Unknown`).
    pub fn natural_total(&self) -> u64 {
        self.counts.iter().map(|(_, c)| *c).sum()
    }

    /// Majority natural language in the corpus, if any natural-language chunks exist.
    pub fn majority(&self) -> Option<LangId> {
        self.counts.first().map(|(l, _)| *l)
    }

    /// Share of `lang` among natural-language chunks, in permille (0..=1000).
    pub fn share_permille(&self, lang: LangId) -> u16 {
        let total = self.natural_total();
        if total == 0 {
            return 0;
        }
        let count = self
            .counts
            .iter()
            .find(|(l, _)| *l == lang)
            .map(|(_, c)| *c)
            .unwrap_or(0);
        ((count * 1000) / total) as u16
    }

    /// Detected natural languages meeting at least `min_permille` share, in descending order.
    pub fn detected_order(&self, min_permille: u16) -> Vec<LangId> {
        let total = self.natural_total();
        if total == 0 {
            return Vec::new();
        }
        self.counts
            .iter()
            .filter(|(_, count)| ((*count * 1000) / total) >= u64::from(min_permille))
            .map(|(lang, _)| *lang)
            .collect()
    }

    /// Serialize to a simple deterministic TSV document.
    pub fn encode_tsv(&self) -> String {
        let mut out = String::new();
        out.push_str("# rgy-lang-profile v1\n");
        out.push_str(&alloc::format!("total\t{}\n", self.total_chunks));
        out.push_str(&alloc::format!("code\t{}\n", self.code_chunks));
        for &(lang, count) in &self.counts {
            out.push_str(&alloc::format!("lang\t{}\t{}\n", lang.code(), count));
        }
        out
    }

    /// Deserialize from TSV written by [`Self::encode_tsv`].
    pub fn decode_tsv(text: &str) -> Self {
        let mut total_chunks = 0u64;
        let mut code_chunks = 0u64;
        let mut counts: Vec<(LangId, u64)> = Vec::new();

        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split('\t');
            match parts.next() {
                Some("total") => {
                    if let Some(v) = parts.next().and_then(|s| s.parse::<u64>().ok()) {
                        total_chunks = v;
                    }
                }
                Some("code") => {
                    if let Some(v) = parts.next().and_then(|s| s.parse::<u64>().ok()) {
                        code_chunks = v;
                    }
                }
                Some("lang") => {
                    let Some(tag) = parts.next() else {
                        continue;
                    };
                    let Some(count) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
                        continue;
                    };
                    if let Some(lang) = LangId::from_tag(tag)
                        && lang.is_natural()
                    {
                        match counts.iter_mut().find(|(l, _)| *l == lang) {
                            Some((_, c)) => *c = c.saturating_add(count),
                            None => counts.push((lang, count)),
                        }
                    }
                }
                _ => {}
            }
        }
        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Self {
            counts,
            code_chunks,
            total_chunks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_brazilian_portuguese_and_distinguishes_from_spanish() {
        let pt = "Não foi possível abrir o relatório de configuração do projeto no arquivo de faturamento.".as_bytes();
        let det = detect(pt);
        assert_eq!(det.lang, LangId::Pt);
        assert_ne!(det.flags & LANG_FLAG_PT_BR, 0);

        let es = "¿Cómo podemos configurar el informe de facturación para los usuarios en español?"
            .as_bytes();
        assert_eq!(detect(es).lang, LangId::Es);
    }

    #[test]
    fn detects_english_french_german_italian_and_other_latin_languages() {
        let cases: &[(&str, LangId)] = &[
            (
                "Why did the Samba share stop mounting after the server reboot?",
                LangId::En,
            ),
            (
                "Comment configurer le serveur pour les utilisateurs avec cette clé ?",
                LangId::Fr,
            ),
            (
                "Warum funktioniert die Verbindung mit dem Server nicht mehr?",
                LangId::De,
            ),
            (
                "Come possiamo configurare il server per gli utenti della rete?",
                LangId::It,
            ),
            (
                "Bagaimana cara mengatur konfigurasi jaringan untuk pengguna baru?",
                LangId::Id,
            ),
            (
                "Làm thế nào để cấu hình máy chủ cho người dùng trong mạng?",
                LangId::Vi,
            ),
            (
                "Sunucu yapılandırmasını kullanıcılar için nasıl düzenleyebiliriz?",
                LangId::Tr,
            ),
            (
                "Jak skonfigurować serwer dla użytkowników w naszej sieci?",
                LangId::Pl,
            ),
            (
                "Hoe kunnen we de server configureren voor de gebruikers?",
                LangId::Nl,
            ),
            (
                "Cum putem configura serverul pentru utilizatorii din rețea?",
                LangId::Ro,
            ),
            (
                "Jak můžeme nakonfigurovat server pro uživatele v síti?",
                LangId::Cs,
            ),
            (
                "Hur kan vi konfigurera servern för användarna i nätverket?",
                LangId::Sv,
            ),
            (
                "Hogyan tudjuk beállítani a szervert a felhasználók számára?",
                LangId::Hu,
            ),
            (
                "Miten voimme määrittää palvelimen käyttäjille verkossa?",
                LangId::Fi,
            ),
            (
                "Jinsi ya kusanidi seva kwa ajili ya watumiaji katika mtandao?",
                LangId::Sw,
            ),
            (
                "Paano natin i-configure ang server para sa mga gumagamit?",
                LangId::Tl,
            ),
        ];
        for &(text, expected) in cases {
            let det = detect(text.as_bytes());
            assert_eq!(det.lang, expected, "failed on: {text}");
        }
    }

    #[test]
    fn detects_major_non_latin_scripts_worldwide() {
        let cases: &[(&str, LangId)] = &[
            (
                "为什么服务器无法挂载共享文件夹？请检查网络配置。",
                LangId::Zh,
            ),
            (
                "サーバーの共有フォルダがマウントできない理由を確認してください。",
                LangId::Ja,
            ),
            (
                "서버의 공유 폴더가 마운트되지 않는 이유를 확인하세요.",
                LangId::Ko,
            ),
            ("ทำไมเซิร์ฟเวอร์ถึงไม่สามารถเชื่อมต่อโฟลเดอร์ที่แชร์ได้", LangId::Th),
            (
                "Почему сервер не может подключить общую папку в сети?",
                LangId::Ru,
            ),
            (
                "Чому сервер не може підключити спільну папку в мережі?",
                LangId::Uk,
            ),
            (
                "Защо сървърът не може да свърже споделената папка?",
                LangId::Bg,
            ),
            (
                "لماذا لا يستطيع الخادم الاتصال بالمجلد المشترك في الشبكة؟",
                LangId::Ar,
            ),
            (
                "چرا سرور نمی‌تواند پوشه اشتراکی را در شبکه متصل کند؟",
                LangId::Fa,
            ),
            (
                "سرور نیٹ ورک میں مشترکہ فولڈر سے منسلک کیوں نہیں ہو سکتا؟",
                LangId::Ur,
            ),
            ("सर्वर नेटवर्क में साझा फ़ोल्डर से क्यों नहीं जुड़ पा रहा है?", LangId::Hi),
            (
                "सर्व्हर नेटवर्कमध्ये शेअर केलेले फोल्डर का जोडत नाही आणि हे कसे तपासायचे?",
                LangId::Mr,
            ),
            (
                "কেন সার্ভার নেটওয়ার্কে শেয়ার করা ফোল্ডার সংযুক্ত করতে পারছে না?",
                LangId::Bn,
            ),
            (
                "நெட்வொர்க்கில் பகிரப்பட்ட கோப்புறையை ஏன் இணைக்க முடியவில்லை?",
                LangId::Ta,
            ),
            (
                "Πώς μπορούμε να ρυθμίσουμε τον διακομιστή για τους χρήστες;",
                LangId::El,
            ),
            ("למה השרת לא מצליח להתחבר לתיקייה המשותפת ברשת?", LangId::He),
            ("ሰርቨሩ የተጋራውን አቃፊ በአውታረ መረብ ላይ ለምን ማገናኘት አልቻለም?", LangId::Am),
        ];
        for &(text, expected) in cases {
            let det = detect(text.as_bytes());
            assert_eq!(det.lang, expected, "failed on: {text}");
        }
    }

    #[test]
    fn isolates_source_code_from_natural_language_counts() {
        let rust_code = br#"
            pub fn compute_hash(input: &[u8]) -> u64 {
                let mut acc: u64 = 0;
                for &b in input { acc = acc.wrapping_mul(31) ^ u64::from(b); }
                return acc;
            }
        "#;
        assert_eq!(detect(rust_code).lang, LangId::Code);
        // Short queries never trigger the source-code heuristic.
        assert_eq!(detect_query(b"como configurar").lang, LangId::Pt);
    }

    #[test]
    fn builds_and_round_trips_corpus_language_profile() {
        let profile = LangProfile::from_pairs([
            (LangId::Code, 100),
            (LangId::Pt, 60),
            (LangId::En, 30),
            (LangId::Es, 10),
        ]);
        assert_eq!(profile.majority(), Some(LangId::Pt));
        assert_eq!(profile.share_permille(LangId::Pt), 600);
        assert_eq!(profile.share_permille(LangId::En), 300);
        assert_eq!(
            profile.detected_order(50),
            vec![LangId::Pt, LangId::En, LangId::Es]
        );

        let tsv = profile.encode_tsv();
        let back = LangProfile::decode_tsv(&tsv);
        assert_eq!(back, profile);
    }

    #[test]
    fn parses_bcp47_tags_cleanly() {
        assert_eq!(LangId::from_tag("pt-BR"), Some(LangId::Pt));
        assert_eq!(LangId::from_tag("pt_PT"), Some(LangId::Pt));
        assert_eq!(LangId::from_tag("en-US"), Some(LangId::En));
        assert_eq!(LangId::from_tag("zh-Hans"), Some(LangId::Zh));
        assert_eq!(LangId::from_tag("fil"), Some(LangId::Tl));
        assert_eq!(LangId::from_tag("ms-MY"), Some(LangId::Id));
        assert_eq!(LangId::from_tag("unknown-tag"), None);
    }

    #[test]
    fn every_natural_language_maps_to_a_script_family() {
        assert_eq!(LangId::ALL_NATURAL.len(), 57);
        assert_eq!(LangId::Unknown.script_family(), ScriptFamily::Unknown);
        assert_eq!(LangId::Code.script_family(), ScriptFamily::Code);
        let mut unspaced_count = 0usize;
        for &lang in LangId::ALL_NATURAL {
            let fam = lang.script_family();
            assert!(
                !matches!(fam, ScriptFamily::Unknown | ScriptFamily::Code),
                "natural lang {lang:?} must map to a natural script family"
            );
            if lang.is_cjk_or_unspaced() {
                assert!(
                    matches!(fam, ScriptFamily::EastAsian | ScriptFamily::SoutheastAsian),
                    "unexpected unspaced lang {lang:?}"
                );
                unspaced_count += 1;
            }
        }
        assert_eq!(unspaced_count, 7);
    }
}
