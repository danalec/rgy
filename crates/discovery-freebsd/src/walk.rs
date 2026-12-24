// SPDX-License-Identifier: AGPL-3.0-only

//! `getdirentries` bulk walk with `fstatat` for size/mtime and `offset_of!`

use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_long};
use core::mem::offset_of;

use rgy_discovery::path;
use rgy_discovery::walk::{
    KIND_DIR, KIND_FILE, KIND_LINK, KIND_OTHER, Listing, NONE, RawEnt, blocked,
};

pub struct FreeBsdSource {
    pub root: Vec<u8>,
}

impl rgy_discovery::Source for FreeBsdSource {
    fn enumerate(&self) -> Result<Vec<Listing>, String> {
        Ok(scan(&self.root))
    }
}

/// FreeBSD 12+ `struct dirent` (`sys/sys/dirent.h`); `d_name` must remain last.
#[repr(C)]
struct Dirent {
    d_fileno: u64,
    d_off: i64,
    d_reclen: u16,
    d_type: u8,
    d_pad0: u8,
    d_namlen: u16,
    d_pad1: u16,
    d_name: [c_char; 256],
}

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

/// FreeBSD 12/15 `struct stat` (224 bytes; `nlink_t` is 64-bit, `blksize_t` 32-bit;
#[repr(C)]
struct Stat {
    st_dev: u64,
    st_ino: u64,
    st_nlink: u64,
    st_mode: u16,
    st_bsdflags: i16,
    st_uid: u32,
    st_gid: u32,
    st_padding1: i32,
    st_rdev: u64,
    st_atim: Timespec,
    st_mtim: Timespec,
    st_ctim: Timespec,
    st_birthtim: Timespec,
    st_size: i64,
    st_blocks: i64,
    st_blksize: i32,
    st_flags: u32,
    st_gen: u64,
    st_filerev: u64,
    st_spare: [u64; 9],
}

// `d_reclen` is 8-aligned; scan `d_name` for NUL instead of trusting `d_namlen`.
const OFF_RECLEN: usize = offset_of!(Dirent, d_reclen);
const OFF_TYPE: usize = offset_of!(Dirent, d_type);
const OFF_NAME: usize = offset_of!(Dirent, d_name);

const O_RDONLY: c_int = 0x0000;
const O_DIRECTORY: c_int = 0x0002_0000;
const O_NOFOLLOW: c_int = 0x0000_0100;

const S_IFMT: u16 = 0o170000;
const S_IFDIR: u16 = 0o040000;
const S_IFREG: u16 = 0o100000;
const S_IFLNK: u16 = 0o120000;
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;
const DT_LNK: u8 = 10;

// Hand-declared FreeBSD ABI (`no_std`, no `libc`).
const AT_SYMLINK_NOFOLLOW: c_int = 0x0200;

unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn fstatat(dirfd: c_int, path: *const c_char, buf: *mut Stat, flag: c_int) -> c_int;
    fn getdirentries(fd: c_int, buf: *mut c_char, nbytes: c_int, basep: *mut c_long) -> isize;
}

/// List one directory via `getdirentries`; falls back to `d_type` when mode is unknown.
fn list_dir(dir: &[u8], follow: bool, buf: &mut [u8]) -> Option<Listing> {
    let c = path::cstring(dir)?;
    // Follow symlinked root to match portable walk; refuse symlinked children to avoid loops.
    let flags = if follow {
        O_RDONLY | O_DIRECTORY
    } else {
        O_RDONLY | O_DIRECTORY | O_NOFOLLOW
    };
    let fd = unsafe { open(path::as_c_ptr(&c), flags) };
    if fd < 0 {
        return None;
    }
    let mut names: Vec<u8> = Vec::new();
    let mut ents: Vec<RawEnt> = Vec::new();
    // `getdirentries` cursor (`long *`).
    let mut base: c_long = 0;
    loop {
        let n = unsafe {
            getdirentries(
                fd,
                buf.as_mut_ptr() as *mut c_char,
                buf.len() as c_int,
                &mut base,
            )
        };
        if n <= 0 {
            break;
        }
        let mut off = 0usize;
        while off + OFF_NAME < n as usize {
            let reclen =
                u16::from_ne_bytes([buf[off + OFF_RECLEN], buf[off + OFF_RECLEN + 1]]) as usize;
            if reclen <= OFF_NAME || off + reclen > n as usize {
                break;
            }
            let kind_byte = buf[off + OFF_TYPE];
            let raw = &buf[off + OFF_NAME..off + reclen];
            let Some(z) = raw.iter().position(|&b| b == 0).filter(|&z| z > 0) else {
                off += reclen;
                continue;
            };
            off += reclen;
            let name = &raw[..z];
            if name == b"." || name == b".." {
                continue;
            }

            let mut st: Stat = unsafe { core::mem::zeroed() };
            if unsafe {
                fstatat(
                    fd,
                    raw.as_ptr().cast::<c_char>(),
                    &mut st,
                    AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                continue;
            }
            let m = st.st_mode & S_IFMT;
            let kind = if m == S_IFLNK {
                KIND_LINK
            } else if m == S_IFDIR {
                KIND_DIR
            } else if m == S_IFREG {
                KIND_FILE
            } else {
                // Prefer the stat over d_type when they could disagree.
                match kind_byte {
                    DT_LNK => KIND_LINK,
                    DT_DIR => KIND_DIR,
                    DT_REG => KIND_FILE,
                    _ => KIND_OTHER,
                }
            };

            let name_off = names.len() as u32;
            names.extend_from_slice(name);
            ents.push(RawEnt {
                name_off,
                name_len: name.len().min(u16::MAX as usize) as u16,
                kind,
                size: st.st_size as u64,
                mtime: st.st_mtim.tv_sec.clamp(0, u32::MAX as i64) as u32,
                child: NONE,
            });
        }
    }
    unsafe {
        close(fd);
    }
    Some(Listing { id: 0, names, ents })
}

/// `(dir_path, parent (listing_idx, ent_idx) slot to patch with child id)`.
type Frame = (Vec<u8>, Option<(usize, usize)>);

/// DFS walk matching [`rgy_discovery::walk::scan`] (listing 0 = `root`'s children).
pub fn scan(root: &[u8]) -> Vec<Listing> {
    let mut out: Vec<Listing> = Vec::new();
    let mut next_id = 1u32;
    let mut buf = alloc::vec![0u8; 64 * 1024];
    let mut stack: Vec<Frame> = alloc::vec![(root.to_vec(), None)];
    while let Some((dir, fix)) = stack.pop() {
        if blocked(&dir) {
            continue;
        }
        let Some(mut listing) = list_dir(&dir, fix.is_none(), &mut buf) else {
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
        let mut kids: Vec<(Vec<u8>, usize)> = Vec::new();
        for (ei, ent) in listing.ents.iter().enumerate() {
            if ent.kind == KIND_DIR {
                let name = &listing.names
                    [ent.name_off as usize..(ent.name_off + ent.name_len as u32) as usize];
                kids.push((path::join(&dir, name), ei));
            }
        }
        let li = out.len();
        out.push(listing);
        for (d, ei) in kids.into_iter().rev() {
            stack.push((d, Some((li, ei))));
        }
    }
    out
}
