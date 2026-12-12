// SPDX-License-Identifier: Apache-2.0

//! The ONNX backend: the model, run locally, in Rust.
//!
//! The design's §11 says the embedder is `ort` / C-ABI. The **ONNX
//! Runtime** crate was the first choice and is not usable here: its
//! published stable line is *yanked* on crates.io, so a fresh resolution
//! of the dependency fails and only a lockfile that already names it
//! would build. That is not a dependency a product can take.
//!
//! So the runtime is **`tract`** — the ONNX engine written in Rust, with
//! no C library to find and nothing to download at build time. The build
//! stays hermetic, which is what the design's offline verification
//! (`cargo build --offline` and a network-less VM) needs.
//!
//! **The internal crates are used directly**, which `tract`'s own README
//! advises against. The advice is about the STABILITY of the surface, and
//! the version is pinned in the lockfile: the surface used here is small
//! (load, set the input facts, optimise, run) and a version bump that
//! changed it would break the build, which is exactly what the CI is for.
//!
//! What the model does, and where the lines are:
//!
//! * the tokenizer ([`super::tokenizer::wordpiece`]) turns the text into
//!   ids;
//! * the model turns the ids into one vector per token;
//! * **the mean pooling** turns those into one vector for the text — the
//!   sentence-transformers models pool by the mean, and the model file
//!   does not do it;
//! * the L2 normalization is the crate's business ([`crate::embedder`]),
//!   not the backend's.

use alloc::string::String;
use alloc::vec::Vec;

use rgy_core::token::fold_preserving;

use crate::onnx::{OnnxBackend, OnnxStatus};
use crate::registry::{ModelSpec, PoolingKind, TokenizerKind};
use crate::tokenizer::Tokenizer;
use crate::tokenizer::unigram::Unigram;
use crate::tokenizer::wordpiece::{WordPiece, WordPieceConfig};

/// The typed plan the model is run with.
///
/// The plan is held in an `Arc` because that is what the runtime's own
/// constructor returns, and because the plan is shared by every thread
/// that runs the model.
type TypedPlan = std::sync::Arc<
    tract_core::plan::SimplePlan<tract_core::model::TypedFact, Box<dyn tract_core::model::TypedOp>>,
>;

/// A local ONNX embedding model.
pub struct TractBackend {
    plan: TypedPlan,
    tokenizer: Tokenizer,
    dim: u16,
    max_tokens: usize,
    input_count: usize,
    pooling: PoolingKind,
    /// The pool the inference runs on.
    ///
    /// The engine is single-threaded by default, and a transformer is
    /// exactly the workload that wants more than one core: the design
    /// budgets the cross-encoder at 15-60 ms for fifty pairs "on 4
    /// cores", and one core is four times that.
    pool: tract_linalg::multithread::Executor,
}

/// How many threads the inference uses.
///
/// The machine's cores, and at least one: a pool of nothing is a pool
/// that does the work on the thread that asked.
fn the_thread_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1)
}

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

impl TractBackend {
    /// Load a model and its vocabulary using default WordPiece uncased settings.
    pub fn load(
        model: &std::path::Path,
        vocab: &str,
        dim: u16,
        max_tokens: usize,
    ) -> Result<Self, String> {
        let tokenizer = WordPiece::from_vocab(vocab, max_tokens)
            .map(Tokenizer::WordPiece)
            .map_err(|e| format!("the vocabulary is not readable: {e}"))?;
        Self::load_inner(model, tokenizer, dim, max_tokens, PoolingKind::Mean)
    }

    /// Load a model and its vocabulary using the pinned [`ModelSpec`].
    pub fn load_with_spec(
        model: &std::path::Path,
        vocab: &str,
        spec: &ModelSpec,
    ) -> Result<Self, String> {
        let tokenizer = build_tokenizer(vocab, spec)?;
        Self::load_inner(
            model,
            tokenizer,
            spec.card.dim,
            spec.card.max_tokens as usize,
            spec.pooling,
        )
    }

    fn load_inner(
        model: &std::path::Path,
        tokenizer: Tokenizer,
        dim: u16,
        max_tokens: usize,
        pooling: PoolingKind,
    ) -> Result<Self, String> {
        use tract_core::framework::Framework;
        use tract_onnx::prelude::InferenceModelExt;

        let model = tract_onnx::onnx()
            .model_for_path(model)
            .map_err(|e| format!("the model is not readable: {e}"))?;
        let typed = model
            .into_typed()
            .map_err(|e| format!("the model cannot be typed: {e}"))?
            .into_optimized()
            .map_err(|e| format!("the model cannot be optimised: {e}"))?;
        let input_count = typed.inputs.len();
        let plan = tract_core::plan::SimplePlan::new(typed)
            .map_err(|e| format!("the model has no plan: {e}"))?;
        Ok(Self {
            plan,
            tokenizer,
            dim,
            max_tokens,
            input_count,
            pooling,
            pool: tract_linalg::multithread::Executor::multithread(the_thread_count()),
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
        let shape = [1usize, length];
        let mut inputs: tract_core::prelude::TVec<tract_core::prelude::TValue> = vec![
            tract_core::prelude::Tensor::from_shape(&shape, &ids)
                .map_err(|_| OnnxStatus::BackendFailure)?
                .into(),
            tract_core::prelude::Tensor::from_shape(&shape, &mask)
                .map_err(|_| OnnxStatus::BackendFailure)?
                .into(),
        ]
        .into();
        if self.input_count >= 3 {
            let types = vec![0i64; length];
            inputs.push(
                tract_core::prelude::Tensor::from_shape(&shape, &types)
                    .map_err(|_| OnnxStatus::BackendFailure)?
                    .into(),
            );
        }
        let outputs = tract_linalg::multithread::multithread_tract_scope(self.pool.clone(), || {
            self.plan.run(inputs)
        })
        .map_err(|_| OnnxStatus::BackendFailure)?;
        let Some(output) = outputs.first() else {
            return Err(OnnxStatus::BackendFailure);
        };
        let view = output
            .to_plain_array_view::<f32>()
            .map_err(|_| OnnxStatus::BackendFailure)?;
        let hidden = usize::from(self.dim);
        let owned;
        let flat: &[f32] = if let Some(s) = view.as_slice() {
            s
        } else {
            owned = view.iter().copied().collect::<Vec<f32>>();
            &owned
        };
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
        let shape = [1usize, keep];
        let mut inputs: tract_core::prelude::TVec<tract_core::prelude::TValue> = vec![
            tract_core::prelude::Tensor::from_shape(&shape, &ids)
                .map_err(|_| OnnxStatus::BackendFailure)?
                .into(),
            tract_core::prelude::Tensor::from_shape(&shape, &mask)
                .map_err(|_| OnnxStatus::BackendFailure)?
                .into(),
        ]
        .into();
        if self.input_count >= 3 {
            let types = vec![0i64; keep];
            inputs.push(
                tract_core::prelude::Tensor::from_shape(&shape, &types)
                    .map_err(|_| OnnxStatus::BackendFailure)?
                    .into(),
            );
        }
        let outputs = tract_linalg::multithread::multithread_tract_scope(self.pool.clone(), || {
            self.plan.run(inputs)
        })
        .map_err(|_| OnnxStatus::BackendFailure)?;
        let Some(output) = outputs.first() else {
            return Err(OnnxStatus::BackendFailure);
        };
        let view = output
            .to_plain_array_view::<f32>()
            .map_err(|_| OnnxStatus::BackendFailure)?;
        let hidden = usize::from(self.dim);
        let owned;
        let flat: &[f32] = if let Some(s) = view.as_slice() {
            s
        } else {
            owned = view.iter().copied().collect::<Vec<f32>>();
            &owned
        };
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

impl OnnxBackend for TractBackend {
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
        if out.len() < token_ids.len() * dim {
            return Err(OnnxStatus::OutputTooSmall);
        }
        let length = token_ids
            .iter()
            .map(|s| s.len())
            .max()
            .unwrap_or(0)
            .clamp(1, self.max_tokens);

        let pad = i64::from(self.tokenizer.pad_id());
        let mut ids = vec![pad; token_ids.len() * length];
        let mut mask = vec![0i64; token_ids.len() * length];
        for (row, seq) in token_ids.iter().enumerate() {
            let keep = seq.len().min(length);
            for index in 0..keep {
                ids[row * length + index] = i64::from(seq[index]);
                mask[row * length + index] = 1;
            }
        }

        let shape = [token_ids.len(), length];
        let mut inputs: tract_core::prelude::TVec<tract_core::prelude::TValue> = vec![
            tract_core::prelude::Tensor::from_shape(&shape, &ids)
                .map_err(|_| OnnxStatus::BackendFailure)?
                .into(),
            tract_core::prelude::Tensor::from_shape(&shape, &mask)
                .map_err(|_| OnnxStatus::BackendFailure)?
                .into(),
        ]
        .into();
        if self.input_count >= 3 {
            let types = vec![0i64; token_ids.len() * length];
            inputs.push(
                tract_core::prelude::Tensor::from_shape(&shape, &types)
                    .map_err(|_| OnnxStatus::BackendFailure)?
                    .into(),
            );
        }
        let outputs = tract_linalg::multithread::multithread_tract_scope(self.pool.clone(), || {
            self.plan.run(inputs)
        })
        .map_err(|_| OnnxStatus::BackendFailure)?;
        let Some(output) = outputs.first() else {
            return Err(OnnxStatus::BackendFailure);
        };
        let view = output
            .to_plain_array_view::<f32>()
            .map_err(|_| OnnxStatus::BackendFailure)?;
        if let Some(flat) = view.as_slice() {
            pool_hidden_slice(flat, &mask, token_ids.len(), length, dim, self.pooling, out)
        } else {
            let flat = view.iter().copied().collect::<Vec<f32>>();
            pool_hidden_slice(
                &flat,
                &mask,
                token_ids.len(),
                length,
                dim,
                self.pooling,
                out,
            )
        }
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

/// The folded text a model sees, for the diagnostics.
pub fn folded(text: &[u8]) -> String {
    String::from_utf8_lossy(&fold_preserving(text)).into_owned()
}

/// A local ONNX cross-encoder.
pub struct TractCrossEncoder {
    plan: TypedPlan,
    tokenizer: Tokenizer,
    max_tokens: usize,
    input_count: usize,
    /// The pool the inference runs on.
    pool: tract_linalg::multithread::Executor,
}

impl TractCrossEncoder {
    /// Load a cross-encoder and its vocabulary using default WordPiece uncased settings.
    pub fn load(model: &std::path::Path, vocab: &str, max_tokens: usize) -> Result<Self, String> {
        let tokenizer = WordPiece::from_vocab(vocab, max_tokens)
            .map(Tokenizer::WordPiece)
            .map_err(|e| format!("the vocabulary is not readable: {e}"))?;
        Self::load_inner(model, tokenizer, max_tokens)
    }

    /// Load a cross-encoder using the pinned [`ModelSpec`].
    pub fn load_with_spec(
        model: &std::path::Path,
        vocab: &str,
        spec: &ModelSpec,
    ) -> Result<Self, String> {
        let tokenizer = build_tokenizer(vocab, spec)?;
        Self::load_inner(model, tokenizer, spec.card.max_tokens as usize)
    }

    fn load_inner(
        model: &std::path::Path,
        tokenizer: Tokenizer,
        max_tokens: usize,
    ) -> Result<Self, String> {
        use tract_core::framework::Framework;
        use tract_onnx::prelude::InferenceModelExt;

        let model = tract_onnx::onnx()
            .model_for_path(model)
            .map_err(|e| format!("the model is not readable: {e}"))?;
        let typed = model
            .into_typed()
            .map_err(|e| format!("the model cannot be typed: {e}"))?
            .into_optimized()
            .map_err(|e| format!("the model cannot be optimised: {e}"))?;
        let input_count = typed.inputs.len();
        let plan = tract_core::plan::SimplePlan::new(typed)
            .map_err(|e| format!("the model has no plan: {e}"))?;
        Ok(Self {
            plan,
            tokenizer,
            max_tokens,
            input_count,
            pool: tract_linalg::multithread::Executor::multithread(the_thread_count()),
        })
    }
}

impl OnnxBackend for TractCrossEncoder {
    fn dim(&self) -> u16 {
        1
    }

    fn token_count(&self, text: &[u8]) -> usize {
        self.tokenizer.encode(text).len()
    }

    fn embed(&mut self, _texts: &[&[u8]], _out: &mut [f32]) -> Result<(), OnnxStatus> {
        Err(OnnxStatus::ModelUnavailable)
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
        let query_ids = self.tokenizer.encode_raw_pieces(query);
        let encoded: Vec<crate::tokenizer::wordpiece::Encoded> = passages
            .iter()
            .map(|passage| self.tokenizer.encode_pair_with_first(&query_ids, passage))
            .collect();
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

            let shape = [rows, length];
            let mut inputs: tract_core::prelude::TVec<tract_core::prelude::TValue> = vec![
                tract_core::prelude::Tensor::from_shape(&shape, &ids)
                    .map_err(|_| OnnxStatus::BackendFailure)?
                    .into(),
                tract_core::prelude::Tensor::from_shape(&shape, &mask)
                    .map_err(|_| OnnxStatus::BackendFailure)?
                    .into(),
            ]
            .into();
            if self.input_count >= 3 {
                inputs.push(
                    tract_core::prelude::Tensor::from_shape(&shape, &types)
                        .map_err(|_| OnnxStatus::BackendFailure)?
                        .into(),
                );
            }
            let outputs =
                tract_linalg::multithread::multithread_tract_scope(self.pool.clone(), || {
                    self.plan.run(inputs)
                })
                .map_err(|_| OnnxStatus::BackendFailure)?;
            let Some(output) = outputs.first() else {
                return Err(OnnxStatus::BackendFailure);
            };
            let view = output
                .to_plain_array_view::<f32>()
                .map_err(|_| OnnxStatus::BackendFailure)?;
            for (row, (&orig_idx, &score)) in batch.items.iter().zip(view.iter()).enumerate() {
                let _ = row;
                out[orig_idx] = score;
            }
            if view.len() < rows {
                return Err(OnnxStatus::BackendFailure);
            }
        }
        Ok(())
    }
}

/// The text a model's tokenizer would see, for the diagnostics.
pub fn folded_preview(text: &[u8]) -> String {
    let mut out = folded(text);
    if out.len() > 120 {
        out.truncate(out.floor_char_boundary(120));
        out.push('…');
    }
    out
}

/// The batch's length: the longest text in it, and never more than the
/// model's window.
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
    use super::*;

    /// The batch's length is the longest text in it.
    #[test]
    fn the_batch_is_as_long_as_the_longest_text() {
        let tokenizer = Tokenizer::WordPiece(
            WordPiece::from_vocab("[UNK]\n[CLS]\n[SEP]\nhello\n", 64).unwrap(),
        );
        assert_eq!(batch_len(&tokenizer, &[b"hello", b"hello hello"], 64), 4);
        assert_eq!(batch_len(&tokenizer, &[b"hello"], 64), 3);
    }

    /// The batch never grows past the model's window.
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
    #[ignore = "reads ONNX models from RGY_AB_ONNX_DIR and runs inference benchmarks"]
    fn ab_quantized_onnx_and_tokenizer_density() {
        let dir_str =
            std::env::var("RGY_AB_ONNX_DIR").unwrap_or_else(|_| "/tmp/rgy-ab-models".to_string());
        let dir = std::path::Path::new(&dir_str);
        let tok_path = dir.join("tokenizer.json");
        let vocab = std::fs::read_to_string(&tok_path)
            .expect("tokenizer.json must exist in RGY_AB_ONNX_DIR");
        let ug =
            Unigram::from_tokenizer_json(&vocab, 512, 0).expect("Unigram tokenizer parses cleanly");

        // 1. Real SentencePiece Unigram token density across parallel PT-BR / EN / ES / ZH passages
        let parallel: &[(&str, rgy_core::lang::LangId, &str)] = &[
            (
                "EN",
                rgy_core::lang::LangId::En,
                "### Production Distributed Vector Search\n\n\
                 This technical guide explains index replication, write-ahead log recovery, \
                 binary quantization with int8 rescoring, and memory bandwidth optimization \
                 for low-latency semantic retrieval in production environments.",
            ),
            (
                "PT-BR",
                rgy_core::lang::LangId::Pt,
                "### Busca Vetorial Distribuída em Produção\n\n\
                 Este guia técnico explica a replicação de índices, recuperação do log de \
                 transações, quantização binária com reordenação int8 e otimização de largura \
                 de banda de memória para recuperação semântica de baixa latência em produção.",
            ),
            (
                "ES",
                rgy_core::lang::LangId::Es,
                "### Búsqueda Vectorial Distribuida en Producción\n\n\
                 Esta guía técnica explica la replicación de índices, recuperación del registro \
                 de transacciones, cuantización binaria con reordenación int8 y optimización \
                 de ancho de banda de memoria para recuperación semántica de baja latencia.",
            ),
            (
                "ZH",
                rgy_core::lang::LangId::Zh,
                "### 生产环境分布式向量检索\n\n\
                 本技术指南介绍索引复制、预写日志恢复、带int8重排序的二进制量化以及\
                 面向低延迟语义检索的内存带宽优化方案。",
            ),
        ];

        std::println!("\n== Real SentencePiece Unigram Token Density (multilingual-e5-small) ==");
        for &(label, lang, text) in parallel {
            let raw_toks = ug.encode(text.as_bytes()).len();
            let light = rgy_core::compact::compact_for_embedding(
                text.as_bytes(),
                lang,
                rgy_core::compact::CompactMode::Light,
            );
            let light_toks = ug.encode(&light).len();
            let pruned = rgy_core::compact::compact_for_embedding(
                text.as_bytes(),
                lang,
                rgy_core::compact::CompactMode::StopwordPruned,
            );
            let pruned_toks = ug.encode(&pruned).len();
            std::println!(
                "  {:<5} raw={:>3}B/{:>2} toks | light={:>3}B/{:>2} toks | pruned={:>3}B/{:>2} toks",
                label,
                text.len(),
                raw_toks,
                light.len(),
                light_toks,
                pruned.len(),
                pruned_toks
            );
        }

        // 2. Empirical load & inference A/B across ONNX variants in RGY_AB_ONNX_DIR
        let base_spec = crate::registry::find("intfloat/multilingual-e5-small")
            .expect("multilingual-e5-small registered");
        let candidates = ["model.onnx", "model_fp16.onnx", "model_int8.onnx"];
        let probes: [&[u8]; 3] = [
            b"query: como otimizar busca semantica em portugues brasileiro",
            b"passage: Este guia tecnico explica a quantizacao binaria e o indice vetorial int8 para baixa latencia.",
            b"passage: Receita tradicional de bolo de chocolate com cobertura cremosa de brigadeiro.",
        ];
        let mut ref_vecs: Option<Vec<f32>> = None;

        std::println!("\n== tract-onnx Load & Inference A/B (multilingual-e5-small) ==");
        for file in candidates {
            let path = dir.join(file);
            if !path.is_file() {
                continue;
            }
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let t0 = std::time::Instant::now();
            match TractBackend::load_with_spec(&path, &vocab, &base_spec) {
                Err(e) => {
                    std::println!(
                        "  {:<16} {:>6.1} MiB  LOAD FAILED: {}",
                        file,
                        size as f64 / (1024.0 * 1024.0),
                        e
                    );
                }
                Ok(mut backend) => {
                    let load_ms = t0.elapsed().as_secs_f64() * 1e3;
                    let mut out = vec![0.0f32; probes.len() * 384];
                    let t1 = std::time::Instant::now();
                    match backend.embed(&probes, &mut out) {
                        Err(e) => {
                            std::println!(
                                "  {:<16} {:>6.1} MiB  loaded in {:>7.1} ms  EMBED FAILED: {:?}",
                                file,
                                size as f64 / (1024.0 * 1024.0),
                                load_ms,
                                e
                            );
                        }
                        Ok(()) => {
                            let embed_ms = t1.elapsed().as_secs_f64() * 1e3;
                            let dot = |a: &[f32], b: &[f32]| -> f64 {
                                let mut s = 0.0f64;
                                let mut na = 0.0f64;
                                let mut nb = 0.0f64;
                                for (&x, &y) in a.iter().zip(b.iter()) {
                                    s += f64::from(x) * f64::from(y);
                                    na += f64::from(x) * f64::from(x);
                                    nb += f64::from(y) * f64::from(y);
                                }
                                if na > 0.0 && nb > 0.0 {
                                    s / (na.sqrt() * nb.sqrt())
                                } else {
                                    0.0
                                }
                            };
                            let cos_rel = dot(&out[0..384], &out[384..768]);
                            let cos_irrel = dot(&out[0..384], &out[768..1152]);
                            let cos_ref = match &ref_vecs {
                                Some(r) => dot(&r[0..384], &out[0..384]),
                                None => {
                                    ref_vecs = Some(out.clone());
                                    1.0
                                }
                            };
                            std::println!(
                                "  {:<16} {:>6.1} MiB  load={:>7.1} ms  embed(3)={:>7.1} ms ({:>5.1} ms/text)  cos_rel={:.4} cos_irrel={:.4} cos_vs_first={:.4}",
                                file,
                                size as f64 / (1024.0 * 1024.0),
                                load_ms,
                                embed_ms,
                                embed_ms / probes.len() as f64,
                                cos_rel,
                                cos_irrel,
                                cos_ref,
                            );
                        }
                    }
                }
            }
        }

        // 3. Evaluate 1-bit BQ, CJK-in-BM25, int8, Matryoshka, and Compaction on real 384-d neural embeddings
        let fp16_path = dir.join("model_fp16.onnx");
        if fp16_path.is_file()
            && let Ok(mut backend) = TractBackend::load_with_spec(&fp16_path, &vocab, &base_spec)
        {
            let neural_docs: &[(&str, rgy_core::lang::LangId, &str)] = &[
                (
                    "pt_replicacao",
                    rgy_core::lang::LangId::Pt,
                    "passage: ### Replicacao de Banco ###\nA replicacao em tempo real entre servidores de busca vetorial utiliza log de transacoes persistente para consistencia e tolerancia a falhas.",
                ),
                (
                    "pt_quant",
                    rgy_core::lang::LangId::Pt,
                    "passage: ### Compressao Vetorial ###\nA quantizacao binaria de um bit reduz em trinta e duas vezes o consumo de memoria RAM usando distancia de Hamming POPCNT e reordenacao final int8.",
                ),
                (
                    "pt_culinaria",
                    rgy_core::lang::LangId::Pt,
                    "passage: ### Receita de Bolo ###\nBolo de chocolate caseiro assado em forno medio com cobertura cremosa de brigadeiro tradicional e manteiga.",
                ),
                (
                    "pt_seguranca",
                    rgy_core::lang::LangId::Pt,
                    "passage: ### Criptografia Local ###\nOs segmentos em disco sao cifrados com XChaCha20-Poly1305 e derivacao de chave PBKDF2 antes de gravar no armazenamento.",
                ),
                (
                    "en_repl",
                    rgy_core::lang::LangId::En,
                    "passage: ### Database Replication ###\nReal-time replication across distributed vector search nodes relies on a write-ahead transaction log for durability and failover consistency.",
                ),
                (
                    "en_quant",
                    rgy_core::lang::LangId::En,
                    "passage: ### Vector Compression ###\nBinary one-bit quantization shrinks memory footprint thirty-two times using hardware POPCNT Hamming distance with exact int8 rescoring.",
                ),
                (
                    "en_cooking",
                    rgy_core::lang::LangId::En,
                    "passage: ### Chocolate Cake ###\nBake a rich homemade chocolate cake in a preheated oven and frost with creamy butter fudge icing.",
                ),
                (
                    "en_crypto",
                    rgy_core::lang::LangId::En,
                    "passage: ### Disk Encryption ###\nOn-disk index segments are sealed using XChaCha20-Poly1305 authenticated encryption derived via PBKDF2 passphrase hashing.",
                ),
                (
                    "es_repl",
                    rgy_core::lang::LangId::Es,
                    "passage: ### Replicacion Distribuida ###\nLa replicacion continua entre nodos vectoriales emplea un registro de transacciones persistente para garantizar alta disponibilidad.",
                ),
                (
                    "zh_quant",
                    rgy_core::lang::LangId::Zh,
                    "passage: ### 向量二进制量化 ###\n基于1比特符号量化和POPCNT汉明距离的检索方法可将内存压缩三十二倍并结合int8精排提升召回率。",
                ),
                (
                    "zh_crypto",
                    rgy_core::lang::LangId::Zh,
                    "passage: ### 磁盘加密存储 ###\n本地索引分片在写入磁盘前通过XChaCha20-Poly1305认证加密与PBKDF2密钥派生进行保护。",
                ),
                (
                    "ja_repl",
                    rgy_core::lang::LangId::Ja,
                    "passage: ### 分散レプリケーション ###\n分散ベクトル検索ノード間のリアルタイム複製は先行書き込みログを用いて耐障害性と一貫性を維持します。",
                ),
            ];
            let neural_queries: &[(&str, rgy_core::lang::LangId, usize)] = &[
                (
                    "query: como replicar banco de dados vetorial com log de transacoes",
                    rgy_core::lang::LangId::Pt,
                    0,
                ),
                (
                    "query: compressao de embeddings usando quantizacao binaria 1 bit e int8",
                    rgy_core::lang::LangId::Pt,
                    1,
                ),
                (
                    "query: receita de bolo de chocolate com brigadeiro",
                    rgy_core::lang::LangId::Pt,
                    2,
                ),
                (
                    "query: criptografia de indice no disco com chave e senha",
                    rgy_core::lang::LangId::Pt,
                    3,
                ),
                (
                    "query: cross-lingual encrypted storage on disk with passphrase",
                    rgy_core::lang::LangId::En,
                    7,
                ),
                (
                    "query: reduzir memoria em busca vetorial com hamming",
                    rgy_core::lang::LangId::Pt,
                    1,
                ),
                (
                    "query: como proteger segmentos no disco com criptografia",
                    rgy_core::lang::LangId::Pt,
                    3,
                ),
                (
                    "query: distributed node failover with transaction log",
                    rgy_core::lang::LangId::En,
                    4,
                ),
            ];

            let d_slices: Vec<&[u8]> = neural_docs.iter().map(|(_, _, t)| t.as_bytes()).collect();
            let mut d_raw = vec![0.0f32; neural_docs.len() * 384];
            backend.embed(&d_slices, &mut d_raw).unwrap();

            let q_slices: Vec<&[u8]> = neural_queries
                .iter()
                .map(|(q, _, _)| q.as_bytes())
                .collect();
            let mut q_raw = vec![0.0f32; neural_queries.len() * 384];
            backend.embed(&q_slices, &mut q_raw).unwrap();

            let l2_norm_slice = |v: &[f32]| -> Vec<f32> {
                let s: f64 = v.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
                let inv = if s > 0.0 { 1.0 / s.sqrt() } else { 0.0 };
                v.iter().map(|&x| (f64::from(x) * inv) as f32).collect()
            };
            let d_vecs: Vec<Vec<f32>> = d_raw.chunks(384).map(l2_norm_slice).collect();
            let q_vecs: Vec<Vec<f32>> = q_raw.chunks(384).map(l2_norm_slice).collect();

            let dot = |a: &[f32], b: &[f32]| -> f64 {
                a.iter()
                    .zip(b.iter())
                    .map(|(&x, &y)| f64::from(x) * f64::from(y))
                    .sum()
            };
            let to_i8 = |v: &[f32]| -> Vec<i8> {
                v.iter()
                    .map(|&x| (x * 127.0).round().clamp(-127.0, 127.0) as i8)
                    .collect()
            };
            let rank_by = |mut scores: Vec<(f64, usize)>| -> Vec<usize> {
                scores.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap().then(a.1.cmp(&b.1)));
                scores.into_iter().map(|(_, i)| i).collect()
            };
            let score_eval = |ranked: &[Vec<usize>], oracle: &[Vec<usize>]| -> (f64, f64, f64) {
                let n = ranked.len() as f64;
                let mut r1_q = 0usize;
                let mut r1_f32 = 0usize;
                let mut mrr = 0.0f64;
                for (qi, r) in ranked.iter().enumerate() {
                    if r.first() == Some(&neural_queries[qi].2) {
                        r1_q += 1;
                    }
                    if r.first() == oracle[qi].first() {
                        r1_f32 += 1;
                    }
                    if let Some(pos) = r.iter().position(|&id| id == neural_queries[qi].2) {
                        mrr += 1.0 / (pos + 1) as f64;
                    }
                }
                (r1_q as f64 / n, r1_f32 as f64 / n, mrr / n)
            };

            let oracle_ranks: Vec<Vec<usize>> = q_vecs
                .iter()
                .map(|qv| {
                    rank_by(
                        d_vecs
                            .iter()
                            .enumerate()
                            .map(|(di, dv)| (dot(qv, dv), di))
                            .collect(),
                    )
                })
                .collect();

            let d_i8: Vec<Vec<i8>> = d_vecs.iter().map(|v| to_i8(v)).collect();
            let q_i8: Vec<Vec<i8>> = q_vecs.iter().map(|v| to_i8(v)).collect();
            let i8_ranks: Vec<Vec<usize>> = q_i8
                .iter()
                .map(|qi8| {
                    rank_by(
                        d_i8.iter()
                            .enumerate()
                            .map(|(di, di8)| {
                                let s: i64 = qi8
                                    .iter()
                                    .zip(di8)
                                    .map(|(&a, &b)| i64::from(a) * i64::from(b))
                                    .sum();
                                (s as f64, di)
                            })
                            .collect(),
                    )
                })
                .collect();

            // 1-bit BQ pure & asymmetric & rescore(top 4)
            let to_bits = |v: &[f32]| -> Vec<u64> {
                let mut out = vec![0u64; v.len().div_ceil(64)];
                for (i, &x) in v.iter().enumerate() {
                    if x >= 0.0 {
                        out[i / 64] |= 1u64 << (i % 64);
                    }
                }
                out
            };
            let d_bits: Vec<Vec<u64>> = d_vecs.iter().map(|v| to_bits(v)).collect();
            let q_bits: Vec<Vec<u64>> = q_vecs.iter().map(|v| to_bits(v)).collect();
            let bq_ranks: Vec<Vec<usize>> = q_bits
                .iter()
                .map(|qb| {
                    rank_by(
                        d_bits
                            .iter()
                            .enumerate()
                            .map(|(di, db)| {
                                let h: u32 =
                                    qb.iter().zip(db).map(|(a, b)| (a ^ b).count_ones()).sum();
                                (-(h as f64), di)
                            })
                            .collect(),
                    )
                })
                .collect();
            let bq_res4_ranks: Vec<Vec<usize>> = (0..q_vecs.len())
                .map(|qi| {
                    let mut shortlist = bq_ranks[qi].clone();
                    shortlist.truncate(4);
                    rank_by(
                        shortlist
                            .into_iter()
                            .map(|di| {
                                let s: i64 = q_i8[qi]
                                    .iter()
                                    .zip(&d_i8[di])
                                    .map(|(&a, &b)| i64::from(a) * i64::from(b))
                                    .sum();
                                (s as f64, di)
                            })
                            .collect(),
                    )
                })
                .collect();

            // CJK-in-BM25 (64 bands x 6 bits = 384 bits = 4,096 Hanzi)
            let cfg_cjk = rgy_core::cjk_vec::CjkEncodingConfig::BANDS64_BITS6;
            let mut lb = rgy_core::lexical::LexicalBuilder::new(rgy_core::bm25::Bm25::default());
            for (di, dv) in d_vecs.iter().enumerate() {
                let slot = lb.push_doc(rgy_core::lexical::LexicalDoc {
                    doc_id: di as u64,
                    chunk_id: di as u64,
                    file_id: di as u64,
                    token_count: cfg_cjk.bands as u32,
                    total_len: cfg_cjk.bands as u32,
                });
                for t in rgy_core::cjk_vec::encode_vector_cjk_terms(dv, cfg_cjk) {
                    lb.push_posting(
                        &t,
                        rgy_core::lexical::Posting {
                            doc_id: slot,
                            tf: 1,
                            field_mask: 8,
                        },
                    );
                }
            }
            let seg_bytes = lb.finish();
            let seg = rgy_core::lexical::LexicalSegment::new(&seg_bytes).unwrap();
            let cjk_fw = [256u16; 8];
            let cjk_ranks: Vec<Vec<usize>> = q_vecs
                .iter()
                .map(|qv| {
                    let terms = rgy_core::cjk_vec::encode_vector_cjk_terms(qv, cfg_cjk);
                    let slices: Vec<&[u8]> = terms.iter().map(|t| t.as_slice()).collect();
                    let mut ranked: Vec<usize> = seg
                        .search(&slices, &cjk_fw)
                        .into_iter()
                        .map(|h| h.doc_id as usize)
                        .collect();
                    for di in 0..d_vecs.len() {
                        if !ranked.contains(&di) {
                            ranked.push(di);
                        }
                    }
                    ranked
                })
                .collect();

            // Matryoshka 192d & 128d
            let m192_ranks: Vec<Vec<usize>> = q_vecs
                .iter()
                .map(|qv| {
                    let qt = l2_norm_slice(&qv[..192]);
                    rank_by(
                        d_vecs
                            .iter()
                            .enumerate()
                            .map(|(di, dv)| (dot(&qt, &l2_norm_slice(&dv[..192])), di))
                            .collect(),
                    )
                })
                .collect();
            let m128_ranks: Vec<Vec<usize>> = q_vecs
                .iter()
                .map(|qv| {
                    let qt = l2_norm_slice(&qv[..128]);
                    rank_by(
                        d_vecs
                            .iter()
                            .enumerate()
                            .map(|(di, dv)| (dot(&qt, &l2_norm_slice(&dv[..128])), di))
                            .collect(),
                    )
                })
                .collect();

            std::println!(
                "\n== Real Neural 384-d Embeddings (multilingual-e5-small-fp16, 12 docs / 8 polyglot queries) =="
            );
            for (name, r) in [
                ("f32 exact (384d)", &oracle_ranks),
                ("int8 exact (384d)", &i8_ranks),
                ("1-bit BQ Hamming (384b, 32x)", &bq_ranks),
                ("1-bit BQ + int8 rescore (top 4)", &bq_res4_ranks),
                ("CJK-in-BM25 (64x6b, 4096 Hanzi)", &cjk_ranks),
                ("Matryoshka prefix (192d)", &m192_ranks),
                ("Matryoshka prefix (128d)", &m128_ranks),
            ] {
                let (r1q, r1f, mrr) = score_eval(r, &oracle_ranks);
                std::println!(
                    "  {:<32} R@1(qrel)={:>5.1}% | R@1(vs f32)={:>5.1}% | MRR={:.4}",
                    name,
                    r1q * 100.0,
                    r1f * 100.0,
                    mrr
                );
            }

            // Real E5 neural Compaction A/B
            std::println!("\n  [Real Neural E5 Compaction A/B across same 12 docs / 8 queries]:");
            for mode in [
                rgy_core::compact::CompactMode::None,
                rgy_core::compact::CompactMode::Light,
                rgy_core::compact::CompactMode::StopwordPruned,
            ] {
                let comp_docs: Vec<Vec<u8>> = neural_docs
                    .iter()
                    .map(|(_, lang, t)| {
                        rgy_core::compact::compact_for_embedding(t.as_bytes(), *lang, mode)
                    })
                    .collect();
                let cs: Vec<&[u8]> = comp_docs.iter().map(Vec::as_slice).collect();
                let mut cd_raw = vec![0.0f32; neural_docs.len() * 384];
                backend.embed(&cs, &mut cd_raw).unwrap();
                let cd_vecs: Vec<Vec<f32>> = cd_raw.chunks(384).map(l2_norm_slice).collect();
                let comp_qs: Vec<Vec<u8>> = neural_queries
                    .iter()
                    .map(|(q, lang, _)| {
                        rgy_core::compact::compact_for_embedding(q.as_bytes(), *lang, mode)
                    })
                    .collect();
                let cqs: Vec<&[u8]> = comp_qs.iter().map(Vec::as_slice).collect();
                let mut cq_raw = vec![0.0f32; neural_queries.len() * 384];
                backend.embed(&cqs, &mut cq_raw).unwrap();
                let cq_vecs: Vec<Vec<f32>> = cq_raw.chunks(384).map(l2_norm_slice).collect();
                let c_ranks: Vec<Vec<usize>> = cq_vecs
                    .iter()
                    .map(|qv| {
                        rank_by(
                            cd_vecs
                                .iter()
                                .enumerate()
                                .map(|(di, dv)| (dot(qv, dv), di))
                                .collect(),
                        )
                    })
                    .collect();
                let (r1q, r1f, mrr) = score_eval(&c_ranks, &oracle_ranks);
                let raw_toks: usize = d_slices.iter().map(|s| ug.encode(s).len()).sum();
                let cmp_toks: usize = cs.iter().map(|s| ug.encode(s).len()).sum();
                std::println!(
                    "    {:<15} toks={:>3}/{:>3} | R@1(qrel)={:>5.1}% | R@1(vs raw)={:>5.1}% | MRR={:.4}",
                    format!("{mode:?}"),
                    cmp_toks,
                    raw_toks,
                    r1q * 100.0,
                    r1f * 100.0,
                    mrr
                );
            }
        }
    }

    #[test]
    #[ignore = "reads ONNX models from RGY_AB_ONNX_DIR and runs v2 perf + late chunking + cache A/B"]
    fn ab_v2_tract_perf_and_late_chunking() {
        let dir_str =
            std::env::var("RGY_AB_ONNX_DIR").unwrap_or_else(|_| "/tmp/rgy-ab-v2".to_string());
        let dir = std::path::Path::new(&dir_str);
        let fp16_path = dir.join("model_fp16.onnx");
        let tok_path = dir.join("tokenizer.json");
        let vocab = std::fs::read_to_string(&tok_path)
            .expect("tokenizer.json must exist in RGY_AB_ONNX_DIR");
        let mut base_spec = crate::registry::find("Xenova/multilingual-e5-small-fp16").unwrap();
        base_spec.card.max_tokens = 256;
        let mut backend = TractBackend::load_with_spec(&fp16_path, &vocab, &base_spec)
            .expect("load multilingual-e5-small-fp16");

        std::println!("\n==================== V2 TRACT ONNX A/B ====================");

        // 1. Single-pass tokenization + zero-copy pooling throughput vs legacy duplicate tokenization
        let passages: &[&str] = &[
            "A replicacao distribuida garante consistencia em banco de dados.",
            "Quantizacao binaria reduz em 32 vezes o uso de memoria RAM.",
            "Criptografia autenticada protege segmentos locais em disco.",
            "Tokenizacao poliglota preserva diacriticos em portugues.",
            "Real-time indexing synchronizes vector segments deterministically.",
            "Hardware SIMD kernels accelerate int8 and POPCNT scoring.",
            "Late chunking preserves pronoun coreference across paragraph boundaries.",
            "Parent-child windowing captures tail passages inside long documents.",
        ];
        let mut batch_inputs: Vec<&str> = Vec::with_capacity(24);
        for _ in 0..3 {
            batch_inputs.extend_from_slice(passages);
        }

        // Measure token_count + embed duplicate tokenization vs tokenize_batch + embed_tokenized
        let byte_slices: Vec<&[u8]> = batch_inputs.iter().map(|s| s.as_bytes()).collect();
        let mut out_legacy = vec![0.0f32; batch_inputs.len() * 384];
        let t_dup = std::time::Instant::now();
        let _counts: Vec<usize> = byte_slices.iter().map(|b| backend.token_count(b)).collect();
        backend.embed(&byte_slices, &mut out_legacy).unwrap();
        let ms_dup = t_dup.elapsed().as_secs_f64() * 1000.0;

        let mut out_single = vec![0.0f32; batch_inputs.len() * 384];
        let t_single = std::time::Instant::now();
        let ids = backend.tokenize_batch(&byte_slices).unwrap();
        let id_refs: Vec<&[u32]> = ids.iter().map(Vec::as_slice).collect();
        backend.embed_tokenized(&id_refs, &mut out_single).unwrap();
        let ms_single = t_single.elapsed().as_secs_f64() * 1000.0;
        let diff: f32 = out_legacy
            .iter()
            .zip(&out_single)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(diff < 1e-5, "single-pass output differed by {diff}");
        std::println!(
            "1. 24-text batch: dup-tokenize+embed={:.1} ms | single-pass+zero-copy={:.1} ms ({:.2}x)",
            ms_dup,
            ms_single,
            ms_dup / ms_single.max(0.001)
        );

        // 2. LRU Query Cache cold vs warm hit latency
        let emb = crate::embedder::local::LocalEmbedder::with_prefixes(
            backend,
            base_spec.card.clone(),
            base_spec.query_prefix.clone(),
            base_spec.passage_prefix.clone(),
        );
        let mut qv = vec![0.0f32; 384];
        let t_cold = std::time::Instant::now();
        rgy_core::traits::Embedder::embed_queries(
            &emb,
            &["como configurar replicacao em disco"],
            &mut qv,
        )
        .unwrap();
        let us_cold = t_cold.elapsed().as_micros() as f64;
        let mut qv2 = vec![0.0f32; 384];
        let t_warm = std::time::Instant::now();
        rgy_core::traits::Embedder::embed_queries(
            &emb,
            &["como configurar replicacao em disco"],
            &mut qv2,
        )
        .unwrap();
        let us_warm = t_warm.elapsed().as_micros() as f64;
        assert_eq!(qv, qv2);
        std::println!(
            "2. Query Cache: cold_miss={:.1} us ({:.2} ms) | lru_hit={:.1} us | speedup={:.0}x | stats={:?}",
            us_cold,
            us_cold / 1000.0,
            us_warm,
            us_cold / us_warm.max(0.1),
            emb.query_cache_stats(),
        );

        // 3. Late Chunking vs Independent Chunking on anaphora-heavy PT-BR document
        let mut be2 = TractBackend::load_with_spec(&fp16_path, &vocab, &base_spec).unwrap();
        let full_doc = b"passage: O protocolo Xenolith controla a replicacao vetorial.\n\
                         Ele sincroniza segmentos entre nos com consistencia estrita e falha zero.";
        let split_at = full_doc.windows(4).position(|w| w == b"\nEle").unwrap() + 1;
        let head = &full_doc[..split_at];
        let tail_chunk = &full_doc[split_at..]; // Starts with "Ele" (anaphora without "Xenolith"!)
        let tail_with_prefix = [b"passage: ".as_slice(), tail_chunk].concat();

        let distractor = b"passage: Receita de bolo caseiro de chocolate cremoso assado no forno.";
        let all_ids = be2.encode_token_ids(full_doc);
        let head_ids_len = be2.encode_token_ids(head).len().saturating_sub(1); // before closing EOS
        let late_vecs = be2
            .embed_late_chunks(
                full_doc,
                &[(1, head_ids_len), (head_ids_len, all_ids.len() - 1)],
            )
            .unwrap();

        let mut indep_raw = vec![0.0f32; 3 * 384];
        be2.embed(&[head, &tail_with_prefix, distractor], &mut indep_raw)
            .unwrap();
        let l2_norm = |s: &[f32]| -> Vec<f32> {
            let n = s.iter().map(|&x| x * x).sum::<f32>().sqrt().max(1e-12);
            s.iter().map(|&x| x / n).collect()
        };
        let indep_tail = l2_norm(&indep_raw[384..768]);
        let dist_vec = l2_norm(&indep_raw[768..]);

        let mut q_raw = vec![0.0f32; 384];
        be2.embed(
            &[b"query: como o protocolo Xenolith sincroniza segmentos"],
            &mut q_raw,
        )
        .unwrap();
        let qv = l2_norm(&q_raw);
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();

        let cos_indep_tail = dot(&qv, &indep_tail);
        let cos_late_tail = dot(&qv, &late_vecs[1]);
        let cos_distractor = dot(&qv, &dist_vec);
        std::println!(
            "3. Late Chunking (anaphora tail chunk): indep_cos={:.4} vs late_cos={:.4} (delta={:+.4}) | distractor_cos={:.4}",
            cos_indep_tail,
            cos_late_tail,
            cos_late_tail - cos_indep_tail,
            cos_distractor
        );

        // 4. Token vectors + adjacent pooling compression (Tier-3 MaxSim preview) on E5
        let (tok_flat, n_toks) = be2.embed_token_vectors(full_doc).unwrap();
        std::println!(
            "4. E5 token vectors extracted: n_toks={} x 384d ({:.1} KB f32) -> pool(2x)+int8 ~= {:.1} KB (~{:.1}x)",
            n_toks,
            (tok_flat.len() * 4) as f64 / 1024.0,
            ((n_toks.div_ceil(2)) * 384) as f64 / 1024.0,
            (tok_flat.len() * 4) as f64 / ((n_toks.div_ceil(2)) * 384).max(1) as f64
        );
    }
}
