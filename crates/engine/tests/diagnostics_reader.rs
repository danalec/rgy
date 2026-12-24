// SPDX-License-Identifier: AGPL-3.0-only

//! What counts as a reader of the standard error.
//!
//! The Windows service points its standard handles at its log before it
//! prints a word. The daemon then asks whether its standard error has a
//! reader before it decides to move the diagnostics to a file of their own,
//! and a log file on a disk IS a reader: it is the file somebody chose. The
//! question once said no to a file, so the service was told that nobody was
//! reading, its diagnostics were moved to a second file, and the log the
//! installer promises stayed empty while the service ran and answered.
//!
//! The test is a binary of its own because it swaps the process's standard
//! handle, and a handle swapped under another test's output is a race.

#![cfg(all(windows, feature = "std"))]

#[cfg(all(windows, feature = "std"))]
mod reader {
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;

    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> *mut core::ffi::c_void;
        fn SetStdHandle(which: u32, handle: *mut core::ffi::c_void) -> i32;
        fn CreatePipe(
            read: *mut *mut core::ffi::c_void,
            write: *mut *mut core::ffi::c_void,
            attributes: *const core::ffi::c_void,
            size: u32,
        ) -> i32;
        fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
    }

    /// The standard error, as the platform numbers it.
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;

    /// Point the standard error at `handle` for one question, and put the
    /// handle the process had back.
    fn ask_with<R>(handle: *mut core::ffi::c_void, ask: impl FnOnce() -> R) -> R {
        // SAFETY: the handle is saved and restored, and nothing else in
        // this process writes to the standard error meanwhile — this is the
        // only test in its binary.
        unsafe {
            let saved = GetStdHandle(STD_ERROR_HANDLE);
            assert_ne!(
                SetStdHandle(STD_ERROR_HANDLE, handle),
                0,
                "the standard error could not be pointed"
            );
            let answer = ask();
            SetStdHandle(STD_ERROR_HANDLE, saved);
            answer
        }
    }

    /// The reader of the standard error, by what the handle is.
    #[test]
    fn a_file_a_pipe_and_a_console_are_readers_and_nobody_else_is() {
        let has_a_reader = rgy_engine::console::stderr_has_a_reader;

        // The null device: a character device that reads everything and
        // keeps nothing. A program that gave its console away was pointed
        // at it only so that a write would not fail.
        let nul = File::open("NUL").unwrap();
        let nobody = ask_with(nul.as_raw_handle(), has_a_reader);
        assert!(
            !nobody,
            "the null device is not a reader: the diagnostics need a file of their own"
        );

        // An invalid handle: a program the task scheduler started as a GUI
        // application has no standard error to speak of.
        let invalid = ask_with(std::ptr::null_mut(), has_a_reader);
        assert!(!invalid, "an invalid handle is nobody");

        // A file on a disk: nobody is handed one by accident. The service's
        // log is one, and so is a daemon's `--log` file.
        let path = std::env::temp_dir().join(format!("rgy-reader-{}.log", std::process::id()));
        let file = File::create(&path).unwrap();
        let disk = ask_with(file.as_raw_handle(), has_a_reader);
        drop(file);
        let _ = std::fs::remove_file(&path);
        assert!(
            disk,
            "a file the standard error was pointed at is a reader: it is the one that was chosen"
        );

        // A pipe: something on the other end is collecting it.
        let mut read = std::ptr::null_mut();
        let mut write = std::ptr::null_mut();
        let made = unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) };
        assert_ne!(made, 0, "the anonymous pipe could not be made");
        let pipe = ask_with(write, has_a_reader);
        unsafe {
            CloseHandle(read);
            CloseHandle(write);
        }
        assert!(pipe, "a pipe is a reader");

        // Whatever this test was given — a console under a person, a pipe
        // under a runner — somebody is reading it.
        assert!(has_a_reader(), "the test's own standard error has a reader");
    }
}
