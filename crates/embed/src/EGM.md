# crates/embed/src

## Overview

The library modules of `rgy-embed`. The crate root declares
`#![cfg_attr(not(feature = "std"), no_std)]`, `extern crate alloc`, and
brings in `std` only for the test macros and for the `std` feature.

Seven modules, and the shape of the crate is the shape of the seam:

- `model` — the card, the consent, the errors and the store: the gate an
  install has to pass.
- `sha256` — the digest that gate verifies against, written here because
  the library tree links no external crate.
- `tokenizer` — the contract the tokenizer has to keep: the version, the
  determinism key and the truncation policy.
- `embedder` — the null embedder, the local embedder, the batch planner and
  the L2 normalization.
- `rerank` — the null reranker, the cross-encoder, the budget and the tier
  rule.
- `onnx` — the C-ABI layouts and the backend trait, behind the `onnx`
  feature.
- `compute` — the compute-backend selection, behind the `gpu` feature.

No module opens a file, reads a clock, spawns a thread, names an OS type
or opens a socket.

## Subdirectories & Boundaries

- [embedder](./embedder/EGM.md) — the embedders, the batch planner and the
  normalization.
- [rerank](./rerank/EGM.md) — the rerankers, the budget and the tier rule.
- [tokenizer](./tokenizer/EGM.md) — the tokenizer's contract and its
  algorithm.
- [onnx](./onnx/EGM.md) — the seam to the runtime and the runtime itself.

## Interface

- `[lib.rs:model]`, `[lib.rs:sha256]`, `[lib.rs:tokenizer]`,
  `[lib.rs:embedder]`, `[lib.rs:rerank]`, `[lib.rs:onnx]`,
  `[lib.rs:compute]` — the modules.
- `[model.rs:Card]`, `[model.rs:Quantisation]`, `[model.rs:InstallConsent]`,
  `[model.rs:InstallRequest]`, `[model.rs:InstallError]`,
  `[model.rs:InstalledModel]`, `[model.rs:ModelStore]` — the card and the
  install gate.
- `[model.rs:EMBEDDING_VERSION]` — the version of the embedding pipeline;
  it is part of every vector's identity.
- `[sha256.rs:Sha256]`, `[sha256.rs:sha256]`, `[sha256.rs:sha256_hex]`,
  `[sha256.rs:hex_encode]`, `[sha256.rs:hex_decode]` — the digest.
- `[tokenizer.rs:TokenizerVersion]`, `[tokenizer.rs:DeterminismKey]`,
  `[tokenizer.rs:truncate_head_tail]`, `[tokenizer.rs:HEAD_TOKENS]` — the
  tokenizer's contract.
- `[embedder.rs:NullEmbedder]`, `[embedder.rs:LocalEmbedder]`,
  `[embedder.rs:plan_batches]`, `[embedder.rs:Batch]`,
  `[embedder.rs:l2_normalize_in_place]` — the embedders.
- `[embedder.rs:DEFAULT_BATCH_TOKENS]`, `[embedder.rs:DEFAULT_BATCH_SIZE]` —
  the design's batch limits: 8192 padded tokens, 64 rows.
- `[rerank.rs:NullReranker]`, `[rerank.rs:CrossEncoderReranker]`,
  `[rerank.rs:TractLtrReranker]`, `[rerank.rs:plan_rerank_budget]`,
  `[rerank.rs:CostModel]`, `[rerank.rs:select_tier]`, `[rerank.rs:Tier]`,
  `[rerank.rs:TierRequest]` — the rerankers.
- `[rerank.rs:RERANK_K_MIN]`, `[rerank.rs:RERANK_K_MAX]`,
  `[rerank.rs:RERANK_K_DEFAULT]` — the design's `K ∈ [20, 100]`, default 50.
- `[onnx.rs:EmbedRequest]`, `[onnx.rs:EmbedResponse]`,
  `[onnx.rs:RerankRequest]`, `[onnx.rs:RerankResponse]` — the `#[repr(C)]`
  layouts a shared library would fill in.
- `[onnx.rs:OrtCreate]`, `[onnx.rs:OrtRun]`, `[onnx.rs:OrtDestroy]` — the
  entry points such a library exports, named so that the library and the
  host's adapter speak the same dialect.
- `[onnx.rs:OnnxBackend]`, `[onnx.rs:PassageSource]`, `[onnx.rs:OnnxStatus]`,
  `[onnx.rs:ExternalOrtRuntime]`, `[onnx.rs:ExternalOrtAdapter]` — the seam
  with single-pass `tokenize_batch` / `embed_tokenized` hooks and a safe C-ABI
  host adapter.
- `[compute.rs:ComputeBackend]` — the backend selection.

## Invariants

- `[lib.rs:no_std]` — `#![no_std]` under the feature gate; `std` only for
  the test macros and the gated items.
- `[model.rs:Card::identity]` — the encoding of the card is fixed, so the
  model id is a function of the card and of nothing else.
- `[model.rs:InstallConsent::covers]` — the consent must be granted *and*
  name this model *and* name this digest.
- `[model.rs:ModelStore::install]` — the card, the consent and the digest
  are checked in that order, and a refusal leaves the store unchanged.
- `[sha256.rs:Sha256::absorb]` — the padding is not counted as message, so
  the digest is the digest of the message.
- `[tokenizer.rs:TokenizerVersion::of_bytes]` — the version is a hash of the
  tokenizer file: a changed tokenizer is a changed version, and an
  unchanged one is an unchanged version.
- `[tokenizer.rs:DeterminismKey::new]` — the key is the text, the tokenizer
  and the model, and nothing else.
- `[embedder/batch.rs:plan_batches]` — the plan is a partition of the
  inputs, the padded size of a batch is bounded, and the batches are as
  full as the rules allow.
- `[embedder/norm.rs:l2_normalize_in_place]` — the accumulation order is
  fixed and the sum is in `f64`; a refused vector is left untouched.
- `[embedder/local.rs:LocalEmbedder::embed_batch]` — the rows are written
  back to the caller's order, and a zero vector is written as zeros so the
  caller can drop and count it.
- `[rerank/budget.rs:plan_rerank_budget]` — the prefix never exceeds the
  budget, and it is the largest prefix that fits.
- `[rerank/tier.rs:select_tier]` — `--precision` wins over everything,
  `--rerank` asks for tier 2, and the default is tier 1.
- `[onnx.rs:OnnxStatus::from_code]` — an unknown status code is a backend
  failure: a runtime this crate does not know is not a runtime it can
  trust.
- `[onnx.rs:EmbedRequest]` — the C-ABI layouts are fixed, so a host
  implements this dialect and not a second one.

## Side Effects

- None. No file, no thread, no clock, no socket. The `alloc` growth of the
  vectors is the only resource use, and the host's runtime — which does all
  of the above — lives behind the seam.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
- `[tokenizer/wordpiece.rs:WordPiece]`,
  `[tokenizer/wordpiece.rs:WordPiece::from_vocab]`,
  `[tokenizer/wordpiece.rs:WordPiece::encode]` — the concrete tokenizer:
  BERT's normalize, split and WordPiece.
- `[onnx/native.rs:NativeOnnxBackend]`, `[onnx/native.rs:NativeOnnxBackend::load]`,
  `[onnx/native.rs:NativeOnnxBackend::from_bytes_with_spec]` — the clean-room
  `#![no_std]` ONNX runtime.
- `[registry.rs:known_models]`, `[registry.rs:find]`,
  `[registry.rs:ModelSpec]`, `[registry.rs:ModelKind]`,
  `[registry.rs:TokenizerKind]`, `[registry.rs:PoolingKind]` — the models this
  build knows about (English-only MiniLM, `intfloat/multilingual-e5-small`
  in `fp32`/`fp16`/`int8`, `Xenova/bge-m3` (`fp16`/`int8`),
  `onnx-community/gte-multilingual-base` (`fp16`/`int8`),
  `Snowflake/snowflake-arctic-embed-m-v2.0-int8`, plus multilingual rerankers
  `mmarco-mMiniLMv2`, `bge-reranker-v2-m3-int8`, and `jina-reranker-v2-base-multilingual-int8`),
  with pinned digests, `matryoshka_dims`, `supports_late_chunking`, tokenizer kind,
  pooling strategy, and query/passage prefixes.