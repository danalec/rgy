// SPDX-License-Identifier: AGPL-3.0-only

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
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::render::{windows_hidden_launch, windows_task_command, windows_task_xml};

/// The Windows GUI-subsystem trampoline that starts console binaries with
/// `CREATE_NO_WINDOW` so Task Scheduler and `HKCU\...\Run` never flash or
/// leave a terminal window on screen at logon.
pub const LAUNCH_HELPER_NAME: &str = "rgy-launch.exe";

/// Locate `rgy-launch.exe` beside `binary` (or beside the running
/// `rgy-autostart.exe`), if present on disk.
pub fn launch_helper_beside(binary: &Path) -> Option<PathBuf> {
    if let Some(dir) = binary.parent() {
        let beside = dir.join(LAUNCH_HELPER_NAME);
        if beside.is_file() {
            return Some(beside);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let beside = exe.parent()?.join(LAUNCH_HELPER_NAME);
    beside.is_file().then_some(beside)
}

/// Whether `word` names the `rgy-launch.exe` trampoline.
fn is_launch_helper(word: &str) -> bool {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    base.eq_ignore_ascii_case(LAUNCH_HELPER_NAME)
}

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

/// One of the platform's own tools, with no console window of its own and
/// with a limit on the time it is given.
struct Tool(std::process::Command);

impl Tool {
    fn arg<A: AsRef<std::ffi::OsStr>>(mut self, argument: A) -> Self {
        self.0.arg(argument);
        self
    }

    /// Run the tool to its end, or stop it when it has used its time.
    fn output(self) -> std::io::Result<std::process::Output> {
        let limit = limit_for(&self.0);
        run_within(self.0, limit)
    }
}

/// How long a query is given (`schtasks /Query`, `reg query`, `sc query`).
const QUERY_LIMIT: Duration = Duration::from_secs(10);

/// How long an action is given (`schtasks /Create` or `/Run`, `sc stop`).
///
/// An action can have to start the service that answers it first, and the
/// platform's own wait for a service to start is thirty seconds.
const ACTION_LIMIT: Duration = Duration::from_secs(30);

/// How often a running tool is asked whether it has finished.
const TOOL_POLL: Duration = Duration::from_millis(20);

/// The time a call gets: a query answers in tens of milliseconds on a machine
/// that is up, and an action has a service to wait for.
fn limit_for(command: &std::process::Command) -> Duration {
    let query = command.get_args().next().is_some_and(|first| {
        matches!(
            first.to_string_lossy().to_ascii_lowercase().as_str(),
            "/query" | "query" | "qc" | "/?"
        )
    });
    if query { QUERY_LIMIT } else { ACTION_LIMIT }
}

/// Run a platform tool to its end, and stop it when it has used `limit`.
///
/// `Command::output` waits for as long as the tool runs, and a tool that does
/// not answer holds every caller with it. That happened: a `reg.exe` held by the
/// machine's own servicing kept the launcher's start-up waiting for minutes
/// (2026-12-15). The launcher starts the daemon on the one worker that also
/// saves its settings and its drafts, so a tool that never answers there is a
/// launcher that never saves again. The tool is asked whether it has finished,
/// it is stopped at the deadline, and the callers read the `TimedOut` error as
/// a tool that failed.
fn run_within(
    mut command: std::process::Command,
    limit: Duration,
) -> std::io::Result<std::process::Output> {
    let program = command.get_program().to_string_lossy().to_string();
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn()?;
    // Each pipe has a reader of its own: a tool that writes more than a pipe
    // holds blocks until somebody reads it, and nobody else would.
    let readers = [
        read_on_a_thread(child.stdout.take()),
        read_on_a_thread(child.stderr.take()),
    ];
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if Instant::now() < deadline => std::thread::sleep(TOOL_POLL),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "{program} did not answer in {} s and was stopped",
                        limit.as_secs()
                    ),
                ));
            }
        }
    };
    // A grandchild that inherited a pipe keeps it open past the tool's own exit
    // (`schtasks` starts none, and the rule is not about one tool): what was
    // read by the deadline is the answer, and nothing waits for the rest.
    let [mut stdout, mut stderr] = [Vec::new(), Vec::new()];
    for (bytes, reader) in [&mut stdout, &mut stderr].into_iter().zip(readers) {
        if let Some(heard) = reader {
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                match heard.recv_timeout(left) {
                    Ok(chunk) => bytes.extend_from_slice(&chunk),
                    Err(_) => break,
                }
            }
        }
    }
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// Read a pipe on a thread of its own, handing back what was read as it arrives.
///
/// `read_to_end` waits for the pipe's write end to close before it returns
/// anything, and a grandchild that inherits the pipe keeps it open past the
/// tool's own exit: the answer would never reach the deadline. Reading in
/// chunks sends each one as it lands, so a caller can take what was read by
/// its deadline and not wait for the rest.
fn read_on_a_thread<R: std::io::Read + Send + 'static>(
    pipe: Option<R>,
) -> Option<std::sync::mpsc::Receiver<Vec<u8>>> {
    let pipe = pipe?;
    let (said, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut pipe = pipe;
        let mut buf = [0u8; 8192];
        loop {
            match std::io::Read::read(&mut pipe, &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if said.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    Some(heard)
}

/// One of the platform's own tools, with no console window of its own.
///
/// A `Command` to `schtasks`, `reg`, `sc` or `taskkill` started from a
/// window flashes a console for as long as it runs: the process has no
/// console to inherit, and Windows gives it one. The flag is set here and
/// not at each call, because the rule is about every one of them. So is the
/// limit on the tool's time ([`run_within`]).
fn tool(program: &str) -> Tool {
    // The binding is `mut` for the Windows-only call below and is not
    // `mut` anywhere else: this crate also compiles on the platforms that
    // shell out to `systemctl` and `launchctl`, and a `mut` no branch
    // moves is a warning there — `clippy -D warnings` is the gate.
    #[allow(unused_mut)]
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    Tool(command)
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
    tool("schtasks").arg("/?").output().is_ok()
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
    let helper = launch_helper_beside(binary);
    let (launch_bin, launch_args) = windows_hidden_launch(helper.as_deref(), false, binary, args);
    let user = current_user_from(
        std::env::var("USERDOMAIN").ok().as_deref(),
        std::env::var("USERNAME").ok().as_deref(),
    );
    if let Some(user) = user {
        let xml = windows_task_xml(&user, &launch_bin, &launch_args);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let xml_path =
            std::env::temp_dir().join(format!("rgy-autostart-{}-{stamp}.xml", std::process::id()));
        std::fs::write(&xml_path, encode_utf16le_bom(&xml))
            .map_err(|e| format!("could not write temporary task XML: {e}"))?;
        let output = tool("schtasks")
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

    let command = windows_task_command(&launch_bin, &launch_args);
    let output = tool("schtasks")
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
    let output = tool("sc").arg("query").arg(service_name).output().ok()?;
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
///
/// Unwraps the `rgy-launch.exe` trampoline (and its optional `--detach` flag)
/// so status, doctor and stop always see the actual target executable.
pub fn registered_binary(command: &str) -> Option<String> {
    let words = crate::command_words(command);
    let first = words.first()?;
    if is_launch_helper(first) {
        return words.iter().skip(1).find(|w| *w != "--detach").cloned();
    }
    Some(first.clone())
}

/// Query a Windows service's configured command line via `sc qc <name>`.
pub fn service_command(service_name: &str) -> Option<String> {
    let output = tool("sc").arg("qc").arg(service_name).output().ok()?;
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
    let output = tool("schtasks")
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

/// End the startup task, if it is running.
///
/// The scheduler's own answer is asked first, because a task that is not
/// running needs no `/End` — and what `/End` prints for a task that is not
/// running is a sentence in the system's language, which this tool would
/// have to recognise in a language it cannot know. The status field is
/// read in the languages this tool meets ([`status_is_running`]); a task
/// that is not there has nothing to end.
pub fn end_task(task_name: &str) -> Result<bool, String> {
    let Some(status) = task_status(task_name) else {
        return Ok(false);
    };
    if !status_is_running(&status) {
        return Ok(false);
    }
    let output = tool("schtasks")
        .arg("/End")
        .arg("/TN")
        .arg(task_name)
        .output()
        .map_err(|e| format!("schtasks could not be started: {e}"))?;
    if output.status.success() {
        Ok(true)
    } else {
        Err(format!(
            "schtasks refused to end the task: {}",
            message(&output.stderr, &output.stdout)
        ))
    }
}

/// Ask a Windows service to stop.
///
/// A service is the one thing this tool does not own: it was installed
/// with an administrator's consent, and stopping it takes the same. So the
/// refusal is said with the command that would do it — a user who is not
/// an administrator cannot act on a bare "access denied".
pub fn stop_service(service_name: &str) -> Result<bool, String> {
    let Some(state) = service_state(service_name) else {
        return Ok(false);
    };
    if !state.is_active() {
        return Ok(false);
    }
    let output = tool("sc")
        .arg("stop")
        .arg(service_name)
        .output()
        .map_err(|e| format!("sc could not be started: {e}"))?;
    if output.status.success() {
        Ok(true)
    } else {
        Err(format!(
            "sc refused to stop the service `{service_name}` ({}); as administrator, run: sc stop {service_name}",
            message(&output.stderr, &output.stdout)
        ))
    }
}

/// Delete the startup task. Returns whether it was there.
pub fn remove_task(task_name: &str) -> Result<bool, String> {
    let output = tool("schtasks")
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
    let helper = launch_helper_beside(binary);
    let (launch_bin, launch_args) = windows_hidden_launch(helper.as_deref(), true, binary, args);
    let data = windows_task_command(&launch_bin, &launch_args);
    let output = tool("reg")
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
    let output = tool("reg")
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
    if let Some(xml) = task_query_xml(task_name)
        && let Some(cmd) = parse_task_xml_command(&xml)
    {
        return Some(cmd);
    }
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
    if let Some(csv) = task_query_csv(task_name)
        && let Some(status) = parse_task_csv_status(&csv)
    {
        return Some(status);
    }
    let text = task_query(task_name)?;
    task_field(&text, &["Status", "Estado"])
}

fn task_query_xml(task_name: &str) -> Option<String> {
    let output = tool("schtasks")
        .arg("/Query")
        .arg("/TN")
        .arg(task_name)
        .arg("/XML")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

fn task_query_csv(task_name: &str) -> Option<String> {
    let output = tool("schtasks")
        .arg("/Query")
        .arg("/TN")
        .arg(task_name)
        .arg("/FO")
        .arg("CSV")
        .arg("/NH")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

fn unescape_xml_inline(raw: &str) -> String {
    raw.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(unescape_xml_inline(xml[start..end].trim()))
}

fn parse_task_xml_command(xml: &str) -> Option<String> {
    let cmd = extract_xml_tag(xml, "Command").filter(|s| !s.is_empty())?;
    let args = extract_xml_tag(xml, "Arguments").unwrap_or_default();
    if args.is_empty() {
        Some(cmd)
    } else {
        Some(format!("{cmd} {args}"))
    }
}

fn parse_task_csv_status(csv: &str) -> Option<String> {
    let line = csv.lines().find(|l| !l.trim().is_empty())?;
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            if in_quotes && chars.peek() == Some(&'"') {
                cur.push('"');
                chars.next();
            } else {
                in_quotes = !in_quotes;
            }
        } else if c == ',' && !in_quotes {
            fields.push(core::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
        .get(2)
        .or_else(|| fields.last())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Whether a status says the task is running now.
pub fn status_is_running(status: &str) -> bool {
    let text = status.to_lowercase();
    text.contains("running") || text.contains("execução") || text.contains("ejecución")
}

/// The task scheduler's own answer about a task.
fn task_query(task_name: &str) -> Option<String> {
    let output = tool("schtasks")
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
    let output = tool("reg")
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

/// The data a value holds under a key of the machine, whatever its type.
///
/// The package writes what it installed under `HKLM\Software\danalec\rgy`
/// — `ServiceInstalled`, `StartDaemon`, `User` — and a client that has to
/// know what the machine has reads it back here. Unlike
/// [`run_value_data`], which reads the one `REG_SZ` a `Run` value always
/// is, this reads whatever type the writer chose: the package stores
/// `StartDaemon` as a string on purpose (`RegistrySearch Type="raw"`
/// prefixes DWORDs with `#`), and a reader that only understood strings
/// would call a DWORD absent.
pub fn machine_value(key: &str, value_name: &str) -> Option<String> {
    let output = tool("reg")
        .arg("query")
        .arg(key)
        .arg("/v")
        .arg(value_name)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    value_from_listing(&String::from_utf8_lossy(&output.stdout), value_name)
}

/// The data of one value in a `reg query` listing.
///
/// The listing is three columns and the type's name is the middle one:
///
/// ```text
/// HKEY_LOCAL_MACHINE\Software\danalec\rgy
///     ServiceInstalled    REG_DWORD    0x1
/// ```
///
/// The column is found by its `REG_` prefix rather than by position,
/// because the indentation and the width change with the value's name.
fn value_from_listing(text: &str, value_name: &str) -> Option<String> {
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() != Some(value_name) {
            continue;
        }
        let rest: Vec<&str> = fields.collect();
        let kind = rest.iter().position(|field| field.starts_with("REG_"))?;
        let data = rest[kind + 1..].join(" ");
        return if data.is_empty() { None } else { Some(data) };
    }
    None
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

/// How long a stop waits for an image to be released.
///
/// The supervisor is asked first, and the platform takes a moment to tear
/// a process down; a wait shorter than that would report a failure for a
/// stop that was working. Thirty seconds is long enough for a daemon that
/// is finishing a request and short enough that a stuck one is said so.
pub const STOP_PATIENCE: Duration = Duration::from_secs(30);

/// The processes, by image path.
///
/// A process that cannot be opened for query — a system process, another
/// user's — is skipped rather than guessed at: a stop that ended a process
/// it could not identify would be a stop that reached into somebody else's
/// session.
#[cfg(windows)]
mod processes {
    use std::ffi::c_void;
    use std::path::Path;
    use std::string::{String, ToString};
    use std::vec::Vec;

    /// Only the process list: no threads, no modules.
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    /// The least a process needs to be asked for its image path.
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x0000_1000;

    /// One row of the process list, as the platform spells it.
    #[repr(C)]
    struct PROCESSENTRY32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> *mut c_void;
        fn Process32FirstW(snapshot: *mut c_void, entry: *mut PROCESSENTRY32W) -> i32;
        fn Process32NextW(snapshot: *mut c_void, entry: *mut PROCESSENTRY32W) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(
            process: *mut c_void,
            flags: u32,
            name: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    /// The image path of a process, when it can be read.
    fn image_of(pid: u32) -> Option<String> {
        // SAFETY: the handle is opened with query rights only, is checked
        // for null, and is closed on every way out. The buffer is as long
        // as the length says, and the length is handed to the call.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return None;
            }
            let mut buffer = [0u16; 32768];
            let mut len = buffer.len() as u32;
            let read = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut len) != 0;
            CloseHandle(process);
            if !read || len as usize > buffer.len() {
                return None;
            }
            Some(String::from_utf16_lossy(&buffer[..len as usize]))
        }
    }

    /// Whether two image paths name the same file.
    ///
    /// The long-path prefix comes off the one the platform may hand back,
    /// and the comparison is case-insensitive, because Windows itself
    /// compares paths that way.
    fn same_image(a: &str, b: &str) -> bool {
        let a = a.strip_prefix(r"\\?\").unwrap_or(a);
        a.eq_ignore_ascii_case(b)
    }

    /// The ids of the processes whose image is `path`.
    pub fn pids_of(path: &Path) -> Vec<u32> {
        let wanted = path.to_string_lossy().to_string();
        images()
            .into_iter()
            .filter(|(_, image)| same_image(image, &wanted))
            .map(|(pid, _)| pid)
            .collect()
    }

    /// Every process whose image path can be read, with its id.
    ///
    /// A process that cannot be opened for query — a system process,
    /// another user's — is not in the answer rather than guessed at, and
    /// neither is a process whose image the platform will not name.
    pub fn images() -> Vec<(u32, String)> {
        let mut found = Vec::new();
        // SAFETY: the snapshot handle is checked for null and closed once;
        // the entry is sized as the API asks before the first call, and
        // the two walkers are the ones that fill it.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot.is_null() || snapshot == (-1isize) as *mut c_void {
                return found;
            }
            let mut entry = PROCESSENTRY32W {
                dw_size: 0,
                cnt_usage: 0,
                th32_process_id: 0,
                th32_default_heap_id: 0,
                th32_module_id: 0,
                cnt_threads: 0,
                th32_parent_process_id: 0,
                pc_pri_class_base: 0,
                dw_flags: 0,
                sz_exe_file: [0u16; 260],
            };
            entry.dw_size = core::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more {
                let pid = entry.th32_process_id;
                if pid != 0
                    && let Some(image) = image_of(pid)
                {
                    found.push((pid, image));
                }
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        found
    }
}

/// The images of every process whose image path can be read, with its id.
///
/// The caller decides what to do with them: `stop --all` keeps the ones
/// [`crate::is_installation_daemon`] says are this installation's, and
/// touches nothing else. A process that cannot be read is not in the
/// answer, so a stop never ends a process it could not identify.
#[cfg(windows)]
pub fn images() -> Vec<(u32, String)> {
    processes::images()
}

/// The same question, where the platform names images through its own
/// tools and each module asks its own.
#[cfg(not(windows))]
pub fn images() -> Vec<(u32, String)> {
    Vec::new()
}

/// The ids of the processes whose image is `path`.
///
/// The path is the one the entry registered, so this is the entry's own
/// process and not every `searchd.exe` on the machine: two people signed
/// into one Windows have two daemons, and a stop that ended the other
/// user's daemon would be a stop that reached into somebody else's
/// session.
#[cfg(windows)]
pub fn pids_of(path: &Path) -> Vec<u32> {
    processes::pids_of(path)
}

/// The same question, where a running binary can be replaced anyway.
///
/// Unix replaces a mapped file without ending the process that has it, so
/// there is nothing to look for and nothing to hold.
#[cfg(not(windows))]
pub fn pids_of(_path: &Path) -> Vec<u32> {
    Vec::new()
}

/// Whether something still holds a binary, so that it cannot be replaced.
///
/// Two things are asked, because either one makes a copy fail: whether a
/// process has the image mapped — a daemon that did not go when its task
/// was ended — and whether the platform refuses a write handle to the
/// file, which is a holder that is not an image at all (an installer, a
/// scanner with the file open).
pub fn image_is_busy(path: &Path) -> bool {
    if !pids_of(path).is_empty() {
        return true;
    }
    match std::fs::OpenOptions::new().write(true).open(path) {
        Ok(_) => false,
        // ERROR_SHARING_VIOLATION: somebody has the file open.
        Err(e) if e.raw_os_error() == Some(32) => true,
        // Anything else is not a holder. A file that is not there, or one
        // this user may not write, is not a file somebody is holding.
        Err(_) => false,
    }
}

/// Wait until a binary is free to be replaced, or the patience runs out.
pub fn wait_until_free(path: &Path, patience: Duration) -> bool {
    let deadline = Instant::now() + patience;
    loop {
        if !image_is_busy(path) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// End a process by its id.
///
/// `taskkill` is the platform's own tool, and `/F` is what a process that
/// did not go when it was asked needs. The id is one the caller found by
/// image path, so this never ends a process it did not look for.
pub fn terminate(pid: u32) -> Result<(), String> {
    let output = tool("taskkill")
        .arg("/PID")
        .arg(pid.to_string())
        .arg("/F")
        .output()
        .map_err(|e| format!("taskkill could not be started: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "taskkill refused to end {pid}: {}",
            message(&output.stderr, &output.stdout)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// The listing is read by the type's column and not by position: a
    /// `REG_DWORD` is as readable as a `REG_SZ`, and a value that is not
    /// there is `None` rather than a guess.
    #[test]
    fn a_machine_value_is_read_whatever_its_type() {
        let listing = "\r\nHKEY_LOCAL_MACHINE\\Software\\danalec\\rgy\r\n    \
                       ServiceInstalled    REG_DWORD    0x1\r\n    \
                       StartDaemon         REG_SZ       1\r\n    \
                       User                REG_SZ       danalec\r\n";
        assert_eq!(
            value_from_listing(listing, "ServiceInstalled").as_deref(),
            Some("0x1")
        );
        assert_eq!(
            value_from_listing(listing, "StartDaemon").as_deref(),
            Some("1")
        );
        assert_eq!(
            value_from_listing(listing, "User").as_deref(),
            Some("danalec")
        );
        assert_eq!(value_from_listing(listing, "NotThere"), None);
        // The key's own line has one column and names no value.
        assert_eq!(
            value_from_listing("HKEY_LOCAL_MACHINE\\Software\\danalec\\rgy\r\n", "rgy"),
            None
        );
    }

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
        assert_eq!(
            registered_binary(
                r#""C:\Program Files\rgy\rgy-launch.exe" "C:\Program Files\rgy\rgxy.exe""#
            ),
            Some(r"C:\Program Files\rgy\rgxy.exe".to_string())
        );
        assert_eq!(
            registered_binary(
                r#""C:\Program Files\rgy\rgy-launch.exe" --detach "C:\Program Files\rgy\searchctl.exe" serve --listen pipe:rgy-retrieval-dan"#
            ),
            Some(r"C:\Program Files\rgy\searchctl.exe".to_string())
        );
    }

    /// A quoted program is recovered whole, from the task's own listing.
    ///
    /// The listing is what the scheduler says the task runs, and the
    /// program is the first word of it — with the quotes honoured, so a
    /// path with a space in it is one word and not two.
    #[test]
    fn a_quoted_program_with_a_space_is_recovered_from_the_task_listing() {
        let listing = "Task To Run:                          \"C:\\Program Files\\rgy\\searchd.exe\" --root C:\\Users\\dan\n";
        let command = task_field(listing, &["Task To Run", "Para Executar"])
            .expect("the listing names the command the task runs");
        assert_eq!(
            registered_binary(&command),
            Some(r"C:\Program Files\rgy\searchd.exe".to_string())
        );
    }

    /// An unquoted program with a space names the wrong binary.
    ///
    /// This is why the task's XML quotes the program: the scheduler
    /// renders the `<Command>` element verbatim, so a bare
    /// `C:\Program Files\rgy\searchd.exe` is two words, and the first one
    /// names a directory that is not a program. A stop that looked for
    /// `C:\Program` would find no process, say the binary is free, and
    /// leave a running daemon in the way of the copy.
    #[test]
    fn an_unquoted_program_with_a_space_names_the_wrong_binary() {
        let command = r"C:\Program Files\rgy\searchd.exe --root C:\Users\dan";
        assert_eq!(registered_binary(command), Some(r"C:\Program".to_string()));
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

    /// A running image is not free to replace, and the process that has
    /// it is found by its path.
    ///
    /// The test binary is the one process every test can name: it is
    /// running, so its image is mapped, and its own id is in the list.
    /// This is the positive control for the whole stop: if the image were
    /// called free, a copy over a running daemon would be attempted and
    /// would fail.
    #[cfg(windows)]
    #[test]
    fn the_running_test_binary_is_held_and_is_found_by_its_path() {
        let exe = std::env::current_exe().expect("the test binary's own path");
        let pids = pids_of(&exe);
        assert!(pids.contains(&std::process::id()), "{pids:?}");
        assert!(image_is_busy(&exe), "a running image cannot be replaced");
        assert!(
            !wait_until_free(&exe, Duration::from_millis(200)),
            "a held image is still held when the patience runs out"
        );
    }

    /// The platform names the images it can read, with their ids.
    ///
    /// The positive control for the sweep: `stop --all` keeps the images
    /// of this installation out of this list, so the list has to be the
    /// platform's own answer and not a guess.
    #[cfg(windows)]
    #[test]
    fn the_platform_names_the_images_it_can_read() {
        let exe = std::env::current_exe().expect("the test binary's own path");
        let wanted = exe.to_string_lossy().to_string();
        let wanted = wanted.strip_prefix(r"\\?\").unwrap_or(&wanted).to_string();
        let images = images();
        assert!(
            images.iter().any(|(pid, image)| {
                *pid == std::process::id()
                    && image
                        .strip_prefix(r"\\?\")
                        .unwrap_or(image)
                        .eq_ignore_ascii_case(&wanted)
            }),
            "this process is running, and its image is in the list: {images:?}"
        );
    }

    /// A file nobody runs is free, and a path that is not there has no
    /// process at all.
    #[cfg(windows)]
    #[test]
    fn a_file_nobody_runs_is_free_to_replace() {
        let dir = std::env::temp_dir().join(format!("rgy-autostart-free-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("not-a-daemon.exe");
        std::fs::write(&path, b"nothing runs this").expect("the file is there");

        assert!(pids_of(&path).is_empty(), "nothing runs it");
        assert!(!image_is_busy(&path), "nothing holds it");
        assert!(wait_until_free(&path, Duration::from_millis(200)));
        assert!(pids_of(&dir.join("no-such-file.exe")).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ending something that is not there ends nothing, and says so
    /// instead of failing: a stop asked about an entry that is not running
    /// has nothing to do.
    #[cfg(windows)]
    #[test]
    fn ending_a_task_or_a_service_that_is_not_there_ends_nothing() {
        let name = format!("rgy-autostart-absent-{}", std::process::id());
        assert_eq!(end_task(&name), Ok(false));
        assert_eq!(stop_service(&name), Ok(false));
    }

    /// A query is given less time than an action, and a query is a query in
    /// either case its tool is spelled.
    #[test]
    fn a_query_is_given_less_time_than_an_action() {
        assert_eq!(
            limit_for(&tool("schtasks").arg("/Query").arg("/TN").arg("x").0),
            QUERY_LIMIT
        );
        assert_eq!(
            limit_for(&tool("schtasks").arg("/query").arg("/TN").arg("x").0),
            QUERY_LIMIT
        );
        assert_eq!(
            limit_for(&tool("reg").arg("query").arg("HKCU\\x").0),
            QUERY_LIMIT
        );
        assert_eq!(limit_for(&tool("sc").arg("qc").arg("x").0), QUERY_LIMIT);
        assert_eq!(limit_for(&tool("schtasks").arg("/?").0), QUERY_LIMIT);
        assert_eq!(
            limit_for(&tool("schtasks").arg("/Create").arg("/TN").arg("x").0),
            ACTION_LIMIT
        );
        assert_eq!(limit_for(&tool("sc").arg("stop").arg("x").0), ACTION_LIMIT);
        assert_eq!(
            limit_for(&tool("reg").arg("add").arg("HKCU\\x").0),
            ACTION_LIMIT
        );
        assert!(QUERY_LIMIT < ACTION_LIMIT);
    }

    /// A tool that never answers is stopped at its limit, and the caller hears
    /// a tool that failed and not a wait that never ends.
    #[test]
    fn a_tool_that_does_not_answer_is_stopped_at_its_limit() {
        // A minute of `ping` on Windows and of `sleep` elsewhere: neither reads
        // anything, and neither leaves in the time it is given.
        #[cfg(windows)]
        let stuck = tool("ping").arg("127.0.0.1").arg("-n").arg("60").0;
        #[cfg(not(windows))]
        let stuck = tool("sleep").arg("60").0;
        let started = Instant::now();
        let error = run_within(stuck, Duration::from_millis(300)).expect_err("it never leaves");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(error.to_string().contains("was stopped"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    /// A tool that answers is heard whole, past what a pipe holds: nobody but
    /// the reader of its own pipe would read the rest, and the tool would wait.
    #[test]
    fn a_tool_that_answers_is_heard_whole() {
        #[cfg(windows)]
        let talker = tool("cmd")
            .arg("/C")
            .arg("for /L %i in (1,1,4000) do @echo 0123456789012345678901234567890123456789")
            .0;
        #[cfg(not(windows))]
        let talker = tool("sh")
            .arg("-c")
            .arg("i=0; while [ $i -lt 4000 ]; do echo 0123456789012345678901234567890123456789; i=$((i+1)); done")
            .0;
        let output = run_within(talker, Duration::from_secs(30)).expect("it leaves");
        assert!(output.status.success());
        assert!(
            output.stdout.len() > 150_000,
            "{} bytes",
            output.stdout.len()
        );
    }

    /// A child the tool leaves behind, holding the pipe, does not hold the
    /// answer with it: what the tool said by its deadline is the answer.
    #[cfg(not(windows))]
    #[test]
    fn a_child_the_tool_leaves_behind_does_not_hold_its_answer() {
        let parent = tool("sh").arg("-c").arg("echo parent; sleep 5 &").0;
        let started = Instant::now();
        let output = run_within(parent, Duration::from_millis(800)).expect("the parent leaves");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("parent"),
            "{:?}",
            output.stdout
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    }
}
