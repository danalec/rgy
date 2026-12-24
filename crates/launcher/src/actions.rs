// SPDX-License-Identifier: AGPL-3.0-only

//! What can be done with the selected result.

use alloc::string::String;

use crate::results::IconInfo;
use crate::text::{self, Lang, Text};

/// The actions every result has.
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

/// Batch actions offered when one or more rows are marked (`Ctrl+Space` / `Shift+Arrows`).
pub const BATCH_ACTIONS: &[Action] = &[
    Action::CopyPath,
    Action::OpenEditor,
    Action::CopyContent,
    Action::CopyChunk,
];

/// One action on the selected result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Open it with the platform's default program.
    Open,
    OpenFolder,
    OpenEditor,
    OpenTerminal,
    CopyPath,
    CopyName,
    CopyFolder,
    CopyContent,
    CopyChunk,
    Doctor,
    Adapters,
    Status,
    Rgy,
    CalcCopy,
    CasLatex,
    CasTheme,
    CasSyntax,
    CasSyntaxTokens,
    Icons,
    CasIconSlots,
    CasSkinExport,
    CasSkinImport,
    CasSkinRemove,
    CasSave,
    CasLoad,
    CasPlotExport,
    CasPlotCopy,
    ExtractMember,
    Preview,
    NewTab,
    EditTab,
    DuplicateTab,
    ReopenTab,
    PinTab,
    CloseOtherTabs,
    SaveTab,
    ExportTab,
    ImportTab,
    ExportAllTabs,
    TabProfile,
    ProjectTabs,
    CopyTab,
    PasteTab,
    ToggleMode,
    ToggleSplit,
    ToggleKeepOpen,
    /// The list of actions.
    Menu,
    /// The launcher's own settings.
    Settings,
    /// Start the search daemon, from the launcher, with no administrator.
    StartDaemon,
    Stars,
    Theme,
    Vision,
    AdaptBackdrop,
    Ignore,
}

impl Action {
    /// What the action does, in the words the menu shows.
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
            Action::CopyChunk => text::action_copy_chunk_label(lang),
            Action::Doctor => text::action_doctor_label(lang),
            Action::Adapters => text::action_adapters_label(lang),
            Action::Status => text::action_status_label(lang),
            Action::Rgy => text::action_rgy_label(lang),
            Action::CalcCopy => text::action_calc_copy_label(lang),
            Action::CasLatex => text::action_cas_latex_label(lang),
            Action::CasTheme => text::action_cas_theme_label(lang),
            Action::CasSyntax => text::action_cas_syntax_label(lang),
            Action::CasSyntaxTokens => text::action_cas_tokens_label(lang),
            Action::Icons => text::action_icons_label(lang),
            Action::CasIconSlots => text::action_icon_slots_label(lang),
            Action::CasSkinExport => text::action_cas_skin_export_label(lang),
            Action::CasSkinImport => text::action_cas_skin_import_label(lang),
            Action::CasSkinRemove => text::action_cas_skin_remove_label(lang),
            Action::CasSave => text::action_cas_save_label(lang),
            Action::CasLoad => text::action_cas_load_label(lang),
            Action::CasPlotExport => text::action_cas_plot_export_label(lang),
            Action::CasPlotCopy => text::action_cas_plot_copy_label(lang),
            Action::ExtractMember => text::action_extract_member_label(lang),
            Action::Preview => text.preview,
            Action::NewTab => text.action_new_tab,
            Action::EditTab => text.action_edit_tab,
            Action::DuplicateTab => text.action_dup_tab,
            Action::ReopenTab => text.action_reopen_tab,
            Action::PinTab => text.action_pin_tab,
            Action::CloseOtherTabs => text.action_close_other_tabs,
            Action::SaveTab => text.action_save_tab,
            Action::ExportTab => text::action_export_tab_label(lang),
            Action::ImportTab => text::action_import_tab_label(lang),
            Action::ExportAllTabs => text::action_export_all_tabs_label(lang),
            Action::TabProfile => text::action_tab_profile_label(lang),
            Action::ProjectTabs => text::action_project_tabs_label(lang),
            Action::CopyTab => text::action_copy_tab_label(lang),
            Action::PasteTab => text::action_paste_tab_label(lang),
            Action::ToggleMode => text.action_toggle_mode,
            Action::ToggleSplit => text.action_toggle_split,
            Action::ToggleKeepOpen => text::action_keep_open_label(lang),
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
            Action::CopyContent | Action::CopyChunk => "",
            Action::Doctor
            | Action::Adapters
            | Action::CalcCopy
            | Action::CasLatex
            | Action::CasTheme
            | Action::CasSyntax
            | Action::CasSyntaxTokens
            | Action::Icons
            | Action::CasIconSlots
            | Action::CasSkinExport
            | Action::CasSkinImport
            | Action::CasSkinRemove
            | Action::CasSave
            | Action::CasLoad
            | Action::CasPlotExport
            | Action::CasPlotCopy
            | Action::ExtractMember
            | Action::Status
            | Action::Rgy => "",
            Action::Preview => "Ctrl+P",
            Action::NewTab => "Ctrl+N",
            Action::ReopenTab => "Ctrl+Shift+T",
            Action::ToggleMode => "Alt+M",
            Action::ToggleSplit => "Alt+P",
            Action::ToggleKeepOpen => "Ctrl+Alt+=",
            Action::Menu => "Ctrl+K",
            Action::Settings => "Ctrl+,",
            // No key starts the daemon: it is a thing done once, and a key for it is a key pressed by accident.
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
            | Action::ExportTab
            | Action::ImportTab
            | Action::ExportAllTabs
            | Action::TabProfile
            | Action::ProjectTabs
            | Action::CopyTab
            | Action::PasteTab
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
    pub fn all() -> &'static [Action] {
        WITH_PREVIEW
    }

    /// The actions offered for a row.
    pub fn for_kind(icon: IconInfo) -> &'static [Action] {
        if icon.previewable {
            WITH_PREVIEW
        } else {
            COMMON
        }
    }

    /// The sentence the launcher says when the action does not fit.
    pub fn refusal(&self, icon: IconInfo, lang: Lang) -> Option<String> {
        match self {
            Action::Preview | Action::CopyContent | Action::CopyChunk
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
