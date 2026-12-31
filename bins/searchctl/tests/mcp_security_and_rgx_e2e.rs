// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end verification of `searchctl --mcp`:
//! - Security 3-Lite controls (elastic RAM, root jail, symlink escape,
//!   sensitive files, secret redaction, `--mcp-lock-config`, bounded frames,
//!   audit log).
//! - Embedded `rgx` engine & adapters (`rgx_grep` regex/literal/symbol/context/
//!   archive ZIP/filter DSL, `rgx_facts`, `rgx_extract`, `rgy_files`,
//!   `rgy_retrieve` multilingual hybrid).
//! - Token-reduction layer (`--mcp-profile compact`, `tool_search`, `tool_call`,
//!   `ArtifactStore` spill + `artifact_query`).
//! - Model training & routing package (`initialize.instructions`, resources,
//!   prompts, and `docs/rgy-mcp-training-examples.jsonl` schema alignment).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use rgx_core::tanukijson::{self, escape_json_string};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_searchctl")
}

struct McpProc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl McpProc {
    fn spawn(args: &[&str]) -> Self {
        let mut child = Command::new(bin())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn searchctl --mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn rpc(&mut self, method: &str, params_json: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        let line = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"{}\",\"params\":{params_json}}}\n",
            escape_json_string(method)
        );
        self.stdin.write_all(line.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
        let mut resp = String::new();
        self.stdout.read_line(&mut resp).unwrap();
        resp
    }

    fn send_raw(&mut self, raw_line: &str) -> String {
        self.stdin.write_all(raw_line.as_bytes()).unwrap();
        if !raw_line.ends_with('\n') {
            self.stdin.write_all(b"\n").unwrap();
        }
        self.stdin.flush().unwrap();
        let mut resp = String::new();
        self.stdout.read_line(&mut resp).unwrap();
        resp
    }

    fn call_tool(&mut self, name: &str, arguments_json: &str) -> (bool, String) {
        let params = format!(
            "{{\"name\":\"{}\",\"arguments\":{arguments_json}}}",
            escape_json_string(name)
        );
        let resp = self.rpc("tools/call", &params);
        let arena =
            tanukijson::parse(&resp).unwrap_or_else(|e| panic!("invalid JSON: {e}\nresp={resp}"));
        let root = arena.root();
        let result = root
            .get(&arena, "result")
            .unwrap_or_else(|| panic!("expected result in {resp}"));
        let is_error = result
            .get(&arena, "isError")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let text = result
            .get(&arena, "content")
            .and_then(|v| v.get_index(&arena, 0))
            .and_then(|v| v.get(&arena, "text"))
            .and_then(|v| v.as_str(&arena))
            .unwrap_or("")
            .to_string();
        (is_error, text)
    }
}

impl Drop for McpProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rgy-mcp-e2e-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Build a valid uncompressed (STORED method 0) single-file ZIP archive in memory.
fn make_stored_zip(member_name: &str, data: &[u8]) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    let name_bytes = member_name.as_bytes();
    let crc = crc32(data);
    let size = data.len() as u32;
    let name_len = name_bytes.len() as u16;

    let mut out = Vec::new();
    // Local file header
    out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // method 0 (stored)
    out.extend_from_slice(&0u16.to_le_bytes()); // mod time
    out.extend_from_slice(&0u16.to_le_bytes()); // mod date
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes()); // comp size
    out.extend_from_slice(&size.to_le_bytes()); // uncomp size
    out.extend_from_slice(&name_len.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(data);

    let cd_offset = out.len() as u32;
    // Central directory header
    out.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version made by
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // method 0
    out.extend_from_slice(&0u16.to_le_bytes()); // mod time
    out.extend_from_slice(&0u16.to_le_bytes()); // mod date
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&name_len.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out.extend_from_slice(&0u16.to_le_bytes()); // disk start
    out.extend_from_slice(&0u16.to_le_bytes()); // int attrs
    out.extend_from_slice(&0u32.to_le_bytes()); // ext attrs
    out.extend_from_slice(&0u32.to_le_bytes()); // rel offset local hdr
    out.extend_from_slice(name_bytes);
    let cd_size = out.len() as u32 - cd_offset;

    // End of central directory
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    out.extend_from_slice(&1u16.to_le_bytes()); // entries on disk
    out.extend_from_slice(&1u16.to_le_bytes()); // total entries
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

#[test]
fn security_3lite_confinement_redaction_lock_frames_and_audit() {
    let base = temp_dir("sec");
    let root = base.join("workspace");
    let outside = base.join("outside.txt");
    let audit = base.join("audit.jsonl");
    std::fs::create_dir_all(root.join(".ssh")).unwrap();
    std::fs::write(&outside, "TOP_SECRET_OUTSIDE_DATA\n").unwrap();
    std::fs::write(root.join(".env"), "DB_PASSWORD=my_prod_password_12345\n").unwrap();
    std::fs::write(root.join(".env.example"), "APP_MODE=example_placeholder\n").unwrap();
    std::fs::write(
        root.join(".ssh/id_rsa"),
        "-----BEGIN RSA PRIVATE KEY-----\n",
    )
    .unwrap();

    let fake_openai = "sk-test1234567890abcdefghij12345678";
    let fake_gh = "ghp_abcdefghijklmnopqrstuvwxyz123456";
    std::fs::write(
        root.join("config.txt"),
        format!("OPENAI_API_KEY={fake_openai}\nGH_PAT={fake_gh}\nsafe_marker=visible_value\n"),
    )
    .unwrap();

    #[cfg(unix)]
    {
        let _ = std::os::unix::fs::symlink(&outside, root.join("escape_link.txt"));
    }

    let mut srv = McpProc::spawn(&[
        "--mcp",
        "--root",
        root.to_str().unwrap(),
        "--mcp-lock-config",
        "--mcp-mem-limit",
        "50%",
        "--mcp-max-frame-bytes",
        "65536",
        "--mcp-audit-log",
        audit.to_str().unwrap(),
    ]);

    // 1. Initialize + routing instructions + resources + prompts
    let init = srv.rpc("initialize", r#"{"protocolVersion":"2025-03-26"}"#);
    assert!(init.contains("\"name\":\"rgy\""), "init={init}");
    assert!(init.contains("\"instructions\":"), "init={init}");
    assert!(init.contains("rgx_grep"), "init={init}");
    assert!(init.contains("rgy_retrieve"), "init={init}");

    let res_list = srv.rpc("resources/list", "{}");
    assert!(res_list.contains("rgy://guide/routing"));
    let res_read = srv.rpc("resources/read", r#"{"uri":"rgy://guide/routing"}"#);
    assert!(res_read.contains("rgx_extract"), "res={res_read}");

    let pr_list = srv.rpc("prompts/list", "{}");
    assert!(pr_list.contains("rgy_search_router"));
    let pr_get = srv.rpc(
        "prompts/get",
        r#"{"name":"rgy_search_router","arguments":{"lang_order":"pt-BR,en"}}"#,
    );
    assert!(pr_get.contains("pt-BR,en"), "prompt={pr_get}");

    // 2. rgy_status reflects Security 3-Lite 50% policy & lockConfig
    let (err, st) = srv.call_tool("rgy_status", "{}");
    assert!(!err, "st={st}");
    assert!(st.contains("\"lockConfig\":true"), "st={st}");
    assert!(st.contains("\"memoryLimit\":\"50%\""), "st={st}");
    assert!(st.contains("\"auditLogEnabled\":true"), "st={st}");

    // 3. Confinement blocks traversal, outside path, and unix symlink escape
    let (err, msg) = srv.call_tool("rgx_facts", r#"{"path":"../outside.txt"}"#);
    assert!(err && msg.contains("security:"), "traversal msg={msg}");
    let outside_arg = format!(
        "{{\"path\":\"{}\"}}",
        escape_json_string(outside.to_str().unwrap())
    );
    let (err, msg) = srv.call_tool("rgx_extract", &outside_arg);
    assert!(err && msg.contains("security:"), "outside msg={msg}");
    #[cfg(unix)]
    {
        let (err, msg) = srv.call_tool("rgx_facts", r#"{"path":"escape_link.txt"}"#);
        assert!(err && msg.contains("security:"), "symlink msg={msg}");
    }

    // 4. Sensitive files blocked (.env, .ssh/id_rsa) while .env.example is allowed
    let (err, msg) = srv.call_tool("rgx_extract", r#"{"path":".env"}"#);
    assert!(err && msg.contains("sensitive file"), "env msg={msg}");
    let (err, msg) = srv.call_tool("rgx_facts", r#"{"path":".ssh/id_rsa"}"#);
    assert!(err && msg.contains("sensitive file"), "ssh msg={msg}");
    let (err, msg) = srv.call_tool("rgx_extract", r#"{"path":".env.example"}"#);
    assert!(
        !err && msg.contains("example_placeholder"),
        "env.example={msg}"
    );

    // 5. Output secret redaction masks secrets in rgx_grep & rgx_extract
    let (err, grep_sec) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"safe_marker|OPENAI_API_KEY|GH_PAT","path":"."}"#,
    );
    assert!(!err, "grep_sec={grep_sec}");
    assert!(grep_sec.contains("visible_value"));
    assert!(
        grep_sec.contains("[REDACTED:secret]"),
        "grep_sec={grep_sec}"
    );
    assert!(!grep_sec.contains(fake_openai), "leaked openai token!");
    assert!(!grep_sec.contains(fake_gh), "leaked gh token!");
    assert!(!grep_sec.contains("my_prod_password_12345"), "leaked .env!");

    // 6. --mcp-lock-config allows get and blocks set
    let (err, pol_get) = srv.call_tool("rgy_policy", r#"{"action":"get"}"#);
    assert!(!err && pol_get.contains("\"lockConfig\":true"));
    let (err, pol_set) = srv.call_tool("rgy_policy", r#"{"action":"set","timeout_ms":1000}"#);
    assert!(
        err && pol_set.contains("--mcp-lock-config"),
        "pol_set={pol_set}"
    );

    // 7. Bounded JSON-RPC frame rejects 70 KiB frame cleanly & keeps connection alive
    let huge = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\",\"pad\":\"{}\"}}",
        "x".repeat(70 * 1024)
    );
    let oversized_resp = srv.send_raw(&huge);
    assert!(
        oversized_resp.contains("-32600"),
        "oversized={oversized_resp}"
    );
    let ping_after = srv.rpc("ping", "{}");
    assert!(
        ping_after.contains("\"result\":{}"),
        "ping_after={ping_after}"
    );

    // 8. Audit log records JSONL events and never leaks raw secret tokens
    let audit_text = std::fs::read_to_string(&audit).expect("audit log written");
    assert!(audit_text.contains("\"tool\":\"rgx_grep\""));
    assert!(audit_text.contains("\"denied\":true"));
    assert!(!audit_text.contains(fake_openai));
    assert!(!audit_text.contains(fake_gh));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn embedded_rgx_adapters_facts_files_compact_spill_and_multilang_retrieve() {
    let base = temp_dir("rgx");
    let root = base.join("proj");
    let index_dir = base.join("idx");
    std::fs::create_dir_all(root.join("src")).unwrap();

    std::fs::write(
        root.join("src/engine.rs"),
        "// line 1 header\npub fn compute_total_score(x: i32) -> i32 {\n    x * 2\n}\n// trailing comment\n",
    )
    .unwrap();
    std::fs::write(
        root.join("notes_ptbr.txt"),
        "Politica de seguranca: redacao automatica de segredos e confinamento de caminho para busca hibrida.\n",
    )
    .unwrap();
    let zip_bytes = make_stored_zip(
        "inner/manifest.txt",
        b"embedded_archive_marker_991\nsecond_zip_line\n",
    );
    std::fs::write(root.join("bundle.zip"), &zip_bytes).unwrap();

    // First pre-build semantic/lexical index cleanly via searchctl sync.
    let sync_out = Command::new(bin())
        .args([
            "sync",
            "--root",
            root.to_str().unwrap(),
            "--index",
            index_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run searchctl sync");
    assert!(
        sync_out.status.success(),
        "sync failed: {}",
        String::from_utf8_lossy(&sync_out.stderr)
    );

    // Compact profile + small max_inline_bytes to test Tool RAG + ArtifactStore spill.
    let mut srv = McpProc::spawn(&[
        "--mcp",
        "--root",
        root.to_str().unwrap(),
        "--index",
        index_dir.to_str().unwrap(),
        "--mcp-profile",
        "compact",
        "--mcp-max-inline-bytes",
        "320",
    ]);

    // 1. Compact profile shows 6 direct tools; tool_search finds rgx_extract; tool_call runs it.
    let list = srv.rpc("tools/list", "{}");
    assert!(list.contains("\"name\":\"rgx_grep\""));
    assert!(list.contains("\"name\":\"tool_search\""));
    assert!(!list.contains("\"name\":\"rgx_extract\""));

    let (err, found_tools) = srv.call_tool(
        "tool_search",
        r#"{"query":"extract archive zip","top_k":4}"#,
    );
    assert!(
        !err && found_tools.contains("rgx_extract"),
        "found={found_tools}"
    );

    let (err, extracted) = srv.call_tool(
        "tool_call",
        r#"{"name":"rgx_extract","arguments":{"path":"bundle.zip","member":"manifest.txt","inline":true}}"#,
    );
    assert!(
        !err && extracted.contains("embedded_archive_marker_991"),
        "extracted={extracted}"
    );

    // 2. rgx_grep regex + symbol + context_lines + embedded ZIP search + filter DSL
    let (err, sym) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"compute_total_score","mode":"symbol","context_lines":1,"inline":true}"#,
    );
    assert!(
        !err && sym.contains("compute_total_score") && sym.contains("line 1 header"),
        "sym={sym}"
    );

    let (err, zip_hit) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"embedded_archive_marker_\\d+","path":"bundle.zip","inline":true}"#,
    );
    assert!(
        !err && zip_hit.contains("embedded_archive_marker_991"),
        "zip_hit={zip_hit}"
    );

    // Legacy compatibility aliases ("search" and "facts")
    let (err, leg_search) = srv.call_tool(
        "search",
        r#"{"pattern":"second_zip_line","path":"bundle.zip","inline":true}"#,
    );
    assert!(
        !err && leg_search.contains("second_zip_line"),
        "leg={leg_search}"
    );

    // 3. rgx_facts + rgx filter DSL
    let (err, facts_zip) = srv.call_tool(
        "rgx_facts",
        r#"{"path":"bundle.zip","filter":"ext:zip","inline":true}"#,
    );
    assert!(
        !err && facts_zip.contains("\"filterMatch\":true")
            && facts_zip.contains("\"format\":\"zip\""),
        "facts={facts_zip}"
    );

    // 4. rgy_files discovery
    let (err, files_res) = srv.call_tool("rgy_files", r#"{"query":".rs","inline":true}"#);
    assert!(!err && files_res.contains("engine.rs"), "files={files_res}");

    // 5. rgy_retrieve multilingual hybrid with lang_order
    let (err, ret_res) = srv.call_tool(
        "rgy_retrieve",
        r#"{"query":"redacao automatica de segredos","mode":"hybrid","lang_order":"pt-BR,en","limit":5,"inline":true}"#,
    );
    assert!(!err && ret_res.contains("notes_ptbr.txt"), "ret={ret_res}");

    // 6. Artifact spill + artifact_query (stats, slice, path, search regex)
    let (err, spilled) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"compute_total_score|embedded_archive_marker|seguranca"}"#,
    );
    assert!(
        !err && spilled.contains("\"spilled\":true") && spilled.contains("art-0001"),
        "spilled={spilled}"
    );

    let (err, stats) = srv.call_tool("artifact_query", r#"{"id":"art-0001","mode":"stats"}"#);
    assert!(!err && stats.contains("\"files\":"), "stats={stats}");

    let (err, slice) = srv.call_tool(
        "artifact_query",
        r#"{"id":"art-0001","mode":"slice","path":"files","offset":0,"limit":2}"#,
    );
    assert!(!err && slice.contains("\"returned\":2"), "slice={slice}");

    let (err, pval) = srv.call_tool(
        "artifact_query",
        r#"{"id":"art-0001","mode":"path","path":"tool"}"#,
    );
    assert!(!err && pval.contains("rgx_grep"), "pval={pval}");

    let (err, asearch) = srv.call_tool(
        "artifact_query",
        r#"{"id":"art-0001","mode":"search","path":"files","query":"bundle\\.zip","regex":true}"#,
    );
    assert!(!err && asearch.contains("bundle.zip"), "asearch={asearch}");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn training_examples_jsonl_matches_live_mcp_tool_catalog() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let jsonl_path = manifest_dir.join("../../docs/rgy-mcp-training-examples.jsonl");
    let raw = std::fs::read_to_string(&jsonl_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", jsonl_path.display()));

    let base = temp_dir("train");
    let mut srv = McpProc::spawn(&["--mcp", "--root", base.to_str().unwrap()]);
    let tools_resp = srv.rpc("tools/list", "{}");

    let mut count = 0usize;
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        count += 1;
        let arena = tanukijson::parse(trimmed)
            .unwrap_or_else(|e| panic!("invalid JSON at line {}: {e}", idx + 1));
        let root = arena.root();
        let tool = root
            .get(&arena, "chosen")
            .and_then(|c| c.get(&arena, "tool"))
            .and_then(|v| v.as_str(&arena))
            .unwrap_or_else(|| panic!("missing chosen.tool at line {}", idx + 1));
        assert!(
            tools_resp.contains(&format!("\"name\":\"{tool}\"")),
            "training example line {} references unknown tool '{tool}'",
            idx + 1
        );
    }
    assert!(
        count >= 20,
        "expected >= 20 curated training examples, found {count}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn memory_limit_modes_and_no_adapters_kill_switch_hold() {
    let base = temp_dir("mem-kill");
    let root = base.join("ws");
    std::fs::create_dir_all(&root).unwrap();
    let zip_bytes = make_stored_zip("inner/data.txt", b"zip_kill_switch_probe\n");
    std::fs::write(root.join("data.zip"), &zip_bytes).unwrap();

    for (spec, expected_spec, expect_positive_mb) in [
        ("auto", "\"auto\"", true),
        ("512M", "\"512m\"", true),
        ("unlimited", "\"unlimited\"", false),
    ] {
        let mut srv = McpProc::spawn(&[
            "--mcp",
            "--root",
            root.to_str().unwrap(),
            "--mcp-mem-limit",
            spec,
        ]);
        let (err, st) = srv.call_tool("rgy_status", "{}");
        assert!(!err, "status={st}");
        assert!(
            st.contains(&format!("\"memoryLimit\":{expected_spec}")),
            "spec={spec}, st={st}"
        );
        if expect_positive_mb {
            assert!(
                !st.contains("\"resolvedMemoryLimitMB\":0"),
                "spec={spec}, st={st}"
            );
        } else {
            assert!(
                st.contains("\"resolvedMemoryLimitMB\":0"),
                "spec={spec}, st={st}"
            );
        }
    }

    // --mcp-no-adapters prevents archive extraction even when path is bundle.zip
    let mut srv_no = McpProc::spawn(&[
        "--mcp",
        "--root",
        root.to_str().unwrap(),
        "--mcp-no-adapters",
    ]);
    let (err, st) = srv_no.call_tool("rgy_status", "{}");
    assert!(!err && st.contains("\"adaptersEnabled\":false"), "st={st}");
    let (err, ext_msg) = srv_no.call_tool("rgx_extract", r#"{"path":"data.zip"}"#);
    assert!(
        err && ext_msg.contains("binary file cannot be extracted"),
        "expected binary refusal when adapters disabled, got: {ext_msg}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn mcp_rgx_tv_lifecycle_and_security() {
    let base = temp_dir("tv-lifecycle");
    let root = base.join("ws");
    let store_sub = root.join(".tv-store");
    let outside_store = base.join("outside-store");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(&outside_store).unwrap();
    std::fs::write(
        root.join("src/notes.txt"),
        "tv_unique_needle line\nOPENAI_API_KEY=sk-test1234567890abcdefghij123456\n",
    )
    .unwrap();
    std::fs::write(root.join(".env"), "SECRET_ENV_VALUE=tv_unique_needle\n").unwrap();
    std::fs::write(root.join("cert.pem"), "PRIVATE KEY tv_unique_needle\n").unwrap();

    let mut srv = McpProc::spawn(&["--mcp", "--root", root.to_str().unwrap()]);
    srv.rpc("initialize", r#"{"protocolVersion":"2025-03-26"}"#);

    // 1. Root confinement rejects building outside allowed roots
    let (err, esc) = srv.call_tool(
        "rgx_tv",
        &format!(
            r#"{{"action":"build","store":"{}"}}"#,
            escape_json_string(&outside_store.to_string_lossy())
        ),
    );
    assert!(err && esc.contains("escapes confined root"), "esc={esc}");

    // 2. Build inside confined root (even with hidden=true, .env and *.pem must be excluded)
    let (err, built) = srv.call_tool(
        "rgx_tv",
        r#"{"action":"build","store":".tv-store","hidden":true}"#,
    );
    assert!(
        !err && built.contains("\"action\":\"build\""),
        "built={built}"
    );
    assert!(store_sub.join("manifest.tvm").exists());

    // 3. Inspect CRC32 integrity
    let (err, insp) = srv.call_tool("rgx_tv", r#"{"action":"inspect","store":".tv-store"}"#);
    assert!(
        !err && insp.contains("\"verified\":true") && insp.contains("\"action\":\"inspect\""),
        "insp={insp}"
    );

    // 4. Search excludes .env/cert.pem and redacts inline secrets
    let (err, found_secret) = srv.call_tool(
        "rgx_tv",
        r#"{"action":"search","store":".tv-store","pattern":"OPENAI_API_KEY"}"#,
    );
    assert!(!err, "search secret err: {found_secret}");
    assert!(
        found_secret.contains("[REDACTED:secret]")
            && !found_secret.contains("sk-test1234567890abcdefghij123456"),
        "expected secret redaction, got: {found_secret}"
    );

    let (err, found_needle) = srv.call_tool(
        "rgx_tv",
        r#"{"action":"search","store":".tv-store","pattern":"tv_unique_needle"}"#,
    );
    assert!(!err, "search needle err: {found_needle}");
    assert!(found_needle.contains("notes.txt"), "got={found_needle}");
    assert!(
        !found_needle.contains(".env") && !found_needle.contains("cert.pem"),
        "sensitive files must not be surfaced: {found_needle}"
    );

    // 5. Incremental update picks up newly added file
    std::fs::write(root.join("src/added.rs"), "pub fn tv_added_marker() {}\n").unwrap();
    let (err, upd) = srv.call_tool(
        "rgx_tv",
        r#"{"action":"update","store":".tv-store","hidden":true}"#,
    );
    assert!(
        !err && upd.contains("\"action\":\"update\"") && upd.contains("\"filesAdded\":1"),
        "upd={upd}"
    );
    let (err, after) = srv.call_tool(
        "rgx_tv",
        r#"{"action":"search","store":".tv-store","pattern":"tv_added_marker","read_mode":"mmap"}"#,
    );
    assert!(
        !err && after.contains("added.rs") && after.contains("\"readMode\":\"mmap\""),
        "after={after}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn mcp_rgx_grep_with_tv_store_and_default_tv_dir() {
    let base = temp_dir("tv-grep");
    let root = base.join("ws");
    let store = root.join("tv-packs");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(
        root.join("top.txt"),
        "top_marker token=ghp_abcdefghijklmnopqrstuvwxyz123456\n",
    )
    .unwrap();
    std::fs::write(root.join("sub/nested.rs"), "fn nested_marker() {}\n").unwrap();

    // Start MCP server with --tv-dir pointing at the confined store path (does not exist yet).
    let mut srv = McpProc::spawn(&[
        "--mcp",
        "--root",
        root.to_str().unwrap(),
        "--tv-dir",
        "tv-packs",
    ]);

    let (err, st) = srv.call_tool("rgy_status", "{}");
    assert!(!err && st.contains("\"tvStore\":"), "st={st}");

    // Build via rgx_tv omitting `store` (uses --tv-dir default).
    let (err, built) = srv.call_tool("rgx_tv", r#"{"action":"build"}"#);
    assert!(
        !err && built.contains("\"action\":\"build\""),
        "built={built}"
    );
    assert!(store.join("manifest.tvm").exists());

    // rgx_grep automatically uses --tv-dir for directory queries, filters by path/ext, and redacts.
    let (err, grep_scoped) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"_marker","path":"sub","ext":"rs"}"#,
    );
    assert!(
        !err && grep_scoped.contains("\"backend\":\"tv\"")
            && grep_scoped.contains("nested.rs")
            && !grep_scoped.contains("top.txt"),
        "grep_scoped={grep_scoped}"
    );

    // Explicit tv_store + files_only + redaction check
    let (err, grep_top) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"top_marker","tv_store":"tv-packs"}"#,
    );
    assert!(
        !err && grep_top.contains("\"backend\":\"tv\"")
            && grep_top.contains("[REDACTED:secret]")
            && !grep_top.contains("ghp_abcdefghijklmnopqrstuvwxyz123456"),
        "grep_top={grep_top}"
    );

    let (err, files_only) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"_marker","tv_store":"tv-packs","files_only":true}"#,
    );
    assert!(
        !err && files_only.contains("\"matches\":1") && files_only.contains("nested.rs"),
        "files_only={files_only}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn cli_searchctl_tv_subcommand_and_tv_dir_flag() {
    let base = temp_dir("cli-tv");
    let root = base.join("corpus");
    let store = base.join("store");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("alpha.txt"), "hello cli_tv_needle\nsecond line\n").unwrap();

    let out = Command::new(bin())
        .args([
            "tv",
            "build",
            root.to_str().unwrap(),
            "--store",
            store.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run tv build");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let build_stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        build_stdout.contains("\"op\":\"tv-build\""),
        "out={build_stdout}"
    );

    let out = Command::new(bin())
        .args([
            "tv",
            "inspect",
            "--store",
            store.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run tv inspect");
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"op\":\"tv-inspect\""));

    let out = Command::new(bin())
        .args([
            "tv",
            "search",
            "cli_tv_needle",
            "--store",
            store.to_str().unwrap(),
            "--mmap",
        ])
        .output()
        .expect("run tv search");
    assert!(out.status.success());
    let s_out = String::from_utf8_lossy(&out.stdout);
    assert!(
        s_out.contains("alpha.txt:1:hello cli_tv_needle"),
        "s_out={s_out}"
    );

    std::fs::write(root.join("beta.txt"), "added cli_tv_update\n").unwrap();
    let out = Command::new(bin())
        .args([
            "tv",
            "update",
            root.to_str().unwrap(),
            "--store",
            store.to_str().unwrap(),
            "--compact",
            "--json",
        ])
        .output()
        .expect("run tv update");
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"filesAdded\":1"));

    let out = Command::new(bin())
        .args(["--tv-dir", store.to_str().unwrap(), "grep:cli_tv_update"])
        .output()
        .expect("run --tv-dir grep");
    assert!(out.status.success());
    let g_out = String::from_utf8_lossy(&out.stdout);
    assert!(
        g_out.contains("beta.txt:1:added cli_tv_update"),
        "g_out={g_out}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn mcp_rgx_020_workflows_multi_search_outline_inspect_formats_and_token_ranking() {
    let base = temp_dir("rgx020-mcp");
    let root = base.join("ws");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "pub struct AuthEngine {\n    pub token: String,\n}\n\npub fn compute_score(x: i32) -> i32 {\n    // TODO verify retry backoff\n    x * 2\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("README.md"),
        "# Architecture Overview\n\n## Retry Policy\nFIXME ensure backoff bounds retryPolicy and ghp_abcdefghijklmnopqrstuvwxyz123456\n",
    )
    .unwrap();
    let zip_bytes = make_stored_zip("inner/cfg.txt", b"retryPolicy inside zip\n");
    std::fs::write(root.join("config.zip"), &zip_bytes).unwrap();
    std::fs::write(root.join(".env"), "API_TOKEN=TODO_SECRET\n").unwrap();

    let mut srv = McpProc::spawn(&[
        "--mcp",
        "--root",
        root.to_str().unwrap(),
        "--mcp-max-inline-bytes",
        "280",
    ]);
    let init = srv.rpc("initialize", r#"{"protocolVersion":"2025-03-26"}"#);
    assert!(init.contains("rgx_multi_search"), "init={init}");
    assert!(init.contains("rgx_outline"), "init={init}");

    // 1. rgx_multi_search finds multiple patterns in one pass, skips .env, redacts inline secrets, respects max_tokens.
    let (err, ms) = srv.call_tool(
        "rgx_multi_search",
        r#"{"patterns":["TODO","FIXME","retryPolicy"],"max_tokens":500,"inline":true}"#,
    );
    assert!(!err, "multi_search err={ms}");
    assert!(ms.contains("\"tool\":\"rgx_multi_search\""), "ms={ms}");
    assert!(
        ms.contains("compute_score") || ms.contains("lib.rs"),
        "ms={ms}"
    );
    assert!(ms.contains("README.md"), "ms={ms}");
    assert!(ms.contains("config.zip!inner/cfg.txt"), "ms={ms}");
    assert!(ms.contains("[REDACTED:secret]"), "ms={ms}");
    assert!(
        !ms.contains("ghp_abcdefghijklmnopqrstuvwxyz123456"),
        "ms={ms}"
    );
    assert!(
        !ms.contains(".env") && !ms.contains("TODO_SECRET"),
        "ms={ms}"
    );

    // 2. rgx_grep with rank=true and max_tokens returns scored hits + section tags.
    let (err, ranked) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"retryPolicy|FIXME|AuthEngine","rank":true,"max_tokens":400,"inline":true}"#,
    );
    assert!(!err, "ranked err={ranked}");
    assert!(ranked.contains("\"ranked\":true"), "ranked={ranked}");
    assert!(ranked.contains("\"score\":"), "ranked={ranked}");
    assert!(ranked.contains("\"estimatedTokens\":"), "ranked={ranked}");

    // 3. rgx_outline (json + text) and .env security block
    let (err, outline_json) = srv.call_tool("rgx_outline", r#"{"path":"README.md","inline":true}"#);
    assert!(!err, "outline json err={outline_json}");
    assert!(
        outline_json.contains("\"tool\":\"rgx_outline\""),
        "out={outline_json}"
    );
    assert!(
        outline_json.contains("Architecture Overview"),
        "out={outline_json}"
    );
    assert!(outline_json.contains("Retry Policy"), "out={outline_json}");

    let (err, outline_txt) = srv.call_tool(
        "rgx_outline",
        r#"{"path":"src/lib.rs","format":"text","inline":true}"#,
    );
    assert!(!err, "outline text err={outline_txt}");
    assert!(outline_txt.contains("AuthEngine"), "out={outline_txt}");
    assert!(outline_txt.contains("compute_score"), "out={outline_txt}");

    let (err, blocked_env) = srv.call_tool("rgx_outline", r#"{"path":".env"}"#);
    assert!(
        err && blocked_env.contains("security:"),
        "blocked={blocked_env}"
    );

    // 4. rgx_inspect (preview + facts, and outline=true mode)
    let (err, inspected) = srv.call_tool("rgx_inspect", r#"{"path":"config.zip","inline":true}"#);
    assert!(!err, "inspect err={inspected}");
    assert!(
        inspected.contains("\"tool\":\"rgx_inspect\""),
        "insp={inspected}"
    );
    assert!(inspected.contains("\"zip\""), "insp={inspected}");

    let (err, insp_outline) = srv.call_tool(
        "rgx_inspect",
        r#"{"path":"README.md","outline":true,"inline":true}"#,
    );
    assert!(
        !err && insp_outline.contains("Architecture Overview"),
        "insp_outline={insp_outline}"
    );

    // 5. rgx_formats lists rgx 0.2.0 formats
    let (err, fmt_onnx) = srv.call_tool("rgx_formats", r#"{"query":"onnx","inline":true}"#);
    assert!(!err && fmt_onnx.contains("onnx"), "fmt_onnx={fmt_onnx}");
    let (err, fmt_all) = srv.call_tool("rgx_formats", r#"{"inline":true}"#);
    assert!(
        !err && fmt_all.contains("cbor")
            && fmt_all.contains("usdc")
            && fmt_all.contains("pcap")
            && fmt_all.contains("evtx"),
        "fmt_all={fmt_all}"
    );

    // 6. Trigger artifact spill + test artifact_query mode='list' (no id) + case_insensitive regex search
    let (err, spilled) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"retryPolicy|AuthEngine|Architecture"}"#,
    );
    assert!(!err && spilled.contains("art-0001"), "spilled={spilled}");

    let (err, art_list) = srv.call_tool("artifact_query", r#"{"mode":"list"}"#);
    assert!(
        !err && art_list.contains("\"mode\":\"list\"") && art_list.contains("art-0001"),
        "art_list={art_list}"
    );

    let (err, art_ci) = srv.call_tool(
        "artifact_query",
        r#"{"id":"art-0001","mode":"search","query":"RETRYPOLICY","regex":true,"case_insensitive":true}"#,
    );
    assert!(!err && !art_ci.contains("\"matches\":0"), "art_ci={art_ci}");

    // 7. New prompts triage-file and build-filter
    let plist = srv.rpc("prompts/list", "{}");
    assert!(
        plist.contains("triage-file") && plist.contains("build-filter"),
        "plist={plist}"
    );
    let pget = srv.rpc(
        "prompts/get",
        r#"{"name":"triage-file","arguments":{"path":"config.zip"}}"#,
    );
    assert!(
        pget.contains("rgx_inspect") && pget.contains("rgx_outline"),
        "pget={pget}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn mcp_rgx_tv_pre_extract_and_cli_rgx_020_commands() {
    let base = temp_dir("tv-preext-cli");
    let root = base.join("ws");
    let store_mcp = root.join(".tv-pre-mcp");
    let store_cli = root.join(".tv-pre-cli");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("doc.md"), "# Heading One\ncli_outline_body\n").unwrap();
    let zip_bytes = make_stored_zip("inner/payload.txt", b"pre_extracted_zip_token_777\n");
    std::fs::write(root.join("bundle.zip"), &zip_bytes).unwrap();

    // 1. MCP rgx_tv build with pre_extract=true decodes ZIP members into TV packs
    let mut srv = McpProc::spawn(&["--mcp", "--root", root.to_str().unwrap()]);
    let (err, built) = srv.call_tool(
        "rgx_tv",
        r#"{"action":"build","store":".tv-pre-mcp","pre_extract":true}"#,
    );
    assert!(
        !err && built.contains("\"preExtract\":true"),
        "built={built}"
    );
    assert!(store_mcp.join("manifest.tvm").exists());

    let (err, found) = srv.call_tool(
        "rgx_tv",
        r#"{"action":"search","store":".tv-pre-mcp","pattern":"pre_extracted_zip_token_777"}"#,
    );
    assert!(
        !err && found.contains("pre_extracted_zip_token_777") && found.contains("payload.txt"),
        "tv pre_extract search={found}"
    );
    drop(srv);

    // 2. CLI `searchctl tv build --pre-extract` + `tv search`
    let out = Command::new(bin())
        .args([
            "tv",
            "build",
            root.to_str().unwrap(),
            "--store",
            store_cli.to_str().unwrap(),
            "--pre-extract",
            "--json",
        ])
        .output()
        .expect("tv build --pre-extract");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"preExtract\":true"));

    let out = Command::new(bin())
        .args([
            "tv",
            "search",
            "pre_extracted_zip_token_777",
            "--store",
            store_cli.to_str().unwrap(),
        ])
        .output()
        .expect("tv search pre-extracted");
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("pre_extracted_zip_token_777"));

    // 3. CLI formats, inspect, outline, extract, doctor, mcp-config, and typo hint
    let fmt = Command::new(bin())
        .args(["formats", "cbor", "--json"])
        .output()
        .expect("formats");
    assert!(fmt.status.success());
    assert!(String::from_utf8_lossy(&fmt.stdout).contains("cbor"));

    let insp = Command::new(bin())
        .args([
            "inspect",
            root.join("bundle.zip").to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("inspect");
    assert!(insp.status.success());
    assert!(String::from_utf8_lossy(&insp.stdout).contains("\"zip\""));

    let outl = Command::new(bin())
        .args(["outline", root.join("doc.md").to_str().unwrap(), "--json"])
        .output()
        .expect("outline");
    assert!(outl.status.success());
    assert!(String::from_utf8_lossy(&outl.stdout).contains("Heading One"));

    let ext = Command::new(bin())
        .args([
            "extract",
            root.join("bundle.zip").to_str().unwrap(),
            "--member",
            "payload",
            "--json",
        ])
        .output()
        .expect("extract");
    assert!(ext.status.success());
    assert!(String::from_utf8_lossy(&ext.stdout).contains("pre_extracted_zip_token_777"));

    let doc = Command::new(bin())
        .args(["doctor", "--json"])
        .output()
        .expect("doctor");
    assert!(doc.status.success());
    assert!(String::from_utf8_lossy(&doc.stdout).contains("\"cpu_tier\":"));

    let mc_claude = Command::new(bin())
        .args(["mcp-config", "claude", "--root", root.to_str().unwrap()])
        .output()
        .expect("mcp-config claude");
    assert!(mc_claude.status.success());
    assert!(String::from_utf8_lossy(&mc_claude.stdout).contains("\"mcpServers\""));

    let mc_codex = Command::new(bin())
        .args(["--mcp-config", "codex"])
        .output()
        .expect("--mcp-config codex");
    assert!(mc_codex.status.success());
    assert!(String::from_utf8_lossy(&mc_codex.stdout).contains("[mcp_servers.rgy]"));

    let mc_vsc = Command::new(bin())
        .args(["mcp-config", "vscode"])
        .output()
        .expect("mcp-config vscode");
    assert!(mc_vsc.status.success());
    assert!(String::from_utf8_lossy(&mc_vsc.stdout).contains("\"servers\""));

    let typo = Command::new(bin())
        .args(["--hybird", "q"])
        .output()
        .expect("typo suggestion");
    assert_eq!(typo.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&typo.stderr).contains("--hybrid"),
        "stderr={}",
        String::from_utf8_lossy(&typo.stderr)
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn mcp_e2e_lookaround_rgy_files_multi_root_and_artifact_wildcard() {
    let base = temp_dir("mcp-fix-e2e");
    let root1 = base.join("ws1");
    let root2 = base.join("ws2");
    std::fs::create_dir_all(root1.join("docs")).unwrap();
    std::fs::create_dir_all(root2.join("tools")).unwrap();
    std::fs::write(
        root1.join("docs/notes.md"),
        "Haiku/Renku stays valid\nPlain Haiku needs rewrite\n",
    )
    .unwrap();
    for i in 0..35 {
        std::fs::write(
            root1.join(format!("docs/item_{i:02}.md")),
            format!("item_{i:02} bulk_spill_token\n"),
        )
        .unwrap();
    }
    std::fs::write(root2.join("tools/AutoGUI.ahk"), "; gui helper\n").unwrap();

    let mut srv = McpProc::spawn(&[
        "--mcp",
        "--root",
        root1.to_str().unwrap(),
        "--mcp-allow-root",
        root2.to_str().unwrap(),
        "--mcp-max-inline-bytes",
        "512",
    ]);
    let _ = srv.rpc("initialize", r#"{"protocolVersion":"2025-03-26"}"#);

    let (err, la) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"\\bHaiku\\b(?!/)","type":"md","inline":true}"#,
    );
    assert!(!err && la.contains("\"totalMatches\":1"), "la={la}");
    assert!(la.contains("Plain Haiku needs rewrite"), "la={la}");

    let (err, rf) = srv.call_tool(
        "rgy_files",
        &format!(
            r#"{{"root":"{}","glob":"*AutoGUI*"}}"#,
            escape_json_string(root2.to_str().unwrap())
        ),
    );
    assert!(
        !err && rf.contains("AutoGUI.ahk") && rf.contains("\"total\":1"),
        "rf={rf}"
    );

    let (err, sp) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"bulk_spill_token","files_only":true}"#,
    );
    assert!(
        !err && sp.contains("\"spilled\":true") && sp.contains("art-0001"),
        "sp={sp}"
    );

    let (err, wild) = srv.call_tool(
        "artifact_query",
        r#"{"id":"art-0001","mode":"slice","path":"files[*].path","sliceStart":1,"sliceEnd":4}"#,
    );
    assert!(
        !err && wild.contains("\"returned\":3") && wild.contains("item_01.md"),
        "wild={wild}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

fn write_lines(path: &Path, line: &str, count: usize) {
    std::fs::write(path, format!("{line}\n").repeat(count)).unwrap();
}

#[test]
fn mcp_count_only_reports_every_match() {
    let base = temp_dir("exact-counts");
    let root = base.join("corpus");
    let tv_dir = base.join("tv_store");
    std::fs::create_dir_all(&root).unwrap();
    write_lines(&root.join("a.txt"), "needle", 40);
    write_lines(&root.join("b.txt"), "needle", 40);
    write_lines(&root.join("c.ndjson"), r#"{"k":"needle"}"#, 40);

    let cli = Command::new(bin())
        .args(["--root", root.to_str().unwrap(), "--count", "grep:needle"])
        .env("RGY_INDEX_DIR", base.join(".idx"))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&cli.stdout).trim(), "120");

    let mut srv = McpProc::spawn(&[
        "--root",
        root.to_str().unwrap(),
        "--mcp-allow-root",
        base.to_str().unwrap(),
        "--mcp",
    ]);
    let _ = srv.rpc("initialize", r#"{"protocolVersion":"2025-03-26"}"#);

    let (tv_build_err, tv_build_out) = srv.call_tool(
        "rgx_tv",
        &format!(
            r#"{{"action":"build","root":"{}","store":"{}"}}"#,
            escape_json_string(root.to_str().unwrap()),
            escape_json_string(tv_dir.to_str().unwrap()),
        ),
    );
    assert!(!tv_build_err, "tv build: {tv_build_out}");

    let tv_store_escaped = escape_json_string(tv_dir.to_str().unwrap());
    let tv_grep_args = format!(r#""pattern":"needle","tv_store":"{tv_store_escaped}""#);
    let tv_tool_args =
        format!(r#""action":"search","pattern":"needle","store":"{tv_store_escaped}""#);

    for (tool, args) in [
        ("rgx_grep", r#""pattern":"needle","mode":"literal""#),
        ("rgx_grep", r#""pattern":"ne+dle""#),
        ("rgx_grep", r#""pattern":"needle","multiline":true"#),
        ("rgx_grep", r#""pattern":"needle","mode":"fuzzy""#),
        ("rgx_grep", tv_grep_args.as_str()),
        ("rgx_tv", tv_tool_args.as_str()),
        (
            "rgx_multi_search",
            r#""patterns":["needle"],"mode":"literal""#,
        ),
        ("rgx_multi_search", r#""patterns":["needle","absent"]"#),
        (
            "rgx_multi_search",
            r#""patterns":["needle","absent"],"multiline":true"#,
        ),
        (
            "rgx_multi_search",
            r#""patterns":["needle","absent"],"mode":"fuzzy""#,
        ),
    ] {
        let (err, out) = srv.call_tool(tool, &format!("{{{args},\"count_only\":true}}"));
        assert!(!err, "{tool} {args}: {out}");
        assert!(out.contains("\"totalMatches\":120"), "{tool} {args}: {out}");
        assert_eq!(
            out.matches("\"count\":40").count(),
            3,
            "{tool} {args}: {out}"
        );
        assert!(out.contains("\"truncated\":false"), "{tool} {args}: {out}");
    }

    let (err, out) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"needle","ext":"ndjson","json_paths":["k"],"count_only":true}"#,
    );
    assert!(!err && out.contains("\"count\":40"), "json_paths: {out}");

    for (tool, args) in [
        ("rgx_grep", r#""pattern":"needle""#),
        ("rgx_grep", tv_grep_args.as_str()),
        ("rgx_tv", tv_tool_args.as_str()),
        ("rgx_multi_search", r#""patterns":["needle"]"#),
    ] {
        let (err, out) = srv.call_tool(
            tool,
            &format!("{{{args},\"count_only\":true,\"max_matches\":2}}"),
        );
        assert!(!err, "{tool}: {out}");
        assert!(out.contains("\"totalMatches\":120"), "{tool}: {out}");
        assert_eq!(out.matches("\"count\":40").count(), 2, "{tool}: {out}");
        assert!(out.contains("\"truncated\":true"), "{tool}: {out}");
        assert!(out.contains("\"filesMatched\":3"), "{tool}: {out}");

        let (err, out) = srv.call_tool(
            tool,
            &format!("{{{args},\"count_only\":true,\"files_only\":true}}"),
        );
        assert!(!err, "{tool}: {out}");
        assert!(out.contains("\"matches\":10"), "{tool}: {out}");
        assert!(!out.contains("\"totalMatches\":0"), "{tool}: {out}");
    }

    drop(srv);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn mcp_listing_cut_by_max_per_file_is_marked_truncated() {
    let base = temp_dir("per-file-cut");
    write_lines(&base.join("over.txt"), "over", 11);
    write_lines(&base.join("exact.txt"), "exact", 10);
    write_lines(&base.join("over.ndjson"), r#"{"k":"jsonover"}"#, 11);
    write_lines(&base.join("exact.ndjson"), r#"{"k":"jsonexact"}"#, 10);

    let mut srv = McpProc::spawn(&["--root", base.to_str().unwrap(), "--mcp"]);
    let _ = srv.rpc("initialize", r#"{"protocolVersion":"2025-03-26"}"#);

    for (word, cut) in [
        (r"\\bover", true),
        (r"\\bexact", false),
        ("jsonover", true),
        ("jsonexact", false),
    ] {
        for (tool, args) in [
            ("rgx_grep", format!(r#""pattern":"{word}""#)),
            ("rgx_grep", format!(r#""pattern":"{word}","rank":true"#)),
            (
                "rgx_grep",
                format!(r#""pattern":"{word}","files_only":true"#),
            ),
            (
                "rgx_grep",
                format!(r#""pattern":"{word}","multiline":true"#),
            ),
            ("rgx_multi_search", format!(r#""patterns":["{word}"]"#)),
            (
                "rgx_multi_search",
                format!(r#""patterns":["{word}","absent"]"#),
            ),
            (
                "rgx_multi_search",
                format!(r#""patterns":["{word}"],"multiline":true"#),
            ),
        ] {
            let (err, out) = srv.call_tool(tool, &format!("{{{args}}}"));
            assert!(!err, "{tool} {args}: {out}");
            assert!(out.contains("\"totalMatches\":10"), "{tool} {args}: {out}");
            assert!(
                out.contains(&format!("\"truncated\":{cut}")),
                "{tool} {args}: {out}"
            );
        }
    }

    drop(srv);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn mcp_fuzzy_matches_exact_lines_without_newline_bleed_and_preserves_utf8_boundaries() {
    let base = temp_dir("fuzzy-lines-utf8");
    std::fs::write(base.join("f.txt"), "foo\nneedle\nbar\n\nneedle\nbaz\n").unwrap();
    // Build a line whose 500th byte lands inside a 3-byte UTF-8 character ('─' = E2 94 80).
    let long_utf8 = format!("needle {}{}\n", "a".repeat(492), "─".repeat(10));
    std::fs::write(base.join("utf8.txt"), &long_utf8).unwrap();

    let mut srv = McpProc::spawn(&["--root", base.to_str().unwrap(), "--mcp"]);
    let _ = srv.rpc("initialize", r#"{"protocolVersion":"2025-03-26"}"#);

    let (err, out) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"needle","path":"f.txt","mode":"fuzzy","context_lines":1}"#,
    );
    assert!(!err, "fuzzy f.txt: {out}");
    assert!(out.contains("\"totalMatches\":2"), "fuzzy f.txt: {out}");
    assert!(
        out.contains(r#""line":2,"text":"needle","before":["foo"],"after":["bar"]"#),
        "fuzzy line 2: {out}"
    );
    assert!(
        out.contains(r#""line":5,"text":"needle","before":[""],"after":["baz"]"#),
        "fuzzy line 5: {out}"
    );
    assert!(
        !out.contains(r#""line":1,"text":"foo""#),
        "must not bleed onto preceding line 1: {out}"
    );
    assert!(
        !out.contains(r#""line":3,"text":"bar""#),
        "must not bleed onto preceding line 3: {out}"
    );

    // A 1-char fuzzy pattern with max_edits=1 must not match empty blank line 4.
    let (err, short_out) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"z","path":"f.txt","mode":"fuzzy","max_edits":1}"#,
    );
    assert!(!err, "short fuzzy: {short_out}");
    assert!(
        !short_out.contains(r#""line":4"#),
        "empty line must not match via pure deletion: {short_out}"
    );

    // Multi-search in fuzzy mode must likewise attribute lines 2 and 5 cleanly.
    let (err, multi_out) = srv.call_tool(
        "rgx_multi_search",
        r#"{"patterns":["needle"],"path":"f.txt","mode":"fuzzy"}"#,
    );
    assert!(!err, "multi fuzzy: {multi_out}");
    assert!(
        multi_out.contains("\"totalMatches\":2")
            && multi_out.contains("\"line\":2")
            && multi_out.contains("\"line\":5"),
        "multi fuzzy: {multi_out}"
    );

    // UTF-8 boundary check across literal and fuzzy 500-byte line truncation: no U+FFFD.
    for mode in ["literal", "fuzzy"] {
        let (err, u_out) = srv.call_tool(
            "rgx_grep",
            &format!(r#"{{"pattern":"needle","path":"utf8.txt","mode":"{mode}"}}"#),
        );
        assert!(!err, "utf8 {mode}: {u_out}");
        assert!(
            !u_out.contains('\u{FFFD}'),
            "truncated snippet split multi-byte UTF-8 ({mode}): {u_out}"
        );
    }

    drop(srv);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn mcp_e2e_exclude_pruning_and_notifications_cancelled_nonblocking_ping() {
    let base = temp_dir("cancel_excl");
    std::fs::create_dir_all(base.join("src")).unwrap();
    std::fs::create_dir_all(base.join("data/oeis/seq")).unwrap();
    std::fs::write(base.join("src/app.rs"), "pub fn target_needle() {}\n").unwrap();
    for i in 0..30 {
        std::fs::write(
            base.join(format!("data/oeis/seq/A{i:06}.txt")),
            "target_needle shard\n",
        )
        .unwrap();
    }

    let mut srv = McpProc::spawn(&["--mcp", "--root", base.to_str().unwrap()]);
    let _ = srv.rpc("initialize", r#"{"protocolVersion":"2025-03-26"}"#);

    // 1. exclude prunes data/oeis/** across rgx_grep, rgx_multi_search, and rgy_files
    let (err, grep_out) = srv.call_tool(
        "rgx_grep",
        r#"{"pattern":"target_needle","exclude":["data/oeis/**"],"inline":true}"#,
    );
    assert!(!err, "grep_out={grep_out}");
    assert!(grep_out.contains("app.rs"), "grep_out={grep_out}");
    assert!(!grep_out.contains("A000000.txt"), "grep_out={grep_out}");

    let (err, multi_out) = srv.call_tool(
        "rgx_multi_search",
        r#"{"patterns":["target_needle"],"exclude":["data/oeis/**"],"inline":true}"#,
    );
    assert!(!err, "multi_out={multi_out}");
    assert!(multi_out.contains("app.rs"), "multi_out={multi_out}");
    assert!(!multi_out.contains("A000000.txt"), "multi_out={multi_out}");

    let (err, files_out) =
        srv.call_tool("rgy_files", r#"{"exclude":["data/oeis/**"],"inline":true}"#);
    assert!(!err, "files_out={files_out}");
    assert!(files_out.contains("app.rs"), "files_out={files_out}");
    assert!(!files_out.contains("A000000.txt"), "files_out={files_out}");

    // 2. notifications/cancelled is accepted without error and concurrent ping responds immediately
    srv.stdin
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":9999}}\n",
        )
        .unwrap();
    srv.stdin.flush().unwrap();
    let ping = srv.rpc("ping", "{}");
    assert!(ping.contains("\"result\":{}"), "ping={ping}");

    // 3. Pipelined concurrent requests all receive responses
    srv.stdin
        .write_all(
            concat!(
                "{\"jsonrpc\":\"2.0\",\"id\":701,\"method\":\"tools/call\",\"params\":{\"name\":\"rgx_grep\",\"arguments\":{\"pattern\":\"target_needle\",\"exclude\":[\"data/oeis/**\"],\"inline\":true}}}\n",
                "{\"jsonrpc\":\"2.0\",\"id\":702,\"method\":\"ping\",\"params\":{}}\n",
                "{\"jsonrpc\":\"2.0\",\"id\":703,\"method\":\"tools/call\",\"params\":{\"name\":\"rgy_files\",\"arguments\":{\"exclude\":[\"data/oeis/**\"],\"inline\":true}}}\n",
            )
            .as_bytes(),
        )
        .unwrap();
    srv.stdin.flush().unwrap();
    let mut responses = Vec::new();
    for _ in 0..3 {
        let mut line = String::new();
        srv.stdout.read_line(&mut line).unwrap();
        responses.push(line);
    }
    let joined = responses.join("\n");
    assert!(joined.contains("\"id\":701"), "responses={joined}");
    assert!(joined.contains("\"id\":702"), "responses={joined}");
    assert!(joined.contains("\"id\":703"), "responses={joined}");

    drop(srv);
    let _ = std::fs::remove_dir_all(&base);
}
