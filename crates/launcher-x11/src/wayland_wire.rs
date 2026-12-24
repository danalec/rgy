// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal zero-dependency Wayland wire protocol codec and Unix socket transport.
//!
//! Speaks the standard little-endian Wayland framing `(object_id: u32,
//! (size << 16) | opcode: u32, payload...)` directly over
//! `$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY`, passing file descriptors via
//! `SCM_RIGHTS`. No `libwayland-client` is required.

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use core::ffi::{c_int, c_void};

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use crate::x;

// --- Verified Wayland protocol object IDs, opcodes, events, and enums --------

pub const WL_DISPLAY_ID: u32 = 1;

pub mod wl_display {
    pub const SYNC: u16 = 0;
    pub const GET_REGISTRY: u16 = 1;
    pub const EV_ERROR: u16 = 0;
    pub const EV_DELETE_ID: u16 = 1;
}

pub mod wl_registry {
    pub const BIND: u16 = 0;
    pub const EV_GLOBAL: u16 = 0;
    pub const EV_GLOBAL_REMOVE: u16 = 1;
}

pub mod wl_callback {
    pub const EV_DONE: u16 = 0;
}

pub mod wl_compositor {
    pub const CREATE_SURFACE: u16 = 0;
}

pub mod wl_surface {
    pub const DESTROY: u16 = 0;
    pub const ATTACH: u16 = 1;
    pub const DAMAGE: u16 = 2;
    pub const COMMIT: u16 = 6;
    pub const SET_BUFFER_SCALE: u16 = 8;
    pub const DAMAGE_BUFFER: u16 = 9;
    pub const EV_ENTER: u16 = 0;
}

pub mod wl_shm {
    pub const CREATE_POOL: u16 = 0;
    pub const FORMAT_ARGB8888: u32 = 0;
    pub const FORMAT_XRGB8888: u32 = 1;
}

pub mod wl_shm_pool {
    pub const CREATE_BUFFER: u16 = 0;
    pub const DESTROY: u16 = 1;
}

pub mod wl_buffer {
    pub const DESTROY: u16 = 0;
    pub const EV_RELEASE: u16 = 0;
}

pub mod wl_output {
    pub const EV_GEOMETRY: u16 = 0;
    pub const EV_MODE: u16 = 1;
    pub const EV_DONE: u16 = 2;
    pub const EV_SCALE: u16 = 3;
    pub const MODE_CURRENT: u32 = 1;
}

pub mod zxdg_output_manager_v1 {
    pub const GET_XDG_OUTPUT: u16 = 1;
}

pub mod zxdg_output_v1 {
    pub const DESTROY: u16 = 0;
    pub const EV_LOGICAL_SIZE: u16 = 1;
}

pub mod wl_seat {
    pub const GET_POINTER: u16 = 0;
    pub const GET_KEYBOARD: u16 = 1;
    pub const EV_CAPABILITIES: u16 = 0;
    pub const CAP_POINTER: u32 = 1;
    pub const CAP_KEYBOARD: u32 = 2;
}

pub mod wl_pointer {
    pub const RELEASE: u16 = 1;
    pub const EV_ENTER: u16 = 0;
    pub const EV_LEAVE: u16 = 1;
    pub const EV_MOTION: u16 = 2;
    pub const EV_BUTTON: u16 = 3;
    pub const EV_AXIS: u16 = 4;
    pub const EV_FRAME: u16 = 5;
    pub const EV_AXIS_DISCRETE: u16 = 8;
    pub const EV_AXIS_VALUE120: u16 = 9;
    pub const BTN_LEFT: u32 = 0x110;
    pub const BTN_RIGHT: u32 = 0x111;
    pub const BTN_MIDDLE: u32 = 0x112;
    pub const BTN_PRESSED: u32 = 1;
    pub const AXIS_VERTICAL: u32 = 0;
}

pub mod wl_keyboard {
    pub const RELEASE: u16 = 0;
    pub const EV_KEYMAP: u16 = 0;
    pub const EV_ENTER: u16 = 1;
    pub const EV_LEAVE: u16 = 2;
    pub const EV_KEY: u16 = 3;
    pub const EV_MODIFIERS: u16 = 4;
    pub const EV_REPEAT_INFO: u16 = 5;
    pub const KEYMAP_XKB_V1: u32 = 1;
    pub const KEY_PRESSED: u32 = 1;
}

pub mod wl_data_device_manager {
    pub const CREATE_DATA_SOURCE: u16 = 0;
    pub const GET_DATA_DEVICE: u16 = 1;
}

pub mod wl_data_device {
    pub const SET_SELECTION: u16 = 1;
    pub const EV_DATA_OFFER: u16 = 0;
    pub const EV_ENTER: u16 = 1;
    pub const EV_LEAVE: u16 = 2;
    pub const EV_MOTION: u16 = 3;
    pub const EV_DROP: u16 = 4;
    pub const EV_SELECTION: u16 = 5;
}

pub mod wl_data_offer {
    pub const ACCEPT: u16 = 0;
    pub const RECEIVE: u16 = 1;
    pub const DESTROY: u16 = 2;
    pub const FINISH: u16 = 3;
    pub const SET_ACTIONS: u16 = 4;
    pub const DND_ACTION_COPY: u32 = 1;
    pub const EV_OFFER: u16 = 0;
}

pub mod wl_data_source {
    pub const OFFER: u16 = 0;
    pub const DESTROY: u16 = 1;
    pub const EV_SEND: u16 = 1;
    pub const EV_CANCELLED: u16 = 2;
}

pub mod zwlr_layer_shell_v1 {
    pub const GET_LAYER_SURFACE: u16 = 0;
    pub const LAYER_OVERLAY: u32 = 3;
}

pub mod zwlr_layer_surface_v1 {
    pub const SET_SIZE: u16 = 0;
    pub const SET_ANCHOR: u16 = 1;
    pub const SET_EXCLUSIVE_ZONE: u16 = 2;
    pub const SET_MARGIN: u16 = 3;
    pub const SET_KEYBOARD_INTERACTIVITY: u16 = 4;
    pub const ACK_CONFIGURE: u16 = 6;
    pub const DESTROY: u16 = 7;
    pub const EV_CONFIGURE: u16 = 0;
    pub const EV_CLOSED: u16 = 1;
    pub const ANCHOR_TOP: u32 = 1;
    pub const ANCHOR_LEFT: u32 = 4;
    pub const KB_EXCLUSIVE: u32 = 1;
    pub const KB_ON_DEMAND: u32 = 2;
}

pub mod xdg_wm_base {
    pub const GET_XDG_SURFACE: u16 = 2;
    pub const PONG: u16 = 3;
    pub const EV_PING: u16 = 0;
}

pub mod xdg_surface {
    pub const DESTROY: u16 = 0;
    pub const GET_TOPLEVEL: u16 = 1;
    pub const SET_WINDOW_GEOMETRY: u16 = 3;
    pub const ACK_CONFIGURE: u16 = 4;
    pub const EV_CONFIGURE: u16 = 0;
}

pub mod xdg_toplevel {
    pub const DESTROY: u16 = 0;
    pub const SET_TITLE: u16 = 2;
    pub const SET_APP_ID: u16 = 3;
    pub const MOVE: u16 = 5;
    pub const SET_MAX_SIZE: u16 = 7;
    pub const SET_MIN_SIZE: u16 = 8;
    pub const EV_CONFIGURE: u16 = 0;
    pub const EV_CLOSE: u16 = 1;
}

pub mod xdg_activation_v1 {
    pub const GET_ACTIVATION_TOKEN: u16 = 1;
    #[allow(dead_code)]
    pub const ACTIVATE: u16 = 2;
}

pub mod xdg_activation_token_v1 {
    pub const SET_SERIAL: u16 = 0;
    pub const SET_APP_ID: u16 = 1;
    pub const SET_SURFACE: u16 = 2;
    pub const COMMIT: u16 = 3;
    pub const DESTROY: u16 = 4;
    pub const EV_DONE: u16 = 0;
}

pub mod wp_viewporter {
    pub const GET_VIEWPORT: u16 = 1;
}

pub mod wp_viewport {
    pub const DESTROY: u16 = 0;
    pub const SET_DESTINATION: u16 = 2;
}

pub mod wp_fractional_scale_manager_v1 {
    pub const GET_FRACTIONAL_SCALE: u16 = 1;
}

pub mod wp_fractional_scale_v1 {
    pub const DESTROY: u16 = 0;
    pub const EV_PREFERRED_SCALE: u16 = 0;
}

pub mod wp_cursor_shape_manager_v1 {
    pub const GET_POINTER: u16 = 1;
}

pub mod wp_cursor_shape_device_v1 {
    pub const DESTROY: u16 = 0;
    pub const SET_SHAPE: u16 = 1;
    // Verified against /usr/share/wayland-protocols/staging/cursor-shape/cursor-shape-v1.xml.
    pub const SHAPE_DEFAULT: u32 = 1;
    pub const SHAPE_POINTER: u32 = 4;
    pub const SHAPE_TEXT: u32 = 9;
    pub const SHAPE_EW_RESIZE: u32 = 26;
    pub const SHAPE_NS_RESIZE: u32 = 27;
}

// --- Pure message encoder & decoder -----------------------------------------

pub struct Msg {
    pub bytes: Vec<u8>,
}

impl Msg {
    pub fn new(obj: u32, op: u16) -> Msg {
        let mut bytes = Vec::with_capacity(32);
        bytes.extend_from_slice(&obj.to_le_bytes());
        bytes.extend_from_slice(&u32::from(op).to_le_bytes());
        Msg { bytes }
    }

    pub fn u32(mut self, v: u32) -> Msg {
        self.bytes.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn i32(mut self, v: i32) -> Msg {
        self.bytes.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn str(mut self, s: &str) -> Msg {
        let len = (s.len() + 1) as u32;
        self.bytes.extend_from_slice(&len.to_le_bytes());
        self.bytes.extend_from_slice(s.as_bytes());
        self.bytes.push(0);
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
        self
    }

    pub fn finish(mut self) -> Vec<u8> {
        let sz = (self.bytes.len() as u32) << 16;
        let op = u16::from_le_bytes([self.bytes[4], self.bytes[5]]);
        let word1 = sz | u32::from(op);
        self.bytes[4..8].copy_from_slice(&word1.to_le_bytes());
        self.bytes
    }
}

pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data, pos: 0 }
    }

    pub fn u32(&mut self) -> Option<u32> {
        let slice = self.data.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    pub fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }

    /// Wayland 24.8 signed fixed-point converted to `f64`.
    pub fn fixed(&mut self) -> Option<f64> {
        self.i32().map(|raw| raw as f64 / 256.0)
    }

    pub fn str(&mut self) -> Option<&'a str> {
        let len = self.u32()? as usize;
        if len == 0 {
            return Some("");
        }
        let padded = (len + 3) & !3;
        let slice = self.data.get(self.pos..self.pos + len - 1)?;
        self.pos = self.pos.checked_add(padded)?;
        core::str::from_utf8(slice).ok()
    }
}

/// Parses one framed Wayland event from the front of `buf`.
pub fn parse_event(buf: &[u8]) -> Option<(u32, u16, &[u8], usize)> {
    if buf.len() < 8 {
        return None;
    }
    let obj = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let sz_op = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let size = (sz_op >> 16) as usize;
    let op = (sz_op & 0xffff) as u16;
    if size < 8 || buf.len() < size {
        return None;
    }
    Some((obj, op, &buf[8..size], size))
}

/// Formats a fatal `wl_display::error(object_id, code, message)` event.
pub fn format_display_error(obj: u32, code: u32, msg: &str) -> String {
    if msg.is_empty() {
        alloc::format!("Wayland protocol error on object {obj} (code {code})")
    } else {
        alloc::format!("Wayland protocol error on object {obj} (code {code}): {msg}")
    }
}

/// Builds the Unix socket path from `WAYLAND_DISPLAY` and `XDG_RUNTIME_DIR`.
pub fn socket_path(wayland_display: Option<&str>, xdg_runtime_dir: Option<&str>) -> Option<String> {
    let disp = wayland_display.map(str::trim).filter(|s| !s.is_empty())?;
    if disp.starts_with('/') {
        return Some(disp.to_string());
    }
    let runtime = xdg_runtime_dir.map(str::trim).filter(|s| !s.is_empty())?;
    let mut out = String::with_capacity(runtime.len() + 1 + disp.len());
    out.push_str(runtime.trim_end_matches('/'));
    out.push('/');
    out.push_str(disp);
    Some(out)
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub struct WlConn {
    fd: c_int,
    rx: Vec<u8>,
    fds: VecDeque<c_int>,
    next_id: u32,
    recycled: Vec<u32>,
    dead: bool,
    last_error: Option<String>,
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl WlConn {
    pub fn connect() -> Result<WlConn, String> {
        let disp = env_str(c"WAYLAND_DISPLAY");
        let rt = env_str(c"XDG_RUNTIME_DIR");
        let path = socket_path(disp.as_deref(), rt.as_deref())
            .ok_or_else(|| "WAYLAND_DISPLAY / XDG_RUNTIME_DIR not set".to_string())?;
        Self::connect_path(&path)
    }

    pub fn connect_path(path: &str) -> Result<WlConn, String> {
        let fd = unsafe { x::socket(x::AF_UNIX, x::SOCK_STREAM | x::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return Err("could not create Wayland Unix socket".to_string());
        }
        let (addr, len) = match make_sockaddr(path) {
            Ok(pair) => pair,
            Err(e) => {
                unsafe { x::close(fd) };
                return Err(e);
            }
        };
        let rc = unsafe { x::connect(fd, &addr, len) };
        if rc < 0 {
            unsafe { x::close(fd) };
            return Err(alloc::format!("could not connect to Wayland socket {path}"));
        }
        Ok(WlConn {
            fd,
            rx: Vec::with_capacity(8192),
            fds: VecDeque::new(),
            next_id: 2,
            recycled: Vec::new(),
            dead: false,
            last_error: None,
        })
    }

    pub fn fd(&self) -> c_int {
        if self.dead { -1 } else { self.fd }
    }

    pub fn is_dead(&self) -> bool {
        self.dead
    }

    pub fn set_error(&mut self, err: String) {
        self.dead = true;
        if self.last_error.is_none() {
            self.last_error = Some(err);
        }
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.last_error.take()
    }

    pub fn alloc_id(&mut self) -> u32 {
        if let Some(id) = self.recycled.pop() {
            return id;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        id
    }

    pub fn recycle_id(&mut self, id: u32) {
        if id > 1 {
            self.recycled.push(id);
        }
    }

    pub fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.send_with_fd(bytes, None)
    }

    pub fn send_with_fd(&mut self, bytes: &[u8], attach_fd: Option<c_int>) -> Result<(), String> {
        if self.dead {
            return Err("Wayland connection is closed".to_string());
        }
        let mut cmsg_buf = [0u64; 4];
        let (ctrl_ptr, ctrl_len) = if let Some(send_fd) = attach_fd {
            let hdr_size = core::mem::size_of::<x::CmsgHdr>();
            let hdr_aligned = (hdr_size + 7) & !7;
            let data_size = core::mem::size_of::<c_int>();
            let total = hdr_aligned + data_size;
            let raw = cmsg_buf.as_mut_ptr().cast::<u8>();
            let hdr = x::CmsgHdr {
                #[cfg(target_os = "linux")]
                cmsg_len: hdr_size + data_size,
                #[cfg(target_os = "freebsd")]
                cmsg_len: (hdr_size + data_size) as u32,
                cmsg_level: x::SOL_SOCKET,
                cmsg_type: x::SCM_RIGHTS,
            };
            unsafe {
                core::ptr::write_unaligned(raw.cast::<x::CmsgHdr>(), hdr);
                core::ptr::write_unaligned(raw.add(hdr_aligned).cast::<c_int>(), send_fd);
            }
            (raw.cast::<c_void>(), total)
        } else {
            (core::ptr::null_mut(), 0)
        };
        let mut sent = 0usize;
        while sent < bytes.len() {
            let mut iov = x::IoVec {
                iov_base: unsafe { bytes.as_ptr().add(sent) } as *mut c_void,
                iov_len: bytes.len() - sent,
            };
            let m = x::MsgHdr {
                msg_name: core::ptr::null_mut(),
                msg_namelen: 0,
                #[cfg(target_os = "freebsd")]
                _pad0: 0,
                msg_iov: &mut iov,
                #[cfg(target_os = "linux")]
                msg_iovlen: 1,
                #[cfg(target_os = "freebsd")]
                msg_iovlen: 1,
                #[cfg(target_os = "freebsd")]
                _pad1: 0,
                msg_control: if sent == 0 {
                    ctrl_ptr
                } else {
                    core::ptr::null_mut()
                },
                #[cfg(target_os = "linux")]
                msg_controllen: if sent == 0 { ctrl_len } else { 0 },
                #[cfg(target_os = "freebsd")]
                msg_controllen: if sent == 0 { ctrl_len as u32 } else { 0 },
                msg_flags: 0,
            };
            let n = unsafe { x::sendmsg(self.fd, &m, x::MSG_NOSIGNAL) };
            if n < 0 {
                self.dead = true;
                return Err("Wayland sendmsg failed".to_string());
            }
            sent += n as usize;
        }
        Ok(())
    }

    pub fn read_available(&mut self, blocking: bool) -> Result<usize, String> {
        if self.dead {
            return Err("Wayland connection is closed".to_string());
        }
        let mut total = 0usize;
        let mut buf = [0u8; 4096];
        let mut cmsg_buf = [0u64; 16];
        let flags = x::MSG_CMSG_CLOEXEC | if blocking { 0 } else { x::MSG_DONTWAIT };
        loop {
            let mut iov = x::IoVec {
                iov_base: buf.as_mut_ptr().cast::<c_void>(),
                iov_len: buf.len(),
            };
            let mut msg = x::MsgHdr {
                msg_name: core::ptr::null_mut(),
                msg_namelen: 0,
                #[cfg(target_os = "freebsd")]
                _pad0: 0,
                msg_iov: &mut iov,
                #[cfg(target_os = "linux")]
                msg_iovlen: 1,
                #[cfg(target_os = "freebsd")]
                msg_iovlen: 1,
                #[cfg(target_os = "freebsd")]
                _pad1: 0,
                msg_control: cmsg_buf.as_mut_ptr().cast::<c_void>(),
                #[cfg(target_os = "linux")]
                msg_controllen: core::mem::size_of_val(&cmsg_buf),
                #[cfg(target_os = "freebsd")]
                msg_controllen: core::mem::size_of_val(&cmsg_buf) as u32,
                msg_flags: 0,
            };
            let n = unsafe { x::recvmsg(self.fd, &mut msg, flags) };
            if n < 0 {
                // Non-blocking EAGAIN/EWOULDBLOCK on subsequent reads stops cleanly.
                if total > 0 || !blocking {
                    break;
                }
                self.dead = true;
                return Err("Wayland recvmsg failed".to_string());
            }
            if n == 0 {
                self.dead = true;
                return Err("Wayland compositor closed the connection".to_string());
            }
            self.rx.extend_from_slice(&buf[..n as usize]);
            total += n as usize;
            let clen = msg.msg_controllen as usize;
            if clen >= core::mem::size_of::<x::CmsgHdr>() {
                let raw = cmsg_buf.as_ptr().cast::<u8>();
                let mut off = 0usize;
                let hdr_size = core::mem::size_of::<x::CmsgHdr>();
                let hdr_aligned = (hdr_size + 7) & !7;
                while off + hdr_size <= clen {
                    let hdr =
                        unsafe { core::ptr::read_unaligned(raw.add(off).cast::<x::CmsgHdr>()) };
                    let hlen = hdr.cmsg_len as usize;
                    if hlen < hdr_size || off + hlen > clen {
                        break;
                    }
                    if hdr.cmsg_level == x::SOL_SOCKET && hdr.cmsg_type == x::SCM_RIGHTS {
                        let data_len = hlen.saturating_sub(hdr_aligned);
                        let n_fds = data_len / core::mem::size_of::<c_int>();
                        for i in 0..n_fds {
                            let fd = unsafe {
                                core::ptr::read_unaligned(
                                    raw.add(off + hdr_aligned + i * core::mem::size_of::<c_int>())
                                        .cast::<c_int>(),
                                )
                            };
                            self.fds.push_back(fd);
                        }
                    }
                    off += (hlen + 7) & !7;
                }
            }
            if blocking {
                break;
            }
        }
        Ok(total)
    }

    pub fn next_event(&mut self) -> Option<(u32, u16, Vec<u8>)> {
        let (obj, op, payload, consumed) = parse_event(&self.rx)?;
        let out = payload.to_vec();
        self.rx.drain(0..consumed);
        Some((obj, op, out))
    }

    pub fn take_fd(&mut self) -> Option<c_int> {
        self.fds.pop_front()
    }

    pub fn roundtrip(
        &mut self,
        mut on_event: impl FnMut(&mut Self, u32, u16, &[u8]),
    ) -> Result<(), String> {
        let cb = self.alloc_id();
        self.send(&Msg::new(WL_DISPLAY_ID, wl_display::SYNC).u32(cb).finish())?;
        loop {
            while let Some((obj, op, payload)) = self.next_event() {
                if obj == WL_DISPLAY_ID && op == wl_display::EV_ERROR {
                    let mut r = Reader::new(&payload);
                    let eobj = r.u32().unwrap_or(0);
                    let ecode = r.u32().unwrap_or(0);
                    let emsg = r.str().unwrap_or("");
                    let err = format_display_error(eobj, ecode, emsg);
                    self.set_error(err.clone());
                    return Err(err);
                }
                if obj == WL_DISPLAY_ID && op == wl_display::EV_DELETE_ID {
                    if let Some(id) = Reader::new(&payload).u32() {
                        self.recycle_id(id);
                    }
                    continue;
                }
                if obj == cb && op == wl_callback::EV_DONE {
                    return Ok(());
                }
                on_event(self, obj, op, &payload);
            }
            self.read_available(true)?;
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl Drop for WlConn {
    fn drop(&mut self) {
        while let Some(fd) = self.fds.pop_front() {
            unsafe { x::close(fd) };
        }
        if self.fd >= 0 {
            unsafe { x::close(self.fd) };
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn env_str(name: &core::ffi::CStr) -> Option<String> {
    unsafe {
        let ptr = x::getenv(name.as_ptr());
        if ptr.is_null() {
            return None;
        }
        let len = x::strlen(ptr);
        let bytes = core::slice::from_raw_parts(ptr.cast::<u8>(), len);
        core::str::from_utf8(bytes).ok().map(String::from)
    }
}

#[cfg(target_os = "linux")]
fn make_sockaddr(path: &str) -> Result<(x::SockaddrUn, u32), String> {
    let mut addr = x::SockaddrUn {
        family: x::AF_UNIX as u16,
        path: [0u8; 108],
    };
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.len() + 1 > addr.path.len() {
        return Err("Wayland socket path length invalid".to_string());
    }
    addr.path[..bytes.len()].copy_from_slice(bytes);
    Ok((addr, (2 + bytes.len() + 1) as u32))
}

#[cfg(target_os = "freebsd")]
fn make_sockaddr(path: &str) -> Result<(x::SockaddrUn, u32), String> {
    let mut addr = x::SockaddrUn {
        len: 0,
        family: x::AF_UNIX as u8,
        path: [0u8; 104],
    };
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.len() + 1 > addr.path.len() {
        return Err("Wayland socket path length invalid".to_string());
    }
    addr.len = (2 + bytes.len() + 1) as u8;
    addr.path[..bytes.len()].copy_from_slice(bytes);
    Ok((addr, (2 + bytes.len() + 1) as u32))
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn create_shm_file(size: usize) -> Result<c_int, String> {
    #[cfg(target_os = "linux")]
    let fd = unsafe { x::memfd_create(c"rgy-wayland-shm".as_ptr(), x::MFD_CLOEXEC) };
    #[cfg(target_os = "freebsd")]
    let fd = {
        let name = alloc::format!("/rgy-wl-{}-{}\0", unsafe { x::getpid() }, x::monotonic_ms());
        let fd = unsafe {
            x::shm_open(
                name.as_ptr().cast::<core::ffi::c_char>(),
                x::O_RDWR | x::O_CREAT | x::O_EXCL | x::O_CLOEXEC,
                0o600,
            )
        };
        if fd >= 0 {
            unsafe { x::shm_unlink(name.as_ptr().cast::<core::ffi::c_char>()) };
        }
        fd
    };
    if fd < 0 {
        return Err("could not allocate Wayland shared memory fd".to_string());
    }
    if unsafe { x::ftruncate(fd, size as i64) } != 0 {
        unsafe { x::close(fd) };
        return Err("could not size Wayland shared memory buffer".to_string());
    }
    Ok(fd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_parses_framed_wayland_messages() {
        let raw = Msg::new(2, wl_registry::BIND)
            .u32(7)
            .str("wl_shm")
            .u32(1)
            .u32(3)
            .finish();
        let (obj, op, payload, used) = parse_event(&raw).expect("valid frame");
        assert_eq!(obj, 2);
        assert_eq!(op, wl_registry::BIND);
        assert_eq!(used, raw.len());
        let mut r = Reader::new(payload);
        assert_eq!(r.u32(), Some(7));
        assert_eq!(r.str(), Some("wl_shm"));
        assert_eq!(r.u32(), Some(1));
        assert_eq!(r.u32(), Some(3));
        assert!(parse_event(&raw[..raw.len() - 1]).is_none());
    }

    #[test]
    fn resolves_wayland_socket_path() {
        assert_eq!(
            socket_path(Some("wayland-1"), Some("/run/user/1000")).as_deref(),
            Some("/run/user/1000/wayland-1")
        );
        assert_eq!(
            socket_path(Some("/tmp/custom-wl"), Some("/run/user/1000")).as_deref(),
            Some("/tmp/custom-wl")
        );
        assert_eq!(socket_path(None, Some("/run/user/1000")), None);
        assert_eq!(socket_path(Some("wayland-0"), None), None);
    }

    #[test]
    fn decodes_signed_fixed_point() {
        let raw = Msg::new(5, wl_pointer::EV_MOTION)
            .u32(10)
            .i32(256 * 12 + 128)
            .i32(-256 * 4)
            .finish();
        let (_, _, payload, _) = parse_event(&raw).unwrap();
        let mut r = Reader::new(payload);
        assert_eq!(r.u32(), Some(10));
        assert_eq!(r.fixed(), Some(12.5));
        assert_eq!(r.fixed(), Some(-4.0));
    }

    #[test]
    fn encodes_xdg_output_manager_and_decodes_logical_size() {
        let req = Msg::new(7, zxdg_output_manager_v1::GET_XDG_OUTPUT)
            .u32(42)
            .u32(11)
            .finish();
        let (obj, op, payload, used) = parse_event(&req).expect("valid get_xdg_output");
        assert_eq!((obj, op, used), (7, 1, req.len()));
        let mut r = Reader::new(payload);
        assert_eq!(r.u32(), Some(42));
        assert_eq!(r.u32(), Some(11));

        let ev = Msg::new(42, zxdg_output_v1::EV_LOGICAL_SIZE)
            .i32(2560)
            .i32(1440)
            .finish();
        let (obj, op, payload, _) = parse_event(&ev).expect("valid logical_size");
        assert_eq!((obj, op), (42, 1));
        let mut r = Reader::new(payload);
        assert_eq!((r.i32(), r.i32()), (Some(2560), Some(1440)));

        let enter = Msg::new(9, wl_surface::EV_ENTER).u32(11).finish();
        let (obj, op, payload, _) = parse_event(&enter).expect("valid surface enter");
        assert_eq!((obj, op), (9, 0));
        assert_eq!(Reader::new(payload).u32(), Some(11));
    }

    #[test]
    fn encodes_xdg_activation_v1_token_flow() {
        let req = Msg::new(15, xdg_activation_v1::GET_ACTIVATION_TOKEN)
            .u32(99)
            .finish();
        let (obj, op, payload, _) = parse_event(&req).expect("get_activation_token");
        assert_eq!((obj, op), (15, 1));
        assert_eq!(Reader::new(payload).u32(), Some(99));

        let set_serial = Msg::new(99, xdg_activation_token_v1::SET_SERIAL)
            .u32(777)
            .u32(4)
            .finish();
        let (obj, op, payload, _) = parse_event(&set_serial).expect("set_serial");
        assert_eq!((obj, op), (99, 0));
        let mut r = Reader::new(payload);
        assert_eq!((r.u32(), r.u32()), (Some(777), Some(4)));

        let done = Msg::new(99, xdg_activation_token_v1::EV_DONE)
            .str("tok-abc-123")
            .finish();
        let (obj, op, payload, _) = parse_event(&done).expect("token done");
        assert_eq!((obj, op), (99, 0));
        assert_eq!(Reader::new(payload).str(), Some("tok-abc-123"));
    }

    #[test]
    fn encodes_xdg_toplevel_move_and_size_bounds() {
        let mv = Msg::new(20, xdg_toplevel::MOVE).u32(4).u32(88).finish();
        let (obj, op, payload, _) = parse_event(&mv).expect("move");
        assert_eq!((obj, op), (20, 5));
        let mut r = Reader::new(payload);
        assert_eq!((r.u32(), r.u32()), (Some(4), Some(88)));

        let min = Msg::new(20, xdg_toplevel::SET_MIN_SIZE)
            .i32(680)
            .i32(420)
            .finish();
        let (obj, op, payload, _) = parse_event(&min).expect("set_min_size");
        assert_eq!((obj, op), (20, 8));
        let mut r = Reader::new(payload);
        assert_eq!((r.i32(), r.i32()), (Some(680), Some(420)));

        let max = Msg::new(20, xdg_toplevel::SET_MAX_SIZE)
            .i32(680)
            .i32(420)
            .finish();
        let (obj, op, payload, _) = parse_event(&max).expect("set_max_size");
        assert_eq!((obj, op), (20, 7));
        let mut r = Reader::new(payload);
        assert_eq!((r.i32(), r.i32()), (Some(680), Some(420)));

        let geom = Msg::new(21, xdg_surface::SET_WINDOW_GEOMETRY)
            .i32(0)
            .i32(0)
            .i32(680)
            .i32(420)
            .finish();
        let (obj, op, payload, _) = parse_event(&geom).expect("set_window_geometry");
        assert_eq!((obj, op), (21, 3));
        let mut r = Reader::new(payload);
        assert_eq!(
            (r.i32(), r.i32(), r.i32(), r.i32()),
            (Some(0), Some(0), Some(680), Some(420))
        );
    }

    #[test]
    fn formats_wl_display_error_events() {
        let ev = Msg::new(WL_DISPLAY_ID, wl_display::EV_ERROR)
            .u32(12)
            .u32(1)
            .str("invalid method")
            .finish();
        let (obj, op, payload, _) = parse_event(&ev).expect("wl_display.error");
        assert_eq!((obj, op), (WL_DISPLAY_ID, wl_display::EV_ERROR));
        let mut r = Reader::new(payload);
        let msg = format_display_error(r.u32().unwrap(), r.u32().unwrap(), r.str().unwrap());
        assert_eq!(
            msg,
            "Wayland protocol error on object 12 (code 1): invalid method"
        );
        assert_eq!(
            format_display_error(5, 2, ""),
            "Wayland protocol error on object 5 (code 2)"
        );
    }

    #[test]
    fn encodes_dnd_set_actions_and_discrete_axis() {
        let act = Msg::new(30, wl_data_offer::SET_ACTIONS)
            .u32(wl_data_offer::DND_ACTION_COPY)
            .u32(wl_data_offer::DND_ACTION_COPY)
            .finish();
        let (obj, op, payload, _) = parse_event(&act).expect("set_actions");
        assert_eq!((obj, op), (30, 4));
        let mut r = Reader::new(payload);
        assert_eq!((r.u32(), r.u32()), (Some(1), Some(1)));

        let disc = Msg::new(7, wl_pointer::EV_AXIS_DISCRETE)
            .u32(wl_pointer::AXIS_VERTICAL)
            .i32(1)
            .finish();
        let (obj, op, payload, _) = parse_event(&disc).expect("axis_discrete");
        assert_eq!((obj, op), (7, 8));
        let mut r = Reader::new(payload);
        assert_eq!((r.u32(), r.i32()), (Some(0), Some(1)));
    }
}
