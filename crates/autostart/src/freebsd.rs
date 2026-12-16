// SPDX-License-Identifier: Apache-2.0

//! The FreeBSD side: an rc.d service, or the desktop session's entry.
//!
//! FreeBSD's init is rc.d, and rc.d has no user manager: a service is a
//! script in `/usr/local/etc/rc.d` that root's `service(8)` runs. So the
//! form is chosen the same way it is on Linux — from what this process can
//! write:
//!
//!   1. **rc.d** — `/usr/local/etc/rc.d/<service>`, armed with `service
//!      <service> enable` and started with `service <service> start`. The
//!      script runs the daemon under `daemon(8)`, which is what gives it a
//!      restart policy (`-r -R 5`), drops it to the user (`-u`), sends its
//!      words to a file (`-o`) and writes the pid `rc.subr` reads (`-P`).
//!   2. **the desktop session** — `~/.config/autostart/<name>.desktop`, for
//!      a machine where this process is not root: nothing is elevated, and
//!      the note says what the service would take.
//!
//! Everything here was measured on FreeBSD 15.1, and three of the
//! measurements are the reason the shape is what it is:
//!
//!   * **A dashed name does not work.** `rc.subr` builds its variables from
//!     the service's name, and `rgy-searchd` becomes `-dash_program`: the
//!     start fails with `cannot run -dash_program`. The service is named
//!     with underscores (`rgy_searchd`) and the record keeps the logical
//!     name.
//!   * **`command_user` does not drop the user.** The program ran as uid 0
//!     with `command_user="u"` set. `daemon -u <user>` does drop it (uid
//!     1002 measured), so the script asks `daemon` to do it.
//!   * **`command_args` is read with an eval**, so a single-quoted word
//!     survives: `'/home/u/my docs'` arrives as one argument.
//!
//! The account rules are the crate's own ([`crate::entry_paths`]): an
//! install run with root's rights names the account it runs the daemon as,
//! and the script prepares that account's directory and diagnostics file
//! as that account (`start_precmd`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::linux::{
    config_home, ensure_dir, make_executable, remove_any, write_if_changed, yes_no,
};
use crate::plan::Mechanism;
use crate::render::{rc_script, xdg_desktop};

/// The images of the running processes, with their ids.
///
/// FreeBSD has no `/proc` to read, so the platform's own `ps` names them —
/// the command line, whose first word is the image the process was started
/// with. An image that is not an absolute path is skipped rather than
/// guessed at.
pub fn images() -> Vec<(u32, String)> {
    crate::ps_images()
}

/// How long a stop waits for the service to be inactive.
pub const STOP_PATIENCE: Duration = Duration::from_secs(30);

/// Which form this machine gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// An rc.d service in `/usr/local/etc/rc.d`, armed with `service`.
    RcD,
    /// The desktop session's own autostart entry.
    Xdg,
}

impl Backend {
    /// The form, in the user's words.
    pub fn name(self) -> &'static str {
        match self {
            Backend::RcD => "rc.d service",
            Backend::Xdg => "desktop session entry",
        }
    }

    /// The manager itself, without the form.
    pub fn manager(self) -> &'static str {
        match self {
            Backend::RcD => "rc.d",
            Backend::Xdg => "no service manager this tool writes for",
        }
    }

    /// The mechanism this form is, in the tool's own vocabulary.
    pub fn mechanism(self) -> Mechanism {
        match self {
            Backend::RcD => Mechanism::RcDService,
            Backend::Xdg => Mechanism::DesktopAutostart,
        }
    }

    /// Whether writing this form needs root.
    pub fn needs_root(self) -> bool {
        matches!(self, Backend::RcD)
    }

    /// Whether a manager is watching the entry afterwards.
    pub fn supervises(self) -> bool {
        matches!(self, Backend::RcD)
    }
}

/// The state of the entry for this user.
#[derive(Debug, Clone, Default)]
pub struct State {
    /// The file is there.
    pub file: bool,
    /// What the manager says about "enabled", when it says anything.
    pub enabled: Option<String>,
    /// What the manager says about "active", when it says anything.
    pub active: Option<String>,
}

/// What an install did.
#[derive(Debug, Clone)]
pub struct Installed {
    /// The form that was written.
    pub mechanism: Mechanism,
    /// The file that carries it.
    pub path: PathBuf,
    /// The command line the entry registers.
    pub command: String,
    /// Whether the manager is now watching it.
    pub armed: bool,
    /// What the install has to say about the machine it found.
    pub notes: Vec<String>,
}

/// The service name rc.d gets for an entry's name.
///
/// `rc.subr` builds its variables from the name, and anything that is not
/// a letter, a digit or an underscore breaks it: measured, `rgy-dash`
/// became `-dash_program` and the start failed. The record keeps the
/// logical name; this is the spelling rc.d can read.
pub fn service_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 1);
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.starts_with(|ch: char| ch.is_ascii_digit()) {
        out.insert(0, '_');
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

/// The machine, as this process sees it.
#[derive(Debug, Clone)]
pub struct FreeBsd {
    /// What the machine runs: always rc.d here.
    pub detected: Backend,
    /// What this process can write.
    pub backend: Backend,
    /// The filesystem root: `/` on a running machine, a temporary
    /// directory in a test.
    pub root: PathBuf,
    /// The user's config home: `~/.config`, or `XDG_CONFIG_HOME`.
    pub config_home: PathBuf,
    /// The effective user id of this process.
    pub uid: u32,
    /// The user the daemon runs as: the human behind `sudo`.
    pub user: String,
    /// The paths the entry names: the daemon user's own tree and cache.
    pub paths: Option<crate::EntryPaths>,
}

impl FreeBsd {
    /// The machine this process is running on, right now.
    pub fn detect() -> FreeBsd {
        let uid = crate::effective_uid();
        let user = crate::daemon_user();
        FreeBsd {
            detected: Backend::RcD,
            backend: if uid == 0 { Backend::RcD } else { Backend::Xdg },
            root: PathBuf::from("/"),
            config_home: config_home(),
            uid,
            paths: crate::entry_paths(&user).ok(),
            user,
        }
    }

    /// The machine a test describes.
    pub fn at(root: PathBuf, config_home: PathBuf, uid: u32, user: &str) -> FreeBsd {
        FreeBsd {
            detected: Backend::RcD,
            backend: if uid == 0 { Backend::RcD } else { Backend::Xdg },
            paths: Some(crate::EntryPaths {
                root: root.join("home").join(user),
                cache: Some(root.join("cache")),
                mine: true,
            }),
            root,
            config_home,
            uid,
            user: user.to_string(),
        }
    }

    /// Whether this is the machine the process is standing on.
    pub fn runs_commands(&self) -> bool {
        self.root == Path::new("/")
    }

    /// The entry's file name in the chosen form.
    pub fn entry_name(&self, name: &str) -> String {
        self.entry_name_for(self.backend, name)
    }

    fn entry_name_for(&self, backend: Backend, name: &str) -> String {
        match backend {
            Backend::RcD => service_name(name),
            Backend::Xdg => {
                if name.ends_with(".desktop") {
                    name.to_string()
                } else {
                    format!("{name}.desktop")
                }
            }
        }
    }

    /// The entry's path in the chosen form.
    pub fn entry_path(&self, name: &str) -> PathBuf {
        self.entry_path_for(self.backend, name)
    }

    fn entry_path_for(&self, backend: Backend, name: &str) -> PathBuf {
        match backend {
            Backend::RcD => self
                .root
                .join("usr/local/etc/rc.d")
                .join(service_name(name)),
            Backend::Xdg => self
                .config_home
                .join("autostart")
                .join(self.entry_name_for(Backend::Xdg, name)),
        }
    }

    /// The pid file rc.subr reads: the supervisor's, written by `daemon -P`.
    fn pidfile(&self, name: &str) -> PathBuf {
        self.root
            .join("var/run")
            .join(format!("{}.pid", service_name(name)))
    }

    /// The text of the entry, in the chosen form.
    pub fn render(&self, name: &str, binary: &Path, args: &[String]) -> String {
        self.render_for(self.backend, name, binary, args)
    }

    fn render_for(&self, backend: Backend, name: &str, binary: &Path, args: &[String]) -> String {
        let log = args
            .windows(2)
            .find(|pair| pair[0] == "--log")
            .map(|pair| pair[1].as_str())
            .or_else(|| args.iter().find_map(|arg| arg.strip_prefix("--log=")));
        let home = self
            .paths
            .as_ref()
            .map(|paths| paths.root.display().to_string());
        let home = home.as_deref();
        match backend {
            Backend::RcD => rc_script(
                binary,
                args,
                &service_name(name),
                &self.user,
                log,
                home,
                &self.pidfile(name).display().to_string(),
            ),
            Backend::Xdg => xdg_desktop(binary, args, name),
        }
    }

    /// The form the machine actually has for `name`, if it has one.
    pub fn present(&self, name: &str) -> Option<Backend> {
        [self.detected, self.backend, Backend::Xdg]
            .into_iter()
            .find(|backend| self.entry_path_for(*backend, name).exists())
    }

    /// The form the reading side works on.
    pub fn form(&self, name: &str) -> Backend {
        self.present(name).unwrap_or(self.backend)
    }

    /// Whether the entry is on disk.
    pub fn installed(&self, name: &str) -> bool {
        self.present(name).is_some()
    }

    /// The path the reading side reports.
    pub fn installed_path(&self, name: &str) -> PathBuf {
        self.entry_path_for(self.form(name), name)
    }

    /// The command line the entry registers, read back from the file.
    pub fn registered_command(&self, name: &str) -> Option<String> {
        let backend = self.form(name);
        let text = std::fs::read_to_string(self.entry_path_for(backend, name)).ok()?;
        match backend {
            Backend::RcD => text
                .lines()
                .find_map(|line| line.strip_prefix("# rgy-command: "))
                .map(|line| line.trim().to_string()),
            Backend::Xdg => text
                .lines()
                .find(|line| line.starts_with("Exec="))
                .map(|line| line.trim_start_matches("Exec=").trim().to_string()),
        }
    }

    /// What the manager says about the entry, now.
    pub fn status(&self, name: &str) -> State {
        let backend = self.form(name);
        State {
            file: self.entry_path_for(backend, name).exists(),
            enabled: self.enabled_of(backend, name),
            active: self.active_of(backend, name),
        }
    }

    /// The word the manager uses for "start it, and start it again at boot".
    pub fn arm_command(&self, name: &str) -> String {
        match self.form(name) {
            Backend::RcD => {
                let service = service_name(name);
                format!("service {service} enable && service {service} start")
            }
            Backend::Xdg => format!("log in to a desktop session, which starts {name}"),
        }
    }

    fn enabled_of(&self, backend: Backend, name: &str) -> Option<String> {
        match backend {
            Backend::RcD if self.runs_commands() => {
                let answer =
                    crate::run_capture("sysrc", &["-n", &format!("{}_enable", service_name(name))])
                        .ok()?;
                Some(if answer.trim() == "YES" { "yes" } else { "no" }.to_string())
            }
            _ => None,
        }
    }

    fn active_of(&self, backend: Backend, name: &str) -> Option<String> {
        match backend {
            // `service <name> status` answers with its exit status: 0 when
            // the pid in the pidfile is alive, 1 when it is not.
            Backend::RcD if self.runs_commands() => Some(yes_no(crate::exit_ok(
                "service",
                &[&service_name(name), "status"],
            ))),
            _ => None,
        }
    }

    /// The arguments the entry registers: the caller's, plus the
    /// diagnostics file. rc.d keeps no journal, and neither does a desktop
    /// session.
    fn entry_args(&self, name: &str, args: &[String]) -> Vec<String> {
        if args
            .iter()
            .any(|arg| arg == "--log" || arg.starts_with("--log="))
        {
            return args.to_vec();
        }
        let Some(cache) = self.paths.as_ref().and_then(|paths| paths.cache.clone()) else {
            return args.to_vec();
        };
        let mut out = args.to_vec();
        out.push("--log".to_string());
        out.push(
            cache
                .join("rgy")
                .join(format!("{name}.log"))
                .display()
                .to_string(),
        );
        out
    }

    /// Write the entry and ask the manager to watch it.
    pub fn install(&self, name: &str, binary: &Path, args: &[String]) -> Result<Installed, String> {
        let backend = self.backend;
        let path = self.entry_path_for(backend, name);
        let args = self.entry_args(name, args);
        let text = self.render_for(backend, name, binary, &args);

        if let Some(parent) = path.parent() {
            ensure_dir(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let changed = write_if_changed(&path, &text)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        if backend == Backend::RcD {
            make_executable(&path, crate::linux::Backend::SysV);
        }
        let mut notes = vec![if changed {
            format!("the {} was written", backend.name())
        } else {
            format!(
                "the {} was already there and says the same thing",
                backend.name()
            )
        }];

        if backend != self.detected {
            notes.push(format!(
                "this machine runs {}, whose service is root's to write and this process is not \
                 root: nothing was elevated, and the daemon starts with the desktop session \
                 instead. For the service: sudo rgy-autostart install",
                self.detected.manager()
            ));
        }
        if let Some(log) = args
            .windows(2)
            .find(|pair| pair[0] == "--log")
            .map(|pair| pair[1].clone())
        {
            notes.push(format!(
                "nothing here keeps a journal of what the daemon says, so the entry names the \
                 diagnostics file: {log}"
            ));
        }

        let armed = self.arm(backend, name, &mut notes);
        let command = self
            .registered_command(name)
            .unwrap_or_else(|| binary.display().to_string());

        Ok(Installed {
            mechanism: backend.mechanism(),
            path,
            command,
            armed,
            notes,
        })
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
        if !self.runs_commands() {
            return Err(format!(
                "{program} was not run: this is not the machine the entry belongs to"
            ));
        }
        crate::run_capture(program, args)
    }

    /// Ask the manager to watch the entry, and start it now.
    fn arm(&self, backend: Backend, name: &str, notes: &mut Vec<String>) -> bool {
        match backend {
            Backend::RcD => {
                let service = service_name(name);
                let mut ok = true;
                match self.run("service", &[&service, "enable"]) {
                    Ok(_) => notes.push(format!("armed with: service {service} enable")),
                    Err(reason) => {
                        notes.push(format!("the boot entry could not be made: {reason}"));
                        ok = false;
                    }
                }
                match self.run("service", &[&service, "start"]) {
                    Ok(_) => notes.push(format!("started with: service {service} start")),
                    Err(reason) => {
                        // `service <name> start` REFUSES a service that is
                        // already running, and a second install is exactly
                        // that: the entry is written again and the manager is
                        // asked to start what it already runs. So the
                        // question is asked of the manager instead of read
                        // off the refusal.
                        if crate::exit_ok("service", &[&service, "status"]) {
                            notes.push(format!("the service was already running: {service}"));
                        } else {
                            notes.push(format!("the service did not start: {reason}"));
                            ok = false;
                        }
                    }
                }
                ok
            }
            Backend::Xdg => {
                notes.push(
                    "the desktop session starts it at the next login; nothing supervises it after \
                     that, so a daemon that dies stays down until the next login. And a desktop \
                     entry's command line is not a shell, so what the daemon says before it opens \
                     its own diagnostics file is kept nowhere: the file is all there is"
                        .to_string(),
                );
                true
            }
        }
    }

    /// Start the entry now, without writing anything.
    pub fn start(&self, name: &str) -> Result<String, String> {
        let backend = self.form(name);
        if !backend.supervises() {
            return Err(
                "the desktop session's entry has nothing to start by hand: the session runs it \
                 at the next login"
                    .to_string(),
            );
        }
        let service = service_name(name);
        self.run("service", &[&service, "start"])
    }

    /// Stop the entry, and leave it registered.
    pub fn stop(&self, name: &str) -> Result<String, String> {
        let backend = self.form(name);
        if !backend.supervises() {
            return Err(
                "the desktop session's entry starts a process nothing supervises, so there is no \
                 stop here: quit the daemon from the launcher, or end the session"
                    .to_string(),
            );
        }
        let service = service_name(name);
        self.run("service", &[&service, "stop"])
    }

    /// Whether the entry is not running now, waiting up to `patience`.
    pub fn wait_until_inactive(&self, name: &str, patience: Duration) -> bool {
        let backend = self.form(name);
        if !backend.supervises() || !self.runs_commands() {
            return true;
        }
        let deadline = Instant::now() + patience;
        loop {
            match self.active_of(backend, name).as_deref() {
                Some("yes") => {}
                _ => return true,
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Take the entry out: stop it, disarm it, remove the file.
    pub fn remove(&self, name: &str) -> Result<bool, String> {
        let backend = self.form(name);
        let present = self.installed(name);
        let mut failures: Vec<String> = Vec::new();

        if present && backend.supervises() && self.runs_commands() {
            let service = service_name(name);
            if let Err(reason) = self.stop(name) {
                // `service <name> stop` REFUSES a service that is not
                // running, and a refusal to stop what is already stopped is
                // not a failure to remove it. The manager is asked whether
                // it is up, and only a service that really is still running
                // makes the removal a failure.
                if crate::exit_ok("service", &[&service, "status"]) {
                    failures.push(reason);
                }
            }
            if let Err(reason) = self.run("service", &[&service, "disable"]) {
                failures.push(reason);
            }
        }

        let path = self.entry_path_for(backend, name);
        let removed =
            remove_any(&path).map_err(|e| format!("cannot remove {}: {e}", path.display()))?;

        if !failures.is_empty() {
            return Err(format!(
                "the {} is still loaded: {}",
                backend.name(),
                failures.join("; ")
            ));
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rgy-freebsd-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a temporary directory");
        dir
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    /// The spelling rc.d can read: `rc.subr` builds its variables from the
    /// service's name, and a dash turned `rgy-dash` into `-dash_program`.
    #[test]
    fn the_service_name_is_what_rc_subr_can_read() {
        assert_eq!(service_name("rgy-searchd"), "rgy_searchd");
        assert_eq!(service_name("rgy-retrieve"), "rgy_retrieve");
        assert_eq!(service_name("rgy_searchd"), "rgy_searchd");
        assert_eq!(service_name("a.b c"), "a_b_c");
        assert_eq!(service_name("2fast"), "_2fast");
        assert_eq!(service_name(""), "_");
    }

    /// Where the file goes, per form.
    #[test]
    fn each_form_writes_where_its_manager_looks() {
        let root = temp_dir("paths");
        let user = FreeBsd::at(root.clone(), PathBuf::from("/home/u/.config"), 0, "u");
        assert_eq!(
            user.entry_path_for(Backend::RcD, "rgy-searchd"),
            root.join("usr/local/etc/rc.d/rgy_searchd")
        );
        assert_eq!(
            user.entry_path_for(Backend::Xdg, "rgy-searchd"),
            PathBuf::from("/home/u/.config/autostart/rgy-searchd.desktop")
        );
        assert_eq!(
            user.pidfile("rgy-searchd"),
            root.join("var/run/rgy_searchd.pid")
        );
    }

    /// The service needs root to be written; a process that is not root
    /// falls back to the desktop session, and says so.
    #[test]
    fn a_process_that_is_not_root_falls_back_to_the_desktop_session() {
        let root = temp_dir("fallback");
        let user = FreeBsd::at(root.clone(), root.join("config"), 1000, "u");
        assert_eq!(user.detected, Backend::RcD);
        assert_eq!(user.backend, Backend::Xdg);
        let installed = user
            .install(
                "rgy-searchd",
                &PathBuf::from("/opt/rgy/searchd"),
                &args(&["--root", "/home/u"]),
            )
            .expect("the desktop entry is written");
        assert_eq!(installed.mechanism, Mechanism::DesktopAutostart);
        assert!(
            installed
                .notes
                .iter()
                .any(|note| note.contains("sudo rgy-autostart install")),
            "{:?}",
            installed.notes
        );
        assert!(installed.armed, "{:?}", installed.notes);
    }

    /// The rc.d script names the account, the diagnostics file and the
    /// supervisor's pid file, and the entry names the file the daemon opens.
    #[test]
    fn the_service_names_the_account_the_log_and_the_pidfile() {
        let root = temp_dir("service");
        let machine = FreeBsd::at(root.clone(), root.join("config"), 0, "u");
        let installed = machine
            .install(
                "rgy-searchd",
                &PathBuf::from("/opt/rgy/searchd"),
                &args(&["--root", "/home/u"]),
            )
            .expect("the service is written");
        let text = std::fs::read_to_string(&installed.path).expect("the script is there");

        assert!(text.contains("# PROVIDE: rgy_searchd"), "{text}");
        assert!(text.contains(r#"rcvar="rgy_searchd_enable""#), "{text}");
        // The paths are the tree's own, so they are built the way the entry
        // builds them and the test says the same thing on every platform.
        let home = root.join("home").join("u");
        assert!(
            text.contains(&format!("export HOME='{}'", home.display())),
            "{text}"
        );
        assert!(text.contains(r#"command="/usr/sbin/daemon""#), "{text}");
        // The common line is plain: only a word that needs quoting gets it.
        assert!(text.contains("-f -r -R 5 -u u -P "), "{text}");
        assert!(text.contains("start_precmd="), "{text}");
        assert!(text.contains("start_precmd="), "{text}");
        assert!(text.contains("run_rc_command"), "{text}");
        let log = root.join("cache").join("rgy").join("rgy-searchd.log");
        assert!(text.contains(&log.display().to_string()), "{text}");

        // And a path with a space in it is ONE word: the list is read with
        // an eval, and a bare path would arrive as two arguments.
        let spaced = machine.render(
            "rgy-searchd",
            &PathBuf::from("/opt/rgy tools/searchd"),
            &args(&["--root", "/home/Ana Maria"]),
        );
        assert!(
            spaced.contains("'/opt/rgy tools/searchd'") && spaced.contains("'/home/Ana Maria'"),
            "{spaced}"
        );
        // The command line is in the file twice: once for rc.subr, and once
        // in the canonical form this tool reads back.
        let command = machine
            .registered_command("rgy-searchd")
            .expect("the command is there");
        assert_eq!(
            crate::root_of(&command),
            Some("/home/u".to_string()),
            "{command}"
        );
        assert!(command.contains("--log"), "{command}");
    }

    /// Installing twice leaves one script with the same text.
    #[test]
    fn install_twice_leaves_one_service_and_the_same_text() {
        let root = temp_dir("twice");
        let machine = FreeBsd::at(root.clone(), root.join("config"), 0, "u");
        let binary = PathBuf::from("/opt/rgy/searchd");
        let first = machine
            .install("rgy-searchd", &binary, &args(&["--root", "/home/u"]))
            .expect("the service is written");
        let text = std::fs::read_to_string(&first.path).unwrap();
        let second = machine
            .install("rgy-searchd", &binary, &args(&["--root", "/home/u"]))
            .expect("the service is written again");
        assert_eq!(std::fs::read_to_string(&second.path).unwrap(), text);
        assert!(
            second
                .notes
                .iter()
                .any(|note| note.contains("already there")),
            "{:?}",
            second.notes
        );
    }

    /// A tree that was described and not stood on runs no command.
    #[test]
    fn a_described_tree_runs_no_command() {
        let root = temp_dir("described");
        let machine = FreeBsd::at(root.clone(), root.join("config"), 0, "u");
        let installed = machine
            .install(
                "rgy-searchd",
                &PathBuf::from("/opt/rgy/searchd"),
                &args(&["--root", "/home/u"]),
            )
            .expect("the service is written");
        assert!(!installed.armed);
        assert!(
            installed
                .notes
                .iter()
                .any(|note| note.contains("was not run")),
            "{:?}",
            installed.notes
        );
    }

    /// The reading side finds what the writing side left, even when the two
    /// were run as different users.
    #[test]
    fn the_reading_side_finds_a_service_installed_by_root() {
        let root = temp_dir("asymmetry");
        let config = root.join("config");
        let as_root = FreeBsd::at(root.clone(), config.clone(), 0, "u");
        as_root
            .install(
                "rgy-searchd",
                &PathBuf::from("/opt/rgy/searchd"),
                &args(&["--root", "/home/u"]),
            )
            .expect("the service is written");
        assert!(root.join("usr/local/etc/rc.d/rgy_searchd").is_file());

        let as_user = FreeBsd::at(root, config, 1000, "u");
        assert_eq!(as_user.backend, Backend::Xdg);
        assert_eq!(as_user.present("rgy-searchd"), Some(Backend::RcD));
        assert!(as_user.installed("rgy-searchd"));
    }

    /// A stop on a form nothing supervises is a sentence, not a silent
    /// success that claims a process was stopped.
    #[test]
    fn a_session_entry_has_no_stop() {
        let root = temp_dir("xdg-stop");
        let user = FreeBsd::at(root.clone(), root.join("config"), 1000, "u");
        assert_eq!(user.form("rgy-searchd"), Backend::Xdg);
        assert!(user.stop("rgy-searchd").is_err());
        assert!(user.start("rgy-searchd").is_err());
        assert!(user.wait_until_inactive("rgy-searchd", Duration::from_millis(10)));
    }
}
