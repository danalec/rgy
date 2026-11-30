// SPDX-License-Identifier: Apache-2.0

//! The Windows login entry.
//!
//! Two mechanisms, in order of preference:
//!
//!   * a **Task Scheduler task** with a logon trigger, created with
//!     `schtasks`. It is visible in Task Scheduler, it runs at `LIMITED`
//!     rights under the user's own account (no elevation, and no password
//!     stored), and it is the mechanism the parity row asks for.
//!   * the **`HKCU\...\Run` value**, used when the task tool is not there.
//!     It is the older mechanism and the weaker one: nothing for the user
//!     to look at but a string in regedit, and no restart policy.
//!
//! The task scheduler has no file form, so the artifact on this platform is
//! the command line — and the tool prints it, so the user can read what
//! was registered and run it again by hand.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use std::path::Path;

use crate::render::{windows_task_command, windows_task_xml};

/// The state of a Windows service, read from `sc query`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    Running,
    StartPending,
    Stopped,
    Other,
}

impl ServiceState {
    /// Whether the service process is alive (starting or running).
    pub fn is_active(self) -> bool {
        matches!(self, ServiceState::Running | ServiceState::StartPending)
    }
}

/// The current Windows account in `DOMAIN\user` (or `user`) form.
fn current_user_from(domain: Option<&str>, user: Option<&str>) -> Option<String> {
    let user = user.map(str::trim).filter(|s| !s.is_empty())?;
    match domain.map(str::trim).filter(|s| !s.is_empty()) {
        Some(domain) => Some(format!("{domain}\\{user}")),
        None => Some(user.to_string()),
    }
}

/// Encode UTF-8 text as UTF-16LE with a BOM — the encoding `schtasks /XML`
/// expects when the XML header declares `encoding="UTF-16"`.
fn encode_utf16le_bom(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// Is the task scheduler's command line there?
///
/// Only the *spawn* is tested: `schtasks` is on every Windows, but it can
/// be missing from a trimmed-down image, and a tool that assumes it is
/// there fails with a message nobody can act on.
pub fn startup_task_tool_available() -> bool {
    std::process::Command::new("schtasks")
        .arg("/?")
        .output()
        .is_ok()
}

/// Create (or replace) the startup task.
///
/// `schtasks /Create` with an existing name and `/F` replaces the task, so
/// installing twice leaves one task and not two.
///
/// Uses `/XML` with a `<LogonTrigger>` scoped to the current user's `<UserId>`:
/// `schtasks /SC ONLOGON` without XML registers a logon trigger for every user
/// on the machine, which Windows refuses with `Access is denied` for any
/// non-elevated account, and imposes a 72-hour execution cap and battery
/// restrictions that kill a background daemon.
pub fn install_task(task_name: &str, binary: &Path, args: &[String]) -> Result<(), String> {
    let user = current_user_from(
        std::env::var("USERDOMAIN").ok().as_deref(),
        std::env::var("USERNAME").ok().as_deref(),
    );
    if let Some(user) = user {
        let xml = windows_task_xml(&user, binary, args);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let xml_path =
            std::env::temp_dir().join(format!("rgy-autostart-{}-{stamp}.xml", std::process::id()));
        std::fs::write(&xml_path, encode_utf16le_bom(&xml))
            .map_err(|e| format!("could not write temporary task XML: {e}"))?;
        let output = std::process::Command::new("schtasks")
            .arg("/Create")
            .arg("/TN")
            .arg(task_name)
            .arg("/XML")
            .arg(&xml_path)
            .arg("/F")
            .output();
        let _ = std::fs::remove_file(&xml_path);
        let output = output.map_err(|e| format!("schtasks could not be started: {e}"))?;
        return if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "schtasks refused to create the task: {}",
                message(&output.stderr, &output.stdout)
            ))
        };
    }

    let command = windows_task_command(binary, args);
    let output = std::process::Command::new("schtasks")
        .arg("/Create")
        .arg("/TN")
        .arg(task_name)
        .arg("/TR")
        .arg(&command)
        .arg("/SC")
        .arg("ONLOGON")
        .arg("/IT")
        .arg("/RL")
        .arg("LIMITED")
        .arg("/F")
        .output()
        .map_err(|e| format!("schtasks could not be started: {e}"))?;

    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "schtasks refused to create the task: {}",
            message(&output.stderr, &output.stdout)
        ))
    }
}

/// Start whichever Windows login entry is registered for `task_name`/`value_name`.
///
/// Prefers the Task Scheduler task (`schtasks /Run`), and falls back to
/// spawning the command recorded in `HKCU\...\Run` detached with no console
/// window when only the registry fallback is registered.
pub fn start_registered(task_name: &str, value_name: &str) -> Result<(), String> {
    let state = status(task_name, value_name);
    if state.task.is_some() {
        return run_task(task_name);
    }
    let Some(data) = state.run_value else {
        return Err(format!(
            "no startup entry named `{task_name}` is registered — run `rgy-autostart install` first"
        ));
    };
    let words = crate::command_words(&data);
    let Some((program, rest)) = words.split_first() else {
        return Err(format!(
            "the HKCU Run value `{value_name}` is empty — run `rgy-autostart install`"
        ));
    };
    if !Path::new(program).is_file() {
        return Err(format!(
            "the registered binary `{program}` does not exist — run `rgy-autostart install` to refresh it"
        ));
    }
    let mut cmd = std::process::Command::new(program);
    cmd.args(rest)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start `{program}`: {e}"))
}

/// Query a Windows service's state via `sc query <name>`, or `None` if the
/// service is not installed or `sc` is unavailable.
pub fn service_state(service_name: &str) -> Option<ServiceState> {
    let output = std::process::Command::new("sc")
        .arg("query")
        .arg(service_name)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    service_state_from(&text)
}

/// Parse the numeric `STATE` line from `sc query` output (language-independent).
pub fn service_state_from(text: &str) -> Option<ServiceState> {
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key.eq_ignore_ascii_case("STATE") || key.eq_ignore_ascii_case("ESTADO") {
            let code = value.split_whitespace().next()?.parse::<u32>().ok()?;
            return Some(match code {
                1 => ServiceState::Stopped,
                2 => ServiceState::StartPending,
                4 => ServiceState::Running,
                _ => ServiceState::Other,
            });
        }
    }
    None
}

/// The binary path recorded in a registered Windows command line.
pub fn registered_binary(command: &str) -> Option<String> {
    crate::command_words(command).into_iter().next()
}

/// Query a Windows service's configured command line via `sc qc <name>`.
pub fn service_command(service_name: &str) -> Option<String> {
    let output = std::process::Command::new("sc")
        .arg("qc")
        .arg(service_name)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    service_binary_path_from(&text)
}

/// Parse `BINARY_PATH_NAME` from `sc qc` output.
pub fn service_binary_path_from(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key.eq_ignore_ascii_case("BINARY_PATH_NAME")
            || key.to_lowercase().contains("binary_path_name")
            || key.to_lowercase().contains("caminho_bin")
        {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// The account named by `--user <account>` in a Windows service command line.
pub fn service_user_of(command: &str) -> Option<String> {
    let words = crate::command_words(command);
    let mut iter = words.iter();
    while let Some(word) = iter.next() {
        if word == "--user" {
            return iter.next().cloned();
        }
        if let Some(user) = word.strip_prefix("--user=") {
            return Some(user.to_string());
        }
    }
    None
}

/// Run the startup task now.
///
/// A logon trigger is a trigger: `/Create` leaves a task that runs at
/// the next logon and not before. `/Run` starts the one that is there,
/// with the rights it was registered with (`LIMITED`, the user's own),
/// and elevates nothing — the same call Task Scheduler's own "Run"
/// makes.
pub fn run_task(task_name: &str) -> Result<(), String> {
    let output = std::process::Command::new("schtasks")
        .arg("/Run")
        .arg("/TN")
        .arg(task_name)
        .output()
        .map_err(|e| format!("schtasks could not be started: {e}"))?;

    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "schtasks refused to run the task: {}",
            message(&output.stderr, &output.stdout)
        ))
    }
}

/// Delete the startup task. Returns whether it was there.
pub fn remove_task(task_name: &str) -> Result<bool, String> {
    let output = std::process::Command::new("schtasks")
        .arg("/Delete")
        .arg("/TN")
        .arg(task_name)
        .arg("/F")
        .output()
        .map_err(|e| format!("schtasks could not be started: {e}"))?;

    if output.status.success() {
        Ok(true)
    } else {
        let text = message(&output.stderr, &output.stdout);
        if says_missing(&text) {
            Ok(false)
        } else {
            Err(format!("schtasks could not delete the task: {text}"))
        }
    }
}

/// Write the `HKCU\...\Run` value: the fallback mechanism.
///
/// The user's own hive, never the machine's: a machine-wide entry would
/// need an administrator, and the daemon does not need one.
pub fn install_run_value(value_name: &str, binary: &Path, args: &[String]) -> Result<(), String> {
    let data = windows_task_command(binary, args);
    let output = std::process::Command::new("reg")
        .arg("add")
        .arg(crate::RUN_KEY)
        .arg("/v")
        .arg(value_name)
        .arg("/t")
        .arg("REG_SZ")
        .arg("/d")
        .arg(&data)
        .arg("/f")
        .output()
        .map_err(|e| format!("reg could not be started: {e}"))?;

    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "reg refused to write the value: {}",
            message(&output.stderr, &output.stdout)
        ))
    }
}

/// Remove the `HKCU\...\Run` value. Returns whether it was there.
pub fn remove_run_value(value_name: &str) -> Result<bool, String> {
    let output = std::process::Command::new("reg")
        .arg("delete")
        .arg(crate::RUN_KEY)
        .arg("/v")
        .arg(value_name)
        .arg("/f")
        .output()
        .map_err(|e| format!("reg could not be started: {e}"))?;

    if output.status.success() {
        Ok(true)
    } else {
        let text = message(&output.stderr, &output.stdout);
        if says_missing(&text) {
            Ok(false)
        } else {
            Err(format!("reg could not delete the value: {text}"))
        }
    }
}

/// The command line the task runs, if the task is there.
///
/// Read back from the task scheduler rather than from what the tool
/// would write: the user may have changed the task, and the changed task
/// is the one that runs.
pub fn task_command(task_name: &str) -> Option<String> {
    let text = task_query(task_name)?;
    task_field(
        &text,
        &["Task To Run", "Para Executar", "Tarea para ejecutar"],
    )
}

/// The task's status, in the language this Windows speaks.
///
/// "Running" on an English one, "Em execução" on a Portuguese one. The
/// doctor asks whether the daemon is up, and a status that comes back
/// empty because the field was called something else is a status that
/// says nothing about anything.
pub fn task_status(task_name: &str) -> Option<String> {
    let text = task_query(task_name)?;
    task_field(&text, &["Status", "Estado"])
}

/// Whether a status says the task is running now.
pub fn status_is_running(status: &str) -> bool {
    let text = status.to_lowercase();
    text.contains("running") || text.contains("execução") || text.contains("ejecución")
}

/// The task scheduler's own answer about a task.
fn task_query(task_name: &str) -> Option<String> {
    let output = std::process::Command::new("schtasks")
        .arg("/Query")
        .arg("/TN")
        .arg(task_name)
        .arg("/FO")
        .arg("LIST")
        .arg("/V")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

/// The value of a field in the task's listing.
///
/// The field names are the ones the scheduler prints, and it prints them
/// in the system's language. A field this function does not know is a
/// field whose value is not there, and the caller says so rather than
/// guessing.
fn task_field(text: &str, names: &[&str]) -> Option<String> {
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if names.iter().any(|name| key.eq_ignore_ascii_case(name)) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// The `Run` value's data, if the value is there.
pub fn run_value_data(value_name: &str) -> Option<String> {
    let output = std::process::Command::new("reg")
        .arg("query")
        .arg(crate::RUN_KEY)
        .arg("/v")
        .arg(value_name)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    text.lines()
        .find_map(|line| {
            let (name, rest) = line.split_once("REG_SZ")?;
            if name.trim() != value_name {
                return None;
            }
            Some(rest.trim().to_string())
        })
        .filter(|value| !value.is_empty())
}

/// The Windows side, right now.
#[derive(Debug, Clone, Default)]
pub struct State {
    /// The task is there, with the command line it runs.
    pub task: Option<String>,
    /// The `Run` value is there, with its data.
    pub run_value: Option<String>,
}

impl State {
    /// Whether anything at all is registered.
    pub fn registered(&self) -> bool {
        self.task.is_some() || self.run_value.is_some()
    }
}

/// The state of the autostart entry for this user.
pub fn status(task_name: &str, value_name: &str) -> State {
    State {
        task: task_command(task_name),
        run_value: run_value_data(value_name),
    }
}

/// The tool's own message: stderr if there is one, stdout otherwise.
fn message(stderr: &[u8], stdout: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr).trim().to_string();
    if stderr.is_empty() {
        let stdout = String::from_utf8_lossy(stdout).trim().to_string();
        if stdout.is_empty() {
            "(no message)".to_string()
        } else {
            stdout
        }
    } else {
        stderr
    }
}

/// Whether the message says the thing was not there.
///
/// Windows says it in two ways depending on the tool and the version
/// ("The system cannot find the file specified" and "unable to find the
/// specified registry key or value"), and both mean the same thing here:
/// there was nothing to remove.
fn says_missing(text: &str) -> bool {
    let text = text.to_lowercase();
    text.contains("cannot find") || text.contains("unable to find") || text.contains("not found")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn the_task_command_is_quoted_and_carries_the_arguments() {
        let command = windows_task_command(
            &PathBuf::from(r"C:\rgy\searchd.exe"),
            &["--json".to_string()],
        );
        assert_eq!(command, r#""C:\rgy\searchd.exe" --json"#);
    }

    #[test]
    fn a_missing_thing_is_recognised_from_its_message() {
        assert!(says_missing(
            "ERROR: The system cannot find the file specified."
        ));
        assert!(says_missing(
            "ERROR: The system was unable to find the specified registry key or value."
        ));
        assert!(!says_missing("ERROR: Access is denied."));
    }

    #[test]
    fn the_state_knows_when_nothing_is_registered() {
        let state = State::default();
        assert!(!state.registered());
    }

    #[test]
    fn a_field_is_read_out_of_the_task_listing() {
        let listing = "Folder: \\\nTaskName:                         \\rgy-searchd\nStatus:                               Running\nTask To Run:                          C:\\rgy\\searchd.exe --root C:\\Users\\u\n";
        assert_eq!(
            task_field(listing, &["Task To Run", "Para Executar"]),
            Some("C:\\rgy\\searchd.exe --root C:\\Users\\u".to_string())
        );
        assert_eq!(
            task_field(listing, &["Status", "Estado"]),
            Some("Running".to_string())
        );
        assert_eq!(task_field(listing, &["Nothing Like This"]), None);
    }

    #[test]
    fn the_task_listing_is_read_in_the_language_the_windows_speaks() {
        // A Portuguese Windows says "Para Executar" where an English one
        // says "Task To Run". The command line is the same either way.
        let listing = "Nome da Tarefa:                     \\rgy-searchd\nStatus:                               Em execução\nPara Executar:                       C:\\rgy\\searchd.exe\n";
        assert_eq!(
            task_field(listing, &["Task To Run", "Para Executar"]),
            Some("C:\\rgy\\searchd.exe".to_string())
        );
        assert_eq!(
            task_field(listing, &["Status", "Estado"]),
            Some("Em execução".to_string())
        );
    }

    #[test]
    fn a_running_task_says_so_in_any_of_its_languages() {
        assert!(status_is_running("Running"));
        assert!(status_is_running("Em execução"));
        assert!(status_is_running("En ejecución"));
        assert!(!status_is_running("Ready"));
        assert!(!status_is_running("Disabled"));
    }

    #[test]
    fn the_service_state_is_read_by_its_numeric_code() {
        let running = "SERVICE_NAME: rgy-searchd\n        STATE              : 4  RUNNING\n";
        let starting =
            "NOME_DO_SERVIÇO: rgy-searchd\n        ESTADO             : 2  START_PENDING\n";
        let stopped = "SERVICE_NAME: rgy-searchd\n        STATE              : 1  STOPPED\n";
        assert_eq!(service_state_from(running), Some(ServiceState::Running));
        assert_eq!(
            service_state_from(starting),
            Some(ServiceState::StartPending)
        );
        assert_eq!(service_state_from(stopped), Some(ServiceState::Stopped));
        assert!(ServiceState::Running.is_active());
        assert!(ServiceState::StartPending.is_active());
        assert!(!ServiceState::Stopped.is_active());
    }

    #[test]
    fn current_user_joins_domain_and_account() {
        assert_eq!(
            current_user_from(Some("HOST"), Some("dan")),
            Some(r"HOST\dan".to_string())
        );
        assert_eq!(
            current_user_from(None, Some("dan")),
            Some("dan".to_string())
        );
        assert_eq!(current_user_from(Some("HOST"), Some("")), None);
    }

    #[test]
    fn registered_binary_reads_quoted_and_unquoted_commands() {
        assert_eq!(
            registered_binary(r#""C:\Program Files\rgy\searchd.exe" --root C:\Users\dan"#),
            Some(r"C:\Program Files\rgy\searchd.exe".to_string())
        );
        assert_eq!(
            registered_binary(r"C:\rgy\searchd.exe --root C:\Users\dan"),
            Some(r"C:\rgy\searchd.exe".to_string())
        );
    }

    #[test]
    fn service_command_and_user_are_parsed_from_sc_qc() {
        let qc = "SERVICE_NAME: rgy-searchd\n        BINARY_PATH_NAME   : \"C:\\Program Files\\rgy\\searchd.exe\" --service --user \"danalec\"\n";
        let cmd = service_binary_path_from(qc).expect("binary path");
        assert_eq!(
            registered_binary(&cmd),
            Some(r"C:\Program Files\rgy\searchd.exe".to_string())
        );
        assert_eq!(service_user_of(&cmd), Some("danalec".to_string()));
    }
}
