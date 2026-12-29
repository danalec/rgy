// SPDX-License-Identifier: AGPL-3.0-only

//! Starting the daemon from the launcher, with no administrator.
//!
//! A launcher whose daemon is not there answers nothing, and the line
//! under the field says so — but saying so is not the same as fixing it.
//! `>daemon` does what the owner of the machine would do by hand: it runs
//! the tool that registers the daemon at login (`rgy-autostart install`,
//! which asks for nothing and elevates nothing — the rule is the tool's,
//! `install.ps1`'s and Scoop's), and on Windows it then asks the task
//! scheduler to start the task **now**, because a logon trigger waits for
//! the next logon and the user wants an answer to this question.
//!
//! On Linux and macOS the install starts the daemon itself (`systemctl
//! --user enable --now`, a launchd bootstrap), so there is no second step.
//!
//! The tool is asked as a program and not linked as a library: the
//! decision of what to register — the home to index, the transport to
//! listen on, what to do when the task tool is missing — is the tool's
//! `main`, and a second implementation here would be a second answer to
//! it. The task's name and the scheduler's call are the library's
//! (`rgy_autostart`), because those are one fact and not a decision.
//!
//! Nothing here is on the window's thread: the caller runs
//! [`start`] on the pool that writes the stores, and what it has to say
//! comes back as a note.

use std::path::{Path, PathBuf};

use rgy_launcher::text::{Lang, Text};

/// The tool that registers the daemon, as the release ships it.
pub const TOOL: &str = if cfg!(windows) {
    "rgy-autostart.exe"
} else {
    "rgy-autostart"
};

/// The tool beside a program of the release.
///
/// The release installs its binaries side by side, and the launcher is
/// one of them. `None` when there is nothing by that name there: a
/// launcher installed alone has no tool to ask, and the sentence for it
/// is the caller's.
pub fn tool_beside(program: &Path) -> Option<PathBuf> {
    let dir = program.parent()?;
    let tool = dir.join(TOOL);
    tool.is_file().then_some(tool)
}

/// The arguments that register the daemon, and nothing more.
pub fn install_args() -> &'static [&'static str] {
    &["install"]
}

/// Whether a program's exit says it did what was asked.
pub(crate) fn ran(status: &std::process::ExitStatus) -> bool {
    status.success()
}

/// What a program said, on its error stream first.
pub(crate) fn said(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    } else {
        stderr
    }
}

/// Run a program to the end, with no window of its own, and say what it
/// said if it refused.
pub(crate) fn run(program: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let mut command = std::process::Command::new(program);
    command.args(args);
    // The launcher has no console: a console program started from it
    // would flash a window for as long as it runs.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .output()
        .map_err(|err| format!("{} could not be started: {err}", program.display()))
}

/// Register the daemon at login, and start it now.
///
/// `Ok` carries the sentence for a daemon that is starting — the launcher
/// asks the daemon again on its clock, so the window does not wait here
/// for it to be up. `Err` carries the reason, in the words the tool or
/// the platform used.
pub fn start(program: &Path, lang: Lang) -> Result<String, String> {
    let words = Text::for_lang(lang);
    let tool = tool_beside(program).ok_or_else(|| words.daemon_tool_missing.to_string())?;
    let output = run(&tool, install_args())?;
    if !ran(&output.status) {
        return Err(format!("{} {}", words.daemon_start_refused, said(&output)));
    }
    // A logon trigger is a trigger: on Windows `install` registers a Task
    // Scheduler logon task (or falls back to an HKCU Run value) that runs at
    // the next logon. Start whichever entry was registered right now so the
    // daemon begins indexing immediately.
    #[cfg(windows)]
    {
        let name = rgy_autostart::default_name(rgy_autostart::detect_platform());
        rgy_autostart::windows::start_registered(name, name)?;
    }
    Ok(words.daemon_started.to_string())
}

/// Spawn an ephemeral, init-free `searchd` beside `program` with `--idle-timeout`
/// so non-systemd users can run `rgxy` on demand with 0 login services registered.
#[cfg(unix)]
#[allow(dead_code)]
pub fn spawn_ephemeral_daemon(program: &Path, idle_timeout: &str) -> Result<(), String> {
    let dir = program
        .parent()
        .ok_or_else(|| "cannot locate searchd beside rgxy".to_string())?;
    let daemon = dir.join("searchd");
    if !daemon.is_file() {
        return Err(format!("searchd not found beside {}", program.display()));
    }
    let home = rgy_autostart::home_dir().ok_or_else(rgy_autostart::no_home)?;
    let cache = rgy_autostart::cache_dir()
        .ok_or_else(|| "no cache directory for searchd socket".to_string())?;
    let sock = rgy_autostart::socket_path_in(&cache);
    let sock = rgy_proto::endpoint::socket_path(&sock).map_err(|e| e.to_string())?;
    if let Some(parent) = sock.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::process::Command::new(&daemon)
        .args([
            "--root",
            &home.to_string_lossy(),
            "--listen",
            &format!("uds:{}", sock.display()),
            "--idle-timeout",
            idle_timeout,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {e}", daemon.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of the test's own.
    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "rgy-rgxy-start-daemon-{name}-{}",
            std::process::id()
        ))
    }

    #[test]
    fn the_tool_is_looked_up_beside_the_program() {
        let dir = scratch("beside");
        let _ = std::fs::remove_dir_all(&dir);
        let program = dir.join(if cfg!(windows) { "rgxy.exe" } else { "rgxy" });
        assert!(tool_beside(&program).is_none(), "nothing is there yet");
        std::fs::create_dir_all(&dir).expect("the folder is made");
        std::fs::write(dir.join(TOOL), b"").expect("the tool is there");
        assert_eq!(tool_beside(&program), Some(dir.join(TOOL)));
        // A folder by the tool's name is not a program.
        let other = scratch("folder");
        let _ = std::fs::remove_dir_all(&other);
        std::fs::create_dir_all(other.join(TOOL)).expect("the folder is made");
        assert!(
            tool_beside(&other.join("rgxy")).is_none(),
            "a folder is not the tool"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn the_tool_is_asked_to_install_and_nothing_else() {
        assert_eq!(install_args(), &["install"]);
        assert_eq!(
            TOOL,
            if cfg!(windows) {
                "rgy-autostart.exe"
            } else {
                "rgy-autostart"
            }
        );
    }

    /// A program that is not there is a sentence, not a panic, and the
    /// sentence names the program.
    #[test]
    fn a_tool_that_cannot_be_started_is_a_sentence() {
        let missing = scratch("missing").join(TOOL);
        let err = run(&missing, &["install"]).expect_err("it is not there");
        assert!(err.contains(TOOL), "{err}");
        assert!(err.contains("could not be started"), "{err}");
    }

    /// A program that refuses is its exit, and what it said is read from
    /// its error stream first.
    #[test]
    fn a_refusal_is_the_exit_and_what_the_program_said() {
        #[cfg(windows)]
        let (program, refuse, obey): (&str, &[&str], &[&str]) = (
            "cmd.exe",
            &["/C", "echo nope 1>&2 & exit /B 1"],
            &["/C", "echo yes"],
        );
        #[cfg(unix)]
        let (program, refuse, obey): (&str, &[&str], &[&str]) =
            ("sh", &["-c", "echo nope 1>&2; exit 1"], &["-c", "echo yes"]);
        let program = Path::new(program);
        let output = run(program, refuse).expect("the program runs");
        assert!(!ran(&output.status), "it refused");
        assert_eq!(said(&output), "nope", "and that is what it said");
        let output = run(program, obey).expect("the program runs");
        assert!(ran(&output.status));
        assert_eq!(said(&output), "yes");
    }

    /// With no tool beside the launcher the sentence says so, in the
    /// user's language.
    #[test]
    fn a_launcher_alone_says_there_is_no_tool() {
        let dir = scratch("alone");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        let program = dir.join("rgxy");
        let english = start(&program, Lang::English).expect_err("no tool");
        assert!(english.contains("rgy-autostart"), "{english}");
        let portuguese = start(&program, Lang::Portuguese).expect_err("no tool");
        assert!(portuguese.contains("rgy-autostart"), "{portuguese}");
        assert_ne!(english, portuguese);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
