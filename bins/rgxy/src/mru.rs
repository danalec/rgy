// SPDX-License-Identifier: AGPL-3.0-only

//! Persistence for result usage history (`usage.tsv` in the daemon cache directory).
//!
//! Format (`v2`): `# rgy usage v2: count<TAB>last<TAB>path`, escape note, then
//! tab-separated entries with escaped paths (`\n`, `\r`, `\t`, `\\`). Stores
//! without the `v2` header are read unescaped for backwards compatibility.
//! Saves hold a file lock, re-read and merge under the lock, write to a
//! unique sibling temp file, and atomically rename into place. Corrupt (not
//! busy) files are quarantined as `.broken` on write.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rgy_launcher::text::{Lang, Text};
use rgy_launcher::usage::History;

/// Per-process sequence number for unique temp file names.
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

const RENAME_WAIT_MS: u64 = 2_000;
const READ_WAIT_MS: u64 = 2_000;
const LOCK_WAIT_MS: u64 = 2_000;
const WAIT_MS: u64 = 5;
const WAIT_MAX_MS: u64 = 100;

#[cfg(windows)]
const ERROR_SHARING_VIOLATION: i32 = 32;

const HEADER: &str = "# rgy usage v2: count\tlast\tpath";
const HEADER_NOTE: &str =
    "# the path is escaped: \\n, \\r, \\t and \\\\ are what a line cannot carry";

/// Path to `usage.tsv` inside the daemon cache directory.
pub fn store_path() -> Option<PathBuf> {
    let cache = rgy_proto::endpoint::cache_dir()?;
    Some(cache.join("rgy").join("usage.tsv"))
}

/// Current Unix timestamp in seconds.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0)
}

/// Load usage history. Missing files return empty; busy files retry up to `READ_WAIT_MS`.
pub fn load(path: &Path) -> Result<History, std::io::Error> {
    Ok(parse(&read_text(path)?))
}

/// Read a store file, treating `NotFound` as empty and retrying transient lock contention.
pub(crate) fn read_text(path: &Path) -> std::io::Result<String> {
    let deadline = Instant::now() + Duration::from_millis(READ_WAIT_MS);
    let mut wait = WAIT_MS;
    loop {
        match std::fs::read_to_string(path) {
            Ok(text) => return Ok(text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
            Err(err) => {
                if !busy(&err) || !wait_a_little(&deadline, &mut wait) {
                    return Err(err);
                }
            }
        }
    }
}

/// Sleep with exponential backoff until `deadline` is reached (returns `false` when expired).
fn wait_a_little(deadline: &Instant, wait: &mut u64) -> bool {
    if Instant::now() >= *deadline {
        return false;
    }
    std::thread::sleep(Duration::from_millis(*wait));
    *wait = (*wait * 2).min(WAIT_MAX_MS);
    true
}

/// Localized error message for an unreadable usage store.
pub fn read_error(err: &std::io::Error, lang: Lang) -> String {
    Text::for_lang(lang)
        .history_not_read
        .replace("{err}", &err.to_string())
}

/// Parse `usage.tsv`, skipping malformed lines and any trailing unterminated line.
pub fn parse(text: &str) -> History {
    let mut history = History::new();
    let lines: Vec<&str> = text.lines().collect();
    let escaped = text.starts_with(HEADER);
    let whole = text.ends_with('\n');
    for (index, line) in lines.iter().enumerate() {
        if !whole && index + 1 == lines.len() {
            break;
        }
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((count, rest)) = line.split_once('\t') else {
            continue;
        };
        let Some((last, path)) = rest.split_once('\t') else {
            continue;
        };
        let Ok(uses) = count.trim().parse::<u32>() else {
            continue;
        };
        let Ok(last) = last.trim().parse::<u64>() else {
            continue;
        };
        if uses == 0 || path.is_empty() {
            continue;
        }
        let path = if escaped {
            unescape_path(path)
        } else {
            path.to_string()
        };
        history.insert(&path, uses, last);
    }
    history
}

/// Atomically merge and persist `history` via lock + temp file + rename.
/// Uses `MOVEFILE_REPLACE_EXISTING` semantics (`std::fs::rename`), never unlinking first.
pub fn save(path: &Path, history: &History) -> std::io::Result<()> {
    save_with(path, |on_disk| Ok(render(&merge(&parse(on_disk), history))))
}

/// Locked read-modify-write helper shared across launcher TSV stores.
/// Returns `Err` on contention (`busy`); quarantines unreadable/foreign files.
pub(crate) fn save_with(
    path: &Path,
    what_to_write: impl Fn(&str) -> std::io::Result<String>,
) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _lock = Lock::take(&lock_path(path))?;
    let text = match read_text(path).and_then(|on_disk| what_to_write(&on_disk)) {
        Ok(text) => text,
        Err(err) => {
            if busy(&err) {
                return Err(err);
            }
            quarantine(path, err)?;
            what_to_write("")?
        }
    };
    let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
    write_text(path, &text, id)
}

fn quarantine(path: &Path, cause: std::io::Error) -> std::io::Result<()> {
    // Don't move a directory that happens to occupy the store path.
    if path.is_dir() {
        return Err(cause);
    }
    std::fs::rename(path, quarantine_path(path))
}

/// Merge `on_disk` and `caller` taking the max of `uses` and `last` per path.
fn merge(on_disk: &History, caller: &History) -> History {
    let mut merged = on_disk.clone();
    for entry in caller.entries() {
        match merged.get(&entry.path) {
            Some(known) => {
                let uses = known.uses.max(entry.uses);
                let last = known.last.max(entry.last);
                merged.insert(&entry.path, uses, last);
            }
            None => {
                merged.insert(&entry.path, entry.uses, entry.last);
            }
        }
    }
    merged
}

fn write_text(path: &Path, text: &str, id: u64) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = temp_path(path, id);
    if let Err(err) = std::fs::write(&temp, text) {
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    if let Err(err) = replace(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    Ok(())
}

/// Rename `temp` over `store`, retrying transient lock contention.
fn replace(temp: &Path, store: &Path) -> std::io::Result<()> {
    let deadline = Instant::now() + Duration::from_millis(RENAME_WAIT_MS);
    let mut wait = WAIT_MS;
    loop {
        match std::fs::rename(temp, store) {
            Ok(()) => return Ok(()),
            Err(err) => {
                if !busy(&err) || !wait_a_little(&deadline, &mut wait) {
                    return Err(err);
                }
            }
        }
    }
}

/// Sibling temp file so the rename stays on the same volume.
fn temp_path(path: &Path, id: u64) -> PathBuf {
    sibling(path, &format!(".{}.{id}.tmp", std::process::id()))
}

/// Dedicated lock file (the store itself is replaced on every save).
fn lock_path(path: &Path) -> PathBuf {
    sibling(path, ".lock")
}

fn quarantine_path(path: &Path) -> PathBuf {
    let mut name = sibling(path, ".broken");
    let mut number = 1;
    while std::fs::symlink_metadata(&name).is_ok() {
        name = sibling(path, &format!(".broken.{number}"));
        number += 1;
    }
    name
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = match path.file_name() {
        Some(name) => name.to_os_string(),
        None => OsString::from("usage.tsv"),
    };
    name.push(suffix);
    path.with_file_name(name)
}

/// OS advisory/exclusive file lock released automatically on process exit.
struct Lock {
    _file: std::fs::File,
}

impl Lock {
    fn take(path: &Path) -> std::io::Result<Lock> {
        let deadline = Instant::now() + Duration::from_millis(LOCK_WAIT_MS);
        let mut wait = WAIT_MS;
        loop {
            match Lock::once(path) {
                Ok(file) => return Ok(Lock { _file: file }),
                Err(err) => {
                    if !busy(&err) || !wait_a_little(&deadline, &mut wait) {
                        return Err(err);
                    }
                }
            }
        }
    }

    #[cfg(windows)]
    fn once(path: &Path) -> std::io::Result<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;

        // `share_mode(0)` gives an exclusive handle released when closed.
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(path)
    }

    #[cfg(unix)]
    fn once(path: &Path) -> std::io::Result<std::fs::File> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        unix_lock::take(&file)?;
        Ok(file)
    }
}

#[cfg(windows)]
fn busy(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
}

#[cfg(unix)]
fn busy(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::WouldBlock
}

#[cfg(unix)]
mod unix_lock {
    use std::io;
    use std::os::fd::AsRawFd;

    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;

    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }

    pub fn take(file: &std::fs::File) -> io::Result<()> {
        // SAFETY: `file` is open and `flock` only inspects its fd.
        let taken = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if taken == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// Render `history` as `usage.tsv` text.
pub fn render(history: &History) -> String {
    let mut text = String::from(HEADER);
    text.push('\n');
    text.push_str(HEADER_NOTE);
    text.push('\n');
    for entry in history.entries() {
        text.push_str(&entry.uses.to_string());
        text.push('\t');
        text.push_str(&entry.last.to_string());
        text.push('\t');
        text.push_str(&escape_path(&entry.path));
        text.push('\n');
    }
    text
}

/// Escape `\`, `\n`, `\r`, and `\t` for single-line TSV storage.
pub fn escape_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out
}

/// Reverse [`escape_path`], preserving unknown escapes and trailing backslashes verbatim.
pub fn unescape_path(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            escaped = false;
            match ch {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        out.push(ch);
    }
    if escaped {
        out.push('\\');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::{Arc, Barrier};

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rgy-rgxy-{name}-{}", std::process::id()))
    }

    fn temporary_files(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name.ends_with(".tmp"))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn the_store_survives_a_restart() {
        let dir = scratch("mru");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("usage.tsv");

        let mut history = History::new();
        history.record("C:/Users/dana/notes.txt", 1_000);
        history.record("C:/Users/dana/notes.txt", 2_000);
        save(&path, &history).expect("the store is written");

        let read = load(&path).expect("the store is read");
        let entry = read
            .get("C:/Users/dana/notes.txt")
            .expect("the history is there");
        assert_eq!(entry.uses, 2);
        assert_eq!(entry.last, 2_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_store_that_is_not_there_is_no_history() {
        let dir = scratch("mru-missing");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            load(&dir.join("usage.tsv"))
                .expect("no history, and no error")
                .is_empty()
        );
    }

    #[test]
    fn a_store_that_cannot_be_read_is_an_error() {
        let dir = scratch("mru-unreadable");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let path = dir.join("usage.tsv");
        std::fs::create_dir_all(&path).expect("the store's path is taken");
        assert!(load(&path).is_err(), "the store could not be read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_store_is_no_history_and_not_a_crash() {
        let text = "# rgy usage\nnot a number\t12\t/a.txt\n5\tnot a time\t/b.txt\n5\t12\n";
        let history = parse(text);
        assert!(history.is_empty(), "{:?}", history.entries());
    }

    #[test]
    fn a_truncated_store_keeps_what_it_can() {
        let text = "# rgy usage\n3\t1000\t/a.txt\n4\t2000\t/b.txt\n5\t3000\t/c.tx";
        let history = parse(text);
        assert_eq!(history.len(), 2);
        assert!(history.get("/a.txt").is_some());
        assert!(history.get("/c.tx").is_none());
    }

    #[test]
    fn a_path_may_carry_a_tab() {
        let history = parse("1\t1000\t/a/we\tird.txt\n");
        assert!(history.get("/a/we\tird.txt").is_some());
    }

    #[test]
    fn the_store_is_a_text_a_person_can_read() {
        let mut history = History::new();
        history.record("/a/notes.txt", 1_000);
        let text = render(&history);
        assert!(text.contains("/a/notes.txt"), "{text}");
        assert!(text.contains("1\t1000\t"), "{text}");
    }

    #[test]
    fn a_second_write_keeps_what_the_file_says() {
        let dir = scratch("mru-keep");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("usage.tsv");

        let mut first = History::new();
        first.record("C:/Users/dana/notes.txt", 1_000);
        save(&path, &first).expect("the store is written");

        let mut second = History::new();
        second.record("C:/Users/dana/other.txt", 2_000);
        save(&path, &second).expect("the store is written again");

        let read = load(&path).expect("the store is read");
        assert!(
            read.get("C:/Users/dana/notes.txt").is_some(),
            "{:?}",
            read.entries()
        );
        assert!(
            read.get("C:/Users/dana/other.txt").is_some(),
            "{:?}",
            read.entries()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_merge_does_not_lose_a_use() {
        let mut on_disk = History::new();
        on_disk.insert("/tmp/notes.txt", 3, 200);
        let mut caller = History::new();
        caller.insert("/tmp/notes.txt", 7, 100);
        let merged = merge(&on_disk, &caller);
        let entry = merged.get("/tmp/notes.txt").expect("the entry is there");
        assert_eq!(entry.uses, 7, "the count went backwards");
        assert_eq!(entry.last, 200, "the later time was lost");
    }

    #[test]
    fn two_writers_keep_every_entry() {
        let dir = scratch("mru-two-writers");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("usage.tsv");

        let mut first = History::new();
        first.record("/a/notes.txt", 1_000);
        let mut second = History::new();
        second.record("/b/other.txt", 2_000);

        let start = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for history in [first, second] {
            let start = Arc::clone(&start);
            let path = path.clone();
            handles.push(std::thread::spawn(move || {
                start.wait();
                save(&path, &history)
            }));
        }
        let mut failures = Vec::new();
        for handle in handles {
            if let Err(err) = handle.join().expect("the writer") {
                failures.push(err.to_string());
            }
        }
        assert!(failures.is_empty(), "a writer's save failed: {failures:?}");

        let read = load(&path).expect("the store is read");
        assert!(
            read.get("/a/notes.txt").is_some(),
            "the first writer's entry is gone: {:?}",
            read.entries()
        );
        assert!(
            read.get("/b/other.txt").is_some(),
            "the second writer's entry is gone: {:?}",
            read.entries()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_that_cannot_be_written_leaves_the_old_store() {
        let dir = scratch("mru-unwritable");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("usage.tsv");

        let mut history = History::new();
        history.record("C:/Users/dana/notes.txt", 1_000);
        save(&path, &history).expect("the store is written");
        let before = std::fs::read(&path).expect("the store is there");

        std::fs::create_dir_all(temp_path(&path, 7)).expect("the temporary path is taken");

        let mut other = History::new();
        other.record("C:/Users/dana/other.txt", 2_000);
        assert!(
            write_text(&path, &render(&other), 7).is_err(),
            "the write cannot finish"
        );

        assert_eq!(
            std::fs::read(&path).expect("the old store is there"),
            before,
            "the old store survived the failed write"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Hold the store without `FILE_SHARE_DELETE` so rename fails and verify
    /// the original file stays intact with no leftover `.tmp`.
    #[cfg(windows)]
    #[test]
    fn a_write_that_cannot_replace_leaves_the_old_store() {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;

        let dir = scratch("mru-locked");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("usage.tsv");

        let mut history = History::new();
        history.record("C:/Users/dana/notes.txt", 1_000);
        save(&path, &history).expect("the store is written");
        let before = std::fs::read(&path).expect("the store is there");

        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&path)
            .expect("the store is held");

        let mut other = History::new();
        other.record("C:/Users/dana/other.txt", 2_000);
        assert!(save(&path, &other).is_err(), "the store cannot be replaced");

        assert_eq!(
            std::fs::read(&path).expect("the old store is there"),
            before,
            "the old store survived the failed write"
        );
        assert!(
            temporary_files(&dir).is_empty(),
            "a temporary file was left behind"
        );
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A sharing violation (`share_mode(0)`) must fail without quarantining the file.
    #[cfg(windows)]
    #[test]
    fn a_store_that_is_held_is_not_moved_aside() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = scratch("mru-held");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("usage.tsv");

        let mut history = History::new();
        history.record("C:/Users/dana/notes.txt", 1_000);
        save(&path, &history).expect("the store is written");
        let before = std::fs::read(&path).expect("the store is there");

        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .expect("the store is held");

        let mut other = History::new();
        other.record("C:/Users/dana/other.txt", 2_000);
        assert!(save(&path, &other).is_err(), "the store cannot be read");

        drop(held);
        assert_eq!(
            std::fs::read(&path).expect("the store is there"),
            before,
            "the store survived the failed write"
        );
        assert!(
            !quarantine_path(&path).exists(),
            "the store was moved aside"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_rename_leaves_no_temporary_file() {
        let dir = scratch("mru-failed-rename");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("usage.tsv");

        std::fs::create_dir_all(&path).expect("the store's path is taken");

        let mut history = History::new();
        history.record("C:/Users/dana/notes.txt", 1_000);
        assert!(save(&path, &history).is_err(), "the move cannot happen");

        assert!(path.is_dir(), "the store's path is still a directory");
        assert!(
            temporary_files(&dir).is_empty(),
            "a temporary file was left behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Stress 8 concurrent writers across 40 rounds; retries on `WouldBlock` match
    /// launcher behavior (CI runners hit the 2s `LOCK_WAIT_MS` bound, measured 2026-11-04).
    #[test]
    fn concurrent_writers_lose_no_update_and_leave_no_temporary_file() {
        const WRITERS: usize = 8;
        const ROUNDS: usize = 40;
        const TRIES: u32 = 20;

        let dir = scratch("mru-concurrent");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("usage.tsv");

        let start = Arc::new(Barrier::new(WRITERS));
        let mut handles = Vec::new();
        for writer in 0..WRITERS {
            let start = Arc::clone(&start);
            let path = path.clone();
            handles.push(std::thread::spawn(move || {
                start.wait();
                // Accumulate across rounds so a retry re-saves any previously refused entry.
                let mut history = History::new();
                let mut dropped = Vec::new();
                for round in 0..ROUNDS {
                    history.record(&format!("/writer-{writer}/round-{round}.txt"), 1_000);
                    if let Err(err) = save_trying(&path, &history, TRIES) {
                        dropped.push(format!("writer {writer} round {round}: {err}"));
                    }
                }
                if let Err(err) = save_trying(&path, &history, TRIES) {
                    dropped.push(format!("writer {writer} at the end: {err}"));
                }
                dropped
            }));
        }
        let mut dropped = Vec::new();
        for handle in handles {
            dropped.extend(handle.join().expect("the writer"));
        }
        assert!(
            dropped.is_empty(),
            "a writer's update was dropped: {dropped:?}"
        );

        let read = load(&path).expect("the store is read");
        assert_eq!(
            read.len(),
            WRITERS * ROUNDS,
            "the store lost entries: {:?}",
            read.entries()
        );
        for writer in 0..WRITERS {
            for round in 0..ROUNDS {
                let entry = format!("/writer-{writer}/round-{round}.txt");
                assert!(read.get(&entry).is_some(), "the entry of {entry} is gone");
            }
        }

        assert!(
            temporary_files(&dir).is_empty(),
            "a temporary file was left behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn save_trying(path: &Path, history: &History, tries: u32) -> std::io::Result<()> {
        let mut attempt = 0;
        loop {
            match save(path, history) {
                Ok(()) => return Ok(()),
                Err(err) if busy(&err) && attempt < tries => {
                    attempt += 1;
                    let wait = (10 * attempt).min(100);
                    std::thread::sleep(Duration::from_millis(u64::from(wait)));
                }
                Err(err) => return Err(err),
            }
        }
    }

    #[test]
    fn a_path_with_a_newline_survives_the_store() {
        let dir = scratch("mru-newline");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("usage.tsv");

        let tricky = "/a/we\nird.txt";
        let mut history = History::new();
        history.record(tricky, 1_000);
        save(&path, &history).expect("the store is written");

        let text = std::fs::read_to_string(&path).expect("the store is there");
        assert_eq!(text.lines().count(), 3, "{text}");
        assert!(text.contains("we\\nird.txt"), "{text}");

        let read = load(&path).expect("the store is read");
        assert!(
            read.get(tricky).is_some(),
            "the path did not survive: {:?}",
            read.entries()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_escape_round_trips() {
        let paths = [
            "/a/plain.txt",
            "/a/we\tird.txt",
            "/a/we\nird.txt",
            "/a/we\\ird.txt",
            "/a/we\\nird.txt",
            "/a/ção — ñ.txt",
        ];
        for path in paths {
            let mut history = History::new();
            history.record(path, 1_000);
            let read = parse(&render(&history));
            assert!(read.get(path).is_some(), "{path} did not survive");
            assert_eq!(unescape_path(&escape_path(path)), path);
        }
    }

    #[test]
    fn a_store_written_before_the_escape_is_still_read() {
        let old = parse("# rgy usage: count\tlast\tpath\n3\t1000\t/a/we\\nird.txt\n");
        let entry = old.get("/a/we\\nird.txt").expect("the path is there");
        assert_eq!(entry.uses, 3);
        assert_eq!(entry.last, 1000);

        let old = parse("3\t1000\t/a/we\\nird.txt\n");
        assert!(old.get("/a/we\\nird.txt").is_some());
    }

    #[test]
    fn the_header_tells_the_two_formats_apart() {
        let old = parse("# rgy usage: count\tlast\tpath\n1\t1000\t/a/we\\nird.txt\n");
        let new = parse("# rgy usage v2: count\tlast\tpath\n1\t1000\t/a/we\\\\nird.txt\n");
        assert!(old.get("/a/we\\nird.txt").is_some(), "{:?}", old.entries());
        assert!(new.get("/a/we\\nird.txt").is_some(), "{:?}", new.entries());
    }

    #[test]
    fn a_store_that_cannot_be_read_is_moved_aside_and_written_again() {
        let dir = scratch("mru-recover");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let path = dir.join("usage.tsv");
        let broken = [0xff_u8, 0xfe, 0x00];
        std::fs::write(&path, broken).expect("the broken store is there");

        let mut history = History::new();
        history.record("/a/notes.txt", 1_000);
        save(&path, &history).expect("the store is written again");

        let read = load(&path).expect("the store is read");
        assert!(
            read.get("/a/notes.txt").is_some(),
            "the entry did not survive: {:?}",
            read.entries()
        );

        let aside = dir.join("usage.tsv.broken");
        assert_eq!(
            std::fs::read(&aside).expect("the broken store is there"),
            broken,
            "the broken store was not kept"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
