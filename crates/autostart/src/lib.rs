// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform login autostart registration without elevation or dialogs.
//!
//! - Linux: systemd user unit, OpenRC/SysV init script, runit service, or
//!   desktop autostart entry matching the host's service manager (see [`linux`]).
//! - macOS: launchd agent under `~/Library/LaunchAgents/`.
//! - Windows: Task Scheduler logon task at `LIMITED` rights, falling back to
//!   `HKCU\...\Run` when unavailable (the sole elevated exception is the
//!   MSI-installed Windows service; use `install --launcher-only` alongside it).
//!
//! Failures are returned as plain messages; no prompts or dialogs are shown.
//! Portable decision logic in [`plan`] and [`record`] is `no_std`; filesystem
//! and process helpers require the `std` feature.

#![no_std]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

/// Platform and mechanism selection.
pub mod plan;

/// Persistent record of registered entry names (`no_std` logic; file I/O requires `std`).
pub mod record;

/// Artifact text rendering (systemd unit, launchd plist, Windows CLI arguments).
#[cfg(feature = "std")]
pub mod render;

/// The systemd user unit (Linux).
#[cfg(feature = "std")]
pub mod linux;

/// The rc.d service, or the desktop session's entry (FreeBSD).
#[cfg(feature = "std")]
pub mod freebsd;

/// The launchd agent (macOS).
#[cfg(feature = "std")]
pub mod macos;

/// The Task Scheduler task, or the registry value (Windows).
#[cfg(feature = "std")]
pub mod windows;

pub use plan::{
    Mechanism, Platform, choose_mechanism, default_name, detect_platform, launcher_entry_supported,
    retrieval_default_name,
};

/// Daemon executable name (`searchd.exe` on Windows, `searchd` elsewhere).
pub const DAEMON_NAME: &str = if cfg!(windows) {
    "searchd.exe"
} else {
    "searchd"
};

/// Default login-entry name for the launcher (`com.rgy.rgxy` on macOS for launchd).
/// Kept as `rgy-rgxy` elsewhere so uninstall still finds already-installed entries.
pub fn launcher_default_name(platform: Platform) -> &'static str {
    match platform {
        Platform::MacOs => "com.rgy.rgxy",
        _ => "rgy-rgxy",
    }
}

/// Launcher executable name (`rgxy.exe` on Windows, `rgxy` elsewhere).
pub const LAUNCHER_NAME: &str = if cfg!(windows) { "rgxy.exe" } else { "rgxy" };

/// Message returned where the launcher has no login entry.
pub const LAUNCHER_HAS_NO_LOGIN_ENTRY: &str = "automatic login entry for the GUI launcher is supported on Windows and Linux; start `rgxy` from your desktop session or run it in a terminal";

/// Entry names removed by uninstall: explicit `named`, recorded launcher, recorded entries,
/// or all three platform defaults (daemon, launcher, retrieval daemon) so none stay armed.
pub fn uninstall_targets(
    named: Option<&str>,
    launcher_only: bool,
    platform: Platform,
    recorded: Option<&record::Entries>,
) -> Vec<String> {
    if let Some(name) = named {
        return vec![name.to_string()];
    }
    if launcher_only {
        return vec![launcher_entry_name(recorded, platform)];
    }
    if let Some(recorded) = recorded {
        let names = recorded.names();
        if !names.is_empty() {
            return names;
        }
    }
    vec![
        default_name(platform).to_string(),
        launcher_default_name(platform).to_string(),
        retrieval_default_name(platform).to_string(),
    ]
}

/// Entry names stopped by `stop`, with the launcher ordered before the daemon (it is a client).
/// Omits the launcher on platforms without a launcher login entry ([`launcher_entry_supported`]).
pub fn stop_targets(
    named: Option<&str>,
    launcher_only: bool,
    platform: Platform,
    recorded: Option<&record::Entries>,
) -> Vec<String> {
    if let Some(name) = named {
        return vec![name.to_string()];
    }
    if launcher_only {
        return vec![launcher_entry_name(recorded, platform)];
    }
    if let Some(recorded) = recorded {
        let mut names = Vec::new();
        if let Some(launcher) = &recorded.launcher {
            names.push(launcher.clone());
        }
        if let Some(daemon) = &recorded.daemon {
            names.push(daemon.clone());
        }
        if !names.is_empty() {
            return names;
        }
    }
    if launcher_entry_supported(platform) {
        vec![
            launcher_default_name(platform).to_string(),
            default_name(platform).to_string(),
        ]
    } else {
        vec![default_name(platform).to_string()]
    }
}

/// Daemon entry name: explicit `named`, then recorded name, then platform default.
pub fn daemon_entry_name(
    named: Option<&str>,
    recorded: Option<&record::Entries>,
    platform: Platform,
) -> String {
    named
        .map(|name| name.to_string())
        .or_else(|| recorded.and_then(|entries| entries.daemon.clone()))
        .unwrap_or_else(|| default_name(platform).to_string())
}

/// Launcher entry name: recorded name, then platform default.
pub fn launcher_entry_name(recorded: Option<&record::Entries>, platform: Platform) -> String {
    recorded
        .and_then(|entries| entries.launcher.clone())
        .unwrap_or_else(|| launcher_default_name(platform).to_string())
}

/// Stop exit status for one entry: `0` registered and binary free, `1` not registered,
/// `2` registered and binary still held (must block replacement).
pub fn stop_status(registered: bool, free: bool) -> u8 {
    if !registered {
        1
    } else if free {
        0
    } else {
        2
    }
}

/// Aggregate stop status across entries: `2` if any binary is still held,
/// `0` if any entry was stopped and free, else `1` (missing entries never mask a stopped one).
pub fn stop_status_of(statuses: &[u8]) -> u8 {
    if statuses.contains(&2) {
        2
    } else if statuses.contains(&0) {
        0
    } else {
        1
    }
}

/// Exit status when stop itself failed (distinct from `1`, so callers do not overwrite a running binary).
pub const STOP_FAILED: u8 = 3;

/// Maps a stop outcome to its exit status, returning [`STOP_FAILED`] on error.
pub fn stop_exit_status(outcome: &Result<u8, String>) -> u8 {
    match outcome {
        Ok(status) => *status,
        Err(_) => STOP_FAILED,
    }
}

/// What a stop does about a registered binary, in the order it does it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreeStep {
    /// Look for the processes that have the image.
    Look,
    /// End them.
    End,
    /// Wait for the file to be released.
    Wait,
}

/// Ordered steps to free a registered binary.
/// When a supervisor was asked to stop it, wait first; otherwise (e.g. `HKCU\...\Run`) locate and end it immediately.
pub fn free_steps(supervisor_asked: bool) -> &'static [FreeStep] {
    if supervisor_asked {
        &[
            FreeStep::Wait,
            FreeStep::Look,
            FreeStep::End,
            FreeStep::Wait,
        ]
    } else {
        &[FreeStep::Look, FreeStep::End, FreeStep::Wait]
    }
}

/// Returns true for `/` and `\`, since registered Windows commands and kernel image paths may differ.
fn is_separator(c: char) -> bool {
    c == '\\' || c == '/'
}

/// Strips Windows `\\?\` and normalizes `\\?\UNC\` to `\\` for path comparison.
fn without_long_path_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
}

/// Returns true if `dir` is a bare drive root (e.g. `C:\`) to prevent sweeping the whole disk.
fn is_filesystem_root(dir: &str) -> bool {
    let trimmed = dir.trim_start_matches(is_separator);
    !trimmed.contains(is_separator) && trimmed.ends_with(':')
}

/// Returns true if `image` is a `searchd` / `searchd.exe` binary under `dir` (at any depth, including tuned subdirs).
/// Matches case-insensitively without long-path prefixes, rejecting siblings, empty/root `dir`, and other binaries.
pub fn is_installation_daemon(image: &str, dir: &str) -> bool {
    installation_binary_name(image, dir).is_some_and(|name| {
        name.eq_ignore_ascii_case("searchd") || name.eq_ignore_ascii_case("searchd.exe")
    })
}

/// The file name of `image` when the binary lies under `dir` (at any depth, including tuned subdirs), else `None`.
/// The same comparison [`is_installation_daemon`] makes, for a caller that names other binaries of the installation:
/// case-insensitive, without long-path prefixes, and refusing siblings, an empty or root `dir`, and a `dir` with nothing after it.
pub fn installation_binary_name<'a>(image: &'a str, dir: &str) -> Option<&'a str> {
    // The name is cut out of `image` itself, at the offset the stripped view says.
    let stripped = without_long_path_prefix(image);
    let skip = image.len() - stripped.len();
    let dir = without_long_path_prefix(dir);
    let dir = dir.trim_end_matches(is_separator);
    if dir.is_empty() || is_filesystem_root(dir) {
        return None;
    }
    // Require a path separator after `dir` to exclude sibling prefixes like `rgy2`.
    let head = stripped.get(..dir.len())?;
    if !head.eq_ignore_ascii_case(dir) {
        return None;
    }
    let rest = &stripped[dir.len()..];
    if !rest.chars().next().is_some_and(is_separator) {
        return None;
    }
    let rest = rest.trim_start_matches(is_separator);
    if rest.is_empty() {
        return None;
    }
    let name = rest.rsplit(is_separator).next().unwrap_or(rest);
    image.get(skip + stripped.len() - name.len()..)
}

/// What happened to the launcher when the install went looking for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launcher {
    /// Registered, and armed.
    Armed,
    /// Written, but the platform could not arm it.
    NotArmed,
    /// Not on the machine.
    Missing,
}

/// Install exit status (`0` if daemon is armed and launcher is not `NotArmed`, else `2`).
/// A missing launcher does not fail the install because the daemon works without it.
pub fn install_status(daemon_armed: bool, launcher: Launcher) -> u8 {
    match launcher {
        Launcher::Armed => {
            if daemon_armed {
                0
            } else {
                2
            }
        }
        Launcher::NotArmed => 2,
        Launcher::Missing => {
            if daemon_armed {
                0
            } else {
                2
            }
        }
    }
}

/// Default daemon args. Both `--root` and `--listen` are explicit because login entries
/// start outside home (`System32` or `/`) and have no stdin (stdio default would exit on EOF).
pub fn default_args(root: &str, listen: &str) -> Vec<String> {
    vec![
        "--root".to_string(),
        root.to_string(),
        "--listen".to_string(),
        listen.to_string(),
    ]
}

/// Prepends default `--root` and `--listen` unless already supplied in `user`.
pub fn effective_args(user: &[String], root: &str, listen: &str) -> Vec<String> {
    let names_a_root = user
        .iter()
        .any(|arg| arg == "--root" || arg.starts_with("--root="));
    let names_a_listen = user
        .iter()
        .any(|arg| arg == "--listen" || arg.starts_with("--listen="));

    let mut args = Vec::new();
    if !names_a_root && !root.is_empty() {
        args.push("--root".to_string());
        args.push(root.to_string());
    }
    if !names_a_listen && !listen.is_empty() {
        args.push("--listen".to_string());
        args.push(listen.to_string());
    }
    args.extend_from_slice(user);
    args
}

/// Builds Windows daemon args, appending `--log <cache>\searchd.log` unless `user` sets `--log`.
/// Required because the Windows daemon is a GUI binary with no console for stderr.
#[cfg(feature = "std")]
pub fn windows_daemon_args(
    user: &[String],
    root: &str,
    listen: &str,
    cache: Option<&std::path::Path>,
) -> Vec<String> {
    let mut args = effective_args(user, root, listen);
    let names_a_log = user
        .iter()
        .any(|arg| arg == "--log" || arg.starts_with("--log="));
    if !names_a_log && let Some(cache) = cache {
        args.push("--log".to_string());
        args.push(cache.join("searchd.log").display().to_string());
    }
    args
}

/// Builds Windows retrieval daemon args, appending `--log <cache>\searchctl-serve.log` unless `user` sets `--log`.
/// Required because the retrieval daemon releases the console assigned by Task Scheduler.
#[cfg(feature = "std")]
pub fn windows_retrieval_args(user: &[String], cache: Option<&std::path::Path>) -> Vec<String> {
    let mut args = user.to_vec();
    let names_a_log = user
        .iter()
        .any(|arg| arg == "--log" || arg.starts_with("--log="));
    if !names_a_log && let Some(cache) = cache {
        args.push("--log".to_string());
        args.push(cache.join("searchctl-serve.log").display().to_string());
    }
    args
}

/// Splits a command line into words while honoring double quotes.
pub fn command_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut escaped = false;
    for ch in command.chars() {
        if escaped {
            // Only unescape `\"` and `\\`; preserve other backslashes for Windows paths.
            if ch == '"' || ch == '\\' {
                current.push(ch);
            } else {
                current.push('\\');
                current.push(ch);
            }
            escaped = false;
            started = true;
            continue;
        }
        match ch {
            '\\' if quoted => {
                escaped = true;
            }
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(core::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if escaped {
        current.push('\\');
    }
    if started {
        words.push(current);
    }
    words
}

/// Extracts `--root <val>` or `--root=<val>` from a registered command line.
pub fn root_of(command: &str) -> Option<String> {
    let words = command_words(command);
    let mut iter = words.iter();
    while let Some(word) = iter.next() {
        if word == "--root" {
            return iter.next().cloned();
        }
        if let Some(root) = word.strip_prefix("--root=") {
            return Some(root.to_string());
        }
    }
    None
}

/// Extracts `--listen <val>` or `--listen=<val>` from a registered command line.
pub fn listen_of(command: &str) -> Option<String> {
    let words = command_words(command);
    let mut iter = words.iter();
    while let Some(word) = iter.next() {
        if word == "--listen" {
            return iter.next().cloned();
        }
        if let Some(value) = word.strip_prefix("--listen=") {
            return Some(value.to_string());
        }
    }
    None
}

/// Resolves the cache directory from explicit env vars (shared with `rgy-proto`).
#[cfg(feature = "std")]
pub fn cache_dir_from(
    xdg: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    local: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    rgy_proto::endpoint::cache_dir_from(xdg, home, local)
}

/// Resolves the platform cache directory, or `None` if no home/cache variable is set.
#[cfg(feature = "std")]
pub fn cache_dir() -> Option<std::path::PathBuf> {
    rgy_proto::endpoint::cache_dir()
}

/// Returns the daemon Unix socket path inside `cache_dir` (shared with `rgy-proto`).
#[cfg(feature = "std")]
pub fn socket_path_in(cache_dir: &std::path::Path) -> std::path::PathBuf {
    rgy_proto::endpoint::socket_path_in(cache_dir)
}

/// Returns the Windows named-pipe name for `user` (shared with `rgy-proto`).
/// Includes the sanitized username because the pipe namespace is machine-wide.
pub fn pipe_name_for(user: &str) -> String {
    rgy_proto::endpoint::pipe_name_for(user)
}

/// The named pipe the registered daemon listens on.
#[cfg(feature = "std")]
pub fn pipe_name() -> String {
    rgy_proto::endpoint::pipe_name()
}

/// Effective UID read from `/proc/self/status` (falling back to `id -u`, or `u32::MAX`).
#[cfg(feature = "std")]
pub fn effective_uid() -> u32 {
    if let Ok(text) = std::fs::read_to_string("/proc/self/status") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Uid:")
                && let Some(field) = rest.split_whitespace().nth(1)
                && let Ok(uid) = field.parse()
            {
                return uid;
            }
        }
    }
    run_capture("id", &["-u"])
        .and_then(|out| out.trim().parse().map_err(|e| format!("{e}")))
        .unwrap_or(u32::MAX)
}

/// Run a command, and answer with its standard output.
#[cfg(feature = "std")]
pub fn run_capture(program: &str, args: &[&str]) -> Result<String, String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program} is not there to run: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if stderr.is_empty() { stdout } else { stderr };
        Err(format!(
            "{} {} failed: {}",
            program,
            args.join(" "),
            if detail.is_empty() {
                "(no message)".to_string()
            } else {
                detail
            }
        ))
    }
}

/// Returns true if the command exits 0; captures output so init scripts do not pollute stdout.
#[cfg(feature = "std")]
pub fn exit_ok(program: &str, args: &[&str]) -> bool {
    std::process::Command::new(program)
        .args(args)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Lists `(pid, image)` from BSD `ps`, keeping only absolute paths so unknown commands are never killed.
#[cfg(feature = "std")]
pub fn ps_images() -> Vec<(u32, String)> {
    let Ok(text) = run_capture("ps", &["-axo", "pid=,command="]) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(pid) = fields.next().and_then(|field| field.parse::<u32>().ok()) else {
            continue;
        };
        let Some(image) = fields.next() else {
            continue;
        };
        if image.starts_with('/') {
            found.push((pid, image.to_string()));
        }
    }
    found
}

/// Sends default signal to `pid` via `kill`.
#[cfg(feature = "std")]
pub fn kill_process(pid: u32) -> Result<(), String> {
    run_capture("kill", &[pid.to_string().as_str()]).map(|_| ())
}

/// User owning this process (unlike [`daemon_user`], does not follow `SUDO_USER`).
#[cfg(feature = "std")]
pub fn process_user() -> String {
    for key in ["USER", "LOGNAME"] {
        if let Some(user) = std::env::var_os(key) {
            let user = user.to_string_lossy().to_string();
            if !user.is_empty() {
                return user;
            }
        }
    }
    run_capture("id", &["-un"]).unwrap_or_else(|_| "root".to_string())
}

/// User the daemon should run as: `SUDO_USER` when running as root under `sudo`, else [`process_user`].
#[cfg(feature = "std")]
pub fn daemon_user() -> String {
    if effective_uid() == 0
        && let Some(user) = std::env::var_os("SUDO_USER")
    {
        let user = user.to_string_lossy().to_string();
        if !user.is_empty() && user != "root" {
            return user;
        }
    }
    process_user()
}

/// Subset of an `/etc/passwd` entry.
#[cfg(feature = "std")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passwd {
    /// The numeric user id.
    pub uid: u32,
    /// The numeric group id.
    pub gid: u32,
    /// The home directory.
    pub home: std::path::PathBuf,
}

/// Reads the `/etc/passwd` entry for `user` without libc bindings.
#[cfg(feature = "std")]
pub fn passwd_entry(user: &str) -> Option<Passwd> {
    let text = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd_entry_in(&text, user)
}

/// Parses the `/etc/passwd` entry for `user` from `text`.
#[cfg(feature = "std")]
pub fn passwd_entry_in(text: &str, user: &str) -> Option<Passwd> {
    for line in text.lines() {
        let mut fields = line.split(':');
        let name = fields.next()?;
        if name != user {
            continue;
        }
        let _password = fields.next()?;
        let uid = fields.next()?.parse().ok()?;
        let gid = fields.next()?.parse().ok()?;
        let _gecos = fields.next()?;
        let home = fields.next()?;
        if home.is_empty() {
            return None;
        }
        return Some(Passwd {
            uid,
            gid,
            home: std::path::PathBuf::from(home),
        });
    }
    None
}

/// The paths an entry names, and whose they are.
#[cfg(feature = "std")]
#[derive(Debug, Clone)]
pub struct EntryPaths {
    /// The tree the daemon walks.
    pub root: std::path::PathBuf,
    /// The cache directory the socket and the diagnostics file live under.
    pub cache: Option<std::path::PathBuf>,
    /// Whether these belong to this process; when false, callers must not pre-create them
    /// or root would own directories the daemon's user cannot bind a socket in.
    pub mine: bool,
}

/// Resolves root and cache paths for `user`. Uses `<home>/.cache` for other users so
/// a `sudo` install does not point the daemon at root's tree, socket, or log.
#[cfg(feature = "std")]
pub fn entry_paths(user: &str) -> Result<EntryPaths, String> {
    if user == process_user() {
        return Ok(EntryPaths {
            root: home_dir().ok_or_else(no_home)?,
            cache: cache_dir(),
            mine: true,
        });
    }
    match passwd_entry(user) {
        Some(entry) => Ok(EntryPaths {
            cache: Some(entry.home.join(".cache")),
            root: entry.home,
            mine: false,
        }),
        None => Err(format!(
            "the entry would run the daemon as `{user}`, who is not in the passwd database, so \
             the tree and the socket it names cannot be worked out: install as `{user}`, or add \
             the account"
        )),
    }
}

/// Formats a mechanism name, appending the fallback caveat when applicable.
pub fn mechanism_label(mechanism: Mechanism) -> String {
    if mechanism.is_fallback() {
        format!(
            "{} (the fallback: no Task Scheduler entry, no restart policy)",
            mechanism.name()
        )
    } else {
        mechanism.name().to_string()
    }
}

/// Per-user Windows `Run` fallback key (avoids `HKLM`, which requires elevation).
pub const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// Outcome of an install. `armed` may be false even when `artifact` was written (e.g. no user bus).
#[cfg(feature = "std")]
#[derive(Debug, Clone)]
pub struct Report {
    /// The mechanism that is in place.
    pub mechanism: Mechanism,
    /// The file that was written, when the mechanism has one.
    pub artifact: Option<std::path::PathBuf>,
    /// The program command line that was registered.
    pub command: String,
    /// Whether the platform's own tool was told to arm it.
    pub armed: bool,
    /// What the user should know, in sentences.
    pub notes: Vec<String>,
}

/// What an uninstall did, in words.
#[cfg(feature = "std")]
#[derive(Debug, Clone)]
pub struct Removal {
    /// The mechanism that was looked for.
    pub mechanism: Mechanism,
    /// Whether something was there to remove.
    pub removed: bool,
    /// What the user should know, in sentences.
    pub notes: Vec<String>,
}

/// Outcome of a stop. `free` indicates the binary is no longer held and can be replaced.
#[cfg(feature = "std")]
#[derive(Debug, Clone)]
pub struct Stopped {
    /// The mechanism that was looked for.
    pub mechanism: Mechanism,
    /// Whether an entry is registered under that name.
    pub registered: bool,
    /// Whether the entry is stopped and its binary is free.
    pub free: bool,
    /// What the user should know, in sentences.
    pub notes: Vec<String>,
}

/// The user's home directory, when there is one: `USERPROFILE` on Windows and `HOME` elsewhere.
///
/// A tool with no home has nowhere to put a login item and nothing true to say about
/// one: with `HOME` unset, `status` used to answer "not registered" of a daemon that
/// was registered and running, from the folder the tool was started in (measured on
/// Linux on 2026-12-26). The answer is `None` now, and the caller says so.
#[cfg(feature = "std")]
pub fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os(home_key())
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
}

/// The sentence a caller says when there is no home: it names the variable, because
/// that is the one thing the user can do something about.
#[cfg(feature = "std")]
pub fn no_home() -> String {
    format!(
        "there is no home directory: {} is not set, and the login items live in it",
        home_key()
    )
}

/// The environment variable that holds the user's home directory.
#[cfg(feature = "std")]
fn home_key() -> &'static str {
    if cfg!(windows) { "USERPROFILE" } else { "HOME" }
}

/// Formats a path for command lines, stripping Windows `\\?\` prefixes that Task Scheduler rejects.
#[cfg(feature = "std")]
pub fn display_path(path: &std::path::Path) -> String {
    let text = path.display().to_string();
    #[cfg(windows)]
    {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
    }
    text
}

/// Validates that `path` is an existing file and returns its canonical path.
#[cfg(feature = "std")]
pub fn resolve_binary(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    if !path.exists() {
        return Err(format!("there is no file at {}", path.display()));
    }
    if !path.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    std::fs::canonicalize(path).map_err(|e| format!("cannot resolve {}: {e}", path.display()))
}

/// Finds the daemon next to the current executable, then on `PATH`.
#[cfg(feature = "std")]
pub fn find_daemon() -> Result<std::path::PathBuf, String> {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()));
    find_daemon_in(sibling.as_deref(), std::env::var_os("PATH").as_deref())
}

/// Finds the launcher next to the current executable, then on `PATH`.
#[cfg(feature = "std")]
pub fn find_launcher() -> Result<std::path::PathBuf, String> {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()));
    find_launcher_in(sibling.as_deref(), std::env::var_os("PATH").as_deref())
}

/// Searches `sibling_dir` then `path_var` for the optional launcher binary.
#[cfg(feature = "std")]
pub fn find_launcher_in(
    sibling_dir: Option<&std::path::Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> Result<std::path::PathBuf, String> {
    let mut looked = Vec::new();

    if let Some(dir) = sibling_dir {
        let candidate = dir.join(LAUNCHER_NAME);
        looked.push(candidate.display().to_string());
        if candidate.is_file() && is_executable(&candidate) {
            return resolve_binary(&candidate);
        }
    }

    if let Some(path) = path_var {
        for dir in std::env::split_paths(path) {
            let candidate = dir.join(LAUNCHER_NAME);
            if candidate.is_file() && is_executable(&candidate) {
                return resolve_binary(&candidate);
            }
        }
        looked.push(format!("the PATH ({})", path.to_string_lossy()));
    }

    Err(format!(
        "there is no {LAUNCHER_NAME} next to this tool and none on the PATH.\n  \
         looked in: {}\n  \
         the launcher is optional: the daemon works without it",
        if looked.is_empty() {
            "nowhere: this tool has no directory and the PATH is empty".to_string()
        } else {
            looked.join(", ")
        }
    ))
}

/// Searches `sibling_dir` then `path_var` for the daemon binary.
#[cfg(feature = "std")]
pub fn find_daemon_in(
    sibling_dir: Option<&std::path::Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> Result<std::path::PathBuf, String> {
    find_named_in(
        DAEMON_NAME,
        sibling_dir,
        path_var,
        "the daemon",
        "give the daemon's path with: --binary <path>",
    )
}

/// Retrieval daemon executable name (`searchctl.exe` on Windows, `searchctl` elsewhere; runs `serve`).
pub const RETRIEVAL_NAME: &str = if cfg!(windows) {
    "searchctl.exe"
} else {
    "searchctl"
};

/// Finds the retrieval daemon next to the current executable, then on `PATH`.
#[cfg(feature = "std")]
pub fn find_retrieval() -> Result<std::path::PathBuf, String> {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()));
    find_retrieval_in(sibling.as_deref(), std::env::var_os("PATH").as_deref())
}

/// Searches `sibling_dir` then `path_var` for the retrieval daemon binary.
#[cfg(feature = "std")]
pub fn find_retrieval_in(
    sibling_dir: Option<&std::path::Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> Result<std::path::PathBuf, String> {
    find_named_in(
        RETRIEVAL_NAME,
        sibling_dir,
        path_var,
        "the retrieval daemon",
        "the retrieval daemon is the searchctl binary in its `serve` mode",
    )
}

/// Searches `sibling_dir` then `path_var` for executable `name`.
#[cfg(feature = "std")]
fn find_named_in(
    name: &str,
    sibling_dir: Option<&std::path::Path>,
    path_var: Option<&std::ffi::OsStr>,
    what: &str,
    advice: &str,
) -> Result<std::path::PathBuf, String> {
    let mut looked = Vec::new();

    if let Some(dir) = sibling_dir {
        let candidate = dir.join(name);
        looked.push(candidate.display().to_string());
        if candidate.is_file() && is_executable(&candidate) {
            return resolve_binary(&candidate);
        }
    }

    if let Some(path) = path_var {
        for dir in std::env::split_paths(path) {
            let candidate = dir.join(name);
            if candidate.is_file() && is_executable(&candidate) {
                return resolve_binary(&candidate);
            }
        }
        looked.push(format!("the PATH ({})", path.to_string_lossy()));
    }

    Err(format!(
        "there is no {name} next to this tool and none on the PATH.\n  \
         looked in: {}\n  \
         {what}: {advice}",
        if looked.is_empty() {
            "nowhere: this tool has no directory and the PATH is empty".to_string()
        } else {
            looked.join(", ")
        }
    ))
}

/// Checks execute permission on Unix; on Windows checks that `path` is a file.
#[cfg(all(feature = "std", unix))]
pub fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(all(feature = "std", not(unix)))]
pub fn is_executable(path: &std::path::Path) -> bool {
    path.is_file()
}

/// Splits an argument string on whitespace (no shell quoting or escaping).
pub fn split_args(text: &str) -> Vec<String> {
    text.split_whitespace().map(ToString::to_string).collect()
}

/// Whether `name` can be an entry's name on every platform the tool
/// writes one for.
///
/// The name is a file's name before it is anything else — `name.service`,
/// `name.socket`, `name.desktop` — and systemd reads it as a unit name
/// too. So: ASCII letters, digits, `-`, `.` and `_`; it starts with a
/// letter, a digit or `_`, is at most 64 characters, and does not end in
/// a dot (a `--name x.` made `x..service`). A slash would leave the
/// folder the entry belongs to, and the rest is what systemd cannot
/// load. Asked of a name when it is written, and of a name only then:
/// an entry that is already on the machine under another kind of name
/// must still be found by `uninstall` and `status`.
pub fn check_entry_name(name: &str) -> Result<(), String> {
    let said = || format!("`{name}` is not a name an entry can have");
    if name.is_empty() {
        return Err("the entry needs a name".to_string());
    }
    if name.len() > 64 {
        return Err(format!("{}: it is longer than 64 characters", said()));
    }
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!(
            "{}: it has to start with a letter, a digit or `_`",
            said()
        ));
    }
    if let Some(bad) = name
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')))
    {
        return Err(format!(
            "{}: `{bad}` is not one of the letters, the digits, `-`, `.` and `_`",
            said()
        ));
    }
    if name.ends_with('.') {
        return Err(format!("{}: it cannot end in a dot", said()));
    }
    Ok(())
}

/// A folder of a test's own, taken away when the test ends —
/// however it ends.
#[cfg(all(test, feature = "std"))]
pub(crate) struct Temp(std::path::PathBuf);

#[cfg(all(test, feature = "std"))]
impl core::ops::Deref for Temp {
    type Target = std::path::PathBuf;

    fn deref(&self) -> &std::path::PathBuf {
        &self.0
    }
}

#[cfg(all(test, feature = "std"))]
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    /// The name is a file's name and a unit's, on every platform at once.
    #[test]
    fn an_entry_name_is_a_file_name_and_a_unit_name() {
        for good in ["rgy-searchd", "rgy_searchd", "rgy.searchd", "rgy2", "_rgy"] {
            check_entry_name(good).unwrap_or_else(|why| panic!("{good} should be taken: {why}"));
        }
        for (bad, because) in [
            ("", "needs a name"),
            ("../escape", "has to start"),
            ("a/b", "`/`"),
            (".hidden", "has to start"),
            ("-dash", "has to start"),
            ("a b", "` `"),
            ("buscaíndice", "`í`"),
            ("rgy:searchd", "`:`"),
            ("trailing.", "cannot end in a dot"),
        ] {
            let why = check_entry_name(bad).expect_err(bad);
            assert!(why.contains(because), "{bad}: {why}");
        }
        assert!(
            check_entry_name(&"a".repeat(65))
                .unwrap_err()
                .contains("64")
        );
        assert!(check_entry_name(&"a".repeat(64)).is_ok());
    }
    #[cfg(all(test, feature = "std"))]
    #[test]
    fn the_passwd_entry_is_the_accounts_own_line() {
        let text = "root:x:0:0:Charlie Root:/root:/bin/sh\n\
                    ana:x:1000:1000:Ana Maria:/home/Ana Maria:/bin/zsh\n\
                    nobody:x:65534:65534:Unprivileged:/nonexistent:/usr/sbin/nologin\n";
        let ana = super::passwd_entry_in(text, "ana").expect("ana is there");
        assert_eq!(ana.uid, 1000);
        assert_eq!(ana.gid, 1000);
        assert_eq!(ana.home, std::path::PathBuf::from("/home/Ana Maria"));

        assert!(super::passwd_entry_in(text, "bruno").is_none());

        let homeless = "ghost:x:1001:1001:::/usr/sbin/nologin\n";
        assert!(super::passwd_entry_in(homeless, "ghost").is_none());
    }

    #[cfg(all(test, feature = "std"))]
    #[test]
    fn the_paths_of_the_processs_own_user_are_its_own() {
        let paths = super::entry_paths(&super::process_user()).expect("the paths are worked out");
        assert!(paths.mine, "the paths of this process's user are its own");
        assert_eq!(
            paths.root,
            super::home_dir().expect("the test process has a home")
        );
    }

    /// The no-home sentence names the variable, because that is the one
    /// thing the user can do something about.
    #[cfg(all(test, feature = "std"))]
    #[test]
    fn the_sentence_names_the_variable() {
        let sentence = super::no_home();
        if cfg!(windows) {
            assert!(sentence.contains("USERPROFILE"), "{sentence}");
        } else {
            assert!(sentence.contains("HOME"), "{sentence}");
        }
    }

    #[cfg(all(test, feature = "std"))]
    #[test]
    fn the_windows_entry_names_the_diagnostics_file() {
        let cache = std::path::Path::new("cache-dir");
        let args = crate::windows_daemon_args(&[], "/home/u", "pipe:rgy-searchd", Some(cache));
        let log = args
            .iter()
            .position(|a| a == "--log")
            .expect("a log is named");
        assert!(
            args[log + 1].ends_with("searchd.log"),
            "the log is in the cache directory: {args:?}"
        );
    }

    #[cfg(all(test, feature = "std"))]
    #[test]
    fn the_readers_own_log_wins() {
        let cache = std::path::Path::new("cache-dir");
        let args = crate::windows_daemon_args(
            &["--log".to_string(), "mine.log".to_string()],
            "/home/u",
            "pipe:rgy-searchd",
            Some(cache),
        );
        let logs: Vec<&String> = args.iter().filter(|a| *a == "--log").collect();
        assert_eq!(logs.len(), 1, "the tool does not add a second one");
        assert!(args.iter().any(|a| a.contains("mine.log")), "{args:?}");
    }

    /// Non-Windows logs are handled by launchd or `linux::Linux::entry_args`.
    #[cfg(all(test, feature = "std"))]
    #[test]
    fn the_other_platforms_are_not_given_a_log() {
        let args = crate::effective_args(&[], "/home/u", "uds:/home/u/rgy.sock");
        assert!(!args.iter().any(|a| a == "--log"), "{args:?}");
    }

    #[cfg(all(test, feature = "std"))]
    #[test]
    fn the_retrievals_windows_entry_names_the_diagnostics_file() {
        let cache = std::path::Path::new("cache-dir");
        let args = crate::windows_retrieval_args(&[], Some(cache));
        let log = args
            .iter()
            .position(|a| a == "--log")
            .expect("a log is named");
        assert!(
            args[log + 1].ends_with("searchctl-serve.log"),
            "the log is in the cache directory: {args:?}"
        );
    }

    #[cfg(all(test, feature = "std"))]
    #[test]
    fn the_retrievals_readers_own_log_wins() {
        let cache = std::path::Path::new("cache-dir");
        let args = crate::windows_retrieval_args(
            &["--log".to_string(), "mine.log".to_string()],
            Some(cache),
        );
        let logs: Vec<&String> = args.iter().filter(|a| *a == "--log").collect();
        assert_eq!(logs.len(), 1, "the tool does not add a second one");
        assert!(args.iter().any(|a| a.contains("mine.log")), "{args:?}");
    }

    #[test]
    fn an_uninstall_takes_the_launcher_out_with_the_daemon() {
        let targets = uninstall_targets(None, false, Platform::Linux, None);
        assert_eq!(
            targets.len(),
            3,
            "the daemon, the launcher and the retrieval daemon: {targets:?}"
        );
        assert!(targets.contains(&default_name(Platform::Linux).to_string()));
        assert!(targets.contains(&launcher_default_name(Platform::Linux).to_string()));
        assert!(targets.contains(&retrieval_default_name(Platform::Linux).to_string()));
    }

    #[test]
    fn the_launchers_name_is_the_platforms_own() {
        let targets = uninstall_targets(None, false, Platform::MacOs, None);
        assert!(targets.contains(&"com.rgy.rgxy".to_string()), "{targets:?}");
        let targets = uninstall_targets(None, false, Platform::Windows, None);
        assert!(targets.contains(&"rgy-rgxy".to_string()), "{targets:?}");
    }

    #[test]
    fn a_named_uninstall_removes_that_one() {
        let targets = uninstall_targets(Some("my-entry"), false, Platform::Linux, None);
        assert_eq!(targets, vec!["my-entry".to_string()]);
    }

    #[test]
    fn the_launcher_alone_is_its_own_entry() {
        let targets = uninstall_targets(None, true, Platform::Linux, None);
        assert_eq!(targets, vec!["rgy-rgxy".to_string()]);
    }

    #[test]
    fn a_stop_takes_the_launcher_first_and_the_daemon_second() {
        for platform in [Platform::Windows, Platform::Linux] {
            let targets = stop_targets(None, false, platform, None);
            assert_eq!(
                targets,
                vec!["rgy-rgxy".to_string(), "rgy-searchd".to_string()],
                "the launcher is a client, and a client goes first: {targets:?}"
            );
        }
    }

    #[test]
    fn a_stop_where_the_launcher_has_no_entry_takes_the_daemon_alone() {
        for platform in [Platform::FreeBsd, Platform::MacOs] {
            let targets = stop_targets(None, false, platform, None);
            assert_eq!(
                targets,
                vec![default_name(platform).to_string()],
                "{targets:?}"
            );
        }
    }

    #[test]
    fn a_named_stop_takes_that_one_and_the_launcher_alone_takes_the_launcher() {
        assert_eq!(
            stop_targets(Some("my-entry"), false, Platform::Windows, None),
            vec!["my-entry".to_string()]
        );
        assert_eq!(
            stop_targets(None, true, Platform::Windows, None),
            vec!["rgy-rgxy".to_string()]
        );
    }

    #[test]
    fn the_record_is_the_answer_when_there_is_one() {
        let recorded = record::Entries {
            daemon: Some("my-entry".to_string()),
            launcher: None,
        };
        assert_eq!(
            uninstall_targets(None, false, Platform::Windows, Some(&recorded)),
            vec!["my-entry".to_string()],
            "the entry the install registered is the one that goes"
        );
        assert_eq!(
            stop_targets(None, false, Platform::Windows, Some(&recorded)),
            vec!["my-entry".to_string()],
            "the stop finds the entry the install registered"
        );
    }

    #[test]
    fn a_record_of_two_entries_takes_both_out() {
        let recorded = record::Entries {
            daemon: Some("my-entry".to_string()),
            launcher: Some("rgy-rgxy".to_string()),
        };
        assert_eq!(
            uninstall_targets(None, false, Platform::Windows, Some(&recorded)),
            vec!["my-entry".to_string(), "rgy-rgxy".to_string()],
            "the daemon and the launcher, both of them"
        );
    }

    #[test]
    fn a_name_the_user_gave_still_wins_over_the_record() {
        let recorded = record::Entries {
            daemon: Some("my-entry".to_string()),
            launcher: Some("rgy-rgxy".to_string()),
        };
        assert_eq!(
            uninstall_targets(
                Some("other-entry"),
                false,
                Platform::Windows,
                Some(&recorded)
            ),
            vec!["other-entry".to_string()],
            "the name on the command line is the entry that goes"
        );
        assert_eq!(
            stop_targets(
                Some("other-entry"),
                false,
                Platform::Windows,
                Some(&recorded)
            ),
            vec!["other-entry".to_string()],
            "the name on the command line is the entry that stops"
        );
        assert_eq!(
            daemon_entry_name(Some("other-entry"), Some(&recorded), Platform::Windows),
            "other-entry"
        );
    }

    #[test]
    fn the_launcher_alone_is_the_recorded_launcher() {
        let recorded = record::Entries {
            daemon: Some("my-entry".to_string()),
            launcher: Some("my-launcher".to_string()),
        };
        assert_eq!(
            uninstall_targets(None, true, Platform::Windows, Some(&recorded)),
            vec!["my-launcher".to_string()]
        );
        assert_eq!(
            stop_targets(None, true, Platform::Windows, Some(&recorded)),
            vec!["my-launcher".to_string()]
        );
        assert_eq!(
            launcher_entry_name(Some(&recorded), Platform::Windows),
            "my-launcher"
        );
    }

    #[test]
    fn a_stop_takes_the_launcher_first_out_of_the_record() {
        let recorded = record::Entries {
            daemon: Some("my-entry".to_string()),
            launcher: Some("my-launcher".to_string()),
        };
        assert_eq!(
            stop_targets(None, false, Platform::Windows, Some(&recorded)),
            vec!["my-launcher".to_string(), "my-entry".to_string()],
            "the launcher is a client, and a client goes first"
        );
    }

    #[test]
    fn without_a_record_the_default_names_are_the_answer() {
        assert_eq!(
            daemon_entry_name(None, None, Platform::Windows),
            "rgy-searchd"
        );
        assert_eq!(launcher_entry_name(None, Platform::Windows), "rgy-rgxy");
    }

    #[test]
    fn the_daemons_name_is_the_recorded_one() {
        let recorded = record::Entries {
            daemon: Some("my-entry".to_string()),
            launcher: None,
        };
        assert_eq!(
            daemon_entry_name(None, Some(&recorded), Platform::Windows),
            "my-entry"
        );
    }

    #[test]
    fn a_stop_status_separates_free_held_and_unregistered() {
        assert_eq!(stop_status(true, true), 0, "registered, and free");
        assert_eq!(stop_status(true, false), 2, "registered, and still held");
        assert_eq!(stop_status(false, true), 1, "nothing is registered");
        assert_eq!(stop_status(false, false), 1, "nothing is registered");
    }

    #[test]
    fn the_worst_entry_decides_a_stop_over_several() {
        assert_eq!(stop_status_of(&[0, 0]), 0);
        assert_eq!(
            stop_status_of(&[1, 0]),
            0,
            "a missing entry is not a failure"
        );
        assert_eq!(
            stop_status_of(&[0, 1]),
            0,
            "a missing entry is not a failure"
        );
        assert_eq!(stop_status_of(&[1, 1]), 1, "nothing was stopped at all");
        assert_eq!(
            stop_status_of(&[1, 2]),
            2,
            "a held binary decides the answer"
        );
        assert_eq!(
            stop_status_of(&[0, 2]),
            2,
            "a held binary decides the answer"
        );
        assert_eq!(
            stop_status_of(&[]),
            1,
            "nothing was asked for, so nothing was done"
        );
    }

    #[test]
    fn a_missing_launcher_does_not_undo_the_daemon() {
        assert_eq!(install_status(true, Launcher::Missing), 0);
        assert_eq!(install_status(false, Launcher::Missing), 2);
    }

    #[test]
    fn a_refused_stop_answers_with_a_status_of_its_own() {
        assert_eq!(
            stop_exit_status(&Ok(1)),
            1,
            "nothing is registered is still the answer it was"
        );
        assert_eq!(
            stop_exit_status(&Ok(0)),
            0,
            "a stop that is done is still the answer it was"
        );
        assert_eq!(
            stop_exit_status(&Ok(2)),
            2,
            "a binary that is still held is still the answer it was"
        );
        assert_eq!(
            stop_exit_status(&Err("the service would not stop".to_string())),
            STOP_FAILED,
            "a stop that was refused is not a stop that found nothing"
        );
        assert_ne!(
            STOP_FAILED, 1,
            "the refusal has to be told from 'nothing is registered'"
        );
    }

    #[test]
    fn the_image_is_looked_for_before_the_wait_when_no_supervisor_was_asked() {
        assert_eq!(
            free_steps(false),
            &[FreeStep::Look, FreeStep::End, FreeStep::Wait],
            "no supervisor to ask: the image is looked for at once"
        );
        assert_eq!(
            free_steps(true),
            &[
                FreeStep::Wait,
                FreeStep::Look,
                FreeStep::End,
                FreeStep::Wait
            ],
            "a supervisor was asked: the wait comes first"
        );
    }

    #[test]
    fn a_launcher_that_could_not_be_armed_is_said_so() {
        assert_eq!(install_status(true, Launcher::NotArmed), 2);
        assert_eq!(install_status(true, Launcher::Armed), 0);
    }

    #[test]
    fn every_daemon_under_the_installation_is_one_of_this_installations() {
        let dir = r"C:\Program Files\rgy";
        assert!(is_installation_daemon(
            r"C:\Program Files\rgy\searchd.exe",
            dir
        ));
        assert!(is_installation_daemon(
            r"C:\Program Files\rgy\avx2\searchd.exe",
            dir
        ));
        assert!(is_installation_daemon(
            r"C:\Program Files\rgy\znver4\searchd.exe",
            dir
        ));
        assert!(is_installation_daemon(
            r"C:\Program Files\rgy\avx2\deeper\searchd.exe",
            dir
        ));
        assert!(is_installation_daemon("/opt/rgy/avx2/searchd", "/opt/rgy"));
    }

    #[test]
    fn nothing_outside_the_daemons_of_this_installation_is_touched() {
        let dir = r"C:\Program Files\rgy";
        assert!(!is_installation_daemon(r"C:\outro\searchd.exe", dir));
        assert!(!is_installation_daemon(
            r"C:\Program Files\rgy\rgxy.exe",
            dir
        ));
        assert!(!is_installation_daemon(
            r"C:\Program Files\rgy\searchctl.exe",
            dir
        ));
        assert!(!is_installation_daemon(
            r"C:\Program Files\rgy\avx2\searchctl.exe",
            dir
        ));
        assert!(!is_installation_daemon(
            r"C:\Program Files\rgy2\searchd.exe",
            dir
        ));
        assert!(!is_installation_daemon(dir, dir));
        assert!(!is_installation_daemon(
            r"C:\Program Files\rgy\searchd.exe",
            ""
        ));
        assert!(!is_installation_daemon(
            r"C:\Program Files\rgy\searchd.exe",
            r"C:\"
        ));
        assert!(!is_installation_daemon("/opt/rgy/searchd", "/"));
    }

    #[test]
    fn the_long_path_prefix_and_the_case_do_not_hide_a_daemon() {
        let dir = r"C:\Program Files\rgy";
        assert!(is_installation_daemon(
            r"\\?\C:\Program Files\rgy\searchd.exe",
            dir
        ));
        assert!(is_installation_daemon(
            r"C:\PROGRAM FILES\RGY\AVX2\SEARCHD.EXE",
            dir
        ));
        assert!(is_installation_daemon(
            r"\\?\C:\PROGRAM FILES\RGY\SEARCHD.EXE",
            r"\\?\C:\Program Files\rgy"
        ));
        assert!(is_installation_daemon(
            r"\\?\UNC\server\share\rgy\searchd.exe",
            r"\\server\share\rgy"
        ));
        assert!(is_installation_daemon(
            r"C:\Program Files\rgy\avx2\searchd.exe",
            r"C:\Program Files\rgy\"
        ));
    }

    #[test]
    fn the_binary_under_the_installation_is_named_whatever_it_is_called() {
        let dir = r"C:\Program Files\rgy";
        assert_eq!(
            installation_binary_name(r"C:\Program Files\rgy\avx2\searchctl.exe", dir),
            Some("searchctl.exe")
        );
        assert_eq!(
            installation_binary_name("/opt/rgy/znver4/zen-rs", "/opt/rgy"),
            Some("zen-rs")
        );
        assert_eq!(
            installation_binary_name(r"C:\Program Files\rgy2\searchctl.exe", dir),
            None,
            "a sibling directory is another installation"
        );
        assert_eq!(installation_binary_name(dir, dir), None);
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_binary_that_is_not_there_is_refused() {
        let err = resolve_binary(std::path::Path::new("/definitely/not/here/searchd")).unwrap_err();
        assert!(err.contains("there is no file at"), "{err}");
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_directory_is_not_a_binary() {
        let dir = std::env::temp_dir();
        let err = resolve_binary(&dir).unwrap_err();
        assert!(err.contains("is not a file"), "{err}");
    }

    #[test]
    fn arguments_split_on_whitespace() {
        assert_eq!(
            split_args("--index /tmp/i --json"),
            vec![
                "--index".to_string(),
                "/tmp/i".to_string(),
                "--json".to_string()
            ]
        );
        assert!(split_args("   ").is_empty());
    }

    #[test]
    fn the_root_is_always_named() {
        assert_eq!(
            default_args("/home/u", "uds:/home/u/.cache/rgy/searchd.sock"),
            vec![
                "--root".to_string(),
                "/home/u".to_string(),
                "--listen".to_string(),
                "uds:/home/u/.cache/rgy/searchd.sock".to_string()
            ]
        );
    }

    #[test]
    fn the_users_arguments_go_after_the_root_and_the_transport() {
        let user = vec!["--json".to_string()];
        assert_eq!(
            effective_args(&user, "/home/u", "uds:/home/u/.cache/rgy/searchd.sock"),
            vec![
                "--root".to_string(),
                "/home/u".to_string(),
                "--listen".to_string(),
                "uds:/home/u/.cache/rgy/searchd.sock".to_string(),
                "--json".to_string()
            ]
        );
    }

    #[test]
    fn a_root_the_user_named_wins() {
        let user = vec!["--root".to_string(), "/data".to_string()];
        let args = effective_args(&user, "/home/u", "uds:/x");
        assert!(
            args.windows(2).any(|pair| pair == ["--root", "/data"]),
            "{args:?}"
        );
        assert!(
            !args.windows(2).any(|pair| pair == ["--root", "/home/u"]),
            "the user's root is the one that counts: {args:?}"
        );

        let inline = vec!["--root=/data".to_string()];
        let args = effective_args(&inline, "/home/u", "uds:/x");
        assert!(
            args.iter().any(|arg| arg == "--root=/data"),
            "the user's root is kept as it was written: {args:?}"
        );
        assert!(
            !args.iter().any(|arg| arg == "/home/u"),
            "the tool's root must not be there as well: {args:?}"
        );
    }

    #[test]
    fn a_transport_the_user_named_wins() {
        let user = vec!["--listen".to_string(), "uds:/tmp/x.sock".to_string()];
        let args = effective_args(&user, "/home/u", "uds:/home/u/.cache/rgy/searchd.sock");
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--listen", "uds:/tmp/x.sock"]),
            "{args:?}"
        );
        assert!(
            !args
                .windows(2)
                .any(|pair| pair[0] == "--listen" && pair[1].contains(".cache")),
            "the user's transport is the one that counts: {args:?}"
        );
    }

    #[test]
    fn the_transport_is_read_out_of_a_registered_command() {
        assert_eq!(
            listen_of("/opt/rgy/searchd --root /home/u --listen uds:/tmp/x.sock"),
            Some("uds:/tmp/x.sock".to_string())
        );
        assert_eq!(
            listen_of("/opt/rgy/searchd --listen=pipe:rgy-searchd-ana"),
            Some("pipe:rgy-searchd-ana".to_string())
        );
        assert_eq!(listen_of("/opt/rgy/searchd"), None);
    }

    #[test]
    fn the_pipe_name_carries_the_user() {
        assert_eq!(pipe_name_for("ana"), "rgy-searchd-ana");
        assert_eq!(pipe_name_for("Ana Maria"), "rgy-searchd-Ana_Maria");
        assert_eq!(pipe_name_for(""), "rgy-searchd");
    }

    #[cfg(feature = "std")]
    #[test]
    fn the_cache_directory_is_the_platforms_own() {
        if cfg!(windows) {
            assert_eq!(
                cache_dir_from(
                    None,
                    Some(std::ffi::OsStr::new(r"C:\Users\u")),
                    Some(std::ffi::OsStr::new(r"C:\Users\u\AppData\Local"))
                ),
                Some(std::path::PathBuf::from(r"C:\Users\u\AppData\Local"))
            );
            assert_eq!(
                cache_dir_from(None, Some(std::ffi::OsStr::new(r"C:\Users\u")), None),
                Some(std::path::PathBuf::from(r"C:\Users\u\AppData\Local"))
            );
            return;
        }
        assert_eq!(
            cache_dir_from(None, Some(std::ffi::OsStr::new("/home/u")), None),
            Some(if cfg!(target_os = "macos") {
                std::path::PathBuf::from("/home/u/Library/Caches")
            } else {
                std::path::PathBuf::from("/home/u/.cache")
            })
        );
        assert_eq!(
            cache_dir_from(
                Some(std::ffi::OsStr::new("/var/cache/u")),
                Some(std::ffi::OsStr::new("/home/u")),
                None
            ),
            Some(std::path::PathBuf::from("/var/cache/u"))
        );
        assert_eq!(cache_dir_from(None, None, None), None);
    }

    #[cfg(feature = "std")]
    #[test]
    fn the_socket_lives_where_the_index_lives() {
        assert_eq!(
            socket_path_in(std::path::Path::new("/home/u/.cache")),
            std::path::PathBuf::from("/home/u/.cache/rgy/searchd.sock")
        );
    }

    #[test]
    fn a_quoted_path_is_one_word() {
        let words = command_words(r#""C:\Program Files\rgy\searchd.exe" --root "C:\Users\a b""#);
        assert_eq!(
            words,
            vec![
                "C:\\Program Files\\rgy\\searchd.exe".to_string(),
                "--root".to_string(),
                "C:\\Users\\a b".to_string()
            ]
        );
    }

    #[test]
    fn the_root_is_read_out_of_a_registered_command() {
        assert_eq!(
            root_of(r#""C:\rgy\searchd.exe" --root "C:\Users\a b""#),
            Some("C:\\Users\\a b".to_string())
        );
        assert_eq!(
            root_of("/opt/rgy/searchd --root=/data"),
            Some("/data".to_string())
        );
        assert_eq!(root_of("/opt/rgy/searchd"), None);
    }

    #[cfg(feature = "std")]
    fn temp_dir(tag: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("rgy-autostart-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a temporary directory");
        Temp(dir)
    }

    #[cfg(feature = "std")]
    fn make_runnable(path: &std::path::Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
                .expect("the file is runnable");
        }
        #[cfg(not(unix))]
        let _ = path;
    }

    #[cfg(feature = "std")]
    #[test]
    fn the_daemon_next_to_the_tool_is_found() {
        let dir = temp_dir("find-sibling");
        let daemon = dir.join(DAEMON_NAME);
        std::fs::write(&daemon, b"not really a daemon").expect("the file is there");
        make_runnable(&daemon);

        let found = find_daemon_in(Some(&dir), None).expect("the daemon is found");
        assert_eq!(found.file_name(), Some(DAEMON_NAME.as_ref()));
    }

    #[cfg(feature = "std")]
    #[test]
    fn the_daemon_on_the_path_is_found() {
        let dir = temp_dir("find-path");
        let daemon = dir.join(DAEMON_NAME);
        std::fs::write(&daemon, b"not really a daemon").expect("the file is there");
        make_runnable(&daemon);

        let path = std::env::join_paths([dir.as_os_str()]).expect("the PATH is one entry");
        let found = find_daemon_in(None, Some(path.as_os_str())).expect("the daemon is found");
        assert_eq!(found.file_name(), Some(DAEMON_NAME.as_ref()));
    }

    #[cfg(feature = "std")]
    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_run_is_not_a_daemon() {
        let dir = temp_dir("find-not-runnable");
        let daemon = dir.join(DAEMON_NAME);
        std::fs::write(&daemon, b"not really a daemon").expect("the file is there");

        let err = find_daemon_in(Some(&dir), None).unwrap_err();
        assert!(err.contains("none on the PATH"), "{err}");
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_daemon_that_is_nowhere_says_where_it_looked() {
        let dir = temp_dir("find-nothing");
        let err = find_daemon_in(Some(&dir), None).unwrap_err();
        assert!(err.contains("next to this tool"), "{err}");
        assert!(err.contains("none on the PATH"), "{err}");
        assert!(err.contains("--binary"), "{err}");
    }
}
