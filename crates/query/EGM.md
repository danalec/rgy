# crates/query

## Overview

`rgy-query` — the plan executor. Package `rgy-query`, edition 2024, lib
target `rgy_query`. Its manifest declares `default = []` and one dependency:
`rgy-core`, with `default-features = false`.

The executor takes a plan and a set of **injected** retrievers and produces a
ranked result set. Everything it touches is a `&[u8]` region or a `&dyn`
trait object: there is no path, no clock, no filesystem and no allocation the
caller cannot bound. That is what makes it linkable into the embedded case,
and what makes an execution reproducible — the same plan over the same
segments yields the same bytes.

The crate depends on **nothing but the core**, so the query graph never
reaches a platform crate by feature unification.

## Subdirectories & Boundaries

- [src](./src/EGM.md) — the two library modules, both `#![no_std]` + `alloc`.

## Interface

- `[Cargo.toml:package.name]` — `rgy-query`.
- `[src/exec.rs:execute]`, `[src/exec.rs:Retrievers]`, `[src/exec.rs:ExecContext]`
  — running a plan (from `src`).
- `[src/exec.rs:ExactRetriever]`, `[src/exec.rs:LexicalRetriever]`,
  `[src/exec.rs:DenseRetriever]`, `[src/exec.rs:SegmentSource]` — the
  injected interfaces (from `src`).
- `[src/exec.rs:Arm]` — which arm a candidate came from (from `src`).
- `[src/result.rs:Hit]`, `[src/result.rs:ResultSet]`, `[src/result.rs:SignalScores]`,
  `[src/result.rs:QueryError]` — what a query returns (from `src`).

## Invariants

- `[src/lib.rs:no_std]` — `#![no_std]` + `extern crate alloc`; the crate
  depends on `rgy-core` only (from `src`).
- `[src/exec.rs:execute]` — the order is fixed: exact, lexical, dense, RRF,
  rerank, group. The coverage gate is before the dense arm and the grouping
  is last (from `src`).
- `[src/exec.rs:execute]` — the coverage gate refuses a stale semantic index
  outright: a stale neighbour is never contributed to a fresh query (from `src`).
- `[src/exec.rs:Arm]` — the arm is NAMED, not inferred from its weight. The
  lexical and the exact arms can carry the same weight, and a score filed
  under the wrong signal is an explanation that lies (from `src`).
- `[src/exec.rs:execute]` — the fusion is measured against the lexical arm
  alone, and on the real corpus (SciFact, release build) it wins on
  QUALITY: d-nDCG@10 **+0.314** on the keyword set and **+0.194** on the
  paraphrase set against BM25 alone, with non-overlapping 95% CIs. The
  rule still killed the hybrid, on the CLI's cold start: the command line
  loads the model on every invocation, so the hybrid's cold p95 is 478 ms
  against the baseline's 331 ms, and the rule's regression clause wants
  +20%. The WARM path — the resident daemon, which holds the model — is
  not the path the harness drives (from `src`).
- `[src/result.rs:SignalScores]` — every score is Q16.16, so two hosts
  produce the same bytes and no float formatting can differ (from `src`).
- `[src/exec.rs:execute]` — a missing retriever is refused rather than
  answered as an empty result (from `src`).

## Side Effects

- None. The crate reads no file, opens no socket and starts no thread; the
  retrievers it calls are the caller's.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
