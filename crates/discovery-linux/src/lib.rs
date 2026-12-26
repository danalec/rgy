// SPDX-License-Identifier: AGPL-3.0-only

//! Linux discovery backend: a `getdents64` bulk walk producing the same
//! DFS [`Listing`]s as every other `Source`, and a live [`Watch`]: a
//! filesystem-wide `fanotify` FID watch when the kernel allows one
//! ([`FanotifyWatch`]), and a recursive `inotify` watch otherwise
//! ([`InotifyWatch`]), whose overflow becomes `Rescan`. [`LinuxWatch`]
//! opens the one the machine allows.
//!
//! `statx` is used for metadata where it is available (mtime is what the
//! name index's `mtime:` filter reads).
//!
//! The `inotify` watch takes a courtesy share of the kernel's watch
//! limit, so a tree with more folders than that has folders the watch
//! cannot see. The watch says so ([`InotifyWatch::incomplete`]) and
//! comes back from its waits, and the daemon re-lists the tree on a
//! clock for as long as it does.
//!
//! The whole backend is `cfg(target_os = "linux")` -- on other hosts this
//! crate compiles empty and the portable `rgy_discovery::PortableSource`
//! is the Source.
//!
//! The crate is `no_std`: it asks the kernel through the calls it declares
//! itself -- the house pattern, the one `crates/discovery/src/file.rs` and
//! `crates/name-core/src/clock.rs` follow -- and keeps its paths as bytes,
//! the shape the rest of the tree speaks. Nothing here needs the standard
//! library, and nothing here brings it in.

#![no_std]

extern crate alloc;

#[cfg(target_os = "linux")]
mod fanotify;
#[cfg(target_os = "linux")]
mod walk;
#[cfg(target_os = "linux")]
mod watch;

#[cfg(target_os = "linux")]
pub use fanotify::FanotifyWatch;
#[cfg(target_os = "linux")]
pub use walk::LinuxSource;
#[cfg(target_os = "linux")]
pub use watch::InotifyWatch;

#[cfg(target_os = "linux")]
pub enum LinuxWatch {
    Fanotify(FanotifyWatch),
    Inotify(InotifyWatch),
}

#[cfg(target_os = "linux")]
impl LinuxWatch {
    /// Open `fanotify` FID watch when kernel permissions allow, falling back to `inotify`.
    pub fn new(root: &[u8]) -> Result<Self, alloc::string::String> {
        if let Ok(fan) = FanotifyWatch::new(root) {
            return Ok(Self::Fanotify(fan));
        }
        Ok(Self::Inotify(InotifyWatch::new(root)?))
    }

    /// Human-readable backend name for status diagnostics.
    pub fn backend_name(&self) -> &'static str {
        match self {
            Self::Fanotify(_) => "fanotify",
            Self::Inotify(_) => "inotify",
        }
    }

    /// Detailed startup diagnostic for `inotify` watch usage, pruning, and limits.
    pub fn watch_summary(&self) -> Option<alloc::string::String> {
        match self {
            Self::Fanotify(_) => None,
            Self::Inotify(w) => Some(w.summary()),
        }
    }
}

#[cfg(target_os = "linux")]
impl rgy_discovery::Watch for LinuxWatch {
    /// The `inotify` watch's own answer; `fanotify` marks the whole
    /// filesystem and has no budget to spend.
    fn incomplete(&self) -> bool {
        match self {
            Self::Fanotify(_) => false,
            Self::Inotify(w) => w.incomplete(),
        }
    }

    fn next_batch(&mut self) -> Result<rgy_discovery::ChangeBatch, alloc::string::String> {
        match self {
            Self::Fanotify(w) => w.next_batch(),
            Self::Inotify(w) => w.next_batch(),
        }
    }
}

// On a non-Linux host this crate compiles empty: the portable
// `rgy_discovery::PortableSource` is the Source and the Windows/macOS
// backends own their platforms.
