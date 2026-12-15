// SPDX-License-Identifier: Apache-2.0

//! Bit-packed 1-bit Binary Quantization index with optional Stage-2 exact `int8`
//! SIMD rescoring (`#! [no_std]` + `alloc`).

use alloc::collections::{BTreeMap, BinaryHeap};
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use rgy_core::traits::{AnnHit, VectorId};

use crate::AnnError;
use crate::quant::binary::{
    asymmetric_dot_lut, build_asymmetric_lut, quantize_binary, words_for_dim,
};
use crate::quant::distance::{HammingKernel, SimdCaps, select_dot_raw, select_hamming};
use crate::quant::{ScaleQ16, quantize_global, scalar};

const MAGIC: &[u8; 4] = b"RGBQ";
const VERSION: u32 = 1;

/// Flat contiguous 1-bit quantized vector index with optional Stage-2 `int8` codes.
pub struct BinaryIndex {
    dim: usize,
    words: usize,
    ids: Vec<VectorId>,
    id_to_slot: Option<BTreeMap<VectorId, usize>>,
    bits: Vec<u64>,
    i8_codes: Option<Vec<i8>>,
    caps: SimdCaps,
    hamming_kernel: HammingKernel,
}

impl BinaryIndex {
    /// Construct a pure 1-bit binary index (1 bit/dim; 32x smaller than `f32`).
    pub fn new(dim: usize, caps: SimdCaps) -> Result<Self, AnnError> {
        Self::build(dim, false, caps)
    }

    /// Construct a 1-bit binary index paired with quantized `int8` vectors for Stage-2 rescoring.
    pub fn with_rescore(dim: usize, caps: SimdCaps) -> Result<Self, AnnError> {
        Self::build(dim, true, caps)
    }

    fn build(dim: usize, keep_i8: bool, caps: SimdCaps) -> Result<Self, AnnError> {
        if dim == 0 || dim > usize::from(u16::MAX) {
            return Err(AnnError::InvalidConfig(
                "binary index dimension must be in 1..=65535",
            ));
        }
        Ok(Self {
            dim,
            words: words_for_dim(dim),
            ids: Vec::new(),
            id_to_slot: Some(BTreeMap::new()),
            bits: Vec::new(),
            i8_codes: keep_i8.then(Vec::new),
            caps,
            hamming_kernel: select_hamming(caps),
        })
    }

    fn ensure_slot_map(&mut self) -> &mut BTreeMap<VectorId, usize> {
        if self.id_to_slot.is_none() {
            let mut map = BTreeMap::new();
            for (slot, &id) in self.ids.iter().enumerate() {
                map.insert(id, slot);
            }
            self.id_to_slot = Some(map);
        }
        self.id_to_slot.as_mut().expect("populated above")
    }

    fn slot_of(&self, id: VectorId) -> Option<usize> {
        match &self.id_to_slot {
            Some(map) => map.get(&id).copied(),
            None => self.ids.iter().position(|&x| x == id),
        }
    }

    /// Update runtime SIMD capabilities (e.g., after opening from disk).
    pub fn set_caps(&mut self, caps: SimdCaps) {
        self.caps = caps;
        self.hamming_kernel = select_hamming(caps);
    }

    /// Discard Stage-2 `int8` rescore codes to save `dim` bytes per vector while keeping 1-bit Hamming retrieval active.
    pub fn drop_rescore_codes(&mut self) {
        self.i8_codes = None;
    }

    /// Look up the exact `int8` score for `id` when `int8` codes are retained (or 1-bit Hamming proxy).
    pub fn score_of(&self, query: &[f32], id: VectorId) -> Option<i32> {
        let slot = self.slot_of(id)?;
        if query.len() != self.dim {
            return None;
        }
        if let Some(codes) = self.i8_codes.as_ref() {
            let mut q_i8 = vec![0i8; self.dim];
            quantize_global(query, ScaleQ16::NORMALISED, &mut q_i8);
            let dot_fn = select_dot_raw(self.caps);
            let step = i64::from(ScaleQ16::NORMALISED.raw());
            let d_off = slot * self.dim;
            let acc = dot_fn(&q_i8, &codes[d_off..d_off + self.dim]);
            return Some(scalar::rescale_q16(acc, step, step));
        }
        let mut q_bits = vec![0u64; self.words];
        quantize_binary(query, &mut q_bits);
        let off = slot * self.words;
        let h = i64::from((self.hamming_kernel)(
            &q_bits,
            &self.bits[off..off + self.words],
        ));
        let d = self.dim as i64;
        Some(
            ((d - 2 * h).saturating_mul(65_536) / d).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                as i32,
        )
    }

    /// Vector dimension.
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Number of stored vectors.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether the index holds no vectors.
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Bytes occupied solely by 1-bit quantized sign payloads (`len * words * 8`).
    pub fn binary_bytes(&self) -> usize {
        self.bits.len() * core::mem::size_of::<u64>()
    }

    /// Total payload bytes across ids, bit-packed vectors, and optional `int8` rescore codes.
    pub fn total_bytes(&self) -> usize {
        self.ids.len() * core::mem::size_of::<VectorId>()
            + self.binary_bytes()
            + self.i8_codes.as_ref().map_or(0, Vec::len)
    }

    /// Insert one vector with its external id.
    pub fn insert(&mut self, id: VectorId, vector: &[f32]) -> Result<(), AnnError> {
        if vector.len() != self.dim {
            return Err(AnnError::DimensionMismatch {
                expected: self.dim as u16,
                found: vector.len(),
            });
        }
        let vec_slot = self.ids.len();
        {
            let map = self.ensure_slot_map();
            if map.contains_key(&id) {
                return Err(AnnError::DuplicateId);
            }
            map.insert(id, vec_slot);
        }
        self.ids.push(id);
        let start = self.bits.len();
        self.bits.resize(start + self.words, 0);
        quantize_binary(vector, &mut self.bits[start..start + self.words]);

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

    /// Remove `id` in O(log N) via swap-remove, keeping contiguous storage intact.
    pub fn delete(&mut self, id: VectorId) -> bool {
        let Some(slot) = self.ensure_slot_map().remove(&id) else {
            return false;
        };
        let last = self.ids.len() - 1;
        self.ids.swap_remove(slot);
        if slot != last {
            let moved_id = self.ids[slot];
            self.ensure_slot_map().insert(moved_id, slot);
            let w = self.words;
            let src_b = last * w;
            let dst_b = slot * w;
            self.bits.copy_within(src_b..src_b + w, dst_b);
            if let Some(codes) = self.i8_codes.as_mut() {
                let d = self.dim;
                let src_c = last * d;
                let dst_c = slot * d;
                codes.copy_within(src_c..src_c + d, dst_c);
            }
        }
        self.bits.truncate(last * self.words);
        if let Some(codes) = self.i8_codes.as_mut() {
            codes.truncate(last * self.dim);
        }
        true
    }

    /// Merge all non-duplicate vectors from `other` into `self`.
    pub fn append(&mut self, other: &Self) -> Result<(), AnnError> {
        if self.dim != other.dim {
            return Err(AnnError::DimensionMismatch {
                expected: self.dim as u16,
                found: other.dim,
            });
        }
        if other.ids.is_empty() {
            return Ok(());
        }
        if other.i8_codes.is_none() {
            self.i8_codes = None;
        }
        self.ids.reserve(other.ids.len());
        self.bits.reserve(other.ids.len() * self.words);
        if let Some(dst) = self.i8_codes.as_mut() {
            dst.reserve(other.ids.len() * self.dim);
        }
        self.ensure_slot_map();
        for (src_slot, &id) in other.ids.iter().enumerate() {
            if self.slot_of(id).is_some() {
                continue;
            }
            let dst_slot = self.ids.len();
            self.ids.push(id);
            self.ensure_slot_map().insert(id, dst_slot);
            let b_off = src_slot * self.words;
            self.bits
                .extend_from_slice(&other.bits[b_off..b_off + self.words]);
            if let (Some(dst), Some(src)) = (self.i8_codes.as_mut(), other.i8_codes.as_ref()) {
                let c_off = src_slot * self.dim;
                dst.extend_from_slice(&src[c_off..c_off + self.dim]);
            }
        }
        Ok(())
    }

    /// Pure 1-bit symmetric Hamming search using hardware `POPCNT` (`XOR` + `count_ones`).
    pub fn search_hamming(&self, query: &[f32], k: usize) -> Vec<AnnHit> {
        if query.len() != self.dim || k == 0 || self.ids.is_empty() {
            return Vec::new();
        }
        let mut q_bits = vec![0u64; self.words];
        quantize_binary(query, &mut q_bits);

        let top = select_top_hamming(
            &self.bits,
            &self.ids,
            self.words,
            &q_bits,
            self.caps,
            self.hamming_kernel,
            k,
        );
        let d = self.dim as i64;
        let mut scored: Vec<(i32, VectorId)> = Vec::with_capacity(top.len());
        for (h, slot) in top {
            let sim = ((d - 2 * i64::from(h)).saturating_mul(65_536) / d)
                .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            scored.push((sim, self.ids[slot]));
        }
        top_k_hits(scored, k)
    }

    /// Asymmetric 1-bit search keeping query in `int8` and documents in 1-bit sign form.
    pub fn search_asymmetric(&self, query: &[f32], k: usize) -> Vec<AnnHit> {
        if query.len() != self.dim || k == 0 || self.ids.is_empty() {
            return Vec::new();
        }
        let mut q_i8 = vec![0i8; self.dim];
        quantize_global(query, ScaleQ16::NORMALISED, &mut q_i8);
        let step = i64::from(ScaleQ16::NORMALISED.raw());
        let tables = build_asymmetric_lut(&q_i8, self.words);

        let mut scored: Vec<(i32, VectorId)> = Vec::with_capacity(self.ids.len());
        for (slot, &id) in self.ids.iter().enumerate() {
            let off = slot * self.words;
            let raw = asymmetric_dot_lut(&tables, &self.bits[off..off + self.words]);
            // Binary doc components are unit sign +-1 in Q0, so rescale by query step only.
            let q16 = ((raw * step) >> 4).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            scored.push((q16, id));
        }
        top_k_hits(scored, k)
    }

    /// Two-stage retrieval: Stage-1 1-bit Hamming shortlist of `k * oversample`,
    /// Stage-2 exact `int8` SIMD rescore (falls back to Hamming when `int8` codes are absent).
    pub fn search_rescore(&self, query: &[f32], k: usize, oversample: usize) -> Vec<AnnHit> {
        if query.len() != self.dim || k == 0 || self.ids.is_empty() {
            return Vec::new();
        }
        let Some(codes) = self.i8_codes.as_ref() else {
            return self.search_hamming(query, k);
        };

        let mut q_bits = vec![0u64; self.words];
        quantize_binary(query, &mut q_bits);

        let shortlist_cap = k.saturating_mul(oversample.max(1)).min(self.ids.len());
        let stage1 = select_top_hamming(
            &self.bits,
            &self.ids,
            self.words,
            &q_bits,
            self.caps,
            self.hamming_kernel,
            shortlist_cap,
        );

        let mut q_i8 = vec![0i8; self.dim];
        quantize_global(query, ScaleQ16::NORMALISED, &mut q_i8);
        let dot_fn = select_dot_raw(self.caps);
        let step = i64::from(ScaleQ16::NORMALISED.raw());

        let mut reranked: Vec<(i32, VectorId)> = Vec::with_capacity(stage1.len());
        for (_, slot) in stage1 {
            let d_off = slot * self.dim;
            let acc = dot_fn(&q_i8, &codes[d_off..d_off + self.dim]);
            let score_q16 = scalar::rescale_q16(acc, step, step);
            reranked.push((score_q16, self.ids[slot]));
        }
        top_k_hits(reranked, k)
    }

    /// Encode this index into deterministic little-endian bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let has_i8 = u32::from(self.i8_codes.is_some());
        let mut out = Vec::with_capacity(20 + self.total_bytes());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(self.dim as u32).to_le_bytes());
        out.extend_from_slice(&(self.ids.len() as u32).to_le_bytes());
        out.extend_from_slice(&has_i8.to_le_bytes());
        for &id in &self.ids {
            out.extend_from_slice(&id.to_le_bytes());
        }
        for &w in &self.bits {
            out.extend_from_slice(&w.to_le_bytes());
        }
        if let Some(codes) = self.i8_codes.as_ref() {
            for &c in codes {
                out.push(c as u8);
            }
        }
        out
    }

    /// Decode a previously serialized [`BinaryIndex`].
    pub fn from_bytes(bytes: &[u8], caps: SimdCaps) -> Result<Self, AnnError> {
        if bytes.len() < 20 || &bytes[..4] != MAGIC {
            return Err(AnnError::InvalidConfig("invalid binary index header"));
        }
        let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if version != VERSION {
            return Err(AnnError::InvalidConfig("unsupported binary index version"));
        }
        let dim = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let count = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        let has_i8 = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) != 0;
        if dim == 0 || dim > usize::from(u16::MAX) {
            return Err(AnnError::InvalidConfig("invalid binary index dimension"));
        }
        let words = words_for_dim(dim);
        let id_bytes = count
            .checked_mul(8)
            .ok_or(AnnError::InvalidConfig("binary index count overflow"))?;
        let bit_bytes = count
            .checked_mul(words)
            .and_then(|w| w.checked_mul(8))
            .ok_or(AnnError::InvalidConfig("binary index bit size overflow"))?;
        let i8_bytes = if has_i8 {
            count
                .checked_mul(dim)
                .ok_or(AnnError::InvalidConfig("binary index i8 size overflow"))?
        } else {
            0
        };
        let expected = 20usize
            .checked_add(id_bytes)
            .and_then(|n| n.checked_add(bit_bytes))
            .and_then(|n| n.checked_add(i8_bytes))
            .ok_or(AnnError::InvalidConfig("binary index length overflow"))?;
        if bytes.len() != expected {
            return Err(AnnError::InvalidConfig("truncated or corrupt binary index"));
        }

        let mut at = 20usize;
        let mut ids = Vec::with_capacity(count);
        for _ in 0..count {
            let id = u64::from_le_bytes([
                bytes[at],
                bytes[at + 1],
                bytes[at + 2],
                bytes[at + 3],
                bytes[at + 4],
                bytes[at + 5],
                bytes[at + 6],
                bytes[at + 7],
            ]);
            ids.push(id);
            at += 8;
        }
        let mut bits = Vec::with_capacity(count * words);
        for _ in 0..(count * words) {
            bits.push(u64::from_le_bytes([
                bytes[at],
                bytes[at + 1],
                bytes[at + 2],
                bytes[at + 3],
                bytes[at + 4],
                bytes[at + 5],
                bytes[at + 6],
                bytes[at + 7],
            ]));
            at += 8;
        }
        let i8_codes = if has_i8 {
            Some(bytes[at..at + i8_bytes].iter().map(|&b| b as i8).collect())
        } else {
            None
        };

        Ok(Self {
            dim,
            words,
            ids,
            id_to_slot: None,
            bits,
            i8_codes,
            caps,
            hamming_kernel: select_hamming(caps),
        })
    }
}

/// Candidate in a bounded Stage-1 max-heap: largest Hamming distance (`h`), or
/// equal `h` with largest external `id`, sits at the top for O(1) eviction.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Stage1Cand {
    h: u32,
    id: VectorId,
    slot: usize,
}

impl Ord for Stage1Cand {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.h.cmp(&other.h).then_with(|| self.id.cmp(&other.id))
    }
}

impl PartialOrd for Stage1Cand {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Select the `cap` smallest raw Hamming distances `(h, slot)` without dividing
/// per vector and without an `O(N)` heap allocation when `cap * 4 < N`.
fn select_top_hamming(
    bits: &[u64],
    ids: &[VectorId],
    words: usize,
    q_bits: &[u64],
    caps: SimdCaps,
    hamming_kernel: HammingKernel,
    cap: usize,
) -> Vec<(u32, usize)> {
    let n = ids.len();
    let keep = cap.min(n);
    if keep == 0 {
        return Vec::new();
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
    if caps.avx512vpopcntdq && words == 6 {
        // SAFETY: `caps.avx512vpopcntdq` guarantees `avx512f + avx512vl + avx512vpopcntdq` and `words == 6` bounds are checked.
        return unsafe { select_top_hamming_vpopcntdq6(bits, ids, q_bits, keep) };
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
    if caps.avx512vpopcntdq && words == 4 {
        // SAFETY: `caps.avx512vpopcntdq` guarantees `avx512f + avx512vl + avx512vpopcntdq` and `words == 4` bounds are checked.
        return unsafe { select_top_hamming_vpopcntdq4(bits, ids, q_bits, keep) };
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
    if caps.popcnt && words == 6 {
        // SAFETY: `caps.popcnt` guarantees hardware `POPCNT` and `words == 6` bounds are checked.
        return unsafe { select_top_hamming_popcnt6(bits, ids, q_bits, keep) };
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
    if caps.popcnt && words == 4 {
        // SAFETY: `caps.popcnt` guarantees hardware `POPCNT` and `words == 4` bounds are checked.
        return unsafe { select_top_hamming_popcnt4(bits, ids, q_bits, keep) };
    }
    let _ = caps;
    select_top_hamming_generic(bits, ids, words, q_bits, hamming_kernel, keep)
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
#[target_feature(enable = "avx512f,avx512vl,avx512vpopcntdq")]
unsafe fn select_top_hamming_vpopcntdq4(
    bits: &[u64],
    ids: &[VectorId],
    q_bits: &[u64],
    keep: usize,
) -> Vec<(u32, usize)> {
    use core::arch::x86_64::*;
    let n = ids.len();
    let qv = unsafe { _mm256_loadu_si256(q_bits.as_ptr() as *const __m256i) };
    let qv512 = _mm512_broadcast_i64x4(qv);
    if keep.saturating_mul(4) < n {
        let mut heap: BinaryHeap<Stage1Cand> = BinaryHeap::with_capacity(keep);
        let mut worst_h = u32::MAX;
        let mut slot = 0usize;
        while slot + 2 <= n {
            let off = slot * 4;
            let vv = unsafe { _mm512_loadu_si512(bits.as_ptr().add(off) as *const _) };
            let cnt = _mm512_popcnt_epi64(_mm512_xor_si512(vv, qv512));
            let mut lanes = [0u64; 8];
            unsafe { _mm512_storeu_si512(lanes.as_mut_ptr() as *mut _, cnt) };
            let h0 = (lanes[0] + lanes[1] + lanes[2] + lanes[3]) as u32;
            let h1 = (lanes[4] + lanes[5] + lanes[6] + lanes[7]) as u32;
            for (d, h) in [(0usize, h0), (1usize, h1)] {
                if heap.len() < keep {
                    let s = slot + d;
                    heap.push(Stage1Cand {
                        h,
                        id: ids[s],
                        slot: s,
                    });
                    if heap.len() == keep {
                        worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                    }
                } else if h <= worst_h {
                    let s = slot + d;
                    let cand = Stage1Cand {
                        h,
                        id: ids[s],
                        slot: s,
                    };
                    if let Some(&worst) = heap.peek()
                        && cand < worst
                    {
                        *heap.peek_mut().expect("non-empty") = cand;
                        worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                    }
                }
            }
            slot += 2;
        }
        while slot < n {
            let off = slot * 4;
            let v = unsafe { _mm256_loadu_si256(bits.as_ptr().add(off) as *const __m256i) };
            let cnt = _mm256_popcnt_epi64(_mm256_xor_si256(v, qv));
            let mut lanes = [0u64; 4];
            unsafe { _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, cnt) };
            let h = (lanes[0] + lanes[1] + lanes[2] + lanes[3]) as u32;
            if heap.len() < keep {
                heap.push(Stage1Cand {
                    h,
                    id: ids[slot],
                    slot,
                });
                if heap.len() == keep {
                    worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                }
            } else if h <= worst_h {
                let cand = Stage1Cand {
                    h,
                    id: ids[slot],
                    slot,
                };
                if let Some(&worst) = heap.peek()
                    && cand < worst
                {
                    *heap.peek_mut().expect("non-empty") = cand;
                    worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                }
            }
            slot += 1;
        }
        return heap.into_iter().map(|c| (c.h, c.slot)).collect();
    }
    let mut stage1: Vec<(u32, usize)> = Vec::with_capacity(n);
    for slot in 0..n {
        let v = unsafe { _mm256_loadu_si256(bits.as_ptr().add(slot * 4) as *const __m256i) };
        let cnt = _mm256_popcnt_epi64(_mm256_xor_si256(v, qv));
        let mut lanes = [0u64; 4];
        unsafe { _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, cnt) };
        let h = (lanes[0] + lanes[1] + lanes[2] + lanes[3]) as u32;
        stage1.push((h, slot));
    }
    if keep < n {
        stage1.select_nth_unstable_by(keep - 1, |a, b| a.0.cmp(&b.0).then(ids[a.1].cmp(&ids[b.1])));
        stage1.truncate(keep);
    }
    stage1
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
#[target_feature(enable = "avx512f,avx512vl,avx512vpopcntdq")]
unsafe fn select_top_hamming_vpopcntdq6(
    bits: &[u64],
    ids: &[VectorId],
    q_bits: &[u64],
    keep: usize,
) -> Vec<(u32, usize)> {
    use core::arch::x86_64::*;
    let n = ids.len();
    let q03 = unsafe { _mm256_loadu_si256(q_bits.as_ptr() as *const __m256i) };
    let q4 = q_bits[4];
    let q5 = q_bits[5];
    if keep.saturating_mul(4) < n {
        let mut heap: BinaryHeap<Stage1Cand> = BinaryHeap::with_capacity(keep);
        let mut worst_h = u32::MAX;
        for (slot, &id) in ids.iter().enumerate().take(n) {
            let row = unsafe { bits.get_unchecked(slot * 6..slot * 6 + 6) };
            let v03 = unsafe { _mm256_loadu_si256(row.as_ptr() as *const __m256i) };
            let cnt = _mm256_popcnt_epi64(_mm256_xor_si256(v03, q03));
            let mut lanes = [0u64; 4];
            unsafe { _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, cnt) };
            let h = (lanes[0] + lanes[1] + lanes[2] + lanes[3]) as u32
                + (q4 ^ row[4]).count_ones()
                + (q5 ^ row[5]).count_ones();
            if heap.len() < keep {
                heap.push(Stage1Cand { h, id, slot });
                if heap.len() == keep {
                    worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                }
            } else if h <= worst_h {
                let cand = Stage1Cand { h, id, slot };
                if let Some(&worst) = heap.peek()
                    && cand < worst
                {
                    *heap.peek_mut().expect("non-empty") = cand;
                    worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                }
            }
        }
        return heap.into_iter().map(|c| (c.h, c.slot)).collect();
    }
    let mut stage1: Vec<(u32, usize)> = Vec::with_capacity(n);
    for slot in 0..n {
        let row = &bits[slot * 6..slot * 6 + 6];
        let v03 = unsafe { _mm256_loadu_si256(row.as_ptr() as *const __m256i) };
        let cnt = _mm256_popcnt_epi64(_mm256_xor_si256(v03, q03));
        let mut lanes = [0u64; 4];
        unsafe { _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, cnt) };
        let h = (lanes[0] + lanes[1] + lanes[2] + lanes[3]) as u32
            + (q4 ^ row[4]).count_ones()
            + (q5 ^ row[5]).count_ones();
        stage1.push((h, slot));
    }
    if keep < n {
        stage1.select_nth_unstable_by(keep - 1, |a, b| a.0.cmp(&b.0).then(ids[a.1].cmp(&ids[b.1])));
        stage1.truncate(keep);
    }
    stage1
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
#[target_feature(enable = "popcnt")]
unsafe fn select_top_hamming_popcnt4(
    bits: &[u64],
    ids: &[VectorId],
    q_bits: &[u64],
    keep: usize,
) -> Vec<(u32, usize)> {
    let q0 = q_bits[0];
    let q1 = q_bits[1];
    let q2 = q_bits[2];
    let q3 = q_bits[3];
    let n = ids.len();
    if keep.saturating_mul(4) < n {
        let mut heap: BinaryHeap<Stage1Cand> = BinaryHeap::with_capacity(keep);
        let mut worst_h = u32::MAX;
        for slot in 0..n {
            let row = &bits[slot * 4..slot * 4 + 4];
            let h = (q0 ^ row[0]).count_ones()
                + (q1 ^ row[1]).count_ones()
                + (q2 ^ row[2]).count_ones()
                + (q3 ^ row[3]).count_ones();
            if heap.len() < keep {
                heap.push(Stage1Cand {
                    h,
                    id: ids[slot],
                    slot,
                });
                if heap.len() == keep {
                    worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                }
            } else if h <= worst_h {
                let cand = Stage1Cand {
                    h,
                    id: ids[slot],
                    slot,
                };
                if let Some(&worst) = heap.peek()
                    && cand < worst
                {
                    *heap.peek_mut().expect("non-empty") = cand;
                    worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                }
            }
        }
        return heap.into_iter().map(|c| (c.h, c.slot)).collect();
    }
    let mut stage1: Vec<(u32, usize)> = Vec::with_capacity(n);
    for slot in 0..n {
        let row = &bits[slot * 4..slot * 4 + 4];
        let h = (q0 ^ row[0]).count_ones()
            + (q1 ^ row[1]).count_ones()
            + (q2 ^ row[2]).count_ones()
            + (q3 ^ row[3]).count_ones();
        stage1.push((h, slot));
    }
    if keep < n {
        stage1.select_nth_unstable_by(keep - 1, |a, b| a.0.cmp(&b.0).then(ids[a.1].cmp(&ids[b.1])));
        stage1.truncate(keep);
    }
    stage1
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
#[target_feature(enable = "popcnt")]
unsafe fn select_top_hamming_popcnt6(
    bits: &[u64],
    ids: &[VectorId],
    q_bits: &[u64],
    keep: usize,
) -> Vec<(u32, usize)> {
    let q0 = q_bits[0];
    let q1 = q_bits[1];
    let q2 = q_bits[2];
    let q3 = q_bits[3];
    let q4 = q_bits[4];
    let q5 = q_bits[5];
    let n = ids.len();
    if keep.saturating_mul(4) < n {
        let mut heap: BinaryHeap<Stage1Cand> = BinaryHeap::with_capacity(keep);
        let mut worst_h = u32::MAX;
        for slot in 0..n {
            let row = &bits[slot * 6..slot * 6 + 6];
            let h = (q0 ^ row[0]).count_ones()
                + (q1 ^ row[1]).count_ones()
                + (q2 ^ row[2]).count_ones()
                + (q3 ^ row[3]).count_ones()
                + (q4 ^ row[4]).count_ones()
                + (q5 ^ row[5]).count_ones();
            if heap.len() < keep {
                heap.push(Stage1Cand {
                    h,
                    id: ids[slot],
                    slot,
                });
                if heap.len() == keep {
                    worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                }
            } else if h <= worst_h {
                let cand = Stage1Cand {
                    h,
                    id: ids[slot],
                    slot,
                };
                if let Some(&worst) = heap.peek()
                    && cand < worst
                {
                    *heap.peek_mut().expect("non-empty") = cand;
                    worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                }
            }
        }
        return heap.into_iter().map(|c| (c.h, c.slot)).collect();
    }
    let mut stage1: Vec<(u32, usize)> = Vec::with_capacity(n);
    for slot in 0..n {
        let row = &bits[slot * 6..slot * 6 + 6];
        let h = (q0 ^ row[0]).count_ones()
            + (q1 ^ row[1]).count_ones()
            + (q2 ^ row[2]).count_ones()
            + (q3 ^ row[3]).count_ones()
            + (q4 ^ row[4]).count_ones()
            + (q5 ^ row[5]).count_ones();
        stage1.push((h, slot));
    }
    if keep < n {
        stage1.select_nth_unstable_by(keep - 1, |a, b| a.0.cmp(&b.0).then(ids[a.1].cmp(&ids[b.1])));
        stage1.truncate(keep);
    }
    stage1
}

fn select_top_hamming_generic(
    bits: &[u64],
    ids: &[VectorId],
    words: usize,
    q_bits: &[u64],
    hamming: HammingKernel,
    keep: usize,
) -> Vec<(u32, usize)> {
    let n = ids.len();
    if keep.saturating_mul(4) < n {
        let mut heap: BinaryHeap<Stage1Cand> = BinaryHeap::with_capacity(keep);
        let mut worst_h = u32::MAX;
        for (slot, &id) in ids.iter().enumerate().take(n) {
            let off = slot * words;
            let h = hamming(q_bits, &bits[off..off + words]);
            if heap.len() < keep {
                heap.push(Stage1Cand { h, id, slot });
                if heap.len() == keep {
                    worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                }
            } else if h <= worst_h {
                let cand = Stage1Cand { h, id, slot };
                if let Some(&worst) = heap.peek()
                    && cand < worst
                {
                    *heap.peek_mut().expect("non-empty") = cand;
                    worst_h = heap.peek().map_or(u32::MAX, |w| w.h);
                }
            }
        }
        return heap.into_iter().map(|c| (c.h, c.slot)).collect();
    }
    let mut stage1: Vec<(u32, usize)> = Vec::with_capacity(n);
    for slot in 0..n {
        let off = slot * words;
        let h = hamming(q_bits, &bits[off..off + words]);
        stage1.push((h, slot));
    }
    if keep < n {
        stage1.select_nth_unstable_by(keep - 1, |a, b| a.0.cmp(&b.0).then(ids[a.1].cmp(&ids[b.1])));
        stage1.truncate(keep);
    }
    stage1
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

    #[test]
    fn binary_index_rescore_and_serialization_round_trip() {
        let mut idx = BinaryIndex::with_rescore(8, SimdCaps::NONE).unwrap();
        idx.insert(10, &[0.5, 0.5, 0.5, 0.5, -0.1, -0.1, -0.1, -0.1])
            .unwrap();
        idx.insert(20, &[0.1, 0.9, 0.2, 0.8, -0.1, -0.1, -0.1, -0.1])
            .unwrap();
        idx.insert(30, &[-0.5, -0.5, -0.5, -0.5, 0.5, 0.5, 0.5, 0.5])
            .unwrap();

        let query = [0.05, 0.95, 0.1, 0.9, -0.05, -0.05, -0.05, -0.05];
        let h = idx.search_hamming(&query, 2);
        assert_eq!(h.len(), 2);
        // Ties on 1-bit sign between id 10 and 20 break by id ascending (10 then 20).
        assert_eq!(h[0].id, 10);

        // Asymmetric and int8-rescore distinguish vector magnitude and pick id 20 first!
        let a = idx.search_asymmetric(&query, 2);
        assert_eq!(a[0].id, 10); // all matching signs -> asymmetric compares query weights identically across all-same sign docs
        let r = idx.search_rescore(&query, 2, 4);
        assert_eq!(
            r[0].id, 20,
            "int8 Stage-2 rescore picks exact closest magnitude"
        );

        let bytes = idx.to_bytes();
        let decoded = BinaryIndex::from_bytes(&bytes, SimdCaps::NONE).unwrap();
        assert_eq!(decoded.len(), 3);
        assert_eq!(decoded.dim(), 8);
        assert_eq!(decoded.search_rescore(&query, 2, 4), r);
    }

    #[test]
    fn binary_index_swap_remove_and_drop_rescore_keep_slot_map_consistent() {
        let mut idx = BinaryIndex::with_rescore(8, SimdCaps::NONE).unwrap();
        idx.insert(1, &[1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0])
            .unwrap();
        idx.insert(2, &[-1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0])
            .unwrap();
        idx.insert(3, &[-1.0, -1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0])
            .unwrap();
        assert_eq!(idx.insert(2, &[0.0; 8]).unwrap_err(), AnnError::DuplicateId);

        // Delete middle slot; id 3 swap-moves into slot 1.
        assert!(idx.delete(2));
        assert!(!idx.delete(2));
        assert_eq!(idx.len(), 2);
        assert!(idx.score_of(&[0.0; 8], 2).is_none());
        let q3 = [-1.0, -1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0];
        assert!(idx.score_of(&q3, 3).is_some());

        // Dropping int8 rescore codes keeps Hamming scoring and shrinks serialization.
        let with_i8_len = idx.to_bytes().len();
        idx.drop_rescore_codes();
        let without_i8 = idx.to_bytes();
        assert!(without_i8.len() < with_i8_len);
        let decoded = BinaryIndex::from_bytes(&without_i8, SimdCaps::NONE).unwrap();
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded.search_rescore(&q3, 1, 2)[0].id, 3);
        assert!(decoded.score_of(&q3, 3).is_some());
    }

    #[test]
    fn binary_index_append_merges_and_deduplicates_preserving_rescore_rule() {
        let mut a = BinaryIndex::with_rescore(8, SimdCaps::NONE).unwrap();
        a.insert(1, &[1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0])
            .unwrap();
        let mut b = BinaryIndex::with_rescore(8, SimdCaps::NONE).unwrap();
        b.insert(1, &[-1.0; 8]).unwrap();
        b.insert(2, &[-1.0, 1.0, 0.2, -1.0, -1.0, -1.0, -1.0, -1.0])
            .unwrap();

        a.append(&b).unwrap();
        assert_eq!(a.len(), 2);
        let q1 = [1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0];
        let q2 = [-1.0, 1.0, 0.2, -1.0, -1.0, -1.0, -1.0, -1.0];
        assert_eq!(a.search_rescore(&q1, 1, 2)[0].id, 1);
        assert_eq!(a.search_rescore(&q2, 1, 2)[0].id, 2);

        // Appending a Hamming-only index drops int8 rescore codes while keeping both vectors searchable.
        let mut c = BinaryIndex::new(8, SimdCaps::NONE).unwrap();
        c.insert(3, &[-1.0, -1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0])
            .unwrap();
        a.append(&c).unwrap();
        assert_eq!(a.len(), 3);
        let q3 = [-1.0, -1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0];
        assert_eq!(a.search_hamming(&q3, 1)[0].id, 3);
        let bytes = a.to_bytes();
        let decoded = BinaryIndex::from_bytes(&bytes, SimdCaps::NONE).unwrap();
        assert_eq!(decoded.len(), 3);

        let wrong_dim = BinaryIndex::new(4, SimdCaps::NONE).unwrap();
        assert!(matches!(decoded.len(), 3));
        let mut target = decoded;
        assert!(matches!(
            target.append(&wrong_dim),
            Err(AnnError::DimensionMismatch {
                expected: 8,
                found: 4
            })
        ));
    }
}
