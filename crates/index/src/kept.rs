// SPDX-License-Identifier: AGPL-3.0-only

//! The files the index must hold although the walk under the root never
//! meets them.
//!
//! A **starred** file is the launcher's bookmark: the user said "this one,
//! always", and it may live anywhere on the machine. The walk of a sync is
//! over one root, so a starred file outside it is a file the index would
//! never see — and a content search could answer about it only by reading
//! it at query time. This module makes the index **hold** it: its text is
//! extracted, chunked and embedded ONCE, the first time it is missing from
//! the index, and it stays there until the star goes away.
//!
//! # What this module decides, and what it does not
//!
//! It decides three things, and each is a pure function over what the
//! caller hands over, so the decision is tested without a filesystem, a
//! coordinator or a store:
//!
//! * **what to index** — [`to_index`]: the kept paths the index does not
//!   already hold, with the identity the change source would give them.
//! * **what to drop from the vanish answer** — [`not_vanished`]: the paths
//!   the change source reports as gone although they are kept.
//! * **what to delete** — [`to_delete`]: the paths kept by the previous run
//!   that are not kept any more.
//!
//! The file that carries the previous run's list is here too ([`load_kept`]
//! and [`save_kept`]): it is a sidecar beside the index, read before the
//! sync and written after it, for the same reason `model.id` is — the run
//! that indexed a path must be the run that remembers it, and no other
//! component has the generation's file records in hand at the moment they
//! are written.
//!
//! # Why the vanish answer is filtered rather than its input
//!
//! `PollingSource::vanished` answers "every known path the tree did not
//! hold", and the tree is the root: a starred file outside the root is
//! NEVER under it, so it would be named as deleted on the very first sync
//! after its indexing and its chunks would be dropped — the feature would
//! undo itself one run later. The filter is applied to the ANSWER, not to
//! `known`: `known` is the index's own file records, and it must keep
//! saying what the index holds. Narrowing `known` would also hide a file
//! under the root that is indexed and gone, and that deletion has to
//! happen.
//!
//! The same rule covers a starred file that WAS under the root and was
//! deleted from the disk: it is still starred, so it is filtered out of the
//! vanish answer, and it should be — a star outlives a file that is not
//! there. The index keeps the file it already indexed (the caller re-indexes
//! only the kept paths the index does NOT hold, see [`to_index`]); the star
//! means nothing until the file comes back, and when it does the entry is
//! still there and the coordinator's own decision key notices the new bytes.
//!
//! # The spelling of the path
//!
//! A starred path is the launcher's spelling and a change event's path is
//! the change source's, and on this tree they are the same spelling: the
//! star store is written from the rows, a row's path is the daemon's, and a
//! change event's path is the walk's — both the platform's own. The
//! comparison here is therefore on the path as each side spells it, and
//! [`fold`] is its only leniency: on Windows, where a path is compared
//! without regard to case, the two spellings may differ in case alone.

use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;

/// What the previous run left: the kept paths it indexed, and the identity
/// each one was indexed under.
///
/// `(path, file_id)` per entry, sorted by path: the file it comes from is a
/// text file a person may have to read, and a sorted file diffs.
pub type Kept = Vec<(String, u64)>;

/// A path as the kept comparison spells it.
///
/// Windows compares a path without regard to case, and a star and a walk
/// can spell one file two ways; every other platform compares it exactly.
pub fn fold(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        String::from(path)
    }
}

/// The kept paths, deduplicated in the order they are kept.
///
/// An empty path is not a file and is dropped: the launcher's store skips
/// an empty line, and a path that reached here empty would have the sync
/// read the current directory.
pub fn kept_paths(paths: &[String]) -> Vec<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<String> = Vec::with_capacity(paths.len());
    for path in paths {
        if path.is_empty() {
            continue;
        }
        let folded = fold(path);
        if seen.insert(folded) {
            out.push(path.clone());
        }
    }
    out
}

/// The kept paths the index does not already hold.
///
/// A path is **already held** when the previous run left an entry for it
/// with a non-zero identity. The identity is what the change source gave
/// the file, and the path is what it gave it to.
///
/// `stat` is the filesystem as the coordinator will read it: a path the
/// platform refuses is not a file the index can read, and enqueuing it would
/// put a failing entry in the index for ever. A missing file is not an error
/// — a star outlives the file's absence, and this run has nothing to do
/// about one.
///
/// The answer is EMPTY on the second run: the first run's entries are in
/// `previous`, so nothing is enqueued and nothing is re-hashed or
/// re-embedded. That is the property "indexed once, the first time".
pub fn to_index(
    kept: &[String],
    previous: &[(String, u64)],
    mut stat: impl FnMut(&str) -> Option<u64>,
) -> Vec<(String, u64)> {
    let held_set: BTreeSet<String> = previous
        .iter()
        .filter(|(_, id)| *id != 0)
        .map(|(had, _)| fold(had))
        .collect();
    let mut out: Vec<(String, u64)> = Vec::new();
    for path in kept {
        if held_set.contains(&fold(path)) {
            continue;
        }
        // The answer is the path THE STORE spells, and the identity the
        // filesystem gives it. The two are one pair: the change event
        // carries the path and the identity together, and the entry the
        // next run reads back has to be the same path it compared.
        if let Some(file_id) = stat(path) {
            out.push((path.clone(), file_id));
        }
    }
    out
}

/// The vanish answer without the paths that are kept.
///
/// `vanished` is what the change source answered; `kept` is the paths the
/// index must hold. A kept path is not gone, whatever the root says: it is
/// kept precisely because the root does not reach it. The identity is
/// carried through untouched, so a deletion that IS a deletion still names
/// the right record.
pub fn not_vanished(vanished: &[(u64, Vec<u8>)], kept: &[String]) -> Vec<(u64, Vec<u8>)> {
    let folded: BTreeSet<String> = kept.iter().map(|path| fold(path)).collect();
    vanished
        .iter()
        .filter(|(_, path)| {
            let text = String::from_utf8_lossy(path);
            !folded.contains(&fold(&text))
        })
        .cloned()
        .collect()
}

/// The paths kept by the previous run and not kept now.
///
/// These are the stars the user took away, and their records leave the
/// index the way a deleted file's do: named as deleted, so the merge that
/// publishes the next generation does not carry their terms, chunks,
/// entities or vectors over.
pub fn to_delete(previous: &[(String, u64)], kept: &[String]) -> Vec<(String, u64)> {
    let folded: BTreeSet<String> = kept.iter().map(|path| fold(path)).collect();
    previous
        .iter()
        .filter(|(path, _)| !folded.contains(&fold(path)))
        .cloned()
        .collect()
}

/// The previous run's kept list, as the file says it.
///
/// One `file_id<TAB>path` per line, the id in decimal and the path escaped
/// so that a line can carry it. A line that does not parse is skipped rather
/// than failing the sync — a file cut short by a kill keeps the lines before
/// the cut — and a file that is not there is no kept paths, which is the
/// normal state of a machine that has not starred anything since this
/// landed.
pub fn parse_kept(text: &str) -> Kept {
    let mut out: Kept = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((id, path)) = line.split_once('\t') else {
            continue;
        };
        let Ok(id) = id.parse::<u64>() else {
            continue;
        };
        if id == 0 {
            continue;
        }
        let path = unescape(path);
        if path.is_empty() || !seen.insert(path.clone()) {
            continue;
        }
        out.push((path, id));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The text of the kept list.
pub fn render_kept(kept: &Kept) -> String {
    let mut text = String::from("# rgy kept v1\n");
    text.push_str(
        "# <file_id>TAB<path>, escaped: \\n \\r \\t and \\\\ are what a line cannot carry\n",
    );
    for (path, id) in kept {
        text.push_str(&alloc::format!("{id}\t{}\n", escape(path)));
    }
    text
}

/// The path, escaped so that a line can carry it.
fn escape(path: &str) -> String {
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

/// The path the escaped text says. A backslash before a character the
/// escape does not name is the backslash and the character: the file is one
/// a person may fix by hand.
fn unescape(text: &str) -> String {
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

/// The file the kept list lives in, beside the index's other sidecars.
pub fn kept_path_in(index_root: &std::path::Path) -> std::path::PathBuf {
    index_root.join("kept.tsv")
}

/// The kept list the previous run wrote.
///
/// A file that is not there is no kept paths and not an error. A file that
/// is there and cannot be read is also no kept paths, with the error
/// returned so the caller can say so: a caller that turned an unreadable
/// sidecar into a failed sync would be a sync that cannot run because of a
/// cache file.
pub fn load_kept(index_root: &std::path::Path) -> Result<Kept, std::io::Error> {
    match std::fs::read(kept_path_in(index_root)) {
        Ok(bytes) => Ok(parse_kept(&String::from_utf8_lossy(&bytes))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Write the kept list, after the generation that holds it is published.
///
/// The temporary file and the rename: a kill halfway through the write
/// leaves the previous list, not half a list. A folder that is not there is
/// made first — the first sync on a machine may write the sidecar before
/// anything else has made the index's folder.
pub fn save_kept(index_root: &std::path::Path, kept: &Kept) -> Result<(), std::io::Error> {
    use std::io::Write;
    if !index_root.as_os_str().is_empty() {
        std::fs::create_dir_all(index_root)?;
    }
    let path = kept_path_in(index_root);
    let temporary = path.with_extension("tsv.tmp");
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(render_kept(kept).as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, &path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// The kept order survives and a path starred twice is there once.
    #[test]
    fn the_kept_paths_keep_their_order_and_are_there_once() {
        let paths = vec![
            String::from("C:/a/notes.txt"),
            String::from("C:/b/report.pdf"),
            String::from("C:/a/notes.txt"),
        ];
        assert_eq!(
            kept_paths(&paths),
            ["C:/a/notes.txt", "C:/b/report.pdf"],
            "the star order, with the repeat gone"
        );
        assert!(
            kept_paths(&[String::from("")]).is_empty(),
            "no path, no file"
        );
    }

    /// A starred path outside the root is indexed, with the identity the
    /// filesystem gives it: the index has a record the next walk's vanish
    /// answer cannot take away.
    #[test]
    fn a_starred_path_outside_the_root_is_indexed() {
        let kept = vec![String::from("D:/elsewhere/notes.txt")];
        let queued = to_index(&kept, &[], |path| {
            (path == "D:/elsewhere/notes.txt").then_some(42)
        });
        assert_eq!(queued, vec![(String::from("D:/elsewhere/notes.txt"), 42)]);
    }

    /// The second run enqueues nothing: the path is already in the index
    /// under the identity the first run stored, so nothing is re-hashed and
    /// nothing is re-embedded — and the filesystem is not even asked.
    ///
    /// A path the index holds is held WHATEVER the file's identity is now:
    /// a file that was replaced under the star keeps its entry, and the
    /// coordinator's own decision key (the metadata signature it compares
    /// on every run) is what notices the new bytes and re-extracts them.
    /// The kept list answers "is this path in the index", and not "are its
    /// bytes the ones it had".
    #[test]
    fn the_second_run_enqueues_nothing() {
        let kept = vec![String::from("D:/elsewhere/notes.txt")];
        let mut asked = 0usize;
        let queued = to_index(
            &kept,
            &[(String::from("D:/elsewhere/notes.txt"), 42)],
            |_| {
                asked += 1;
                Some(7)
            },
        );
        assert!(
            queued.is_empty(),
            "a second run re-indexes nothing: {queued:?}"
        );
        assert_eq!(asked, 0, "and it does not even stat the file");
    }

    /// A star whose file is not there is not enqueued: there is nothing to
    /// read. The star stays in the store, and the run does not fail.
    #[test]
    fn a_starred_file_that_is_not_there_is_not_enqueued() {
        let kept = vec![String::from("D:/elsewhere/gone.txt")];
        assert!(to_index(&kept, &[], |_| None).is_empty());
    }

    /// The vanish answer drops exactly the kept paths: the sync after the
    /// one that indexed a starred file outside the root does not delete it.
    #[test]
    fn the_next_sync_does_not_delete_a_kept_path() {
        let kept = vec![String::from("D:/elsewhere/notes.txt")];
        let vanished = vec![
            (42u64, b"D:/elsewhere/notes.txt".to_vec()),
            (7u64, b"C:/root/gone.txt".to_vec()),
        ];
        assert_eq!(
            not_vanished(&vanished, &kept),
            vec![(7, b"C:/root/gone.txt".to_vec())],
            "the kept path is not deleted; the file under the root that is gone still is"
        );
    }

    /// A path that left the star set is deleted: the star the user took
    /// away takes its records with it.
    #[test]
    fn a_path_that_left_the_star_set_is_deleted() {
        let previous = vec![
            (String::from("C:/a/notes.txt"), 42),
            (String::from("C:/b/report.pdf"), 7),
        ];
        let kept = vec![String::from("C:/b/report.pdf")];
        assert_eq!(
            to_delete(&previous, &kept),
            vec![(String::from("C:/a/notes.txt"), 42)]
        );
        assert!(
            to_delete(&previous, &[]).len() == 2,
            "an empty star set deletes every kept path"
        );
    }

    /// The list survives the round trip through the file, including a path
    /// a line cannot carry.
    #[test]
    fn the_kept_list_round_trips_through_the_file() {
        let kept = vec![
            (String::from("C:/a\\b\tc\nd.txt"), 42),
            (String::from("C:/b/report.pdf"), 7),
        ];
        let text = render_kept(&kept);
        assert_eq!(
            text.lines().count(),
            4,
            "two header lines and two paths: {text}"
        );
        assert_eq!(parse_kept(&text), kept);
    }

    /// An empty list is no kept paths, and a line that does not parse is
    /// skipped rather than failing the run.
    #[test]
    fn a_list_that_was_cut_short_keeps_what_it_can() {
        assert!(parse_kept("").is_empty());
        assert_eq!(
            parse_kept("# rgy kept v1\n42\tC:/a.txt\nnot a line\n0\tC:/zero.txt\n"),
            vec![(String::from("C:/a.txt"), 42)]
        );
    }

    /// The sidecar follows the index root, and a root that has never been
    /// synced is no kept paths and not an error.
    #[test]
    fn the_sidecar_is_a_file_beside_the_index() {
        let root =
            std::env::temp_dir().join(alloc::format!("rgy-index-kept-{}", std::process::id()));
        assert_eq!(kept_path_in(&root), root.join("kept.tsv"));
        assert!(
            load_kept(&root)
                .expect("a missing sidecar is not an error")
                .is_empty()
        );
        let kept = vec![(String::from("C:/a/notes.txt"), 42)];
        save_kept(&root, &kept).expect("the sidecar is written");
        assert_eq!(load_kept(&root).expect("the sidecar is read"), kept);
        let _ = std::fs::remove_dir_all(&root);
    }
}
