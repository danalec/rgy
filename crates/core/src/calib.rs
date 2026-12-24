// SPDX-License-Identifier: AGPL-3.0-only

//! The calibration: a raw score turned into something a reader can compare.
//!
//! A BM25 score is a NUMBER, and the number is only meaningful beside the
//! scores it was computed with: a raw score of 2.90 means nothing until you
//! know whether the best candidate scored 3.10 or 42.20. The calibration
//! turns each arm's raw scores into a position in that arm's own range —
//! `0.00` for the worst candidate the arm produced and `1.00` for the best
//! — so two arms can be added together.
//!
//! The endpoints are the arm's own top-K, and the design stores them in the
//! manifest so a change of plan does not silently rescale the scores a
//! reader saw yesterday.
//!
//! Everything here is Q16.16: no float, so two hosts produce the same
//! bytes.

use alloc::vec;
use alloc::vec::Vec;

/// One, in Q16.16.
pub const ONE_Q16: i64 = 1 << 16;

/// The lexical arm's weight, in Q0.8.
pub const WEIGHT_LEXICAL_Q8: i64 = 102;
/// The dense arm's weight, in Q0.8.
pub const WEIGHT_DENSE_Q8: i64 = 153;

/// Min-max normalize a list of raw scores.
///
/// The result is in `[0, 65536]`: the best candidate is `ONE_Q16` and the
/// worst is `0`.
///
/// **A tie is every candidate at the top.** When the best and the worst
/// are the same there is no spread, and a spread is what the calibration
/// measures; so the candidates are all the best, and saying "0.00" would
/// say "nothing here" about a candidate that did answer. The tie is
/// visible in the RAW scores, which the explanation carries alongside.
///
/// **An arm that contributed NOTHING calibrates to nothing.** A list of
/// zeroes is not a tie between candidates that answered -- it is an arm
/// that did not run, or one that found none of these candidates. Calibrating
/// it to the top would give every candidate a perfect score from a signal
/// that was never consulted, and the reader would be told the dense arm
/// contributed 1.00 on a lexical-only query.
///
/// An empty list calibrates to an empty list.
pub fn calibrate(scores: &[i64]) -> Vec<i64> {
    if scores.is_empty() {
        return Vec::new();
    }
    let mut min = scores[0];
    let mut max = scores[0];
    for score in scores {
        if *score < min {
            min = *score;
        }
        if *score > max {
            max = *score;
        }
    }
    let span = max - min;
    if span == 0 {
        // Nothing was contributed: there is no spread because there is
        // nothing to spread.
        if max == 0 {
            return vec![0; scores.len()];
        }
        return vec![ONE_Q16; scores.len()];
    }
    scores
        .iter()
        .map(|score| {
            // The scale is exact: the subtraction and the multiplication are
            // in integers, and the division is the only rounding, and it
            // rounds down so a calibrated score never claims more than the
            // raw one does.
            ((score - min) * ONE_Q16) / span
        })
        .collect()
}

/// The final score from the arms that answered.
///
/// The weights are normalized over the arms that RAN: a lexical-only
/// answer keeps the same score whether or not the dense arm was
/// available. That is the "same result, same score across coverage
/// states" rule — a result whose score changed because a different index
/// happened to be fresh would be a score that means nothing.
///
/// The dense arm absent and the lexical arm present gives the lexical
/// score unchanged. The lexical arm absent and the dense arm present gives
/// the dense score unchanged. Both present gives the weighted sum, and the
/// weights are the design's: `α = 0.4` for the lexical arm and
/// `β = 0.6` for the dense one.
pub fn combine(lexical: Option<i64>, dense: Option<i64>) -> i64 {
    match (lexical, dense) {
        (None, None) => 0,
        (Some(lex), None) => lex,
        (None, Some(dense)) => dense,
        (Some(lex), Some(dense)) => {
            ((WEIGHT_LEXICAL_Q8 * lex + WEIGHT_DENSE_Q8 * dense) >> 8).max(0)
        }
    }
}

/// Fuse scored lists via integer Q16.16 Relative Score Fusion (`0.85 * convex + 0.15 * RRF`),
/// calibrating each active arm's raw scores so strong score margins beat weak rank ties.
pub fn fuse_relative_scores(
    lexical: &[(u64, i64)],
    dense: &[(u64, i64)],
    exact: &[(u64, i64)],
    weights_q8: [u16; 3],
    rrf_k: u32,
) -> alloc::vec::Vec<(u64, i64)> {
    use alloc::collections::BTreeMap;

    let arm_defs: [(&[(u64, i64)], i64); 3] = [
        (lexical, i64::from(weights_q8[0])),
        (dense, i64::from(weights_q8[1])),
        (exact, i64::from(weights_q8[2])),
    ];

    let active_weight_sum: i64 = arm_defs
        .iter()
        .filter(|(hits, w)| !hits.is_empty() && *w > 0)
        .map(|(_, w)| *w)
        .sum();
    if active_weight_sum <= 0 {
        return Vec::new();
    }

    let mut convex_acc: BTreeMap<u64, i64> = BTreeMap::new();
    let mut rank_lists: Vec<Vec<u64>> = Vec::new();
    let mut rank_weights: Vec<i64> = Vec::new();

    for &(hits, weight) in &arm_defs {
        if hits.is_empty() || weight <= 0 {
            continue;
        }
        let raw: Vec<i64> = hits.iter().map(|&(_, s)| s).collect();
        let cal = calibrate(&raw);
        let ids: Vec<u64> = hits.iter().map(|&(id, _)| id).collect();
        for (&id, &c) in ids.iter().zip(cal.iter()) {
            *convex_acc.entry(id).or_insert(0) += weight * c;
        }
        rank_lists.push(ids);
        rank_weights.push(weight);
    }

    let rrf_inputs: Vec<(&[u64], i64)> = rank_lists
        .iter()
        .map(Vec::as_slice)
        .zip(rank_weights.iter().copied())
        .collect();
    let rrf_fused = crate::rrf::fuse_weighted(&rrf_inputs, rrf_k.max(1));
    let rrf_raw: Vec<i64> = rrf_fused.iter().map(|&(_, s)| s).collect();
    let rrf_norm_vec = calibrate(&rrf_raw);
    let rrf_by_id: BTreeMap<u64, i64> = rrf_fused
        .iter()
        .map(|&(id, _)| id)
        .zip(rrf_norm_vec.iter().copied())
        .collect();

    let mut out: Vec<(u64, i64)> = convex_acc
        .into_iter()
        .map(|(id, weighted_sum)| {
            let convex = weighted_sum / active_weight_sum;
            let rrf_norm = rrf_by_id.get(&id).copied().unwrap_or(0);
            let combined = (218 * convex + 38 * rrf_norm) / 256;
            (id, combined)
        })
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// The RRF term as a tie-breaker, in Q16.16.
///
/// The design gives the rerank tier a rank-based term: two arms can
/// produce near-identical calibrated scores, and a rank-based term breaks
/// the tie without a floating-point comparison.
///
/// The RRF score is in `[-∞, ∞)` by nature — it is a sum of `1/(k+rank)`
/// over the arms — so it is normalized against the best RRF score the
/// fusion produced: the best is `ONE_Q16` and the rest are their share of
/// it.
pub fn rrf_term(fused: i64, best: i64) -> i64 {
    if best <= 0 || fused <= 0 {
        return 0;
    }
    (fused * ONE_Q16) / best
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn the_best_is_one_and_the_worst_is_zero() {
        let calibrated = calibrate(&[10, 20, 30]);
        assert_eq!(calibrated[0], 0);
        assert_eq!(calibrated[1], ONE_Q16 / 2);
        assert_eq!(calibrated[2], ONE_Q16);
    }

    #[test]
    fn a_negative_score_is_calibrated_like_any_other() {
        // BM25 scores are not negative, but the calibration must not
        // assume it: a subtraction that overflows would be worse than a
        // score that reads oddly.
        let calibrated = calibrate(&[-5, 5]);
        assert_eq!(calibrated[0], 0);
        assert_eq!(calibrated[1], ONE_Q16);
    }

    #[test]
    fn a_tie_is_every_candidate_at_the_top() {
        // There is no spread, and a spread is what the calibration
        // measures; saying "0.00" would say "nothing here" about a
        // candidate that did answer.
        let calibrated = calibrate(&[7, 7, 7]);
        assert_eq!(calibrated, vec![ONE_Q16; 3]);
    }

    #[test]
    fn one_score_is_the_top() {
        let calibrated = calibrate(&[42]);
        assert_eq!(calibrated, vec![ONE_Q16]);
    }

    #[test]
    fn an_arm_that_contributed_nothing_contributes_nothing() {
        // A list of zeroes is not a tie between candidates that answered:
        // it is an arm that did not run. Calibrating it to the top would
        // tell the reader the dense arm gave every candidate a perfect
        // score on a lexical-only query.
        let calibrated = calibrate(&[0, 0, 0]);
        assert_eq!(calibrated, vec![0; 3]);
    }

    #[test]
    fn nothing_calibrates_to_nothing() {
        assert!(calibrate(&[]).is_empty());
    }

    #[test]
    fn one_arm_keeps_its_own_score() {
        // The "same result, same score across coverage states" rule.
        assert_eq!(combine(Some(1234), None), 1234);
        assert_eq!(combine(None, Some(5678)), 5678);
    }

    #[test]
    fn both_arms_are_weighted() {
        let combined = combine(Some(ONE_Q16), Some(ONE_Q16));
        // 102 + 153 = 255, so the sum of two perfect arms is one.
        assert_eq!(combined, ONE_Q16 - (ONE_Q16 >> 8));
    }

    #[test]
    fn the_dense_arm_counts_for_more_than_the_lexical_one() {
        let lexical = combine(Some(ONE_Q16), Some(0));
        let dense = combine(Some(0), Some(ONE_Q16));
        assert!(
            dense > lexical,
            "the dense arm's weight is 0.6 and the lexical arm's is 0.4"
        );
    }

    #[test]
    fn no_arms_give_no_score() {
        assert_eq!(combine(None, None), 0);
    }

    #[test]
    fn the_rrf_term_is_the_best_ones_share() {
        assert_eq!(rrf_term(100, 100), ONE_Q16);
        assert_eq!(rrf_term(50, 100), ONE_Q16 / 2);
        assert_eq!(rrf_term(0, 100), 0);
    }

    #[test]
    fn relative_score_fusion_preserves_dominant_margin_over_weak_tie() {
        // Doc 1 is rank 1 on lexical with a huge margin (10000 vs 101) and rank 2 on dense (600 vs 601).
        // Doc 2 is rank 2 on lexical (101) and rank 1 on dense by a negligible margin (601 vs 600).
        // Pure rank-only RRF with equal weights would tie Doc 1 and Doc 2; Relative Score Fusion
        // preserves Doc 1's massive lexical margin.
        let lexical = [(1u64, 10_000), (2u64, 101), (3u64, 100)];
        let dense = [(2u64, 601), (1u64, 600), (3u64, 100)];
        let fused = fuse_relative_scores(&lexical, &dense, &[], [256, 256, 0], 60);
        assert_eq!(fused[0].0, 1);
        assert!(fused[0].1 > fused[1].1);

        // Deterministic across identical calls.
        assert_eq!(
            fused,
            fuse_relative_scores(&lexical, &dense, &[], [256, 256, 0], 60)
        );
    }
}
