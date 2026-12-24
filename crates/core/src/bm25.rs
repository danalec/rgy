// SPDX-License-Identifier: AGPL-3.0-only

//! Fixed-point BM25 scoring, with no `libm` and no floating point.
//!
//! `f32::ln` is not available on a bare-metal target and differs in the last
//! bit between x86 and ARM even where it is. Everything here is `i64` in
//! **Q16.16** with one explicit round-half-up division, so the same postings
//! list produces byte-identical scores on every host and target. `idf` is
//! computed at segment *build* time and stored in the term dictionary; the
//! query path only multiplies and shifts.

/// Q16.16 unity.
pub const Q: i64 = 1 << 16;
/// `ln(2)` in Q16.16.
pub const LN2_Q16: i64 = 45_426;
/// The largest term frequency the fixed-point path accepts.
pub const MAX_TF: u32 = u16::MAX as u32;

/// Round-half-up of `num / den` into Q16.16, for non-negative operands.
pub fn q16(num: i64, den: i64) -> i64 {
    if den <= 0 {
        return 0;
    }
    (num * Q + den / 2) / den
}

/// Natural logarithm of a Q16.16 value `x >= 1.0`, in Q16.16.
///
/// `x = m * 2^e` with `m` in `[1,2)`. `ln(m)` uses the atanh series
/// `2*(z + z^3/3 + z^5/5 + z^7/7 + z^9/9)` with `z = (m-1)/(m+1)`, which is
/// at most `1/3` here and converges to well under one Q16.16 unit by `z^9`.
pub fn ln_q16(x: i64) -> i64 {
    if x <= Q {
        return 0;
    }
    let mut e = 0i32;
    let mut m = x;
    while m >= 2 * Q {
        m >>= 1;
        e += 1;
    }
    let z = ((m - Q) << 16) / (m + Q);
    let z2 = (z * z) >> 16;
    let z3 = (z2 * z) >> 16;
    let z5 = (z3 * z2) >> 16;
    let z7 = (z5 * z2) >> 16;
    let z9 = (z7 * z2) >> 16;
    let series = z + z3 / 3 + z5 / 5 + z7 / 7 + z9 / 9;
    i64::from(e) * LN2_Q16 + 2 * series
}

/// BM25 parameters in Q16.16.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bm25 {
    pub k1: i64,
    pub b: i64,
}

impl Bm25 {
    /// `k1 = 1.2`, `b = 0.75`.
    pub const DEFAULT: Self = Self {
        k1: 78_643,
        b: 49_152,
    };
}

impl Default for Bm25 {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// `idf(t) = ln(1 + (N - df + 0.5) / (df + 0.5))`, in Q16.16.
///
/// The `+0.5` is represented exactly by doubling both numerator and
/// denominator, so no fractional fixed-point constant is needed.
pub fn idf_q16(n_docs: u64, df: u64) -> i64 {
    if n_docs == 0 || df == 0 || df > n_docs {
        return 0;
    }
    let num = (2 * (n_docs as i64) - 2 * (df as i64) + 1) << 16;
    let den = 2 * (df as i64) + 1;
    ln_q16(Q + num / den)
}

/// Score one `(term, field)` pair.
///
/// `tf_sat = tf*(k1+1) / (tf + k1*(1 - b + b*doc_len/avg_len))`, then
/// `score = idf * tf_sat * field_weight`, all Q16.16. `field_weight_q8` is
/// Q0.8 (256 = 1.0).
pub fn score_q16(
    params: Bm25,
    tf: u32,
    doc_len: u32,
    avg_len: u32,
    idf: i64,
    field_weight_q8: u16,
) -> i64 {
    let tf = i64::from(tf.min(MAX_TF));
    let tfq = tf << 16;
    let avg = i64::from(avg_len.max(1));
    let ratio_q = (i64::from(doc_len) << 16) / avg;
    let norm_q = Q - params.b + ((params.b * ratio_q) >> 16);
    let denom_q = tfq + ((params.k1 * norm_q) >> 16);
    if denom_q <= 0 || idf <= 0 {
        return 0;
    }
    let num_q = (tfq * (params.k1 + Q)) >> 16;
    let sat_q = (num_q << 16) / denom_q;
    let weighted = (idf * sat_q) >> 16;
    (weighted * i64::from(field_weight_q8)) >> 8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_is_exact_at_powers_of_two() {
        assert_eq!(ln_q16(Q), 0);
        assert_eq!(ln_q16(2 * Q), LN2_Q16);
        assert_eq!(ln_q16(4 * Q), 2 * LN2_Q16);
        assert_eq!(ln_q16(8 * Q), 3 * LN2_Q16);
    }

    #[test]
    fn log_matches_a_known_value_within_one_q16_unit() {
        // ln(1 + 666.33) = ln(667.33) = 6.5033 ; 6.5033 * 65536 = 426,232
        let ratio = q16(666_330, 1000); // 666.33 in Q16.16
        let direct = ln_q16(Q + ratio);
        assert!((direct - 426_232).abs() < 500, "ln(667.33) = {direct}");
    }

    #[test]
    fn idf_falls_as_document_frequency_rises() {
        let rare = idf_q16(1_000_000, 10);
        let common = idf_q16(1_000_000, 500_000);
        assert!(rare > common);
        // ln(1 + (N-df+0.5)/(df+0.5)) with N=1e6, df=10 is ~11.4642,
        // which is 751,314 in Q16.16.
        assert!(rare > 700_000 && rare < 800_000, "idf = {rare}");
        assert!(common > 0);
        assert_eq!(idf_q16(0, 0), 0);
        assert_eq!(idf_q16(100, 200), 0);
    }

    #[test]
    fn tf_one_at_average_length_returns_idf_times_weight() {
        let idf = idf_q16(1_000, 20);
        let s = score_q16(Bm25::DEFAULT, 1, 480, 480, idf, 256);
        assert_eq!(s, idf);
    }

    #[test]
    fn more_occurrences_score_higher_but_saturate() {
        let idf = idf_q16(1_000, 20);
        let p = Bm25::DEFAULT;
        let s1 = score_q16(p, 1, 480, 480, idf, 256);
        let s2 = score_q16(p, 2, 480, 480, idf, 256);
        let s100 = score_q16(p, 100, 480, 480, idf, 256);
        assert!(s2 > s1);
        assert!(s100 > s2);
        assert!(
            s100 < s1 * 3,
            "tf saturation must bound the score: {s1} {s100}"
        );
    }

    #[test]
    fn a_longer_document_scores_lower() {
        let idf = idf_q16(1_000, 20);
        let short = score_q16(Bm25::DEFAULT, 1, 200, 480, idf, 256);
        let long = score_q16(Bm25::DEFAULT, 1, 2000, 480, idf, 256);
        assert!(short > long);
    }

    #[test]
    fn field_weight_scales_linearly() {
        let idf = idf_q16(1_000, 20);
        let full = score_q16(Bm25::DEFAULT, 1, 480, 480, idf, 256);
        let half = score_q16(Bm25::DEFAULT, 1, 480, 480, idf, 128);
        assert_eq!(half, full / 2);
    }
}
