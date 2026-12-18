// SPDX-License-Identifier: Apache-2.0

//! The machine behind the terminal's actions.
//!
//! The model decides what the user asked for; this is what carries it out.
//! The window has `rgy_launcher_windows::actions` and
//! `rgy_launcher_x11::actions` behind it, and the terminal had nothing:
//! `>copy` printed the path and said the terminal owns no clipboard,
//! `>folder` printed the folder and said it cannot open one, and
//! `>settings` printed where the file is. That is a launcher that names
//! its options and then declines them.
//!
//! [`Runner`] is the seam the caller fills (`rgxy` implements it in its
//! own `tui_actions.rs`). `rgxy` hands the terminal the
//! same platform actions its window uses, plus its settings store, so the
//! two faces do the same things to the same files. A terminal started
//! without a runner keeps the old, honest notices: the words say what it
//! really did, and a face that cannot carry an action out must not claim
//! it did.
//!
//! The trait lives here and not in the model because the model is
//! `no_std` and knows nothing about a machine.

use rgy_launcher::text::Text;
use rgy_launcher::{Overrides, Queries, Settings, Stars};

/// What deleting the index did, for the terminal's row to say.
///
/// The count is deliberately coarse: the index is a blob and its sidecars,
/// one to three files, and a user reads "3 files" and not a list. The
/// sentence is built here rather than in the machine, so a machine answers
/// with the same words whenever it answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deleted {
    /// Nothing was there to remove.
    Nothing,
    /// How many files were removed.
    Files(usize),
}

impl Deleted {
    /// The sentence the row answers with, in the user's language.
    ///
    /// One file and several have two words, the way a count does, and
    /// "nothing" is its own sentence: a user who pressed the row on an empty
    /// folder was not told that a failure happened.
    pub fn sentence(self, text: &Text) -> String {
        match self {
            Deleted::Nothing => text.index_deleted_nothing.to_string(),
            Deleted::Files(count) => {
                let word = if count == 1 {
                    text.index_file_one
                } else {
                    text.index_files_many
                };
                text.index_deleted
                    .replace("{}", &word.replace("{}", &count.to_string()))
            }
        }
    }
}

/// The index's value row: what the index is, or the word for its absence.
///
/// The reading is [`rgy_name_core::persist::measure`] — one implementation,
/// in the crate that writes the blob — and the words are the model's
/// ([`Settings::index_line`]), so the terminal and the window cannot
/// disagree about how a count or a size is spelled. A machine that names no
/// blob has no index to measure, and says so.
pub fn index_line(blob: Option<&std::path::Path>, lang: rgy_launcher::text::Lang) -> String {
    let text = Text::for_lang(lang);
    let Some(blob) = blob else {
        return text.index_none.to_string();
    };
    let Some((root, entries, bytes, built)) = rgy_name_core::persist::measure(blob) else {
        return text.index_none.to_string();
    };
    // A blob with no sidecar has no root to name: the row says so with a
    // dash rather than with an empty segment.
    let root = if root.is_empty() {
        "—".to_string()
    } else {
        root
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Settings::index_line(&root, entries, bytes, built, now, lang)
}

/// A bundle the terminal's import read back, and what the screen wears after.
///
/// The machine parses the whole file before it writes any of it, and it
/// answers with the parts it applied: the panel takes the settings as its
/// own and the star set as the session's, so the row's sentence and the
/// screen cannot disagree about what was imported. [`Bundle::path`] is the
/// file the answer names, because the panel has no field to type one into.
#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    /// The settings the bundle carried, and the machine now has.
    pub settings: Settings,
    /// The stars the bundle carried, and the machine now has — the whole set.
    pub stars: Stars,
    /// The file it was read from, spelled whole for the answer.
    pub path: String,
}

/// What the terminal asks the machine to do.
pub trait Runner {
    /// Whether this runner really carries actions out.
    ///
    /// [`NoRunner`] says no, so a terminal started without a machine keeps
    /// the notices that describe what it can do instead of reporting a
    /// failure for a call it never made.
    fn available(&self) -> bool {
        true
    }

    /// Open a path with the platform's default program.
    fn open(&self, path: &str) -> Result<(), String>;

    /// Open the folder that holds a path, with the file selected where the
    /// platform can select it.
    fn open_folder(&self, path: &str) -> Result<(), String>;

    /// Open a terminal emulator in a path (when directory) or its parent folder.
    fn open_terminal(&self, _path: &str) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    /// Put a path on the clipboard, and say what was done.
    ///
    /// The sentence is the machine's: the window's clipboard is the
    /// window's to claim, and the terminal's is the terminal's — a
    /// terminal that does not implement OSC 52 ignores the bytes, and a
    /// face that cannot carry an action out must not claim it did.
    ///
    /// The word is the vocabulary's, in the language the user reads, and
    /// the path goes in its hole.
    fn copy_path(&self, path: &str) -> Result<&'static str, String>;

    /// The clipboard's text, when the machine can read it.
    ///
    /// `None` is "no text", not an error: a terminal whose clipboard cannot
    /// be read still receives a paste from its own bracketed-paste bytes,
    /// and the key says so rather than inventing an empty paste.
    fn paste_text(&self) -> Option<String>;

    /// The settings in effect, as the files have them.
    fn settings(&self) -> Settings;

    /// The keys a hand-edited file holds, as of the last
    /// [`Runner::settings`]: the panel shows them and does not change them.
    fn overrides(&self) -> Overrides {
        Overrides::default()
    }

    /// Write the settings back to the file.
    fn save_settings(&self, settings: &Settings) -> Result<(), String>;

    /// The queries the user used before.
    ///
    /// The history is the machine's, the way the settings file is: the
    /// list and the walk are the model's (`rgy_launcher::Queries`) and the
    /// file they live in is the caller's. A caller with no machine answers
    /// with an empty history, and the keys that walk it do nothing.
    fn queries(&self) -> Queries {
        Queries::new()
    }

    /// Write the queries back to the file.
    ///
    /// The write is the caller's: a history that cannot be written is a
    /// history the user believes in and the machine does not have, and the
    /// caller is the one who can say so.
    fn save_queries(&self, _queries: &Queries) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    /// Start the daemon, and say what is happening.
    ///
    /// The work is a program that runs to the end (`rgy-autostart install`)
    /// and it is not the terminal's to wait for: the machine starts it on a
    /// thread of its own and answers with the sentence the panel shows —
    /// `Ok` is "it is on its way", not "it is up". What the program
    /// finally said arrives through [`Runner::daemon_news`], which the loop
    /// asks between the keys.
    ///
    /// The default refuses, so a caller with no machine keeps the honest
    /// sentence that names the command to type.
    fn start_daemon(&self) -> Result<String, String> {
        Err(String::from("no runner"))
    }

    /// What the daemon's start had to say, when it has finished.
    ///
    /// `None` is "nothing new": the program may still be running, or it may
    /// have said what it had to say already. The loop asks once per tick.
    fn daemon_news(&self) -> Option<String> {
        None
    }

    /// The files the user starred, as the machine has them.
    ///
    /// The set and what a star does to the order are the model's
    /// ([`rgy_launcher::Stars`]); the file it lives in is the caller's, the
    /// way the settings file and the queries file are. The default is an
    /// empty set: a caller with no machine has no file and no stars, and
    /// the key that stars a row still stars it for the session.
    fn stars(&self) -> Stars {
        Stars::new()
    }

    /// Write the stars back to the file.
    ///
    /// The default says the write was done, because the set the terminal
    /// holds is the set the session uses: a caller with no machine has no
    /// file to write and nothing to refuse. A caller with a file overrides
    /// this and answers with what its write did.
    fn save_stars(&self, _stars: &Stars) -> Result<(), String> {
        Ok(())
    }

    /// Stop the daemon and close every searchd, and say what happened.
    ///
    /// The work is a program that runs to the end, and it is the machine's:
    /// the window asks the same tool `>daemon` asks, and the terminal asks
    /// the runner. `Ok` carries what the tool said; `Err` carries the
    /// reason in the tool's own words.
    ///
    /// The default refuses, with the sentence that says why: a terminal
    /// with no machine behind it cannot stop a daemon it does not own, and
    /// a refusal that said nothing would leave the user with a row that
    /// does nothing.
    fn stop_daemon(&self) -> Result<String, String> {
        Err(String::from("the terminal cannot stop the daemon here"))
    }

    /// The name index the panel's value row measures, if the machine names
    /// one.
    ///
    /// The blob the local fallback reads for the folder it searches. The
    /// default names none: a caller with no machine has no cache directory
    /// and no index, and the row says so with
    /// [`rgy_launcher::text::Text::index_none`] rather than inventing a path
    /// that is not there.
    fn index_blob(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// Delete the index and force a rebuild, and say what was removed.
    ///
    /// `Ok` carries how many files went; `Err` carries the reason in the
    /// machine's words. The default refuses with the sentence that says why:
    /// a terminal with no machine cannot delete an index it does not own, and
    /// a refusal that said nothing would leave the user with a row that does
    /// nothing.
    fn delete_index(&self) -> Result<Deleted, String> {
        Err(String::from("the terminal cannot delete the index here"))
    }

    /// Write the settings and the stars to a bundle, and say where it went.
    ///
    /// The path is the machine's: the panel has no field to type one into,
    /// so the machine names a fixed file and answers with its full spelling
    /// — a file the user cannot find is a file that was not exported. `Ok`
    /// is the path; `Err` is the reason the write refused, in the machine's
    /// words. The default refuses with the sentence that says the terminal
    /// has no bundle to write: a row that did nothing and said nothing would
    /// be a row the user presses again.
    fn export_bundle(&self, _settings: &Settings, _stars: &Stars) -> Result<String, String> {
        Err(String::from("the terminal cannot export a bundle here"))
    }

    /// Read the bundle back and replace the settings and the stars with it.
    ///
    /// The machine parses the whole file before it writes any of it: a
    /// bundle that does not parse is an `Err` that changed nothing on the
    /// machine, and the caller's refusal sentence says so. `Ok` carries the
    /// parts it applied ([`Bundle`]), so the screen wears what the machine
    /// now has. The default refuses for the reason `export_bundle`'s does.
    fn import_bundle(&self) -> Result<Bundle, String> {
        Err(String::from("the terminal cannot import a bundle here"))
    }

    /// Ensure `settings.json` exists and open it in the user's editor/program.
    fn open_settings_json(&self) -> Result<String, String> {
        Err(String::from("the terminal cannot open settings.json here"))
    }

    /// Open `path` in the configured `$VISUAL`/`$EDITOR` (or platform default editor).
    fn open_editor(&self, _path: &str) -> Result<(), String> {
        Err(String::from("editor not configured"))
    }

    /// Whether opening the editor requires suspending the terminal raw/alternate screen.
    fn editor_needs_terminal(&self) -> bool {
        false
    }

    /// Run the configured editor in the foreground with inherited stdio while TUI is suspended.
    fn open_editor_foreground(&self, path: &str) -> Result<(), String> {
        self.open_editor(path)
    }

    /// Recently opened/searched items or queries supplied by the host runner.
    fn recents(&self) -> Vec<String> {
        Vec::new()
    }

    /// Validated custom user themes loaded from the host config directory.
    fn custom_themes(&self) -> Vec<(String, rgy_launcher::Theme)> {
        Vec::new()
    }

    /// Whether the host desktop/OS currently prefers a light colour scheme.
    fn system_is_light(&self) -> bool {
        false
    }
}

/// A terminal that owns no machine: the old notices stay true.
///
/// Every call answers with a refusal, and [`Runner::available`] says so
/// before any of them is made. It is the default for the entry points that
/// take no runner, so a caller that does not have a platform behind it is
/// not a caller that suddenly claims to open files.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoRunner;

impl Runner for NoRunner {
    fn available(&self) -> bool {
        false
    }

    fn open(&self, _path: &str) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    fn open_folder(&self, _path: &str) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    fn copy_path(&self, _path: &str) -> Result<&'static str, String> {
        Err(String::from("no runner"))
    }

    fn paste_text(&self) -> Option<String> {
        None
    }

    fn settings(&self) -> Settings {
        Settings::default()
    }

    fn save_settings(&self, _settings: &Settings) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    fn queries(&self) -> Queries {
        Queries::new()
    }

    fn save_queries(&self, _queries: &Queries) -> Result<(), String> {
        Err(String::from("no runner"))
    }

    fn start_daemon(&self) -> Result<String, String> {
        Err(String::from("no runner"))
    }
}
