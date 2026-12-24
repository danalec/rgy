// SPDX-License-Identifier: AGPL-3.0-only

//! Linux `fanotify` FID-based filesystem watch (`#![no_std]`).
//!
//! Uses `FAN_REPORT_DFID_NAME` + `FAN_MARK_FILESYSTEM` with a single kernel mark
//! across the watched filesystem rather than allocating one inotify descriptor
//! per folder. When the kernel refuses `fanotify` (for instance in an
//! unprivileged user namespace without `CAP_SYS_ADMIN`), [`FanotifyWatch::new`]
//! returns an error so callers fall back cleanly to `InotifyWatch`.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem::size_of;

use rgy_discovery::path;
use rgy_discovery::{
    ChangeBatch, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE, USN_REASON_RENAME_NEW_NAME,
    USN_REASON_RENAME_OLD_NAME, UsnRecord, Watch,
};

use crate::watch::coalesce_events;

mod sys {
    use core::ffi::{c_char, c_int, c_long, c_void};

    pub(super) const AT_FDCWD: c_int = -100;
    pub(super) const O_RDONLY: c_int = 0;
    pub(super) const O_CLOEXEC: c_int = 0o2_000_000;

    #[cfg(target_arch = "x86_64")]
    pub(super) const O_DIRECTORY: c_int = 0o200_000;
    #[cfg(target_arch = "aarch64")]
    pub(super) const O_DIRECTORY: c_int = 0o40_000;
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    pub(super) const O_DIRECTORY: c_int = 0o200_000;

    pub(super) const FAN_CLOEXEC: u32 = 0x0000_0001;
    pub(super) const FAN_NONBLOCK: u32 = 0x0000_0002;
    pub(super) const FAN_CLASS_NOTIF: u32 = 0x0000_0000;
    pub(super) const FAN_REPORT_DIR_FID: u32 = 0x0000_0400;
    pub(super) const FAN_REPORT_NAME: u32 = 0x0000_0800;
    pub(super) const FAN_REPORT_DFID_NAME: u32 = FAN_REPORT_DIR_FID | FAN_REPORT_NAME;

    pub(super) const FAN_MARK_ADD: u32 = 0x0000_0001;
    pub(super) const FAN_MARK_FILESYSTEM: u32 = 0x0000_0100;

    pub(super) const FAN_CLOSE_WRITE: u64 = 0x0000_0008;
    pub(super) const FAN_MOVED_FROM: u64 = 0x0000_0040;
    pub(super) const FAN_MOVED_TO: u64 = 0x0000_0080;
    pub(super) const FAN_CREATE: u64 = 0x0000_0100;
    pub(super) const FAN_DELETE: u64 = 0x0000_0200;
    pub(super) const FAN_Q_OVERFLOW: u64 = 0x0000_4000;
    pub(super) const FAN_ONDIR: u64 = 0x4000_0000;

    pub(super) const FAN_EVENT_INFO_TYPE_DFID_NAME: u8 = 2;
    pub(super) const FANOTIFY_METADATA_VERSION: u8 = 3;

    pub(super) const POLLIN: i16 = 0x1;
    pub(super) const EINTR: c_int = 4;
    pub(super) const EAGAIN: c_int = 11;
    pub(super) const EWOULDBLOCK: c_int = EAGAIN;

    #[cfg(target_arch = "x86_64")]
    pub(super) const SYS_FANOTIFY_INIT: c_long = 300;
    #[cfg(target_arch = "x86_64")]
    pub(super) const SYS_FANOTIFY_MARK: c_long = 301;
    #[cfg(target_arch = "x86_64")]
    pub(super) const SYS_OPEN_BY_HANDLE_AT: c_long = 304;

    #[cfg(any(
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64"
    ))]
    pub(super) const SYS_FANOTIFY_INIT: c_long = 262;
    #[cfg(any(
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64"
    ))]
    pub(super) const SYS_FANOTIFY_MARK: c_long = 263;
    #[cfg(any(
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64"
    ))]
    pub(super) const SYS_OPEN_BY_HANDLE_AT: c_long = 265;

    #[cfg(target_arch = "s390x")]
    pub(super) const SYS_FANOTIFY_INIT: c_long = 332;
    #[cfg(target_arch = "s390x")]
    pub(super) const SYS_FANOTIFY_MARK: c_long = 333;
    #[cfg(target_arch = "s390x")]
    pub(super) const SYS_OPEN_BY_HANDLE_AT: c_long = 336;

    #[cfg(target_arch = "powerpc64")]
    pub(super) const SYS_FANOTIFY_INIT: c_long = 323;
    #[cfg(target_arch = "powerpc64")]
    pub(super) const SYS_FANOTIFY_MARK: c_long = 324;
    #[cfg(target_arch = "powerpc64")]
    pub(super) const SYS_OPEN_BY_HANDLE_AT: c_long = 346;

    #[cfg(target_arch = "mips64")]
    pub(super) const SYS_FANOTIFY_INIT: c_long = 5295;
    #[cfg(target_arch = "mips64")]
    pub(super) const SYS_FANOTIFY_MARK: c_long = 5296;
    #[cfg(target_arch = "mips64")]
    pub(super) const SYS_OPEN_BY_HANDLE_AT: c_long = 5299;

    #[cfg(target_arch = "sparc64")]
    pub(super) const SYS_FANOTIFY_INIT: c_long = 329;
    #[cfg(target_arch = "sparc64")]
    pub(super) const SYS_FANOTIFY_MARK: c_long = 330;
    #[cfg(target_arch = "sparc64")]
    pub(super) const SYS_OPEN_BY_HANDLE_AT: c_long = 333;

    #[repr(C)]
    pub(super) struct PollFd {
        pub(super) fd: c_int,
        pub(super) events: i16,
        pub(super) revents: i16,
    }

    unsafe extern "C" {
        pub(super) fn open(pathname: *const c_char, flags: c_int, ...) -> c_int;
        pub(super) fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        pub(super) fn close(fd: c_int) -> c_int;
        pub(super) fn poll(fds: *mut PollFd, nfds: core::ffi::c_ulong, timeout: c_int) -> c_int;
        pub(super) fn readlink(pathname: *const c_char, buf: *mut u8, bufsiz: usize) -> isize;
        pub(super) fn syscall(number: c_long, ...) -> c_long;
        pub(super) fn __errno_location() -> *mut c_int;
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct FanotifyEventMetadata {
    pub(crate) event_len: u32,
    pub(crate) vers: u8,
    pub(crate) reserved: u8,
    pub(crate) metadata_len: u16,
    pub(crate) mask: u64,
    pub(crate) fd: i32,
    pub(crate) pid: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct FanotifyEventInfoHeader {
    pub(crate) info_type: u8,
    pub(crate) pad: u8,
    pub(crate) len: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct FileHandleHeader {
    pub(crate) handle_bytes: u32,
    pub(crate) handle_type: i32,
}

const _: () = assert!(size_of::<FanotifyEventMetadata>() == 24);
const _: () = assert!(size_of::<FanotifyEventInfoHeader>() == 4);
const _: () = assert!(size_of::<FileHandleHeader>() == 8);

const FSID_LEN: usize = 8;

pub(crate) enum FanotifyBatch {
    Rescan,
    Events(Vec<UsnRecord>),
}

/// Whether `path` sits at or inside `root`.
pub(crate) fn under_root(path_bytes: &[u8], root: &[u8]) -> bool {
    let trimmed = if root == b"/" {
        b"/".as_slice()
    } else {
        let mut end = root.len();
        while end > 1 && root[end - 1] == b'/' {
            end -= 1;
        }
        &root[..end]
    };
    if trimmed == b"/" {
        return path_bytes.starts_with(b"/");
    }
    path_bytes == trimmed
        || (path_bytes.starts_with(trimmed) && path_bytes.get(trimmed.len()) == Some(&b'/'))
}

/// Decode a raw `fanotify` buffer into `FanotifyBatch`.
pub(crate) fn parse_fanotify_events<F>(buf: &[u8], mut resolve_dir: F) -> FanotifyBatch
where
    F: FnMut(&[u8], &[u8]) -> Option<Vec<u8>>,
{
    let mut events = Vec::new();
    let mut off = 0usize;
    while off + size_of::<FanotifyEventMetadata>() <= buf.len() {
        let meta = unsafe {
            core::ptr::read_unaligned(buf[off..].as_ptr().cast::<FanotifyEventMetadata>())
        };
        if meta.vers != sys::FANOTIFY_METADATA_VERSION {
            break;
        }
        let event_len = meta.event_len as usize;
        let meta_len = meta.metadata_len as usize;
        if event_len < meta_len
            || meta_len < size_of::<FanotifyEventMetadata>()
            || off + event_len > buf.len()
        {
            break;
        }
        if meta.mask & sys::FAN_Q_OVERFLOW != 0 {
            return FanotifyBatch::Rescan;
        }
        let event_end = off + event_len;
        let mut info_off = off + meta_len;
        while info_off + size_of::<FanotifyEventInfoHeader>() <= event_end {
            let hdr = unsafe {
                core::ptr::read_unaligned(
                    buf[info_off..].as_ptr().cast::<FanotifyEventInfoHeader>(),
                )
            };
            let info_len = hdr.len as usize;
            if info_len < size_of::<FanotifyEventInfoHeader>() || info_off + info_len > event_end {
                break;
            }
            let info_end = info_off + info_len;
            if hdr.info_type == sys::FAN_EVENT_INFO_TYPE_DFID_NAME {
                let fsid_off = info_off + size_of::<FanotifyEventInfoHeader>();
                let fh_off = fsid_off + FSID_LEN;
                if fh_off + size_of::<FileHandleHeader>() <= info_end {
                    let fh = unsafe {
                        core::ptr::read_unaligned(buf[fh_off..].as_ptr().cast::<FileHandleHeader>())
                    };
                    let handle_end = fh_off
                        .saturating_add(size_of::<FileHandleHeader>())
                        .saturating_add(fh.handle_bytes as usize);
                    if handle_end <= info_end {
                        let fsid = &buf[fsid_off..fh_off];
                        let handle_slice = &buf[fh_off..handle_end];
                        let raw_name = &buf[handle_end..info_end];
                        let name_len = raw_name
                            .iter()
                            .position(|&b| b == 0)
                            .unwrap_or(raw_name.len());
                        let name = &raw_name[..name_len];
                        if let Some(dir) = resolve_dir(fsid, handle_slice) {
                            let full = if name.is_empty() {
                                dir
                            } else {
                                path::join(&dir, name)
                            };
                            push_mask_events(meta.mask, &full, &mut events);
                        }
                    }
                }
            }
            info_off = info_end;
        }
        off = event_end;
    }
    FanotifyBatch::Events(events)
}

fn push_mask_events(mask: u64, full: &[u8], events: &mut Vec<UsnRecord>) {
    let make = |reason| UsnRecord {
        file_reference: 0,
        parent_reference: 0,
        usn: 0,
        reason,
        file_attributes: 0,
        name: String::from_utf8_lossy(full).into_owned(),
    };
    if mask & (sys::FAN_CREATE | sys::FAN_CLOSE_WRITE) != 0 {
        events.push(make(USN_REASON_FILE_CREATE));
    }
    if mask & sys::FAN_DELETE != 0 {
        events.push(make(USN_REASON_FILE_DELETE));
    }
    if mask & sys::FAN_MOVED_FROM != 0 {
        events.push(make(USN_REASON_RENAME_OLD_NAME));
    }
    if mask & sys::FAN_MOVED_TO != 0 {
        events.push(make(USN_REASON_RENAME_NEW_NAME));
    }
}

#[repr(C, align(8))]
struct AlignedHandle([u8; 256]);

pub struct FanotifyWatch {
    fan_fd: i32,
    mount_fd: i32,
    root: Vec<u8>,
    handle_cache: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl FanotifyWatch {
    /// Open a filesystem-wide `fanotify` FID watch rooted at `root`.
    pub fn new(root: &[u8]) -> Result<Self, String> {
        let Some(c_root) = path::cstring(root) else {
            return Err("invalid root path".into());
        };
        let mount_fd = unsafe {
            sys::open(
                c_root.as_ptr().cast(),
                sys::O_RDONLY | sys::O_DIRECTORY | sys::O_CLOEXEC,
            )
        };
        if mount_fd < 0 {
            let errno = unsafe { *sys::__errno_location() };
            return Err(format!("open root for fanotify failed: errno {errno}"));
        }
        let fan_fd = unsafe {
            sys::syscall(
                sys::SYS_FANOTIFY_INIT,
                (sys::FAN_CLOEXEC
                    | sys::FAN_NONBLOCK
                    | sys::FAN_CLASS_NOTIF
                    | sys::FAN_REPORT_DFID_NAME) as core::ffi::c_ulong,
                sys::O_RDONLY as core::ffi::c_ulong,
            ) as i32
        };
        if fan_fd < 0 {
            let errno = unsafe { *sys::__errno_location() };
            unsafe {
                sys::close(mount_fd);
            }
            return Err(format!("fanotify_init failed: errno {errno}"));
        }
        let mask = sys::FAN_CREATE
            | sys::FAN_DELETE
            | sys::FAN_MOVED_FROM
            | sys::FAN_MOVED_TO
            | sys::FAN_CLOSE_WRITE
            | sys::FAN_ONDIR;
        let rc = unsafe {
            sys::syscall(
                sys::SYS_FANOTIFY_MARK,
                fan_fd as core::ffi::c_long,
                (sys::FAN_MARK_ADD | sys::FAN_MARK_FILESYSTEM) as core::ffi::c_ulong,
                mask,
                sys::AT_FDCWD as core::ffi::c_long,
                c_root.as_ptr().cast::<core::ffi::c_char>(),
            )
        };
        if rc < 0 {
            let errno = unsafe { *sys::__errno_location() };
            unsafe {
                sys::close(fan_fd);
                sys::close(mount_fd);
            }
            return Err(format!("fanotify_mark failed: errno {errno}"));
        }
        Ok(FanotifyWatch {
            fan_fd,
            mount_fd,
            root: root.to_vec(),
            handle_cache: BTreeMap::new(),
        })
    }

    fn wait_readable(&self) -> Result<(), String> {
        loop {
            let mut fds = sys::PollFd {
                fd: self.fan_fd,
                events: sys::POLLIN,
                revents: 0,
            };
            let ready = unsafe { sys::poll(&mut fds, 1, -1) };
            if ready > 0 {
                return Ok(());
            }
            if ready == 0 {
                continue;
            }
            let errno = unsafe { *sys::__errno_location() };
            if errno == sys::EINTR {
                continue;
            }
            return Err(format!("fanotify poll: errno {errno}"));
        }
    }

    fn wait_burst(&self, timeout_ms: i32) -> bool {
        let mut fds = sys::PollFd {
            fd: self.fan_fd,
            events: sys::POLLIN,
            revents: 0,
        };
        unsafe { sys::poll(&mut fds, 1, timeout_ms) > 0 }
    }
}

fn resolve_dir_handle(
    mount_fd: i32,
    root: &[u8],
    handle_cache: &mut BTreeMap<Vec<u8>, Vec<u8>>,
    handle_slice: &[u8],
) -> Option<Vec<u8>> {
    if let Some(cached) = handle_cache.get(handle_slice) {
        return Some(cached.clone());
    }
    if handle_slice.len() > 256 {
        return None;
    }
    let mut aligned = AlignedHandle([0u8; 256]);
    aligned.0[..handle_slice.len()].copy_from_slice(handle_slice);
    let dir_fd = unsafe {
        sys::syscall(
            sys::SYS_OPEN_BY_HANDLE_AT,
            mount_fd as core::ffi::c_long,
            aligned.0.as_ptr(),
            (sys::O_RDONLY | sys::O_DIRECTORY | sys::O_CLOEXEC) as core::ffi::c_long,
        ) as i32
    };
    if dir_fd < 0 {
        return None;
    }
    let proc_path = format!("/proc/self/fd/{dir_fd}\0");
    let mut link_buf = [0u8; 4096];
    let len = unsafe {
        sys::readlink(
            proc_path.as_ptr().cast(),
            link_buf.as_mut_ptr(),
            link_buf.len(),
        )
    };
    unsafe {
        sys::close(dir_fd);
    }
    if len <= 0 {
        return None;
    }
    let raw_dir = &link_buf[..len as usize];
    let dir = raw_dir.strip_suffix(b" (deleted)").unwrap_or(raw_dir);
    if !under_root(dir, root) {
        return None;
    }
    if handle_cache.len() >= 4096 {
        handle_cache.clear();
    }
    handle_cache.insert(handle_slice.to_vec(), dir.to_vec());
    Some(dir.to_vec())
}

impl Watch for FanotifyWatch {
    fn next_batch(&mut self) -> Result<ChangeBatch, String> {
        let mut buf = alloc::vec![0u8; 64 * 1024];
        let mut events = Vec::new();
        let mut burst_rounds = 0u8;
        self.wait_readable()?;
        loop {
            let n = unsafe { sys::read(self.fan_fd, buf.as_mut_ptr().cast(), buf.len()) };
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
                return Err(format!("fanotify read: errno {errno}"));
            }
            if n == 0 {
                break;
            }
            let slice = &buf[..n as usize];
            let mut dir_mutated = false;
            let mut off = 0usize;
            while off + size_of::<FanotifyEventMetadata>() <= slice.len() {
                let meta = unsafe {
                    core::ptr::read_unaligned(slice[off..].as_ptr().cast::<FanotifyEventMetadata>())
                };
                if (meta.mask & sys::FAN_ONDIR) != 0
                    && (meta.mask & (sys::FAN_MOVED_FROM | sys::FAN_MOVED_TO | sys::FAN_DELETE))
                        != 0
                {
                    dir_mutated = true;
                }
                let elen = meta.event_len as usize;
                if elen < size_of::<FanotifyEventMetadata>() || off + elen > slice.len() {
                    break;
                }
                off += elen;
            }
            if dir_mutated {
                self.handle_cache.clear();
            }
            let root = &self.root;
            let mount_fd = self.mount_fd;
            let handle_cache = &mut self.handle_cache;
            match parse_fanotify_events(slice, |_, handle| {
                resolve_dir_handle(mount_fd, root, handle_cache, handle)
            }) {
                FanotifyBatch::Rescan => return Ok(ChangeBatch::Rescan),
                FanotifyBatch::Events(batch) => events.extend(batch),
            }
        }
        Ok(ChangeBatch::Events(coalesce_events(events)))
    }
}

impl Drop for FanotifyWatch {
    fn drop(&mut self) {
        unsafe {
            sys::close(self.fan_fd);
            sys::close(self.mount_fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_dfid_name_event(out: &mut Vec<u8>, mask: u64, f_handle: &[u8], name: &[u8]) {
        let fh_len = size_of::<FileHandleHeader>() + f_handle.len();
        let info_len = size_of::<FanotifyEventInfoHeader>() + FSID_LEN + fh_len + name.len() + 1;
        let event_len = size_of::<FanotifyEventMetadata>() + info_len;
        out.extend_from_slice(&(event_len as u32).to_ne_bytes());
        out.push(sys::FANOTIFY_METADATA_VERSION);
        out.push(0);
        out.extend_from_slice(&(size_of::<FanotifyEventMetadata>() as u16).to_ne_bytes());
        out.extend_from_slice(&mask.to_ne_bytes());
        out.extend_from_slice(&(-1i32).to_ne_bytes());
        out.extend_from_slice(&1234i32.to_ne_bytes());

        out.push(sys::FAN_EVENT_INFO_TYPE_DFID_NAME);
        out.push(0);
        out.extend_from_slice(&(info_len as u16).to_ne_bytes());
        out.extend_from_slice(&[1u8; FSID_LEN]);
        out.extend_from_slice(&(f_handle.len() as u32).to_ne_bytes());
        out.extend_from_slice(&1i32.to_ne_bytes());
        out.extend_from_slice(f_handle);
        out.extend_from_slice(name);
        out.push(0);
    }

    #[test]
    fn parses_synthetic_dfid_name_events_and_overflow() {
        let mut raw = Vec::new();
        push_dfid_name_event(
            &mut raw,
            sys::FAN_CREATE | sys::FAN_CLOSE_WRITE,
            &[9, 8],
            b"new.txt",
        );
        push_dfid_name_event(&mut raw, sys::FAN_DELETE, &[9, 8], b"old.txt");
        push_dfid_name_event(&mut raw, sys::FAN_MOVED_FROM, &[9, 8], b"before.txt");
        push_dfid_name_event(&mut raw, sys::FAN_MOVED_TO, &[9, 8], b"after.txt");

        let FanotifyBatch::Events(evs) =
            parse_fanotify_events(&raw, |_, _| Some(b"/watch/dir".to_vec()))
        else {
            panic!("expected Events");
        };
        assert_eq!(evs.len(), 4);
        assert_eq!(evs[0].name, "/watch/dir/new.txt");
        assert_eq!(evs[0].reason, USN_REASON_FILE_CREATE);
        assert_eq!(evs[1].name, "/watch/dir/old.txt");
        assert_eq!(evs[1].reason, USN_REASON_FILE_DELETE);
        assert_eq!(evs[2].name, "/watch/dir/before.txt");
        assert_eq!(evs[2].reason, USN_REASON_RENAME_OLD_NAME);
        assert_eq!(evs[3].name, "/watch/dir/after.txt");
        assert_eq!(evs[3].reason, USN_REASON_RENAME_NEW_NAME);

        let mut overflow = Vec::new();
        push_dfid_name_event(&mut overflow, sys::FAN_Q_OVERFLOW, &[1], b"x");
        assert!(matches!(
            parse_fanotify_events(&overflow, |_, _| Some(b"/watch/dir".to_vec())),
            FanotifyBatch::Rescan
        ));
    }

    #[test]
    fn under_root_checks_path_boundaries() {
        assert!(under_root(b"/home/user/docs", b"/home/user"));
        assert!(under_root(b"/home/user", b"/home/user/"));
        assert!(!under_root(b"/home/user2/docs", b"/home/user"));
        assert!(under_root(b"/etc/hosts", b"/"));
    }
}
