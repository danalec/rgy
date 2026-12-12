# crates/autostart

## Overview
The `rgy-autostart` crate: registering the rgy search daemon to start at
login, per platform, without elevation or prompts. Its manifest names the
package `rgy-autostart` (edition 2024), declares `default = ["std"]` with
`std = ["rgy-proto/std"]`, and declares two `[[bin]]` targets: `rgy-autostart`
(`path = "src/main.rs"`, `required-features = ["std"]`) and `rgy-launch`
(`path = "src/launch.rs"`, `required-features = ["std"]`, a Windows
GUI-subsystem trampoline that starts `rgxy.exe`, `searchctl.exe`, and
`searchd.exe` with `CREATE_NO_WINDOW` so Task Scheduler, `HKCU\...\Run`, and
the Start Menu never create a console or Windows Terminal window at logon).
Its only dependency
is `rgy-proto` (so the rule for where the daemon listens is shared with the
client); the platform calls are `schtasks`/`reg`, `systemctl`, `rc-update`,
`rc-service`, `sv`, `update-rc.d`, `chkconfig`, files and `launchctl`, not
bindings.

## Subdirectories & Boundaries
- [src](./src/EGM.md) — the ten `.rs` sources: `lib.rs` (decisions),
  `plan.rs` (platform/mechanism), `render.rs` (artifact text), `record.rs`
  (the names an install registered), `linux.rs`, `freebsd.rs`, `macos.rs`,
  `windows.rs` (platform backends), `main.rs` (the CLI), and `launch.rs`
  (the Windows GUI-subsystem trampoline `rgy-launch`).

## Interface
- `[Cargo.toml:package.name]` — package `rgy-autostart`.
- `[Cargo.toml:[[bin]]]` — the `rgy-autostart` and `rgy-launch` binary targets.
- `[lib.rs:pub use plan::{Mechanism, Platform, choose_mechanism, default_name, detect_platform, launcher_entry_supported}]`,
  `[lib.rs:Launcher]`, `[lib.rs:Report]`, `[lib.rs:Removal]` (from `src`).
- `[plan.rs:Platform]`, `[plan.rs:Mechanism]`, `[plan.rs:Transport]` (from
  `src`).
- `[main.rs:main]` — the CLI entry point (from `src`).
- `[windows.rs:machine_value]` — the data of one value under a key of the
  machine, whatever its type: the package stores `ServiceInstalled` and
  `StartDaemon` there, and a reader that only understood `REG_SZ` would
  call a DWORD absent (from `src`).
- `[linux.rs:unit_name]` — an entry's name with systemd's `.service` and
  not a second one; the rule `status` and `unit_path_in` share (from `src`).
- `[linux.rs:Backend]` — the five Linux forms, and the manager each one
  belongs to. `[linux.rs:Backend::needs_root]` says which of them a process
  that is not root cannot write, and `[linux.rs:Backend::mechanism]` is what
  a report names (from `src`).
- `[linux.rs:Linux]` — the machine, as this process sees it: the manager it
  detected, the form this process can write, the filesystem root (a
  temporary directory in a test) and the user the entry runs as (from
  `src`).
- `[linux.rs:Linux::detect]`, `[linux.rs:Linux::at]` — the two constructors:
  the machine this process is standing on, and the machine a test describes.
- `[freebsd.rs:FreeBsd]`, `[freebsd.rs:FreeBsd::detect]`,
  `[freebsd.rs:FreeBsd::at]`, `[freebsd.rs:FreeBsd::install]`,
  `[freebsd.rs:FreeBsd::remove]`, `[freebsd.rs:FreeBsd::start]`,
  `[freebsd.rs:FreeBsd::stop]`, `[freebsd.rs:FreeBsd::status]`,
  `[freebsd.rs:FreeBsd::registered_command]`,
  `[freebsd.rs:FreeBsd::arm_command]`, `[freebsd.rs:FreeBsd::present]`,
  `[freebsd.rs:FreeBsd::form]`, `[freebsd.rs:Backend]`,
  `[freebsd.rs:service_name]`, `[render.rs:rc_script]` — the FreeBSD side: an
  rc.d service, or the desktop session's entry (from `src`).
- `[linux.rs:Linux::install]`, `[linux.rs:Linux::remove]`,
  `[linux.rs:Linux::start]`, `[linux.rs:Linux::stop]`,
  `[linux.rs:Linux::status]`, `[linux.rs:Linux::registered_command]`,
  `[linux.rs:Linux::arm_command]` — the five forms behind one surface (from
  `src`).
- `[linux.rs:Linux::present]`, `[linux.rs:Linux::form]` — what is *there*,
  which is not the same question as what this process could write (from
  `src`).
- `[linux.rs:Tools]` — the SysV family's `update-rc.d` / `chkconfig`, read
  from the filesystem and not from `PATH` (from `src`).
- `[render.rs:openrc_script]`, `[render.rs:runit_run]`,
  `[render.rs:sysv_script]`, `[render.rs:xdg_desktop]` — the text of the
  four non-systemd forms; the first three take the diagnostics file the
  entry names (from `src`).
- `[plan.rs:Mechanism]` — `SystemdUserUnit`, `OpenRcService`,
  `RunitService`, `SysVService` and `DesktopAutostart` are the Linux forms;
  which one a machine gets is `[linux.rs:Linux::detect]`'s answer and not
  the platform's (from `src`).
- `[record.rs:Entries::after_install]` — the record after an install that
  registered these entries, keeping the ones it did not touch (from `src`).

## Invariants
- `[lib.rs:is_installation_daemon]` — `stop --all` ends every `searchd` / `searchd.exe` whose image lies **under** the directory of the binary the entry registered, at any depth — so the tuned builds in `avx2\` and `znver4\` go too — and, on Windows, the service's own `BINARY_PATH_NAME` directory from `[windows.rs:service_command]` as well: both count when they differ, and both are named by `[main.rs:installation_dirs]`. An image outside those directories is never touched (another user's install lives elsewhere), and neither is `rgxy.exe` or `searchctl.exe`; a directory that is a whole drive or the root of the disk names nothing. `[windows.rs:images]`, `[linux.rs:images]`, `[freebsd.rs:images]` and `[macos.rs:images]` are what each platform can read, `[main.rs:installation_daemons]` keeps only this installation's, and `[main.rs:stop_the_installation]` ends them and waits with `[windows.rs:wait_until_free]`. The exit status keeps its meaning (`[lib.rs:stop_exit_status]`): a sweep that was refused is `3`, and a binary still held after the wait makes the answer `2` (from `src`).
- `[lib.rs:no_std]` — `#![no_std]` + `extern crate alloc`; `std` is declared
  only behind `#[cfg(feature = "std")]` (from `src`).
- `[Cargo.toml:features.std]` — `std = ["rgy-proto/std"]`.
- `[Cargo.toml:required-features]` — the binary needs the `std` feature; the
  `no_std` build of the library is what the bare-metal gate checks.
- `[lib.rs:default_args]` — the root and transport are always explicit in a
  login entry (from `src`).
- `[lib.rs:RUN_KEY]` — user hive only; nothing is elevated and nothing prompts
  (from `src`).
- `[record.rs:Entries::after_install]` — an install registers what it
  registers and the record keeps the rest: `install --launcher-only` adds
  the launcher's line and leaves the daemon's, which is the line the
  uninstall needs to find an entry an earlier install put there (from
  `src`).
- `[linux.rs:detect]` — the Linux form is a fact about the **machine** and
  not about the platform: `/run/systemd/system` for systemd,
  `/etc/runlevels` or `/run/openrc` for OpenRC, `/etc/runit`, `/run/runit`
  or `/etc/sv` for runit, `/etc/init.d` for SysV, and the desktop session's
  entry when none of them is there. The order is part of the rule: a Debian
  with systemd has `/etc/init.d` as well, and asking the general question
  first answers SysV on a systemd machine (from `src`).
- `[linux.rs:choose]` — a form that needs root is used only when this
  process already has it. Otherwise the entry is the desktop session's,
  and the install says so with the command that would install the service:
  nothing is elevated and nothing is asked for (from `src`).
- `[linux.rs:Linux::present]` — the reading side asks what is *on disk* and
  not what this process could write, so a service installed under `sudo` is
  found by a `status` run without it (from `src`).
- `[render.rs:read_back_command]` — every script carries its command line a
  second time, as `# rgy-command:` in one canonical form, because the form
  its own manager parses is not the form one reader can parse: OpenRC evals
  a quoted word list, runit reads a shell line and SysV passes a string
  through `su -c` (from `src`).
- `[linux.rs:Linux::entry_args]` — a form with no journal names the
  diagnostics file, and the scripts send the daemon's own streams there
  too: what a program says before it opens its own file would otherwise be
  lost, and the streams have to leave the caller's pipe (from `src`).
- `[lib.rs:entry_paths]` — the entry names the paths of the account the
  daemon runs as, which under `sudo` is not the account the tool runs as
  (from `src`).
- `[linux.rs:detect]`, `[linux.rs:Detected]` — a manager this tool writes no
  service form for (dinit, s6) gets the desktop session's entry and is NAMED,
  and it is asked before `/etc/init.d`: a SysV script on such a machine is
  one that manager never runs (from `src`).
- `[render.rs:openrc_script]`, `[render.rs:runit_run]`,
  `[render.rs:sysv_script]` — the directory, the diagnostics file and the
  `HOME` of that account are prepared by the scripts, as that account
  (from `src`).
- `[freebsd.rs:service_name]` — a dashed name does not work in rc.d:
  `rc.subr` builds its variables from the service's name, and `rgy-dash`
  became `-dash_program`, which fails the start (measured). The service is
  spelled with underscores and the record keeps the logical name (from `src`).
- `[render.rs:rc_script]` — the daemon runs under `daemon(8)`, and every
  option was measured: `-f` closes the descriptors so a caller that reads the
  start's output is not left waiting, `-r -R 5` is the restart policy, `-u`
  is the drop to the user (`rc.subr`'s own `command_user` did NOT drop it),
  `-o` sends the words to the diagnostics file and `-P` writes the pid
  `rc.subr` reads. `start_precmd` makes that directory and file as the
  account that will own them, and the script exports that account's `HOME`
  (from `src`).
- `[freebsd.rs:FreeBsd::arm]` — a `service <name> start` that refuses because
  the service is already running is not a failure: the manager is asked
  whether it is up, and a second install is armed. The same rule makes a
  removal tolerate a service that is already stopped (from `src`).
- `[linux.rs:Linux::arm]` — the enablement is the manager's own word:
  `systemctl --user enable --now`, `rc-update add` and `rc-service start`,
  the link in `/var/service` (which is the whole of "enable" on runit, and
  a filesystem act), `update-rc.d` or `chkconfig`. The commands are run only
  against the machine this process is standing on: a tree that was
  described and not stood on writes its file and runs nothing (from `src`).

## Side Effects
- `[main.rs:install]`, `[main.rs:uninstall]` — systemd units, OpenRC and
  SysV scripts, runit supervise directories and their runlevel links, rc.d
  services in `/usr/local/etc/rc.d`, the desktop session's entry, launchd
  plists, Task Scheduler tasks and registry values are written/removed (from
  `src`).
- `[windows.rs:install_task]`, `[linux.rs:Linux::arm]`,
  `[freebsd.rs:FreeBsd::arm]`, `[macos.rs:load]` — external platform commands
  are run: `schtasks`/`reg`, `systemctl`, `rc-update`/`rc-service`, `sv`,
  `update-rc.d`/`chkconfig`, `service`/`sysrc`, `launchctl` (from `src`).
- `[linux.rs:Linux::arm]` — a runit runlevel link is made, and the removal
  waits for `runsv` to let go of the `supervise/` directory inside the
  service (from `src`).
- `[lib.rs:find_daemon]`, `[lib.rs:home_dir]` — environment and filesystem
  lookups (from `src`).

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
