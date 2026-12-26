// SPDX-License-Identifier: AGPL-3.0-only

//! Platform actions (open, reveal, terminal, clipboard) for X11 and Wayland.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_ulong, c_void};

use rgy_launcher::text::{Lang, Text};

use crate::hotkey::Spin;
use crate::{runtime, x};

static CLIPBOARD: Spin<Vec<u8>> = Spin::new(Vec::new());

/// Clipboard read result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clipboard {
    Text(String),
    NotText,
    Busy,
}

/// Open a path with the desktop's default handler (`xdg-open`).
pub fn open(path: &str, lang: Lang) -> Result<(), String> {
    match spawn(&["xdg-open", path]) {
        Ok(()) => Ok(()),
        Err(reason) => Err(could_not_open(path, &reason, lang)),
    }
}

/// Command line to open the containing folder (`xdg-open` has no portable `/select`).
pub fn reveal_args<'a>(path: &'a str, parent: &'a str) -> Vec<&'a str> {
    let _ = path;
    alloc::vec!["xdg-open", parent]
}

/// Open the folder that holds `path`.
pub fn reveal(path: &str, lang: Lang) -> Result<(), String> {
    let parent = parent_of(path);
    let args = reveal_args(path, parent);
    match spawn(&args) {
        Ok(()) => Ok(()),
        Err(reason) => Err(could_not_open(path, &reason, lang)),
    }
}

/// Ordered list of terminal emulator candidates to try when launching a shell.
fn terminal_candidates(env_terminal: Option<&str>) -> Vec<&str> {
    const DEFAULTS: &[&str] = &[
        "x-terminal-emulator",
        "alacritty",
        "kitty",
        "wezterm",
        "foot",
        "ghostty",
        "gnome-terminal",
        "konsole",
        "xfce4-terminal",
        "xterm",
    ];
    let mut list = Vec::with_capacity(DEFAULTS.len() + 1);
    if let Some(term) = env_terminal.map(str::trim).filter(|s| !s.is_empty()) {
        list.push(term);
    }
    for &fallback in DEFAULTS {
        if !list.contains(&fallback) {
            list.push(fallback);
        }
    }
    list
}

/// How a terminal emulator is told which folder to open in.
///
/// A terminal started with no word about the folder opens where its
/// process happens to be standing. For a terminal that becomes that
/// process, the folder is where it stands; for one that asks a server of
/// its own for the window, the folder is wherever that server stands. So
/// the folder is said out loud, in each terminal's own words — the ones
/// its own manual prints. MEASURED on the CachyOS box on 2026-12-25, out
/// of each terminal's own `--help`: alacritty `--working-directory <dir>`,
/// kitty `--directory=<dir>` and cosmic-term `--working-directory <dir>`.
/// The rest are read from the manuals the projects publish — foot(1),
/// gnome-terminal(1), xfce4-terminal(1) and ghostty(1) on Arch's manual
/// pages, wezterm's `default_cwd`, and Konsole's handbook — and none of
/// those terminals has run here. A terminal the table does not know is
/// started the way every one of them was before, in the folder itself.
fn in_folder_arguments(program: &str, folder: &str) -> Vec<String> {
    let name = program.rsplit('/').next().unwrap_or(program);
    let folder = folder.to_string();
    match name {
        "alacritty" | "cosmic-term" => {
            alloc::vec!["--working-directory".to_string(), folder]
        }
        "kitty" => alloc::vec![format!("--directory={folder}")],
        "konsole" => alloc::vec!["--workdir".to_string(), folder],
        "wezterm" => alloc::vec!["start".to_string(), "--cwd".to_string(), folder],
        "foot" | "gnome-terminal" | "xfce4-terminal" | "ghostty" => {
            alloc::vec![format!("--working-directory={folder}")]
        }
        _ => Vec::new(),
    }
}

/// Open a terminal emulator in `path` (if it is a directory) or its parent folder.
pub fn open_terminal(path: &str, lang: Lang) -> Result<(), String> {
    let terminal = unsafe {
        let ptr = x::getenv(c"TERMINAL".as_ptr());
        if ptr.is_null() {
            None
        } else {
            let len = x::strlen(ptr);
            let slice = core::slice::from_raw_parts(ptr.cast::<u8>(), len);
            core::str::from_utf8(slice).ok().map(String::from)
        }
    };
    open_terminal_with(path, terminal.as_deref(), lang)
}

/// [`open_terminal`] with the `$TERMINAL` the caller has read: a test has
/// no environment of its own to set it in.
fn open_terminal_with(path: &str, terminal: Option<&str>, lang: Lang) -> Result<(), String> {
    let folder = rgy_launcher::actions::Action::folder_of(path);
    let mut to_run: Option<ToRun> = None;
    for program in terminal_candidates(terminal) {
        let in_folder = in_folder_arguments(program, folder);
        let mut words: Vec<&str> = vec![program];
        words.extend(in_folder.iter().map(String::as_str));
        match to_run.as_mut() {
            None => to_run = Some(ToRun::new(&words)?),
            Some(run) => run.or_else(&words),
        }
    }
    let Some(mut to_run) = to_run else {
        return Err(could_not_open(path, "there is no terminal to open", lang));
    };
    to_run.in_folder(folder);
    to_run.with_the_activation_token();
    to_run
        .run()
        .map_err(|reason| could_not_open(path, &reason, lang))
}

/// Containing directory of `path` (supports both `/` and `\` separators).
pub fn parent_of(path: &str) -> &str {
    match path.rfind(['/', '\\']) {
        None => ".",
        Some(0) => &path[..1],
        Some(at) => &path[..at],
    }
}

/// Localized open-failure message (uses `split` so literal `{}` in `path` stays intact).
pub fn could_not_open(path: &str, reason: &str, lang: Lang) -> String {
    let mut parts = Text::for_lang(lang).could_not_open.split("{}");
    let head = parts.next().unwrap_or_default();
    let middle = parts.next().unwrap_or_default();
    let tail = parts.next().unwrap_or_default();
    format!("{head}{path}{middle}{reason}{tail}")
}

/// One command line to try, and where its program may be.
struct Attempt {
    /// The words, the program first, each ended by a NUL.
    words: Vec<Vec<u8>>,
    /// Every place the program may be, each a path ended by a NUL.
    places: Vec<Vec<u8>>,
}

/// Everything a child needs, made before the fork.
///
/// Between a `fork` and an `exec` the child of a program with threads may
/// call only what POSIX promises is safe there, and the launcher has
/// threads. Nothing is *made* in the child any more: the words, the
/// places to look for the program, the environment and the folder are the
/// parent's work, and the child only makes its own session, changes
/// directory, calls `execve` and leaves. The environment used to be
/// changed in the child, by `setenv` — a call that takes a lock in some
/// libc's, and a lock another thread was holding when the fork came is a
/// lock the child waits for forever, silently, as a grandchild nobody is
/// waiting for.
struct ToRun {
    attempts: Vec<Attempt>,
    environment: Vec<Vec<u8>>,
    folder: Option<Vec<u8>>,
}

/// The bytes of `text`, ended by a NUL.
fn ended(text: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() + 1);
    bytes.extend_from_slice(text);
    bytes.push(0);
    bytes
}

/// The launcher's environment, copied: the child gets one of its own.
fn the_environment() -> Vec<Vec<u8>> {
    let mut environment = Vec::new();
    // SAFETY: read once, on this thread, before any fork. `environ` is an
    // array of pointers to NUL-ended strings, ended by a null pointer,
    // and no thread of the launcher changes it while it is being copied.
    unsafe {
        let mut entry = core::ptr::read(core::ptr::addr_of!(x::environ));
        while !(*entry).is_null() {
            let text = *entry;
            let bytes = x::strlen(text);
            let text = core::slice::from_raw_parts(text.cast::<u8>(), bytes);
            environment.push(ended(text));
            entry = entry.add(1);
        }
    }
    environment
}

/// What an environment has for `name`, if it has it.
fn variable<'a>(environment: &'a [Vec<u8>], name: &str) -> Option<&'a [u8]> {
    let prefix = format!("{name}=");
    environment
        .iter()
        .filter_map(|entry| entry.strip_prefix(prefix.as_bytes()))
        .find_map(|value| value.strip_suffix(&[0]))
}

/// Where a program's name is looked for: the name itself when it is a
/// path, and otherwise every folder of the `PATH`. It is `execvp`'s own
/// walk, made here because the child no longer calls `execvp` — and an
/// empty folder of the `PATH` is the folder the child stands in, as
/// POSIX says it is. With no `PATH` at all there are the two folders
/// every Unix keeps its programs in.
fn where_to_look(program: &str, environment: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let name = program.as_bytes();
    if name.contains(&b'/') {
        return alloc::vec![ended(name)];
    }
    let path = variable(environment, "PATH").unwrap_or(b"/bin:/usr/bin");
    path.split(|byte| *byte == b':')
        .map(|folder| {
            let mut place = Vec::with_capacity(folder.len() + name.len() + 2);
            if folder.is_empty() {
                place.push(b'.');
            } else {
                place.extend_from_slice(folder);
            }
            place.push(b'/');
            place.extend_from_slice(name);
            place.push(0);
            place
        })
        .collect()
}

/// Whether a program is there to be run. Asked before the fork, so that
/// a program that is nowhere is said to be nowhere: a child that cannot
/// find its program leaves with 127, and nobody is told.
fn runnable(place: &[u8]) -> bool {
    // SAFETY: `place` is a path ended by a NUL, for as long as the call.
    unsafe { x::access(place.as_ptr().cast(), x::X_OK) == 0 }
}

impl ToRun {
    /// A run of `words`, the program first.
    fn new(words: &[&str]) -> Result<ToRun, String> {
        if words.is_empty() {
            return Err("there is nothing to run".to_string());
        }
        let mut to_run = ToRun {
            attempts: Vec::new(),
            environment: the_environment(),
            folder: None,
        };
        to_run.or_else(words);
        Ok(to_run)
    }

    /// Another command line, tried when the ones before it were nowhere.
    fn or_else(&mut self, words: &[&str]) {
        let environment = &self.environment;
        let program = words.first().copied().unwrap_or_default();
        self.attempts.push(Attempt {
            words: words.iter().map(|word| ended(word.as_bytes())).collect(),
            places: where_to_look(program, environment),
        });
    }

    /// Give the child a variable of its own, in place of the launcher's.
    fn with_variable(&mut self, name: &str, value: &str) {
        let prefix = format!("{name}=");
        self.environment
            .retain(|entry| !entry.starts_with(prefix.as_bytes()));
        self.environment
            .push(ended(format!("{name}={value}").as_bytes()));
    }

    /// The Wayland activation token of the last click, if one was taken.
    fn with_the_activation_token(&mut self) {
        let Some(token) = runtime::take_wayland_activation_token() else {
            return;
        };
        // The token is kept as a C string, and it was valid text when it
        // was taken: its last byte is the NUL that was put there.
        let text =
            core::str::from_utf8(&token[..token.len().saturating_sub(1)]).unwrap_or_default();
        self.with_variable("XDG_ACTIVATION_TOKEN", text);
    }

    /// The folder the child works in.
    fn in_folder(&mut self, folder: &str) {
        self.folder = Some(ended(folder.as_bytes()));
    }

    /// Whether none of the attempts has a program to run.
    fn nowhere(&self) -> bool {
        self.attempts
            .iter()
            .all(|attempt| !attempt.places.iter().any(|place| runnable(place)))
    }

    /// Start the run detached: a fork inside a fork, so the launcher
    /// accumulates no children to wait for.
    fn run(self) -> Result<(), String> {
        if self.nowhere() {
            let named: Vec<&str> = self
                .attempts
                .iter()
                .filter_map(|attempt| attempt.words.first())
                .map(|program| {
                    core::str::from_utf8(&program[..program.len() - 1]).unwrap_or_default()
                })
                .collect();
            return Err(format!("there is no {} on this machine", named.join(", ")));
        }
        let mut lists = Vec::with_capacity(self.attempts.len());
        for attempt in &self.attempts {
            let mut argv: Vec<*const c_char> = attempt
                .words
                .iter()
                .map(|word| word.as_ptr().cast())
                .collect();
            argv.push(core::ptr::null());
            let places: Vec<*const c_char> = attempt
                .places
                .iter()
                .map(|place| place.as_ptr().cast())
                .collect();
            lists.push((argv, places));
        }
        let mut envp: Vec<*const c_char> = self
            .environment
            .iter()
            .map(|entry| entry.as_ptr().cast())
            .collect();
        envp.push(core::ptr::null());
        let folder = self
            .folder
            .as_ref()
            .map_or(core::ptr::null::<c_char>(), |folder| folder.as_ptr().cast());
        // SAFETY: every list and every byte it points to was made before
        // the forks and lives until after the `waitpid`. The children call
        // nothing but `fork`, `setsid`, `chdir`, `execve` and `_exit`.
        unsafe {
            let middle = x::fork();
            if middle < 0 {
                return Err("fork failed".to_string());
            }
            if middle == 0 {
                if x::fork() == 0 {
                    x::setsid();
                    if !folder.is_null() {
                        x::chdir(folder);
                    }
                    for (argv, places) in &lists {
                        for place in places {
                            x::execve(*place, argv.as_ptr(), envp.as_ptr());
                        }
                    }
                    x::_exit(127);
                }
                x::_exit(0);
            }
            let mut status: c_int = 0;
            x::waitpid(middle, &mut status, 0);
        }
        Ok(())
    }
}

/// Run `argv` detached, and say when its program is nowhere.
fn spawn(argv: &[&str]) -> Result<(), String> {
    let mut to_run = ToRun::new(argv)?;
    to_run.with_the_activation_token();
    to_run.run()
}

pub(crate) fn clipboard_bytes() -> Vec<u8> {
    CLIPBOARD.lock().get().clone()
}

/// Copy `path` to the `CLIPBOARD` selection (Wayland data-source or X11 selection).
pub fn copy_path(path: &str, lang: Lang) -> Result<(), String> {
    if runtime::is_wayland_active() {
        *CLIPBOARD.lock().get() = path.as_bytes().to_vec();
        runtime::mark_wayland_copy_pending();
        let _ = runtime::wake();
        return Ok(());
    }
    let display = runtime::display();
    if display.is_null() {
        return Err(Text::for_lang(lang).clipboard_is_busy.to_string());
    }
    *CLIPBOARD.lock().get() = path.as_bytes().to_vec();
    let selection = intern(display, b"CLIPBOARD\0");
    intern(display, b"UTF8_STRING\0");
    let owner = runtime::window();
    unsafe {
        x::XSetSelectionOwner(display, selection, owner, x::CurrentTime);
        x::XFlush(display);
        if x::XGetSelectionOwner(display, selection) != owner {
            return Err(Text::for_lang(lang).clipboard_is_busy.to_string());
        }
    }
    Ok(())
}

/// Copy arbitrary UTF-8 text to the clipboard.
pub fn copy_text(text: &str, lang: Lang) -> Result<(), String> {
    copy_path(text, lang)
}

/// Build an X11 `SelectionNotify` event matching Xlib's `XSelectionEvent` layout.
pub(crate) fn selection_notify_event(
    requestor: u64,
    selection: u64,
    target: u64,
    property: u64,
    time: u64,
) -> x::XEvent {
    let mut ev = x::XEvent::default();
    ev.data[0] = x::SelectionNotify as c_ulong;
    ev.data[1] = 0;
    ev.data[2] = 1;
    ev.data[3] = runtime::display() as usize as c_ulong;
    ev.data[4] = requestor;
    ev.data[5] = selection;
    ev.data[6] = target;
    ev.data[7] = property;
    ev.data[8] = time;
    ev.data[9] = time;
    ev
}

/// Answer one X11 `SelectionRequest` for the `CLIPBOARD` selection we own.
pub(crate) fn serve_selection_request(ev: &x::XEvent) {
    let display = runtime::display();
    if display.is_null() {
        return;
    }
    let selection = intern(display, b"CLIPBOARD\0");
    let targets = intern(display, b"TARGETS\0");
    let utf8 = intern(display, b"UTF8_STRING\0");
    let text = intern(display, b"TEXT\0");

    let requestor = x::ev_selection_requestor(ev);
    let asked = x::ev_selection_selection(ev);
    let target = x::ev_selection_target(ev);
    let requested_property = x::ev_selection_property(ev);
    let time = x::ev_selection_time(ev);
    let property = if requested_property != 0 {
        requested_property
    } else {
        target
    };

    let owned = unsafe { x::XGetSelectionOwner(display, selection) } == runtime::window();
    let mut notice = selection_notify_event(requestor, asked, target, property, time);

    if owned && target == targets {
        let offered: [x::Atom; 4] = [targets, utf8, x::XA_STRING, text];
        unsafe {
            x::XChangeProperty(
                display,
                requestor,
                property,
                x::XA_ATOM,
                32,
                x::PropModeReplace,
                offered.as_ptr().cast::<u8>(),
                offered.len() as c_int,
            );
        }
        notice.data[7] = property;
    } else if owned && (target == utf8 || target == x::XA_STRING || target == text) {
        let bytes = CLIPBOARD.lock().get().clone();
        unsafe {
            x::XChangeProperty(
                display,
                requestor,
                property,
                target,
                8,
                x::PropModeReplace,
                bytes.as_ptr(),
                bytes.len() as c_int,
            );
        }
        notice.data[7] = property;
    } else {
        notice.data[7] = 0;
    }

    unsafe {
        x::XSendEvent(display, requestor, 0, 0, &mut notice);
        x::XFlush(display);
    }
}

/// Read UTF-8 text from the clipboard (Wayland native/fallback or X11 `CLIPBOARD`).
pub fn paste_text() -> Clipboard {
    if runtime::is_wayland_active() {
        return wayland_paste_text();
    }
    let display = runtime::display();
    if display.is_null() {
        return Clipboard::Busy;
    }
    let selection = intern(display, b"CLIPBOARD\0");
    let utf8 = intern(display, b"UTF8_STRING\0");
    let clip_prop = intern(display, b"_RGY_CLIP\0");
    let win = runtime::window();

    let owner = unsafe { x::XGetSelectionOwner(display, selection) };
    if owner == 0 {
        return Clipboard::Busy;
    }
    if owner == win {
        let bytes = CLIPBOARD.lock().get().clone();
        return Clipboard::Text(String::from_utf8_lossy(&bytes).into_owned());
    }
    match request_selection_target(display, win, selection, utf8, clip_prop) {
        Some(clip) => clip,
        None => request_selection_target(display, win, selection, x::XA_STRING, clip_prop)
            .unwrap_or(Clipboard::NotText),
    }
}

fn request_selection_target(
    display: *mut c_void,
    win: u64,
    selection: u64,
    target: u64,
    clip_prop: u64,
) -> Option<Clipboard> {
    unsafe {
        x::XDeleteProperty(display, win, clip_prop);
        x::XConvertSelection(display, selection, target, clip_prop, win, x::CurrentTime);
        x::XFlush(display);
    }

    let fd = unsafe { x::XConnectionNumber(display) };
    let start = x::monotonic_ms();
    let deadline = start.saturating_add(400);
    loop {
        let mut req = x::XEvent::default();
        while unsafe { x::XCheckTypedWindowEvent(display, win, x::SelectionRequest, &mut req) } != 0
        {
            serve_selection_request(&req);
        }
        let mut notify = x::XEvent::default();
        while unsafe { x::XCheckTypedWindowEvent(display, win, x::SelectionNotify, &mut notify) }
            != 0
        {
            let prop = x::ev_notify_property(&notify);
            if prop == clip_prop {
                return Some(read_property(display, win, clip_prop));
            }
            if prop == 0 {
                return None;
            }
        }
        let now = x::monotonic_ms();
        if now >= deadline {
            return None;
        }
        if unsafe { x::XPending(display) } > 0 {
            continue;
        }
        let remaining = (deadline - now).min(50) as c_int;
        let mut pfd = x::pollfd {
            fd,
            events: x::POLLIN,
            revents: 0,
        };
        let _ = unsafe { x::poll(&mut pfd, 1, remaining) };
    }
}

/// Reads the Wayland clipboard from the native `wl_data_offer` cache first,
/// falling back to `wl-paste --no-newline` and then our in-process buffer.
fn wayland_paste_text() -> Clipboard {
    if let Some(bytes) = runtime::take_wayland_paste_cache() {
        return if bytes.is_empty() {
            Clipboard::NotText
        } else {
            Clipboard::Text(String::from_utf8_lossy(&bytes).into_owned())
        };
    }
    let mut fds = [0 as c_int; 2];
    if unsafe { x::pipe2(fds.as_mut_ptr(), x::O_CLOEXEC) } != 0 {
        let bytes = CLIPBOARD.lock().get().clone();
        return if bytes.is_empty() {
            Clipboard::Busy
        } else {
            Clipboard::Text(String::from_utf8_lossy(&bytes).into_owned())
        };
    }
    let pid = unsafe { x::fork() };
    if pid < 0 {
        unsafe {
            x::close(fds[0]);
            x::close(fds[1]);
        }
        return Clipboard::Busy;
    }
    if pid == 0 {
        unsafe {
            x::close(fds[0]);
            if fds[1] != 1 {
                let _ = dup2(fds[1], 1);
                x::close(fds[1]);
            }
            let devnull = x::open(c"/dev/null".as_ptr(), x::O_RDWR);
            if devnull >= 0 {
                let _ = dup2(devnull, 0);
                let _ = dup2(devnull, 2);
                if devnull > 2 {
                    x::close(devnull);
                }
            }
            let argv = [
                c"wl-paste".as_ptr(),
                c"--no-newline".as_ptr(),
                core::ptr::null(),
            ];
            x::execvp(argv[0], argv.as_ptr());
            x::_exit(127);
        }
    }
    unsafe { x::close(fds[1]) };
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    let deadline = x::monotonic_ms().saturating_add(400);
    let mut timed_out = false;
    loop {
        let now = x::monotonic_ms();
        if now >= deadline {
            timed_out = true;
            break;
        }
        let mut pfd = x::pollfd {
            fd: fds[0],
            events: x::POLLIN,
            revents: 0,
        };
        let ready = unsafe { x::poll(&mut pfd, 1, (deadline - now).min(50) as c_int) };
        if ready <= 0 {
            continue;
        }
        let n = unsafe { x::read(fds[0], buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
        if n <= 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
        if out.len() >= 1024 * 1024 {
            break;
        }
    }
    unsafe { x::close(fds[0]) };
    if timed_out {
        unsafe {
            let _ = kill(pid, 9);
        }
    }
    let mut status: c_int = 0;
    let _ = unsafe { x::waitpid(pid, &mut status, 0) };
    let exit_ok = !timed_out && (status & 0x7f) == 0 && ((status >> 8) & 0xff) == 0;
    if exit_ok && !out.is_empty() {
        return Clipboard::Text(String::from_utf8_lossy(&out).into_owned());
    }
    if !exit_ok {
        let bytes = CLIPBOARD.lock().get().clone();
        if !bytes.is_empty() {
            return Clipboard::Text(String::from_utf8_lossy(&bytes).into_owned());
        }
        return Clipboard::Busy;
    }
    Clipboard::NotText
}

/// Fallback clipboard writer for Wayland when no seat serial has been observed yet
/// (for example, copying via the SNI tray menu before the surface ever received focus).
///
/// Two rules hold it: the window's thread waits for nobody — a fork
/// inside a fork, as `ToRun::run()` does — and the writer offers its
/// bytes for a bounded time only, so a reader that never reads gets
/// nothing. Measured on Linux on 2026-12-26 against the shape it replaces:
/// 17 bytes came back in 0.7 ms, and 256 KiB never came back when `wl-copy`
/// did not read its stdin — a pipe holds 64 KiB, and past that the writer
/// waited for the reader while the window's thread waited for the writer.
pub(crate) fn wayland_copy_fallback(bytes: &[u8]) {
    copy_through("wl-copy", bytes, WRITER_PATIENCE_MS);
}

/// How long the writer offers its bytes to a reader before it gives up.
const WRITER_PATIENCE_MS: u64 = 5000;

/// `program` is given the bytes on its standard input, by a writer that is nobody's child to wait for.
///
/// The launcher forks a middle child and waits only for it; the middle
/// forks the writer and leaves at once, so the writer and the reader
/// behind the pipe are no children of the launcher's. The writer's end
/// of the pipe is non-blocking, so a write returns as soon as the pipe
/// is full, with what it took; the writer offers what is left, asking
/// `poll` before each write whether the pipe takes more, and when the
/// deadline passes it closes the pipe and leaves: a reader that reads
/// nothing gets nothing.
fn copy_through(program: &str, bytes: &[u8], patience_ms: u64) {
    // Everything the children need is made here, before the first fork.
    let environment = the_environment();
    let looked = where_to_look(program, &environment);
    let name = ended(program.as_bytes());
    let mut argv: Vec<*const c_char> = alloc::vec![name.as_ptr().cast::<c_char>()];
    argv.push(core::ptr::null());
    let places: Vec<*const c_char> = looked.iter().map(|place| place.as_ptr().cast()).collect();
    let mut envp: Vec<*const c_char> = environment
        .iter()
        .map(|entry| entry.as_ptr().cast())
        .collect();
    envp.push(core::ptr::null());
    let deadline = x::monotonic_ms().saturating_add(patience_ms);
    // SAFETY: every list and every byte it points to was made before the
    // forks and lives until after the `waitpid` — the word, the places,
    // the environment, and the bytes themselves, which are the caller's
    // for as long as the call lasts. The children call nothing but
    // `fork`, `pipe2`, `fcntl`, `close`, `dup2`, `open`, `poll`, `write`,
    // `setsid`, `execve`, `_exit` and the monotonic clock, and POSIX
    // promises all of them safe between a fork and an exec.
    unsafe {
        let middle = x::fork();
        if middle < 0 {
            return;
        }
        if middle == 0 {
            let writer = x::fork();
            if writer == 0 {
                let mut fds = [0 as c_int; 2];
                if x::pipe2(fds.as_mut_ptr(), x::O_CLOEXEC) != 0 {
                    x::_exit(1);
                }
                // Write end non-blocking: a write returns when the pipe fills, with what it took,
                // so the deadline holds however large the bytes are; only this end, because the
                // reader is another program's blocking stdin (EAGAIN would reach it); pipe2's
                // O_NONBLOCK would set both ends — hence fcntl on the one descriptor.
                let flags = x::fcntl(fds[1], x::F_GETFL, 0);
                x::fcntl(fds[1], x::F_SETFL, flags | x::O_NONBLOCK);
                let reader = x::fork();
                if reader == 0 {
                    x::setsid();
                    x::close(fds[1]);
                    if fds[0] != 0 {
                        let _ = dup2(fds[0], 0);
                        x::close(fds[0]);
                    }
                    let devnull = x::open(c"/dev/null".as_ptr(), x::O_RDWR);
                    if devnull >= 0 {
                        let _ = dup2(devnull, 1);
                        let _ = dup2(devnull, 2);
                        if devnull > 2 {
                            x::close(devnull);
                        }
                    }
                    for place in &places {
                        x::execve(*place, argv.as_ptr(), envp.as_ptr());
                    }
                    x::_exit(127);
                }
                x::close(fds[0]);
                if reader > 0 {
                    // A write that returns -1 is EAGAIN (the pipe filled again) or
                    // EPIPE (the reader is gone); both are answered at the top of the
                    // loop — the deadline is re-read there, and the poll before the
                    // next write reports a gone reader by its revents.
                    let mut off = 0usize;
                    while off < bytes.len() {
                        let now = x::monotonic_ms();
                        if now >= deadline {
                            break;
                        }
                        let mut pfd = x::pollfd {
                            fd: fds[1],
                            events: x::POLLOUT,
                            revents: 0,
                        };
                        let ready = x::poll(&mut pfd, 1, (deadline - now).min(50) as c_int);
                        if ready <= 0 {
                            continue;
                        }
                        if pfd.revents & x::POLLOUT == 0 {
                            // The reader is gone; there is nobody to give the bytes to.
                            break;
                        }
                        let n = x::write(
                            fds[1],
                            bytes[off..].as_ptr().cast::<c_void>(),
                            bytes.len() - off,
                        );
                        if n <= 0 {
                            continue;
                        }
                        off += n as usize;
                    }
                }
                x::close(fds[1]);
                x::_exit(0);
            }
            x::_exit(0);
        }
        let mut status: c_int = 0;
        x::waitpid(middle, &mut status, 0);
    }
}

unsafe extern "C" {
    fn dup2(oldfd: c_int, newfd: c_int) -> c_int;
    fn kill(pid: c_int, sig: c_int) -> c_int;
}

/// What an `XGetWindowProperty` answer holds, judged by the type and the
/// format the owner wrote it with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Property {
    /// As many bytes as the items take: the count Xlib answers is a count
    /// of items, and an item is as wide as the format says.
    Bytes(usize),
    /// The first word of a transfer in pieces (`INCR`): how many bytes are
    /// to come — not one of them.
    InPieces,
    /// Nothing this reader takes as text.
    NotText,
}

fn the_property(kind: x::Atom, incr: x::Atom, format: c_int, items: c_ulong) -> Property {
    if items == 0 {
        return Property::NotText;
    }
    if kind == incr {
        return Property::InPieces;
    }
    match format {
        8 => Property::Bytes(items as usize),
        16 => Property::Bytes(items as usize * 2),
        32 => Property::Bytes(items as usize * 4),
        _ => Property::NotText,
    }
}

/// Read the converted property off our window and free Xlib's buffer.
///
/// The answer is read by its format and refused when it is not text. A
/// transfer too large for one property comes as `INCR`: a count of the
/// bytes to come, then the pieces behind property events this window
/// does not ask for. It is refused. The reader used to take the count
/// itself for a byte of text — one character of garbage where the
/// clipboard's content was — because it read `nitems` bytes of whatever
/// had come. Reading the pieces is not done here.
fn read_property(display: *mut c_void, win: u64, prop: u64) -> Clipboard {
    let mut kind: x::Atom = 0;
    let mut format_out: c_int = 0;
    let mut nitems: c_ulong = 0;
    let mut after: c_ulong = 0;
    let mut data: *mut u8 = core::ptr::null_mut();
    // SAFETY: every pointer outlives the call it is handed to, and Xlib's
    // buffer is freed on every path.
    let held = unsafe {
        let taken = x::XGetWindowProperty(
            display,
            win,
            prop,
            0,
            0x1fff_ffff,
            0,
            0,
            &mut kind,
            &mut format_out,
            &mut nitems,
            &mut after,
            &mut data,
        );
        let held = if taken == 0 && !data.is_null() {
            match the_property(kind, intern(display, b"INCR\0"), format_out, nitems) {
                Property::Bytes(len) => Some(core::slice::from_raw_parts(data, len).to_vec()),
                Property::InPieces | Property::NotText => None,
            }
        } else {
            None
        };
        if !data.is_null() {
            x::XFree(data.cast::<c_void>());
        }
        x::XDeleteProperty(display, win, prop);
        held
    };
    match held {
        Some(bytes) if !bytes.is_empty() => {
            Clipboard::Text(String::from_utf8_lossy(&bytes).into_owned())
        }
        _ => Clipboard::NotText,
    }
}

/// Intern a name that carries its own trailing NUL.
fn intern(display: *mut c_void, name: &[u8]) -> x::Atom {
    unsafe { x::XInternAtom(display, name.as_ptr().cast::<c_char>(), 0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_of_strips_the_last_separator() {
        assert_eq!(parent_of("/a/b/c.txt"), "/a/b");
        assert_eq!(parent_of("/c.txt"), "/");
        assert_eq!(parent_of("C:\\a\\b.txt"), "C:\\a");
        assert_eq!(parent_of("report.txt"), ".");
        assert_eq!(parent_of("a/b"), "a");
    }

    #[test]
    fn reveal_args_opens_the_containing_folder() {
        let args = reveal_args("/a/b/c.txt", "/a/b");
        assert_eq!(args, alloc::vec!["xdg-open", "/a/b"]);
        assert!(args.contains(&"/a/b"));
        assert_eq!(args.len(), 2);
    }

    #[test]
    fn could_not_open_fills_the_template_in_both_languages() {
        assert_eq!(
            could_not_open("C:/a.txt", "2", Lang::English),
            "C:/a.txt could not be opened (2)"
        );
        assert_eq!(
            could_not_open("C:/a.txt", "2", Lang::Portuguese),
            "C:/a.txt não pôde ser aberto (2)"
        );
    }

    #[test]
    fn a_path_with_the_mark_keeps_the_sentences_shape() {
        let reason = could_not_open("weird{}name", "why", Lang::English);
        assert_eq!(reason, "weird{}name could not be opened (why)");
    }

    #[test]
    fn terminal_candidates_prefer_env_var_and_deduplicate() {
        let with_custom = terminal_candidates(Some("st"));
        assert_eq!(with_custom[0], "st");
        assert!(with_custom.contains(&"xterm"));

        let deduped = terminal_candidates(Some("alacritty"));
        assert_eq!(deduped[0], "alacritty");
        assert_eq!(deduped.iter().filter(|&&c| c == "alacritty").count(), 1);

        let empty_env = terminal_candidates(Some("   "));
        assert_eq!(empty_env[0], "x-terminal-emulator");
    }

    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// The places a program was looked for, as text.
    fn texts_of(places: &[Vec<u8>]) -> Vec<&str> {
        places
            .iter()
            .map(|place| core::str::from_utf8(&place[..place.len() - 1]).unwrap())
            .collect()
    }

    /// A folder of the test's own, taken away when the test is done with it.
    fn a_folder_of_its_own(test: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rgy-actions-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// A double that stands in for a program: it writes where it stands,
    /// what it was told, one variable it was given and the token — and
    /// the token's line is the last, so its being there says the rest is.
    fn a_double(root: &Path, name: &str) -> (PathBuf, PathBuf) {
        let out = root.join(format!("{name}.out"));
        let out_text = out.to_str().unwrap();
        let script = format!(
            "#!/bin/sh\npwd -P > '{out_text}'\nprintf '%s\\n' \"$@\" >> '{out_text}'\nprintf 'probe=%s\\n' \"$RGY_ACTIONS_PROBE\" >> '{out_text}'\nprintf 'token=%s\\n' \"$XDG_ACTIVATION_TOKEN\" >> '{out_text}'\n"
        );
        let program = root.join(name);
        std::fs::write(&program, script).unwrap();
        let mut permissions = std::fs::metadata(&program).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o755);
        std::fs::set_permissions(&program, permissions).unwrap();
        (program, out)
    }

    /// What the double wrote, once it has written its last line.
    fn what_the_double_wrote(out: &Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let written = std::fs::read_to_string(out).unwrap_or_default();
            if written.contains("token=") {
                return written;
            }
            assert!(
                Instant::now() < deadline,
                "the double never wrote; there is {written:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The child runs what it was given, where it was told, with a
    /// variable of its own and the token of the last click.
    ///
    /// The environment used to be changed in the child, by `setenv`
    /// between the fork and the exec — a call POSIX does not promise the
    /// child of a program with threads may make — and the program was
    /// looked for by `execvp` there as well. Everything is made before
    /// the fork now, and this is the child that comes out of it.
    #[test]
    fn a_child_runs_what_it_was_given_where_it_was_told() {
        let _turn = crate::runtime::tests::the_turn();
        let root = a_folder_of_its_own("child");
        let folder = root.join("a folder with spaces");
        std::fs::create_dir_all(&folder).unwrap();
        let (program, out) = a_double(&root, "stand-in");
        runtime::set_wayland_activation_token("token-42");
        let mut to_run =
            ToRun::new(&[program.to_str().unwrap(), "--first", "a second word"]).unwrap();
        to_run.in_folder(folder.to_str().unwrap());
        to_run.with_variable("RGY_ACTIONS_PROBE", "the first");
        to_run.with_variable("RGY_ACTIONS_PROBE", "the second");
        to_run.with_the_activation_token();
        to_run.run().unwrap();

        let wrote = what_the_double_wrote(&out);
        let standing = std::fs::canonicalize(&folder).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            wrote,
            format!(
                "{}\n--first\na second word\nprobe=the second\ntoken=token-42\n",
                standing.to_str().unwrap()
            ),
            "the child stood in the folder, got its words, and its own variables"
        );
    }

    /// A program that is nowhere is said to be nowhere. It used to be
    /// forked for all the same: the child left with 127, and the action
    /// that asked for it said nothing.
    #[test]
    fn a_program_that_is_nowhere_is_said_so() {
        // `spawn` takes the token on its way, and the turn is the token's.
        let _turn = crate::runtime::tests::the_turn();
        let answer = spawn(&["rgy-a-program-nobody-has"]);
        let reason = answer.expect_err("a program nobody has cannot be run");
        assert!(
            reason.contains("there is no rgy-a-program-nobody-has on this machine"),
            "{reason}"
        );
    }

    /// A name is looked for along the `PATH`, in its order; an empty
    /// folder of the `PATH` is where the child stands; a name with a
    /// slash in it is its own place; and with no `PATH` there are the two
    /// folders every Unix keeps its programs in.
    #[test]
    fn a_name_is_looked_for_along_the_path() {
        let texts = texts_of;
        let with_path: Vec<Vec<u8>> =
            alloc::vec![b"HOME=/h\0".to_vec(), b"PATH=/usr/bin::/opt/bin\0".to_vec(),];
        assert_eq!(
            texts(&where_to_look("prog", &with_path)),
            ["/usr/bin/prog", "./prog", "/opt/bin/prog"]
        );
        assert_eq!(
            texts(&where_to_look("/own/prog", &with_path)),
            ["/own/prog"]
        );
        let without_path: Vec<Vec<u8>> = alloc::vec![b"HOME=/h\0".to_vec()];
        assert_eq!(
            texts(&where_to_look("prog", &without_path)),
            ["/bin/prog", "/usr/bin/prog"]
        );
        assert_eq!(
            variable(&with_path, "PATH"),
            Some(b"/usr/bin::/opt/bin".as_slice())
        );
        assert_eq!(variable(&with_path, "HOME"), Some(b"/h".as_slice()));
        assert_eq!(variable(&with_path, "MISSING"), None);
    }

    /// Every terminal the table knows is told the folder in the words its
    /// own manual prints, by its name wherever it lives; one it does not
    /// know is told nothing, and the folder is where it stands.
    #[test]
    fn a_terminal_is_told_its_folder_in_its_own_words() {
        let words = |program: &str| in_folder_arguments(program, "/home/dana/Downloads").join(" ");
        assert_eq!(
            words("alacritty"),
            "--working-directory /home/dana/Downloads"
        );
        assert_eq!(words("/usr/bin/alacritty"), words("alacritty"));
        assert_eq!(
            words("cosmic-term"),
            "--working-directory /home/dana/Downloads"
        );
        assert_eq!(words("kitty"), "--directory=/home/dana/Downloads");
        assert_eq!(words("wezterm"), "start --cwd /home/dana/Downloads");
        assert_eq!(words("konsole"), "--workdir /home/dana/Downloads");
        for name in ["foot", "gnome-terminal", "xfce4-terminal", "ghostty"] {
            assert_eq!(
                words(name),
                "--working-directory=/home/dana/Downloads",
                "{name}"
            );
        }
        for name in [
            "xterm",
            "x-terminal-emulator",
            "st",
            "a-terminal-nobody-knows",
        ] {
            assert_eq!(words(name), "", "{name}: the folder is where it stands");
        }
    }

    /// "Open a terminal here" starts the terminal in the folder and tells
    /// it the folder too. The terminal used to be started with no word
    /// about the folder at all.
    #[test]
    fn the_terminal_is_started_in_the_folder_and_told_about_it() {
        let _turn = crate::runtime::tests::the_turn();
        let root = a_folder_of_its_own("terminal");
        let folder = root.join("here");
        std::fs::create_dir_all(&folder).unwrap();
        let (program, out) = a_double(&root, "alacritty");
        let file = folder.join("notes.txt");
        open_terminal_with(
            file.to_str().unwrap(),
            Some(program.to_str().unwrap()),
            Lang::English,
        )
        .unwrap();

        let wrote = what_the_double_wrote(&out);
        let standing = std::fs::canonicalize(&folder).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            wrote,
            format!(
                "{}\n--working-directory\n{}\nprobe=\ntoken=\n",
                standing.to_str().unwrap(),
                folder.to_str().unwrap()
            ),
            "the terminal stood in the folder and was told it"
        );
    }

    /// What Xlib answered is read by its format — the count is of items,
    /// and an item is as wide as the format says — and the `INCR` marker
    /// is not text.
    #[test]
    fn a_property_is_read_by_its_format_and_refused_when_it_is_not_text() {
        use Property::*;
        assert_eq!(the_property(7, 99, 8, 12), Bytes(12));
        assert_eq!(the_property(7, 99, 16, 12), Bytes(24));
        assert_eq!(the_property(7, 99, 32, 12), Bytes(48));
        assert_eq!(the_property(7, 99, 8, 0), NotText);
        assert_eq!(the_property(7, 99, 24, 12), NotText);
        assert_eq!(the_property(99, 99, 32, 1), InPieces);
    }

    /// A stand-in for the copy program: a `#!/bin/sh` script of the
    /// test's own, made runnable the way `a_double` makes one.
    fn a_stand_in(root: &Path, name: &str, body: &str) -> PathBuf {
        let program = root.join(name);
        std::fs::write(&program, alloc::format!("#!/bin/sh\n{body}")).unwrap();
        let mut permissions = std::fs::metadata(&program).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o755);
        std::fs::set_permissions(&program, permissions).unwrap();
        program
    }

    /// A reader that never reads must not hold the caller. The copy goes
    /// to a writer nobody waits for, and the writer gives up on its own
    /// — before the fork inside the fork this call did not return at
    /// all: the probe against the old shape was killed at 25 s.
    #[test]
    fn a_reader_that_never_reads_does_not_hold_the_caller() {
        let root = a_folder_of_its_own("copy-never-reads");
        let program = a_stand_in(&root, "wl-copy", "exec sleep 60");
        let payload = alloc::vec![b'x'; 256 * 1024];
        let started = Instant::now();
        copy_through(program.to_str().unwrap(), &payload, 300);
        let elapsed = started.elapsed();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            elapsed < Duration::from_secs(2),
            "a reader that never reads held the caller for {elapsed:?}"
        );
    }

    /// A reader that reads gets every byte: the writer offers them one
    /// at a time until the payload is gone, and the captured file holds
    /// the payload whole.
    #[test]
    fn a_reader_that_reads_gets_every_byte() {
        let root = a_folder_of_its_own("copy-reads");
        let captured = root.join("captured");
        let program = a_stand_in(
            &root,
            "wl-copy",
            &alloc::format!("cat > '{}'", captured.to_str().unwrap()),
        );
        let payload: Vec<u8> = (0..300_000).map(|i| (i % 251) as u8).collect();
        copy_through(program.to_str().unwrap(), &payload, WRITER_PATIENCE_MS);
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let got = std::fs::read(&captured).unwrap_or_default();
            let complete = got.len() == payload.len();
            let expired = Instant::now() >= deadline;
            if complete || expired {
                let _ = std::fs::remove_dir_all(&root);
                assert!(
                    complete,
                    "the reader never got the payload; there are {} bytes",
                    got.len()
                );
                assert_eq!(got, payload, "the reader got every byte");
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A reader that stalls past the writer's patience finds the pipe
    /// closed when it comes back. The stand-in takes one byte, sleeps a
    /// second — longer than the 200 ms of patience — then reads to the
    /// end: the end comes because the writer gave up and closed the pipe,
    /// and `cat` gets only what the pipe still held, not the payload. A
    /// writer with no patience would have handed it the rest.
    #[test]
    fn a_writer_nobody_finishes_reading_gives_up() {
        let root = a_folder_of_its_own("copy-gives-up");
        let first = root.join("first");
        let rest = root.join("rest");
        let eof = root.join("eof");
        let body = alloc::format!(
            "dd bs=1 count=1 2>/dev/null > '{}'\nsleep 1\ncat > '{}'\necho done > '{}'",
            first.to_str().unwrap(),
            rest.to_str().unwrap(),
            eof.to_str().unwrap()
        );
        let program = a_stand_in(&root, "wl-copy", &body);
        let payload = alloc::vec![b'x'; 256 * 1024];
        copy_through(program.to_str().unwrap(), &payload, 200);
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let done = eof.exists();
            let expired = Instant::now() >= deadline;
            if done || expired {
                let taken = std::fs::read(&first).unwrap_or_default().len()
                    + std::fs::read(&rest).unwrap_or_default().len();
                let _ = std::fs::remove_dir_all(&root);
                assert!(done, "the writer never closed the pipe");
                assert!(
                    taken < payload.len(),
                    "a reader that stopped got the whole payload: {taken} bytes"
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A program that is nowhere is no wait either: the reader tries
    /// every place, none takes, and the writer has nobody to give bytes
    /// to — the caller returns at once.
    #[test]
    fn a_program_that_is_nowhere_is_no_wait_either() {
        let payload = alloc::vec![b'x'; 256 * 1024];
        let started = Instant::now();
        copy_through("/nowhere/rgy-probe/wl-copy", &payload, 300);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "a program that is nowhere held the caller for {elapsed:?}"
        );
    }

    /// A big copy is offered in pipefuls, not in bytes: with the write end
    /// non-blocking, a write hands over what the pipe takes and returns, so
    /// four mebibytes go in milliseconds — one byte per write would need
    /// about eight seconds of work against these two seconds of patience.
    #[test]
    fn a_big_copy_is_offered_in_pipefuls_not_in_bytes() {
        let root = a_folder_of_its_own("copy-big");
        let captured = root.join("captured");
        let program = a_stand_in(
            &root,
            "wl-copy",
            &alloc::format!("cat > '{}'", captured.to_str().unwrap()),
        );
        let payload: Vec<u8> = alloc::vec![0x5a; 4 * 1024 * 1024];
        copy_through(program.to_str().unwrap(), &payload, 2000);
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let got = std::fs::read(&captured).unwrap_or_default();
            let complete = got.len() == payload.len();
            let expired = Instant::now() >= deadline;
            if complete || expired {
                let _ = std::fs::remove_dir_all(&root);
                assert!(
                    complete,
                    "the reader never got the payload; there are {} bytes",
                    got.len()
                );
                assert_eq!(got, payload, "the reader got every byte");
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
