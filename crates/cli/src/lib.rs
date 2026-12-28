// SPDX-License-Identifier: AGPL-3.0-only

//! `rgy-cli` — the command line.
//!
//! The parsing and the rendering live here, and the binary owns the machine.
//! That split is what makes the command surface **testable**: a parser that
//! is a pure function of its arguments can be checked against every
//! ambiguity the surface has, without a filesystem and without a process.
//!
//! # The subcommand rule
//!
//! A subcommand is recognised **only as the first argument**. That is the
//! whole rule, and it exists because the tool's query language is made of
//! bare words: `rgy invoice` is a search for "invoice", and a rule that
//! made every word a command would take the language away.
//!
//! ```text
//! rgy status              the status command
//! rgy --root . status     a search for the word "status"
//! rgy invoice status      a search for "invoice status"
//! ```
//!
//! So the escape hatch is to put anything before the word — a flag, or
//! another term — and the search is a search again.

#![no_std]

extern crate alloc;

/// The standard library, for the machine: the downloader is the only part of
/// this crate that touches it, and it is behind a feature.
#[cfg(feature = "std")]
extern crate std;

pub mod args;
/// The downloader: the only place in this repository that opens a socket.
#[cfg(feature = "download")]
pub mod download;
pub mod models;
pub mod render;
pub mod saved;

pub use args::{
    CliError, Command, Mode, ModelAction, Opts, SavedAction, StarsAction, SyncAction, TvAction,
    clamp_limit, parse, usage,
};
pub use args::{Conf, Cursor, OmittedTo};
pub use models::{Installed, Models, Scope};
pub use render::RenderedHit;
pub use render::{
    DaemonState, StatusReport, render_result, render_result_json, render_status,
    render_status_json, to_json_string,
};
pub use saved::{Entry, HISTORY_KEPT, Saved};
