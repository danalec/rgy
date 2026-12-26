// SPDX-License-Identifier: AGPL-3.0-only

//! The global hotkey on X11: passive grabs on the root window.
//!
//! X11 has two shapes of global key, and both are installed with
//! [`XGrabKey`](crate::x::XGrabKey) on the **root** window, not on a
//! window of the launcher's own — a passive grab is the one mechanism
//! that sees a key no matter which window has the focus. The `hwnd` the
//! Windows backend hands to `install` is therefore ignored here: on X11
//! the grab belongs to the root, and the launcher's own window is only
//! used to tell a grabbed root event from an event it received itself.
//!
//! The two shapes are:
//!
//! - **Double tap** ([`Hook`]): a lone modifier pressed twice inside a
//!   window of milliseconds. `XGrabKey` cannot express "a modifier on
//!   its own" the way a registered hotkey wants one, so the left and
//!   right keysyms of the modifier are grabbed with no modifier mask and
//!   [`rgy_launcher::DoubleCtrl`] — the model's own state machine, the
//!   one the Windows hook uses — decides whether two presses were the
//!   gesture. The X event is replayed with `ReplayKeyboard` so the
//!   user's Ctrl still reaches the window they were typing in.
//! - **Combo** ([`Combo`]): modifiers held with one key. The settings
//!   carry Windows `MOD_*` bits and a virtual-key code; the pure
//!   functions [`combo_mask`] and [`combo_keysym`] translate them into
//!   X11 masks and keysyms, and the grab is the ordinary one.
//!
//! Only one arm is installed at a time, so the state is one `Arm` behind
//! one spinlock. [`on_key_press`] is called by the window pump for
//! **every** `KeyPress`; it is the decision, not the grab.
//!
//! # `no_std`
//!
//! `alloc`, `core` and the [`crate::x`] seam. The lock is an atomic flag
//! over an `UnsafeCell`, the same shape as `launcher-windows`' `Spin`:
//! the state is three words long, the section never blocks, and a `Mutex`
//! would need `std`. The translation functions are pure and tested on
//! the host that cannot open a display.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicBool, Ordering};

use rgy_launcher::DoubleCtrl;
use rgy_launcher::settings::{TapKey, mods};

use crate::types::Event;
use crate::{decode, runtime, x};

/// A lock for one small piece of global state.
///
/// The lock is taken for a section that never blocks and never calls
/// back into the code that holds it, so the spin ends on the first try.
/// It is `pub(crate)` because `tray` and `actions` keep one global each
/// of their own and there is no reason for three copies of the same
/// lock in one crate.
pub(crate) struct Spin<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

/// The guard a [`Spin`] hands out; dropping it releases the lock.
pub(crate) struct Guard<'a, T> {
    spin: &'a Spin<T>,
}

impl<T> Spin<T> {
    /// A lock over `value`.
    pub(crate) const fn new(value: T) -> Spin<T> {
        Spin {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Take the lock.
    pub(crate) fn lock(&self) -> Guard<'_, T> {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Guard { spin: self }
    }
}

impl<T> Guard<'_, T> {
    /// The value, with the lock held.
    pub(crate) fn get(&mut self) -> &mut T {
        // SAFETY: the lock is held, and it is held by one thread at a time.
        unsafe { &mut *self.spin.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.spin.locked.store(false, Ordering::Release);
    }
}

// SAFETY: the lock is what makes the value reachable from more than one
// thread, and it is taken before the value is touched.
unsafe impl<T: Send> Sync for Spin<T> {}

/// Which shape of hotkey is armed, and the state it needs.
enum Arm {
    /// Nothing is armed.
    None,
    /// A lone modifier tapped twice.
    Tap {
        /// The modifier the gesture watches.
        key: TapKey,
        /// The model's own double-tap state machine.
        machine: DoubleCtrl,
        /// The keycodes that were grabbed, for `Drop` to ungrab.
        codes: Vec<u8>,
    },
    /// Modifiers held with one key.
    Combo {
        /// The X11 modifier mask.
        mask: u32,
        /// The keysym of the key that completes the combo.
        keysym: u64,
        /// The grabbed keycode, for `Drop` to ungrab.
        code: u8,
    },
}

/// The one arm, shared by the pump and the guards.
static ARM: Spin<Arm> = Spin::new(Arm::None);

/// The left and right keysyms of a modifier.
///
/// X11 reports one idea three ways — a generic key and a left and a
/// right one — and the gesture answers to whichever of them the user's
/// hand found. Pure, so the set can be asserted without a display.
fn tap_keysyms(key: TapKey) -> [u64; 2] {
    // `KeySym`/`c_ulong` is `u64` on the LP64 Linux ABI this seam is
    // pinned to (see `x.rs`'s compile-time layout assertions), so the
    // constants need no cast to fit `[u64; 2]`.
    match key {
        TapKey::Ctrl => [x::XK_Control_L, x::XK_Control_R],
        TapKey::Alt => [x::XK_Alt_L, x::XK_Alt_R],
        TapKey::Shift => [x::XK_Shift_L, x::XK_Shift_R],
    }
}

/// Translate the settings' Windows `MOD_*` bits into an X11 mask.
///
/// `MOD_ALT` is Mod1 on X11, `MOD_CONTROL` is Control, `MOD_SHIFT` is
/// Shift and `MOD_WIN` is Mod4. Pure: a translation table between two
/// spellings of a fact is a table that can be tested.
pub fn combo_mask(modifiers: u8) -> u32 {
    let mut mask = 0u32;
    if modifiers & mods::ALT != 0 {
        mask |= x::Mod1Mask;
    }
    if modifiers & mods::CONTROL != 0 {
        mask |= x::ControlMask;
    }
    if modifiers & mods::SHIFT != 0 {
        mask |= x::ShiftMask;
    }
    if modifiers & mods::WIN != 0 {
        mask |= x::Mod4Mask;
    }
    mask
}

/// Translate a Windows virtual-key code into an X11 keysym.
///
/// The common keys are named; `F1..F12` are `0xffbe + (n - 1)`; digits
/// and letters are their Latin-1 keysyms (letters use the unshifted,
/// lower-case spelling — `XKeysymToKeycode` finds the same physical key
/// for either case); and an unlisted OEM code falls back to its byte
/// value, which is the honest answer for a code nobody named.
pub fn combo_keysym(key: u32) -> u64 {
    match key {
        0x20 => x::XK_space,
        0x0d => x::XK_Return,
        0x09 => x::XK_Tab,
        0x1b => x::XK_Escape,
        0x25 => x::XK_Left,
        0x26 => x::XK_Up,
        0x27 => x::XK_Right,
        0x28 => x::XK_Down,
        // XK_F1 is 0xffbe and XK_F12 is 0xffc9, one per VK code.
        code @ 0x70..=0x7b => (0xffbe + (code - 0x70)) as u64,
        code @ 0x30..=0x39 => code as u64,
        code @ 0x41..=0x5a => (code + 0x20) as u64,
        0xba => b';' as u64,
        0xbb => b'=' as u64,
        0xbc => b',' as u64,
        0xbd => b'-' as u64,
        0xbe => b'.' as u64,
        0xbf => b'/' as u64,
        0xc0 => b'`' as u64,
        0xdb => b'[' as u64,
        0xdc => b'\\' as u64,
        0xdd => b']' as u64,
        0xde => b'\'' as u64,
        code => (code as u8) as u64,
    }
}

const IGNORED_MOD_MASKS: [u32; 4] = [0, x::LockMask, x::Mod2Mask, x::LockMask | x::Mod2Mask];

/// The installed double-tap hotkey.
///
/// The guard owns the grabbed keycodes: `Drop` gives them back even if
/// [`reset`] has already cleared the arm.
pub struct Hook {
    codes: Vec<u8>,
}

impl Hook {
    /// Grab the left and right keysyms of `key` on the root window.
    ///
    /// `hwnd` is ignored: on X11 the grab is on the root, not a window.
    /// `pointer_mode` is `GrabModeAsync` and `keyboard_mode` is `GrabModeSync`
    /// with `owner_events = 0` so the root sees the key first and
    /// [`on_key_press`] replays it to the focused window via `ReplayKeyboard`.
    /// A grab the server refuses — another program holds the key — is an
    /// error that names the keysym and says so.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn install(_hwnd: *mut c_void, key: TapKey, window_ms: u32) -> Result<Hook, String> {
        let display = runtime::display();
        if display.is_null() {
            return Err("the X display is not open".to_string());
        }
        let root = runtime::root();
        let mut codes = Vec::new();
        for keysym in tap_keysyms(key) {
            let code = unsafe { x::XKeysymToKeycode(display, keysym) };
            if code == 0 {
                ungrab_all(display, root, &codes, 0);
                return Err(format!("the keysym {keysym:#x} has no key code"));
            }
            // Xlib queues a passive grab and answers `1`, whatever the server
            // will say: a grab has no reply. The refusal is read after the
            // round trip, in `grab_queued`.
            for extra in IGNORED_MOD_MASKS {
                unsafe {
                    x::XGrabKey(
                        display,
                        code as c_int,
                        extra,
                        root,
                        0,
                        x::GrabModeAsync,
                        x::GrabModeSync,
                    )
                };
            }
            if let Err(why) = grab_queued(display, keysym) {
                ungrab_all(display, root, &codes, 0);
                ungrab_all(display, root, &[code], 0);
                return Err(why);
            }
            codes.push(code);
        }
        *ARM.lock().get() = Arm::Tap {
            key,
            machine: DoubleCtrl::with_window(window_ms as u64),
            codes: codes.clone(),
        };
        unsafe {
            x::XFlush(display);
        }
        Ok(Hook { codes })
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        ungrab_all(runtime::display(), runtime::root(), &self.codes, 0);
        *ARM.lock().get() = Arm::None;
    }
}

/// The installed registered-combo hotkey.
pub struct Combo {
    code: u8,
    mask: u32,
}

impl Combo {
    /// Grab `modifiers` + `key` on the root window.
    ///
    /// `hwnd` is ignored for the same reason as [`Hook::install`]: the
    /// grab belongs to the root. The Windows `MOD_*` bits and virtual-key
    /// code are translated by [`combo_mask`] and [`combo_keysym`] before
    /// the grab is made.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn install(_hwnd: *mut c_void, modifiers: u8, key: u32) -> Result<Combo, String> {
        let display = runtime::display();
        if display.is_null() {
            return Err("the X display is not open".to_string());
        }
        let root = runtime::root();
        let mask = combo_mask(modifiers);
        let keysym = combo_keysym(key);
        let code = unsafe { x::XKeysymToKeycode(display, keysym as x::KeySym) };
        if code == 0 {
            return Err(format!("the keysym {keysym:#x} has no key code"));
        }
        for extra in IGNORED_MOD_MASKS {
            unsafe {
                x::XGrabKey(
                    display,
                    code as c_int,
                    mask | extra,
                    root,
                    0,
                    x::GrabModeAsync,
                    x::GrabModeAsync,
                )
            };
        }
        if let Err(why) = grab_queued(display, keysym) {
            ungrab_all(display, root, &[code], mask);
            return Err(why);
        }
        *ARM.lock().get() = Arm::Combo { mask, keysym, code };
        unsafe {
            x::XFlush(display);
        }
        Ok(Combo { code, mask })
    }
}

impl Drop for Combo {
    fn drop(&mut self) {
        ungrab_all(runtime::display(), runtime::root(), &[self.code], self.mask);
        *ARM.lock().get() = Arm::None;
    }
}

/// Give back a set of passive grabs and push the requests out.
fn ungrab_all(display: *mut c_void, root: u64, codes: &[u8], mask: u32) {
    if display.is_null() {
        return;
    }
    unsafe {
        for &code in codes {
            for extra in IGNORED_MOD_MASKS {
                x::XUngrabKey(display, code as c_int, mask | extra, root);
            }
        }
        x::XFlush(display);
    }
}

/// Read the server's answer to the grabs just queued.
///
/// A passive grab has no reply: Xlib queues it and answers `1`, and the
/// refusal — `BadAccess`, because another program holds the key — comes
/// back as an error on the connection's next round trip. The round trip
/// is made here, so the refusal is this call's answer and not an error the
/// pump meets later. MEASURED on a private Xvfb on the CachyOS box on
/// 2026-12-25: with another client holding `Ctrl+Space`, `Combo::install`
/// answered `Ok`, and the error then ended the process under Xlib's own
/// handler — a launcher whose whole purpose is to stay. `x::keep_errors`
/// keeps the error, and this reads it.
fn grab_queued(display: *mut c_void, keysym: u64) -> Result<(), String> {
    let before = x::grab_refusals();
    unsafe {
        x::XSync(display, 0);
    }
    if x::grab_refusals() == before {
        return Ok(());
    }
    Err(format!(
        "the key grab for keysym {keysym:#x} was refused: another program already holds the key"
    ))
}

/// Decide what a `KeyPress` means for the armed hotkey.
///
/// Called by the window pump for **every** `KeyPress`. The keysym comes
/// from `XLookupKeysym` at shift level 0.
///
/// For a Tap arm: when the keysym is the watched modifier and the event
/// came from the root grab (its window is not the launcher's own), the
/// event is replayed with `ReplayKeyboard` so the user's Ctrl still
/// works in the window they were typing in. Then the model's machine
/// is fed the event's timestamp; a completed pair is a Toggle. Any
/// other key interrupts the pair.
///
/// For a Combo arm: the modifier state must contain the whole mask and
/// the keysym must be the watched one.
pub(crate) fn on_key_press(ev: &x::XEvent) -> Option<Event> {
    let display = runtime::display();
    // `KeySym` and `Time` are `c_ulong` = `u64` on this ABI, so the
    // accessors hand `u64` straight to the model's machine.
    let keysym = unsafe { x::XLookupKeysym(ev, 0) };
    let time = x::ev_time(ev);
    let mut guard = ARM.lock();
    match guard.get() {
        Arm::Tap { key, machine, .. } => {
            let from_grab = x::ev_window(ev) != runtime::window();
            if from_grab {
                unsafe {
                    x::XAllowEvents(display, x::ReplayKeyboard, time);
                    x::XFlush(display);
                }
            }
            if decode::modifier_of(keysym) == Some(*key) {
                if from_grab && machine.press(time) {
                    return Some(Event::Toggle);
                }
                None
            } else {
                machine.interrupt();
                None
            }
        }
        Arm::Combo {
            mask,
            keysym: watched,
            ..
        } => {
            let state = x::ev_state(ev);
            if (state & *mask) == *mask && keysym == *watched {
                Some(Event::Toggle)
            } else {
                None
            }
        }
        Arm::None => None,
    }
}

/// Forget the armed hotkey, and give its grabs back.
///
/// Called by the window's `Drop`: after the window is gone there is no
/// pump to feed [`on_key_press`], and leaving an arm installed would
/// make a later press read a machine nobody owns. The arm keeps its own
/// record of what was grabbed, so `reset` releases it here too — a
/// Window whose guard was already dropped cannot leave a passive grab
/// on the root. An ungrab of a key that is no longer grabbed is a
/// harmless no-op, so this and the guards' own `Drop` may both run.
pub(crate) fn reset() {
    let mut guard = ARM.lock();
    {
        let arm = guard.get();
        match arm {
            Arm::Tap { codes, .. } => {
                ungrab_all(runtime::display(), runtime::root(), codes, 0);
            }
            Arm::Combo { mask, code, .. } => {
                ungrab_all(runtime::display(), runtime::root(), &[*code], *mask);
            }
            Arm::None => {}
        }
    }
    *guard.get() = Arm::None;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A private X server for a test that needs a display: `Xvfb`, on a
    /// display of its own, stopped when the guard is dropped.
    ///
    /// A grab's behaviour under a real server is the only honest proof of
    /// a grab, and a test must not touch the session the user is sitting
    /// at. A machine without `Xvfb` answers `None`, and the test that
    /// asked returns: nothing is proven there, and nothing is broken.
    #[cfg(target_os = "linux")]
    struct Xvfb {
        pid: c_int,
        /// The `DISPLAY` the process had, ending in its NUL: put back
        /// when the server goes.
        was: Vec<u8>,
    }

    /// A C string, made before a fork.
    #[cfg(target_os = "linux")]
    fn c_text(text: &str) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(text.len() + 1);
        bytes.extend_from_slice(text.as_bytes());
        bytes.push(0);
        bytes
    }

    /// The private display, opened for as long as the server was given
    /// to finish coming up.
    ///
    /// [`Xvfb::start`] asks whether the display answers with a connection
    /// it closes, and a server whose last client has gone away resets
    /// itself: MEASURED on the CachyOS box on 2026-12-26, with a C client
    /// that opened a private display, closed it and opened it again.
    /// Idle, the second open was answered after 33 to 39 ms — the reset
    /// is what it waited for. With every core busy, the second open
    /// failed 12 times out of 12, about a millisecond in. The server's
    /// own log held one re-initialisation of its screens for every client
    /// that left, and the same client with nothing closed before the
    /// second open was answered 12 times out of 12 under the same load.
    /// A desktop always has other clients; a server begun for a test has
    /// one, and it is the connection just closed. So the display is
    /// asked for again, and the caller keeps what opens: the first
    /// connection that stays is what makes the next one safe.
    #[cfg(target_os = "linux")]
    unsafe fn the_display_opens() -> *mut x::Display {
        let deadline = x::monotonic_ms().saturating_add(4000);
        loop {
            // SAFETY: the default display is asked for, and the answer is this thread's.
            let opened = unsafe { x::XOpenDisplay(core::ptr::null()) };
            if !opened.is_null() || x::monotonic_ms() >= deadline {
                return opened;
            }
            // SAFETY: no descriptor is named, so the call is a sleep.
            unsafe { x::poll(core::ptr::null_mut(), 0, 20) };
        }
    }

    #[cfg(target_os = "linux")]
    impl Xvfb {
        /// Whether the display answers: a connection to its socket is made
        /// and closed.
        ///
        /// The question cannot be an `open` of the socket file: MEASURED
        /// on the CachyOS box on 2026-12-25, the kernel answers `ENXIO`
        /// (6) to an `open` of a unix socket, present or not. A connection
        /// is refused until the server listens and answered after.
        ///
        /// On the server just begun that closed connection is the one
        /// that makes it reset itself ([`the_display_opens`] says how it
        /// was measured); on somebody's display it is one among many.
        fn answers(number: u32) -> bool {
            let mut addr = x::SockaddrUn {
                family: x::AF_UNIX as u16,
                path: [0u8; 108],
            };
            let path = c_text(&alloc::format!("/tmp/.X11-unix/X{number}"));
            let copied = path.len().min(addr.path.len());
            addr.path[..copied].copy_from_slice(&path[..copied]);
            // SAFETY: the address is as long as it says, and the descriptor is closed on every path.
            unsafe {
                let fd = x::socket(x::AF_UNIX, x::SOCK_STREAM | x::SOCK_CLOEXEC, 0);
                if fd < 0 {
                    return false;
                }
                let answers = x::connect(fd, &addr, (2 + copied) as u32) == 0;
                x::close(fd);
                answers
            }
        }

        fn start() -> Option<Xvfb> {
            // SAFETY: `getenv` answers a live string, and nothing on this thread changes it in between.
            let was = unsafe {
                let ptr = x::getenv(c"DISPLAY".as_ptr());
                if ptr.is_null() {
                    Vec::from([0u8])
                } else {
                    core::slice::from_raw_parts(ptr.cast::<u8>(), x::strlen(ptr) + 1).to_vec()
                }
            };
            for number in 141..200u32 {
                if Self::answers(number) {
                    // The display is somebody's.
                    continue;
                }
                let name = c_text(&alloc::format!(":{number}"));
                let screen = c_text("640x480x24");
                // Everything the child touches is made before the fork.
                let argv = [
                    c"Xvfb".as_ptr(),
                    name.as_ptr().cast(),
                    c"-screen".as_ptr(),
                    c"0".as_ptr(),
                    screen.as_ptr().cast(),
                    c"-nolisten".as_ptr(),
                    c"tcp".as_ptr(),
                    core::ptr::null(),
                ];
                // SAFETY: between the fork and the exec the child calls
                // nothing but `setsid`, `execvp` and `_exit`.
                let pid = unsafe {
                    let pid = x::fork();
                    if pid == 0 {
                        x::setsid();
                        x::execvp(c"Xvfb".as_ptr(), argv.as_ptr());
                        x::_exit(127);
                    }
                    pid
                };
                if pid < 0 {
                    return None;
                }
                let mut status: c_int = 0;
                let deadline = x::monotonic_ms().saturating_add(4000);
                let mut up = false;
                while x::monotonic_ms() < deadline {
                    if Self::answers(number) {
                        up = true;
                        break;
                    }
                    // SAFETY: `pid` is the child this function forked.
                    if unsafe { x::waitpid(pid, &mut status, x::WNOHANG) } == pid {
                        // It ended on its own: the display was somebody's.
                        break;
                    }
                    // SAFETY: no descriptors are named, so the call is a sleep.
                    unsafe { x::poll(core::ptr::null_mut(), 0, 20) };
                }
                if up {
                    // SAFETY: `name` is NUL-terminated.
                    unsafe { x::setenv(c"DISPLAY".as_ptr(), name.as_ptr().cast(), 1) };
                    return Some(Xvfb { pid, was });
                }
                // SAFETY: `pid` is the child this function forked — ended, or to be ended.
                unsafe {
                    x::kill(pid, x::SIGTERM);
                    x::waitpid(pid, &mut status, 0);
                }
            }
            None
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for Xvfb {
        fn drop(&mut self) {
            let mut status: c_int = 0;
            // SAFETY: `pid` is the server this guard started, and `was` ends in a NUL.
            unsafe {
                x::kill(self.pid, x::SIGTERM);
                x::waitpid(self.pid, &mut status, 0);
                x::setenv(c"DISPLAY".as_ptr(), self.was.as_ptr().cast(), 1);
            }
        }
    }

    /// A hotkey another program holds is a refusal, and the launcher stays.
    ///
    /// The grab is the server's to refuse — `XGrabKey(3)`: "on the same
    /// window, a BadAccess error results" — and the refusal is an ERROR on
    /// the connection, which Xlib's own handler answers by ending the
    /// process. MEASURED on a private Xvfb on the CachyOS box on
    /// 2026-12-25: with another client holding `Ctrl+Space`, the install
    /// answered `Ok`, and the error, met at the next round trip, ended the
    /// process with `X Error of failed request: BadAccess`. The error is
    /// kept now, and the install answers with the refusal by name.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_hotkey_another_program_holds_is_a_refusal_and_not_a_death() {
        let Some(server) = Xvfb::start() else {
            return;
        };
        // SAFETY: both connections are the private server's, and every call
        // below is made on this thread, in this order.
        unsafe {
            // The window installs this when it opens its display.
            x::keep_errors();
            let other = the_display_opens();
            assert!(!other.is_null(), "the private display opens");
            let mine = the_display_opens();
            assert!(!mine.is_null(), "and it opens twice");
            let root = x::XDefaultRootWindow(other);
            let code = x::XKeysymToKeycode(other, x::XK_space as x::KeySym) as c_int;
            assert!(code != 0, "Space has a key code");
            for extra in IGNORED_MOD_MASKS {
                x::XGrabKey(
                    other,
                    code,
                    x::ControlMask | extra,
                    root,
                    0,
                    x::GrabModeAsync,
                    x::GrabModeAsync,
                );
            }
            x::XSync(other, 0);
            crate::runtime::install(mine, root, 0, -1, -1);

            let held = Combo::install(core::ptr::null_mut(), mods::CONTROL, 0x20);
            assert!(
                matches!(&held, Err(why) if why.contains("another program already holds the key")),
                "a held key is refused by name; got {:?}",
                held.as_ref().err()
            );
            drop(held);
            // The round trip that met the error before: the process is here to make it.
            x::XSync(mine, 0);

            for extra in IGNORED_MOD_MASKS {
                x::XUngrabKey(other, code, x::ControlMask | extra, root);
            }
            x::XSync(other, 0);
            let taken = Combo::install(core::ptr::null_mut(), mods::CONTROL, 0x20);
            assert!(
                taken.is_ok(),
                "the same key is the launcher's once it is let go; got {:?}",
                taken.as_ref().err()
            );
            drop(taken);
            x::XSync(mine, 0);

            // On the token's turn: `clear` empties the activation token
            // too, and a test here once took it from under another
            // (`runtime::tests::clear_in_a_test` says when).
            crate::runtime::tests::clear_in_a_test();
            x::XCloseDisplay(other);
            x::XCloseDisplay(mine);
        }
        drop(server);
    }

    /// Space and Return are the two keys the settings name most often,
    /// and they are X11's own keysyms.
    #[test]
    fn the_common_keys_are_x11_keysyms() {
        assert_eq!(combo_keysym(0x20), x::XK_space);
        assert_eq!(combo_keysym(0x0d), x::XK_Return);
        assert_eq!(combo_keysym(0x09), x::XK_Tab);
        assert_eq!(combo_keysym(0x1b), x::XK_Escape);
    }

    /// The Windows `MOD_*` bits become the X11 masks, and two of them
    /// together are both bits.
    #[test]
    fn the_modifier_bits_become_x11_masks() {
        assert_eq!(
            combo_mask(mods::CONTROL | mods::SHIFT),
            x::ControlMask | x::ShiftMask
        );
        assert_eq!(combo_mask(mods::ALT), x::Mod1Mask);
        assert_eq!(combo_mask(mods::WIN), x::Mod4Mask);
        assert_eq!(combo_mask(0), 0);
    }

    /// F1 is 0xffbe and F12 is 0xffc9: twelve keys, no gap.
    #[test]
    fn the_function_keys_are_consecutive_keysyms() {
        assert_eq!(combo_keysym(0x70), 0xffbe);
        assert_eq!(combo_keysym(0x7b), 0xffc9);
    }

    /// Each modifier has a left and a right keysym, and the three sets
    /// do not overlap.
    #[test]
    fn tap_keysyms_are_the_left_and_right_of_the_modifier() {
        assert_eq!(
            tap_keysyms(TapKey::Ctrl),
            [x::XK_Control_L, x::XK_Control_R]
        );
        assert_eq!(tap_keysyms(TapKey::Alt), [x::XK_Alt_L, x::XK_Alt_R]);
        assert_eq!(tap_keysyms(TapKey::Shift), [x::XK_Shift_L, x::XK_Shift_R]);
        assert_ne!(tap_keysyms(TapKey::Ctrl)[0], tap_keysyms(TapKey::Alt)[0]);
    }

    /// The model's own machine: two presses inside the window fire
    /// once, and a different key in between breaks the pair. This is
    /// the exact decision `on_key_press` makes, without a display.
    #[test]
    fn two_presses_fire_once_and_another_key_interrupts() {
        let mut machine = DoubleCtrl::with_window(400);
        assert!(!machine.press(1000), "the first press is half a gesture");
        assert!(machine.press(1100), "the second press completes it");
        assert!(!machine.press(1200), "one window fires once");
        machine.interrupt();
        assert!(!machine.press(1300), "a letter in between breaks the pair");
        assert!(machine.press(1400), "and the next pair is a new one");
    }

    #[test]
    fn all_hotkey_preset_combos_translate_to_nonzero_x11_mask_and_keysym() {
        for preset in rgy_launcher::HOTKEY_PRESETS {
            if let rgy_launcher::Hotkey::Combo { modifiers, key } = preset.hotkey {
                assert_ne!(
                    combo_mask(modifiers),
                    0,
                    "preset {} produced empty X11 mask",
                    preset.label
                );
                assert_ne!(
                    combo_keysym(key),
                    0,
                    "preset {} produced zero X11 keysym",
                    preset.label
                );
            }
        }
    }
}
