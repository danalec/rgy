# crates/embed/src/onnx

## Overview

The seam to the runtime (`onnx.rs`) and the runtime itself (`tract.rs`).

The design's §11 names `ort` / C-ABI. The ONNX Runtime crate was the first
choice and is not usable here: its published stable line is **yanked** on
crates.io, so a fresh resolution fails and only a lockfile that already
names it would build. That is not a dependency a product can take.

So the runtime is **tract** — the ONNX engine written in Rust, with no C
library to find and nothing to download at build time. The build stays
hermetic, which is what the design's offline verification (`cargo build
--offline`, and a network-less VM) needs.

The internal crates are used directly, which `tract`'s own README advises
against. The advice is about the STABILITY of the surface, and the version
is pinned in the lockfile: the surface used here is small — load, set the
input facts, optimise, run — and a version bump that changed it would
break the build, which is what the CI is for.

## Interface

- `[tract.rs:TractBackend]` — a local ONNX embedding model.
- `[tract.rs:TractBackend::load]`, `[tract.rs:TractBackend::load_with_spec]` —
  the model and its tokenizer/vocabulary, loaded once and optimised once,
  supporting both 2-tensor and 3-tensor ONNX inputs, model-specific `pad_id`
  and `PoolingKind::Mean`/`Cls`.
- `[tract.rs:TractBackend::embed]`, `[tract.rs:TractBackend::tokenize_batch]`,
  `[tract.rs:TractBackend::embed_tokenized]`,
  `[tract.rs:TractBackend::embed_late_chunks]`,
  `[tract.rs:TractBackend::embed_token_vectors]` — single-pass tokenization
  with zero-copy slice pooling, contextualized Late Chunking, and per-token
  hidden state extraction.
- `[tract.rs:TractCrossEncoder]` — a local ONNX cross-encoder: it reads a
  (query, passage) PAIR and says how well the passage answers.
- `[tract.rs:TractCrossEncoder::load]`, `[tract.rs:TractCrossEncoder::load_with_spec]`
  — the model and its tokenizer/vocabulary.
- `[tract.rs:TractCrossEncoder::score]` — the pairs in, the logits out.

## Invariants

- `[tract.rs:TractBackend::load]` — the model's axes are LEFT DYNAMIC: the
  batch is the load's business and the length is the text's, and a fact
  that pinned them would make the plan refuse every batch but one.
- `[tract.rs:TractBackend::embed]` — the POOLING is the mean over the
  real tokens, and the padded ones carry the mask's zero and are not in
  the sum. The sentence-transformers models pool by the mean and the
  model file does not do it.
- `[tract.rs:TractBackend::embed]` — the vectors are NOT normalized here:
  the L2 normalization is the crate's business, and the backend hands over
  what the model said.
- `[tract.rs:TractBackend::score]` — the EMBEDDER is not a cross-encoder:
  the answer is `ModelUnavailable` and not a score.
- `[tract.rs:TractCrossEncoder::embed]` — the cross-encoder does not
  embed: it scores. The answer is `ModelUnavailable`.
- `[tract.rs:TractCrossEncoder::score]` — the pairs are encoded the way
  BERT encodes a pair, with the token types telling the model which half
  is the question, and the scores are LOGITS: the model's belief that the
  passage answers, not a probability.
## Side Effects

- None. The model file is read at load time and the plan is built once;
  after that the backend is a pure function of the texts.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`