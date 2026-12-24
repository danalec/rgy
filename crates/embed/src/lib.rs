// SPDX-License-Identifier: AGPL-3.0-only

//! `rgy-embed` — local embedding and reranking.
//!
//! The core declares the `Embedder` and `Reranker` traits; this crate
//! implements them over a local model. No cloud, no network, no telemetry:
//! the model is a file the user installs, and the inference is local.
//!
//! # The rule this crate exists to enforce
//!
//! **The default build carries no model and makes no network call.**
//!
//! A model is an artifact the user explicitly installs (`rgy model install
//! <id>`), with a pinned SHA-256 verified *before* it is loaded, and there
//! is no auto-update. So the default build ships a [`embedder::NullEmbedder`]
//! that answers `Unsupported` and a [`rerank::NullReranker`] that declines:
//! a crate that says "there is no model" rather than one that pretends.
//! There is no HTTP client in this crate and there will not be one — the
//! downloader lives in the CLI, where the network policy lives.
//!
//! # What is here
//!
//! * [`model`] — the model card, the install consent, the digest gate and
//!   the store of installed models;
//! * [`sha256`] — the SHA-256 the gate verifies against, written here
//!   because the library tree links no external crate;
//! * [`tokenizer`] — the tokenizer's contract: the version, the
//!   determinism rule and the truncation policy;
//! * [`embedder`] — the null embedder, the local embedder, the batch
//!   planner and the L2 normalization;
//! * [`rerank`] — the null reranker, the cross-encoder, the budget and the
//!   tier rule;
//! * `onnx` — the seam to the runtime, behind the `onnx` feature: the
//!   C-ABI layouts and the trait a host implements;
//! * `compute` — the compute-backend selection, behind the `gpu` feature.
//!   The GPU path is opt-in and never required.
//!
//! # `std`
//!
//! `std` is on by default: this crate owns the model runtime. The
//! `std`-off build still compiles — it is the bare-metal floor, where
//! there is no model and therefore no vector to normalize.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

#[cfg(all(feature = "std", not(test)))]
extern crate std;

/// The test macros: `vec!`, `format!`, `assert_eq!`. The crate is `no_std`
/// at its root when the `std` feature is off, so the core prelude has none
/// of them.
#[cfg(test)]
#[macro_use]
extern crate std;

/// The embedder implementations.
pub mod embedder;
/// The model card: what a model is, what it needs, and what it costs.
pub mod model;
/// The models this build knows about, with their pinned digests.
pub mod registry;
/// The reranker implementations.
pub mod rerank;
/// SHA-256: the digest the install gate verifies against.
pub use rgy_core::sha256::{Sha256, sha256, sha256_hex};
/// The tokenizer's contract: the version, the determinism rule, the
/// truncation policy.
pub mod tokenizer;

/// The seam to the ONNX runtime: the C-ABI layouts and the trait a host
/// implements.
#[cfg(feature = "onnx")]
pub mod onnx;

/// The compute-backend selection. The accelerator is opt-in and never
/// required.
#[cfg(feature = "gpu")]
pub mod compute;
