// SPDX-License-Identifier: AGPL-3.0-only

//! The service must not open a terminal.
//!
//! On Windows a console-subsystem binary that the task scheduler starts in
//! the user's own session is given a console, and the console is a WINDOW:
//! a terminal appears at every logon and stays there for as long as the
//! daemon runs. The reader did not ask for a terminal.
//!
//! So the daemon **gives the console back** at startup, the same way the
//! launcher has always done it: the streams are pointed at the null device
//! and the console is given to whoever is left on it. The window under a
//! login entry does not sit there waiting to be closed by hand.
//!
//! The daemon stays a **console** application, and that is the other half
//! of the property. A GUI application is the other way to stop the window,
//! and it costs the interactive use: the shell does not wait for it, its
//! output cannot be captured, and `searchd --help` — which is documentation
//! — prints nothing. So the daemon is a console program that gives its
//! console back, and the programs the reader runs BY HAND are console
//! programs too.

mod harness;

use harness::bin;
use harness::run_stdin;

/// The PE subsystem of a binary: 2 is the GUI, 3 is the console.
///
/// A binary that is not a PE has no subsystem, and the caller decides what
/// that means.
fn subsystem_of(path: &std::path::Path) -> Option<u16> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return None;
    }
    let pe = u32::from_le_bytes(bytes[0x3C..0x40].try_into().ok()?) as usize;
    if bytes.len() < pe + 24 || &bytes[pe..pe + 4] != b"PE\0\0" {
        return None;
    }
    // The optional header starts after the 4-byte signature and the
    // 20-byte COFF header, and the subsystem is the same field in both
    // the 32-bit and the 64-bit optional header.
    let optional = pe + 24;
    if bytes.len() < optional + 70 {
        return None;
    }
    Some(u16::from_le_bytes(
        bytes[optional + 68..optional + 70].try_into().ok()?,
    ))
}

/// The daemon is a console application, so the reader's terminal works.
///
/// The alternative — a GUI application — is the other way to stop the
/// login entry's window, and it costs the interactive use: the shell does
/// not wait for a GUI application, its output cannot be captured, and
/// `searchd --help` — which is documentation — prints nothing. The daemon
/// gives its console back instead, which keeps every use by hand exactly
/// as it was.
#[test]
fn the_daemon_is_a_console_application() {
    let daemon = bin("searchd");
    let Some(subsystem) = subsystem_of(&daemon) else {
        // Not a PE: this is not Windows, and the property does not apply.
        return;
    };
    assert_eq!(
        subsystem, 3,
        "searchd is a GUI application (subsystem 2), so the shell does not wait for it \
         and its output cannot be captured; it must be a console application"
    );
}

/// The daemon's diagnostics go to the file it was told to use.
///
/// A Windows service has no console to write them to, and a diagnostic
/// written to a handle that is not there is a diagnostic that is lost —
/// and a lost diagnostic is how a daemon dies quietly. So the daemon
/// writes them to a file, and the file is where a reader looks.
#[test]
fn the_daemons_diagnostics_go_to_the_file() {
    let dir = std::env::temp_dir().join(format!("rgy-service-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the folder is made");
    std::fs::write(dir.join("a.md"), "the idmap config maps posix ids\n")
        .expect("the file is there");
    let log = dir.join("daemon.log");
    let log_path = log.to_str().expect("the path is text");
    let root = dir.to_str().expect("the path is text");

    let (code, _out, err) = run_stdin(&bin("searchd"), &["--root", root, "--log", log_path], "");
    assert_eq!(code, 0, "the daemon must exit cleanly; stderr={err}");

    let text = std::fs::read_to_string(&log).expect("the log is there");
    assert!(
        text.contains("indexed"),
        "the daemon's news goes to the log; got {text}"
    );
    assert!(
        !err.contains("indexed"),
        "and not to the standard error; got {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The programs the reader runs in a terminal are still console programs.
///
/// A GUI application cannot print to the terminal it was run from, and the
/// TUI cannot draw.
#[test]
fn the_programs_the_reader_runs_are_console_applications() {
    for name in ["searchctl", "rgxy"] {
        let path = bin(name);
        let Some(subsystem) = subsystem_of(&path) else {
            continue;
        };
        assert_eq!(
            subsystem, 3,
            "{name} is a GUI application (subsystem 2), so it cannot print to the \
             terminal it was run from"
        );
    }
}
