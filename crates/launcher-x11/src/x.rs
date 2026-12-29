// SPDX-License-Identifier: AGPL-3.0-only

//! Hand-declared Xlib (`dlopen("libX11.so.6")`) and libc FFI seam for Linux and FreeBSD.

// Preserve X11 C names and keep the full fixed-index symbol table resolved together.
#![allow(non_snake_case, non_camel_case_types)]
#![allow(non_upper_case_globals)]
#![allow(clippy::upper_case_acronyms)]
#![allow(dead_code)]

use core::ffi::{c_char, c_int, c_long, c_short, c_uchar, c_uint, c_ulong, c_ushort, c_void};
use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicI8, AtomicU64, Ordering};

// --- the platform's own types ------------------------------------------------

pub type Display = core::ffi::c_void;
pub type XID = core::ffi::c_ulong;
pub type Window = XID;
pub type Drawable = XID;
pub type Pixmap = XID;
pub type Atom = XID;
pub type Colormap = XID;
pub type Cursor = XID;
pub type Font = XID;
pub type Time = core::ffi::c_ulong;
pub type KeySym = core::ffi::c_ulong;
pub type KeyCode = core::ffi::c_uchar;
pub type GC = *mut core::ffi::c_void;
/// Opaque `Visual`; callers pass null to `XCreateWindow` to inherit the parent's visual.
pub type Visual = core::ffi::c_void;
pub type Bool = core::ffi::c_int;
pub type Status = core::ffi::c_int;
pub type XPointer = *mut core::ffi::c_char;

// Re-export platform-independent X11 protocol constants from `crate::keys`.
pub use crate::keys::*;

pub const CWBackPixel: c_ulong = 1 << 1;
pub const CWBorderPixel: c_ulong = 1 << 3;
pub const CWOverrideRedirect: c_ulong = 1 << 9;
pub const CWEventMask: c_ulong = 1 << 11;
pub const CWColormap: c_ulong = 1 << 13;
pub const CWCursor: c_ulong = 1 << 14;

pub const ZPixmap: c_int = 2;

pub const CopyFromParent: c_int = 0;
pub const InputOutput: c_int = 1;
pub const CurrentTime: Time = 0;
pub const GrabModeSync: c_int = 0;
pub const GrabModeAsync: c_int = 1;
pub const ReplayKeyboard: c_int = 2;
pub const PropModeReplace: c_int = 0;
pub const XA_STRING: Atom = 31;
pub const XA_ATOM: Atom = 4;
pub const XA_CARDINAL: Atom = 6;
pub const Success: c_int = 0;
/// An active grab's answers (`X.h`): taken, or the reason it was not.
pub const GrabSuccess: c_int = 0;
pub const AlreadyGrabbed: c_int = 1;
pub const GrabFrozen: c_int = 2;
pub const GrabInvalidTime: c_int = 3;
pub const GrabNotViewable: c_int = 4;
pub const None: XID = 0;
pub const RevertToParent: c_int = 2;
/// Monotonic milliseconds clock (`clock_gettime(CLOCK_MONOTONIC)`) for bounded event waits.
pub fn monotonic_ms() -> u64 {
    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: core::ffi::c_long,
    }
    #[cfg(target_os = "linux")]
    const CLOCK_MONOTONIC: c_int = 1;
    #[cfg(target_os = "freebsd")]
    const CLOCK_MONOTONIC: c_int = 4;
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    const CLOCK_MONOTONIC: c_int = 1;

    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { clock_gettime(CLOCK_MONOTONIC, (&mut ts as *mut Timespec).cast::<c_void>()) } == 0 {
        (ts.tv_sec.max(0) as u64)
            .saturating_mul(1000)
            .saturating_add((ts.tv_nsec.max(0) as u64) / 1_000_000)
    } else {
        0
    }
}

#[cfg(target_os = "linux")]
pub const SOL_SOCKET: c_int = 1;
#[cfg(target_os = "freebsd")]
pub const SOL_SOCKET: c_int = 0xffff;

pub const SCM_RIGHTS: c_int = 1;

#[cfg(target_os = "linux")]
pub const MSG_DONTWAIT: c_int = 0x40;
#[cfg(target_os = "freebsd")]
pub const MSG_DONTWAIT: c_int = 0x80;

#[cfg(target_os = "linux")]
pub const MSG_NOSIGNAL: c_int = 0x4000;
#[cfg(target_os = "freebsd")]
pub const MSG_NOSIGNAL: c_int = 0x20000;

#[cfg(target_os = "linux")]
pub const MSG_CMSG_CLOEXEC: c_int = 0x4000_0000;
#[cfg(target_os = "freebsd")]
pub const MSG_CMSG_CLOEXEC: c_int = 0x40000;

pub const PROT_READ: c_int = 1;
pub const PROT_WRITE: c_int = 2;
pub const MAP_SHARED: c_int = 1;
pub const MFD_CLOEXEC: c_uint = 1;

#[cfg(target_os = "linux")]
pub const O_RDWR: c_int = 2;
#[cfg(target_os = "freebsd")]
pub const O_RDWR: c_int = 2;
#[cfg(target_os = "linux")]
pub const O_CREAT: c_int = 0o100;
#[cfg(target_os = "freebsd")]
pub const O_CREAT: c_int = 0x200;
#[cfg(target_os = "linux")]
pub const O_EXCL: c_int = 0o200;
#[cfg(target_os = "freebsd")]
pub const O_EXCL: c_int = 0x800;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IoVec {
    pub iov_base: *mut c_void,
    pub iov_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MsgHdr {
    pub msg_name: *mut c_void,
    pub msg_namelen: u32,
    #[cfg(target_os = "freebsd")]
    pub _pad0: u32,
    pub msg_iov: *mut IoVec,
    #[cfg(target_os = "linux")]
    pub msg_iovlen: usize,
    #[cfg(target_os = "freebsd")]
    pub msg_iovlen: c_int,
    #[cfg(target_os = "freebsd")]
    pub _pad1: c_int,
    pub msg_control: *mut c_void,
    #[cfg(target_os = "linux")]
    pub msg_controllen: usize,
    #[cfg(target_os = "freebsd")]
    pub msg_controllen: u32,
    pub msg_flags: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CmsgHdr {
    #[cfg(target_os = "linux")]
    pub cmsg_len: usize,
    #[cfg(target_os = "freebsd")]
    pub cmsg_len: u32,
    pub cmsg_level: c_int,
    pub cmsg_type: c_int,
}

pub const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;

pub const POLLIN: i16 = 0x001;
pub const POLLOUT: i16 = 0x004;
pub const POLLERR: i16 = 0x008;
pub const POLLHUP: i16 = 0x010;
pub const AF_UNIX: c_int = 1;
pub const SOCK_STREAM: c_int = 1;
// `O_*` (pipe2) and `SOCK_*` (socket/accept4) differ on FreeBSD; keep both families separate.
#[cfg(target_os = "linux")]
pub const O_NONBLOCK: c_int = 0o4000;
#[cfg(target_os = "freebsd")]
pub const O_NONBLOCK: c_int = 0x0004;

/// `fcntl`'s two commands for a descriptor's status flags. MEASURED on
/// the CachyOS box on 2026-12-25 with the box's own headers and its own
/// compiler: 3 and 4 on Linux. FreeBSD's are read out of the `libc`
/// crate's own FreeBSD definitions (0.2.191), which say the same two
/// numbers; no FreeBSD machine has run this crate's tests.
pub const F_GETFL: c_int = 3;
pub const F_SETFL: c_int = 4;

/// The two answers a wait on a socket gives when nothing went wrong: a
/// signal came in between, and the socket would block. The first is 4 on
/// both hosts. The second — the one a non-blocking read or write gives
/// when the other end is not ready — is 11 on Linux (MEASURED on the
/// CachyOS box on 2026-12-25 with the box's own headers) and 35 on
/// FreeBSD (`libc` 0.2.191's definition).
pub const EINTR: c_int = 4;
#[cfg(target_os = "linux")]
pub const EAGAIN: c_int = 11;
#[cfg(target_os = "freebsd")]
pub const EAGAIN: c_int = 35;

/// `access`'s question "may the user run this?". MEASURED on the CachyOS
/// box on 2026-12-25 with the box's own `unistd.h`: 1 on Linux; the
/// `libc` crate's FreeBSD definition (0.2.191) says the same number.
pub const X_OK: c_int = 1;

/// The error the last platform call left. It is read where the call was,
/// before any other call can overwrite it.
#[cfg(target_os = "linux")]
pub fn last_error() -> c_int {
    // SAFETY: libc keeps one integer per thread for exactly this, and the
    // function does nothing but say where it is.
    unsafe { *__errno_location() }
}

/// The error the last platform call left (FreeBSD's name for it).
#[cfg(target_os = "freebsd")]
pub fn last_error() -> c_int {
    // SAFETY: as on Linux: one integer per thread, and nothing else done.
    unsafe { *__error() }
}

#[cfg(target_os = "linux")]
pub const O_CLOEXEC: c_int = 0o2000000;
#[cfg(target_os = "freebsd")]
pub const O_CLOEXEC: c_int = 0x0010_0000;

#[cfg(target_os = "linux")]
pub const SOCK_CLOEXEC: c_int = 0o2000000;
#[cfg(target_os = "freebsd")]
pub const SOCK_CLOEXEC: c_int = 0x1000_0000;

#[cfg(target_os = "linux")]
pub const SOCK_NONBLOCK: c_int = 0o4000;
#[cfg(target_os = "freebsd")]
pub const SOCK_NONBLOCK: c_int = 0x2000_0000;

pub const WNOHANG: c_int = 1;
pub const SIG_IGN: usize = 1;
/// `SIGTERM`, which asks a process to end: 15 on both hosts.
pub const SIGTERM: c_int = 15;
/// Linux's `SO_PEERCRED`: who is on the other end of a connected socket,
/// as the kernel saw it at the connect. MEASURED on the CachyOS box on
/// 2026-12-25, from the box's own `asm-generic/socket.h`.
#[cfg(target_os = "linux")]
pub const SO_PEERCRED: c_int = 17;
#[cfg(target_os = "linux")]
pub const SIGCHLD: c_int = 17;
#[cfg(target_os = "freebsd")]
pub const SIGCHLD: c_int = 20;

/// Full Xlib `XSetWindowAttributes` layout (must remain complete for `XCreateWindow`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct XSetWindowAttributes {
    pub background_pixmap: Pixmap,
    pub background_pixel: c_ulong,
    pub border_pixmap: Pixmap,
    pub border_pixel: c_ulong,
    pub bit_gravity: c_int,
    pub win_gravity: c_int,
    pub backing_store: c_int,
    pub backing_planes: c_ulong,
    pub backing_pixel: c_ulong,
    pub save_under: Bool,
    pub event_mask: c_long,
    pub do_not_propagate_mask: c_long,
    pub override_redirect: Bool,
    pub colormap: Colormap,
    pub cursor: Cursor,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct XRectangle {
    pub x: c_short,
    pub y: c_short,
    pub width: c_ushort,
    pub height: c_ushort,
}

/// Full 24-`c_ulong` Xlib `XEvent` union; read fields via the word-offset accessors below.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct XEvent {
    pub data: [c_ulong; 24],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct pollfd {
    pub fd: c_int,
    pub events: c_short,
    pub revents: c_short,
}

/// Linux `sockaddr_un` (`{ u16 sun_family; char sun_path[108] }`, 110 bytes).
#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SockaddrUn {
    pub family: c_ushort,
    pub path: [u8; 108],
}

/// FreeBSD `sockaddr_un` (`{ u8 sun_len; u8 sun_family; char sun_path[104] }`, 106 bytes, no abstract sockets).
#[cfg(target_os = "freebsd")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SockaddrUn {
    pub len: u8,
    pub family: u8,
    pub path: [u8; 104],
}

// Compile-time LP64 ABI assertions for structs written/read directly by Xlib and libc.
const _: () = assert!(size_of::<XSetWindowAttributes>() == 112);
const _: () = assert!(offset_of!(XSetWindowAttributes, event_mask) == 72);
const _: () = assert!(offset_of!(XSetWindowAttributes, override_redirect) == 88);
const _: () = assert!(size_of::<XRectangle>() == 8);
const _: () = assert!(size_of::<XEvent>() == 24 * size_of::<c_ulong>());
const _: () = assert!(size_of::<pollfd>() == 8);
#[cfg(target_os = "linux")]
const _: () = assert!(size_of::<SockaddrUn>() == 110);
#[cfg(target_os = "freebsd")]
const _: () = assert!(size_of::<SockaddrUn>() == 106);

// --- reading the event union by offset ---------------------------------------

/// `XAnyEvent.type` (byte 0, word 0 low half): which event arrived.
pub fn ev_type(e: &XEvent) -> c_int {
    e.data[0] as c_int
}

/// `XAnyEvent.window` (byte 32, word 4): the window the event is for.
pub fn ev_window(e: &XEvent) -> Window {
    e.data[4]
}

/// `XKeyEvent.root` (byte 40, word 5): the root of the event's screen.
pub fn ev_root(e: &XEvent) -> Window {
    e.data[5]
}

/// `XKeyEvent.time` (byte 56, word 7): when the event happened.
pub fn ev_time(e: &XEvent) -> Time {
    e.data[7]
}

/// `XFocusChangeEvent.mode` (byte 40, word 5 low half).
pub fn ev_mode(e: &XEvent) -> c_int {
    e.data[5] as c_int
}

/// `XKeyEvent.state` (byte 80, word 10 low half): the modifier mask.
pub fn ev_state(e: &XEvent) -> u32 {
    e.data[10] as u32
}

/// `XKeyEvent.keycode` (byte 84, word 10 high half): the physical key.
pub fn ev_keycode(e: &XEvent) -> u32 {
    (e.data[10] >> 32) as u32
}

/// `XButtonEvent.button` (byte 84, word 10 high half): the button number.
pub fn ev_button(e: &XEvent) -> u32 {
    (e.data[10] >> 32) as u32
}

/// `XKeyEvent.x` (byte 64, word 8 low half): the pointer's x coordinate.
pub fn ev_x(e: &XEvent) -> i32 {
    e.data[8] as i32
}

/// `XKeyEvent.y` (byte 68, word 8 high half): the pointer's y coordinate.
pub fn ev_y(e: &XEvent) -> i32 {
    (e.data[8] >> 32) as i32
}

/// `XConfigureEvent.width` (byte 56, word 7 low half): the new width.
pub fn ev_width(e: &XEvent) -> i32 {
    e.data[7] as i32
}

/// `XConfigureEvent.height` (byte 60, word 7 high half): the new height.
pub fn ev_height(e: &XEvent) -> i32 {
    (e.data[7] >> 32) as i32
}

/// `XClientMessageEvent.message_type` (byte 40, word 5): the atom.
pub fn ev_message_type(e: &XEvent) -> Atom {
    e.data[5]
}

/// `XClientMessageEvent.format` (byte 48, word 6 low half): 8, 16 or 32.
pub fn ev_message_format(e: &XEvent) -> c_int {
    e.data[6] as c_int
}

/// `XClientMessageEvent.data.l[index]` (word 7 + index; `index < 5`).
pub fn ev_client_data(e: &XEvent, index: usize) -> c_long {
    e.data[7 + index] as c_long
}

/// `XSelectionRequestEvent.requestor` (byte 40, word 5).
pub fn ev_selection_requestor(e: &XEvent) -> Window {
    e.data[5]
}

/// `XSelectionRequestEvent.selection` (byte 48, word 6).
pub fn ev_selection_selection(e: &XEvent) -> Atom {
    e.data[6]
}

/// `XSelectionRequestEvent.target` (byte 56, word 7).
pub fn ev_selection_target(e: &XEvent) -> Atom {
    e.data[7]
}

/// `XSelectionRequestEvent.property` (byte 64, word 8).
pub fn ev_selection_property(e: &XEvent) -> Atom {
    e.data[8]
}

/// `XSelectionRequestEvent.time` (byte 72, word 9).
pub fn ev_selection_time(e: &XEvent) -> Time {
    e.data[9]
}

/// Word 7 (byte 56) of a `SelectionNotify` (`XSelectionEvent`): the atom the launcher reads back from the notification.
pub fn ev_notify_property(e: &XEvent) -> Atom {
    e.data[7]
}

/// Populate an `XEvent` as an `XClientMessageEvent` for `XSendEvent`.
pub fn set_client_message(
    e: &mut XEvent,
    window: Window,
    message_type: Atom,
    format: c_int,
    data: &[c_long; 5],
) {
    e.data[0] = ClientMessage as c_ulong;
    e.data[4] = window;
    e.data[5] = message_type;
    e.data[6] = format as c_ulong;
    for (dst, src) in e.data[7..12].iter_mut().zip(data.iter()) {
        *dst = *src as c_ulong;
    }
}

/// Update `width`/`height` on a reused `XImage` (leaving `bytes_per_line` unchanged).
pub fn set_image_size(image: *mut c_void, width: u32, height: u32) {
    if image.is_null() {
        return;
    }
    let width = width.min(i32::MAX as u32);
    let height = height.min(i32::MAX as u32);
    // SAFETY: `image` is an XImage created by `XCreateImage` (the caller's contract), and the write stays inside its first eight bytes.
    unsafe { write_image_size(image, width, height) }
}

/// # Safety `image` must be a live `XImage` created by `XCreateImage`.
unsafe fn write_image_size(image: *mut c_void, width: u32, height: u32) {
    // SAFETY: the caller guarantees a live XImage, whose first two fields are `int width; int height;`.
    unsafe {
        let base = image.cast::<u8>();
        core::ptr::write_unaligned(base.cast::<c_int>(), width as c_int);
        core::ptr::write_unaligned(base.add(4).cast::<c_int>(), height as c_int);
    }
}

// Runtime-resolved Xlib symbols (`SYMBOLS[i]` maps to `PTRS[i]` and wrapper index `i`).

const XLIB: &[u8] = b"libX11.so.6\0";
/// `RTLD_LAZY` (`RTLD_LOCAL` is 0 on Linux).
const RTLD_LAZY: c_int = 1;
const XLIB_COUNT: usize = 70;

#[rustfmt::skip]
const SYMBOLS: [&[u8]; XLIB_COUNT] = [
    b"XOpenDisplay\0", // 0
    b"XCloseDisplay\0", // 1
    b"XInitThreads\0", // 2
    b"XDefaultScreen\0", // 3
    b"XDefaultRootWindow\0", // 4
    b"XRootWindow\0", // 5
    b"XConnectionNumber\0", // 6
    b"XDisplayWidth\0", // 7
    b"XDisplayHeight\0", // 8
    b"XFlush\0", // 9
    b"XSync\0", // 10
    b"XPending\0", // 11
    b"XNextEvent\0", // 12
    b"XCreateSimpleWindow\0", // 13
    b"XCreateWindow\0", // 14
    b"XChangeWindowAttributes\0", // 15
    b"XSelectInput\0", // 16
    b"XMapWindow\0", // 17
    b"XMapRaised\0", // 18
    b"XUnmapWindow\0", // 19
    b"XDestroyWindow\0", // 20
    b"XMoveResizeWindow\0", // 21
    b"XResizeWindow\0", // 22
    b"XStoreName\0", // 23
    b"XCreateGC\0", // 24
    b"XFreeGC\0", // 25
    b"XSetForeground\0", // 26
    b"XSetBackground\0", // 27
    b"XSetLineAttributes\0", // 28
    b"XFillRectangle\0", // 29
    b"XFillRectangles\0", // 30
    b"XDrawRectangle\0", // 31
    b"XDrawLine\0", // 32
    b"XClearWindow\0", // 33
    b"XCreatePixmap\0", // 34
    b"XFreePixmap\0", // 35
    b"XCopyArea\0", // 36
    b"XInternAtom\0", // 37
    b"XChangeProperty\0", // 38
    b"XGetWindowProperty\0", // 39
    b"XDeleteProperty\0", // 40
    b"XGetSelectionOwner\0", // 41
    b"XSetSelectionOwner\0", // 42
    b"XConvertSelection\0", // 43
    b"XSendEvent\0", // 44
    b"XGrabKey\0", // 45
    b"XUngrabKey\0", // 46
    b"XAllowEvents\0", // 47
    b"XKeysymToKeycode\0", // 48
    b"XKeycodeToKeysym\0", // 49
    b"XLookupKeysym\0", // 50
    b"XStringToKeysym\0", // 51
    b"XSetInputFocus\0", // 52
    b"XGetInputFocus\0", // 53
    b"XQueryPointer\0", // 54
    b"XGrabPointer\0", // 55
    b"XUngrabPointer\0", // 56
    b"XFree\0", // 57
    b"XCreateImage\0", // 58
    b"XPutImage\0", // 59
    b"XDefaultVisual\0", // 60
    b"XDefaultDepth\0", // 61
    b"XLookupString\0", // 62
    b"XCreateFontCursor\0", // 63
    b"XDefineCursor\0", // 64
    b"XUndefineCursor\0", // 65
    b"XCheckTypedWindowEvent\0", // 66
    b"XGetImage\0", // 67
    b"XSetErrorHandler\0", // 68
    b"XMoveWindow\0", // 69
];

const XL: usize = SYMBOLS.len();
const _: () = assert!(SYMBOLS.len() == 70);
const _: () = assert!(XL == XLIB_COUNT);

// `STATE` gates single-writer init of `PTRS` (`0 -> 2 -> 1/-1`) on the window thread (`no_std`).
static mut PTRS: [*mut c_void; XL] = [core::ptr::null_mut(); XL];
/// Load state: 0 = not tried, 2 = loading, 1 = ready, -1 = failed.
static STATE: AtomicI8 = AtomicI8::new(0);

/// Returns true if `libX11.so.6` and all required symbols loaded.
pub fn available() -> bool {
    ensure_loaded();
    STATE.load(Ordering::Acquire) == 1
}

fn ensure_loaded() {
    let state = STATE.load(Ordering::Acquire);
    if state == 1 || state == -1 {
        return;
    }
    if STATE
        .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        while STATE.load(Ordering::Acquire) == 2 {
            core::hint::spin_loop();
        }
        return;
    }
    let ok = unsafe { load_all() };
    STATE.store(if ok { 1 } else { -1 }, Ordering::Release);
}

/// `dlopen` the runtime soname and resolve every symbol into `PTRS`.
unsafe fn load_all() -> bool {
    // SAFETY: `XLIB` and every `SYMBOLS` entry are NUL-terminated C strings, and `handle` is a live library handle for the whole loop.
    unsafe {
        let handle = dlopen(XLIB.as_ptr().cast(), RTLD_LAZY);
        if handle.is_null() {
            return false;
        }
        for (i, name) in SYMBOLS.iter().enumerate() {
            PTRS[i] = dlsym(handle, name.as_ptr().cast());
            if PTRS[i].is_null() {
                // Intentionally keep handle loaded so wrappers cannot jump into unloaded code.
                return false;
            }
        }
    }
    // Deliberately never `dlclose`; pointers stay valid for the process lifetime.
    true
}

fn sym(i: usize) -> *mut c_void {
    ensure_loaded();
    if STATE.load(Ordering::Acquire) != 1 {
        return core::ptr::null_mut();
    }
    // SAFETY: `STATE == 1` means every `PTRS` slot was filled by `load_all`.
    unsafe { PTRS[i] }
}

const _: () = assert!(size_of::<*mut c_void>() == size_of::<usize>());

macro_rules! xfn {
    ($idx:expr, $name:ident ( $($a:ident : $t:ty),* ) -> $r:ty) => {
        #[allow(non_snake_case, clippy::too_many_arguments)]
        #[doc = concat!(
            "The Xlib `", stringify!($name), "` call, resolved at runtime.\n\n",
            "# Safety\n\n",
            "The arguments must satisfy Xlib's own contract for `",
            stringify!($name),
            "`; call it on the launcher's window thread. Returns the zero ",
            "value when no X11 library is present, so callers fall back to ",
            "the terminal interface.",
        )]
        pub unsafe fn $name($($a: $t),*) -> $r {
            const _: () = assert!(($idx as usize) < XL);
            let p = sym($idx);
            if p.is_null() {
                // SAFETY: every return type here is an integer or a pointer, for which an all-zero bit pattern is a valid value.
                return unsafe { core::mem::zeroed::<$r>() };
            }
            // SAFETY: `p` came from `dlsym` for exactly this symbol, and the function-pointer type below was declared by hand against Xlib's header; a data and a function
            unsafe {
                let f: unsafe extern "C" fn($($t),*) -> $r =
                    core::mem::transmute::<*mut c_void, unsafe extern "C" fn($($t),*) -> $r>(p);
                f($($a),*)
            }
        }
    };
}

// Signatures match Xlib's C ABI; `#[rustfmt::skip]` keeps calls on one line across rustfmt versions.
#[rustfmt::skip]
xfn!(0, XOpenDisplay(name: *const c_char) -> *mut Display);
#[rustfmt::skip]
xfn!(1, XCloseDisplay(display: *mut Display) -> c_int);
#[rustfmt::skip]
xfn!(2, XInitThreads() -> Status);
#[rustfmt::skip]
xfn!(3, XDefaultScreen(display: *mut Display) -> c_int);
#[rustfmt::skip]
xfn!(4, XDefaultRootWindow(display: *mut Display) -> Window);
#[rustfmt::skip]
xfn!(5, XRootWindow(display: *mut Display, screen: c_int) -> Window);
#[rustfmt::skip]
xfn!(6, XConnectionNumber(display: *mut Display) -> c_int);
#[rustfmt::skip]
xfn!(7, XDisplayWidth(display: *mut Display, screen: c_int) -> c_int);
#[rustfmt::skip]
xfn!(8, XDisplayHeight(display: *mut Display, screen: c_int) -> c_int);
#[rustfmt::skip]
xfn!(9, XFlush(display: *mut Display) -> c_int);
#[rustfmt::skip]
xfn!(10, XSync(display: *mut Display, discard: Bool) -> c_int);
#[rustfmt::skip]
xfn!(11, XPending(display: *mut Display) -> c_int);
#[rustfmt::skip]
xfn!(12, XNextEvent(display: *mut Display, event: *mut XEvent) -> c_int);
#[rustfmt::skip]
xfn!(13, XCreateSimpleWindow(display: *mut Display, parent: Window, x: c_int, y: c_int, width: c_uint, height: c_uint, border_width: c_uint, border: c_ulong, background: c_ulong) -> Window);
#[rustfmt::skip]
xfn!(14, XCreateWindow(display: *mut Display, parent: Window, x: c_int, y: c_int, width: c_uint, height: c_uint, border_width: c_uint, depth: c_int, class: c_int, visual: *mut Visual, valuemask: c_ulong, attributes: *mut XSetWindowAttributes) -> Window);
#[rustfmt::skip]
xfn!(15, XChangeWindowAttributes(display: *mut Display, w: Window, valuemask: c_ulong, attributes: *mut XSetWindowAttributes) -> c_int);
#[rustfmt::skip]
xfn!(16, XSelectInput(display: *mut Display, w: Window, event_mask: c_long) -> c_int);
#[rustfmt::skip]
xfn!(17, XMapWindow(display: *mut Display, w: Window) -> c_int);
#[rustfmt::skip]
xfn!(18, XMapRaised(display: *mut Display, w: Window) -> c_int);
#[rustfmt::skip]
xfn!(19, XUnmapWindow(display: *mut Display, w: Window) -> c_int);
#[rustfmt::skip]
xfn!(20, XDestroyWindow(display: *mut Display, w: Window) -> c_int);
#[rustfmt::skip]
xfn!(21, XMoveResizeWindow(display: *mut Display, w: Window, x: c_int, y: c_int, width: c_uint, height: c_uint) -> c_int);
#[rustfmt::skip]
xfn!(22, XResizeWindow(display: *mut Display, w: Window, width: c_uint, height: c_uint) -> c_int);
#[rustfmt::skip]
xfn!(23, XStoreName(display: *mut Display, w: Window, name: *const c_char) -> c_int);
#[rustfmt::skip]
xfn!(24, XCreateGC(display: *mut Display, drawable: Drawable, valuemask: c_ulong, values: *mut c_void) -> GC);
#[rustfmt::skip]
xfn!(25, XFreeGC(display: *mut Display, gc: GC) -> c_int);
#[rustfmt::skip]
xfn!(26, XSetForeground(display: *mut Display, gc: GC, foreground: c_ulong) -> c_int);
#[rustfmt::skip]
xfn!(27, XSetBackground(display: *mut Display, gc: GC, background: c_ulong) -> c_int);
#[rustfmt::skip]
xfn!(28, XSetLineAttributes(display: *mut Display, gc: GC, line_width: c_uint, line_style: c_int, cap_style: c_int, join_style: c_int) -> c_int);
#[rustfmt::skip]
xfn!(29, XFillRectangle(display: *mut Display, drawable: Drawable, gc: GC, x: c_int, y: c_int, width: c_uint, height: c_uint) -> c_int);
#[rustfmt::skip]
xfn!(30, XFillRectangles(display: *mut Display, drawable: Drawable, gc: GC, rectangles: *const XRectangle, n: c_int) -> c_int);
#[rustfmt::skip]
xfn!(31, XDrawRectangle(display: *mut Display, drawable: Drawable, gc: GC, x: c_int, y: c_int, width: c_uint, height: c_uint) -> c_int);
#[rustfmt::skip]
xfn!(32, XDrawLine(display: *mut Display, drawable: Drawable, gc: GC, x1: c_int, y1: c_int, x2: c_int, y2: c_int) -> c_int);
#[rustfmt::skip]
xfn!(33, XClearWindow(display: *mut Display, w: Window) -> c_int);
#[rustfmt::skip]
xfn!(34, XCreatePixmap(display: *mut Display, drawable: Drawable, width: c_uint, height: c_uint, depth: c_uint) -> Pixmap);
#[rustfmt::skip]
xfn!(35, XFreePixmap(display: *mut Display, pixmap: Pixmap) -> c_int);
#[rustfmt::skip]
xfn!(36, XCopyArea(display: *mut Display, src: Drawable, dest: Drawable, gc: GC, src_x: c_int, src_y: c_int, width: c_uint, height: c_uint, dest_x: c_int, dest_y: c_int) -> c_int);
#[rustfmt::skip]
xfn!(37, XInternAtom(display: *mut Display, name: *const c_char, only_if_exists: Bool) -> Atom);
#[rustfmt::skip]
xfn!(38, XChangeProperty(display: *mut Display, w: Window, property: Atom, type_: Atom, format: c_int, mode: c_int, data: *const c_uchar, nelements: c_int) -> c_int);
#[rustfmt::skip]
xfn!(39, XGetWindowProperty(display: *mut Display, w: Window, property: Atom, long_offset: c_long, long_length: c_long, delete: Bool, req_type: Atom, actual_type: *mut Atom, actual_format: *mut c_int, nitems: *mut c_ulong, bytes_after: *mut c_ulong, prop: *mut *mut c_uchar) -> c_int);
#[rustfmt::skip]
xfn!(40, XDeleteProperty(display: *mut Display, w: Window, property: Atom) -> c_int);
#[rustfmt::skip]
xfn!(41, XGetSelectionOwner(display: *mut Display, selection: Atom) -> Window);
#[rustfmt::skip]
xfn!(42, XSetSelectionOwner(display: *mut Display, selection: Atom, owner: Window, time: Time) -> c_int);
#[rustfmt::skip]
xfn!(43, XConvertSelection(display: *mut Display, selection: Atom, target: Atom, property: Atom, requestor: Window, time: Time) -> c_int);
#[rustfmt::skip]
xfn!(44, XSendEvent(display: *mut Display, w: Window, propagate: Bool, event_mask: c_long, event: *mut XEvent) -> Status);
#[rustfmt::skip]
xfn!(45, XGrabKey(display: *mut Display, keycode: c_int, modifiers: c_uint, grab_window: Window, owner_events: Bool, pointer_mode: c_int, keyboard_mode: c_int) -> c_int);
#[rustfmt::skip]
xfn!(46, XUngrabKey(display: *mut Display, keycode: c_int, modifiers: c_uint, grab_window: Window) -> c_int);
#[rustfmt::skip]
xfn!(47, XAllowEvents(display: *mut Display, event_mode: c_int, time: Time) -> c_int);
#[rustfmt::skip]
xfn!(48, XKeysymToKeycode(display: *mut Display, keysym: KeySym) -> KeyCode);
#[rustfmt::skip]
xfn!(49, XKeycodeToKeysym(display: *mut Display, keycode: KeyCode, index: c_int) -> KeySym);
#[rustfmt::skip]
xfn!(50, XLookupKeysym(event: *const XEvent, index: c_int) -> KeySym);
#[rustfmt::skip]
xfn!(51, XStringToKeysym(name: *const c_char) -> KeySym);
#[rustfmt::skip]
xfn!(52, XSetInputFocus(display: *mut Display, focus: Window, revert_to: c_int, time: Time) -> c_int);
#[rustfmt::skip]
xfn!(53, XGetInputFocus(display: *mut Display, focus: *mut Window, revert_to: *mut c_int) -> c_int);
#[rustfmt::skip]
xfn!(54, XQueryPointer(display: *mut Display, w: Window, root_return: *mut Window, child_return: *mut Window, root_x: *mut c_int, root_y: *mut c_int, win_x: *mut c_int, win_y: *mut c_int, mask_return: *mut c_uint) -> Bool);
#[rustfmt::skip]
xfn!(55, XGrabPointer(display: *mut Display, grab_window: Window, owner_events: Bool, event_mask: c_uint, pointer_mode: c_int, keyboard_mode: c_int, confine_to: Window, cursor: Cursor, time: Time) -> c_int);
#[rustfmt::skip]
xfn!(56, XUngrabPointer(display: *mut Display, time: Time) -> c_int);
#[rustfmt::skip]
xfn!(57, XFree(data: *mut c_void) -> c_int);
#[rustfmt::skip]
xfn!(58, XCreateImage(display: *mut Display, visual: *mut Visual, depth: c_uint, format: c_int, offset: c_int, data: *mut c_char, width: c_uint, height: c_uint, bitmap_pad: c_int, bytes_per_line: c_int) -> *mut c_void);
#[rustfmt::skip]
xfn!(59, XPutImage(display: *mut Display, drawable: Drawable, gc: GC, image: *mut c_void, src_x: c_int, src_y: c_int, dest_x: c_int, dest_y: c_int, width: c_uint, height: c_uint) -> c_int);
#[rustfmt::skip]
xfn!(60, XDefaultVisual(display: *mut Display, screen: c_int) -> *mut Visual);
#[rustfmt::skip]
xfn!(61, XDefaultDepth(display: *mut Display, screen: c_int) -> c_int);
#[rustfmt::skip]
xfn!(62, XLookupString(event: *const XEvent, buffer: *mut c_char, bytes_buffer: c_int, keysym: *mut KeySym, status: *mut c_void) -> c_int);
#[rustfmt::skip]
xfn!(63, XCreateFontCursor(display: *mut Display, shape: c_uint) -> Cursor);
#[rustfmt::skip]
xfn!(64, XDefineCursor(display: *mut Display, w: Window, cursor: Cursor) -> c_int);
#[rustfmt::skip]
xfn!(65, XUndefineCursor(display: *mut Display, w: Window) -> c_int);
#[rustfmt::skip]
xfn!(66, XCheckTypedWindowEvent(display: *mut Display, w: Window, event_type: c_int, event: *mut XEvent) -> Bool);
#[rustfmt::skip]
xfn!(67, XGetImage(display: *mut Display, d: Drawable, x: c_int, y: c_int, width: c_uint, height: c_uint, plane_mask: c_ulong, format: c_int) -> *mut c_void);
/// C callback signature passed to `XSetErrorHandler`.
pub type XErrorHandler = Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>;
#[rustfmt::skip]
xfn!(68, XSetErrorHandler(handler: XErrorHandler) -> XErrorHandler);
#[rustfmt::skip]
xfn!(69, XMoveWindow(display: *mut Display, w: Window, x: c_int, y: c_int) -> c_int);

/// Plane mask asking `XGetImage` for all planes of a drawable.
pub const AllPlanes: c_ulong = !0;

/// Function table embedded at the tail of Xlib's `struct _XImage`.
#[repr(C)]
struct XImageFuncs {
    create_image: *mut c_void,
    destroy_image: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    get_pixel: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_ulong>,
}

/// Prefix of Xlib's `struct _XImage` up to its `f` function table.
#[repr(C)]
struct XImageHeader {
    width: c_int,
    height: c_int,
    xoffset: c_int,
    format: c_int,
    data: *mut c_char,
    byte_order: c_int,
    bitmap_unit: c_int,
    bitmap_bit_order: c_int,
    bitmap_pad: c_int,
    depth: c_int,
    bytes_per_line: c_int,
    bits_per_pixel: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
    obdata: XPointer,
    f: XImageFuncs,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(offset_of!(XImageHeader, data) == 16);
    assert!(offset_of!(XImageHeader, bytes_per_line) == 44);
    assert!(offset_of!(XImageHeader, bits_per_pixel) == 48);
    assert!(offset_of!(XImageHeader, red_mask) == 56);
    assert!(offset_of!(XImageHeader, green_mask) == 64);
    assert!(offset_of!(XImageHeader, blue_mask) == 72);
    assert!(offset_of!(XImageHeader, f) == 88);
    assert!(offset_of!(XImageFuncs, destroy_image) == 8);
    assert!(offset_of!(XImageFuncs, get_pixel) == 16);
};

unsafe extern "C" fn ignore_x_error(_display: *mut Display, _err: *mut c_void) -> c_int {
    0
}

/// `XErrorEvent`, as the platform writes it: the type, the display, the
/// resource the request named, the request's serial, and the three codes.
///
/// The struct is the platform's, whole. Its layout is the C header's
/// (`Xlib.h`, read on the CachyOS box on 2026-12-25) under `#[repr(C)`,
/// and the offset of the first code is pinned, so a struct that drifted
/// cannot be read quietly.
#[repr(C)]
pub struct XErrorEvent {
    pub kind: c_int,
    pub display: *mut Display,
    pub resourceid: XID,
    pub serial: c_ulong,
    pub error_code: c_uchar,
    pub request_code: c_uchar,
    pub minor_code: c_uchar,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(offset_of!(XErrorEvent, error_code) == 32);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(offset_of!(XErrorEvent, error_code) == 16);

/// The server's `BadAccess` (`X.h`): a resource another client already
/// holds — a key another program grabbed.
pub const BAD_ACCESS: u8 = 10;

/// The major opcodes the seam names (`Xproto.h`). MEASURED on the CachyOS
/// box on 2026-12-25, from the box's own header: `X_GrabKey` is 33, and
/// `X_UngrabKey` — the number a memory reaches for first — is 34.
pub const X_GRAB_KEY: u8 = 33;

/// How many key grabs the server has refused because another program
/// holds the key.
static REFUSED_GRABS: AtomicU64 = AtomicU64::new(0);

/// The handler that KEEPS the server's errors.
///
/// Xlib's own handler prints the error and ends the process, and that is
/// the one every call in this crate ran under but `XGetImage`'s: a
/// request the server refused — a key another program holds (`BadAccess`
/// on a grab), a window a manager took away (`BadWindow`) — ended a
/// launcher whose whole purpose is to stay. The refusal is a fact about
/// the desktop and not a reason to die, so it is kept here, and the one
/// that is a fact about the hotkey is counted for the call that can say
/// something about it ([`grab_refusals`]).
unsafe extern "C" fn keep_the_error(_display: *mut Display, event: *mut c_void) -> c_int {
    // SAFETY: Xlib calls its error handler with its own `XErrorEvent`.
    if let Some(event) = unsafe { event.cast::<XErrorEvent>().as_ref() }
        && event.error_code == BAD_ACCESS
        && event.request_code == X_GRAB_KEY
    {
        REFUSED_GRABS.fetch_add(1, Ordering::AcqRel);
    }
    0
}

/// Keep the server's errors instead of ending the process by them.
///
/// The handler is the process's, as Xlib keeps it: it is installed once,
/// when the window's display is opened, and it stays.
pub fn keep_errors() {
    unsafe {
        XSetErrorHandler(Some(keep_the_error));
    }
}

/// How many key grabs the server has refused because another program
/// holds the key. A caller marks the count before its grab and reads it
/// after the round trip.
pub fn grab_refusals() -> u64 {
    REFUSED_GRABS.load(Ordering::Acquire)
}

fn extract_channel(pixel: u64, mask: u64) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let shifted = (pixel & mask) >> shift;
    let bits = (mask >> shift).count_ones();
    if bits == 8 {
        shifted as u8
    } else if bits == 0 {
        0
    } else if bits < 8 {
        ((shifted * 255) / ((1u64 << bits) - 1)) as u8
    } else {
        (shifted >> (bits - 8)) as u8
    }
}

/// Sample up to 16x8 pixels of the root window under `(x, y, w, h)`.
pub fn sample_root_region(
    display: *mut Display,
    root: Window,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
) -> alloc::vec::Vec<rgy_launcher::Rgb> {
    if display.is_null() || root == 0 || w == 0 || h == 0 || !available() {
        return alloc::vec::Vec::new();
    }
    let screen = unsafe { XDefaultScreen(display) };
    let sw = unsafe { XDisplayWidth(display, screen) };
    let sh = unsafe { XDisplayHeight(display, screen) };
    if sw <= 0 || sh <= 0 {
        return alloc::vec::Vec::new();
    }
    let x0 = x.clamp(0, sw - 1);
    let y0 = y.clamp(0, sh - 1);
    let x1 = (x.saturating_add(w as i32)).clamp(x0 + 1, sw);
    let y1 = (y.saturating_add(h as i32)).clamp(y0 + 1, sh);
    let cw = (x1 - x0) as c_uint;
    let ch = (y1 - y0) as c_uint;

    let prev = unsafe { XSetErrorHandler(Some(ignore_x_error)) };
    let img_ptr = unsafe { XGetImage(display, root, x0, y0, cw, ch, AllPlanes, ZPixmap) };
    unsafe { XSetErrorHandler(prev) };
    if img_ptr.is_null() {
        return alloc::vec::Vec::new();
    }

    let img = unsafe { &*(img_ptr.cast::<XImageHeader>()) };
    let iw = img.width.max(0);
    let ih = img.height.max(0);
    let mut out = alloc::vec::Vec::new();
    if iw > 0 && ih > 0 && !img.data.is_null() {
        const GRID_X: i32 = 16;
        const GRID_Y: i32 = 8;
        let bpp = img.bits_per_pixel;
        let stride = img.bytes_per_line;
        let red_mask = img.red_mask as u64;
        let green_mask = img.green_mask as u64;
        let blue_mask = img.blue_mask as u64;
        // Standard 24-bit X11 truecolor masks when `XGetImage` returns zero masks.
        let (rm, gm, bm) = if red_mask == 0 && green_mask == 0 && blue_mask == 0 {
            (0x00FF_0000u64, 0x0000_FF00u64, 0x0000_00FFu64)
        } else {
            (red_mask, green_mask, blue_mask)
        };
        let le_32bpp = bpp == 32 && img.byte_order == 0 && stride >= iw * 4;
        out.reserve((GRID_X * GRID_Y) as usize);
        for gy in 0..GRID_Y {
            let py = ((gy * 2 + 1) * ih) / (GRID_Y * 2);
            for gx in 0..GRID_X {
                let px = ((gx * 2 + 1) * iw) / (GRID_X * 2);
                let pixel = if le_32bpp {
                    let off = (py as isize) * (stride as isize) + (px as isize) * 4;
                    // SAFETY: `px < iw` and `py < ih` and `stride >= iw * 4`.
                    u64::from(unsafe {
                        core::ptr::read_unaligned(img.data.offset(off).cast::<u32>())
                    })
                } else if let Some(gp) = img.f.get_pixel {
                    (unsafe { gp(img_ptr, px, py) }) as u64
                } else {
                    0
                };
                out.push(rgy_launcher::Rgb {
                    r: extract_channel(pixel, rm),
                    g: extract_channel(pixel, gm),
                    b: extract_channel(pixel, bm),
                });
            }
        }
    }
    if let Some(destroy) = img.f.destroy_image {
        unsafe {
            destroy(img_ptr);
        }
    } else {
        unsafe {
            XFree(img_ptr);
        }
    }
    out
}

unsafe extern "C" {
    pub fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    pub fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    pub fn close(fd: c_int) -> c_int;
    /// FreeBSD only: unlinks real socket files (Linux uses abstract sockets).
    pub fn unlink(path: *const c_char) -> c_int;
    pub fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    pub fn poll(fds: *mut pollfd, nfds: usize, timeout: c_int) -> c_int;
    pub fn clock_gettime(clk_id: c_int, tp: *mut c_void) -> c_int;
    pub fn getenv(name: *const c_char) -> *mut c_char;
    pub fn setenv(name: *const c_char, value: *const c_char, overwrite: c_int) -> c_int;
    pub fn getuid() -> u32;
    pub fn socket(domain: c_int, type_: c_int, protocol: c_int) -> c_int;
    /// A pair of sockets already connected to each other.
    pub fn socketpair(domain: c_int, type_: c_int, protocol: c_int, pair: *mut c_int) -> c_int;
    /// Reads or sets a descriptor's status flags; `arg` is the flags for
    /// `F_SETFL` and nothing for `F_GETFL`.
    pub fn fcntl(fd: c_int, command: c_int, arg: c_int) -> c_int;
    /// Where libc keeps the last error, Linux's name for it.
    #[cfg(target_os = "linux")]
    fn __errno_location() -> *mut c_int;
    /// Where libc keeps the last error, FreeBSD's name for it.
    #[cfg(target_os = "freebsd")]
    fn __error() -> *mut c_int;
    pub fn bind(fd: c_int, addr: *const SockaddrUn, len: u32) -> c_int;
    pub fn listen(fd: c_int, backlog: c_int) -> c_int;
    pub fn accept4(fd: c_int, addr: *mut SockaddrUn, len: *mut u32, flags: c_int) -> c_int;
    pub fn connect(fd: c_int, addr: *const SockaddrUn, len: u32) -> c_int;
    /// Linux: `SO_PEERCRED` answers a `ucred` — the pid, the uid and the gid.
    #[cfg(target_os = "linux")]
    pub fn getsockopt(
        fd: c_int,
        level: c_int,
        name: c_int,
        value: *mut c_void,
        len: *mut u32,
    ) -> c_int;
    /// FreeBSD's own question for the same fact.
    #[cfg(target_os = "freebsd")]
    pub fn getpeereid(fd: c_int, uid: *mut u32, gid: *mut u32) -> c_int;
    pub fn send(fd: c_int, buf: *const c_void, len: usize, flags: c_int) -> isize;
    pub fn sendmsg(fd: c_int, msg: *const MsgHdr, flags: c_int) -> isize;
    pub fn recvmsg(fd: c_int, msg: *mut MsgHdr, flags: c_int) -> isize;
    pub fn ftruncate(fd: c_int, length: i64) -> c_int;
    pub fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    pub fn munmap(addr: *mut c_void, len: usize) -> c_int;
    #[cfg(target_os = "linux")]
    pub fn memfd_create(name: *const c_char, flags: c_uint) -> c_int;
    #[cfg(target_os = "freebsd")]
    pub fn shm_open(path: *const c_char, flags: c_int, mode: u32) -> c_int;
    #[cfg(target_os = "freebsd")]
    pub fn shm_unlink(path: *const c_char) -> c_int;
    pub fn getpid() -> c_int;
    pub fn fork() -> c_int;
    pub fn setsid() -> c_int;
    pub fn execvp(file: *const c_char, argv: *const *const c_char) -> c_int;
    /// `execvp`'s primitive: a path, and the environment spelled out.
    /// What a child of a program with threads may call.
    pub fn execve(
        path: *const c_char,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> c_int;
    /// The process's environment as libc keeps it: pointers to
    /// `NAME=VALUE` strings, ended by a null pointer. Read, never written.
    pub static mut environ: *const *mut c_char;
    /// Whether the user may run a file (`X_OK`), asked before a fork.
    pub fn access(path: *const c_char, mode: c_int) -> c_int;
    pub fn chdir(path: *const c_char) -> c_int;
    pub fn _exit(code: c_int) -> !;
    pub fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    pub fn kill(pid: c_int, sig: c_int) -> c_int;
    pub fn signal(sig: c_int, handler: usize) -> usize;
    pub fn strlen(s: *const c_char) -> usize;
    pub fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    /// Must allocate `XCreateImage` buffers via libc `malloc`/`free` (`XDestroyImage` is a C macro calling `free`).
    pub fn malloc(size: usize) -> *mut c_void;
    pub fn free(p: *mut c_void);
    pub unsafe fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    pub unsafe fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    pub unsafe fn dlclose(handle: *mut c_void) -> c_int;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xevent_is_the_union_xlib_writes() {
        assert_eq!(size_of::<XEvent>(), 24 * size_of::<c_ulong>());
        if size_of::<usize>() == 8 {
            assert_eq!(size_of::<XEvent>(), 192);
        }
    }

    #[test]
    fn window_attributes_layout_is_the_platform_s() {
        if size_of::<usize>() == 8 {
            assert_eq!(size_of::<XSetWindowAttributes>(), 112);
            assert_eq!(offset_of!(XSetWindowAttributes, event_mask), 72);
            assert_eq!(offset_of!(XSetWindowAttributes, override_redirect), 88);
        }
    }

    #[test]
    fn small_structs_are_the_platform_s_sizes() {
        assert_eq!(size_of::<pollfd>(), 8);
        assert_eq!(size_of::<XRectangle>(), 8);
        #[cfg(target_os = "linux")]
        assert_eq!(size_of::<SockaddrUn>(), 110);
        #[cfg(target_os = "freebsd")]
        assert_eq!(size_of::<SockaddrUn>(), 106);
    }

    #[test]
    fn accessors_read_the_union_by_word() {
        let mut e = XEvent::default();

        let state: c_ulong = 0x25;
        let keycode: c_ulong = 0x38;
        e.data[10] = state | (keycode << 32);
        assert_eq!(ev_state(&e), 0x25);
        assert_eq!(ev_keycode(&e), 0x38);
        assert_eq!(ev_button(&e), 0x38);

        let width: c_ulong = 640;
        let height: c_ulong = 480;
        e.data[7] = width | (height << 32);
        assert_eq!(ev_width(&e), 640);
        assert_eq!(ev_height(&e), 480);

        e.data[0] = 33;
        assert_eq!(ev_type(&e), ClientMessage);
    }

    #[test]
    fn symbols_match_the_wrapper_count() {
        assert_eq!(SYMBOLS.len(), XLIB_COUNT);
        for name in SYMBOLS {
            assert_eq!(name.last(), Some(&0), "symbol name must end in NUL");
        }
        for (i, name) in SYMBOLS.iter().enumerate() {
            for (j, other) in SYMBOLS.iter().enumerate().skip(i + 1) {
                assert_ne!(name, other, "duplicate symbol at {i} and {j}");
            }
        }
    }
}
