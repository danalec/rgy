// SPDX-License-Identifier: AGPL-3.0-only

//! Linux autostart backend selection and lifecycle management.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::plan::Mechanism;
use crate::render::{
    dinit_service, openrc_script, runit_run, systemd_socket, systemd_unit, sysv_script, xdg_desktop,
};

/// Return `(pid, exe_path)` pairs from `/proc/<pid>/exe`, skipping unreadable entries.
pub fn images() -> Vec<(u32, String)> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return found;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if let Ok(image) = std::fs::read_link(entry.path().join("exe")) {
            found.push((pid, image.to_string_lossy().to_string()));
        }
    }
    found
}

/// Return `XDG_CONFIG_HOME` if absolute, otherwise `$HOME/.config`.
pub fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| crate::home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
}

/// Ensure a systemd socket unit name ends with `.socket`.
pub fn socket_unit_name(name: &str) -> String {
    let base = name
        .strip_suffix(".service")
        .or_else(|| name.strip_suffix(".socket"))
        .unwrap_or(name);
    format!("{base}.socket")
}

/// Ensure a systemd unit name ends with `.service`.
pub fn unit_name(name: &str) -> String {
    if name.ends_with(".service") {
        name.to_string()
    } else {
        format!("{name}.service")
    }
}

/// Service manager backend detected from the filesystem (not `PATH`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Systemd,
    DinitUser,
    OpenRc,
    /// A supervise directory in `/etc/sv`, enabled by the link in `/var/service`.
    Runit,
    /// An LSB script in `/etc/init.d`, armed with `update-rc.d` or `chkconfig`.
    SysV,
    Xdg,
}

impl Backend {
    /// The form, in the user's words.
    pub fn name(self) -> &'static str {
        match self {
            Backend::Systemd => "systemd user unit",
            Backend::DinitUser => "dinit user service",
            Backend::OpenRc => "OpenRC service",
            Backend::Runit => "runit service",
            Backend::SysV => "SysV init script",
            Backend::Xdg => "desktop session entry",
        }
    }

    /// The manager itself, without the form: what the machine runs.
    pub fn manager(self) -> &'static str {
        match self {
            Backend::Systemd => "systemd",
            Backend::DinitUser => "dinit",
            Backend::OpenRc => "OpenRC",
            Backend::Runit => "runit",
            Backend::SysV => "SysV init",
            Backend::Xdg => "no service manager this tool writes for",
        }
    }

    /// The mechanism this form is, in the tool's own vocabulary.
    pub fn mechanism(self) -> Mechanism {
        match self {
            Backend::Systemd => Mechanism::SystemdUserUnit,
            Backend::DinitUser => Mechanism::DinitUserService,
            Backend::OpenRc => Mechanism::OpenRcService,
            Backend::Runit => Mechanism::RunitService,
            Backend::SysV => Mechanism::SysVService,
            Backend::Xdg => Mechanism::DesktopAutostart,
        }
    }

    /// Whether writing this backend's files requires root (`/etc`).
    pub fn needs_root(self) -> bool {
        !matches!(self, Backend::Systemd | Backend::DinitUser | Backend::Xdg)
    }

    /// Whether a service manager supervises the process after login.
    pub fn supervises(self) -> bool {
        !matches!(self, Backend::Xdg)
    }
}

/// Available SysV enablement tools (field so tests control detection).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tools {
    pub update_rc_d: bool,
    pub chkconfig: bool,
}

impl Tools {
    /// Probe `/usr/sbin` and `/sbin` directly (not always on a user's `PATH`).
    pub fn probe(root: &Path) -> Tools {
        Tools {
            update_rc_d: exists_in_any(root, &["usr/sbin/update-rc.d", "sbin/update-rc.d"]),
            chkconfig: exists_in_any(root, &["usr/sbin/chkconfig", "sbin/chkconfig"]),
        }
    }
}

fn exists_in_any(root: &Path, candidates: &[&str]) -> bool {
    candidates.iter().any(|path| root.join(path).is_file())
}

/// The state of the entry for this user.
#[derive(Debug, Clone, Default)]
pub struct State {
    pub file: bool,
    pub enabled: Option<String>,
    pub active: Option<String>,
}

/// What an install did.
#[derive(Debug, Clone)]
pub struct Installed {
    pub mechanism: Mechanism,
    pub path: PathBuf,
    pub command: String,
    pub armed: bool,
    pub notes: Vec<String>,
}

/// How long a stop waits for the entry to be inactive.
pub const STOP_PATIENCE: Duration = Duration::from_secs(30);

/// The machine, as this process sees it.
#[derive(Debug, Clone)]
pub struct Linux {
    /// The form the machine would get: one of the five, or the desktop session's entry for a manager this tool writes no service form for.
    pub detected: Backend,
    /// The manager the machine runs, in the user's words: `systemd`, `OpenRC`, `runit`, `SysV init`, `dinit`, `s6`, or "no service
    pub manager: &'static str,
    /// What this process can write: [`Self::detected`], or the desktop session's entry when the machine's form needs root and this
    pub backend: Backend,
    /// The filesystem root: `/` on a running machine, a temporary directory in a test.
    pub root: PathBuf,
    pub config_home: PathBuf,
    pub uid: u32,
    pub user: String,
    pub tools: Tools,
    pub paths: Option<crate::EntryPaths>,
}

impl Linux {
    /// The machine this process is running on, right now.
    pub fn detect() -> Linux {
        let root = PathBuf::from("/");
        let found = detect(&root);
        let detected = found.form;
        let uid = crate::effective_uid();
        Linux {
            detected,
            manager: found.manager,
            backend: choose(detected, uid),
            root,
            config_home: config_home(),
            uid,
            user: crate::daemon_user(),
            tools: Tools::probe(Path::new("/")),
            paths: crate::entry_paths(&crate::daemon_user()).ok(),
        }
    }

    /// The machine a test describes: a tree, a user id and a set of tools.
    pub fn at(root: PathBuf, config_home: PathBuf, uid: u32, user: &str, tools: Tools) -> Linux {
        let found = detect(&root);
        let detected = found.form;
        Linux {
            detected,
            manager: found.manager,
            backend: choose(detected, uid),
            paths: Some(crate::EntryPaths {
                root: root.join("home").join(user),
                cache: Some(root.join("cache")),
                mine: true,
            }),
            root,
            config_home,
            uid,
            user: user.to_string(),
            tools,
        }
    }

    /// True only when operating on the real `/` (test trees never exec manager commands).
    pub fn runs_commands(&self) -> bool {
        self.root == Path::new("/")
    }

    /// The entry's file name in the chosen form.
    pub fn entry_name(&self, name: &str) -> String {
        entry_name_for(self.backend, name)
    }

    /// The entry's path in the chosen form.
    pub fn entry_path(&self, name: &str) -> PathBuf {
        self.entry_path_for(self.backend, name)
    }

    fn entry_path_for(&self, backend: Backend, name: &str) -> PathBuf {
        match backend {
            Backend::Systemd => self
                .config_home
                .join("systemd")
                .join("user")
                .join(unit_name(name)),
            Backend::DinitUser => self.config_home.join("dinit.d").join(name),
            Backend::OpenRc | Backend::SysV => self.root.join("etc").join("init.d").join(name),
            Backend::Runit => self.root.join("etc").join("sv").join(name).join("run"),
            Backend::Xdg => self
                .config_home
                .join("autostart")
                .join(format!("{name}.desktop")),
        }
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
        // Export target user's HOME so root-run supervisors don't write under `/root`.
        let home = self
            .paths
            .as_ref()
            .map(|paths| paths.root.display().to_string());
        let home = home.as_deref();
        match backend {
            Backend::Systemd => systemd_unit(binary, args, &unit_name(name)),
            Backend::DinitUser => dinit_service(binary, args, name, log),
            Backend::OpenRc => openrc_script(binary, args, name, &self.user, log, home),
            Backend::Runit => runit_run(binary, args, name, &self.user, log, home),
            Backend::SysV => sysv_script(binary, args, name, &self.user, log, home),
            Backend::Xdg => xdg_desktop(binary, args, name),
        }
    }

    /// Backend already present on disk for `name` (handles `sudo` install vs user read).
    pub fn present(&self, name: &str) -> Option<Backend> {
        [self.detected, self.backend, Backend::Xdg]
            .into_iter()
            .find(|backend| self.entry_path_for(*backend, name).exists())
    }

    /// On-disk backend for `name`, falling back to [`Self::backend`] if absent.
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

    /// Read the registered command line back from the on-disk entry.
    pub fn registered_command(&self, name: &str) -> Option<String> {
        let backend = self.form(name);
        let text = std::fs::read_to_string(self.entry_path_for(backend, name)).ok()?;
        match backend {
            Backend::Systemd => text
                .lines()
                .find_map(|line| line.trim_start().strip_prefix("ExecStart="))
                .map(|command| command.trim().to_string()),
            Backend::Xdg => text
                .lines()
                .find_map(|line| line.strip_prefix("Exec="))
                .map(|command| command.trim().to_string()),
            // dinit/OpenRC/runit/SysV scripts embed `# rgy-command:` as one canonical form for read-back.
            Backend::DinitUser | Backend::OpenRc | Backend::Runit | Backend::SysV => text
                .lines()
                .find_map(|line| line.strip_prefix("# rgy-command: "))
                .map(|line| line.trim().to_string()),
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

    /// The word the manager uses for "start it, and start it again at the next login".
    pub fn arm_command(&self, name: &str) -> String {
        match self.form(name) {
            Backend::Systemd => format!("systemctl --user enable --now {}", unit_name(name)),
            Backend::DinitUser => format!("dinitctl enable {name} && dinitctl start {name}"),
            Backend::OpenRc => format!("rc-update add {name} default && rc-service {name} start"),
            Backend::Runit => format!("ln -s /etc/sv/{name} /var/service/{name} && sv up {name}"),
            Backend::SysV if self.tools.update_rc_d => {
                format!("/etc/init.d/{name} start && update-rc.d {name} defaults")
            }
            Backend::SysV => format!("/etc/init.d/{name} start && chkconfig --add {name}"),
            Backend::Xdg => format!("log in to a desktop session, which starts {name}"),
        }
    }

    fn enabled_of(&self, backend: Backend, name: &str) -> Option<String> {
        match backend {
            Backend::Systemd => {
                if !self.runs_commands() {
                    return None;
                }
                non_empty(
                    &crate::run_capture("systemctl", &["--user", "is-enabled", &unit_name(name)])
                        .ok()?,
                )
            }
            Backend::DinitUser => Some(yes_no(
                self.config_home
                    .join("dinit.d")
                    .join("boot.d")
                    .join(name)
                    .exists(),
            )),
            // Read enablement symlinks directly to avoid requiring root.
            Backend::OpenRc => Some(yes_no(
                self.root.join("etc/runlevels/default").join(name).exists(),
            )),
            Backend::Runit => Some(yes_no(self.root.join("var/service").join(name).exists())),
            Backend::SysV => Some(yes_no(rc_links(&self.root, name))),
            Backend::Xdg => None,
        }
    }

    fn active_of(&self, backend: Backend, name: &str) -> Option<String> {
        if !self.runs_commands() {
            return None;
        }
        match backend {
            Backend::Systemd => non_empty(
                &crate::run_capture("systemctl", &["--user", "is-active", &unit_name(name)])
                    .ok()?,
            ),
            Backend::DinitUser => {
                let output = crate::run_capture("dinitctl", &["status", name]).ok()?;
                Some(if output.contains("STARTED") {
                    "active".to_string()
                } else {
                    "inactive".to_string()
                })
            }
            Backend::OpenRc => {
                let script = self.root.join("etc/init.d").join(name);
                Some(yes_no(crate::exit_ok(
                    &script.to_string_lossy(),
                    &["status"],
                )))
            }
            Backend::Runit => {
                let output = crate::run_capture("sv", &["status", name]).ok()?;
                Some(if output.starts_with("run:") {
                    "active".to_string()
                } else {
                    "inactive".to_string()
                })
            }
            Backend::SysV => {
                let script = self.root.join("etc/init.d").join(name);
                Some(yes_no(crate::exit_ok(
                    &script.to_string_lossy(),
                    &["status"],
                )))
            }
            Backend::Xdg => None,
        }
    }

    /// Append a default `--log` beside the socket for backends without a journal.
    fn entry_args(&self, name: &str, args: &[String]) -> Vec<String> {
        if self.backend == Backend::Systemd {
            return args.to_vec();
        }
        if args
            .iter()
            .any(|arg| arg == "--log" || arg.starts_with("--log="))
        {
            return args.to_vec();
        }
        // Use the target account's cache, not root's, when running under sudo.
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

        // Leave log/socket dir creation to the scripts/daemon so sudo never leaves it root-owned.

        if let Some(parent) = path.parent() {
            ensure_dir(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let changed = write_if_changed(&path, &text)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        make_executable(&path, backend);
        let mut notes = vec![if changed {
            format!("the {} was written", backend.name())
        } else {
            format!(
                "the {} was already there and says the same thing",
                backend.name()
            )
        }];

        if matches!(self.manager, "s6") {
            notes.push(format!(
                "this machine runs {}, which this tool writes no service form for: nothing was \
                 elevated, and the daemon starts with the desktop session instead",
                self.manager
            ));
        } else if backend != self.detected {
            notes.push(format!(
                "this machine runs {}, whose service is root's to write and this process is not \
                 root: nothing was elevated, and the daemon starts with the desktop session \
                 instead. For the service: sudo rgy-autostart install",
                self.detected.manager()
            ));
        }

        if backend != Backend::Systemd
            && let Some(log) = args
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

    /// Write an on-demand systemd socket + hibernating service (0 MB RAM at boot).
    /// Falls back to [`Self::install`] on non-systemd backends.
    pub fn install_on_demand(
        &self,
        name: &str,
        binary: &Path,
        args: &[String],
        idle_timeout: &str,
    ) -> Result<Installed, String> {
        let mut eff_args = args.to_vec();
        let has_idle = eff_args
            .iter()
            .any(|a| a == "--idle-timeout" || a.starts_with("--idle-timeout="));
        if !has_idle {
            eff_args.push("--idle-timeout".to_string());
            eff_args.push(idle_timeout.to_string());
        }
        if self.backend != Backend::Systemd {
            let mut installed = self.install(name, binary, &eff_args)?;
            installed.notes.push(format!(
                "on-demand socket activation is systemd-specific; registered with --idle-timeout {idle_timeout}"
            ));
            return Ok(installed);
        }
        let service_path = self.entry_path_for(Backend::Systemd, name);
        let socket_path = self
            .config_home
            .join("systemd")
            .join("user")
            .join(socket_unit_name(name));
        let listen_sock = eff_args
            .windows(2)
            .find(|p| p[0] == "--listen")
            .and_then(|p| p[1].strip_prefix("uds:"))
            .or_else(|| {
                eff_args
                    .iter()
                    .find_map(|a| a.strip_prefix("--listen=uds:"))
            })
            .ok_or("on-demand systemd socket requires --listen uds:<path>")?;

        let service_text = self.render_for(Backend::Systemd, name, binary, &eff_args);
        let socket_text = systemd_socket(listen_sock, &unit_name(name));
        if let Some(parent) = service_path.parent() {
            ensure_dir(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let svc_changed = write_if_changed(&service_path, &service_text)
            .map_err(|e| format!("cannot write {}: {e}", service_path.display()))?;
        let sock_changed = write_if_changed(&socket_path, &socket_text)
            .map_err(|e| format!("cannot write {}: {e}", socket_path.display()))?;

        let mut notes = vec![if svc_changed || sock_changed {
            format!(
                "the on-demand systemd socket ({}) and hibernating service (--idle-timeout {idle_timeout}) were written",
                socket_unit_name(name)
            )
        } else {
            "the on-demand systemd socket and service were already there and say the same thing"
                .to_string()
        }];
        let armed = if self.runs_commands() {
            let _ = self.run("systemctl", &["--user", "daemon-reload"]);
            let _ = self.run(
                "systemctl",
                &["--user", "disable", "--now", &unit_name(name)],
            );
            match self.run(
                "systemctl",
                &["--user", "enable", "--now", &socket_unit_name(name)],
            ) {
                Ok(_) => {
                    notes.push(format!(
                        "armed on-demand with: systemctl --user enable --now {} (0 MB RAM until first query)",
                        socket_unit_name(name)
                    ));
                    true
                }
                Err(reason) => {
                    notes.push(format!(
                        "the socket unit is written but could not be armed: {reason}"
                    ));
                    notes.push(format!(
                        "arm it by hand, as {}: systemctl --user enable --now {}",
                        self.user,
                        socket_unit_name(name)
                    ));
                    false
                }
            }
        } else {
            false
        };
        let command = self
            .registered_command(name)
            .unwrap_or_else(|| binary.display().to_string());
        Ok(Installed {
            mechanism: Backend::Systemd.mechanism(),
            path: socket_path,
            command,
            armed,
            notes,
        })
    }

    /// Install an XDG desktop autostart entry for the graphical `rgxy` launcher.
    ///
    /// Always uses `Backend::Xdg` (`$XDG_CONFIG_HOME/autostart/<name>.desktop`)
    /// rather than a headless `systemd --user` unit so Wayland/X11 session
    /// variables (`WAYLAND_DISPLAY`, `DISPLAY`, `DBUS_SESSION_BUS_ADDRESS`) are present.
    pub fn install_launcher(
        &self,
        name: &str,
        binary: &Path,
        args: &[String],
    ) -> Result<Installed, String> {
        let path = self.entry_path_for(Backend::Xdg, name);
        let text = crate::render::xdg_launcher_desktop(binary, args, name);
        if let Some(parent) = path.parent() {
            ensure_dir(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let changed = write_if_changed(&path, &text)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let mut notes = vec![if changed {
            "the desktop session entry for rgxy was written".to_string()
        } else {
            "the desktop session entry for rgxy was already there and says the same thing"
                .to_string()
        }];
        notes.push(
            "starts rgxy hidden in the tray at desktop login; run `rgxy` to launch it now"
                .to_string(),
        );
        Ok(Installed {
            mechanism: Mechanism::DesktopAutostart,
            path,
            command: self
                .registered_command(name)
                .unwrap_or_else(|| binary.display().to_string()),
            armed: true,
            notes,
        })
    }

    /// Run a service-manager command, refusing when [`Self::runs_commands`] is false.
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
            Backend::Systemd => {
                // If an on-demand `.socket` unit was previously installed, disarm and remove it
                // before enabling the resident `.service` so its `RemoveOnStop=yes` cannot fight
                // over or unlink `searchd.sock`.
                let sock_unit = socket_unit_name(name);
                let sock_file = self
                    .config_home
                    .join("systemd")
                    .join("user")
                    .join(&sock_unit);
                if sock_file.exists() {
                    if self.runs_commands() {
                        let _ = self.run("systemctl", &["--user", "disable", "--now", &sock_unit]);
                    }
                    let sock_wants = self
                        .config_home
                        .join("systemd")
                        .join("user")
                        .join("sockets.target.wants")
                        .join(&sock_unit);
                    let _ = remove_any(&sock_wants);
                    let _ = remove_any(&sock_file);
                }
                let _ = self.run("systemctl", &["--user", "daemon-reload"]);
                match self.run(
                    "systemctl",
                    &["--user", "enable", "--now", &unit_name(name)],
                ) {
                    Ok(_) => {
                        notes.push(format!(
                            "armed with: systemctl --user enable --now {}",
                            unit_name(name)
                        ));
                        true
                    }
                    Err(reason) => {
                        notes.push(format!(
                            "the entry is written but could not be armed: {reason}"
                        ));
                        if reason.contains("does not exist") {
                            // systemd only watches the XDG config home it started with.
                            notes.push(
                                "the user's systemd manager may not be looking at this directory: \
                                 it searches the config home it was started with"
                                    .to_string(),
                            );
                        }
                        notes.push(format!(
                            "arm it by hand, as {}: {}",
                            self.user,
                            self.arm_command(name)
                        ));
                        notes.push(format!(
                            "to have it run without a login: loginctl enable-linger {}",
                            self.user
                        ));
                        false
                    }
                }
            }
            Backend::DinitUser => {
                let mut ok = true;
                match self.run("dinitctl", &["enable", name]) {
                    Ok(_) => notes.push(format!("armed with: dinitctl enable {name}")),
                    Err(reason) => {
                        notes.push(format!(
                            "the dinit user service could not be enabled: {reason}"
                        ));
                        ok = false;
                    }
                }
                match self.run("dinitctl", &["start", name]) {
                    Ok(_) => notes.push(format!("started with: dinitctl start {name}")),
                    Err(reason) => {
                        notes.push(format!("the dinit user service did not start: {reason}"));
                        ok = false;
                    }
                }
                ok
            }
            Backend::OpenRc => {
                let mut ok = true;
                match self.run("rc-update", &["add", name, "default"]) {
                    Ok(_) => notes.push(format!("armed with: rc-update add {name} default")),
                    Err(reason) => {
                        notes.push(format!("the runlevel link could not be made: {reason}"));
                        ok = false;
                    }
                }
                match self.run("rc-service", &[name, "start"]) {
                    Ok(_) => notes.push(format!("started with: rc-service {name} start")),
                    Err(reason) => {
                        notes.push(format!("the service did not start: {reason}"));
                        ok = false;
                    }
                }
                ok
            }
            Backend::Runit => {
                let link = self.root.join("var/service").join(name);
                let target = self.root.join("etc/sv").join(name);
                if let Some(parent) = link.parent() {
                    let _ = ensure_dir(parent);
                }
                let linked = match make_link(&target, &link) {
                    Ok(true) => {
                        notes.push(format!(
                            "armed with: ln -s {} {}",
                            target.display(),
                            link.display()
                        ));
                        true
                    }
                    Ok(false) => {
                        notes.push("the runlevel link was already there".to_string());
                        true
                    }
                    Err(reason) => {
                        notes.push(format!("the runlevel link could not be made: {reason}"));
                        false
                    }
                };
                // `runsvdir` scans `/var/service` every ~5s and creates `supervise/`; wait before `sv up`.
                let supervise = target.join("supervise");
                let mut taken = !self.runs_commands();
                for _ in 0..40 {
                    if supervise.is_dir() {
                        taken = true;
                        break;
                    }
                    if !self.runs_commands() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
                if taken {
                    match self.run("sv", &["up", name]) {
                        Ok(_) => notes.push(format!("started with: sv up {name}")),
                        Err(reason) => {
                            notes.push(format!("the service was not started now: {reason}"))
                        }
                    }
                } else {
                    notes.push(
                        "runsvdir has not taken the link up yet: it scans the runlevel every few \
                         seconds, and the daemon starts with the next scan"
                            .to_string(),
                    );
                }
                linked && taken
            }
            Backend::SysV => {
                let mut ok = true;
                let script = self.entry_path_for(Backend::SysV, name);
                match self.run(&script.to_string_lossy(), &["start"]) {
                    Ok(_) => notes.push(format!("started with: {} start", script.display())),
                    Err(reason) => {
                        notes.push(format!("the script did not start the daemon: {reason}"));
                        ok = false;
                    }
                }
                if self.tools.update_rc_d {
                    match self.run("update-rc.d", &[name, "defaults"]) {
                        Ok(_) => notes.push(format!("armed with: update-rc.d {name} defaults")),
                        Err(reason) => {
                            notes.push(format!("the runlevel links could not be made: {reason}"));
                            ok = false;
                        }
                    }
                } else if self.tools.chkconfig {
                    match self
                        .run("chkconfig", &["--add", name])
                        .and_then(|_| self.run("chkconfig", &[name, "on"]))
                    {
                        Ok(_) => notes.push(format!("armed with: chkconfig --add {name}")),
                        Err(reason) => {
                            notes.push(format!("the runlevel links could not be made: {reason}"));
                            ok = false;
                        }
                    }
                } else {
                    notes.push(
                        "neither update-rc.d nor chkconfig is here, so the runlevel links were \
                         not made: the script starts the daemon, and nothing starts it at boot"
                            .to_string(),
                    );
                    ok = false;
                }
                ok
            }
            Backend::Xdg => {
                // Writing the `.desktop` file is the whole arming step (unsupervised).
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

    /// Start the entry now without altering enablement.
    pub fn start(&self, name: &str) -> Result<String, String> {
        let backend = self.form(name);
        if !self.runs_commands() {
            return Ok(format!(
                "nothing was run: {} is not this machine's",
                self.entry_path_for(backend, name).display()
            ));
        }
        match backend {
            Backend::Systemd => {
                crate::run_capture("systemctl", &["--user", "start", &unit_name(name)])
            }
            Backend::DinitUser => crate::run_capture("dinitctl", &["start", name]),
            Backend::OpenRc => crate::run_capture("rc-service", &[name, "start"]),
            Backend::Runit => crate::run_capture("sv", &["up", name]),
            Backend::SysV => {
                let script = self.entry_path_for(Backend::SysV, name);
                crate::run_capture(&script.to_string_lossy(), &["start"])
            }
            Backend::Xdg => Err(
                "the desktop session's entry has nothing to start by hand: the session runs it \
                 at the next login"
                    .to_string(),
            ),
        }
    }

    /// Stop the entry without disabling it (leaves login registration intact).
    pub fn stop(&self, name: &str) -> Result<String, String> {
        let backend = self.form(name);
        if !backend.supervises() {
            return Err(
                "the desktop session's entry starts a process nothing supervises, so there is no \
                 stop here: quit the daemon from the launcher, or end the session"
                    .to_string(),
            );
        }
        if !self.runs_commands() {
            return Ok(format!(
                "nothing was run: {} is not this machine's",
                self.entry_path_for(backend, name).display()
            ));
        }
        match backend {
            Backend::Systemd => {
                let _ =
                    crate::run_capture("systemctl", &["--user", "stop", &socket_unit_name(name)]);
                crate::run_capture("systemctl", &["--user", "stop", &unit_name(name)])
            }
            Backend::DinitUser => crate::run_capture("dinitctl", &["stop", name]),
            Backend::OpenRc => crate::run_capture("rc-service", &[name, "stop"]),
            Backend::Runit => crate::run_capture("sv", &["down", name]),
            Backend::SysV => {
                let script = self.entry_path_for(Backend::SysV, name);
                crate::run_capture(&script.to_string_lossy(), &["stop"])
            }
            Backend::Xdg => unreachable!("a form nothing supervises has no stop"),
        }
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
                Some("active") | Some("activating") | Some("yes") => {}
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

        if present
            && backend.supervises()
            && self.runs_commands()
            && let Err(reason) = self.stop(name)
        {
            failures.push(reason);
        }

        // The manager is asked only about an entry this tool can see: it
        // answers from the session's real paths and not from the
        // environment this process was given. Measured on Linux on
        // 2026-12-26: an uninstall that saw no unit file still disabled
        // the owner's units. The files the match below takes out are this
        // tool's own and come out as before.
        if self.runs_commands() {
            for (program, args) in disarm_commands_if(present, backend, name, &self.tools) {
                let argv: Vec<&str> = args.iter().map(String::as_str).collect();
                let _ = crate::run_capture(program, &argv);
            }
        }

        match backend {
            Backend::Systemd => {
                let sock_unit = socket_unit_name(name);
                let wants = self
                    .config_home
                    .join("systemd")
                    .join("user")
                    .join("default.target.wants")
                    .join(unit_name(name));
                let _ = remove_any(&wants);
                let sock_wants = self
                    .config_home
                    .join("systemd")
                    .join("user")
                    .join("sockets.target.wants")
                    .join(&sock_unit);
                let _ = remove_any(&sock_wants);
                let sock_file = self
                    .config_home
                    .join("systemd")
                    .join("user")
                    .join(&sock_unit);
                let _ = remove_any(&sock_file);
            }
            Backend::DinitUser => {
                let boot_link = self.config_home.join("dinit.d").join("boot.d").join(name);
                let _ = remove_any(&boot_link);
            }
            Backend::OpenRc => {
                let _ = remove_any(&self.root.join("etc/runlevels/default").join(name));
            }
            Backend::Runit => {
                let _ = remove_any(&self.root.join("var/service").join(name));
            }
            Backend::SysV => {
                // Match `S<NN><name>` / `K<NN><name>` regardless of distro sequence number.
                for path in runlevel_links(&self.root, name) {
                    let _ = remove_any(&path);
                }
            }
            Backend::Xdg => {}
        }

        if backend == Backend::Runit {
            let dir = self.root.join("etc/sv").join(name);
            let removed = remove_tree_patiently(&dir, Duration::from_secs(10))
                .map_err(|e| format!("cannot remove {}: {e}", dir.display()))?;
            return finish(failures, backend, removed);
        }
        let path = self.entry_path_for(backend, name);
        let removed =
            remove_any(&path).map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
        finish(failures, backend, removed)
    }
}

/// The manager commands a removal runs for an entry that is present, in
/// the order it runs them. The session's manager answers them from its own
/// real paths and not from the environment this process was given, so they
/// are asked only when the entry's file is there in this tool's view —
/// [`disarm_commands_if`] holds that rule. Measured on Linux on 2026-12-26:
/// an uninstall that saw no unit file still disabled the owner's units.
pub(crate) fn disarm_commands(
    backend: Backend,
    name: &str,
    tools: &Tools,
) -> Vec<(&'static str, Vec<String>)> {
    match backend {
        Backend::Systemd => vec![
            (
                "systemctl",
                vec![
                    "--user".to_string(),
                    "disable".to_string(),
                    "--now".to_string(),
                    socket_unit_name(name),
                ],
            ),
            (
                "systemctl",
                vec!["--user".to_string(), "disable".to_string(), unit_name(name)],
            ),
        ],
        Backend::DinitUser => vec![("dinitctl", vec!["disable".to_string(), name.to_string()])],
        Backend::OpenRc => vec![(
            "rc-update",
            vec!["del".to_string(), name.to_string(), "default".to_string()],
        )],
        Backend::SysV if tools.update_rc_d => vec![(
            "update-rc.d",
            vec!["-f".to_string(), name.to_string(), "remove".to_string()],
        )],
        Backend::SysV if tools.chkconfig => {
            vec![("chkconfig", vec!["--del".to_string(), name.to_string()])]
        }
        Backend::SysV | Backend::Runit | Backend::Xdg => Vec::new(),
    }
}

/// The commands of [`disarm_commands`], or none at all when the entry is
/// not there in this tool's view: an absent entry is disarmed with no
/// manager command, on every backend.
pub(crate) fn disarm_commands_if(
    present: bool,
    backend: Backend,
    name: &str,
    tools: &Tools,
) -> Vec<(&'static str, Vec<String>)> {
    if present {
        disarm_commands(backend, name, tools)
    } else {
        Vec::new()
    }
}

fn finish(failures: Vec<String>, backend: Backend, removed: bool) -> Result<bool, String> {
    if !failures.is_empty() {
        return Err(format!(
            "the {} is still loaded: {}",
            backend.name(),
            failures.join("; ")
        ));
    }
    Ok(removed)
}

/// Entry filename for `backend` (`.service`, bare name, or `.desktop`).
fn entry_name_for(backend: Backend, name: &str) -> String {
    match backend {
        Backend::Systemd => unit_name(name),
        Backend::DinitUser | Backend::OpenRc | Backend::Runit | Backend::SysV => name.to_string(),
        Backend::Xdg => {
            if name.ends_with(".desktop") {
                name.to_string()
            } else {
                format!("{name}.desktop")
            }
        }
    }
}

/// Detected service manager name and corresponding backend form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Detected {
    /// The form this machine gets: one of the five, or the desktop session's entry for a manager this tool writes no service form for.
    pub form: Backend,
    /// The manager, in the user's words. For dinit and s6 it is the manager's own name, because saying "no service manager" about a
    pub manager: &'static str,
}

/// Detect the init system from `root` (and `/proc/1/comm` when `root` is `/`).
pub fn detect(root: &Path) -> Detected {
    let pid1 = if root == Path::new("/") {
        pid1_name()
    } else {
        None
    };
    detect_with(root, pid1.as_deref())
}

/// Like [`detect`], with an explicit PID 1 comm name for tests.
pub fn detect_with(root: &Path, pid1: Option<&str>) -> Detected {
    let known = |form: Backend| Detected {
        form,
        manager: form.manager(),
    };
    let foreign = |manager: &'static str| Detected {
        form: Backend::Xdg,
        manager,
    };

    if root.join("run/systemd/system").is_dir() {
        return known(Backend::Systemd);
    }
    // Prefer live PID 1 over leftover package directories.
    match pid1 {
        Some("dinit") => return known(Backend::DinitUser),
        Some("s6-svscan") => return foreign("s6"),
        _ => {}
    }
    if root.join("etc/runlevels").is_dir() || root.join("run/openrc").is_dir() {
        return known(Backend::OpenRc);
    }
    if root.join("etc/runit").is_dir()
        || root.join("run/runit").is_dir()
        || root.join("etc/sv").is_dir()
    {
        return known(Backend::Runit);
    }
    if root.join("etc/dinit.d").is_dir() || root.join("run/dinit").is_dir() {
        return known(Backend::DinitUser);
    }
    if root.join("etc/s6-rc").is_dir()
        || root.join("run/s6").is_dir()
        || root.join("etc/s6").is_dir()
    {
        return foreign("s6");
    }
    if root.join("etc/init.d").is_dir() {
        return known(Backend::SysV);
    }
    foreign("no service manager this tool writes for")
}

/// Read PID 1's comm name from `/proc/1/comm`, if available.
fn pid1_name() -> Option<String> {
    let text = std::fs::read_to_string("/proc/1/comm").ok()?;
    let name = text.trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// The form this process can write.
fn choose(detected: Backend, uid: u32) -> Backend {
    if detected.needs_root() && uid != 0 {
        Backend::Xdg
    } else {
        detected
    }
}

/// Create `path` (and its target first if `path` is a dangling symlink, as on Void `/var/service -> /run/runit/service`).
pub(crate) fn ensure_dir(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = std::fs::read_link(path)?;
            let resolved = if target.is_absolute() {
                target
            } else {
                path.parent().unwrap_or(Path::new("/")).join(target)
            };
            ensure_dir(&resolved)
        }
        Ok(meta) if meta.is_dir() => Ok(()),
        _ => std::fs::create_dir_all(path),
    }
}

/// Retry `remove_dir_all` until `runsv` finishes releasing `supervise/`.
fn remove_tree_patiently(dir: &Path, patience: Duration) -> std::io::Result<bool> {
    if dir.symlink_metadata().is_err() {
        return Ok(false);
    }
    let deadline = Instant::now() + patience;
    loop {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(e) => {
                if Instant::now() >= deadline {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Write `text` to `path` only when its contents differ; returns whether it wrote.
pub(crate) fn write_if_changed(path: &Path, text: &str) -> std::io::Result<bool> {
    if let Ok(current) = std::fs::read_to_string(path)
        && current == text
    {
        return Ok(false);
    }
    std::fs::write(path, text)?;
    Ok(true)
}

/// An init script a manager will not run unless it is executable.
pub(crate) fn make_executable(path: &Path, backend: Backend) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if matches!(backend, Backend::OpenRc | Backend::Runit | Backend::SysV) {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, backend);
    }
}

/// A symlink, and whether it had to be made.
fn make_link(target: &Path, link: &Path) -> Result<bool, String> {
    if link.symlink_metadata().is_ok() {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
            .map(|_| true)
            .map_err(|e| e.to_string())
    }
    #[cfg(not(unix))]
    {
        let _ = (target, link);
        Err("a symlink is a Unix thing".to_string())
    }
}

/// Remove a file or a symlink; `false` when there was nothing there.
pub(crate) fn remove_any(path: &Path) -> std::io::Result<bool> {
    // Use `symlink_metadata` so dangling symlinks are still removed.
    if path.symlink_metadata().is_err() {
        return Ok(false);
    }
    std::fs::remove_file(path)?;
    Ok(true)
}

/// Find all `S<NN><name>` / `K<NN><name>` links under `etc/rc{0..6,S}.d`.
fn runlevel_links(root: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for level in ["0", "1", "2", "3", "4", "5", "6", "S"] {
        let dir = root.join(format!("etc/rc{level}.d"));
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file = entry.file_name();
            let file = file.to_string_lossy();
            let Some(rest) = file.strip_prefix('S').or_else(|| file.strip_prefix('K')) else {
                continue;
            };
            // `get`, not indexing: a link's name that lost bytes on the way
            // to text has no boundary where the two digits should end.
            if rest.len() > 2 && rest.get(2..) == Some(name) {
                found.push(dir.join(file.as_ref()));
            }
        }
    }
    found
}

/// Whether any runlevel link for `name` exists.
fn rc_links(root: &Path, name: &str) -> bool {
    ["2", "3", "4", "5"].iter().any(|level| {
        runlevel_links(root, name)
            .iter()
            .any(|path| path.starts_with(root.join(format!("etc/rc{level}.d"))))
    })
}

pub(crate) fn yes_no(answer: bool) -> String {
    if answer {
        "yes".to_string()
    } else {
        "no".to_string()
    }
}

pub(crate) fn non_empty(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> crate::Temp {
        let dir = std::env::temp_dir().join(format!(
            "rgy-autostart-{tag}-{}-{:?}",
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

    /// A tree with the files a distro of one family has.
    fn machine(tag: &str, files: &[&str]) -> crate::Temp {
        let root = temp_dir(tag);
        for file in files {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
        }
        root
    }

    fn linux_for(root: PathBuf, uid: u32) -> Linux {
        let config = root.join("home/user/.config");
        Linux::at(root, config, uid, "user", Tools::default())
    }

    #[test]
    fn each_family_of_machine_gets_its_own_form() {
        let systemd = machine(
            "detect-systemd",
            &["run/systemd/system/.keep", "etc/init.d/.keep"],
        );
        assert_eq!(detect(&systemd).form, Backend::Systemd);

        let openrc = machine(
            "detect-openrc",
            &["etc/runlevels/default/.keep", "etc/init.d/.keep"],
        );
        assert_eq!(detect(&openrc).form, Backend::OpenRc);

        let runit = machine("detect-runit", &["etc/sv/.keep", "etc/init.d/.keep"]);
        assert_eq!(detect(&runit).form, Backend::Runit);

        let sysv = machine("detect-sysv", &["etc/init.d/.keep"]);
        assert_eq!(detect(&sysv).form, Backend::SysV);

        let bare = machine("detect-bare", &[]);
        assert_eq!(detect(&bare).form, Backend::Xdg);
    }

    #[test]
    fn a_specific_manager_wins_over_the_generic_init_directory() {
        for (tag, mark, expected) in [
            (
                "order-systemd",
                "run/systemd/system/.keep",
                Backend::Systemd,
            ),
            (
                "order-openrc",
                "etc/runlevels/default/.keep",
                Backend::OpenRc,
            ),
            ("order-runit", "etc/runit/runsvdir/.keep", Backend::Runit),
        ] {
            let root = machine(tag, &["etc/init.d/.keep", mark]);
            assert_eq!(detect(&root).form, expected, "{tag}");
        }
    }

    #[test]
    fn a_root_only_manager_falls_back_to_the_desktop_session() {
        let root = machine("fallback", &["etc/runlevels/default/.keep"]);
        let user = linux_for(root.clone(), 1000);
        assert_eq!(user.detected, Backend::OpenRc);
        assert_eq!(user.backend, Backend::Xdg);

        let fallback_root = machine("fallback-root", &["etc/runlevels/default/.keep"]);
        let as_root = linux_for(fallback_root.clone(), 0);
        assert_eq!(as_root.backend, Backend::OpenRc);
    }

    #[test]
    fn the_user_manager_is_not_a_fallback() {
        let root = machine("systemd-user", &["run/systemd/system/.keep"]);
        let user = linux_for(root.clone(), 1000);
        assert_eq!(user.detected, Backend::Systemd);
        assert_eq!(user.backend, Backend::Systemd);
    }

    /// Where the file goes, per form.
    #[test]
    fn each_form_writes_where_its_manager_looks() {
        let root = machine(
            "paths",
            &[
                "run/systemd/system/.keep",
                "etc/runlevels/default/.keep",
                "etc/sv/.keep",
                "etc/init.d/.keep",
            ],
        );
        let config = PathBuf::from("/home/u/.config");
        let user = Linux::at(root.clone(), config.clone(), 1000, "u", Tools::default());
        assert_eq!(
            user.entry_path_for(Backend::Systemd, "rgy-searchd"),
            PathBuf::from("/home/u/.config/systemd/user/rgy-searchd.service")
        );
        assert_eq!(
            user.entry_path_for(Backend::OpenRc, "rgy-searchd"),
            root.join("etc/init.d/rgy-searchd")
        );
        assert_eq!(
            user.entry_path_for(Backend::Runit, "rgy-searchd"),
            root.join("etc/sv/rgy-searchd/run")
        );
        assert_eq!(
            user.entry_path_for(Backend::Xdg, "rgy-searchd"),
            PathBuf::from("/home/u/.config/autostart/rgy-searchd.desktop")
        );
        assert_eq!(entry_name_for(Backend::Systemd, "x"), "x.service");
        assert_eq!(entry_name_for(Backend::Runit, "x"), "x");
        assert_eq!(entry_name_for(Backend::Xdg, "x"), "x.desktop");
        assert_eq!(entry_name_for(Backend::Xdg, "x.desktop"), "x.desktop");
    }

    #[test]
    fn the_command_line_is_in_every_form_and_reads_back() {
        let binary = PathBuf::from("/opt/rgy/searchd");
        let args = args(&["--root", "/home/Ana Maria", "--listen", "uds:/tmp/x.sock"]);

        let root = machine("readback-systemd", &["run/systemd/system/.keep"]);
        let config = root.join("config");
        let systemd = Linux::at(root.clone(), config, 1000, "u", Tools::default());
        systemd
            .install("rgy-searchd", &binary, &args)
            .expect("the unit is written");
        let command = systemd
            .registered_command("rgy-searchd")
            .expect("the command is there");
        assert_eq!(
            crate::root_of(&command),
            Some("/home/Ana Maria".to_string()),
            "{command}"
        );

        let root = machine("readback-openrc", &["etc/runlevels/default/.keep"]);
        let config = root.join("config");
        let openrc = Linux::at(root.clone(), config, 0, "u", Tools::default());
        openrc
            .install("rgy-searchd", &binary, &args)
            .expect("the script is written");
        let command = openrc
            .registered_command("rgy-searchd")
            .expect("the command is there");
        assert_eq!(
            crate::root_of(&command),
            Some("/home/Ana Maria".to_string()),
            "{command}"
        );
    }

    #[test]
    fn the_reading_side_finds_a_service_installed_by_root() {
        let root = machine("sudo-asymmetry", &["etc/runlevels/default/.keep"]);
        let config = root.join("config");
        let binary = PathBuf::from("/opt/rgy/searchd");

        let as_root = Linux::at(root.clone(), config.clone(), 0, "u", Tools::default());
        as_root
            .install("rgy-searchd", &binary, &args(&["--root", "/home/u"]))
            .expect("the service is written");
        assert!(root.join("etc/init.d/rgy-searchd").is_file());

        let as_user = Linux::at(root.clone(), config, 1000, "u", Tools::default());
        assert_eq!(as_user.backend, Backend::Xdg);
        assert_eq!(as_user.present("rgy-searchd"), Some(Backend::OpenRc));
        assert!(as_user.installed("rgy-searchd"));
    }

    #[test]
    fn enablement_is_read_from_the_links_the_manager_leaves() {
        let root = machine(
            "enablement",
            &["etc/runlevels/default/.keep", "etc/rc2.d/.keep"],
        );
        let config = root.join("config");
        let user = Linux::at(
            root.clone(),
            config,
            0,
            "u",
            Tools {
                update_rc_d: true,
                chkconfig: false,
            },
        );

        assert_eq!(
            user.enabled_of(Backend::OpenRc, "rgy-searchd").as_deref(),
            Some("no")
        );
        assert_eq!(
            user.enabled_of(Backend::Runit, "rgy-searchd").as_deref(),
            Some("no")
        );

        std::fs::write(root.join("etc/runlevels/default/rgy-searchd"), "").unwrap();
        assert_eq!(
            user.enabled_of(Backend::OpenRc, "rgy-searchd").as_deref(),
            Some("yes")
        );
        std::fs::create_dir_all(root.join("var/service")).unwrap();
        std::fs::write(root.join("var/service/rgy-searchd"), "").unwrap();
        assert_eq!(
            user.enabled_of(Backend::Runit, "rgy-searchd").as_deref(),
            Some("yes")
        );
        std::fs::write(root.join("etc/rc2.d/S99rgy-searchd"), "").unwrap();
        assert_eq!(
            user.enabled_of(Backend::SysV, "rgy-searchd").as_deref(),
            Some("yes")
        );
    }

    /// A name that already carries its suffix is not given a second one.
    #[test]
    fn the_unit_name_ends_in_service_once() {
        assert_eq!(unit_name("rgy-rgxy"), "rgy-rgxy.service");
        assert_eq!(unit_name("rgy-rgxy.service"), "rgy-rgxy.service");
    }

    #[test]
    fn the_fallback_says_what_it_is_and_what_it_would_take() {
        let root = machine("fallback-note", &["etc/runlevels/default/.keep"]);
        let config = root.join("config");
        let user = Linux::at(root.clone(), config, 1000, "u", Tools::default());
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
        assert!(
            installed
                .notes
                .iter()
                .any(|note| note.contains("nothing supervises it")),
            "{:?}",
            installed.notes
        );
        assert!(
            installed
                .notes
                .iter()
                .any(|note| note.contains("is not a shell")),
            "{:?}",
            installed.notes
        );
    }

    #[test]
    fn install_twice_leaves_one_entry_and_the_same_text() {
        let root = machine("twice", &["run/systemd/system/.keep"]);
        let config = root.join("config");
        let user = Linux::at(root.clone(), config, 1000, "u", Tools::default());
        let binary = PathBuf::from("/opt/rgy/searchd");

        let first = user
            .install("rgy-searchd", &binary, &args(&["--root", "/home/u"]))
            .expect("the unit is written");
        let text = std::fs::read_to_string(&first.path).unwrap();
        let second = user
            .install("rgy-searchd", &binary, &args(&["--root", "/home/u"]))
            .expect("the unit is written again");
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
    fn a_session_entry_has_no_stop() {
        let root = machine("xdg-stop", &[]);
        let user = linux_for(root.clone(), 1000);
        assert_eq!(user.form("rgy-searchd"), Backend::Xdg);
        assert!(user.stop("rgy-searchd").is_err());
        assert!(user.wait_until_inactive("rgy-searchd", Duration::from_millis(10)));
    }

    #[cfg(unix)]
    #[test]
    fn the_runlevel_link_survives_a_runlevel_that_is_a_symlink() {
        let root = machine("runit-symlink", &["etc/runit/.keep"]);
        std::fs::create_dir_all(root.join("run/runit")).unwrap();
        std::fs::create_dir_all(root.join("var")).unwrap();
        std::os::unix::fs::symlink(root.join("run/runit/service"), root.join("var/service"))
            .unwrap();

        let user = Linux::at(root.clone(), root.join("config"), 0, "u", Tools::default());
        assert_eq!(user.backend, Backend::Runit);
        user.install(
            "rgy-probe",
            &PathBuf::from("/opt/rgy/searchd"),
            &args(&["--root", "/home/u"]),
        )
        .expect("the service is written");

        assert!(root.join("etc/sv/rgy-probe/run").is_file());
        assert!(
            root.join("run/runit/service/rgy-probe")
                .symlink_metadata()
                .is_ok(),
            "the runlevel link was not made through the symlinked runlevel"
        );
    }

    #[test]
    fn a_described_tree_runs_no_command() {
        let root = machine("described", &["run/systemd/system/.keep"]);
        let user = Linux::at(
            root.clone(),
            root.join("config"),
            1000,
            "u",
            Tools::default(),
        );
        let installed = user
            .install(
                "rgy-probe",
                &PathBuf::from("/opt/rgy/searchd"),
                &args(&["--root", "/home/u"]),
            )
            .expect("the unit is written");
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
    fn the_runlevel_links_are_found_by_their_shape() {
        let root = machine("rc-links", &["etc/init.d/.keep"]);
        for (level, file) in [
            ("2", "S01rgy-searchd"),
            ("3", "S01rgy-searchd"),
            ("0", "K01rgy-searchd"),
            ("2", "S02rgy-searchd-other"),
        ] {
            let dir = root.join(format!("etc/rc{level}.d"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(file), "").unwrap();
        }

        assert!(rc_links(&root, "rgy-searchd"));
        assert_eq!(runlevel_links(&root, "rgy-searchd").len(), 3);
        assert_eq!(runlevel_links(&root, "rgy-searchd-other").len(), 1);

        let user = Linux::at(
            root.clone(),
            root.join("config"),
            0,
            "u",
            Tools {
                update_rc_d: true,
                chkconfig: false,
            },
        );
        user.remove("rgy-searchd").expect("the entry is removed");

        assert!(
            runlevel_links(&root, "rgy-searchd").is_empty(),
            "a runlevel link was left behind"
        );
        assert!(
            root.join("etc/rc2.d/S02rgy-searchd-other").is_file(),
            "another service's link was taken out"
        );
    }

    /// A link whose name is not text is nobody's — and was a panic: the
    /// two digits were cut where the bytes the name lost have no
    /// boundary. MEASURED on the CachyOS box on 2026-12-26: the old
    /// expression, on this name, answered "byte index 2 is not a char
    /// boundary" — inside the replacement character the name was read as.
    // APFS on macOS rejects non-UTF-8 filenames at the kernel boundary with EILSEQ (errno 92).
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_link_whose_name_is_not_text_is_nobodys() {
        use std::os::unix::ffi::OsStrExt as _;
        let root = machine("rc-odd", &["etc/init.d/.keep"]);
        let dir = root.join("etc/rc2.d");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("S01rgy-searchd"), "").unwrap();
        let odd = std::ffi::OsStr::from_bytes(b"S\xe2\x82x");
        std::fs::write(dir.join(odd), "").unwrap();

        let found = runlevel_links(&root, "rgy-searchd");
        assert_eq!(
            found,
            vec![dir.join("S01rgy-searchd")],
            "only the one that is text and is named"
        );
    }

    #[test]
    fn the_forms_without_a_journal_name_a_diagnostics_file() {
        let binary = PathBuf::from("/opt/rgy/searchd");
        let registered = args(&["--root", "/home/u"]);

        for (tag, mark, expected_log) in [
            ("log-openrc", "etc/runlevels/default/.keep", true),
            ("log-runit", "etc/runit/.keep", true),
            ("log-sysv", "etc/init.d/.keep", true),
            ("log-xdg", "", true),
            ("log-systemd", "run/systemd/system/.keep", false),
        ] {
            let files: Vec<&str> = if mark.is_empty() {
                Vec::new()
            } else {
                vec![mark]
            };
            let root = machine(tag, &files);
            let user = Linux::at(root.clone(), root.join("config"), 0, "u", Tools::default());
            user.install("rgy-searchd", &binary, &registered)
                .expect("the entry is written");
            let command = user
                .registered_command("rgy-searchd")
                .expect("the command is there");
            let words = crate::command_words(&command);
            let log = words
                .windows(2)
                .find(|pair| pair[0] == "--log")
                .map(|pair| pair[1].clone());
            assert_eq!(log.is_some(), expected_log, "{tag}: {command}");
            if expected_log {
                assert_eq!(
                    log.as_deref(),
                    Some(
                        root.join("cache")
                            .join("rgy")
                            .join("rgy-searchd.log")
                            .display()
                            .to_string()
                            .as_str()
                    ),
                    "{tag}: {command}"
                );
            }
        }

        // A named log wins, and there is exactly one.
        let root = machine("log-named", &["etc/runlevels/default/.keep"]);
        let user = Linux::at(root.clone(), root.join("config"), 0, "u", Tools::default());
        user.install(
            "rgy-searchd",
            &binary,
            &args(&["--root", "/home/u", "--log", "/tmp/mine.log"]),
        )
        .expect("the entry is written");
        let command = user
            .registered_command("rgy-searchd")
            .expect("the command is there");
        assert_eq!(command.matches("--log").count(), 1, "{command}");
        assert!(command.contains("/tmp/mine.log"), "{command}");
    }

    #[test]
    fn the_install_leaves_the_diagnostics_directory_to_its_owner() {
        let root = machine("log-dir", &["etc/runlevels/default/.keep"]);
        let user = Linux::at(root.clone(), root.join("config"), 0, "u", Tools::default());
        let installed = user
            .install(
                "rgy-searchd",
                &PathBuf::from("/opt/rgy/searchd"),
                &args(&["--root", "/home/u"]),
            )
            .expect("the entry is written");
        assert!(
            !root.join("cache/rgy").exists(),
            "the install made a directory another account has to write in"
        );
        let text = std::fs::read_to_string(&installed.path).expect("the entry is there");
        assert!(text.contains("start_pre()"), "{text}");
        assert!(text.contains("mkdir -p --"), "{text}");
        assert!(text.contains("su -s /bin/sh 'u'"), "{text}");
    }

    #[test]
    fn a_manager_with_no_form_here_is_named_and_falls_back() {
        for (tag, mark, pid1, expected_form, manager) in [
            (
                "dinit-mark",
                "etc/dinit.d/.keep",
                None,
                Backend::DinitUser,
                "dinit",
            ),
            (
                "dinit-run",
                "run/dinit/.keep",
                None,
                Backend::DinitUser,
                "dinit",
            ),
            ("dinit-pid1", "", Some("dinit"), Backend::DinitUser, "dinit"),
            ("s6-mark", "etc/s6-rc/.keep", None, Backend::Xdg, "s6"),
            ("s6-run", "run/s6/.keep", None, Backend::Xdg, "s6"),
            ("s6-pid1", "", Some("s6-svscan"), Backend::Xdg, "s6"),
            (
                "dinit-with-init-d",
                "etc/dinit.d/.keep",
                None,
                Backend::DinitUser,
                "dinit",
            ),
            (
                "s6-with-init-d",
                "etc/s6-rc/.keep",
                None,
                Backend::Xdg,
                "s6",
            ),
        ] {
            let mut files: Vec<&str> = Vec::new();
            if !mark.is_empty() {
                files.push(mark);
            }
            if tag.ends_with("with-init-d") {
                files.push("etc/init.d/.keep");
            }
            let root = machine(tag, &files);
            let found = detect_with(&root, pid1);
            assert_eq!(found.form, expected_form, "{tag}");
            assert_eq!(found.manager, manager, "{tag}");
        }

        let root = machine("s6-over-openrc", &["etc/runlevels/default/.keep"]);
        assert_eq!(detect_with(&root, Some("s6-svscan")).manager, "s6");
    }

    #[test]
    fn the_note_names_the_manager_that_has_no_form() {
        let root = machine("s6-note", &["etc/s6-rc/.keep"]);
        let user = Linux::at(
            root.clone(),
            root.join("config"),
            1000,
            "u",
            Tools::default(),
        );
        let installed = user
            .install(
                "rgy-searchd",
                &PathBuf::from("/opt/rgy/searchd"),
                &args(&["--root", "/home/u"]),
            )
            .expect("the desktop entry is written");
        assert!(
            installed
                .notes
                .iter()
                .any(|note| note.contains("this machine runs s6")
                    && note.contains("no service form")),
            "{:?}",
            installed.notes
        );

        let dinit_root = machine("dinit-user-svc", &["etc/dinit.d/.keep"]);
        let cfg = dinit_root.join("config");
        let dinit_user = Linux::at(dinit_root.clone(), cfg.clone(), 1000, "u", Tools::default());
        assert_eq!(dinit_user.backend, Backend::DinitUser);
        let inst = dinit_user
            .install(
                "rgy-searchd",
                &PathBuf::from("/opt/rgy/searchd"),
                &args(&["--root", "/home/u"]),
            )
            .expect("dinit install");
        assert_eq!(inst.mechanism, Mechanism::DinitUserService);
        assert_eq!(inst.path, cfg.join("dinit.d/rgy-searchd"));
        assert!(dinit_user.registered_command("rgy-searchd").is_some());
        assert!(dinit_user.remove("rgy-searchd").expect("dinit remove"));
        assert!(!inst.path.exists());
    }

    #[test]
    fn the_arm_word_is_the_managers_own() {
        let root = machine(
            "arm-words",
            &["run/systemd/system/.keep", "etc/runlevels/default/.keep"],
        );
        let config = root.join("config");
        let user = Linux::at(
            root.clone(),
            config,
            0,
            "u",
            Tools {
                update_rc_d: true,
                chkconfig: false,
            },
        );
        assert_eq!(
            user.arm_command("rgy-searchd"),
            "systemctl --user enable --now rgy-searchd.service"
        );
        let openrc_root = machine("arm-words-openrc", &["etc/runlevels/default/.keep"]);
        let openrc = Linux::at(
            openrc_root.clone(),
            PathBuf::from("/config"),
            0,
            "u",
            Tools {
                update_rc_d: true,
                chkconfig: false,
            },
        );
        assert_eq!(
            openrc.arm_command("rgy-searchd"),
            "rc-update add rgy-searchd default && rc-service rgy-searchd start"
        );
    }

    #[test]
    fn install_launcher_always_writes_xdg_desktop_entry_even_on_systemd() {
        let root = machine("xdg-launcher", &["run/systemd/system/.keep"]);
        let cfg = root.join("config");
        let machine = Linux::at(root.clone(), cfg.clone(), 1000, "dana", Tools::default());
        assert_eq!(machine.detected, Backend::Systemd);
        let res = machine
            .install_launcher(
                "rgy-rgxy",
                Path::new("/usr/bin/rgxy"),
                &[
                    "--endpoint".to_string(),
                    "uds:/home/dana/.cache/rgy/searchd.sock".to_string(),
                ],
            )
            .expect("install_launcher");
        assert_eq!(res.mechanism, Mechanism::DesktopAutostart);
        assert!(res.armed);
        assert_eq!(res.path, cfg.join("autostart/rgy-rgxy.desktop"));
        let body = std::fs::read_to_string(&res.path).expect("read desktop entry");
        assert!(body.contains("Name=rgxy"));
        assert!(body.contains("Icon=rgxy"));
        assert!(body.contains("X-rgy-entry=rgy-rgxy"));
        assert!(machine.installed("rgy-rgxy"));
        assert!(machine.remove("rgy-rgxy").expect("remove"));
        assert!(!machine.installed("rgy-rgxy"));
    }

    #[test]
    fn install_on_demand_writes_socket_and_service_and_remove_cleans_both() {
        let root = machine("systemd-ondemand", &["run/systemd/system/.keep"]);
        let cfg = root.join("config");
        let machine = Linux::at(root.clone(), cfg.clone(), 1000, "dana", Tools::default());
        let res = machine
            .install_on_demand(
                "rgy-searchd",
                Path::new("/usr/bin/searchd"),
                &[
                    "--root".to_string(),
                    "/home/dana".to_string(),
                    "--listen".to_string(),
                    "uds:/home/dana/.cache/rgy/searchd.sock".to_string(),
                ],
                "15m",
            )
            .expect("install_on_demand");
        let sock_path = cfg.join("systemd/user/rgy-searchd.socket");
        let svc_path = cfg.join("systemd/user/rgy-searchd.service");
        assert_eq!(res.path, sock_path);
        assert!(sock_path.is_file(), "socket unit written");
        assert!(svc_path.is_file(), "service unit written");
        let svc_body = std::fs::read_to_string(&svc_path).unwrap();
        assert!(svc_body.contains("--idle-timeout"), "{svc_body}");
        assert!(svc_body.contains("15m"), "{svc_body}");
        let sock_body = std::fs::read_to_string(&sock_path).unwrap();
        assert!(
            sock_body.contains("ListenStream=/home/dana/.cache/rgy/searchd.sock"),
            "{sock_body}"
        );
        assert!(machine.remove("rgy-searchd").expect("remove"));
        assert!(!svc_path.exists(), "service removed");
        assert!(!sock_path.exists(), "socket removed");
    }

    #[test]
    fn install_on_demand_on_dinit_appends_idle_timeout_and_tracks_boot_link() {
        let root = machine("dinit-ondemand", &["etc/dinit.d/.keep"]);
        let cfg = root.join("config");
        let machine = Linux::at(root.clone(), cfg.clone(), 1000, "dana", Tools::default());
        assert_eq!(machine.backend, Backend::DinitUser);
        let res = machine
            .install_on_demand(
                "rgy-searchd",
                Path::new("/usr/bin/searchd"),
                &[
                    "--root".to_string(),
                    "/home/dana".to_string(),
                    "--listen".to_string(),
                    "uds:/home/dana/.cache/rgy/searchd.sock".to_string(),
                ],
                "10m",
            )
            .expect("dinit on-demand install");
        assert_eq!(res.mechanism, Mechanism::DinitUserService);
        assert_eq!(res.path, cfg.join("dinit.d/rgy-searchd"));
        let body = std::fs::read_to_string(&res.path).unwrap();
        assert!(body.contains("--idle-timeout"), "{body}");
        assert!(body.contains("10m"), "{body}");
        assert!(
            res.notes
                .iter()
                .any(|n| n.contains("systemd-specific") && n.contains("10m")),
            "{:?}",
            res.notes
        );
        assert_eq!(
            machine.arm_command("rgy-searchd"),
            "dinitctl enable rgy-searchd && dinitctl start rgy-searchd"
        );
        // Simulate dinitctl enable creating boot.d/rgy-searchd link.
        let boot_link = cfg.join("dinit.d/boot.d/rgy-searchd");
        std::fs::create_dir_all(boot_link.parent().unwrap()).unwrap();
        std::fs::write(&boot_link, b"").unwrap();
        assert_eq!(
            machine.status("rgy-searchd").enabled.as_deref(),
            Some("yes")
        );
        assert!(machine.remove("rgy-searchd").expect("remove"));
        assert!(!res.path.exists());
        assert!(!boot_link.exists());
    }

    /// A removal of a name with no entry file takes nothing out and asks
    /// the manager about nothing: the manager answers from the session's
    /// real paths, not from the environment this process was given
    /// (measured on Linux on 2026-12-26: an uninstall that saw no unit
    /// file still disabled the owner's units).
    #[test]
    fn a_remove_of_a_name_that_was_never_installed_takes_nothing() {
        let root = machine("remove-absent", &["run/systemd/system/.keep"]);
        let config = root.join("config");
        let user = Linux::at(root.clone(), config.clone(), 1000, "u", Tools::default());
        assert!(!user.installed("rgy-searchd"));
        assert!(!user.remove("rgy-searchd").expect("the removal answers"));
        assert!(!config.exists(), "the removal created nothing");
        assert!(
            root.join("run/systemd/system/.keep").is_file(),
            "the described tree is untouched"
        );
    }

    #[test]
    fn the_disarm_commands_of_a_present_systemd_entry_are_two_disables() {
        let expected: Vec<(&'static str, Vec<String>)> = vec![
            (
                "systemctl",
                args(&["--user", "disable", "--now", "rgy-searchd.socket"]),
            ),
            (
                "systemctl",
                args(&["--user", "disable", "rgy-searchd.service"]),
            ),
        ];
        assert_eq!(
            disarm_commands(Backend::Systemd, "rgy-searchd", &Tools::default()),
            expected,
            "the socket unit is disabled first"
        );
    }

    /// An entry that is not there in this tool's view is disarmed with no
    /// manager command, on every backend; a present one still gets its own
    /// manager's words.
    #[test]
    fn an_absent_entry_is_disarmed_with_no_manager_command() {
        let tools = Tools {
            update_rc_d: true,
            chkconfig: true,
        };
        for backend in [
            Backend::Systemd,
            Backend::DinitUser,
            Backend::OpenRc,
            Backend::Runit,
            Backend::SysV,
            Backend::Xdg,
        ] {
            assert!(
                disarm_commands_if(false, backend, "rgy-searchd", &tools).is_empty(),
                "{backend:?} asks the manager about an entry that is not there"
            );
        }
        assert_eq!(
            disarm_commands_if(true, Backend::DinitUser, "rgy-searchd", &tools),
            vec![("dinitctl", args(&["disable", "rgy-searchd"]))]
        );
        assert_eq!(
            disarm_commands_if(true, Backend::OpenRc, "rgy-searchd", &tools),
            vec![("rc-update", args(&["del", "rgy-searchd", "default"]))]
        );
        assert_eq!(
            disarm_commands_if(true, Backend::SysV, "rgy-searchd", &tools),
            vec![("update-rc.d", args(&["-f", "rgy-searchd", "remove"]))]
        );
        let chkconfig = Tools {
            update_rc_d: false,
            chkconfig: true,
        };
        assert_eq!(
            disarm_commands_if(true, Backend::SysV, "rgy-searchd", &chkconfig),
            vec![("chkconfig", args(&["--del", "rgy-searchd"]))]
        );
        assert!(disarm_commands_if(true, Backend::Runit, "rgy-searchd", &tools).is_empty());
        assert!(disarm_commands_if(true, Backend::Xdg, "rgy-searchd", &tools).is_empty());
    }

    #[test]
    fn switching_from_on_demand_socket_back_to_live_service_removes_socket_unit() {
        let root = machine("socket-to-live", &["run/systemd/system/.keep"]);
        let config = root.join("config");
        let user = Linux::at(root.clone(), config.clone(), 1000, "u", Tools::default());
        let bin = Path::new("/usr/bin/searchd");
        let daemon_args = args(&["--root", "/home/u", "--listen", "uds:/tmp/rgy.sock"]);

        let on_demand = user
            .install_on_demand("rgy-searchd", bin, &daemon_args, "15m")
            .expect("on-demand install");
        let sock_file = config.join("systemd/user/rgy-searchd.socket");
        let sock_wants = config.join("systemd/user/sockets.target.wants/rgy-searchd.socket");
        std::fs::create_dir_all(sock_wants.parent().unwrap()).unwrap();
        std::fs::write(&sock_wants, b"").unwrap();
        assert_eq!(on_demand.path, sock_file);
        assert!(sock_file.is_file());

        let live = user
            .install("rgy-searchd", bin, &daemon_args)
            .expect("live install");
        assert!(live.path.ends_with("rgy-searchd.service"));
        assert!(
            !sock_file.exists(),
            "stale .socket unit must be removed when switching back to live .service"
        );
        assert!(!sock_wants.exists());
    }
}
