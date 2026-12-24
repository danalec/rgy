// SPDX-License-Identifier: AGPL-3.0-only

//! Tier-3 compressed multi-vector (`ColBERT` / `MaxSim`) index (`#![no_std]` + `alloc`).
//!
//! Combines greedy hierarchical token pooling (`2x..=4x` reduction) with symmetric
//! `int8` token quantization and SIMD `maxsim_i8_with` scoring — achieving `8x..=16x`
//! storage compression over raw `f32` multi-vector embeddings.

use alloc::collections::BTreeSet;
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use rgy_core::traits::{AnnHit, VectorId};

use crate::AnnError;
use crate::quant::distance::{DotFn, SimdCaps, maxsim_i8_with, select_dot};
use crate::quant::{ScaleQ16, quantize_global};

const MAGIC: &[u8; 4] = b"RGYM";
const VERSION: u32 = 1;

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

fn l2_normalize_slice(v: &mut [f32]) {
    let ss: f64 = v.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    if ss > 0.0 {
        let inv = (1.0 / sqrt_f64(ss)) as f32;
        for x in v {
            *x *= inv;
        }
    }
}

/// Greedy adjacent token pooling reducing `n_tokens` by up to `pool_factor` (`>= 1`).
/// Iteratively merges the adjacent token pair with highest dot similarity into their
/// L2-normalized mean vector.
pub fn pool_tokens(tokens: &[f32], n_tokens: usize, dim: usize, pool_factor: usize) -> Vec<f32> {
    if dim == 0 || n_tokens == 0 || tokens.len() < n_tokens * dim {
        return Vec::new();
    }
    let factor = pool_factor.max(1);
    if factor == 1 || n_tokens <= 1 {
        return tokens[..n_tokens * dim].to_vec();
    }
    let target = n_tokens.div_ceil(factor).max(1);
    let mut seq: Vec<Vec<f32>> = (0..n_tokens)
        .map(|i| {
            let mut v = tokens[i * dim..(i + 1) * dim].to_vec();
            l2_normalize_slice(&mut v);
            v
        })
        .collect();

    while seq.len() > target {
        let mut best_idx = 0usize;
        let mut best_sim = f32::NEG_INFINITY;
        for i in 0..seq.len() - 1 {
            let sim: f32 = seq[i].iter().zip(&seq[i + 1]).map(|(a, b)| a * b).sum();
            if sim > best_sim {
                best_sim = sim;
                best_idx = i;
            }
        }
        let next = seq.remove(best_idx + 1);
        for (dst, src) in seq[best_idx].iter_mut().zip(next.iter()) {
            *dst += *src;
        }
        l2_normalize_slice(&mut seq[best_idx]);
    }

    let mut flat = Vec::with_capacity(seq.len() * dim);
    for row in seq {
        flat.extend_from_slice(&row);
    }
    flat
}

#[derive(Clone)]
struct DocEntry {
    id: VectorId,
    token_offset: usize,
    n_tokens: usize,
}

/// Compressed Tier-3 Multi-Vector MaxSim index storing pooled `int8` token sequences.
pub struct MultiVecIndex {
    dim: usize,
    entries: Vec<DocEntry>,
    deleted: BTreeSet<VectorId>,
    codes: Vec<i8>,
    caps: SimdCaps,
    dot_kernel: DotFn,
}

impl MultiVecIndex {
    /// Construct an empty compressed multi-vector index.
    pub fn new(dim: usize, caps: SimdCaps) -> Result<Self, AnnError> {
        if dim == 0 || dim > usize::from(u16::MAX) {
            return Err(AnnError::InvalidConfig(
                "multivec dimension must be in 1..=65535",
            ));
        }
        Ok(Self {
            dim,
            entries: Vec::new(),
            deleted: BTreeSet::new(),
            codes: Vec::new(),
            caps,
            dot_kernel: select_dot(caps),
        })
    }

    /// Vector dimension per token.
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Number of stored document entries (including deleted tombstones).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no entries have been inserted.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Payload bytes occupied by pooled `int8` token vectors.
    pub fn code_bytes(&self) -> usize {
        self.codes.len()
    }

    /// Update runtime SIMD capabilities.
    pub fn set_caps(&mut self, caps: SimdCaps) {
        self.caps = caps;
        self.dot_kernel = select_dot(caps);
    }

    /// Insert a document's token embeddings after applying `pool_factor` compression and `int8` quantization.
    pub fn insert(
        &mut self,
        doc_id: VectorId,
        raw_tokens_f32: &[f32],
        n_tokens: usize,
        pool_factor: usize,
    ) -> Result<(), AnnError> {
        if raw_tokens_f32.len() < n_tokens * self.dim || n_tokens == 0 {
            return Err(AnnError::DimensionMismatch {
                expected: self.dim as u16,
                found: raw_tokens_f32.len(),
            });
        }
        if self
            .entries
            .iter()
            .any(|e| e.id == doc_id && !self.deleted.contains(&doc_id))
        {
            return Err(AnnError::DuplicateId);
        }
        self.deleted.remove(&doc_id);

        let pooled = pool_tokens(raw_tokens_f32, n_tokens, self.dim, pool_factor);
        let pooled_tokens = pooled.len() / self.dim;
        let token_offset = self.codes.len();
        self.codes.resize(token_offset + pooled.len(), 0);
        for t in 0..pooled_tokens {
            let s = t * self.dim;
            quantize_global(
                &pooled[s..s + self.dim],
                ScaleQ16::NORMALISED,
                &mut self.codes[token_offset + s..token_offset + s + self.dim],
            );
        }

        if let Some(existing) = self.entries.iter_mut().find(|e| e.id == doc_id) {
            existing.token_offset = token_offset;
            existing.n_tokens = pooled_tokens;
        } else {
            self.entries.push(DocEntry {
                id: doc_id,
                token_offset,
                n_tokens: pooled_tokens,
            });
        }
        Ok(())
    }

    /// Tombstone-delete a document by id.
    pub fn delete(&mut self, doc_id: VectorId) -> bool {
        if self.entries.iter().any(|e| e.id == doc_id) {
            self.deleted.insert(doc_id)
        } else {
            false
        }
    }

    /// Score one document with compressed `MaxSim` against normalized `query_tokens_f32`.
    pub fn score_doc(
        &self,
        query_tokens_f32: &[f32],
        n_query: usize,
        doc_id: VectorId,
    ) -> Option<i32> {
        if self.deleted.contains(&doc_id)
            || n_query == 0
            || query_tokens_f32.len() < n_query * self.dim
        {
            return None;
        }
        let entry = self.entries.iter().find(|e| e.id == doc_id)?;
        let mut q_i8 = vec![0i8; n_query * self.dim];
        for qi in 0..n_query {
            let s = qi * self.dim;
            quantize_global(
                &query_tokens_f32[s..s + self.dim],
                ScaleQ16::NORMALISED,
                &mut q_i8[s..s + self.dim],
            );
        }
        let step = ScaleQ16::NORMALISED.to_f32();
        let doc_slice =
            &self.codes[entry.token_offset..entry.token_offset + entry.n_tokens * self.dim];
        Some(maxsim_i8_with(
            self.dot_kernel,
            &q_i8,
            n_query,
            doc_slice,
            entry.n_tokens,
            self.dim,
            &[step, step],
        ))
    }

    /// Rerank a shortlist of candidate document ids by descending compressed `MaxSim` score.
    pub fn rerank(
        &self,
        query_tokens_f32: &[f32],
        n_query: usize,
        candidates: &[VectorId],
    ) -> Vec<AnnHit> {
        if n_query == 0 || query_tokens_f32.len() < n_query * self.dim || candidates.is_empty() {
            return Vec::new();
        }
        let mut q_i8 = vec![0i8; n_query * self.dim];
        for qi in 0..n_query {
            let s = qi * self.dim;
            quantize_global(
                &query_tokens_f32[s..s + self.dim],
                ScaleQ16::NORMALISED,
                &mut q_i8[s..s + self.dim],
            );
        }
        let step = ScaleQ16::NORMALISED.to_f32();
        let scales = [step, step];

        let mut hits: Vec<AnnHit> = Vec::with_capacity(candidates.len());
        for &doc_id in candidates {
            if self.deleted.contains(&doc_id) {
                continue;
            }
            if let Some(entry) = self.entries.iter().find(|e| e.id == doc_id) {
                let doc_slice =
                    &self.codes[entry.token_offset..entry.token_offset + entry.n_tokens * self.dim];
                let score_q16 = maxsim_i8_with(
                    self.dot_kernel,
                    &q_i8,
                    n_query,
                    doc_slice,
                    entry.n_tokens,
                    self.dim,
                    &scales,
                );
                hits.push(AnnHit {
                    id: doc_id,
                    score_q16,
                });
            }
        }
        hits.sort_by(|a, b| match b.score_q16.cmp(&a.score_q16) {
            Ordering::Equal => a.id.cmp(&b.id),
            other => other,
        });
        hits
    }

    /// Serialize into deterministic little-endian bytes (`RGYM` v1).
    pub fn to_bytes(&self) -> Vec<u8> {
        let live: Vec<&DocEntry> = self
            .entries
            .iter()
            .filter(|e| !self.deleted.contains(&e.id))
            .collect();
        let mut out = Vec::with_capacity(16 + live.len() * 16 + self.codes.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(self.dim as u32).to_le_bytes());
        out.extend_from_slice(&(live.len() as u32).to_le_bytes());
        for e in &live {
            out.extend_from_slice(&e.id.to_le_bytes());
            out.extend_from_slice(&(e.n_tokens as u32).to_le_bytes());
        }
        for e in &live {
            let slice = &self.codes[e.token_offset..e.token_offset + e.n_tokens * self.dim];
            for &c in slice {
                out.push(c as u8);
            }
        }
        out
    }

    /// Deserialize a previously encoded [`MultiVecIndex`].
    pub fn from_bytes(bytes: &[u8], caps: SimdCaps) -> Result<Self, AnnError> {
        if bytes.len() < 16 || &bytes[..4] != MAGIC {
            return Err(AnnError::InvalidConfig("invalid multivec header"));
        }
        let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if version != VERSION {
            return Err(AnnError::InvalidConfig("unsupported multivec version"));
        }
        let dim = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let count = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        if dim == 0 || dim > usize::from(u16::MAX) {
            return Err(AnnError::InvalidConfig("invalid multivec dim"));
        }
        let table_bytes = count
            .checked_mul(12)
            .ok_or(AnnError::InvalidConfig("multivec header overflow"))?;
        if bytes.len() < 16 + table_bytes {
            return Err(AnnError::InvalidConfig("truncated multivec table"));
        }

        let mut at = 16usize;
        let mut entries = Vec::with_capacity(count);
        let mut total_toks = 0usize;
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
            let n_tokens =
                u32::from_le_bytes([bytes[at + 8], bytes[at + 9], bytes[at + 10], bytes[at + 11]])
                    as usize;
            let token_offset = total_toks
                .checked_mul(dim)
                .ok_or(AnnError::InvalidConfig("multivec offset overflow"))?;
            total_toks = total_toks
                .checked_add(n_tokens)
                .ok_or(AnnError::InvalidConfig("multivec token count overflow"))?;
            entries.push(DocEntry {
                id,
                token_offset,
                n_tokens,
            });
            at += 12;
        }
        let expected_codes = total_toks
            .checked_mul(dim)
            .ok_or(AnnError::InvalidConfig("multivec code overflow"))?;
        if bytes.len() != at + expected_codes {
            return Err(AnnError::InvalidConfig("truncated multivec payload"));
        }
        let codes = bytes[at..at + expected_codes]
            .iter()
            .map(|&b| b as i8)
            .collect();
        Ok(Self {
            dim,
            entries,
            deleted: BTreeSet::new(),
            codes,
            caps,
            dot_kernel: select_dot(caps),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quant::distance::maxsim_f32;

    #[test]
    fn pool_tokens_compresses_adjacent_peaks_and_rerank_matches_f32_order() {
        let dim = 8usize;
        let make_tok = |peak: usize| {
            let mut v = vec![0.0f32; dim];
            v[peak % dim] = 1.0;
            v
        };
        let doc1: Vec<f32> = [0, 0, 1, 1, 2, 2, 3, 3]
            .into_iter()
            .flat_map(make_tok)
            .collect();
        let doc2: Vec<f32> = [4, 4, 5, 5, 6, 6, 7, 7]
            .into_iter()
            .flat_map(make_tok)
            .collect();
        let query: Vec<f32> = [0, 2].into_iter().flat_map(make_tok).collect();

        // 2x pool + int8 compresses 8 f32 vectors (256 B) down to 4 i8 vectors (32 B) = 8x smaller!
        let pooled = pool_tokens(&doc1, 8, dim, 2);
        assert_eq!(pooled.len(), 4 * dim);

        let mut idx = MultiVecIndex::new(dim, SimdCaps::NONE).unwrap();
        idx.insert(1, &doc1, 8, 2).unwrap();
        idx.insert(2, &doc2, 8, 2).unwrap();
        assert_eq!(idx.code_bytes(), 8 * dim);

        let f32_1 = maxsim_f32(&query, 2, &doc1, 8, dim);
        let f32_2 = maxsim_f32(&query, 2, &doc2, 8, dim);
        assert!(f32_1 > f32_2);

        let reranked = idx.rerank(&query, 2, &[2, 1]);
        assert_eq!(reranked.len(), 2);
        assert_eq!(reranked[0].id, 1);
        assert!(reranked[0].score_q16 > reranked[1].score_q16);

        let bytes = idx.to_bytes();
        let decoded = MultiVecIndex::from_bytes(&bytes, SimdCaps::NONE).unwrap();
        assert_eq!(decoded.rerank(&query, 2, &[2, 1]), reranked);
    }
}
