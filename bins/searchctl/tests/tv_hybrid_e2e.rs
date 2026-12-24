// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end integration tests for Tesla Valve (diodic) search as the `Exact` arm
//! paired with semantic + BM25 hybrid retrieval:
//! - `sync --tv-dir <idx>/tv` builds the TV pack store and `RetrievalSession` auto-discovers `<idx>/tv`.
//! - `--exact` routes directly to TV (`exact > 0`, `lexical == 0`, `semantic == 0`) for regex, symbols, hex, and literal fallback.
//! - `--hybrid` auto-routes exact query classes (`Regex`, `Identifier`, `ErrorCode`, `Cve`) to TV, falls back to BM25+Dense on TV miss, and keeps natural sentences with `(+)` on BM25+Dense.
//! - `--hybrid` with a `"quoted exact phrase"` fuses all 3 arms (`exact > 0`), boosting the exact-phrase file to rank #1, while unquoted natural queries keep `exact == 0`.
//! - Explicit `--lexical` / `--semantic` keep `exact == 0`.
//! - Multi-shard (`RGY_SHARD_FILES=2`), `searchctl serve --hybrid`, and MCP `rgy_retrieve` (`hybrid` and `exact`) work end-to-end.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use rgy_proto::{Json, read_json};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_searchctl")
}

fn temp_workspace(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "rgy-tv-hybrid-e2e-{tag}-{}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp workspace");
    dir
}

fn obj_get<'a>(obj: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    obj.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn parse_result_items(stdout: &str) -> Vec<Vec<(String, Json)>> {
    let line = stdout
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'))
        .unwrap_or_else(|| stdout.trim());
    let parsed = read_json(line).unwrap_or_else(|| panic!("invalid JSON: {stdout}"));
    let Json::Obj(fields) = parsed else {
        panic!("expected JSON object: {stdout}");
    };
    let Some(Json::Arr(items)) = obj_get(&fields, "results") else {
        panic!("expected results array in {stdout}");
    };
    items
        .iter()
        .map(|it| match it {
            Json::Obj(f) => f.clone(),
            other => panic!("expected hit object, got {other:?}"),
        })
        .collect()
}

fn hit_path(item: &[(String, Json)]) -> String {
    let Some(Json::Str(p)) = obj_get(item, "path") else {
        panic!("missing path in hit {item:?}");
    };
    p.clone()
}

fn hit_score_signal(item: &[(String, Json)], signal: &str) -> f64 {
    let Some(Json::Obj(scores)) = obj_get(item, "scores") else {
        panic!("missing scores in hit {item:?}");
    };
    let Some(Json::Num(v)) = obj_get(scores, signal) else {
        panic!("missing signal '{signal}' in scores {scores:?}");
    };
    *v
}

fn run_query(index: &Path, args: &[&str]) -> (i32, String, String) {
    let mut full_args = vec!["--index", index.to_str().unwrap(), "--json"];
    full_args.extend_from_slice(args);
    let out = Command::new(bin())
        .args(&full_args)
        .output()
        .expect("run searchctl query");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn populate_sample_corpus(corpus: &Path) {
    std::fs::create_dir_all(corpus).unwrap();
    let files = [
        (
            "wire_protocol.rs",
            "pub fn wire_match(frame: &[u8]) -> Option<u32> {\n\
             let magic = 0xCAFEBABEu32;\n\
             Some(magic ^ frame.len() as u32)\n\
             }\n\
             pub fn adaptive_hybrid_weights_helper() {}\n",
        ),
        (
            "security_advisory.md",
            "# Advisory CVE-2024-98765\n\
             error 0x80070005 occurs when credential isolation blocks legacy pipe handles.\n",
        ),
        (
            "biology_alpha.md",
            "A high microerythrocyte count raises vulnerability to severe anemia in \
             homozygous alpha (+)- thalassemia trait subjects during clinical screening.\n",
        ),
        (
            "phrase_loose.md",
            "Reciprocal fusion algorithms combine rank lists from distributed workers across hosts.\n\
             Weighted rank signals improve fusion throughput in concurrent pipelines.\n",
        ),
        (
            "phrase_exact.md",
            "Design notes on \"reciprocal rank fusion\" and calibrated scoring in retrieval.\n\
             This passage discusses reciprocal rank fusion in detail.\n",
        ),
        (
            "storage_engine.md",
            "Pack stores mmap immutable payloads and compact stale blocks incrementally.\n",
        ),
    ];
    for (name, body) in files {
        std::fs::write(corpus.join(name), body).unwrap();
    }
}

struct ChildJsonLineProc {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl ChildJsonLineProc {
    fn spawn(args: &[&str]) -> Self {
        let mut child = Command::new(bin())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn searchctl child");
        let stdin = Some(child.stdin.take().unwrap());
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn dump_failure(&mut self, ctx: &str) -> ! {
        self.stdin.take();
        let mut stderr = String::new();
        if let Some(mut se) = self.child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut se, &mut stderr);
        }
        let status = self.child.wait();
        panic!("{ctx}: status={status:?}, stderr={stderr}");
    }

    fn send_line(&mut self, line: &str) -> String {
        if let Err(e) = self
            .stdin
            .as_mut()
            .unwrap()
            .write_all(line.as_bytes())
            .and_then(|()| {
                if !line.ends_with('\n') {
                    self.stdin.as_mut().unwrap().write_all(b"\n")?;
                }
                self.stdin.as_mut().unwrap().flush()
            })
        {
            self.dump_failure(&format!("write failed ({e}) for {line}"));
        }
        let mut resp = String::new();
        if let Err(e) = self.stdout.read_line(&mut resp) {
            self.dump_failure(&format!("read failed ({e}) for {line}"));
        }
        if resp.is_empty() {
            self.dump_failure(&format!("EOF on stdout for {line}"));
        }
        resp
    }
}

impl Drop for ChildJsonLineProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn tv_exact_hybrid_routing_fallback_and_quoted_fusion_end_to_end() {
    let base = temp_workspace("single");
    let corpus = base.join("corpus");
    let index = base.join("index");
    let tv_dir = index.join("tv");
    std::fs::create_dir_all(&index).unwrap();
    populate_sample_corpus(&corpus);

    // 1. `sync --tv-dir <index>/tv` builds both the retrieval index and TV pack store.
    let sync = Command::new(bin())
        .args([
            "sync",
            "--root",
            corpus.to_str().unwrap(),
            "--index",
            index.to_str().unwrap(),
            "--tv-dir",
            tv_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run sync with --tv-dir");
    assert!(
        sync.status.success(),
        "sync failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&sync.stdout),
        String::from_utf8_lossy(&sync.stderr)
    );
    assert!(
        tv_dir.join("manifest.tvm").is_file(),
        "TV manifest.tvm must be created by sync --tv-dir"
    );

    // 2. Explicit `--exact` without passing `--tv-dir` (auto-discovers `<index>/tv`):
    //    - Regex pattern `0x[0-9a-fA-F]{8}` matches both `0xCAFEBABE` and `0x80070005`.
    let (code, out, err) = run_query(&index, &["--exact", r"0x[0-9a-fA-F]{8}"]);
    assert_eq!(code, 0, "exact regex failed: {err}");
    let hits = parse_result_items(&out);
    assert_eq!(hits.len(), 2, "expected 2 files with 8-digit hex: {out}");
    for h in &hits {
        assert!(
            hit_score_signal(h, "exact") > 0.0,
            "expected exact > 0: {h:?}"
        );
        assert_eq!(hit_score_signal(h, "lexical"), 0.0);
        assert_eq!(hit_score_signal(h, "semantic"), 0.0);
    }

    //    - Unbalanced-paren literal `fn wire_match(` falls back to escaped literal cleanly.
    let (code, out, err) = run_query(&index, &["--exact", "fn wire_match("]);
    assert_eq!(code, 0, "exact fn signature failed: {err}");
    let hits = parse_result_items(&out);
    assert_eq!(hits.len(), 1);
    assert!(hit_path(&hits[0]).ends_with("wire_protocol.rs"));
    assert!(hit_score_signal(&hits[0], "exact") > 0.0);

    // 3. `--hybrid` auto-routing:
    //    - Identifier / CVE / ErrorCode -> TV primary (`exact > 0`, 100% precision).
    let (code, out, err) = run_query(&index, &["--hybrid", "CVE-2024-98765"]);
    assert_eq!(code, 0, "hybrid CVE failed: {err}");
    let hits = parse_result_items(&out);
    assert_eq!(hits.len(), 1);
    assert!(hit_path(&hits[0]).ends_with("security_advisory.md"));
    assert!(hit_score_signal(&hits[0], "exact") > 0.0);

    let (code, out, err) = run_query(&index, &["--hybrid", "adaptive_hybrid_weights_helper"]);
    assert_eq!(code, 0, "hybrid identifier failed: {err}");
    let hits = parse_result_items(&out);
    assert_eq!(hits.len(), 1);
    assert!(hit_path(&hits[0]).ends_with("wire_protocol.rs"));

    //    - TV miss on identifier falls back to BM25+Dense (`exact == 0`, returns lexical/semantic hit).
    let (code, out, err) = run_query(&index, &["--hybrid", "storage_engine_missing_symbol"]);
    // May still match via lexical token `storage` / `engine`, or return exit 1 if none.
    // Test a token whose `_` makes it Identifier while lexical parts exist:
    assert!(code == 0 || code == 1, "unexpected code {code}: {err}");
    if code == 0 {
        let hits = parse_result_items(&out);
        assert_eq!(hit_score_signal(&hits[0], "exact"), 0.0);
    }
    let (code, out, err) = run_query(&index, &["--hybrid", "credential_isolation"]);
    assert_eq!(code, 0, "fallback identifier query failed: {err}");
    let hits = parse_result_items(&out);
    assert!(hit_path(&hits[0]).ends_with("security_advisory.md"));
    assert_eq!(hit_score_signal(&hits[0], "exact"), 0.0);
    assert!(hit_score_signal(&hits[0], "lexical") > 0.0);

    //    - Long natural-language sentence containing `(+)` must stay on BM25+Dense (`exact == 0`).
    let (code, out, err) = run_query(
        &index,
        &[
            "--hybrid",
            "A high microerythrocyte count raises vulnerability in alpha (+)- thalassemia subjects.",
        ],
    );
    assert_eq!(code, 0, "parenthetical NL sentence failed: {err}");
    let hits = parse_result_items(&out);
    assert!(!hits.is_empty());
    assert!(hit_path(&hits[0]).ends_with("biology_alpha.md"));
    assert_eq!(hit_score_signal(&hits[0], "exact"), 0.0);

    // 4. `--hybrid` with `"quoted exact phrase"` fuses 3 arms and promotes the exact phrase doc.
    let (code, out, err) = run_query(
        &index,
        &["--hybrid", r#"how does "reciprocal rank fusion" work"#],
    );
    assert_eq!(code, 0, "quoted hybrid failed: {err}");
    let hits = parse_result_items(&out);
    assert!(!hits.is_empty());
    assert!(
        hit_path(&hits[0]).ends_with("phrase_exact.md"),
        "expected phrase_exact.md first, got {hits:?}"
    );
    assert!(hit_score_signal(&hits[0], "exact") > 0.0);

    //    Unquoted natural query keeps `exact == 0`.
    let (code, out, err) = run_query(&index, &["--hybrid", "reciprocal fusion rank lists"]);
    assert_eq!(code, 0, "unquoted hybrid failed: {err}");
    let hits = parse_result_items(&out);
    assert!(!hits.is_empty());
    for h in &hits {
        assert_eq!(hit_score_signal(h, "exact"), 0.0);
    }

    // 5. Explicit `--lexical` and `--semantic` keep `exact == 0` even on exact/quoted queries.
    let (code, out, err) = run_query(&index, &["--lexical", "CVE-2024-98765"]);
    assert_eq!(code, 0, "explicit lexical failed: {err}");
    for h in parse_result_items(&out) {
        assert_eq!(hit_score_signal(&h, "exact"), 0.0);
    }
    let (code, out, err) = run_query(&index, &["--semantic", r#""reciprocal rank fusion""#]);
    assert_eq!(code, 0, "explicit semantic failed: {err}");
    for h in parse_result_items(&out) {
        assert_eq!(hit_score_signal(&h, "exact"), 0.0);
    }

    // 6. Resident `searchctl serve --hybrid` with auto-discovered TV store.
    let mut serve =
        ChildJsonLineProc::spawn(&["serve", "--index", index.to_str().unwrap(), "--hybrid"]);
    let sresp =
        serve.send_line(r#"{"op":"retrieve","q":"0x[0-9a-fA-F]{8}","mode":"hybrid","limit":10}"#);
    let shits = parse_result_items(&sresp);
    assert_eq!(shits.len(), 2, "serve hybrid TV routing failed: {sresp}");
    assert!(hit_score_signal(&shits[0], "exact") > 0.0);
    drop(serve);

    // 7. MCP `rgy_retrieve` supports both `hybrid` (with TV exact routing) and `exact`.
    let mut mcp = ChildJsonLineProc::spawn(&[
        "--mcp",
        "--root",
        corpus.to_str().unwrap(),
        "--mcp-allow-root",
        index.to_str().unwrap(),
        "--index",
        index.to_str().unwrap(),
        "--tv-dir",
        tv_dir.to_str().unwrap(),
    ]);
    let _ = mcp.send_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
    );
    let m_exact = mcp.send_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"rgy_retrieve","arguments":{"query":"fn wire_match(","mode":"exact","limit":5}}}"#,
    );
    assert!(m_exact.contains("wire_protocol.rs"), "mcp exact={m_exact}");
    assert!(m_exact.contains("exact"), "mcp exact={m_exact}");

    let m_quoted = mcp.send_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"rgy_retrieve","arguments":{"query":"how does \"reciprocal rank fusion\" work","mode":"hybrid","limit":5}}}"#,
    );
    assert!(
        m_quoted.contains("phrase_exact.md"),
        "mcp quoted={m_quoted}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn tv_exact_and_quoted_hybrid_work_across_multiple_shards() {
    let base = temp_workspace("sharded");
    let corpus = base.join("corpus");
    let index = base.join("index");
    let tv_dir = index.join("tv");
    std::fs::create_dir_all(&index).unwrap();
    populate_sample_corpus(&corpus);

    let sync = Command::new(bin())
        .env("RGY_SHARD_FILES", "2")
        .env("RGY_ANN_INDEX", "binary")
        .args([
            "sync",
            "--root",
            corpus.to_str().unwrap(),
            "--index",
            index.to_str().unwrap(),
            "--tv-dir",
            tv_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run sharded sync with --tv-dir");
    assert!(
        sync.status.success(),
        "sharded sync failed: {}",
        String::from_utf8_lossy(&sync.stderr)
    );

    // Multi-shard TV primary routing
    let (code, out, err) = run_query(&index, &["--hybrid", r"0x[0-9a-fA-F]{8}"]);
    assert_eq!(code, 0, "sharded hybrid regex failed: {err}");
    let hits = parse_result_items(&out);
    assert_eq!(hits.len(), 2, "sharded regex should hit 2 files: {out}");
    assert!(hit_score_signal(&hits[0], "exact") > 0.0);

    // Multi-shard 3-arm quoted-phrase fusion
    let (code, out, err) = run_query(
        &index,
        &["--hybrid", r#"how does "reciprocal rank fusion" work"#],
    );
    assert_eq!(code, 0, "sharded quoted hybrid failed: {err}");
    let hits = parse_result_items(&out);
    assert!(!hits.is_empty());
    assert!(
        hit_path(&hits[0]).ends_with("phrase_exact.md"),
        "expected phrase_exact.md first across shards, got {hits:?}"
    );
    assert!(hit_score_signal(&hits[0], "exact") > 0.0);

    let _ = std::fs::remove_dir_all(&base);
}
