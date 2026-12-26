// SPDX-License-Identifier: AGPL-3.0-only

//! Render platform autostart artifacts (unit files, init scripts, plists,

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use std::path::{Path, PathBuf};

use crate::display_path;

/// Extract the value of `--root <dir>` or `--root=<dir>` from `args`.
pub fn working_directory(args: &[String]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--root" {
            return iter.next().cloned();
        }
        if let Some(root) = arg.strip_prefix("--root=") {
            return Some(root.to_string());
        }
    }
    None
}

/// Render a systemd user unit (`WantedBy=default.target`, `Restart=on-failure`,
/// and no restart for a daemon that exits 2).
///
/// Exit 2 is what the daemon answers when it cannot run as it was asked
/// to — a listen path it cannot take, an index that was never built —
/// and a restart is not the answer to that. MEASURED on the CachyOS box
/// on 2026-12-26: a retrieval unit whose `searchctl serve` exited 2 at
/// once was started again five seconds later by `Restart=on-failure`,
/// under systemd's default rate limit, 44,278 times in two and a half
/// days. With `RestartPreventExitStatus=2` the unit fails once, stays
/// failed, and the reason is in the journal.
pub fn systemd_unit(binary: &Path, args: &[String], unit_name: &str) -> String {
    let mut exec = format!("ExecStart={}", systemd_word(&display_path(binary)));
    for arg in args {
        exec.push(' ');
        exec.push_str(&systemd_word(arg));
    }

    // Leave `WorkingDirectory=` unquoted: systemd treats quotes as literal path chars.
    let workdir = match working_directory(args) {
        Some(dir) => format!("WorkingDirectory={}\n", systemd_path(&dir)),
        None => String::new(),
    };

    format!(
        r#"# SPDX-License-Identifier: Apache-2.0
#
# Optional rgy local search index cache (user session only — no root, no network).
# rgy works without this service; enabling it keeps the filename index warm
# in RAM (~20-30 MB) so rgxy answers in < 2 ms instead of re-walking disk.
#
# Written by rgy-autostart as plain text: edit it, then run
#   systemctl --user daemon-reload
#   systemctl --user enable --now {unit}
# to pick the change up. To remove it:
#   systemctl --user disable --now {unit}
# and delete this file.
[Unit]
Description=rgy local search index cache (optional, user-only, offline)
After=default.target

[Service]
Type=simple
{exec}
{workdir}Restart=on-failure
# Exit 2 is "I cannot run as I was asked": a restart is not the answer, so the
# service stays failed and the journal says why. To let it try again:
#   systemctl --user reset-failed {unit}
RestartPreventExitStatus=2
RestartSec=5s
# Stay invisible to interactive apps, builds, and games:
Nice=15
IOSchedulingClass=idle
# Kernel-enforced offline sandbox (no privilege escalation, UNIX sockets only — no TCP/UDP):
NoNewPrivileges=yes
RestrictAddressFamilies=AF_UNIX
UMask=0077

[Install]
WantedBy=default.target
"#,
        unit = unit_name,
        exec = exec,
        workdir = workdir,
    )
}

/// Render a systemd user socket unit for on-demand activation (0 MB RAM at boot).
pub fn systemd_socket(socket_path: &str, service_unit: &str) -> String {
    let socket_unit = service_unit
        .strip_suffix(".service")
        .unwrap_or(service_unit);
    let socket_path = systemd_path(socket_path);
    format!(
        r#"# SPDX-License-Identifier: Apache-2.0
#
# Optional on-demand socket activation for rgy's local search cache.
# With this socket enabled instead of {service}, searchd uses 0 MB RAM at boot
# and starts only when rgxy or rgy connects, then hibernates after idle timeout.
#
# Written by rgy-autostart as plain text:
#   systemctl --user enable --now {socket}.socket
# To remove it:
#   systemctl --user disable --now {socket}.socket
[Unit]
Description=rgy local search index cache socket (on-demand, 0 MB at boot)

[Socket]
ListenStream={socket_path}
SocketMode=0600
DirectoryMode=0700
RemoveOnStop=yes

[Install]
WantedBy=sockets.target
"#,
        service = service_unit,
        socket = socket_unit,
        socket_path = socket_path,
    )
}

/// Render a dinit user service (`$XDG_CONFIG_HOME/dinit.d/<name>`, no root, no systemd).
pub fn dinit_service(binary: &Path, args: &[String], name: &str, log: Option<&str>) -> String {
    let mut cmd = quote_systemd(&display_path(binary));
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&quote_systemd(arg));
    }
    let workdir = match working_directory(args) {
        Some(dir) => format!("working-dir = {dir}\n"),
        None => String::new(),
    };
    let logfile = match log {
        Some(path) => format!("logfile = {path}\n"),
        None => String::new(),
    };
    format!(
        r#"# SPDX-License-Identifier: Apache-2.0
#
# Optional rgy local search index cache (dinit user service — no root, no systemd).
# Enable:  dinitctl enable {name} && dinitctl start {name}
# Disable: dinitctl stop {name} && dinitctl disable {name}
# rgy-command: {cmd}
type = process
command = {cmd}
{workdir}{logfile}smooth-recovery = true
"#,
        name = name,
        cmd = cmd,
        workdir = workdir,
        logfile = logfile,
    )
}

/// Quote a word with single quotes for a POSIX shell.
fn quote_sh(word: &str) -> String {
    let mut out = String::with_capacity(word.len() + 2);
    out.push('\'');
    for ch in word.chars() {
        if ch == '\'' {
            out.push_str(r"'\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Quote only when needed (`rc.subr` evals `command_args`, avoiding nested quotes on safe words).
fn quote_sh_if_needed(word: &str) -> String {
    let safe = word
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "_@%+=:,./-".contains(ch));
    if safe && !word.is_empty() {
        word.to_string()
    } else {
        quote_sh(word)
    }
}

/// Double-quote a word for a string re-parsed by `su -c` or `sh -c`.
fn quote_sh_inner(word: &str) -> String {
    let mut out = String::with_capacity(word.len() + 2);
    out.push('"');
    for ch in word.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Format a command line with `exec` (so supervisors track the daemon PID) for `su -c`/`sh -c`.
fn sh_command_inner(binary: &Path, args: &[String]) -> String {
    let mut out = format!("exec {}", quote_sh_inner(&display_path(binary)));
    for arg in args {
        out.push(' ');
        out.push_str(&quote_sh_inner(arg));
    }
    out
}

/// Double-quote a word for a desktop entry `Exec=` line, doubling `%` to escape field codes.
fn quote_desktop(word: &str) -> String {
    let mut out = String::with_capacity(word.len() + 2);
    out.push('"');
    for ch in word.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Parent directory of `log`, or `"."` when it has none.
fn log_dir_of(log: &str) -> String {
    match std::path::Path::new(log).parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.display().to_string(),
        _ => ".".to_string(),
    }
}

/// Canonical `# rgy-command:` representation read back across OpenRC, runit, and SysV scripts.
fn read_back_command(binary: &Path, args: &[String]) -> String {
    let mut out = quote_systemd(&display_path(binary));
    for arg in args {
        out.push(' ');
        out.push_str(&quote_systemd(arg));
    }
    out
}

/// Render an OpenRC system script under `/etc/init.d` (`supervise-daemon`, `command_user`).
pub fn openrc_script(
    binary: &Path,
    args: &[String],
    name: &str,
    user: &str,
    log: Option<&str>,
    home: Option<&str>,
) -> String {
    let workdir = working_directory(args).unwrap_or_else(|| "/".to_string());
    let mut command_args = String::new();
    for arg in args {
        if !command_args.is_empty() {
            command_args.push(' ');
        }
        command_args.push_str(&quote_sh(arg));
    }
    let read_back = read_back_command(binary, args);
    // Without output_log/error_log, supervise-daemon sends both streams to /dev/null.
    let streams = match log {
        Some(log) => format!("output_log={log}\nerror_log={log}\n", log = quote_sh(log)),
        None => String::new(),
    };
    // Export target user's HOME because supervisors start with root's env.
    let home_line = match home {
        Some(home) => format!("export HOME={home}\n", home = quote_sh(home)),
        None => String::new(),
    };
    // Create log dir/file as `user` in `start_pre` so the daemon can open them.
    let prepare = match log {
        Some(log) => {
            let prep_cmd = format!(
                "mkdir -p -- {} && : >> {}",
                quote_sh(&log_dir_of(log)),
                quote_sh(log),
            );
            format!(
                "start_pre() {{\n\tsu -s /bin/sh {user} -c {cmd}\n}}\n\n",
                user = quote_sh(user),
                cmd = quote_sh(&prep_cmd),
            )
        }
        None => String::new(),
    };

    format!(
        r#"#!/sbin/openrc-run
# SPDX-License-Identifier: Apache-2.0
#
# rgy search daemon, started by OpenRC.
#
# Written by rgy-autostart as plain text: edit it, then
#   rc-service {name} restart
# to pick the change up. To remove it:
#   rc-service {name} stop && rc-update del {name} default && rm /etc/init.d/{name}
# rgy-command: {read_back}
description="rgy search daemon"
{home_line}command={binary}
command_args={args}
command_user={user}
directory={workdir}
supervisor="supervise-daemon"
respawn_delay=5
respawn_max=0
{streams}
{prepare}depend() {{
	after localmount clock
}}
"#,
        name = name,
        binary = quote_sh(&display_path(binary)),
        args = quote_sh(&command_args),
        user = quote_sh(user),
        workdir = quote_sh(&workdir),
        read_back = read_back,
        streams = streams,
        prepare = prepare,
        home_line = home_line,
    )
}

/// Render a runit `run` script (`/etc/sv/<name>/run`, dropping privileges via `chpst -u`).
pub fn runit_run(
    binary: &Path,
    args: &[String],
    name: &str,
    user: &str,
    log: Option<&str>,
    home: Option<&str>,
) -> String {
    let workdir = working_directory(args).unwrap_or_else(|| "/".to_string());
    let mut command = format!("chpst -u {}", quote_sh(user));
    command.push(' ');
    command.push_str(&quote_sh(&display_path(binary)));
    for arg in args {
        command.push(' ');
        command.push_str(&quote_sh(arg));
    }
    let read_back = read_back_command(binary, args);

    format!(
        r#"#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
#
# rgy search daemon, supervised by runit.
#
# Written by rgy-autostart as plain text: edit it, then
#   sv restart {name}
# to pick the change up. To remove it:
#   rm /var/service/{name} && rm -r /etc/sv/{name}
# rgy-command: {read_back}
{home_line}
{streams}
cd {workdir} || exit 1
exec {command}
"#,
        name = name,
        workdir = quote_sh(&workdir),
        command = command,
        read_back = read_back,
        home_line = match home {
            // `chpst -u` keeps the supervisor's environment (including root's HOME).
            Some(home) => format!("export HOME={home}", home = quote_sh(home)),
            None => String::new(),
        },
        streams = match log {
            // Create log dir/file as `user` before redirecting as root, and append across restarts.
            Some(log) => {
                let append_cmd = format!(": >> {}", quote_sh(log));
                format!(
                    "chpst -u {user} mkdir -p -- {dir} || exit 1\n\
                     chpst -u {user} sh -c {append} || exit 1\n\
                     exec >> {log} 2>&1",
                    user = quote_sh(user),
                    dir = quote_sh(&log_dir_of(log)),
                    append = quote_sh(&append_cmd),
                    log = quote_sh(log),
                )
            }
            None => "exec 2>&1".to_string(),
        },
    )
}

/// Render an LSB SysV init script; double-quotes inner args for `su -c` / `sh -c`.
pub fn sysv_script(
    binary: &Path,
    args: &[String],
    name: &str,
    user: &str,
    log: Option<&str>,
    home: Option<&str>,
) -> String {
    let workdir = working_directory(args).unwrap_or_else(|| "/".to_string());
    // `cd` inside the command string so `su -c` runs the daemon in `workdir`.
    let home_prefix = match home {
        // `sh -c` does not set HOME (unlike `su`).
        Some(home) => format!("export HOME={} && ", quote_sh_inner(home)),
        None => String::new(),
    };
    let inner = format!(
        "cd -- {} && {}{}",
        quote_sh_inner(&workdir),
        home_prefix,
        sh_command_inner(binary, args)
    );
    let read_back = read_back_command(binary, args);

    format!(
        r#"#!/bin/sh
### BEGIN INIT INFO
# Provides:          {name}
# Required-Start:    $local_fs $network
# Required-Stop:     $local_fs $network
# Default-Start:     2 3 4 5
# Default-Stop:      0 1 6
# Short-Description: rgy search daemon
# Description:       indexes the user's tree and serves the launcher
### END INIT INFO
# SPDX-License-Identifier: Apache-2.0
#
# rgy search daemon, started by SysV init.
#
# Written by rgy-autostart as plain text: edit it, then
#   /etc/init.d/{name} restart
# to pick the change up. To remove it:
#   /etc/init.d/{name} stop && update-rc.d -f {name} remove && rm /etc/init.d/{name}
# rgy-command: {read_back}
name={name_q}
user={user_q}
rgy_log={log_q}
rgy_logdir={logdir_q}
pidfile="/run/$name.pid"

# The command line, held as one string and parsed a second time by the
# shell `su -c` and `sh -c` start: the quoting inside is what keeps a
# directory with a space in it one word.
rgy_command={command}

running() {{
	[ -s "$pidfile" ] || return 1
	pid=$(cat "$pidfile" 2> /dev/null) || return 1
	[ -n "$pid" ] || return 1
	kill -0 "$pid" 2> /dev/null
}}

start() {{
	if running; then
		echo "$name is already running (pid $(cat "$pidfile"))"
		return 0
	fi
	echo "Starting $name"
	# The directory and the diagnostics file are made by the account that
	# will own them. The redirect below is this script's, and a script
	# started by init is root's: a file root created is one the daemon --
	# which runs as $user -- cannot open, and a directory root made is one
	# it cannot bind a socket in.
	if [ -n "$rgy_log" ]; then
		if [ "$(id -u)" -eq 0 ]; then
			su -s /bin/sh "$user" -c 'mkdir -p -- '"$(printf %s "$rgy_logdir" | sed "s/'/'\\\\''/g; 1s/^/'/; \$s/\$/'/")"' && : >> '"$(printf %s "$rgy_log" | sed "s/'/'\\\\''/g; 1s/^/'/; \$s/\$/'/")""" || return 1
		else
			mkdir -p -- "$rgy_logdir" && : >> "$rgy_log" || return 1
		fi
	fi
	# The daemon's own standard streams are NOT the script's. A daemon
	# that kept them would keep alive the pipe that whatever ran this
	# script is reading, and a caller that reads the script's output --
	# this tool's own install is one -- waits for an end that never
	# comes: not a slow install, a hung one. So they go to the
	# diagnostics file, which is also where what the program says BEFORE
	# it takes its own `--log` file over lands: a dynamic-linker failure
	# or a refused argument is said by a program that has not started.
	if [ "$(id -u)" -eq 0 ]; then
		su -s /bin/sh "$user" -c "$rgy_command" {streams} &
	else
		sh -c "$rgy_command" {streams} &
	fi
	pid=$!
	echo "$pid" > "$pidfile"
	# A start that says nothing about a process that is already gone is a
	# start that lies: the caller reads the exit status as "the daemon is
	# up". So the process is looked at once, and a daemon that died in its
	# first second is reported as the failure it is.
	sleep 1
	if ! kill -0 "$pid" 2> /dev/null; then
		rm -f "$pidfile"
		echo "$name did not stay up; what it said is in the diagnostics file" >&2
		return 1
	fi
	return 0
}}

stop() {{
	if ! running; then
		echo "$name is not running"
		rm -f "$pidfile"
		return 0
	fi
	pid=$(cat "$pidfile")
	echo "Stopping $name (pid $pid)"
	kill "$pid" 2> /dev/null
	i=0
	while kill -0 "$pid" 2> /dev/null; do
		i=$((i + 1))
		if [ "$i" -gt 30 ]; then
			echo "$name did not stop; killing it"
			kill -9 "$pid" 2> /dev/null
			break
		fi
		sleep 1
	done
	rm -f "$pidfile"
}}

case "$1" in
	start) start; exit $? ;;
	stop) stop ;;
	restart) stop; start; exit $? ;;
	status)
		if running; then
			echo "$name is running (pid $(cat "$pidfile"))"
			exit 0
		fi
		echo "$name is not running"
		exit 3
		;;
	*) echo "Usage: $0 {{start|stop|restart|status}}" >&2; exit 2 ;;
esac
exit 0
"#,
        name = name,
        name_q = quote_sh(name),
        user_q = quote_sh(user),
        log_q = log.map(quote_sh).unwrap_or_else(|| "''".to_string()),
        logdir_q = log
            .map(|log| quote_sh(&log_dir_of(log)))
            .unwrap_or_else(|| "''".to_string()),
        command = quote_sh(&inner),
        read_back = read_back,
        streams = match log {
            Some(log) => format!(">> {log} 2>&1", log = quote_sh(log)),
            None => "> /dev/null 2>&1".to_string(),
        },
    )
}

/// Render a FreeBSD `rc.d` script under `daemon(8)`.
pub fn rc_script(
    binary: &Path,
    args: &[String],
    service: &str,
    user: &str,
    log: Option<&str>,
    home: Option<&str>,
    pidfile: &str,
) -> String {
    let read_back = read_back_command(binary, args);

    // `rc.subr` evals `command_args`, so single-quoted words preserve spaces.
    let mut daemon_args = String::from("-f -r -R 5");
    daemon_args.push_str(&format!(" -u {}", quote_sh_if_needed(user)));
    daemon_args.push_str(&format!(" -P {}", quote_sh_if_needed(pidfile)));
    if let Some(log) = log {
        daemon_args.push_str(&format!(" -o {}", quote_sh_if_needed(log)));
    }
    daemon_args.push(' ');
    daemon_args.push_str(&quote_sh_if_needed(&display_path(binary)));
    for arg in args {
        daemon_args.push(' ');
        daemon_args.push_str(&quote_sh_if_needed(arg));
    }

    let home_line = match home {
        Some(home) => format!("export HOME={}\n", quote_sh(home)),
        None => String::new(),
    };

    // Pre-create log dir/file as `user` before `daemon(8)` opens it.
    let prepare = match log {
        Some(log) => {
            let inner = format!(
                "mkdir -p -- {} && : >> {}",
                quote_sh(&log_dir_of(log)),
                quote_sh(log),
            );
            let outer = format!("su -m {} -c {}", quote_sh(user), quote_sh(&inner));
            format!("start_precmd={}\n", quote_sh(&outer))
        }
        None => String::new(),
    };

    format!(
        r#"#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
#
# rgy search daemon, started by FreeBSD's rc.d.
#
# Written by rgy-autostart as plain text: edit it, then
#   service {service} restart
# to pick the change up. To remove it:
#   service {service} stop && service {service} disable && rm /usr/local/etc/rc.d/{service}
# rgy-command: {read_back}
# PROVIDE: {service}
# REQUIRE: DAEMON
# KEYWORD: shutdown

. /etc/rc.subr

name="{service}"
rcvar="{service}_enable"
{home_line}command="/usr/sbin/daemon"
command_args={daemon_args}
pidfile={pidfile}
{prepare}
load_rc_config $name
: ${{{service}_enable:="NO"}}

run_rc_command "$1"
"#,
        service = service,
        read_back = read_back,
        home_line = home_line,
        daemon_args = quote_sh(&daemon_args),
        pidfile = quote_sh(pidfile),
        prepare = prepare,
    )
}

/// Render an XDG desktop autostart `.desktop` entry (unsupervised fallback).
pub fn xdg_desktop(binary: &Path, args: &[String], name: &str) -> String {
    let mut exec = quote_desktop(&display_path(binary));
    for arg in args {
        exec.push(' ');
        exec.push_str(&quote_desktop(arg));
    }

    format!(
        r#"[Desktop Entry]
Type=Application
Name=rgy search daemon
Comment=Indexes the user's files and serves the rgy launcher and the terminal client
Exec={exec}
Terminal=false
NoDisplay=true
X-GNOME-Autostart-enabled=true
X-rgy-entry={name}
"#,
        exec = exec,
        name = name,
    )
}

/// Render an XDG desktop autostart `.desktop` entry for the resident `rgxy` GUI launcher.
pub fn xdg_launcher_desktop(binary: &Path, args: &[String], name: &str) -> String {
    let mut exec = quote_desktop(&display_path(binary));
    for arg in args {
        exec.push(' ');
        exec.push_str(&quote_desktop(arg));
    }

    format!(
        r#"[Desktop Entry]
Type=Application
Name=rgxy
Comment=Fast file & content search launcher for rgy
Comment[pt]=Lançador rápido de busca de arquivos e conteúdo do rgy
Comment[pt_BR]=Lançador rápido de busca de arquivos e conteúdo do rgy
Exec={exec}
Icon=rgxy
Terminal=false
NoDisplay=true
StartupNotify=false
X-GNOME-Autostart-enabled=true
X-rgy-entry={name}
"#,
        exec = exec,
        name = name,
    )
}

/// Render a launchd agent plist (`RunAtLoad` + `KeepAlive`).
pub fn launchd_plist(binary: &Path, args: &[String], label: &str) -> String {
    let mut program = format!(
        "        <string>{}</string>\n",
        xml_escape(&display_path(binary))
    );
    for arg in args {
        program.push_str(&format!("        <string>{}</string>\n", xml_escape(arg)));
    }

    // Explicit WorkingDirectory avoids launchd's default `/`.
    let workdir = match working_directory(args) {
        Some(dir) => format!(
            "    <key>WorkingDirectory</key>\n    <string>{}</string>\n",
            xml_escape(&dir)
        ),
        None => String::new(),
    };

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- rgy search daemon, started at login by launchd. -->
<!-- Written by rgy-autostart as plain text: edit it, then run -->
<!--   launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/{label}.plist -->
<!-- to pick the change up. To remove it: -->
<!--   launchctl bootout gui/$(id -u)/{label} -->
<!-- and delete this file. -->
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
{program}    </array>
{workdir}    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ProcessType</key>
    <string>Background</string>
</dict>
</plist>
"#,
        label = xml_escape(label),
        program = program,
        workdir = workdir,
    )
}

/// Wrap a Windows login command behind the GUI-subsystem helper (`rgy-launch.exe`) when it is present, so Task Scheduler and
pub fn windows_hidden_launch(
    helper: Option<&Path>,
    detach: bool,
    binary: &Path,
    args: &[String],
) -> (PathBuf, Vec<String>) {
    let Some(helper) = helper else {
        return (binary.to_path_buf(), args.to_vec());
    };
    let mut wrapped = Vec::with_capacity(args.len() + 2);
    if detach {
        wrapped.push("--detach".to_string());
    }
    wrapped.push(display_path(binary));
    wrapped.extend(args.iter().cloned());
    (helper.to_path_buf(), wrapped)
}

/// Render the full quoted command line for a Windows scheduled task.
pub fn windows_task_command(binary: &Path, args: &[String]) -> String {
    let mut line = format!("\"{}\"", display_path(binary));
    for arg in args {
        line.push(' ');
        line.push_str(&quote_windows(arg));
    }
    line
}

/// A command-line word, quoted when it has to be.
fn quote_windows(word: &str) -> String {
    if word.contains(' ') || word.contains('"') {
        format!("\"{}\"", word.replace('"', "\\\""))
    } else {
        word.to_string()
    }
}

/// The argument portion of a Windows scheduled task, quoted as needed.
pub fn windows_task_args(args: &[String]) -> String {
    let mut line = String::new();
    for (index, arg) in args.iter().enumerate() {
        if index > 0 {
            line.push(' ');
        }
        line.push_str(&quote_windows(arg));
    }
    line
}

/// Task Scheduler 1.2 XML for a per-user logon task.
pub fn windows_task_xml(user: &str, binary: &Path, args: &[String]) -> String {
    let user = xml_escape(user);
    // Task Scheduler splits unquoted spaces in `<Command>` (e.g. `C:\Program Files`).
    let command = xml_escape(&windows_task_command(binary, &[]));
    let arguments = if args.is_empty() {
        String::new()
    } else {
        format!(
            "\n      <Arguments>{}</Arguments>",
            xml_escape(&windows_task_args(args))
        )
    };
    let workdir = match working_directory(args) {
        Some(dir) => format!(
            "\n      <WorkingDirectory>{}</WorkingDirectory>",
            xml_escape(&dir)
        ),
        None => String::new(),
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>3</Count>
    </RestartOnFailure>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>{arguments}{workdir}
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// Display form of the `schtasks /Create` command line for `cmd.exe`.
pub fn schtasks_command_line(binary: &Path, args: &[String], task_name: &str) -> String {
    let tr = windows_task_command(binary, args).replace('"', "\\\"");
    format!(
        "schtasks /Create /TN \"{task}\" /TR \"{tr}\" /SC ONLOGON /IT /RL LIMITED /F",
        task = task_name,
        tr = tr,
    )
}

/// The `reg` line the fallback writes, as it is typed in `cmd.exe`.
pub fn reg_add_command_line(binary: &Path, args: &[String], value_name: &str) -> String {
    let data = windows_task_command(binary, args).replace('"', "\\\"");
    format!(
        "reg add \"{key}\" /v {value} /t REG_SZ /d \"{data}\" /f",
        key = crate::RUN_KEY,
        value = value_name,
        data = data,
    )
}

/// A word of a systemd command line, quoted so that systemd reads it as
/// it was written.
///
/// [`quote_systemd`] keeps the word together and escapes the backslash
/// and the quote. Inside the quotes systemd still reads two characters
/// as its own (`systemd.service(5)`, COMMAND LINES): `%` begins a
/// specifier and `$` a variable — "to pass a literal dollar sign, use
/// "$$", and a variable nobody set "is treated as an empty string".
/// MEASURED on the CachyOS box on 2026-12-26, with systemd 262's own
/// loader (`systemd-analyze --user verify`) and the word as the program:
/// `"/opt/%h/x"` was read as `/opt/home/danalec/x`, and `"/opt/%%h/x"`
/// as `/opt/%h/x`. The same loader reads no variable in the program
/// word, so the `$` half is the manual's and was not driven. Either way
/// a root named `50%` or `$data` was not the root the daemon was given.
///
/// This is systemd's and only systemd's: a dinit service reads its
/// `command` with no specifier and no variable, and the
/// `# rgy-command:` line is this tool's own. Both keep
/// [`quote_systemd`].
fn systemd_word(word: &str) -> String {
    let quoted = quote_systemd(word);
    let mut out = String::with_capacity(quoted.len());
    for ch in quoted.chars() {
        match ch {
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out
}

/// A path setting of a systemd unit: no quotes and no variables, and a
/// specifier wherever a `%` stands (`systemd.unit(5)` — the same `%%`
/// as in a command line). Read in the manual: the loader's `verify`
/// answers nothing about a path setting, so this half was not driven.
fn systemd_path(setting: &str) -> String {
    setting.replace('%', "%%")
}

/// Quote a word with systemd C-style escaping.
pub(crate) fn quote_systemd(word: &str) -> String {
    let mut out = String::with_capacity(word.len() + 2);
    out.push('"');
    for ch in word.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Escape `&`, `<`, and `>` for XML text.
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec::Vec;
    use std::path::PathBuf;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_unit_names_the_daemon_and_survives_a_crash() {
        let unit = systemd_unit(
            &PathBuf::from("/opt/rgy/bin/searchd"),
            &[],
            "rgy-searchd.service",
        );
        assert!(
            unit.contains("ExecStart=\"/opt/rgy/bin/searchd\""),
            "{unit}"
        );
        assert!(unit.contains("Restart=on-failure"), "{unit}");
        assert!(
            unit.contains("\nRestartPreventExitStatus=2\n"),
            "a daemon that exits 2 is not started again: {unit}"
        );
        assert!(unit.contains("WantedBy=default.target"), "{unit}");
        assert!(unit.contains("[Install]"), "{unit}");
        assert!(unit.contains("[Service]"), "{unit}");
    }

    /// A root that carries systemd's own characters reaches the daemon
    /// as it was written — and nowhere else is a `%` doubled.
    #[test]
    fn the_unit_keeps_a_root_that_carries_a_percent_and_a_dollar() {
        let given = args(&["--root", "/home/u/50% $data"]);
        let unit = systemd_unit(
            &PathBuf::from("/opt/rgy/bin/searchd"),
            &given,
            "rgy-searchd.service",
        );
        assert!(
            unit.contains(
                "ExecStart=\"/opt/rgy/bin/searchd\" \"--root\" \"/home/u/50%% $$data\"\n"
            ),
            "{unit}"
        );
        assert!(
            unit.contains("\nWorkingDirectory=/home/u/50%% $data\n"),
            "{unit}"
        );
        let socket = systemd_socket("/home/u/50%/rgy.sock", "rgy-searchd.service");
        assert!(
            socket.contains("\nListenStream=/home/u/50%%/rgy.sock\n"),
            "{socket}"
        );

        // dinit reads no specifier and no variable, and the line read back
        // on OpenRC, runit and SysV is this tool's own.
        let dinit = dinit_service(&PathBuf::from("/opt/rgy/bin/searchd"), &given, "rgy", None);
        assert!(dinit.contains("\"/home/u/50% $data\""), "{dinit}");
        assert!(!dinit.contains("%%"), "{dinit}");
        assert_eq!(
            read_back_command(&PathBuf::from("/opt/rgy/bin/searchd"), &given),
            "\"/opt/rgy/bin/searchd\" \"--root\" \"/home/u/50% $data\""
        );
    }

    #[test]
    fn the_unit_is_a_user_unit_and_asks_for_no_elevation() {
        let unit = systemd_unit(
            &PathBuf::from("/opt/rgy/bin/searchd"),
            &[],
            "rgy-searchd.service",
        );
        assert!(!unit.contains("multi-user.target"), "{unit}");
        assert!(!unit.contains("sudo"), "{unit}");
        assert!(!unit.contains("pkexec"), "{unit}");
        assert!(unit.contains("Nice=15"), "{unit}");
        assert!(unit.contains("IOSchedulingClass=idle"), "{unit}");
        assert!(unit.contains("NoNewPrivileges=yes"), "{unit}");
        assert!(unit.contains("RestrictAddressFamilies=AF_UNIX"), "{unit}");
        assert!(unit.contains("UMask=0077"), "{unit}");
        assert!(!unit.contains("PrivateTmp="), "{unit}");

        let sock = systemd_socket("/home/u/.cache/rgy/searchd.sock", "rgy-searchd.service");
        assert!(
            sock.contains("ListenStream=/home/u/.cache/rgy/searchd.sock"),
            "{sock}"
        );
        assert!(sock.contains("SocketMode=0600"), "{sock}");
        assert!(sock.contains("WantedBy=sockets.target"), "{sock}");

        let dinit = dinit_service(
            &PathBuf::from("/usr/bin/searchd"),
            &args(&["--root", "/home/u"]),
            "rgy-searchd",
            Some("/home/u/.cache/rgy/rgy-searchd.log"),
        );
        assert!(dinit.contains("type = process"), "{dinit}");
        assert!(dinit.contains("working-dir = /home/u"), "{dinit}");
        assert!(
            dinit.contains("logfile = /home/u/.cache/rgy/rgy-searchd.log"),
            "{dinit}"
        );
        assert!(dinit.contains("smooth-recovery = true"), "{dinit}");
    }

    #[test]
    fn the_unit_carries_the_daemon_arguments() {
        let unit = systemd_unit(
            &PathBuf::from("/opt/rgy/bin/searchd"),
            &args(&["--index", "/var/lib/rgy/index"]),
            "rgy-searchd.service",
        );
        assert!(
            unit.contains("ExecStart=\"/opt/rgy/bin/searchd\" \"--index\" \"/var/lib/rgy/index\""),
            "{unit}"
        );
    }

    #[test]
    fn a_path_with_a_space_is_quoted_in_the_unit() {
        let unit = systemd_unit(
            &PathBuf::from("/opt/rgy tools/searchd"),
            &[],
            "rgy-searchd.service",
        );
        assert!(
            unit.contains("ExecStart=\"/opt/rgy tools/searchd\""),
            "{unit}"
        );
    }

    #[test]
    fn the_plist_runs_at_load_and_stays_up() {
        let plist = launchd_plist(
            &PathBuf::from("/opt/rgy/bin/searchd"),
            &[],
            "com.rgy.searchd",
        );
        assert!(plist.contains("<key>RunAtLoad</key>"), "{plist}");
        assert!(plist.contains("<key>KeepAlive</key>"), "{plist}");
        assert!(plist.contains("<true/>"), "{plist}");
        assert!(
            plist.contains("<string>com.rgy.searchd</string>"),
            "{plist}"
        );
        assert!(
            plist.contains("<string>/opt/rgy/bin/searchd</string>"),
            "{plist}"
        );
    }

    #[test]
    fn the_plist_escapes_what_xml_would_refuse() {
        let plist = launchd_plist(&PathBuf::from("/opt/A & B/searchd"), &[], "com.rgy.searchd");
        assert!(plist.contains("/opt/A &amp; B/searchd"), "{plist}");
    }

    #[test]
    fn the_task_command_quotes_the_binary() {
        let command = windows_task_command(
            &PathBuf::from(r"C:\Program Files\rgy\searchd.exe"),
            &args(&["--json"]),
        );
        assert_eq!(command, r#""C:\Program Files\rgy\searchd.exe" --json"#);
    }

    #[test]
    fn the_task_command_line_is_shown_to_the_user() {
        let line = schtasks_command_line(&PathBuf::from(r"C:\rgy\searchd.exe"), &[], "rgy-searchd");
        assert!(line.contains("/Create"), "{line}");
        assert!(line.contains("/TN \"rgy-searchd\""), "{line}");
        assert!(line.contains("/SC ONLOGON"), "{line}");
        assert!(line.contains("/RL LIMITED"), "{line}");
        assert!(!line.contains("HIGHEST"), "{line}");
    }

    #[test]
    fn the_registry_fallback_stays_in_the_user_hive() {
        let line = reg_add_command_line(&PathBuf::from(r"C:\rgy\searchd.exe"), &[], "rgy-searchd");
        assert!(line.contains("HKCU"), "{line}");
        assert!(!line.contains("HKLM"), "{line}");
    }

    #[test]
    fn the_working_directory_is_the_tree_the_daemon_indexes() {
        assert_eq!(
            working_directory(&args(&["--root", "/home/u"])),
            Some("/home/u".to_string())
        );
        assert_eq!(
            working_directory(&args(&["--root=/data"])),
            Some("/data".to_string())
        );
        assert_eq!(working_directory(&args(&["--json"])), None);
    }

    #[test]
    fn the_unit_says_where_the_daemon_runs() {
        let unit = systemd_unit(
            &PathBuf::from("/opt/rgy/bin/searchd"),
            &args(&["--root", "/home/u"]),
            "rgy-searchd.service",
        );
        // systemd rejects quoted `WorkingDirectory=` values as non-absolute.
        assert!(unit.contains("WorkingDirectory=/home/u"), "{unit}");
        assert!(!unit.contains("WorkingDirectory=\""), "{unit}");
    }

    #[test]
    fn a_unit_without_a_root_says_nothing_about_where_it_runs() {
        let unit = systemd_unit(
            &PathBuf::from("/opt/rgy/bin/searchd"),
            &[],
            "rgy-searchd.service",
        );
        assert!(!unit.contains("WorkingDirectory"), "{unit}");
    }

    #[test]
    fn the_plist_says_where_the_daemon_runs() {
        let plist = launchd_plist(
            &PathBuf::from("/opt/rgy/bin/searchd"),
            &args(&["--root", "/Users/u"]),
            "com.rgy.searchd",
        );
        assert!(plist.contains("<key>WorkingDirectory</key>"), "{plist}");
        assert!(plist.contains("<string>/Users/u</string>"), "{plist}");
    }

    #[test]
    fn a_root_with_a_space_is_quoted_in_the_task_command() {
        let command = windows_task_command(
            &PathBuf::from(r"C:\rgy\searchd.exe"),
            &args(&["--root", r"C:\Users\Ana Maria"]),
        );
        assert_eq!(
            command,
            r#""C:\rgy\searchd.exe" --root "C:\Users\Ana Maria""#
        );
    }

    #[test]
    fn the_windows_task_xml_scopes_logon_to_the_user_with_no_time_or_battery_cutoff() {
        let xml = windows_task_xml(
            r"HOST\Ana & Bob",
            &PathBuf::from(r"C:\Program Files\rgy\searchd.exe"),
            &args(&[
                "--root",
                r"C:\Users\Ana Maria",
                "--listen",
                "pipe:rgy-searchd-ana",
            ]),
        );
        assert!(
            xml.contains("<UserId>HOST\\Ana &amp; Bob</UserId>"),
            "{xml}"
        );
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<RestartOnFailure>"));
        assert!(xml.contains(r#"<Command>"C:\Program Files\rgy\searchd.exe"</Command>"#));
        assert!(xml.contains(
            r#"<Arguments>--root "C:\Users\Ana Maria" --listen pipe:rgy-searchd-ana</Arguments>"#
        ));
        assert!(xml.contains(r"<WorkingDirectory>C:\Users\Ana Maria</WorkingDirectory>"));
    }

    #[test]
    fn the_task_xml_quotes_the_program_the_way_the_command_line_does() {
        let binary = PathBuf::from(r"C:\Program Files\rgy\searchd.exe");
        let xml = windows_task_xml(r"HOST\Ana", &binary, &args(&["--json"]));
        assert!(
            xml.contains(r#"<Command>"C:\Program Files\rgy\searchd.exe"</Command>"#),
            "{xml}"
        );
        assert!(
            xml.contains(&format!(
                "<Command>{}</Command>",
                xml_escape(&windows_task_command(&binary, &[]))
            )),
            "{xml}"
        );
    }

    #[test]
    fn windows_hidden_launch_wraps_behind_helper_and_preserves_working_directory() {
        let helper = Path::new(r"C:\Program Files\rgy\rgy-launch.exe");
        let binary = Path::new(r"C:\Program Files\rgy\searchctl.exe");
        let base_args = args(&[
            "serve",
            "--listen",
            "pipe:rgy-retrieval-dan",
            "--root",
            r"C:\Users\Ana Maria",
        ]);
        let (cmd, wrapped_args) = windows_hidden_launch(Some(helper), false, binary, &base_args);
        assert_eq!(cmd, helper);
        assert_eq!(wrapped_args[0], r"C:\Program Files\rgy\searchctl.exe");
        assert_eq!(&wrapped_args[1..], &base_args[..]);

        let xml = windows_task_xml(r"HOST\Ana", &cmd, &wrapped_args);
        assert!(
            xml.contains(r#"<Command>"C:\Program Files\rgy\rgy-launch.exe"</Command>"#),
            "{xml}"
        );
        assert!(
            xml.contains(
                r#"<Arguments>"C:\Program Files\rgy\searchctl.exe" serve --listen pipe:rgy-retrieval-dan --root "C:\Users\Ana Maria"</Arguments>"#
            ),
            "{xml}"
        );
        assert!(
            xml.contains(r"<WorkingDirectory>C:\Users\Ana Maria</WorkingDirectory>"),
            "{xml}"
        );

        let (det_cmd, det_args) = windows_hidden_launch(Some(helper), true, binary, &base_args);
        assert_eq!(det_cmd, helper);
        assert_eq!(det_args[0], "--detach");
        assert_eq!(det_args[1], r"C:\Program Files\rgy\searchctl.exe");

        let (raw_cmd, raw_args) = windows_hidden_launch(None, false, binary, &base_args);
        assert_eq!(raw_cmd, binary);
        assert_eq!(raw_args, base_args);
    }

    #[test]
    fn the_sysv_script_is_lsb_and_keeps_what_the_daemon_says() {
        let binary = PathBuf::from("/opt/rgy tools/searchd");
        let text = sysv_script(
            &binary,
            &args(&["--root", "/root/my docs", "--listen", "uds:/tmp/x.sock"]),
            "rgy-searchd",
            "ana",
            Some("/var/log/rgy-searchd.log"),
            Some("/home/ana"),
        );
        assert!(
            text.starts_with("#!/bin/sh\n### BEGIN INIT INFO\n"),
            "{text}"
        );
        assert!(text.contains("# Provides:          rgy-searchd"), "{text}");
        assert!(text.contains("# Default-Start:     2 3 4 5"), "{text}");
        assert!(text.contains(r#""/opt/rgy tools/searchd""#), "{text}");
        assert!(
            text.contains(r#"cd -- "/root/my docs" && export HOME="/home/ana" && exec"#),
            "{text}"
        );
        assert!(!text.contains("-c cd"), "{text}");
        assert!(
            text.contains(r#"2>&1 &"#) && text.contains(">> '/var/log/rgy-searchd.log'"),
            "{text}"
        );
        assert!(!text.contains("> /dev/null 2>&1"), "{text}");
        assert!(text.contains(r#"if ! kill -0 "$pid""#), "{text}");
        assert!(text.contains("did not stay up"), "{text}");
        assert!(text.contains("start) start; exit $? ;;"), "{text}");
    }

    #[test]
    fn a_script_with_no_log_file_still_lets_its_caller_return() {
        let binary = PathBuf::from("/opt/rgy/searchd");
        let openrc = openrc_script(&binary, &args(&["--root", "/root"]), "x", "u", None, None);
        assert!(!openrc.contains("output_log="), "{openrc}");
        assert!(!openrc.contains("start_pre()"), "{openrc}");

        let runit = runit_run(&binary, &args(&["--root", "/root"]), "x", "u", None, None);
        assert!(runit.contains("exec 2>&1"), "{runit}");
        assert!(!runit.contains(">> "), "{runit}");
        assert!(!runit.contains("chpst -u 'u' mkdir"), "{runit}");

        let sysv = sysv_script(&binary, &args(&["--root", "/root"]), "x", "u", None, None);
        assert!(sysv.contains("> /dev/null 2>&1"), "{sysv}");
        assert!(sysv.contains(r#"rgy_log=''"#), "{sysv}");
        assert!(sysv.contains(r#"if [ -n "$rgy_log" ]; then"#), "{sysv}");
    }

    #[test]
    fn the_openrc_script_quotes_its_arguments_for_the_eval() {
        let binary = PathBuf::from("/opt/rgy tools/searchd");
        let text = openrc_script(
            &binary,
            &args(&["--root", "/root/my docs", "--listen", "uds:/tmp/x.sock"]),
            "rgy-searchd",
            "ana",
            Some("/var/log/rgy-searchd.log"),
            Some("/home/ana"),
        );
        assert!(text.starts_with("#!/sbin/openrc-run\n"), "{text}");
        assert!(text.contains("command='/opt/rgy tools/searchd'"), "{text}");
        assert!(
            text.contains(r"'\''--root'\''"),
            "the arguments are not quoted for the eval: {text}"
        );
        assert!(text.contains("'/root/my docs'"), "{text}");
        assert!(text.contains("command_user='ana'"), "{text}");
        assert!(text.contains("export HOME='/home/ana'"), "{text}");
        assert!(text.contains("supervisor=\"supervise-daemon\""), "{text}");
        assert!(
            text.contains("output_log='/var/log/rgy-searchd.log'")
                && text.contains("error_log='/var/log/rgy-searchd.log'"),
            "{text}"
        );
        assert!(text.contains("depend() {"), "{text}");
    }

    #[test]
    fn the_runit_script_execs_the_daemon_as_the_user() {
        let binary = PathBuf::from("/opt/rgy tools/searchd");
        let text = runit_run(
            &binary,
            &args(&["--root", "/root/my docs", "--listen", "uds:/tmp/x.sock"]),
            "rgy-searchd",
            "ana",
            Some("/var/log/rgy-searchd.log"),
            Some("/home/ana"),
        );
        assert!(text.starts_with("#!/bin/sh\n"), "{text}");
        assert!(
            text.contains("exec >> '/var/log/rgy-searchd.log' 2>&1"),
            "{text}"
        );
        assert!(text.contains("cd '/root/my docs' || exit 1"), "{text}");
        assert!(text.contains("export HOME='/home/ana'"), "{text}");
        assert!(
            text.contains(
                "exec chpst -u 'ana' '/opt/rgy tools/searchd' '--root' '/root/my docs' '--listen' \
                 'uds:/tmp/x.sock'"
            ),
            "{text}"
        );
    }

    #[test]
    fn the_desktop_entry_doubles_the_percent() {
        let binary = PathBuf::from("/opt/rgy tools/searchd");
        let text = xdg_desktop(
            &binary,
            &args(&["--root", "/100% docs", "--listen", "uds:/tmp/x.sock"]),
            "rgy-searchd",
        );
        assert!(text.starts_with("[Desktop Entry]\n"), "{text}");
        assert!(text.contains("Type=Application"), "{text}");
        assert!(text.contains("Terminal=false"), "{text}");
        assert!(
            text.contains(r#"Exec="/opt/rgy tools/searchd" "--root" "/100%% docs""#),
            "{text}"
        );
    }

    #[test]
    fn every_script_carries_the_command_line_it_registers() {
        let binary = PathBuf::from("/opt/rgy/searchd");
        let expected = r#"# rgy-command: "/opt/rgy/searchd" "--root" "/root/my docs""#;
        for text in [
            openrc_script(
                &binary,
                &args(&["--root", "/root/my docs"]),
                "x",
                "u",
                None,
                None,
            ),
            runit_run(
                &binary,
                &args(&["--root", "/root/my docs"]),
                "x",
                "u",
                None,
                None,
            ),
            sysv_script(
                &binary,
                &args(&["--root", "/root/my docs"]),
                "x",
                "u",
                None,
                None,
            ),
        ] {
            assert!(text.contains(expected), "{text}");
            assert_eq!(
                crate::root_of(expected),
                Some("/root/my docs".to_string()),
                "the reader does not see the root the line names"
            );
        }
    }
}
