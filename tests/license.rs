// SPDX-License-Identifier: AGPL-3.0-only

//! Licensing invariant: every Rust source file in this workspace carries
//! `// SPDX-License-Identifier: AGPL-3.0-only` on its first line, matching
//! `COPYING`, `LICENSE` (GNU AGPL-3.0), and `LICENSE-COMMERCIAL`.

use std::path::Path;
use std::process::Command;

const PRODUCT: &[&str] = &[
    "crates/core/",
    "crates/index/",
    "crates/query/",
    "crates/store/",
    "crates/cli/",
    "crates/platform/",
    "crates/ann/",
    "crates/embed/",
    "crates/name-core/",
    "crates/par/",
    "crates/discovery/",
    "crates/discovery-windows/",
    "crates/discovery-linux/",
    "crates/discovery-macos/",
    "crates/discovery-freebsd/",
    "crates/discovery-dispatch/",
    "crates/engine/",
    "crates/proto/",
    "crates/autostart/",
    "crates/launcher/",
    "crates/launcher-windows/",
    "crates/launcher-x11/",
    "crates/pick/",
    "crates/adapters/",
    "bins/searchctl/",
    "bins/searchd/",
    "bins/search-ui/",
    "bins/zen-rs/",
    "bins/rgxy/",
];

const VENDORED: &[&str] = &[
    "crates/rgx-core/",
    "crates/rar-codec/",
    "crates/rgx-adapters-archive/",
    "crates/rgx-adapters-docs/",
    "crates/rgx-adapters-inspect/",
    "crates/rgx-adapters-llm/",
    "crates/rgx-adapters-mail/",
    "crates/rgx-adapters-media/",
    "crates/rgx-adapters-office/",
    "crates/rgx-adapters-pdf/",
    "crates/rgx-adapters-tabular/",
    "crates/rgx-adapters-threed/",
];

const HARNESS: &[&str] = &["tests/"];
const RUST_TREES: &[&str] = &["crates/", "bins/"];
const AGPL: &str = "// SPDX-License-Identifier: AGPL-3.0-only";

fn tracked_files(root: &Path) -> Vec<String> {
    match git_files(root) {
        Some(files) => files,
        None => walk_files(root),
    }
}

fn git_files(root: &Path) -> Option<Vec<String>> {
    let listed = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .ok()?;
    if !listed.status.success() {
        return None;
    }
    let files: Vec<String> = std::str::from_utf8(&listed.stdout)
        .expect("git ls-files emits utf-8")
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    assert!(!files.is_empty(), "git ls-files returned nothing");
    Some(files)
}

const NOT_SOURCE: &[&str] = &[
    ".git",
    "target",
    "target-win",
    ".dist",
    ".remember",
    "__pycache__",
];

fn walk_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    walk(root, root, &mut files);
    files.sort();
    assert!(!files.is_empty(), "no files under {}", root.display());
    files
}

fn walk(root: &Path, dir: &Path, files: &mut Vec<String>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if NOT_SOURCE.contains(&name.as_ref()) {
                continue;
            }
            walk(root, &path, files);
            continue;
        }
        if let Ok(rel) = path.strip_prefix(root) {
            files.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

fn under(rel: &str, roots: &[&str]) -> bool {
    roots.iter().any(|p| rel.starts_with(p))
}

fn first_line(root: &Path, rel: &str) -> Option<String> {
    let text = std::fs::read_to_string(root.join(rel)).ok()?;
    text.lines().next().map(|l| l.to_string())
}

#[test]
fn every_source_file_carries_the_agpl_spdx_header() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("tests/ sits under workspace root");
    let files = tracked_files(root);
    let mut audited = 0usize;
    let mut wrong = Vec::new();

    for rel in &files {
        if !rel.ends_with(".rs") {
            continue;
        }
        if under(rel, PRODUCT) || under(rel, VENDORED) || under(rel, HARNESS) {
            audited += 1;
            match first_line(root, rel) {
                Some(line) if line == AGPL => {}
                Some(line) => {
                    wrong.push(format!("{rel}: first line is {line:?} (expected {AGPL:?})"))
                }
                None => wrong.push(format!("{rel}: unreadable")),
            }
        } else if under(rel, RUST_TREES) {
            wrong.push(format!("{rel}: unlisted Rust tree"));
        }
    }

    assert!(audited > 0, "SPDX audit matched no files");
    assert!(wrong.is_empty(), "SPDX mismatches:\n{}", wrong.join("\n"));
}

#[test]
fn root_license_files_match_agpl_and_commercial() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("tests/ sits under workspace root");
    let agpl = std::fs::read_to_string(root.join("LICENSE")).expect("LICENSE exists");
    assert!(agpl.contains("GNU AFFERO GENERAL PUBLIC LICENSE"));
    assert!(agpl.contains("Version 3, 19 November 2007"));

    let commercial = std::fs::read_to_string(root.join("LICENSE-COMMERCIAL"))
        .expect("LICENSE-COMMERCIAL exists");
    assert!(commercial.contains("Dan Alec Yamaguchi"));
    assert!(commercial.contains("danalec@gmail.com"));

    assert!(
        !root.join("LICENSE-APACHE").exists(),
        "old LICENSE-APACHE remains"
    );
    assert!(
        !root.join("LICENSE-MIT").exists(),
        "old LICENSE-MIT remains"
    );
}

#[test]
fn copying_names_every_tree_the_audit_checks() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("tests/ sits under workspace root");
    let copying = std::fs::read_to_string(root.join("COPYING")).expect("COPYING exists");
    for tree in PRODUCT.iter().chain(VENDORED.iter()) {
        let name = tree.trim_end_matches('/');
        assert!(copying.contains(name), "COPYING missing {name}");
    }
}

#[test]
fn no_retired_license_files_remain() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("tests/ sits under workspace root");
    let offenders: Vec<String> = tracked_files(root)
        .into_iter()
        .filter(|rel| {
            (rel.ends_with("LICENSE-MIT-FSEARCH")
                || rel.ends_with("LICENSE-APACHE")
                || rel.ends_with("LICENSE-MIT"))
                && !rel.starts_with(".release-tree/")
                && !rel.starts_with("target/")
                && root.join(rel).exists()
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "retired license files still present:\n  {}",
        offenders.join("\n  ")
    );
}
