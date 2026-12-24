// SPDX-License-Identifier: AGPL-3.0-only

//! The filesystem, over the core's `FileSystem` trait.
//!
//! Three things the core asks of a filesystem, and one thing it does not:
//!
//! * what a path is ([`FileSystem::stat`]) — the size, the times, the mode
//!   and **the identity**: the volume serial number and the file reference
//!   number on Windows, `st_dev` and `st_ino` on POSIX. The identity is
//!   what makes a file the same file across runs, and the core's ids are
//!   built on it;
//! * the bytes of a range ([`FileSystem::read_at`]) — read into a
//!   **caller-owned** buffer, short reads allowed, `0` meaning the end of
//!   the file;
//! * the bytes of a range, streamed ([`FileSystem::stream_range`]) — the
//!   same bytes, handed to a [`ReadSink`] in chunks so that a caller never
//!   holds the whole file.
//!
//! The fourth thing — a mapped region — is **not** in the core's signatures.
//! [`MappedRegion`] is a platform type: the core's zero-copy fast path is
//! the closure [`rgy_core::traits::with_bytes`], and a region that named
//! itself in a core signature would put an operating system's memory model
//! into a portable contract.
//!
//! # The path spelling is the discovery seam's
//!
//! A path is bytes everywhere in this tree, and the bytes are turned into
//! the operating system's spelling by `rgy-discovery`, which already
//! declares that translation: [`to_path`] asks it rather than inventing a
//! second one. A path that means one thing in the walk and another in the
//! reader is an index that answers for files that are not there.
//!
//! # The `std` feature
//!
//! With `std` off there is no `std::fs` to ask, so the filesystem answers
//! with [`PlatformError::unsupported`] instead of with a lie. The clock and
//! the entropy source do better: the platform offers them as plain calls,
//! and they are declared by hand (see [`crate::adapters::clock`] and
//! [`crate::adapters::ids`]).

use alloc::vec::Vec;

use rgy_core::traits::{ChunkReader, FileMetadata, FileSystem, PathRef, ReadSink};

use crate::adapters::error::PlatformError;

/// The chunk a streaming read asks the operating system for.
#[cfg(feature = "std")]
const CHUNK: usize = 64 * 1024;

/// A filesystem that asks the operating system.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemFs;

impl FileSystem for SystemFs {
    type Error = PlatformError;

    fn stat(&self, path: PathRef<'_>) -> Result<FileMetadata, Self::Error> {
        stat_of(path.as_bytes())
    }

    fn read_at(
        &self,
        path: PathRef<'_>,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, Self::Error> {
        read_at_of(path.as_bytes(), offset, buf)
    }

    fn stream_range(
        &self,
        path: PathRef<'_>,
        offset: u64,
        len: usize,
        sink: &mut dyn ReadSink,
    ) -> Result<u64, Self::Error> {
        stream_range_of(path.as_bytes(), offset, len, sink)
    }
}

impl ChunkReader for SystemFs {
    type Error = PlatformError;

    fn read_chunks(
        &self,
        path: PathRef<'_>,
        offset: u64,
        len: usize,
        sink: &mut dyn ReadSink,
    ) -> Result<u64, Self::Error> {
        stream_range_of(path.as_bytes(), offset, len, sink)
    }
}

// ---- the calls ------------------------------------------------------------

/// What the platform knows about a path.
///
/// The function is public because the change sources need the same reading
/// of a file's metadata as the filesystem does — one definition of "what
/// the platform says about this file", not two. On Windows that reading
/// is a handle, so the change source pays for an open per file; on POSIX
/// it is one `stat`.
#[cfg(feature = "std")]
pub fn stat_of(path: &[u8]) -> Result<FileMetadata, PlatformError> {
    #[cfg(windows)]
    {
        windows::stat_of(path)
    }
    #[cfg(not(windows))]
    {
        let p = to_path(path).ok_or_else(|| PlatformError::new("the path is not a path"))?;
        let meta = std::fs::metadata(&p)?;
        Ok(metadata_of(&meta))
    }
}

/// The bytes of a range, into a caller-owned buffer.
#[cfg(feature = "std")]
fn read_at_of(path: &[u8], offset: u64, buf: &mut [u8]) -> Result<usize, PlatformError> {
    if buf.is_empty() {
        return Ok(0);
    }
    let p = to_path(path).ok_or_else(|| PlatformError::new("the path is not a path"))?;
    let mut file = std::fs::File::open(&p)?;
    use std::io::{Read, Seek};
    file.seek(std::io::SeekFrom::Start(offset))?;
    // One read, and the count it gives is the answer. A short read is
    // allowed by the contract; a read that fills the buffer is not
    // required.
    let n = file.read(buf)?;
    Ok(n)
}

/// The bytes of a range, streamed to a sink.
#[cfg(feature = "std")]
fn stream_range_of(
    path: &[u8],
    offset: u64,
    len: usize,
    sink: &mut dyn ReadSink,
) -> Result<u64, PlatformError> {
    let p = to_path(path).ok_or_else(|| PlatformError::new("the path is not a path"))?;
    let mut file = std::fs::File::open(&p)?;
    use std::io::{Read, Seek};
    file.seek(std::io::SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; CHUNK];
    let mut total: u64 = 0;
    let mut remaining = len as u64;
    while remaining > 0 {
        let want = CHUNK.min(remaining as usize);
        let n = file.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        sink.on_chunk(offset + total, &buf[..n])?;
        total += n as u64;
        remaining -= n as u64;
    }
    sink.on_end(total);
    Ok(total)
}

/// The filesystem without a standard library: every call is refused.
#[cfg(not(feature = "std"))]
fn stat_of(_path: &[u8]) -> Result<FileMetadata, PlatformError> {
    Err(PlatformError::unsupported("the filesystem"))
}

#[cfg(not(feature = "std"))]
fn read_at_of(_path: &[u8], _offset: u64, _buf: &mut [u8]) -> Result<usize, PlatformError> {
    Err(PlatformError::unsupported("the filesystem"))
}

#[cfg(not(feature = "std"))]
fn stream_range_of(
    _path: &[u8],
    _offset: u64,
    _len: usize,
    _sink: &mut dyn ReadSink,
) -> Result<u64, PlatformError> {
    Err(PlatformError::unsupported("the filesystem"))
}

// ---- the metadata ---------------------------------------------------------

/// The metadata, in the shape the core's fields ask for.
///
/// The identity fields are the point: `volume_id` and `file_number` are
/// what make a file the same file after a restart, and they are the two
/// fields a portable "is this the same file?" question needs.
#[cfg(all(feature = "std", unix))]
fn metadata_of(meta: &std::fs::Metadata) -> FileMetadata {
    use std::os::unix::fs::MetadataExt;
    FileMetadata {
        size: meta.len(),
        mtime_ns: unix_seconds_to_ns(meta.mtime(), meta.mtime_nsec()),
        ctime_ns: unix_seconds_to_ns(meta.ctime(), meta.ctime_nsec()),
        // `st_dev` and `st_ino`: the device the file lives on and the
        // file's own number. Together they are the identity.
        volume_id: meta.dev(),
        file_number: meta.ino(),
        // Only the permission bits: the file-type bits are already said by
        // `is_dir`, and the signature wants a number that means the same
        // thing on every platform.
        mode: meta.mode() & 0o7777,
        is_dir: meta.is_dir(),
    }
}

/// The metadata, on a platform with none of the above.
#[cfg(all(feature = "std", not(any(windows, unix))))]
fn metadata_of(meta: &std::fs::Metadata) -> FileMetadata {
    FileMetadata {
        size: meta.len(),
        mtime_ns: 0,
        ctime_ns: 0,
        volume_id: 0,
        file_number: 0,
        mode: 0,
        is_dir: meta.is_dir(),
    }
}

/// The unix clock, in nanoseconds since the unix epoch.
///
/// A time before the epoch is 0: the field is unsigned, and a negative
/// nanosecond count is a time the platform does not have.
#[cfg(all(feature = "std", unix))]
fn unix_seconds_to_ns(seconds: i64, nanoseconds: i64) -> u64 {
    if seconds < 0 {
        return 0;
    }
    (seconds as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add((nanoseconds.max(0) as u64).min(999_999_999))
}

/// The Windows side: `CreateFileW` and `GetFileInformationByHandle`.
///
/// The identity of a file on Windows is the volume serial number and the
/// MFT file reference number, and the standard library does not carry them
/// in a stable build: `MetadataExt::volume_serial_number` and
/// `MetadataExt::file_index` are still behind an unstable feature. So the
/// handle is opened and asked directly — which is the house pattern
/// anyway, and the same call `rgy-discovery`'s directory reader already
/// declares.
///
/// One handle answers everything: the size, the times, the attributes and
/// the identity. There is no second call to make it disagree with.
#[cfg(all(feature = "std", windows))]
mod windows {
    use core::ffi::c_void;

    use rgy_core::traits::FileMetadata;

    use crate::adapters::error::PlatformError;

    /// The access a metadata read takes.
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    /// Everything may hold the file while it is read.
    const FILE_SHARE_ALL: u32 = 0x0000_0007;
    /// The file is opened, not created.
    const OPEN_EXISTING: u32 = 3;
    /// A folder has to be opened with this to be opened at all.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    /// The directory bit.
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;

    /// The unix epoch in 100-nanosecond intervals since 1601-01-01 — the
    /// Windows clock's own origin.
    const WINDOWS_EPOCH_100NS: u64 = 116_444_736_000_000_000;

    /// The Windows clock: 100-nanosecond ticks since 1601-01-01.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    /// What an open handle carries.
    ///
    /// The struct is the platform's, and the platform writes all of it: a
    /// field left out is not a shorter struct, it is a buffer the platform
    /// writes past. The fields this reader does not use are still in the
    /// layout, and the size is asserted so that a layout that drifts fails
    /// the build and not the walk.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    #[allow(dead_code)]
    struct ByHandleFileInformation {
        dw_file_attributes: u32,
        ft_creation_time: FileTime,
        ft_last_access_time: FileTime,
        ft_last_write_time: FileTime,
        dw_volume_serial_number: u32,
        n_file_size_high: u32,
        n_file_size_low: u32,
        n_number_of_links: u32,
        n_file_index_high: u32,
        n_file_index_low: u32,
    }

    const _: () = assert!(core::mem::size_of::<ByHandleFileInformation>() == 52);

    unsafe extern "system" {
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *const c_void,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: *const c_void,
        ) -> *mut c_void;
        fn GetFileInformationByHandle(
            hFile: *mut c_void,
            lpFileInformation: *mut ByHandleFileInformation,
        ) -> i32;
        fn CloseHandle(hObject: *mut c_void) -> i32;
    }

    /// The handle a failed `CreateFileW` leaves behind.
    fn invalid() -> *mut c_void {
        usize::MAX as *mut c_void
    }

    /// What the platform knows about a path.
    pub fn stat_of(path: &[u8]) -> Result<FileMetadata, PlatformError> {
        let wide = rgy_discovery::path::win_verbatim(path)
            .ok_or_else(|| PlatformError::new("the path is not a path"))?;
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_ALL,
                core::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                core::ptr::null(),
            )
        };
        if handle.is_null() || handle == invalid() {
            return Err(PlatformError::new("the platform refused the file"));
        }
        let mut info: ByHandleFileInformation = unsafe { core::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            return Err(PlatformError::new("the platform refused the metadata"));
        }
        Ok(FileMetadata {
            size: ((info.n_file_size_high as u64) << 32) | info.n_file_size_low as u64,
            mtime_ns: ticks_to_unix_ns(info.ft_last_write_time),
            ctime_ns: ticks_to_unix_ns(info.ft_creation_time),
            volume_id: u64::from(info.dw_volume_serial_number),
            file_number: ((info.n_file_index_high as u64) << 32) | info.n_file_index_low as u64,
            // Windows has no mode; the file attributes are what it gives.
            mode: info.dw_file_attributes,
            is_dir: info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
        })
    }

    /// The Windows clock, in nanoseconds since the unix epoch.
    ///
    /// The Windows clock counts 100-nanosecond ticks from 1601-01-01, which
    /// is 11 644 473 600 seconds before the unix epoch. A tick count at or
    /// below the epoch is a time before 1970 — or no time at all — and is 0.
    fn ticks_to_unix_ns(ft: FileTime) -> u64 {
        let ticks = ((ft.dw_high_date_time as u64) << 32) | ft.dw_low_date_time as u64;
        if ticks <= WINDOWS_EPOCH_100NS {
            return 0;
        }
        (ticks - WINDOWS_EPOCH_100NS).saturating_mul(100)
    }
}

// ---- the path -------------------------------------------------------------

/// The bytes of a path, as the operating system spells it.
///
/// The translation is the discovery seam's: `rgy-discovery` already owns
/// the spelling of a path in this tree, and the reader that walks the tree
/// and the reader that opens a file have to agree on it. On Windows the
/// long-path form is used when the path can take it, which is the same
/// rule the directory reader follows.
#[cfg(feature = "std")]
pub fn to_path(bytes: &[u8]) -> Option<std::path::PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(windows)]
    {
        let wide = rgy_discovery::path::win_verbatim(bytes)?;
        let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        use std::os::windows::ffi::OsStringExt;
        Some(std::path::PathBuf::from(std::ffi::OsString::from_wide(
            &wide[..end],
        )))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = bytes;
        None
    }
}

// ---- the mapped region ----------------------------------------------------

/// A region of a file, handed out as bytes.
///
/// The zero-copy fast path of the core's reader: the extraction layer takes
/// a `&[u8]` and never learns where it came from. The type is a **platform**
/// type on purpose — it appears in no core signature, because a core
/// signature that named a mapping would name an operating system's memory
/// model.
///
/// # The mapping is the caller's
///
/// This crate links no external crate, and the tree's own `memmap2` lives
/// in `rgy-core`'s sibling `rgx-core`, which this crate does not depend on.
/// So the region here is a **buffer**, read once and handed out as a slice:
/// the bytes are the same bytes, and the zero-copy fast path over a real
/// mapping is the caller's to arrange. A caller that has a mapping (the
/// vendored `memmap2`, the operating system's own mapping call) can build
/// the region from those bytes with [`MappedRegion::from_bytes`] and keep
/// the mapping alive for as long as the region borrows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedRegion {
    bytes: Vec<u8>,
}

impl MappedRegion {
    /// A region over bytes the caller already has.
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// A region over a whole file, read into memory.
    ///
    /// The file is read once and the region borrows the buffer, so the
    /// region is valid exactly as long as it is held. See the type's
    /// documentation for why the mapping itself is the caller's.
    ///
    /// The read is the discovery seam's (`rgy-discovery`'s file layer),
    /// which is why this works in a build without a standard library too.
    /// The path is bytes, as a path is everywhere in this tree.
    pub fn map(path: &[u8]) -> Result<Self, PlatformError> {
        let Some(content) = rgy_discovery::file::read_file(path) else {
            return Err(PlatformError::new("the platform refused the file"));
        };
        Ok(Self { bytes: content })
    }

    /// The bytes of the region.
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    /// The length of the region.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether the region is empty.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Hand the whole region to `sink` as one chunk, and the bytes to `f`.
    ///
    /// The sink sees the region the way it sees any other chunk — one call,
    /// at offset zero, with the region's length — and the closure sees the
    /// same bytes without a copy. The closure runs after the sink has
    /// accepted the chunk, so a sink that refuses stops the work.
    pub fn with_sink<R>(
        &self,
        sink: &mut dyn ReadSink,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, PlatformError> {
        sink.on_chunk(0, &self.bytes)?;
        sink.on_end(self.bytes.len() as u64);
        Ok(f(&self.bytes))
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A folder with a name nobody else is using, and the bytes of a file
    /// in it.
    fn fixture(tag: &str) -> (PathBuf, Vec<u8>) {
        let dir =
            std::env::temp_dir().join(format!("rgy-platform-fs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the fixture folder");
        let bytes = b"the bytes of a file, long enough to read in pieces".to_vec();
        std::fs::write(dir.join("a.txt"), &bytes).expect("the fixture file");
        (dir, bytes)
    }

    /// The path of a file, as the core spells it.
    fn as_bytes(path: &std::path::Path) -> Vec<u8> {
        path.as_os_str().as_encoded_bytes().to_vec()
    }

    #[test]
    fn a_file_is_read_at_several_offsets() {
        let (dir, bytes) = fixture("offsets");
        let path = as_bytes(&dir.join("a.txt"));
        let fs = SystemFs;

        let mut buf = [0u8; 8];
        assert_eq!(fs.read_at(PathRef::new(&path), 0, &mut buf).unwrap(), 8);
        assert_eq!(&buf, &bytes[..8]);

        assert_eq!(fs.read_at(PathRef::new(&path), 10, &mut buf).unwrap(), 8);
        assert_eq!(&buf, &bytes[10..18]);

        // The tail: fewer bytes than asked for, because the file ends.
        let tail = fs
            .read_at(PathRef::new(&path), (bytes.len() - 3) as u64, &mut buf)
            .unwrap();
        assert_eq!(tail, 3);
        assert_eq!(&buf[..3], &bytes[bytes.len() - 3..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_read_at_the_end_of_the_file_is_zero() {
        let (dir, bytes) = fixture("eof");
        let path = as_bytes(&dir.join("a.txt"));
        let mut buf = [0u8; 8];
        assert_eq!(
            SystemFs
                .read_at(PathRef::new(&path), bytes.len() as u64, &mut buf)
                .unwrap(),
            0
        );
        assert_eq!(
            SystemFs
                .read_at(PathRef::new(&path), 10_000, &mut buf)
                .unwrap(),
            0
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stat_carries_the_identity_and_it_is_stable() {
        let (dir, bytes) = fixture("stat");
        let path = as_bytes(&dir.join("a.txt"));
        let first = SystemFs
            .stat(PathRef::new(&path))
            .expect("the file is there");
        let second = SystemFs
            .stat(PathRef::new(&path))
            .expect("the file is there");

        assert_eq!(first.size, bytes.len() as u64);
        assert!(!first.is_dir);
        assert_ne!(first.mtime_ns, 0, "the file has a modification time");
        assert_ne!(first.ctime_ns, 0, "the file has a change time");
        // The identity is the point: the same file, twice.
        assert_eq!(first.volume_id, second.volume_id);
        assert_eq!(first.file_number, second.file_number);
        assert_ne!(first.file_number, 0, "the platform named the file");
        assert_eq!(first, second);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_is_a_folder() {
        let (dir, _) = fixture("dir");
        let path = as_bytes(&dir);
        let meta = SystemFs
            .stat(PathRef::new(&path))
            .expect("the folder is there");
        assert!(meta.is_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_is_not_there_is_an_error() {
        let (dir, _) = fixture("missing");
        let path = as_bytes(&dir.join("nope.txt"));
        assert!(SystemFs.stat(PathRef::new(&path)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A sink that keeps the chunks it was given.
    struct Collector {
        chunks: Vec<(u64, Vec<u8>)>,
        end: Option<u64>,
    }

    impl ReadSink for Collector {
        fn on_chunk(
            &mut self,
            offset: u64,
            bytes: &[u8],
        ) -> Result<(), rgy_core::traits::SinkError> {
            self.chunks.push((offset, bytes.to_vec()));
            Ok(())
        }
        fn on_end(&mut self, total: u64) {
            self.end = Some(total);
        }
    }

    #[test]
    fn a_range_is_streamed_to_the_sink() {
        let (dir, bytes) = fixture("stream");
        let path = as_bytes(&dir.join("a.txt"));
        let mut sink = Collector {
            chunks: Vec::new(),
            end: None,
        };
        let total = SystemFs
            .stream_range(PathRef::new(&path), 5, 20, &mut sink)
            .expect("the file is there");
        assert_eq!(total, 20);
        assert_eq!(sink.end, Some(20));
        let streamed: Vec<u8> = sink.chunks.iter().flat_map(|(_, b)| b.clone()).collect();
        assert_eq!(streamed, bytes[5..25]);
        // The offsets are the offsets of the file, not of the range.
        assert_eq!(sink.chunks[0].0, 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_chunk_reader_streams_the_same_bytes() {
        let (dir, bytes) = fixture("chunks");
        let path = as_bytes(&dir.join("a.txt"));
        let mut sink = Collector {
            chunks: Vec::new(),
            end: None,
        };
        let reader: &dyn ChunkReader<Error = PlatformError> = &SystemFs;
        let total = reader
            .read_chunks(PathRef::new(&path), 0, bytes.len(), &mut sink)
            .expect("the file is there");
        assert_eq!(total, bytes.len() as u64);
        let streamed: Vec<u8> = sink.chunks.iter().flat_map(|(_, b)| b.clone()).collect();
        assert_eq!(streamed, bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_region_hands_its_bytes_to_the_sink_and_the_closure() {
        let (dir, bytes) = fixture("region");
        let region = MappedRegion::map(&as_bytes(&dir.join("a.txt"))).expect("the file is there");
        assert_eq!(region.len(), bytes.len());
        assert!(!region.is_empty());
        assert_eq!(region.as_slice(), &bytes[..]);

        let mut sink = Collector {
            chunks: Vec::new(),
            end: None,
        };
        let seen = region
            .with_sink(&mut sink, |b| b.len())
            .expect("the sink accepts the chunk");
        assert_eq!(seen, bytes.len());
        assert_eq!(sink.chunks.len(), 1);
        assert_eq!(sink.chunks[0].0, 0);
        assert_eq!(sink.chunks[0].1, bytes);
        assert_eq!(sink.end, Some(bytes.len() as u64));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
