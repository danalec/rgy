// SPDX-License-Identifier: Apache-2.0

//! The Windows Installer's answer to "which build of rgy does this machine
//! run?", as two custom actions.
//!
//! **Why a DLL.** The x86_64 MSI carries all three builds and installs one.
//! Which one is decided while the package is being installed, before
//! anything is costed, and it is decided by the same rule the one-line
//! installers follow: `searchctl --cpu`. The installer cannot run that
//! binary and read its answer (an executable custom action has no way to
//! hand stdout to a property), and it cannot ask the CPU itself: Windows
//! PowerShell 5.1 has no type that knows AVX2 (measured on the Windows
//! host), and a VBScript action leans on an engine Microsoft has
//! deprecated. So the rule is put where the installer can call it: in a
//! DLL loaded into the installer's own process.
//!
//! **`CpuTier`** reads the CPU with `rgy_discovery::cpu` — the product's
//! own probe and the product's own rule, not a second copy — and sets the
//! property `RGY_CPU` to the one word the rule gives: `portable`, `avx2`
//! or `znver4`. It reads nothing else and writes nothing but that
//! property.
//!
//! **`PutTheBuild`** puts that build where the command is found. The
//! package cannot have three components write the same five paths: Windows
//! Installer counts a file's references per component, and a path two
//! components write "breaks component reference counting" (ICE30, which
//! its validator refuses). So the package does what it can account for —
//! the portable build is installed at the root, always, and a tuned build
//! is installed under its own folder when the machine runs it — and this
//! action copies the tuned build's five binaries over the root's, after
//! the files are in and before the service starts. A root file that is
//! already the tuned one is left alone, which is what a repair finds; and
//! when the build's folder is not there — an uninstall, whose files are
//! gone before this runs — there is nothing to do, and it says so.
//!
//! **What neither does.** Neither starts a process or asks for anything:
//! CPUID and XGETBV are unprivileged, the copy runs with the rights the
//! install already has, and the only calls made are the installer's own.
//! The DLL is not a file of the package: it lives in the Binary table, is
//! never installed, and goes away with the installer's process.
//!
//! **It is `std`, like the binaries.** The rule comes from `rgy-discovery`
//! with its `std` feature off — the probe needs no thread and no
//! filesystem — but the crate it sits in allocates somewhere in its graph,
//! so something has to provide an allocator; and the copy reads files,
//! which is what `std` is for. This is an executable's half, not a library
//! of the tree.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

#[link(name = "msi", kind = "raw-dylib")]
unsafe extern "system" {
    /// The installer's own `MsiSetPropertyW`. Declared rather than linked
    /// from an import library, so the build needs no Windows SDK.
    fn MsiSetPropertyW(h_install: *mut c_void, name: *const u16, value: *const u16) -> u32;
    /// The installer's own `MsiGetPropertyW`. Called with no buffer it
    /// answers the length the value needs, in wide characters, the
    /// terminator NOT included.
    fn MsiGetPropertyW(
        h_install: *mut c_void,
        name: *const u16,
        value: *mut u16,
        length: *mut u32,
    ) -> u32;
}

/// `ERROR_SUCCESS`, the installer's code for a custom action that worked.
const SUCCESS: u32 = 0;

/// `ERROR_INSTALL_FAILURE`: a custom action that could not do its work
/// fails the install rather than leave the build to chance.
const INSTALL_FAILURE: u32 = 1603;

/// The five files an archive carries, by their names on Windows.
const BINARIES: [&str; 5] = [
    "searchctl.exe",
    "searchd.exe",
    "rgy-autostart.exe",
    "rgxy.exe",
    "rgy.exe",
];

/// A short word of ASCII, as the installer's wide string: zero-filled to
/// the end, so it is terminated. The longest word here is `portable`,
/// eight letters, and the terminator makes nine.
fn wide(word: &str) -> [u16; 9] {
    debug_assert!(word.len() < 9);
    let mut value = [0u16; 9];
    for (slot, byte) in value.iter_mut().zip(word.bytes()) {
        *slot = u16::from(byte);
    }
    value
}

/// Read one property of the install, as the installer spells it.
///
/// # Safety
///
/// `h_install` is the handle the installer passed to this action.
unsafe fn property(h_install: *mut c_void, name: &str) -> Option<String> {
    let wide_name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut length = 0u32;
    // SAFETY: the name is terminated and the buffer is absent on purpose:
    // this call asks how long the value is. With no buffer it answers
    // `ERROR_SUCCESS` and the length — measured 2026-11-28, inside a
    // deferred action, from the installer's own verbose log — and not
    // `ERROR_MORE_DATA`; a reader that insists on the latter reads nothing,
    // always.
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
    // The length is in characters WITHOUT the terminator, and the call that
    // fills the buffer wants the room the buffer has, terminator included:
    // a buffer of exactly the value's size is one the call truncates.
    let mut room = length + 1;
    let mut buffer = vec![0u16; room as usize];
    // SAFETY: the buffer holds `room` characters, one more than the value
    // needs, and `room` says so.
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
/// Called only by Windows Installer, with the install handle it owns. The
/// entry is `unsafe` because it takes a raw handle and hands it on; the
/// installer calls it through the Binary table and nothing else does.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CpuTier(h_install: *mut c_void) -> u32 {
    let property = wide("RGY_CPU");
    let value = wide(rgy_discovery::cpu::tier().name());
    // SAFETY: both strings are null-terminated, being zero-filled past
    // their word, and the handle is the one the installer passed to this
    // action.
    if unsafe { MsiSetPropertyW(h_install, property.as_ptr(), value.as_ptr()) } == SUCCESS {
        SUCCESS
    } else {
        INSTALL_FAILURE
    }
}

/// Copy the build the machine runs over the portable one at the root.
///
/// `CustomActionData` is the install directory and the build's name, with
/// a `|` between them: `<INSTALLFOLDER>|avx2`. A directory ends with its
/// separator, and a `|` is not a character a Windows path can carry. A
/// deferred action is handed no other property — not `RGY_CPU`, which the
/// first action set moments before — so everything this one needs travels
/// in that one string. For the portable build there is nothing to do.
///
/// # Safety
///
/// Called only by Windows Installer, with the install handle it owns, in
/// the elevated half of a per-machine install.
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
    // No folder, nothing to put in place. That is an uninstall — the files
    // are gone before this action runs — or a package of the portable
    // build alone, and either way the portable build at the root is one
    // every machine runs; failing here would fail every uninstall of a
    // tuned machine.
    if !from.is_dir() {
        return SUCCESS;
    }
    if put_the_build(&root, &from).is_err() {
        return INSTALL_FAILURE;
    }
    SUCCESS
}

/// Copy five binaries from `from` over the root's. A root file that is
/// already the tuned one is left alone: a running binary cannot be
/// written over, and on a repair there is nothing to change. A root file
/// that is not there is put there.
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

    /// A root file becomes the tuned build's, a root file that is already
    /// the tuned one is left alone, and a root file that is missing is put
    /// there.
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

        // A second time — a repair, when every root file is already the
        // tuned one — changes nothing and fails nothing.
        std::fs::write(dir.join("znver4").join("rgy.exe"), "a later build").unwrap();
        put_the_build(&dir, &dir.join("znver4")).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("rgy.exe")).unwrap(),
            "a later build"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The data the installer hands over splits at its LAST `|`, which a
    /// Windows path cannot carry, into the directory and the build's name.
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

    /// A short word is a terminated wide string, and the three builds'
    /// names fit it.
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
