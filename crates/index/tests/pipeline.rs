// SPDX-License-Identifier: AGPL-3.0-only

//! The ingestion pipeline, over an in-memory machine.
//!
//! The coordinator's whole value is in its **decisions**: what it decides
//! NOT to re-extract, and in what order it commits. Those decisions are
//! what these tests are about; the filesystem, the change source and the
//! extractor are fakes, so the assertions are about the pipeline and not
//! about the machine.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use rgy_core::traits::{
    ChangeEvent, ChangeKind, ChangeSink, ContentHash, ContentHasher, ExtractedSpan, Extractor,
    FileMetadata, FileSystem, Fnv128Hasher, MediaType, PathRef, SpanKind, TextSink,
};
use rgy_index::coordinator::Coordinator;

// ---- the fakes ------------------------------------------------------------

/// An in-memory filesystem.
///
/// The contents are behind a `RefCell` because the coordinator holds a
/// shared reference to the filesystem while the test changes the world
/// underneath it: that is the whole shape of a background indexer.
/// One file: its bytes and its modification time.
type MemFile = (Vec<u8>, u64);

#[derive(Default)]
struct MemFs {
    files: RefCell<BTreeMap<Vec<u8>, MemFile>>,
    stat_calls: Cell<u32>,
    read_calls: Cell<u32>,
}

impl MemFs {
    fn put(&self, path: &[u8], body: &[u8], mtime: u64) {
        self.files
            .borrow_mut()
            .insert(path.to_vec(), (body.to_vec(), mtime));
    }

    fn remove(&self, path: &[u8]) {
        self.files.borrow_mut().remove(path);
    }
}

impl FileSystem for MemFs {
    type Error = std::io::Error;

    fn stat(&self, path: PathRef<'_>) -> Result<FileMetadata, Self::Error> {
        self.stat_calls.set(self.stat_calls.get() + 1);
        let key = path.as_bytes().to_vec();
        let (body, mtime) = {
            let files = self.files.borrow();
            let entry = files
                .get(&key)
                .ok_or_else(|| std::io::Error::other("no such file"))?;
            (entry.0.len() as u64, entry.1)
        };
        Ok(FileMetadata {
            size: body,
            mtime_ns: mtime,
            ctime_ns: mtime,
            volume_id: 1,
            file_number: 7,
            mode: 0o644,
            is_dir: false,
        })
    }

    fn read_at(
        &self,
        path: PathRef<'_>,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, Self::Error> {
        self.read_calls.set(self.read_calls.get() + 1);
        let key = path.as_bytes().to_vec();
        let at = offset as usize;
        let body = {
            let files = self.files.borrow();
            let entry = files
                .get(&key)
                .ok_or_else(|| std::io::Error::other("no such file"))?;
            if at >= entry.0.len() {
                return Ok(0);
            }
            let n = buf.len().min(entry.0.len() - at);
            buf[..n].copy_from_slice(&entry.0[at..at + n]);
            n
        };
        Ok(body)
    }

    fn stream_range(
        &self,
        _path: PathRef<'_>,
        _offset: u64,
        _len: usize,
        _sink: &mut dyn rgy_core::traits::ReadSink,
    ) -> Result<u64, Self::Error> {
        Ok(0)
    }
}

/// A change source with a queue of events.
#[derive(Default)]
struct MemChange {
    events: Vec<ChangeEvent>,
}

impl rgy_core::traits::ChangeSource for MemChange {
    type Error = std::io::Error;

    fn poll(&mut self, budget: usize, out: &mut dyn ChangeSink) -> Result<usize, Self::Error> {
        let take = budget.min(self.events.len());
        for event in self.events.drain(..take) {
            out.push(event)
                .map_err(|_| std::io::Error::other("refused"))?;
        }
        Ok(take)
    }
}

/// An extractor that hands the input back as one span.
#[derive(Default)]
struct MemExtractor {
    calls: Cell<u32>,
}

impl Extractor for MemExtractor {
    type Error = std::io::Error;

    fn supports(&self, _media: MediaType, _head: &[u8]) -> bool {
        true
    }

    fn extract(
        &self,
        input: &[u8],
        sink: &mut dyn TextSink,
    ) -> Result<rgy_core::traits::ExtractionStats, Self::Error> {
        self.calls.set(self.calls.get() + 1);
        sink.on_span(ExtractedSpan {
            text: input,
            start_byte: 0,
            end_byte: input.len() as u64,
            page: 0,
            sheet: 0,
            attachment_id: 0,
            section_id: 0,
            language: 0,
            kind: SpanKind::Body,
            confidence: 100,
        })
        .map_err(|_| std::io::Error::other("refused"))?;
        Ok(rgy_core::traits::ExtractionStats {
            spans: 1,
            bytes_in: input.len() as u64,
            bytes_out: input.len() as u64,
        })
    }
}

/// The core's own content hash.
struct Hasher;

impl ContentHasher for Hasher {
    fn hash(&self, bytes: &[u8]) -> ContentHash {
        Fnv128Hasher.hash(bytes)
    }
    fn hash_parts(&self, parts: &[&[u8]]) -> ContentHash {
        Fnv128Hasher.hash_parts(parts)
    }
    fn name(&self) -> &'static str {
        "fnv1a-128"
    }
}

// ---- the tests ------------------------------------------------------------

fn event(file_id: u64, path: &[u8], kind: ChangeKind) -> ChangeEvent {
    ChangeEvent {
        kind,
        path: rgy_core::traits::PathBytes(path.to_vec()),
        old_path: None,
        file_id: Some(file_id),
        seq: file_id,
        observed_ns: 0,
    }
}

struct Machine {
    fs: MemFs,
    change: MemChange,
    extractor: MemExtractor,
}

fn machine() -> Machine {
    Machine {
        fs: MemFs::default(),
        change: MemChange::default(),
        extractor: MemExtractor::default(),
    }
}

#[test]
fn a_new_file_is_extracted_and_chunked() {
    let mut m = machine();
    m.fs.put(b"/a.md", b"alpha beta gamma delta epsilon", 1);
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Created));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    assert_eq!(c.poll(&mut m.change, 16).unwrap(), 1);

    let report = c.drain(16).unwrap();
    assert_eq!(report.extracted, 1);
    assert_eq!(report.chunks, 1);
    assert_eq!(c.indexed.len(), 1);
    assert_eq!(c.eligible_chunks, 1);
}

#[test]
fn an_unchanged_file_is_not_read_again() {
    let mut m = machine();
    m.fs.put(b"/a.md", b"alpha beta gamma", 1);
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Created));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    c.poll(&mut m.change, 16).unwrap();
    c.drain(16).unwrap();
    let extracts = m.extractor.calls.get();
    let reads = m.fs.read_calls.get();

    // The same event again, with nothing changed.
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Modified));
    c.poll(&mut m.change, 16).unwrap();
    let report = c.drain(16).unwrap();
    assert_eq!(report.unchanged, 1);
    assert_eq!(report.extracted, 0);
    assert_eq!(m.extractor.calls.get(), extracts, "the extractor ran again");
    assert_eq!(m.fs.read_calls.get(), reads, "the file was read again");
}

#[test]
fn a_changed_file_is_extracted_again() {
    let mut m = machine();
    m.fs.put(b"/a.md", b"alpha beta gamma", 1);
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Created));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    c.poll(&mut m.change, 16).unwrap();
    c.drain(16).unwrap();

    // The file changes: the same length, a new mtime.
    m.fs.put(b"/a.md", b"delta epsilon zeta", 2);
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Modified));
    c.poll(&mut m.change, 16).unwrap();
    let report = c.drain(16).unwrap();
    assert_eq!(report.extracted, 1);
    assert_eq!(m.extractor.calls.get(), 2);
}

#[test]
fn an_extractor_bump_re_extracts_an_unchanged_file() {
    let mut m = machine();
    m.fs.put(b"/a.md", b"alpha beta gamma", 1);
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Created));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    c.poll(&mut m.change, 16).unwrap();
    c.drain(16).unwrap();

    // The extractor is upgraded: the same bytes now render differently.
    c.extractor_version = 2;
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Modified));
    c.poll(&mut m.change, 16).unwrap();
    let report = c.drain(16).unwrap();
    assert_eq!(report.extracted, 1, "an extractor bump must re-extract");
}

#[test]
fn a_deleted_file_leaves_the_index() {
    let mut m = machine();
    m.fs.put(b"/a.md", b"alpha beta gamma", 1);
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Created));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    c.poll(&mut m.change, 16).unwrap();
    c.drain(16).unwrap();
    assert_eq!(c.indexed.len(), 1);

    m.fs.remove(b"/a.md");
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Deleted));
    c.poll(&mut m.change, 16).unwrap();
    c.drain(16).unwrap();
    assert!(c.indexed.is_empty(), "the deleted file is still indexed");
}

#[test]
fn the_coverage_is_computed_from_what_was_embedded() {
    let mut m = machine();
    m.fs.put(b"/a.md", b"alpha beta gamma", 1);
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Created));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    c.poll(&mut m.change, 16).unwrap();
    c.drain(16).unwrap();

    assert_eq!(c.coverage_permille(), 0, "nothing is embedded yet");
    assert!(!c.semantic_ready());

    // The semantic arm catches up.
    c.embedded_chunks = c.eligible_chunks;
    assert_eq!(c.coverage_permille(), 1000);
    assert!(c.semantic_ready());
    assert_eq!(c.coverage().files_total, 1);
}

#[test]
fn a_file_that_was_never_indexed_is_extracted() {
    let mut m = machine();
    m.fs.put(b"/a.md", b"alpha", 1);
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Modified));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    c.poll(&mut m.change, 16).unwrap();
    let report = c.drain(16).unwrap();
    assert_eq!(report.extracted, 1);
    assert_eq!(report.unchanged, 0);
}

#[test]
fn a_rules_change_re_extracts_an_unchanged_file() {
    let mut m = machine();
    m.fs.put(b"/a.md", b"alpha beta gamma", 1);
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Created));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    c.poll(&mut m.change, 16).unwrap();
    c.drain(16).unwrap();

    // The chunking rules change: the boundaries move even though the text
    // did not.
    c.rules_hash = 99;
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Modified));
    c.poll(&mut m.change, 16).unwrap();
    let report = c.drain(16).unwrap();
    assert_eq!(report.extracted, 1, "a rules change must re-chunk");
}

#[test]
fn a_sync_produces_a_searchable_lexical_segment() {
    let mut m = machine();
    m.fs.put(b"/a.md", b"samba mounts after the idmap change", 1);
    m.fs.put(b"/b.md", b"nginx tls handshake configuration", 2);
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Created));
    m.change
        .events
        .push(event(2, b"/b.md", ChangeKind::Created));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    c.poll(&mut m.change, 16).unwrap();
    let report = c.drain(64).unwrap();
    assert_eq!(report.extracted, 2);
    assert_eq!(report.chunks, 2);

    // The chunk records name their source bytes.
    let (chunks, _text) = c.chunk_set();
    assert_eq!(chunks.len(), 2);
    assert!(chunks[0].end_byte > chunks[0].start_byte);
    assert_ne!(chunks[0].chunk_id, chunks[1].chunk_id);

    // And the lexical segment answers a query.
    let payload = c.lexical_payload();
    let segment = rgy_core::lexical::LexicalSegment::new(&payload).unwrap();
    let terms = rgy_core::token::folded_terms(b"samba idmap");
    let refs: Vec<&[u8]> = terms.iter().map(|t| t.as_slice()).collect();
    let hits = segment.search(&refs, &[256; 8]);
    assert_eq!(hits.len(), 1, "only the samba document holds those terms");
    // The hit is the chunk that holds them.
    let slot = hits[0].doc_id as u32;
    let doc = segment.doc(slot).unwrap();
    assert_eq!(doc.chunk_id, chunks[0].chunk_id);
}

#[test]
fn the_knowledge_of_a_file_is_what_it_defines_and_imports() {
    let mut m = machine();
    m.fs.put(
        b"/app.rs",
        b"use mylib::load_config;\n\nfn load_config() -> u8 { 1 }\n",
        1,
    );
    m.change
        .events
        .push(event(1, b"/app.rs", ChangeKind::Created));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    c.poll(&mut m.change, 16).unwrap();
    c.drain(64).unwrap();

    let file_id = *c.paths.keys().next().expect("the file is indexed");
    let defines = c
        .definitions
        .get(&file_id)
        .expect("the definitions are there");
    assert!(
        defines.iter().any(|d| d == b"load_config"),
        "the file defines load_config: {defines:?}"
    );
    let imports = c.imports.get(&file_id).expect("the imports are there");
    assert!(
        imports.iter().any(|i| i == b"mylib"),
        "the file imports mylib: {imports:?}"
    );
}

#[test]
fn a_file_that_defines_nothing_still_knows_what_it_imports() {
    // The knowledge is per FILE, so a file with imports and no definitions
    // is a file the knowledge index must still hold.
    let mut m = machine();
    m.fs.put(b"/app.rs", b"use mylib::load_config;\n", 1);
    m.change
        .events
        .push(event(1, b"/app.rs", ChangeKind::Created));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    c.poll(&mut m.change, 16).unwrap();
    c.drain(64).unwrap();

    let file_id = *c.paths.keys().next().expect("the file is indexed");
    let imports = c.imports.get(&file_id).expect("the imports are there");
    assert!(
        imports.iter().any(|i| i == b"mylib"),
        "the file imports mylib: {imports:?}"
    );
}

#[test]
fn a_query_finds_the_document_that_holds_its_terms() {
    let mut m = machine();
    m.fs.put(b"/a.md", b"samba share permissions denied", 1);
    m.fs.put(b"/b.md", b"nginx tls handshake configuration", 2);
    m.change
        .events
        .push(event(1, b"/a.md", ChangeKind::Created));
    m.change
        .events
        .push(event(2, b"/b.md", ChangeKind::Created));

    let mut c = Coordinator::new(&m.fs, &m.extractor, &Hasher);
    c.poll(&mut m.change, 16).unwrap();
    c.drain(64).unwrap();

    let payload = c.lexical_payload();
    let segment = rgy_core::lexical::LexicalSegment::new(&payload).unwrap();
    let terms = rgy_core::token::folded_terms(b"permissions denied");
    let refs: Vec<&[u8]> = terms.iter().map(|t| t.as_slice()).collect();
    let hits = segment.search(&refs, &[256; 8]);
    assert_eq!(hits.len(), 1);
    let (chunks, _) = c.chunk_set();
    let doc = segment.doc(hits[0].doc_id as u32).unwrap();
    assert_eq!(doc.chunk_id, chunks[0].chunk_id);
}
