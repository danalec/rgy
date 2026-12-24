// SPDX-License-Identifier: AGPL-3.0-only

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

/// Parse one theme, and say why it was refused when it was.
///
/// Requires the 8 canonical colour roles (`background`, `text`, `dim`, `accent`,
/// `matched`, `good`, `selected`, `border`), derives the optional `hover` role
/// when absent, and enforces WCAG-AA legibility.
///
/// A theme that fails the gate disappears from the picker; a refusal
/// with no reason is a file the user cannot fix. The reason names the
/// missing role or the pair and ratio that failed.
pub fn parse_theme_json_with_reason(content: &str) -> Result<Theme, String> {
    let plain = rgx_core::tanukijson::strip_jsonc(content)
        .map_err(|_| String::from("unclosed /* comment"))?;
    let json = read_json(&plain).ok_or_else(|| String::from("not a JSON object"))?;
    let get = |role: &str| -> Result<Rgb, String> {
        json.get(role)
            .and_then(|v| v.as_str())
            .and_then(Rgb::parse)
            .ok_or_else(|| format!("missing or invalid colour role '{role}'"))
    };
    let background = get("background")?;
    let selected = get("selected")?;
    let hover = json
        .get("hover")
        .and_then(|v| v.as_str())
        .and_then(Rgb::parse)
        .unwrap_or_else(|| Theme::hover_from(background, selected));
    let theme = Theme {
        background,
        text: get("text")?,
        dim: get("dim")?,
        accent: get("accent")?,
        matched: get("matched")?,
        good: get("good")?,
        selected,
        hover,
        border: get("border")?,
    };
    match theme.wcag_report() {
        None => Ok(theme),
        Some(reason) => Err(format!("not legible: {reason}")),
    }
}

/// The themes and the refusals: a file that failed the gate is named with
/// its reason, so a theme that disappeared from the picker can be fixed.
pub fn load_from_dir_with_problems(dir: &Path) -> (Vec<(String, Theme)>, Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (Vec::new(), Vec::new());
    };
    let mut out = Vec::new();
    let mut problems = Vec::new();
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
            problems.push(format!("theme '{stem}' could not be read"));
            continue;
        };
        match parse_theme_json_with_reason(&content) {
            Ok(theme) => out.push((stem.to_string(), theme)),
            Err(reason) => problems.push(format!("theme '{stem}' refused: {reason}")),
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    (out, problems)
}

/// Loads all custom user themes from the default theme directory.
pub fn load_all() -> Vec<(String, Theme)> {
    load_all_with_problems().0
}

/// The themes and the refusals from the default theme directory.
pub fn load_all_with_problems() -> (Vec<(String, Theme)>, Vec<String>) {
    let Some(dir) = themes_dir() else {
        return (Vec::new(), Vec::new());
    };
    load_from_dir_with_problems(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_valid_wcag_json_theme_and_rejects_broken_ones() {
        let dir = std::env::temp_dir().join(format!("rgy-custom-themes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp theme dir");

        // The lifted catppuccin values (2026-12-15 contrast gate): the
        // published dim/selected sit below the word-on-band floor.
        let valid = r##"{
            "background": "#1E1E2E",
            "text": "#CDD6F4",
            "dim": "#A3A6B8",
            "accent": "#89B4FA",
            "matched": "#F9E2AF",
            "good": "#A6E3A1",
            "selected": "#393A4B",
            "border": "#45475A"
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

        let (loaded, problems) = load_from_dir_with_problems(&dir);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].0, "catppuccin-custom");
        assert!(loaded[0].1.wcag_legible());
        // The refusals are named with their reasons: a theme that
        // disappeared from the picker can be fixed.
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(
            problems
                .iter()
                .any(|p| p.contains("broken") && p.contains("not legible")),
            "{problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|p| p.contains("incomplete") && p.contains("role")),
            "{problems:?}"
        );
    }

    #[test]
    fn custom_theme_accepts_jsonc_comments_and_trailing_commas() {
        let jsonc = r##"// custom palette with comments and trailing commas
        {
            "background": "#1E1E2E", /* surface */
            "text": "#CDD6F4",
            "dim": "#A3A6B8",
            "accent": "#89B4FA",
            "matched": "#F9E2AF",
            "good": "#A6E3A1",
            "selected": "#393A4B",
            "border": "#45475A",
        }"##;
        let theme = parse_theme_json_with_reason(jsonc).expect("JSONC custom theme parses");
        assert!(theme.wcag_legible());
    }
}
