// SPDX-License-Identifier: Apache-2.0

//! The daemon as a Windows service: `searchd --service --user <account>`.
//!
//! A daemon that runs from a login entry has the privileges of the person
//! who signed in, and that is the right default for it. What it costs is
//! written where the journal is opened: a volume handle needs the rights an
//! elevated process has, so a daemon without them is refused the change
//! journal and lists the whole tree again at every start. A service runs as
//! LocalSystem, before anybody signs in, and a sign-out does not stop it.
//!
//! Three things are different in session 0, and each has its part below:
//!
//! - **The process is the Service Control Manager's.** It says when it is
//!   still starting and when it runs, and it goes when it is told to.
//! - **There is no console.** The standard handles point at a log file
//!   before anything is printed: `errln!` stops at a failed write, and a
//!   service's stderr is nobody's.
//! - **The service is not the account it serves.** `--user` names it; the
//!   profile is found through the profile list, the pipe through the
//!   protocol's own sanitizer, and the pipe admits that account by SID.
//!
//! And one rule is reversed here on purpose. Two daemons leave a name to
//! the one that holds it; the service takes it. A daemon that a login entry
//! started before the service was installed is on the pipe the service owns,
//! and a service that left would not start for as long as that sign-in
//! lasted. It is ended, and only when the pipe's server is `searchd.exe`.

use std::ffi::c_void;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// The service's name, the way the Service Control Manager holds it.
pub const SERVICE_NAME: &str = "rgy-searchd";

/// A log is started again once it has grown past this; the old one stays
/// beside it. A service that runs for months writes a line per boot and a
/// line per walk, and a file nobody rotates is a file nobody reads.
pub const LOG_LIMIT: u64 = 1024 * 1024;

/// How long the Service Control Manager is told a start may take before the
/// next report. What the start-pending state covers is the reading of the
/// configuration — the flags, the account, the pipe — and an account lookup
/// can be a domain away. The first index is built under "running", for the
/// reason written at [`running`].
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
/// What `StartServiceCtrlDispatcherW` answers to a process the SCM did not
/// start: there is no controller on the other end.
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

/// `HKEY_LOCAL_MACHINE`, the way the platform spells a predefined key.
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

/// `SERVICE_TABLE_ENTRYW`: a service's name and the function the SCM calls
/// with it. The table ends with an entry that has neither.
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
    // SAFETY: the pointer is to an ended string the platform allocated with
    // LocalAlloc, and it is freed here, once.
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
    // SAFETY: the name is ended. The first call measures: the buffers are
    // absent and the two lengths are what it fills.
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
    // The domain comes back whether it is wanted or not: the call insists
    // on a buffer for it, and answers "too small" without one. It is not
    // read: the account was found by its name alone.
    let mut domain = vec![0u16; domain_len.max(1) as usize];
    let mut kind = 0u32;
    // SAFETY: the SID buffer and the domain buffer are the lengths the
    // first call asked for.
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
    // SAFETY: `sid` is what `sid_of` wrote, whole, and the text it answers
    // is read and freed by `take_wide`.
    if unsafe { convert_sid_to_string(sid.as_ptr().cast(), &mut text) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(take_wide(text))
}

/// The profile folder of a SID, the way the platform spells it.
///
/// The profile list is keyed by SID, not by account name: the folder of
/// `dan` may be `C:\Users\dan.AD` or `C:\Users\dan.COMPANY`, and a path
/// built from the name is a folder that is not there. The account is
/// resolved to its SID first, and the folder is read from the platform.
fn profile_of_sid(sid_text: &str) -> std::io::Result<PathBuf> {
    let sub_key = wide(&format!(
        "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList\\{sid_text}"
    ));
    let value = wide("ProfileImagePath");
    let mut bytes = 0u32;
    // SAFETY: both strings are ended. The first call measures: the data
    // buffer is absent and the byte count is what it fills.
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
    // SAFETY: the buffer is the size the first call asked for. An expanded
    // string comes back expanded: asked for by its own type flag.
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

/// An account as the service needs it: the name it was given, its SID in
/// text, and the folder its profile is.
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

    /// The pipe the account's clients ask on: the protocol's own name for
    /// it, so the service is found by a client that asks for nobody special.
    pub fn pipe(&self) -> String {
        rgy_proto::endpoint::pipe_name_for(&self.name)
    }

    /// The descriptor of that pipe: the account may ask, and above it only
    /// SYSTEM and the administrators.
    pub fn security(&self) -> std::io::Result<Security> {
        pipe_security(&self.sid_text)
    }
}

// --- who the pipe admits ----------------------------------------------------

/// A security descriptor, in the attributes a pipe is created with.
pub struct Security {
    attributes: Box<SecurityAttributes>,
}

// SAFETY: the descriptor is written once, before the value is shared, and
// read by the platform after that.
unsafe impl Send for Security {}
// SAFETY: as above; nothing mutates it again.
unsafe impl Sync for Security {}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: the descriptor was allocated by the platform for
        // LocalFree, and nothing else frees it.
        unsafe {
            local_free(self.attributes.descriptor);
        }
    }
}

/// A pipe that admits one account, and above it only SYSTEM and the
/// administrators.
///
/// A pipe created with no descriptor gets the default one: full control for
/// SYSTEM, the administrators and the CREATOR -- which, for a service, is
/// SYSTEM again -- and read for everyone else. A client that may only read
/// may not ask. So the account the service serves is named by SID, and
/// nobody below SYSTEM is admitted but that account.
pub fn pipe_security(sid_text: &str) -> std::io::Result<Security> {
    debug_assert!(
        sid_text.starts_with("S-1-"),
        "the text of a SID: {sid_text}"
    );
    let text = wide(&format!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;{sid_text})"));
    let mut descriptor: *mut c_void = std::ptr::null_mut();
    // SAFETY: the string is a descriptor in the platform's own language,
    // ended, and built from a SID text the platform wrote.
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

/// The descriptor the service's pipe is created with, or none: outside a
/// service the pipe keeps the default, and the creator is the user.
static PIPE_SECURITY: std::sync::OnceLock<Security> = std::sync::OnceLock::new();

/// Keep the descriptor every instance of the service's pipe is created with.
pub fn keep_pipe_security(security: Security) -> Result<(), Security> {
    PIPE_SECURITY.set(security)
}

/// The attributes a pipe instance is created with: the service's, or none.
pub fn pipe_attributes() -> *mut c_void {
    match PIPE_SECURITY.get() {
        // The platform takes the pointer without writing through it; the
        // descriptor is shared by every instance for the life of the service.
        Some(security) => std::ptr::from_ref(security.attributes.as_ref())
            .cast_mut()
            .cast(),
        None => std::ptr::null_mut(),
    }
}

// --- the Service Control Manager -------------------------------------------

/// The handle the SCM handed this service. Outside a service there is none,
/// and every report below is a no-op: the daemon in a console calls the same
/// places and says nothing to anybody.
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
    // SAFETY: the handle is the one the SCM gave this service, and the
    // struct is complete.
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
        // A stop is taken in every state, and from the first report: the
        // first index of a large tree runs for minutes under "running", and
        // an uninstall or an upgrade that arrives inside it has to be able
        // to stop the service. A control the service has not accepted is
        // sent to nobody, and an installer waiting for one waits its thirty
        // seconds out and fails.
        controls_accepted: SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
        win32_exit_code: 0,
        service_specific_exit_code: 0,
        // A pending state counts its reports: it is how the SCM tells a
        // service that is still starting from one that has stopped saying.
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

/// The service is running: said once everything a start can be refused for
/// has been read — the flags, the account, the pipe — and **before** the
/// first index is built.
///
/// It used to be said when the pipe answered, and that was wrong by the
/// installer's rule. Windows Installer waits for a service to start for
/// thirty seconds and no longer, whatever the service is doing (the
/// `ServiceControl` table's `Wait` column: "a maximum of 30 seconds"). The
/// first index is as long as the tree is — minutes on a profile with
/// millions of files — so an installer that waited for the pipe failed on
/// every machine that had the files to justify the service.
///
/// What the thirty seconds still catch is a start that cannot work. An
/// account that is nobody's, a pipe that cannot be secured, a log that
/// cannot be opened: each is refused in its first second, which is a second
/// the installer is still waiting in. From here to the end of the first
/// index the pipe does not exist, and a client that asks in between is told
/// there is no daemon — which, for those minutes, is true. A daemon that a
/// login entry started keeps answering there until the service takes its
/// name.
pub fn running() {
    report(SERVICE_RUNNING, 0);
}

/// Report a failed startup cleanly to the Service Control Manager before
/// exiting, so SCM fails immediately instead of waiting out the 30-second
/// service-start timeout.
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
    // SAFETY: the handle is the one the SCM gave this service, and the
    // struct is complete.
    unsafe {
        set_service_status(handle, &status);
    }
}

/// What the SCM asks of a service. A stop is one thing whatever the state
/// it arrives in: the daemon keeps nothing a stop would save, the next
/// start reads the journal, and an index being built is saved whole or not
/// at all.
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

/// The function the SCM calls, on a thread of its own, once this process
/// has been handed over by [`dispatch`].
extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let name = wide(SERVICE_NAME);
    // SAFETY: the name is ended, and the handler is the one above.
    let handle = unsafe { register_ctrl_handler(name.as_ptr(), Some(control_handler)) };
    if handle.is_null() {
        // No handle, no way to say anything: the SCM sees the process go.
        std::process::exit(2);
    }
    STATUS_HANDLE.store(handle, Ordering::Release);
    // The service's words go to its log from here on, and only from here:
    // until the SCM took the process, its stderr was the console's of
    // whoever ran it, and a refusal below is said there.
    log_before_anything(&crate::arguments(), true);
    still_starting();
    crate::run();
    // `run` parks on the pipe it serves. Coming back from it is not serving.
    report(SERVICE_STOPPED, 0);
    std::process::exit(2);
}

/// Hand this process to the Service Control Manager, for the life of the
/// service.
///
/// The call does not come back: the SCM runs [`service_main`] on a thread
/// of its own, and this thread waits in the dispatcher until the service
/// stops. Started from a console, there is no controller on the other end,
/// and the sentence says where a service is started from.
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
    // SAFETY: the table is ended by the empty entry, and both its pointers
    // outlive the call.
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

/// The folder the platform keeps machine-wide data in: `%ProgramData%`.
/// A service has a profile of its own, under the system folder, and
/// anything left there is something nobody looking for it would find.
pub fn shared_dir() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// Where the service keeps what it writes: the index, the state beside it
/// and the log.
pub fn data_dir() -> PathBuf {
    shared_dir().join("rgy")
}

/// Where a non-service background daemon keeps its log when `--log` is omitted:
/// `%LOCALAPPDATA%\rgy\searchd.log`, beside its per-user index.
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

/// Whether a non-service invocation is a background pipe daemon that should
/// detach from an auto-created popup console and log to disk when it has no
/// terminal or stderr of its own.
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

/// Detach a pipe daemon from its own auto-created console window (e.g. Task
/// Scheduler or `HKCU\...\Run` logon launch) and point its standard handles
/// at `%LOCALAPPDATA%\rgy\searchd.log` when `--log` was not passed.
///
/// Leaves an interactive terminal (`GetConsoleProcessList` >= 2) and any
/// piped test stderr completely untouched.
pub fn detach_for_background(args: &[String]) {
    if !wants_background_detach(args) {
        return;
    }
    let has_explicit_log = args.iter().any(|a| a == "--log");
    // SAFETY: Win32 console queries take no invalid pointers; `attached` is a
    // stack array whose length is passed as `count`.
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
        // SAFETY: standard output/error have been redirected away from the
        // console before giving the console back.
        unsafe {
            free_console();
        }
        return;
    }
    if !has_explicit_log {
        // Detached with no console at all (e.g. CREATE_NO_WINDOW + null stdio):
        // only redirect when stderr has no valid handle, never stealing a pipe.
        let stderr = unsafe { get_std_handle(STD_ERROR_HANDLE) };
        if stderr.is_null() || stderr == INVALID_HANDLE_VALUE {
            let _ = log_to(&user_log_path());
        }
    }
}

/// Point the standard handles at a file before anything is printed: the one
/// the daemon was asked for, or — for a service — its own.
///
/// It has to come before the console is asked about, because the library
/// reads each standard handle once and keeps it. A service points them
/// once the SCM has taken the process, so that a process the SCM did not
/// start still has a console to be refused on.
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

/// Send the standard handles to a file, appended to.
///
/// It has to be the first thing a process does: the library reads each
/// standard handle once and keeps it. A file is no console, so the console's
/// UTF-16 path is never taken, and the bytes go to the file as written.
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
    // The handles below borrow the file: it stays open for the life of the
    // process, and nothing closes it.
    std::mem::forget(file);
    for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: `which` is one of the two standard handles, and the file's
        // handle is open for as long as the process is.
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
    // SAFETY: `pipe` is a handle to a named pipe's client end, which is
    // what the call asks for.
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
    // SAFETY: the buffer and its length are the call's, and the flags are
    // the name as Win32 spells it.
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

/// Whether a process is a daemon this service may end: another process,
/// whose image is `searchd.exe`. Anything else on the pipe is left alone,
/// and the first-instance flag says the name is taken.
pub fn is_a_daemon(image: &Path, pid: u32) -> bool {
    pid != std::process::id()
        && image
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("searchd.exe"))
}

/// End the daemon that holds a pipe, so the service can hold it.
///
/// Whether one was ended. Nobody on the pipe is `false` too: there was
/// nothing to do. Something that is not a daemon is left, and the caller
/// hears the name is taken the way any daemon does.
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
        // SAFETY: the rights are the two a stop needs: to end it, and to be
        // told when it has ended.
        let process = unsafe { open_process(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };
        if process.is_null() {
            // Gone between the two calls, or not this service's to end: ask
            // again, until the pipe has no server.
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
        // SAFETY: the process is the pipe's server and a daemon, by the two
        // tests above. The code is the one a daemon that found another
        // leaves with.
        unsafe {
            terminate_process(process, crate::EXIT_ANOTHER_DAEMON as u32);
            // Its handles close with it, and the pipe's name is free only
            // once they have.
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

    /// The account the test runs as is found by its name, and its profile is
    /// the one the environment calls home.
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

    /// A name that is no account is refused, and not mapped to a folder.
    #[test]
    fn a_name_that_is_no_account_is_refused() {
        assert!(sid_of("no such account - rgy - 9c1f").is_err());
        assert!(Account::of("no such account - rgy - 9c1f").is_err());
    }

    /// The SID is the platform's text for it, and the pipe is the protocol's.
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

    /// The descriptor of the service's pipe, read back from the descriptor
    /// itself: the account may ask, and above it only SYSTEM and the
    /// administrators. Nobody else is named.
    ///
    /// The descriptor is not read back from the pipe. A pipe's server
    /// handle is created with the access a server needs and no more, and
    /// without READ_CONTROL the platform's reader answers nothing; with
    /// it, what comes back is self-relative, which the text converter
    /// does not take. So the text is compared on the descriptor, and the
    /// next test asks the pipe itself the one question a test without a
    /// second account can ask: that the account connects.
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

    /// The platform takes the descriptor for the pipe, and the account the
    /// service serves connects to what it made.
    ///
    /// What is not asked here is the other half — that an account OUTSIDE
    /// the descriptor is refused. It needs a second account on the
    /// machine, which a test does not have; the service's own first
    /// minutes answer it, in the MSI's install.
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

    /// Only another process whose image is `searchd.exe` is a daemon this
    /// service ends: not this one, and not anything else on a pipe.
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

    /// A stop is taken in every state the service reports, and from the
    /// first: the first index runs for minutes under "running", and an
    /// uninstall or an upgrade that arrives inside it has to be able to
    /// stop the service.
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

    /// Only a pending state counts its reports, and it is the one state
    /// that carries a wait hint: a checkpoint on "running" would tell the
    /// manager that the service is still on its way somewhere.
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

    /// The server of a pipe is found through the pipe: its id and its image.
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
