// SPDX-License-Identifier: AGPL-3.0-only

//! What a query returns.
//!
//! A hit is not a score: it is a score **and** the reasons for it. Every
//! hit carries the per-signal breakdown, so `--explain` can say why a
//! document was returned without re-running the query, and so a stale
//! semantic contribution can be removed from a hit without removing the
//! hit.

use alloc::vec::Vec;

use rgy_core::traits::{ChunkId, Coverage, DiagRow, FileId};

/// The per-signal scores of one hit.
///
/// Every score is in Q16.16, so the whole struct is integer arithmetic and
/// two hosts produce the same bytes. A signal that did not run is zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SignalScores {
    /// The exact arm: a literal match, normalised to 65536 for a hit.
    pub exact_q16: i64,
    /// The BM25 arm.
    pub lexical_q16: i64,
    /// The dense arm.
    pub dense_q16: i64,
    /// The fused rank score.
    pub rrf_q16: i64,
    /// The reranker's score, if one ran.
    pub rerank_q16: i64,
    /// Language preference boost applied in Q16.16, if a language order was given.
    pub lang_boost_q16: i64,
}

impl SignalScores {
    /// Whether any signal contributed.
    pub fn any(&self) -> bool {
        self.exact_q16 != 0
            || self.lexical_q16 != 0
            || self.dense_q16 != 0
            || self.rrf_q16 != 0
            || self.rerank_q16 != 0
            || self.lang_boost_q16 != 0
    }
}

/// One result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The chunk this hit is.
    pub chunk_id: ChunkId,
    /// The file the chunk belongs to.
    pub file_id: FileId,
    /// The chunk's position in its file.
    pub ordinal: u32,
    /// The source byte range the chunk covers.
    pub start_byte: u64,
    pub end_byte: u64,
    /// The final score, in Q16.16.
    pub score_q16: i64,
    /// Why the hit was returned.
    pub scores: SignalScores,
    /// The hit's semantic contribution is stale and was excluded.
    ///
    /// The hit is still returned: the lexical arm that found it is fresh.
    pub stale: bool,
    /// Detected language of this chunk.
    pub lang: rgy_core::lang::LangId,
    /// The terms that matched, as the matcher saw them.
    pub matched_terms: Vec<u8>,
}

impl Hit {
    /// The final score as a plain fraction, for display.
    pub fn score(&self) -> f64 {
        self.score_q16 as f64 / 65536.0
    }
}

/// Everything one query produced.
#[derive(Debug, Clone, Default)]
pub struct ResultSet {
    /// The hits, best first.
    pub hits: Vec<Hit>,
    /// How many candidates the arms produced in total.
    pub candidates: u64,
    /// The stage timings and counters.
    pub diagnostics: Vec<DiagRow>,
    /// The index state the query ran against.
    pub coverage: Coverage,
    /// The plan's digest, so a caller can prove which plan ran.
    pub plan_digest: u64,
}

impl ResultSet {
    /// Whether the query found nothing.
    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    /// How many hits there are.
    pub fn len(&self) -> usize {
        self.hits.len()
    }
}

/// Why a query could not be answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryError {
    /// The index is not there, or is not the version this build reads.
    NoIndex,
    /// The semantic index is stale and the query asked for it alone.
    SemanticStale,
    /// A retriever failed.
    RetrieverFailed,
    /// The plan was not usable.
    BadPlan,
}

impl core::fmt::Display for QueryError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            Self::NoIndex => "no index; run rgy sync",
            Self::SemanticStale => "the semantic index is stale",
            Self::RetrieverFailed => "a retriever failed",
            Self::BadPlan => "the plan is not usable",
        };
        f.write_str(s)
    }
}
