// SPDX-License-Identifier: AGPL-3.0-only

//! Expand a leading `~` to the user's home directory (`USERPROFILE` on Windows,

use alloc::string::{String, ToString};

/// The user's home directory from `USERPROFILE`/`HOME` (or the other as fallback).
#[cfg(feature = "std")]
pub fn home_dir() -> Option<std::path::PathBuf> {
    let (first, second) = if cfg!(windows) {
        ("USERPROFILE", "HOME")
    } else {
        ("HOME", "USERPROFILE")
    };
    std::env::var_os(first)
        .or_else(|| std::env::var_os(second))
        .map(std::path::PathBuf::from)
}

/// Expand a leading `~` into the user's home directory, or return `path` unchanged.
#[cfg(feature = "std")]
pub fn expand_home(path: &str) -> String {
    match home_dir() {
        Some(home) => expand_home_with(path, &home.to_string_lossy()),
        None => path.to_string(),
    }
}

/// Pure form of [`expand_home`] taking `home` explicitly (avoids mutating env in tests).
pub fn expand_home_with(path: &str, home: &str) -> String {
    let Some(rest) = path.strip_prefix('~') else {
        return path.to_string();
    };
    // Only expand `~`, `~/...`, or `~\...`; leave `~user` untouched.
    if !rest.is_empty() && !rest.starts_with('/') && !rest.starts_with('\\') {
        return path.to_string();
    }
    let trimmed = home.trim_end_matches(['/', '\\']);
    // Keep trailing separator on `/` and Windows drive roots (`C:\`), since bare `C:` is drive-relative CWD.
    let base = if trimmed.is_empty() || trimmed.ends_with(':') {
        home
    } else {
        trimmed
    };
    if base.is_empty() {
        return path.to_string();
    }
    if rest.is_empty() {
        return base.to_string();
    }
    let sep = if home.contains('\\') { '\\' } else { '/' };
    let mut out = String::with_capacity(base.len() + 1 + rest.len());
    out.push_str(base);
    if !base.ends_with('/') && !base.ends_with('\\') {
        out.push(sep);
    }
    out.push_str(rest.trim_start_matches(['/', '\\']));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tilde_is_the_home() {
        assert_eq!(expand_home_with("~", "/home/you"), "/home/you");
        assert_eq!(expand_home_with("~", "C:\\Users\\you"), "C:\\Users\\you");
    }

    #[test]
    fn a_tilde_with_a_path_is_inside_the_home() {
        assert_eq!(
            expand_home_with("~/Documents", "/home/you"),
            "/home/you/Documents"
        );
        assert_eq!(
            expand_home_with("~\\Documents", "C:\\Users\\you"),
            "C:\\Users\\you\\Documents"
        );
    }

    #[test]
    fn a_path_that_does_not_start_with_a_tilde_is_left_alone() {
        assert_eq!(expand_home_with("/home/you", "/home/other"), "/home/you");
        assert_eq!(expand_home_with(".", "/home/other"), ".");
        assert_eq!(expand_home_with("", "/home/other"), "");
    }

    #[test]
    fn a_tilde_that_names_another_user_is_left_alone() {
        assert_eq!(expand_home_with("~someone", "/home/you"), "~someone");
        assert_eq!(
            expand_home_with("~someone/Documents", "/home/you"),
            "~someone/Documents"
        );
    }

    #[test]
    fn a_tilde_inside_the_path_is_not_the_home() {
        assert_eq!(
            expand_home_with("/tmp/~/backup", "/home/you"),
            "/tmp/~/backup"
        );
    }

    #[test]
    fn a_machine_with_no_home_leaves_the_path_alone() {
        assert_eq!(expand_home_with("~", ""), "~");
        assert_eq!(expand_home_with("~/Documents", ""), "~/Documents");
    }

    #[test]
    fn the_home_that_is_the_separator_itself_is_kept() {
        assert_eq!(expand_home_with("~", "/"), "/");
        assert_eq!(expand_home_with("~/Documents", "/"), "/Documents");
    }

    #[test]
    fn a_home_that_is_a_drive_root_keeps_its_separator() {
        // Bare `C:` is the current directory on drive C:, not the root.
        assert_eq!(expand_home_with("~", "C:\\"), "C:\\");
        assert_eq!(expand_home_with("~/Documents", "C:\\"), "C:\\Documents");
        assert_eq!(expand_home_with("~", "/"), "/");
    }

    #[test]
    fn a_trailing_separator_on_the_home_is_not_doubled() {
        assert_eq!(
            expand_home_with("~/Documents", "/home/you/"),
            "/home/you/Documents"
        );
        assert_eq!(
            expand_home_with("~/Documents", "C:\\Users\\you\\"),
            "C:\\Users\\you\\Documents"
        );
    }
}
