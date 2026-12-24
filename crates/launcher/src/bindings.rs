// SPDX-License-Identifier: AGPL-3.0-only

//! The keys the user binds the field's actions to.
//!
//! The launcher answers to a fixed set of shortcuts — the ones the
//! decoders recognise — and a user whose hands live on other keys can
//! say which shortcut does what. The file carries the answer, and the
//! two faces read it: the window and the terminal do the same thing for
//! the same shortcut, or the same key would mean two things in the same
//! product.
//!
//! # The vocabulary is the launcher's own
//!
//! A shortcut is a name the decoders know ("ctrl+backspace"), not a
//! name the file may invent: a shortcut nobody can press is a binding
//! to nothing. So the file names only the ones that exist, and a name
//! nobody knows is ignored the way every other unknown key is ignored.
//!
//! # The map is the shortcut's, not the action's
//!
//! Two shortcuts can be the same action — `Ctrl+W` and `Ctrl+Backspace`
//! both delete the word — and the file says so in two lines, one for
//! each shortcut. The action does not own a shortcut; the shortcut
//! carries the action. A shortcut the user gave to another action
//! leaves the first one, and an action with no shortcut is an action
//! the user cannot reach — which is their word, and the launcher's
//! business is to obey it.

use alloc::string::{String, ToString as _};
use alloc::vec::Vec;

/// A key with the modifiers held with it.
///
/// The shortcut the field answers to. The name is the file's word for
/// it ("ctrl+backspace") and each face spells it in its own keys: the
/// same shortcut is a virtual-key code on Windows and a keysym on X11.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    /// Ctrl+W.
    CtrlW,
    /// Ctrl+Backspace.
    CtrlBackspace,
    /// Ctrl+Delete.
    CtrlDelete,
    /// Ctrl+U.
    CtrlU,
    /// Ctrl+A.
    CtrlA,
    /// Ctrl+E.
    CtrlE,
    /// Ctrl+Left.
    CtrlLeft,
    /// Ctrl+Right.
    CtrlRight,
    /// Ctrl+Alt+Left — the caret by words, now that Ctrl+Left is a tab.
    CtrlAltLeft,
    /// Ctrl+Alt+Right.
    CtrlAltRight,
    /// Ctrl+Up.
    CtrlUp,
    /// Ctrl+Down.
    CtrlDown,
    /// Ctrl+Page Up — the previous tab.
    CtrlPageUp,
    /// Ctrl+Page Down — the next tab.
    CtrlPageDown,
    /// Ctrl+Tab — the next tab, the way a browser's tabs are walked.
    CtrlTab,
    /// Ctrl+N — the dialog that creates a tab.
    CtrlN,
    /// Ctrl+Alt+Delete — close the active tab.
    ///
    /// The name is the one the user asked for. Windows keeps
    /// `Ctrl+Alt+Delete` for its own secure attention sequence and never
    /// hands it to a window, so on that host the shortcut is a name the
    /// file can carry and the panel can rebind, and nothing else.
    CtrlAltDelete,
    /// Ctrl+D — star the selected file, or take the star away.
    CtrlD,
}

impl Shortcut {
    /// Every shortcut, in the order the file lists them.
    pub const ALL: &'static [Shortcut] = &[
        Shortcut::CtrlW,
        Shortcut::CtrlBackspace,
        Shortcut::CtrlDelete,
        Shortcut::CtrlU,
        Shortcut::CtrlA,
        Shortcut::CtrlE,
        Shortcut::CtrlLeft,
        Shortcut::CtrlRight,
        Shortcut::CtrlAltLeft,
        Shortcut::CtrlAltRight,
        Shortcut::CtrlUp,
        Shortcut::CtrlDown,
        Shortcut::CtrlPageUp,
        Shortcut::CtrlPageDown,
        Shortcut::CtrlTab,
        Shortcut::CtrlN,
        Shortcut::CtrlAltDelete,
        Shortcut::CtrlD,
    ];

    /// The word the file names it by.
    pub fn name(self) -> &'static str {
        match self {
            Shortcut::CtrlW => "ctrl+w",
            Shortcut::CtrlBackspace => "ctrl+backspace",
            Shortcut::CtrlDelete => "ctrl+delete",
            Shortcut::CtrlU => "ctrl+u",
            Shortcut::CtrlA => "ctrl+a",
            Shortcut::CtrlE => "ctrl+e",
            Shortcut::CtrlLeft => "ctrl+left",
            Shortcut::CtrlRight => "ctrl+right",
            Shortcut::CtrlAltLeft => "ctrl+alt+left",
            Shortcut::CtrlAltRight => "ctrl+alt+right",
            Shortcut::CtrlUp => "ctrl+up",
            Shortcut::CtrlDown => "ctrl+down",
            Shortcut::CtrlPageUp => "ctrl+pageup",
            Shortcut::CtrlPageDown => "ctrl+pagedown",
            Shortcut::CtrlTab => "ctrl+tab",
            Shortcut::CtrlN => "ctrl+n",
            Shortcut::CtrlAltDelete => "ctrl+alt+delete",
            Shortcut::CtrlD => "ctrl+d",
        }
    }

    /// The shortcut a word names, if the word names one.
    ///
    /// The comparison is exact: the file's spelling is the launcher's,
    /// and a word nobody knows is a line nobody wrote.
    pub fn named(word: &str) -> Option<Shortcut> {
        let word = word.trim();
        Shortcut::ALL
            .iter()
            .copied()
            .find(|shortcut| shortcut.name() == word)
    }

    /// The shortcut as the screen spells it.
    ///
    /// The file's word is the launcher's ("ctrl+backspace") and the
    /// screen's is the user's ("Ctrl+Backspace"): the same shortcut has
    /// two spellings, one for the file and one for the person reading
    /// the help.
    pub fn spelled(self) -> &'static str {
        match self {
            Shortcut::CtrlW => "Ctrl+W",
            Shortcut::CtrlBackspace => "Ctrl+Backspace",
            Shortcut::CtrlDelete => "Ctrl+Delete",
            Shortcut::CtrlU => "Ctrl+U",
            Shortcut::CtrlA => "Ctrl+A",
            Shortcut::CtrlE => "Ctrl+E",
            Shortcut::CtrlLeft => "Ctrl+←",
            Shortcut::CtrlRight => "Ctrl+→",
            Shortcut::CtrlAltLeft => "Ctrl+Alt+←",
            Shortcut::CtrlAltRight => "Ctrl+Alt+→",
            Shortcut::CtrlUp => "Ctrl+↑",
            Shortcut::CtrlDown => "Ctrl+↓",
            Shortcut::CtrlPageUp => "Ctrl+Page Up",
            Shortcut::CtrlPageDown => "Ctrl+Page Down",
            Shortcut::CtrlTab => "Ctrl+Tab",
            Shortcut::CtrlN => "Ctrl+N",
            Shortcut::CtrlAltDelete => "Ctrl+Alt+Delete",
            Shortcut::CtrlD => "Ctrl+D",
        }
    }
}

/// What a shortcut does in the field.
///
/// The field's own actions: the deletions, the caret and the history.
/// The launcher's verbs — opening, previewing, the menu — are not here:
/// they are the actions of a result, and they are listed in one place
/// on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    /// Delete the word before the caret.
    DeleteWord,
    /// Delete the word after the caret.
    DeleteWordForward,
    /// Empty the field.
    Clear,
    /// Select all text in the field.
    SelectAll,
    /// The caret to the start of the field.
    CaretStart,
    /// The caret to the end of the field.
    CaretEnd,
    /// The caret to the start of the word before it.
    WordLeft,
    /// The caret to the end of the word after it.
    WordRight,
    /// The query used before this one.
    HistoryOlder,
    /// The query used after it.
    HistoryNewer,
    /// The next tab: the strip is a ring, so the last tab's next is the
    /// first.
    NextTab,
    /// The previous tab.
    PrevTab,
    /// Open the dialog that creates a tab.
    NewTab,
    /// Close the active tab.
    CloseTab,
    /// Star the selected file, or take the star away.
    ///
    /// The one action here that is not the field's own: it acts on the
    /// result under the mark, and the star it writes is the user's word
    /// about a file ([`crate::stars::Stars`]).
    Star,
}

impl Binding {
    /// Every binding, in the order the file lists them.
    pub const ALL: &'static [Binding] = &[
        Binding::DeleteWord,
        Binding::DeleteWordForward,
        Binding::Clear,
        Binding::SelectAll,
        Binding::CaretStart,
        Binding::CaretEnd,
        Binding::WordLeft,
        Binding::WordRight,
        Binding::HistoryOlder,
        Binding::HistoryNewer,
        Binding::NextTab,
        Binding::PrevTab,
        Binding::NewTab,
        Binding::CloseTab,
        Binding::Star,
    ];

    /// The word the file names it by.
    pub fn name(self) -> &'static str {
        match self {
            Binding::DeleteWord => "delete-word",
            Binding::DeleteWordForward => "delete-word-forward",
            Binding::Clear => "clear",
            Binding::SelectAll => "select-all",
            Binding::CaretStart => "caret-start",
            Binding::CaretEnd => "caret-end",
            Binding::WordLeft => "word-left",
            Binding::WordRight => "word-right",
            Binding::HistoryOlder => "history-older",
            Binding::HistoryNewer => "history-newer",
            Binding::NextTab => "next-tab",
            Binding::PrevTab => "prev-tab",
            Binding::NewTab => "new-tab",
            Binding::CloseTab => "close-tab",
            Binding::Star => "star",
        }
    }

    /// The binding a word names, if the word names one.
    pub fn named(word: &str) -> Option<Binding> {
        let word = word.trim();
        Binding::ALL
            .iter()
            .copied()
            .find(|binding| binding.name() == word)
    }
}

/// What every shortcut does.
///
/// The table is the user's: the file says which shortcut does what, and
/// the launcher does what the file says. A shortcut with no action does
/// nothing — the key is the user's, and a key that does nothing and
/// says nothing is a key the user presses again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bindings {
    /// What each shortcut does; `None` is a shortcut that does nothing.
    actions: [Option<Binding>; Shortcut::ALL.len()],
}

impl Default for Bindings {
    fn default() -> Bindings {
        let mut actions = [None; Shortcut::ALL.len()];
        for (shortcut, binding) in [
            (Shortcut::CtrlW, Binding::DeleteWord),
            (Shortcut::CtrlBackspace, Binding::DeleteWord),
            (Shortcut::CtrlDelete, Binding::DeleteWordForward),
            (Shortcut::CtrlU, Binding::Clear),
            (Shortcut::CtrlA, Binding::SelectAll),
            (Shortcut::CtrlE, Binding::CaretEnd),
            (Shortcut::CtrlAltLeft, Binding::WordLeft),
            (Shortcut::CtrlAltRight, Binding::WordRight),
            (Shortcut::CtrlLeft, Binding::PrevTab),
            (Shortcut::CtrlRight, Binding::NextTab),
            (Shortcut::CtrlTab, Binding::NextTab),
            (Shortcut::CtrlUp, Binding::HistoryOlder),
            (Shortcut::CtrlDown, Binding::HistoryNewer),
            (Shortcut::CtrlPageDown, Binding::NextTab),
            (Shortcut::CtrlPageUp, Binding::PrevTab),
            (Shortcut::CtrlN, Binding::NewTab),
            (Shortcut::CtrlAltDelete, Binding::CloseTab),
            (Shortcut::CtrlD, Binding::Star),
        ] {
            let at = Shortcut::ALL
                .iter()
                .position(|known| *known == shortcut)
                .expect("the shortcut is one of them");
            actions[at] = Some(binding);
        }
        Bindings { actions }
    }
}

impl Bindings {
    /// What a shortcut does.
    ///
    /// `None` when the shortcut does nothing: the user gave it away, or
    /// it was never bound.
    pub fn action_of(&self, shortcut: Shortcut) -> Option<Binding> {
        let at = Shortcut::ALL
            .iter()
            .position(|known| *known == shortcut)
            .expect("the shortcut is one of them");
        self.actions[at]
    }

    /// Bind a shortcut to an action.
    ///
    /// The shortcut leaves whatever it did before, and the action keeps
    /// the other shortcuts it had: two shortcuts can be the same action,
    /// and a user who gives one of them away means that one.
    pub fn bind(&mut self, shortcut: Shortcut, binding: Binding) {
        let at = Shortcut::ALL
            .iter()
            .position(|known| *known == shortcut)
            .expect("the shortcut is one of them");
        self.actions[at] = Some(binding);
    }

    /// Leave a shortcut doing nothing.
    pub fn unbind(&mut self, shortcut: Shortcut) {
        let at = Shortcut::ALL
            .iter()
            .position(|known| *known == shortcut)
            .expect("the shortcut is one of them");
        self.actions[at] = None;
    }

    /// The shortcuts that do a binding, in the order the file lists them.
    ///
    /// The list is the user's: a key the user gave to another action is
    /// not named as this one's. The caller spells each shortcut in the
    /// way it needs it — the screen's way for the help, the file's way
    /// for the settings.
    pub fn shortcuts_of(&self, binding: Binding) -> Vec<Shortcut> {
        Shortcut::ALL
            .iter()
            .copied()
            .filter(|shortcut| self.action_of(*shortcut) == Some(binding))
            .collect()
    }

    /// The lines the file carries: the shortcut and what it does.
    ///
    /// One line per shortcut that does something, in the order the
    /// shortcuts are listed, so the file a person reads is the file the
    /// launcher wrote.
    pub fn render(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for shortcut in Shortcut::ALL {
            if let Some(binding) = self.action_of(*shortcut) {
                out.push((shortcut.name().to_string(), binding.name().to_string()));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    /// The defaults: the tabs on the keys a browser walks its tabs with,
    /// and the caret's words on the keys that were left.
    ///
    /// `Ctrl+W` and `Ctrl+Backspace` both delete the word. The tabs are
    /// `Ctrl+Tab`, `Ctrl+→` and `Ctrl+Page Down` forwards and `Ctrl+←` and
    /// `Ctrl+Page Up` back; the words moved to `Ctrl+Alt+←` and
    /// `Ctrl+Alt+→`; the dialog that creates a tab is `Ctrl+N` and the
    /// close is `Ctrl+Alt+Delete`.
    #[test]
    fn the_defaults_are_the_tabs_keys_and_the_words_keys() {
        let bindings = Bindings::default();
        assert_eq!(
            bindings.action_of(Shortcut::CtrlBackspace),
            Some(Binding::DeleteWord)
        );
        assert_eq!(
            bindings.action_of(Shortcut::CtrlW),
            Some(Binding::DeleteWord)
        );
        assert_eq!(
            bindings.action_of(Shortcut::CtrlDelete),
            Some(Binding::DeleteWordForward)
        );
        assert_eq!(bindings.action_of(Shortcut::CtrlU), Some(Binding::Clear));
        assert_eq!(
            bindings.action_of(Shortcut::CtrlA),
            Some(Binding::SelectAll)
        );
        assert_eq!(bindings.action_of(Shortcut::CtrlE), Some(Binding::CaretEnd));
        assert_eq!(
            bindings.action_of(Shortcut::CtrlAltLeft),
            Some(Binding::WordLeft)
        );
        assert_eq!(
            bindings.action_of(Shortcut::CtrlAltRight),
            Some(Binding::WordRight)
        );
        assert_eq!(
            bindings.action_of(Shortcut::CtrlUp),
            Some(Binding::HistoryOlder)
        );
        assert_eq!(
            bindings.action_of(Shortcut::CtrlDown),
            Some(Binding::HistoryNewer)
        );
        assert_eq!(
            bindings.action_of(Shortcut::CtrlLeft),
            Some(Binding::PrevTab)
        );
        assert_eq!(
            bindings.action_of(Shortcut::CtrlRight),
            Some(Binding::NextTab)
        );
        assert_eq!(
            bindings.action_of(Shortcut::CtrlTab),
            Some(Binding::NextTab)
        );
        assert_eq!(
            bindings.action_of(Shortcut::CtrlPageDown),
            Some(Binding::NextTab)
        );
        assert_eq!(
            bindings.action_of(Shortcut::CtrlPageUp),
            Some(Binding::PrevTab)
        );
        assert_eq!(bindings.action_of(Shortcut::CtrlN), Some(Binding::NewTab));
        assert_eq!(
            bindings.action_of(Shortcut::CtrlAltDelete),
            Some(Binding::CloseTab)
        );
    }

    /// The star is on `Ctrl+D`, and the file's word for both is the
    /// launcher's own: a shortcut the decoders do not know is a binding to
    /// nothing, and a binding nobody can name is a row nobody can reach.
    #[test]
    fn the_star_is_on_ctrl_d_and_both_are_named() {
        let bindings = Bindings::default();
        assert_eq!(
            bindings.action_of(Shortcut::CtrlD),
            Some(Binding::Star),
            "the default table binds it"
        );
        assert_eq!(Shortcut::CtrlD.name(), "ctrl+d");
        assert_eq!(Shortcut::CtrlD.spelled(), "Ctrl+D");
        assert_eq!(Shortcut::named("ctrl+d"), Some(Shortcut::CtrlD));
        assert_eq!(Binding::Star.name(), "star");
        assert_eq!(Binding::named("star"), Some(Binding::Star));
        assert_eq!(
            bindings.shortcuts_of(Binding::Star),
            vec![Shortcut::CtrlD],
            "and it is the only key that does it"
        );
    }

    /// A shortcut the user gave to another action leaves the first one.
    #[test]
    fn a_shortcut_given_away_leaves_the_action_it_had() {
        let mut bindings = Bindings::default();
        bindings.bind(Shortcut::CtrlU, Binding::DeleteWord);
        assert_eq!(
            bindings.action_of(Shortcut::CtrlU),
            Some(Binding::DeleteWord)
        );
        // And the action keeps the other shortcut it had.
        assert_eq!(
            bindings.action_of(Shortcut::CtrlW),
            Some(Binding::DeleteWord)
        );
    }

    /// A shortcut with nothing bound to it does nothing.
    #[test]
    fn a_shortcut_with_nothing_bound_to_it_does_nothing() {
        let mut bindings = Bindings::default();
        bindings.unbind(Shortcut::CtrlU);
        assert_eq!(bindings.action_of(Shortcut::CtrlU), None);
    }

    /// The names are the file's words, and they are read back.
    #[test]
    fn the_names_are_read_back() {
        assert_eq!(
            Shortcut::named("ctrl+backspace"),
            Some(Shortcut::CtrlBackspace)
        );
        assert_eq!(Binding::named("delete-word"), Some(Binding::DeleteWord));
        assert_eq!(Binding::SelectAll.name(), "select-all");
        assert_eq!(Binding::named("select-all"), Some(Binding::SelectAll));
        // A word nobody knows names nothing.
        assert_eq!(Shortcut::named("ctrl+shift+k"), None);
        assert_eq!(Binding::named("delete-everything"), None);
        // And the spelling is the one the file uses.
        assert_eq!(Shortcut::CtrlDelete.name(), "ctrl+delete");
    }

    /// The help's list names every shortcut that does something.
    #[test]
    fn the_shortcuts_of_a_binding_are_the_ones_the_file_lists() {
        let bindings = Bindings::default();
        assert_eq!(
            bindings.shortcuts_of(Binding::DeleteWord),
            vec![Shortcut::CtrlW, Shortcut::CtrlBackspace],
            "the two spellings of one action"
        );
        assert_eq!(bindings.shortcuts_of(Binding::Clear), vec![Shortcut::CtrlU]);
    }
}
