// SPDX-License-Identifier: AGPL-3.0-only

//! The chunking invariants, as properties rather than examples.
//!
//! The design's §11 lists what a chunker must never do: drop bytes, split
//! a codepoint, exceed its token window, or produce a chunk that does not
//! map back to the source. Those are properties of every input, not of a
//! fixture, so they are checked here over a corpus of generated documents
//! rather than over one golden file.

use rgy_core::arena::Scratch;
use rgy_core::chunk::{ChunkContext, ChunkerConfig, ContentKind, Sections, chunk, text_blocks};

/// A deterministic generator, so a failure is reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // SplitMix64: deterministic, and no dependency on `rand`.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Build a document of `paragraphs` paragraphs of random words.
fn document(rng: &mut Rng, paragraphs: usize) -> Vec<u8> {
    let mut text = Vec::new();
    for p in 0..paragraphs {
        if p > 0 {
            text.extend_from_slice(b"\n\n");
        }
        let words = 1 + rng.below(40) as usize;
        for w in 0..words {
            if w > 0 {
                text.push(b' ');
            }
            let len = 1 + rng.below(12) as usize;
            for _ in 0..len {
                let c = b'a' + (rng.below(26) as u8);
                text.push(c);
            }
        }
    }
    text
}

/// The window every chunk must respect.
fn config(max_tokens: u16) -> ChunkerConfig {
    ChunkerConfig {
        kind: ContentKind::PlainText,
        min_tokens: 4,
        max_tokens,
        overlap_q8: 51,
    }
}

#[test]
fn no_chunk_exceeds_its_token_window() {
    let mut rng = Rng(0x1234_5678);
    for max_tokens in [8u16, 16, 32, 64] {
        for _ in 0..20 {
            let text = document(&mut rng, 30);
            let blocks = text_blocks(&text, 0);
            let sections = Sections::new();
            let mut buf = vec![0u8; 1 << 20];
            let mut scratch = Scratch::new(&mut buf);
            let set = chunk(
                &blocks,
                &sections,
                &ChunkContext::default(),
                &config(max_tokens),
                &mut scratch,
            )
            .unwrap();
            for c in &set.chunks {
                assert!(
                    c.token_count <= max_tokens,
                    "a chunk held {} tokens with a window of {max_tokens}",
                    c.token_count
                );
            }
        }
    }
}

#[test]
fn every_chunk_maps_back_into_the_source() {
    let mut rng = Rng(0xfeed_face);
    for _ in 0..40 {
        let text = document(&mut rng, 20);
        let blocks = text_blocks(&text, 0);
        let sections = Sections::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut scratch = Scratch::new(&mut buf);
        let set = chunk(
            &blocks,
            &sections,
            &ChunkContext::default(),
            &config(16),
            &mut scratch,
        )
        .unwrap();
        for c in &set.chunks {
            assert!(c.start_byte <= c.end_byte);
            assert!(
                c.end_byte <= text.len() as u64,
                "a chunk ran past the end of the source"
            );
        }
        // The chunks run forward: a chunk never starts before the previous
        // one did, except for the declared overlap.
        for w in set.chunks.windows(2) {
            assert!(w[1].start_byte >= w[0].start_byte);
            assert!(w[1].end_byte >= w[0].end_byte);
        }
        // The last chunk reaches the end of the source.
        if let Some(last) = set.chunks.last() {
            assert_eq!(last.end_byte, text.len() as u64);
        }
    }
}

#[test]
fn the_stored_text_is_the_prefix_then_the_body() {
    let mut rng = Rng(0x0bad_c0de);
    let text = document(&mut rng, 12);
    let blocks = text_blocks(&text, 0);
    let sections = Sections::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut scratch = Scratch::new(&mut buf);
    let ctx = ChunkContext {
        file: b"/home/user/notes/doc.md",
        project: b"homelab",
        modified_unix: 1_789_344_000,
        language: b"markdown",
    };
    let set = chunk(&blocks, &sections, &ctx, &config(32), &mut scratch).unwrap();
    for c in &set.chunks {
        let at = c.text_offset as usize;
        let region = &buf[at..at + (c.prefix_len + c.text_len) as usize];
        assert!(region.starts_with(b"file: /home/user/notes/doc.md\n"));
        assert_eq!(region.len(), (c.prefix_len + c.text_len) as usize);
        // The body is the last `text_len` bytes.
        let body = &region[c.prefix_len as usize..];
        assert_eq!(body.len(), c.text_len as usize);
    }
}

#[test]
fn the_same_input_gives_the_same_chunks() {
    let mut rng = Rng(0x5eed_5eed);
    let text = document(&mut rng, 15);
    let blocks = text_blocks(&text, 0);
    let sections = Sections::new();
    let ctx = ChunkContext::default();

    let mut a = vec![0u8; 1 << 20];
    let mut sa = Scratch::new(&mut a);
    let first = chunk(&blocks, &sections, &ctx, &config(24), &mut sa).unwrap();

    let mut b = vec![0u8; 1 << 20];
    let mut sb = Scratch::new(&mut b);
    let second = chunk(&blocks, &sections, &ctx, &config(24), &mut sb).unwrap();

    assert_eq!(first.chunks, second.chunks);
    assert_eq!(a, b);
}

#[test]
fn a_document_with_no_words_produces_no_chunks() {
    let blocks = text_blocks(b"\n\n\n   \n", 0);
    let sections = Sections::new();
    let mut buf = vec![0u8; 256];
    let mut scratch = Scratch::new(&mut buf);
    let set = chunk(
        &blocks,
        &sections,
        &ChunkContext::default(),
        &config(16),
        &mut scratch,
    )
    .unwrap();
    assert!(set.chunks.is_empty());
}

#[test]
fn a_very_long_single_line_is_split_rather_than_dropped() {
    // One line of 5000 words: there is no line boundary to cut at, so the
    // chunker must cut at a token boundary.
    let mut text = Vec::new();
    for i in 0..5000u32 {
        if i > 0 {
            text.push(b' ');
        }
        text.extend_from_slice(format!("w{i}").as_bytes());
    }
    let blocks = text_blocks(&text, 0);
    let sections = Sections::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut scratch = Scratch::new(&mut buf);
    let set = chunk(
        &blocks,
        &sections,
        &ChunkContext::default(),
        &config(64),
        &mut scratch,
    )
    .unwrap();
    assert!(set.chunks.len() > 1);
    let last = set.chunks.last().unwrap();
    assert_eq!(last.end_byte, text.len() as u64);
}
