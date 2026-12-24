// SPDX-License-Identifier: AGPL-3.0-only

//! The results, and the selection in them.
//!
//! The list is the engine's answer, in the engine's order — the ranking is
//! the product, and nothing here re-sorts it. What this owns is the
//! selection and the window onto the list: which row is highlighted, and
//! which rows the window shows when the list is longer than the window.

use alloc::string::String;
use alloc::vec::Vec;

/// One result row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The whole path, as the platform spells it.
    pub path: String,
    /// The engine's score.
    pub score: i32,
    /// The character offsets of the matched characters in the name.
    pub span: Vec<u32>,
    /// The line under the name, when the row is not a plain name.
    ///
    /// In the name layer this is nothing and the row shows its folder. In
    /// the content layer it is the line that matched — the thing the user
    /// is actually looking for — and the folder is what it replaces.
    pub context: Option<String>,
    /// The line the context came from, or `0` when the row has none.
    ///
    /// The row carries it for the preview: a person who asked for content
    /// wants to be taken to the match, and a panel that opens at the top
    /// of the file is a panel that made them look for it again. It is the
    /// answer's own number ([`crate::source::Answer::line`]) travelling
    /// with the row instead of being parsed back out of the sentence.
    pub line: u32,
    /// Whether the result is a folder.
    ///
    /// The source knows and the path does not say: a folder's path is
    /// spelled like a file's. The row carries the answer so that the icon
    /// beside the name is the icon of the thing.
    pub is_folder: bool,
    /// Whether the result is a cloud-backed placeholder or remote cloud mount.
    pub is_cloud: bool,
    /// Whether the user starred this file.
    ///
    /// The star is the user's own word about a file, and it is not the
    /// engine's: the set of starred paths lives in [`crate::stars::Stars`],
    /// and the row only carries the mark so that a picture can draw it
    /// without asking anything else. A row that was never starred is
    /// `false`, which is what a list from an engine knows nothing about.
    pub starred: bool,
    /// Whether the user marked this row for a multi-select batch action.
    pub marked: bool,
}

impl Row {
    /// A row with no span.
    pub fn new(path: String, score: i32) -> Row {
        Row {
            path,
            score,
            span: Vec::new(),
            context: None,
            line: 0,
            is_folder: false,
            is_cloud: false,
            starred: false,
            marked: false,
        }
    }

    /// A row that knows which line its context came from.
    pub fn with_line(mut self, line: u32) -> Row {
        self.line = line;
        self
    }

    /// A row that knows it is a folder.
    pub fn with_folder(mut self, is_folder: bool) -> Row {
        self.is_folder = is_folder;
        self
    }

    /// A row that knows it is cloud-backed.
    pub fn with_cloud(mut self, is_cloud: bool) -> Row {
        self.is_cloud = is_cloud;
        self
    }

    /// A row that knows whether the user starred it.
    pub fn with_starred(mut self, starred: bool) -> Row {
        self.starred = starred;
        self
    }

    /// A row that knows whether it is part of the current multi-selection.
    pub fn with_marked(mut self, marked: bool) -> Row {
        self.marked = marked;
        self
    }

    /// The icon beside the row, and whether a preview is worth offering.
    ///
    /// The flag comes first: the source said, and the source looked at
    /// the index. The spelling is the fallback for a row whose source did
    /// not say — a path that ends in a separator is a folder the way the
    /// platform spells one.
    ///
    /// The icon is `IconKind`, and the icon is all it decides. Whether
    /// the head of the file says anything as text is a separate question
    /// answered from the extension: a PDF is a document and a `.ps1`
    /// script is a program, but only the script has a head worth reading.
    /// See [`IconInfo`].
    pub fn icon(&self) -> IconInfo {
        if self.is_folder {
            return IconInfo::new(IconKind::Folder, false);
        }
        IconInfo::of(&self.path)
    }

    /// The name: the last component of the path.
    ///
    /// Both separators are honoured, because the path may come from an index
    /// built on one platform and be shown on another.
    pub fn name(&self) -> &str {
        let trimmed = self.path.trim_end_matches(['/', '\\']);
        match trimmed.rfind(['/', '\\']) {
            Some(i) => &trimmed[i + 1..],
            None => trimmed,
        }
    }

    /// The folder that holds it: the path without the name.
    pub fn folder(&self) -> &str {
        let trimmed = self.path.trim_end_matches(['/', '\\']);
        match trimmed.rfind(['/', '\\']) {
            Some(i) => &trimmed[..i],
            None => "",
        }
    }

    /// The line under the name: the folder, or what the row says instead.
    ///
    /// The content layer puts the matched line there — the user is asking
    /// what is **inside** the file, and the folder does not answer that.
    pub fn context(&self) -> &str {
        match self.context.as_deref() {
            Some(text) => text,
            None => self.folder(),
        }
    }

    /// A row that shows `text` under the name.
    pub fn with_context(mut self, text: String) -> Row {
        self.context = Some(text);
        self
    }

    /// The name's characters that the query matched.
    ///
    /// The span counts the characters of the name from the first one —
    /// the first character is 0 — and it counts the name as it is
    /// written: the engine folded the name to score it, and the
    /// positions it sends are the positions in the name the user sees.
    /// A caller that folded the name again would be looking at a
    /// different text.
    pub fn matched(&self) -> &[u32] {
        &self.span
    }
}

/// The kind of thing a result is, for the icon beside it.
///
/// The launcher draws one icon per result, and the icon is the system's
/// own — so the model only has to say *what kind of thing* the result
/// is, and the platform crate asks the shell for the icon that goes
/// with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    /// A folder.
    Folder,
    /// A document: a text, a PDF, an office file.
    Document,
    /// An image.
    Image,
    /// A video.
    Video,
    /// A sound file.
    Audio,
    /// Something the machine runs.
    Application,
    /// A file of no kind of its own.
    File,
}

impl IconKind {
    /// The kind of a path, from the way it is spelled.
    ///
    /// This is the fallback for a row whose source did not say: the row
    /// knows whether the result is a folder (see [`Row::icon`]), and a
    /// path that ends in a separator is a directory the way the platform
    /// spells one. Everything else is told apart by its extension.
    ///
    /// The extension is compared without regard to case, because
    /// `README.MD` and `readme.md` are the same file to a person, and
    /// the shell would answer with the same icon for both.
    pub fn of(path: &str) -> IconKind {
        let trimmed = path.trim_end_matches(['/', '\\']);
        if trimmed.len() != path.len() {
            return IconKind::Folder;
        }
        match extension_of(path) {
            Some(ext) => IconKind::of_extension(ext),
            None => IconKind::File,
        }
    }

    /// The kind an extension names.
    fn of_extension(ext: &str) -> IconKind {
        if DOCUMENT_EXTENSIONS
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
        {
            IconKind::Document
        } else if IMAGE_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)) {
            IconKind::Image
        } else if VIDEO_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)) {
            IconKind::Video
        } else if AUDIO_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)) {
            IconKind::Audio
        } else if APPLICATION_EXTENSIONS
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
        {
            IconKind::Application
        } else {
            IconKind::File
        }
    }
}

/// The extension of a path, when its name has one.
///
/// A dot at the start of the name is part of the name (`.gitignore`),
/// and a dot at the end is nothing at all. A path that ends in a
/// separator is a folder and has no name to take an extension from.
/// Both the icon and the preview decision read the extension from here,
/// so the two cannot spell the same name differently.
fn extension_of(path: &str) -> Option<&str> {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.len() != path.len() {
        return None;
    }
    let name = match trimmed.rfind(['/', '\\']) {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    };
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => Some(&name[i + 1..]),
        _ => None,
    }
}

/// What a row says about its icon and about a preview of its bytes.
///
/// The two are different questions. [`IconKind`] picks the icon the
/// shell draws — a document icon for a PDF and a program icon for a
/// `.ps1` script — while `previewable` says whether the head of the
/// file is worth reading as text. The preview reads bytes, not icons:
/// a PDF or a DOCX is a ZIP container that says "binary file" as text,
/// and a plain-text script says something even though its icon is a
/// program's. Keeping the decision here, beside the extension tables,
/// stops the icon classification from answering a question it cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IconInfo {
    /// The kind of thing, for the icon beside the name.
    pub kind: IconKind,
    /// Whether the head of the file is text worth previewing.
    pub previewable: bool,
}

impl IconInfo {
    /// The icon and the preview decision for a path.
    ///
    /// A folder has no head to read. Everything else is decided by its
    /// extension: an extension on the text allowlist is previewable, and
    /// a name with no extension is a plain file the launcher has always
    /// offered a preview for. Binary documents, images, videos, sounds
    /// and executables are not text. A caller that knows the row is a
    /// folder applies the flag itself (see [`Row::icon`]).
    pub fn of(path: &str) -> IconInfo {
        let kind = IconKind::of(path);
        let previewable =
            kind != IconKind::Folder && (has_text_head(path) || is_adapter_previewable(path));
        IconInfo { kind, previewable }
    }

    /// Build one from a kind and the decision, for callers that know.
    pub fn new(kind: IconKind, previewable: bool) -> IconInfo {
        IconInfo { kind, previewable }
    }
}

/// Document/archive extensions rendered via `rgy-adapters` into plain text.
pub const ADAPTER_PREVIEW_EXTENSIONS: &[&str] = &[
    "pdf", "docx", "xlsx", "xlsm", "pptx", "odt", "ods", "odp", "epub", "zip",
];

/// Returns `true` when `path` has an extension supported by adapter-backed preview.
pub fn is_adapter_previewable(path: &str) -> bool {
    extension_of(path).is_some_and(|ext| {
        ADAPTER_PREVIEW_EXTENSIONS
            .iter()
            .any(|candidate| ext.eq_ignore_ascii_case(candidate))
    })
}

/// Whether the name's extension is one whose bytes are read as text.
///
/// A plain file with no extension was offered the preview before: a
/// README or a Makefile is text, and its head is worth reading. An
/// extension nobody knows is left alone rather than guessed at.
fn has_text_head(path: &str) -> bool {
    match extension_of(path) {
        Some(ext) => TEXT_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)),
        None => true,
    }
}

/// The extensions whose bytes are read as text.
///
/// The preview is the head of a file as text, so it is worth offering
/// only where that head says something. This list is the decision; the
/// icon's own tables below answer a different question and must not be
/// used for it. A PDF, a DOCX, an XLSX, an EPUB, an ODT, an RTF and a
/// ZIP are binary or containers that read as "binary file"; a `.ps1`,
/// `.bat` or `.cmd` script is plain text even though its icon is a
/// program's.
const TEXT_EXTENSIONS: &[&str] = &[
    // Plain text, markup and data.
    "txt", "text", "md", "markdown", "log", "csv", "tsv", "tex", "json", "jsonl", "toml", "yaml",
    "yml", "xml", "html", "htm", "css", "ini", "cfg", "conf", "env", "lock",
    // Source and scripts: a program to the icon table, text to the head.
    "bat", "cmd", "ps1", "psm1", "psd1", "sh", "bash", "zsh", "fish", "py", "rs", "c", "h", "cpp",
    "cc", "cxx", "hpp", "java", "go", "rb", "pl", "php", "lua", "sql", "js", "ts", "jsx", "tsx",
    "mk", "cmake",
];

/// The extensions that make a document.
const DOCUMENT_EXTENSIONS: &[&str] = &[
    "csv", "doc", "docx", "epub", "md", "markdown", "odt", "pdf", "ppt", "pptx", "rtf", "tex",
    "txt", "xls", "xlsx",
];

/// The extensions that make an image.
const IMAGE_EXTENSIONS: &[&str] = &[
    "bmp", "gif", "ico", "jpeg", "jpg", "png", "svg", "tif", "tiff", "webp",
];

/// The extensions that make a video.
const VIDEO_EXTENSIONS: &[&str] = &["avi", "flv", "m4v", "mkv", "mov", "mp4", "webm", "wmv"];

/// The extensions that make a sound file.
const AUDIO_EXTENSIONS: &[&str] = &["aac", "flac", "m4a", "mp3", "ogg", "opus", "wav", "wma"];

/// The extensions that make something the machine runs.
const APPLICATION_EXTENSIONS: &[&str] = &["bat", "cmd", "com", "exe", "lnk", "ps1", "scr"];

/// The list of results and the selection in it.
#[derive(Debug, Clone, Default)]
pub struct Results {
    items: Vec<Row>,
    selected: usize,
    /// The first visible row.
    top: usize,
    /// How many rows the window shows.
    visible: usize,
}

impl Results {
    /// An empty list.
    ///
    /// The window shows everything: the list is only as tall as the results
    /// need, and the platform crate caps it when the screen says so.
    pub fn new() -> Results {
        Results {
            items: Vec::new(),
            selected: 0,
            top: 0,
            visible: usize::MAX,
        }
    }

    /// How many rows the window shows. Zero means one: a window that shows
    /// nothing cannot show the selection either.
    pub fn set_visible(&mut self, rows: usize) {
        self.visible = rows.max(1);
        self.clamp_window();
    }

    /// How many rows the window shows, as the host last said.
    pub fn visible(&self) -> usize {
        self.visible
    }

    /// The rows.
    pub fn items(&self) -> &[Row] {
        &self.items
    }

    /// How many rows there are.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether there are no rows.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Replace the list.
    ///
    /// The selection does not survive: the new list is a new answer, and a
    /// selection that pointed into the old one would point at a row that
    /// has nothing to do with what the user just asked.
    pub fn set(&mut self, items: Vec<Row>) {
        self.items = items;
        self.selected = 0;
        self.top = 0;
        self.clamp_window();
    }

    /// Replace the list, and keep the selection on the **file** it was on.
    ///
    /// For an answer to the same question as the rows on the screen — a
    /// second answer that refines the first, a list re-ranked — where the
    /// row the user has walked to is the same file in both. The selection
    /// follows the path and not the index: the row may have moved up or
    /// down, and a selection that stayed on the index would be a
    /// selection that jumped to another file while the user was reaching
    /// for Enter. A path the new list does not have is the first row, as
    /// [`set`] leaves it. Returns whether the selection was kept.
    pub fn refine(&mut self, items: Vec<Row>) -> bool {
        let kept = match self.items.get(self.selected) {
            Some(old) => items.iter().position(|row| row.path == old.path),
            None => None,
        };
        self.items = items;
        match kept {
            Some(index) => self.selected = index,
            None => {
                self.selected = 0;
                self.top = 0;
            }
        }
        self.clamp_window();
        kept.is_some()
    }

    /// Empty the list.
    pub fn clear(&mut self) {
        self.set(Vec::new());
    }

    /// Keep only rows satisfying `keep`, keeping `selected` and `top` within bounds.
    pub fn retain_rows<F>(&mut self, mut keep: F)
    where
        F: FnMut(&Row) -> bool,
    {
        self.items.retain(|row| keep(row));
        if self.items.is_empty() {
            self.selected = 0;
            self.top = 0;
        } else {
            self.selected = self.selected.min(self.items.len() - 1);
            self.clamp_window();
        }
    }

    /// Mark the row at `index` as starred, or take the mark away, and say
    /// whether there was such a row.
    ///
    /// The list does not move: a star is a mark on a row and not a new
    /// order, and the order the answer came in is the engine's. An index
    /// past the end is no row at all, and the answer is `false`.
    pub fn set_starred(&mut self, index: usize, starred: bool) -> bool {
        match self.items.get_mut(index) {
            Some(row) => {
                row.starred = starred;
                true
            }
            None => false,
        }
    }

    /// Mark or unmark the row at `index` for multi-select, returning whether it existed.
    pub fn set_marked(&mut self, index: usize, marked: bool) -> bool {
        match self.items.get_mut(index) {
            Some(row) => {
                row.marked = marked;
                true
            }
            None => false,
        }
    }

    /// Clear the `marked` flag on every row.
    pub fn clear_marked(&mut self) {
        for row in &mut self.items {
            row.marked = false;
        }
    }

    /// The selected row's index.
    pub fn selected(&self) -> Option<usize> {
        if self.items.is_empty() {
            None
        } else {
            Some(self.selected)
        }
    }

    /// The selected row.
    pub fn current(&self) -> Option<&Row> {
        self.items.get(self.selected)
    }

    /// Select the next row, and keep it in the window.
    pub fn select_next(&mut self) {
        if self.items.is_empty() {
            return;
        }
        if self.selected + 1 < self.items.len() {
            self.selected += 1;
        }
        self.clamp_window();
    }

    /// Select the previous row, and keep it in the window.
    pub fn select_previous(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected = self.selected.saturating_sub(1);
        self.clamp_window();
    }

    /// Select the row at this index in the list.
    ///
    /// An index past the end is the last row; an empty list stays empty.
    pub fn select(&mut self, index: usize) {
        if self.items.is_empty() {
            return;
        }
        self.selected = index.min(self.items.len() - 1);
        self.clamp_window();
    }

    /// Select the first row.
    pub fn select_first(&mut self) {
        self.selected = 0;
        self.clamp_window();
    }

    /// Select the last row.
    pub fn select_last(&mut self) {
        self.selected = self.items.len().saturating_sub(1);
        self.clamp_window();
    }

    /// The first visible row, and how many rows the window shows.
    pub fn window(&self) -> (usize, usize) {
        if self.items.is_empty() {
            return (0, 0);
        }
        let count = self.visible.min(self.items.len());
        (self.top, count)
    }

    /// Keep the selection inside the window.
    fn clamp_window(&mut self) {
        if self.items.is_empty() {
            self.top = 0;
            self.selected = 0;
            return;
        }
        if self.selected >= self.items.len() {
            self.selected = self.items.len() - 1;
        }
        let count = self.visible.min(self.items.len());
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + count {
            self.top = self.selected + 1 - count;
        }
        let max_top = self.items.len().saturating_sub(count);
        if self.top > max_top {
            self.top = max_top;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    fn rows(n: usize) -> Vec<Row> {
        (0..n)
            .map(|i| Row::new(alloc::format!("/a/file{i}.txt"), i as i32))
            .collect()
    }

    #[test]
    fn an_empty_list_has_no_selection() {
        let r = Results::new();
        assert!(r.is_empty());
        assert_eq!(r.selected(), None);
        assert_eq!(r.current(), None);
        assert_eq!(r.window(), (0, 0));
    }

    #[test]
    fn the_selection_starts_on_the_first_row() {
        let mut r = Results::new();
        r.set(rows(5));
        assert_eq!(r.selected(), Some(0));
        assert_eq!(r.current().map(|x| x.score), Some(0));
    }

    #[test]
    fn the_selection_stops_at_the_ends() {
        let mut r = Results::new();
        r.set(rows(3));
        r.select_previous();
        assert_eq!(r.selected(), Some(0));
        r.select_next();
        r.select_next();
        r.select_next();
        assert_eq!(r.selected(), Some(2), "the last row stays selected");
    }

    #[test]
    fn the_window_scrolls_to_keep_the_selection_in_it() {
        let mut r = Results::new();
        r.set_visible(3);
        r.set(rows(10));
        assert_eq!(r.window(), (0, 3));
        r.select_next();
        r.select_next();
        r.select_next();
        assert_eq!(r.selected(), Some(3));
        assert_eq!(r.window(), (1, 3), "the window moved down by one");
        // And back up.
        r.select_previous();
        r.select_previous();
        r.select_previous();
        assert_eq!(r.selected(), Some(0));
        assert_eq!(r.window(), (0, 3), "the window went back to the top");
    }

    #[test]
    fn the_window_never_starts_past_the_end() {
        let mut r = Results::new();
        r.set_visible(5);
        r.set(rows(3));
        assert_eq!(r.window(), (0, 3), "a short list fills the window");
        r.select_last();
        assert_eq!(r.selected(), Some(2));
        assert_eq!(r.window(), (0, 3));
    }

    #[test]
    fn a_new_answer_drops_the_old_selection() {
        let mut r = Results::new();
        r.set(rows(5));
        r.select_last();
        assert_eq!(r.selected(), Some(4));
        r.set(rows(2));
        assert_eq!(r.selected(), Some(0), "the new list starts at the top");
    }

    fn named(paths: &[&str]) -> Vec<Row> {
        paths
            .iter()
            .map(|p| Row::new((*p).to_string(), 1))
            .collect()
    }

    /// A refined answer keeps the selection on the file, wherever the row
    /// went: the list was re-ranked and the row moved up.
    #[test]
    fn a_refined_answer_keeps_the_selection_on_the_same_file() {
        let mut r = Results::new();
        r.set(named(&["/a/one", "/a/two", "/a/three"]));
        r.select_next();
        r.select_next();
        assert_eq!(r.current().map(|row| row.path.as_str()), Some("/a/three"));
        let kept = r.refine(named(&["/a/nine", "/a/three", "/a/one", "/a/eight"]));
        assert!(kept, "the file is in the new list");
        assert_eq!(
            r.selected(),
            Some(1),
            "the row moved up, and the selection followed the path"
        );
        assert_eq!(r.current().map(|row| row.path.as_str()), Some("/a/three"));
    }

    /// A refined answer that **adds** rows keeps the selection where it
    /// is: the second phase may bring rows the first did not have, and
    /// they go after the rows already on the screen.
    #[test]
    fn a_refined_answer_that_adds_rows_keeps_the_selection() {
        let mut r = Results::new();
        r.set(named(&["/a/one", "/a/two"]));
        r.select_next();
        assert_eq!(r.current().map(|row| row.path.as_str()), Some("/a/two"));
        assert!(r.refine(named(&["/a/one", "/a/two", "/a/three"])));
        assert_eq!(
            r.selected(),
            Some(1),
            "the row did not move, and the new one came after it"
        );
        assert_eq!(r.current().map(|row| row.path.as_str()), Some("/a/two"));
    }

    /// A path the refined answer does not have is the first row: there is
    /// nothing to follow, and a selection left on the index would be a
    /// selection on another file.
    #[test]
    fn a_refined_answer_without_the_file_selects_the_first_row() {
        let mut r = Results::new();
        r.set(named(&["/a/one", "/a/two", "/a/three"]));
        r.select_last();
        assert!(
            !r.refine(named(&["/a/seven", "/a/eight"])),
            "the file is gone"
        );
        assert_eq!(r.selected(), Some(0));
        assert_eq!(r.window(), (0, 2), "and the window is back at the top");
    }

    /// The window stays where it was when the selection is kept: a refined
    /// answer for the same question moves nothing under the user's eyes.
    #[test]
    fn a_refined_answer_keeps_the_window_with_the_selection() {
        let mut r = Results::new();
        r.set_visible(3);
        let paths: Vec<String> = (0..10).map(|i| alloc::format!("/a/file{i}.txt")).collect();
        r.set(paths.iter().cloned().map(|p| Row::new(p, 1)).collect());
        for _ in 0..5 {
            r.select_next();
        }
        assert_eq!(r.window(), (3, 3));
        assert!(r.refine(paths.iter().cloned().map(|p| Row::new(p, 1)).collect()));
        assert_eq!(r.selected(), Some(5));
        assert_eq!(r.window(), (3, 3), "the window did not move");
    }

    /// Refining an empty list, and refining to an empty one.
    #[test]
    fn refining_an_empty_list_is_selecting_the_first_row() {
        let mut r = Results::new();
        assert!(!r.refine(named(&["/a/one"])));
        assert_eq!(r.selected(), Some(0));
        assert!(!r.refine(Vec::new()));
        assert!(r.is_empty());
        assert_eq!(r.selected(), None);
    }

    /// A row is not starred until somebody says it is, and the builder is
    /// how a row that already knows says so.
    #[test]
    fn a_row_is_unstarred_until_it_is_told_otherwise() {
        let plain = Row::new("/a/notes.txt".to_string(), 1);
        assert!(!plain.starred, "the engine knows nothing about stars");
        let starred = Row::new("/a/notes.txt".to_string(), 1).with_starred(true);
        assert!(starred.starred);
        assert!(!starred.with_starred(false).starred, "and back again");
    }

    /// The mark is the row's own, and a row that is not there has no mark
    /// to set: the answer says so rather than growing the list.
    #[test]
    fn a_star_is_set_on_the_row_that_is_there_and_on_no_other() {
        let mut r = Results::new();
        r.set(named(&["/a/one", "/a/two"]));
        assert!(r.set_starred(1, true), "the second row is there");
        assert!(r.items()[1].starred);
        assert!(!r.items()[0].starred, "the first row was not asked about");
        assert!(r.set_starred(1, false), "and the mark comes off again");
        assert!(!r.items()[1].starred);
        assert!(
            !r.set_starred(2, true),
            "there is no third row, and none is made"
        );
        assert_eq!(r.len(), 2, "the list did not grow");
    }

    #[test]
    fn the_name_is_the_last_component_and_the_folder_the_rest() {
        let r = Row::new("/home/dana/docs/report.pdf".to_string(), 1);
        assert_eq!(r.name(), "report.pdf");
        assert_eq!(r.folder(), "/home/dana/docs");
    }

    #[test]
    fn a_windows_path_has_a_name_too() {
        let r = Row::new("C:\\Users\\dana\\notes.txt".to_string(), 1);
        assert_eq!(r.name(), "notes.txt");
        assert_eq!(r.folder(), "C:\\Users\\dana");
    }

    #[test]
    fn the_line_under_the_name_is_the_folder_by_default() {
        let r = Row::new("/home/dana/docs/report.pdf".to_string(), 1);
        assert_eq!(r.context(), "/home/dana/docs");
    }

    #[test]
    fn a_content_row_shows_the_line_that_matched() {
        // The content layer answers "what is inside the file", and the
        // folder does not answer that.
        let r = Row::new("/home/dana/docs/report.pdf".to_string(), 1)
            .with_context("line 42: the invoice total".to_string());
        assert_eq!(r.context(), "line 42: the invoice total");
        assert_eq!(r.name(), "report.pdf", "the name is still the name");
    }

    #[test]
    fn a_path_that_ends_in_a_separator_is_a_folder() {
        assert_eq!(IconKind::of("C:\\Users\\dana\\Docs\\"), IconKind::Folder);
        assert_eq!(IconKind::of("/home/dana/docs/"), IconKind::Folder);
    }

    /// A folder with a file's spelling is still a folder.
    ///
    /// The path of a folder is spelled like the path of a file, and the
    /// index is what says which is which: a row that was told is a folder
    /// shows the folder's icon, and a row that was not told falls back to
    /// the spelling.
    #[test]
    fn the_flag_says_what_the_spelling_cannot() {
        let folder = Row::new("C:\\Users\\dana\\Docs".to_string(), 1).with_folder(true);
        assert_eq!(folder.icon().kind, IconKind::Folder);
        assert!(!folder.icon().previewable, "a folder is not text");
        // Without the flag the same spelling is a file with no extension.
        let file = Row::new("C:\\Users\\dana\\Docs".to_string(), 1);
        assert_eq!(file.icon().kind, IconKind::File);
        // And the extension still says what the file is.
        let doc = Row::new("C:\\a\\report.docx".to_string(), 1);
        assert_eq!(doc.icon().kind, IconKind::Document);
    }

    #[test]
    fn the_extension_says_what_the_file_is() {
        assert_eq!(IconKind::of("/a/report.docx"), IconKind::Document);
        assert_eq!(IconKind::of("/a/photo.png"), IconKind::Image);
        assert_eq!(IconKind::of("/a/film.mp4"), IconKind::Video);
        assert_eq!(IconKind::of("/a/music.mp3"), IconKind::Audio);
        assert_eq!(IconKind::of("/a/program.exe"), IconKind::Application);
    }

    #[test]
    fn the_extension_is_not_case_sensitive() {
        assert_eq!(IconKind::of("/a/PHOTO.PNG"), IconKind::Image);
        assert_eq!(IconKind::of("C:\\a\\Report.PDF"), IconKind::Document);
    }

    #[test]
    fn a_name_without_an_extension_is_a_plain_file() {
        assert_eq!(IconKind::of("/a/README"), IconKind::File);
        assert_eq!(IconKind::of("/a/notes."), IconKind::File);
    }

    #[test]
    fn a_dot_at_the_start_of_the_name_is_not_an_extension() {
        assert_eq!(IconKind::of("/a/.gitignore"), IconKind::File);
    }

    #[test]
    fn an_extension_nobody_knows_is_a_plain_file() {
        assert_eq!(IconKind::of("/a/coisa.qqq"), IconKind::File);
    }

    /// The preview decision follows the text, not the icon.
    ///
    /// A `.ps1` script and a `.bat` file are programs to the icon table
    /// and text to the head; a PDF and a DOCX are documents and binary
    /// containers. A plain file with no extension is still text.
    #[test]
    fn the_preview_decision_is_about_text_and_not_the_icon() {
        for path in [
            "/a/deploy.ps1",
            "/a/build.bat",
            "/a/run.cmd",
            "/a/notes.txt",
            "/a/config.toml",
            "/a/README",
            "/a/report.pdf",
            "/a/book.docx",
            "/a/sheet.xlsx",
            "/a/archive.zip",
        ] {
            assert!(IconInfo::of(path).previewable, "{path} is previewable");
        }
        for path in [
            "/a/photo.png",
            "/a/film.mp4",
            "/a/music.mp3",
            "/a/program.exe",
            "/a/folder/",
        ] {
            assert!(!IconInfo::of(path).previewable, "{path} is not previewable");
        }
        // The icon is unchanged by the decision: a script is still a
        // program and a PDF is still a document.
        assert_eq!(IconInfo::of("/a/deploy.ps1").kind, IconKind::Application);
        assert_eq!(IconInfo::of("/a/report.pdf").kind, IconKind::Document);
    }

    #[test]
    fn cloud_row_builder_tracks_cloud_flag() {
        let plain = Row::new("/a/file.txt".to_string(), 1);
        assert!(!plain.is_cloud);
        let cloud = Row::new("/a/Nextcloud/deck.pptx".to_string(), 1).with_cloud(true);
        assert!(cloud.is_cloud);
    }
}
