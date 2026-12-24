// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests for `searchd`: JSON-lines protocol over stdio and the

#[path = "harness.rs"]
mod harness;

use harness::{bin, fixture_dir, run, run_stdin, shared_cache_dir, text_tree};

fn searchd() -> std::path::PathBuf {
    bin("searchd")
}

/// Canonicalize a path and strip Windows extended-length prefixes (resolves 8.3 aliases to match daemon output).
fn as_the_platform_spells_it(path: &std::path::Path) -> String {
    let canonical = std::fs::canonicalize(path).expect("the path resolves to itself");
    let text = canonical.to_string_lossy().into_owned();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    }
}

// --- proto framing (JSON lines) -------------------------------------------

#[test]
fn name_search_round_trip_over_stdio() {
    let dir = fixture_dir("dname");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let req = r#"{"op":"search","q":"hello","limit":10}"#;
    let (code, out, err) = run_stdin(&searchd(), &["--root", root], &format!("{req}\n"));
    assert_eq!(code, 0, "searchd must exit cleanly on EOF; stderr={err}");

    let lines: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(lines.len() >= 2, "hits then done; got {out}");
    assert!(
        lines[0].contains("\"op\":\"hits\"") && lines[0].contains("hello.txt"),
        "first line is the hits frame; got {}",
        lines[0]
    );
    assert!(
        lines.iter().any(|l| l.contains("\"op\":\"done\"")),
        "a done terminator must close the stream; got {out}"
    );
}

#[test]
fn grep_op_finds_content() {
    let dir = fixture_dir("dgrep");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let req = r#"{"op":"grep","q":"grep:needle","limit":10}"#;
    let (code, out, err) = run_stdin(&searchd(), &["--root", root], &format!("{req}\n"));
    assert_eq!(code, 0, "stderr={err}");

    assert!(
        out.contains("\"op\":\"grep-files\"") && out.contains("hello.txt"),
        "grep-files frame must name the hit file; got {out}"
    );
    assert!(
        out.contains("needle"),
        "line text must carry the match; got {out}"
    );
    assert!(
        out.contains("\"op\":\"done\""),
        "done terminator required; got {out}"
    );
}

/// Regression: session re-ranking previously ignored the request's `limit`.
#[test]
fn the_session_answers_with_the_limit_the_request_asked_for() {
    let dir = fixture_dir("dsess");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let reqs = concat!(
        r#"{"op":"search","q":"a","limit":2}"#,
        "\n",
        r#"{"op":"search","q":"a","limit":2,"session":7}"#,
        "\n",
        r#"{"op":"search","q":"a","limit":2,"session":7}"#,
        "\n",
    );
    let (code, out, err) = run_stdin(&searchd(), &["--root", root], reqs);
    assert_eq!(code, 0, "stderr={err}");
    let hits: Vec<&str> = out
        .lines()
        .filter(|l| l.contains("\"op\":\"hits\""))
        .collect();
    assert_eq!(hits.len(), 3, "three searches, three answers; got {out}");
    for h in &hits {
        assert_eq!(
            h.matches("\"path\":").count(),
            2,
            "the answer holds two hits; got {h}"
        );
    }
}

#[test]
fn a_client_that_writes_a_bom_still_gets_its_first_answer() {
    let dir = fixture_dir("dbom");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let req = format!("\u{feff}{}\n", r#"{"op":"search","q":"hello","limit":10}"#);
    let (code, out, err) = run_stdin(&searchd(), &["--root", root], &req);
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        out.contains("\"op\":\"hits\"") && out.contains("hello.txt"),
        "the first request is answered; got {out}"
    );
    assert!(
        !out.contains("malformed"),
        "the BOM is not a malformed request; got {out}"
    );
}

#[test]
fn malformed_request_errors_and_does_not_hang() {
    let dir = fixture_dir("dbad");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    // Non-JSON line must error and keep serving until EOF.
    let (code, out, err) = run_stdin(
        &searchd(),
        &["--root", root],
        "this is not json\n{\"op\":\"status\"}\n",
    );
    assert_eq!(code, 0, "stream must survive a bad line; stderr={err}");
    assert!(
        out.contains("\"op\":\"error\""),
        "malformed request must error; got {out}"
    );
    assert!(
        out.contains("\"op\":\"status\""),
        "the daemon must keep serving after a bad line; got {out}"
    );
}

/// Verify `catch_up` reports `relisted` vs `replayed` accurately across restarts.
#[test]
fn the_status_answer_says_how_the_index_caught_up() {
    let dir = fixture_dir("dstatus");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let cache = shared_cache_dir("dstatus");
    let index = cache.join("d.idx");
    let index_arg = index.to_str().unwrap();

    let (code, out, err) = run_stdin(
        &searchd(),
        &["--root", root, "--index", index_arg],
        "{\"op\":\"status\"}\n",
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        out.contains("\"catch_up\":\"relisted\""),
        "a daemon that walked the tree must say so; got {out}"
    );
    assert!(
        out.contains("\"op\":\"status\"") && out.contains("\"docs\":"),
        "the status frame must keep its shape; got {out}"
    );

    // Second start: replays change journal if available, otherwise relists.
    let (code, out, err) = run_stdin(
        &searchd(),
        &["--root", root, "--index", index_arg],
        "{\"op\":\"status\"}\n",
    );
    assert_eq!(code, 0, "stderr={err}");
    let replayed = err.contains("resuming the change journal");
    let want = if replayed { "replayed" } else { "relisted" };
    assert!(
        out.contains(&format!("\"catch_up\":\"{want}\"")),
        "the status answer must match what the daemon did ({want}); got {out}, stderr={err}"
    );
}

/// Indexes older than the 30-minute default limit must be rebuilt.
#[test]
fn a_daemon_refuses_an_index_older_than_the_default_limit() {
    let dir = fixture_dir("dold");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let cache = shared_cache_dir("dold");
    let index = cache.join("d.idx");
    let index_arg = index.to_str().unwrap();
    let req = r#"{"op":"search","q":"hello","limit":10}"#;

    let (code, out, err) = run_stdin(
        &searchd(),
        &["--root", root, "--index", index_arg],
        &format!("{req}\n"),
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        out.contains("hello.txt"),
        "the first start must answer; got {out}"
    );

    // Age sidecar past the 30-minute limit.
    let mut meta = index.as_os_str().to_os_string();
    meta.push(".meta");
    let meta = std::path::PathBuf::from(meta);
    let stamp = std::fs::read_to_string(&meta).expect("sidecar");
    let old = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 31 * 60;
    let aged = stamp
        .lines()
        .map(|l| {
            if l.starts_with("built ") {
                format!("built {old}")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&meta, aged).expect("age the stamp");

    let (code, out, err) = run_stdin(
        &searchd(),
        &["--root", root, "--index", index_arg],
        &format!("{req}\n"),
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        err.contains("rebuilding"),
        "an index past the limit must be rebuilt, not served; stderr={err}"
    );
    assert!(
        err.contains("31m old"),
        "the refusal must say how old the index was; stderr={err}"
    );
    assert!(
        out.contains("hello.txt"),
        "the rebuilt index must still answer; got {out}"
    );
}

#[test]
fn unknown_type_search_warns_and_yields_no_hits() {
    let dir = fixture_dir("dbadtype");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let req = r#"{"op":"search","q":"hello type:banana","limit":10}"#;
    let (code, out, err) = run_stdin(&searchd(), &["--root", root], &format!("{req}\n"));
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        out.contains("\"op\":\"warning\""),
        "fail-closed warning must ride the response stream; got {out}"
    );
    assert!(
        out.contains("\"op\":\"done\"") && out.contains("\"count\":0"),
        "never-alternative must contribute zero hits; got {out}"
    );
}

/// Pack-store route must fail closed just like the filesystem route.
#[test]
fn the_pack_store_fails_closed_on_a_refused_query() {
    let dir = fixture_dir("dtvbadtype");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let store = fixture_dir("dtvstore");
    let config = rgx_core::tv_runtime::builder::BuildConfig::default();
    rgx_core::tv_runtime::builder::build_store(&dir, &store, &config)
        .expect("the pack store is built");

    // `grep:needle` alone would match; `type:banana` poisons it.
    let req = r#"{"op":"grep","q":"type:banana grep:needle","limit":10}"#;
    let (code, out, err) = run_stdin(
        &searchd(),
        &["--root", root, "--tv-dir", store.to_str().unwrap()],
        &format!("{req}\n"),
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        out.contains("\"op\":\"warning\""),
        "the fail-closed warning must ride the response stream; got {out}"
    );
    assert!(
        out.contains("\"op\":\"grep-files\"") && out.contains("\"files\":[]"),
        "a refused query matches nothing, store or no store; got {out}"
    );
}

#[test]
fn bad_invocation_exits_two() {
    let (code, _, err) = run(&searchd(), &["--listen", "bogus"]);
    assert_eq!(
        code, 2,
        "unknown listen transport is usage error; stderr={err}"
    );

    let (code, _, err) = run(&searchd(), &["--nonsense"]);
    assert_eq!(code, 2, "unknown argument must exit 2; stderr={err}");
    assert!(err.contains("searchd"), "got {err}");
}

// --- rgx --serve compatibility front ---------------------------------------

/// Compat front must spell whole-tree and scoped hits identically.
#[test]
fn the_compat_front_says_a_path_one_way() {
    let root = fixture_dir("serve-spelling");
    text_tree(&root);
    let root_arg = root.to_str().unwrap();
    let file = as_the_platform_spells_it(&root.join("hello.txt")).replace('\\', "\\\\");

    let (code, wide, err) = run_stdin(
        &searchd(),
        &["--root", root_arg, "--serve"],
        "[\"-F\",\"needle\"]\n",
    );
    assert_eq!(code, 0, "stderr={err}");

    let (code, narrow, err) = run_stdin(
        &searchd(),
        &["--root", root_arg, "--serve"],
        &format!("[\"-F\",\"needle\",\"{file}\"]\n"),
    );
    assert_eq!(code, 0, "stderr={err}");

    // Check membership rather than index 0 because hit order depends on file mtimes.
    let named = paths_in(&narrow);
    assert_eq!(
        named.len(),
        1,
        "the scoped answer holds the file the caller named; got {narrow:?}"
    );
    assert!(
        paths_in(&wide).contains(&named[0]),
        "one file, one spelling: the caller says {:?} and the tree says {:?}",
        named[0],
        paths_in(&wide)
    );
}

/// Extract JSON-escaped paths from `begin` frames.
fn paths_in(out: &str) -> Vec<String> {
    out.lines()
        .filter(|l| l.contains("\"type\":\"begin\""))
        .map(|line| {
            let start = line.find("\"text\":\"").expect("the line carries a path") + 8;
            let rest = &line[start..];
            let end = rest.find('"').expect("the path ends");
            rest[..end].to_string()
        })
        .collect()
}

#[test]
fn serve_front_argv_round_trip() {
    let dir = fixture_dir("dserve");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    // JSON argv array per line; -F makes the pattern literal.
    let (code, out, err) = run_stdin(
        &searchd(),
        &["--root", root, "--serve"],
        "[\"-F\",\"needle\"]\n",
    );
    assert_eq!(code, 0, "stderr={err}");

    assert!(
        out.contains("\"rgx\":\"ready\""),
        "the front announces readiness; got {out}"
    );
    assert!(
        out.contains("\"rgx\":\"begin\""),
        "query framing opens with begin; got {out}"
    );
    assert!(
        out.contains("\"type\":\"match\"") && out.contains("needle"),
        "match lines must carry the hit; got {out}"
    );
    let end = out
        .lines()
        .find(|l| l.contains("\"rgx\":\"end\""))
        .unwrap_or_else(|| panic!("end frame missing; got {out}"));
    assert!(
        end.contains("\"status\":0") && end.contains("\"matched\":true"),
        "a hit must end status 0 matched true; got {end}"
    );
}

#[test]
fn serve_front_malformed_query_errors_not_hangs() {
    let dir = fixture_dir("dservebad");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, out, err) = run_stdin(
        &searchd(),
        &["--root", root, "--serve"],
        "not json at all\n[]\n",
    );
    assert_eq!(code, 0, "the front must keep serving; stderr={err}");
    assert!(
        out.contains("\"rgx\":\"end\"") && out.contains("\"status\":2"),
        "invalid JSON query must end status 2; got {out}"
    );
    // the second line (empty argv) is also an error, not a hang
    assert!(
        out.matches("\"rgx\":\"end\"").count() >= 2,
        "both bad lines must be answered; got {out}"
    );
}

#[test]
fn took_us_is_measured_not_hardcoded() {
    let dir = fixture_dir("dtook");
    text_tree(&dir);
    // 4000 files ensures queries take >= 1 us so real timing is distinguishable from 0.
    for i in 0..4000 {
        std::fs::write(dir.join(format!("probe{i:05}.txt")), "x\n").unwrap();
    }
    let root = dir.to_str().unwrap();

    for req in [
        r#"{"op":"search","q":"probe","limit":10}"#,
        r#"{"op":"grep","q":"grep:needle","limit":10}"#,
    ] {
        let (_, out, err) = run_stdin(&searchd(), &["--root", root], &format!("{req}\n"));
        let frame = out
            .lines()
            .find(|l| l.contains("\"took_us\""))
            .unwrap_or_else(|| panic!("no took_us frame for {req}; got {out} stderr={err}"));
        let digits: String = frame
            .split("\"took_us\":")
            .nth(1)
            .map(|s| s.chars().take_while(char::is_ascii_digit).collect())
            .unwrap_or_default();
        let took: u64 = digits
            .parse()
            .unwrap_or_else(|_| panic!("took_us is not a number; frame={frame}"));
        assert!(
            took > 0,
            "took_us must carry a real measurement, not 0; frame={frame}"
        );
    }
}

// --- named pipe concurrency ------------------------------------------------

/// Regression: named pipe front must accept multiple concurrent clients.
#[cfg(windows)]
#[test]
fn the_pipe_front_serves_two_clients_at_once() {
    let dir = fixture_dir("dpipe");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let pipe = format!("rgy-e2e-pipe-{}", std::process::id());

    let child = harness::spawn_pipe(
        &searchd(),
        &["--root", root, "--listen", &format!("pipe:{pipe}")],
    );
    let ready = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut first = None;
    while std::time::Instant::now() < ready {
        match harness::PipeClient::connect(&pipe) {
            Ok(c) => {
                first = Some(c);
                break;
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    let mut first = first.expect("daemon never offered a pipe instance");

    // Must succeed while `first` is still connected.
    let mut second = harness::PipeClient::connect(&pipe).expect(
        "a second client must connect while the first is still open — the pipe front is serial",
    );

    let req = r#"{"op":"search","q":"hello","limit":10}"#;
    for (who, c) in [("first", &mut first), ("second", &mut second)] {
        let lines = c
            .request(req)
            .unwrap_or_else(|e| panic!("{who} client failed: {e}"));
        assert!(
            lines.iter().any(|l| l.contains("hello.txt")),
            "{who} client got no hit; got {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("\"op\":\"done\"")),
            "{who} client never got a terminator; got {lines:?}"
        );
    }

    let _ = &child;
}

// --- index reuse across daemon starts --------------------------------------

#[test]
fn a_second_daemon_start_reuses_the_saved_index() {
    let dir = fixture_dir("dreuse");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let cache = shared_cache_dir("dreuse");
    let req = r#"{"op":"search","q":"hello","limit":10}"#;

    let (code, out, err) = run_stdin(
        &searchd(),
        &[
            "--root",
            root,
            "--index",
            cache.join("d.idx").to_str().unwrap(),
        ],
        &format!("{req}\n"),
    );
    assert_eq!(code, 0, "first start must serve; stderr={err}");
    assert!(
        err.contains("indexed"),
        "first start must report building: {err}"
    );
    assert!(
        out.contains("hello.txt"),
        "first start must answer; got {out}"
    );

    let (code, out, err) = run_stdin(
        &searchd(),
        &[
            "--root",
            root,
            "--index",
            cache.join("d.idx").to_str().unwrap(),
        ],
        &format!("{req}\n"),
    );
    assert_eq!(code, 0, "second start must serve; stderr={err}");
    assert!(
        err.contains("reusing"),
        "second start must reuse the index it saved; stderr={err}"
    );
    assert!(
        out.contains("hello.txt"),
        "a reused index must still answer correctly; got {out}"
    );
}

// --- console encoding --------------------------------------------------------

#[test]
fn the_protocol_stream_keeps_the_utf8_bytes() {
    let dir = fixture_dir("dutf8");
    let name = "ação-nota.txt";
    std::fs::write(dir.join(name), "needle\n").unwrap();
    let root = dir.to_str().unwrap();

    let req = r#"{"op":"search","q":"nota","limit":10}"#;
    let (code, out, err) = run_stdin(&searchd(), &["--root", root], &format!("{req}\n"));
    assert_eq!(code, 0, "stderr={err}");
    assert!(
        out.contains(name),
        "the hit path must reach the client as UTF-8: {out}"
    );
    assert!(
        !out.contains('?'),
        "the accent must not become a question mark: {out}"
    );
}

#[test]
fn the_two_layers_spell_the_same_file_the_same_way() {
    let dir = fixture_dir("dspell");
    std::fs::write(dir.join("only.txt"), "a needle in the body\n").unwrap();
    let root = dir.to_str().unwrap();

    let req = "{\"op\":\"search\",\"q\":\"only\",\"limit\":10}\n\
               {\"op\":\"grep\",\"q\":\"grep:needle\",\"limit\":10}\n";
    let (code, out, err) = run_stdin(&searchd(), &["--root", root], req);
    assert_eq!(code, 0, "stderr={err}");

    let hits = out
        .lines()
        .find(|l| l.contains("\"op\":\"hits\""))
        .unwrap_or_else(|| panic!("the hits frame is there: {out}"));
    let files = out
        .lines()
        .find(|l| l.contains("\"op\":\"grep-files\""))
        .unwrap_or_else(|| panic!("the grep frame is there: {out}"));

    assert_eq!(
        path_of(hits),
        path_of(files),
        "one file, one spelling: {out}"
    );
}

/// Unescape and return the first `"path"` field in a JSON frame.
fn path_of(frame: &str) -> String {
    let start = frame.find("\"path\":\"").expect("the frame carries a path") + "\"path\":\"".len();
    let mut out = String::new();
    let mut rest = frame[start..].chars();
    while let Some(c) = rest.next() {
        match c {
            '"' => break,
            '\\' => match rest.next() {
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some(other) => out.push(other),
                None => break,
            },
            other => out.push(other),
        }
    }
    out
}

// --- what the answer says about itself ---------------------------------------

/// Daemon-issued session ID range (above client IDs, within exact `f64` integer range).
const DAEMON_SESSION_SPACE: std::ops::Range<u64> = (1 << 52)..(1 << 53);

fn frame_of(out: &str, op: &str) -> String {
    out.lines()
        .find(|l| l.contains(op))
        .unwrap_or_else(|| panic!("the answer carries a {op} frame; got {out}"))
        .to_string()
}

fn hits_frame(out: &str) -> String {
    frame_of(out, "\"op\":\"hits\"")
}

fn grep_frame(out: &str) -> String {
    frame_of(out, "\"op\":\"grep-files\"")
}

fn session_of(frame: &str) -> Option<u64> {
    let at = frame.rfind("\"session\":")?;
    let rest = &frame[at + "\"session\":".len()..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// JSON-escaped canonical paths matching the pack store's indexed root spelling.
fn scope_of(dir: &std::path::Path, names: &[&str]) -> String {
    names
        .iter()
        .map(|name| {
            let path = as_the_platform_spells_it(&dir.join(name)).replace('\\', "\\\\");
            format!("\"{path}\"")
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Persistent stdio daemon handle for multi-step session tests.
struct Stdio {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    reader: std::io::BufReader<std::process::ChildStdout>,
    _cache: harness::TempDir,
}

impl Stdio {
    fn start(root: &str) -> Self {
        let cache = harness::shared_cache_dir("serve-stdio");
        let mut child = std::process::Command::new(searchd())
            .args(["--root", root])
            .env("RGY_INDEX_DIR", &cache)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("the daemon starts");
        let stdin = child.stdin.take().expect("the daemon's stdin");
        let reader = std::io::BufReader::new(child.stdout.take().expect("the daemon's stdout"));
        Stdio {
            child,
            stdin,
            reader,
            _cache: cache,
        }
    }

    fn ask(&mut self, request: &str) -> String {
        use std::io::{BufRead, Write};
        writeln!(self.stdin, "{request}").expect("the question is written");
        self.stdin.flush().expect("the question is flushed");
        let mut answer = String::new();
        loop {
            let mut line = String::new();
            let read = self
                .reader
                .read_line(&mut line)
                .expect("the answer is read");
            assert!(read > 0, "the daemon answered {request}");
            answer.push_str(&line);
            if line.contains("\"op\":\"done\"") || line.contains("\"op\":\"error\"") {
                break;
            }
        }
        answer
    }
}

impl Drop for Stdio {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `complete` is true only when fewer hits than `limit` are returned (whole-tree and scoped).
#[test]
fn every_route_says_whether_the_name_answer_is_whole() {
    let dir = fixture_dir("dwhole");
    std::fs::create_dir_all(dir.join("rgy-scope")).unwrap();
    for i in 0..3 {
        std::fs::write(dir.join(format!("rgy-scope/hello{i}.txt")), "hello\n").unwrap();
    }
    let root = dir.to_str().unwrap();

    let routes: [(&str, &str); 2] = [
        ("the whole tree", "hello"),
        ("the scope", "in:rgy-scope hello"),
    ];

    for (what, q) in routes {
        let (code, out, err) = run_stdin(
            &searchd(),
            &["--root", root],
            &format!("{{\"op\":\"search\",\"q\":\"{q}\",\"limit\":10}}\n"),
        );
        assert_eq!(code, 0, "{what}: stderr={err}");
        let frame = hits_frame(&out);
        assert_eq!(
            frame.matches("\"path\":").count(),
            3,
            "{what} found the three files; got {frame}"
        );
        assert!(
            frame.contains("\"complete\":true"),
            "{what} says a whole answer is not whole; got {frame}"
        );

        let (code, out, err) = run_stdin(
            &searchd(),
            &["--root", root],
            &format!("{{\"op\":\"search\",\"q\":\"{q}\",\"limit\":2}}\n"),
        );
        assert_eq!(code, 0, "{what}: stderr={err}");
        let frame = hits_frame(&out);
        assert_eq!(
            frame.matches("\"path\":").count(),
            2,
            "{what} answered with the two hits that were asked for; got {frame}"
        );
        assert!(
            frame.contains("\"complete\":false"),
            "{what} says a cut answer is whole; got {frame}"
        );
    }
}

/// Regression: daemon must accept back session IDs it issued in `DAEMON_SESSION_SPACE`.
#[test]
fn a_session_the_daemon_issued_is_taken_back() {
    let dir = fixture_dir("dtakeback");
    for i in 0..3 {
        std::fs::write(dir.join(format!("hello{i}.txt")), "hello\n").unwrap();
    }
    let root = dir.to_str().unwrap();

    let mut daemon = Stdio::start(root);
    let first = daemon.ask(r#"{"op":"search","q":"hello","limit":10}"#);
    let session = session_of(&hits_frame(&first)).expect("the answer names a session");
    assert!(
        DAEMON_SESSION_SPACE.contains(&session),
        "the daemon names a session of its own; got {session} in {first}"
    );

    let second = daemon.ask(&format!(
        r#"{{"op":"search","q":"hello","limit":10,"session":{session}}}"#
    ));
    assert_eq!(
        session_of(&hits_frame(&second)),
        Some(session),
        "the session the daemon issued is taken back; got {second}"
    );

    let cut = daemon.ask(&format!(
        r#"{{"op":"search","q":"hello","limit":2,"session":{session}}}"#
    ));
    let frame = hits_frame(&cut);
    assert_eq!(
        frame.matches("\"path\":").count(),
        2,
        "the re-ranked answer holds the two hits that were asked for; got {frame}"
    );
    assert!(
        frame.contains("\"complete\":false"),
        "the re-ranked answer says a cut answer is whole; got {frame}"
    );
}

/// Reject negative, > 2^53 (`2^54` avoids `f64` rounding to `2^53`), and unissued daemon-space IDs.
#[test]
fn a_session_that_is_not_one_is_no_session() {
    let dir = fixture_dir("dnosession");
    for i in 0..3 {
        std::fs::write(dir.join(format!("hello{i}.txt")), "hello\n").unwrap();
    }
    let root = dir.to_str().unwrap();

    for id in ["-1", "18014398547409984", "4503599627370496"] {
        let mut daemon = Stdio::start(root);
        let first = daemon.ask(&format!(
            r#"{{"op":"search","q":"hello","limit":10,"session":{id}}}"#
        ));
        let second = daemon.ask(&format!(
            r#"{{"op":"search","q":"hello","limit":10,"session":{id}}}"#
        ));
        let named = session_of(&hits_frame(&first)).expect("the answer names a session");
        let again = session_of(&hits_frame(&second)).expect("the answer names a session");
        assert_ne!(
            named.to_string(),
            id,
            "the daemon does not answer with the id it was asked about; got {named} in {first}"
        );
        assert!(
            DAEMON_SESSION_SPACE.contains(&named),
            "the daemon answers a session that is not one with a session of its own; \
             got {named} in {first}"
        );
        assert_ne!(
            named, again,
            "each question was a fresh one: nothing was taken back; got {first} and {second}"
        );
    }
}

#[test]
fn the_scoped_content_route_honours_the_limit() {
    let dir = fixture_dir("dscoped");
    for i in 1..=3 {
        std::fs::write(dir.join(format!("scopeprobe{i}.txt")), "needle here\n").unwrap();
    }
    let root = dir.to_str().unwrap();
    let scope = scope_of(
        &dir,
        &["scopeprobe1.txt", "scopeprobe2.txt", "scopeprobe3.txt"],
    );

    for op in ["content", "grep-scoped"] {
        let (code, out, err) = run_stdin(
            &searchd(),
            &["--root", root],
            &format!("{{\"op\":\"{op}\",\"q\":\"grep:needle\",\"paths\":[{scope}],\"limit\":1}}\n"),
        );
        assert_eq!(code, 0, "{op}: stderr={err}");
        let frame = grep_frame(&out);
        assert_eq!(
            frame.matches("\"path\":").count(),
            1,
            "{op} answered with the one file that was asked for; got {frame}"
        );
        assert!(
            frame.contains("\"complete\":false"),
            "{op} says a cut answer is whole; got {frame}"
        );
    }

    let (code, out, err) = run_stdin(
        &searchd(),
        &["--root", root],
        &format!("{{\"op\":\"content\",\"q\":\"grep:needle\",\"paths\":[{scope}],\"limit\":10}}\n"),
    );
    assert_eq!(code, 0, "stderr={err}");
    let frame = grep_frame(&out);
    assert_eq!(
        frame.matches("\"path\":").count(),
        3,
        "the answer holds every file in the scope; got {frame}"
    );
    assert!(
        frame.contains("\"complete\":true"),
        "an answer shorter than the limit is the whole answer; got {frame}"
    );
}

/// Pack-store scoped queries apply `limit` after scoping and require canonical path spelling.
#[test]
fn the_pack_store_scoped_content_route_honours_the_limit() {
    let dir = fixture_dir("dtvscope");
    for i in 1..=3 {
        std::fs::write(dir.join(format!("scopeprobe{i}.txt")), "needle here\n").unwrap();
    }
    let root = dir.to_str().unwrap();

    let store = fixture_dir("dtvscopestore");
    let config = rgx_core::tv_runtime::builder::BuildConfig::default();
    rgx_core::tv_runtime::builder::build_store(&dir, &store, &config)
        .expect("the pack store is built");
    let scope = scope_of(
        &dir,
        &["scopeprobe1.txt", "scopeprobe2.txt", "scopeprobe3.txt"],
    );

    let (code, out, err) = run_stdin(
        &searchd(),
        &["--root", root, "--tv-dir", store.to_str().unwrap()],
        &format!("{{\"op\":\"content\",\"q\":\"grep:needle\",\"paths\":[{scope}],\"limit\":1}}\n"),
    );
    assert_eq!(code, 0, "stderr={err}");
    let frame = grep_frame(&out);
    assert_eq!(
        frame.matches("\"path\":").count(),
        1,
        "the store answered with the one file that was asked for; got {frame}"
    );
    assert!(
        frame.contains("\"complete\":false"),
        "the store says a cut answer is whole; got {frame}"
    );
}

// --- one daemon per name ------------------------------------------------------

/// Run `exe` expecting self-exit within `secs`; kills it on timeout.
fn leave_within(exe: &std::path::Path, args: &[&str], secs: u64) -> (Option<i32>, String, String) {
    use std::process::{Command, Stdio};
    let cache = shared_cache_dir("leave");
    let mut child = Command::new(exe)
        .args(args)
        .env("RGY_INDEX_DIR", cache.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", exe.display()));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let left = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            _ => break false,
        }
    };
    if !left {
        let _ = child.kill();
    }
    let out = child.wait_with_output().expect("the process is waited for");
    (
        left.then(|| out.status.code().unwrap_or(-1)),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[cfg(windows)]
fn the_pipe_answers(pipe: &str) -> harness::PipeClient {
    let ready = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        match harness::PipeClient::connect(pipe) {
            Ok(client) => return client,
            Err(_) if std::time::Instant::now() < ready => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => panic!("the daemon never offered a pipe instance: {e}"),
        }
    }
}

/// Regression: a second daemon on an active pipe must exit 3 without displacing the first.
#[cfg(windows)]
#[test]
fn a_second_daemon_on_one_pipe_leaves_and_says_why() {
    let dir = fixture_dir("dsole");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let pipe = format!("rgy-e2e-sole-{}", std::process::id());
    let listen = format!("pipe:{pipe}");
    let req = r#"{"op":"search","q":"hello","limit":10}"#;

    let first = harness::spawn_pipe(&searchd(), &["--root", root, "--listen", &listen]);
    let mut client = the_pipe_answers(&pipe);

    let (code, out, err) = leave_within(&searchd(), &["--root", root, "--listen", &listen], 30);
    let code = code.unwrap_or_else(|| panic!("the second daemon did not leave; stderr={err}"));
    assert_eq!(
        code, 3,
        "the code of a daemon that found another; stderr={err}"
    );
    assert!(out.is_empty(), "it served nothing: {out}");
    assert!(
        err.contains("already listening") && err.contains(&listen),
        "the sentence names the name it found taken: {err}"
    );

    let lines = client
        .request(req)
        .unwrap_or_else(|e| panic!("the first daemon failed: {e}"));
    assert!(
        lines.iter().any(|l| l.contains("hello.txt")),
        "the first daemon got no hit; got {lines:?}"
    );
    drop(first);
}

#[cfg(unix)]
fn ask_the_stream(stream: &mut std::os::unix::net::UnixStream, request: &str) -> Vec<String> {
    use std::io::{BufRead, BufReader, Write};
    stream
        .write_all(format!("{request}\n").as_bytes())
        .expect("the question goes out");
    stream.flush().expect("the question is flushed");
    let mut lines = Vec::new();
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).expect("a line is read") == 0 {
            break;
        }
        let line = line.trim().to_string();
        if line.is_empty() {
            continue;
        }
        let done = line.contains("\"op\":\"done\"");
        lines.push(line);
        if done {
            break;
        }
    }
    lines
}

/// Regression: a second daemon must not unlink or replace an active Unix socket (exits 3).
#[cfg(unix)]
#[test]
fn a_second_daemon_on_one_socket_leaves_and_says_why() {
    let dir = fixture_dir("dsole-uds");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let cache = shared_cache_dir("sole");
    let socket = cache.path().join("s.sock");
    let listen = format!("uds:{}", socket.display());
    let req = r#"{"op":"search","q":"hello","limit":10}"#;

    let first = harness::spawn_uds(&searchd(), &["--root", root, "--listen", &listen]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut answered = false;
    while std::time::Instant::now() < deadline {
        if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&socket) {
            let lines = ask_the_stream(&mut stream, req);
            if lines.iter().any(|line| line.contains("\"op\":\"done\"")) {
                answered = true;
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(answered, "the daemon never answered on its socket");

    let (code, out, err) = leave_within(&searchd(), &["--root", root, "--listen", &listen], 30);
    let code = code.unwrap_or_else(|| panic!("the second daemon did not leave; stderr={err}"));
    assert_eq!(
        code, 3,
        "the code of a daemon that found another; stderr={err}"
    );
    assert!(out.is_empty(), "it served nothing: {out}");
    assert!(
        err.contains("already listening") && err.contains(&listen),
        "the sentence names the name it found taken: {err}"
    );

    let mut stream = std::os::unix::net::UnixStream::connect(&socket)
        .expect("the first daemon's socket is there");
    let lines = ask_the_stream(&mut stream, req);
    assert!(
        lines.iter().any(|line| line.contains("hello.txt")),
        "the first daemon got no hit; got {lines:?}"
    );
    drop(first);
}

#[test]
fn index_once_builds_the_index_and_leaves() {
    let dir = fixture_dir("donce");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let cache = shared_cache_dir("donce");
    let index = cache.join("once.idx");
    let index = index.to_str().unwrap();
    let nobody = format!("uds:{}", cache.join("nobody.sock").display());
    let req = r#"{"op":"search","q":"hello","limit":10}"#;

    let (code, out, err) = run(
        &searchd(),
        &[
            "--root",
            root,
            "--index",
            index,
            "--index-once",
            "--listen",
            &nobody,
        ],
    );
    assert_eq!(
        code, 0,
        "indexing and leaving is not a failure; stderr={err}"
    );
    assert!(out.is_empty(), "nothing is served: {out}");
    assert!(
        std::path::Path::new(index).is_file(),
        "the index is on disk; stderr={err}"
    );

    let (code, out, err) = run_stdin(
        &searchd(),
        &["--root", root, "--index", index],
        &format!("{req}\n"),
    );
    assert_eq!(code, 0, "the daemon serves; stderr={err}");
    assert!(
        err.contains("reusing index"),
        "the daemon trusts what --index-once saved; stderr={err}"
    );
    assert!(out.contains("hello.txt"), "got {out}");
}

#[cfg(windows)]
#[test]
fn index_once_leaves_the_file_alone_while_the_daemon_is_up() {
    let dir = fixture_dir("dheld");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let cache = shared_cache_dir("dheld");
    let index = cache.join("held.idx");
    let index = index.to_str().unwrap();
    let pipe = format!("rgy-e2e-held-{}", std::process::id());
    let listen = format!("pipe:{pipe}");

    let daemon = harness::spawn_pipe(
        &searchd(),
        &["--root", root, "--index", index, "--listen", &listen],
    );
    let _client = the_pipe_answers(&pipe);
    let before = std::fs::read(index).expect("the daemon saved the index it built");

    let (code, out, err) = run(
        &searchd(),
        &[
            "--root",
            root,
            "--index",
            index,
            "--index-once",
            "--listen",
            &listen,
        ],
    );
    assert_eq!(code, 0, "nothing to do is not a failure; stderr={err}");
    assert!(out.is_empty(), "nothing is served: {out}");
    assert!(
        err.contains("a daemon answers") && err.contains(&listen),
        "the sentence says whose index it is: {err}"
    );
    let after = std::fs::read(index).expect("the index is still there");
    assert_eq!(
        after, before,
        "the file on disk was written under the daemon that answers from it"
    );
    drop(daemon);
}

/// `--index-once` must fail (exit 2) when saving the index fails.
#[test]
fn index_once_fails_when_it_cannot_save_the_index() {
    let dir = fixture_dir("dnosave");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let cache = shared_cache_dir("dnosave");
    std::fs::write(cache.path().join("a-file"), "not a directory").expect("the blocker is written");
    let index = cache.path().join("a-file").join("once.idx");
    let index = index.to_str().unwrap();
    let nobody = format!("uds:{}", cache.path().join("nobody.sock").display());

    let (code, out, err) = run(
        &searchd(),
        &[
            "--root",
            root,
            "--index",
            index,
            "--index-once",
            "--listen",
            &nobody,
        ],
    );
    assert_eq!(
        code, 2,
        "a walk that wrote nothing is not a success; stderr={err}"
    );
    assert!(out.is_empty(), "nothing is served: {out}");
    assert!(
        err.contains("could not save index"),
        "the reason is the save's: {err}"
    );
    assert!(
        err.contains("wrote no index"),
        "and the sentence says what that means: {err}"
    );
    assert!(
        !std::path::Path::new(index).exists(),
        "nothing is where it could not be written"
    );
}

// --- the service ---------------------------------------------------------------

/// `--log` redirects stdout/stderr to the log file.
#[cfg(windows)]
#[test]
fn a_log_receives_what_the_daemon_says() {
    let dir = fixture_dir("dlog");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let cache = shared_cache_dir("dlog");
    let log = cache.join("daemon.log");
    let log = log.to_str().unwrap();
    let nobody = format!("uds:{}", cache.path().join("nobody.sock").display());

    let (code, out, err) = run(
        &searchd(),
        &[
            "--root",
            root,
            "--index-once",
            "--listen",
            &nobody,
            "--log",
            log,
        ],
    );
    assert_eq!(
        code, 0,
        "indexing and logging is not a failure; stderr={err}"
    );
    assert!(out.is_empty(), "stdout is the log's now: {out}");
    assert!(
        err.is_empty(),
        "stderr is the log's now — the console heard nothing: {err}"
    );
    let said = std::fs::read_to_string(log).expect("the log is where it was told to be");
    assert!(
        said.contains("logging to"),
        "the first line says where it is: {said}"
    );
    assert!(
        said.contains(" entries → "),
        "and then what the daemon did, with how many: {said}"
    );
}

/// Regression: `--service` outside SCM must report the refusal on stderr (not in the service log).
#[cfg(windows)]
#[test]
fn the_service_flag_without_the_manager_is_refused_on_the_console() {
    let dir = fixture_dir("dnoscm");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let user = std::env::var("USERNAME").expect("the account of the test");
    let pipe = format!("rgy-e2e-noscm-{}", std::process::id());
    let listen = format!("pipe:{pipe}");

    let (code, out, err) = leave_within(
        &searchd(),
        &[
            "--root",
            root,
            "--listen",
            &listen,
            "--service",
            "--user",
            &user,
        ],
        60,
    );
    let code = code.unwrap_or_else(|| panic!("the dispatcher did not come back; stderr={err}"));
    assert_eq!(code, 2, "no manager, no service; stderr={err}");
    assert!(out.is_empty(), "nothing is served: {out}");
    assert!(
        err.contains("started by the Service Control Manager")
            && err.contains("leave the flag out"),
        "the sentence says where a service is started from, on the console: {err}"
    );
}

#[cfg(windows)]
#[test]
fn a_user_without_a_service_is_refused() {
    let dir = fixture_dir("dnouser");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let cache = shared_cache_dir("dnouser");
    let nobody = format!("uds:{}", cache.path().join("nobody.sock").display());
    let user = std::env::var("USERNAME").expect("the account of the test");

    let (code, out, err) = run(
        &searchd(),
        &[
            "--root",
            root,
            "--index-once",
            "--listen",
            &nobody,
            "--user",
            &user,
        ],
    );
    assert_eq!(code, 2, "a user with no service to serve; stderr={err}");
    assert!(out.is_empty(), "nothing is served: {out}");
    assert!(err.contains("goes with --service"), "{err}");
}

/// Reject `--service`/`--user` on Unix, but allow `--log` (used by OpenRC/runit/SysV/`rgy-autostart`).
#[cfg(unix)]
#[test]
fn the_service_flags_are_refused_where_there_is_no_manager() {
    let dir = fixture_dir("dunixsvc");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let cache = shared_cache_dir("dunixsvc");
    let nobody = format!("uds:{}", cache.path().join("nobody.sock").display());

    let args: Vec<&str> = vec![
        "--root",
        root,
        "--index-once",
        "--listen",
        &nobody,
        "--service",
        "--user",
        "nobody",
    ];
    let (code, out, err) = run(&searchd(), &args);
    assert_eq!(code, 2, "a service is refused here; stderr={err}");
    assert!(out.is_empty(), "nothing is served: {out}");
    assert!(
        err.contains("Windows service's flags"),
        "refused by name, so nobody reads them as something else: {err}"
    );

    let log = cache.path().join("diagnostics.log");
    let log_arg = log.to_str().unwrap();
    let args: Vec<&str> = vec![
        "--root",
        root,
        "--index-once",
        "--listen",
        &nobody,
        "--log",
        log_arg,
    ];
    let (code, _out, err) = run(&searchd(), &args);
    assert_eq!(code, 0, "--log is the daemon's own flag; stderr={err}");
    assert!(
        err.is_empty(),
        "the words went to the file and not to a standard error nobody reads: {err}"
    );
    let said = std::fs::read_to_string(&log).expect("the diagnostics file is written");
    assert!(
        said.contains("searchd:"),
        "what the daemon said is in the file: {said}"
    );
}
