// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests for `searchctl`: walk-style name queries, filters,
//! `--json`, `--limit`, `grep:` content search, and rg-compatible exit
//! codes (0 match / 1 no match / 2 error). Fixtures are runtime temp trees.

#[path = "harness.rs"]
mod harness;

use harness::{bin, fixture_dir, run, run_in_cache, run_in_cache_with, text_tree};

fn searchctl() -> std::path::PathBuf {
    bin("searchctl")
}

/// A path as the platform spells it: the long name, not the alias.
///
/// Some machines spell `%TEMP%` with the 8.3 short name of the
/// profile folder (`C:\Users\RUNNER~1\...`), while the operating
/// system answers with the long one (`C:\Users\runneradmin\...`).
/// The daemon resolves its root before it says anything, so its
/// answers carry the long name — and a test that compares one with
/// the spelling the environment happened to use is comparing two
/// spellings of one folder.
fn as_the_platform_spells_it(path: &std::path::Path) -> String {
    let canonical = std::fs::canonicalize(path).expect("the path resolves to itself");
    let text = canonical.to_string_lossy().into_owned();
    // The long-path prefix is how the platform spells a path, not what
    // the caller wrote: it comes off, and a UNC path keeps the `\\`
    // that says it is one.
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    }
}

// --- the retrieval index: sync, then a lexical query -----------------------

/// A synced tree answers a lexical query from the new index.
///
/// This is the loop the whole retrieval platform exists for: `sync` builds
/// the chunk store and the lexical segment and publishes a generation, and
/// `--lexical` asks that segment. The two calls share one index root, or
/// the second would find nothing — which is the point of the test.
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
    // One index root for both calls: the sync writes it and the query reads
    // it.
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

/// The other document answers its own query.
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

/// The JSON form carries the schema the TUI and the scripts read.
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

/// A query with no index says so, rather than answering from nothing.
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

/// The status command reports the index the sync published.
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
    // The dense arm is covered: the built-in model needs no download, so
    // there is nothing to be stale about.
    assert!(out.contains("100.0%"), "every chunk is embedded; got {out}");
    assert!(
        !out.contains("stale"),
        "a covered semantic index is not stale; got {out}"
    );
    // And the status names the model, so a reader knows whether the dense
    // arm is a distributional signal or a neural one.
    assert!(out.contains("rgy-hash-v1"), "got {out}");
}

/// The status says how many FILES the index holds, and how many chunks.
///
/// The two are different numbers -- a file can be several chunks -- and a
/// reader who sees only the chunk count cannot tell an index that holds
/// the corpus once from one that holds it three times. That difference
/// is not cosmetic: the lexical statistics (the document frequency, the
/// average document length) are computed over the file records, so an
/// index with the corpus in it three times gives a ranking that is not
/// the ranking of the corpus.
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

    // And the JSON form carries the same numbers, so a tool can check the
    // index's shape without parsing the text.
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

/// A second sync does NOT re-read the files that did not change.
///
/// This is the promise the decision key exists for: an index that is
/// rebuilt from scratch every time is a full-text search wearing an index's
/// clothes.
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

/// A second sync over an unchanged tree does NOT make the semantic index
/// stale.
///
/// The index is incremental: the second run reads nothing, embeds nothing,
/// and publishes an index that holds every vector the first run made. The
/// manifest counted the vectors THIS RUN produced, so the second run
/// published "0 embedded" and the status told the reader that the
/// semantic index was stale -- about an index with all the vectors in it.
/// A reader who is told the index is stale and finds it fresh has been
/// told a lie by the tool itself.
#[test]
fn an_incremental_sync_does_not_make_the_status_report_a_stale_semantic_index() {
    let dir = fixture_dir("syncstale");
    std::fs::write(dir.path().join("a.md"), "idmap maps POSIX ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("syncstale-cache");

    let (code, _, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the first sync must succeed; stderr={err}");

    // The second sync reads nothing -- and embeds nothing, because there
    // is nothing new to embed.
    let (code, out, err) = run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());
    assert_eq!(code, 0, "the second sync must succeed; stderr={err}");
    assert!(out.contains("unchanged"), "nothing changed; got {out}");

    // And the status still tells the truth about the coverage.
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

/// A changed file's OLD terms go away, and the unchanged file's stay.
///
/// This is the half that is easy to get wrong: an incremental index that
/// only ADDS the changed file's chunks drops every unchanged file's terms,
/// and the next query answers from a fraction of the index.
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

    // The changed file's term answers before the change.
    let (code, out, _) = run_in_cache(
        &searchctl(),
        &["--lexical", "posix", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the term must answer before the change; got {out}");
    assert!(out.contains("a.md"), "got {out}");

    // The file changes, and the term goes with it.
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

    // The new text answers.
    let (code, out, _) = run_in_cache(
        &searchctl(),
        &["--lexical", "entirely", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the new text must answer; got {out}");
    assert!(out.contains("a.md"), "got {out}");

    // And the UNCHANGED file still answers: the merge keeps it.
    let (code, out, _) = run_in_cache(
        &searchctl(),
        &["--lexical", "nginx handshake", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the unchanged file must still answer; got {out}");
    assert!(out.contains("b.md"), "got {out}");
}

/// A query that matches nothing exits 1, like every other search.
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

/// The search leaves the result set that `open` reads.
///
/// The set is written in the order the reader saw, so the ids are the ones
/// on the screen: `rgy open 3` opens the third thing the reader was shown.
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
    // The ids are 1 and 2, in the order the reader saw.
    assert!(lines[0].starts_with("1\t"), "got {text}");
    assert!(lines[1].starts_with("2\t"), "got {text}");
}

/// An id that is not in the result set is refused, and says so.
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

    // A result that is not there is an error, and it is not a file that
    // opens.
    let (code, _, err) = run_in_cache(&searchctl(), &["open", "99", "--root", root], cache.path());
    assert_eq!(code, 2, "an id that is not there is an error; stderr={err}");
    assert!(err.contains("99"), "the error must name the id; got {err}");
}

/// The hybrid path answers from BOTH arms.
///
/// The dense arm is the built-in one -- no download, no licence, no model
/// file -- and the status says so. The test proves both arms contribute:
/// the breakdown names each one.
///
/// The query is the HYBRID one, because the hybrid is what the test is
/// about: `--lexical` is the lexical arm alone, and a breakdown that named
/// the dense arm on a lexical-only query would be naming a signal that
/// was never consulted.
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

    // The status says the semantic side is there, and says WHICH model.
    let (code, out, err) = run_in_cache(&searchctl(), &["status", "--root", root], cache.path());
    assert_eq!(code, 0, "status must succeed; stderr={err}");
    assert!(
        out.contains("rgy-hash-v1"),
        "the status must name the model; got {out}"
    );
    assert!(out.contains("100.0%"), "every chunk is embedded; got {out}");

    // The query answers, and the breakdown names both arms.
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

    // And a LEXICAL-ONLY query names only the lexical arm: the breakdown
    // says which signals were consulted, and the dense arm was not
    // consulted here. A breakdown that named it would be reporting a
    // contribution the tool never made.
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

/// Two different dense queries answer differently.
///
/// The ANN is a GRAPH: without edges the search can only answer with the
/// entry point, so every query returns the same document, the dense arm
/// measures nothing, and the evaluation reads that as "the model is
/// useless" when the truth is "the graph has no edges".
///
/// This is the black-box version of the graph's contract: the arms differ
/// by WHAT they answer, not by how they answer it.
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

/// The dense arm finds a document the words alone did not rank first.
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

    // The HYBRID query: the dense arm has to run for it to contribute.
    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["--hybrid", "sasl server posix mapping", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    // The document that shares the most words wins.
    assert!(out.contains("b.md"), "got {out}");
    // And it answers with a semantic score, which only the dense arm
    // produces.
    assert!(
        out.contains("semantic"),
        "the dense arm must have run; got {out}"
    );
}

/// A PDF whose text layer holds `marker` and whose bytes do not.
///
/// The file is built here rather than read from a fixture tree: a test
/// that reaches into another crate's directory is a test that stops being
/// a test the day that directory moves. The content stream is
/// `/ASCIIHexDecode`d, so the words are in the file only as hex digits —
/// a search over the raw bytes cannot find them, and the format adapter
/// is the only way to them.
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

/// The words inside a PDF are searchable.
///
/// The retrieval index reads the formats the adapters claim, so a PDF's
/// text layer is indexed like any other file's words -- and the raw bytes
/// do NOT hold them, so a match can only have come from the adapter.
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

/// The knowledge index answers the three predicates.
///
/// The distinction between "defines" and "references" is the whole point:
/// a word that appears in a file and a symbol that file DEFINES are
/// different facts, and only the second one makes the file the owner of
/// the symbol.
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

    // The file that DEFINES the symbol.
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

    // The files that MENTION it.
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

    // The files that IMPORT a module.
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

/// A predicate the index does not have is refused by name.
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

/// The knowledge survives a sync that changed nothing.
///
/// A run that re-indexes nothing must not empty the knowledge: the
/// segment is MERGED with the previous generation's, the same way the
/// lexical segment is. A knowledge index that forgets everything when
/// nothing changed is worse than no knowledge index.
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

    // Nothing changed, and the knowledge is still there.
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

/// A saved search is saved, listed, and run.
///
/// The saved searches live in the index directory as plain text, so the
/// reader can open the file and edit it with any editor.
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

    // The list names it.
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

    // And it runs.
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

/// The local history is opt-in.
///
/// A tool that remembers every query by default keeps a record of what its
/// user was looking for, and that record should be a decision rather than a
/// default.
#[test]
fn the_local_history_is_opt_in() {
    let dir = fixture_dir("saved2");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("saved2-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    // A query without the flag is not remembered.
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

    // A query with the flag is.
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

/// The sealed index: the key, the seal, and the refusal without the key.
///
/// The index holds the user's files, and an index reveals more than any
/// single file does: the inventory, and the extracted content of files
/// that have since been deleted. So the index can be sealed, and the
/// status says plainly whether it is.
#[test]
fn a_sealed_index_answers_only_with_its_key() {
    let dir = fixture_dir("sealed1");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("sealed1-cache");

    // Without key material the index is not sealed.
    let (code, out, _) = run_in_cache(&searchctl(), &["key", "--root", root], cache.path());
    assert_eq!(code, 0, "the key status must answer");
    assert!(
        out.contains("not sealed"),
        "a fresh index is not sealed; got {out}"
    );

    // Create the key material.
    //
    // Which strategy it takes depends on the machine: the operating
    // system's keyring where there is one, and the passphrase route where
    // there is not. The key says which, and the reader can see it.
    let (code, out, err) =
        run_in_cache(&searchctl(), &["key", "init", "--root", root], cache.path());
    assert_eq!(code, 0, "the key must be created; stderr={err}");
    assert!(
        out.contains("PBKDF2") || out.contains("held by"),
        "the key says how it is held; got {out}"
    );

    // The status says the index is sealed now — and how it is held, which
    // is what decides whether a passphrase is needed at all.
    let (code, out, _) = run_in_cache(&searchctl(), &["key", "--root", root], cache.path());
    assert_eq!(code, 0, "the key status must answer");
    assert!(out.contains("sealed"), "the index is sealed now; got {out}");
    let passphrase_route = out.contains("PBKDF2");

    // A sync with the passphrase seals the segments.
    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &["sync", "--root", root],
        cache.path(),
        &[("RGY_INDEX_PASSPHRASE", "the passphrase")],
    );
    assert_eq!(code, 0, "the sync must succeed; stderr={err}");
    assert!(out.contains("indexed"), "got {out}");

    // The query answers with the passphrase.
    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &["--lexical", "idmap", "--root", root],
        cache.path(),
        &[("RGY_INDEX_PASSPHRASE", "the passphrase")],
    );
    assert_eq!(code, 0, "the query must answer; stderr={err}");
    assert!(out.contains("a.md"), "got {out}");

    // Whether the passphrase is needed depends on the strategy: the
    // keyring route needs the LOGIN, and the passphrase route needs the
    // passphrase. A machine with a keyring has no passphrase to give, and
    // asking for one would be asking for something the reader does not
    // have.
    if passphrase_route {
        // And refuses without one.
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

        // And refuses with the wrong one.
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
        // The keyring route: the login IS the protection, so the query
        // answers with no passphrase at all.
        let (code, out, err) = run_in_cache(
            &searchctl(),
            &["--lexical", "idmap", "--root", root],
            cache.path(),
        );
        assert_eq!(code, 0, "the query must answer; stderr={err}");
        assert!(out.contains("a.md"), "got {out}");
    }
}

/// The sealed index's bytes are not the text.
///
/// A seal that leaves the plaintext on the disk is a seal that has not
/// happened.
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

    // Every file under the cache must not hold the marker.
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

/// The design's CLI surface: save, saved, history.
///
/// A saved search is saved, listed, run and removed; and the history is
/// remembered only when the reader asks for it.
#[test]
fn the_saved_searches_and_the_history_work_as_the_design_says() {
    let dir = fixture_dir("saved3");
    std::fs::write(dir.path().join("a.md"), "the idmap config maps posix ids\n").unwrap();
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("saved3-cache");
    run_in_cache(&searchctl(), &["sync", "--root", root], cache.path());

    // `rgy save <name> <query>`.
    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["save", "idmap", "idmap", "posix", "config", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the save must succeed; stderr={err}");
    assert!(out.contains("idmap"), "got {out}");

    // `rgy saved` lists it.
    let (code, out, _) = run_in_cache(&searchctl(), &["saved", "--root", root], cache.path());
    assert_eq!(code, 0, "the list must succeed");
    assert!(out.contains("idmap posix config"), "got {out}");

    // `rgy saved run <name>` runs it.
    let (code, out, err) = run_in_cache(
        &searchctl(),
        &["saved", "run", "idmap", "--lexical", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the saved search must run; stderr={err}");
    assert!(out.contains("a.md"), "got {out}");

    // `rgy saved rm <name>` removes it.
    let (code, _, err) = run_in_cache(
        &searchctl(),
        &["saved", "rm", "idmap", "--root", root],
        cache.path(),
    );
    assert_eq!(code, 0, "the removal must succeed; stderr={err}");
    let (code, out, _) = run_in_cache(&searchctl(), &["saved", "--root", root], cache.path());
    assert_eq!(code, 0, "the list must succeed");
    assert!(!out.contains("idmap posix config"), "got {out}");

    // The history is remembered only with the flag, and it can be cleared.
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

/// The model's install is refused without a consent, and the consent is
/// for a SPECIFIC digest.
#[test]
fn a_model_is_installed_only_with_a_consent_for_its_digest() {
    let dir = fixture_dir("model1");
    let root = dir.path().to_str().unwrap();
    let cache = fixture_dir("model1-cache");

    // The model's pinned facts: the digest is the REGISTRY's, not the
    // reader's. A reader who typed a digest would be consenting to
    // whatever they typed, and the point of the pin is that the consent
    // is for bytes that were checked by somebody else.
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

    // The list says none is installed.
    let (code, out, _) = run_in_cache(&searchctl(), &["model", "--root", root], cache.path());
    assert_eq!(code, 0, "the list must succeed");
    assert!(out.contains("no model"), "got {out}");

    // With the consent but WITHOUT the network consent, the download is
    // still refused: the two consents are two questions.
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

    // A model the registry does not know is refused: an unpinned model is
    // a model whose vectors cannot be reproduced.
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
/// The exchange: a peer's documents, adopted by the other machine.
///
/// The consent is asked for before anything is written or imported, and
/// the path of an imported document says which peer it came from.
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

    // The peer builds its index and offers the bundle.
    run_in_cache_with(
        &searchctl(),
        &["sync", "--root", peer_root],
        peer_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );

    // Without the consent nothing is written.
    let (code, out, err) = run_in_cache_with(
        &searchctl(),
        &["sync", "export", "--file", bundle_path, "--root", peer_root],
        peer_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );
    assert_eq!(code, 0, "the refusal is not a failure; stderr={err}");
    assert!(out.contains("not written"), "got {out}");
    assert!(!bundle.exists(), "the bundle must not be written");

    // With the consent it is.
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

    // The bundle does not hold the text in the clear.
    let bytes = std::fs::read(&bundle).unwrap();
    assert!(
        !bytes.windows(5).any(|w| w == b"idmap"),
        "the text is in the bundle's bytes"
    );

    // The other machine adopts the documents.
    let local = fixture_dir("exchange-local");
    let local_root = local.path().to_str().unwrap();
    let local_cache = fixture_dir("exchange-local-cache");

    // Without the consent nothing is imported.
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

    // With it, the documents are indexed.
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

    // And the local machine answers about the peer's file.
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

    // The wrong secret is refused.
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

/// The exchange over the socket: one machine serves, the other pulls.
///
/// The consent comes first — a search query never implies a network call —
/// and what travels is SEALED: the peer receives a blob it can only open
/// with the shared secret, and the plaintext never leaves the machine that
/// has it.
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

    // The consent comes before the socket.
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

    // And the pull asks too.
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

    // The peer has an index to serve.
    run_in_cache_with(
        &searchctl(),
        &["sync", "--root", peer_root],
        peer_cache.path(),
        &[("RGY_SYNC_SECRET", "the shared secret")],
    );

    // A port of this test's own, so two tests do not collide.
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

    // Wait for the listener to bind, rather than guessing how long it
    // takes: a test that sleeps a fixed time is a test that is flaky on a
    // slow machine.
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

    // And the local machine answers about the peer's file, and says which
    // peer it came from.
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

/// A root that lists nothing is a tree with no entries, not a crash. The
/// walk yields no blocks for a path that does not exist, and `Index::build`
/// used to walk off the end of the empty stream: `searchctl --root
/// <nonexistent>` died with `index out of bounds: the len is 0 but the index
/// is 4294967295` (`NONE` is `u32::MAX`) and exit 101.
#[test]
fn a_root_that_lists_nothing_answers_rather_than_crashing() {
    let missing = fixture_dir("absent-root").join("no-such-dir");
    let root = missing.to_str().unwrap();
    assert!(!missing.exists(), "the fixture root must not exist");

    // "no match" is exit 1, the same as any query against an empty tree —
    // not 101, and not a panic on stderr.
    let (code, _, err) = run(&searchctl(), &["--root", root, "hello"]);
    assert_eq!(
        code, 1,
        "an unlistable root is an empty tree, not a failure; stderr={err}"
    );
    assert!(
        !err.contains("panicked"),
        "the CLI must not panic; stderr={err}"
    );

    // And an explicit rebuild says what it covered. The count is 1, not 0:
    // the index always carries a synthetic root entry, and a report of zero
    // would read as "the scan found nothing", which is a different claim from
    // "the root itself is the only entry".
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

/// A pattern the engine refuses is said out loud, and it is exit 1.
///
/// The refusal is not a search that found nothing — it is a pattern the
/// engine would not take, and the user has to be told which one and why.
/// The exit code is 1, because that is the code the daemon's route gives
/// the same refusal, and the two routes used to answer the same question
/// with two different codes: 2 here and 1 there. And 2 is reserved for a
/// command that could not run at all.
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

/// The same refusal through `--count`.
///
/// The count route compiles the pattern too, and it used to answer the
/// refusal with the error code while the route beside it answered it with
/// the warning.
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

/// Asking for help is not a failed invocation. It exited 2 alongside a
/// malformed command, which the rg convention this CLI follows reads as
/// "error" and a script acts on; `rg --help` exits 0.
///
/// The usage goes to stdout: the help is the program's answer, and an
/// answer that goes to stderr shows the reader's pipe nothing.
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
    // ...while an invocation that is actually missing its query is still a
    // usage error, and must stay 2.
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
    // The plan is one field on a line that also carries the match count and,
    // when a fast path declined the query, what it declined after. Split on
    // the tab boundary rather than reading to end of line, so a richer line
    // does not read as an unknown plan name.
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

    // `hello` alone would match; the bad type must be reported as what
    // happened, not silently attributed to a scan path.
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
    // More files than the interactive hit limit, so a `--count` that
    // inherited the limit would print the limit instead of the truth.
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

/// The `--explain` header reports how many entries matched. For a `|` query
/// that has to be the union -- the number of results the command actually
/// prints -- and not the sum of what each alternative matched, which counts
/// an entry twice when two alternatives hit it.
#[test]
fn explain_total_agrees_with_the_count_it_prints() {
    let dir = fixture_dir("explainalts");
    text_tree(&dir);
    let root = dir.to_str().unwrap();

    // `alpha` is matched by both sides, so a summed total overshoots.
    let (code, _, err) = run(&searchctl(), &["--root", root, "--explain", "alpha|alpha"]);
    assert_eq!(code, 0, "must match; stderr={err}");
    let header = err
        .lines()
        .find(|l| l.contains("indexed") && l.contains("matches"))
        .unwrap_or_else(|| panic!("no header in stderr; got {err}"));
    // The header is "{n} {entry|entries} indexed, {total} matches" -- the
    // match count is the number before the word, not the first number in
    // the line. The count of the index is said in its own number ("1 entry
    // indexed"), and the matches stay as ripgrep writes them ("1 matches")
    // because the command is rg-compatible.
    let total: usize = header
        .split("matches")
        .next()
        .expect("the header names a match count")
        .split_whitespace()
        .last()
        .and_then(|w| w.trim_end_matches(',').parse().ok())
        .expect("a number of matches in the header");

    // `--count` takes a different path to the same question; if the two
    // disagree the header is reporting something other than the result set.
    let (_, counted, _) = run(&searchctl(), &["--root", root, "--count", "alpha|alpha"]);
    let want: usize = counted.trim().parse().expect("count is a number");
    assert_eq!(
        total, want,
        "--explain said {total} matches but --count says {want}; header={header}"
    );
}

/// `--count` on a content query must be the true count, not the preview.
///
/// Two ways it was not. The content path returns before the `--count` check
/// further down `main`, so the flag was parsed and silently ignored -- it
/// printed the matching lines instead of their number. And once honoured, the
/// scan would still have been `Grep`'s display defaults: 5 lines a file and a
/// 250 ms budget. That is right for showing results and wrong for counting
/// them -- it reports what the preview happened to reach, and sounds sure.
#[test]
fn content_count_is_the_true_count_not_a_preview() {
    let dir = fixture_dir("grepcount");
    text_tree(&dir);
    // One file with far more matching lines than the 5-per-file preview cap.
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
    // 40 in many.txt, one in hello.txt, one in text_tree's src/main.rs.
    assert_eq!(n, 42, "--count must count every matching line; got {out}");

    // The non-count path is still the preview it is meant to be: it shows a
    // handful, and that is the point of it.
    //
    // The preview carries the engine's own 250 ms wall-clock budget -- right
    // for a preview, which is a thing to show and not a number to count --
    // and a machine busy enough to cross it answers 1 with "the content
    // search ran out of its time budget". The rows it found are still
    // printed. That is the machine saying it was slow, not the tool
    // misbehaving, so the run is retried: a gate that fires on a busy
    // machine is worse than no gate. Measured on 2026-11-11: this test
    // failed once with the whole workspace suite running in parallel, and
    // passes alone and on the CachyOS box.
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

    // Same index file, different tree: must rebuild rather than answer with
    // paths from the other root.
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

/// A redirected stdout keeps the raw UTF-8 bytes.
///
/// The console's code page decides how the bytes are *rendered* on a
/// terminal, and that is where the fix belongs. A pipe is not a terminal:
/// the machine on the other end must get the UTF-8 the program wrote --
/// not a `?` where the accent was, and not a console's idea of the text.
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

/// The same, through `--json`: the machine consumer reads a field, so the
/// bytes inside it must be the UTF-8 the program wrote.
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

// --- the golden document -----------------------------------------------------

/// The CLI's `--json` answer is the GOLDEN document.
///
/// The `rgy.result.v1` schema is the interface an agent reads, and the
/// protocol crate holds the one parser that says what it means. The CLI
/// writes that document with its own renderer, so the two can drift: the
/// schema name is the same, the shape need not be. A consumer that parses
/// the daemon's answer with the golden parser must also be able to parse
/// the CLI's -- and if it cannot, one of the two is lying about being the
/// same document.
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

/// The resident server answers every question from one process.
///
/// The command line pays its start-up on every invocation -- the store,
/// the lexical segment, the model's ninety megabytes and the graph's
/// load. The resident shape pays it ONCE, and that is the difference
/// the warm path is measured on.
///
/// The test writes two requests down one pipe and reads two answers back,
/// so the second answer can only come from the same process: the pipe is
/// the proof that the server stayed up.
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

    // The answers are the golden document, and the protocol crate's parser
    // is what reads them: the same document the command line's `--json`
    // writes, and the same parser that holds it to that shape.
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

    // The server is still up: a third question is answered too.
    let third = ask(&mut stdin, "idmap");
    assert!(
        third.contains("idmap.md"),
        "the server is still answering; {third}"
    );

    drop(stdin);
    let _ = child.wait();
}

/// A request that names a mode the server does not answer in is refused.
///
/// The server answers in ONE mode -- the mode it was started with -- and a
/// request that names another is refused rather than answered with this
/// one's mode: a mode the caller believes it asked for and did not get is
/// worse than a refusal.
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

/// The status says WHEN the tree was last walked, in words.
///
/// The manifest holds UNIX seconds, and the status used to print them
/// raw -- "last full scan: 0" -- so the reader was told a number and
/// left to do the arithmetic, and the zero said "never" about an index
/// that had just been scanned. The field existed to answer exactly that
/// question, and it was never written.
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

/// The status names the model that MADE the index.
///
/// It used to name the embedder's model -- the one this invocation
/// would use -- so an index built with the neural model was reported as
/// the built-in one whenever the model was not installed here. That is
/// the tool lying about what made its own index.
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

/// The status carries the daemon's line.
///
/// The design spells it "daemon: running (pid 8142, uptime 6d 04h)", and a
/// reader who is not told cannot tell "not running" from "not asked" — so
/// the line is there whether or not a daemon answered.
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

    // The JSON form carries it too, so a tool can read the fact without
    // parsing the text.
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

/// A run that re-indexes the WHOLE tree must not leave the dense arm
/// without edges.
///
/// Measured on 2026-11-11: a corpus of 40 documents answered 40 dense
/// results after the first sync, and ZERO after every document had
/// changed and the second sync had re-indexed the tree. The cause was the
/// carry-over: with every old node tombstoned, the new vectors had no
/// live neighbour to attach to, and the compaction that followed kept the
/// edges rather than rebuilding them — so the graph had edges nowhere.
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

/// The resident retrieval server answers over a socket.
///
/// The daemon's own shape: the index, the model and the graph are opened
/// ONCE and every question after that is answered from what is already in
/// memory. The socket is the transport, and the answer is the golden
/// document -- the same one the command line's `--json` writes.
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

    // The endpoint, in the daemon's own spelling.
    #[cfg(windows)]
    let spec = format!("pipe:rgy-test-{}", std::process::id());
    #[cfg(not(windows))]
    let spec = format!("uds:{}", cache.path().join("rgy.sock").to_str().unwrap());
    let endpoint = rgy_proto::endpoint::Endpoint::parse(&spec).expect("the spelling is read");

    // The server: the process that holds the index open.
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

    // The client: it asks, and the answer is the golden document.
    //
    // The wait is the SERVER's start-up: a pipe that does not exist yet
    // is a pipe that is not there, and the client's refusal of it is
    // honest. So the caller waits for the daemon, which is what a caller
    // does when it has just started one.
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

    // A refusal is the caller's to act on: the server says which mode it
    // answers in, and the caller is told.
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

/// The status names the daemon that holds the retrieval index open.
///
/// The design's line is "daemon: running (pid, uptime)", and the daemon
/// it means is the one that holds the retrieval index and the change
/// source's handles — not the name engine's. The endpoint moves with
/// `RGY_INDEX_DIR`, so the daemon and the status that asks it are in the
/// same place.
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

    // The daemon, on the registered endpoint, in the test's own cache.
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

    // The status asks it, with the same cache: the endpoint and the
    // index it serves belong together.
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

/// A picker that hands the list back.
///
/// The picker is a program the user names; this one is a program the test
/// names, and it does the only thing the test needs: it echoes the list it
/// was given, so the test can see what the picker was offered. The records
/// arrive one per line, because a picker whose name the crate does not know
/// is given the line separator.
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

/// The picker is given the files that hold the text, not the whole tree.
///
/// `grep:needle` is a content search: two of the fixture's files hold the
/// text and the other five do not. The picker used to be given the *name*
/// layer's answer, and the name layer had no name token to match — so it
/// matched everything, and the user was offered the whole tree and opened a
/// file that does not contain what they searched for. The same query
/// without `--pick` answered correctly, so the two forms of the same tool
/// gave two answers to the same question.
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

/// A picker that cannot run is exit 1.
///
/// The exit table gives the picker 1 — "the picker failed" — and 2 to a
/// command that could not run at all. The failure used to travel as an Err
/// and the command answered 2, so a script that reads 2 as "the command
/// could not run" was told that about a picker that simply is not there.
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

/// Run the CLI with the environment the test says it should see.
///
/// The harness's own runner does not take an environment, and the
/// registered endpoint is exactly what the environment says: a test that
/// cannot set it cannot prove that the CLI looks where it says.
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

/// Ask the CLI, and ask again while the daemon is starting.
///
/// The daemon opens its pipe only when the index is ready, so a daemon
/// that is a second into its startup has nothing to answer on yet. The
/// test asks again — the way a person does.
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

/// The daemon flag asks the daemon, and the daemon's tree is the one that
/// answers.
///
/// The flag was documented and parsed, and then read in one place only:
/// the picker's path. The plain query path never looked at it, so the
/// CLI walked `--root`, built an index of its own, and answered from
/// that — a different tree from the daemon's, and the user never told.
///
/// The two trees are the point: both hold a file called `hello.txt`, and
/// only the daemon's one may be in the answer.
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

/// The daemon flag never falls back to the local index.
///
/// The flag's words are "the running daemon, not the local index": a
/// client that quietly built an index of its own would be answering a
/// question nobody asked — and it would be paying for a walk of the
/// whole tree to do it. A daemon that is not there is an error, and the
/// error says where it looked.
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

/// The daemon answers the content layer too.
///
/// The content layer reads files, and the daemon is the one that reads
/// them. The answer is rg's shape — `path:line:text` — the same shape
/// the local path prints.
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

// --- what the answer says about itself ---------------------------------------

/// The sentence the CLI says about an answer that stopped at the limit.
///
/// The sentence is the protocol's own — `rgy_proto::client::ANSWER_STOPS_AT_THE_LIMIT`
/// — and the tests crate does not link the protocol, so it is spelled here
/// and the spelling is the assertion: a route that says something else
/// about the same answer is a route that says something else.
const STOPS_AT_THE_LIMIT: &str = "the answer stops at the limit";

/// The local route says the answer stopped at the limit.
///
/// The name answer says whether it is whole, and the route that has no
/// daemon to ask decides the fact with the protocol's own rule. It used to
/// decide nothing: the local route dropped the flag, so a list that stopped
/// at the limit was printed as if it were the whole list.
#[test]
fn the_local_route_says_the_answer_stopped_at_the_limit() {
    let dir = fixture_dir("searchctl-note-local");
    for i in 1..=5 {
        std::fs::write(dir.join(format!("noteprobe{i}.txt")), "x\n").unwrap();
    }
    let root = dir.to_str().unwrap();

    // Two hits out of five: the answer reached the limit, so it is a page
    // of a longer list.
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

    // Five out of five: fewer hits than the limit, so the answer is the
    // whole answer, and the sentence is not said.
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

/// The daemon route says the answer stopped at the limit.
///
/// The daemon's answer carries the fact, and the CLI's daemon route used to
/// drop it: a route that says nothing about a cut list says the list is
/// whole. The sentence is the protocol's own, so the two routes say the
/// same words about the same answer.
#[test]
fn the_daemon_route_says_the_answer_stopped_at_the_limit() {
    let served = fixture_dir("searchctl-note-daemon");
    for i in 1..=5 {
        std::fs::write(served.join(format!("noteprobe{i}.txt")), "x\n").unwrap();
    }
    let daemon = harness::registered(&served);

    // Two hits out of five: the answer reached the limit, so it is a page
    // of a longer list.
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

    // Five out of five: fewer hits than the limit, so the answer is the
    // whole answer, and the sentence is not said.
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

// --- what the CLI asks the daemon --------------------------------------------

/// The limit in a question on the wire.
///
/// The field is read as a number and not as a substring: `"limit":100000` is
/// a prefix of `"limit":100000000`, and a test that matched the prefix
/// would pass with the number the caller wrote.
fn limit_in(request: &str) -> Option<u64> {
    let at = request.find("\"limit\":")?;
    let rest = &request[at + "\"limit\":".len()..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// A daemon of the test's own, on the endpoint the clients look for.
///
/// The CLI asks the *registered* endpoint: the named pipe that carries the
/// user's name on Windows, the socket in the cache directory everywhere else.
/// A test that wants to see what the CLI asks has to be the daemon — and the
/// daemon the test is has to answer, or the CLI waits for an answer that is
/// not coming.
///
/// The platform's calls are declared by hand, the way `rgy_proto`'s own
/// tests declare them: the tree does not take the `windows` crate.
struct Fake {
    /// The questions the CLI asked.
    asked: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// The environment the CLI has to see to find the daemon.
    env: Vec<(&'static str, String)>,
    /// The cache directory the socket lives in.
    ///
    /// It lives as long as the daemon does: a socket whose directory is
    /// gone is a socket nobody can reach.
    _cache: Option<harness::TempDir>,
    /// The socket the fake bound, removed when the fake is dropped.
    ///
    /// A unix socket is a file on disk, and a file nobody removes is a
    /// file the next run trips over: the bind fails with "the address is
    /// already in use", for a socket no daemon is serving.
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
    /// The questions the CLI asked.
    fn questions(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

/// Serve one connection: take the question, answer it, and keep it.
///
/// The answer is the smallest one the protocol allows: no hits, and the
/// `done` that closes the answer. The test is here for the question.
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

/// The pipe instance the fake daemon waits on.
///
/// The platform's own call: a named pipe is not a file, and the tree does
/// not take the `windows` crate, so the call is declared here the way the
/// tree declares its own.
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
    // The file owns the handle: dropping it closes the pipe, which is what
    // tells the client the stream is over.
    unsafe { std::fs::File::from_raw_handle(handle) }
}

/// Wait for the client on the pipe.
///
/// The instance is already there: the only thing left to wait for is the
/// client that opens it.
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
    /// A daemon on the pipe the clients look for.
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
    /// A daemon on the socket the clients look for.
    fn start() -> Self {
        let cache = harness::shared_cache_dir("searchctl-fake");
        std::fs::create_dir_all(cache.join("rgy")).unwrap();
        let path = cache.join("rgy").join("searchd.sock");
        // The socket the client will look for. A path that does not fit
        // the platform's `sun_path` is shortened, and the rule is the
        // product's: the fake binds where the product binds, or the test
        // proves nothing about the product at all.
        let path = rgy_proto::endpoint::socket_path(&path).expect("the socket path fits");
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).expect("the socket's directory is there");
        }
        // A socket left behind by an earlier run is a socket nobody is
        // serving, and the bind would refuse the address.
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

/// The CLI asks the daemon for at most the protocol's cap.
///
/// The limit is the caller's, and the protocol caps it: the daemon holds the
/// whole index, and a request for a hundred million rows is a request to
/// make the daemon materialise them. The cap is the protocol's, so the CLI
/// applies it before the question goes out — a CLI that asked for a hundred
/// million rows would ask the daemon for them, whatever the daemon does
/// with the answer.
///
/// The cap is `rgy_proto::MAX_LIMIT`, and the test reads the number off the
/// wire instead of off the source: the number the CLI wrote is the number
/// the daemon was asked for.
///
/// The local route is not proved here, and it does not need to be: there is
/// ONE limit in the CLI -- `opts.limit`, clamped once where the option is
/// read -- and every route reads that one field, the local name route, the
/// local content route and the daemon's request alike. The cap is proved
/// where it is decided (the CLI's own unit test,
/// `the_limit_is_clamped_to_the_protocol_cap`) and proved here, on the
/// wire, where the number is visible at all. A local route that answered a
/// bigger limit would have to be reading a different field.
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
