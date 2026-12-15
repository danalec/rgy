// SPDX-License-Identifier: Apache-2.0

//! Arming the daemon at login, without asking.
//!
//! One command, three platforms, no elevation and no dialog:
//!
//!   * Linux — the form **this machine's service manager** reads, chosen
//!     from the machine and not from the operating system: a systemd
//!     **user** unit under `~/.config/systemd/user/`, an OpenRC or SysV
//!     script in `/etc/init.d`, a runit supervise directory in `/etc/sv`
//!     with its link in `/var/service`, or — where the manager has no user
//!     mode and this process is not root — the desktop session's own
//!     entry. See [`linux`].
//!   * macOS — a launchd agent under `~/Library/LaunchAgents/`.
//!   * Windows — a Task Scheduler task with a logon trigger. The task
//!     scheduler has no file form, so the command line is printed instead;
//!     when the task tool is not there, the weaker `HKCU\...\Run` value is
//!     written and the tool says so in as many words.
//!
//! Two rules hold on every platform:
//!
//!   1. **Nothing is elevated and nothing asks.** The entry goes into the
//!      *user's* own session — a user unit, a LaunchAgent, a task at
//!      `LIMITED` rights, a `HKCU` value. No root, no UAC, no dialog, no
//!      prompt: the user runs this command, and that is the consent.
//!
//!      The rule is this tool's, `install.ps1`'s and Scoop's. The one
//!      thing outside it is the Windows service, which the MSI installs
//!      with an administrator's consent, once — by the owner's decision
//!      of 2026-11-27 — because a service cannot exist without it. Where
//!      that service is the daemon, `install --launcher-only` registers
//!      the launcher and no daemon.
//!   2. **A failure is a sentence.** The tool prints what it did and what
//!      it could not do. It never opens a message box and never blocks
//!      waiting for an answer.
//!
//! The pieces are split so that the interesting part — which platform,
//! which mechanism, what the text says — is a pure function that can be
//! tested from any operating system, and so that the parts that touch the
//! machine are thin enough to read in one go.
//!
//! One thing crosses that line: the **record** ([`record`]). An install
//! that registers the daemon under a name the user picked leaves nothing
//! behind that says what it is called, and the commands that come after
//! — the uninstall, the stop, the status, the doctor — know the
//! platform's default names and nothing else. So the install writes the
//! names down, and they read them back.
//!
//! # `no_std`
//!
//! The crate is `no_std`: the decision — which platform, which mechanism,
//! which arguments — is portable, and it is in [`plan`]. The parts that
//! touch the machine (the files written, the commands run, the paths
//! resolved) are behind the `std` feature, because a machine is a machine.

#![no_std]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

/// Which platform, which mechanism — decided before anything is touched.
pub mod plan;

/// The record of what an install registered: the names it used, and the
/// file they are written down in.
///
/// The decision — which names a command works on — is portable and is
/// here; the file is behind the `std` feature, because a machine is a
/// machine.
pub mod record;

/// The text of the artifacts: the systemd unit, the launchd plist, the
/// commands the Windows tools take.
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

/// The daemon's file name on this platform.
///
/// The release ships the daemon next to this tool, so the name looked for
/// is the name the release ships it under: `searchd.exe` on Windows,
/// `searchd` everywhere else.
pub const DAEMON_NAME: &str = if cfg!(windows) {
    "searchd.exe"
} else {
    "searchd"
};

/// The name the launcher's entry gets on this platform.
///
/// The launchd label is a reverse-DNS name, because that is what launchd
/// expects; the other two are plain names.
///
/// The entry keeps the `rgy-rgxy` name even though the crate is `rgxy` and
/// the program the user types is `rgxy`: the entry is an identity on the
/// user's machine -- the file in Startup, the launchd label -- and the
/// uninstall finds it by that name. Renaming it would leave an installed
/// entry behind, starting the launcher at every login, with nothing left
/// to take it out.
pub fn launcher_default_name(platform: Platform) -> &'static str {
    match platform {
        Platform::MacOs => "com.rgy.rgxy",
        _ => "rgy-rgxy",
    }
}

/// The launcher's file name on this platform.
///
/// The launcher is a program of its own: the window is there in a few
/// milliseconds because the **daemon** has the index warm, not because
/// the launcher built one. So it needs its own login entry, under its
/// own name, and the release ships it next to the daemon.
pub const LAUNCHER_NAME: &str = if cfg!(windows) { "rgxy.exe" } else { "rgxy" };

/// Why the launcher has no login entry on the platforms where it has none.
///
/// The launcher is a floating window on Windows and the terminal interface
/// everywhere else, and a login entry has no terminal. Measured on the
/// CachyOS box: a unit whose `ExecStart` is `rgxy --endpoint …` runs, finds
/// no terminal, prints nothing and exits 0 — registered, enabled, and doing
/// nothing. `install --launcher` says this sentence there instead of
/// writing that unit, and the sentence is written once so the tool, the
/// installers and the tests cannot say three things.
pub const LAUNCHER_HAS_NO_LOGIN_ENTRY: &str = "the floating window is Windows-only today, and the terminal interface needs a terminal — which a login entry has not; run `rgxy` in a terminal instead";

/// The entries an uninstall takes out.
///
/// An install that registered the launcher registered **two** things, and
/// an uninstall that removes one of them leaves the other starting at
/// every login — which is how a user finds out that a tool they removed
/// is still running.
///
/// The retrieval daemon's entry is a third thing, and it is taken out
/// with the others: an uninstall that leaves the retrieval daemon
/// starting at every login is a daemon the user asked to have gone.
///
/// A name the user gave is the one entry they meant, and the launcher's
/// name on its own is the launcher's entry alone.
///
/// The record is what an install wrote down, and it is the answer when
/// there is one: the entries it names are the entries that are there.
/// Without it the platform's default names are the answer, which is what
/// every uninstall did before the record existed.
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

/// The entries a stop takes down.
///
/// The same entries an uninstall removes, with two differences, and both
/// are the stop's own:
///
///   * **The launcher goes first.** The launcher is a *client* of the
///     daemon: a window that is still asking a daemon that is going away
///     reports an error nobody caused. An uninstall does not care what
///     order it removes them in; a stop does.
///   * **A platform without a launcher entry has one entry less.** The
///     launcher is registered on Windows alone ([`launcher_entry_supported`]),
///     and a stop that named an entry which cannot exist would answer
///     "nothing was done" about a daemon it had just stopped.
///
/// A name the user gave is the one entry they meant, and the launcher's
/// name on its own is the launcher's entry alone.
///
/// The record is what an install wrote down, and it is the answer when
/// there is one — the launcher first, because that is the stop's order.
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

/// The daemon's entry name.
///
/// The name the user gave wins, then the name the record wrote down, and
/// the platform's default is the answer when there is neither — which is
/// the machine whose install was made before the record existed.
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

/// The launcher's entry name.
///
/// The name the record wrote down, and the platform's own when there is
/// no record: the launcher is registered under one name on every
/// platform, and the record says which.
pub fn launcher_entry_name(recorded: Option<&record::Entries>, platform: Platform) -> String {
    recorded
        .and_then(|entries| entries.launcher.clone())
        .unwrap_or_else(|| launcher_default_name(platform).to_string())
}

/// The exit status of a stop, for one entry.
///
/// A stop is asked for one reason: so that the binary can be replaced.
/// So the status says whether that is now true, and the three answers are
/// told apart:
///
///   * `0` — the entry is registered, it is not running, and its binary is
///     free. An entry that was already stopped is a stop that is done.
///   * `1` — there is no entry under that name, so nothing was done. It is
///     not a failure of the stop; it is a fact about the machine, and a
///     script that reads the status has to be able to tell it from the
///     next one.
///   * `2` — the entry is registered and something still holds its binary.
///     This is the one that must stop a copy: the file is not replaceable.
pub fn stop_status(registered: bool, free: bool) -> u8 {
    if !registered {
        1
    } else if free {
        0
    } else {
        2
    }
}

/// The status of a stop over several entries.
///
/// The rule is not "the worst number wins": an entry that is **not
/// registered** must not undo an entry that was stopped. A machine whose
/// daemon was installed without `--launcher` has no launcher entry, and
/// the launcher answers `1` — "there is no entry under that name" — about
/// a daemon the stop has just stopped and whose binary is now free. A
/// script that reads `1` as "do not copy" would then never replace
/// anything, and the tool would have told it not to.
///
/// So: a binary that is still held decides the answer whatever the others
/// did (`2`); otherwise an entry that is stopped and free says the stop is
/// done (`0`); and only when nothing at all was stopped is the answer `1`.
/// It is the rule [`install_status`] already follows for a launcher that
/// is not on the machine.
pub fn stop_status_of(statuses: &[u8]) -> u8 {
    if statuses.contains(&2) {
        2
    } else if statuses.contains(&0) {
        0
    } else {
        1
    }
}

/// The exit status of a stop that was refused.
///
/// A stop that failed is not a stop that found nothing: the first is a
/// refusal — the service would not stop, the task would not end — and the
/// second is a fact about the machine. A script that reads `1` as "there
/// is nothing registered" goes on to copy over a binary that is still
/// running, and the copy is refused, and the deployment rolls back. So the
/// refusal answers with a status of its own.
pub const STOP_FAILED: u8 = 3;

/// The exit status of a stop.
///
/// The status of what was stopped ([`stop_status_of`]) when the stop was
/// done, and [`STOP_FAILED`] when it could not be done.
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

/// The steps a stop takes about a registered binary, in order.
///
/// The order is the rule, and it is not the same on both sides of it:
///
///   * With a **supervisor asked** — a Windows service, a scheduled task —
///     the platform ends the process, and the wait is for the file to be
///     released: the wait comes first, and the image is looked for only
///     when the wait did not finish the job.
///   * With **no supervisor to ask** — the `HKCU\...\Run` fallback, where a
///     daemon started at an earlier login is a detached process and the
///     only thing that knows it is its own image — the image is looked for
///     and ended at once, and the wait comes after. A stop that waits the
///     patience before it looks for a process it could have ended in a
///     moment pays thirty seconds for nothing.
///
/// A wait that finds the file still held and no process of its own to end
/// is the end of the matter: there is nothing left to end, and waiting
/// again would gain nothing.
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

/// Whether a character separates two components of a path.
///
/// Both spellings count. The image comes from the platform and the
/// directory from a registered command line, and the two do not always
/// spell the separator the same way: a Windows command line can carry `/`
/// where the image the kernel names carries `\`.
fn is_separator(c: char) -> bool {
    c == '\\' || c == '/'
}

/// A path as the platform's own comparison would read it.
///
/// The long-path prefix comes off — `\\?\`, and the `\\?\UNC\` spelling of
/// a UNC path, which names the same tree as `\\` — exactly as the Windows
/// side takes it off before it compares two images.
fn without_long_path_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
}

/// Whether `dir` names a whole drive or the root of the disk.
///
/// A directory like that would put every daemon on the machine under this
/// installation, and the sweep is not for every daemon on the machine.
fn is_filesystem_root(dir: &str) -> bool {
    let trimmed = dir.trim_start_matches(is_separator);
    !trimmed.contains(is_separator) && trimmed.ends_with(':')
}

/// Whether an image is a daemon of the installation in `dir`.
///
/// This is the rule `stop --all` acts on: **every `searchd` whose image
/// lives under this installation's directory**, at any depth — so the tuned
/// builds in `avx2\` and `znver4\` count beside the one the login entry
/// registered — and nothing else. A daemon of another installation lives in
/// another directory, so the rule that keeps a stop from reaching into
/// somebody else's session is kept.
///
/// What it refuses, and why each refusal is the safe direction:
///
///   * an image that is not **under** the directory: `…\outro\searchd.exe`
///     is somebody else's, and `…\rgy2\searchd.exe` is not `…\rgy`;
///   * a file that is not the daemon: `rgxy.exe` is the launcher and
///     `searchctl.exe` is the retrieval daemon, and neither holds the
///     daemon's image;
///   * a directory that is a whole drive or the root of the disk, and an
///     empty one: those would name every daemon on the machine.
///
/// The comparison is case-insensitive and takes the long-path prefix off,
/// the way `same_image` does, because Windows itself compares paths that
/// way and the platform may hand back the prefixed form.
pub fn is_installation_daemon(image: &str, dir: &str) -> bool {
    let image = without_long_path_prefix(image);
    let dir = without_long_path_prefix(dir);
    let dir = dir.trim_end_matches(is_separator);
    if dir.is_empty() || is_filesystem_root(dir) {
        return false;
    }
    // The image has to start with the directory AND continue with a
    // separator: a name that merely begins with the directory's name is a
    // sibling directory, not a file in it.
    let Some(head) = image.get(..dir.len()) else {
        return false;
    };
    if !head.eq_ignore_ascii_case(dir) {
        return false;
    }
    let rest = &image[dir.len()..];
    let Some(first) = rest.chars().next() else {
        return false;
    };
    if !is_separator(first) {
        return false;
    }
    let rest = rest.trim_start_matches(is_separator);
    if rest.is_empty() {
        return false;
    }
    let name = rest.rsplit(is_separator).next().unwrap_or(rest);
    name.eq_ignore_ascii_case("searchd") || name.eq_ignore_ascii_case("searchd.exe")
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

/// The exit status of an install.
///
/// The daemon's own state decides it, and the launcher only makes it
/// worse when the launcher was **written and could not be armed**: a
/// launcher that is not on the machine is not a failure of the daemon,
/// because the daemon carries the index and works without it.
///
/// The status has to keep saying what happened to the daemon. A status
/// that says "nothing was done" when the daemon was done is a status that
/// lies, and a script that reads it would take the daemon back out.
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

/// The arguments the daemon is registered with, when the user names none.
///
/// The root is **always** explicit, and that is the whole point of it.
/// The daemon starts with `--root .`, and the directory a login entry
/// starts in is not the user's home: it is `C:\Windows\System32` on
/// Windows and `/` on macOS. A daemon that inherits the platform's login
/// directory indexes the wrong tree — the System32, or the root of the
/// disk — and says nothing about it.
///
/// The transport is named too, and for the same reason: the daemon's own
/// default is stdio, and stdio ends. A login entry has no standard input
/// to read from, so the daemon reads one EOF and exits — registered,
/// started, and gone. See [`crate::plan::Transport`].
pub fn default_args(root: &str, listen: &str) -> Vec<String> {
    vec![
        "--root".to_string(),
        root.to_string(),
        "--listen".to_string(),
        listen.to_string(),
    ]
}

/// The arguments actually registered: the user's, with the root and the
/// transport in front of them unless the user named one of their own.
///
/// A user who says `--args "--root /data"` gets exactly that root; a user
/// who says `--args "--listen uds:/tmp/x.sock"` gets exactly that
/// transport. The root and the transport are the tool's business when the
/// user stays quiet about them, and the user's when they do not.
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

/// The arguments the Windows entry registers for the daemon.
///
/// The Windows entry adds the DIAGNOSTICS FILE, and the reason is the
/// daemon's own shape there: it is a GUI application, so that Windows never
/// opens a terminal window for it at the login — and a GUI application has
/// no console, so a diagnostic written to the standard error is a
/// diagnostic that is lost. The file is where the diagnostics go.
///
/// The other platforms are answered by their own module: macOS needs
/// nothing (launchd keeps the log), and on Linux the systemd form reads the
/// journal while the four forms whose manager keeps none name a file of
/// their own — see `linux::Linux::entry_args`.
///
/// A user who names a log of their own keeps it: the tool's default is a
/// default, and a default does not overrule the reader.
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

/// The retrieval daemon's Windows entry adds the DIAGNOSTICS FILE too,
/// and for the same reason: the task scheduler starts the program in the
/// user's own session, and the console it is given is a WINDOW that stays
/// there for as long as the program runs. The daemon gives that console
/// back, and the diagnostics need somewhere else to go.
///
/// A user who names a log of their own keeps it: the tool's default is a
/// default, and a default does not overrule the reader.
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

/// The words of a command line, with the double quotes honoured.
///
/// The registered command is read back from the platform's own artefact —
/// a unit file, a plist, a scheduled task — and the user may have edited
/// it. A path with a space in it is one word, and a tokenizer that splits
/// on whitespace alone would turn it into two.
pub fn command_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut escaped = false;
    for ch in command.chars() {
        if escaped {
            // The two escapes that exist in practice are the backslash and
            // the quote. Every other backslash is a backslash: a Windows
            // path is full of them, and eating them would name a different
            // tree than the one the daemon walks.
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
        // A trailing backslash is a backslash.
        current.push('\\');
    }
    if started {
        words.push(current);
    }
    words
}

/// The root a registered command indexes, if it names one.
///
/// Both spellings are read: `--root /data` and `--root=/data`. The
/// answer is the tree the daemon will walk, and the doctor prints it so
/// the user can see what their daemon is looking at.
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

/// The transport a registered command listens on, if it names one.
///
/// Both spellings are read: `--listen uds:/path` and `--listen=uds:/path`.
/// The answer is where the daemon takes its clients, and the doctor prints
/// it: a client that does not know where the daemon is cannot reach it.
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

/// The directory the platform keeps its cache in, given the environment.
///
/// The same shape the daemon's own index uses (`name-core`'s
/// `persist::cache_dir_from`): `XDG_CACHE_HOME` when it is set, else
/// `~/.cache` on Linux and `~/Library/Caches` on macOS; Windows keeps
/// `%LOCALAPPDATA%`, and `%USERPROFILE%\AppData\Local` when that is unset.
///
/// The socket goes in the same place, so the daemon's index and the
/// socket the clients reach it through are in one directory.
///
/// Split from the path logic so the test does not have to mutate the
/// process environment: a test that sets `HOME` races every other test in
/// the process.
///
/// The rule itself lives in `rgy-proto`, next to the client that has to
/// find this daemon: a registration that writes one path and a client that
/// looks for another is a client that never answers.
#[cfg(feature = "std")]
pub fn cache_dir_from(
    xdg: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    local: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    rgy_proto::endpoint::cache_dir_from(xdg, home, local)
}

/// The platform's cache directory.
///
/// `None` when the platform has no home to speak of: a machine with
/// neither `XDG_CACHE_HOME` nor `HOME` has nowhere to keep a socket, and
/// the install says so rather than inventing a path in a shared
/// directory.
#[cfg(feature = "std")]
pub fn cache_dir() -> Option<std::path::PathBuf> {
    rgy_proto::endpoint::cache_dir()
}

/// The socket the registered daemon listens on, under a cache directory.
///
/// It lives in the `rgy` directory the daemon already keeps its index in:
/// one directory for this root's files, in the place the platform owns.
#[cfg(feature = "std")]
pub fn socket_path_in(cache_dir: &std::path::Path) -> std::path::PathBuf {
    rgy_proto::endpoint::socket_path_in(cache_dir)
}

/// The name of the named pipe the registered daemon listens on, for a user.
///
/// The pipe namespace belongs to the machine and not to the user, so the
/// user's own name is part of the name: two people logged into the same
/// Windows have two daemons, and each one answers on its own pipe.
///
/// The name is spelled with the characters a pipe name can carry, and
/// anything else becomes an underscore — a name the platform will refuse
/// is a service that does not start.
pub fn pipe_name_for(user: &str) -> String {
    rgy_proto::endpoint::pipe_name_for(user)
}

/// The named pipe the registered daemon listens on.
#[cfg(feature = "std")]
pub fn pipe_name() -> String {
    rgy_proto::endpoint::pipe_name()
}

/// The effective user id of this process, without a binding.
///
/// `/proc/self/status` carries all four ids on its `Uid:` line, and the
/// second is the effective one. A machine without `/proc` reads as "not
/// root", which is the answer that changes nothing where nothing is
/// installable without root.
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

/// Whether the command answers with a zero status.
///
/// The output is captured and dropped, not inherited: an init script's
/// `status` prints a sentence of its own, and a `rgy-autostart status` that
/// let it through would print the manager's words in the middle of its own.
#[cfg(feature = "std")]
pub fn exit_ok(program: &str, args: &[&str]) -> bool {
    std::process::Command::new(program)
        .args(args)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// The images of the running processes, as `ps` names them.
///
/// BSD's `ps` — FreeBSD and macOS — is asked for the id and the command
/// line, and the first word of the command line is the image the process
/// was started with. A first word that is not an absolute path is not an
/// image this tool can place under a directory, so it is skipped rather
/// than guessed at: a stop that ended a process it could not identify
/// would be a stop that reached into somebody else's session.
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

/// End a process by its id, with the platform's own `kill`.
///
/// The id is one the caller found by image path, so this never ends a
/// process nobody looked for. A refusal is a refusal: the caller answers
/// with a status of its own rather than saying nothing was there.
#[cfg(feature = "std")]
pub fn kill_process(pid: u32) -> Result<(), String> {
    run_capture("kill", &[pid.to_string().as_str()]).map(|_| ())
}

/// The user this process belongs to.
///
/// It is NOT the user behind `sudo`: that is [`daemon_user`], and the
/// difference is the whole point of the pair.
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

/// The user the daemon runs as: the human behind `sudo`, else this
/// process's own.
///
/// An entry written with root's rights has to run the daemon as the person
/// who asked for it -- and name THAT person's tree, socket and diagnostics
/// file, which is what [`entry_paths`] is for.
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

/// One line of the passwd database, as far as this tool needs it.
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

/// The passwd entry for `user`, read from `/etc/passwd`.
///
/// The file is read rather than asked of a binding, as everywhere else in
/// this crate: a lookup that needs a C library is a dependency the tree
/// does not have, and this one is a line of text.
#[cfg(feature = "std")]
pub fn passwd_entry(user: &str) -> Option<Passwd> {
    let text = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd_entry_in(&text, user)
}

/// The passwd entry for `user` in `text`: the pure half, and the one the
/// tests exercise.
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
    /// Whether these are this process's own paths.
    ///
    /// When they are not, this process must not create anything in them:
    /// a directory root made first is root's, and the daemon -- which runs
    /// as the entry's user -- could not bind a socket in it. The daemon
    /// makes its own directory.
    pub mine: bool,
}

/// The paths an entry that runs the daemon as `user` names.
///
/// An install run by the person it is for needs nothing special: the paths
/// are this process's own. An install run with root's rights for another
/// user is the case this exists for -- measured, not guessed: with `sudo`
/// the entry dropped to the right user and still named root's tree,
/// root's socket and root's diagnostics file, and the daemon could not
/// write in any of them.
///
/// The cache directory is the account's own default (`<home>/.cache`): a
/// session that sets `XDG_CACHE_HOME` would have its client look
/// somewhere else, and the doctor is what says so.
#[cfg(feature = "std")]
pub fn entry_paths(user: &str) -> Result<EntryPaths, String> {
    if user == process_user() {
        return Ok(EntryPaths {
            root: home_dir(),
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

/// The mechanism's name, with the fallback's caveat.
///
/// The caveat is not decoration: the registry value is the weaker
/// mechanism, and a user reading the output has to be able to tell which
/// of the two they got.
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

/// The `Run` key the fallback writes to: the user's own hive, never the
/// machine's. A machine-wide entry would need an administrator, and the
/// daemon does not need one.
pub const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// What an install did, in words.
///
/// `armed` is the honest bit: the artifact (a unit file, a plist, a task)
/// and the mechanism that arms it are two different things, and the second
/// can fail for reasons that have nothing to do with the first — no user
/// bus on a headless box, no permission to write the task. The tool then
/// says so, instead of claiming a success that did not happen.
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

/// What a stop did, in words.
///
/// `free` is the bit the caller came for: the entry is not running and its
/// binary can be replaced. On Windows that is the image no longer being
/// held; on the unix platforms it is the unit or the agent no longer being
/// active. Either way it is the answer to "may I copy over this file now".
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

/// The user's home directory.
///
/// `HOME` on the unix side and `USERPROFILE` on the Windows side: the
/// platform's own variable, so a user who overrides it gets the override.
#[cfg(feature = "std")]
pub fn home_dir() -> std::path::PathBuf {
    std::env::var_os(home_key())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// The environment variable that holds the user's home directory.
#[cfg(feature = "std")]
fn home_key() -> &'static str {
    if cfg!(windows) { "USERPROFILE" } else { "HOME" }
}

/// The path as the user should read it.
///
/// `canonicalize` on Windows returns the long-path form (`\\?\C:\...`),
/// which the file APIs want and a *command line* does not: a scheduled
/// task created with that prefix holds a command that cannot be started.
/// So the prefix comes off before the path is written into anything the
/// platform will run.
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

/// The absolute path of a daemon binary, or the sentence saying why there
/// is none.
///
/// A tool that registers a path that does not exist is worse than no tool:
/// the entry is there, the daemon is not, and the user finds out at the
/// next login, in a way that looks like a broken product.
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

/// The daemon this tool registers.
///
/// Two places are looked at, in this order: the directory this tool is in
/// — the release installs the two side by side — and the PATH. The error
/// names both, because "there is no daemon" without saying where it
/// looked is a sentence the user cannot act on.
#[cfg(feature = "std")]
pub fn find_daemon() -> Result<std::path::PathBuf, String> {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()));
    find_daemon_in(sibling.as_deref(), std::env::var_os("PATH").as_deref())
}

/// The launcher this tool registers.
///
/// The same two places, and in the same order: next to this tool, and
/// then the PATH.
#[cfg(feature = "std")]
pub fn find_launcher() -> Result<std::path::PathBuf, String> {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()));
    find_launcher_in(sibling.as_deref(), std::env::var_os("PATH").as_deref())
}

/// The launcher, looked for in two places.
///
/// The launcher is optional: the daemon is the product and the launcher
/// is a face on it. A machine without the launcher has a daemon and no
/// window, and that is a machine that works.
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

/// The daemon, looked for in two places.
///
/// The two places are a parameter and not the environment, so the search
/// can be tested without a machine: a test that looks for the daemon on
/// the machine running it finds the one the build put next to the test
/// binary, and registers it.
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

/// The retrieval daemon's file name on this platform.
///
/// The retrieval daemon is the `searchctl` binary in its `serve` mode: the
/// index, the model and the graph are opened ONCE and every question
/// after that is answered from what is already in memory. It is a daemon
/// of its own, on an endpoint of its own, and the login entry that arms
/// it is an entry of its own.
pub const RETRIEVAL_NAME: &str = if cfg!(windows) {
    "searchctl.exe"
} else {
    "searchctl"
};

/// The retrieval daemon, looked for in two places.
///
/// The same two places, and in the same order: next to this tool, and
/// then the PATH.
#[cfg(feature = "std")]
pub fn find_retrieval() -> Result<std::path::PathBuf, String> {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()));
    find_retrieval_in(sibling.as_deref(), std::env::var_os("PATH").as_deref())
}

/// The retrieval daemon, looked for in two places.
///
/// The two places are a parameter and not the environment, so the search
/// can be tested without a machine.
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

/// A program, looked for in two places.
///
/// The one search every "find the thing the release ships next to this
/// tool" needs, so the three of them cannot drift apart in what they
/// look at or in what they say when they do not find it.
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

/// Whether the file can be run.
///
/// On unix the bit is the answer; on Windows a file that is there is a
/// file that can be run.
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

/// Split a daemon argument string into arguments.
///
/// The platform tools take an argument *list* (a launchd `ProgramArguments`
/// array, a systemd `ExecStart` line), while the user thinks in one string.
/// The split is on whitespace, which is what the shell would have done, and
/// it is deliberately not a shell: nothing here is quoted, escaped, or
/// interpreted.
pub fn split_args(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(alloc::string::ToString::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    /// The passwd database is read as the text it is.
    ///
    /// The fields are `name:password:uid:gid:gecos:home:shell`, and the
    /// account's own line is the one whose first field is the name: a
    /// lookup that took the first line would hand every entry root's home.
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

        // A line with no home directory is no answer: an entry that named
        // the tree as an empty path would index nothing and say nothing.
        let homeless = "ghost:x:1001:1001:::/usr/sbin/nologin\n";
        assert!(super::passwd_entry_in(homeless, "ghost").is_none());
    }

    /// An install run by the person it is for names that person's own
    /// paths, and says they are this process's.
    #[cfg(all(test, feature = "std"))]
    #[test]
    fn the_paths_of_the_processs_own_user_are_its_own() {
        let paths = super::entry_paths(&super::process_user()).expect("the paths are worked out");
        assert!(paths.mine, "the paths of this process's user are its own");
        assert_eq!(paths.root, super::home_dir());
    }

    /// The Windows entry names the diagnostics file.
    ///
    /// It stands down with the `std` feature: the function it tests is a
    /// `std`-only thing, and a test of a function that does not exist in
    /// the `no_std` build cannot compile in it.
    #[cfg(all(test, feature = "std"))]
    ///
    /// The daemon is a GUI application there, so it has no console to write
    /// a diagnostic to, and a diagnostic written to a handle that is not
    /// there is a diagnostic that is lost.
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

    /// A reader who names a log of their own keeps it.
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

    /// This helper gives no log to anyone but Windows: macOS needs none
    /// (launchd keeps the log) and on Linux the file is named by
    /// `linux::Linux::entry_args`, for the forms whose manager keeps no
    /// journal.
    #[cfg(all(test, feature = "std"))]
    #[test]
    fn the_other_platforms_are_not_given_a_log() {
        let args = crate::effective_args(&[], "/home/u", "uds:/home/u/rgy.sock");
        assert!(!args.iter().any(|a| a == "--log"), "{args:?}");
    }

    /// The retrieval daemon's Windows entry names the diagnostics file too.
    ///
    /// The task scheduler starts it in the user's own session, where the
    /// console it is given is a window that stays there for as long as the
    /// program runs. The daemon gives that console back, so the
    /// diagnostics need somewhere else to go.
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

    /// And a reader who names a log of their own keeps it.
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

    /// An uninstall takes the launcher and the retrieval daemon out with
    /// the daemon.
    ///
    /// An install that registered the launcher registered two things, and
    /// an uninstall that removes one of them leaves the other starting at
    /// every login. The retrieval daemon's entry is a third thing, and it
    /// goes with the others: an uninstall that leaves the retrieval
    /// daemon starting at every login is a daemon the user asked to have
    /// gone.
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

    /// The macOS label is the launchd one, and the uninstall asks for it.
    #[test]
    fn the_launchers_name_is_the_platforms_own() {
        let targets = uninstall_targets(None, false, Platform::MacOs, None);
        assert!(targets.contains(&"com.rgy.rgxy".to_string()), "{targets:?}");
        let targets = uninstall_targets(None, false, Platform::Windows, None);
        assert!(targets.contains(&"rgy-rgxy".to_string()), "{targets:?}");
    }

    /// A name the user gave is the one entry they meant.
    #[test]
    fn a_named_uninstall_removes_that_one() {
        let targets = uninstall_targets(Some("my-entry"), false, Platform::Linux, None);
        assert_eq!(targets, vec!["my-entry".to_string()]);
    }

    /// The launcher alone is the launcher's entry alone.
    #[test]
    fn the_launcher_alone_is_its_own_entry() {
        let targets = uninstall_targets(None, true, Platform::Linux, None);
        assert_eq!(targets, vec!["rgy-rgxy".to_string()]);
    }

    /// A stop takes the launcher first and the daemon second.
    ///
    /// The launcher is a *client* of the daemon: a window that is still
    /// asking a daemon that is going away reports an error nobody caused.
    #[test]
    fn a_stop_takes_the_launcher_first_and_the_daemon_second() {
        let targets = stop_targets(None, false, Platform::Windows, None);
        assert_eq!(
            targets,
            vec!["rgy-rgxy".to_string(), "rgy-searchd".to_string()],
            "the launcher is a client, and a client goes first: {targets:?}"
        );
    }

    /// A platform without a launcher entry has one entry less to stop.
    ///
    /// Naming an entry that cannot exist would answer "nothing was done"
    /// about a daemon the stop had just stopped.
    #[test]
    fn a_stop_where_the_launcher_has_no_entry_takes_the_daemon_alone() {
        for platform in [Platform::Linux, Platform::MacOs] {
            let targets = stop_targets(None, false, platform, None);
            assert_eq!(
                targets,
                vec![default_name(platform).to_string()],
                "{targets:?}"
            );
        }
    }

    /// The two rules an uninstall obeys are the stop's too: a name the
    /// user gave is the one entry they meant, and the launcher alone is
    /// the launcher's entry alone.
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

    /// The record is the answer when there is one.
    ///
    /// An install that registered the daemon under a name the user picked
    /// wrote that name down, and the uninstall takes out the entry it
    /// names — not the platform's default names, which are not there. An
    /// uninstall that looked for the defaults found neither, said
    /// "removed: nothing" and left the entry registered, starting the
    /// daemon at every login.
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

    /// A record that names the launcher too takes both out.
    ///
    /// An install with `--launcher` registered two things, and an
    /// uninstall that takes one of them leaves the other starting at
    /// every login.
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

    /// A name the user gave wins over the record.
    ///
    /// The record says what the last install registered; the name on the
    /// command line says what this call is about. The call is the more
    /// specific of the two, so it is the one that counts.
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

    /// The launcher alone is the launcher's entry alone, and the record
    /// says which launcher that is.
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

    /// A stop takes the launcher first out of the record too.
    ///
    /// The launcher is a client of the daemon, and a client goes first.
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

    /// Without a record the platform's default names are the answer.
    ///
    /// That is what a machine whose install was made before the record
    /// existed gets, and it is what every command did before.
    #[test]
    fn without_a_record_the_default_names_are_the_answer() {
        assert_eq!(
            daemon_entry_name(None, None, Platform::Windows),
            "rgy-searchd"
        );
        assert_eq!(launcher_entry_name(None, Platform::Windows), "rgy-rgxy");
    }

    /// The daemon's name is the recorded one when there is no other.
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

    /// The status tells a binary that is free from one that is still held,
    /// and both from a name that is not registered at all.
    #[test]
    fn a_stop_status_separates_free_held_and_unregistered() {
        assert_eq!(stop_status(true, true), 0, "registered, and free");
        assert_eq!(stop_status(true, false), 2, "registered, and still held");
        assert_eq!(stop_status(false, true), 1, "nothing is registered");
        assert_eq!(stop_status(false, false), 1, "nothing is registered");
    }

    /// One entry that is still held decides the answer, whatever the
    /// others did: the caller asked for all of them to be free.
    ///
    /// And an entry that is not registered does not undo one that was
    /// stopped. A daemon installed without `--launcher` has no launcher
    /// entry, so a plain stop answers `1` for the launcher and `0` for the
    /// daemon — and the answer a script reads has to be the `0`.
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

    /// A launcher that is not on the machine does not undo the daemon.
    ///
    /// The status says what happened to the daemon, because a status that
    /// says "nothing was done" when the daemon was done is a status that
    /// lies.
    #[test]
    fn a_missing_launcher_does_not_undo_the_daemon() {
        assert_eq!(install_status(true, Launcher::Missing), 0);
        assert_eq!(install_status(false, Launcher::Missing), 2);
    }

    /// A refused stop is not a stop that found nothing.
    ///
    /// The two answers are about different things: one is a refusal, the
    /// other is a fact about the machine. A script that reads `1` as
    /// "nothing is registered" goes on to copy over a binary that is still
    /// running.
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

    /// With no supervisor to ask, the image is looked for before the wait.
    ///
    /// The `HKCU\...\Run` fallback has no supervisor: a daemon it started
    /// at an earlier login is a detached process, and the only thing that
    /// knows it is its own image. So the image is looked for and ended at
    /// once, and the patience is spent after — on a file that is already
    /// free. With a supervisor asked, the platform ends the process and
    /// the wait comes first.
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

    /// A launcher that was written and could not be armed is said so.
    #[test]
    fn a_launcher_that_could_not_be_armed_is_said_so() {
        assert_eq!(install_status(true, Launcher::NotArmed), 2);
        assert_eq!(install_status(true, Launcher::Armed), 0);
    }

    /// The sweep ends every daemon of this installation, and the tuned
    /// builds are part of it.
    ///
    /// An update has to overwrite every binary the installation shipped,
    /// and the release ships the tuned builds beside the one the login
    /// entry registered: a stop that ended only the registered image would
    /// leave `avx2\searchd.exe` running in the way of the copy.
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
        // The other platforms' spelling, with no extension on the daemon.
        assert!(is_installation_daemon("/opt/rgy/avx2/searchd", "/opt/rgy"));
    }

    /// A daemon of another installation is somebody else's, and the other
    /// programs of this one are not the daemon.
    ///
    /// The launcher is a client and the retrieval daemon is another
    /// program: neither is the image an update has to overwrite, and a
    /// sweep that ended them would be a sweep that ended a window the user
    /// is looking at.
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
        // A directory whose name merely begins with this one's is a
        // sibling, not a file inside it.
        assert!(!is_installation_daemon(
            r"C:\Program Files\rgy2\searchd.exe",
            dir
        ));
        // The directory itself is not an image, and nothing under it is
        // when the directory is not named at all or is the whole disk.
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

    /// The platform may hand back the long-path form, and Windows compares
    /// paths without regard to case.
    ///
    /// The two are the same rules the Windows side applies when it compares
    /// two images, so an image the kernel names with the prefix is not a
    /// daemon this sweep misses.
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
        // The UNC spelling of a network path, in both directions.
        assert!(is_installation_daemon(
            r"\\?\UNC\server\share\rgy\searchd.exe",
            r"\\server\share\rgy"
        ));
        // A trailing separator on the directory names the same directory.
        assert!(is_installation_daemon(
            r"C:\Program Files\rgy\avx2\searchd.exe",
            r"C:\Program Files\rgy\"
        ));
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

        // The inline spelling is a root too.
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
            // Windows keeps its local app data, and falls back to the
            // profile when that is unset.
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
        // The XDG variable wins when it is set.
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
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rgy-autostart-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a temporary directory");
        dir
    }

    /// A file the platform would run.
    ///
    /// On unix the bit is the answer, and a file without it is not a
    /// daemon however much it looks like one.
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

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "std")]
    #[test]
    fn the_daemon_on_the_path_is_found() {
        let dir = temp_dir("find-path");
        let daemon = dir.join(DAEMON_NAME);
        std::fs::write(&daemon, b"not really a daemon").expect("the file is there");
        make_runnable(&daemon);

        let path = std::env::join_paths([&dir]).expect("the PATH is one entry");
        let found = find_daemon_in(None, Some(path.as_os_str())).expect("the daemon is found");
        assert_eq!(found.file_name(), Some(DAEMON_NAME.as_ref()));

        let _ = std::fs::remove_dir_all(&dir);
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

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "std")]
    #[test]
    fn a_daemon_that_is_nowhere_says_where_it_looked() {
        let dir = temp_dir("find-nothing");
        let err = find_daemon_in(Some(&dir), None).unwrap_err();
        assert!(err.contains("next to this tool"), "{err}");
        assert!(err.contains("none on the PATH"), "{err}");
        assert!(err.contains("--binary"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
