// SPDX-License-Identifier: AGPL-3.0-only

//! The models this build knows about.
//!
//! A model is not "a file the user downloaded": it is a **pinned pair** —
//! the weights and the vocabulary — with a SHA-256 for each, and the
//! pair's identity is what the vectors carry. Two models that produce the
//! same dimension and different vectors are still different models, and
//! an index that mixed them would be scoring a vector against a space it
//! does not live in.
//!
//! So the registry holds the pinned facts and nothing else: the id, the
//! dimension, the two digests, the sizes, the licence and where the bytes
//! come from. The install checks the bytes against the digests BEFORE
//! they are loaded, and a model that is not in the registry cannot be
//! installed at all: an unpinned model is a model whose vectors cannot be
//! reproduced, and this product's vectors are meant to be reproducible.
//!
//! The registry is deliberately **small and explicit**. It is not a
//! catalogue and it will not become one: every entry here is a promise
//! about bytes, and a promise about bytes has to be checked by a human
//! before it is made.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::model::{Card, Quantisation};

/// What a model is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelKind {
    /// A model that turns a text into a vector.
    Embedder,
    /// A model that scores a (query, passage) pair.
    ///
    /// The two are different kinds of model: one produces a vector and
    /// reads one text, the other produces a score and reads two. A reader
    /// who installed one of them has not installed the other.
    Reranker,
}

/// Which tokenizer algorithm and normalization the model expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenizerKind {
    WordPieceUncased,
    WordPieceCased,
    SentencePieceUnigram,
}

/// How token-level hidden states are pooled into a single embedding vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolingKind {
    Mean,
    Cls,
}

/// A pinned model: the weights, the vocabulary, and what they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSpec {
    /// The card: the model's identity and the weights' digest.
    pub card: Card,
    /// What the model is for.
    pub kind: ModelKind,
    /// The SHA-256 of the vocabulary file, hex.
    ///
    /// The vocabulary is part of the model: a different vocabulary is a
    /// different tokenizer, and a different tokenizer produces different
    /// vectors from the same text.
    pub vocab_sha256: String,
    /// The exact size of the vocabulary file, in bytes.
    pub vocab_bytes: u64,
    /// The name of the weights file, in the model's directory.
    pub weights_name: String,
    /// The name of the vocabulary file, in the model's directory.
    pub vocab_name: String,
    /// Where the weights come from.
    pub source: String,
    /// Where the vocabulary comes from.
    ///
    /// The vocabulary is a second file, and it is pinned as strictly as
    /// the weights: a different vocabulary is a different tokenizer.
    pub vocab_source: String,
    /// What the model is for, in one line.
    pub summary: String,
    /// Tokenizer algorithm used by the model.
    pub tokenizer_kind: TokenizerKind,
    /// Pooling strategy for sentence embeddings.
    pub pooling: PoolingKind,
    /// Padding token id expected in padded batches.
    pub pad_id: u32,
    /// Optional prefix prepended when embedding queries (e.g. `"query: "`).
    pub query_prefix: String,
    /// Optional prefix prepended when embedding passages (e.g. `"passage: "`).
    pub passage_prefix: String,
    /// Supported ISO 639-1 language codes, or `["*"]` for broad multilingual coverage.
    pub languages: Vec<String>,
    /// Native Matryoshka truncation dimensions supported by this model (empty = full dim only).
    pub matryoshka_dims: Vec<u16>,
    /// Whether contextualized hidden states support single-pass Late Chunking pooling.
    pub supports_late_chunking: bool,
}

impl ModelSpec {
    /// Whether this model supports a given language tag (`"pt"`, `"pt-BR"`, `"ja"`, ...).
    pub fn supports_language(&self, tag: &str) -> bool {
        if self.languages.iter().any(|l| l == "*") {
            return true;
        }
        let head = tag.split(['-', '_']).next().unwrap_or(tag);
        self.languages
            .iter()
            .any(|l| l.eq_ignore_ascii_case(head) || l.eq_ignore_ascii_case(tag))
    }

    /// Whether this model is broadly multilingual (`"*"`).
    pub fn is_multilingual(&self) -> bool {
        self.languages.iter().any(|l| l == "*")
    }
}

/// The models this build knows about.
///
/// The list is the *registry*, and a model that is not here is not
/// installable: the digests are what make the vectors reproducible, and
/// an unpinned model would make them irreproducible.
pub fn known_models() -> Vec<ModelSpec> {
    let mut models = Vec::new();

    // The English sentence encoder. 384 dimensions, 256 tokens of
    // context, Apache-2.0, and the weights are the float32 ONNX export.
    let mut card = Card::new(
        "sentence-transformers/all-MiniLM-L6-v2",
        384,
        "6fd5d72fe4589f189f8ebc006442dbb529bb7ce38f8082112682524616046452",
    );
    card.licenses = vec![String::from("Apache-2.0")];
    card.quantisation = Quantisation::Fp32;
    card.byte_size = 90_405_214;
    card.max_tokens = 256;
    card.tokenizer_version = 60423;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Embedder,
        vocab_sha256: String::from(
            "07eced375cec144d27c900241f3e339478dec958f92fddbc551f295c992038a3",
        ),
        vocab_bytes: 231_508,
        weights_name: String::from("model.onnx"),
        vocab_name: String::from("vocab.txt"),
        source: String::from(
            "https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2/resolve/main/onnx/model.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2/resolve/main/vocab.txt",
        ),
        summary: String::from("an English sentence encoder, 384 dimensions"),
        tokenizer_kind: TokenizerKind::WordPieceUncased,
        pooling: PoolingKind::Mean,
        pad_id: 0,
        query_prefix: String::new(),
        passage_prefix: String::new(),
        languages: vec![String::from("en")],
        matryoshka_dims: Vec::new(),
        supports_late_chunking: false,
    });

    // The English cross-encoder: it reads a (query, passage) PAIR and says
    // how well the passage answers the query.
    let mut card = Card::new(
        "cross-encoder/ms-marco-MiniLM-L-6-v2",
        1,
        "5d3e70fd0c9ff14b9b5169a51e957b7a9c74897afd0a35ce4bd318150c1d4d4a",
    );
    card.licenses = vec![String::from("Apache-2.0")];
    card.quantisation = Quantisation::Fp32;
    card.byte_size = 91_011_230;
    card.max_tokens = 512;
    card.tokenizer_version = 60423;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Reranker,
        vocab_sha256: String::from(
            "07eced375cec144d27c900241f3e339478dec958f92fddbc551f295c992038a3",
        ),
        vocab_bytes: 231_508,
        weights_name: String::from("model.onnx"),
        vocab_name: String::from("vocab.txt"),
        source: String::from(
            "https://huggingface.co/cross-encoder/ms-marco-MiniLM-L-6-v2/resolve/main/onnx/model.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/cross-encoder/ms-marco-MiniLM-L-6-v2/resolve/main/vocab.txt",
        ),
        summary: String::from("an English cross-encoder: it scores a query against a passage"),
        tokenizer_kind: TokenizerKind::WordPieceUncased,
        pooling: PoolingKind::Cls,
        pad_id: 0,
        query_prefix: String::new(),
        passage_prefix: String::new(),
        languages: vec![String::from("en")],
        matryoshka_dims: Vec::new(),
        supports_late_chunking: false,
    });

    // Multilingual E5 small: 384 dimensions, 512 tokens, MIT, ~100 languages
    // (Latin including PT-BR, CJK, Arabic, Indic, Cyrillic, Southeast Asian, etc.).
    let mut card = Card::new(
        "intfloat/multilingual-e5-small",
        384,
        "ca456c06b3a9505ddfd9131408916dd79290368331e7d76bb621f1cba6bc8665",
    );
    card.licenses = vec![String::from("MIT")];
    card.quantisation = Quantisation::Fp32;
    card.byte_size = 470_268_510;
    card.max_tokens = 512;
    card.tokenizer_version = 17419;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Embedder,
        vocab_sha256: String::from(
            "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
        ),
        vocab_bytes: 17_082_730,
        weights_name: String::from("model.onnx"),
        vocab_name: String::from("tokenizer.json"),
        source: String::from(
            "https://huggingface.co/intfloat/multilingual-e5-small/resolve/main/onnx/model.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/intfloat/multilingual-e5-small/resolve/main/onnx/tokenizer.json",
        ),
        summary: String::from(
            "a multilingual sentence encoder (~100 languages, PT-BR/EN/CJK/AR/HI/RU), 384 dimensions",
        ),
        tokenizer_kind: TokenizerKind::SentencePieceUnigram,
        pooling: PoolingKind::Mean,
        pad_id: 0,
        query_prefix: String::from("query: "),
        passage_prefix: String::from("passage: "),
        languages: vec![String::from("*")],
        matryoshka_dims: Vec::new(),
        supports_late_chunking: false,
    });

    // Quantized FP16 variant of multilingual-e5-small (2x smaller, verified on tract-onnx).
    let mut card = Card::new(
        "Xenova/multilingual-e5-small-fp16",
        384,
        "0e0fe349c99ea21c6f3aa273af21f7fb753c1e1174ef1647032029c2be3251c3",
    );
    card.licenses = vec![String::from("MIT")];
    card.quantisation = Quantisation::Fp16;
    card.byte_size = 235_336_732;
    card.max_tokens = 512;
    card.tokenizer_version = 17419;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Embedder,
        vocab_sha256: String::from(
            "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
        ),
        vocab_bytes: 17_082_730,
        weights_name: String::from("model_fp16.onnx"),
        vocab_name: String::from("tokenizer.json"),
        source: String::from(
            "https://huggingface.co/Xenova/multilingual-e5-small/resolve/main/onnx/model_fp16.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/Xenova/multilingual-e5-small/resolve/main/tokenizer.json",
        ),
        summary: String::from(
            "FP16 quantized multilingual-e5-small (~100 languages, 2x smaller), 384 dimensions",
        ),
        tokenizer_kind: TokenizerKind::SentencePieceUnigram,
        pooling: PoolingKind::Mean,
        pad_id: 0,
        query_prefix: String::from("query: "),
        passage_prefix: String::from("passage: "),
        languages: vec![String::from("*")],
        matryoshka_dims: Vec::new(),
        supports_late_chunking: false,
    });

    // Quantized INT8 variant of multilingual-e5-small (4x smaller, verified on tract-onnx).
    let mut card = Card::new(
        "Xenova/multilingual-e5-small-int8",
        384,
        "4d24e2bc01a447951524466ef533e52944bf48509e6552810bcee1a2711cb02c",
    );
    card.licenses = vec![String::from("MIT")];
    card.quantisation = Quantisation::Int8;
    card.byte_size = 118_054_593;
    card.max_tokens = 512;
    card.tokenizer_version = 17419;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Embedder,
        vocab_sha256: String::from(
            "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
        ),
        vocab_bytes: 17_082_730,
        weights_name: String::from("model_int8.onnx"),
        vocab_name: String::from("tokenizer.json"),
        source: String::from(
            "https://huggingface.co/Xenova/multilingual-e5-small/resolve/main/onnx/model_int8.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/Xenova/multilingual-e5-small/resolve/main/tokenizer.json",
        ),
        summary: String::from(
            "INT8 quantized multilingual-e5-small (~100 languages, 4x smaller), 384 dimensions",
        ),
        tokenizer_kind: TokenizerKind::SentencePieceUnigram,
        pooling: PoolingKind::Mean,
        pad_id: 0,
        query_prefix: String::from("query: "),
        passage_prefix: String::from("passage: "),
        languages: vec![String::from("*")],
        matryoshka_dims: Vec::new(),
        supports_late_chunking: false,
    });

    // Xenova/bge-m3 (FP16): 1024-d, 8192 context, ~100 languages, MIT.
    let mut card = Card::new(
        "Xenova/bge-m3-fp16",
        1024,
        "4f1a646a3d4f39985589e9991a717044ede8278617fe55e3d246838bc05055e9",
    );
    card.licenses = vec![String::from("MIT")];
    card.quantisation = Quantisation::Fp16;
    card.byte_size = 1_133_992_936;
    card.max_tokens = 8192;
    card.tokenizer_version = 4199;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Embedder,
        vocab_sha256: String::from(
            "6710678b12670bc442b99edc952c4d996ae309a7020c1fa0096dd245c2faf790",
        ),
        vocab_bytes: 17_082_821,
        weights_name: String::from("model_fp16.onnx"),
        vocab_name: String::from("tokenizer.json"),
        source: String::from(
            "https://huggingface.co/Xenova/bge-m3/resolve/main/onnx/model_fp16.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/Xenova/bge-m3/resolve/main/tokenizer.json",
        ),
        summary: String::from(
            "FP16 BGE-M3 multilingual long-context encoder (8192 tokens, 100+ languages), 1024 dimensions",
        ),
        tokenizer_kind: TokenizerKind::SentencePieceUnigram,
        pooling: PoolingKind::Cls,
        pad_id: 1,
        query_prefix: String::new(),
        passage_prefix: String::new(),
        languages: vec![String::from("*")],
        matryoshka_dims: Vec::new(),
        supports_late_chunking: true,
    });

    // Xenova/bge-m3 (INT8): 1024-d, 8192 context, ~100 languages, MIT.
    let mut card = Card::new(
        "Xenova/bge-m3-int8",
        1024,
        "a206e10e995aa2a833924bcd725ba5dd6c3425cd34bac3cf2b5677cd2a1c51d6",
    );
    card.licenses = vec![String::from("MIT")];
    card.quantisation = Quantisation::Int8;
    card.byte_size = 568_456_694;
    card.max_tokens = 8192;
    card.tokenizer_version = 4199;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Embedder,
        vocab_sha256: String::from(
            "6710678b12670bc442b99edc952c4d996ae309a7020c1fa0096dd245c2faf790",
        ),
        vocab_bytes: 17_082_821,
        weights_name: String::from("model_int8.onnx"),
        vocab_name: String::from("tokenizer.json"),
        source: String::from(
            "https://huggingface.co/Xenova/bge-m3/resolve/main/onnx/model_int8.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/Xenova/bge-m3/resolve/main/tokenizer.json",
        ),
        summary: String::from(
            "INT8 BGE-M3 multilingual long-context encoder (8192 tokens, 100+ languages), 1024 dimensions",
        ),
        tokenizer_kind: TokenizerKind::SentencePieceUnigram,
        pooling: PoolingKind::Cls,
        pad_id: 1,
        query_prefix: String::new(),
        passage_prefix: String::new(),
        languages: vec![String::from("*")],
        matryoshka_dims: Vec::new(),
        supports_late_chunking: true,
    });

    // onnx-community/gte-multilingual-base (FP16): 768-d Matryoshka, 8192 context, Apache-2.0.
    let mut card = Card::new(
        "onnx-community/gte-multilingual-base-fp16",
        768,
        "f1d0f4ec988a6c17387d3b256e631deea506a891aed3a6ded4f9bf09386cc38e",
    );
    card.licenses = vec![String::from("Apache-2.0")];
    card.quantisation = Quantisation::Fp16;
    card.byte_size = 627_988_827;
    card.max_tokens = 8192;
    card.tokenizer_version = 22074;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Embedder,
        vocab_sha256: String::from(
            "3a56def25aa40facc030ea8b0b87f3688e4b3c39eb8b45d5702b3a1300fe2a20",
        ),
        vocab_bytes: 17_082_734,
        weights_name: String::from("model_fp16.onnx"),
        vocab_name: String::from("tokenizer.json"),
        source: String::from(
            "https://huggingface.co/onnx-community/gte-multilingual-base/resolve/main/onnx/model_fp16.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/onnx-community/gte-multilingual-base/resolve/main/tokenizer.json",
        ),
        summary: String::from(
            "FP16 GTE-multilingual-base (8192 tokens, native Matryoshka 768/512/256/128), Apache-2.0",
        ),
        tokenizer_kind: TokenizerKind::SentencePieceUnigram,
        pooling: PoolingKind::Cls,
        pad_id: 1,
        query_prefix: String::new(),
        passage_prefix: String::new(),
        languages: vec![String::from("*")],
        matryoshka_dims: vec![768, 512, 256, 128],
        supports_late_chunking: true,
    });

    // onnx-community/gte-multilingual-base (INT8): 768-d Matryoshka, 8192 context, Apache-2.0.
    let mut card = Card::new(
        "onnx-community/gte-multilingual-base-int8",
        768,
        "ab2bd164ebd8ca9003dc49a981b611e849b5d326f504c8873ba76e07fa6c0082",
    );
    card.licenses = vec![String::from("Apache-2.0")];
    card.quantisation = Quantisation::Int8;
    card.byte_size = 340_318_797;
    card.max_tokens = 8192;
    card.tokenizer_version = 22074;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Embedder,
        vocab_sha256: String::from(
            "3a56def25aa40facc030ea8b0b87f3688e4b3c39eb8b45d5702b3a1300fe2a20",
        ),
        vocab_bytes: 17_082_734,
        weights_name: String::from("model_int8.onnx"),
        vocab_name: String::from("tokenizer.json"),
        source: String::from(
            "https://huggingface.co/onnx-community/gte-multilingual-base/resolve/main/onnx/model_int8.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/onnx-community/gte-multilingual-base/resolve/main/tokenizer.json",
        ),
        summary: String::from(
            "INT8 GTE-multilingual-base (8192 tokens, native Matryoshka 768/512/256/128), Apache-2.0",
        ),
        tokenizer_kind: TokenizerKind::SentencePieceUnigram,
        pooling: PoolingKind::Cls,
        pad_id: 1,
        query_prefix: String::new(),
        passage_prefix: String::new(),
        languages: vec![String::from("*")],
        matryoshka_dims: vec![768, 512, 256, 128],
        supports_late_chunking: true,
    });

    // Snowflake/snowflake-arctic-embed-m-v2.0 (INT8): 768-d Matryoshka 768/256, 8192 context, Apache-2.0.
    let mut card = Card::new(
        "Snowflake/snowflake-arctic-embed-m-v2.0-int8",
        768,
        "03d923bb1850ebdccb068e2f3abd8aa43fe81c50d07d037ef103fe3d0fb78e3b",
    );
    card.licenses = vec![String::from("Apache-2.0")];
    card.quantisation = Quantisation::Int8;
    card.byte_size = 310_916_060;
    card.max_tokens = 8192;
    card.tokenizer_version = 52465;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Embedder,
        vocab_sha256: String::from(
            "f1cc44ad7faaeec47241864835473fd5403f2da94673f3f764a77ebcb0a803ec",
        ),
        vocab_bytes: 17_083_009,
        weights_name: String::from("model_int8.onnx"),
        vocab_name: String::from("tokenizer.json"),
        source: String::from(
            "https://huggingface.co/Snowflake/snowflake-arctic-embed-m-v2.0/resolve/main/onnx/model_int8.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/Snowflake/snowflake-arctic-embed-m-v2.0/resolve/main/tokenizer.json",
        ),
        summary: String::from(
            "INT8 Snowflake Arctic Embed m v2.0 (8192 tokens, Matryoshka 768/256, 75+ languages), Apache-2.0",
        ),
        tokenizer_kind: TokenizerKind::SentencePieceUnigram,
        pooling: PoolingKind::Cls,
        pad_id: 1,
        query_prefix: String::from("query: "),
        passage_prefix: String::new(),
        languages: vec![String::from("*")],
        matryoshka_dims: vec![768, 256],
        supports_late_chunking: true,
    });

    // Multilingual mMARCO cross-encoder reranker: XLM-R/MiniLMv2 distilled, 512 tokens.
    let mut card = Card::new(
        "cross-encoder/mmarco-mMiniLMv2-L12-H384-v1",
        1,
        "3e9a03ed1e966f7c5288dd4230e3d6a9bf5e3a170a06f1f4241c5bca12c6487c",
    );
    card.licenses = vec![String::from("Apache-2.0")];
    card.quantisation = Quantisation::Fp32;
    card.byte_size = 470_883_696;
    card.max_tokens = 512;
    card.tokenizer_version = 49762;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Reranker,
        vocab_sha256: String::from(
            "62c24cdc13d4c9952d63718d6c9fa4c287974249e16b7ade6d5a85e7bbb75626",
        ),
        vocab_bytes: 17_082_660,
        weights_name: String::from("model.onnx"),
        vocab_name: String::from("tokenizer.json"),
        source: String::from(
            "https://huggingface.co/cross-encoder/mmarco-mMiniLMv2-L12-H384-v1/resolve/main/onnx/model.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/cross-encoder/mmarco-mMiniLMv2-L12-H384-v1/resolve/main/tokenizer.json",
        ),
        summary: String::from("a multilingual cross-encoder (~100 languages including PT-BR)"),
        tokenizer_kind: TokenizerKind::SentencePieceUnigram,
        pooling: PoolingKind::Cls,
        pad_id: 1,
        query_prefix: String::new(),
        passage_prefix: String::new(),
        languages: vec![String::from("*")],
        matryoshka_dims: Vec::new(),
        supports_late_chunking: false,
    });

    // onnx-community/bge-reranker-v2-m3 (INT8): 8192 context multilingual cross-encoder, MIT.
    let mut card = Card::new(
        "onnx-community/bge-reranker-v2-m3-int8",
        1,
        "912fc1215c2dbff6499700534bd8d31253af01573861abbfc43afd1fab6cce5d",
    );
    card.licenses = vec![String::from("MIT")];
    card.quantisation = Quantisation::Int8;
    card.byte_size = 570_727_094;
    card.max_tokens = 8192;
    card.tokenizer_version = 63627;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Reranker,
        vocab_sha256: String::from(
            "8bf8afbfd11306bd872018c53bfdf2e160a56f8edbcf49933324404791c148d3",
        ),
        vocab_bytes: 17_082_900,
        weights_name: String::from("model_int8.onnx"),
        vocab_name: String::from("tokenizer.json"),
        source: String::from(
            "https://huggingface.co/onnx-community/bge-reranker-v2-m3-ONNX/resolve/main/onnx/model_int8.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/onnx-community/bge-reranker-v2-m3-ONNX/resolve/main/tokenizer.json",
        ),
        summary: String::from(
            "INT8 BGE-Reranker-v2-M3 multilingual cross-encoder (8192 tokens, 100+ languages), MIT",
        ),
        tokenizer_kind: TokenizerKind::SentencePieceUnigram,
        pooling: PoolingKind::Cls,
        pad_id: 1,
        query_prefix: String::new(),
        passage_prefix: String::new(),
        languages: vec![String::from("*")],
        matryoshka_dims: Vec::new(),
        supports_late_chunking: false,
    });

    // jinaai/jina-reranker-v2-base-multilingual (INT8): 1024 context, CC-BY-NC-4.0.
    let mut card = Card::new(
        "jinaai/jina-reranker-v2-base-multilingual-int8",
        1,
        "c5220cf8fe023f8aa0ed2a3eb787d4451a7f17cf53f6b787e35718dd4b8815c3",
    );
    card.licenses = vec![String::from("CC-BY-NC-4.0")];
    card.quantisation = Quantisation::Int8;
    card.byte_size = 279_577_152;
    card.max_tokens = 1024;
    card.tokenizer_version = 22074;
    models.push(ModelSpec {
        card,
        kind: ModelKind::Reranker,
        vocab_sha256: String::from(
            "3a56def25aa40facc030ea8b0b87f3688e4b3c39eb8b45d5702b3a1300fe2a20",
        ),
        vocab_bytes: 17_082_734,
        weights_name: String::from("model_int8.onnx"),
        vocab_name: String::from("tokenizer.json"),
        source: String::from(
            "https://huggingface.co/jinaai/jina-reranker-v2-base-multilingual/resolve/main/onnx/model_int8.onnx",
        ),
        vocab_source: String::from(
            "https://huggingface.co/jinaai/jina-reranker-v2-base-multilingual/resolve/main/tokenizer.json",
        ),
        summary: String::from(
            "INT8 Jina-Reranker-v2 multilingual cross-encoder (1024 tokens, 100+ languages)",
        ),
        tokenizer_kind: TokenizerKind::SentencePieceUnigram,
        pooling: PoolingKind::Cls,
        pad_id: 1,
        query_prefix: String::new(),
        passage_prefix: String::new(),
        languages: vec![String::from("*")],
        matryoshka_dims: Vec::new(),
        supports_late_chunking: false,
    });

    models
}

/// The model with this id, if the registry knows it.
///
/// The id is the full one: `sentence-transformers/all-MiniLM-L6-v2`. The
/// short name is accepted too, because a user who typed the short name
/// meant the one model it can mean.
pub fn find(id: &str) -> Option<ModelSpec> {
    let models = known_models();
    if let Some(found) = models.iter().find(|m| m.card.id == id) {
        return Some(found.clone());
    }
    let short = id.rsplit('/').next().unwrap_or(id);
    models
        .into_iter()
        .find(|m| m.card.id.rsplit('/').next().unwrap_or(&m.card.id) == short)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_model_carries_everything_an_install_needs() {
        for model in known_models() {
            assert!(
                model.card.is_complete(),
                "the card of {} is not complete",
                model.card.id
            );
            assert_eq!(
                model.vocab_sha256.len(),
                64,
                "the vocabulary digest is not a digest"
            );
            assert!(model.vocab_bytes > 0);
            assert!(model.source.starts_with("https://"));
            assert!(!model.summary.is_empty());
        }
    }

    #[test]
    fn a_model_is_found_by_its_full_id_and_by_its_short_name() {
        let full = find("sentence-transformers/all-MiniLM-L6-v2").expect("the model is known");
        let short = find("all-MiniLM-L6-v2").expect("the model is known by its short name");
        assert_eq!(full.card.id, short.card.id);
    }

    #[test]
    fn a_model_that_is_not_in_the_registry_is_not_found() {
        assert!(find("some/model-nobody-pinned").is_none());
    }

    #[test]
    fn the_two_kinds_of_model_are_told_apart() {
        let encoder = find("all-MiniLM-L6-v2").expect("the encoder is known");
        let reranker = find("ms-marco-MiniLM-L-6-v2").expect("the reranker is known");
        assert_eq!(encoder.kind, ModelKind::Embedder);
        assert_eq!(reranker.kind, ModelKind::Reranker);
    }

    #[test]
    fn the_two_models_share_their_vocabulary() {
        let encoder = find("all-MiniLM-L6-v2").expect("the encoder is known");
        let reranker = find("ms-marco-MiniLM-L-6-v2").expect("the reranker is known");
        assert_eq!(encoder.vocab_sha256, reranker.vocab_sha256);
    }
}
