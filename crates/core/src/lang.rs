// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic language detection and corpus language profiles.
//!
//! Pure `no_std` + `alloc` integer arithmetic: no external crate, no clock,
//! no hash map iteration. The same bytes produce the same [`LangDetection`]
//! on every host and target.
//!
//! # Two-layer design
//!
//! 1. **Script fast-path** — Unicode ranges that belong uniquely (or
//!    predominantly) to one language or a small script cluster (Japanese Kana,
//!    Korean Hangul, Han varieties, Thai/Isan, Lao, Khmer, Myanmar,
//!    Bengali/Assamese/Sylheti/Chittagonian/Rangpuri, Gurmukhi/Punjabi,
//!    Gujarati, Oriya, Tamil, Telugu, Kannada, Malayalam, Sinhala, Greek,
//!    Hebrew, Ethiopic Amharic/Tigrinya, Georgian, Armenian).
//! 2. **Shared-script discrimination** — compact static profiles of
//!    diagnostic characters, function words, and character trigrams covering
//!    all 126 natural languages across Latin, Arabic, Cyrillic, Devanagari,
//!    Han, Bengali-Assamese, Thai, and Ethiopic scripts.
//!
//! Source code is isolated as [`LangId::Code`] so English keywords in source
//! trees do not skew the natural-language majority profile of a user's
//! documents.

use alloc::string::String;
use alloc::vec::Vec;

pub use crate::lang_id::{LangId, ScriptFamily};

/// Bit flag: the chunk looks code-heavy even if mixed with comments/prose.
pub const LANG_FLAG_CODE_HEAVY: u8 = 1 << 0;
/// Bit flag: multiple languages had comparable scores in the chunk.
pub const LANG_FLAG_MIXED: u8 = 1 << 1;
/// Bit flag: Brazilian Portuguese lexical/orthographic markers dominated.
pub const LANG_FLAG_PT_BR: u8 = 1 << 2;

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
        return detect_han(text);
    }
    if sc.thai * 2 >= sc.total_letters {
        return detect_thai_script(text);
    }
    if sc.bengali * 2 >= sc.total_letters {
        return detect_bengali_script(text);
    }
    if sc.ethiopic * 2 >= sc.total_letters {
        return detect_ethiopic(text);
    }

    let unique_scripts: &[(u32, LangId)] = &[
        (sc.lao, LangId::Lo),
        (sc.khmer, LangId::Km),
        (sc.myanmar, LangId::My),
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

fn detect_han(text: &str) -> LangDetection {
    let mut zh = 3i32;
    let mut zh_hant = 0i32;
    let mut yue = 0i32;
    let mut wuu = 0i32;
    let mut nan = 0i32;
    let mut cjy = 0i32;
    let mut hak = 0i32;
    let mut hsn = 0i32;
    let mut gan = 0i32;
    let mut cdo = 0i32;

    for ch in text.chars() {
        match ch {
            // Simplified-only high-frequency characters.
            '这' | '为' | '说' | '时' | '会' | '国' | '来' | '对' | '开' | '们' | '点' | '关'
            | '书' | '学' | '体' | '机' | '电' | '网' | '设' | '请' | '检' | '连' | '发' | '么'
            | '经' | '现' | '过' | '还' | '没' | '从' | '进' | '动' => zh += 4,
            // Traditional-only high-frequency characters.
            '這' | '為' | '說' | '時' | '會' | '國' | '來' | '對' | '開' | '們' | '點' | '關'
            | '書' | '學' | '體' | '機' | '電' | '網' | '設' | '請' | '檢' | '連' | '發' | '麼'
            | '經' | '現' | '過' | '還' | '沒' | '從' | '進' | '動' | '檔' | '訊' | '資' =>
            {
                zh_hant += 4;
            }
            // Cantonese-specific characters.
            '係' | '唔' | '嘅' | '喺' | '咗' | '佢' | '咩' | '啲' | '冇' | '嗰' | '嘢' | '嚟'
            | '哋' | '睇' | '諗' => yue += 12,
            // Wu-specific characters.
            '侬' | '搿' | '倷' | '覅' => wuu += 14,
            // Min Nan / Hokkien specific characters.
            '阮' | '佇' | '𠢕' | '拢' | '攏' => nan += 12,
            // Hakka specific characters.
            '𠊎' => hak += 18,
            _ => {}
        }
    }

    for w in ["唔係", "點解", "邊度", "廣東話", "香港", "乜嘢", "可以喺"] {
        if text.contains(w) {
            yue += 10;
        }
    }
    for w in ["阿拉", "上海话", "上海閒話", "哪能", "啥物事", "勿要"] {
        if text.contains(w) {
            wuu += 12;
        }
    }
    for w in ["台語", "臺語", "閩南語", "按怎", "毋是", "啥物", "逐家"] {
        if text.contains(w) {
            nan += 12;
        }
    }
    for w in ["客家話", "客家话", "仰般", "毋係", "轉去", "食飯"] {
        if text.contains(w) {
            hak += 12;
        }
    }
    for w in ["晋语", "晉語", "圪", "做啥哩", "咋的"] {
        if text.contains(w) {
            cjy += 12;
        }
    }
    for w in ["湘语", "湘語", "长沙话", "恰饭", "蛮好", "么子"] {
        if text.contains(w) {
            hsn += 12;
        }
    }
    for w in ["赣语", "贛語", "南昌话", "恰噶", "做什哩", "仰上"] {
        if text.contains(w) {
            gan += 12;
        }
    }
    for w in ["闽东语", "閩東語", "福州话", "福州話", "奴家", "乜乇"] {
        if text.contains(w) {
            cdo += 12;
        }
    }

    let scores = [
        (LangId::Zh, zh),
        (LangId::ZhHant, zh_hant),
        (LangId::Yue, yue),
        (LangId::Wuu, wuu),
        (LangId::Nan, nan),
        (LangId::Cjy, cjy),
        (LangId::Hak, hak),
        (LangId::Hsn, hsn),
        (LangId::Gan, gan),
        (LangId::Cdo, cdo),
    ];
    pick_winner(&scores, 0)
}

fn detect_thai_script(text: &str) -> LangDetection {
    let mut th = 4i32;
    let mut tts = 0i32;
    for w in [
        "บ่",
        "เฮา",
        "อีสาน",
        "จั่งใด๋",
        "แม่น",
        "เบิ่ง",
        "เว้า",
        "อ้าย",
        "หลายๆ",
    ] {
        if text.contains(w) {
            tts += 10;
        }
    }
    for w in ["ไม่", "ครับ", "ค่ะ", "และ", "ที่", "ของ", "การ", "เป็น", "ทำไม"]
    {
        if text.contains(w) {
            th += 5;
        }
    }
    pick_winner(&[(LangId::Th, th), (LangId::Tts, tts)], 0)
}

fn detect_bengali_script(text: &str) -> LangDetection {
    let mut bn = 4i32;
    let mut asm = 0i32;
    let mut rkt = 0i32;
    let mut ctg = 0i32;
    let mut syl = 0i32;

    for ch in text.chars() {
        match ch {
            // Unique Assamese letters (U+09F0 RA with middle diagonal, U+09F1 RA with lower diagonal).
            'ৰ' | 'ৱ' => asm += 18,
            _ => {}
        }
    }
    for w in ["আৰু", "নহয়", "অসমীয়া", "কেনেদৰে", "কৰিব", "থকা"]
    {
        if text.contains(w) {
            asm += 8;
        }
    }
    for w in ["সিলেটি", "আছইন", "অইল", "কিতা", "তাইন", "হকল"]
    {
        if text.contains(w) {
            syl += 12;
        }
    }
    for w in ["চাটগাঁইয়া", "অঁনে", "আঁই", "গরি", "অইয়ে", "নঅয়"]
    {
        if text.contains(w) {
            ctg += 12;
        }
    }
    for w in ["রংপুর", "কামতাপুরী", "আছেং", "হইচে", "ক্যাংকা", "মোর"]
    {
        if text.contains(w) {
            rkt += 12;
        }
    }
    for w in ["এবং", "কেন", "কিভাবে", "করতে", "জন্য", "থেকে", "হয়", "না"]
    {
        if text.contains(w) {
            bn += 4;
        }
    }
    pick_winner(
        &[
            (LangId::Bn, bn),
            (LangId::As, asm),
            (LangId::Rkt, rkt),
            (LangId::Ctg, ctg),
            (LangId::Syl, syl),
        ],
        0,
    )
}

fn detect_ethiopic(text: &str) -> LangDetection {
    let mut am = 4i32;
    let mut ti = 0i32;
    for w in [
        "እዩ",
        "እያ",
        "እዮም",
        "ከመይ",
        "ኣሎ",
        "ኣይኮነን",
        "ትግርኛ",
        "ንምንታይ",
        "ኣበይ",
        "ናይ",
        "ኣብ",
    ] {
        if text.contains(w) {
            ti += 10;
        }
    }
    for w in ["ነው", "ናቸው", "አይደለም", "እንዴት", "ለምን", "አማርኛ", "ላይ", "ውስጥ"]
    {
        if text.contains(w) {
            am += 8;
        }
    }
    pick_winner(&[(LangId::Am, am), (LangId::Ti, ti)], 0)
}

fn detect_arabic(text: &str) -> LangDetection {
    let mut ar = 3i32;
    let mut fa = 0i32;
    let mut ur = 0i32;
    let mut ps = 0i32;
    let mut pnb = 0i32;
    let mut sd = 0i32;
    let mut skr = 0i32;
    let mut dcc = 0i32;
    let mut azb = 0i32;
    let mut prs = 0i32;
    let mut ug = 0i32;
    let mut ckb = 0i32;
    let mut arz = 0i32;
    let mut arq = 0i32;
    let mut apd = 0i32;
    let mut ary = 0i32;
    let mut apc = 0i32;
    let mut aec = 0i32;
    let mut acm = 0i32;
    let mut ars = 0i32;
    let mut aeb = 0i32;
    let mut ayn = 0i32;
    let mut acq = 0i32;
    let mut acw = 0i32;

    for ch in text.chars() {
        match ch {
            'پ' | 'چ' | 'ژ' | 'گ' => {
                fa += 6;
                ur += 5;
                prs += 3;
                ckb += 3;
                ug += 3;
            }
            'ی' | 'ک' => {
                fa += 3;
                ur += 3;
            }
            'ٹ' | 'ڈ' | 'ڑ' | 'ے' | 'ں' | 'ہ' | 'ھ' => ur += 9,
            'ټ' | 'ډ' | 'ړ' | 'ږ' | 'ښ' | 'ځ' | 'څ' | 'ڼ' | 'ۍ' => ps += 14,
            // Sindhi-specific Arabic letters.
            'ٻ' | 'ڀ' | 'ٺ' | 'ٿ' | 'ٽ' | 'ڄ' | 'ڃ' | 'ڇ' | 'ڌ' | 'ڏ' | 'ڍ' | 'ڦ' | 'ڪ' | 'ڳ'
            | 'ڱ' | 'ڻ' => sd += 16,
            // Saraiki diagnostic letters.
            'ݙ' | 'ݨ' => skr += 16,
            // Central Kurdish (Sorani) unique letters.
            'ڕ' | 'ڵ' | 'ێ' | 'ڤ' => ckb += 14,
            // Uyghur unique letters.
            'ئ' => ug += 5,
            'ۆ' | 'ۇ' | 'ۈ' | 'ڭ' => ug += 12,
            'ە' => {
                ug += 6;
                ckb += 6;
            }
            'ې' => {
                ps += 6;
                ug += 8;
            }
            'ة' | 'ى' | 'أ' | 'إ' | 'آ' | 'ء' => ar += 4,
            _ => {}
        }
    }

    for w in ["است", "می", "های", "این", "برای", "که", "را", "شد"] {
        if text.contains(w) {
            fa += 6;
        }
    }
    for w in ["افغانستان", "کابل", "دری", "میتواند", "چطور"] {
        if text.contains(w) {
            prs += 12;
        }
    }
    for w in ["ہے", "ہیں", "اور", "میں", "کے", "کا", "کی", "کو"] {
        if text.contains(w) {
            ur += 8;
        }
    }
    for w in ["پنجابی", "تہاڈا", "ساڈا", "وچ", "کیتا", "ہوندا", "تسی"]
    {
        if text.contains(w) {
            pnb += 12;
        }
    }
    for w in ["سنڌي", "آهي", "آهن", "۽", "کان", "جي", "۾"] {
        if text.contains(w) {
            sd += 12;
        }
    }
    for w in ["سرائیکی", "سائين", "تساں", "اساں", "تھیا", "وچوں"] {
        if text.contains(w) {
            skr += 12;
        }
    }
    for w in ["دکنی", "حیدرآباد", "نکو", "کائیکو", "ایدھر", "اودھر"]
    {
        if text.contains(w) {
            dcc += 14;
        }
    }
    for w in [
        "تورکجه",
        "آذربایجان",
        "اۆچون",
        "ایلە",
        "نئجه",
        "هاردا",
        "اولان",
    ] {
        if text.contains(w) {
            azb += 14;
        }
    }
    for w in ["ئۇيغۇر", "بىلەن", "ئۈچۈن", "بولۇپ", "قانداق", "نەدە"]
    {
        if text.contains(w) {
            ug += 14;
        }
    }
    for w in ["کوردی", "بۆ", "لە", "دەبێت", "چۆن", "بۆچی", "لەگەڵ"] {
        if text.contains(w) {
            ckb += 14;
        }
    }
    for w in ["في", "من", "على", "إلى", "هذا", "التي", "الذي", "ال", "عن"]
    {
        if text.contains(w) {
            ar += 4;
        }
    }
    // Regional Arabic varieties (only outscore MSA when dialectal words appear).
    for w in ["إزاي", "علشان", "كده", "بتاع", "عايز", "مش", "مصر"] {
        if text.contains(w) {
            arz += 12;
        }
    }
    for w in ["بزاف", "ديال", "علاش", "كيفاش", "المغرب", "واخا"] {
        if text.contains(w) {
            ary += 12;
        }
    }
    for w in ["راني", "بصح", "واش", "الجزائر", "بزاف", "كاين"] {
        if text.contains(w) {
            arq += 12;
        }
    }
    for w in ["السودان", "شنو", "داير", "زول", "كدا", "هسي"] {
        if text.contains(w) {
            apd += 12;
        }
    }
    for w in ["هيك", "كتير", "ليش", "شو", "بدي", "منيح"] {
        if text.contains(w) {
            apc += 12;
        }
    }
    for w in ["الصعيد", "صعيدي", "إكده", "عشانك", "جوي"] {
        if text.contains(w) {
            aec += 14;
        }
    }
    for w in ["العراق", "شلون", "اكو", "ماكو", "هسة", "چان"] {
        if text.contains(w) {
            acm += 12;
        }
    }
    for w in ["السعودية", "وشلون", "الحين", "وش", "يبغى", "زين"] {
        if text.contains(w) {
            ars += 12;
        }
    }
    for w in ["تونس", "برشا", "شنوة", "كيفاش", "باش", "توانسة"] {
        if text.contains(w) {
            aeb += 12;
        }
    }
    for w in ["صنعاء", "اليمن", "كيفش", "اشتي", "ماشتيش"] {
        if text.contains(w) {
            ayn += 14;
        }
    }
    for w in ["عدن", "تعز", "مشتيش", "داير", "ايشبه"] {
        if text.contains(w) {
            acq += 14;
        }
    }
    for w in ["جدة", "مكة", "دحين", "ايش", "فين", "حقت"] {
        if text.contains(w) {
            acw += 14;
        }
    }

    let scores = [
        (LangId::Ar, ar),
        (LangId::Fa, fa),
        (LangId::Ur, ur),
        (LangId::Ps, ps),
        (LangId::Pnb, pnb),
        (LangId::Sd, sd),
        (LangId::Skr, skr),
        (LangId::Dcc, dcc),
        (LangId::Azb, azb),
        (LangId::Prs, prs),
        (LangId::Ug, ug),
        (LangId::Ckb, ckb),
        (LangId::Arz, arz),
        (LangId::Arq, arq),
        (LangId::Apd, apd),
        (LangId::Ary, ary),
        (LangId::Apc, apc),
        (LangId::Aec, aec),
        (LangId::Acm, acm),
        (LangId::Ars, ars),
        (LangId::Aeb, aeb),
        (LangId::Ayn, ayn),
        (LangId::Acq, acq),
        (LangId::Acw, acw),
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
    let mut hi = 3i32;
    let mut mr = 0i32;
    let mut ne = 0i32;
    let mut bho = 0i32;
    let mut mai = 0i32;
    let mut raj = 0i32;
    let mut hne = 0i32;
    let mut mag = 0i32;
    let mut bgc = 0i32;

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
    for w in ["भोजपुरी", "बाटे", "रहल", "हवे", "हमनी", "तोहर", "काहे"]
    {
        if text.contains(w) {
            bho += 12;
        }
    }
    for w in ["मैथिली", "अछि", "छथि", "हमर", "कयल", "एहि", "ओहि"]
    {
        if text.contains(w) {
            mai += 12;
        }
    }
    for w in ["राजस्थानी", "म्हारो", "थारो", "कोनी", "घणो", "छै", "अठे"]
    {
        if text.contains(w) {
            raj += 12;
        }
    }
    for w in ["छत्तीसगढ़ी", "हवय", "मोर", "तोर", "काबर", "बने", "कइसे"]
    {
        if text.contains(w) {
            hne += 12;
        }
    }
    for w in ["मगही", "हइ", "हमरा", "तोरा", "काहेला", "केकरा", "हथिन"]
    {
        if text.contains(w) {
            mag += 12;
        }
    }
    for w in ["हरियाणवी", "म्हारा", "थारा", "कोन्या", "घणा", "सै", "इब"]
    {
        if text.contains(w) {
            bgc += 12;
        }
    }
    for w in ["है", "हैं", "और", "में", "के", "की", "का", "नहीं", "कैसे"]
    {
        if text.contains(w) {
            hi += 6;
        }
    }

    let scores = [
        (LangId::Hi, hi),
        (LangId::Mr, mr),
        (LangId::Ne, ne),
        (LangId::Bho, bho),
        (LangId::Mai, mai),
        (LangId::Raj, raj),
        (LangId::Hne, hne),
        (LangId::Mag, mag),
        (LangId::Bgc, bgc),
    ];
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
    LangId::Jv,
    LangId::Ms,
    LangId::Su,
    LangId::Ceb,
    LangId::Za,
    LangId::Ku,
    LangId::Om,
    LangId::Ff,
    LangId::Ig,
    LangId::Mg,
    LangId::So,
    LangId::Rw,
    LangId::Zu,
    LangId::Sn,
    LangId::Ny,
    LangId::Rn,
    LangId::Ak,
    LangId::Mos,
    LangId::Xh,
    LangId::Ln,
    LangId::Lg,
    LangId::Pcm,
    LangId::Suk,
    LangId::Bar,
    LangId::Ht,
    LangId::Gsw,
    LangId::Ca,
    LangId::Qu,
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
    LatinProfile {
        lang: LangId::Jv,
        words: &[
            "ing", "lan", "sing", "kang", "ora", "iki", "iku", "amarga", "kudu", "bisa", "kowe",
            "aku", "dadi", "saka", "menawa", "piye", "ngendi", "kapan",
        ],
        trigrams: &["ing", "ang", "sing", "kan", "awa", "aku", "ora", "dadi"],
    },
    LatinProfile {
        lang: LangId::Ms,
        words: &[
            "bahasa",
            "melayu",
            "kerana",
            "tetapi",
            "bagaimanakah",
            "mengapakah",
            "bilakah",
            "dimanakah",
            "iaitu",
            "ialah",
            "oleh",
            "tersebut",
            "selepas",
            "sebelum",
            "sahaja",
            "tidak",
            "boleh",
            "daripada",
            "kepada",
            "untuk",
        ],
        trigrams: &["mel", "ayu", "ker", "ana", "dar", "pad", "kep", "bol"],
    },
    LatinProfile {
        lang: LangId::Su,
        words: &[
            "jeung", "nu", "teh", "téh", "henteu", "teu", "kumaha", "naha", "dimana", "iraha",
            "urang", "anjeun", "sunda", "aya", "pikeun", "tina", "kana",
        ],
        trigrams: &["eun", "euh", "jeu", "pik", "kum", "aha", "nte", "téh"],
    },
    LatinProfile {
        lang: LangId::Ceb,
        words: &[
            "ug", "nga", "sa", "ang", "dili", "unsa", "ngano", "asa", "kanus", "giunsa", "kini",
            "kana", "sila", "kami", "kita", "bisaya", "cebuano", "mao",
        ],
        trigrams: &["nga", "uns", "dil", "gan", "kin", "mao", "bis", "ceb"],
    },
    LatinProfile {
        lang: LangId::Za,
        words: &[
            "cuengh", "bou", "gou", "mwngz", "de", "youq", "mbouj", "gaenq", "gij", "baenz", "dwg",
            "haeuj", "lawz",
        ],
        trigrams: &["eng", "ngz", "mbou", "you", "aeu", "awz", "dwg"],
    },
    LatinProfile {
        lang: LangId::Ku,
        words: &[
            "û", "ji", "bi", "li", "ku", "ev", "ew", "çawa", "çima", "kî", "kengî", "kurdî",
            "dike", "heye", "tune", "bo", "xwe",
        ],
        trigrams: &["çaw", "çim", "kur", "rdî", "hey", "dik", "xwe", "eng"],
    },
    LatinProfile {
        lang: LangId::Om,
        words: &[
            "fi", "akka", "kan", "irra", "keessa", "irratti", "akkam", "maaliif", "eessa", "yoom",
            "oromoo", "afaan", "miti", "jira", "isa", "kun",
        ],
        trigrams: &["kka", "ees", "ssa", "ira", "oom", "afa", "oro", "ali"],
    },
    LatinProfile {
        lang: LangId::Ff,
        words: &[
            "e", "ko", "no", "haa", "ɗum", "ɓe", "ngam", "hol", "noone", "fulfulde", "pulaar",
            "waawi", "wonaa", "ɗoo", "ɗuum",
        ],
        trigrams: &["ɗum", "ngam", "ful", "lde", "aaw", "hol", "ɓe "],
    },
    LatinProfile {
        lang: LangId::Ig,
        words: &[
            "na",
            "nke",
            "bụ",
            "maka",
            "kedu",
            "ebe",
            "mgbe",
            "gịnị",
            "ọ",
            "ị",
            "ụ",
            "igbo",
            "anyị",
            "ha",
            "nwere",
            "adịghị",
        ],
        trigrams: &["nke", "gịn", "any", "nwe", "dịg", "igb", "ked", "mak"],
    },
    LatinProfile {
        lang: LangId::Mg,
        words: &[
            "ny", "sy", "amin", "izay", "dia", "tsy", "ahoana", "nahoana", "aiza", "oviana",
            "malagasy", "misy", "afaka", "ho", "avy", "satria",
        ],
        trigrams: &["ana", "tsy", "aho", "iza", "asy", "sat", "ria", "izy"],
    },
    LatinProfile {
        lang: LangId::So,
        words: &[
            "iyo", "waa", "ka", "ku", "u", "oo", "in", "ah", "sidee", "sababtoo", "xagee",
            "goorma", "soomaali", "waxaa", "ma", "laga", "ayaa",
        ],
        trigrams: &["waa", "xaa", "iyo", "aya", "soo", "maa", "sid", "sab"],
    },
    LatinProfile {
        lang: LangId::Rw,
        words: &[
            "na",
            "mu",
            "ku",
            "ya",
            "wa",
            "cyangwa",
            "kandi",
            "ariko",
            "gute",
            "kuki",
            "hehe",
            "ryari",
            "kinyarwanda",
            "ntabwo",
            "ari",
            "kugira",
        ],
        trigrams: &["cya", "ngw", "kan", "ndi", "rwa", "nta", "bwo", "kug"],
    },
    LatinProfile {
        lang: LangId::Zu,
        words: &[
            "futhi", "ukuthi", "kodwa", "ngoba", "kanjani", "kungani", "kuphi", "nini", "isizulu",
            "yini", "kakhulu", "lapha", "bonke", "khona",
        ],
        trigrams: &["uth", "thi", "nga", "khu", "ulu", "kan", "nje", "kho"],
    },
    LatinProfile {
        lang: LangId::Sn,
        words: &[
            "uye", "asi", "kana", "nekuti", "sei", "nei", "kupi", "riini", "chishona", "zvino",
            "vanhu", "zvese", "kuti", "ndizvo", "kwete",
        ],
        trigrams: &["zvi", "zve", "kut", "nek", "sho", "ona", "van", "kwe"],
    },
    LatinProfile {
        lang: LangId::Ny,
        words: &[
            "ndi", "ndipo", "koma", "chifukwa", "bwanji", "kuti", "liti", "chichewa", "nyanja",
            "anthu", "onse", "palibe", "bwino", "kwambiri",
        ],
        trigrams: &["ndi", "fuk", "ukw", "bwa", "che", "chi", "ant", "mbi"],
    },
    LatinProfile {
        lang: LangId::Rn,
        words: &[
            "canke", "kandi", "ariko", "gute", "kubera", "ryari", "ikirundi", "ntaco", "vyose",
            "abantu", "muri", "kuri", "vyiza",
        ],
        trigrams: &["can", "nke", "vyo", "vyi", "run", "ndi", "kub", "ber"],
    },
    LatinProfile {
        lang: LangId::Ak,
        words: &[
            "ne", "na", "sɛ", "wɔ", "firi", "adɛn", "sɛn", "hefa", "bere", "akan", "twi", "yɛ",
            "ntia", "nipa", "nyinaa",
        ],
        trigrams: &["nyin", "firi", "adɛ", "bere", "aka", "nip"],
    },
    LatinProfile {
        lang: LangId::Mos,
        words: &[
            "la", "ne", "tɩ", "sẽn", "wã", "bõe", "wãn", "yɛ", "moore", "mooré", "tõnd", "bãmb",
            "yaa", "ka",
        ],
        trigrams: &["sẽn", "tõn", "bãm", "moo", "oor", "bõe"],
    },
    LatinProfile {
        lang: LangId::Xh,
        words: &[
            "kwaye", "kodwa", "kuba", "njani", "ngoba", "phi", "nini", "isixhosa", "ukuba",
            "kakhulu", "abantu", "zonke", "hayi", "ewe",
        ],
        trigrams: &["kwa", "aye", "xho", "osa", "ukub", "zon", "hay"],
    },
    LatinProfile {
        lang: LangId::Ln,
        words: &[
            "na", "mpe", "kasi", "mpo", "ndenge", "wapi", "ntango", "lingala", "ezali", "te",
            "bato", "nyonso", "mingi", "yango",
        ],
        trigrams: &["ezal", "nde", "eng", "nga", "ala", "nyo", "mpo"],
    },
    LatinProfile {
        lang: LangId::Lg,
        words: &[
            "ne", "naye", "oba", "kubanga", "tya", "lwaki", "wa", "ddi", "luganda", "abantu",
            "bonna", "nedda", "nnyo", "okuba",
        ],
        trigrams: &["kub", "ang", "lug", "gan", "nny", "ned", "lwa"],
    },
    LatinProfile {
        lang: LangId::Pcm,
        words: &[
            "wey", "dey", "abi", "wahala", "sabi", "pikin", "naim", "una", "abeg", "sef", "dem",
            "dis", "dat", "naija", "pidgin", "comot", "waka",
        ],
        trigrams: &["wey", "dey", "wah", "hal", "sab", "pik", "nai"],
    },
    LatinProfile {
        lang: LangId::Suk,
        words: &[
            "na", "aliko", "hama", "kinehe", "kiki", "haha", "kisukuma", "sukuma", "banhu", "bose",
            "yaya", "giki", "nhale",
        ],
        trigrams: &["suk", "kum", "uma", "kin", "neh", "ban", "nhu"],
    },
    LatinProfile {
        lang: LangId::Bar,
        words: &[
            "ned", "hob", "des", "mia", "ois", "boarisch", "servus", "griaß", "hoam", "koa",
            "scho", "fei", "immer", "dahoam", "bairisch",
        ],
        trigrams: &["oar", "ris", "sch", "hoa", "oam", "ser", "vus"],
    },
    LatinProfile {
        lang: LangId::Ht,
        words: &[
            "pou", "nan", "ak", "ki", "kijan", "poukisa", "kote", "kilè", "mwen", "ou", "yo",
            "ayiti", "kreyòl", "pa", "gen", "fè", "anpil",
        ],
        trigrams: &["kij", "jan", "pou", "kis", "kre", "yòl", "mwe", "anp"],
    },
    LatinProfile {
        lang: LangId::Gsw,
        words: &[
            "isch",
            "ned",
            "odr",
            "chönne",
            "schwiizerdütsch",
            "alemannisch",
            "gsi",
            "uf",
            "vo",
            "mer",
            "mir",
            "häi",
            "wieso",
            "wohrschinlich",
            "grüezi",
        ],
        trigrams: &["isc", "sch", "chö", "gsi", "üez", "düt", "wii"],
    },
    LatinProfile {
        lang: LangId::Ca,
        words: &[
            "amb", "perquè", "aquest", "aquesta", "els", "les", "català", "és", "també", "com",
            "quan", "on", "això", "només", "després", "molt", "mateix", "cap", "sense",
        ],
        trigrams: &["que", "què", "amb", "els", "cat", "tal", "aix", "l·l"],
    },
    LatinProfile {
        lang: LangId::Qu,
        words: &[
            "chay", "kay", "mana", "imayna", "imapaq", "maypi", "hayk'aq", "runasimi", "quechua",
            "ñuqa", "qam", "pay", "kanki", "kachkan", "allin", "sumaq", "chayqa",
        ],
        trigrams: &["cha", "hay", "may", "yna", "paq", "run", "sim", "ñuq"],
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
            'ị' | 'ụ' | 'ṅ' => {
                if let Some(i) = latin_slot(LangId::Ig) {
                    scores[i] += 16;
                }
            }
            'ɓ' | 'ɗ' | 'ƴ' | 'ŋ' => {
                if let Some(i) = latin_slot(LangId::Ff) {
                    scores[i] += 16;
                }
            }
            'ɛ' | 'ɔ' => {
                if let Some(i) = latin_slot(LangId::Ak) {
                    scores[i] += 10;
                }
                if let Some(i) = latin_slot(LangId::Ln) {
                    scores[i] += 8;
                }
            }
            'ɩ' | 'ʋ' | 'ẽ' if lower.contains("sẽn") || lower.contains("tɩ") => {
                if let Some(i) = latin_slot(LangId::Mos) {
                    scores[i] += 16;
                }
            }
            '·' => {
                if let Some(i) = latin_slot(LangId::Ca) {
                    scores[i] += 14;
                }
            }
            'ò' => {
                if let Some(i) = latin_slot(LangId::Ca) {
                    scores[i] += 6;
                }
                if let Some(i) = latin_slot(LangId::Ht) {
                    scores[i] += 8;
                }
                if let Some(i) = latin_slot(LangId::It) {
                    scores[i] += 5;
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
        assert_eq!(LangId::from_tag("zh-Hant"), Some(LangId::ZhHant));
        assert_eq!(LangId::from_tag("zh-TW"), Some(LangId::ZhHant));
        assert_eq!(LangId::from_tag("yue"), Some(LangId::Yue));
        assert_eq!(LangId::from_tag("fil"), Some(LangId::Tl));
        assert_eq!(LangId::from_tag("ms-MY"), Some(LangId::Ms));
        assert_eq!(LangId::from_tag("qu-PE"), Some(LangId::Qu));
        assert_eq!(LangId::from_tag("unknown-tag"), None);
    }

    #[test]
    fn detects_expanded_global_languages() {
        let cases: &[(&str, LangId)] = &[
            ("請檢查網路設定並確認這份檔案連結是否開啟。", LangId::ZhHant),
            ("點解個伺服器唔係喺度？佢哋搵唔到啲嘢嘅。", LangId::Yue),
            ("অসমীয়া ভাষাত চাৰ্ভাৰ আৰু নেটৱৰ্ক কেনেদৰে সংযোগ কৰিব?", LangId::As),
            ("ሰርቨር ኣብ መርበብ ከመይ ጌርካ ይራኸብ እዩ ትግርኛ?", LangId::Ti),
            (
                "ئۇيغۇر تىلىدا مۇلازىمېتىر بىلەن قانداق ئۇلىنىش ئۈچۈن تەڭشەك قىلىمىز؟",
                LangId::Ug,
            ),
            (
                "چۆن دەتوانین سێرڤەرەکە لە کوردی بۆ بەکارهێنەران ڕێکبخەین؟",
                LangId::Ckb,
            ),
            ("سنڌي ٻولي ۾ سرور ۽ نيٽ ورڪ ڪيئن ڳنڍجي آهي؟", LangId::Sd),
            ("भोजपुरी में हमनी के सर्वर काहे ना चल रहल बाटे?", LangId::Bho),
            (
                "Com podem configurar aquest servidor amb català per als usuaris?",
                LangId::Ca,
            ),
            (
                "Imayna runasimi qillqata kay llamkaypi chayqa sumaq allin kanki?",
                LangId::Qu,
            ),
            (
                "Kijan pou nou konfigire sèvè a nan kreyòl ayiti pou tout moun yo?",
                LangId::Ht,
            ),
            (
                "Abeg how we go fix dis server wahala wey dey disturb una for naija?",
                LangId::Pcm,
            ),
            (
                "Kedu ka anyị ga-esi hazie sava maka ndị ọrụ n'asụsụ igbo?",
                LangId::Ig,
            ),
            (
                "Sidee ayaan u habeyn karnaa adeegaha soomaali iyo shabakada?",
                LangId::So,
            ),
            (
                "Kanjani singalungisa iseva futhi ukuthi bonke abasebenzisi be-isizulu bakwazi?",
                LangId::Zu,
            ),
        ];
        for &(text, expected) in cases {
            let det = detect(text.as_bytes());
            assert_eq!(det.lang, expected, "failed on: {text}");
        }
    }

    #[test]
    fn every_natural_language_maps_to_a_script_family() {
        assert_eq!(LangId::ALL_NATURAL.len(), 126);
        assert_eq!(LangId::Unknown.script_family(), ScriptFamily::Unknown);
        assert_eq!(LangId::Code.script_family(), ScriptFamily::Code);
        let mut unspaced_count = 0usize;
        for &lang in LangId::ALL_NATURAL {
            assert_eq!(LangId::from_u16(lang.as_u16()), lang);
            assert_eq!(LangId::from_tag(lang.code()), Some(lang));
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
        assert_eq!(unspaced_count, 17);
    }
}
