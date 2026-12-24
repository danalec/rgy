# crates/ann/src/quant

## Overview

The storage forms and the distance kernels of `rgy-ann`.

Three storage forms live here: **int8** (a row of `i8` codes plus a
scale), **f16** (a row of `u16` binary16 bit patterns), and the product
quantiser that belongs to the IVF index in the parent directory.

Every kernel has a **scalar reference** in `scalar` and a **SIMD form**
in `distance`; the scalar one is the oracle the SIMD ones are tested
against. The int8 kernels accumulate in an exact integer, so they agree
with the oracle bit for bit; the f32 kernels stay within 1e-4.

The runtime selection takes a plain capability word, because `no_std` has
no `is_x86_feature_detected!`: the platform adapter owns the detection —
or, with the `std` feature, `SimdCaps::detect` asks the CPU itself, and
that is the one place in this crate that does.

## Interface

- `[scalar.rs:dot_i8]`, `[scalar.rs:dot_f32]`, `[scalar.rs:dot_f16]` —
  the scalar dot products.
- `[scalar.rs:dot_i8_q16]`, `[scalar.rs:rescale_q16]`,
  `[scalar.rs:scale_to_q16]` — the fixed-point rescaling from the raw
  integer dot to the dequantised dot in Q16.16.
- `[scalar.rs:l2_squared]`, `[scalar.rs:l2_squared_i8]` — the squared
  Euclidean distances, without a square root.
- `[f16.rs:decode]`, `[f16.rs:encode]`, `[f16.rs:decode_row]`,
  `[f16.rs:encode_row]` — IEEE 754 binary16, by bit manipulation only.
- `[binary.rs:words_for_dim]`, `[binary.rs:quantize_binary]`,
  `[binary.rs:quantize_binary_i8]`, `[binary.rs:hamming_distance]`,
  `[binary.rs:hamming_similarity_q16]`, `[binary.rs:asymmetric_dot_i8_binary]` —
  1-bit sign quantization and Hamming / asymmetric scoring primitives.
- `[matryoshka.rs:truncate_and_normalize]`,
  `[matryoshka.rs:truncate_and_quantize_i8]` — `no_std` prefix truncation and
  double-precision L2 renormalization.
- `[rabitq.rs:fwht_rotate]`, `[rabitq.rs:RaBitQIndex]`,
  `[rabitq.rs:RaBitQIndex::build_query_lut]` — orthogonal Fast Walsh-Hadamard
  rotation, unbiased 1-bit RaBitQ estimation, and L1 byte-LUT scan.
- `[distance.rs:HammingKernel]`, `[distance.rs:hamming_scalar]`,
  `[distance.rs:select_hamming]`, `[distance.rs:SimdCaps::avx512vpopcntdq]` —
  runtime-selected scalar, AVX2 nibble-LUT, and AVX-512 VPOPCNTDQ Hamming kernels.
- `[distance.rs:SimdCaps]`, `[distance.rs:DotFn]`, `[distance.rs:DotF32Fn]`,
  `[distance.rs:RawDotFn]` — the capability word and the kernel types; the
  raw one is the int8 dot before the Q16.16 rescaling, which is what the
  index's hot loop calls.
- `[distance.rs:SimdCaps::detect]` — the host's own capabilities, behind the
  `std` feature: the CPUID bit **and** the `avx512f`/`avx512bw` state the
  kernel needs, because a bit without the register state is a SIGILL.
- `[distance.rs:select_dot]`, `[distance.rs:select_dot_forced]`,
  `[distance.rs:select_dot_f32]`, `[distance.rs:select_dot_f32_forced]`,
  `[distance.rs:select_dot_raw]`, `[distance.rs:select_dot_raw_forced]` —
  the kernel selection; the forced scalar kernel is the A/B oracle. Both
  doors go through one decision, so a capability cannot be honoured by one
  and ignored by the other.
- `[distance.rs:dot_i8_scalar]`, `[distance.rs:dot_f32_scalar]` — the
  always-compiled scalar kernels.
- `[distance.rs:dot_avx2]`, `[distance.rs:dot_f32_avx2]` — the x86-64
  kernels.
- `[distance.rs:dot_i8_vnni]`, `[distance.rs:dot_vnni]`,
  `[distance.rs:dot_raw_vnni]`, `[distance.rs:dot_raw_avx2]` — the AVX-512
  VNNI kernel (`VPDPBUSD`, the query split into unsigned magnitudes) and its
  raw twins, chosen over AVX2 when the host has both.
- `[distance.rs:dot_neon_sdot]`, `[distance.rs:dot_neon]`,
  `[distance.rs:dot_f32_neon]` — the aarch64 kernels.
- `[distance.rs:maxsim_f32]`, `[distance.rs:maxsim_f32_with]`,
  `[distance.rs:maxsim_i8]`, `[distance.rs:maxsim_i8_with]` — the
  ColBERT late-interaction score.

## Invariants

- `[scalar.rs:dot_i8]` — the accumulation is an exact `i64`, so the
  result does not depend on the order the terms are added in.
- `[distance.rs:dot_i8_avx2]` — the kernel splits the query into its
  positive and negative magnitudes, both carried as `u8`, so that the
  unsigned operand of `VPMADDUBSW` never exceeds 128 and the `i16` pair
  sums cannot saturate; `VPMOVZXBW` widens the fold multiplier and
  `VPMADDWD` folds the pairs into `i32`.
- `[distance.rs:dot_i8_sdot]` — the `SDOT` kernel multiplies signed bytes
  directly and is exact for every `i8` input; the NEON fallback,
  `[distance.rs:dot_i8_neon]`, multiplies signed bytes too — `SMULL`
  widens to `i16` and `VPADAL` adds each pair into an `i32` lane — and
  splits nothing: `SMULL` is signed, where the x86 kernels split the
  query because their multiplier takes an unsigned operand. A lane
  receives four products per sixteen bytes, so the sum is exact up to a
  dimension of about half a million. The `SDOT` intrinsic stabilised in
  Rust 1.98 and the floor this tree promises is 1.94, so the crate's
  build script decides which of the two is compiled.
- `[distance.rs:chosen]` — the empty word is the scalar kernel on x86-64
  and the NEON kernel on aarch64, where NEON is mandatory; and every
  kernel a front door can hand out is held to the scalar oracle,
  including the one the measured word never selects. The first widening
  kernel split the query and subtracted its negative half — the x86
  convention, wrong where that half is a signed value — and flipped the
  sign of every negative term of the query; no comparison on a `dotprod`
  host ever ran it.
- `[distance.rs:select_dot]` — the scalar kernel is always compiled and
  always selectable, and the selection never calls
  `is_x86_feature_detected!`.
- `[distance.rs:maxsim_f32]` — the late-interaction score reuses the
  selected dot kernel, so it is computed in the same arithmetic as the
  ordinary one.
- `[f16.rs:decode]` — the decode is a bit rearrangement: no `libm`, no
  transcendental, and every binary16 value is exactly representable.
- `[f16.rs:encode]` — the rounding is to nearest, ties to even; the round
  trip through `decode` is stable for every bit pattern.

## Side Effects

- None. Every function is pure over the slices the caller owns; nothing
  here allocates.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
