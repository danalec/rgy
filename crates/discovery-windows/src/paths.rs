// SPDX-License-Identifier: AGPL-3.0-only

//! Rebuild paths from NTFS file references via the MFT, caching ancestors

use alloc::string::String;
use alloc::vec::Vec;

use crate::hmap::Cache;
use crate::ntfs;
use crate::volume::Volume;

#[cfg(test)]
extern crate std;

/// Parent-chain depth limit (guards against corrupt MFT cycles).
const MAX_DEPTH: u32 = 64;

/// The paths of a volume, rebuilt from its MFT.
pub struct Paths<'a> {
    volume: &'a Volume,
    cache: Cache,
}

impl<'a> Paths<'a> {
    pub fn new(volume: &'a Volume) -> Paths<'a> {
        Paths {
            volume,
            cache: Cache::new(),
        }
    }

    /// Path relative to the volume root, or `None` if gone/unreadable.
    pub fn of(&mut self, frn: u64) -> Option<Vec<u8>> {
        let volume = self.volume;
        path_of(ntfs::frn_number(frn), &mut self.cache, &mut |frn| {
            volume.read_file_record(frn).ok().flatten()
        })
    }

    /// Clear cached FRN->path mappings (called on folder renames/deletes or journal wrap).
    pub fn clear_cache(&mut self) {
        self.cache = Cache::new();
    }

    /// Full path for a change record (MFT parent path + record filename).
    pub fn of_record(&mut self, record: &rgy_discovery::UsnRecord) -> Option<String> {
        let root = self.volume.root.clone();
        path_of_record(&root, record, &mut self.cache, &mut |frn| {
            self.volume.read_file_record(frn).ok().flatten()
        })
    }
}

/// Rebuild `frn`'s relative path using `read` to fetch MFT records.
fn path_of(
    frn: u64,
    cache: &mut Cache,
    read: &mut impl FnMut(u64) -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    path_of_at(frn, 0, cache, read)
}

fn path_of_at(
    frn: u64,
    depth: u32,
    cache: &mut Cache,
    read: &mut impl FnMut(u64) -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some(p) = cache.get(frn) {
        return Some(p.to_vec());
    }
    if frn == ntfs::ROOT_FRN {
        return Some(Vec::new());
    }
    let record = read(frn)?;
    let names = ntfs::parse_file_names(&record, frn);
    let best = ntfs::best_name(&names)?;
    let parent = ntfs::frn_number(best.parent_frn);

    let mut path = Vec::new();
    if parent != frn && parent != ntfs::ROOT_FRN {
        path = path_of_at(parent, depth + 1, cache, read)?;
        if !path.is_empty() {
            path.push(b'/');
        }
    }
    path.extend_from_slice(best.name.as_bytes());
    cache.insert(frn, path.clone());
    Some(path)
}

/// Full path via `record.parent_reference` (not `file_reference`, so hard links resolve to the directory that actually changed).
fn path_of_record(
    root: &str,
    record: &rgy_discovery::UsnRecord,
    cache: &mut Cache,
    read: &mut impl FnMut(u64) -> Option<Vec<u8>>,
) -> Option<String> {
    let parent = path_of(ntfs::frn_number(record.parent_reference), cache, read)?;
    let root = root.trim_end_matches(['\\', '/']);
    let mut path = Vec::with_capacity(root.len() + parent.len() + record.name.len() + 2);
    path.extend_from_slice(root.as_bytes());
    path.push(b'/');
    if !parent.is_empty() {
        path.extend_from_slice(&parent);
        path.push(b'/');
    }
    path.extend_from_slice(record.name.as_bytes());
    Some(String::from_utf8_lossy(&path).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ntfs::testutil::build_record;
    use alloc::format;
    use alloc::string::ToString;
    use hashbrown::HashMap;

    /// Small fixture: `\Users` (7) -> `\Users\me` (42) -> `\Users\me\docs` (99).
    fn tree_records() -> HashMap<u64, Vec<u8>> {
        HashMap::from([
            (
                7,
                build_record(0, ntfs::ROOT_FRN, ntfs::NAMESPACE_WIN32, "Users"),
            ),
            (42, build_record(0, 7, ntfs::NAMESPACE_WIN32, "me")),
            (99, build_record(0, 42, ntfs::NAMESPACE_WIN32, "docs")),
        ])
    }

    #[test]
    fn a_file_reference_resolves_to_the_path_of_its_folder() {
        let records = tree_records();
        let mut cache = Cache::new();
        let mut read = |frn: u64| records.get(&frn).cloned();

        assert_eq!(
            path_of(99, &mut cache, &mut read),
            Some(b"Users/me/docs".to_vec())
        );
        assert_eq!(
            path_of(42, &mut cache, &mut read),
            Some(b"Users/me".to_vec())
        );
        assert_eq!(path_of(7, &mut cache, &mut read), Some(b"Users".to_vec()));
        assert_eq!(
            path_of(ntfs::ROOT_FRN, &mut cache, &mut read),
            Some(Vec::new())
        );
        assert_eq!(path_of(1234, &mut cache, &mut read), None);
    }

    #[test]
    fn a_change_record_is_placed_at_an_openable_path() {
        let records = tree_records();
        let mut cache = Cache::new();
        let mut read = |frn: u64| records.get(&frn).cloned();

        let record = rgy_discovery::UsnRecord {
            file_reference: 500,
            parent_reference: 42,
            usn: 7,
            reason: 0,
            file_attributes: 0,
            name: "notes.txt".to_string(),
        };
        assert_eq!(
            path_of_record("C:\\", &record, &mut cache, &mut read),
            Some("C:/Users/me/notes.txt".to_string())
        );
    }

    /// Checks MFT resolution against a real volume (skipped without admin).
    #[test]
    fn a_file_reference_resolves_to_the_path_the_file_is_at() {
        use crate::win::{self, FILE_ID_INFO, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};

        let file = std::env::temp_dir().join(format!("rgy_paths_{}.txt", std::process::id()));
        std::fs::write(&file, b"x").expect("the temp file is written");
        let text = file.to_string_lossy().replace('/', "\\");
        if text.len() < 3 || text.as_bytes()[1] != b':' {
            let _ = std::fs::remove_file(&file);
            return;
        }
        let drive = &text[..2];

        // Resolve 8.3 aliases (e.g. RUNNER~1) so expected path matches MFT long names.
        let canonical = rgy_discovery::file::canonicalize(file.as_os_str().as_encoded_bytes())
            .expect("the temp file resolves to its own path");
        let canonical = String::from_utf8_lossy(&canonical).into_owned();

        let volume = match Volume::open(&format!("{drive}\\")) {
            Ok(v) => v,
            Err(_) => {
                let _ = std::fs::remove_file(&file);
                return;
            }
        };

        let wide: Vec<u16> = text.encode_utf16().chain(core::iter::once(0)).collect();
        let handle = win::create_file_w(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            OPEN_EXISTING,
            0,
        )
        .expect("the file opens");
        let mut info = FILE_ID_INFO::default();
        let ok = win::get_file_information_by_handle_ex(handle, &mut info);
        let _ = win::close_handle(handle);
        assert!(ok.is_ok(), "the file id is readable");
        let frn = u64::from_le_bytes(info.FileId.Identifier[..8].try_into().expect("8 bytes"));

        let mut paths = Paths::new(&volume);
        let relative = paths.of(frn).expect("the file's path is rebuilt");
        let relative = String::from_utf8_lossy(&relative).into_owned();

        let tail = canonical
            .strip_prefix(drive)
            .expect("the canonical path is on the drive the file is on")
            .trim_start_matches(['\\', '/'])
            .replace('\\', "/");
        assert_eq!(relative, tail, "the rebuilt path must be the file's own");

        let _ = std::fs::remove_file(&file);
    }
}
