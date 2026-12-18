# crates/store

## Overview

`rgy-store` — the on-disk store. Package `rgy-store`, edition 2024, lib
target `rgy_store`. Its manifest declares `default = ["std"]` and one
dependency: `rgy-core`, with `default-features = false`.

This crate owns every **write** the index makes: the immutable `.rgyseg`
segments, the write-ahead log, the generation manifests, and the atomic
publication of a generation. The format definitions themselves live in
`rgy-core`, so a reader can be built without a filesystem.

The commit protocol is the design's §6.5, and it is the part of the system
that has to be right when the power goes out: the segments are written and
flushed first, then the manifest, then the generation pointer. A crash
before the pointer leaves the previous generation live; a crash during it
leaves one of the two checksummed pointer slots valid.

## Subdirectories & Boundaries

- [src](./src/EGM.md) — the four library modules: the format-free codec
  halves are `no_std` + `alloc`, and the writer is `std`.

## Interface

- `[Cargo.toml:package.name]` — `rgy-store`.
- `[src/store.rs:Store]` — the store: open, write a segment, publish a
  generation, collect the old ones (from `src`).
- `[src/store.rs:Layout]` — where the files live (from `src`).
- `[src/manifest.rs:GenerationPointer]` — the two-slot pointer to the
  current generation (from `src`).
- `[src/manifest.rs:Manifest]` — one generation's manifest: its head and its
  segments (from `src`).
- `[src/segment.rs:SegmentBuilder]` — a segment under construction (from `src`).
- `[src/segment.rs:SegmentInfo]` — a segment that has been read back (from `src`).
- `[src/wal.rs:WalReader]`, `[src/wal.rs:encode_record]`, `[src/wal.rs:WalKind]`
  — the write-ahead log (from `src`).

## Invariants

- `[src/store.rs:Store::publish]` — the manifest is written **before** the
  pointer, and the pointer is what makes a generation live. Everything it
  names is durable when the pointer appears (from `src`).
- `[src/store.rs:write_atomic]` — a file is written to a temporary name,
  flushed, and then renamed. A crash leaves a temporary file nobody points
  at, never a truncated target (from `src`).
- `[src/manifest.rs:GenerationPointer]` — the pointer has **two** slots, each
  with its own checksum, and the reader takes the higher valid generation.
  A rename is not atomic on every filesystem, and the pointer is what has to
  survive a power cut (from `src`).
- `[src/wal.rs:WalReader::next_record]` — a record whose length or checksum
  does not hold stops the reader. That is the torn tail, and everything
  after it is unreachable (from `src`).
- `[src/segment.rs:SegmentBuilder]` — a segment holds fixed-size records, so
  a record's offset is `header + index * record_size` and a reader never has
  to trust a stored offset (from `src`).
- `[src/store.rs:Store::collect]` — the current generation and the two
  before it are kept: a reader that opened an older generation must still
  find it (from `src`).

## Side Effects

- Writes files: the segments, the manifests and the generation pointer, under
  the store's root directory. Every write goes through `write_atomic`, which
  flushes the file and the directory entry.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
