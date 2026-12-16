// SPDX-License-Identifier: Apache-2.0

//! Wayland session helpers and optional `xdg-desktop-portal` `GlobalShortcuts`
//! integration using the session's `gdbus` CLI when available (zero external crates).
//!
//! The portal's `CreateSession` and `BindShortcuts` are **asynchronous**: each
//! returns a *Request* handle at once, and the real answer arrives later as a
//! `org.freedesktop.portal.Request.Response` signal on that request's object
//! path. The session handle is in `CreateSession`'s response, not in its
//! immediate return (W1). So one `gdbus monitor` is started **before** the
//! first call and read as a state machine: await the session response, bind,
//! await the bind response, then watch `GlobalShortcuts.Activated` on our own
//! session path (W2 — the signal is emitted from the session path, not from
//! `/org/freedesktop/portal/desktop`, so no `--object-path` filter is used).

#[cfg(target_os = "linux")]
use std::io::{BufRead, BufReader};
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

#[cfg(target_os = "linux")]
const PR_SET_PDEATHSIG: core::ffi::c_int = 1;
#[cfg(target_os = "linux")]
const SIGTERM: core::ffi::c_int = 15;

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn prctl(
        option: core::ffi::c_int,
        arg2: core::ffi::c_ulong,
        arg3: core::ffi::c_ulong,
        arg4: core::ffi::c_ulong,
        arg5: core::ffi::c_ulong,
    ) -> core::ffi::c_int;
    fn kill(pid: core::ffi::c_int, sig: core::ffi::c_int) -> core::ffi::c_int;
}

#[cfg(target_os = "linux")]
static PORTAL_CHILD_PID: AtomicI32 = AtomicI32::new(0);
#[cfg(target_os = "linux")]
static PORTAL_STOP: AtomicBool = AtomicBool::new(false);

/// Terminates the Wayland portal `gdbus monitor` child process if one is still
/// running, and tells the registration loop to stop rather than retry.
#[cfg(target_os = "linux")]
pub fn stop_global_shortcuts() {
    PORTAL_STOP.store(true, Ordering::Release);
    let pid = PORTAL_CHILD_PID.swap(0, Ordering::AcqRel);
    if pid > 0 {
        unsafe {
            let _ = kill(pid, SIGTERM);
        }
    }
}

fn wayland_env(wayland_display: Option<&str>, xdg_session_type: Option<&str>) -> bool {
    if wayland_display.is_some_and(|v| !v.is_empty()) {
        return true;
    }
    xdg_session_type.is_some_and(|v| v.eq_ignore_ascii_case("wayland"))
}

/// Whether this process is running inside a Wayland graphical session.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn is_wayland_session() -> bool {
    wayland_env(
        std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
    )
}

/// A `Request.Response` signal's answer: the response code (0 = success) and
/// the session handle it carries. `CreateSession`'s response carries the
/// session handle; `BindShortcuts`' carries the bound shortcuts instead, so
/// its `session` is `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct PortalResponse {
    pub code: u32,
    pub session: Option<String>,
}

/// Whether a `gdbus monitor` line is a `Request.Response` for the request we
/// named with `handle_token`, and what it answered. Pure and portable: a test
/// holds it on every host against the portal's own signal shape (W1).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_request_response(line: &str, handle_token: &str) -> Option<PortalResponse> {
    if !line.contains("org.freedesktop.portal.Request.Response") || !line.contains(handle_token) {
        return None;
    }
    let code = response_code(line)?;
    Some(PortalResponse {
        code,
        session: extract_session_path(line),
    })
}

/// The leading `uint32` response code of a `Request.Response` line.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn response_code(line: &str) -> Option<u32> {
    let rest = line.split("Response (").nth(1)?;
    let rest = rest.strip_prefix("uint32 ")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// The session object path a line carries, if any: the token that starts with
/// the portal's session prefix. The session handle is quoted in the response.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn extract_session_path(line: &str) -> Option<String> {
    for part in line.split(['\'', '"']) {
        if part.starts_with("/org/freedesktop/portal/desktop/session/") {
            return Some(part.to_string());
        }
    }
    None
}

/// Whether a `gdbus monitor` line carries a `GlobalShortcuts.Activated` signal
/// for our `"toggle"` shortcut **on our own session path** (W2: matching any
/// `'toggle'` would fire on another client's shortcut too).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_portal_activated_signal(line: &str, session_path: &str) -> bool {
    line.contains("GlobalShortcuts.Activated")
        && line.contains(session_path)
        && (line.contains("'toggle'") || line.contains("\"toggle\""))
}

/// Why the portal hotkey is not there.
///
/// A dead hotkey with no reason is a launcher the user cannot fix: each
/// failure has its own sentence, and every sentence names the way out —
/// the compositor's own binding of `rgxy --toggle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum PortalFailure {
    /// The `gdbus` CLI is not installed: the portal cannot be asked.
    NoGdbus,
    /// The session has no `GlobalShortcuts` portal (or the session call
    /// failed): the compositor does not offer one.
    NoPortal,
    /// The portal is there but refused the shortcut.
    BindRefused,
    /// The portal was answering and then stopped (a restart): the hotkey is
    /// off until it returns. Said, not swallowed (W4).
    PortalLost,
}

/// The sentence a portal failure is told with, in the user's language.
///
/// Pure and portable: the mapping is the rule, and a test holds it on
/// every host — the platform thread only delivers the answer.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn failure_note(failure: PortalFailure, lang: rgy_launcher::text::Lang) -> &'static str {
    let text = rgy_launcher::text::Text::for_lang(lang);
    match failure {
        PortalFailure::NoGdbus => text.wayland_no_gdbus,
        PortalFailure::NoPortal => text.wayland_no_portal,
        PortalFailure::BindRefused => text.wayland_bind_refused,
        PortalFailure::PortalLost => text.wayland_portal_lost,
    }
}

/// How one registration attempt ended.
#[cfg(target_os = "linux")]
enum Outcome {
    /// The monitor was stopped on purpose (the launcher is going down).
    Stopped,
    /// A definite refusal: the reason is said and there is nothing to retry.
    Failed(PortalFailure),
    /// The monitor ended on its own while bound (the portal restarted): the
    /// hotkey is lost and a bounded retry is worth one more attempt (W4).
    Lost,
}

/// Portal registration + monitor on Linux Wayland sessions.
///
/// A failure is **said**, not swallowed: the reason arrives on the notes
/// channel (the line under the field) and on stderr, in the launcher's
/// language, and names the compositor binding that works without the
/// portal. Success says nothing — a hotkey that works is not news.
#[cfg(target_os = "linux")]
pub fn spawn_global_shortcuts_if_available(
    on_toggle: impl Fn() + Send + 'static,
    notes: std::sync::mpsc::Sender<String>,
    lang: rgy_launcher::text::Lang,
) {
    let _ = std::thread::Builder::new()
        .name("rgxy-wayland-portal".into())
        .spawn(move || {
            let say = |failure: PortalFailure| {
                let sentence = failure_note(failure, lang);
                eprintln!("rgxy: {sentence}");
                let _ = notes.send(sentence.to_string());
            };
            let pid = std::process::id();
            let session_token = format!("rgy_session_{pid}");
            let handle_token = format!("rgy_handle_{pid}");
            let bind_token = format!("rgy_bind_{pid}");

            // A portal that restarts drops the monitor; retry a bounded
            // number of times, saying the loss each time, then stop (W4).
            let mut attempts = 0u32;
            loop {
                if PORTAL_STOP.load(Ordering::Acquire) {
                    break;
                }
                attempts += 1;
                let outcome =
                    register_and_monitor(&on_toggle, &session_token, &handle_token, &bind_token);
                match outcome {
                    Outcome::Stopped => break,
                    Outcome::Failed(failure) => {
                        say(failure);
                        break;
                    }
                    Outcome::Lost => {
                        if attempts >= 3 || PORTAL_STOP.load(Ordering::Acquire) {
                            say(PortalFailure::PortalLost);
                            break;
                        }
                        say(PortalFailure::PortalLost);
                        std::thread::sleep(std::time::Duration::from_millis(500));
                    }
                }
            }
        });
}

/// One registration attempt: start the monitor, create the session, bind the
/// shortcut, and read the monitor until it ends. The session is closed on the
/// way out so no stale binding lingers in the desktop's shortcut list (W5).
#[cfg(target_os = "linux")]
fn register_and_monitor(
    on_toggle: &impl Fn(),
    session_token: &str,
    handle_token: &str,
    bind_token: &str,
) -> Outcome {
    let call = |method: &str, args: &[&str]| -> std::io::Result<std::process::Output> {
        let mut full: Vec<&str> = vec![
            "call",
            "--session",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
            "--method",
            method,
        ];
        full.extend_from_slice(args);
        Command::new("gdbus")
            .args(&full)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
    };

    // The monitor is started FIRST and with no --object-path filter, so it
    // catches both the request Response signals and the session Activated
    // signal, and no response is missed between the call and the listen (W2).
    let mut cmd = Command::new("gdbus");
    cmd.args([
        "monitor",
        "--session",
        "--dest",
        "org.freedesktop.portal.Desktop",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    // Ensure the child dies with rgxy even on an unclean exit or panic.
    unsafe {
        cmd.pre_exec(|| {
            let _ = prctl(PR_SET_PDEATHSIG, SIGTERM as core::ffi::c_ulong, 0, 0, 0);
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => return Outcome::Failed(PortalFailure::NoGdbus),
    };
    PORTAL_CHILD_PID.store(child.id() as i32, Ordering::Release);
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Outcome::Failed(PortalFailure::NoGdbus);
        }
    };

    // CreateSession returns a request handle; the session arrives in its
    // Response, read from the monitor below (W1).
    let session_args = format!(
        "{{'handle_token': <'{handle_token}'>, 'session_handle_token': <'{session_token}'>}}"
    );
    let created = call(
        "org.freedesktop.portal.GlobalShortcuts.CreateSession",
        &[&session_args],
    );
    match created {
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Outcome::Failed(PortalFailure::NoGdbus);
        }
        Ok(out) if !out.status.success() => {
            let _ = child.kill();
            let _ = child.wait();
            return Outcome::Failed(PortalFailure::NoPortal);
        }
        Ok(_) => {}
    }

    let reader = BufReader::new(stdout);
    let mut session_path: Option<String> = None;
    let mut bound = false;
    let mut refused: Option<PortalFailure> = None;
    for line in reader.lines().map_while(Result::ok) {
        if PORTAL_STOP.load(Ordering::Acquire) {
            break;
        }
        if session_path.is_none() {
            if let Some(resp) = parse_request_response(&line, handle_token) {
                if resp.code != 0 {
                    refused = Some(PortalFailure::NoPortal);
                    break;
                }
                match resp.session {
                    Some(path) => {
                        // BindShortcuts is asynchronous too: its success is
                        // its Response, not the call's exit status (W1).
                        let shortcuts = "[('toggle', {'description': <'Toggle rgy launcher'>})]";
                        let bind_args = format!("{{'handle_token': <'{bind_token}'>}}");
                        let bind = call(
                            "org.freedesktop.portal.GlobalShortcuts.BindShortcuts",
                            &[&path, shortcuts, "", &bind_args],
                        );
                        if !bind.is_ok_and(|out| out.status.success()) {
                            refused = Some(PortalFailure::BindRefused);
                            break;
                        }
                        session_path = Some(path);
                    }
                    None => {
                        refused = Some(PortalFailure::NoPortal);
                        break;
                    }
                }
            }
            continue;
        }
        let path = session_path.as_deref().unwrap_or("");
        if !bound {
            if let Some(resp) = parse_request_response(&line, bind_token) {
                if resp.code != 0 {
                    refused = Some(PortalFailure::BindRefused);
                    break;
                }
                bound = true;
            }
            continue;
        }
        if parse_portal_activated_signal(&line, path) {
            on_toggle();
        }
    }

    // W5: close the session so the desktop's shortcut list does not keep a
    // stale rgy binding after the launcher quits.
    if let Some(path) = &session_path {
        let _ = Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.portal.Desktop",
                "--object-path",
                path,
                "--method",
                "org.freedesktop.portal.Session.Close",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    PORTAL_CHILD_PID
        .compare_exchange(child.id() as i32, 0, Ordering::AcqRel, Ordering::Acquire)
        .ok();
    let _ = child.kill();
    let _ = child.wait();

    if PORTAL_STOP.load(Ordering::Acquire) {
        return Outcome::Stopped;
    }
    if let Some(failure) = refused {
        return Outcome::Failed(failure);
    }
    // The monitor ended on its own: bound or not, the portal is gone (W4).
    Outcome::Lost
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_wayland_from_display_or_session_type() {
        assert!(wayland_env(Some("wayland-0"), None));
        assert!(wayland_env(None, Some("wayland")));
        assert!(wayland_env(Some(""), Some("Wayland")));
        assert!(!wayland_env(None, Some("x11")));
        assert!(!wayland_env(None, None));
    }

    /// Every portal failure is told with its own sentence, in both
    /// languages, and every sentence names the way out: the compositor's
    /// own binding of `rgxy --toggle`. A dead hotkey with no reason is a
    /// launcher the user cannot fix.
    #[test]
    fn every_portal_failure_names_the_way_out() {
        for failure in [
            PortalFailure::NoGdbus,
            PortalFailure::NoPortal,
            PortalFailure::BindRefused,
            PortalFailure::PortalLost,
        ] {
            for &lang in rgy_launcher::text::Lang::ALL {
                let note = failure_note(failure, lang);
                assert!(
                    note.contains("rgxy --toggle"),
                    "{failure:?} in {lang:?} must name the way out: {note}"
                );
            }
        }
        // The reasons are different sentences, not one.
        let en = rgy_launcher::text::Lang::English;
        assert_ne!(
            failure_note(PortalFailure::NoGdbus, en),
            failure_note(PortalFailure::NoPortal, en)
        );
        assert_ne!(
            failure_note(PortalFailure::NoPortal, en),
            failure_note(PortalFailure::BindRefused, en)
        );
        assert_ne!(
            failure_note(PortalFailure::BindRefused, en),
            failure_note(PortalFailure::PortalLost, en)
        );
    }

    /// W1: CreateSession's immediate return is a request handle; the session
    /// arrives in the Response signal. The parser reads the session from the
    /// Response, keyed on our handle_token, and a non-zero code is a refusal.
    #[test]
    fn the_session_comes_from_the_response_not_the_call() {
        let response = "/org/freedesktop/portal/desktop/request/1_42/rgy_handle_42: org.freedesktop.portal.Request.Response (uint32 0, {'session_handle': <'/org/freedesktop/portal/desktop/session/1_42/rgy_session_42'>})";
        let parsed = parse_request_response(response, "rgy_handle_42").expect("a response");
        assert_eq!(parsed.code, 0);
        assert_eq!(
            parsed.session.as_deref(),
            Some("/org/freedesktop/portal/desktop/session/1_42/rgy_session_42")
        );
        // The immediate CreateSession return is a request path, not a
        // session: the old code looked for a session here and never found one.
        let immediate =
            "(objectpath '/org/freedesktop/portal/desktop/request/1_42/rgy_handle_42',)";
        assert!(parse_request_response(immediate, "rgy_handle_42").is_none());
        assert!(extract_session_path(immediate).is_none());
        // A refusal codes non-zero and carries no session.
        let refused = "/org/freedesktop/portal/desktop/request/1_42/rgy_handle_42: org.freedesktop.portal.Request.Response (uint32 2, @a{sv} {})";
        let parsed = parse_request_response(refused, "rgy_handle_42").expect("a response");
        assert_eq!(parsed.code, 2);
        assert!(parsed.session.is_none());
        // Another request's response is not ours.
        assert!(parse_request_response(response, "rgy_handle_99").is_none());
    }

    /// W1: BindShortcuts is asynchronous too — its Response codes the bind,
    /// and carries no session handle (the shortcuts are the answer).
    #[test]
    fn the_bind_response_codes_the_bind() {
        let ok = "/org/freedesktop/portal/desktop/request/1_42/rgy_bind_42: org.freedesktop.portal.Request.Response (uint32 0, {'shortcuts': <[('toggle', {'description': <'Toggle rgy launcher'>})]>})";
        let parsed = parse_request_response(ok, "rgy_bind_42").expect("a response");
        assert_eq!(parsed.code, 0);
        assert!(parsed.session.is_none());
        let refused = "/org/freedesktop/portal/desktop/request/1_42/rgy_bind_42: org.freedesktop.portal.Request.Response (uint32 1, @a{sv} {})";
        assert_eq!(
            parse_request_response(refused, "rgy_bind_42")
                .expect("a response")
                .code,
            1
        );
    }

    /// W2: the Activated signal is emitted from the session path; matching
    /// our own session path keeps another client's 'toggle' from firing us.
    #[test]
    fn parses_global_shortcuts_activated_line() {
        let session = "/org/freedesktop/portal/desktop/session/1/rgy";
        assert!(parse_portal_activated_signal(
            "/org/freedesktop/portal/desktop: org.freedesktop.portal.GlobalShortcuts.Activated (objectpath '/org/freedesktop/portal/desktop/session/1/rgy', 'toggle', uint64 123, @a{sv} {})",
            session
        ));
        assert!(parse_portal_activated_signal(
            "org.freedesktop.portal.GlobalShortcuts.Activated (..., \"toggle\", ... /org/freedesktop/portal/desktop/session/1/rgy ...)",
            session
        ));
        assert!(!parse_portal_activated_signal(
            "org.freedesktop.portal.GlobalShortcuts.Deactivated ('toggle')",
            session
        ));
        assert!(!parse_portal_activated_signal(
            "org.freedesktop.portal.GlobalShortcuts.Activated ('other')",
            session
        ));
        // Another session's 'toggle' is not ours.
        assert!(!parse_portal_activated_signal(
            "org.freedesktop.portal.GlobalShortcuts.Activated (objectpath '/org/freedesktop/portal/desktop/session/9/other', 'toggle', uint64 1, @a{sv} {})",
            session
        ));
    }
}
