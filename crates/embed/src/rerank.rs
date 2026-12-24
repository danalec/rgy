// SPDX-License-Identifier: AGPL-3.0-only

//! The reranker implementations.
//!
//! Three of them:
//!
//! * [`crate::rerank::null::NullReranker`] — the default build. Tier 1 is
//!   RRF fusion only, and the fusion is not this crate's business; the
//!   null reranker is the tier-1 answer.
//! * `cross_encoder::CrossEncoderReranker` — tier 2, behind the `onnx`
//!   feature: the cross-encoder over the top candidates, inside a budget.
//! * [`crate::rerank::tier`] — the rule that says which tier a query gets.
//!
//! The budget logic lives in [`crate::rerank::budget`] and is pure: given a
//! per-pair cost and a millisecond budget, it says how many of the top
//! candidates to rerank. That is the part that must be right without a
//! model, because it is the part that keeps the 200 ms p95 target.

pub mod budget;
pub mod null;
pub mod tier;

#[cfg(feature = "onnx")]
pub mod cross_encoder;
#[cfg(feature = "onnx")]
pub mod ltr_onnx;

pub use budget::{CostModel, plan_rerank_budget};
pub use null::NullReranker;
pub use tier::{
    RERANK_K_DEFAULT, RERANK_K_MAX, RERANK_K_MIN, Tier, TierRequest, clamp_k, select_tier,
    to_rerank_tier,
};

#[cfg(feature = "onnx")]
pub use cross_encoder::CrossEncoderReranker;
#[cfg(feature = "onnx")]
pub use ltr_onnx::NativeLtrReranker;
