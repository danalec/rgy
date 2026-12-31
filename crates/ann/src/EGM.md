# crates/ann/src

## Overview

The five modules of `rgy-ann`. The crate root declares `#![no_std]`,
`extern crate alloc`, and brings in `std` only for the test macros
(`#[cfg(test)] #[macro_use] extern crate std;`).

`quant` owns the storage forms and the distance kernels; `hnsw` and
`ivf` own the two index structures and the algorithms over them. No
module opens a file, reads a clock, spawns a thread, or names an OS type.

## Subdirectories & Boundaries

- [quant](./quant/EGM.md) — the storage forms and the distance kernels:
  the scalar oracle, the SIMD kernels, the capability word and the
  binary16 codec.

## Interface

- `[lib.rs:AnnError]` — the error type of every index: a dimension
  mismatch, a duplicate id, an unknown id, an untrained index, an invalid
  configuration.
- `[quant.rs:ScaleQ16]`, `[quant.rs:round_to_i64]`,
  `[quant.rs:round_to_i32]`, `[quant.rs:quantize_global]`,
  `[quant.rs:quantize_row]`, `[quant.rs:row_scale]`,
  `[quant.rs:norm_squared]`, `[quant.rs:align_up]`,
  `[quant.rs:max_abs]` — the quantisation and the layout helpers.
- `[quant/scalar.rs:dot_i8]`, `[quant/scalar.rs:dot_f32]`,
  `[quant/scalar.rs:dot_f16]`, `[quant/scalar.rs:dot_i8_q16]`,
  `[quant/scalar.rs:rescale_q16]`, `[quant/scalar.rs:scale_to_q16]` — the
  scalar reference implementation of every kernel.
- `[quant/f16.rs:decode]`, `[quant/f16.rs:encode]` — IEEE 754 binary16 by
  bit manipulation.
- `[quant/distance.rs:SimdCaps]`, `[quant/distance.rs:DotFn]`,
  `[quant/distance.rs:select_dot]`, `[quant/distance.rs:select_dot_f32]`
  — the capability word and the kernel selection.
- `[quant/distance.rs:maxsim_f32]`, `[quant/distance.rs:maxsim_i8]` — the
  ColBERT late-interaction score.
- `[hnsw.rs:Hnsw]`, `[hnsw.rs:EMPTY]` — the HNSW index.
- `[hnsw.rs:MAGIC]`, `[hnsw.rs:VERSION]`, `[hnsw.rs:Hnsw::to_bytes]`,
  `[hnsw.rs:Hnsw::from_bytes]` — the index as bytes, for the store.
- `[hnsw.rs:Hnsw::with_caps]`, `[hnsw.rs:Hnsw::set_caps]` — the index built
  with, or told, the kernels it may use. An index read from its image starts
  on the scalar kernel, so a caller that wants the vector one says so; the
  kernel choice never changes the graph or the answers, only the time they
  take.
- `[hnsw.rs:Hnsw::to_bpath_graph]`, `[hnsw.rs:Hnsw::to_bpath_compact_graph]`,
  `[hnsw.rs:Hnsw::to_bpath_bi_graph]`, `[hnsw.rs:Hnsw::semantic_graph]`,
  `[hnsw.rs:SemanticGraph]`, `[hnsw.rs:Hnsw::semantic_neighborhood]`,
  `[hnsw.rs:Hnsw::semantic_voronoi]`, `[hnsw.rs:Hnsw::semantic_path]` —
  `#![no_std]` proximity-graph projection (`CsrGraph`, 8-byte/arc
  `CompactGraph`, `BiCsrGraph`), reusable workspace + `ALT` landmark graph
  handle (`SemanticGraph`), and bounded multi-source / Voronoi /
  bidirectional bridge-path queries over the live level-0 HNSW graph powered
  by `bpath-simd`.
- `[ivf.rs:MAGIC]`, `[ivf.rs:VERSION]`, `[ivf.rs:IvfPq::to_bytes]`,
  `[ivf.rs:IvfPq::from_bytes]` — the IVF-PQ index as bytes, the same shape.
- `[ivf.rs:IvfPq]`, `[ivf.rs:PQ_CENTROIDS]`, `[ivf.rs:kmeans]` — the
  IVF-PQ index and its training.
- `[binary.rs:BinaryIndex]`, `[binary.rs:BinaryIndex::search_hamming]`,
  `[binary.rs:BinaryIndex::search_asymmetric]`,
  `[binary.rs:BinaryIndex::search_rescore]`,
  `[binary.rs:BinaryIndex::delete]`, `[binary.rs:BinaryIndex::append]`,
  `[binary.rs:BinaryIndex::score_of]`,
  `[binary.rs:BinaryIndex::drop_rescore_codes]`,
  `[binary.rs:BinaryIndex::set_caps]`,
  `[binary.rs:BinaryIndex::to_bytes]`, `[binary.rs:BinaryIndex::from_bytes]` —
  bit-packed 1-bit binary quantization index (`select_hamming` POPCNT) with
  optional Stage-2 exact `int8` SIMD rescoring (droppable via
  `drop_rescore_codes` for >2M vector corpora), non-duplicate batch merge
  (`append`), and `BTreeMap`-indexed swap-remove deletion.
- `[multivec.rs:pool_tokens]`, `[multivec.rs:MultiVecIndex]` — Tier-3
  compressed ColBERT / multi-vector `MaxSim` index (`int8` + greedy adjacent
  token pooling + `RGYM` v1 serialization).
- `[quant/binary.rs:quantize_binary]`, `[quant/binary.rs:hamming_distance]`,
  `[quant/binary.rs:asymmetric_dot_i8_binary]` — 1-bit sign packing and Hamming
  / asymmetric scoring helpers.
- `[quant/rabitq.rs:fwht_rotate]`, `[quant/rabitq.rs:RaBitQIndex]` —
  orthogonal FWHT rotation, 1-bit unbiased RaBitQ estimation with L1 byte LUT,
  and optional Stage-2 `int8` rescoring.
- `[quant/matryoshka.rs:truncate_and_normalize]`,
  `[quant/matryoshka.rs:truncate_and_quantize_i8]` — `no_std` Matryoshka
  prefix truncation and L2 renormalization.
- `[hadamard.rs:WhdRotator]`, `[hadamard.rs:HammingShellIndex]` — `no_std`
  orthogonal `WH-D` (`|c| <= 1`) butterfly pre-rotator and exact Hamming-weight
  popcount-shell index (`count_within_radius`) pruning binary ball queries via
  `|popcount(q) - popcount(x)| <= d_H(q, x)`.

## Invariants

- `[hnsw.rs:Hnsw::from_bytes]` — the bytes carry a MAGIC and a VERSION,
  and a reader refuses what it does not know rather than misreading it. A
  reader that guessed would build a graph that answers with neighbours
  from a graph that never existed, and the answers would look fine.
- `[hnsw.rs:Hnsw::from_bytes]` — every length in the image is checked
  against the buffer BEFORE anything is read out of it: a length that
  claims more bytes than there are is a corrupt image, and trusting it
  would read past the end.
- `[hnsw.rs:Hnsw::to_bytes]` — the image is the WHOLE index: the graph,
  the codes, the tombstones, the ids and the norms. A reader that got
  less would build a different index.
- `[ivf.rs:IvfPq::from_bytes]` — the reads are BOUNDS CHECKED, so a
  truncated image is refused rather than panicking. An image from a
  stranger's disk is data, and a parser that panics on data is a parser
  that can be made to crash the process.
- `[hnsw.rs:Hnsw::to_bytes]` — the bytes are DETERMINISTIC: the same index
  serialised twice gives the same bytes. The id map is REBUILT on the way
  in rather than stored: it is a sorted view of the ids and the nodes, and
  storing it would store the same fact twice with a chance of the two
  copies disagreeing.
- `[hnsw.rs:Scratch::new]` — the two heaps are NOT the same: the
  candidates come out closest first and the results come out worst
  first. The constructor is there so the two places that build a scratch
  cannot disagree about which heap is which — and the derived default,
  which makes them BOTH min-heaps, is exactly the kind of quiet
  difference that a reader cannot see. It was a real bug: an index read
  back from its bytes explored differently and answered differently.
- `[quant/scalar.rs:dot_i8]` — the accumulation is an exact `i64`, so
  the result does not depend on the order the terms are added in; that
  is what lets a SIMD kernel with a different summation order agree bit
  for bit.
- `[quant/distance.rs:dot_i8_avx2]` — the AVX2 kernel uses
  `VPMADDUBSW`, `VPMADDWD` and `VPMOVZXBW`, and splits the query into
  its positive and negative magnitudes so that the unsigned operand
  never exceeds 128 and the `i16` pair sums never saturate.
- `[quant/distance.rs:dot_i8_sdot]` — the NEON `SDOT` kernel multiplies
  signed bytes directly, so it is exact for every `i8` input; the NEON
  fallback (`[quant/distance.rs:dot_i8_neon]`) is a signed widening
  multiply — `SMULL` to `i16`, the pairs accumulated into `i32` with
  `VPADAL` — and splits nothing. It is the kernel the crate builds when
  the toolchain predates the intrinsic, and it is also what the empty
  capability word selects on aarch64 (`Hnsw::new`, and an index read back
  from its image), so a host with `dotprod` runs two different kernels
  and each is held to the scalar oracle by a test of its own.
- `[hnsw.rs:Hnsw::set_scalar_kernel]` — the scalar oracle has a door of
  its own. The empty word is the scalar kernel on x86-64 and the NEON
  kernel on aarch64, so a "scalar against vector" comparison built on the
  empty word compared two vector kernels there. The kernel cannot change
  the graph or the answer, and that is compared against the scalar kernel
  on every target.
- `[quant/f16.rs:encode]` — the rounding is to nearest, ties to even, and
  the round trip through `decode` is stable for every one of the 65 536
  bit patterns.
- `[quant.rs:quantize_global]` — the codes are clamped to `[-127, 127]`.
- `[hnsw.rs:Hnsw]` — the level-0 lists are a fixed-stride CSR of `m0`
  slots a node; the upper levels live in their own CSR, because only the
  nodes that reach a level appear in it.
- `[hnsw.rs:Hnsw::delete]` — a delete is a tombstone, never an unlink.
- `[hnsw.rs:Hnsw::compact]` — the edges are carried over, not rebuilt:
  only the dead nodes, and the edges that pointed at them, are dropped.
- `[hnsw.rs:Hnsw::select_neighbours]` — the candidates the diversity
  rule rejects fill the list up afterwards: a list shorter than its
  capacity makes the graph sparser than it has to be, and a sparse graph
  fragments.
- `[hnsw.rs:Hnsw::insert]` — a graph of L2-NORMALISED vectors still
  connects: the model's codes are small (a 384-dimension unit vector's
  components are about 0.05, and the code is the component times 127), so
  the similarities the diversity rule compares are small and close
  together. A graph with no edges answers every query with its entry
  point, and the dense arm then measures nothing at all.
- `[hnsw.rs:Heap]` — packed-`u64` 4-ary tournament heap with single-pass
  bounded `push_top_k`; the candidate heap hands out the closest candidate
  first and the result heap the worst result first; a heap with the wrong
  order turns the search into a walk through the worst neighbours.
- `[binary.rs:Stage1Heap4]` — bounded SoA 4-ary max-heap keeping the smallest
  Hamming distances `(h asc, id asc)` with 1-cycle `worst_h` fast rejection.
- `[ivf.rs:IvfTopK4]` — bounded SoA 4-ary min-heap keeping the top-`k`
  products by `(score descending, id ascending)` without allocating all probed
  candidates.
- `[hnsw.rs:Hnsw::to_bpath_graph]` — projects only live level-0 arcs into a
  `bpath_simd::CsrGraph` (or 8-byte/arc `CompactGraph` via
  `to_bpath_compact_graph` / bidirectional `BiCsrGraph` via
  `to_bpath_bi_graph`) with deterministic finite positive metric weights
  (`>= 1e-6`), excluding tombstoned nodes and refusing unknown/tombstoned seeds
  in `semantic_neighborhood`, `semantic_voronoi`, `semantic_path`, and
  `SemanticGraph`; `SemanticGraph::refresh` retains workspace buffers safely
  across graph growth (`bpath-simd 0.2.1` generation-stamp growth fix).
- `[ivf.rs:IvfPq::encode]` — the code is the nearest centroid of every
  sub-quantiser; ties go to the lowest index, so the encoding is
  reproducible.
- `[ivf.rs:IvfPq::adc]` — the score of a code is the sum of the lookup
  table entries; no code is ever decompressed to be scored.
- `[ivf.rs:kmeans]` — the k-means is seeded from the core's `mix64` and
  its initial centroids are a deterministic permutation of the sample.
- `[hnsw.rs:Hnsw::search_hits]`, `[ivf.rs:IvfPq::search_hits]` — the hits
  are ordered by score descending and then by id ascending.

## Side Effects

- None. `alloc` growth in the `Vec`s of the two indexes is the only
  resource use; the tests build their corpora in memory.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
