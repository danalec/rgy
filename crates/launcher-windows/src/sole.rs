// SPDX-License-Identifier: AGPL-3.0-only

//! Single-instance session guard via a `Local\` named mutex.
//!
//! Claimed before creating the window so a second start waits briefly for the
//! first window and asks it to show itself instead of starting a duplicate
//! hook/tray/window. (Measured 2026-11-04: duplicate hooks broke hotkeys.)

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::win::*;
use crate::window;

const NAME: &str = "Local\\rgy-rgxy-launcher";
const PATIENCE_MS: u32 = 2000;
const STEP_MS: u32 = 50;

/// Result of attempting to acquire the session mutex.
#[derive(Debug)]
pub enum Taken {
    First(Sole),
    Other,
    /// Mutex creation failed; the launcher proceeds rather than refusing to start.
    Unknown(String),
}

/// Owned handle to the session mutex (released on drop).
#[derive(Debug)]
pub struct Sole {
    handle: HANDLE,
}

/// Clear `GetLastError` before calling `create` and return `(handle, last_error)`.
/// Win32 does not guarantee `CreateMutexW` resets last error on success, so a stale
/// `ERROR_ALREADY_EXISTS` (183) would otherwise make the first instance exit.
fn claim(name: &[u16], create: impl Fn(&[u16]) -> HANDLE) -> (HANDLE, DWORD) {
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let handle = create(name);
        (handle, GetLastError())
    }
}

impl Sole {
    pub fn take() -> Taken {
        Sole::take_named(NAME)
    }

    pub(crate) fn take_named(name: &str) -> Taken {
        let name = wide(name);
        // SAFETY: `name` is NUL-terminated UTF-16 with default attributes; handle is checked below.
        let (handle, code) = claim(&name, |n| unsafe {
            CreateMutexW(core::ptr::null(), 1, n.as_ptr())
        });
        if handle.is_null() {
            return Taken::Unknown(format!(
                "the launcher's own name could not be taken ({code})"
            ));
        }
        if code == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
            }
            return Taken::Other;
        }
        Taken::First(Sole { handle })
    }

    pub fn release(self) {
        drop(self);
    }
}

impl Drop for Sole {
    fn drop(&mut self) {
        // SAFETY: the handle came from `CreateMutexW` and was never
        // given to anyone else.
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

/// Poll up to `PATIENCE_MS` for the existing launcher window and ask it to show.
pub fn ask_the_running_one_to_show() -> bool {
    let mut waited = 0;
    loop {
        if let Some(hwnd) = window::find_window() {
            window::ask_to_show(hwnd);
            return true;
        }
        if waited >= PATIENCE_MS {
            return false;
        }
        // SAFETY: the wait is the platform's own, and it does not hold
        // anything the platform needs.
        unsafe {
            Sleep(STEP_MS);
        }
        waited += STEP_MS;
    }
}

/// Ask the running launcher window to toggle open/closed (`--toggle`).
pub fn ask_the_running_one_to_toggle() -> bool {
    let mut waited = 0;
    loop {
        if let Some(hwnd) = window::find_window() {
            window::ask_to_toggle(hwnd);
            return true;
        }
        if waited >= PATIENCE_MS {
            return false;
        }
        // SAFETY: the wait is the platform's own.
        unsafe {
            Sleep(STEP_MS);
        }
        waited += STEP_MS;
    }
}

/// Ask the running launcher window to open and import a `.tabfilter` file.
pub fn ask_the_running_one_to_open_tabfilter(path: &str) -> bool {
    let mut waited = 0;
    loop {
        if let Some(hwnd) = window::find_window() {
            return window::ask_to_open_tabfilter(hwnd, path);
        }
        if waited >= PATIENCE_MS {
            return false;
        }
        // SAFETY: the wait is the platform's own.
        unsafe {
            Sleep(STEP_MS);
        }
        waited += STEP_MS;
    }
}

/// A UTF-16 string with a NUL, for the calls that take one.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_is_one_launchers_at_a_time() {
        let name = "Local\\rgy-rgxy-launcher-sole-test";

        let first = Sole::take_named(name);
        assert!(
            matches!(first, Taken::First(_)),
            "the first start takes the name"
        );

        let second = Sole::take_named(name);
        assert!(
            matches!(second, Taken::Other),
            "a start beside the launcher is the second one"
        );

        drop(first);

        let third = Sole::take_named(name);
        assert!(
            matches!(third, Taken::First(_)),
            "a launcher that is gone is a launcher that can be started"
        );
    }

    #[test]
    fn a_stale_already_exists_does_not_make_the_first_launcher_second() {
        let name = "Local\\rgy-rgxy-launcher-sole-stale-error-test";
        // SAFETY: only modifies thread-local last error.
        unsafe {
            SetLastError(ERROR_ALREADY_EXISTS);
        }
        let taken = Sole::take_named(name);
        assert!(
            matches!(taken, Taken::First(_)),
            "the name is free: a stale last error is not a second launcher"
        );
    }

    /// Simulates a Win32 call that leaves `GetLastError()` untouched on success.
    #[test]
    fn the_claim_clears_a_stale_last_error_before_the_call() {
        // SAFETY: only modifies thread-local last error.
        unsafe {
            SetLastError(ERROR_ALREADY_EXISTS);
        }
        let (_, code) = claim(&[0], |_| core::ptr::null_mut());
        assert_eq!(
            code, ERROR_SUCCESS,
            "the stale error was cleared before the call"
        );
    }
}
