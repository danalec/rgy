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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewTab {
    name: Query,
    filters: Query,
    langs: Query,
    detected_langs: Vec<String>,
    roots: Vec<String>,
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
        if !tab.lang_order.is_auto() {
            dialog.langs.set_text(tab.lang_order.format_csv());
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
                out
            }
            Field::Filters => {
                let word = self.word();
                let mut out = suggestions_for(word);
                if let Some((key, typed)) = word.split_once(':')
                    && (key.eq_ignore_ascii_case("in") || key.eq_ignore_ascii_case("dir"))
                {
                    let key_lower = key.to_ascii_lowercase();
                    let typed_lower = typed.to_ascii_lowercase();
                    for root in &self.roots {
                        if typed_lower.is_empty()
                            || root.to_ascii_lowercase().contains(&typed_lower)
                        {
                            out.push(format!("{key_lower}:{root}"));
                        }
                    }
                }
                out
            }
            Field::LangOrder => {
                let detected: Vec<&str> = self.detected_langs.iter().map(String::as_str).collect();
                crate::lang_pref::LangOrder::suggestions(self.word(), &detected)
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
                self.langs.set_text(tpl.langs.to_string());
                self.langs.end();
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
        let mut rows = Vec::new();
        rows.push((text.new_tab_name.to_string(), self.name.text().to_string()));
        rows.push((
            text.new_tab_filters.to_string(),
            self.filters.text().to_string(),
        ));
        rows.push((
            text.new_tab_langs.to_string(),
            self.langs.text().to_string(),
        ));
        for suggestion in self.suggestions() {
            rows.push((suggestion, String::new()));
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
        assert_eq!(rows[1].1, "s", "the filters");
        assert_eq!(rows[2].1, "", "the languages");
        assert_eq!(rows[3].0, "size:", "the first suggestion");
        assert_eq!(dialog.selected_row(), 1, "the keyboard is on the filters");
        dialog.mark_next();
        assert_eq!(
            dialog.selected_row(),
            3,
            "the mark moved to the first suggestion"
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
}
