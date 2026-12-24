// SPDX-License-Identifier: AGPL-3.0-only

//! `rgy-platform` — the adapters that turn the operating system into the
//! traits `rgy-core` declares.
//!
//! The core owns every algorithm and every byte layout; this crate owns
//! every call that touches the machine. The seam is deliberately narrow: a
//! filesystem, a change source, a clock, an id generator, and a mapped
//! region.
//!
//! # The `std` feature
//!
//! `std` is **on** by default and off with `--no-default-features`. With it
//! on, the adapters answer with the real operating system. With it off, the
//! crate is `core` plus `alloc`: the calls that the platform itself offers
//! are declared by hand and still work (the clock, the entropy source), and
//! the ones that need a standard library are refused with a message that
//! says so.
//!
//! Nothing here is a second seam. The path spelling, the directory reader
//! and the file layer belong to `rgy-discovery`, and this crate asks them
//! rather than inventing an own.
//!
//! The crate is dual-licensed (`AGPL-3.0-only` OR Commercial) — see COPYING.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

/// The adapters.
pub mod adapters;

/// Where the index lives.
///
/// The resolver speaks the same vocabulary as
/// `crates/name-core/src/persist.rs`, and the two must agree: the next
/// generation's manifest has to land *with* the old index, not beside it.
/// The module needs the environment, so it exists only in a build with
/// `std`.
#[cfg(feature = "std")]
pub mod cache;
