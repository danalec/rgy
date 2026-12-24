// SPDX-License-Identifier: AGPL-3.0-only

//! The key map both faces show on F1.
//!
//! The window and the terminal answer the same keys, so the map that tells
//! the user which key does what is one map and not two hand-kept lists: a
//! row the window draws and the terminal does not is a key the terminal
//! answers and never names (X3).
//!
//! The rows are data; a row is either the configured hotkey, a fixed key
//! the decoders recognise, or a user-rebindable binding rendered from the
//! current settings (a binding with no shortcut is omitted).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::actions::Action;
use crate::bindings::{Binding, Bindings};
use crate::lang_table::Lang;
use crate::text::{Text, help_word};

/// The paste shortcut the platform's terminal delivers as a key.
#[cfg(windows)]
pub const PASTE_KEY: &str = "Ctrl+V";
/// The paste shortcut the platform's terminal delivers as a key.
#[cfg(not(windows))]
pub const PASTE_KEY: &str = "Ctrl+Shift+V";

/// One row of the help panel: displayed key label and localized description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpRow {
    /// The configured global hotkey, spelled dynamically from settings.
    Hotkey,
    /// Fixed built-in binding.
    Fixed(&'static str, Help),
    /// User-rebindable action (rendered from current settings).
    Bound(Binding),
}

/// Description source for a help row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Help {
    OpenClose,
    Move,
    Page,
    Escape,
    Newline,
    Caret,
    DeleteForward,
    Mark,
    QuickTab,
    ReorderTab,
    Cut,
    Paste,
    UndoRedo,
    WordSelect,
    Settings,
    QuickOpen,
    Context,
    Tab,
    Click,
    DoubleClick,
    Wheel,
    Zoom,
    Close,
    Action(Action),
    Binding(Binding),
}

impl Help {
    /// The localized sentence this row says.
    pub fn sentence(self, lang: Lang) -> &'static str {
        let words = Text::for_lang(lang);
        match self {
            Help::OpenClose => words.help_open_close,
            Help::Move => words.help_move,
            Help::Page => words.help_page,
            Help::Escape => words.help_escape,
            Help::Newline => words.help_newline,
            Help::Caret => words.help_caret,
            Help::DeleteForward => words.help_delete_forward,
            Help::Mark => words.help_mark,
            Help::QuickTab => words.help_quick_tab,
            Help::ReorderTab => words.help_reorder_tab,
            Help::Cut => words.help_cut,
            Help::Paste => words.help_paste,
            Help::UndoRedo => words.help_undo_redo,
            Help::WordSelect => words.help_word_select,
            Help::Settings => words.help_settings,
            Help::QuickOpen => words.help_quick_open,
            Help::Context => words.help_context,
            Help::Tab => words.help_tab,
            Help::Click => words.help_click,
            Help::DoubleClick => words.help_double_click,
            Help::Wheel => words.help_wheel,
            Help::Zoom => words.help_zoom,
            Help::Close => words.help_close,
            Help::Binding(binding) => help_word(binding, lang),
            Help::Action(action) => action.label(lang),
        }
    }
}

/// Help rows in display/navigation order.
pub const ROWS: &[HelpRow] = &[
    HelpRow::Hotkey,
    HelpRow::Fixed("↑ ↓", Help::Move),
    HelpRow::Fixed("PgUp/PgDn", Help::Page),
    HelpRow::Fixed("Enter", Help::Action(Action::Open)),
    HelpRow::Fixed("Ctrl+Enter", Help::Action(Action::Open)),
    HelpRow::Fixed("Shift+Enter", Help::Newline),
    HelpRow::Fixed("Alt+Enter", Help::Action(Action::OpenEditor)),
    HelpRow::Fixed("Ctrl+Alt+T", Help::Action(Action::OpenTerminal)),
    HelpRow::Fixed("Ctrl+Shift+T", Help::Action(Action::ReopenTab)),
    HelpRow::Fixed("Esc", Help::Escape),
    HelpRow::Fixed("Ctrl+C", Help::Action(Action::CopyPath)),
    HelpRow::Fixed("Ctrl+Alt+C", Help::Action(Action::CopyName)),
    HelpRow::Fixed("Ctrl+Shift+C", Help::Action(Action::CopyFolder)),
    HelpRow::Fixed("Ctrl+P", Help::Action(Action::Preview)),
    HelpRow::Fixed("Alt+P", Help::Action(Action::ToggleSplit)),
    HelpRow::Fixed(
        "Ctrl+Alt+= / Ctrl+Shift+P",
        Help::Action(Action::ToggleKeepOpen),
    ),
    HelpRow::Fixed("Alt+M", Help::Action(Action::ToggleMode)),
    HelpRow::Fixed("Ctrl+K", Help::Action(Action::Menu)),
    HelpRow::Fixed("Ctrl+,", Help::Settings),
    HelpRow::Fixed("Alt+1–9", Help::QuickOpen),
    HelpRow::Fixed("Ctrl+1–9", Help::QuickTab),
    HelpRow::Bound(Binding::Star),
    HelpRow::Bound(Binding::DeleteWord),
    HelpRow::Bound(Binding::DeleteWordForward),
    HelpRow::Bound(Binding::Clear),
    HelpRow::Fixed("← → Home End", Help::Caret),
    HelpRow::Fixed("Delete", Help::DeleteForward),
    HelpRow::Bound(Binding::SelectAll),
    HelpRow::Fixed("Ctrl+X", Help::Cut),
    HelpRow::Fixed(PASTE_KEY, Help::Paste),
    HelpRow::Fixed("Ctrl+Z / Ctrl+Y", Help::UndoRedo),
    HelpRow::Fixed("Ctrl+Shift+← →", Help::WordSelect),
    HelpRow::Fixed("Ctrl+Space / Shift+↑ ↓", Help::Mark),
    HelpRow::Bound(Binding::CaretStart),
    HelpRow::Bound(Binding::CaretEnd),
    HelpRow::Bound(Binding::WordLeft),
    HelpRow::Bound(Binding::WordRight),
    HelpRow::Fixed("Tab", Help::Tab),
    HelpRow::Bound(Binding::HistoryOlder),
    HelpRow::Bound(Binding::HistoryNewer),
    HelpRow::Bound(Binding::NextTab),
    HelpRow::Bound(Binding::PrevTab),
    HelpRow::Bound(Binding::NewTab),
    HelpRow::Bound(Binding::CloseTab),
    HelpRow::Fixed("Ctrl+Shift+PgUp/PgDn", Help::ReorderTab),
    HelpRow::Fixed("click", Help::Click),
    HelpRow::Fixed("double click", Help::DoubleClick),
    HelpRow::Fixed("right-click", Help::Context),
    HelpRow::Fixed("wheel", Help::Wheel),
    HelpRow::Fixed("Ctrl++ / - / 0", Help::Zoom),
    HelpRow::Fixed("F1", Help::Close),
];

/// Number of visible help rows (bound actions with no keys are omitted).
pub fn row_count(bindings: &Bindings) -> usize {
    ROWS.iter()
        .filter(|row| match row {
            HelpRow::Hotkey | HelpRow::Fixed(..) => true,
            HelpRow::Bound(binding) => !bindings.shortcuts_of(*binding).is_empty(),
        })
        .count()
}

/// Format one help row (unbound actions are omitted).
///
/// `hotkey` is the configured global hotkey spelled for display.
pub fn format_row(
    lang: Lang,
    bindings: &Bindings,
    hotkey: &str,
    row: &HelpRow,
) -> Option<(String, String)> {
    let (keys, help) = match row {
        HelpRow::Hotkey => (hotkey.to_string(), Help::OpenClose),
        HelpRow::Fixed(keys, help) => ((*keys).to_string(), *help),
        HelpRow::Bound(binding) => {
            let keys = bindings
                .shortcuts_of(*binding)
                .iter()
                .map(|shortcut| shortcut.spelled())
                .collect::<Vec<_>>()
                .join(" ");
            if keys.is_empty() {
                return None;
            }
            (keys, Help::Binding(*binding))
        }
    };
    Some((keys, help.sentence(lang).to_string()))
}

/// Format help rows from active bindings (unbound actions omitted).
///
/// `hotkey` is the configured global hotkey spelled for display.
pub fn rows(lang: Lang, bindings: &Bindings, hotkey: &str) -> Vec<(String, String)> {
    ROWS.iter()
        .filter_map(|row| format_row(lang, bindings, hotkey, row))
        .collect()
}
