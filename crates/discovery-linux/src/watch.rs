// SPDX-License-Identifier: AGPL-3.0-only

//! Recursive `no_std` inotify `Watch`. Reports [`ChangeBatch::Rescan`] on

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use rgy_discovery::path;
use rgy_discovery::walk::KIND_DIR;
use rgy_discovery::{ChangeBatch, UsnRecord, Watch};

/// Raw Linux inotify/poll syscall declarations (`no_std`, no `libc`).
mod sys {
    use core::ffi::{c_char, c_int, c_ulong, c_void};

    pub(super) const IN_NONBLOCK: c_int = 0o4000;
    pub(super) const IN_CLOEXEC: c_int = 0o2_000_000;
    pub(super) const O_CLOEXEC: c_int = 0o2_000_000;

    pub(super) const POLLIN: i16 = 0x1;
    pub(super) const EINTR: c_int = 4;

    pub(super) const IN_CLOSE_WRITE: u32 = 0x0000_0008;
    pub(super) const IN_MOVED_FROM: u32 = 0x0000_0040;
    pub(super) const IN_MOVED_TO: u32 = 0x0000_0080;
    pub(super) const IN_CREATE: u32 = 0x0000_0100;
    pub(super) const IN_DELETE: u32 = 0x0000_0200;
    pub(super) const IN_Q_OVERFLOW: u32 = 0x0000_4000;
    pub(super) const IN_IGNORED: u32 = 0x0000_8000;
    pub(super) const IN_ISDIR: u32 = 0x4000_0000;

    pub(super) const EAGAIN: c_int = 11;
    pub(super) const EWOULDBLOCK: c_int = EAGAIN;
    pub(super) const EACCES: c_int = 13;
    pub(super) const ENOENT: c_int = 2;
    pub(super) const ENOSPC: c_int = 28;

    #[repr(C)]
    pub(super) struct StatFsBuf {
        pub(super) f_type: core::ffi::c_long,
        _rest: [core::ffi::c_long; 15],
    }

    impl StatFsBuf {
        pub(super) const fn zeroed() -> Self {
            Self {
                f_type: 0,
                _rest: [0; 15],
            }
        }
    }

    unsafe extern "C" {
        pub(super) fn inotify_init1(flags: c_int) -> c_int;
        pub(super) fn inotify_add_watch(fd: c_int, pathname: *const c_char, mask: u32) -> c_int;
        pub(super) fn inotify_rm_watch(fd: c_int, wd: c_int) -> c_int;
        pub(super) fn fstatfs(fd: c_int, buf: *mut StatFsBuf) -> c_int;
        pub(super) fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        pub(super) fn close(fd: c_int) -> c_int;
        pub(super) fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
        pub(super) fn __errno_location() -> *mut c_int;
    }

    #[repr(C)]
    pub(super) struct PollFd {
        pub(super) fd: c_int,
        pub(super) events: i16,
        pub(super) revents: i16,
    }
}

/// The tree's path-reason equivalents, folded into the shared `USN_REASON_*` bits so `Index::apply_usn` filters them the same way.
const REASON_CREATE: u32 = rgy_discovery::USN_REASON_FILE_CREATE;
const REASON_DELETE: u32 = rgy_discovery::USN_REASON_FILE_DELETE;
const REASON_RENAME_OLD: u32 = rgy_discovery::USN_REASON_RENAME_OLD_NAME;
const REASON_RENAME_NEW: u32 = rgy_discovery::USN_REASON_RENAME_NEW_NAME;

/// How long an incomplete watch waits for a change before it answers
/// with nothing.
///
/// The folders such a watch could not take are the daemon's to re-list
/// on a clock, and it can only do that between the feed's answers. A
/// second is far shorter than the clock the daemon keeps, and far
/// longer than the change it waits for.
const INCOMPLETE_WAIT_MS: i32 = 1000;

/// A `MOVED_FROM` whose `MOVED_TO` has not come — and may not come.
struct MovedFrom {
    cookie: u32,
    record: UsnRecord,
    /// Where the folder was, in the bytes the walk speaks, when a folder
    /// is what moved; `None` for a file.
    folder: Option<Vec<u8>>,
}

/// Human-readable label for common `inotify_add_watch` errnos (no `libc`).
fn errno_name(errno: i32) -> &'static str {
    match errno {
        sys::EACCES => "EACCES: the folder cannot be watched",
        sys::ENOENT => "ENOENT: the folder is gone",
        sys::ENOSPC => "ENOSPC: the watch limit is reached",
        _ => "the kernel refused the watch",
    }
}

/// Heavy generated/build/cache/VCS directory basenames skipped by recursive `inotify`
/// so watching `$HOME` never exhausts `fs.inotify.max_user_watches` for IDEs.
pub(crate) fn should_skip_watch_dir(name: &[u8]) -> bool {
    matches!(
        name,
        b".git"
            | b".hg"
            | b".svn"
            | b"node_modules"
            | b"target"
            | b".cache"
            | b".cargo"
            | b".rustup"
            | b"__pycache__"
            | b".venv"
            | b"venv"
            | b".tox"
            | b".pytest_cache"
            | b".mypy_cache"
            | b".ruff_cache"
            | b".next"
            | b".nuxt"
            | b".gradle"
            | b".m2"
            | b".npm"
            | b".pnpm-store"
            | b".yarn"
            | b"Trash"
            | b"containers"
            | b"Steam"
            | b"flatpak"
    )
}

/// Kernel filesystem magic numbers (`statfs.f_type`) for virtual, network, and FUSE mounts
/// that should not be recursively watched when encountered below the watch root.
pub(crate) fn is_unwatchable_fs_magic(magic: i64) -> bool {
    matches!(
        magic,
        0x9fa0            // PROC_SUPER_MAGIC
            | 0x6265_6572 // SYSFS_MAGIC
            | 0x6462_6720 // DEBUGFS_MAGIC
            | 0x7472_6163 // TRACEFS_MAGIC
            | 0x0027_e0eb // CGROUP_SUPER_MAGIC
            | 0x6367_7270 // CGROUP2_SUPER_MAGIC
            | 0x7363_6673 // SECURITYFS_MAGIC
            | 0xde5e_81e4 // EFIVARFS_MAGIC
            | 0x6969      // NFS_SUPER_MAGIC
            | 0x517b      // SMB_SUPER_MAGIC
            | 0xff53_4d42 // CIFS_SUPER_MAGIC
            | 0xfe53_4d42 // SMB2_SUPER_MAGIC
            | 0x6573_5546 // FUSE_SUPER_MAGIC
            | 0x0102_1997 // V9FS_MAGIC (Plan 9 / WSL DrvFS)
    )
}

/// Courtesy ceiling: never consume more than 25% of `fs.inotify.max_user_watches`
/// (floored at 1,024, capped at 65,536; defaults to 16,384 if `/proc` is unreadable).
pub(crate) fn courtesy_watch_budget(max_user_watches: Option<usize>) -> usize {
    match max_user_watches {
        Some(max) => (max / 4).clamp(1_024, 65_536),
        None => 16_384,
    }
}

fn read_max_user_watches() -> Option<usize> {
    let path = b"/proc/sys/fs/inotify/max_user_watches\0";
    let fd = unsafe {
        crate::walk::sys::open(
            path.as_ptr().cast(),
            crate::walk::sys::O_RDONLY | sys::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    let mut buf = [0u8; 32];
    let n = unsafe { sys::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    unsafe {
        sys::close(fd);
    }
    if n <= 0 {
        return None;
    }
    let text = core::str::from_utf8(&buf[..n as usize]).ok()?.trim();
    text.parse::<usize>().ok()
}

fn fd_fs_type(fd: core::ffi::c_int) -> Option<i64> {
    let mut st = sys::StatFsBuf::zeroed();
    if unsafe { sys::fstatfs(fd, &mut st) } == 0 {
        Some(st.f_type)
    } else {
        None
    }
}

pub struct InotifyWatch {
    fd: i32,
    watches: BTreeMap<i32, Vec<u8>>,
    pending_old: Option<MovedFrom>,
    root_fs_type: Option<i64>,
    watch_budget: usize,
    skipped_dirs: usize,
    skipped_mounts: usize,
    /// Folders the kernel would not let this watch have, for a reason
    /// that is nobody's choice: not the budget, not a folder that cannot
    /// be read, not a folder that is gone.
    refused: usize,
    hit_budget: bool,
    hit_enospc: bool,
}

/// Collapse burst events so rapid repeated writes to the same path become one record.
pub(crate) fn coalesce_events(events: Vec<UsnRecord>) -> Vec<UsnRecord> {
    if events.len() <= 1 {
        return events;
    }
    const RENAME_MASK: u32 = REASON_RENAME_OLD | REASON_RENAME_NEW;
    let mut out: Vec<UsnRecord> = Vec::with_capacity(events.len());
    let mut active: BTreeMap<String, usize> = BTreeMap::new();
    for rec in events {
        if (rec.reason & RENAME_MASK) != 0 {
            let duplicate = out
                .last()
                .is_some_and(|prev| prev.name == rec.name && prev.reason == rec.reason);
            if !duplicate {
                out.push(rec);
            }
            continue;
        }
        if let Some(&idx) = active.get(&rec.name)
            && (out[idx].reason & RENAME_MASK) == 0
        {
            out[idx].reason = rec.reason;
            continue;
        }
        let idx = out.len();
        active.insert(rec.name.clone(), idx);
        out.push(rec);
    }
    out
}

impl InotifyWatch {
    /// Start watching `root` recursively. Directory watches are added on the fly for created subdirectories; a create event for a dir is
    pub fn new(root: &[u8]) -> Result<InotifyWatch, String> {
        let fd = unsafe { sys::inotify_init1(sys::IN_NONBLOCK | sys::IN_CLOEXEC) };
        if fd < 0 {
            return Err("inotify_init failed".into());
        }
        let budget = courtesy_watch_budget(read_max_user_watches());
        let mut w = InotifyWatch {
            fd,
            watches: BTreeMap::new(),
            pending_old: None,
            root_fs_type: None,
            watch_budget: budget,
            skipped_dirs: 0,
            skipped_mounts: 0,
            refused: 0,
            hit_budget: false,
            hit_enospc: false,
        };
        w.add_tree_root(root)?;
        Ok(w)
    }

    pub fn watch_count(&self) -> usize {
        self.watches.len()
    }

    pub fn watch_budget(&self) -> usize {
        self.watch_budget
    }

    pub fn skipped_dirs(&self) -> usize {
        self.skipped_dirs
    }

    pub fn skipped_mounts(&self) -> usize {
        self.skipped_mounts
    }

    pub fn limit_reached(&self) -> bool {
        self.hit_budget || self.hit_enospc
    }

    /// Whether the tree has folders this watch does not see: the budget
    /// was spent, or the kernel's limit was, or a folder was refused.
    ///
    /// The daemon re-lists the tree on a clock while this is set, and it
    /// needs the feed to come back from a wait for that — so
    /// [`next_batch`](Watch::next_batch) waits no longer than
    /// [`INCOMPLETE_WAIT_MS`] here, and for as long as it takes
    /// elsewhere.
    pub fn incomplete(&self) -> bool {
        self.limit_reached() || self.refused != 0
    }

    pub fn summary(&self) -> String {
        let mut out = alloc::format!(
            "inotify watching {} dirs (budget {}, pruned {} heavy dirs",
            self.watches.len(),
            self.watch_budget,
            self.skipped_dirs,
        );
        if self.skipped_mounts > 0 {
            out.push_str(&alloc::format!(", {} foreign mounts", self.skipped_mounts));
        }
        if self.refused > 0 {
            out.push_str(&alloc::format!(
                ", {} folders the kernel refused",
                self.refused
            ));
        }
        out.push(')');
        if self.hit_enospc {
            out.push_str(
                " — kernel ENOSPC reached; raise fs.inotify.max_user_watches or narrow --root",
            );
        } else if self.hit_budget {
            out.push_str(" — courtesy 25% watch cap reached so IDEs keep headroom");
        }
        out
    }

    fn add_tree_root(&mut self, dir: &[u8]) -> Result<(), String> {
        let mut buf = alloc::vec![0u8; 64 * 1024];
        self.add_tree_with(dir, &mut buf, true)
    }

    /// Watch a folder that arrived inside the tree, and what is in it.
    ///
    /// Nothing here is a lost history, so nothing here is a `Rescan`: the
    /// budget spent, a folder refused and a folder gone between the
    /// event and the look are all read back through
    /// [`incomplete`](Self::incomplete), and the first two are counted.
    /// This used to answer a `Rescan` for an error from the walk below,
    /// and for a folder that is not the root that walk answers none —
    /// the branch was dead.
    fn add_tree(&mut self, dir: &[u8]) {
        let mut buf = alloc::vec![0u8; 64 * 1024];
        let _ = self.add_tree_with(dir, &mut buf, false);
    }

    /// Note a folder that was not watched, from the error the kernel
    /// left: a folder that cannot be read and a folder that is gone are
    /// what the tree is, and anything else is a feed that fell short.
    fn note_refusal(&mut self, errno: i32) {
        if errno != sys::EACCES && errno != sys::ENOENT {
            self.refused += 1;
        }
    }

    fn add_tree_with(&mut self, dir: &[u8], buf: &mut [u8], is_root: bool) -> Result<(), String> {
        if !is_root && (self.hit_enospc || self.watches.len() >= self.watch_budget) {
            if !self.hit_enospc {
                self.hit_budget = true;
            }
            return Ok(());
        }
        let Some(c) = path::cstring(dir) else {
            return Ok(());
        };
        let open_flags = if is_root {
            crate::walk::sys::O_RDONLY | crate::walk::sys::O_DIRECTORY | sys::O_CLOEXEC
        } else {
            crate::walk::sys::O_RDONLY
                | crate::walk::sys::O_DIRECTORY
                | crate::walk::sys::O_NOFOLLOW
                | sys::O_CLOEXEC
        };
        let fd = unsafe { crate::walk::sys::open(path::as_c_ptr(&c), open_flags) };
        if fd < 0 {
            // SAFETY: the error is read where the call is, before anything else can set it.
            let errno = unsafe { *sys::__errno_location() };
            if is_root {
                return self.add_one(dir);
            }
            self.note_refusal(errno);
            return Ok(());
        }
        let fs_type = fd_fs_type(fd);
        if is_root {
            self.root_fs_type = fs_type;
        } else if let Some(ft) = fs_type
            && self.root_fs_type != Some(ft)
            && is_unwatchable_fs_magic(ft)
        {
            self.skipped_mounts += 1;
            unsafe {
                crate::walk::sys::close(fd);
            }
            return Ok(());
        }
        if let Err(err) = self.add_one(dir) {
            unsafe {
                crate::walk::sys::close(fd);
            }
            if is_root {
                return Err(err);
            }
            return Ok(());
        }
        let mut subdirs: Vec<Vec<u8>> = Vec::new();
        loop {
            let n = unsafe {
                crate::walk::sys::syscall(
                    crate::walk::sys::SYS_GETDENTS64,
                    fd as core::ffi::c_long,
                    buf.as_mut_ptr(),
                    buf.len(),
                )
            };
            if n <= 0 {
                break;
            }
            let mut off = 0usize;
            while off + 19 <= n as usize {
                let reclen = u16::from_ne_bytes([buf[off + 16], buf[off + 17]]) as usize;
                if reclen < 20 || off + reclen > n as usize {
                    break;
                }
                let kind_byte = buf[off + 18];
                let raw = &buf[off + 19..off + reclen];
                let nul = raw.iter().position(|&b| b == 0);
                let name = match nul {
                    Some(z) => &raw[..z],
                    None => raw,
                };
                off += reclen;
                if name == b"." || name == b".." {
                    continue;
                }
                let is_dir = match kind_byte {
                    crate::walk::sys::DT_DIR => true,
                    0 => {
                        // DT_UNKNOWN: fall back to fstatat(dirfd) without following symlinks.
                        let st = if nul.is_some() {
                            rgy_discovery::dir::stat_cstr_in(fd, name.as_ptr().cast())
                        } else {
                            let full = path::join(dir, name);
                            rgy_discovery::dir::stat(&full)
                        };
                        st.is_some_and(|s| s.kind == KIND_DIR)
                    }
                    _ => false,
                };
                if is_dir {
                    if should_skip_watch_dir(name) {
                        self.skipped_dirs += 1;
                        continue;
                    }
                    subdirs.push(path::join(dir, name));
                }
            }
        }
        unsafe {
            crate::walk::sys::close(fd);
        }
        for p in subdirs {
            if self.hit_enospc || self.watches.len() >= self.watch_budget {
                if !self.hit_enospc {
                    self.hit_budget = true;
                }
                break;
            }
            let _ = self.add_tree_with(&p, buf, false);
        }
        Ok(())
    }

    fn add_one(&mut self, dir: &[u8]) -> Result<(), String> {
        let Some(c) = path::cstring(dir) else {
            return Err("inotify_add_watch: the path has a NUL in it".into());
        };
        let wd = unsafe {
            sys::inotify_add_watch(
                self.fd,
                path::as_c_ptr(&c),
                sys::IN_CREATE
                    | sys::IN_DELETE
                    | sys::IN_MOVED_FROM
                    | sys::IN_MOVED_TO
                    | sys::IN_CLOSE_WRITE,
            )
        };
        if wd < 0 {
            let errno = unsafe { *sys::__errno_location() };
            if errno == sys::ENOSPC {
                self.hit_enospc = true;
            } else {
                self.note_refusal(errno);
            }
            return Err(alloc::format!(
                "inotify_add_watch: errno {errno} ({}) on {}",
                errno_name(errno),
                String::from_utf8_lossy(dir),
            ));
        }
        self.watches.insert(wd, dir.to_vec());
        Ok(())
    }

    /// Wait until there is something to read, for as long as `timeout_ms`
    /// says — `-1`, for as long as it takes. `Ok(false)` is the time
    /// spent with nothing to read. Idle callers do not spin on `EAGAIN`.
    fn wait_readable(&self, timeout_ms: i32) -> Result<bool, String> {
        loop {
            let mut fds = sys::PollFd {
                fd: self.fd,
                events: sys::POLLIN,
                revents: 0,
            };
            let ready = unsafe { sys::poll(&mut fds, 1, timeout_ms) };
            if ready > 0 {
                return Ok(true);
            }
            if ready == 0 {
                return Ok(false);
            }
            let errno = unsafe { *sys::__errno_location() };
            if errno == sys::EINTR {
                continue;
            }
            return Err(alloc::format!("inotify poll: errno {errno}"));
        }
    }

    fn wait_burst(&self, timeout_ms: i32) -> bool {
        let mut fds = sys::PollFd {
            fd: self.fd,
            events: sys::POLLIN,
            revents: 0,
        };
        unsafe { sys::poll(&mut fds, 1, timeout_ms) > 0 }
    }

    /// The path an event names, in the bytes the walk speaks.
    fn the_path(&self, wd: i32, name: &[u8]) -> Vec<u8> {
        let dir = self.watches.get(&wd).cloned().unwrap_or_default();
        if name.is_empty() {
            dir
        } else {
            path::join(&dir, name)
        }
    }

    fn record(&self, wd: i32, name: &[u8], reason: u32) -> UsnRecord {
        UsnRecord {
            // FRN 0 marks a live overlay row; `Live` keys by `name`.
            file_reference: 0,
            parent_reference: 0,
            usn: 0,
            reason,
            file_attributes: 0,
            name: String::from_utf8_lossy(&self.the_path(wd, name)).into_owned(),
        }
    }

    /// A `MOVED_FROM` that no `MOVED_TO` answered: the name left the
    /// tree — to a folder nobody watches, or across a mount.
    ///
    /// The name is gone, and a folder that left takes its watches with
    /// it. A watch is on the folder's inode, and the kernel keeps it
    /// through a rename: the folder is still watched where it is now,
    /// and the map still names it by where it was. MEASURED on the
    /// CachyOS box on 2026-12-26: with a folder moved out of the tree,
    /// its watch and the one under it stayed, and a file written in the
    /// folder afterwards came back as a create at its old path inside
    /// the tree. So the watches under the old name are let go here.
    fn left_the_tree(&mut self, moved: MovedFrom, events: &mut Vec<UsnRecord>) {
        let mut record = moved.record;
        record.reason = REASON_DELETE;
        if let Some(folder) = moved.folder {
            self.drop_tree(&folder);
        }
        events.push(record);
    }

    /// Let the watches on `folder` and under it go, and answer how many.
    fn drop_tree(&mut self, folder: &[u8]) -> usize {
        let under: Vec<i32> = self
            .watches
            .iter()
            .filter(|(_, path)| {
                path.as_slice() == folder
                    || (path.starts_with(folder)
                        && path.len() > folder.len()
                        && path[folder.len()] == b'/')
            })
            .map(|(wd, _)| *wd)
            .collect();
        for wd in &under {
            // SAFETY: the descriptor and the watch are this watch's own.
            unsafe {
                sys::inotify_rm_watch(self.fd, *wd);
            }
            self.watches.remove(wd);
        }
        under.len()
    }
}

impl Watch for InotifyWatch {
    /// The watch's own answer: the budget, the kernel's limit, a refusal.
    fn incomplete(&self) -> bool {
        InotifyWatch::incomplete(self)
    }

    fn next_batch(&mut self) -> Result<ChangeBatch, String> {
        let mut buf = alloc::vec![0u8; 64 * 1024];
        let mut events: Vec<UsnRecord> = Vec::new();
        let mut burst_rounds = 0u8;
        // A watch that cannot see all of the tree comes back from a wait
        // on its own (`incomplete` says why); the rest wait for a change.
        let wait = if self.incomplete() {
            INCOMPLETE_WAIT_MS
        } else {
            -1
        };
        self.wait_readable(wait)?;
        loop {
            let n = unsafe { sys::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                let errno = unsafe { *sys::__errno_location() };
                if errno == sys::EINTR {
                    continue;
                }
                if errno == sys::EAGAIN || errno == sys::EWOULDBLOCK {
                    if !events.is_empty()
                        && burst_rounds < 4
                        && events.len() < 4096
                        && self.wait_burst(20)
                    {
                        burst_rounds += 1;
                        continue;
                    }
                    break;
                }
                return Err(alloc::format!("inotify read: errno {errno}"));
            }
            if n == 0 {
                break;
            }
            let mut off = 0usize;
            while off + 16 <= n as usize {
                // inotify_event: wd@0(i32), mask@4, cookie@8, len@12, name@16.
                let wd = i32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
                let mask =
                    u32::from_ne_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]);
                let cookie =
                    u32::from_ne_bytes([buf[off + 8], buf[off + 9], buf[off + 10], buf[off + 11]]);
                let len = u32::from_ne_bytes([
                    buf[off + 12],
                    buf[off + 13],
                    buf[off + 14],
                    buf[off + 15],
                ]) as usize;
                let name = &buf[off + 16..(off + 16 + len).min(n as usize)];
                let name: Vec<u8> = name.iter().take_while(|&&b| b != 0).cloned().collect();
                off += 16 + len;

                if mask & sys::IN_IGNORED != 0 {
                    self.watches.remove(&wd);
                    continue;
                }
                if mask & sys::IN_Q_OVERFLOW != 0 {
                    return Ok(ChangeBatch::Rescan);
                }
                if mask & sys::IN_CREATE != 0 {
                    if mask & sys::IN_ISDIR != 0 {
                        if should_skip_watch_dir(&name) {
                            self.skipped_dirs += 1;
                        } else {
                            let dir = path::join(
                                &self.watches.get(&wd).cloned().unwrap_or_default(),
                                &name,
                            );
                            // Watch recursively for `mkdir -p`; skip already-vanished dirs to avoid rescan loops.
                            let gone = rgy_discovery::dir::stat(&dir).is_none();
                            if !gone {
                                self.add_tree(&dir);
                            }
                        }
                    }
                    events.push(self.record(wd, &name, REASON_CREATE));
                }
                if mask & sys::IN_DELETE != 0 {
                    events.push(self.record(wd, &name, REASON_DELETE));
                }
                if mask & sys::IN_MOVED_FROM != 0 {
                    if let Some(older) = self.pending_old.take() {
                        self.left_the_tree(older, &mut events);
                    }
                    self.pending_old = Some(MovedFrom {
                        cookie,
                        record: self.record(wd, &name, REASON_RENAME_OLD),
                        folder: (mask & sys::IN_ISDIR != 0).then(|| self.the_path(wd, &name)),
                    });
                }
                if mask & sys::IN_MOVED_TO != 0 {
                    if mask & sys::IN_ISDIR != 0 {
                        if should_skip_watch_dir(&name) {
                            self.skipped_dirs += 1;
                        } else {
                            // Moved-in subtrees carry no watches yet.
                            let dir = path::join(
                                &self.watches.get(&wd).cloned().unwrap_or_default(),
                                &name,
                            );
                            let gone = rgy_discovery::dir::stat(&dir).is_none();
                            if !gone {
                                self.add_tree(&dir);
                            }
                        }
                    }
                    match self.pending_old.take() {
                        Some(moved) if moved.cookie == cookie => {
                            let mut old = moved.record;
                            old.reason = REASON_RENAME_OLD;
                            events.push(old);
                            events.push(self.record(wd, &name, REASON_RENAME_NEW));
                        }
                        Some(moved) => {
                            self.left_the_tree(moved, &mut events);
                            events.push(self.record(wd, &name, REASON_CREATE));
                        }
                        None => {
                            events.push(self.record(wd, &name, REASON_CREATE));
                        }
                    }
                }
                if mask & sys::IN_CLOSE_WRITE != 0 {
                    events.push(self.record(wd, &name, REASON_CREATE));
                }
            }
        }
        if let Some(moved) = self.pending_old.take() {
            self.left_the_tree(moved, &mut events);
        }
        Ok(ChangeBatch::Events(coalesce_events(events)))
    }
}

impl Drop for InotifyWatch {
    fn drop(&mut self) {
        unsafe {
            sys::close(self.fd);
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    /// A folder of the test's own, taken away when the test ends —
    /// however it ends.
    struct Temp(std::path::PathBuf);

    impl core::ops::Deref for Temp {
        type Target = std::path::PathBuf;

        fn deref(&self) -> &std::path::PathBuf {
            &self.0
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp(tag: &str) -> Temp {
        let dir = std::env::temp_dir().join(alloc::format!(
            "rgy-inotify-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    /// A watch whose budget is too small for the folder it is asked to
    /// cover: more folders are in it than it may take.
    fn capped(root: &std::path::Path, budget: usize) -> InotifyWatch {
        for i in 0..6 {
            std::fs::create_dir_all(root.join(alloc::format!("dir_{i}"))).unwrap();
        }
        let fd = unsafe { sys::inotify_init1(sys::IN_NONBLOCK | sys::IN_CLOEXEC) };
        assert!(fd >= 0, "inotify opens");
        let mut w = InotifyWatch {
            fd,
            watches: BTreeMap::new(),
            pending_old: None,
            root_fs_type: None,
            watch_budget: budget,
            skipped_dirs: 0,
            skipped_mounts: 0,
            refused: 0,
            hit_budget: false,
            hit_enospc: false,
        };
        w.add_tree_root(root.to_string_lossy().as_bytes())
            .expect("the capped walk succeeds");
        w
    }

    fn wait_for(w: &mut InotifyWatch) -> Vec<UsnRecord> {
        for _ in 0..100 {
            match w.next_batch() {
                Ok(ChangeBatch::Events(evs)) if !evs.is_empty() => return evs,
                _ => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
        Vec::new()
    }

    fn watched(w: &InotifyWatch) -> Vec<String> {
        w.watches
            .values()
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect()
    }

    #[test]
    fn a_directory_created_with_content_is_watched_all_the_way_down() {
        let root = temp("created");
        let mut w = InotifyWatch::new(root.to_string_lossy().as_bytes()).expect("the watch opens");
        std::fs::create_dir_all(root.join("a/b/c")).unwrap();
        let events = wait_for(&mut w);
        assert!(!events.is_empty(), "the create arrives");
        let watched = watched(&w);
        for want in ["a", "a/b", "a/b/c"] {
            assert!(
                watched.iter().any(|p| p.ends_with(want)),
                "the watch covers {want}; watched: {watched:?}"
            );
        }
    }

    #[test]
    fn a_directory_moved_into_the_tree_is_watched_all_the_way_down() {
        let root = temp("moved-into");
        let outside = temp("moved-from");
        std::fs::create_dir_all(outside.join("x/y")).unwrap();
        let mut w = InotifyWatch::new(root.to_string_lossy().as_bytes()).expect("the watch opens");
        std::fs::rename(outside.join("x"), root.join("x")).unwrap();
        let events = wait_for(&mut w);
        assert!(!events.is_empty(), "the move arrives");
        let watched = watched(&w);
        for want in ["x", "x/y"] {
            assert!(
                watched.iter().any(|p| p.ends_with(want)),
                "the watch covers {want}; watched: {watched:?}"
            );
        }
    }

    /// Regression: `next_batch` must block until an event arrives instead of busy-spinning.
    #[test]
    fn the_feed_waits_for_a_change_instead_of_answering_nothing() {
        let root = temp("waits");
        let mut w = InotifyWatch::new(root.to_string_lossy().as_bytes()).expect("the watch opens");
        let dir = root.to_path_buf();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            std::fs::write(dir.join("late.txt"), b"x").unwrap();
        });
        let started = std::time::Instant::now();
        let batch = w.next_batch().expect("the feed answers");
        let waited = started.elapsed();
        writer.join().unwrap();
        let events = match batch {
            ChangeBatch::Events(events) => events,
            ChangeBatch::Rescan => panic!("a rescan is not the change this test made"),
        };
        assert!(
            !events.is_empty(),
            "the feed waited and delivered the change"
        );
        assert!(
            waited >= std::time::Duration::from_millis(200),
            "the call waited for the change instead of answering nothing ({waited:?})"
        );
    }

    #[test]
    fn move_out_emits_delete_and_close_write_emits_event() {
        let root = temp("move-out-close");
        let outside = temp("move-out-dst");
        let file = root.join("alpha.txt");
        std::fs::write(&file, b"initial").unwrap();
        let mut w = InotifyWatch::new(root.to_string_lossy().as_bytes()).expect("the watch opens");
        std::fs::write(&file, b"updated").unwrap();
        let write_events = wait_for(&mut w);
        assert!(
            write_events.iter().any(|e| e.name.ends_with("alpha.txt")),
            "close_write must emit an event: {write_events:?}"
        );
        std::fs::rename(&file, outside.join("alpha.txt")).unwrap();
        let move_events = wait_for(&mut w);
        assert!(
            move_events
                .iter()
                .any(|e| e.name.ends_with("alpha.txt") && (e.reason & REASON_DELETE) != 0),
            "move-out must emit REASON_DELETE: {move_events:?}"
        );
    }

    #[test]
    fn coalesce_events_collapses_bursts_and_preserves_renames() {
        let rec = |name: &str, reason: u32| UsnRecord {
            file_reference: 0,
            parent_reference: 0,
            usn: 0,
            reason,
            file_attributes: 0,
            name: String::from(name),
        };
        let coalesced = coalesce_events(alloc::vec![
            rec("/tmp/a.txt", REASON_CREATE),
            rec("/tmp/a.txt", REASON_CREATE),
            rec("/tmp/b.txt", REASON_CREATE),
            rec("/tmp/a.txt", REASON_DELETE),
            rec("/tmp/old.txt", REASON_RENAME_OLD),
            rec("/tmp/new.txt", REASON_RENAME_NEW),
        ]);
        assert_eq!(coalesced.len(), 4);
        assert_eq!(coalesced[0].name, "/tmp/a.txt");
        assert_eq!(coalesced[0].reason, REASON_DELETE);
        assert_eq!(coalesced[1].name, "/tmp/b.txt");
        assert_eq!(coalesced[1].reason, REASON_CREATE);
        assert_eq!(coalesced[2].name, "/tmp/old.txt");
        assert_eq!(coalesced[2].reason, REASON_RENAME_OLD);
        assert_eq!(coalesced[3].name, "/tmp/new.txt");
        assert_eq!(coalesced[3].reason, REASON_RENAME_NEW);
    }

    #[test]
    fn pruning_rules_fs_magic_and_courtesy_budget_behave_safely() {
        for heavy in [
            b".git".as_slice(),
            b"node_modules",
            b"target",
            b".cache",
            b"__pycache__",
        ] {
            assert!(should_skip_watch_dir(heavy), "{heavy:?}");
        }
        for keep in [b"src".as_slice(), b"docs", b"Documents", b"a"] {
            assert!(!should_skip_watch_dir(keep), "{keep:?}");
        }
        assert!(is_unwatchable_fs_magic(0x9fa0)); // proc
        assert!(is_unwatchable_fs_magic(0x6573_5546)); // fuse
        assert!(is_unwatchable_fs_magic(0x0102_1997)); // 9p
        assert!(!is_unwatchable_fs_magic(0x0102_1994)); // tmpfs must remain watchable
        assert!(!is_unwatchable_fs_magic(0xef53)); // ext4
        assert_eq!(courtesy_watch_budget(Some(524_288)), 65_536);
        assert_eq!(courtesy_watch_budget(Some(65_536)), 16_384);
        assert_eq!(courtesy_watch_budget(Some(1_000)), 1_024);
        assert_eq!(courtesy_watch_budget(None), 16_384);
    }

    #[test]
    fn heavy_dirs_are_pruned_during_initial_watch_registration() {
        let root = temp("pruned");
        std::fs::create_dir_all(root.join("src/sub")).unwrap();
        std::fs::create_dir_all(root.join(".git/objects/aa")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg/lib")).unwrap();
        let w = InotifyWatch::new(root.to_string_lossy().as_bytes()).expect("watch opens");
        let list = watched(&w);
        assert!(list.iter().any(|p| p.ends_with("src/sub")), "{list:?}");
        assert!(
            !list.iter().any(|p| p.contains(".git")),
            ".git must be pruned: {list:?}"
        );
        assert!(
            !list.iter().any(|p| p.contains("node_modules")),
            "node_modules must be pruned: {list:?}"
        );
        assert!(w.skipped_dirs() >= 2, "skipped={}", w.skipped_dirs());
        assert!(w.summary().contains("pruned"));
    }

    #[test]
    fn dynamic_heavy_dirs_created_or_moved_in_are_pruned() {
        let root = temp("dyn-pruned");
        let outside = temp("dyn-pruned-src");
        std::fs::create_dir_all(outside.join("node_modules/pkg")).unwrap();
        let mut w = InotifyWatch::new(root.to_string_lossy().as_bytes()).expect("watch opens");
        std::fs::create_dir_all(root.join(".git/objects")).unwrap();
        std::fs::rename(outside.join("node_modules"), root.join("node_modules")).unwrap();
        std::fs::create_dir_all(root.join("keep/sub")).unwrap();
        let _ = wait_for(&mut w);
        let list = watched(&w);
        assert!(list.iter().any(|p| p.ends_with("keep/sub")), "{list:?}");
        assert!(
            !list.iter().any(|p| p.contains(".git")),
            ".git must stay pruned: {list:?}"
        );
        assert!(
            !list.iter().any(|p| p.contains("node_modules")),
            "moved-in node_modules must stay pruned: {list:?}"
        );
        assert!(w.skipped_dirs() >= 2, "skipped={}", w.skipped_dirs());
    }

    #[test]
    fn watch_budget_stops_registration_cleanly_and_reports_cap() {
        let root = temp("budget-cap");
        let w = capped(&root, 2);
        assert_eq!(w.watch_count(), 2);
        assert_eq!(w.watch_budget(), 2);
        assert!(w.limit_reached());
        assert!(
            w.summary().contains("courtesy 25% watch cap reached"),
            "{}",
            w.summary()
        );
    }

    /// A watch that cannot cover the whole tree comes back from a wait
    /// with nothing to say, on its own.
    ///
    /// The folders it could not take are the daemon's to re-list on a
    /// clock, and it can only do that between the feed's answers: a feed
    /// that waits for a change blocks it for good. So the wait is bounded
    /// there — and only there, because a feed that covers the tree has
    /// nothing to come back for.
    #[test]
    fn an_incomplete_watch_comes_back_on_its_own() {
        let root = temp("comes-back");
        let mut w = capped(&root, 2);
        assert!(w.limit_reached(), "the watch is the incomplete kind");
        let (said, heard) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = said.send(
                w.next_batch()
                    .map(|batch| matches!(batch, ChangeBatch::Events(e) if e.is_empty())),
            );
        });
        let answered = heard
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the feed came back from its wait: it blocked for good");
        assert!(
            answered.expect("and with no error"),
            "it came back with nothing to say"
        );
    }

    /// A folder that leaves the tree is gone from the index, and it is
    /// gone from the watch too.
    ///
    /// A watch is on the folder's inode, and the kernel keeps it through
    /// a rename: the folder that moved away is still watched where it is,
    /// and the map names it by where it was. A file created in it
    /// afterwards was reported at a path inside the tree that is not
    /// there any more.
    #[test]
    fn a_folder_that_leaves_the_tree_takes_its_watches_with_it() {
        let root = temp("leaves");
        let outside = temp("leaves-dst");
        std::fs::create_dir_all(root.join("sub/inner")).unwrap();
        let mut w = InotifyWatch::new(root.to_string_lossy().as_bytes()).expect("the watch opens");
        assert_eq!(
            w.watch_count(),
            3,
            "the root, the folder and the folder in it"
        );
        std::fs::rename(root.join("sub"), outside.join("sub")).unwrap();
        let events = wait_for(&mut w);
        assert!(
            events
                .iter()
                .any(|e| e.name.ends_with("/sub") && (e.reason & REASON_DELETE) != 0),
            "the folder is gone from the index: {events:?}"
        );
        // A file is written in the folder, where it is now, a moment
        // from now: a feed that still watched the folder answers with
        // it, at a path inside the tree.
        let moved = outside.to_path_buf();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            std::fs::write(moved.join("sub/late.txt"), b"x").unwrap();
        });
        // What letting the watches go told the kernel comes back as
        // events of its own, and they say nothing.
        let told = w.next_batch().expect("the feed answers");
        let said: Vec<&str> = match &told {
            ChangeBatch::Events(said) => said.iter().map(|e| e.name.as_str()).collect(),
            ChangeBatch::Rescan => alloc::vec!["a rescan"],
        };
        assert!(
            said.is_empty(),
            "nothing is said about a folder that left: {said:?}"
        );
        writer.join().unwrap();
        assert!(
            !w.wait_burst(300),
            "and nothing after the file was written in it either"
        );
        let left = watched(&w);
        assert!(
            !left
                .iter()
                .any(|p| p.ends_with("/sub") || p.contains("/sub/")),
            "no watch names the folder any more: {left:?}"
        );
    }
}
