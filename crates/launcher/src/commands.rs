// SPDX-License-Identifier: Apache-2.0

//! The quick commands.
//!
//! Some things a launcher does are not searches: opening the folder that
//! holds the result, copying the path, showing what is inside the file.
//! Those are the actions of the selected result, and they are also things
//! a user reaches for without thinking about the result at all.
//!
//! The **command bar** is where the two meet. A line that starts with `>`
//! is a command, not a query: `>folder` opens the folder, `>copy` puts the
//! path on the clipboard. The prefix is what keeps the two apart — a
//! launcher where typing `copy` searched for files called "copy" would be
//! a launcher that ran the wrong thing half the time.
//!
//! A `>` is also a prefix the engine does not know: the engine splits a
//! word on `:` and on nothing else, so a `>`-line would be searched as the
//! literal text of the line — ">folder" — and would answer nothing. The
//! launcher takes the `>`-lines before the engine ever sees them, and a
//! command the launcher does not know is said out loud rather than being
//! sent on to fail somewhere else.

use crate::actions::Action;
use crate::text::{Lang, Text};

/// The primary character that starts a command.
pub const COMMAND_PREFIX: &str = "/";

/// Legacy VS Code-style command prefix kept as a backwards-compatible alias.
pub const LEGACY_COMMAND_PREFIX: &str = ">";

/// Strip the command prefix (`/` or legacy `>`) from `text`.
///
/// For `/`, if the first whitespace-delimited word contains another `/`
/// (such as `/home/user/src` or `/etc/`), this returns `None` so Unix
/// absolute path browsing is preserved.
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
    /// The word after the `>`.
    pub name: &'static str,
    /// What it does.
    pub action: Action,
}

/// The commands, in the order the menu lists them.
///
/// The names are the words a person types: `open`, `folder`, `copy`,
/// `preview`, `menu`, `settings`. They are English because they are the
/// keys of an API, and the label the user reads is the action's own
/// label — the two are the same word in the language the user reads.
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
    ///
    /// The label is the action's label: a command and the action it
    /// names are the same thing, and two words for one thing is two
    /// words that can drift apart.
    pub fn label(&self, lang: Lang) -> &'static str {
        self.action.label(lang)
    }
}

/// The command a text names, if it names one.
///
/// The text has to start with the prefix and name a command: `>folder`
/// is the command, `>folders` is not, and `folder` is a search.
///
/// The command is the line's **first word**, and the rest of the line is
/// not read. That is what makes the commands reachable from the field:
/// the rows of a search stay on the screen while the line is a command,
/// and the command acts on the selected row — so the search you typed can
/// be turned into a command by typing `>copy` at its start, and the space
/// after the word is what tells the two apart (`>copy` in the field is
/// the command with the search still in it). Measured on 2026-11-04:
/// before this, `>copy` in a window with a selected row was a word the
/// line could not hold — clearing the field for the command cleared the
/// rows with it, so every command that acts on a result said there was
/// nothing to act on.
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
///
/// `word` is what follows the `>` on a line that is only that word being
/// typed. The rule is the launcher's one ([`crate::query::completion_in`]):
/// `>set` is `>settings`, `>c` is `>copy`, and a whole command — or a word
/// no command begins with — gets nothing.
pub fn completion(word: &str) -> Option<&'static str> {
    crate::query::completion_in(word, COMMANDS.iter().map(|command| command.name))
}

/// Commands matching `prefix` (case-insensitive substring or prefix),
/// with prefix matches ordered first.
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
///
/// A `>` with nothing after it is the prefix being typed, and it is
/// still a command line: the launcher must not send it to the engine,
/// which would search for the literal ">" and answer nothing.
pub fn is_command(text: &str) -> bool {
    strip_prefix(text).is_some()
}

/// The sentence for a command line that names no command.
///
/// It is said in the language the user reads: the sentence is the
/// vocabulary's, and the vocabulary has one per language.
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

    /// Tab finishes the start of a command word: the whole word when only
    /// one begins with it, and nothing for a whole word or a word that is
    /// the start of none.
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
        // ...and every command is an action of the launcher, the menu
        // itself included: `>menu` opens the list of the actions.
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
                        | Action::ExtractMember
                ) || Action::all().contains(&c.action),
                "the command >{} is not an action of the launcher",
                c.name
            );
        }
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
        // And the sentence for a line nobody knows names the word the
        // user meant, not the whole line.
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
        // And nothing else: a command the table does not have would send
        // the user looking for a word the launcher does not know.
        assert_eq!(
            sentence.matches('/').count(),
            COMMANDS.len(),
            "the sentence names another number of commands: {sentence}"
        );
    }
}
