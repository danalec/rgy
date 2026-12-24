// SPDX-License-Identifier: AGPL-3.0-only

//! Windows console UTF-8 output encoding (no-op on other platforms).

#[cfg(all(feature = "std", windows))]
use alloc::string::String;
#[cfg(all(feature = "std", windows))]
use alloc::vec::Vec;
#[cfg(feature = "std")]
use std::io::{self, Write};
#[cfg(feature = "std")]
use std::sync::OnceLock;

/// How one output stream is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Bytes,
    Utf16,
}

/// Choose the output mode for one stream from console/code-page detection.
pub fn mode_for(is_console: bool, utf8_codepage: bool) -> Mode {
    if is_console && !utf8_codepage {
        Mode::Utf16
    } else {
        Mode::Bytes
    }
}

/// What the console said about the two output streams.
#[cfg(feature = "std")]
struct State {
    stdout: Mode,
    stderr: Mode,
}

#[cfg(feature = "std")]
static STATE: OnceLock<State> = OnceLock::new();

#[cfg(feature = "std")]
fn state() -> &'static State {
    STATE.get_or_init(detect)
}

/// Switch the console output code page to UTF-8 once and return stdout's mode.
#[cfg(feature = "std")]
pub fn init() -> Mode {
    state().stdout
}

/// Like [`init`], and also switches a console stdin's input code page to UTF-8.
#[cfg(feature = "std")]
pub fn init_with_input() -> Mode {
    let mode = state().stdout;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        sys::set_input_utf8(std::io::stdin().as_raw_handle());
    }
    mode
}

/// A standard stream wrapper that falls back to `WriteConsoleW` when a Windows console refuses `CP_UTF8`.
#[cfg(feature = "std")]
pub struct Console<W> {
    inner: W,
    mode: Mode,
    #[cfg(windows)]
    handle: sys::Handle,
}

#[cfg(feature = "std")]
impl<W> Console<W> {
    fn new(inner: W, mode: Mode, _handle: sys::Handle) -> Self {
        Console {
            inner,
            mode,
            #[cfg(windows)]
            handle: _handle,
        }
    }
}

#[cfg(feature = "std")]
impl<W: Write> Write for Console<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.mode {
            Mode::Bytes => self.inner.write(buf),
            Mode::Utf16 => self.write_wide(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(feature = "std")]
#[cfg(windows)]
impl<W: Write> Console<W> {
    /// Write UTF-8 as UTF-16 via `WriteConsoleW`, falling back to raw bytes on failure.
    #[cfg(feature = "std")]
    fn write_wide(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        let wide: Vec<u16> = text.encode_utf16().collect();
        if sys::write_wide(self.handle, &wide) {
            return Ok(buf.len());
        }
        self.inner.write_all(buf)?;
        Ok(buf.len())
    }
}

#[cfg(feature = "std")]
#[cfg(not(windows))]
impl<W: Write> Console<W> {
    /// Unreachable off Windows (`Mode::Utf16` is never selected); passes bytes through.
    #[cfg(feature = "std")]
    fn write_wide(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }
}

/// Standard output, written so a Windows console renders it as UTF-8.
#[cfg(feature = "std")]
pub fn stdout() -> Console<std::io::Stdout> {
    #[cfg(windows)]
    let handle = {
        use std::os::windows::io::AsRawHandle;
        std::io::stdout().as_raw_handle()
    };
    #[cfg(not(windows))]
    let handle = ();
    Console::new(std::io::stdout(), state().stdout, handle)
}

/// Standard error, written so a Windows console renders it as UTF-8.
#[cfg(feature = "std")]
pub fn stderr() -> Console<Diagnostics> {
    #[cfg(windows)]
    let handle = {
        use std::os::windows::io::AsRawHandle;
        std::io::stderr().as_raw_handle()
    };
    #[cfg(not(windows))]
    let handle = ();
    if diagnostics_are_redirected() {
        return Console::new(Diagnostics::File, Mode::Bytes, handle);
    }
    Console::new(
        Diagnostics::Stderr(std::io::stderr()),
        state().stderr,
        handle,
    )
}

/// Where diagnostics are written: stderr or the redirected log file.
#[cfg(feature = "std")]
#[derive(Debug)]
pub enum Diagnostics {
    Stderr(std::io::Stderr),
    File,
}

#[cfg(feature = "std")]
impl Write for Diagnostics {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Stderr(err) => err.write(buf),
            Self::File => {
                // Swallow write errors so a vanished log file never kills the daemon.
                let Some(slot) = DIAGNOSTICS.get() else {
                    return Ok(buf.len());
                };
                let Ok(mut guard) = slot.lock() else {
                    return Ok(buf.len());
                };
                let Some(file) = guard.as_mut() else {
                    return Ok(buf.len());
                };
                let _ = file.write_all(buf);
                let _ = file.flush();
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Stderr(err) => err.flush(),
            Self::File => Ok(()),
        }
    }
}

/// The file the diagnostics go to, when they go to one.
#[cfg(feature = "std")]
static DIAGNOSTICS: std::sync::OnceLock<std::sync::Mutex<Option<std::fs::File>>> =
    std::sync::OnceLock::new();

/// Redirect diagnostics to `path` in append mode (shared across threads).
#[cfg(feature = "std")]
pub fn set_diagnostics_file(path: &std::path::Path) -> std::io::Result<()> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let slot = DIAGNOSTICS.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = slot
        .lock()
        .map_err(|_| io::Error::other("the diagnostics lock is poisoned"))?;
    *guard = Some(file);
    Ok(())
}

/// Detach a Windows console if this process is its sole owner, redirecting stdout/stderr to `NUL` first.
#[cfg(windows)]
pub fn put_the_console_away() -> Result<ConsoleOutcome, alloc::string::String> {
    let console = sys::console_window();
    if console.is_null() {
        return Ok(ConsoleOutcome::None);
    }
    let mut attached = [0u32; 8];
    let count = sys::console_process_list(&mut attached);
    if !the_console_is_the_programs_own(count) {
        return Ok(ConsoleOutcome::NotOurs);
    }
    // Intentionally leaked when installed as a standard handle.
    let nul = sys::open_null_device();
    if nul == sys::INVALID_HANDLE_VALUE {
        let code = sys::last_error();
        return Err(alloc::format!(
            "the null device could not be opened ({code})"
        ));
    }
    // Capture GetLastError immediately after each call before the next overwrites it.
    {
        let out = sys::set_std_handle(sys::STD_OUTPUT_HANDLE, nul);
        let out_code = if out == 0 { sys::last_error() } else { 0 };
        let err = sys::set_std_handle(sys::STD_ERROR_HANDLE, nul);
        let err_code = if err == 0 { sys::last_error() } else { 0 };
        if out == 0 {
            // Only close `nul` if neither stream took it, or stderr would dangle.
            if err == 0 {
                sys::close_handle(nul);
            }
            return Err(alloc::format!(
                "the standard output kept the console ({out_code})"
            ));
        }
        if err == 0 {
            return Err(alloc::format!(
                "the standard error kept the console ({err_code})"
            ));
        }
        if sys::free_console() == 0 {
            let code = sys::last_error();
            return Err(alloc::format!(
                "the console could not be given back ({code})"
            ));
        }
    }
    Ok(ConsoleOutcome::Gone)
}

/// Result of [`put_the_console_away`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleOutcome {
    None,
    NotOurs,
    Gone,
}

/// True when this process is the only one attached to the console (0 means API error).
#[cfg(windows)]
fn the_console_is_the_programs_own(attached: u32) -> bool {
    attached == 1
}

/// No-op off Windows: returns [`ConsoleOutcome::None`].
#[cfg(not(windows))]
pub fn put_the_console_away() -> Result<ConsoleOutcome, alloc::string::String> {
    Ok(ConsoleOutcome::None)
}

/// Whether stderr points to a real reader (console, pipe, or disk file).
#[cfg(feature = "std")]
pub fn stderr_has_a_reader() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let handle = std::io::stderr().as_raw_handle();
        if sys::is_console(handle) {
            return true;
        }
        sys::is_pipe(handle) || sys::is_file(handle)
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Whether the diagnostics have been sent to a file.
#[cfg(feature = "std")]
fn diagnostics_are_redirected() -> bool {
    DIAGNOSTICS
        .get()
        .and_then(|slot| slot.lock().ok())
        .map(|guard| guard.is_some())
        .unwrap_or(false)
}

/// Count of distinct non-UTF-8 paths seen by [`spell`].
#[cfg(feature = "std")]
static UNSPELLABLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Distinct non-UTF-8 paths already counted by [`count_once`].
#[cfg(feature = "std")]
static COUNTED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashSet<alloc::vec::Vec<u8>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// Record `path` once and return whether it was new (counts it anyway if poisoned).
#[cfg(feature = "std")]
fn count_once(path: &[u8]) -> bool {
    match COUNTED.lock() {
        Ok(mut seen) => seen.insert(path.to_vec()),
        Err(_) => true,
    }
}

/// Decode a path as UTF-8, logging distinct lossy conversions on the 1st and every 1000th path.
#[cfg(feature = "std")]
pub fn spell(path: &[u8]) -> alloc::string::String {
    match std::str::from_utf8(path) {
        Ok(text) => alloc::string::String::from(text),
        Err(_) => {
            if count_once(path) {
                let count = UNSPELLABLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if count == 1 || count.is_multiple_of(1000) {
                    let _ = std::io::Write::write_fmt(
                        &mut stderr(),
                        format_args!(
                            "rgy: {count} path(s) are not valid UTF-8 and are written with a replacement character\n"
                        ),
                    );
                }
            }
            alloc::string::String::from_utf8_lossy(path).into_owned()
        }
    }
}

/// `println!` routed through [`stdout`] (single write including newline).
#[cfg(feature = "std")]
#[macro_export]
macro_rules! outln {
    ($($arg:tt)*) => {{
        let mut out = $crate::console::stdout();
        ::std::io::Write::write_fmt(
            &mut out,
            format_args!("{}\n", format_args!($($arg)*)),
        )
        .expect("failed printing to stdout");
    }};
}

/// Print to standard error the way the console can render it.
#[cfg(feature = "std")]
#[macro_export]
macro_rules! errln {
    ($($arg:tt)*) => {{
        let mut err = $crate::console::stderr();
        ::std::io::Write::write_fmt(
            &mut err,
            format_args!("{}\n", format_args!($($arg)*)),
        )
        .expect("failed printing to stderr");
    }};
}

// --- the platform half -------------------------------------------------------

/// Manual `kernel32` declarations (avoids adding a `windows` crate edge; see `crates/discovery-windows/src/lib.rs`).
#[cfg(windows)]
mod sys {
    use core::ffi::c_void;

    pub type Handle = *mut c_void;

    /// The UTF-8 code page.
    #[cfg(feature = "std")]
    const CP_UTF8: u32 = 65001;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[cfg(feature = "std")]
        fn GetConsoleMode(handle: Handle, mode: *mut u32) -> i32;
        #[cfg(feature = "std")]
        fn SetConsoleOutputCP(code_page: u32) -> i32;
        #[cfg(feature = "std")]
        fn SetConsoleCP(code_page: u32) -> i32;
        #[cfg(feature = "std")]
        fn GetFileType(handle: Handle) -> u32;
        #[cfg(feature = "std")]
        fn WriteConsoleW(
            handle: Handle,
            buffer: *const c_void,
            chars: u32,
            written: *mut u32,
            reserved: *mut c_void,
        ) -> i32;
        fn GetConsoleWindow() -> Handle;
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
        fn SetStdHandle(which: u32, handle: Handle) -> i32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            creation: u32,
            flags: u32,
            template: *mut c_void,
        ) -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
        fn GetLastError() -> u32;
    }

    /// The file type of a pipe.
    #[cfg(feature = "std")]
    const FILE_TYPE_PIPE: u32 = 0x0003;

    /// The file type of a file on a disk.
    #[cfg(feature = "std")]
    const FILE_TYPE_DISK: u32 = 0x0001;

    /// `STD_OUTPUT_HANDLE` (-11).
    pub const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
    /// `STD_ERROR_HANDLE` (-12).
    pub const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
    /// Write access.
    const GENERIC_WRITE: u32 = 0x4000_0000;
    /// Share the handle with everybody.
    const FILE_SHARE_ALL: u32 = 0x0000_0007;
    /// Open an existing file.
    const OPEN_EXISTING: u32 = 3;
    /// The handle that is not a handle.
    pub const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

    #[cfg(feature = "std")]
    pub fn is_pipe(handle: Handle) -> bool {
        unsafe { GetFileType(handle) == FILE_TYPE_PIPE }
    }

    /// True for disk files (`FILE_TYPE_DISK`); `NUL` is a character device so returns `false`.
    #[cfg(feature = "std")]
    pub fn is_file(handle: Handle) -> bool {
        unsafe { GetFileType(handle) == FILE_TYPE_DISK }
    }

    /// The console this process is on, if it has one.
    pub fn console_window() -> Handle {
        unsafe { GetConsoleWindow() }
    }

    /// The processes on the console, up to `list.len()`.
    pub fn console_process_list(list: &mut [u32]) -> u32 {
        unsafe { GetConsoleProcessList(list.as_mut_ptr(), list.len() as u32) }
    }

    /// Give the console back.
    pub fn free_console() -> i32 {
        unsafe { FreeConsole() }
    }

    /// Point a standard handle at another handle.
    pub fn set_std_handle(which: u32, handle: Handle) -> i32 {
        unsafe { SetStdHandle(which, handle) }
    }

    /// Open the null device for writing.
    pub fn open_null_device() -> Handle {
        let name: alloc::vec::Vec<u16> = "NUL\0".encode_utf16().collect();
        unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_ALL,
                core::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                core::ptr::null_mut(),
            )
        }
    }

    /// Close a handle.
    pub fn close_handle(handle: Handle) -> i32 {
        unsafe { CloseHandle(handle) }
    }

    /// The platform's own last error.
    pub fn last_error() -> u32 {
        unsafe { GetLastError() }
    }

    #[cfg(feature = "std")]
    pub fn is_console(handle: Handle) -> bool {
        let mut mode = 0u32;
        unsafe { GetConsoleMode(handle, &mut mode) != 0 }
    }

    /// Switch the console's output code page to UTF-8; returns whether it succeeded.
    #[cfg(feature = "std")]
    pub fn set_output_utf8() -> bool {
        unsafe { SetConsoleOutputCP(CP_UTF8) != 0 }
    }

    /// Switch the console's input code page to UTF-8 if `handle` is a console.
    #[cfg(feature = "std")]
    pub fn set_input_utf8(handle: Handle) {
        if is_console(handle) {
            unsafe { SetConsoleCP(CP_UTF8) };
        }
    }

    /// Write UTF-16 to the console, looping on partial `WriteConsoleW` writes.
    #[cfg(feature = "std")]
    pub fn write_wide(handle: Handle, text: &[u16]) -> bool {
        let mut done = 0usize;
        while done < text.len() {
            let mut written = 0u32;
            let ok = unsafe {
                WriteConsoleW(
                    handle,
                    text[done..].as_ptr().cast::<c_void>(),
                    (text.len() - done) as u32,
                    &mut written,
                    core::ptr::null_mut(),
                )
            };
            if ok == 0 || written == 0 {
                return false;
            }
            done += written as usize;
        }
        true
    }
}

/// No-op stub off Windows.
#[cfg(feature = "std")]
#[cfg(not(windows))]
mod sys {
    /// No handle to speak of: the wide path does not exist here.
    pub type Handle = ();
}

/// Read the console's state and switch its code page when there is one.
#[cfg(feature = "std")]
#[cfg(windows)]
fn detect() -> State {
    use std::os::windows::io::AsRawHandle;

    let stdout_console = sys::is_console(std::io::stdout().as_raw_handle());
    let stderr_console = sys::is_console(std::io::stderr().as_raw_handle());
    let utf8 = (stdout_console || stderr_console) && sys::set_output_utf8();
    State {
        stdout: mode_for(stdout_console, utf8),
        stderr: mode_for(stderr_console, utf8),
    }
}

/// Everywhere else the terminal is UTF-8 already.
#[cfg(feature = "std")]
#[cfg(not(windows))]
fn detect() -> State {
    State {
        stdout: Mode::Bytes,
        stderr: Mode::Bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    // Gated on `std` because `spell` writes to stderr and tracks counts.
    #[cfg(feature = "std")]
    #[test]
    fn a_path_that_cannot_be_spelled_is_written_and_said() {
        assert_eq!(spell(b"C:/a/notes.txt"), "C:/a/notes.txt");
        let spelled = spell(b"caf\xe9.txt");
        assert!(
            spelled.contains('\u{FFFD}'),
            "the replacement character is there: {spelled}"
        );
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_path_spelled_twice_is_counted_once() {
        let path = b"counted-once-probe-\xff";
        assert!(count_once(path), "the first time counts the path");
        assert!(!count_once(path), "the second time does not");
        assert!(!count_once(path), "and the third does not");
        assert!(
            count_once(b"counted-once-probe-\xfe"),
            "a different path is counted too"
        );
    }

    #[test]
    fn a_pipe_keeps_its_bytes() {
        assert_eq!(mode_for(false, false), Mode::Bytes);
        assert_eq!(mode_for(false, true), Mode::Bytes);
    }

    #[test]
    fn a_console_speaking_utf8_keeps_its_bytes() {
        assert_eq!(mode_for(true, true), Mode::Bytes);
    }

    #[test]
    fn a_console_that_refused_the_code_page_uses_the_wide_path() {
        assert_eq!(mode_for(true, false), Mode::Utf16);
    }

    #[test]
    fn the_wide_path_carries_the_text_as_utf16() {
        let wide: Vec<u16> = "ação".encode_utf16().collect();
        assert_eq!(wide, vec![0x61, 0xE7, 0xE3, 0x6F]);
    }

    #[test]
    fn a_handle_that_is_not_a_console_is_not_one() {
        #[cfg(all(windows, feature = "std"))]
        assert!(!sys::is_console(std::ptr::null_mut()));
    }
}

#[cfg(all(test, feature = "std"))]
mod diagnostics {
    use super::*;
    use alloc::format;

    // Serializes tests mutating the global `DIAGNOSTICS` sink.
    static SINK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn scratch(name: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "rgy-console-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the folder is made");
        path
    }

    /// Put the diagnostics back where they were.
    fn reset() {
        let slot = DIAGNOSTICS.get_or_init(|| std::sync::Mutex::new(None));
        if let Ok(mut guard) = slot.lock() {
            *guard = None;
        }
    }

    /// The diagnostics go to the file.
    #[test]
    fn the_diagnostics_go_to_the_file() {
        let _turn = SINK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("file");
        let path = dir.join("daemon.log");
        set_diagnostics_file(&path).expect("the file is opened");
        crate::errln!("the daemon says something");
        reset();
        let text = std::fs::read_to_string(&path).expect("the file is there");
        assert!(text.contains("the daemon says something"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The file is appended to, not truncated.
    #[test]
    fn the_file_is_appended_to() {
        let _turn = SINK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("append");
        let path = dir.join("daemon.log");
        std::fs::write(&path, "the first line\n").expect("the file is made");
        set_diagnostics_file(&path).expect("the file is opened");
        crate::errln!("the second line");
        reset();
        let text = std::fs::read_to_string(&path).expect("the file is there");
        assert!(text.contains("the first line"), "{text}");
        assert!(text.contains("the second line"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_cannot_be_opened_is_refused() {
        let _turn = SINK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("refused");
        let path = dir.join("not-a-file");
        std::fs::create_dir(&path).expect("the folder is made");
        assert!(set_diagnostics_file(&path).is_err());
        reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_diagnostic_that_cannot_be_written_does_not_panic() {
        let _turn = SINK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("gone");
        let path = dir.join("daemon.log");
        set_diagnostics_file(&path).expect("the file is opened");
        std::fs::remove_dir_all(&dir).expect("the folder goes");
        crate::errln!("this one goes nowhere");
        reset();
    }

    #[test]
    fn the_standard_output_is_not_touched() {
        let _turn = SINK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("stdout");
        let path = dir.join("daemon.log");
        set_diagnostics_file(&path).expect("the file is opened");
        let mut out = crate::console::stdout();
        out.write_all(b"the answer\n")
            .expect("the answer is written");
        out.flush().expect("the answer is flushed");
        reset();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
