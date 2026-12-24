// SPDX-License-Identifier: AGPL-3.0-only

//! Identifiers, over the core's `IdGenerator` trait.
//!
//! Two kinds of identifier, and they are nothing alike:
//!
//! * the **file id** is *deterministic*. It is a hash of the file's
//!   identity — the volume, the file's own number, its size and the
//!   bytes of its path — so the same file carries the same id across
//!   runs, and an index built yesterday still matches the files it was
//!   built from. A counter would not do: every process would number the
//!   files differently, and every index would have to be rebuilt;
//! * the **nonce** is *not* deterministic. It comes from the operating
//!   system's entropy source — `/dev/urandom` on unix, `BCryptGenRandom`
//!   on Windows — and never from a counter, because a nonce an attacker
//!   can predict is not a nonce.
//!
//! The calls are declared by hand, the way `crates/discovery/src/file.rs`
//! declares the file layer: this crate links no external crate, and the
//! entropy source is two system calls away.

use core::hash::Hasher;

use rgy_core::traits::{FileId, FileMetadata, IdGenerator, PathRef};

/// The id of a file: a deterministic hash of its identity.
///
/// The identity of a file.
///
/// The identity is the volume the file lives on, the file's own number
/// (the MFT reference on Windows, the inode on POSIX) and the bytes of its
/// path. Two calls with the same three answer the same, in this process and
/// in the next one; a file that moved, or a different file at the same path,
/// answers differently.
///
/// The file's **size is not part of the identity**, and that is the whole
/// point: a file whose contents changed is still the same file. Including
/// the size would give an edited file a new identity, and the index would
/// then hold the old file's chunks forever beside the new ones. The size
/// belongs in the metadata signature, which is what decides whether the
/// file must be re-read.
pub fn file_id_of(meta: &FileMetadata, path: &[u8]) -> FileId {
    let mut h = rgy_core::hash::FnvHasher::default();
    h.write(&meta.volume_id.to_le_bytes());
    h.write(&meta.file_number.to_le_bytes());
    h.write(path);
    rgy_core::hash::mix64(h.finish())
}

/// The id generator of the platform.
///
/// The file id is deterministic; the nonce is not. The name says the
/// first, and the second is the whole reason the nonce exists.
#[derive(Debug, Clone, Copy, Default)]
pub struct DeterministicIds;

impl IdGenerator for DeterministicIds {
    fn file_id(&self, meta: &FileMetadata, path: PathRef<'_>) -> FileId {
        file_id_of(meta, path.as_bytes())
    }

    fn next_nonce(&mut self, out: &mut [u8; 24]) {
        if !random_bytes(out) {
            // The operating system refused to answer. Zeros are not a
            // nonce and they are not secret: a caller that needs key
            // material must check [`random_bytes`] itself, or must not
            // use this generator for it.
            out.fill(0);
        }
    }
}

/// Bytes from the operating system's entropy source.
///
/// `true` when the buffer was filled. `false` when the platform refused
/// — and a buffer that was not filled is **not** random, so a caller that
/// needs a nonce for anything but a tie-break has to check the answer.
pub fn random_bytes(out: &mut [u8]) -> bool {
    if out.is_empty() {
        return true;
    }
    entropy::fill(out)
}

/// The unix entropy source: `/dev/urandom`.
#[cfg(unix)]
mod entropy {
    use core::ffi::{c_char, c_int, c_void};

    /// Read only.
    const O_RDONLY: c_int = 0;

    /// The path of the entropy source, as a C string.
    const PATH: &[u8] = b"/dev/urandom\0";

    unsafe extern "C" {
        fn open(path: *const c_char, flags: c_int, ...) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn close(fd: c_int) -> c_int;
    }

    /// Fill the buffer from `/dev/urandom`.
    pub fn fill(out: &mut [u8]) -> bool {
        let fd = unsafe { open(PATH.as_ptr().cast::<c_char>(), O_RDONLY) };
        if fd < 0 {
            return false;
        }
        let mut done = 0usize;
        while done < out.len() {
            let n = unsafe {
                read(
                    fd,
                    out[done..].as_mut_ptr().cast::<c_void>(),
                    out.len() - done,
                )
            };
            if n <= 0 {
                break;
            }
            done += n as usize;
        }
        unsafe { close(fd) };
        done == out.len()
    }
}

/// The Windows entropy source: `BCryptGenRandom`.
#[cfg(windows)]
mod entropy {
    use core::ffi::c_void;

    /// `BCRYPT_USE_SYSTEM_PREFERRED_RNG`: the provider the platform
    /// prefers, which is the one that does not block.
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            hAlgorithm: *mut c_void,
            pbBuffer: *mut u8,
            cbBuffer: u32,
            dwFlags: u32,
        ) -> i32;
    }

    /// Fill the buffer from the platform's preferred generator.
    pub fn fill(out: &mut [u8]) -> bool {
        // The call answers with an `NTSTATUS`, and zero is success.
        let status = unsafe {
            BCryptGenRandom(
                core::ptr::null_mut(),
                out.as_mut_ptr(),
                out.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        status == 0
    }
}

/// A platform with no entropy source of its own.
#[cfg(not(any(unix, windows)))]
mod entropy {
    /// Fill the buffer. There is nothing to fill it from.
    pub fn fill(out: &mut [u8]) -> bool {
        out.fill(0);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The metadata of a file, for the test.
    fn meta(volume: u64, number: u64, size: u64) -> FileMetadata {
        FileMetadata {
            size,
            mtime_ns: 1,
            ctime_ns: 2,
            volume_id: volume,
            file_number: number,
            mode: 0o644,
            is_dir: false,
        }
    }

    #[test]
    fn the_file_id_is_the_same_in_two_runs() {
        let m = meta(7, 42, 100);
        let first = DeterministicIds.file_id(&m, PathRef::new(b"/tmp/a.txt"));
        // A second generator, a second call: the same answer, because
        // nothing in it is a counter.
        let second = DeterministicIds.file_id(&m, PathRef::new(b"/tmp/a.txt"));
        assert_eq!(first, second);
        assert_eq!(file_id_of(&m, b"/tmp/a.txt"), first);
    }

    #[test]
    fn the_file_id_separates_different_files() {
        let base = meta(7, 42, 100);
        let id = DeterministicIds.file_id(&base, PathRef::new(b"/tmp/a.txt"));

        // A different volume.
        assert_ne!(
            DeterministicIds.file_id(&meta(8, 42, 100), PathRef::new(b"/tmp/a.txt")),
            id
        );
        // A different file number.
        assert_ne!(
            DeterministicIds.file_id(&meta(7, 43, 100), PathRef::new(b"/tmp/a.txt")),
            id
        );
        // A different path.
        assert_ne!(
            DeterministicIds.file_id(&base, PathRef::new(b"/tmp/b.txt")),
            id
        );
    }

    /// A file whose contents changed is still the same file.
    ///
    /// The identity is the volume, the file's own number and the path — and
    /// deliberately NOT the size. A file that grew is the same file, and
    /// giving it a new identity would make the index hold the old file's
    /// chunks forever beside the new ones.
    #[test]
    fn a_file_that_grew_keeps_its_identity() {
        let before = DeterministicIds.file_id(&meta(7, 42, 100), PathRef::new(b"/tmp/a.txt"));
        let after = DeterministicIds.file_id(&meta(7, 42, 4096), PathRef::new(b"/tmp/a.txt"));
        assert_eq!(before, after, "a changed size must not change the identity");
    }

    #[test]
    fn two_nonces_are_not_the_same() {
        let mut ids = DeterministicIds;
        let mut a = [0u8; 24];
        let mut b = [0u8; 24];
        ids.next_nonce(&mut a);
        ids.next_nonce(&mut b);
        assert_ne!(a, b, "the operating system answered the same bytes twice");
        assert_ne!(a, [0u8; 24], "the nonce is all zeros");
    }

    #[test]
    fn the_entropy_source_answers() {
        let mut buf = [0u8; 24];
        assert!(
            random_bytes(&mut buf),
            "the operating system refused to answer"
        );
        assert_ne!(buf, [0u8; 24]);
    }
}
