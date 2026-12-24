// SPDX-License-Identifier: AGPL-3.0-only

//! MSI custom-action DLL (`CpuTier` and `PutTheBuild`) for x86_64 multi-tier installs.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

#[link(name = "msi", kind = "raw-dylib")]
unsafe extern "system" {
    /// `MsiSetPropertyW` via `raw-dylib` (no Windows SDK needed).
    fn MsiSetPropertyW(h_install: *mut c_void, name: *const u16, value: *const u16) -> u32;
    /// `MsiGetPropertyW`; null buffer returns character length excluding terminator.
    fn MsiGetPropertyW(
        h_install: *mut c_void,
        name: *const u16,
        value: *mut u16,
        length: *mut u32,
    ) -> u32;
}

const SUCCESS: u32 = 0;
const INSTALL_FAILURE: u32 = 1603;

const BINARIES: [&str; 5] = [
    "searchctl.exe",
    "searchd.exe",
    "rgy-autostart.exe",
    "rgxy.exe",
    "rgy.exe",
];

/// Null-terminated ASCII wide string (fits longest tier name `portable` + NUL).
fn wide(word: &str) -> [u16; 9] {
    debug_assert!(word.len() < 9);
    let mut value = [0u16; 9];
    for (slot, byte) in value.iter_mut().zip(word.bytes()) {
        *slot = u16::from(byte);
    }
    value
}

/// Read one property of the install, as the installer spells it.
unsafe fn property(h_install: *mut c_void, name: &str) -> Option<String> {
    let wide_name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut length = 0u32;
    // SAFETY: `name` is null-terminated; null output buffer queries the required length.
    let code = unsafe {
        MsiGetPropertyW(
            h_install,
            wide_name.as_ptr(),
            std::ptr::null_mut(),
            &mut length,
        )
    };
    if code != SUCCESS || length == 0 {
        return None;
    }
    // Add 1 for NUL terminator.
    let mut room = length + 1;
    let mut buffer = vec![0u16; room as usize];
    // SAFETY: the buffer holds `room` characters, one more than the value needs, and `room` says so.
    let code = unsafe {
        MsiGetPropertyW(
            h_install,
            wide_name.as_ptr(),
            buffer.as_mut_ptr(),
            &mut room,
        )
    };
    if code != SUCCESS {
        return None;
    }
    // On success `room` is the length, terminator not included.
    buffer.truncate(room as usize);
    String::from_utf16(&buffer).ok()
}

/// Set `RGY_CPU` to the build this machine runs.
///
/// # Safety
///
/// `h_install` must be a valid Windows Installer handle provided by MSI.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CpuTier(h_install: *mut c_void) -> u32 {
    let property = wide("RGY_CPU");
    let value = wide(rgy_discovery::cpu::tier().name());
    // SAFETY: both strings are null-terminated (zero-filled past the word) and `h_install` is MSI's handle.
    if unsafe { MsiSetPropertyW(h_install, property.as_ptr(), value.as_ptr()) } == SUCCESS {
        SUCCESS
    } else {
        INSTALL_FAILURE
    }
}

/// Copies the chosen tier over root binaries using `CustomActionData` (`<INSTALLFOLDER>|<tier>`).
///
/// # Safety
///
/// `h_install` must be a valid Windows Installer handle provided by MSI.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn PutTheBuild(h_install: *mut c_void) -> u32 {
    // SAFETY: the handle is the installer's own.
    let data = unsafe { property(h_install, "CustomActionData") };
    let Some(data) = data else {
        return INSTALL_FAILURE;
    };
    let Some((dir, tier)) = data.rsplit_once('|') else {
        return INSTALL_FAILURE;
    };
    let root = PathBuf::from(dir);
    let from = root.join(tier);
    // Missing tier folder (uninstall or portable-only MSI): nothing to copy.
    if !from.is_dir() {
        return SUCCESS;
    }
    if put_the_build(&root, &from).is_err() {
        return INSTALL_FAILURE;
    }
    SUCCESS
}

/// Copies the five binaries from `from` to `root`, skipping identical files (safe for repairs).
fn put_the_build(root: &Path, from: &Path) -> std::io::Result<()> {
    for name in BINARIES {
        let source = from.join(name);
        let target = root.join(name);
        if target.is_file() && std::fs::read(&source)? == std::fs::read(&target)? {
            continue;
        }
        std::fs::copy(&source, &target)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rgy-cputier-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("znver4")).unwrap();
        dir
    }

    #[test]
    fn the_root_takes_the_tuned_build_and_keeps_what_is_already_it() {
        let dir = dir("copy");
        for name in BINARIES {
            std::fs::write(dir.join("znver4").join(name), format!("tuned {name}")).unwrap();
            std::fs::write(dir.join(name), "portable").unwrap();
        }
        std::fs::write(dir.join("searchd.exe"), "tuned searchd.exe").unwrap();
        std::fs::remove_file(dir.join("rgxy.exe")).unwrap();

        put_the_build(&dir, &dir.join("znver4")).unwrap();

        for name in BINARIES {
            let wanted = format!("tuned {name}");
            assert_eq!(
                std::fs::read_to_string(dir.join(name)).unwrap(),
                wanted,
                "{name}"
            );
        }

        std::fs::write(dir.join("znver4").join("rgy.exe"), "a later build").unwrap();
        put_the_build(&dir, &dir.join("znver4")).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("rgy.exe")).unwrap(),
            "a later build"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_data_splits_into_the_directory_and_the_build() {
        for (data, dir, tier) in [
            (
                r"C:\Program Files\rgy\|znver4",
                r"C:\Program Files\rgy\",
                "znver4",
            ),
            (
                r"C:\Program Files (x86)\tools\rgy\|avx2",
                r"C:\Program Files (x86)\tools\rgy\",
                "avx2",
            ),
        ] {
            let got = data.rsplit_once('|').unwrap();
            assert_eq!(got, (dir, tier));
            assert_eq!(
                PathBuf::from(dir).join(tier),
                PathBuf::from(format!("{dir}{tier}"))
            );
        }
    }

    #[test]
    fn a_word_becomes_a_terminated_wide_string() {
        let expected: Vec<u16> = "portable".encode_utf16().chain(Some(0)).collect();
        assert_eq!(&wide("portable")[..9], expected.as_slice());
        for tier in rgy_discovery::cpu::Tier::ALL {
            let value = wide(tier.name());
            assert_eq!(value[8], 0, "{} fits", tier.name());
            assert!(value.iter().all(|unit| *unit < 0x80));
        }
    }
}
