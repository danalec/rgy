// SPDX-License-Identifier: AGPL-3.0-only

//! The scalar reference implementation of every kernel.
//!
//! This module is the **oracle**. The SIMD kernels in
//! [`crate::quant::distance`] must agree with it bit for bit: the int8
//! kernels accumulate in an exact integer, so the summation order cannot
//! change the result, and the f32 kernels must stay within 1e-4.
//!
//! Nothing here is `unsafe`, nothing here is architecture-specific, and
//! nothing here touches an allocator.

use crate::quant::f16;
use crate::quant::round_to_i64;

/// The dot product of two int8 vectors, accumulated in an `i64`.
///
/// The accumulation is exact: every partial sum fits in an `i64` for any
/// dimension a caller can hold, so the result does not depend on the order
/// the terms are added in. That is what lets a SIMD kernel with a
/// different summation order agree bit for bit.
pub fn dot_i8(a: &[i8], b: &[i8]) -> i64 {
    let mut acc: i64 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        acc += i64::from(*x) * i64::from(*y);
    }
    acc
}

/// The dot product of two `f32` vectors.
///
/// The accumulation is a plain left-to-right `f32` sum: the simplest thing
/// that could be right, and therefore the right thing to compare a SIMD
/// kernel against.
pub fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        acc += x * y;
    }
    acc
}

/// The dot product of two binary16 vectors, decoded exactly.
///
/// The decode is lossless, so this is the `f32` dot of the two exact
/// values.
pub fn dot_f16(a: &[u16], b: &[u16]) -> f32 {
    let mut acc = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        acc += f16::decode(*x) * f16::decode(*y);
    }
    acc
}

/// A quantisation step, in Q16.16 fixed point.
///
/// A code `c` stands for the value `c * step`, so the Q16.16 scale of a
/// step of `1/127` is `65536/127` rounded to the nearest integer.
pub fn scale_to_q16(scale: f32) -> i64 {
    if scale.is_nan() || scale <= 0.0 {
        // A zero or negative step would flip the sign of every score; the
        // kernel refuses it instead.
        return 0;
    }
    round_to_i64(scale * 65536.0)
}

/// The dequantised dot product of an integer dot, in Q16.16.
///
/// `acc` is the raw int8 dot; `s0` and `s1` are the Q16.16 quantisation
/// steps of the two vectors. The arithmetic is integer throughout, so the
/// scalar and the SIMD paths agree bit for bit.
pub fn rescale_q16(acc: i64, s0: i64, s1: i64) -> i32 {
    let q = acc.saturating_mul(s0).saturating_mul(s1) >> 16;
    q.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// The dequantised dot product of two int8 vectors, in Q16.16.
///
/// `scales[0]` is the step of `a` and `scales[1]` the step of `b`.
pub fn dot_i8_q16(a: &[i8], b: &[i8], scales: &[f32]) -> i32 {
    let s0 = scale_to_q16(scales.first().copied().unwrap_or(1.0));
    let s1 = scale_to_q16(scales.get(1).copied().unwrap_or(1.0));
    rescale_q16(dot_i8(a, b), s0, s1)
}

/// The squared Euclidean distance of two `f32` vectors.
///
/// No square root: the comparison the callers make is a comparison of
/// distances, and the square is monotone.
pub fn l2_squared(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        let d = x - y;
        acc += d * d;
    }
    acc
}

/// The squared Euclidean distance of two int8 vectors.
pub fn l2_squared_i8(a: &[i8], b: &[i8]) -> i64 {
    let mut acc: i64 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        let d = i64::from(*x) - i64::from(*y);
        acc += d * d;
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn int8_dot_is_exact_and_order_free() {
        let a: Vec<i8> = (0..64).map(|i| (i as i8).wrapping_mul(3)).collect();
        let b: Vec<i8> = (0..64).map(|i| (i as i8).wrapping_mul(-7)).collect();
        let forward = dot_i8(&a, &b);
        let backward = dot_i8(&b, &a);
        assert_eq!(forward, backward);
        // The hand-computed value.
        let expect: i64 = (0..64).map(|i| i64::from(a[i]) * i64::from(b[i])).sum();
        assert_eq!(forward, expect);
    }

    #[test]
    fn a_zero_scale_refuses_to_flip_the_sign() {
        assert_eq!(scale_to_q16(0.0), 0);
        assert_eq!(scale_to_q16(-1.0), 0);
        assert_eq!(scale_to_q16(f32::NAN), 0);
        assert_eq!(scale_to_q16(1.0), 65536);
        assert_eq!(scale_to_q16(0.5), 32768);
    }

    #[test]
    fn rescaling_lands_in_q16() {
        // 127 * 127 codes at the 1/127 step is a cosine of one: 65536.
        let s = scale_to_q16(1.0 / 127.0);
        let acc = 127 * 127;
        let q = rescale_q16(acc, s, s);
        assert!((q - 65536).abs() <= 8, "got {q}");
    }
}
