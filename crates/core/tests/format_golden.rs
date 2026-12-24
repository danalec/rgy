// SPDX-License-Identifier: AGPL-3.0-only

//! The core's on-disk formats are contracts, and this pins them.
//!
//! Three structures are fixed here byte for byte: the `.rgyseg` segment
//! header, the generation manifest head, and the encoded configuration.
//! They are data, not code, so a reader from another build must find them
//! exactly as they are written here.
//!
//! The segment header and the manifest head are both one cache line, and
//! the configuration is a fixed 96 bytes: none of the three carries a
//! stored offset that a reader must trust, and every one of them is
//! checksummed, so a torn write is refused rather than misread.
//!
//! Regenerate with `RGY_FORMAT_WRITE=1 cargo test -p rgy-core --test
//! format_golden`. A change to the golden is a change to the format and
//! needs a version bump and a migration, not a regenerated file.

use rgy_core::config::{CONFIG_ENCODED_LEN, EncodedConfig};
use rgy_core::format::{
    FormatVersion, ManifestHead, SEGMENT_HEADER_LEN, SegmentHeader, SegmentKind,
};
use rgy_core::traits::CoreConfig;

/// The three structures, back to back.
const GOLDEN: &[u8] = include_bytes!("format.expected");

fn build() -> Vec<u8> {
    let mut out = Vec::new();

    let header = SegmentHeader {
        kind: SegmentKind::Chunk,
        flags: 0b0101,
        version: FormatVersion::CURRENT,
        generation: 42,
        record_count: 1_234,
        payload_len: 65_536,
        payload_crc32: 0xdead_beef,
    };
    out.extend_from_slice(&header.encode());

    let manifest = ManifestHead {
        version: FormatVersion::CURRENT,
        generation: 42,
        wal_seq: 9_001,
        segment_count: 4,
        embedded_chunks: 122_914,
        eligible_chunks: 124_913,
        last_full_scan: 1_762_000_000,
    };
    out.extend_from_slice(&manifest.encode());

    let config = EncodedConfig::encode(&CoreConfig::DEFAULT).unwrap();
    out.extend_from_slice(config.as_bytes());

    out
}

#[test]
fn the_formats_are_what_the_golden_says() {
    let built = build();
    assert_eq!(built.len(), SEGMENT_HEADER_LEN + 64 + CONFIG_ENCODED_LEN);
    if std::env::var("RGY_FORMAT_WRITE").is_ok() {
        std::fs::write(
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/format.expected"),
            &built,
        )
        .expect("the golden is written");
    }
    assert_eq!(
        built.as_slice(),
        GOLDEN,
        "the format changed; bump the version"
    );
}

#[test]
fn each_structure_round_trips_on_its_own() {
    let built = build();
    let header = SegmentHeader::decode(&built[..SEGMENT_HEADER_LEN]).unwrap();
    assert_eq!(header.kind, SegmentKind::Chunk);
    assert_eq!(header.generation, 42);
    assert_eq!(header.record_count, 1_234);
    assert_eq!(header.payload_len, 65_536);
    assert_eq!(header.payload_crc32, 0xdead_beef);

    let manifest =
        ManifestHead::decode(&built[SEGMENT_HEADER_LEN..SEGMENT_HEADER_LEN + 64]).unwrap();
    assert_eq!(manifest.generation, 42);
    assert_eq!(manifest.segment_count, 4);
    assert_eq!(manifest.coverage_permille(), 984);

    let config = rgy_core::config::decode_config(&built[SEGMENT_HEADER_LEN + 64..]).unwrap();
    assert_eq!(config, CoreConfig::DEFAULT);
}
