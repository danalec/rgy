// SPDX-License-Identifier: Apache-2.0

//! `rgy-autostart` — put the rgy search daemon in place at login.
//!
//! The daemon is what makes a search find the files that were created
//! while the machine was off, and that only works if the daemon is running
//! when the user logs in. This tool registers it, unregisters it, and says
//! what is registered.
//!
//! It never prompts and never asks for elevation. Registering is an
//! explicit thing the user does — running this command *is* the consent —
//! and every failure is a sentence on stderr, never a dialog.
//!
//!     rgy-autostart install
//!     rgy-autostart status
//!     rgy-autostart doctor
//!     rgy-autostart uninstall
//!
//! `install` needs nothing: the daemon is the one beside this tool, and
//! the tree it indexes is the user's home directory. Both defaults exist
//! because the alternative is a user typing a path he has to guess: the
//! release installs the two binaries side by side, and a login entry
//! starts in `C:\Windows\System32` on Windows and in `/` on macOS — so a
//! daemon that inherits the platform's login directory walks the wrong
//! tree, and says nothing about it.
//!
//! What gets registered depends on the platform:
//!
//!   * Windows — a Task Scheduler task with a logon trigger, or the
//!     `HKCU\...\Run` value when the task tool is not there. The task's
//!     command line is printed, because the task scheduler has no file
//!     form and the user is meant to see what was registered.
//!   * Linux — the form **this machine's service manager** reads, chosen
//!     from the machine and said out loud: a systemd **user** unit under
//!     `~/.config/systemd/user/`, an OpenRC or SysV script in `/etc/init.d`,
//!     a runit service in `/etc/sv` with its link in `/var/service`, or —
//!     where the manager has no user mode and this process is not root —
//!     the desktop session's own entry. See `rgy_autostart::linux`.
//!   * macOS — a launchd agent under `~/Library/LaunchAgents/`, with
//!     `RunAtLoad` and `KeepAlive`, written out as text.
//!
//! Exit codes: 0 = done, 1 = nothing was done (the reason is on stderr),
//! 2 = the entry is in a state the call could not put it in — an install
//! whose artifact was written but could not be armed (the reason is on
//! stdout, with the command that would arm it), or a stop whose binary is
//! still held. 3 = the stop was refused (the reason is on stderr): a
//! refusal is not the same answer as "there is nothing registered", and a
//! script that reads the two as one goes on to copy over a binary that is
//! still running.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rgy_autostart::freebsd;
use rgy_autostart::linux;
use rgy_autostart::macos;
use rgy_autostart::plan::{
    Mechanism, Platform, Transport, choose_mechanism, default_name, detect_platform, listen_arg,
    retrieval_default_name, transport,
};
use rgy_autostart::render::{reg_add_command_line, schtasks_command_line, windows_task_command};
use rgy_autostart::windows;
use rgy_autostart::{
    DAEMON_NAME, FreeStep, Removal, Report, Stopped, cache_dir, display_path, effective_args,
    find_daemon, find_launcher, find_retrieval, home_dir, index_of, launcher_default_name,
    listen_of, mechanism_label, pipe_name, record, resolve_binary, root_of, socket_path_in,
};

/// The console's output code page.
///
/// Windows decides how the bytes a program prints are decoded, and the
/// default is a legacy single-byte page: a path with an accent comes out
/// as `?`. The path of the daemon is exactly the kind of text that has an
/// accent in it, so the code page is switched to UTF-8 — but only when
/// there is a console at all, because a pipe wants the raw bytes. On
/// every other platform this does nothing.
mod console {
    #[cfg(windows)]
    pub fn init() {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetConsoleMode(handle: *mut c_void, mode: *mut u32) -> i32;
            fn SetConsoleOutputCP(code_page: u32) -> i32;
        }

        // The UTF-8 code page.
        const CP_UTF8: u32 = 65001;

        let mut mode = 0u32;
        let is_console =
            unsafe { GetConsoleMode(std::io::stdout().as_raw_handle(), &mut mode) } != 0;
        if is_console {
            unsafe { SetConsoleOutputCP(CP_UTF8) };
        }
    }

    #[cfg(not(windows))]
    pub fn init() {}
}

/// The usage text.
fn usage() -> String {
    format!(
        "rgy-autostart {version} — register the rgy search daemon to start at login.\n\
         \n\
         usage:\n  \
           rgy-autostart install [--binary <path>] [--args \"<args>\"] [--name <name>] [--launcher | --launcher-only]\n  \
           rgy-autostart start [--name <name>] [--launcher]\n  \
           rgy-autostart uninstall [--name <name>] [--launcher]\n  \
           rgy-autostart stop [--name <name>] [--launcher] [--all]\n  \
           rgy-autostart restart [--name <name>] [--launcher]\n  \
           rgy-autostart status [--name <name>]\n  \
           rgy-autostart doctor [--name <name>]\n\
         \n\
         options:\n  \
           --binary <path>   the daemon to start (default: the {daemon} next to this tool)\n  \
           --args \"<args>\"    arguments handed to the daemon (default: --root <your home> --listen <transport>)\n  \
           --name <name>     the name of the entry (default: {default})\n  \
           --config <path>   forward a searchd.toml file to the daemon\n  \
           --root <dir>      forward a root directory to the daemon (repeatable)\n  \
           --exclude-profile <name>  forward --exclude-profile (none, minimal, developer, cloud)\n  \
           --exclude <pat>   forward an exclusion pattern (repeatable)\n  \
           --gitignore / --rgyignore / --no-symlinks / --skip-remote-fs\n  \
                             forward walk and cloud-safety flags to the daemon\n  \
           --launcher        on install: register the launcher (rgxy) too, under its own name\n\
                            (Windows only: elsewhere the launcher is the terminal interface,\n\
                            and a login entry has no terminal to draw it in)\n\
                            on uninstall, stop, start and restart: the launcher's entry alone\n\
           --launcher-only  on install: register the launcher ALONE, and no daemon — for when\n\
                            the daemon is somebody else's (the Windows service, or a login\n\
                            entry under another name); it takes no --binary and no --args\n\
           --all            on stop: end EVERY {daemon} of this installation, not only the one\n\
                            the entry registered — any image under the directory of the binary\n\
                            the entry registered (and the Windows service's own, when there is\n\
                            one), so the tuned builds in avx2\\ and znver4\\ go too. A process\n\
                            whose image is outside those directories is never touched\n\
           -h, --help        this text\n  \
           -V, --version     the version\n\
         \n\
         The daemon is registered into your own session: no administrator,\n\
         no prompt, no dialog. Uninstalling removes what was installed --\n\
         the daemon's entry and the launcher's, when both are there.\n\
         \n\
         `install` needs nothing: the daemon is the one beside this tool,\n\
         and the tree it indexes is your home directory. `doctor` says what\n\
         is registered, whether the daemon is up, and what to do about it.\n\
         \n\
         `stop` ends what is registered and waits until its binary can be\n\
         replaced -- that is what it is for, and it says whether it is now\n\
         true. It answers 1 when there is nothing registered under that name,\n\
         and 3 when the stop itself was refused. With `--all` it also ends\n\
         every {daemon} whose image lives under this installation's directory,\n\
         at any depth -- so the tuned builds in avx2\\ and znver4\\ go too --\n\
         and it prints one line per process it ended, and says so plainly\n\
         when there was none; a daemon of another installation lives in\n\
         another directory and is never touched. `restart` is a stop and\n\
         then a start, and it starts nothing when the stop did not finish --\n\
         and it answers 1 when there was nothing to restart.\n\
         \n\
         The daemon is registered listening on a transport that has no end:\n\
         a socket on Linux and macOS, a named pipe on Windows. The daemon's\n\
         own default reads from standard input, and a login entry has no\n\
         standard input to read from: the daemon would start, index the\n\
         tree, and exit -- registered, and gone.",
        version = env!("CARGO_PKG_VERSION"),
        default = default_name(detect_platform()),
        daemon = DAEMON_NAME,
    )
}

/// What the command line said.
#[derive(Debug, Default)]
struct Options {
    /// The daemon's path.
    binary: Option<PathBuf>,
    /// The daemon's arguments.
    args: Vec<String>,
    /// The name of the entry.
    name: Option<String>,
    /// Whether the launcher is registered too.
    launcher: bool,
    /// Whether the launcher is registered ALONE: the daemon is somebody
    /// else's — the Windows service, or a login entry under another name —
    /// and a second one on the same name would only find it and leave.
    launcher_only: bool,
    /// Whether the stop ends every daemon of this installation, and not
    /// only the image the entry registered.
    all: bool,
}

fn main() -> ExitCode {
    console::init();

    let argv: Vec<String> = std::env::args().skip(1).collect();
    match run(&argv) {
        Ok(code) => code,
        Err(reason) => {
            eprintln!("rgy-autostart: {reason}");
            ExitCode::from(1)
        }
    }
}

/// Run the command. `Err` is a sentence for stderr and exit code 1.
fn run(argv: &[String]) -> Result<ExitCode, String> {
    let Some(command) = argv.first() else {
        return Err(usage());
    };

    match command.as_str() {
        "-h" | "--help" | "help" => {
            println!("{}", usage());
            return Ok(ExitCode::SUCCESS);
        }
        "-V" | "--version" => {
            println!("rgy-autostart {}", env!("CARGO_PKG_VERSION"));
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }

    let options = parse_options(&argv[1..])?;
    if options.launcher_only && command != "install" {
        return Err(format!(
            "--launcher-only is for install: it registers the launcher alone.\n\
             On uninstall, stop and restart, --launcher takes the launcher's entry alone.\n\n{}",
            usage()
        ));
    }
    if options.all && command != "stop" {
        return Err(format!("{ALL_IS_FOR_STOP}\n\n{}", usage()));
    }
    match command.as_str() {
        "install" => install(&options),
        "start" => start(&options),
        "uninstall" => uninstall(&options),
        "stop" => {
            // A stop that was refused is not a stop that found nothing: the
            // two answers have statuses of their own, and a script that
            // reads `1` as "there is nothing registered" goes on to copy
            // over a binary that is still running.
            let outcome = stop(&options).map(|report| report.status);
            let code = rgy_autostart::stop_exit_status(&outcome);
            if let Err(reason) = &outcome {
                eprintln!("rgy-autostart: {reason}");
            }
            Ok(ExitCode::from(code))
        }
        "restart" => restart(&options),
        "status" => status(&options),
        "doctor" => doctor(&options),
        other => Err(format!("unknown command `{other}`\n\n{}", usage())),
    }
}

/// The sentence that refuses the daemon's options on a call that registers
/// no daemon.
const LAUNCHER_ONLY_NAMES_NO_DAEMON: &str =
    "--launcher-only registers no daemon, so --binary and --args name nothing";

/// The sentence that refuses `--all` on a command that does not take it.
///
/// An option a command does not take is refused and not ignored: a `--all`
/// that did nothing on an install or a restart would read as an install or
/// a restart that had freed the binaries.
const ALL_IS_FOR_STOP: &str = "--all is for stop: it ends every daemon of this installation that the entry registered, and no other command takes it";

/// Read the options after the command.
fn parse_options(argv: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut index = 0;
    while index < argv.len() {
        match argv[index].as_str() {
            "--binary" => {
                index += 1;
                let value = argv.get(index).ok_or("--binary needs a path")?;
                options.binary = Some(PathBuf::from(value));
            }
            "--args" => {
                index += 1;
                let value = argv.get(index).ok_or("--args needs a value")?;
                options.args = rgy_autostart::split_args(value);
            }
            "--name" => {
                index += 1;
                let value = argv.get(index).ok_or("--name needs a name")?;
                options.name = Some(value.clone());
            }
            "--launcher" => options.launcher = true,
            "--all" => options.all = true,
            "--launcher-only" => {
                options.launcher_only = true;
                // The launcher is the half that is registered, so the flag
                // says what `--launcher` says too.
                options.launcher = true;
            }
            "--config" | "--root" | "--exclude-profile" | "--exclude" => {
                let flag = argv[index].as_str();
                index += 1;
                let value = argv
                    .get(index)
                    .ok_or_else(|| format!("{flag} needs a value"))?;
                options.args.push(flag.to_string());
                options.args.push(value.clone());
            }
            "--gitignore" | "--rgyignore" | "--no-symlinks" | "--skip-remote-fs" => {
                options.args.push(argv[index].clone());
            }
            arg if arg.starts_with("--config=")
                || arg.starts_with("--root=")
                || arg.starts_with("--exclude-profile=")
                || arg.starts_with("--exclude=") =>
            {
                options.args.push(arg.to_string());
            }
            other => return Err(format!("unknown option `{other}`\n\n{}", usage())),
        }
        index += 1;
    }
    // Both name the daemon, in whatever order they came.
    if options.launcher_only && (options.binary.is_some() || !options.args.is_empty()) {
        return Err(format!("{LAUNCHER_ONLY_NAMES_NO_DAEMON}\n\n{}", usage()));
    }
    Ok(options)
}

/// The platform's default name, or the one the user picked.
///
/// The commands that read the record use
/// [`rgy_autostart::daemon_entry_name`] instead: an entry registered
/// under a name the user picked is only findable through the record.
fn entry_name(options: &Options, platform: Platform) -> String {
    options
        .name
        .clone()
        .unwrap_or_else(|| default_name(platform).to_string())
}

/// The record of what the last install registered, if there is one.
///
/// A record that is not there, one that cannot be read and one that is
/// malformed are all the same answer: no record — and the platform's
/// default names, which is what a machine whose install was made before
/// the record existed gets.
fn recorded_entries() -> Option<record::Entries> {
    let path = record::path()?;
    record::read(&path)
}

/// Write the names down, and say where they went.
///
/// The record is what the commands that come after read: an install that
/// registered the daemon under a name the user picked has to leave a note
/// saying what it is called, or the uninstall looks for the platform's
/// default names, finds neither, says "removed: nothing" and leaves the
/// entry registered — starting the daemon at every login.
fn write_record(entries: &record::Entries) -> Result<std::path::PathBuf, String> {
    let path = record::path().ok_or("this machine has no cache directory to keep the names in")?;
    record::write(&path, entries)
        .map_err(|reason| format!("cannot write {}: {reason}", path.display()))?;
    Ok(path)
}

/// Register the daemon.
fn install(options: &Options) -> Result<ExitCode, String> {
    let platform = detect_platform();
    if platform == Platform::Unsupported {
        return Err("autostart is not implemented on this operating system".to_string());
    }

    // The daemon is the one next to this tool, or the one on the PATH.
    // The release installs the two side by side, and a user who has to
    // type the path is a user who gets it wrong — or who types the path
    // of a daemon that is not there.
    //
    // With `--launcher-only` there is no daemon to find: the daemon is
    // somebody else's — the Windows service, say — and registering a
    // second one on the same name would only register a daemon that finds
    // the first and leaves.
    let binary = if options.launcher_only {
        None
    } else {
        Some(match options.binary.as_ref() {
            Some(path) => resolve_binary(path)?,
            None => find_daemon()?,
        })
    };
    let name = entry_name(options, platform);

    // The tree the daemon indexes is always named. The daemon's own
    // default is `.`, and the directory a login entry starts in is not
    // the user's home: it is `C:\Windows\System32` on Windows and `/` on
    // macOS. A daemon that inherits that walks the wrong tree.
    // Whose paths the entry names: the daemon user's own. That is this
    // process's user on every form that runs the daemon as whoever ran the
    // tool, and the account behind `sudo` on the forms that need root to be
    // written -- an install run with root's rights for another user is the
    // case this exists for, and the measured defect is in the commit that
    // fixed it: the entry dropped to the right user and still named root's
    // tree, root's socket and root's diagnostics file.
    let entry_user = entry_user(platform);
    let paths = rgy_autostart::entry_paths(&entry_user)?;
    let root = display_path(&paths.root);

    // The transport is named too, and it has to be one with no end. The
    // daemon's own default is stdio, and a login entry has no standard
    // input to read from: the daemon reads one EOF and exits, and the
    // service is registered, started, and gone. `Restart=on-failure` does
    // not bring it back, because an exit with a zero status is not a
    // failure. A socket (unix) or a named pipe (Windows) waits for a
    // client and never sees an end of file.
    let transport = transport(platform)
        .ok_or("this operating system has no transport to register the daemon on")?;
    let endpoint = match transport {
        Transport::UnixSocket => {
            let cache = paths.cache.clone().ok_or(
                "cannot work out where the platform keeps its cache directory: neither \
                 XDG_CACHE_HOME nor HOME is set",
            )?;
            let socket = socket_path_in(&cache);
            // The socket the daemon will bind. A unix socket path is
            // short by the platform's own rules -- `sun_path` is 104
            // bytes on macOS and 108 on Linux -- and a path that does
            // not fit is a daemon that cannot start at all. The rule is
            // the protocol layer's, and the daemon shortens the same
            // path the same way: a registration that named another socket
            // would be a daemon nobody reaches.
            let socket = rgy_proto::endpoint::socket_path(&socket).map_err(|e| e.to_string())?;
            // The directory has to be there before the daemon binds the
            // socket in it: a bind on a missing directory is a daemon that
            // exits and is restarted for ever. It is made here when these
            // are this process's own paths, and by the DAEMON when they are
            // another account's: a directory root made first would be
            // root's, and the daemon could not bind in it.
            if paths.mine
                && let Some(dir) = socket.parent()
            {
                std::fs::create_dir_all(dir)
                    .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            }
            display_path(&socket)
        }
        Transport::NamedPipe => pipe_name(),
    };
    let listen = listen_arg(transport, &endpoint);

    // On Windows the daemon has no console to write a diagnostic to, so the
    // entry names the file the diagnostics go to. macOS needs nothing:
    // launchd keeps the log. Linux is answered by the machine: the systemd
    // form reads the journal, and the four forms whose manager keeps no
    // journal name the file themselves, in `Linux::entry_args`.
    let args = match platform {
        Platform::Windows => rgy_autostart::windows_daemon_args(
            &options.args,
            &root,
            &listen,
            cache_dir().as_deref(),
        ),
        _ => effective_args(&options.args, &root, &listen),
    };

    let report = match binary.as_ref() {
        Some(binary) => {
            let mut report = match platform {
                Platform::Windows => install_windows(&name, binary, &args)?,
                Platform::Linux => install_linux(&name, binary, &args)?,
                Platform::FreeBsd => install_freebsd(&name, binary, &args)?,
                Platform::MacOs => install_macos(&name, binary, &args)?,
                Platform::Unsupported => {
                    return Err("autostart is not implemented here".to_string());
                }
            };
            let effective_listen = listen_of(&report.command).unwrap_or_else(|| listen.clone());
            report
                .notes
                .push(if let Some(path) = effective_listen.strip_prefix("uds:") {
                    format!("the daemon listens on the socket {path}")
                } else if let Some(name) = effective_listen.strip_prefix("pipe:") {
                    format!("the daemon listens on the named pipe \\\\.\\pipe\\{name}")
                } else {
                    format!("the daemon listens on {effective_listen}")
                });
            Some(report)
        }
        None => {
            println!("the daemon:");
            println!(
                "  not registered (--launcher-only): somebody else's is the one on {}",
                listen_arg(transport, &endpoint)
            );
            None
        }
    };
    if let Some(report) = &report {
        print_report(report);
    }
    if !paths.mine {
        println!(
            "  the entry runs the daemon as {entry_user} and names that account's own tree and \
             cache: {} / {}",
            paths.root.display(),
            paths
                .cache
                .as_deref()
                .map(|cache| cache.display().to_string())
                .unwrap_or_else(|| "(no cache directory)".to_string()),
        );
        println!(
            "  the names this install registered are written down in THIS account's cache, so a \
             status or an uninstall run by {entry_user} uses the platform's default names; and a \
             session of {entry_user} that sets XDG_CACHE_HOME would look for the socket elsewhere \
             -- `rgy-autostart doctor` says so"
        );
    }

    // A call that registers no daemon has no daemon half to fail: the
    // launcher's is the only answer there.
    let mut armed = match report.as_ref() {
        Some(report) => report.armed,
        None => true,
    };

    // The retrieval daemon gets an entry of its own.
    //
    // The design's daemon is the one that holds the retrieval index open
    // and the change source's handles: it answers the retrieval over the
    // local socket, and it is the one the status asks. It is a daemon of
    // its own, on an endpoint of its own, and its entry is an entry of
    // its own -- an entry that shared the name daemon's would be one that
    // took the other out.
    println!();
    println!("the retrieval daemon:");
    let retrieval = arm_the_retrieval(platform, &paths);
    print_report(&retrieval.report);
    // The optional half counts only when it was there to arm. A machine
    // without `searchctl` is a machine where the daemon that WAS
    // registered is armed and working, and an exit status of "written but
    // could not arm" there is a status that makes an installer — and this
    // repository's `install.sh` is one — say the install failed when it
    // did not.
    if !installed_nothing(&retrieval.report) {
        armed = armed && retrieval.report.armed;
    }

    // The launcher is a program of its own, and it gets its own entry.
    //
    // It is **resident**: the window is there in a few milliseconds
    // because the daemon has the index warm, not because the launcher
    // built one. A launcher that started at login would pay for the
    // startup on every opening, and an opening that takes a second is
    // not a launcher.
    //
    // The endpoint is named explicitly, for the same reason the daemon's
    // root is: a login entry does not inherit the environment of the
    // session that installed it.
    let mut launcher = rgy_autostart::Launcher::Missing;
    if options.launcher && !rgy_autostart::launcher_entry_supported(platform) {
        // The daemon is registered, and the launcher has nothing to be
        // registered as here: the floating window is Windows-only, and the
        // terminal interface needs a terminal that a login entry has not.
        // The line is said out loud — a `--launcher` that did nothing
        // without saying so is a `--launcher` that lied — and the exit
        // status stays the daemon's, because the daemon was done.
        if options.launcher_only {
            // Nothing was registered at all, and the status has to say so.
            armed = false;
        }
        println!();
        println!("the launcher:");
        println!(
            "  not registered: {}",
            rgy_autostart::LAUNCHER_HAS_NO_LOGIN_ENTRY
        );
    } else if options.launcher {
        match find_launcher() {
            Ok(launcher_binary) => {
                let launcher_name = launcher_default_name(platform);
                let launcher_args = vec!["--endpoint".to_string(), listen.clone()];
                let launcher_report = match platform {
                    Platform::Windows => {
                        install_windows(launcher_name, &launcher_binary, &launcher_args)?
                    }
                    Platform::Linux => {
                        install_linux(launcher_name, &launcher_binary, &launcher_args)?
                    }
                    Platform::FreeBsd => {
                        install_freebsd(launcher_name, &launcher_binary, &launcher_args)?
                    }
                    Platform::MacOs => {
                        install_macos(launcher_name, &launcher_binary, &launcher_args)?
                    }
                    Platform::Unsupported => {
                        return Err("autostart is not implemented here".to_string());
                    }
                };
                launcher = if launcher_report.armed {
                    rgy_autostart::Launcher::Armed
                } else {
                    rgy_autostart::Launcher::NotArmed
                };
                armed = armed && launcher_report.armed;
                println!();
                println!("the launcher:");
                print_report(&launcher_report);
            }
            Err(reason) => {
                // With `--launcher-only` the launcher was the whole call:
                // not found, nothing was registered, and that is an error.
                if options.launcher_only {
                    return Err(format!(
                        "{reason} — nothing was registered (--launcher-only names the launcher)"
                    ));
                }
                // The daemon is registered already, and it is armed. A
                // launcher that is not on the machine is not a failure of
                // the daemon -- the daemon works without it, and the
                // launcher is the optional half.
                //
                // The exit status has to say what happened: one that says
                // "nothing was done" when the daemon was done is an exit
                // status that lies, and a script that reads it would take
                // the daemon back out.
                eprintln!("rgy-autostart: {reason}");
                eprintln!("  the daemon was registered; the launcher was not");
            }
        }
    }

    // The names this install registered are written down, so that the
    // commands that come after can find them. An entry registered under a
    // name the user picked is invisible to an uninstall that only knows
    // the platform's default names: it finds neither, says "removed:
    // nothing" and leaves the entry registered — starting the daemon at
    // every login.
    //
    // The record is written **after** the registration, and not before: a
    // record that names an entry the install did not register sends the
    // uninstall after something that is not there. And it names only
    // what was registered: the launcher is in it when the launcher was
    // registered, and it is not when the platform has no launcher entry
    // or the launcher was not on the machine.
    // It starts from what the record already says, and not from nothing:
    // `--launcher-only` registers the launcher and nothing else, and a
    // record written from an empty one would drop the daemon's line — the
    // line the uninstall needs to find the entry an earlier install put
    // there. An install registers what it registers; the rest of the
    // record is the machine's, not this run's.
    let registered_daemon = report.as_ref().map(|_| name.as_str());
    let registered_launcher =
        (launcher != rgy_autostart::Launcher::Missing).then(|| launcher_default_name(platform));
    let entries = recorded_entries()
        .unwrap_or_default()
        .after_install(registered_daemon, registered_launcher);
    match write_record(&entries) {
        Ok(path) => println!("recorded: {}", path.display()),
        Err(reason) => eprintln!("rgy-autostart: the names were not written down: {reason}"),
    }

    // 2 says what happened without dressing it up: the entry is written,
    // the platform could not arm it, and the note says how.
    Ok(ExitCode::from(rgy_autostart::install_status(
        armed, launcher,
    )))
}

/// The account an entry runs the daemon as.
fn entry_user(platform: Platform) -> String {
    match platform {
        Platform::Linux => rgy_autostart::linux::Linux::detect().user,
        Platform::FreeBsd => rgy_autostart::freebsd::FreeBsd::detect().user,
        _ => rgy_autostart::process_user(),
    }
}

/// What the retrieval daemon's arming did.
struct RetrievalArming {
    report: Report,
}

/// Arm the retrieval daemon: the `searchctl` binary in its `serve` mode.
///
/// The entry names the endpoint the daemon binds and the index it serves,
/// because a login entry does not inherit the environment of the session
/// that installed it: an entry that relied on `RGY_INDEX_DIR` would find
/// a different index than the one the installer meant, and a daemon on the
/// wrong index answers questions about the wrong tree.
fn arm_the_retrieval(platform: Platform, paths: &rgy_autostart::EntryPaths) -> RetrievalArming {
    let mut notes = Vec::new();
    let binary = match find_retrieval() {
        Ok(binary) => binary,
        Err(reason) => {
            // The daemon is registered already, and it is armed. A
            // retrieval daemon that is not on the machine is not a
            // failure of the daemon: the daemon works without it, and the
            // retrieval is the optional half.
            eprintln!("rgy-autostart: {reason}");
            eprintln!("  the daemon was registered; the retrieval daemon was not");
            return RetrievalArming {
                report: not_armed("the retrieval daemon was not on the machine"),
            };
        }
    };

    // The endpoint the retrieval daemon binds, spelled the way the daemon
    // reads it. It is the retrieval daemon's own endpoint, and the
    // protocol's rule is what shortens the unix path — the daemon
    // shortens the same path the same way, and an entry that named
    // another socket would be a daemon nobody reaches.
    let endpoint = match transport(platform) {
        Some(Transport::UnixSocket) => {
            let Some(cache) = paths.cache.clone() else {
                return RetrievalArming {
                    report: not_armed("the retrieval daemon was not on the machine"),
                };
            };
            let socket = rgy_proto::endpoint::retrieval_socket_path_in(&cache);
            let socket = match rgy_proto::endpoint::socket_path(&socket) {
                Ok(socket) => socket,
                Err(e) => {
                    eprintln!("rgy-autostart: {e}");
                    return RetrievalArming {
                        report: not_armed("the retrieval daemon was not on the machine"),
                    };
                }
            };
            // The directory has to be there before the daemon binds the
            // socket in it, and it is made by whoever owns the paths: this
            // process when they are its own, and the daemon itself when the
            // entry runs it as another account.
            if paths.mine
                && let Some(dir) = socket.parent()
            {
                let _ = std::fs::create_dir_all(dir);
            }
            format!("uds:{}", display_path(&socket))
        }
        Some(Transport::NamedPipe) => {
            format!("pipe:{}", rgy_proto::endpoint::retrieval_pipe_name())
        }
        None => {
            return RetrievalArming {
                report: not_armed("the retrieval daemon was not on the machine"),
            };
        }
    };

    // The index the daemon serves, named: the same account's cache as the
    // socket, so a retrieval daemon installed with root's rights serves the
    // index that account's client reads.
    let index = match &paths.cache {
        Some(cache) => display_path(&cache.join("rgy")),
        None => String::from("."),
    };
    let name = retrieval_default_name(platform);
    // The daemon has nothing to serve before the first `rgy sync`: it says
    // so and exits with an error, and a supervisor restarts it for ever.
    // So the entry waits for the index, and an entry that an earlier
    // install wrote without one is taken out.
    if !has_retrieval_index(Path::new(&index)) {
        let mut report = not_armed("there is no retrieval index yet, so there is nothing to serve");
        report.notes.push(
            "to have it: build the index with `rgy sync --root <dir>`, then run this install again"
                .to_string(),
        );
        match remove_entry(platform, name) {
            Ok(removal) if removal.removed => report.notes.extend(removal.notes),
            Ok(_) => {}
            Err(reason) => report.notes.push(format!(
                "the entry an earlier install wrote could not be removed: {reason}"
            )),
        }
        return RetrievalArming { report };
    }
    let args = retrieval_args(&endpoint, &index);
    // On Windows the retrieval daemon's diagnostics go to a file: the task
    // scheduler starts it in the user's own session, where the console it
    // is given is a window that stays there for as long as the program
    // runs. The daemon gives that console back, and the diagnostics need
    // somewhere else to go.
    let args = match platform {
        Platform::Windows => rgy_autostart::windows_retrieval_args(
            &args,
            paths.cache.as_deref().map(std::path::Path::new),
        ),
        _ => args,
    };
    let report = match platform {
        Platform::Windows => install_windows(name, &binary, &args),
        Platform::Linux => install_linux(name, &binary, &args),
        Platform::FreeBsd => install_freebsd(name, &binary, &args),
        Platform::MacOs => install_macos(name, &binary, &args),
        Platform::Unsupported => Ok(not_armed("the retrieval daemon was not on the machine")),
    };
    let Ok(mut report) = report else {
        return RetrievalArming {
            report: not_armed("the retrieval daemon was not on the machine"),
        };
    };
    report.notes.push(format!("it listens on {endpoint}"));
    notes.push(format!("the command line:\n    {}", display_path(&binary)));
    for note in notes {
        report.notes.push(note);
    }
    RetrievalArming { report }
}

/// Whether a `rgy sync` has published a retrieval index in this directory.
///
/// The generation pointer is the last file a sync writes
/// (`rgy_store::store::Layout::pointer`), so its presence is the index's.
/// The name index of the other daemon lives in the same directory and is
/// not one.
fn has_retrieval_index(index: &Path) -> bool {
    index.join("GENERATION").is_file()
}

/// The command line the retrieval daemon's entry runs.
///
/// The endpoint and the index are NAMED, because a login entry does not
/// inherit the environment of the session that installed it: an entry
/// that relied on `RGY_INDEX_DIR` would serve a different index than the
/// one the installer meant, and a daemon on the wrong index answers
/// questions about the wrong tree.
///
/// The lexical arm is the default: the dense arm is the one behind a
/// flag, and a daemon that started with it would pay for the model's
/// ninety megabytes on every login for a reader who never asked.
fn retrieval_args(endpoint: &str, index: &str) -> Vec<String> {
    vec![
        String::from("serve"),
        String::from("--listen"),
        endpoint.to_string(),
        String::from("--index"),
        index.to_string(),
        String::from("--lexical"),
    ]
}

/// What an install did when the thing it was arming was not there.
///
/// The report says it was not armed, and says why: a report that says
/// "not armed" with no reason is a report the reader cannot act on.
fn not_armed(reason: &str) -> Report {
    Report {
        mechanism: Mechanism::StartupTask,
        artifact: None,
        command: String::new(),
        armed: false,
        notes: vec![reason.to_string()],
    }
}

/// The Windows side: the task scheduler, or the registry as a fallback.
fn install_windows(name: &str, binary: &Path, args: &[String]) -> Result<Report, String> {
    let tool = windows::startup_task_tool_available();
    let command = windows_task_command(binary, args);
    let mut notes = Vec::new();

    // The decision is the pure one: the task scheduler first, and the
    // registry only when it is not there.
    match choose_mechanism(Platform::Windows, tool) {
        Some(Mechanism::StartupTask) => match windows::install_task(name, binary, args) {
            Ok(()) => {
                // Clean up any stale HKCU Run fallback under the same name so
                // logon does not launch two copies of the daemon.
                let _ = windows::remove_run_value(name);
                notes.push(format!(
                    "the task's command line:\n    {}",
                    schtasks_command_line(binary, args, name)
                ));
                notes.push(
                    "the task runs at logon, with your own rights and no elevation".to_string(),
                );
                Ok(Report {
                    mechanism: Mechanism::StartupTask,
                    artifact: None,
                    command,
                    armed: true,
                    notes,
                })
            }
            Err(reason) => {
                // The task scheduler said no. The registry value is the
                // weaker mechanism, and the tool says so rather than
                // pretending the two are the same.
                windows::install_run_value(name, binary, args).map_err(|fallback| {
                    format!("{reason}; the fallback to the HKCU Run value failed too: {fallback}")
                })?;
                notes.push(format!(
                    "the startup task could not be created ({reason}), so the weaker HKCU Run \
                     value was written instead: no Task Scheduler entry, and no restart policy"
                ));
                notes.push(format!(
                    "the value's command line:\n    {}",
                    reg_add_command_line(binary, args, name)
                ));
                Ok(Report {
                    mechanism: Mechanism::RegistryRun,
                    artifact: None,
                    command,
                    armed: true,
                    notes,
                })
            }
        },
        Some(Mechanism::RegistryRun) => {
            windows::install_run_value(name, binary, args)?;
            notes.push(
                "the task scheduler's command line is not there, so the weaker HKCU Run value was \
                 written: no Task Scheduler entry, and no restart policy"
                    .to_string(),
            );
            notes.push(format!(
                "the value's command line:\n    {}",
                reg_add_command_line(binary, args, name)
            ));
            Ok(Report {
                mechanism: Mechanism::RegistryRun,
                artifact: None,
                command,
                armed: true,
                notes,
            })
        }
        other => Err(format!("there is no Windows mechanism to use ({other:?})")),
    }
}

/// The FreeBSD side: the entry this machine's manager reads.
fn install_freebsd(name: &str, binary: &Path, args: &[String]) -> Result<Report, String> {
    let machine = freebsd::FreeBsd::detect();
    let installed = machine.install(name, binary, args)?;
    Ok(Report {
        mechanism: installed.mechanism,
        artifact: Some(installed.path),
        command: installed.command,
        armed: installed.armed,
        notes: installed.notes,
    })
}

/// The FreeBSD side: stop the entry, and wait for it to be inactive.
fn stop_freebsd(name: &str) -> Result<Stopped, String> {
    let machine = freebsd::FreeBsd::detect();
    let form = machine.form(name);
    let mut notes = Vec::new();

    if !machine.installed(name) {
        notes.push(format!(
            "there is no {} at {}",
            form.name(),
            machine.installed_path(name).display()
        ));
        return Ok(Stopped {
            mechanism: form.mechanism(),
            registered: false,
            free: true,
            notes,
        });
    }

    machine.stop(name)?;
    let free = machine.wait_until_inactive(name, freebsd::STOP_PATIENCE);
    notes.push(if free {
        format!("the {} is inactive", form.name())
    } else {
        format!("the {} is still active after the wait", form.name())
    });
    Ok(Stopped {
        mechanism: form.mechanism(),
        registered: true,
        free,
        notes,
    })
}

/// The FreeBSD side: stop the entry, disarm it, and take the file away.
fn uninstall_freebsd(name: &str) -> Result<Removal, String> {
    let machine = freebsd::FreeBsd::detect();
    let form = machine.form(name);
    let path = machine.installed_path(name);
    let mut notes = Vec::new();

    let removed = machine.remove(name)?;
    notes.push(if removed {
        format!("the {} is gone: {}", form.name(), path.display())
    } else {
        format!("there was no {} at {}", form.name(), path.display())
    });

    Ok(Removal {
        mechanism: form.mechanism(),
        removed,
        notes,
    })
}

/// The FreeBSD side.
fn status_freebsd(name: &str) {
    let machine = freebsd::FreeBsd::detect();
    let form = machine.form(name);
    let state = machine.status(name);

    println!("mechanism: {}", form.name());
    println!("  manager: {}", machine.detected.manager());
    if !state.file {
        println!("  state:   not registered");
        return;
    }
    println!("  file:    {}", machine.installed_path(name).display());
    if let Some(command) = machine.registered_command(name) {
        println!("  command: {command}");
    }
    if form.supervises() {
        println!(
            "  enabled: {}",
            state.enabled.as_deref().unwrap_or("unknown")
        );
        println!(
            "  active:  {}",
            state.active.as_deref().unwrap_or("unknown")
        );
    } else {
        println!("  enabled: nothing to enable: the session runs it at login");
        println!("  active:  not watched: nothing supervises it");
    }
}

/// The FreeBSD side.
fn diagnose_freebsd(name: &str) -> Diagnosis {
    let machine = freebsd::FreeBsd::detect();
    let form = machine.form(name);
    let state = machine.status(name);
    let command = machine.registered_command(name);
    let listen = command.as_deref().and_then(listen_of);
    let matches = listen_matches_registered(listen.as_deref());
    let supervisor = state.active.as_deref().map(|active| active == "yes");
    let (daemon, daemon_where) = daemon_and_where();
    let dir = tool_dir();
    Diagnosis {
        daemon,
        daemon_where,
        registered: state.file,
        mechanism_name: form.name(),
        entry: Some(machine.installed_path(name).display().to_string()),
        running: resolve_running(daemon_is_up(), supervisor, matches),
        root: command.as_deref().and_then(root_of),
        listen,
        missing_binary: missing_registered_binary(command.as_deref()),
        on_path: dir.as_deref().and_then(on_path),
        tool_dir: dir,
        fix_run: Some(machine.arm_command(name)),
        log_path: None,
    }
}

/// The Linux side: the entry this machine's service manager reads.
///
/// Which manager that is belongs to the machine and not to the platform
/// — a box with OpenRC has no user manager to arm — so the choice and the
/// words it takes are [`linux::Linux`]'s, and this is the report.
fn install_linux(name: &str, binary: &Path, args: &[String]) -> Result<Report, String> {
    let machine = linux::Linux::detect();
    let installed = machine.install(name, binary, args)?;
    Ok(Report {
        mechanism: installed.mechanism,
        artifact: Some(installed.path),
        command: installed.command,
        armed: installed.armed,
        notes: installed.notes,
    })
}

/// The macOS side: a launchd agent.
fn install_macos(name: &str, binary: &Path, args: &[String]) -> Result<Report, String> {
    let home = rgy_autostart::home_dir();
    let path = macos::plist_path_in(&home, name);

    let changed = macos::write_plist(&home, name, binary, args)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;

    let mut notes = vec![if changed {
        "the plist was written".to_string()
    } else {
        "the plist was already there and says the same thing".to_string()
    }];

    let armed = match macos::load(&path) {
        Ok(_) => {
            notes.push("loaded into your session with launchctl".to_string());
            true
        }
        Err(reason) => {
            notes.push(format!(
                "the plist is written but could not be loaded: {reason}"
            ));
            notes.push(format!(
                "load it by hand with: launchctl bootstrap gui/$(id -u) {}",
                path.display()
            ));
            false
        }
    };

    let command =
        macos::registered_command(&home, name).unwrap_or_else(|| binary.display().to_string());

    Ok(Report {
        mechanism: Mechanism::LaunchdAgent,
        artifact: Some(path),
        command,
        armed,
        notes,
    })
}

/// Start the registered daemon in this session.
///
/// `--launcher` starts the launcher's entry instead of the daemon's. The
/// launcher's `>daemon` does not come through here — it registers with
/// `install` and asks the platform to run the entry as a library call — so
/// this is the one place a start names the launcher, and it is what a
/// deployment that has just replaced `rgxy.exe` needs to bring the window
/// back.
fn start(options: &Options) -> Result<ExitCode, String> {
    let platform = detect_platform();
    if platform == Platform::Unsupported {
        return Err("autostart is not implemented on this operating system".to_string());
    }
    if options.launcher && !rgy_autostart::launcher_entry_supported(platform) {
        return Err(format!(
            "there is no launcher entry to start here: {}",
            rgy_autostart::LAUNCHER_HAS_NO_LOGIN_ENTRY
        ));
    }
    // The record is what says which entry the install registered: a name the
    // user picked is only findable through it, so a `start` after
    // `install --name X` has to start X and not the platform's default.
    let recorded = recorded_entries();
    let name = if options.launcher {
        rgy_autostart::launcher_entry_name(recorded.as_ref(), platform)
    } else {
        rgy_autostart::daemon_entry_name(options.name.as_deref(), recorded.as_ref(), platform)
    };
    start_entry(platform, &name)?;
    Ok(ExitCode::SUCCESS)
}

/// Start one entry, whatever its name.
///
/// A restart starts what its stop stopped, and a stop may have taken down
/// two entries; so the work is done per entry here, and `start` is the
/// one-entry case of it.
fn start_entry(platform: Platform, name: &str) -> Result<(), String> {
    match platform {
        Platform::Windows => {
            if name == default_name(Platform::Windows)
                && let Some(svc) = windows::service_state(name)
            {
                if svc.is_active() {
                    println!("the Windows service `{name}` is already running");
                    return Ok(());
                }
                return Err(format!(
                    "the Windows service `{name}` is installed and stopped — start it as administrator: Start-Service {name}"
                ));
            }
            windows::start_registered(name, name)?;
            println!("started: {name}");
            Ok(())
        }
        Platform::Linux => {
            let machine = linux::Linux::detect();
            let form = machine.form(name);
            if !machine.installed(name) {
                return Err(format!(
                    "there is no {} to start at {}: rgy-autostart install writes one",
                    form.name(),
                    machine.installed_path(name).display()
                ));
            }
            machine.start(name)?;
            println!("started: {name}");
            Ok(())
        }
        Platform::FreeBsd => {
            let machine = freebsd::FreeBsd::detect();
            let form = machine.form(name);
            if !machine.installed(name) {
                return Err(format!(
                    "there is no {} to start at {}: rgy-autostart install writes one",
                    form.name(),
                    machine.installed_path(name).display()
                ));
            }
            machine.start(name)?;
            println!("started: {name}");
            Ok(())
        }
        Platform::MacOs => {
            let home = rgy_autostart::home_dir();
            let path = macos::plist_path_in(&home, name);
            macos::load(&path)?;
            println!("started: {name}");
            Ok(())
        }
        Platform::Unsupported => Err("autostart is not implemented here".to_string()),
    }
}

/// What a stop did: the status, and the entries that were registered.
///
/// The names come back because a restart starts what the stop stopped: an
/// entry that was not there has nothing to start, and starting it would
/// register nothing and say "started".
struct StopReport {
    /// The exit status of the stop.
    status: u8,
    /// The entries that were registered, and are now stopped.
    registered: Vec<String>,
}

/// Stop what is registered, and say whether its binary can be replaced.
///
/// A stop is asked for one reason: so that the binary can be replaced. So
/// the answer it gives is not "the task was ended" — a task scheduler says
/// that long before the process is gone — but whether the file can be
/// written over now.
fn stop(options: &Options) -> Result<StopReport, String> {
    let platform = detect_platform();
    if platform == Platform::Unsupported {
        return Err("autostart is not implemented on this operating system".to_string());
    }
    if options.launcher && !rgy_autostart::launcher_entry_supported(platform) {
        return Err(format!(
            "there is no launcher entry to stop here: {}",
            rgy_autostart::LAUNCHER_HAS_NO_LOGIN_ENTRY
        ));
    }

    let recorded = recorded_entries();
    let names = rgy_autostart::stop_targets(
        options.name.as_deref(),
        options.launcher,
        platform,
        recorded.as_ref(),
    );
    let mut statuses = Vec::new();
    let mut registered = Vec::new();

    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            println!();
        }
        let stopped = match platform {
            Platform::Windows => stop_windows(name)?,
            Platform::Linux => stop_linux(name)?,
            Platform::FreeBsd => stop_freebsd(name)?,
            Platform::MacOs => stop_macos(name)?,
            Platform::Unsupported => return Err("autostart is not implemented here".to_string()),
        };
        println!(
            "stopped: {}",
            if stopped.registered {
                stopped.mechanism.name()
            } else {
                "nothing"
            }
        );
        for note in &stopped.notes {
            println!("  {note}");
        }
        statuses.push(rgy_autostart::stop_status(stopped.registered, stopped.free));
        if stopped.registered {
            registered.push(name.clone());
        }
    }

    // `--all` goes after the registered entries: the entry's own stop is
    // the one that knows its supervisor, and the sweep is what is left —
    // every other daemon of this installation.
    if options.all {
        println!();
        let dirs = installation_dirs(platform, &names);
        if stop_the_installation(platform, &dirs)? {
            // Something of this installation still holds a binary, and the
            // answer to "may I copy over it" is the one that must not be
            // `0`. It does not make an entry that was not registered
            // registered, and it does not undo a stop that was done.
            statuses.push(2);
        }
    }

    Ok(StopReport {
        status: rgy_autostart::stop_status_of(&statuses),
        registered,
    })
}

/// The directories this installation's daemons live in.
///
/// The directory of the binary the entry registered, and — when a Windows
/// service is installed — the service's own `BINARY_PATH_NAME` directory.
/// The two are usually the same directory, and when they are not, both
/// count: an update has to overwrite the binaries of both, and a daemon
/// left running in either one is in the way of the copy.
///
/// The rule is deliberately about **this installation**: another user's
/// install lives in another directory, so a stop that ends every daemon
/// under these directories still reaches into nobody else's session. It is
/// not "every `searchd` on the machine", and a directory that would name
/// them all is refused by [`rgy_autostart::is_installation_daemon`].
fn installation_dirs(platform: Platform, names: &[String]) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    for name in names {
        let mut commands: Vec<Option<String>> = Vec::new();
        match platform {
            Platform::Windows => {
                if name == default_name(Platform::Windows) {
                    commands.push(windows::service_command(name));
                }
                // Both, and not the first of the two: a machine can carry a
                // task and a stale `HKCU\...\Run` value at once, and the two
                // can name binaries in different directories.
                let state = windows::status(name, name);
                commands.push(state.task.clone());
                commands.push(state.run_value.clone());
            }
            Platform::Linux => {
                commands.push(linux::Linux::detect().registered_command(name));
            }
            Platform::FreeBsd => {
                commands.push(freebsd::FreeBsd::detect().registered_command(name));
            }
            Platform::MacOs => {
                commands.push(macos::registered_command(&home_dir(), name));
            }
            Platform::Unsupported => {}
        }
        for command in commands.into_iter().flatten() {
            let Some(binary) = windows::registered_binary(&command) else {
                continue;
            };
            let Some(dir) = Path::new(&binary).parent().map(display_path) else {
                continue;
            };
            if dir.is_empty() || dirs.iter().any(|known| same_path(known, &dir)) {
                continue;
            }
            dirs.push(dir);
        }
    }
    dirs
}

/// The images the platform will name, with their ids.
fn installation_images(platform: Platform) -> Vec<(u32, String)> {
    match platform {
        Platform::Windows => windows::images(),
        Platform::Linux => linux::images(),
        Platform::FreeBsd => freebsd::images(),
        Platform::MacOs => macos::images(),
        Platform::Unsupported => Vec::new(),
    }
}

/// The daemons of this installation that are running now.
///
/// The predicate is the rule ([`rgy_autostart::is_installation_daemon`]):
/// an image under one of the installation's directories, at any depth, and
/// a file that is the daemon. Nothing else is in the answer, so nothing
/// else can be ended.
fn installation_daemons(platform: Platform, dirs: &[String]) -> Vec<(u32, String)> {
    installation_images(platform)
        .into_iter()
        .filter(|(_, image)| {
            dirs.iter()
                .any(|dir| rgy_autostart::is_installation_daemon(image, dir))
        })
        .collect()
}

/// End one process, with the platform's own tool.
fn end_process(platform: Platform, pid: u32) -> Result<(), String> {
    match platform {
        Platform::Windows => windows::terminate(pid),
        _ => rgy_autostart::kill_process(pid),
    }
}

/// End every daemon of this installation, and say what was ended.
///
/// This is what `--all` adds to a stop: the registered entry's own stop
/// ends the image the entry registered, and this ends the rest of the
/// installation's daemons — the tuned builds in `avx2\` and `znver4\`, and
/// a daemon that was started by hand from the installation's directory.
///
/// It returns whether something of this installation still holds a binary
/// after the wait. The wait is the one the registered binary gets
/// ([`windows::wait_until_free`]), so the answer means the same thing in
/// both places: may the files be written over now.
fn stop_the_installation(platform: Platform, dirs: &[String]) -> Result<bool, String> {
    if dirs.is_empty() {
        println!(
            "--all: no registered entry names a binary, so there is no installation directory to look under"
        );
        return Ok(false);
    }
    for dir in dirs {
        println!("--all: every daemon under {dir}");
    }

    let daemons = installation_daemons(platform, dirs);
    if daemons.is_empty() {
        println!("--all: no daemon of this installation was running");
        return Ok(false);
    }

    for (pid, image) in &daemons {
        end_process(platform, *pid)?;
        println!("--all: ended {image} (process {pid})");
    }

    let patience = match platform {
        Platform::Windows => windows::STOP_PATIENCE,
        Platform::Linux => linux::STOP_PATIENCE,
        Platform::FreeBsd => freebsd::STOP_PATIENCE,
        Platform::MacOs => macos::STOP_PATIENCE,
        Platform::Unsupported => windows::STOP_PATIENCE,
    };
    let mut held = false;
    for (_, image) in &daemons {
        if windows::wait_until_free(Path::new(image), patience) {
            println!("--all: {image} is free to be replaced");
        } else {
            println!("--all: {image} is still held after its process was ended");
            held = true;
        }
    }
    // A daemon that came back — a supervisor that restarted it, a second
    // one that was started while this one was ending — is a binary that is
    // not free, whatever the files above say.
    for (pid, image) in installation_daemons(platform, dirs) {
        println!("--all: {image} (process {pid}) is still running");
        held = true;
    }
    Ok(held)
}

/// The Windows side: ask the supervisor to end the entry, then wait for
/// the binary the entry registered to be free.
fn stop_windows(name: &str) -> Result<Stopped, String> {
    let mut notes = Vec::new();

    // The service first, under the default name: the MSI installs one, and
    // a service owns the pipe instead of any login entry.
    if name == default_name(Platform::Windows) && windows::service_state(name).is_some() {
        let command = windows::service_command(name);
        let binary = command.as_deref().and_then(windows::registered_binary);
        let ended = windows::stop_service(name)?;
        notes.push(if ended {
            format!("the Windows service `{name}` was asked to stop")
        } else {
            format!("the Windows service `{name}` was not running")
        });
        let free = free_the_binary(binary.as_deref(), true, &mut notes)?;
        return Ok(Stopped {
            mechanism: Mechanism::WindowsService,
            registered: true,
            free,
            notes,
        });
    }

    let state = windows::status(name, name);
    let command = state.task.clone().or_else(|| state.run_value.clone());
    let binary = command.as_deref().and_then(windows::registered_binary);
    let mechanism = if state.task.is_some() {
        Mechanism::StartupTask
    } else {
        Mechanism::RegistryRun
    };

    // Whether a supervisor was asked to end the entry. It decides the
    // order the binary is freed in: a supervisor ends the process and the
    // wait is for the file to be released, while the fallback has no
    // supervisor and the image is the only thing that knows the process.
    let mut supervisor_asked = false;

    if state.task.is_some() {
        let ended = windows::end_task(name)?;
        supervisor_asked = true;
        notes.push(if ended {
            format!("the startup task `{name}` was ended")
        } else {
            format!("the startup task `{name}` was not running")
        });
    } else if state.run_value.is_some() {
        // The fallback has no supervisor to ask: a daemon it started at an
        // earlier login is a detached process, and the only thing that
        // knows it is its own image.
        notes.push(format!(
            "the HKCU Run value `{name}` has no supervisor to ask: a daemon it started is ended by its own image"
        ));
    } else {
        notes.push(format!("there is no entry named `{name}`"));
        return Ok(Stopped {
            mechanism,
            registered: false,
            free: true,
            notes,
        });
    }

    let free = free_the_binary(binary.as_deref(), supervisor_asked, &mut notes)?;
    Ok(Stopped {
        mechanism,
        registered: true,
        free,
        notes,
    })
}

/// Wait for a registered binary to be free to be replaced, and end
/// whatever still holds it.
///
/// The path is the one the entry registered, so the process that is ended
/// is the entry's own and not every daemon on the machine.
///
/// The order is the plan's ([`rgy_autostart::free_steps`]): with a
/// supervisor asked, the platform ends the process and the wait comes
/// first; with no supervisor to ask — the `HKCU\...\Run` fallback — the
/// image is looked for and ended at once, and the patience is spent
/// after, on a file that is already free.
fn free_the_binary(
    binary: Option<&str>,
    supervisor_asked: bool,
    notes: &mut Vec<String>,
) -> Result<bool, String> {
    let Some(binary) = binary else {
        notes.push("the entry names no binary, so there is nothing to wait for".to_string());
        return Ok(true);
    };
    let path = Path::new(binary);

    let mut pids: Vec<u32> = Vec::new();
    let mut ended = false;
    let mut held = false;
    for step in rgy_autostart::free_steps(supervisor_asked) {
        match step {
            FreeStep::Look => pids = windows::pids_of(path),
            FreeStep::End => {
                if pids.is_empty() {
                    if held {
                        // The file is still held and there is no process of
                        // its own to end: waiting again would gain nothing.
                        break;
                    }
                    continue;
                }
                for pid in &pids {
                    windows::terminate(*pid)?;
                    ended = true;
                    notes.push(format!(
                        "{binary} was still running; its process {pid} was ended"
                    ));
                }
            }
            FreeStep::Wait => {
                if windows::wait_until_free(path, windows::STOP_PATIENCE) {
                    notes.push(format!("{binary} is free to be replaced"));
                    return Ok(true);
                }
                held = true;
            }
        }
    }

    notes.push(if ended {
        format!("{binary} is still held after its process was ended")
    } else {
        format!("{binary} is still held by something that is not a process of its own")
    });
    Ok(false)
}

/// The Linux side: stop the entry, and wait for it to be inactive.
fn stop_linux(name: &str) -> Result<Stopped, String> {
    let machine = linux::Linux::detect();
    let form = machine.form(name);
    let mut notes = Vec::new();

    if !machine.installed(name) {
        notes.push(format!(
            "there is no {} at {}",
            form.name(),
            machine.installed_path(name).display()
        ));
        return Ok(Stopped {
            mechanism: form.mechanism(),
            registered: false,
            free: true,
            notes,
        });
    }

    machine.stop(name)?;
    let free = machine.wait_until_inactive(name, linux::STOP_PATIENCE);
    notes.push(if free {
        format!("the {} is inactive", form.name())
    } else {
        format!("the {} is still active after the wait", form.name())
    });
    Ok(Stopped {
        mechanism: form.mechanism(),
        registered: true,
        free,
        notes,
    })
}

/// The macOS side: boot the agent out, and wait for it to be unloaded.
fn stop_macos(name: &str) -> Result<Stopped, String> {
    let home = rgy_autostart::home_dir();
    let path = macos::plist_path_in(&home, name);
    let mut notes = Vec::new();

    if !macos::status(&home, name).file {
        notes.push(format!("there is no plist at {}", path.display()));
        return Ok(Stopped {
            mechanism: Mechanism::LaunchdAgent,
            registered: false,
            free: true,
            notes,
        });
    }

    let unloaded = macos::stop(&path, name)?;
    notes.push(if unloaded {
        format!("the agent `{name}` was booted out")
    } else {
        format!("the agent `{name}` was not loaded")
    });
    let free = macos::wait_until_unloaded(name, macos::STOP_PATIENCE);
    notes.push(if free {
        "the agent is not loaded".to_string()
    } else {
        "the agent is still loaded after the wait".to_string()
    });
    Ok(Stopped {
        mechanism: Mechanism::LaunchdAgent,
        registered: true,
        free,
        notes,
    })
}

/// Stop, then start what was stopped.
///
/// The start only happens when the stop finished. A binary that is still
/// held would be started again as the old one, and a restart that reported
/// success for that would be a restart that lied.
fn restart(options: &Options) -> Result<ExitCode, String> {
    let platform = detect_platform();
    if platform == Platform::Unsupported {
        return Err("autostart is not implemented on this operating system".to_string());
    }
    let report = stop(options)?;
    if report.status == 2 {
        return Err(
            "the stop did not finish: something still holds a registered binary, so nothing was started"
                .to_string(),
        );
    }
    if report.status == 1 {
        // Nothing was registered, so nothing was restarted: the status is
        // the stop's own, and the sentence says what happened. A restart
        // that answers `0` for that is a restart that restarted nothing
        // and says it did.
        println!("nothing was registered, so nothing was restarted");
        return Ok(ExitCode::from(1));
    }
    for name in &report.registered {
        start_entry(platform, name)?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Unregister the daemon.
fn uninstall(options: &Options) -> Result<ExitCode, String> {
    let platform = detect_platform();
    if platform == Platform::Unsupported {
        return Err("autostart is not implemented on this operating system".to_string());
    }

    // What goes: the entry the caller named, the launcher's entry, or
    // the entries the last install registered — which is what the record
    // is for. Without a record the platform's default names are the
    // answer, and that is what an install made before the record existed
    // gets.
    //
    // An install that registered the launcher registered two things, and
    // an uninstall that removes one of them leaves the other starting at
    // every login -- which is the way a user finds out that a tool they
    // removed is still running.
    let recorded = recorded_entries();
    let names = rgy_autostart::uninstall_targets(
        options.name.as_deref(),
        options.launcher,
        platform,
        recorded.as_ref(),
    );

    for (index, name) in names.iter().enumerate() {
        let removal = remove_entry(platform, name)?;

        if index > 0 {
            println!();
        }
        println!(
            "removed: {}",
            if removal.removed {
                removal.mechanism.name()
            } else {
                "nothing"
            }
        );
        for note in &removal.notes {
            println!("  {note}");
        }
    }

    // The record must not name an entry that is not there any more: the
    // entries that went are gone from it, and the ones that stayed are
    // still in it. A record that names a ghost sends the next uninstall
    // after something that is not there.
    if let Some(recorded) = recorded {
        let remaining = recorded.without(&names);
        if remaining != recorded
            && let Err(reason) = write_record(&remaining)
        {
            eprintln!("rgy-autostart: the record was not updated: {reason}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Take one entry out, the platform's own way.
fn remove_entry(platform: Platform, name: &str) -> Result<Removal, String> {
    match platform {
        Platform::Windows => uninstall_windows(name),
        Platform::Linux => uninstall_linux(name),
        Platform::FreeBsd => uninstall_freebsd(name),
        Platform::MacOs => uninstall_macos(name),
        Platform::Unsupported => Err("autostart is not implemented here".to_string()),
    }
}

/// The Windows side: the task, and the registry value that may stand in
/// for it.
fn uninstall_windows(name: &str) -> Result<Removal, String> {
    let mut notes = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut removed = false;
    let mut mechanism = Mechanism::StartupTask;

    match windows::remove_task(name) {
        Ok(there) => {
            removed |= there;
            notes.push(if there {
                format!("the startup task `{name}` is gone")
            } else {
                format!("there was no startup task named `{name}`")
            });
        }
        Err(reason) => {
            // The task is still there: the uninstall did not do what it
            // was asked to do.
            failures.push(reason.clone());
            notes.push(reason);
        }
    }

    match windows::remove_run_value(name) {
        Ok(there) => {
            if there {
                // The value is the only thing that was there, so it is the
                // mechanism that was removed.
                if !removed {
                    mechanism = Mechanism::RegistryRun;
                }
                removed = true;
                notes.push(format!("the HKCU Run value `{name}` is gone"));
            } else {
                notes.push(format!("there was no HKCU Run value named `{name}`"));
            }
        }
        Err(reason) => {
            failures.push(reason.clone());
            notes.push(reason);
        }
    }

    if !failures.is_empty() {
        // The uninstall did not unregister: it says so, and it says so with
        // the exit code, because a script that reads the exit code is the
        // thing that notices.
        return Err(format!(
            "the entry `{name}` is still registered: {}",
            failures.join("; ")
        ));
    }

    Ok(Removal {
        mechanism,
        removed,
        notes,
    })
}

/// The Linux side: stop the entry, disarm it, and take the file away.
fn uninstall_linux(name: &str) -> Result<Removal, String> {
    let machine = linux::Linux::detect();
    let form = machine.form(name);
    let path = machine.installed_path(name);
    let mut notes = Vec::new();

    let removed = machine.remove(name)?;
    notes.push(if removed {
        format!("the {} is gone: {}", form.name(), path.display())
    } else {
        format!("there was no {} at {}", form.name(), path.display())
    });

    Ok(Removal {
        mechanism: form.mechanism(),
        removed,
        notes,
    })
}

/// The macOS side: unload the agent, and take the plist away.
fn uninstall_macos(name: &str) -> Result<Removal, String> {
    let home = rgy_autostart::home_dir();
    let path = macos::plist_path_in(&home, name);
    let mut notes = Vec::new();

    let mut failures: Vec<String> = Vec::new();
    match macos::unload(&path, name) {
        Ok(true) => notes.push("the agent was unloaded".to_string()),
        Ok(false) => notes.push("the agent was not loaded".to_string()),
        Err(reason) => {
            // The plist goes away, but an agent that is still loaded still
            // starts with the session.
            failures.push(reason.clone());
            notes.push(reason);
        }
    }

    let removed = macos::remove_plist(&home, name)
        .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;

    notes.push(if removed {
        format!("the plist is gone: {}", path.display())
    } else {
        format!("there was no plist at {}", path.display())
    });

    if !failures.is_empty() {
        return Err(format!(
            "the agent `{name}` is still loaded: {}",
            failures.join("; ")
        ));
    }

    Ok(Removal {
        mechanism: Mechanism::LaunchdAgent,
        removed,
        notes,
    })
}

/// Say what is registered.
fn status(options: &Options) -> Result<ExitCode, String> {
    let platform = detect_platform();
    if platform == Platform::Unsupported {
        return Err("autostart is not implemented on this operating system".to_string());
    }
    // The entry the last install registered is the entry this reports
    // on: the record says what it is called, and the platform's default
    // names are the answer when there is no record.
    let recorded = recorded_entries();
    let name =
        rgy_autostart::daemon_entry_name(options.name.as_deref(), recorded.as_ref(), platform);

    println!("platform:  {}", platform.name());
    match platform {
        Platform::Windows => status_windows(&name),
        Platform::Linux => status_linux(&name),
        Platform::FreeBsd => status_freebsd(&name),
        Platform::MacOs => status_macos(&name),
        Platform::Unsupported => return Err("autostart is not implemented here".to_string()),
    }

    // The launcher is a second entry, and "is the window going to open
    // when I log in" is a question about it. The report answers both, or
    // the user is left with a window that never opens and a status that
    // says everything is fine.
    if options.name.is_none() {
        let launcher = rgy_autostart::launcher_entry_name(recorded.as_ref(), platform);
        println!();
        println!("launcher:  {launcher}");
        match platform {
            Platform::Windows => status_windows(&launcher),
            Platform::Linux => status_linux(&launcher),
            Platform::FreeBsd => status_freebsd(&launcher),
            Platform::MacOs => status_macos(&launcher),
            Platform::Unsupported => return Err("autostart is not implemented here".to_string()),
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether the launcher's entry is registered, on this platform.
fn launcher_registered(platform: Platform, name: &str) -> bool {
    match platform {
        Platform::Windows => windows::status(name, name).registered(),
        // The launcher has no login entry on Linux: it is the terminal
        // interface, and a login entry with no terminal starts nothing.
        // See `launcher_entry_supported`.
        Platform::Linux => false,
        Platform::FreeBsd => false,
        Platform::MacOs => macos::status(&rgy_autostart::home_dir(), name).file,
        Platform::Unsupported => false,
    }
}

/// The Windows side.
fn status_windows(name: &str) {
    if name == default_name(Platform::Windows)
        && let Some(svc_state) = windows::service_state(name)
    {
        println!("mechanism: Windows service");
        println!("  service: {name}");
        if let Some(cmd) = windows::service_command(name) {
            println!("  command: {cmd}");
        }
        println!(
            "  state:   {}",
            if svc_state.is_active() {
                "running"
            } else {
                "stopped"
            }
        );
        return;
    }
    let state = windows::status(name, name);
    if let Some(command) = &state.task {
        println!("mechanism: startup task");
        println!("  task:    {name}");
        println!("  command: {command}");
        println!("  state:   registered");
        println!("  the task's command line:");
        println!("    schtasks /Query /TN \"{name}\" /FO LIST /V");
        return;
    }
    if let Some(data) = &state.run_value {
        println!("mechanism: {}", mechanism_label(Mechanism::RegistryRun));
        println!("  value:   {name}");
        println!("  command: {data}");
        println!("  state:   registered");
        return;
    }
    println!("mechanism: startup task");
    println!("  state:   not registered");
}

/// The Linux side.
fn status_linux(name: &str) {
    let machine = linux::Linux::detect();
    let form = machine.form(name);
    let state = machine.status(name);

    println!("mechanism: {}", form.name());
    println!("  manager: {}", machine.manager);
    if !state.file {
        println!("  state:   not registered");
        return;
    }
    println!("  file:    {}", machine.installed_path(name).display());
    if let Some(command) = machine.registered_command(name) {
        println!("  command: {command}");
    }
    if form.supervises() {
        println!(
            "  enabled: {}",
            state.enabled.as_deref().unwrap_or("unknown")
        );
        println!(
            "  active:  {}",
            state.active.as_deref().unwrap_or("unknown")
        );
    } else {
        println!("  enabled: nothing to enable: the session runs it at login");
        println!("  active:  not watched: nothing supervises it");
    }
}

/// The macOS side.
fn status_macos(name: &str) {
    let home = rgy_autostart::home_dir();
    let state = macos::status(&home, name);

    println!("mechanism: launchd agent");
    if !state.file {
        println!("  state:   not registered");
        return;
    }
    println!("  plist:   {}", macos::plist_path(name).display());
    if let Some(command) = macos::registered_command(&home, name) {
        println!("  command: {command}");
    }
    println!(
        "  loaded:  {}",
        match state.loaded {
            Some(true) => "yes",
            Some(false) => "no",
            None => "unknown",
        }
    );
}

/// Whether the daemon is answering, still building its first index, stopped,
/// or unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Running {
    /// Answering on the registered endpoint.
    Up,
    /// Endpoint is not open yet, but the registered supervisor (task, Windows
    /// service, systemd unit, launchd agent) reports the daemon is running —
    /// typically building its initial index.
    Starting,
    /// Neither answering nor running under its supervisor.
    No,
    /// Could not be determined.
    Unknown,
}

/// Combine the live endpoint probe with the platform supervisor's state.
///
/// The endpoint probe is authoritative when the daemon answers (`Up`). When
/// the endpoint does not answer yet — e.g. during a multi-minute initial
/// index — the supervisor's state tells `Starting` from `No`, **only** when
/// the registered entry actually targets the queried endpoint (so an
/// isolated test with a different `USERNAME` or `XDG_CACHE_HOME` is never
/// confused by the machine's real daemon).
fn resolve_running(
    endpoint_up: Option<bool>,
    supervisor_running: Option<bool>,
    endpoint_matches: bool,
) -> Running {
    match endpoint_up {
        Some(true) => Running::Up,
        Some(false) => {
            if endpoint_matches && supervisor_running == Some(true) {
                Running::Starting
            } else {
                Running::No
            }
        }
        None => match supervisor_running {
            Some(true) => Running::Up,
            Some(false) => Running::No,
            None => Running::Unknown,
        },
    }
}

/// Whether a registered `--listen` value names the same endpoint this session
/// queries (`Endpoint::registered()`).
fn listen_matches_registered(listen: Option<&str>) -> bool {
    let Some(listen) = listen else {
        return false;
    };
    let Some(expected) = rgy_proto::endpoint::Endpoint::registered() else {
        return false;
    };
    let expected = expected.describe();
    #[cfg(windows)]
    {
        listen.eq_ignore_ascii_case(&expected)
    }
    #[cfg(not(windows))]
    {
        listen == expected
    }
}

/// What the doctor found, in the shape every platform answers in.
///
/// The shape is the same on the three operating systems on purpose: a
/// user who learns one of them has learned the other two, and a report
/// that changes its lines per platform is a report nobody can read at a
/// glance.
struct Diagnosis {
    /// The daemon, and where it was found.
    daemon: Option<String>,
    /// Where the daemon was found.
    daemon_where: &'static str,
    /// Whether the entry is registered.
    registered: bool,
    /// Human name of the mechanism that holds it.
    mechanism_name: &'static str,
    /// The entry's own name or path.
    entry: Option<String>,
    /// Whether the daemon is running now.
    running: Running,
    /// The tree the registered command indexes.
    root: Option<String>,
    /// The transport the registered command listens on.
    listen: Option<String>,
    /// If the registered entry points at a binary that no longer exists.
    missing_binary: Option<String>,
    /// The directory this tool is in.
    tool_dir: Option<String>,
    /// Whether that directory is on the PATH.
    on_path: Option<bool>,
    /// The command that starts the daemon, when it is registered and idle.
    fix_run: Option<String>,
    /// Where the daemon writes its startup/indexing log, when known.
    log_path: Option<String>,
}

/// Say what is where: the daemon, the entry, whether the daemon is up,
/// the tree it indexes, and the PATH.
///
/// The doctor registers nothing and changes nothing. It is the command a
/// user runs when something is not working, and a diagnostic that
/// changes the machine is not a diagnostic.
fn doctor(options: &Options) -> Result<ExitCode, String> {
    let platform = detect_platform();
    if platform == Platform::Unsupported {
        return Err("autostart is not implemented on this operating system".to_string());
    }
    // The entry the last install registered is the entry this reports
    // on: the record says what it is called, and the platform's default
    // names are the answer when there is no record.
    let recorded = recorded_entries();
    let name =
        rgy_autostart::daemon_entry_name(options.name.as_deref(), recorded.as_ref(), platform);

    let diagnosis = match platform {
        Platform::Windows => diagnose_windows(&name),
        Platform::Linux => diagnose_linux(&name),
        Platform::FreeBsd => diagnose_freebsd(&name),
        Platform::MacOs => diagnose_macos(&name),
        Platform::Unsupported => return Err("autostart is not implemented here".to_string()),
    };
    print_diagnosis(&diagnosis);

    // The launcher is a second entry, and the question it answers is
    // "why did the window not open at login". The doctor answers it.
    if options.name.is_none() {
        let launcher = rgy_autostart::launcher_entry_name(recorded.as_ref(), platform);
        let registered = launcher_registered(platform, &launcher);
        println!();
        println!("launcher:  {launcher}");
        if registered {
            println!("  state:   registered");
        } else {
            println!("  state:   not registered");
            println!("  to register it: rgy-autostart install --launcher");
        }

        // The retrieval daemon is a third entry, and one that is
        // registered and not up is the one that keeps restarting.
        let retrieval = retrieval_default_name(platform);
        let (registered, command) = retrieval_entry(platform, retrieval);
        println!();
        println!("retrieval: {retrieval}");
        if registered {
            println!("  state:   registered");
            println!(
                "  running: {}",
                match retrieval_is_up(command.as_deref()) {
                    Some(true) => "yes",
                    Some(false) => "no",
                    None => "unknown",
                }
            );
        } else {
            println!("  state:   not registered");
        }
        // The index is the one the entry names. Without an entry it is the
        // one an install would name, in the cache of the account the entry
        // would run as: under `sudo` that is not the caller's own.
        let index = command
            .as_deref()
            .and_then(index_of)
            .map(PathBuf::from)
            .or_else(|| {
                let paths = rgy_autostart::entry_paths(&entry_user(platform)).ok()?;
                Some(paths.cache?.join("rgy"))
            });
        let has_index = index.as_deref().is_some_and(has_retrieval_index);
        if !has_index {
            println!("  index:   none; build it with `rgy sync --root <dir>`");
        }
        if registered != has_index {
            println!("  fix:     rgy-autostart install");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether the daemon is up, as the daemon itself says.
fn daemon_is_up() -> Option<bool> {
    let endpoint = rgy_proto::endpoint::Endpoint::registered()?;
    Some(rgy_proto::Client::connect(&endpoint).is_ok())
}

/// Whether the retrieval daemon is up, as the daemon itself says.
///
/// It is asked on the endpoint its entry names, and on the caller's own
/// only when the entry names none.
fn retrieval_is_up(command: Option<&str>) -> Option<bool> {
    let endpoint = command
        .and_then(listen_of)
        .and_then(|listen| rgy_proto::endpoint::Endpoint::parse(&listen))
        .or_else(rgy_proto::endpoint::Endpoint::registered_retrieval)?;
    Some(rgy_proto::Client::connect(&endpoint).is_ok())
}

/// Whether the retrieval daemon's entry is registered, and its command.
fn retrieval_entry(platform: Platform, name: &str) -> (bool, Option<String>) {
    match platform {
        Platform::Windows => {
            let state = windows::status(name, name);
            (state.registered(), state.task.or(state.run_value))
        }
        Platform::Linux => {
            let machine = linux::Linux::detect();
            (machine.status(name).file, machine.registered_command(name))
        }
        Platform::FreeBsd => {
            let machine = rgy_autostart::freebsd::FreeBsd::detect();
            (machine.status(name).file, machine.registered_command(name))
        }
        Platform::MacOs => {
            let home = home_dir();
            (
                macos::status(&home, name).file,
                macos::registered_command(&home, name),
            )
        }
        Platform::Unsupported => (false, None),
    }
}

/// Check whether the executable named by a registered command exists on disk.
fn missing_registered_binary(command: Option<&str>) -> Option<String> {
    let cmd = command?;
    let bin = windows::registered_binary(cmd)?;
    if Path::new(&bin).is_file() {
        None
    } else {
        Some(bin)
    }
}

/// The Windows side.
fn diagnose_windows(name: &str) -> Diagnosis {
    let (daemon, daemon_where) = daemon_and_where();
    let dir = tool_dir();
    let endpoint_up = daemon_is_up();

    // Check the Windows service first when inspecting the default daemon name:
    // the MSI installs `rgy-searchd` as a LocalSystem service, which owns the
    // pipe instead of any per-user logon entry.
    if name == default_name(Platform::Windows)
        && let Some(svc_state) = windows::service_state(name)
    {
        let svc_cmd = windows::service_command(name);
        let svc_user = svc_cmd.as_deref().and_then(windows::service_user_of);
        let listen = svc_cmd.as_deref().and_then(listen_of).or_else(|| {
            svc_user
                .as_deref()
                .map(|u| format!("pipe:{}", rgy_proto::endpoint::pipe_name_for(u)))
        });
        let root = svc_cmd.as_deref().and_then(root_of);
        let matches = listen_matches_registered(listen.as_deref());
        let running = resolve_running(endpoint_up, Some(svc_state.is_active()), matches);
        let log_path = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .map(|p| display_path(&p.join("rgy").join("searchd.log")));
        return Diagnosis {
            daemon,
            daemon_where,
            registered: true,
            mechanism_name: "Windows service",
            entry: Some(name.to_string()),
            running,
            root,
            listen,
            missing_binary: missing_registered_binary(svc_cmd.as_deref()),
            on_path: dir.as_deref().and_then(on_path),
            tool_dir: dir,
            fix_run: Some(format!("Start-Service {name} (as administrator)")),
            log_path,
        };
    }

    let state = windows::status(name, name);
    let command = state.task.clone().or_else(|| state.run_value.clone());
    let listen = command.as_deref().and_then(listen_of);
    let matches = listen_matches_registered(listen.as_deref());
    let supervisor = state
        .task
        .as_ref()
        .and_then(|_| windows::task_status(name))
        .map(|status| windows::status_is_running(&status));
    let running = resolve_running(endpoint_up, supervisor, matches);
    let (mechanism_name, fix_run) = if state.task.is_some() {
        (
            Mechanism::StartupTask.name(),
            Some(format!("schtasks /Run /TN \"{name}\"")),
        )
    } else {
        (
            Mechanism::RegistryRun.name(),
            Some("rgy-autostart start".to_string()),
        )
    };
    let log_path = cache_dir().map(|c| display_path(&c.join("rgy").join("searchd.log")));
    Diagnosis {
        daemon,
        daemon_where,
        registered: state.registered(),
        mechanism_name,
        entry: Some(name.to_string()),
        running,
        root: command.as_deref().and_then(root_of),
        listen,
        missing_binary: missing_registered_binary(command.as_deref()),
        on_path: dir.as_deref().and_then(on_path),
        tool_dir: dir,
        fix_run,
        log_path,
    }
}

/// The Linux side.
fn diagnose_linux(name: &str) -> Diagnosis {
    let machine = linux::Linux::detect();
    let form = machine.form(name);
    let state = machine.status(name);
    let command = machine.registered_command(name);
    let listen = command.as_deref().and_then(listen_of);
    let matches = listen_matches_registered(listen.as_deref());
    let supervisor = state
        .active
        .as_deref()
        .map(|active| active == "active" || active == "yes");
    let (daemon, daemon_where) = daemon_and_where();
    let dir = tool_dir();
    Diagnosis {
        daemon,
        daemon_where,
        registered: state.file,
        mechanism_name: form.name(),
        entry: Some(machine.installed_path(name).display().to_string()),
        running: resolve_running(daemon_is_up(), supervisor, matches),
        root: command.as_deref().and_then(root_of),
        listen,
        missing_binary: missing_registered_binary(command.as_deref()),
        on_path: dir.as_deref().and_then(on_path),
        tool_dir: dir,
        fix_run: Some(machine.arm_command(name)),
        log_path: None,
    }
}

/// The macOS side.
fn diagnose_macos(name: &str) -> Diagnosis {
    let home = home_dir();
    let state = macos::status(&home, name);
    let command = macos::registered_command(&home, name);
    let listen = command.as_deref().and_then(listen_of);
    let matches = listen_matches_registered(listen.as_deref());
    let supervisor = macos::agent_state(name)
        .as_deref()
        .map(macos::state_is_running);
    let (daemon, daemon_where) = daemon_and_where();
    let dir = tool_dir();
    Diagnosis {
        daemon,
        daemon_where,
        registered: state.file,
        mechanism_name: Mechanism::LaunchdAgent.name(),
        entry: Some(macos::plist_path(name).display().to_string()),
        running: resolve_running(daemon_is_up(), supervisor, matches),
        root: command.as_deref().and_then(root_of),
        listen,
        missing_binary: missing_registered_binary(command.as_deref()),
        on_path: dir.as_deref().and_then(on_path),
        tool_dir: dir,
        fix_run: Some(format!(
            "launchctl bootstrap gui/$(id -u) {}",
            macos::plist_path(name).display()
        )),
        log_path: None,
    }
}

/// Print what the doctor found.
fn print_diagnosis(d: &Diagnosis) {
    println!("platform:   {}", detect_platform().name());
    match &d.daemon {
        Some(path) => println!("daemon:     {path} ({})", d.daemon_where),
        None => println!("daemon:     not found ({})", d.daemon_where),
    }
    if d.registered {
        println!("registered: yes ({})", d.mechanism_name);
        if let Some(entry) = &d.entry {
            println!("entry:      {entry}");
        }
    } else {
        println!("registered: no");
    }
    println!(
        "running:    {}",
        match d.running {
            Running::Up => "yes",
            Running::Starting => "starting (indexing)",
            Running::No => "no",
            Running::Unknown => "unknown",
        }
    );
    match &d.root {
        Some(root) => println!("root:       {root}"),
        None => println!("root:       unknown"),
    }
    match &d.listen {
        Some(listen) => println!("listens:    {listen}"),
        None => println!("listens:    unknown"),
    }
    if let Some(missing) = &d.missing_binary {
        println!("warning:    registered binary does not exist: {missing}");
    }
    if d.running == Running::Starting
        && let Some(log) = &d.log_path
    {
        println!("log:        {log}");
    }
    match (&d.tool_dir, d.on_path) {
        (Some(dir), Some(true)) => println!("path:       {dir} is on the PATH"),
        (Some(dir), Some(false)) => println!("path:       {dir} is not on the PATH"),
        (Some(dir), None) => println!("path:       {dir} (the PATH could not be read)"),
        (None, _) => println!("path:       unknown"),
    }

    if !d.registered || d.missing_binary.is_some() {
        println!("fix:        rgy-autostart install");
    } else if d.running == Running::No
        && let Some(command) = &d.fix_run
    {
        println!("fix:        {command}");
    }
    if d.on_path == Some(false) {
        println!(
            "fix:        open a new terminal: the PATH of this session is older than the install"
        );
    }
}

/// The daemon, and where it was found.
///
/// The two places are looked at in the order the install looks at them,
/// so the answer says the same thing the install would do.
fn daemon_and_where() -> (Option<String>, &'static str) {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join(DAEMON_NAME);
        if candidate.is_file() && rgy_autostart::is_executable(&candidate) {
            return (Some(display_path(&candidate)), "next to this tool");
        }
    }
    match find_daemon() {
        Ok(path) => (Some(display_path(&path)), "on the PATH"),
        Err(_) => (None, "neither next to this tool nor on the PATH"),
    }
}

/// The directory this tool is in.
fn tool_dir() -> Option<String> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(display_path))
}

/// Whether the directory is on the PATH of this session.
fn on_path(dir: &str) -> Option<bool> {
    let path = std::env::var_os("PATH")?;
    Some(std::env::split_paths(&path).any(|entry| same_path(&display_path(&entry), dir)))
}

/// Whether two paths are the same one.
fn same_path(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    {
        a.eq_ignore_ascii_case(b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// Whether a report is the placeholder for a thing that was not
/// installed at all.
///
/// [`not_armed`] is what the optional retrieval daemon's absence leaves,
/// and it carries a mechanism only because a report has a field for one.
/// Printing it claimed a startup task on machines that have no Task
/// Scheduler — true of every platform but Windows.
fn installed_nothing(report: &Report) -> bool {
    report.artifact.is_none() && report.command.is_empty()
}

/// Print what an install did.
fn print_report(report: &Report) {
    if installed_nothing(report) {
        println!("installed: nothing");
        for note in &report.notes {
            println!("  {note}");
        }
        return;
    }
    println!("installed: {}", mechanism_label(report.mechanism));
    if let Some(artifact) = &report.artifact {
        println!("  file:    {}", artifact.display());
    }
    println!("  command: {}", report.command);
    // The tree the daemon indexes, read out of the command that was
    // registered: one source of truth, so the two cannot disagree.
    if let Some(root) = root_of(&report.command) {
        println!("  root:    {root}");
    }
    println!("  armed:   {}", if report.armed { "yes" } else { "no" });
    for note in &report.notes {
        println!("  {note}");
    }
}

#[cfg(test)]
mod tests {
    use super::installed_nothing;
    use super::retrieval_args;

    /// A report that names no file and no command is the absence of an
    /// install, and the mechanism in it is a placeholder: printing it
    /// would claim a startup task on a machine with no Task Scheduler.
    #[test]
    fn a_report_with_nothing_in_it_says_nothing() {
        let absent = not_armed("the retrieval daemon was not on the machine");
        assert!(installed_nothing(&absent));

        let present = Report {
            mechanism: rgy_autostart::Mechanism::SystemdUserUnit,
            artifact: Some(std::path::PathBuf::from(
                "/home/u/.config/systemd/user/x.service",
            )),
            command: "\"/usr/bin/sleep\"".to_string(),
            armed: true,
            notes: Vec::new(),
        };
        assert!(!installed_nothing(&present));
    }

    /// The retrieval daemon's entry names its endpoint and its index.
    ///
    /// A login entry does not inherit the environment of the session that
    /// installed it, so an entry that relied on the environment would serve
    /// a different index than the one the installer meant.
    #[test]
    fn the_retrievals_entry_names_its_endpoint_and_its_index() {
        let args = retrieval_args("pipe:rgy-retrieve-danalec", "/home/u/.cache/rgy");
        assert_eq!(args[0], "serve", "the daemon is the serve mode");
        assert_eq!(args[1], "--listen");
        assert_eq!(
            args[2], "pipe:rgy-retrieve-danalec",
            "the endpoint is named"
        );
        assert_eq!(args[3], "--index");
        assert_eq!(args[4], "/home/u/.cache/rgy", "the index is named");
        assert_eq!(args[5], "--lexical", "the dense arm is behind a flag");
    }

    /// The name daemon's index lives in the same directory, and it is not
    /// the index the retrieval daemon serves.
    #[test]
    fn only_a_published_generation_is_a_retrieval_index() {
        let dir = std::env::temp_dir().join(format!("rgy-autostart-index-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("gen")).expect("a directory");
        std::fs::write(dir.join("0123.idx"), "names").expect("a name index");
        assert!(!has_retrieval_index(&dir), "a sync has not run yet");
        std::fs::write(dir.join("GENERATION"), "1").expect("a pointer");
        assert!(has_retrieval_index(&dir), "a sync published an index");
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    use super::*;

    fn options(argv: &[&str]) -> Result<Options, String> {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        parse_options(&argv)
    }

    /// `--launcher-only` says what `--launcher` says, and no more: the
    /// launcher is the half that is registered, and no daemon is looked for.
    #[test]
    fn launcher_only_registers_the_launcher_and_no_daemon() {
        let parsed = options(&["--launcher-only"]).expect("the flag is known");
        assert!(parsed.launcher_only);
        assert!(parsed.launcher);
        assert!(parsed.binary.is_none());
        assert!(parsed.args.is_empty());
    }

    /// The daemon's options name nothing on a call that registers no
    /// daemon, in whichever order they came. The entry's name is not the
    /// daemon's: the launcher is registered under it either way.
    #[test]
    fn the_daemons_options_are_refused_with_launcher_only() {
        for argv in [
            vec!["--launcher-only", "--binary", r"C:\rgy\searchd.exe"],
            vec!["--binary", r"C:\rgy\searchd.exe", "--launcher-only"],
            vec!["--launcher-only", "--args", "--root C:\\"],
            vec!["--args", "--root C:\\", "--launcher-only"],
        ] {
            let refused = options(&argv).expect_err("no daemon is registered");
            assert!(refused.contains(LAUNCHER_ONLY_NAMES_NO_DAEMON), "{refused}");
        }
        assert!(options(&["--launcher-only", "--name", "other"]).is_ok());
    }

    /// `--all` is stop's, and only stop's.
    ///
    /// An option a command does not take is refused with the tool's own
    /// sentence and not ignored: a `--all` that did nothing on an install
    /// or a restart would read as an install or a restart that had freed
    /// the binaries.
    #[test]
    fn all_is_refused_on_every_command_but_stop() {
        for command in [
            "install",
            "start",
            "uninstall",
            "restart",
            "status",
            "doctor",
        ] {
            let argv = vec![command.to_string(), "--all".to_string()];
            let refused = run(&argv).expect_err("only stop takes --all");
            assert!(refused.contains(ALL_IS_FOR_STOP), "{command}: {refused}");
        }
        let parsed = options(&["--all"]).expect("stop takes the flag");
        assert!(parsed.all, "the flag is read");
        assert!(!parsed.launcher_only, "and it is not the launcher's");
        assert!(!parsed.launcher);
    }

    /// The help names the flag, and says what it does not touch.
    ///
    /// A user reading the help is the one who decides to run it, so the
    /// promise that it never ends a process outside this installation's
    /// directories is part of the text and not only of the code.
    #[test]
    fn the_help_names_all_and_what_it_leaves_alone() {
        let text = usage();
        assert!(text.contains("--all"), "{text}");
        assert!(
            text.contains("never touched"),
            "the help has to say what it does not end: {text}"
        );
    }

    #[test]
    fn resolve_running_distinguishes_up_starting_and_no() {
        assert_eq!(resolve_running(Some(true), Some(false), false), Running::Up);
        assert_eq!(
            resolve_running(Some(false), Some(true), true),
            Running::Starting
        );
        // When the supervisor's endpoint does not match this session's
        // endpoint (e.g. isolated test with different USERNAME), report No.
        assert_eq!(resolve_running(Some(false), Some(true), false), Running::No);
        assert_eq!(resolve_running(Some(false), Some(false), true), Running::No);
        assert_eq!(resolve_running(Some(false), None, true), Running::No);
        assert_eq!(resolve_running(None, Some(true), false), Running::Up);
        assert_eq!(resolve_running(None, Some(false), false), Running::No);
        assert_eq!(resolve_running(None, None, false), Running::Unknown);
    }

    #[test]
    fn install_forwards_daemon_cloud_and_config_flags() {
        let parsed = options(&[
            "--config",
            "/etc/rgy/searchd.toml",
            "--root",
            "/data/docs",
            "--root",
            "/data/src",
            "--exclude-profile",
            "cloud",
            "--exclude",
            "*.tmp",
            "--gitignore",
            "--rgyignore",
            "--no-symlinks",
            "--skip-remote-fs",
        ])
        .expect("forwarded daemon flags parse");
        assert_eq!(
            parsed.args,
            vec![
                "--config",
                "/etc/rgy/searchd.toml",
                "--root",
                "/data/docs",
                "--root",
                "/data/src",
                "--exclude-profile",
                "cloud",
                "--exclude",
                "*.tmp",
                "--gitignore",
                "--rgyignore",
                "--no-symlinks",
                "--skip-remote-fs",
            ]
        );
        let args = rgy_autostart::effective_args(&parsed.args, "/home/user", "uds:/tmp/rgy.sock");
        assert_eq!(args[0], "--listen");
        assert_eq!(args[1], "uds:/tmp/rgy.sock");
        assert!(args.windows(2).any(|w| w == ["--root", "/data/docs"]));
        assert!(args.windows(2).any(|w| w == ["--root", "/data/src"]));
        assert!(!args.windows(2).any(|w| w == ["--root", "/home/user"]));
    }
}
