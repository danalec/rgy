// SPDX-License-Identifier: AGPL-3.0-only

//! The L2 normalization of an embedding.
//!
//! The design (§9.3) is explicit about it, and the explicitness is the
//! point: the sum of squares is accumulated in `f64` in a **fixed
//! sequential order**, a zero vector is refused, and the vector is scaled
//! by `1/sqrt`. The order is fixed because the vectors are compared across
//! runs and across hosts: a sum that is reassociated (by a compiler that
//! contracts, by a backend that vectorizes, by a thread that splits the
//! work) produces a different last bit, and a different last bit is a
//! different vector.
//!
//! Cosine therefore equals a plain dot product, and the quantization range
//! is `[-1, 1]`.

/// Normalizes a vector in place, and says whether it could.
///
/// The accumulation is in `f64`, in order, over the slice as it is given.
/// A zero vector — or one whose sum of squares is below the floor — is
/// refused and left untouched: a zero vector has an undefined cosine, it
/// pollutes the neighbour list, and the caller drops it and counts it.
///
/// The return value is the tag of the normalization: `true` means the
/// vector is unit length now, `false` means it was refused.
#[inline]
fn sqrt_f64_pure(x: f64) -> f64 {
    if x <= 0.0 || x.is_nan() || x.is_infinite() {
        return x;
    }
    let mut scaled = x;
    let mut post_scale = 1.0f64;
    if scaled.to_bits() < 0x0010_0000_0000_0000 {
        scaled *= 18014398509481984.0;
        post_scale = 1.0 / 134217728.0;
    }
    let mut y = f64::from_bits((scaled.to_bits() >> 1).wrapping_add(0x1ff8_0000_0000_0000));
    y = 0.5 * (y + scaled / y);
    y = 0.5 * (y + scaled / y);
    y = 0.5 * (y + scaled / y);
    y = 0.5 * (y + scaled / y);
    y = 0.5 * (y + scaled / y);
    y * post_scale
}

pub fn l2_normalize_in_place(v: &mut [f32]) -> bool {
    let mut ss = 0.0f64;
    for x in v.iter() {
        ss += (*x as f64) * (*x as f64);
    }
    if ss <= 1e-24 {
        return false;
    }
    let inv = 1.0 / sqrt_f64_pure(ss);
    for x in v.iter_mut() {
        *x = (*x as f64 * inv) as f32;
    }
    true
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    /// The norm of a normalized vector is one.
    #[test]
    fn the_result_is_unit_length() {
        let mut v = [3.0f32, 4.0, 0.0, -12.5];
        assert!(l2_normalize_in_place(&mut v));
        let norm: f64 = v
            .iter()
            .map(|x| (*x as f64) * (*x as f64))
            .sum::<f64>()
            .sqrt();
        assert!((norm - 1.0).abs() < 1e-6, "norm was {norm}");
    }

    /// A zero vector is refused, and it stays as it was.
    #[test]
    fn a_zero_vector_is_refused() {
        let mut v = [0.0f32; 8];
        assert!(!l2_normalize_in_place(&mut v));
        assert_eq!(v, [0.0f32; 8]);
        let mut tiny = [1e-30f32; 4];
        assert!(!l2_normalize_in_place(&mut tiny));
    }

    /// Normalizing twice changes nothing: the operation is idempotent.
    #[test]
    fn the_operation_is_idempotent() {
        let mut v = [3.0f32, 4.0, 0.0, -12.5];
        assert!(l2_normalize_in_place(&mut v));
        let once = v;
        assert!(l2_normalize_in_place(&mut v));
        for (a, b) in once.iter().zip(v.iter()) {
            assert!((a - b).abs() < 1e-6, "{a} != {b}");
        }
    }

    /// The direction is preserved: the vector is scaled, not rebuilt.
    #[test]
    fn the_direction_is_preserved() {
        let mut v = [1.0f32, 2.0, 3.0];
        let before = [v[0], v[1], v[2]];
        assert!(l2_normalize_in_place(&mut v));
        let scale = v[0] / before[0];
        for i in 0..3 {
            assert!((v[i] - before[i] * scale).abs() < 1e-6);
        }
    }

    /// The accumulation is in `f64`: a vector whose squares overflow `f32`
    /// is still normalized.
    #[test]
    fn the_accumulation_is_in_f64() {
        let mut v = [1e20f32, 1e20, 1e20, 1e20];
        assert!(l2_normalize_in_place(&mut v));
        let norm: f64 = v
            .iter()
            .map(|x| (*x as f64) * (*x as f64))
            .sum::<f64>()
            .sqrt();
        assert!((norm - 1.0).abs() < 1e-6, "norm was {norm}");
    }

    /// An empty vector has no direction and is refused.
    #[test]
    fn an_empty_vector_is_refused() {
        let mut v: [f32; 0] = [];
        assert!(!l2_normalize_in_place(&mut v));
    }
}
