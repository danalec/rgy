// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end integration tests for bounded-RAM multi-shard flushing (`RGY_SHARD_FILES`),
//! `status` file/chunk aggregation, parallel multi-shard `--hybrid`/`--lexical` search,
//! and incremental shard pruning/carrying across generations.

use std::path::PathBuf;
use std::process::Command;

use rgy_core::format::SegmentKind;
use rgy_proto::{Json, read_json};
use rgy_store::store::Store;

fn temp_workspace(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "rgy-sharded-e2e-{name}-{}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp workspace");
    dir
}

fn json_obj_get<'a>(obj: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    obj.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn parse_json_obj(stdout: &str) -> Vec<(String, Json)> {
    let line = stdout
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'))
        .unwrap_or_else(|| stdout.trim());
    let parsed = read_json(line).expect("valid JSON output");
    match parsed {
        Json::Obj(fields) => fields,
        other => panic!("expected JSON object, got {other:?} from {stdout}"),
    }
}

fn result_paths(stdout: &str) -> Vec<String> {
    let fields = parse_json_obj(stdout);
    let Some(Json::Arr(results)) = json_obj_get(&fields, "results") else {
        panic!("missing results array in {stdout}");
    };
    results
        .iter()
        .map(|item| {
            let Json::Obj(f) = item else {
                panic!("expected result object");
            };
            let Some(Json::Str(path)) = json_obj_get(f, "path") else {
                panic!("missing path in result");
            };
            path.clone()
        })
        .collect()
}

#[test]
fn multi_shard_sync_search_and_incremental_prune_end_to_end() {
    let bin = env!("CARGO_BIN_EXE_searchctl");
    let base = temp_workspace("cycle");
    let corpus = base.join("corpus");
    let index = base.join("index");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::create_dir_all(&index).unwrap();

    let docs = [
        (
            "doc_alpha.md",
            "quasarbeacon documentation covering storage engines and bounded memory orchestration.\n",
        ),
        (
            "doc_beta.md",
            "tangerinevault removable note about ephemeral cache eviction and disk queues.\n",
        ),
        (
            "doc_gamma.md",
            "cobaltprism telemetry guide for distributed query latency and index calibration.\n",
        ),
        (
            "doc_delta.md",
            "velvetcomet manual detailing Portuguese semantic retrieval and multilingual tokens.\n",
        ),
        (
            "doc_epsilon.md",
            "amberhorizon reference describing binary quantization and SIMD popcount kernels.\n",
        ),
        (
            "doc_zeta.md",
            "obsidiangrove specification for atomic manifest publishing across segments.\n",
        ),
    ];
    for (name, body) in &docs {
        std::fs::write(corpus.join(name), body).unwrap();
    }

    // 1. Initial sync forced into 3 shards (2 files per shard) using BinaryIndex.
    let sync1 = Command::new(bin)
        .env("RGY_SHARD_FILES", "2")
        .env("RGY_ANN_INDEX", "binary")
        .args([
            "sync",
            "--root",
            corpus.to_str().unwrap(),
            "--index",
            index.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run initial sharded sync");
    assert!(
        sync1.status.success(),
        "sync1 failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&sync1.stdout),
        String::from_utf8_lossy(&sync1.stderr)
    );
    let sync1_json = parse_json_obj(&String::from_utf8_lossy(&sync1.stdout));
    assert_eq!(json_obj_get(&sync1_json, "files"), Some(&Json::Num(6.0)));

    let store = Store::open(&index).expect("open store");
    let manifest1 = store.current_manifest().expect("manifest published");
    let lexical_shards1 = manifest1.segments_of(SegmentKind::Lexical).count();
    assert_eq!(
        lexical_shards1, 3,
        "expected 3 lexical shards with RGY_SHARD_FILES=2 across 6 files, got {lexical_shards1}"
    );
    assert_eq!(manifest1.segments_of(SegmentKind::Chunk).count(), 3);
    assert_eq!(manifest1.segments_of(SegmentKind::Vector).count(), 3);

    // 2. Verify `status --json` reports exact total files and chunks across shards.
    let status1 = Command::new(bin)
        .args(["status", "--index", index.to_str().unwrap(), "--json"])
        .output()
        .expect("run status");
    assert!(status1.status.success());
    let status1_json = parse_json_obj(&String::from_utf8_lossy(&status1.stdout));
    assert_eq!(json_obj_get(&status1_json, "files"), Some(&Json::Num(6.0)));
    assert_eq!(json_obj_get(&status1_json, "chunks"), Some(&Json::Num(6.0)));

    // 3. Query tokens spread across all 3 shards via `--hybrid` and `--lexical`.
    for (flag, token, expected_suffix) in [
        ("--hybrid", "quasarbeacon", "doc_alpha.md"),
        ("--lexical", "cobaltprism", "doc_gamma.md"),
        ("--hybrid", "obsidiangrove", "doc_zeta.md"),
    ] {
        let out = Command::new(bin)
            .args([flag, "--index", index.to_str().unwrap(), "--json", token])
            .output()
            .expect("query sharded index");
        assert!(
            out.status.success(),
            "query {token} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let paths = result_paths(&String::from_utf8_lossy(&out.stdout));
        assert!(
            paths.iter().any(|p| p.ends_with(expected_suffix)),
            "expected {expected_suffix} for {flag} '{token}', got {paths:?}"
        );
    }

    // 4. Incremental sync: modify 1 file, delete 1 file, add 1 new file.
    std::fs::write(
        corpus.join("doc_alpha.md"),
        "quasarbeacon documentation updated with amethystphoenix retrieval pipeline details.\n",
    )
    .unwrap();
    std::fs::remove_file(corpus.join("doc_beta.md")).unwrap();
    std::fs::write(
        corpus.join("doc_omega.md"),
        "saffronlantern fresh manual added in incremental sharded generation.\n",
    )
    .unwrap();

    let sync2 = Command::new(bin)
        .env("RGY_SHARD_FILES", "2")
        .env("RGY_ANN_INDEX", "binary")
        .args([
            "sync",
            "--root",
            corpus.to_str().unwrap(),
            "--index",
            index.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run incremental sharded sync");
    assert!(
        sync2.status.success(),
        "sync2 failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&sync2.stdout),
        String::from_utf8_lossy(&sync2.stderr)
    );
    let sync2_json = parse_json_obj(&String::from_utf8_lossy(&sync2.stdout));
    assert_eq!(json_obj_get(&sync2_json, "files"), Some(&Json::Num(6.0)));
    assert_eq!(
        json_obj_get(&sync2_json, "extracted"),
        Some(&Json::Num(2.0)),
        "only the modified + newly created file should be re-extracted: {sync2_json:?}"
    );

    // Confirm deleted token is gone (exit code 1 = no match) and updated/new tokens are found.
    let del_out = Command::new(bin)
        .args([
            "--lexical",
            "--index",
            index.to_str().unwrap(),
            "--json",
            "tangerinevault",
        ])
        .output()
        .expect("query deleted token");
    assert_eq!(
        del_out.status.code(),
        Some(1),
        "expected exit code 1 (no matches) for deleted token, got {:?}, stderr={}",
        del_out.status.code(),
        String::from_utf8_lossy(&del_out.stderr)
    );
    assert!(
        result_paths(&String::from_utf8_lossy(&del_out.stdout)).is_empty(),
        "deleted doc_beta.md must not appear in results"
    );

    for (token, expected_suffix) in [
        ("amethystphoenix", "doc_alpha.md"),
        ("saffronlantern", "doc_omega.md"),
        ("amberhorizon", "doc_epsilon.md"),
    ] {
        let out = Command::new(bin)
            .args([
                "--hybrid",
                "--index",
                index.to_str().unwrap(),
                "--json",
                token,
            ])
            .output()
            .expect("query after incremental sync");
        assert!(out.status.success());
        let paths = result_paths(&String::from_utf8_lossy(&out.stdout));
        assert!(
            paths.iter().any(|p| p.ends_with(expected_suffix)),
            "expected {expected_suffix} for '{token}' after incremental sync, got {paths:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn single_shard_sync_preserves_prefix_chunks_and_supersedes_truncated_files() {
    let base = temp_workspace("single_shard_sync");
    let root = base.join("root");
    let index = base.join("idx");
    std::fs::create_dir_all(&root).unwrap();

    // Multi-paragraph file large enough to span multiple chunks (~8 KiB) plus a second file we'll truncate to 0.
    let mut doc = String::from("prefixuntouchedquantum line zero.\n\n");
    for i in 0..160 {
        doc.push_str(&format!(
            "Paragraph {i}: spacer text with enough words to advance byte offsets steadily across chunks.\n\n"
        ));
    }
    doc.push_str("suffixoriginalorchard at end.\n");
    std::fs::write(root.join("big.md"), &doc).unwrap();
    std::fs::write(
        root.join("vanish.md"),
        "truncatedphantom before emptying.\n",
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_searchctl");
    let s1 = Command::new(bin)
        .env("RGY_ANN_INDEX", "binary")
        .args([
            "sync",
            "--root",
            root.to_str().unwrap(),
            "--index",
            index.to_str().unwrap(),
        ])
        .output()
        .expect("initial single-shard sync");
    assert!(
        s1.status.success(),
        "sync1 failed: {}",
        String::from_utf8_lossy(&s1.stderr)
    );

    // Edit ONLY the suffix of big.md, and truncate vanish.md to 0 bytes (0 chunks).
    let edited = doc.replace("suffixoriginalorchard", "suffixreplacedcobalt");
    std::fs::write(root.join("big.md"), &edited).unwrap();
    std::fs::write(root.join("vanish.md"), "").unwrap();

    let s2 = Command::new(bin)
        .env("RGY_ANN_INDEX", "binary")
        .args([
            "sync",
            "--root",
            root.to_str().unwrap(),
            "--index",
            index.to_str().unwrap(),
        ])
        .output()
        .expect("incremental single-shard sync");
    assert!(
        s2.status.success(),
        "sync2 failed: {}",
        String::from_utf8_lossy(&s2.stderr)
    );

    // Unchanged prefix token MUST still be searchable via hybrid/semantic (BinaryIndex intact).
    for token in ["prefixuntouchedquantum", "suffixreplacedcobalt"] {
        let q = Command::new(bin)
            .args([
                "--hybrid",
                "--index",
                index.to_str().unwrap(),
                "--json",
                token,
            ])
            .output()
            .expect("query surviving marker");
        assert!(
            q.status.success(),
            "expected hit for {token}, stderr={}",
            String::from_utf8_lossy(&q.stderr)
        );
        let paths = result_paths(&String::from_utf8_lossy(&q.stdout));
        assert!(paths.iter().any(|p| p.ends_with("big.md")), "{paths:?}");
    }

    // Truncated 0-byte file's old token must NOT remain as a ghost chunk/lexical entry.
    let stale_q = Command::new(bin)
        .args([
            "--lexical",
            "--index",
            index.to_str().unwrap(),
            "--json",
            "truncatedphantom",
        ])
        .output()
        .expect("query truncated marker");
    assert_eq!(stale_q.status.code(), Some(1));
    assert!(result_paths(&String::from_utf8_lossy(&stale_q.stdout)).is_empty());

    let _ = std::fs::remove_dir_all(&base);
}
