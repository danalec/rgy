// SPDX-License-Identifier: AGPL-3.0-only

//! 1-bit Binary Quantization (sign bit per dimension + hardware POPCNT Hamming)
//! and asymmetric `int8 × 1-bit` inner-product scoring.
//!
//! Each dimension `i` maps `v[i] >= 0` to bit `1` and `v[i] < 0` to bit `0`,
//! packed little-endian into 64-bit words (`words_for_dim(dim)` words per vector).

/// Number of `u64` words needed to hold `dim` sign bits.
pub const fn words_for_dim(dim: usize) -> usize {
    dim.div_ceil(64)
}

/// Pack `f32` signs (`v[i] >= 0.0`) into `out`, clearing unused tail bits.
pub fn quantize_binary(vec: &[f32], out: &mut [u64]) {
    let words = words_for_dim(vec.len());
    let limit = words.min(out.len());
    for slot in out.iter_mut().take(limit) {
        *slot = 0;
    }
    for (i, &v) in vec.iter().enumerate() {
        let word = i / 64;
        if word >= limit {
            break;
        }
        if v >= 0.0 {
            out[word] |= 1u64 << (i % 64);
        }
    }
}

/// Pack `i8` signs (`v[i] >= 0`) into `out`, clearing unused tail bits.
pub fn quantize_binary_i8(vec: &[i8], out: &mut [u64]) {
    let words = words_for_dim(vec.len());
    let limit = words.min(out.len());
    for slot in out.iter_mut().take(limit) {
        *slot = 0;
    }
    for (i, &v) in vec.iter().enumerate() {
        let word = i / 64;
        if word >= limit {
            break;
        }
        if v >= 0 {
            out[word] |= 1u64 << (i % 64);
        }
    }
}

/// Hamming distance over bit-packed vectors (`XOR` + `POPCNT`).
#[inline]
pub fn hamming_distance(a: &[u64], b: &[u64]) -> u32 {
    let mut dist = 0u32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dist += (x ^ y).count_ones();
    }
    dist
}

/// Normalized cosine-proxy similarity in Q16.16 from Hamming distance:
/// `(dim - 2 * h) * 65536 / dim`, mapping exact match (`h = 0`) to `65536` (`+1.0`)
/// and exact opposite (`h = dim`) to `-65536` (`-1.0`).
#[inline]
pub fn hamming_similarity_q16(a: &[u64], b: &[u64], dim: usize) -> i32 {
    if dim == 0 {
        return 0;
    }
    let h = i64::from(hamming_distance(a, b));
    let d = dim as i64;
    let sim = (d - 2 * h).saturating_mul(65_536) / d;
    sim.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Precomputed 256-entry per-byte LUT for fast asymmetric `int8 × 1-bit` inner products.
pub(crate) fn build_asymmetric_lut(query_i8: &[i8], words: usize) -> alloc::vec::Vec<[i16; 256]> {
    let n_bytes = words * 8;
    let mut tables = alloc::vec![[0i16; 256]; n_bytes];
    for (byte_idx, table) in tables.iter_mut().enumerate() {
        let dim_base = byte_idx * 8;
        if dim_base >= query_i8.len() {
            break;
        }
        let end = (dim_base + 8).min(query_i8.len());
        let active = end - dim_base;
        let mut qs = [0i16; 8];
        for k in 0..active {
            qs[k] = i16::from(query_i8[dim_base + k]);
        }
        for (pat, slot) in table.iter_mut().enumerate() {
            let mut sum = 0i16;
            for (k, &q) in qs[..active].iter().enumerate() {
                let sign = ((pat >> k) & 1) as i16 * 2 - 1;
                sum += sign * q;
            }
            *slot = sum;
        }
    }
    tables
}

/// Evaluate an asymmetric `int8 × 1-bit` inner product using a prebuilt byte LUT.
#[inline]
pub(crate) fn asymmetric_dot_lut(tables: &[[i16; 256]], doc_bits: &[u64]) -> i64 {
    let mut acc = 0i64;
    let mut byte_idx = 0usize;
    for &word in doc_bits {
        let bytes = word.to_le_bytes();
        for &b in &bytes {
            if byte_idx >= tables.len() {
                return acc;
            }
            acc += i64::from(tables[byte_idx][usize::from(b)]);
            byte_idx += 1;
        }
    }
    acc
}

/// Asymmetric inner product between a full-precision `int8` query and a 1-bit document:
/// each bit `1` contributes `+q[i]`, each bit `0` contributes `-q[i]`.
pub fn asymmetric_dot_i8_binary(query_i8: &[i8], doc_bits: &[u64]) -> i64 {
    let mut acc = 0i64;
    for (w_idx, &word) in doc_bits.iter().enumerate() {
        let base = w_idx * 64;
        if base >= query_i8.len() {
            break;
        }
        let end = (base + 64).min(query_i8.len());
        let mut w = word;
        for &q in &query_i8[base..end] {
            // Branchless: bit 0 -> -1, bit 1 -> +1.
            let sign = ((w & 1) as i64) * 2 - 1;
            acc += sign * i64::from(q);
            w >>= 1;
        }
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn pack_and_hamming_handle_exact_and_unaligned_dims() {
        for dim in [63usize, 64, 65, 256, 384] {
            let words = words_for_dim(dim);
            let pos = vec![0.5f32; dim];
            let neg = vec![-0.5f32; dim];
            let mut bp = vec![0u64; words];
            let mut bn = vec![0u64; words];
            quantize_binary(&pos, &mut bp);
            quantize_binary(&neg, &mut bn);

            assert_eq!(hamming_distance(&bp, &bp), 0);
            assert_eq!(hamming_distance(&bn, &bn), 0);
            assert_eq!(hamming_distance(&bp, &bn), dim as u32);
            assert_eq!(hamming_similarity_q16(&bp, &bp, dim), 65_536);
            assert_eq!(hamming_similarity_q16(&bp, &bn, dim), -65_536);
        }
    }

    #[test]
    fn i8_quantize_matches_f32_quantize_and_asymmetric_dot_ranks_signs() {
        let q = [10i8, -20, 30, -40, 50, -60, 70, -80];
        let same = [0.1f32, -0.2, 0.3, -0.4, 0.5, -0.6, 0.7, -0.8];
        let opp: alloc::vec::Vec<f32> = same.iter().map(|x| -x).collect();

        let mut b_same = [0u64; 1];
        let mut b_same_i8 = [0u64; 1];
        let mut b_opp = [0u64; 1];
        quantize_binary(&same, &mut b_same);
        quantize_binary_i8(&q, &mut b_same_i8);
        quantize_binary(&opp, &mut b_opp);
        assert_eq!(b_same, b_same_i8);

        let d_pos = asymmetric_dot_i8_binary(&q, &b_same);
        let d_neg = asymmetric_dot_i8_binary(&q, &b_opp);
        assert_eq!(d_pos, 10 + 20 + 30 + 40 + 50 + 60 + 70 + 80);
        assert_eq!(d_neg, -d_pos);
    }
}
