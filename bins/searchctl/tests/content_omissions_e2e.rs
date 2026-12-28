//! A content listing reads every candidate and says what it left out.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rgy-omit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tree")).unwrap();
        Tree(dir)
    }

    fn file(&self, name: &str, body: &str) {
        std::fs::write(self.0.join("tree").join(name), body).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        let index: &Path = &self.0.join("t.idx");
        Command::new(env!("CARGO_BIN_EXE_searchctl"))
            .env("RGY_INDEX_DIR", &self.0)
            .args(["--max-age", "0", "--root"])
            .arg(self.0.join("tree"))
            .arg("--index")
            .arg(index)
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn every_candidate_is_read_and_the_unlisted_files_are_counted() {
    let t = Tree::new("many");
    for i in 0..1000 {
        t.file(&format!("f{i}.txt"), "needle\n");
    }
    let o = t.run(&["grep:needle"]);
    assert_eq!(out(&o).lines().count(), 50);
    assert!(
        err(&o).contains("950 more matching files not listed"),
        "{}",
        err(&o)
    );
    assert_eq!(out(&t.run(&["--count", "grep:needle"])).trim(), "1000");
    assert_eq!(
        out(&t.run(&["--limit", "5000", "grep:needle"]))
            .lines()
            .count(),
        1000
    );
}

#[test]
fn cut_lines_are_counted_and_max_per_file_moves_the_cut() {
    let t = Tree::new("lines");
    t.file("a.txt", &"needle\n".repeat(12));
    let o = t.run(&["grep:needle"]);
    assert_eq!(out(&o).lines().count(), 5);
    assert!(err(&o).contains("7 more in "), "{}", err(&o));
    let o = t.run(&["--max-per-file", "20", "grep:needle"]);
    assert_eq!(out(&o).lines().count(), 12);
    assert!(!err(&o).contains("more"), "{}", err(&o));
}

#[test]
fn an_oversize_file_is_named_even_when_nothing_matched() {
    let t = Tree::new("big");
    t.file("big.log", &"x\n".repeat(600_000));
    t.file("small.log", "y\n");
    let o = t.run(&["grep:needle"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        err(&o).contains("1 file over 1 MiB not searched"),
        "{}",
        err(&o)
    );
    let o = t.run(&["ext:txt grep:needle"]);
    assert!(!err(&o).contains("over 1 MiB"), "{}", err(&o));
}

#[test]
fn the_report_goes_where_the_flag_or_the_conf_says() {
    let t = Tree::new("where");
    for i in 0..60 {
        t.file(&format!("f{i}.txt"), "needle\n");
    }
    let o = t.run(&["--omitted", "stdout", "grep:needle"]);
    assert_eq!(
        out(&o).lines().last(),
        Some(format!("continue with --from {}", next(&out(&o)).unwrap()).as_str())
    );
    assert!(out(&o).contains("10 more matching files not listed (--limit)"));
    let o = t.run(&["--json", "--omitted", "stdout", "grep:needle"]);
    let last = out(&o).lines().last().unwrap().to_string();
    assert!(
        last.starts_with(
            r#"{"omitted":{"files":10,"lines":0,"oversize":0,"unread":0,"not_searched":0,"next":""#
        ),
        "{last}"
    );

    std::fs::write(
        t.0.join("searchctl.conf"),
        "limit = 7\nomitted = off\nwat = 1\n",
    )
    .unwrap();
    let o = t.run(&["grep:needle"]);
    assert_eq!(out(&o).lines().count(), 7);
    assert!(!err(&o).contains("not listed"), "{}", err(&o));
    assert!(err(&o).contains("unknown key `wat`"), "{}", err(&o));
    let o = t.run(&["--limit", "9", "--omitted", "stderr", "grep:needle"]);
    assert_eq!(out(&o).lines().count(), 9);
    assert!(
        err(&o).contains("51 more matching files not listed"),
        "{}",
        err(&o)
    );
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/formats")
        .join(name)
}

#[test]
fn a_content_search_reads_inside_each_document_format() {
    let t = Tree::new("formats");
    let names = ["b.sqlite", "d.docx", "x.xlsx", "p.pptx", "p.pdf", "z.zip"];
    for name in names {
        std::fs::copy(fixture(name), t.0.join("tree").join(name)).unwrap();
    }
    let found = out(&t.run(&["grep:ALVOFMT"]));
    for name in names {
        assert!(found.contains(name), "{name} is missing from:\n{found}");
    }
}

#[test]
fn max_file_size_reaches_plain_files_and_documents() {
    let t = Tree::new("size");
    t.file("big.log", &format!("{}ALVOFMT\n", "x\n".repeat(2_600_000)));
    let small = String::from_utf8(std::fs::read(fixture("p.pdf")).unwrap()).unwrap();
    let at = small.find("xref\n0 6").unwrap();
    let pad = format!("%{}\n", "p".repeat(5 << 20));
    let tail = small[at..].replace(
        &format!("startxref\n{at}\n"),
        &format!("startxref\n{}\n", at + pad.len()),
    );
    t.file("big.pdf", &format!("{}{pad}{tail}", &small[..at]));

    let o = t.run(&["grep:ALVOFMT"]);
    assert_eq!(out(&o), "");
    assert!(
        err(&o).contains("2 files over 1 MiB not searched"),
        "{}",
        err(&o)
    );
    let o = t.run(&["--max-file-size", "50M", "grep:ALVOFMT"]);
    assert!(
        out(&o).contains("big.log") && out(&o).contains("big.pdf"),
        "{}{}",
        out(&o),
        err(&o)
    );
    assert!(!err(&o).contains("not searched"), "{}", err(&o));
}

/// The overall position a listing printed, not the per-file ones.
fn next(text: &str) -> Option<String> {
    text.lines()
        .map(|l| l.trim_start_matches("searchctl: "))
        .find_map(|l| l.strip_prefix("continue with --from "))
        .map(str::to_string)
}

/// Follow the printed positions to the end, returning every line in order.
fn pages(t: &Tree, args: &[&str]) -> (Vec<String>, usize) {
    let (mut all, mut n, mut from) = (Vec::new(), 0, None::<String>);
    loop {
        let mut a = args.to_vec();
        if let Some(f) = &from {
            a.extend(["--from", f]);
        }
        let o = t.run(&a);
        assert!(!err(&o).contains("rebuilt since"), "{}", err(&o));
        all.extend(out(&o).lines().map(str::to_string));
        n += 1;
        assert!(n < 500, "the pages do not end");
        match next(&err(&o)) {
            Some(f) => {
                assert_ne!(Some(&f), from.as_ref(), "the position did not move");
                from = Some(f);
            }
            None => return (all, n),
        }
    }
}

fn assert_once(mut all: Vec<String>, want: usize) {
    assert_eq!(all.len(), want);
    all.sort();
    all.dedup();
    assert_eq!(all.len(), want, "a line came twice");
}

#[test]
fn names_page_to_the_end_without_repeats() {
    let t = Tree::new("names");
    for i in 0..130 {
        t.file(&format!("f{i}.txt"), "");
    }
    let o = t.run(&["ext:txt"]);
    assert!(
        err(&o).contains("80 more matching files not listed"),
        "{}",
        err(&o)
    );
    let (all, n) = pages(&t, &["ext:txt"]);
    assert_eq!(n, 3);
    assert_once(all, 130);
}

#[test]
fn many_lines_and_many_files_page_to_the_end_without_repeats() {
    let t = Tree::new("pages");
    for f in 0..7 {
        let body: String = (0..23).map(|i| format!("needle {f} {i}\n")).collect();
        t.file(&format!("f{f}.txt"), &body);
    }
    let all_lines = ["--limit", "10", "--max-per-file", "1000", "grep:needle"];
    assert_once(pages(&t, &all_lines).0, 161);
    for caps in [
        ["--max-files", "2"],
        ["--max-matches", "9"],
        ["--max-matches", "40"],
    ] {
        let args = [&all_lines[..], &caps[..]].concat();
        assert_once(pages(&t, &args).0, 161);
        let wide = [
            &["--limit", "5000", "--max-per-file", "1000", "grep:needle"][..],
            &caps[..],
        ]
        .concat();
        assert_once(pages(&t, &wide).0, 161);
    }
}

#[test]
fn a_cap_says_it_was_reached_and_how_much_is_left() {
    let t = Tree::new("cap");
    for i in 0..40 {
        t.file(&format!("f{i}.txt"), "needle\n");
    }
    let o = t.run(&["--max-files", "10", "grep:needle"]);
    assert_eq!(out(&o).lines().count(), 10);
    assert!(
        err(&o).contains("limit reached: stopped at --max-files 10, 30 files left to search"),
        "{}",
        err(&o)
    );
}

#[test]
fn a_minified_line_is_many_matches_each_shown_and_pageable() {
    let t = Tree::new("min");
    let items: Vec<String> = (0..9000)
        .map(|i| {
            format!(
                r#"{{"id":{i},"nome":"ação","s":"{}"}}"#,
                if i % 100 == 0 { "needle" } else { "ok" }
            )
        })
        .collect();
    t.file("min.json", &format!("[{}]", items.join(",")));
    let o = t.run(&["grep:needle"]);
    let text = out(&o);
    assert_eq!(text.lines().count(), 5);
    assert!(
        text.lines()
            .all(|l| l.contains("needle") && l.contains("[col ") && l.len() < 300),
        "{text}"
    );
    assert!(!text.contains('\u{fffd}'), "a character was cut: {text}");
    let at = err(&o)
        .split("continue with --from ")
        .nth(1)
        .unwrap()
        .trim()
        .to_string();
    assert!(err(&o).contains("85 more in "), "{}", err(&o));
    let o = t.run(&["--limit", "1000", "--from", &at, "grep:needle"]);
    assert_eq!(out(&o).lines().count(), 85);
    assert!(
        out(&o).starts_with(|_: char| true)
            && out(&o).lines().next().unwrap().contains(r#""id":500,"#)
    );
    assert_once(
        pages(
            &t,
            &["--limit", "7", "--max-per-file", "1000", "grep:needle"],
        )
        .0,
        90,
    );
}

#[test]
fn a_position_from_another_index_is_called_out() {
    let t = Tree::new("stamp");
    t.file("a.txt", "needle\n");
    t.run(&["grep:needle"]);
    let o = t.run(&["--from", "0@1", "grep:needle"]);
    assert!(
        err(&o).contains("rebuilt since --from was printed"),
        "{}",
        err(&o)
    );
}

#[test]
fn max_matches_caps_the_whole_search_and_not_each_file() {
    let t = Tree::new("total");
    for f in 0..7 {
        let body: String = (0..23).map(|i| format!("needle {f} {i}\n")).collect();
        t.file(&format!("f{f}.txt"), &body);
    }
    for cap in [1, 22, 23, 24, 40, 46, 160] {
        let n = cap.to_string();
        let args = [
            "--max-matches",
            &n,
            "--max-per-file",
            "1000",
            "--limit",
            "5000",
            "grep:needle",
        ];
        let o = t.run(&args);
        assert_eq!(out(&o).lines().count(), cap);
        assert!(
            err(&o).contains(&format!("stopped at --max-matches {cap}")),
            "{}",
            err(&o)
        );
        assert_once(pages(&t, &args).0, 161);
    }
    let o = t.run(&[
        "--max-matches",
        "161",
        "--max-per-file",
        "1000",
        "--limit",
        "5000",
        "grep:needle",
    ]);
    assert_eq!(out(&o).lines().count(), 161);
    assert!(!err(&o).contains("limit reached"), "{}", err(&o));
}

#[test]
fn many_cut_files_still_say_where_to_continue() {
    let t = Tree::new("cuts");
    for f in 0..4 {
        t.file(&format!("f{f}.txt"), &"needle\n".repeat(12));
    }
    let e = err(&t.run(&["grep:needle"]));
    assert!(
        e.contains("28 more matches in 4 listed files") && e.contains("--from 0:5@"),
        "{e}"
    );
    let o = out(&t.run(&["--json", "--omitted", "stdout", "grep:needle"]));
    let last = o.lines().last().unwrap();
    assert_eq!(last.matches(r#""more":7,"next":""#).count(), 4, "{last}");
}

#[test]
fn a_file_of_broken_utf8_does_not_end_the_search() {
    let t = Tree::new("broken");
    std::fs::write(t.0.join("tree").join("bad.bin"), vec![0x80u8; 300]).unwrap();
    t.file("good.txt", "fine\n");
    let o = t.run(&["regex:."]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(out(&o).contains("good.txt"), "{}", out(&o));
}
