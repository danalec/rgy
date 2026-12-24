// SPDX-License-Identifier: AGPL-3.0-only

//! The quick commands.

use crate::actions::Action;
use crate::text::{Lang, Text};

/// The primary character that starts a command.
pub const COMMAND_PREFIX: &str = "/";

/// Legacy VS Code-style command prefix kept as a backwards-compatible alias.
pub const LEGACY_COMMAND_PREFIX: &str = ">";

/// Strip the command prefix (`/` or legacy `>`) from `text`.
pub fn strip_prefix(text: &str) -> Option<&str> {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix(COMMAND_PREFIX) {
        let first_word = rest.split_whitespace().next().unwrap_or("");
        if first_word.contains('/') {
            return None;
        }
        return Some(rest);
    }
    trimmed.strip_prefix(LEGACY_COMMAND_PREFIX)
}

/// One command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    pub name: &'static str,
    pub action: Action,
}

/// The commands, in the order the menu lists them.
pub const COMMANDS: &[Command] = &[
    Command {
        name: "open",
        action: Action::Open,
    },
    Command {
        name: "folder",
        action: Action::OpenFolder,
    },
    Command {
        name: "copy",
        action: Action::CopyPath,
    },
    Command {
        name: "preview",
        action: Action::Preview,
    },
    Command {
        name: "menu",
        action: Action::Menu,
    },
    Command {
        name: "settings",
        action: Action::Settings,
    },
    Command {
        name: "config",
        action: Action::Settings,
    },
    Command {
        name: "daemon",
        action: Action::StartDaemon,
    },
    Command {
        name: "status",
        action: Action::Status,
    },
    Command {
        name: "rgy",
        action: Action::Rgy,
    },
    Command {
        name: "terminal",
        action: Action::OpenTerminal,
    },
    Command {
        name: "copy-name",
        action: Action::CopyName,
    },
    Command {
        name: "copy-folder",
        action: Action::CopyFolder,
    },
    Command {
        name: "stars",
        action: Action::Stars,
    },
    Command {
        name: "theme",
        action: Action::Theme,
    },
    Command {
        name: "vision",
        action: Action::Vision,
    },
    Command {
        name: "adapt",
        action: Action::AdaptBackdrop,
    },
    Command {
        name: "edit",
        action: Action::OpenEditor,
    },
    Command {
        name: "copy-content",
        action: Action::CopyContent,
    },
    Command {
        name: "save-tab",
        action: Action::SaveTab,
    },
    Command {
        name: "export-tab",
        action: Action::ExportTab,
    },
    Command {
        name: "import-tab",
        action: Action::ImportTab,
    },
    Command {
        name: "export-all-tabs",
        action: Action::ExportAllTabs,
    },
    Command {
        name: "tab-profile",
        action: Action::TabProfile,
    },
    Command {
        name: "tab-profiles",
        action: Action::TabProfile,
    },
    Command {
        name: "project-tabs",
        action: Action::ProjectTabs,
    },
    Command {
        name: "copy-tab",
        action: Action::CopyTab,
    },
    Command {
        name: "paste-tab",
        action: Action::PasteTab,
    },
    Command {
        name: "new-tab",
        action: Action::NewTab,
    },
    Command {
        name: "edit-tab",
        action: Action::EditTab,
    },
    Command {
        name: "dup-tab",
        action: Action::DuplicateTab,
    },
    Command {
        name: "reopen-tab",
        action: Action::ReopenTab,
    },
    Command {
        name: "pin-tab",
        action: Action::PinTab,
    },
    Command {
        name: "close-other-tabs",
        action: Action::CloseOtherTabs,
    },
    Command {
        name: "mode",
        action: Action::ToggleMode,
    },
    Command {
        name: "split",
        action: Action::ToggleSplit,
    },
    Command {
        name: "keep-open",
        action: Action::ToggleKeepOpen,
    },
    Command {
        name: "stay-open",
        action: Action::ToggleKeepOpen,
    },
    Command {
        name: "pin-window",
        action: Action::ToggleKeepOpen,
    },
    Command {
        name: "ignore",
        action: Action::Ignore,
    },
    Command {
        name: "copy-chunk",
        action: Action::CopyChunk,
    },
    Command {
        name: "doctor",
        action: Action::Doctor,
    },
    Command {
        name: "adapters",
        action: Action::Adapters,
    },
    Command {
        name: "cas-theme",
        action: Action::CasTheme,
    },
    Command {
        name: "cas-syntax",
        action: Action::CasSyntax,
    },
    Command {
        name: "cas-palette",
        action: Action::CasSyntax,
    },
    Command {
        name: "cas-tokens",
        action: Action::CasSyntaxTokens,
    },
    Command {
        name: "cas-syntax-tokens",
        action: Action::CasSyntaxTokens,
    },
    Command {
        name: "icons",
        action: Action::Icons,
    },
    Command {
        name: "icon-style",
        action: Action::Icons,
    },
    Command {
        name: "cas-icons",
        action: Action::Icons,
    },
    Command {
        name: "icon-slots",
        action: Action::CasIconSlots,
    },
    Command {
        name: "cas-icon-slots",
        action: Action::CasIconSlots,
    },
    Command {
        name: "cas-skin",
        action: Action::CasSkinImport,
    },
    Command {
        name: "cas-skin-remove",
        action: Action::CasSkinRemove,
    },
    Command {
        name: "cas-latex",
        action: Action::CasLatex,
    },
    Command {
        name: "cas-skin-import",
        action: Action::CasSkinImport,
    },
    Command {
        name: "cas-import",
        action: Action::CasSkinImport,
    },
    Command {
        name: "import-cas-theme",
        action: Action::CasSkinImport,
    },
    Command {
        name: "cas-skin-export",
        action: Action::CasSkinExport,
    },
    Command {
        name: "cas-export",
        action: Action::CasSkinExport,
    },
    Command {
        name: "export-cas-theme",
        action: Action::CasSkinExport,
    },
    Command {
        name: "cas-save",
        action: Action::CasSave,
    },
    Command {
        name: "cas-load",
        action: Action::CasLoad,
    },
    Command {
        name: "cas-open",
        action: Action::CasLoad,
    },
    Command {
        name: "cas-plot-export",
        action: Action::CasPlotExport,
    },
    Command {
        name: "plot-export",
        action: Action::CasPlotExport,
    },
    Command {
        name: "cas-plot-copy",
        action: Action::CasPlotCopy,
    },
    Command {
        name: "plot-copy",
        action: Action::CasPlotCopy,
    },
    Command {
        name: "cas-plot-copy-svg",
        action: Action::CasPlotCopy,
    },
    Command {
        name: "cas-copy",
        action: Action::CalcCopy,
    },
    Command {
        name: "calc-copy",
        action: Action::CalcCopy,
    },
    Command {
        name: "extract",
        action: Action::ExtractMember,
    },
];

impl Command {
    /// What the menu shows, in the language the user reads.
    pub fn label(&self, lang: Lang) -> &'static str {
        self.action.label(lang)
    }
}

/// The command a text names, if it names one.
pub fn command_for(text: &str) -> Option<&'static Command> {
    let name = command_word(text)?;
    COMMANDS.iter().find(|c| c.name == name)
}

/// The first word of a command line, without the prefix.
fn command_word(text: &str) -> Option<&str> {
    strip_prefix(text)?
        .split_whitespace()
        .next()
        .filter(|w| !w.is_empty())
}

/// What Tab adds to `word` to make it a command word.
pub fn completion(word: &str) -> Option<&'static str> {
    crate::query::completion_in(word, COMMANDS.iter().map(|command| command.name))
}

/// Commands matching `prefix` (case-insensitive substring or prefix), with prefix matches ordered first.
pub fn matching_commands(prefix: &str) -> alloc::vec::Vec<&'static Command> {
    let needle = prefix.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return COMMANDS.iter().collect();
    }
    let mut out: alloc::vec::Vec<&'static Command> = COMMANDS
        .iter()
        .filter(|c| c.name.starts_with(&needle))
        .collect();
    for cmd in COMMANDS {
        if !cmd.name.starts_with(&needle) && cmd.name.contains(&needle) {
            out.push(cmd);
        }
    }
    out
}

/// Whether the text is a command line at all.
pub fn is_command(text: &str) -> bool {
    strip_prefix(text).is_some()
}

/// The sentence for a command line that names no command.
pub fn unknown(text: &str, lang: Lang) -> alloc::string::String {
    let name = strip_prefix(text)
        .unwrap_or("")
        .split_whitespace()
        .next()
        .unwrap_or("");
    let words = Text::for_lang(lang);
    if name.is_empty() {
        let base = words.write_a_command;
        let lead = base
            .find("/open")
            .or_else(|| base.find(">open"))
            .map(|i| base[..i].trim_end())
            .unwrap_or("write a command:");
        let mut out = alloc::string::String::from(lead);
        out.push(' ');
        for (i, cmd) in COMMANDS.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push('/');
            out.push_str(cmd.name);
        }
        out
    } else {
        words.unknown_command.replace("{name}", name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tab finishes the start of a command word: the whole word when only one begins with it, and nothing for a whole word or a word that is
    #[test]
    fn tab_finishes_a_command_word() {
        assert_eq!(completion("set"), Some("tings"));
        assert_eq!(completion("o"), Some("pen"));
        assert_eq!(completion("pre"), Some("view"));
        assert_eq!(completion("export-all"), Some("-tabs"));
        assert_eq!(completion("settings"), None, "a whole command is finished");
        assert_eq!(completion(""), None, "nothing is typed");
        assert_eq!(completion("x"), None, "no command begins with x");
        assert_eq!(completion("set "), None, "a space is not part of the word");
    }
    #[test]
    fn the_commands_are_the_actions_the_launcher_has() {
        // Every action the menu offers is a command...
        for action in Action::all() {
            assert!(
                COMMANDS.iter().any(|c| c.action == *action),
                "the menu offers an action that no command names: {action:?}"
            );
        }
        // ...and every command is an action of the launcher, the menu itself included: `>menu` opens the list of the actions.
        for c in COMMANDS {
            assert!(!c.name.is_empty());
            assert!(!c.label(Lang::English).is_empty());
            assert!(!c.label(Lang::Portuguese).is_empty());
            assert!(
                matches!(
                    c.action,
                    Action::Menu
                        | Action::Settings
                        | Action::StartDaemon
                        | Action::Stars
                        | Action::Theme
                        | Action::Vision
                        | Action::AdaptBackdrop
                        | Action::OpenEditor
                        | Action::CopyContent
                        | Action::NewTab
                        | Action::EditTab
                        | Action::DuplicateTab
                        | Action::ReopenTab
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
                        | Action::ToggleMode
                        | Action::ToggleSplit
                        | Action::ToggleKeepOpen
                        | Action::CopyChunk
                        | Action::Doctor
                        | Action::Adapters
                        | Action::Status
                        | Action::Rgy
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
                ) || Action::all().contains(&c.action),
                "the command >{} is not an action of the launcher",
                c.name
            );
        }
    }

    #[test]
    fn status_and_rgy_are_commands() {
        assert_eq!(
            command_for("/status").map(|c| c.action),
            Some(Action::Status)
        );
        assert_eq!(
            command_for("/rgy status").map(|c| c.action),
            Some(Action::Rgy)
        );
        assert_eq!(
            command_for(">rgy sync").map(|c| c.action),
            Some(Action::Rgy)
        );
    }

    #[test]
    fn a_command_is_named_after_the_prefix() {
        assert_eq!(
            command_for("/folder").map(|c| c.action),
            Some(Action::OpenFolder)
        );
        assert_eq!(
            command_for("/copy").map(|c| c.action),
            Some(Action::CopyPath)
        );
        assert_eq!(
            command_for("  /open ").map(|c| c.action),
            Some(Action::Open)
        );
        // Legacy `>` prefix remains supported as a backwards-compatible alias.
        assert_eq!(
            command_for(">folder").map(|c| c.action),
            Some(Action::OpenFolder)
        );
        assert_eq!(
            command_for(">copy").map(|c| c.action),
            Some(Action::CopyPath)
        );
        assert_eq!(
            command_for("  >open ").map(|c| c.action),
            Some(Action::Open)
        );
    }

    #[test]
    fn a_word_without_the_prefix_is_a_search_and_not_a_command() {
        assert!(command_for("folder").is_none());
        assert!(command_for("copy").is_none());
    }

    #[test]
    fn a_command_that_does_not_exist_is_not_a_command() {
        assert!(command_for("/folders").is_none());
        assert!(command_for("/").is_none());
        assert!(command_for(">folders").is_none());
        assert!(command_for(">").is_none());
    }

    /// The command is the line's first word.
    #[test]
    fn the_command_is_the_lines_first_word() {
        assert_eq!(
            command_for("/copy invoice-4").map(|c| c.action),
            Some(Action::CopyPath)
        );
        assert_eq!(
            command_for("/copy  invoice-4  ").map(|c| c.action),
            Some(Action::CopyPath)
        );
        assert_eq!(
            command_for("/open invoice-4").map(|c| c.action),
            Some(Action::Open)
        );
        assert_eq!(
            command_for(">copy invoice-4").map(|c| c.action),
            Some(Action::CopyPath)
        );
        // A word that merely starts with a command's name is not it.
        assert!(command_for("/copying invoice-4").is_none());
        assert!(command_for(">copying invoice-4").is_none());
        // And the sentence for a line nobody knows names the word the user meant, not the whole line.
        let wrong = unknown("/nope invoice-4", Lang::English);
        assert!(wrong.contains("nope"), "{wrong}");
        assert!(!wrong.contains("invoice-4"), "{wrong}");
    }

    #[test]
    fn a_prefix_alone_is_a_command_line_and_paths_are_not() {
        assert!(is_command("/"));
        assert!(is_command("/open"));
        assert!(is_command(">"));
        assert!(is_command(">open"));
        assert!(!is_command("open"));
        assert!(!is_command(""));
        // Unix absolute paths containing a second `/` are path browsing, not commands.
        assert!(!is_command("/home/dana/src"));
        assert!(!is_command("/etc/"));
        assert!(command_for("/home/dana/src").is_none());
    }

    #[test]
    fn the_sentence_names_the_commands_when_none_was_written() {
        let empty = unknown("/", Lang::English);
        assert!(empty.contains("/open"), "{empty}");
        let wrong = unknown("/nope", Lang::English);
        assert!(wrong.contains("/nope"), "{wrong}");
    }

    /// The sentence is said in the language the user reads.
    #[test]
    fn the_sentence_is_said_in_the_users_language() {
        let empty = unknown("/", Lang::Portuguese);
        assert!(empty.contains("/open"), "{empty}");
        let wrong = unknown("/nope", Lang::Portuguese);
        assert!(wrong.contains("comando desconhecido"), "{wrong}");
    }

    #[test]
    fn the_sentence_names_every_command_the_table_has() {
        let sentence = unknown("/", Lang::English);
        for command in COMMANDS {
            assert!(
                sentence.contains(&alloc::format!("/{}", command.name)),
                "the sentence does not name /{}: {sentence}",
                command.name
            );
        }
        // And nothing else: a command the table does not have would send the user looking for a word the launcher does not know.
        assert_eq!(
            sentence.matches('/').count(),
            COMMANDS.len(),
            "the sentence names another number of commands: {sentence}"
        );
    }
}
