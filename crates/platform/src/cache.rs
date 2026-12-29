// SPDX-License-Identifier: AGPL-3.0-only

//! Where the index lives.
//!
//! The next generation's index has to land **with** the one the current
//! generation already wrote, not beside it: a manifest in one directory and
//! segments in another is an index nobody can open, and the failure is
//! silent until the moment the index is needed.
//!
//! So this resolver speaks the same vocabulary as
//! `crates/name-core/src/persist.rs` — the same environment variable, the
//! same platform directories, the same last resort — and the two must
//! agree. The rules, in the order they are tried:
//!
//! 1. `RGY_INDEX_DIR` overrides everything: the user said where the index
//!    is, and that is the end of the discussion;
//! 2. the platform's own cache directory — `%LOCALAPPDATA%` on Windows,
//!    `$XDG_CACHE_HOME` (or `~/.cache`) on Linux, `~/Library/Caches` on
//!    macOS;
//! 3. `std::env::temp_dir()`, the last resort for a machine with no home
//!    at all.
//!
//! The temp dir is the **last** resort and not the first one reached: it
//! is shared by every user on the host, and a file there is a file
//! somebody else can replace.
//!
//! # The pure functions
//!
//! The resolver is split in two: [`index_base_dir_from`] and
//! [`cache_dir_from`] take the environment as arguments and answer with a
//! directory, and [`index_base_dir`] and [`cache_dir`] read the real
//! environment and call them. A test that sets an environment variable
//! races every other test in the process, so the rules are tested on the
//! pure half — and the impure half is a thin wrapper with nothing to get
//! wrong.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The environment variable that overrides the index directory.
pub const INDEX_DIR_ENV: &str = "RGY_INDEX_DIR";

/// The name of the folder the index files live in, inside the base
/// directory.
///
/// The same name `crates/name-core/src/persist.rs` uses, so the two
/// generations of index share one directory instead of splitting it.
pub const INDEX_SUBDIR: &str = "rgy";

/// The directory the index files live in.
///
/// `RGY_INDEX_DIR` when it is set, else the platform's cache directory,
/// else the temporary directory — with `rgy` under it, which is where
/// `crates/name-core/src/persist.rs` puts the index files.
pub fn index_dir() -> PathBuf {
    index_base_dir().join(INDEX_SUBDIR)
}

/// The directory the index directory sits in.
///
/// The override, the platform's cache directory or the temporary
/// directory — without the `rgy` under it.
pub fn index_base_dir() -> PathBuf {
    index_base_dir_from(
        std::env::var_os(INDEX_DIR_ENV).as_deref(),
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        home_env().as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
        &std::env::temp_dir(),
    )
}

/// The base directory, given the environment.
///
/// The arguments are the four the rules read, in the order the rules try
/// them: the override, the XDG cache home, the user's home, and the
/// Windows local application data. The last argument is the temporary
/// directory, the last resort.
pub fn index_base_dir_from(
    override_dir: Option<&OsStr>,
    xdg: Option<&OsStr>,
    home: Option<&OsStr>,
    local: Option<&OsStr>,
    temp: &Path,
) -> PathBuf {
    match non_empty(override_dir) {
        Some(dir) => dir,
        None => cache_dir_from(xdg, home, local).unwrap_or_else(|| temp.to_path_buf()),
    }
}

/// The platform's cache directory, read from the environment.
///
/// `None` when the machine has none: no home, no local application data,
/// no XDG cache home. The caller then falls back to the temporary
/// directory.
pub fn cache_dir() -> Option<PathBuf> {
    cache_dir_from(
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        home_env().as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
    )
}

/// The cache directory, given the environment.
///
/// `$XDG_CACHE_HOME` when it is set, else `~/.cache` on Linux and
/// `~/Library/Caches` on macOS — the two the manual names. Windows keeps
/// `%LOCALAPPDATA%`, and `%USERPROFILE%\AppData\Local` when that is unset.
///
/// An **empty** variable is not a directory: `XDG_CACHE_HOME=` in a shell
/// profile is a way of saying "unset", not a way of pointing the cache at
/// the current folder.
pub fn cache_dir_from(
    xdg: Option<&OsStr>,
    home: Option<&OsStr>,
    local: Option<&OsStr>,
) -> Option<PathBuf> {
    if cfg!(windows) {
        return non_empty(local)
            .or_else(|| non_empty(home).map(|h| h.join("AppData").join("Local")));
    }
    if cfg!(target_os = "macos") {
        return non_empty(xdg)
            .or_else(|| non_empty(home).map(|h| h.join("Library").join("Caches")));
    }
    non_empty(xdg).or_else(|| non_empty(home).map(|h| h.join(".cache")))
}

/// The user's home directory, as the platform spells it.
///
/// Windows has no `HOME`; the user's profile directory is the same thing
/// under another name.
fn home_env() -> Option<std::ffi::OsString> {
    if cfg!(windows) {
        std::env::var_os("USERPROFILE")
    } else {
        std::env::var_os("HOME")
    }
}

/// A variable that is set, not empty, and absolute: an empty variable is
/// not a directory, and neither is one that is not absolute — a relative
/// folder resolves against whatever folder the process was started in, and
/// the XDG base directory specification says such a value is invalid and is
/// to be ignored.
fn non_empty(value: Option<&OsStr>) -> Option<PathBuf> {
    value
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_override_is_honoured() {
        // Absolute on the platform the test runs on: a relative override is
        // no override, so the value must be one the rule keeps.
        let override_dir = if cfg!(windows) {
            OsStr::new("C:/somewhere/else")
        } else {
            OsStr::new("/somewhere/else")
        };
        let got = index_base_dir_from(
            Some(override_dir),
            Some(OsStr::new("/xdg/cache")),
            Some(OsStr::new("/home/tester")),
            Some(OsStr::new("C:/Users/tester/AppData/Local")),
            Path::new("/tmp"),
        );
        assert_eq!(got, PathBuf::from(override_dir));
    }

    #[test]
    fn an_empty_override_is_not_an_override() {
        // Absolute on the platform the test runs on, so the fallback the
        // empty override falls through to is one the rule keeps.
        let home = if cfg!(windows) {
            OsStr::new("C:/Users/tester")
        } else {
            OsStr::new("/home/tester")
        };
        // The override is ignored, so the platform's own rule decides.
        let expected = cache_dir_from(None, Some(home), None).expect("a cache directory");
        let got = index_base_dir_from(
            Some(OsStr::new("")),
            None,
            Some(home),
            None,
            Path::new("/tmp"),
        );
        assert_eq!(got, expected);
    }

    /// A relative override is no override: it would resolve against
    /// whatever folder the process was started in, so the cache folder
    /// decides. An absolute override still wins.
    #[test]
    fn a_relative_override_is_no_override() {
        let (home, local, absolute) = if cfg!(windows) {
            (
                OsStr::new("C:/Users/tester"),
                Some(OsStr::new("C:/Users/tester/AppData/Local")),
                OsStr::new("C:/somewhere/else"),
            )
        } else {
            (
                OsStr::new("/home/tester"),
                None,
                OsStr::new("/somewhere/else"),
            )
        };
        // A relative override falls through to the cache folder.
        let expected = cache_dir_from(None, Some(home), local).expect("a cache directory");
        let got = index_base_dir_from(
            Some(OsStr::new("relover")),
            None,
            Some(home),
            local,
            Path::new("/tmp"),
        );
        assert_eq!(got, expected, "a relative override is ignored");
        // An absolute one still wins.
        let got = index_base_dir_from(Some(absolute), None, Some(home), local, Path::new("/tmp"));
        assert_eq!(got, PathBuf::from(absolute));
    }

    #[test]
    fn the_cache_dir_is_the_platforms_own() {
        let home = OsStr::new("/home/tester");
        let local = OsStr::new("C:/Users/tester/AppData/Local");
        let got = cache_dir_from(None, Some(home), Some(local)).expect("a cache directory");
        if cfg!(windows) {
            assert_eq!(got, PathBuf::from("C:/Users/tester/AppData/Local"));
        } else if cfg!(target_os = "macos") {
            assert_eq!(got, PathBuf::from("/home/tester/Library/Caches"));
        } else {
            assert_eq!(got, PathBuf::from("/home/tester/.cache"));
        }
    }

    #[test]
    fn xdg_cache_home_wins_wherever_it_is_set() {
        let xdg = OsStr::new("/xdg/cache");
        let local = OsStr::new("C:/Users/tester/AppData/Local");
        let got = cache_dir_from(Some(xdg), None, Some(local)).expect("a cache directory");
        if cfg!(windows) {
            assert_eq!(got, PathBuf::from("C:/Users/tester/AppData/Local"));
        } else {
            assert_eq!(got, PathBuf::from("/xdg/cache"));
        }
    }

    /// A relative folder is ignored: it would resolve against whatever
    /// folder the process was started in, so the home's own cache is used.
    #[cfg(not(windows))]
    #[test]
    fn a_relative_folder_is_ignored_and_the_home_is_used() {
        let xdg = OsStr::new("relcache");
        let home = OsStr::new("/home/tester");
        let got = cache_dir_from(Some(xdg), Some(home), None).expect("a cache directory");
        if cfg!(target_os = "macos") {
            assert_eq!(got, PathBuf::from("/home/tester/Library/Caches"));
        } else {
            assert_eq!(got, PathBuf::from("/home/tester/.cache"));
        }
    }

    /// The same on Windows, where the variable is `%LOCALAPPDATA%`: a
    /// relative one is ignored and the profile's own `AppData/Local` is used.
    #[cfg(windows)]
    #[test]
    fn a_relative_folder_is_ignored_and_the_home_is_used() {
        let home = OsStr::new("C:/Users/tester");
        let local = OsStr::new("rellocal");
        let got = cache_dir_from(None, Some(home), Some(local)).expect("a cache directory");
        assert_eq!(got, PathBuf::from("C:/Users/tester/AppData/Local"));
    }

    #[test]
    fn a_machine_with_no_home_has_no_cache_dir() {
        assert!(cache_dir_from(None, None, None).is_none());
    }

    #[test]
    fn the_temp_dir_is_the_last_resort() {
        let got = index_base_dir_from(None, None, None, None, Path::new("/tmp"));
        assert_eq!(got, PathBuf::from("/tmp"));
    }

    /// The index files live in `rgy` under the base directory — the same
    /// place `crates/name-core/src/persist.rs` puts them.
    #[test]
    fn the_index_dir_is_the_base_dirs_rgy() {
        let dir = index_dir();
        assert_eq!(dir.file_name().unwrap(), INDEX_SUBDIR);
        assert_eq!(dir.parent().unwrap(), index_base_dir());
    }

    /// The resolver honours `RGY_INDEX_DIR` when it is set.
    ///
    /// The environment is read, not written: a test that sets a variable
    /// races every other test in the process, and the rules are already
    /// tested on the pure half. What this pins is that the impure half
    /// really does read the variable the user set.
    #[test]
    fn the_resolver_honours_the_index_dir_variable() {
        match std::env::var_os(INDEX_DIR_ENV) {
            Some(set) => {
                assert!(
                    index_base_dir().starts_with(&set),
                    "the override was not honoured: {:?}",
                    index_base_dir()
                );
            }
            None => {
                // Not set: the resolver falls back to the platform's cache
                // directory or to the temporary directory, and to nothing
                // else.
                let expected = cache_dir().unwrap_or_else(std::env::temp_dir);
                assert_eq!(index_base_dir(), expected);
            }
        }
    }
}
