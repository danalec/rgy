# crates/embed/src/onnx

## Overview

The seam to the runtime (`onnx.rs`) and the clean-room `#![no_std]` + `alloc`
ONNX runtime (`native.rs`, `graph.rs`, `ops.rs`, `proto.rs`, `tensor.rs`,
`simd.rs`, `math.rs`, `modular.rs`).

The entire ONNX execution stack runs in-house with zero external dependencies:
no `ort`, no `tract-*`, no `serde`, and no C shared library or external download
at build time. The crate stays `#![no_std]`-capable even with `--features onnx`.

## Interface

- `[proto.rs:parse_model_bytes]`, `[proto.rs:parse_model_path]` — zero-dependency
  ONNX Protobuf v3 decoder (`ModelProto`, `GraphProto`, `NodeProto`,
  `TensorProto`, `AttributeProto`, `external_data`).
- `[tensor.rs:Tensor]`, `[tensor.rs:DType]` — typed `#![no_std]` tensors and
  broadcasting.
- `[math.rs:f16_to_f32]`, `[math.rs:erf_f32]` — IEEE half-precision codecs and
  `#![no_std]` math functions.
- `[simd.rs:gemm_f32_nt]`, `[simd.rs:gemm_f32_f16_nt]`,
  `[simd.rs:matmul_u8_i8_nt]` — `AVX-512` / `AVX2` / `NEON` / scalar GEMM and
  quantized dot products parallelized via `rgy-par`.
- `[ops.rs:eval_node]` — ONNX operator kernels (Opsets 7–21) across Transformer,
  normalization, attention, and dynamic/static integer quantization ops.
- `[graph.rs:OnnxGraph]` — topological sort, constant folding, pre-transposed
  weight packing, and liveness-tracked runtime execution.
- `[native.rs:NativeOnnxBackend]` — a local ONNX embedding model.
- `[native.rs:NativeOnnxBackend::load]`,
  `[native.rs:NativeOnnxBackend::load_with_spec]`,
  `[native.rs:NativeOnnxBackend::from_bytes_with_spec]` — the model and its
  tokenizer/vocabulary, loaded and compiled once, supporting both 2-tensor and
  3-tensor ONNX inputs, model-specific `pad_id`, `PoolingKind::Mean`/`Cls`, and
  `F16`/`INT8`/`FP32` graphs.
- `[native.rs:NativeOnnxBackend::embed]`,
  `[native.rs:NativeOnnxBackend::tokenize_batch]`,
  `[native.rs:NativeOnnxBackend::embed_tokenized]`,
  `[native.rs:NativeOnnxBackend::embed_late_chunks]`,
  `[native.rs:NativeOnnxBackend::embed_token_vectors]` — single-pass
  tokenization, pooled embeddings, Late Chunking, and per-token hidden state
  extraction.
- `[native.rs:NativeCrossEncoder]` — a local ONNX cross-encoder: it reads a
  (query, passage) PAIR and says how well the passage answers.
- `[native.rs:NativeCrossEncoder::load]`,
  `[native.rs:NativeCrossEncoder::load_with_spec]`,
  `[native.rs:NativeCrossEncoder::from_bytes_with_spec]` — the model and its
  tokenizer/vocabulary.
- `[native.rs:NativeCrossEncoder::score]` — the pairs in, the logits out.
- `[modular.rs:VocabRemap]`, `[modular.rs:VocabPruneStats]`,
  `[modular.rs:select_vocab_for_scripts]`, `[modular.rs:select_vocab_for_profile]`,
  `[modular.rs:prune_model_embeddings]` — `#![no_std]` vocabulary sharding and
  embedding-table pruning (`RGVR` v1) applied directly to `ModelProto` before
  `OnnxGraph::compile`.
- `[modular.rs:LoraShard]`, `[modular.rs:LoraLayer]`, `[modular.rs:LoraMergeMode]`,
  `[modular.rs:weights_from_lang_profile]`, `[modular.rs:merge_lora_into_model]` —
  `#![no_std]` INT8 `.rgy-lora` shard codec (`RGL1` v1 + CRC32) with Linear and
  TIES weight fusion directly into `ModelProto` initializers for zero runtime
  inference overhead.
- `[modular.rs:ResidualAdapter]`, `[modular.rs:AdapterCalibStats]`,
  `[modular.rs:TripletExample]` — `#![no_std]` on-device post-embedding residual
  adapter (`RGA1` v1 + CRC32) with CPU triplet-loss SGD calibration.

## Invariants

- `[native.rs:NativeOnnxBackend::load]` — the model's axes are LEFT DYNAMIC:
  the batch is the load's business and the length is the text's.
- `[native.rs:NativeOnnxBackend::embed]` — the POOLING is the mean over the real
  tokens (or CLS), and the padded ones carry the mask's zero and are not in the
  sum.
- `[native.rs:NativeOnnxBackend::embed]` — the vectors are NOT normalized here:
  L2 normalization is the crate's business.
- `[native.rs:NativeOnnxBackend::score]` — the EMBEDDER is not a cross-encoder:
  the answer is `ModelUnavailable`.
- `[native.rs:NativeCrossEncoder::embed]` — the cross-encoder does not embed:
  it scores. The answer is `ModelUnavailable`.
- `[native.rs:NativeCrossEncoder::score]` — the pairs are encoded with token
  types telling the model which half is the question, and the scores are LOGITS.

## Side Effects

- None outside optional `std` model-file loading (`from_path` / `load`).

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`