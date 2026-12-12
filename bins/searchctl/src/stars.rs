// SPDX-License-Identifier: Apache-2.0

//! The launcher's star store, as the sync reads it.
//!
//! A starred file is the one the user said "always": the index holds its
//! text, and the sync is what puts it there. The store belongs to the
//! launcher (`bins/rgxy/src/stars.rs` writes it, `rgy_launcher::stars`
//! holds the model), and this is the READER — the second half of a format
//! that has exactly one writer.
//!
//! # Why a reader and not a dependency
//!
//! `rgxy` is a binary and `searchctl` is another: neither can depend on the
//! other, and the launcher crate deliberately has no `std` half, so the
//! file I/O of the store has nowhere to live but a binary. The format is
//! therefore duplicated here rather than shared — and the duplication is
//! held to the writer by one vector kept identical in both places, the
//! same way a wire format is: a change to the header, to the escape or to
//! the "a store is a whole file" rule breaks a test on both sides.
//!
//! # The format, and what it is lenient about
//!
//! ```text
//! # rgy stars v1
//! # the path is escaped: \n, \r, \t and \\ are what a line cannot carry
//! C:/Users/dana/notes.txt
//! ```
//!
//! A file that does not start with the header is not a store of the
//! launcher's, and its lines are not stars. A file that does not end in a
//! newline was cut short, and its last line is half a path. A comment
//! anywhere after the header is not a path, and an empty line is not one
//! either.
//!
//! The reader is deliberately **more** lenient than the writer about being
//! wrong: the writer refuses a foreign file and moves it aside, and the
//! index — which only needs to know which files to hold — reads a foreign
//! file as no stars. A file that cannot be read at all is no stars with a
//! sentence, never a failed sync: the sync is the index's job, and a
//! launcher's store is not a reason to stop indexing.

use std::path::{Path, PathBuf};

/// The first line of a store.
const HEADER: &str = "# rgy stars v1";

/// The file the starred paths live in, when there is one to read.
///
/// It is where the launcher writes it: the `rgy` directory of the daemon's
/// cache directory, beside the index the sync serves. `RGY_INDEX_DIR` moves
/// that directory for both sides — the launcher follows it through the
/// endpoint's `cache_dir`, and the index reads the store beside the index it
/// was told to use — so a moved index finds its stars.
pub fn store_path() -> Option<PathBuf> {
    Some(
        rgy_proto::endpoint::cache_dir()?
            .join("rgy")
            .join("stars.tsv"),
    )
}

/// The starred paths, as the file says them.
///
/// A file that is not there is no stars and not an error. A file that is
/// there and cannot be read is no stars, with the error returned so the
/// caller can put a line on stderr: the stars are gone for this run, which a
/// reader has to be told, and the sync still runs.
pub fn load(path: &Path) -> Result<Vec<String>, std::io::Error> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(parse(&String::from_utf8_lossy(&bytes))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The stars the text of a store says.
///
/// A text that is not a store of the launcher's is no stars: a file with the
/// store's name and none of its header is a file something else wrote.
pub fn parse(text: &str) -> Vec<String> {
    if !text.is_empty() && !text.starts_with(HEADER) {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let whole = text.ends_with('\n');
    let mut stars: Vec<String> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        // A file that does not end in a newline was cut short, and its last
        // line is half a path. Half a path is not a path.
        if !whole && index + 1 == lines.len() {
            break;
        }
        // The header is two lines, and no line of it is a path.
        if index < 2 {
            continue;
        }
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let path = unescape(line);
        if !path.is_empty() {
            stars.push(path);
        }
    }
    stars
}

/// The path the escaped text says.
///
/// A backslash before a character the escape does not name is the backslash
/// and the character: the store is a file a person may fix by hand, and a
/// path that carries a backslash nobody meant to escape is still the path it
/// was. This is the launcher's `mru::unescape_path`, character for character.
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
        // A backslash at the end of the line is a backslash.
        out.push('\\');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// THE SHARED VECTOR.
    ///
    /// This text, and what it says, is the vector the launcher's own store
    /// tests pin (`bins/rgxy/src/stars.rs`, `the_store_is_a_text_a_person_can_read`
    /// and `a_path_a_line_cannot_carry_survives_the_round_trip`): the two
    /// spellings of the format are held to one another by it. A change to
    /// the header, to the escape or to the line rule breaks this test on the
    /// reader's side and the launcher's own on the writer's.
    ///
    /// The second path is a real escape as the writer produces it: the tab
    /// and the newline are `\t` and `\n`, and the backslash is `\\`.
    const WRITER_TEXT: &str = "# rgy stars v1\n# the path is escaped: \\n, \\r, \\t and \\\\ are what a line cannot carry\nC:/Users/dana/notes.txt\nC:/a\\\\b\\tc\\nd.txt\n";

    /// The writer's bytes are the reader's stars, escaped path and all.
    #[test]
    fn the_writers_text_is_the_readers_stars() {
        assert_eq!(
            parse(WRITER_TEXT),
            ["C:/Users/dana/notes.txt", "C:/a\\b\tc\nd.txt"]
        );
    }

    /// A file that is not a store is no stars: a foreign file must not
    /// empty the index of everything its lines happen to name.
    #[test]
    fn a_file_that_is_not_a_store_is_no_stars() {
        assert!(parse("someone else's file\nC:/a/notes.txt\n").is_empty());
        assert!(parse("").is_empty());
    }

    /// A store that was cut short keeps the whole paths and drops the half
    /// one.
    #[test]
    fn a_truncated_store_keeps_what_it_can() {
        // Cut inside the LAST path, which is one line: the half path goes,
        // and the whole path before it stays.
        let cut = WRITER_TEXT.trim_end_matches('\n');
        let cut = &cut[..cut.len() - 3];
        assert_eq!(parse(cut), ["C:/Users/dana/notes.txt"]);
    }

    /// A comment and an empty line after the header are not paths.
    #[test]
    fn a_comment_after_the_header_is_not_a_path() {
        let text = format!("{HEADER}\n# the note\n\n# C:/a/comment.txt\nC:/real.txt\n");
        assert_eq!(parse(&text), ["C:/real.txt"]);
    }

    /// A store that is not there is no stars and not an error; a store that
    /// is there and cannot be read is no stars AND an error the caller says.
    #[test]
    fn a_store_that_cannot_be_read_is_no_stars_and_a_sentence() {
        let dir = std::env::temp_dir().join(format!("rgy-searchctl-stars-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let missing = dir.join("stars.tsv");
        assert!(
            load(&missing)
                .expect("a missing store is not an error")
                .is_empty()
        );
        std::fs::create_dir_all(&missing).expect("a folder where the store should be");
        assert!(
            load(&missing).is_err(),
            "a folder is not a store, and the caller is told so"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
