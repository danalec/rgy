// SPDX-License-Identifier: AGPL-3.0-only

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

    /// Negative walk globs (`!<pat>`) equivalent to this profile for external walkers (such as TV stores).
    pub fn tv_exclude_globs(self) -> alloc::vec::Vec<alloc::string::String> {
        let mut out = alloc::vec::Vec::new();
        let include_dev = matches!(self, Self::Dev | Self::DevAndCloud);
        let include_cloud = matches!(self, Self::Cloud | Self::DevAndCloud);
        if include_dev {
            for d in DEV_EXCLUDED_DIRS {
                if let Ok(s) = core::str::from_utf8(d) {
                    out.push(alloc::format!("!{s}/"));
                }
            }
        }
        if include_cloud {
            for d in CLOUD_EXCLUDED_DIRS {
                if let Ok(s) = core::str::from_utf8(d) {
                    out.push(alloc::format!("!{s}/"));
                }
            }
            for f in CLOUD_EXCLUDED_FILES {
                if let Ok(s) = core::str::from_utf8(f) {
                    out.push(alloc::format!("!{s}"));
                }
            }
        }
        out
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

/// Whether `rel` (relative to scan root, `/` separated, no leading slash) is
/// excluded by `options` or any of its ancestor directories is excluded.
///
/// Mirrors `walk::list_dir_filtered` so live event filtering and rescans agree
/// with the initial walk: an ignored parent directory excludes everything below
/// it even if a nested rule tries to negate a descendant.
pub fn is_excluded_rel(
    options: &WalkOptions,
    root_scope: Option<&IgnoreScope>,
    rel: &[u8],
    is_dir: bool,
) -> bool {
    if !options.is_active() || rel.is_empty() {
        return false;
    }
    let rel = rel.strip_prefix(b"/").unwrap_or(rel);
    let rel = rel.strip_suffix(b"/").unwrap_or(rel);
    if rel.is_empty() {
        return false;
    }
    let has_profile = !matches!(options.profile, ExclusionProfile::None);
    if !has_profile && root_scope.is_none() {
        return false;
    }
    let mut start = 0usize;
    while start < rel.len() {
        let (end, is_last) = match rel[start..].iter().position(|&b| b == b'/') {
            Some(off) => (start + off, false),
            None => (rel.len(), true),
        };
        let seg = &rel[start..end];
        let seg_is_dir = !is_last || is_dir;
        if !seg.is_empty() {
            if has_profile {
                if seg_is_dir && options.profile.excludes_dir(seg) {
                    return true;
                }
                if !seg_is_dir && options.profile.excludes_file(seg) {
                    return true;
                }
            }
            if let Some(scope) = root_scope
                && scope.is_ignored(&rel[..end], seg_is_dir)
            {
                return true;
            }
        }
        start = end + 1;
    }
    false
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
    /// according to standard gitignore precedence (last match wins). Zero heap allocation.
    pub fn is_ignored(&self, rel: &[u8], is_dir: bool) -> bool {
        self.decide_chain(rel, is_dir).unwrap_or(false)
    }

    fn decide_chain(&self, rel: &[u8], is_dir: bool) -> Option<bool> {
        let parent_decision = self
            .parent
            .as_deref()
            .and_then(|p| p.decide_chain(rel, is_dir));
        let scoped_rel = if self.base_rel.is_empty() {
            Some(rel)
        } else if let Some(after) = rel.strip_prefix(self.base_rel.as_slice()) {
            Some(after.strip_prefix(b"/").unwrap_or(after))
        } else {
            None
        };
        let local_decision = scoped_rel
            .filter(|s| !s.is_empty())
            .and_then(|s| self.matcher.decide(s, is_dir));
        local_decision.or(parent_decision)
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

fn match_at(pat: &[u8], txt: &[u8], mut at_seg_start: bool) -> bool {
    let mut pi = 0usize;
    let mut ti = 0usize;
    // Latest `**/` checkpoint (`(pat_after_dd, txt_seg_start)`) and within-segment `*` checkpoint (`(pat_after_star, txt_star)`).
    let mut dd: Option<(usize, usize)> = None;
    let mut star: Option<(usize, usize)> = None;

    while ti < txt.len() || pi < pat.len() {
        if at_seg_start && pat[pi..].starts_with(b"**") {
            if pi + 2 == pat.len() {
                return true;
            }
            if pat[pi + 2] == b'/' {
                pi += 3;
                dd = Some((pi, ti));
                star = None;
                at_seg_start = true;
                continue;
            }
        }

        if pi < pat.len() {
            match pat[pi] {
                b'*' => {
                    while pi < pat.len() && pat[pi] == b'*' {
                        pi += 1;
                    }
                    star = Some((pi, ti));
                    continue;
                }
                b'?' if ti < txt.len() && txt[ti] != b'/' => {
                    pi += 1;
                    ti += 1;
                    at_seg_start = false;
                    continue;
                }
                b'\\' if pi + 1 < pat.len() && ti < txt.len() && txt[ti] == pat[pi + 1] => {
                    at_seg_start = pat[pi + 1] == b'/';
                    pi += 2;
                    ti += 1;
                    continue;
                }
                b'[' => {
                    if let Some((matched, next_pat)) = match_class(&pat[pi + 1..], &txt[ti..]) {
                        if matched {
                            pi = pat.len() - next_pat.len();
                            ti += 1;
                            at_seg_start = false;
                            continue;
                        }
                    } else if ti < txt.len() && txt[ti] == b'[' {
                        pi += 1;
                        ti += 1;
                        at_seg_start = false;
                        continue;
                    }
                }
                ch if ti < txt.len() && txt[ti] == ch => {
                    pi += 1;
                    ti += 1;
                    at_seg_start = ch == b'/';
                    continue;
                }
                _ => {}
            }
        }

        if let Some((sp, st)) = star
            && st < txt.len()
            && txt[st] != b'/'
        {
            pi = sp;
            ti = st + 1;
            star = Some((sp, ti));
            at_seg_start = false;
            continue;
        }

        if let Some((dp, dt)) = dd
            && let Some(rel_slash) = txt[dt..].iter().position(|&b| b == b'/')
        {
            let next_seg = dt + rel_slash + 1;
            pi = dp;
            ti = next_seg;
            dd = Some((dp, next_seg));
            star = None;
            at_seg_start = true;
            continue;
        }

        return false;
    }

    true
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

    #[test]
    fn glob_matcher_is_linear_on_pathological_multi_star_inputs() {
        let pat = b"*a*a*a*a*a*a*a*a*a*a*a*b";
        let txt = [b'a'; 64];
        assert!(!glob_match(pat, &txt));
        let matcher = GitignoreMatcher::parse(b"src/**/test_*.rs\n");
        assert!(matcher.is_ignored(b"src/a/test_1/test_2.rs", false));
    }

    #[test]
    fn is_excluded_rel_matches_ancestors_profile_and_root_excludes() {
        let opts = WalkOptions {
            profile: ExclusionProfile::DevAndCloud,
            excludes: alloc::vec![b"AppData/Local/Temp/".to_vec(), b"*.tmp".to_vec()],
            ..WalkOptions::default()
        };
        let scope = opts.root_ignore_scope();
        assert!(is_excluded_rel(
            &opts,
            scope.as_deref(),
            b"AppData/Local/Temp/playwright-1/Default/Cache/data_0",
            false
        ));
        assert!(is_excluded_rel(
            &opts,
            scope.as_deref(),
            b"AppData/Local/Temp",
            true
        ));
        assert!(!is_excluded_rel(
            &opts,
            scope.as_deref(),
            b"AppData/Local",
            true
        ));
        assert!(is_excluded_rel(
            &opts,
            scope.as_deref(),
            b"proj/node_modules/pkg/index.js",
            false
        ));
        assert!(is_excluded_rel(
            &opts,
            scope.as_deref(),
            b"docs/notes.tmp",
            false
        ));
        assert!(is_excluded_rel(
            &opts,
            scope.as_deref(),
            b"sync/~$budget.xlsx",
            false
        ));
        assert!(!is_excluded_rel(
            &opts,
            scope.as_deref(),
            b"src/main.rs",
            false
        ));
    }
}
