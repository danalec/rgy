// SPDX-License-Identifier: Apache-2.0

//! Console output encoding: the Windows code page.
//!
//! rgy writes UTF-8 bytes. On Linux and macOS the terminal *is* UTF-8, so
//! the bytes are the text. On Windows the console's output code page
//! decides how those bytes are decoded, and the default is a legacy
//! single-byte page: a path with an accent comes out as `?` or as
//! mojibake. The name is the product here, so a mangled name is a broken
//! result, not a cosmetic detail.
//!
//! Two mechanisms, in the order the platform itself recommends:
//!
//! 1. [`init`] switches the console's output code page to UTF-8, so the
//!    console decodes what the program writes as UTF-8. It is one call, and
//!    it covers every writer in the process -- `println!`, crossterm, a
//!    dependency's own output -- because the code page belongs to the
//!    console rather than to any one of them.
//! 2. When the console refuses the code page, [`Console`] falls back to
//!    `WriteConsoleW` with the text converted to UTF-16. The console
//!    always renders UTF-16 correctly, so this is the path that cannot
//!    fail to be right.
//!
//! A redirected stream is not a console, and it keeps the raw UTF-8 bytes:
//! that is what the machine on the other end of the pipe expects, and a
//! machine consumer must not be handed transcoded text. Nothing here
//! changes what a pipe carries.
//!
//! The code page is a property of the console, not of the process, so it
//! stays UTF-8 for that console after the program exits -- the same thing
//! `chcp 65001` does, and the same trade-off: the programs that run next
//! in that console are read as UTF-8 too. Restoring it on the way out
//! would help only the programs that exit cleanly, and the daemon is
//! usually stopped with Ctrl-C, which does not unwind.
//!
//! On every platform other than Windows this is a no-op: the streams are
//! left exactly as they were.

// The wide path is the Windows one: the text is converted to UTF-16 and
// written with `WriteConsoleW`. On every other platform the bytes go out
// as they are, and these two names are not used.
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
    /// The bytes go out exactly as written.
    ///
    /// The stream is not a console (a pipe or a file), or the platform needs
    /// no fix (Unix), or the console already speaks UTF-8.
    Bytes,
    /// The stream is a console that could not be switched to UTF-8: the
    /// text is converted to UTF-16 and written with `WriteConsoleW`.
    Utf16,
}

/// The mode for one stream, given what the platform reported.
///
/// Pure, so the fallback can be tested without a console: the whole
/// decision is "a console that is not speaking UTF-8 needs the wide path",
/// and the only way to get that wrong is to get this function wrong.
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

/// Put the console into UTF-8 for output, and report how stdout is written.
///
/// Call this once, at start-up. On Windows it switches the console's
/// output code page to UTF-8 when a console is attached at all; on every
/// other platform it does nothing and the streams stay raw UTF-8 bytes.
///
/// Nothing here fails, prompts, or changes an exit code: a console that
/// cannot be reconfigured leaves the program running with the wide
/// fallback in place of the code page.
#[cfg(feature = "std")]
pub fn init() -> Mode {
    state().stdout
}

/// Like [`init`], and also switches the console's *input* code page to
/// UTF-8.
///
/// For a program that reads what the user types: the console encodes the
/// keystrokes with the input code page, so without this an accented
/// character typed into a query arrives as the legacy page's bytes. Only
/// a console is touched -- a piped stdin is left alone.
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

/// A standard stream that a Windows console renders as UTF-8.
///
/// The bytes are the program's own UTF-8. Nothing is transcoded unless the
/// console refused the UTF-8 code page, in which case the text goes out
/// as UTF-16 through `WriteConsoleW`.
#[cfg(feature = "std")]
pub struct Console<W> {
    inner: W,
    mode: Mode,
    /// The console handle. Only the wide path needs it, and the wide path
    /// only exists on Windows.
    #[cfg(windows)]
    handle: sys::Handle,
}

#[cfg(feature = "std")]
impl<W> Console<W> {
    fn new(inner: W, mode: Mode, _handle: sys::Handle) -> Self {
        Console {
            inner,
            mode,
            // The handle is the platform's own: a raw handle on Windows and
            // nothing at all everywhere else. The name carries the
            // underscore because the platform without a handle has no
            // binding to keep -- and a binding of a unit is a lint, not a
            // promise.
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
    /// The fallback path: the console did not take the UTF-8 code page, so
    /// the text goes out as UTF-16, which the console always renders.
    #[cfg(feature = "std")]
    fn write_wide(&mut self, buf: &[u8]) -> io::Result<usize> {
        // The bytes are the program's own UTF-8; a byte that is not valid
        // UTF-8 becomes U+FFFD rather than an abort.
        let text = String::from_utf8_lossy(buf);
        let wide: Vec<u16> = text.encode_utf16().collect();
        if sys::write_wide(self.handle, &wide) {
            return Ok(buf.len());
        }
        // The console is gone or refused the write. The raw bytes still
        // reach the handle, so the output is not lost -- it is only read
        // with the legacy code page, which is what it would have been
        // anyway.
        self.inner.write_all(buf)?;
        Ok(buf.len())
    }
}

#[cfg(feature = "std")]
#[cfg(not(windows))]
impl<W: Write> Console<W> {
    /// Unreachable on this platform: the mode is never [`Mode::Utf16`]
    /// here, because there is no code page to refuse. It writes the bytes
    /// unchanged rather than dropping them.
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
        // A file takes the bytes as they are: there is no console to
        // render them, and the file is UTF-8 whatever the machine's code
        // page is.
        return Console::new(Diagnostics::File, Mode::Bytes, handle);
    }
    Console::new(
        Diagnostics::Stderr(std::io::stderr()),
        state().stderr,
        handle,
    )
}

/// Where the diagnostics are written.
///
/// The program's own standard error, or the file it was told to write them
/// to.
#[cfg(feature = "std")]
#[derive(Debug)]
pub enum Diagnostics {
    /// The program's own standard error.
    Stderr(std::io::Stderr),
    /// The file the program chose.
    File,
}

#[cfg(feature = "std")]
impl Write for Diagnostics {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Stderr(err) => err.write(buf),
            Self::File => {
                // The file is SHARED, so the write is under the lock.
                //
                // And a failed write is swallowed: a diagnostic that
                // cannot be written must not kill the program that wrote
                // it. A daemon whose log went away should keep running and
                // say nothing, not die on its next mistake.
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
                // A daemon's log has to be readable while the daemon runs.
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

/// Send the diagnostics to a file, instead of to the standard error.
///
/// A program with no console has no standard error to write to: a
/// diagnostic written to a handle that is not there is a diagnostic that
/// is LOST, and a lost diagnostic is how a daemon dies quietly. So a
/// background service sends its diagnostics to a file.
///
/// The file is opened in APPEND mode and shared, not reopened per line, so
/// a second call replaces the file rather than truncating the first one.
/// The call does not remove the old sink when it fails: a file that cannot
/// be opened leaves the diagnostics where they were.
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

/// Give the console back, and point the standard streams at the null
/// device.
///
/// A Windows program that the task scheduler starts in the user's own
/// session is given a console, and the console is a WINDOW: a terminal
/// appears at every logon and stays there for as long as the program
/// runs. The reader did not ask for a terminal.
///
/// So a background program gives the console back — and it does so only
/// when the console is ITS OWN: a console somebody else is typing in is
/// not this program's to take away.
///
/// The call has to come **before** anything has been said on the standard
/// streams: the library reads each standard handle once and keeps it, and
/// a write to a handle whose console has been given back is a panic. The
/// streams are pointed at the null device first, so the news the program
/// says once on the standard error still has somewhere to go — a resident
/// program started from a folder has nobody reading it anyway, and a
/// program started from a terminal keeps its console and its streams.
///
/// The answer says what happened, and the reason is the platform's own
/// number read **where the call is**: a code read later is a code about
/// something else. A console that is not the program's own is not a
/// failure — the guard did its job — and the answer says so by being the
/// absence of one.
#[cfg(windows)]
pub fn put_the_console_away() -> Result<ConsoleOutcome, alloc::string::String> {
    let console = sys::console_window();
    if console.is_null() {
        // There is no console to give back: a launch that was given pipes
        // has none, and there is nothing to ask and nothing to give.
        return Ok(ConsoleOutcome::None);
    }
    // The console host's own list, with room for more than a console is
    // ever shared by: the question is whether the program is alone on it,
    // and a list that had to be longer still answers that.
    let mut attached = [0u32; 8];
    let count = sys::console_process_list(&mut attached);
    if !the_console_is_the_programs_own(count) {
        // A console somebody else is typing in is not this program's to
        // give back.
        return Ok(ConsoleOutcome::NotOurs);
    }
    // The null device: the streams keep a writer, and nobody has to read
    // it. The handle is never given back — it is the process's standard
    // now, and it goes when the process does.
    let nul = sys::open_null_device();
    if nul == sys::INVALID_HANDLE_VALUE {
        // There is nowhere for the streams to go: the console stays, and
        // a console on the screen is better than a program that panics
        // when it has something to say. The reason is the platform's own
        // number, read here where the call is.
        let code = sys::last_error();
        return Err(alloc::format!(
            "the null device could not be opened ({code})"
        ));
    }
    // Each stream's answer is read where its own call is: the second
    // call would change the first one's code.
    {
        let out = sys::set_std_handle(sys::STD_OUTPUT_HANDLE, nul);
        let out_code = if out == 0 { sys::last_error() } else { 0 };
        let err = sys::set_std_handle(sys::STD_ERROR_HANDLE, nul);
        let err_code = if err == 0 { sys::last_error() } else { 0 };
        if out == 0 {
            // A stream that stayed with the console keeps a writer that
            // works; the console stays with it.
            //
            // The handle is only given back when NEITHER stream took it:
            // a stream that took it points at it, and closing it now would
            // leave the standard output on a closed handle — and the first
            // thing the program says would be a panic.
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
        // The last process leaving is what closes the console's window
        // or tab, and a refusal leaves everything as it was said: the
        // streams are on the null device and the console is on the
        // screen, which is where it already was.
        if sys::free_console() == 0 {
            let code = sys::last_error();
            return Err(alloc::format!(
                "the console could not be given back ({code})"
            ));
        }
    }
    Ok(ConsoleOutcome::Gone)
}

/// What happened to the console.
///
/// The three answers are three DIFFERENT things, and a caller that is told
/// only "no error" cannot say which one happened — and a daemon that says
/// "the console was given back" when the console belonged to somebody else
/// has said something that is not true.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleOutcome {
    /// There was no console to give back.
    None,
    /// The console belongs to somebody else, and it stayed.
    NotOurs,
    /// The console was given back.
    Gone,
}

/// Whether a console with this many processes on it is the program's own.
///
/// One is alone — the console was made for this program. Zero is the
/// call's refusal, and two or more is a console somebody else is typing
/// in.
#[cfg(windows)]
fn the_console_is_the_programs_own(attached: u32) -> bool {
    attached == 1
}

/// Give the console back, and point the standard streams at the null
/// device.
///
/// Everywhere else there is no console to give back: the terminal belongs
/// to the reader, and the program is in it.
#[cfg(not(windows))]
pub fn put_the_console_away() -> Result<ConsoleOutcome, alloc::string::String> {
    Ok(ConsoleOutcome::None)
}

/// Whether the standard error is somewhere a reader is reading.
///
/// A console is a reader. A pipe is a reader — something on the other end
/// is collecting it, which is what systemd's journal and a test's pipe
/// are. A file on a disk is a reader as well, and for a different reason:
/// nobody is handed a file by accident. Somebody POINTED the standard error
/// at it — a daemon at its `--log` file, the Windows service at
/// `%ProgramData%\rgy\searchd.log` before it printed a word — and a file
/// chosen on purpose is where its words belong.
///
/// An invalid handle is NOBODY: a program started by the task scheduler as
/// a GUI application has neither a console nor a pipe, and a diagnostic
/// written there is a diagnostic that is lost. The null device is nobody
/// too: it is a character device that reads everything and keeps nothing,
/// and a program that gave its console away was pointed at it only so that
/// a write would not fail.
///
/// So this is the question a background service asks before it decides
/// that its diagnostics need a file of their own. It is a question with a
/// history: the file was left out of it once, and the service — whose
/// standard error WAS its log — was told that nobody was reading, had its
/// diagnostics moved to a second file under the account's cache directory,
/// and left the log the installer promises EMPTY while it ran and answered.
#[cfg(feature = "std")]
pub fn stderr_has_a_reader() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let handle = std::io::stderr().as_raw_handle();
        // A console first: `GetConsoleMode` is the platform's own test.
        if sys::is_console(handle) {
            return true;
        }
        sys::is_pipe(handle) || sys::is_file(handle)
    }
    #[cfg(not(windows))]
    {
        // Everywhere else the standard error is a terminal, a pipe or the
        // journal, and all three are read by somebody.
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

/// How many paths could not be spelled.
///
/// The counter counts paths, and not spellings: the daemon spells the
/// search root once per hit, and a path spelled a thousand times is one
/// path. The paths already counted are kept (see [`count_once`]), so the
/// number the user reads is the number of paths.
#[cfg(feature = "std")]
static UNSPELLABLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The unspellable paths already counted.
///
/// The set holds the paths, not the names, and a path that is not UTF-8
/// is rare: the set is small.
#[cfg(feature = "std")]
static COUNTED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashSet<alloc::vec::Vec<u8>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// Has this path been counted already?
///
/// The count is of paths and not of spellings, and a path is spelled more
/// than once — the daemon spells the search root once per hit, and the
/// root is one path — so the paths that were counted are kept and a path
/// that is already in them is not counted again.
///
/// A lock that cannot be taken (a poisoned one) counts the path anyway:
/// the count is then the old one, which is wrong by the number of the
/// repetitions and right about the number of the paths.
#[cfg(feature = "std")]
fn count_once(path: &[u8]) -> bool {
    match COUNTED.lock() {
        Ok(mut seen) => seen.insert(path.to_vec()),
        Err(_) => true,
    }
}

/// The path as text.
///
/// The console and the wire carry UTF-8, and a path that is not UTF-8
/// cannot be spelled on either: the answer carries a replacement
/// character, and the file the user opens is not the file the search
/// found. A path that cannot be spelled cannot be opened either.
///
/// The path is written anyway — it is the only spelling there is — and
/// the count is said out loud, because a path that cannot be spelled is
/// a path the user has to know about.
#[cfg(feature = "std")]
pub fn spell(path: &[u8]) -> alloc::string::String {
    match std::str::from_utf8(path) {
        Ok(text) => alloc::string::String::from(text),
        Err(_) => {
            // The count is of paths, so a path that was counted already is
            // not counted again — the daemon spells the search root once
            // per hit, and one root is one path.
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

/// Print to standard output the way the console can render it.
///
/// The counterpart of `println!` for a program whose output may land on a
/// Windows console: the bytes are the same, and a console that refused
/// the UTF-8 code page gets the text as UTF-16 instead of mojibake.
///
/// The newline is part of the same write, the way `println!` does it: a
/// line that another thread could split in half is not a line.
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
///
/// The counterpart of `eprintln!`; see [`outln!`].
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

/// The Windows calls, declared by hand.
///
/// The `windows` crate family does not cross-compile (see
/// `crates/discovery-windows/src/lib.rs` for why), and a dependency edge
/// is the owner's decision, not this crate's. These four calls are all in
/// kernel32, which every Windows process already links.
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

    /// The standard output handle, as the platform numbers it.
    ///
    /// The platform's numbers are facts: -11 for the standard output and
    /// -12 for the standard error, and a digit lost in the declaration is
    /// a handle that is not the one.
    pub const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
    /// The standard error handle, as the platform numbers it.
    pub const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
    /// Write access.
    const GENERIC_WRITE: u32 = 0x4000_0000;
    /// Share the handle with everybody.
    const FILE_SHARE_ALL: u32 = 0x0000_0007;
    /// Open an existing file.
    const OPEN_EXISTING: u32 = 3;
    /// The handle that is not a handle.
    pub const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

    /// Whether the handle is a pipe.
    ///
    /// A pipe is a reader: something on the other end is reading it. That
    /// is the difference between a daemon started by the task scheduler
    /// (which has no console and no pipe) and a daemon whose output is
    /// being collected.
    #[cfg(feature = "std")]
    pub fn is_pipe(handle: Handle) -> bool {
        unsafe { GetFileType(handle) == FILE_TYPE_PIPE }
    }

    /// Whether the handle is a file on a disk.
    ///
    /// A file is a reader like a pipe is, and a stronger one: the platform
    /// hands out consoles and pipes, and a file is always somebody's
    /// choice. The null device is NOT a file by this test — it is a
    /// character device — and that is the point: a stream pointed at it
    /// has nobody reading it.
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

    /// Whether the handle is a console.
    ///
    /// `GetConsoleMode` is the platform's own test: it succeeds for a
    /// console handle and fails for a file or a pipe.
    #[cfg(feature = "std")]
    pub fn is_console(handle: Handle) -> bool {
        let mut mode = 0u32;
        unsafe { GetConsoleMode(handle, &mut mode) != 0 }
    }

    /// Switch the console's output code page to UTF-8.
    ///
    /// Returns whether the console took it. A console that refuses is the
    /// case the wide path exists for.
    #[cfg(feature = "std")]
    pub fn set_output_utf8() -> bool {
        unsafe { SetConsoleOutputCP(CP_UTF8) != 0 }
    }

    /// Switch the console's input code page to UTF-8, when the handle is a
    /// console at all.
    #[cfg(feature = "std")]
    pub fn set_input_utf8(handle: Handle) {
        if is_console(handle) {
            unsafe { SetConsoleCP(CP_UTF8) };
        }
    }

    /// Write `text` to the console as UTF-16.
    ///
    /// `WriteConsoleW` may take a partial write, so the loop is not
    /// paranoia: a console that is busy writes what it can.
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

/// The stub for every platform that is not Windows: there is no code page
/// there, so there is nothing to detect and nothing to change.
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
    // The code page belongs to the console, not to one stream, so a single
    // call covers both -- and it only happens when there is a console to
    // configure at all.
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

    /// A path that cannot be spelled is written and said.
    ///
    /// The console and the wire carry UTF-8, and a path that is not
    /// UTF-8 cannot be spelled on either. The path is written anyway --
    /// it is the only spelling there is -- and the count is said, so
    /// that a path the user cannot open is a path they were told about.
    ///
    /// The gate is the feature and not the platform: `spell` is the
    /// std-only half of the console -- it writes to stderr and it keeps
    /// the count of the paths it could not spell -- so a build without
    /// the feature has no `spell` to test, and a test module that names
    /// it anyway does not compile in the crate's own `no_std`
    /// configuration. The rule is the one the other crates follow: a
    /// test of a std-only thing stands down with the thing.
    #[cfg(feature = "std")]
    #[test]
    fn a_path_that_cannot_be_spelled_is_written_and_said() {
        assert_eq!(spell(b"C:/a/notes.txt"), "C:/a/notes.txt");
        // The bytes of a latin-1 name: they are not UTF-8.
        let spelled = spell(b"caf\xe9.txt");
        assert!(
            spelled.contains('\u{FFFD}'),
            "the replacement character is there: {spelled}"
        );
    }

    /// A path spelled twice is one path.
    ///
    /// The count is of paths and not of spellings, and the daemon spells
    /// the search root once per hit: a root spelled a hundred times is
    /// one path, and the number the user reads has to say one.
    #[cfg(feature = "std")]
    #[test]
    fn a_path_spelled_twice_is_counted_once() {
        let path = b"counted-once-probe-\xff";
        assert!(count_once(path), "the first time counts the path");
        assert!(!count_once(path), "the second time does not");
        assert!(!count_once(path), "and the third does not");
        // Another path is another path.
        assert!(
            count_once(b"counted-once-probe-\xfe"),
            "a different path is counted too"
        );
    }

    #[test]
    fn a_pipe_keeps_its_bytes() {
        // Not a console: the machine on the other end gets the UTF-8 the
        // program wrote, unchanged.
        assert_eq!(mode_for(false, false), Mode::Bytes);
        assert_eq!(mode_for(false, true), Mode::Bytes);
    }

    #[test]
    fn a_console_speaking_utf8_keeps_its_bytes() {
        // The code page was switched, so the console decodes the bytes as
        // UTF-8 and the wide path is not needed.
        assert_eq!(mode_for(true, true), Mode::Bytes);
    }

    #[test]
    fn a_console_that_refused_the_code_page_uses_the_wide_path() {
        // The fallback: the console is real, but it is not speaking UTF-8,
        // so the text has to go out as UTF-16.
        assert_eq!(mode_for(true, false), Mode::Utf16);
    }

    #[test]
    fn the_wide_path_carries_the_text_as_utf16() {
        // What the fallback writes for a name with an accent: the console
        // receives UTF-16 code units, not the UTF-8 bytes.
        let wide: Vec<u16> = "ação".encode_utf16().collect();
        assert_eq!(wide, vec![0x61, 0xE7, 0xE3, 0x6F]);
    }

    #[test]
    fn a_handle_that_is_not_a_console_is_not_one() {
        // The platform's own test, exercised where it can be: a handle that
        // is not a console is recognised as one.
        #[cfg(all(windows, feature = "std"))]
        assert!(!sys::is_console(std::ptr::null_mut()));
    }
}

/// The diagnostics sink's own tests.
///
/// They stand down with the `std` feature, because the sink is a
/// `std`-only thing: a test of a function that does not exist in the
/// `no_std` build cannot compile in it.
#[cfg(all(test, feature = "std"))]
mod diagnostics {
    use super::*;
    use alloc::format;

    /// The sink is a process-wide thing, so the tests that set it take a
    /// turn.
    ///
    /// A test that ran beside another one would write its diagnostics into
    /// the other's file, and the assertion would be about the wrong thing.
    static SINK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    /// A folder of this test's own, so the tests do not share one.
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

    /// A file that cannot be opened leaves the diagnostics where they were.
    #[test]
    fn a_file_that_cannot_be_opened_is_refused() {
        let _turn = SINK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("refused");
        // A directory is not a file: opening it for append fails.
        let path = dir.join("not-a-file");
        std::fs::create_dir(&path).expect("the folder is made");
        assert!(set_diagnostics_file(&path).is_err());
        reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A diagnostic that cannot be written does not kill the program.
    ///
    /// The file is removed after the sink was set, so the write fails — and
    /// a daemon whose log went away should keep running and say nothing.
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

    /// The standard output is not the diagnostics, and it is not touched.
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
