// SPDX-License-Identifier: AGPL-3.0-only

//! Encode dense sign bits as Unicode CJK Unified Ideographs (`U+4E00..=U+9FFF`)
//! for inverted-index (BM25) pseudo-semantic retrieval ("the Chinese characters trick").
//!
//! Each quantized band `(band_idx, code)` maps bijectively onto one 3-byte UTF-8
//! codepoint inside the 20,992-character BMP CJK block (`0x4E00..=0x9FFF`).
//! Space-separated ideographs pass unmodified through `token::tokenize` as single
//! terms into `LexicalBuilder` and `SegmentLexical`.

use alloc::vec::Vec;

/// First CJK Unified Ideograph codepoint used by the codec (`U+4E00`, 3 UTF-8 bytes).
pub const CJK_BASE: u32 = 0x4E00;

/// Total number of codepoints in `U+4E00..=U+9FFF` (`0x9FFF - 0x4E00 + 1`).
pub const CJK_CAPACITY: usize = 20_992;

/// Configuration for partitioning a dense vector's sign bits into CJK bands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CjkEncodingConfig {
    /// Number of independent bands (one ideograph token emitted per band).
    pub bands: usize,
    /// Number of bits packed into each band (`2^bits_per_band` symbols per band).
    pub bits_per_band: usize,
}

impl CjkEncodingConfig {
    /// 32 bands × 8 bits = 256 bits across 8,192 distinct ideographs (`U+4E00..=U+6DFF`).
    pub const BANDS32_BITS8: Self = Self {
        bands: 32,
        bits_per_band: 8,
    };

    /// 64 bands × 4 bits = 256 bits across 1,024 distinct ideographs (`U+4E00..=U+51FF`).
    pub const BANDS64_BITS4: Self = Self {
        bands: 64,
        bits_per_band: 4,
    };

    /// 64 bands × 6 bits = 384 bits across 4,096 distinct ideographs (`U+4E00..=U+5DFF`).
    pub const BANDS64_BITS6: Self = Self {
        bands: 64,
        bits_per_band: 6,
    };

    /// Construct a validated configuration, returning `None` if vocabulary capacity overflows.
    pub const fn new(bands: usize, bits_per_band: usize) -> Option<Self> {
        let cfg = Self {
            bands,
            bits_per_band,
        };
        if cfg.is_valid() { Some(cfg) } else { None }
    }

    /// Whether `bands * 2^bits_per_band` fits within `U+4E00..=U+9FFF`.
    pub const fn is_valid(&self) -> bool {
        if self.bands == 0 || self.bits_per_band == 0 || self.bits_per_band > 10 {
            return false;
        }
        let per_band = 1usize << self.bits_per_band;
        match self.bands.checked_mul(per_band) {
            Some(total) => total <= CJK_CAPACITY,
            None => false,
        }
    }

    /// Number of distinct symbols required in the inverted term dictionary.
    pub const fn vocab_size(&self) -> usize {
        self.bands * (1usize << self.bits_per_band)
    }
}

/// Pack a dense vector's sign bits into one CJK ideograph UTF-8 triple per band.
///
/// If `vec.len()` exceeds `cfg.bands * cfg.bits_per_band`, remaining dimensions are
/// XOR-folded cyclically into earlier bit slots so every coordinate contributes.
pub fn encode_vector_cjk_terms(vec: &[f32], cfg: CjkEncodingConfig) -> Vec<[u8; 3]> {
    if !cfg.is_valid() {
        return Vec::new();
    }
    let total_bits = cfg.bands * cfg.bits_per_band;
    let mut packed_bits = alloc::vec![0u8; total_bits];
    for (idx, &val) in vec.iter().enumerate() {
        let sign = u8::from(val >= 0.0);
        if idx < total_bits {
            packed_bits[idx] = sign;
        } else {
            packed_bits[idx % total_bits] ^= sign;
        }
    }

    let mut out = Vec::with_capacity(cfg.bands);
    for band in 0..cfg.bands {
        let start = band * cfg.bits_per_band;
        let mut code = 0u32;
        for bit in 0..cfg.bits_per_band {
            code |= u32::from(packed_bits[start + bit]) << bit;
        }
        let sym_idx = ((band as u32) << cfg.bits_per_band) | code;
        let cp = CJK_BASE + sym_idx;
        if let Some(ch) = char::from_u32(cp) {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            if s.len() == 3 {
                out.push([buf[0], buf[1], buf[2]]);
            }
        }
    }
    out
}

/// Encode a dense vector into a space-separated UTF-8 string of CJK ideographs
/// directly indexable by [`crate::lexical::LexicalBuilder`] and searchable with
/// [`crate::lexical::SegmentLexical`].
pub fn encode_vector_cjk_text(vec: &[f32], cfg: CjkEncodingConfig) -> Vec<u8> {
    let terms = encode_vector_cjk_terms(vec, cfg);
    let mut out = Vec::with_capacity(terms.len() * 4);
    for (i, term) in terms.iter().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        out.extend_from_slice(term);
    }
    out
}

/// Inverse mapping from a 3-byte CJK ideograph term back to `(band, code)`.
pub fn decode_cjk_term(bytes: &[u8; 3], cfg: CjkEncodingConfig) -> Option<(usize, u16)> {
    if !cfg.is_valid() {
        return None;
    }
    let s = core::str::from_utf8(bytes).ok()?;
    let mut chars = s.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let cp = ch as u32;
    if cp < CJK_BASE || (cp - CJK_BASE) as usize >= cfg.vocab_size() {
        return None;
    }
    let idx = cp - CJK_BASE;
    let mask = (1u32 << cfg.bits_per_band) - 1;
    let band = (idx >> cfg.bits_per_band) as usize;
    let code = (idx & mask) as u16;
    Some((band, code))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::folded_terms;

    #[test]
    fn encode_and_decode_round_trip_across_presets() {
        let vec: Vec<f32> = (0..384)
            .map(|i| if (i * 7 + 3) % 5 < 2 { 0.42 } else { -0.42 })
            .collect();

        for cfg in [
            CjkEncodingConfig::BANDS32_BITS8,
            CjkEncodingConfig::BANDS64_BITS4,
            CjkEncodingConfig::BANDS64_BITS6,
        ] {
            assert!(cfg.is_valid());
            let terms = encode_vector_cjk_terms(&vec, cfg);
            assert_eq!(terms.len(), cfg.bands);

            let mut seen_bands = Vec::new();
            for (expected_band, term) in terms.iter().enumerate() {
                let s = core::str::from_utf8(term).expect("valid utf8");
                let ch = s.chars().next().expect("single char");
                let cp = ch as u32;
                assert!((CJK_BASE..CJK_BASE + CJK_CAPACITY as u32).contains(&cp));
                let (band, _code) = decode_cjk_term(term, cfg).expect("decode succeeds");
                assert_eq!(band, expected_band);
                assert!(!seen_bands.contains(&band));
                seen_bands.push(band);
            }
        }
    }

    #[test]
    fn encoded_text_tokenizes_one_term_per_band_deterministically() {
        let mut a = vec![1.0f32; 256];
        for (i, x) in a.iter_mut().enumerate() {
            if i % 3 == 0 {
                *x = -1.0;
            }
        }
        let mut b = a.clone();
        b[0] = -b[0]; // flip 1 bit -> only band 0 changes

        let text_a = encode_vector_cjk_text(&a, CjkEncodingConfig::BANDS64_BITS4);
        let text_b = encode_vector_cjk_text(&b, CjkEncodingConfig::BANDS64_BITS4);
        let terms_a = folded_terms(&text_a);
        let terms_b = folded_terms(&text_b);
        assert_eq!(terms_a.len(), 64);
        assert_eq!(terms_b.len(), 64);
        assert_ne!(terms_a[0], terms_b[0]);
        assert_eq!(terms_a[1..], terms_b[1..]);
    }

    #[test]
    fn invalid_configs_are_rejected() {
        assert!(CjkEncodingConfig::new(0, 4).is_none());
        assert!(CjkEncodingConfig::new(64, 0).is_none());
        assert!(CjkEncodingConfig::new(64, 9).is_none()); // 64 * 512 = 32768 > 20992
        assert!(
            encode_vector_cjk_terms(
                &[1.0; 16],
                CjkEncodingConfig {
                    bands: 64,
                    bits_per_band: 9
                }
            )
            .is_empty()
        );
    }
}
