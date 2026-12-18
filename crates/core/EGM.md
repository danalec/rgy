# crates/core

## Overview

`rgy-core` — the portable, `no_std` heart of the retrieval platform. Package
`rgy-core`, edition 2024, lib target `rgy_core`. Its manifest declares **zero
dependencies** and `default = []`; the reserved `std = []` feature adds only a
`std::error::Error` impl for `CoreError` and no algorithm uses it.

The crate owns every algorithm and byte layout that does not need a machine:
versioned index format definitions, canonical varint/delta codecs, CRC32,
tokenization and normalization, FNV-1a hashing, fixed-point BM25, reciprocal
rank fusion, the deterministic query classifier and planner, coverage and
diagnostic types, the config schema, and the pure platform traits. It has no
`std::fs`, no `std::net`, no threads, no async, no OS handles, no GPU runtime,
and no dependency on any platform crate.

It **extends** the current implemented design rather than replacing it: the
`FSIDX015` name blob, `RGXTVP01`/`RGXTVM01` pack store and `RGXIDX\0` token
index are named as constants and the blob header is validated by
`format::validate_name_blob`. No database, no second protocol, no second
allocator.

## Subdirectories & Boundaries

- [src](./src/EGM.md) — the thirteen library modules, all `#![no_std]` + `alloc`.

## Interface

- `[Cargo.toml:package.name]` — `rgy-core`.
- `[src/lib.rs:CoreError]`, `[src/lib.rs:Result]` — the code-bearing error type.
- `[src/arena.rs:Scratch]`, `[src/arena.rs:InlineVec]`, `[src/arena.rs:InlineBytes]`,
  `[src/arena.rs:Slab]` — the allocation layer (from `src`).
- `[src/chunk.rs:chunk]`, `[src/chunk.rs:Block]`, `[src/chunk.rs:Chunk]`,
  `[src/chunk.rs:Sections]`, `[src/chunk.rs:markdown_blocks]`,
  `[src/chunk.rs:text_blocks]`, `[src/chunk.rs:code_blocks]` — content-aware
  chunking with provenance (from `src`).
- `[src/format.rs:validate_name_blob]`, `[src/format.rs:name_header_field]` —
  recognition of the existing `FSIDX015` blob (from `src`).
- `[src/format.rs:SegmentHeader]`, `[src/format.rs:ManifestHead]`,
  `[src/format.rs:SegmentRef]` — the additive 64-byte segment/manifest layouts,
  with `encode`/`decode` and CRC32 checks (from `src`).
- `[src/varint.rs:put_uvarint]`, `[src/varint.rs:get_uvarint]`,
  `[src/varint.rs:delta_encode]` — canonical LEB128 (from `src`).
- `[src/token.rs:tokenize]`, `[src/token.rs:identifiers]`,
  `[src/token.rs:fold_into]` — byte spans, not allocated tokens (from `src`).
- `[src/bm25.rs:idf_q16]`, `[src/bm25.rs:score_q16]` — Q16.16 BM25 with a
  fixed-point `ln_q16` (from `src`).
- `[src/rrf.rs:fuse]`, `[src/rrf.rs:fuse_weighted]` — deterministic RRF over a
  `BTreeMap` (from `src`).
- `[src/query.rs:classify]`, `[src/query.rs:plan]` — the pure planner (from `src`).
- `[src/traits.rs:FileSystem]`, `[src/traits.rs:Extractor]`,
  `[src/traits.rs:Embedder]`, `[src/traits.rs:AnnIndex]` — the platform seam
  (from `src`).
- `[src/ast.rs:QueryAst]`, `[src/ast.rs:AstNode]`, `[src/ast.rs:FieldId]` —
  the parsed query, as an index arena (from `src`).
- `[src/config.rs:EncodedConfig]`, `[src/config.rs:decode_config]` — the
  configuration as bytes (from `src`).
- `[src/ingest.rs:Queue]`, `[src/ingest.rs:DecisionKey]`,
  `[src/ingest.rs:IngestState]`, `[src/ingest.rs:WorkKind]` — the ingestion
  state machine and the pending-work queue (from `src`).

## Invariants

- `[src/lib.rs:no_std]` — `#![no_std]` + `extern crate alloc`; no `std` in an
  algorithm (from `src`).
- `[Cargo.toml:features]` — `default = []`; the bare-metal gate builds with
  `--no-default-features` (from the manifest).
- `[src/format.rs:FORMAT_MAJOR]` — a different major version is refused with
  its version named; an additive minor still reads (from `src`).
- `[src/query.rs:plan]` — same query + same `IndexState` + same flag ⇒
  byte-identical `Plan`; a downgrade is monotone in coverage (from `src`).
- `[src/query.rs:IndexState::semantic_ready]` and
  `[src/traits.rs:CoreConfig::semantic_allowed]` agree on the hard freshness
  rule: no semantic arm below 95% coverage or with pending chunks (from `src`).
- `[src/traits.rs:FileSystem]` — `read_at` writes into a caller-owned buffer;
  no method returns a borrowed slice (from `src`).
- `[src/hash.rs:fnv1a_64]` — the same FNV-1a `rgy-name-core::persist` uses to
  name `<digest>.idx` (from `src`).
- `[src/ast.rs:QueryAst]` — the node arena is on the HEAP. A fixed-capacity
  slab of this node type would be tens of megabytes on the stack, because
  the node carries its text inline (from `src`).
- `[src/ast.rs:QueryAst::walk]` — the walk is iterative, so a deep AST cannot
  overflow the stack (from `src`).
- `[src/config.rs:EncodedConfig]` — the configuration is encoded field by
  field, little-endian, and checksummed; it is never transmuted and never
  `#[repr(C)]` (from `src`).
- `[src/ingest.rs:DecisionKey]` — a file is re-extracted when its content
  hash, its metadata signature, its extractor version OR its rules hash
  changes. Comparing only the content hash is the mistake the type exists
  to prevent (from `src`).
- `[src/ingest.rs:IngestState]` — `LexCommitted` precedes `EmbedQueued`: a
  chunk's vector may only be requested after its lexical record is durable
  (from `src`).
- `[src/ingest.rs:Queue]` — the lexical lane is never blocked by the
  embedding lane, and a long run of embedding work yields (from `src`).
- `exclude = ["**/EGM.md"]` in `[Cargo.toml]` — contracts are not published
  (`tests/egm_packaging.rs`).

## Side Effects

- None. Every module is pure over bytes the caller owns. `Vec`/`BTreeMap`
  growth is `alloc`, not I/O; the platform crates own all filesystem, clock,
  inference and accelerator effects.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
