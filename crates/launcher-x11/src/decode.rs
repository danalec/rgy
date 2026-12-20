// SPDX-License-Identifier: Apache-2.0

//! A keysym is a key: the byte-level decision.
//!
//! X11 reports a **KeySym** — a number the server's keyboard map chose —
//! and a modifier mask. The window driver knows a [`Key`], not a keysym,
//! and the translation is a decision about numbers. It is here, un-gated
//! by `target_os`, so the host that cannot open an X display can still
//! prove that Ctrl+V is a paste and that a Portuguese `ç` is a character.
//!
//! Two rules are worth saying: the control letters are read **before**
//! the characters (a Ctrl+C is a copy, not a `c` in the field), and a
//! keysym that names no character answers `None` — a modifier on its own
//! is not a key the field sees.

use rgy_launcher::TapKey;

use crate::keys as x;
use crate::types::Key;

/// The Control bit of the X11 modifier mask.
pub fn ctrl_of(state: u32) -> bool {
    state & x::ControlMask != 0
}

/// Whether the Shift bit of the mask is set.
pub fn shift_of(state: u32) -> bool {
    state & x::ShiftMask != 0
}

/// Whether the Alt bit of the mask is set.
///
/// `Mod1` is Alt on the keyboards this was measured on and `Mod4` is the
/// Super key, which the window manager answers; both are read here so that
/// the press and the key paths agree about what "Alt is down" means.
pub fn alt_of(state: u32) -> bool {
    state & (x::Mod1Mask | x::Mod4Mask) != 0
}

/// The modifier a keysym belongs to, if it is a modifier key at all.
///
/// X11 reports one idea three ways — the generic key and a left and a
/// right one — and the double-tap hotkey answers to whichever of them
/// the user's hand found.
pub fn modifier_of(keysym: u64) -> Option<TapKey> {
    match keysym {
        x::XK_Control_L | x::XK_Control_R => Some(TapKey::Ctrl),
        x::XK_Alt_L | x::XK_Alt_R => Some(TapKey::Alt),
        x::XK_Shift_L | x::XK_Shift_R => Some(TapKey::Shift),
        _ => None,
    }
}

/// A keysym that names a character, as that character.
///
/// Latin-1 keysyms are the byte itself; X11's Unicode keysyms carry the
/// codepoint above `0x0100_0000`. Anything else — a function key, a
/// modifier, a dead key — names no character.
pub fn character_of(keysym: u64) -> Option<char> {
    if (0x20..=0x7e).contains(&keysym) || (0xa0..=0xff).contains(&keysym) {
        return char::from_u32(keysym as u32);
    }
    if (0x0100_0000..=0x0110_ffff).contains(&keysym) {
        return char::from_u32((keysym - 0x0100_0000) as u32);
    }
    None
}

/// A printable key, with the modifiers Xlib has already applied.
///
/// `XLookupKeysym(event, 0)` is always the **unshifted** level, so
/// `Shift+.` reads as `XK_period` there and `>` never reaches the field —
/// which made every `>` command (settings, menu, preview) unreachable on
/// X11. `XLookupString` applies Shift, Caps Lock and AltGr and returns the
/// actual bytes; this is the pure decision that prefers those bytes over
/// the bare keysym, so it can be tested on a host with no display.
///
/// `text` is empty for a key that spells nothing (Return, an arrow, a
/// modifier), and those fall back to [`key_of`]. Control and Alt keep the
/// keysym path: a Ctrl+C is a command, not a control character, and an
/// Alt+letter belongs to the window manager.
pub fn typed_key(keysym: u64, ctrl: bool, shift: bool, alt: bool, text: &[u8]) -> Option<Key> {
    if keysym == x::XK_Return {
        return enter_of(ctrl, shift, alt);
    }
    // The arrows with Shift extend the field's selection. They are read
    // here and not in `key_of`, which is given the control bit alone:
    // the shift is the modifier this table needs and that one does not.
    if shift && !ctrl && !alt {
        match keysym {
            x::XK_Left => return Some(Key::ShiftLeft),
            x::XK_Right => return Some(Key::ShiftRight),
            x::XK_Up => return Some(Key::ShiftUp),
            x::XK_Down => return Some(Key::ShiftDown),
            x::XK_Home => return Some(Key::ShiftHome),
            x::XK_End => return Some(Key::ShiftEnd),
            x::XK_Tab | x::XK_ISO_Left_Tab => return Some(Key::ShiftTab),
            _ => {}
        }
    }
    if keysym == x::XK_ISO_Left_Tab && !ctrl && !alt {
        return Some(Key::ShiftTab);
    }
    if ctrl && shift && !alt {
        match keysym {
            x::XK_Left => return Some(Key::CtrlShiftLeft),
            x::XK_Right => return Some(Key::CtrlShiftRight),
            x::XK_Page_Up => return Some(Key::CtrlShiftPageUp),
            x::XK_Page_Down => return Some(Key::CtrlShiftPageDown),
            k if k == u64::from(b'z') || k == u64::from(b'Z') => return Some(Key::CtrlShiftZ),
            k if k == u64::from(b't') || k == u64::from(b'T') => return Some(Key::CtrlShiftT),
            k if k == u64::from(b'c') || k == u64::from(b'C') => return Some(Key::CtrlShiftC),
            k if k == u64::from(b'l') || k == u64::from(b'L') => return Some(Key::CtrlShiftL),
            k if k == u64::from(b'p') || k == u64::from(b'P') => return Some(Key::CtrlShiftP),
            _ => {
                if let Some(combo) = raw_combo(keysym, true, false, true) {
                    return Some(combo);
                }
            }
        }
    }
    if ctrl && !alt && !shift && (u64::from(b'1')..=u64::from(b'9')).contains(&keysym) {
        return Some(Key::CtrlDigit((keysym as u8) - b'0'));
    }
    if alt && !ctrl && (u64::from(b'1')..=u64::from(b'9')).contains(&keysym) {
        return Some(Key::AltDigit((keysym as u8) - b'0'));
    }
    if alt && !ctrl {
        if keysym == u64::from(b'm') || keysym == u64::from(b'M') {
            return Some(Key::AltM);
        }
        if keysym == u64::from(b'p') || keysym == u64::from(b'P') {
            return Some(Key::AltP);
        }
    }
    if let (false, false, Some(&byte)) = (ctrl, alt, text.first()) {
        // `XLookupString` hands back Latin-1 bytes. Latin-1 is the
        // first 256 Unicode codepoints, so the byte *is* the char.
        // A control byte (below the space, or DEL) is not text at all.
        if (0x20..=0x7e).contains(&byte) || byte >= 0xa0 {
            return char::from_u32(byte as u32).map(Key::Char);
        }
    }
    match key_of(keysym, ctrl, alt) {
        Some(Key::RawCombo { mut modifiers, key }) => {
            if shift {
                modifiers |= rgy_launcher::settings::mods::SHIFT;
            }
            Some(Key::RawCombo { modifiers, key })
        }
        other => other,
    }
}

/// What Return means with the modifiers held.
///
/// Plain Return opens, Ctrl+Return opens/submits (or inserts a newline when
/// configured), Shift+Return expands input (or is ignored when not configured),
/// and Ctrl+Alt+Return is **nothing**.
pub fn enter_of(ctrl: bool, shift: bool, alt: bool) -> Option<Key> {
    if alt && !ctrl {
        Some(Key::AltEnter)
    } else if ctrl && !alt {
        Some(Key::CtrlEnter)
    } else if ctrl {
        None
    } else if shift {
        Some(Key::ShiftEnter)
    } else {
        Some(Key::Enter)
    }
}

/// Turn a keysym and a modifier mask into the launcher's own key.
///
/// `None` says the event is not a key the field sees: a modifier press, a
/// function key, or a dead key. The pump drops those rather than asking
/// the daemon a question nobody asked.
///
/// `alt` is a parameter and not a bit read out of the event here: a
/// Ctrl+Alt combination is its own key, and it is answered **before** the
/// Ctrl-only arm — Ctrl+Alt+Left walks a word and Ctrl+Left is a tab, and a
/// reader that took the second arm first would answer the first. What each
/// key *does* is the driver's; this is which key the keysym is.
pub fn key_of(keysym: u64, ctrl: bool, alt: bool) -> Option<Key> {
    Some(match keysym {
        x::XK_BackSpace if ctrl => Key::CtrlBackspace,
        x::XK_BackSpace => Key::Backspace,
        x::XK_Delete if ctrl && alt => Key::CtrlAltDelete,
        x::XK_Delete if ctrl => Key::CtrlDelete,
        x::XK_Delete => Key::Delete,
        x::XK_Left if ctrl && alt => Key::CtrlAltLeft,
        x::XK_Left if ctrl => Key::CtrlLeft,
        x::XK_Left => Key::Left,
        x::XK_Right if ctrl && alt => Key::CtrlAltRight,
        x::XK_Right if ctrl => Key::CtrlRight,
        x::XK_Right => Key::Right,
        x::XK_Up if ctrl => Key::CtrlUp,
        x::XK_Up => Key::Up,
        x::XK_Down if ctrl => Key::CtrlDown,
        x::XK_Down => Key::Down,
        x::XK_Home if ctrl => Key::CtrlHome,
        x::XK_Home => Key::Home,
        x::XK_End if ctrl => Key::CtrlEnd,
        x::XK_End => Key::End,
        x::XK_Page_Up if ctrl => Key::CtrlPageUp,
        x::XK_Page_Up => Key::PageUp,
        x::XK_Page_Down if ctrl => Key::CtrlPageDown,
        x::XK_Page_Down => Key::PageDown,
        // Return decodes via `enter_of`; Shift is `typed_key`'s to read.
        x::XK_Return => return enter_of(ctrl, false, alt),
        x::XK_Escape => Key::Esc,
        x::XK_F1 => Key::F1,
        x::XK_Tab if ctrl => Key::CtrlTab,
        x::XK_ISO_Left_Tab => Key::ShiftTab,
        x::XK_Tab => Key::Tab,
        k if ctrl && !alt && k == x::XK_space => Key::CtrlSpace,
        k if ctrl && !alt && k == u64::from(b',') => Key::CtrlComma,
        k if ctrl && !alt && (k == x::XK_plus || k == x::XK_equal || k == x::XK_KP_Add) => {
            Key::CtrlPlus
        }
        k if ctrl
            && !alt
            && (k == x::XK_minus || k == x::XK_underscore || k == x::XK_KP_Subtract) =>
        {
            Key::CtrlMinus
        }
        k if ctrl && !alt && (k == x::XK_0 || k == x::XK_KP_0 || k == x::XK_KP_Insert) => {
            Key::CtrlZero
        }
        k if ctrl && alt && (k == u64::from(b'c') || k == u64::from(b'C')) => Key::CtrlAltC,
        k if ctrl && alt && (k == u64::from(b't') || k == u64::from(b'T')) => Key::CtrlAltT,
        // A modifier is not a key, and a function key is not either.
        x::XK_Control_L
        | x::XK_Control_R
        | x::XK_Alt_L
        | x::XK_Alt_R
        | x::XK_Shift_L
        | x::XK_Shift_R
        | x::XK_Super_L
        | x::XK_Super_R => return None,
        _ if ctrl && !alt => match control_letter(keysym) {
            Some(k) => k,
            None => raw_combo(keysym, ctrl, alt, false)?,
        },
        _ if ctrl || alt => raw_combo(keysym, ctrl, alt, false)?,
        _ => Key::Char(character_of(keysym)?),
    })
}

/// The control letters the launcher owns, and only those.
fn control_letter(keysym: u64) -> Option<Key> {
    // The keyboard map may hand the upper case when Shift is held with
    // Control; both spellings are the same key.
    let letter = match keysym {
        k if k == u64::from(b'c') || k == u64::from(b'C') => Key::CtrlC,
        k if k == u64::from(b's') || k == u64::from(b'S') => Key::CtrlS,
        k if k == u64::from(b'o') || k == u64::from(b'O') => Key::CtrlO,
        k if k == u64::from(b'x') || k == u64::from(b'X') => Key::CtrlX,
        k if k == u64::from(b'v') || k == u64::from(b'V') => Key::CtrlV,
        k if k == u64::from(b'z') || k == u64::from(b'Z') => Key::CtrlZ,
        k if k == u64::from(b'y') || k == u64::from(b'Y') => Key::CtrlY,
        k if k == u64::from(b'p') || k == u64::from(b'P') => Key::CtrlP,
        k if k == u64::from(b'k') || k == u64::from(b'K') => Key::CtrlK,
        k if k == u64::from(b'w') || k == u64::from(b'W') => Key::CtrlW,
        k if k == u64::from(b'u') || k == u64::from(b'U') => Key::CtrlU,
        k if k == u64::from(b'a') || k == u64::from(b'A') => Key::CtrlA,
        k if k == u64::from(b'e') || k == u64::from(b'E') => Key::CtrlE,
        k if k == u64::from(b'f') || k == u64::from(b'F') => Key::CtrlF,
        k if k == u64::from(b'n') || k == u64::from(b'N') => Key::CtrlN,
        k if k == u64::from(b'd') || k == u64::from(b'D') => Key::CtrlD,
        _ => return None,
    };
    Some(letter)
}

/// Map common X11 keysyms to Win32 virtual-key codes for [`Key::RawCombo`].
fn keysym_to_vk(keysym: u64) -> Option<u32> {
    match keysym {
        k if (u64::from(b'a')..=u64::from(b'z')).contains(&k) => Some((k - 32) as u32),
        k if (u64::from(b'A')..=u64::from(b'Z')).contains(&k) => Some(k as u32),
        k if (u64::from(b'0')..=u64::from(b'9')).contains(&k) => Some(k as u32),
        0x20 => Some(0x20),
        0x60 | 0x7e => Some(0xC0),
        0x2f => Some(0xBF),
        0xffbe..=0xffc9 => Some(0x70 + (keysym - 0xffbe) as u32),
        _ => None,
    }
}

fn raw_combo(keysym: u64, ctrl: bool, alt: bool, shift: bool) -> Option<Key> {
    let key = keysym_to_vk(keysym)?;
    let mut modifiers = 0u8;
    if alt {
        modifiers |= rgy_launcher::settings::mods::ALT;
    }
    if ctrl {
        modifiers |= rgy_launcher::settings::mods::CONTROL;
    }
    if shift {
        modifiers |= rgy_launcher::settings::mods::SHIFT;
    }
    if modifiers == 0 {
        return None;
    }
    Some(Key::RawCombo { modifiers, key })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Shift+.` is `>`: the unshifted keysym says `.`, but Xlib's own
    /// string says `>` and that is what a `>` command needs.
    #[test]
    fn a_shifted_period_is_the_command_prefix() {
        assert_eq!(
            typed_key(u64::from(b'.'), false, true, false, b">"),
            Some(Key::Char('>'))
        );
    }

    /// Shift on a letter is still a letter, and a plain key with no text
    /// keeps the keysym's answer.
    #[test]
    fn shifted_letters_and_plain_keys_keep_their_spelling() {
        assert_eq!(
            typed_key(u64::from(b'a'), false, true, false, b"A"),
            Some(Key::Char('A'))
        );
        assert_eq!(
            typed_key(u64::from(b'r'), false, false, false, b"r"),
            Some(Key::Char('r'))
        );
        assert_eq!(
            typed_key(u64::from(b'r'), false, false, false, b""),
            Some(Key::Char('r'))
        );
    }

    /// A Ctrl combination is a command even though XLookupString would
    /// hand back a control byte; Alt belongs to the window manager.
    #[test]
    fn control_and_alt_keep_the_keysym_path() {
        assert_eq!(
            typed_key(u64::from(b'c'), true, false, false, &[0x03]),
            Some(Key::CtrlC)
        );
        assert_eq!(
            typed_key(u64::from(b'x'), false, false, true, b"x"),
            Some(Key::RawCombo {
                modifiers: rgy_launcher::settings::mods::ALT,
                key: u32::from(b'X'),
            })
        );
    }

    /// Return and the arrows spell no text, so the keysym decides.
    #[test]
    fn a_key_that_spells_nothing_falls_back_to_the_keysym() {
        assert_eq!(
            typed_key(x::XK_Return, false, false, false, b""),
            Some(Key::Enter)
        );
        assert_eq!(
            typed_key(x::XK_Left, false, false, false, b""),
            Some(Key::Left)
        );
        assert_eq!(
            typed_key(x::XK_BackSpace, false, false, false, b""),
            Some(Key::Backspace)
        );
    }

    /// A Latin-1 byte is a character, not a control byte.
    #[test]
    fn a_latin1_letter_survives_the_lookup() {
        assert_eq!(
            typed_key(0xe7, false, false, false, &[0xe7]),
            Some(Key::Char('ç'))
        );
    }
    /// The arrows, Home, End and the pages are the model's own keys.
    #[test]
    fn the_navigation_keys_are_the_models_keys() {
        for (sym, key) in [
            (x::XK_Left, Key::Left),
            (x::XK_Right, Key::Right),
            (x::XK_Up, Key::Up),
            (x::XK_Down, Key::Down),
            (x::XK_Home, Key::Home),
            (x::XK_End, Key::End),
            (x::XK_Page_Up, Key::PageUp),
            (x::XK_Page_Down, Key::PageDown),
        ] {
            assert_eq!(key_of(sym, false, false), Some(key));
        }
    }

    /// Enter opens, Ctrl+Enter opens/submits, Shift+Enter expands input,
    /// Alt+Enter runs alternative submit, and Ctrl+Alt+Enter is nothing.
    #[test]
    fn enter_is_plain_shifted_alt_and_nothing_with_control() {
        let enter = |ctrl, shift, alt| typed_key(x::XK_Return, ctrl, shift, alt, b"\r");
        assert_eq!(enter(false, false, false), Some(Key::Enter));
        assert_eq!(enter(false, true, false), Some(Key::ShiftEnter));
        assert_eq!(enter(false, false, true), Some(Key::AltEnter));
        assert_eq!(enter(true, false, false), Some(Key::CtrlEnter));
        assert_eq!(enter(true, true, false), Some(Key::CtrlEnter));
        assert_eq!(enter(true, false, true), None);
        assert_eq!(key_of(x::XK_Return, false, false), Some(Key::Enter));
        assert_eq!(key_of(x::XK_Return, true, false), Some(Key::CtrlEnter));
    }

    #[test]
    fn qol_navigation_and_mode_keys_decode() {
        assert_eq!(
            typed_key(x::XK_Up, false, true, false, b""),
            Some(Key::ShiftUp)
        );
        assert_eq!(
            typed_key(x::XK_Down, false, true, false, b""),
            Some(Key::ShiftDown)
        );
        assert_eq!(
            typed_key(u64::from(b'm'), false, false, true, b""),
            Some(Key::AltM)
        );
        assert_eq!(
            typed_key(u64::from(b'p'), false, false, true, b""),
            Some(Key::AltP)
        );
        assert_eq!(
            typed_key(x::XK_space, true, false, false, b""),
            Some(Key::CtrlSpace)
        );
    }

    /// The control letters are actions, not characters.
    #[test]
    fn the_control_letters_are_actions_not_characters() {
        for (c, key) in [
            (b'c', Key::CtrlC),
            (b'v', Key::CtrlV),
            (b'p', Key::CtrlP),
            (b'k', Key::CtrlK),
            (b'w', Key::CtrlW),
            (b'u', Key::CtrlU),
            (b'a', Key::CtrlA),
            (b'e', Key::CtrlE),
            (b'x', Key::CtrlX),
            (b'y', Key::CtrlY),
            (b'z', Key::CtrlZ),
        ] {
            assert_eq!(key_of(c as u64, true, false), Some(key));
            assert_eq!(
                key_of(c.to_ascii_uppercase() as u64, true, false),
                Some(key)
            );
        }
        assert_eq!(
            key_of(b'q' as u64, true, false),
            Some(Key::RawCombo {
                modifiers: rgy_launcher::settings::mods::CONTROL,
                key: u32::from(b'Q'),
            })
        );
        assert_eq!(
            typed_key(x::XK_Left, true, true, false, b""),
            Some(Key::CtrlShiftLeft)
        );
        assert_eq!(
            typed_key(x::XK_Right, true, true, false, b""),
            Some(Key::CtrlShiftRight)
        );
        assert_eq!(
            typed_key(u64::from(b'Z'), true, true, false, b""),
            Some(Key::CtrlShiftZ)
        );
    }

    /// Ctrl+A and Ctrl+E are the caret's home and end, and Ctrl with the
    /// arrows is the walk by words; the plain arrows are one character.
    #[test]
    fn the_control_letters_and_arrows_are_the_caret_s_keys() {
        for (c, key) in [(b'a', Key::CtrlA), (b'e', Key::CtrlE)] {
            assert_eq!(key_of(c as u64, true, false), Some(key));
            assert_eq!(
                key_of(c.to_ascii_uppercase() as u64, true, false),
                Some(key)
            );
        }
        assert_eq!(key_of(x::XK_Left, true, false), Some(Key::CtrlLeft));
        assert_eq!(key_of(x::XK_Right, true, false), Some(Key::CtrlRight));
        assert_eq!(key_of(x::XK_Left, false, false), Some(Key::Left));
        assert_eq!(key_of(x::XK_Right, false, false), Some(Key::Right));
        // Ctrl with Up and Down walks the queries the user used; alone,
        // the arrows move the selection.
        assert_eq!(key_of(x::XK_Up, true, false), Some(Key::CtrlUp));
        assert_eq!(key_of(x::XK_Down, true, false), Some(Key::CtrlDown));
        assert_eq!(key_of(x::XK_Up, false, false), Some(Key::Up));
        assert_eq!(key_of(x::XK_Down, false, false), Some(Key::Down));
        // The letters alone are characters in the field.
        assert_eq!(key_of(b'a' as u64, false, false), Some(Key::Char('a')));
        assert_eq!(key_of(b'e' as u64, false, false), Some(Key::Char('e')));
    }

    /// Ctrl with the pages walks the tabs; the plain pages stay the list's.
    #[test]
    fn control_with_the_pages_is_the_tabs() {
        assert_eq!(key_of(x::XK_Page_Up, true, false), Some(Key::CtrlPageUp));
        assert_eq!(
            key_of(x::XK_Page_Down, true, false),
            Some(Key::CtrlPageDown)
        );
        assert_eq!(key_of(x::XK_Page_Up, false, false), Some(Key::PageUp));
        assert_eq!(key_of(x::XK_Page_Down, false, false), Some(Key::PageDown));
        // The pages spell no text, so the keysym decides there too.
        assert_eq!(
            typed_key(x::XK_Page_Up, true, false, false, b""),
            Some(Key::CtrlPageUp)
        );
        assert_eq!(
            typed_key(x::XK_Page_Down, false, false, false, b""),
            Some(Key::PageDown)
        );
    }

    /// Ctrl+Backspace and Ctrl+Delete are word deletions; plain ones are not.
    #[test]
    fn the_control_deletions_are_their_own_keys() {
        assert_eq!(
            key_of(x::XK_BackSpace, true, false),
            Some(Key::CtrlBackspace)
        );
        assert_eq!(key_of(x::XK_BackSpace, false, false), Some(Key::Backspace));
        assert_eq!(key_of(x::XK_Delete, true, false), Some(Key::CtrlDelete));
        assert_eq!(key_of(x::XK_Delete, false, false), Some(Key::Delete));
        assert_eq!(
            typed_key(x::XK_BackSpace, true, false, false, &[0x08]),
            Some(Key::CtrlBackspace)
        );
    }

    /// The same letter without Control is a character in the field.
    #[test]
    fn a_letter_without_control_is_a_character() {
        assert_eq!(key_of(b'v' as u64, false, false), Some(Key::Char('v')));
        assert_eq!(key_of(b'C' as u64, false, false), Some(Key::Char('C')));
    }

    /// A modifier on its own is not a key the field sees.
    #[test]
    fn a_modifier_is_not_a_key() {
        assert_eq!(key_of(x::XK_Control_L, false, false), None);
        assert_eq!(key_of(x::XK_Shift_R, true, false), None);
        assert_eq!(modifier_of(x::XK_Control_R), Some(TapKey::Ctrl));
        assert_eq!(modifier_of(x::XK_Alt_L), Some(TapKey::Alt));
        assert_eq!(modifier_of(x::XK_Shift_R), Some(TapKey::Shift));
        assert_eq!(modifier_of(b'a' as u64), None);
    }

    /// The languages the launcher speaks are Latin-1: `ç`, `ã`, `é`.
    #[test]
    fn latin1_letters_are_characters() {
        assert_eq!(key_of(0xe7, false, false), Some(Key::Char('ç')));
        assert_eq!(key_of(0xe3, false, false), Some(Key::Char('ã')));
        assert_eq!(key_of(0xe9, false, false), Some(Key::Char('é')));
        assert_eq!(character_of(0x0100_0100), Some('Ā'));
        assert_eq!(character_of(0xff08), None, "BackSpace is not a character");
    }

    /// The keys the tabs added are their own, and the spellings that were
    /// already there answer what they always answered: Ctrl+Tab is its own
    /// key and a plain Tab is still the field's, and Ctrl+Alt+Left is
    /// answered before Ctrl+Left.
    #[test]
    fn the_tabs_keys_are_their_own_and_the_old_spellings_stay() {
        assert_eq!(key_of(x::XK_Tab, true, false), Some(Key::CtrlTab));
        assert_eq!(key_of(x::XK_Tab, false, false), Some(Key::Tab));
        assert_eq!(key_of(b'n' as u64, true, false), Some(Key::CtrlN));
        assert_eq!(
            key_of(b'N' as u64, true, false),
            Some(Key::CtrlN),
            "the keyboard map may hand the upper case"
        );
        // And the star's key: the binding table has named it since the star
        // existed, and this face had no key to answer with.
        assert_eq!(key_of(b'd' as u64, true, false), Some(Key::CtrlD));
        assert_eq!(
            key_of(b'D' as u64, true, false),
            Some(Key::CtrlD),
            "the upper case is the same key"
        );
        assert_eq!(
            key_of(b'n' as u64, false, false),
            Some(Key::Char('n')),
            "and the letter alone is a character in the field"
        );
        // Ctrl+Alt is answered before the Ctrl-only arm.
        assert_eq!(key_of(x::XK_Left, true, true), Some(Key::CtrlAltLeft));
        assert_eq!(key_of(x::XK_Right, true, true), Some(Key::CtrlAltRight));
        assert_eq!(key_of(x::XK_Delete, true, true), Some(Key::CtrlAltDelete));
        assert_eq!(
            key_of(x::XK_Left, true, false),
            Some(Key::CtrlLeft),
            "Ctrl alone is still its own key"
        );
        assert_eq!(key_of(x::XK_Right, true, false), Some(Key::CtrlRight));
        assert_eq!(key_of(x::XK_Delete, true, false), Some(Key::CtrlDelete));
        assert_eq!(
            key_of(x::XK_Left, false, true),
            Some(Key::Left),
            "Alt alone is the window manager's, and the key is the key's"
        );
    }

    /// The same five keys through the path the pump really takes: a Ctrl
    /// combination spells a control byte and an Alt one spells nothing, so
    /// the keysym has to decide all of them.
    #[test]
    fn the_tabs_keys_survive_the_text_lookup() {
        assert_eq!(
            typed_key(x::XK_Tab, true, false, false, b"\t"),
            Some(Key::CtrlTab)
        );
        assert_eq!(
            typed_key(x::XK_Tab, false, false, false, b"\t"),
            Some(Key::Tab)
        );
        assert_eq!(
            typed_key(x::XK_ISO_Left_Tab, false, true, false, b""),
            Some(Key::ShiftTab)
        );
        assert_eq!(
            typed_key(x::XK_Tab, false, true, false, b"\t"),
            Some(Key::ShiftTab)
        );
        assert_eq!(
            typed_key(b'f' as u64, true, false, false, &[0x06]),
            Some(Key::CtrlF)
        );
        assert_eq!(
            typed_key(b'n' as u64, true, false, false, &[0x0e]),
            Some(Key::CtrlN)
        );
        assert_eq!(
            typed_key(x::XK_Left, true, false, true, b""),
            Some(Key::CtrlAltLeft)
        );
        assert_eq!(
            typed_key(x::XK_Right, true, false, true, b""),
            Some(Key::CtrlAltRight)
        );
        assert_eq!(
            typed_key(x::XK_Delete, true, false, true, b""),
            Some(Key::CtrlAltDelete)
        );
    }

    /// The mask's Control and Shift bits are read out of the state word.
    #[test]
    fn the_mask_is_read_out_of_the_state_word() {
        assert!(ctrl_of(x::ControlMask | x::ShiftMask));
        assert!(!ctrl_of(x::ShiftMask));
        assert!(shift_of(x::ShiftMask));
        assert!(!shift_of(x::ControlMask));
        assert!(alt_of(x::Mod1Mask), "Mod1 is Alt");
        assert!(alt_of(x::Mod4Mask), "and Mod4 is read with it");
        assert!(!alt_of(x::ControlMask | x::ShiftMask));
    }

    #[test]
    fn friendliness_shortcuts_decode_cleanly() {
        assert_eq!(
            typed_key(u64::from(b','), true, false, false, b""),
            Some(Key::CtrlComma)
        );
        assert_eq!(
            typed_key(x::XK_plus, true, true, false, b""),
            Some(Key::CtrlPlus)
        );
        assert_eq!(
            typed_key(x::XK_equal, true, false, false, b""),
            Some(Key::CtrlPlus)
        );
        assert_eq!(
            typed_key(x::XK_KP_Add, true, false, false, b""),
            Some(Key::CtrlPlus)
        );
        assert_eq!(
            typed_key(x::XK_minus, true, false, false, b""),
            Some(Key::CtrlMinus)
        );
        assert_eq!(
            typed_key(x::XK_KP_Subtract, true, false, false, b""),
            Some(Key::CtrlMinus)
        );
        assert_eq!(
            typed_key(x::XK_0, true, false, false, b""),
            Some(Key::CtrlZero)
        );
        assert_eq!(
            typed_key(x::XK_KP_0, true, false, false, b""),
            Some(Key::CtrlZero)
        );
        assert_eq!(
            typed_key(u64::from(b't'), true, true, false, b""),
            Some(Key::CtrlShiftT)
        );
        assert_eq!(
            typed_key(u64::from(b'c'), true, true, false, b""),
            Some(Key::CtrlShiftC)
        );
        assert_eq!(
            typed_key(u64::from(b'c'), true, false, true, b""),
            Some(Key::CtrlAltC)
        );
        assert_eq!(
            typed_key(u64::from(b'3'), false, false, true, b""),
            Some(Key::AltDigit(3))
        );
        assert_eq!(
            typed_key(u64::from(b't'), true, false, true, b""),
            Some(Key::CtrlAltT)
        );
        assert_eq!(
            typed_key(u64::from(b'2'), true, false, false, b""),
            Some(Key::CtrlDigit(2))
        );
        assert_eq!(
            typed_key(x::XK_Page_Up, true, true, false, b""),
            Some(Key::CtrlShiftPageUp)
        );
        assert_eq!(
            typed_key(x::XK_Page_Down, true, true, false, b""),
            Some(Key::CtrlShiftPageDown)
        );
        assert_eq!(
            typed_key(u64::from(b'k'), true, false, true, b""),
            Some(Key::RawCombo {
                modifiers: rgy_launcher::settings::mods::CONTROL
                    | rgy_launcher::settings::mods::ALT,
                key: u32::from(b'K'),
            })
        );
        assert_eq!(
            typed_key(u64::from(b'p'), true, true, false, b""),
            Some(Key::CtrlShiftP)
        );
    }
}
