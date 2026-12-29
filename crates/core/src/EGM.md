# crates/core/src

## Overview

The eighteen library modules of `rgy-core`. The crate root declares
`#![no_std]`, `extern crate alloc`, and brings in `std` only for the test
macros (`#[cfg(test)] #[macro_use] extern crate std;`); the `std` feature is
gated off by default and adds only a `std::error::Error` impl.

No module opens a file, reads a clock, spawns a thread, or names an OS type.
Every public function is pure over `&[u8]`, `&mut [u8]`, or an `alloc` buffer
the caller owns.

## Interface

- `[lib.rs:CoreError]`, `[lib.rs:Result]` — `Copy` enums with a `Display`
  impl; no `Box<dyn Error>`.
- `[arena.rs:Scratch]`, `[arena.rs:InlineVec]`, `[arena.rs:InlineBytes]`,
  `[arena.rs:Slab]`, `[arena.rs:AllocError]` — the allocation layer: a bump
  arena over a caller-owned buffer, two fixed-capacity containers, and an
  index-based arena.
- `[chunk.rs:Block]`, `[chunk.rs:Chunk]`, `[chunk.rs:ChunkSet]`,
  `[chunk.rs:Sections]`, `[chunk.rs:ChunkContext]`, `[chunk.rs:ChunkerConfig]`,
  `[chunk.rs:ContentKind]`, `[chunk.rs:ChunkError]` — the chunking contract.
- `[time.rs:civil_from_days]`, `[time.rs:format_utc]` — the times, spelled
  for a reader. The index's timestamps are UNIX seconds, and a status that
  prints them raw makes the reader do the arithmetic; the conversion is
  exact (Hinnant's era arithmetic, no lookup table to get wrong).
- `[chunk.rs:chunk]` — the packer: blocks in, chunks and a text arena out.
- `[chunk.rs:write_prefix]` — the synthetic context prefix.
- `[chunk.rs:markdown_blocks]`, `[chunk.rs:text_blocks]`,
  `[chunk.rs:code_blocks]` — the producers for the formats whose structure is
  plain text.
- `[format.rs:NAME_BLOB_MAGIC]`, `[format.rs:validate_name_blob]`,
  `[format.rs:name_header_field]` — the coexistence link to the existing
  `FSIDX015` v2 name blob.
- `[format.rs:SEGMENT_MAGIC]`, `[format.rs:SegmentHeader]`,
  `[format.rs:SegmentRef]`, `[format.rs:segment_table]`,
  `[format.rs:ManifestHead]`, `[format.rs:crc32]` — the additive 64-byte
  header, 40-byte manifest rows, and `#![no_std]` slice-by-8 IEEE 802.3 CRC32.
- `[varint.rs:put_uvarint]`, `[varint.rs:get_uvarint]`,
  `[varint.rs:delta_encode]`, `[varint.rs:delta_decode]` — canonical LEB128
  with overlong/overflow rejection.
- `[hash.rs:fnv1a_64]`, `[hash.rs:FnvHasher]`, `[hash.rs:mix64]`,
  `[hash.rs:metadata_signature]` — deterministic hashes, no `RandomState`.
- `[token.rs:tokenize]`, `[token.rs:count_tokens]`, `[token.rs:identifiers]`,
  `[token.rs:fold_into]`, `[token.rs:fold_bytes]`, `[token.rs:is_stopword]`,
  `[token.rs:is_stopword_in]`, `[token.rs:is_any_stopword]`,
  `[token.rs:folded_terms]` — zero-copy spans, CJK/SEA character bigram
  tokenization, Unicode NFD/script folding, and multilingual stopword tables.
  `folded_terms` is THE normalisation the index and the query agree on.
- `[lang.rs:LangId]`, `[lang.rs:ScriptFamily]`, `[lang.rs:LangProfile]`,
  `[lang.rs:detect]`, `[lang.rs:detect_query]`, `[lang_id.rs:LangId]` —
  deterministic `no_std` script and trigram/stopword majority-language detector
  and corpus language distribution profile (126 natural languages with >= 10M
  native speakers across all major script families, keeping legacy IDs `2..=84`
  frozen and adding `85..=153`, with `LangId::Code` isolation for source code).
- `[ltr.rs:LtrModel]`, `[ltr.rs:LtrInput]`, `[ltr.rs:extract_features]`,
  `[ltr.rs:MULTILINGUAL_V1]`, `[ltr.rs:MULTILINGUAL_V1_ONNX_SHA256]`,
  `[ltr.rs:LtrFeedbackPair]`, `[ltr.rs:LtrCalibStats]`,
  `[ltr.rs:LtrModel::calibrate_ranknet]`, `[ltr.rs:LtrModel::encode_bytes]`,
  `[ltr.rs:LtrModel::decode_bytes]` — `< 1 ms` `#![no_std]` multilingual
  Stage-2 Learning-to-Rank scorer synchronized bit-for-bit with
  `assets/models/multilingual_ltr_v1.onnx`, plus on-device pairwise RankNet SGD
  calibration with L2 anchoring and CRC32-checked `RGLR` v1 binary persistence.
- `[cjk_vec.rs:CjkEncodingConfig]`, `[cjk_vec.rs:encode_vector_cjk_terms]`,
  `[cjk_vec.rs:encode_vector_cjk_text]`, `[cjk_vec.rs:decode_cjk_term]` —
  bijective CJK Unified Ideograph (`U+4E00..=U+9FFF`) dense-vector-to-BM25
  pseudo-token codec for inverted-index comparison benchmarks.
- `[compact.rs:CompactMode]`, `[compact.rs:CompactionStats]`,
  `[compact.rs:compact_for_embedding]`, `[compact.rs:compact_with_stats]` —
  `no_std` markdown boilerplate stripping and language-aware stopword pruning
  prior to fixed-window embedding.
- `[lexical.rs:LexicalBuilder]`, `[lexical.rs:LexicalSegment]`,
  `[lexical.rs:Posting]`, `[lexical.rs:LexicalDoc]`,
  `[lexical.rs:LexicalHit]`, `[lexical.rs:LexError]`,
  `[lexical.rs:term_hash]`, `[lexical.rs:merge_segments]` — the lexical
  segment: `BTreeMap`-backed sorted term dictionary builder, front-coded
  term dictionary, `u64` section offsets (`dict_off`, `postings_off`,
  `docs_off` split across header low/high 32-bit slots), postings, `BTreeMap`
  BM25 scoring, and incremental segment merge.
- `[format.rs:ChunkRecord128]`, `[format.rs:FileRecord]`,
  `[format.rs:FileState]`, `[format.rs:encode_file_records]`,
  `[format.rs:decode_file_records]`, `[format.rs:encode_file_states]`,
  `[format.rs:decode_file_states]` — the 128-byte chunk record (`u64`
  `text_offset` backwards-compatibly split across low bytes `68..72` and
  high bytes `84..88`), the file record, and the file state.
- `[calib.rs:calibrate]`, `[calib.rs:combine]`, `[calib.rs:rrf_term]`,
  `[calib.rs:fuse_relative_scores]` — the calibration: a raw score turned
  into a position in its arm's range, the arms added together, and deterministic
  Q16.16 Relative Score Fusion (`0.85 * convex + 0.15 * rrf_norm`).
- `[chunk.rs:ChunkerConfig::for_model]`, `[chunk.rs:split_for_embedding]` —
  model-aligned chunk sizing and Parent-Child sub-windowing so oversized chunks
  retain tail content for fixed-window embedders.
- `[stem.rs:stem_pt]`, `[stem.rs:stem_en]`, `[stem.rs:bilingual_expansions]`,
  `[stem.rs:lexical_terms_with_stems]`, `[stem.rs:expand_query_terms]` —
  deterministic PT-BR/ES/EN light stemming (`~<stem>`) and bidirectional
  PT-BR <-> EN technical synonym expansion for BM25 recall.
- `[crypto.rs:seal]`, `[crypto.rs:open]`, `[crypto.rs:nonce_for]`,
  `[crypto.rs:CryptoError]` — the at-rest codec: XChaCha20-Poly1305.
- `[kdf.rs:hmac_sha256]`, `[kdf.rs:pbkdf2_sha256]`, `[kdf.rs:DEFAULT_ITERATIONS]`
  — the passphrase route's derivation.
- `[bundle.rs:Bundle]`, `[bundle.rs:Bundle::to_bytes]`,
  `[bundle.rs:Bundle::from_bytes]`, `[bundle.rs:Entry]`,
  `[bundle.rs:encode_documents]`, `[bundle.rs:decode_documents]` — the
  exchange bundle.
- `[sha256.rs:sha256]`, `[sha256.rs:Sha256]` — the digest, in the core now.
- `[ast.rs:QueryAst]`, `[ast.rs:AstNode]`, `[ast.rs:FieldId]`,
  `[ast.rs:BoolOp]`, `[ast.rs:walk]`, `[ast.rs:QueryAst::compile_bitmask_tape]`
  — the parsed query, as an index arena, plus iterative lowering to a
  branchless bitmask register tape.
- `[bitmask_tape.rs:IteTermId]`, `[bitmask_tape.rs:IteNode]`,
  `[bitmask_tape.rs:IteDag]`, `[bitmask_tape.rs:BitmaskVal]`,
  `[bitmask_tape.rs:BitmaskOp]`, `[bitmask_tape.rs:BitmaskTape]`,
  `[bitmask_tape.rs:QueryAtom]`, `[bitmask_tape.rs:AstBitmaskTape]` —
  `#![no_std]` hash-consed `ite` DAG and free-negation `And`/`Xor`/`Mux`
  register-tape compiler (`fredkin::lower`) with dead-code elimination and
  zero-allocation 64-way (`u64`) and 512-way (`[u64; 8]`) evaluation.
- `[config.rs:EncodedConfig]`, `[config.rs:encode_config]`,
  `[config.rs:decode_config]`, `[config.rs:ConfigSchema]` — the
  configuration as bytes.
- `[ingest.rs:Queue]`, `[ingest.rs:WorkItem]`, `[ingest.rs:WorkKind]`,
  `[ingest.rs:Priority]`, `[ingest.rs:DecisionKey]`, `[ingest.rs:Decision]`,
  `[ingest.rs:IngestState]`, `[ingest.rs:backoff_ms]` — the ingestion state
  machine and the pending-work queue.
- `[bm25.rs:q16]`, `[bm25.rs:ln_q16]`, `[bm25.rs:idf_q16]`,
  `[bm25.rs:score_q16]`, `[bm25.rs:Bm25]` — fixed-point BM25.
- `[rrf.rs:fuse]`, `[rrf.rs:fuse_weighted]`, `[rrf.rs:top_n]` — RRF.
- `[query.rs:QueryClass]`, `[query.rs:Features]`, `[query.rs:IndexState]`,
  `[query.rs:Plan]`, `[query.rs:classify]`, `[query.rs:plan]`,
  `[query.rs:adaptive_hybrid_weights]` — the planner and dynamic intent/cross-lingual
  hybrid weight selector.
- `[traits.rs:PathRef]`, `[traits.rs:FileSystem]`, `[traits.rs:ChangeSource]`,
  `[traits.rs:Extractor]`, `[traits.rs:Embedder]`,
  `[traits.rs:Embedder::max_tokens]`, `[traits.rs:Reranker]`,
  `[traits.rs:AnnIndex]`, `[traits.rs:IndexWriter]`, `[traits.rs:Clock]`,
  `[traits.rs:Diagnostics]`, `[traits.rs:Coverage]`,
  `[traits.rs:CoreConfig]` — the platform seam and config schema.

## Invariants

- `[lib.rs:no_std]` — `#![no_std]` first; `std` only for test macros and the
  gated error impl.
- `[arena.rs:Scratch]` — the buffer is the ceiling: `take` fails when the
  region does not fit, and `reset` returns everything in O(1).
- `[arena.rs:Scratch::take]` — the region borrows the scratch, so two live
  regions at once is refused by the borrow checker and by the contract.
- `[arena.rs:Slab]` — a removed index is refused the second time, so a value
  is never dropped twice.
- `[arena.rs:InlineBytes]` — the bytes stay contiguous: the inline part moves
  into the spill once, and only once.
- `[chunk.rs:chunk]` — a chunk holds at most `max_tokens`; the overlap is
  applied before the budget is computed, so an overlap can never push a
  chunk over the maximum.
- `[chunk.rs:chunk]` — the overlap is cut at a **token** boundary and capped
  at `max_tokens - min_tokens`, so a chunk carrying one always has room for
  new content and the packer cannot spin.
- `[chunk.rs:Chunk::prefix_len]` — the synthetic prefix is stored with the
  text but excluded from the body length, so BM25 does not index it.
- `[chunk.rs:Block::section_id]` — a block names its heading path by index
  into a `Sections` table the caller owns; a borrowed path into a buffer
  that is still being written is not a borrow the compiler should accept.
- `[ast.rs:QueryAst]` — the node arena is on the HEAP. A fixed-capacity slab
  of this node type would be tens of megabytes on the stack, because the
  node carries its text inline; the fixed `Slab` is for a node set whose
  size is known in advance, such as the ANN graph's.
- `[ast.rs:QueryAst::walk]` — the walk is iterative, so a deep AST cannot
  overflow the stack.
- `[ast.rs:QueryAst::push]` — a full AST refuses the node rather than
  growing without bound: a guard that can be exceeded is not a guard.
- `[bitmask_tape.rs:AstBitmaskTape::from_query_ast]` — lowering is iterative
  (never recursive), merges structurally identical leaf atoms under the same
  inherited `FieldId` mask into a single input register, folds disjoint nested
  `Field` scopes and Boolean contradictions/tautologies at compile time, and
  eliminates dead intermediate registers before evaluation.
- `[lexical.rs:LexicalBuilder::push_doc]` — the builder ASSIGNS the
  document's id, and that id is the document's slot in the record array. A
  posting names a document by its slot, so letting the caller choose the id
  would let a posting point at a slot holding a different document, and the
  reader would score the wrong text.
- `[lexical.rs:LexicalSegment]` — the segment carries its own scoring
  parameters in its header, so a reader needs nothing but the bytes.
- `[lexical.rs:LexicalSegment::search]` — the scores are Q16.16, so two hosts
  produce the same bytes and no float formatting can differ between them.
- `[lexical.rs:field_weight]` — a posting's field weight is the STRONGEST
  field it was found in, not the sum: a common body term must not outvote a
  rare filename hit.
- `[lexical.rs:merge_segments]` — the merged segment is the segment a
  FRESH build over the merged documents would have produced, byte for
  byte: the old documents minus the superseded files' ones, plus the new
  ones. "The same documents" is not the same as "the same bytes" if the
  merge renumbers anything, so the property is stated in bytes and tested
  in bytes.
- `[lexical.rs:merge_segments]` — a document of a superseded file is
  DROPPED, not kept beside its replacement: the old chunk's terms are
  stale, and a stale term that still answers is a lie.
- `[format.rs:FileState]` — the state a run leaves for the next one. It is
  what makes the index INCREMENTAL: without it every run starts from
  nothing and re-reads every file.
- `[calib.rs:calibrate]` — a raw score is normalized over its arm's own
  candidates to `[0, 65536]`: the best is one and the worst is zero. A
  **tie is every candidate at the top**, because a tie means there is no
  spread, and a spread is what the calibration measures; saying "0.00"
  about a candidate that did answer would say "nothing here".
- `[calib.rs:calibrate]` — **an arm that contributed NOTHING calibrates to
  nothing**. A list of zeroes is not a tie between candidates that
  answered: it is an arm that did not run, or one that found none of
  them. Calibrating it to the top gave every candidate a perfect score
  from a signal that was never consulted, and the reader was told the
  dense arm contributed 1.00 on a lexical-only query.
- `[calib.rs:combine]` — the weights are normalized over the arms that
  RAN: a lexical-only answer keeps the same score whether or not the dense
  arm was available. A result whose score changed because a different index
  happened to be fresh would be a score that means nothing.
- `[calib.rs:calibrate]` — everything is Q16.16: no float, so two hosts
  produce the same bytes.
- `[crypto.rs:seal]` — the codec is XChaCha20-Poly1305, and the extended
  nonce is why: the original ChaCha20-Poly1305 has a 96-bit nonce, which
  is 32 bits of birthday margin, and a nonce reuse in this construction
  leaks the key. XChaCha's 192-bit nonce is a 64-bit margin, and the nonce
  is DERIVED from `(generation, seq)` — a counter, not a random draw — so
  the same segment in the same generation always has the same nonce.
- `[crypto.rs:seal]` — the key is the CALLER'S. The core does not keep
  keys, does not read the system keyring and does not generate
  randomness: the platform supplies the key and the core owns only the
  cipher.
- `[crypto.rs:open]` — the failure is UNDIFFERENTIATED: "wrong key",
  "changed bytes" and "wrong AAD" are one answer, because the difference
  between them is an oracle. The tag comparison is constant time.
- `[crypto.rs:seal]` — the AAD binds the sealed bytes to the thing they
  belong to, so a segment cannot be moved from one generation to another
  without the tag refusing it.
- `[crypto.rs:seal]` — the tests use the PUBLISHED vectors: the RFC 8439
  ChaCha20 and Poly1305 vectors and the XChaCha draft's vector. A cipher
  whose vectors are written by hand is a cipher nobody else can use — and
  the hand-written one WAS wrong, which is why the vector is now generated
  with a reference implementation and checked against the draft's tag.
- `[kdf.rs:pbkdf2_sha256]` — the iteration count is a COST, not a constant
  of the algorithm: the salt is stored beside the index, so the count can
  be raised later without re-encrypting anything, only by re-deriving the
  key. The default is the OWASP figure for PBKDF2-HMAC-SHA256.
- `[kdf.rs:pbkdf2_sha256]` — a zero iteration count is ONE iteration, not
  none: a zero-count KDF is a hash, and a hash is not a key derivation.
- `[kdf.rs:hmac_sha256]` — the vectors are GENERATED by
  `tools/kdf-vectors.py` from a reference implementation, because the
  hand-transcribed ones were wrong — twice — and each time a correct
  implementation looked broken.
- `[sha256.rs:sha256]` — the digest moved from `rgy-embed` to the core,
  because the passphrase route needs a KDF and a KDF needs a digest. The
  core has no external dependency and still has none.
- `[bundle.rs:Bundle::to_bytes]` — the bundle is its OWN format, and the
  index's formats are untouched: they carry versions and a migration
  contract, and a format that changed for the sake of a transport would
  spend that contract on nothing.
- `[bundle.rs:Bundle::from_bytes]` — a segment's AAD is its OWN content
  address, so a sealed segment cannot be moved to another entry in the
  bundle, and the tag over the index cannot be edited to name another
  peer.
- `[bundle.rs:Bundle::from_bytes]` — the bundle's tag is an HMAC-SHA256,
  so it is THIRTY-TWO bytes, and the AEAD's sixteen is a different tag
  over a different thing. The two lengths are named apart.
- `[bundle.rs:Bundle::from_bytes]` — the wrong passphrase and the changed
  bundle are ONE answer: the difference between them is an oracle.
- `[bundle.rs:decode_documents]` — a truncated document is REFUSED rather
  than half-read: a document missing its text would be indexed as an
  empty file, and an empty file in the index is a file that answers
  nothing and looks like a file that does not exist.
- `[token.rs:folded_terms]` — the indexer and the query fold the same way,
  or the index holds one vocabulary and the query looks up another.
- `[format.rs:ChunkRecord128]` — the record is exactly 128 bytes and is
  decoded field by field, never transmuted, so the same bytes decode the
  same way on every target. Bytes `80..84` store the detected language id,
  Q0.8 confidence and flags while remaining backwards compatible with v1 records.
- `[config.rs:EncodedConfig]` — the configuration is encoded field by field,
  little-endian, and checksummed; it is never transmuted and never
  `#[repr(C)]`, so the same bytes decode the same way on every target.
- `[config.rs:EncodedConfig::encode]` — the BM25 parameters are Q16.16 and
  are stored whole: truncating them to an integer would silently change
  the scoring.
- `[ingest.rs:DecisionKey::decide]` — the content hash is compared FIRST,
  then the extractor version, then the rules hash, then the metadata. An
  extractor bump means the text is stale even when the bytes did not move.
- `[ingest.rs:IngestState::may_embed]` — true only from `LexCommitted` on:
  a chunk's vector may only be requested after its lexical record is
  durable.
- `[ingest.rs:Queue]` — the lexical lane is never blocked by the embedding
  lane, a full lane refuses rather than growing, and a long run of embedding
  work yields to the lexical lane.
- `[ingest.rs:WorkKind::key]` — the key names the work, not the moment, so
  the same work done twice does nothing the second time.
- `[format.rs:SegmentHeader::decode]` — short input, bad magic, checksum
  mismatch, non-zero reserved bytes and a foreign major version are all
  refused with distinct `CoreError` variants.
- `[format.rs:ManifestHead::coverage_permille]` — coverage is recomputed from
  counters, never trusted from a stored ratio.
- `[varint.rs:get_uvarint]` — an eleventh byte, a tenth byte above 1, and an
  overlong encoding are rejected; encodings are canonical so CRCs are stable.
- `[varint.rs:delta_decode]` — a `count` larger than the input is refused
  before allocating.
- `[bm25.rs]` — no `f32::ln`, no libm; `ln_q16` is exact at powers of two and
  `score_q16(tf=1, doc_len=avg, weight=256) == idf_q16`.
- `[rrf.rs]` — arm order does not change the result; ties break by id.
- `[query.rs:classify]` — fixed priority ladder; a trailing `?` on a
  multi-word query is English punctuation, not a regex quantifier; exact
  detectors precede natural-language ones.
- `[query.rs:plan]` — an explicit flag overrides the classifier, but coverage
  overrides the flag: a semantic arm is never added to a stale index.
- `[traits.rs:FileSystem]` — object-safe; `read_at` returns `usize`,
  `stream_range` uses a scoped `ReadSink`.
- `[traits.rs:CoreConfig::validate]` — overlap must be 20..=25%, all candidate
  caps non-zero, all field weights non-zero, RAM ceiling non-zero.

## Side Effects

- None. `alloc` growth in `Vec`/`BTreeMap` is the only resource use. The tests
  construct a `MemFs` in memory to prove `dyn FileSystem` compatibility; it
  touches no filesystem.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
