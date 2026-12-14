// SPDX-License-Identifier: Apache-2.0

//! `#![no_std]` path exclusion rules: `.gitignore` matching and predefined exclusion profiles.
//!
//! Used by [`crate::walk`] when [`WalkOptions`] activates `.gitignore` filtering or a
//! [`ExclusionProfile`]. Needs only `core` + `alloc`.

use alloc::sync::Arc;
use alloc::vec::Vec;

/// Directories excluded by [`ExclusionProfile::Dev`].
const DEV_EXCLUDED_DIRS: &[&[u8]] = &[
    b".git",
    b"target",
    b"node_modules",
    b".venv",
    b"__pycache__",
    b".cache",
    b"dist",
    b"build",
    b".next",
    b".nuxt",
    b".tox",
    b".pytest_cache",
    b".mypy_cache",
    b".gradle",
    b"vendor",
    b".idea",
    b".vs",
];

/// Directories excluded by [`ExclusionProfile::Cloud`] and [`ExclusionProfile::DevAndCloud`].
const CLOUD_EXCLUDED_DIRS: &[&[u8]] = &[
    b".sync",
    b".dropbox.cache",
    b".tmp.drivedownload",
    b".tmp.driveupload",
];

/// File basename patterns excluded by [`ExclusionProfile::Cloud`] and
/// [`ExclusionProfile::DevAndCloud`] (sync journals, locks, and conflicts).
const CLOUD_EXCLUDED_FILES: &[&[u8]] = &[
    b".sync_*.db*",
    b".csync_journal.db*",
    b".owncloudsync.log*",
    b".nextcloudsync.log*",
    b"*_conflict-*",
    b"* (conflicted copy*",
    b".~lock.*#",
    b"~$*",
    b".dropbox",
    b".dropbox.attr",
    b".megaignore",
];

/// Built-in directory exclusion profile for tree scans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExclusionProfile {
    /// Exclude nothing beyond system skip rules.
    #[default]
    None,
    /// Exclude common version-control and build/cache artifact directories.
    Dev,
    /// Exclude cloud sync metadata directories, journals, locks, and conflict copies.
    Cloud,
    /// Combine [`ExclusionProfile::Dev`] and [`ExclusionProfile::Cloud`].
    DevAndCloud,
}

impl ExclusionProfile {
    /// Parse a profile name (`"none"`, `"dev"`, `"cloud"`, `"dev,cloud"`, `"cloud,dev"`,
    /// or `"all"`, ASCII case-insensitive).
    pub fn parse(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        if trimmed.eq_ignore_ascii_case("none") {
            Some(Self::None)
        } else if trimmed.eq_ignore_ascii_case("dev") {
            Some(Self::Dev)
        } else if trimmed.eq_ignore_ascii_case("cloud") {
            Some(Self::Cloud)
        } else if trimmed.eq_ignore_ascii_case("all")
            || trimmed.eq_ignore_ascii_case("dev,cloud")
            || trimmed.eq_ignore_ascii_case("cloud,dev")
        {
            Some(Self::DevAndCloud)
        } else {
            None
        }
    }

    /// Canonical CLI flag value for this profile.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Dev => "dev",
            Self::Cloud => "cloud",
            Self::DevAndCloud => "dev,cloud",
        }
    }

    /// Whether development/build directory exclusions are active.
    pub const fn has_dev(self) -> bool {
        matches!(self, Self::Dev | Self::DevAndCloud)
    }

    /// Whether cloud sync metadata/conflict exclusions are active.
    pub const fn has_cloud(self) -> bool {
        matches!(self, Self::Cloud | Self::DevAndCloud)
    }

    /// Whether a directory with entry basename `name` is excluded by this profile.
    pub fn excludes_dir(self, name: &[u8]) -> bool {
        (self.has_dev() && DEV_EXCLUDED_DIRS.contains(&name))
            || (self.has_cloud() && CLOUD_EXCLUDED_DIRS.contains(&name))
    }

    /// Whether a non-directory entry with basename `name` is excluded by this profile.
    pub fn excludes_file(self, name: &[u8]) -> bool {
        self.has_cloud() && CLOUD_EXCLUDED_FILES.iter().any(|pat| glob_match(pat, name))
    }
}

/// Optional walk filters passed to discovery scans.
///
/// The default leaves `.gitignore`, `.rgyignore`, symlink skipping, remote-fs
/// mount skipping, [`ExclusionProfile::None`], and custom `--exclude` patterns
/// off, so existing walks enumerate every entry unless opted in.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WalkOptions {
    /// Respect `.gitignore` files encountered during the walk.
    pub gitignore: bool,
    /// Respect `.rgyignore` files encountered during the walk (gitignore syntax).
    pub rgyignore: bool,
    /// Skip all symlink/link entries (`KIND_LINK`) during discovery.
    pub no_symlinks: bool,
    /// Skip descending into remote/FUSE cloud mounts (`FLAG_MOUNT`) on Linux.
    pub skip_remote_fs: bool,
    /// Built-in directory/file exclusion profile.
    pub profile: ExclusionProfile,
    /// Root-level gitignore-style exclusion patterns (e.g. from `--exclude`).
    pub excludes: Vec<Vec<u8>>,
}

impl WalkOptions {
    /// Whether any filtering rule is enabled.
    pub fn is_active(&self) -> bool {
        self.gitignore
            || self.rgyignore
            || self.no_symlinks
            || self.skip_remote_fs
            || !matches!(self.profile, ExclusionProfile::None)
            || !self.excludes.is_empty()
    }

    /// Build the root [`IgnoreScope`] from `self.excludes`, if non-empty.
    pub fn root_ignore_scope(&self) -> Option<Arc<IgnoreScope>> {
        if self.excludes.is_empty() {
            return None;
        }
        let mut buf = Vec::new();
        for pat in &self.excludes {
            if !pat.is_empty() {
                buf.extend_from_slice(pat);
                buf.push(b'\n');
            }
        }
        if buf.is_empty() {
            return None;
        }
        Some(IgnoreScope::child(Vec::new(), &buf, None))
    }
}

/// One parsed `.gitignore` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    pattern: Vec<u8>,
    negated: bool,
    dir_only: bool,
    anchored: bool,
}

/// Rules parsed from a single `.gitignore` file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitignoreMatcher {
    rules: Vec<Rule>,
}

impl GitignoreMatcher {
    /// Parse `.gitignore` file bytes into an ordered rule list.
    pub fn parse(bytes: &[u8]) -> Self {
        let mut rules = Vec::new();
        for raw_line in bytes.split(|&b| b == b'\n') {
            let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            let line = trim_trailing_unescaped_spaces(line);
            if line.is_empty() {
                continue;
            }
            if line[0] == b'#' {
                continue;
            }
            let (negated, rest) = if line[0] == b'!' {
                (true, &line[1..])
            } else {
                (false, line)
            };
            if rest.is_empty() {
                continue;
            }
            let (dir_only, rest) = strip_trailing_unescaped_slash(rest);
            if rest.is_empty() {
                continue;
            }
            let (leading_slash, rest) = match rest.strip_prefix(b"/") {
                Some(stripped) => (true, stripped),
                None => (false, rest),
            };
            if rest.is_empty() {
                continue;
            }
            let anchored = leading_slash || rest.contains(&b'/');
            rules.push(Rule {
                pattern: rest.to_vec(),
                negated,
                dir_only,
                anchored,
            });
        }
        Self { rules }
    }

    /// Match a single path (relative to this `.gitignore`'s directory, `/` separated).
    pub fn is_ignored(&self, rel: &[u8], is_dir: bool) -> bool {
        self.decide(rel, is_dir).unwrap_or(false)
    }

    /// Return `Some(true)` if ignored, `Some(false)` if explicitly unignored, or `None`.
    fn decide(&self, rel: &[u8], is_dir: bool) -> Option<bool> {
        let basename = rel.rsplit(|&b| b == b'/').next().unwrap_or(rel);
        let mut decision = None;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            let target = if rule.anchored { rel } else { basename };
            if glob_match(&rule.pattern, target) {
                decision = Some(!rule.negated);
            }
        }
        decision
    }
}

/// Hierarchical `.gitignore` scope chain from scan root down to the current directory.
#[derive(Debug, Clone)]
pub struct IgnoreScope {
    base_rel: Vec<u8>,
    matcher: GitignoreMatcher,
    parent: Option<Arc<IgnoreScope>>,
}

impl IgnoreScope {
    /// Parse a `.gitignore` belonging to `base_rel` (empty for scan root) and link `parent`.
    pub fn child(
        base_rel: Vec<u8>,
        bytes: &[u8],
        parent: Option<Arc<IgnoreScope>>,
    ) -> Arc<IgnoreScope> {
        Arc::new(IgnoreScope {
            base_rel,
            matcher: GitignoreMatcher::parse(bytes),
            parent,
        })
    }

    /// Whether `rel` (relative to scan root, `/` separated) is ignored by this scope chain.
    ///
    /// Rules evaluate outermost-to-innermost so nested `.gitignore` files override parents
    /// according to standard gitignore precedence (last match wins).
    pub fn is_ignored(&self, rel: &[u8], is_dir: bool) -> bool {
        let mut chain = Vec::new();
        let mut cur = Some(self);
        while let Some(scope) = cur {
            chain.push(scope);
            cur = scope.parent.as_deref();
        }
        let mut ignored = false;
        for scope in chain.into_iter().rev() {
            let scoped_rel = if scope.base_rel.is_empty() {
                rel
            } else if let Some(after) = rel.strip_prefix(scope.base_rel.as_slice()) {
                after.strip_prefix(b"/").unwrap_or(after)
            } else {
                continue;
            };
            if scoped_rel.is_empty() {
                continue;
            }
            if let Some(d) = scope.matcher.decide(scoped_rel, is_dir) {
                ignored = d;
            }
        }
        ignored
    }
}

fn trim_trailing_unescaped_spaces(mut s: &[u8]) -> &[u8] {
    while let Some(&last) = s.last() {
        if last != b' ' && last != b'\t' {
            break;
        }
        let backslashes = s[..s.len() - 1]
            .iter()
            .rev()
            .take_while(|&&b| b == b'\\')
            .count();
        if backslashes % 2 == 1 {
            break;
        }
        s = &s[..s.len() - 1];
    }
    s
}

fn strip_trailing_unescaped_slash(s: &[u8]) -> (bool, &[u8]) {
    if let Some(without) = s.strip_suffix(b"/") {
        let backslashes = without.iter().rev().take_while(|&&b| b == b'\\').count();
        if backslashes % 2 == 0 {
            return (true, without);
        }
    }
    (false, s)
}

/// Match gitignore glob `pat` against `/` separated path bytes `txt`.
fn glob_match(pat: &[u8], txt: &[u8]) -> bool {
    match_at(pat, txt, true)
}

fn match_at(pat: &[u8], txt: &[u8], at_seg_start: bool) -> bool {
    // Handle `**` only when it starts at a path segment boundary and is followed by `/` or end.
    if at_seg_start && pat.starts_with(b"**") {
        if pat.len() == 2 {
            return true;
        }
        if pat[2] == b'/' {
            let rest_pat = &pat[3..];
            // Zero segments matched by `**/`.
            if match_at(rest_pat, txt, true) {
                return true;
            }
            // One or more segments matched by `**/`.
            let mut pos = 0;
            while let Some(slash) = txt[pos..].iter().position(|&b| b == b'/') {
                let next_seg = pos + slash + 1;
                if match_at(rest_pat, &txt[next_seg..], true) {
                    return true;
                }
                pos = next_seg;
            }
            return false;
        }
    }

    if pat.is_empty() {
        return txt.is_empty();
    }

    match pat[0] {
        b'*' => {
            // Collapse consecutive non-segment `*` wildcards.
            let mut skip = 1;
            while skip < pat.len() && pat[skip] == b'*' {
                skip += 1;
            }
            let rest_pat = &pat[skip..];
            if rest_pat.is_empty() {
                return !txt.contains(&b'/');
            }
            let mut idx = 0;
            loop {
                if match_at(rest_pat, &txt[idx..], false) {
                    return true;
                }
                if idx >= txt.len() || txt[idx] == b'/' {
                    return false;
                }
                idx += 1;
            }
        }
        b'?' => {
            if txt.is_empty() || txt[0] == b'/' {
                false
            } else {
                match_at(&pat[1..], &txt[1..], false)
            }
        }
        b'\\' if pat.len() >= 2 => {
            if txt.is_empty() || txt[0] != pat[1] {
                false
            } else {
                match_at(&pat[2..], &txt[1..], pat[1] == b'/')
            }
        }
        b'[' => {
            if let Some((matched, next_pat)) = match_class(&pat[1..], txt) {
                matched && match_at(next_pat, &txt[1..], false)
            } else {
                !txt.is_empty() && txt[0] == b'[' && match_at(&pat[1..], &txt[1..], false)
            }
        }
        ch => !txt.is_empty() && txt[0] == ch && match_at(&pat[1..], &txt[1..], ch == b'/'),
    }
}

/// Match a glob character class `[...]` (starting after `[`) against `txt`.
/// Returns `None` if no closing `]` is present so the caller treats `[` literally.
fn match_class<'a>(class: &'a [u8], txt: &[u8]) -> Option<(bool, &'a [u8])> {
    // Locate closing `]`, treating an immediate `]` or `!]`, `^]` as literal in class.
    let mut i = 0;
    let negated = if class.first().is_some_and(|&b| b == b'!' || b == b'^') {
        i += 1;
        true
    } else {
        false
    };
    if class.get(i) == Some(&b']') {
        i += 1;
    }
    let mut close = None;
    while i < class.len() {
        if class[i] == b'\\' && i + 1 < class.len() {
            i += 2;
            continue;
        }
        if class[i] == b'/' {
            return None;
        }
        if class[i] == b']' {
            close = Some(i);
            break;
        }
        i += 1;
    }
    let close = close?;
    let body_start = usize::from(negated);
    let body = &class[body_start..close];
    let rest_pat = &class[close + 1..];

    let Some(&ch) = txt.first() else {
        return Some((false, rest_pat));
    };
    if ch == b'/' {
        return Some((false, rest_pat));
    }

    let mut matched = false;
    let mut j = 0;
    while j < body.len() {
        let lo = if body[j] == b'\\' && j + 1 < body.len() {
            j += 1;
            let c = body[j];
            j += 1;
            c
        } else {
            let c = body[j];
            j += 1;
            c
        };
        if j + 1 < body.len() && body[j] == b'-' {
            j += 1; // consume '-'
            let hi = if body[j] == b'\\' && j + 1 < body.len() {
                j += 1;
                let c = body[j];
                j += 1;
                c
            } else {
                let c = body[j];
                j += 1;
                c
            };
            if lo <= ch && ch <= hi {
                matched = true;
            }
        } else if ch == lo {
            matched = true;
        }
    }
    if negated {
        matched = !matched;
    }
    Some((matched, rest_pat))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusion_profile_parses_and_matches_dev_dirs() {
        assert_eq!(
            ExclusionProfile::parse("none"),
            Some(ExclusionProfile::None)
        );
        assert_eq!(ExclusionProfile::parse("DEV"), Some(ExclusionProfile::Dev));
        assert_eq!(
            ExclusionProfile::parse("cloud"),
            Some(ExclusionProfile::Cloud)
        );
        assert_eq!(
            ExclusionProfile::parse("dev,cloud"),
            Some(ExclusionProfile::DevAndCloud)
        );
        assert_eq!(
            ExclusionProfile::parse("cloud,dev"),
            Some(ExclusionProfile::DevAndCloud)
        );
        assert_eq!(
            ExclusionProfile::parse("all"),
            Some(ExclusionProfile::DevAndCloud)
        );
        assert_eq!(ExclusionProfile::parse("unknown"), None);

        assert!(!ExclusionProfile::None.excludes_dir(b".git"));
        assert!(ExclusionProfile::Dev.excludes_dir(b".git"));
        assert!(ExclusionProfile::Dev.excludes_dir(b"node_modules"));
        assert!(ExclusionProfile::Dev.excludes_dir(b"target"));
        assert!(!ExclusionProfile::Dev.excludes_dir(b"src"));
        assert!(!ExclusionProfile::Dev.excludes_dir(b".dropbox.cache"));

        assert!(ExclusionProfile::Cloud.excludes_dir(b".dropbox.cache"));
        assert!(ExclusionProfile::Cloud.excludes_dir(b".sync"));
        assert!(!ExclusionProfile::Cloud.excludes_dir(b".git"));
        assert!(ExclusionProfile::Cloud.excludes_file(b".sync_a1b2c3.db"));
        assert!(ExclusionProfile::Cloud.excludes_file(b".sync_a1b2c3.db-wal"));
        assert!(ExclusionProfile::Cloud.excludes_file(b"report_conflict-2026.pdf"));
        assert!(ExclusionProfile::Cloud.excludes_file(b"notes (conflicted copy 1).txt"));
        assert!(ExclusionProfile::Cloud.excludes_file(b"~$budget.xlsx"));
        assert!(ExclusionProfile::Cloud.excludes_file(b".~lock.sheet.ods#"));
        assert!(!ExclusionProfile::Cloud.excludes_file(b"report.pdf"));

        assert!(ExclusionProfile::DevAndCloud.excludes_dir(b"target"));
        assert!(ExclusionProfile::DevAndCloud.excludes_dir(b".dropbox.cache"));
        assert!(ExclusionProfile::DevAndCloud.excludes_file(b".sync_abc.db"));
    }

    #[test]
    fn gitignore_handles_comments_negation_anchors_dirs_and_globs() {
        let matcher = GitignoreMatcher::parse(
            b"\
# Comment line
\\#literal-hash
*.log
!important.log
build/
/root-only.txt
src/**/test_*.rs
item[0-9]?.dat
",
        );

        assert!(matcher.is_ignored(b"debug.log", false));
        assert!(matcher.is_ignored(b"sub/debug.log", false));
        assert!(!matcher.is_ignored(b"important.log", false));
        assert!(!matcher.is_ignored(b"sub/important.log", false));

        assert!(matcher.is_ignored(b"#literal-hash", false));
        assert!(!matcher.is_ignored(b"Comment line", false));

        // Directory-only rule matches directory at any depth, not a file of same name.
        assert!(matcher.is_ignored(b"build", true));
        assert!(matcher.is_ignored(b"sub/build", true));
        assert!(!matcher.is_ignored(b"build", false));

        // Anchored rule applies only at root.
        assert!(matcher.is_ignored(b"root-only.txt", false));
        assert!(!matcher.is_ignored(b"sub/root-only.txt", false));

        // Double-star matches zero or multiple directories.
        assert!(matcher.is_ignored(b"src/test_a.rs", false));
        assert!(matcher.is_ignored(b"src/a/b/test_c.rs", false));
        assert!(!matcher.is_ignored(b"other/test_a.rs", false));

        // Character class + `?`.
        assert!(matcher.is_ignored(b"item3a.dat", false));
        assert!(!matcher.is_ignored(b"itemxa.dat", false));
    }

    #[test]
    fn nested_ignore_scope_overrides_parent_rules() {
        let root = IgnoreScope::child(Vec::new(), b"*.tmp\n", None);
        let sub = IgnoreScope::child(b"sub".to_vec(), b"!keep.tmp\nextra/\n", Some(root));

        assert!(sub.is_ignored(b"a.tmp", false));
        assert!(sub.is_ignored(b"sub/drop.tmp", false));
        assert!(!sub.is_ignored(b"sub/keep.tmp", false));
        assert!(sub.is_ignored(b"sub/extra", true));
        // Nested rule for `sub` does not leak outside `sub`.
        assert!(!sub.is_ignored(b"extra", true));
    }

    #[test]
    fn walk_options_is_active_and_root_ignore_scope() {
        let def = WalkOptions::default();
        assert!(!def.is_active());
        assert!(def.root_ignore_scope().is_none());

        let rgyig = WalkOptions {
            rgyignore: true,
            ..WalkOptions::default()
        };
        assert!(rgyig.is_active());

        let nosym = WalkOptions {
            no_symlinks: true,
            ..WalkOptions::default()
        };
        assert!(nosym.is_active());

        let remote = WalkOptions {
            skip_remote_fs: true,
            ..WalkOptions::default()
        };
        assert!(remote.is_active());

        let excl = WalkOptions {
            excludes: alloc::vec![b"*.sync_*.db".to_vec(), b"links/".to_vec()],
            ..WalkOptions::default()
        };
        assert!(excl.is_active());
        let scope = excl.root_ignore_scope().expect("root ignore scope");
        assert!(scope.is_ignored(b".sync_abc.db", false));
        assert!(scope.is_ignored(b"links", true));
        assert!(!scope.is_ignored(b"notes.txt", false));
    }
}
