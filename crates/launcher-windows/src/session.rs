// SPDX-License-Identifier: AGPL-3.0-only

//! Checks whether the process runs on a visible desktop (not session 0 / non-interactive).

use crate::win::*;

/// Whether this session has a desktop to draw on.
pub fn available() -> bool {
    windows_available()
}

/// `WSF_VISIBLE`: the station is on a visible desktop.
const WSF_VISIBLE: u32 = 0x0001;

/// Returns true if the window station has `WSF_VISIBLE` set (fail-open on query error).
fn windows_available() -> bool {
    match station_flags() {
        Ok(flags) => flags & WSF_VISIBLE != 0,
        // Fail open: let window creation decide if the station query fails.
        Err(_) => true,
    }
}

fn station_flags() -> Result<u32, ()> {
    use core::ffi::c_void;

    const UOI_FLAGS: i32 = 1;

    unsafe {
        let station = GetProcessWindowStation();
        if station.is_null() {
            return Err(());
        }
        let mut flags = UserObjectFlags::default();
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            station,
            UOI_FLAGS,
            (&mut flags as *mut UserObjectFlags).cast::<c_void>(),
            core::mem::size_of::<UserObjectFlags>() as u32,
            &mut needed,
        );
        if ok == 0 {
            return Err(());
        }
        Ok(flags.dw_flags)
    }
}

/// Win32 `USEROBJECTFLAGS`: must pass the full 12-byte struct (`GetUserObjectInformationW` fails with `ERROR_INSUFFICIENT_BUFFER` on 4 bytes); flags live at
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct UserObjectFlags {
    f_inherit: i32,
    f_reserved: i32,
    dw_flags: u32,
}

// Compile-time ABI check for Win32 USEROBJECTFLAGS (12 bytes, dw_flags at offset 8).
const _: () = assert!(core::mem::size_of::<UserObjectFlags>() == 12);
const _: () = assert!(core::mem::offset_of!(UserObjectFlags, dw_flags) == 8);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_a_boolean_and_not_a_panic() {
        let _ = available();
    }

    /// Regression: passing 4 bytes instead of 12 failed with `ERROR_INSUFFICIENT_BUFFER`.
    #[test]
    fn the_platform_answers_the_question() {
        assert!(
            station_flags().is_ok(),
            "the platform answered the flags: {:?}",
            station_flags()
        );
    }

    #[test]
    fn the_flags_are_the_third_field_of_the_structure() {
        assert_eq!(core::mem::size_of::<UserObjectFlags>(), 12);
        let flags = UserObjectFlags {
            f_inherit: 1,
            dw_flags: 0x0001,
            ..UserObjectFlags::default()
        };
        assert_eq!(flags.dw_flags, 0x0001);
        assert_eq!(flags.dw_flags & WSF_VISIBLE, WSF_VISIBLE);
    }
}
