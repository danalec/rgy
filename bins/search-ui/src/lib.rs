// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal search UI (zen-rs `ui.rs`, transported).
//!
//! Per the rules this becomes `search-ui`, backed by the
//! new name searcher + content grep. The sparkline stays, and the
//! percentiles are there too: the meter is the launcher's, and the
//! terminal reads it from the model rather than keeping its own.

pub mod ignore_edit;

pub mod preview;

pub mod runner;

pub mod term;

mod ui;

pub use runner::{Bundle, Deleted, NoRunner, Runner};
pub use ui::*;

/// Platform default location for `searchd.toml` (mirrors `bins/searchd/src/config.rs`).
pub fn default_searchd_config_path() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(|dir| {
                std::path::PathBuf::from(dir)
                    .join("rgy")
                    .join("searchd.toml")
            })
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| {
                std::path::PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("rgy")
                    .join("searchd.toml")
            })
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(
                std::path::PathBuf::from(xdg)
                    .join("rgy")
                    .join("searchd.toml"),
            );
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| {
                std::path::PathBuf::from(home)
                    .join(".config")
                    .join("rgy")
                    .join("searchd.toml")
            })
    }
}

/// Configured `root` / `roots` entries read from the default `searchd.toml`.
pub fn configured_searchd_roots() -> Vec<String> {
    let Some(path) = default_searchd_config_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_searchd_roots(&text)
}

/// Extract `root = "..."` and `roots = ["...", ...]` entries from `searchd.toml` text.
pub fn parse_searchd_roots(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let cleaned = strip_toml_comment(lines[i]).trim();
        i += 1;
        if cleaned.is_empty() || (cleaned.starts_with('[') && cleaned.ends_with(']')) {
            continue;
        }
        let Some((raw_key, raw_val)) = cleaned.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        if key != "root" && key != "roots" {
            continue;
        }
        let mut val = raw_val.trim().to_string();
        if val.starts_with('[') {
            while !toml_brackets_balanced(&val) && i < lines.len() {
                let next = strip_toml_comment(lines[i]).trim();
                i += 1;
                if !next.is_empty() {
                    val.push(' ');
                    val.push_str(next);
                }
            }
            for item in parse_toml_string_array(&val) {
                if !item.is_empty() && !out.contains(&item) {
                    out.push(item);
                }
            }
        } else if let Some(single) = parse_toml_string(&val)
            && !single.is_empty()
            && !out.contains(&single)
        {
            out.push(single);
        }
    }
    out
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            match ch {
                '\\' => escaped = true,
                '"' => in_double = false,
                _ => {}
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '#' => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn toml_brackets_balanced(text: &str) -> bool {
    let mut depth = 0i32;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            match ch {
                '\\' => escaped = true,
                '"' => in_double = false,
                _ => {}
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
    }
    depth <= 0
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next()? {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            } else {
                out.push(c);
            }
        }
        Some(out)
    } else {
        s.strip_prefix('\'')
            .and_then(|rest| rest.strip_suffix('\''))
            .map(|inner| inner.to_string())
    }
}

fn parse_toml_string_array(raw: &str) -> Vec<String> {
    let Some(inner) = raw
        .trim()
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut start = None;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                if let Some(s) = start.take()
                    && let Some(parsed) = parse_toml_string(&inner[s..=idx])
                {
                    out.push(parsed);
                }
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                if let Some(s) = start.take()
                    && let Some(parsed) = parse_toml_string(&inner[s..=idx])
                {
                    out.push(parsed);
                }
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_double = true;
                start = Some(idx);
            }
            '\'' => {
                in_single = true;
                start = Some(idx);
            }
            _ => {}
        }
    }
    out
}

/// A folder or file of a test's own, taken away when the test ends —
/// however it ends.
#[cfg(test)]
pub(crate) struct Temp(std::path::PathBuf);

#[cfg(test)]
impl std::ops::Deref for Temp {
    type Target = std::path::PathBuf;

    fn deref(&self) -> &std::path::PathBuf {
        &self.0
    }
}

#[cfg(test)]
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod roots_tests {
    use super::parse_searchd_roots;

    #[test]
    fn parses_single_and_multiline_roots_ignoring_comments() {
        let toml = r#"
            # root = "/ignored"
            root = '/home/user/Docs' # inline comment
            roots = [
              "C:\\Projects",
              "/home/user/Docs", # duplicate ignored
              "/mnt/data",
            ]
        "#;
        assert_eq!(
            parse_searchd_roots(toml),
            vec!["/home/user/Docs", "C:\\Projects", "/mnt/data"]
        );
    }
}
