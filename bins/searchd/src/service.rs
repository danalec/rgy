// SPDX-License-Identifier: AGPL-3.0-only

//! Windows service mode (`searchd --service --user <account>`), running as LocalSystem in session 0.

use std::ffi::c_void;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// The service's name, the way the Service Control Manager holds it.
pub const SERVICE_NAME: &str = "rgy-searchd";

/// Rotate the service log to `.old` once it exceeds this size (1 MiB).
pub const LOG_LIMIT: u64 = 1024 * 1024;

/// SCM start-pending wait hint covering config, account/SID lookup, and pipe setup.
const START_WAIT_HINT_MS: u32 = 60_000;

// --- the platform's numbers -------------------------------------------------

const SERVICE_WIN32_OWN_PROCESS: u32 = 0x0000_0010;
const SERVICE_STOPPED: u32 = 0x0000_0001;
const SERVICE_START_PENDING: u32 = 0x0000_0002;
const SERVICE_STOP_PENDING: u32 = 0x0000_0003;
const SERVICE_RUNNING: u32 = 0x0000_0004;
const SERVICE_CONTROL_STOP: u32 = 0x0000_0001;
const SERVICE_CONTROL_INTERROGATE: u32 = 0x0000_0004;
const SERVICE_CONTROL_SHUTDOWN: u32 = 0x0000_0005;
const SERVICE_ACCEPT_STOP: u32 = 0x0000_0001;
const SERVICE_ACCEPT_SHUTDOWN: u32 = 0x0000_0004;
/// Returned by `StartServiceCtrlDispatcherW` when not launched by the SCM.
const ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: i32 = 1063;

const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
const INVALID_HANDLE_VALUE: *mut c_void = usize::MAX as *mut c_void;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const OPEN_EXISTING: u32 = 3;
const PROCESS_TERMINATE: u32 = 0x0001;
const PROCESS_SYNCHRONIZE: u32 = 0x0010_0000;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

/// Predefined `HKEY_LOCAL_MACHINE` handle.
const HKEY_LOCAL_MACHINE: *mut c_void = 0x8000_0002u32 as usize as *mut c_void;
const RRF_RT_REG_SZ: u32 = 0x0002;
const RRF_RT_REG_EXPAND_SZ: u32 = 0x0004;
const SDDL_REVISION_1: u32 = 1;

// --- the structs the platform writes or reads ------------------------------

/// `SERVICE_STATUS`: what the Service Control Manager reads.
#[repr(C)]
struct ServiceStatus {
    service_type: u32,
    current_state: u32,
    controls_accepted: u32,
    win32_exit_code: u32,
    service_specific_exit_code: u32,
    checkpoint: u32,
    wait_hint: u32,
}

/// `SERVICE_TABLE_ENTRYW`; array is terminated by a null/`None` sentinel.
#[repr(C)]
struct ServiceTableEntry {
    service_name: *const u16,
    service_proc: Option<extern "system" fn(u32, *mut *mut u16)>,
}

/// `SECURITY_ATTRIBUTES`: a descriptor, and whether handles inherit it.
#[repr(C)]
struct SecurityAttributes {
    length: u32,
    descriptor: *mut c_void,
    inherit: i32,
}

const _: () = {
    // Seven `DWORD`s.
    assert!(std::mem::size_of::<ServiceStatus>() == 28);
    if cfg!(target_pointer_width = "64") {
        assert!(std::mem::size_of::<ServiceTableEntry>() == 16);
        assert!(std::mem::size_of::<SecurityAttributes>() == 24);
    } else {
        assert!(std::mem::size_of::<ServiceTableEntry>() == 8);
        assert!(std::mem::size_of::<SecurityAttributes>() == 12);
    }
};

#[link(name = "advapi32")]
unsafe extern "system" {
    #[link_name = "StartServiceCtrlDispatcherW"]
    fn start_service_ctrl_dispatcher(table: *const ServiceTableEntry) -> i32;
    #[link_name = "RegisterServiceCtrlHandlerW"]
    fn register_ctrl_handler(
        name: *const u16,
        handler: Option<extern "system" fn(u32)>,
    ) -> *mut c_void;
    #[link_name = "SetServiceStatus"]
    fn set_service_status(handle: *mut c_void, status: *const ServiceStatus) -> i32;
    #[link_name = "LookupAccountNameW"]
    fn lookup_account_name(
        system: *const u16,
        name: *const u16,
        sid: *mut c_void,
        sid_len: *mut u32,
        domain: *mut u16,
        domain_len: *mut u32,
        kind: *mut u32,
    ) -> i32;
    #[link_name = "ConvertSidToStringSidW"]
    fn convert_sid_to_string(sid: *const c_void, text: *mut *mut u16) -> i32;
    #[link_name = "ConvertStringSecurityDescriptorToSecurityDescriptorW"]
    fn convert_string_sddl(
        text: *const u16,
        revision: u32,
        descriptor: *mut *mut c_void,
        size: *mut u32,
    ) -> i32;
    #[link_name = "RegGetValueW"]
    fn reg_get_value(
        key: *mut c_void,
        sub_key: *const u16,
        value: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut c_void,
        size: *mut u32,
    ) -> i32;
    #[link_name = "LocalFree"]
    fn local_free(memory: *mut c_void) -> *mut c_void;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    #[link_name = "GetStdHandle"]
    fn get_std_handle(which: u32) -> *mut c_void;
    #[link_name = "SetStdHandle"]
    fn set_std_handle(which: u32, handle: *mut c_void) -> i32;
    #[link_name = "GetConsoleWindow"]
    fn get_console_window() -> *mut c_void;
    #[link_name = "GetConsoleProcessList"]
    fn get_console_process_list(list: *mut u32, count: u32) -> u32;
    #[link_name = "FreeConsole"]
    fn free_console() -> i32;
    #[link_name = "CreateFileW"]
    fn create_file(
        name: *const u16,
        access: u32,
        share: u32,
        attributes: *const c_void,
        disposition: u32,
        flags: u32,
        template: *mut c_void,
    ) -> *mut c_void;
    #[link_name = "GetNamedPipeServerProcessId"]
    fn get_named_pipe_server_process_id(pipe: *mut c_void, pid: *mut u32) -> i32;
    #[link_name = "OpenProcess"]
    fn open_process(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    #[link_name = "QueryFullProcessImageNameW"]
    fn query_full_process_image_name(
        process: *mut c_void,
        flags: u32,
        name: *mut u16,
        size: *mut u32,
    ) -> i32;
    #[link_name = "TerminateProcess"]
    fn terminate_process(process: *mut c_void, code: u32) -> i32;
    #[link_name = "WaitForSingleObject"]
    fn wait_for_single_object(handle: *mut c_void, millis: u32) -> u32;
    #[link_name = "CloseHandle"]
    fn close_handle(handle: *mut c_void) -> i32;
}

// --- text, the way the platform wants it -----------------------------------

/// A string as UTF-16, ended.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 as text, up to its end.
fn from_wide(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// A string the platform allocated: read it, then give the memory back.
fn take_wide(text: *mut u16) -> String {
    // SAFETY: the pointer is to an ended string the platform allocated with LocalAlloc, and it is freed here, once.
    unsafe {
        let mut len = 0usize;
        while *text.add(len) != 0 {
            len += 1;
        }
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        local_free(text.cast());
        out
    }
}

// --- the account the service serves ----------------------------------------

/// The security identifier of an account, as the platform keeps it.
pub fn sid_of(account: &str) -> std::io::Result<Vec<u8>> {
    let name = wide(account);
    let mut len = 0u32;
    let mut domain_len = 0u32;
    // SAFETY: the name is ended. The first call measures: the buffers are absent and the two lengths are what it fills.
    let measured = unsafe {
        lookup_account_name(
            std::ptr::null(),
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            &mut domain_len,
            std::ptr::null_mut(),
        )
    };
    if measured == 0 && len == 0 {
        // No buffer was asked for, so the name is not an account's.
        return Err(std::io::Error::last_os_error());
    }
    let mut sid = vec![0u8; len as usize];
    // `LookupAccountNameW` requires a non-null domain buffer even when unused.
    let mut domain = vec![0u16; domain_len.max(1) as usize];
    let mut kind = 0u32;
    // SAFETY: the SID buffer and the domain buffer are the lengths the first call asked for.
    let found = unsafe {
        lookup_account_name(
            std::ptr::null(),
            name.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        )
    };
    if found == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(sid)
}

/// A security identifier in its text form, `S-1-5-…`.
pub fn sid_text_of(sid: &[u8]) -> std::io::Result<String> {
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: `sid` is what `sid_of` wrote, whole, and the text it answers is read and freed by `take_wide`.
    if unsafe { convert_sid_to_string(sid.as_ptr().cast(), &mut text) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(take_wide(text))
}

/// Resolve a SID's profile path from `ProfileList` (keyed by SID because folder names may not match account names).
fn profile_of_sid(sid_text: &str) -> std::io::Result<PathBuf> {
    let sub_key = wide(&format!(
        "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList\\{sid_text}"
    ));
    let value = wide("ProfileImagePath");
    let mut bytes = 0u32;
    // SAFETY: both strings are ended. The first call measures: the data buffer is absent and the byte count is what it fills.
    let measured = unsafe {
        reg_get_value(
            HKEY_LOCAL_MACHINE,
            sub_key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if measured != 0 {
        return Err(std::io::Error::from_raw_os_error(measured));
    }
    let mut data = vec![0u16; (bytes as usize / 2).max(1)];
    // SAFETY: the buffer is the size the first call asked for.
    let read = unsafe {
        reg_get_value(
            HKEY_LOCAL_MACHINE,
            sub_key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            std::ptr::null_mut(),
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if read != 0 {
        return Err(std::io::Error::from_raw_os_error(read));
    }
    Ok(PathBuf::from(from_wide(&data)))
}

/// An account as the service needs it: the name it was given, its SID in text, and the folder its profile is.
pub struct Account {
    name: String,
    sid_text: String,
    profile: PathBuf,
}

impl Account {
    /// The account of a name, as the platform knows it.
    pub fn of(name: &str) -> std::io::Result<Account> {
        let sid_text = sid_text_of(&sid_of(name)?)?;
        let profile = profile_of_sid(&sid_text)?;
        Ok(Account {
            name: name.to_string(),
            sid_text,
            profile,
        })
    }

    /// The folder the account's profile is: the service's root.
    pub fn profile(&self) -> &Path {
        &self.profile
    }

    /// Named pipe name for this account via the protocol sanitizer.
    pub fn pipe(&self) -> String {
        rgy_proto::endpoint::pipe_name_for(&self.name)
    }

    /// Pipe DACL admitting SYSTEM, Administrators, and this account's SID.
    pub fn security(&self) -> std::io::Result<Security> {
        pipe_security(&self.sid_text)
    }
}

// --- who the pipe admits ----------------------------------------------------

/// A security descriptor, in the attributes a pipe is created with.
pub struct Security {
    attributes: Box<SecurityAttributes>,
}

// SAFETY: the descriptor is written once, before the value is shared, and read by the platform after that.
unsafe impl Send for Security {}
// SAFETY: as above; nothing mutates it again.
unsafe impl Sync for Security {}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: the descriptor was allocated by the platform for LocalFree, and nothing else frees it.
        unsafe {
            local_free(self.attributes.descriptor);
        }
    }
}

/// Build a pipe DACL granting full control to SYSTEM/Administrators and GR/GW to `sid_text`.
pub fn pipe_security(sid_text: &str) -> std::io::Result<Security> {
    debug_assert!(
        sid_text.starts_with("S-1-"),
        "the text of a SID: {sid_text}"
    );
    let text = wide(&format!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;{sid_text})"));
    let mut descriptor: *mut c_void = std::ptr::null_mut();
    // SAFETY: the string is a descriptor in the platform's own language, ended, and built from a SID text the platform wrote.
    if unsafe {
        convert_string_sddl(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Security {
        attributes: Box::new(SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            descriptor,
            inherit: 0,
        }),
    })
}

/// Service pipe security descriptor; unset outside service mode (uses default).
static PIPE_SECURITY: std::sync::OnceLock<Security> = std::sync::OnceLock::new();

/// Keep the descriptor every instance of the service's pipe is created with.
pub fn keep_pipe_security(security: Security) -> Result<(), Security> {
    PIPE_SECURITY.set(security)
}

/// The attributes a pipe instance is created with: the service's, or none.
pub fn pipe_attributes() -> *mut c_void {
    match PIPE_SECURITY.get() {
        // Win32 treats `lpSecurityAttributes` as read-only for the life of the service.
        Some(security) => std::ptr::from_ref(security.attributes.as_ref())
            .cast_mut()
            .cast(),
        None => std::ptr::null_mut(),
    }
}

// --- the Service Control Manager -------------------------------------------

/// SCM status handle; null outside service mode (making status reports no-ops).
static STATUS_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static STATE: AtomicU32 = AtomicU32::new(0);
static CHECKPOINT: AtomicU32 = AtomicU32::new(0);

/// Whether the Service Control Manager started this process.
pub fn in_service() -> bool {
    !STATUS_HANDLE.load(Ordering::Acquire).is_null()
}

/// Say what the service is doing. Nothing is said outside a service.
fn report(state: u32, wait_hint_ms: u32) {
    let handle = STATUS_HANDLE.load(Ordering::Acquire);
    if handle.is_null() {
        return;
    }
    let status = status_for(state, wait_hint_ms);
    STATE.store(state, Ordering::Release);
    // SAFETY: the handle is the one the SCM gave this service, and the struct is complete.
    unsafe {
        set_service_status(handle, &status);
    }
}

/// What the Service Control Manager reads for a state.
fn status_for(state: u32, wait_hint_ms: u32) -> ServiceStatus {
    let pending = state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING;
    ServiceStatus {
        service_type: SERVICE_WIN32_OWN_PROCESS,
        current_state: state,
        // Accept STOP/SHUTDOWN in every state so uninstall/upgrade can stop during initial indexing.
        controls_accepted: SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
        win32_exit_code: 0,
        service_specific_exit_code: 0,
        // Increment checkpoint only while pending so SCM tracks progress.
        checkpoint: if pending {
            CHECKPOINT.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
        } else {
            0
        },
        wait_hint: wait_hint_ms,
    }
}

/// The service is still starting: said once, before anything is read.
pub fn still_starting() {
    report(SERVICE_START_PENDING, START_WAIT_HINT_MS);
}

/// Report `SERVICE_RUNNING` after config/account/pipe validation and before initial indexing.
pub fn running() {
    report(SERVICE_RUNNING, 0);
}

/// Report `SERVICE_STOPPED` with `win32_exit_code` so SCM fails immediately on startup errors.
pub fn stop_with_error(win32_exit_code: u32) {
    let handle = STATUS_HANDLE.load(Ordering::Acquire);
    if handle.is_null() {
        return;
    }
    let status = ServiceStatus {
        service_type: SERVICE_WIN32_OWN_PROCESS,
        current_state: SERVICE_STOPPED,
        controls_accepted: 0,
        win32_exit_code,
        service_specific_exit_code: 0,
        checkpoint: 0,
        wait_hint: 0,
    };
    STATE.store(SERVICE_STOPPED, Ordering::Release);
    // SAFETY: the handle is the one the SCM gave this service, and the struct is complete.
    unsafe {
        set_service_status(handle, &status);
    }
}

/// SCM control callback; stops immediately since indexes commit atomically and startup replays the journal.
extern "system" fn control_handler(control: u32) {
    match control {
        SERVICE_CONTROL_INTERROGATE => report(STATE.load(Ordering::Acquire), 0),
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOPPED, 0);
            std::process::exit(0);
        }
        _ => {}
    }
}

/// The function the SCM calls, on a thread of its own, once this process has been handed over by [`dispatch`].
extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let name = wide(SERVICE_NAME);
    // SAFETY: the name is ended, and the handler is the one above.
    let handle = unsafe { register_ctrl_handler(name.as_ptr(), Some(control_handler)) };
    if handle.is_null() {
        std::process::exit(2);
    }
    STATUS_HANDLE.store(handle, Ordering::Release);
    // Redirect stdio to the service log only after SCM attaches.
    log_before_anything(&crate::arguments(), true);
    still_starting();
    crate::run();
    // `run` parks on the pipe it serves. Coming back from it is not serving.
    report(SERVICE_STOPPED, 0);
    std::process::exit(2);
}

/// Hand control to the SCM and block until the service stops (never returns).
pub fn dispatch() -> ! {
    let name = wide(SERVICE_NAME);
    let table = [
        ServiceTableEntry {
            service_name: name.as_ptr(),
            service_proc: Some(service_main),
        },
        ServiceTableEntry {
            service_name: std::ptr::null(),
            service_proc: None,
        },
    ];
    // SAFETY: the table is ended by the empty entry, and both its pointers outlive the call.
    let ok = unsafe { start_service_ctrl_dispatcher(table.as_ptr()) };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT) {
            eprintln!(
                "searchd: --service is started by the Service Control Manager, not from a console: \
                 install the service (the MSI does) or leave the flag out to run in a console (exit 2)"
            );
        } else {
            eprintln!("searchd: --service: {err} (exit 2)");
        }
        std::process::exit(2);
    }
    std::process::exit(0);
}

// --- where the words go -----------------------------------------------------

/// Machine-wide data root (`%ProgramData%`, falling back to temp dir).
pub fn shared_dir() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// Service data directory (`%ProgramData%\rgy`).
pub fn data_dir() -> PathBuf {
    shared_dir().join("rgy")
}

/// Where a non-service background daemon keeps its log when `--log` is omitted:
pub fn user_log_path() -> PathBuf {
    user_log_path_from(
        std::env::var_os("LOCALAPPDATA").as_deref(),
        std::env::var_os("USERPROFILE").as_deref(),
    )
}

fn user_log_path_from(local: Option<&std::ffi::OsStr>, home: Option<&std::ffi::OsStr>) -> PathBuf {
    let base = local
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join("AppData").join("Local"))
        })
        .unwrap_or_else(std::env::temp_dir);
    base.join("rgy").join("searchd.log")
}

/// Whether a non-service invocation is a background pipe daemon that should detach from an auto-created popup console and log to disk when it has no
pub fn wants_background_detach(args: &[String]) -> bool {
    let mut is_pipe = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--service" | "--index-once" | "-h" | "--help" | "-V" | "--version" => return false,
            "--listen" => {
                if let Some(val) = args.get(i + 1) {
                    is_pipe = val.starts_with("pipe:");
                }
                i += 1;
            }
            other if other.starts_with("--listen=") => {
                is_pipe = other
                    .strip_prefix("--listen=")
                    .is_some_and(|v| v.starts_with("pipe:"));
            }
            _ => {}
        }
        i += 1;
    }
    is_pipe
}

/// Detach a pipe daemon from its own auto-created console and redirect stdio to `user_log_path()`.
pub fn detach_for_background(args: &[String]) {
    if !wants_background_detach(args) {
        return;
    }
    let has_explicit_log = args.iter().any(|a| a == "--log");
    // SAFETY: Win32 console queries take no invalid pointers; `attached` is a stack array whose length is passed as `count`.
    let console = unsafe { get_console_window() };
    if !console.is_null() {
        let mut attached = [0u32; 8];
        let count =
            unsafe { get_console_process_list(attached.as_mut_ptr(), attached.len() as u32) };
        if count != 1 {
            // Shared with a user's terminal (cmd, pwsh, Windows Terminal): keep it.
            return;
        }
        if !has_explicit_log {
            let _ = log_to(&user_log_path()).or_else(|_| log_to(Path::new("NUL")));
        }
        // SAFETY: standard output/error have been redirected away from the console before giving the console back.
        unsafe {
            free_console();
        }
        return;
    }
    if !has_explicit_log {
        // Detached with no console at all (e.g. CREATE_NO_WINDOW + null stdio):
        let stderr = unsafe { get_std_handle(STD_ERROR_HANDLE) };
        if stderr.is_null() || stderr == INVALID_HANDLE_VALUE {
            let _ = log_to(&user_log_path());
        }
    }
}

/// Redirect stdout/stderr to `--log` (or the service log) before anything initializes stdio handles.
pub fn log_before_anything(args: &[String], service: bool) {
    let asked = args
        .iter()
        .position(|a| a == "--log")
        .and_then(|at| args.get(at + 1));
    let path = asked
        .map(PathBuf::from)
        .or_else(|| service.then(|| data_dir().join("searchd.log")));
    if let Some(path) = path
        && let Err(e) = log_to(&path)
    {
        eprintln!("searchd: --log {}: {e}", path.display());
        std::process::exit(2);
    }
}

/// Redirect stdout and stderr to `path` (appending, rotating past `LOG_LIMIT`).
pub fn log_to(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_LIMIT) {
        let _ = std::fs::rename(path, path.with_extension("old"));
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let raw = file.as_raw_handle();
    // Keep the file handle open for the process lifetime since stdio borrows it.
    std::mem::forget(file);
    for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: `which` is one of the two standard handles, and the file's handle is open for as long as the process is.
        if unsafe { set_std_handle(which, raw) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

// --- taking the name --------------------------------------------------------

/// The process serving a named pipe, if any: its id and its image.
fn pipe_server(path: &str) -> Option<(u32, PathBuf)> {
    let name = wide(path);
    // SAFETY: the name is ended. The handle is closed on every way out.
    let pipe = unsafe {
        create_file(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if pipe.is_null() || pipe == INVALID_HANDLE_VALUE {
        // Nobody holds the name, or every instance is busy for the moment.
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: `pipe` is a handle to a named pipe's client end, which is what the call asks for.
    let found = unsafe { get_named_pipe_server_process_id(pipe, &mut pid) } != 0;
    // SAFETY: the handle is open, and is not used after this.
    unsafe {
        close_handle(pipe);
    }
    found.then_some(pid)?;
    // SAFETY: the process may be gone by now, and a null is that answer.
    let process = unsafe { open_process(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Some((pid, PathBuf::new()));
    }
    let mut units = vec![0u16; 32 * 1024];
    let mut len = units.len() as u32;
    // SAFETY: the buffer and its length are the call's, and the flags are the name as Win32 spells it.
    let named =
        unsafe { query_full_process_image_name(process, 0, units.as_mut_ptr(), &mut len) } != 0;
    // SAFETY: the handle is open, and is not used after this.
    unsafe {
        close_handle(process);
    }
    let image = if named {
        PathBuf::from(from_wide(&units[..len as usize]))
    } else {
        PathBuf::new()
    };
    Some((pid, image))
}

/// Returns `true` for another process whose image basename is `searchd.exe`.
pub fn is_a_daemon(image: &Path, pid: u32) -> bool {
    pid != std::process::id()
        && image
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("searchd.exe"))
}

/// Terminate another `searchd.exe` holding `path` and wait for exit; leaves non-daemons untouched.
pub fn take_over(path: &str) -> bool {
    const PATIENCE: Duration = Duration::from_secs(10);
    let deadline = Instant::now() + PATIENCE;
    loop {
        let Some((pid, image)) = pipe_server(path) else {
            return false;
        };
        if !is_a_daemon(&image, pid) {
            return false;
        }
        // SAFETY: the rights are the two a stop needs: to end it, and to be told when it has ended.
        let process = unsafe { open_process(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };
        if process.is_null() {
            // Retry until deadline if the process vanished or couldn't be opened.
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        rgy_engine::errln!(
            "searchd: {pid} ({}) was answering on {path}: the service takes the name and ends it",
            image.display()
        );
        // SAFETY: the process is the pipe's server and a daemon, by the two tests above.
        unsafe {
            terminate_process(process, crate::EXIT_ANOTHER_DAEMON as u32);
            // Pipe name is released only after the process exits and closes handles.
            wait_for_single_object(process, 10_000);
            close_handle(process);
        }
        return true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> String {
        std::env::var("USERNAME").expect("the account of the test is in the environment")
    }

    #[test]
    fn background_detach_only_applies_to_non_service_pipe_daemons() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        assert!(wants_background_detach(&s(&[
            "--root",
            r"C:\Users\dan",
            "--listen",
            "pipe:rgy-searchd-dan"
        ])));
        assert!(!wants_background_detach(&s(&[])));
        assert!(!wants_background_detach(&s(&["--root", r"C:\Users\dan"])));
        assert!(!wants_background_detach(&s(&[
            "--listen",
            "pipe:rgy-searchd-dan",
            "--index-once"
        ])));
        assert!(!wants_background_detach(&s(&[
            "--service",
            "--user",
            "dan",
            "--listen",
            "pipe:rgy-searchd-dan"
        ])));
        assert!(!wants_background_detach(&s(&[
            "--listen",
            "pipe:rgy-searchd-dan",
            "--help"
        ])));
    }

    #[test]
    fn user_log_lives_under_local_app_data() {
        let p = user_log_path_from(
            Some(std::ffi::OsStr::new(r"C:\Users\dan\AppData\Local")),
            None,
        );
        assert_eq!(
            p,
            PathBuf::from(r"C:\Users\dan\AppData\Local\rgy\searchd.log")
        );
    }

    #[test]
    fn the_profile_of_the_account_running_the_test_is_found_by_its_name() {
        let account = Account::of(&me()).expect("the account has a profile");
        let profile = account.profile();
        let home = std::env::var("USERPROFILE").expect("USERPROFILE");
        assert_eq!(
            profile.to_string_lossy().to_lowercase(),
            home.to_lowercase(),
            "the profile list says where the account's profile is"
        );
        assert!(profile.is_absolute(), "{}", profile.display());
    }

    #[test]
    fn a_name_that_is_no_account_is_refused() {
        assert!(sid_of("no such account - rgy - 9c1f").is_err());
        assert!(Account::of("no such account - rgy - 9c1f").is_err());
    }

    #[test]
    fn the_sid_and_the_pipe_of_an_account() {
        let sid =
            sid_text_of(&sid_of(&me()).expect("the account has a SID")).expect("a SID has a text");
        assert!(sid.starts_with("S-1-5-"), "{sid}");
        assert!(
            sid.chars()
                .all(|c| c == 'S' || c == '-' || c.is_ascii_digit()),
            "a SID is its letter, dashes and digits: {sid}"
        );
        let pipe = rgy_proto::endpoint::pipe_name_for(&me());
        assert!(pipe.starts_with("rgy-searchd-"), "{pipe}");
    }

    /// Inspect the built SDDL descriptor directly (pipe handles lack `READ_CONTROL`/return self-relative SDs).
    #[test]
    fn the_services_pipe_admits_its_account_and_nobody_below_system() {
        let sid = sid_text_of(&sid_of(&me()).expect("a SID")).expect("a text");
        let security = pipe_security(&sid).expect("the descriptor is written");
        let got = text_of(&security);
        let expected_sid = format!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GWGR;;;{sid})");
        // Windows canonicalizes the built-in local Administrator (RID -500,
        // such as `runneradmin` on GitHub Actions) to the SDDL alias `LA`.
        let expected_la = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GWGR;;;LA)";
        assert!(
            got == expected_sid || (sid.ends_with("-500") && got == expected_la),
            "unexpected pipe DACL for {sid}: got {got}, expected {expected_sid}"
        );
    }

    /// Verify the pipe accepts the descriptor and admits the target account (refusal requires a second account).
    #[test]
    fn the_pipe_is_created_with_the_services_descriptor() {
        let account = Account::of(&me()).expect("the account");
        let security = account.security().expect("the descriptor");
        let path = format!(r"\\.\pipe\rgy-searchd-sd-{}", std::process::id());
        let instance = crate::create_pipe_instance(
            &path,
            true,
            std::ptr::from_ref(security.attributes.as_ref())
                .cast_mut()
                .cast(),
        )
        .expect("the platform takes the descriptor");
        let waiting = std::thread::spawn(move || crate::connect_pipe(instance));
        // SAFETY: the pipe is this test's, by name, and nobody else is on it.
        let client = unsafe { open_client(&path) }.expect("the account connects");
        // SAFETY: the client's handle is closed here, once.
        unsafe {
            close_handle(client);
        }
        assert!(waiting.join().is_ok(), "the acceptor took the client");
    }

    /// A handle to the client end of a pipe.
    unsafe fn open_client(path: &str) -> std::io::Result<*mut c_void> {
        let name = wide(path);
        // SAFETY: the caller passes a pipe that exists; the handle is the caller's to close.
        let handle = unsafe {
            create_file(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        Ok(handle)
    }

    /// A descriptor in the platform's own language.
    fn text_of(security: &Security) -> String {
        #[link(name = "advapi32")]
        unsafe extern "system" {
            #[link_name = "ConvertSecurityDescriptorToStringSecurityDescriptorW"]
            fn to_string(
                descriptor: *mut c_void,
                revision: u32,
                info: u32,
                text: *mut *mut u16,
                len: *mut u32,
            ) -> i32;
        }
        const DACL_SECURITY_INFORMATION: u32 = 0x4;
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: the descriptor is the one `pipe_security` built, and the
        // information asked for is the one it carries.
        let ok = unsafe {
            to_string(
                security.attributes.descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(ok, 0, "the descriptor has a text");
        take_wide(text)
    }

    #[test]
    fn only_another_daemon_is_taken_over() {
        let other = std::process::id().wrapping_add(1);
        assert!(is_a_daemon(
            Path::new(r"C:\Users\a\AppData\Local\Programs\rgy\searchd.exe"),
            other
        ));
        assert!(is_a_daemon(
            Path::new(r"C:\Program Files\rgy\SEARCHD.EXE"),
            other
        ));
        assert!(!is_a_daemon(
            Path::new(r"C:\Program Files\rgy\searchd.exe"),
            std::process::id()
        ));
        assert!(!is_a_daemon(Path::new(r"C:\Windows\notepad.exe"), other));
        assert!(!is_a_daemon(Path::new(r"C:\x\rgy-autostart.exe"), other));
        assert!(!is_a_daemon(Path::new(""), other));
    }

    #[test]
    fn a_stop_is_taken_in_every_state() {
        let taken = SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN;
        for state in [SERVICE_START_PENDING, SERVICE_RUNNING, SERVICE_STOP_PENDING] {
            let status = status_for(state, 0);
            assert_eq!(status.current_state, state);
            assert_eq!(status.service_type, SERVICE_WIN32_OWN_PROCESS);
            assert_eq!(status.controls_accepted, taken, "in state {state}");
            assert_eq!(status.win32_exit_code, 0, "in state {state}");
        }
    }

    #[test]
    fn only_a_pending_state_counts_its_reports() {
        let before = CHECKPOINT.load(Ordering::Acquire);
        let first = status_for(SERVICE_START_PENDING, START_WAIT_HINT_MS);
        let second = status_for(SERVICE_START_PENDING, START_WAIT_HINT_MS);
        assert!(
            first.checkpoint > before,
            "{} after {before}",
            first.checkpoint
        );
        assert!(second.checkpoint > first.checkpoint);
        assert_eq!(first.wait_hint, START_WAIT_HINT_MS);
        let running = status_for(SERVICE_RUNNING, 0);
        assert_eq!(running.checkpoint, 0);
        assert_eq!(running.wait_hint, 0);
    }

    #[test]
    fn the_server_of_a_pipe_is_found_through_the_pipe() {
        let path = format!(r"\\.\pipe\rgy-searchd-who-{}", std::process::id());
        let instance = crate::create_pipe_instance(&path, true, std::ptr::null_mut())
            .expect("the instance is made");
        let waiting = std::thread::spawn(move || crate::connect_pipe(instance));
        // The acceptor is waiting on its instance before the question is asked.
        std::thread::sleep(Duration::from_millis(100));
        let (pid, image) = pipe_server(&path).expect("the pipe has a server");
        assert_eq!(pid, std::process::id(), "this process serves it");
        let image = image.to_string_lossy().to_lowercase();
        assert!(
            image.ends_with(".exe") && image.contains("searchd"),
            "the image of the test's own process: {image}"
        );
        assert!(
            waiting.join().is_ok(),
            "the acceptor's client came and went"
        );
        assert!(pipe_server(&path).is_none(), "the name has no server now");
    }
}
