// SPDX-License-Identifier: AGPL-3.0-only

//! `rgy-autostart` — register, inspect, control, and remove the rgy search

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
    find_daemon, find_launcher, find_retrieval, home_dir, launcher_default_name, listen_of,
    mechanism_label, pipe_name, record, resolve_binary, root_of, socket_path_in,
};

/// Switch Windows console output code page to UTF-8 when attached to a console (leaves pipes raw).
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
           rgy-autostart install [--binary <path>] [--args \"<args>\"] [--name <name>] [--on-demand] [--idle-timeout <dur>] [--launcher | --launcher-only]\n  \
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
           --name <name>     the name of the entry: letters, digits, -._ (default: {default})\n  \
           --config <path>   forward a searchd.toml file to the daemon\n  \
           --root <dir>      forward a root directory to the daemon (repeatable)\n  \
           --exclude-profile <name>  forward --exclude-profile (none, minimal, developer, cloud)\n  \
           --exclude <pat>   forward an exclusion pattern (repeatable)\n  \
           --gitignore / --rgyignore / --no-symlinks / --skip-remote-fs\n  \
                             forward walk and cloud-safety flags to the daemon\n  \
           --on-demand       on Linux/systemd: activate searchd on first query via socket unit\n  \
                             (0 MB RAM at boot) and hibernate after --idle-timeout (default 15m)\n  \
           --idle-timeout <dur>  hibernate searchd after inactivity (e.g. 15m, 300s)\n  \
           --launcher        on install: register the launcher (rgxy) too, under its own name\n\
                            (Windows and Linux: XDG autostart on Linux, Task Scheduler/Run on Windows)\n\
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
    binary: Option<PathBuf>,
    args: Vec<String>,
    name: Option<String>,
    launcher: bool,
    launcher_only: bool,
    on_demand: bool,
    idle_timeout: Option<String>,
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
    // Every command below is about the user's login items, and they live in
    // the home: with `HOME` unset, `status` answered "not registered" of a
    // daemon that was registered and running (measured on Linux on 2026-12-26).
    if rgy_autostart::home_dir().is_none() {
        return Err(rgy_autostart::no_home());
    }
    match command.as_str() {
        "install" => install(&options),
        "start" => start(&options),
        "uninstall" => uninstall(&options),
        "stop" => {
            // Distinguish refused stop (3) from nothing registered (1).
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

const LAUNCHER_ONLY_NAMES_NO_DAEMON: &str =
    "--launcher-only registers no daemon, so --binary and --args name nothing";

/// Refusal message for `--all` on non-`stop` commands (refused rather than ignored).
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
            "--on-demand" => options.on_demand = true,
            "--idle-timeout" => {
                index += 1;
                let value = argv.get(index).ok_or("--idle-timeout needs a duration")?;
                options.idle_timeout = Some(value.clone());
                options.args.push("--idle-timeout".to_string());
                options.args.push(value.clone());
            }
            arg if arg.starts_with("--idle-timeout=") => {
                options.idle_timeout = arg.strip_prefix("--idle-timeout=").map(str::to_string);
                options.args.push(arg.to_string());
            }
            "--all" => options.all = true,
            "--launcher-only" => {
                options.launcher_only = true;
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
    if options.launcher_only && (options.binary.is_some() || !options.args.is_empty()) {
        return Err(format!("{LAUNCHER_ONLY_NAMES_NO_DAEMON}\n\n{}", usage()));
    }
    Ok(options)
}

/// Explicit `--name` or platform default (readers use [`rgy_autostart::daemon_entry_name`] with the record).
fn entry_name(options: &Options, platform: Platform) -> String {
    options
        .name
        .clone()
        .unwrap_or_else(|| default_name(platform).to_string())
}

/// Last recorded entry names, if present and valid.
fn recorded_entries() -> Option<record::Entries> {
    let path = record::path()?;
    record::read(&path)
}

/// Persist registered entry names so subsequent commands find custom `--name` entries.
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

    let binary = if options.launcher_only {
        None
    } else {
        Some(match options.binary.as_ref() {
            Some(path) => resolve_binary(path)?,
            None => find_daemon()?,
        })
    };
    let name = entry_name(options, platform);
    // Asked here and not where the option is read: a name that is already
    // on the machine has to stay reachable for `uninstall` and `status`.
    if let Some(given) = options.name.as_deref() {
        rgy_autostart::check_entry_name(given)?;
    }

    // Resolve paths for the daemon's account (the sudo caller on system-service backends).
    let entry_user = match platform {
        Platform::Linux => rgy_autostart::linux::Linux::detect().user,
        Platform::FreeBsd => rgy_autostart::freebsd::FreeBsd::detect().user,
        _ => rgy_autostart::process_user(),
    };
    let paths = rgy_autostart::entry_paths(&entry_user)?;
    let root = display_path(&paths.root);

    // Require an explicit persistent transport: login entries have no stdin, so stdio exits immediately with 0.
    let transport = transport(platform)
        .ok_or("this operating system has no transport to register the daemon on")?;
    let endpoint = match transport {
        Transport::UnixSocket => {
            let cache = paths.cache.clone().ok_or(
                "cannot work out where the platform keeps its cache directory: neither \
                 XDG_CACHE_HOME nor HOME is set",
            )?;
            let socket = socket_path_in(&cache);
            // Apply the same `sun_path` shortening (104B macOS / 108B Linux) as the daemon.
            let socket = rgy_proto::endpoint::socket_path(&socket).map_err(|e| e.to_string())?;
            // Only create the socket directory when installing for our own user so root doesn't own it.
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

    // Windows adds a log file (no console); macOS uses launchd; non-systemd Linux adds one in `Linux::entry_args`.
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
                Platform::Linux => install_linux(
                    &name,
                    binary,
                    &args,
                    options.on_demand,
                    options.idle_timeout.as_deref(),
                )?,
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

    let mut armed = match report.as_ref() {
        Some(report) => report.armed,
        None => true,
    };

    println!();
    println!("the retrieval daemon:");
    let retrieval = arm_the_retrieval(platform, &paths);
    print_report(&retrieval.report);
    // Only require the optional retrieval daemon to be armed when it is installed.
    if !installed_nothing(&retrieval.report) {
        armed = armed && retrieval.report.armed;
    }

    let mut launcher = rgy_autostart::Launcher::Missing;
    if options.launcher && !rgy_autostart::launcher_entry_supported(platform) {
        if options.launcher_only {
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
                        install_linux_launcher(launcher_name, &launcher_binary, &launcher_args)?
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
                if options.launcher_only {
                    return Err(format!(
                        "{reason} — nothing was registered (--launcher-only names the launcher)"
                    ));
                }
                // Missing optional launcher does not fail an already-armed daemon install.
                eprintln!("rgy-autostart: {reason}");
                eprintln!("  the daemon was registered; the launcher was not");
            }
        }
    }

    // Merge into the existing record after registering so `--launcher-only` preserves the daemon entry.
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

    Ok(ExitCode::from(rgy_autostart::install_status(
        armed, launcher,
    )))
}

/// What the retrieval daemon's arming did.
struct RetrievalArming {
    report: Report,
}

/// Register the optional `searchctl serve` retrieval daemon with explicit endpoint and index.
fn arm_the_retrieval(platform: Platform, paths: &rgy_autostart::EntryPaths) -> RetrievalArming {
    let mut notes = Vec::new();
    let binary = match find_retrieval() {
        Ok(binary) => binary,
        Err(reason) => {
            eprintln!("rgy-autostart: {reason}");
            eprintln!("  the daemon was registered; the retrieval daemon was not");
            return RetrievalArming {
                report: not_armed("the retrieval daemon was not on the machine"),
            };
        }
    };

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

    let Some(cache) = paths.cache.as_deref() else {
        return RetrievalArming {
            report: not_armed("the retrieval daemon was not on the machine"),
        };
    };
    if !the_retrieval_index_is_built(cache) {
        return RetrievalArming {
            report: not_armed(
                "the retrieval index was never built, so no retrieval daemon was armed: \
                 run `rgy sync`, then install again",
            ),
        };
    }
    let index = display_path(&cache.join("rgy"));
    let args = retrieval_args(&endpoint, &index);
    let args = match platform {
        Platform::Windows => rgy_autostart::windows_retrieval_args(
            &args,
            paths.cache.as_deref().map(std::path::Path::new),
        ),
        _ => args,
    };
    let name = retrieval_default_name(platform);
    let report = match platform {
        Platform::Windows => install_windows(name, &binary, &args),
        Platform::Linux => install_linux(name, &binary, &args, false, None),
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

/// Whether the retrieval index was built under the cache directory: the
/// store's generation pointer is there.
///
/// The daemon answers from a built index, and this tool used to arm it
/// whatever was on the disk. MEASURED on the CachyOS box on 2026-12-26,
/// on a machine where `rgy sync` had never run: the unit's
/// `searchctl serve` exited at once with "no index; run `rgy sync`
/// first" (status 2), and the unit's `Restart=on-failure` started it
/// again five seconds later — 44,278 times in two and a half days, four
/// journal lines each. A unit for a daemon that cannot answer is not an
/// armed daemon; it is a loop.
fn the_retrieval_index_is_built(cache: &std::path::Path) -> bool {
    cache
        .join("rgy")
        .join(rgy_proto::endpoint::STORE_POINTER_FILE)
        .is_file()
}

/// Arguments for `searchctl serve` (explicit endpoint/index; `--lexical` skips dense model load).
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

/// Placeholder report for an optional component that was not installed.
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

    match choose_mechanism(Platform::Windows, tool) {
        Some(Mechanism::StartupTask) => match windows::install_task(name, binary, args) {
            Ok(()) => {
                // Clean up any stale HKCU Run fallback under the same name so logon does not launch two copies of the daemon.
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
                // Fall back to HKCU Run when Task Scheduler creation fails.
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

/// Linux install delegating backend selection to [`linux::Linux`].
fn install_linux(
    name: &str,
    binary: &Path,
    args: &[String],
    on_demand: bool,
    idle_timeout: Option<&str>,
) -> Result<Report, String> {
    let machine = linux::Linux::detect();
    let installed = if on_demand {
        machine.install_on_demand(name, binary, args, idle_timeout.unwrap_or("15m"))?
    } else {
        machine.install(name, binary, args)?
    };
    Ok(Report {
        mechanism: installed.mechanism,
        artifact: Some(installed.path),
        command: installed.command,
        armed: installed.armed,
        notes: installed.notes,
    })
}

fn install_linux_launcher(name: &str, binary: &Path, args: &[String]) -> Result<Report, String> {
    let machine = linux::Linux::detect();
    let installed = machine.install_launcher(name, binary, args)?;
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
    let home = rgy_autostart::home_dir().ok_or_else(rgy_autostart::no_home)?;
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

/// Start the registered daemon (or launcher with `--launcher`).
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
    let recorded = recorded_entries();
    let name = if options.launcher {
        rgy_autostart::launcher_entry_name(recorded.as_ref(), platform)
    } else {
        rgy_autostart::daemon_entry_name(options.name.as_deref(), recorded.as_ref(), platform)
    };
    start_entry(platform, &name)?;
    Ok(ExitCode::SUCCESS)
}

/// Start a single entry by name.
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
            let home = rgy_autostart::home_dir().ok_or_else(rgy_autostart::no_home)?;
            let path = macos::plist_path_in(&home, name);
            macos::load(&path)?;
            println!("started: {name}");
            Ok(())
        }
        Platform::Unsupported => Err("autostart is not implemented here".to_string()),
    }
}

/// Stop exit status plus the registered entries that were stopped (used by `restart`).
struct StopReport {
    status: u8,
    registered: Vec<String>,
}

/// Stop registered entries and wait until their binaries can be replaced.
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

    // Run `--all` sweep after stopping registered entries via their supervisors.
    if options.all {
        println!();
        let dirs = installation_dirs(platform, &names);
        if stop_the_installation(platform, &dirs)? {
            statuses.push(2);
        }
    }

    Ok(StopReport {
        status: rgy_autostart::stop_status_of(&statuses),
        registered,
    })
}

/// Directories holding this installation's registered daemon (and Windows service) binaries.
fn installation_dirs(platform: Platform, names: &[String]) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    for name in names {
        let mut commands: Vec<Option<String>> = Vec::new();
        match platform {
            Platform::Windows => {
                if name == default_name(Platform::Windows) {
                    commands.push(windows::service_command(name));
                }
                // Check both task and Run value: both may exist with different directories.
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
                if let Some(home) = home_dir() {
                    commands.push(macos::registered_command(&home, name));
                }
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

/// Running daemon processes under `dirs` per [`rgy_autostart::is_installation_daemon`].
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

/// End every running daemon under `dirs` (including `avx2\`/`znver4\`); returns whether any remain held.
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
    // Also treat any daemon that respawned during the wait as still held.
    for (pid, image) in installation_daemons(platform, dirs) {
        println!("--all: {image} (process {pid}) is still running");
        held = true;
    }
    Ok(held)
}

/// The Windows side: ask the supervisor to end the entry, then wait for the binary the entry registered to be free.
fn stop_windows(name: &str) -> Result<Stopped, String> {
    let mut notes = Vec::new();

    // Prefer the MSI-installed Windows service under the default name.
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

    // Supervised entries wait before killing; HKCU Run has no supervisor so kill by image first.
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

/// Wait for `binary` to become replaceable, terminating processes holding it per [`rgy_autostart::free_steps`].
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
    let home = rgy_autostart::home_dir().ok_or_else(rgy_autostart::no_home)?;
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

/// Stop registered entries, then restart them only if the stop succeeded.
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

    let recorded = recorded_entries();
    let names = rgy_autostart::uninstall_targets(
        options.name.as_deref(),
        options.launcher,
        platform,
        recorded.as_ref(),
    );

    for (index, name) in names.iter().enumerate() {
        let removal = match platform {
            Platform::Windows => uninstall_windows(name)?,
            Platform::Linux => uninstall_linux(name)?,
            Platform::FreeBsd => uninstall_freebsd(name)?,
            Platform::MacOs => uninstall_macos(name)?,
            Platform::Unsupported => return Err("autostart is not implemented here".to_string()),
        };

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

/// The Windows side: the task, and the registry value that may stand in for it.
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
            failures.push(reason.clone());
            notes.push(reason);
        }
    }

    match windows::remove_run_value(name) {
        Ok(there) => {
            if there {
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
    let home = rgy_autostart::home_dir().ok_or_else(rgy_autostart::no_home)?;
    let path = macos::plist_path_in(&home, name);
    let mut notes = Vec::new();

    let mut failures: Vec<String> = Vec::new();
    // launchctl answers by label, from the session's real GUI domain and
    // not from the home this process was given, so it is asked only when
    // the plist is there in this tool's view — the same rule as the Linux
    // disable (measured on Linux on 2026-12-26: an uninstall that saw no
    // entry still disarmed the owner's).
    if macos::status(&home, name).file {
        match macos::unload(&path, name) {
            Ok(true) => notes.push("the agent was unloaded".to_string()),
            Ok(false) => notes.push("the agent was not loaded".to_string()),
            Err(reason) => {
                failures.push(reason.clone());
                notes.push(reason);
            }
        }
    } else {
        notes.push(format!(
            "the agent was not asked: there is no plist at {}",
            path.display()
        ));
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
    let recorded = recorded_entries();
    let name =
        rgy_autostart::daemon_entry_name(options.name.as_deref(), recorded.as_ref(), platform);

    println!("platform:  {}", platform.name());
    match platform {
        Platform::Windows => status_windows(&name),
        Platform::Linux => status_linux(&name),
        Platform::FreeBsd => status_freebsd(&name),
        Platform::MacOs => status_macos(&name)?,
        Platform::Unsupported => return Err("autostart is not implemented here".to_string()),
    }

    if options.name.is_none() {
        let launcher = rgy_autostart::launcher_entry_name(recorded.as_ref(), platform);
        println!();
        println!("launcher:  {launcher}");
        match platform {
            Platform::Windows => status_windows(&launcher),
            Platform::Linux => status_linux(&launcher),
            Platform::FreeBsd => status_freebsd(&launcher),
            Platform::MacOs => status_macos(&launcher)?,
            Platform::Unsupported => return Err("autostart is not implemented here".to_string()),
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether the launcher's entry is registered, on this platform.
fn launcher_registered(platform: Platform, name: &str) -> bool {
    match platform {
        Platform::Windows => windows::status(name, name).registered(),
        Platform::Linux => linux::Linux::detect()
            .config_home
            .join("autostart")
            .join(format!("{name}.desktop"))
            .is_file(),
        Platform::FreeBsd => false,
        Platform::MacOs => {
            rgy_autostart::home_dir().is_some_and(|home| macos::status(&home, name).file)
        }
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
fn status_macos(name: &str) -> Result<(), String> {
    let home = rgy_autostart::home_dir().ok_or_else(rgy_autostart::no_home)?;
    let state = macos::status(&home, name);

    println!("mechanism: launchd agent");
    if !state.file {
        println!("  state:   not registered");
        return Ok(());
    }
    println!("  plist:   {}", macos::plist_path_in(&home, name).display());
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
    Ok(())
}

/// Whether the daemon is answering, still building its first index, stopped, or unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Running {
    Up,
    /// Endpoint is not open yet, but the registered supervisor (task, Windows service, systemd unit, launchd agent) reports the daemon is running —
    Starting,
    No,
    Unknown,
}

/// Combine the live endpoint probe with the platform supervisor's state.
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

/// Whether a registered `--listen` value names the same endpoint this session queries (`Endpoint::registered()`).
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

/// Cross-platform diagnostic snapshot printed by `doctor`.
struct Diagnosis {
    daemon: Option<String>,
    daemon_where: &'static str,
    registered: bool,
    mechanism_name: &'static str,
    entry: Option<String>,
    running: Running,
    root: Option<String>,
    listen: Option<String>,
    missing_binary: Option<String>,
    tool_dir: Option<String>,
    on_path: Option<bool>,
    fix_run: Option<String>,
    log_path: Option<String>,
}

/// Report daemon binary, registration, live state, root, and `PATH` without mutating state.
fn doctor(options: &Options) -> Result<ExitCode, String> {
    let platform = detect_platform();
    if platform == Platform::Unsupported {
        return Err("autostart is not implemented on this operating system".to_string());
    }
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
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether the daemon is up, as the daemon itself says.
fn daemon_is_up() -> Option<bool> {
    let endpoint = rgy_proto::endpoint::Endpoint::registered()?;
    Some(rgy_proto::Client::connect(&endpoint).is_ok())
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
    let (daemon, daemon_where) = daemon_and_where();
    let dir = tool_dir();
    let Some(home) = home_dir() else {
        // No home: no login item can be named, and nothing true said about
        // one — the sentence names the variable the user can set.
        return Diagnosis {
            daemon,
            daemon_where,
            registered: false,
            mechanism_name: Mechanism::LaunchdAgent.name(),
            entry: None,
            running: resolve_running(daemon_is_up(), None, false),
            root: None,
            listen: None,
            missing_binary: None,
            on_path: dir.as_deref().and_then(on_path),
            tool_dir: dir,
            fix_run: Some(rgy_autostart::no_home()),
            log_path: None,
        };
    };
    let state = macos::status(&home, name);
    let command = macos::registered_command(&home, name);
    let listen = command.as_deref().and_then(listen_of);
    let matches = listen_matches_registered(listen.as_deref());
    let supervisor = macos::agent_state(name)
        .as_deref()
        .map(macos::state_is_running);
    Diagnosis {
        daemon,
        daemon_where,
        registered: state.file,
        mechanism_name: Mechanism::LaunchdAgent.name(),
        entry: Some(macos::plist_path_in(&home, name).display().to_string()),
        running: resolve_running(daemon_is_up(), supervisor, matches),
        root: command.as_deref().and_then(root_of),
        listen,
        missing_binary: missing_registered_binary(command.as_deref()),
        on_path: dir.as_deref().and_then(on_path),
        tool_dir: dir,
        fix_run: Some(format!(
            "launchctl bootstrap gui/$(id -u) {}",
            macos::plist_path_in(&home, name).display()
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

/// Locate the daemon binary in the same order as `install` (sibling, then `PATH`).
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

/// True for [`not_armed`] placeholder reports (so printing omits the dummy mechanism).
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

    /// The retrieval daemon is armed for a store that was built, and for
    /// nothing else: the pointer the store publishes is what says so.
    #[test]
    fn the_retrieval_index_is_built_when_its_pointer_is_there() {
        let cache = std::env::temp_dir().join(format!("rgy-retrieve-built-{}", std::process::id()));
        let store = cache.join("rgy");
        std::fs::create_dir_all(store.join("gen")).unwrap();
        std::fs::create_dir_all(store.join("seg")).unwrap();
        assert!(
            !the_retrieval_index_is_built(&cache),
            "opened and never built: the folders the store makes are there, and no pointer"
        );
        std::fs::write(
            store.join(rgy_proto::endpoint::STORE_POINTER_FILE),
            b"pointer",
        )
        .unwrap();
        assert!(
            the_retrieval_index_is_built(&cache),
            "built: the pointer is there"
        );
        let _ = std::fs::remove_dir_all(&cache);
    }

    use super::*;

    fn options(argv: &[&str]) -> Result<Options, String> {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        parse_options(&argv)
    }

    #[test]
    fn launcher_only_registers_the_launcher_and_no_daemon() {
        let parsed = options(&["--launcher-only"]).expect("the flag is known");
        assert!(parsed.launcher_only);
        assert!(parsed.launcher);
        assert!(parsed.binary.is_none());
        assert!(parsed.args.is_empty());
    }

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

    #[test]
    fn install_accepts_on_demand_and_idle_timeout_flags() {
        let parsed = options(&["--on-demand", "--idle-timeout", "5m"]).expect("on-demand parses");
        assert!(parsed.on_demand);
        assert_eq!(parsed.idle_timeout.as_deref(), Some("5m"));
        assert!(
            parsed
                .args
                .windows(2)
                .any(|w| w == ["--idle-timeout", "5m"])
        );

        let eq = options(&["--idle-timeout=20m"]).expect("--idle-timeout= parses");
        assert!(!eq.on_demand);
        assert_eq!(eq.idle_timeout.as_deref(), Some("20m"));
        assert!(eq.args.iter().any(|a| a == "--idle-timeout=20m"));

        assert!(options(&["--idle-timeout"]).is_err());
        let help = usage();
        assert!(help.contains("--on-demand"), "{help}");
        assert!(help.contains("--idle-timeout"), "{help}");
    }
}
