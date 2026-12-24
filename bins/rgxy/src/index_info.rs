// SPDX-License-Identifier: AGPL-3.0-only

//! The panel's two advanced rows about the name index: what it is, and how

use std::path::{Path, PathBuf};

pub use rgy_search_ui::Deleted;

/// The sidecar's name: the blob's with `.meta` appended.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn sidecar(blob: &Path) -> PathBuf {
    let mut name = blob.as_os_str().to_os_string();
    name.push(".meta");
    PathBuf::from(name)
}

/// The rules file beside the blob: the blob's with its extension `rules`.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn rules_file(blob: &Path) -> PathBuf {
    blob.with_extension("rules")
}

/// Where the Windows `rgy-searchd` service stores the index corresponding to `local_blob` (`%ProgramData%\rgy\<same-digest>.idx`).
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn service_blob(local_blob: &Path) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    service_blob_from(
        local_blob,
        std::env::var_os("ProgramData").as_deref(),
        std::env::var_os("RGY_INDEX_DIR").as_deref(),
    )
}

/// Pure form of [`service_blob`] for deterministic tests.
pub fn service_blob_from(
    local_blob: &Path,
    program_data: Option<&std::ffi::OsStr>,
    index_dir_override: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if index_dir_override.is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let base = program_data.filter(|v| !v.is_empty())?;
    let name = local_blob.file_name()?;
    Some(PathBuf::from(base).join("rgy").join(name))
}

/// Where a displayed name index blob lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexOrigin {
    Local,
    /// Windows service directory (`%ProgramData%\rgy`).
    Service,
}

impl IndexOrigin {
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "freebsd")),
        allow(dead_code)
    )]
    pub fn label(self, lang: rgy_launcher::text::Lang) -> &'static str {
        match self {
            IndexOrigin::Local => rgy_launcher::text::index_origin_local(lang),
            IndexOrigin::Service => rgy_launcher::text::index_origin_service(lang),
        }
    }
}

/// Pick the index blob and its origin between `local` and the optional Windows service blob (`%ProgramData%\rgy\<same-digest>.idx`).
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn pick_readable_with_origin(local: &Path, service: Option<&Path>) -> (PathBuf, IndexOrigin) {
    let local_m = rgy_name_core::persist::measure(local);
    let service_m = service.and_then(rgy_name_core::persist::measure);
    match (local_m, service_m) {
        (Some((_, _, _, lb)), Some((_, _, _, sb))) => {
            let svc = service.expect("measured service path");
            match (lb, sb) {
                (Some(l), Some(s)) if s > l => (svc.to_path_buf(), IndexOrigin::Service),
                (None, Some(_)) => (svc.to_path_buf(), IndexOrigin::Service),
                _ => (local.to_path_buf(), IndexOrigin::Local),
            }
        }
        (None, Some(_)) => (
            service.expect("measured service path").to_path_buf(),
            IndexOrigin::Service,
        ),
        _ => (local.to_path_buf(), IndexOrigin::Local),
    }
}

/// Pick the index blob to measure/display between `local` and the optional Windows service blob (`%ProgramData%\rgy\<same-digest>.idx`).
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn pick_readable_blob(local: &Path, service: Option<&Path>) -> PathBuf {
    pick_readable_with_origin(local, service).0
}

/// Convenience wrapper combining [`service_blob`] and [`pick_readable_blob`].
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn readable_blob(local: &Path) -> PathBuf {
    readable_blob_with_origin(local).0
}

/// Convenience wrapper returning both the resolved readable blob and its origin.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn readable_blob_with_origin(local: &Path) -> (PathBuf, IndexOrigin) {
    let svc = service_blob(local);
    pick_readable_with_origin(local, svc.as_deref())
}

/// Count and total byte size of other `.idx` cache files (plus their `.meta`/`.rules` sidecars) beside `active_local` in the local cache directory.
pub fn orphan_caches(active_local: &Path) -> (usize, u64) {
    let Some(dir) = active_local.parent() else {
        return (0, 0);
    };
    let Some(keep) = active_local.file_name() else {
        return (0, 0);
    };
    orphan_caches_in(dir, keep)
}

/// Pure directory scan backing [`orphan_caches`].
pub fn orphan_caches_in(dir: &Path, keep_file_name: &std::ffi::OsStr) -> (usize, u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    let mut count = 0usize;
    let mut bytes = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("idx") {
            continue;
        }
        if path.file_name() == Some(keep_file_name) {
            continue;
        }
        count += 1;
        bytes = bytes.saturating_add(entry.metadata().map_or(0, |m| m.len()));
        for extra in [sidecar(&path), rules_file(&path)] {
            if let Ok(meta) = std::fs::metadata(&extra) {
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    (count, bytes)
}

/// Maximum wait retrying file deletion while index readers release handles.
const DELETE_RETRY_PATIENCE: std::time::Duration = std::time::Duration::from_secs(3);

/// Poll interval between deletion retries on transient sharing/lock errors.
const DELETE_RETRY_POLL: std::time::Duration = std::time::Duration::from_millis(150);

/// True when `image_path` is a known `rgy` reader binary (`searchd`, `searchctl`, `zen-rs`), excluding `rgxy` itself so callers never terminate the running
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn is_index_reader_image(image_path: &str) -> bool {
    let base = image_path.rsplit(['\\', '/']).next().unwrap_or(image_path);
    let stem = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .unwrap_or(base);
    stem.eq_ignore_ascii_case("searchd")
        || stem.eq_ignore_ascii_case("searchctl")
        || stem.eq_ignore_ascii_case("zen-rs")
}

/// True when `image_path` is a reader binary of THIS installation: a reader by name that lives under `dir`, the directory the launcher runs from (the tuned
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn is_installation_reader(image_path: &str, dir: &str) -> bool {
    rgy_autostart::installation_binary_name(image_path, dir).is_some_and(is_index_reader_image)
}

/// A reader holds the file: the delete was refused (`ERROR_ACCESS_DENIED`), the file is open without share-delete (`ERROR_SHARING_VIOLATION`), or a byte-range
fn is_retryable_lock_error(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    matches!(err.raw_os_error(), Some(5) | Some(32) | Some(33))
}

fn remove_with_retry(path: &Path, patience: std::time::Duration) -> std::io::Result<()> {
    let deadline = std::time::Instant::now() + patience;
    loop {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Err(err),
            Err(err) if is_retryable_lock_error(&err) && std::time::Instant::now() < deadline => {
                std::thread::sleep(DELETE_RETRY_POLL);
            }
            Err(err) => return Err(err),
        }
    }
}

/// Returns true if any of the index files (`blob`, `.meta`, `.rules`) exist on disk.
pub fn exists_any(blob: &Path) -> bool {
    [sidecar(blob), rules_file(blob), blob.to_path_buf()]
        .iter()
        .any(|p| p.exists())
}

/// Removes the index's files, and stops the index readers only when one of them holds a file.
struct Releaser<F>
where
    F: FnOnce() -> Result<(), String>,
{
    stop: Option<F>,
    stop_err: Option<String>,
}

impl<F> Releaser<F>
where
    F: FnOnce() -> Result<(), String>,
{
    fn new(stop: F) -> Self {
        Self {
            stop: Some(stop),
            stop_err: None,
        }
    }

    /// Remove one file. When a reader holds it, the readers are stopped once and the removal is retried.
    fn remove(&mut self, path: &Path) -> std::io::Result<()> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(err),
            Err(err) if is_retryable_lock_error(&err) => {
                if let Some(stop) = self.stop.take() {
                    self.stop_err = stop().err();
                }
                remove_with_retry(path, DELETE_RETRY_PATIENCE)
            }
            Err(err) => Err(err),
        }
    }

    /// The reason the stop was refused, to be said when a removal failed as well.
    fn stop_failure(&self) -> Option<&str> {
        self.stop_err.as_deref()
    }
}

/// The removal's reason, with the stop's own refusal behind it when there was one.
fn with_stop_failure(reason: String, stop: Option<&str>) -> String {
    match stop {
        Some(stop) => format!("{reason} (stop failed: {stop})"),
        None => reason,
    }
}

/// Delete `blob` and sidecars; the readers are stopped only when one of them holds a file.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn delete_releasing<F>(stop_readers: F, blob: &Path) -> Result<Deleted, String>
where
    F: FnOnce() -> Result<(), String>,
{
    if !exists_any(blob) {
        return Ok(Deleted::Nothing);
    }
    let mut release = Releaser::new(stop_readers);
    delete_with(&mut release, blob)
        .map_err(|reason| with_stop_failure(reason, release.stop_failure()))
}

/// Remove the orphan `.idx` caches beside `active_local`; the readers are stopped only when one of them holds a file.
pub fn clean_orphans_releasing<F>(
    stop_readers: F,
    active_local: &Path,
    dry_run: bool,
) -> Result<OrphanReport, String>
where
    F: FnOnce() -> Result<(), String>,
{
    if dry_run {
        return clean_orphan_caches(active_local, true);
    }
    let (count, _) = orphan_caches(active_local);
    if count == 0 {
        return Ok(OrphanReport::default());
    }
    let Some(dir) = active_local.parent() else {
        return Ok(OrphanReport::default());
    };
    let Some(keep) = active_local.file_name() else {
        return Ok(OrphanReport::default());
    };
    let mut release = Releaser::new(stop_readers);
    clean_orphans_in_with(&mut release, dir, keep, false)
        .map_err(|reason| with_stop_failure(reason, release.stop_failure()))
}

/// Summary of scanning or removing orphan `.idx` cache files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrphanReport {
    pub indexes: usize,
    pub files: usize,
    pub bytes: u64,
    pub paths: Vec<PathBuf>,
}

/// Remove (or preview with `dry_run`) orphan `.idx` files and their sidecars beside `active_local` inside the per-user cache directory.
pub fn clean_orphan_caches(active_local: &Path, dry_run: bool) -> Result<OrphanReport, String> {
    let Some(dir) = active_local.parent() else {
        return Ok(OrphanReport::default());
    };
    let Some(keep) = active_local.file_name() else {
        return Ok(OrphanReport::default());
    };
    clean_orphan_caches_in(dir, keep, dry_run)
}

/// Pure directory implementation backing [`clean_orphan_caches`]: nothing is stopped to remove the files, so a reader that holds one is reported and not ended.
pub fn clean_orphan_caches_in(
    dir: &Path,
    keep_file_name: &std::ffi::OsStr,
    dry_run: bool,
) -> Result<OrphanReport, String> {
    let mut release = Releaser::new(|| Ok(()));
    clean_orphans_in_with(&mut release, dir, keep_file_name, dry_run)
}

/// [`clean_orphan_caches_in`] with the readers' stop: called once, and only if a file is held.
fn clean_orphans_in_with<F>(
    release: &mut Releaser<F>,
    dir: &Path,
    keep_file_name: &std::ffi::OsStr,
    dry_run: bool,
) -> Result<OrphanReport, String>
where
    F: FnOnce() -> Result<(), String>,
{
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(OrphanReport::default());
        }
        Err(err) => return Err(format!("{}: {err}", dir.display())),
    };
    let mut blobs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("idx") {
            continue;
        }
        if path.file_name() == Some(keep_file_name) {
            continue;
        }
        blobs.push(path);
    }
    blobs.sort();
    let mut report = OrphanReport::default();
    for blob in blobs {
        let targets = [sidecar(&blob), rules_file(&blob), blob.clone()];
        let mut blob_has_file = false;
        for path in &targets {
            let meta = match std::fs::metadata(path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(format!("{}: {err}", path.display())),
            };
            if !meta.is_file() {
                continue;
            }
            if !dry_run {
                match release.remove(path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(format!("{}: {err}", path.display())),
                }
            }
            report.files += 1;
            report.bytes = report.bytes.saturating_add(meta.len());
            blob_has_file = true;
        }
        if blob_has_file {
            report.indexes += 1;
            report.paths.push(blob);
        }
    }
    Ok(report)
}

/// Delete the index at `blob`: the blob, its sidecar and its rules.
#[cfg(test)]
pub fn delete(blob: &Path) -> Result<Deleted, String> {
    let mut release = Releaser::new(|| Ok(()));
    delete_with(&mut release, blob)
}

/// [`delete`] with the readers' stop: called once, and only if a file is held.
fn delete_with<F>(release: &mut Releaser<F>, blob: &Path) -> Result<Deleted, String>
where
    F: FnOnce() -> Result<(), String>,
{
    let names = [sidecar(blob), rules_file(blob), blob.to_path_buf()];
    let mut removed = 0usize;
    for path in &names {
        match release.remove(path) {
            Ok(()) => removed += 1,
            // Not there: nothing to count, and nothing to complain about.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("{}: {err}", path.display())),
        }
    }
    Ok(if removed == 0 {
        Deleted::Nothing
    } else {
        Deleted::Files(removed)
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rgy_launcher::text::{Lang, Text};

    use super::*;

    /// The eight bytes of a real blob: enough for `rgy_name_core::persist::measure` to see this program's index, which is all a fake needs.
    const MAGIC: &[u8] = b"FSIDX015";

    /// A scratch directory of this test's own, removed before and after.
    fn scratch(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rgxy-index-info-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the scratch directory");
        dir
    }

    /// A blob that starts with the magic, and a sidecar that names a root.
    fn make_index(dir: &Path) -> PathBuf {
        let blob = dir.join("0123456789abcdef.idx");
        let mut bytes = Vec::from(MAGIC);
        bytes.extend_from_slice(&[0u8; 4096]);
        std::fs::write(&blob, &bytes).expect("the blob");
        let hex: String = b"/home/me".iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(
            sidecar(&blob),
            format!("rgy-index-meta 2\nroot-hex {hex}\nentries 7\nbuilt 1000\n"),
        )
        .expect("the sidecar");
        blob
    }

    /// The deletion removes exactly the index's files --- the blob, its sidecar and its rules --- and nothing else in the folder, says how many
    #[test]
    fn the_deletion_removes_the_index_and_nothing_else() {
        let dir = scratch("delete");
        let blob = make_index(&dir);
        let rules = rules_file(&blob);
        std::fs::write(&rules, b"# a rule\n").expect("the rules");
        // Neighbours that must survive: another root's index, and a file whose name merely lives in the same folder.
        let other = dir.join("fedcba9876543210.idx");
        std::fs::write(&other, b"another index").expect("the neighbour");
        let bystander = dir.join("notes.txt");
        std::fs::write(&bystander, b"keep me").expect("the bystander");

        let deleted = delete(&blob).expect("the delete runs");
        assert_eq!(
            deleted,
            Deleted::Files(3),
            "the blob, its sidecar and its rules"
        );
        assert!(!blob.exists(), "the blob is gone");
        assert!(!sidecar(&blob).exists(), "the sidecar is gone");
        assert!(!rules.exists(), "the rules are gone");
        assert!(other.exists(), "another root's index is untouched");
        assert!(bystander.exists(), "and a stranger in the folder too");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nothing to delete answers nothing, and says so as its own sentence: a row pressed on an empty folder is not a failure.
    #[test]
    fn the_deletion_of_nothing_says_nothing() {
        let dir = scratch("empty");
        let blob = dir.join("0123456789abcdef.idx");
        assert_eq!(delete(&blob), Ok(Deleted::Nothing));
        let english = Text::for_lang(Lang::English);
        assert_eq!(
            Deleted::Nothing.sentence(english),
            "nothing to delete: the index was already gone"
        );
        // The same row after a real delete: the blob is gone, so the second press finds nothing.
        let blob = make_index(&dir);
        assert_eq!(
            delete(&blob),
            Ok(Deleted::Files(2)),
            "the blob and its sidecar"
        );
        assert_eq!(delete(&blob), Ok(Deleted::Nothing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The deletion answers how many went, in the words of the count: one file and several have two words, the way a count does.
    #[test]
    fn the_deletion_counts_what_was_removed() {
        let english = Text::for_lang(Lang::English);
        let portuguese = Text::for_lang(Lang::Portuguese);
        assert_eq!(Deleted::Files(1).sentence(english), "deleted: 1 file");
        assert_eq!(Deleted::Files(3).sentence(english), "deleted: 3 files");
        assert_eq!(
            Deleted::Files(1).sentence(portuguese),
            "apagado: 1 ficheiro"
        );
        assert_eq!(
            Deleted::Files(3).sentence(portuguese),
            "apagado: 3 ficheiros"
        );

        let dir = scratch("count");
        // Only the blob: a sidecar beside it does not exist.
        let blob = dir.join("0123456789abcdef.idx");
        std::fs::write(&blob, MAGIC).expect("the blob");
        assert_eq!(delete(&blob), Ok(Deleted::Files(1)), "one file went");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The deletion never touches a path outside the directory it is given:
    #[test]
    fn the_deletion_stays_inside_its_directory() {
        let base = scratch("outside");
        let cache = base.join("rgy");
        std::fs::create_dir_all(&cache).expect("the cache directory");
        let blob = make_index(&cache);
        // A file in the enclosing folder with the same stem, which a path-building bug could reach with `..` and a wrong suffix.
        let outsider = base.join("0123456789abcdef.rules");
        std::fs::write(&outsider, b"not the index's rules").expect("the outsider");
        let sibling = base.join("sibling.idx");
        std::fs::write(&sibling, b"elsewhere").expect("the sibling");

        delete(&blob).expect("the delete runs");
        assert!(!blob.exists(), "the index inside the cache is gone");
        assert!(
            outsider.exists(),
            "a file outside the cache folder is untouched"
        );
        assert!(sibling.exists(), "and a neighbour of a different name too");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The reader the two faces share measures a real blob and its sidecar, and says nothing about a folder with no index or with a stranger in
    #[test]
    fn the_reader_measures_the_index_or_says_there_is_none() {
        let dir = scratch("read");
        let blob = make_index(&dir);
        let (root, entries, bytes, built) =
            rgy_name_core::persist::measure(&blob).expect("the blob is an index");
        assert_eq!(root, "/home/me", "the sidecar's root");
        assert_eq!(entries, 7);
        assert_eq!(bytes, 8 + 4096, "the magic and the body");
        assert_eq!(built, Some(1000));

        // A folder with no blob.
        assert_eq!(
            rgy_name_core::persist::measure(&dir.join("nothing.idx")),
            None
        );
        // A file that ends in `.idx` but is not this program's index.
        let stranger = dir.join("stranger.idx");
        std::fs::write(&stranger, b"not an index at all").expect("the stranger");
        assert_eq!(
            rgy_name_core::persist::measure(&stranger),
            None,
            "its magic is not FSID"
        );
        // A blob with no sidecar: measured, and it says no age and no root.
        let bare = dir.join("bare.idx");
        std::fs::write(&bare, MAGIC).expect("the bare blob");
        let (root, _, _, built) =
            rgy_name_core::persist::measure(&bare).expect("the magic is enough");
        assert_eq!(built, None);
        assert_eq!(root, "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_index_built(dir: &Path, name: &str, built: Option<u64>) -> PathBuf {
        let blob = dir.join(name);
        let mut bytes = Vec::from(MAGIC);
        bytes.extend_from_slice(&[0u8; 64]);
        std::fs::write(&blob, &bytes).expect("the blob");
        let hex: String = b"/home/me".iter().map(|b| format!("{b:02x}")).collect();
        let meta = match built {
            Some(ts) => format!("rgy-index-meta 2\nroot-hex {hex}\nentries 7\nbuilt {ts}\n"),
            None => format!("rgy-index-meta 2\nroot-hex {hex}\nentries 7\n"),
        };
        std::fs::write(sidecar(&blob), meta).expect("the sidecar");
        blob
    }

    #[test]
    fn service_blob_respects_program_data_and_override() {
        let local = Path::new("/cache/rgy/8d472280dcfbcef5.idx");
        let pd = std::ffi::OsStr::new("/programdata");
        assert_eq!(
            service_blob_from(local, Some(pd), None),
            Some(PathBuf::from("/programdata/rgy/8d472280dcfbcef5.idx"))
        );
        assert_eq!(
            service_blob_from(local, Some(pd), Some(std::ffi::OsStr::new(""))),
            Some(PathBuf::from("/programdata/rgy/8d472280dcfbcef5.idx"))
        );
        assert_eq!(
            service_blob_from(local, Some(pd), Some(std::ffi::OsStr::new("/custom"))),
            None
        );
        assert_eq!(
            service_blob_from(local, Some(std::ffi::OsStr::new("")), None),
            None
        );
        assert_eq!(service_blob_from(local, None, None), None);
    }

    #[test]
    fn pick_readable_blob_falls_back_to_service_and_prefers_fresher() {
        let base = scratch("pick");
        let local_dir = base.join("local");
        let svc_dir = base.join("service");
        std::fs::create_dir_all(&local_dir).expect("local dir");
        std::fs::create_dir_all(&svc_dir).expect("service dir");

        let name = "8d472280dcfbcef5.idx";
        let local = local_dir.join(name);
        let svc = svc_dir.join(name);

        // Neither exists: keep local.
        assert_eq!(pick_readable_blob(&local, Some(&svc)), local);

        // Only service exists: pick service.
        make_index_built(&svc_dir, name, Some(200));
        assert_eq!(pick_readable_blob(&local, Some(&svc)), svc);

        // Both exist, service is newer: pick service.
        make_index_built(&local_dir, name, Some(100));
        assert_eq!(pick_readable_blob(&local, Some(&svc)), svc);

        // Both exist, local is newer (or equal): pick local.
        make_index_built(&local_dir, name, Some(300));
        assert_eq!(pick_readable_blob(&local, Some(&svc)), local);
        make_index_built(&local_dir, name, Some(200));
        assert_eq!(pick_readable_blob(&local, Some(&svc)), local);

        // Undated local loses to dated service.
        make_index_built(&local_dir, name, None);
        assert_eq!(
            pick_readable_with_origin(&local, Some(&svc)),
            (svc, IndexOrigin::Service)
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn orphan_caches_counts_other_idx_and_sidecars_only() {
        let base = scratch("orphans");
        let active = make_index_built(&base, "active.idx", Some(10));
        let old = make_index_built(&base, "old.idx", Some(5));
        let old_rules = rules_file(&old);
        std::fs::write(&old_rules, b"rule").expect("rules");
        let stray = base.join("notes.txt");
        std::fs::write(&stray, b"1234567890").expect("stray");

        let expected_bytes = std::fs::metadata(&old).unwrap().len()
            + std::fs::metadata(sidecar(&old)).unwrap().len()
            + std::fs::metadata(&old_rules).unwrap().len();
        assert_eq!(orphan_caches(&active), (1, expected_bytes));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn clean_orphan_caches_supports_dry_run_and_keeps_active_and_strays() {
        let base = scratch("clean-orphans");
        let active = make_index_built(&base, "active.idx", Some(10));
        let old = make_index_built(&base, "old.idx", Some(5));
        let old_rules = rules_file(&old);
        std::fs::write(&old_rules, b"rule").expect("rules");
        let stray = base.join("notes.txt");
        std::fs::write(&stray, b"keep").expect("stray");

        let expected_bytes = std::fs::metadata(&old).unwrap().len()
            + std::fs::metadata(sidecar(&old)).unwrap().len()
            + std::fs::metadata(&old_rules).unwrap().len();

        let preview = clean_orphan_caches(&active, true).expect("dry-run succeeds");
        assert_eq!(preview.indexes, 1);
        assert_eq!(preview.files, 3);
        assert_eq!(preview.bytes, expected_bytes);
        assert!(old.exists(), "dry-run must not delete");

        let cleaned = clean_orphan_caches(&active, false).expect("clean succeeds");
        assert_eq!(cleaned.indexes, 1);
        assert_eq!(cleaned.files, 3);
        assert_eq!(cleaned.bytes, expected_bytes);
        assert!(!old.exists());
        assert!(!sidecar(&old).exists());
        assert!(!old_rules.exists());
        assert!(active.exists());
        assert!(sidecar(&active).exists());
        assert!(stray.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn is_index_reader_image_matches_only_reader_binaries() {
        assert!(is_index_reader_image(r"C:\Program Files\rgy\searchd.exe"));
        assert!(is_index_reader_image(r"C:\Program Files\rgy\SEARCHCTL.EXE"));
        assert!(is_index_reader_image("/usr/local/bin/zen-rs"));
        assert!(!is_index_reader_image(r"C:\Program Files\rgy\rgxy.exe"));
        assert!(!is_index_reader_image("/usr/bin/notepad"));
    }

    #[test]
    fn only_the_readers_of_this_installation_are_its_readers() {
        let dir = r"C:\Program Files\rgy";
        assert!(is_installation_reader(
            r"C:\Program Files\rgy\searchd.exe",
            dir
        ));
        assert!(is_installation_reader(
            r"C:\Program Files\rgy\avx2\searchctl.exe",
            dir
        ));
        assert!(is_installation_reader(
            r"\\?\C:\PROGRAM FILES\RGY\ZNV4\ZEN-RS.EXE",
            dir
        ));
        // Another program with a reader's name, another copy, and the launcher itself.
        assert!(!is_installation_reader(r"D:\sphinx\bin\searchd.exe", dir));
        assert!(!is_installation_reader(
            r"C:\Program Files\rgy2\searchd.exe",
            dir
        ));
        assert!(!is_installation_reader(
            r"C:\Program Files\rgy\rgxy.exe",
            dir
        ));
        assert!(!is_installation_reader(
            r"C:\Program Files\rgy\searchd.exe",
            ""
        ));
        assert!(!is_installation_reader(
            r"C:\Program Files\rgy\searchd.exe",
            r"C:\"
        ));
    }

    #[test]
    fn the_readers_are_not_stopped_for_a_file_nobody_holds() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let base = scratch("releasing");
        let active = base.join("active.idx");
        let stops = AtomicUsize::new(0);

        // Nothing present: stop_readers is not called.
        assert_eq!(
            delete_releasing(
                || {
                    stops.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                &active
            ),
            Ok(Deleted::Nothing)
        );
        assert_eq!(
            clean_orphans_releasing(
                || {
                    stops.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                &active,
                false
            )
            .expect("empty clean")
            .indexes,
            0
        );
        assert_eq!(stops.load(Ordering::SeqCst), 0);

        // Orphans present and held by nobody: they go, and no reader is stopped for them.
        let old = make_index_built(&base, "old.idx", Some(5));
        let report = clean_orphans_releasing(
            || {
                stops.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            &active,
            false,
        )
        .expect("clean succeeds");
        assert_eq!(stops.load(Ordering::SeqCst), 0, "nobody held the files");
        assert_eq!(report.indexes, 1);
        assert!(!old.exists());

        // A dry run removes nothing and stops nothing.
        let other = make_index_built(&base, "other.idx", Some(6));
        let preview = clean_orphans_releasing(
            || {
                stops.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            &active,
            true,
        )
        .expect("dry run");
        assert_eq!(stops.load(Ordering::SeqCst), 0);
        assert_eq!(preview.indexes, 1);
        assert!(other.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// On Windows a handle opened without share-delete holds the file against removal.
    #[cfg(windows)]
    #[test]
    fn a_reader_that_holds_a_file_is_stopped_once_and_the_file_then_goes() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        let base = scratch("releasing-held");
        let active = base.join("active.idx");
        let old = make_index_built(&base, "old.idx", Some(5));
        let held = Arc::new(Mutex::new(Some(
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&old)
                .expect("the reader's handle"),
        )));
        let refused = std::fs::remove_file(&old)
            .expect_err("a held file is not removed")
            .raw_os_error();
        assert!(
            matches!(refused, Some(5) | Some(32) | Some(33)),
            "the handle holds the file: {refused:?}"
        );

        let stops = AtomicUsize::new(0);
        let readers_held = Arc::clone(&held);
        let report = clean_orphans_releasing(
            || {
                stops.fetch_add(1, Ordering::SeqCst);
                // The readers let go, as a stopped daemon does.
                *readers_held.lock().expect("the handle's lock") = None;
                Ok(())
            },
            &active,
            false,
        )
        .expect("clean succeeds");
        assert_eq!(
            stops.load(Ordering::SeqCst),
            1,
            "stopped once, for the held file"
        );
        assert_eq!(report.indexes, 1);
        assert!(!old.exists());
        assert!(held.lock().expect("the handle's lock").is_none());
        let _ = std::fs::remove_dir_all(&base);
    }
}
