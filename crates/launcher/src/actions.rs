// SPDX-License-Identifier: Apache-2.0

//! What can be done with the selected result.
//!
//! The actions are the launcher's, and they are a short list on purpose: a
//! launcher that offers eleven verbs is a launcher the user has to read.
//! Each action names the thing it does and the key that does it, and the
//! platform crate is what carries them out.
//!
//! The list **follows the row**: an action that cannot work for the result
//! that is selected is not offered. The preview reads the head of a file as
//! text, and for a folder, an image, a video, a sound or a binary document
//! that head is noise — a menu that offers the preview and then fails is a
//! menu that lies. A plain-text script is a program to the icon table but
//! a text file to the preview, so the decision is about the extension and
//! not about the icon (see [`crate::results::IconInfo`]).

use alloc::string::String;

use crate::results::IconInfo;
use crate::text::{self, Lang, Text};

/// The actions every result has.
///
/// Opening the result, opening the folder that holds it and copying its
/// path work on anything the machine can open.
const COMMON: &[Action] = &[
    Action::Open,
    Action::OpenFolder,
    Action::CopyPath,
    Action::OpenTerminal,
    Action::CopyName,
    Action::CopyFolder,
    Action::Ignore,
];

/// The actions of a result whose bytes can be read as text.
///
/// The preview is the head of the file as text, and it is worth offering
/// only where that head says something.
const WITH_PREVIEW: &[Action] = &[
    Action::Open,
    Action::OpenFolder,
    Action::CopyPath,
    Action::Preview,
    Action::OpenTerminal,
    Action::CopyName,
    Action::CopyFolder,
    Action::Ignore,
];

/// One action on the selected result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Open it with the platform's default program.
    Open,
    /// Open the folder that holds it.
    OpenFolder,
    /// Open it in `$EDITOR` / configured editor.
    OpenEditor,
    /// Open a terminal in the result (if directory) or its parent folder.
    OpenTerminal,
    /// Copy the path.
    CopyPath,
    /// Copy the final path component (file or folder name).
    CopyName,
    /// Copy the parent folder path.
    CopyFolder,
    /// Copy the previewed text content of the file.
    CopyContent,
    /// Show a preview of it.
    Preview,
    /// Open the dialog that creates a tab (`>new-tab`).
    NewTab,
    /// Open the dialog that edits the active tab (`>edit-tab`).
    EditTab,
    /// Duplicate the active tab (`>dup-tab`).
    DuplicateTab,
    /// Reopen the most recently closed tab (`>reopen-tab`).
    ReopenTab,
    /// Pin or unpin the active tab (`>pin-tab`).
    PinTab,
    /// Close every unpinned tab other than the active one (`>close-other-tabs`).
    CloseOtherTabs,
    /// Save the active query and filters as a named tab (`>save-tab`).
    SaveTab,
    /// Cycle the search mode (`>mode` / `Alt+M`).
    ToggleMode,
    /// Toggle overlay vs split preview (`>split` / `Alt+P`).
    ToggleSplit,
    /// The list of actions.
    ///
    /// It is the action that opens the others, and it is not one of the
    /// ones the list shows: `Ctrl+K` and `>menu` still open it.
    Menu,
    /// The launcher's own settings.
    ///
    /// Like the menu, it is not one of the actions a row is offered: it
    /// is the panel where the launcher itself is adjusted — the colours,
    /// the seat, the key that opens it — and `>settings` is how it
    /// opens.
    Settings,
    /// Start the search daemon, from the launcher, with no administrator.
    ///
    /// Like the settings and the menu, it is nobody's row: it registers
    /// the daemon at login and starts it now, and `>daemon` is how it is
    /// asked for.
    StartDaemon,
    /// List starred files (`>stars` / `star:`).
    Stars,
    /// Open or apply the theme switcher (`>theme` / `/theme`).
    Theme,
    /// Open the colorblind & personal high-visibility color wizard (`>vision`).
    Vision,
    /// Sample the backdrop behind the bar and suggest/apply an adaptive theme (`>adapt`).
    AdaptBackdrop,
    /// Append this entry's basename to `<parent>/.rgyignore` (`>ignore`).
    Ignore,
}

impl Action {
    /// What the action does, in the words the menu shows.
    ///
    /// The word is in the vocabulary, so the menu says what the user
    /// reads in the language the user reads.
    pub fn label(&self, lang: Lang) -> &'static str {
        let text = Text::for_lang(lang);
        match self {
            Action::Open => text.open,
            Action::OpenFolder => text.open_folder,
            Action::OpenEditor => text.open_editor,
            Action::OpenTerminal => text.open_terminal,
            Action::CopyPath => text.copy_path,
            Action::CopyName => text.copy_name,
            Action::CopyFolder => text.copy_folder,
            Action::CopyContent => text.copy_content,
            Action::Preview => text.preview,
            Action::NewTab => text.action_new_tab,
            Action::EditTab => text.action_edit_tab,
            Action::DuplicateTab => text.action_dup_tab,
            Action::ReopenTab => text.action_reopen_tab,
            Action::PinTab => text.action_pin_tab,
            Action::CloseOtherTabs => text.action_close_other_tabs,
            Action::SaveTab => text.action_save_tab,
            Action::ToggleMode => text.action_toggle_mode,
            Action::ToggleSplit => text.action_toggle_split,
            Action::Menu => text.actions,
            Action::Settings => text.settings,
            Action::StartDaemon => text.start_daemon,
            Action::Stars => text.action_stars,
            Action::Theme => text.action_theme,
            Action::Vision => text.action_vision,
            Action::AdaptBackdrop => text.action_adapt_backdrop,
            Action::Ignore => text.action_ignore,
        }
    }

    /// The key that does it, as the menu shows it.
    pub fn shortcut(&self) -> &'static str {
        match self {
            Action::Open => "Enter",
            Action::OpenFolder => "",
            Action::OpenEditor => "Ctrl+E",
            Action::OpenTerminal => "Ctrl+Alt+T",
            Action::CopyName => "Ctrl+Alt+C",
            Action::CopyFolder => "Ctrl+Shift+C",
            Action::CopyPath => "Ctrl+C",
            Action::CopyContent => "",
            Action::Preview => "Ctrl+P",
            Action::NewTab => "Ctrl+N",
            Action::ReopenTab => "Ctrl+Shift+T",
            Action::ToggleMode => "Alt+M",
            Action::ToggleSplit => "Alt+P",
            Action::Menu => "Ctrl+K",
            Action::Settings => "Ctrl+,",
            // No key starts the daemon: it is a thing done once, and a
            // key for it is a key pressed by accident.
            Action::StartDaemon
            | Action::Stars
            | Action::Theme
            | Action::Vision
            | Action::AdaptBackdrop
            | Action::EditTab
            | Action::DuplicateTab
            | Action::PinTab
            | Action::CloseOtherTabs
            | Action::SaveTab
            | Action::Ignore => "",
        }
    }

    /// Extract the final name component of a path, handling both `/` and `\`.
    pub fn file_name_of(path: &str) -> &str {
        let trimmed = path.trim_end_matches(['/', '\\']);
        if trimmed.is_empty() {
            return if path.starts_with('\\') { "\\" } else { "/" };
        }
        trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed)
    }

    /// Extract the parent folder of a path, handling both `/` and `\`.
    pub fn folder_of(path: &str) -> &str {
        let trimmed = path.trim_end_matches(['/', '\\']);
        if trimmed.is_empty() {
            return if path.starts_with('\\') { "\\" } else { "/" };
        }
        if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
            return path;
        }
        match trimmed.rfind(['/', '\\']) {
            None => ".",
            Some(0) => &trimmed[..1],
            Some(at) if at == 2 && trimmed.as_bytes()[1] == b':' => &trimmed[..=at],
            Some(at) => &trimmed[..at],
        }
    }

    /// Every action the launcher has, in the order the menu lists them.
    ///
    /// The menu is not in the list: it is the action that opens the
    /// others, and a menu that lists itself in the middle reads as a
    /// mistake. Picking "Ações" in the menu would open the menu the user
    /// is already in.
    ///
    /// This is the **whole** set: what a result is offered is
    /// [`Action::for_kind`], and a result that cannot be previewed does
    /// not get the preview in its list.
    pub fn all() -> &'static [Action] {
        WITH_PREVIEW
    }

    /// The actions offered for a row.
    ///
    /// The preview needs a file whose bytes can be read as text, and
    /// that is the row's `IconInfo::previewable` decision — an explicit
    /// text-extension allowlist, not the `IconKind` the icon uses. A PDF
    /// is a document whose head is a binary container; a `.ps1` script
    /// is a program whose head is plain text. The other three actions
    /// are offered for every row — a folder is opened, the folder that
    /// holds it is opened and its path is copied like anybody else's.
    pub fn for_kind(icon: IconInfo) -> &'static [Action] {
        if icon.previewable {
            WITH_PREVIEW
        } else {
            COMMON
        }
    }

    /// The sentence the launcher says when the action does not fit.
    ///
    /// The refusal says **why**, in the user's language: a key that was
    /// pressed and refused in silence is a key the user presses again.
    /// The preview fits exactly when [`Action::for_kind`] offers it, so
    /// the menu and the key answer the same question; the sentence names
    /// the icon kind, which is the thing the user sees, and not the
    /// decision.
    ///
    /// `None` when the action fits the row — the launcher does not
    /// refuse what it offers.
    pub fn refusal(&self, icon: IconInfo, lang: Lang) -> Option<String> {
        match self {
            Action::Preview | Action::CopyContent
                if !Self::for_kind(icon).contains(&Action::Preview) =>
            {
                Some(text::no_preview_of(icon.kind, lang))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The icon and the preview decision of a path, for the tests below.
    fn info(path: &str) -> IconInfo {
        IconInfo::of(path)
    }

    #[test]
    fn every_action_of_the_launcher_is_listed_once_each() {
        let all = Action::all();
        assert_eq!(all.len(), 8);
        for a in all {
            assert!(!a.label(Lang::English).is_empty());
            assert!(!a.label(Lang::Portuguese).is_empty());
            if matches!(a, Action::Open | Action::CopyPath | Action::Preview) {
                assert!(!a.shortcut().is_empty());
            }
        }
    }

    #[test]
    fn file_name_and_folder_extraction_handle_both_separators() {
        assert_eq!(Action::file_name_of("/a/b/file.txt"), "file.txt");
        assert_eq!(Action::folder_of("/a/b/file.txt"), "/a/b");
        assert_eq!(Action::file_name_of("/a/dir/"), "dir");
        assert_eq!(Action::folder_of("/a/dir/"), "/a");
        assert_eq!(Action::folder_of("/file.txt"), "/");
        assert_eq!(Action::folder_of("/"), "/");
        assert_eq!(Action::file_name_of(r"C:\Users\bob\notes.md"), "notes.md");
        assert_eq!(Action::folder_of(r"C:\Users\bob\notes.md"), r"C:\Users\bob");
        assert_eq!(Action::folder_of(r"C:\notes.md"), r"C:\");
        assert_eq!(Action::folder_of(r"C:\"), r"C:\");
        assert_eq!(Action::folder_of("file.txt"), ".");
    }

    #[test]
    fn the_menu_does_not_offer_the_menu() {
        // It is the action that opens the others: offering it in the
        // list would open the menu the user is already in.
        assert!(!Action::all().contains(&Action::Menu));
    }

    /// A folder cannot be previewed.
    ///
    /// The preview is the head of a file as text, and a folder has no
    /// head: the action would fail on every folder of the index.
    #[test]
    fn the_actions_of_a_folder_do_not_offer_the_preview() {
        let actions = Action::for_kind(info("/a/folder/"));
        assert!(!actions.contains(&Action::Preview), "{actions:?}");
        // The other three are offered for every row.
        for action in [Action::Open, Action::OpenFolder, Action::CopyPath] {
            assert!(actions.contains(&action), "{action:?} is missing");
        }
    }

    /// An image, a video, a sound, an executable and a binary document
    /// are not text.
    ///
    /// The icon classification used to offer the preview to a PDF and a
    /// DOCX because they are "documents"; the head of a ZIP or an office
    /// container is a size and a wall of noise. The decision is the
    /// extension's now, not the icon's.
    #[test]
    fn the_actions_of_a_binary_do_not_offer_the_preview() {
        for path in [
            "/a/photo.png",
            "/a/film.mp4",
            "/a/music.mp3",
            "/a/program.exe",
        ] {
            let actions = Action::for_kind(info(path));
            assert!(!actions.contains(&Action::Preview), "{path}: {actions:?}");
        }
    }

    /// The regression: a plain-text script and adapter-supported document
    /// are offered a preview and a raw binary is refused one.
    #[test]
    fn a_text_script_is_offered_the_preview_and_a_pdf_is_refused() {
        for path in [
            "/a/deploy.ps1",
            "/a/build.bat",
            "/a/run.cmd",
            "/a/start.sh",
            "/a/tool.py",
            "/a/main.rs",
            "/a/notes.md",
            "/a/log.txt",
            "/a/data.csv",
            "/a/config.json",
            "/a/Cargo.toml",
            "/a/ci.yaml",
            "/a/report.pdf",
            "/a/book.docx",
            "/a/sheet.xlsx",
            "/a/archive.zip",
        ] {
            assert!(
                Action::for_kind(info(path)).contains(&Action::Preview),
                "{path} is previewable"
            );
            assert!(
                Action::Preview.refusal(info(path), Lang::English).is_none(),
                "{path} is not refused"
            );
        }
        for path in [
            "/a/photo.png",
            "/a/film.mp4",
            "/a/music.mp3",
            "/a/program.exe",
        ] {
            assert!(
                !Action::for_kind(info(path)).contains(&Action::Preview),
                "{path} is binary"
            );
            assert!(
                Action::Preview.refusal(info(path), Lang::English).is_some(),
                "{path} is refused"
            );
        }
    }

    /// A text file and a plain file with no extension are offered the
    /// preview: the head is what the user is looking for.
    #[test]
    fn the_actions_of_text_and_plain_files_offer_the_preview() {
        for path in ["/a/notes.txt", "/a/README", "/a/.gitignore"] {
            assert!(
                Action::for_kind(info(path)).contains(&Action::Preview),
                "{path} is text"
            );
        }
    }

    /// The menu is never one of the actions of a row.
    ///
    /// "Ações" opens the list, and a list that offers itself opens the
    /// menu the user is already in.
    #[test]
    fn the_actions_of_a_row_do_not_include_the_menu() {
        for path in [
            "/a/folder/",
            "/a/notes.txt",
            "/a/report.pdf",
            "/a/photo.png",
            "/a/film.mp4",
            "/a/music.mp3",
            "/a/program.exe",
            "/a/README",
        ] {
            assert!(
                !Action::for_kind(info(path)).contains(&Action::Menu),
                "{path}"
            );
        }
    }

    /// The refusal says why, in the user's language.
    ///
    /// A key that was pressed and refused in silence is a key the user
    /// presses again, and the sentence has to name the thing that was
    /// refused.
    #[test]
    fn the_refusal_says_why() {
        let reason = Action::Preview
            .refusal(info("/a/folder/"), Lang::English)
            .expect("a folder has no preview");
        assert!(reason.contains("a folder"), "{reason}");
        assert!(reason.contains("no preview"), "{reason}");
        // And what fits is not refused.
        assert!(
            Action::Preview
                .refusal(info("/a/notes.txt"), Lang::English)
                .is_none()
        );
        assert!(
            Action::Open
                .refusal(info("/a/folder/"), Lang::English)
                .is_none()
        );
        assert!(
            Action::CopyPath
                .refusal(info("/a/photo.png"), Lang::English)
                .is_none()
        );
    }

    /// The refusal is said in the language the user reads.
    ///
    /// The word is in the vocabulary, so the sentence is the vocabulary's
    /// too -- and the thing it names is named in that language as well.
    #[test]
    fn the_refusal_is_said_in_the_users_language() {
        let reason = Action::Preview
            .refusal(info("/a/folder/"), Lang::Portuguese)
            .expect("a folder has no preview");
        assert!(reason.contains("uma pasta"), "{reason}");
        assert!(reason.contains("pré-visualização"), "{reason}");
    }

    /// The menu's labels are in the user's language.
    #[test]
    fn the_labels_are_in_the_users_language() {
        assert_eq!(Action::Open.label(Lang::English), "Open");
        assert_eq!(Action::Open.label(Lang::Portuguese), "Abrir");
        assert_eq!(Action::Menu.label(Lang::English), "Actions");
        assert_eq!(Action::Menu.label(Lang::Portuguese), "Ações");
    }
}
