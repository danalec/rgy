// SPDX-License-Identifier: AGPL-3.0-only

//! Detects whether the toolchain exposes the aarch64 `SDOT` intrinsic.
//!
//! `core::arch::aarch64::vdotq_s32` stabilised in Rust 1.98, and the
//! floor this tree promises is 1.89: a crate that used the intrinsic
//! unconditionally would not build on the floor it promises. The
//! detection is the one `autocfg` does, written by hand because the
//! library tree links no external crate.
//!
//! The flag it emits is `rgy_has_sdot`. It only ever matters on
//! aarch64: every other target uses a kernel that is not behind it.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RUSTC");
    if rustc_version() >= (1, 98, 0) {
        println!("cargo:rustc-cfg=rgy_has_sdot");
    }
}

/// The version of the compiler that is building this crate.
///
/// A compiler that will not say its version gets the floor: the SDOT
/// kernel is then not built, and the widening-multiply kernel is.
fn rustc_version() -> (u32, u32, u32) {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let output = match Command::new(rustc).arg("--version").output() {
        Ok(output) => output,
        Err(_) => return (1, 89, 0),
    };
    if !output.status.success() {
        return (1, 89, 0);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // The version is the second word: "rustc 1.99.0 (hash date)".
    let mut parts = text.split_whitespace();
    let _name = parts.next();
    let version = match parts.next() {
        Some(version) => version,
        None => return (1, 89, 0),
    };
    let mut numbers = version.split('.');
    let major = numbers.next().and_then(|n| n.parse().ok()).unwrap_or(1);
    let minor = numbers.next().and_then(|n| n.parse().ok()).unwrap_or(89);
    let patch = numbers.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}
