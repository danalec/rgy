// SPDX-License-Identifier: AGPL-3.0-only

//! The file the used queries live in.
//!
//! The **policy** — which queries are kept, how the walk through them
//! goes — is in the model (`rgy_launcher::queries`); this is the file the
//! queries live in, and the file is the binary's business because the
//! model does not touch the machine.
//!
//! # Where it lives
//!
//! Beside the usage history (`usage.tsv`), in the same `rgy` folder of
//! the cache directory: the two are the launcher's memory, and the one
//! place the product owns is where both of them are.
//!
//! # What it looks like
//!
//! A text file, one query per line, the oldest first:
//!
//! ```text
//! # rgy queries v1: one query per line, the oldest first
//! # the last line is the newest; a query with a line break is not kept
//! invoice
//! pic: holiday
//! ```
//!
//! The line **is** the query, with nothing around it to escape: a query
//! that carries a line break is not kept at all (`Queries::keeps`), so
//! no query can be two lines and no reader has to tell the halves of one
//! apart. A line that is empty or starts with `#` is not a query.
//!
//! A file that does not start with the header is not a store this
//! launcher wrote, and nothing in it is read as a query. The write that
//! follows moves it aside and starts the history again — the rule the
//! usage history follows — so one foreign file does not cost every query
//! from then on.
//!
//! # What a write does
//!
//! The usage history's own: the lock beside the store, the file read
//! again, a temporary file and a rename (`mru`). What is written is what
//! the file says and what the caller holds, the file's queries first, so
//! an entry another launcher wrote is not lost because this one wrote
//! later.

use std::path::{Path, PathBuf};

use rgy_launcher::queries::Queries;
use rgy_launcher::text::{Lang, Text};

/// The first line of a store.
///
/// The version is what tells a store of this launcher's from any other
/// file that has the name.
const HEADER: &str = "# rgy queries v1: one query per line, the oldest first";

/// The second line of the header.
const HEADER_NOTE: &str = "# the last line is the newest; a query with a line break is not kept";

/// The file the used queries live in.
pub fn store_path() -> Option<PathBuf> {
    let cache = rgy_proto::endpoint::cache_dir()?;
    Some(cache.join("rgy").join("queries.tsv"))
}

/// Read the used queries.
///
/// A file that is **not there** is no history, and not an error: a
/// launcher that has never opened anything has remembered no query. A
/// file that is there and cannot be read is an error and is kept: the
/// history is gone for this run, and the launcher says so — the **write**
/// is what recovers, by moving the broken file aside.
pub fn load(path: &Path) -> Result<Queries, std::io::Error> {
    parse(&crate::mru::read_text(path)?)
}

/// The queries the text of a store says.
///
/// `Err` when the text is not a store of this launcher's: a file with the
/// store's name and none of its header is a file something else wrote.
///
/// Every line after the header that does not make sense is skipped: the
/// store is written by a program that can be killed halfway through, and
/// a launcher that refuses its own history over half a line is a launcher
/// that loses the rest of it. A file that does not end in a newline was
/// cut short by whatever cut it, and its last line is half a line.
pub fn parse(text: &str) -> Result<Queries, std::io::Error> {
    if !text.is_empty() && !text.starts_with(HEADER) {
        return Err(std::io::Error::other(
            "the file is not a query history: it does not start with the header",
        ));
    }
    let lines: Vec<&str> = text.lines().collect();
    let whole = text.ends_with('\n');
    Ok(Queries::load(
        lines
            .iter()
            .enumerate()
            // The last line of a file that was cut short is half a line.
            .take(if whole {
                lines.len()
            } else {
                lines.len().saturating_sub(1)
            })
            // The header is two lines, and a comment anywhere is not a query.
            .filter(|(index, line)| *index >= 2 && !line.is_empty() && !line.starts_with('#'))
            .map(|(_, line)| line.trim_end_matches('\r')),
    ))
}

/// The text of a store.
pub fn render(queries: &Queries) -> String {
    let mut text = String::from(HEADER);
    text.push('\n');
    text.push_str(HEADER_NOTE);
    text.push('\n');
    for query in queries.entries() {
        text.push_str(query);
        text.push('\n');
    }
    text
}

/// Write the used queries.
///
/// The write is the usage history's own (`mru::save_with` says what it
/// does and why): the lock, the read, the merge, the temporary file and
/// the rename, and a store that cannot be read is moved aside rather
/// than lost for ever.
pub fn save(path: &Path, queries: &Queries) -> std::io::Result<()> {
    crate::mru::save_with(path, |on_disk| {
        // The file's queries first and the caller's after them: a query
        // that is in both moves to where the caller has it, and one that
        // only the file has keeps its place.
        let on_disk = parse(on_disk)?;
        Ok(render(&Queries::load(
            on_disk
                .entries()
                .iter()
                .map(String::as_str)
                .chain(queries.entries().iter().map(String::as_str)),
        )))
    })
}

/// The sentence for a query history that could not be read.
pub fn read_error(err: &std::io::Error, lang: Lang) -> String {
    Text::for_lang(lang)
        .queries_not_read
        .replace("{err}", &err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of the test's own.
    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rgy-rgxy-queries-{name}-{}", std::process::id()))
    }

    /// The store and its siblings, after the test is done with them.
    ///
    /// The lock file beside the store is one of them and it stays: the
    /// write takes it and never removes it (the usage history's rule).
    fn temporary_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("the folder is there")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_store_survives_a_restart() {
        let dir = scratch("restart");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("queries.tsv");
        let mut queries = Queries::new();
        assert!(queries.record("invoice"));
        assert!(queries.record("pic: holiday"));
        save(&path, &queries).expect("the store is written");
        let read = load(&path).expect("the store is read");
        assert_eq!(read.entries()[0], "invoice");
        assert_eq!(read.entries()[1], "pic: holiday");
        // The store and the lock beside it, and nothing else.
        assert_eq!(temporary_files(&dir), ["queries.tsv", "queries.tsv.lock"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_store_that_is_not_there_is_no_history() {
        let dir = scratch("missing");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("queries.tsv");
        let read = load(&path).expect("a missing file is not an error");
        assert!(read.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_write_keeps_what_the_file_says() {
        let dir = scratch("merge");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("queries.tsv");
        // Another launcher's store, on the disk.
        let mut theirs = Queries::new();
        theirs.record("theirs");
        save(&path, &theirs).expect("their store is written");
        // This launcher started with nothing and used one query.
        let mut ours = Queries::new();
        ours.record("ours");
        save(&path, &ours).expect("our write goes through");
        let read = load(&path).expect("the store is read");
        assert_eq!(read.entries()[0], "theirs", "their query is not lost");
        assert_eq!(read.entries()[1], "ours");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_truncated_store_keeps_what_it_can() {
        let mut queries = Queries::new();
        queries.record("one");
        queries.record("two");
        let whole = render(&queries);
        // The last line was cut short by whatever cut it.
        let cut = &whole[..whole.len() - 3];
        let read = parse(cut).expect("a cut store is still a store");
        assert_eq!(read.entries(), ["one"]);
    }

    #[test]
    fn a_file_that_is_not_a_store_is_not_read() {
        let err = parse("someone else's file\n").expect_err("it has no header");
        assert!(err.to_string().contains("not a query history"), "{err}");
        // And an empty file is a store that was never written to.
        assert!(parse("").expect("an empty file is no history").is_empty());
    }

    #[test]
    fn the_store_is_a_text_a_person_can_read() {
        let mut queries = Queries::new();
        queries.record("invoice");
        let text = render(&queries);
        assert!(text.starts_with("# rgy queries v1"), "{text}");
        assert!(text.ends_with("invoice\n"), "{text}");
        assert_eq!(text.lines().count(), 3);
    }

    #[test]
    fn a_store_that_cannot_be_read_is_moved_aside_and_written_again() {
        let dir = scratch("broken");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        let path = dir.join("queries.tsv");
        std::fs::write(&path, "not a store at all\n").expect("the foreign file is written");
        let mut queries = Queries::new();
        queries.record("invoice");
        save(&path, &queries).expect("the write starts the history again");
        let read = load(&path).expect("the new store is read");
        assert_eq!(read.entries(), ["invoice"]);
        let files = temporary_files(&dir);
        assert!(
            files
                .iter()
                .any(|name| name.starts_with("queries.tsv.broken")),
            "the file that was there is kept for a person to read: {files:?}"
        );
        assert_eq!(files.len(), 3, "and nothing else is left: {files:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The store is there and held, the way another process holds it for
    /// a moment: the write does not go through, the caller is told, and
    /// the file that was there is not moved aside — it is a store
    /// perfectly good, and moving it would take the history away.
    ///
    /// The rule is the usage history's (`mru`), and this is the same
    /// write: the test is here because the query history is a store a
    /// user would lose the same way.
    #[cfg(windows)]
    #[test]
    fn a_store_that_is_held_is_not_moved_aside() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = scratch("held");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("queries.tsv");
        let mut queries = Queries::new();
        queries.record("invoice");
        save(&path, &queries).expect("the store is written");
        let before = std::fs::read(&path).expect("the store is there");

        // Held with no sharing at all: the read is refused the way the
        // platform refuses a held file, with the sharing violation.
        let held = std::fs::OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(&path)
            .expect("the store is held");
        let mut more = Queries::new();
        more.record("two");
        assert!(save(&path, &more).is_err(), "the store cannot be written");

        drop(held);
        assert_eq!(
            std::fs::read(&path).expect("the store is still there"),
            before,
            "the store survived the failed write"
        );
        assert_eq!(
            temporary_files(&dir),
            ["queries.tsv", "queries.tsv.lock"],
            "nothing was moved aside and no temporary file was left"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
