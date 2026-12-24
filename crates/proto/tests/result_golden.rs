// SPDX-License-Identifier: AGPL-3.0-only

//! The `rgy.result.v1` schema is FROZEN, and this pins it.
//!
//! The schema is a contract between the retrieval path and everything that
//! reads it: the terminal UI, the scripts, and the agents. A field that
//! changes shape, a field that disappears, a score that moves from a
//! number to a string -- each of those breaks a reader that was written
//! against the old shape, and the reader is usually not in this tree.
//!
//! So the document is DATA, and the data is pinned here: the golden file
//! is the document, and the test parses it and checks that every field
//! lands where the schema says it lands.
//!
//! A change to the golden is a change to the schema. It needs a new
//! schema name -- `rgy.result.v2` -- and the readers that care about the
//! old one, and not a regenerated file.

use rgy_proto::result::{ResultSetV1, parse_result_set};

/// The frozen document.
const GOLDEN: &str = include_str!("result.v1.json");

#[test]
fn the_golden_document_parses() {
    let set = parse_result_set(GOLDEN).expect("the golden parses");
    assert_eq!(set.schema, "rgy.result.v1");
    assert_eq!(set.total, 2);
    assert_eq!(set.results.len(), 2);
}

#[test]
fn every_field_lands_where_the_schema_says() {
    let set: ResultSetV1 = parse_result_set(GOLDEN).expect("the golden parses");

    let first = &set.results[0];
    assert_eq!(first.rank, 1);
    assert_eq!(first.id, 42);
    assert_eq!(first.path, "C:/docs/samba-idmap.md");
    assert_eq!(first.ordinal, 3);
    assert_eq!(first.byte_offset, 4096);
    assert_eq!(first.byte_len, 148);
    assert_eq!(first.section, "Idmap configuration");
    assert!((first.score - 1.45).abs() < 1e-9);
    assert!((first.lexical - 1.2).abs() < 1e-9);
    assert!((first.semantic - 0.9).abs() < 1e-9);
    assert!((first.rerank - 0.5).abs() < 1e-9);
    assert!(!first.stale);

    let second = &set.results[1];
    assert_eq!(second.rank, 2);
    assert_eq!(second.id, 43);
    assert_eq!(second.path, "C:/docs/nginx-tls.md");
    assert_eq!(second.ordinal, 0);
    assert_eq!(second.byte_offset, 0);
    assert_eq!(second.byte_len, 512);
    assert_eq!(second.section, "");
    assert!(second.stale, "the stale flag is the point of the field");
}

#[test]
fn the_document_is_one_line() {
    // The writer emits one document on one line, and a reader that expects
    // a line reads a line. The golden is therefore one line.
    assert_eq!(
        GOLDEN.trim().lines().count(),
        1,
        "the golden is one document on one line"
    );
}
