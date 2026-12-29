// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests for `searchctl`: walk-style name queries, filters,

#[path = "harness.rs"]
mod harness;

use harness::{bin, fixture_dir, run, run_in_cache, run_in_cache_with, text_tree};

fn searchctl() -> std::path::PathBuf {
    bin("searchctl")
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

/// Sync builds the chunk store and lexical segment; both calls must share one index root.
#[test]
fn a_synced_tree_answers_a_lexical_query() {
    let dir = fixture_dir("sync");
    std::fs::write(
        dir.path().join("samba.md"),
        "the idmap config maps POSIX ids to AD SIDs\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("nginx.conf"),
        "ssl_certificate /etc/nginx/tls.crt;\n",
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("sync-cache");

    let (code, out, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "sync must succeed; stderr={err}");
    assert!(
        out.contains("indexed"),
        "sync must say what it did; got {out}"
    );

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must succeed; stderr={err}");
    assert!(
        out.contains("samba.md"),
        "the query must find the file; got {out}"
    );
    assert!(
        !out.contains("nginx.conf"),
        "the wrong file must not answer; got {out}"
    );
}

#[test]
fn a_synced_tree_answers_the_other_document_too() {
    let dir = fixture_dir("sync2");
    std::fs::write(dir.path().join("samba.md"), "idmap maps POSIX ids\n").unwrap();
    std::fs::write(dir.path().join("nginx.conf"), "ssl_certificate tls.crt\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("sync2-cache");

    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--lexical", "ssl_certificate", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must succeed; stderr={err}");
    assert!(out.contains("nginx.conf"), "got {out}");
    assert!(
        !out.contains("samba.md"),
        "the wrong file must not answer; got {out}"
    );
}

#[test]
fn a_lexical_query_answers_in_the_result_schema() {
    let dir = fixture_dir("sync3");
    std::fs::write(dir.path().join("samba.md"), "idmap maps POSIX ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("sync3-cache");

    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root, "--json"],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must succeed; stderr={err}");
    assert!(
        out.contains("\"schema\":\"rgy.result.v1\""),
        "the JSON must carry its schema; got {out}"
    );
    assert!(out.contains("samba.md"), "got {out}");
}

#[test]
fn a_lexical_query_without_an_index_says_so() {
    let dir = fixture_dir("sync4");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("sync4-cache");

    let (code, _, err) = run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root],
        cache.path(),
    );
    assert_ne!(code, 0, "a query without an index must not answer");
    assert!(
        err.contains("sync"),
        "the error must say what to do; got {err}"
    );
}

#[test]
fn the_status_reports_the_published_generation() {
    let dir = fixture_dir("sync5");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("sync5-cache");

    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(&searchctl(), &["status", "--root", root], cache.path());
    assert_eq!(code, 0, "status must succeed; stderr={err}");
    assert!(out.contains("generation:      1"), "got {out}");
    assert!(out.contains("100.0%"), "every chunk is embedded; got {out}");
    assert!(
        !out.contains("stale"),
        "a covered semantic index is not stale; got {out}"
    );
    assert!(out.contains("rgy-hash-v1"), "got {out}");
}

/// File and chunk counts must be reported separately (lexical stats run over file records).
#[test]
fn the_status_reports_the_files_and_the_chunks_apart() {
    let dir = fixture_dir("statusfiles");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    std::fs::write(dir.path().join("b.md"), "nginx tls handshake\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("statusfiles-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(&searchctl(), &["status", "--root", root], cache.path());
    assert_eq!(code, 0, "status must succeed; stderr={err}");
    assert!(
        out.contains("files:           2"),
        "the status must say how many files the index holds; got {out}"
    );

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["status", "--root", root, "--json"],
        cache.path(),
    );
    assert_eq!(code, 0, "status must succeed; stderr={err}");
    assert!(
        out.contains("\"files\":2"),
        "the JSON must carry the file count; got {out}"
    );
    assert!(
        out.contains("\"chunks\":2"),
        "the JSON must carry the chunk count; got {out}"
    );
}

#[test]
fn a_second_sync_does_not_read_the_unchanged_files() {
    let dir = fixture_dir("inc1");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    std::fs::write(dir.path().join("b.md"), "nginx tls handshake\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("inc1-cache");

    let (code, out, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the first sync must succeed; stderr={err}");
    assert!(
        out.contains("0 unchanged"),
        "the first sync reads everything; got {out}"
    );

    let (code, out, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the second sync must succeed; stderr={err}");
    assert!(
        out.contains("2 unchanged"),
        "nothing changed, so nothing may be read again; got {out}"
    );
}

/// Regression: incremental sync must retain prior vector counts rather than reporting 0 embedded / stale.
#[test]
fn an_incremental_sync_does_not_make_the_status_report_a_stale_semantic_index() {
    let dir = fixture_dir("syncstale");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("syncstale-cache");

    let (code, _, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the first sync must succeed; stderr={err}");

    let (code, out, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the second sync must succeed; stderr={err}");
    assert!(out.contains("unchanged"), "nothing changed; got {out}");

    let (code, out, err) = run_in_cache(&searchctl(), &["status", "--root", root], cache.path());
    assert_eq!(code, 0, "status must succeed; stderr={err}");
    assert!(
        out.contains("100.0%"),
        "the vectors are still there; got {out}"
    );
    assert!(
        !out.contains("stale"),
        "an index that holds its vectors is not stale; got {out}"
    );
}

#[test]
fn a_changed_file_replaces_its_own_terms_and_leaves_the_others() {
    let dir = fixture_dir("inc2");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    std::fs::write(
        dir.path().join("b.md"),
        "nginx tls handshake configuration\n",
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("inc2-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, _) = run_in_cache(
        &searchctl(),
        &["--lexical", "posix", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the term must answer before the change; got {out}");
    assert!(out.contains("a.md"), "got {out}");

    std::fs::write(
        dir.path().join("a.md"),
        "the idmap config changed entirely\n",
    )
    .unwrap();
    let (code, _, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the sync must succeed; stderr={err}");

    let (code, _, _) = run_in_cache(
        &searchctl(),
        &["--lexical", "posix", "--root", root],
        cache.path(),
    );
    assert_eq!(
        code, 1,
        "the stale term must not answer; a stale answer is a lie"
    );

    let (code, out, _) = run_in_cache(
        &searchctl(),
        &["--lexical", "entirely", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the new text must answer; got {out}");
    assert!(out.contains("a.md"), "got {out}");

    let (code, out, _) = run_in_cache(
        &searchctl(),
        &["--lexical", "nginx handshake", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the unchanged file must still answer; got {out}");
    assert!(out.contains("b.md"), "got {out}");
}

#[test]
fn a_lexical_query_with_no_match_exits_one() {
    let dir = fixture_dir("inc3");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("inc3-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, _, _) = run_in_cache(
        &searchctl(),
        &["--lexical", "nothingmatchesthis", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 1, "no match is 1, and 2 is an error");
}

#[test]
fn the_search_writes_the_result_set_that_open_reads() {
    let dir = fixture_dir("open1");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    std::fs::write(dir.path().join("b.md"), "nginx tls handshake\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("open1-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, _, _) = run_in_cache(
        &searchctl(),
        &["--lexical", "idmap nginx", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must answer");

    let set = cache.path().join("last-results.tsv");
    let text = std::fs::read_to_string(&set)
        .unwrap_or_else(|e| panic!("the result set must be written: {e}"));
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 2, "the set holds every result; got {text}");
    assert!(lines[0].starts_with("1\t"), "got {text}");
    assert!(lines[1].starts_with("2\t"), "got {text}");
}

#[test]
fn opening_an_id_that_is_not_there_says_so() {
    let dir = fixture_dir("open2");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("open2-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root],
        cache.path(),
    );

    let (code, _, err) = run_in_cache(&searchctl(), &["open", "99", "--root", root], cache.path());
    assert_eq!(code, 2, "an id that is not there is an error; stderr={err}");
    assert!(err.contains("99"), "the error must name the id; got {err}");
}

#[test]
fn the_hybrid_query_answers_from_both_arms() {
    let dir = fixture_dir("hybrid1");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    std::fs::write(
        dir.path().join("b.md"),
        "nginx tls handshake configuration\n",
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("hybrid1-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(&searchctl(), &["status", "--root", root], cache.path());
    assert_eq!(code, 0, "status must succeed; stderr={err}");
    assert!(
        out.contains("rgy-hash-v1"),
        "the status must name the model; got {out}"
    );
    assert!(out.contains("100.0%"), "every chunk is embedded; got {out}");

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--hybrid", "posix idmap", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(out.contains("a.md"), "the document must answer; got {out}");
    assert!(
        out.contains("semantic"),
        "the dense arm must have contributed; got {out}"
    );

    // Lexical-only breakdown must not claim a semantic contribution.
    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--lexical", "posix idmap", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(
        !out.contains("semantic"),
        "a lexical-only query must not name the dense arm; got {out}"
    );
}

/// Guards that the ANN graph has navigable edges (without edges, every query returns the entry point).
#[test]
fn two_different_dense_queries_answer_differently() {
    let dir = fixture_dir("densegraph");
    for (name, text) in [
        (
            "a.md",
            "quantum flux capacitors store energy in a magnetic field",
        ),
        (
            "b.md",
            "kafka partitions replicate messages across consumer groups",
        ),
        (
            "c.md",
            "nginx terminates tls handshakes and proxies http traffic",
        ),
    ] {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("densegraph-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let first = run_in_cache(
        &searchctl(),
        &["--semantic", "quantum flux capacitors", "--root", root],
        cache.path(),
    );
    let second = run_in_cache(
        &searchctl(),
        &["--semantic", "kafka partitions replication", "--root", root],
        cache.path(),
    );
    assert_eq!(
        first.0, 0,
        "the first query must answer; stderr={}",
        first.2
    );
    assert_eq!(
        second.0, 0,
        "the second query must answer; stderr={}",
        second.2
    );
    assert!(
        first.1.contains("a.md"),
        "the first query must find its document; got {}",
        first.1
    );
    assert!(
        second.1.contains("b.md"),
        "the second query must find its document; got {}",
        second.1
    );
    assert_ne!(
        first.1, second.1,
        "two different questions must not have the same answer"
    );
}

#[test]
fn the_dense_arm_contributes_its_own_answer() {
    let dir = fixture_dir("hybrid2");
    std::fs::write(
        dir.path().join("a.md"),
        "the idmap config maps posix ids to AD SIDs\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("b.md"),
        "posix id mapping and the sasl server and the idmap\n",
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("hybrid2-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--hybrid", "sasl server posix mapping", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(out.contains("b.md"), "got {out}");
    assert!(
        out.contains("semantic"),
        "the dense arm must have run; got {out}"
    );
}

/// Build an `/ASCIIHexDecode` PDF so `marker` is absent from the raw bytes and requires the adapter.
fn pdf_with(marker: &str) -> Vec<u8> {
    pdf_with_lines(&[marker])
}

fn pdf_with_lines(lines: &[&str]) -> Vec<u8> {
    let mut content = String::from("BT /F1 12 Tf 14.4 TL ET\nBT 1 0 0 1 100 750 Tm ");
    for line in lines {
        content.push_str(&format!("({line}) Tj T* "));
    }
    content.push_str("ET\n");
    let mut hex = String::with_capacity(content.len() * 2 + 1);
    for b in content.bytes() {
        hex.push_str(&format!("{b:02X}"));
    }
    hex.push('>');

    let mut out: Vec<u8> = Vec::new();
    let mut offsets: Vec<usize> = Vec::new();
    let object = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]| {
        offsets.push(out.len());
        out.extend_from_slice(body);
    };

    out.extend_from_slice(b"%PDF-1.4\n");
    object(
        &mut out,
        &mut offsets,
        b"1 0 obj\n<< /F1 2 0 R >>\nendobj\n",
    );
    object(
        &mut out,
        &mut offsets,
        b"2 0 obj\n<< /BaseFont /Helvetica /Encoding /WinAnsiEncoding /Name /F1 /Subtype /Type1 /Type /Font >>\nendobj\n",
    );
    object(
        &mut out,
        &mut offsets,
        b"3 0 obj\n<< /Contents 4 0 R /MediaBox [ 0 0 595 842 ] /Parent 5 0 R /Resources << /Font 1 0 R >> /Type /Page >>\nendobj\n",
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Filter /ASCIIHexDecode /Length {} >>\nstream\n",
            hex.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(hex.as_bytes());
    out.extend_from_slice(b"\nendstream\nendobj\n");
    object(
        &mut out,
        &mut offsets,
        b"5 0 obj\n<< /Count 1 /Kids [ 3 0 R ] /Type /Pages >>\nendobj\n",
    );
    object(
        &mut out,
        &mut offsets,
        b"6 0 obj\n<< /Pages 5 0 R /Type /Catalog >>\nendobj\n",
    );

    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 6 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[test]
fn the_words_inside_a_pdf_are_searchable() {
    let dir = fixture_dir("pdf1");
    let marker = "the idmap config maps posix ids";
    let bytes = pdf_with(marker);
    assert!(
        !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
        "the marker is not in the raw bytes"
    );
    std::fs::write(dir.path().join("manual.pdf"), &bytes).unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("pdf1-cache");

    let (code, out, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the sync must succeed; stderr={err}");
    assert!(
        out.contains("indexed"),
        "the sync must say what it did; got {out}"
    );

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--lexical", "idmap posix", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(
        out.contains("manual.pdf"),
        "the PDF's words must be searchable; got {out}"
    );
}

#[test]
fn the_structured_queries_answer_the_three_predicates() {
    let dir = fixture_dir("kg1");
    std::fs::write(
        dir.path().join("lib.rs"),
        "use std::collections::HashMap;\n\nfn load_config() -> u8 { 1 }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("app.rs"),
        "use mylib::load_config;\n\nfn main() { let y = load_config(); }\n",
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("kg1-cache");
    let (code, _, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the sync must succeed; stderr={err}");

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--structured", "defines:load_config", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(out.contains("lib.rs"), "the owner must answer; got {out}");
    assert!(
        !out.contains("app.rs"),
        "the user must not answer; got {out}"
    );

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--structured", "references:load_config", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(out.contains("lib.rs"), "got {out}");
    assert!(
        out.contains("app.rs"),
        "the user must answer too; got {out}"
    );

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--structured", "imports:mylib", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(
        out.contains("app.rs"),
        "the importer must answer; got {out}"
    );
    assert!(
        !out.contains("lib.rs"),
        "the wrong file must not answer; got {out}"
    );
}

#[test]
fn an_unknown_predicate_is_refused() {
    let dir = fixture_dir("kg2");
    std::fs::write(dir.path().join("a.md"), "idmap maps posix ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("kg2-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, _, err) = run_in_cache(
        &searchctl(),
        &["--structured", "nonsense:thing", "--root", root],
        cache.path(),
    );
    assert_ne!(code, 0, "an unknown predicate must not answer");
    assert!(
        err.contains("nonsense"),
        "the error must name the predicate; got {err}"
    );
}

#[test]
fn the_knowledge_survives_a_sync_that_changed_nothing() {
    let dir = fixture_dir("kg3");
    std::fs::write(dir.path().join("lib.rs"), "fn load_config() -> u8 { 1 }\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("kg3-cache");

    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--structured", "defines:load_config", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(out.contains("lib.rs"), "got {out}");

    let (code, out, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the sync must succeed; stderr={err}");
    assert!(out.contains("unchanged"), "nothing changed; got {out}");

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--structured", "defines:load_config", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(
        out.contains("lib.rs"),
        "the knowledge must survive the sync; got {out}"
    );
}

#[test]
fn a_saved_search_is_saved_listed_and_run() {
    let dir = fixture_dir("saved1");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("saved1-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--save", "idmap", "idmap posix config", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the save must succeed; stderr={err}");
    assert!(out.contains("idmap"), "got {out}");

    let (code, out, err) = run_in_cache(&searchctl(), &["--saved", "--root", root], cache.path());
    assert_eq!(code, 0, "the list must succeed; stderr={err}");
    assert!(
        out.contains("idmap"),
        "the saved search must be listed; got {out}"
    );
    assert!(
        out.contains("idmap posix config"),
        "the list carries the query; got {out}"
    );

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--use", "idmap", "--lexical", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the saved search must run; stderr={err}");
    assert!(
        out.contains("a.md"),
        "the saved search must answer; got {out}"
    );
}

#[test]
fn the_local_history_is_opt_in() {
    let dir = fixture_dir("saved2");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("saved2-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root],
        cache.path(),
    );
    let (code, out, _) = run_in_cache(&searchctl(), &["--saved", "--root", root], cache.path());
    assert_eq!(code, 0, "the list must succeed");
    assert!(
        !out.contains("idmap"),
        "the query must not be remembered without the flag; got {out}"
    );

    run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root, "--history"],
        cache.path(),
    );
    let (code, out, _) = run_in_cache(&searchctl(), &["--saved", "--root", root], cache.path());
    assert_eq!(code, 0, "the list must succeed");
    assert!(
        out.contains("idmap"),
        "the query must be remembered with the flag; got {out}"
    );
}

#[test]
fn a_sealed_index_answers_only_with_its_key() {
    let dir = fixture_dir("sealed1");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("sealed1-cache");

    let (code, out, _) = run_in_cache(&searchctl(), &["key", "--root", root], cache.path());
    assert_eq!(code, 0, "the key status must answer");
    assert!(
        out.contains("not sealed"),
        "a fresh index is not sealed; got {out}"
    );

    // Uses OS keyring when available, falling back to PBKDF2 passphrase otherwise.
    let (code, out, err) =
        run_in_cache(&searchctl(), &["key", "init", "--root", root], cache.path());
    assert_eq!(code, 0, "the key must be created; stderr={err}");
    assert!(
        out.contains("PBKDF2") || out.contains("held by"),
        "the key says how it is held; got {out}"
    );

    let (code, out, _) = run_in_cache(&searchctl(), &["key", "--root", root], cache.path());
    assert_eq!(code, 0, "the key status must answer");
    assert!(out.contains("sealed"), "the index is sealed now; got {out}");
    let passphrase_route = out.contains("PBKDF2");

    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &["sync", "--root", root],
        cache.path(),
        &[("RGY_INDEX_PASSPHRASE", "the passphrase")],
    );
    assert_eq!(code, 0, "the sync must succeed; stderr={err}");
    assert!(out.contains("indexed"), "got {out}");

    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &["--lexical", "idmap", "--root", root],
        cache.path(),
        &[("RGY_INDEX_PASSPHRASE", "the passphrase")],
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(out.contains("a.md"), "got {out}");

    if passphrase_route {
        let (code, _, err) = run_in_cache(
            &searchctl(),
            &["--lexical", "idmap", "--root", root],
            cache.path(),
        );
        assert_ne!(code, 0, "the query must not answer without the passphrase");
        assert!(
            err.contains("PASSPHRASE"),
            "the error must say what is missing; got {err}"
        );

        let (code, _, err) = run_in_cache_with(
            &searchctl(),
            &["--lexical", "idmap", "--root", root],
            cache.path(),
            &[("RGY_INDEX_PASSPHRASE", "the wrong passphrase")],
        );
        assert_ne!(
            code, 0,
            "the query must not answer with the wrong passphrase"
        );
        assert!(
            err.contains("did not verify"),
            "the error must say the bytes did not verify; got {err}"
        );
    } else {
        // Keyring route authenticates via login session with no passphrase.
        let (code, out, err) = run_in_cache(
            &searchctl(),
            &["--lexical", "idmap", "--root", root],
            cache.path(),
        );
        assert_eq!(code, 0, "the query must answer; stderr={err}");
        assert!(out.contains("a.md"), "got {out}");
    }
}

#[test]
fn the_sealed_index_does_not_hold_the_text_on_the_disk() {
    let dir = fixture_dir("sealed2");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("sealed2-cache");
    run_in_cache_with(
        &searchctl(),
        &["key", "init", "--root", root],
        cache.path(),
        &[("RGY_INDEX_PASSPHRASE", "the passphrase")],
    );
    run_in_cache_with(
        &searchctl(),
        &["sync", "--root", root],
        cache.path(),
        &[("RGY_INDEX_PASSPHRASE", "the passphrase")],
    );

    let mut checked = 0usize;
    let mut stack = vec![cache.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                !bytes.windows(5).any(|w| w == b"idmap"),
                "the marker is in {}",
                path.display()
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "there were files to check");
}

/// A second index of the same user does not take the first one's key.
///
/// The kernel keeps one key of the product's per user, under one
/// description, and `key init` used to mint a fresh secret over it.
/// MEASURED on the CachyOS box on 2026-12-25: index A was sealed, synced
/// and answering; `key init` of index B, under another index root,
/// answered 0; and A's query answered `the sealed bytes did not verify`.
/// The second index names the key the kernel already holds now.
#[cfg(target_os = "linux")]
#[test]
fn a_second_index_does_not_take_the_first_ones_key() {
    let dir = fixture_dir("sealed3");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let first = fixture_dir("sealed3-cache");
    let second = fixture_dir("sealed3-other");

    let (code, _, err) = run_in_cache(&searchctl(), &["key", "init", "--root", root], first.path());
    assert_eq!(code, 0, "the first index's key is created; stderr={err}");
    let (code, _, err) = run_in_cache(&searchctl(), &["sync", "--root", root], first.path());
    assert_eq!(code, 0, "the sync must succeed; stderr={err}");
    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root],
        first.path(),
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(out.contains("a.md"), "got {out}");

    let (code, _, err) = run_in_cache(
        &searchctl(),
        &["key", "init", "--root", root],
        second.path(),
    );
    assert_eq!(code, 0, "the second index's key is created; stderr={err}");

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root],
        first.path(),
    );
    assert_eq!(
        code, 0,
        "the first index must still answer: the second took nothing from it; stderr={err}"
    );
    assert!(out.contains("a.md"), "got {out}");
}

/// A key the kernel lost is made again, and the index is built again.
///
/// The reboot's shape: the kernel's keyring is memory (`keyrings(7)`), so
/// the id a key file carries names nothing after the next boot, and the
/// reader used to be told `Required key not available` with no way back
/// — `key init` refused while the dead material sat there. The test
/// writes that state by hand, with a serial the kernel handed out to
/// nobody, because the key on the machine that runs the suite may be the
/// product's own.
#[cfg(target_os = "linux")]
#[test]
fn a_key_the_kernel_lost_is_made_again_and_the_index_is_built_again() {
    let dir = fixture_dir("sealed4");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("sealed4-cache");

    let (code, out, err) = run_in_cache(&searchctl(), &["key", "--root", root], cache.path());
    assert_eq!(code, 0, "the key status must answer; stderr={err}");
    assert!(
        out.contains("not sealed"),
        "a fresh index is not sealed; got {out}"
    );
    let (code, out, err) =
        run_in_cache(&searchctl(), &["key", "init", "--root", root], cache.path());
    assert_eq!(code, 0, "the key must be created; stderr={err}");
    assert!(out.contains("held by"), "the keyring route; got {out}");
    let (code, _, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the sync must succeed; stderr={err}");

    // The reboot.
    let file = cache.path().join("key.salt");
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[16..20].copy_from_slice(&i32::MAX.to_le_bytes());
    std::fs::write(&file, &bytes).unwrap();

    let (code, out, err) = run_in_cache(&searchctl(), &["key", "--root", root], cache.path());
    assert_eq!(code, 0, "the key status must answer; stderr={err}");
    assert!(
        out.contains("no longer holds") && out.contains("rgy key init"),
        "the status must say what became of the key and the way back; got {out}"
    );
    let (code, _, err) = run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root],
        cache.path(),
    );
    assert_ne!(code, 0, "a sealed index whose key is gone must not answer");
    assert!(
        err.contains("no longer holds") && err.contains("rgy key init"),
        "the error must say what became of the key and the way back; got {err}"
    );

    let (code, out, err) =
        run_in_cache(&searchctl(), &["key", "init", "--root", root], cache.path());
    assert_eq!(
        code, 0,
        "the key is made again over the dead material; stderr={err}"
    );
    assert!(
        out.contains("rgy sync"),
        "and the way on is said; got {out}"
    );
    let (code, _, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the index is built again; stderr={err}");
    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query answers again; stderr={err}");
    assert!(out.contains("a.md"), "got {out}");
}

#[test]
fn the_saved_searches_and_the_history_work_as_the_design_says() {
    let dir = fixture_dir("saved3");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("saved3-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["save", "idmap", "idmap", "posix", "config", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the save must succeed; stderr={err}");
    assert!(out.contains("idmap"), "got {out}");

    let (code, out, _) = run_in_cache(&searchctl(), &["saved", "--root", root], cache.path());
    assert_eq!(code, 0, "the list must succeed");
    assert!(out.contains("idmap posix config"), "got {out}");

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["saved", "run", "idmap", "--lexical", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the saved search must run; stderr={err}");
    assert!(out.contains("a.md"), "got {out}");

    let (code, _, err) = run_in_cache(
        &searchctl(),
        &["saved", "rm", "idmap", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the removal must succeed; stderr={err}");
    let (code, out, _) = run_in_cache(&searchctl(), &["saved", "--root", root], cache.path());
    assert_eq!(code, 0, "the list must succeed");
    assert!(!out.contains("idmap posix config"), "got {out}");

    run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root, "--history"],
        cache.path(),
    );
    let (code, out, _) = run_in_cache(&searchctl(), &["history", "--root", root], cache.path());
    assert_eq!(code, 0, "the history must answer");
    assert!(
        out.contains("idmap"),
        "the query must be remembered; got {out}"
    );

    let (code, _, err) = run_in_cache(
        &searchctl(),
        &["history", "--clear", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the clear must succeed; stderr={err}");
    let (code, out, _) = run_in_cache(&searchctl(), &["history", "--root", root], cache.path());
    assert_eq!(code, 0, "the history must answer");
    assert!(
        out.trim().is_empty(),
        "the history must be empty; got {out}"
    );
}

#[test]
fn a_model_is_installed_only_with_a_consent_for_its_digest() {
    let dir = fixture_dir("model1");
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("model1-cache");

    // Refuses without consent and displays the registry-pinned digest and URL.
    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["model", "install", "all-MiniLM-L6-v2", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the refusal is not a failure; stderr={err}");
    assert!(out.contains("not installed"), "got {out}");
    assert!(
        out.contains("all-MiniLM-L6-v2"),
        "the scope names the model; got {out}"
    );
    assert!(
        out.contains("6fd5d72fe4589f189f8ebc006442dbb529bb7ce38f8082112682524616046452"),
        "the scope names the pinned digest; got {out}"
    );
    assert!(
        out.contains("https://"),
        "the scope names where the bytes come from; got {out}"
    );

    let (code, out, _) = run_in_cache(&searchctl(), &["model", "--root", root], cache.path());
    assert_eq!(code, 0, "the list must succeed");
    assert!(out.contains("no model"), "got {out}");

    // `--yes` alone still requires `--allow-network`.
    let (code, _, err) = run_in_cache(
        &searchctl(),
        &[
            "model",
            "install",
            "all-MiniLM-L6-v2",
            "--yes",
            "--root",
            root,
        ],
        cache.path(),
    );
    assert_ne!(
        code, 0,
        "the download must not happen without the network consent"
    );
    assert!(
        err.contains("--allow-network"),
        "the error must say what is missing; got {err}"
    );

    let (code, _, err) = run_in_cache(
        &searchctl(),
        &[
            "model",
            "install",
            "some/model-nobody-pinned",
            "--yes",
            "--allow-network",
            "--root",
            root,
        ],
        cache.path(),
    );
    assert_ne!(code, 0, "an unpinned model must not install");
    assert!(
        err.contains("known to this build"),
        "the error must say why; got {err}"
    );
}

#[test]
fn the_exchange_adopts_a_peers_documents() {
    let peer = fixture_dir("exchange-peer");
    std::fs::write(
        peer.path().join("notes.md"),
        "the idmap config maps posix ids\n",
    )
    .unwrap();
    let peer_root = peer.path().to_str().unwrap();
    let peer_cache = fixture_dir("exchange-peer-cache");
    let bundle = peer.path().join("exchange.bundle");
    let bundle_path = bundle.to_str().unwrap();

    run_in_cache_with(
        &searchctl(),
        &["sync", "--root", peer_root],
        peer_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );

    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &["sync", "export", "--file", bundle_path, "--root", peer_root],
        peer_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );
    assert_eq!(code, 0, "the refusal is not a failure; stderr={err}");
    assert!(out.contains("not written"), "got {out}");
    assert!(!bundle.exists(), "the bundle must not be written");

    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &[
            "sync",
            "export",
            "--file",
            bundle_path,
            "--root",
            peer_root,
            "--allow-share",
        ],
        peer_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );
    assert_eq!(code, 0, "the export must succeed; stderr={err}");
    assert!(out.contains("wrote"), "got {out}");
    assert!(bundle.exists(), "the bundle must be written");

    let bytes = std::fs::read(&bundle).unwrap();
    assert!(
        !bytes.windows(5).any(|w| w == b"idmap"),
        "the text is in the bundle's bytes"
    );

    let local = fixture_dir("exchange-local");
    let local_root = local.path().to_str().unwrap();
    let local_cache = fixture_dir("exchange-local-cache");

    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &[
            "sync",
            "import",
            "--file",
            bundle_path,
            "--root",
            local_root,
        ],
        local_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );
    assert_eq!(code, 0, "the refusal is not a failure; stderr={err}");
    assert!(out.contains("not imported"), "got {out}");

    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &[
            "sync",
            "import",
            "--file",
            bundle_path,
            "--root",
            local_root,
            "--allow-share",
        ],
        local_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );
    assert_eq!(code, 0, "the import must succeed; stderr={err}");
    assert!(out.contains("imported"), "got {out}");

    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &["--lexical", "idmap", "--root", local_root],
        local_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(
        out.contains("notes.md"),
        "the peer's file must answer; got {out}"
    );

    let (code, _, err) = run_in_cache_with(
        &searchctl(),
        &[
            "sync",
            "import",
            "--file",
            bundle_path,
            "--root",
            local_root,
            "--allow-share",
        ],
        local_cache.path(),
        &[("RGY_SYNC_SECRET", "the wrong secret")],
    );
    assert_ne!(code, 0, "the wrong secret must not import");
    assert!(
        err.contains("not readable"),
        "the error must say the bundle is not readable; got {err}"
    );
}

#[test]
fn the_exchange_travels_over_the_socket() {
    let peer = fixture_dir("lan-peer");
    std::fs::write(
        peer.path().join("notes.md"),
        "the idmap config maps posix ids\n",
    )
    .unwrap();
    let peer_root = peer.path().to_str().unwrap();
    let peer_cache = fixture_dir("lan-peer-cache");

    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &["sync", "serve", "--root", peer_root],
        peer_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );
    assert_eq!(code, 0, "the refusal is not a failure; stderr={err}");
    assert!(out.contains("not serving"), "got {out}");
    assert!(
        out.contains("--allow-network"),
        "the refusal must say how to consent; got {out}"
    );

    let local = fixture_dir("lan-local");
    let local_root = local.path().to_str().unwrap();
    let local_cache = fixture_dir("lan-local-cache");
    let (code, out, _) = run_in_cache_with(
        &searchctl(),
        &["sync", "pull", "--root", local_root],
        local_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );
    assert_eq!(code, 0, "the refusal is not a failure");
    assert!(out.contains("not fetching"), "got {out}");

    run_in_cache_with(
        &searchctl(),
        &["sync", "--root", peer_root],
        peer_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );

    let port = 20_000 + (std::process::id() % 20_000);
    let address = format!("127.0.0.1:{port}");
    let mut server = std::process::Command::new(searchctl())
        .args([
            "sync",
            "serve",
            "--root",
            peer_root,
            "--allow-network",
            "--address",
            &address,
        ])
        .env("RGY_INDEX_DIR", peer_cache.path())
        .env("RGY_SYNC_SECRET", "the shared secret")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the peer starts serving");

    let mut bound = false;
    for _ in 0..50 {
        if std::net::TcpStream::connect(&address).is_ok() {
            bound = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(bound, "the peer never began serving on {address}");

    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &[
            "sync",
            "pull",
            "--root",
            local_root,
            "--allow-network",
            "--address",
            &address,
        ],
        local_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );
    let _ = server.kill();
    let _ = server.wait();
    assert_eq!(code, 0, "the pull must succeed; stderr={err}");
    assert!(out.contains("imported"), "got {out}");

    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &["--lexical", "idmap", "--root", local_root],
        local_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(
        out.contains("notes.md"),
        "the peer's file must answer; got {out}"
    );
    assert!(
        out.contains(':'),
        "the path must say which peer it came from; got {out}"
    );
}

// --- walk-style name queries ----------------------------------------------

#[test]
fn walk_query_matches_expected_paths() {
    let dir = fixture_dir("walk");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, out, _) = run(&searchctl(), &["--root", root, "hello"]);
    assert_eq!(code, 0, "hello must match; stdout={out}");
    assert!(out.contains("hello.txt"), "got {out}");

    // bare token also hits the nested path
    let (code, out, _) = run(&searchctl(), &["--root", root, "util"]);
    assert_eq!(code, 0, "util must match; stdout={out}");
    assert!(out.contains("util.rs"), "got {out}");
}

#[test]
fn ext_filter_narrows_hits() {
    let dir = fixture_dir("ext");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    // `alpha` matches alpha.md and alpha.txt; ext:md keeps only one
    let (code, out, _) = run(&searchctl(), &["--root", root, "alpha"]);
    assert_eq!(code, 0, "alpha must match both stems; stdout={out}");
    assert!(
        out.contains("alpha.md") && out.contains("alpha.txt"),
        "got {out}"
    );

    let (code, out, _) = run(&searchctl(), &["--root", root, "alpha", "ext:md"]);
    assert_eq!(code, 0, "alpha ext:md must match; stdout={out}");
    assert!(out.contains("alpha.md"), "got {out}");
    assert!(
        !out.contains("alpha.txt"),
        "ext:md must drop the .txt hit: {out}"
    );
}

#[test]
fn no_match_exits_one() {
    let dir = fixture_dir("nomatch");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, out, err) = run(&searchctl(), &["--root", root, "qqqzzznotfoundanywhere"]);
    assert_eq!(code, 1, "no-match must exit 1; stdout={out} stderr={err}");
    assert!(
        out.is_empty(),
        "no-match must print nothing on stdout: {out}"
    );
}

#[test]
fn empty_tree_exits_one() {
    let dir = fixture_dir("empty");
    // deliberately no files
    let root = dir.to_str().unwrap();

    let (code, out, _) = run(&searchctl(), &["--root", root, "hello"]);
    assert_eq!(code, 1, "empty tree must exit 1; stdout={out}");
}

/// Regression: missing root previously panicked in `Index::build` (`NONE = u32::MAX`); synthetic root gives count 1.
#[test]
fn a_root_that_lists_nothing_answers_rather_than_crashing() {
    let missing = fixture_dir("absent-root").join("no-such-dir");
    let root = missing.to_str().unwrap();
    assert!(!missing.exists(), "the fixture root must not exist");

    let (code, _, err) = run(&searchctl(), &["--root", root, "hello"]);
    assert_eq!(
        code, 1,
        "an unlistable root is an empty tree, not a failure; stderr={err}"
    );
    assert!(
        !err.contains("panicked"),
        "the CLI must not panic; stderr={err}"
    );

    let (code, _, err) = run(
        &searchctl(),
        &["--root", root, "--reindex", "--explain", "hello"],
    );
    assert_eq!(code, 1, "stderr={err}");
    assert!(
        err.contains("indexed 1 entry "),
        "expected the root-only index; stderr={err}"
    );
    assert!(
        !err.contains("indexed 1 entries"),
        "the count is said in its own number; stderr={err}"
    );
    assert!(
        !err.contains("panicked"),
        "the CLI must not panic; stderr={err}"
    );
}

// --- fail-closed query parsing --------------------------------------------

#[test]
fn unknown_type_fails_closed_with_warning() {
    let dir = fixture_dir("badtype");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    // `hello` alone would match; `type:banana` must poison the alternative
    let (code, out, err) = run(&searchctl(), &["--root", root, "hello", "type:banana"]);
    assert_eq!(
        code, 1,
        "unknown type must fail closed (exit 1); stdout={out}"
    );
    assert!(out.is_empty(), "fail-closed must yield no hits: {out}");
    assert!(
        err.contains("warning:") && err.to_lowercase().contains("type"),
        "stderr must carry a warning about the unknown type; got {err}"
    );
}

// --- --json and --limit ----------------------------------------------------

#[test]
fn json_emits_one_object_per_hit_with_path_and_score() {
    let dir = fixture_dir("json");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, out, _) = run(&searchctl(), &["--root", root, "--json", "hello"]);
    assert_eq!(code, 0, "must match; stdout={out}");

    let lines: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "one object per hit; got {out}");
    let line = lines[0];
    assert!(
        line.starts_with('{') && line.ends_with('}'),
        "each hit is one JSON object: {line}"
    );
    assert!(line.contains("\"path\":"), "documented field path: {line}");
    assert!(
        line.contains("\"score\":"),
        "documented field score: {line}"
    );
    assert!(line.contains("hello.txt"), "path must name the hit: {line}");
}

#[test]
fn limit_caps_hits() {
    let dir = fixture_dir("limit");
    for i in 1..=5 {
        std::fs::write(dir.join(format!("limitprobe{i}.txt")), "x\n").unwrap();
    }
    let root = dir.to_str().unwrap();

    let (code, out, _) = run(
        &searchctl(),
        &["--root", root, "--limit", "2", "^limitprobe"],
    );
    assert_eq!(code, 0, "must match; stdout={out}");
    let hits = out.lines().filter(|l| !l.trim().is_empty()).count();
    assert_eq!(hits, 2, "--limit 2 must cap the output; got {out}");

    let (code, out, _) = run(
        &searchctl(),
        &["--root", root, "--limit", "50", "^limitprobe"],
    );
    assert_eq!(code, 0);
    let hits = out.lines().filter(|l| !l.trim().is_empty()).count();
    assert_eq!(hits, 5, "no cap below the corpus; got {out}");
}

#[test]
fn limit_caps_pdf_content_matching_lines() {
    let dir = fixture_dir("limit-pdf-content");
    std::fs::write(
        dir.join("multi.pdf"),
        pdf_with_lines(&[
            "needle line 1",
            "needle line 2",
            "needle line 3",
            "needle line 4",
            "needle line 5",
        ]),
    )
    .unwrap();
    let root = dir.to_str().unwrap();

    // Single PDF with 5 matching lines: --limit 2 caps total matching lines to 2.
    let (code, out, err) = run(
        &searchctl(),
        &["--root", root, "--limit", "2", "ext:pdf grep:needle"],
    );
    assert_eq!(code, 0, "single PDF query must succeed; stderr={err}");
    let lines: Vec<_> = out.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 2, "expected 2 lines; got {out}");

    // --json mode with --limit 2 also emits 2 matching lines.
    let (code, out, err) = run(
        &searchctl(),
        &[
            "--root",
            root,
            "--limit",
            "2",
            "--json",
            "ext:pdf grep:needle",
        ],
    );
    assert_eq!(code, 0, "JSON PDF query must succeed; stderr={err}");
    let lines: Vec<_> = out.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 2, "expected 2 JSON lines; got {out}");

    // Two PDFs with 3+ matching lines each: --limit 2 caps total lines across files to 2.
    std::fs::write(
        dir.join("second.pdf"),
        pdf_with_lines(&["needle second 1", "needle second 2", "needle second 3"]),
    )
    .unwrap();
    let (code, out, err) = run(
        &searchctl(),
        &["--root", root, "--limit", "2", "ext:pdf grep:needle"],
    );
    assert_eq!(code, 0, "multi-PDF query must succeed; stderr={err}");
    let lines: Vec<_> = out.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(
        lines.len(),
        2,
        "expected 2 lines across two PDFs; got {out}"
    );

    // Daemon route also caps total matching lines to 2.
    let daemon = harness::registered(&dir);
    let (code, out, err) = ask(
        &["--daemon", "--limit", "2", "ext:pdf grep:needle"],
        &daemon.env,
    );
    assert_eq!(
        code, 0,
        "daemon PDF query must succeed; stdout={out} stderr={err}"
    );
    let lines: Vec<_> = out.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(
        lines.len(),
        2,
        "expected 2 lines from daemon route; got {out}"
    );
}

// --- content search --------------------------------------------------------

#[test]
fn grep_finds_known_string_in_fixture() {
    let dir = fixture_dir("grep");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, out, _) = run(&searchctl(), &["--root", root, "grep:needle"]);
    assert_eq!(code, 0, "grep:needle must match; stdout={out}");
    assert!(out.contains("hello.txt"), "got {out}");
    assert!(out.contains("needle"), "rg-style path:line:text; got {out}");
    // the nested source file also holds the string
    assert!(out.contains("main.rs"), "got {out}");
}

#[test]
fn grep_no_match_exits_one() {
    let dir = fixture_dir("grepmiss");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, out, _) = run(&searchctl(), &["--root", root, "grep:qqqzzznotfound"]);
    assert_eq!(code, 1, "grep miss must exit 1; stdout={out}");
}

/// Refused patterns emit a warning and exit 1 (matching daemon route; 2 is usage error).
#[test]
fn a_refused_pattern_is_a_warning_and_not_an_error() {
    let dir = fixture_dir("refused");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, out, err) = run(&searchctl(), &["--root", root, "regex:["]);
    assert_eq!(code, 1, "a refused pattern is exit 1; stdout={out}");
    assert!(out.is_empty(), "a refused pattern matches nothing: {out}");
    assert!(
        err.contains("warning:") && err.contains('['),
        "the refusal says which pattern it was: {err}"
    );
}

#[test]
fn a_refused_pattern_counts_as_a_warning_too() {
    let dir = fixture_dir("refusedcount");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, out, err) = run(&searchctl(), &["--root", root, "--count", "regex:["]);
    assert_eq!(code, 1, "a refused pattern is exit 1; stdout={out}");
    assert!(
        err.contains("warning:"),
        "the refusal is said out loud: {err}"
    );
}

// --- genuinely bad invocations → exit 2 ------------------------------------

#[test]
fn missing_query_exits_two() {
    let (code, _, err) = run(&searchctl(), &[]);
    assert_eq!(code, 2, "no query is usage error; stderr={err}");
    assert!(err.contains("searchctl"), "usage goes to stderr; got {err}");
}

#[test]
fn unknown_option_exits_two() {
    let (code, _, err) = run(&searchctl(), &["--bogus", "hello"]);
    assert_eq!(code, 2, "unknown option must exit 2; stderr={err}");
    assert!(err.contains("unknown option"), "got {err}");
}

/// `-h`/`--help` prints usage to stdout and exits 0 (rg convention); missing query exits 2.
#[test]
fn asking_for_help_is_not_an_error() {
    for flag in ["-h", "--help"] {
        let (code, out, err) = run(&searchctl(), &[flag]);
        assert_eq!(code, 0, "{flag} must exit 0, not 2; stderr={err}");
        assert!(
            out.contains("searchctl"),
            "{flag} printed no usage; stdout={out}"
        );
    }
    let (code, _, err) = run(&searchctl(), &[]);
    assert_eq!(code, 2, "a missing query must exit 2; stderr={err}");
}

#[test]
fn bad_limit_value_exits_two() {
    let dir = fixture_dir("badlimit");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, _, err) = run(&searchctl(), &["--root", root, "--limit", "abc", "hello"]);
    assert_eq!(code, 2, "non-numeric --limit must exit 2; stderr={err}");
}

#[test]
fn missing_root_value_exits_two() {
    let (code, _, _) = run(&searchctl(), &["--root"]);
    assert_eq!(code, 2, "--root without a value must exit 2");
}

// --- --explain -------------------------------------------------------------

#[test]
fn explain_reports_the_plan_that_ran() {
    let dir = fixture_dir("explain");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, out, err) = run(&searchctl(), &["--root", root, "--explain", "hello"]);
    assert_eq!(code, 0, "must match; stdout={out}");
    let plan_line = err
        .lines()
        .find(|l| l.contains("plan="))
        .unwrap_or_else(|| panic!("no plan line in stderr; got {err}"));
    // Split on tab boundary because the plan line also contains match count and decline notes.
    let plan = plan_line
        .split_once("plan=")
        .expect("plan=")
        .1
        .split('\t')
        .next()
        .expect("plan field")
        .trim();
    assert!(
        !plan.is_empty() && plan != "none",
        "a real query must report a real plan; got {plan_line}"
    );
    // And the plan must name something the engine actually has.
    assert!(
        [
            "ranked",
            "ranked (tentative)",
            "driven",
            "selective",
            "full"
        ]
        .contains(&plan),
        "unknown plan name {plan:?} in {plan_line}"
    );
}

#[test]
fn explain_reports_fail_closed_rather_than_a_scan_plan() {
    let dir = fixture_dir("explained");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    // `hello` alone would match; the bad type must be reported as what happened, not silently attributed to a scan path.
    let (code, _, err) = run(
        &searchctl(),
        &["--root", root, "--explain", "hello", "type:banana"],
    );
    assert_eq!(code, 1, "fail-closed must exit 1; stderr={err}");
    assert!(
        err.contains("plan=fail-closed"),
        "a poisoned alternative must report fail-closed; got {err}"
    );
}

// --- --count ---------------------------------------------------------------

#[test]
fn count_reports_matches_beyond_the_hit_limit() {
    let dir = fixture_dir("count");
    text_tree(&dir);
    // More files than the interactive hit limit, so a `--count` that inherited the limit would print the limit instead of the truth.
    for i in 0..200 {
        std::fs::write(dir.join(format!("cntprobe{i:04}.txt")), "x\n").unwrap();
    }
    let root = dir.to_str().unwrap();

    let (code, out, err) = run(&searchctl(), &["--root", root, "--count", "cntprobe"]);
    assert_eq!(code, 0, "must find matches; stderr={err}");
    let n: usize = out.trim().parse().expect("count is a number");
    assert_eq!(
        n, 200,
        "200 probes must be counted, not the 50-hit limit; got {out}"
    );

    // And it must agree with what a full search of the same query returns.
    let (_, full, _) = run(
        &searchctl(),
        &["--root", root, "--limit", "5000", "cntprobe"],
    );
    assert_eq!(
        full.lines().filter(|l| !l.trim().is_empty()).count(),
        n,
        "count and search disagree"
    );
}

#[test]
fn count_of_alternates_does_not_double_count() {
    let dir = fixture_dir("countalts");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    // `alpha` is matched by both alternatives; it must be counted once.
    let (code, out, err) = run(&searchctl(), &["--root", root, "--count", "alpha|alpha"]);
    assert_eq!(code, 0, "must match; stderr={err}");
    let union: usize = out.trim().parse().expect("count is a number");
    let (_, single, _) = run(&searchctl(), &["--root", root, "--count", "alpha"]);
    let one: usize = single.trim().parse().expect("count is a number");
    assert_eq!(
        union, one,
        "identical alternatives must not double count; {out} vs {single}"
    );
}

/// `--explain` match total must report the deduplicated union of `|` alternatives.
#[test]
fn explain_total_agrees_with_the_count_it_prints() {
    let dir = fixture_dir("explainalts");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, _, err) = run(&searchctl(), &["--root", root, "--explain", "alpha|alpha"]);
    assert_eq!(code, 0, "must match; stderr={err}");
    let header = err
        .lines()
        .find(|l| l.contains("indexed") && l.contains("matches"))
        .unwrap_or_else(|| panic!("no header in stderr; got {err}"));
    // Header format: "{n} {entry|entries} indexed, {total} matches".
    let total: usize = header
        .split("matches")
        .next()
        .expect("the header names a match count")
        .split_whitespace()
        .last()
        .and_then(|w| w.trim_end_matches(',').parse().ok())
        .expect("a number of matches in the header");

    let (_, counted, _) = run(&searchctl(), &["--root", root, "--count", "alpha|alpha"]);
    let want: usize = counted.trim().parse().expect("count is a number");
    assert_eq!(
        total, want,
        "--explain said {total} matches but --count says {want}; header={header}"
    );
}

/// `--count` on content queries must bypass the 5-per-file preview cap and 250 ms budget.
#[test]
fn content_count_is_the_true_count_not_a_preview() {
    let dir = fixture_dir("grepcount");
    text_tree(&dir);
    std::fs::write(dir.join("many.txt"), "needle\n".repeat(40)).unwrap();

    let (code, out, err) = run(
        &searchctl(),
        &["--root", dir.to_str().unwrap(), "--count", "grep:needle"],
    );
    assert_eq!(code, 0, "must match; stderr={err}");
    let n: usize = out
        .trim()
        .parse()
        .expect("a number, not the matching lines");
    // 40 in many.txt, 1 in hello.txt, 1 in src/main.rs.
    assert_eq!(n, 42, "--count must count every matching line; got {out}");

    // Retry because preview keeps the 250 ms wall-clock budget and can hit it under parallel load.
    for attempt in 1..=3 {
        let (code, shown, err) = run(
            &searchctl(),
            &["--root", dir.to_str().unwrap(), "grep:needle"],
        );
        if code == 0 {
            assert!(
                shown.lines().count() < n,
                "the preview must stay a preview; it printed every match"
            );
            return;
        }
        assert!(
            err.contains("ran out of its time budget"),
            "the preview must answer; code={code} stderr={err}"
        );
        if attempt == 3 {
            panic!("the preview never got a quiet machine: {err}");
        }
    }
}

#[test]
fn count_with_no_match_exits_one() {
    let dir = fixture_dir("countmiss");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, out, err) = run(&searchctl(), &["--root", root, "--count", "zzzznomatch"]);
    assert_eq!(code, 1, "no match must exit 1; stdout={out} stderr={err}");
    assert!(out.trim().is_empty(), "no match prints nothing; got {out}");
}

// --- index reuse -----------------------------------------------------------

#[test]
fn a_second_run_reuses_the_saved_index() {
    let dir = fixture_dir("reuse");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let idx_path = dir.join("saved.idx");
    let idx = idx_path.to_str().unwrap();

    let (code, out, err) = run(&searchctl(), &["--root", root, "--index", idx, "hello"]);
    assert_eq!(code, 0, "first run must match; stdout={out} stderr={err}");
    assert!(
        err.contains("indexed"),
        "first run must report building: {err}"
    );
    assert!(idx_path.exists(), "the index must be written to disk");

    let (code, out, err) = run(&searchctl(), &["--root", root, "--index", idx, "hello"]);
    assert_eq!(code, 0, "second run must match; stdout={out} stderr={err}");
    assert!(
        err.contains("reusing"),
        "second run must report reuse: {err}"
    );
    assert!(out.contains("hello.txt"), "reuse must still answer: {out}");
}

#[test]
fn reindex_forces_a_rebuild() {
    let dir = fixture_dir("reindex");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let idx = dir.join("saved.idx");
    let idx = idx.to_str().unwrap();

    run(&searchctl(), &["--root", root, "--index", idx, "hello"]);
    let (code, _, err) = run(
        &searchctl(),
        &["--root", root, "--index", idx, "--reindex", "hello"],
    );
    assert_eq!(
        code, 0,
        "must still match after a forced rebuild; stderr={err}"
    );
    assert!(err.contains("indexed"), "--reindex must rebuild: {err}");
    assert!(!err.contains("reusing"), "--reindex must not reuse: {err}");
}

#[test]
fn an_index_built_for_another_tree_is_refused() {
    let a = fixture_dir("ownera");
    let b = fixture_dir("ownerb");
    text_tree(&a);
    text_tree(&b);
    let idx = a.join("shared.idx");
    let idx_s = idx.to_str().unwrap();

    let (code, _, err) = run(
        &searchctl(),
        &["--root", a.to_str().unwrap(), "--index", idx_s, "hello"],
    );
    assert_eq!(code, 0, "first tree must match; stderr={err}");

    // Same index file, different tree: must rebuild rather than answer with paths from the other root.
    let (code, out, err) = run(
        &searchctl(),
        &["--root", b.to_str().unwrap(), "--index", idx_s, "hello"],
    );
    assert_eq!(
        code, 0,
        "second tree must still match its own files; stderr={err}"
    );
    assert!(
        err.contains("rebuilding") && err.contains("built for"),
        "must say why it refused the other tree's index; stderr={err}"
    );
    assert!(
        out.contains(b.to_str().unwrap()) || out.contains("hello.txt"),
        "hits must come from the requested tree; got {out}"
    );
    assert!(
        !out.contains(a.to_str().unwrap()),
        "no path from the other tree may leak into results; got {out}"
    );
}

// --- console encoding --------------------------------------------------------

#[test]
fn a_redirected_stdout_keeps_the_utf8_bytes() {
    let dir = fixture_dir("utf8");
    let name = "ação-nota.txt";
    std::fs::write(dir.join(name), "needle\n").unwrap();
    let root = dir.to_str().unwrap();

    let (code, out, err) = run(&searchctl(), &["--root", root, "nota"]);
    assert_eq!(code, 0, "the name must match; stdout={out} stderr={err}");
    assert!(
        out.contains(name),
        "the name must reach the pipe as UTF-8: {out}"
    );
    assert!(
        !out.contains('?'),
        "the accent must not become a question mark: {out}"
    );
}

#[test]
fn a_redirected_stdout_keeps_the_utf8_bytes_in_json() {
    let dir = fixture_dir("utf8json");
    let name = "ação-nota.txt";
    std::fs::write(dir.join(name), "needle\n").unwrap();
    let root = dir.to_str().unwrap();

    let (code, out, err) = run(&searchctl(), &["--root", root, "--json", "nota"]);
    assert_eq!(code, 0, "stdout={out} stderr={err}");
    assert!(
        out.contains(name),
        "the JSON must carry the name as UTF-8: {out}"
    );
}

#[test]
fn the_clis_json_answer_is_the_golden_document() {
    let dir = fixture_dir("golden");
    std::fs::write(dir.join("idmap.md"), "idmap maps POSIX ids\n").unwrap();
    std::fs::write(
        dir.join("kafka.md"),
        "kafka partitions replicate messages\n",
    )
    .unwrap();
    let root = dir.to_str().unwrap();
    let cache = fixture_dir("golden-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--lexical", "idmap", "--root", root, "--json"],
        cache.path(),
    );
    assert_eq!(code, 0, "stdout={out} stderr={err}");

    let set = rgy_proto::parse_result_set_checked(&out).unwrap_or_else(|e| {
        panic!("the CLI's answer must be the golden document the protocol crate parses: {e}\n{out}")
    });
    assert_eq!(
        set.schema, "rgy.result.v1",
        "the schema name is the contract"
    );
    assert_eq!(set.total, 1, "one document matched; {out}");
    assert_eq!(set.results.len(), 1, "one result; {out}");
    let hit = &set.results[0];
    assert_eq!(hit.rank, 1, "the first result is rank one");
    assert!(
        hit.path.ends_with("idmap.md"),
        "the result names the document that matched; {:?}",
        hit.path
    );
    assert!(hit.score > 0.0, "a matched document has a score; {out}");
}

// --- the resident retrieval -------------------------------------------------

#[test]
fn the_resident_server_answers_every_question_from_one_process() {
    use std::io::BufRead;
    use std::io::Write;

    let dir = fixture_dir("serve");
    std::fs::write(dir.path().join("idmap.md"), "idmap maps POSIX ids\n").unwrap();
    std::fs::write(
        dir.path().join("kafka.md"),
        "kafka partitions replicate messages\n",
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("serve-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let mut child = std::process::Command::new(searchctl())
        .args([
            "serve",
            "--root",
            root,
            "--index",
            cache.path().to_str().unwrap(),
            "--lexical",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the resident server starts");
    let mut stdin = child.stdin.take().expect("the server reads");
    let mut stdout = std::io::BufReader::new(child.stdout.take().expect("the server writes"));

    let mut ask = |stdin: &mut std::process::ChildStdin, q: &str| -> String {
        let request =
            format!("{{\"op\":\"retrieve\",\"q\":\"{q}\",\"mode\":\"lexical\",\"limit\":5}}");
        stdin
            .write_all(request.as_bytes())
            .expect("the request is written");
        stdin.write_all(b"\n").expect("the request is written");
        stdin.flush().expect("the request is written");
        let mut line = String::new();
        stdout.read_line(&mut line).expect("the answer is read");
        line.trim().to_string()
    };

    let first = ask(&mut stdin, "idmap");
    let second = ask(&mut stdin, "kafka");

    let first_set = rgy_proto::parse_result_set_checked(&first)
        .unwrap_or_else(|e| panic!("the answer must be the golden document: {e}\n{first}"));
    let second_set = rgy_proto::parse_result_set_checked(&second)
        .unwrap_or_else(|e| panic!("the answer must be the golden document: {e}\n{second}"));
    assert!(
        first_set.results[0].path.ends_with("idmap.md"),
        "the first question answers with its document; {:?}",
        first_set.results[0].path
    );
    assert!(
        second_set.results[0].path.ends_with("kafka.md"),
        "the second question answers with ITS document; {:?}",
        second_set.results[0].path
    );

    let third = ask(&mut stdin, "idmap");
    assert!(
        third.contains("idmap.md"),
        "the server is still answering; {third}"
    );

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn the_resident_server_refuses_a_mode_it_does_not_answer_in() {
    use std::io::BufRead;
    use std::io::Write;

    let dir = fixture_dir("servemode");
    std::fs::write(dir.path().join("idmap.md"), "idmap maps POSIX ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("servemode-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let mut child = std::process::Command::new(searchctl())
        .args([
            "serve",
            "--root",
            root,
            "--index",
            cache.path().to_str().unwrap(),
            "--lexical",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the resident server starts");
    let mut stdin = child.stdin.take().expect("the server reads");
    let mut stdout = std::io::BufReader::new(child.stdout.take().expect("the server writes"));

    stdin
        .write_all(br#"{"op":"retrieve","q":"idmap","mode":"hybrid","limit":5}"#)
        .expect("the request is written");
    stdin.write_all(b"\n").expect("the request is written");
    stdin.flush().expect("the request is written");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("the answer is read");

    assert!(
        line.contains("\"op\":\"error\""),
        "the refusal is the protocol's error; {line}"
    );
    assert!(
        line.contains("lexical"),
        "the refusal names the mode this server answers in; {line}"
    );

    drop(stdin);
    let _ = child.wait();
}

/// Regression: status must format `last full scan` as UTC timestamp, not raw epoch `0`.
#[test]
fn the_status_says_when_the_tree_was_last_walked() {
    let dir = fixture_dir("statuswhen");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("statuswhen-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &[
            "status",
            "--root",
            root,
            "--index",
            cache.path().to_str().unwrap(),
        ],
        cache.path(),
    );
    assert_eq!(code, 0, "the status must answer; stderr={err}");
    let line = out
        .lines()
        .find(|l| l.starts_with("last full scan:"))
        .unwrap_or_else(|| panic!("the status must say when the tree was walked; {out}"));
    assert!(
        line.contains("UTC"),
        "the time must be spelled, not a raw epoch; {line}"
    );
    assert!(
        !line.trim_end().ends_with("0"),
        "a bare number is not a time; {line}"
    );
}

/// Regression: status must report the model recorded in the manifest, not the active embedder's.
#[test]
fn the_status_names_the_model_that_made_the_index() {
    let dir = fixture_dir("statusmodel");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("statusmodel-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &[
            "status",
            "--root",
            root,
            "--index",
            cache.path().to_str().unwrap(),
            "--json",
        ],
        cache.path(),
    );
    assert_eq!(code, 0, "the status must answer; stderr={err}");
    assert!(
        out.contains("\"model\":\"rgy-hash-v1\""),
        "the built-in model is the one that made the index; {out}"
    );
}

#[test]
fn the_status_carries_the_daemons_line() {
    let dir = fixture_dir("statusdaemon");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("statusdaemon-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &[
            "status",
            "--root",
            root,
            "--index",
            cache.path().to_str().unwrap(),
        ],
        cache.path(),
    );
    assert_eq!(code, 0, "the status must answer; stderr={err}");
    assert!(
        out.contains("daemon:"),
        "the status must carry the daemon's line; {out}"
    );

    let (code, out, err) = run_in_cache(
        &searchctl(),
        &[
            "status",
            "--root",
            root,
            "--index",
            cache.path().to_str().unwrap(),
            "--json",
        ],
        cache.path(),
    );
    assert_eq!(code, 0, "the status must answer; stderr={err}");
    assert!(
        out.contains("\"daemon\":"),
        "the JSON must carry the daemon's state; {out}"
    );
}

/// Regression: re-indexing every document previously left the compacted dense graph without edges.
#[test]
fn the_dense_arm_survives_a_whole_tree_reindex() {
    let dir = fixture_dir("densecarry");
    let root = dir.path().to_str().unwrap();
    for i in 0..24 {
        std::fs::write(
            dir.path().join(format!("doc{i:02}.md")),
            format!("document {i} discusses flux capacitors and kubernetes ingress controllers\n"),
        )
        .unwrap();
    }
    let cache = fixture_dir("densecarry-cache");
    let index = cache.path().join("idx");
    let index_arg = index.to_str().unwrap();

    let dense_total = |root: &str, index: &str| -> usize {
        let (code, out, err) = run_in_cache(
            &searchctl(),
            &[
                "--semantic",
                "flux capacitors",
                "--root",
                root,
                "--index",
                index,
                "--json",
            ],
            cache.path(),
        );
        assert_eq!(code, 0, "the dense query must answer; stderr={err}");
        let set = rgy_proto::parse_result_set_checked(&out)
            .unwrap_or_else(|e| panic!("the answer must be the golden document: {e}\n{out}"));
        set.total
    };

    run_in_cache(
        &searchctl(),
        &["sync", "--root", root, "--index", index_arg],
        cache.path(),
    );
    let first = dense_total(root, index_arg);
    assert!(
        first > 1,
        "the dense arm must answer more than the entry point after the first sync; got {first}"
    );

    // EVERY document changes: the second sync re-indexes the whole tree.
    for i in 0..24 {
        std::fs::write(
            dir.path().join(format!("doc{i:02}.md")),
            format!(
                "document {i} NOW discusses flux capacitors and kubernetes ingress controllers \
                 and tls certificates\n"
            ),
        )
        .unwrap();
    }
    run_in_cache(
        &searchctl(),
        &["sync", "--root", root, "--index", index_arg],
        cache.path(),
    );
    let second = dense_total(root, index_arg);
    assert!(
        second > 1,
        "the dense arm must still answer after the whole tree was re-indexed; got {second}"
    );
}

#[test]
fn the_resident_server_answers_over_a_socket() {
    let dir = fixture_dir("servesocket");
    std::fs::write(
        dir.path().join("idmap.md"),
        "idmap maps POSIX ids to names and back again\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("nginx.md"),
        "nginx terminates tls and speaks http to the upstream\n",
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("servesocket-cache");
    let index = cache.path().join("idx");
    let index_arg = index.to_str().unwrap();
    run_in_cache(
        &searchctl(),
        &["sync", "--root", root, "--index", index_arg],
        cache.path(),
    );

    #[cfg(windows)]
    let spec = format!("pipe:rgy-test-{}", std::process::id());
    #[cfg(not(windows))]
    let spec = format!("uds:{}", cache.path().join("rgy.sock").to_str().unwrap());
    let endpoint = rgy_proto::endpoint::Endpoint::parse(&spec).expect("the spelling is read");

    let mut server = std::process::Command::new(searchctl())
        .arg("serve")
        .arg("--listen")
        .arg(&spec)
        .arg("--root")
        .arg(root)
        .arg("--index")
        .arg(index_arg)
        .arg("--lexical")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the server starts");

    let mut client = None;
    for _ in 0..40 {
        match rgy_proto::Client::connect(&endpoint) {
            Ok(connected) => {
                client = Some(connected);
                break;
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    }
    let mut client = client.expect("the client connects to the server it started");
    let answer = client
        .retrieve("idmap", "lexical", 5)
        .expect("the server answers");
    let set = rgy_proto::parse_result_set_checked(&answer)
        .unwrap_or_else(|e| panic!("the answer must be the golden document: {e}\n{answer}"));
    assert_eq!(
        set.schema, "rgy.result.v1",
        "the schema name is the contract"
    );
    assert!(
        set.results.iter().any(|hit| hit.path.ends_with("idmap.md")),
        "the answer must name the document that matched; {answer}"
    );

    let refused = client
        .retrieve("idmap", "semantic", 5)
        .expect_err("the server refuses a mode it does not answer in");
    assert!(
        refused.to_string().contains("lexical"),
        "the refusal names the mode the server answers in; {refused}"
    );

    let _ = server.kill();
    let _ = server.wait();
}

/// Endpoint follows `RGY_INDEX_DIR`, so status reports the retrieval daemon running against it.
#[test]
fn the_status_names_the_retrieval_daemon() {
    let dir = fixture_dir("statusdaemon2");
    std::fs::write(
        dir.path().join("idmap.md"),
        "idmap maps POSIX ids to names and back again\n",
    )
    .unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("statusdaemon2-cache");
    let index = cache.path().join("idx");
    let index_arg = index.to_str().unwrap();
    run_in_cache(
        &searchctl(),
        &["sync", "--root", root, "--index", index_arg],
        cache.path(),
    );

    let mut server = std::process::Command::new(searchctl())
        .arg("serve")
        .arg("--listen")
        .arg("registered")
        .arg("--root")
        .arg(root)
        .arg("--index")
        .arg(index_arg)
        .arg("--lexical")
        .env("RGY_INDEX_DIR", cache.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the daemon starts");

    let mut line = String::new();
    for _ in 0..40 {
        let (code, out, err) = run_in_cache(
            &searchctl(),
            &["status", "--root", root, "--index", index_arg],
            cache.path(),
        );
        assert_eq!(code, 0, "the status must answer; stderr={err}");
        if let Some(found) = out.lines().find(|line| line.contains("daemon:")) {
            line = found.to_string();
            if !line.contains("not running") {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        line.contains("running (pid "),
        "the status must name the daemon that is running; {line}"
    );
    assert!(
        line.contains(&format!("pid {}", server.id())),
        "the status must name THAT daemon's process id; {line}"
    );
    let _ = server.kill();
    let _ = server.wait();
}

// --- the picker --------------------------------------------------------------

/// Echo-only picker script (unknown picker name uses newline-delimited stdin).
fn fake_picker(dir: &std::path::Path) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let path = dir.join("fake-picker.cmd");
        std::fs::write(
            &path,
            "@powershell -NoProfile -Command \"[Console]::OpenStandardInput().CopyTo([Console]::OpenStandardOutput())\"\r\n",
        )
        .unwrap();
        path
    }
    #[cfg(unix)]
    {
        let path = dir.join("fake-picker.sh");
        std::fs::write(&path, "#!/bin/sh\nexec cat\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

/// Regression: `--pick` with a content operator must pass content hits, not all name hits.
#[test]
fn pick_with_a_content_operator_is_given_the_matching_files() {
    let dir = fixture_dir("pickcontent");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let picker_dir = fixture_dir("pickcontent-picker");
    let picker = fake_picker(&picker_dir);
    let picker = picker.to_str().unwrap();

    let (code, out, err) = run_with(
        &[
            "--root",
            root,
            "--pick",
            "--fzf-binary",
            picker,
            "grep:needle",
        ],
        &harness::absent(),
    );
    assert_eq!(
        code, 0,
        "the picker's status is the command's; stderr={err}"
    );
    assert!(
        out.contains("hello.txt"),
        "the file that holds the text is offered: {out}"
    );
    assert!(out.contains("main.rs"), "and the other one: {out}");
    assert!(
        !out.contains("notes.md"),
        "and the file that does not hold the text is not offered: {out}"
    );
}

/// Picker spawn/run failures must exit 1 (not usage error 2).
#[test]
fn a_picker_that_cannot_run_is_exit_one() {
    let dir = fixture_dir("pickbroken");
    text_tree(&dir);
    let root = dir.to_str().unwrap();
    let missing = dir.join("no-such-picker");

    let (code, out, err) = run_with(
        &[
            "--root",
            root,
            "--pick",
            "--fzf-binary",
            missing.to_str().unwrap(),
            "hello",
        ],
        &harness::absent(),
    );
    assert_eq!(code, 1, "a picker that cannot run is exit 1; stdout={out}");
    assert!(err.contains("picker"), "the error names the picker: {err}");
}

// --- the daemon, instead of the local index --------------------------------

/// Run `searchctl` with custom env vars (needed to point at the registered daemon endpoint).
fn run_with(args: &[&str], env: &[(&str, String)]) -> (i32, String, String) {
    let cache = harness::shared_cache_dir("searchctl-daemon");
    let mut command = std::process::Command::new(searchctl());
    command
        .args(args)
        .env("RGY_INDEX_DIR", &cache)
        .stdin(std::process::Stdio::null());
    for (key, value) in env {
        command.env(key, value);
    }
    let out = command
        .output()
        .unwrap_or_else(|e| panic!("spawn searchctl: {e}"));
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Retry `run_with` while the daemon finishes indexing and opens its endpoint.
fn ask(args: &[&str], env: &[(&str, String)]) -> (i32, String, String) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let (code, out, err) = run_with(args, env);
        if code != 2 || std::time::Instant::now() >= deadline {
            return (code, out, err);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Regression: `--daemon` must query the daemon's tree even when `--root` names another tree.
#[test]
fn the_daemon_flag_answers_from_the_daemons_tree() {
    let served = fixture_dir("searchctl-served");
    text_tree(&served);
    let other = fixture_dir("searchctl-other");
    std::fs::write(other.join("hello.txt"), "a hello of its own\n").unwrap();

    let daemon = harness::registered(&served);
    let root = other.to_str().unwrap();

    let (code, out, err) = ask(&["--daemon", "--root", root, "hello"], &daemon.env);
    assert_eq!(
        code, 0,
        "the daemon's tree answers; stdout={out} stderr={err}"
    );
    assert!(
        out.contains(&as_the_platform_spells_it(served.path())),
        "the answer is the daemon's tree: {out}"
    );
    assert!(
        !out.contains(&as_the_platform_spells_it(other.path())),
        "the answer is not the local tree: {out}"
    );
    assert!(
        err.contains("asking the running daemon"),
        "the answer says where it came from: {err}"
    );
}

#[test]
fn the_daemon_flag_does_not_fall_back_to_the_local_index() {
    let dir = fixture_dir("searchctl-absent");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    let (code, out, err) = run_with(&["--daemon", "--root", root, "hello"], &harness::absent());
    assert_eq!(code, 2, "no daemon is an error; stdout={out} stderr={err}");
    assert!(out.is_empty(), "nothing is printed: {out}");
    assert!(err.contains("daemon"), "the error names the daemon: {err}");
    assert!(
        !err.contains("indexed") && !err.contains("rebuilding"),
        "the local index is never built: {err}"
    );
}

#[test]
fn the_daemon_flag_answers_the_content_layer() {
    let served = fixture_dir("searchctl-content");
    text_tree(&served);
    let daemon = harness::registered(&served);

    let (code, out, err) = ask(&["--daemon", "grep:zebra"], &daemon.env);
    assert_eq!(
        code, 0,
        "the daemon reads the files; stdout={out} stderr={err}"
    );
    assert!(
        out.contains("notes.md") && out.contains("zebra"),
        "the answer is the content: {out}"
    );
}

/// Matches `rgy_proto::client::ANSWER_STOPS_AT_THE_LIMIT`.
const STOPS_AT_THE_LIMIT: &str = "the answer stops at the limit";

#[test]
fn the_local_route_says_the_answer_stopped_at_the_limit() {
    let dir = fixture_dir("searchctl-note-local");
    for i in 1..=5 {
        std::fs::write(dir.join(format!("noteprobe{i}.txt")), "x\n").unwrap();
    }
    let root = dir.to_str().unwrap();

    let (code, out, err) = run(
        &searchctl(),
        &["--root", root, "--limit", "2", "^noteprobe"],
    );
    assert_eq!(code, 0, "must match; stdout={out} stderr={err}");
    assert_eq!(
        out.lines().filter(|l| !l.trim().is_empty()).count(),
        2,
        "the answer holds the two hits; stdout={out}"
    );
    assert!(
        err.contains(STOPS_AT_THE_LIMIT),
        "the answer says it stopped at the limit; stderr={err}"
    );

    let (code, out, err) = run(
        &searchctl(),
        &["--root", root, "--limit", "50", "^noteprobe"],
    );
    assert_eq!(code, 0, "must match; stdout={out} stderr={err}");
    assert_eq!(
        out.lines().filter(|l| !l.trim().is_empty()).count(),
        5,
        "the answer holds every hit; stdout={out}"
    );
    assert!(
        !err.contains(STOPS_AT_THE_LIMIT),
        "a whole answer does not say it stopped at the limit; stderr={err}"
    );
}

#[test]
fn the_daemon_route_says_the_answer_stopped_at_the_limit() {
    let served = fixture_dir("searchctl-note-daemon");
    for i in 1..=5 {
        std::fs::write(served.join(format!("noteprobe{i}.txt")), "x\n").unwrap();
    }
    let daemon = harness::registered(&served);

    let (code, out, err) = ask(&["--daemon", "--limit", "2", "^noteprobe"], &daemon.env);
    assert_eq!(code, 0, "must match; stdout={out} stderr={err}");
    assert_eq!(
        out.lines().filter(|l| !l.trim().is_empty()).count(),
        2,
        "the answer holds the two hits; stdout={out}"
    );
    assert!(
        err.contains(STOPS_AT_THE_LIMIT),
        "the answer says it stopped at the limit; stderr={err}"
    );

    let (code, out, err) = ask(&["--daemon", "--limit", "50", "^noteprobe"], &daemon.env);
    assert_eq!(code, 0, "must match; stdout={out} stderr={err}");
    assert_eq!(
        out.lines().filter(|l| !l.trim().is_empty()).count(),
        5,
        "the answer holds every hit; stdout={out}"
    );
    assert!(
        !err.contains(STOPS_AT_THE_LIMIT),
        "a whole answer does not say it stopped at the limit; stderr={err}"
    );
}

/// Parse the numeric `"limit"` JSON field (avoids substring prefix matches).
fn limit_in(request: &str) -> Option<u64> {
    let at = request.find("\"limit\":")?;
    let rest = &request[at + "\"limit\":".len()..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Minimal fake daemon on the registered pipe/Unix socket endpoint to inspect CLI wire requests.
struct Fake {
    asked: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    env: Vec<(&'static str, String)>,
    _cache: Option<harness::TempDir>,
    #[cfg(unix)]
    _socket: Option<std::path::PathBuf>,
}

#[cfg(unix)]
impl Drop for Fake {
    fn drop(&mut self) {
        if let Some(path) = &self._socket {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Fake {
    fn questions(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

fn serve(mut peer: impl std::io::Read + std::io::Write, asked: &std::sync::Mutex<Vec<String>>) {
    use std::io::BufRead;
    let mut line = String::new();
    let _ = std::io::BufReader::new(&mut peer).read_line(&mut line);
    asked.lock().unwrap().push(line.trim().to_string());
    let _ = peer.write_all(
        b"{\"op\":\"hits\",\"hits\":[],\"took_us\":0,\"complete\":true}\n\
          {\"op\":\"done\",\"count\":0}\n",
    );
    let _ = peer.flush();
}

/// Hand-declared `CreateNamedPipeW` to avoid pulling in the `windows` crate.
#[cfg(windows)]
fn create_pipe(name: &str) -> std::fs::File {
    use std::os::windows::io::FromRawHandle;
    unsafe extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_size: u32,
            in_size: u32,
            timeout: u32,
            sec: *mut core::ffi::c_void,
        ) -> *mut core::ffi::c_void;
    }
    const PIPE_ACCESS_DUPLEX: u32 = 0x3;
    const PIPE_TYPE_BYTE: u32 = 0x0;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    let path = format!(r"\\.\pipe\{name}");
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            core::ptr::null_mut(),
        )
    };
    assert!(!handle.is_null(), "the pipe instance was created");
    unsafe { std::fs::File::from_raw_handle(handle) }
}

#[cfg(windows)]
fn connect_named_pipe(file: &std::fs::File) {
    use std::os::windows::io::AsRawHandle;
    unsafe extern "system" {
        fn ConnectNamedPipe(
            pipe: *mut core::ffi::c_void,
            overlapped: *mut core::ffi::c_void,
        ) -> i32;
    }
    unsafe {
        ConnectNamedPipe(file.as_raw_handle(), core::ptr::null_mut());
    }
}

#[cfg(windows)]
impl Fake {
    fn start() -> Self {
        let user = format!("rgy-e2e-fake-{}", harness::unique());
        let pipe = format!("rgy-searchd-{user}");
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let file = create_pipe(&pipe);
        let taken = asked.clone();
        std::thread::spawn(move || {
            connect_named_pipe(&file);
            serve(file, &taken);
        });
        Fake {
            asked,
            env: vec![("USERNAME", user)],
            _cache: None,
        }
    }
}

#[cfg(unix)]
impl Fake {
    fn start() -> Self {
        let cache = harness::shared_cache_dir("searchctl-fake");
        std::fs::create_dir_all(cache.join("rgy")).unwrap();
        let path = cache.join("rgy").join("searchd.sock");
        // Use the product's `sun_path` shortening rule so the client connects to the same path.
        let path = rgy_proto::endpoint::socket_path(&path).expect("the socket path fits");
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).expect("the socket's directory is there");
        }
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("the socket binds");
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let taken = asked.clone();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                serve(stream, &taken);
            }
        });
        Fake {
            asked,
            env: vec![("XDG_CACHE_HOME", cache.to_string_lossy().into_owned())],
            _cache: Some(cache),
            _socket: Some(path),
        }
    }
}

/// Wire check that `--limit` is clamped to `rgy_proto::MAX_LIMIT` (`100_000`) before sending.
#[test]
fn the_cli_asks_the_daemon_for_at_most_the_protocols_cap() {
    let fake = Fake::start();
    let (code, _out, err) = run_with(&["--daemon", "--limit", "100000000", "hello"], &fake.env);
    assert_eq!(
        code, 1,
        "the fake daemon answers with no hits; stderr={err}"
    );

    let asked = fake.questions();
    assert_eq!(asked.len(), 1, "the CLI asked once; got {asked:?}");
    assert_eq!(
        limit_in(&asked[0]),
        Some(100_000),
        "the question carries the protocol's cap, not the number the caller wrote; got {}",
        asked[0]
    );
}

#[test]
fn retrieval_indexes_a_starred_file_on_demand_without_manual_sync() {
    let dir = fixture_dir("ondemand-star");
    let root = dir.path().join("root");
    let outside = dir.path().join("outside");
    let index = dir.path().join("index");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let starred = outside.join("bookmark.txt");
    std::fs::write(
        &starred,
        "obsidian_compass_ondemand_phrase in starred note\n",
    )
    .unwrap();
    let stars_file = dir.path().join("stars.tsv");
    let escaped = starred.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        &stars_file,
        format!(
            "# rgy stars v1\n# the path is escaped: \\n, \\r, \\t and \\\\ are what a line cannot carry\n{escaped}\n"
        ),
    )
    .unwrap();

    let (code, out, err) = run_with(
        &[
            "--lexical",
            "obsidian_compass_ondemand_phrase",
            "--root",
            root.to_str().unwrap(),
            "--index",
            index.to_str().unwrap(),
            "--json",
        ],
        &[("RGY_STARS_FILE", stars_file.to_string_lossy().into_owned())],
    );
    assert_eq!(
        code, 0,
        "on-demand starred query must succeed; stderr={err}"
    );
    assert!(
        out.starts_with('{') && out.contains("\"schema\":\"rgy.result.v1\""),
        "stdout must stay clean JSON; got {out}"
    );
    assert!(
        out.contains("bookmark.txt"),
        "the starred file outside root must answer; got {out}"
    );
}

#[test]
fn content_search_reads_past_800_files_and_reports_limit_omissions() {
    let dir = fixture_dir("content-1000-files");
    for i in 0..1000usize {
        std::fs::write(dir.join(format!("m{i:04}.txt")), format!("line x_{i:04}\n")).unwrap();
    }
    let root = dir.to_str().unwrap();

    // --limit 100000 must list all 1,000 matching files (no silent 800-file cap).
    let (code, out, err) = run(
        &searchctl(),
        &["--root", root, "--limit", "100000", "grep:x_"],
    );
    assert_eq!(code, 0, "must match; stderr={err}");
    assert_eq!(
        out.lines().count(),
        1000,
        "all 1000 matching files must be listed; stderr={err}"
    );
    assert!(
        !err.contains("stopped at --limit"),
        "complete listing must not claim limit stop; stderr={err}"
    );

    // --count must report all 1,000 matches (no silent 800-file cap).
    let (code, out, err) = run(&searchctl(), &["--root", root, "--count", "grep:x_"]);
    assert_eq!(code, 0, "count must succeed; stderr={err}");
    assert_eq!(out.trim(), "1000", "count must be 1000; got {out}");

    // Default --limit 50 must report omitted candidate files on stderr.
    let (code, out, err) = run(&searchctl(), &["--root", root, "grep:x_"]);
    assert_eq!(code, 0, "default limit must succeed; stderr={err}");
    assert_eq!(out.lines().count(), 50);
    assert!(
        err.contains("stopped at --limit 50") && err.contains("950 candidate files not read"),
        "default limit must report unread candidates on stderr; stderr={err}"
    );
}

#[test]
fn content_search_reports_oversized_plain_and_pdf_files_and_honors_max_filesize() {
    let dir = fixture_dir("content-oversized");
    let marker = "OVERSIZED_MARKER_4242";
    let mut big_txt = vec![b'a'; (1 << 20) + 256];
    big_txt.extend_from_slice(format!("\n{marker}\n").as_bytes());
    std::fs::write(dir.join("big.txt"), &big_txt).unwrap();

    // Build a minimal valid PDF with marker in an ASCIIHexDecode stream, padded past 1 MiB.
    let content = format!("BT /F1 12 Tf 14.4 TL ET\nBT 1 0 0 1 100 750 Tm ({marker}) Tj T* ET\n");
    let mut hex = String::with_capacity(content.len() * 2 + 1);
    for b in content.bytes() {
        hex.push_str(&format!("{b:02X}"));
    }
    hex.push('>');
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    while pdf.len() <= (1 << 20) + 4096 {
        pdf.extend_from_slice(b"% pdf comment padding past 1 MiB\n");
    }
    let mut offs = Vec::new();
    let mut add = |body: &[u8]| {
        offs.push(pdf.len());
        pdf.extend_from_slice(body);
    };
    add(b"1 0 obj\n<< /F1 2 0 R >>\nendobj\n");
    add(b"2 0 obj\n<< /BaseFont /Helvetica /Encoding /WinAnsiEncoding /Name /F1 /Subtype /Type1 /Type /Font >>\nendobj\n");
    add(b"3 0 obj\n<< /Contents 4 0 R /MediaBox [ 0 0 595 842 ] /Parent 5 0 R /Resources << /Font 1 0 R >> /Type /Page >>\nendobj\n");
    let stream_obj = format!(
        "4 0 obj\n<< /Filter /ASCIIHexDecode /Length {} >>\nstream\n{hex}\nendstream\nendobj\n",
        hex.len()
    );
    add(stream_obj.as_bytes());
    add(b"5 0 obj\n<< /Count 1 /Kids [ 3 0 R ] /Type /Pages >>\nendobj\n");
    add(b"6 0 obj\n<< /Pages 5 0 R /Type /Catalog >>\nendobj\n");
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offs.len() + 1).as_bytes());
    for off in &offs {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 6 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offs.len() + 1
        )
        .as_bytes(),
    );
    std::fs::write(dir.join("big.pdf"), &pdf).unwrap();

    let root = dir.to_str().unwrap();

    // Default 1 MiB cap must NOT skip silently — stderr must report both files.
    let (code, out, err) = run(&searchctl(), &["--root", root, &format!("grep:{marker}")]);
    assert_eq!(
        code, 1,
        "oversized files skipped by default; stdout={out} stderr={err}"
    );
    assert!(
        err.contains("2 files over 1 MiB not read (--max-filesize)"),
        "stderr must report oversized files; stderr={err}"
    );

    // Raising --max-filesize finds both the plain file and the PDF text layer.
    let (code, out, err) = run(
        &searchctl(),
        &[
            "--root",
            root,
            "--max-filesize",
            "2M",
            &format!("grep:{marker}"),
        ],
    );
    assert_eq!(code, 0, "must match with --max-filesize 2M; stderr={err}");
    assert!(out.contains("big.txt"), "must find big.txt; stdout={out}");
    assert!(out.contains("big.pdf"), "must find big.pdf; stdout={out}");
    assert!(
        !err.contains("not read (--max-filesize)"),
        "no oversized warning when cap covers all files; stderr={err}"
    );

    // --max-filesize 0 (unlimited) + --count counts both.
    let (code, out, err) = run(
        &searchctl(),
        &[
            "--root",
            root,
            "--max-filesize",
            "0",
            "--count",
            &format!("grep:{marker}"),
        ],
    );
    assert_eq!(code, 0, "unlimited count must succeed; stderr={err}");
    assert_eq!(out.trim(), "2", "count must be 2; got {out}");
}

#[test]
fn content_search_long_minified_line_shows_matches_past_400_and_multiple_hits() {
    let dir = fixture_dir("content-long-line");
    let mut json = String::from("[");
    for i in 0..150usize {
        if i > 0 {
            json.push(',');
        }
        json.push_str(&format!(
            r#"{{"id":{i:03},"pad":"{}","tag":"mini_{i:03}"}}"#,
            "q".repeat(160)
        ));
    }
    json.push(']');
    std::fs::write(dir.join("data.json"), &json).unwrap();
    let root = dir.to_str().unwrap();

    // Default listing shows 5 match-centered snippets with [col N] and reports --max-count omission.
    let (code, out, err) = run(&searchctl(), &["--root", root, "grep:mini_"]);
    assert_eq!(code, 0, "must match; stderr={err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines.len(),
        5,
        "default --max-count 5 emits 5 snippets; stdout={out}"
    );
    for l in &lines {
        assert!(
            l.contains("[col ") && l.contains("mini_"),
            "snippet must show col + match: {l}"
        );
    }
    assert!(
        err.contains("more matches in 1 listed file (--max-count 5)"),
        "must report exact omitted matches on stderr; stderr={err}"
    );

    // With --max-count 0 --limit 1000 --max-columns 120, every single mini_000..mini_149 is visible.
    let (code, out, err) = run(
        &searchctl(),
        &[
            "--root",
            root,
            "--max-count",
            "0",
            "--limit",
            "1000",
            "--max-columns",
            "120",
            "grep:mini_",
        ],
    );
    assert_eq!(code, 0, "unlimited snippets must succeed; stderr={err}");
    for i in 0..150usize {
        let tok = format!("mini_{i:03}");
        assert!(out.contains(&tok), "missing {tok} in output");
    }
    assert!(
        !err.contains("more match"),
        "complete snippet output must not report omissions; stderr={err}"
    );
}

#[test]
fn content_search_or_alternatives_deduplicate_caps_and_omissions() {
    let dir = fixture_dir("content-or-dedup");
    std::fs::write(
        dir.join("a.txt"),
        "needle one\nneedle two\npin one\npin two\nneedle pin both\n",
    )
    .unwrap();
    // Add one oversized file to verify OR alternatives do not count it twice.
    let big = vec![b'z'; (1 << 20) + 128];
    std::fs::write(dir.join("big.log"), &big).unwrap();
    let root = dir.to_str().unwrap();

    // 1. --max-count 2 across OR alternatives must NEVER print more than 2 lines per file.
    let (code, out, err) = run(
        &searchctl(),
        &["--root", root, "--max-count", "2", "grep:needle | grep:pin"],
    );
    assert_eq!(code, 0, "OR listing must succeed; stderr={err}");
    assert_eq!(
        out.lines().count(),
        2,
        "--max-count 2 must apply per file across alternatives; stdout={out}"
    );
    assert!(
        err.contains("more matches in 1 listed file (--max-count 2)"),
        "must report omitted matches for listed file; stderr={err}"
    );
    assert!(
        err.contains("1 file over 1 MiB not read (--max-filesize)"),
        "oversized file must be deduplicated across alternatives; stderr={err}"
    );

    // 2. --limit 1 on a single file matching both alternatives must report omission on stderr.
    let (code, out, err) = run(
        &searchctl(),
        &["--root", root, "--limit", "1", "grep:needle | grep:pin"],
    );
    assert_eq!(code, 0, "limit 1 OR must succeed; stderr={err}");
    assert_eq!(out.lines().count(), 1);
    assert!(
        err.contains("--limit 1"),
        "limit 1 on multi-alt file must report limit omission on stderr; stderr={err}"
    );

    // 3. --count across OR alternatives must NOT double-count line 5 ("needle pin both").
    let (code, out, err) = run(
        &searchctl(),
        &["--root", root, "--count", "grep:needle | grep:pin"],
    );
    assert_eq!(code, 0, "OR count must succeed; stderr={err}");
    assert_eq!(
        out.trim(),
        "5",
        "5 unique matching lines (line 5 matches both); stdout={out} stderr={err}"
    );
    assert!(
        err.contains("1 file over 1 MiB not read (--max-filesize)"),
        "oversized file must be counted once in --count; stderr={err}"
    );

    // 4. --explain prints content plan on stderr without touching stdout.
    let (code, out, err) = run(&searchctl(), &["--root", root, "--explain", "grep:needle"]);
    assert_eq!(code, 0, "explain must succeed; stderr={err}");
    assert_eq!(out.lines().count(), 3);
    assert!(
        err.contains("plan: content search over 1 candidate (1 over 1 MiB"),
        "explain must describe content plan; stderr={err}"
    );
}

#[test]
fn tv_dir_content_search_honors_smart_case_max_count_and_direct_fallback() {
    let dir = fixture_dir("tv-content-smart-case");
    let tree = dir.join("tree");
    let store = dir.join("tv");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(
        tree.join("notes.txt"),
        "Tesla Valve One\nTesla Valve Two\nTesla Valve Three\n",
    )
    .unwrap();
    std::fs::write(tree.join("cfg.json"), r#"{"team":{"lead":"Ada"}}"#).unwrap();

    let tree_str = tree.to_str().unwrap();
    let store_str = store.to_str().unwrap();
    let (bcode, _, berr) = run(
        &searchctl(),
        &["tv", "build", tree_str, "--store", store_str],
    );
    assert_eq!(bcode, 0, "tv build must succeed; stderr={berr}");

    // 1. Smart-case: lowercase `grep:tesla` must match capitalized `Tesla` in TV store,
    // and `--max-count 2` must cap per-file output and report 1 omitted match on stderr.
    let (code, out, err) = run(
        &searchctl(),
        &[
            "--root",
            tree_str,
            "--tv-dir",
            store_str,
            "--max-count",
            "2",
            "grep:tesla",
        ],
    );
    assert_eq!(code, 0, "smart-case tv grep must match; stderr={err}");
    assert_eq!(out.lines().count(), 2, "stdout={out}");
    assert!(
        err.contains("1 more match in 1 listed file (--max-count 2)"),
        "tv-dir must report omitted matches; stderr={err}"
    );

    // 2. Uppercase `grep:TESLA` stays case-sensitive and exits 1.
    let (code_cs, _, _) = run(
        &searchctl(),
        &["--root", tree_str, "--tv-dir", store_str, "grep:TESLA"],
    );
    assert_eq!(code_cs, 1, "uppercase pattern must remain case-sensitive");

    // 3. `jpath:` with `--tv-dir` falls back to direct search instead of failing in TV regex.
    let (jcode, jout, jerr) = run(
        &searchctl(),
        &[
            "--root",
            tree_str,
            "--tv-dir",
            store_str,
            "jpath:\"$.team.lead Ada\"",
        ],
    );
    assert_eq!(jcode, 0, "jpath must bypass tv store; stderr={jerr}");
    assert!(jout.contains("Ada"), "stdout={jout}");
}
