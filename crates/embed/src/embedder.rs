// SPDX-License-Identifier: AGPL-3.0-only

//! The embedder implementations.
//!
//! Two of them, and the difference between them is the whole point of the
//! crate:
//!
//! * [`crate::embedder::null::NullEmbedder`] — the default build. It answers
//!   `EmbedError::Unsupported` and writes nothing. It exists so the
//!   crate compiles, and so the product can say *there is no model
//!   installed* instead of pretending.
//! * `local::LocalEmbedder` — the real one, behind the `onnx` feature.
//!   It plans the batches, calls the host's runtime, and normalizes what
//!   comes back.
//!
//! The two pieces of logic that must be right without a model — the batch
//! planner and the normalization — live in [`crate::embedder::batch`] and
//! [`crate::embedder::norm`] and are tested on their own. A
//! [`crate::embedder::Batch`] is one of them.

pub mod batch;
#[cfg(feature = "std")]
pub mod hashing;
pub mod norm;
pub mod null;

#[cfg(feature = "onnx")]
pub mod local;

pub use batch::{Batch, DEFAULT_BATCH_SIZE, DEFAULT_BATCH_TOKENS, plan_batches};
pub use null::NullEmbedder;

#[cfg(feature = "std")]
pub use hashing::HashingEmbedder;

/// The L2 normalization. It needs one square root, and the square root
/// lives in `std`: the `std`-off build is the bare-metal floor, where there
/// is no model and therefore no vector to normalize. A test of a
/// `std`-only function stands down with the function.
#[cfg(feature = "std")]
pub use norm::l2_normalize_in_place;

#[cfg(feature = "onnx")]
pub use local::LocalEmbedder;

pub use crate::model::EMBEDDING_VERSION;
