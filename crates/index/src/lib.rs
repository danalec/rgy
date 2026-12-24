// SPDX-License-Identifier: AGPL-3.0-only

//! `rgy-index` — the ingestion coordinator.
//!
//! This crate is the join between three things that must not know about
//! each other: the **change source** that says a file moved, the **store**
//! that makes the result durable, and the **core** that decides what the
//! file's text is and how it is chunked.
//!
//! The pipeline it runs is the design's §6, and the two properties it
//! exists to guarantee are:
//!
//! 1. **Nothing is re-extracted that did not change.** The decision key
//!    (`content_hash`, `metadata_signature`, `extractor_version`,
//!    `rules_hash`) is compared before any work is done, so one changed file
//!    in a volume of a million does not re-extract the volume.
//! 2. **A chunk's vector is never requested before its lexical record is
//!    durable.** The commit barrier is between the two, and the WAL records
//!    it.
//!
//! Everything the coordinator needs from the outside is **injected**: the
//! filesystem, the change source, the extractor and the hasher. The crate
//! therefore has no platform dependency of its own, and its tests run
//! against an in-memory filesystem.
//!
//! [`kept`] is the one thing the index holds that no walk finds: the files
//! the user starred, which may live outside the sync's root. Its decisions
//! are pure functions — what to index, what the vanish answer must not
//! delete, what a star that went away takes with it — and the sidecar of the
//! previous run's list sits beside the index with the rest of them.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

pub mod coordinator;
pub mod kept;
pub mod report;
