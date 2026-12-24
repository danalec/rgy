// SPDX-License-Identifier: AGPL-3.0-only

//! RaBitQ 1-bit Randomized Orthogonal Quantization (`#! [no_std]` + `alloc`).
//!
//! Applies a deterministic orthogonal Fast Walsh-Hadamard Transform (FWHT) with
//! randomized Rademacher `+-1` signs before 1-bit sign quantization. Unlike naive
//! unrotated 1-bit BQ, FWHT spreads energy evenly across dimensions and supplies
//! the exact unbiased estimator denominator `o_bar_dot = sum(|o_i|) / sqrt(D)` so
//! 1-bit inner-product estimates stay accurate even on skewed/anisotropic vectors.

use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use rgy_core::traits::{AnnHit, VectorId};

use crate::AnnError;
use crate::quant::binary::{quantize_binary, words_for_dim};
use crate::quant::distance::{SimdCaps, select_dot_raw};
use crate::quant::{ScaleQ16, quantize_global, scalar};

#[inline]
fn sqrt_f64(x: f64) -> f64 {
    if x <= 0.0 || x.is_nan() {
        return 0.0;
    }
    let mut g = f64::from_bits((x.to_bits() >> 1) + 0x1ff0_0000_0000_0000);
    for _ in 0..6 {
        g = 0.5 * (g + x / g);
    }
    g
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn sign_bit(seed: u64, idx: usize) -> f32 {
    if (mix64(seed ^ (idx as u64)) & 1) == 0 {
        1.0
    } else {
        -1.0
    }
}

/// Apply an orthogonal Fast Walsh-Hadamard rotation (`+-1` Rademacher signs + FWHT / sqrt(P))
/// where `P = src.len().next_power_of_two()`. `out` must have length `>= P`.
pub fn fwht_rotate(src: &[f32], seed: u64, out: &mut [f32]) {
    let p = src.len().next_power_of_two().max(1);
    debug_assert!(out.len() >= p);
    for i in 0..src.len() {
        let v = if src[i].is_finite() { src[i] } else { 0.0 };
        out[i] = v * sign_bit(seed, i);
    }
    for slot in &mut out[src.len()..p] {
        *slot = 0.0;
    }

    let mut h = 1usize;
    while h < p {
        let step = h * 2;
        let mut i = 0usize;
        while i < p {
            for j in i..i + h {
                let x = out[j];
                let y = out[j + h];
                out[j] = x + y;
                out[j + h] = x - y;
            }
            i += step;
        }
        h = step;
    }

    let scale = (1.0 / sqrt_f64(p as f64)) as f32;
    for slot in &mut out[..p] {
        *slot *= scale;
    }
}

/// Flat contiguous RaBitQ 1-bit index with unbiased orthogonal cosine estimation
/// and optional Stage-2 exact `int8` SIMD rescoring.
pub struct RaBitQIndex {
    dim: usize,
    padded_dim: usize,
    words: usize,
    seed: u64,
    inv_sqrt_p: f32,
    ids: Vec<VectorId>,
    codes: Vec<u64>,
    o_bar_dots: Vec<f32>,
    norms: Vec<f32>,
    i8_codes: Option<Vec<i8>>,
    caps: SimdCaps,
}

impl RaBitQIndex {
    /// Default deterministic rotation seed.
    pub const DEFAULT_SEED: u64 = 0x5241_4249_5451_3031;

    /// Build a pure 1-bit RaBitQ index without Stage-2 `int8` vectors.
    pub fn new(dim: usize, caps: SimdCaps) -> Result<Self, AnnError> {
        Self::build(dim, Self::DEFAULT_SEED, false, caps)
    }

    /// Build a 1-bit RaBitQ index carrying `int8` codes for Stage-2 rescoring.
    pub fn with_rescore(dim: usize, caps: SimdCaps) -> Result<Self, AnnError> {
        Self::build(dim, Self::DEFAULT_SEED, true, caps)
    }

    fn build(dim: usize, seed: u64, keep_i8: bool, caps: SimdCaps) -> Result<Self, AnnError> {
        if dim == 0 || dim > usize::from(u16::MAX) {
            return Err(AnnError::InvalidConfig(
                "RaBitQ dimension must be in 1..=65535",
            ));
        }
        let padded_dim = dim.next_power_of_two();
        Ok(Self {
            dim,
            padded_dim,
            words: words_for_dim(padded_dim),
            seed,
            inv_sqrt_p: (1.0 / sqrt_f64(padded_dim as f64)) as f32,
            ids: Vec::new(),
            codes: Vec::new(),
            o_bar_dots: Vec::new(),
            norms: Vec::new(),
            i8_codes: keep_i8.then(Vec::new),
            caps,
        })
    }

    /// Number of stored vectors.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether the index is empty.
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Total payload bytes across ids, rotated 1-bit codes, norms/denominators, and optional `int8`.
    pub fn total_bytes(&self) -> usize {
        self.ids.len() * core::mem::size_of::<VectorId>()
            + self.codes.len() * core::mem::size_of::<u64>()
            + self.o_bar_dots.len() * core::mem::size_of::<f32>()
            + self.norms.len() * core::mem::size_of::<f32>()
            + self.i8_codes.as_ref().map_or(0, Vec::len)
    }

    /// Insert a vector into the RaBitQ index.
    pub fn insert(&mut self, id: VectorId, vector: &[f32]) -> Result<(), AnnError> {
        if vector.len() != self.dim {
            return Err(AnnError::DimensionMismatch {
                expected: self.dim as u16,
                found: vector.len(),
            });
        }
        if self.ids.contains(&id) {
            return Err(AnnError::DuplicateId);
        }

        let norm_sq: f64 = vector.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        let norm = sqrt_f64(norm_sq) as f32;
        let inv_norm = if norm > 0.0 { 1.0 / norm } else { 0.0 };

        let mut rotated = vec![0.0f32; self.padded_dim];
        fwht_rotate(vector, self.seed, &mut rotated);
        for v in &mut rotated {
            *v *= inv_norm;
        }

        // Exact denominator <o_bar, o> = (1 / sqrt(P)) * sum(|o_i|) for unbiased estimation.
        let sum_abs: f32 = rotated.iter().map(|&v| v.abs()).sum();
        let o_bar_dot = (sum_abs * self.inv_sqrt_p).max(1e-6);

        self.ids.push(id);
        self.o_bar_dots.push(o_bar_dot);
        self.norms.push(norm);

        let start = self.codes.len();
        self.codes.resize(start + self.words, 0);
        quantize_binary(&rotated, &mut self.codes[start..start + self.words]);

        if let Some(codes) = self.i8_codes.as_mut() {
            let c_start = codes.len();
            codes.resize(c_start + self.dim, 0);
            quantize_global(
                vector,
                ScaleQ16::NORMALISED,
                &mut codes[c_start..c_start + self.dim],
            );
        }
        Ok(())
    }

    /// Precompute an 8-bit byte lookup table of size `(padded_dim / 8).max(1) * 256`
    /// for branchless Stage-1 RaBitQ inner-product scoring across thousands of docs.
    pub fn build_query_lut(&self, q_rot_unit: &[f32]) -> Vec<f32> {
        let n_bytes = self.padded_dim.div_ceil(8);
        let mut lut = vec![0.0f32; n_bytes * 256];
        for b in 0..n_bytes {
            let dim_base = b * 8;
            let row = &mut lut[b * 256..(b + 1) * 256];
            let mut weights = [0.0f32; 8];
            for (bit, w) in weights.iter_mut().enumerate() {
                let d = dim_base + bit;
                if d < self.padded_dim {
                    *w = q_rot_unit[d];
                }
            }
            for (pat, slot) in row.iter_mut().enumerate().take(256usize) {
                let mut s = 0.0f32;
                for (bit, &w) in weights.iter().enumerate() {
                    if (pat & (1 << bit)) != 0 {
                        s += w;
                    } else {
                        s -= w;
                    }
                }
                *slot = s * self.inv_sqrt_p;
            }
        }
        lut
    }

    #[inline]
    fn estimate_cosine_lut(&self, lut: &[f32], slot: usize) -> f32 {
        let bits = &self.codes[slot * self.words..(slot + 1) * self.words];
        let mut scaled_sum = 0.0f32;
        let mut byte_idx = 0usize;
        let n_bytes = self.padded_dim.div_ceil(8);
        for &word in bits {
            for shift in 0..8 {
                if byte_idx >= n_bytes {
                    break;
                }
                let pat = ((word >> (shift * 8)) & 0xff) as usize;
                scaled_sum += lut[byte_idx * 256 + pat];
                byte_idx += 1;
            }
        }
        (scaled_sum / self.o_bar_dots[slot]).clamp(-1.5, 1.5)
    }

    /// Estimate cosine similarity against slot `slot` given rotated unit query `q_rot_unit`.
    #[inline]
    pub fn estimate_cosine(&self, q_rot_unit: &[f32], slot: usize) -> f32 {
        let bits = &self.codes[slot * self.words..(slot + 1) * self.words];
        let mut signed_sum = 0.0f32;
        for (w_idx, &word) in bits.iter().enumerate() {
            let base = w_idx * 64;
            let mut w = word;
            for i in 0..64 {
                let idx = base + i;
                if idx >= self.padded_dim {
                    break;
                }
                let q = q_rot_unit[idx];
                if (w & 1) != 0 {
                    signed_sum += q;
                } else {
                    signed_sum -= q;
                }
                w >>= 1;
            }
        }
        let est = (signed_sum * self.inv_sqrt_p) / self.o_bar_dots[slot];
        est.clamp(-1.5, 1.5)
    }

    /// Search with Stage-1 unbiased RaBitQ estimation (and Stage-2 `int8` rescore when present).
    pub fn search(&self, query: &[f32], k: usize, oversample: usize) -> Vec<AnnHit> {
        if query.len() != self.dim || k == 0 || self.ids.is_empty() {
            return Vec::new();
        }
        let q_norm_sq: f64 = query.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        let q_norm = sqrt_f64(q_norm_sq) as f32;
        let q_inv = if q_norm > 0.0 { 1.0 / q_norm } else { 0.0 };

        let mut q_rot = vec![0.0f32; self.padded_dim];
        fwht_rotate(query, self.seed, &mut q_rot);
        for v in &mut q_rot {
            *v *= q_inv;
        }

        let lut = self.build_query_lut(&q_rot);
        let mut stage1: Vec<(i32, usize)> = Vec::with_capacity(self.ids.len());
        for slot in 0..self.ids.len() {
            let est = self.estimate_cosine_lut(&lut, slot) * 65_536.0;
            let q16 = est.clamp(i32::MIN as f32, i32::MAX as f32) as i32;
            stage1.push((q16, slot));
        }

        let Some(codes) = self.i8_codes.as_ref() else {
            let hits = stage1
                .into_iter()
                .map(|(score, slot)| (score, self.ids[slot]))
                .collect();
            return top_k_hits(hits, k);
        };

        let shortlist_cap = k.saturating_mul(oversample.max(1)).min(self.ids.len());
        if shortlist_cap < stage1.len() {
            stage1.select_nth_unstable_by(shortlist_cap - 1, |a, b| {
                b.0.cmp(&a.0).then(self.ids[a.1].cmp(&self.ids[b.1]))
            });
            stage1.truncate(shortlist_cap);
        }

        let mut q_i8 = vec![0i8; self.dim];
        quantize_global(query, ScaleQ16::NORMALISED, &mut q_i8);
        let dot_fn = select_dot_raw(self.caps);
        let step = i64::from(ScaleQ16::NORMALISED.raw());

        let mut reranked = Vec::with_capacity(shortlist_cap);
        for (_, slot) in stage1 {
            let off = slot * self.dim;
            let acc = dot_fn(&q_i8, &codes[off..off + self.dim]);
            reranked.push((scalar::rescale_q16(acc, step, step), self.ids[slot]));
        }
        top_k_hits(reranked, k)
    }
}

fn top_k_hits(mut scored: Vec<(i32, VectorId)>, k: usize) -> Vec<AnnHit> {
    let keep = k.min(scored.len());
    if keep == 0 {
        return Vec::new();
    }
    let cmp = |a: &(i32, VectorId), b: &(i32, VectorId)| match b.0.cmp(&a.0) {
        Ordering::Equal => a.1.cmp(&b.1),
        other => other,
    };
    if keep < scored.len() {
        scored.select_nth_unstable_by(keep - 1, cmp);
        scored.truncate(keep);
    }
    scored.sort_by(cmp);
    scored
        .into_iter()
        .map(|(score_q16, id)| AnnHit { id, score_q16 })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BinaryIndex;

    fn unit_vec(seed: u64, dim: usize) -> Vec<f32> {
        let mut s = seed;
        let mut out = Vec::with_capacity(dim);
        for _ in 0..dim {
            s = mix64(s);
            let f = ((s >> 40) as f32 / 8_388_608.0) - 1.0;
            out.push(f);
        }
        let n = sqrt_f64(out.iter().map(|&x| f64::from(x) * f64::from(x)).sum()) as f32;
        if n > 0.0 {
            for v in &mut out {
                *v /= n;
            }
        }
        out
    }

    #[test]
    fn fwht_rotation_preserves_inner_products() {
        let a = unit_vec(11, 96);
        let b = unit_vec(29, 96);
        let dot_orig: f32 = a.iter().zip(&b).map(|(x, y)| x * y).sum();
        let mut ra = vec![0.0f32; 128];
        let mut rb = vec![0.0f32; 128];
        fwht_rotate(&a, RaBitQIndex::DEFAULT_SEED, &mut ra);
        fwht_rotate(&b, RaBitQIndex::DEFAULT_SEED, &mut rb);
        let dot_rot: f32 = ra.iter().zip(&rb).map(|(x, y)| x * y).sum();
        assert!(
            (dot_orig - dot_rot).abs() < 1e-5,
            "orig={dot_orig} rot={dot_rot}"
        );
    }

    #[test]
    fn rabitq_distinguishes_anisotropic_vectors_where_unrotated_bq_ties() {
        // Construct vectors in the positive orthant with different magnitudes along dim 0 vs 1..64.
        // Naive unrotated sign BQ maps ALL of them to all-1 bits (zero separation!).
        // Orthogonal FWHT in RaBitQ spreads energy and separates the true nearest neighbor.
        let dim = 64usize;
        let mut plain = BinaryIndex::new(dim, SimdCaps::NONE).unwrap();
        let mut rabitq = RaBitQIndex::new(dim, SimdCaps::NONE).unwrap();

        let make_pos = |spike: usize| {
            let mut v = vec![0.05f32; dim];
            v[spike] = 0.95;
            let n = sqrt_f64(v.iter().map(|&x| f64::from(x) * f64::from(x)).sum()) as f32;
            for x in &mut v {
                *x /= n;
            }
            v
        };

        for id in 0..8usize {
            let v = make_pos(id);
            plain.insert(id as u64, &v).unwrap();
            rabitq.insert(id as u64, &v).unwrap();
        }
        let query = make_pos(5);
        // Unrotated BQ collapses all 8 positive-orthant vectors to bit-vector 0xffff... -> picks id 0.
        assert_eq!(plain.search_hamming(&query, 1)[0].id, 0);
        // RaBitQ recovers the exact spiked target id 5 with 1-bit codes!
        assert_eq!(rabitq.search(&query, 1, 1)[0].id, 5);
    }
}
