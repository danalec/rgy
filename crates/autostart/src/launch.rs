// SPDX-License-Identifier: AGPL-3.0-only

//! rgy-launch — the Windows GUI-subsystem launcher for rgy's background entries.
//!
//! Why this exists: Windows Task Scheduler (`LogonType = InteractiveToken`),
//! `HKCU\...\Run`, and Start Menu shortcuts create a visible console / Windows
//! Terminal window BEFORE `main()` runs whenever their target executable is a
//! console-subsystem (`IMAGE_SUBSYSTEM_WINDOWS_CUI`) binary. Calling
//! `FreeConsole()` inside `rgxy.exe` or `searchctl.exe` only closes the window
//! after it has already popped up on screen (and under Windows Terminal it can
//! still flash or linger). Making `rgxy.exe` or `searchctl.exe` GUI-subsystem
//! binaries would break interactive `cmd.exe` / PowerShell / `--tui` usage.
//!
//! This binary is compiled with `#![windows_subsystem = "windows"]`
//! (`IMAGE_SUBSYSTEM_WINDOWS_GUI`), so Windows NEVER allocates a console or
//! opens Windows Terminal when starting it. It spawns the target rgy binary
//! with `CREATE_NO_WINDOW` and null standard handles.
//!
//! Security: this is NOT a general-purpose hidden-execution wrapper. It only
//! launches the three rgy product binaries (`rgxy.exe`, `searchctl.exe`,
//! `searchd.exe`) and refuses every other image name.
//!
//! Lifecycle:
//! - Default (Task Scheduler): assigns the child to a Windows Job Object with
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and waits for it to exit, forwarding
//!   its exit code. Task Scheduler therefore tracks the entry as Running,
//!   honours `MultipleInstancesPolicy` and `RestartOnFailure`, and `schtasks
//!   /End` stops both this wrapper and the child together.
//! - `--detach` (Start Menu shortcut and `HKCU\...\Run`): spawns the child
//!   with `CREATE_NO_WINDOW` and exits immediately with status 0.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The only executable file names this launcher will run.
const ALLOWED_BINARIES: &[&str] = &["rgxy.exe", "searchctl.exe", "searchd.exe"];

/// Parsed invocation of `rgy-launch`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LaunchSpec {
    detach: bool,
    target: String,
    args: Vec<String>,
}

/// Parse `rgy-launch [--detach] <binary> [args...]`.
fn parse_args(argv: &[String]) -> Result<LaunchSpec, String> {
    let mut index = 0usize;
    let mut detach = false;
    if argv.get(index).map(String::as_str) == Some("--detach") {
        detach = true;
        index += 1;
    }
    let Some(target) = argv.get(index) else {
        return Err(String::from(
            "usage: rgy-launch [--detach] <rgxy.exe|searchctl.exe|searchd.exe> [args...]",
        ));
    };
    if target.is_empty() {
        return Err(String::from("rgy-launch: empty target binary"));
    }
    Ok(LaunchSpec {
        detach,
        target: target.clone(),
        args: argv[index + 1..].to_vec(),
    })
}

/// Extract the final path component across both `/` and `\` separators.
fn basename_any(raw: &str) -> &str {
    raw.rsplit(['/', '\\']).next().unwrap_or(raw)
}

/// Whether `name` is one of the allowed rgy executables (ASCII case-insensitive).
fn is_allowed_binary(name: &str) -> bool {
    ALLOWED_BINARIES
        .iter()
        .any(|allowed| name.eq_ignore_ascii_case(allowed))
}

/// Resolve the target executable path, enforcing the allowlist.
///
/// Bare filenames (no separator and no drive colon) are resolved beside
/// `self_dir` (this binary's own directory). Explicit paths are kept as given
/// after verifying their file name is in [`ALLOWED_BINARIES`].
fn resolve_target(raw: &str, self_dir: Option<&Path>) -> Result<PathBuf, String> {
    let base = basename_any(raw);
    if !is_allowed_binary(base) {
        return Err(format!(
            "rgy-launch: refusing `{raw}` — only rgxy.exe, searchctl.exe and searchd.exe are permitted"
        ));
    }
    let has_dir = raw.contains('/') || raw.contains('\\') || raw.contains(':');
    if has_dir {
        Ok(PathBuf::from(raw))
    } else if let Some(dir) = self_dir {
        Ok(dir.join(base))
    } else {
        Ok(PathBuf::from(base))
    }
}

#[cfg(windows)]
mod imp {
    use core::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, ExitCode, Stdio};

    /// Create the child console application without creating a console window.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// `JobObjectExtendedLimitInformation` class for `SetInformationJobObject`.
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;

    /// Terminate all processes in the job when the last handle to the job closes.
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[allow(dead_code)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    // Compile-time ABI assertions against Windows SDK `winnt.h`.
    #[cfg(target_pointer_width = "64")]
    const _: () = {
        assert!(core::mem::size_of::<JobObjectBasicLimitInformation>() == 64);
        assert!(core::mem::size_of::<IoCounters>() == 48);
        assert!(core::mem::size_of::<JobObjectExtendedLimitInformation>() == 144);
    };
    #[cfg(target_pointer_width = "32")]
    const _: () = {
        assert!(core::mem::size_of::<JobObjectBasicLimitInformation>() == 48);
        assert!(core::mem::size_of::<IoCounters>() == 48);
        assert!(core::mem::size_of::<JobObjectExtendedLimitInformation>() == 112);
    };

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: u32,
            info: *const c_void,
            length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    struct JobGuard(*mut c_void);

    impl Drop for JobGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    /// Create an unnamed Job Object configured with `KILL_ON_JOB_CLOSE`.
    fn make_kill_on_close_job() -> Option<JobGuard> {
        let handle = unsafe { CreateJobObjectW(core::ptr::null(), core::ptr::null()) };
        if handle.is_null() {
            return None;
        }
        let guard = JobGuard(handle);
        let mut info: JobObjectExtendedLimitInformation = unsafe { core::mem::zeroed() };
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                guard.0,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                (&raw const info).cast::<c_void>(),
                core::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        };
        if ok == 0 { None } else { Some(guard) }
    }

    pub fn launch(detach: bool, target: &Path, args: &[String]) -> ExitCode {
        let mut cmd = Command::new(target);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);

        let Ok(mut child) = cmd.spawn() else {
            return ExitCode::from(1);
        };
        if detach {
            return ExitCode::SUCCESS;
        }

        // Bind the child's lifetime to this wrapper's so `schtasks /End`
        // terminates the child even when the wrapper is killed abruptly.
        let _job = make_kill_on_close_job().inspect(|job| {
            let _ = unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) };
        });

        match child.wait() {
            Ok(status) => {
                let code = status.code().unwrap_or(1);
                ExitCode::from(u8::try_from(code).unwrap_or(1))
            }
            Err(_) => ExitCode::from(1),
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::Path;
    use std::process::ExitCode;

    pub fn launch(_detach: bool, _target: &Path, _args: &[String]) -> ExitCode {
        eprintln!("rgy-launch: this helper is Windows-only");
        ExitCode::from(2)
    }
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Ok(spec) = parse_args(&argv) else {
        return ExitCode::from(2);
    };
    let self_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let Ok(target) = resolve_target(&spec.target, self_dir.as_deref()) else {
        return ExitCode::from(2);
    };
    imp::launch(spec.detach, &target, &spec.args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_string()).collect()
    }

    #[test]
    fn parses_plain_and_detached_invocations() {
        let plain = parse_args(&s(&["rgxy.exe", "--show"])).unwrap();
        assert!(!plain.detach);
        assert_eq!(plain.target, "rgxy.exe");
        assert_eq!(plain.args, s(&["--show"]));

        let detached = parse_args(&s(&[
            "--detach",
            r"C:\Program Files\rgy\searchctl.exe",
            "serve",
            "--listen",
            "registered",
        ]))
        .unwrap();
        assert!(detached.detach);
        assert_eq!(detached.target, r"C:\Program Files\rgy\searchctl.exe");
        assert_eq!(detached.args, s(&["serve", "--listen", "registered"]));
    }

    #[test]
    fn refuses_missing_or_empty_target() {
        assert!(parse_args(&[]).is_err());
        assert!(parse_args(&s(&["--detach"])).is_err());
        assert!(parse_args(&s(&[""])).is_err());
    }

    #[test]
    fn allowlist_permits_only_rgy_binaries() {
        let dir = Path::new("/install/rgy");
        assert_eq!(
            resolve_target("rgxy.exe", Some(dir)).unwrap(),
            PathBuf::from("/install/rgy/rgxy.exe")
        );
        assert_eq!(
            resolve_target("SEARCHCTL.EXE", Some(dir)).unwrap(),
            PathBuf::from("/install/rgy/SEARCHCTL.EXE")
        );
        assert_eq!(
            resolve_target(r"C:\Program Files\rgy\searchd.exe", Some(dir)).unwrap(),
            PathBuf::from(r"C:\Program Files\rgy\searchd.exe")
        );

        for forbidden in [
            "cmd.exe",
            "powershell.exe",
            r"C:\Windows\System32\cmd.exe",
            "rgy-launch.exe",
            "rgy-autostart.exe",
            "calc.exe",
        ] {
            assert!(
                resolve_target(forbidden, Some(dir)).is_err(),
                "{forbidden} must be refused"
            );
        }
    }
}
