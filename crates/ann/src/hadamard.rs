// SPDX-License-Identifier: AGPL-3.0-only

//! `#![no_std]` Walsh-Hadamard + Sign-Flip (`WH-D`) orthogonal pre-rotation and
//! popcount-shell Hamming interval pruning (`HammingShellIndex`) for 1-bit Binary
//! Quantization (`BinaryIndex`).

use alloc::vec;
use alloc::vec::Vec;

/// Deterministic SplitMix64 mixer (`no_std`, zero entropy) producing repeatable `+-1` sign masks.
#[inline]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Deterministic `WH-D` (`H_k * diag(+-1) / sqrt(2^k)`) orthogonal pre-rotator (`no_std` + `alloc`).
///
/// Stays strictly inside Morgenstern's `|c| <= 1` orthogonal butterfly regime to preserve
/// inner products (`<H D x, H D y> = <x, y>`) while dispersing anisotropic outlier channels
/// evenly across all `D` coordinates prior to 1-bit sign quantization.
pub struct WhdRotator {
    dim: usize,
    log2_dim: u32,
    sign_words: Vec<u64>,
    inv_sqrt_dim: f32,
}

impl WhdRotator {
    /// Creates a deterministic `WH-D` rotator for power-of-two dimension `dim = 2^k`.
    pub fn new(dim: usize, seed: u64) -> Option<Self> {
        if dim == 0 || !dim.is_power_of_two() {
            return None;
        }
        let log2_dim = dim.trailing_zeros();
        let nwords = dim.div_ceil(64);
        let mut sign_words = Vec::with_capacity(nwords);
        let mut st = seed;
        for _ in 0..nwords {
            st = splitmix64(st);
            sign_words.push(st);
        }
        let half_shift = 1.0f32 / ((1u64 << (log2_dim / 2)) as f32);
        let inv_sqrt_dim = if (log2_dim & 1) == 0 {
            half_shift
        } else {
            half_shift * core::f32::consts::FRAC_1_SQRT_2
        };
        Some(Self {
            dim,
            log2_dim,
            sign_words,
            inv_sqrt_dim,
        })
    }

    #[inline]
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Applies `WH-D` orthogonal butterfly rotation in-place.
    pub fn rotate_butterfly_in_place(&self, v: &mut [f32]) {
        assert_eq!(v.len(), self.dim);
        for (i, val) in v.iter_mut().enumerate() {
            if ((self.sign_words[i >> 6] >> (i & 63)) & 1) != 0 {
                *val = -*val;
            }
        }
        for bit in 0..self.log2_dim {
            let stride = 1usize << bit;
            for base in (0..self.dim).step_by(stride << 1) {
                for off in 0..stride {
                    let a = v[base + off];
                    let b = v[base + off + stride];
                    v[base + off] = a + b;
                    v[base + off + stride] = a - b;
                }
            }
        }
        for val in v.iter_mut() {
            *val *= self.inv_sqrt_dim;
        }
    }
}

/// Popcount-shell index partitioning bit-packed vectors by exact Hamming weight `0..=dim`
/// (Alman Section 4 Hamming-weight interval decomposition) and applying the triangle inequality
/// `|popcount(q) - popcount(x)| <= d_H(q, x)` to prune candidates outside `max_radius` in `O(1)`
/// offset lookup before running full bitvector `XOR + POPCNT`.
pub struct HammingShellIndex {
    dim: usize,
    words: usize,
    bits: Vec<u64>,
    shell_offsets: Vec<usize>,
    sorted_slots: Vec<u32>,
}

impl HammingShellIndex {
    pub fn build(dim: usize, vectors_bits: &[u64]) -> Self {
        let words = dim.div_ceil(64);
        let n = vectors_bits.len().checked_div(words).unwrap_or(0);
        let mut counts = vec![0usize; dim + 2];
        let mut weights = Vec::with_capacity(n);
        for slot in 0..n {
            let slice = &vectors_bits[slot * words..(slot + 1) * words];
            let w: usize = slice.iter().map(|x| x.count_ones() as usize).sum();
            let w_clamped = w.min(dim);
            weights.push(w_clamped);
            counts[w_clamped + 1] += 1;
        }
        for i in 1..counts.len() {
            counts[i] += counts[i - 1];
        }
        let shell_offsets = counts.clone();
        let mut cursor = counts;
        let mut sorted_slots = vec![0u32; n];
        for (slot, &w) in weights.iter().enumerate() {
            let pos = cursor[w];
            sorted_slots[pos] = slot as u32;
            cursor[w] += 1;
        }
        Self {
            dim,
            words,
            bits: vectors_bits.to_vec(),
            shell_offsets,
            sorted_slots,
        }
    }

    #[inline]
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Counts all indexed binary vectors within Hamming distance `<= max_radius` of `query_bits`,
    /// returning `(exact_hits, candidates_inspected)`.
    pub fn count_within_radius(&self, query_bits: &[u64], max_radius: u32) -> (usize, usize) {
        assert_eq!(query_bits.len(), self.words);
        let wq: usize = query_bits.iter().map(|x| x.count_ones() as usize).sum();
        let r = max_radius as usize;
        let lo = wq.saturating_sub(r).min(self.dim);
        let hi = (wq + r).min(self.dim);
        let start = self.shell_offsets[lo];
        let end = self.shell_offsets[hi + 1];
        let mut hits = 0usize;
        for &slot_u32 in &self.sorted_slots[start..end] {
            let slot = slot_u32 as usize;
            let code = &self.bits[slot * self.words..(slot + 1) * self.words];
            let mut dist = 0u32;
            for (&a, &b) in query_bits.iter().zip(code.iter()) {
                dist += (a ^ b).count_ones();
            }
            if dist <= max_radius {
                hits += 1;
            }
        }
        (hits, end - start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quant::binary::{quantize_binary, words_for_dim};

    #[test]
    fn whd_rotator_preserves_inner_products() {
        let rot = WhdRotator::new(64, 0x1234_5678_9ABC_DEF0).unwrap();
        let mut a: Vec<f32> = (0..64).map(|i| (i as f32) * 0.1 - 3.0).collect();
        let mut b: Vec<f32> = (0..64).map(|i| ((i * 7 % 19) as f32) - 9.0).collect();
        let dot_before: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
        rot.rotate_butterfly_in_place(&mut a);
        rot.rotate_butterfly_in_place(&mut b);
        let dot_after: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
        assert!((dot_before - dot_after).abs() < 1e-3);
    }

    #[test]
    fn hamming_shell_index_matches_linear_scan_with_pruning() {
        let dim = 128usize;
        let words = words_for_dim(dim);
        let n = 512usize;
        let mut all_bits = vec![0u64; n * words];
        let mut vec_buf = vec![0.0f32; dim];
        let mut st = 0xCAFE_F00D_1234_5678u64;
        for slot in 0..n {
            let bias = ((slot % 9) as f32 - 4.0) * 0.25;
            for v in &mut vec_buf {
                st = splitmix64(st);
                *v = ((st >> 40) as f32 / ((1u32 << 23) as f32)) - 1.0 + bias;
            }
            quantize_binary(&vec_buf, &mut all_bits[slot * words..(slot + 1) * words]);
        }
        let idx = HammingShellIndex::build(dim, &all_bits);
        let mut q_bits = vec![0u64; words];
        for v in &mut vec_buf {
            st = splitmix64(st);
            *v = ((st >> 40) as f32 / ((1u32 << 23) as f32)) - 1.5;
        }
        quantize_binary(&vec_buf, &mut q_bits);

        let radius = 42u32;
        let mut expected_hits = 0usize;
        for slot in 0..n {
            let code = &all_bits[slot * words..(slot + 1) * words];
            let d: u32 = q_bits
                .iter()
                .zip(code.iter())
                .map(|(&a, &b)| (a ^ b).count_ones())
                .sum();
            if d <= radius {
                expected_hits += 1;
            }
        }
        let (hits, candidates) = idx.count_within_radius(&q_bits, radius);
        assert_eq!(hits, expected_hits);
        assert!(candidates < n);
    }
}
