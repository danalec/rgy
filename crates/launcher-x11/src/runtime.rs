// SPDX-License-Identifier: AGPL-3.0-only

//! Shared process-wide state for the resident launcher window.
//!
//! Uses atomics and [`Spin`] (`no_std`); worker threads only ever write to the
//! non-blocking wake pipe, never touching the display connection directly.

use alloc::vec::Vec;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU64, Ordering};

use crate::hotkey::Spin;
use crate::x;

static DISPLAY: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
static ROOT: AtomicU64 = AtomicU64::new(0);
static WINDOW: AtomicU64 = AtomicU64::new(0);
static WAKE_READ: AtomicI32 = AtomicI32::new(-1);
static WAKE_WRITE: AtomicI32 = AtomicI32::new(-1);
static SOLE_LISTEN: AtomicI32 = AtomicI32::new(-1);
static WAYLAND_ACTIVE: AtomicBool = AtomicBool::new(false);
static WAYLAND_COPY_PENDING: AtomicBool = AtomicBool::new(false);
/// One-shot NUL-terminated `XDG_ACTIVATION_TOKEN` minted on Wayland before spawning apps.
static WAYLAND_ACTIVATION_TOKEN: Spin<Vec<u8>> = Spin::new(Vec::new());
/// One-shot incoming `XDG_ACTIVATION_TOKEN` received from a portal, tray host, or `--toggle` peer.
static WAYLAND_INCOMING_ACTIVATION_TOKEN: Spin<Vec<u8>> = Spin::new(Vec::new());
/// One-shot clipboard payload prefetched natively via `wl_data_offer::RECEIVE` or local ownership.
static WAYLAND_PASTE_CACHE: Spin<Option<Vec<u8>>> = Spin::new(None);

/// Install the machine state of the session's one launcher.
pub(crate) fn install(
    display: *mut c_void,
    root: u64,
    window: u64,
    wake_read: c_int,
    wake_write: c_int,
) {
    DISPLAY.store(display, Ordering::Release);
    ROOT.store(root, Ordering::Release);
    WINDOW.store(window, Ordering::Release);
    WAKE_READ.store(wake_read, Ordering::Release);
    WAKE_WRITE.store(wake_write, Ordering::Release);
}

/// The X connection, or null when the window has not been made.
pub(crate) fn display() -> *mut c_void {
    DISPLAY.load(Ordering::Acquire)
}

/// The root window.
pub(crate) fn root() -> u64 {
    ROOT.load(Ordering::Acquire)
}

/// The launcher's own window.
pub(crate) fn window() -> u64 {
    WINDOW.load(Ordering::Acquire)
}

/// The read end of the wake pipe, for the event loop's `poll`.
pub(crate) fn wake_read_fd() -> c_int {
    WAKE_READ.load(Ordering::Acquire)
}

pub(crate) fn set_sole_listen(fd: c_int) {
    SOLE_LISTEN.store(fd, Ordering::Release);
}

#[allow(dead_code)]
pub(crate) fn sole_listen_fd() -> c_int {
    SOLE_LISTEN.load(Ordering::Acquire)
}

pub(crate) fn install_wayland(wake_read: c_int, wake_write: c_int) {
    DISPLAY.store(core::ptr::null_mut(), Ordering::Release);
    ROOT.store(0, Ordering::Release);
    WINDOW.store(1, Ordering::Release);
    WAKE_READ.store(wake_read, Ordering::Release);
    WAKE_WRITE.store(wake_write, Ordering::Release);
    WAYLAND_ACTIVE.store(true, Ordering::Release);
    WAYLAND_COPY_PENDING.store(false, Ordering::Release);
}

pub(crate) fn is_wayland_active() -> bool {
    WAYLAND_ACTIVE.load(Ordering::Acquire)
}

pub(crate) fn mark_wayland_copy_pending() {
    WAYLAND_COPY_PENDING.store(true, Ordering::Release);
}

pub(crate) fn take_wayland_copy_pending() -> bool {
    WAYLAND_COPY_PENDING.swap(false, Ordering::AcqRel)
}

pub(crate) fn set_wayland_activation_token(token: &str) {
    if token.is_empty() || token.bytes().any(|b| b == 0) {
        return;
    }
    let mut bytes = Vec::with_capacity(token.len() + 1);
    bytes.extend_from_slice(token.as_bytes());
    bytes.push(0);
    *WAYLAND_ACTIVATION_TOKEN.lock().get() = bytes;
}

pub(crate) fn take_wayland_activation_token() -> Option<Vec<u8>> {
    let mut guard = WAYLAND_ACTIVATION_TOKEN.lock();
    let buf = guard.get();
    if buf.is_empty() {
        None
    } else {
        Some(core::mem::take(buf))
    }
}

pub fn set_wayland_incoming_activation_token(token: &str) {
    if token.is_empty() || token.bytes().any(|b| b == 0) {
        return;
    }
    let mut bytes = Vec::with_capacity(token.len());
    bytes.extend_from_slice(token.as_bytes());
    *WAYLAND_INCOMING_ACTIVATION_TOKEN.lock().get() = bytes;
}

pub(crate) fn take_wayland_incoming_activation_token() -> Option<alloc::string::String> {
    let mut guard = WAYLAND_INCOMING_ACTIVATION_TOKEN.lock();
    let buf = guard.get();
    if buf.is_empty() {
        None
    } else {
        alloc::string::String::from_utf8(core::mem::take(buf)).ok()
    }
}

pub(crate) fn set_wayland_paste_cache(bytes: Option<Vec<u8>>) {
    *WAYLAND_PASTE_CACHE.lock().get() = bytes;
}

pub(crate) fn take_wayland_paste_cache() -> Option<Vec<u8>> {
    WAYLAND_PASTE_CACHE.lock().get().take()
}

pub(crate) fn clear() {
    DISPLAY.store(core::ptr::null_mut(), Ordering::Release);
    ROOT.store(0, Ordering::Release);
    WINDOW.store(0, Ordering::Release);
    WAKE_READ.store(-1, Ordering::Release);
    WAKE_WRITE.store(-1, Ordering::Release);
    SOLE_LISTEN.store(-1, Ordering::Release);
    WAYLAND_ACTIVE.store(false, Ordering::Release);
    WAYLAND_COPY_PENDING.store(false, Ordering::Release);
    WAYLAND_ACTIVATION_TOKEN.lock().get().clear();
    WAYLAND_INCOMING_ACTIVATION_TOKEN.lock().get().clear();
    *WAYLAND_PASTE_CACHE.lock().get() = None;
}

/// Wake the event loop from another thread via the non-blocking self-pipe.
pub(crate) fn wake() -> bool {
    let fd = WAKE_WRITE.load(Ordering::Acquire);
    if fd < 0 {
        return false;
    }
    let byte = 1u8;
    // SAFETY: `fd` is a valid non-blocking pipe write end installed by the window.
    unsafe { x::write(fd, (&raw const byte).cast::<c_void>(), 1) >= 0 }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The tests that set or take the runtime's one-shot state take turns:
    /// the activation token and the paste cache are one each for the whole
    /// process, and two tests that each need to know who took them run at
    /// the same time. MEASURED on the CachyOS box on 2026-12-25: run side
    /// by side, the terminal's action took the token another test had
    /// just set, and that test's child got none.
    ///
    /// [`clear`] empties both, so a test that clears the runtime is on the
    /// turn as well — through [`clear_in_a_test`], which is the only way a
    /// test clears.
    pub(crate) static THE_TOKEN_TURNS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The turn, for a test that is about to touch that state.
    ///
    /// A poisoned turn is still the turn: one test's panic must not fail
    /// the two waiting behind it. MEASURED on the CachyOS box on
    /// 2026-12-26: a token read empty, and the two others then answered
    /// `PoisonError` and said nothing about themselves.
    pub(crate) fn the_turn() -> std::sync::MutexGuard<'static, ()> {
        THE_TOKEN_TURNS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// [`clear`] for a test, on the turn.
    ///
    /// `clear` empties the activation token and the paste cache too, so a
    /// test that clears the runtime while another holds a token it just
    /// set leaves that test with none. MEASURED on the CachyOS box on
    /// 2026-12-26, in the whole workspace's suite under its load: the
    /// hotkey test's clear landed between another test's setting
    /// `token-42` and its reading it, and that test's child got `token=`.
    pub(crate) fn clear_in_a_test() {
        let _turn = the_turn();
        clear();
    }

    /// A test's clear waits for the turn, so it cannot take the token out
    /// from under the test that holds it.
    #[test]
    fn a_tests_clear_waits_for_the_turn() {
        let turn = the_turn();
        set_wayland_activation_token("held-42");
        let clearer = std::thread::spawn(clear_in_a_test);
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(
            !clearer.is_finished(),
            "the clear is still waiting for the turn"
        );
        assert_eq!(
            WAYLAND_ACTIVATION_TOKEN.lock().get().as_slice(),
            b"held-42\0",
            "the token is where it was set"
        );
        drop(turn);
        clearer.join().unwrap();
        assert!(
            WAYLAND_ACTIVATION_TOKEN.lock().get().is_empty(),
            "and the clear took it once the turn was given"
        );
    }

    #[test]
    fn wayland_activation_token_is_one_shot_and_rejects_invalid() {
        let _turn = the_turn();
        let _ = take_wayland_activation_token();
        set_wayland_activation_token("");
        assert_eq!(take_wayland_activation_token(), None);
        set_wayland_activation_token("bad\0tok");
        assert_eq!(take_wayland_activation_token(), None);

        set_wayland_activation_token("cosmic-tok-42");
        assert_eq!(
            take_wayland_activation_token().as_deref(),
            Some(b"cosmic-tok-42\0".as_slice())
        );
        assert_eq!(take_wayland_activation_token(), None);
    }

    #[test]
    fn wayland_paste_cache_is_one_shot() {
        let _turn = the_turn();
        set_wayland_paste_cache(Some(b"hello".to_vec()));
        assert_eq!(
            take_wayland_paste_cache().as_deref(),
            Some(b"hello".as_slice())
        );
        assert_eq!(take_wayland_paste_cache(), None);
    }
}
