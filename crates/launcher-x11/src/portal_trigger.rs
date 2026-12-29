// SPDX-License-Identifier: AGPL-3.0-only

//! Portable translation from [`Hotkey`] to Freedesktop XDG `GlobalShortcuts`
//! triggers (`preferred_trigger`) and Qt/KDE `QKeySequence` bindings (`no_std`).

use alloc::string::String;
use rgy_launcher::settings::{Hotkey, combo_key_name, mods};

// Qt6 / Qt5 `Qt::KeyboardModifier` bit flags inside `QKeyCombination::toCombined()`.
const QT_SHIFT_MOD: i32 = 0x0200_0000;
const QT_CTRL_MOD: i32 = 0x0400_0000;
const QT_ALT_MOD: i32 = 0x0800_0000;
const QT_META_MOD: i32 = 0x1000_0000;

/// Translate a launcher [`Hotkey`] into the Freedesktop XDG Shortcuts specification
/// string passed as `'preferred_trigger'` to `org.freedesktop.portal.GlobalShortcuts.BindShortcuts`.
///
/// Modifiers use uppercase XDG tokens (`LOGO`, `CTRL`, `ALT`, `SHIFT`) and the key
/// uses its exact case-sensitive XKB keysym name (`space`, `Return`, `F1`..`F12`,
/// `grave`, `a`..`z`, ...). Double-tap gestures have no XDG trigger equivalent and
/// return `None`.
pub fn xdg_trigger(hotkey: Hotkey) -> Option<String> {
    let Hotkey::Combo { modifiers, key } = hotkey else {
        return None;
    };
    if modifiers == 0 {
        return None;
    }
    let word = combo_key_name(key)?;
    let keysym = xkb_keysym_name(word)?;
    let mut out = String::new();
    for (bit, token) in [
        (mods::WIN, "LOGO"),
        (mods::CONTROL, "CTRL"),
        (mods::ALT, "ALT"),
        (mods::SHIFT, "SHIFT"),
    ] {
        if modifiers & bit != 0 {
            if !out.is_empty() {
                out.push('+');
            }
            out.push_str(token);
        }
    }
    if out.is_empty() {
        return None;
    }
    out.push('+');
    out.push_str(keysym);
    Some(out)
}

/// Translate a launcher [`Hotkey`] into KDE/Qt's canonical `QKeySequence` portable
/// text (`Alt+Space`, `Meta+Shift+Space`, ...) and combined `QKeyCombination` integer
/// (`Qt::KeyboardModifier | Qt::Key`) for `kglobalshortcutsrc` and `org.kde.KGlobalAccel`.
pub fn qt_key_sequence(hotkey: Hotkey) -> Option<(String, i32)> {
    let Hotkey::Combo { modifiers, key } = hotkey else {
        return None;
    };
    if modifiers == 0 {
        return None;
    }
    let word = combo_key_name(key)?;
    let (qt_name, qt_key) = qt_key_of(word)?;
    let mut text = String::new();
    let mut combined = qt_key;
    // Qt's `QKeySequence::toString(PortableText)` serializes modifiers in exact
    // `Meta+Ctrl+Alt+Shift+` order.
    for (bit, label, qt_mod) in [
        (mods::WIN, "Meta", QT_META_MOD),
        (mods::CONTROL, "Ctrl", QT_CTRL_MOD),
        (mods::ALT, "Alt", QT_ALT_MOD),
        (mods::SHIFT, "Shift", QT_SHIFT_MOD),
    ] {
        if modifiers & bit != 0 {
            if !text.is_empty() {
                text.push('+');
            }
            text.push_str(label);
            combined |= qt_mod;
        }
    }
    if text.is_empty() {
        return None;
    }
    text.push('+');
    text.push_str(qt_name);
    Some((text, combined))
}

fn xkb_keysym_name(word: &str) -> Option<&'static str> {
    Some(match word {
        "space" => "space",
        "enter" => "Return",
        "tab" => "Tab",
        "escape" => "Escape",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        "a" => "a",
        "b" => "b",
        "c" => "c",
        "d" => "d",
        "e" => "e",
        "f" => "f",
        "g" => "g",
        "h" => "h",
        "i" => "i",
        "j" => "j",
        "k" => "k",
        "l" => "l",
        "m" => "m",
        "n" => "n",
        "o" => "o",
        "p" => "p",
        "q" => "q",
        "r" => "r",
        "s" => "s",
        "t" => "t",
        "u" => "u",
        "v" => "v",
        "w" => "w",
        "x" => "x",
        "y" => "y",
        "z" => "z",
        "0" => "0",
        "1" => "1",
        "2" => "2",
        "3" => "3",
        "4" => "4",
        "5" => "5",
        "6" => "6",
        "7" => "7",
        "8" => "8",
        "9" => "9",
        "f1" => "F1",
        "f2" => "F2",
        "f3" => "F3",
        "f4" => "F4",
        "f5" => "F5",
        "f6" => "F6",
        "f7" => "F7",
        "f8" => "F8",
        "f9" => "F9",
        "f10" => "F10",
        "f11" => "F11",
        "f12" => "F12",
        ";" => "semicolon",
        "=" => "equal",
        "," => "comma",
        "-" => "minus",
        "." => "period",
        "/" => "slash",
        "`" => "grave",
        "[" => "bracketleft",
        "\\" => "backslash",
        "]" => "bracketright",
        "'" => "apostrophe",
        _ => return None,
    })
}

fn qt_key_of(word: &str) -> Option<(&'static str, i32)> {
    Some(match word {
        "space" => ("Space", 0x20),
        "enter" => ("Return", 0x0100_0004),
        "tab" => ("Tab", 0x0100_0001),
        "escape" => ("Esc", 0x0100_0000),
        "left" => ("Left", 0x0100_0012),
        "up" => ("Up", 0x0100_0013),
        "right" => ("Right", 0x0100_0014),
        "down" => ("Down", 0x0100_0015),
        "a" => ("A", 0x41),
        "b" => ("B", 0x42),
        "c" => ("C", 0x43),
        "d" => ("D", 0x44),
        "e" => ("E", 0x45),
        "f" => ("F", 0x46),
        "g" => ("G", 0x47),
        "h" => ("H", 0x48),
        "i" => ("I", 0x49),
        "j" => ("J", 0x4a),
        "k" => ("K", 0x4b),
        "l" => ("L", 0x4c),
        "m" => ("M", 0x4d),
        "n" => ("N", 0x4e),
        "o" => ("O", 0x4f),
        "p" => ("P", 0x50),
        "q" => ("Q", 0x51),
        "r" => ("R", 0x52),
        "s" => ("S", 0x53),
        "t" => ("T", 0x54),
        "u" => ("U", 0x55),
        "v" => ("V", 0x56),
        "w" => ("W", 0x57),
        "x" => ("X", 0x58),
        "y" => ("Y", 0x59),
        "z" => ("Z", 0x5a),
        "0" => ("0", 0x30),
        "1" => ("1", 0x31),
        "2" => ("2", 0x32),
        "3" => ("3", 0x33),
        "4" => ("4", 0x34),
        "5" => ("5", 0x35),
        "6" => ("6", 0x36),
        "7" => ("7", 0x37),
        "8" => ("8", 0x38),
        "9" => ("9", 0x39),
        "f1" => ("F1", 0x0100_0030),
        "f2" => ("F2", 0x0100_0031),
        "f3" => ("F3", 0x0100_0032),
        "f4" => ("F4", 0x0100_0033),
        "f5" => ("F5", 0x0100_0034),
        "f6" => ("F6", 0x0100_0035),
        "f7" => ("F7", 0x0100_0036),
        "f8" => ("F8", 0x0100_0037),
        "f9" => ("F9", 0x0100_0038),
        "f10" => ("F10", 0x0100_0039),
        "f11" => ("F11", 0x0100_003a),
        "f12" => ("F12", 0x0100_003b),
        ";" => (";", 0x3b),
        "=" => ("=", 0x3d),
        "," => (",", 0x2c),
        "-" => ("-", 0x2d),
        "." => (".", 0x2e),
        "/" => ("/", 0x2f),
        "`" => ("`", 0x60),
        "[" => ("[", 0x5b),
        "\\" => ("\\", 0x5c),
        "]" => ("]", 0x5d),
        "'" => ("'", 0x27),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgy_launcher::settings::{COMBO_KEYS, HOTKEY_PRESETS, TapKey};

    #[test]
    fn default_alt_space_maps_to_exact_xdg_and_qt_triggers() {
        let def = Hotkey::default();
        assert_eq!(xdg_trigger(def).as_deref(), Some("ALT+space"));
        assert_eq!(
            qt_key_sequence(def),
            Some((String::from("Alt+Space"), 0x0800_0020))
        );
    }

    #[test]
    fn super_and_function_chords_follow_xdg_and_qt_conventions() {
        let win_shift_space = Hotkey::Combo {
            modifiers: mods::WIN | mods::SHIFT,
            key: 0x20,
        };
        assert_eq!(
            xdg_trigger(win_shift_space).as_deref(),
            Some("LOGO+SHIFT+space")
        );
        assert_eq!(
            qt_key_sequence(win_shift_space),
            Some((String::from("Meta+Shift+Space"), 0x1200_0020))
        );

        let ctrl_f12 = Hotkey::Combo {
            modifiers: mods::CONTROL,
            key: 0x7b,
        };
        assert_eq!(xdg_trigger(ctrl_f12).as_deref(), Some("CTRL+F12"));
        assert_eq!(
            qt_key_sequence(ctrl_f12),
            Some((String::from("Ctrl+F12"), 0x0500_003b))
        );

        let alt_grave = Hotkey::Combo {
            modifiers: mods::ALT,
            key: 0xc0,
        };
        assert_eq!(xdg_trigger(alt_grave).as_deref(), Some("ALT+grave"));
        assert_eq!(
            qt_key_sequence(alt_grave),
            Some((String::from("Alt+`"), 0x0800_0060))
        );
    }

    #[test]
    fn double_tap_and_modifierless_combos_yield_none() {
        assert_eq!(
            xdg_trigger(Hotkey::DoubleTap {
                key: TapKey::Ctrl,
                window_ms: 400,
            }),
            None
        );
        assert_eq!(
            qt_key_sequence(Hotkey::DoubleTap {
                key: TapKey::Alt,
                window_ms: 400,
            }),
            None
        );
        assert_eq!(
            xdg_trigger(Hotkey::Combo {
                modifiers: 0,
                key: 0x20,
            }),
            None
        );
    }

    #[test]
    fn every_combo_key_and_combo_preset_translates_cleanly() {
        for &(word, vk) in COMBO_KEYS {
            let hk = Hotkey::Combo {
                modifiers: mods::ALT,
                key: vk,
            };
            let xdg = xdg_trigger(hk).unwrap_or_else(|| panic!("missing XDG trigger for {word}"));
            assert!(xdg.starts_with("ALT+"), "{word} -> {xdg}");
            let (qt_str, qt_code) =
                qt_key_sequence(hk).unwrap_or_else(|| panic!("missing Qt sequence for {word}"));
            assert!(qt_str.starts_with("Alt+"), "{word} -> {qt_str}");
            assert_ne!(qt_code & QT_ALT_MOD, 0, "{word} -> {qt_code:#x}");
        }
        for preset in HOTKEY_PRESETS {
            match preset.hotkey {
                Hotkey::Combo { .. } => {
                    assert!(xdg_trigger(preset.hotkey).is_some(), "{}", preset.label);
                    assert!(qt_key_sequence(preset.hotkey).is_some(), "{}", preset.label);
                }
                Hotkey::DoubleTap { .. } => {
                    assert!(xdg_trigger(preset.hotkey).is_none());
                    assert!(qt_key_sequence(preset.hotkey).is_none());
                }
            }
        }
    }
}
