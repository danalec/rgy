// SPDX-License-Identifier: Apache-2.0

//! Custom user JSON themes loaded from `~/.config/rgy/themes/*.json`
//! (or `%APPDATA%\rgy\themes\*.json` on Windows) and validated against WCAG-AA.

use std::path::{Path, PathBuf};

use rgy_launcher::theme::{Rgb, Theme};
use rgy_proto::read_json;

/// Directory holding custom `*.json` user themes, if a config root exists.
pub fn themes_dir() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("RGY_THEMES_DIR") {
        let p = PathBuf::from(custom);
        return Some(p);
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return Some(PathBuf::from(appdata).join("rgy").join("themes"));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("rgy").join("themes"));
    }
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(|h| PathBuf::from(h).join(".config").join("rgy").join("themes"))
}

/// Parses and validates a single JSON theme object.
///
/// Requires all 8 canonical colour roles (`background`, `text`, `dim`, `accent`,
/// `matched`, `good`, `selected`, `border`) and enforces WCAG-AA legibility.
pub fn parse_theme_json(content: &str) -> Option<Theme> {
    let json = read_json(content)?;
    let get = |role: &str| json.get(role)?.as_str().and_then(Rgb::parse);
    let theme = Theme {
        background: get("background")?,
        text: get("text")?,
        dim: get("dim")?,
        accent: get("accent")?,
        matched: get("matched")?,
        good: get("good")?,
        selected: get("selected")?,
        border: get("border")?,
    };
    theme.wcag_legible().then_some(theme)
}

/// Loads all valid WCAG-AA `*.json` theme files inside `dir`, sorted by name.
pub fn load_from_dir(dir: &Path) -> Vec<(String, Theme)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem.is_empty() || Theme::is_auto(stem) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(theme) = parse_theme_json(&content) {
            out.push((stem.to_string(), theme));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Loads all custom user themes from the default theme directory.
pub fn load_all() -> Vec<(String, Theme)> {
    let Some(dir) = themes_dir() else {
        return Vec::new();
    };
    load_from_dir(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_valid_wcag_json_theme_and_rejects_broken_ones() {
        let dir = std::env::temp_dir().join(format!("rgy-custom-themes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp theme dir");

        let valid = r##"{
            "background": "#1E1E2E",
            "text": "#CDD6F4",
            "dim": "#9399B2",
            "accent": "#89B4FA",
            "matched": "#F9E2AF",
            "good": "#A6E3A1",
            "selected": "#313244",
            "border": "#585B70"
        }"##;
        // Low-contrast broken theme (black text on black background) must be rejected.
        let illegible = r##"{
            "background": "#111111",
            "text": "#181818",
            "dim": "#222222",
            "accent": "#181818",
            "matched": "#181818",
            "good": "#222222",
            "selected": "#111111",
            "border": "#111111"
        }"##;
        // Missing role must be rejected.
        let incomplete = r##"{ "background": "#000000" }"##;

        std::fs::write(dir.join("catppuccin-custom.json"), valid).unwrap();
        std::fs::write(dir.join("broken.json"), illegible).unwrap();
        std::fs::write(dir.join("incomplete.json"), incomplete).unwrap();

        let loaded = load_from_dir(&dir);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].0, "catppuccin-custom");
        assert!(loaded[0].1.wcag_legible());
    }
}
