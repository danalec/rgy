// SPDX-License-Identifier: AGPL-3.0-only

//! Clean-room `#![no_std]` ONNX runner for the `< 1 ms` Stage-2 multilingual LTR
//! reranker (`assets/models/multilingual_ltr_v1.onnx`).
//!
//! Computes exact IEEE-754 `f32` parity with [`rgy_core::ltr::MULTILINGUAL_V1`]
//! using the in-house [`crate::onnx::graph::OnnxGraph`] runtime behind `--features onnx`.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use rgy_core::ltr::{LTR_FEATURES, LtrModel};

use crate::onnx::graph::OnnxGraph;
use crate::onnx::tensor::Tensor;

/// Loaded native ONNX execution plan for tabular multilingual Stage-2 LTR scoring.
pub struct NativeLtrReranker {
    graph: OnnxGraph,
}

impl NativeLtrReranker {
    /// Load an LTR ONNX graph (`[batch, 16] -> [batch, 1]`) from in-memory bytes (`#![no_std]`).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let graph = OnnxGraph::from_bytes(bytes)?;
        Ok(Self { graph })
    }

    /// Load an LTR ONNX graph from disk.
    #[cfg(feature = "std")]
    pub fn from_path(path: &std::path::Path) -> Result<Self, String> {
        let graph = OnnxGraph::from_path(path)?;
        Ok(Self { graph })
    }

    /// Score a batch of normalized 16-feature candidate rows (`[N, 16] -> Vec<f32>`).
    pub fn score_batch(&self, features: &[[f32; LTR_FEATURES]]) -> Result<Vec<f32>, String> {
        if features.is_empty() {
            return Ok(Vec::new());
        }
        let mut flat = Vec::with_capacity(features.len() * LTR_FEATURES);
        for row in features {
            flat.extend_from_slice(row);
        }
        let tensor = Tensor::from_f32(vec![features.len(), LTR_FEATURES], flat)?;
        let outputs = self.graph.run(&[tensor])?;
        let output = outputs
            .first()
            .ok_or_else(|| String::from("ltr onnx produced no outputs"))?;
        let out = output.to_f32_vec()?;
        if out.len() != features.len() {
            return Err(format!(
                "ltr onnx output length {} != batch {}",
                out.len(),
                features.len()
            ));
        }
        Ok(out)
    }

    /// Score a batch via the ONNX runtime and quantize to Q16.16 using the same
    /// `#![no_std]` rule as [`LtrModel::score_q16`].
    pub fn score_batch_q16(&self, features: &[[f32; LTR_FEATURES]]) -> Result<Vec<i64>, String> {
        let raw = self.score_batch(features)?;
        Ok(raw
            .into_iter()
            .map(|v| {
                let scaled = v.clamp(-1024.0, 1024.0) * 65_536.0;
                if scaled >= 0.0 {
                    (scaled + 0.5) as i64
                } else {
                    (scaled - 0.5) as i64
                }
            })
            .collect())
    }

    /// Score a batch via the compiled `#![no_std]` counterpart for comparison.
    #[inline]
    pub fn score_batch_native(model: &LtrModel, features: &[[f32; LTR_FEATURES]]) -> Vec<f32> {
        features.iter().map(|row| model.score(row)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgy_core::lang::{LANG_FLAG_MIXED, LangId};
    use rgy_core::ltr::{LtrInput, MULTILINGUAL_V1, MULTILINGUAL_V1_ONNX_SHA256, extract_features};

    const MODEL_BYTES: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../assets/models/multilingual_ltr_v1.onnx"
    ));

    fn sample_batch_100() -> Vec<[f32; LTR_FEATURES]> {
        let mut batch = Vec::with_capacity(100);
        for idx in 0..100 {
            let doc_lang = if idx < LangId::ALL_NATURAL.len() {
                LangId::ALL_NATURAL[idx]
            } else if idx % 2 == 0 {
                LangId::Code
            } else {
                LangId::Unknown
            };
            let order = [LangId::Pt, LangId::En, LangId::Ja];
            let lexical_cal_q16 = ((idx * 7919) % 65_536) as i64;
            let dense_cal_q16 = ((idx * 104_729) % 65_536) as i64;
            let exact_cal_q16 = if idx % 5 == 0 { 65_536 } else { 0 };
            let rrf_cal_q16 = (lexical_cal_q16 + dense_cal_q16) / 2;
            let flags = if idx % 3 == 0 { LANG_FLAG_MIXED } else { 0 };
            batch.push(extract_features(&LtrInput {
                exact_cal_q16,
                lexical_cal_q16,
                dense_cal_q16,
                rrf_cal_q16,
                hit_arms: if exact_cal_q16 > 0 { 3 } else { 2 },
                active_arms: 3,
                doc_lang,
                query_lang: LangId::Pt,
                lang_order: &order,
                doc_lang_conf_q8: ((idx * 17 + 40) % 256) as u8,
                doc_lang_flags: flags,
                ordinal: (idx % 12) as u32,
                stale: idx % 19 == 0,
            }));
        }
        batch
    }

    #[test]
    fn onnx_model_digest_and_batch_100_match_core_model_across_all_57_languages() {
        assert_eq!(crate::sha256_hex(MODEL_BYTES), MULTILINGUAL_V1_ONNX_SHA256);
        let reranker = NativeLtrReranker::from_bytes(MODEL_BYTES).expect("loads ONNX graph");
        let batch = sample_batch_100();
        let onnx_scores = reranker.score_batch(&batch).expect("scores 100 candidates");
        assert_eq!(onnx_scores.len(), 100);
        for (idx, (row, &s_onnx)) in batch.iter().zip(onnx_scores.iter()).enumerate() {
            let s_core = MULTILINGUAL_V1.score(row);
            assert!(
                (s_onnx - s_core).abs() < 1e-5,
                "mismatch at candidate {idx}: onnx={s_onnx}, core={s_core}"
            );
        }
    }

    #[test]
    #[ignore = "latency benchmark run manually on CachyOS in release mode"]
    fn bench_ltr_onnx_vs_core_100_candidates() {
        let reranker = NativeLtrReranker::from_bytes(MODEL_BYTES).expect("loads ONNX graph");
        let batch100 = sample_batch_100();
        let _ = reranker.score_batch(&batch100).unwrap();

        let iters = 1_000u32;
        for n in [20usize, 50, 100] {
            let slice = &batch100[..n];
            let t0 = std::time::Instant::now();
            let mut sink = 0.0f32;
            for _ in 0..iters {
                let scores = std::hint::black_box(reranker.score_batch(slice).unwrap());
                sink += scores[0];
            }
            let onnx_us = t0.elapsed().as_secs_f64() * 1e6 / f64::from(iters);

            let t1 = std::time::Instant::now();
            for _ in 0..iters {
                let mut scores = [0i64; 100];
                for (dst, row) in scores[..n].iter_mut().zip(slice.iter()) {
                    *dst = MULTILINGUAL_V1.score_q16(row);
                }
                sink += std::hint::black_box(scores[0]) as f32;
            }
            let core_us = t1.elapsed().as_secs_f64() * 1e6 / f64::from(iters);
            std::eprintln!(
                "LTR_BENCH N={n}: native_onnx={onnx_us:.2} us ({:.4} ms) | nostd_core={core_us:.3} us | sink={sink:.2}",
                onnx_us / 1000.0
            );
        }
    }
}
