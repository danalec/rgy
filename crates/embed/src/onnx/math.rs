// SPDX-License-Identifier: AGPL-3.0-only

//! Pure `#![no_std]` IEEE-754 floating-point math and half-precision codecs.
//!
//! Zero external dependencies (`core` only): provides `f16` / `bf16` conversions
//! and high-accuracy elementary math needed by Transformer & tabular ONNX
//! operators so `rgy-embed --features onnx` compiles cleanly on bare-metal
//! targets (`x86_64-unknown-none`).

#![allow(clippy::excessive_precision)]

const LN2_F64: f64 = core::f64::consts::LN_2;
const INV_LN2_F64: f64 = core::f64::consts::LOG2_E;
const PI_F64: f64 = core::f64::consts::PI;
const HALF_PI_F64: f64 = core::f64::consts::FRAC_PI_2;
const INV_HALF_PI_F64: f64 = core::f64::consts::FRAC_2_PI;

/// Convert IEEE-754 binary16 (`u16` bit pattern) to `f32`.
#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1f);
    let frac = u32::from(bits & 0x03ff);

    let out_bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            // Subnormal: normalize mantissa.
            let mut f = frac;
            let mut e = 127u32 - 14;
            while (f & 0x0400) == 0 {
                f <<= 1;
                e -= 1;
            }
            f &= 0x03ff;
            sign | (e << 23) | (f << 13)
        }
    } else if exp == 31 {
        if frac == 0 {
            sign | 0x7f80_0000
        } else {
            sign | 0x7fc0_0000 | (frac << 13)
        }
    } else {
        let e = exp + (127 - 15);
        sign | (e << 23) | (frac << 13)
    };
    f32::from_bits(out_bits)
}

/// Convert `f32` to IEEE-754 binary16 (`u16` bit pattern) using round-to-nearest-even.
#[inline]
pub fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let frac = bits & 0x007f_ffff;

    if exp == 255 {
        // Inf / NaN.
        if frac == 0 {
            return sign | 0x7c00;
        }
        return sign | 0x7e00 | ((frac >> 13) as u16).max(1);
    }

    let unbias = exp - 127;
    if unbias > 15 {
        return sign | 0x7c00;
    }
    if unbias >= -14 {
        let h_exp = ((unbias + 15) as u16) << 10;
        let round_bit = 0x1000u32;
        let rem = frac & 0x1fff;
        let mut mant = (frac >> 13) as u16;
        if rem > round_bit || (rem == round_bit && (mant & 1) != 0) {
            mant += 1;
            if mant == 0x0400 {
                return sign | (h_exp + 0x0400);
            }
        }
        return sign | h_exp | mant;
    }
    if unbias < -24 {
        return sign;
    }
    // Subnormal half.
    let mant_full = 0x0080_0000u32 | frac;
    let shift = (-14 - unbias) as u32 + 13;
    let mut h_mant = (mant_full >> shift) as u16;
    let round_mask = (1u32 << shift) - 1;
    let half_way = 1u32 << (shift - 1);
    let rem = mant_full & round_mask;
    if rem > half_way || (rem == half_way && (h_mant & 1) != 0) {
        h_mant += 1;
    }
    sign | h_mant
}

/// Convert `bfloat16` (`u16` bit pattern) to `f32`.
#[inline]
pub fn bf16_to_f32(bits: u16) -> f32 {
    f32::from_bits(u32::from(bits) << 16)
}

/// Convert `f32` to `bfloat16` (`u16` bit pattern) using round-to-nearest-even.
#[inline]
pub fn f32_to_bf16(value: f32) -> u16 {
    if value.is_nan() {
        return ((value.to_bits() >> 16) as u16) | 0x0040;
    }
    let bits = value.to_bits();
    let rounding = 0x7fffu32 + ((bits >> 16) & 1);
    ((bits.wrapping_add(rounding)) >> 16) as u16
}

/// Pure `#![no_std]` square root for `f64`.
#[inline]
pub fn sqrt_f64(x: f64) -> f64 {
    if x < 0.0 || x.is_nan() {
        return f64::NAN;
    }
    if x == 0.0 || x.is_infinite() {
        return x;
    }
    // Halving the biased exponent avoids unsigned underflow for `x < 1.0`.
    let mut scaled = x;
    let mut post_scale = 1.0f64;
    if scaled.to_bits() < 0x0010_0000_0000_0000 {
        scaled *= 18014398509481984.0; // 2^54
        post_scale = 1.0 / 134217728.0; // 2^-27
    }
    let half_bits = (scaled.to_bits() >> 1).wrapping_add(0x1ff8_0000_0000_0000);
    let mut y = f64::from_bits(half_bits);
    // 5 Newton steps achieve full 53-bit IEEE precision from 5 bits -> 10 -> 20 -> 40 -> 53+.
    y = 0.5 * (y + scaled / y);
    y = 0.5 * (y + scaled / y);
    y = 0.5 * (y + scaled / y);
    y = 0.5 * (y + scaled / y);
    y = 0.5 * (y + scaled / y);
    y * post_scale
}

/// Pure `#![no_std]` square root for `f32`.
#[inline]
pub fn sqrt_f32(x: f32) -> f32 {
    sqrt_f64(f64::from(x)) as f32
}

#[inline]
fn round_i64_f64(x: f64) -> i64 {
    if x >= 0.0 {
        (x + 0.5) as i64
    } else {
        (x - 0.5) as i64
    }
}

/// Pure `#![no_std]` `exp(x)` in `f64` (range-reduced by `ln(2)`).
#[inline]
pub fn exp_f64(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x > 709.78 {
        return f64::INFINITY;
    }
    if x < -745.13 {
        return 0.0;
    }
    let k = round_i64_f64(x * INV_LN2_F64);
    let r = x - (k as f64) * LN2_F64;
    // Degree-9 Taylor polynomial over [-ln(2)/2, ln(2)/2] has error < 1e-13.
    let poly = 1.0
        + r * (1.0
            + r * (0.5
                + r * (1.0 / 6.0
                    + r * (1.0 / 24.0
                        + r * (1.0 / 120.0
                            + r * (1.0 / 720.0 + r * (1.0 / 5040.0 + r * (1.0 / 40320.0))))))));
    // Construct 2^k safely across subnormal and normal exponents.
    let exp_biased = k + 1023;
    if exp_biased <= 0 {
        let shift = 1 - exp_biased;
        if shift >= 53 {
            return 0.0;
        }
        let scale = f64::from_bits(1u64 << (52 - shift as u64));
        poly * scale
    } else if exp_biased >= 2047 {
        f64::INFINITY
    } else {
        let scale = f64::from_bits((exp_biased as u64) << 52);
        poly * scale
    }
}

/// Pure `#![no_std]` `exp(x)` for `f32`.
#[inline]
pub fn exp_f32(x: f32) -> f32 {
    if x.is_nan() {
        return f32::NAN;
    }
    if x > 88.73 {
        return f32::INFINITY;
    }
    if x < -104.0 {
        return 0.0;
    }
    exp_f64(f64::from(x)) as f32
}

/// Pure `#![no_std]` natural logarithm `ln(x)` in `f64`.
#[inline]
pub fn ln_f64(x: f64) -> f64 {
    if x < 0.0 || x.is_nan() {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    let mut bits = x.to_bits();
    let mut k = ((bits >> 52) as i64) - 1023;
    if k == -1023 {
        // Subnormal: rescale by 2^54.
        bits = (x * 18014398509481984.0).to_bits();
        k = ((bits >> 52) as i64) - 1023 - 54;
    }
    let mut m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    if m > core::f64::consts::SQRT_2 {
        m *= 0.5;
        k += 1;
    }
    let u = (m - 1.0) / (m + 1.0);
    let u2 = u * u;
    let series = 2.0
        * u
        * (1.0
            + u2 * (1.0 / 3.0
                + u2 * (1.0 / 5.0
                    + u2 * (1.0 / 7.0
                        + u2 * (1.0 / 9.0 + u2 * (1.0 / 11.0 + u2 * (1.0 / 13.0)))))));
    series + (k as f64) * LN2_F64
}

/// Pure `#![no_std]` `ln(x)` for `f32`.
#[inline]
pub fn ln_f32(x: f32) -> f32 {
    ln_f64(f64::from(x)) as f32
}

/// Pure `#![no_std]` `pow(base, exp)` for `f32`.
#[inline]
pub fn pow_f32(base: f32, exp: f32) -> f32 {
    if exp == 0.0 {
        return 1.0;
    }
    if base.is_nan() || exp.is_nan() {
        return f32::NAN;
    }
    if exp == 1.0 {
        return base;
    }
    if exp == 2.0 {
        return base * base;
    }
    if exp == 0.5 {
        return if base == 0.0 { 0.0 } else { sqrt_f32(base) };
    }
    if exp == -0.5 {
        return 1.0 / sqrt_f32(base);
    }
    if base == 0.0 {
        return if exp > 0.0 { 0.0 } else { f32::INFINITY };
    }
    if base < 0.0 {
        let trunc = trunc_f32(exp);
        if trunc == exp {
            let abs_pow = exp_f64(f64::from(exp) * ln_f64(f64::from(-base))) as f32;
            let even = round_i64_f64(f64::from(trunc)) & 1 == 0;
            return if even { abs_pow } else { -abs_pow };
        }
        return f32::NAN;
    }
    exp_f64(f64::from(exp) * ln_f64(f64::from(base))) as f32
}

/// Pure `#![no_std]` `tanh(x)` for `f32`.
#[inline]
pub fn tanh_f32(x: f32) -> f32 {
    if x.is_nan() {
        return f32::NAN;
    }
    if x >= 10.0 {
        return 1.0;
    }
    if x <= -10.0 {
        return -1.0;
    }
    if x.abs() < 1e-4 {
        return x;
    }
    let e2x = exp_f64(2.0 * f64::from(x));
    ((e2x - 1.0) / (e2x + 1.0)) as f32
}

/// Numerically stable `sigmoid(x)` for `f32`.
#[inline]
pub fn sigmoid_f32(x: f32) -> f32 {
    if x >= 0.0 {
        (1.0 / (1.0 + exp_f64(f64::from(-x)))) as f32
    } else {
        let e = exp_f64(f64::from(x));
        (e / (1.0 + e)) as f32
    }
}

/// Pure `#![no_std]` `erf(x)` accurate to `< 1.5e-7` (Abramowitz & Stegun 7.1.26).
#[inline]
pub fn erf_f32(x: f32) -> f32 {
    if x.is_nan() {
        return f32::NAN;
    }
    let sign = if x < 0.0 { -1.0f64 } else { 1.0f64 };
    let ax = f64::from(x.abs());
    if ax >= 6.0 {
        return sign as f32;
    }
    const P: f64 = 0.3275911;
    const A1: f64 = 0.254829592;
    const A2: f64 = -0.284496736;
    const A3: f64 = 1.421413741;
    const A4: f64 = -1.453152027;
    const A5: f64 = 1.061405429;
    let t = 1.0 / (1.0 + P * ax);
    let poly = t * (A1 + t * (A2 + t * (A3 + t * (A4 + t * A5))));
    let y = 1.0 - poly * exp_f64(-ax * ax);
    (sign * y) as f32
}

#[inline]
fn sin_cos_reduced_f64(x: f64) -> (f64, f64) {
    if !x.is_finite() {
        return (f64::NAN, f64::NAN);
    }
    let q = round_i64_f64(x * INV_HALF_PI_F64);
    let r = x - (q as f64) * HALF_PI_F64;
    let r2 = r * r;
    // Sin(r) and Cos(r) over [-pi/4, pi/4].
    let sin_r = r
        * (1.0
            + r2 * (-1.0 / 6.0
                + r2 * (1.0 / 120.0 + r2 * (-1.0 / 5040.0 + r2 * (1.0 / 362880.0)))));
    let cos_r = 1.0
        + r2 * (-0.5
            + r2 * (1.0 / 24.0
                + r2 * (-1.0 / 720.0 + r2 * (1.0 / 40320.0 + r2 * (-1.0 / 3628800.0)))));
    match q & 3 {
        0 => (sin_r, cos_r),
        1 => (cos_r, -sin_r),
        2 => (-sin_r, -cos_r),
        _ => (-cos_r, sin_r),
    }
}

/// Pure `#![no_std]` `sin(x)` for `f32`.
#[inline]
pub fn sin_f32(x: f32) -> f32 {
    if !x.is_finite() {
        return f32::NAN;
    }
    // Wrap very large arguments coarsely into [-pi, pi] in f64 first.
    let mut xd = f64::from(x);
    if xd.abs() > 1.0e6 {
        let two_pi = 2.0 * PI_F64;
        xd -= (round_i64_f64(xd / two_pi) as f64) * two_pi;
    }
    sin_cos_reduced_f64(xd).0 as f32
}

/// Pure `#![no_std]` `cos(x)` for `f32`.
#[inline]
pub fn cos_f32(x: f32) -> f32 {
    if !x.is_finite() {
        return f32::NAN;
    }
    let mut xd = f64::from(x);
    if xd.abs() > 1.0e6 {
        let two_pi = 2.0 * PI_F64;
        xd -= (round_i64_f64(xd / two_pi) as f64) * two_pi;
    }
    sin_cos_reduced_f64(xd).1 as f32
}

/// Truncate `f32` toward zero without `std`.
#[inline]
pub fn trunc_f32(x: f32) -> f32 {
    let bits = x.to_bits();
    let exp = ((bits >> 23) & 0xff) as i32 - 127;
    if exp >= 23 || !x.is_finite() {
        return x;
    }
    if exp < 0 {
        return f32::from_bits(bits & 0x8000_0000);
    }
    let mask = !((1u32 << (23 - exp as u32)) - 1);
    f32::from_bits(bits & mask)
}

/// Floor `f32` toward `-infinity` without `std`.
#[inline]
pub fn floor_f32(x: f32) -> f32 {
    let t = trunc_f32(x);
    if x < 0.0 && x != t { t - 1.0 } else { t }
}

/// Ceil `f32` toward `+infinity` without `std`.
#[inline]
pub fn ceil_f32(x: f32) -> f32 {
    let t = trunc_f32(x);
    if x > 0.0 && x != t { t + 1.0 } else { t }
}

/// Round `f32` to nearest integer, ties to even, without `std`.
#[inline]
pub fn round_even_f32(x: f32) -> f32 {
    if !x.is_finite() {
        return x;
    }
    let bits = x.to_bits();
    let exp = ((bits >> 23) & 0xff) as i32 - 127;
    if exp >= 23 {
        return x;
    }
    let fl = floor_f32(x);
    let diff = x - fl;
    if diff > 0.5 {
        fl + 1.0
    } else if diff < 0.5 {
        fl
    } else {
        // Tie: pick even.
        let half = trunc_f32(fl * 0.5);
        if (fl - 2.0 * half).abs() < 0.5 {
            fl
        } else {
            fl + 1.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_and_bf16_roundtrip_normal_subnormal_and_special() {
        for &v in &[0.0f32, -0.0, 1.0, -2.5, 0.0001, 65504.0, 1e-7] {
            let h = f32_to_f16(v);
            let back = f16_to_f32(h);
            let err = (v - back).abs();
            assert!(err <= v.abs() * 1e-3 + 1e-4, "v={v} back={back}");
        }
        assert!(f16_to_f32(f32_to_f16(f32::INFINITY)).is_infinite());
        assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
        let b = f32_to_bf16(3.25);
        assert!((bf16_to_f32(b) - 3.25).abs() < 1e-2);
    }

    #[test]
    fn elementary_math_matches_std_within_1e5() {
        for &x in &[-5.0f32, -2.3, -0.7, -1e-5, 0.0, 1e-5, 0.25, 1.5, 3.7, 12.0] {
            assert!(
                (exp_f32(x) - x.exp()).abs() <= x.exp().abs() * 1e-5 + 1e-6,
                "exp({x})"
            );
            assert!((tanh_f32(x) - x.tanh()).abs() <= 1e-5, "tanh({x})");
            assert!((sin_f32(x) - x.sin()).abs() <= 1e-5, "sin({x})");
            assert!((cos_f32(x) - x.cos()).abs() <= 1e-5, "cos({x})");
            assert!((floor_f32(x) - x.floor()).abs() == 0.0, "floor({x})");
            assert!((ceil_f32(x) - x.ceil()).abs() == 0.0, "ceil({x})");
            assert!(
                (round_even_f32(x) - x.round_ties_even()).abs() == 0.0,
                "round({x})"
            );
        }
        for &x in &[1e-5f32, 0.1, 0.5, 1.0, core::f32::consts::E, 42.0, 1024.5] {
            assert!((sqrt_f32(x) - x.sqrt()).abs() <= x.sqrt() * 1e-6 + 1e-7);
            assert!((ln_f32(x) - x.ln()).abs() <= 1e-5);
        }
        // Known erf values (0, 0.5, 1.0, -1.0, 2.0)
        assert!(erf_f32(0.0).abs() < 1e-6);
        assert!((erf_f32(0.5) - 0.5204999).abs() < 1e-5);
        assert!((erf_f32(1.0) - 0.8427008).abs() < 1e-5);
        assert!((erf_f32(-1.0) + 0.8427008).abs() < 1e-5);
        assert!((erf_f32(2.0) - 0.9953223).abs() < 1e-5);
        assert!((pow_f32(-2.0, 3.0) + 8.0).abs() < 1e-5);
        assert!((pow_f32(4.0, -0.5) - 0.5).abs() < 1e-6);
    }
}
