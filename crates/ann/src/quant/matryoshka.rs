// SPDX-License-Identifier: AGPL-3.0-only

//! Matryoshka Representation Learning (MRL) prefix truncation and L2 renormalization
//! in pure `#![no_std]` arithmetic.

use crate::quant::{ScaleQ16, quantize_global};

/// Pure `core`-compatible IEEE-754 double-precision square root via bit seed + Newton-Raphson.
#[inline]
fn sqrt_f64(x: f64) -> f64 {
    if x <= 0.0 || x.is_nan() {
        return 0.0;
    }
    let mut g = f64::from_bits((x.to_bits() >> 1) + 0x1ff0_0000_0000_0000);
    for _ in 0..6 {
        g = 0.5 * (g + x / g);
    }
    g
}

/// Truncate `vec` to `target_dim` and L2-renormalize into `out` in double precision.
/// If the truncated slice has zero norm, zeros `out`.
pub fn truncate_and_normalize(vec: &[f32], target_dim: usize, out: &mut [f32]) {
    let n = vec.len().min(target_dim).min(out.len());
    for slot in out.iter_mut() {
        *slot = 0.0;
    }
    if n == 0 {
        return;
    }
    let mut ss = 0.0f64;
    for &x in &vec[..n] {
        let fx = f64::from(x);
        if fx.is_finite() {
            ss += fx * fx;
        }
    }
    if ss <= 0.0 {
        return;
    }
    let inv = 1.0 / sqrt_f64(ss);
    for (slot, &x) in out.iter_mut().take(n).zip(&vec[..n]) {
        let fx = f64::from(x);
        *slot = if fx.is_finite() {
            (fx * inv) as f32
        } else {
            0.0
        };
    }
}

/// Truncate `vec` to `target_dim`, L2-renormalize, and quantize to `int8` with `scale`.
pub fn truncate_and_quantize_i8(vec: &[f32], target_dim: usize, scale: ScaleQ16, out: &mut [i8]) {
    let n = vec.len().min(target_dim).min(out.len());
    for slot in out.iter_mut() {
        *slot = 0;
    }
    if n == 0 {
        return;
    }
    let mut ss = 0.0f64;
    for &x in &vec[..n] {
        let fx = f64::from(x);
        if fx.is_finite() {
            ss += fx * fx;
        }
    }
    if ss <= 0.0 {
        return;
    }
    let inv = 1.0 / sqrt_f64(ss);
    let mut buf = alloc::vec![0.0f32; n];
    for (slot, &x) in buf.iter_mut().zip(&vec[..n]) {
        let fx = f64::from(x);
        *slot = if fx.is_finite() {
            (fx * inv) as f32
        } else {
            0.0
        };
    }
    quantize_global(&buf, scale, &mut out[..n]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn truncates_and_normalizes_to_unit_l2() {
        let src: alloc::vec::Vec<f32> = (0..384).map(|i| ((i % 13) as f32) - 6.0).collect();
        let mut dst = vec![0.0f32; 128];
        truncate_and_normalize(&src, 128, &mut dst);

        let ss: f64 = dst.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        assert!((ss - 1.0).abs() < 1e-6, "norm^2={ss}");
    }

    #[test]
    fn zero_vector_remains_zero() {
        let src = vec![0.0f32; 256];
        let mut dst = vec![1.0f32; 64];
        truncate_and_normalize(&src, 64, &mut dst);
        assert!(dst.iter().all(|&x| x == 0.0));

        let mut i8_out = vec![1i8; 64];
        truncate_and_quantize_i8(&src, 64, ScaleQ16::NORMALISED, &mut i8_out);
        assert!(i8_out.iter().all(|&x| x == 0));
    }
}
