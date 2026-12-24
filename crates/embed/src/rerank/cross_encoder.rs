// SPDX-License-Identifier: AGPL-3.0-only

//! The cross-encoder reranker: tier 2.
//!
//! The cross-encoder reads a (query, passage) pair and says how well the
//! passage answers the query. It is the largest single quality win in the
//! design and the easiest way to blow the 200 ms p95 target, so the crate
//! owns the part that bounds it: **how many** of the top candidates are
//! reranked, given what the budget can pay for.
//!
//! The budget is spent on a prefix. The candidates arrive ranked, and
//! reranking the tenth while skipping the ninth would reorder the result
//! set — so the plan is a prefix, and the caller says in `--explain` that
//! it reranked fewer candidates than it wanted.

use alloc::vec::Vec;
use rgy_par::sync::Mutex;

use rgy_core::traits::{Candidate, EmbedError, RerankTier, Reranker};

use crate::model::Card;
use crate::onnx::{OnnxBackend, PassageSource};
use crate::rerank::budget::{CostModel, DEFAULT_BUDGET_US, plan_rerank_budget};
use crate::rerank::tier::RERANK_K_DEFAULT;

/// The cross-encoder reranker.
#[derive(Debug)]
pub struct CrossEncoderReranker<B, S> {
    /// The runtime. Behind a mutex because the core's `Reranker` trait
    /// hands out `&self` and a session is not shareable.
    backend: Mutex<B>,
    /// Where the candidates' text comes from.
    source: S,
    /// The model: its identity, its dimension, its pinned digest.
    card: Card,
    /// The cost model used to estimate what a pair costs.
    cost: CostModel,
    /// The sub-budget, in microseconds.
    budget_us: u64,
    /// The largest number of candidates to rerank, whatever the budget.
    max_pairs: usize,
}

impl<B: OnnxBackend, S: PassageSource> CrossEncoderReranker<B, S> {
    /// A reranker with the design's defaults: the 80 ms sub-budget and
    /// `K = 50`.
    pub fn new(backend: B, source: S, card: Card) -> Self {
        Self {
            backend: Mutex::new(backend),
            source,
            card,
            cost: CostModel::DEFAULT,
            budget_us: DEFAULT_BUDGET_US,
            max_pairs: usize::from(RERANK_K_DEFAULT),
        }
    }

    /// A reranker with an explicit budget and an explicit `K`.
    pub fn with_budget(
        backend: B,
        source: S,
        card: Card,
        budget_us: u64,
        max_pairs: usize,
    ) -> Self {
        Self {
            backend: Mutex::new(backend),
            source,
            card,
            cost: CostModel::DEFAULT,
            budget_us,
            max_pairs,
        }
    }

    /// The card of the model this reranker runs.
    pub fn card(&self) -> &Card {
        &self.card
    }

    /// How many of the candidates would be reranked, given the budget.
    ///
    /// The answer is what [`Reranker::score_pairs`] will do, computed
    /// without scoring anything: the caller can put it in `--explain`.
    pub fn planned(&self, query: &[u8], pairs: &[Candidate]) -> usize {
        let Ok(mut guard) = self.backend.lock() else {
            return 0;
        };
        let backend: &mut B = &mut guard;
        let source = &self.source;
        let query_tokens = backend.token_count(query);
        let costs: Vec<u32> = pairs
            .iter()
            .map(|candidate| {
                let passage_tokens = source
                    .passage(candidate)
                    .map(|text| backend.token_count(text))
                    .unwrap_or(0);
                self.cost.pair_cost(query_tokens, passage_tokens)
            })
            .collect();
        plan_rerank_budget(&costs, self.budget_us).min(self.max_pairs)
    }
    /// Score explicit `(query, passage)` slices, enforcing token budget and `max_pairs`.
    pub fn score_passages(
        &self,
        query: &[u8],
        passages: &[&[u8]],
        out: &mut [f32],
    ) -> Result<(), EmbedError> {
        if out.len() < passages.len() {
            return Err(EmbedError::OutputTooSmall);
        }
        if passages.is_empty() {
            return Ok(());
        }
        let capped = passages.len().min(self.max_pairs);
        let texts = &passages[..capped];

        let mut guard = self.backend.lock().map_err(|_| EmbedError::Backend)?;
        let backend: &mut B = &mut guard;
        if let Some(encoded) = backend.tokenize_pairs(query, texts) {
            let costs: Vec<u32> = encoded
                .iter()
                .map(|enc| self.cost.pair_cost(0, enc.ids.len()))
                .collect();
            let planned = plan_rerank_budget(&costs, self.budget_us).min(texts.len());
            if planned == 0 {
                return Ok(());
            }
            backend.score_tokenized(&encoded[..planned], &mut out[..planned])?;
            return Ok(());
        }
        let query_tokens = backend.token_count(query);
        let costs: Vec<u32> = texts
            .iter()
            .map(|text| self.cost.pair_cost(query_tokens, backend.token_count(text)))
            .collect();
        let planned = plan_rerank_budget(&costs, self.budget_us).min(texts.len());
        if planned == 0 {
            return Ok(());
        }
        backend.score(query, &texts[..planned], &mut out[..planned])?;
        Ok(())
    }
}

impl<B: OnnxBackend, S: PassageSource> Reranker for CrossEncoderReranker<B, S> {
    fn tier(&self) -> RerankTier {
        RerankTier::CrossEncoder
    }

    fn score_pairs(
        &self,
        query: &[u8],
        pairs: &[Candidate],
        out: &mut [f32],
    ) -> Result<(), EmbedError> {
        if out.len() < pairs.len() {
            return Err(EmbedError::OutputTooSmall);
        }
        if pairs.is_empty() {
            return Ok(());
        }

        let source = &self.source;
        let capped = pairs.len().min(self.max_pairs);
        let mut texts: Vec<&[u8]> = Vec::with_capacity(capped);
        for candidate in &pairs[..capped] {
            match source.passage(candidate) {
                Some(text) => texts.push(text),
                None => break,
            }
        }
        if texts.is_empty() {
            return Ok(());
        }
        self.score_passages(query, &texts, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onnx::OnnxStatus;
    use alloc::string::ToString;
    use alloc::vec::Vec;

    /// A backend that scores every pair with the length of its passage.
    #[derive(Debug, Default)]
    struct FakeBackend {
        scored: Vec<usize>,
    }

    impl OnnxBackend for FakeBackend {
        fn dim(&self) -> u16 {
            4
        }

        fn token_count(&self, text: &[u8]) -> usize {
            text.len().div_ceil(8)
        }

        fn embed(&mut self, _texts: &[&[u8]], _out: &mut [f32]) -> Result<(), OnnxStatus> {
            Ok(())
        }

        fn score(
            &mut self,
            _query: &[u8],
            passages: &[&[u8]],
            out: &mut [f32],
        ) -> Result<(), OnnxStatus> {
            self.scored.push(passages.len());
            for (index, passage) in passages.iter().enumerate() {
                out[index] = passage.len() as f32;
            }
            Ok(())
        }
    }

    /// A source over one buffer of text.
    struct BufferSource {
        text: Vec<u8>,
    }

    impl PassageSource for BufferSource {
        fn passage(&self, candidate: &Candidate) -> Option<&[u8]> {
            let start = candidate.text_offset as usize;
            let end = start + candidate.text_len as usize;
            self.text.get(start..end)
        }
    }

    /// A candidate pointing into the buffer.
    fn candidate(offset: u64, len: u32) -> Candidate {
        Candidate {
            chunk_id: 1,
            score_q16: 0,
            text_offset: offset,
            text_len: len,
        }
    }

    /// A card for the fake model.
    fn card() -> Card {
        Card {
            id: "cross-encoder/ms-marco-MiniLM-L-6-v2".to_string(),
            dim: 4,
            sha256: rgy_core::sha256::sha256_hex(b"model"),
            licenses: alloc::vec!["apache-2.0".to_string()],
            tokenizer_version: 1,
            quantisation: crate::model::Quantisation::Int8,
            byte_size: 5,
            max_tokens: 512,
        }
    }

    /// A buffer with three passages of different lengths.
    fn source() -> BufferSource {
        BufferSource {
            text: b"aaaabbbbcccccccc".to_vec(),
        }
    }

    /// The reranker has the cross-encoder tier.
    #[test]
    fn the_reranker_has_the_cross_encoder_tier() {
        let reranker = CrossEncoderReranker::new(FakeBackend::default(), source(), card());
        assert_eq!(reranker.tier(), RerankTier::CrossEncoder);
    }

    /// Inside the budget, every candidate is reranked.
    #[test]
    fn a_generous_budget_reranks_everything() {
        let reranker = CrossEncoderReranker::with_budget(
            FakeBackend::default(),
            source(),
            card(),
            1_000_000,
            50,
        );
        let pairs = [candidate(0, 4), candidate(4, 4), candidate(8, 8)];
        let mut out = [0f32; 3];
        reranker.score_pairs(b"query", &pairs, &mut out).unwrap();
        assert_eq!(out, [4.0, 4.0, 8.0]);
    }

    /// A tight budget reranks a prefix and leaves the rest alone.
    #[test]
    fn a_tight_budget_reranks_a_prefix() {
        let reranker =
            CrossEncoderReranker::with_budget(FakeBackend::default(), source(), card(), 1, 50);
        let pairs = [candidate(0, 4), candidate(4, 4), candidate(8, 8)];
        let mut out = [9.0f32; 3];
        reranker.score_pairs(b"query", &pairs, &mut out).unwrap();
        // The first pair costs more than the whole budget, so nothing was
        // reranked and the caller's buffer is untouched.
        assert_eq!(out, [9.0, 9.0, 9.0]);
    }

    /// The plan says how many would be reranked, without reranking them.
    #[test]
    fn the_plan_is_reported_without_scoring() {
        let reranker =
            CrossEncoderReranker::with_budget(FakeBackend::default(), source(), card(), 1, 50);
        let pairs = [candidate(0, 4), candidate(4, 4), candidate(8, 8)];
        assert_eq!(reranker.planned(b"query", &pairs), 0);
        let reranker =
            CrossEncoderReranker::with_budget(FakeBackend::default(), source(), card(), 100_000, 2);
        assert_eq!(reranker.planned(b"query", &pairs), 2);
    }

    /// A buffer that is too small is refused.
    #[test]
    fn a_short_buffer_is_refused() {
        let reranker = CrossEncoderReranker::new(FakeBackend::default(), source(), card());
        let pairs = [candidate(0, 4)];
        let mut out = [0f32; 0];
        let err = reranker
            .score_pairs(b"query", &pairs, &mut out)
            .unwrap_err();
        assert_eq!(err, EmbedError::OutputTooSmall);
    }
}
