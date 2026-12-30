// SPDX-License-Identifier: AGPL-3.0-only

//! Unprivileged Windows live-change feed via `ReadDirectoryChangesW` (uses

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::mem::offset_of;

use crate::win::{
    self, ERROR_INVALID_PARAMETER, ERROR_IO_PENDING, ERROR_NOTIFY_ENUM_DIR, FILE_ACTION_ADDED,
    FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_INFORMATION,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, HANDLE, OPEN_EXISTING, OVERLAPPED,
};
use rgy_discovery::{
    ChangeBatch, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE, USN_REASON_RENAME_NEW_NAME,
    USN_REASON_RENAME_OLD_NAME, UsnRecord, Watch,
};

#[cfg(test)]
extern crate std;

/// 1 MiB DWORD-aligned receive buffer for local NTFS (16x larger than 64 KiB).
const DEFAULT_BUFFER_WORDS: usize = 256 * 1024;

/// 64 KiB fallback buffer for SMB/network shares (Windows rejects > 64 KiB with error 87).
const SMB_BUFFER_WORDS: usize = 16 * 1024;

/// Trailing slack so reading the final `FILE_NOTIFY_INFORMATION` header (4 bytes longer than `HEADER_BYTES` + 1 wchar) never reads past the buffer.
const SLACK_WORDS: usize = 4;

/// Offset of `FileName` inside `FILE_NOTIFY_INFORMATION`.
const HEADER_BYTES: usize = offset_of!(FILE_NOTIFY_INFORMATION, FileName);

/// Watch namespace changes only (creates, deletes, renames).
///
/// Omitting `FILE_NOTIFY_CHANGE_SIZE`, `FILE_NOTIFY_CHANGE_LAST_WRITE`, and
/// `FILE_NOTIFY_CHANGE_CREATION` avoids browser cache / SQLite / log write
/// storms that otherwise flood the kernel buffer without changing any filename.
const NOTIFY_FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME;

enum ArmOutcome {
    Armed,
    Overflow(String),
    Err(String),
}

struct Slot {
    buffer: Box<[u32]>,
    overlapped: Box<OVERLAPPED>,
    event: HANDLE,
    pending: bool,
}

impl Slot {
    fn new(max_words: usize) -> Result<Slot, String> {
        let event = win::create_event_w(true, false)
            .map_err(|code| format!("CreateEventW failed (win32 error {code})"))?;
        let mut overlapped: OVERLAPPED = unsafe { core::mem::zeroed() };
        overlapped.hEvent = event;
        Ok(Slot {
            buffer: vec![0u32; max_words + SLACK_WORDS].into_boxed_slice(),
            overlapped: Box::new(overlapped),
            event,
            pending: false,
        })
    }

    fn reset_overlapped(&mut self) {
        let event = self.event;
        *self.overlapped = unsafe { core::mem::zeroed() };
        self.overlapped.hEvent = event;
    }

    fn storage(&self) -> &[u8] {
        let bytes = self.buffer.len() * core::mem::size_of::<u32>();
        // SAFETY: `self.buffer` is a live allocation of whole `u32`s, read through a shared borrow.
        unsafe { core::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), bytes) }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if !win::is_invalid(self.event) {
            let _ = win::close_handle(self.event);
            self.event = core::ptr::null_mut();
        }
    }
}

fn should_fallback_buffer(code: u32, current_words: usize) -> bool {
    code == ERROR_INVALID_PARAMETER && current_words > SMB_BUFFER_WORDS
}

fn buffer_kib(words: usize) -> usize {
    (words * core::mem::size_of::<u32>()) / 1024
}

fn action_to_reason(action: u32) -> u32 {
    match action {
        FILE_ACTION_ADDED => USN_REASON_FILE_CREATE,
        FILE_ACTION_REMOVED => USN_REASON_FILE_DELETE,
        FILE_ACTION_RENAMED_OLD_NAME => USN_REASON_RENAME_OLD_NAME,
        FILE_ACTION_RENAMED_NEW_NAME => USN_REASON_RENAME_NEW_NAME,
        _ => 0,
    }
}

/// Double-buffered overlapped `ReadDirectoryChangesW` directory watch; cancels pending I/O and closes handles on drop.
pub struct RdcwWatch {
    handle: HANDLE,
    root: String,
    slots: [Slot; 2],
    active: usize,
    buffer_words: usize,
    pending_initial_rescan: Option<String>,
    rescan_reason: Option<String>,
    notice: Option<String>,
}

// Handles and boxed overlapped buffers are exclusively owned, cancelled, and closed on drop.
unsafe impl Send for RdcwWatch {}

impl RdcwWatch {
    /// Open and immediately arm a recursive overlapped watch on `root` (using its `\\?\` verbatim path).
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
            // Backup semantics open a directory; overlapped keeps the kernel buffer drained while callers process batches.
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
        )
        .map_err(|code| format!("cannot watch {text} (win32 error {code})"))?;

        let slot0 = match Slot::new(DEFAULT_BUFFER_WORDS) {
            Ok(s) => s,
            Err(e) => {
                let _ = win::close_handle(handle);
                return Err(e);
            }
        };
        let slot1 = match Slot::new(DEFAULT_BUFFER_WORDS) {
            Ok(s) => s,
            Err(e) => {
                let _ = win::close_handle(handle);
                return Err(e);
            }
        };

        let mut watch = RdcwWatch {
            handle,
            root: text,
            slots: [slot0, slot1],
            active: 0,
            buffer_words: DEFAULT_BUFFER_WORDS,
            pending_initial_rescan: None,
            rescan_reason: None,
            notice: None,
        };
        match watch.arm(0) {
            ArmOutcome::Armed => {}
            ArmOutcome::Overflow(msg) => {
                watch.pending_initial_rescan = Some(msg);
            }
            ArmOutcome::Err(e) => return Err(e),
        }
        Ok(watch)
    }

    fn arm(&mut self, idx: usize) -> ArmOutcome {
        loop {
            let words = self.buffer_words;
            let slot = &mut self.slots[idx];
            let _ = win::reset_event(slot.event);
            slot.reset_overlapped();
            let writable_bytes = words * core::mem::size_of::<u32>();
            // SAFETY: `words <= DEFAULT_BUFFER_WORDS < slot.buffer.len()` is a live pinned allocation of whole `u32`s.
            let buf = unsafe {
                core::slice::from_raw_parts_mut(
                    slot.buffer.as_mut_ptr().cast::<u8>(),
                    writable_bytes,
                )
            };
            let res = win::read_directory_changes_w(
                self.handle,
                buf,
                true,
                NOTIFY_FILTER,
                None,
                Some(&mut slot.overlapped),
            );
            match res {
                Ok(()) | Err(ERROR_IO_PENDING) => {
                    slot.pending = true;
                    return ArmOutcome::Armed;
                }
                Err(code) if should_fallback_buffer(code, words) => {
                    self.buffer_words = SMB_BUFFER_WORDS;
                    self.notice = Some(format!(
                        "ReadDirectoryChangesW buffer ({} KiB) rejected with win32 error {code}; falling back to {} KiB for {}",
                        buffer_kib(words),
                        buffer_kib(SMB_BUFFER_WORDS),
                        self.root
                    ));
                    continue;
                }
                Err(ERROR_NOTIFY_ENUM_DIR) => {
                    slot.pending = false;
                    return ArmOutcome::Overflow(format!(
                        "buffer overflow (ERROR_NOTIFY_ENUM_DIR, {ERROR_NOTIFY_ENUM_DIR}, buffer={} KiB)",
                        buffer_kib(words)
                    ));
                }
                Err(code) => {
                    slot.pending = false;
                    return ArmOutcome::Err(format!(
                        "ReadDirectoryChangesW failed (win32 error {code})"
                    ));
                }
            }
        }
    }

    fn records(&self, idx: usize, filled: usize) -> Vec<UsnRecord> {
        records_in(self.slots[idx].storage(), filled, &self.root)
    }
}

impl Watch for RdcwWatch {
    fn next_batch(&mut self) -> Result<ChangeBatch, String> {
        if let Some(reason) = self.pending_initial_rescan.take() {
            self.rescan_reason = Some(reason);
            return Ok(ChangeBatch::Rescan);
        }
        loop {
            let done_idx = self.active;
            if !self.slots[done_idx].pending {
                match self.arm(done_idx) {
                    ArmOutcome::Armed => {}
                    ArmOutcome::Overflow(msg) => {
                        self.rescan_reason = Some(msg);
                        return Ok(ChangeBatch::Rescan);
                    }
                    ArmOutcome::Err(e) => return Err(e),
                }
            }

            let res = {
                let slot = &mut self.slots[done_idx];
                let out = win::get_overlapped_result(self.handle, &mut slot.overlapped, true);
                slot.pending = false;
                out
            };
            self.active = 1 - done_idx;

            match res {
                Ok(filled) => {
                    // Re-arm the alternate buffer before parsing `done_idx` so kernel draining never pauses.
                    let rearm = if !self.slots[self.active].pending {
                        self.arm(self.active)
                    } else {
                        ArmOutcome::Armed
                    };
                    match rearm {
                        ArmOutcome::Armed => {}
                        ArmOutcome::Overflow(msg) => {
                            self.rescan_reason = Some(msg);
                            return Ok(ChangeBatch::Rescan);
                        }
                        ArmOutcome::Err(e) => return Err(e),
                    }
                    if filled == 0 {
                        self.rescan_reason = Some(format!(
                            "buffer overflow (0 bytes returned, buffer={} KiB)",
                            buffer_kib(self.buffer_words)
                        ));
                        return Ok(ChangeBatch::Rescan);
                    }
                    return Ok(ChangeBatch::Events(self.records(done_idx, filled as usize)));
                }
                Err(code) if should_fallback_buffer(code, self.buffer_words) => {
                    let prev_kib = buffer_kib(self.buffer_words);
                    self.buffer_words = SMB_BUFFER_WORDS;
                    self.notice = Some(format!(
                        "ReadDirectoryChangesW buffer ({prev_kib} KiB) rejected with win32 error {code}; falling back to {} KiB for {}",
                        buffer_kib(SMB_BUFFER_WORDS),
                        self.root
                    ));
                    continue;
                }
                Err(ERROR_NOTIFY_ENUM_DIR) => {
                    let msg = format!(
                        "buffer overflow (ERROR_NOTIFY_ENUM_DIR, {ERROR_NOTIFY_ENUM_DIR}, buffer={} KiB)",
                        buffer_kib(self.buffer_words)
                    );
                    let _ = self.arm(self.active);
                    self.rescan_reason = Some(msg);
                    return Ok(ChangeBatch::Rescan);
                }
                Err(code) => {
                    return Err(format!("ReadDirectoryChangesW failed (win32 error {code})"));
                }
            }
        }
    }

    /// Always `None`: `ReadDirectoryChangesW` has no replayable cursor.
    fn position(&self) -> Option<u64> {
        None
    }

    fn take_rescan_reason(&mut self) -> Option<String> {
        self.rescan_reason.take()
    }

    fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }
}

impl Drop for RdcwWatch {
    fn drop(&mut self) {
        if !win::is_invalid(self.handle) {
            for slot in &mut self.slots {
                if slot.pending {
                    let _ = win::cancel_io_ex(self.handle, Some(&mut slot.overlapped));
                    let _ = win::get_overlapped_result(self.handle, &mut slot.overlapped, true);
                    slot.pending = false;
                }
            }
            let _ = win::close_handle(self.handle);
            self.handle = core::ptr::null_mut();
        }
        for slot in &mut self.slots {
            if !win::is_invalid(slot.event) {
                let _ = win::close_handle(slot.event);
                slot.event = core::ptr::null_mut();
            }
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
        out.push(record(root, &name, action_to_reason(info.Action)));
        if next == 0 {
            break;
        }
        offset = match offset.checked_add(next) {
            Some(o) => o,
            None => break,
        };
    }
    out
}

fn utf16_at(storage: &[u8], at: usize, units: usize) -> String {
    // SAFETY: the name lies inside the buffer, at a DWORD-aligned offset, and the units are the ones the platform wrote.
    let wide =
        unsafe { core::slice::from_raw_parts(storage.as_ptr().add(at).cast::<u16>(), units) };
    String::from_utf16_lossy(wide)
}

/// Convert a notification into a file-granular `UsnRecord` (no FRN/USN/dir bit, action mapped to `reason`).
fn record(root: &str, name: &str, reason: u32) -> UsnRecord {
    UsnRecord {
        file_reference: 0,
        parent_reference: 0,
        usn: 0,
        reason,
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

    #[test]
    fn action_codes_map_to_usn_reasons() {
        assert_eq!(action_to_reason(FILE_ACTION_ADDED), USN_REASON_FILE_CREATE);
        assert_eq!(
            action_to_reason(FILE_ACTION_REMOVED),
            USN_REASON_FILE_DELETE
        );
        assert_eq!(
            action_to_reason(FILE_ACTION_RENAMED_OLD_NAME),
            USN_REASON_RENAME_OLD_NAME
        );
        assert_eq!(
            action_to_reason(FILE_ACTION_RENAMED_NEW_NAME),
            USN_REASON_RENAME_NEW_NAME
        );
        assert_eq!(action_to_reason(crate::win::FILE_ACTION_MODIFIED), 0);
    }

    #[test]
    fn smb_fallback_only_shrinks_oversized_buffers_once() {
        assert!(should_fallback_buffer(
            ERROR_INVALID_PARAMETER,
            DEFAULT_BUFFER_WORDS
        ));
        assert!(!should_fallback_buffer(
            ERROR_INVALID_PARAMETER,
            SMB_BUFFER_WORDS
        ));
        assert!(!should_fallback_buffer(
            ERROR_NOTIFY_ENUM_DIR,
            DEFAULT_BUFFER_WORDS
        ));
    }

    #[test]
    fn watch_is_armed_before_first_next_batch() {
        let tree = TempTree::new("rgy-rdcw-prearm");
        let root = tree.root();
        let text = tree.text();
        let file = tree.join("early.txt");

        let mut watch = RdcwWatch::new(&root).expect("the watch opens and arms");
        std::fs::write(&file, b"early").unwrap();

        let wanted = format!("{text}\\early.txt");
        match watch.next_batch().expect("first batch succeeds") {
            ChangeBatch::Events(records) => {
                assert!(
                    records
                        .iter()
                        .any(|r| r.name == wanted && r.reason == USN_REASON_FILE_CREATE),
                    "pre-armed watch missed early file create: {records:?}"
                );
            }
            ChangeBatch::Rescan => panic!("unexpected rescan on single file create"),
        }
    }
}
