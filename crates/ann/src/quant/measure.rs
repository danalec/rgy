// SPDX-License-Identifier: AGPL-3.0-only

//! The A/B measurement of the int8 kernels over the tree's real corpus.
//!
//! Two questions, and the numbers that answer them:
//!
//! 1. **Does the kernel change an answer?** Every query is scored against
//!    every document twice — scalar and vector — and the pairs and the top
//!    ten are compared. A disagreement here is a defect, so the test
//!    asserts on it rather than only printing it.
//! 2. **What does the kernel buy?** The same pairs, timed; and a real HNSW
//!    graph, built once and searched under each kernel, because the graph
//!    is what the semantic layer actually runs.
//!
//! The corpus is SciFact (BEIR) from `eval/real-corpus`: real scientific
//! abstracts, real scientific claims, and the benchmark's own qrels — the
//! corpus the repository already evaluates retrieval against. The vectors
//! are the built-in hashing embedder's, the product's default dense arm,
//! produced by the same tokeniser and hash over `rgy_core`
//! (`crates/embed/src/embedder/hashing.rs`); this crate depends on
//! `rgy-core` and not on `rgy-embed`, so the eight lines are mirrored here
//! rather than linked.
//!
//! The quantisation error that is reported is the **existing** int8 step's
//! (`ScaleQ16::NORMALISED`, `1/127`), not the kernel's: the kernels
//! accumulate in an exact integer and add no error of their own. The
//! i8-versus-f32 columns say what that step costs the ranking; the
//! scalar-versus-vector columns say what the kernel costs it, which is
//! nothing.
//!
//! It is `#[ignore]`d on purpose: it reads a corpus from the tree, it takes
//! seconds, and the gate has to run on a machine that may have neither.
//! Run it with
//!
//! ```text
//! cargo test --release -p rgy-ann the_kernel_ab_over_the_real_corpus -- --ignored --nocapture
//! ```

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rgy_core::hash::fnv1a_64;
use rgy_core::token::folded_terms;
use rgy_core::traits::{AnnConfig, AnnHit, VectorMetric};

use crate::hnsw::Hnsw;
use crate::quant::distance::{SimdCaps, select_dot_raw};
use crate::quant::{ScaleQ16, quantize_global, scalar};

/// The dimension of the built-in embedder, as the product sets it.
const DIM: usize = 256;

/// The directory the corpus lives in, relative to this crate.
fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../eval/real-corpus/documents")
}

/// The query set's file, relative to this crate.
fn query_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../eval/queries-real/paraphrase.toml")
}

/// The documents, sorted by file name so a run is reproducible.
fn documents() -> Vec<Vec<u8>> {
    let mut paths: Vec<PathBuf> = fs::read_dir(corpus_dir())
        .expect("the real corpus must be in this tree; see eval/real-corpus.toml")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| fs::read(path).expect("a corpus document must be readable"))
        .collect()
}

/// The real claims, from the query set's `text` lines.
fn queries() -> Vec<String> {
    let text = fs::read_to_string(query_file()).expect("the query set must be in this tree");
    let found: Vec<String> = text
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("text = \"")?;
            let value = rest
                .strip_suffix("\",")
                .or_else(|| rest.strip_suffix('"'))?;
            Some(String::from(value))
        })
        .collect();
    assert!(
        found.len() >= 30,
        "the query set parsed to {} claims; the reader is wrong",
        found.len()
    );
    found
}

/// The built-in embedder: random indexing over the core's folded terms,
/// L2-normalised. A mirror of `crates/embed/src/embedder/hashing.rs`.
fn embed(text: &[u8]) -> Vec<f32> {
    let mut row = vec![0.0f32; DIM];
    for term in folded_terms(text) {
        let hash = fnv1a_64(&term);
        let dimension = (hash as usize) & (DIM - 1);
        // The sign comes from a different bit than the dimension, so the
        // two are independent -- the embedder's own rule.
        let sign = if (hash >> 63) & 1 == 1 { -1.0 } else { 1.0 };
        row[dimension] += sign;
    }
    let mut norm = 0.0f32;
    for x in &row {
        norm += x * x;
    }
    let norm = norm.sqrt();
    if norm > 0.0 {
        for x in row.iter_mut() {
            *x /= norm;
        }
    }
    row
}

/// The index's own quantisation: the global `1/127` step, `[-127, 127]`.
fn quantise(vectors: &[Vec<f32>]) -> Vec<i8> {
    let mut out = vec![0i8; vectors.len() * DIM];
    for (row, vector) in vectors.iter().enumerate() {
        quantize_global(
            vector,
            ScaleQ16::NORMALISED,
            &mut out[row * DIM..(row + 1) * DIM],
        );
    }
    out
}

/// The host's capabilities, measured with the standard library.
///
/// Test-only: in the crate the platform adapter owns the detection and
/// hands the word in. A measurement cannot ask for a kernel the machine
/// does not have, so the word is measured rather than assumed.
#[cfg(target_arch = "x86_64")]
fn detected() -> SimdCaps {
    SimdCaps {
        avx2: std::is_x86_feature_detected!("avx2"),
        avx512vnni: std::is_x86_feature_detected!("avx512vnni")
            && std::is_x86_feature_detected!("avx512f")
            && std::is_x86_feature_detected!("avx512bw"),
        avx512vpopcntdq: std::is_x86_feature_detected!("avx512vpopcntdq")
            && std::is_x86_feature_detected!("avx512f")
            && std::is_x86_feature_detected!("avx512vl"),
        popcnt: std::is_x86_feature_detected!("popcnt"),
        neon_sdot: false,
    }
}

/// The host's capabilities, measured with the standard library.
#[cfg(target_arch = "aarch64")]
fn detected() -> SimdCaps {
    SimdCaps {
        avx2: false,
        avx512vnni: false,
        avx512vpopcntdq: false,
        popcnt: false,
        neon_sdot: std::arch::is_aarch64_feature_detected!("dotprod"),
    }
}

/// The host's capabilities, measured with the standard library.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn detected() -> SimdCaps {
    SimdCaps::NONE
}

/// The name of the kernel a word selects, for the report.
#[cfg(target_arch = "x86_64")]
fn kernel_name(caps: SimdCaps) -> &'static str {
    if caps.avx512vnni {
        "avx512vnni (vpdpbusd)"
    } else if caps.avx2 {
        "avx2 (vpmaddubsw)"
    } else {
        "scalar"
    }
}

/// The name of the kernel a word selects, for the report.
#[cfg(target_arch = "aarch64")]
fn kernel_name(caps: SimdCaps) -> &'static str {
    if caps.neon_sdot {
        "neon sdot"
    } else {
        "neon widening multiply"
    }
}

/// The name of the kernel a word selects, for the report.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn kernel_name(_caps: SimdCaps) -> &'static str {
    "scalar"
}

/// The indices of the `k` best scores, by `(score desc, index asc)`.
fn top_k(scores: &[(i64, usize)], k: usize) -> Vec<usize> {
    let mut scored = scores.to_vec();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().take(k).map(|(_, index)| index).collect()
}

/// The best of `runs` timings: the minimum is the least noisy estimator of
/// the work the kernel actually does.
fn best_of(runs: usize, mut body: impl FnMut()) -> Duration {
    let mut best = Duration::MAX;
    for _ in 0..runs {
        let start = Instant::now();
        body();
        let took = start.elapsed();
        if took < best {
            best = took;
        }
    }
    best
}

#[test]
#[ignore = "reads eval/real-corpus and takes seconds; run with --ignored --nocapture"]
fn the_kernel_ab_over_the_real_corpus() {
    const RUNS: usize = 5;
    const K: usize = 10;

    let documents = documents();
    let queries = queries();
    let caps = detected();
    let scalar_dot: crate::quant::distance::RawDotFn = scalar::dot_i8;
    let vector_dot = select_dot_raw(caps);
    let step = i64::from(ScaleQ16::NORMALISED.raw());

    std::println!("\n== rgy-ann int8 kernel A/B ==");
    std::println!(
        "corpus: SciFact documents/ = {} documents, queries-real/paraphrase.toml = {} claims",
        documents.len(),
        queries.len()
    );
    std::println!(
        "embedding: rgy-hash-v1 (random indexing, dim {DIM}, L2-normalised); \
         quantisation: ScaleQ16::NORMALISED = 1/127"
    );
    std::println!("candidate kernel: {}\n", kernel_name(caps));

    let doc_vectors: Vec<Vec<f32>> = documents.iter().map(|doc| embed(doc)).collect();
    let query_vectors: Vec<Vec<f32>> = queries.iter().map(|q| embed(q.as_bytes())).collect();
    let doc_codes = quantise(&doc_vectors);
    let query_codes = quantise(&query_vectors);

    let mut mismatches = 0usize;
    let mut rank_differences = 0usize;
    let mut overlap_i8_f32 = 0.0f64;
    let mut worst_error = 0.0f64;
    let mut error_sum = 0.0f64;
    let mut pairs = 0u64;

    for (q, q_codes) in query_codes.as_chunks::<DIM>().0.iter().enumerate() {
        let q_vector = &query_vectors[q];
        let mut by_scalar = Vec::with_capacity(doc_vectors.len());
        let mut by_vector = Vec::with_capacity(doc_vectors.len());
        let mut by_f32 = Vec::with_capacity(doc_vectors.len());
        for (d, d_codes) in doc_codes.as_chunks::<DIM>().0.iter().enumerate() {
            let a = scalar_dot(q_codes, d_codes);
            let b = vector_dot(q_codes, d_codes);
            if a != b {
                mismatches += 1;
            }
            by_scalar.push((a, d));
            by_vector.push((b, d));
            // The quantisation's own error, in the unit the index scores
            // in: the dequantised int8 dot against the exact f32 one.
            let exact = f64::from(scalar::dot_f32(q_vector, &doc_vectors[d]));
            let got = f64::from(scalar::rescale_q16(a, step, step)) / 65536.0;
            let error = (got - exact).abs();
            worst_error = worst_error.max(error);
            error_sum += error;
            pairs += 1;
            by_f32.push(((exact * 65536.0) as i64, d));
        }
        let s = top_k(&by_scalar, K);
        let v = top_k(&by_vector, K);
        if s != v {
            rank_differences += 1;
        }
        let f = top_k(&by_f32, K);
        overlap_i8_f32 += s.iter().filter(|id| f.contains(id)).count() as f64 / K as f64;
    }

    std::println!(
        "exactness: {mismatches} of {pairs} pairs disagreed between the scalar and the {} kernel",
        kernel_name(caps)
    );
    std::println!(
        "ranking:   {rank_differences} of {} queries answered a different top-{K}",
        query_vectors.len()
    );
    std::println!(
        "quantisation (int8 vs f32, {pairs} pairs): mean |error| = {:.3e}, max = {:.3e}",
        error_sum / pairs as f64,
        worst_error
    );
    std::println!(
        "quantisation (ranking): int8 top-{K} keeps {:.2} of {K} f32 top-{K} ids on average\n",
        overlap_i8_f32 / query_vectors.len() as f64
    );
    assert_eq!(mismatches, 0, "the kernels are supposed to be exact");
    assert_eq!(
        rank_differences, 0,
        "the kernels are supposed to rank identically"
    );

    // ---- the kernel, timed over every pair --------------------------------
    let mut scalar_total = 0i64;
    let mut vector_total = 0i64;
    let scalar_time = best_of(RUNS, || {
        let mut sum = 0i64;
        for q_codes in query_codes.as_chunks::<DIM>().0 {
            for d_codes in doc_codes.as_chunks::<DIM>().0 {
                sum = sum.wrapping_add(scalar_dot(q_codes, d_codes));
            }
        }
        scalar_total = sum;
    });
    let vector_time = best_of(RUNS, || {
        let mut sum = 0i64;
        for q_codes in query_codes.as_chunks::<DIM>().0 {
            for d_codes in doc_codes.as_chunks::<DIM>().0 {
                sum = sum.wrapping_add(vector_dot(q_codes, d_codes));
            }
        }
        vector_total = sum;
    });
    assert_eq!(scalar_total, vector_total, "the timed sums must agree too");

    let pair_count = pairs as f64;
    std::println!("kernel timing (best of {RUNS} over {pairs} pairs of {DIM} dims):");
    std::println!(
        "  scalar           {:>9.2} ms  {:>7.1} ns/pair",
        scalar_time.as_secs_f64() * 1e3,
        scalar_time.as_secs_f64() * 1e9 / pair_count
    );
    std::println!(
        "  {:<16} {:>9.2} ms  {:>7.1} ns/pair   speed-up {:.1}x",
        kernel_name(caps),
        vector_time.as_secs_f64() * 1e3,
        vector_time.as_secs_f64() * 1e9 / pair_count,
        scalar_time.as_secs_f64() / vector_time.as_secs_f64()
    );

    // ---- the index, which is what the semantic layer runs ------------------
    let config = AnnConfig {
        dim: DIM as u16,
        metric: VectorMetric::Cosine,
        m: 16,
        m0: 32,
        ef_construction: 200,
        ..AnnConfig::default()
    };
    let mut index = Hnsw::new(config).unwrap();
    for (id, vector) in doc_vectors.iter().enumerate() {
        index.insert(id as u64, vector).unwrap();
    }
    let bytes = index.to_bytes();
    // The scalar side is asked for by name: the empty capability word is
    // the NEON kernel on aarch64, and the number labelled "scalar" below
    // has to be the scalar kernel's on every target.
    let mut scalar_index = Hnsw::from_bytes(&bytes).unwrap();
    scalar_index.set_scalar_kernel();
    let mut vector_index = Hnsw::from_bytes(&bytes).unwrap();
    vector_index.set_caps(caps);

    let mut hits_scalar = [AnnHit {
        id: 0,
        score_q16: 0,
    }; K];
    let mut hits_vector = [AnnHit {
        id: 0,
        score_q16: 0,
    }; K];
    let mut hit_differences = 0usize;
    for query in &query_vectors {
        let n = scalar_index
            .search_hits(query, K, &mut hits_scalar)
            .unwrap();
        let m = vector_index
            .search_hits(query, K, &mut hits_vector)
            .unwrap();
        if n != m || hits_scalar[..n] != hits_vector[..m] {
            hit_differences += 1;
        }
    }
    assert_eq!(
        hit_differences, 0,
        "the graph answered differently under the two kernels"
    );

    let scalar_search = best_of(RUNS, || {
        for query in &query_vectors {
            let _ = scalar_index
                .search_hits(query, K, &mut hits_scalar)
                .unwrap();
        }
    });
    let vector_search = best_of(RUNS, || {
        for query in &query_vectors {
            let _ = vector_index
                .search_hits(query, K, &mut hits_vector)
                .unwrap();
        }
    });
    let n_queries = query_vectors.len() as f64;
    std::println!(
        "\nindex timing (HNSW m=16 m0=32 ef_construction=200 ef_search=64, \
         best of {RUNS} over {} queries, k={K}):",
        query_vectors.len()
    );
    std::println!(
        "  scalar           {:>9.2} ms  {:>7.2} ms/query",
        scalar_search.as_secs_f64() * 1e3,
        scalar_search.as_secs_f64() * 1e3 / n_queries
    );
    std::println!(
        "  {:<16} {:>9.2} ms  {:>7.2} ms/query   speed-up {:.2}x",
        kernel_name(caps),
        vector_search.as_secs_f64() * 1e3,
        vector_search.as_secs_f64() * 1e3 / n_queries,
        scalar_search.as_secs_f64() / vector_search.as_secs_f64()
    );
    std::println!(
        "index answers: {hit_differences} of {} queries differed between the two kernels",
        query_vectors.len()
    );
    std::println!(
        "nodes: {} live, {} bytes of image\n",
        index.live_len(),
        bytes.len()
    );
}

#[derive(Clone)]
struct EvalQuery {
    text: String,
    positives: Vec<(usize, u32)>,
}

fn load_documents_with_names() -> (Vec<String>, Vec<Vec<u8>>) {
    let mut paths: Vec<PathBuf> = fs::read_dir(corpus_dir())
        .expect("real-corpus/documents missing")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "md"))
        .collect();
    paths.sort();
    let names = paths
        .iter()
        .map(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    let docs = paths
        .iter()
        .map(|p| fs::read(p).expect("readable corpus doc"))
        .collect();
    (names, docs)
}

fn load_eval_queries(doc_names: &[String]) -> Vec<EvalQuery> {
    let text = fs::read_to_string(query_file()).expect("paraphrase.toml missing");
    let mut out = Vec::new();
    let mut cur_text: Option<String> = None;
    let mut cur_pos: Vec<(usize, u32)> = Vec::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "[[query]]" {
            if let Some(t) = cur_text.take() {
                out.push(EvalQuery {
                    text: t,
                    positives: core::mem::take(&mut cur_pos),
                });
            }
            cur_pos.clear();
        } else if let Some(rest) = trimmed.strip_prefix("text = \"") {
            if let Some(val) = rest.strip_suffix("\",").or_else(|| rest.strip_suffix('"')) {
                cur_text = Some(String::from(val));
            }
        } else if trimmed.contains("path = \"documents/")
            && let Some(start) = trimmed.find("documents/")
        {
            let after = &trimmed[start + "documents/".len()..];
            if let Some(end) = after.find('"') {
                let name = &after[..end];
                let grade = trimmed
                    .split("grade = ")
                    .nth(1)
                    .and_then(|s| {
                        s.trim_matches(|c: char| !c.is_ascii_digit())
                            .parse::<u32>()
                            .ok()
                    })
                    .unwrap_or(0);
                if grade > 0
                    && let Ok(doc_idx) = doc_names.binary_search_by(|d| d.as_str().cmp(name))
                {
                    cur_pos.push((doc_idx, grade));
                }
            }
        }
    }
    if let Some(t) = cur_text.take() {
        out.push(EvalQuery {
            text: t,
            positives: cur_pos,
        });
    }
    out
}

fn dcg_at_k(ranked: &[usize], positives: &[(usize, u32)], k: usize) -> f64 {
    let mut dcg = 0.0f64;
    for (idx, &doc_id) in ranked.iter().take(k).enumerate() {
        if let Some(&(_, grade)) = positives.iter().find(|&&(d, _)| d == doc_id) {
            let gain = ((1u64 << grade.min(10)) - 1) as f64;
            let disc = ((idx + 2) as f64).log2();
            dcg += gain / disc;
        }
    }
    dcg
}

fn ndcg_and_mrr(ranked_all: &[Vec<usize>], queries: &[EvalQuery], k: usize) -> (f64, f64) {
    let mut ndcg_sum = 0.0f64;
    let mut mrr_sum = 0.0f64;
    let mut scored_q = 0usize;
    for (ranked, q) in ranked_all.iter().zip(queries.iter()) {
        if q.positives.is_empty() {
            continue;
        }
        scored_q += 1;
        let mut ideal_grades: Vec<u32> = q.positives.iter().map(|&(_, g)| g).collect();
        ideal_grades.sort_by(|a, b| b.cmp(a));
        let mut idcg = 0.0f64;
        for (idx, &g) in ideal_grades.iter().take(k).enumerate() {
            let gain = ((1u64 << g.min(10)) - 1) as f64;
            idcg += gain / ((idx + 2) as f64).log2();
        }
        if idcg > 0.0 {
            ndcg_sum += dcg_at_k(ranked, &q.positives, k) / idcg;
        }
        for (idx, &doc_id) in ranked.iter().take(k).enumerate() {
            if q.positives.iter().any(|&(d, _)| d == doc_id) {
                mrr_sum += 1.0 / (idx + 1) as f64;
                break;
            }
        }
    }
    if scored_q == 0 {
        (0.0, 0.0)
    } else {
        (ndcg_sum / scored_q as f64, mrr_sum / scored_q as f64)
    }
}

fn recall_against_oracle(ranked_all: &[Vec<usize>], oracle_all: &[Vec<usize>]) -> (f64, f64) {
    let n = ranked_all.len().max(1) as f64;
    let mut r1 = 0.0f64;
    let mut r10 = 0.0f64;
    for (got, oracle) in ranked_all.iter().zip(oracle_all.iter()) {
        if !oracle.is_empty() && got.first() == oracle.first() {
            r1 += 1.0;
        }
        if !oracle.is_empty() {
            let k = oracle.len().min(10);
            let hits = got
                .iter()
                .take(k)
                .filter(|id| oracle[..k].contains(id))
                .count();
            r10 += hits as f64 / k as f64;
        }
    }
    (r1 / n, r10 / n)
}

#[test]
#[ignore = "runs complete A/B suite across SciFact and polyglot corpora; run with --ignored --nocapture"]
fn the_semantic_optimisations_ab_suite() {
    use crate::binary::BinaryIndex;
    use crate::ivf::IvfPq;
    use crate::quant::{f16, matryoshka};
    use rgy_core::bm25::Bm25;
    use rgy_core::cjk_vec::{CjkEncodingConfig, encode_vector_cjk_terms};
    use rgy_core::compact::{CompactMode, compact_with_stats};
    use rgy_core::lang::LangId;
    use rgy_core::lexical::{LexicalBuilder, LexicalDoc, LexicalSegment, Posting};
    use rgy_core::traits::AnnIndex;

    const RUNS: usize = 5;
    const K: usize = 10;

    let (doc_names, documents) = load_documents_with_names();
    let eval_qs = load_eval_queries(&doc_names);
    let caps = detected();

    let doc_vectors: Vec<Vec<f32>> = documents.iter().map(|d| embed(d)).collect();
    let query_vectors: Vec<Vec<f32>> = eval_qs.iter().map(|q| embed(q.text.as_bytes())).collect();
    let n_docs = doc_vectors.len();
    let n_q = query_vectors.len();
    let f32_bytes = n_docs * DIM * 4;

    std::println!(
        "\n==================== A/B SUITE ON REAL CORPUS (SciFact BEIR) ===================="
    );
    std::println!(
        "Corpus: {} documents | {} queries | dim={} | host={}\n",
        n_docs,
        n_q,
        DIM,
        kernel_name(caps)
    );
    std::println!(
        "{:<34} | {:>9} | {:>6} | {:>9} | {:>8} | {:>8} | {:>8} | {:>8}",
        "Technique",
        "Index KB",
        "Ratio",
        "us/query",
        "R@1 vsf32",
        "R@10 f32",
        "NDCG@10",
        "MRR@10"
    );
    std::println!("{}", "-".repeat(108));

    let report = |name: &str,
                  bytes: usize,
                  elapsed: Duration,
                  ranked: &[Vec<usize>],
                  oracle: &[Vec<usize>]| {
        let kb = bytes as f64 / 1024.0;
        let ratio = f32_bytes as f64 / bytes.max(1) as f64;
        let us_q = elapsed.as_secs_f64() * 1e6 / n_q as f64;
        let (r1, r10) = recall_against_oracle(ranked, oracle);
        let (ndcg, mrr) = ndcg_and_mrr(ranked, &eval_qs, K);
        std::println!(
            "{:<34} | {:>9.1} | {:>5.1}x | {:>9.1} | {:>7.1}% | {:>7.1}% | {:>8.4} | {:>8.4}",
            name,
            kb,
            ratio,
            us_q,
            r1 * 100.0,
            r10 * 100.0,
            ndcg,
            mrr
        );
    };

    // 1. f32 exact baseline (oracle)
    let mut oracle_ranked = vec![Vec::new(); n_q];
    let f32_time = best_of(RUNS, || {
        for (qi, qv) in query_vectors.iter().enumerate() {
            let mut scores: Vec<(i64, usize)> = doc_vectors
                .iter()
                .enumerate()
                .map(|(di, dv)| ((scalar::dot_f32(qv, dv) * 65536.0) as i64, di))
                .collect();
            oracle_ranked[qi] = top_k(&scores, K);
            scores.clear();
        }
    });
    report(
        "1. f32 exact (oracle)",
        f32_bytes,
        f32_time,
        &oracle_ranked,
        &oracle_ranked,
    );

    // 2. f16 exact
    let f16_docs: Vec<u16> = doc_vectors
        .iter()
        .flat_map(|v| v.iter().map(|&x| f16::encode(x)))
        .collect();
    let f16_qs: Vec<u16> = query_vectors
        .iter()
        .flat_map(|v| v.iter().map(|&x| f16::encode(x)))
        .collect();
    let mut f16_ranked = vec![Vec::new(); n_q];
    let f16_time = best_of(RUNS, || {
        for (qi, qc) in f16_qs.as_chunks::<DIM>().0.iter().enumerate() {
            let scores: Vec<(i64, usize)> = f16_docs
                .as_chunks::<DIM>()
                .0
                .iter()
                .enumerate()
                .map(|(di, dc)| ((scalar::dot_f16(qc, dc) * 65536.0) as i64, di))
                .collect();
            f16_ranked[qi] = top_k(&scores, K);
        }
    });
    report(
        "2. f16 exact",
        f16_docs.len() * 2,
        f16_time,
        &f16_ranked,
        &oracle_ranked,
    );

    // 3. int8 SIMD flat scan
    let doc_i8 = quantise(&doc_vectors);
    let q_i8 = quantise(&query_vectors);
    let simd_dot = select_dot_raw(caps);
    let mut i8_ranked = vec![Vec::new(); n_q];
    let i8_time = best_of(RUNS, || {
        for (qi, qc) in q_i8.as_chunks::<DIM>().0.iter().enumerate() {
            let scores: Vec<(i64, usize)> = doc_i8
                .as_chunks::<DIM>()
                .0
                .iter()
                .enumerate()
                .map(|(di, dc)| (simd_dot(qc, dc), di))
                .collect();
            i8_ranked[qi] = top_k(&scores, K);
        }
    });
    report(
        "3. int8 SIMD exact",
        doc_i8.len(),
        i8_time,
        &i8_ranked,
        &oracle_ranked,
    );

    // 4. int8 HNSW (existing product graph)
    let hnsw_cfg = AnnConfig {
        dim: DIM as u16,
        metric: VectorMetric::Cosine,
        m: 16,
        m0: 32,
        ef_construction: 200,
        ..AnnConfig::default()
    };
    let mut hnsw = Hnsw::new(hnsw_cfg).unwrap();
    for (di, dv) in doc_vectors.iter().enumerate() {
        hnsw.insert(di as u64, dv).unwrap();
    }
    hnsw.set_caps(caps);
    let hnsw_bytes = hnsw.to_bytes().len();
    let mut hnsw_ranked = vec![Vec::new(); n_q];
    let mut hit_buf = [AnnHit {
        id: 0,
        score_q16: 0,
    }; K];
    let hnsw_time = best_of(RUNS, || {
        for (qi, qv) in query_vectors.iter().enumerate() {
            let n = hnsw.search_hits(qv, K, &mut hit_buf).unwrap();
            hnsw_ranked[qi] = hit_buf[..n].iter().map(|h| h.id as usize).collect();
        }
    });
    report(
        "4. int8 HNSW (M=16, ef=64)",
        hnsw_bytes,
        hnsw_time,
        &hnsw_ranked,
        &oracle_ranked,
    );

    // 5. IVF-PQ (nlist=32, pq_m=8)
    let mut ivf_cfg = AnnConfig {
        dim: DIM as u16,
        metric: VectorMetric::Cosine,
        nlist: 32,
        nprobe: 8,
        pq_m: 8,
        ..AnnConfig::default()
    };
    ivf_cfg.ef_search = 64;
    let mut ivf = IvfPq::new(ivf_cfg).unwrap();
    let sample_refs: Vec<&[f32]> = doc_vectors.iter().take(512).map(Vec::as_slice).collect();
    ivf.train_with(&sample_refs, 256).unwrap();
    for (di, dv) in doc_vectors.iter().enumerate() {
        ivf.insert(di as u64, dv).unwrap();
    }
    let ivf_bytes = ivf.to_bytes().len();
    let mut ivf_ranked = vec![Vec::new(); n_q];
    let ivf_time = best_of(RUNS, || {
        for (qi, qv) in query_vectors.iter().enumerate() {
            let n = ivf.search(qv, K, &mut hit_buf).unwrap();
            ivf_ranked[qi] = hit_buf[..n].iter().map(|h| h.id as usize).collect();
        }
    });
    report(
        "5. IVF-PQ (m=8, nlist=32, nprobe=8)",
        ivf_bytes,
        ivf_time,
        &ivf_ranked,
        &oracle_ranked,
    );

    // 6-10. 1-bit Binary Quantization (Hamming, Asymmetric, and +int8 rescore 4x/8x/16x)
    let mut bq_pure = BinaryIndex::new(DIM, caps).unwrap();
    let mut bq_res = BinaryIndex::with_rescore(DIM, caps).unwrap();
    for (di, dv) in doc_vectors.iter().enumerate() {
        bq_pure.insert(di as u64, dv).unwrap();
        bq_res.insert(di as u64, dv).unwrap();
    }
    let mut bq_ham_ranked = vec![Vec::new(); n_q];
    let bq_ham_time = best_of(RUNS, || {
        for (qi, qv) in query_vectors.iter().enumerate() {
            bq_ham_ranked[qi] = bq_pure
                .search_hamming(qv, K)
                .into_iter()
                .map(|h| h.id as usize)
                .collect();
        }
    });
    report(
        "6. 1-bit BQ (Hamming POPCNT)",
        bq_pure.binary_bytes(),
        bq_ham_time,
        &bq_ham_ranked,
        &oracle_ranked,
    );

    let mut bq_asym_ranked = vec![Vec::new(); n_q];
    let bq_asym_time = best_of(RUNS, || {
        for (qi, qv) in query_vectors.iter().enumerate() {
            bq_asym_ranked[qi] = bq_pure
                .search_asymmetric(qv, K)
                .into_iter()
                .map(|h| h.id as usize)
                .collect();
        }
    });
    report(
        "7. 1-bit BQ (Asymmetric i8x1b)",
        bq_pure.binary_bytes(),
        bq_asym_time,
        &bq_asym_ranked,
        &oracle_ranked,
    );

    for (label, over) in [
        ("8. 1-bit BQ + int8 rescore (4x)", 4usize),
        ("9. 1-bit BQ + int8 rescore (8x)", 8usize),
        ("10. 1-bit BQ + int8 rescore (16x)", 16usize),
    ] {
        let mut r_ranked = vec![Vec::new(); n_q];
        let r_time = best_of(RUNS, || {
            for (qi, qv) in query_vectors.iter().enumerate() {
                r_ranked[qi] = bq_res
                    .search_rescore(qv, K, over)
                    .into_iter()
                    .map(|h| h.id as usize)
                    .collect();
            }
        });
        report(
            label,
            bq_res.binary_bytes() + doc_i8.len(),
            r_time,
            &r_ranked,
            &oracle_ranked,
        );
    }

    // 11-13. "Chinese Characters" CJK-in-BM25 technique
    let cjk_fw: [u16; 8] = [256; 8];
    for (label, cfg, do_rescore) in [
        (
            "11. CJK-in-BM25 (32x8b, 8k Hanzi)",
            CjkEncodingConfig::BANDS32_BITS8,
            false,
        ),
        (
            "12. CJK-in-BM25 (64x4b, 1k Hanzi)",
            CjkEncodingConfig::BANDS64_BITS4,
            false,
        ),
        (
            "13. CJK-in-BM25 (64x4b) + i8(8x)",
            CjkEncodingConfig::BANDS64_BITS4,
            true,
        ),
    ] {
        let mut lb = LexicalBuilder::new(Bm25::default());
        for (di, dv) in doc_vectors.iter().enumerate() {
            let slot = lb.push_doc(LexicalDoc {
                doc_id: di as u64,
                chunk_id: di as u64,
                file_id: di as u64,
                token_count: cfg.bands as u32,
                total_len: cfg.bands as u32,
            });
            for term in encode_vector_cjk_terms(dv, cfg) {
                lb.push_posting(
                    &term,
                    Posting {
                        doc_id: slot,
                        tf: 1,
                        field_mask: 8,
                    },
                );
            }
        }
        let seg_bytes = lb.finish();
        let seg = LexicalSegment::new(&seg_bytes).unwrap();
        let q_terms_all: Vec<Vec<[u8; 3]>> = query_vectors
            .iter()
            .map(|qv| encode_vector_cjk_terms(qv, cfg))
            .collect();
        let mut cjk_ranked = vec![Vec::new(); n_q];
        let cjk_time = best_of(RUNS, || {
            for (qi, terms) in q_terms_all.iter().enumerate() {
                let slices: Vec<&[u8]> = terms.iter().map(|t| t.as_slice()).collect();
                let mut hits = seg.search(&slices, &cjk_fw);
                if do_rescore {
                    let cap = (K * 8).min(hits.len());
                    hits.truncate(cap);
                    let qc = &q_i8[qi * DIM..(qi + 1) * DIM];
                    let rescored: Vec<(i64, usize)> = hits
                        .iter()
                        .map(|h| {
                            let d = h.doc_id as usize;
                            let dc = &doc_i8[d * DIM..(d + 1) * DIM];
                            (simd_dot(qc, dc), d)
                        })
                        .collect();
                    cjk_ranked[qi] = top_k(&rescored, K);
                } else {
                    cjk_ranked[qi] = hits
                        .into_iter()
                        .take(K)
                        .map(|h| h.doc_id as usize)
                        .collect();
                }
            }
        });
        let total_b = if do_rescore {
            seg_bytes.len() + doc_i8.len()
        } else {
            seg_bytes.len()
        };
        report(label, total_b, cjk_time, &cjk_ranked, &oracle_ranked);
    }

    // 14-16. Matryoshka MRL truncation on int8 (64d, 128d, 192d) + 128d BQ + 256d i8 rescore
    for &(label, mdim) in &[
        ("14. Matryoshka int8 (64d)", 64usize),
        ("15. Matryoshka int8 (128d)", 128usize),
        ("16. Matryoshka int8 (192d)", 192usize),
    ] {
        let mut m_docs = vec![0i8; n_docs * mdim];
        for (di, dv) in doc_vectors.iter().enumerate() {
            matryoshka::truncate_and_quantize_i8(
                dv,
                mdim,
                ScaleQ16::NORMALISED,
                &mut m_docs[di * mdim..(di + 1) * mdim],
            );
        }
        let mut m_qs = vec![0i8; n_q * mdim];
        for (qi, qv) in query_vectors.iter().enumerate() {
            matryoshka::truncate_and_quantize_i8(
                qv,
                mdim,
                ScaleQ16::NORMALISED,
                &mut m_qs[qi * mdim..(qi + 1) * mdim],
            );
        }
        let mut m_ranked = vec![Vec::new(); n_q];
        let m_time = best_of(RUNS, || {
            for qi in 0..n_q {
                let qc = &m_qs[qi * mdim..(qi + 1) * mdim];
                let scores: Vec<(i64, usize)> = (0..n_docs)
                    .map(|di| (simd_dot(qc, &m_docs[di * mdim..(di + 1) * mdim]), di))
                    .collect();
                m_ranked[qi] = top_k(&scores, K);
            }
        });
        report(label, m_docs.len(), m_time, &m_ranked, &oracle_ranked);
    }

    // Hybrid Matryoshka 128d BQ -> 256d int8 rescore (8x)
    let mut bq_128 = BinaryIndex::new(128, caps).unwrap();
    let mut trunc_q = vec![0.0f32; 128];
    let mut trunc_d = vec![0.0f32; 128];
    for (di, dv) in doc_vectors.iter().enumerate() {
        matryoshka::truncate_and_normalize(dv, 128, &mut trunc_d);
        bq_128.insert(di as u64, &trunc_d).unwrap();
    }
    let mut m_bq_ranked = vec![Vec::new(); n_q];
    let m_bq_time = best_of(RUNS, || {
        for (qi, qv) in query_vectors.iter().enumerate() {
            matryoshka::truncate_and_normalize(qv, 128, &mut trunc_q);
            let shortlist = bq_128.search_hamming(&trunc_q, K * 8);
            let qc = &q_i8[qi * DIM..(qi + 1) * DIM];
            let rescored: Vec<(i64, usize)> = shortlist
                .iter()
                .map(|h| {
                    let d = h.id as usize;
                    (simd_dot(qc, &doc_i8[d * DIM..(d + 1) * DIM]), d)
                })
                .collect();
            m_bq_ranked[qi] = top_k(&rescored, K);
        }
    });
    report(
        "17. Matryoshka 128d BQ + 256d i8",
        bq_128.binary_bytes() + doc_i8.len(),
        m_bq_time,
        &m_bq_ranked,
        &oracle_ranked,
    );

    // 18. Compaction A/B across polyglot technical chunks + truncated-window regime
    std::println!(
        "\n==================== POLYGLOT COMPACTION A/B (12-doc / 12-query) ===================="
    );
    let poly_docs: &[(&str, LangId, &str)] = &[
        (
            "pt_arch",
            LangId::Pt,
            "### Guia de Replicacao ###\n---\nA arquitetura de replicacao em tempo real para o banco vetorial usa registro de transacoes para garantir a durabilidade e a consistencia entre os nos secundarios.",
        ),
        (
            "pt_quant",
            LangId::Pt,
            "### Quantizacao Binaria ###\n---\nA tecnica de quantizacao binaria reduz em trinta e duas vezes o uso de memoria RAM com comparacao Hamming e reordenacao final por produto escalar em inteiros int8.",
        ),
        (
            "pt_bolo",
            LangId::Pt,
            "### Receita de Cozinha ###\n---\nPara fazer uma calda perfeita de chocolate quente com manteiga e acucar mascavo basta misturar em fogo baixo durante cinco minutos ate engrossar.",
        ),
        (
            "en_repl",
            LangId::En,
            "### Replication Architecture ###\n---\nThe real-time replication architecture for the distributed vector database relies on a persistent write-ahead transaction log to preserve consistency across replica nodes.",
        ),
        (
            "en_bq",
            LangId::En,
            "### Binary Quantization ###\n---\nBinary quantization shrinks vector RAM usage by thirty-two times using fast POPCNT Hamming similarity followed by an exact int8 dot-product rescore pass.",
        ),
        (
            "es_repl",
            LangId::Es,
            "### Arquitectura de Replicacion ###\n---\nLa arquitectura de replicacion continua para bases vectoriales utiliza un registro persistente de transacciones para mantener consistencia en nodos distribuidos.",
        ),
        (
            "zh_arch",
            LangId::Zh,
            "### 分布式复制架构 ###\n---\n基于预写事务日志的实时索引复制协议保证多节点向量检索状态的一致性与故障恢复能力。",
        ),
        (
            "zh_bq",
            LangId::Zh,
            "### 二进制量化压缩 ###\n---\n采用1比特二进制量化配合POPCNT汉明距离检索以及int8精排可将内存占用降低三十二倍。",
        ),
    ];
    let poly_queries: &[(&str, LangId, usize)] = &[
        (
            "replicacao banco vetorial registro transacoes consistencia",
            LangId::Pt,
            0,
        ),
        ("quantizacao binaria memoria hamming int8", LangId::Pt, 1),
        (
            "real-time vector replication write-ahead log",
            LangId::En,
            3,
        ),
        (
            "binary quantization popcnt hamming int8 rescore",
            LangId::En,
            4,
        ),
        (
            "arquitectura replicacion registro transacciones",
            LangId::Es,
            5,
        ),
        ("预写事务日志 复制 协议 一致性", LangId::Zh, 6),
        ("二进制量化 汉明距离 int8 压缩", LangId::Zh, 7),
    ];

    for mode in [
        CompactMode::None,
        CompactMode::Light,
        CompactMode::StopwordPruned,
    ] {
        let mut raw_total = 0usize;
        let mut comp_total = 0usize;
        let mut doc_vecs = Vec::with_capacity(poly_docs.len());
        for &(_, lang, text) in poly_docs {
            let (compact, stats) = compact_with_stats(text.as_bytes(), lang, mode);
            raw_total += stats.raw_bytes;
            comp_total += stats.compact_bytes;
            doc_vecs.push(embed(&compact));
        }
        let mut r1 = 0usize;
        let mut mrr = 0.0f64;
        for &(q, qlang, expected) in poly_queries {
            let (q_comp, _) = compact_with_stats(q.as_bytes(), qlang, mode);
            let qv = embed(&q_comp);
            let scores: Vec<(i64, usize)> = doc_vecs
                .iter()
                .enumerate()
                .map(|(di, dv)| ((scalar::dot_f32(&qv, dv) * 65536.0) as i64, di))
                .collect();
            let top = top_k(&scores, 5);
            if top.first() == Some(&expected) {
                r1 += 1;
            }
            if let Some(pos) = top.iter().position(|&id| id == expected) {
                mrr += 1.0 / (pos + 1) as f64;
            }
        }
        let saved_pct = 100.0 * (raw_total - comp_total) as f64 / raw_total.max(1) as f64;
        std::println!(
            "  {:<15} bytes={:>4}/{:>4} (-{:>4.1}%) | R@1={}/{} ({:>5.1}%) | MRR@5={:.4}",
            alloc::format!("{mode:?}"),
            comp_total,
            raw_total,
            saved_pct,
            r1,
            poly_queries.len(),
            100.0 * r1 as f64 / poly_queries.len() as f64,
            mrr / poly_queries.len() as f64,
        );
    }

    // Truncated 100-byte context budget test (simulating tight token budget where boilerplate pushes content out)
    std::println!("\n  [Truncated 100-byte budget with leading markdown boilerplate]:");
    let padded_docs: Vec<(&str, LangId, String)> = poly_docs
        .iter()
        .map(|&(name, lang, body)| {
            (
                name,
                lang,
                alloc::format!(
                    "### DOCUMENTATION HEADER ###\n---\n```\nMETADATA VERSION 1.0.0\n```\nA documentacao detalhada sobre o modulo do sistema para o usuario final e para a equipe: {body}"
                ),
            )
        })
        .collect();
    for mode in [
        CompactMode::None,
        CompactMode::Light,
        CompactMode::StopwordPruned,
    ] {
        let mut doc_vecs = Vec::with_capacity(padded_docs.len());
        for (_, lang, text) in &padded_docs {
            let (mut compact, _) = compact_with_stats(text.as_bytes(), *lang, mode);
            if compact.len() > 120 {
                let mut end = 120;
                while end > 0 && !core::str::from_utf8(&compact[..end]).is_ok() {
                    end -= 1;
                }
                compact.truncate(end);
            }
            doc_vecs.push(embed(&compact));
        }
        let mut r1 = 0usize;
        let mut mrr = 0.0f64;
        for &(q, qlang, expected) in poly_queries {
            let (q_comp, _) = compact_with_stats(q.as_bytes(), qlang, mode);
            let qv = embed(&q_comp);
            let scores: Vec<(i64, usize)> = doc_vecs
                .iter()
                .enumerate()
                .map(|(di, dv)| ((scalar::dot_f32(&qv, dv) * 65536.0) as i64, di))
                .collect();
            let top = top_k(&scores, 5);
            if top.first() == Some(&expected) {
                r1 += 1;
            }
            if let Some(pos) = top.iter().position(|&id| id == expected) {
                mrr += 1.0 / (pos + 1) as f64;
            }
        }
        std::println!(
            "    {:<15} (window=120B) | R@1={}/{} ({:>5.1}%) | MRR@5={:.4}",
            alloc::format!("{mode:?}"),
            r1,
            poly_queries.len(),
            100.0 * r1 as f64 / poly_queries.len() as f64,
            mrr / poly_queries.len() as f64,
        );
    }
    std::println!();
}

#[test]
#[ignore = "runs controlled before/after A/B suite for all v2 semantic & performance upgrades"]
fn the_v2_semantic_upgrades_ab_suite() {
    use crate::binary::BinaryIndex;
    use crate::multivec::MultiVecIndex;
    use crate::quant::distance::{dot_f32_scalar, hamming_scalar, maxsim_f32_with, select_hamming};
    use crate::quant::rabitq::RaBitQIndex;
    use rgy_core::bm25::Bm25;
    use rgy_core::calib::fuse_relative_scores;
    use rgy_core::chunk::split_for_embedding;
    use rgy_core::lang::LangId;
    use rgy_core::lexical::{LexicalBuilder, LexicalDoc, LexicalSegment, Posting};
    use rgy_core::query::{adaptive_hybrid_weights, classify};
    use rgy_core::stem::{expand_query_terms, lexical_terms_with_stems};

    let caps = detected();

    // 1. SIMD Hamming vs Scalar (5183 x 384-bit vectors = 6 words/vec)
    std::println!("\n==================== V2 A/B SUITE ====================");
    std::println!("1. SIMD Hamming POPCNT (5183 x 384-bit vectors):");
    let words = 6usize;
    let n_vecs = 5183usize;
    let mut vec_bits = vec![0u64; n_vecs * words];
    let mut state = 0x1234_5678_9abc_def0u64;
    for slot in &mut vec_bits {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *slot = state;
    }
    let q_bits = [0x55aa_55aa_u64; 6];
    let loops = 200usize;
    let t0 = Instant::now();
    let mut sum_s = 0u64;
    for _ in 0..loops {
        for slot in vec_bits.chunks_exact(words) {
            sum_s += u64::from(hamming_scalar(&q_bits, slot));
        }
    }
    let ns_scalar = t0.elapsed().as_nanos() as f64 / (loops * n_vecs) as f64;

    let simd_fn = select_hamming(caps);
    let t1 = Instant::now();
    let mut sum_v = 0u64;
    for _ in 0..loops {
        for slot in vec_bits.chunks_exact(words) {
            sum_v += u64::from(simd_fn(&q_bits, slot));
        }
    }
    let ns_simd = t1.elapsed().as_nanos() as f64 / (loops * n_vecs) as f64;
    assert_eq!(sum_s, sum_v);
    std::println!(
        "  hamming_scalar={:.2} ns/vec | select_hamming({:?})={:.2} ns/vec | speedup={:.2}x",
        ns_scalar,
        if caps.avx512vpopcntdq {
            "avx512vpopcntdq"
        } else if caps.avx2 {
            "avx2"
        } else {
            "scalar"
        },
        ns_simd,
        ns_scalar / ns_simd.max(0.001)
    );

    // 2. RaBitQ 1-bit FWHT vs Plain 1-bit BQ on 5000 anisotropic positive-orthant 384-d vectors
    std::println!(
        "\n2. RaBitQ FWHT vs Plain 1-bit BQ (5000 dense anisotropic 384-d vectors, 100 queries):"
    );
    let dim_d = 384usize;
    let n_dense = 5000usize;
    let n_dq = 100usize;
    let make_aniso = |seed_idx: usize| -> Vec<f32> {
        let mut s = (seed_idx as u64)
            .wrapping_add(1)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut v = vec![0.05f32; dim_d];
        for (i, slot) in v.iter_mut().enumerate() {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            let noise = (s >> 44) as f32 / (1u64 << 20) as f32;
            *slot = 0.05 + 0.08 * noise;
            if i == (seed_idx * 7) % dim_d || i == (seed_idx * 13 + 3) % dim_d {
                *slot += 1.8;
            }
        }
        let norm: f32 = v.iter().map(|&x| x * x).sum::<f32>().sqrt();
        for x in &mut v {
            *x /= norm;
        }
        v
    };
    let d_vecs: Vec<Vec<f32>> = (0..n_dense).map(make_aniso).collect();
    let dq_vecs: Vec<Vec<f32>> = (0..n_dq)
        .map(|i| {
            let mut v = make_aniso(i * 41);
            // Small perturbation so exact target isn't bitwise identical.
            v[(i + 5) % dim_d] += 0.04;
            let norm: f32 = v.iter().map(|&x| x * x).sum::<f32>().sqrt();
            for x in &mut v {
                *x /= norm;
            }
            v
        })
        .collect();

    let oracle_ranks: Vec<Vec<usize>> = dq_vecs
        .iter()
        .map(|qv| {
            let mut s: Vec<(f32, usize)> = d_vecs
                .iter()
                .enumerate()
                .map(|(di, dv)| (dot_f32_scalar(qv, dv), di))
                .collect();
            s.sort_by(|a, b| b.0.total_cmp(&a.0));
            s.into_iter().take(10).map(|(_, id)| id).collect()
        })
        .collect();

    let mut plain_bq = BinaryIndex::with_rescore(dim_d, caps).unwrap();
    let mut rabitq_idx = RaBitQIndex::with_rescore(dim_d, caps).unwrap();
    for (i, v) in d_vecs.iter().enumerate() {
        plain_bq.insert(i as u64, v).unwrap();
        rabitq_idx.insert(i as u64, v).unwrap();
    }
    let measure_bq = |label: &str, kb: f64, hits_fn: &dyn Fn(&[f32]) -> Vec<usize>| {
        let t = Instant::now();
        let got: Vec<Vec<usize>> = dq_vecs.iter().map(|q| hits_fn(q)).collect();
        let us = t.elapsed().as_micros() as f64 / n_dq as f64;
        let (r1, r10) = recall_against_oracle(&got, &oracle_ranks);
        std::println!(
            "  {:<32} | {:>7.1} KB | {:>7.1} us/q | R@1={:>5.1}% | R@10={:>5.1}%",
            label,
            kb,
            us,
            r1 * 100.0,
            r10 * 100.0
        );
    };
    measure_bq(
        "Plain 1-bit BQ (Hamming only)",
        plain_bq.binary_bytes() as f64 / 1024.0,
        &|q| {
            plain_bq
                .search_hamming(q, 10)
                .into_iter()
                .map(|h| h.id as usize)
                .collect()
        },
    );
    measure_bq(
        "Plain 1-bit BQ + i8 rescore (4x)",
        plain_bq.total_bytes() as f64 / 1024.0,
        &|q| {
            plain_bq
                .search_rescore(q, 10, 4)
                .into_iter()
                .map(|h| h.id as usize)
                .collect()
        },
    );
    {
        let rabitq_pure = {
            let mut r = RaBitQIndex::new(dim_d, caps).unwrap();
            for (i, v) in d_vecs.iter().enumerate() {
                r.insert(i as u64, v).unwrap();
            }
            r
        };
        measure_bq(
            "RaBitQ 1-bit FWHT (no rescore)",
            rabitq_pure.total_bytes() as f64 / 1024.0,
            &|q| {
                rabitq_pure
                    .search(q, 10, 1)
                    .into_iter()
                    .map(|h| h.id as usize)
                    .collect()
            },
        );
    }
    measure_bq(
        "RaBitQ 1-bit FWHT + i8 rescore(4x)",
        rabitq_idx.total_bytes() as f64 / 1024.0,
        &|q| {
            rabitq_idx
                .search(q, 10, 4)
                .into_iter()
                .map(|h| h.id as usize)
                .collect()
        },
    );
    measure_bq(
        "RaBitQ 1-bit FWHT + i8 rescore(8x)",
        rabitq_idx.total_bytes() as f64 / 1024.0,
        &|q| {
            rabitq_idx
                .search(q, 10, 8)
                .into_iter()
                .map(|h| h.id as usize)
                .collect()
        },
    );

    // 3. Tier-3 Compressed MultiVecIndex (MaxSim) vs raw f32 MaxSim
    std::println!(
        "\n3. Tier-3 MultiVec MaxSim Compression (200 docs x 32 toks x 64d, 40 queries):"
    );
    let mv_dim = 64usize;
    let mv_toks = 32usize;
    let mv_docs = 200usize;
    let mut mv_raw: Vec<Vec<f32>> = Vec::with_capacity(mv_docs);
    for d in 0..mv_docs {
        let mut flat = vec![0.0f32; mv_toks * mv_dim];
        for t in 0..mv_toks {
            let mut s = ((d as u64) * 0x9e37_79b9 + ((t / 4) as u64) * 0x517c_c1b7) ^ 0x1234_5678;
            for dim_i in 0..mv_dim {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                flat[t * mv_dim + dim_i] = ((s >> 40) as f32 / 8_388_608.0) - 1.0;
            }
            let n = dot_f32_scalar(
                &flat[t * mv_dim..(t + 1) * mv_dim],
                &flat[t * mv_dim..(t + 1) * mv_dim],
            )
            .sqrt();
            if n > 0.0 {
                for x in &mut flat[t * mv_dim..(t + 1) * mv_dim] {
                    *x /= n;
                }
            }
        }
        mv_raw.push(flat);
    }
    let mv_qs: Vec<(Vec<f32>, usize)> = (0..40)
        .map(|qi| {
            let target = qi * 4;
            let q = mv_raw[target][..4 * mv_dim].to_vec();
            (q, target)
        })
        .collect();
    let cand_ids: Vec<u64> = (0..mv_docs as u64).collect();
    let raw_bytes_total = mv_docs * mv_toks * mv_dim * 4;

    let t_raw_mv = Instant::now();
    let mut raw_r1 = 0usize;
    for (qv, target) in &mv_qs {
        let mut best_id = 0usize;
        let mut best_s = f32::NEG_INFINITY;
        for (di, dv) in mv_raw.iter().enumerate() {
            let s = maxsim_f32_with(dot_f32_scalar, qv, 4, dv, mv_toks, mv_dim);
            if s > best_s {
                best_s = s;
                best_id = di;
            }
        }
        if best_id == *target {
            raw_r1 += 1;
        }
    }
    let us_raw_mv = t_raw_mv.elapsed().as_micros() as f64 / mv_qs.len() as f64;
    std::println!(
        "  f32 MaxSim exact (pool=1x)       | {:>7.1} KB ( 1.0x) | {:>7.1} us/q | R@1={:>5.1}%",
        raw_bytes_total as f64 / 1024.0,
        us_raw_mv,
        100.0 * raw_r1 as f64 / mv_qs.len() as f64
    );
    for pool in [1usize, 2, 4] {
        let mut idx = MultiVecIndex::new(mv_dim, caps).unwrap();
        for (di, dv) in mv_raw.iter().enumerate() {
            idx.insert(di as u64, dv, mv_toks, pool).unwrap();
        }
        let tm = Instant::now();
        let mut r1 = 0usize;
        for (qv, target) in &mv_qs {
            let hits = idx.rerank(qv, 4, &cand_ids);
            if hits.first().map(|h| h.id as usize) == Some(*target) {
                r1 += 1;
            }
        }
        let us = tm.elapsed().as_micros() as f64 / mv_qs.len() as f64;
        let kb = idx.code_bytes() as f64 / 1024.0;
        let ratio = raw_bytes_total as f64 / idx.code_bytes() as f64;
        std::println!(
            "  MultiVec int8 (pool={}x)          | {:>7.1} KB ({:>4.1}x) | {:>7.1} us/q | R@1={:>5.1}%",
            pool,
            kb,
            ratio,
            us,
            100.0 * r1 as f64 / mv_qs.len() as f64
        );
    }

    // 4. PT-BR Stemming + Bilingual Technical Synonyms vs Baseline BM25
    std::println!(
        "\n4. PT-BR Stemming + Bilingual Technical Synonyms vs Baseline BM25 (10 queries):"
    );
    let corpus_pt_en: &[(&str, LangId)] = &[
        (
            "Guia de replicacao continua entre servidores vetoriais distribuido",
            LangId::Pt,
        ),
        (
            "Manual de autenticacao de usuarios com chaves derivadas PBKDF2",
            LangId::Pt,
        ),
        (
            "Procedimento para quantizacao de vetores e reducao de memoria",
            LangId::Pt,
        ),
        (
            "Segment encryption and disk storage integrity with XChaCha20",
            LangId::En,
        ),
        (
            "Database failover recovery and transaction log replay",
            LangId::En,
        ),
        (
            "Search latency optimization and chunking strategy",
            LangId::En,
        ),
        (
            "Receita tradicional de bolo de chocolate com brigadeiro",
            LangId::Pt,
        ),
        (
            "Guia de jardinagem urbana e cultivo de hortalicas organicas",
            LangId::Pt,
        ),
        (
            "Distributed index compaction and binary compression",
            LangId::En,
        ),
        (
            "Configuracao de servidor e gerenciamento de permissoes",
            LangId::Pt,
        ),
    ];
    let q_morph: &[(&str, LangId, usize)] = &[
        ("como replicando servidores vetoriais", LangId::Pt, 0),
        ("autenticar usuarios com chaves", LangId::Pt, 1),
        ("quantizado memoria vetores", LangId::Pt, 2),
        ("criptografia disco armazenamento", LangId::Pt, 3),
        ("falha transacoes banco", LangId::Pt, 4),
        ("desempenho fragmentacao busca", LangId::Pt, 5),
        ("compactando indice distribuido", LangId::Pt, 8),
        ("configurar permissoes servidor", LangId::Pt, 9),
        ("database replication failure log", LangId::En, 4),
        ("disk storage cryptography", LangId::En, 3),
    ];
    let build_lex = |stemmed: bool| -> Vec<u8> {
        let mut b = LexicalBuilder::new(Bm25::DEFAULT);
        for (i, (text, lang)) in corpus_pt_en.iter().enumerate() {
            let raw_len = rgy_core::token::folded_terms(text.as_bytes()).len() as u32;
            let terms = if stemmed {
                lexical_terms_with_stems(text.as_bytes(), *lang)
            } else {
                rgy_core::token::folded_terms(text.as_bytes())
            };
            let slot = b.push_doc(LexicalDoc {
                doc_id: i as u64,
                chunk_id: i as u64,
                file_id: i as u64,
                token_count: raw_len,
                total_len: raw_len,
            });
            let mut tf_map = alloc::collections::BTreeMap::new();
            for t in terms {
                *tf_map.entry(t).or_insert(0u32) += 1;
            }
            for (t, tf) in tf_map {
                b.push_posting(
                    &t,
                    Posting {
                        doc_id: slot,
                        tf,
                        field_mask: 1 << 3,
                    },
                );
            }
        }
        b.finish()
    };
    for (label, stemmed) in [
        ("Baseline BM25 (no stem/synonym)", false),
        ("Upgraded BM25 (stem+bilingual)", true),
    ] {
        let bytes = build_lex(stemmed);
        let seg = LexicalSegment::new(&bytes).unwrap();
        let mut r1 = 0usize;
        let mut mrr = 0.0f64;
        for &(qt, ql, expected) in q_morph {
            let terms = if stemmed {
                expand_query_terms(qt.as_bytes(), ql, true)
            } else {
                rgy_core::token::folded_terms(qt.as_bytes())
            };
            let refs: Vec<&[u8]> = terms.iter().map(Vec::as_slice).collect();
            let hits = seg.search(&refs, &[256; 8]);
            if hits.first().map(|h| h.doc_id as usize) == Some(expected) {
                r1 += 1;
            }
            if let Some(p) = hits.iter().position(|h| h.doc_id as usize == expected) {
                mrr += 1.0 / (p + 1) as f64;
            }
        }
        std::println!(
            "  {:<32} | R@1={:>2}/{} ({:>5.1}%) | MRR={:.4}",
            label,
            r1,
            q_morph.len(),
            100.0 * r1 as f64 / q_morph.len() as f64,
            mrr / q_morph.len() as f64
        );
    }

    // 5. Adaptive Weights + Relative Score Fusion vs Fixed RRF
    std::println!("\n5. Adaptive Weights + Relative Score Fusion vs Fixed RRF:");
    let code_doc_ids = [(10u64, 9500i64), (20u64, 900i64), (30u64, 800i64)];
    let nl_dense_dominance = [(20u64, 65000i64), (10u64, 52000i64), (30u64, 48000i64)];
    let mut rrf_ok = 0usize;
    let mut rel_ok = 0usize;
    type FusionCase<'a> = (&'a str, &'a [(u64, i64)], &'a [(u64, i64)], u64);
    let fusion_cases: &[FusionCase<'_>] = &[
        // Case A: identifier query with huge lexical margin -> doc 10 must win even though doc 20 ties RRF rank!
        (
            "idmap_ad",
            &code_doc_ids,
            &[(20u64, 601), (10u64, 600), (30u64, 599)],
            10,
        ),
        // Case B: PT-BR NL query where dense margin strongly picks doc 20 while lex has tiny noise edge for 10
        (
            "como replicar dados com seguranca?",
            &[(10u64, 1020), (20u64, 1010), (30u64, 900)],
            &nl_dense_dominance,
            20,
        ),
    ];
    for &(q, lex, dense, expected) in fusion_cases {
        let lex_ids: Vec<u64> = lex.iter().map(|&(id, _)| id).collect();
        let dense_ids: Vec<u64> = dense.iter().map(|&(id, _)| id).collect();
        let fixed_rrf = rgy_core::rrf::fuse_weighted(&[(&lex_ids, 102), (&dense_ids, 154)], 60);
        if fixed_rrf.first().map(|&(id, _)| id) == Some(expected) {
            rrf_ok += 1;
        }
        let (w, _) = adaptive_hybrid_weights(classify(q.as_bytes()), q.as_bytes(), LangId::Pt);
        let rel = fuse_relative_scores(lex, dense, &[], w, 60);
        if rel.first().map(|&(id, _)| id) == Some(expected) {
            rel_ok += 1;
        }
    }
    std::println!(
        "  Fixed RRF ([102,154])            | R@1={}/{}\n  Adaptive + Relative Score Fusion | R@1={}/{}",
        rrf_ok,
        fusion_cases.len(),
        rel_ok,
        fusion_cases.len(),
    );

    // 6. Parent-Child Sub-Chunking (`split_for_embedding`) vs Naive Head Truncation on Tail Answers
    std::println!(
        "\n6. Parent-Child Sub-Chunking vs Naive Head Truncation (long PT docs, tail answer):"
    );
    let intro = "Introducao geral de infraestrutura corporativa sistema corporativo padronizado modulo base operacoes.\n".repeat(12);
    let long_docs: Vec<String> = vec![
        alloc::format!(
            "{intro}\nSecao final: replicacao distribuida com log persistente e consistencia transacional."
        ),
        alloc::format!(
            "{intro}\nSecao final: criptografia autenticada XChaCha20 e derivacao de chave PBKDF2."
        ),
        alloc::format!(
            "{intro}\nSecao final: receita de bolo de chocolate caseiro com cobertura de brigadeiro."
        ),
        alloc::format!(
            "{intro}\nSecao final: cultivo de tomates organicos e horta residencial sustentável."
        ),
    ];
    let tail_queries: &[(&str, usize)] = &[
        ("replicacao log persistente transacional", 0),
        ("criptografia XChaCha20 derivacao PBKDF2", 1),
        ("bolo chocolate cobertura brigadeiro", 2),
        ("cultivo tomates organicos horta", 3),
    ];
    let mut trunc_r1 = 0usize;
    let mut pc_r1 = 0usize;
    let trunc_vecs: Vec<Vec<f32>> = long_docs
        .iter()
        .map(|d| {
            let spans = split_for_embedding(d.as_bytes(), 64, 0);
            let (s, e) = spans[0];
            embed(&d.as_bytes()[s..e])
        })
        .collect();
    let pc_vecs: Vec<Vec<f32>> = long_docs
        .iter()
        .map(|d| {
            let spans = split_for_embedding(d.as_bytes(), 64, 56);
            let mut sum = vec![0.0f32; DIM];
            for (s, e) in spans {
                let v = embed(&d.as_bytes()[s..e]);
                for (dst, src) in sum.iter_mut().zip(v) {
                    *dst += src;
                }
            }
            let n = sum.iter().map(|&x| x * x).sum::<f32>().sqrt();
            if n > 0.0 {
                for x in &mut sum {
                    *x /= n;
                }
            }
            sum
        })
        .collect();
    for &(qt, expected) in tail_queries {
        let qv = embed(qt.as_bytes());
        let top_trunc = trunc_vecs
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| dot_f32_scalar(&qv, a).total_cmp(&dot_f32_scalar(&qv, b)))
            .map(|(i, _)| i);
        let top_pc = pc_vecs
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| dot_f32_scalar(&qv, a).total_cmp(&dot_f32_scalar(&qv, b)))
            .map(|(i, _)| i);
        if top_trunc == Some(expected) {
            trunc_r1 += 1;
        }
        if top_pc == Some(expected) {
            pc_r1 += 1;
        }
    }
    std::println!(
        "  Naive Head Truncation (64 tok)   | R@1={}/{} ({:>5.1}%)\n  Parent-Child Sub-Chunking (64t)  | R@1={}/{} ({:>5.1}%)\n",
        trunc_r1,
        tail_queries.len(),
        100.0 * trunc_r1 as f64 / tail_queries.len() as f64,
        pc_r1,
        tail_queries.len(),
        100.0 * pc_r1 as f64 / tail_queries.len() as f64,
    );
}
