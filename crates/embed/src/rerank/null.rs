// SPDX-License-Identifier: AGPL-3.0-only

//! A reranker that has nothing to say.
//!
//! Tier 1 is RRF fusion alone, and the fusion belongs to the planner. So
//! the null reranker is the tier-1 answer: it has no tier to offer and it
//! refuses to score anything. It is the default build's honest state —
//! the same state the null embedder is in.

use rgy_core::traits::{Candidate, EmbedError, RerankTier, Reranker};

/// The reranker that always declines.
#[derive(Debug, Clone, Copy, Default)]
pub struct NullReranker;

impl Reranker for NullReranker {
    fn tier(&self) -> RerankTier {
        RerankTier::None
    }

    fn score_pairs(
        &self,
        _query: &[u8],
        _pairs: &[Candidate],
        _out: &mut [f32],
    ) -> Result<(), EmbedError> {
        Err(EmbedError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The null reranker has no tier and refuses to score.
    #[test]
    fn the_null_reranker_refuses() {
        let reranker = NullReranker;
        assert_eq!(reranker.tier(), RerankTier::None);
        let pairs = [Candidate {
            chunk_id: 1u64,
            score_q16: 0,
            text_offset: 0,
            text_len: 0,
        }];
        let mut out = [0f32; 1];
        let err = reranker
            .score_pairs(b"query", &pairs, &mut out)
            .unwrap_err();
        assert_eq!(err, EmbedError::Unsupported);
        assert_eq!(out, [0f32; 1]);
    }
}
