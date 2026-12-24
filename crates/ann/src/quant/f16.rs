// SPDX-License-Identifier: AGPL-3.0-only

//! IEEE 754 binary16, decoded and encoded with integer bit manipulation.
//!
//! The conversion is a bit rearrangement, not arithmetic: no `libm`, no
//! transcendental, and no float arithmetic in the decode path at all. A
//! binary16 value is exactly representable as an `f32`, so the decode is
//! lossless and identical on every target.
//!
//! The encode rounds to nearest, ties to even — the same rule the IEEE
//! conversion instructions use — so a round trip is stable.

/// Decode a binary16 bit pattern into an `f32`.
///
/// The decode is exact: every binary16 value (including the subnormals,
/// the infinities and the NaNs) has an exact `f32` representation.
pub fn decode(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x03ff);

    let out = match exp {
        0 => {
            if mant == 0 {
                // +0 or -0.
                sign
            } else {
                // A subnormal binary16 is `mant * 2^-24`. Renormalise it
                // into the f32 exponent range: the highest set bit of the
                // 10-bit mantissa is at position `p`, so the value is
                // `1.f * 2^(p - 24)`.
                let p = 31 - mant.leading_zeros();
                let exp32 = p + 103;
                let mant32 = (mant << (23 - p)) & 0x007f_ffff;
                sign | (exp32 << 23) | mant32
            }
        }
        31 => {
            // An infinity or a NaN.
            sign | 0x7f80_0000 | (mant << 13)
        }
        _ => {
            // A normal value: the f32 exponent is the binary16 one shifted
            // by the difference between the two formats' biases.
            sign | ((exp + 112) << 23) | (mant << 13)
        }
    };
    f32::from_bits(out)
}

/// Encode an `f32` into a binary16 bit pattern.
///
/// The rounding is to nearest, ties to even. A value too large for the
/// format becomes an infinity; a value too small becomes a subnormal, or
/// a signed zero.
pub fn encode(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;

    if exp == 0xff {
        // An infinity (mantissa zero) or a NaN (mantissa non-zero). A NaN
        // keeps its payload and stays a NaN.
        let payload = (mant >> 13) as u16;
        let payload = if mant == 0 { 0 } else { payload | 0x0200 };
        return sign | 0x7c00 | payload;
    }

    let e = exp - 127; // the unbiased exponent
    if e > 15 {
        // Overflow: the format's largest finite value is 65504.
        return sign | 0x7c00;
    }

    if e >= -14 {
        // A normal binary16: keep ten mantissa bits, round the rest.
        let mut mant16 = mant >> 13;
        let rest = mant & 0x1fff;
        if rest > 0x1000 || (rest == 0x1000 && (mant16 & 1) == 1) {
            mant16 += 1;
        }
        let mut exp16 = (e + 15) as u32;
        if mant16 == 0x400 {
            // The mantissa carried into the exponent.
            mant16 = 0;
            exp16 += 1;
        }
        if exp16 >= 31 {
            return sign | 0x7c00;
        }
        return sign | ((exp16 as u16) << 10) | (mant16 as u16);
    }

    // A subnormal (or a zero): the value is a multiple of 2^-24.
    if e <= -26 {
        // Below half the smallest subnormal: the result is a signed zero.
        return sign;
    }
    let implicit = mant | 0x0080_0000;
    let shift = (-(e + 1)) as u32; // 14 ..= 25
    let mut mant16 = implicit >> shift;
    let rest = implicit & ((1u32 << shift) - 1);
    let half = 1u32 << (shift - 1);
    if rest > half || (rest == half && (mant16 & 1) == 1) {
        mant16 += 1;
    }
    if mant16 >= 0x400 {
        // The rounding carried into the smallest normal.
        return sign | 0x0400;
    }
    sign | (mant16 as u16)
}

/// Decode a row of binary16 bit patterns into `f32` values.
///
/// `out` must be at least as long as `bits`; the extra entries of `out`
/// are left alone.
pub fn decode_row(bits: &[u16], out: &mut [f32]) {
    for (dst, src) in out.iter_mut().zip(bits.iter()) {
        *dst = decode(*src);
    }
}

/// Encode a row of `f32` values into binary16 bit patterns.
///
/// `out` must be at least as long as `values`; the extra entries of `out`
/// are left alone.
pub fn encode_row(values: &[f32], out: &mut [u16]) {
    for (dst, src) in out.iter_mut().zip(values.iter()) {
        *dst = encode(*src);
    }
}

/// A helper for the tests: is this `u16` a NaN pattern?
#[cfg(test)]
trait NanBits {
    fn nan_pattern(self) -> bool;
}

#[cfg(test)]
impl NanBits for u16 {
    fn nan_pattern(self) -> bool {
        (self & 0x7c00) == 0x7c00 && (self & 0x03ff) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_values_decode_exactly() {
        assert_eq!(decode(0x0000), 0.0);
        assert_eq!(decode(0x8000), -0.0);
        assert_eq!(decode(0x3c00), 1.0);
        assert_eq!(decode(0xbc00), -1.0);
        assert_eq!(decode(0x4000), 2.0);
        assert_eq!(decode(0x3555), 1365.0 / 4096.0);
        assert_eq!(decode(0x7c00), f32::INFINITY);
        assert_eq!(decode(0xfc00), f32::NEG_INFINITY);
        assert!(decode(0x7e00).is_nan());
        // The smallest normal and the smallest subnormal.
        assert_eq!(decode(0x0400), 2.0f32.powi(-14));
        assert_eq!(decode(0x0001), 2.0f32.powi(-24));
        assert_eq!(decode(0x03ff), 1023.0 * 2.0f32.powi(-24));
    }

    #[test]
    fn encode_known_values() {
        assert_eq!(encode(0.0), 0x0000);
        assert_eq!(encode(-0.0), 0x8000);
        assert_eq!(encode(1.0), 0x3c00);
        assert_eq!(encode(-1.0), 0xbc00);
        assert_eq!(encode(2.0), 0x4000);
        assert_eq!(encode(65504.0), 0x7bff);
        assert_eq!(encode(f32::INFINITY), 0x7c00);
        assert_eq!(encode(f32::NEG_INFINITY), 0xfc00);
        assert!(encode(f32::NAN) & 0x7c00 == 0x7c00);
        assert_eq!(encode(2.0f32.powi(-14)), 0x0400);
        assert_eq!(encode(2.0f32.powi(-24)), 0x0001);
    }

    #[test]
    fn round_trip_is_stable_for_representable_values() {
        for bits in 0u16..=u16::MAX {
            let v = decode(bits);
            if v.is_nan() {
                assert!(encode(v).nan_pattern());
                continue;
            }
            let back = encode(v);
            assert_eq!(back, bits, "value {v} did not round trip");
        }
    }

    #[test]
    fn rounding_is_to_nearest_even() {
        // The tie between 0x3c00 (1.0) and 0x3c01 (1.0009765625) is at
        // 1.00048828125, which rounds to the even mantissa: 0x3c00.
        let tie = 1.0f32 + 0.00048828125;
        assert_eq!(encode(tie), 0x3c00);
        // One f32 step above the tie rounds up.
        let above = 1.0f32 + 0.00048828125 + 2.0 * f32::EPSILON;
        assert_eq!(encode(above), 0x3c01);
    }

    #[test]
    fn rows_round_trip() {
        let values = [0.0f32, 1.0, -1.0, 0.25, -0.125, 1e-4, 12345.0];
        let mut bits = [0u16; 7];
        encode_row(&values, &mut bits);
        let mut back = [0.0f32; 7];
        decode_row(&bits, &mut back);
        for (a, b) in values.iter().zip(back.iter()) {
            assert!((a - b).abs() <= a.abs() * 1e-3 + 1e-6);
        }
    }
}
