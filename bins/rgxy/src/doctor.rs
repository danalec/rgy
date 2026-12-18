// SPDX-License-Identifier: Apache-2.0

//! `rgxy --doctor`: where each of the launcher's stores lives, and whether
//! it reads.
//!
//! The launcher keeps its own state beside the daemon's cache, under `rgy`:
//! the settings (`settings.tsv`, with a `settings.json` over it), the stars
//! (`stars.tsv`), the queries it remembers (`queries.tsv`), the recent files
//! (`mru.tsv`) — and the name index, which is a blob with a sidecar and a
//! rules file beside it ([`crate::index_info`]). A launcher that behaves
//! oddly is usually one of those five, and the question "which one?" is a
//! list of paths with, for each, whether it is there and whether it reads.
//!
//! The doctor is a **table and not prose**. Each line is a store, its path,
//! and one of three verdicts — `missing`, `reads (…)`, `unreadable: …` —
//! and the words are the same in both languages because they are keys and
//! not sentences, the way a log is. The sentences a person reads are the
//! launcher's (`rgy_launcher::text::Text`); this is the technician's view
//! underneath them.
//!
//! It changes nothing: no store is created, repaired or rewritten. It is
//! the question asked *before* a store is deleted by hand, and after a
//! launcher stops behaving.
//!
//! **`missing` is not a fault.** A launcher that has never been used has
//! written nothing, and a report that called that broken would cry wolf on
//! every fresh installation. The exit code is 1 only when a store that is
//! there could not be read, or when the platform gave the launcher no place
//! to keep one at all.

use std::path::{Path, PathBuf};

use rgy_proto::endpoint::Endpoint;

use crate::{local, mru, queries, settings_store, stars};

/// The width the first column is padded to, when every store name is
/// shorter than it.
const STORE_COLUMN: usize = 9;

/// What reading a store answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The file is not there: nothing has been written yet.
    Missing,
    /// It was read, and this is what it holds, in a word or two.
    Reads(String),
    /// A fact that is neither a read nor a fault — where the daemon is,
    /// for instance.
    Note(String),
    /// It is there and could not be read, with the reason.
    Unreadable(String),
}

/// One line of the report: a store, where it lives, and what reading it
/// answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// What the store is, in one word: `settings`, `stars`, `index`.
    pub store: &'static str,
    /// Where it lives, when the platform gave it a place.
    pub path: Option<PathBuf>,
    /// What reading it answered.
    pub verdict: Verdict,
}

/// The verdict of trying to read one store.
///
/// The seam is here and not at the store: what a store *is* lives in its
/// own module, and the four of them answer with the same shape — a path,
/// a reader, and an `io::Error` — so the policy of what a read means is
/// written once.
///
/// **The filesystem is asked first, and that is not a detail.** A store's
/// reader absorbs a missing file: a launcher that has never starred
/// anything has no `stars.tsv`, and `stars::load` answers that with no
/// stars rather than an error, which is right for the launcher and wrong
/// for a report — a report that said `reads (0 starred)` about a file that
/// is not there would be telling a person their store is fine when it does
/// not exist. So the metadata answers the three cases: no file →
/// [`Verdict::Missing`], a file that cannot be stat'd or read →
/// [`Verdict::Unreadable`] with the reason, and anything else is the
/// store's own answer.
pub fn verdict_of<T>(
    path: Option<&Path>,
    read: impl Fn(&Path) -> Result<T, std::io::Error>,
    fact: impl Fn(&T) -> String,
) -> (Option<PathBuf>, Verdict) {
    let Some(path) = path else {
        // The platform names a cache directory or it does not, and a
        // launcher with no place to keep its state is a fault.
        return (None, Verdict::Unreadable("no cache directory".to_string()));
    };
    let place = Some(path.to_path_buf());
    match std::fs::metadata(path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (place, Verdict::Missing);
        }
        Err(err) => return (place, Verdict::Unreadable(err.to_string())),
    }
    match read(path) {
        Ok(value) => (place, Verdict::Reads(fact(&value))),
        Err(err) => (place, Verdict::Unreadable(err.to_string())),
    }
}

/// The report, one line per store, in the order the stores are read.
///
/// The two columns are as wide as their widest cell, so a report of five
/// stores is five lines that line up — which is the whole of what makes it
/// readable at a glance.
pub fn lines(findings: &[Finding]) -> Vec<String> {
    let store = findings
        .iter()
        .map(|finding| finding.store.len())
        .max()
        .unwrap_or(0)
        .max(STORE_COLUMN);
    let place = findings
        .iter()
        .map(|finding| match &finding.path {
            Some(path) => path.display().to_string().len(),
            None => 0,
        })
        .max()
        .unwrap_or(0);
    findings
        .iter()
        .map(|finding| {
            let where_ = match &finding.path {
                Some(path) => path.display().to_string(),
                None => String::new(),
            };
            let verdict = match &finding.verdict {
                Verdict::Missing => "missing".to_string(),
                Verdict::Reads(fact) => format!("reads ({fact})"),
                Verdict::Note(note) => note.clone(),
                Verdict::Unreadable(reason) => format!("unreadable: {reason}"),
            };
            format!("{:<store$}  {:<place$}  {verdict}", finding.store, where_)
        })
        .collect()
}

/// How many of these findings are faults: a store that is there and could
/// not be read, or a store with no place at all.
pub fn faults(findings: &[Finding]) -> usize {
    findings
        .iter()
        .filter(|finding| matches!(finding.verdict, Verdict::Unreadable(_)))
        .count()
}

/// The four stores the launcher keeps, and the index it reads.
pub fn findings() -> Vec<Finding> {
    let mut out = Vec::new();

    let (path, verdict) = verdict_of(
        settings_store::store_path().as_deref(),
        settings_store::load,
        |_| "settings".to_string(),
    );
    // A hand-edited settings.tsv gets diagnostics too (S4): a key nobody
    // knows is named, the way the same mistake in settings.json is reported.
    let verdict = match (&path, verdict) {
        (Some(p), Verdict::Reads(fact)) => {
            let problems = std::fs::read_to_string(p)
                .ok()
                .map(|text| rgy_launcher::Settings::parse_with_problems(&text).1)
                .unwrap_or_default();
            if problems.is_empty() {
                Verdict::Reads(fact)
            } else {
                Verdict::Reads(format!("{fact}; {}", problems.join("; ")))
            }
        }
        (_, verdict) => verdict,
    };
    out.push(Finding {
        store: "settings",
        path,
        verdict,
    });

    // The hand-edited layer beside it: a broken settings.json disables
    // every override silently, so the doctor says what it refused (S2).
    // Read-only — a missing file refuses nothing.
    {
        let json = settings_store::store_path().map(|p| settings_store::json_path(&p));
        let problems = match &json {
            Some(p) => crate::settings_json::read(p).problems,
            None => Vec::new(),
        };
        let verdict = if problems.is_empty() {
            Verdict::Note("no refusals".to_string())
        } else {
            Verdict::Note(problems.join("; "))
        };
        out.push(Finding {
            store: "json",
            path: json,
            verdict,
        });
    }

    let (path, verdict) = verdict_of(stars::store_path().as_deref(), stars::load, |stars| {
        format!("{} starred", stars.len())
    });
    out.push(Finding {
        store: "stars",
        path,
        verdict,
    });

    let (path, verdict) = verdict_of(queries::store_path().as_deref(), queries::load, |queries| {
        format!("{} queries", queries.len())
    });
    out.push(Finding {
        store: "queries",
        path,
        verdict,
    });

    let (path, verdict) = verdict_of(mru::store_path().as_deref(), mru::load, |history| {
        format!("{} recent", history.len())
    });
    out.push(Finding {
        store: "mru",
        path,
        verdict,
    });

    // The index is three files and not one, and it lives under the root the
    // name layer searches: the same call the fallback makes, so the report
    // names the blob the launcher would read ([`local::default_root`]).
    let index = match local::default_root() {
        Some(root) => {
            let blob = rgy_name_core::persist::default_index_path(&root);
            let verdict = match rgy_name_core::persist::measure(&blob) {
                Some((_, entries, bytes, _)) => {
                    Verdict::Reads(format!("{entries} entries, {bytes} bytes"))
                }
                None if blob.exists() => {
                    Verdict::Unreadable("not this program's index".to_string())
                }
                None => Verdict::Missing,
            };
            Finding {
                store: "index",
                path: Some(blob),
                verdict,
            }
        }
        None => Finding {
            store: "index",
            path: None,
            verdict: Verdict::Note("no home folder: nothing to index".to_string()),
        },
    };
    out.push(index);

    // The daemon is nobody's file: it is a name the platform registered, and
    // a launcher with none falls back to the local index.
    // The endpoint has no `Display` of its own: its `Debug` is the name the
    // platform registered, which is the fact the report is after.
    let daemon = match Endpoint::registered() {
        Some(endpoint) => Verdict::Note(format!("{endpoint:?}")),
        None => Verdict::Note("not registered".to_string()),
    };
    out.push(Finding {
        store: "daemon",
        path: None,
        verdict: daemon,
    });

    // The themes the picker offers and the ones the gate refused: a custom
    // theme that disappeared with no reason is a file the user cannot fix
    // (V10). Read-only — the doctor loads the themes, it does not repair
    // them; each refusal carries the gate's own sentence. The override
    // diagnosis (a moved role that makes the words the background) is the
    // window's fact on the line under the field.
    {
        let (custom, problems) = crate::custom_themes::load_all_with_problems();
        let mut notes: Vec<String> = vec![format!("{} custom themes", custom.len())];
        notes.extend(problems.iter().cloned());
        out.push(Finding {
            store: "theme",
            path: crate::custom_themes::themes_dir(),
            verdict: Verdict::Note(notes.join("; ")),
        });
    }

    // The session's own hotkey fact: on Linux, whether the toggle goes
    // through the Wayland portal or the X11 grab, and whether the
    // portal's tool is there. A note and not a fault: a session without
    // the portal still has the compositor's own binding, and the note
    // names it.
    #[cfg(target_os = "linux")]
    out.push(Finding {
        store: "wayland",
        path: None,
        verdict: Verdict::Note(wayland_note(
            crate::wayland::is_wayland_session(),
            gdbus_on_path(),
        )),
    });

    out
}

/// The session's hotkey fact, in the technician's words.
///
/// Pure and portable so a test holds it on every host; only the Linux
/// report asks for it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn wayland_note(wayland: bool, gdbus: bool) -> String {
    match (wayland, gdbus) {
        // W6: gdbus on the PATH is the only evidence the doctor has; the
        // bind itself runs at launch and its outcome is the window's fact.
        // The row says what was observed, not a vouch for a mechanism the
        // doctor never exercised.
        (true, true) => "yes; gdbus present — the GlobalShortcuts portal is attempted at launch; its bind outcome is on the field line".to_string(),
        (true, false) => "yes; gdbus absent: bind `rgxy --toggle` in the compositor".to_string(),
        (false, _) => "no; the X11 grab holds the hotkey".to_string(),
    }
}

/// Whether the portal's CLI is on the PATH: a read-only look, no process.
#[cfg(target_os = "linux")]
fn gdbus_on_path() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join("gdbus").is_file())
}

/// Print the report, and answer with the exit code: 0 when nothing is
/// broken, 1 when a store that is there could not be read.
pub fn run() -> std::process::ExitCode {
    let findings = findings();
    for line in lines(&findings) {
        println!("{line}");
    }
    if faults(&findings) == 0 {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A scratch directory of this test's own, removed before and after.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rgxy-doctor-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the scratch directory");
        dir
    }

    /// The Wayland note says which mechanism holds the hotkey, and a
    /// session whose portal tool is absent is told the way out — the
    /// compositor's own binding — not left with a dead hotkey.
    #[test]
    fn the_wayland_note_names_the_mechanism_and_the_way_out() {
        let with = wayland_note(true, true);
        assert!(with.contains("portal"), "{with}");
        let without = wayland_note(true, false);
        assert!(without.contains("rgxy --toggle"), "{without}");
        let x11 = wayland_note(false, false);
        assert!(x11.contains("X11"), "{x11}");
        assert_eq!(
            wayland_note(false, true),
            x11,
            "gdbus is nothing without a session"
        );
    }

    /// A file that is not there is `missing`, and that is not a fault: a
    /// launcher that was never used has written nothing.
    #[test]
    fn a_store_that_is_not_there_is_missing_and_not_a_fault() {
        let dir = scratch("missing");
        let (path, verdict) = verdict_of(Some(&dir.join("nothing.tsv")), stars::load, |_| {
            String::from("unused")
        });
        assert_eq!(path, Some(dir.join("nothing.tsv")), "the place is named");
        assert_eq!(verdict, Verdict::Missing);
        assert_eq!(
            faults(&[Finding {
                store: "stars",
                path,
                verdict,
            }]),
            0,
            "missing is not a fault"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A store that reads says what it holds, and the sentence is the
    /// caller's: the store answers a value and this module words it.
    #[test]
    fn a_store_that_reads_says_what_it_holds() {
        let dir = scratch("reads");
        let path = dir.join("stars.tsv");
        // The store's own format, written by its own renderer: a store a
        // test made up by hand would be a store the launcher cannot read,
        // and the report would be measured against the wrong file.
        let mut written = rgy_launcher::Stars::new();
        assert!(written.add("/a/notes.txt"), "the star is added");
        std::fs::write(&path, stars::render(&written)).expect("the store");
        let (_, verdict) = verdict_of(Some(&path), stars::load, |stars| {
            format!("{} starred", stars.len())
        });
        assert_eq!(verdict, Verdict::Reads("1 starred".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A store whose reader absorbs a missing file is still `missing`: the
    /// report asks the filesystem, because a store that answers "no stars"
    /// about a file that is not there would be reported as one that reads.
    #[test]
    fn a_reader_that_absorbs_a_missing_file_does_not_hide_it() {
        let dir = scratch("absorbs");
        let path = dir.join("stars.tsv");
        // The reader on its own would answer `Ok`, with no stars.
        assert!(
            stars::load(&path).is_ok(),
            "the store absorbs the missing file, which is why the report asks the disk"
        );
        let (_, verdict) = verdict_of(Some(&path), stars::load, |stars| {
            format!("{} starred", stars.len())
        });
        assert_eq!(verdict, Verdict::Missing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A store that is there and cannot be read is the fault the report
    /// exists to find, and it says why.
    #[test]
    fn a_store_that_cannot_be_read_is_a_fault_and_says_why() {
        let dir = scratch("unreadable");
        // A directory where a file is expected: it is there, and reading it
        // as a file cannot succeed on either platform.
        let path = dir.join("stars.tsv");
        std::fs::create_dir_all(&path).expect("a directory in the file's place");
        let (_, verdict) = verdict_of(Some(&path), stars::load, |_| String::from("unused"));
        match &verdict {
            Verdict::Unreadable(reason) => {
                assert!(!reason.is_empty(), "the reason is a sentence: {reason:?}");
            }
            other => panic!("a directory read as a file is unreadable, not {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A launcher with no cache directory at all is a fault of its own, and
    /// the report names it instead of printing an empty place.
    #[test]
    fn a_store_with_no_place_at_all_is_a_fault() {
        let (path, verdict) = verdict_of::<()>(None, |_| Ok(()), |_| String::new());
        assert_eq!(path, None, "there is no place to name");
        assert_eq!(
            verdict,
            Verdict::Unreadable("no cache directory".to_string())
        );
    }

    /// The report is a table: every store on its own line, the paths in one
    /// column, and the verdict last.
    #[test]
    fn the_report_lines_up_and_names_every_store() {
        let findings = vec![
            Finding {
                store: "settings",
                path: Some(PathBuf::from("/cache/rgy/settings.tsv")),
                verdict: Verdict::Reads("settings".to_string()),
            },
            Finding {
                store: "stars",
                path: Some(PathBuf::from("/cache/rgy/stars.tsv")),
                verdict: Verdict::Missing,
            },
            Finding {
                store: "daemon",
                path: None,
                verdict: Verdict::Note("not registered".to_string()),
            },
        ];
        let lines = lines(&findings);
        assert_eq!(lines.len(), 3, "one line a store");
        for (line, finding) in lines.iter().zip(&findings) {
            assert!(
                line.starts_with(finding.store),
                "the line names its store: {line:?}"
            );
        }
        assert!(lines[0].ends_with("reads (settings)"), "{:?}", lines[0]);
        assert!(lines[1].ends_with("missing"), "{:?}", lines[1]);
        assert!(lines[2].ends_with("not registered"), "{:?}", lines[2]);
        // The two paths start in the same column: that is what "lines up"
        // means, and it is the one property a wider store name can break.
        let at: Vec<usize> = lines
            .iter()
            .filter_map(|line| line.find("/cache/"))
            .collect();
        assert_eq!(at.len(), 2, "two of the three lines carry a path");
        assert_eq!(at[0], at[1], "the paths are one column");
    }
}
