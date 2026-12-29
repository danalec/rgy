// SPDX-License-Identifier: AGPL-3.0-only

//! `rgy-core` — the portable, `no_std` heart of the rgy retrieval platform.
//!
//! This crate owns every algorithm and every byte layout that does not need a
//! machine: index format definitions, serialization, chunking contracts,
//! tokenizers and normalizers, hashing and content fingerprints, BM25 scoring,
//! vector distance/quantization primitives, reciprocal rank fusion, the query
//! AST and planner, result/diagnostic/config types, and the pure platform
//! traits. It has **zero** I/O: no `std::fs`, no `std::net`, no threads, no
//! async, no OS handles, no GPU runtime, and no dependency on any platform
//! crate.
//!
//! # Why a separate core
//!
//! The existing tree already has a fast `no_std` name engine (`rgy-name-core`,
//! the `FSIDX015` blob) and a vendored pack store (`RGXTVP01`/`RGXTVM01`).
//! Those formats are byte-for-byte contracts with golden fixtures; this crate
//! does not replace them. It adds the versioned segment formats and the
//! retrieval algorithms that the exact/lexical/semantic/hybrid platform needs,
//! and it *knows how to validate* the existing blobs so the two can coexist in
//! one generation manifest. See [`format`].
//!
//! # `no_std`
//!
//! `#![no_std]` is unconditional. `extern crate alloc` supplies `Vec`,
//! `String` and `BTreeMap`; nothing here needs `std`. The two halves of the
//! claim are two separate gates: a build for `x86_64-unknown-none` proves the
//! crate COMPILES without an OS, and a host `--no-default-features
//! --all-targets` clippy proves its TESTS compile without `std`. A test of a
//! `std`-only item stands down with the item.
//!
//! The crate is Apache-2.0, like the rest of the product — see COPYING.

#![no_std]

extern crate alloc;

#[cfg(all(feature = "std", not(test)))]
extern crate std;

/// The test macros: `vec!`, `format!`, `assert_eq!`. The crate is `no_std` at
/// its root, so the core prelude has none of them.
#[cfg(test)]
#[macro_use]
extern crate std;

pub mod arena;
pub mod ast;
pub mod bitmask_tape;
pub mod bm25;
pub mod bundle;
pub mod calib;
pub mod chunk;
pub mod cjk_vec;
pub mod compact;
pub mod config;
pub mod crypto;
pub mod entity;
pub mod format;
pub mod hash;
pub mod ingest;
pub mod kdf;
pub mod lang;
mod lang_id;
pub mod lexical;
pub mod ltr;
pub mod query;
pub mod rrf;
pub mod sha256;
pub mod stem;
pub mod time;
pub mod token;
pub mod traits;
pub mod varint;

use core::fmt;

/// Every error in the core is a small, `Copy`, code-bearing enum.
///
/// `std::error::Error` and `Box<dyn Error>` are deliberately absent: both need
/// `std`, and a boxed error erases the code that `rgy_proto` has to carry on
/// the wire. Conversion into a boxed error, if a host wants one, happens in
/// `rgy-cli`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CoreError {
    /// A buffer ended before the field did.
    Truncated,
    /// A header's magic did not match.
    BadMagic,
    /// A format version this reader cannot open.
    UnsupportedVersion { found: u32, supported: u32 },
    /// A header or block checksum disagreed with its payload.
    ChecksumMismatch,
    /// A structurally invalid value, with a static reason.
    Malformed(&'static str),
    /// Integer arithmetic would have lost bits.
    Overflow,
    /// A declared capacity exceeds what the caller allows.
    Capacity,
    /// An operation that needs at least one element got none.
    Empty,
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated input"),
            Self::BadMagic => f.write_str("bad magic"),
            Self::UnsupportedVersion { found, supported } => {
                write!(
                    f,
                    "unsupported version {found} (this build reads {supported})"
                )
            }
            Self::ChecksumMismatch => f.write_str("checksum mismatch"),
            Self::Malformed(why) => write!(f, "malformed: {why}"),
            Self::Overflow => f.write_str("integer overflow"),
            Self::Capacity => f.write_str("capacity exceeded"),
            Self::Empty => f.write_str("empty input"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for CoreError {}

/// The core's result type.
pub type Result<T, E = CoreError> = core::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_copy_and_carry_a_reason() {
        let e = CoreError::UnsupportedVersion {
            found: 9,
            supported: 2,
        };
        let copied = e;
        assert_eq!(e, copied);
        assert!(alloc::format!("{e}").contains("unsupported version 9"));
    }
}
