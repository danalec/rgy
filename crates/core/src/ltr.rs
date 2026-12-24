// SPDX-License-Identifier: AGPL-3.0-only

//! Lightweight `< 1 ms` multilingual Stage-2 Learning-to-Rank (LTR) model.
//!
//! Pure `#![no_std]` integer + `f32` MLP inference synchronized bit-for-bit
//! with `assets/models/multilingual_ltr_v1.onnx` (`16 -> 16 (ReLU) -> 1`),
//! covering all 126 natural languages in [`crate::lang::LangId::ALL_NATURAL`]
//! across every major script family plus `Code` and `LANG_FLAG_MIXED`,
//! together with an on-device `#![no_std]` pairwise RankNet SGD calibrator
//! and `RGLR` binary weight codec.

use crate::format::crc32;
use crate::lang::{LANG_FLAG_CODE_HEAVY, LANG_FLAG_MIXED, LangId};

/// Magic header for serialized calibrated [`LtrModel`] blobs.
pub const LTR_BLOB_MAGIC: &[u8; 4] = b"RGLR";
/// Current binary format version for [`LtrModel::encode_bytes`].
pub const LTR_BLOB_VERSION: u32 = 1;
/// Exact serialized byte length of an [`LtrModel`] (`header + 289 f32s + crc32`).
pub const LTR_BLOB_BYTES: usize =
    8 + (LTR_FEATURES * LTR_HIDDEN + LTR_HIDDEN + LTR_HIDDEN + 1) * 4 + 4;

/// Fixed feature count expected by both [`extract_features`] and the ONNX graph.
pub const LTR_FEATURES: usize = 16;
/// Hidden width of the two-layer ReLU MLP.
pub const LTR_HIDDEN: usize = 16;

/// SHA-256 digest of `assets/models/multilingual_ltr_v1.onnx`.
pub const MULTILINGUAL_V1_ONNX_SHA256: &str =
    "c44c9fb7d6e658b7fd4aaa2dca30f07b0e1f5cce0d35c45b6ab05f4520e80e9f";

/// Candidate signals consumed by [`extract_features`].
#[derive(Debug, Clone, Copy)]
pub struct LtrInput<'a> {
    /// Calibrated exact-arm contribution in Q16.16 (`0..=65536`).
    pub exact_cal_q16: i64,
    /// Calibrated lexical-arm contribution in Q16.16 (`0..=65536`).
    pub lexical_cal_q16: i64,
    /// Calibrated dense-arm contribution in Q16.16 (`0..=65536`).
    pub dense_cal_q16: i64,
    /// Calibrated RRF contribution in Q16.16 (`0..=65536`).
    pub rrf_cal_q16: i64,
    /// Number of retrieval arms that hit this candidate.
    pub hit_arms: u8,
    /// Number of active retrieval arms for this query.
    pub active_arms: u8,
    /// Detected language of the candidate chunk.
    pub doc_lang: LangId,
    /// Detected language of the user query.
    pub query_lang: LangId,
    /// Ordered language preference from the active tab or `--lang-order`.
    pub lang_order: &'a [LangId],
    /// Language detection confidence in Q0.8 (`0..=255`).
    pub doc_lang_conf_q8: u8,
    /// Language flags (`LANG_FLAG_MIXED`, `LANG_FLAG_CODE_HEAVY`, ...).
    pub doc_lang_flags: u8,
    /// Chunk ordinal within the file (`0` = opening chunk).
    pub ordinal: u32,
    /// Whether the candidate's semantic contribution is stale.
    pub stale: bool,
}

#[inline]
fn q16_unit(v: i64) -> f32 {
    ((v as f32) / 65_536.0).clamp(0.0, 1.0)
}

/// Extract the 16 normalized LTR features matching `scripts/train_multilingual_ltr.py`.
pub fn extract_features(input: &LtrInput<'_>) -> [f32; LTR_FEATURES] {
    let ex = q16_unit(input.exact_cal_q16);
    let lx = q16_unit(input.lexical_cal_q16);
    let dn = q16_unit(input.dense_cal_q16);
    let rf = q16_unit(input.rrf_cal_q16);

    let arm_agree = if input.active_arms > 0 {
        f32::from(input.hit_arms.min(input.active_arms)) / f32::from(input.active_arms)
    } else {
        0.0
    };

    let both_nat = input.doc_lang.is_natural() && input.query_lang.is_natural();
    let cross_lingual_dense = if both_nat && input.doc_lang != input.query_lang {
        dn * (1.0 - lx)
    } else {
        0.0
    };

    let q_doc_match = if input.doc_lang == LangId::Unknown {
        0.5
    } else if both_nat && input.doc_lang == input.query_lang {
        1.0
    } else {
        0.0
    };

    let same_fam = if both_nat && input.doc_lang.script_family() == input.query_lang.script_family()
    {
        1.0
    } else {
        0.0
    };

    let mut pref_score = 0.0f32;
    if !input.lang_order.is_empty() && input.doc_lang.is_natural() {
        for (rank, &pref) in input.lang_order.iter().take(8).enumerate() {
            if pref == input.doc_lang {
                pref_score = 1.0 / (1.0 + 0.45 * (rank as f32));
                break;
            }
        }
    }
    let pref_active = if input.lang_order.is_empty() {
        0.0
    } else {
        1.0
    };

    let conf = f32::from(input.doc_lang_conf_q8) / 255.0;
    let is_mixed = if (input.doc_lang_flags & LANG_FLAG_MIXED) != 0 {
        1.0
    } else {
        0.0
    };
    let is_code =
        if input.doc_lang == LangId::Code || (input.doc_lang_flags & LANG_FLAG_CODE_HEAVY) != 0 {
            1.0
        } else {
            0.0
        };
    let is_unspaced =
        if input.doc_lang.is_cjk_or_unspaced() || input.query_lang.is_cjk_or_unspaced() {
            1.0
        } else {
            0.0
        };
    let is_first = 1.0 / (1.0 + (input.ordinal.min(64) as f32));
    let is_fresh = if input.stale { 0.0 } else { 1.0 };

    [
        ex,
        lx,
        dn,
        rf,
        arm_agree,
        cross_lingual_dense,
        q_doc_match,
        same_fam,
        pref_score,
        pref_active,
        conf,
        is_mixed,
        is_code,
        is_unspaced,
        is_first,
        is_fresh,
    ]
}

/// Two-layer ReLU MLP weights (`[16 -> 16 -> 1]`) for Stage-2 LTR scoring.
#[derive(Debug, Clone, Copy)]
pub struct LtrModel {
    pub w1: [[f32; LTR_HIDDEN]; LTR_FEATURES],
    pub b1: [f32; LTR_HIDDEN],
    pub w2: [f32; LTR_HIDDEN],
    pub b2: f32,
}

impl LtrModel {
    /// Score a single 16-feature vector (`features * W1 + B1 -> ReLU -> * W2 + B2`).
    #[inline]
    pub fn score(&self, features: &[f32; LTR_FEATURES]) -> f32 {
        let mut hidden = self.b1;
        for (i, &x) in features.iter().enumerate() {
            let row = &self.w1[i];
            for (h, &w) in hidden.iter_mut().zip(row.iter()) {
                *h += x * w;
            }
        }
        let mut out = self.b2;
        for (j, &h) in hidden.iter().enumerate() {
            if h > 0.0 {
                out += h * self.w2[j];
            }
        }
        out
    }

    /// Score and quantize to Q16.16 (`65536 = 1.0`) without `std`.
    #[inline]
    pub fn score_q16(&self, features: &[f32; LTR_FEATURES]) -> i64 {
        let scaled = self.score(features).clamp(-1024.0, 1024.0) * 65_536.0;
        if scaled >= 0.0 {
            (scaled + 0.5) as i64
        } else {
            (scaled - 0.5) as i64
        }
    }

    /// Evaluate the weighted mean RankNet logistic loss across pairwise preferences.
    pub fn pairwise_loss(&self, pairs: &[LtrFeedbackPair]) -> f32 {
        let mut sum_loss = 0.0f32;
        let mut sum_w = 0.0f32;
        for pair in pairs {
            if pair.weight <= 0.0 {
                continue;
            }
            let diff = self.score(&pair.positive) - self.score(&pair.negative);
            sum_loss += pair.weight * softplus_neg(diff);
            sum_w += pair.weight;
        }
        if sum_w <= 0.0 { 0.0 } else { sum_loss / sum_w }
    }

    /// Calibrate weights on-device via deterministic `#![no_std]` pairwise RankNet SGD.
    ///
    /// Anchors weights toward `anchor` (typically `&MULTILINGUAL_V1`) via `l2_anchor`
    /// so small local feedback sets personalize ranking safely without forgetting the
    /// base multilingual ranking geometry.
    pub fn calibrate_ranknet(
        &mut self,
        pairs: &[LtrFeedbackPair],
        epochs: usize,
        learning_rate: f32,
        l2_anchor: f32,
        anchor: &LtrModel,
    ) -> LtrCalibStats {
        let initial_loss = self.pairwise_loss(pairs);
        if pairs.is_empty() || epochs == 0 || learning_rate <= 0.0 {
            return LtrCalibStats {
                initial_loss,
                final_loss: initial_loss,
                epochs_run: 0,
                pair_count: pairs.len(),
            };
        }

        let lr = learning_rate.clamp(1e-5, 0.5);
        let l2 = l2_anchor.max(0.0);

        for _ in 0..epochs {
            let mut gw1 = [[0.0f32; LTR_HIDDEN]; LTR_FEATURES];
            let mut gb1 = [0.0f32; LTR_HIDDEN];
            let mut gw2 = [0.0f32; LTR_HIDDEN];
            let mut gb2 = 0.0f32;
            let mut total_w = 0.0f32;

            for pair in pairs {
                if pair.weight <= 0.0 {
                    continue;
                }
                let (h_pos, s_pos) = self.forward_hidden(&pair.positive);
                let (h_neg, s_neg) = self.forward_hidden(&pair.negative);
                let diff = s_pos - s_neg;
                // d/d(diff) log(1 + exp(-diff)) = -sigmoid(-diff) = -(1 - sigmoid(diff)).
                let g = -sigmoid_f32(-diff) * pair.weight;
                total_w += pair.weight;

                // Output layer gradients (b2 cancels across s_pos - s_neg, kept zero).
                gb2 += 0.0;
                for j in 0..LTR_HIDDEN {
                    let act_pos = if h_pos[j] > 0.0 { h_pos[j] } else { 0.0 };
                    let act_neg = if h_neg[j] > 0.0 { h_neg[j] } else { 0.0 };
                    gw2[j] += g * (act_pos - act_neg);

                    let w2_j = self.w2[j];
                    let dp = if h_pos[j] > 0.0 { g * w2_j } else { 0.0 };
                    let dn = if h_neg[j] > 0.0 { -g * w2_j } else { 0.0 };
                    gb1[j] += dp + dn;
                    for (gw1_row, (&p, &n)) in gw1
                        .iter_mut()
                        .zip(pair.positive.iter().zip(pair.negative.iter()))
                    {
                        gw1_row[j] += dp * p + dn * n;
                    }
                }
            }

            if total_w <= 0.0 {
                break;
            }
            let inv_w = 1.0 / total_w;
            for ((w1_row, anc_row), g_row) in
                self.w1.iter_mut().zip(anchor.w1.iter()).zip(gw1.iter())
            {
                for ((w, &a), &g) in w1_row.iter_mut().zip(anc_row.iter()).zip(g_row.iter()) {
                    let grad = g * inv_w + l2 * (*w - a);
                    *w -= lr * grad.clamp(-5.0, 5.0);
                }
            }
            for j in 0..LTR_HIDDEN {
                let g_b1 = gb1[j] * inv_w + l2 * (self.b1[j] - anchor.b1[j]);
                self.b1[j] -= lr * g_b1.clamp(-5.0, 5.0);
                let g_w2 = gw2[j] * inv_w + l2 * (self.w2[j] - anchor.w2[j]);
                self.w2[j] -= lr * g_w2.clamp(-5.0, 5.0);
            }
            let g_b2 = gb2 * inv_w + l2 * (self.b2 - anchor.b2);
            self.b2 -= lr * g_b2.clamp(-5.0, 5.0);
        }

        LtrCalibStats {
            initial_loss,
            final_loss: self.pairwise_loss(pairs),
            epochs_run: epochs,
            pair_count: pairs.len(),
        }
    }

    #[inline]
    fn forward_hidden(&self, features: &[f32; LTR_FEATURES]) -> ([f32; LTR_HIDDEN], f32) {
        let mut hidden = self.b1;
        for (i, &x) in features.iter().enumerate() {
            let row = &self.w1[i];
            for (h, &w) in hidden.iter_mut().zip(row.iter()) {
                *h += x * w;
            }
        }
        let mut out = self.b2;
        for (j, &h) in hidden.iter().enumerate() {
            if h > 0.0 {
                out += h * self.w2[j];
            }
        }
        (hidden, out)
    }

    /// Encode this model into a checksummed `RGLR` v1 binary blob (`#![no_std]`).
    pub fn encode_bytes(&self) -> [u8; LTR_BLOB_BYTES] {
        let mut out = [0u8; LTR_BLOB_BYTES];
        out[0..4].copy_from_slice(LTR_BLOB_MAGIC);
        out[4..8].copy_from_slice(&LTR_BLOB_VERSION.to_le_bytes());
        let mut pos = 8usize;
        for row in &self.w1 {
            for &v in row {
                out[pos..pos + 4].copy_from_slice(&v.to_le_bytes());
                pos += 4;
            }
        }
        for &v in &self.b1 {
            out[pos..pos + 4].copy_from_slice(&v.to_le_bytes());
            pos += 4;
        }
        for &v in &self.w2 {
            out[pos..pos + 4].copy_from_slice(&v.to_le_bytes());
            pos += 4;
        }
        out[pos..pos + 4].copy_from_slice(&self.b2.to_le_bytes());
        pos += 4;
        let checksum = crc32(&out[..pos]);
        out[pos..pos + 4].copy_from_slice(&checksum.to_le_bytes());
        out
    }

    /// Decode and verify an `RGLR` v1 binary blob produced by [`Self::encode_bytes`].
    pub fn decode_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != LTR_BLOB_BYTES {
            return None;
        }
        if &bytes[0..4] != LTR_BLOB_MAGIC {
            return None;
        }
        let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if version != LTR_BLOB_VERSION {
            return None;
        }
        let payload_end = LTR_BLOB_BYTES - 4;
        let expected_crc = u32::from_le_bytes([
            bytes[payload_end],
            bytes[payload_end + 1],
            bytes[payload_end + 2],
            bytes[payload_end + 3],
        ]);
        if crc32(&bytes[..payload_end]) != expected_crc {
            return None;
        }
        let mut pos = 8usize;
        let read_f32 = |p: &mut usize| -> Option<f32> {
            let v = f32::from_le_bytes([bytes[*p], bytes[*p + 1], bytes[*p + 2], bytes[*p + 3]]);
            *p += 4;
            v.is_finite().then_some(v)
        };
        let mut w1 = [[0.0f32; LTR_HIDDEN]; LTR_FEATURES];
        for row in &mut w1 {
            for slot in row.iter_mut() {
                *slot = read_f32(&mut pos)?;
            }
        }
        let mut b1 = [0.0f32; LTR_HIDDEN];
        for slot in &mut b1 {
            *slot = read_f32(&mut pos)?;
        }
        let mut w2 = [0.0f32; LTR_HIDDEN];
        for slot in &mut w2 {
            *slot = read_f32(&mut pos)?;
        }
        let b2 = read_f32(&mut pos)?;
        Some(Self { w1, b1, w2, b2 })
    }
}

/// Pairwise user-preference sample (`positive` should rank above `negative`).
#[derive(Debug, Clone, Copy)]
pub struct LtrFeedbackPair {
    /// Feature vector of the preferred/clicked/starred document.
    pub positive: [f32; LTR_FEATURES],
    /// Feature vector of a skipped/lower-ranked candidate.
    pub negative: [f32; LTR_FEATURES],
    /// Sample weight (e.g. `1.0` for click, `2.0` for starred).
    pub weight: f32,
}

/// Summary statistics returned by [`LtrModel::calibrate_ranknet`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LtrCalibStats {
    pub initial_loss: f32,
    pub final_loss: f32,
    pub epochs_run: usize,
    pub pair_count: usize,
}

/// Pure `#![no_std]` fast `exp(x)` accurate to `< 1e-6` over `[-80, 80]`.
#[inline]
fn exp_f32(x: f32) -> f32 {
    let xc = x.clamp(-80.0, 80.0) as f64;
    let k = if xc >= 0.0 {
        (xc * core::f64::consts::LOG2_E + 0.5) as i32
    } else {
        (xc * core::f64::consts::LOG2_E - 0.5) as i32
    };
    let r = xc - (k as f64) * core::f64::consts::LN_2;
    let p = 1.0
        + r * (1.0
            + r * (0.5
                + r * (1.0 / 6.0 + r * (1.0 / 24.0 + r * (1.0 / 120.0 + r * (1.0 / 720.0))))));
    let scale = f64::from_bits(((k + 1023) as u64) << 52);
    (p * scale) as f32
}

/// Pure `#![no_std]` `ln(1 + x)` for `x in [0, 1]` via Padé/series approximation.
#[inline]
fn ln_1p_unit(x: f32) -> f32 {
    let t = (x as f64) / (2.0 + (x as f64));
    let t2 = t * t;
    (2.0 * t * (1.0 + t2 * (1.0 / 3.0 + t2 * (1.0 / 5.0 + t2 * (1.0 / 7.0))))) as f32
}

/// Pure `#![no_std]` `log(1 + exp(-x))` numerically stable for all `x`.
#[inline]
fn softplus_neg(x: f32) -> f32 {
    if x >= 0.0 {
        ln_1p_unit(exp_f32(-x))
    } else {
        -x + ln_1p_unit(exp_f32(x))
    }
}

/// Pure `#![no_std]` logistic sigmoid `1 / (1 + exp(-x))`.
#[inline]
fn sigmoid_f32(x: f32) -> f32 {
    if x >= 0.0 {
        1.0 / (1.0 + exp_f32(-x))
    } else {
        let e = exp_f32(x);
        e / (1.0 + e)
    }
}

/// Trained Stage-2 multilingual LTR model (`[16 -> 16 (ReLU) -> 1]`, rank-preserving
/// RankNet weights synchronized bit-for-bit with `assets/models/multilingual_ltr_v1.onnx`).
#[allow(clippy::excessive_precision)]
pub const MULTILINGUAL_V1: LtrModel = LtrModel {
    w1: [
        [
            -0.04452506825327873,
            -2.8225792205431517e-36,
            -0.18882790207862854,
            0.8715469837188721,
            -0.3600287139415741,
            0.1595393419265747,
            0.008431497029960155,
            -0.2333260029554367,
            -0.2831181585788727,
            0.146091490983963,
            -1.1360921159562573e-35,
            -1.4255606849449446e-35,
            0.34244802594184875,
            6.128566071819213e-35,
            0.8966724872589111,
            1.0281883478164673,
        ],
        [
            -0.018304025754332542,
            6.967647485171845e-35,
            -0.330814003944397,
            0.5818853378295898,
            -0.5019912719726562,
            0.0262906551361084,
            -0.1275603473186493,
            0.1816735416650772,
            -0.7308144569396973,
            -0.3551885187625885,
            1.925470881700816e-34,
            2.744700945387805e-16,
            0.2646035850048065,
            -6.523023634635527e-35,
            0.22437334060668945,
            1.1108158826828003,
        ],
        [
            -0.559644341468811,
            -1.0536924300425742e-35,
            -0.1438971906900406,
            0.26769402623176575,
            -0.5141403675079346,
            -0.08179216086864471,
            0.022665318101644516,
            -0.520703911781311,
            -0.3079947829246521,
            0.7259724140167236,
            -1.4931430005394613e-34,
            -6.842146413560977e-21,
            0.33653488755226135,
            -1.8033342635854957e-34,
            1.444644808769226,
            0.9925711750984192,
        ],
        [
            -0.387460857629776,
            -2.3046558571229453e-34,
            -0.36904042959213257,
            0.08752547949552536,
            -0.5857533812522888,
            0.0915752574801445,
            -0.40590885281562805,
            -0.21593894064426422,
            -1.2719191312789917,
            0.39959773421287537,
            -1.5672835185033606e-34,
            5.786057790227651e-31,
            0.088344506919384,
            -1.1362599309761897e-34,
            0.5895265936851501,
            1.3935322761535645,
        ],
        [
            -0.16076791286468506,
            -6.153342829505158e-34,
            -0.002696700394153595,
            0.2101907581090927,
            -0.06845913082361221,
            0.1096625030040741,
            -0.448961079120636,
            -0.7272084355354309,
            0.2999945282936096,
            0.3464432656764984,
            7.3807513271280775e-34,
            -1.725394863900679e-17,
            0.21625909209251404,
            -7.016711287760473e-34,
            0.3418935239315033,
            1.2376748323440552,
        ],
        [
            -0.0004128495347686112,
            -3.3301488635856547e-34,
            -0.16416002810001373,
            1.006514072418213,
            -0.18863917887210846,
            0.01391508523374796,
            -0.01711067371070385,
            -0.4101443290710449,
            -0.8718484044075012,
            0.5670366883277893,
            -3.8375023273051314e-35,
            7.085185670405795e-34,
            -0.29471611976623535,
            3.16674550609426e-34,
            0.5661470293998718,
            0.5559660792350769,
        ],
        [
            0.7602624297142029,
            6.434081530578363e-35,
            0.08190883696079254,
            0.26718708872795105,
            -0.04547093063592911,
            -0.024149278178811073,
            -0.029106730595231056,
            -0.20379357039928436,
            0.3343811333179474,
            0.26070094108581543,
            8.824708728252131e-35,
            -1.5272183318001436e-34,
            -0.12903732061386108,
            -7.967573030326689e-36,
            0.285265177488327,
            0.24659278988838196,
        ],
        [
            0.10900165140628815,
            7.663167059155498e-35,
            0.6148262619972229,
            0.3084651231765747,
            -0.15870071947574615,
            0.044555116444826126,
            0.4021359980106354,
            0.2801715135574341,
            -0.24303945899009705,
            0.041864264756441116,
            -3.1177574677899625e-34,
            1.8901594733604398e-35,
            0.06813818216323853,
            -2.797414249821143e-35,
            0.3464837074279785,
            -0.2847036123275757,
        ],
        [
            -0.06967484205961227,
            3.4077099093983285e-35,
            0.3213162124156952,
            -1.5826846361160278,
            -0.05356563255190849,
            -0.17707979679107666,
            -0.19193367660045624,
            -1.7033827304840088,
            -0.4497685432434082,
            -0.30515098571777344,
            -2.9705061373628354e-34,
            2.7952440622525595e-35,
            -0.9693811535835266,
            4.733304212944194e-35,
            0.6338788866996765,
            0.9385867118835449,
        ],
        [
            -0.3916536867618561,
            2.796491877056606e-35,
            0.11513852328062057,
            -0.2772866487503052,
            0.2546069324016571,
            -0.08209142088890076,
            -0.3419901132583618,
            0.3654046058654785,
            0.9084358215332031,
            -0.32359981536865234,
            -2.8901276359252195e-35,
            -8.92228929627592e-11,
            0.4796178340911865,
            -1.2120250188671238e-34,
            -0.028365708887577057,
            0.041300609707832336,
        ],
        [
            0.1699385941028595,
            -2.480538051421028e-34,
            -0.9018523693084717,
            -0.7371205687522888,
            0.274612158536911,
            0.00024482529261149466,
            0.11041062325239182,
            0.35717031359672546,
            -0.047088149935007095,
            -0.4841689467430115,
            -4.09257449952899e-34,
            1.6079379494549073e-10,
            0.244644433259964,
            -2.9868060195759173e-35,
            0.39712709188461304,
            0.6400019526481628,
        ],
        [
            -0.005733416881412268,
            -1.1773660012818762e-35,
            -0.3003998398780823,
            0.4227169454097748,
            0.7961326241493225,
            0.10571034252643585,
            0.06140180304646492,
            -0.2313472330570221,
            -0.02217215485870838,
            0.42721259593963623,
            -3.48381003900798e-36,
            -1.5905224908061403e-34,
            0.21417567133903503,
            3.260177619750143e-35,
            0.6612754464149475,
            -0.22612351179122925,
        ],
        [
            7.381459952775307e-35,
            -1.1260632062490276e-34,
            -0.00923040509223938,
            0.2038838267326355,
            -0.0953252911567688,
            0.03443938493728638,
            -2.067865965440405e-36,
            -0.12849357724189758,
            -0.2552650272846222,
            -0.07369214296340942,
            4.32112354731309e-35,
            2.2963312276835563e-35,
            0.005416268948465586,
            5.576361988486097e-34,
            -0.24081705510616302,
            -0.2233278751373291,
        ],
        [
            0.29640093445777893,
            5.176345049115489e-35,
            0.3950302302837372,
            -0.05714491382241249,
            -0.15939687192440033,
            0.11901749670505524,
            0.20821556448936462,
            0.6215072274208069,
            0.06231775879859924,
            -0.14683306217193604,
            -1.6336564754078468e-35,
            9.609596451909397e-11,
            -0.2306031435728073,
            1.0017667033598488e-35,
            0.2726373076438904,
            0.27499207854270935,
        ],
        [
            0.2502953112125397,
            3.607351324084926e-34,
            0.2284991294145584,
            0.10963600873947144,
            -0.21951411664485931,
            0.11855937540531158,
            -0.06965695321559906,
            0.584652304649353,
            0.3276445269584656,
            -0.6013434529304504,
            1.9291779362976036e-34,
            5.492027845243031e-35,
            0.10457658022642136,
            -1.3904921527933137e-34,
            0.4751600921154022,
            0.6327770352363586,
        ],
        [
            -0.06382430344820023,
            1.2735610288875612e-36,
            0.19934320449829102,
            0.27526992559432983,
            0.27459394931793213,
            -0.012951375916600227,
            -0.3065505027770996,
            0.4860258102416992,
            0.2216479629278183,
            0.09695359319448471,
            2.9413452965832704e-36,
            4.270933267569714e-34,
            0.30631840229034424,
            -9.391842852578763e-35,
            0.5917004346847534,
            0.685878574848175,
        ],
    ],
    b1: [
        0.08280380070209503,
        -0.11714838445186615,
        0.06856204569339752,
        -0.06700649112462997,
        0.046478889882564545,
        -0.1785726696252823,
        -0.16919110715389252,
        0.7955236434936523,
        0.694981038570404,
        0.014986463822424412,
        -0.07988312840461731,
        -0.11644871532917023,
        0.1617966592311859,
        -0.0770745724439621,
        0.12702196836471558,
        0.20502589643001556,
    ],
    w2: [
        -0.4777645766735077,
        -6.416154438167732e-34,
        -0.5048221349716187,
        1.1860467195510864,
        -0.48462191224098206,
        0.08964435756206512,
        0.1967858523130417,
        -1.1677441596984863,
        -0.9262513518333435,
        0.4028281569480896,
        1.3635162793574952e-34,
        -0.004257015883922577,
        -0.1560065895318985,
        -1.075036649518763e-34,
        1.5450639724731445,
        1.1744698286056519,
    ],
    b2: 0.0,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn score_doc(input: LtrInput<'_>) -> i64 {
        let feat = extract_features(&input);
        MULTILINGUAL_V1.score_q16(&feat)
    }

    #[test]
    fn all_57_natural_languages_respect_tab_order_on_equal_relevance() {
        for &preferred in LangId::ALL_NATURAL {
            let fallback = LangId::ALL_NATURAL
                .iter()
                .copied()
                .find(|&l| l != preferred)
                .unwrap();
            let third = LangId::ALL_NATURAL
                .iter()
                .copied()
                .find(|&l| l != preferred && l != fallback)
                .unwrap();
            let order = [preferred, fallback];

            let s_first = score_doc(LtrInput {
                exact_cal_q16: 0,
                lexical_cal_q16: 45_000,
                dense_cal_q16: 45_000,
                rrf_cal_q16: 45_000,
                hit_arms: 2,
                active_arms: 2,
                doc_lang: preferred,
                query_lang: preferred,
                lang_order: &order,
                doc_lang_conf_q8: 230,
                doc_lang_flags: 0,
                ordinal: 0,
                stale: false,
            });
            let s_second = score_doc(LtrInput {
                exact_cal_q16: 0,
                lexical_cal_q16: 45_000,
                dense_cal_q16: 45_000,
                rrf_cal_q16: 45_000,
                hit_arms: 2,
                active_arms: 2,
                doc_lang: fallback,
                query_lang: preferred,
                lang_order: &order,
                doc_lang_conf_q8: 230,
                doc_lang_flags: 0,
                ordinal: 0,
                stale: false,
            });
            let s_unlisted = score_doc(LtrInput {
                exact_cal_q16: 0,
                lexical_cal_q16: 45_000,
                dense_cal_q16: 45_000,
                rrf_cal_q16: 45_000,
                hit_arms: 2,
                active_arms: 2,
                doc_lang: third,
                query_lang: preferred,
                lang_order: &order,
                doc_lang_conf_q8: 230,
                doc_lang_flags: 0,
                ordinal: 0,
                stale: false,
            });
            assert!(
                s_first > s_second && s_second > s_unlisted,
                "failed lang order for {preferred:?}: first={s_first}, second={s_second}, unlisted={s_unlisted}"
            );
        }
    }

    #[test]
    fn cross_lingual_dense_rescue_beats_weak_preferred_language_noise() {
        let order = [LangId::Pt, LangId::En];
        for &target in &[
            LangId::Ja,
            LangId::Ar,
            LangId::Hi,
            LangId::Ru,
            LangId::Zh,
            LangId::En,
        ] {
            let cross = score_doc(LtrInput {
                exact_cal_q16: 0,
                lexical_cal_q16: 0,
                dense_cal_q16: 60_000,
                rrf_cal_q16: 30_000,
                hit_arms: 1,
                active_arms: 2,
                doc_lang: target,
                query_lang: LangId::Pt,
                lang_order: &order,
                doc_lang_conf_q8: 230,
                doc_lang_flags: 0,
                ordinal: 0,
                stale: false,
            });
            let weak_pref = score_doc(LtrInput {
                exact_cal_q16: 0,
                lexical_cal_q16: 12_000,
                dense_cal_q16: 8_000,
                rrf_cal_q16: 10_000,
                hit_arms: 1,
                active_arms: 2,
                doc_lang: LangId::Pt,
                query_lang: LangId::Pt,
                lang_order: &order,
                doc_lang_conf_q8: 230,
                doc_lang_flags: 0,
                ordinal: 0,
                stale: false,
            });
            assert!(
                cross > weak_pref,
                "cross-lingual dense rescue must beat weak PT noise for {target:?}: {cross} vs {weak_pref}"
            );
        }
    }

    #[test]
    fn mixed_language_and_confidence_damping_and_fresh_tiebreak_hold() {
        let order = [LangId::Pt, LangId::En];
        let mixed_hit = score_doc(LtrInput {
            exact_cal_q16: 0,
            lexical_cal_q16: 48_000,
            dense_cal_q16: 54_000,
            rrf_cal_q16: 50_000,
            hit_arms: 2,
            active_arms: 2,
            doc_lang: LangId::Pt,
            query_lang: LangId::Pt,
            lang_order: &order,
            doc_lang_conf_q8: 180,
            doc_lang_flags: LANG_FLAG_MIXED,
            ordinal: 0,
            stale: false,
        });
        let weak_mono = score_doc(LtrInput {
            exact_cal_q16: 0,
            lexical_cal_q16: 18_000,
            dense_cal_q16: 15_000,
            rrf_cal_q16: 16_000,
            hit_arms: 1,
            active_arms: 2,
            doc_lang: LangId::Pt,
            query_lang: LangId::Pt,
            lang_order: &order,
            doc_lang_conf_q8: 230,
            doc_lang_flags: 0,
            ordinal: 0,
            stale: false,
        });
        assert!(mixed_hit > weak_mono);

        // Confidence damping: high-conf stronger En hit beats low-conf slightly weaker Pt hit.
        let strong_en = score_doc(LtrInput {
            exact_cal_q16: 0,
            lexical_cal_q16: 46_000,
            dense_cal_q16: 48_000,
            rrf_cal_q16: 47_000,
            hit_arms: 2,
            active_arms: 2,
            doc_lang: LangId::En,
            query_lang: LangId::Pt,
            lang_order: &order,
            doc_lang_conf_q8: 220,
            doc_lang_flags: 0,
            ordinal: 0,
            stale: false,
        });
        let uncertain_pt = score_doc(LtrInput {
            exact_cal_q16: 0,
            lexical_cal_q16: 36_000,
            dense_cal_q16: 38_000,
            rrf_cal_q16: 37_000,
            hit_arms: 2,
            active_arms: 2,
            doc_lang: LangId::Pt,
            query_lang: LangId::Pt,
            lang_order: &order,
            doc_lang_conf_q8: 25,
            doc_lang_flags: 0,
            ordinal: 0,
            stale: false,
        });
        assert!(strong_en > uncertain_pt);

        // Fresh & opening chunk beat stale later chunk on tie.
        let fresh_first = score_doc(LtrInput {
            exact_cal_q16: 0,
            lexical_cal_q16: 50_000,
            dense_cal_q16: 50_000,
            rrf_cal_q16: 50_000,
            hit_arms: 2,
            active_arms: 2,
            doc_lang: LangId::Pt,
            query_lang: LangId::Pt,
            lang_order: &order,
            doc_lang_conf_q8: 220,
            doc_lang_flags: 0,
            ordinal: 0,
            stale: false,
        });
        let stale_later = score_doc(LtrInput {
            exact_cal_q16: 0,
            lexical_cal_q16: 50_000,
            dense_cal_q16: 50_000,
            rrf_cal_q16: 50_000,
            hit_arms: 2,
            active_arms: 2,
            doc_lang: LangId::Pt,
            query_lang: LangId::Pt,
            lang_order: &order,
            doc_lang_conf_q8: 220,
            doc_lang_flags: 0,
            ordinal: 8,
            stale: true,
        });
        assert!(fresh_first > stale_later);
    }

    #[test]
    fn ranknet_calibration_reduces_loss_and_round_trips_binary_blob() {
        let mut model = MULTILINGUAL_V1;
        let base_blob = model.encode_bytes();
        let decoded = LtrModel::decode_bytes(&base_blob).expect("valid RGLR blob");
        assert_eq!(decoded.w1, model.w1);
        assert_eq!(decoded.b1, model.b1);
        assert_eq!(decoded.w2, model.w2);
        assert_eq!(decoded.b2, model.b2);

        let mut corrupted = base_blob;
        corrupted[16] ^= 0xFF;
        assert!(LtrModel::decode_bytes(&corrupted).is_none());

        // User consistently prefers dense cross-lingual Japanese hits over lexical English hits.
        let order = [LangId::Ja, LangId::En];
        let pos = extract_features(&LtrInput {
            exact_cal_q16: 0,
            lexical_cal_q16: 12_000,
            dense_cal_q16: 58_000,
            rrf_cal_q16: 40_000,
            hit_arms: 1,
            active_arms: 2,
            doc_lang: LangId::Ja,
            query_lang: LangId::En,
            lang_order: &order,
            doc_lang_conf_q8: 240,
            doc_lang_flags: 0,
            ordinal: 0,
            stale: false,
        });
        let neg = extract_features(&LtrInput {
            exact_cal_q16: 0,
            lexical_cal_q16: 54_000,
            dense_cal_q16: 22_000,
            rrf_cal_q16: 42_000,
            hit_arms: 2,
            active_arms: 2,
            doc_lang: LangId::En,
            query_lang: LangId::En,
            lang_order: &order,
            doc_lang_conf_q8: 230,
            doc_lang_flags: 0,
            ordinal: 0,
            stale: false,
        });
        let pairs = [LtrFeedbackPair {
            positive: pos,
            negative: neg,
            weight: 2.0,
        }];
        let stats = model.calibrate_ranknet(&pairs, 40, 0.08, 0.01, &MULTILINGUAL_V1);
        assert!(
            stats.final_loss < stats.initial_loss,
            "RankNet SGD must decrease pairwise loss ({} -> {})",
            stats.initial_loss,
            stats.final_loss
        );
        assert!(
            model.score(&pos) > model.score(&neg),
            "calibrated model must rank user-preferred document higher"
        );
    }
}
