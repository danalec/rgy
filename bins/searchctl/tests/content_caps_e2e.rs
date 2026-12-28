//! A content search reads every candidate, and says what its listing leaves out.

use std::path::PathBuf;
use std::process::{Command, Output};

struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rgy-caps-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tree")).unwrap();
        Tree(dir)
    }

    fn file(&self, name: &str, body: impl AsRef<[u8]>) {
        std::fs::write(self.0.join("tree").join(name), body).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_searchctl"))
            .env("RGY_INDEX_DIR", self.0.join("cache"))
            .arg("--root")
            .arg(self.0.join("tree"))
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

fn lines(o: &Output) -> usize {
    String::from_utf8_lossy(&o.stdout).lines().count()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn a_match_past_the_first_800_candidates_is_found() {
    let t = Tree::new("many");
    for i in 0..1000 {
        t.file(&format!("f{i:04}.txt"), "hay\n");
    }
    // The newest files are read first.
    std::fs::File::options()
        .write(true)
        .open(t.0.join("tree/f0000.txt"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(86_400))
        .unwrap();
    std::fs::write(t.0.join("tree/old.txt"), "needle\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(t.0.join("tree/old.txt"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(86_400))
        .unwrap();
    assert_eq!(lines(&t.run(&["grep:needle"])), 1);
    let count = t.run(&["--count", "grep:hay"]);
    assert_eq!(String::from_utf8_lossy(&count.stdout).trim(), "1000");
}

#[test]
fn unlisted_files_are_counted() {
    let t = Tree::new("files");
    for i in 0..70 {
        t.file(&format!("f{i}.txt"), "needle\n");
    }
    let o = t.run(&["grep:needle"]);
    assert_eq!(lines(&o), 50);
    assert!(
        err(&o).contains("20 more matching files not listed (--limit)"),
        "{}",
        err(&o)
    );
    let all = t.run(&["--limit", "100", "grep:needle"]);
    assert_eq!(lines(&all), 70);
    assert!(!err(&all).contains("more matching"), "{}", err(&all));
}

#[test]
fn a_full_listing_stops_counting_and_says_so() {
    let t = Tree::new("ahead");
    for i in 0..1700 {
        t.file(&format!("f{i}.txt"), "needle\n");
    }
    let o = t.run(&["--limit", "1", "grep:needle"]);
    assert_eq!(lines(&o), 1);
    assert!(err(&o).contains("searchctl: at least 1"), "{}", err(&o));
    let count = t.run(&["--count", "grep:needle"]);
    assert_eq!(String::from_utf8_lossy(&count.stdout).trim(), "1700");
}

#[test]
fn cut_lines_are_counted_and_max_count_moves_the_cut() {
    let t = Tree::new("lines");
    t.file("a.txt", "needle\n".repeat(12));
    let o = t.run(&["grep:needle"]);
    assert_eq!(lines(&o), 5);
    assert!(
        err(&o).contains("7 more matching lines in 1 listed file (--max-count)"),
        "{}",
        err(&o)
    );
    let all = t.run(&["--max-count", "12", "grep:needle"]);
    assert_eq!(lines(&all), 12);
    assert!(!err(&all).contains("more matching"), "{}", err(&all));
}

#[test]
fn a_file_over_the_size_cap_is_reported_and_max_filesize_reads_it() {
    let t = Tree::new("big");
    t.file("big.log", format!("{}needle\n", "hay\n".repeat(400_000)));
    for args in [&["grep:needle"][..], &["--count", "grep:needle"][..]] {
        let o = t.run(args);
        assert_eq!(o.status.code(), Some(1));
        assert!(
            err(&o).contains("1 file over 1 MiB not read (--max-filesize)"),
            "{}",
            err(&o)
        );
    }
    let o = t.run(&["--max-filesize", "10M", "grep:needle"]);
    assert_eq!(lines(&o), 1);
    assert!(!err(&o).contains("not read"), "{}", err(&o));
}

#[test]
fn two_alternatives_do_not_count_a_file_twice() {
    let t = Tree::new("alts");
    for i in 0..3 {
        t.file(&format!("f{i}.txt"), "needle pin\n");
    }
    let o = t.run(&["--limit", "1", "grep:needle | grep:pin"]);
    assert_eq!(lines(&o), 1);
    assert!(
        err(&o).contains("2 more matching files not listed"),
        "{}",
        err(&o)
    );
}

#[test]
fn the_report_stays_off_stdout() {
    let t = Tree::new("json");
    t.file("a.txt", "needle\n".repeat(12));
    let o = t.run(&["--json", "grep:needle"]);
    assert_eq!(lines(&o), 5);
    assert!(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .all(|l| l.contains("\"path\""))
    );
}

#[test]
fn max_filesize_reaches_inside_documents() {
    let t = Tree::new("pdf");
    t.file("big.pdf", pdf("NEEDLE", 5 << 20));
    assert!(err(&t.run(&["grep:NEEDLE"])).contains("1 file over 1 MiB"));
    assert_eq!(lines(&t.run(&["--max-filesize", "50M", "grep:NEEDLE"])), 1);
}

/// A one-page PDF showing `text`, with a comment of `pad` bytes before the xref table.
fn pdf(text: &str, pad: usize) -> String {
    let stream = format!("BT /F1 12 Tf 20 100 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
        format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut out = "%PDF-1.4\n".to_string();
    let mut xref = "xref\n0 6\n0000000000 65535 f \n".to_string();
    for (i, body) in objects.iter().enumerate() {
        xref += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{body}\nendobj\n", i + 1);
    }
    out += &format!("%{}\n", "p".repeat(pad));
    let at = out.len();
    out + &xref + &format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{at}\n%%EOF\n")
}
