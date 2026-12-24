// SPDX-License-Identifier: AGPL-3.0-only

//! Vector quantization: the storage forms and the distance kernels.
//!
//! Three storage forms live here:
//!
//! * **int8** — a vector is a row of `i8` codes plus a scale. The scale is
//!   either per row (the tight fit) or global (one scale for the whole
//!   index, which is what makes two dots comparable).
//! * **f16** — a vector is a row of `u16` binary16 bit patterns.
//! * **PQ** — a product quantiser, which lives in [`crate::ivf`] because it
//!   owns its codebook.
//!
//! Every kernel has a scalar reference in [`scalar`] and a SIMD form in
//! [`distance`]; the scalar one is the oracle the SIMD ones are tested
//! against.
//!
//! # The global step
//!
//! The embeddings the index stores are L2-normalised, so their components
//! lie in `[-1, 1]`. A step of `1/127` maps that range onto the int8
//! range without clipping, and `127` is the largest symmetric int8
//! magnitude, so the codes stay clear of `-128`. The step in Q16.16 is
//! `65536/127` rounded to the nearest integer: 516.

pub mod binary;
pub mod distance;
pub mod f16;
pub mod matryoshka;
pub mod rabitq;
pub mod scalar;

/// The A/B measurement of the kernels over the tree's real corpus.
///
/// Test-only and `#[ignore]`d: it reads `eval/real-corpus`, builds a real
/// graph and prints timings, so the gate must not wait for it.
#[cfg(test)]
mod measure;

/// Round a float to the nearest integer, halves away from zero.
///
/// `core` has no `f32::round`, `floor` or `trunc`, so the rounding is done
/// on the bit pattern: the exponent and the mantissa are separated, the
/// implicit leading bit is made explicit, and the discarded bits are
/// rounded with the "half away from zero" rule.
///
/// A value that is not finite saturates: an infinity becomes the largest
/// (or smallest) integer, and a NaN becomes zero.
pub fn round_to_i64(value: f32) -> i64 {
    if !value.is_finite() {
        return if value.is_nan() {
            0
        } else if value > 0.0 {
            i64::MAX
        } else {
            i64::MIN
        };
    }
    let bits = value.to_bits();
    let negative = (bits >> 31) & 1 == 1;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = i64::from(bits & 0x007f_ffff);
    if exp == 0 {
        // A zero or a subnormal: the magnitude is below 1, so it rounds
        // to zero.
        return 0;
    }
    let e = exp - 127;
    if e >= 63 {
        return if negative { i64::MIN } else { i64::MAX };
    }
    // The value is `m * 2^(e - 23)` with `m` in `[2^23, 2^24)`.
    let mut m = mant | 0x0080_0000;
    if e < 0 {
        // The magnitude is below one: only `0.5` and above reaches one.
        return if e == -1 && !negative {
            1
        } else if e == -1 {
            -1
        } else {
            0
        };
    }
    if e < 23 {
        let shift = 23 - e;
        let dropped = m & ((1i64 << shift) - 1);
        m >>= shift;
        let half = 1i64 << (shift - 1);
        if dropped > half || (dropped == half && (m & 1) == 1) {
            m += 1;
        }
    } else if e > 23 {
        m <<= e - 23;
    }
    if negative { -m } else { m }
}

/// Round a float to the nearest integer, halves away from zero, as an
/// `i32`.
pub fn round_to_i32(value: f32) -> i32 {
    round_to_i64(value).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// A quantisation step, in Q16.16 fixed point.
///
/// A code `c` stands for the value `c * step`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct ScaleQ16(pub u32);

impl ScaleQ16 {
    /// One, in Q16.16.
    pub const ONE: Self = Self(1 << 16);

    /// The global step for L2-normalised vectors: `1/127` in Q16.16.
    ///
    /// `65536/127` is `516.03`, so the stored step is `516`; the relative
    /// error of the reconstruction is `6.1e-5`, far below the `0.5%` the
    /// design budgets for int8 cosine.
    pub const NORMALISED: Self = Self(516);

    /// The scale from a raw Q16.16 value.
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// The raw Q16.16 value.
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// The step as a float.
    pub fn to_f32(self) -> f32 {
        self.0 as f32 / 65536.0
    }

    /// The step from a float, rounded to Q16.16.
    ///
    /// A step that is not positive becomes zero: a negative step would
    /// flip the sign of every score.
    pub fn from_f32(value: f32) -> Self {
        if value.is_nan() || value <= 0.0 {
            return Self(0);
        }
        Self(round_to_i64(value * 65536.0).clamp(0, i64::from(u32::MAX)) as u32)
    }
}

/// The largest magnitude in a vector.
pub fn max_abs(v: &[f32]) -> f32 {
    let mut max = 0.0f32;
    for &x in v {
        let a = x.abs();
        if a > max {
            max = a;
        }
    }
    max
}

/// The per-row scale of a vector: its largest magnitude, mapped to 127.
///
/// A vector whose largest magnitude is zero gets the step one, so the
/// quantisation does not divide by zero.
pub fn row_scale(v: &[f32]) -> ScaleQ16 {
    let max = max_abs(v);
    if max <= 0.0 {
        return ScaleQ16::ONE;
    }
    ScaleQ16::from_f32(max / 127.0)
}

/// Quantise a vector with a global step.
///
/// The codes are `round(v / step)`, clamped to `[-127, 127]`. The clamp
/// keeps the codes clear of `-128`, which the sign-and-magnitude SIMD
/// kernels rely on.
pub fn quantize_global(v: &[f32], scale: ScaleQ16, out: &mut [i8]) {
    let n = v.len().min(out.len());
    if scale.raw() == 0 {
        for slot in out.iter_mut().take(n) {
            *slot = 0;
        }
        return;
    }
    let step = scale.to_f32();
    for (slot, &x) in out.iter_mut().take(n).zip(v.iter()) {
        let c = round_to_i32(x / step);
        *slot = c.clamp(-127, 127) as i8;
    }
}

/// Quantise a vector with its own per-row scale, and return the scale.
pub fn quantize_row(v: &[f32], out: &mut [i8]) -> ScaleQ16 {
    let scale = row_scale(v);
    quantize_global(v, scale, out);
    scale
}

/// The squared L2 norm of a vector.
pub fn norm_squared(v: &[f32]) -> f32 {
    let mut acc = 0.0f32;
    for &x in v {
        acc += x * x;
    }
    acc
}

/// Round `value` up to a multiple of `align`, which must be a power of two.
pub fn align_up(value: usize, align: usize) -> usize {
    debug_assert!(
        align.is_power_of_two(),
        "the alignment must be a power of two"
    );
    let mask = align - 1;
    (value + mask) & !mask
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_global_step_maps_the_unit_range_onto_the_codes() {
        let step = ScaleQ16::NORMALISED;
        let mut codes = [0i8; 3];
        quantize_global(&[1.0, -1.0, 0.0], step, &mut codes);
        assert_eq!(codes, [127, -127, 0]);
    }

    #[test]
    fn the_codes_never_reach_minus_128() {
        let step = ScaleQ16::NORMALISED;
        let mut codes = [0i8; 2];
        quantize_global(&[-100.0, 100.0], step, &mut codes);
        assert_eq!(codes, [-127, 127]);
    }

    #[test]
    fn the_per_row_scale_fits_the_row() {
        let v = [0.5f32, -0.25, 0.125];
        let mut codes = [0i8; 3];
        let scale = quantize_row(&v, &mut codes);
        assert_eq!(codes, [127, -64, 32]);
        assert_eq!(scale, ScaleQ16::from_f32(0.5 / 127.0));
    }

    #[test]
    fn a_zero_vector_does_not_divide_by_zero() {
        let mut codes = [7i8; 3];
        let scale = quantize_row(&[0.0, 0.0, 0.0], &mut codes);
        assert_eq!(codes, [0, 0, 0]);
        assert_eq!(scale, ScaleQ16::ONE);
    }

    #[test]
    fn alignment_rounds_up_to_the_next_multiple() {
        assert_eq!(align_up(0, 64), 0);
        assert_eq!(align_up(1, 64), 64);
        assert_eq!(align_up(64, 64), 64);
        assert_eq!(align_up(65, 64), 128);
    }
}
