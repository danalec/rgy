// SPDX-License-Identifier: AGPL-3.0-only

//! DFS directory-block vocabulary (the `rgy_discovery::Source` block type).
//!
//! This module is the tree's own contract: the kinds/flags every backend
//! lists and the [`Listing`] block the name index lays out in DFS order.
//! The vocabulary is shared by every backend, but the code is written here;
//! the platform walks themselves stay in their crates (macOS
//! `getattrlistbulk`, Windows MFT, Linux `getdents64`).
//!
//! The portable walk reads the filesystem through [`crate::dir`], which
//! asks the operating system directly: the paths here are bytes, the
//! separator is `/`, and the walk needs no `std` to do its work. What the
//! `std` feature still buys is the threads the fan-out runs on -- without
//! it the same fan-out runs the same work in order on the calling thread.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::dir;
use crate::ignore::{IgnoreScope, WalkOptions};
use crate::path;

/// Sentinel for "no child listing" (an entry with no directory table).
pub const NONE: u32 = u32::MAX;

pub const KIND_FILE: u8 = 0;
pub const KIND_DIR: u8 = 1;
pub const KIND_LINK: u8 = 2;
pub const KIND_OTHER: u8 = 3;

/// Entry flag bit: hidden (UF_HIDDEN on macOS, FILE_ATTRIBUTE_HIDDEN on
/// Windows; the backends agree on the bit).
pub const FLAG_HIDDEN: u8 = 1 << 2;
/// Directory that is a mount point the scan did not descend into.
pub const FLAG_MOUNT: u8 = 1 << 3;
/// Entry flag bit: Windows Cloud Files / Virtual Files placeholder
/// (`IO_REPARSE_TAG_CLOUD*`, such as Nextcloud VFS or OneDrive).
pub const FLAG_CLOUD: u8 = 1 << 4;

/// Whether a Windows NTFS reparse tag identifies a Cloud Files placeholder
/// (`IO_REPARSE_TAG_CLOUD`..`IO_REPARSE_TAG_CLOUD_F`: `0x9000_001A` masked with
/// `IO_REPARSE_TAG_CLOUD_MASK = 0x0000_F000`).
/// Whether a Windows reparse tag identifies a cloud placeholder rather than a
/// name-surrogate link (`IO_REPARSE_TAG_CLOUD*` `0x9000_001A..0x9000_F01A`,
/// legacy OneDrive `0x8000_0021`, and ProjFS `0x9000_001C`).
pub const fn is_cloud_reparse_tag(tag: u32) -> bool {
    (tag & !0x0000_F000) == 0x9000_001A || tag == 0x8000_0021 || tag == 0x9000_001C
}

/// Whether a Windows reparse tag marks a name-surrogate reparse point
/// (`IsReparseTagNameSurrogate`: bit 29 `0x2000_0000` set, such as symlinks
/// `0xA000_000C` and junctions `0xA000_0003`) or is zero/unknown (`tag == 0`),
/// treated conservatively as a link for traversal safety.
pub const fn is_name_surrogate_reparse_tag(tag: u32) -> bool {
    (tag & 0x2000_0000) != 0 || tag == 0
}

/// Whether Windows file attributes and reparse metadata mark a cloud-backed
/// entry or placeholder: a cloud reparse tag under `FILE_ATTRIBUTE_REPARSE_POINT`
/// (`0x0000_0400`), or any of `FILE_ATTRIBUTE_OFFLINE` (`0x0000_1000`),
/// `FILE_ATTRIBUTE_RECALL_ON_OPEN` (`0x0004_0000`), or
/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` (`0x0040_0000`).
pub const fn is_cloud_windows_entry(attributes: u32, reparse_tag: u32) -> bool {
    const REPARSE_POINT: u32 = 0x0000_0400;
    const OFFLINE_OR_RECALL: u32 = 0x0000_1000 | 0x0004_0000 | 0x0040_0000;
    (attributes & REPARSE_POINT != 0 && is_cloud_reparse_tag(reparse_tag))
        || (attributes & OFFLINE_OR_RECALL != 0)
}

/// Translate Darwin BSD file flags (`st_flags` / `ATTR_CMN_FLAGS`) into
/// discovery flag bits: `UF_HIDDEN` (`0x0000_8000`) -> `FLAG_HIDDEN`, and
/// `SF_DATALESS` (`0x4000_0000`) -> `FLAG_CLOUD`.
pub const fn macos_stat_flags(st_flags: u32) -> u8 {
    const UF_HIDDEN: u32 = 0x0000_8000;
    const SF_DATALESS: u32 = 0x4000_0000;
    let mut flags = 0u8;
    if st_flags & UF_HIDDEN != 0 {
        flags |= FLAG_HIDDEN;
    }
    if st_flags & SF_DATALESS != 0 {
        flags |= FLAG_CLOUD;
    }
    flags
}

/// One directory's entries as listed by a backend, names packed in one
/// buffer. Listing id 0 is the scan root.
#[derive(Clone, Copy)]
pub struct RawEnt {
    pub name_off: u32,
    pub name_len: u16,
    /// kind in the low 2 bits, FLAG_* above.
    pub kind: u8,
    pub size: u64,
    pub mtime: u32,
    /// Temp id of the listing for this directory, or [`NONE`].
    pub child: u32,
}

/// A DFS directory block: one directory's [`RawEnt`]s and packed names.
pub struct Listing {
    pub id: u32,
    pub names: Vec<u8>,
    pub ents: Vec<RawEnt>,
}

/// Folders a scan must not open (macOS Full-Disk-Access gated folders set
/// this; the portable walk honours it the same way).
///
/// The cell is `rgy-par`'s, so it exists in a `no_std` build too: the
/// platform backends read it from their own walks, and a backend that
/// could not ask would have to keep its own copy.
pub static SKIP: rgy_par::sync::OnceCell<Vec<Vec<u8>>> = rgy_par::sync::OnceCell::new();

/// Whether `path` is inside a folder a scan must not open.
pub fn blocked(path: &[u8]) -> bool {
    SKIP.get().is_some_and(|v| {
        v.iter()
            .any(|s| path.starts_with(s) && (path.len() == s.len() || path[s.len()] == b'/'))
    })
}

/// The entries of one folder, as the block stream carries them.
///
/// The reading is [`crate::dir`]'s, and its contract is the walk's: the
/// names are the platform's own bytes, `.` and `..` are not in the list,
/// an entry whose metadata cannot be read is left out, a link is a link
/// and not the thing it points at, and the order is the platform's.
///
/// The kind is the kind in the low two bits and the flags above them,
/// which is what [`RawEnt`] says.
/// Whether a Linux filesystem type from `/proc/self/mountinfo` is a remote,
/// network, or cloud-FUSE filesystem (explicitly excluding `9p` and `fuseblk`,
/// as well as local desktop portal/overlay/image FUSE types).
pub fn is_remote_or_cloud_fstype(fstype: &[u8]) -> bool {
    if matches!(
        fstype,
        b"9p"
            | b"fuseblk"
            | b"fuse.portal"
            | b"fuse.fuse-overlayfs"
            | b"fuse.squashfuse"
            | b"fuse.appimage"
    ) {
        return false;
    }
    matches!(
        fstype,
        b"cifs"
            | b"smb3"
            | b"smbfs"
            | b"nfs"
            | b"nfs4"
            | b"davfs"
            | b"davfs2"
            | b"sshfs"
            | b"ceph"
            | b"glusterfs"
            | b"afpfs"
            | b"afs"
            | b"rclone"
            | b"fuse"
    ) || fstype.starts_with(b"fuse.")
}

/// Whether a Linux filesystem type from `/proc/self/mountinfo` is known to
/// suffer high per-syscall latency or cross-VM/network round-trips (including
/// WSL2's `9p` / `drvfs`, VM shared folders `virtiofs` / `vboxsf` / `vmhgfs`,
/// and all remote/cloud filesystems matched by [`is_remote_or_cloud_fstype`]).
pub fn is_slow_or_remote_fstype(fstype: &[u8]) -> bool {
    matches!(
        fstype,
        b"9p" | b"drvfs" | b"virtiofs" | b"vboxsf" | b"vmhgfs"
    ) || is_remote_or_cloud_fstype(fstype)
}

/// Parse `/proc/self/mountinfo` bytes and return the filesystem type of the
/// deepest mount point containing `path`.
pub fn parse_linux_mount_fstype<'a>(mountinfo: &'a [u8], path: &[u8]) -> Option<&'a [u8]> {
    let target = trim_trailing_slash(path);
    let mut best_len: usize = 0;
    let mut best_fs: Option<&'a [u8]> = None;
    for raw_line in mountinfo.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
        let Some(&raw_mp) = fields.get(4) else {
            continue;
        };
        let Some(sep) = fields.iter().position(|&f| f == b"-") else {
            continue;
        };
        let Some(&fstype) = fields.get(sep + 1) else {
            continue;
        };
        let mp = unescape_mount_path(raw_mp);
        if mp.is_empty() {
            continue;
        }
        let mp_trimmed = trim_trailing_slash(&mp);
        let matches = if mp_trimmed == b"/" {
            target.starts_with(b"/")
        } else {
            target == mp_trimmed
                || (target.len() > mp_trimmed.len()
                    && target.starts_with(mp_trimmed)
                    && target[mp_trimmed.len()] == b'/')
        };
        if matches && mp_trimmed.len() >= best_len {
            best_len = mp_trimmed.len();
            best_fs = Some(fstype);
        }
    }
    best_fs
}

/// Return the Linux mount filesystem type name (e.g. `"9p"`, `"nfs4"`,
/// `"cifs"`) when `path` resides on a slow/remote filesystem, or `None` on
/// fast local filesystems and non-Linux/no_std targets.
#[cfg(all(target_os = "linux", feature = "std"))]
pub fn detect_slow_fs(path: &[u8]) -> Option<alloc::string::String> {
    extern crate std;
    let bytes = std::fs::read("/proc/self/mountinfo").ok()?;
    let fstype = parse_linux_mount_fstype(&bytes, path)?;
    if is_slow_or_remote_fstype(fstype) {
        Some(alloc::string::String::from_utf8_lossy(fstype).into_owned())
    } else {
        None
    }
}

/// Return the slow/remote filesystem type name when detectable on this target.
#[cfg(not(all(target_os = "linux", feature = "std")))]
pub fn detect_slow_fs(_path: &[u8]) -> Option<alloc::string::String> {
    None
}

fn unescape_mount_path(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\'
            && i + 3 < raw.len()
            && raw[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b))
        {
            let v = ((raw[i + 1] - b'0') << 6) | ((raw[i + 2] - b'0') << 3) | (raw[i + 3] - b'0');
            out.push(v);
            i += 4;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    if out.len() > 1 && out.ends_with(b"/") {
        out.pop();
    }
    out
}

/// Parse `/proc/self/mountinfo` bytes and return deduplicated mount-point
/// paths whose filesystem type matches [`is_remote_or_cloud_fstype`].
pub fn parse_linux_remote_mounts(mountinfo: &[u8]) -> Vec<Vec<u8>> {
    let mut mounts: Vec<Vec<u8>> = Vec::new();
    for raw_line in mountinfo.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
        let Some(&raw_mp) = fields.get(4) else {
            continue;
        };
        let Some(sep) = fields.iter().position(|&f| f == b"-") else {
            continue;
        };
        let Some(&fstype) = fields.get(sep + 1) else {
            continue;
        };
        if !is_remote_or_cloud_fstype(fstype) {
            continue;
        }
        let mp = unescape_mount_path(raw_mp);
        if !mp.is_empty() && !mounts.contains(&mp) {
            mounts.push(mp);
        }
    }
    mounts
}

fn trim_trailing_slash(path: &[u8]) -> &[u8] {
    if path.len() > 1 && path.ends_with(b"/") {
        &path[..path.len() - 1]
    } else {
        path
    }
}

#[cfg_attr(not(all(target_os = "linux", feature = "std")), allow(dead_code))]
fn filter_strict_descendant_mounts(mounts: Vec<Vec<u8>>, root: &[u8]) -> Vec<Vec<u8>> {
    let root = trim_trailing_slash(root);
    mounts
        .into_iter()
        .filter(|m| {
            let m = trim_trailing_slash(m);
            if m == root {
                return false;
            }
            if root == b"/" {
                m.starts_with(b"/") && m.len() > 1
            } else {
                m.len() > root.len() + 1 && m.starts_with(root) && m[root.len()] == b'/'
            }
        })
        .collect()
}

#[cfg(all(target_os = "linux", feature = "std"))]
fn linux_remote_mounts_under(root: &[u8]) -> Vec<Vec<u8>> {
    extern crate std;
    let Ok(bytes) = std::fs::read("/proc/self/mountinfo") else {
        return Vec::new();
    };
    filter_strict_descendant_mounts(parse_linux_remote_mounts(&bytes), root)
}

#[cfg(not(all(target_os = "linux", feature = "std")))]
fn linux_remote_mounts_under(_root: &[u8]) -> Vec<Vec<u8>> {
    Vec::new()
}

fn is_remote_mount_dir(remote_mounts: &[Vec<u8>], dir_path: &[u8], name: &[u8]) -> bool {
    if remote_mounts.is_empty() {
        return false;
    }
    let full = path::join(dir_path, name);
    let full_trimmed = trim_trailing_slash(&full);
    remote_mounts
        .iter()
        .any(|m| trim_trailing_slash(m) == full_trimmed)
}

type FilteredDir = (Listing, Option<Arc<IgnoreScope>>);

fn list_dir_filtered(
    dir_path: &[u8],
    rel_dir: &[u8],
    options: &WalkOptions,
    parent_scope: Option<&Arc<IgnoreScope>>,
    remote_mounts: &[Vec<u8>],
    cancel: &Cancel,
) -> Result<Option<FilteredDir>, Cancelled> {
    let Some(list) = dir::list_dir_cancellable(dir_path, cancel)? else {
        return Ok(None);
    };
    if !options.is_active() && remote_mounts.is_empty() {
        let mut names = Vec::with_capacity(list.names.len() * 16);
        let mut ents = Vec::with_capacity(list.stats.len());
        for (idx, (name, stat)) in list.names.iter().zip(list.stats.iter()).enumerate() {
            if idx & 0x3F == 0 && cancel.is_cancelled() {
                return Err(Cancelled);
            }
            let name_off = names.len() as u32;
            names.extend_from_slice(name);
            ents.push(RawEnt {
                name_off,
                name_len: name.len().min(u16::MAX as usize) as u16,
                kind: stat.kind | stat.flags,
                size: stat.size,
                mtime: stat.mtime,
                child: NONE,
            });
        }
        return Ok(Some((Listing { id: 0, names, ents }, None)));
    }

    let mut scope = parent_scope.cloned();
    if options.gitignore && list.names.iter().any(|n| n == b".gitignore") {
        let ig_path = path::join(dir_path, b".gitignore");
        if let Some(bytes) = crate::file::read_file(&ig_path) {
            scope = Some(IgnoreScope::child(rel_dir.to_vec(), &bytes, scope));
        }
    }
    if options.rgyignore && list.names.iter().any(|n| n == b".rgyignore") {
        let ig_path = path::join(dir_path, b".rgyignore");
        if let Some(bytes) = crate::file::read_file(&ig_path) {
            scope = Some(IgnoreScope::child(rel_dir.to_vec(), &bytes, scope));
        }
    }

    let mut names = Vec::with_capacity(list.names.len() * 16);
    let mut ents = Vec::with_capacity(list.stats.len());
    let mut entry_rel = Vec::new();
    for (idx, (name, stat)) in list.names.iter().zip(list.stats.iter()).enumerate() {
        if idx & 0x3F == 0 && cancel.is_cancelled() {
            return Err(Cancelled);
        }
        if options.no_symlinks && stat.kind & 3 == KIND_LINK {
            continue;
        }
        let is_dir = stat.kind & 3 == KIND_DIR;
        if is_dir && options.profile.excludes_dir(name) {
            continue;
        }
        if !is_dir && options.profile.excludes_file(name) {
            continue;
        }
        if let Some(ref active) = scope {
            entry_rel.clear();
            if rel_dir.is_empty() {
                entry_rel.extend_from_slice(name);
            } else {
                entry_rel.extend_from_slice(rel_dir);
                if !entry_rel.ends_with(b"/") {
                    entry_rel.push(b'/');
                }
                entry_rel.extend_from_slice(name);
            }
            if active.is_ignored(&entry_rel, is_dir) {
                continue;
            }
        }
        let mut kind = stat.kind | stat.flags;
        if is_dir && is_remote_mount_dir(remote_mounts, dir_path, name) {
            kind |= FLAG_CLOUD | FLAG_MOUNT;
        }
        let name_off = names.len() as u32;
        names.extend_from_slice(name);
        ents.push(RawEnt {
            name_off,
            name_len: name.len().min(u16::MAX as usize) as u16,
            kind,
            size: stat.size,
            mtime: stat.mtime,
            child: NONE,
        });
    }
    Ok(Some((Listing { id: 0, names, ents }, scope)))
}

fn list_dir(dir_path: &[u8]) -> Option<Listing> {
    list_dir_filtered(
        dir_path,
        &[],
        &WalkOptions::default(),
        None,
        &[],
        &Cancel::new(),
    )
    .ok()
    .flatten()
    .map(|(l, _)| l)
}

/// A cooperative stop for a scan in flight, shared with whatever asked for
/// it (`interrupt::cancel_on_interrupt` hands out the one Ctrl-C trips).
///
/// The walk polls the token once per directory, and once per level in the
/// parallel path, so how long a cancel takes to land is bounded by one
/// directory read — long enough to be free, short enough to feel immediate.
///
/// Two tokens are equal when they share a flag, which is what makes "the
/// handler tripped the token the walk is holding" a testable statement
/// rather than a comment.
#[derive(Clone)]
pub struct Cancel(Flag);

#[derive(Clone)]
enum Flag {
    /// The caller's own flag, for a caller that trips it itself.
    Own(Arc<AtomicBool>),
    /// The process-wide flag a signal handler writes to. Read directly, with
    /// no lock and no lazy init: a handler runs on whatever stack the
    /// interrupt landed on, and re-entering an initializer there is how you
    /// deadlock a signal handler.
    Global(&'static AtomicBool),
}

impl Default for Cancel {
    fn default() -> Self {
        Self(Flag::Own(Arc::new(AtomicBool::new(false))))
    }
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the scan to stop. Only a relaxed store on an atomic, which is
    /// what a signal handler is allowed to do.
    pub fn trip(&self) {
        match &self.0 {
            Flag::Own(f) => f.store(true, Ordering::Relaxed),
            Flag::Global(f) => f.store(true, Ordering::Relaxed),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        match &self.0 {
            Flag::Own(f) => f.load(Ordering::Relaxed),
            Flag::Global(f) => f.load(Ordering::Relaxed),
        }
    }

    /// A token tripped by this process's Ctrl-C handler.
    pub(crate) fn on_global(flag: &'static AtomicBool) -> Self {
        Self(Flag::Global(flag))
    }
}

impl core::fmt::Debug for Cancel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Cancel")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl PartialEq for Cancel {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Flag::Own(a), Flag::Own(b)) => Arc::ptr_eq(a, b),
            (Flag::Global(a), Flag::Global(b)) => core::ptr::eq(*a, *b),
            // Only the two kinds can meet, and a token of one kind never
            // equals one of the other.
            _ => false,
        }
    }
}

/// The scan stopped before it finished.
///
/// A distinct error rather than a shorter `Vec`: a scan cut short is a tree
/// missing whole subtrees, and a caller that cannot tell that apart from a
/// small tree would write an index that answers every query wrongly. Nothing
/// partial is ever returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl core::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("scan cancelled")
    }
}

impl core::error::Error for Cancelled {}

/// How far a scan has got. Handed to the progress callback once per
/// directory (per level, in the parallel path), which is often enough that
/// the callback should throttle its own output rather than rely on us to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    /// Directories listed so far.
    pub dirs: u64,
    /// Entries seen in them.
    pub entries: u64,
}

/// The walk's stack entry: the folder's bytes, and the parent slot
/// (listing index, entry index) whose `child` takes this listing's id.
type Frame = (
    Vec<u8>,
    Vec<u8>,
    Option<Arc<IgnoreScope>>,
    Option<(usize, usize)>,
);

fn join_rel(rel_dir: &[u8], name: &[u8]) -> Vec<u8> {
    if rel_dir.is_empty() {
        name.to_vec()
    } else {
        path::join(rel_dir, name)
    }
}

/// Portable whole-tree scan: one [`Listing`] per directory, DFS pre-order,
/// listing 0 = `root`. This is the `rgy_discovery::Source` block stream — the
/// macOS getattrlistbulk fast path lives in `discovery-macos` and returns
/// the same blocks.
///
/// `threads` > 1 fans the directory reads out across a pool of that width;
/// the resulting block stream is identical to [`scan_sequential`] either way
/// (a differential test pins that). `threads` of 0 or 1 runs inline.
///
/// Within one listing, entry order is whatever the platform's directory
/// read returned, so it
/// is not stable across machines — that is fine, because `Index::build`
/// sorts every listing's entries by name before laying out the index (and
/// `Index::lookup` binary-searches that sorted order). What the index does
/// depend on is the *listing* order, which is DFS pre-order in both paths.
pub fn scan(root: &[u8], threads: usize) -> Vec<Listing> {
    // A token nobody can trip cannot cancel anything.
    scan_with(root, threads, &Cancel::new(), &|_| {})
        .expect("a fresh cancel token is never tripped")
}

/// [`scan`], with a cancel token and a progress callback.
///
/// `on_progress` is called after each level (parallel path) or each
/// directory (sequential path), with the running totals.
pub fn scan_with(
    root: &[u8],
    threads: usize,
    cancel: &Cancel,
    // `Sync` because the parallel path hands it to the pool.
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Vec<Listing>, Cancelled> {
    scan_with_options(root, threads, &WalkOptions::default(), cancel, on_progress)
}

/// [`scan_with`], applying optional `.gitignore` and [`crate::ignore::ExclusionProfile`] filters.
pub fn scan_with_options(
    root: &[u8],
    threads: usize,
    options: &WalkOptions,
    cancel: &Cancel,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Vec<Listing>, Cancelled> {
    if threads > 1 {
        return walk_parallel(root, threads, options, cancel, on_progress);
    }
    scan_sequential_with_options(root, options, cancel, on_progress)
}

/// The reference walk: strictly sequential, one folder at a time.
///
/// Kept public and unoptimised on purpose — it is the correctness oracle
/// that [`walk_parallel`] is tested against.
pub fn scan_sequential(root: &[u8]) -> Vec<Listing> {
    scan_sequential_with(root, &Cancel::new(), &|_| {})
        .expect("a fresh cancel token is never tripped")
}

/// [`scan_sequential`], with a cancel token and a progress callback.
pub fn scan_sequential_with(
    root: &[u8],
    cancel: &Cancel,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Vec<Listing>, Cancelled> {
    scan_sequential_with_options(root, &WalkOptions::default(), cancel, on_progress)
}

fn scan_sequential_with_options(
    root: &[u8],
    options: &WalkOptions,
    cancel: &Cancel,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Vec<Listing>, Cancelled> {
    let remote_mounts = linux_remote_mounts_under(root);
    scan_sequential_with_mounts_and_options(root, options, &remote_mounts, cancel, on_progress)
}

fn scan_sequential_with_mounts_and_options(
    root: &[u8],
    options: &WalkOptions,
    remote_mounts: &[Vec<u8>],
    cancel: &Cancel,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Vec<Listing>, Cancelled> {
    let mut out: Vec<Listing> = Vec::new();
    let mut next_id = 1u32;
    let mut seen = 0u64;
    // (path, rel_path, scope, parent_slot in out where the child id goes)
    let mut stack: Vec<Frame> =
        alloc::vec![(root.to_vec(), Vec::new(), options.root_ignore_scope(), None)];
    while let Some((dir, rel, scope, fix)) = stack.pop() {
        if cancel.is_cancelled() {
            return Err(Cancelled);
        }
        if blocked(&dir) {
            continue;
        }
        let Some((mut listing, next_scope)) =
            list_dir_filtered(&dir, &rel, options, scope.as_ref(), remote_mounts, cancel)?
        else {
            continue;
        };
        let id = if fix.is_none() { 0 } else { next_id };
        if fix.is_some() {
            next_id += 1;
        }
        listing.id = id;
        if let Some((li, ei)) = fix {
            out[li].ents[ei].child = id;
        }
        // Collect subdirectories before pushing so the walk stays DFS.
        let mut kids = Vec::new();
        for (ei, ent) in listing.ents.iter().enumerate() {
            if ent.kind & 3 == KIND_DIR && !(options.skip_remote_fs && ent.kind & FLAG_MOUNT != 0) {
                let name = &listing.names
                    [ent.name_off as usize..(ent.name_off as usize + ent.name_len as usize)];
                kids.push((path::join(&dir, name), join_rel(&rel, name), ei));
            }
        }
        let li = out.len();
        seen += listing.ents.len() as u64;
        out.push(listing);
        for (p, r, ei) in kids.into_iter().rev() {
            stack.push((p, r, next_scope.clone(), Some((li, ei))));
        }
        on_progress(Progress {
            dirs: out.len() as u64,
            entries: seen,
        });
    }
    Ok(out)
}

/// Directories buffered per worker before flushing intra-level progress in
/// [`walk_parallel`]. Keeps the hot path lock-free on small directories while
/// still reporting continuously on wide levels (hundreds of thousands of dirs).
const PROGRESS_BATCH_DIRS: u64 = 64;

/// Entries buffered per worker before flushing intra-level progress in
/// [`walk_parallel`], so a single huge directory reports immediately.
const PROGRESS_BATCH_ENTRIES: u64 = 1024;

/// Maximum wall-clock silence inside a single BFS level before a worker flushes
/// its local progress tally (when `std` provides a monotonic clock).
#[cfg(feature = "std")]
const PROGRESS_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// Per-worker scratch for intra-level progress flushing in [`walk_parallel`].
struct WorkerProgress {
    dirs: u64,
    entries: u64,
    #[cfg(feature = "std")]
    last_flush: std::time::Instant,
}

impl WorkerProgress {
    fn new() -> Self {
        Self {
            dirs: 0,
            entries: 0,
            #[cfg(feature = "std")]
            last_flush: std::time::Instant::now(),
        }
    }

    fn should_flush(&self) -> bool {
        let by_count = self.dirs >= PROGRESS_BATCH_DIRS || self.entries >= PROGRESS_BATCH_ENTRIES;
        #[cfg(feature = "std")]
        {
            by_count || (self.dirs > 0 && self.last_flush.elapsed() >= PROGRESS_TICK)
        }
        #[cfg(not(feature = "std"))]
        {
            by_count
        }
    }

    fn reset(&mut self) {
        self.dirs = 0;
        self.entries = 0;
        #[cfg(feature = "std")]
        {
            self.last_flush = std::time::Instant::now();
        }
    }
}

/// The same walk with the directory reads fanned out across the pool.
///
/// Listing a directory is I/O-bound and the next frontier depends on the
/// current one's result, so this expands breadth-first (one parallel batch
/// per directory depth) and only then renumbers into DFS pre-order. The
/// output is byte-identical to [`scan_sequential`].
///
/// The pool is `rgy-par`'s, at the width the caller asked for: the walk
/// has its own width, and it is not the query's. Without the `std` feature
/// there are no threads to run it on, and the same fan-out runs the same
/// work in order on the calling thread.
fn walk_parallel(
    root: &[u8],
    threads: usize,
    options: &WalkOptions,
    cancel: &Cancel,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Vec<Listing>, Cancelled> {
    let remote_mounts = linux_remote_mounts_under(root);
    walk_parallel_with_mounts(root, threads, options, &remote_mounts, cancel, on_progress)
}

fn walk_parallel_with_mounts(
    root: &[u8],
    threads: usize,
    options: &WalkOptions,
    remote_mounts: &[Vec<u8>],
    cancel: &Cancel,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Vec<Listing>, Cancelled> {
    walk_parallel_seeded(
        root,
        Vec::new(),
        options.root_ignore_scope(),
        threads,
        options,
        remote_mounts,
        cancel,
        on_progress,
    )
}

#[allow(clippy::too_many_arguments)]
fn walk_parallel_seeded(
    root: &[u8],
    root_rel: Vec<u8>,
    root_scope: Option<Arc<IgnoreScope>>,
    threads: usize,
    options: &WalkOptions,
    remote_mounts: &[Vec<u8>],
    cancel: &Cancel,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Vec<Listing>, Cancelled> {
    /// A discovered directory before DFS numbering.
    struct Node {
        listing: Listing,
        /// `(parent node index, entry index inside the parent's listing)`.
        parent: Option<(usize, usize)>,
        /// Subdirectory node indices, in listing order.
        children: Vec<usize>,
    }

    let mut nodes: Vec<Node> = Vec::new();
    let mut seen = 0u64;
    // (path, rel_path, scope, parent node, entry index in the parent's listing)
    let mut pending: Vec<Frame> = alloc::vec![(root.to_vec(), root_rel, root_scope, None)];

    while !pending.is_empty() {
        if cancel.is_cancelled() {
            return Err(Cancelled);
        }
        let base_dirs = nodes.len() as u64;
        let base_entries = seen;
        // Serializes intra-level progress flushes so `on_progress` always
        // observes strictly non-decreasing `(dirs, entries)` even across
        // concurrent workers.
        let progress_gate = rgy_par::sync::Mutex::new((0u64, 0u64));

        // The workers take the indices off a shared counter, one at a time:
        // a directory with a hundred thousand entries does not hold the
        // others up the way a fixed split would.
        let listings: Vec<Option<(Listing, Option<Arc<IgnoreScope>>)>> =
            rgy_par::each_index_at(threads, pending.len(), WorkerProgress::new, |wp, i| {
                if cancel.is_cancelled() {
                    return None;
                }
                let (dir, rel, scope, _) = &pending[i];
                let listing = if blocked(dir) {
                    None
                } else {
                    match list_dir_filtered(
                        dir,
                        rel,
                        options,
                        scope.as_ref(),
                        remote_mounts,
                        cancel,
                    ) {
                        Ok(item) => item,
                        Err(Cancelled) => return None,
                    }
                };
                if let Some((ref l, _)) = listing {
                    wp.dirs += 1;
                    wp.entries += l.ents.len() as u64;
                    if wp.should_flush()
                        && let Ok(mut g) = progress_gate.lock()
                    {
                        g.0 += wp.dirs;
                        g.1 += wp.entries;
                        let p = Progress {
                            dirs: base_dirs + g.0,
                            entries: base_entries + g.1,
                        };
                        wp.reset();
                        on_progress(p);
                    }
                }
                listing
            });
        if cancel.is_cancelled() {
            return Err(Cancelled);
        }

        let mut next = Vec::new();
        for ((dir, rel, _, parent), mut item) in pending.iter().zip(listings) {
            // A blocked or unreadable directory yields no block at all, so the
            // parent's `child` link stays NONE — same as the sequential walk.
            let Some((listing, next_scope)) = item.take() else {
                continue;
            };
            let node = nodes.len();
            if let Some((p, _)) = *parent {
                nodes[p].children.push(node);
            }
            // Subdirectories in listing order, so the DFS below reaches them
            // in the same order the sequential walk pops them off its stack.
            for (ei, ent) in listing.ents.iter().enumerate() {
                if ent.kind & 3 == KIND_DIR
                    && !(options.skip_remote_fs && ent.kind & FLAG_MOUNT != 0)
                {
                    let name = &listing.names
                        [ent.name_off as usize..(ent.name_off as usize + ent.name_len as usize)];
                    next.push((
                        path::join(dir, name),
                        join_rel(rel, name),
                        next_scope.clone(),
                        Some((node, ei)),
                    ));
                }
            }
            seen += listing.ents.len() as u64;
            nodes.push(Node {
                listing,
                parent: *parent,
                children: Vec::new(),
            });
        }
        pending = next;
        on_progress(Progress {
            dirs: nodes.len() as u64,
            entries: seen,
        });
    }

    if nodes.is_empty() {
        return Ok(Vec::new());
    }

    // DFS pre-order over the discovered tree. Iterative: a deep tree must
    // not turn into deep Rust recursion.
    let mut order: Vec<usize> = alloc::vec![0];
    order.reserve(nodes.len());
    let mut cursor: Vec<(usize, usize)> = alloc::vec![(0, 0)];
    while let Some(&(node, seen)) = cursor.last() {
        if seen < nodes[node].children.len() {
            let kid = nodes[node].children[seen];
            cursor.last_mut().expect("cursor non-empty").1 += 1;
            order.push(kid);
            cursor.push((kid, 0));
        } else {
            cursor.pop();
        }
    }

    // Stamp ids and resolve every `child` link to its DFS id.
    for (id, &node) in order.iter().enumerate() {
        let id = id as u32;
        nodes[node].listing.id = id;
        if let Some((parent, ei)) = nodes[node].parent {
            nodes[parent].listing.ents[ei].child = id;
        }
    }

    let mut out: Vec<Listing> = Vec::with_capacity(order.len());
    for &node in &order {
        out.push(core::mem::replace(
            &mut nodes[node].listing,
            Listing {
                id: 0,
                names: Vec::new(),
                ents: Vec::new(),
            },
        ));
    }
    Ok(out)
}

/// List a single directory (no recursion). Subdirectories come back with
/// `child == NONE`. Used by the live updater.
pub fn list_one(path: &[u8]) -> Option<Listing> {
    list_dir(path)
}

/// List a single directory applying `options` and a root-anchored `parent_scope`
/// at relative path `rel_dir` (no leading slash).
pub fn list_one_with_scope(
    dir_path: &[u8],
    rel_dir: &[u8],
    options: &WalkOptions,
    parent_scope: Option<&Arc<IgnoreScope>>,
) -> Option<Listing> {
    list_dir_filtered(
        dir_path,
        rel_dir,
        options,
        parent_scope,
        &[],
        &Cancel::new(),
    )
    .ok()
    .flatten()
    .map(|(l, _)| l)
}

/// Scan a subtree rooted at `dir` (whose path relative to the index root is
/// `rel_dir`), keeping `parent_scope` anchored at the index root.
pub fn scan_subtree_with_options(
    dir: &[u8],
    rel_dir: &[u8],
    threads: usize,
    options: &WalkOptions,
    parent_scope: Option<&Arc<IgnoreScope>>,
) -> Vec<Listing> {
    let remote_mounts = linux_remote_mounts_under(dir);
    let cancel = Cancel::new();
    walk_parallel_seeded(
        dir,
        rel_dir.to_vec(),
        parent_scope.cloned(),
        threads.max(1),
        options,
        &remote_mounts,
        &cancel,
        &|_| {},
    )
    .expect("a fresh cancel token is never tripped")
}

#[cfg(all(test, feature = "std"))]
mod tests {
    extern crate std;

    use super::*;
    use alloc::format;
    use alloc::string::{String, ToString};
    use std::collections::BTreeMap;

    /// A tree with the shapes that break naive parallel walks: nesting,
    /// empty directories, a deep chain, and a non-ASCII name.
    fn fixture(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rgy-walk-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b/c")).expect("fixture dirs");
        std::fs::create_dir_all(dir.join("a/empty")).expect("fixture dirs");
        std::fs::create_dir_all(dir.join("zeta")).expect("fixture dirs");
        std::fs::create_dir_all(dir.join("a/b/c/deep/deeper")).expect("fixture dirs");
        for f in [
            "top.txt",
            "a/one.txt",
            "a/b/two.rs",
            "a/b/c/three.md",
            "zeta/four.json",
        ] {
            std::fs::write(dir.join(f), b"x").expect("fixture file");
        }
        std::fs::write(dir.join("a/acentua\u{e7}ao.txt"), b"y").expect("fixture file");
        dir
    }

    fn name_of(l: &Listing, e: &RawEnt) -> String {
        let start = e.name_off as usize;
        let end = start + e.name_len as usize;
        String::from_utf8_lossy(&l.names[start..end]).into_owned()
    }

    /// A directory's rows: `(name, kind, size, mtime, child directory path)`.
    type Rows = BTreeMap<String, Vec<(String, u8, u64, u32, Option<String>)>>;

    /// Reshape a block stream into `directory path -> rows`, so the
    /// comparison does not depend on the order the platform's directory
    /// read happened to
    /// return entries in (which is not stable, and `Index::build` sorts it
    /// away anyway).
    fn normalize(ls: &[Listing]) -> Rows {
        let mut paths: Vec<Option<String>> = alloc::vec![None; ls.len()];
        if ls.is_empty() {
            return BTreeMap::new();
        }
        paths[0] = Some(String::new());
        // DFS pre-order gives every listing a lower id than its children, so
        // one forward pass resolves every path.
        for id in 0..ls.len() {
            let Some(base) = paths[id].clone() else {
                continue;
            };
            for ent in &ls[id].ents {
                let child = ent.child as usize;
                if ent.child == NONE || child >= ls.len() {
                    continue;
                }
                paths[child] = Some(format!("{base}/{}", name_of(&ls[id], ent)));
            }
        }
        ls.iter()
            .enumerate()
            .map(|(id, l)| {
                let base = paths[id].clone().unwrap_or_default();
                let rows = l
                    .ents
                    .iter()
                    .map(|e| {
                        (
                            name_of(l, e),
                            e.kind,
                            e.size,
                            e.mtime,
                            if e.child == NONE {
                                None
                            } else {
                                paths.get(e.child as usize).cloned().flatten()
                            },
                        )
                    })
                    .collect();
                (base, rows)
            })
            .collect()
    }

    /// The tree, read until two reads in a row agree.
    ///
    /// A directory's timestamp lives in two records on NTFS: the one the
    /// directory keeps about itself, and the one its parent keeps about
    /// it. The parent's copy is refreshed a moment later -- a file's is
    /// not, because a file's timestamp changes when the file is written
    /// and the parent's entry changes with it -- and the tree truncates
    /// both to seconds. A read that lands on the wrong side of a second
    /// boundary therefore sees a different answer than the read before
    /// it, for a tree that did not change at all.
    ///
    /// Two reads of a tree that has stopped changing must agree. This is
    /// the tree that has stopped changing: the comparison that follows is
    /// about the walk, not about the platform's bookkeeping.
    fn settled(root: &[u8]) -> Rows {
        let mut last = normalize(&scan_sequential(root));
        for _ in 0..50 {
            let now = normalize(&scan_sequential(root));
            if now == last {
                return last;
            }
            last = now;
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        last
    }

    #[test]
    fn parallel_walk_matches_sequential_oracle() {
        let dir = fixture("diff");
        let root = dir.to_string_lossy().as_bytes().to_vec();
        let want = settled(&root);
        assert!(!want.is_empty(), "fixture produced no blocks");
        for threads in [2usize, 4, 8] {
            let got = normalize(&scan(&root, threads));
            assert_eq!(
                want, got,
                "parallel walk with threads={threads} diverged from the sequential oracle"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_and_one_thread_take_the_inline_path() {
        let dir = fixture("inline");
        let root = dir.to_string_lossy().as_bytes().to_vec();
        let want = settled(&root);
        for threads in [0usize, 1] {
            assert_eq!(want, normalize(&scan(&root, threads)));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_root_yields_no_blocks() {
        let root = std::env::temp_dir().join("rgy-walk-absent-dir-zzz");
        let root = root.to_string_lossy().into_owned();
        let root = root.as_bytes();
        assert!(scan_sequential(root).is_empty());
        assert!(scan(root, 4).is_empty());
    }

    /// A cancelled scan must yield `Err(Cancelled)` and no blocks, in both
    /// paths. The reason this is a distinct error rather than a shorter
    /// `Vec`: a cut-short scan is a tree missing whole subtrees, and a
    /// caller that cannot tell that from a small tree writes an index that
    /// answers every query wrongly. Returning a partial listing would be
    /// exactly that mistake.
    #[test]
    fn a_cancelled_scan_returns_the_error_and_no_blocks() {
        let dir = fixture("cancel");
        let root = dir.to_string_lossy().as_bytes().to_vec();
        for threads in [1usize, 4] {
            let cancel = Cancel::new();
            cancel.trip();
            let blocked = |r: Result<Vec<Listing>, Cancelled>| match r {
                Err(Cancelled) => "cancelled".to_string(),
                Ok(ls) => format!("{} blocks for a scan cancelled before it started", ls.len()),
            };
            assert_eq!(
                "cancelled",
                blocked(scan_with(&root, threads, &cancel, &|_| {})),
                "threads={threads} did not refuse a pre-cancelled scan"
            );
            assert_eq!(
                "cancelled",
                blocked(scan_sequential_with(&root, &cancel, &|_| {})),
                "the sequential oracle must refuse a cancelled scan too"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The scan a caller can cancel is the same scan it would have got, and
    /// the progress it reports is a real count of the tree — not a guess, and
    /// not a constant. Progress counts directory blocks listed so far and
    /// the entries in them, so the final call must account for the whole
    /// fixture and the counts must never go backwards.
    #[test]
    fn progress_counts_the_tree_and_grows() {
        let dir = fixture("progress");
        let root = dir.to_string_lossy().as_bytes().to_vec();
        let cancel = Cancel::new();
        for threads in [1usize, 4] {
            // The callback is `Fn` + `Sync` (the parallel path hands it to the
            // pool), so the tally behind it needs interior mutability.
            let seen = std::sync::Mutex::new(Vec::new());
            let blocks = scan_with(&root, threads, &cancel, &|p| {
                seen.lock().expect("progress tally").push(p)
            })
            .expect("not cancelled");
            let seen = seen.into_inner().expect("progress tally");
            let last = *seen
                .last()
                .expect("a scan that listed nothing reported no progress");
            assert_eq!(
                (last.dirs as usize, last.entries as usize),
                (
                    blocks.len(),
                    blocks.iter().map(|b| b.ents.len()).sum::<usize>()
                ),
                "threads={threads}: the final progress line does not match the blocks returned"
            );
            assert!(
                seen.windows(2)
                    .all(|w| w[1].dirs >= w[0].dirs && w[1].entries >= w[0].entries),
                "threads={threads}: progress went backwards: {seen:?}"
            );
            // The untripped token must be the one thing that made a
            // difference: the same walk, uncancelled, is complete.
            assert!(!cancel.is_cancelled());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A wide single BFS level (hundreds of sibling directories) must report
    /// progress *before* the level finishes, monotonically, and end with the
    /// exact total.
    #[test]
    fn parallel_walk_emits_intra_level_progress_on_a_wide_level() {
        let dir =
            std::env::temp_dir().join(format!("rgy-walk-wide-progress-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("root");
        let threads = 4usize;
        // Pigeonhole principle: strictly more than `threads * (PROGRESS_BATCH_DIRS - 1)`
        // directories guarantees at least one worker reaches `PROGRESS_BATCH_DIRS`
        // regardless of scheduling.
        let n_dirs = threads * (PROGRESS_BATCH_DIRS as usize) + 16;
        for i in 0..n_dirs {
            let sub = dir.join(format!("d{i:04}"));
            std::fs::create_dir(&sub).expect("subdir");
            std::fs::write(sub.join("f.txt"), b"x").expect("file");
        }
        let root = dir.to_string_lossy().as_bytes().to_vec();
        let cancel = Cancel::new();
        let seen = std::sync::Mutex::new(Vec::new());
        let blocks = scan_with(&root, threads, &cancel, &|p| {
            seen.lock().expect("progress tally").push(p)
        })
        .expect("not cancelled");
        let seen = seen.into_inner().expect("progress tally");
        // Depth 0 (root) + depth 1 (n_dirs) = only 2 levels; more than 2
        // callbacks proves intra-level progress fired while scanning depth 1.
        assert!(
            seen.len() > 2,
            "expected intra-level progress callbacks on a {n_dirs}-dir level, got {} ({seen:?})",
            seen.len()
        );
        assert!(
            seen.windows(2)
                .all(|w| w[1].dirs >= w[0].dirs && w[1].entries >= w[0].entries),
            "intra-level progress went backwards: {seen:?}"
        );
        let last = *seen.last().expect("at least one callback");
        assert_eq!(
            (last.dirs as usize, last.entries as usize),
            (
                blocks.len(),
                blocks.iter().map(|b| b.ents.len()).sum::<usize>()
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filtered_sequential_and_parallel_walks_honour_gitignore_and_profile() {
        let dir = std::env::temp_dir().join(format!("rgy-walk-ignore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).expect("src");
        std::fs::create_dir_all(dir.join("target/debug")).expect("target");
        std::fs::create_dir_all(dir.join("sub")).expect("sub");
        std::fs::write(dir.join(".gitignore"), b"*.log\n!keep.log\n").expect(".gitignore");
        std::fs::write(dir.join("sub/.gitignore"), b"!nested.log\n").expect("nested .gitignore");
        std::fs::write(dir.join("main.rs"), b"fn main() {}").expect("main.rs");
        std::fs::write(dir.join("drop.log"), b"x").expect("drop.log");
        std::fs::write(dir.join("keep.log"), b"x").expect("keep.log");
        std::fs::write(dir.join("sub/other.log"), b"x").expect("sub/other.log");
        std::fs::write(dir.join("sub/nested.log"), b"x").expect("sub/nested.log");
        std::fs::write(dir.join("target/debug/out"), b"x").expect("target artifact");

        let opts = WalkOptions {
            gitignore: true,
            profile: crate::ignore::ExclusionProfile::Dev,
            ..WalkOptions::default()
        };
        let root = dir.to_string_lossy().as_bytes().to_vec();
        let collect = |blocks: &[Listing]| -> BTreeMap<String, Vec<String>> {
            let mut map = BTreeMap::new();
            let mut stack = alloc::vec![(0usize, String::new())];
            while let Some((id, prefix)) = stack.pop() {
                let b = &blocks[id];
                let mut names = Vec::new();
                for ent in &b.ents {
                    let s = ent.name_off as usize;
                    let name = String::from_utf8_lossy(&b.names[s..s + ent.name_len as usize])
                        .into_owned();
                    if ent.child != NONE {
                        let sub = if prefix.is_empty() {
                            name.clone()
                        } else {
                            format!("{prefix}/{name}")
                        };
                        stack.push((ent.child as usize, sub));
                    }
                    names.push(name);
                }
                names.sort();
                map.insert(prefix, names);
            }
            map
        };

        let seq = scan_with_options(&root, 1, &opts, &Cancel::new(), &|_| {}).expect("seq");
        let par = scan_with_options(&root, 4, &opts, &Cancel::new(), &|_| {}).expect("par");
        let seq_map = collect(&seq);
        assert_eq!(seq_map, collect(&par));
        let root_ents = &seq_map[""];
        assert!(root_ents.iter().any(|n| n == "main.rs"));
        assert!(root_ents.iter().any(|n| n == "keep.log"));
        assert!(!root_ents.iter().any(|n| n == "drop.log"));
        assert!(!root_ents.iter().any(|n| n == "target"));
        assert!(!seq_map.contains_key("target"));
        let sub_ents = &seq_map["sub"];
        assert!(sub_ents.iter().any(|n| n == "nested.log"));
        assert!(!sub_ents.iter().any(|n| n == "other.log"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filtered_walk_honours_rgyignore_and_excludes() {
        let dir = std::env::temp_dir().join(format!("rgy-walk-rgyig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("links")).expect("links");
        std::fs::write(dir.join(".rgyignore"), b"*.sync_*.db\n*_conflict-*\n").expect(".rgyignore");
        std::fs::write(dir.join("report.pdf"), b"pdf").expect("report");
        std::fs::write(dir.join(".sync_a1.db"), b"db").expect("sync db");
        std::fs::write(dir.join("doc_conflict-1.txt"), b"c").expect("conflict");
        std::fs::write(dir.join("links/dup.pdf"), b"dup").expect("dup");

        let opts = WalkOptions {
            rgyignore: true,
            excludes: alloc::vec![b"links/".to_vec()],
            ..WalkOptions::default()
        };
        let root = dir.to_string_lossy().as_bytes().to_vec();
        let seq = scan_with_options(&root, 1, &opts, &Cancel::new(), &|_| {}).expect("seq");
        let par = scan_with_options(&root, 4, &opts, &Cancel::new(), &|_| {}).expect("par");
        assert_eq!(seq.len(), 1);
        assert_eq!(par.len(), 1);
        let names: Vec<String> = seq[0]
            .ents
            .iter()
            .map(|e| {
                let s = e.name_off as usize;
                String::from_utf8_lossy(&seq[0].names[s..s + e.name_len as usize]).into_owned()
            })
            .collect();
        assert!(names.iter().any(|n| n == "report.pdf"), "{names:?}");
        assert!(!names.iter().any(|n| n == ".sync_a1.db"), "{names:?}");
        assert!(
            !names.iter().any(|n| n == "doc_conflict-1.txt"),
            "{names:?}"
        );
        assert!(!names.iter().any(|n| n == "links"), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn filtered_walk_skips_symlinks_when_no_symlinks_enabled() {
        let dir = std::env::temp_dir().join(format!("rgy-walk-nosym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real")).expect("real");
        std::fs::write(dir.join("real/report.pdf"), b"ok").expect("report");
        std::os::unix::fs::symlink(dir.join("real/report.pdf"), dir.join("link.pdf"))
            .expect("file symlink");
        std::os::unix::fs::symlink(dir.join("real"), dir.join("linkdir")).expect("dir symlink");

        let opts = WalkOptions {
            no_symlinks: true,
            ..WalkOptions::default()
        };
        let root = dir.to_string_lossy().as_bytes().to_vec();
        let blocks = scan_with_options(&root, 2, &opts, &Cancel::new(), &|_| {}).expect("walk");
        let mut names = Vec::new();
        for b in &blocks {
            for e in &b.ents {
                let s = e.name_off as usize;
                names.push(
                    String::from_utf8_lossy(&b.names[s..s + e.name_len as usize]).into_owned(),
                );
            }
        }
        assert!(names.iter().any(|n| n == "real"), "{names:?}");
        assert!(names.iter().any(|n| n == "report.pdf"), "{names:?}");
        assert!(!names.iter().any(|n| n == "link.pdf"), "{names:?}");
        assert!(!names.iter().any(|n| n == "linkdir"), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cloud_reparse_tags_are_distinguished_from_symlinks() {
        assert!(is_cloud_reparse_tag(0x9000_001A));
        assert!(is_cloud_reparse_tag(0x9000_101A));
        assert!(is_cloud_reparse_tag(0x9000_F01A));
        assert!(is_cloud_reparse_tag(0x8000_0021)); // IO_REPARSE_TAG_ONEDRIVE
        assert!(is_cloud_reparse_tag(0x9000_001C)); // IO_REPARSE_TAG_PROJFS
        assert!(!is_cloud_reparse_tag(0xA000_000C)); // IO_REPARSE_TAG_SYMLINK
        assert!(!is_cloud_reparse_tag(0xA000_0003)); // IO_REPARSE_TAG_MOUNT_POINT
        assert!(!is_cloud_reparse_tag(0x8000_001B)); // IO_REPARSE_TAG_APPEXECLINK
        assert!(!is_cloud_reparse_tag(0));

        assert!(is_name_surrogate_reparse_tag(0xA000_000C));
        assert!(is_name_surrogate_reparse_tag(0xA000_0003));
        assert!(is_name_surrogate_reparse_tag(0));
        assert!(!is_name_surrogate_reparse_tag(0x9000_301A));
        assert!(!is_name_surrogate_reparse_tag(0x8000_0021));
        assert!(!is_name_surrogate_reparse_tag(0x9000_001C));
        assert!(!is_name_surrogate_reparse_tag(0x8000_001B));
    }

    #[test]
    fn cloud_windows_entry_detects_reparse_tags_and_recall_bits() {
        const REPARSE: u32 = 0x0000_0400;
        const OFFLINE: u32 = 0x0000_1000;
        const RECALL_OPEN: u32 = 0x0004_0000;
        const RECALL_DATA: u32 = 0x0040_0000;

        assert!(is_cloud_windows_entry(REPARSE, 0x9000_301A));
        assert!(is_cloud_windows_entry(REPARSE, 0x8000_0021));
        assert!(is_cloud_windows_entry(REPARSE, 0x9000_001C));
        assert!(!is_cloud_windows_entry(REPARSE, 0xA000_000C));
        assert!(!is_cloud_windows_entry(0x0000_0020, 0x9000_301A));
        assert!(is_cloud_windows_entry(OFFLINE, 0));
        assert!(is_cloud_windows_entry(RECALL_OPEN, 0));
        assert!(is_cloud_windows_entry(RECALL_DATA, 0));
    }

    #[test]
    fn macos_stat_flags_maps_hidden_and_dataless_to_cloud() {
        const UF_HIDDEN: u32 = 0x0000_8000;
        const SF_DATALESS: u32 = 0x4000_0000;
        assert_eq!(macos_stat_flags(0), 0);
        assert_eq!(macos_stat_flags(UF_HIDDEN), FLAG_HIDDEN);
        assert_eq!(macos_stat_flags(SF_DATALESS), FLAG_CLOUD);
        assert_eq!(
            macos_stat_flags(UF_HIDDEN | SF_DATALESS),
            FLAG_HIDDEN | FLAG_CLOUD
        );
    }

    #[test]
    fn remote_or_cloud_fstype_excludes_9p_and_fuseblk() {
        assert!(!is_remote_or_cloud_fstype(b"9p"));
        assert!(!is_remote_or_cloud_fstype(b"fuseblk"));
        assert!(!is_remote_or_cloud_fstype(b"fuse.portal"));
        assert!(!is_remote_or_cloud_fstype(b"fuse.fuse-overlayfs"));
        assert!(!is_remote_or_cloud_fstype(b"ext4"));

        assert!(is_remote_or_cloud_fstype(b"fuse.rclone"));
        assert!(is_remote_or_cloud_fstype(b"fuse.nextcloud"));
        assert!(is_remote_or_cloud_fstype(b"fuse.onedriver"));
        assert!(is_remote_or_cloud_fstype(b"cifs"));
        assert!(is_remote_or_cloud_fstype(b"smb3"));
        assert!(is_remote_or_cloud_fstype(b"nfs4"));
        assert!(is_remote_or_cloud_fstype(b"sshfs"));
    }

    #[test]
    fn parse_linux_remote_mounts_handles_escaped_paths_and_fstypes() {
        let sample = b"\
25 1 0:22 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw\n\
29 25 0:26 / /mnt/c rw,noatime - 9p C:\\134 rw\n\
31 25 0:28 / /mnt/win rw,relatime - fuseblk /dev/sdb1 rw\n\
44 25 0:39 / /home/u/OneDrive\\040Work rw,nosuid,nodev - fuse.rclone onedrive: rw\n\
45 25 0:40 / /mnt/nas rw,relatime shared:2 - nfs4 192.168.0.10:/media rw\n\
";
        let mounts = parse_linux_remote_mounts(sample);
        assert_eq!(
            mounts,
            alloc::vec![b"/home/u/OneDrive Work".to_vec(), b"/mnt/nas".to_vec()]
        );

        let desc = filter_strict_descendant_mounts(mounts.clone(), b"/home/u");
        assert_eq!(desc, alloc::vec![b"/home/u/OneDrive Work".to_vec()]);
        let self_root = filter_strict_descendant_mounts(mounts, b"/home/u/OneDrive Work");
        assert!(self_root.is_empty());

        assert_eq!(
            parse_linux_mount_fstype(sample, b"/mnt/c/Users/alice/repo"),
            Some(b"9p".as_slice())
        );
        assert_eq!(
            parse_linux_mount_fstype(sample, b"/home/u/OneDrive Work/doc.pdf"),
            Some(b"fuse.rclone".as_slice())
        );
        assert_eq!(
            parse_linux_mount_fstype(sample, b"/home/u/local/code.rs"),
            Some(b"ext4".as_slice())
        );
        assert!(is_slow_or_remote_fstype(b"9p"));
        assert!(is_slow_or_remote_fstype(b"drvfs"));
        assert!(is_slow_or_remote_fstype(b"nfs4"));
        assert!(!is_slow_or_remote_fstype(b"ext4"));
    }

    #[test]
    fn walk_flags_remote_mount_and_respects_skip_remote_fs() {
        let dir = std::env::temp_dir().join(format!("rgy-walk-remote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cloud")).expect("cloud dir");
        std::fs::write(dir.join("cloud/remote.txt"), b"x").expect("remote file");
        std::fs::write(dir.join("local.txt"), b"y").expect("local file");

        let root = dir.to_string_lossy().as_bytes().to_vec();
        let mounts = alloc::vec![path::join(&root, b"cloud")];

        let walk_descend = WalkOptions::default();
        let seq = scan_sequential_with_mounts_and_options(
            &root,
            &walk_descend,
            &mounts,
            &Cancel::new(),
            &|_| {},
        )
        .expect("seq descend");
        let par =
            walk_parallel_with_mounts(&root, 2, &walk_descend, &mounts, &Cancel::new(), &|_| {})
                .expect("par descend");
        assert_eq!(seq.len(), 2);
        assert_eq!(par.len(), 2);
        let cloud_ent = seq[0]
            .ents
            .iter()
            .find(|e| {
                &seq[0].names[e.name_off as usize..e.name_off as usize + e.name_len as usize]
                    == b"cloud"
            })
            .expect("cloud ent");
        assert_ne!(cloud_ent.kind & FLAG_CLOUD, 0);
        assert_ne!(cloud_ent.kind & FLAG_MOUNT, 0);

        let skip_opts = WalkOptions {
            skip_remote_fs: true,
            ..WalkOptions::default()
        };
        let seq_skip = scan_sequential_with_mounts_and_options(
            &root,
            &skip_opts,
            &mounts,
            &Cancel::new(),
            &|_| {},
        )
        .expect("seq skip");
        let par_skip =
            walk_parallel_with_mounts(&root, 2, &skip_opts, &mounts, &Cancel::new(), &|_| {})
                .expect("par skip");
        assert_eq!(seq_skip.len(), 1);
        assert_eq!(par_skip.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filtered_walk_honours_cloud_exclusion_profile() {
        let dir = std::env::temp_dir().join(format!("rgy-walk-cloudprof-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".dropbox.cache")).expect("cache dir");
        std::fs::write(dir.join(".dropbox.cache/temp.bin"), b"x").expect("cache file");
        std::fs::write(dir.join(".sync_a1.db"), b"db").expect("sync db");
        std::fs::write(dir.join("doc_conflict-2026.txt"), b"c").expect("conflict");
        std::fs::write(dir.join("~$budget.xlsx"), b"lock").expect("office lock");
        std::fs::write(dir.join("report.pdf"), b"pdf").expect("report");

        let opts = WalkOptions {
            profile: crate::ignore::ExclusionProfile::Cloud,
            ..WalkOptions::default()
        };
        let root = dir.to_string_lossy().as_bytes().to_vec();
        let blocks = scan_with_options(&root, 2, &opts, &Cancel::new(), &|_| {}).expect("walk");
        assert_eq!(blocks.len(), 1);
        let names: Vec<String> = blocks[0]
            .ents
            .iter()
            .map(|e| {
                let s = e.name_off as usize;
                String::from_utf8_lossy(&blocks[0].names[s..s + e.name_len as usize]).into_owned()
            })
            .collect();
        assert_eq!(names, alloc::vec!["report.pdf".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
