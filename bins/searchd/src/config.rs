// SPDX-License-Identifier: AGPL-3.0-only

//! Persistent `searchd.toml` configuration reader (zero external crates).

use std::path::PathBuf;

/// Configuration values loaded from `searchd.toml` before CLI overrides apply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchdConfig {
    /// Single `root = "..."` setting (used when `roots` is omitted).
    pub root: Option<String>,
    /// Multi-root list (`roots = ["C:\\", "D:\\"]`).
    pub roots: Vec<String>,
    /// Primary index file path override.
    pub index: Option<String>,
    /// Maximum index age duration (e.g. `"30m"`).
    pub max_age: Option<String>,
    /// Scan thread count.
    pub threads: Option<usize>,
    /// Respect `.gitignore` files during scans.
    pub gitignore: Option<bool>,
    /// Respect `.rgyignore` files during scans.
    pub rgyignore: Option<bool>,
    /// Skip symlinks during scans.
    pub no_symlinks: Option<bool>,
    /// Skip remote/FUSE cloud mounts during scans.
    pub skip_remote_fs: Option<bool>,
    /// Built-in exclusion profile (`none`, `dev`, `cloud`, `dev,cloud`, `all`).
    pub exclude_profile: Option<String>,
    /// Extra gitignore-style exclusion patterns.
    pub excludes: Vec<String>,
    /// Prepared TV pack store directory.
    pub tv_dir: Option<String>,
    /// Listen endpoint (`stdio`, `uds:<path>`, `pipe:<name>`).
    pub listen: Option<String>,
    /// Diagnostic log file path.
    pub log: Option<String>,
}

/// Platform default location for `searchd.toml`.
pub fn default_config_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(|dir| PathBuf::from(dir).join("rgy").join("searchd.toml"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("rgy")
                    .join("searchd.toml")
            })
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("rgy").join("searchd.toml"));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| {
                PathBuf::from(home)
                    .join(".config")
                    .join("rgy")
                    .join("searchd.toml")
            })
    }
}

/// Strip `# ...` comments outside quoted strings.
fn strip_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '#' && !in_double && !in_single {
            return &line[..idx];
        }
    }
    line
}

fn parse_string_token(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        return Ok(inner.to_string());
    }
    if let Some(inner) = s.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return Ok(out);
    }
    if s.is_empty() {
        return Err("empty string value".to_string());
    }
    Ok(s.to_string())
}

fn parse_string_array(raw: &str) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|v| v.strip_suffix(']'))
        .ok_or_else(|| "expected '[' ... ']' array".to_string())?;
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            cur.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            cur.push(ch);
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
            cur.push(ch);
        } else if ch == ',' && !in_double && !in_single {
            let tok = cur.trim();
            if !tok.is_empty() {
                items.push(parse_string_token(tok)?);
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let tail = cur.trim();
    if !tail.is_empty() {
        items.push(parse_string_token(tail)?);
    }
    Ok(items)
}

fn brackets_balanced(raw: &str) -> bool {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut depth = 0i32;
    for ch in raw.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if !in_double && !in_single {
            if ch == '[' {
                depth += 1;
            } else if ch == ']' {
                depth -= 1;
            }
        }
    }
    depth <= 0 && !in_double && !in_single
}

impl SearchdConfig {
    /// Effective list of roots specified by `roots` and/or `root`, deduplicated.
    pub fn effective_roots(&self) -> Vec<String> {
        let mut out = Vec::new();
        for r in &self.roots {
            if !r.is_empty() && !out.contains(r) {
                out.push(r.clone());
            }
        }
        if let Some(single) = &self.root
            && !single.is_empty()
            && !out.contains(single)
        {
            out.push(single.clone());
        }
        out
    }

    /// Parse `searchd.toml` content into config + non-fatal warnings.
    pub fn parse(text: &str) -> (SearchdConfig, Vec<String>) {
        let mut cfg = SearchdConfig::default();
        let mut warnings = Vec::new();
        let lines: Vec<&str> = text.lines().collect();
        let mut i = 0usize;
        while i < lines.len() {
            let line_no = i + 1;
            let cleaned = strip_comment(lines[i]).trim();
            i += 1;
            if cleaned.is_empty() || (cleaned.starts_with('[') && cleaned.ends_with(']')) {
                continue;
            }
            let Some((raw_key, raw_val)) = cleaned.split_once('=') else {
                warnings.push(format!("line {line_no}: expected key = value"));
                continue;
            };
            let key = raw_key.trim();
            let mut val = raw_val.trim().to_string();
            if val.starts_with('[') {
                while !brackets_balanced(&val) && i < lines.len() {
                    let next = strip_comment(lines[i]).trim();
                    i += 1;
                    if !next.is_empty() {
                        val.push(' ');
                        val.push_str(next);
                    }
                }
            }
            match key {
                "root" => match parse_string_token(&val) {
                    Ok(s) => cfg.root = Some(s),
                    Err(e) => warnings.push(format!("line {line_no}: root: {e}")),
                },
                "roots" => match parse_string_array(&val) {
                    Ok(list) => cfg.roots.extend(list),
                    Err(e) => warnings.push(format!("line {line_no}: roots: {e}")),
                },
                "index" => match parse_string_token(&val) {
                    Ok(s) => cfg.index = Some(s),
                    Err(e) => warnings.push(format!("line {line_no}: index: {e}")),
                },
                "max_age" | "max-age" => match parse_string_token(&val) {
                    Ok(s) => cfg.max_age = Some(s),
                    Err(e) => warnings.push(format!("line {line_no}: max_age: {e}")),
                },
                "threads" => match val.trim().parse::<usize>() {
                    Ok(n) if n > 0 => cfg.threads = Some(n),
                    _ => warnings.push(format!("line {line_no}: threads must be > 0")),
                },
                "gitignore" => match val.trim().parse::<bool>() {
                    Ok(b) => cfg.gitignore = Some(b),
                    Err(_) => warnings.push(format!("line {line_no}: gitignore must be bool")),
                },
                "rgyignore" => match val.trim().parse::<bool>() {
                    Ok(b) => cfg.rgyignore = Some(b),
                    Err(_) => warnings.push(format!("line {line_no}: rgyignore must be bool")),
                },
                "no_symlinks" | "no-symlinks" => match val.trim().parse::<bool>() {
                    Ok(b) => cfg.no_symlinks = Some(b),
                    Err(_) => warnings.push(format!("line {line_no}: no_symlinks must be bool")),
                },
                "skip_remote_fs" | "skip-remote-fs" => match val.trim().parse::<bool>() {
                    Ok(b) => cfg.skip_remote_fs = Some(b),
                    Err(_) => {
                        warnings.push(format!("line {line_no}: skip_remote_fs must be bool"));
                    }
                },
                "exclude_profile" | "exclude-profile" => match parse_string_token(&val) {
                    Ok(s) => cfg.exclude_profile = Some(s),
                    Err(e) => warnings.push(format!("line {line_no}: exclude_profile: {e}")),
                },
                "excludes" | "exclude" => {
                    if val.trim_start().starts_with('[') {
                        match parse_string_array(&val) {
                            Ok(list) => cfg.excludes.extend(list),
                            Err(e) => warnings.push(format!("line {line_no}: excludes: {e}")),
                        }
                    } else {
                        match parse_string_token(&val) {
                            Ok(s) => cfg.excludes.push(s),
                            Err(e) => warnings.push(format!("line {line_no}: excludes: {e}")),
                        }
                    }
                }
                "tv_dir" | "tv-dir" => match parse_string_token(&val) {
                    Ok(s) => cfg.tv_dir = Some(s),
                    Err(e) => warnings.push(format!("line {line_no}: tv_dir: {e}")),
                },
                "listen" => match parse_string_token(&val) {
                    Ok(s) => cfg.listen = Some(s),
                    Err(e) => warnings.push(format!("line {line_no}: listen: {e}")),
                },
                "log" => match parse_string_token(&val) {
                    Ok(s) => cfg.log = Some(s),
                    Err(e) => warnings.push(format!("line {line_no}: log: {e}")),
                },
                other => warnings.push(format!("line {line_no}: unknown key `{other}`")),
            }
        }
        (cfg, warnings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_searchd_toml_with_multiline_arrays_and_windows_paths() {
        let doc = r#"
# Persistent daemon configuration
[searchd]
roots = [
  'C:\Users\alice',
  "D:\\Projects",
]
rgyignore = true
no_symlinks = true
skip_remote_fs = true
exclude_profile = "dev,cloud"
excludes = ["*.sync_*.db", ".dropbox.cache/"]
threads = 4
max_age = "15m"
listen = "pipe:rgy-searchd"
"#;
        let (cfg, warnings) = SearchdConfig::parse(doc);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            cfg.effective_roots(),
            vec![r"C:\Users\alice".to_string(), r"D:\Projects".to_string()]
        );
        assert_eq!(cfg.rgyignore, Some(true));
        assert_eq!(cfg.no_symlinks, Some(true));
        assert_eq!(cfg.skip_remote_fs, Some(true));
        assert_eq!(cfg.exclude_profile.as_deref(), Some("dev,cloud"));
        assert_eq!(cfg.excludes, vec!["*.sync_*.db", ".dropbox.cache/"]);
        assert_eq!(cfg.threads, Some(4));
        assert_eq!(cfg.max_age.as_deref(), Some("15m"));
        assert_eq!(cfg.listen.as_deref(), Some("pipe:rgy-searchd"));
    }

    #[test]
    fn reports_non_fatal_warnings_on_unknown_or_bad_lines() {
        let doc = "bogus = 123\nthreads = 0\n";
        let (cfg, warnings) = SearchdConfig::parse(doc);
        assert_eq!(cfg.threads, None);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
    }
}
