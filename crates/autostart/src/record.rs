// SPDX-License-Identifier: AGPL-3.0-only

//! The record of what an install registered.
//!
//! An install that registers the daemon under a name the user picked
//! leaves two things behind: the entry itself, and nothing that says what
//! it is called. The commands that come after — the uninstall, the stop,
//! the status, the doctor — know the platform's default names and
//! nothing else, so an entry under another name is an entry they cannot
//! see: the uninstall says "removed: nothing", exits 0, and leaves the
//! entry registered — starting the daemon at every login.
//!
//! So the install writes down the names it used, and the commands that
//! come after read them back. The record is one file under the platform's
//! own cache directory — the directory the daemon's index and the socket
//! live in — and it is:
//!
//!   * **written after the registration succeeded**, so it never names an
//!     entry that is not there;
//!   * **rewritten when an uninstall took the entries out**, so it keeps
//!     naming only what is still registered;
//!   * **written whole or not at all** — a temporary file and a rename —
//!     so a reader never sees half a record;
//!   * **read tolerantly**: a record that is not there, one that cannot
//!     be read and one that is malformed all mean the same thing — no
//!     record — and never an error and never a panic.
//!
//! The last rule is what keeps the older machines working. An install
//! made before this record existed, or a machine whose record was removed
//! by hand, has no record to read, and the platform's default names are
//! then the answer — which is what every command did before.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// The header every record starts with.
///
/// The version is in the header and not in the file's name: a record
/// written by a version nobody knows is a record this version cannot
/// read, and it says so by not being read at all.
pub const HEADER: &str = "rgy-autostart entries v1";

/// The name of the file the record lives in, inside the cache directory.
pub const FILE_NAME: &str = "autostart.txt";

/// The entries an install registered.
///
/// Both are optional: an install can register the daemon alone, the
/// launcher alone, or the two. An entry that was never registered is not
/// in the record — a record that named one would send the uninstall after
/// something that is not there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entries {
    /// The daemon's entry name.
    pub daemon: Option<String>,
    /// The launcher's entry name.
    pub launcher: Option<String>,
}

impl Entries {
    /// Whether the record names nothing at all.
    pub fn is_empty(&self) -> bool {
        self.daemon.is_none() && self.launcher.is_none()
    }

    /// The names, the daemon's first.
    pub fn names(&self) -> Vec<String> {
        let mut names = Vec::new();
        if let Some(daemon) = &self.daemon {
            names.push(daemon.clone());
        }
        if let Some(launcher) = &self.launcher {
            names.push(launcher.clone());
        }
        names
    }

    /// These entries after an install that registered these two.
    ///
    /// An install registers what it registers, and an entry it did not
    /// touch stays in the record. That is what makes
    /// `install --launcher-only` safe to run on a machine whose login
    /// daemon was registered by an earlier install: the launcher's entry
    /// is added, and the daemon's line — the one the uninstall needs —
    /// survives. Writing an empty record instead would leave that daemon
    /// registered for ever, starting at every login, with nothing that
    /// names it.
    ///
    /// A name this install registered replaces the recorded one: an entry
    /// registered under a second name is the one that has to be taken out.
    pub fn after_install(&self, daemon: Option<&str>, launcher: Option<&str>) -> Entries {
        Entries {
            daemon: daemon
                .map(ToString::to_string)
                .or_else(|| self.daemon.clone()),
            launcher: launcher
                .map(ToString::to_string)
                .or_else(|| self.launcher.clone()),
        }
    }

    /// These entries without the named ones.
    ///
    /// What an uninstall leaves of the record: the entries that were
    /// taken out are gone from it, and the ones that were not are still
    /// in it. A record that names an entry that is not there sends the
    /// next uninstall after a ghost.
    pub fn without(&self, names: &[String]) -> Entries {
        Entries {
            daemon: self
                .daemon
                .clone()
                .filter(|name| !names.iter().any(|other| other == name)),
            launcher: self
                .launcher
                .clone()
                .filter(|name| !names.iter().any(|other| other == name)),
        }
    }
}

/// The record as the file holds it.
///
/// One line per entry, the key and the name separated by a colon and a
/// space. The name is the rest of the line, so a name with a colon in it
/// survives the round trip.
pub fn render(entries: &Entries) -> String {
    let mut text = String::from(HEADER);
    text.push('\n');
    for (key, name) in [("daemon", &entries.daemon), ("launcher", &entries.launcher)] {
        if let Some(name) = name {
            text.push_str(&format!("{key}: {name}\n"));
        }
    }
    text
}

/// The record as the file holds it, read back.
///
/// `None` for a text that is not a record: a header nobody knows, a line
/// that is not an entry, an entry named twice, an entry with no name. All
/// of them mean the same thing — this file does not say what is
/// registered — and none of them is an error: a record this version
/// cannot read is a record that is not there.
pub fn parse(text: &str) -> Option<Entries> {
    let mut lines = text.lines();
    if lines.next()? != HEADER {
        return None;
    }
    let mut entries = Entries::default();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (key, name) = line.split_once(": ")?;
        if name.is_empty() {
            return None;
        }
        match key {
            "daemon" => {
                if entries.daemon.is_some() {
                    return None;
                }
                entries.daemon = Some(name.to_string());
            }
            "launcher" => {
                if entries.launcher.is_some() {
                    return None;
                }
                entries.launcher = Some(name.to_string());
            }
            _ => return None,
        }
    }
    Some(entries)
}

/// The record's path under a cache directory.
///
/// It is in the `rgy` directory, beside the daemon's index and the socket
/// the clients reach it through: one directory for this root's files, in
/// the place the platform owns.
#[cfg(feature = "std")]
pub fn path_in(cache_dir: &std::path::Path) -> std::path::PathBuf {
    cache_dir.join("rgy").join(FILE_NAME)
}

/// The record's path on this machine.
///
/// `None` when the machine has no cache directory to speak of: there is
/// nowhere to keep the names, and the tool says so rather than inventing
/// a path in a shared directory.
#[cfg(feature = "std")]
pub fn path() -> Option<std::path::PathBuf> {
    crate::cache_dir().map(|dir| path_in(&dir))
}

/// The record on this machine, if there is one.
///
/// A record that is not there, one that cannot be read and one that is
/// malformed are all the same answer: no record, and the platform's
/// default names.
#[cfg(feature = "std")]
pub fn read(path: &std::path::Path) -> Option<Entries> {
    let text = std::fs::read_to_string(path).ok()?;
    parse(&text)
}

/// Write the record down, or take it away when there is nothing to write.
///
/// An empty record is no record: the file goes, so a machine whose
/// entries are all gone has nothing left to be reminded of.
#[cfg(feature = "std")]
pub fn write(path: &std::path::Path, entries: &Entries) -> std::io::Result<()> {
    if entries.is_empty() {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_atomic(path, &render(entries))
}

/// Replace a file with these contents, whole or not at all.
///
/// A temporary file beside it, then a rename over it: a reader that
/// catches the file between the two sees the old record or the new one,
/// never half of either.
#[cfg(feature = "std")]
fn write_atomic(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let temp = temp_path(path);
    if let Err(e) = std::fs::write(&temp, text) {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    if let Err(e) = replace(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    Ok(())
}

/// The file the record is written to before it replaces the record.
///
/// Beside the record and not in the temporary folder of the machine: the
/// move that replaces a file has to be a move **inside one volume**. The
/// name carries the process, so two installs at the same moment never
/// write or rename the same file.
#[cfg(feature = "std")]
fn temp_path(path: &std::path::Path) -> std::path::PathBuf {
    let mut sibling = path.to_path_buf();
    sibling.set_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .map(|file| file.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));
    sibling
}

/// The move that replaces the record with the temporary file.
///
/// The platform's own call, tried a few times: another process can have
/// the file open at that instant, and a refusal that lasts a moment is
/// not a refusal.
#[cfg(feature = "std")]
fn replace(temp: &std::path::Path, record: &std::path::Path) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        match std::fs::rename(temp, record) {
            Ok(()) => return Ok(()),
            Err(err) => {
                attempt += 1;
                if attempt >= 5 {
                    return Err(err);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record says what the install registered, and says it again
    /// when it is read back.
    #[test]
    fn a_record_survives_the_round_trip() {
        let entries = Entries {
            daemon: Some("my-daemon".to_string()),
            launcher: Some("rgy-rgxy".to_string()),
        };
        let text = render(&entries);
        assert_eq!(parse(&text), Some(entries), "{text}");
    }

    /// A record with one entry says one entry.
    #[test]
    fn a_record_of_one_entry_is_one_entry() {
        let entries = Entries {
            daemon: Some("my-daemon".to_string()),
            launcher: None,
        };
        let text = render(&entries);
        assert_eq!(parse(&text), Some(entries), "{text}");
        assert!(!text.contains("launcher"), "{text}");
    }

    /// A name with a colon in it survives: the separator is the first
    /// one, and the name is the rest of the line.
    #[test]
    fn a_name_with_a_colon_in_it_survives() {
        let entries = Entries {
            daemon: Some("weird: name".to_string()),
            launcher: None,
        };
        let text = render(&entries);
        assert_eq!(parse(&text), Some(entries), "{text}");
    }

    /// A text that is not a record is no record, and never an error.
    ///
    /// Every one of these is a file somebody left behind: a record
    /// written by a version nobody knows, a file that was truncated, a
    /// file that was edited by hand. None of them may stop the tool.
    #[test]
    fn a_text_that_is_not_a_record_is_no_record() {
        for text in [
            "",
            "not a record at all\n",
            "rgy-autostart entries v2\ndaemon: x\n",
            "rgy-autostart entries v1\nsomething: x\n",
            "rgy-autostart entries v1\ndaemon: \n",
            "rgy-autostart entries v1\ndaemon: x\ndaemon: y\n",
            "rgy-autostart entries v1\nlauncher: x\nlauncher: y\n",
            "rgy-autostart entries v1\ndaemon x\n",
        ] {
            assert_eq!(parse(text), None, "{text:?} is not a record");
        }
    }

    /// A record that names nothing is empty, and the entries that are
    /// gone are gone from it.
    #[test]
    fn an_entry_that_was_taken_out_is_not_in_the_record_any_more() {
        let entries = Entries {
            daemon: Some("my-daemon".to_string()),
            launcher: Some("rgy-rgxy".to_string()),
        };
        let without = entries.without(&["my-daemon".to_string()]);
        assert_eq!(without.daemon, None);
        assert_eq!(without.launcher, Some("rgy-rgxy".to_string()));
        assert!(!without.is_empty());

        let without = entries.without(&["my-daemon".to_string(), "rgy-rgxy".to_string()]);
        assert!(without.is_empty(), "{without:?}");
    }

    /// An install adds what it registered and keeps what it did not.
    ///
    /// `--launcher-only` is the case: the launcher's entry is added, and
    /// the daemon's line an earlier install wrote stays — it is the line
    /// the uninstall needs to find that daemon.
    #[test]
    fn an_install_keeps_the_entries_it_did_not_register() {
        let recorded = Entries {
            daemon: Some("rgy-searchd".to_string()),
            launcher: None,
        };

        let after = recorded.after_install(None, Some("rgy-rgxy"));
        assert_eq!(after.daemon.as_deref(), Some("rgy-searchd"), "kept");
        assert_eq!(after.launcher.as_deref(), Some("rgy-rgxy"), "added");

        // A name this run registered replaces the recorded one: an entry
        // registered under a second name is the one that has to go.
        let moved_again = after.after_install(Some("other-daemon"), None);
        assert_eq!(moved_again.daemon.as_deref(), Some("other-daemon"));
        assert_eq!(moved_again.launcher.as_deref(), Some("rgy-rgxy"));

        // Nothing registered, nothing lost.
        assert_eq!(recorded.after_install(None, None), recorded);
    }

    /// A name nobody took out stays in the record.
    #[test]
    fn an_entry_that_was_not_taken_out_stays_in_the_record() {
        let entries = Entries {
            daemon: Some("my-daemon".to_string()),
            launcher: None,
        };
        let without = entries.without(&["some-other-name".to_string()]);
        assert_eq!(without, entries);
    }

    #[cfg(feature = "std")]
    #[test]
    fn the_record_is_written_where_the_cache_directory_is() {
        assert_eq!(
            path_in(std::path::Path::new("/home/u/.cache")),
            std::path::PathBuf::from("/home/u/.cache/rgy/autostart.txt")
        );
    }

    /// The record on disk is the record in memory, and a record that is
    /// not there is no record.
    #[cfg(feature = "std")]
    #[test]
    fn the_record_is_read_back_from_the_file() {
        let dir = std::env::temp_dir().join(format!("rgy-autostart-record-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = path_in(&dir);

        assert_eq!(read(&path), None, "a record that is not there is no record");

        let entries = Entries {
            daemon: Some("my-daemon".to_string()),
            launcher: None,
        };
        write(&path, &entries).expect("the record is written");
        assert_eq!(read(&path), Some(entries.clone()));

        // A record that names nothing is no record, and the file goes.
        write(&path, &Entries::default()).expect("the record is taken away");
        assert!(!path.exists(), "the file is gone");
        assert_eq!(read(&path), None);

        // A file that is not a record is no record, and it is not an
        // error either: the tool falls back to the default names.
        std::fs::create_dir_all(path.parent().unwrap()).expect("the directory");
        std::fs::write(&path, b"not a record").expect("the file is there");
        assert_eq!(read(&path), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
