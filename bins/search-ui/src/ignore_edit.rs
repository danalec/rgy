// SPDX-License-Identifier: Apache-2.0

//! Helpers to ignore search hits by appending patterns to `.rgyignore`.

use std::path::{Path, PathBuf};

/// Normalize a path string into `/` separators and trim trailing slashes for matching.
fn normalize_match_path(path: &str) -> String {
    let norm = path.replace('\\', "/");
    if norm.len() > 1 {
        norm.trim_end_matches('/').to_string()
    } else {
        norm
    }
}

/// Whether `candidate` matches `target` itself or lives inside `target` when `is_dir` is true.
pub fn path_matches_ignored(candidate: &str, target: &str, is_dir: bool) -> bool {
    let c = normalize_match_path(candidate);
    let t = normalize_match_path(target);
    if c == t {
        return true;
    }
    if !is_dir {
        return false;
    }
    c.len() > t.len() && c.starts_with(&t) && c.as_bytes()[t.len()] == b'/'
}

/// Append `target_path`'s basename (with trailing `/` for folders) to `<parent>/.rgyignore`.
///
/// If the exact rule is already present in `<parent>/.rgyignore`, the file is left
/// unchanged and `Ok((ignore_file, pattern))` is returned.
pub fn append_to_rgyignore(
    target_path: &str,
    is_folder: bool,
) -> Result<(PathBuf, String), String> {
    let target = Path::new(target_path);
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("cannot derive entry name from {target_path}"))?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("cannot determine parent directory of {target_path}"))?;

    let treat_as_dir = is_folder || target.is_dir();
    let pattern = if treat_as_dir {
        format!("{file_name}/")
    } else {
        file_name.to_string()
    };

    let ignore_path = parent.join(".rgyignore");
    let existing = match std::fs::read_to_string(&ignore_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read {}: {e}", ignore_path.display())),
    };

    if existing.lines().any(|line| line.trim() == pattern) {
        return Ok((ignore_path, pattern));
    }

    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&pattern);
    updated.push('\n');
    std::fs::write(&ignore_path, updated)
        .map_err(|e| format!("write {}: {e}", ignore_path.display()))?;
    Ok((ignore_path, pattern))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_to_rgyignore_adds_file_and_dir_rules_without_duplicates() {
        let dir = std::env::temp_dir().join(format!("rgy-ignore-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cache")).unwrap();
        let file = dir.join("noise.log");
        std::fs::write(&file, b"log").unwrap();

        std::fs::write(dir.join(".rgyignore"), b"*.tmp").unwrap();

        let (ig_file, pat1) = append_to_rgyignore(file.to_str().unwrap(), false).unwrap();
        assert_eq!(pat1, "noise.log");
        assert_eq!(ig_file, dir.join(".rgyignore"));

        let (_, pat2) = append_to_rgyignore(dir.join("cache").to_str().unwrap(), true).unwrap();
        assert_eq!(pat2, "cache/");

        // Repeating the same rule must not duplicate it.
        let _ = append_to_rgyignore(file.to_str().unwrap(), false).unwrap();

        let written = std::fs::read_to_string(&ig_file).unwrap();
        assert_eq!(written, "*.tmp\nnoise.log\ncache/\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_matches_ignored_checks_exact_and_descendants() {
        assert!(path_matches_ignored("/a/b/cache", "/a/b/cache", true));
        assert!(path_matches_ignored("/a/b/cache/x.bin", "/a/b/cache", true));
        assert!(!path_matches_ignored(
            "/a/b/cache2/x.bin",
            "/a/b/cache",
            true
        ));
        assert!(!path_matches_ignored(
            "/a/b/file.txt/x",
            "/a/b/file.txt",
            false
        ));
    }
}
