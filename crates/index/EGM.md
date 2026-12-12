# crates/index

## Overview

`rgy-index` — the ingestion coordinator. Package `rgy-index`, edition 2024,
lib target `rgy_index`. Its manifest declares `default = ["std"]` and two
dependencies: `rgy-core` and `rgy-store`, both with `default-features =
false`.

This crate is the join between three things that must not know about each
other: the **change source** that says a file moved, the **store** that makes
the result durable, and the **core** that decides what the file's text is and
how it is chunked.

Everything the coordinator needs from the outside is **injected**: the
filesystem, the extractor and the hasher are trait objects, and the change
source is a transient collaborator passed to `poll` rather than a member. The
crate therefore has no platform dependency of its own, and its tests run
against an in-memory filesystem.

## Subdirectories & Boundaries

- [src](./src/EGM.md) — the two library modules.
- [tests](./tests/pipeline.rs) — the pipeline's decisions, over an in-memory
  machine. A test-only directory owes no contract.

## Interface

- `[Cargo.toml:package.name]` — `rgy-index`.
- `[src/coordinator.rs:Coordinator]` — the coordinator: poll, enqueue, step,
  drain (from `src`).
- `[src/coordinator.rs:DecisionKey]`, `[src/coordinator.rs:IndexedFile]` — what
  the coordinator knows about one indexed file (from `src`).
- `[src/coordinator.rs:IndexError]` — why a pass failed (from `src`).
- `[src/report.rs:SyncReport]` — what one pass accomplished (from `src`).

## Invariants

- `[src/coordinator.rs:Coordinator::compare]` — a file is re-extracted only
  when the decision key changes: its content hash, its metadata signature,
  its extractor version OR its rules hash. Comparing only the content hash
  is the mistake the key exists to prevent (from `src`).
- `[src/coordinator.rs:Coordinator::extract]` — the extracted text is
  **copied** into a buffer the coordinator owns, because the extractor's
  spans borrow from the bytes it was given and a sink cannot hold them past
  the call (from `src`).
- `[src/coordinator.rs:Coordinator::step]` — the work is stat, hash, extract:
  the cheap check comes first, so an unchanged file is never read (from `src`).
- `[src/coordinator.rs:Coordinator::poll]` — the change source is a
  transient collaborator, not a member, so the caller keeps the handle it
  needs (from `src`).
- `[src/coordinator.rs:Coordinator::semantic_ready]` — the semantic arm is
  ready only at full coverage: a partially embedded index may not answer
  (from `src`).

## Side Effects

- Reads files, through the injected `FileSystem`. The crate writes nothing
  itself: the store owns every write.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
