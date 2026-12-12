// SPDX-License-Identifier: Apache-2.0

//! Ordered language preferences for polyglot tabs and search queries.
//!
//! Each tab can carry an ordered preference list such as `[pt-BR, en]` or
//! `[en, pt-BR, ja]`, or stay on `auto` (which follows the detected query
//! language followed by the corpus majority distribution).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One entry in an ordered language preference list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LangPref {
    /// Follow detected query language + corpus majority profile.
    Auto,
    /// Explicit BCP-47 / ISO 639-1 tag (normalized lowercase, e.g. `"pt-br"`, `"en"`, `"ja"`).
    Tag(String),
}

impl LangPref {
    /// Parse a single token (`"auto"` or a language tag).
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        if s.eq_ignore_ascii_case("auto") {
            return Some(Self::Auto);
        }
        let normalized = normalize_tag(s);
        if normalized.is_empty() {
            None
        } else {
            Some(Self::Tag(normalized))
        }
    }

    /// Canonical serialized name (`"auto"` or tag).
    pub fn as_str(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::Tag(t) => t.as_str(),
        }
    }

    /// Short uppercase badge segment (`"PT"`, `"EN"`, `"AUTO"`).
    pub fn short_badge(&self) -> String {
        match self {
            Self::Auto => String::from("AUTO"),
            Self::Tag(t) => t.split(['-', '_']).next().unwrap_or(t).to_ascii_uppercase(),
        }
    }
}

/// Ordered list of language preferences for a tab or default configuration.
///
/// An empty list means `Auto`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LangOrder(pub Vec<LangPref>);

impl LangOrder {
    /// Catalog of major world languages (languages with millions of speakers)
    /// offered in autocomplete and settings hints.
    pub const CATALOG: &'static [(&'static str, &'static str)] = &[
        ("auto", "Automatic (query + corpus majority)"),
        ("pt-br", "Português (Brasil)"),
        ("pt", "Português"),
        ("en", "English"),
        ("es", "Español"),
        ("zh", "中文 (Chinese)"),
        ("hi", "हिन्दी (Hindi)"),
        ("ar", "العربية (Arabic)"),
        ("bn", "বাংলা (Bengali)"),
        ("ru", "Русский (Russian)"),
        ("ja", "日本語 (Japanese)"),
        ("pa", "ਪੰਜਾਬੀ (Punjabi)"),
        ("de", "Deutsch"),
        ("id", "Bahasa Indonesia"),
        ("ur", "اردو (Urdu)"),
        ("fr", "Français"),
        ("mr", "मराठी (Marathi)"),
        ("te", "తెలుగు (Telugu)"),
        ("tr", "Türkçe"),
        ("ta", "தமிழ் (Tamil)"),
        ("vi", "Tiếng Việt"),
        ("ko", "한국어 (Korean)"),
        ("fa", "فارسی (Persian)"),
        ("it", "Italiano"),
        ("th", "ไทย (Thai)"),
        ("gu", "ગુજરાતી (Gujarati)"),
        ("kn", "ಕನ್ನಡ (Kannada)"),
        ("pl", "Polski"),
        ("uk", "Українська (Ukrainian)"),
        ("ml", "മലയാളം (Malayalam)"),
        ("tl", "Filipino / Tagalog"),
        ("sw", "Kiswahili"),
        ("ha", "Hausa"),
        ("yo", "Yorùbá"),
        ("am", "አማርኛ (Amharic)"),
        ("nl", "Nederlands"),
        ("ro", "Română"),
        ("el", "Ελληνικά (Greek)"),
        ("cs", "Čeština"),
        ("sv", "Svenska"),
        ("hu", "Magyar"),
        ("fi", "Suomi"),
        ("he", "עברית (Hebrew)"),
        ("my", "မြန်မာ (Burmese)"),
        ("km", "ខ្មែរ (Khmer)"),
        ("ne", "नेपाली (Nepali)"),
        ("si", "සිංහල (Sinhala)"),
        ("or", "ଓଡ଼ିଆ (Odia)"),
        ("uz", "Oʻzbek"),
        ("az", "Azərbaycanca"),
        ("kk", "Қазақша (Kazakh)"),
        ("bg", "Български (Bulgarian)"),
        ("sr", "Српски (Serbian)"),
        ("ps", "پښتو (Pashto)"),
    ];

    /// An automatic preference list (empty -> follows query + corpus).
    pub fn auto() -> Self {
        Self(Vec::new())
    }

    /// Construct from explicit tags.
    pub fn from_tags(tags: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let mut items = Vec::new();
        for tag in tags {
            if let Some(pref) = LangPref::parse(tag.as_ref())
                && !items.contains(&pref)
            {
                items.push(pref);
            }
        }
        Self(items)
    }

    /// Parse comma- or `>`-separated language preferences (e.g. `"pt-BR, en"` or `"pt>en"`).
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
            return Self::auto();
        }
        let mut items = Vec::new();
        for part in trimmed.split([',', '>']) {
            if let Some(pref) = LangPref::parse(part)
                && !items.contains(&pref)
            {
                items.push(pref);
            }
        }
        if items.len() == 1 && items[0] == LangPref::Auto {
            return Self::auto();
        }
        Self(items)
    }

    /// Whether this preference defers entirely to automatic detection.
    pub fn is_auto(&self) -> bool {
        self.0.is_empty() || (self.0.len() == 1 && self.0[0] == LangPref::Auto)
    }

    /// Format as canonical CSV (`"auto"` when automatic).
    pub fn format_csv(&self) -> String {
        if self.is_auto() {
            return String::from("auto");
        }
        self.0
            .iter()
            .map(LangPref::as_str)
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Compact tab badge such as `"[PT>EN]"` (or empty when automatic).
    pub fn badge(&self) -> String {
        if self.is_auto() {
            return String::new();
        }
        let parts: Vec<String> = self.0.iter().take(3).map(LangPref::short_badge).collect();
        format!("[{}]", parts.join(">"))
    }

    /// Move entry at `index` one slot earlier (higher priority).
    pub fn move_up(&mut self, index: usize) -> bool {
        if index == 0 || index >= self.0.len() {
            return false;
        }
        self.0.swap(index - 1, index);
        true
    }

    /// Move entry at `index` one slot later (lower priority).
    pub fn move_down(&mut self, index: usize) -> bool {
        if index + 1 >= self.0.len() {
            return false;
        }
        self.0.swap(index, index + 1);
        true
    }

    /// Promote `pref` to the front of the list (inserting it if absent).
    pub fn promote(&mut self, pref: LangPref) {
        if pref == LangPref::Auto {
            self.0.clear();
            return;
        }
        self.0.retain(|p| p != &pref && *p != LangPref::Auto);
        self.0.insert(0, pref);
    }

    /// Matching tag suggestions from [`Self::CATALOG`] (plus any detected corpus tags first).
    pub fn suggestions(prefix: &str, detected: &[&str]) -> Vec<String> {
        let needle = prefix.trim().to_ascii_lowercase();
        let mut out = Vec::new();
        for &tag in detected {
            let norm = normalize_tag(tag);
            if !norm.is_empty() && norm.starts_with(&needle) && !out.contains(&norm) {
                out.push(norm);
            }
        }
        for &(tag, _) in Self::CATALOG {
            if tag.starts_with(&needle) && !out.iter().any(|x| x == tag) {
                out.push(tag.to_string());
            }
        }
        out
    }

    /// Slice of entries (empty means automatic).
    pub fn items(&self) -> &[LangPref] {
        &self.0
    }
}

fn normalize_tag(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .map(|c| {
            if c == '_' {
                '-'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_formats_and_renders_badges() {
        let auto = LangOrder::parse("auto");
        assert!(auto.is_auto());
        assert_eq!(auto.format_csv(), "auto");
        assert_eq!(auto.badge(), "");

        let pt_en = LangOrder::parse("pt-BR, en");
        assert!(!pt_en.is_auto());
        assert_eq!(pt_en.format_csv(), "pt-br,en");
        assert_eq!(pt_en.badge(), "[PT>EN]");
    }

    #[test]
    fn reorders_and_promotes_polyglot_preferences() {
        let mut order = LangOrder::parse("pt-BR>en>ja");
        assert!(order.move_up(2));
        assert_eq!(order.format_csv(), "pt-br,ja,en");
        assert!(order.move_down(0));
        assert_eq!(order.format_csv(), "ja,pt-br,en");

        order.promote(LangPref::Tag(String::from("es")));
        assert_eq!(order.format_csv(), "es,ja,pt-br,en");
    }

    #[test]
    fn detected_corpus_languages_surface_first_in_suggestions() {
        let sug = LangOrder::suggestions("", &["pt-BR", "ja"]);
        assert_eq!(sug[0], "pt-br");
        assert_eq!(sug[1], "ja");
        assert!(sug.contains(&String::from("en")));
    }
}
