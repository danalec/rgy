// SPDX-License-Identifier: AGPL-3.0-only

//! Persistence for starred paths (`stars.tsv` in the daemon cache directory).
//!
//! Format: `# rgy stars v1`, escape note, then one escaped path per line
//! (using [`mru::escape_path`]). Unlike `mru`, saves overwrite the file with
//! the caller's exact set so removals are preserved. Non-matching headers are
//! quarantined on write rather than read as stars.

use std::path::{Path, PathBuf};

use rgy_launcher::stars::Stars;
use rgy_launcher::text::{Lang, Text};

const HEADER: &str = "# rgy stars v1";
const HEADER_NOTE: &str =
    "# the path is escaped: \\n, \\r, \\t and \\\\ are what a line cannot carry";

/// Path to `stars.tsv` inside the daemon cache directory.
pub fn store_path() -> Option<PathBuf> {
    let cache = rgy_proto::endpoint::cache_dir()?;
    Some(cache.join("rgy").join("stars.tsv"))
}

/// Load starred paths. A missing file returns an empty set; I/O or format errors propagate.
pub fn load(path: &Path) -> Result<Stars, std::io::Error> {
    parse(&crate::mru::read_text(path)?)
}

/// Parse a `stars.tsv` store, ignoring comments and any trailing unterminated line.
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

/// Render `stars` as `stars.tsv` text.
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

/// Atomically persist `stars`, validating the existing header (quarantining foreign files).
pub fn save(path: &Path, stars: &Stars) -> std::io::Result<()> {
    crate::mru::save_with(path, |on_disk| {
        parse(on_disk)?;
        Ok(render(stars))
    })
}

/// Localized error message for an unreadable star store.
pub fn read_error(err: &std::io::Error, lang: Lang) -> String {
    Text::for_lang(lang)
        .history_not_read
        .replace("{err}", &err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rgy-rgxy-stars-{name}-{}", std::process::id()))
    }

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
        assert_eq!(temporary_files(&dir), ["stars.tsv", "stars.tsv.lock"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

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

    #[test]
    fn a_store_that_is_not_there_is_no_stars() {
        let dir = scratch("missing");
        let _ = std::fs::remove_dir_all(&dir);
        let read = load(&dir.join("stars.tsv")).expect("a missing file is not an error");
        assert!(read.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_store_that_cannot_be_read_is_a_sentence() {
        let dir = scratch("unreadable");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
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

    #[test]
    fn the_store_is_a_text_a_person_can_read() {
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        let text = render(&stars);
        assert!(text.starts_with("# rgy stars v1"), "{text}");
        assert!(text.ends_with("C:/a/notes.txt\n"), "{text}");
        assert_eq!(text.lines().count(), 3);
    }

    #[test]
    fn a_file_that_is_not_a_store_is_not_read() {
        let err = parse("someone else's file\n").expect_err("it has no header");
        assert!(err.to_string().contains("not a star store"), "{err}");
        assert!(parse("").expect("an empty file is no stars").is_empty());
    }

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

    #[test]
    fn a_star_that_was_taken_away_is_not_written_back() {
        let dir = scratch("removed");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("stars.tsv");
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        stars.add("C:/b/report.pdf");
        save(&path, &stars).expect("the store is written");
        let mut ours = load(&path).expect("the store is read");
        assert!(ours.remove("C:/a/notes.txt"));
        save(&path, &ours).expect("the write goes through");
        let read = load(&path).expect("the store is read");
        assert_eq!(read.paths(), ["C:/b/report.pdf"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
