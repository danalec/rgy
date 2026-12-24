// SPDX-License-Identifier: AGPL-3.0-only

//! Single-instance session claim via Unix-domain socket (abstract on Linux,
//! `/tmp` socket with connect-first stale cleanup on FreeBSD).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicI32, Ordering};

use crate::{runtime, x};

static LISTEN: AtomicI32 = AtomicI32::new(-1);

/// Outcome of claiming the per-session single-instance socket.
#[derive(Debug)]
pub enum Taken {
    First(Sole),
    Other,
    Unknown(String),
}

/// Active single-instance socket claim (closed and unlinked on FreeBSD on drop).
#[derive(Debug)]
pub struct Sole {
    fd: i32,
    #[cfg(target_os = "freebsd")]
    path: Vec<u8>,
}

/// FNV-1a hash of a display identifier (`:0`, `wayland-0`, ...).
pub fn display_hash(s: &str) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    for byte in s.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Session socket name: abstract `\0rgy-...` on Linux, `/tmp/...sock` on FreeBSD.
pub fn socket_name(uid: u32, display: &str) -> Vec<u8> {
    let hash = display_hash(display);

    #[cfg(target_os = "linux")]
    let name = format!("\0rgy-rgxy-launcher-{uid}-{hash:016x}");
    #[cfg(target_os = "freebsd")]
    let name = format!("/tmp/rgy-rgxy-launcher-{uid}-{hash:016x}.sock");

    name.into_bytes()
}

/// Maximum UTF-8 byte length accepted for a `.tabfilter` path over the single-instance socket.
pub const MAX_IPC_PATH_BYTES: usize = 32 * 1024;

/// What an incoming single-instance client asked the running launcher to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoleRequest {
    Show,
    Toggle,
    OpenTabFilter(String),
}

fn read_env(name: &core::ffi::CStr) -> Option<String> {
    let ptr = unsafe { x::getenv(name.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    let len = unsafe { x::strlen(ptr) };
    if len == 0 {
        return None;
    }
    let bytes = unsafe { core::slice::from_raw_parts(ptr.cast::<u8>(), len) };
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn pick_display(x_display: Option<&str>, wayland_display: Option<&str>) -> String {
    // Prefer WAYLAND_DISPLAY so processes with and without XWayland's DISPLAY share one session.
    if let Some(w) = wayland_display.filter(|s| !s.is_empty()) {
        return format!("wayland:{w}");
    }
    if let Some(d) = x_display.filter(|s| !s.is_empty()) {
        return d.to_string();
    }
    String::from(":0")
}

fn display_env() -> String {
    pick_display(
        read_env(c"DISPLAY").as_deref(),
        read_env(c"WAYLAND_DISPLAY").as_deref(),
    )
}

#[cfg(target_os = "linux")]
fn address(name: &[u8]) -> (x::SockaddrUn, u32) {
    let mut addr = x::SockaddrUn {
        family: x::AF_UNIX as u16,
        path: [0u8; 108],
    };
    let copied = name.len().min(addr.path.len());
    addr.path[..copied].copy_from_slice(&name[..copied]);
    // 2 = offsetof(sockaddr_un, sun_path).
    (addr, (2 + name.len()) as u32)
}

#[cfg(target_os = "freebsd")]
fn address(name: &[u8]) -> (x::SockaddrUn, u32) {
    let mut addr = x::SockaddrUn {
        len: (2 + name.len() + 1) as u8,
        family: x::AF_UNIX as u8,
        path: [0u8; 104],
    };
    addr.path[..name.len()].copy_from_slice(name);
    addr.path[name.len()] = 0;
    (addr, (2 + name.len() + 1) as u32)
}

fn new_socket() -> c_int {
    unsafe { x::socket(x::AF_UNIX, x::SOCK_STREAM | x::SOCK_CLOEXEC, 0) }
}

#[cfg(target_os = "freebsd")]
fn c_path(name: &[u8]) -> Vec<u8> {
    let mut path = Vec::with_capacity(name.len() + 1);
    path.extend_from_slice(name);
    path.push(0);
    path
}

/// Claim the session's single-instance socket (probes for a live peer before bind/unlink).
pub fn take() -> Taken {
    let uid = unsafe { x::getuid() };
    let name = socket_name(uid, &display_env());
    let (addr, len) = address(&name);

    let fd = new_socket();
    if fd < 0 {
        return Taken::Unknown("the single-instance socket could not be opened".to_string());
    }

    let peer = new_socket();
    let alive = peer >= 0 && unsafe { x::connect(peer, &addr, len) } == 0;
    if peer >= 0 {
        unsafe {
            x::close(peer);
        }
    }
    if alive {
        unsafe {
            x::close(fd);
        }
        return Taken::Other;
    }

    #[cfg(target_os = "freebsd")]
    let cpath = c_path(&name);
    #[cfg(target_os = "freebsd")]
    unsafe {
        x::unlink(cpath.as_ptr().cast());
    }

    let bound = unsafe { x::bind(fd, &addr, len) };
    if bound != 0 {
        let other = new_socket();
        let alive = other >= 0 && unsafe { x::connect(other, &addr, len) } == 0;
        if other >= 0 {
            unsafe {
                x::close(other);
            }
        }
        unsafe {
            x::close(fd);
        }
        if alive {
            return Taken::Other;
        }
        return Taken::Unknown(format!(
            "the single-instance socket could not be bound ({bound})"
        ));
    }

    unsafe {
        x::listen(fd, 8);
    }
    LISTEN.store(fd, Ordering::Release);
    runtime::set_sole_listen(fd);

    #[cfg(target_os = "linux")]
    let sole = Sole { fd };
    #[cfg(target_os = "freebsd")]
    let sole = Sole { fd, path: cpath };
    Taken::First(sole)
}

fn send_request_bytes(payload: &[u8]) -> bool {
    let uid = unsafe { x::getuid() };
    let name = socket_name(uid, &display_env());
    let (addr, len) = address(&name);
    let fd = new_socket();
    if fd < 0 {
        return false;
    }
    let connected = unsafe { x::connect(fd, &addr, len) } == 0;
    let mut ok = connected;
    if connected {
        let mut sent = 0usize;
        while sent < payload.len() {
            let n = unsafe {
                x::send(
                    fd,
                    payload[sent..].as_ptr().cast::<c_void>(),
                    payload.len() - sent,
                    0,
                )
            };
            if n <= 0 {
                ok = false;
                break;
            }
            sent += n as usize;
        }
    }
    unsafe {
        x::close(fd);
    }
    ok
}

fn encode_tabfilter_request(path: &str) -> Option<Vec<u8>> {
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_IPC_PATH_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(1 + 4 + bytes.len());
    out.push(b'F');
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
    Some(out)
}

/// Ask the launcher that is already running to show itself.
pub fn ask_the_running_one_to_show() -> bool {
    send_request_bytes(b"S")
}

/// Ask the launcher that is already running to toggle open/closed (`--toggle`).
pub fn ask_the_running_one_to_toggle() -> bool {
    send_request_bytes(b"T")
}

/// Ask the launcher that is already running to open and import a `.tabfilter` file.
pub fn ask_the_running_one_to_open_tabfilter(path: &str) -> bool {
    let Some(payload) = encode_tabfilter_request(path) else {
        return false;
    };
    send_request_bytes(&payload)
}

/// The listening fd the window pump polls, or `-1`.
pub(crate) fn listen_fd() -> i32 {
    LISTEN.load(Ordering::Acquire)
}

fn parse_request_bytes(bytes: &[u8]) -> Option<SoleRequest> {
    match bytes.first().copied() {
        None => None,
        Some(b'T') => Some(SoleRequest::Toggle),
        Some(b'F') if bytes.len() >= 5 => {
            let len = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
            if len > 0
                && len <= MAX_IPC_PATH_BYTES
                && bytes.len() >= 5 + len
                && let Ok(path) = core::str::from_utf8(&bytes[5..5 + len])
            {
                return Some(SoleRequest::OpenTabFilter(path.to_string()));
            }
            Some(SoleRequest::Show)
        }
        _ => Some(SoleRequest::Show),
    }
}

/// Accept one connection on the listening fd and decode the request kind.
pub fn accept_request() -> Option<SoleRequest> {
    let fd = LISTEN.load(Ordering::Acquire);
    if fd < 0 {
        return None;
    }
    let accepted = unsafe {
        x::accept4(
            fd,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            x::SOCK_CLOEXEC | x::SOCK_NONBLOCK,
        )
    };
    if accepted < 0 {
        return None;
    }
    let max_frame = 5 + MAX_IPC_PATH_BYTES;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    for _ in 0..128 {
        let mut pfd = x::pollfd {
            fd: accepted,
            events: x::POLLIN as core::ffi::c_short,
            revents: 0,
        };
        let ready = unsafe { x::poll(&mut pfd, 1, 50) };
        if ready <= 0 || (pfd.revents & (x::POLLIN as core::ffi::c_short)) == 0 {
            break;
        }
        let n = unsafe { x::read(accepted, chunk.as_mut_ptr().cast::<c_void>(), chunk.len()) };
        if n <= 0 {
            break;
        }
        let take = (n as usize).min(max_frame.saturating_sub(buf.len()));
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() >= max_frame {
            break;
        }
        if buf.first() == Some(&b'F') {
            if buf.len() >= 5 {
                let expected = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
                if expected == 0 || expected > MAX_IPC_PATH_BYTES || buf.len() >= 5 + expected {
                    break;
                }
            }
        } else if !buf.is_empty() {
            break;
        }
    }
    unsafe {
        x::close(accepted);
    }
    parse_request_bytes(&buf)
}

/// Accept one connection on the listening fd and say whether a peer asked.
#[allow(dead_code)]
pub(crate) fn accept_show() -> bool {
    accept_request().is_some()
}

impl Sole {
    pub fn take() -> Taken {
        crate::sole::take()
    }

    pub fn release(self) {
        drop(self);
    }
}

impl Drop for Sole {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe {
                x::close(self.fd);
            }
            #[cfg(target_os = "freebsd")]
            unsafe {
                x::unlink(self.path.as_ptr().cast());
            }
            LISTEN.store(-1, Ordering::Release);
            runtime::set_sole_listen(-1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hash is stable for one display and differs for two of them.
    #[test]
    fn the_hash_is_stable_and_tells_displays_apart() {
        assert_eq!(display_hash(":0"), display_hash(":0"));
        assert_ne!(display_hash(":0"), display_hash(":1"));
        assert_ne!(display_hash("wayland-0"), display_hash(":0"));
        // An empty display is a valid input, not a panic.
        assert_eq!(display_hash(""), display_hash(""));
    }

    /// The name is abstract, carries the uid, and fits `sun_path` (Linux).
    #[cfg(target_os = "linux")]
    #[test]
    fn the_name_is_abstract_carries_the_uid_and_fits() {
        let name = socket_name(1000, ":0");
        assert_eq!(name[0], 0, "the leading NUL makes it abstract");
        let text = core::str::from_utf8(&name[1..]).unwrap_or("");
        assert!(text.contains("1000"), "the uid is in the name: {text}");
        assert!(name.len() < 108, "the name fits the 108-byte path");
        assert!(text.contains("rgy-rgxy-launcher"));
    }

    /// On FreeBSD the name is a `/tmp` path, carries the uid, and fits the
    /// 104-byte `sun_path` (FreeBSD has no abstract sockets).
    #[cfg(target_os = "freebsd")]
    #[test]
    fn the_name_is_abstract_carries_the_uid_and_fits() {
        let name = socket_name(1000, ":0");
        assert_eq!(name[0], b'/', "the leading / makes it a filesystem path");
        let text = core::str::from_utf8(&name).unwrap_or("");
        assert!(text.contains("1000"), "the uid is in the name: {text}");
        assert!(name.len() < 104, "the name fits the 104-byte sun_path");
        assert!(text.contains("rgy-rgxy-launcher"));
    }

    /// Two uids are two launchers, even on the same display.
    #[test]
    fn two_uids_get_two_names() {
        assert_ne!(socket_name(1000, ":0"), socket_name(1001, ":0"));
        assert_eq!(socket_name(1000, ":0"), socket_name(1000, ":0"));
        assert_ne!(socket_name(1000, ":0"), socket_name(1000, ":1"));
    }

    /// The FreeBSD C path is the socket name plus exactly one terminating
    /// NUL, so `unlink` receives a C string.
    #[cfg(target_os = "freebsd")]
    #[test]
    fn c_path_terminates_the_socket_name() {
        let name = socket_name(1000, ":0");
        let path = c_path(&name);
        assert_eq!(path.len(), name.len() + 1);
        assert_eq!(path.last(), Some(&0), "the C string ends in NUL");
        assert_eq!(&path[..name.len()], name.as_slice(), "the name is kept");
        assert_eq!(path[0], b'/', "the path is absolute");
    }

    #[test]
    fn a_wayland_session_keeps_one_name_with_or_without_xwayland() {
        // W8: the same Wayland session forms the same claim name whether
        // XWayland hands out a DISPLAY or not — one resident launcher, one
        // binding, not a second of each.
        assert_eq!(
            pick_display(Some(":0"), Some("wayland-0")),
            pick_display(None, Some("wayland-0"))
        );
        assert_eq!(
            pick_display(Some(":1"), Some("wayland-0")),
            "wayland:wayland-0"
        );
        assert_eq!(pick_display(None, Some("wayland-0")), "wayland:wayland-0");
        assert_eq!(
            pick_display(Some(""), Some("wayland-1")),
            "wayland:wayland-1"
        );
        // A pure X11 session still keys on its DISPLAY.
        assert_eq!(pick_display(Some(":1"), None), ":1");
        assert_eq!(pick_display(None, None), ":0");
    }

    #[test]
    fn request_bytes_decode_show_and_toggle() {
        assert_eq!(parse_request_bytes(b"T"), Some(SoleRequest::Toggle));
        assert_eq!(parse_request_bytes(b"S"), Some(SoleRequest::Show));
        // Empty connect-and-close liveness probes from `Sole::take` must be ignored.
        assert_eq!(parse_request_bytes(b""), None);
    }

    #[test]
    fn request_bytes_roundtrip_tabfilter_path() {
        let path = "/home/dana/Downloads/pdfs-recentes.tabfilter";
        let frame = encode_tabfilter_request(path).expect("encodes");
        assert_eq!(
            parse_request_bytes(&frame),
            Some(SoleRequest::OpenTabFilter(path.to_string()))
        );
        // Truncated frames fall back to Show without panicking.
        assert_eq!(
            parse_request_bytes(&frame[..frame.len() - 3]),
            Some(SoleRequest::Show)
        );
        assert!(encode_tabfilter_request("").is_none());
    }
}
