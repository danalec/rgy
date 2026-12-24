// SPDX-License-Identifier: AGPL-3.0-only

//! `rgy-store` — the on-disk store.
//!
//! This crate owns every **write** the index makes: the immutable `.rgyseg`
//! segments, the write-ahead log, the generation files, and the atomic
//! manifest swap that publishes a generation. The format definitions
//! themselves live in `rgy-core`, so a reader can be built without a
//! filesystem; this crate is the one that writes them.
//!
//! The commit protocol is the design's §6.5, and it is the part of the
//! system that has to be right when the power goes out:
//!
//! ```text
//! 1  write the new segments            fsync each file
//! 2  write the generation manifest    fsync
//! 3  rename it into place             fsync the directory
//! 4  publish the generation pointer    fsync
//! 5  collect the generations nobody points at
//! ```
//!
//! A crash before step 4 leaves the previous generation live and the new
//! segments as garbage; a crash during step 4 leaves one of two CRC-checked
//! slots valid. Nothing else is published, and nothing is published twice.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

#[cfg(feature = "std")]
pub mod bundle;
pub mod manifest;
pub mod segment;
pub mod wal;

#[cfg(feature = "std")]
pub mod store;
