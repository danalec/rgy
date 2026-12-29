// SPDX-License-Identifier: AGPL-3.0-only

//! COSMIC global-shortcut helper (`~/.config/cosmic/com.system76.CosmicSettings.Shortcuts/v1/custom`).
//!
//! Atomically updates one `Spawn("<rgxy> --toggle")` entry while preserving all
//! other user shortcuts and their formatting.

use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use std::path::PathBuf;

const SHORTCUTS_ID: &str = "com.system76.CosmicSettings.Shortcuts";
const SHORTCUTS_VERSION: &str = "v1";
const CUSTOM_FILE: &str = "custom";
const DEFAULTS_FILE: &str = "defaults";

/// The shortcut registered when no combo is given. `Super+Space` belongs to
/// COSMIC's input-source switch, so the helper takes the free `Super+Shift+Space`.
pub const DEFAULT_COMBO: &str = "super+shift+space";

/// One key combination, normalized to COSMIC's RON spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Combo {
    pub modifiers: ModifierSet,
    /// xkb keysym name (`space`, `s`, `Escape`, `F11`, ...).
    pub key: String,
}

/// Set of modifier keys, serialized in COSMIC's canonical order:
/// Super, Ctrl, Alt, Shift.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModifierSet {
    pub super_: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl ModifierSet {
    fn any(self) -> bool {
        self.super_ || self.ctrl || self.alt || self.shift
    }

    fn names(self) -> Vec<&'static str> {
        let mut names = Vec::with_capacity(4);
        if self.super_ {
            names.push("Super");
        }
        if self.ctrl {
            names.push("Ctrl");
        }
        if self.alt {
            names.push("Alt");
        }
        if self.shift {
            names.push("Shift");
        }
        names
    }
}

impl Combo {
    /// Parse a combo such as `super+shift+space`, `ctrl+alt+t`, or `super+f12`.
    ///
    /// At least one modifier and exactly one non-modifier key are required:
    /// a bare key would steal normal typing from every application.
    pub fn parse(spec: &str) -> Result<Combo, String> {
        let spec = spec.trim();
        if spec.is_empty() {
            return Err(String::from("the shortcut combo is empty"));
        }
        let mut modifiers = ModifierSet::default();
        let mut key: Option<String> = None;
        for raw in spec.split('+') {
            let token = raw.trim();
            if token.is_empty() {
                return Err(format!("invalid shortcut combo `{spec}`"));
            }
            match token.to_ascii_lowercase().as_str() {
                "super" | "win" | "logo" | "meta" => modifiers.super_ = true,
                "ctrl" | "control" => modifiers.ctrl = true,
                "alt" => modifiers.alt = true,
                "shift" => modifiers.shift = true,
                _ => {
                    if key.is_some() {
                        return Err(format!(
                            "shortcut combo `{spec}` has more than one non-modifier key"
                        ));
                    }
                    key = Some(canonical_key(token)?);
                }
            }
        }
        let Some(key) = key else {
            return Err(format!("shortcut combo `{spec}` needs a non-modifier key"));
        };
        if !modifiers.any() {
            return Err(format!(
                "shortcut combo `{spec}` needs at least one modifier (for example super+shift+space)"
            ));
        }
        Ok(Combo { modifiers, key })
    }

    /// The combo in COSMIC's own display spelling (`Super+Shift+space`).
    pub fn display(&self) -> String {
        let mut out = self.modifiers.names().join("+");
        if !out.is_empty() {
            out.push('+');
        }
        out.push_str(&self.key);
        out
    }

    /// The RON binding key for this combo.
    pub fn ron_binding(&self) -> String {
        let mods = self.modifiers.names().join(", ");
        format!("(modifiers: [{mods}], key: \"{}\")", self.key)
    }
}

fn canonical_key(token: &str) -> Result<String, String> {
    let mut chars = token.chars();
    if let (Some(first), None) = (chars.next(), chars.next()) {
        if first.is_ascii_alphanumeric() {
            return Ok(first.to_ascii_lowercase().to_string());
        }
        return Err(format!("unknown shortcut key `{token}`"));
    }
    let lower = token.to_ascii_lowercase();
    let key = match lower.as_str() {
        "space" => "space".to_string(),
        "enter" | "return" => "Return".to_string(),
        "esc" | "escape" => "Escape".to_string(),
        "tab" => "Tab".to_string(),
        "backspace" | "back_space" => "BackSpace".to_string(),
        "delete" | "del" => "Delete".to_string(),
        "insert" | "ins" => "Insert".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "pageup" | "page_up" | "pgup" | "prior" => "Prior".to_string(),
        "pagedown" | "page_down" | "pgdn" | "next" => "Next".to_string(),
        "up" => "Up".to_string(),
        "down" => "Down".to_string(),
        "left" => "Left".to_string(),
        "right" => "Right".to_string(),
        "print" | "printscreen" | "print_screen" => "Print".to_string(),
        "minus" => "minus".to_string(),
        "equal" => "equal".to_string(),
        "slash" => "slash".to_string(),
        "comma" => "comma".to_string(),
        "period" => "period".to_string(),
        other if is_function_key(other) => format!("F{}", &other[1..]),
        _ => {
            return Err(format!(
                "unknown shortcut key `{token}` (use a letter, a digit, space, esc, enter, tab, arrows, F1-F12, ...)"
            ));
        }
    };
    Ok(key)
}

fn is_function_key(lower: &str) -> bool {
    let Some(digits) = lower.strip_prefix('f') else {
        return false;
    };
    !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
        && digits.parse::<u32>().is_ok_and(|n| (1..=24).contains(&n))
}

/// Where COSMIC's per-user shortcuts map lives.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn custom_path() -> Result<PathBuf, String> {
    let base = if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if Path::new(trimmed).is_absolute() {
            PathBuf::from(trimmed)
        } else {
            home_config_dir()?
        }
    } else {
        home_config_dir()?
    };
    Ok(base
        .join("cosmic")
        .join(SHORTCUTS_ID)
        .join(SHORTCUTS_VERSION)
        .join(CUSTOM_FILE))
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn home_config_dir() -> Result<PathBuf, String> {
    let home = std::env::var("HOME")
        .map_err(|_| String::from("HOME is not set; cannot locate ~/.config/cosmic"))?;
    Ok(PathBuf::from(home).join(".config"))
}

/// The first readable system defaults map for COSMIC shortcuts, if any.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn system_defaults_path() -> Option<PathBuf> {
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| String::from("/usr/local/share:/usr/share"));
    for dir in dirs.split(':').filter(|dir| !dir.is_empty()) {
        let candidate = PathBuf::from(dir)
            .join("cosmic")
            .join(SHORTCUTS_ID)
            .join(SHORTCUTS_VERSION)
            .join(DEFAULTS_FILE);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Register `<exe> --toggle` in the user's COSMIC shortcuts map.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn register(exe: &Path, combo: Option<&str>) -> Result<String, String> {
    let path = custom_path()?;
    let defaults = system_defaults_path();
    register_in(
        &path,
        defaults.as_deref(),
        exe,
        combo.unwrap_or(DEFAULT_COMBO),
    )
}

/// Whether an `rgxy --toggle` shortcut is currently registered in COSMIC's user map.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn is_registered() -> bool {
    let Ok(path) = custom_path() else {
        return false;
    };
    is_registered_in(&path)
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn is_registered_in(custom_path: &Path) -> bool {
    if !custom_path.exists() {
        return false;
    }
    read_entries(custom_path).is_ok_and(|entries| entries.iter().any(|c| entry_is_rgxy_toggle(c)))
}

/// Remove the rgxy toggle entry from the user's COSMIC shortcuts map.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn unregister() -> Result<String, String> {
    let path = custom_path()?;
    unregister_in(&path)
}

/// Register into an explicit shortcuts map path (used by tests and the CLI).
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn register_in(
    custom_path: &Path,
    defaults_path: Option<&Path>,
    exe: &Path,
    combo_spec: &str,
) -> Result<String, String> {
    let combo = Combo::parse(combo_spec)?;
    let entries = read_entries(custom_path)?;
    let mut kept = Vec::with_capacity(entries.len() + 1);
    let mut replaced = false;
    for chunk in entries {
        if entry_is_rgxy_toggle(&chunk) {
            replaced = true;
            continue;
        }
        kept.push(chunk);
    }

    for chunk in &kept {
        if let Some((binding, action)) = parse_entry_binding(chunk)
            && binding == combo
        {
            return Err(format!(
                "{} is already bound in COSMIC custom shortcuts to {}; choose another combo or remove that entry first",
                combo.display(),
                action.trim()
            ));
        }
    }
    if let Some(defaults) = defaults_path
        && let Ok(entries) = read_entries(defaults)
    {
        for chunk in entries {
            if let Some((binding, action)) = parse_entry_binding(&chunk)
                && binding == combo
            {
                return Err(format!(
                    "{} is already bound in COSMIC defaults to {}; choose another combo",
                    combo.display(),
                    action.trim()
                ));
            }
        }
    }

    let command = shell_command(exe);
    kept.push(format!(
        "{}: Spawn(\"{}\")",
        combo.ron_binding(),
        escape_ron_string(&command)
    ));
    write_entries(custom_path, &kept)?;

    Ok(format!(
        "{} COSMIC shortcut {} -> {} in {}",
        if replaced { "updated" } else { "registered" },
        combo.display(),
        command,
        custom_path.display()
    ))
}

/// Remove the rgxy toggle entry from an explicit shortcuts map path.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn unregister_in(custom_path: &Path) -> Result<String, String> {
    if !custom_path.exists() {
        return Ok(format!(
            "no COSMIC shortcuts file at {}; nothing to remove",
            custom_path.display()
        ));
    }
    let entries = read_entries(custom_path)?;
    let mut kept = Vec::with_capacity(entries.len());
    let mut removed = Vec::new();
    for chunk in entries {
        if entry_is_rgxy_toggle(&chunk) {
            removed.push(
                parse_entry_binding(&chunk)
                    .map(|(binding, _)| binding.display())
                    .unwrap_or_else(|| String::from("rgxy --toggle")),
            );
            continue;
        }
        kept.push(chunk);
    }
    if removed.is_empty() {
        return Ok(format!(
            "no rgxy shortcut found in {}",
            custom_path.display()
        ));
    }
    write_entries(custom_path, &kept)?;
    Ok(format!(
        "removed COSMIC shortcut {} from {}",
        removed.join(", "),
        custom_path.display()
    ))
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn write_entries(path: &Path, entries: &[String]) -> Result<(), String> {
    let text = render_map(entries);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "cannot create COSMIC shortcuts directory {}: {e}",
                parent.display()
            )
        })?;
    }
    crate::settings_store::write_atomic(path, &text)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The shell command COSMIC's `Spawn` action runs through `/bin/sh -c`.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn shell_command(exe: &Path) -> String {
    let raw = exe.display().to_string();
    let quoted = if !raw.is_empty()
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | ':'))
    {
        raw
    } else {
        format!("'{}'", raw.replace('\'', "'\\''"))
    };
    format!("{quoted} --toggle")
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn escape_ron_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Read the top-level entries of the RON map, preserving each entry's raw text.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn read_entries(path: &Path) -> Result<Vec<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let (inner, _) = split_outer_map(&text).map_err(|reason| {
                format!(
                    "cannot parse COSMIC shortcuts file {}: {reason}",
                    path.display()
                )
            })?;
            Ok(split_entries(inner)
                .into_iter()
                .map(str::trim)
                .filter(|chunk| has_code(chunk))
                .map(str::to_string)
                .collect())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(format!("cannot read {}: {err}", path.display())),
    }
}

/// Render a RON map with one entry per block, preserving existing entry text.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn render_map(entries: &[String]) -> String {
    if entries.is_empty() {
        return String::from("{}\n");
    }
    let mut out = String::from("{\n");
    for entry in entries {
        let trimmed = entry.trim();
        out.push_str("    ");
        out.push_str(&with_comma(trimmed));
        out.push('\n');
    }
    out.push_str("}\n");
    out
}

/// Put a comma after the entry's last significant character, before any
/// trailing line comment.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn with_comma(entry: &str) -> String {
    let bytes = entry.as_bytes();
    let mut last_code = None;
    let mut i = 0;
    let mut in_string = false;
    let mut escape = false;
    let mut line_comment = false;
    let mut block_comment = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if line_comment {
            if c == b'\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_comment > 0 {
            if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_comment += 1;
                i += 2;
                continue;
            }
            if c == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_comment -= 1;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_string {
            if escape {
                escape = false;
            } else if c == b'\\' {
                escape = true;
            } else if c == b'"' {
                in_string = false;
                last_code = Some(i);
            }
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            line_comment = true;
            i += 2;
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            block_comment = 1;
            i += 2;
            continue;
        }
        if c == b'"' {
            in_string = true;
            i += 1;
            continue;
        }
        if !c.is_ascii_whitespace() {
            last_code = Some(i);
        }
        i += 1;
    }
    match last_code {
        Some(idx) => {
            let split = idx + 1;
            format!("{},{}", &entry[..split], &entry[split..])
        }
        None => entry.to_string(),
    }
}

/// Whether a chunk contains anything other than whitespace/comments.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn has_code(chunk: &str) -> bool {
    let bytes = chunk.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        return true;
    }
    false
}

/// Split the file into the map's inner text and the text after the closing brace.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn split_outer_map(text: &str) -> Result<(&str, &str), String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if c != b'{' {
            return Err(String::from("expected a map starting with `{`"));
        }
        let inner_start = i + 1;
        let mut depth = 1i32;
        let mut in_string = false;
        let mut escape = false;
        let mut line_comment = false;
        let mut block_comment = 0usize;
        i += 1;
        while i < bytes.len() {
            let c = bytes[i];
            if line_comment {
                if c == b'\n' {
                    line_comment = false;
                }
                i += 1;
                continue;
            }
            if block_comment > 0 {
                if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    block_comment += 1;
                    i += 2;
                    continue;
                }
                if c == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    block_comment -= 1;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if in_string {
                if escape {
                    escape = false;
                } else if c == b'\\' {
                    escape = true;
                } else if c == b'"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }
            if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                line_comment = true;
                i += 2;
                continue;
            }
            if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_comment = 1;
                i += 2;
                continue;
            }
            if c == b'"' {
                in_string = true;
                i += 1;
                continue;
            }
            match c {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        let inner = &text[inner_start..i];
                        let rest = &text[i + 1..];
                        if has_code(rest) {
                            return Err(String::from("unexpected content after the top-level map"));
                        }
                        return Ok((inner, rest));
                    }
                }
                _ => {}
            }
            i += 1;
        }
        return Err(String::from("unterminated top-level map"));
    }
    Err(String::from("expected a map starting with `{`"))
}

/// Split the map body on top-level commas, respecting nested brackets,
/// strings, and RON comments.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn split_entries(inner: &str) -> Vec<&str> {
    let bytes = inner.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escape = false;
    let mut line_comment = false;
    let mut block_comment = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if line_comment {
            if c == b'\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_comment > 0 {
            if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_comment += 1;
                i += 2;
                continue;
            }
            if c == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_comment -= 1;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_string {
            if escape {
                escape = false;
            } else if c == b'\\' {
                escape = true;
            } else if c == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            line_comment = true;
            i += 2;
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            block_comment = 1;
            i += 2;
            continue;
        }
        if c == b'"' {
            in_string = true;
            i += 1;
            continue;
        }
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                out.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < inner.len() {
        out.push(&inner[start..]);
    }
    out.into_iter().filter(|chunk| has_code(chunk)).collect()
}

/// Find the colon separating a binding from its action at top-level depth.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn split_binding_action(entry: &str) -> Option<(&str, &str)> {
    let bytes = entry.as_bytes();
    let mut i = 0;
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escape = false;
    let mut line_comment = false;
    let mut block_comment = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if line_comment {
            if c == b'\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_comment > 0 {
            if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_comment += 1;
                i += 2;
                continue;
            }
            if c == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_comment -= 1;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_string {
            if escape {
                escape = false;
            } else if c == b'\\' {
                escape = true;
            } else if c == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            line_comment = true;
            i += 2;
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            block_comment = 1;
            i += 2;
            continue;
        }
        if c == b'"' {
            in_string = true;
            i += 1;
            continue;
        }
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b':' if depth == 0 => {
                return Some((entry[..i].trim(), entry[i + 1..].trim()));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Parse a RON string literal at the start of `input`; returns the decoded
/// string and the remaining text.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn parse_ron_string(input: &str) -> Result<(String, &str), String> {
    let trimmed = input.trim_start();
    let body = trimmed
        .strip_prefix('"')
        .ok_or_else(|| String::from("expected a quoted string"))?;
    let mut out = String::new();
    let mut i = 0usize;
    while i < body.len() {
        let ch = body[i..]
            .chars()
            .next()
            .ok_or_else(|| String::from("unterminated string"))?;
        match ch {
            '"' => return Ok((out, &body[i + 1..])),
            '\\' => {
                i += 1;
                let esc = body[i..]
                    .chars()
                    .next()
                    .ok_or_else(|| String::from("unterminated string escape"))?;
                i += esc.len_utf8();
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '0' => out.push('\0'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    'u' => {
                        let rest = &body[i..];
                        let Some(close) = rest.find('}') else {
                            return Err(String::from("unterminated unicode escape"));
                        };
                        let hex = rest[..close].strip_prefix('{').unwrap_or(&rest[..close]);
                        let code = u32::from_str_radix(hex, 16)
                            .map_err(|_| String::from("invalid unicode escape"))?;
                        let decoded = char::from_u32(code)
                            .ok_or_else(|| String::from("invalid unicode escape"))?;
                        out.push(decoded);
                        i += close + 1;
                    }
                    other => return Err(format!("unknown string escape `\\{other}`")),
                }
            }
            other => {
                out.push(other);
                i += other.len_utf8();
            }
        }
    }
    Err(String::from("unterminated string"))
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn parse_binding(binding: &str) -> Option<Combo> {
    let binding = binding.trim();
    let inner = binding.strip_prefix('(')?.strip_suffix(')')?;
    let mut modifiers = ModifierSet::default();
    let mut key: Option<String> = None;
    let mut saw_modifiers = false;
    for field in split_entries(inner) {
        let Some((name, value)) = split_binding_action(field) else {
            continue;
        };
        match name.trim() {
            "modifiers" => {
                saw_modifiers = true;
                modifiers = parse_modifier_list(value)?;
            }
            "key" => {
                let (text, _) = parse_ron_string(value).ok()?;
                key = Some(normalize_existing_key(&text));
            }
            _ => {}
        }
    }
    if !saw_modifiers {
        return None;
    }
    let key = key?;
    Some(Combo { modifiers, key })
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn parse_modifier_list(value: &str) -> Option<ModifierSet> {
    let value = value.trim();
    let inner = value.strip_prefix('[')?.strip_suffix(']')?;
    let mut set = ModifierSet::default();
    for token in inner.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        match token.to_ascii_lowercase().as_str() {
            "super" => set.super_ = true,
            "ctrl" => set.ctrl = true,
            "alt" => set.alt = true,
            "shift" => set.shift = true,
            _ => return None,
        }
    }
    Some(set)
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn normalize_existing_key(key: &str) -> String {
    canonical_key(key).unwrap_or_else(|_| key.to_string())
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn parse_entry_binding(entry: &str) -> Option<(Combo, &str)> {
    let (binding, action) = split_binding_action(entry)?;
    Some((parse_binding(binding)?, action))
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn spawn_command(action: &str) -> Option<String> {
    let rest = action.trim().strip_prefix("Spawn")?;
    let rest = rest.trim_start().strip_prefix('(')?;
    let (command, after) = parse_ron_string(rest.trim_start()).ok()?;
    if !after.trim_start().starts_with(')') {
        return None;
    }
    Some(command)
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn is_rgxy_toggle_command(command: &str) -> bool {
    let mut has_toggle = false;
    let mut has_binary = false;
    for token in command.split_whitespace() {
        let token = token.trim_matches(|c| c == '\'' || c == '"');
        if token == "--toggle" {
            has_toggle = true;
        }
        if token == "rgxy" || token.ends_with("/rgxy") || token.ends_with("\\rgxy") {
            has_binary = true;
        }
    }
    has_toggle && has_binary
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn entry_is_rgxy_toggle(entry: &str) -> bool {
    split_binding_action(entry)
        .and_then(|(_, action)| spawn_command(action))
        .is_some_and(|command| is_rgxy_toggle_command(&command))
}

/// Non-COSMIC platforms have no helper to offer.
#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
pub fn register(_exe: &Path, _combo: Option<&str>) -> Result<String, String> {
    Err(String::from(
        "COSMIC shortcuts are only available on Linux and FreeBSD",
    ))
}

/// Non-COSMIC platforms have no helper to offer.
#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
pub fn is_registered() -> bool {
    false
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
pub fn unregister() -> Result<String, String> {
    Err(String::from(
        "COSMIC shortcuts are only available on Linux and FreeBSD",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_canonicalizes_combos() {
        let combo = Combo::parse("shift+SUPER+space").expect("a combo");
        assert_eq!(combo.display(), "Super+Shift+space");
        assert_eq!(
            combo.ron_binding(),
            "(modifiers: [Super, Shift], key: \"space\")"
        );
        assert_eq!(
            Combo::parse("ctrl+alt+t").unwrap().ron_binding(),
            "(modifiers: [Ctrl, Alt], key: \"t\")"
        );
        assert_eq!(
            Combo::parse("super+f12").unwrap().ron_binding(),
            "(modifiers: [Super], key: \"F12\")"
        );
        assert!(Combo::parse("").is_err());
        assert!(Combo::parse("space").is_err());
        assert!(Combo::parse("super+shift").is_err());
        assert!(Combo::parse("super+a+b").is_err());
        assert!(Combo::parse("super+notakey").is_err());
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[test]
    fn splits_and_renders_map_entries_preserving_others() {
        let text = r##"{
    (
        modifiers: [
            Super,
            Shift,
        ],
        key: "s",
    ): System(Screenshot),
}"##;
        let (inner, _) = split_outer_map(text).unwrap();
        let entries = split_entries(inner);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].contains("System(Screenshot)"));
        let rendered = render_map(&[entries[0].trim().to_string()]);
        assert!(rendered.starts_with("{\n    ("));
        assert!(rendered.contains("): System(Screenshot),"));
        assert!(rendered.trim_end().ends_with("}"));
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rgy-cosmic-shortcut-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[test]
    fn registers_preserves_and_unregisters() {
        let dir = scratch("merge");
        let custom = dir.join("cosmic").join("v1").join("custom");
        std::fs::create_dir_all(custom.parent().unwrap()).unwrap();
        std::fs::write(
            &custom,
            r##"{
    (
        modifiers: [
            Super,
            Shift,
        ],
        key: "s",
    ): System(Screenshot),
}"##,
        )
        .unwrap();
        let exe = Path::new("/home/user/.local/bin/rgxy");
        let msg = register_in(&custom, None, exe, DEFAULT_COMBO).expect("registers");
        assert!(msg.contains("registered COSMIC shortcut Super+Shift+space"));
        let text = std::fs::read_to_string(&custom).unwrap();
        assert!(text.contains("System(Screenshot)"));
        assert!(text.contains(
            "(modifiers: [Super, Shift], key: \"space\"): Spawn(\"/home/user/.local/bin/rgxy --toggle\")"
        ));
        // Registering again replaces the rgxy entry instead of duplicating it.
        let msg = register_in(&custom, None, exe, "super+shift+space").expect("re-registers");
        assert!(msg.contains("updated COSMIC shortcut"));
        let text = std::fs::read_to_string(&custom).unwrap();
        assert_eq!(text.matches("--toggle").count(), 1);
        assert_eq!(text.matches("System(Screenshot)").count(), 1);
        // A different combo conflicts with an existing binding and changes nothing.
        let err = register_in(&custom, None, exe, "super+shift+s").expect_err("conflicts");
        assert!(err.contains("already bound"));
        assert_eq!(std::fs::read_to_string(&custom).unwrap(), text);
        // Unregister removes only our entry, preserving the screenshot binding.
        let msg = unregister_in(&custom).expect("unregisters");
        assert!(msg.contains("removed COSMIC shortcut"));
        let text = std::fs::read_to_string(&custom).unwrap();
        assert!(!text.contains("--toggle"));
        assert!(text.contains("System(Screenshot)"));
        let msg = unregister_in(&custom).expect("idempotent");
        assert!(msg.contains("no rgxy shortcut found"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[test]
    fn quotes_paths_for_sh_and_ron() {
        let cmd = shell_command(Path::new("/home/my user/rgxy"));
        assert_eq!(cmd, "'/home/my user/rgxy' --toggle");
        let entry = format!(
            "Spawn(\"{}\")",
            escape_ron_string(&shell_command(Path::new("/home/my \"user\"/rgxy")))
        );
        assert!(entry.contains("\\\""));
        assert!(entry_is_rgxy_toggle(&format!(
            "(modifiers: [Super], key: \"x\"): {entry}"
        )));
        assert!(!entry_is_rgxy_toggle(
            "(modifiers: [Super], key: \"x\"): Spawn(\"other --toggle\")"
        ));
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[test]
    fn detects_conflicts_in_defaults() {
        let dir = scratch("defaults");
        let custom = dir.join("custom");
        let defaults = dir.join("defaults");
        std::fs::write(
            &defaults,
            "{\n    (modifiers: [Super], key: \"space\"): System(InputSourceSwitch),\n}\n",
        )
        .unwrap();
        let exe = Path::new("/usr/bin/rgxy");
        let err = register_in(&custom, Some(&defaults), exe, "super+space")
            .expect_err("default conflict");
        assert!(err.contains("COSMIC defaults"));
        assert!(!custom.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[test]
    fn removes_an_old_entry_whose_executable_moved() {
        let dir = scratch("moved");
        let custom = dir.join("custom");
        std::fs::write(
            &custom,
            "{\n    (modifiers: [Super, Shift], key: \"space\"): Spawn(\"/old/rgxy --toggle\"),\n}\n",
        )
        .unwrap();
        register_in(&custom, None, Path::new("/new/rgxy"), "super+shift+space").unwrap();
        let text = std::fs::read_to_string(&custom).unwrap();
        assert_eq!(text.matches("--toggle").count(), 1);
        assert!(text.contains("/new/rgxy --toggle"));
        assert!(!text.contains("/old/rgxy"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
