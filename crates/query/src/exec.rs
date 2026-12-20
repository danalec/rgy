// SPDX-License-Identifier: Apache-2.0

//! Running a plan.
//!
//! The executor is deliberately **injected**: the concrete retrievers are
//! passed in as trait objects, so the query graph never reaches a platform
//! crate and the whole executor stays `no_std`. That is also what makes the
//! execution testable without an index on disk.
//!
//! The order of work is fixed, and it is the order the design's §8 gives:
//!
//! ```text
//! exact -> lexical -> dense -> RRF -> calibrate -> rerank -> group
//! ```
//!
//! Two gates sit in that order for a reason. The **coverage gate** comes
//! before the dense arm, so a stale semantic index can never contribute a
//! neighbour to a fresh query. The **grouping** comes last, so the per-file
//! cap applies to the final order rather than to an intermediate one.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use rgy_core::query::{Plan, RetrievalMode};
use rgy_core::rrf::{DEFAULT_K, fuse_weighted};
use rgy_core::traits::{
    AnnHit, Candidate, ChunkId, Coverage, DiagRow, RerankTier, Reranker, StageId,
};

use crate::result::{Hit, QueryError, ResultSet, SignalScores};
/// One candidate from an arm: an id and a score.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scored {
    pub chunk_id: ChunkId,
    pub score_q16: i64,
}

/// The exact arm: literal matches.
pub trait ExactRetriever {
    /// The candidates, best first.
    fn search(&self, limit: u16) -> Result<Vec<Scored>, QueryError>;
}

/// The lexical arm: BM25.
pub trait LexicalRetriever {
    fn search(&self, limit: u16) -> Result<Vec<Scored>, QueryError>;
}

/// The dense arm: the ANN index.
pub trait DenseRetriever {
    fn search(&self, limit: u16) -> Result<Vec<Scored>, QueryError>;
    /// The score of one candidate, for the reranker's shortlist.
    fn score_of(&self, chunk_id: ChunkId) -> i64;
}

/// What the retrievers need to answer.
pub trait SegmentSource {
    /// The source byte range a chunk covers.
    fn span_of(&self, chunk_id: ChunkId) -> Option<(u64, u64)>;
    /// The file a chunk belongs to.
    fn file_of(&self, chunk_id: ChunkId) -> u64;
    /// The chunk's position in its file.
    fn ordinal_of(&self, chunk_id: ChunkId) -> u32;
    /// The terms that matched, for the explanation.
    fn matched_terms(&self, chunk_id: ChunkId) -> Vec<u8>;
    /// Where the chunk's TEXT lives, as an offset and a length.
    ///
    /// The reranker needs the passage's own words, not its file's byte
    /// range: the two are different spans of different things, and a
    /// reranker that read the file's bytes would judge the file rather
    /// than the passage.
    ///
    /// The default is `None`, because a source that does not hold the
    /// text has nothing to point at — and a reranker with no text
    /// declines rather than inventing one.
    fn text_span_of(&self, _chunk_id: ChunkId) -> Option<(u64, u32)> {
        None
    }
    /// Detected language of the chunk, if recorded.
    fn lang_of(&self, _chunk_id: ChunkId) -> rgy_core::lang::LangId {
        rgy_core::lang::LangId::Unknown
    }
    /// Confidence of the chunk's detected language in Q0.8 (`0..=255`).
    fn lang_conf_of(&self, _chunk_id: ChunkId) -> u8 {
        0
    }
    /// Language flags recorded for the chunk (`LANG_FLAG_MIXED`, etc.).
    fn lang_flags_of(&self, _chunk_id: ChunkId) -> u8 {
        0
    }
}

/// The retrievers, injected.
pub struct Retrievers<'a> {
    pub exact: Option<&'a dyn ExactRetriever>,
    pub lexical: Option<&'a dyn LexicalRetriever>,
    pub dense: Option<&'a dyn DenseRetriever>,
    pub reranker: Option<&'a dyn Reranker>,
    pub segments: &'a dyn SegmentSource,
}

impl<'a> Retrievers<'a> {
    /// A set with only the lexical arm.
    pub fn lexical_only(
        segments: &'a dyn SegmentSource,
        lexical: &'a dyn LexicalRetriever,
    ) -> Self {
        Self {
            exact: None,
            lexical: Some(lexical),
            dense: None,
            reranker: None,
            segments,
        }
    }
}

/// What the executor knows about the index it is running against.
#[derive(Debug, Clone, Copy)]
pub struct ExecContext {
    pub coverage: Coverage,
    /// The plan's digest.
    pub plan_digest: u64,
    /// Ordered language preference for this query (empty = no language boost).
    pub lang_order: [rgy_core::lang::LangId; 8],
    /// How many entries in `lang_order` are active (`0..=8`).
    pub lang_order_len: u8,
    /// Whether to strictly filter out known chunks outside `lang_order`.
    pub strict_lang: bool,
    /// When `true` and no reranker ran with >= 2 active arms, use calibrated Relative Score Fusion.
    pub use_relative_fusion: bool,
    /// When `true` and no heavy cross-encoder ran, refine results with Stage-2
    /// lightweight multilingual Learning-to-Rank (`rgy_core::ltr::MULTILINGUAL_V1`).
    pub use_ltr_rerank: bool,
    /// Explicit query language override for Stage-2 LTR (`Unknown` auto-detects from query).
    pub query_lang: rgy_core::lang::LangId,
}

impl ExecContext {
    /// Context with no language preference.
    pub fn new(coverage: Coverage, plan_digest: u64) -> Self {
        Self {
            coverage,
            plan_digest,
            lang_order: [rgy_core::lang::LangId::Unknown; 8],
            lang_order_len: 0,
            strict_lang: false,
            use_relative_fusion: false,
            use_ltr_rerank: false,
            query_lang: rgy_core::lang::LangId::Unknown,
        }
    }

    /// Enable or disable Stage-2 lightweight multilingual Learning-to-Rank.
    pub fn with_ltr_rerank(mut self, enabled: bool) -> Self {
        self.use_ltr_rerank = enabled;
        self
    }

    /// Set detected or caller-supplied query language for Stage-2 LTR.
    pub fn with_query_lang(mut self, lang: rgy_core::lang::LangId) -> Self {
        self.query_lang = lang;
        self
    }

    /// Enable or disable calibrated Relative Score Fusion for un-reranked hybrid results.
    pub fn with_relative_fusion(mut self, enabled: bool) -> Self {
        self.use_relative_fusion = enabled;
        self
    }

    /// Attach an ordered language preference list (up to 8 entries).
    pub fn with_lang_order(mut self, order: &[rgy_core::lang::LangId], strict: bool) -> Self {
        let count = order.len().min(8);
        self.lang_order = [rgy_core::lang::LangId::Unknown; 8];
        self.lang_order[..count].copy_from_slice(&order[..count]);
        self.lang_order_len = count as u8;
        self.strict_lang = strict;
        self
    }
}

/// The per-signal weight, in Q0.8.
pub const WEIGHT_EXACT: i64 = 256;
pub const WEIGHT_LEXICAL: i64 = 256;
pub const WEIGHT_DENSE: i64 = 256;

/// Which arm a candidate came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arm {
    Exact,
    Lexical,
    Dense,
}

/// Run a plan and return the ranked hits.
pub fn execute(
    plan: &Plan,
    ctx: &ExecContext,
    r: &Retrievers<'_>,
    query: &[u8],
) -> Result<ResultSet, QueryError> {
    let mut out = ResultSet {
        coverage: ctx.coverage,
        plan_digest: ctx.plan_digest,
        ..Default::default()
    };

    // The arms, in the order the design gives them: `(hits, arm, weight)`.
    //
    // The arm is NAMED, not inferred from its weight: the lexical and the
    // exact arms can carry the same weight, and a score filed under the
    // wrong signal is an explanation that lies.
    let mut arms: Vec<(Vec<Scored>, Arm, i64)> = Vec::new();

    if plan.exact_cap > 0 {
        let Some(exact) = r.exact else {
            return Err(QueryError::BadPlan);
        };
        let hits = exact.search(plan.exact_cap)?;
        out.candidates += hits.len() as u64;
        out.diagnostics.push(DiagRow {
            stage: StageId::Exact,
            ns: 0,
            candidates: hits.len() as u32,
            code: 0,
        });
        arms.push((hits, Arm::Exact, i64::from(plan.weights_q8[2])));
    }

    if plan.bm25_k > 0 {
        let Some(lexical) = r.lexical else {
            return Err(QueryError::BadPlan);
        };
        let hits = lexical.search(plan.bm25_k)?;

        out.candidates += hits.len() as u64;
        out.diagnostics.push(DiagRow {
            stage: StageId::Lexical,
            ns: 0,
            candidates: hits.len() as u32,
            code: 0,
        });
        arms.push((hits, Arm::Lexical, i64::from(plan.weights_q8[0])));
    }

    if plan.dense_k > 0 {
        // The coverage gate. A stale semantic index contributes nothing: the
        // plan already downgraded when it could, and this catches the case
        // where the index went stale between the plan and the query.
        if !ctx.coverage.semantic_fresh() {
            return Err(QueryError::SemanticStale);
        }
        let Some(dense) = r.dense else {
            return Err(QueryError::BadPlan);
        };
        let hits = dense.search(plan.dense_k)?;

        out.candidates += hits.len() as u64;
        out.diagnostics.push(DiagRow {
            stage: StageId::Dense,
            ns: 0,
            candidates: hits.len() as u32,
            code: 0,
        });
        arms.push((hits, Arm::Dense, i64::from(plan.weights_q8[1])));
    }

    if arms.is_empty() {
        return Err(QueryError::BadPlan);
    }

    // Reciprocal rank fusion over the arms.
    let lists: Vec<Vec<u64>> = arms.iter().map(|(v, _, _)| ids(v)).collect();
    let weights: Vec<(&[u64], i64)> = lists
        .iter()
        .map(|l| l.as_slice())
        .zip(arms.iter().map(|(_, _, w)| *w))
        .collect();
    let fused = fuse_weighted(&weights, u32::from(plan.rrf_k.max(1)));

    // Build the hits, remembering which arm contributed what in O(M log M).
    let mut hit_idx: BTreeMap<u64, usize> = BTreeMap::new();
    let mut hits: Vec<Hit> = Vec::with_capacity(fused.len());
    for (idx, (chunk_id, rrf_q16)) in fused.into_iter().enumerate() {
        hit_idx.insert(chunk_id, idx);
        let (start_byte, end_byte) = r.segments.span_of(chunk_id).unwrap_or((0, 0));
        hits.push(Hit {
            chunk_id,
            file_id: r.segments.file_of(chunk_id),
            ordinal: r.segments.ordinal_of(chunk_id),
            start_byte,
            end_byte,
            score_q16: rrf_q16,
            scores: SignalScores {
                rrf_q16,
                ..Default::default()
            },
            stale: false,
            lang: r.segments.lang_of(chunk_id),
            matched_terms: r.segments.matched_terms(chunk_id),
        });
    }
    for (arm, kind, weight) in &arms {
        for (pos, s) in arm.iter().enumerate() {
            let Some(&idx) = hit_idx.get(&s.chunk_id) else {
                continue;
            };
            let rank = pos as u64 + 1;
            let denom =
                (rgy_core::rrf::WEIGHT_SCALE * (i64::from(plan.rrf_k) + rank as i64)).max(1);
            let contrib = rgy_core::rrf::RRF_SCALE * weight / denom;
            match kind {
                Arm::Exact => hits[idx].scores.exact_q16 = contrib,
                Arm::Lexical => hits[idx].scores.lexical_q16 = contrib,
                Arm::Dense => hits[idx].scores.dense_q16 = contrib,
            }
        }
    }
    out.diagnostics.push(DiagRow {
        stage: StageId::Rrf,
        ns: 0,
        candidates: hits.len() as u32,
        code: 0,
    });

    // The arms' contributions are the record of WHAT each arm
    // contributed, and they are not rescaled: a reader who asks why a
    // candidate scored what it scored wants the contribution the arm
    // made, not a number normalized over the other candidates.
    //
    // The formula needs them on a common scale, and that scale is
    // computed where the formula is: the largest contribution the arm
    // made.
    let exact_raw: Vec<i64> = hits.iter().map(|h| h.scores.exact_q16).collect();
    let exact_cal = rgy_core::calib::calibrate(&exact_raw);
    let lexical_raw: Vec<i64> = hits.iter().map(|h| h.scores.lexical_q16).collect();
    let lexical_cal = rgy_core::calib::calibrate(&lexical_raw);
    let dense_raw: Vec<i64> = hits.iter().map(|h| h.scores.dense_q16).collect();
    let dense_cal = rgy_core::calib::calibrate(&dense_raw);

    // The reranker, if one ran.
    let mut judged_count = 0usize;
    if let Some(reranker) = r.reranker
        && reranker.tier() != RerankTier::None
        && plan.rerank_top > 0
    {
        let judged = rerank(
            &mut hits,
            reranker,
            plan.rerank_top as usize,
            query,
            r.segments,
        );
        judged_count = judged;
        out.diagnostics.push(DiagRow {
            stage: StageId::Rerank,
            ns: 0,
            candidates: hits.len() as u32,
            code: 0,
        });
    }

    // The final score is the DESIGN's formula:
    //
    //     final = 0.85·(0.30·cal_lex + 0.40·cal_dense + 0.30·ce)
    //             + 0.15·rrf_norm
    //
    // The reranker's score is a WEIGHTED PART of the final score and not
    // a replacement for it: the cross-encoder is a better judge of the
    // shortlist, but it did not judge the whole list, and a score that
    // throws away the other arms would throw away the evidence with it.
    // The RRF term is the deterministic tie-breaker: two arms can
    // produce near-identical calibrated scores, and a rank-based term
    // breaks the tie without a floating-point comparison.
    //
    // The weights are Q0.8 and the arithmetic is integer: 0.30 is 77,
    // 0.40 is 102, 0.30 is 77, 0.85 is 218 and 0.15 is 38.
    const W_LEXICAL: i64 = 77;
    /// The lexical weight when the cross-encoder did not judge: 0.30 of
    /// 0.70 is 0.4286, and 0.4286 in Q0.8 is 110.
    const W_LEXICAL_ONLY: i64 = 110;
    /// The dense weight when the cross-encoder did not judge: 0.40 of
    /// 0.70 is 0.5714, and 0.5714 in Q0.8 is 146.
    const W_DENSE_ONLY: i64 = 146;
    const W_DENSE: i64 = 102;
    const W_CROSS_ENCODER: i64 = 77;
    const W_INNER: i64 = 218;
    const W_RRF: i64 = 38;
    let order_len = usize::from(ctx.lang_order_len).min(ctx.lang_order.len());
    let active_order = &ctx.lang_order[..order_len];
    let mut ltr_rerank_ran = false;
    {
        let rrf: Vec<i64> = hits.iter().map(|h| h.score_q16).collect();
        let rrf_norm = rgy_core::calib::calibrate(&rrf);
        if judged_count == 0 && ctx.use_ltr_rerank && !hits.is_empty() {
            let query_lang = if ctx.query_lang != rgy_core::lang::LangId::Unknown {
                ctx.query_lang
            } else {
                rgy_core::lang::detect_query(query).lang
            };
            let active_arms = arms.len() as u8;
            for (index, h) in hits.iter_mut().enumerate() {
                let hit_arms = u8::from(h.scores.exact_q16 > 0)
                    + u8::from(h.scores.lexical_q16 > 0)
                    + u8::from(h.scores.dense_q16 > 0);
                let conf_q8 = r.segments.lang_conf_of(h.chunk_id);
                let flags = r.segments.lang_flags_of(h.chunk_id);
                let base_feat = rgy_core::ltr::extract_features(&rgy_core::ltr::LtrInput {
                    exact_cal_q16: exact_cal[index],
                    lexical_cal_q16: lexical_cal[index],
                    dense_cal_q16: dense_cal[index],
                    rrf_cal_q16: rrf_norm[index],
                    hit_arms,
                    active_arms,
                    doc_lang: h.lang,
                    query_lang,
                    lang_order: &[],
                    doc_lang_conf_q8: conf_q8,
                    doc_lang_flags: flags,
                    ordinal: h.ordinal,
                    stale: h.stale,
                });
                let pref_feat = if active_order.is_empty() {
                    base_feat
                } else {
                    rgy_core::ltr::extract_features(&rgy_core::ltr::LtrInput {
                        exact_cal_q16: exact_cal[index],
                        lexical_cal_q16: lexical_cal[index],
                        dense_cal_q16: dense_cal[index],
                        rrf_cal_q16: rrf_norm[index],
                        hit_arms,
                        active_arms,
                        doc_lang: h.lang,
                        query_lang,
                        lang_order: active_order,
                        doc_lang_conf_q8: conf_q8,
                        doc_lang_flags: flags,
                        ordinal: h.ordinal,
                        stale: h.stale,
                    })
                };
                let base_score = rgy_core::ltr::MULTILINGUAL_V1.score_q16(&base_feat);
                let pref_score = rgy_core::ltr::MULTILINGUAL_V1.score_q16(&pref_feat);
                h.scores.rerank_q16 = pref_score;
                h.scores.lang_boost_q16 = pref_score - base_score;
                h.score_q16 = pref_score;
            }
            ltr_rerank_ran = true;
            out.diagnostics.push(DiagRow {
                stage: StageId::Rerank,
                ns: 0,
                candidates: hits.len() as u32,
                code: 1,
            });
        } else if judged_count == 0 {
            if ctx.use_relative_fusion && arms.len() >= 2 {
                let empty: &[(u64, i64)] = &[];
                let lex_pairs: Vec<(u64, i64)> = arms
                    .iter()
                    .find(|(_, k, _)| *k == Arm::Lexical)
                    .map(|(v, _, _)| v.iter().map(|s| (s.chunk_id, s.score_q16)).collect())
                    .unwrap_or_default();
                let dense_pairs: Vec<(u64, i64)> = arms
                    .iter()
                    .find(|(_, k, _)| *k == Arm::Dense)
                    .map(|(v, _, _)| v.iter().map(|s| (s.chunk_id, s.score_q16)).collect())
                    .unwrap_or_default();
                let exact_pairs: Vec<(u64, i64)> = arms
                    .iter()
                    .find(|(_, k, _)| *k == Arm::Exact)
                    .map(|(v, _, _)| v.iter().map(|s| (s.chunk_id, s.score_q16)).collect())
                    .unwrap_or_default();
                let rel = rgy_core::calib::fuse_relative_scores(
                    if lex_pairs.is_empty() {
                        empty
                    } else {
                        &lex_pairs
                    },
                    if dense_pairs.is_empty() {
                        empty
                    } else {
                        &dense_pairs
                    },
                    if exact_pairs.is_empty() {
                        empty
                    } else {
                        &exact_pairs
                    },
                    plan.weights_q8,
                    u32::from(plan.rrf_k.max(1)),
                );
                let rel_map: BTreeMap<u64, i64> = rel.iter().copied().collect();
                for h in hits.iter_mut() {
                    if let Some(&score) = rel_map.get(&h.chunk_id) {
                        h.score_q16 = score;
                    }
                }
            } else {
                // No tier ran, so the fused rank fusion IS the final score.
                // The design's formula is introduced as the formula WITH
                // rerank, and the measurement agrees: on the corpus the
                // harness has, the plain fusion scores higher than the
                // weighted sum of the arms.
                for (h, r) in hits.iter_mut().zip(rrf_norm.iter()) {
                    h.score_q16 = *r;
                }
            }
        } else {
            for (index, (h, r)) in hits.iter_mut().zip(rrf_norm.iter()).enumerate() {
                // The cross-encoder's term is only there for the candidates
                // it JUDGED. A candidate it did not judge has no opinion, and
                // the weights are normalized over the arms that ran for it --
                // the house's rule, and the difference between a tier that
                // refines the shortlist and a tier that punishes everything
                // outside it.
                let inner = if index < judged_count {
                    // The arms' terms are CALIBRATED: the design's
                    // `cal_lex` and `cal_dense`. The calibration is the
                    // formula's own -- the contributions the executor
                    // records are left as they are, because a reader who
                    // asks what an arm contributed wants the
                    // contribution, not a number normalized over the
                    // others.
                    // Include calibrated exact match signal when the exact arm contributed.
                    let inner_base = (W_LEXICAL * lexical_cal[index]
                        + W_DENSE * dense_cal[index]
                        + W_CROSS_ENCODER * h.scores.rerank_q16)
                        / 256;
                    inner_base + exact_cal[index] / 4
                } else {
                    // The lexical and the dense weights, renormalized over
                    // themselves: 0.30 and 0.40 of 0.70 are 0.4286 and
                    // 0.5714, which in Q0.8 are 110 and 146.
                    let inner_base = (W_LEXICAL_ONLY * lexical_cal[index]
                        + W_DENSE_ONLY * dense_cal[index])
                        / 256;
                    inner_base + exact_cal[index] / 4
                };
                h.score_q16 = (W_INNER * inner + W_RRF * r) / 256;
            }
        }
    }
    // Apply ordered language preference boost (and optional strict filter).
    if order_len > 0 {
        if ctx.strict_lang {
            hits.retain(|h| {
                h.lang == rgy_core::lang::LangId::Unknown || active_order.contains(&h.lang)
            });
        }
        if !ltr_rerank_ran {
            for h in &mut hits {
                let boost_q8 = lang_position_boost_q8(h.lang, active_order);
                if boost_q8 > 0 {
                    let boost_q16 = (65_536 * boost_q8) / 256;
                    h.scores.lang_boost_q16 = boost_q16;
                    h.score_q16 += boost_q16;
                }
            }
        }
    }

    hits.sort_by(|a, b| {
        b.score_q16
            .cmp(&a.score_q16)
            .then_with(|| a.chunk_id.cmp(&b.chunk_id))
    });

    // Group by file: one file with forty matching chunks must not crowd out
    // the others. The cap is applied to the final order.
    hits = cap_per_file(hits, plan.per_file_cap as usize);
    out.diagnostics.push(DiagRow {
        stage: StageId::Dedup,
        ns: 0,
        candidates: hits.len() as u32,
        code: 0,
    });

    out.hits = hits;
    Ok(out)
}

/// The chunk ids of an arm, in rank order.
fn ids(arm: &[Scored]) -> Vec<u64> {
    arm.iter().map(|s| s.chunk_id).collect()
}

/// Calibrated integer boost in Q0.8 for a chunk matching a position in the
/// user's ordered language preference list.
fn lang_position_boost_q8(lang: rgy_core::lang::LangId, order: &[rgy_core::lang::LangId]) -> i64 {
    if !lang.is_natural() {
        return 0;
    }
    let Some(pos) = order.iter().position(|&l| l == lang) else {
        return 0;
    };
    match pos {
        0 => 115, // ~44.9%
        1 => 56,  // ~21.9%
        2 => 26,  // ~10.2%
        _ => 10,  // ~3.9%
    }
}
/// Rerank the head of the list.
fn rerank(
    hits: &mut [Hit],
    reranker: &dyn Reranker,
    top: usize,
    query: &[u8],
    segments: &dyn SegmentSource,
) -> usize {
    let n = top.min(hits.len());
    if n == 0 {
        return 0;
    }
    // The candidates carry where their TEXT is, so that the reranker can
    // read the passage rather than the file it came from.
    let candidates: Vec<Candidate> = hits[..n]
        .iter()
        .map(|h| {
            let (text_offset, text_len) = segments.text_span_of(h.chunk_id).unwrap_or((0, 0));
            Candidate {
                chunk_id: h.chunk_id,
                score_q16: h.score_q16,
                text_offset,
                text_len,
            }
        })
        .collect();
    let mut scores = vec![f32::NAN; n];
    if reranker
        .score_pairs(query, &candidates, &mut scores)
        .is_err()
    {
        return 0;
    }
    // How many the model actually judged: the budget may have stopped
    // short of the shortlist, and a candidate the model did not judge has
    // no cross-encoder's opinion at all (left at NaN sentinel).
    let judged = scores.iter().take_while(|s| !s.is_nan()).count().min(n);
    // The reranker's scores are LOGITS, and a logit is not a score the
    // pipeline can compare with a fused one: it is negative, it is
    // unbounded, and putting it in beside a fused score would send every
    // reranked candidate to the bottom of the list whatever the model
    // said about it.
    //
    // So the logits are CALIBRATED over the shortlist the model judged,
    // into the same Q16.16 range the fused score uses. The calibration is
    // over the shortlist and not over all the candidates, because the
    // shortlist is what the model judged: a candidate the model never saw
    // has no opinion, and stretching its absence into a number would be a
    // claim.
    let raw: Vec<i64> = scores[..judged]
        .iter()
        .map(|s| (f64::from(*s) * 65536.0) as i64)
        .collect();
    let calibrated = rgy_core::calib::calibrate(&raw);
    for (h, s) in hits[..judged].iter_mut().zip(calibrated.iter()) {
        // The reranker's score is a float; it is put into the integer
        // pipeline so that every score the caller sees is Q16.16.
        h.scores.rerank_q16 = *s;
    }
    judged
}

/// Keep at most `cap` hits per file.
fn cap_per_file(hits: Vec<Hit>, cap: usize) -> Vec<Hit> {
    if cap == 0 {
        return hits;
    }
    let mut seen: BTreeMap<u64, usize> = BTreeMap::new();
    let mut out = Vec::with_capacity(hits.len());
    for h in hits {
        let taken = seen.entry(h.file_id).or_insert(0);
        if *taken >= cap {
            continue;
        }
        *taken += 1;
        out.push(h);
    }
    out
}

/// The default RRF constant, re-exported for a caller that wants to show it.
pub const RRF_K: u32 = DEFAULT_K;

/// The mode a plan asked for, for display.
pub fn mode_of(plan: &Plan) -> RetrievalMode {
    plan.mode
}

/// The ANN hit type, re-exported for a dense retriever that wraps one.
pub type DenseHit = AnnHit;

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    struct FakeSegments {
        spans: Vec<(ChunkId, u64, u64)>,
    }

    impl SegmentSource for FakeSegments {
        fn span_of(&self, chunk_id: ChunkId) -> Option<(u64, u64)> {
            self.spans
                .iter()
                .find(|(c, _, _)| *c == chunk_id)
                .map(|(_, s, e)| (*s, *e))
        }
        fn file_of(&self, chunk_id: ChunkId) -> u64 {
            chunk_id / 100
        }
        fn ordinal_of(&self, chunk_id: ChunkId) -> u32 {
            (chunk_id % 100) as u32
        }
        fn matched_terms(&self, chunk_id: ChunkId) -> Vec<u8> {
            alloc::format!("term{chunk_id}").into_bytes()
        }
    }

    struct FakeArm {
        hits: Vec<Scored>,
    }

    impl ExactRetriever for FakeArm {
        fn search(&self, _limit: u16) -> Result<Vec<Scored>, QueryError> {
            Ok(self.hits.clone())
        }
    }

    impl LexicalRetriever for FakeArm {
        fn search(&self, _limit: u16) -> Result<Vec<Scored>, QueryError> {
            Ok(self.hits.clone())
        }
    }

    impl DenseRetriever for FakeArm {
        fn search(&self, _limit: u16) -> Result<Vec<Scored>, QueryError> {
            Ok(self.hits.clone())
        }
        fn score_of(&self, chunk_id: ChunkId) -> i64 {
            self.hits
                .iter()
                .find(|s| s.chunk_id == chunk_id)
                .map(|s| s.score_q16)
                .unwrap_or(0)
        }
    }

    fn segments() -> FakeSegments {
        FakeSegments {
            spans: vec![
                (1, 0, 10),
                (2, 10, 20),
                (3, 20, 30),
                (101, 30, 40),
                (102, 40, 50),
            ],
        }
    }

    fn plan(mode: RetrievalMode) -> Plan {
        match mode {
            RetrievalMode::Exact => Plan {
                class: rgy_core::query::QueryClass::Identifier,
                mode,
                exact_cap: 256,
                bm25_k: 0,
                dense_k: 0,
                rrf_k: 60,
                rerank_top: 0,
                per_file_cap: 3,
                weights_q8: [0, 0, 256],
                signals: 0,
                degraded: false,
                reason: "test",
            },
            RetrievalMode::Lexical => Plan {
                class: rgy_core::query::QueryClass::Keyword,
                mode,
                exact_cap: 0,
                bm25_k: 100,
                dense_k: 0,
                rrf_k: 60,
                rerank_top: 0,
                per_file_cap: 3,
                weights_q8: [256, 0, 0],
                signals: 0,
                degraded: false,
                reason: "test",
            },
            RetrievalMode::Semantic => Plan {
                class: rgy_core::query::QueryClass::Keyword,
                mode,
                exact_cap: 0,
                bm25_k: 0,
                dense_k: 100,
                rrf_k: 60,
                rerank_top: 20,
                per_file_cap: 3,
                weights_q8: [0, 256, 0],
                signals: 0,
                degraded: false,
                reason: "test",
            },
            _ => Plan {
                class: rgy_core::query::QueryClass::Keyword,
                mode,
                exact_cap: 256,
                bm25_k: 100,
                dense_k: 100,
                rrf_k: 60,
                rerank_top: 20,
                per_file_cap: 3,
                weights_q8: [102, 154, 64],
                signals: 0,
                degraded: false,
                reason: "test",
            },
        }
    }

    fn ctx(fresh: bool) -> ExecContext {
        ExecContext::new(
            Coverage {
                files_total: 10,
                files_indexed_exact: 10,
                files_indexed_lexical: 10,
                files_indexed_semantic: 10,
                stale_files: if fresh { 0 } else { 1 },
                last_generation: 1,
                extractor_version: 1,
                tokenizer_version: 1,
                index_version: 1,
            },
            0xabcd,
        )
    }

    #[test]
    fn the_exact_arm_alone_returns_its_hits() {
        let segs = segments();
        let arm = FakeArm {
            hits: vec![Scored {
                chunk_id: 1,
                score_q16: 100,
            }],
        };
        let r = Retrievers {
            exact: Some(&arm),
            lexical: None,
            dense: None,
            reranker: None,
            segments: &segs,
        };
        let set = execute(&plan(RetrievalMode::Exact), &ctx(true), &r, b"needle").unwrap();
        assert_eq!(set.hits.len(), 1);
        assert_eq!(set.hits[0].chunk_id, 1);
        assert_ne!(set.hits[0].scores.exact_q16, 0);
        assert_eq!(set.hits[0].start_byte, 0);
        assert_eq!(set.hits[0].end_byte, 10);
        assert_eq!(set.plan_digest, 0xabcd);
    }

    #[test]
    fn the_arms_are_fused_by_rank() {
        let segs = segments();
        let exact = FakeArm {
            hits: vec![Scored {
                chunk_id: 1,
                score_q16: 10,
            }],
        };
        let lexical = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 2,
                    score_q16: 20,
                },
                Scored {
                    chunk_id: 1,
                    score_q16: 5,
                },
            ],
        };
        let r = Retrievers {
            exact: Some(&exact),
            lexical: Some(&lexical),
            dense: None,
            reranker: None,
            segments: &segs,
        };
        // Both arms contribute, so both weights are real. The dense arm is
        // off here: this test is about the fusion, not the third arm.
        let mut p = plan(RetrievalMode::Hybrid);
        p.weights_q8 = [256, 0, 256];
        p.dense_k = 0;
        let set = execute(&p, &ctx(true), &r, b"needle").unwrap();
        assert_eq!(set.hits.len(), 2);
        // Chunk 1 is in both arms, so it fuses above chunk 2 which is in one.
        assert_eq!(set.hits[0].chunk_id, 1);
        assert_ne!(set.hits[0].scores.exact_q16, 0);
        assert_ne!(set.hits[0].scores.lexical_q16, 0);
        assert_eq!(set.hits[1].chunk_id, 2);
    }

    #[test]
    fn the_lexical_and_dense_arms_fuse_together() {
        // This is the product's DEFAULT mode: the two arms, fused. A chunk
        // both arms found outranks a chunk one arm found, because two
        // independent signals agreeing is worth more than one signal being
        // loud.
        let segs = segments();
        let lexical = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 2,
                    score_q16: 900,
                },
                Scored {
                    chunk_id: 1,
                    score_q16: 400,
                },
            ],
        };
        let dense = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 1,
                    score_q16: 700,
                },
                Scored {
                    chunk_id: 3,
                    score_q16: 300,
                },
            ],
        };
        let r = Retrievers {
            exact: None,
            lexical: Some(&lexical),
            dense: Some(&dense),
            reranker: None,
            segments: &segs,
        };
        let mut p = plan(RetrievalMode::Hybrid);
        p.exact_cap = 0;
        p.bm25_k = 100;
        p.dense_k = 100;
        p.weights_q8 = [102, 154, 0];
        let set = execute(&p, &ctx(true), &r, b"needle").unwrap();

        // All three chunks are in one arm or the other.
        assert_eq!(set.hits.len(), 3);
        // Chunk 1 is in BOTH arms, so it fuses to the top even though the
        // lexical arm scored chunk 2 higher.
        assert_eq!(set.hits[0].chunk_id, 1);
        assert_ne!(set.hits[0].scores.lexical_q16, 0);
        assert_ne!(set.hits[0].scores.dense_q16, 0);
        // And the breakdown says which arm said what.
        assert_eq!(set.hits[0].scores.exact_q16, 0);
    }

    #[test]
    fn a_chunk_only_one_arm_found_still_answers() {
        let segs = segments();
        let lexical = FakeArm {
            hits: vec![Scored {
                chunk_id: 2,
                score_q16: 900,
            }],
        };
        let dense = FakeArm {
            hits: vec![Scored {
                chunk_id: 3,
                score_q16: 300,
            }],
        };
        let r = Retrievers {
            exact: None,
            lexical: Some(&lexical),
            dense: Some(&dense),
            reranker: None,
            segments: &segs,
        };
        let mut p = plan(RetrievalMode::Hybrid);
        p.exact_cap = 0;
        p.weights_q8 = [102, 154, 0];
        let set = execute(&p, &ctx(true), &r, b"needle").unwrap();
        assert_eq!(set.hits.len(), 2);
        let ids: Vec<u64> = set.hits.iter().map(|h| h.chunk_id).collect();
        assert!(ids.contains(&2));
        assert!(ids.contains(&3));
    }

    #[test]
    fn a_stale_semantic_index_refuses_the_dense_arm() {
        let segs = segments();
        let dense = FakeArm {
            hits: vec![Scored {
                chunk_id: 3,
                score_q16: 30,
            }],
        };
        let r = Retrievers {
            exact: None,
            lexical: None,
            dense: Some(&dense),
            reranker: None,
            segments: &segs,
        };
        assert_eq!(
            execute(&plan(RetrievalMode::Semantic), &ctx(false), &r, b"needle").unwrap_err(),
            QueryError::SemanticStale
        );
    }

    #[test]
    fn one_file_cannot_crowd_out_the_others() {
        let segs = segments();
        let lexical = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 1,
                    score_q16: 100,
                },
                Scored {
                    chunk_id: 101,
                    score_q16: 90,
                },
                Scored {
                    chunk_id: 102,
                    score_q16: 80,
                },
                Scored {
                    chunk_id: 2,
                    score_q16: 70,
                },
            ],
        };
        let r = Retrievers::lexical_only(&segs, &lexical);
        let mut p = plan(RetrievalMode::Lexical);
        p.per_file_cap = 1;
        let set = execute(&p, &ctx(true), &r, b"needle").unwrap();
        // Chunks 1 and 101 are in the same file (file 0 and file 1): 1/100=0
        // and 101/100=1, so they are different files. 2 is file 0 with 1.
        let files: Vec<u64> = set.hits.iter().map(|h| h.file_id).collect();
        assert_eq!(files.iter().filter(|f| **f == 0).count(), 1);
    }

    #[test]
    fn cap_per_file_enforces_caps_greater_than_one() {
        let mut segs = segments();
        segs.spans.extend([(4, 50, 60), (5, 60, 70)]);
        let lexical = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 1,
                    score_q16: 100,
                },
                Scored {
                    chunk_id: 2,
                    score_q16: 90,
                },
                Scored {
                    chunk_id: 3,
                    score_q16: 80,
                },
                Scored {
                    chunk_id: 4,
                    score_q16: 70,
                },
                Scored {
                    chunk_id: 5,
                    score_q16: 60,
                },
                Scored {
                    chunk_id: 101,
                    score_q16: 50,
                },
            ],
        };
        let r = Retrievers::lexical_only(&segs, &lexical);
        let mut p = plan(RetrievalMode::Lexical);
        p.per_file_cap = 3;
        let set = execute(&p, &ctx(true), &r, b"needle").unwrap();
        let files: Vec<u64> = set.hits.iter().map(|h| h.file_id).collect();
        assert_eq!(files.iter().filter(|f| **f == 0).count(), 3);
        assert_eq!(files.iter().filter(|f| **f == 1).count(), 1);
    }

    #[test]
    fn a_plan_with_no_arm_is_refused() {
        let segs = segments();
        let r = Retrievers {
            exact: None,
            lexical: None,
            dense: None,
            reranker: None,
            segments: &segs,
        };
        let mut p = plan(RetrievalMode::Lexical);
        p.bm25_k = 0;
        assert_eq!(
            execute(&p, &ctx(true), &r, b"needle").unwrap_err(),
            QueryError::BadPlan
        );
    }

    #[test]
    fn a_missing_retriever_is_refused_rather_than_silently_empty() {
        let segs = segments();
        let r = Retrievers {
            exact: None,
            lexical: None,
            dense: None,
            reranker: None,
            segments: &segs,
        };
        assert_eq!(
            execute(&plan(RetrievalMode::Lexical), &ctx(true), &r, b"needle").unwrap_err(),
            QueryError::BadPlan
        );
    }

    #[test]
    fn the_execution_is_deterministic() {
        let segs = segments();
        let lexical = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 3,
                    score_q16: 30,
                },
                Scored {
                    chunk_id: 1,
                    score_q16: 10,
                },
                Scored {
                    chunk_id: 2,
                    score_q16: 20,
                },
            ],
        };
        let r = Retrievers::lexical_only(&segs, &lexical);
        let p = plan(RetrievalMode::Lexical);
        let a = execute(&p, &ctx(true), &r, b"needle").unwrap();
        let b = execute(&p, &ctx(true), &r, b"needle").unwrap();
        assert_eq!(a.hits, b.hits);
    }

    #[test]
    fn the_diagnostics_report_every_stage() {
        let segs = segments();
        let lexical = FakeArm {
            hits: vec![Scored {
                chunk_id: 1,
                score_q16: 10,
            }],
        };
        let r = Retrievers::lexical_only(&segs, &lexical);
        let set = execute(&plan(RetrievalMode::Lexical), &ctx(true), &r, b"needle").unwrap();
        let stages: Vec<StageId> = set.diagnostics.iter().map(|d| d.stage).collect();
        assert!(stages.contains(&StageId::Lexical));
        assert!(stages.contains(&StageId::Rrf));
        assert!(stages.contains(&StageId::Dedup));
        assert_eq!(set.candidates, 1);
    }

    struct LangSegments {
        langs: Vec<(ChunkId, rgy_core::lang::LangId)>,
    }

    impl SegmentSource for LangSegments {
        fn span_of(&self, _chunk_id: ChunkId) -> Option<(u64, u64)> {
            Some((0, 10))
        }
        fn file_of(&self, chunk_id: ChunkId) -> u64 {
            chunk_id
        }
        fn ordinal_of(&self, _chunk_id: ChunkId) -> u32 {
            0
        }
        fn matched_terms(&self, _chunk_id: ChunkId) -> Vec<u8> {
            Vec::new()
        }
        fn lang_of(&self, chunk_id: ChunkId) -> rgy_core::lang::LangId {
            self.langs
                .iter()
                .find(|(id, _)| *id == chunk_id)
                .map(|(_, l)| *l)
                .unwrap_or(rgy_core::lang::LangId::Unknown)
        }
    }

    #[test]
    fn ordered_language_preference_reranks_deterministically_and_supports_strict_filter() {
        use rgy_core::lang::LangId;

        // Chunk 1 is English, Chunk 2 is PT, Chunk 3 is Japanese; lexical and
        // dense arms disagree slightly on rank 1 vs rank 2 so calibrated scores
        // are very close and language preference decides the winner.
        let segs = LangSegments {
            langs: vec![(1, LangId::En), (2, LangId::Pt), (3, LangId::Ja)],
        };
        let lexical = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 1,
                    score_q16: 100,
                },
                Scored {
                    chunk_id: 2,
                    score_q16: 98,
                },
                Scored {
                    chunk_id: 3,
                    score_q16: 50,
                },
            ],
        };
        let dense = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 2,
                    score_q16: 100,
                },
                Scored {
                    chunk_id: 1,
                    score_q16: 99,
                },
                Scored {
                    chunk_id: 3,
                    score_q16: 40,
                },
            ],
        };
        let r = Retrievers {
            exact: None,
            lexical: Some(&lexical),
            dense: Some(&dense),
            reranker: None,
            segments: &segs,
        };
        let mut p = plan(RetrievalMode::Hybrid);
        p.exact_cap = 0;
        p.rerank_top = 0;
        p.weights_q8 = [128, 128, 0];

        // Tab preference [Pt, En]: PT wins.
        let pt_first = ctx(true).with_lang_order(&[LangId::Pt, LangId::En], false);
        let set_pt = execute(&p, &pt_first, &r, b"fatura").unwrap();
        assert_eq!(set_pt.hits[0].chunk_id, 2);
        assert_eq!(set_pt.hits[0].lang, LangId::Pt);
        assert!(set_pt.hits[0].scores.lang_boost_q16 > set_pt.hits[1].scores.lang_boost_q16);

        // Tab preference [En, Pt]: EN wins.
        let en_first = ctx(true).with_lang_order(&[LangId::En, LangId::Pt], false);
        let set_en = execute(&p, &en_first, &r, b"invoice").unwrap();
        assert_eq!(set_en.hits[0].chunk_id, 1);

        // Strict mode [Ja]: filters out EN and PT chunks.
        let ja_strict = ctx(true).with_lang_order(&[LangId::Ja], true);
        let set_ja = execute(&p, &ja_strict, &r, "請求書".as_bytes()).unwrap();
        assert_eq!(set_ja.hits.len(), 1);
        assert_eq!(set_ja.hits[0].chunk_id, 3);
    }

    #[test]
    fn preferred_language_tail_hit_does_not_override_top_hit_while_close_hits_flip() {
        use rgy_core::lang::LangId;

        let segs = LangSegments {
            langs: vec![(1, LangId::Ja), (2, LangId::En), (3, LangId::Pt)],
        };
        let lexical = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 1,
                    score_q16: 1000,
                },
                Scored {
                    chunk_id: 2,
                    score_q16: 500,
                },
                Scored {
                    chunk_id: 3,
                    score_q16: 100,
                },
            ],
        };
        let r = Retrievers::lexical_only(&segs, &lexical);
        let p = plan(RetrievalMode::Lexical);

        // PT tail hit (~0.00 calibrated) gets +0.45 boost, still well below JA top hit (1.00).
        let pt_first = ctx(true).with_lang_order(&[LangId::Pt, LangId::En], false);
        let set_pt = execute(&p, &pt_first, &r, b"query").unwrap();
        assert_eq!(set_pt.hits[0].chunk_id, 1, "top unlisted hit remains #1");
        assert_eq!(set_pt.hits[1].chunk_id, 2, "mid hit remains #2");
        assert_eq!(set_pt.hits[2].chunk_id, 3, "tail hit remains #3");
    }

    #[test]
    fn relative_fusion_lets_dominant_arm_margin_beat_rank_tie() {
        use rgy_core::lang::LangId;

        let segs = LangSegments {
            langs: vec![(1, LangId::Pt), (2, LangId::Pt)],
        };
        let lexical = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 1,
                    score_q16: 20_000,
                },
                Scored {
                    chunk_id: 2,
                    score_q16: 100,
                },
            ],
        };
        let dense = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 2,
                    score_q16: 601,
                },
                Scored {
                    chunk_id: 1,
                    score_q16: 600,
                },
            ],
        };
        let r = Retrievers {
            exact: None,
            lexical: Some(&lexical),
            dense: Some(&dense),
            reranker: None,
            segments: &segs,
        };
        let mut p = plan(RetrievalMode::Hybrid);
        p.exact_cap = 0;
        p.rerank_top = 0;
        p.weights_q8 = [128, 128, 0];

        let rel_ctx = ctx(true).with_relative_fusion(true);
        let set = execute(&p, &rel_ctx, &r, b"replicacao").unwrap();
        assert_eq!(set.hits[0].chunk_id, 1);
    }

    #[test]
    fn stage2_ltr_rerank_organizes_mixed_languages_across_scripts_and_rescues_cross_lingual() {
        use rgy_core::lang::{LANG_FLAG_MIXED, LangId};

        struct RichLangSegments {
            rows: Vec<(ChunkId, LangId, u8, u8)>,
        }
        impl SegmentSource for RichLangSegments {
            fn span_of(&self, _chunk_id: ChunkId) -> Option<(u64, u64)> {
                Some((0, 32))
            }
            fn file_of(&self, chunk_id: ChunkId) -> u64 {
                chunk_id
            }
            fn ordinal_of(&self, _chunk_id: ChunkId) -> u32 {
                0
            }
            fn matched_terms(&self, _chunk_id: ChunkId) -> Vec<u8> {
                Vec::new()
            }
            fn lang_of(&self, chunk_id: ChunkId) -> LangId {
                self.rows
                    .iter()
                    .find(|(id, _, _, _)| *id == chunk_id)
                    .map(|(_, l, _, _)| *l)
                    .unwrap_or(LangId::Unknown)
            }
            fn lang_conf_of(&self, chunk_id: ChunkId) -> u8 {
                self.rows
                    .iter()
                    .find(|(id, _, _, _)| *id == chunk_id)
                    .map(|(_, _, c, _)| *c)
                    .unwrap_or(0)
            }
            fn lang_flags_of(&self, chunk_id: ChunkId) -> u8 {
                self.rows
                    .iter()
                    .find(|(id, _, _, _)| *id == chunk_id)
                    .map(|(_, _, _, f)| *f)
                    .unwrap_or(0)
            }
        }

        let segs_a = RichLangSegments {
            rows: vec![
                (1, LangId::Ru, 225, 0),
                (2, LangId::Pt, 230, LANG_FLAG_MIXED),
                (3, LangId::Ja, 230, 0),
                (4, LangId::Ar, 225, 0),
                (8, LangId::De, 225, 0),
                (9, LangId::Fr, 225, 0),
                (10, LangId::Es, 225, 0),
                (11, LangId::It, 225, 0),
            ],
        };
        let lexical_a = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 1,
                    score_q16: 50_000,
                },
                Scored {
                    chunk_id: 4,
                    score_q16: 50_000,
                },
                Scored {
                    chunk_id: 3,
                    score_q16: 50_000,
                },
                Scored {
                    chunk_id: 2,
                    score_q16: 50_000,
                },
                Scored {
                    chunk_id: 8,
                    score_q16: 10_000,
                },
                Scored {
                    chunk_id: 9,
                    score_q16: 9_000,
                },
                Scored {
                    chunk_id: 10,
                    score_q16: 8_000,
                },
                Scored {
                    chunk_id: 11,
                    score_q16: 7_000,
                },
            ],
        };
        let dense_a = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 2,
                    score_q16: 50_000,
                },
                Scored {
                    chunk_id: 3,
                    score_q16: 50_000,
                },
                Scored {
                    chunk_id: 4,
                    score_q16: 50_000,
                },
                Scored {
                    chunk_id: 1,
                    score_q16: 50_000,
                },
                Scored {
                    chunk_id: 8,
                    score_q16: 10_000,
                },
                Scored {
                    chunk_id: 9,
                    score_q16: 9_000,
                },
                Scored {
                    chunk_id: 10,
                    score_q16: 8_000,
                },
                Scored {
                    chunk_id: 11,
                    score_q16: 7_000,
                },
            ],
        };
        let r_a = Retrievers {
            exact: None,
            lexical: Some(&lexical_a),
            dense: Some(&dense_a),
            reranker: None,
            segments: &segs_a,
        };
        let mut p = plan(RetrievalMode::Hybrid);
        p.exact_cap = 0;
        p.rerank_top = 0;
        p.weights_q8 = [128, 128, 0];

        let order = [LangId::Pt, LangId::Ja, LangId::Ar];
        let ltr_ctx = ctx(true)
            .with_lang_order(&order, false)
            .with_ltr_rerank(true)
            .with_query_lang(LangId::Pt);
        let set_a = execute(&p, &ltr_ctx, &r_a, b"configuracao").unwrap();
        let ids_ranked: Vec<u64> = set_a.hits.iter().map(|h| h.chunk_id).collect();
        assert_eq!(&ids_ranked[..4], &[2, 3, 4, 1]);
        assert!(
            set_a
                .diagnostics
                .iter()
                .any(|d| d.stage == StageId::Rerank && d.code == 1)
        );

        // Strict mode filters unlisted Ru while preserving ordered preference.
        let strict_ctx = ctx(true)
            .with_lang_order(&order, true)
            .with_ltr_rerank(true)
            .with_query_lang(LangId::Pt);
        let strict_set = execute(&p, &strict_ctx, &r_a, b"configuracao").unwrap();
        let strict_ids: Vec<u64> = strict_set.hits.iter().map(|h| h.chunk_id).collect();
        assert_eq!(strict_ids, vec![2, 3, 4]);

        // Cross-lingual dense rescue: strong Hindi dense hit (absent from lexical)
        // beats weak preferred-language Portuguese noise at the tail of both arms.
        let segs_b = RichLangSegments {
            rows: vec![
                (5, LangId::Hi, 225, 0),
                (6, LangId::Pt, 230, 0),
                (7, LangId::En, 225, 0),
            ],
        };
        let lexical_b = FakeArm {
            hits: vec![Scored {
                chunk_id: 7,
                score_q16: 50_000,
            }],
        };
        let dense_b = FakeArm {
            hits: vec![
                Scored {
                    chunk_id: 5,
                    score_q16: 55_000,
                },
                Scored {
                    chunk_id: 7,
                    score_q16: 40_000,
                },
                Scored {
                    chunk_id: 6,
                    score_q16: 10_000,
                },
            ],
        };
        let r_b = Retrievers {
            exact: None,
            lexical: Some(&lexical_b),
            dense: Some(&dense_b),
            reranker: None,
            segments: &segs_b,
        };
        let set_b = execute(&p, &ltr_ctx, &r_b, b"configuracao").unwrap();
        let pos_hi = set_b.hits.iter().position(|h| h.chunk_id == 5).unwrap();
        let pos_weak_pt = set_b.hits.iter().position(|h| h.chunk_id == 6).unwrap();
        assert!(
            pos_hi < pos_weak_pt,
            "cross-lingual dense rescue must beat weak PT noise: {set_b:?}"
        );
    }
}
