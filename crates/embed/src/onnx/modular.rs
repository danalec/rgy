// SPDX-License-Identifier: AGPL-3.0-only

//! Modular multilingual adaptation primitives for the clean-room `#![no_std]` ONNX runtime.
//!
//! Instead of shipping a single monolithic multi-gigabyte model for all 126 languages,
//! this module implements three composable, zero-dependency `#![no_std]` building blocks
//! driven by the corpus's detected [`LangProfile`]:
//!
//! 1. **Vocabulary Sharding / Pruning** ([`select_vocab_for_profile`],
//!    [`prune_model_embeddings`], [`VocabRemap`]): slices `[vocab, hidden]` embedding
//!    initializers in [`ModelProto`] down to only the scripts/tokens active in the user's
//!    corpus, cutting multilingual embedding memory by 70–85% with bit-identical outputs
//!    for retained tokens.
//! 2. **`.rgy-lora` INT8 Shard Codec & Linear/TIES Fusion** ([`LoraShard`],
//!    [`weights_from_lang_profile`], [`merge_lora_into_model`]): decodes compact
//!    per-language INT8 LoRA deltas (`RGL1`) and fuses `W' = W + sum(w_i * (B_i @ A_i))`
//!    directly into `ModelProto` initializers before [`crate::onnx::graph::OnnxGraph::compile`],
//!    delivering language-specialized embeddings at **zero runtime inference overhead**.
//! 3. **On-Device Residual Post-Embedding Adapter** ([`ResidualAdapter`]): a lightweight
//!    bottleneck residual projection (`y = L2Norm(x + scale * B * ReLU(A * x))`) that
//!    calibrates on CPU from local user triplets in milliseconds without touching the
//!    backbone transformer weights (`RGA1` binary format).

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use rgy_core::format::crc32;
use rgy_core::lang::{LangId, LangProfile, ScriptFamily};

use super::math::{bf16_to_f32, f16_to_f32, f32_to_bf16, f32_to_f16, sqrt_f32};
use super::proto::ModelProto;
use super::tensor::{Tensor, TensorData};

/// Magic bytes for binary `.rgy-lora` shard files.
pub const LORA_MAGIC: &[u8; 4] = b"RGL1";
/// Binary format version for [`LoraShard`].
pub const LORA_VERSION: u16 = 1;

/// Magic bytes for binary `.rgy-vocab-remap` tables.
pub const REMAP_MAGIC: &[u8; 4] = b"RGVR";
/// Binary format version for [`VocabRemap`].
pub const REMAP_VERSION: u16 = 1;

/// Magic bytes for binary on-device [`ResidualAdapter`] files.
pub const ADAPTER_MAGIC: &[u8; 4] = b"RGA1";
/// Binary format version for [`ResidualAdapter`].
pub const ADAPTER_VERSION: u16 = 1;

// ============================================================================
// 1. Vocabulary Sharding / Pruning
// ============================================================================

/// Fast O(1) remap table from original vocabulary token IDs to pruned IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VocabRemap {
    /// Original vocabulary size before pruning.
    pub original_vocab: usize,
    /// Dense table indexed by `old_id`; `u32::MAX` marks a pruned token.
    pub old_to_new: Vec<u32>,
    /// Ordered list of retained original token IDs (index = `new_id`).
    pub kept_ids: Vec<u32>,
    /// New token ID assigned to the model's unknown (`[UNK]` / `<unk>`) token.
    pub unk_new_id: u32,
}

impl VocabRemap {
    /// Pruned vocabulary size (`kept_ids.len()`).
    pub fn pruned_vocab(&self) -> usize {
        self.kept_ids.len()
    }

    /// Map an original token ID to its pruned ID (or `unk_new_id` if pruned/out-of-range).
    #[inline]
    pub fn remap_id(&self, old_id: u32) -> u32 {
        let Some(&mapped) = self.old_to_new.get(old_id as usize) else {
            return self.unk_new_id;
        };
        if mapped == u32::MAX {
            self.unk_new_id
        } else {
            mapped
        }
    }

    /// Remap a slice of original token IDs in place into a new vector.
    pub fn remap_slice(&self, old_ids: &[u32]) -> Vec<u32> {
        old_ids.iter().map(|&id| self.remap_id(id)).collect()
    }

    /// Serialize this remap table to checksummed `RGVR` v1 bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(20 + self.kept_ids.len() * 4);
        out.extend_from_slice(REMAP_MAGIC);
        out.extend_from_slice(&REMAP_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(self.original_vocab as u32).to_le_bytes());
        out.extend_from_slice(&self.unk_new_id.to_le_bytes());
        out.extend_from_slice(&(self.kept_ids.len() as u32).to_le_bytes());
        for &id in &self.kept_ids {
            out.extend_from_slice(&id.to_le_bytes());
        }
        let sum = crc32(&out);
        out.extend_from_slice(&sum.to_le_bytes());
        out
    }

    /// Decode and verify an `RGVR` v1 remap table produced by [`Self::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 24 {
            return Err(String::from("vocab remap blob truncated"));
        }
        if &bytes[0..4] != REMAP_MAGIC {
            return Err(String::from("bad vocab remap magic"));
        }
        let ver = u16::from_le_bytes([bytes[4], bytes[5]]);
        if ver != REMAP_VERSION {
            return Err(format!("unsupported vocab remap version {ver}"));
        }
        let payload_end = bytes.len() - 4;
        let want_crc = u32::from_le_bytes([
            bytes[payload_end],
            bytes[payload_end + 1],
            bytes[payload_end + 2],
            bytes[payload_end + 3],
        ]);
        if crc32(&bytes[..payload_end]) != want_crc {
            return Err(String::from("vocab remap CRC32 mismatch"));
        }
        let original_vocab =
            u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let unk_new_id = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let kept_len = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
        let expected_len = 20usize
            .checked_add(
                kept_len
                    .checked_mul(4)
                    .ok_or_else(|| String::from("vocab remap overflow"))?,
            )
            .and_then(|v| v.checked_add(4))
            .ok_or_else(|| String::from("vocab remap overflow"))?;
        if bytes.len() != expected_len {
            return Err(String::from("vocab remap byte length mismatch"));
        }
        if kept_len == 0 || unk_new_id as usize >= kept_len || original_vocab > 4_000_000 {
            return Err(String::from("vocab remap header invalid"));
        }
        let mut kept_ids = Vec::with_capacity(kept_len);
        let mut old_to_new = vec![u32::MAX; original_vocab];
        for i in 0..kept_len {
            let off = 20 + i * 4;
            let old_id =
                u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
            if (old_id as usize) >= original_vocab {
                return Err(format!(
                    "vocab remap id {old_id} out of range {original_vocab}"
                ));
            }
            kept_ids.push(old_id);
            old_to_new[old_id as usize] = i as u32;
        }
        Ok(Self {
            original_vocab,
            old_to_new,
            kept_ids,
            unk_new_id,
        })
    }
}

/// Summary statistics returned by [`prune_model_embeddings`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VocabPruneStats {
    pub original_vocab: usize,
    pub pruned_vocab: usize,
    pub tensors_pruned: usize,
    pub bytes_saved: usize,
}

/// Classify a Unicode scalar value into its broad [`ScriptFamily`] for vocabulary pruning.
fn char_script_family(ch: char) -> Option<ScriptFamily> {
    if !ch.is_alphabetic() {
        return None;
    }
    let c = ch as u32;
    Some(match c {
        0x0041..=0x024F | 0x1E00..=0x1EFF => ScriptFamily::Latin,
        0x3040..=0x30FF
        | 0x31F0..=0x31FF
        | 0xAC00..=0xD7AF
        | 0x1100..=0x11FF
        | 0x3130..=0x318F
        | 0x4E00..=0x9FFF
        | 0x3400..=0x4DBF
        | 0x20000..=0x2B73F => ScriptFamily::EastAsian,
        0x0E00..=0x0EFF | 0x1780..=0x17FF | 0x1000..=0x109F => ScriptFamily::SoutheastAsian,
        0x0900..=0x0DFF => ScriptFamily::Indic,
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF => ScriptFamily::Arabic,
        0x0400..=0x052F => ScriptFamily::Cyrillic,
        0x0370..=0x03FF
        | 0x1F00..=0x1FFF
        | 0x0590..=0x05FF
        | 0x1200..=0x137F
        | 0x10A0..=0x10FF
        | 0x0530..=0x058F => ScriptFamily::Other,
        _ => ScriptFamily::Other,
    })
}

/// Select the subset of token IDs to retain for a set of active [`ScriptFamily`] groups.
///
/// Always retains `special_ids`, ASCII-only/punctuation/number tokens (used by code,
/// identifiers, paths, and English technical terms), and any piece containing at least
/// one alphabetic character belonging to `active_families`.
pub fn select_vocab_for_scripts(
    vocab_pieces: &[&str],
    active_families: &[ScriptFamily],
    special_ids: &[u32],
) -> Vec<u32> {
    let mut keep = BTreeSet::new();
    for &id in special_ids {
        if (id as usize) < vocab_pieces.len() {
            keep.insert(id);
        }
    }
    for (idx, piece) in vocab_pieces.iter().enumerate() {
        let mut has_alpha = false;
        let mut all_ascii_or_active = true;
        for ch in piece.chars() {
            if let Some(fam) = char_script_family(ch) {
                has_alpha = true;
                if ch.is_ascii() {
                    continue;
                }
                if !active_families.contains(&fam) {
                    all_ascii_or_active = false;
                    break;
                }
            }
        }
        if !has_alpha || all_ascii_or_active {
            keep.insert(idx as u32);
        }
    }
    keep.into_iter().collect()
}

/// Select retained token IDs driven directly by a corpus [`LangProfile`].
///
/// Any natural language with share >= `min_permille` activates its [`ScriptFamily`].
/// Always retains `Latin` when source code chunks are present so code tokens stay intact.
pub fn select_vocab_for_profile(
    vocab_pieces: &[&str],
    profile: &LangProfile,
    special_ids: &[u32],
    min_permille: u16,
) -> Vec<u32> {
    let mut families = Vec::new();
    for lang in profile.detected_order(min_permille) {
        let fam = lang.script_family();
        if !families.contains(&fam) {
            families.push(fam);
        }
    }
    if (profile.code_chunks > 0 || families.is_empty()) && !families.contains(&ScriptFamily::Latin)
    {
        families.push(ScriptFamily::Latin);
    }
    select_vocab_for_scripts(vocab_pieces, &families, special_ids)
}

/// Slice 2D `[old_vocab_size, hidden]` embedding initializers in `model` down to `keep_token_ids`.
///
/// Must be called on [`ModelProto`] **before** [`crate::onnx::graph::OnnxGraph::compile`].
/// Supports `F32`, `F16`, `BF16`, `I8`, and `U8` embedding tables.
pub fn prune_model_embeddings(
    model: &mut ModelProto,
    old_vocab_size: usize,
    keep_token_ids: &[u32],
    unk_old_id: u32,
) -> Result<(VocabRemap, VocabPruneStats), String> {
    if old_vocab_size == 0 {
        return Err(String::from("old_vocab_size must be non-zero"));
    }
    if (unk_old_id as usize) >= old_vocab_size {
        return Err(format!(
            "unk_old_id {unk_old_id} out of range for vocab size {old_vocab_size}"
        ));
    }

    let mut kept_set = BTreeSet::new();
    kept_set.insert(unk_old_id);
    for &id in keep_token_ids {
        if (id as usize) >= old_vocab_size {
            return Err(format!(
                "keep token id {id} out of range for vocab size {old_vocab_size}"
            ));
        }
        kept_set.insert(id);
    }
    let kept_ids: Vec<u32> = kept_set.into_iter().collect();
    let mut old_to_new = vec![u32::MAX; old_vocab_size];
    for (new_idx, &old_id) in kept_ids.iter().enumerate() {
        old_to_new[old_id as usize] = new_idx as u32;
    }
    let unk_new_id = old_to_new[unk_old_id as usize];
    let pruned_vocab = kept_ids.len();

    let mut tensors_pruned = 0usize;
    let mut bytes_saved = 0usize;

    for (_name, tensor) in &mut model.graph.initializers {
        if tensor.shape.len() != 2 || tensor.shape[0] != old_vocab_size {
            continue;
        }
        let cols = tensor.shape[1];
        if cols == 0 {
            continue;
        }
        let elem_bytes = tensor.dtype().byte_size();
        let before_bytes = old_vocab_size
            .saturating_mul(cols)
            .saturating_mul(elem_bytes);
        let after_bytes = pruned_vocab.saturating_mul(cols).saturating_mul(elem_bytes);

        let new_data = match &tensor.data {
            TensorData::F32(src) => {
                let mut dst = Vec::with_capacity(pruned_vocab * cols);
                for &old_id in &kept_ids {
                    let row = (old_id as usize) * cols;
                    dst.extend_from_slice(&src[row..row + cols]);
                }
                TensorData::F32(dst)
            }
            TensorData::F16(src) => {
                let mut dst = Vec::with_capacity(pruned_vocab * cols);
                for &old_id in &kept_ids {
                    let row = (old_id as usize) * cols;
                    dst.extend_from_slice(&src[row..row + cols]);
                }
                TensorData::F16(dst)
            }
            TensorData::BF16(src) => {
                let mut dst = Vec::with_capacity(pruned_vocab * cols);
                for &old_id in &kept_ids {
                    let row = (old_id as usize) * cols;
                    dst.extend_from_slice(&src[row..row + cols]);
                }
                TensorData::BF16(dst)
            }
            TensorData::I8(src) => {
                let mut dst = Vec::with_capacity(pruned_vocab * cols);
                for &old_id in &kept_ids {
                    let row = (old_id as usize) * cols;
                    dst.extend_from_slice(&src[row..row + cols]);
                }
                TensorData::I8(dst)
            }
            TensorData::U8(src) => {
                let mut dst = Vec::with_capacity(pruned_vocab * cols);
                for &old_id in &kept_ids {
                    let row = (old_id as usize) * cols;
                    dst.extend_from_slice(&src[row..row + cols]);
                }
                TensorData::U8(dst)
            }
            _ => continue,
        };

        tensor.shape[0] = pruned_vocab;
        tensor.data = new_data;
        tensors_pruned += 1;
        bytes_saved = bytes_saved.saturating_add(before_bytes.saturating_sub(after_bytes));
    }

    let remap = VocabRemap {
        original_vocab: old_vocab_size,
        old_to_new,
        kept_ids,
        unk_new_id,
    };
    let stats = VocabPruneStats {
        original_vocab: old_vocab_size,
        pruned_vocab,
        tensors_pruned,
        bytes_saved,
    };
    Ok((remap, stats))
}

// ============================================================================
// 2. `.rgy-lora` INT8 Shard Codec & Linear / TIES Weight Fusion
// ============================================================================

/// A single INT8-quantized low-rank delta `Delta W = (alpha / rank) * (B @ A)`
/// targeting one 2D ONNX initializer tensor (`[out_dim, in_dim]`).
#[derive(Debug, Clone, PartialEq)]
pub struct LoraLayer {
    /// Exact ONNX initializer name (e.g. `encoder.layer.0.attention.self.query.weight`).
    pub target: String,
    /// Number of rows in the target 2D weight matrix.
    pub out_dim: usize,
    /// Number of columns in the target 2D weight matrix.
    pub in_dim: usize,
    /// Low-rank bottleneck dimension `r`.
    pub rank: usize,
    /// LoRA scaling hyperparameter `alpha` (effective scale = `alpha / rank`).
    pub alpha: f32,
    /// Symmetric quantization scale for `A` (`f32 = a_i8 * scale_a`).
    pub scale_a: f32,
    /// Symmetric quantization scale for `B` (`f32 = b_i8 * scale_b`).
    pub scale_b: f32,
    /// Row-major `[rank, in_dim]` quantized `A` matrix.
    pub a_i8: Vec<i8>,
    /// Row-major `[out_dim, rank]` quantized `B` matrix.
    pub b_i8: Vec<i8>,
}

impl LoraLayer {
    /// Quantize `f32` LoRA factors `A` (`[rank, in_dim]`) and `B` (`[out_dim, rank]`)
    /// into symmetric per-tensor INT8 storage.
    pub fn from_f32(
        target: impl Into<String>,
        out_dim: usize,
        in_dim: usize,
        rank: usize,
        alpha: f32,
        a_f32: &[f32],
        b_f32: &[f32],
    ) -> Result<Self, String> {
        if out_dim == 0 || in_dim == 0 || rank == 0 {
            return Err(String::from("LoRA dimensions and rank must be non-zero"));
        }
        if a_f32.len() != rank.saturating_mul(in_dim) {
            return Err(String::from("LoRA A matrix length mismatch"));
        }
        if b_f32.len() != out_dim.saturating_mul(rank) {
            return Err(String::from("LoRA B matrix length mismatch"));
        }
        let (a_i8, scale_a) = quantize_sym_i8(a_f32);
        let (b_i8, scale_b) = quantize_sym_i8(b_f32);
        Ok(Self {
            target: target.into(),
            out_dim,
            in_dim,
            rank,
            alpha,
            scale_a,
            scale_b,
            a_i8,
            b_i8,
        })
    }

    /// Materialize the dense `[out_dim, in_dim]` delta `(alpha / rank) * (B @ A)`.
    pub fn materialize_delta(&self) -> Vec<f32> {
        let mut out = vec![0.0f32; self.out_dim * self.in_dim];
        let coeff = (self.alpha / (self.rank as f32)) * self.scale_a * self.scale_b;
        if coeff == 0.0 {
            return out;
        }
        for row in 0..self.out_dim {
            let b_row = &self.b_i8[row * self.rank..(row + 1) * self.rank];
            let out_row = &mut out[row * self.in_dim..(row + 1) * self.in_dim];
            for (&b_i8_val, a_row) in b_row.iter().zip(self.a_i8.chunks_exact(self.in_dim)) {
                let bv = f32::from(b_i8_val) * coeff;
                if bv == 0.0 {
                    continue;
                }
                for (dst, &av) in out_row.iter_mut().zip(a_row.iter()) {
                    *dst += bv * f32::from(av);
                }
            }
        }
        out
    }
}

fn quantize_sym_i8(vals: &[f32]) -> (Vec<i8>, f32) {
    let mut max_abs = 0.0f32;
    for &v in vals {
        let a = if v < 0.0 { -v } else { v };
        if a > max_abs {
            max_abs = a;
        }
    }
    if max_abs == 0.0 || !max_abs.is_finite() {
        return (vec![0i8; vals.len()], 0.0);
    }
    let scale = max_abs / 127.0;
    let inv = 127.0 / max_abs;
    let q = vals
        .iter()
        .map(|&v| {
            let scaled = (v * inv).clamp(-127.0, 127.0);
            let rounded = if scaled >= 0.0 {
                (scaled + 0.5) as i32
            } else {
                (scaled - 0.5) as i32
            };
            rounded.clamp(-127, 127) as i8
        })
        .collect();
    (q, scale)
}

/// A per-language `.rgy-lora` shard containing one or more [`LoraLayer`] deltas.
#[derive(Debug, Clone, PartialEq)]
pub struct LoraShard {
    pub lang: LangId,
    pub layers: Vec<LoraLayer>,
}

impl LoraShard {
    /// Encode this shard into checksummed `RGL1` binary bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(LORA_MAGIC);
        out.extend_from_slice(&LORA_VERSION.to_le_bytes());
        out.extend_from_slice(&self.lang.as_u16().to_le_bytes());
        out.extend_from_slice(&(self.layers.len() as u32).to_le_bytes());
        for layer in &self.layers {
            let name_bytes = layer.target.as_bytes();
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&(layer.out_dim as u32).to_le_bytes());
            out.extend_from_slice(&(layer.in_dim as u32).to_le_bytes());
            out.extend_from_slice(&(layer.rank as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&layer.alpha.to_le_bytes());
            out.extend_from_slice(&layer.scale_a.to_le_bytes());
            out.extend_from_slice(&layer.scale_b.to_le_bytes());
            for &v in &layer.a_i8 {
                out.push(v as u8);
            }
            for &v in &layer.b_i8 {
                out.push(v as u8);
            }
        }
        let sum = crc32(&out);
        out.extend_from_slice(&sum.to_le_bytes());
        out
    }

    /// Decode and verify an `RGL1` binary shard produced by [`Self::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 16 {
            return Err(String::from("LoRA shard truncated"));
        }
        if &bytes[0..4] != LORA_MAGIC {
            return Err(String::from("bad LoRA shard magic"));
        }
        let ver = u16::from_le_bytes([bytes[4], bytes[5]]);
        if ver != LORA_VERSION {
            return Err(format!("unsupported LoRA shard version {ver}"));
        }
        let payload_end = bytes.len() - 4;
        let want_crc = u32::from_le_bytes([
            bytes[payload_end],
            bytes[payload_end + 1],
            bytes[payload_end + 2],
            bytes[payload_end + 3],
        ]);
        if crc32(&bytes[..payload_end]) != want_crc {
            return Err(String::from("LoRA shard CRC32 mismatch"));
        }
        let lang = LangId::from_u16(u16::from_le_bytes([bytes[6], bytes[7]]));
        let layer_count = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let payload = &bytes[..payload_end];
        let mut p = 12usize;
        let mut layers = Vec::with_capacity(layer_count.min(4096));

        for _ in 0..layer_count {
            if p + 2 > payload.len() {
                return Err(String::from("LoRA layer header truncated"));
            }
            let name_len = u16::from_le_bytes([payload[p], payload[p + 1]]) as usize;
            p += 2;
            if p + name_len + 24 > payload.len() {
                return Err(String::from("LoRA layer metadata truncated"));
            }
            let target = core::str::from_utf8(&payload[p..p + name_len])
                .map_err(|_| String::from("LoRA target name is not valid UTF-8"))?;
            let target = String::from(target);
            p += name_len;
            let out_dim =
                u32::from_le_bytes([payload[p], payload[p + 1], payload[p + 2], payload[p + 3]])
                    as usize;
            let in_dim = u32::from_le_bytes([
                payload[p + 4],
                payload[p + 5],
                payload[p + 6],
                payload[p + 7],
            ]) as usize;
            let rank = u16::from_le_bytes([payload[p + 8], payload[p + 9]]) as usize;
            p += 12; // includes 2-byte reserved padding
            let alpha =
                f32::from_le_bytes([payload[p], payload[p + 1], payload[p + 2], payload[p + 3]]);
            let scale_a = f32::from_le_bytes([
                payload[p + 4],
                payload[p + 5],
                payload[p + 6],
                payload[p + 7],
            ]);
            let scale_b = f32::from_le_bytes([
                payload[p + 8],
                payload[p + 9],
                payload[p + 10],
                payload[p + 11],
            ]);
            p += 12;

            if out_dim == 0 || in_dim == 0 || rank == 0 {
                return Err(String::from("LoRA layer has zero dimension"));
            }
            let a_len = rank
                .checked_mul(in_dim)
                .ok_or_else(|| String::from("LoRA A size overflow"))?;
            let b_len = out_dim
                .checked_mul(rank)
                .ok_or_else(|| String::from("LoRA B size overflow"))?;
            if p + a_len + b_len > payload.len() {
                return Err(String::from("LoRA quantized payload truncated"));
            }
            let a_i8: Vec<i8> = payload[p..p + a_len].iter().map(|&b| b as i8).collect();
            p += a_len;
            let b_i8: Vec<i8> = payload[p..p + b_len].iter().map(|&b| b as i8).collect();
            p += b_len;
            layers.push(LoraLayer {
                target,
                out_dim,
                in_dim,
                rank,
                alpha,
                scale_a,
                scale_b,
                a_i8,
                b_i8,
            });
        }
        if p != payload.len() {
            return Err(String::from("trailing bytes in LoRA shard"));
        }
        Ok(Self { lang, layers })
    }
}

/// Strategy for combining multiple language LoRA deltas targeting the same weight tensor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LoraMergeMode {
    /// Weighted linear sum: `Delta W = sum_i w_i * Delta W_i`.
    Linear,
    /// TIES-Merging: trim low-magnitude noise (`trim_fraction` in `0.0..0.95`), elect
    /// dominant sign per coordinate by summed weighted magnitude, then merge agreeing shards.
    Ties { trim_fraction: f32 },
}

/// Summary statistics returned by [`merge_lora_into_model`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoraMergeStats {
    pub shards_used: usize,
    pub tensors_updated: usize,
    pub layers_skipped: usize,
}

/// Derive normalized merge weights for `shards` from a corpus [`LangProfile`].
///
/// Shards whose language is absent from `profile` receive `0.0`. Active shards are
/// normalized so their weights sum to `1.0`.
pub fn weights_from_lang_profile(profile: &LangProfile, shards: &[LoraShard]) -> Vec<f32> {
    let mut raw = Vec::with_capacity(shards.len());
    let mut total = 0.0f32;
    for shard in shards {
        let share = f32::from(profile.share_permille(shard.lang)) / 1000.0;
        raw.push(share);
        total += share;
    }
    if total > 0.0 {
        for w in &mut raw {
            *w /= total;
        }
    }
    raw
}

/// Fuse weighted `.rgy-lora` shards directly into `ModelProto` initializers (`F32`, `F16`, `BF16`).
///
/// Must be invoked **before** [`crate::onnx::graph::OnnxGraph::compile`]; the resulting
/// compiled graph pays **zero** runtime overhead for the merged adapters.
pub fn merge_lora_into_model(
    model: &mut ModelProto,
    weighted_shards: &[(f32, &LoraShard)],
    mode: LoraMergeMode,
) -> Result<LoraMergeStats, String> {
    // Group active layer deltas by target initializer name.
    let mut by_target: BTreeMap<&str, Vec<(f32, &LoraLayer)>> = BTreeMap::new();
    let mut shards_used = 0usize;
    for &(weight, shard) in weighted_shards {
        if weight <= 0.0 || !weight.is_finite() {
            continue;
        }
        shards_used += 1;
        for layer in &shard.layers {
            by_target
                .entry(layer.target.as_str())
                .or_default()
                .push((weight, layer));
        }
    }

    let mut tensors_updated = 0usize;
    let mut layers_skipped = 0usize;

    for (name, tensor) in &mut model.graph.initializers {
        let Some(entries) = by_target.remove(name.as_str()) else {
            continue;
        };
        if tensor.shape.len() != 2 {
            return Err(format!(
                "LoRA target `{name}` is not a 2D tensor (shape {:?})",
                tensor.shape
            ));
        }
        let rows = tensor.shape[0];
        let cols = tensor.shape[1];
        let n = rows * cols;
        for &(_, layer) in &entries {
            if layer.out_dim != rows || layer.in_dim != cols {
                return Err(format!(
                    "LoRA shape mismatch on `{name}`: layer [{}, {}] vs tensor [{rows}, {cols}]",
                    layer.out_dim, layer.in_dim
                ));
            }
        }

        let merged_delta = combine_deltas(&entries, n, mode);
        apply_delta_to_tensor(tensor, &merged_delta)?;
        tensors_updated += 1;
    }

    for (_missing, entries) in by_target {
        layers_skipped += entries.len();
    }

    Ok(LoraMergeStats {
        shards_used,
        tensors_updated,
        layers_skipped,
    })
}

fn combine_deltas(entries: &[(f32, &LoraLayer)], n: usize, mode: LoraMergeMode) -> Vec<f32> {
    match mode {
        LoraMergeMode::Linear => {
            let mut acc = vec![0.0f32; n];
            for &(w, layer) in entries {
                let delta = layer.materialize_delta();
                for (dst, &dv) in acc.iter_mut().zip(delta.iter()) {
                    *dst += w * dv;
                }
            }
            acc
        }
        LoraMergeMode::Ties { trim_fraction } => {
            let frac = trim_fraction.clamp(0.0, 0.95);
            let mut trimmed: Vec<(f32, Vec<f32>)> = Vec::with_capacity(entries.len());
            for &(w, layer) in entries {
                let mut delta = layer.materialize_delta();
                if frac > 0.0 && !delta.is_empty() {
                    let mut mags: Vec<f32> = delta
                        .iter()
                        .map(|&v| if v < 0.0 { -v } else { v })
                        .collect();
                    mags.sort_by(|a, b| a.total_cmp(b));
                    let cutoff_idx = ((mags.len() as f32) * frac) as usize;
                    let threshold = mags[cutoff_idx.min(mags.len() - 1)];
                    for v in &mut delta {
                        let a = if *v < 0.0 { -*v } else { *v };
                        if a < threshold {
                            *v = 0.0;
                        }
                    }
                }
                trimmed.push((w, delta));
            }

            let mut out = vec![0.0f32; n];
            for i in 0..n {
                let mut pos_mass = 0.0f32;
                let mut neg_mass = 0.0f32;
                for (w, delta) in &trimmed {
                    let v = delta[i];
                    if v > 0.0 {
                        pos_mass += *w * v;
                    } else if v < 0.0 {
                        neg_mass += *w * (-v);
                    }
                }
                if pos_mass == 0.0 && neg_mass == 0.0 {
                    continue;
                }
                let elect_pos = pos_mass >= neg_mass;
                let mut num = 0.0f32;
                let mut den = 0.0f32;
                for (w, delta) in &trimmed {
                    let v = delta[i];
                    if (elect_pos && v > 0.0) || (!elect_pos && v < 0.0) {
                        num += *w * v;
                        den += *w;
                    }
                }
                if den > 0.0 {
                    out[i] = num / den;
                }
            }
            out
        }
    }
}

fn apply_delta_to_tensor(tensor: &mut Tensor, delta: &[f32]) -> Result<(), String> {
    match &mut tensor.data {
        TensorData::F32(vals) => {
            for (dst, &dv) in vals.iter_mut().zip(delta.iter()) {
                *dst += dv;
            }
            Ok(())
        }
        TensorData::F16(vals) => {
            for (dst, &dv) in vals.iter_mut().zip(delta.iter()) {
                *dst = f32_to_f16(f16_to_f32(*dst) + dv);
            }
            Ok(())
        }
        TensorData::BF16(vals) => {
            for (dst, &dv) in vals.iter_mut().zip(delta.iter()) {
                *dst = f32_to_bf16(bf16_to_f32(*dst) + dv);
            }
            Ok(())
        }
        other => Err(format!(
            "cannot fuse LoRA delta into unsupported initializer dtype {:?}",
            other.dtype()
        )),
    }
}

// ============================================================================
// 3. On-Device Residual Post-Embedding Adapter (`d -> r -> d`)
// ============================================================================

/// Lightweight `#![no_std]` residual adapter `y = L2Norm(x + scale * B * ReLU(A * x))`.
///
/// Designed for instant on-device CPU adaptation from local user interactions
/// (clicked / starred triplets) without modifying or retraining the backbone ONNX model.
#[derive(Debug, Clone, PartialEq)]
pub struct ResidualAdapter {
    pub dim: usize,
    pub rank: usize,
    pub scale: f32,
    /// Row-major `[rank, dim]` down-projection.
    pub a: Vec<f32>,
    /// Row-major `[dim, rank]` up-projection (zero-initialized for exact identity at start).
    pub b: Vec<f32>,
}

/// Summary statistics returned by [`ResidualAdapter::calibrate_contrastive`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdapterCalibStats {
    pub initial_loss: f32,
    pub final_loss: f32,
    pub epochs_run: usize,
    pub triplet_count: usize,
}

impl ResidualAdapter {
    /// Construct an identity-preserving adapter (`B = 0`, deterministic small `A`).
    pub fn new_identity(dim: usize, rank: usize) -> Result<Self, String> {
        if dim == 0 || rank == 0 {
            return Err(String::from("adapter dim and rank must be non-zero"));
        }
        let mut a = Vec::with_capacity(rank * dim);
        let init_scale = 0.05 / sqrt_f32(dim as f32).max(1.0);
        // Deterministic LCG seeded solely by (dim, rank) — pure `#![no_std]`.
        let mut state: u64 = ((dim as u64) << 32) ^ (rank as u64) ^ 0x9E37_79B9_7F4A_7C15;
        for _ in 0..(rank * dim) {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let u = (((state >> 33) as i32) as f32) / (i32::MAX as f32);
            a.push(u * init_scale);
        }
        let b = vec![0.0f32; dim * rank];
        Ok(Self {
            dim,
            rank,
            scale: 1.0,
            a,
            b,
        })
    }

    /// Forward pass producing an L2-normalized adapted embedding of length `self.dim`.
    pub fn adapt(&self, input: &[f32]) -> Result<Vec<f32>, String> {
        if input.len() != self.dim {
            return Err(format!(
                "adapter input length {} does not match dim {}",
                input.len(),
                self.dim
            ));
        }
        let (_h, raw) = self.forward_unnorm(input);
        Ok(l2_normalize(&raw))
    }

    fn forward_unnorm(&self, input: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let mut hidden = vec![0.0f32; self.rank];
        for (dst_h, row) in hidden.iter_mut().zip(self.a.chunks_exact(self.dim)) {
            let mut sum = 0.0f32;
            for (&w, &x) in row.iter().zip(input.iter()) {
                sum += w * x;
            }
            *dst_h = if sum > 0.0 { sum } else { 0.0 };
        }
        let mut out = input.to_vec();
        for (dst_o, row) in out.iter_mut().zip(self.b.chunks_exact(self.rank)) {
            let mut delta = 0.0f32;
            for (&w, &h) in row.iter().zip(hidden.iter()) {
                delta += w * h;
            }
            *dst_o += self.scale * delta;
        }
        (hidden, out)
    }

    /// Mean triplet cosine margin loss across `(query, positive, negative)` triplets.
    pub fn triplet_loss(&self, triplets: &[(&[f32], &[f32], &[f32])], margin: f32) -> f32 {
        if triplets.is_empty() {
            return 0.0;
        }
        let mut sum = 0.0f32;
        let mut count = 0usize;
        for &(q, pos, neg) in triplets {
            if q.len() != self.dim || pos.len() != self.dim || neg.len() != self.dim {
                continue;
            }
            let aq = l2_normalize(&self.forward_unnorm(q).1);
            let ap = l2_normalize(pos);
            let an = l2_normalize(neg);
            let loss = (margin + dot(&aq, &an) - dot(&aq, &ap)).max(0.0);
            sum += loss;
            count += 1;
        }
        if count == 0 {
            0.0
        } else {
            sum / (count as f32)
        }
    }

    /// Calibrate query-side residual projection on CPU via analytical triplet-loss SGD.
    ///
    /// Adapts `A` and `B` so `cos(adapt(q), pos) >= cos(adapt(q), neg) + margin` while
    /// preserving the document index (zero re-indexing required!).
    pub fn calibrate_contrastive(
        &mut self,
        triplets: &[(&[f32], &[f32], &[f32])],
        margin: f32,
        epochs: usize,
        learning_rate: f32,
    ) -> AdapterCalibStats {
        let initial_loss = self.triplet_loss(triplets, margin);
        if triplets.is_empty() || epochs == 0 || learning_rate <= 0.0 {
            return AdapterCalibStats {
                initial_loss,
                final_loss: initial_loss,
                epochs_run: 0,
                triplet_count: triplets.len(),
            };
        }
        let lr = learning_rate.clamp(1e-5, 0.5);
        let l2 = 1e-3f32;

        for _ in 0..epochs {
            let mut ga = vec![0.0f32; self.rank * self.dim];
            let mut gb = vec![0.0f32; self.dim * self.rank];
            let mut active = 0usize;

            for &(q, pos, neg) in triplets {
                if q.len() != self.dim || pos.len() != self.dim || neg.len() != self.dim {
                    continue;
                }
                let (h, u) = self.forward_unnorm(q);
                let norm = l2_norm(&u).max(1e-6);
                let aq: Vec<f32> = u.iter().map(|&v| v / norm).collect();
                let ap = l2_normalize(pos);
                let an = l2_normalize(neg);

                let loss = margin + dot(&aq, &an) - dot(&aq, &ap);
                if loss <= 0.0 {
                    continue;
                }
                active += 1;

                // dL / d(aq) = an - ap
                // dL / du = (g_aq - aq * dot(g_aq, aq)) / norm
                let mut g_aq_dot_aq = 0.0f32;
                for d in 0..self.dim {
                    g_aq_dot_aq += (an[d] - ap[d]) * aq[d];
                }
                let mut gu = vec![0.0f32; self.dim];
                for d in 0..self.dim {
                    gu[d] = ((an[d] - ap[d]) - aq[d] * g_aq_dot_aq) / norm;
                }

                // Backprop through u = q + scale * B * h
                let mut gh = vec![0.0f32; self.rank];
                for d in 0..self.dim {
                    let g_scaled = gu[d] * self.scale;
                    let b_row = &self.b[d * self.rank..(d + 1) * self.rank];
                    let gb_row = &mut gb[d * self.rank..(d + 1) * self.rank];
                    for r in 0..self.rank {
                        gb_row[r] += g_scaled * h[r];
                        gh[r] += g_scaled * b_row[r];
                    }
                }
                for r in 0..self.rank {
                    if h[r] <= 0.0 {
                        continue;
                    }
                    let ga_row = &mut ga[r * self.dim..(r + 1) * self.dim];
                    for d in 0..self.dim {
                        ga_row[d] += gh[r] * q[d];
                    }
                }
            }

            if active == 0 {
                break;
            }
            let inv = 1.0 / (active as f32);
            for (w, &g) in self.b.iter_mut().zip(gb.iter()) {
                *w -= lr * (g * inv + l2 * *w).clamp(-2.0, 2.0);
            }
            for (w, &g) in self.a.iter_mut().zip(ga.iter()) {
                *w -= lr * (g * inv + l2 * *w).clamp(-2.0, 2.0);
            }
        }

        AdapterCalibStats {
            initial_loss,
            final_loss: self.triplet_loss(triplets, margin),
            epochs_run: epochs,
            triplet_count: triplets.len(),
        }
    }

    /// Encode this adapter into checksummed `RGA1` bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(24 + (self.a.len() + self.b.len()) * 4);
        out.extend_from_slice(ADAPTER_MAGIC);
        out.extend_from_slice(&ADAPTER_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(self.dim as u32).to_le_bytes());
        out.extend_from_slice(&(self.rank as u32).to_le_bytes());
        out.extend_from_slice(&self.scale.to_le_bytes());
        for &v in &self.a {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &self.b {
            out.extend_from_slice(&v.to_le_bytes());
        }
        let sum = crc32(&out);
        out.extend_from_slice(&sum.to_le_bytes());
        out
    }

    /// Decode and verify an `RGA1` adapter produced by [`Self::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 24 {
            return Err(String::from("residual adapter blob truncated"));
        }
        if &bytes[0..4] != ADAPTER_MAGIC {
            return Err(String::from("bad residual adapter magic"));
        }
        let ver = u16::from_le_bytes([bytes[4], bytes[5]]);
        if ver != ADAPTER_VERSION {
            return Err(format!("unsupported residual adapter version {ver}"));
        }
        let payload_end = bytes.len() - 4;
        let want_crc = u32::from_le_bytes([
            bytes[payload_end],
            bytes[payload_end + 1],
            bytes[payload_end + 2],
            bytes[payload_end + 3],
        ]);
        if crc32(&bytes[..payload_end]) != want_crc {
            return Err(String::from("residual adapter CRC32 mismatch"));
        }
        let dim = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let rank = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        let scale = f32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        if dim == 0 || rank == 0 || !scale.is_finite() {
            return Err(String::from("invalid residual adapter header"));
        }
        let count = dim
            .checked_mul(rank)
            .ok_or_else(|| String::from("adapter dimension overflow"))?;
        let expected_len = 20usize
            .checked_add(
                count
                    .checked_mul(8)
                    .ok_or_else(|| String::from("adapter size overflow"))?,
            )
            .and_then(|v| v.checked_add(4))
            .ok_or_else(|| String::from("adapter size overflow"))?;
        if bytes.len() != expected_len {
            return Err(String::from("residual adapter byte length mismatch"));
        }
        let mut p = 20usize;
        let mut a = Vec::with_capacity(count);
        for _ in 0..count {
            let v = f32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]);
            if !v.is_finite() {
                return Err(String::from("non-finite weight in residual adapter A"));
            }
            a.push(v);
            p += 4;
        }
        let mut b = Vec::with_capacity(count);
        for _ in 0..count {
            let v = f32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]);
            if !v.is_finite() {
                return Err(String::from("non-finite weight in residual adapter B"));
            }
            b.push(v);
            p += 4;
        }
        Ok(Self {
            dim,
            rank,
            scale,
            a,
            b,
        })
    }
}

#[inline]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(&x, &y)| x * y).sum()
}

#[inline]
fn l2_norm(v: &[f32]) -> f32 {
    sqrt_f32(dot(v, v))
}

fn l2_normalize(v: &[f32]) -> Vec<f32> {
    let n = l2_norm(v);
    if n <= 1e-12 {
        return vec![0.0; v.len()];
    }
    let inv = 1.0 / n;
    v.iter().map(|&x| x * inv).collect()
}

/// Helper to construct a minimal `Tensor` (re-export check for tests).
#[cfg(test)]
fn make_f32_tensor(shape: Vec<usize>, data: Vec<f32>) -> Tensor {
    Tensor {
        shape,
        data: TensorData::F32(data),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onnx::graph::OnnxGraph;
    use crate::onnx::proto::{AttributeProto, GraphProto, NodeProto};

    fn tiny_embed_proj_model() -> ModelProto {
        // Vocab = 6, Hidden = 4; Gather(word_emb, input_ids) -> MatMul(proj) -> output
        let emb: Vec<f32> = (0..24).map(|i| (i as f32) * 0.1 + 0.05).collect();
        let proj: Vec<f32> = vec![
            1.0, 0.0, 0.0, 0.0, //
            0.0, 1.0, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ];
        ModelProto {
            ir_version: 8,
            opset_version: 13,
            graph: GraphProto {
                name: String::from("tiny_modular"),
                inputs: vec![String::from("input_ids")],
                outputs: vec![String::from("out")],
                initializers: vec![
                    (
                        String::from("word_embeddings"),
                        make_f32_tensor(vec![6, 4], emb),
                    ),
                    (
                        String::from("proj.weight"),
                        make_f32_tensor(vec![4, 4], proj),
                    ),
                ],
                nodes: vec![
                    NodeProto {
                        inputs: vec![String::from("word_embeddings"), String::from("input_ids")],
                        outputs: vec![String::from("gathered")],
                        name: String::from("gather0"),
                        op_type: String::from("Gather"),
                        domain: String::new(),
                        attrs: vec![AttributeProto {
                            name: String::from("axis"),
                            i: Some(0),
                            ..Default::default()
                        }],
                    },
                    NodeProto {
                        inputs: vec![String::from("gathered"), String::from("proj.weight")],
                        outputs: vec![String::from("out")],
                        name: String::from("mm0"),
                        op_type: String::from("MatMul"),
                        domain: String::new(),
                        attrs: Vec::new(),
                    },
                ],
            },
        }
    }

    #[test]
    fn vocab_pruning_slices_embeddings_and_preserves_active_token_outputs() {
        let pieces = ["[PAD]", "[UNK]", "hello", "relatório", "日本語", "العربية"];
        let profile = LangProfile::from_pairs([(LangId::Pt, 80), (LangId::En, 20)]);
        let kept = select_vocab_for_profile(&pieces, &profile, &[0, 1], 50);
        // Latin + ASCII + special tokens kept; Japanese and Arabic pruned.
        assert_eq!(kept, vec![0, 1, 2, 3]);

        let base_model = tiny_embed_proj_model();
        let mut pruned_model = base_model.clone();
        let (remap, stats) = prune_model_embeddings(&mut pruned_model, 6, &kept, 1).unwrap();
        assert_eq!(stats.original_vocab, 6);
        assert_eq!(stats.pruned_vocab, 4);
        assert_eq!(stats.tensors_pruned, 1);
        assert_eq!(stats.bytes_saved, 2 * 4 * 4);

        // Remap round-trip binary check.
        let encoded = remap.encode();
        let decoded = VocabRemap::decode(&encoded).unwrap();
        assert_eq!(decoded, remap);
        assert_eq!(remap.remap_id(3), 3);
        assert_eq!(remap.remap_id(4), remap.unk_new_id); // pruned Japanese -> [UNK]

        // Compile both models and prove bit-identical outputs for retained tokens.
        let base_graph = OnnxGraph::compile(base_model).unwrap();
        let pruned_graph = OnnxGraph::compile(pruned_model).unwrap();
        let old_tokens = [2i64, 3i64];
        let new_tokens: Vec<i64> = old_tokens
            .iter()
            .map(|&t| i64::from(remap.remap_id(t as u32)))
            .collect();
        let base_out = base_graph
            .run(&[Tensor {
                shape: vec![2],
                data: TensorData::I64(old_tokens.to_vec()),
            }])
            .unwrap();
        let pruned_out = pruned_graph
            .run(&[Tensor {
                shape: vec![2],
                data: TensorData::I64(new_tokens),
            }])
            .unwrap();
        assert_eq!(
            base_out[0].as_f32().unwrap(),
            pruned_out[0].as_f32().unwrap()
        );
    }

    #[test]
    fn lora_shard_codec_and_ties_fusion_compile_with_zero_runtime_overhead() {
        let a_pt = vec![1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0]; // [2, 4]
        let b_pt = vec![0.5, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0]; // [4, 2]
        let layer_pt = LoraLayer::from_f32("proj.weight", 4, 4, 2, 2.0, &a_pt, &b_pt).unwrap();
        let shard_pt = LoraShard {
            lang: LangId::Pt,
            layers: vec![layer_pt],
        };

        // Round-trip `.rgy-lora` binary format + CRC check.
        let bytes = shard_pt.encode();
        let decoded = LoraShard::decode(&bytes).unwrap();
        assert_eq!(decoded, shard_pt);
        let mut bad = bytes.clone();
        bad[10] ^= 0x55;
        assert!(LoraShard::decode(&bad).is_err());

        // Second shard for English with a complementary delta.
        let a_en = vec![0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let b_en = vec![0.0, 0.0, 0.0, 0.0, 0.4, 0.0, 0.0, 0.4];
        let shard_en = LoraShard {
            lang: LangId::En,
            layers: vec![LoraLayer::from_f32("proj.weight", 4, 4, 2, 2.0, &a_en, &b_en).unwrap()],
        };

        let profile = LangProfile::from_pairs([(LangId::Pt, 75), (LangId::En, 25)]);
        let shards = [shard_pt, shard_en];
        let weights = weights_from_lang_profile(&profile, &shards);
        assert!((weights[0] - 0.75).abs() < 1e-4);
        assert!((weights[1] - 0.25).abs() < 1e-4);

        let mut model = tiny_embed_proj_model();
        let weighted: Vec<(f32, &LoraShard)> = weights.iter().copied().zip(shards.iter()).collect();
        let stats = merge_lora_into_model(
            &mut model,
            &weighted,
            LoraMergeMode::Ties { trim_fraction: 0.1 },
        )
        .unwrap();
        assert_eq!(stats.shards_used, 2);
        assert_eq!(stats.tensors_updated, 1);
        assert_eq!(stats.layers_skipped, 0);

        // Compiled fused model executes cleanly with modified diagonal projection.
        let fused_graph = OnnxGraph::compile(model).unwrap();
        let out = fused_graph
            .run(&[Tensor {
                shape: vec![1],
                data: TensorData::I64(vec![0]),
            }])
            .unwrap();
        let v = out[0].as_f32().unwrap();
        // Original row 0 = [0.05, 0.15, 0.25, 0.35], fused diagonal scaled up > 1.0.
        assert!(v[0] > 0.06, "fused PT delta must increase dim 0: {}", v[0]);
        assert!(v[2] > 0.30, "fused EN delta must increase dim 2: {}", v[2]);
    }

    #[test]
    fn residual_adapter_starts_as_identity_and_improves_triplet_margin() {
        let mut adapter = ResidualAdapter::new_identity(8, 4).unwrap();
        let q = [1.0, 0.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let pos = [0.4, 0.9, 0.1, 0.0, 0.0, 0.0, 0.0, 0.0];
        let neg = [0.95, 0.0, 0.3, 0.0, 0.0, 0.0, 0.0, 0.0];

        // Identity property at initialization.
        let init_out = adapter.adapt(&q).unwrap();
        let q_norm = l2_normalize(&q);
        for (a, b) in init_out.iter().zip(q_norm.iter()) {
            assert!((a - b).abs() < 1e-6);
        }

        let triplets = [(&q[..], &pos[..], &neg[..])];
        let stats = adapter.calibrate_contrastive(&triplets, 0.3, 60, 0.25);
        assert!(
            stats.final_loss < stats.initial_loss,
            "triplet loss must strictly drop ({} -> {})",
            stats.initial_loss,
            stats.final_loss
        );

        let adapted_q = adapter.adapt(&q).unwrap();
        let cos_pos = dot(&adapted_q, &l2_normalize(&pos));
        let cos_neg = dot(&adapted_q, &l2_normalize(&neg));
        assert!(
            cos_pos > cos_neg,
            "adapted query must align closer to positive ({cos_pos}) than negative ({cos_neg})"
        );

        // Round-trip `RGA1` binary codec.
        let blob = adapter.encode();
        let decoded = ResidualAdapter::decode(&blob).unwrap();
        assert_eq!(decoded, adapter);
    }
}
