# crates/index/src

## Overview

The two library modules of `rgy-index`. The crate root is
`#![cfg_attr(not(feature = "std"), no_std)]`.

No module opens a file by itself: the filesystem is an injected trait
object, and the tests use an in-memory one.

## Interface

- `[coordinator.rs:Coordinator]` — the coordinator.
- `[coordinator.rs:Coordinator::poll]` — read the change source and turn its
  events into work.
- `[coordinator.rs:Coordinator::enqueue]` — one change event into work.
- `[coordinator.rs:Coordinator::step]` — do one piece of work.
- `[coordinator.rs:Coordinator::drain]` — run until the queue is empty.
- `[coordinator.rs:Coordinator::coverage]`, `[coordinator.rs:coverage_permille]`,
  `[coordinator.rs:semantic_ready]` — the index state.
- `[coordinator.rs:Coordinator::deleted_files]` — the files that are GONE,
  by identity. The caller that publishes the index needs them: the merge
  keeps everything except the files this run re-indexed, and a file that
  was deleted is not one of them.
- `[coordinator.rs:IndexedFile]` — what is known about one indexed file.
- `[coordinator.rs:IndexError]` — why a pass failed.
- `[coordinator.rs:PreparedChunk]`, `[coordinator.rs:PreparedFile]`,
  `[coordinator.rs:PrepareOutcome]`, `[coordinator.rs:PrepareInput]`,
  `[coordinator.rs:PrepareSettings]`, `[coordinator.rs:VectorSink]`,
  `[coordinator.rs:prepare_file]`,
  `[coordinator.rs:Coordinator::commit_prepared]`,
  `[coordinator.rs:Coordinator::clear_shard]` —
  single-stat (`PrepareInput.pre_stat` or `fs.stat`)/single-read reusable-arena
  parallel preparation and sequential zero-copy vector-sink commit path;
  `Coordinator` caps `vector_cache` via `max_vector_cache`, reuses its 1 MiB
  chunker arena, deduplicates entity values in `entity_values`, and resets
  per-shard state via `clear_shard` after each bounded-RAM flush.
- `[report.rs:SyncReport]` — what one pass accomplished.

## Invariants

- `[coordinator.rs:Coordinator::adopt]` — a document from a peer is
  indexed by the LOCAL pipeline: the chunker runs here, the entities are
  extracted here and the vector is computed here. The peer's chunk
  boundaries are the peer's, and the local index is the local index.
- `[coordinator.rs:Coordinator::index_chunks]` — the per-chunk work is
  ONE function (backed by `embed_pending_chunks`), shared by disk extraction and
  peer `adopt`: it indexes both folded terms and `~<stem>` aliases while keeping
  BM25 `LexicalDoc.token_count` equal to real surface tokens, caches vectors by
  `text_hash`, applies `compact_mode`, splits oversized chunks via Parent-Child
  `embed_max_tokens`, and embeds each file in a single batch call.

- `[coordinator.rs:Coordinator::compare]` — the decision key is compared
  **before** any expensive work: an unchanged file is never read, never
  extracted and never chunked.
- `[coordinator.rs:Coordinator::extract]` — the text is copied out of the
  extractor as the spans arrive. The spans borrow from the extractor's
  input, so a sink cannot hold them past the call; the coordinator records
  their ranges in a buffer it owns and chunks that.
- `[coordinator.rs:Coordinator::step]` — the order is stat, hash, extract.
  The stat is the cheap check, and only a file that genuinely changed is
  read.
- `[coordinator.rs:Coordinator::enqueue]` — a delete removes the file's
  record **and names it as gone**: the index that is about to be published
  still holds the file's terms, its chunks, its entities and its vectors,
  and the merge keeps everything except the files this run re-indexed. So
  the deletion has to be named, or the published index answers with a
  file that no longer exists -- a reader who opens the result finds
  nothing there, and the tool said the file was there. Anything else
  enqueues a stat.
- `[coordinator.rs:Coordinator::semantic_ready]` — the semantic arm is ready
  only at full coverage.
- `[coordinator.rs:MAX_FILE_BYTES]` — the cap on a file the coordinator
  reads.
- `[coordinator.rs:prepare_file]` — preserves the stat -> hash -> extract
  decision order with a single `stat`, at most one capped read, and zero
  per-file 1 MiB heap allocation via caller-owned scratch arena reuse.

## Side Effects

- Reads files through the injected `FileSystem`, up to `MAX_FILE_BYTES`.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
