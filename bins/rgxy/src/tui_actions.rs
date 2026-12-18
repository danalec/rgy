// SPDX-License-Identifier: Apache-2.0

//! The machine behind `rgxy --tui`'s actions.
//!
//! The window driver reaches its platform through `platform::backend`, and
//! the terminal reaches the SAME actions through this file. It implements
//! [`rgy_search_ui::Runner`]: the terminal decides what the user asked for,
//! and this is what opens the file, opens its folder, takes or gives the
//! clipboard and reads or writes the settings file.
//!
//! Two rules keep it honest:
//!
//! - The X11 clipboard in `rgy-launcher-x11::actions` belongs to the
//!   window's display connection, which a terminal session does not have.
//!   On unix the terminal writes the clipboard with **OSC 52**, the escape
//!   sequence a terminal understands, straight to `/dev/tty` — no X
//!   connection, no external helper, no hang. A terminal that does not
//!   implement OSC 52 ignores the sequence, and the notice still names the
//!   path. Reading it back is the terminal's own bracketed-paste job, so
//!   `paste_text` answers `None` there rather than pretending.
//! - On a host with neither window backend (macOS) the actions fall back
//!   to `std::process::Command` and the platform's own opener. A refusal
//!   is a sentence the terminal can show, not a panic. FreeBSD has the
//!   X11 backend, so `open`/`open_folder` go through it there.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;

use rgy_launcher::stars::Stars;
use rgy_launcher::text::Lang;
use rgy_launcher::{Overrides, Queries, Settings};
use rgy_search_ui::Runner;

use crate::settings_store;

type CachedThemes = Option<(std::time::Instant, Vec<(String, rgy_launcher::Theme)>)>;

/// The terminal's machine, in the language the launcher speaks.
pub struct TuiActions {
    lang: Lang,
    /// The keys `settings.json` held when the settings were last read.
    held: RefCell<Overrides>,
    /// The thread that writes the query history.
    ///
    /// The store is behind a lock that can be held for seconds, and the
    /// terminal cannot wait for it with the frame on the screen: the
    /// writes go to a thread of their own, in the order they were asked
    /// for, and the runner waits for that thread when it is dropped —
    /// after the screen is down, so the word about a failed write lands on
    /// the terminal and not on the frame.
    writer: RefCell<Option<Writer>>,
    /// The word that has to be said when the session is over.
    ///
    /// A refusal of the write is a word the user has to read: a history
    /// that is silently not written is a history the user believes in and
    /// the machine does not have.
    pending: RefCell<Option<String>>,
    /// What the daemon's start had to say, once it has finished.
    ///
    /// The tool that registers the daemon runs to the end — it asks the
    /// task scheduler, it talks to systemd — and the terminal does not wait
    /// for it with the frame on the screen: the work goes to a thread of
    /// its own and the answer is left here for the loop to take between
    /// the keys.
    #[cfg(any(
        windows,
        target_os = "linux",
        target_os = "freebsd",
        target_os = "macos"
    ))]
    daemon: RefCell<Option<std::sync::mpsc::Receiver<String>>>,
    /// Cached custom themes (refreshed periodically rather than per frame).
    cached_custom_themes: RefCell<CachedThemes>,
    /// Cached MRU recent paths (refreshed periodically rather than per frame).
    cached_recents: RefCell<Option<(std::time::Instant, Vec<String>)>>,
    /// Cached OS light-mode detection when `RGY_THEME_MODE` is not overriding.
    cached_light: RefCell<Option<(std::time::Instant, bool)>>,
}

impl TuiActions {
    /// A runner that says its refusals in `lang`.
    pub fn new(lang: Lang) -> TuiActions {
        TuiActions {
            lang,
            held: RefCell::new(Overrides::default()),
            writer: RefCell::new(None),
            pending: RefCell::new(None),
            #[cfg(any(
                windows,
                target_os = "linux",
                target_os = "freebsd",
                target_os = "macos"
            ))]
            daemon: RefCell::new(None),
            cached_custom_themes: RefCell::new(None),
            cached_recents: RefCell::new(None),
            cached_light: RefCell::new(None),
        }
    }

    /// Say, in the launcher's language, that the history was not written.
    fn say(&self, reason: &str) {
        let text = rgy_launcher::text::Text::for_lang(self.lang);
        eprintln!(
            "rgxy: {}",
            text.queries_not_saved.replace("{reason}", reason)
        );
    }
}

impl Drop for TuiActions {
    fn drop(&mut self) {
        // The session is over and the screen is down: the writes are
        // waited for here, and the words about them land on the terminal
        // the user is looking at.
        let failure = match self.writer.borrow_mut().take() {
            Some(writer) => writer.finish(),
            None => None,
        };
        if let Some(reason) = failure {
            self.say(&reason);
        }
        if let Some(reason) = self.pending.borrow_mut().take() {
            self.say(&reason);
        }
    }
}

/// The thread that writes the query history.
///
/// One worker and one queue: the writes come in the order the results
/// were used, and a thread per write would let a slow share grow the
/// process without bound.
struct Writer {
    /// The queries to write, in the order they were used.
    queue: Sender<Queries>,
    /// The thread itself, and the word about the last write that failed.
    thread: JoinHandle<Option<String>>,
}

impl Writer {
    /// A writer with a thread of its own, writing to `path`.
    fn new(path: PathBuf) -> Writer {
        let (queue, received) = channel::<Queries>();
        let thread = std::thread::spawn(move || {
            let mut reason = None;
            for queries in received {
                if let Err(err) = write(&path, &queries) {
                    reason = Some(err.to_string());
                }
            }
            reason
        });
        Writer { queue, thread }
    }

    /// Ask for a write.
    fn save(&self, queries: &Queries) -> Result<(), String> {
        self.queue
            .send(queries.clone())
            .map_err(|_| String::from("the writer is gone"))
    }

    /// Wait for the writes and say what failed.
    fn finish(self) -> Option<String> {
        // The sender goes with the writer: the channel closes, the thread
        // ends, and the join is what says the write is on the disk.
        drop(self.queue);
        self.thread.join().ok().flatten()
    }
}

/// Write the queries to the store.
fn write(path: &Path, queries: &Queries) -> Result<(), String> {
    crate::queries::save(path, queries).map_err(|err| err.to_string())
}

impl Runner for TuiActions {
    fn open(&self, path: &str) -> Result<(), String> {
        open(path, self.lang)
    }

    fn open_folder(&self, path: &str) -> Result<(), String> {
        reveal(path, self.lang)
    }

    fn open_terminal(&self, path: &str) -> Result<(), String> {
        open_terminal(path, self.lang)
    }

    fn copy_path(&self, path: &str) -> Result<&'static str, String> {
        copy_path(path, self.lang)
    }

    fn paste_text(&self) -> Option<String> {
        paste_text()
    }

    fn settings(&self) -> Settings {
        let loaded = settings_store::current();
        // A broken settings.json or an unreadable settings.tsv is said on
        // stderr, the terminal's word place (S2) — not dropped silently
        // while every override it carried is ignored.
        if let Some(err) = &loaded.error {
            eprintln!("rgxy: settings.tsv: {err}");
        }
        for problem in &loaded.problems {
            eprintln!("rgxy: {problem}");
        }
        *self.held.borrow_mut() = loaded.held;
        loaded.settings
    }

    fn overrides(&self) -> Overrides {
        self.held.borrow().clone()
    }

    fn save_settings(&self, settings: &Settings) -> Result<(), String> {
        let path = settings_store::store_path()
            .ok_or_else(|| String::from("the settings file has no path"))?;
        let refused = settings_store::save_layered(&path, settings, &self.held.borrow())
            .map_err(|err| err.to_string())?;
        if refused.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "settings.json now sets {}: that change was not saved; restart rgxy",
                refused.join(", ")
            ))
        }
    }

    fn queries(&self) -> Queries {
        // The history is read once, when the session starts, and before the
        // alternate screen is up: a word about a file that could not be
        // read belongs on the terminal the user is looking at, and not on
        // the frame. A file that is not there is no history and not an
        // error — a launcher that has never opened anything has remembered
        // no query.
        let Some(path) = crate::queries::store_path() else {
            return Queries::new();
        };
        match crate::queries::load(&path) {
            Ok(queries) => queries,
            Err(err) => {
                eprintln!("rgxy: {}", crate::queries::read_error(&err, self.lang));
                Queries::new()
            }
        }
    }

    fn save_queries(&self, queries: &Queries) -> Result<(), String> {
        // The write is the store's own, and it is the store's thread too:
        // the lock can be held for seconds, and the terminal cannot wait
        // for it with the frame on the screen. The word about a write that
        // failed is said when the session is over, with the screen down.
        let Some(path) = crate::queries::store_path() else {
            return Err(self.refuse("the query history has no path"));
        };
        let mut slot = self.writer.borrow_mut();
        let writer = slot.get_or_insert_with(|| Writer::new(path.clone()));
        writer.save(queries).map_err(|reason| self.refuse(&reason))
    }

    /// Start the daemon: the tool the release ships does it, and the
    /// terminal does not wait for it.
    ///
    /// The tool is the one `>daemon` runs in the window ([`crate::start_daemon`]),
    /// asked as a program and not linked as a library — the decision of what
    /// to register is the tool's `main`, and a second implementation here
    /// would be a second answer to it. It runs to the end, so it runs on a
    /// thread of its own, and what it says arrives through
    /// [`Runner::daemon_news`].
    #[cfg(any(
        windows,
        target_os = "linux",
        target_os = "freebsd",
        target_os = "macos"
    ))]
    fn start_daemon(&self) -> Result<String, String> {
        use rgy_launcher::text::Text;

        let lang = self.lang;
        let program = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("rgxy"));
        let (said, news) = channel::<String>();
        std::thread::spawn(move || {
            let word = match crate::start_daemon::start(&program, lang) {
                Ok(said) => said,
                Err(reason) => reason,
            };
            let _ = said.send(word);
        });
        *self.daemon.borrow_mut() = Some(news);
        Ok(Text::for_lang(lang).daemon_starting.to_string())
    }

    /// There is no tool that registers the daemon on this host, and the
    /// honest word is the command the user can type.
    #[cfg(not(any(
        windows,
        target_os = "linux",
        target_os = "freebsd",
        target_os = "macos"
    )))]
    fn start_daemon(&self) -> Result<String, String> {
        Err(rgy_launcher::text::Text::for_lang(self.lang)
            .notice_daemon
            .to_string())
    }

    /// What the daemon's start had to say, once it has finished.
    #[cfg(any(
        windows,
        target_os = "linux",
        target_os = "freebsd",
        target_os = "macos"
    ))]
    fn daemon_news(&self) -> Option<String> {
        let slot = self.daemon.borrow();
        let news = slot.as_ref()?;
        news.try_recv().ok()
    }

    /// The files the user starred, read from the store the window reads.
    ///
    /// The file is the window's ([`crate::stars::store_path`]) and so is the
    /// word about a file that could not be read: the terminal has no line
    /// under a field to say it on, and the sentence belongs on the terminal
    /// the user is looking at. A file that is not there is no stars and not
    /// an error — the state of a machine that never starred anything.
    fn stars(&self) -> Stars {
        self.stars_at(crate::stars::store_path().as_deref())
    }

    /// Write the whole set to the store the window writes.
    ///
    /// The answer is the store's own word about a write that did not go
    /// through, because the terminal puts it in the sentence the vocabulary
    /// has for it (`history_not_saved`): a reason that was already a sentence
    /// would be a sentence inside a sentence.
    fn save_stars(&self, stars: &Stars) -> Result<(), String> {
        self.save_stars_at(crate::stars::store_path().as_deref(), stars)
    }

    /// Stop the daemon and close every searchd, with the tool the window
    /// asks and the arguments the window asks it with.
    ///
    /// The tool is found beside **this program**, exactly as the window's
    /// `stopper_program` is built in [`crate::gui::run`], and the work is
    /// [`crate::gui::stop_the_daemon`] — a second implementation here would
    /// be a second answer to what to stop and what to say when the
    /// supervisor refuses.
    #[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
    fn stop_daemon(&self) -> Result<String, String> {
        let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rgxy"));
        self.stop_daemon_with(&program)
    }

    fn open_settings_json(&self) -> Result<String, String> {
        let store = settings_store::store_path()
            .ok_or_else(|| String::from("the settings file has no path"))?;
        let json = settings_store::json_path(&store);
        if !json.exists() {
            settings_store::create_json(&store).map_err(|err| err.to_string())?;
        }
        let json_str = json.to_string_lossy().into_owned();
        open(&json_str, self.lang)?;
        Ok(rgy_launcher::text::Text::for_lang(self.lang)
            .settings_json_opened
            .replace("{path}", &json_str))
    }

    fn open_editor(&self, path: &str) -> Result<(), String> {
        crate::editor::launch(path)
    }

    fn editor_needs_terminal(&self) -> bool {
        crate::editor::is_current_terminal_editor()
    }

    fn open_editor_foreground(&self, path: &str) -> Result<(), String> {
        crate::editor::launch_foreground(path)
    }

    fn recents(&self) -> Vec<String> {
        let now = std::time::Instant::now();
        if let Some((at, cached)) = self.cached_recents.borrow().as_ref()
            && now.duration_since(*at) < std::time::Duration::from_secs(5)
        {
            return cached.clone();
        }
        let recents = crate::mru::store_path()
            .and_then(|path| crate::mru::load(&path).ok())
            .map(|history| history.recent(50))
            .unwrap_or_default();
        *self.cached_recents.borrow_mut() = Some((now, recents.clone()));
        recents
    }

    fn custom_themes(&self) -> Vec<(String, rgy_launcher::Theme)> {
        let now = std::time::Instant::now();
        if let Some((at, cached)) = self.cached_custom_themes.borrow().as_ref()
            && now.duration_since(*at) < std::time::Duration::from_secs(5)
        {
            return cached.clone();
        }
        let loaded = crate::custom_themes::load_all();
        *self.cached_custom_themes.borrow_mut() = Some((now, loaded.clone()));
        loaded
    }

    fn system_is_light(&self) -> bool {
        if let Ok(mode) = std::env::var("RGY_THEME_MODE")
            && let Some(parsed) = crate::os_theme::parse_mode_override(&mode)
        {
            return parsed;
        }
        let now = std::time::Instant::now();
        if let Some((at, cached)) = *self.cached_light.borrow()
            && now.duration_since(at) < std::time::Duration::from_secs(5)
        {
            return cached;
        }
        let detected = crate::os_theme::system_is_light();
        *self.cached_light.borrow_mut() = Some((now, detected));
        detected
    }
}

impl TuiActions {
    /// Keep the word that has to be said, and answer with it.
    ///
    /// A refusal that nobody reads is a refusal that did not happen: the
    /// word waits for the end of the session, when the screen is down and
    /// the terminal the user is looking at is the one that says it.
    fn refuse(&self, reason: &str) -> String {
        *self.pending.borrow_mut() = Some(reason.to_string());
        reason.to_string()
    }

    /// The stars in `path`, said the way the window says them.
    ///
    /// The rule is the window's (`gui::stars_memory`): no path
    /// is no stars, a file that is not there is no stars and not an error,
    /// and a file that is there and cannot be read is the launcher's own
    /// sentence on stderr — the stars are gone for this run and the order
    /// falls back to the engine's, and the two facts have to be told apart.
    fn stars_at(&self, path: Option<&Path>) -> Stars {
        let Some(path) = path else {
            return Stars::new();
        };
        match crate::stars::load(path) {
            Ok(stars) => stars,
            Err(err) => {
                eprintln!("rgxy: {}", crate::stars::read_error(&err, self.lang));
                Stars::new()
            }
        }
    }

    /// Write the whole set to `path`, and answer with what the store said.
    ///
    /// What is written is what the caller holds: the store's own rule, and
    /// the reason a star the user took away is in neither set.
    fn save_stars_at(&self, path: Option<&Path>, stars: &Stars) -> Result<(), String> {
        let Some(path) = path else {
            return Err(String::from("the star store has no path"));
        };
        crate::stars::save(path, stars).map_err(|err| err.to_string())
    }

    /// The window's stop, asked for `program`.
    ///
    /// The tool is found beside the program and the arguments are the
    /// window's own (`stop --all`): this is a delegation, not a second
    /// implementation.
    #[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
    fn stop_daemon_with(&self, program: &Path) -> Result<String, String> {
        crate::gui::stop_the_daemon(program, self.lang)
    }
}

// --- opening a path -----------------------------------------------------------

#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
fn open(path: &str, lang: Lang) -> Result<(), String> {
    crate::platform::backend::actions::open(path, lang)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
fn open(path: &str, lang: Lang) -> Result<(), String> {
    portable::spawn_detached(portable::opener(), &[path], lang)
}

#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
fn reveal(path: &str, lang: Lang) -> Result<(), String> {
    crate::platform::backend::actions::reveal(path, lang)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
fn reveal(path: &str, lang: Lang) -> Result<(), String> {
    portable::spawn_detached(portable::opener(), &[portable::parent_of(path)], lang)
}

#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
fn open_terminal(path: &str, lang: Lang) -> Result<(), String> {
    crate::platform::backend::actions::open_terminal(path, lang)
}

#[cfg(target_os = "macos")]
fn open_terminal(path: &str, lang: Lang) -> Result<(), String> {
    let dir = if Path::new(path).is_dir() {
        path
    } else {
        rgy_launcher::actions::Action::folder_of(path)
    };
    portable::spawn_detached("open", &["-a", "Terminal", dir], lang)
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "freebsd",
    target_os = "macos"
)))]
fn open_terminal(path: &str, lang: Lang) -> Result<(), String> {
    let dir = if Path::new(path).is_dir() {
        path
    } else {
        rgy_launcher::actions::Action::folder_of(path)
    };
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(term) = std::env::var("TERMINAL") {
        let trimmed = term.trim();
        if !trimmed.is_empty() {
            candidates.push(trimmed.to_string());
        }
    }
    for fallback in ["x-terminal-emulator", "xterm"] {
        if !candidates.iter().any(|c| c == fallback) {
            candidates.push(fallback.to_string());
        }
    }
    let dir_owned = dir.to_string();
    std::thread::spawn(move || {
        for prog in candidates {
            if let Ok(mut child) = std::process::Command::new(&prog)
                .current_dir(&dir_owned)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                let _ = child.wait();
                return;
            }
        }
    });
    Ok(())
}

// --- the clipboard ------------------------------------------------------------

#[cfg(windows)]
fn copy_path(path: &str, lang: Lang) -> Result<&'static str, String> {
    // `OpenClipboard(null)` is the Win32 call that needs no window at all:
    // the console is not an X display that has to be opened first. The
    // clipboard is the machine's own here, and the machine can say that
    // it has the path.
    crate::platform::backend::actions::copy_path(path, lang)?;
    Ok(rgy_launcher::text::Text::for_lang(lang).notice_copied)
}

#[cfg(not(windows))]
fn copy_path(path: &str, lang: Lang) -> Result<&'static str, String> {
    // OSC 52 is the terminal's own clipboard, and the terminal is the one
    // that decides whether it takes it: a terminal that does not
    // implement it ignores the bytes. The sentence says what was done —
    // the path was written to the terminal's clipboard — and not what the
    // terminal may have made of it.
    portable::osc52(path)?;
    Ok(rgy_launcher::text::Text::for_lang(lang).notice_copied_terminal)
}

#[cfg(windows)]
fn paste_text() -> Option<String> {
    match crate::platform::backend::actions::paste_text() {
        crate::platform::backend::actions::Clipboard::Text(text) if !text.is_empty() => Some(text),
        _ => None,
    }
}

#[cfg(not(windows))]
fn paste_text() -> Option<String> {
    // A terminal delivers a paste as bracketed-paste bytes, and `term.rs`
    // already decodes them into keys. There is no portable OSC 52 *read*
    // that a terminal answers without a query/response the decoder does
    // not own, so the honest answer is "the terminal will paste it".
    None
}

// --- the portable half --------------------------------------------------------

/// The OSC 52 writer for the terminal's clipboard on every unix host, and
/// the platform's opener on hosts that have no window backend.
#[cfg(not(windows))]
mod portable {
    use std::io::Write;

    /// Put `text` on the terminal's clipboard with OSC 52.
    ///
    /// The sequence goes to `/dev/tty` and not to stdout: stdout is the
    /// alternate screen the frames are painted on, and a control sequence
    /// written between two rows would be a row the painter did not draw.
    /// A terminal that does not implement OSC 52 ignores the bytes; the
    /// caller still shows the path, so nothing is lost.
    pub fn osc52(text: &str) -> Result<(), String> {
        let mut tty = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/tty")
            .map_err(|err| format!("the terminal's clipboard could not be reached ({err})"))?;
        let mut body = String::from("\x1b]52;c;");
        base64(text.as_bytes(), &mut body);
        body.push('\x07');
        tty.write_all(body.as_bytes())
            .map_err(|err| format!("the clipboard sequence could not be written ({err})"))?;
        tty.flush()
            .map_err(|err| format!("the clipboard sequence could not be flushed ({err})"))
    }

    /// Base 64, written by hand: the terminal's clipboard is a byte string,
    /// and a crate for six lines of encoding is a crate the binary does not
    /// need.
    fn base64(bytes: &[u8], out: &mut String) {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut at = 0;
        while at + 3 <= bytes.len() {
            let n = (u32::from(bytes[at]) << 16)
                | (u32::from(bytes[at + 1]) << 8)
                | u32::from(bytes[at + 2]);
            out.push(TABLE[(n >> 18) as usize & 63] as char);
            out.push(TABLE[(n >> 12) as usize & 63] as char);
            out.push(TABLE[(n >> 6) as usize & 63] as char);
            out.push(TABLE[n as usize & 63] as char);
            at += 3;
        }
        let left = bytes.len() - at;
        if left > 0 {
            let n = (u32::from(bytes[at]) << 16)
                | (if left > 1 {
                    u32::from(bytes[at + 1]) << 8
                } else {
                    0
                });
            out.push(TABLE[(n >> 18) as usize & 63] as char);
            out.push(TABLE[(n >> 12) as usize & 63] as char);
            out.push(if left > 1 {
                TABLE[(n >> 6) as usize & 63] as char
            } else {
                '='
            });
            out.push('=');
        }
    }

    /// The program that opens a path with the platform's own association.
    #[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
    pub fn opener() -> &'static str {
        if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        }
    }

    /// Everything before the last separator — the folder that holds a path.
    #[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
    pub fn parent_of(path: &str) -> &str {
        match path.rfind(['/', '\\']) {
            Some(0) => &path[..1],
            Some(at) => &path[..at],
            None => ".",
        }
    }

    /// Open a path without waiting for a program that may outlive the TUI.
    ///
    /// The child is reaped on a thread of its own: dropping a `Child`
    /// without waiting leaves a zombie behind a resident launcher. All
    /// three streams go to the null device, so a GUI opener does not
    /// inherit the terminal's raw mode or write over the alternate screen.
    #[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
    pub fn spawn_detached(
        program: &str,
        args: &[&str],
        lang: rgy_launcher::text::Lang,
    ) -> Result<(), String> {
        use rgy_launcher::text::{Text, fill};
        use std::process::{Command, Stdio};

        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| {
                fill(
                    Text::for_lang(lang).could_not_open,
                    &[args.first().copied().unwrap_or(program), &err.to_string()],
                )
            })?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The encoder is the standard one, including the two paddings.
        #[test]
        fn the_osc52_body_is_base64() {
            let mut out = String::new();
            base64(b"abc", &mut out);
            assert_eq!(out, "YWJj");
            out.clear();
            base64(b"a", &mut out);
            assert_eq!(out, "YQ==");
            out.clear();
            base64(b"ab", &mut out);
            assert_eq!(out, "YWI=");
            out.clear();
            base64(b"", &mut out);
            assert!(out.is_empty());
        }

        /// A path with a separator keeps its folder, and a bare name is in
        /// the current one. This half exists only on a host with no window
        /// backend; the Linux backend opens the folder itself.
        #[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
        #[test]
        fn the_folder_is_the_part_before_the_last_separator() {
            assert_eq!(parent_of("/a/b/report.txt"), "/a/b");
            assert_eq!(parent_of("/report.txt"), "/");
            assert_eq!(parent_of("report.txt"), ".");
            assert_eq!(parent_of(r"C:\a\b.txt"), r"C:\a");
        }
    }
}

/// The store's writer, on a file of the test's own.
///
/// The store of the user who runs the tests is not a test fixture: the
/// writer is given a path, and the path is the test's.
#[cfg(test)]
mod writer_tests {
    use super::*;

    /// A directory of the test's own.
    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rgy-tui-queries-{name}-{}", std::process::id()))
    }

    /// The writer writes what it is given, and the write is on the disk
    /// when the writer is finished.
    #[test]
    fn the_writer_writes_the_queries_it_is_given() {
        let dir = scratch("writer");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the directory");
        let path = dir.join("queries.tsv");

        let mut queries = Queries::new();
        queries.record("invoice");
        let writer = Writer::new(path.clone());
        writer.save(&queries).expect("the write is queued");
        assert_eq!(writer.finish(), None, "the write did not fail");

        let written = crate::queries::load(&path).expect("the store is read");
        assert_eq!(written.entries(), ["invoice"], "the query is on the disk");
    }

    /// A write that cannot be made is said, and not swallowed.
    ///
    /// The path is inside a file that is not a directory: the store cannot
    /// be written there, and the word about it is what the session says
    /// when it ends.
    #[test]
    fn a_write_that_cannot_be_made_is_said() {
        let dir = scratch("writer-failed");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the directory");
        let file = dir.join("not-a-directory");
        std::fs::write(&file, b"x").expect("the file");

        let mut queries = Queries::new();
        queries.record("invoice");
        let writer = Writer::new(file.join("queries.tsv"));
        writer.save(&queries).expect("the write is queued");
        assert!(
            writer.finish().is_some(),
            "the failure is said and not swallowed"
        );
    }
}

/// The stars, on a store of the test's own.
///
/// The path the terminal reads is [`crate::stars::store_path`], which is the
/// cache directory of the machine the tests run on — the stars of the user
/// who runs the tests are not a test fixture, and a test that wrote them
/// would be a test that changes what the user's next launcher shows. So the
/// tests ask the two seams that take a path, the way the query history's
/// tests ask [`Writer::new`] for a path of their own; the trait methods are
/// the same two seams handed [`crate::stars::store_path`].
#[cfg(test)]
mod stars_tests {
    use super::*;

    /// A directory of the test's own.
    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rgy-tui-stars-{name}-{}", std::process::id()))
    }

    /// The terminal's stars are the store's, in the order they were starred.
    #[test]
    fn the_terminal_reads_the_stars_the_store_holds() {
        let dir = scratch("read");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("stars.tsv");
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        stars.add("C:/b/report.pdf");
        crate::stars::save(&path, &stars).expect("the store is written");

        let actions = TuiActions::new(Lang::English);
        assert_eq!(
            actions.stars_at(Some(&path)).paths(),
            ["C:/a/notes.txt", "C:/b/report.pdf"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A store that is not there is no stars, and neither is a machine with
    /// no path to a store: the normal state of a launcher that never starred
    /// anything.
    #[test]
    fn a_store_that_is_not_there_is_no_stars() {
        let dir = scratch("missing");
        let _ = std::fs::remove_dir_all(&dir);

        let actions = TuiActions::new(Lang::English);
        assert!(
            actions.stars_at(Some(&dir.join("stars.tsv"))).is_empty(),
            "a file that is not there is no stars and not an error"
        );
        assert!(actions.stars_at(None).is_empty(), "and neither is no path");
    }

    /// A store that is there and cannot be read is the launcher's own
    /// sentence, and the stars are gone for this run — the launcher must not
    /// say the stars are empty in silence, and it must not refuse to start.
    #[test]
    fn a_store_that_cannot_be_read_is_said_and_the_stars_are_empty() {
        let dir = scratch("unreadable");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        // A folder where the store should be: nothing can be read from it.
        let path = dir.join("stars.tsv");
        std::fs::create_dir_all(&path).expect("the folder is where the store should be");

        let actions = TuiActions::new(Lang::English);
        assert!(
            actions.stars_at(Some(&path)).is_empty(),
            "the stars are gone for this run"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the terminal writes the terminal reads back: the two faces share
    /// one store, so a star made in the terminal is a star in the window.
    #[test]
    fn what_the_terminal_writes_the_terminal_reads_back() {
        let dir = scratch("round-trip");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("stars.tsv");

        let actions = TuiActions::new(Lang::English);
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        actions
            .save_stars_at(Some(&path), &stars)
            .expect("the store is written");
        assert_eq!(actions.stars_at(Some(&path)).paths(), ["C:/a/notes.txt"]);

        // A star taken away stays away: the write is the caller's set.
        let mut fewer = Stars::new();
        fewer.add("C:/b/report.pdf");
        actions
            .save_stars_at(Some(&path), &fewer)
            .expect("the store is written again");
        assert_eq!(actions.stars_at(Some(&path)).paths(), ["C:/b/report.pdf"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A write that cannot be made is answered with the store's own words,
    /// and so is a machine with no path to a store.
    #[test]
    fn a_write_that_cannot_be_made_is_the_stores_own_word() {
        let dir = scratch("refused");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the directory");
        let file = dir.join("not-a-directory");
        std::fs::write(&file, b"x").expect("the file");

        let actions = TuiActions::new(Lang::English);
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        // The path is inside a file that is not a directory: the store
        // cannot be written there.
        let reason = actions
            .save_stars_at(Some(&file.join("stars.tsv")), &stars)
            .expect_err("the store cannot be written");
        assert!(
            !reason.is_empty(),
            "the reason is the store's own: {reason}"
        );

        let reason = actions
            .save_stars_at(None, &stars)
            .expect_err("there is no path to write to");
        assert_eq!(reason, "the star store has no path");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The stop, on a tool of the test's own.
///
/// The tool is asked as a program and not linked as a library, so a test has
/// to put a program beside a program of its own. It cannot write an
/// executable of its own on every host, so it copies one of the system's:
/// `attrib` obeys the arguments and says what it did not understand, and
/// `whoami` refuses them and says nothing. On unix the tool is a script of
/// the test's own.
#[cfg(all(test, any(windows, target_os = "linux", target_os = "freebsd")))]
mod stop_tests {
    use super::*;
    use rgy_launcher::text::Text;

    /// A directory of the test's own.
    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rgy-tui-stop-{name}-{}", std::process::id()))
    }

    /// A program of the test's own, with a tool beside it that obeys or
    /// refuses.
    fn program_with_a_tool(name: &str, obeys: bool) -> PathBuf {
        let dir = scratch(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        write_the_tool(&dir, obeys);
        dir.join(if cfg!(windows) { "rgxy.exe" } else { "rgxy" })
    }

    /// The tool beside the program, on Windows.
    #[cfg(windows)]
    fn write_the_tool(dir: &Path, obeys: bool) {
        let windows = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let source = windows
            .join("System32")
            .join(if obeys { "attrib.exe" } else { "whoami.exe" });
        std::fs::copy(&source, dir.join(crate::start_daemon::TOOL))
            .unwrap_or_else(|err| panic!("the tool is copied from {}: {err}", source.display()));
    }

    /// The tool beside the program, on unix: a script of the test's own.
    #[cfg(unix)]
    fn write_the_tool(dir: &Path, obeys: bool) {
        use std::os::unix::fs::PermissionsExt;

        let body = if obeys {
            "#!/bin/sh\necho the daemon was stopped\n"
        } else {
            "#!/bin/sh\necho access denied >&2\nexit 1\n"
        };
        let tool = dir.join(crate::start_daemon::TOOL);
        std::fs::write(&tool, body).expect("the tool is written");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
            .expect("the tool can be run");
    }

    /// The stop answers what the tool said, asked with the window's own
    /// arguments.
    ///
    /// A tool that obeys is a tool that ran, and a run with the rights is
    /// never asked again: this path is the same on every host.
    #[test]
    fn the_stop_answers_what_the_tool_said() {
        let program = program_with_a_tool("obeys", true);
        let actions = TuiActions::new(Lang::English);
        let answered = actions.stop_daemon_with(&program).expect("the tool obeyed");

        // The arguments are spelled out here, and not read from the window's
        // `stop_args`, so a terminal that asked for anything else would fail
        // this test.
        let tool =
            crate::start_daemon::tool_beside(&program).expect("the tool is beside the program");
        let output = crate::start_daemon::run(&tool, &["stop", "--all"]).expect("the tool runs");
        let said = crate::start_daemon::said(&output);
        if said.is_empty() {
            assert_eq!(
                answered,
                Text::for_lang(Lang::English).settings_stop_daemon,
                "a tool that said nothing is answered with the launcher's own sentence"
            );
        } else {
            assert_eq!(answered, said, "the answer is what the tool said");
        }
    }

    /// A stop the tool refuses names the command that would do it as
    /// administrator: a service is the one thing the tool does not own, and a
    /// bare "access denied" leaves the user with nothing to run.
    ///
    /// Windows only. There the refusal is asked again as the administrator,
    /// and this test must never raise a real UAC prompt on the machine that
    /// runs it, so the Windows half of the row is the window's own refusal
    /// path and the escalation policy, which are pure and tested in
    /// `escalate`. On a host with no elevator the refusal **is** the answer,
    /// and that is what this pins.
    #[cfg(not(windows))]
    #[test]
    fn a_stop_the_tool_refuses_names_the_command_that_would_do_it() {
        let program = program_with_a_tool("refuses", false);
        let actions = TuiActions::new(Lang::English);
        let reason = actions
            .stop_daemon_with(&program)
            .expect_err("the tool refused");
        assert!(reason.contains("sc stop rgy-searchd"), "{reason}");
    }

    /// The terminal asks the window's own stop, with the program it runs as:
    /// the tool is found beside this program, the way the window's
    /// `stopper_program` is built.
    #[test]
    fn the_terminal_stops_with_the_program_it_runs_as() {
        let program = std::env::current_exe().expect("the test's own program");
        if crate::start_daemon::tool_beside(&program).is_some() {
            // Nothing of the release sits beside a test binary, and a test
            // must not stop the daemon of the machine it runs on.
            return;
        }
        let actions = TuiActions::new(Lang::English);
        let answered = actions.stop_daemon();
        assert_eq!(
            answered,
            crate::gui::stop_the_daemon(&program, Lang::English),
            "the terminal asks the window's stop, with the program it runs as"
        );
        assert_ne!(
            answered,
            Err(String::from("the terminal cannot stop the daemon here")),
            "and it is not the trait's default refusal"
        );
    }
}
