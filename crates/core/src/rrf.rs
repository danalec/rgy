// SPDX-License-Identifier: AGPL-3.0-only

//! Reciprocal rank fusion over ranked id lists.
//!
//! `RRF(d) = sum_i w_i / (k + rank_i(d))`, `k = 60`, rank 1-based, arms that
//! do not contain a document simply contribute nothing. Scores are integers
//! in units of `1 / RRF_SCALE`, with a weight in Q0.3 (`WEIGHT_SCALE = 1000`).
//! No floats, no `HashMap`, no division inside a hot loop.
//!
//! A `BTreeMap` gives deterministic iteration order and tie-breaking by id,
//! which is what makes `--explain` and `--json` byte-stable across hosts.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Cormack et al.'s constant.
pub const DEFAULT_K: u32 = 60;
/// Score unit. Rank 1 with weight 1.0 contributes `1_000_000 / 61`.
pub const RRF_SCALE: i64 = 1_000_000;
/// Weight unity in Q0.3.
pub const WEIGHT_SCALE: i64 = 1000;

/// Fuse equally-weighted ranked lists. Returns `(id, score)` sorted by score
/// descending, then id ascending.
pub fn fuse(lists: &[&[u64]], k: u32) -> Vec<(u64, i64)> {
    let weighted: Vec<(&[u64], i64)> = lists.iter().map(|l| (*l, WEIGHT_SCALE)).collect();
    fuse_weighted(&weighted, k)
}

/// Fuse weighted lists. Weights are Q0.3; `1000` is unity.
pub fn fuse_weighted(lists: &[(&[u64], i64)], k: u32) -> Vec<(u64, i64)> {
    let mut scores: BTreeMap<u64, i64> = BTreeMap::new();
    for &(list, weight) in lists {
        for (i, &id) in list.iter().enumerate() {
            let denom = i64::from(k) + i as i64 + 1;
            if denom <= 0 {
                continue;
            }
            let contrib = RRF_SCALE * weight / (WEIGHT_SCALE * denom);
            *scores.entry(id).or_insert(0) += contrib;
        }
    }
    let mut out: Vec<(u64, i64)> = scores.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Take the top `n` fused ids. Deterministic for equal scores.
pub fn top_n(fused: &[(u64, i64)], n: usize) -> Vec<u64> {
    fused.iter().take(n).map(|&(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_list_keeps_its_order() {
        let list = [10u64, 20, 30];
        let fused = fuse(&[&list], DEFAULT_K);
        assert_eq!(
            fused.iter().map(|&(id, _)| id).collect::<Vec<_>>(),
            vec![10, 20, 30]
        );
        assert!(fused[0].1 > fused[1].1);
        assert!(fused[1].1 > fused[2].1);
    }

    #[test]
    fn a_document_ranked_in_every_list_beats_one_ranked_in_one() {
        let a = [1u64, 2, 3];
        let b = [1u64, 4, 5];
        let fused = fuse(&[&a, &b], DEFAULT_K);
        assert_eq!(fused[0].0, 1);
        let map: BTreeMap<u64, i64> = fused.iter().copied().collect();
        assert!(map[&1] > map[&2]);
    }

    #[test]
    fn arm_order_does_not_change_the_result() {
        let a = [7u64, 8, 9];
        let b = [9u64, 7, 10];
        assert_eq!(fuse(&[&a, &b], DEFAULT_K), fuse(&[&b, &a], DEFAULT_K));
    }

    #[test]
    fn ties_break_by_id() {
        // Both docs appear at rank 1 in one arm only, with the same weight.
        let a = [50u64];
        let b = [10u64];
        let fused = fuse(&[&a, &b], DEFAULT_K);
        assert_eq!(fused[0].0, 10);
        assert_eq!(fused[1].0, 50);
        assert_eq!(fused[0].1, fused[1].1);
    }

    #[test]
    fn weights_shift_the_winner() {
        let a = [1u64, 2];
        let b = [2u64, 1];
        // Equal weights: both docs are rank 1 once and rank 2 once, so the
        // tie breaks by id and doc 1 leads by zero score.
        let equal = fuse(&[&a, &b], DEFAULT_K);
        assert_eq!(equal[0].0, 1);
        assert_eq!(equal[0].1, equal[1].1);

        // Heavier first arm: doc 1 (rank 1 there) now leads by a real margin.
        let heavy_a = fuse_weighted(&[(&a[..], 2000), (&b[..], 1000)], DEFAULT_K);
        assert_eq!(heavy_a[0].0, 1);
        assert!(heavy_a[0].1 > heavy_a[1].1);

        // Heavier second arm flips the winner.
        let heavy_b = fuse_weighted(&[(&a[..], 1000), (&b[..], 2000)], DEFAULT_K);
        assert_eq!(heavy_b[0].0, 2);
    }

    #[test]
    fn k_bounds_the_tail() {
        let list = [1u64, 2, 3];
        let small_k = fuse(&[&list], 1);
        let large_k = fuse(&[&list], 10_000);
        let spread_small = small_k[0].1 - small_k[2].1;
        let spread_large = large_k[0].1 - large_k[2].1;
        assert!(spread_small > spread_large);
    }

    #[test]
    fn top_n_is_prefix() {
        let fused = fuse(&[&[1u64, 2, 3, 4][..]], DEFAULT_K);
        assert_eq!(top_n(&fused, 2), vec![1, 2]);
        assert_eq!(top_n(&fused, 100).len(), 4);
    }
}
