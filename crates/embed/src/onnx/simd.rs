// SPDX-License-Identifier: AGPL-3.0-only

//! Clean-room `#![no_std]` SIMD GEMM and quantized `MatMulInteger` kernels.
//!
//! Uses runtime CPU dispatch (`AVX-512F`, `AVX-512 VNNI`, `AVX2+FMA`,
//! `aarch64` NEON, and scalar fallback) and parallelizes large multi-row
//! matrix multiplications across [`rgy_par::for_each_owned`].

use core::cmp;

use super::math::f16_to_f32;

/// Detect whether x86 AVX-512F is available at runtime.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
#[inline]
fn has_avx512f() -> bool {
    #[cfg(feature = "std")]
    {
        std::arch::is_x86_feature_detected!("avx512f")
    }
    #[cfg(not(feature = "std"))]
    {
        cfg!(target_feature = "avx512f")
    }
}

/// Detect whether x86 AVX2 + FMA are available at runtime.
#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
#[inline]
fn has_avx2_fma() -> bool {
    #[cfg(feature = "std")]
    {
        std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
    }
    #[cfg(not(feature = "std"))]
    {
        cfg!(all(target_feature = "avx2", target_feature = "fma"))
    }
}

/// Detect whether x86 AVX-512 VNNI (+ F + BW) is available at runtime.
#[inline]
fn has_avx512_vnni() -> bool {
    #[cfg(all(feature = "std", target_arch = "x86_64", target_feature = "sse"))]
    {
        std::arch::is_x86_feature_detected!("avx512vnni")
            && std::arch::is_x86_feature_detected!("avx512f")
            && std::arch::is_x86_feature_detected!("avx512bw")
    }
    #[cfg(not(all(feature = "std", target_arch = "x86_64", target_feature = "sse")))]
    {
        cfg!(all(
            target_arch = "x86_64",
            target_feature = "avx512vnni",
            target_feature = "avx512f",
            target_feature = "avx512bw"
        ))
    }
}

/// Detect whether x86 AVX2 (integer ops) is available at runtime.
#[inline]
fn has_avx2() -> bool {
    #[cfg(all(feature = "std", target_arch = "x86_64", target_feature = "sse"))]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(all(feature = "std", target_arch = "x86_64", target_feature = "sse")))]
    {
        cfg!(all(target_arch = "x86_64", target_feature = "avx2"))
    }
}

/// Multiply `A[M, K]` by pre-transposed `B_t[N, K]`, writing `C[M, N]`.
///
/// Row-major contiguous dot products keep caches warm and avoid gather loads.
pub fn gemm_f32_nt(m: usize, n: usize, k: usize, a: &[f32], b_t: &[f32], out: &mut [f32]) {
    debug_assert_eq!(a.len(), m * k);
    debug_assert_eq!(b_t.len(), n * k);
    debug_assert_eq!(out.len(), m * n);
    if m == 0 || n == 0 {
        return;
    }
    if k == 0 {
        out.fill(0.0);
        return;
    }

    let work = m.saturating_mul(n).saturating_mul(k);
    let workers = rgy_par::workers();
    if workers > 1 && work >= 65_536 && m >= 4 {
        let rows_per = cmp::max(1, m.div_ceil(workers * 2));
        let pieces = rgy_par::split_mut(out, rows_per * n);
        rgy_par::for_each_owned(pieces, |pi, dst| {
            let r0 = pi * rows_per;
            let rm = dst.len() / n;
            gemm_f32_nt_single(rm, n, k, &a[r0 * k..(r0 + rm) * k], b_t, dst);
        });
    } else {
        gemm_f32_nt_single(m, n, k, a, b_t, out);
    }
}

fn gemm_f32_nt_single(m: usize, n: usize, k: usize, a: &[f32], b_t: &[f32], out: &mut [f32]) {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
    {
        if has_avx512f() {
            // SAFETY: runtime feature check verified AVX-512F support.
            unsafe {
                gemm_f32_nt_avx512(m, n, k, a, b_t, out);
            }
            return;
        }
        if has_avx2_fma() {
            // SAFETY: runtime feature check verified AVX2 + FMA support.
            unsafe {
                gemm_f32_nt_avx2(m, n, k, a, b_t, out);
            }
            return;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        // SAFETY: `target_feature = "neon"` guarantees NEON instructions are available.
        unsafe {
            gemm_f32_nt_neon(m, n, k, a, b_t, out);
        }
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    {
        gemm_f32_nt_scalar(m, n, k, a, b_t, out);
    }
}

#[allow(dead_code)]
fn gemm_f32_nt_scalar(m: usize, n: usize, k: usize, a: &[f32], b_t: &[f32], out: &mut [f32]) {
    for r in 0..m {
        let ar = &a[r * k..(r + 1) * k];
        let cr = &mut out[r * n..(r + 1) * n];
        for (col, dst) in cr.iter_mut().enumerate() {
            let bc = &b_t[col * k..(col + 1) * k];
            *dst = dot_f32_scalar(ar, bc);
        }
    }
}

#[allow(dead_code)]
#[inline]
fn dot_f32_scalar(a: &[f32], b: &[f32]) -> f32 {
    let mut s0 = 0.0f32;
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    let mut s3 = 0.0f32;
    let mut i = 0usize;
    let n = a.len().min(b.len());
    while i + 4 <= n {
        s0 += a[i] * b[i];
        s1 += a[i + 1] * b[i + 1];
        s2 += a[i + 2] * b[i + 2];
        s3 += a[i + 3] * b[i + 3];
        i += 4;
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    while i < n {
        sum += a[i] * b[i];
        i += 1;
    }
    sum
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
#[target_feature(enable = "avx2,fma")]
unsafe fn dot_f32_avx2(a: &[f32], b: &[f32]) -> f32 {
    use core::arch::x86_64::*;
    let n = a.len().min(b.len());
    let ap = a.as_ptr();
    let bp = b.as_ptr();
    unsafe {
        let mut acc0 = _mm256_setzero_ps();
        let mut acc1 = _mm256_setzero_ps();
        let mut i = 0usize;
        while i + 16 <= n {
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add(i)), _mm256_loadu_ps(bp.add(i)), acc0);
            acc1 = _mm256_fmadd_ps(
                _mm256_loadu_ps(ap.add(i + 8)),
                _mm256_loadu_ps(bp.add(i + 8)),
                acc1,
            );
            i += 16;
        }
        acc0 = _mm256_add_ps(acc0, acc1);
        while i + 8 <= n {
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add(i)), _mm256_loadu_ps(bp.add(i)), acc0);
            i += 8;
        }
        let hi = _mm256_extractf128_ps::<1>(acc0);
        let lo = _mm256_castps256_ps128(acc0);
        let s128 = _mm_add_ps(lo, hi);
        let shuf = _mm_movehdup_ps(s128);
        let sums = _mm_add_ps(s128, shuf);
        let shuf2 = _mm_movehl_ps(sums, sums);
        let mut sum = _mm_cvtss_f32(_mm_add_ss(sums, shuf2));
        while i < n {
            sum += *ap.add(i) * *bp.add(i);
            i += 1;
        }
        sum
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
#[target_feature(enable = "avx2,fma")]
unsafe fn gemm_f32_nt_avx2(m: usize, n: usize, k: usize, a: &[f32], b_t: &[f32], out: &mut [f32]) {
    use core::arch::x86_64::*;
    let ap = a.as_ptr();
    let bp = b_t.as_ptr();
    unsafe {
        for r in 0..m {
            let ar = ap.add(r * k);
            let cr = &mut out[r * n..(r + 1) * n];
            let mut c = 0usize;
            while c + 4 <= n {
                let b0 = bp.add(c * k);
                let b1 = bp.add((c + 1) * k);
                let b2 = bp.add((c + 2) * k);
                let b3 = bp.add((c + 3) * k);
                let mut a0 = _mm256_setzero_ps();
                let mut a1 = _mm256_setzero_ps();
                let mut a2 = _mm256_setzero_ps();
                let mut a3 = _mm256_setzero_ps();
                let mut i = 0usize;
                while i + 8 <= k {
                    let av = _mm256_loadu_ps(ar.add(i));
                    a0 = _mm256_fmadd_ps(av, _mm256_loadu_ps(b0.add(i)), a0);
                    a1 = _mm256_fmadd_ps(av, _mm256_loadu_ps(b1.add(i)), a1);
                    a2 = _mm256_fmadd_ps(av, _mm256_loadu_ps(b2.add(i)), a2);
                    a3 = _mm256_fmadd_ps(av, _mm256_loadu_ps(b3.add(i)), a3);
                    i += 8;
                }
                let hsum = |v: __m256| -> f32 {
                    let s128 = _mm_add_ps(_mm256_castps256_ps128(v), _mm256_extractf128_ps::<1>(v));
                    let s64 = _mm_add_ps(s128, _mm_movehdup_ps(s128));
                    _mm_cvtss_f32(_mm_add_ss(s64, _mm_movehl_ps(s64, s64)))
                };
                let mut s0 = hsum(a0);
                let mut s1 = hsum(a1);
                let mut s2 = hsum(a2);
                let mut s3 = hsum(a3);
                while i < k {
                    let av = *ar.add(i);
                    s0 += av * *b0.add(i);
                    s1 += av * *b1.add(i);
                    s2 += av * *b2.add(i);
                    s3 += av * *b3.add(i);
                    i += 1;
                }
                cr[c] = s0;
                cr[c + 1] = s1;
                cr[c + 2] = s2;
                cr[c + 3] = s3;
                c += 4;
            }
            while c < n {
                cr[c] = dot_f32_avx2(&a[r * k..(r + 1) * k], &b_t[c * k..(c + 1) * k]);
                c += 1;
            }
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
#[target_feature(enable = "avx512f")]
unsafe fn gemm_f32_nt_avx512(
    m: usize,
    n: usize,
    k: usize,
    a: &[f32],
    b_t: &[f32],
    out: &mut [f32],
) {
    use core::arch::x86_64::*;
    let ap = a.as_ptr();
    let bp = b_t.as_ptr();
    unsafe {
        for r in 0..m {
            let ar = ap.add(r * k);
            let cr = &mut out[r * n..(r + 1) * n];
            let mut c = 0usize;
            while c + 4 <= n {
                let b0 = bp.add(c * k);
                let b1 = bp.add((c + 1) * k);
                let b2 = bp.add((c + 2) * k);
                let b3 = bp.add((c + 3) * k);
                let mut a0 = _mm512_setzero_ps();
                let mut a1 = _mm512_setzero_ps();
                let mut a2 = _mm512_setzero_ps();
                let mut a3 = _mm512_setzero_ps();
                let mut i = 0usize;
                while i + 16 <= k {
                    let av = _mm512_loadu_ps(ar.add(i));
                    a0 = _mm512_fmadd_ps(av, _mm512_loadu_ps(b0.add(i)), a0);
                    a1 = _mm512_fmadd_ps(av, _mm512_loadu_ps(b1.add(i)), a1);
                    a2 = _mm512_fmadd_ps(av, _mm512_loadu_ps(b2.add(i)), a2);
                    a3 = _mm512_fmadd_ps(av, _mm512_loadu_ps(b3.add(i)), a3);
                    i += 16;
                }
                let mut s0 = _mm512_reduce_add_ps(a0);
                let mut s1 = _mm512_reduce_add_ps(a1);
                let mut s2 = _mm512_reduce_add_ps(a2);
                let mut s3 = _mm512_reduce_add_ps(a3);
                while i < k {
                    let av = *ar.add(i);
                    s0 += av * *b0.add(i);
                    s1 += av * *b1.add(i);
                    s2 += av * *b2.add(i);
                    s3 += av * *b3.add(i);
                    i += 1;
                }
                cr[c] = s0;
                cr[c + 1] = s1;
                cr[c + 2] = s2;
                cr[c + 3] = s3;
                c += 4;
            }
            while c < n {
                let bc = bp.add(c * k);
                let mut acc = _mm512_setzero_ps();
                let mut i = 0usize;
                while i + 16 <= k {
                    acc = _mm512_fmadd_ps(
                        _mm512_loadu_ps(ar.add(i)),
                        _mm512_loadu_ps(bc.add(i)),
                        acc,
                    );
                    i += 16;
                }
                let mut sum = _mm512_reduce_add_ps(acc);
                while i < k {
                    sum += *ar.add(i) * *bc.add(i);
                    i += 1;
                }
                cr[c] = sum;
                c += 1;
            }
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
unsafe fn gemm_f32_nt_neon(m: usize, n: usize, k: usize, a: &[f32], b_t: &[f32], out: &mut [f32]) {
    use core::arch::aarch64::*;
    let ap = a.as_ptr();
    let bp = b_t.as_ptr();
    unsafe {
        for r in 0..m {
            let ar = ap.add(r * k);
            let cr = &mut out[r * n..(r + 1) * n];
            for (c, dst) in cr.iter_mut().enumerate() {
                let bc = bp.add(c * k);
                let mut acc = vdupq_n_f32(0.0);
                let mut i = 0usize;
                while i + 4 <= k {
                    acc = vfmaq_f32(acc, vld1q_f32(ar.add(i)), vld1q_f32(bc.add(i)));
                    i += 4;
                }
                let mut sum = vaddvq_f32(acc);
                while i < k {
                    sum += *ar.add(i) * *bc.add(i);
                    i += 1;
                }
                *dst = sum;
            }
        }
    }
}

/// Multiply `f32` activations `A[M, K]` by `f16` pre-transposed weights `B_t[N, K]`,
/// decoding `f16` weights on the fly with L1-friendly tiling.
pub fn gemm_f32_f16_nt(m: usize, n: usize, k: usize, a: &[f32], b_t_f16: &[u16], out: &mut [f32]) {
    debug_assert_eq!(a.len(), m * k);
    debug_assert_eq!(b_t_f16.len(), n * k);
    debug_assert_eq!(out.len(), m * n);
    if m == 0 || n == 0 {
        return;
    }
    if k == 0 {
        out.fill(0.0);
        return;
    }

    const TILE_N: usize = 64;
    let work = m.saturating_mul(n).saturating_mul(k);
    let workers = rgy_par::workers();
    if workers > 1 && work >= 65_536 && n >= TILE_N * 2 {
        let cols_per = TILE_N;
        let num_tiles = n.div_ceil(cols_per);
        let mut col_outs = alloc::vec::Vec::with_capacity(num_tiles);
        for ti in 0..num_tiles {
            let c0 = ti * cols_per;
            let c1 = cmp::min(c0 + cols_per, n);
            col_outs.push((c0, c1));
        }
        let chunk_outs: alloc::vec::Vec<alloc::vec::Vec<f32>> =
            rgy_par::map_owned(col_outs, |_, (c0, c1)| {
                let cn = c1 - c0;
                let mut b_f32 = alloc::vec![0.0f32; cn * k];
                for (dst, &h) in b_f32.iter_mut().zip(&b_t_f16[c0 * k..c1 * k]) {
                    *dst = f16_to_f32(h);
                }
                let mut sub_out = alloc::vec![0.0f32; m * cn];
                gemm_f32_nt_single(m, cn, k, a, &b_f32, &mut sub_out);
                sub_out
            });
        for (ti, sub) in chunk_outs.into_iter().enumerate() {
            let c0 = ti * cols_per;
            let c1 = cmp::min(c0 + cols_per, n);
            let cn = c1 - c0;
            for r in 0..m {
                out[r * n + c0..r * n + c1].copy_from_slice(&sub[r * cn..(r + 1) * cn]);
            }
        }
    } else {
        let mut b_tile = alloc::vec![0.0f32; cmp::min(n, TILE_N) * k];
        let mut sub_out = alloc::vec![0.0f32; m * cmp::min(n, TILE_N)];
        let mut c0 = 0usize;
        while c0 < n {
            let c1 = cmp::min(c0 + TILE_N, n);
            let cn = c1 - c0;
            for (dst, &h) in b_tile[..cn * k].iter_mut().zip(&b_t_f16[c0 * k..c1 * k]) {
                *dst = f16_to_f32(h);
            }
            gemm_f32_nt_single(m, cn, k, a, &b_tile[..cn * k], &mut sub_out[..m * cn]);
            for r in 0..m {
                out[r * n + c0..r * n + c1].copy_from_slice(&sub_out[r * cn..(r + 1) * cn]);
            }
            c0 = c1;
        }
    }
}

/// Exact quantized `MatMulInteger(A_u8[M, K], B_t_i8[N, K]) -> C_i32[M, N]`
/// using the identity `(a - za) * (b - zb) = a*b - zb*a - za*b + za*zb`.
///
/// `b_zp` may be empty (all zeros), length 1 (scalar), or length `N` (per-column).
#[allow(clippy::too_many_arguments)]
pub fn matmul_u8_i8_nt(
    m: usize,
    n: usize,
    k: usize,
    a: &[u8],
    a_zp: u8,
    b_t: &[i8],
    b_zp: &[i32],
    b_col_sums: Option<&[i32]>,
    out: &mut [i32],
) {
    debug_assert_eq!(a.len(), m * k);
    debug_assert_eq!(b_t.len(), n * k);
    debug_assert_eq!(out.len(), m * n);
    if m == 0 || n == 0 {
        return;
    }
    if k == 0 {
        out.fill(0);
        return;
    }

    let mut owned_bsums = alloc::vec::Vec::new();
    let b_sums: &[i32] = if let Some(s) = b_col_sums {
        s
    } else {
        owned_bsums.reserve(n);
        for c in 0..n {
            let sum: i32 = b_t[c * k..(c + 1) * k].iter().map(|&x| i32::from(x)).sum();
            owned_bsums.push(sum);
        }
        &owned_bsums
    };

    let work = m.saturating_mul(n).saturating_mul(k);
    let workers = rgy_par::workers();
    if workers > 1 && work >= 65_536 && m >= 4 {
        let rows_per = cmp::max(1, m.div_ceil(workers * 2));
        let pieces = rgy_par::split_mut(out, rows_per * n);
        rgy_par::for_each_owned(pieces, |pi, dst| {
            let r0 = pi * rows_per;
            let rm = dst.len() / n;
            matmul_u8_i8_nt_single(
                rm,
                n,
                k,
                &a[r0 * k..(r0 + rm) * k],
                a_zp,
                b_t,
                b_zp,
                b_sums,
                dst,
            );
        });
    } else {
        matmul_u8_i8_nt_single(m, n, k, a, a_zp, b_t, b_zp, b_sums, out);
    }
}

#[allow(clippy::too_many_arguments)]
fn matmul_u8_i8_nt_single(
    m: usize,
    n: usize,
    k: usize,
    a: &[u8],
    a_zp: u8,
    b_t: &[i8],
    b_zp: &[i32],
    b_sums: &[i32],
    out: &mut [i32],
) {
    let azp = i32::from(a_zp);
    let k_i32 = k as i32;
    let use_vnni = has_avx512_vnni();
    let use_avx2 = !use_vnni && has_avx2();

    for r in 0..m {
        let ar = &a[r * k..(r + 1) * k];
        let a_sum: i32 = ar.iter().map(|&x| i32::from(x)).sum();
        let cr = &mut out[r * n..(r + 1) * n];
        for (c, dst) in cr.iter_mut().enumerate() {
            let bc = &b_t[c * k..(c + 1) * k];
            let dot = {
                #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
                {
                    if use_vnni {
                        // SAFETY: runtime feature check verified AVX-512 VNNI.
                        unsafe { dot_u8_i8_vnni(ar, bc) }
                    } else if use_avx2 {
                        // SAFETY: runtime feature check verified AVX2.
                        unsafe { dot_u8_i8_avx2(ar, bc) }
                    } else {
                        dot_u8_i8_scalar(ar, bc)
                    }
                }
                #[cfg(not(all(target_arch = "x86_64", target_feature = "sse")))]
                {
                    let _ = (use_vnni, use_avx2);
                    dot_u8_i8_scalar(ar, bc)
                }
            };
            let bzp = match b_zp.len() {
                0 => 0,
                1 => b_zp[0],
                _ => b_zp[c],
            };
            *dst = dot - bzp * a_sum - azp * b_sums[c] + k_i32 * azp * bzp;
        }
    }
}

#[inline]
fn dot_u8_i8_scalar(a: &[u8], b: &[i8]) -> i32 {
    let mut sum = 0i32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        sum += i32::from(x) * i32::from(y);
    }
    sum
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
#[target_feature(enable = "avx2")]
unsafe fn dot_u8_i8_avx2(a: &[u8], b: &[i8]) -> i32 {
    use core::arch::x86_64::*;
    let n = a.len().min(b.len());
    let ap = a.as_ptr();
    let bp = b.as_ptr();
    unsafe {
        let mut acc0 = _mm256_setzero_si256();
        let mut acc1 = _mm256_setzero_si256();
        let mut i = 0usize;
        while i + 32 <= n {
            let va0 = _mm256_cvtepu8_epi16(_mm_loadu_si128(ap.add(i) as *const __m128i));
            let vb0 = _mm256_cvtepi8_epi16(_mm_loadu_si128(bp.add(i) as *const __m128i));
            acc0 = _mm256_add_epi32(acc0, _mm256_madd_epi16(va0, vb0));

            let va1 = _mm256_cvtepu8_epi16(_mm_loadu_si128(ap.add(i + 16) as *const __m128i));
            let vb1 = _mm256_cvtepi8_epi16(_mm_loadu_si128(bp.add(i + 16) as *const __m128i));
            acc1 = _mm256_add_epi32(acc1, _mm256_madd_epi16(va1, vb1));
            i += 32;
        }
        while i + 16 <= n {
            let va = _mm256_cvtepu8_epi16(_mm_loadu_si128(ap.add(i) as *const __m128i));
            let vb = _mm256_cvtepi8_epi16(_mm_loadu_si128(bp.add(i) as *const __m128i));
            acc0 = _mm256_add_epi32(acc0, _mm256_madd_epi16(va, vb));
            i += 16;
        }
        let acc = _mm256_add_epi32(acc0, acc1);
        let hi = _mm256_extracti128_si256::<1>(acc);
        let lo = _mm256_castsi256_si128(acc);
        let s128 = _mm_add_epi32(lo, hi);
        let s64 = _mm_add_epi32(s128, _mm_unpackhi_epi64(s128, s128));
        let mut sum = _mm_cvtsi128_si32(s64) + _mm_cvtsi128_si32(_mm_srli_epi64::<32>(s64));
        while i < n {
            sum += i32::from(*ap.add(i)) * i32::from(*bp.add(i));
            i += 1;
        }
        sum
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
#[target_feature(enable = "avx512f,avx512bw,avx512vnni")]
unsafe fn dot_u8_i8_vnni(a: &[u8], b: &[i8]) -> i32 {
    use core::arch::x86_64::*;
    let n = a.len().min(b.len());
    let ap = a.as_ptr();
    let bp = b.as_ptr();
    unsafe {
        let mut acc = _mm512_setzero_si512();
        let mut i = 0usize;
        while i + 64 <= n {
            let va = _mm512_loadu_si512(ap.add(i) as *const __m512i);
            let vb = _mm512_loadu_si512(bp.add(i) as *const __m512i);
            acc = _mm512_dpbusd_epi32(acc, va, vb);
            i += 64;
        }
        let mut sum = _mm512_reduce_add_epi32(acc);
        while i < n {
            sum += i32::from(*ap.add(i)) * i32::from(*bp.add(i));
            i += 1;
        }
        sum
    }
}

/// Reorder `[rows, cols]` row-major into `[cols, rows]` row-major.
pub fn transpose_2d<T: Copy + Default>(rows: usize, cols: usize, src: &[T]) -> alloc::vec::Vec<T> {
    let mut dst = alloc::vec![T::default(); rows * cols];
    for r in 0..rows {
        for c in 0..cols {
            dst[c * rows + r] = src[r * cols + c];
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn gemm_f32_matches_scalar_across_unaligned_shapes() {
        for &(m, n, k) in &[(1, 1, 1), (3, 7, 15), (8, 17, 65), (12, 33, 129)] {
            let a: Vec<f32> = (0..m * k)
                .map(|i| ((i * 17) % 19) as f32 * 0.1 - 0.9)
                .collect();
            let b_t: Vec<f32> = (0..n * k)
                .map(|i| ((i * 13) % 23) as f32 * 0.08 - 0.8)
                .collect();
            let mut got = vec![0.0f32; m * n];
            let mut expected = vec![0.0f32; m * n];
            gemm_f32_nt(m, n, k, &a, &b_t, &mut got);
            gemm_f32_nt_scalar(m, n, k, &a, &b_t, &mut expected);
            for (g, e) in got.iter().zip(expected.iter()) {
                assert!((g - e).abs() < 1e-4, "m={m} n={n} k={k}: got={g} exp={e}");
            }
        }
    }

    #[test]
    fn matmul_u8_i8_matches_naive_zero_point_math() {
        for &(m, n, k) in &[(1, 3, 5), (5, 9, 33), (7, 19, 130)] {
            let a: Vec<u8> = (0..m * k).map(|i| ((i * 29) % 251) as u8).collect();
            let b_t: Vec<i8> = (0..n * k)
                .map(|i| (((i * 31) % 240) as i32 - 120) as i8)
                .collect();
            let b_zp: Vec<i32> = (0..n).map(|c| (c as i32 % 7) - 3).collect();
            let a_zp = 123u8;

            let mut got = vec![0i32; m * n];
            matmul_u8_i8_nt(m, n, k, &a, a_zp, &b_t, &b_zp, None, &mut got);

            for r in 0..m {
                for c in 0..n {
                    let mut ref_sum = 0i32;
                    for p in 0..k {
                        let av = i32::from(a[r * k + p]) - i32::from(a_zp);
                        let bv = i32::from(b_t[c * k + p]) - b_zp[c];
                        ref_sum += av * bv;
                    }
                    assert_eq!(got[r * n + c], ref_sum, "m={m} n={n} k={k} r={r} c={c}");
                }
            }
        }
    }

    #[test]
    fn dot_u8_i8_extremes_do_not_saturate_in_avx2() {
        let len = 97usize;
        let a_pos = vec![255u8; len];
        let b_pos = vec![127i8; len];
        let expected_pos = (len as i32) * 255 * 127;
        assert_eq!(dot_u8_i8_scalar(&a_pos, &b_pos), expected_pos);

        let a_neg = vec![255u8; len];
        let b_neg = vec![-128i8; len];
        let expected_neg = (len as i32) * 255 * -128;
        assert_eq!(dot_u8_i8_scalar(&a_neg, &b_neg), expected_neg);

        #[cfg(all(target_arch = "x86_64", target_feature = "sse"))]
        {
            if has_avx2_fma() {
                unsafe {
                    assert_eq!(dot_u8_i8_avx2(&a_pos, &b_pos), expected_pos);
                    assert_eq!(dot_u8_i8_avx2(&a_neg, &b_neg), expected_neg);
                }
            }
            if has_avx512_vnni() {
                unsafe {
                    assert_eq!(dot_u8_i8_vnni(&a_pos, &b_pos), expected_pos);
                    assert_eq!(dot_u8_i8_vnni(&a_neg, &b_neg), expected_neg);
                }
            }
        }
    }
}
