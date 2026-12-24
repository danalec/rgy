# crates/embed

## Overview

`rgy-embed` — the local embedding and reranking adapter. Package
`rgy-embed`, edition 2024, lib target `rgy_embed`. Its manifest declares one
dependency, `rgy-core`, by path, and no external crate at all: the library
tree links nothing from a registry, and the vendored upstream trees are
upstream's — a new crate depending on them would be a fork nobody asked
for.

The rule the crate exists to enforce: **the default build carries no model
and makes no network call.** A model is an artifact the user explicitly
installs (`rgy model install <id>`), with a pinned SHA-256 verified *before*
it is loaded, and there is no auto-update. So the default build ships a
null embedder that answers `Unsupported` and a null reranker that declines:
a crate that says "there is no model installed" instead of one that
pretends to work. There is no HTTP client in this crate and there will not
be one — the downloader lives in the CLI, where the network policy lives.

What the crate owns, then, is the part of the embedding path that has to be
right whatever runtime the host installs: the model identity (a hash of the
card), the digest that gates an install, the batch planner, the L2
normalization, the rerank budget and the tier rule. What the host owns is
the model file, the ONNX Runtime, the tokenizer and the threads; the seam
between the two is one trait and four `#[repr(C)]` layouts.

`std` is on by default: this crate owns the model runtime. The `std`-off
build still compiles — it is the bare-metal floor, where there is no model
and therefore no vector to normalize.

## Subdirectories & Boundaries

- [src](./src/EGM.md) — the library modules: the model card and the install
  gate, the digest, the tokenizer's contract, the embedders, the rerankers,
  the ONNX seam and the compute-backend selection.

## Interface

- `[Cargo.toml:package.name]` — `rgy-embed`.
- `[Cargo.toml:features]` — `default = ["std"]`; `onnx` adds the runtime
  seam and implies `std`; `gpu` adds the compute-backend selection and
  implies `std` and `onnx`. Neither is ever required.
- `[src/lib.rs:model]` — the model card, the install consent, the install
  errors and the model store.
- `[src/lib.rs:sha256]` — the digest the install gate verifies against.
- `[src/lib.rs:tokenizer]` — the tokenizer's version, the determinism key
  and the truncation policy.
- `[src/lib.rs:embedder]` — the null embedder, the local embedder, the
  batch planner and the L2 normalization.
- `[src/lib.rs:rerank]` — the null reranker, the cross-encoder, the budget
  and the tier rule.
- `[src/lib.rs:onnx]` — the C-ABI layouts and the backend trait (behind
  `onnx`).
- `[src/lib.rs:compute]` — the compute-backend selection (behind `gpu`).

## Invariants

- `[src/model.rs:Card::is_complete]` — a card with no digest, no licence, no
  dimension or no size is refused: an unverifiable model is exactly what the
  privacy section forbids.
- `[src/model.rs:Card::verify]` — the bytes must hash to the pinned digest;
  nothing else counts as the model.
- `[src/model.rs:Card::model_id]` — the id is a hash of the card's identity,
  so two different models never share an id and vectors of two models are
  never scored together.
- `[src/model.rs:ModelStore::install]` — an install needs a consent that
  covers this card *and* bytes that hash to the pinned digest; there is no
  path that installs without both.
- `[src/model.rs:ModelStore]` — the store never downloads: it takes the
  bytes the caller already has and verifies them.
- `[src/embedder/norm.rs:l2_normalize_in_place]` — the sum of squares is
  accumulated in `f64` in a fixed sequential order, a zero vector is
  refused, and the vector is scaled by `1/sqrt`.
- `[src/embedder/batch.rs:plan_batches]` — every input is planned exactly
  once, a batch holds at most `batch_size` rows, the padded size of a batch
  is at most `batch_tokens`, and the rows are padded to the **batch**
  maximum rather than the global one.
- `[src/embedder/local.rs:LocalEmbedder::embed_batch]` — the rows come
  back in the caller's input order, not in the planner's length order.
- `[src/rerank/budget.rs:plan_rerank_budget]` — the plan is the largest
  prefix that fits the budget and never exceeds it; a zero cost is taken
  and does not make the loop spin.
- `[src/rerank/tier.rs:select_tier]` — no flag is tier 1; the cross-encoder
  is behind `--rerank` until the evaluation clears it, and the ColBERT
  tier is behind `--precision`. **The evaluation has not cleared it.**
  Measured on the real corpus (SciFact, release build, the neural models
  installed inside the index), the cross-encoder tier measured d-nDCG@10
  **-0.017** on the keyword set and **-0.012** on the paraphrase set
  against the same hybrid without it: the tier costs latency and does not
  buy the quality it was for. It stays behind the flag, which is where the
  rule puts a component the evaluation did not keep.
- `[src/onnx.rs:OnnxBackend]` — the seam is a trait over byte slices: the
  crate performs no `unsafe` call and holds no library handle.
- `[src/lib.rs:no_std]` — `#![cfg_attr(not(feature = "std"), no_std)]`; the
  `std`-off build compiles, and a `std`-only function stands down with the
  feature.

## Side Effects

- None. The crate opens no file, starts no thread, reads no clock and
  touches no socket. The `alloc` growth of its vectors is the only resource
  use, and the host's runtime — which does all of the above — lives behind
  the seam.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
