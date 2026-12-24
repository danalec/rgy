// SPDX-License-Identifier: AGPL-3.0-only

//! Platform actions (open, reveal, terminal, clipboard) for X11 and Wayland.

use alloc::format;
use alloc::string::{String, ToString};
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

/// Open a terminal emulator in `path` (if it is a directory) or its parent folder.
pub fn open_terminal(path: &str, lang: Lang) -> Result<(), String> {
    let folder = rgy_launcher::actions::Action::folder_of(path);
    let to_c = |s: &str| {
        let mut bytes = Vec::with_capacity(s.len() + 1);
        bytes.extend_from_slice(s.as_bytes());
        bytes.push(0);
        bytes
    };
    let path_c = to_c(path);
    let folder_c = to_c(folder);
    let env_term = unsafe {
        let ptr = x::getenv(c"TERMINAL".as_ptr());
        if ptr.is_null() {
            None
        } else {
            let len = x::strlen(ptr);
            let slice = core::slice::from_raw_parts(ptr.cast::<u8>(), len);
            core::str::from_utf8(slice).ok().map(String::from)
        }
    };
    let progs: Vec<Vec<u8>> = terminal_candidates(env_term.as_deref())
        .into_iter()
        .map(to_c)
        .collect();

    let activation = runtime::take_wayland_activation_token();
    unsafe {
        let child1 = x::fork();
        if child1 < 0 {
            return Err(could_not_open(path, "fork failed", lang));
        }
        if child1 == 0 {
            let child2 = x::fork();
            if child2 == 0 {
                x::setsid();
                if let Some(tok) = activation.as_ref() {
                    x::setenv(c"XDG_ACTIVATION_TOKEN".as_ptr(), tok.as_ptr().cast(), 1);
                }
                if x::chdir(path_c.as_ptr().cast::<c_char>()) != 0 {
                    let _ = x::chdir(folder_c.as_ptr().cast::<c_char>());
                }
                for prog in &progs {
                    let ptr = prog.as_ptr().cast::<c_char>();
                    let argv = [ptr, core::ptr::null()];
                    x::execvp(ptr, argv.as_ptr());
                }
                x::_exit(127);
            }
            x::_exit(0);
        }
        let mut status: c_int = 0;
        x::waitpid(child1, &mut status, 0);
    }
    Ok(())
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

/// Spawn `argv` detached via double-fork so the launcher never accumulates zombies.
fn spawn(argv: &[&str]) -> Result<(), String> {
    if argv.is_empty() {
        return Err("there is nothing to run".to_string());
    }
    let cstrings: Vec<Vec<u8>> = argv
        .iter()
        .map(|arg| {
            let mut bytes = Vec::with_capacity(arg.len() + 1);
            bytes.extend_from_slice(arg.as_bytes());
            bytes.push(0);
            bytes
        })
        .collect();
    let mut ptrs: Vec<*const c_char> = cstrings
        .iter()
        .map(|bytes| bytes.as_ptr().cast::<c_char>())
        .collect();
    ptrs.push(core::ptr::null());

    let activation = runtime::take_wayland_activation_token();
    // SAFETY: `ptrs` points into `cstrings` which outlive the fork/waitpid.
    unsafe {
        let child1 = x::fork();
        if child1 < 0 {
            return Err("fork failed".to_string());
        }
        if child1 == 0 {
            let child2 = x::fork();
            if child2 == 0 {
                x::setsid();
                if let Some(tok) = activation.as_ref() {
                    x::setenv(c"XDG_ACTIVATION_TOKEN".as_ptr(), tok.as_ptr().cast(), 1);
                }
                x::execvp(ptrs[0], ptrs.as_ptr());
                x::_exit(127);
            }
            x::_exit(0);
        }
        let mut status: c_int = 0;
        x::waitpid(child1, &mut status, 0);
    }
    Ok(())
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
pub(crate) fn wayland_copy_fallback(bytes: &[u8]) {
    unsafe {
        let child1 = x::fork();
        if child1 < 0 {
            return;
        }
        if child1 == 0 {
            let mut fds = [0 as c_int; 2];
            if x::pipe2(fds.as_mut_ptr(), x::O_CLOEXEC) != 0 {
                x::_exit(1);
            }
            let child2 = x::fork();
            if child2 == 0 {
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
                let argv = [c"wl-copy".as_ptr(), core::ptr::null()];
                x::execvp(argv[0], argv.as_ptr());
                x::_exit(127);
            }
            x::close(fds[0]);
            if child2 > 0 {
                let mut off = 0usize;
                while off < bytes.len() {
                    let n = x::write(
                        fds[1],
                        bytes[off..].as_ptr().cast::<c_void>(),
                        bytes.len() - off,
                    );
                    if n <= 0 {
                        break;
                    }
                    off += n as usize;
                }
            }
            x::close(fds[1]);
            x::_exit(0);
        }
        let mut status: c_int = 0;
        let _ = x::waitpid(child1, &mut status, 0);
    }
}

unsafe extern "C" {
    fn dup2(oldfd: c_int, newfd: c_int) -> c_int;
    fn kill(pid: c_int, sig: c_int) -> c_int;
}

/// Read the converted property off our window and free Xlib's buffer.
fn read_property(display: *mut c_void, win: u64, prop: u64) -> Clipboard {
    let mut type_out: x::Atom = 0;
    let mut format_out: c_int = 0;
    let mut nitems: c_ulong = 0;
    let mut after: c_ulong = 0;
    let mut data: *mut u8 = core::ptr::null_mut();
    unsafe {
        x::XGetWindowProperty(
            display,
            win,
            prop,
            0,
            0x1fff_ffff,
            0,
            0,
            &mut type_out,
            &mut format_out,
            &mut nitems,
            &mut after,
            &mut data,
        );
        if data.is_null() || nitems == 0 {
            if !data.is_null() {
                x::XFree(data.cast::<c_void>());
            }
            x::XDeleteProperty(display, win, prop);
            return Clipboard::NotText;
        }
        let bytes = core::slice::from_raw_parts(data, nitems as usize).to_vec();
        x::XFree(data.cast::<c_void>());
        x::XDeleteProperty(display, win, prop);
        Clipboard::Text(String::from_utf8_lossy(&bytes).into_owned())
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
}
