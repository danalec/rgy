// SPDX-License-Identifier: AGPL-3.0-only

//! The adapters that turn the operating system into the traits `rgy-core`
//! declares.
//!
//! One module per seam:
//!
//! * [`fs`] — the filesystem, over [`rgy_core::traits::FileSystem`] and
//!   [`rgy_core::traits::ChunkReader`], and the mapped region the zero-copy
//!   path hands out;
//! * [`watch`] — the change sources, over
//!   [`rgy_core::traits::ChangeSource`];
//! * [`clock`] — the clock, over [`rgy_core::traits::Clock`];
//! * [`ids`] — the identifiers, over [`rgy_core::traits::IdGenerator`];
//! * [`error`] — the one error type they all report.

pub mod clock;
pub mod error;
pub mod fs;
pub mod ids;
pub mod keyring;
pub mod keys;
pub mod listener;
pub mod socket;
pub mod text;
pub mod watch;
