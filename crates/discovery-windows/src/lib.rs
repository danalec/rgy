// SPDX-License-Identifier: AGPL-3.0-only

//! Windows discovery backend: NTFS MFT scan + USN journal tail.

// Empty crate off-Windows because `src/win.rs` links against `kernel32`.
#![no_std]
#![cfg(windows)]

extern crate alloc;

pub mod indexer;
pub mod ntfs;
pub mod paths;
pub mod rdcw;
pub mod seam;
pub mod volume;
pub mod win;

/// Internal hash map for the rebuilt-path cache.
mod hmap;

pub use rdcw::RdcwWatch;
pub use seam::{MftSource, UsnWatch};
