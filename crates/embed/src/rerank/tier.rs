// SPDX-License-Identifier: AGPL-3.0-only

//! The ranking tiers and the rule that picks one.
//!
//! The design (§9.7) has three tiers:
//!
//! | Tier | Components | Budget | Default |
//! |---|---|---|---|
//! | 1 | RRF fusion only | ≤ 5 ms | yes |
//! | 2 | cross-encoder rerank of the top `K ∈ [20, 100]`, default 50 | ≤ 80 ms of a 200 ms p95 | yes, if it clears the eval |
//! | 3 | ColBERT-like MaxSim on the top 20–50 | 5–20 ms and ~100× the storage | `--precision`, opt-in |
//!
//! Two of those defaults are conditional, and the condition is the whole
//! subtlety:
//!
//! * tier 3 is **opt-in** — it costs a hundred times the storage for a
//!   precision the design has not measured yet;
//! * tier 2 is "yes, **if it clears the eval**". The eval has not cleared
//!   it, so tier 2 stays behind `--rerank` until it does. A tier that
//!   ships before its numbers exist is exactly the thing the design's
//!   retention rule forbids: "only keep components the eval proves".
//!
//! So the default is tier 1 — RRF fusion only — and `--rerank` asks for
//! tier 2, `--precision` for tier 3.

use rgy_core::traits::RerankTier;

/// The smallest `K` the cross-encoder reranks.
pub const RERANK_K_MIN: u16 = 20;
/// The largest `K` the cross-encoder reranks.
pub const RERANK_K_MAX: u16 = 100;
/// The `K` the cross-encoder reranks when nobody says otherwise.
pub const RERANK_K_DEFAULT: u16 = 50;

/// The tier a query is answered at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// RRF fusion only.
    One,
    /// RRF fusion and a cross-encoder over the top `K`.
    Two,
    /// RRF fusion, a cross-encoder and ColBERT-style MaxSim.
    Three,
}

/// What the caller asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierRequest {
    /// `--rerank` asks for tier 2, `--no-rerank` refuses it.
    pub rerank: Option<bool>,
    /// `--precision` asks for tier 3.
    pub precision: bool,
    /// How many candidates tier 2 reranks.
    pub rerank_k: u16,
}

impl Default for TierRequest {
    fn default() -> Self {
        Self {
            rerank: None,
            precision: false,
            rerank_k: RERANK_K_DEFAULT,
        }
    }
}

/// The tier a request is answered at.
///
/// The rule, in order:
///
/// 1. `--precision` is tier 3, whatever else was asked. It is the most
///    expensive tier and the most explicit request.
/// 2. `--rerank` is tier 2.
/// 3. Everything else — including no flag at all — is tier 1.
pub fn select_tier(request: &TierRequest) -> Tier {
    if request.precision {
        return Tier::Three;
    }
    match request.rerank {
        Some(true) => Tier::Two,
        _ => Tier::One,
    }
}

/// Clamps `K` into the design's range.
pub fn clamp_k(k: u16) -> u16 {
    k.clamp(RERANK_K_MIN, RERANK_K_MAX)
}

/// The core's rerank tier for one of the tiers.
///
/// Tier 3 needs the token dimension of the ColBERT model, which the core
/// carries in the tier itself.
pub fn to_rerank_tier(tier: Tier, token_dim: u16) -> RerankTier {
    match tier {
        Tier::One => RerankTier::None,
        Tier::Two => RerankTier::CrossEncoder,
        Tier::Three => RerankTier::ColBert { token_dim },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No flag is tier 1: the cross-encoder has not cleared its eval.
    #[test]
    fn the_default_is_tier_one() {
        let request = TierRequest::default();
        assert_eq!(select_tier(&request), Tier::One);
        assert_eq!(request.rerank_k, RERANK_K_DEFAULT);
    }

    /// `--rerank` is tier 2, `--no-rerank` is tier 1.
    #[test]
    fn the_flag_picks_tier_two() {
        let request = TierRequest {
            rerank: Some(true),
            ..TierRequest::default()
        };
        assert_eq!(select_tier(&request), Tier::Two);
        let request = TierRequest {
            rerank: Some(false),
            ..TierRequest::default()
        };
        assert_eq!(select_tier(&request), Tier::One);
    }

    /// `--precision` is tier 3, and it wins over `--no-rerank`: the caller
    /// asked for the most precise tier explicitly.
    #[test]
    fn the_precision_flag_picks_tier_three() {
        let request = TierRequest {
            precision: true,
            ..TierRequest::default()
        };
        assert_eq!(select_tier(&request), Tier::Three);
        let request = TierRequest {
            precision: true,
            rerank: Some(false),
            ..TierRequest::default()
        };
        assert_eq!(select_tier(&request), Tier::Three);
    }

    /// `K` stays in the design's range.
    #[test]
    fn k_is_clamped() {
        assert_eq!(clamp_k(0), RERANK_K_MIN);
        assert_eq!(clamp_k(19), RERANK_K_MIN);
        assert_eq!(clamp_k(50), 50);
        assert_eq!(clamp_k(100), RERANK_K_MAX);
        assert_eq!(clamp_k(1_000), RERANK_K_MAX);
    }

    /// The tiers map onto the core's vocabulary.
    #[test]
    fn the_tiers_map_onto_the_core() {
        assert_eq!(to_rerank_tier(Tier::One, 128), RerankTier::None);
        assert_eq!(to_rerank_tier(Tier::Two, 128), RerankTier::CrossEncoder);
        assert_eq!(
            to_rerank_tier(Tier::Three, 128),
            RerankTier::ColBert { token_dim: 128 }
        );
    }
}
