// SPDX-License-Identifier: Apache-2.0

//! Wayland session helpers and optional `xdg-desktop-portal` `GlobalShortcuts`
//! integration using the session's `gdbus` CLI when available (zero external crates).

#[cfg(target_os = "linux")]
use std::io::{BufRead, BufReader};
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicI32, Ordering};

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

/// Terminates the Wayland portal `gdbus monitor` child process if one is still running.
#[cfg(target_os = "linux")]
pub fn stop_global_shortcuts() {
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

/// Whether a `gdbus monitor` line carries a `GlobalShortcuts.Activated` signal
/// for our `"toggle"` shortcut id.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_portal_activated_signal(line: &str) -> bool {
    line.contains("GlobalShortcuts.Activated")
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
    }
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
            let token = format!("rgy_session_{pid}");
            let session_args = format!(
                "{{'handle_token': <'rgy_handle_{pid}'>, 'session_handle_token': <'{token}'>}}"
            );
            let Ok(out) = Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--dest",
                    "org.freedesktop.portal.Desktop",
                    "--object-path",
                    "/org/freedesktop/portal/desktop",
                    "--method",
                    "org.freedesktop.portal.GlobalShortcuts.CreateSession",
                    &session_args,
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()
            else {
                say(PortalFailure::NoGdbus);
                return;
            };
            if !out.status.success() {
                say(PortalFailure::NoPortal);
                return;
            }
            let Some(session_path) = extract_portal_session_path(&token, &out.stdout) else {
                say(PortalFailure::NoPortal);
                return;
            };
            let shortcuts = "[('toggle', {'description': <'Toggle rgy launcher'>})]";
            let bound = Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--dest",
                    "org.freedesktop.portal.Desktop",
                    "--object-path",
                    "/org/freedesktop/portal/desktop",
                    "--method",
                    "org.freedesktop.portal.GlobalShortcuts.BindShortcuts",
                    &session_path,
                    shortcuts,
                    "",
                    "{}",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if !bound.is_ok_and(|status| status.success()) {
                say(PortalFailure::BindRefused);
                return;
            }
            let mut cmd = Command::new("gdbus");
            cmd.args([
                "monitor",
                "--session",
                "--dest",
                "org.freedesktop.portal.Desktop",
                "--object-path",
                "/org/freedesktop/portal/desktop",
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
            let Ok(mut child) = cmd.spawn() else {
                return;
            };
            PORTAL_CHILD_PID.store(child.id() as i32, Ordering::Release);
            if let Some(stdout) = child.stdout.take() {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    if parse_portal_activated_signal(&line) {
                        on_toggle();
                    }
                }
            }
            PORTAL_CHILD_PID
                .compare_exchange(child.id() as i32, 0, Ordering::AcqRel, Ordering::Acquire)
                .ok();
            let _ = child.kill();
            let _ = child.wait();
        });
}

#[cfg(target_os = "linux")]
fn extract_portal_session_path(token: &str, stdout: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(stdout).ok()?;
    for part in s.split(['\'', '"']) {
        if part.starts_with("/org/freedesktop/portal/desktop/session/") && part.contains(token) {
            return Some(part.to_string());
        }
    }
    None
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
        ] {
            for &lang in rgy_launcher::text::Lang::ALL {
                let note = failure_note(failure, lang);
                assert!(
                    note.contains("rgxy --toggle"),
                    "{failure:?} in {lang:?} must name the way out: {note}"
                );
            }
        }
        // The three reasons are three different sentences, not one.
        let en = rgy_launcher::text::Lang::English;
        assert_ne!(
            failure_note(PortalFailure::NoGdbus, en),
            failure_note(PortalFailure::NoPortal, en)
        );
        assert_ne!(
            failure_note(PortalFailure::NoPortal, en),
            failure_note(PortalFailure::BindRefused, en)
        );
    }

    #[test]
    fn parses_global_shortcuts_activated_line() {
        assert!(parse_portal_activated_signal(
            "/org/freedesktop/portal/desktop: org.freedesktop.portal.GlobalShortcuts.Activated (objectpath '/org/freedesktop/portal/desktop/session/1/rgy', 'toggle', uint64 123, @a{sv} {})"
        ));
        assert!(parse_portal_activated_signal(
            "org.freedesktop.portal.GlobalShortcuts.Activated (..., \"toggle\", ...)"
        ));
        assert!(!parse_portal_activated_signal(
            "org.freedesktop.portal.GlobalShortcuts.Deactivated ('toggle')"
        ));
        assert!(!parse_portal_activated_signal(
            "org.freedesktop.portal.GlobalShortcuts.Activated ('other')"
        ));
    }
}
