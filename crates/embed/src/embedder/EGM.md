# crates/embed/src/embedder

## Overview

The embedders, and the two pieces of logic that must be right without a
model.

`null` is the default build: an embedder that answers `Unsupported` and
writes nothing. It is not a stub to be filled in later — it is the honest
answer of a build with no model installed, and the answer every caller has
to handle.

`local` is the real one, behind the `onnx` feature: it counts the tokens,
plans the batches, asks the host's runtime to embed them, normalizes what
comes back and puts every row where the caller expects it.

`batch` is the planner: a pure function over token lengths. `norm` is the
L2 normalization: the design's snippet, with the accumulation order fixed.

## Interface

- `[null.rs:NullEmbedder]` — the embedder that says there is none.
- `[hashing.rs:HashingEmbedder]` — the built-in embedder: no download, no
  licence, no model file. `new` takes the dimension, `standard` takes the
  default.
- `[hashing.rs:HASHING_MODEL_ID]`, `[hashing.rs:HASHING_DIM]` — the model's
  name and the default dimension.
- `[local.rs:LocalEmbedder]` — the embedder over a local model;
  `new` / `with_prefixes` / `with_limits` configure batching and default 256-entry
  LRU query caching; `with_compaction`, `with_matryoshka_dim`, and
  `with_query_cache_cap` customize compression and caching, driving single-pass
  `tokenize_batch` + `embed_tokenized` when supported by the backend.
- `[batch.rs:plan_batches]` — the planner: token lengths in, batches out.
- `[batch.rs:Batch]` — one batch: the indices of its inputs and the length
  every row is padded to.
- `[batch.rs:DEFAULT_BATCH_TOKENS]`, `[batch.rs:DEFAULT_BATCH_SIZE]` — 8192
  padded tokens and 64 rows.
- `[norm.rs:l2_normalize_in_place]` — the normalization, and the refusal of
  a zero vector.

## Invariants

- `[hashing.rs:HashingEmbedder::embed_batch]` — the terms are folded
  exactly the way the lexical index folds them: the two arms must see the
  same words, or a document the lexical arm found would be invisible to
  the dense one.
- `[hashing.rs:HashingEmbedder::embed_batch]` — the sign comes from a
  DIFFERENT bit of the hash than the dimension does, so the dimension and
  the sign are independent. The sign is what makes a dimension's value a
  signed sum rather than a count, and a count would make a text that hit
  a crowded dimension look close to a text that hit it a lot.
- `[hashing.rs:HashingEmbedder::embed_batch]` — the rows come back in the
  INPUT order, not the planner's length order: a caller that indexed its
  output by the planner's order would attach every vector to the wrong
  text.
- `[hashing.rs:HashingEmbedder]` — the dimension is a power of two, so the
  modulo is a mask and the hashing is uniform.
- `[null.rs:NullEmbedder::embed_batch]` — the call is refused with
  `Unsupported` and the caller's buffer is left exactly as it was.
- `[batch.rs:plan_batches]` — every input is planned exactly once; a batch
  holds at most `batch_size` rows; the padded size of a batch is at most
  `batch_tokens`; the rows inside a batch are ordered by length, ties
  keeping the input order.
- `[batch.rs:plan_batches]` — the batches are as full as the rules allow: a
  batch is closed only when the next input would break one of them.
- `[batch.rs:Batch::within_budget]` — an input longer than the whole
  budget cannot fit any budget; it gets a batch of its own and the batch
  says so.
- `[norm.rs:l2_normalize_in_place]` — the sum of squares is accumulated in
  `f64` in a fixed sequential order, a sum at or below the floor is refused
  and the vector is left untouched, and the scale is `1/sqrt`.
- `[local.rs:LocalEmbedder::embed_batch]` — the output is written in the
  caller's input order; the planner's length order never leaks into it.
- `[local.rs:LocalEmbedder::embed_batch]` — a buffer that is too small is
  refused before anything is written.
- `[local.rs:LocalEmbedder::embed_batch]` — the vectors are normalized
  whatever the runtime returned, and a zero vector is written as zeros so
  the caller drops and counts it.

## Side Effects

- None. The planner is a pure function; the embedder writes into the
  caller's buffer and calls the host's runtime, which is the host's
  business.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
