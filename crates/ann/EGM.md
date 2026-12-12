# crates/ann

## Overview

`rgy-ann` — the approximate nearest neighbour indexes of the rgy retrieval
platform. Package `rgy-ann`, edition 2024, lib target `rgy_ann`. Its
manifest declares one dependency, `rgy-core` with `default-features =
false`, and `default = []`; the reserved `std = []` feature adds nothing
today, so every algorithm in the crate runs without an operating system.

The crate owns two index structures and the numeric kernels they share:

* **HNSW** — a multi-layer navigable small-world graph stored as a
  compressed-sparse-row graph over plain `u32` slots, with int8 codes in
  a 64-byte aligned SoA layout.
* **IVF-PQ** — a coarse quantiser over `nlist` cells, a product quantiser
  over `pq_m` sub-quantisers of eight bits each, and the asymmetric
  distance table that scores a code without decompressing it.

Both implement `rgy_core::traits::AnnIndex`, both are deterministic (no
`HashMap`, no `RandomState`, no entropy, no clock), and both store their
state as plain bytes so a caller can put them in an mmap'd segment and add
a base address without a fixup.

The crate has no I/O, no threads, no async, no GPU runtime, and no
dependency on any platform crate. The runtime SIMD selection takes a
plain capability word, because `std::detect` does not exist here: the
platform adapter owns the detection.

The one build script of the crate detects whether the toolchain exposes
the aarch64 `SDOT` intrinsic; the aarch64 kernel is built in two
variants because of it.

## Subdirectories & Boundaries

- [src](./src/EGM.md) — the four modules: the crate root, the
  quantisation and kernels, the HNSW graph, and the IVF-PQ index.

## Interface

- `[Cargo.toml:package.name]` — `rgy-ann`.
- `[build.rs:rustc_version]` — the toolchain detection: whether the
  compiler is new enough to expose the aarch64 `SDOT` intrinsic.
- `[src/lib.rs:AnnError]` — the code-bearing error type: a dimension
  mismatch, a duplicate id, an unknown id, an untrained index, an invalid
  configuration.
- `[src/quant.rs:ScaleQ16]` — a quantisation step in Q16.16 fixed point,
  with `NORMALISED` (the global `1/127` step) and `ONE`.
- `[src/quant.rs:round_to_i64]`, `[src/quant.rs:round_to_i32]` — the
  rounding, on the bit pattern, because `core` has no `f32::round`.
- `[src/quant.rs:quantize_global]`, `[src/quant.rs:quantize_row]`,
  `[src/quant.rs:row_scale]`, `[src/quant.rs:norm_squared]`,
  `[src/quant.rs:align_up]`, `[src/quant.rs:max_abs]` — the quantisation
  and the layout helpers.
- `[src/quant/scalar.rs:dot_i8]`, `[src/quant/scalar.rs:dot_f32]`,
  `[src/quant/scalar.rs:dot_f16]`, `[src/quant/scalar.rs:dot_i8_q16]`,
  `[src/quant/scalar.rs:rescale_q16]`, `[src/quant/scalar.rs:scale_to_q16]`,
  `[src/quant/scalar.rs:l2_squared]`, `[src/quant/scalar.rs:l2_squared_i8]`
  — the scalar reference implementation of every kernel, and the oracle
  the SIMD ones are tested against.
- `[src/quant/f16.rs:decode]`, `[src/quant/f16.rs:encode]`,
  `[src/quant/f16.rs:decode_row]`, `[src/quant/f16.rs:encode_row]` —
  IEEE 754 binary16, by bit manipulation only.
- `[src/quant/distance.rs:SimdCaps]`, `[src/quant/distance.rs:DotFn]`,
  `[src/quant/distance.rs:DotF32Fn]` — the capability word and the two
  kernel types.
- `[src/quant/distance.rs:select_dot]`,
  `[src/quant/distance.rs:select_dot_forced]`,
  `[src/quant/distance.rs:select_dot_f32]`,
  `[src/quant/distance.rs:select_dot_f32_forced]` — the kernel selection.
- `[src/quant/distance.rs:dot_i8_scalar]`,
  `[src/quant/distance.rs:dot_f32_scalar]` — the always-compiled scalar
  kernels.
- `[src/quant/distance.rs:dot_avx2]`,
  `[src/quant/distance.rs:dot_f32_avx2]` — the x86-64 kernels.
- `[src/quant/distance.rs:dot_neon_sdot]`,
  `[src/quant/distance.rs:dot_neon]`,
  `[src/quant/distance.rs:dot_f32_neon]` — the aarch64 kernels.
- `[src/quant/distance.rs:maxsim_f32]`,
  `[src/quant/distance.rs:maxsim_f32_with]`,
  `[src/quant/distance.rs:maxsim_i8]`,
  `[src/quant/distance.rs:maxsim_i8_with]` — the ColBERT late-interaction
  score.
- `[src/hnsw.rs:Hnsw]`, `[src/hnsw.rs:EMPTY]` — the HNSW index and the
  empty-slot marker.
- `[src/ivf.rs:IvfPq]`, `[src/ivf.rs:PQ_CENTROIDS]`,
  `[src/ivf.rs:KMEANS_ITERATIONS]`, `[src/ivf.rs:MAX_TRAINING_SAMPLE]` —
  the IVF-PQ index and its training constants.

## Invariants

- `[src/lib.rs:no_std]` — `#![no_std]` first; `std` only for the test
  macros.
- `[src/quant/distance.rs:select_dot]` — the selection takes a plain
  capability word, never `is_x86_feature_detected!`; the scalar kernel
  is always compiled and always selectable.
- `[build.rs:main]` — the aarch64 `SDOT` kernel is compiled only when the
  toolchain exposes the intrinsic: it stabilised in Rust 1.98, and the
  floor the tree promises is 1.94, so on the floor the widening-multiply
  kernel answers with the same arithmetic and the same exactness.
- `[src/quant/distance.rs:dot_i8_avx2]` — the int8 kernels accumulate in
  an exact integer, so they agree with the scalar oracle bit for bit; the
  AVX2 kernel splits the query into its positive and negative magnitudes
  so that the `i16` pair sums cannot saturate.
- `[src/quant/f16.rs:decode]` — the binary16 conversion is a bit
  rearrangement: no `libm`, no transcendental, and the decode is exact.
- `[src/quant.rs:ScaleQ16]` — the quantisation is fixed point; a step
  that is not positive becomes zero rather than flipping the sign of
  every score.
- `[src/quant.rs:quantize_global]` — the codes are clamped to
  `[-127, 127]`, so a code is never `-128`; the sign-and-magnitude SIMD
  kernels rely on that.
- `[src/hnsw.rs:Hnsw]` — the level-0 lists are a fixed-stride CSR: every
  node owns exactly `m0` slots, so a list grows in place and the graph is
  never moved. The storage is plain bytes.
- `[src/hnsw.rs:Hnsw::delete]` — a delete is a tombstone: the node stays
  in the graph, because unlinking it is `O(M)` and can disconnect the
  graph.
- `[src/hnsw.rs:Hnsw::compact]` — the compaction rebuilds the CSR from
  the surviving nodes and drops the edges that pointed at the dead ones.
- `[src/hnsw.rs:Hnsw::level_for]` — the level of a node comes from a
  deterministic hash of its id and a Q16.16 threshold, not from a
  logarithm and not from an entropy source.
- `[src/ivf.rs:IvfPq]` — the codes are plane-major and every plane is
  padded to a multiple of 64 bytes.
- `[src/ivf.rs:build_lut]` — the lookup table is `pq_m * 256` entries of
  `i32` in Q16.16: 8 KiB at `pq_m = 8`, and a code is scored without
  being decompressed.
- `[src/ivf.rs:kmeans]` — the k-means is seeded from the core's
  `mix64`, and the same training data always produces the same
  codebook.
- `[src/hnsw.rs:Hnsw::search_hits]`, `[src/ivf.rs:IvfPq::search_hits]` —
  the hits are ordered by score descending and then by id ascending, and
  a tombstoned vector is never a result.

## Side Effects

- None. Every function is pure over the bytes the caller owns; the only
  resource use is `alloc` growth in the `Vec`s of the indexes. The tests
  build their corpora in memory and touch no filesystem, no clock and no
  network.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
