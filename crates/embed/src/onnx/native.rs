// SPDX-License-Identifier: AGPL-3.0-only

//! Native `#![no_std]` clean-room ONNX backend implementing [`OnnxBackend`].
//!
//! Replaces external `tract-*` crates with an in-house `#![no_std]` + `alloc`
//! ONNX graph compiler and SIMD executor (`rgy-par`). Holds zero external
//! runtime dependencies and compiles cleanly on bare-metal targets
//! (`x86_64-unknown-none`).

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use rgy_core::token::fold_preserving;

use super::graph::OnnxGraph;
use super::tensor::Tensor;
use crate::onnx::{OnnxBackend, OnnxStatus};
use crate::registry::{ModelSpec, PoolingKind, TokenizerKind};
use crate::tokenizer::Tokenizer;
use crate::tokenizer::unigram::Unigram;
use crate::tokenizer::wordpiece::{WordPiece, WordPieceConfig};

fn build_tokenizer(vocab: &str, spec: &ModelSpec) -> Result<Tokenizer, String> {
    let max_tokens = spec.card.max_tokens as usize;
    match spec.tokenizer_kind {
        TokenizerKind::WordPieceUncased => WordPiece::from_vocab_with_config(
            vocab,
            max_tokens,
            WordPieceConfig {
                lowercase: true,
                strip_accents: true,
            },
        )
        .map(Tokenizer::WordPiece),
        TokenizerKind::WordPieceCased => WordPiece::from_vocab_with_config(
            vocab,
            max_tokens,
            WordPieceConfig {
                lowercase: false,
                strip_accents: false,
            },
        )
        .map(Tokenizer::WordPiece),
        TokenizerKind::SentencePieceUnigram => {
            Unigram::from_tokenizer_json(vocab, max_tokens, spec.pad_id)
                .map(alloc::boxed::Box::new)
                .map(Tokenizer::Unigram)
        }
    }
    .map_err(|e| format!("the vocabulary is not readable: {e}"))
}

fn build_input_tensors(
    rows: usize,
    length: usize,
    input_count: usize,
    ids: Vec<i64>,
    mask: Vec<i64>,
    types: Option<Vec<i64>>,
) -> Result<Vec<Tensor>, OnnxStatus> {
    let shape = vec![rows, length];
    let mut inputs = Vec::with_capacity(3);
    inputs.push(Tensor::from_i64(shape.clone(), ids).map_err(|_| OnnxStatus::BackendFailure)?);
    inputs.push(Tensor::from_i64(shape.clone(), mask).map_err(|_| OnnxStatus::BackendFailure)?);
    if input_count >= 3 {
        let t = types.unwrap_or_else(|| vec![0i64; rows * length]);
        inputs.push(Tensor::from_i64(shape, t).map_err(|_| OnnxStatus::BackendFailure)?);
    }
    Ok(inputs)
}

/// A local ONNX embedding model executed on the clean-room `#![no_std]` runtime.
pub struct NativeOnnxBackend {
    graph: OnnxGraph,
    tokenizer: Tokenizer,
    dim: u16,
    max_tokens: usize,
    pooling: PoolingKind,
}

impl NativeOnnxBackend {
    /// Load an embedder from in-memory ONNX bytes and vocabulary text (`#![no_std]`).
    pub fn from_bytes_with_spec(
        bytes: &[u8],
        vocab: &str,
        spec: &ModelSpec,
    ) -> Result<Self, String> {
        let tokenizer = build_tokenizer(vocab, spec)?;
        let graph = OnnxGraph::from_bytes(bytes)?;
        Ok(Self {
            graph,
            tokenizer,
            dim: spec.card.dim,
            max_tokens: spec.card.max_tokens as usize,
            pooling: spec.pooling,
        })
    }

    /// Load a model and its vocabulary using default WordPiece uncased settings.
    #[cfg(feature = "std")]
    pub fn load(
        model: &std::path::Path,
        vocab: &str,
        dim: u16,
        max_tokens: usize,
    ) -> Result<Self, String> {
        let tokenizer = WordPiece::from_vocab(vocab, max_tokens)
            .map(Tokenizer::WordPiece)
            .map_err(|e| format!("the vocabulary is not readable: {e}"))?;
        let graph = OnnxGraph::from_path(model)?;
        Ok(Self {
            graph,
            tokenizer,
            dim,
            max_tokens,
            pooling: PoolingKind::Mean,
        })
    }

    /// Load a model and its vocabulary using the pinned [`ModelSpec`].
    #[cfg(feature = "std")]
    pub fn load_with_spec(
        model: &std::path::Path,
        vocab: &str,
        spec: &ModelSpec,
    ) -> Result<Self, String> {
        let tokenizer = build_tokenizer(vocab, spec)?;
        let graph = OnnxGraph::from_path(model)?;
        Ok(Self {
            graph,
            tokenizer,
            dim: spec.card.dim,
            max_tokens: spec.card.max_tokens as usize,
            pooling: spec.pooling,
        })
    }

    /// Runs a single document forward pass and pools contextualized chunk vectors directly
    /// over token index spans `(start_tok, end_tok)` ("Late Chunking"), L2-normalized.
    pub fn embed_late_chunks(
        &mut self,
        full_text: &[u8],
        token_spans: &[(usize, usize)],
    ) -> Result<Vec<Vec<f32>>, OnnxStatus> {
        if token_spans.is_empty() {
            return Ok(Vec::new());
        }
        let encoded = self.tokenizer.encode(full_text);
        let length = encoded.ids.len().clamp(1, self.max_tokens);
        let keep = encoded.ids.len().min(length);
        let pad = i64::from(self.tokenizer.pad_id());
        let mut ids = vec![pad; length];
        let mut mask = vec![0i64; length];
        for i in 0..keep {
            ids[i] = i64::from(encoded.ids[i]);
            mask[i] = 1;
        }
        let inputs = build_input_tensors(1, length, self.graph.input_count(), ids, mask, None)?;
        let outputs = self
            .graph
            .run(&inputs)
            .map_err(|_| OnnxStatus::BackendFailure)?;
        let output = outputs.first().ok_or(OnnxStatus::BackendFailure)?;
        let flat = output
            .to_f32_vec()
            .map_err(|_| OnnxStatus::BackendFailure)?;
        let hidden = usize::from(self.dim);

        let mut result = Vec::with_capacity(token_spans.len());
        for &(s_tok, e_tok) in token_spans {
            let s = s_tok.min(keep);
            let e = e_tok.min(keep).max(s);
            let mut sum = vec![0.0f32; hidden];
            if e > s {
                for tok in s..e {
                    let base = tok * hidden;
                    if base + hidden > flat.len() {
                        return Err(OnnxStatus::BackendFailure);
                    }
                    for (dst, &src) in sum.iter_mut().zip(&flat[base..base + hidden]) {
                        *dst += src;
                    }
                }
                let inv = 1.0 / ((e - s) as f32);
                for dst in &mut sum {
                    *dst *= inv;
                }
                let _ = crate::embedder::norm::l2_normalize_in_place(&mut sum);
            }
            result.push(sum);
        }
        Ok(result)
    }

    /// Returns all non-padding L2-normalized per-token hidden vectors `(flat_f32, n_tokens)`
    /// for Tier-3 multi-vector (`MaxSim`) indexing/scoring.
    pub fn embed_token_vectors(&mut self, text: &[u8]) -> Result<(Vec<f32>, usize), OnnxStatus> {
        let encoded = self.tokenizer.encode(text);
        let keep = encoded.ids.len().clamp(1, self.max_tokens);
        let pad = i64::from(self.tokenizer.pad_id());
        let mut ids = vec![pad; keep];
        let mut mask = vec![0i64; keep];
        let real = encoded.ids.len().min(keep);
        for i in 0..real {
            ids[i] = i64::from(encoded.ids[i]);
            mask[i] = 1;
        }
        let inputs = build_input_tensors(1, keep, self.graph.input_count(), ids, mask, None)?;
        let outputs = self
            .graph
            .run(&inputs)
            .map_err(|_| OnnxStatus::BackendFailure)?;
        let output = outputs.first().ok_or(OnnxStatus::BackendFailure)?;
        let flat = output
            .to_f32_vec()
            .map_err(|_| OnnxStatus::BackendFailure)?;
        let hidden = usize::from(self.dim);
        let n_out = real.max(1);
        if n_out * hidden > flat.len() {
            return Err(OnnxStatus::BackendFailure);
        }
        let mut out = flat[..n_out * hidden].to_vec();
        for t in 0..n_out {
            let slice = &mut out[t * hidden..(t + 1) * hidden];
            if !crate::embedder::norm::l2_normalize_in_place(slice) {
                slice.fill(0.0);
            }
        }
        Ok((out, n_out))
    }

    /// Expose tokenizer's id count helper for late chunking span mapping.
    pub fn encode_token_ids(&self, text: &[u8]) -> Vec<u32> {
        self.tokenizer.encode(text).ids
    }
}

fn pool_hidden_slice(
    flat: &[f32],
    mask: &[i64],
    rows: usize,
    length: usize,
    hidden: usize,
    pooling: PoolingKind,
    out: &mut [f32],
) -> Result<(), OnnxStatus> {
    let mut sum = vec![0f32; hidden];
    for row in 0..rows {
        match pooling {
            PoolingKind::Cls => {
                let base = (row * length) * hidden;
                if base + hidden > flat.len() {
                    return Err(OnnxStatus::BackendFailure);
                }
                out[row * hidden..(row + 1) * hidden].copy_from_slice(&flat[base..base + hidden]);
            }
            PoolingKind::Mean => {
                sum.fill(0.0);
                let mut count = 0f32;
                for token in 0..length {
                    if mask[row * length + token] == 0 {
                        continue;
                    }
                    let base = (row * length + token) * hidden;
                    if base + hidden > flat.len() {
                        return Err(OnnxStatus::BackendFailure);
                    }
                    for (dst, &src) in sum.iter_mut().zip(&flat[base..base + hidden]) {
                        *dst += src;
                    }
                    count += 1.0;
                }
                if count == 0.0 {
                    return Err(OnnxStatus::BackendFailure);
                }
                let inv = 1.0 / count;
                for (dst, &s) in out[row * hidden..(row + 1) * hidden].iter_mut().zip(&sum) {
                    *dst = s * inv;
                }
            }
        }
    }
    Ok(())
}

impl OnnxBackend for NativeOnnxBackend {
    fn dim(&self) -> u16 {
        self.dim
    }

    fn token_count(&self, text: &[u8]) -> usize {
        self.tokenizer.encode(text).len()
    }

    fn tokenize_batch(&self, texts: &[&[u8]]) -> Option<Vec<Vec<u32>>> {
        Some(texts.iter().map(|t| self.tokenizer.encode(t).ids).collect())
    }

    fn embed_tokenized(&mut self, token_ids: &[&[u32]], out: &mut [f32]) -> Result<(), OnnxStatus> {
        if token_ids.is_empty() {
            return Ok(());
        }
        let dim = usize::from(self.dim);
        let rows = token_ids.len();
        if out.len() < rows * dim {
            return Err(OnnxStatus::OutputTooSmall);
        }
        let length = token_ids
            .iter()
            .map(|s| s.len())
            .max()
            .unwrap_or(0)
            .clamp(1, self.max_tokens);

        let pad = i64::from(self.tokenizer.pad_id());
        let mut ids = vec![pad; rows * length];
        let mut mask = vec![0i64; rows * length];
        for (row, seq) in token_ids.iter().enumerate() {
            let keep = seq.len().min(length);
            for index in 0..keep {
                ids[row * length + index] = i64::from(seq[index]);
                mask[row * length + index] = 1;
            }
        }

        let inputs = build_input_tensors(
            rows,
            length,
            self.graph.input_count(),
            ids,
            mask.clone(),
            None,
        )?;
        let outputs = self
            .graph
            .run(&inputs)
            .map_err(|_| OnnxStatus::BackendFailure)?;
        let output = outputs.first().ok_or(OnnxStatus::BackendFailure)?;
        let flat = output
            .to_f32_vec()
            .map_err(|_| OnnxStatus::BackendFailure)?;
        if output.ndim() == 2 && output.shape[0] == rows && output.shape[1] == dim {
            out[..rows * dim].copy_from_slice(&flat[..rows * dim]);
            return Ok(());
        }
        pool_hidden_slice(&flat, &mask, rows, length, dim, self.pooling, out)
    }

    fn embed(&mut self, texts: &[&[u8]], out: &mut [f32]) -> Result<(), OnnxStatus> {
        if texts.is_empty() {
            return Ok(());
        }
        let encoded: Vec<Vec<u32>> = texts.iter().map(|t| self.tokenizer.encode(t).ids).collect();
        let refs: Vec<&[u32]> = encoded.iter().map(Vec::as_slice).collect();
        self.embed_tokenized(&refs, out)
    }

    fn score(
        &mut self,
        _query: &[u8],
        _passages: &[&[u8]],
        _out: &mut [f32],
    ) -> Result<(), OnnxStatus> {
        Err(OnnxStatus::ModelUnavailable)
    }
}

/// The folded text a model sees, for diagnostics.
pub fn folded(text: &[u8]) -> String {
    String::from_utf8_lossy(&fold_preserving(text)).into_owned()
}

/// A local ONNX cross-encoder executed on the clean-room `#![no_std]` runtime.
pub struct NativeCrossEncoder {
    graph: OnnxGraph,
    tokenizer: Tokenizer,
    max_tokens: usize,
}

impl NativeCrossEncoder {
    /// Load a cross-encoder from in-memory ONNX bytes and vocabulary (`#![no_std]`).
    pub fn from_bytes_with_spec(
        bytes: &[u8],
        vocab: &str,
        spec: &ModelSpec,
    ) -> Result<Self, String> {
        let tokenizer = build_tokenizer(vocab, spec)?;
        let graph = OnnxGraph::from_bytes(bytes)?;
        Ok(Self {
            graph,
            tokenizer,
            max_tokens: spec.card.max_tokens as usize,
        })
    }

    /// Load a cross-encoder and its vocabulary using default WordPiece uncased settings.
    #[cfg(feature = "std")]
    pub fn load(model: &std::path::Path, vocab: &str, max_tokens: usize) -> Result<Self, String> {
        let tokenizer = WordPiece::from_vocab(vocab, max_tokens)
            .map(Tokenizer::WordPiece)
            .map_err(|e| format!("the vocabulary is not readable: {e}"))?;
        let graph = OnnxGraph::from_path(model)?;
        Ok(Self {
            graph,
            tokenizer,
            max_tokens,
        })
    }

    /// Load a cross-encoder using the pinned [`ModelSpec`].
    #[cfg(feature = "std")]
    pub fn load_with_spec(
        model: &std::path::Path,
        vocab: &str,
        spec: &ModelSpec,
    ) -> Result<Self, String> {
        let tokenizer = build_tokenizer(vocab, spec)?;
        let graph = OnnxGraph::from_path(model)?;
        Ok(Self {
            graph,
            tokenizer,
            max_tokens: spec.card.max_tokens as usize,
        })
    }
}

impl OnnxBackend for NativeCrossEncoder {
    fn dim(&self) -> u16 {
        1
    }

    fn token_count(&self, text: &[u8]) -> usize {
        self.tokenizer.encode(text).len()
    }

    fn embed(&mut self, _texts: &[&[u8]], _out: &mut [f32]) -> Result<(), OnnxStatus> {
        Err(OnnxStatus::ModelUnavailable)
    }

    fn tokenize_pairs(
        &self,
        query: &[u8],
        passages: &[&[u8]],
    ) -> Option<Vec<crate::tokenizer::wordpiece::Encoded>> {
        let query_ids = self.tokenizer.encode_raw_pieces(query);
        Some(
            passages
                .iter()
                .map(|passage| self.tokenizer.encode_pair_with_first(&query_ids, passage))
                .collect(),
        )
    }

    fn score_tokenized(
        &mut self,
        encoded: &[crate::tokenizer::wordpiece::Encoded],
        out: &mut [f32],
    ) -> Result<(), OnnxStatus> {
        if encoded.is_empty() {
            return Ok(());
        }
        if out.len() < encoded.len() {
            return Err(OnnxStatus::OutputTooSmall);
        }
        let lengths: Vec<usize> = encoded.iter().map(|e| e.ids.len()).collect();
        let batches = crate::embedder::batch::plan_batches(&lengths, 4096, 16);
        let pad = i64::from(self.tokenizer.pad_id());

        for batch in batches {
            if batch.items.is_empty() {
                continue;
            }
            let length = batch
                .items
                .iter()
                .map(|&idx| encoded[idx].ids.len())
                .max()
                .unwrap_or(1)
                .clamp(1, self.max_tokens);
            let rows = batch.items.len();
            let mut ids = vec![pad; rows * length];
            let mut mask = vec![0i64; rows * length];
            let mut types = vec![0i64; rows * length];
            for (row, &orig_idx) in batch.items.iter().enumerate() {
                let pair = &encoded[orig_idx];
                let keep = pair.ids.len().min(length);
                for index in 0..keep {
                    ids[row * length + index] = i64::from(pair.ids[index]);
                    mask[row * length + index] = 1;
                    types[row * length + index] = i64::from(pair.token_types[index]);
                }
            }

            let inputs = build_input_tensors(
                rows,
                length,
                self.graph.input_count(),
                ids,
                mask,
                Some(types),
            )?;
            let outputs = self
                .graph
                .run(&inputs)
                .map_err(|_| OnnxStatus::BackendFailure)?;
            let output = outputs.first().ok_or(OnnxStatus::BackendFailure)?;
            let flat = output
                .to_f32_vec()
                .map_err(|_| OnnxStatus::BackendFailure)?;
            if flat.len() < rows {
                return Err(OnnxStatus::BackendFailure);
            }
            let cols = flat.len() / rows;
            for (row, &orig_idx) in batch.items.iter().enumerate() {
                out[orig_idx] = flat[row * cols];
            }
        }
        Ok(())
    }

    fn score(
        &mut self,
        query: &[u8],
        passages: &[&[u8]],
        out: &mut [f32],
    ) -> Result<(), OnnxStatus> {
        if passages.is_empty() {
            return Ok(());
        }
        if out.len() < passages.len() {
            return Err(OnnxStatus::OutputTooSmall);
        }
        let encoded = self.tokenize_pairs(query, passages).unwrap_or_default();
        self.score_tokenized(&encoded, out)
    }
}

/// The text a model's tokenizer would see, for diagnostics.
pub fn folded_preview(text: &[u8]) -> String {
    let mut out = folded(text);
    if out.len() > 120 {
        out.truncate(out.floor_char_boundary(120));
        out.push('…');
    }
    out
}

#[cfg(test)]
fn batch_len(tokenizer: &Tokenizer, texts: &[&[u8]], max_tokens: usize) -> usize {
    let mut longest = 0usize;
    for text in texts {
        let count = tokenizer.encode(text).len();
        if count > longest {
            longest = count;
        }
    }
    longest.clamp(1, max_tokens)
}

#[cfg(test)]
mod tests {
    use super::super::proto::test_builder::*;
    use super::*;
    use crate::model::{Card, Quantisation};

    fn test_spec(dim: u16, kind: crate::registry::ModelKind, pooling: PoolingKind) -> ModelSpec {
        let mut card = Card::new("test/mini-transformer", dim, &"0".repeat(64));
        card.max_tokens = 16;
        card.quantisation = Quantisation::Fp32;
        ModelSpec {
            card,
            kind,
            vocab_sha256: String::new(),
            vocab_bytes: 0,
            weights_name: String::from("model.onnx"),
            vocab_name: String::from("vocab.txt"),
            source: String::new(),
            vocab_source: String::new(),
            summary: String::from("synthetic test transformer"),
            tokenizer_kind: TokenizerKind::WordPieceUncased,
            pooling,
            pad_id: 0,
            query_prefix: String::new(),
            passage_prefix: String::new(),
            languages: vec![String::from("*")],
            matryoshka_dims: Vec::new(),
            supports_late_chunking: true,
        }
    }

    const MINI_VOCAB: &str = "[PAD]\n[UNK]\n[CLS]\n[SEP]\nhello\nworld\nrust\n";

    #[test]
    fn the_batch_is_as_long_as_the_longest_text() {
        let tokenizer = Tokenizer::WordPiece(
            WordPiece::from_vocab("[UNK]\n[CLS]\n[SEP]\nhello\n", 64).unwrap(),
        );
        assert_eq!(batch_len(&tokenizer, &[b"hello", b"hello hello"], 64), 4);
        assert_eq!(batch_len(&tokenizer, &[b"hello"], 64), 3);
    }

    #[test]
    fn the_batch_fits_the_window() {
        let tokenizer =
            Tokenizer::WordPiece(WordPiece::from_vocab("[UNK]\n[CLS]\n[SEP]\nhello\n", 4).unwrap());
        assert_eq!(batch_len(&tokenizer, &[b"hello hello hello"], 4), 4);
    }

    #[test]
    fn folded_preview_never_slices_inside_multibyte_utf8() {
        let mut s = "a".repeat(119);
        s.push_str("—x");
        let p = folded_preview(s.as_bytes());
        assert!(p.ends_with('…'));
        assert_eq!(p.len(), 119 + '…'.len_utf8());
    }

    #[test]
    fn end_to_end_fp32_transformer_embed_late_chunks_and_tokens() {
        // 7-token vocab, dim=4 transformer:
        // Gather(emb, ids) -> LayerNormalization -> Q/K/V MatMul -> Softmax(QK^T * 0.5 + mask_bias) -> V
        // -> Gelu FFN -> Residual Add -> hidden [B, S, 4]
        let emb_data: Vec<f32> = (0..7 * 4).map(|i| ((i as f32) * 0.13) - 1.5).collect();
        let gamma = [1.0f32, 1.0, 1.0, 1.0];
        let beta = [0.0f32, 0.0, 0.0, 0.0];
        let w_proj: Vec<f32> = vec![
            0.5, 0.1, -0.2, 0.0, 0.0, 0.6, 0.1, -0.1, -0.1, 0.0, 0.5, 0.2, 0.2, -0.1, 0.0, 0.4,
        ];
        let b_proj = [0.05f32, -0.05, 0.02, 0.0];

        let pb = encode_model(
            17,
            &["input_ids", "attention_mask"],
            &["last_hidden_state"],
            &[
                encode_tensor_f32("emb", &[7, 4], &emb_data),
                encode_tensor_f32("gamma", &[4], &gamma),
                encode_tensor_f32("beta", &[4], &beta),
                encode_tensor_f32("wq", &[4, 4], &w_proj),
                encode_tensor_f32("wk", &[4, 4], &w_proj),
                encode_tensor_f32("wv", &[4, 4], &w_proj),
                encode_tensor_f32("b_ffn", &[4], &b_proj),
                encode_tensor_f32("scale", &[], &[0.5]),
            ],
            &[
                encode_node(
                    "Gather",
                    "tok_emb",
                    &["emb", "input_ids"],
                    &["x0"],
                    &[encode_attr_int("axis", 0)],
                ),
                encode_node(
                    "LayerNormalization",
                    "ln0",
                    &["x0", "gamma", "beta"],
                    &["ln_out"],
                    &[
                        encode_attr_int("axis", -1),
                        encode_attr_float("epsilon", 1e-5),
                    ],
                ),
                encode_node("MatMul", "q_mm", &["ln_out", "wq"], &["q"], &[]),
                encode_node("MatMul", "k_mm", &["ln_out", "wk"], &["k"], &[]),
                encode_node("MatMul", "v_mm", &["ln_out", "wv"], &["v"], &[]),
                encode_node(
                    "Transpose",
                    "k_t",
                    &["k"],
                    &["kt"],
                    &[encode_attr_ints("perm", &[0, 2, 1])],
                ),
                encode_node("MatMul", "qk", &["q", "kt"], &["scores_raw"], &[]),
                encode_node(
                    "Mul",
                    "qk_scaled",
                    &["scores_raw", "scale"],
                    &["scores"],
                    &[],
                ),
                encode_node(
                    "Softmax",
                    "attn_sm",
                    &["scores"],
                    &["probs"],
                    &[encode_attr_int("axis", -1)],
                ),
                encode_node("MatMul", "ctx", &["probs", "v"], &["attn"], &[]),
                encode_node("Gelu", "gelu", &["attn"], &["ffn"], &[]),
                encode_node("Add", "ffn_b", &["ffn", "b_ffn"], &["ffn_out"], &[]),
                encode_node(
                    "Add",
                    "res",
                    &["ln_out", "ffn_out"],
                    &["last_hidden_state"],
                    &[],
                ),
            ],
        );

        let spec = test_spec(4, crate::registry::ModelKind::Embedder, PoolingKind::Mean);
        let mut backend = NativeOnnxBackend::from_bytes_with_spec(&pb, MINI_VOCAB, &spec).unwrap();
        let mut out = vec![0.0f32; 8];
        backend.embed(&[b"hello world", b"rust"], &mut out).unwrap();
        assert!(out.iter().all(|v| v.is_finite()));
        assert_ne!(&out[0..4], &out[4..8]);

        // Verify Late Chunking & token vector extraction on the same model.
        let late = backend
            .embed_late_chunks(b"hello world rust", &[(0, 2), (2, 4)])
            .unwrap();
        assert_eq!(late.len(), 2);
        let (tok_vecs, n_toks) = backend.embed_token_vectors(b"hello world").unwrap();
        assert_eq!(n_toks, 4); // [CLS], hello, world, [SEP]
        assert_eq!(tok_vecs.len(), 16);
    }

    #[test]
    fn end_to_end_fp16_and_int8_quantized_transformer_parity() {
        let emb: Vec<f32> = (0..7 * 4).map(|i| ((i as f32) * 0.2) - 1.2).collect();
        let w: Vec<f32> = vec![
            0.4, -0.2, 0.1, 0.3, 0.1, 0.5, -0.3, 0.0, -0.2, 0.2, 0.6, 0.1, 0.0, -0.1, 0.2, 0.5,
        ];
        let b = [0.1f32, -0.05, 0.02, 0.08];

        // 1. FP32 reference graph.
        let pb_f32 = encode_model(
            17,
            &["input_ids", "attention_mask"],
            &["out"],
            &[
                encode_tensor_f32("emb", &[7, 4], &emb),
                encode_tensor_f32("w", &[4, 4], &w),
                encode_tensor_f32("b", &[4], &b),
            ],
            &[
                encode_node("Gather", "g", &["emb", "input_ids"], &["h0"], &[]),
                encode_node("MatMul", "mm", &["h0", "w"], &["h1"], &[]),
                encode_node("Add", "add", &["h1", "b"], &["h2"], &[]),
                encode_node("Tanh", "act", &["h2"], &["out"], &[]),
            ],
        );

        // 2. FP16 variant.
        let pb_f16 = encode_model(
            17,
            &["input_ids", "attention_mask"],
            &["out"],
            &[
                encode_tensor_f16("emb", &[7, 4], &emb),
                encode_tensor_f16("w", &[4, 4], &w),
                encode_tensor_f16("b", &[4], &b),
            ],
            &[
                encode_node("Gather", "g", &["emb", "input_ids"], &["h0"], &[]),
                encode_node("MatMul", "mm", &["h0", "w"], &["h1"], &[]),
                encode_node("Add", "add", &["h1", "b"], &["h2"], &[]),
                encode_node("Tanh", "act", &["h2"], &["out"], &[]),
            ],
        );

        // 3. INT8 DynamicQuantizeLinear + MatMulInteger variant.
        let max_w = w.iter().copied().map(f32::abs).fold(0.0f32, f32::max);
        let w_scale = max_w / 127.0;
        let w_i8: Vec<i8> = w.iter().map(|&v| (v / w_scale).round() as i8).collect();
        let pb_i8 = encode_model(
            17,
            &["input_ids", "attention_mask"],
            &["out"],
            &[
                encode_tensor_f32("emb", &[7, 4], &emb),
                encode_tensor_i8("w_q", &[4, 4], &w_i8),
                encode_tensor_i8("w_zp", &[], &[0]),
                encode_tensor_f32("w_s", &[], &[w_scale]),
                encode_tensor_f32("b", &[4], &b),
            ],
            &[
                encode_node("Gather", "g", &["emb", "input_ids"], &["h0"], &[]),
                encode_node(
                    "DynamicQuantizeLinear",
                    "dq",
                    &["h0"],
                    &["x_q", "x_s", "x_zp"],
                    &[],
                ),
                encode_node(
                    "MatMulInteger",
                    "mmi",
                    &["x_q", "w_q", "x_zp", "w_zp"],
                    &["acc"],
                    &[],
                ),
                encode_node(
                    "Cast",
                    "cast_f",
                    &["acc"],
                    &["acc_f"],
                    &[encode_attr_int("to", 1)],
                ),
                encode_node("Mul", "mul_xs", &["acc_f", "x_s"], &["m0"], &[]),
                encode_node("Mul", "mul_ws", &["m0", "w_s"], &["h1"], &[]),
                encode_node("Add", "add", &["h1", "b"], &["h2"], &[]),
                encode_node("Tanh", "act", &["h2"], &["out"], &[]),
            ],
        );

        let spec = test_spec(4, crate::registry::ModelKind::Embedder, PoolingKind::Cls);
        let mut be_f32 =
            NativeOnnxBackend::from_bytes_with_spec(&pb_f32, MINI_VOCAB, &spec).unwrap();
        let mut be_f16 =
            NativeOnnxBackend::from_bytes_with_spec(&pb_f16, MINI_VOCAB, &spec).unwrap();
        let mut be_i8 = NativeOnnxBackend::from_bytes_with_spec(&pb_i8, MINI_VOCAB, &spec).unwrap();

        let (mut v32, mut v16, mut v8) = (vec![0.0; 4], vec![0.0; 4], vec![0.0; 4]);
        be_f32.embed(&[b"hello rust"], &mut v32).unwrap();
        be_f16.embed(&[b"hello rust"], &mut v16).unwrap();
        be_i8.embed(&[b"hello rust"], &mut v8).unwrap();

        for i in 0..4 {
            assert!(
                (v32[i] - v16[i]).abs() < 1e-2,
                "f16 mismatch at {i}: {} vs {}",
                v32[i],
                v16[i]
            );
            assert!(
                (v32[i] - v8[i]).abs() < 5e-2,
                "int8 mismatch at {i}: {} vs {}",
                v32[i],
                v8[i]
            );
        }
    }

    #[test]
    fn cross_encoder_scores_pairs_and_rejects_corrupt_bytes() {
        let emb: Vec<f32> = (0..7 * 4).map(|i| (i as f32) * 0.05).collect();
        let w = [0.25f32, -0.1, 0.4, 0.15];
        let b = [0.05f32];
        let pb = encode_model(
            13,
            &["input_ids", "attention_mask", "token_type_ids"],
            &["logits"],
            &[
                encode_tensor_f32("emb", &[7, 4], &emb),
                encode_tensor_f32("w", &[4, 1], &w),
                encode_tensor_f32("b", &[1], &b),
                encode_tensor_i64("cls_idx", &[], &[0]),
            ],
            &[
                encode_node("Gather", "g", &["emb", "input_ids"], &["h"], &[]),
                encode_node(
                    "Gather",
                    "cls",
                    &["h", "cls_idx"],
                    &["cls_vec"],
                    &[encode_attr_int("axis", 1)],
                ),
                encode_node("MatMul", "mm", &["cls_vec", "w"], &["m"], &[]),
                encode_node("Add", "add", &["m", "b"], &["logits"], &[]),
            ],
        );

        let spec = test_spec(1, crate::registry::ModelKind::Reranker, PoolingKind::Cls);
        let mut ce = NativeCrossEncoder::from_bytes_with_spec(&pb, MINI_VOCAB, &spec).unwrap();
        let mut scores = [0.0f32; 2];
        ce.score(b"rust", &[b"hello", b"world"], &mut scores)
            .unwrap();
        assert!(scores.iter().all(|s| s.is_finite()));

        assert!(NativeCrossEncoder::from_bytes_with_spec(b"corrupt", MINI_VOCAB, &spec).is_err());
    }
}
