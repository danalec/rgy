// SPDX-License-Identifier: Apache-2.0

//! The dialog that creates a tab: a name, and the engine's filters.
//!
//! A tab is a preset, and a preset is the **engine's** vocabulary: the
//! launcher rewrites its own short words (`file:`, `folder:`, `doc:`,
//! `pic:`, `video:`, `audio:`) before the engine sees a query, and a preset
//! is not rewritten (see [`crate::tabs`]). So the words this dialog suggests
//! are the engine's own, read key by key from its filter parser — and the
//! launcher's short words are deliberately **not** among them: a short word
//! in a preset would reach the engine as a word it does not know.
//!
//! # The suggestion
//!
//! Nobody remembers eighteen filter words, so the dialog offers them: the
//! word at the caret is the question, and the candidates that begin with it
//! are the answer. A word with no colon is a key being typed and the keys
//! that begin with it are offered; a word with a colon is a key being given
//! its value, and only a **closed** set can be offered — `type:` has a dozen
//! names and `ext:` has as many as the user's files, so a suggestion for
//! `ext:` would be a guess about their disk.
//!
//! The rule is the dialog's own and the two faces call it, so a filter is
//! suggested the same way in the window and in the terminal.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::layer::SearchMode;
use crate::order::Sort;
use crate::query::Query;
use crate::tabs::Tab;
use crate::text::{Lang, Text};
use crate::theme::Rgb;

/// The engine's filters a preset may carry, with the values a closed set
/// takes.
///
/// The keys are the engine's own (`Query::filter` in `crates/name-core`),
/// with their colons, because a preset is written the way the engine reads
/// it. The values are listed only where the engine's set is closed: `type:`,
/// `kind:` and `sort:` name a fixed vocabulary, and the rest take what the
/// user has (`ext:` an extension, `size:` a range, `in:` a path, `re:` a
/// pattern). The engine also accepts aliases of the media kinds
/// (`picture`, `img`, `movie`, `film`, `sound`, `music`, `zip`,
/// `compressed`) and of the kinds and the sorts; the canonical names are
/// the ones offered, because a list of aliases is a list of the same thing.
pub const PRESET_FILTERS: &[(&str, &[&str])] = &[
    ("ext:", &[]),
    (
        "type:",
        &[
            "file", "dir", "link", "app", "image", "video", "audio", "archive", "doc", "code",
            "font",
        ],
    ),
    ("kind:", &["file", "dir", "folder", "link", "symlink"]),
    ("in:", &[]),
    ("dir:", &[]),
    ("size:", &[]),
    ("mtime:", &[]),
    ("modified:", &[]),
    ("re:", &[]),
    ("path:", &[]),
    ("limit:", &[]),
    (
        "sort:",
        &[
            "score", "name", "mtime", "modified", "date", "none", "index",
        ],
    ),
    ("grep:", &[]),
    ("content:", &[]),
    ("regex:", &[]),
    ("sym:", &[]),
    ("symbol:", &[]),
    (
        "lang:",
        &[
            "auto", "pt-br", "en", "es", "fr", "de", "ja", "zh", "ar", "hi", "ru",
        ],
    ),
    ("links:", &["show", "dedup", "hide"]),
    ("cloud:", &["show", "hide", "only"]),
    (
        "attr:",
        &["cloud", "hidden", "mount", "link", "!cloud", "!link"],
    ),
    ("sem:", &[]),
    ("hybrid:", &[]),
    ("lex:", &[]),
];

/// Parameter syntax hint shown beside a filter key inside the new-tab dialog.
fn filter_hint(key: &str) -> &'static str {
    match key {
        "ext:" => "<pdf,rs>",
        "type:" => "file|dir|doc|code...",
        "kind:" => "file|dir|link",
        "in:" | "dir:" => "<folder>",
        "size:" => "<>10m | 1m..50m>",
        "mtime:" | "modified:" => "<<7d | >2025-01-01>",
        "re:" | "regex:" => "<pattern>",
        "path:" => "<subpath>",
        "limit:" => "<count>",
        "sort:" => "score|name|mtime...",
        "grep:" | "content:" => "<text>",
        "sym:" | "symbol:" => "<symbol>",
        "lang:" => "auto|pt-br|en...",
        "links:" => "show|dedup|hide",
        "cloud:" => "show|hide|only",
        "attr:" => "cloud|hidden|link...",
        "sem:" | "hybrid:" | "lex:" => "<query>",
        _ => "",
    }
}

/// Common individual extensions used for comma-chained `ext:pdf,...` suggestions.
const COMMON_EXTS: &[&str] = &[
    "pdf", "rs", "md", "txt", "png", "jpg", "docx", "xlsx", "json", "toml", "py", "ts", "js",
    "html", "css", "zip",
];

/// Closest `PRESET_FILTERS` key (with colon) for a misspelled filter key `typed_key` (without colon).
fn closest_filter_key(typed_key: &str) -> Option<&'static str> {
    let lower = typed_key.to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    // 1. Prefix match (e.g. `ex` -> `ext:`, `sz` skipped).
    if let Some((name, _)) = PRESET_FILTERS
        .iter()
        .find(|(name, _)| name.trim_end_matches(':').starts_with(&lower))
    {
        return Some(*name);
    }
    // 2. Edit distance <= 1 (insertion, deletion, substitution, transposition).
    let a: Vec<u8> = lower.bytes().collect();
    for (name, _) in PRESET_FILTERS {
        let k = name.trim_end_matches(':').as_bytes();
        if a.len().abs_diff(k.len()) > 1 {
            continue;
        }
        if a.len() == k.len() {
            let diffs: Vec<usize> = a
                .iter()
                .zip(k.iter())
                .enumerate()
                .filter_map(|(i, (x, y))| (x != y).then_some(i))
                .collect();
            if diffs.len() == 1
                || (diffs.len() == 2
                    && diffs[0] + 1 == diffs[1]
                    && a[diffs[0]] == k[diffs[1]]
                    && a[diffs[1]] == k[diffs[0]])
            {
                return Some(*name);
            }
        } else {
            let (short, long) = if a.len() < k.len() {
                (a.as_slice(), k)
            } else {
                (k, a.as_slice())
            };
            let mut si = 0usize;
            let mut li = 0usize;
            let mut skipped = false;
            let mut ok = true;
            while si < short.len() && li < long.len() {
                if short[si] == long[li] {
                    si += 1;
                    li += 1;
                } else if !skipped {
                    skipped = true;
                    li += 1;
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                return Some(*name);
            }
        }
    }
    None
}

/// Curated quick examples for open-value filters inside `NewTab`.
///
/// Kept outside [`suggestions_for`] so closed-set queries and main-bar ghost
/// completions stay strictly exact.
fn open_filter_examples(key: &str) -> &'static [&'static str] {
    match key {
        "ext:" => &["pdf", "rs", "md", "txt", "png,jpg", "docx,xlsx"],
        "size:" => &[">10m", ">100m", "<1m", "1m..50m"],
        "mtime:" | "modified:" => &["<24h", "<7d", "<30d", ">2025-01-01"],
        "limit:" => &["50", "100", "500"],
        "re:" | "regex:" => &["^report", "\\.rs$"],
        "path:" => &["src/", "docs/"],
        "grep:" | "content:" => &["TODO", "FIXME"],
        "sym:" | "symbol:" => &["main"],
        _ => &[],
    }
}

/// Render a query field with a visible caret marker (`▏`) at the model's caret position.
fn with_caret(q: &Query) -> String {
    let text = q.text();
    let byte = text
        .char_indices()
        .nth(q.caret())
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let mut out = String::with_capacity(text.len() + '▏'.len_utf8());
    out.push_str(&text[..byte]);
    out.push('▏');
    out.push_str(&text[byte..]);
    out
}

/// What the word at the caret can be finished into.
///
/// A word with no colon is a key being typed, and the keys that begin with
/// it are the answer; a word with a colon is a key being given its value,
/// and the answer is the values of that key's closed set that begin with
/// what is typed — each one spelled whole (`type:dir`), because accepting a
/// suggestion replaces the word. A key whose values are open, and a word no
/// key begins with, answer nothing: a dialog that guessed at a value would
/// be a dialog that writes something the user did not ask for.
pub fn suggestions_for(word: &str) -> Vec<String> {
    let mut out = Vec::new();
    match word.split_once(':') {
        Some((key, typed)) => {
            let key = format!("{key}:");
            let Some((_, values)) = PRESET_FILTERS.iter().find(|(name, _)| *name == key) else {
                return out;
            };
            let typed = typed.to_ascii_lowercase();
            for value in values.iter() {
                if value.starts_with(&typed) {
                    out.push(format!("{key}{value}"));
                }
            }
        }
        None => {
            let typed = word.to_ascii_lowercase();
            for (name, _) in PRESET_FILTERS.iter() {
                if name.starts_with(&typed) {
                    out.push(name.to_string());
                }
            }
        }
    }
    out
}

/// One-click tab templates offered when creating a new tab with an empty name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabTemplate {
    /// Tab label filled into Name.
    pub name: &'static str,
    /// Engine filters filled into Filters.
    pub filters: &'static str,
    /// Language preference string filled into Languages.
    pub langs: &'static str,
    /// Optional default search mode.
    pub mode: Option<SearchMode>,
}

/// Built-in 1-click tab templates.
pub const TAB_TEMPLATES: &[TabTemplate] = &[
    TabTemplate {
        name: "Code",
        filters: "type:code",
        langs: "",
        mode: None,
    },
    TabTemplate {
        name: "PDFs & Docs",
        filters: "type:doc",
        langs: "",
        mode: None,
    },
    TabTemplate {
        name: "Recent 7d",
        filters: "mtime:<7d sort:mtime",
        langs: "",
        mode: None,
    },
    TabTemplate {
        name: "No Cloud",
        filters: "cloud:hide",
        langs: "",
        mode: None,
    },
    TabTemplate {
        name: "Cloud Only",
        filters: "cloud:only",
        langs: "",
        mode: None,
    },
    TabTemplate {
        name: "Semantic PT>EN",
        filters: "",
        langs: "pt-br, en",
        mode: Some(SearchMode::Semantic),
    },
];

/// A saved `.tabfilter` preset from the local library offered inside [`NewTab`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedPreset {
    /// Parsed tab configuration ready to populate a new tab.
    pub tab: Tab,
    /// Optional description shown beside the suggestion row.
    pub description: String,
}

/// Non-blocking validation warning for incomplete (`ext:`) or misspelled (`ex:pdf`) tab filters.
pub fn filter_warning_text(filters: &str, lang: Lang) -> Option<String> {
    for tok in filters.split_whitespace() {
        let Some((key, val)) = tok.split_once(':') else {
            continue;
        };
        let key_clean = key.trim_start_matches(['-', '+']);
        if key_clean.len() < 2
            || !key_clean
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        let key_lower = key_clean.to_ascii_lowercase();
        let full_key = format!("{key_lower}:");
        let is_known = PRESET_FILTERS.iter().any(|(name, _)| *name == full_key);
        if is_known {
            if val.trim_matches('"').trim_matches('\'').is_empty() {
                return Some(format!(
                    "{full_key} — {}",
                    crate::text::new_tab_filter_empty_warning(lang)
                ));
            }
        } else if crate::query::ShortFilter::of_word(&full_key).is_none()
            && let Some(cand) = closest_filter_key(&key_lower)
        {
            return Some(format!(
                "{full_key} — {} {cand}?",
                crate::text::new_tab_filter_did_you_mean(lang)
            ));
        }
    }
    None
}

/// Which field of the dialog has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Field {
    /// The tab's name.
    #[default]
    Name,
    /// The engine's filters the tab pre-configures.
    Filters,
    /// Ordered language preference (e.g. `pt-br, en` or `auto`).
    LangOrder,
}

/// The dialog that creates a tab.
///
/// Three fields (name, filters, ordered languages) and a list of suggestions
/// under the active field: the state is the model's, so the window and the
/// terminal ask the same questions and get the same answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTab {
    name: Query,
    filters: Query,
    langs: Query,
    detected_langs: Vec<String>,
    roots: Vec<String>,
    saved_presets: Vec<SavedPreset>,
    top_exts: Vec<String>,
    preview_count: Option<usize>,
    editing: Option<usize>,
    mode: Option<SearchMode>,
    accent: Option<Rgb>,
    pinned: bool,
    sort: Option<Sort>,
    field: Field,
    /// Which suggestion is marked, counted from the top of the list. `None`
    /// when nothing is marked, and `Enter` then creates the tab.
    marked: Option<usize>,
}

impl Default for NewTab {
    fn default() -> Self {
        let mut langs = Query::new();
        langs.set_text(String::from("auto"));
        langs.select_all();
        Self {
            name: Query::new(),
            filters: Query::new(),
            langs,
            detected_langs: Vec::new(),
            roots: Vec::new(),
            saved_presets: Vec::new(),
            top_exts: Vec::new(),
            preview_count: None,
            editing: None,
            mode: None,
            accent: None,
            pinned: false,
            sort: None,
            field: Field::default(),
            marked: None,
        }
    }
}

impl NewTab {
    /// A dialog with nothing in it, the keyboard on the name.
    pub fn new() -> NewTab {
        NewTab::default()
    }

    /// Open the dialog pre-filled to edit the tab at `index`.
    pub fn for_edit(index: usize, tab: &Tab) -> NewTab {
        let mut dialog = NewTab {
            editing: Some(index),
            mode: tab.mode,
            accent: tab.accent,
            pinned: tab.pinned,
            sort: tab.sort,
            ..NewTab::default()
        };
        dialog.name.set_text(tab.label.clone());
        dialog.name.end();
        dialog.filters.set_text(tab.filters.clone());
        dialog.filters.end();
        dialog.langs.set_text(tab.lang_order.format_csv());
        if tab.lang_order.is_auto() {
            dialog.langs.select_all();
        } else {
            dialog.langs.end();
        }
        dialog
    }

    /// Which existing tab index this dialog edits, or `None` when creating a new tab.
    pub fn editing_index(&self) -> Option<usize> {
        self.editing
    }

    /// Attach configured daemon roots so multi-root templates and `in:`/`dir:` completions work.
    pub fn with_roots(mut self, roots: Vec<String>) -> Self {
        self.roots = roots;
        self
    }

    /// Attach saved `.tabfilter` library presets so empty-name suggestions offer 1-click reuse.
    pub fn with_saved_presets(mut self, presets: Vec<SavedPreset>) -> Self {
        self.saved_presets = presets;
        self
    }

    /// Attach top indexed extensions so `ext:` suggestions prioritize real extensions on disk.
    pub fn with_top_exts(mut self, exts: Vec<String>) -> Self {
        self.top_exts = exts;
        self
    }

    /// Update the live preview match count for the filters currently being edited.
    pub fn set_preview_count(&mut self, count: Option<usize>) {
        self.preview_count = count;
    }

    /// Live preview match count for the dialog's current filters, if known.
    pub fn preview_count(&self) -> Option<usize> {
        self.preview_count
    }

    /// Cycle the tab's default search mode (`None` -> `Content` -> `Semantic` -> `Hybrid` -> `None`).
    pub fn cycle_mode(&mut self) {
        self.mode = match self.mode {
            None | Some(SearchMode::Names) => Some(SearchMode::Content),
            Some(SearchMode::Content) => Some(SearchMode::Semantic),
            Some(SearchMode::Semantic) => Some(SearchMode::Hybrid),
            Some(SearchMode::Hybrid) => None,
        };
    }

    /// Cycle the tab's per-tab sort preference (`None` -> `Score` -> `Name` -> `Modified` -> `Index` -> `None`).
    pub fn cycle_sort(&mut self) {
        self.sort = match self.sort {
            None => Some(Sort::Score),
            Some(Sort::Score) => Some(Sort::Name),
            Some(Sort::Name) => Some(Sort::Modified),
            Some(Sort::Modified) => Some(Sort::Index),
            Some(Sort::Index) => None,
        };
    }

    /// Toggle whether the tab is pinned.
    pub fn toggle_pinned(&mut self) {
        self.pinned = !self.pinned;
    }

    /// Cycle the tab's accent color preset.
    pub fn cycle_accent(&mut self) {
        self.accent = crate::tabs::next_accent(self.accent);
    }

    /// Active tab metadata summary badges (`pinned`, `mode`, `sort`) for the dialog status line.
    pub fn meta_badges(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.pinned {
            parts.push(String::from("◆ pinned"));
        }
        if let Some(mode) = self.mode {
            let name = mode.name();
            if name != "names" {
                parts.push(format!("mode:{name}"));
            }
        }
        if let Some(sort) = self.sort {
            parts.push(format!("sort:{}", sort.name()));
        }
        parts.join(" · ")
    }

    /// Non-blocking validation warning for incomplete (`ext:`) or misspelled (`ex:pdf`) tab filters.
    pub fn filter_warning(&self, lang: Lang) -> Option<String> {
        filter_warning_text(self.filters.text(), lang)
    }

    fn root_label(root: &str) -> String {
        let trimmed = root.trim_end_matches(['/', '\\']);
        let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
        if name.is_empty() {
            root.to_string()
        } else {
            name.to_string()
        }
    }

    fn active_query_mut(&mut self) -> &mut Query {
        match self.field {
            Field::Name => &mut self.name,
            Field::Filters => &mut self.filters,
            Field::LangOrder => &mut self.langs,
        }
    }

    /// Attach detected corpus languages so they appear first in language suggestions.
    pub fn with_detected_langs(mut self, langs: Vec<String>) -> Self {
        self.detected_langs = langs;
        self
    }

    /// Which field has the keyboard.
    pub fn field(&self) -> Field {
        self.field
    }

    /// What is typed in the name.
    pub fn name(&self) -> &str {
        self.name.text()
    }

    /// What is typed in the filters.
    pub fn filters(&self) -> &str {
        self.filters.text()
    }

    /// What is typed in the ordered languages field.
    pub fn langs(&self) -> &str {
        self.langs.text()
    }

    /// The word at the caret in the active field.
    fn word(&self) -> &str {
        match self.field {
            Field::Filters => {
                let (_, w) = self.filters.word_at_caret();
                w
            }
            Field::LangOrder => {
                let caret_byte = self
                    .langs
                    .text()
                    .char_indices()
                    .nth(self.langs.caret())
                    .map(|(i, _)| i)
                    .unwrap_or(self.langs.text().len());
                let before = &self.langs.text()[..caret_byte];
                match before.rsplit_once([',', '>', ' ']) {
                    Some((_, rest)) => rest.trim_start(),
                    None => before.trim_start(),
                }
            }
            Field::Name => "",
        }
    }

    /// Type one character into the field that has the keyboard.
    pub fn type_char(&mut self, c: char) {
        // Pressing `:` while a filter key ending with `:` is highlighted accepts
        // that key cleanly instead of dropping it and inserting a stray colon.
        if self.field == Field::Filters
            && c == ':'
            && let Some(idx) = self.marked
            && self
                .suggestions()
                .get(idx)
                .is_some_and(|s| s.ends_with(':'))
        {
            let _ = self.accept();
            return;
        }
        self.active_query_mut().insert(c);
        self.marked = None;
    }

    /// Take the character before the caret of the active field.
    pub fn backspace(&mut self) {
        self.active_query_mut().backspace();
        self.marked = None;
    }

    /// Paste text into the active field.
    pub fn paste(&mut self, text: &str) {
        self.active_query_mut().insert_str(text);
        self.marked = None;
    }

    /// Delete the character after the caret.
    pub fn delete_forward(&mut self) {
        self.active_query_mut().delete_forward();
        self.marked = None;
    }

    /// Delete the word before the caret.
    pub fn delete_word(&mut self) {
        self.active_query_mut().delete_word();
        self.marked = None;
    }

    /// Select all text in the active field.
    pub fn select_all(&mut self) {
        self.active_query_mut().select_all();
    }

    /// Move the caret one character left.
    pub fn move_left(&mut self) {
        self.active_query_mut().left();
    }

    /// Move the caret one character right.
    pub fn move_right(&mut self) {
        self.active_query_mut().right();
    }

    /// Move the caret to the start of the active field.
    pub fn move_home(&mut self) {
        self.active_query_mut().home();
    }

    /// Move the caret to the end of the active field.
    pub fn move_end(&mut self) {
        self.active_query_mut().end();
    }

    /// Clear the active field.
    pub fn clear_field(&mut self) {
        self.active_query_mut().clear();
        self.marked = None;
    }

    /// Undo the last edit in the active field.
    pub fn undo(&mut self) -> bool {
        let changed = self.active_query_mut().undo();
        if changed {
            self.marked = None;
        }
        changed
    }

    /// Redo the last undone edit in the active field.
    pub fn redo(&mut self) -> bool {
        let changed = self.active_query_mut().redo();
        if changed {
            self.marked = None;
        }
        changed
    }

    /// Move the keyboard to the next field.
    pub fn switch_field(&mut self) {
        self.field = match self.field {
            Field::Name => Field::Filters,
            Field::Filters => Field::LangOrder,
            Field::LangOrder => Field::Name,
        };
        if self.field == Field::LangOrder && self.langs.text().trim().eq_ignore_ascii_case("auto") {
            self.langs.select_all();
        }
        self.marked = None;
    }

    /// Move the keyboard to the previous field.
    pub fn switch_field_prev(&mut self) {
        self.field = match self.field {
            Field::Name => Field::LangOrder,
            Field::Filters => Field::Name,
            Field::LangOrder => Field::Filters,
        };
        if self.field == Field::LangOrder && self.langs.text().trim().eq_ignore_ascii_case("auto") {
            self.langs.select_all();
        }
        self.marked = None;
    }

    /// The suggestions for the word at the caret.
    pub fn suggestions(&self) -> Vec<String> {
        match self.field {
            Field::Name => {
                if self.editing.is_some() || !self.name.text().trim().is_empty() {
                    return Vec::new();
                }
                let mut out: Vec<String> = TAB_TEMPLATES
                    .iter()
                    .map(|tpl| {
                        let detail = if !tpl.filters.is_empty() {
                            tpl.filters
                        } else if tpl.mode == Some(SearchMode::Semantic) {
                            "sem:"
                        } else {
                            ""
                        };
                        format!("preset: {} ({detail})", tpl.name)
                    })
                    .collect();
                for root in &self.roots {
                    let base = Self::root_label(root);
                    out.push(format!("root: {base} (in:{root})"));
                }
                for preset in &self.saved_presets {
                    let detail = if !preset.tab.filters.trim().is_empty() {
                        preset.tab.filters.trim()
                    } else if let Some(m) = preset.tab.mode {
                        m.name()
                    } else {
                        "*"
                    };
                    out.push(format!("saved: {} ({detail})", preset.tab.label));
                }
                out
            }
            Field::Filters => {
                let word = self.word();
                let mut out = suggestions_for(word);
                if let Some((key, typed)) = word.split_once(':') {
                    let key_lower = key.to_ascii_lowercase();
                    let typed_lower = typed.to_ascii_lowercase();
                    if key_lower == "in" || key_lower == "dir" {
                        for root in &self.roots {
                            if typed_lower.is_empty()
                                || root.to_ascii_lowercase().contains(&typed_lower)
                            {
                                out.push(format!("{key_lower}:{root}"));
                            }
                        }
                    }
                    if key_lower == "ext" {
                        if let Some((prefix_exts, tail_ext)) = typed_lower.rsplit_once(',') {
                            let existing: Vec<&str> = prefix_exts
                                .split(',')
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .collect();
                            for ext in self
                                .top_exts
                                .iter()
                                .map(String::as_str)
                                .chain(COMMON_EXTS.iter().copied())
                            {
                                let ext_l = ext.to_ascii_lowercase();
                                if existing.iter().any(|e| *e == ext_l) {
                                    continue;
                                }
                                if tail_ext.is_empty() || ext_l.starts_with(tail_ext) {
                                    let cand = format!("ext:{prefix_exts},{ext_l}");
                                    if !out.contains(&cand) {
                                        out.push(cand);
                                    }
                                    if out.len() >= 8 {
                                        break;
                                    }
                                }
                            }
                        } else {
                            for ext in &self.top_exts {
                                let ext_l = ext.to_ascii_lowercase();
                                if typed_lower.is_empty() || ext_l.starts_with(&typed_lower) {
                                    let cand = format!("ext:{ext_l}");
                                    if !out.contains(&cand) {
                                        out.push(cand);
                                    }
                                }
                            }
                            for example in open_filter_examples("ext:") {
                                if typed_lower.is_empty()
                                    || example.to_ascii_lowercase().starts_with(&typed_lower)
                                {
                                    let cand = format!("ext:{example}");
                                    if !out.contains(&cand) {
                                        out.push(cand);
                                    }
                                }
                            }
                        }
                    } else if out.is_empty() {
                        let full_key = format!("{key_lower}:");
                        for example in open_filter_examples(&full_key) {
                            if typed_lower.is_empty()
                                || example.to_ascii_lowercase().starts_with(&typed_lower)
                            {
                                out.push(format!("{full_key}{example}"));
                            }
                        }
                    }
                }
                out
            }
            Field::LangOrder => {
                let detected: Vec<&str> = self.detected_langs.iter().map(String::as_str).collect();
                let prefix = if self.langs.text().trim().eq_ignore_ascii_case("auto")
                    && self.langs.selection().is_some()
                {
                    ""
                } else {
                    self.word()
                };
                crate::lang_pref::LangOrder::suggestions(prefix, &detected)
            }
        }
    }

    /// Which suggestion is marked.
    pub fn marked(&self) -> Option<usize> {
        self.marked
    }

    /// Mark the next suggestion, wrapping round. The first press marks the
    /// first one; a list with nothing in it has no mark to move.
    pub fn mark_next(&mut self) {
        let count = self.suggestions().len();
        self.marked = match (count, self.marked) {
            (0, _) => None,
            (_, Some(at)) => Some((at + 1) % count),
            (_, None) => Some(0),
        };
    }

    /// Mark the previous suggestion, wrapping round.
    pub fn mark_previous(&mut self) {
        let count = self.suggestions().len();
        self.marked = match (count, self.marked) {
            (0, _) => None,
            (_, Some(0)) => Some(count - 1),
            (_, Some(at)) => Some(at - 1),
            (_, None) => Some(count - 1),
        };
    }

    /// Take the marked suggestion: the word at the caret becomes it.
    ///
    /// False when nothing is marked or the list is empty, which is what
    /// tells the caller that `Enter` meant the tab and not a suggestion.
    pub fn accept(&mut self) -> bool {
        let Some(index) = self.marked else {
            return false;
        };
        if self.field == Field::Name {
            if self.editing.is_some() || !self.name.text().trim().is_empty() {
                return false;
            }
            if let Some(tpl) = TAB_TEMPLATES.get(index) {
                self.name.set_text(tpl.name.to_string());
                self.name.end();
                self.filters.set_text(tpl.filters.to_string());
                self.filters.end();
                if tpl.langs.is_empty() {
                    self.langs.set_text(String::from("auto"));
                    self.langs.select_all();
                } else {
                    self.langs.set_text(tpl.langs.to_string());
                    self.langs.end();
                }
                self.mode = tpl.mode;
                self.marked = None;
                return true;
            }
            if let Some(root) = index
                .checked_sub(TAB_TEMPLATES.len())
                .and_then(|i| self.roots.get(i))
            {
                self.name.set_text(Self::root_label(root));
                self.name.end();
                self.filters.set_text(format!("in:{root}"));
                self.filters.end();
                self.marked = None;
                return true;
            }
            if let Some(preset) = index
                .checked_sub(TAB_TEMPLATES.len() + self.roots.len())
                .and_then(|i| self.saved_presets.get(i).cloned())
            {
                self.name.set_text(preset.tab.label);
                self.name.end();
                self.filters.set_text(preset.tab.filters);
                self.filters.end();
                if preset.tab.lang_order.is_auto() {
                    self.langs.set_text(String::from("auto"));
                    self.langs.select_all();
                } else {
                    self.langs.set_text(preset.tab.lang_order.format_csv());
                    self.langs.end();
                }
                self.mode = preset.tab.mode;
                self.sort = preset.tab.sort;
                self.pinned = preset.tab.pinned;
                self.accent = preset.tab.accent;
                self.marked = None;
                return true;
            }
            return false;
        }
        let Some(suggestion) = self.suggestions().get(index).cloned() else {
            return false;
        };
        let word = self.word();
        let word_chars = word.chars().count();
        let target = match self.field {
            Field::Filters => &mut self.filters,
            Field::LangOrder => &mut self.langs,
            Field::Name => return false,
        };
        let caret = target.caret();
        let before_word_chars = caret.saturating_sub(word_chars);
        let head_byte: usize = target
            .text()
            .char_indices()
            .nth(before_word_chars)
            .map(|(i, _)| i)
            .unwrap_or(target.text().len());
        let caret_byte: usize = target
            .text()
            .char_indices()
            .nth(caret)
            .map(|(i, _)| i)
            .unwrap_or(target.text().len());
        let mut text = String::from(&target.text()[..head_byte]);
        text.push_str(&suggestion);
        text.push_str(&target.text()[caret_byte..]);
        target.set_text(text);
        let new_caret = before_word_chars + suggestion.chars().count();
        target.set_caret(new_caret);
        self.marked = None;
        true
    }

    /// Handle a pointer click on row `row` (0 = Name, 1 = Filters, 2 = LangOrder, 3.. = suggestion).
    pub fn click_row(&mut self, row: usize) -> bool {
        match row {
            0 => {
                self.field = Field::Name;
                self.marked = None;
                true
            }
            1 => {
                self.field = Field::Filters;
                self.marked = None;
                true
            }
            2 => {
                self.field = Field::LangOrder;
                if self.langs.text().trim().eq_ignore_ascii_case("auto") {
                    self.langs.select_all();
                }
                self.marked = None;
                true
            }
            n => {
                let idx = n - 3;
                if self.field == Field::Name
                    && !self.suggestions().is_empty()
                    && idx < self.suggestions().len()
                {
                    self.marked = Some(idx);
                    return self.accept();
                }
                if !matches!(self.field, Field::Filters | Field::LangOrder) {
                    return false;
                }
                if idx < self.suggestions().len() {
                    self.marked = Some(idx);
                    self.accept()
                } else {
                    false
                }
            }
        }
    }

    /// The rows the panel draws: the three fields, then the suggestions.
    pub fn rows(&self, lang: Lang) -> Vec<(String, String)> {
        let text = Text::for_lang(lang);
        let show_caret = self.marked.is_none();
        let field_text = |f: Field, q: &Query| {
            if show_caret && self.field == f {
                with_caret(q)
            } else {
                q.text().to_string()
            }
        };
        let mut rows = Vec::new();
        rows.push((
            text.new_tab_name.to_string(),
            field_text(Field::Name, &self.name),
        ));
        rows.push((
            text.new_tab_filters.to_string(),
            field_text(Field::Filters, &self.filters),
        ));
        rows.push((
            text.new_tab_langs.to_string(),
            field_text(Field::LangOrder, &self.langs),
        ));
        let word_ends_colon = self.field == Field::Filters && self.word().ends_with(':');
        for (idx, suggestion) in self.suggestions().into_iter().enumerate() {
            let desc = if self.field == Field::Filters {
                if suggestion.ends_with(':') {
                    filter_hint(&suggestion).to_string()
                } else if word_ends_colon
                    && idx == 0
                    && let Some((k, _)) = suggestion.split_once(':')
                    && !open_filter_examples(&format!("{}:", k.to_ascii_lowercase())).is_empty()
                {
                    crate::text::new_tab_type_any_value(lang).to_string()
                } else {
                    String::new()
                }
            } else if self.field == Field::Name {
                idx.checked_sub(TAB_TEMPLATES.len() + self.roots.len())
                    .and_then(|i| self.saved_presets.get(i))
                    .map(|p| p.description.clone())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            rows.push((suggestion, desc));
        }
        rows
    }

    /// Which row the panel marks: the field that has the keyboard, or the
    /// suggestion that is marked.
    pub fn selected_row(&self) -> usize {
        match self.marked {
            Some(at) => 3 + at,
            None => match self.field {
                Field::Name => 0,
                Field::Filters => 1,
                Field::LangOrder => 2,
            },
        }
    }

    /// The tab this dialog creates, `number` being the place it will take.
    ///
    /// A name nobody typed is the tab's own number — the same rule
    /// [`crate::tabs::Tabs::set_len`] follows, so a tab made here and a tab
    /// made by the panel's count row are named the same way. The filters
    /// are trimmed: a preset of spaces is no preset.
    pub fn tab(&self, number: usize) -> Tab {
        let name = self.name.text().trim();
        let label = if name.is_empty() {
            number.to_string()
        } else {
            name.to_string()
        };
        Tab::with(&label, self.filters.text().trim())
            .with_lang_order(crate::lang_pref::LangOrder::parse(self.langs.text()))
            .with_pinned(self.pinned)
            .with_mode(self.mode)
            .with_accent(self.accent)
            .with_sort(self.sort)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// The keys are the engine's, and the launcher's short words are not
    /// among them: a preset is not rewritten, so a short word would reach
    /// the engine as a word it does not know.
    #[test]
    fn the_presets_are_the_engine_s_words_and_not_the_launcher_s() {
        for word in ["file:", "folder:", "doc:", "pic:", "video:", "audio:"] {
            assert!(
                !PRESET_FILTERS.iter().any(|(name, _)| *name == word),
                "{word} is the launcher's own word, and a preset is not rewritten"
            );
            assert!(
                suggestions_for(word.trim_end_matches(':')).is_empty(),
                "the dialog offers no short word"
            );
        }
        // And the engine's own are there, with their colons.
        for word in ["ext:", "type:", "size:", "mtime:", "grep:", "sort:"] {
            assert!(
                PRESET_FILTERS.iter().any(|(name, _)| *name == word),
                "{word} is an engine filter"
            );
        }
    }

    /// An empty word offers every filter: the dialog's first answer is the
    /// list itself.
    #[test]
    fn an_empty_word_offers_every_filter() {
        let all = suggestions_for("");
        assert_eq!(all.len(), PRESET_FILTERS.len(), "{all:?}");
        assert_eq!(all[0], "ext:", "the table's order is the list's order");
    }

    /// A key being typed offers the keys that begin with it.
    #[test]
    fn a_key_being_typed_offers_the_keys_that_begin_with_it() {
        assert_eq!(
            suggestions_for("s"),
            vec!["size:", "sort:", "sym:", "symbol:", "sem:"]
        );
        assert_eq!(suggestions_for("mt"), vec!["mtime:"]);
        assert!(suggestions_for("zz").is_empty(), "no filter begins with zz");
    }

    /// A key being given its value offers that key's closed set, spelled
    /// whole.
    #[test]
    fn a_closed_set_offers_its_values_spelled_whole() {
        let values = suggestions_for("type:");
        assert!(values.contains(&"type:dir".to_string()), "{values:?}");
        assert!(values.contains(&"type:image".to_string()), "{values:?}");
        assert_eq!(suggestions_for("type:d"), vec!["type:dir", "type:doc"]);
        assert_eq!(
            suggestions_for("sort:m"),
            vec!["sort:mtime", "sort:modified"]
        );
    }

    /// An open value is the user's: the dialog offers nothing for it.
    #[test]
    fn an_open_value_offers_nothing() {
        assert!(
            suggestions_for("ext:").is_empty(),
            "an extension is the user's"
        );
        assert!(
            suggestions_for("size:>").is_empty(),
            "a range is the user's"
        );
        assert!(suggestions_for("in:").is_empty(), "a path is the user's");
        assert!(
            suggestions_for("nonsense:value").is_empty(),
            "a key nobody has has no values"
        );
    }

    /// Accepting a suggestion replaces the word at the caret and keeps what
    /// was typed before it.
    #[test]
    fn accepting_a_suggestion_replaces_the_word_and_keeps_the_rest() {
        let mut dialog = NewTab::new();
        dialog.switch_field();
        for c in "ext:pdf ty".chars() {
            dialog.type_char(c);
        }
        assert_eq!(dialog.suggestions(), vec!["type:"], "the word is ty");
        dialog.mark_next();
        assert!(dialog.accept(), "the marked suggestion is taken");
        assert_eq!(dialog.filters(), "ext:pdf type:");
        assert_eq!(dialog.marked(), None, "the list it was marked on is gone");
    }

    /// A word after a space is the empty word, so the whole list is offered
    /// again: the caret is at the start of a new word.
    #[test]
    fn a_word_after_a_space_is_the_empty_word() {
        let mut dialog = NewTab::new();
        dialog.switch_field();
        for c in "ext:pdf ".chars() {
            dialog.type_char(c);
        }
        assert_eq!(dialog.suggestions().len(), PRESET_FILTERS.len());
    }

    /// The name field has no suggestions: a name is not a filter.
    #[test]
    fn the_name_field_has_no_suggestions() {
        let mut dialog = NewTab::new();
        dialog.type_char('t');
        assert!(dialog.suggestions().is_empty());
        assert_eq!(dialog.selected_row(), 0);
    }

    /// The panel's rows are the two fields and then the suggestions, and the
    /// mark is on the field or on the suggestion that is marked.
    #[test]
    fn the_rows_are_the_two_fields_and_the_suggestions() {
        let mut dialog = NewTab::new();
        dialog.type_char('b');
        dialog.switch_field();
        for c in "s".chars() {
            dialog.type_char(c);
        }
        // `s` begins five keys: size, sort, sym, symbol and sem.
        let rows = dialog.rows(Lang::English);
        assert_eq!(rows.len(), 3 + 5, "{rows:?}");
        assert_eq!(rows[0].1, "b", "the name");
        assert_eq!(rows[1].1, "s▏", "the filters");
        assert_eq!(rows[2].1, "auto", "the languages");
        assert_eq!(rows[3].0, "size:", "the first suggestion");
        assert_eq!(rows[3].1, "<>10m | 1m..50m>", "and its parameter hint");
        assert_eq!(dialog.selected_row(), 1, "the keyboard is on the filters");
        dialog.mark_next();
        assert_eq!(
            dialog.selected_row(),
            3,
            "the mark moved to the first suggestion"
        );
        let marked_rows = dialog.rows(Lang::English);
        assert_eq!(
            marked_rows[1].1, "s",
            "caret hides while a suggestion is marked"
        );
        dialog.mark_previous();
        assert_eq!(dialog.selected_row(), 7, "and back round to the last");
    }

    #[test]
    fn language_order_field_suggests_and_creates_polyglot_tab() {
        let mut dialog = NewTab::new().with_detected_langs(vec![String::from("pt-br")]);
        for c in "Brasil".chars() {
            dialog.type_char(c);
        }
        dialog.switch_field();
        dialog.switch_field();
        assert_eq!(dialog.field(), Field::LangOrder);
        assert_eq!(dialog.selected_row(), 2);
        assert_eq!(dialog.suggestions()[0], "pt-br");
        for c in "pt-br, en".chars() {
            dialog.type_char(c);
        }
        let tab = dialog.tab(2);
        assert_eq!(tab.display_label(), "Brasil [PT>EN]");
    }

    /// The tab the dialog creates: the name typed, or the tab's own number
    /// when nobody typed one, and the filters trimmed.
    #[test]
    fn the_tab_is_the_name_or_the_number_and_the_filters() {
        let mut dialog = NewTab::new();
        assert_eq!(dialog.tab(4), Tab::with("4", ""), "no name is the number");
        for c in "big pdfs".chars() {
            dialog.type_char(c);
        }
        dialog.switch_field();
        for c in "  ext:pdf size:>10m  ".chars() {
            dialog.type_char(c);
        }
        assert_eq!(dialog.tab(4), Tab::with("big pdfs", "ext:pdf size:>10m"));
    }

    /// A mark does not survive a keystroke: the word it was on is gone.
    #[test]
    fn a_mark_does_not_survive_a_keystroke() {
        let mut dialog = NewTab::new();
        dialog.switch_field();
        dialog.type_char('s');
        dialog.mark_next();
        assert!(dialog.marked().is_some());
        dialog.type_char('i');
        assert_eq!(dialog.marked(), None);
        assert!(!dialog.accept(), "nothing is marked, so nothing is taken");
    }

    #[test]
    fn inline_editing_and_click_row_work_in_new_tab() {
        let mut dialog = NewTab::new();
        dialog.paste("docs");
        assert_eq!(dialog.name(), "docs");
        dialog.select_all();
        dialog.backspace();
        assert_eq!(dialog.name(), "");
        dialog.paste("reports");
        dialog.move_left();
        dialog.delete_forward();
        assert_eq!(dialog.name(), "report");
        assert!(dialog.undo());
        assert_eq!(dialog.name(), "reports");
        assert!(dialog.click_row(1));
        assert_eq!(dialog.field(), Field::Filters);
        dialog.paste("ty");
        assert!(dialog.click_row(3));
        assert_eq!(dialog.filters(), "type:");
        assert!(dialog.click_row(2));
        assert_eq!(dialog.field(), Field::LangOrder);
    }

    #[test]
    fn edit_mode_templates_and_multi_root_suggestions_work() {
        let dialog = NewTab::new().with_roots(vec!["/data/src".into(), "/mnt/docs".into()]);
        assert_eq!(dialog.editing_index(), None);
        let name_sugg = dialog.suggestions();
        assert!(name_sugg.len() == TAB_TEMPLATES.len() + 2);
        assert!(name_sugg[0].contains("Code"));
        assert!(name_sugg.last().unwrap().contains("in:/mnt/docs"));

        let mut d = dialog.clone();
        d.mark_next();
        assert!(d.accept());
        assert_eq!(d.name(), "Code");
        assert_eq!(d.filters(), "type:code");

        let mut root_d = NewTab::new().with_roots(vec!["/data/src".into()]);
        root_d.switch_field();
        root_d.paste("in:da");
        assert!(root_d.suggestions().contains(&"in:/data/src".to_string()));

        let existing = Tab::with("Docs", "type:doc")
            .with_pinned(true)
            .with_mode(Some(SearchMode::Semantic))
            .with_accent(Some(Rgb { r: 1, g: 2, b: 3 }));
        let mut edit = NewTab::for_edit(2, &existing);
        assert_eq!(edit.editing_index(), Some(2));
        assert!(edit.suggestions().is_empty());
        edit.clear_field();
        edit.paste("Manuals");
        let built = edit.tab(1);
        assert_eq!(built.label, "Manuals");
        assert!(built.pinned);
        assert_eq!(built.mode, Some(SearchMode::Semantic));
        assert_eq!(built.accent, Some(Rgb { r: 1, g: 2, b: 3 }));
    }

    #[test]
    fn new_tab_defaults_languages_to_auto_and_replaces_cleanly() {
        let dialog = NewTab::new();
        assert_eq!(dialog.langs(), "auto");
        assert_eq!(dialog.rows(Lang::English)[2].1, "auto");
        assert!(dialog.tab(1).lang_order.is_auto());

        // Switching to LangOrder with untouched "auto" still offers detected + catalog
        // suggestions, and accepting a suggestion replaces "auto" cleanly.
        let mut d_accept = NewTab::new().with_detected_langs(vec![String::from("pt-br")]);
        d_accept.switch_field();
        d_accept.switch_field();
        assert_eq!(d_accept.field(), Field::LangOrder);
        assert_eq!(d_accept.suggestions()[0], "pt-br");
        d_accept.mark_next();
        assert!(d_accept.accept());
        assert_eq!(d_accept.langs(), "pt-br");

        // Typing directly replaces selected "auto" instead of appending "autopt-br".
        let mut d_type = NewTab::new();
        d_type.switch_field();
        d_type.switch_field();
        for c in "pt-br, en".chars() {
            d_type.type_char(c);
        }
        assert_eq!(d_type.langs(), "pt-br, en");

        // Applying a template with empty langs keeps "auto".
        let mut d_tpl = NewTab::new();
        d_tpl.mark_next();
        assert!(d_tpl.accept());
        assert_eq!(d_tpl.name(), "Code");
        assert_eq!(d_tpl.langs(), "auto");

        // for_edit displays "auto" for auto tabs and CSV for explicit language tabs.
        let auto_tab = Tab::with("Notes", "type:doc");
        assert_eq!(NewTab::for_edit(0, &auto_tab).langs(), "auto");
        let custom_tab = Tab::with("Docs", "type:doc")
            .with_lang_order(crate::lang_pref::LangOrder::parse("pt-br, en"));
        assert_eq!(NewTab::for_edit(1, &custom_tab).langs(), "pt-br,en");
    }

    #[test]
    fn open_filter_examples_hints_colon_accept_and_prev_field_work() {
        // `suggestions_for` stays closed-set only.
        assert!(suggestions_for("ext:").is_empty());

        let mut dialog = NewTab::new();
        dialog.switch_field();
        assert_eq!(dialog.field(), Field::Filters);
        assert_eq!(dialog.rows(Lang::English)[1].1, "▏");

        // Highlight `ext:` and press `:` to accept it cleanly.
        dialog.mark_next();
        assert_eq!(dialog.marked(), Some(0));
        dialog.type_char(':');
        assert_eq!(dialog.filters(), "ext:");
        assert_eq!(dialog.marked(), None);
        assert_eq!(dialog.rows(Lang::English)[1].1, "ext:▏");

        // Open-value examples appear for `ext:` with hint on the first row.
        let ex = dialog.suggestions();
        assert!(ex.contains(&"ext:pdf".to_string()), "{ex:?}");
        assert!(ex.contains(&"ext:rs".to_string()), "{ex:?}");
        let rows = dialog.rows(Lang::English);
        assert_eq!(rows[3].1, "type any value");

        // Typing a custom value filters out examples cleanly without blocking input.
        for c in "toml".chars() {
            dialog.type_char(c);
        }
        assert_eq!(dialog.filters(), "ext:toml");
        assert!(dialog.suggestions().is_empty());

        // Also check size/mtime/limit examples.
        dialog.clear_field();
        dialog.paste("size:");
        assert!(dialog.suggestions().contains(&"size:>10m".to_string()));
        dialog.clear_field();
        dialog.paste("mtime:");
        assert!(dialog.suggestions().contains(&"mtime:<7d".to_string()));
        dialog.clear_field();
        dialog.paste("limit:");
        assert!(dialog.suggestions().contains(&"limit:100".to_string()));

        // Reverse field cycling.
        dialog.switch_field_prev();
        assert_eq!(dialog.field(), Field::Name);
        dialog.switch_field_prev();
        assert_eq!(dialog.field(), Field::LangOrder);
        dialog.switch_field_prev();
        assert_eq!(dialog.field(), Field::Filters);

        // Comma-chained ext suggestions & localized hint.
        let mut ext_d = NewTab::new().with_top_exts(vec!["zig".into(), "pdf".into()]);
        ext_d.switch_field();
        ext_d.paste("ext:");
        assert_eq!(ext_d.suggestions()[0], "ext:zig");
        assert_eq!(ext_d.rows(Lang::Portuguese)[3].1, "digite qualquer valor");
        assert!(
            ext_d
                .filter_warning(Lang::English)
                .unwrap()
                .contains("ext:")
        );
        ext_d.paste("pdf,");
        let chained = ext_d.suggestions();
        assert!(chained.contains(&"ext:pdf,zig".to_string()), "{chained:?}");
        assert!(!chained.contains(&"ext:pdf,pdf".to_string()), "{chained:?}");

        // Typo warning for misspelled filter key.
        ext_d.clear_field();
        ext_d.paste("ex:pdf");
        let typo = ext_d.filter_warning(Lang::English).unwrap();
        assert!(typo.contains("ext:"), "{typo}");

        // Metadata cycling helpers keep Tab attributes updated.
        ext_d.toggle_pinned();
        ext_d.cycle_mode();
        ext_d.cycle_sort();
        ext_d.cycle_accent();
        assert!(ext_d.meta_badges().contains("pinned"));
        let built = ext_d.tab(1);
        assert!(built.pinned);
        assert_eq!(built.mode, Some(SearchMode::Content));
        assert_eq!(built.sort, Some(Sort::Score));
        assert!(built.accent.is_some());

        // Saved presets appear after built-in templates and roots, and populate full Tab config on accept.
        let preset_tab = Tab::with("Legal PDFs", "ext:pdf mtime:<90d")
            .with_mode(Some(SearchMode::Content))
            .with_pinned(true);
        let mut with_saved = NewTab::new()
            .with_roots(vec!["/work".into()])
            .with_saved_presets(vec![SavedPreset {
                tab: preset_tab.clone(),
                description: "Contracts & agreements".into(),
            }]);
        let sugg = with_saved.suggestions();
        let saved_idx = TAB_TEMPLATES.len() + 1;
        assert!(sugg[saved_idx].starts_with("saved: Legal PDFs"));
        assert_eq!(
            with_saved.rows(Lang::English)[3 + saved_idx].1,
            "Contracts & agreements"
        );
        assert!(with_saved.click_row(3 + saved_idx));
        assert_eq!(with_saved.tab(1), preset_tab);
    }
}
