// SPDX-License-Identifier: AGPL-3.0-only

//! KDE Plasma global-shortcut helper (`~/.local/share/applications/rgxy-toggle.desktop`
//! + `~/.config/kglobalshortcutsrc` + live `org.kde.KGlobalAccel` D-Bus registration).
//!
//! Registers `<rgxy> --toggle` as a native KDE `X-KDE-GlobalAccel-CommandShortcut`
//! on both KDE Wayland and KDE X11, cleanly unbinding conflicting active chords
//! (such as `Alt+Space` on `org.kde.krunner.desktop` while preserving `Alt+F2`).

use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use std::path::PathBuf;

use crate::cosmic_shortcut::Combo;

/// Default combo registered on KDE Plasma when none is specified (`Alt+Space`).
pub const DEFAULT_COMBO: &str = "alt+space";

/// Hidden command-shortcut desktop entry managed by `rgxy` for `KGlobalAccel`.
pub const DESKTOP_ID: &str = "rgxy-toggle.desktop";

const FRIENDLY_COMPONENT: &str = "rgxy";
const FRIENDLY_ACTION: &str = "Toggle rgxy launcher";

// Qt6 / Qt5 `Qt::KeyboardModifier` flags for `QKeyCombination::toCombined()`.
const QT_SHIFT_MOD: i32 = 0x0200_0000;
const QT_CTRL_MOD: i32 = 0x0400_0000;
const QT_ALT_MOD: i32 = 0x0800_0000;
const QT_META_MOD: i32 = 0x1000_0000;

/// Parsed key combination normalized to KDE/Qt's `QKeySequence` portable spelling
/// (`Alt+Space`, `Meta+Shift+Space`, ...) and combined `QKeyCombination` integer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KdeCombo {
    pub qt_text: String,
    pub qt_combined: i32,
}

impl KdeCombo {
    /// Parse a user shortcut string (`alt+space`, `super+shift+space`, `ctrl+alt+f`, ...).
    pub fn parse(spec: &str) -> Result<KdeCombo, String> {
        let combo = Combo::parse(spec)?;
        let (key_name, key_code) = qt_key_from_canonical(&combo.key)?;
        let mut qt_text = String::new();
        let mut qt_combined = key_code;
        for (on, name, bit) in [
            (combo.modifiers.super_, "Meta", QT_META_MOD),
            (combo.modifiers.ctrl, "Ctrl", QT_CTRL_MOD),
            (combo.modifiers.alt, "Alt", QT_ALT_MOD),
            (combo.modifiers.shift, "Shift", QT_SHIFT_MOD),
        ] {
            if on {
                if !qt_text.is_empty() {
                    qt_text.push('+');
                }
                qt_text.push_str(name);
                qt_combined |= bit;
            }
        }
        qt_text.push('+');
        qt_text.push_str(&key_name);
        Ok(KdeCombo {
            qt_text,
            qt_combined,
        })
    }
}

fn qt_key_from_canonical(key: &str) -> Result<(String, i32), String> {
    let mut chars = key.chars();
    if let (Some(ch), None) = (chars.next(), chars.next())
        && ch.is_ascii_alphanumeric()
    {
        let up = ch.to_ascii_uppercase();
        return Ok((up.to_string(), up as i32));
    }
    if let Some(digits) = key.strip_prefix('F')
        && let Ok(n) = digits.parse::<i32>()
        && (1..=24).contains(&n)
    {
        return Ok((format!("F{n}"), 0x0100_0030 + (n - 1)));
    }
    let pair = match key {
        "space" => ("Space", 0x20),
        "Return" => ("Return", 0x0100_0004),
        "Escape" => ("Esc", 0x0100_0000),
        "Tab" => ("Tab", 0x0100_0001),
        "BackSpace" => ("Backspace", 0x0100_0003),
        "Delete" => ("Del", 0x0100_0007),
        "Insert" => ("Ins", 0x0100_0006),
        "Home" => ("Home", 0x0100_0010),
        "End" => ("End", 0x0100_0011),
        "Prior" => ("PgUp", 0x0100_0016),
        "Next" => ("PgDown", 0x0100_0017),
        "Left" => ("Left", 0x0100_0012),
        "Up" => ("Up", 0x0100_0013),
        "Right" => ("Right", 0x0100_0014),
        "Down" => ("Down", 0x0100_0015),
        "Print" => ("Print", 0x0100_0009),
        "minus" => ("-", 0x2d),
        "equal" => ("=", 0x3d),
        "slash" => ("/", 0x2f),
        "comma" => (",", 0x2c),
        "period" => (".", 0x2e),
        "semicolon" => (";", 0x3b),
        "grave" => ("`", 0x60),
        "bracketleft" => ("[", 0x5b),
        "backslash" => ("\\", 0x5c),
        "bracketright" => ("]", 0x5d),
        "apostrophe" => ("'", 0x27),
        other => return Err(format!("unsupported KDE shortcut key `{other}`")),
    };
    Ok((pair.0.to_string(), pair.1))
}

/// Convert a launcher [`rgy_launcher::settings::Hotkey`] to a [`KdeCombo`], if it is a combo.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn combo_from_hotkey(hotkey: rgy_launcher::settings::Hotkey) -> Option<KdeCombo> {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        let (qt_text, qt_combined) = rgy_launcher_x11::portal_trigger::qt_key_sequence(hotkey)?;
        Some(KdeCombo {
            qt_text,
            qt_combined,
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    {
        let _ = hotkey;
        None
    }
}

/// Path to `~/.config/kglobalshortcutsrc` (respecting absolute `XDG_CONFIG_HOME`).
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn shortcuts_rc_path() -> Result<PathBuf, String> {
    let base = match std::env::var("XDG_CONFIG_HOME") {
        Ok(xdg) if Path::new(xdg.trim()).is_absolute() => PathBuf::from(xdg.trim()),
        _ => {
            let home = std::env::var("HOME")
                .map_err(|_| String::from("HOME is not set; cannot locate ~/.config"))?;
            PathBuf::from(home).join(".config")
        }
    };
    Ok(base.join("kglobalshortcutsrc"))
}

/// Path to `~/.local/share/applications/rgxy-toggle.desktop` (respecting absolute `XDG_DATA_HOME`).
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn desktop_entry_path() -> Result<PathBuf, String> {
    let base = match std::env::var("XDG_DATA_HOME") {
        Ok(xdg) if Path::new(xdg.trim()).is_absolute() => PathBuf::from(xdg.trim()),
        _ => {
            let home = std::env::var("HOME")
                .map_err(|_| String::from("HOME is not set; cannot locate ~/.local/share"))?;
            PathBuf::from(home).join(".local").join("share")
        }
    };
    Ok(base.join("applications").join(DESKTOP_ID))
}

/// Whether `~/.config/kglobalshortcutsrc` exists on disk.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn kglobalshortcutsrc_exists() -> bool {
    shortcuts_rc_path().is_ok_and(|p| p.is_file())
}

/// Whether an active `rgxy-toggle.desktop` shortcut is currently registered in KDE.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn is_registered() -> bool {
    let (Ok(rc), Ok(desktop)) = (shortcuts_rc_path(), desktop_entry_path()) else {
        return false;
    };
    is_registered_in(&rc, &desktop)
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
#[allow(dead_code)]
pub fn is_registered() -> bool {
    false
}

pub fn is_registered_in(rc_path: &Path, desktop_path: &Path) -> bool {
    if !desktop_path.is_file() || !rc_path.is_file() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(rc_path) else {
        return false;
    };
    let target_top = format!("[{DESKTOP_ID}]");
    let target_svc = format!("[services][{DESKTOP_ID}]");
    let mut in_ours = false;
    let mut is_svc = false;
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_ours = trimmed == target_top || trimmed == target_svc;
            is_svc = trimmed == target_svc;
            continue;
        }
        if !in_ours {
            continue;
        }
        if let Some(val) = trimmed.strip_prefix("_launch=") {
            let active = if is_svc {
                val.trim()
            } else {
                val.split(',').next().unwrap_or("").trim()
            };
            if !active.is_empty() && !active.eq_ignore_ascii_case("none") {
                return true;
            }
        }
    }
    false
}

/// Register `<exe> --toggle` as a KDE global command shortcut (both persistent and live over D-Bus).
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn register(exe: &Path, combo: Option<&str>) -> Result<String, String> {
    let rc_path = shortcuts_rc_path()?;
    let desktop_path = desktop_entry_path()?;
    let spec = combo.unwrap_or(DEFAULT_COMBO);
    let parsed = KdeCombo::parse(spec)?;

    write_desktop_entry(&desktop_path, exe)?;
    refresh_kde_sycoca();

    // Update running `kglobalacceld` first if a live KDE D-Bus session is active
    // (automatically unbinds conflicts in memory and flushes `kglobalshortcutsrc`),
    // then reconcile `kglobalshortcutsrc` on disk so offline and buffered runs match.
    let live_applied = rgy_launcher_x11::portal::set_kde_foreign_shortcut_live(
        DESKTOP_ID,
        "_launch",
        FRIENDLY_COMPONENT,
        FRIENDLY_ACTION,
        Some(parsed.qt_combined),
    );

    let summary = register_in(&rc_path, &desktop_path, exe, spec)?;
    if live_applied {
        Ok(format!("{summary} (active live via org.kde.KGlobalAccel)"))
    } else {
        Ok(summary)
    }
}

/// Remove the `rgxy` KDE command shortcut from `kglobalacceld`, `kglobalshortcutsrc`, and `applications/`.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn unregister() -> Result<String, String> {
    let rc_path = shortcuts_rc_path()?;
    let desktop_path = desktop_entry_path()?;
    let _ = rgy_launcher_x11::portal::set_kde_foreign_shortcut_live(
        DESKTOP_ID,
        "_launch",
        FRIENDLY_COMPONENT,
        FRIENDLY_ACTION,
        None,
    );
    let msg = unregister_in(&rc_path, &desktop_path)?;
    refresh_kde_sycoca();
    Ok(msg)
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
pub fn register(_exe: &Path, _combo: Option<&str>) -> Result<String, String> {
    Err(String::from(
        "KDE Plasma shortcuts are only available on Linux and FreeBSD",
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
pub fn unregister() -> Result<String, String> {
    Err(String::from(
        "KDE Plasma shortcuts are only available on Linux and FreeBSD",
    ))
}

/// Register into explicit `kglobalshortcutsrc` and `.desktop` paths (pure filesystem, testable offline).
pub fn register_in(
    rc_path: &Path,
    desktop_path: &Path,
    exe: &Path,
    combo_spec: &str,
) -> Result<String, String> {
    let combo = KdeCombo::parse(combo_spec)?;
    write_desktop_entry(desktop_path, exe)?;

    let existing = match std::fs::read_to_string(rc_path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("cannot read {}: {err}", rc_path.display())),
    };

    let (updated, replaced, unbound) = rewrite_kglobalshortcutsrc(&existing, &combo.qt_text);
    if let Some(parent) = rc_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    crate::settings_store::write_atomic(rc_path, &updated)
        .map_err(|e| format!("cannot write {}: {e}", rc_path.display()))?;

    let verb = if replaced { "updated" } else { "registered" };
    let conflict_note = if unbound.is_empty() {
        String::new()
    } else {
        format!("; unbound {} from {}", combo.qt_text, unbound.join(", "))
    };
    Ok(format!(
        "{verb} KDE shortcut {} -> {} --toggle in {}{conflict_note}",
        combo.qt_text,
        exe.display(),
        rc_path.display()
    ))
}

/// Remove `[rgxy-toggle.desktop]` / `[services][rgxy-toggle.desktop]` and `rgxy-toggle.desktop`.
pub fn unregister_in(rc_path: &Path, desktop_path: &Path) -> Result<String, String> {
    let mut removed_any = false;
    if desktop_path.exists() {
        std::fs::remove_file(desktop_path)
            .map_err(|e| format!("cannot remove {}: {e}", desktop_path.display()))?;
        removed_any = true;
    }
    if rc_path.exists() {
        let existing = std::fs::read_to_string(rc_path)
            .map_err(|e| format!("cannot read {}: {e}", rc_path.display()))?;
        let (cleaned, stripped) = remove_from_kglobalshortcutsrc(&existing);
        if stripped {
            crate::settings_store::write_atomic(rc_path, &cleaned)
                .map_err(|e| format!("cannot write {}: {e}", rc_path.display()))?;
            removed_any = true;
        }
    }
    if removed_any {
        Ok(format!(
            "removed KDE shortcut {DESKTOP_ID} from {}",
            rc_path.display()
        ))
    } else {
        Ok(format!(
            "no rgxy KDE shortcut found in {}",
            rc_path.display()
        ))
    }
}

fn write_desktop_entry(desktop_path: &Path, exe: &Path) -> Result<(), String> {
    if let Some(parent) = desktop_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let exec_prog = desktop_exec_quote(&exe.display().to_string());
    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=rgxy\n\
         Exec={exec_prog} --toggle\n\
         Icon=rgxy\n\
         NoDisplay=true\n\
         StartupNotify=false\n\
         Terminal=false\n\
         X-KDE-GlobalAccel-CommandShortcut=true\n"
    );
    crate::settings_store::write_atomic(desktop_path, &content)
        .map_err(|e| format!("cannot write {}: {e}", desktop_path.display()))
}

fn desktop_exec_quote(raw: &str) -> String {
    let safe = !raw.is_empty()
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | ':'));
    if safe {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len() + 4);
    out.push('"');
    for ch in raw.chars() {
        if matches!(ch, '"' | '\\' | '`' | '$') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn refresh_kde_sycoca() {
    for tool in ["kbuildsycoca6", "kbuildsycoca5"] {
        if std::process::Command::new(tool)
            .arg("--noincremental")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
        {
            break;
        }
    }
}

/// Rewrite `kglobalshortcutsrc` contents:
/// - Strips existing `[rgxy-toggle.desktop]` and `[services][rgxy-toggle.desktop]` sections;
/// - Unbinds `qt_combo` from any conflicting action's active chord list while keeping sibling chords (e.g. `Alt+F2`);
/// - Appends clean `[rgxy-toggle.desktop]` (and `[services][rgxy-toggle.desktop]` when `[services][...]` is used).
fn rewrite_kglobalshortcutsrc(existing: &str, qt_combo: &str) -> (String, bool, Vec<String>) {
    let target_top = format!("[{DESKTOP_ID}]");
    let target_svc = format!("[services][{DESKTOP_ID}]");
    let mut uses_services_groups = existing
        .lines()
        .any(|l| l.trim().starts_with("[services]["));
    if existing.trim().is_empty() {
        // Plasma 6 expects both top-level metadata and `[services][...]` active binding.
        uses_services_groups = true;
    }

    let mut out_lines: Vec<String> = Vec::new();
    let mut current_group = String::new();
    let mut skip_group = false;
    let mut replaced = false;
    let mut unbound: Vec<String> = Vec::new();

    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            current_group = trimmed.to_string();
            if current_group == target_top || current_group == target_svc {
                skip_group = true;
                replaced = true;
                continue;
            }
            skip_group = false;
            out_lines.push(line.to_string());
            continue;
        }
        if skip_group {
            continue;
        }
        if !current_group.is_empty()
            && !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && let Some((key, val)) = line.split_once('=')
            && key.trim() != "_k_friendly_name"
        {
            let is_services = current_group.starts_with("[services][");
            if let Some(new_val) = strip_conflicting_chord(val, qt_combo, is_services) {
                let comp = clean_group_label(&current_group);
                if !unbound.iter().any(|c| c == &comp) {
                    unbound.push(comp);
                }
                out_lines.push(format!("{key}={new_val}"));
                continue;
            }
        }
        out_lines.push(line.to_string());
    }

    while out_lines.last().is_some_and(|l| l.trim().is_empty()) {
        out_lines.pop();
    }
    if !out_lines.is_empty() {
        out_lines.push(String::new());
    }
    out_lines.push(target_top);
    out_lines.push(format!("_k_friendly_name={FRIENDLY_COMPONENT}"));
    out_lines.push(format!("_launch={qt_combo},none,{FRIENDLY_ACTION}"));

    if uses_services_groups {
        out_lines.push(String::new());
        out_lines.push(target_svc);
        out_lines.push(format!("_launch={qt_combo}"));
    }

    let mut rendered = out_lines.join("\n");
    rendered.push('\n');
    (rendered, replaced, unbound)
}

fn remove_from_kglobalshortcutsrc(existing: &str) -> (String, bool) {
    let target_top = format!("[{DESKTOP_ID}]");
    let target_svc = format!("[services][{DESKTOP_ID}]");
    let mut out_lines: Vec<String> = Vec::new();
    let mut skip_group = false;
    let mut removed = false;

    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if trimmed == target_top || trimmed == target_svc {
                skip_group = true;
                removed = true;
                continue;
            }
            skip_group = false;
        }
        if !skip_group {
            out_lines.push(line.to_string());
        }
    }
    while out_lines.last().is_some_and(|l| l.trim().is_empty()) {
        out_lines.pop();
    }
    let mut rendered = out_lines.join("\n");
    if !rendered.is_empty() {
        rendered.push('\n');
    }
    (rendered, removed)
}

fn clean_group_label(group: &str) -> String {
    if let Some(rest) = group.strip_prefix("[services][") {
        rest.trim_end_matches(']').to_string()
    } else {
        group
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string()
    }
}

/// Remove `target_chord` (case-insensitively) from a `kglobalshortcutsrc` action value,
/// returning `Some(updated_value)` iff `target_chord` was present among the active chords.
fn strip_conflicting_chord(
    val: &str,
    target_chord: &str,
    is_services_group: bool,
) -> Option<String> {
    if is_services_group {
        let (kept, changed) = filter_tab_chords(val, target_chord);
        if !changed {
            return None;
        }
        return Some(if kept.is_empty() {
            String::from("none")
        } else {
            kept
        });
    }

    // Top-level component format: `<active>,<default>,<friendly_name>`
    // Note: if `target_chord` itself ends with `+` + `,` (`Ctrl+,`), split from the right
    // only when `target_chord` contains `,`; otherwise the first `,` cleanly ends `<active>`.
    let (active, tail) = split_active_and_tail(val)?;
    let (kept, changed) = filter_tab_chords(active, target_chord);
    if !changed {
        return None;
    }
    let new_active = if kept.is_empty() { "none" } else { &kept };
    Some(format!("{new_active},{tail}"))
}

fn split_active_and_tail(val: &str) -> Option<(&str, &str)> {
    // Standard 3-field KConfig tuple `<active>,<default>,<friendly>`.
    // Guard against `Ctrl+,` where `,` follows `+`.
    let bytes = val.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b',' && (i == 0 || bytes[i - 1] != b'+') {
            return Some((&val[..i], &val[i + 1..]));
        }
    }
    None
}

fn filter_tab_chords(active: &str, target_chord: &str) -> (String, bool) {
    let trimmed = active.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return (trimmed.to_string(), false);
    }
    // KConfig serializes multiple shortcuts separated by `\t` (two chars) or literal tab.
    let normalized = trimmed.replace("\\t", "\t");
    let mut kept = Vec::new();
    let mut changed = false;
    for part in normalized.split('\t') {
        let chord = part.trim();
        if chord.is_empty() {
            continue;
        }
        if chord.eq_ignore_ascii_case(target_chord) {
            changed = true;
        } else {
            kept.push(chord);
        }
    }
    (kept.join("\\t"), changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_combos_into_canonical_qt_text_and_combined_keycodes() {
        let alt_space = KdeCombo::parse("alt+space").unwrap();
        assert_eq!(alt_space.qt_text, "Alt+Space");
        assert_eq!(alt_space.qt_combined, 0x0800_0020);

        let super_shift = KdeCombo::parse("super+shift+space").unwrap();
        assert_eq!(super_shift.qt_text, "Meta+Shift+Space");
        assert_eq!(super_shift.qt_combined, 0x1200_0020);

        let ctrl_alt_f12 = KdeCombo::parse("ctrl+alt+f12").unwrap();
        assert_eq!(ctrl_alt_f12.qt_text, "Ctrl+Alt+F12");
        assert_eq!(ctrl_alt_f12.qt_combined, 0x0c00_0000 | 0x0100_003b);
    }

    #[test]
    fn register_unbinds_krunner_alt_space_preserving_alt_f2_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("rgxy-kde-sc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rc = dir.join("kglobalshortcutsrc");
        let desktop = dir.join("applications").join(DESKTOP_ID);

        let sample_plasma6 = "\
[ActivityManager]\n\
_k_friendly_name=Activity Manager\n\
switch-to-activity=Meta+Q,Meta+Q,Switch to activity\n\
\n\
[org.kde.krunner.desktop]\n\
RunClipboard=Alt+Shift+F2,Alt+Shift+F2,Run command on clipboard contents\n\
_k_friendly_name=KRunner\n\
_launch=Alt+Space\\tAlt+F2,Alt+Space\\tAlt+F2,KRunner\n\
\n\
[services][org.kde.krunner.desktop]\n\
_launch=Alt+Space\\tAlt+F2\n";
        std::fs::write(&rc, sample_plasma6).unwrap();

        assert!(!is_registered_in(&rc, &desktop));
        let msg = register_in(&rc, &desktop, Path::new("/usr/bin/rgxy"), "alt+space").unwrap();
        assert!(msg.contains("Alt+Space"), "{msg}");
        assert!(msg.contains("org.kde.krunner.desktop"), "{msg}");
        assert!(is_registered_in(&rc, &desktop));

        let desktop_text = std::fs::read_to_string(&desktop).unwrap();
        assert!(desktop_text.contains("Exec=/usr/bin/rgxy --toggle"));
        assert!(desktop_text.contains("X-KDE-GlobalAccel-CommandShortcut=true"));

        let rc_text = std::fs::read_to_string(&rc).unwrap();
        // KRunner keeps Alt+F2 and its default column, while Alt+Space moved to rgxy-toggle.desktop!
        assert!(
            rc_text.contains("_launch=Alt+F2,Alt+Space\\tAlt+F2,KRunner"),
            "{rc_text}"
        );
        assert!(
            rc_text.contains("[services][org.kde.krunner.desktop]\n_launch=Alt+F2"),
            "{rc_text}"
        );
        assert!(
            rc_text.contains("[rgxy-toggle.desktop]\n_k_friendly_name=rgxy\n_launch=Alt+Space,none,Toggle rgxy launcher"),
            "{rc_text}"
        );
        assert!(
            rc_text.contains("[services][rgxy-toggle.desktop]\n_launch=Alt+Space"),
            "{rc_text}"
        );

        // Updating to Meta+Shift+Space replaces our entry cleanly without duplicating sections.
        let msg2 = register_in(
            &rc,
            &desktop,
            Path::new("/opt/rgy bin/rgxy"),
            "super+shift+space",
        )
        .unwrap();
        assert!(msg2.starts_with("updated KDE shortcut Meta+Shift+Space"));
        let desktop_text2 = std::fs::read_to_string(&desktop).unwrap();
        assert!(desktop_text2.contains("Exec=\"/opt/rgy bin/rgxy\" --toggle"));

        // Unregister removes both sections and the desktop file.
        let unreg = unregister_in(&rc, &desktop).unwrap();
        assert!(unreg.contains("removed KDE shortcut"));
        assert!(!desktop.exists());
        assert!(!is_registered_in(&rc, &desktop));
        let rc_after = std::fs::read_to_string(&rc).unwrap();
        assert!(!rc_after.contains("rgxy-toggle.desktop"), "{rc_after}");
        assert!(rc_after.contains("switch-to-activity=Meta+Q"), "{rc_after}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
