// SPDX-License-Identifier: Apache-2.0

//! The Linux side: the entry in the form this machine's service manager reads.
//!
//! Linux is not one platform here. A machine can boot with systemd, with
//! OpenRC, with runit or with SysV init, and each has its own directory,
//! its own file format and its own word for "enable" — so a tool that
//! writes one of them and calls it "the Linux entry" writes a file that
//! three of the four never read, and reports a daemon that is registered
//! and is not.
//!
//! The form is therefore **chosen from the machine**, in this order:
//!
//!   1. **systemd** — a *user* unit under `~/.config/systemd/user/`,
//!      armed with `systemctl --user`. No root: it follows the user and
//!      stops with the session.
//!   2. **OpenRC** — a *system* script in `/etc/init.d`, armed with
//!      `rc-update add`. OpenRC has no user manager to arm, so the script
//!      is root's and drops to the user with `command_user`.
//!   3. **runit** — a supervise directory in `/etc/sv` and the link in
//!      `/var/service` that puts it in the runlevel, which is what "arm"
//!      means there.
//!   4. **SysV init** — an LSB script in `/etc/init.d`, armed with
//!      `update-rc.d` (Debian) or `chkconfig` (RHEL, SUSE).
//!   5. **the desktop session** — `~/.config/autostart/<name>.desktop`,
//!      for a machine whose manager has no user mode and where this
//!      process is not root, and for a machine with no manager this tool
//!      writes at all (dinit, s6, an unknown init).
//!
//! Two rules the five share:
//!
//!   * **What is written is what is read.** The detection is a fact about
//!     the filesystem — `/run/systemd/system` is there when systemd is
//!     PID 1, `/etc/runlevels` is there on an OpenRC machine — and not a
//!     guess from `PATH`: `/usr/bin/systemctl` is installed on machines
//!     that do not boot with it, and a unit written there is a file
//!     nobody reads.
//!   * **Nothing is elevated and nothing is asked for.** A form that
//!     needs root is used only when this process already has it; when it
//!     does not, the entry falls back to the desktop session and the note
//!     says so, with the command that would install the service.
//!
//! # Where the state is read from
//!
//! `install` writes the form *this* process can write, and the commands
//! after it — `status`, `stop`, `uninstall`, the doctor — look for **what
//! is actually there**, which is not the same question. An install run
//! under `sudo` on an OpenRC machine leaves `/etc/init.d/<name>`; the
//! user's own `status` afterwards is not root, and asking "what could I
//! write" would answer "the desktop session's entry" and report a
//! registered service as missing. So the reading side asks which form is
//! present on disk.
//!
//! # Testing
//!
//! Every path in this module hangs off [`Linux::root`], which is `/` on a
//! running machine and a temporary directory in a test: a test builds a
//! tree with the files a distro has and asserts which backend is chosen,
//! where the file lands and what it says, on any operating system. The
//! commands are the last step of an install and are run only against the
//! machine this process is standing on — a tree that was described rather
//! than stood on writes the file and runs nothing, so a test can never
//! `rc-update add` on the machine running it.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::plan::Mechanism;
use crate::render::{openrc_script, runit_run, systemd_unit, sysv_script, xdg_desktop};

/// The images of the running processes, with their ids.
///
/// `/proc/<pid>/exe` is the image the kernel has mapped, and it is a
/// symlink the process's own user can read: a process whose image cannot
/// be read — another user's, a kernel thread's — is skipped rather than
/// guessed at, because a stop that ended a process it could not identify
/// would be a stop that reached into somebody else's session.
///
/// The platform's own answer, and no tool in between: this is the same
/// reading the rest of this module does, from the filesystem.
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

/// The directory that holds the user's systemd units.
///
/// `XDG_CONFIG_HOME` comes first, because that is where systemd looks for
/// them, and because a test — and the verification run — needs to point
/// the whole thing at a temporary directory.
pub fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| Some(crate::home_dir().join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
}

/// A systemd unit's file name: the entry's name ends in `.service`.
///
/// The entry's name is the identity the record keeps — `rgy-rgxy`,
/// `rgy-searchd` — and the file systemd wants is that name with the
/// suffix. A caller that asked [`Linux::status`] with the bare name would
/// be told a registered unit is not registered, so the rule lives here,
/// once, beside the paths it decides.
pub fn unit_name(name: &str) -> String {
    if name.ends_with(".service") {
        name.to_string()
    } else {
        format!("{name}.service")
    }
}

/// Which service manager a machine has.
///
/// It is a fact about the machine, read from the filesystem, and it is
/// *not* the same question as "which tools are installed": see the module
/// documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// A user unit under `~/.config/systemd/user/`, armed with `systemctl`.
    Systemd,
    /// A system script in `/etc/init.d`, armed with `rc-update`.
    OpenRc,
    /// A supervise directory in `/etc/sv`, enabled by the link in
    /// `/var/service`.
    Runit,
    /// An LSB script in `/etc/init.d`, armed with `update-rc.d` or
    /// `chkconfig`.
    SysV,
    /// The desktop session's own autostart entry.
    Xdg,
}

impl Backend {
    /// The form, in the user's words.
    pub fn name(self) -> &'static str {
        match self {
            Backend::Systemd => "systemd user unit",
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
            Backend::OpenRc => Mechanism::OpenRcService,
            Backend::Runit => Mechanism::RunitService,
            Backend::SysV => Mechanism::SysVService,
            Backend::Xdg => Mechanism::DesktopAutostart,
        }
    }

    /// Whether writing this form needs root.
    ///
    /// systemd's form is the user's own file, and so is the desktop
    /// session's. The three system managers put their scripts in `/etc`,
    /// and a process that is not root cannot.
    pub fn needs_root(self) -> bool {
        !matches!(self, Backend::Systemd | Backend::Xdg)
    }

    /// Whether a manager is watching the entry afterwards.
    ///
    /// The desktop session's entry is read once, at login: nothing
    /// supervises the process after that, and there is no state to ask
    /// about.
    pub fn supervises(self) -> bool {
        !matches!(self, Backend::Xdg)
    }
}

/// The tools one SysV family has and the other does not.
///
/// It is a field rather than a `PATH` probe at the point of use so that a
/// test decides it: a machine with `update-rc.d` is Debian's family, a
/// machine with `chkconfig` is RHEL's or SUSE's, and the word each one is
/// armed with is not the same word.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tools {
    /// `update-rc.d` is there (Debian, Ubuntu, Devuan).
    pub update_rc_d: bool,
    /// `chkconfig` is there (RHEL, Fedora, SUSE).
    pub chkconfig: bool,
}

impl Tools {
    /// What this machine has, from the filesystem.
    ///
    /// The probe is the filesystem and not a `PATH` walk: `/sbin` is not
    /// on a user's `PATH` on every distro, and the tool this needs is
    /// `/usr/sbin/update-rc.d` even when the shell cannot see it.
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

/// How long a stop waits for the entry to be inactive.
pub const STOP_PATIENCE: Duration = Duration::from_secs(30);

/// The machine, as this process sees it.
#[derive(Debug, Clone)]
pub struct Linux {
    /// The form the machine would get: one of the five, or the desktop
    /// session's entry for a manager this tool writes no service form for.
    pub detected: Backend,
    /// The manager the machine runs, in the user's words: `systemd`,
    /// `OpenRC`, `runit`, `SysV init`, `dinit`, `s6`, or "no service
    /// manager this tool writes for".
    pub manager: &'static str,
    /// What this process can write: [`Self::detected`], or the desktop
    /// session's entry when the machine's form needs root and this
    /// process does not have it.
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
    /// The SysV family's tools.
    pub tools: Tools,
    /// The paths the entry names: the daemon user's own tree and cache.
    ///
    /// It is `None` when the account cannot be resolved, which the install
    /// refuses before it writes anything; the commands that only read an
    /// entry work without it.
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

    /// Whether this is the machine the process is standing on.
    ///
    /// A tree that was described and not stood on writes its file and
    /// runs nothing: the commands would go to the real manager with a
    /// name that belongs to a temporary directory.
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
        // The diagnostics file the entry's own arguments name, when they
        // name one: the scripts send the daemon's streams there, so what
        // a program says before it takes its own file over is kept too.
        let log = args
            .windows(2)
            .find(|pair| pair[0] == "--log")
            .map(|pair| pair[1].as_str())
            .or_else(|| args.iter().find_map(|arg| arg.strip_prefix("--log=")));
        // The account's own HOME, which the scripts export for the program
        // that runs as it: a supervisor starts the daemon with its own
        // environment, and a daemon that computes its index under root's
        // home cannot save it.
        let home = self
            .paths
            .as_ref()
            .map(|paths| paths.root.display().to_string());
        let home = home.as_deref();
        match backend {
            Backend::Systemd => systemd_unit(binary, args, &unit_name(name)),
            Backend::OpenRc => openrc_script(binary, args, name, &self.user, log, home),
            Backend::Runit => runit_run(binary, args, name, &self.user, log, home),
            Backend::SysV => sysv_script(binary, args, name, &self.user, log, home),
            Backend::Xdg => xdg_desktop(binary, args, name),
        }
    }

    /// The form the machine actually has for `name`, if it has one.
    ///
    /// The write side and the read side are different questions: write
    /// asks what this process *can* do, and read asks what is *there*. An
    /// install under `sudo` on an OpenRC machine leaves a file in
    /// `/etc/init.d`, and the user's own `status` afterwards has to find
    /// it — and has to find a desktop entry installed without sudo too.
    pub fn present(&self, name: &str) -> Option<Backend> {
        [self.detected, self.backend, Backend::Xdg]
            .into_iter()
            .find(|backend| self.entry_path_for(*backend, name).exists())
    }

    /// The form the reading side works on: what is there, or what this
    /// process would write when nothing is.
    ///
    /// A command that stops or reports an entry has to say which of the
    /// five it is talking about, and that is this answer: the form on
    /// disk when there is one, and otherwise the one this machine would
    /// get.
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
    ///
    /// The status and the doctor read what is *there* rather than what
    /// this tool would write: the user may have edited the entry, and the
    /// edited entry is the one that runs.
    pub fn registered_command(&self, name: &str) -> Option<String> {
        let backend = self.form(name);
        let text = std::fs::read_to_string(self.entry_path_for(backend, name)).ok()?;
        match backend {
            Backend::Systemd => text
                .lines()
                .find(|line| line.trim_start().starts_with("ExecStart="))
                .map(|line| {
                    line.trim_start()
                        .trim_start_matches("ExecStart=")
                        .trim()
                        .to_string()
                }),
            Backend::Xdg => text
                .lines()
                .find(|line| line.starts_with("Exec="))
                .map(|line| line.trim_start_matches("Exec=").trim().to_string()),
            // The three scripts carry the command line twice: once in the
            // form their manager parses, and once as a comment in one
            // canonical form this tool reads back. The comment is what
            // makes one reader serve three formats.
            Backend::OpenRc | Backend::Runit | Backend::SysV => text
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

    /// The word the manager uses for "start it, and start it again at the
    /// next login".
    pub fn arm_command(&self, name: &str) -> String {
        match self.form(name) {
            Backend::Systemd => format!("systemctl --user enable --now {}", unit_name(name)),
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
            // The three system managers say "enabled" with a link, and a
            // link is a fact about the filesystem: it is read here rather
            // than asked of a command that would have to be run as root
            // to answer.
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

    /// The arguments the entry registers: the caller's, plus the
    /// diagnostics file where this form has no journal to keep them.
    ///
    /// systemd's journal reads what the daemon writes on its standard
    /// error, and launchd keeps the log; an OpenRC supervisor, a runit
    /// service without a log service, a SysV script that closes the
    /// streams and a desktop session's entry have nowhere to put it. The
    /// daemon says things a reader needs — that it is rebuilding, that the
    /// live feed is not armed yet and a change may be missed — and a
    /// diagnostic nobody can read is a daemon that dies quietly.
    ///
    /// So the entry names a file, exactly as the Windows entry does, and
    /// the file sits beside the socket the daemon binds. A caller that
    /// named its own `--log` keeps it: the tool's default is a default, and
    /// a default does not overrule the reader. The systemd form names
    /// none, because a file there would take the diagnostics away from
    /// `journalctl`, which is where the machine's own tools look.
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
        // The account's OWN cache, and not this process's: an install run
        // with root's rights writes an entry that runs the daemon as another
        // user, and a diagnostics file under root's home is a file that
        // daemon cannot open.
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

        // The diagnostics file's directory is NOT made here. The scripts
        // make it as the account that will own it, and the daemon makes its
        // own when it is the one that binds: a directory this process made
        // for another user's entry would be root's, and the daemon could
        // not bind a socket in it nor save its index there -- which is
        // exactly what the probe showed before the scripts took it over.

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

        if matches!(self.manager, "dinit" | "s6") {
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

    /// The manager's own tool, run against the machine this process is on.
    ///
    /// A tree that was described rather than stood on writes its file and
    /// runs nothing: the commands would reach the real manager with a name
    /// that belongs to a temporary directory.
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
                // A reload that fails is not fatal on its own: the manager
                // may still pick the file up, and `enable` decides.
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
                            // The manager's unit path is fixed when it
                            // starts, so a config directory it was not
                            // started with is invisible to it.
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
                // The link in `/var/service` is the whole of "enable": a
                // runit machine supervises what it finds there, so making
                // it is a filesystem act and needs no command at all.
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
                // Making the link is what starts the service: `runsvdir`
                // scans the runlevel — every five seconds on a real
                // machine — and `runsv` makes `supervise/` in the service
                // directory when it takes the service up. Until that
                // directory is there `sv` has nothing to talk to, and a
                // `sv up` sent before it lands is an error about a service
                // that is about to start. So the arming waits for the
                // supervisor to arrive, and says so when it does not.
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
                // The entry IS the arming on this machine: the desktop
                // session runs what it finds in `~/.config/autostart`,
                // which is exactly the promise "it starts at login". What
                // it does not do is start it now or watch it afterwards,
                // and the note says both — an `armed: false` here would be
                // read by the installer as "written but could not arm",
                // and the entry was the right one.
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
    ///
    /// A `start` after an install is "bring it up again": the file is
    /// there and the manager already knows it, and what is missing is the
    /// process. The enablement is not touched — a start does not change
    /// what happens at the next login.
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

    /// Stop the entry, and leave it registered.
    ///
    /// Not `disable`: the link stays, so the next login starts the daemon
    /// again. A stop is asked for when the binary is about to be
    /// replaced, and an entry that had been taken out would have to be put
    /// back by hand — by a user in the middle of something else.
    pub fn stop(&self, name: &str) -> Result<String, String> {
        let backend = self.form(name);
        // A form nothing supervises has no stop on any machine: the
        // answer is the same sentence whether or not the process this
        // runs in can reach a manager.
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
                crate::run_capture("systemctl", &["--user", "stop", &unit_name(name)])
            }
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

        match backend {
            Backend::Systemd => {
                if self.runs_commands() {
                    let _ =
                        crate::run_capture("systemctl", &["--user", "disable", &unit_name(name)]);
                }
                let wants = self
                    .config_home
                    .join("systemd")
                    .join("user")
                    .join("default.target.wants")
                    .join(unit_name(name));
                let _ = remove_any(&wants);
            }
            Backend::OpenRc => {
                if self.runs_commands() {
                    let _ = crate::run_capture("rc-update", &["del", name, "default"]);
                }
                let _ = remove_any(&self.root.join("etc/runlevels/default").join(name));
            }
            Backend::Runit => {
                let _ = remove_any(&self.root.join("var/service").join(name));
            }
            Backend::SysV => {
                if self.runs_commands() {
                    if self.tools.update_rc_d {
                        let _ = crate::run_capture("update-rc.d", &["-f", name, "remove"]);
                    } else if self.tools.chkconfig {
                        let _ = crate::run_capture("chkconfig", &["--del", name]);
                    }
                }
                // The links are whatever the family's tool made: Debian's
                // `update-rc.d` writes `S01<name>`, RHEL's `chkconfig`
                // writes `S<NN><name>` from the header, and a hand-written
                // script may carry any sequence number. The removal looks
                // for the shape rather than for a number this tool
                // guessed: a link left behind is a service that starts at
                // boot after it was taken out.
                for path in runlevel_links(&self.root, name) {
                    let _ = remove_any(&path);
                }
            }
            Backend::Xdg => {}
        }

        // The runit form is a directory with a script in it; the others
        // are one file (systemd also leaves the wants link, removed above).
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

/// The entry's file name in `backend`'s form.
///
/// systemd wants `.service`; an init script is the bare name; the desktop
/// session wants `.desktop`.
fn entry_name_for(backend: Backend, name: &str) -> String {
    match backend {
        Backend::Systemd => unit_name(name),
        Backend::OpenRc | Backend::Runit | Backend::SysV => name.to_string(),
        Backend::Xdg => {
            if name.ends_with(".desktop") {
                name.to_string()
            } else {
                format!("{name}.desktop")
            }
        }
    }
}

/// Which manager a machine boots with, from the filesystem.
///
/// The order is the one that makes the answer unique: a Debian machine
/// with systemd has `/etc/init.d` as well, and an OpenRC machine has both
/// `/etc/init.d` and `/etc/runlevels`, so the general and the specific
/// cannot be asked in the other order.
/// What a machine runs, and the form it gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Detected {
    /// The form this machine gets: one of the five, or the desktop
    /// session's entry for a manager this tool writes no service form for.
    pub form: Backend,
    /// The manager, in the user's words. For dinit and s6 it is the
    /// manager's own name, because saying "no service manager" about a
    /// machine that has one is not true.
    pub manager: &'static str,
}

/// Which manager a machine boots with, from the filesystem and from the
/// process that is PID 1.
///
/// The order is the one that makes the answer unique: a Debian machine with
/// systemd has `/etc/init.d` as well, and an OpenRC machine has both
/// `/etc/init.d` and `/etc/runlevels`, so the general and the specific
/// cannot be asked in the other order.
///
/// **dinit and s6 come before `/etc/init.d` on purpose.** Neither has a
/// service form here, and a machine that runs one of them often has an
/// `/etc/init.d` from another package: a SysV script written there is a
/// script that manager never runs, and the daemon would never start at
/// boot. Measured: on Debian the `s6` package leaves no directory mark at
/// all (only `/usr/bin/s6-svscan`), so the running supervisor's own name is
/// read as well -- `/proc/1/comm` on the real machine, and nothing at all
/// for a tree a test describes.
pub fn detect(root: &Path) -> Detected {
    let pid1 = if root == Path::new("/") {
        pid1_name()
    } else {
        None
    };
    detect_with(root, pid1.as_deref())
}

/// [`detect`] with the running supervisor's name given, so a test can say
/// which one is PID 1.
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
    // The running supervisor, before any mark a package left behind: it is
    // the process that would start a service, and a mark says only that
    // something is installed.
    match pid1 {
        Some("dinit") => return foreign("dinit"),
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
        return foreign("dinit");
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

/// The name of the process that is PID 1, when there is a `/proc` to read it
/// from.
///
/// It is the manager that would start a service: `dinit` and `s6-svscan`
/// are the two this tool writes no form for, and neither leaves a mark that
/// says it is the one running.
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

/// The effective user id, without a binding.
///
/// `/proc/self/status` carries all four ids on its `Uid:` line, and the
/// second is the effective one. A machine without `/proc` reads as "not
/// root", which is the answer that changes nothing where nothing is
/// installable without root.
/// Make a directory that may itself be a symlink to a directory that is
/// not there yet.
///
/// Void's runlevel is `/var/service -> /run/runit/service`, and `/run` is
/// empty until the machine has booted: `create_dir_all` follows the link,
/// finds nothing, and fails — so a link made into that directory would
/// fail with it, on the one machine where the link is the whole of the
/// enablement. The target is made first, and only then the path.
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

/// Remove a directory that `runsv` is still letting go of.
///
/// A runit service's directory holds `supervise/`, which `runsv` keeps for
/// as long as it supervises the service and drops a moment after the
/// runlevel link that started it. A removal that raced it is the removal
/// that reported "Directory not empty" over a service that is gone, so the
/// removal waits for the supervisor to finish rather than reporting the
/// race as a failure.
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

/// Write the file only when the text moved.
///
/// Writing the same text again changes nothing, so installing twice
/// leaves one entry and not two, and the second install does not churn
/// the file's timestamp for no reason.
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
    // `symlink_metadata` rather than `exists`: a symlink whose target is
    // gone still has to be removed, and `exists` says it does not.
    if path.symlink_metadata().is_err() {
        return Ok(false);
    }
    std::fs::remove_file(path)?;
    Ok(true)
}

/// Every SysV runlevel link for `name`: `S<NN><name>` or `K<NN><name>` in
/// any of `/etc/rc0.d` … `/etc/rc6.d` and `/etc/rcS.d`.
///
/// The sequence number is the family's business and not this tool's —
/// Debian writes `S01`, RHEL writes what the header says, and a script
/// somebody edited may carry anything — so the link is found by its shape.
/// A link left behind is a service that starts at boot after it was taken
/// out.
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
            if rest.len() > 2 && rest[2..] == *name {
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

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rgy-autostart-{tag}-{}-{:?}",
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

    /// A tree with the files a distro of one family has.
    fn machine(tag: &str, files: &[&str]) -> PathBuf {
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

    /// The question the whole module exists for: the manager is read from
    /// the machine, not from the platform.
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

    /// The negative control of the test above: `/etc/init.d` is the mark
    /// of the *weakest* answer, and a machine that also has a specific one
    /// must not be reported as SysV. A detection that asked in the other
    /// order would pass the test above and fail this one.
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

    /// A manager whose service is root's, on a machine where this process
    /// is not root: the entry falls back to the session, and says why.
    #[test]
    fn a_root_only_manager_falls_back_to_the_desktop_session() {
        let root = machine("fallback", &["etc/runlevels/default/.keep"]);
        let user = linux_for(root, 1000);
        assert_eq!(user.detected, Backend::OpenRc);
        assert_eq!(user.backend, Backend::Xdg);

        let as_root = linux_for(
            machine("fallback-root", &["etc/runlevels/default/.keep"]),
            0,
        );
        assert_eq!(as_root.backend, Backend::OpenRc);
    }

    /// systemd's form never needs root, so the fallback must not touch it.
    #[test]
    fn the_user_manager_is_not_a_fallback() {
        let root = machine("systemd-user", &["run/systemd/system/.keep"]);
        let user = linux_for(root, 1000);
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

    /// What is written is what the manager reads, and what this tool reads
    /// back: the command line is in the file, in each form's own shape.
    #[test]
    fn the_command_line_is_in_every_form_and_reads_back() {
        let binary = PathBuf::from("/opt/rgy/searchd");
        let args = args(&["--root", "/home/Ana Maria", "--listen", "uds:/tmp/x.sock"]);

        let root = machine("readback-systemd", &["run/systemd/system/.keep"]);
        let config = root.join("config");
        let systemd = Linux::at(root, config, 1000, "u", Tools::default());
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
        let openrc = Linux::at(root, config, 0, "u", Tools::default());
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

    /// The reading side finds what the writing side left, even when the
    /// two were run as different users: an install under `sudo` on an
    /// OpenRC machine, then a `status` as the user.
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

        // The same machine, seen by the user who installed it.
        let as_user = Linux::at(root, config, 1000, "u", Tools::default());
        assert_eq!(as_user.backend, Backend::Xdg);
        assert_eq!(as_user.present("rgy-searchd"), Some(Backend::OpenRc));
        assert!(as_user.installed("rgy-searchd"));
    }

    /// The enablement the file system decides, without a command that
    /// would have to be run as root to answer.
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

    /// A form that is not the machine's own is named as such, and the
    /// note carries the command that would install the service.
    #[test]
    fn the_fallback_says_what_it_is_and_what_it_would_take() {
        let root = machine("fallback-note", &["etc/runlevels/default/.keep"]);
        let config = root.join("config");
        let user = Linux::at(root, config, 1000, "u", Tools::default());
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
        // The entry is what starts the daemon on this machine, so it is
        // armed; what it is not is supervised, and the note says that.
        assert!(installed.armed, "{:?}", installed.notes);
        assert!(
            installed
                .notes
                .iter()
                .any(|note| note.contains("nothing supervises it")),
            "{:?}",
            installed.notes
        );
        // The note says what this form cannot keep: a desktop entry's
        // command line is not a shell, so there is nowhere to send the
        // daemon's own streams.
        assert!(
            installed
                .notes
                .iter()
                .any(|note| note.contains("is not a shell")),
            "{:?}",
            installed.notes
        );
    }

    /// Installing twice leaves one file with the same text, and says so.
    #[test]
    fn install_twice_leaves_one_entry_and_the_same_text() {
        let root = machine("twice", &["run/systemd/system/.keep"]);
        let config = root.join("config");
        let user = Linux::at(root, config, 1000, "u", Tools::default());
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

    /// A stop on a form nothing supervises is a sentence, not a silent
    /// success that claims a process was stopped.
    #[test]
    fn a_session_entry_has_no_stop() {
        let root = machine("xdg-stop", &[]);
        let user = linux_for(root, 1000);
        assert_eq!(user.form("rgy-searchd"), Backend::Xdg);
        assert!(user.stop("rgy-searchd").is_err());
        assert!(user.wait_until_inactive("rgy-searchd", Duration::from_millis(10)));
    }

    /// Void's runlevel is a symlink to a directory that is not there until
    /// the machine has booted, and the link into it is the whole of the
    /// enablement there. `create_dir_all` follows the link, finds nothing,
    /// and fails — which made `install` report a runit service that was
    /// written and not armed, on the one machine where the link *is* the
    /// arming.
    #[cfg(unix)]
    #[test]
    fn the_runlevel_link_survives_a_runlevel_that_is_a_symlink() {
        let root = machine("runit-symlink", &["etc/runit/.keep"]);
        std::fs::create_dir_all(root.join("run/runit")).unwrap();
        // `/var` is there and `/var/service` is the symlink: the parent of
        // a symlink has to exist for the symlink to be made at all, and a
        // test that skipped it failed on the machine this is about.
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

    /// A tree that was described and not stood on writes the file and runs
    /// nothing: the command would reach the real manager with a name that
    /// belongs to a temporary directory.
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

    /// The runlevel links go by their shape and not by a sequence number
    /// this tool guessed.
    ///
    /// Debian's `update-rc.d` writes `S01<name>`, RHEL's `chkconfig`
    /// writes what the header says, and a link left behind is a service
    /// that starts at boot after it was taken out. The negative control is
    /// the other half: a service whose name merely starts the same must
    /// keep its link.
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

    /// A form with no journal names the diagnostics file; the systemd form
    /// names none.
    ///
    /// The negative control is the systemd half: a file there would take
    /// the diagnostics away from `journalctl`, which is where the
    /// machine's own tools look. And a caller that named its own `--log`
    /// keeps it — the tool's default is a default, and a default does not
    /// overrule the reader.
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
            // The read-back line is the canonical quoted form, so the words
            // are taken with the reader the doctor uses rather than by
            // looking for the path inside the quoting.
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

    /// The install does NOT make the diagnostics directory: the script
    /// makes it, as the account that will own it.
    ///
    /// This is the negative control of the defect the probe found: an
    /// install run with root's rights made the directory itself, and a
    /// root-owned directory is one the daemon -- which runs as the entry's
    /// user -- can neither bind a socket in nor save its index to.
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

    /// A manager this tool writes no form for is named, and the form is the
    /// desktop session's entry.
    ///
    /// The negative control is the last case: a machine that runs dinit AND
    /// has an `/etc/init.d` from another package must not get a SysV
    /// script, because dinit never runs one -- the daemon would never start
    /// at boot, and the install would say it was registered.
    #[test]
    fn a_manager_with_no_form_here_is_named_and_falls_back() {
        for (tag, mark, pid1, manager) in [
            ("dinit-mark", "etc/dinit.d/.keep", None, "dinit"),
            ("dinit-run", "run/dinit/.keep", None, "dinit"),
            ("dinit-pid1", "", Some("dinit"), "dinit"),
            ("s6-mark", "etc/s6-rc/.keep", None, "s6"),
            ("s6-run", "run/s6/.keep", None, "s6"),
            ("s6-pid1", "", Some("s6-svscan"), "s6"),
            ("dinit-with-init-d", "etc/dinit.d/.keep", None, "dinit"),
            ("s6-with-init-d", "etc/s6-rc/.keep", None, "s6"),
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
            assert_eq!(found.form, Backend::Xdg, "{tag}");
            assert_eq!(found.manager, manager, "{tag}");
        }

        // The running supervisor wins over a mark another package left: a
        // machine that runs s6 and has OpenRC's runlevels installed is an
        // s6 machine.
        let root = machine("s6-over-openrc", &["etc/runlevels/default/.keep"]);
        assert_eq!(detect_with(&root, Some("s6-svscan")).manager, "s6");
    }

    /// The note says which manager it is, and says it whether or not this
    /// process is root.
    #[test]
    fn the_note_names_the_manager_that_has_no_form() {
        let root = machine("dinit-note", &["etc/dinit.d/.keep"]);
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
                .any(|note| note.contains("this machine runs dinit")
                    && note.contains("no service form")),
            "{:?}",
            installed.notes
        );
    }

    /// The surface the tool's other commands need, per form: the arm word
    /// is the manager's own, and the doctor prints it.
    #[test]
    fn the_arm_word_is_the_managers_own() {
        let root = machine(
            "arm-words",
            &["run/systemd/system/.keep", "etc/runlevels/default/.keep"],
        );
        let config = root.join("config");
        let user = Linux::at(
            root,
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
        let openrc = Linux::at(
            machine("arm-words-openrc", &["etc/runlevels/default/.keep"]),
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
}
