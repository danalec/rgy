// SPDX-License-Identifier: AGPL-3.0-only

//! The distance kernels and the runtime capability selection.
//!
//! # Why a capability word
//!
//! `std::detect` does not exist in `no_std`. The platform adapter owns
//! the detection and hands the answer over as a plain word:
//!
//! ```text
//! let caps = SimdCaps { avx512vnni: true, avx2: true, ..SimdCaps::NONE };
//! let dot = select_dot_raw(caps);
//! ```
//!
//! The selection is a function-pointer choice, made once per index, not a
//! branch in the inner loop. The scalar kernel is **always** compiled: it
//! is the oracle the SIMD kernels are tested against, and the fallback on
//! a target with no SIMD at all.
//!
//! # Two front doors, one decision
//!
//! [`select_dot`] hands out the *dequantised* kernel, which rescales the
//! integer dot to Q16.16, and [`select_dot_raw`] the *raw* integer one.
//! Both are views of the same choice: the late-interaction score wants the
//! dequantised form and the index wants the exact integer, and two
//! independent decisions could hand a host different kernels through the
//! two doors. There is one decision, `chosen`, and both doors take it.
//!
//! # Exactness
//!
//! The int8 kernels accumulate in an exact integer, so they agree with the
//! scalar oracle bit for bit — no tolerance, no epsilon. The AVX2 and the
//! AVX-512 VNNI kernels split the query into its positive and negative
//! magnitudes so that the unsigned operand of `VPMADDUBSW`/`VPDPBUSD`
//! never exceeds 128, and neither the `i16` pair sums of the AVX2 kernel
//! nor the `i32` lanes of the VNNI one can overflow at any dimension an
//! embedding has; the NEON `SDOT` kernel multiplies signed bytes directly,
//! and the NEON kernel without `SDOT` multiplies them signed and widened.
//! Every kernel has a bound, which is where its `i32` lane could no longer
//! hold the sum: a dimension of about two million for VNNI and AVX2, and of
//! about half a million for the widening NEON kernel.
//!
//! Every kernel a front door can hand out is held to the oracle, and not
//! only the one the host measures: on aarch64 the empty word selects the
//! widening kernel while a host with `dotprod` measures the `SDOT` one, and
//! a kernel that is never selected by the measured word is a kernel no
//! comparison would ever run.

use crate::quant::scalar;

/// The runtime capabilities of the host.
///
/// The detection happens outside this crate: `no_std` has no
/// `is_x86_feature_detected!`, and a crate that cannot see the operating
/// system cannot detect anything either.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SimdCaps {
    /// The host has AVX2 (x86-64).
    pub avx2: bool,
    /// The host has AVX-512 VNNI (`VPDPBUSD`) and the AVX-512 state that
    /// instruction needs with it: F and BW.
    ///
    /// Three things have to be true, and the probe that fills this word is
    /// the one that knows how to ask: the CPUID bit, the OS's permission
    /// to use the upper register state (XGETBV), and the `avx512f` and
    /// `avx512bw` bits the kernel's loads and compares need. A bit alone
    /// is not a permission, and a caller that sets this without the
    /// register state has told the kernel a lie it cannot check.
    pub avx512vnni: bool,
    /// The host has hardware `POPCNT` (x86-64).
    pub popcnt: bool,
    /// The host has AVX-512 VPOPCNTDQ (`avx512f`, `avx512vl`, `avx512vpopcntdq`).
    pub avx512vpopcntdq: bool,
    /// The host has the `dotprod` extension (aarch64).
    pub neon_sdot: bool,
}

impl SimdCaps {
    /// The capabilities of a host with no SIMD at all.
    pub const NONE: Self = Self {
        avx2: false,
        avx512vnni: false,
        popcnt: false,
        avx512vpopcntdq: false,
        neon_sdot: false,
    };

    /// The capabilities of **this** host, as measured.
    ///
    /// **Test builds only.** This crate is `no_std` in every build — the CI
    /// builds it for `x86_64-unknown-none` — so a product build cannot ask
    /// the CPU and the caller hands the word in. A test build has `std`, so
    /// it may ask, and it asks here rather than measuring the host its own
    /// way in every test module.
    ///
    /// The answer is a permission rather than a feature list: `avx512vnni`
    /// is set only when the VNNI bit **and** the `avx512f` and `avx512bw`
    /// bits the kernel's loads and compares need are all there, because a
    /// bit without the register state is a SIGILL and not a capability.
    #[cfg(test)]
    #[must_use]
    pub fn detect() -> Self {
        #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
        {
            Self {
                avx2: std::is_x86_feature_detected!("avx2"),
                avx512vnni: std::is_x86_feature_detected!("avx512vnni")
                    && std::is_x86_feature_detected!("avx512f")
                    && std::is_x86_feature_detected!("avx512bw"),
                popcnt: std::is_x86_feature_detected!("popcnt"),
                avx512vpopcntdq: std::is_x86_feature_detected!("avx512vpopcntdq")
                    && std::is_x86_feature_detected!("avx512f")
                    && std::is_x86_feature_detected!("avx512vl"),
                neon_sdot: false,
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            Self {
                avx2: false,
                avx512vnni: false,
                popcnt: false,
                avx512vpopcntdq: false,
                neon_sdot: std::arch::is_aarch64_feature_detected!("dotprod"),
            }
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            Self::NONE
        }
    }
}

/// A selected int8 dot kernel, dequantised.
///
/// The arguments are the two code rows and the pair of quantisation steps:
/// `scales[0]` belongs to `a` and `scales[1]` to `b`. A code `c` stands
/// for the value `c * step`, so the kernel returns the dequantised dot
/// product in Q16.16.
pub type DotFn = fn(&[i8], &[i8], &[f32]) -> i32;

/// A selected int8 dot kernel, raw.
///
/// The result is the exact integer dot of the two code rows. This is the
/// form the index's inner loop calls: the per-metric arithmetic needs the
/// integer, and the dequantisation is then done once per score rather than
/// once per element.
pub type RawDotFn = fn(&[i8], &[i8]) -> i64;

/// A selected `f32` dot kernel.
pub type DotF32Fn = fn(&[f32], &[f32]) -> f32;

/// A selected bit-packed Hamming distance kernel (`XOR` + `POPCNT`).
pub type HammingKernel = fn(&[u64], &[u64]) -> u32;

/// Scalar bit-packed Hamming distance (`XOR` + `count_ones`).
pub fn hamming_scalar(a: &[u64], b: &[u64]) -> u32 {
    let mut dist = 0u32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dist += (x ^ y).count_ones();
    }
    dist
}

/// Select the fastest safe Hamming kernel permitted by `caps`.
pub fn select_hamming(caps: SimdCaps) -> HammingKernel {
    select_hamming_forced(caps, false)
}

/// Select the Hamming kernel, optionally forcing the scalar reference.
pub fn select_hamming_forced(caps: SimdCaps, force_scalar: bool) -> HammingKernel {
    if force_scalar {
        return hamming_scalar;
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
    {
        if caps.avx512vpopcntdq {
            return hamming_avx512_fn;
        }
        if caps.popcnt {
            return hamming_popcnt_fn;
        }
        if caps.avx2 {
            return hamming_avx2_fn;
        }
    }
    let _ = caps;
    hamming_scalar
}

/// The scalar int8 kernel: the oracle, always compiled.
pub fn dot_i8_scalar(a: &[i8], b: &[i8], scales: &[f32]) -> i32 {
    scalar::dot_i8_q16(a, b, scales)
}

/// The scalar `f32` kernel: the oracle, always compiled.
pub fn dot_f32_scalar(a: &[f32], b: &[f32]) -> f32 {
    scalar::dot_f32(a, b)
}

/// Select the int8 dot kernel for the given capabilities.
///
/// The result is a plain function pointer: the choice is made once, and
/// the inner loop calls through it.
pub fn select_dot(caps: SimdCaps) -> DotFn {
    select_dot_forced(caps, false)
}

/// Select the int8 dot kernel, optionally forcing the scalar one.
///
/// The forced scalar kernel is the A/B oracle: a benchmark that wants the
/// SIMD number without the SIMD code calls this with `force_scalar`.
pub fn select_dot_forced(caps: SimdCaps, force_scalar: bool) -> DotFn {
    if force_scalar {
        return dot_i8_scalar;
    }
    chosen(caps).dot
}

/// Select the raw int8 dot kernel for the given capabilities.
///
/// The same decision as [`select_dot`], through the other door: this is
/// the kernel an index holds, because its per-metric arithmetic needs the
/// exact integer.
pub fn select_dot_raw(caps: SimdCaps) -> RawDotFn {
    select_dot_raw_forced(caps, false)
}

/// Select the raw int8 dot kernel, optionally forcing the scalar one.
pub fn select_dot_raw_forced(caps: SimdCaps, force_scalar: bool) -> RawDotFn {
    if force_scalar {
        return scalar::dot_i8;
    }
    chosen(caps).raw
}

/// The one decision: the two kernels this host gets.
///
/// Every front door maps through here, so a capability cannot be honoured
/// by one door and ignored by the other.
#[derive(Clone, Copy)]
struct Kern {
    /// The dequantised kernel: [`select_dot`]'s front door.
    dot: DotFn,
    /// The raw kernel: [`select_dot_raw`]'s front door.
    raw: RawDotFn,
}

/// The scalar pair: the oracle, and the fallback.
///
/// It is absent on aarch64 in this shape, because NEON is mandatory there
/// and the selection always has a vector kernel to hand out; the scalar
/// kernel still reaches a caller through the forced selection.
#[cfg(not(target_arch = "aarch64"))]
const SCALAR_KERN: Kern = Kern {
    dot: dot_i8_scalar,
    raw: scalar::dot_i8,
};

/// The kernels this target can run, and the host's permission to run them.
///
/// VNNI comes first: it retires four signed products an instruction where
/// AVX2 retires two, so a host that has both is given VNNI.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
fn chosen(caps: SimdCaps) -> Kern {
    if caps.avx512vnni {
        Kern {
            dot: dot_vnni,
            raw: dot_raw_vnni,
        }
    } else if caps.avx2 {
        Kern {
            dot: dot_avx2,
            raw: dot_raw_avx2,
        }
    } else {
        SCALAR_KERN
    }
}

/// The kernels an x86-64 target **without** SSE gets: the scalar pair, and
/// nothing else.
///
/// `x86_64-unknown-none` is such a target — soft float, no SSE — and a
/// `#[target_feature(enable = "avx2")]` on it is not a slow kernel, it is a
/// build error: enabling SSE where the backend cannot is refused outright.
/// So the vector kernels do not exist there, and the decision has to have an
/// answer for the target that has none of them.
#[cfg(all(target_arch = "x86_64", not(target_feature = "sse")))]
fn chosen(_caps: SimdCaps) -> Kern {
    SCALAR_KERN
}

/// The kernels this target can run, and the host's permission to run them.
///
/// NEON is mandatory on aarch64, so the widening-multiply kernel is always
/// available; `SDOT` is the extension that lets one instruction do what
/// the widening multiply does in four.
#[cfg(target_arch = "aarch64")]
fn chosen(caps: SimdCaps) -> Kern {
    if caps.neon_sdot {
        Kern {
            dot: dot_neon_sdot,
            raw: dot_raw_neon_sdot,
        }
    } else {
        Kern {
            dot: dot_neon,
            raw: dot_raw_neon,
        }
    }
}

/// There is no SIMD to choose: the scalar pair is every host's answer.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn chosen(_caps: SimdCaps) -> Kern {
    SCALAR_KERN
}

/// Select the `f32` dot kernel for the given capabilities.
pub fn select_dot_f32(caps: SimdCaps) -> DotF32Fn {
    select_dot_f32_forced(caps, false)
}

/// Select the `f32` dot kernel, optionally forcing the scalar one.
pub fn select_dot_f32_forced(caps: SimdCaps, force_scalar: bool) -> DotF32Fn {
    if force_scalar {
        return dot_f32_scalar;
    }
    match simd_dot_f32(caps) {
        Some(dot) => dot,
        None => dot_f32_scalar,
    }
}

/// The SIMD `f32` kernel of this target, if the host has one.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
fn simd_dot_f32(caps: SimdCaps) -> Option<DotF32Fn> {
    if caps.avx2 { Some(dot_f32_avx2) } else { None }
}

/// The SIMD `f32` kernel of this target, if the host has one.
#[cfg(target_arch = "aarch64")]
fn simd_dot_f32(_caps: SimdCaps) -> Option<DotF32Fn> {
    Some(dot_f32_neon)
}

/// The SIMD `f32` kernel of this target, if the host has one.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn simd_dot_f32(_caps: SimdCaps) -> Option<DotF32Fn> {
    None
}

/// The SIMD `f32` kernel of an x86-64 target without SSE: there is none.
///
/// The vector kernels do not exist on a soft-float target — a
/// `#[target_feature(enable = "avx2")]` there is a build error, not a slow
/// kernel — so the answer is `None` and the scalar kernel is selected.
#[cfg(all(target_arch = "x86_64", not(target_feature = "sse")))]
fn simd_dot_f32(_caps: SimdCaps) -> Option<DotF32Fn> {
    None
}

// ---- x86-64 -----------------------------------------------------------------

#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
mod x86 {
    use core::arch::x86_64::*;

    /// The AVX2 int8 dot product.
    ///
    /// The query is split into its positive and negative magnitudes, both
    /// carried as `u8`: `VPMADDUBSW` multiplies the unsigned magnitude by
    /// the signed document byte, and the two halves are subtracted again
    /// in the `i32` domain. The unsigned operand never exceeds 128 and the
    /// signed one never exceeds 127 in magnitude, so the `i16` pair sums
    /// cannot saturate and the result is exact for every `i8` input.
    ///
    /// # Safety
    ///
    /// The caller must have established that the host supports AVX2.
    #[target_feature(enable = "avx2")]
    pub unsafe fn dot_i8_avx2(a: &[i8], b: &[i8]) -> i64 {
        unsafe {
            let n = a.len().min(b.len());
            let zero = _mm256_setzero_si256();
            let ones = _mm256_set1_epi16(1);
            let mut acc0 = _mm256_setzero_si256();
            let mut acc1 = _mm256_setzero_si256();
            let mut i = 0usize;
            while i + 64 <= n {
                let q0 = _mm256_loadu_si256(a.as_ptr().add(i) as *const __m256i);
                let d0 = _mm256_loadu_si256(b.as_ptr().add(i) as *const __m256i);
                let pos0 = _mm256_max_epi8(q0, zero);
                let neg0 = _mm256_and_si256(_mm256_sub_epi8(zero, q0), _mm256_cmpgt_epi8(zero, q0));
                let p16_0 = _mm256_maddubs_epi16(pos0, d0);
                let n16_0 = _mm256_maddubs_epi16(neg0, d0);
                let p32_0 = _mm256_madd_epi16(p16_0, ones);
                let n32_0 = _mm256_madd_epi16(n16_0, ones);
                acc0 = _mm256_add_epi32(acc0, _mm256_sub_epi32(p32_0, n32_0));

                let q1 = _mm256_loadu_si256(a.as_ptr().add(i + 32) as *const __m256i);
                let d1 = _mm256_loadu_si256(b.as_ptr().add(i + 32) as *const __m256i);
                let pos1 = _mm256_max_epi8(q1, zero);
                let neg1 = _mm256_and_si256(_mm256_sub_epi8(zero, q1), _mm256_cmpgt_epi8(zero, q1));
                let p16_1 = _mm256_maddubs_epi16(pos1, d1);
                let n16_1 = _mm256_maddubs_epi16(neg1, d1);
                let p32_1 = _mm256_madd_epi16(p16_1, ones);
                let n32_1 = _mm256_madd_epi16(n16_1, ones);
                acc1 = _mm256_add_epi32(acc1, _mm256_sub_epi32(p32_1, n32_1));
                i += 64;
            }
            let mut acc = _mm256_add_epi32(acc0, acc1);
            while i + 32 <= n {
                let q = _mm256_loadu_si256(a.as_ptr().add(i) as *const __m256i);
                let d = _mm256_loadu_si256(b.as_ptr().add(i) as *const __m256i);
                let pos = _mm256_max_epi8(q, zero);
                let neg = _mm256_and_si256(_mm256_sub_epi8(zero, q), _mm256_cmpgt_epi8(zero, q));
                let p16 = _mm256_maddubs_epi16(pos, d);
                let n16 = _mm256_maddubs_epi16(neg, d);
                let p32 = _mm256_madd_epi16(p16, ones);
                let n32 = _mm256_madd_epi16(n16, ones);
                acc = _mm256_add_epi32(acc, _mm256_sub_epi32(p32, n32));
                i += 32;
            }
            let mut lanes = [0i32; 8];
            _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, acc);
            let mut total: i64 = 0;
            for lane in lanes {
                total += i64::from(lane);
            }
            while i < n {
                total += i64::from(a[i]) * i64::from(b[i]);
                i += 1;
            }
            total
        }
    }

    /// The AVX-512 VNNI int8 dot product.
    ///
    /// `VPDPBUSD` multiplies an unsigned byte by a signed byte and adds
    /// four of those products into an `i32` lane in one instruction. The
    /// query is split into its positive and negative magnitudes exactly as
    /// the AVX2 kernel splits it — `VPDPBUSD`'s first operand is unsigned,
    /// and the codes are not — so the unsigned operand never exceeds 128.
    /// A lane can then reach at most `4 * 128 * 128` a block, which is
    /// exact for every `i8` input up to a dimension of about two million:
    /// the sum is an integer, so the only way to be wrong is to admit more
    /// terms than an `i32` lane holds, and no embedding comes near that.
    ///
    /// # Safety
    ///
    /// The caller must have established that the host supports AVX-512
    /// VNNI, and the AVX-512 state (`avx512f`, `avx512bw`) the loads and
    /// the byte compares need.
    #[target_feature(enable = "avx512f,avx512bw,avx512vnni")]
    pub unsafe fn dot_i8_vnni(a: &[i8], b: &[i8]) -> i64 {
        unsafe {
            let n = a.len().min(b.len());
            let zero = _mm512_setzero_si512();
            let mut pos_acc = zero;
            let mut neg_acc = zero;
            let mut i = 0usize;
            while i + 64 <= n {
                let q = _mm512_loadu_si512(a.as_ptr().add(i) as *const __m512i);
                let d = _mm512_loadu_si512(b.as_ptr().add(i) as *const __m512i);
                // The positive and the negative magnitudes of the query,
                // as u8 bytes. The mask is `0 > q`, and `0 - q` on those
                // lanes is `|q|`; `q = -128` gives 128, which the unsigned
                // operand holds exactly.
                let pos = _mm512_max_epi8(q, zero);
                let neg = _mm512_maskz_sub_epi8(_mm512_cmpgt_epi8_mask(zero, q), zero, q);
                // VPDPBUSD: u8 magnitude x i8 document, four products an
                // i32 lane.
                pos_acc = _mm512_dpbusd_epi32(pos_acc, pos, d);
                neg_acc = _mm512_dpbusd_epi32(neg_acc, neg, d);
                i += 64;
            }
            let mut lanes = [0i32; 16];
            _mm512_storeu_si512(
                lanes.as_mut_ptr() as *mut __m512i,
                _mm512_sub_epi32(pos_acc, neg_acc),
            );
            let mut total: i64 = 0;
            for lane in lanes {
                total += i64::from(lane);
            }
            while i < n {
                total += i64::from(a[i]) * i64::from(b[i]);
                i += 1;
            }
            total
        }
    }

    /// The AVX2 `f32` dot product.
    ///
    /// Eight lanes, no FMA: the kernel is then exactly what the `avx2`
    /// capability alone buys, and a host without FMA3 can still run it.
    ///
    /// # Safety
    ///
    /// The caller must have established that the host supports AVX2.
    #[target_feature(enable = "avx2")]
    pub unsafe fn dot_f32_avx2(a: &[f32], b: &[f32]) -> f32 {
        unsafe {
            let n = a.len().min(b.len());
            let mut acc = _mm256_setzero_ps();
            let mut i = 0usize;
            while i + 8 <= n {
                let x = _mm256_loadu_ps(a.as_ptr().add(i));
                let y = _mm256_loadu_ps(b.as_ptr().add(i));
                let prod = _mm256_mul_ps(x, y);
                acc = _mm256_add_ps(acc, prod);
                i += 8;
            }
            let mut lanes = [0f32; 8];
            _mm256_storeu_ps(lanes.as_mut_ptr(), acc);
            let mut total = 0.0f32;
            for lane in lanes {
                total += lane;
            }
            while i < n {
                total += a[i] * b[i];
                i += 1;
            }
            total
        }
    }

    /// AVX2 nibble-LUT bit-packed Hamming distance (`XOR` + `POPCNT`).
    #[target_feature(enable = "avx2")]
    pub unsafe fn hamming_avx2(a: &[u64], b: &[u64]) -> u32 {
        unsafe {
            let n = a.len().min(b.len());
            let mut acc = _mm256_setzero_si256();
            let low_mask = _mm256_set1_epi8(0x0f);
            let lut = _mm256_setr_epi8(
                0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4, 0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3,
                2, 3, 3, 4,
            );
            let mut i = 0usize;
            while i + 4 <= n {
                let va = _mm256_loadu_si256(a.as_ptr().add(i) as *const __m256i);
                let vb = _mm256_loadu_si256(b.as_ptr().add(i) as *const __m256i);
                let x = _mm256_xor_si256(va, vb);
                let lo = _mm256_and_si256(x, low_mask);
                let hi = _mm256_and_si256(_mm256_srli_epi16(x, 4), low_mask);
                let cnt =
                    _mm256_add_epi8(_mm256_shuffle_epi8(lut, lo), _mm256_shuffle_epi8(lut, hi));
                let sad = _mm256_sad_epu8(cnt, _mm256_setzero_si256());
                acc = _mm256_add_epi64(acc, sad);
                i += 4;
            }
            let mut lanes = [0u64; 4];
            _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, acc);
            let mut total = lanes.iter().sum::<u64>() as u32;
            while i < n {
                total += (a[i] ^ b[i]).count_ones();
                i += 1;
            }
            total
        }
    }

    /// AVX-512 VPOPCNTDQ bit-packed Hamming distance (512-bit + 256-bit VL + scalar tail).
    #[target_feature(enable = "avx512f,avx512vl,avx512vpopcntdq")]
    pub unsafe fn hamming_avx512(a: &[u64], b: &[u64]) -> u32 {
        unsafe {
            let n = a.len().min(b.len());
            let mut acc512 = _mm512_setzero_si512();
            let mut i = 0usize;
            while i + 8 <= n {
                let va = _mm512_loadu_si512(a.as_ptr().add(i) as *const _);
                let vb = _mm512_loadu_si512(b.as_ptr().add(i) as *const _);
                let x = _mm512_xor_si512(va, vb);
                acc512 = _mm512_add_epi64(acc512, _mm512_popcnt_epi64(x));
                i += 8;
            }
            let mut lanes512 = [0u64; 8];
            _mm512_storeu_si512(lanes512.as_mut_ptr() as *mut _, acc512);
            let mut total = lanes512.iter().sum::<u64>() as u32;

            if i + 4 <= n {
                let va = _mm256_loadu_si256(a.as_ptr().add(i) as *const __m256i);
                let vb = _mm256_loadu_si256(b.as_ptr().add(i) as *const __m256i);
                let c = _mm256_popcnt_epi64(_mm256_xor_si256(va, vb));
                let mut lanes256 = [0u64; 4];
                _mm256_storeu_si256(lanes256.as_mut_ptr() as *mut __m256i, c);
                total += lanes256.iter().sum::<u64>() as u32;
                i += 4;
            }

            while i < n {
                total += (a[i] ^ b[i]).count_ones();
                i += 1;
            }
            total
        }
    }

    /// Hardware `POPCNT` bit-packed Hamming distance (`XOR` + `POPCNTQ`).
    #[target_feature(enable = "popcnt")]
    pub unsafe fn hamming_popcnt(a: &[u64], b: &[u64]) -> u32 {
        let n = a.len().min(b.len());
        let mut total = 0u32;
        let mut i = 0usize;
        while i + 4 <= n {
            total += (a[i] ^ b[i]).count_ones()
                + (a[i + 1] ^ b[i + 1]).count_ones()
                + (a[i + 2] ^ b[i + 2]).count_ones()
                + (a[i + 3] ^ b[i + 3]).count_ones();
            i += 4;
        }
        while i < n {
            total += (a[i] ^ b[i]).count_ones();
            i += 1;
        }
        total
    }
}

/// Safe wrapper for the hardware `POPCNT` Hamming kernel.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
pub fn hamming_popcnt_fn(a: &[u64], b: &[u64]) -> u32 {
    // SAFETY: caller selected this via `select_hamming` with `popcnt == true`.
    unsafe { x86::hamming_popcnt(a, b) }
}

/// The AVX2 int8 dot product, selected by capability.
///
/// # Safety
///
/// This function is safe to call only when the host supports AVX2; the
/// selection in [`select_dot`] is what guarantees that.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
pub fn dot_avx2(a: &[i8], b: &[i8], scales: &[f32]) -> i32 {
    // SAFETY: the caller selected this kernel through `select_dot`, which
    // only returns it when `SimdCaps::avx2` is set.
    let acc = unsafe { x86::dot_i8_avx2(a, b) };
    let s0 = scalar::scale_to_q16(scales.first().copied().unwrap_or(1.0));
    let s1 = scalar::scale_to_q16(scales.get(1).copied().unwrap_or(1.0));
    scalar::rescale_q16(acc, s0, s1)
}

/// The raw AVX2 int8 dot product, selected by capability.
///
/// # Safety
///
/// This function is safe to call only when the host supports AVX2; the
/// selection in [`select_dot_raw`] is what guarantees that.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
pub fn dot_raw_avx2(a: &[i8], b: &[i8]) -> i64 {
    // SAFETY: the caller selected this kernel through `select_dot_raw`,
    // which only returns it when `SimdCaps::avx2` is set.
    unsafe { x86::dot_i8_avx2(a, b) }
}

/// The AVX-512 VNNI int8 dot product, selected by capability.
///
/// # Safety
///
/// This function is safe to call only when the host supports AVX-512 VNNI
/// with `avx512f` and `avx512bw`; the selection in [`select_dot`] is what
/// guarantees that.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
pub fn dot_vnni(a: &[i8], b: &[i8], scales: &[f32]) -> i32 {
    // SAFETY: the caller selected this kernel through `select_dot`, which
    // only returns it when `SimdCaps::avx512vnni` is set.
    let acc = unsafe { x86::dot_i8_vnni(a, b) };
    let s0 = scalar::scale_to_q16(scales.first().copied().unwrap_or(1.0));
    let s1 = scalar::scale_to_q16(scales.get(1).copied().unwrap_or(1.0));
    scalar::rescale_q16(acc, s0, s1)
}

/// The raw AVX-512 VNNI int8 dot product, selected by capability.
///
/// # Safety
///
/// This function is safe to call only when the host supports AVX-512 VNNI
/// with `avx512f` and `avx512bw`; the selection in [`select_dot_raw`] is
/// what guarantees that.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
pub fn dot_raw_vnni(a: &[i8], b: &[i8]) -> i64 {
    // SAFETY: the caller selected this kernel through `select_dot_raw`,
    // which only returns it when `SimdCaps::avx512vnni` is set.
    unsafe { x86::dot_i8_vnni(a, b) }
}

/// The AVX2 `f32` dot product, selected by capability.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
pub fn dot_f32_avx2(a: &[f32], b: &[f32]) -> f32 {
    // SAFETY: see `dot_avx2`.
    unsafe { x86::dot_f32_avx2(a, b) }
}

/// Safe wrapper for the AVX2 Hamming kernel (selected via [`select_hamming`]).
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
pub fn hamming_avx2_fn(a: &[u64], b: &[u64]) -> u32 {
    // SAFETY: caller selected this via `select_hamming` with `avx2 == true`.
    unsafe { x86::hamming_avx2(a, b) }
}

/// Safe wrapper for the AVX-512 VPOPCNTDQ Hamming kernel (selected via [`select_hamming`]).
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
pub fn hamming_avx512_fn(a: &[u64], b: &[u64]) -> u32 {
    // SAFETY: caller selected this via `select_hamming` with `avx512vpopcntdq == true`.
    unsafe { x86::hamming_avx512(a, b) }
}

// ---- aarch64 ----------------------------------------------------------------

#[cfg(target_arch = "aarch64")]
mod neon {
    use core::arch::aarch64::*;

    /// The NEON `SDOT` int8 dot product.
    ///
    /// `SDOT` multiplies signed bytes and sums every group of four into
    /// an `i32` lane, so the whole kernel is exact for every `i8` input.
    ///
    /// # Safety
    ///
    /// The caller must have established that the host supports the
    /// `dotprod` extension.
    ///
    /// The `incompatible_msrv` lint is allowed here on purpose: the
    /// intrinsic is newer than the floor the crate promises, and the
    /// build script only compiles this function when the toolchain has
    /// it. The floor builds the other variant and never sees this line.
    #[cfg(rgy_has_sdot)]
    #[allow(clippy::incompatible_msrv)]
    #[target_feature(enable = "dotprod")]
    pub unsafe fn dot_i8_sdot(a: &[i8], b: &[i8]) -> i64 {
        unsafe {
            let n = a.len().min(b.len());
            let mut acc = vdupq_n_s32(0);
            let mut i = 0usize;
            while i + 16 <= n {
                let q = vld1q_s8(a.as_ptr().add(i));
                let d = vld1q_s8(b.as_ptr().add(i));
                acc = vdotq_s32(acc, q, d);
                i += 16;
            }
            let mut lanes = [0i32; 4];
            vst1q_s32(lanes.as_mut_ptr(), acc);
            let mut total: i64 = 0;
            for lane in lanes {
                total += i64::from(lane);
            }
            while i < n {
                total += i64::from(a[i]) * i64::from(b[i]);
                i += 1;
            }
            total
        }
    }

    /// The NEON `SDOT` int8 dot product, on a toolchain that predates the
    /// intrinsic.
    ///
    /// The `SDOT` intrinsic stabilised in Rust 1.98 and the floor this
    /// tree promises is 1.94, so on the floor the kernel is the
    /// widening-multiply one: the same arithmetic, the same exactness,
    /// fewer instructions per cycle.
    ///
    /// # Safety
    ///
    /// The caller must have established that the host supports the
    /// `dotprod` extension.
    #[cfg(not(rgy_has_sdot))]
    #[target_feature(enable = "dotprod")]
    pub unsafe fn dot_i8_sdot(a: &[i8], b: &[i8]) -> i64 {
        unsafe { dot_i8_neon(a, b) }
    }

    /// The NEON int8 dot product without `SDOT`.
    ///
    /// `SMULL` is a signed multiply: it widens both operands to `i16` and
    /// takes the product there, so there is nothing to split — every
    /// product of two bytes fits in an `i16`, whatever the signs.
    /// `SADALP` (`VPADAL`) then adds each neighbouring pair of products and
    /// accumulates the pair into an `i32` lane.
    ///
    /// There is no split here on purpose. The first version of this kernel
    /// split the query the way the x86 kernels do, into `max(q, 0)` and
    /// `min(q, 0)`, and subtracted the second half from the first — the x86
    /// convention, where the negative half is carried as an unsigned
    /// magnitude. `VMIN` returns the negative value itself, not its
    /// magnitude, so the subtraction flipped the sign of every negative
    /// term of the query, and an index built with it answered close to
    /// random. Nothing caught it: a host that has `dotprod` never selects
    /// this kernel through the measured word, so the oracle comparison on
    /// such a host exercised `SDOT` alone. The signed multiply leaves no
    /// convention to remember, and the empty word is held to the oracle too
    /// (`the_kernel_of_the_empty_word_agrees_with_the_oracle_exactly`).
    ///
    /// An `i32` lane receives four products for every sixteen bytes, so the
    /// sum is exact up to a dimension of about half a million.
    ///
    /// # Safety
    ///
    /// The caller must have established that the host supports NEON, which
    /// every aarch64 target does.
    #[target_feature(enable = "neon")]
    pub unsafe fn dot_i8_neon(a: &[i8], b: &[i8]) -> i64 {
        unsafe {
            let n = a.len().min(b.len());
            let mut acc = vdupq_n_s32(0);
            let mut i = 0usize;
            while i + 16 <= n {
                let q = vld1q_s8(a.as_ptr().add(i));
                let d = vld1q_s8(b.as_ptr().add(i));
                acc = vpadalq_s16(acc, vmull_s8(vget_low_s8(q), vget_low_s8(d)));
                acc = vpadalq_s16(acc, vmull_high_s8(q, d));
                i += 16;
            }
            let mut lanes = [0i32; 4];
            vst1q_s32(lanes.as_mut_ptr(), acc);
            let mut total: i64 = 0;
            for lane in lanes {
                total += i64::from(lane);
            }
            while i < n {
                total += i64::from(a[i]) * i64::from(b[i]);
                i += 1;
            }
            total
        }
    }

    /// The NEON `f32` dot product.
    ///
    /// # Safety
    ///
    /// The caller must have established that the host supports NEON.
    #[target_feature(enable = "neon")]
    pub unsafe fn dot_f32_neon(a: &[f32], b: &[f32]) -> f32 {
        unsafe {
            let n = a.len().min(b.len());
            let mut acc = vdupq_n_f32(0.0);
            let mut i = 0usize;
            while i + 4 <= n {
                let x = vld1q_f32(a.as_ptr().add(i));
                let y = vld1q_f32(b.as_ptr().add(i));
                acc = vmlaq_f32(acc, x, y);
                i += 4;
            }
            let mut lanes = [0f32; 4];
            vst1q_f32(lanes.as_mut_ptr(), acc);
            let mut total = 0.0f32;
            for lane in lanes {
                total += lane;
            }
            while i < n {
                total += a[i] * b[i];
                i += 1;
            }
            total
        }
    }
}

/// The NEON `SDOT` int8 dot product, selected by capability.
#[cfg(target_arch = "aarch64")]
pub fn dot_neon_sdot(a: &[i8], b: &[i8], scales: &[f32]) -> i32 {
    // SAFETY: the caller selected this kernel through `select_dot`, which
    // only returns it when `SimdCaps::neon_sdot` is set.
    let acc = unsafe { neon::dot_i8_sdot(a, b) };
    let s0 = scalar::scale_to_q16(scales.first().copied().unwrap_or(1.0));
    let s1 = scalar::scale_to_q16(scales.get(1).copied().unwrap_or(1.0));
    scalar::rescale_q16(acc, s0, s1)
}

/// The NEON int8 dot product without `SDOT`, selected by capability.
#[cfg(target_arch = "aarch64")]
pub fn dot_neon(a: &[i8], b: &[i8], scales: &[f32]) -> i32 {
    // SAFETY: NEON is mandatory on aarch64.
    let acc = unsafe { neon::dot_i8_neon(a, b) };
    let s0 = scalar::scale_to_q16(scales.first().copied().unwrap_or(1.0));
    let s1 = scalar::scale_to_q16(scales.get(1).copied().unwrap_or(1.0));
    scalar::rescale_q16(acc, s0, s1)
}

/// The raw NEON `SDOT` int8 dot product, selected by capability.
///
/// # Safety
///
/// This function is safe to call only when the host supports the
/// `dotprod` extension; the selection in [`select_dot_raw`] is what
/// guarantees that.
#[cfg(target_arch = "aarch64")]
pub fn dot_raw_neon_sdot(a: &[i8], b: &[i8]) -> i64 {
    // SAFETY: the caller selected this kernel through `select_dot_raw`,
    // which only returns it when `SimdCaps::neon_sdot` is set.
    unsafe { neon::dot_i8_sdot(a, b) }
}

/// The raw NEON int8 dot product without `SDOT`, selected by capability.
///
/// # Safety
///
/// NEON is mandatory on aarch64, so this is safe on every host this
/// function is compiled for; it is a plain wrapper so the two front doors
/// take the same shape.
#[cfg(target_arch = "aarch64")]
pub fn dot_raw_neon(a: &[i8], b: &[i8]) -> i64 {
    // SAFETY: NEON is mandatory on aarch64.
    unsafe { neon::dot_i8_neon(a, b) }
}

/// The NEON `f32` dot product, selected by capability.
#[cfg(target_arch = "aarch64")]
pub fn dot_f32_neon(a: &[f32], b: &[f32]) -> f32 {
    // SAFETY: NEON is mandatory on aarch64.
    unsafe { neon::dot_f32_neon(a, b) }
}

// ---- late interaction --------------------------------------------------------

/// The ColBERT late-interaction score: `sum_i max_j (q_i . d_j)`.
///
/// The query is a row of `n_query` token vectors and the document a row of
/// `n_doc` token vectors, both `dim` wide. For every query token the
/// kernel takes the best matching document token and adds it up.
///
/// The dot products reuse the selected kernel, so the late-interaction
/// score is computed in the same arithmetic as the ordinary one.
pub fn maxsim_f32_with(
    dot: DotF32Fn,
    query: &[f32],
    n_query: usize,
    doc: &[f32],
    n_doc: usize,
    dim: usize,
) -> f32 {
    if dim == 0 || n_query == 0 || n_doc == 0 {
        return 0.0;
    }
    let mut total = 0.0f32;
    for qi in 0..n_query {
        let q = &query[qi * dim..(qi + 1) * dim];
        let mut best = f32::NEG_INFINITY;
        for di in 0..n_doc {
            let d = &doc[di * dim..(di + 1) * dim];
            let s = dot(q, d);
            if s > best {
                best = s;
            }
        }
        total += best;
    }
    total
}

/// The ColBERT late-interaction score with the scalar kernel.
pub fn maxsim_f32(query: &[f32], n_query: usize, doc: &[f32], n_doc: usize, dim: usize) -> f32 {
    maxsim_f32_with(dot_f32_scalar, query, n_query, doc, n_doc, dim)
}

fn raw_for_dot(dot: DotFn) -> Option<RawDotFn> {
    if core::ptr::fn_addr_eq(dot, dot_i8_scalar as DotFn) {
        return Some(scalar::dot_i8);
    }
    #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
    {
        if core::ptr::fn_addr_eq(dot, dot_avx2 as DotFn) {
            return Some(dot_raw_avx2);
        }
        if core::ptr::fn_addr_eq(dot, dot_vnni as DotFn) {
            return Some(dot_raw_vnni);
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if core::ptr::fn_addr_eq(dot, dot_neon as DotFn) {
            return Some(dot_raw_neon);
        }
        if core::ptr::fn_addr_eq(dot, dot_neon_sdot as DotFn) {
            return Some(dot_raw_neon_sdot);
        }
    }
    None
}

/// The ColBERT late-interaction score over int8 codes.
///
/// The score is the sum of the per-query-token maxima, in Q16.16.
pub fn maxsim_i8_with(
    dot: DotFn,
    query: &[i8],
    n_query: usize,
    doc: &[i8],
    n_doc: usize,
    dim: usize,
    scales: &[f32],
) -> i32 {
    if dim == 0 || n_query == 0 || n_doc == 0 {
        return 0;
    }
    let s0 = scalar::scale_to_q16(scales.first().copied().unwrap_or(1.0));
    let s1 = scalar::scale_to_q16(scales.get(1).copied().unwrap_or(1.0));
    if s0 > 0
        && s1 > 0
        && let Some(raw_dot) = raw_for_dot(dot)
    {
        let mut total: i64 = 0;
        for qi in 0..n_query {
            let q = &query[qi * dim..(qi + 1) * dim];
            let mut best = i64::MIN;
            for di in 0..n_doc {
                let d = &doc[di * dim..(di + 1) * dim];
                let raw = raw_dot(q, d);
                if raw > best {
                    best = raw;
                }
            }
            total += i64::from(scalar::rescale_q16(best, s0, s1));
        }
        return total.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    }

    let mut total: i64 = 0;
    for qi in 0..n_query {
        let q = &query[qi * dim..(qi + 1) * dim];
        let mut best = i32::MIN;
        for di in 0..n_doc {
            let d = &doc[di * dim..(di + 1) * dim];
            let s = dot(q, d, scales);
            if s > best {
                best = s;
            }
        }
        total += i64::from(best);
    }
    total.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// The ColBERT late-interaction score over int8 codes, with the scalar
/// kernel.
pub fn maxsim_i8(
    query: &[i8],
    n_query: usize,
    doc: &[i8],
    n_doc: usize,
    dim: usize,
    scales: &[f32],
) -> i32 {
    maxsim_i8_with(dot_i8_scalar, query, n_query, doc, n_doc, dim, scales)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic xorshift: the tests must not depend on an entropy
    /// source.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn next_i8(&mut self) -> i8 {
            let v = (self.next_u64() % 255) as i32; // 0 ..= 254
            (v - 127) as i8
        }

        fn next_f32(&mut self) -> f32 {
            let v = self.next_u64() >> 40; // 24 bits
            (v as f32 / 8_388_608.0) - 1.0
        }
    }

    /// The capabilities of the host, as MEASURED.
    ///
    /// The detection here is the standard library's, and it is test-only:
    /// in the crate the platform adapter owns the detection and hands the
    /// word in (see the module docs). A test cannot ask for a kernel the
    /// machine does not have — calling one is a SIGILL, and a test that
    /// dies of it says nothing about the kernel — so the word has to be
    /// measured rather than assumed from the target triple.
    #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
    fn host_caps() -> SimdCaps {
        // One place asks the CPU: `SimdCaps::detect`, which is also what the
        // product calls. A test that measured the host its own way would be
        // a second answer to the same question.
        SimdCaps::detect()
    }

    /// The capabilities of the host, as MEASURED.
    #[cfg(target_arch = "aarch64")]
    fn host_caps() -> SimdCaps {
        SimdCaps::detect()
    }

    /// The capabilities of the host, as MEASURED.
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    fn host_caps() -> SimdCaps {
        SimdCaps::NONE
    }

    /// The scalar kernel is always selectable: the forced door hands it out
    /// whatever the capability word says, on every target.
    ///
    /// Which door is asserted matters. On aarch64 the *unforced* empty word
    /// selects the NEON kernel — NEON is mandatory there — so an assertion
    /// that `select_dot(SimdCaps::NONE)` is the scalar kernel is true on
    /// x86-64 and false by design on aarch64; where the empty word IS the
    /// scalar kernel, `the_capability_word_decides_the_kernel` says so.
    #[test]
    fn the_scalar_kernel_is_always_selectable() {
        for caps in [SimdCaps::NONE, host_caps()] {
            assert!(
                core::ptr::eq(
                    select_dot_forced(caps, true) as *const (),
                    dot_i8_scalar as *const ()
                ),
                "the forced door did not hand out the scalar kernel for {caps:?}"
            );
            assert!(
                core::ptr::eq(
                    select_dot_raw_forced(caps, true) as *const (),
                    scalar::dot_i8 as *const ()
                ),
                "the forced raw door did not hand out the scalar kernel for {caps:?}"
            );
        }
    }

    /// The capability word decides the kernel, and VNNI wins when the host
    /// has it: the decision is compared by pointer, so this test never
    /// *executes* a kernel the machine might not have.
    #[test]
    fn the_capability_word_decides_the_kernel() {
        #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
        {
            // The empty word is the scalar kernel: x86-64 has no vector
            // instruction every host is guaranteed to have.
            assert!(core::ptr::eq(
                select_dot_raw(SimdCaps::NONE) as *const (),
                scalar::dot_i8 as *const ()
            ));
            assert!(core::ptr::eq(
                select_dot(SimdCaps::NONE) as *const (),
                dot_i8_scalar as *const ()
            ));
            let avx2 = SimdCaps {
                avx2: true,
                ..SimdCaps::NONE
            };
            assert!(core::ptr::eq(
                select_dot_raw(avx2) as *const (),
                dot_raw_avx2 as *const ()
            ));
            let vnni = SimdCaps {
                avx512vnni: true,
                ..SimdCaps::NONE
            };
            assert!(core::ptr::eq(
                select_dot_raw(vnni) as *const (),
                dot_raw_vnni as *const ()
            ));
            assert!(core::ptr::eq(
                select_dot(vnni) as *const (),
                dot_vnni as *const ()
            ));
            // A host with both gets VNNI, not AVX2.
            let both = SimdCaps {
                avx2: true,
                avx512vnni: true,
                ..SimdCaps::NONE
            };
            assert!(core::ptr::eq(
                select_dot_raw(both) as *const (),
                dot_raw_vnni as *const ()
            ));
            // And the two front doors are the same decision.
            assert!(core::ptr::eq(
                select_dot(both) as *const (),
                dot_vnni as *const ()
            ));
        }
        #[cfg(target_arch = "aarch64")]
        {
            let sdot = SimdCaps {
                neon_sdot: true,
                ..SimdCaps::NONE
            };
            assert!(core::ptr::eq(
                select_dot_raw(sdot) as *const (),
                dot_raw_neon_sdot as *const ()
            ));
            assert!(core::ptr::eq(
                select_dot_raw(SimdCaps::NONE) as *const (),
                dot_raw_neon as *const ()
            ));
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            // No vector kernel exists on this target at all: every word,
            // the empty one included, is the scalar kernel.
            assert!(core::ptr::eq(
                select_dot_raw(SimdCaps::NONE) as *const (),
                scalar::dot_i8 as *const ()
            ));
            assert!(core::ptr::eq(
                select_dot(SimdCaps::NONE) as *const (),
                dot_i8_scalar as *const ()
            ));
        }
    }

    /// The VNNI kernel, when the host has it, is the one selected and it
    /// agrees with the oracle exactly. On a host without it the test says
    /// so and stops: a silent skip would read as a pass.
    ///
    /// The kernel exists only on x86-64 with SSE, so the body is gated with
    /// it: a test that named `dot_vnni` on a target that has no such symbol
    /// would not compile at all, which is what a `cargo check` without
    /// `--all-targets` does not catch.
    #[test]
    #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
    fn the_vnni_kernel_is_chosen_and_exact_on_a_host_that_has_it() {
        let caps = host_caps();
        if !caps.avx512vnni {
            std::println!("the host has no AVX-512 VNNI: the scalar kernel is what runs here");
            return;
        }
        let dot = select_dot(caps);
        let raw = select_dot_raw(caps);
        assert!(
            core::ptr::eq(dot as *const (), dot_vnni as *const ()),
            "the host has VNNI and the selection did not take it"
        );
        assert!(
            core::ptr::eq(raw as *const (), dot_raw_vnni as *const ()),
            "the host has VNNI and the raw selection did not take it"
        );
        let scales = [1.0f32 / 127.0, 1.0f32 / 127.0];
        let mut rng = Rng(0x0076_6e6e_6900_0001);
        for len in 0..=520usize {
            // The extremes of the code range, on both sides: these are the
            // products a narrower accumulator would saturate on. The raw
            // dot is compared as well as the dequantised one, because the
            // rescale could hide a small divergence behind its shift.
            let mut a: alloc::vec::Vec<i8> = (0..len)
                .map(|i| if i % 2 == 0 { 127 } else { -127 })
                .collect();
            let mut b: alloc::vec::Vec<i8> = (0..len)
                .map(|i| if i % 3 == 0 { -127 } else { 127 })
                .collect();
            for i in 0..len {
                if i % 7 == 0 {
                    a[i] = rng.next_i8();
                    b[i] = rng.next_i8();
                }
            }
            // `-128` is outside the code range the quantiser emits, and it
            // is the value the unsigned magnitude turns into 128: the one
            // case a sign-and-magnitude kernel has to get right.
            if len > 0 {
                a[len / 2] = -128;
                b[len / 2] = -128;
            }
            assert_eq!(
                raw(&a, &b),
                scalar::dot_i8(&a, &b),
                "the VNNI raw dot diverged at len={len}"
            );
            assert_eq!(
                dot(&a, &b, &scales),
                dot_i8_scalar(&a, &b, &scales),
                "the VNNI kernel diverged at len={len}"
            );
        }
    }

    /// The same test on a target that has no AVX-512 VNNI kernel to choose:
    /// it says so and stops, because a silent skip would read as a pass.
    #[test]
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse")))]
    fn the_vnni_kernel_is_chosen_and_exact_on_a_host_that_has_it() {
        std::println!("this target has no AVX-512 VNNI kernel: there is nothing to choose");
    }

    /// Hold a selected pair of int8 kernels to the scalar oracle, exactly.
    ///
    /// Every length up to 512 and every alignment a cache line allows, on
    /// padded buffers so the alignment of the data itself varies. Both
    /// doors are compared: the dequantised one, and the raw integer the
    /// index does its own rescaling from.
    ///
    /// A pair that IS the scalar kernel has nothing to compare, and says so
    /// rather than passing silently.
    fn assert_kernel_is_exact(dot: DotFn, raw: RawDotFn, what: &str) {
        // Both doors against the oracle, for one pair of rows.
        fn pair_is_exact(
            dot: DotFn,
            raw: RawDotFn,
            av: &[i8],
            bv: &[i8],
            scales: &[f32; 2],
            where_: &str,
        ) {
            assert_eq!(
                dot(av, bv, scales),
                dot_i8_scalar(av, bv, scales),
                "{where_}: the kernel diverged"
            );
            // The raw door is the same kernel's integer: the index does
            // its own rescaling from this, so it has to be exact as well,
            // not merely the same as the rescale.
            assert_eq!(
                raw(av, bv),
                scalar::dot_i8(av, bv),
                "{where_}: the raw kernel diverged"
            );
        }

        if core::ptr::eq(raw as *const (), scalar::dot_i8 as *const ()) {
            std::println!("{what}: the scalar kernel is the oracle, nothing to compare");
            return;
        }
        let scales = [1.0f32 / 127.0, 1.0f32 / 127.0];
        let mut rng = Rng(0x5eed_1234_5678_9abc);
        for len in 1..=512usize {
            for align in 0..64usize {
                // A padded buffer, so the alignment of the data varies.
                let mut a = alloc::vec![0i8; len + 64];
                let mut b = alloc::vec![0i8; len + 64];
                for i in 0..len {
                    a[align + i] = rng.next_i8();
                    b[align + i] = rng.next_i8();
                }
                let at = format!("{what}: len={len} align={align}");
                pair_is_exact(
                    dot,
                    raw,
                    &a[align..align + len],
                    &b[align..align + len],
                    &scales,
                    &at,
                );

                // `-128` is outside the code range the quantiser emits, and
                // it is the one value whose magnitude is 128: the case a
                // sign-and-magnitude kernel has to get right, and one a
                // signed widening multiply must not wrap.
                let last = align + len - 1;
                a[align] = -128;
                a[last] = -128;
                b[align] = -128;
                b[last] = 127;
                pair_is_exact(
                    dot,
                    raw,
                    &a[align..align + len],
                    &b[align..align + len],
                    &scales,
                    &format!("{at}, with -128 at both ends"),
                );
            }
        }
    }

    #[test]
    fn the_int8_simd_kernels_agree_with_the_scalar_oracle_exactly() {
        let caps = host_caps();
        assert_kernel_is_exact(
            select_dot(caps),
            select_dot_raw(caps),
            "the kernel of the measured host",
        );
    }

    /// The kernel the EMPTY capability word selects agrees with the oracle
    /// too, on its own.
    ///
    /// This is the comparison the measured word cannot make on aarch64: a
    /// host with `dotprod` selects `SDOT` through the measured word, so the
    /// widening kernel — what [`Hnsw::new`](crate::hnsw::Hnsw::new) runs
    /// there, and what an index read back from its image runs until it is
    /// told otherwise — is selected by no word that host ever measures. The
    /// first widening kernel flipped the sign of every negative term of the
    /// query, and two CI runners on two operating systems failed five tests
    /// on it while every oracle comparison on them passed.
    #[test]
    fn the_kernel_of_the_empty_word_agrees_with_the_oracle_exactly() {
        let caps = SimdCaps::NONE;
        assert_kernel_is_exact(
            select_dot(caps),
            select_dot_raw(caps),
            "the kernel of the empty word",
        );
    }

    #[test]
    fn the_f32_simd_kernels_agree_with_the_scalar_oracle() {
        let caps = host_caps();
        let dot = select_dot_f32(caps);
        if core::ptr::eq(dot as *const (), dot_f32_scalar as *const ()) {
            return;
        }
        let mut rng = Rng(0xfeed_0bad_f00d_0001);
        let mut worst = 0.0f32;
        for len in 1..=512usize {
            for align in 0..64usize {
                let mut a = alloc::vec![0f32; len + 64];
                let mut b = alloc::vec![0f32; len + 64];
                for i in 0..len {
                    a[align + i] = rng.next_f32();
                    b[align + i] = rng.next_f32();
                }
                let av = &a[align..align + len];
                let bv = &b[align..align + len];
                let simd = dot(av, bv);
                let scalar = dot_f32_scalar(av, bv);
                worst = worst.max((simd - scalar).abs());
            }
        }
        assert!(worst <= 1e-4, "worst f32 divergence was {worst}");
    }

    #[test]
    fn maxsim_matches_the_naive_definition() {
        let dim = 4;
        let query = [1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        let doc = [0.5f32, 0.0, 0.0, 0.0, 0.0, 0.25, 0.0, 0.0];
        // q0 = (1,0,0,0) against d0 = (0.5,0,0,0) and d1 = (0,0.25,0,0):
        // max = 0.5. q1 = (0,1,0,0) against both: max = 0.25.
        let got = maxsim_f32(&query, 2, &doc, 2, dim);
        assert!((got - 0.75).abs() < 1e-6, "got {got}");
    }

    #[test]
    fn simd_hamming_kernels_match_scalar_oracle_across_lengths() {
        let caps = host_caps();
        let selected = select_hamming(caps);
        let forced = select_hamming_forced(caps, true);
        assert!(core::ptr::eq(
            forced as *const (),
            hamming_scalar as *const ()
        ));

        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for words in 0..=65usize {
            let a: alloc::vec::Vec<u64> = (0..words).map(|_| rng.next_u64()).collect();
            let b: alloc::vec::Vec<u64> = (0..words).map(|_| rng.next_u64()).collect();
            let oracle = hamming_scalar(&a, &b);
            assert_eq!(
                selected(&a, &b),
                oracle,
                "selected mismatch at words={words}"
            );
            #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
            {
                if caps.avx2 {
                    assert_eq!(
                        hamming_avx2_fn(&a, &b),
                        oracle,
                        "avx2 mismatch at words={words}"
                    );
                }
                if caps.avx512vpopcntdq {
                    assert_eq!(
                        hamming_avx512_fn(&a, &b),
                        oracle,
                        "avx512 mismatch at words={words}"
                    );
                }
            }
        }
    }
}
