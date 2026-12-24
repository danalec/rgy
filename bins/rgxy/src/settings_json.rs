// SPDX-License-Identifier: AGPL-3.0-only

//! Hand-edited JSONC override layer over `settings.tsv`. Keys set here win

use std::io::{Read as _, Write as _};
use std::path::Path;

use rgy_launcher::backdrop::{AdaptiveMode, AdaptiveStrategy};
use rgy_launcher::bindings::{Binding, Shortcut};
use rgy_launcher::latency::LatencyDisplay;
use rgy_launcher::layer::SearchMode;
use rgy_launcher::layout::PlusSide;
use rgy_launcher::settings::{
    AdapterPolicy, CloudFilter, CornerStyle, DecimalPoint, EmptyView, Hotkey, NewlineKey,
    PreviewLayout, Settings, SparkStyle, SymlinkFilter,
};
use rgy_launcher::vision::{VisionProfile, VisionSurface};
use rgy_launcher::{LangOrder, Overrides, Rgb, Sort, Theme};
use rgy_proto::{Json, escape_json_string, read_json};

/// The version of the object this launcher reads.
const VERSION: f64 = 1.0;

/// The largest file that is read: a settings file is a few kilobytes.
const MAX_BYTES: u64 = 256 * 1024;

/// What the file says.
#[derive(Debug, Default)]
pub struct File {
    pub held: Overrides,
    pub problems: Vec<String>,
}

impl File {
    /// A file nothing is taken from, and why.
    fn ignored(reason: &str) -> File {
        File {
            held: Overrides::default(),
            problems: vec![format!("settings.json was ignored: {reason}")],
        }
    }
}

/// Read the file. One that is not there sets nothing and is no problem.
pub fn read(path: &Path) -> File {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return File::default(),
        Err(err) => return File::ignored(&err.to_string()),
    };
    let mut text = String::new();
    if let Err(err) = file.take(MAX_BYTES + 1).read_to_string(&mut text) {
        return File::ignored(&err.to_string());
    }
    if text.len() as u64 > MAX_BYTES {
        return File::ignored("it is larger than 256 KiB");
    }
    if rgx_core::tanukijson::strip_jsonc_str_in_place(&mut text).is_err() {
        return File::ignored("a /* comment is not closed");
    }
    parse_plain(&text)
}

/// Invalid objects or wrong versions return an empty `Overrides`; bad keys are reported individually.
#[allow(dead_code)]
pub fn parse(text: &str) -> File {
    let Ok(plain) = rgx_core::tanukijson::strip_jsonc(text) else {
        return File::ignored("a /* comment is not closed");
    };
    parse_plain(&plain)
}

fn parse_plain(plain: &str) -> File {
    let fields = match read_json(plain) {
        Some(Json::Obj(fields)) => fields,
        Some(_) => return File::ignored("it is not an object"),
        None => return File::ignored("it is not valid JSON with comments"),
    };
    if fields
        .iter()
        .any(|(key, value)| key == "version" && value.as_num() != Some(VERSION))
    {
        return File::ignored("this launcher reads \"version\": 1");
    }
    let mut file = File::default();
    let mut custom_themes: Option<Vec<(String, Theme)>> = None;
    for (key, value) in &fields {
        if key == "version" || key == "$schema" {
            continue;
        }
        if file.held.holds(key) {
            file.problems.push(format!(
                "settings.json: {key} is set more than once; the last good value wins"
            ));
        }
        if let Err(reason) = take(&mut file, key, value, &mut custom_themes) {
            file.problems.push(format!("settings.json: {key} {reason}"));
        }
    }
    file
}

/// Take one key into the file, or say why not.
fn take(
    file: &mut File,
    key: &str,
    value: &Json,
    custom_themes: &mut Option<Vec<(String, Theme)>>,
) -> Result<(), String> {
    match key {
        "overlay.theme" | "tui.theme" | "fzf.theme" | "cas.theme" | "calc.theme" => {
            let name = string(value)?;
            let is_cas = matches!(key, "cas.theme" | "calc.theme");
            let known = (is_cas && Theme::is_inherit(name))
                || Theme::is_auto(name)
                || Theme::named(name).is_some()
                || custom_themes
                    .get_or_insert_with(crate::custom_themes::load_all)
                    .iter()
                    .any(|(n, _)| n == name);
            if !known {
                return Err(format!(
                    "names no theme: {}auto, {}",
                    if is_cas { "inherit, " } else { "" },
                    Theme::names().join(", ")
                ));
            }
            file.held.set(key, name);
        }
        "overlay.theme.dark" | "overlay.theme.light" => {
            let name = string(value)?;
            let known = !Theme::is_auto(name)
                && (Theme::named(name).is_some()
                    || custom_themes
                        .get_or_insert_with(crate::custom_themes::load_all)
                        .iter()
                        .any(|(n, _)| n == name));
            if !known {
                return Err(format!("names no theme: {}", Theme::names().join(", ")));
            }
            file.held.set(key, name);
        }
        "empty.show" => {
            let raw = string(value)?;
            if EmptyView::named(raw).is_none() {
                return Err("must be \"hint\", \"recent\", or \"stars\"".to_string());
            }
            file.held.set(key, raw);
        }
        "preview.layout" => {
            let raw = string(value)?;
            if PreviewLayout::named(raw).is_none() {
                return Err("must be \"overlay\" or \"split\"".to_string());
            }
            file.held.set(key, raw);
        }
        "input.newline" => {
            let raw = string(value)?;
            if NewlineKey::named(raw).is_none() {
                return Err(
                    "must be \"shift+enter\", \"ctrl+enter\", \"alt+enter\", or \"enter\""
                        .to_string(),
                );
            }
            file.held.set(key, raw);
        }
        "filter.symlinks" => {
            let raw = string(value)?;
            if SymlinkFilter::named(raw).is_none() {
                return Err("must be \"show\", \"dedup\", or \"hide\"".to_string());
            }
            file.held.set(key, raw);
        }
        "filter.cloud" => {
            let raw = string(value)?;
            if CloudFilter::named(raw).is_none() {
                return Err("must be \"show\", \"hide\", or \"only\"".to_string());
            }
            file.held.set(key, raw);
        }
        "adapters.policy" => {
            let raw = string(value)?;
            if AdapterPolicy::named(raw).is_none() {
                return Err("must be \"source\", \"render\", or \"both\"".to_string());
            }
            file.held.set(key, raw);
        }
        "latency.display" => {
            let raw = string(value)?;
            if LatencyDisplay::named(raw).is_none() {
                return Err(
                    "must be \"full\", \"average\", \"last\", \"stats\", or \"off\"".to_string(),
                );
            }
            file.held.set(key, raw);
        }
        "latency.graph_style" => {
            let raw = string(value)?;
            if SparkStyle::named(raw).is_none() {
                return Err("must be \"bars\" or \"blocks\"".to_string());
            }
            file.held.set(key, raw);
        }
        "overlay.corners" => {
            let raw = string(value)?;
            if CornerStyle::named(raw).is_none() {
                return Err("must be \"rounded\" or \"sharp\"".to_string());
            }
            file.held.set(key, raw);
        }
        "adaptive.backdrop" => {
            let raw = string(value)?;
            if AdaptiveMode::named(raw).is_none() {
                return Err("must be \"off\", \"suggest\", or \"auto\"".to_string());
            }
            file.held.set(key, raw);
        }
        "adaptive.strategy" => {
            let raw = string(value)?;
            if AdaptiveStrategy::named(raw).is_none() {
                return Err("must be \"harmony\" or \"contrast\"".to_string());
            }
            file.held.set(key, raw);
        }
        "vision.profile" => {
            let raw = string(value)?;
            if VisionProfile::named(raw).is_none() {
                return Err(
                    "must be \"off\", \"protanopia\", \"deuteranopia\", \"tritanopia\", \"achromatopsia\", or \"custom\""
                        .to_string(),
                );
            }
            file.held.set(key, raw);
        }
        "vision.surface" => {
            let raw = string(value)?;
            if VisionSurface::named(raw).is_none() {
                return Err(
                    "must be \"deep-dark\", \"slate\", \"soft-light\", or \"high-contrast\""
                        .to_string(),
                );
            }
            file.held.set(key, raw);
        }
        "vision.accent" | "vision.match" => {
            let raw = string(value)?;
            let trimmed = raw.trim();
            if !(trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("auto")
                || trimmed.eq_ignore_ascii_case("none")
                || Rgb::parse(trimmed).is_some())
            {
                return Err("must be \"auto\" or a colour such as \"#1a2b3c\"".to_string());
            }
            file.held.set(key, trimmed);
        }
        "language" => {
            let raw = string(value)?;
            if !raw.trim().eq_ignore_ascii_case("auto")
                && rgy_launcher::Lang::try_from_code(raw).is_none()
            {
                return Err("must be \"auto\" or a supported ISO 639 language code".to_string());
            }
            file.held.set(key, raw);
        }
        "overlay.width" | "overlay.rows" | "overlay.x" | "overlay.y" | "overlay.alpha"
        | "overlay.zoom" => {
            let number = value
                .as_num()
                .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= f64::from(u32::MAX))
                .ok_or("must be a whole number, zero or more, without quotes")?
                as u32;
            file.held.set(key, &number.to_string());
            // The model clamps; a value that moved is worth a sentence.
            let mut probe = Settings::default();
            file.held.apply(&mut probe);
            let overlay = probe.overlay;
            let kept = match key {
                "overlay.width" => overlay.width,
                "overlay.rows" => overlay.rows,
                "overlay.x" => overlay.x,
                "overlay.y" => overlay.y,
                "overlay.zoom" => overlay.zoom,
                _ => overlay.alpha,
            };
            if kept != number {
                return Err(format!("is out of range; {kept} is used"));
            }
        }
        "hotkey" => {
            let spelled = string(value)?;
            if Hotkey::parse(spelled).is_none() {
                return Err("is not a shortcut such as \"combo alt+space\"".to_string());
            }
            file.held.set(key, spelled);
        }
        "calc.decimal" | "cas.decimal" => {
            let raw = string(value)?;
            if DecimalPoint::named(raw).is_none() {
                return Err("must be one of \"auto\", \"dot\", \"comma\"".to_string());
            }
            file.held.set(key, raw);
        }
        "cas.font" | "calc.font" => {
            let raw = string(value)?.trim();
            if raw.is_empty()
                || raw.eq_ignore_ascii_case("auto")
                || raw.eq_ignore_ascii_case(Theme::INHERIT)
            {
                file.held.set(key, Theme::INHERIT);
            } else {
                file.held.set(key, raw);
            }
        }
        "cas.font_size" | "calc.font_size" => {
            if let Some(raw) = value.as_str() {
                let t = raw.trim();
                if t.is_empty()
                    || t.eq_ignore_ascii_case("auto")
                    || t.eq_ignore_ascii_case(Theme::INHERIT)
                    || t == "0"
                {
                    file.held.set(key, "auto");
                } else {
                    return Err("must be \"auto\" or an integer between 10 and 28".to_string());
                }
            } else if let Some(n) = value
                .as_num()
                .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= 255.0)
            {
                let v = n as u8;
                if v == 0 {
                    file.held.set(key, "auto");
                } else {
                    let clamped = v.clamp(
                        rgy_launcher::settings::MIN_CAS_FONT_SIZE,
                        rgy_launcher::settings::MAX_CAS_FONT_SIZE,
                    );
                    file.held.set(key, &clamped.to_string());
                }
            } else {
                return Err("must be \"auto\" or an integer between 10 and 28".to_string());
            }
        }
        "cas.syntax" | "calc.syntax" => {
            let raw = string(value)?;
            if rgy_launcher::CasSyntax::named(raw).is_none() {
                let choices: Vec<&str> = rgy_launcher::CasSyntax::ALL
                    .iter()
                    .map(|p| p.name())
                    .collect();
                return Err(format!("must be one of: {}", choices.join(", ")));
            }
            file.held.set(key, raw);
        }
        key if key.starts_with("cas.syntax.") || key.starts_with("calc.syntax.") => {
            let role = key
                .strip_prefix("cas.syntax.")
                .or_else(|| key.strip_prefix("calc.syntax."))
                .unwrap_or("");
            let mut probe = rgy_launcher::CasSyntaxOverrides::default();
            if !probe.set_role(role, None) {
                return Err(format!("unknown CAS syntax role \"{role}\""));
            }
            let raw = string(value)?.trim();
            if !raw.is_empty()
                && !raw.eq_ignore_ascii_case("auto")
                && !raw.eq_ignore_ascii_case("default")
                && Rgb::parse(raw).is_none()
            {
                return Err("must be \"auto\" or a hex colour like \"#ff9e64\"".to_string());
            }
            file.held.set(key, raw);
        }
        "icons.style" | "icon.style" | "cas.icons" => {
            let raw = string(value)?.trim();
            if raw.is_empty()
                || raw == "."
                || raw.contains('/')
                || raw.contains('\\')
                || raw.contains("..")
            {
                return Err(
                    "must be a built-in icon style (system, minimal, classic, rounded, mono, text, hidden) or a custom pack folder name"
                        .to_string(),
                );
            }
            file.held.set(key, raw);
        }
        "icons.color" | "icons.colour" | "icon.color" => {
            let raw = string(value)?.trim();
            if !raw.is_empty()
                && !raw.eq_ignore_ascii_case("auto")
                && !raw.eq_ignore_ascii_case("none")
                && !raw.eq_ignore_ascii_case("theme")
                && Rgb::parse(raw).is_none()
            {
                return Err("must be \"auto\" or a hex colour like \"#7aa2f7\"".to_string());
            }
            file.held.set(key, raw);
        }
        key if key.starts_with("icons.")
            || key.starts_with("icon.")
            || key == "cas.icon.load"
            || key == "cas.icon.save" =>
        {
            let slot_key = match key {
                "cas.icon.load" => "cas-load",
                "cas.icon.save" => "cas-save",
                other => other,
            };
            if rgy_launcher::IconSlot::named(slot_key).is_none() {
                return Err(format!("unknown icon slot \"{key}\""));
            }
            let raw = string(value)?;
            file.held.set(key, raw);
        }
        "esc.clear" | "overlay.keep_open" | "keep.open" | "overlay.pin" | "window.pin"
        | "calc.enabled" | "cas.enabled" | "cas.keep_open" | "calc.keep_open" | "cas.pin"
        | "tabs.keep_query" | "overlay.hover" | "overlay.resize_hud" | "vision.aaa"
        | "vision.cues" => {
            let flag = json_bool(value)?;
            file.held.set(key, if flag { "on" } else { "off" });
        }
        "tabs.active" => {
            let number = value
                .as_num()
                .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= usize::MAX as f64)
                .ok_or("must be a whole number, zero or more, without quotes")?
                as usize;
            file.held.set(key, &number.to_string());
        }
        "lang.default" => {
            let raw = string(value)?;
            let parsed = LangOrder::parse(raw);
            let formatted = parsed.format_csv();
            file.held.set(key, &formatted);
        }
        // Accept keys written by `settings.tsv` so copied lines work here too.
        "wheel.delta" | "scroll.step" | "scroll.delta" | "wheel.rows" => {
            let number = value
                .as_num()
                .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= f64::from(u32::MAX))
                .ok_or("must be a whole number, zero or more, without quotes")?
                as u32;
            file.held.set(key, &number.to_string());
            let mut probe = Settings::default();
            file.held.apply(&mut probe);
            if probe.wheel_delta != number {
                return Err(format!("is out of range; {} is used", probe.wheel_delta));
            }
        }
        "scroll.fast" => {
            let number = value
                .as_num()
                .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= f64::from(u32::MAX))
                .ok_or("must be a whole number, zero or more, without quotes")?
                as u32;
            file.held.set(key, &number.to_string());
            let mut probe = Settings::default();
            file.held.apply(&mut probe);
            if probe.scroll_fast != number {
                return Err(format!("is out of range; {} is used", probe.scroll_fast));
            }
        }
        "results.limit" => {
            if let Some(raw) = value.as_str() {
                let trimmed = raw.trim();
                if trimmed.eq_ignore_ascii_case("max") || trimmed.eq_ignore_ascii_case("unlimited")
                {
                    file.held
                        .set(key, &rgy_launcher::MAX_RESULTS_LIMIT.to_string());
                } else {
                    return Err("must be a whole number (10–100000) or \"unlimited\"".to_string());
                }
            } else {
                let number = value
                    .as_num()
                    .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= f64::from(u32::MAX))
                    .ok_or("must be a whole number (10–100000) or \"unlimited\"")?
                    as u32;
                file.held.set(key, &number.to_string());
                let mut probe = Settings::default();
                file.held.apply(&mut probe);
                if probe.max_results != number {
                    return Err(format!("is out of range; {} is used", probe.max_results));
                }
            }
        }
        "list.sort" => {
            let raw = string(value)?;
            let trimmed = raw.trim();
            if !(trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("inherit")
                || trimmed.eq_ignore_ascii_case("global")
                || Sort::named(trimmed).is_some())
            {
                return Err(
                    "must be \"global\", \"score\", \"name\", \"modified\", or \"index\""
                        .to_string(),
                );
            }
            file.held.set(key, trimmed);
        }
        "tabs.plus" => {
            let raw = string(value)?;
            let trimmed = raw.trim();
            if PlusSide::named(trimmed).is_none() {
                return Err("must be \"left\" or \"right\"".to_string());
            }
            file.held.set(key, trimmed);
        }
        "tabs" => {
            let number = value
                .as_num()
                .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= usize::MAX as f64)
                .ok_or("must be a whole number, zero or more, without quotes")?
                as usize;
            file.held.set(key, &number.to_string());
        }
        key if key.starts_with("tab.") => {
            let rest = key.strip_prefix("tab.").unwrap_or_default();
            let Some((idx_str, field)) = rest.split_once('.') else {
                return Err("is not a key this launcher knows".to_string());
            };
            let Ok(idx) = idx_str.parse::<usize>() else {
                return Err("must name a numeric tab index".to_string());
            };
            if idx >= rgy_launcher::tabs::Tabs::MAX {
                return Err(format!(
                    "tab index must be < {}",
                    rgy_launcher::tabs::Tabs::MAX
                ));
            }
            match field {
                "pinned" | "keep_open" => {
                    let flag = json_bool(value)?;
                    file.held.set(key, if flag { "on" } else { "off" });
                }
                "langs" => {
                    let raw = string(value)?;
                    let parsed = LangOrder::parse(raw);
                    file.held.set(key, &parsed.format_csv());
                }
                "sort" => {
                    let raw = string(value)?;
                    let trimmed = raw.trim();
                    if !(trimmed.is_empty()
                        || trimmed.eq_ignore_ascii_case("inherit")
                        || trimmed.eq_ignore_ascii_case("global")
                        || Sort::named(trimmed).is_some())
                    {
                        return Err(
                            "must be \"global\", \"score\", \"name\", \"modified\", or \"index\""
                                .to_string(),
                        );
                    }
                    file.held.set(key, trimmed);
                }
                "mode" => {
                    let raw = string(value)?;
                    let trimmed = raw.trim();
                    if !(trimmed.is_empty()
                        || trimmed.eq_ignore_ascii_case("inherit")
                        || trimmed.eq_ignore_ascii_case("auto")
                        || SearchMode::named(trimmed).is_some())
                    {
                        return Err(
                            "must be \"auto\", \"names\", \"content\", \"semantic\", or \"hybrid\""
                                .to_string(),
                        );
                    }
                    file.held.set(key, trimmed);
                }
                "accent" => {
                    let raw = string(value)?;
                    let trimmed = raw.trim();
                    if !(trimmed.is_empty()
                        || trimmed.eq_ignore_ascii_case("none")
                        || trimmed.eq_ignore_ascii_case("off")
                        || trimmed.eq_ignore_ascii_case("auto")
                        || Rgb::parse(trimmed).is_some())
                    {
                        return Err("must be \"none\" or a colour such as \"#1a2b3c\"".to_string());
                    }
                    file.held.set(key, trimmed);
                }
                "label" | "filters" => {
                    let raw = string(value)?;
                    file.held.set(key, raw);
                }
                _ => return Err("is not a key this launcher knows".to_string()),
            }
        }
        key if key.starts_with("shortcut.") => {
            let Some(name) = key.strip_prefix("shortcut.") else {
                return Err("is not a key this launcher knows".to_string());
            };
            if Shortcut::named(name).is_none() {
                return Err("is not a shortcut this launcher knows".to_string());
            }
            let spelled = string(value)?;
            if Binding::named(spelled).is_none() {
                return Err(format!(
                    "is not an action this launcher knows: {}",
                    Binding::ALL
                        .iter()
                        .map(|binding| binding.name())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            file.held.set(key, spelled);
        }
        "fzf-arg" => {
            let args = value
                .as_array()
                .and_then(|items| {
                    items
                        .iter()
                        .map(|item| item.as_str().map(str::to_string))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or("must be a list of strings")?;
            file.held.set_fzf_args(args);
        }
        _ => {
            let known = key.split_once(".colour.").is_some_and(|(face, role)| {
                matches!(face, "overlay" | "tui" | "fzf" | "cas" | "calc")
                    && Theme::role_names().contains(&role)
            });
            if !known {
                return Err("is not a key this launcher knows".to_string());
            }
            let colour = string(value)?;
            if Rgb::parse(colour).is_none() {
                return Err("must be a colour such as \"#1a2b3c\"".to_string());
            }
            file.held.set(key, colour);
        }
    }
    Ok(())
}

fn json_bool(value: &Json) -> Result<bool, String> {
    match value {
        Json::Bool(b) => Ok(*b),
        Json::Str(s) => match s.trim().to_ascii_lowercase().as_str() {
            "on" | "true" | "1" | "yes" => Ok(true),
            "off" | "false" | "0" | "no" => Ok(false),
            _ => Err("must be true/false or on/off".to_string()),
        },
        _ => Err("must be a boolean".to_string()),
    }
}

fn string(value: &Json) -> Result<&str, String> {
    value.as_str().ok_or_else(|| "must be a string".to_string())
}

/// Build a quoted JSON string value for generated settings comments.
fn quoted(text: &str) -> String {
    format!("\"{}\"", escape_json_string(text))
}

/// One commented-out group of the template.
fn section(out: &mut String, note: &str, lines: Vec<(String, String)>) {
    use std::fmt::Write as _;
    let _ = writeln!(out, "\n  // {note}");
    for (key, value) in lines {
        let escaped = escape_json_string(&key);
        let _ = writeln!(out, "  // \"{escaped}\": {value},");
    }
}

/// Render an all-commented template mirroring `settings` (inert until uncommented).
pub fn template(settings: &Settings) -> String {
    let overlay = &settings.overlay;
    let mut out = String::with_capacity(4096);
    out.push_str(
        "// rgy settings. Comments and trailing commas are allowed.\n\
         //\n\
         // Remove the // before a line to set it. A key set here wins over the\n\
         // settings panel, which shows it as [json] and does not change it.\n\
         // rgy never rewrites this file. Restart rgxy after editing it.\n\
         //\n\
         // The values below are a copy of the settings on the day this file was\n\
         // made; later panel changes are not copied here.\n\
         {\n  \"version\": 1,\n",
    );
    let line = |key: &str, value: String| (key.to_string(), value);
    let colours = |face: &str, overrides: &[(&'static str, Rgb)]| {
        overrides
            .iter()
            .map(|(role, colour)| (format!("{face}.colour.{role}"), quoted(&colour.hex())))
            .collect::<Vec<_>>()
    };

    section(
        &mut out,
        &format!(
            "Themes: auto, {}, or custom *.json in themes dir.",
            Theme::names().join(", ")
        ),
        vec![
            line("overlay.theme", quoted(&overlay.palette.template)),
            line("overlay.theme.dark", quoted(&settings.theme_dark)),
            line("overlay.theme.light", quoted(&settings.theme_light)),
            line("tui.theme", quoted(&settings.tui.template)),
            line("fzf.theme", quoted(&settings.fzf.palette.template)),
            line("cas.theme", quoted(&settings.cas_palette.template)),
            line("cas.syntax", quoted(settings.cas_syntax.name())),
            line("cas.font", quoted(&settings.cas_font)),
            line(
                "cas.font_size",
                if settings.cas_font_size == 0 {
                    quoted("auto")
                } else {
                    settings.cas_font_size.to_string()
                },
            ),
            line("icons.style", quoted(&settings.icons.style)),
        ],
    );
    section(
        &mut out,
        "Empty search bar display (\"hint\", \"recent\", or \"stars\") and preview layout (\"overlay\" or \"split\").",
        vec![
            line("empty.show", quoted(settings.empty_view.name())),
            line("results.limit", settings.max_results.to_string()),
            line("adapters.policy", quoted(settings.adapter_policy.name())),
            line("preview.layout", quoted(settings.preview_layout.name())),
            line("input.newline", quoted(settings.newline_key.name())),
            line("filter.symlinks", quoted(settings.symlinks.name())),
            line("filter.cloud", quoted(settings.cloud.name())),
            line("latency.display", quoted(settings.latency_display.name())),
            line("latency.graph_style", quoted(settings.spark_style.name())),
            line("overlay.corners", quoted(settings.corners.name())),
            line("overlay.hover", settings.hover_highlight.to_string()),
            line("overlay.resize_hud", settings.resize_hud.to_string()),
            line(
                "language",
                quoted(settings.language.map_or("auto", |l| l.code())),
            ),
            line(
                "adaptive.backdrop",
                quoted(settings.adaptive_backdrop.name()),
            ),
            line(
                "adaptive.strategy",
                quoted(settings.adaptive_strategy.name()),
            ),
            line("vision.profile", quoted(settings.vision.profile.name())),
            line("vision.surface", quoted(settings.vision.surface.name())),
            line(
                "vision.accent",
                quoted(
                    &settings
                        .vision
                        .accent_color
                        .map_or_else(|| "auto".to_string(), |c| c.hex()),
                ),
            ),
            line(
                "vision.match",
                quoted(
                    &settings
                        .vision
                        .match_color
                        .map_or_else(|| "auto".to_string(), |c| c.hex()),
                ),
            ),
            line("vision.aaa", settings.vision.high_contrast.to_string()),
            line("vision.cues", settings.vision.non_color_cues.to_string()),
        ],
    );
    section(
        &mut out,
        "Window width (400-1000) and result rows (1-30, limited by the screen).",
        vec![
            line("overlay.width", overlay.width.to_string()),
            line("overlay.rows", overlay.rows.to_string()),
        ],
    );
    section(
        &mut out,
        "Window position on the work area, 0-1000: x left to right, y top to bottom.",
        vec![
            line("overlay.x", overlay.x.to_string()),
            line("overlay.y", overlay.y.to_string()),
        ],
    );
    section(
        &mut out,
        "Opacity, 64 (most transparent) to 255 (opaque).",
        vec![line("overlay.alpha", overlay.alpha.to_string())],
    );
    section(
        &mut out,
        "Zoom, 50 (smallest) to 200 (twice the size): the picture and its characters grow together.",
        vec![line("overlay.zoom", overlay.zoom.to_string())],
    );
    section(
        &mut out,
        &format!(
            "The keys the field answers to: \"shortcut.{}\": \"{}\".",
            Shortcut::ALL[0].name(),
            Binding::ALL[0].name()
        ),
        settings
            .bindings
            .render()
            .into_iter()
            .map(|(shortcut, binding)| line(&format!("shortcut.{shortcut}"), quoted(&binding)))
            .collect(),
    );
    section(
        &mut out,
        "Esc clears a non-empty query before hiding (true/false).",
        vec![line(
            "esc.clear",
            if settings.esc_clear { "true" } else { "false" }.to_string(),
        )],
    );
    section(
        &mut out,
        "Keep the bar open when clicking outside (disable auto-hide, true/false; toggle with Ctrl+Alt+= or Ctrl+Shift+P).",
        vec![line(
            "overlay.keep_open",
            if settings.keep_open { "true" } else { "false" }.to_string(),
        )],
    );
    section(
        &mut out,
        "Automatically keep the bar open on blur while the CAS pane is active (true/false).",
        vec![line(
            "cas.keep_open",
            if settings.cas_keep_open {
                "true"
            } else {
                "false"
            }
            .to_string(),
        )],
    );
    section(
        &mut out,
        "Auto-detect math & CAS expressions and show the selectable CAS preview pane (true/false).",
        vec![line(
            "calc.enabled",
            if settings.calc_enabled {
                "true"
            } else {
                "false"
            }
            .to_string(),
        )],
    );
    section(
        &mut out,
        "Decimal separator for CAS: \"auto\" (follow tab/UI language), \"dot\" (.), or \"comma\" (,).",
        vec![line("calc.decimal", quoted(settings.calc_decimal.name()))],
    );
    section(
        &mut out,
        "Shortcut: \"combo ctrl+shift+p\" or \"double ctrl 400\" (milliseconds, 100-1500).",
        vec![line("hotkey", quoted(&overlay.hotkey.spell()))],
    );
    let mut moved = colours("overlay", &overlay.palette.overrides);
    moved.extend(colours("tui", &settings.tui.overrides));
    moved.extend(colours("fzf", &settings.fzf.palette.overrides));
    moved.extend(colours("cas", &settings.cas_palette.overrides));
    section(
        &mut out,
        &format!(
            "Colours over a theme, as in \"overlay.colour.text\": \"#ffffff\" (also tui., fzf., and cas.).\n  \
             // Roles: {}.",
            Theme::role_names().join(", ")
        ),
        moved,
    );
    section(
        &mut out,
        "Default ordered language preference: \"auto\" or comma-separated ISO codes (e.g. \"pt-br,en\").",
        vec![line(
            "lang.default",
            quoted(&settings.lang_default.format_csv()),
        )],
    );
    let args: Vec<String> = settings.fzf.args.iter().map(|arg| quoted(arg)).collect();
    section(
        &mut out,
        "Picker arguments, one string each; this list replaces the stored one.",
        vec![line("fzf-arg", format!("[{}]", args.join(", ")))],
    );
    section(
        &mut out,
        "List order (\"global\", \"score\", \"name\", \"modified\", \"index\"), wheel lines, Ctrl+wheel lines, and the + side (\"left\"/\"right\").",
        vec![
            line("list.sort", quoted(settings.list_sort.name())),
            line("wheel.delta", settings.wheel_delta.to_string()),
            line("scroll.fast", settings.scroll_fast.to_string()),
            line("tabs.plus", quoted(settings.plus.name())),
        ],
    );
    let mut tab_lines = vec![line("tabs", settings.tabs.len().to_string())];
    for (index, tab) in settings.tabs.all().iter().enumerate() {
        tab_lines.push(line(&format!("tab.{index}.label"), quoted(&tab.label)));
        tab_lines.push(line(&format!("tab.{index}.filters"), quoted(&tab.filters)));
    }
    section(
        &mut out,
        "Tabs: how many, then each tab's label and filters (tab.0.label, tab.0.filters, ...).",
        tab_lines,
    );
    out.push_str("}\n");
    out
}

/// Write the template only if `path` does not exist; returns `false` if already present.
pub fn create_if_absent(path: &Path, settings: &Settings) -> std::io::Result<bool> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(err) => return Err(err),
    };
    if let Err(err) = file.write_all(template(settings).as_bytes()) {
        drop(file);
        // The half file is this call's own.
        let _ = std::fs::remove_file(path);
        return Err(err);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applied(file: &File) -> Settings {
        let mut settings = Settings::default();
        file.held.apply(&mut settings);
        settings
    }

    #[test]
    fn comments_and_trailing_commas_are_read() {
        let file = parse(
            "\u{feff}// head\r\n{ /* a\n * b **/ \"version\": 1,\n\
             \"overlay.width\": 700, // tail\n\
             \"fzf-arg\": [\"--height\", \"80%\", /* last */ ], /* end */\n}\n// after",
        );
        assert!(file.problems.is_empty(), "{:?}", file.problems);
        let settings = applied(&file);
        assert_eq!(settings.overlay.width, 700);
        assert_eq!(settings.fzf.args, ["--height", "80%"]);
    }

    #[test]
    fn the_keys_the_tsv_writes_are_taken_by_json() {
        let file = parse(
            "{\"version\": 1, \"wheel.delta\": 3, \"scroll.fast\": 7, \"list.sort\": \"name\", \
             \"tabs.plus\": \"left\", \"tabs\": 2, \"tab.0.label\": \"all\", \
             \"tab.1.filters\": \"ext:pdf\"}",
        );
        assert!(file.problems.is_empty(), "{:?}", file.problems);
        let settings = applied(&file);
        assert_eq!(settings.wheel_delta, 3);
        assert_eq!(settings.scroll_fast, 7);
        assert_eq!(settings.list_sort.name(), "name");
        assert_eq!(settings.plus.name(), "left");
        assert_eq!(settings.tabs.len(), 2);
        assert_eq!(settings.tabs.get(0).unwrap().label, "all");
        assert_eq!(settings.tabs.get(1).unwrap().filters, "ext:pdf");
        // A bad value for one of them is still refused with a reason.
        let bad = parse("{\"version\": 1, \"tabs.plus\": \"middle\"}");
        assert_eq!(bad.problems.len(), 1, "{:?}", bad.problems);
        let bad_wheel = parse("{\"version\": 1, \"wheel.delta\": 999}");
        assert_eq!(bad_wheel.problems.len(), 1, "{:?}", bad_wheel.problems);
    }

    #[test]
    fn strings_keep_what_looks_like_a_comment_or_a_comma() {
        let args = ["http://x", "/* no */", ",}", ",]", "q\"//", "back\\"];
        let list: Vec<String> = args
            .iter()
            .map(|arg| format!("\"{}\"", escape_json_string(arg)))
            .collect();
        let file = parse(&format!("{{\"fzf-arg\": [{}]}}", list.join(",")));
        assert!(file.problems.is_empty(), "{:?}", file.problems);
        assert_eq!(applied(&file).fzf.args, args);
    }

    #[test]
    fn an_invalid_file_sets_nothing_and_says_so() {
        for text in [
            "",
            "{",
            "[]",
            "{,}",
            "{\"overlay.width\": 700,,}",
            "{\"fzf-arg\": [,]}",
            "{\"overlay.width\": ,}",
            "{\"overlay.width\": 700} /* open",
            "{\"overlay.width\": 700 \"overlay.rows\": 3}",
            "{\"version\": 2, \"overlay.width\": 700}",
        ] {
            let file = parse(text);
            assert!(file.held.is_empty(), "{text}");
            assert_eq!(file.problems.len(), 1, "{text}: {:?}", file.problems);
        }
    }

    #[test]
    fn a_bad_key_is_reported_and_the_others_apply() {
        let file = parse(
            "{\"overlay.width\": \"700\", \"overlay.rows\": 999, \"overlay.x\": 1.5,\
             \"overlay.theme\": \"nope\", \"tui.colour.text\": \"red\",\
             \"hotkey\": \"combo space\", \"future\": {\"a\": 1}, \"overlay.y\": 10}",
        );
        assert_eq!(file.problems.len(), 7, "{:?}", file.problems);
        let keys: Vec<&str> = file.held.keys().collect();
        assert_eq!(keys, ["overlay.rows", "overlay.y"]);
        assert_eq!(applied(&file).overlay.rows, 30);
    }

    #[test]
    fn the_template_is_inert_and_complete() {
        let mut settings = Settings::default();
        settings.overlay.width = 780;
        settings.overlay.x = 25;
        settings.tui.template = "nord".to_string();
        settings
            .fzf
            .palette
            .set_by_name("text", Rgb { r: 1, g: 2, b: 3 })
            .expect("text is a role");
        settings.fzf.args = vec!["--prompt=\"//\" ".to_string()];
        let text = template(&settings);

        let inert = parse(&text);
        assert!(inert.held.is_empty() && inert.problems.is_empty(), "{text}");

        let uncommented: String = text
            .lines()
            .map(|line| match line.strip_prefix("  // \"") {
                Some(rest) => format!("  \"{rest}\n"),
                None => format!("{line}\n"),
            })
            .collect();
        let file = parse(&uncommented);
        assert!(
            file.problems.is_empty(),
            "{:?}\n{uncommented}",
            file.problems
        );
        assert_eq!(applied(&file), settings);
    }

    #[test]
    fn auto_theme_empty_view_and_preview_layout_parse_cleanly() {
        let file = parse(
            "{\"overlay.theme\": \"auto\", \"overlay.theme.dark\": \"dracula\",\
             \"overlay.theme.light\": \"catppuccin-latte\", \"empty.show\": \"recent\",\
             \"preview.layout\": \"split\", \"input.newline\": \"enter\",\
             \"filter.symlinks\": \"dedup\", \"filter.cloud\": \"only\"}",
        );
        assert!(file.problems.is_empty(), "{:?}", file.problems);
        let settings = applied(&file);
        assert_eq!(settings.overlay.palette.template, "auto");
        assert_eq!(settings.theme_dark, "dracula");
        assert_eq!(settings.theme_light, "catppuccin-latte");
        assert_eq!(settings.empty_view, EmptyView::Recent);
        assert_eq!(settings.preview_layout, PreviewLayout::Split);
        assert_eq!(settings.newline_key, NewlineKey::Enter);
        assert_eq!(settings.symlinks, SymlinkFilter::Dedup);
        assert_eq!(settings.cloud, CloudFilter::Only);

        let bad = parse(
            "{\"overlay.theme.dark\": \"auto\", \"empty.show\": \"bogus\",\
             \"preview.layout\": \"floating\", \"input.newline\": \"space\",\
             \"filter.symlinks\": \"bogus\", \"filter.cloud\": \"bogus\"}",
        );
        assert_eq!(bad.problems.len(), 6, "{:?}", bad.problems);
    }

    #[test]
    fn adaptive_backdrop_and_vision_keys_parse_and_validate() {
        let file = parse(
            "{\"adaptive.backdrop\": \"auto\", \"adaptive.strategy\": \"contrast\",\
             \"vision.profile\": \"deuteranopia\", \"vision.surface\": \"high-contrast\",\
             \"vision.accent\": \"#06b6d4\", \"vision.match\": \"#facc15\",\
             \"vision.aaa\": true, \"vision.cues\": true}",
        );
        assert!(file.problems.is_empty(), "{:?}", file.problems);
        let s = applied(&file);
        assert_eq!(s.adaptive_backdrop, AdaptiveMode::Auto);
        assert_eq!(s.adaptive_strategy, AdaptiveStrategy::Contrast);
        assert_eq!(s.vision.profile, VisionProfile::Deuteranopia);
        assert_eq!(s.vision.surface, VisionSurface::HighContrast);
        assert_eq!(
            s.vision.accent_color,
            Some(Rgb {
                r: 0x06,
                g: 0xB6,
                b: 0xD4
            })
        );
        assert_eq!(
            s.vision.match_color,
            Some(Rgb {
                r: 0xFA,
                g: 0xCC,
                b: 0x15
            })
        );
        assert!(s.vision.high_contrast);
        assert!(s.vision.non_color_cues);

        let bad = parse(
            "{\"adaptive.backdrop\": \"bogus\", \"adaptive.strategy\": \"bogus\",\
             \"vision.profile\": \"bogus\", \"vision.surface\": \"bogus\",\
             \"vision.accent\": \"red\", \"vision.match\": \"blue\",\
             \"vision.aaa\": \"maybe\", \"vision.cues\": 42}",
        );
        assert_eq!(bad.problems.len(), 8, "{:?}", bad.problems);
    }

    #[test]
    fn tanukijson_jsonc_edge_cases_and_in_place_stripping() {
        let mut owned =
            String::from("\u{feff}{\"overlay.width\": 720, \"fzf-arg\": [\"ação\", ],}");
        rgx_core::tanukijson::strip_jsonc_str_in_place(&mut owned).expect("in-place strip");
        assert!(read_json(&owned).is_some());

        // Comments between trailing comma and closing brace, nested arrays, UTF-8, and escapes.
        let messy = "{\n\
            // comentário com UTF-8: ação\n\
            \"fzf-arg\": [\"http://a\", \"ação\", \"x\\\"/*keep*/\", ], /* end */\n\
            \"overlay.width\": 700, /* between comma and brace */\n\
        }";
        let parsed = parse(messy);
        assert!(parsed.problems.is_empty(), "{:?}", parsed.problems);
        let s = applied(&parsed);
        assert_eq!(s.overlay.width, 700);
        assert_eq!(s.fzf.args, ["http://a", "ação", "x\"/*keep*/"]);

        // Invalid syntax and unclosed block comments are still rejected.
        assert!(rgx_core::tanukijson::strip_jsonc("{\"a\": 1} /* open").is_err());
        for bad_commas in ["{,}", "{\"a\": 1,,}", "{\"a\": [,]}", "{\"a\": ,}"] {
            let p = rgx_core::tanukijson::strip_jsonc(bad_commas).expect("comments closed");
            assert!(
                read_json(&p).is_none(),
                "{bad_commas} unexpectedly became valid: {p}"
            );
        }
    }

    #[test]
    fn results_limit_accepts_numbers_unlimited_and_warns_on_clamp() {
        let numeric = parse("{\"version\": 1, \"results.limit\": 500}");
        assert!(numeric.problems.is_empty(), "{:?}", numeric.problems);
        assert_eq!(applied(&numeric).max_results, 500);

        let unlimited = parse("{\"version\": 1, \"results.limit\": \"unlimited\"}");
        assert!(unlimited.problems.is_empty(), "{:?}", unlimited.problems);
        assert_eq!(
            applied(&unlimited).max_results,
            rgy_launcher::MAX_RESULTS_LIMIT
        );

        let max_kw = parse("{\"version\": 1, \"results.limit\": \"max\"}");
        assert!(max_kw.problems.is_empty(), "{:?}", max_kw.problems);
        assert_eq!(
            applied(&max_kw).max_results,
            rgy_launcher::MAX_RESULTS_LIMIT
        );

        let too_small = parse("{\"version\": 1, \"results.limit\": 3}");
        assert_eq!(
            applied(&too_small).max_results,
            rgy_launcher::MIN_RESULTS_LIMIT
        );
        assert_eq!(too_small.problems.len(), 1, "{:?}", too_small.problems);
        assert!(
            too_small.problems[0].contains("10 is used"),
            "{:?}",
            too_small.problems
        );

        let bad_str = parse("{\"version\": 1, \"results.limit\": \"lots\"}");
        assert_eq!(bad_str.problems.len(), 1, "{:?}", bad_str.problems);
        assert_eq!(
            applied(&bad_str).max_results,
            rgy_launcher::DEFAULT_RESULTS_LIMIT
        );

        assert!(template(&Settings::default()).contains("// \"results.limit\": 200,"));
    }

    #[test]
    fn adapters_policy_validates_and_round_trips() {
        let valid = parse("{\"version\": 1, \"adapters.policy\": \"both\"}");
        assert!(valid.problems.is_empty(), "{:?}", valid.problems);
        assert_eq!(applied(&valid).adapter_policy, AdapterPolicy::Both);

        let bad = parse("{\"version\": 1, \"adapters.policy\": \"magic\"}");
        assert_eq!(bad.problems.len(), 1, "{:?}", bad.problems);
        assert_eq!(applied(&bad).adapter_policy, AdapterPolicy::Source);
        assert!(template(&Settings::default()).contains("// \"adapters.policy\": \"source\","));
    }
}
