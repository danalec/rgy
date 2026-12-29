# crates/store/src

## Overview

The four library modules of `rgy-store`. The crate root is
`#![cfg_attr(not(feature = "std"), no_std)]`: the codec halves — the log, the
manifest and the segment builder — are `no_std` + `alloc` and can be tested
without a filesystem, and the writer (`store.rs`) is `std`, because it is the
crate that touches the machine.

## Interface

- `[wal.rs:WAL_MAGIC]`, `[wal.rs:WAL_HEADER_LEN]` — the log's framing.
- `[wal.rs:WalKind]` — what a log record says.
- `[wal.rs:WalRecord]` — one record.
- `[wal.rs:WalReader]` — a reader that stops at a torn record.
- `[wal.rs:encode_record]`, `[wal.rs:encode_log]` — the writers.
- `[manifest.rs:GENERATION_SLOT_MAGIC]`, `[manifest.rs:GENERATION_SLOT_LEN]`,
  `[manifest.rs:GENERATION_FILE_LEN]` — the pointer's framing.
- `[manifest.rs:GenerationPointer]` — the two-slot pointer.
- `[manifest.rs:Manifest]` — a generation's head and its segments.
- `[segment.rs:SegmentBuilder]`, `[segment.rs:SegmentBuilder::from_vec]`,
  `[segment.rs:SegmentBuilder::payload_bytes]` — a segment under construction,
  including zero-copy adoption and inspection of an already-built `Vec<u8>`.
- `[segment.rs:seal_segment]`, `[segment.rs:SegmentInfo::parse_with]`,
  `[segment.rs:segment_aad]`, `[segment.rs:segment_nonce]`,
  `[segment.rs:FLAG_ENCRYPTED]` — the sealing, at rest.
- `[bundle.rs:export_documents]`, `[bundle.rs:import_documents]` — the
  exchange: what a peer sends and what the receiver makes of it.
- `[segment.rs:SegmentInfo]` — a segment that has been read back.
- `[segment.rs:record_len]` — the record size of a segment kind.
- `[store.rs:Store]`, `[store.rs:Store::write_segment_owned]` — the store:
  open, write (including zero-copy owned builder payloads), publish, collect.
- `[store.rs:Layout]` — where the files live.
- `[store.rs:write_atomic]` — the atomic write every file goes through.

## Invariants

- `[bundle.rs:export_documents]` — the peer sends DOCUMENTS, not segments.
  The peer's lexical segment is a MERGE and the peer's ANN segment is a
  GRAPH over the peer's vectors, and merging a merge is not a thing: the
  postings would have to be re-based and the neighbours rebuilt. So the
  text comes over and the receiver indexes it ITSELF, and the receiver's
  index stays internally consistent.
- `[bundle.rs:export_documents]` — the peer's file ids are mapped through
  the peer's NAMESPACE, so a peer's file can never be the receiver's file.
  The mapping is a bijection, so nothing is lost.
- `[bundle.rs:export_documents]` — the path carries the peer, because the
  reader must be able to see that a result comes from another machine.

- `[wal.rs:WalReader::next_record]` — the checksum covers the kind byte and
  the payload: the two things the record **says**, as opposed to the
  framing. A record that does not hold stops the reader.
- `[manifest.rs:GenerationPointer::encode]` — the slot that is NOT current
  holds the previous generation, so a torn write of the current slot leaves
  the previous one readable.
- `[manifest.rs:GenerationPointer::decode]` — the highest **valid** slot
  wins; a file with no valid slot is not an index, and the reader must
  start over rather than guess.
- `[manifest.rs:Manifest::decode]` — the segment count comes from the
  head, and a table shorter than the count is refused.
- `[segment.rs:SegmentBuilder::push_record]` — the record's size is checked
  against the kind's, so a record store's offsets are arithmetic rather than
  something a reader has to trust.
- `[store.rs:Store::publish]` — the manifest is written and flushed first;
  the pointer is written second, and only then is the generation live.
- `[store.rs:write_atomic]` — the bytes go to a temporary name, they are
  flushed to the disk, and the name is then replaced. The directory entry
  is flushed too, or the rename itself can be lost by a power cut.
- `[store.rs:Store::collect]` — the current generation and the two before it
  are kept.

- `[store.rs:Layout::pointer]` — the generation pointer file is named by the protocol (`rgy_proto::endpoint::STORE_POINTER_FILE`), because `rgy-autostart` asks whether the store was built by looking for it.
## Side Effects

- `store.rs` writes files under the store's root directory. The other three
  modules are pure over bytes.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
