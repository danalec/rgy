# crates/autostart/src

## Overview
The eight library/binary sources of `rgy-autostart`: registering the rgy
search daemon to start at login, per platform. The crate root declares
`#![no_std]` with `extern crate alloc`; the decision (which platform, which
mechanism, which arguments) lives in `plan` and is portable, while the parts
that touch the machine (`render`, `linux`, `macos`, `windows`, `main`) are
behind the `std` feature. The `rgy-autostart` binary is declared in the
manifest with `required-features = ["std"]`.

The `record` module is the one that is both: the names an install registered
are portable (`Entries`, `parse`, `render`), and the file they live in is
behind the `std` feature. The record is what makes an entry registered under
a name the user picked findable: nothing else on the machine remembers what
the entry is called.

## Interface
- `[lib.rs:no_std]` — crate root `#![no_std]` and `extern crate alloc`.
- `[lib.rs:pub mod plan]`, `[lib.rs:pub mod render]`, `[lib.rs:pub mod linux]`,
  `[lib.rs:pub mod freebsd]`, `[lib.rs:pub mod macos]`,
  `[lib.rs:pub mod windows]`, `[lib.rs:pub mod record]`.
- `[lib.rs:pub use plan::{Mechanism, Platform, choose_mechanism, default_name, detect_platform, launcher_entry_supported}]`.
- `[lib.rs:DAEMON_NAME]`, `[lib.rs:LAUNCHER_NAME]`,
  `[lib.rs:LAUNCHER_HAS_NO_LOGIN_ENTRY]`, `[lib.rs:RUN_KEY]`.
- `[lib.rs:Launcher]`, `[lib.rs:Report]`, `[lib.rs:Removal]`, `[lib.rs:Stopped]`,
  `[lib.rs:FreeStep]`.
- `[lib.rs:launcher_default_name]`, `[lib.rs:uninstall_targets]`,
  `[lib.rs:install_status]`, `[lib.rs:default_args]`, `[lib.rs:effective_args]`,
  `[lib.rs:windows_daemon_args]`,
  `[lib.rs:stop_targets]``[lib.rs:stop_status]`,
  `[lib.rs:stop_status_of]`, `[lib.rs:stop_exit_status]`, `[lib.rs:STOP_FAILED]`,
  `[lib.rs:free_steps]`
  `[lib.rs:command_words]`, `[lib.rs:root_of]`, `[lib.rs:listen_of]`,
  `[lib.rs:mechanism_label]`, `[lib.rs:split_args]` — pure decisions.
- `[lib.rs:daemon_entry_name]`, `[lib.rs:launcher_entry_name]` — the name of
  an entry, given the name the user gave, the record and the platform.
- `[lib.rs:cache_dir_from]`, `[lib.rs:cache_dir]`, `[lib.rs:socket_path_in]`,
  `[lib.rs:pipe_name_for]`, `[lib.rs:pipe_name]`, `[lib.rs:home_dir]`,
  `[lib.rs:display_path]`, `[lib.rs:resolve_binary]`, `[lib.rs:find_daemon]`,
  `[lib.rs:find_launcher]`, `[lib.rs:is_executable]` — std helpers.
- `[lib.rs:pub fn home_dir]`, `[lib.rs:pub fn no_home]` — the home directory
  as an `Option`, and the sentence that says there is none.
- `[lib.rs:struct Temp]` (tests only, behind the `std` feature) — the guard
  that takes a test's folder away when it drops.
- `[record.rs:Entries]`, `[record.rs:HEADER]`, `[record.rs:FILE_NAME]`,
  `[record.rs:parse]`, `[record.rs:render]` — the record itself;
  `[record.rs:path_in]`, `[record.rs:path]`, `[record.rs:read]`,
  `[record.rs:write]` — the file it lives in.
- `[plan.rs:Platform]` (with `FreeBsd`), `[plan.rs:Mechanism]` (with
  `RcDService`), `[plan.rs:Transport]`,
  `[plan.rs:detect_platform]`, `[plan.rs:choose_mechanism]`,
  `[plan.rs:default_name]`, `[plan.rs:transport]`, `[plan.rs:listen_arg]`,
  `[plan.rs:launcher_entry_supported]`.
- `[render.rs:rc_script]`, `[render.rs:systemd_unit]`,
  `[render.rs:openrc_script]`,
  `[render.rs:runit_run]`, `[render.rs:sysv_script]` (the three take the
  diagnostics file the entry's arguments name),
  `[render.rs:xdg_desktop]`, `[render.rs:launchd_plist]`,
  `[render.rs:windows_hidden_launch]`,
  `[render.rs:windows_task_command]`, `[render.rs:windows_task_args]`,
  `[render.rs:windows_task_xml]`, `[render.rs:schtasks_command_line]`,
  `[render.rs:reg_add_command_line]`.
- `[linux.rs:Backend]`, `[linux.rs:Backend::needs_root]`,
  `[linux.rs:Backend::supervises]`, `[linux.rs:Backend::mechanism]` — the
  five Linux forms; `[linux.rs:Linux]`, `[linux.rs:Linux::detect]`,
  `[linux.rs:Linux::at]` — the machine, as this process sees it;
  `[linux.rs:Linux::install]`, `[linux.rs:Linux::remove]`,
  `[linux.rs:Linux::start]`, `[linux.rs:Linux::stop]`, `[linux.rs:Linux::arm]`,
  `[linux.rs:Linux::status]`, `[linux.rs:Linux::registered_command]`,
  `[linux.rs:Linux::arm_command]`, `[linux.rs:Linux::present]`,
  `[linux.rs:Linux::form]`, `[linux.rs:Linux::installed]`,
  `[linux.rs:Linux::entry_name]`, `[linux.rs:Linux::entry_path]`,
  `[linux.rs:Linux::render]`, `[linux.rs:Linux::runs_commands]`,
  `[linux.rs:Linux::entry_args]`;
  `[linux.rs:detect]`, `[linux.rs:choose]`, `[linux.rs:unit_name]`,
  `[linux.rs:config_home]`, `[linux.rs:fn disarm_commands]`,
  `[linux.rs:fn disarm_commands_if]`, `[linux.rs:Tools]`, `[linux.rs:State]`,
  `[linux.rs:Installed]`, `[linux.rs:STOP_PATIENCE]`;
  `[macos.rs:write_plist]`, `[macos.rs:load]`, `[macos.rs:launchctl]`,
  `[macos.rs:stop]`, `[macos.rs:wait_until_unloaded]`,
  `[macos.rs:STOP_PATIENCE]`; `[windows.rs:install_task]`,
  `[windows.rs:run_task]`, `[windows.rs:end_task]`,
  `[windows.rs:start_registered]`, `[windows.rs:install_run_value]`,
  `[windows.rs:task_command]`, `[windows.rs:ServiceState]`,
  `[windows.rs:service_state]`, `[windows.rs:stop_service]`,
  `[windows.rs:service_state_from]`, `[windows.rs:service_command]`,
  `[windows.rs:service_binary_path_from]`, `[windows.rs:service_user_of]`,
  `[windows.rs:LAUNCH_HELPER_NAME]`, `[windows.rs:launch_helper_beside]`,
  `[windows.rs:registered_binary]`, `[windows.rs:pids_of]`,
  `[windows.rs:image_is_busy]`, `[windows.rs:wait_until_free]`,
  `[windows.rs:terminate]`, `[windows.rs:STOP_PATIENCE]`.
- `[freebsd.rs:FreeBsd]`, `[freebsd.rs:FreeBsd::detect]`,
  `[freebsd.rs:FreeBsd::install]`, `[freebsd.rs:FreeBsd::remove]`,
  `[freebsd.rs:FreeBsd::start]`, `[freebsd.rs:FreeBsd::stop]`,
  `[freebsd.rs:FreeBsd::status]`, `[freebsd.rs:FreeBsd::registered_command]`,
  `[freebsd.rs:FreeBsd::arm_command]`, `[freebsd.rs:FreeBsd::present]`,
  `[freebsd.rs:FreeBsd::form]`, `[freebsd.rs:FreeBsd::installed]`,
  `[freebsd.rs:FreeBsd::installed_path]`, `[freebsd.rs:FreeBsd::render]`,
  `[freebsd.rs:FreeBsd::runs_commands]`, `[freebsd.rs:Backend]`,
  `[freebsd.rs:service_name]`, `[freebsd.rs:State]`, `[freebsd.rs:Installed]`,
  `[freebsd.rs:STOP_PATIENCE]`; `[main.rs:install_freebsd]`,
  `[main.rs:stop_freebsd]`, `[main.rs:uninstall_freebsd]`,
  `[main.rs:status_freebsd]`, `[main.rs:diagnose_freebsd]`.
- `[launch.rs:main]`, `[launch.rs:parse_args]`, `[launch.rs:resolve_target]`,
  `[launch.rs:is_allowed_binary]` — the Windows GUI-subsystem trampoline
  (`#![cfg_attr(windows, windows_subsystem = "windows")]`) that spawns
  `rgxy.exe`, `searchctl.exe`, or `searchd.exe` with `CREATE_NO_WINDOW` and
  a `KILL_ON_JOB_CLOSE` Job Object (or `--detach`), refusing all other
  executable names.
- `[main.rs:main]`, `[main.rs:run]`, `[main.rs:install]`, `[main.rs:start]`,
  `[main.rs:start_entry]`, `[main.rs:uninstall]`, `[main.rs:stop]`,
  `[main.rs:stop_windows]`, `[main.rs:stop_linux]`, `[main.rs:stop_macos]`,
  `[main.rs:free_the_binary]`, `[main.rs:restart]`, `[main.rs:status]`,
  `[main.rs:doctor]` — the CLI; `[main.rs:parse_options]` reads the options,
  `[main.rs:StopReport]` is what a stop answers with, `[main.rs:Running]` /
  `[main.rs:resolve_running]` combine endpoint and supervisor state, and
  `[main.rs:LAUNCHER_ONLY_NAMES_NO_DAEMON]` is the sentence that refuses the
  daemon's options on a call that registers none.

## Invariants
- `[lib.rs:no_std]` — `no_std` + `alloc`; `extern crate std` only behind
  `#[cfg(feature = "std")]`.
- `[lib.rs:pub fn home_dir]` — a home that is not set, or is set to nothing,
  is **no home**, and the tool says so before it touches anything:
  `[main.rs:fn run]` answers `[lib.rs:pub fn no_home]` with exit 1, and
  `--version` still answers. `home_dir` used to answer `.`, and the tool
  then answered falsely about the machine: measured on Linux on
  2026-12-26 with no `HOME`, `status` said "not registered" about a daemon
  whose unit was registered, and `doctor` said to install — both with exit
  0, both read from the folder the command ran in. On macOS the plist lives
  under the home, so every path there is taken from the `Option`.
  `[linux.rs:config_home]` falls back to `<home>/.config` by the same rule.
- `[lib.rs:struct Temp]` — a test's folder goes with the test, however the
  test ends: the guard removes it when it drops. Measured on Linux on
  2026-12-26: one run of this crate's suite with `rgxy`'s and
  `search-ui`'s left 60 folders in `/tmp` (328 → 388), and left none after
  (425 → 425).
- `[main.rs:install]` with `--launcher-only` registers the launcher ALONE:
  no daemon is looked for, none is registered, and the exit status is the
  launcher's own. It is for a daemon that is somebody else's — the Windows
  service, or a login entry under another name — where a second daemon on
  the same name would only find the first and leave. `--binary` and `--args`
  name the daemon, so they are refused with it in whichever order they
  come; the flag is `install`'s alone (`uninstall --launcher` already takes
  the launcher's entry out alone); a launcher that is not on the machine is
  then the whole call, and an error. The rule that nothing is elevated is
  this tool's: the Windows service is the one thing outside it, by the
  owner's decision of 2026-11-27.
- `[lib.rs:DAEMON_NAME]` — `searchd.exe` on Windows, `searchd` elsewhere;
  `[lib.rs:LAUNCHER_NAME]` — `rgxy.exe` / `rgxy`.
- `[lib.rs:default_args]` — the root is always explicit (`--root .` by
  default) and the transport is named, because a login entry starts in the
  platform's own directory and stdio ends.
- `[lib.rs:windows_daemon_args]` — the WINDOWS entry names the diagnostics
  file, because the daemon is a GUI application there and a GUI application
  has no console to write a diagnostic to. A user-named `--log` wins: the
  tool's default is a default, and a default does not overrule the reader.
- `[lib.rs:windows_retrieval_args]` — the RETRIEVAL daemon's Windows entry
  names the diagnostics file too, and for the same reason: the task
  scheduler starts it in the user's own session, where the console it is
  given is a window that stays there for as long as the program runs. The
  daemon gives that console back, so the diagnostics need somewhere else to
  go. A user-named `--log` wins here as well.
- `[lib.rs:effective_args]` — a user-named `--root` or `--listen` wins over the
  tool's default.
- `[linux.rs:Linux::entry_args]` — the four Linux forms that have NO journal
  name the diagnostics file, and the systemd form names none: OpenRC's
  `supervise-daemon`, a runit service with no log service, a SysV script and
  a desktop session's entry all leave the daemon's standard error nowhere a
  reader can find it, and a diagnostic nobody can read is a daemon that dies
  quietly. Measured: with the old registration the real daemon ran and
  nothing it said survived; with the file named, `searchd: rebuilding — no
  index on disk` and `searchd: unknown argument --bogus` are in it. A
  user-named `--log` wins, exactly as on Windows. The file sits beside the
  socket the daemon binds, one per entry.
- `[lib.rs:entry_paths]`, `[lib.rs:EntryPaths]`, `[lib.rs:passwd_entry]`,
  `[lib.rs:passwd_entry_in]`, `[lib.rs:process_user]`,
  `[lib.rs:daemon_user]` — whose paths an entry names. An install run by
  the person it is for needs nothing special; an install run with root's
  rights for another user names THAT account's tree, socket and diagnostics
  file, read from the passwd database. Measured before this rule: with
  `sudo` the entry dropped to the right user and still named root's tree,
  root's socket and root's diagnostics file, and the daemon could not write
  in any of them.
- `[render.rs:openrc_script]`, `[render.rs:runit_run]`,
  `[render.rs:sysv_script]` — the scripts make the diagnostics directory and
  file **as the account that will own them** (`start_pre`, `chpst -u <user>
  mkdir`, `su -s /bin/sh <user> -c ...`), and export that account's `HOME`.
  Both are load-bearing: a directory root made is one the daemon cannot bind
  a socket in or save its index to, a file root opened is one it cannot
  open, and a supervisor starts the program with ITS environment — measured
  on runit, where the daemon ran as the user and still computed its index
  under `/root/.cache`.
- `[lib.rs:entry_paths]`'s `mine` — when the paths are another account's,
  this process creates nothing in them: the daemon makes its own socket
  directory (it always did, before the bind), and the scripts make the
  diagnostics directory as the account that will own it.
- `[render.rs:openrc_script]`, `[render.rs:runit_run]`,
  `[render.rs:sysv_script]` — the scripts send the daemon's OWN streams to
  that file as well (`output_log`/`error_log`, `exec >> <log> 2>&1`,
  `>> <log> 2>&1 &`). The flag alone is not enough: it is the daemon that
  opens it, so what a program says BEFORE it gets that far — a linker
  failure, a refused argument — would be lost, and the streams also have to
  leave the caller's pipe or a caller that reads the script's output waits
  for an end that never comes.
- `[render.rs:sysv_script]` — the start looks at the process once and
  reports a daemon that died in its first second as the failure it is. A
  start that says nothing about a process that is already gone is a start
  that lies, and the install reads its exit status as "the daemon is up".
  OpenRC and runit need no such check: they supervise and restart, and what
  a crash-looping daemon says is in the diagnostics file.
- `[lib.rs:uninstall_targets]` — an uninstall removes the daemon, the
  launcher and the retrieval daemon entries together unless a name was
  given: an uninstall that leaves the retrieval daemon starting at every
  login is a daemon the user asked to have gone.
- `[main.rs:arm_the_retrieval]`, `[main.rs:retrieval_args]` — the
  retrieval daemon gets a login entry of its OWN: it is a daemon of its
  own, on an endpoint of its own, and an entry that shared the name
  daemon's would be one that took the other out. The entry NAMES its
  endpoint and its index, because a login entry does not inherit the
  environment of the session that installed it — an entry that relied on
  `RGY_INDEX_DIR` would serve a different index than the one the
  installer meant, and a daemon on the wrong index answers questions
  about the wrong tree. The lexical arm is the default: the dense arm is
  behind a flag, and a daemon that started with it would pay for the
  model's ninety megabytes on every login for a reader who never asked.
- `[windows.rs:Tool]`, `[windows.rs:tool]`, `[windows.rs:run_within]`,
  `[windows.rs:limit_for]`, `[windows.rs:read_on_a_thread]` — a platform
  tool (`schtasks`, `reg`, `sc`, `taskkill`) is spawned through one wrapper
  and given a deadline: `QUERY_LIMIT` is 10 s for a query (`/query`,
  `query`, `qc` or `/?` as the first argument) and `ACTION_LIMIT` is 30 s
  for an action, which may have to start the service that answers it
  first. `Command::output` waits as long as the tool runs, and a `reg.exe`
  held by the machine's own servicing kept the launcher's start-up waiting
  for minutes (2026-12-15) — and the launcher starts the daemon on the one
  worker that also saves its settings, so a tool that never answers there
  is a launcher that never saves again. The tool is asked whether it has
  finished every `TOOL_POLL` (20 ms); at the deadline it is killed and the
  caller reads `ErrorKind::TimedOut` as a tool that failed. Each pipe has a
  reader thread of its own — a tool that writes more than a pipe holds
  blocks until somebody reads it — and what was read by the deadline is the
  answer, so a grandchild that keeps a pipe open past the tool's own exit
  does not hold the call.
- `[lib.rs:uninstall_targets]` — an uninstall removes the daemon, the
  launcher and the retrieval daemon entries together unless a name was
  given: an uninstall that leaves the retrieval daemon starting at every
  login is a daemon the user asked to have gone. The **record** is the
  answer when there is one: the entries it names are the entries that are
  there, so an entry registered under a name the user picked is the entry
  that goes. Without a record the platform's default names are the answer
  — which is what every uninstall did before the record existed.
- `[lib.rs:stop_targets]` — a stop takes the same entries, with the launcher
  **first** (it is a client of the daemon, and a window still asking a daemon
  that is going away reports an error nobody caused) and only where the
  launcher can have an entry at all ([plan.rs:launcher_entry_supported]).
- `[lib.rs:daemon_entry_name]`, `[lib.rs:launcher_entry_name]` — a name the
  user gave wins over the record, and the record wins over the platform's
  default. The order is the same for every command that asks.
- `[record.rs:parse]`, `[record.rs:read]` — a record that is not there, one
  that cannot be read and one that is malformed are all the same answer: **no
  record**, and the platform's default names. Never an error and never a
  panic: a machine whose install was made before the record existed, or whose
  record was removed by hand, falls back to what it did before.
- `[main.rs:install]` — the record is written **after** the registration
  succeeded, and it names only what was registered: the launcher is in it when
  the launcher was registered, and out of it when the platform has no launcher
  entry or the launcher was not on the machine. A record that names an entry
  the install did not register sends the uninstall after a ghost.
- `[main.rs:uninstall]` — the record is rewritten when the uninstall took the
  entries out, so it keeps naming only what is still registered. An empty
  record is no record, and the file goes away with it.
- `[main.rs:start]` — reads the record through `[main.rs:recorded_entries]`
  and resolves the entry with `[lib.rs:daemon_entry_name]` /
  `[lib.rs:launcher_entry_name]`, so a start after `install --name X` starts
  X: the entry the install registered is the entry the start has to name, and
  the platform's default is only the answer when there is no record.
- `[lib.rs:stop_status]` — a stop answers what it is for: `0` when the entry is
  registered, stopped and its binary can be replaced, `1` when there is no
  entry under that name, `2` when something still holds the binary.
- `[lib.rs:stop_status_of]` — a held binary decides the answer, but an entry
  that is **not registered does not undo one that was stopped**: a daemon
  installed without `--launcher` answers `1` for the launcher and `0` for the
  daemon, and a script must read the `0`. The same rule
  `[lib.rs:install_status]` follows for a launcher that is not on the machine.
- `[lib.rs:stop_exit_status]` / `[lib.rs:STOP_FAILED]` — a stop that was
  **refused** answers with `3`, and not with `1`: "there is nothing
  registered" is a fact about the machine and a refusal is not, and a script
  that reads the two as one goes on to copy over a binary that is still
  running.
- `[windows.rs:image_is_busy]` / `[main.rs:free_the_binary]` — a stop is only
  finished when the **registered** binary can be written over, which is the
  condition a copy fails on. The path is the one the entry registered, so the
  process that is ended is the entry's own and never another user's daemon.
  The order of the steps is `[lib.rs:free_steps]`: with a supervisor asked
  (a Windows service, a scheduled task) the wait comes first, and with no
  supervisor to ask (the `HKCU\...\Run` fallback) the image is looked for and
  ended at once, and the patience is spent after.
- `[main.rs:restart]` — nothing is started when the stop did not finish: a
  binary that is still held would be started again as the old one. A restart
  that found nothing registered restarted nothing, and it answers the stop's
  own status (`1`) and says so.
- `[main.rs:status_linux]` — the status names the manager the machine RUNS,
  which for dinit and s6 is the manager's own name and not the form's: a
  status that says "no service manager this tool writes for" about a machine
  running s6 is not true.
- `[plan.rs:detect_platform]` — FreeBSD has an arm of its own, and the
  "anything else" arm excludes it: with the exclusion missing, the FreeBSD
  arm was a statement whose value was dropped and the function answered
  `Unsupported` — a defect only a FreeBSD build can see, and the VM is what
  caught it.
- `[freebsd.rs:service_name]` — a dashed name does not work in rc.d:
  `rc.subr` builds its variables from the service's name, and `rgy-dash`
  became `-dash_program`, which fails the start (measured). The service is
  spelled with underscores and the record keeps the logical name.
- `[render.rs:rc_script]` — the daemon runs under `daemon(8)` with the
  options measured on FreeBSD 15.1: `-f` (so a caller that reads the start's
  output is not left waiting), `-r -R 5` (restart), `-u` (the drop to the
  user -- `rc.subr`'s `command_user` did NOT drop it), `-o` (the diagnostics
  file) and `-P` (the pid `rc.subr` reads). `start_precmd` makes the
  directory and the file as the account that will own them, and the script
  exports that account's `HOME`.
- `[freebsd.rs:FreeBsd::arm]`, `[freebsd.rs:FreeBsd::remove]` — a `service
  <name> start` that refuses because the service is already running is not a
  failure, and a `stop` that refuses because it is already stopped is not one
  either: the manager is asked whether it is up.
- `[main.rs:install]` — the account whose paths the entry names is the
  module's answer on Linux AND on FreeBSD: with only the Linux arm, a
  FreeBSD entry named root's socket while everything else was the account's
  (measured on the VM).
- `[plan.rs:Mechanism]` — `WindowsService` is a mechanism nothing in this tool
  *registers*; it is named because the doctor and the stop read and end one.
- `[linux.rs:detect]`, `[linux.rs:detect_with]`, `[linux.rs:Detected]`,
  `[linux.rs:pid1_name]` — a manager this tool writes **no** service form for
  (dinit, s6) is named and the form is the desktop session's entry. Both come
  before `/etc/init.d` on purpose: a machine that runs one of them often has
  an `/etc/init.d` from another package, and a SysV script written there is
  one that manager never runs -- the daemon would never start at boot, and
  the install would say it was registered. Measured: on Debian the `s6`
  package leaves no directory mark at all (only `/usr/bin/s6-svscan`), so the
  running supervisor's own name is read as well, from `/proc/1/comm` and only
  on the real machine -- a tree a test describes is never classified by the
  host's PID 1. The running supervisor wins over a mark another package left:
  a machine that runs s6 and has OpenRC's runlevels installed is an s6
  machine.
- `[linux.rs:detect]` — **Linux is not one platform.** The form is a fact
  about the machine and not about the operating system, and it is read from
  the filesystem and not from `PATH`: `/run/systemd/system` for systemd,
  `/etc/runlevels` or `/run/openrc` for OpenRC, `/etc/runit`, `/run/runit` or
  `/etc/sv` for runit, `/etc/init.d` for SysV, and the desktop session's
  entry when none of them is there. The order is part of the rule: a Debian
  with systemd has `/etc/init.d` as well, and asking the general question
  first answers SysV on a systemd machine — a unit written into
  `~/.config/systemd/user` and never read. `[plan.rs:choose_mechanism]` has
  no Linux answer for the same reason: `None` is the honest one.
- `[linux.rs:choose]` — a form that needs root is used only when this
  process already has it. Otherwise the entry is the desktop session's, and
  the install says which manager the machine runs and what the service
  would take: nothing is elevated and nothing is asked for.
- `[linux.rs:Linux::present]`, `[linux.rs:Linux::form]` — the reading side
  asks what is *on disk*, not what this process could write, so a service
  installed under `sudo` is found by a `status` run without it. A
  `status` that asked "what could I write" would answer "the desktop
  session's entry" and report a registered OpenRC service as missing.
- `[linux.rs:Linux::runs_commands]` — the manager's tools are run only
  against the machine this process is standing on. A tree that was described
  and not stood on — the temporary root of every test — writes its file and
  runs nothing, so a test can never `rc-update add` on the machine running
  it. The filesystem half of an arming is not a command: the runit runlevel
  link is made either way.
- `[linux.rs:Linux::remove]`, `[main.rs:fn uninstall_macos]` — the manager is
  asked about an entry only when the entry's file is there in this tool's own
  view: `systemctl --user disable` and `launchctl bootout gui/<uid>/<label>`
  are answered by the session's manager, which reads the session's real paths
  and not the environment this process was given. Measured on Linux on
  2026-12-26: an uninstall run with a private HOME and XDG_CONFIG_HOME, where
  no unit file of that name existed, printed "removed: nothing" and still
  disabled the owner's real units.
- `[render.rs:read_back_command]` — each script carries its command line a
  second time, as `# rgy-command:` in one canonical form, and that comment is
  what `[linux.rs:Linux::registered_command]` reads. The form its own manager
  parses is not a form one reader can parse: OpenRC evals a quoted word list,
  runit reads a shell line and SysV passes a string through `su -c`. A
  read-back that guessed at those three would report the tree the daemon does
  not walk.
- `[linux.rs:Linux::arm]` — the enablement is the manager's own word:
  `systemctl --user enable --now`, `rc-update add` and `rc-service start`,
  the link in `/var/service` (the whole of "enable" on runit, and a
  filesystem act), `update-rc.d` or `chkconfig`. On runit the arming then
  waits for `runsv` to take the link up: `sv` talks to `supervise/`, which
  `runsv` makes when it arrives, and a `sv up` sent before it lands is an
  error about a service that is on its way.
- `[render.rs:sysv_script]` — the SysV start closes the daemon's own standard
  streams. A daemon that kept them would keep alive the pipe whatever ran the
  script is reading, and a `start` whose caller reads its output — every
  caller of this tool's — would never return: not a slow install, a hung one.
- `[linux.rs:exit_ok]` — a manager's `status` is asked for its **exit
  status** and its words are dropped. An init script's status prints a
  sentence of its own, and a `rgy-autostart status` that let it through
  printed the manager's line in the middle of its own.
- `[linux.rs:remove_tree_patiently]` — a runit removal waits for `runsv` to
  let go of the `supervise/` directory inside the service: it goes a moment
  after the link that started it, and a removal that raced it reported
  "Directory not empty" over a service that was gone.
- `[lib.rs:install_status]` — the status keeps saying what happened to the
  daemon; a missing launcher does not undo a daemon that was armed.
- `[lib.rs:RUN_KEY]` — `HKCU\...\Run`, the user's hive, never the machine's;
  nothing is elevated and nothing prompts.
- `[render.rs:windows_task_xml]` — the `<Command>` element carries the
  program **quoted**, exactly as `[render.rs:windows_task_command]` quotes
  it: the task scheduler renders the element verbatim, so a path with a
  space in it that is written bare is two words (`C:\Program` and
  `Files\rgy\searchd.exe`), and the task runs a program that is not there.
  The release installs under `C:\Program Files`, so this is the ordinary
  path.

- `[lib.rs:check_entry_name]` — an entry's name is a file's name and a unit's: ASCII letters, digits, `-`, `.` and `_`. Asked of a `--name` when it is written (`[main.rs:install]`), and never of a name that is already on the machine — `uninstall` and `status` must still find it.
- `[render.rs:systemd_word]` / `[render.rs:systemd_path]` — systemd reads `%` as a specifier and `$` as a variable inside double quotes. Measured 2026-12-26 with systemd 262's own loader: `"/opt/%h/x"` came back as `/home/danalec/x` and `"/opt/%%h/x"` as `/opt/%h/x`. So a systemd command line doubles both, and nothing else does: a dinit `command` and the `# rgy-command:` line keep `[render.rs:quote_systemd]`.
- `[render.rs:systemd_unit]` — `RestartPreventExitStatus=2`: exit 2 is "I cannot run as I was asked", and a restart is not the answer. Measured 2026-12-26: a unit whose daemon exited 2 at once was restarted 44,278 times in two and a half days.
- `[main.rs:the_retrieval_index_is_built]` — the retrieval daemon is armed only for a store that has its generation pointer; for any other the report says so and names `rgy sync`.
- `[linux.rs:runlevel_links]` — a link whose name is not text is nobody's, and not a panic. Measured 2026-12-26: the old expression answered "byte index 2 is not a char boundary".
## Side Effects
- `[main.rs:install]`, `[main.rs:uninstall]` — write/remove systemd user units,
  launchd plists, Task Scheduler tasks and `HKCU\...\Run` values.
- `[main.rs:install]`, `[main.rs:uninstall]` — the disable/stop commands of a
  removal run only for an entry whose file is there in this tool's own view
  (`[linux.rs:Linux::remove]`, `[main.rs:fn uninstall_macos]`).
- `[main.rs:install]`, `[main.rs:uninstall]` — write/rewrite the record
  (`[record.rs:write]`) under the platform's cache directory, beside the
  daemon's index; the uninstall takes the file away when nothing is left in
  it. The write is a temporary file and a rename, so a reader never sees half
  a record.
- `[windows.rs:install_task]` — wraps the login command behind `rgy-launch.exe` ([render.rs:windows_hidden_launch]) when the helper is beside the binary so Task Scheduler (`LogonType = InteractiveToken`) never opens a console or Windows Terminal window at logon; registers a per-user Task Scheduler logon task via `schtasks /Create /XML` ([render.rs:windows_task_xml]) scoped to the current user's `<UserId>` so non-elevated Windows accounts succeed with no 72-hour cutoff, no battery stop, and restart-on-failure; clears any stale `HKCU\...\Run` entry under the same name on success. `[windows.rs:registered_binary]` unwraps `rgy-launch.exe` (and optional `--detach`) so status, doctor and stop always see the target binary.
- `[windows.rs:run_task]` / `[windows.rs:start_registered]` — starts the registered Task Scheduler task (`schtasks /Run /TN <name>`) or, when only the `HKCU\...\Run` fallback is registered, spawns its binary detached (`CREATE_NO_WINDOW | DETACHED_PROCESS`) without elevation. Used by `[main.rs:start]` and the launcher's `>daemon`.
- `[windows.rs:install_run_value]` — runs `reg`; `[linux.rs:Linux::arm]` — runs
  `systemctl`, `rc-update`/`rc-service`, `sv`, `update-rc.d`/`chkconfig`, or
  makes the runit runlevel link; `[macos.rs:load]` — runs `launchctl`. Every
  one of those starts through `[windows.rs:tool]`, which is where
  `CREATE_NO_WINDOW` — so no console flashes — and the deadline are set once
  rather than at each call.
- `[windows.rs:end_task]` — runs `schtasks /End /TN <name>`, and only after asking the scheduler whether the task is running at all (the refusal `/End` prints for a task that is not running is in the system's language).
- `[windows.rs:stop_service]` — runs `sc stop <name>`; a service is the one thing this tool does not own, so a refusal is said with the command that would do it as administrator.
- `[windows.rs:terminate]` — runs `taskkill /PID <pid> /F` on a pid found by `[windows.rs:pids_of]`; `[windows.rs:wait_until_free]` polls `[windows.rs:image_is_busy]` for at most `[windows.rs:STOP_PATIENCE]`.
- `[linux.rs:Linux::stop]` — the manager's own stop (`systemctl --user stop`,
  `rc-service stop`, `sv down`, the init script) and it leaves the entry
  enabled, so the next login starts the daemon again; `[macos.rs:stop]` boots the agent out, because `KeepAlive` would restart a process that merely exited.
- `[lib.rs:home_dir]`, `[lib.rs:find_daemon]`, `[lib.rs:find_launcher]` — read
  `HOME`/`USERPROFILE`/`PATH` and stat binaries.
- `[lib.rs:resolve_binary]` — `std::fs::canonicalize`.
- `[lib.rs:cache_dir_from]` — delegates to `rgy_proto::endpoint::cache_dir_from`.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
