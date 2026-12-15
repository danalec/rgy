// SPDX-License-Identifier: Apache-2.0

//! The text the user gets to read and edit.
//!
//! The unit and the plist are written out as files, in full: a user who
//! wants a different `Restart=`, a different limit, or an extra argument
//! edits the file rather than looking for a flag this tool happens to
//! support. Windows has no file form for a scheduled task, so the command
//! line *is* the artifact — it is printed for the user to read, and it is
//! the same line the tool hands to `schtasks`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use std::path::{Path, PathBuf};

use crate::display_path;

/// The directory the daemon indexes, read out of the arguments.
///
/// The arguments carry the root (`--root <dir>`), and the artefact says
/// the same directory twice: once as the tree to walk, once as the place
/// to walk it from. One source of truth — the arguments — so the two can
/// never disagree.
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

/// The systemd user unit that starts the daemon at login.
///
/// The directives that matter are all here, in the open:
///
///   * `WantedBy=default.target` — the user's own target, so the unit
///     starts with the session and not with the machine's boot.
///   * `Restart=on-failure` — the daemon comes back when it dies, which is
///     the other half of "the daemon is there when the user needs it".
///   * `WorkingDirectory=` — the directory the daemon indexes. It is
///     written out because the default is not it: a user unit starts in
///     the home directory, and the daemon has to be told the tree it walks
///     rather than the one it happens to inherit.
///
/// The unit is a *user* unit: it needs no root, it follows the user, and
/// it stops with the session.
pub fn systemd_unit(binary: &Path, args: &[String], unit_name: &str) -> String {
    let mut exec = format!("ExecStart={}", quote_systemd(&display_path(binary)));
    for arg in args {
        exec.push(' ');
        exec.push_str(&quote_systemd(arg));
    }

    // The working directory is the tree the daemon indexes, read out of
    // the arguments. A unit with no root in its arguments says nothing
    // about where it runs, and the platform's default is not a promise.
    //
    // The path is written bare: systemd's `WorkingDirectory=` is a path,
    // not a word list, and it takes the quotes as part of the path. A
    // path with a space in it is fine -- the whole rest of the line is
    // the path.
    let workdir = match working_directory(args) {
        Some(dir) => format!("WorkingDirectory={dir}\n"),
        None => String::new(),
    };

    format!(
        r#"# SPDX-License-Identifier: Apache-2.0
#
# rgy search daemon, started at login by the user's systemd manager.
#
# Written by rgy-autostart as plain text: edit it, then run
#   systemctl --user daemon-reload
#   systemctl --user enable --now {unit}
# to pick the change up. To remove it:
#   systemctl --user disable --now {unit}
# and delete this file.
[Unit]
Description=rgy search daemon
After=default.target

[Service]
Type=simple
{exec}
{workdir}Restart=on-failure
RestartSec=5s

[Install]
WantedBy=default.target
"#,
        unit = unit_name,
        exec = exec,
        workdir = workdir,
    )
}

/// The launchd agent that starts the daemon at login.
///
/// `RunAtLoad` starts it when the agent is loaded — at login — and
/// `KeepAlive` brings it back when it exits, which is launchd's word for
/// the same thing `Restart=` means to systemd.
/// A word, quoted for a POSIX shell.
///
/// Single quotes make every character literal, which is what a path that
/// came from the user needs: a `$`, a backtick or a space in a directory
/// name is the directory's name and nothing else. The apostrophe is the
/// one character single quotes cannot carry, and it is written the way
/// every shell script writes it.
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

/// A word, quoted only when it has to be.
///
/// `command_args` is a whole word list that `rc.subr` reads with an eval,
/// and the list is then written as ONE shell word itself. Quoting every
/// inner word would nest one level of escaping inside another and leave a
/// line nobody can read; quoting only what needs it leaves the common line
/// plain and still carries a path with a space in it as one word.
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

/// A word, quoted for a string that a shell will read a second time.
///
/// `su -c '<a string>'` and `sh -c '<a string>'` hand the string to a
/// shell, which parses it again: the quoting around each word has to
/// survive the first pass. Double quotes do that, and the four characters
/// a double-quoted string still treats specially are escaped.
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

/// The command line as a string a shell reads a second time.
///
/// `exec` in front of it is what keeps the pid: a supervisor that starts
/// `sh -c 'exec ...'` has to be looking at the daemon's own process, not
/// at a shell that outlives it by accident.
fn sh_command_inner(binary: &Path, args: &[String]) -> String {
    let mut out = format!("exec {}", quote_sh_inner(&display_path(binary)));
    for arg in args {
        out.push(' ');
        out.push_str(&quote_sh_inner(arg));
    }
    out
}

/// A word, quoted for a desktop entry's `Exec` key.
///
/// The desktop entry specification quotes with double quotes and escapes
/// four characters; `%` is doubled as well, because a single one is a
/// field code and `%f` in a path is a file name the session invents.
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

/// The directory a diagnostics file lives in, as a shell word.
///
/// A path with no directory in it is in the working directory, which the
/// shell spells `.` and `dirname` would spell as nothing.
fn log_dir_of(log: &str) -> String {
    match std::path::Path::new(log).parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.display().to_string(),
        _ => ".".to_string(),
    }
}

/// The command line in the one form this tool reads back.
///
/// A script carries its command line in the shape its own manager parses,
/// and those shapes differ: OpenRC evals a quoted word list, runit reads a
/// shell line, SysV passes a string through `su -c`. The doctor has one
/// question — which root does this entry walk — and answering it would
/// take a parser per shape. So each script also carries this comment, in
/// the canonical form the Windows task's command line already uses, and
/// one reader serves every form.
fn read_back_command(binary: &Path, args: &[String]) -> String {
    let mut out = quote_systemd(&display_path(binary));
    for arg in args {
        out.push(' ');
        out.push_str(&quote_systemd(arg));
    }
    out
}

/// The OpenRC service script that starts the daemon at boot.
///
/// A **system** service: OpenRC has no user manager to arm, so the script
/// lives in `/etc/init.d` and drops to the user with `command_user`. That
/// is the shape of the platform, not a choice — the daemon indexes the
/// user's tree and must run as that user, and only root can put a script
/// in `/etc/init.d`.
///
/// `supervisor=supervise-daemon` is the restart policy: OpenRC's own
/// supervisor brings the daemon back when it dies, which is what
/// systemd's `Restart=on-failure` is on the other side.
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
    // OpenRC's own two settings for where a supervised program's streams
    // go. Without them `supervise-daemon` sends both to the null device --
    // measured, not assumed: a program that said something on either
    // stream left no file at all -- so what the daemon says before it
    // takes its own diagnostics file over would be lost.
    let streams = match log {
        Some(log) => format!("output_log={log}\nerror_log={log}\n", log = quote_sh(log)),
        None => String::new(),
    };
    // The directory and the file are made by the account that will own
    // them, and `start_pre` is where OpenRC lets a service do that: the
    // supervisor opens the log as root, and a file root created is one the
    // daemon -- which runs as `command_user` -- cannot open, while a
    // directory root made is one it cannot bind a socket in.
    // The account's own HOME, exported for the program that runs as it.
    // A supervisor starts the daemon with ITS environment, which is root's:
    // measured on runit, the daemon ran as the user and still computed its
    // index under `/root/.cache`, where it cannot write. `su` sets HOME for
    // its target; `chpst` and a supervisor's setuid do not.
    let home_line = match home {
        Some(home) => format!("export HOME={home}\n", home = quote_sh(home)),
        None => String::new(),
    };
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

/// The runit `run` script that starts the daemon at boot.
///
/// runit supervises a directory: `/etc/sv/<name>/run` is the program, and
/// the link under `/var/service` is what puts it in the runlevel. The
/// script never returns — runit restarts it when it exits.
///
/// `chpst -u <user>` is the drop to the user, for the same reason OpenRC's
/// `command_user` is: the supervisor is root, the daemon is the user.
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
            // The account's own HOME: `chpst -u` drops the user and keeps
            // the environment, and the environment is the supervisor's.
            Some(home) => format!("export HOME={home}", home = quote_sh(home)),
            None => String::new(),
        },
        streams = match log {
            // The file is opened for append, so a restart keeps what the
            // run before it said. Without a file the streams go to runsv's
            // own log, which is where runit puts them by default.
            //
            // The directory and the file are made by the account that will
            // own them: the redirect below runs as root, and a file root
            // created is one the daemon -- which `chpst` drops to the user
            // -- cannot open.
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

/// The SysV init script that starts the daemon at boot.
///
/// The script is an LSB one: the header block is what `update-rc.d`,
/// `chkconfig` and `insserv` read to decide the runlevels, and the
/// arguments are the four every init script has.
///
/// The command line is held as one string with a second round of quoting
/// around each word, because the start goes through `su -c` (as root) or
/// `sh -c`, and both hand the string to a shell: a path with a space in
/// it that is quoted once is two words by the time the daemon sees it.
pub fn sysv_script(
    binary: &Path,
    args: &[String],
    name: &str,
    user: &str,
    log: Option<&str>,
    home: Option<&str>,
) -> String {
    let workdir = working_directory(args).unwrap_or_else(|| "/".to_string());
    // The directory is entered inside the command string, and not by the
    // script itself, because the daemon is started by `su -c`: a `cd`
    // outside the string moves the script's own shell, not the daemon's.
    let home_prefix = match home {
        // `su` sets HOME for its target, but the branch that runs the
        // command through `sh -c` does not, and the entry has to mean the
        // same thing whichever way it is started.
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
            // Append, so a restart keeps what the run before it said.
            Some(log) => format!(">> {log} 2>&1", log = quote_sh(log)),
            None => "> /dev/null 2>&1".to_string(),
        },
    )
}

/// The rc.d service script that starts the daemon at boot (FreeBSD).
///
/// The daemon runs under `daemon(8)`, and every option here was measured on
/// FreeBSD 15.1:
///
///   * `-f` closes the standard descriptors, so a caller that READS the
///     start's output is not left waiting for a daemon that holds its pipe;
///   * `-r -R 5` is the restart policy: killing the child brings a new one
///     back after five seconds;
///   * `-u <user>` is the drop to the user. `rc.subr`'s own `command_user`
///     did NOT drop it -- the program ran as uid 0 with it set;
///   * `-o <log>` sends the daemon's words to the diagnostics file, which
///     `start_precmd` has already made as the account that will own it: a
///     file root opens is one the daemon cannot open;
///   * `-P <pidfile>` is the pid `rc.subr` reads, and it is the supervisor's.
///
/// The service name is spelled the way `rc.subr` can read: it builds its
/// variables from the name, and a dash turned `rgy-dash` into
/// `-dash_program`, which fails the start.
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

    // The daemon's own words, as `daemon` is given them: rc.subr reads
    // `command_args` with an eval, so a single-quoted word survives -- and
    // a directory with a space in it arrives as one argument (measured).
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

    // The directory and the file are made by the account that will own
    // them, before the supervisor opens the log: `start_precmd` is where
    // rc.subr lets a service do that.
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

/// The XDG autostart entry: the daemon started with the desktop session.
///
/// This is the fallback for a machine whose service manager has no user
/// mode and no root to install a system one — and for a machine with no
/// service manager this tool writes for at all. It starts the daemon when
/// the user logs into a desktop session, which is weaker than a service
/// and is what the note on the install says.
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

pub fn launchd_plist(binary: &Path, args: &[String], label: &str) -> String {
    let mut program = format!(
        "        <string>{}</string>\n",
        xml_escape(&display_path(binary))
    );
    for arg in args {
        program.push_str(&format!("        <string>{}</string>\n", xml_escape(arg)));
    }

    // The working directory is the tree the daemon indexes, read out of
    // the arguments. launchd starts a job in `/`, and a daemon that
    // inherits `/` walks the whole disk from the top -- every permission
    // error on the way.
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

/// Wrap a Windows login command behind the GUI-subsystem helper
/// (`rgy-launch.exe`) when it is present, so Task Scheduler and
/// `HKCU\...\Run` never create a console or Windows Terminal window at logon.
///
/// When `helper` is `Some`, returns `(helper, [--detach,] <binary>, args...)`;
/// otherwise returns `(binary, args)` unchanged.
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

/// The program command line a scheduled task runs.
///
/// The task scheduler has no file form, so this line *is* the artifact:
/// it is printed for the user to read, and it is what the tool hands to
/// `schtasks`.
///
/// The arguments are quoted when they have to be. The root the daemon
/// indexes is the user's home directory, and a home directory can be
/// `C:\Users\Ana Maria` — an unquoted path with a space in it is two
/// arguments, and the daemon would walk `C:\Users\Ana` instead.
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

/// The Task Scheduler 1.2 XML for a per-user logon task.
///
/// `schtasks /Create /SC ONLOGON` without XML registers a logon trigger for
/// *every* user on the machine, which Windows refuses with `Access is denied`
/// unless the caller is elevated — and it leaves `ExecutionTimeLimit` at 72
/// hours and `DisallowStartIfOnBatteries` enabled. Scoping `<LogonTrigger>`
/// to `<UserId>` works without administrator rights, keeps the daemon running
/// past 72 hours and on battery, and restarts it on failure.
pub fn windows_task_xml(user: &str, binary: &Path, args: &[String]) -> String {
    let user = xml_escape(user);
    // The program is quoted, exactly as the command line quotes it. The
    // task scheduler renders the `<Command>` element verbatim, so an
    // unquoted path with a space in it is two words — `C:\Program` and
    // `Files\rgy\searchd.exe` — and the task runs a program that is not
    // there. The release installs under `C:\Program Files`, so this is
    // the ordinary path and not an edge one.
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

/// The `schtasks` line, as it is typed in `cmd.exe`.
///
/// The inner quotes of the `/TR` value are escaped the way `cmd.exe`
/// needs them. The tool itself passes the value as one argument, so it
/// does not depend on that escaping — the line is here so the user can
/// see, copy, and re-run it.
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

/// A systemd word, quoted.
///
/// systemd's `Exec` lines take C-style quoting, so a path with a space —
/// or a backslash, on the odd system — has to be quoted and escaped.
/// Without it the unit file names the wrong binary, and the failure shows
/// up at login, where nobody is looking.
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

/// XML text, escaped.
///
/// The plist is XML, and a path with an ampersand in it — a name like
/// `A & B` — has to be escaped or the plist does not parse, and launchd
/// says nothing useful about it.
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
        assert!(unit.contains("WantedBy=default.target"), "{unit}");
        assert!(unit.contains("[Install]"), "{unit}");
        assert!(unit.contains("[Service]"), "{unit}");
    }

    #[test]
    fn the_unit_is_a_user_unit_and_asks_for_no_elevation() {
        let unit = systemd_unit(
            &PathBuf::from("/opt/rgy/bin/searchd"),
            &[],
            "rgy-searchd.service",
        );
        // A system unit would tie itself to the machine's boot; this one
        // ties itself to the user's session.
        assert!(!unit.contains("multi-user.target"), "{unit}");
        assert!(!unit.contains("sudo"), "{unit}");
        assert!(!unit.contains("pkexec"), "{unit}");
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
        // Limited rights: the task runs as the user, with no elevation.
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
        // The path is bare: systemd's WorkingDirectory= takes the quotes
        // as part of the path, and a quoted path is "not absolute".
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

    /// The task runs the program the command line runs.
    ///
    /// The scheduler renders the `<Command>` element verbatim, so the
    /// quotes have to be in the XML: a path with a space in it that is
    /// written bare is two words, and the task runs `C:\Program`.
    #[test]
    fn the_task_xml_quotes_the_program_the_way_the_command_line_does() {
        let binary = PathBuf::from(r"C:\Program Files\rgy\searchd.exe");
        let xml = windows_task_xml(r"HOST\Ana", &binary, &args(&["--json"]));
        assert!(
            xml.contains(r#"<Command>"C:\Program Files\rgy\searchd.exe"</Command>"#),
            "{xml}"
        );
        // The same program, in the same words, as the line the tool hands
        // to `schtasks`.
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

    /// The SysV script is an LSB one, and it closes the daemon's own
    /// standard streams.
    ///
    /// A daemon that kept them would keep alive the pipe whatever ran the
    /// script is reading, and a `start` whose caller reads its output
    /// would never return — which is not a slow install but a hung one.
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
        // The space in both the program and the root survives the second
        // round of parsing that `su -c` and `sh -c` do: the inner quoting
        // is what keeps one word one word.
        assert!(text.contains(r#""/opt/rgy tools/searchd""#), "{text}");
        // The account's own HOME is exported for the program that runs as
        // it: `su` sets it, and the branch that goes through `sh -c` does
        // not, and a daemon that computes its index under root's home
        // cannot save it.
        assert!(
            text.contains(r#"cd -- "/root/my docs" && export HOME="/home/ana" && exec"#),
            "{text}"
        );
        assert!(!text.contains("-c cd"), "{text}");
        // The streams go to the diagnostics file and not to the null
        // device: a daemon that kept the script's own streams keeps alive
        // the pipe its caller is reading, and a program that says
        // something before it takes its own `--log` file over -- a
        // linker failure, a refused argument -- has nowhere else to say it.
        assert!(
            text.contains(r#"2>&1 &"#) && text.contains(">> '/var/log/rgy-searchd.log'"),
            "{text}"
        );
        assert!(!text.contains("> /dev/null 2>&1"), "{text}");
        // A start that reports a process that is already gone is a start
        // that lies, and the caller reads its exit status as "the daemon
        // is up".
        assert!(text.contains(r#"if ! kill -0 "$pid""#), "{text}");
        assert!(text.contains("did not stay up"), "{text}");
        assert!(text.contains("start) start; exit $? ;;"), "{text}");
    }

    /// Without a diagnostics file the streams still leave the script's
    /// caller, and go to the null device.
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

        // The SysV script names an empty log, and the redirect is to the
        // null device: the prepare is there, and it is guarded by the empty
        // name, so nothing is made and nothing is appended.
        let sysv = sysv_script(&binary, &args(&["--root", "/root"]), "x", "u", None, None);
        assert!(sysv.contains("> /dev/null 2>&1"), "{sysv}");
        assert!(sysv.contains(r#"rgy_log=''"#), "{sysv}");
        assert!(sysv.contains(r#"if [ -n "$rgy_log" ]; then"#), "{sysv}");
    }

    /// The OpenRC script's arguments are quoted for the shell that evals
    /// them, so a directory with a space in it is one word.
    ///
    /// OpenRC reads `command_args` with an `eval`, and that is measured,
    /// not assumed: `'/root/my docs'` inside the value arrives as one
    /// argument, and `--root /root/my docs` arrives as two.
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
        // OpenRC's own two settings, measured: without them
        // `supervise-daemon` sends both streams to the null device.
        assert!(
            text.contains("output_log='/var/log/rgy-searchd.log'")
                && text.contains("error_log='/var/log/rgy-searchd.log'"),
            "{text}"
        );
        assert!(text.contains("depend() {"), "{text}");
    }

    /// The runit script never returns: it is the program the supervisor
    /// runs, and it drops to the user before starting the daemon.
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

    /// The desktop entry is the spec's quoting, and `%` is doubled: a
    /// single one is a field code, and `%f` in a path is a file name the
    /// session invents.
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

    /// Every script says which command line it registers, in one form the
    /// tool reads back — the manager's own form differs, and one reader
    /// serves none of them.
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
