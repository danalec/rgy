// SPDX-License-Identifier: Apache-2.0

//! The file the starred paths live in.
//!
//! The **policy** — what a star does to the order, and which files it may
//! put first — is in the model (`rgy_launcher::stars`); this is the file
//! the stars live in, and the file is the binary's business because the
//! model does not touch the machine. It is the usage history's sibling
//! (`mru`), and it is written the same way.
//!
//! # Where it lives
//!
//! In the daemon's cache directory, under the `rgy` directory the daemon
//! already keeps its socket in — beside `usage.tsv` and `queries.tsv`: the
//! launcher is a client of the daemon, and its memory belongs next to the
//! daemon's index, in the one place the product owns on every platform.
//!
//! # What it looks like
//!
//! A text file, one starred path per line, in the order they were starred:
//!
//! ```text
//! # rgy stars v1
//! # the path is escaped: \n, \r, \t and \\ are what a line cannot carry
//! C:/Users/dana/notes.txt
//! ```
//!
//! The path is the **daemon's** spelling of the path, the same spelling the
//! rows carry, and it is escaped the usage history's way (`mru::escape_path`):
//! a path with a newline in it would otherwise be two lines, and the
//! launcher would star half a path.
//!
//! A file that does not start with the header is not a store this launcher
//! wrote, and nothing in it is read as a star. The write that follows moves
//! it aside and starts the set again — the rule the usage history and the
//! used queries follow — so one foreign file does not cost every star from
//! then on.
//!
//! # What a write does
//!
//! The usage history's own write (`mru::save_with`): the lock beside the
//! store, the file read again, a temporary file and a rename, and a store
//! that cannot be read is moved aside rather than lost for ever.
//!
//! What is written is what the **caller** holds, and not a merge of the two
//! — the one place this store is not the usage history's. A star the user
//! just took away is in neither the caller's set nor the file, and a merge
//! that kept "what the file says and what the caller holds" would put it
//! back on the next write: the caller's set is the whole decision, and a
//! removal is half of what a star is.

use std::path::{Path, PathBuf};

use rgy_launcher::stars::Stars;
use rgy_launcher::text::{Lang, Text};

/// The first line of a store.
///
/// The version is what tells a store of this launcher's from any other file
/// that has the name.
const HEADER: &str = "# rgy stars v1";

/// The second line of the header: what the escape is.
///
/// The store is a file a person may have to read, and a backslash in a path
/// says nothing unless the file says what it means.
const HEADER_NOTE: &str =
    "# the path is escaped: \\n, \\r, \\t and \\\\ are what a line cannot carry";

/// The file the starred paths live in.
pub fn store_path() -> Option<PathBuf> {
    let cache = rgy_proto::endpoint::cache_dir()?;
    Some(cache.join("rgy").join("stars.tsv"))
}

/// Read the starred paths.
///
/// A file that is **not there** is no stars, and not an error: a launcher
/// that has never starred anything has no file, and that is the normal state
/// of a new machine. A file that is there and cannot be read is an error and
/// is kept: the stars are gone for this run, and the launcher says so — the
/// **write** is what recovers, by moving the broken file aside.
pub fn load(path: &Path) -> Result<Stars, std::io::Error> {
    parse(&crate::mru::read_text(path)?)
}

/// The stars the text of a store says.
///
/// `Err` when the text is not a store of this launcher's: a file with the
/// store's name and none of its header is a file something else wrote.
///
/// Every line after the header that is not a path is skipped: the store is
/// written by a program that can be killed halfway through, and a launcher
/// that refuses its own stars over half a line is a launcher that loses the
/// rest of them. A file that does not end in a newline was cut short by
/// whatever cut it, and its last line is half a line — half a path is not a
/// path.
pub fn parse(text: &str) -> Result<Stars, std::io::Error> {
    if !text.is_empty() && !text.starts_with(HEADER) {
        return Err(std::io::Error::other(
            "the file is not a star store: it does not start with the header",
        ));
    }
    let lines: Vec<&str> = text.lines().collect();
    let whole = text.ends_with('\n');
    let mut stars = Stars::new();
    for (index, line) in lines.iter().enumerate() {
        if !whole && index + 1 == lines.len() {
            break;
        }
        // The header is two lines, and a comment anywhere is not a path.
        if index < 2 {
            continue;
        }
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        stars.add(&crate::mru::unescape_path(line));
    }
    Ok(stars)
}

/// The text of a store.
pub fn render(stars: &Stars) -> String {
    let mut text = String::from(HEADER);
    text.push('\n');
    text.push_str(HEADER_NOTE);
    text.push('\n');
    for path in stars.paths() {
        text.push_str(&crate::mru::escape_path(path));
        text.push('\n');
    }
    text
}

/// Write the starred paths.
///
/// The write is the usage history's own (`mru::save_with` says what it does
/// and why): the lock, the read, the temporary file and the rename, and a
/// store that cannot be read is moved aside rather than lost for ever. What
/// is written is what the caller holds — see the module's own note on why
/// this one store does not merge.
pub fn save(path: &Path, stars: &Stars) -> std::io::Result<()> {
    crate::mru::save_with(path, |on_disk| {
        // The file is read to tell a store of this launcher's from a file
        // something else wrote: a refusal moves the foreign file aside and
        // starts the set again. What is **written** is the caller's set and
        // nothing else — see the module's note on why this one store does
        // not merge.
        parse(on_disk)?;
        Ok(render(stars))
    })
}

/// The sentence for a star store that could not be read.
///
/// The stars are one of the launcher's own memories, and a memory that could
/// not be read is not the same thing as a daemon that is not there: the
/// stars are gone for this run and the order falls back to the engine's, and
/// the two facts have to be told apart. The word is the usage history's
/// (`history_not_read`): the two stores are the same kind of thing and say
/// the same thing about it.
pub fn read_error(err: &std::io::Error, lang: Lang) -> String {
    Text::for_lang(lang)
        .history_not_read
        .replace("{err}", &err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of the test's own.
    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rgy-rgxy-stars-{name}-{}", std::process::id()))
    }

    /// The store and its siblings, after the test is done with them.
    fn temporary_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("the folder is there")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// What is starred survives the restart of the launcher, in the order
    /// the stars were made in.
    #[test]
    fn the_stars_survive_a_restart() {
        let dir = scratch("restart");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("stars.tsv");
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        stars.add("C:/b/report.pdf");
        save(&path, &stars).expect("the store is written");
        let read = load(&path).expect("the store is read");
        assert_eq!(read.paths(), ["C:/a/notes.txt", "C:/b/report.pdf"]);
        // The store and the lock beside it, and nothing else.
        assert_eq!(temporary_files(&dir), ["stars.tsv", "stars.tsv.lock"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A path a line cannot carry is escaped, and read back as the path it
    /// was: a star on half a path is a star on a file that is not there.
    #[test]
    fn a_path_a_line_cannot_carry_survives_the_round_trip() {
        let dir = scratch("escape");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("stars.tsv");
        let mut stars = Stars::new();
        stars.add("C:/a\\b\tc\nd.txt");
        save(&path, &stars).expect("the store is written");
        let text = std::fs::read_to_string(&path).expect("the store is there");
        assert_eq!(
            text.lines().count(),
            3,
            "one header line, one note and one path: {text}"
        );
        let read = load(&path).expect("the store is read");
        assert_eq!(read.paths(), ["C:/a\\b\tc\nd.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A store that is not there is no stars, and not an error.
    #[test]
    fn a_store_that_is_not_there_is_no_stars() {
        let dir = scratch("missing");
        let _ = std::fs::remove_dir_all(&dir);
        let read = load(&dir.join("stars.tsv")).expect("a missing file is not an error");
        assert!(read.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A store that is there and cannot be read is an error the launcher
    /// says, in the language the user reads.
    #[test]
    fn a_store_that_cannot_be_read_is_a_sentence() {
        let dir = scratch("unreadable");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        // A folder where the store should be: nothing can be read from it,
        // and the launcher must not say the stars are empty.
        let path = dir.join("stars.tsv");
        std::fs::create_dir_all(&path).expect("the folder is where the store should be");
        let err = load(&path).expect_err("a folder is not a store");
        let english = read_error(&err, Lang::English);
        assert!(english.contains("could not be read"), "{english}");
        let portuguese = read_error(&err, Lang::Portuguese);
        assert!(portuguese.contains("não pôde ser lido"), "{portuguese}");
        assert_ne!(english, portuguese);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The store is a text a person can read, and it says what its escape
    /// is.
    #[test]
    fn the_store_is_a_text_a_person_can_read() {
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        let text = render(&stars);
        assert!(text.starts_with("# rgy stars v1"), "{text}");
        assert!(text.ends_with("C:/a/notes.txt\n"), "{text}");
        assert_eq!(text.lines().count(), 3);
    }

    /// A file that is not a store is not read, and an empty one is a store
    /// that was never written to.
    #[test]
    fn a_file_that_is_not_a_store_is_not_read() {
        let err = parse("someone else's file\n").expect_err("it has no header");
        assert!(err.to_string().contains("not a star store"), "{err}");
        assert!(parse("").expect("an empty file is no stars").is_empty());
    }

    /// A file that was cut short keeps what it can: the last line of a file
    /// that does not end in a newline is half a path.
    #[test]
    fn a_truncated_store_keeps_what_it_can() {
        let mut stars = Stars::new();
        stars.add("one");
        stars.add("two");
        let whole = render(&stars);
        let cut = &whole[..whole.len() - 3];
        let read = parse(cut).expect("a cut store is still a store");
        assert_eq!(read.paths(), ["one"]);
    }

    /// A star the user took away stays away: the write is the caller's set,
    /// and not a merge that would put it back.
    #[test]
    fn a_star_that_was_taken_away_is_not_written_back() {
        let dir = scratch("removed");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("stars.tsv");
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        stars.add("C:/b/report.pdf");
        save(&path, &stars).expect("the store is written");
        // This launcher started with both, and took one away.
        let mut ours = load(&path).expect("the store is read");
        assert!(ours.remove("C:/a/notes.txt"));
        save(&path, &ours).expect("the write goes through");
        let read = load(&path).expect("the store is read");
        assert_eq!(read.paths(), ["C:/b/report.pdf"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A store that cannot be read is moved aside and written again, so one
    /// bad file does not cost every star from then on.
    #[test]
    fn a_store_that_cannot_be_read_is_moved_aside_and_written_again() {
        let dir = scratch("broken");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        let path = dir.join("stars.tsv");
        std::fs::write(&path, "not a store at all\n").expect("the foreign file is written");
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        save(&path, &stars).expect("the write starts the set again");
        let read = load(&path).expect("the new store is read");
        assert_eq!(read.paths(), ["C:/a/notes.txt"]);
        let files = temporary_files(&dir);
        assert!(
            files
                .iter()
                .any(|name| name.starts_with("stars.tsv.broken")),
            "the file that was there is kept for a person to read: {files:?}"
        );
        assert_eq!(files.len(), 3, "and nothing else is left: {files:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
