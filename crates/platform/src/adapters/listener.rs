// SPDX-License-Identifier: AGPL-3.0-only

//! The listener a local daemon answers on.
//!
//! A daemon that answers over a socket needs two things from the
//! platform: a place to BIND, and a way to take a client. Both are
//! platform calls, and the house's rule is that a platform call is
//! written by hand, in the seam, once -- so they live here, and the two
//! daemons in the tree (the name daemon and the retrieval daemon) share
//! them instead of each carrying a copy of the same FFI.
//!
//! The two shapes are the ones the protocol crate already names: a
//! **Windows named pipe** and a **unix domain socket**. A pipe is a
//! single connection server: `CreateNamedPipeW` creates one instance and
//! `ConnectNamedPipe` waits for the client. A socket is bound once and
//! answers as many clients as arrive.
//!
//! **The socket is made private.** The mode is set AFTER the bind,
//! where the socket exists to be set: a socket another local user can
//! connect to is a daemon that answers somebody else's questions. A mode
//! that could not be set is said out loud and is **not fatal** -- the
//! daemon is bound and answering, and a warning is the truth about a
//! socket that is still shared.

use std::io;

/// Bind a unix domain socket and make it the user's alone.
///
/// The mode is set **after** the bind, where the socket exists to be set.
/// The mode is the user's own (`0600`), and a mode that could not be set
/// is said out loud and is not fatal.
#[cfg(unix)]
pub fn bind_socket(path: &std::path::Path) -> io::Result<std::os::unix::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        eprintln!(
            "rgy: the socket {} could not be made private (0600): {e}",
            path.display()
        );
    }
    Ok(listener)
}

/// Create ONE instance of a Windows named pipe, without waiting for anybody.
///
/// With `first`, the call claims the name for this process: it fails with
/// `ERROR_ACCESS_DENIED` while any instance of the name exists, which is the
/// platform's own answer to "is another daemon listening" and cannot be raced.
/// `security` is the descriptor the instance is created with, or null for the
/// platform's default.
///
/// `CreateNamedPipeW` answers a failure with `INVALID_HANDLE_VALUE`, the way
/// most of the platform's object calls do, and never with a null: a null test
/// alone lets a refused name through as a handle of minus one, and the failure
/// comes out one call later, from the connect, as "the handle is invalid".
///
/// # Safety
///
/// `security` is handed to `CreateNamedPipeW` as its `lpSecurityAttributes`
/// and the platform reads through it: it must be null, or point at a
/// `SECURITY_ATTRIBUTES` that outlives this call and is not written by anyone
/// else while it does.
#[cfg(windows)]
pub unsafe fn pipe_instance(
    path: &str,
    first: bool,
    security: *mut core::ffi::c_void,
) -> io::Result<std::fs::File> {
    use std::os::windows::io::FromRawHandle;
    unsafe extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_size: u32,
            in_size: u32,
            timeout: u32,
            sec: *mut core::ffi::c_void,
        ) -> *mut core::ffi::c_void;
    }
    const PIPE_ACCESS_DUPLEX: u32 = 0x3;
    const PIPE_TYPE_BYTE: u32 = 0x0;
    // Acceptors are created ahead of demand, so more than one instance of
    // this pipe can exist at once. `PIPE_UNLIMITED_INSTANCES`: with the old
    // value of 1 a second `CreateNamedPipeW` fails with ERROR_PIPE_BUSY,
    // which is exactly the serialization this front no longer has.
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    /// Refuse the name when an instance of it exists already.
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX
                | if first {
                    FILE_FLAG_FIRST_PIPE_INSTANCE
                } else {
                    0
                },
            PIPE_TYPE_BYTE,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            security,
        )
    };
    if handle.is_null() || handle as usize == usize::MAX {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { std::fs::File::from_raw_handle(handle as *mut _) })
}

/// Wait on an instance for a client: `ConnectNamedPipe`.
#[cfg(windows)]
pub fn pipe_connect(file: std::fs::File) -> io::Result<std::fs::File> {
    use std::os::windows::io::AsRawHandle;
    unsafe extern "system" {
        fn ConnectNamedPipe(
            pipe: *mut core::ffi::c_void,
            overlapped: *mut core::ffi::c_void,
        ) -> i32;
    }
    let ok = unsafe { ConnectNamedPipe(file.as_raw_handle(), std::ptr::null_mut()) };
    if ok == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(535) {
            // Not ERROR_PIPE_CONNECTED (a client connected during the
            // call): the instance is closed with the file that owns it.
            drop(file);
            return Err(err);
        }
    }
    Ok(file)
}

/// Take ONE client on a Windows named pipe.
///
/// The pipe is a single-connection server: one instance is created and then
/// waited on. A caller that wants a pool creates the next instance before it
/// serves the one it has, so a client arriving in between waits for the pipe
/// instead of being refused with ERROR_PIPE_BUSY.
///
/// The instance claims nothing and carries no descriptor: a caller that needs
/// the name claimed, or the pipe created for another account, asks for it with
/// [`pipe_instance`] and [`pipe_connect`].
#[cfg(windows)]
pub fn accept_pipe(name: &str) -> io::Result<std::fs::File> {
    let path = format!(r"\\.\pipe\{name}");
    // SAFETY: the descriptor is null, which the platform reads as "the default
    // one"; nothing is pointed at.
    let instance = unsafe { pipe_instance(&path, false, std::ptr::null_mut())? };
    pipe_connect(instance)
}

/// A named pipe is Windows-only, and there is no unix counterpart here.
///
/// The two functions are PLATFORM-SPECIFIC on purpose: a unix socket
/// cannot be named on Windows and a named pipe cannot be named on unix,
/// and a stub that returns a type the platform does not have does not
/// compile. A caller that wants the other platform's answer asks for it
/// by name, and the refusal is the caller's own — the daemon's
/// `pipe:<name> is windows-only` message, for instance.
#[cfg(not(windows))]
pub fn accept_pipe(_name: &str) -> io::Result<std::fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "a named pipe is windows-only; use uds:<path> or stdio",
    ))
}

#[cfg(test)]
mod tests {
    /// The pipe is Windows-only.
    ///
    /// The refusal says which, because a caller that asked for the wrong
    /// one on this platform deserves to know it rather than to be told the
    /// address is busy.
    #[cfg(not(windows))]
    #[test]
    fn a_pipe_is_not_available_on_this_platform() {
        let err = super::accept_pipe("rgy-test").expect_err("the pipe is windows-only");
        assert!(
            err.to_string().contains("windows-only"),
            "the refusal says what is missing: {err}"
        );
    }

    /// A socket that is bound is the user's alone.
    #[cfg(unix)]
    #[test]
    fn a_bound_socket_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rgy-listener-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the folder is made");
        let path = dir.join("rgy.sock");
        let _listener = super::bind_socket(&path).expect("the socket binds");
        let mode = std::fs::metadata(&path)
            .expect("the socket is there")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the socket is the user's alone");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
