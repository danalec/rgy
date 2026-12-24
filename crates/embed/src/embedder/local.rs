// SPDX-License-Identifier: AGPL-3.0-only

//! The embedder that runs a local model.
//!
//! The crate owns the parts that must be right whatever the runtime is:
//! the batching, the normalization and the identity. The host owns the
//! runtime, the model file and the tokenizer.
//!
//! The flow of one call is: count the tokens, plan the batches, ask the
//! host to embed each batch, normalize every row, and put the rows back
//! where the caller expects them — in **input** order, not in batch order.
//! The last part is easy to get wrong and expensive to get wrong: the
//! planner sorts by length, so the batch order and the input order differ,
//! and a vector written to the wrong row is not a wrong answer, it is a
//! wrong answer that looks right.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use rgy_par::sync::Mutex;

use rgy_core::compact::{CompactMode, compact_for_embedding};
use rgy_core::lang;
use rgy_core::traits::{EmbedError, EmbedSpec, Embedder};

use crate::embedder::batch::{DEFAULT_BATCH_SIZE, DEFAULT_BATCH_TOKENS, plan_batches};
use crate::embedder::norm::l2_normalize_in_place;
use crate::model::Card;
use crate::onnx::OnnxBackend;

#[derive(Debug)]
struct QueryCache {
    cap: usize,
    entries: VecDeque<(String, Vec<f32>)>,
    hits: u64,
    misses: u64,
}

impl QueryCache {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            entries: VecDeque::with_capacity(cap.min(256)),
            hits: 0,
            misses: 0,
        }
    }

    fn get(&mut self, key: &str) -> Option<&[f32]> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        self.hits += 1;
        if pos + 1 < self.entries.len()
            && let Some(item) = self.entries.remove(pos)
        {
            self.entries.push_back(item);
        }
        self.entries.back().map(|(_, v)| v.as_slice())
    }

    fn insert(&mut self, key: String, val: Vec<f32>) {
        self.misses += 1;
        if self.cap == 0 {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.cap {
            self.entries.pop_front();
        }
        self.entries.push_back((key, val));
    }
}

/// The embedder over a local model.
#[derive(Debug)]
pub struct LocalEmbedder<B> {
    /// The runtime. Behind a mutex because the core's `Embedder` trait
    /// hands out `&self` and a session is not shareable.
    backend: Mutex<B>,
    /// The model: its identity, its dimension, its pinned digest.
    card: Card,
    /// The padded-token budget of one batch.
    batch_tokens: u32,
    /// The largest number of rows in one batch.
    batch_size: u32,
    /// Optional prefix prepended to queries (e.g. `"query: "` for E5).
    query_prefix: String,
    /// Optional prefix prepended to passages (e.g. `"passage: "` for E5).
    passage_prefix: String,
    /// Optional text compaction applied before encoding.
    compact_mode: CompactMode,
    /// Optional Matryoshka output dimension slice (`<= card.dim`).
    matryoshka_dim: Option<u16>,
    /// Deterministic LRU cache of recent query embeddings.
    query_cache: Mutex<QueryCache>,
}

impl<B: OnnxBackend> LocalEmbedder<B> {
    /// An embedder with the design's batch limits: 8192 padded tokens and
    /// 64 rows, plus a 256-entry query embedding cache.
    pub fn new(backend: B, card: Card) -> Self {
        Self {
            backend: Mutex::new(backend),
            card,
            batch_tokens: DEFAULT_BATCH_TOKENS,
            batch_size: DEFAULT_BATCH_SIZE,
            query_prefix: String::new(),
            passage_prefix: String::new(),
            compact_mode: CompactMode::None,
            matryoshka_dim: None,
            query_cache: Mutex::new(QueryCache::new(256)),
        }
    }

    /// An embedder with explicit query/passage prefixes (e.g. E5 models).
    pub fn with_prefixes(
        backend: B,
        card: Card,
        query_prefix: impl Into<String>,
        passage_prefix: impl Into<String>,
    ) -> Self {
        Self {
            backend: Mutex::new(backend),
            card,
            batch_tokens: DEFAULT_BATCH_TOKENS,
            batch_size: DEFAULT_BATCH_SIZE,
            query_prefix: query_prefix.into(),
            passage_prefix: passage_prefix.into(),
            compact_mode: CompactMode::None,
            matryoshka_dim: None,
            query_cache: Mutex::new(QueryCache::new(256)),
        }
    }

    /// An embedder with explicit batch limits.
    pub fn with_limits(backend: B, card: Card, batch_tokens: u32, batch_size: u32) -> Self {
        Self {
            backend: Mutex::new(backend),
            card,
            batch_tokens,
            batch_size,
            query_prefix: String::new(),
            passage_prefix: String::new(),
            compact_mode: CompactMode::None,
            matryoshka_dim: None,
            query_cache: Mutex::new(QueryCache::new(256)),
        }
    }

    /// Configure input text compaction prior to tokenization.
    pub fn with_compaction(mut self, mode: CompactMode) -> Self {
        self.compact_mode = mode;
        self
    }

    /// Configure Matryoshka dimension truncation + L2 renormalization (`dim <= card.dim`).
    pub fn with_matryoshka_dim(mut self, dim: u16) -> Self {
        if dim > 0 && dim < self.card.dim {
            self.matryoshka_dim = Some(dim);
        } else {
            self.matryoshka_dim = None;
        }
        self
    }

    /// Configure the LRU query cache capacity (`0` disables caching).
    pub fn with_query_cache_cap(self, cap: usize) -> Self {
        if let Ok(mut guard) = self.query_cache.lock() {
            *guard = QueryCache::new(cap);
        }
        self
    }

    /// Returns `(hits, misses)` recorded by the LRU query cache.
    pub fn query_cache_stats(&self) -> (u64, u64) {
        self.query_cache
            .lock()
            .map(|c| (c.hits, c.misses))
            .unwrap_or((0, 0))
    }

    /// The card of the model this embedder runs.
    pub fn card(&self) -> &Card {
        &self.card
    }

    fn effective_dim(&self) -> usize {
        usize::from(
            self.matryoshka_dim
                .map_or(self.card.dim, |d| d.min(self.card.dim)),
        )
    }

    fn maybe_compact_inputs(&self, inputs: &[&str]) -> Option<Vec<String>> {
        if self.compact_mode == CompactMode::None {
            return None;
        }
        Some(
            inputs
                .iter()
                .map(|s| {
                    let det = lang::detect(s.as_bytes()).lang;
                    let compacted = compact_for_embedding(s.as_bytes(), det, self.compact_mode);
                    String::from_utf8_lossy(&compacted).into_owned()
                })
                .collect(),
        )
    }

    fn embed_prefixed(
        &self,
        prefix: &str,
        inputs: &[&str],
        output: &mut [f32],
    ) -> Result<(), EmbedError> {
        if inputs.is_empty() {
            return Ok(());
        }
        let compacted = self.maybe_compact_inputs(inputs);
        let prepared: Vec<&str> = match compacted.as_ref() {
            Some(vec_s) => vec_s.iter().map(String::as_str).collect(),
            None => inputs.to_vec(),
        };
        if prefix.is_empty() {
            return self.embed_raw_batch(&prepared, output);
        }
        let owned: Vec<String> = prepared
            .iter()
            .map(|text| alloc::format!("{prefix}{text}"))
            .collect();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        self.embed_raw_batch(&refs, output)
    }

    fn embed_raw_batch(&self, inputs: &[&str], output: &mut [f32]) -> Result<(), EmbedError> {
        let full_dim = usize::from(self.card.dim);
        let out_dim = self.effective_dim();
        if output.len() < inputs.len() * out_dim {
            return Err(EmbedError::OutputTooSmall);
        }
        if inputs.is_empty() {
            return Ok(());
        }

        let mut guard = self.backend.lock().map_err(|_| EmbedError::Backend)?;
        let backend: &mut B = &mut guard;
        let text_bytes: Vec<&[u8]> = inputs.iter().map(|s| s.as_bytes()).collect();

        if let Some(all_ids) = backend.tokenize_batch(&text_bytes) {
            let lengths: Vec<usize> = all_ids.iter().map(Vec::len).collect();
            let batches = plan_batches(&lengths, self.batch_tokens, self.batch_size);
            for batch in &batches {
                let seqs: Vec<&[u32]> = batch
                    .items
                    .iter()
                    .map(|&index| all_ids[index].as_slice())
                    .collect();
                let mut scratch = vec![0f32; seqs.len() * full_dim];
                backend.embed_tokenized(&seqs, &mut scratch)?;
                for (row, &index) in batch.items.iter().enumerate() {
                    let dst = &mut output[index * out_dim..(index + 1) * out_dim];
                    dst.copy_from_slice(&scratch[row * full_dim..row * full_dim + out_dim]);
                    if !l2_normalize_in_place(dst) {
                        dst.fill(0.0);
                    }
                }
            }
            return Ok(());
        }

        let lengths: Vec<usize> = text_bytes
            .iter()
            .map(|bytes| backend.token_count(bytes))
            .collect();
        let batches = plan_batches(&lengths, self.batch_tokens, self.batch_size);

        for batch in &batches {
            let texts: Vec<&[u8]> = batch.items.iter().map(|&index| text_bytes[index]).collect();
            let mut scratch = vec![0f32; texts.len() * full_dim];
            backend.embed(&texts, &mut scratch)?;

            for (row, &index) in batch.items.iter().enumerate() {
                let dst = &mut output[index * out_dim..(index + 1) * out_dim];
                dst.copy_from_slice(&scratch[row * full_dim..row * full_dim + out_dim]);
                if !l2_normalize_in_place(dst) {
                    dst.fill(0.0);
                }
            }
        }
        Ok(())
    }
}

impl<B: OnnxBackend> Embedder for LocalEmbedder<B> {
    fn spec(&self) -> EmbedSpec {
        let mut s = self.card.spec();
        s.dim = self.effective_dim() as u16;
        s
    }

    fn model_id(&self) -> &str {
        &self.card.id
    }

    fn dimensions(&self) -> usize {
        self.effective_dim()
    }

    fn max_tokens(&self) -> u16 {
        self.card.max_tokens.min(u32::from(u16::MAX)) as u16
    }

    fn embed_queries(&self, inputs: &[&str], output: &mut [f32]) -> Result<(), EmbedError> {
        let out_dim = self.effective_dim();
        if output.len() < inputs.len() * out_dim {
            return Err(EmbedError::OutputTooSmall);
        }
        if inputs.is_empty() {
            return Ok(());
        }

        let compacted = self.maybe_compact_inputs(inputs);
        let prepared: Vec<&str> = match compacted.as_ref() {
            Some(vec_s) => vec_s.iter().map(String::as_str).collect(),
            None => inputs.to_vec(),
        };
        let keys: Vec<String> = prepared
            .iter()
            .map(|t| {
                if self.query_prefix.is_empty() {
                    String::from(*t)
                } else {
                    alloc::format!("{}{t}", self.query_prefix)
                }
            })
            .collect();

        let mut misses_idx: Vec<usize> = Vec::new();
        {
            let mut cache = self.query_cache.lock().map_err(|_| EmbedError::Backend)?;
            for (idx, key) in keys.iter().enumerate() {
                if let Some(cached) = cache.get(key)
                    && cached.len() == out_dim
                {
                    output[idx * out_dim..(idx + 1) * out_dim].copy_from_slice(cached);
                } else {
                    misses_idx.push(idx);
                }
            }
        }

        if misses_idx.is_empty() {
            return Ok(());
        }

        let miss_refs: Vec<&str> = misses_idx.iter().map(|&i| keys[i].as_str()).collect();
        let mut miss_out = vec![0f32; miss_refs.len() * out_dim];
        self.embed_raw_batch(&miss_refs, &mut miss_out)?;

        let mut cache = self.query_cache.lock().map_err(|_| EmbedError::Backend)?;
        for (pos, &idx) in misses_idx.iter().enumerate() {
            let slice = &miss_out[pos * out_dim..(pos + 1) * out_dim];
            output[idx * out_dim..(idx + 1) * out_dim].copy_from_slice(slice);
            cache.insert(keys[idx].clone(), slice.to_vec());
        }
        Ok(())
    }

    fn embed_passages(&self, inputs: &[&str], output: &mut [f32]) -> Result<(), EmbedError> {
        self.embed_prefixed(&self.passage_prefix, inputs, output)
    }

    fn embed_batch(&self, inputs: &[&str], output: &mut [f32]) -> Result<(), EmbedError> {
        self.embed_prefixed("", inputs, output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onnx::OnnxStatus;
    use alloc::string::ToString;
    use alloc::vec::Vec;

    /// A backend that answers without a model: every text becomes a vector
    /// whose first component is the text's length, so a caller can tell
    /// the rows apart after the normalization.
    #[derive(Debug, Default)]
    struct FakeBackend {
        dim: u16,
        batches: Vec<usize>,
    }

    impl OnnxBackend for FakeBackend {
        fn dim(&self) -> u16 {
            self.dim
        }

        fn token_count(&self, text: &[u8]) -> usize {
            text.len().div_ceil(4)
        }

        fn embed(&mut self, texts: &[&[u8]], out: &mut [f32]) -> Result<(), OnnxStatus> {
            self.batches.push(texts.len());
            let dim = usize::from(self.dim);
            for (row, text) in texts.iter().enumerate() {
                out[row * dim] = text.len() as f32;
                out[row * dim + 1] = 1.0;
            }
            Ok(())
        }

        fn score(
            &mut self,
            _query: &[u8],
            _passages: &[&[u8]],
            _out: &mut [f32],
        ) -> Result<(), OnnxStatus> {
            Ok(())
        }
    }

    /// A card for the fake model.
    fn card() -> Card {
        Card {
            id: "acme/e5-small".to_string(),
            dim: 4,
            sha256: rgy_core::sha256::sha256_hex(b"model"),
            licenses: alloc::vec!["apache-2.0".to_string()],
            tokenizer_version: 1,
            quantisation: crate::model::Quantisation::Int8,
            byte_size: 5,
            max_tokens: 512,
        }
    }

    /// The rows come back in the order the caller passed the texts, even
    /// though the planner sorts them by length.
    #[test]
    fn the_rows_come_back_in_input_order() {
        let backend = FakeBackend {
            dim: 4,
            batches: Vec::new(),
        };
        let embedder = LocalEmbedder::new(backend, card());
        let inputs = ["a", "bbbbbbbb", "cc"];
        let mut output = [0f32; 12];
        embedder.embed_batch(&inputs, &mut output).unwrap();
        for (row, text) in inputs.iter().enumerate() {
            let expected = text.len() as f32;
            let got = output[row * 4];
            let scale = output[row * 4 + 1];
            assert!((got / scale - expected).abs() < 1e-4, "row {row} is wrong");
        }
    }

    /// The vectors that come out are unit length: the crate normalizes
    /// them, whatever the runtime returned.
    #[test]
    fn the_vectors_are_normalized() {
        let backend = FakeBackend {
            dim: 4,
            batches: Vec::new(),
        };
        let embedder = LocalEmbedder::new(backend, card());
        let mut output = [0f32; 8];
        embedder.embed_batch(&["hello"], &mut output).unwrap();
        let norm: f64 = output
            .iter()
            .map(|x| (*x as f64) * (*x as f64))
            .sum::<f64>()
            .sqrt();
        assert!((norm - 1.0).abs() < 1e-6, "norm was {norm}");
    }

    /// The batches respect the limits the embedder was built with.
    #[test]
    fn the_batches_respect_the_limits() {
        let backend = FakeBackend {
            dim: 4,
            batches: Vec::new(),
        };
        let embedder = LocalEmbedder::with_limits(backend, card(), 64, 2);
        let inputs = ["aaaa", "bbbbbbbb", "cc", "dddddddddd"];
        let mut output = [0f32; 16];
        embedder.embed_batch(&inputs, &mut output).unwrap();
        // The rows of the last batch are at most two, and the padded size
        // of a batch is at most 64 tokens.
        assert!(
            embedder
                .backend
                .lock()
                .unwrap()
                .batches
                .iter()
                .all(|&rows| rows <= 2)
        );
    }

    /// A buffer that is too small is refused, and nothing is written.
    #[test]
    fn a_short_buffer_is_refused() {
        let backend = FakeBackend {
            dim: 4,
            batches: Vec::new(),
        };
        let embedder = LocalEmbedder::new(backend, card());
        let mut output = [7f32; 7];
        let err = embedder.embed_batch(&["a", "b"], &mut output).unwrap_err();
        assert_eq!(err, EmbedError::OutputTooSmall);
        assert_eq!(output, [7f32; 7]);
    }

    /// Nothing to embed is nothing to do.
    #[test]
    fn an_empty_call_succeeds() {
        let backend = FakeBackend {
            dim: 4,
            batches: Vec::new(),
        };
        let embedder = LocalEmbedder::new(backend, card());
        let mut output: [f32; 0] = [];
        assert!(embedder.embed_batch(&[], &mut output).is_ok());
    }

    /// The embedder carries the model's identity.
    #[test]
    fn the_embedder_carries_the_identity() {
        let card = card();
        let embedder = LocalEmbedder::new(FakeBackend::default(), card.clone());
        assert_eq!(embedder.model_id(), card.id);
        assert_eq!(embedder.dimensions(), 4);
        assert_eq!(embedder.spec().model_id, card.model_id());
    }

    #[test]
    fn single_pass_tokenization_lru_cache_compaction_and_matryoshka_work() {
        use core::sync::atomic::{AtomicUsize, Ordering};

        struct SinglePassMock {
            dim: u16,
            tok_calls: AtomicUsize,
            embed_calls: AtomicUsize,
        }

        impl OnnxBackend for SinglePassMock {
            fn dim(&self) -> u16 {
                self.dim
            }
            fn token_count(&self, _text: &[u8]) -> usize {
                self.tok_calls.fetch_add(1, Ordering::Relaxed);
                1
            }
            fn tokenize_batch(&self, texts: &[&[u8]]) -> Option<Vec<Vec<u32>>> {
                self.tok_calls.fetch_add(texts.len(), Ordering::Relaxed);
                Some(
                    texts
                        .iter()
                        .map(|t| t.iter().map(|&b| u32::from(b)).collect())
                        .collect(),
                )
            }
            fn embed_tokenized(
                &mut self,
                token_ids: &[&[u32]],
                out: &mut [f32],
            ) -> Result<(), OnnxStatus> {
                self.embed_calls
                    .fetch_add(token_ids.len(), Ordering::Relaxed);
                let dim = usize::from(self.dim);
                for (r, seq) in token_ids.iter().enumerate() {
                    out[r * dim] = seq.len() as f32;
                    out[r * dim + 1] = 1.0;
                    out[r * dim + 2] = 0.5;
                    out[r * dim + 3] = 0.25;
                }
                Ok(())
            }
            fn embed(&mut self, _texts: &[&[u8]], _out: &mut [f32]) -> Result<(), OnnxStatus> {
                panic!("embed_tokenized path must avoid calling embed()");
            }
            fn score(
                &mut self,
                _query: &[u8],
                _passages: &[&[u8]],
                _out: &mut [f32],
            ) -> Result<(), OnnxStatus> {
                Ok(())
            }
        }

        let mock = SinglePassMock {
            dim: 4,
            tok_calls: AtomicUsize::new(0),
            embed_calls: AtomicUsize::new(0),
        };
        let embedder = LocalEmbedder::new(mock, card())
            .with_compaction(CompactMode::Light)
            .with_matryoshka_dim(2);
        assert_eq!(embedder.dimensions(), 2);

        let mut out1 = [0f32; 4];
        embedder
            .embed_queries(
                &["### Titulo\n\ncomo   replicar", "consulta dois"],
                &mut out1,
            )
            .unwrap();
        // Single-pass tokenization: exactly 2 texts tokenized (not 4x/6x!).
        assert_eq!(
            embedder
                .backend
                .lock()
                .unwrap()
                .tok_calls
                .load(Ordering::Relaxed),
            2
        );
        assert_eq!(embedder.query_cache_stats(), (0, 2));

        // Cache hit: repeats do NOT invoke tokenizer or backend!
        let mut out2 = [0f32; 2];
        embedder
            .embed_queries(&["### Titulo\n\ncomo   replicar"], &mut out2)
            .unwrap();
        assert_eq!(out2, out1[..2]);
        assert_eq!(
            embedder
                .backend
                .lock()
                .unwrap()
                .embed_calls
                .load(Ordering::Relaxed),
            2
        );
        assert_eq!(embedder.query_cache_stats(), (1, 2));

        // Verify Matryoshka L2 normalization to dim=2.
        let n2 = out2[0] * out2[0] + out2[1] * out2[1];
        assert!((n2 - 1.0).abs() < 1e-5, "norm^2={n2}");
    }
}
