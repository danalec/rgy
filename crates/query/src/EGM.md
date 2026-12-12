# crates/query/src

## Overview

The three library modules of `rgy-query`. The crate root declares
`#![no_std]` and `extern crate alloc`.

No module opens a file, reads a clock, spawns a thread, or names an OS type.
Every public function is pure over injected trait objects and byte regions.

## Interface

- `[exec.rs:execute]` — run a plan and return the ranked hits. The query
  travels with it: the reranker judges a pair, and a pair needs both
  halves.
- `[exec.rs:SegmentSource::text_span_of]` — where a chunk's TEXT lives, as
  an offset and a length. The reranker needs the passage's own words, not
  its file's byte range.
- `[exec.rs:Retrievers]` — the injected retrievers: exact, lexical, dense,
  reranker, and the segment source.
- `[exec.rs:ExecContext]` — what the executor knows about the index: the
  coverage, the plan's digest, ordered language preferences (`with_lang_order`),
  calibrated Relative Score Fusion (`with_relative_fusion`), and `< 1 ms`
  multilingual Stage-2 LTR scoring (`with_ltr_rerank`, `with_query_lang`).
- `[exec.rs:SegmentSource::lang_of]`, `[exec.rs:SegmentSource::lang_conf_of]`,
  `[exec.rs:SegmentSource::lang_flags_of]` — detected language, confidence, and
  mixed/code flags of a chunk.
- `[exec.rs:ExactRetriever]`, `[exec.rs:LexicalRetriever]`,
  `[exec.rs:DenseRetriever]`, `[exec.rs:SegmentSource]` — the injected
  interfaces.
- `[exec.rs:Scored]` — one candidate from an arm: an id and a score.
- `[exec.rs:Arm]` — which arm a candidate came from.
- `[result.rs:Hit]` — one result: the chunk, its provenance, its final
  score and its per-signal breakdown.
- `[result.rs:SignalScores]` — the per-signal scores, all Q16.16 (including
  `lang_boost_q16`).
- `[result.rs:Hit]` — carries the chunk's detected `LangId` alongside scores.
- `[result.rs:ResultSet]` — everything one query produced.
- `[result.rs:QueryError]` — why a query could not be answered.
- `[segments.rs:SegmentLexical]` — the lexical arm, over one lexical
  segment.
- `[segments.rs:query_terms]`, `[segments.rs:query_terms_for_lang]` — folded
  query terms and optional PT-BR/EN stemmed + bilingual technical expansion.
- `[segments.rs:field_weights]` — the configuration's field weights.

## Invariants

- `[exec.rs:execute]` — the arms run in a fixed order: exact, lexical,
  dense, then the fusion, then the rerank, then the grouping. The coverage
  gate sits before the dense arm, and the per-file cap applies to the
  **final** order rather than to an intermediate one.
- `[exec.rs:execute]` — a stale semantic index is refused, not downgraded at
  query time: the plan already downgraded when it could, and this catches
  the case where the index went stale between the plan and the query.
- `[exec.rs:Arm]` — the arm is named, not inferred from its weight: the
  lexical and the exact arms can carry the same weight, and a score filed
  under the wrong signal is an explanation that lies.
- `[exec.rs:cap_per_file]` — the cap is applied to the final order, so one
  file with forty matching chunks cannot crowd out the others.
- `[result.rs:SignalScores]` — every score is Q16.16, so two hosts produce
  the same bytes and no float formatting can differ between them.
- `[result.rs:Hit::stale]` — a hit whose semantic contribution was stale is
  still returned: the lexical arm that found it is fresh.
- `[segments.rs:query_terms]` — the query's terms are folded exactly the way
  the indexer folded the documents. Two implementations of "the terms of a
  text" would be two vocabularies, and a query that misses because the two
  folded differently is a bug nobody can see.
- `[segments.rs:SegmentLexical::search]` — a posting names a document by its
  SLOT, and the slot is resolved to the chunk here, so the caller never has
  to know the difference.

## Side Effects

- None. The crate reads no file, opens no socket and starts no thread.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
