// SPDX-License-Identifier: Apache-2.0

//! The panel's two advanced rows about the name index: what it is, and how
//! to delete it.
//!
//! # What the index is
//!
//! The name layer's index is the launcher's local fallback: when no daemon
//! answers, the names are searched in a blob the launcher keeps in the
//! platform's cache directory (`rgy_proto::endpoint::cache_dir()`, under
//! `rgy/`), as [`rgy_name_core::persist::default_index_path`] names it. It is
//! **not** the chunk/vector store `searchctl sync` writes: that is a
//! different index and a different question.
//!
//! The index is not one file. [`rgy_name_core::persist::save`] writes the
//! blob and its sidecar, and the sidecar's name is the blob's with `.meta`
//! appended ([`sidecar`]); [`rgy_name_core::rules::Rules::beside`] reads a
//! rules file beside the blob whose name is the blob's with its extension
//! replaced by `rules` ([`rules_file`]). The three together are the index,
//! and deleting it means deleting all three — a sidecar left behind would
//! make the next search believe in a blob that is gone.
//!
//! # Why the seam is here and the reader is not
//!
//! The row's value is a fact about the disk, and a fact about the disk
//! cannot be tested without one. The reading is
//! [`rgy_name_core::persist::measure`] — one implementation, in the crate
//! that writes the blob — and the words are
//! [`rgy_launcher::settings::Settings::index_line`], so the window and the
//! terminal cannot disagree about how a count or a size is spelled. What is
//! this binary's is the **deletion**, because deleting a file is the
//! binary's job and not the model's.
//!
//! # The deletion never leaves the cache directory
//!
//! [`delete`] takes the blob's path and removes exactly three names beside
//! it: the blob, its sidecar and its rules. Every name it builds is
//! `<that path>` plus a suffix, so a caller that hands it a path inside the
//! cache directory gets three files inside the cache directory and nothing
//! else. It is given the blob rather than handed the cache: a deleter that
//! walked the cache and removed every `*.idx` would delete a second root's
//! index too, and the row is about the index this launcher is reading.

use std::path::{Path, PathBuf};

pub use rgy_search_ui::Deleted;

/// The sidecar's name: the blob's with `.meta` appended.
///
/// [`rgy_name_core::persist::save`] writes it that way — `.idx.meta`, not
/// `.meta` in place of `.idx` — and a reader that replaced the extension
/// would look beside the blob for a file that was never written.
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
///
/// This is [`rgy_name_core::rules::Rules::beside`]'s rule, spelled here
/// because the deletion needs the name; the crate counts on the two not
/// drifting, and `the_deletion_removes_the_index_and_nothing_else` is what
/// holds the rule on this side.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn rules_file(blob: &Path) -> PathBuf {
    blob.with_extension("rules")
}

/// Delete the index at `blob`: the blob, its sidecar and its rules.
///
/// Only the three names beside that one path are touched, and each is
/// removed only if it is there. A file that is not there is not an error —
/// the row may have been pressed twice, or the search may have deleted it
/// already — so the answer counts what went and says nothing about what did
/// not. Anything else that fails (a permission, a handle still open) comes
/// back as the reason, and the caller says it.
///
/// The blob is removed **last**: if removing a sidecar fails, the blob is
/// still there and the next search reads it, so a half-deleted index is a
/// working index with a stale sidecar rather than a sidecar with no blob.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "freebsd")),
    allow(dead_code)
)]
pub fn delete(blob: &Path) -> Result<Deleted, String> {
    let names = [sidecar(blob), rules_file(blob), blob.to_path_buf()];
    let mut removed = 0usize;
    for path in &names {
        match std::fs::remove_file(path) {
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

    /// The eight bytes of a real blob: enough for
    /// `rgy_name_core::persist::measure` to see this program's index, which
    /// is all a fake needs.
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

    /// The deletion removes exactly the index's files --- the blob, its
    /// sidecar and its rules --- and nothing else in the folder, says how many
    /// went, and leaves the neighbours alone.
    #[test]
    fn the_deletion_removes_the_index_and_nothing_else() {
        let dir = scratch("delete");
        let blob = make_index(&dir);
        let rules = rules_file(&blob);
        std::fs::write(&rules, b"# a rule\n").expect("the rules");
        // Neighbours that must survive: another root's index, and a file
        // whose name merely lives in the same folder.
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

    /// Nothing to delete answers nothing, and says so as its own sentence: a
    /// row pressed on an empty folder is not a failure.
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
        // The same row after a real delete: the blob is gone, so the second
        // press finds nothing.
        let blob = make_index(&dir);
        assert_eq!(
            delete(&blob),
            Ok(Deleted::Files(2)),
            "the blob and its sidecar"
        );
        assert_eq!(delete(&blob), Ok(Deleted::Nothing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The deletion answers how many went, in the words of the count: one
    /// file and several have two words, the way a count does.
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
    /// every name it removes is the blob's own plus a suffix, so a file in an
    /// enclosing folder is not reached.
    #[test]
    fn the_deletion_stays_inside_its_directory() {
        let base = scratch("outside");
        let cache = base.join("rgy");
        std::fs::create_dir_all(&cache).expect("the cache directory");
        let blob = make_index(&cache);
        // A file in the enclosing folder with the same stem, which a
        // path-building bug could reach with `..` and a wrong suffix.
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

    /// The reader the two faces share measures a real blob and its sidecar,
    /// and says nothing about a folder with no index or with a stranger in
    /// it.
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
}
