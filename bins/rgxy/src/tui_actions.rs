// SPDX-License-Identifier: AGPL-3.0-only

//! `rgy_search_ui::Runner` implementation for `rgxy --tui`.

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

/// The `searchctl` binary `/rgy` runs: beside this program, else on `PATH` (A4).
fn rgy_program() -> PathBuf {
    let name = if cfg!(windows) {
        "searchctl.exe"
    } else {
        "searchctl"
    };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let beside = dir.join(name);
        if beside.is_file() {
            return beside;
        }
    }
    PathBuf::from("searchctl")
}

/// The terminal's machine, in the language the launcher speaks.
pub struct TuiActions {
    lang: Lang,
    held: RefCell<Overrides>,
    writer: RefCell<Option<Writer>>,
    pending: RefCell<Option<String>>,
    /// Result channel from background daemon registration.
    #[cfg(any(
        windows,
        target_os = "linux",
        target_os = "freebsd",
        target_os = "macos"
    ))]
    daemon: RefCell<Option<std::sync::mpsc::Receiver<String>>>,
    cached_custom_themes: RefCell<CachedThemes>,
    cached_recents: RefCell<Option<(std::time::Instant, Vec<String>)>>,
    cached_light: RefCell<Option<(std::time::Instant, bool)>>,
}

impl TuiActions {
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
        // Flush history writes now that the alt screen is down.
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

/// Single-worker ordered writer for query history.
struct Writer {
    queue: Sender<Queries>,
    thread: JoinHandle<Option<String>>,
}

impl Writer {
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

    fn save(&self, queries: &Queries) -> Result<(), String> {
        self.queue
            .send(queries.clone())
            .map_err(|_| String::from("the writer is gone"))
    }

    fn finish(self) -> Option<String> {
        // Drop sender to close the channel, then join to flush.
        drop(self.queue);
        self.thread.join().ok().flatten()
    }
}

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
        // Report broken settings.json/settings.tsv on stderr instead of dropping overrides silently.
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
        // Loaded before alt screen so read errors go to stderr; missing file is empty history.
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
        // Write off-thread so a slow lock never freezes the TUI; errors print on drop.
        let Some(path) = crate::queries::store_path() else {
            return Err(self.refuse("the query history has no path"));
        };
        let mut slot = self.writer.borrow_mut();
        let writer = slot.get_or_insert_with(|| Writer::new(path.clone()));
        writer.save(queries).map_err(|reason| self.refuse(&reason))
    }

    /// Starts the daemon off-thread via [`crate::start_daemon`]; result arrives via [`Runner::daemon_news`].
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

    /// Fallback on platforms without daemon registration support.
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

    /// Runs the `rgy` command line for the `/rgy` command (A4).
    fn run_rgy(&self, args: &[String]) -> Result<String, String> {
        let program = rgy_program();
        let mut command = std::process::Command::new(&program);
        command.args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let output = command
            .output()
            .map_err(|e| format!("{}: {e}", program.display()))?;
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.trim().is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&stderr);
        }
        if !output.status.success() && text.trim().is_empty() {
            return Err(format!(
                "{} exited with {}",
                program.display(),
                output.status.code().unwrap_or(-1)
            ));
        }
        Ok(text)
    }

    /// Loads starred paths from [`crate::stars::store_path`]; missing file is empty.
    fn stars(&self) -> Stars {
        self.stars_at(crate::stars::store_path().as_deref())
    }

    /// Writes starred paths; returns raw store error for caller formatting.
    fn save_stars(&self, stars: &Stars) -> Result<(), String> {
        self.save_stars_at(crate::stars::store_path().as_deref(), stars)
    }

    /// Stops the daemon via [`crate::gui::stop_the_daemon`] using the sibling helper binary.
    #[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
    fn stop_daemon(&self) -> Result<String, String> {
        let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rgxy"));
        self.stop_daemon_with(&program)
    }

    fn index_blob(&self) -> Option<PathBuf> {
        let root = crate::local::default_root()?;
        let local_blob = rgy_name_core::persist::default_index_path(&root);
        Some(crate::index_info::readable_blob(&local_blob))
    }

    fn index_is_service(&self) -> bool {
        let Some(root) = crate::local::default_root() else {
            return false;
        };
        let local_blob = rgy_name_core::persist::default_index_path(&root);
        crate::index_info::readable_blob_with_origin(&local_blob).1
            == crate::index_info::IndexOrigin::Service
    }

    /// Delete only the per-user writable local cache (`%LOCALAPPDATA%\rgy` / `$XDG_CACHE_HOME/rgy`), never the `LocalSystem`-owned Windows service index in
    fn delete_index(&self) -> Result<rgy_search_ui::Deleted, String> {
        let Some(root) = crate::local::default_root() else {
            return Ok(rgy_search_ui::Deleted::Nothing);
        };
        let local_blob = rgy_name_core::persist::default_index_path(&root);
        let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rgxy"));
        crate::index_info::delete_releasing(
            || {
                #[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
                {
                    crate::gui::stop_index_readers(&program, self.lang).map(|_| ())
                }
                #[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
                {
                    let _ = &program;
                    Ok(())
                }
            },
            &local_blob,
        )
    }

    fn orphan_cache_summary(&self) -> Option<(usize, String)> {
        let root = crate::local::default_root()?;
        let local_blob = rgy_name_core::persist::default_index_path(&root);
        let (count, bytes) = crate::index_info::orphan_caches(&local_blob);
        Some((count, rgy_launcher::settings::size_text(bytes)))
    }

    fn clean_cache(&self) -> Result<(usize, usize, u64), String> {
        let Some(root) = crate::local::default_root() else {
            return Ok((0, 0, 0));
        };
        let local_blob = rgy_name_core::persist::default_index_path(&root);
        let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rgxy"));
        let report = crate::index_info::clean_orphans_releasing(
            || {
                #[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
                {
                    crate::gui::stop_index_readers(&program, self.lang).map(|_| ())
                }
                #[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
                {
                    let _ = &program;
                    Ok(())
                }
            },
            &local_blob,
            false,
        )?;
        Ok((report.indexes, report.files, report.bytes))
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
    /// Records `reason` to print on drop and returns it.
    fn refuse(&self, reason: &str) -> String {
        *self.pending.borrow_mut() = Some(reason.to_string());
        reason.to_string()
    }

    /// Loads stars from `path` (missing file is empty; read errors print to stderr).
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

    /// Writes the full star set to `path`.
    fn save_stars_at(&self, path: Option<&Path>, stars: &Stars) -> Result<(), String> {
        let Some(path) = path else {
            return Err(String::from("the star store has no path"));
        };
        crate::stars::save(path, stars).map_err(|err| err.to_string())
    }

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

#[cfg(windows)]
fn copy_path(path: &str, lang: Lang) -> Result<&'static str, String> {
    // `OpenClipboard(null)` works without a window on Windows.
    crate::platform::backend::actions::copy_path(path, lang)?;
    Ok(rgy_launcher::text::Text::for_lang(lang).notice_copied)
}

#[cfg(not(windows))]
fn copy_path(path: &str, lang: Lang) -> Result<&'static str, String> {
    // OSC 52 writes to the terminal clipboard, which the terminal may ignore.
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
    // Unix paste arrives via bracketed paste in `term.rs`; no portable OSC 52 read.
    None
}

/// OSC 52 clipboard writer and fallback opener.
#[cfg(not(windows))]
mod portable {
    use std::io::Write;

    /// Sends `text` via OSC 52 to `/dev/tty` (avoiding stdout alt-screen corruption).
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

    #[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
    pub fn opener() -> &'static str {
        if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        }
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
    pub fn parent_of(path: &str) -> &str {
        match path.rfind(['/', '\\']) {
            Some(0) => &path[..1],
            Some(at) => &path[..at],
            None => ".",
        }
    }

    /// Spawns detached with stdio nulled and reaps on a thread to avoid zombies.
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

#[cfg(test)]
mod writer_tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rgy-tui-queries-{name}-{}", std::process::id()))
    }

    #[test]
    fn the_writer_writes_the_queries_it_is_given() {
        let dir = scratch("writer");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the directory");
        let dir = crate::Temp(dir);
        let path = dir.join("queries.tsv");

        let mut queries = Queries::new();
        queries.record("invoice");
        let writer = Writer::new(path.clone());
        writer.save(&queries).expect("the write is queued");
        assert_eq!(writer.finish(), None, "the write did not fail");

        let written = crate::queries::load(&path).expect("the store is read");
        assert_eq!(written.entries(), ["invoice"], "the query is on the disk");
    }

    #[test]
    fn a_write_that_cannot_be_made_is_said() {
        let dir = scratch("writer-failed");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the directory");
        let dir = crate::Temp(dir);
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

#[cfg(test)]
mod stars_tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rgy-tui-stars-{name}-{}", std::process::id()))
    }

    #[test]
    fn the_terminal_reads_the_stars_the_store_holds() {
        let dir = scratch("read");
        let _ = std::fs::remove_dir_all(&dir);
        let dir = crate::Temp(dir);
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
    }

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

    #[test]
    fn a_store_that_cannot_be_read_is_said_and_the_stars_are_empty() {
        let dir = scratch("unreadable");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        let dir = crate::Temp(dir);
        let path = dir.join("stars.tsv");
        std::fs::create_dir_all(&path).expect("the folder is where the store should be");

        let actions = TuiActions::new(Lang::English);
        assert!(
            actions.stars_at(Some(&path)).is_empty(),
            "the stars are gone for this run"
        );
    }

    #[test]
    fn what_the_terminal_writes_the_terminal_reads_back() {
        let dir = scratch("round-trip");
        let _ = std::fs::remove_dir_all(&dir);
        let dir = crate::Temp(dir);
        let path = dir.join("stars.tsv");

        let actions = TuiActions::new(Lang::English);
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
        actions
            .save_stars_at(Some(&path), &stars)
            .expect("the store is written");
        assert_eq!(actions.stars_at(Some(&path)).paths(), ["C:/a/notes.txt"]);

        let mut fewer = Stars::new();
        fewer.add("C:/b/report.pdf");
        actions
            .save_stars_at(Some(&path), &fewer)
            .expect("the store is written again");
        assert_eq!(actions.stars_at(Some(&path)).paths(), ["C:/b/report.pdf"]);
    }

    #[test]
    fn a_write_that_cannot_be_made_is_the_stores_own_word() {
        let dir = scratch("refused");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the directory");
        let dir = crate::Temp(dir);
        let file = dir.join("not-a-directory");
        std::fs::write(&file, b"x").expect("the file");

        let actions = TuiActions::new(Lang::English);
        let mut stars = Stars::new();
        stars.add("C:/a/notes.txt");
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
    }
}

/// Uses a sibling stub tool (`attrib`/`whoami` on Windows, shell scripts on unix).
#[cfg(all(test, any(windows, target_os = "linux", target_os = "freebsd")))]
mod stop_tests {
    use super::*;
    use rgy_launcher::text::Text;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rgy-tui-stop-{name}-{}", std::process::id()))
    }

    fn program_with_a_tool(name: &str, obeys: bool) -> (crate::Temp, PathBuf) {
        let dir = scratch(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        let dir = crate::Temp(dir);
        write_the_tool(&dir, obeys);
        let program = dir.join(if cfg!(windows) { "rgxy.exe" } else { "rgxy" });
        (dir, program)
    }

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

    #[test]
    fn the_stop_answers_what_the_tool_said() {
        let (_dir, program) = program_with_a_tool("obeys", true);
        let actions = TuiActions::new(Lang::English);
        let answered = actions.stop_daemon_with(&program).expect("the tool obeyed");

        // Hardcode `["stop", "--all"]` to catch drift from the GUI arguments.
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

    /// On a host with no elevator a refusal is the tool's own sentence, and it
    /// names no Windows command: `sc stop` used to be appended here, to a
    /// Linux or a macOS user, and this test held that as the rule.
    #[cfg(not(windows))]
    #[test]
    fn a_stop_the_tool_refuses_is_what_the_tool_said() {
        let (_dir, program) = program_with_a_tool("refuses", false);
        let actions = TuiActions::new(Lang::English);
        let reason = actions
            .stop_daemon_with(&program)
            .expect_err("the tool refused");
        assert_eq!(
            reason, "access denied",
            "the tool's sentence, and nothing else"
        );
    }

    #[test]
    fn the_terminal_stops_with_the_program_it_runs_as() {
        let program = std::env::current_exe().expect("the test's own program");
        if crate::start_daemon::tool_beside(&program).is_some() {
            // Avoid stopping a real daemon if a tool sits beside the test binary.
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
