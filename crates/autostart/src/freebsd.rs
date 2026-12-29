// SPDX-License-Identifier: AGPL-3.0-only

//! FreeBSD autostart: root `rc.d` service via `daemon(8)`, or XDG desktop entry for non-root.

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

/// Running process `(pid, exe)` pairs via `ps` (FreeBSD has no `/proc`).
pub fn images() -> Vec<(u32, String)> {
    crate::ps_images()
}

pub const STOP_PATIENCE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    RcD,
    Xdg,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::RcD => "rc.d service",
            Backend::Xdg => "desktop session entry",
        }
    }

    pub fn manager(self) -> &'static str {
        match self {
            Backend::RcD => "rc.d",
            Backend::Xdg => "no service manager this tool writes for",
        }
    }

    pub fn mechanism(self) -> Mechanism {
        match self {
            Backend::RcD => Mechanism::RcDService,
            Backend::Xdg => Mechanism::DesktopAutostart,
        }
    }

    pub fn needs_root(self) -> bool {
        matches!(self, Backend::RcD)
    }

    pub fn supervises(self) -> bool {
        matches!(self, Backend::RcD)
    }
}

#[derive(Debug, Clone, Default)]
pub struct State {
    pub file: bool,
    pub enabled: Option<String>,
    pub active: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Installed {
    pub mechanism: Mechanism,
    pub path: PathBuf,
    pub command: String,
    pub armed: bool,
    pub notes: Vec<String>,
}

/// Sanitizes `name` for `rc.subr` variables (ASCII alphanumeric/`_`, no leading digit).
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

#[derive(Debug, Clone)]
pub struct FreeBsd {
    pub detected: Backend,
    pub backend: Backend,
    pub root: PathBuf,
    pub config_home: PathBuf,
    pub uid: u32,
    pub user: String,
    pub paths: Option<crate::EntryPaths>,
}

impl FreeBsd {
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

    pub fn runs_commands(&self) -> bool {
        self.root == Path::new("/")
    }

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

    /// Written by `daemon -P`.
    fn pidfile(&self, name: &str) -> PathBuf {
        self.root
            .join("var/run")
            .join(format!("{}.pid", service_name(name)))
    }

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

    pub fn present(&self, name: &str) -> Option<Backend> {
        [self.detected, self.backend, Backend::Xdg]
            .into_iter()
            .find(|backend| self.entry_path_for(*backend, name).exists())
    }

    pub fn form(&self, name: &str) -> Backend {
        self.present(name).unwrap_or(self.backend)
    }

    pub fn installed(&self, name: &str) -> bool {
        self.present(name).is_some()
    }

    pub fn installed_path(&self, name: &str) -> PathBuf {
        self.entry_path_for(self.form(name), name)
    }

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
                .find_map(|line| line.strip_prefix("Exec="))
                .map(|command| command.trim().to_string()),
        }
    }

    pub fn status(&self, name: &str) -> State {
        let backend = self.form(name);
        State {
            file: self.entry_path_for(backend, name).exists(),
            enabled: self.enabled_of(backend, name),
            active: self.active_of(backend, name),
        }
    }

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
            // `service <name> status` exits 0 iff pidfile process is alive.
            Backend::RcD if self.runs_commands() => Some(yes_no(crate::exit_ok(
                "service",
                &[&service_name(name), "status"],
            ))),
            _ => None,
        }
    }

    /// Appends `--log <cache>/rgy/<name>.log` when no `--log` is given.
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
                        // `service start` fails when already running; check status before reporting error.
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

    pub fn remove(&self, name: &str) -> Result<bool, String> {
        let backend = self.form(name);
        let present = self.installed(name);
        let mut failures: Vec<String> = Vec::new();

        if present && backend.supervises() && self.runs_commands() {
            let service = service_name(name);
            if let Err(reason) = self.stop(name) {
                // `service stop` fails when already stopped; only report failure if still running.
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

    fn temp_dir(tag: &str) -> crate::Temp {
        let dir = std::env::temp_dir().join(format!(
            "rgy-freebsd-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a temporary directory");
        crate::Temp(dir)
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn the_service_name_is_what_rc_subr_can_read() {
        assert_eq!(service_name("rgy-searchd"), "rgy_searchd");
        assert_eq!(service_name("rgy-retrieve"), "rgy_retrieve");
        assert_eq!(service_name("rgy_searchd"), "rgy_searchd");
        assert_eq!(service_name("a.b c"), "a_b_c");
        assert_eq!(service_name("2fast"), "_2fast");
        assert_eq!(service_name(""), "_");
    }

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
        let home = root.join("home").join("u");
        assert!(
            text.contains(&format!("export HOME='{}'", home.display())),
            "{text}"
        );
        assert!(text.contains(r#"command="/usr/sbin/daemon""#), "{text}");
        assert!(text.contains("-f -r -R 5 -u u -P "), "{text}");
        assert!(text.contains("start_precmd="), "{text}");
        assert!(text.contains("start_precmd="), "{text}");
        assert!(text.contains("run_rc_command"), "{text}");
        let log = root.join("cache").join("rgy").join("rgy-searchd.log");
        assert!(text.contains(&log.display().to_string()), "{text}");

        let spaced = machine.render(
            "rgy-searchd",
            &PathBuf::from("/opt/rgy tools/searchd"),
            &args(&["--root", "/home/Ana Maria"]),
        );
        assert!(
            spaced.contains("'/opt/rgy tools/searchd'") && spaced.contains("'/home/Ana Maria'"),
            "{spaced}"
        );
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

        let as_user = FreeBsd::at(root.clone(), config, 1000, "u");
        assert_eq!(as_user.backend, Backend::Xdg);
        assert_eq!(as_user.present("rgy-searchd"), Some(Backend::RcD));
        assert!(as_user.installed("rgy-searchd"));
    }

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
