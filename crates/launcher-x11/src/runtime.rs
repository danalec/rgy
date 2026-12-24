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
mod tests {
    use super::*;

    #[test]
    fn wayland_activation_token_is_one_shot_and_rejects_invalid() {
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
        set_wayland_paste_cache(Some(b"hello".to_vec()));
        assert_eq!(
            take_wayland_paste_cache().as_deref(),
            Some(b"hello".as_slice())
        );
        assert_eq!(take_wayland_paste_cache(), None);
    }
}
