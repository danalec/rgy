// SPDX-License-Identifier: AGPL-3.0-only

//! Parallel whole-disk enumeration via `getattrlistbulk(2)`.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use rgy_par::sync::{Mutex, OnceCell};

// Hand-declared Darwin constants/ABI (`no_std`, no `libc`).
const ATTR_BIT_MAP_COUNT: u16 = 5;
const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
const ATTR_CMN_NAME: u32 = 0x0000_0001;
const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
const ATTR_CMN_MODTIME: u32 = 0x0000_0400;
const ATTR_CMN_FLAGS: u32 = 0x0004_0000;
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
const ATTR_DIR_ENTRYCOUNT: u32 = 0x0000_0002;
const ATTR_DIR_MOUNTSTATUS: u32 = 0x0000_0004;
const ATTR_DIR_DATALENGTH: u32 = 0x0000_0020;
const ATTR_FILE_DATALENGTH: u32 = 0x0000_0200;

const FSOPT_NOFOLLOW: u64 = 0x0000_0001;

const DIR_MNTSTATUS_MNTPOINT: u32 = 0x0000_0001;
const DIR_MNTSTATUS_TRIGGER: u32 = 0x0000_0002;

const SF_FIRMLINK: u32 = 0x0080_0000;

const O_RDONLY: c_int = 0x0000;
const O_DIRECTORY: c_int = 0x100000;
const O_NOFOLLOW: c_int = 0x0100;
const O_CLOEXEC: c_int = 0x1000000;

const RLIMIT_NOFILE: c_int = 8;

// EPERM indicates missing Full Disk Access.
const EPERM: c_int = 1;

#[repr(C)]
struct Attrlist {
    bitmapcount: u16,
    reserved: u16,
    commonattr: u32,
    volattr: u32,
    dirattr: u32,
    fileattr: u32,
    forkattr: u32,
}

#[repr(C)]
struct Rlimit {
    rlim_cur: u64,
    rlim_max: u64,
}

unsafe extern "C" {
    fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
    fn openat(dirfd: c_int, pathname: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn __error() -> *mut c_int;
    fn getrlimit(resource: c_int, rlim: *mut Rlimit) -> c_int;
    fn setrlimit(resource: c_int, rlim: *const Rlimit) -> c_int;
    fn sched_yield() -> c_int;
    fn getattrlistat(
        fd: c_int,
        path: *const c_char,
        attr_list: *mut Attrlist,
        attr_buf: *mut c_void,
        attr_buf_size: usize,
        options: u64,
    ) -> c_int;
    fn getattrlistbulk(
        dirfd: c_int,
        attr_list: *mut Attrlist,
        attr_buf: *mut c_void,
        attr_buf_size: usize,
        options: u64,
    ) -> c_int;
}

/// Paths never to open (consent-gated folders prompt and block without Full Disk Access).
pub static SKIP: OnceCell<Vec<Vec<u8>>> = OnceCell::new();

/// Directories refused with `EPERM` while `SKIP` is set (e.g. `~/Library/Mail`).
pub static DENIED: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// Entries listed by scans so far: the first scan's progress.
pub static LISTED: AtomicUsize = AtomicUsize::new(0);

pub fn blocked(path: &[u8]) -> bool {
    SKIP.get().is_some_and(|v| {
        v.iter()
            .any(|s| path.starts_with(s) && (path.len() == s.len() || path[s.len()] == b'/'))
    })
}

pub use rgy_discovery::walk::{
    FLAG_MOUNT, KIND_DIR, KIND_FILE, KIND_LINK, KIND_OTHER, Listing, NONE, RawEnt, macos_stat_flags,
};

/// Parse-time hint: parent reported 0 entries (unset on firmlinks; rechecked for grafts).
const MAYBE_EMPTY: u8 = 1 << 7;

/// Per-worker `getattrlistbulk` buffer (256 KiB; no `no_std` `thread_local!`).
const BUF_SIZE: usize = 256 * 1024;

struct Ctx {
    stack: Mutex<Vec<Work>>,
    /// In-flight + queued directories; walk ends only when stack is empty and this is 0.
    pending: AtomicUsize,
    next_id: AtomicU32,
    out: Mutex<Vec<Listing>>,
}

struct Work {
    id: u32,
    /// `None` only for the root (opened by path rather than `openat`).
    parent: Option<Arc<Fd>>,
    name: Vec<u8>,
    /// Set only while `SKIP` is non-empty.
    path: Option<Vec<u8>>,
}

struct Fd(i32);

impl Drop for Fd {
    fn drop(&mut self) {
        unsafe { close(self.0) };
    }
}

struct Worker {
    buf: Vec<u8>,
}

/// Scan `root` recursively. Listing id 0 is `root` itself.
pub fn scan(root: &[u8], threads: usize) -> Vec<Listing> {
    raise_fd_limit();
    let workers = threads.max(1);
    let ctx = Arc::new(Ctx {
        stack: Mutex::new(Vec::new()),
        pending: AtomicUsize::new(0),
        next_id: AtomicU32::new(1),
        out: Mutex::new(Vec::new()),
    });
    ctx.stack.lock().unwrap().push(Work {
        id: 0,
        parent: None,
        name: rgy_discovery::path::cstring(root).unwrap_or_default(),
        path: tracked_path(root),
    });
    ctx.pending.store(1, Ordering::Release);
    rgy_par::each_index_at(
        workers,
        workers,
        || Worker {
            buf: vec![0u8; BUF_SIZE],
        },
        |worker, _| {
            let mut empty_spins = 0u32;
            loop {
                let work = {
                    let mut stack = ctx.stack.lock().unwrap();
                    match stack.pop() {
                        Some(w) => {
                            empty_spins = 0;
                            Some(w)
                        }
                        None => {
                            if ctx.pending.load(Ordering::Acquire) == 0 {
                                break;
                            }
                            None
                        }
                    }
                };
                let Some(work) = work else {
                    // Spin briefly, then yield so excess workers don't starve lock holders.
                    if empty_spins < 8 {
                        empty_spins += 1;
                        core::hint::spin_loop();
                    } else {
                        unsafe { sched_yield() };
                    }
                    continue;
                };
                list_dir(work, &ctx, &mut worker.buf);
            }
        },
    );
    let mut out = ctx.out.lock().unwrap();
    core::mem::take(&mut *out)
}

fn raise_fd_limit() {
    let mut r: Rlimit = unsafe { core::mem::zeroed() };
    unsafe { getrlimit(RLIMIT_NOFILE, &mut r) };
    r.rlim_cur = r.rlim_max.min(65536);
    unsafe { setrlimit(RLIMIT_NOFILE, &r) };
}

/// List a single directory (no recursion).
pub fn list_one(path: &[u8]) -> Option<Listing> {
    if blocked(path) {
        return None;
    }
    let mut l = Listing {
        id: 0,
        names: Vec::new(),
        ents: Vec::new(),
    };
    if !list_into(path, &mut l) {
        return None;
    }
    for e in &mut l.ents {
        e.kind &= !MAYBE_EMPTY;
    }
    Some(l)
}

const OPEN_DIR: c_int = O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;

/// Root omits `O_NOFOLLOW` to match portable walk; children set it to avoid symlink loops.
const OPEN_ROOT: c_int = O_RDONLY | O_DIRECTORY | O_CLOEXEC;

fn tracked_path(root: &[u8]) -> Option<Vec<u8>> {
    SKIP.get()
        .is_some_and(|v| !v.is_empty())
        .then(|| root.to_vec())
}

/// Drops the in-flight directory counter on every return path, including unwinds.
struct PendingGuard<'a>(&'a AtomicUsize);

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Always emits a listing (empty on open failure) so parent `child` links stay valid.
fn list_dir(work: Work, ctx: &Ctx, buf: &mut [u8]) {
    let _guard = PendingGuard(&ctx.pending);
    list_dir_inner(work, ctx, buf);
}

fn list_dir_inner(work: Work, ctx: &Ctx, buf: &mut [u8]) {
    let fd = match &work.parent {
        Some(parent) => unsafe {
            openat(
                parent.0,
                rgy_discovery::path::as_c_ptr(&work.name),
                OPEN_DIR,
            )
        },
        None => unsafe { open(rgy_discovery::path::as_c_ptr(&work.name), OPEN_ROOT) },
    };
    if fd < 0 {
        if work.parent.is_some()
            && unsafe { *__error() } == EPERM
            && let Some(p) = &work.path
        {
            DENIED.lock().unwrap().push(p.clone());
        }
        push(
            Listing {
                id: work.id,
                names: Vec::new(),
                ents: Vec::new(),
            },
            ctx,
        );
        return;
    }
    let me = Arc::new(Fd(fd));
    let mut l = Listing {
        id: work.id,
        names: Vec::new(),
        ents: Vec::new(),
    };
    list_fd(fd, &mut l, buf);
    let mut kids = Vec::new();
    let mut empty = Vec::new();
    for e in l.ents.iter_mut() {
        let maybe_empty = e.kind & MAYBE_EMPTY != 0;
        e.kind &= !MAYBE_EMPTY;
        if e.kind & 3 == KIND_DIR && e.kind & FLAG_MOUNT == 0 {
            let name = &l.names[e.name_off as usize..e.name_off as usize + e.name_len as usize];
            let child_path = work
                .path
                .as_ref()
                .map(|p| rgy_discovery::path::join(p, name));
            if child_path.as_deref().is_some_and(blocked) {
                continue;
            }
            e.child = ctx.next_id.fetch_add(1, Ordering::Relaxed);
            let cname = rgy_discovery::path::cstring(name).unwrap_or_default();
            if maybe_empty && child_path.is_none() && entry_count(fd, &cname) == Some(0) {
                empty.push(e.child);
            } else {
                kids.push((cname, e.child, child_path));
            }
        }
    }
    push(l, ctx);
    for id in empty {
        push(
            Listing {
                id,
                names: Vec::new(),
                ents: Vec::new(),
            },
            ctx,
        );
    }
    // Push children and increment `pending` under the stack lock.
    let mut stack = ctx.stack.lock().unwrap();
    for (name, id, path) in kids {
        stack.push(Work {
            id,
            parent: Some(me.clone()),
            name,
            path,
        });
        ctx.pending.fetch_add(1, Ordering::Relaxed);
    }
}

/// Entries in the directory `name` (in `dir`) resolves to.
fn entry_count(dir: i32, name: &[u8]) -> Option<u32> {
    let mut al: Attrlist = unsafe { core::mem::zeroed() };
    al.bitmapcount = ATTR_BIT_MAP_COUNT;
    al.dirattr = ATTR_DIR_ENTRYCOUNT;
    let mut b = [0u32; 2];
    let r = unsafe {
        getattrlistat(
            dir,
            rgy_discovery::path::as_c_ptr(name),
            &raw mut al,
            b.as_mut_ptr().cast(),
            8,
            FSOPT_NOFOLLOW,
        )
    };
    (r == 0).then_some(b[1])
}

fn push(l: Listing, ctx: &Ctx) {
    LISTED.fetch_add(l.ents.len(), Ordering::Relaxed);
    ctx.out.lock().unwrap().push(l);
}

fn rd32_at(b: &[u8], at: usize) -> Option<u32> {
    crate::record::word32(b, at)
}

fn rd64_at(b: &[u8], at: usize) -> Option<u64> {
    crate::record::word64(b, at)
}

/// Returns false if the directory could not be opened.
fn list_into(path: &[u8], l: &mut Listing) -> bool {
    let Some(cpath) = rgy_discovery::path::cstring(path) else {
        return false;
    };
    let fd = unsafe { open(rgy_discovery::path::as_c_ptr(&cpath), OPEN_DIR) };
    if fd < 0 {
        return false;
    }
    let mut buf = vec![0u8; BUF_SIZE];
    list_fd(fd, l, &mut buf);
    unsafe { close(fd) };
    true
}

fn list_fd(fd: i32, l: &mut Listing, buf: &mut [u8]) {
    let mut al: Attrlist = unsafe { core::mem::zeroed() };
    al.bitmapcount = ATTR_BIT_MAP_COUNT;
    al.commonattr = ATTR_CMN_RETURNED_ATTRS
        | ATTR_CMN_NAME
        | ATTR_CMN_ERROR
        | ATTR_CMN_OBJTYPE
        | ATTR_CMN_MODTIME
        | ATTR_CMN_FLAGS;
    al.dirattr = ATTR_DIR_ENTRYCOUNT | ATTR_DIR_MOUNTSTATUS | ATTR_DIR_DATALENGTH;
    al.fileattr = ATTR_FILE_DATALENGTH;
    loop {
        let n = unsafe { getattrlistbulk(fd, &mut al, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n <= 0 {
            break;
        }
        // Pre-size exactly (8M entries' growth slack costs ~150 MB at peak).
        let recs = crate::record::records(buf, n as usize);
        let mut bytes = 0usize;
        for &(start, end) in &recs {
            let (b, common) = (&buf[start..end], rd32_at(buf, start + 4).unwrap_or(0));
            if common & ATTR_CMN_NAME != 0 {
                let f = if common & ATTR_CMN_ERROR != 0 { 28 } else { 24 };
                if let Some(nlen) = rd32_at(b, f + 4) {
                    bytes += (nlen as usize).saturating_sub(1);
                }
            }
        }
        l.ents.reserve_exact(recs.len());
        l.names.reserve_exact(bytes);
        for &(start, end) in &recs {
            parse_entry(&buf[start..end], l);
        }
    }
}

fn parse_entry(b: &[u8], l: &mut Listing) {
    let Some(common) = rd32_at(b, 4) else {
        return;
    };
    let dirattr = rd32_at(b, 12).unwrap_or(0);
    let fileattr = rd32_at(b, 16).unwrap_or(0);
    let mut f = 24;
    // `ATTR_CMN_ERROR` precedes name when set (`bsd/vfs/vfs_attrlist.c`).
    let mut error = 0u32;
    if common & ATTR_CMN_ERROR != 0 {
        let Some(e) = rd32_at(b, f) else {
            return;
        };
        error = e;
        f += 4;
    }
    if error != 0 {
        return;
    }
    if common & ATTR_CMN_NAME == 0 {
        return;
    }
    // Name offset is signed relative to the attribute; reject negative/OOB offsets.
    let Some(off) = rd32_at(b, f).map(|v| v as i32 as isize) else {
        return;
    };
    let Some(nlen) = rd32_at(b, f + 4).map(|v| v as usize) else {
        return;
    };
    let Some(start) = (f as isize).checked_add(off).filter(|&s| s >= 0) else {
        return;
    };
    let start = start as usize;
    let Some(end) = start.checked_add(nlen.saturating_sub(1)) else {
        return;
    };
    let Some(name) = b.get(start..end) else {
        return;
    };
    f += 8;
    let mut kind = KIND_OTHER;
    if common & ATTR_CMN_OBJTYPE != 0 {
        let Some(t) = rd32_at(b, f) else {
            return;
        };
        kind = match t {
            1 => KIND_FILE,
            2 => KIND_DIR,
            5 => KIND_LINK,
            _ => KIND_OTHER,
        };
        f += 4;
    }
    let mut mtime = 0u32;
    if common & ATTR_CMN_MODTIME != 0 {
        let Some(t) = rd64_at(b, f) else {
            return;
        };
        mtime = (t as i64).clamp(0, u32::MAX as i64) as u32;
        f += 16;
    }
    let mut flags = 0;
    if common & ATTR_CMN_FLAGS != 0 {
        let Some(fl) = rd32_at(b, f) else {
            return;
        };
        flags = fl;
        kind |= macos_stat_flags(flags);
        f += 4;
    }
    if dirattr & ATTR_DIR_ENTRYCOUNT != 0 {
        let Some(count) = rd32_at(b, f) else {
            return;
        };
        if count == 0 && flags & SF_FIRMLINK == 0 {
            kind |= MAYBE_EMPTY;
        }
        f += 4;
    }
    if dirattr & ATTR_DIR_MOUNTSTATUS != 0 {
        let Some(mnt) = rd32_at(b, f) else {
            return;
        };
        if mnt & (DIR_MNTSTATUS_MNTPOINT | DIR_MNTSTATUS_TRIGGER) != 0 {
            kind |= FLAG_MOUNT;
        }
        f += 4;
    }
    // Attribute groups follow fixed order: common, dir (dirs only), file (non-dirs only).
    let mut dir_size = None;
    if dirattr & ATTR_DIR_DATALENGTH != 0 {
        let Some(s) = rd64_at(b, f) else {
            return;
        };
        dir_size = Some(s);
        f += 8;
    }
    let mut file_size = None;
    if fileattr & ATTR_FILE_DATALENGTH != 0 {
        let Some(s) = rd64_at(b, f) else {
            return;
        };
        file_size = Some(s);
    }
    let size = dir_size.or(file_size).unwrap_or(0);
    if name.is_empty() || name.len() > u16::MAX as usize {
        return;
    }
    l.ents.push(RawEnt {
        name_off: l.names.len() as u32,
        name_len: name.len() as u16,
        kind,
        size,
        mtime,
        child: NONE,
    });
    l.names.extend_from_slice(name);
}
