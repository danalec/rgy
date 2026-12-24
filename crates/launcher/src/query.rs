// SPDX-License-Identifier: AGPL-3.0-only

//! What the user typed, and the engine's version of it.
//!
//! The launcher has a small vocabulary of its own — `file:`, `folder:`,
//! `doc:`, `pic:`, `video:`, `audio:` — and the engine has a larger one.
//! The launcher rewrites its words into the engine's and sends that; the
//! user never sees the rewrite.
//!
//! # Why the rewrite and not new filters
//!
//! The engine already has a `folder:` and it means the folder **axis** —
//! "the name matches in one of the path's folders" — and it is exercised
//! by a dozen tests and by the manual. A second `folder:` that meant
//! "folders only" would either break that or need a rule about which one
//! wins, and a rule that depends on the value is a rule a reader cannot
//! check. So the short words are the launcher's, and the launcher is the
//! only thing that has to know them.
//!
//! The launcher's `folder:` therefore means **a directory**: it is a type
//! filter, and it becomes the engine's `type:dir`. The engine's own
//! `folder:` axis — "the folder the file is in matches" — is a different
//! question, and it is not reachable from the launcher: the word is
//! rewritten before the engine sees the query.
//!
//! The rewrite is a whole-word substitution, and it only fires on the bare
//! word: `pic:` is the filter, and `pic:png` is not — that is an unknown
//! prefix, and the engine fails it closed rather than guessing.
//!
//! # The caret
//!
//! The caret is counted in **characters**, not bytes: the caret is between
//! characters, and deleting half of an emoji is not a thing a person can
//! undo. The byte offset is computed when the text is touched, so the hot
//! path — typing — is one push and one offset.

use alloc::string::{String, ToString as _};
use alloc::vec::Vec;

/// The character a one-line field takes, and `None` for the one it refuses.
///
/// The field is one line, and both faces draw it in one line: a character
/// that the terminal reads as something other than text — a line break, an
/// escape — cannot be in it. In the terminal it would put the rest of the
/// row on the row below, and a pasted escape would be the terminal's own
/// (`\e[2J` clears the screen the user is looking at). In the window the
/// daemon would be asked a question the field does not show.
///
/// Such a character is the separator between two words: it becomes a space
/// when there is text before it, and nothing when there is not. `before` is
/// the text the field holds before the character arrives.
///
/// The set of characters is the model's own: a query with a control
/// character in it is not a query
/// ([`crate::queries::Queries::keeps`]), and the field is a query.
pub fn field_char(c: char, before: &str) -> Option<char> {
    if !c.is_control() {
        return Some(c);
    }
    if before.is_empty() || before.ends_with(' ') {
        return None;
    }
    Some(' ')
}

/// One logical line of a multiline input field, excluding its trailing `\n`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputLine<'a> {
    pub text: &'a str,
    /// Character offset of the first character on this line.
    pub start: usize,
    /// Character offset immediately after this line's text (before any `\n`).
    pub end: usize,
}

/// Split `text` on `\n`, always returning at least one [`InputLine`].
pub fn split_lines(text: &str) -> Vec<InputLine<'_>> {
    let mut lines = Vec::new();
    let mut char_pos = 0usize;
    let mut byte_start = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if ch == '\n' {
            let slice = &text[byte_start..byte_idx];
            lines.push(InputLine {
                text: slice,
                start: char_pos - slice.chars().count(),
                end: char_pos,
            });
            char_pos += 1;
            byte_start = byte_idx + 1;
        } else {
            char_pos += 1;
        }
    }
    let tail = &text[byte_start..];
    lines.push(InputLine {
        text: tail,
        start: char_pos - tail.chars().count(),
        end: char_pos,
    });
    lines
}

/// Return `(line_index, column_chars)` for `caret` in `lines`.
pub fn caret_line_col(lines: &[InputLine<'_>], caret: usize) -> (usize, usize) {
    for (idx, line) in lines.iter().enumerate() {
        if caret <= line.end {
            return (idx, caret.saturating_sub(line.start));
        }
    }
    if let Some(last) = lines.last() {
        (lines.len() - 1, last.end.saturating_sub(last.start))
    } else {
        (0, 0)
    }
}

/// Return `(first_line, visible_count)` scrolling `total` lines to keep `caret_line` visible.
pub fn visible_line_window(total: usize, caret_line: usize, max_visible: usize) -> (usize, usize) {
    let count = total.min(max_visible.max(1));
    if count == 0 {
        return (0, 0);
    }
    let caret_line = caret_line.min(total.saturating_sub(1));
    let first = caret_line
        .saturating_add(1)
        .saturating_sub(count)
        .min(total.saturating_sub(count));
    (first, count)
}

/// The text a one-line field holds: a paste with the characters that are
/// not text turned into the separators they are.
///
/// `before` is the text the field holds before the paste arrives. The
/// whole of the paste is kept, and the paste goes in one piece: a paste of
/// a hundred kilobytes is a hundred thousand moves of a hundred kilobytes
/// if it is typed one character at a time.
pub fn one_line(before: &str, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    // The last character that went in: what the next one is separated
    // from. A field that ends with a space has already separated what
    // comes next.
    let mut tail = before
        .chars()
        .last()
        .map(|c| c.to_string())
        .unwrap_or_default();
    for c in text.chars() {
        let Some(taken) = field_char(c, &tail) else {
            continue;
        };
        tail.clear();
        tail.push(taken);
        out.push(taken);
    }
    out
}

/// Sanitize a multiline text block for insertion into a query field.
///
/// Normalizes `\r\n` and `\r` to `\n`, preserves every line break (including
/// blank lines), and applies [`field_char`] to all other characters so raw
/// control or escape bytes cannot enter the field.
pub fn multi_line(before: &str, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut tail = before
        .rsplit('\n')
        .next()
        .and_then(|line| line.chars().last())
        .map(|c| c.to_string())
        .unwrap_or_default();
    let mut chars = text.chars().peekable();
    let mut in_indent = before
        .rsplit('\n')
        .next()
        .is_some_and(|line| line.bytes().all(|b| b == b' '));
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
            tail.clear();
            in_indent = true;
            continue;
        }
        if c == '\n' {
            out.push('\n');
            tail.clear();
            in_indent = true;
            continue;
        }
        if c == '\t' && in_indent {
            out.push_str("  ");
            tail.clear();
            tail.push(' ');
            continue;
        }
        if c != ' ' {
            in_indent = false;
        }
        let Some(taken) = field_char(c, &tail) else {
            continue;
        };
        tail.clear();
        tail.push(taken);
        out.push(taken);
    }
    out
}

/// The short filters the launcher offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortFilter {
    /// `file:` — files, and not folders.
    File,
    /// `folder:` — folders, and not files.
    ///
    /// In the launcher `folder:` is a **type filter**: it means "a
    /// directory", and it is rewritten into the engine's `type:dir`
    /// before the engine ever sees the query. The engine has a `folder:`
    /// of its own, and there it is an **axis** — "the folder the file is
    /// in matches" — which is a different question. The launcher's word
    /// wins here, and the engine's axis is not reachable from the
    /// launcher: a query that meant it would have to keep the word
    /// whole, and the launcher rewrites it.
    Folder,
    /// `doc:` — the document extension set.
    Doc,
    /// `pic:` — the image extension set.
    Pic,
    /// `video:` — the video extension set.
    Video,
    /// `audio:` — the audio extension set.
    Audio,
}

impl ShortFilter {
    /// The short word, with its colon.
    pub fn word(&self) -> &'static str {
        match self {
            ShortFilter::File => "file:",
            ShortFilter::Folder => "folder:",
            ShortFilter::Doc => "doc:",
            ShortFilter::Pic => "pic:",
            ShortFilter::Video => "video:",
            ShortFilter::Audio => "audio:",
        }
    }

    /// The engine's word for the same thing.
    ///
    /// The names the engine's `type:` filter knows: `file` and `dir` are
    /// kinds, and the rest are the extension sets.
    pub fn engine_word(&self) -> &'static str {
        match self {
            ShortFilter::File => "type:file",
            ShortFilter::Folder => "type:dir",
            ShortFilter::Doc => "type:doc",
            ShortFilter::Pic => "type:image",
            ShortFilter::Video => "type:video",
            ShortFilter::Audio => "type:audio",
        }
    }

    /// The filter a bare word names, if it names one.
    pub fn of_word(word: &str) -> Option<ShortFilter> {
        match word {
            "file:" => Some(ShortFilter::File),
            "folder:" => Some(ShortFilter::Folder),
            "doc:" => Some(ShortFilter::Doc),
            "pic:" => Some(ShortFilter::Pic),
            "video:" => Some(ShortFilter::Video),
            "audio:" => Some(ShortFilter::Audio),
            _ => None,
        }
    }

    /// The filter a word starts with, if it starts with one.
    ///
    /// The short word is a **prefix**, not a whole word: `doc:invoice` is
    /// the filter *and* a name — "the documents called invoice" — and the
    /// engine reads the two as separate words.
    ///
    /// The prefix has to be the whole head of the word: `files:` is not
    /// `file:`, and the engine fails it closed, which is the right answer
    /// for a word it does not know.
    pub fn of_prefix(word: &str) -> Option<(ShortFilter, &str)> {
        for filter in ShortFilter::all() {
            if let Some(rest) = word.strip_prefix(filter.word()) {
                return Some((*filter, rest));
            }
        }
        None
    }

    /// Every short filter, in the order the launcher offers them.
    pub fn all() -> &'static [ShortFilter] {
        &[
            ShortFilter::File,
            ShortFilter::Folder,
            ShortFilter::Doc,
            ShortFilter::Pic,
            ShortFilter::Video,
            ShortFilter::Audio,
        ]
    }
}

/// The words Tab completes in the field: every word with a colon that the
/// launcher and the engine read — the launcher's six short filters, the
/// content prefixes, and the engine's own name filters, which reach the
/// engine exactly as typed.
///
/// A filter is a word with a colon, and nobody remembers six of them: Tab
/// finishes the word the caret ends from this list. The list is written
/// out rather than built, because a `const` cannot concatenate the three
/// tables it comes from — and the test beside it holds it to them, so a
/// filter added to one of the tables and not here is a test that fails.
pub const FILTER_WORDS: &[&str] = &[
    // The launcher's short filters (`ShortFilter`).
    "file:",
    "folder:",
    "doc:",
    "pic:",
    "video:",
    "audio:",
    "star:",
    // The content prefixes (`layer::CONTENT_PREFIXES`).
    "grep:",
    "content:",
    "regex:",
    "multiline:",
    "ml:",
    "multiline-dotall:",
    "fuzzy:",
    "fz:",
    "jpath:",
    "json:",
    "fact:",
    "sym:",
    "sem:",
    "hybrid:",
    "lex:", // The engine's own name filters.
    "ext:",
    "type:",
    "dir:",
    "size:",
    "mtime:",
    "in:",
    "re:",
];

/// What Tab adds to `word` to make it a filter word.
///
/// `word` is the word the caret ends. The answer is the rest of what the
/// filter words that begin with it share — the whole of the word's
/// remainder when only one does, and the common part when several do
/// (`f` is not completed: `file:` and `folder:` share nothing more). A
/// word that is already a whole filter word, or the start of none, gets
/// nothing: Tab on a finished word is a key that changes nothing.
pub fn filter_completion(word: &str) -> Option<&'static str> {
    completion_in(word, FILTER_WORDS.iter().copied())
}

/// If `text` is a `star:` query (e.g. `"star:"` or `"star:report"`), returns
/// the filter substring after `star:` (trimmed).
pub fn is_star_query(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let prefix = trimmed.get(..5)?;
    if prefix.eq_ignore_ascii_case("star:") {
        Some(trimmed[5..].trim())
    } else {
        None
    }
}

/// Inline dimmed suffix that `Tab` would complete when the caret is at the end
/// of the query.
pub fn ghost_suffix(text: &str, caret: usize) -> Option<String> {
    if text.is_empty() || caret != text.chars().count() {
        return None;
    }
    let trimmed = text.trim_start();
    if let Some(word) = crate::commands::strip_prefix(trimmed) {
        if word.is_empty() || word.chars().any(char::is_whitespace) {
            return None;
        }
        if trimmed.starts_with('/') {
            let candidates = crate::commands::COMMANDS
                .iter()
                .map(|c| c.name)
                .chain(core::iter::once("config"));
            return completion_in(word, candidates).map(String::from);
        }
        return crate::commands::completion(word).map(String::from);
    }
    let last_word = match text.rsplit_once(char::is_whitespace) {
        Some((_, rest)) => rest,
        None => text,
    };
    if last_word.is_empty() {
        return None;
    }
    if last_word.contains(':') {
        let suggestions = crate::newtab::suggestions_for(last_word);
        let first = suggestions.first()?;
        if first.len() > last_word.len()
            && first
                .get(..last_word.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(last_word))
        {
            return Some(first[last_word.len()..].to_string());
        }
        return None;
    }
    filter_completion(last_word).map(String::from)
}

/// Returns `true` when `query` is browsing a filesystem path (`~/...`, `/...`, `C:\...`).
pub fn is_path_browse_query(query: &str) -> bool {
    let trimmed = query.trim_start();
    if trimmed.starts_with("~/")
        || trimmed.starts_with("~\\")
        || trimmed == "/"
        || (trimmed.starts_with('/') && trimmed[1..].contains('/'))
        || trimmed.starts_with("\\\\")
    {
        return true;
    }
    let bytes = trimmed.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

/// Format a directory path as a browsing query ending in a platform separator.
pub fn enter_directory_query(dir_path: &str) -> String {
    let trimmed = dir_path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return String::from("/");
    }
    let sep = if trimmed.contains('\\') || (trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':') {
        '\\'
    } else {
        '/'
    };
    let mut out = String::from(trimmed);
    out.push(sep);
    out
}

/// Step up one directory level when `query` is browsing a path, or return `None`.
pub fn pop_directory_query(query: &str) -> Option<String> {
    if !is_path_browse_query(query) {
        return None;
    }
    let trimmed = query.trim();
    if !trimmed.ends_with(['/', '\\']) {
        return None;
    }
    if trimmed == "/" || trimmed == "~/" || trimmed == "~\\" {
        return Some(String::new());
    }
    if trimmed.len() <= 3 && trimmed.as_bytes().get(1) == Some(&b':') {
        return Some(String::new());
    }
    let without_trailing = trimmed.trim_end_matches(['/', '\\']);
    let sep = if without_trailing.contains('\\') {
        '\\'
    } else {
        '/'
    };
    match without_trailing.rfind(['/', '\\']) {
        Some(0) => Some(String::from(&without_trailing[..1])),
        Some(pos) => {
            let mut parent = String::from(&without_trailing[..pos]);
            parent.push(sep);
            Some(parent)
        }
        None => Some(String::new()),
    }
}

/// Separator used when browsing inside an archive (`bundle.zip!/inner/path`).
pub const ARCHIVE_SEP: &str = "!/";

/// Split an in-archive browse query (`<archive_path>!/<member_filter>`).
pub fn split_archive_query(query: &str) -> Option<(&str, &str)> {
    let trimmed = query.trim();
    let (archive, member) = trimmed.split_once(ARCHIVE_SEP)?;
    if archive.is_empty() {
        return None;
    }
    Some((archive, member))
}

/// Build the browse query that enters `archive_path`.
pub fn enter_archive_query(archive_path: &str) -> String {
    let mut out = String::from(archive_path.trim_end_matches(['/', '\\']));
    out.push_str(ARCHIVE_SEP);
    out
}

/// Step back out of an archive browse query, returning its parent folder query.
pub fn pop_archive_query(query: &str) -> Option<String> {
    let (archive, member) = split_archive_query(query)?;
    if !member.is_empty() {
        return None;
    }
    let sep = if archive.contains('\\') { '\\' } else { '/' };
    match archive.rfind(['/', '\\']) {
        Some(0) => Some(String::from(&archive[..1])),
        Some(pos) => {
            let mut parent = String::from(&archive[..pos]);
            parent.push(sep);
            Some(parent)
        }
        None => Some(String::new()),
    }
}

/// What Tab adds to `word` to finish it into one of the `candidates`.
///
/// The rule every completion of the launcher follows, and the only place
/// it is written: the answer is what the candidates that begin with the
/// word share from their start — the whole of the word's remainder when
/// only one does, and the common part when several do. A word that is
/// already a whole candidate, or that none begins with, gets nothing: Tab
/// on a finished word is a key that changes nothing.
pub fn completion_in<'a>(word: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut shared: Option<&'a str> = None;
    for candidate in candidates {
        if !candidate.starts_with(word) {
            continue;
        }
        shared = Some(match shared {
            None => candidate,
            Some(so_far) => &so_far[..common_len(so_far, candidate)],
        });
    }
    let shared = shared?;
    if shared.len() == word.len() {
        return None;
    }
    Some(&shared[word.len()..])
}

/// How many bytes two strings share from their starts.
///
/// The cut is moved back to a character boundary: the filter words are
/// ASCII today, and a list that grew an accent would otherwise cut one
/// in half.
fn common_len(a: &str, b: &str) -> usize {
    let mut n = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    while n > 0 && !a.is_char_boundary(n) {
        n -= 1;
    }
    n
}

/// A snapshot of the query field before an edit, so `Ctrl+Z` / `Ctrl+Y`
/// can walk backward and forward through the user's changes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct QuerySnapshot {
    text: String,
    caret: usize,
    anchor: Option<usize>,
}

/// How many edits `Query` keeps on its undo and redo stacks.
const UNDO_CAP: usize = 64;

/// What the user typed.
#[derive(Debug, Clone, Default)]
pub struct Query {
    text: String,
    /// The caret, counted in characters from the start of the text.
    caret: usize,
    /// The other end of the selection, when there is one.
    ///
    /// A selection is two places and an order: the anchor is where it
    /// began and the caret is where it is now, and the pair is read in
    /// either direction — a selection dragged to the left is the same
    /// selection as one dragged to the right.
    anchor: Option<usize>,
    /// Snapshots saved before edits, newest at the end.
    undo: Vec<QuerySnapshot>,
    /// Snapshots popped by [`Query::undo`], cleared on any new edit.
    redo: Vec<QuerySnapshot>,
}

impl PartialEq for Query {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text && self.caret == other.caret && self.anchor == other.anchor
    }
}

impl Eq for Query {}

impl Query {
    /// An empty query.
    pub fn new() -> Query {
        Query {
            text: String::new(),
            caret: 0,
            anchor: None,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    /// Save the current field state for undo and clear redo.
    fn snapshot(&mut self) {
        if self.undo.len() >= UNDO_CAP {
            self.undo.remove(0);
        }
        self.undo.push(QuerySnapshot {
            text: self.text.clone(),
            caret: self.caret,
            anchor: self.anchor,
        });
        self.redo.clear();
    }

    /// Undo the last edit (`Ctrl+Z`), returning `true` when the field changed.
    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        if self.redo.len() >= UNDO_CAP {
            self.redo.remove(0);
        }
        self.redo.push(QuerySnapshot {
            text: core::mem::replace(&mut self.text, prev.text),
            caret: self.caret,
            anchor: self.anchor,
        });
        self.caret = prev.caret;
        self.anchor = prev.anchor;
        true
    }

    /// Redo the last undone edit (`Ctrl+Y` / `Ctrl+Shift+Z`), returning `true` when the field changed.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        if self.undo.len() >= UNDO_CAP {
            self.undo.remove(0);
        }
        self.undo.push(QuerySnapshot {
            text: core::mem::replace(&mut self.text, next.text),
            caret: self.caret,
            anchor: self.anchor,
        });
        self.caret = next.caret;
        self.anchor = next.anchor;
        true
    }

    /// The query, as the user typed it, from a text.
    ///
    /// The caret goes to the end: the text arrived from somewhere else —
    /// a command line, a daemon's question — and there is no position in
    /// it to be remembered.
    pub fn of(text: &str) -> Query {
        let mut query = Query::new();
        query.set_text(String::from(text));
        query.undo.clear();
        query.redo.clear();
        query
    }

    /// The text, as the user typed it.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The caret, counted in characters from the start.
    pub fn caret(&self) -> usize {
        self.caret
    }

    /// The characters the text holds.
    pub fn len(&self) -> usize {
        self.text.chars().count()
    }

    /// Whether the field is empty.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The selection, as a start and an end **in order**.
    ///
    /// `None` when nothing is selected: a field with no anchor, and a
    /// field whose anchor sits on its caret, are both a field with no
    /// selection — the second is what a click that selects nothing
    /// leaves, and drawing it would be drawing an empty band.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let (start, end) = if anchor <= self.caret {
            (anchor, self.caret)
        } else {
            (self.caret, anchor)
        };
        (start < end).then_some((start, end))
    }

    /// The selected text.
    pub fn selected(&self) -> Option<&str> {
        let (start, end) = self.selection()?;
        let from = self.byte_offset(start);
        let to = self.byte_offset(end);
        Some(&self.text[from..to])
    }

    /// Select everything, with the caret at the end.
    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.len();
    }

    /// Begin a selection where the caret is: what a click that starts a
    /// drag does, and what the shift key does before it moves.
    pub fn start_selection(&mut self) {
        if self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
    }

    /// Drop the selection and leave the caret where it is.
    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    /// Whether something is selected.
    pub fn has_selection(&self) -> bool {
        self.selection().is_some()
    }

    /// Remove what is selected, and say where the caret lands.
    ///
    /// The caret goes to the start of what went, which is where the text
    /// left and the text right meet. False when nothing was selected, so
    /// a caller can tell "there was nothing" from "the selection went".
    fn cut_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection() else {
            return false;
        };
        let from = self.byte_offset(start);
        let to = self.byte_offset(end);
        self.text.replace_range(from..to, "");
        self.caret = start;
        self.anchor = None;
        true
    }

    /// Move the caret one character left, dropping the selection.
    ///
    /// A plain arrow over a selection collapses it: left goes to its
    /// **start** and right to its end, which is what every field does.
    pub fn collapse_to_left(&mut self) {
        if let Some((start, _)) = self.selection() {
            self.caret = start;
        }
        self.anchor = None;
    }

    /// The same, to the right.
    pub fn collapse_to_right(&mut self) {
        if let Some((_, end)) = self.selection() {
            self.caret = end;
        }
        self.anchor = None;
    }

    /// Put the caret at a place, counted in characters from the start.
    ///
    /// The place is clamped to the text: a point past the last character
    /// is the end and one before the first is the start. It is what a
    /// click in the field asks for; the anchor decides whether it
    /// extends a selection or replaces one.
    pub fn set_caret(&mut self, at: usize) {
        self.caret = at.min(self.len());
    }

    /// Move the caret to a place, keeping the anchor: a drag in flight,
    /// or a shift+click.
    pub fn select_to(&mut self, at: usize) {
        self.start_selection();
        self.set_caret(at);
    }

    /// Extend the selection one character to the left.
    pub fn extend_left(&mut self) -> bool {
        self.start_selection();
        let moved = self.caret > 0;
        self.caret = self.caret.saturating_sub(1);
        moved
    }

    /// Extend the selection one character to the right.
    pub fn extend_right(&mut self) -> bool {
        self.start_selection();
        let moved = self.caret < self.len();
        self.caret = (self.caret + 1).min(self.len());
        moved
    }

    /// Extend the selection to the start of the text.
    pub fn extend_home(&mut self) {
        self.start_selection();
        self.caret = 0;
    }

    /// Extend the selection to the end of the text.
    pub fn extend_end(&mut self) {
        self.start_selection();
        self.caret = self.len();
    }

    /// Move the caret vertically across logical `\n` lines, keeping the column
    /// clamped to the target line length. When `extend` is true, updates the
    /// selection instead of clearing it. Returns `true` if caret or anchor moved.
    pub fn move_line(&mut self, delta: isize, extend: bool) -> bool {
        let lines = split_lines(&self.text);
        let (line_idx, col) = caret_line_col(&lines, self.caret);
        let target = line_idx as isize + delta;
        if target < 0 || target >= lines.len() as isize {
            return false;
        }
        let dst = &lines[target as usize];
        let target_col = col.min(dst.end.saturating_sub(dst.start));
        let new_caret = dst.start + target_col;
        let old_caret = self.caret;
        let old_anchor = self.anchor;
        if extend {
            self.start_selection();
            self.set_caret(new_caret);
        } else {
            self.anchor = None;
            self.set_caret(new_caret);
        }
        self.caret != old_caret || self.anchor != old_anchor
    }

    /// Cut the selected text (`Ctrl+X`), returning it so the caller can put
    /// it on the clipboard. Returns `None` when nothing is selected.
    pub fn cut_selected(&mut self) -> Option<String> {
        let selected = String::from(self.selected()?);
        self.snapshot();
        self.cut_selection();
        Some(selected)
    }

    /// Select the word under `index` (in characters) on a double click.
    pub fn select_word_at(&mut self, index: usize) {
        let len = self.len();
        if len == 0 {
            self.anchor = None;
            self.caret = 0;
            return;
        }
        let target = if index >= len { len - 1 } else { index };
        let at = self.byte_offset(target);
        let is_space = self.text[at..].starts_with([' ', '\n']);
        let (start_byte, end_byte) = if is_space {
            let start = self.text[..at]
                .char_indices()
                .rev()
                .find(|&(_, ch)| ch != ' ' && ch != '\n')
                .map(|(i, ch)| i + ch.len_utf8())
                .unwrap_or(0);
            let end = self.text[at..]
                .char_indices()
                .find(|&(_, ch)| ch != ' ' && ch != '\n')
                .map(|(i, _)| at + i)
                .unwrap_or(self.text.len());
            (start, end)
        } else {
            let start = self.text[..at]
                .rfind([' ', '\n'])
                .map(|i| i + 1)
                .unwrap_or(0);
            let end = self.text[at..]
                .find([' ', '\n'])
                .map(|i| at + i)
                .unwrap_or(self.text.len());
            (start, end)
        };
        let anchor = self.text[..start_byte].chars().count();
        let caret = self.text[..end_byte].chars().count();
        if anchor == caret {
            self.anchor = None;
        } else {
            self.anchor = Some(anchor);
        }
        self.caret = caret;
    }

    /// Replace the text.
    ///
    /// The caret goes to the end: the text arrived from somewhere else —
    /// a paste, a command line — and there is no position in it to be
    /// remembered.
    pub fn set_text(&mut self, text: String) {
        if self.text != text {
            self.snapshot();
        }
        self.caret = text.chars().count();
        self.anchor = None;
        self.text = text;
    }

    /// Type an explicit newline (`\n`) at the caret, expanding the input box.
    pub fn insert_newline(&mut self) -> bool {
        self.snapshot();
        self.cut_selection();
        let at = self.byte_offset(self.caret);
        self.text.insert(at, '\n');
        self.caret += 1;
        true
    }

    /// Type one character.
    ///
    /// The character goes **at the caret**, not at the end: a caret that
    /// cannot be in the middle is a caret that is a decoration.
    ///
    /// A character that is not text is not typed: the field is one line
    /// ([`field_char`] says which characters that rules out).
    pub fn insert(&mut self, ch: char) {
        // Typing over a selection replaces it, which is what the
        // selection is for.
        let had_selection = self.has_selection();
        let check_at = if had_selection {
            self.byte_offset(self.selection().map(|(a, _)| a).unwrap_or(0))
        } else {
            self.byte_offset(self.caret)
        };
        let accepted = field_char(ch, &self.text[..check_at]);
        if !had_selection && accepted.is_none() {
            return;
        }
        self.snapshot();
        self.cut_selection();
        let at = self.byte_offset(self.caret);
        let Some(ch) = field_char(ch, &self.text[..at]) else {
            return;
        };
        self.text.insert(at, ch);
        self.caret += 1;
    }

    /// Type a whole string, the way a paste arrives.
    ///
    /// The text goes **at the caret** and the caret walks with it: a paste
    /// is a hundred keystrokes that arrived at once, and a caret that
    /// stays where it was is a caret that lies about where the text is.
    ///
    /// It goes in **one** piece. Typing it character by character moves
    /// the whole text once per character, and a paste of a hundred
    /// kilobytes is a hundred thousand moves of a hundred kilobytes: a
    /// launcher that spends two seconds on a paste is a launcher that
    /// looks hung, and one that spends minutes on a megabyte never comes
    /// back.
    ///
    /// The text that goes in is the text a one-line field holds
    /// ([`one_line`]): the characters that are not text are the
    /// separators they are, and the rest of the paste is kept.
    pub fn insert_str(&mut self, text: &str) {
        let had_selection = self.has_selection();
        let check_at = if had_selection {
            self.byte_offset(self.selection().map(|(a, _)| a).unwrap_or(0))
        } else {
            self.byte_offset(self.caret)
        };
        let clean = one_line(&self.text[..check_at], text);
        if clean.is_empty() {
            if had_selection {
                self.snapshot();
                self.cut_selection();
            }
            return;
        }
        self.snapshot();
        self.cut_selection();
        let at = self.byte_offset(self.caret);
        self.text.insert_str(at, &clean);
        // The caret counts **characters**: the text may be longer in bytes
        // than in characters, and a caret that counts bytes walks into
        // the middle of an accent.
        self.caret += clean.chars().count();
    }

    /// Insert a multiline block at the caret while preserving `\n` line breaks.
    ///
    /// Line endings are normalized to `\n` and non-newline control characters
    /// are sanitized via [`multi_line`], keeping blank lines and undo history
    /// intact in one edit.
    pub fn insert_multiline_str(&mut self, text: &str) {
        let had_selection = self.has_selection();
        let check_at = if had_selection {
            self.byte_offset(self.selection().map(|(a, _)| a).unwrap_or(0))
        } else {
            self.byte_offset(self.caret)
        };
        let clean = multi_line(&self.text[..check_at], text);
        if clean.is_empty() {
            if had_selection {
                self.snapshot();
                self.cut_selection();
            }
            return;
        }
        self.snapshot();
        self.cut_selection();
        let at = self.byte_offset(self.caret);
        self.text.insert_str(at, &clean);
        self.caret += clean.chars().count();
    }

    /// Delete the character before the caret.
    ///
    /// False when there was nothing to delete.
    pub fn backspace(&mut self) -> bool {
        // A selection goes whole: backspace over one is a delete, not a
        // step back over its last character.
        if self.has_selection() {
            self.snapshot();
            return self.cut_selection();
        }
        if self.caret == 0 {
            return false;
        }
        self.snapshot();
        let at = self.byte_offset(self.caret - 1);
        // A character, not a byte: the caret is between characters and
        // deleting half of an emoji is not a thing a person can undo.
        let mut cut = at;
        while cut > 0 && !self.text.is_char_boundary(cut) {
            cut -= 1;
        }
        self.text.remove(cut);
        self.caret -= 1;
        true
    }

    /// Delete the character at the caret.
    ///
    /// The **forward** deletion: `Delete` takes the character under the
    /// caret and `Backspace` the one before it. The caret stays where it
    /// is — the character that came after it took the place, and the caret
    /// is still between the two.
    ///
    /// False when there was nothing to delete.
    pub fn delete_forward(&mut self) -> bool {
        if self.has_selection() {
            self.snapshot();
            return self.cut_selection();
        }
        let at = self.byte_offset(self.caret);
        if at >= self.text.len() {
            return false;
        }
        self.snapshot();
        // The whole character: `remove` takes the one the caret is on, and
        // half of an emoji is not a thing a person can undo.
        self.text.remove(at);
        true
    }

    /// Delete the word before the caret.
    ///
    /// The caret stays where the deletion happened: the word's start, which
    /// is where the text before it ends now. A caret that jumps to the end
    /// of the text is a caret that answers a question the user did not
    /// ask — they are editing in the middle of the line, and the line
    /// keeps going after the caret.
    pub fn delete_word(&mut self) -> bool {
        if self.has_selection() {
            self.snapshot();
            return self.cut_selection();
        }
        let head_len = self.byte_offset(self.caret);
        let head = &self.text[..head_len];
        let trimmed = head.trim_end();
        let cut = trimmed.rfind([' ', '\n']).map(|i| i + 1).unwrap_or(0);
        if cut >= head.len() {
            self.clear_selection();
            return false;
        }
        self.snapshot();
        self.clear_selection();
        // The word goes, and the text **after** the caret stays: the caret
        // is in the middle of the text and the user is editing there.
        self.text.replace_range(cut..head_len, "");
        // The cut is a boundary in the text that is left: the deletion was
        // after it, and the part in front of it did not move.
        self.caret = self.text[..cut].chars().count();
        true
    }

    /// Delete the word after the caret.
    ///
    /// The mirror of [`Query::delete_word`], with the same whitespace
    /// convention: the whitespace next to the caret goes with the word
    /// (`trim_start` here, `trim_end` there) and the word ends at the next
    /// plain space (`find(' ')` here, `rfind(' ')` there). The caret stays
    /// where it is, and the text before it does not move.
    ///
    /// False when there was nothing to delete.
    pub fn delete_word_forward(&mut self) -> bool {
        if self.has_selection() {
            self.snapshot();
            return self.cut_selection();
        }
        let start = self.byte_offset(self.caret);
        let tail_len = self.text.len() - start;
        if tail_len == 0 {
            self.clear_selection();
            return false;
        }
        self.snapshot();
        self.clear_selection();
        let tail = &self.text[start..];
        let body = tail.trim_start();
        if body.is_empty() {
            // Only whitespace, or nothing, after the caret: the
            // backward deletion treats the same shape as a word-less
            // head and takes it, but with nothing to reach there is no
            // word, so the whitespace is the thing that goes.
            self.text.truncate(start);
            return true;
        }
        let lead = tail.len() - body.len();
        let end = start + lead + body.find([' ', '\n']).unwrap_or(body.len());
        self.text.replace_range(start..end, "");
        true
    }

    /// Empty the query.
    pub fn clear(&mut self) {
        if !self.text.is_empty() {
            self.snapshot();
        }
        self.anchor = None;
        self.text.clear();
        self.caret = 0;
    }

    /// Move the caret one character to the left.
    pub fn left(&mut self) -> bool {
        // A plain arrow over a selection collapses it, and the caret goes
        // to its start: a field where left keeps the selection is a field
        // where the user cannot see the text they are about to type over.
        if self.has_selection() {
            self.collapse_to_left();
            return true;
        }
        if self.caret == 0 {
            return false;
        }
        self.caret -= 1;
        true
    }

    /// Move the caret one character to the right.
    pub fn right(&mut self) -> bool {
        if self.has_selection() {
            self.collapse_to_right();
            return true;
        }
        if self.caret >= self.text.chars().count() {
            return false;
        }
        self.caret += 1;
        true
    }

    /// Move the caret to the start of the text.
    pub fn home(&mut self) -> bool {
        self.anchor = None;
        if self.caret == 0 {
            return false;
        }
        self.caret = 0;
        true
    }

    /// Move the caret to the end of the text.
    pub fn end(&mut self) -> bool {
        self.anchor = None;
        let last = self.text.chars().count();
        if self.caret == last {
            return false;
        }
        self.caret = last;
        true
    }

    fn word_left_caret(&self) -> usize {
        let head = &self.text[..self.byte_offset(self.caret)];
        let start = head
            .trim_end()
            .rfind([' ', '\n'])
            .map(|i| i + 1)
            .unwrap_or(0);
        self.text[..start].chars().count()
    }

    fn word_right_caret(&self) -> usize {
        let start = self.byte_offset(self.caret);
        let tail = &self.text[start..];
        let body = tail.trim_start();
        let end = if body.is_empty() {
            self.text.len()
        } else {
            let lead = tail.len() - body.len();
            start + lead + body.find([' ', '\n']).unwrap_or(body.len())
        };
        self.text[..end].chars().count()
    }

    /// Move the caret to the start of the word before it.
    ///
    /// `Ctrl+Left`. The caret lands at the **start** of the word before
    /// it, from wherever in the word or in the gap after it the caret is.
    /// The word is the run of characters back to the last plain space —
    /// what [`Query::delete_word`] would take from the word's end — so the
    /// two keys agree about where a word begins. At the start of the text
    /// it is not a move.
    pub fn word_left(&mut self) -> bool {
        self.clear_selection();
        let caret = self.word_left_caret();
        if caret == self.caret {
            return false;
        }
        self.caret = caret;
        true
    }

    /// Move the caret to the end of the word after it.
    ///
    /// `Ctrl+Right`, the mirror of [`Query::word_left`]: the caret lands at
    /// the **end** of the word after it, the way `word_left` lands at the
    /// start of the word before it — and the end of a word is where its
    /// next plain space is, or the end of the text. From inside the gap
    /// after a word it goes to the end of the word the gap leads to;
    /// whitespace and nothing else after the caret moves to the end of
    /// the text.
    pub fn word_right(&mut self) -> bool {
        self.clear_selection();
        let caret = self.word_right_caret();
        if caret == self.caret {
            return false;
        }
        self.caret = caret;
        true
    }

    /// Extend the selection to the start of the word before the caret (`Ctrl+Shift+Left`).
    pub fn extend_word_left(&mut self) -> bool {
        self.start_selection();
        let caret = self.word_left_caret();
        if caret == self.caret {
            return false;
        }
        self.caret = caret;
        true
    }

    /// Extend the selection to the end of the word after the caret (`Ctrl+Shift+Right`).
    pub fn extend_word_right(&mut self) -> bool {
        self.start_selection();
        let caret = self.word_right_caret();
        if caret == self.caret {
            return false;
        }
        self.caret = caret;
        true
    }

    /// The word the caret is in, and the text before it.
    ///
    /// The word ends **at the caret** and begins after the last plain
    /// space before it; `(before, word)` is the text split there. This is
    /// the shape Tab completes: a word still being typed, with the caret
    /// at its end.
    pub fn word_at_caret(&self) -> (&str, &str) {
        let head = &self.text[..self.byte_offset(self.caret)];
        let start = head.rfind([' ', '\n']).map(|i| i + 1).unwrap_or(0);
        (&self.text[..start], &self.text[start..head.len()])
    }

    /// Move the caret to the start of the current logical line.
    pub fn line_home(&mut self, extend: bool) -> bool {
        let lines = split_lines(&self.text);
        let (line_idx, _) = caret_line_col(&lines, self.caret);
        let target = lines[line_idx].start;
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.caret);
            }
        } else {
            self.anchor = None;
        }
        let moved = self.caret != target;
        self.caret = target;
        moved
    }

    /// Move the caret to the end of the current logical line.
    pub fn line_end(&mut self, extend: bool) -> bool {
        let lines = split_lines(&self.text);
        let (line_idx, _) = caret_line_col(&lines, self.caret);
        let target = lines[line_idx].end;
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.caret);
            }
        } else {
            self.anchor = None;
        }
        let moved = self.caret != target;
        self.caret = target;
        moved
    }

    /// What Tab adds at the caret to finish the filter word it ends.
    ///
    /// Only when the caret is at the **end** of a word — the next
    /// character is a space or nothing — for the reason a command word is
    /// completed only there: a completion somewhere else in the line is
    /// the launcher typing over what the user is editing.
    pub fn complete_filter(&self) -> Option<&'static str> {
        let (_, word) = self.word_at_caret();
        let after = self.text[self.byte_offset(self.caret)..].chars().next();
        match after {
            Some(c) if !c.is_whitespace() => None,
            _ => filter_completion(word),
        }
    }

    /// The byte offset of a character offset.
    ///
    /// The offset is clamped to the text: a caret that points past the end
    /// is a caret that was set before the text shrank, and a launcher that
    /// panics on that is a launcher that dies on a backspace.
    fn byte_offset(&self, caret: usize) -> usize {
        self.text
            .char_indices()
            .nth(caret)
            .map(|(i, _)| i)
            .unwrap_or(self.text.len())
    }

    /// The two parts of the query: the names and the content.
    pub fn split(&self) -> crate::layer::Split<'_> {
        crate::layer::Split::of(&self.text)
    }

    /// The two questions the query is: the engine's and the content
    /// layer's.
    ///
    /// The engine is asked the **name** part in the engine's own words,
    /// and the content layer is asked the **content** part as the user
    /// typed it. The split is the model's — one place to be wrong, and the
    /// window and the daemon's source cannot answer two different
    /// questions for the same words.
    pub fn halves(&self) -> crate::layer::Halves<'_> {
        crate::layer::Halves {
            split: self.split(),
        }
    }

    /// The short filters the text carries, in the order they appear.
    pub fn filters(&self) -> Vec<ShortFilter> {
        let mut out = Vec::new();
        for word in self.text.split_whitespace() {
            if let Some((filter, _)) = ShortFilter::of_prefix(word) {
                out.push(filter);
            }
        }
        out
    }

    /// The engine's version of the text.
    ///
    /// The short words become the engine's words; everything else is left
    /// exactly as the user typed it, because the engine's own vocabulary —
    /// `ext:`, `type:`, `re:`, the `|` alternatives, the markers — is the
    /// user's and the launcher has no business rewriting it.
    ///
    /// The short word is a **prefix**, and the name that follows it
    /// becomes a word of its own: the engine splits on spaces, and
    /// `type:docinvoice` is not a thing it knows.
    pub fn engine_text(&self) -> String {
        let mut out = String::with_capacity(self.text.len());
        for (i, word) in self.text.split_whitespace().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            match ShortFilter::of_prefix(word) {
                Some((filter, rest)) => {
                    out.push_str(filter.engine_word());
                    if !rest.is_empty() {
                        out.push(' ');
                        out.push_str(rest);
                    }
                }
                None => out.push_str(word),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A selection is two places, read in order whichever way it was made.
    #[test]
    fn a_selection_reads_the_same_backwards() {
        let mut forward = Query::of("invoice");
        forward.select_all();
        assert_eq!(forward.selection(), Some((0, 7)));
        assert_eq!(forward.selected(), Some("invoice"));

        // Made from the end, walking left: the same selection.
        let mut backward = Query::of("invoice");
        backward.start_selection();
        for _ in 0..7 {
            backward.extend_left();
        }
        assert_eq!(backward.selection(), Some((0, 7)));
        assert_eq!(backward.selected(), Some("invoice"));
    }

    /// An anchor on the caret is no selection at all.
    #[test]
    fn an_anchor_on_the_caret_selects_nothing() {
        let mut query = Query::of("invoice");
        query.start_selection();
        assert_eq!(query.selection(), None);
        assert!(!query.has_selection());
        assert_eq!(query.selected(), None);
    }

    /// Typing over a selection replaces it — that is what it is for.
    #[test]
    fn typing_replaces_the_selection() {
        let mut query = Query::of("invoice");
        query.select_all();
        query.insert('x');
        assert_eq!(query.text(), "x");
        assert_eq!(query.caret(), 1);
        assert!(!query.has_selection());
    }

    /// Backspace over a selection takes the whole thing, not one character.
    #[test]
    fn backspace_takes_the_whole_selection() {
        let mut query = Query::of("invoice");
        query.home();
        query.start_selection();
        for _ in 0..3 {
            query.extend_right();
        }
        assert_eq!(query.selected(), Some("inv"));
        assert!(query.backspace());
        assert_eq!(query.text(), "oice");
        assert_eq!(query.caret(), 0);
        assert!(!query.has_selection());
    }

    /// A plain arrow collapses the selection instead of extending it, and it
    /// collapses to the end it points at.
    #[test]
    fn a_plain_arrow_collapses_the_selection() {
        let mut query = Query::of("invoice");
        query.home();
        query.start_selection();
        for _ in 0..4 {
            query.extend_right();
        }
        assert_eq!(query.selected(), Some("invo"));
        query.left();
        assert!(!query.has_selection());
        assert_eq!(query.caret(), 0, "left lands on the selection start");

        let mut other = Query::of("invoice");
        other.home();
        other.start_selection();
        for _ in 0..4 {
            other.extend_right();
        }
        other.right();
        assert!(!other.has_selection());
        assert_eq!(other.caret(), 4, "right lands on the selection end");
    }

    /// Deleting a selection keeps the text on both sides of it.
    #[test]
    fn deleting_a_selection_keeps_the_text_around_it() {
        let mut query = Query::of("an invoice here");
        query.home();
        query.start_selection();
        for _ in 0..3 {
            query.extend_right();
        }
        assert_eq!(query.selected(), Some("an "));
        assert!(query.delete_forward());
        assert_eq!(query.text(), "invoice here");
        assert_eq!(query.caret(), 0);
    }
    use alloc::format;
    use alloc::string::ToString;
    use alloc::vec;

    /// A paste lands at the caret, and the caret walks with it.
    ///
    /// A paste is a hundred keystrokes that arrived at once: the text
    /// goes where the caret is, and the caret ends up after it.
    #[test]
    fn a_paste_lands_at_the_caret() {
        let mut q = Query::new();
        q.insert_str("invoice");
        assert_eq!(q.text(), "invoice");
        assert_eq!(q.caret(), 7, "the caret walked with the text");
        // The caret in the middle: what was there stays.
        q.left();
        q.left();
        q.insert_str("X");
        assert_eq!(q.text(), "invoiXce");
        assert_eq!(q.caret(), 6);
    }

    /// A paste of nothing is nothing: the query does not grow a caret
    /// that points at nothing.
    #[test]
    fn a_paste_of_nothing_changes_nothing() {
        let mut q = Query::new();
        q.insert_str("");
        assert_eq!(q.text(), "");
        assert_eq!(q.caret(), 0);
    }

    /// A paste that carries a line break is one line.
    ///
    /// The field is one line and the daemon is asked what the field shows:
    /// a query with a control character in it is not a query
    /// ([`crate::queries::Queries::keeps`]), and the characters that are
    /// not text are the separators they are. The words stay two words.
    #[test]
    fn a_paste_with_a_line_break_is_one_line() {
        let mut q = Query::new();
        q.insert_str("one\ntwo");
        assert_eq!(q.text(), "one two", "the line break is the space");
        assert_eq!(q.caret(), 7, "and the caret walked with the text");
    }

    /// An escape is not text, and it does not go into the field.
    ///
    /// The bytes of a paste are text the user copied, and the terminal
    /// reads an escape in them as an escape: a paste of `ESC [ 2 J` would
    /// clear the screen the user is looking at.
    #[test]
    fn an_escape_is_not_in_the_field() {
        let mut q = Query::new();
        q.insert_str("\x1b[2Jinvoice");
        assert_eq!(q.text(), "[2Jinvoice", "the escape is not in the field");
    }

    /// A separator with nothing on its left separates nothing.
    ///
    /// An empty field, or one that already ends with a space, does not
    /// grow another space: the pasted text is kept and the field is what
    /// the user would have typed.
    #[test]
    fn a_separator_with_nothing_before_it_is_nothing() {
        let mut q = Query::new();
        q.insert_str("\n");
        assert_eq!(q.text(), "", "an empty field does not grow a space");
        q.insert_str("one ");
        q.insert_str("\n");
        assert_eq!(
            q.text(),
            "one ",
            "and a field that ends with a space does not either"
        );
    }

    /// A paste of a hundred kilobytes lands whole, and the caret is at its
    /// end.
    ///
    /// The paste goes in as **one** piece: typing it a character at a time
    /// moves the whole text once per character, and a hundred thousand
    /// moves of a hundred kilobytes is a launcher that stops answering the
    /// keyboard for seconds. The time is not measured — a test that
    /// measures time is a test that fails on a busy machine — so what is
    /// checked is the result: the text is whole, and the caret is at its
    /// end.
    #[test]
    fn a_large_paste_lands_whole() {
        let mut q = Query::new();
        let paste = "x".repeat(100_000);
        q.insert_str(&paste);
        assert_eq!(q.text().len(), 100_000, "the paste landed whole");
        assert!(
            q.text().bytes().all(|b| b == b'x'),
            "the paste landed whole, and in order"
        );
        assert_eq!(q.caret(), 100_000, "the caret is at the end of it");
    }

    /// A paste of accented text lands whole, and the caret counts the
    /// characters and not the bytes.
    ///
    /// The cut is in bytes and the caret is in characters: a caret that
    /// counted the bytes would sit inside the accent, and the next
    /// keystroke would land in the middle of it.
    #[test]
    fn a_paste_of_accented_text_lands_whole() {
        let mut q = Query::new();
        q.insert_str("faturação");
        assert_eq!(q.text(), "faturação");
        assert_eq!(q.caret(), 9, "nine characters, not eleven bytes");
        // And in the middle: the text after the caret stays, and the paste
        // lands whole.
        q.left();
        q.left();
        q.insert_str("ç");
        assert_eq!(q.text(), "faturaçção");
        assert_eq!(q.caret(), 8, "the caret walked with the text");
    }

    #[test]
    fn an_empty_query_is_empty() {
        let q = Query::new();
        assert_eq!(q.text(), "");
        assert_eq!(q.caret(), 0);
        assert!(q.filters().is_empty());
    }

    #[test]
    fn the_short_words_become_the_engines_words() {
        let mut q = Query::new();
        q.set_text("pic: invoice".to_string());
        assert_eq!(q.engine_text(), "type:image invoice");
        assert_eq!(q.filters(), vec![ShortFilter::Pic]);
    }

    #[test]
    fn every_short_word_has_an_engine_word() {
        for f in ShortFilter::all() {
            let mut q = Query::new();
            q.set_text(format!("{} report", f.word()));
            assert_eq!(q.filters(), vec![*f]);
            assert!(
                q.engine_text().starts_with(f.engine_word()),
                "{:?} rewrites to {}",
                f,
                q.engine_text()
            );
        }
    }
    #[test]
    fn a_word_with_a_value_is_the_filter_and_the_name() {
        // `doc:invoice` is "the documents called invoice": the filter is
        // the head of the word and the name is the tail, and the engine
        // reads the two as separate words.
        let mut q = Query::new();
        q.set_text("doc:invoice".to_string());
        assert_eq!(q.filters(), vec![ShortFilter::Doc]);
        assert_eq!(q.engine_text(), "type:doc invoice");
    }

    #[test]
    fn a_word_that_only_looks_like_the_filter_is_not_it() {
        // `files:` is not `file:`, and the engine fails it closed — which
        // is the right answer for a word it does not know.
        let mut q = Query::new();
        q.set_text("files:invoice".to_string());
        assert!(q.filters().is_empty());
        assert_eq!(q.engine_text(), "files:invoice");
    }

    #[test]
    fn the_engines_own_vocabulary_is_left_alone() {
        let mut q = Query::new();
        q.set_text("ext:pdf type:doc re:^inv | invoice".to_string());
        assert_eq!(q.engine_text(), "ext:pdf type:doc re:^inv | invoice");
    }

    #[test]
    fn a_backspace_deletes_a_character_and_not_a_byte() {
        let mut q = Query::new();
        q.set_text("a\u{1f600}".to_string());
        assert!(q.backspace());
        assert_eq!(q.text(), "a");
        assert!(q.backspace());
        assert_eq!(q.text(), "");
        assert!(!q.backspace());
    }

    #[test]
    fn a_word_is_deleted_forward_in_the_middle_of_the_line() {
        let mut q = Query::new();
        q.set_text("one two three".to_string());
        q.home();
        q.right();
        q.right();
        q.right();
        assert_eq!(q.caret(), 3);
        // The space next to the caret goes with the word.
        assert!(q.delete_word_forward());
        assert_eq!(q.text(), "one three");
        assert_eq!(q.caret(), 3, "the caret stays");
        assert!(q.delete_word_forward());
        assert_eq!(q.text(), "one");
        assert_eq!(q.caret(), 3);
        assert!(!q.delete_word_forward());
    }

    #[test]
    fn a_forward_word_delete_starts_inside_a_word() {
        let mut q = Query::new();
        q.set_text("hello world".to_string());
        q.home();
        q.right();
        q.right();
        assert!(q.delete_word_forward());
        assert_eq!(q.text(), "he world");
        assert_eq!(q.caret(), 2);
    }

    #[test]
    fn a_forward_word_delete_is_unicode_safe() {
        let mut q = Query::new();
        q.set_text("a \u{e7}\u{1f600}x b".to_string());
        q.home();
        q.right();
        assert!(q.delete_word_forward());
        assert_eq!(q.text(), "a b");
        assert_eq!(q.caret(), 1);
        // Whitespace only after the caret goes whole, like the backward
        // deletion does with a head of whitespace only.
        q.set_text("ab   ".to_string());
        q.home();
        q.right();
        q.right();
        assert!(q.delete_word_forward());
        assert_eq!(q.text(), "ab");
        assert_eq!(q.caret(), 2);
        assert!(!q.delete_word_forward());
    }

    #[test]
    fn a_word_is_deleted_whole() {
        let mut q = Query::new();
        q.set_text("one two three".to_string());
        assert!(q.delete_word());
        assert_eq!(q.text(), "one two ");
        assert_eq!(q.caret(), 8, "the caret is where the word was");
        assert!(q.delete_word());
        assert_eq!(q.text(), "one ");
        assert_eq!(q.caret(), 4, "the caret is where the word was");
        assert!(q.delete_word());
        assert_eq!(q.text(), "");
        assert_eq!(q.caret(), 0);
        assert!(!q.delete_word());
    }

    #[test]
    fn the_caret_stays_where_the_deleted_word_was() {
        let mut q = Query::new();
        q.set_text("one two three".to_string());
        // The caret goes after "two ", in the middle of the text.
        for _ in 0..5 {
            q.left();
        }
        assert_eq!(q.caret(), 8);
        assert!(q.delete_word());
        assert_eq!(q.text(), "one three");
        assert_eq!(
            q.caret(),
            4,
            "the caret is at the start of the word that went"
        );
        // And the text after the caret did not move: the user is editing
        // in the middle of the line, and the line keeps going.
        assert_eq!(
            q.text()
                .chars()
                .skip(q.caret())
                .collect::<alloc::string::String>(),
            "three"
        );
    }

    #[test]
    fn the_launchers_folder_is_a_directory_and_not_the_engines_axis() {
        // The launcher owns its word: `folder:` is a type filter and
        // becomes `type:dir`. The engine's own `folder:` axis — the folder
        // the file is in — is a different question, and it does not come
        // through here.
        let mut q = Query::new();
        q.set_text("folder:2024".to_string());
        assert_eq!(q.engine_text(), "type:dir 2024");
        assert_eq!(q.filters(), vec![ShortFilter::Folder]);
        assert!(
            !q.engine_text().contains("folder:"),
            "the engine's axis is not reachable from the launcher"
        );
    }

    #[test]
    fn the_filters_are_in_the_order_they_were_typed() {
        let mut q = Query::new();
        q.set_text("doc: pic: video:".to_string());
        assert_eq!(
            q.filters(),
            vec![ShortFilter::Doc, ShortFilter::Pic, ShortFilter::Video]
        );
    }

    #[test]
    fn a_character_goes_in_at_the_caret() {
        let mut q = Query::new();
        q.set_text("ac".to_string());
        q.home();
        q.insert('b');
        assert_eq!(q.text(), "bac");
        assert_eq!(q.caret(), 1);
    }

    #[test]
    fn the_caret_moves_and_stops_at_the_ends() {
        let mut q = Query::new();
        q.set_text("abc".to_string());
        assert_eq!(q.caret(), 3);
        assert!(q.left());
        assert_eq!(q.caret(), 2);
        assert!(q.right());
        assert_eq!(q.caret(), 3);
        assert!(!q.right(), "the end is the end");
        assert!(q.home());
        assert_eq!(q.caret(), 0);
        assert!(!q.left(), "the start is the start");
        assert!(q.end());
        assert_eq!(q.caret(), 3);
    }

    #[test]
    fn a_backspace_deletes_before_the_caret() {
        let mut q = Query::new();
        q.set_text("abc".to_string());
        q.left();
        assert!(q.backspace());
        assert_eq!(q.text(), "ac");
        assert_eq!(q.caret(), 1);
    }

    #[test]
    fn a_delete_deletes_at_the_caret() {
        let mut q = Query::new();
        q.set_text("abc".to_string());
        q.home();
        q.right();
        assert!(q.delete_forward());
        assert_eq!(q.text(), "ac");
        assert_eq!(q.caret(), 1, "the caret stayed where it was");
    }

    #[test]
    fn a_delete_at_the_end_of_the_text_deletes_nothing() {
        let mut q = Query::new();
        q.set_text("abc".to_string());
        assert!(
            !q.delete_forward(),
            "the end of the text has nothing to delete"
        );
        assert_eq!(q.text(), "abc");
    }

    #[test]
    fn a_delete_removes_a_character_and_not_a_byte() {
        let mut q = Query::new();
        q.set_text("a\u{1f600}b".to_string());
        q.home();
        q.right();
        assert!(q.delete_forward());
        assert_eq!(q.text(), "ab");
        assert_eq!(q.caret(), 1);
    }

    /// The two questions the query is: the engine's and the content's.
    ///
    /// The engine is asked the **name** part in the engine's own words,
    /// and the content layer is asked the **content** part as the user
    /// typed it.
    #[test]
    fn the_two_halves_are_the_engines_words_and_the_content_part() {
        let mut q = Query::new();
        q.set_text("pic: invoice grep:total".to_string());
        let halves = q.halves();
        assert_eq!(halves.engine(), "type:image invoice");
        assert_eq!(halves.content(), Some("grep:total"));
        assert_eq!(halves.layer(), crate::layer::Layer::Content);
        assert!(halves.is_content());
        assert_eq!(halves.pattern(), "total");
    }

    /// A query without a prefix is the engine's alone.
    #[test]
    fn a_query_without_a_prefix_is_all_the_engines() {
        let mut q = Query::new();
        q.set_text("doc: invoice".to_string());
        let halves = q.halves();
        assert_eq!(halves.engine(), "type:doc invoice");
        assert_eq!(halves.content(), None);
        assert_eq!(halves.layer(), crate::layer::Layer::Names);
        assert!(!halves.is_content());
    }

    #[test]
    fn a_word_is_deleted_before_the_caret() {
        let mut q = Query::new();
        q.set_text("one two three".to_string());
        q.home();
        q.right();
        q.right();
        q.right();
        // The caret is after "one", so the word before it is "one".
        assert!(q.delete_word());
        assert_eq!(q.text(), " two three");
    }

    #[test]
    fn a_caret_past_the_end_does_not_panic() {
        // The text can shrink under a caret that was set before.
        let mut q = Query::new();
        q.set_text("abc".to_string());
        q.insert('d');
        assert_eq!(q.text(), "abcd");
        q.set_text("x".to_string());
        assert_eq!(q.caret(), 1);
        q.insert('y');
        assert_eq!(q.text(), "xy");
    }

    #[test]
    fn an_accented_character_is_one_caret_step() {
        let mut q = Query::new();
        q.set_text("aé".to_string());
        assert_eq!(q.caret(), 2, "two characters, not three bytes");
        assert!(q.left());
        assert_eq!(q.caret(), 1);
        assert!(q.right());
        assert_eq!(q.caret(), 2);
        assert!(q.backspace());
        assert_eq!(q.text(), "a", "the whole character went, not half of it");
        assert_eq!(q.caret(), 1);
    }

    /// Where a caret walk by words puts the caret.
    fn walked(text: &str, left: usize, right: usize) -> Vec<String> {
        let mut q = Query::of(text);
        let mut seen = alloc::vec![q.text()[..q.byte_offset(q.caret())].to_string()];
        for _ in 0..left {
            q.word_left();
            seen.push(q.text()[..q.byte_offset(q.caret())].to_string());
        }
        for _ in 0..right {
            q.word_right();
            seen.push(q.text()[..q.byte_offset(q.caret())].to_string());
        }
        seen
    }

    /// Ctrl+Left walks back by words, the way Ctrl+W deletes them, and
    /// stops at the start of the text.
    #[test]
    fn the_caret_walks_back_by_words() {
        assert_eq!(
            walked("one two three", 4, 0),
            alloc::vec!["one two three", "one two ", "one ", "", ""]
        );
        // The whitespace next to the caret is stepped over: from inside the
        // gap the caret lands where the word before it begins.
        assert_eq!(walked("one  two", 1, 0), alloc::vec!["one  two", "one  "]);
    }

    /// Ctrl+Right walks forward by words — to the end of each word — and
    /// stops at the end of the text; from inside a gap it goes to the end
    /// of the word the gap leads to.
    #[test]
    fn the_caret_walks_forward_by_words() {
        let mut q = Query::of("one two three");
        q.home();
        let mut seen = alloc::vec!["".to_string()];
        for _ in 0..4 {
            q.word_right();
            seen.push(q.text()[..q.byte_offset(q.caret())].to_string());
        }
        assert_eq!(
            seen,
            alloc::vec!["", "one", "one two", "one two three", "one two three"]
        );
        // From the gap: the caret is after `one`, in the space, and the
        // walk lands at the end of `two`, not at its start.
        let mut q = Query::of("one two");
        q.home();
        q.word_right();
        q.right();
        assert_eq!(q.caret(), 4, "in the gap");
        q.word_right();
        assert_eq!(q.caret(), 7, "the end of `two`");
        // Only whitespace after the caret: the end of the text.
        let mut q = Query::of("one  ");
        q.home();
        q.word_right();
        assert_eq!(q.caret(), 3);
        assert!(q.word_right(), "the gap is crossed");
        assert_eq!(q.caret(), 5);
        assert!(!q.word_right(), "and the end of the text is not a move");
    }

    /// The walk and the deletion agree about where a word begins: where
    /// the walk lands is the start of a word, and the word deletion there
    /// takes what is before it — the word before, and the gap with it —
    /// or, at the start of the text, takes nothing and says so.
    #[test]
    fn the_word_walk_and_the_word_deletion_agree() {
        for text in ["one two three", "  spaced  out  ", "a b", "single"] {
            let mut q = Query::of(text);
            while q.word_left() {
                let caret = q.caret();
                let mut deleted = q.clone();
                let before = deleted.text().to_string();
                let took = deleted.delete_word();
                assert!(
                    took || caret == 0,
                    "{text:?}: at {caret} there is a word to take"
                );
                if took {
                    assert_ne!(deleted.text(), before, "{text:?}: the word went at {caret}");
                    assert!(deleted.caret() <= caret);
                }
            }
            assert_eq!(q.caret(), 0, "{text:?}: the walk ends at the start");
        }
    }

    /// An accented character is one step for the word walk too: the caret
    /// is counted in characters, and a walk that counted bytes would land
    /// inside one.
    #[test]
    fn the_word_walk_counts_characters() {
        let mut q = Query::of("ação dois");
        q.word_left();
        assert_eq!(q.caret(), 5, "after the space, before `dois`");
        assert!(q.word_left());
        assert_eq!(q.caret(), 0, "before `ação`, not inside it");
    }

    /// Tab finishes the start of a filter word: the whole word when only
    /// one begins with it, what several share when more than one does,
    /// and nothing when they share nothing more or the word is done.
    #[test]
    fn tab_finishes_a_filter_word() {
        assert_eq!(filter_completion("ex"), Some("t:"));
        assert_eq!(
            filter_completion("ext:"),
            None,
            "a whole filter word is finished"
        );
        assert_eq!(filter_completion("gr"), Some("ep:"));
        assert_eq!(
            filter_completion("f"),
            None,
            "file: and folder: share only the f"
        );
        assert_eq!(filter_completion("fo"), Some("lder:"));
        assert_eq!(filter_completion("pi"), Some("c:"));
        assert_eq!(
            filter_completion("v"),
            Some("ideo:"),
            "one word begins with v"
        );
        assert_eq!(filter_completion("c"), Some("ontent:"), "and one with c");
        assert_eq!(
            filter_completion("d"),
            None,
            "doc: and dir: share only the d"
        );
        assert_eq!(filter_completion("con"), Some("tent:"));
        assert_eq!(
            filter_completion("invoice"),
            None,
            "not the start of a filter"
        );
        assert_eq!(
            filter_completion(""),
            None,
            "an empty word completes nothing"
        );
        assert_eq!(
            filter_completion("EXT"),
            None,
            "the words are lowercase, as they are typed"
        );
    }

    /// The list Tab completes from is the three tables it comes from: a
    /// filter added to one of them and not to the list is a test that
    /// fails here, and not a Tab that stops knowing a word.
    #[test]
    fn the_completed_words_are_the_filters_the_launcher_reads() {
        for filter in ShortFilter::all() {
            assert!(FILTER_WORDS.contains(&filter.word()), "{}", filter.word());
        }
        for prefix in crate::layer::CONTENT_PREFIXES {
            assert!(FILTER_WORDS.contains(&prefix.word), "{}", prefix.word);
        }
        assert_eq!(filter_completion("ext"), Some(":"));
        assert_eq!(filter_completion("mt"), Some("ime:"));
    }

    /// The completion is offered only where the caret ends a word: a
    /// completion in the middle of a word would be typed over what the
    /// user is editing.
    #[test]
    fn the_completion_is_offered_only_at_the_end_of_a_word() {
        let mut q = Query::of("invoice ex");
        assert_eq!(q.complete_filter(), Some("t:"), "the caret ends the word");
        q.insert_str("t:");
        assert_eq!(q.text(), "invoice ext:");
        assert_eq!(q.complete_filter(), None, "and the word is finished");
        q.left();
        q.left();
        assert_eq!(
            q.complete_filter(),
            None,
            "inside the word: nothing is typed over it"
        );
        // A finished word followed by a space is still at the end of a word,
        // and a finished word has nothing to add.
        let q = Query::of("ext: ");
        assert_eq!(q.complete_filter(), None);
        // The first word of the line, with the line still empty after it.
        let q = Query::of("do");
        assert_eq!(q.complete_filter(), Some("c:"), "one word begins with do");
        assert_eq!(
            filter_completion("s"),
            None,
            "size: and sym: share only the s"
        );
    }

    /// Ctrl+Left goes to the **start of the word** before the caret, from
    /// wherever in the gap or the word the caret is — and at the start of
    /// the text it is not a move.
    #[test]
    fn the_walk_back_lands_where_the_word_begins() {
        let mut q = Query::of("one  two");
        q.left();
        q.left();
        q.left();
        assert_eq!(q.caret(), 5, "the caret is at the start of `two`");
        q.left();
        assert_eq!(q.caret(), 4, "and then inside the gap");
        q.word_left();
        assert_eq!(
            q.caret(),
            0,
            "from the gap it goes to the start of `one`, not into it"
        );
        assert!(!q.word_left(), "and the start of the text is not a move");
        assert!(!q.delete_word(), "nothing is before the caret to delete");
        assert_eq!(q.text(), "one  two");
    }

    #[test]
    fn extend_word_and_double_click_select_words() {
        let mut q = Query::of("alpha beta gamma");
        assert!(q.extend_word_left());
        assert_eq!(q.selected(), Some("gamma"));
        assert!(q.extend_word_left());
        assert_eq!(q.selected(), Some("beta gamma"));
        assert!(q.extend_word_right());
        assert_eq!(q.selected(), Some(" gamma"));

        let mut click = Query::of("alpha  beta");
        click.select_word_at(2);
        assert_eq!(click.selected(), Some("alpha"));
        click.select_word_at(5);
        assert_eq!(click.selected(), Some("  "));
        click.select_word_at(11);
        assert_eq!(click.selected(), Some("beta"));
    }

    #[test]
    fn cut_and_undo_redo_round_trip() {
        let mut q = Query::new();
        assert!(!q.undo());
        q.insert('a');
        q.insert('b');
        q.insert_str(" cd");
        assert_eq!(q.text(), "ab cd");
        q.select_word_at(4);
        assert_eq!(q.cut_selected().as_deref(), Some("cd"));
        assert_eq!(q.text(), "ab ");
        assert!(q.undo());
        assert_eq!(q.text(), "ab cd");
        assert!(q.redo());
        assert_eq!(q.text(), "ab ");
        assert!(q.undo());
        assert!(q.undo());
        assert_eq!(q.text(), "ab");
        // New edit after undo clears redo history.
        q.insert('!');
        assert!(!q.redo());
        assert_eq!(q.text(), "ab!");
    }

    #[test]
    fn star_query_and_ghost_suffix_work() {
        assert_eq!(is_star_query("star:"), Some(""));
        assert_eq!(is_star_query("  STAR: report  "), Some("report"));
        assert_eq!(is_star_query("report"), None);
        assert_eq!(is_star_query("manhã"), None);
        assert_eq!(is_star_query("coração"), None);
        assert_eq!(is_star_query("🔥🔥"), None);

        assert_eq!(ghost_suffix("", 0), None);
        assert_eq!(ghost_suffix(">ter", 4).as_deref(), Some("minal"));
        assert_eq!(ghost_suffix("/con", 4).as_deref(), Some("fig"));
        assert_eq!(ghost_suffix("gr", 2).as_deref(), Some("ep:"));
        assert_eq!(ghost_suffix("type:im", 7).as_deref(), Some("age"));
        assert_eq!(ghost_suffix(">ter", 2), None);
    }

    #[test]
    fn directory_browse_navigation_helpers() {
        assert!(is_path_browse_query("/home/dana/src"));
        assert!(is_path_browse_query("~/docs"));
        assert!(is_path_browse_query("C:\\Users\\dana"));
        assert!(!is_path_browse_query("report.pdf"));
        assert!(!is_path_browse_query("/settings"));
        assert_eq!(pop_directory_query("/home/dana/foo"), None);
        assert_eq!(pop_directory_query("/settings"), None);

        assert_eq!(enter_directory_query("/home/dana"), "/home/dana/");
        assert_eq!(
            enter_directory_query("C:\\Users\\dana\\"),
            "C:\\Users\\dana\\"
        );

        assert_eq!(
            pop_directory_query("/home/dana/src/").as_deref(),
            Some("/home/dana/")
        );
        assert_eq!(pop_directory_query("/home/").as_deref(), Some("/"));
        assert_eq!(pop_directory_query("/").as_deref(), Some(""));
        assert_eq!(pop_directory_query("~/docs/").as_deref(), Some("~/"));
        assert_eq!(pop_directory_query("~/").as_deref(), Some(""));
        assert_eq!(
            pop_directory_query("C:\\Users\\dana\\").as_deref(),
            Some("C:\\Users\\")
        );
        assert_eq!(pop_directory_query("plain query"), None);
    }

    #[test]
    fn insert_newline_and_multiline_line_helpers() {
        let mut q = Query::new();
        q.insert_str("alpha");
        assert!(q.insert_newline());
        q.insert_str("beta");
        assert_eq!(q.text(), "alpha\nbeta");
        assert_eq!(q.caret(), 10);

        let lines = split_lines(q.text());
        assert_eq!(
            lines,
            alloc::vec![
                InputLine {
                    text: "alpha",
                    start: 0,
                    end: 5
                },
                InputLine {
                    text: "beta",
                    start: 6,
                    end: 10
                },
            ]
        );
        assert_eq!(caret_line_col(&lines, 0), (0, 0));
        assert_eq!(caret_line_col(&lines, 5), (0, 5));
        assert_eq!(caret_line_col(&lines, 6), (1, 0));
        assert_eq!(caret_line_col(&lines, 10), (1, 4));
        assert_eq!(visible_line_window(8, 7, 6), (2, 6));
        assert_eq!(visible_line_window(8, 0, 6), (0, 6));

        let mut trailing = Query::new();
        trailing.insert_str("alpha");
        trailing.insert_newline();
        let trailing_lines = split_lines(trailing.text());
        assert_eq!(trailing_lines.len(), 2);
        assert_eq!(
            trailing_lines[1],
            InputLine {
                text: "",
                start: 6,
                end: 6
            }
        );
        assert_eq!(caret_line_col(&trailing_lines, 6), (1, 0));
    }

    #[test]
    fn insert_multiline_str_preserves_breaks_and_sanitizes_controls() {
        let mut q = Query::new();
        q.insert_multiline_str("taxa = 0.15\r\n\r\n\x1b[2Jdesc = 10\t+\r2");
        assert_eq!(q.text(), "taxa = 0.15\n\n[2Jdesc = 10 +\n2");
        assert_eq!(q.caret(), q.text().chars().count());
    }

    #[test]
    fn archive_browse_helpers_enter_split_and_pop() {
        let entered = enter_archive_query("/tmp/bundle.zip");
        assert_eq!(entered, "/tmp/bundle.zip!/");
        assert_eq!(split_archive_query(&entered), Some(("/tmp/bundle.zip", "")));
        assert_eq!(
            split_archive_query("/tmp/bundle.zip!/docs/readme.txt"),
            Some(("/tmp/bundle.zip", "docs/readme.txt"))
        );
        assert_eq!(pop_archive_query(&entered), Some(String::from("/tmp/")));
        assert_eq!(
            pop_archive_query("/tmp/bundle.zip!/docs"),
            None,
            "do not pop while filtering inside the archive"
        );
    }
}
