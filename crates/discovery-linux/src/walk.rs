// SPDX-License-Identifier: AGPL-3.0-only

//! Sequential DFS `getdents64` bulk walk (`no_std`, no `libc`). Paths are raw

use alloc::string::String;
use alloc::vec::Vec;

use core::ffi::c_long;

use rgy_discovery::path;
use rgy_discovery::walk::{
    Cancel, Cancelled, KIND_DIR, KIND_FILE, KIND_LINK, KIND_OTHER, Listing, NONE, Progress, RawEnt,
    blocked,
};

pub(crate) mod sys {
    use core::ffi::{c_char, c_int, c_long};

    pub(crate) const O_RDONLY: c_int = 0;
    /// Arch-specific `O_DIRECTORY` (wrong bit fails `open` with `EINVAL`).
    #[cfg(target_arch = "x86_64")]
    pub(crate) const O_DIRECTORY: c_int = 0o200_000;
    #[cfg(target_arch = "aarch64")]
    pub(crate) const O_DIRECTORY: c_int = 0o40_000;
    /// Arch-specific `O_NOFOLLOW`.
    #[cfg(target_arch = "x86_64")]
    pub(crate) const O_NOFOLLOW: c_int = 0o400_000;
    #[cfg(target_arch = "aarch64")]
    pub(crate) const O_NOFOLLOW: c_int = 0o100_000;

    #[cfg(target_arch = "x86_64")]
    pub(crate) const SYS_GETDENTS64: c_long = 217;
    #[cfg(any(
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64"
    ))]
    pub(crate) const SYS_GETDENTS64: c_long = 61;
    #[cfg(target_arch = "s390x")]
    pub(crate) const SYS_GETDENTS64: c_long = 220;
    #[cfg(target_arch = "powerpc64")]
    pub(crate) const SYS_GETDENTS64: c_long = 202;
    #[cfg(target_arch = "mips64")]
    pub(crate) const SYS_GETDENTS64: c_long = 5308;
    #[cfg(target_arch = "sparc64")]
    pub(crate) const SYS_GETDENTS64: c_long = 154;
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64",
        target_arch = "s390x",
        target_arch = "powerpc64",
        target_arch = "mips64",
        target_arch = "sparc64"
    )))]
    compile_error!("getdents64's syscall number is declared for the 64-bit Linux architectures");

    pub(crate) const DT_DIR: u8 = 4;
    pub(super) const DT_REG: u8 = 8;
    pub(super) const DT_LNK: u8 = 10;

    unsafe extern "C" {
        pub(crate) fn open(pathname: *const c_char, flags: c_int, ...) -> c_int;
        pub(crate) fn close(fd: c_int) -> c_int;
        pub(crate) fn syscall(number: c_long, ...) -> c_long;
    }
}

pub struct LinuxSource {
    pub root: Vec<u8>,
}

impl LinuxSource {
    /// [`rgy_discovery::Source::enumerate`] with cooperative cancellation and
    /// per-directory progress reporting.
    pub fn enumerate_cancellable(
        &self,
        cancel: &Cancel,
        on_progress: &(dyn Fn(Progress) + Sync),
    ) -> Result<Vec<Listing>, Cancelled> {
        scan_with(&self.root, cancel, on_progress)
    }
}

impl rgy_discovery::Source for LinuxSource {
    fn enumerate(&self) -> Result<Vec<Listing>, String> {
        Ok(scan(&self.root))
    }
}

/// List one directory via `getdents64`; falls back to `d_type` when `st.kind == KIND_OTHER`.
fn list_dir(
    dir: &[u8],
    follow: bool,
    buf: &mut [u8],
    cancel: &Cancel,
) -> Result<Option<Listing>, Cancelled> {
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }
    let Some(c) = path::cstring(dir) else {
        return Ok(None);
    };
    // Follow symlinked root; refuse symlinked children to avoid loops.
    let flags = if follow {
        sys::O_RDONLY | sys::O_DIRECTORY
    } else {
        sys::O_RDONLY | sys::O_DIRECTORY | sys::O_NOFOLLOW
    };
    let fd = unsafe { sys::open(path::as_c_ptr(&c), flags) };
    if fd < 0 {
        return Ok(None);
    }
    let mut names: Vec<u8> = Vec::new();
    let mut ents: Vec<RawEnt> = Vec::new();
    let mut seen_in_dir = 0usize;
    loop {
        if cancel.is_cancelled() {
            unsafe {
                sys::close(fd);
            }
            return Err(Cancelled);
        }
        // Cast `fd` to `c_long`: variadic `syscall` reads `long`-width slots, and a 32-bit `int` leaves upper bits unspecified (AAPCS64, C.14).
        let n = unsafe {
            sys::syscall(
                sys::SYS_GETDENTS64,
                fd as c_long,
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        if n <= 0 {
            break;
        }
        let mut off = 0usize;
        while off + 19 <= n as usize {
            if seen_in_dir & 0x3F == 0 && cancel.is_cancelled() {
                unsafe {
                    sys::close(fd);
                }
                return Err(Cancelled);
            }
            seen_in_dir += 1;
            // linux_dirent64: ino@0, off@8, reclen@16 (u16), type@18, name@19.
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

            // Use kernel's NUL-terminated d_name directly to skip path::join/CString.
            let st = if nul.is_some() {
                rgy_discovery::dir::stat_cstr_in(fd, name.as_ptr().cast())
            } else {
                let full = path::join(dir, name);
                rgy_discovery::dir::stat(&full)
            };
            let Some(st) = st else {
                continue;
            };
            let kind = if st.kind == KIND_OTHER {
                match kind_byte {
                    sys::DT_LNK => KIND_LINK,
                    sys::DT_DIR => KIND_DIR,
                    sys::DT_REG => KIND_FILE,
                    _ => KIND_OTHER,
                }
            } else {
                st.kind
            };

            let name_off = names.len() as u32;
            names.extend_from_slice(name);
            ents.push(RawEnt {
                name_off,
                name_len: name.len().min(u16::MAX as usize) as u16,
                kind,
                size: st.size,
                mtime: st.mtime,
                child: NONE,
            });
        }
    }
    unsafe {
        sys::close(fd);
    }
    Ok(Some(Listing { id: 0, names, ents }))
}

/// `(dir_path, parent (listing_idx, ent_idx) slot to patch with child id)`.
type Frame = (Vec<u8>, Option<(usize, usize)>);

/// DFS walk matching [`rgy_discovery::walk::scan`] (listing 0 = `root`'s children).
pub fn scan(root: &[u8]) -> Vec<Listing> {
    scan_with(root, &Cancel::new(), &|_| {}).unwrap_or_default()
}

/// [`scan`], checking `cancel` per directory and inside `getdents64` loops,
/// reporting per-directory [`Progress`].
pub fn scan_with(
    root: &[u8],
    cancel: &Cancel,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> Result<Vec<Listing>, Cancelled> {
    let mut out: Vec<Listing> = Vec::new();
    let mut next_id = 1u32;
    let mut seen = 0u64;
    let mut buf = alloc::vec![0u8; 64 * 1024];
    let mut stack: Vec<Frame> = alloc::vec![(root.to_vec(), None)];
    while let Some((dir, fix)) = stack.pop() {
        if cancel.is_cancelled() {
            return Err(Cancelled);
        }
        if blocked(&dir) {
            continue;
        }
        let Some(mut listing) = list_dir(&dir, fix.is_none(), &mut buf, cancel)? else {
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
        seen += listing.ents.len() as u64;
        out.push(listing);
        for (d, ei) in kids.into_iter().rev() {
            stack.push((d, Some((li, ei))));
        }
        on_progress(Progress {
            dirs: out.len() as u64,
            entries: seen,
        });
    }
    Ok(out)
}
