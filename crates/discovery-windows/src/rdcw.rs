// SPDX-License-Identifier: AGPL-3.0-only

//! Unprivileged Windows live-change feed via `ReadDirectoryChangesW` (uses

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::mem::offset_of;

use crate::win::{
    self, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_CREATION,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, HANDLE, OPEN_EXISTING,
};
use rgy_discovery::{ChangeBatch, UsnRecord, Watch};

#[cfg(test)]
extern crate std;

/// 64 KiB DWORD-aligned receive buffer (matches USN reader size).
const BUFFER_WORDS: usize = 16 * 1024;

/// Trailing slack so reading the final `FILE_NOTIFY_INFORMATION` header (4 bytes longer than `HEADER_BYTES` + 1 wchar) never reads past the buffer.
const SLACK_WORDS: usize = 4;

/// Offset of `FileName` inside `FILE_NOTIFY_INFORMATION`.
const HEADER_BYTES: usize = offset_of!(FILE_NOTIFY_INFORMATION, FileName);

const NOTIFY_FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
    | FILE_NOTIFY_CHANGE_DIR_NAME
    | FILE_NOTIFY_CHANGE_SIZE
    | FILE_NOTIFY_CHANGE_LAST_WRITE
    | FILE_NOTIFY_CHANGE_CREATION;

/// Win32 codes returned when the notification buffer overflows.
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_NOTIFY_ENUM_DIR: u32 = 1022;

/// `ReadDirectoryChangesW` directory watch; closes its handle on drop.
pub struct RdcwWatch {
    handle: HANDLE,
    root: String,
    buffer: Vec<u32>,
}

// Handle is exclusively owned and closed on drop.
unsafe impl Send for RdcwWatch {}

impl RdcwWatch {
    /// Open a recursive watch on `root` (using its `\\?\` verbatim path).
    pub fn new(root: &[u8]) -> Result<RdcwWatch, String> {
        let text = rgy_discovery::path::win_text(root)
            .ok_or_else(|| "the root is not a path: it carries a NUL".to_string())?;
        let wide = handle_path(&text);

        let handle = win::create_file_w(
            wide.as_ptr(),
            // Ordinary-user right (unlike USN's GENERIC_READ).
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            OPEN_EXISTING,
            // Required to open a directory handle.
            FILE_FLAG_BACKUP_SEMANTICS,
        )
        .map_err(|code| format!("cannot watch {text} (win32 error {code})"))?;

        Ok(RdcwWatch {
            handle,
            root: text,
            buffer: vec![0u32; BUFFER_WORDS + SLACK_WORDS],
        })
    }

    fn records(&self, filled: usize) -> Vec<UsnRecord> {
        records_in(self.storage(), filled, &self.root)
    }

    fn storage(&self) -> &[u8] {
        let bytes = self.buffer.len() * core::mem::size_of::<u32>();
        // SAFETY: the buffer is a live allocation of whole `u32`s, and the bytes are read through a shared borrow of it.
        unsafe { core::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), bytes) }
    }

    /// Writable 64 KiB slice, keeping `SLACK_WORDS` untouched past `filled`.
    fn storage_mut(&mut self) -> &mut [u8] {
        let bytes = BUFFER_WORDS * core::mem::size_of::<u32>();
        // SAFETY: `BUFFER_WORDS <= self.buffer.len()` is a live allocation of whole `u32`s, and the bytes are written through a mutable borrow.
        unsafe { core::slice::from_raw_parts_mut(self.buffer.as_mut_ptr().cast::<u8>(), bytes) }
    }
}

impl Watch for RdcwWatch {
    fn next_batch(&mut self) -> Result<ChangeBatch, String> {
        let mut filled: u32 = 0;
        let ok = win::read_directory_changes_w(
            self.handle,
            self.storage_mut(),
            true,
            NOTIFY_FILTER,
            Some(&mut filled),
            None,
        );

        if let Err(code) = ok {
            // Buffer overflow: return Rescan instead of a partial batch.
            if code == ERROR_INVALID_PARAMETER || code == ERROR_NOTIFY_ENUM_DIR {
                return Ok(ChangeBatch::Rescan);
            }
            return Err(format!("ReadDirectoryChangesW failed (win32 error {code})"));
        }

        if filled == 0 {
            return Ok(ChangeBatch::Rescan);
        }

        Ok(ChangeBatch::Events(self.records(filled as usize)))
    }

    /// Always `None`: `ReadDirectoryChangesW` has no replayable cursor.
    fn position(&self) -> Option<u64> {
        None
    }
}

impl Drop for RdcwWatch {
    fn drop(&mut self) {
        if !win::is_invalid(self.handle) {
            let _ = win::close_handle(self.handle);
        }
    }
}

fn handle_path(root: &str) -> Vec<u16> {
    rgy_discovery::path::win_wide(&rgy_discovery::path::win_verbatim_text(root))
}

/// Walk the chain of `FILE_NOTIFY_INFORMATION` records within `filled` bytes.
fn records_in(storage: &[u8], filled: usize, root: &str) -> Vec<UsnRecord> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset + HEADER_BYTES <= filled {
        // Records must be DWORD-aligned; stop on misaligned offset.
        if !offset.is_multiple_of(4) {
            break;
        }
        // SAFETY: the record is the platform's own structure, it lies inside the buffer — which has the slack its tail needs — and the
        let info = unsafe { &*(storage.as_ptr().add(offset) as *const FILE_NOTIFY_INFORMATION) };
        let next = info.NextEntryOffset as usize;
        let name_bytes = info.FileNameLength as usize;
        let name_at = offset + HEADER_BYTES;
        if name_at + name_bytes > filled {
            break;
        }
        let name = utf16_at(storage, name_at, name_bytes / 2);
        out.push(record(root, &name));
        if next == 0 {
            break;
        }
        offset += next;
    }
    out
}

fn utf16_at(storage: &[u8], at: usize, units: usize) -> String {
    // SAFETY: the name lies inside the buffer, at a DWORD-aligned offset, and the units are the ones the platform wrote.
    let wide =
        unsafe { core::slice::from_raw_parts(storage.as_ptr().add(at).cast::<u16>(), units) };
    String::from_utf16_lossy(wide)
}

/// Convert a notification into a file-granular `UsnRecord` (no FRN/USN/dir bit).
fn record(root: &str, name: &str) -> UsnRecord {
    UsnRecord {
        file_reference: 0,
        parent_reference: 0,
        usn: 0,
        reason: 0,
        file_attributes: 0,
        name: full_path(root, name),
    }
}

fn full_path(root: &str, relative: &str) -> String {
    let mut out = String::with_capacity(root.len() + 1 + relative.len());
    out.push_str(root);
    if !root.is_empty() && !root.ends_with('\\') {
        out.push('\\');
    }
    out.push_str(relative);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::FILE_ACTION_ADDED;
    use rgy_discovery::FILE_ATTRIBUTE_DIRECTORY;
    use std::sync::mpsc;
    use std::time::Duration;

    struct TempTree(std::path::PathBuf);

    impl TempTree {
        fn new(tag: &str) -> TempTree {
            let dir = std::env::temp_dir().join(format!(
                "{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TempTree(dir)
        }

        fn root(&self) -> Vec<u8> {
            self.0.as_os_str().as_encoded_bytes().to_vec()
        }

        fn text(&self) -> String {
            rgy_discovery::path::win_text(&self.root()).expect("a path")
        }
    }

    impl std::ops::Deref for TempTree {
        type Target = std::path::Path;

        fn deref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Poll until `wanted` matches, retrying `touch` because the watch arms inside `next_batch` and the first batch may report only the parent directory.
    fn wait_for(
        mut watch: RdcwWatch,
        touch: impl Fn() + Send + 'static,
        wanted: impl Fn(&[UsnRecord]) -> bool,
    ) -> Vec<UsnRecord> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            loop {
                let batch = watch.next_batch();
                let failed = batch.is_err();
                if tx.send(batch).is_err() || failed {
                    break;
                }
            }
        });
        for _ in 0..50 {
            touch();
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Ok(ChangeBatch::Events(records))) => {
                    if wanted(&records) {
                        return records;
                    }
                }
                Ok(Ok(ChangeBatch::Rescan)) => {
                    panic!("the feed lost its history on a tree that did not overflow")
                }
                Ok(Err(e)) => panic!("the watch failed: {e}"),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the watch thread died"),
            }
        }
        panic!("the watch delivered no change the test asked for in ten seconds");
    }

    #[test]
    fn a_created_file_is_reported_by_its_full_path() {
        let tree = TempTree::new("rgy-rdcw-file");
        let root = tree.root();
        let text = tree.text();
        let file = tree.join("alpha.txt");

        let watch = RdcwWatch::new(&root).expect("the watch opens");
        let wanted = format!("{text}\\alpha.txt");
        let named = wanted.clone();
        let records = wait_for(
            watch,
            move || {
                let _ = std::fs::write(&file, b"alpha");
            },
            move |records| records.iter().any(|r| r.name == named),
        );

        let names: Vec<&str> = records.iter().map(|r| r.name.as_str()).collect();
        assert!(
            names.contains(&wanted.as_str()),
            "the batch names the file that changed: {names:?}"
        );
    }

    #[test]
    fn a_record_is_file_granular() {
        let tree = TempTree::new("rgy-rdcw-grain");
        let root = tree.root();
        let text = tree.text();
        let file = tree.join("alpha.txt");

        let watch = RdcwWatch::new(&root).expect("the watch opens");
        let records = wait_for(
            watch,
            move || {
                let _ = std::fs::write(&file, b"alpha");
            },
            |records| !records.is_empty(),
        );

        assert!(!records.is_empty(), "the feed said something");
        for r in &records {
            assert_eq!(
                r.file_attributes & FILE_ATTRIBUTE_DIRECTORY,
                0,
                "a file-granular feed must not carry the directory bit: {}",
                r.name
            );
            assert!(
                r.name.starts_with(&text),
                "the name is the full path under the root: {}",
                r.name
            );
            assert_eq!(r.file_reference, 0);
            assert_eq!(r.parent_reference, 0);
            assert_eq!(r.usn, 0);
        }
    }

    #[test]
    fn a_change_in_a_subdirectory_is_reported_relative_to_the_root() {
        let tree = TempTree::new("rgy-rdcw-sub");
        std::fs::create_dir_all(tree.join("docs")).unwrap();
        let root = tree.root();
        let text = tree.text();
        let file = tree.join("docs/deep.txt");

        let watch = RdcwWatch::new(&root).expect("the watch opens");
        let wanted = format!("{text}\\docs\\deep.txt");
        let named = wanted.clone();
        let records = wait_for(
            watch,
            move || {
                let _ = std::fs::write(&file, b"deep");
            },
            move |records| records.iter().any(|r| r.name == named),
        );

        let names: Vec<&str> = records.iter().map(|r| r.name.as_str()).collect();
        assert!(
            names.contains(&wanted.as_str()),
            "the batch names the file under the subdirectory: {names:?}"
        );
    }

    #[test]
    fn the_feed_has_no_position_to_resume_from() {
        let tree = TempTree::new("rgy-rdcw-pos");
        let watch = RdcwWatch::new(&tree.root()).expect("the watch opens");
        assert_eq!(watch.position(), None);
    }

    fn notify_record(name: &str, next_offset: u32) -> Vec<u32> {
        let wide: Vec<u16> = name.encode_utf16().collect();
        let mut record = vec![0u32; 3 + wide.len().div_ceil(2)];
        unsafe {
            let info = record.as_mut_ptr() as *mut FILE_NOTIFY_INFORMATION;
            (*info).NextEntryOffset = next_offset;
            (*info).Action = FILE_ACTION_ADDED;
            (*info).FileNameLength = (wide.len() * 2) as u32;
            let units = core::ptr::addr_of_mut!((*info).FileName).cast::<u16>();
            for (i, unit) in wide.iter().enumerate() {
                units.add(i).write(*unit);
            }
        }
        record
    }

    #[test]
    fn a_chain_of_records_is_walked() {
        let mut first = notify_record("alpha.txt", 0);
        let second = notify_record("docs\\deep.txt", 0);
        let first_bytes = first.len() * 4;
        unsafe {
            let info = first.as_mut_ptr() as *mut FILE_NOTIFY_INFORMATION;
            (*info).NextEntryOffset = first_bytes as u32;
        }

        let mut buffer: Vec<u8> = first.iter().flat_map(|w| w.to_le_bytes()).collect();
        buffer.extend(second.iter().flat_map(|w| w.to_le_bytes()));
        let filled = buffer.len();
        buffer.extend(std::iter::repeat_n(0u8, 16));

        let records = records_in(&buffer, filled, r"C:\root");
        assert_eq!(records.len(), 2, "both records are read: {records:?}");
        assert_eq!(records[0].name, r"C:\root\alpha.txt");
        assert_eq!(records[1].name, r"C:\root\docs\deep.txt");
        assert_eq!(records[0].file_attributes & FILE_ATTRIBUTE_DIRECTORY, 0);
        assert_eq!(records[1].file_attributes & FILE_ATTRIBUTE_DIRECTORY, 0);
    }

    #[test]
    fn a_record_past_the_filled_part_is_not_read() {
        let record = notify_record("alpha.txt", 0);
        let mut buffer: Vec<u8> = record.iter().flat_map(|w| w.to_le_bytes()).collect();
        buffer.extend(std::iter::repeat_n(0u8, 16));

        let records = records_in(&buffer, 12, r"C:\root");
        assert!(records.is_empty(), "no record is read: {records:?}");
    }
}
