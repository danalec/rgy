// SPDX-License-Identifier: Apache-2.0

//! Wayland session helpers and optional `xdg-desktop-portal` `GlobalShortcuts`
//! integration using the session's `gdbus` CLI when available (zero external crates).

#[cfg(target_os = "linux")]
use std::io::{BufRead, BufReader};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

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

/// Best-effort portal registration + monitor on Linux Wayland sessions.
/// Silently exits when `gdbus` or `org.freedesktop.portal.GlobalShortcuts` is absent.
#[cfg(target_os = "linux")]
pub fn spawn_global_shortcuts_if_available(on_toggle: impl Fn() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("rgxy-wayland-portal".into())
        .spawn(move || {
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
                return;
            };
            if !out.status.success() {
                return;
            }
            if let Some(session_path) = extract_portal_session_path(&token, &out.stdout) {
                let shortcuts = "[('toggle', {'description': <'Toggle rgy launcher'>})]";
                let _ = Command::new("gdbus")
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
            }
            let Ok(mut child) = Command::new("gdbus")
                .args([
                    "monitor",
                    "--session",
                    "--dest",
                    "org.freedesktop.portal.Desktop",
                    "--object-path",
                    "/org/freedesktop/portal/desktop",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
                return;
            };
            if let Some(stdout) = child.stdout.take() {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    if parse_portal_activated_signal(&line) {
                        on_toggle();
                    }
                }
            }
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
