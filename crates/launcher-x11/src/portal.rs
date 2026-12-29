// SPDX-License-Identifier: AGPL-3.0-only

//! Persistent native D-Bus client for `org.freedesktop.portal.GlobalShortcuts`
//! and live KDE `org.kde.KGlobalAccel` shortcut updates (`no_std` + `alloc`).
//!
//! `xdg-desktop-portal` ties every `org.freedesktop.portal.Session` to the
//! unique D-Bus bus name (`:1.xxx`) that called `CreateSession`, and unicasts
//! `GlobalShortcuts.Activated` signals exclusively to that connection. Running
//! `CreateSession`, `BindShortcuts`, `Request.Response`, and `Activated` over
//! one persistent [`dbus::Connection`] keeps the session alive for the lifetime
//! of the launcher with zero external `gdbus`/`glib2` dependency.

use alloc::string::{String, ToString};
use core::ffi::{c_int, c_short, c_void};

use crate::dbus::{self, Connection, Encoder, Message, Reader};
use crate::{runtime, x};

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_GLOBAL_SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const PORTAL_REQUEST: &str = "org.freedesktop.portal.Request";
const PORTAL_SESSION: &str = "org.freedesktop.portal.Session";
const HOST_REGISTRY: &str = "org.freedesktop.host.portal.Registry";

const KGLOBALACCEL_DEST: &str = "org.kde.kglobalaccel";
const KGLOBALACCEL_PATH: &str = "/kglobalaccel";
const KGLOBALACCEL_IFACE: &str = "org.kde.KGlobalAccel";

/// Stable `session_handle_token` so `xdg-desktop-portal-kde` (`token_rgxy_shortcuts`
/// or `rgxy`) persists the shortcut across launcher restarts instead of creating a
/// new `_{pid}` entry in `kglobalshortcutsrc` on every launch.
pub const SESSION_TOKEN: &str = "rgxy_shortcuts";

const CREATE_TOKEN: &str = "rgy_create";
const BIND_TOKEN: &str = "rgy_bind";
const CREATE_RESPONSE_TIMEOUT_MS: u64 = 5_000;
/// Allows interactive desktop shortcut confirmation dialogs (KDE / GNOME) time
/// for user input while remaining immediately cancellable via [`StopPipe`].
const BIND_RESPONSE_TIMEOUT_MS: u64 = 60_000;

/// Why a Wayland `GlobalShortcuts` portal session could not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalError {
    /// Session D-Bus socket could not be opened or authenticated.
    NoBus,
    /// `xdg-desktop-portal` or its `GlobalShortcuts` backend is unavailable.
    NoPortal,
    /// `BindShortcuts` was cancelled or rejected by the portal backend.
    BindRefused,
    /// The D-Bus connection or portal dropped after binding.
    Lost,
}

/// Outcome of `BindShortcuts` once `Request.Response` returns `code == 0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortalBind {
    /// `"toggle"` is actively bound (carries `trigger_description`, if reported).
    Bound(String),
    /// `"toggle"` was registered with an empty `trigger_description` (for example on
    /// KDE Plasma when `Alt+Space` is already owned by `KRunner` during `Autoloading`).
    Unbound,
}

/// Non-blocking self-pipe pair used to interrupt a running portal monitor cleanly.
pub struct StopPipe {
    read_fd: c_int,
    write_fd: c_int,
}

impl StopPipe {
    /// Create a non-blocking, close-on-exec wake socket pair.
    pub fn new() -> Option<StopPipe> {
        let mut pair: [c_int; 2] = [-1, -1];
        let rc = unsafe {
            x::socketpair(
                x::AF_UNIX,
                x::SOCK_STREAM | x::SOCK_CLOEXEC | x::SOCK_NONBLOCK,
                0,
                pair.as_mut_ptr(),
            )
        };
        if rc != 0 {
            return None;
        }
        Some(StopPipe {
            read_fd: pair[0],
            write_fd: pair[1],
        })
    }

    /// Read descriptor passed into [`run_session`].
    pub fn read_fd(&self) -> c_int {
        self.read_fd
    }

    /// Duplicate a standalone trigger handle whose [`StopTrigger::signal`] wakes `read_fd`.
    pub fn split(self) -> (StopRead, StopTrigger) {
        let read_fd = self.read_fd;
        let write_fd = self.write_fd;
        core::mem::forget(self);
        (StopRead { fd: read_fd }, StopTrigger { fd: write_fd })
    }
}

impl Drop for StopPipe {
    fn drop(&mut self) {
        if self.read_fd >= 0 {
            unsafe { x::close(self.read_fd) };
        }
        if self.write_fd >= 0 {
            unsafe { x::close(self.write_fd) };
        }
    }
}

/// Read end of a [`StopPipe`], owned by the portal background thread.
pub struct StopRead {
    fd: c_int,
}

impl StopRead {
    pub fn fd(&self) -> c_int {
        self.fd
    }
}

impl Drop for StopRead {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe { x::close(self.fd) };
        }
    }
}

/// Write end of a [`StopPipe`], used by the UI thread to stop or rebind the portal session.
pub struct StopTrigger {
    fd: c_int,
}

impl StopTrigger {
    /// Wake the portal loop immediately.
    pub fn signal(&self) {
        if self.fd >= 0 {
            let byte = 1u8;
            unsafe {
                let _ = x::write(self.fd, (&raw const byte).cast::<c_void>(), 1);
            }
        }
    }
}

impl Drop for StopTrigger {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe { x::close(self.fd) };
        }
    }
}

/// Connect to the session D-Bus and run one persistent `GlobalShortcuts` portal session
/// until `stop_read_fd` fires or the bus disconnects.
///
/// When `force_kde_qt_key` is `Some(qt_combined)` (set only when the user explicitly
/// changes the hotkey inside `rgxy` Settings on KDE), also updates the portal component's
/// `"toggle"` shortcut in `org.kde.KGlobalAccel` so `KGlobalAccel::Autoloading` does not
/// ignore the user's new key choice.
pub fn connect_and_run_session(
    stop_read_fd: c_int,
    preferred_trigger: Option<&str>,
    description: &str,
    force_kde_qt_key: Option<i32>,
    on_bound: &mut dyn FnMut(PortalBind),
    on_toggle: &mut dyn FnMut(),
) -> Result<(), PortalError> {
    let mut conn = Connection::connect_session().map_err(|_| PortalError::NoBus)?;
    let _ = conn.hello().map_err(|_| PortalError::NoBus)?;
    run_session_on(
        &mut conn,
        stop_read_fd,
        preferred_trigger,
        description,
        force_kde_qt_key,
        on_bound,
        on_toggle,
    )
}

/// Run the portal session lifecycle over an established [`Connection`] (exposed to unit tests).
pub(crate) fn run_session_on(
    conn: &mut Connection,
    stop_read_fd: c_int,
    preferred_trigger: Option<&str>,
    description: &str,
    force_kde_qt_key: Option<i32>,
    on_bound: &mut dyn FnMut(PortalBind),
    on_toggle: &mut dyn FnMut(),
) -> Result<(), PortalError> {
    if stop_signalled(stop_read_fd) {
        return Ok(());
    }

    // Best-effort host app ID claim (`xdg-desktop-portal` >= 1.18 with `rgxy.desktop` installed).
    let mut scratch = [0u8; 2048];
    let _ = conn.call_method(
        PORTAL_DEST,
        PORTAL_PATH,
        HOST_REGISTRY,
        "Register",
        "sa{sv}",
        |e| {
            e.string("rgxy");
            e.array(8, |_| {});
        },
        &mut scratch,
    );

    conn.add_match("type='signal',interface='org.freedesktop.portal.Request',member='Response'")
        .map_err(|_| PortalError::NoBus)?;
    conn.add_match(
        "type='signal',interface='org.freedesktop.portal.GlobalShortcuts',member='Activated'",
    )
    .map_err(|_| PortalError::NoBus)?;

    // 1. CreateSession
    let reply_len = conn
        .call_method(
            PORTAL_DEST,
            PORTAL_PATH,
            PORTAL_GLOBAL_SHORTCUTS,
            "CreateSession",
            "a{sv}",
            |e| {
                e.array(8, |e| {
                    encode_sv_str(e, "handle_token", CREATE_TOKEN);
                    encode_sv_str(e, "session_handle_token", SESSION_TOKEN);
                });
            },
            &mut scratch,
        )
        .map_err(|_| PortalError::NoPortal)?;
    let create_req_path = parse_object_path_reply(&scratch[..reply_len])
        .ok_or(PortalError::NoPortal)?
        .to_string();

    let session_path = match wait_for_request_response(
        conn,
        stop_read_fd,
        &create_req_path,
        CREATE_TOKEN,
        CREATE_RESPONSE_TIMEOUT_MS,
        parse_create_session_response,
    )? {
        WaitOutcome::Stopped => return Ok(()),
        WaitOutcome::Response(Some(path)) => path,
        WaitOutcome::Response(None) => return Err(PortalError::NoPortal),
    };

    // 2. BindShortcuts
    let bind_reply_len = match conn.call_method(
        PORTAL_DEST,
        PORTAL_PATH,
        PORTAL_GLOBAL_SHORTCUTS,
        "BindShortcuts",
        "oa(sa{sv})sa{sv}",
        |e| {
            e.object_path(&session_path);
            e.array(8, |e| {
                e.structure(|e| {
                    e.string("toggle");
                    e.array(8, |e| {
                        encode_sv_str(e, "description", description);
                        if let Some(trig) = preferred_trigger.filter(|s| !s.is_empty()) {
                            encode_sv_str(e, "preferred_trigger", trig);
                        }
                    });
                });
            });
            e.string("");
            e.array(8, |e| {
                encode_sv_str(e, "handle_token", BIND_TOKEN);
            });
        },
        &mut scratch,
    ) {
        Ok(n) => n,
        Err(_) => {
            close_portal_session(conn, &session_path);
            return Err(PortalError::BindRefused);
        }
    };
    let Some(bind_req_path) =
        parse_object_path_reply(&scratch[..bind_reply_len]).map(str::to_string)
    else {
        close_portal_session(conn, &session_path);
        return Err(PortalError::BindRefused);
    };

    let mut bind_state = match wait_for_request_response(
        conn,
        stop_read_fd,
        &bind_req_path,
        BIND_TOKEN,
        BIND_RESPONSE_TIMEOUT_MS,
        parse_bind_shortcuts_response,
    ) {
        Ok(WaitOutcome::Stopped) => {
            close_portal_session(conn, &session_path);
            return Ok(());
        }
        Ok(WaitOutcome::Response(Some(bind))) => bind,
        Ok(WaitOutcome::Response(None)) => {
            close_portal_session(conn, &session_path);
            return Err(PortalError::BindRefused);
        }
        Err(err) => {
            close_portal_session(conn, &session_path);
            return Err(err);
        }
    };

    // When the user explicitly changed the hotkey inside `rgxy` Settings on KDE,
    // update the existing portal component in `org.kde.KGlobalAccel` directly.
    if let Some(qt_combined) = force_kde_qt_key
        && update_kde_portal_component_key(conn, description, qt_combined)
        && matches!(bind_state, PortalBind::Unbound)
    {
        bind_state = PortalBind::Bound(preferred_trigger.unwrap_or_default().to_string());
    }

    on_bound(bind_state);

    // 3. Monitor `GlobalShortcuts.Activated` on the persistent connection until stopped.
    let mut msg_buf = [0u8; 4096];
    let poll_in = x::POLLIN as c_short;
    let poll_end = (x::POLLERR | x::POLLHUP) as c_short;
    loop {
        while let Some(used) = conn
            .take_message_into(&mut msg_buf)
            .map_err(|_| PortalError::Lost)?
        {
            if let Ok(Some((msg, _))) = dbus::parse_message(&msg_buf[..used])
                && handle_activated_signal(&msg, &session_path)
            {
                on_toggle();
            }
        }

        let mut fds = [
            x::pollfd {
                fd: conn.fd(),
                events: poll_in,
                revents: 0,
            },
            x::pollfd {
                fd: stop_read_fd,
                events: poll_in,
                revents: 0,
            },
        ];
        let count = if stop_read_fd >= 0 { 2 } else { 1 };
        let rc = unsafe { x::poll(fds.as_mut_ptr(), count, -1) };
        if rc < 0 {
            if x::last_error() == x::EINTR {
                continue;
            }
            close_portal_session(conn, &session_path);
            return Err(PortalError::Lost);
        }
        if count == 2 && fds[1].revents & (poll_in | poll_end) != 0 {
            drain_fd(stop_read_fd);
            close_portal_session(conn, &session_path);
            return Ok(());
        }
        if fds[0].revents & (poll_in | poll_end) != 0 {
            loop {
                match conn.read_chunk() {
                    Ok(true) => continue,
                    Ok(false) => break,
                    Err(_) => return Err(PortalError::Lost),
                }
            }
        }
    }
}

/// Apply or clear a foreign shortcut in KDE's running `kglobalacceld` over D-Bus
/// (`org.kde.KGlobalAccel.setForeignShortcutKeys`), returning `true` when `kglobalaccel`
/// accepted the call.
///
/// Passing `Some(qt_combined)` binds `[([qt_combined, 0, 0, 0],)]` immediately (and
/// automatically resolves conflicts such as `Alt+Space` in `kglobalacceld`); passing
/// `None` unbinds the action (`[]`).
pub fn set_kde_foreign_shortcut_live(
    component_unique: &str,
    action_unique: &str,
    component_friendly: &str,
    action_friendly: &str,
    qt_combined: Option<i32>,
) -> bool {
    let Ok(mut conn) = Connection::connect_session() else {
        return false;
    };
    if conn.hello().is_err() {
        return false;
    }
    set_kde_foreign_shortcut_on(
        &mut conn,
        component_unique,
        action_unique,
        component_friendly,
        action_friendly,
        qt_combined,
    )
}

pub(crate) fn set_kde_foreign_shortcut_on(
    conn: &mut Connection,
    component_unique: &str,
    action_unique: &str,
    component_friendly: &str,
    action_friendly: &str,
    qt_combined: Option<i32>,
) -> bool {
    let mut scratch = [0u8; 1024];
    conn.call_method(
        KGLOBALACCEL_DEST,
        KGLOBALACCEL_PATH,
        KGLOBALACCEL_IFACE,
        "setForeignShortcutKeys",
        "asa(ai)",
        |e| {
            e.array(4, |e| {
                e.string(component_unique);
                e.string(action_unique);
                e.string(component_friendly);
                e.string(action_friendly);
            });
            e.array(8, |e| {
                if let Some(code) = qt_combined {
                    e.structure(|e| {
                        e.array(4, |e| {
                            e.i32(code);
                            e.i32(0);
                            e.i32(0);
                            e.i32(0);
                        });
                    });
                }
            });
        },
        &mut scratch,
    )
    .is_ok()
}

fn update_kde_portal_component_key(conn: &mut Connection, description: &str, qt_key: i32) -> bool {
    let mut scratch = [0u8; 1024];
    for candidate in ["rgxy", "rgxy.desktop", "token_rgxy_shortcuts"] {
        let exists = conn
            .call_method(
                KGLOBALACCEL_DEST,
                KGLOBALACCEL_PATH,
                KGLOBALACCEL_IFACE,
                "getComponent",
                "s",
                |e| e.string(candidate),
                &mut scratch,
            )
            .is_ok();
        if exists
            && set_kde_foreign_shortcut_on(
                conn,
                candidate,
                "toggle",
                "rgxy",
                description,
                Some(qt_key),
            )
        {
            return true;
        }
    }
    false
}

fn close_portal_session(conn: &mut Connection, session_path: &str) {
    let mut scratch = [0u8; 512];
    let _ = conn.call_method(
        PORTAL_DEST,
        session_path,
        PORTAL_SESSION,
        "Close",
        "",
        |_| {},
        &mut scratch,
    );
}

fn encode_sv_str(e: &mut Encoder<'_>, key: &str, val: &str) {
    e.structure(|e| {
        e.string(key);
        e.variant("s", |e| e.string(val));
    });
}

fn parse_object_path_reply(bytes: &[u8]) -> Option<&str> {
    let (msg, _) = dbus::parse_message(bytes).ok()??;
    if msg.kind != dbus::METHOD_RETURN {
        return None;
    }
    msg.reader().object_path().ok()
}

enum WaitOutcome<T> {
    Stopped,
    Response(Option<T>),
}

fn wait_for_request_response<T>(
    conn: &mut Connection,
    stop_read_fd: c_int,
    expected_path: &str,
    handle_token: &str,
    timeout_ms: u64,
    decode: fn(&Message<'_>) -> Option<T>,
) -> Result<WaitOutcome<T>, PortalError> {
    let deadline = x::monotonic_ms().saturating_add(timeout_ms);
    let mut msg_buf = [0u8; 8192];
    let poll_in = x::POLLIN as c_short;
    let poll_end = (x::POLLERR | x::POLLHUP) as c_short;
    let suffix_slash = alloc::format!("/{handle_token}");

    loop {
        while let Some(used) = conn
            .take_message_into(&mut msg_buf)
            .map_err(|_| PortalError::Lost)?
        {
            if let Ok(Some((msg, _))) = dbus::parse_message(&msg_buf[..used])
                && msg.kind == dbus::SIGNAL
                && msg.interface == Some(PORTAL_REQUEST)
                && msg.member == Some("Response")
                && msg
                    .path
                    .is_some_and(|p| p == expected_path || p.ends_with(&suffix_slash))
            {
                return Ok(WaitOutcome::Response(decode(&msg)));
            }
        }

        if stop_signalled(stop_read_fd) {
            return Ok(WaitOutcome::Stopped);
        }

        let Some(left) = deadline
            .checked_sub(x::monotonic_ms())
            .filter(|left| *left > 0)
        else {
            return Err(PortalError::NoPortal);
        };

        let mut fds = [
            x::pollfd {
                fd: conn.fd(),
                events: poll_in,
                revents: 0,
            },
            x::pollfd {
                fd: stop_read_fd,
                events: poll_in,
                revents: 0,
            },
        ];
        let count = if stop_read_fd >= 0 { 2 } else { 1 };
        let wait = left.min(i32::MAX as u64) as c_int;
        let rc = unsafe { x::poll(fds.as_mut_ptr(), count, wait) };
        if rc < 0 {
            if x::last_error() == x::EINTR {
                continue;
            }
            return Err(PortalError::Lost);
        }
        if rc == 0 {
            return Err(PortalError::NoPortal);
        }
        if count == 2 && fds[1].revents & (poll_in | poll_end) != 0 {
            drain_fd(stop_read_fd);
            return Ok(WaitOutcome::Stopped);
        }
        if fds[0].revents & (poll_in | poll_end) != 0 {
            loop {
                match conn.read_chunk() {
                    Ok(true) => continue,
                    Ok(false) => break,
                    Err(_) => return Err(PortalError::Lost),
                }
            }
        }
    }
}

fn parse_create_session_response(msg: &Message<'_>) -> Option<String> {
    let mut r = msg.reader();
    let code = r.u32().ok()?;
    if code != 0 {
        return None;
    }
    let dict = r.array_body(8).ok()?;
    let mut dr = Reader::new(dict);
    while dr.remaining() > 0 {
        dr.align(8).ok()?;
        let key = dr.string().ok()?;
        let sig = dr.signature().ok()?;
        if key == "session_handle" && (sig == "s" || sig == "o") {
            let path = dr.string().ok()?;
            if !path.is_empty() {
                return Some(path.to_string());
            }
        } else {
            dr.skip_value(sig).ok()?;
        }
    }
    None
}

fn parse_bind_shortcuts_response(msg: &Message<'_>) -> Option<PortalBind> {
    let mut r = msg.reader();
    let code = r.u32().ok()?;
    if code != 0 {
        return None;
    }
    let dict = r.array_body(8).ok()?;
    let mut dr = Reader::new(dict);
    let mut saw_shortcuts = false;
    let mut toggle_trigger: Option<String> = None;

    while dr.remaining() > 0 {
        dr.align(8).ok()?;
        let key = dr.string().ok()?;
        let sig = dr.signature().ok()?;
        if key == "shortcuts" && sig == "a(sa{sv})" {
            saw_shortcuts = true;
            let list_bytes = dr.array_body(8).ok()?;
            let mut lr = Reader::new(list_bytes);
            while lr.remaining() > 0 {
                lr.align(8).ok()?;
                let id = lr.string().ok()?;
                let props = lr.array_body(8).ok()?;
                if id == "toggle" {
                    let mut pr = Reader::new(props);
                    let mut desc = String::new();
                    while pr.remaining() > 0 {
                        pr.align(8).ok()?;
                        let pk = pr.string().ok()?;
                        let psig = pr.signature().ok()?;
                        if pk == "trigger_description" && psig == "s" {
                            desc = pr.string().ok()?.to_string();
                        } else {
                            pr.skip_value(psig).ok()?;
                        }
                    }
                    toggle_trigger = Some(desc);
                }
            }
        } else {
            dr.skip_value(sig).ok()?;
        }
    }

    if !saw_shortcuts {
        return Some(PortalBind::Bound(String::new()));
    }
    match toggle_trigger {
        Some(trigger) if !trigger.trim().is_empty() => Some(PortalBind::Bound(trigger)),
        _ => Some(PortalBind::Unbound),
    }
}

fn handle_activated_signal(msg: &Message<'_>, expected_session: &str) -> bool {
    if msg.kind != dbus::SIGNAL
        || msg.interface != Some(PORTAL_GLOBAL_SHORTCUTS)
        || msg.member != Some("Activated")
    {
        return false;
    }
    let mut r = msg.reader();
    let Ok(session) = r.object_path() else {
        return false;
    };
    let Ok(shortcut_id) = r.string() else {
        return false;
    };
    if session != expected_session || shortcut_id != "toggle" {
        return false;
    }
    if r.u64().is_ok()
        && let Ok(opts) = r.array_body(8)
    {
        let mut or = Reader::new(opts);
        while or.remaining() > 0 {
            if or.align(8).is_err() {
                break;
            }
            let Ok(k) = or.string() else { break };
            let Ok(vsig) = or.signature() else { break };
            if k == "activation_token" && vsig == "s" {
                if let Ok(tok) = or.string() {
                    runtime::set_wayland_incoming_activation_token(tok);
                }
            } else if or.skip_value(vsig).is_err() {
                break;
            }
        }
    }
    true
}

fn stop_signalled(stop_read_fd: c_int) -> bool {
    if stop_read_fd < 0 {
        return false;
    }
    let poll_in = x::POLLIN as c_short;
    let poll_end = (x::POLLERR | x::POLLHUP) as c_short;
    let mut pfd = x::pollfd {
        fd: stop_read_fd,
        events: poll_in,
        revents: 0,
    };
    let rc = unsafe { x::poll(&mut pfd, 1, 0) };
    if rc > 0 && pfd.revents & (poll_in | poll_end) != 0 {
        drain_fd(stop_read_fd);
        return true;
    }
    false
}

fn drain_fd(fd: c_int) {
    if fd < 0 {
        return;
    }
    let mut buf = [0u8; 32];
    loop {
        let n = unsafe { x::read(fd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
        if n <= 0 {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn socket_pair() -> (c_int, c_int) {
        let mut pair: [c_int; 2] = [-1, -1];
        let rc = unsafe {
            x::socketpair(
                x::AF_UNIX,
                x::SOCK_STREAM | x::SOCK_CLOEXEC | x::SOCK_NONBLOCK,
                0,
                pair.as_mut_ptr(),
            )
        };
        assert_eq!(rc, 0);
        (pair[0], pair[1])
    }

    fn read_exact_by(fd: c_int, out: &mut [u8], deadline: u64) -> Option<()> {
        let mut at = 0;
        while at < out.len() {
            let n = unsafe { x::read(fd, out[at..].as_mut_ptr().cast(), out.len() - at) };
            if n > 0 {
                at += n as usize;
                continue;
            }
            let err = x::last_error();
            if n < 0 && err == x::EAGAIN && dbus::ready_by(fd, x::POLLIN, deadline) == Ok(true) {
                continue;
            }
            return None;
        }
        Some(())
    }

    fn recv_dbus_msg(fd: c_int) -> Option<Vec<u8>> {
        let deadline = x::monotonic_ms().saturating_add(1_500);
        let mut head = [0u8; 16];
        read_exact_by(fd, &mut head, deadline)?;
        let body = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let fields = u32::from_le_bytes([head[12], head[13], head[14], head[15]]) as usize;
        let mut bytes = head.to_vec();
        bytes.resize(16 + fields.div_ceil(8) * 8 + body, 0);
        read_exact_by(fd, &mut bytes[16..], deadline)?;
        Some(bytes)
    }

    fn write_all(fd: c_int, bytes: &[u8]) {
        let mut at = 0;
        while at < bytes.len() {
            let n =
                unsafe { x::write(fd, bytes[at..].as_ptr().cast::<c_void>(), bytes.len() - at) };
            assert!(n > 0);
            at += n as usize;
        }
    }

    fn send_return(fd: c_int, reply_to: u32, sig: &str, body: impl FnOnce(&mut Encoder)) {
        let mut buf = [0u8; 1024];
        let len = dbus::encode_message(
            &mut buf,
            dbus::METHOD_RETURN,
            0,
            100 + reply_to,
            &[dbus::Field {
                code: dbus::FIELD_REPLY_SERIAL,
                value: dbus::FieldValue::U32(reply_to),
            }],
            sig,
            body,
        )
        .unwrap();
        write_all(fd, &buf[..len]);
    }

    fn send_signal(
        fd: c_int,
        path: &str,
        iface: &str,
        member: &str,
        sig: &str,
        body: impl FnOnce(&mut Encoder),
    ) {
        let mut buf = [0u8; 2048];
        let len = dbus::encode_message(
            &mut buf,
            dbus::SIGNAL,
            dbus::FLAG_NO_REPLY_EXPECTED,
            900,
            &[
                dbus::Field {
                    code: dbus::FIELD_PATH,
                    value: dbus::FieldValue::ObjectPath(path),
                },
                dbus::Field {
                    code: dbus::FIELD_INTERFACE,
                    value: dbus::FieldValue::Str(iface),
                },
                dbus::Field {
                    code: dbus::FIELD_MEMBER,
                    value: dbus::FieldValue::Str(member),
                },
            ],
            sig,
            body,
        )
        .unwrap();
        write_all(fd, &buf[..len]);
    }

    #[test]
    fn persistent_portal_session_sends_preferred_trigger_activates_and_closes_cleanly() {
        let _turn = runtime::tests::the_turn();
        let _ = runtime::take_wayland_incoming_activation_token();

        let (client_fd, bus_fd) = socket_pair();
        let (stop_read, stop_trigger) = StopPipe::new().unwrap().split();
        let toggles = Arc::new(AtomicUsize::new(0));
        let toggles_worker = Arc::clone(&toggles);

        let server = std::thread::spawn(move || {
            // 1. Registry.Register("rgxy", {})
            let raw = recv_dbus_msg(bus_fd).expect("Registry.Register");
            let (m, _) = dbus::parse_message(&raw).unwrap().unwrap();
            assert_eq!(m.interface, Some(HOST_REGISTRY));
            assert_eq!(m.member, Some("Register"));
            assert_eq!(m.reader().string().unwrap(), "rgxy");
            send_return(bus_fd, m.serial, "", |_| {});

            // 2 & 3. AddMatch x 2
            for _ in 0..2 {
                let raw = recv_dbus_msg(bus_fd).expect("AddMatch");
                let (m, _) = dbus::parse_message(&raw).unwrap().unwrap();
                assert_eq!(m.member, Some("AddMatch"));
                send_return(bus_fd, m.serial, "", |_| {});
            }

            // 4. CreateSession — verify stable SESSION_TOKEN (no _{pid})
            let raw = recv_dbus_msg(bus_fd).expect("CreateSession");
            let (m, _) = dbus::parse_message(&raw).unwrap().unwrap();
            assert_eq!(m.interface, Some(PORTAL_GLOBAL_SHORTCUTS));
            assert_eq!(m.member, Some("CreateSession"));
            let mut r = m.reader();
            let opts = r.array_body(8).unwrap();
            let mut or = Reader::new(opts);
            let mut saw_stable_token = false;
            while or.remaining() > 0 {
                or.align(8).unwrap();
                let k = or.string().unwrap();
                let vs = or.signature().unwrap();
                if k == "session_handle_token" {
                    assert_eq!(vs, "s");
                    assert_eq!(or.string().unwrap(), "rgxy_shortcuts");
                    saw_stable_token = true;
                } else {
                    or.skip_value(vs).unwrap();
                }
            }
            assert!(saw_stable_token);

            let create_req = "/org/freedesktop/portal/desktop/request/1_77/rgy_create";
            let sess_path = "/org/freedesktop/portal/desktop/session/1_77/rgxy_shortcuts";
            send_return(bus_fd, m.serial, "o", |e| e.object_path(create_req));
            send_signal(
                bus_fd,
                create_req,
                PORTAL_REQUEST,
                "Response",
                "ua{sv}",
                |e| {
                    e.u32(0);
                    e.array(8, |e| {
                        encode_sv_str(e, "session_handle", sess_path);
                    });
                },
            );

            // 5. BindShortcuts — verify `'preferred_trigger': <'ALT+space'>`
            let raw = recv_dbus_msg(bus_fd).expect("BindShortcuts");
            let (m, _) = dbus::parse_message(&raw).unwrap().unwrap();
            assert_eq!(m.member, Some("BindShortcuts"));
            let mut r = m.reader();
            assert_eq!(r.object_path().unwrap(), sess_path);
            let shortcuts = r.array_body(8).unwrap();
            let mut sr = Reader::new(shortcuts);
            sr.align(8).unwrap();
            assert_eq!(sr.string().unwrap(), "toggle");
            let props = sr.array_body(8).unwrap();
            let mut pr = Reader::new(props);
            let mut saw_pref = None;
            while pr.remaining() > 0 {
                pr.align(8).unwrap();
                let k = pr.string().unwrap();
                let vs = pr.signature().unwrap();
                if k == "preferred_trigger" {
                    assert_eq!(vs, "s");
                    saw_pref = Some(pr.string().unwrap().to_string());
                } else {
                    pr.skip_value(vs).unwrap();
                }
            }
            assert_eq!(saw_pref.as_deref(), Some("ALT+space"));

            let bind_req = "/org/freedesktop/portal/desktop/request/1_77/rgy_bind";
            send_return(bus_fd, m.serial, "o", |e| e.object_path(bind_req));
            send_signal(
                bus_fd,
                bind_req,
                PORTAL_REQUEST,
                "Response",
                "ua{sv}",
                |e| {
                    e.u32(0);
                    e.array(8, |e| {
                        e.structure(|e| {
                            e.string("shortcuts");
                            e.variant("a(sa{sv})", |e| {
                                e.array(8, |e| {
                                    e.structure(|e| {
                                        e.string("toggle");
                                        e.array(8, |e| {
                                            encode_sv_str(e, "trigger_description", "Alt+Space");
                                        });
                                    });
                                });
                            });
                        });
                    });
                },
            );

            // 6. Emit GlobalShortcuts.Activated with an activation_token (plus one unrelated session's signal)
            send_signal(
                bus_fd,
                PORTAL_PATH,
                PORTAL_GLOBAL_SHORTCUTS,
                "Activated",
                "osta{sv}",
                |e| {
                    e.object_path("/org/freedesktop/portal/desktop/session/9_99/other");
                    e.string("toggle");
                    e.u64(1);
                    e.array(8, |_| {});
                },
            );
            send_signal(
                bus_fd,
                PORTAL_PATH,
                PORTAL_GLOBAL_SHORTCUTS,
                "Activated",
                "osta{sv}",
                |e| {
                    e.object_path(sess_path);
                    e.string("toggle");
                    e.u64(42);
                    e.array(8, |e| {
                        encode_sv_str(e, "activation_token", "kwin-token-777");
                    });
                },
            );

            // Wait briefly for client to process Activated, then signal stop and expect Session.Close
            std::thread::sleep(std::time::Duration::from_millis(60));
            stop_trigger.signal();

            let raw = recv_dbus_msg(bus_fd).expect("Session.Close");
            let (m, _) = dbus::parse_message(&raw).unwrap().unwrap();
            assert_eq!(m.path, Some(sess_path));
            assert_eq!(m.interface, Some(PORTAL_SESSION));
            assert_eq!(m.member, Some("Close"));
            send_return(bus_fd, m.serial, "", |_| {});
            unsafe { x::close(bus_fd) };
        });

        let mut conn = Connection::over(client_fd);
        let mut bound_seen = None;
        let res = run_session_on(
            &mut conn,
            stop_read.fd(),
            Some("ALT+space"),
            "Toggle rgy launcher",
            None,
            &mut |b| bound_seen = Some(b),
            &mut || {
                toggles_worker.fetch_add(1, Ordering::SeqCst);
            },
        );
        server.join().unwrap();
        assert_eq!(res, Ok(()));
        assert_eq!(
            bound_seen,
            Some(PortalBind::Bound(String::from("Alt+Space")))
        );
        assert_eq!(toggles.load(Ordering::SeqCst), 1);
        assert_eq!(
            runtime::take_wayland_incoming_activation_token().as_deref(),
            Some("kwin-token-777")
        );
    }

    #[test]
    fn empty_trigger_description_reports_unbound_conflict() {
        let (client_fd, bus_fd) = socket_pair();
        let (stop_read, stop_trigger) = StopPipe::new().unwrap().split();

        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let raw = recv_dbus_msg(bus_fd).unwrap();
                let (m, _) = dbus::parse_message(&raw).unwrap().unwrap();
                send_return(bus_fd, m.serial, "", |_| {});
            }
            let raw = recv_dbus_msg(bus_fd).unwrap();
            let (m, _) = dbus::parse_message(&raw).unwrap().unwrap();
            let create_req = "/org/freedesktop/portal/desktop/request/1_88/rgy_create";
            let sess_path = "/org/freedesktop/portal/desktop/session/1_88/rgxy_shortcuts";
            send_return(bus_fd, m.serial, "o", |e| e.object_path(create_req));
            send_signal(
                bus_fd,
                create_req,
                PORTAL_REQUEST,
                "Response",
                "ua{sv}",
                |e| {
                    e.u32(0);
                    e.array(8, |e| encode_sv_str(e, "session_handle", sess_path));
                },
            );

            let raw = recv_dbus_msg(bus_fd).unwrap();
            let (m, _) = dbus::parse_message(&raw).unwrap().unwrap();
            let bind_req = "/org/freedesktop/portal/desktop/request/1_88/rgy_bind";
            send_return(bus_fd, m.serial, "o", |e| e.object_path(bind_req));
            // KDE returns empty trigger_description when Alt+Space is already owned by KRunner
            send_signal(
                bus_fd,
                bind_req,
                PORTAL_REQUEST,
                "Response",
                "ua{sv}",
                |e| {
                    e.u32(0);
                    e.array(8, |e| {
                        e.structure(|e| {
                            e.string("shortcuts");
                            e.variant("a(sa{sv})", |e| {
                                e.array(8, |e| {
                                    e.structure(|e| {
                                        e.string("toggle");
                                        e.array(8, |e| {
                                            encode_sv_str(e, "trigger_description", "");
                                        });
                                    });
                                });
                            });
                        });
                    });
                },
            );

            std::thread::sleep(std::time::Duration::from_millis(40));
            stop_trigger.signal();
            let raw = recv_dbus_msg(bus_fd).unwrap();
            let (m, _) = dbus::parse_message(&raw).unwrap().unwrap();
            assert_eq!(m.member, Some("Close"));
            send_return(bus_fd, m.serial, "", |_| {});
            unsafe { x::close(bus_fd) };
        });

        let mut conn = Connection::over(client_fd);
        let mut bound_seen = None;
        let res = run_session_on(
            &mut conn,
            stop_read.fd(),
            Some("ALT+space"),
            "Toggle rgy launcher",
            None,
            &mut |b| bound_seen = Some(b),
            &mut || {},
        );
        server.join().unwrap();
        assert_eq!(res, Ok(()));
        assert_eq!(bound_seen, Some(PortalBind::Unbound));
    }

    #[test]
    fn kde_foreign_shortcut_encodes_action_id_and_4_int_qkeysequence() {
        let (client_fd, bus_fd) = socket_pair();
        let server = std::thread::spawn(move || {
            let raw = recv_dbus_msg(bus_fd).expect("setForeignShortcutKeys");
            let (m, _) = dbus::parse_message(&raw).unwrap().unwrap();
            assert_eq!(m.destination, Some(KGLOBALACCEL_DEST));
            assert_eq!(m.path, Some(KGLOBALACCEL_PATH));
            assert_eq!(m.interface, Some(KGLOBALACCEL_IFACE));
            assert_eq!(m.member, Some("setForeignShortcutKeys"));
            assert_eq!(m.signature, Some("asa(ai)"));
            let mut r = m.reader();
            let mut ids = [""; 4];
            assert_eq!(r.strings(&mut ids).unwrap(), 4);
            assert_eq!(
                ids,
                [
                    "rgxy-toggle.desktop",
                    "_launch",
                    "rgxy",
                    "Toggle rgxy launcher"
                ]
            );
            let seqs = r.array_body(8).unwrap();
            let mut sr = Reader::new(seqs);
            sr.align(8).unwrap();
            let mut chord = [0i32; 4];
            assert_eq!(sr.ints(&mut chord).unwrap(), 4);
            assert_eq!(chord, [0x0800_0020, 0, 0, 0]);
            send_return(bus_fd, m.serial, "", |_| {});
            unsafe { x::close(bus_fd) };
        });

        let mut conn = Connection::over(client_fd);
        let ok = set_kde_foreign_shortcut_on(
            &mut conn,
            "rgxy-toggle.desktop",
            "_launch",
            "rgxy",
            "Toggle rgxy launcher",
            Some(0x0800_0020),
        );
        server.join().unwrap();
        assert!(ok);
    }
}
