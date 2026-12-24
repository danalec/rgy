// SPDX-License-Identifier: AGPL-3.0-only

//! OS dark/light colour scheme detection for `"auto"` theme resolution.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const CACHE_TTL: Duration = Duration::from_secs(5);
static PLATFORM_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
static REFRESHING: AtomicBool = AtomicBool::new(false);

fn trigger_background_refresh() {
    if REFRESHING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    if std::thread::Builder::new()
        .name("rgxy-os-theme".into())
        .spawn(|| {
            let light = detect_platform();
            if let Ok(mut guard) = PLATFORM_CACHE.lock() {
                *guard = Some((Instant::now(), light));
            }
            REFRESHING.store(false, Ordering::Release);
        })
        .is_err()
    {
        REFRESHING.store(false, Ordering::Release);
    }
}

/// Primes the cached OS dark/light preference synchronously (used at startup when `"auto"` is active).
pub fn prime_system_is_light() -> bool {
    if let Ok(mode) = std::env::var("RGY_THEME_MODE")
        && let Some(parsed) = parse_mode_override(&mode)
    {
        return parsed;
    }
    let light = detect_platform();
    if let Ok(mut guard) = PLATFORM_CACHE.lock() {
        *guard = Some((Instant::now(), light));
    }
    light
}

/// Detects whether the desktop environment currently prefers a light colour scheme.
///
/// Respects `RGY_THEME_MODE=light|dark` as an explicit override (used by tests and scripts).
/// Platform probes are cached (5 s TTL) and refreshed off the UI thread so slow desktop
/// tools (`gsettings`, `reg`, `defaults`) never stall the window or TUI draw loop.
pub fn system_is_light() -> bool {
    if let Ok(mode) = std::env::var("RGY_THEME_MODE")
        && let Some(parsed) = parse_mode_override(&mode)
    {
        return parsed;
    }
    if let Ok(guard) = PLATFORM_CACHE.lock()
        && let Some((at, cached)) = *guard
    {
        if at.elapsed() >= CACHE_TTL {
            trigger_background_refresh();
        }
        return cached;
    }
    // A cold cache is answered with the platform's own answer, not a
    // guess of dark: the first paint under `auto` is the user's theme,
    // and the probe runs once, the same cost the startup prime pays.
    prime_system_is_light()
}

/// Parses an explicit mode override string (`light` -> `Some(true)`, `dark` -> `Some(false)`).
pub fn parse_mode_override(value: &str) -> Option<bool> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("light") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("dark") {
        Some(false)
    } else {
        None
    }
}

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
/// Parses a `gsettings get org.gnome.desktop.interface color-scheme` output string.
pub fn parse_gsettings_is_light(output: &str) -> Option<bool> {
    let trimmed = output.trim().trim_matches('\'');
    if trimmed.eq_ignore_ascii_case("prefer-light") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("prefer-dark") {
        Some(false)
    } else if trimmed.eq_ignore_ascii_case("default") {
        // `default` follows the GTK theme, which is light unless it says
        // dark: a stock light GNOME is not a dark launcher.
        Some(true)
    } else {
        None
    }
}

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
/// Infers light/dark from KDE `kdeglobals` content (`BackgroundNormal` luminance or scheme name).
pub fn parse_kdeglobals_is_light(content: &str) -> Option<bool> {
    let mut section = "";
    let mut scheme_hint: Option<bool> = None;
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = &line[1..line.len() - 1];
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if section.eq_ignore_ascii_case("Colors:Window")
            && key.eq_ignore_ascii_case("BackgroundNormal")
        {
            let mut rgb = val.split(',').filter_map(|p| p.trim().parse::<u32>().ok());
            if let (Some(r), Some(g), Some(b)) = (rgb.next(), rgb.next(), rgb.next()) {
                let luma = (2126 * r + 7152 * g + 722 * b) / 10_000;
                return Some(luma >= 128);
            }
        }
        if section.eq_ignore_ascii_case("General")
            && (key.eq_ignore_ascii_case("ColorScheme")
                || key.eq_ignore_ascii_case("LookAndFeelPackage"))
            && scheme_hint.is_none()
        {
            let lower = val.to_ascii_lowercase();
            if lower.contains("dark") || lower.contains("obsidian") || lower.contains("noir") {
                scheme_hint = Some(false);
            } else if lower.contains("light") {
                scheme_hint = Some(true);
            }
        }
    }
    scheme_hint
}

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
/// Infers light/dark from a `GTK_THEME` string when `gsettings` is unavailable.
pub fn parse_gtk_theme_is_light(gtk_theme: &str) -> Option<bool> {
    let lower = gtk_theme.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.ends_with(":dark") || lower.ends_with("-dark") || lower.contains("dark") {
        Some(false)
    } else {
        // GTK's convention: the dark variant carries the marker, the
        // bare name is the light one. `Adwaita` without a suffix is a
        // light theme, not an unknown that falls through to dark.
        Some(true)
    }
}

#[cfg(windows)]
fn detect_platform() -> bool {
    type Hkey = isize;
    const HKEY_CURRENT_USER: Hkey = -2147483647i32 as isize;
    const KEY_READ: u32 = 0x20019;
    const REG_DWORD: u32 = 4;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            hkey: Hkey,
            subkey: *const u16,
            options: u32,
            sam: u32,
            result: *mut Hkey,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: Hkey,
            name: *const u16,
            reserved: *mut u32,
            reg_type: *mut u32,
            data: *mut u8,
            len: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: Hkey) -> i32;
    }

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
        .encode_utf16()
        .collect();
    let value_name: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
    let mut hkey: Hkey = 0;
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != 0 {
        return false;
    }
    let mut reg_type = 0u32;
    let mut val = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let qstatus = unsafe {
        RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            std::ptr::null_mut(),
            &mut reg_type,
            (&mut val as *mut u32).cast::<u8>(),
            &mut size,
        )
    };
    unsafe {
        RegCloseKey(hkey);
    }
    qstatus == 0 && reg_type == REG_DWORD && val != 0
}

#[cfg(target_os = "macos")]
fn detect_platform() -> bool {
    let Ok(out) = std::process::Command::new("defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .output()
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    !out.status.success() || !text.trim().eq_ignore_ascii_case("dark")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn detect_platform() -> bool {
    if let Ok(out) = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        && out.status.success()
        && let Some(light) = parse_gsettings_is_light(&String::from_utf8_lossy(&out.stdout))
    {
        return light;
    }
    if let Ok(out) = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "gtk-theme"])
        .output()
        && out.status.success()
        && let Some(light) = parse_gtk_theme_is_light(
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .trim_matches('\''),
        )
    {
        return light;
    }
    if let Ok(gtk) = std::env::var("GTK_THEME")
        && let Some(light) = parse_gtk_theme_is_light(&gtk)
    {
        return light;
    }
    let kde_path = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .map(|d| d.join("kdeglobals"));
    if let Some(path) = kde_path
        && let Ok(content) = std::fs::read_to_string(path)
        && let Some(light) = parse_kdeglobals_is_light(&content)
    {
        return light;
    }
    false
}

#[cfg(not(any(windows, unix)))]
fn detect_platform() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mode_override_gsettings_and_gtk_theme() {
        assert_eq!(parse_mode_override("light"), Some(true));
        assert_eq!(parse_mode_override(" LIGHT "), Some(true));
        assert_eq!(parse_mode_override("dark"), Some(false));
        assert_eq!(parse_mode_override("auto"), None);

        assert_eq!(parse_gsettings_is_light("'prefer-light'\n"), Some(true));
        assert_eq!(parse_gsettings_is_light("'prefer-dark'"), Some(false));
        // `default` follows the light GTK theme: a stock light GNOME is
        // not a dark launcher.
        assert_eq!(parse_gsettings_is_light("'default'"), Some(true));

        assert_eq!(parse_gtk_theme_is_light("Adwaita:dark"), Some(false));
        assert_eq!(parse_gtk_theme_is_light("Breeze-Dark"), Some(false));
        assert_eq!(parse_gtk_theme_is_light("Adwaita:light"), Some(true));
        // The bare name is the light variant: GTK marks the dark one.
        assert_eq!(parse_gtk_theme_is_light("Adwaita"), Some(true));
        assert_eq!(parse_gtk_theme_is_light(""), None);

        assert_eq!(
            parse_kdeglobals_is_light("[Colors:Window]\nBackgroundNormal=35,38,41\n"),
            Some(false)
        );
        assert_eq!(
            parse_kdeglobals_is_light("[Colors:Window]\nBackgroundNormal=239,240,241\n"),
            Some(true)
        );
        assert_eq!(
            parse_kdeglobals_is_light("[General]\nColorScheme=BreezeDark\n"),
            Some(false)
        );
    }
}
