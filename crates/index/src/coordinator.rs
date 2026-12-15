// SPDX-License-Identifier: Apache-2.0

//! The coordinator.
//!
//! The loop is short and the decisions are all made before the expensive
//! part: a change event becomes a work item, a work item is compared with
//! what the index already holds, and only a file that genuinely changed is
//! read, extracted and chunked.
//!
//! # The extracted text is copied, not borrowed
//!
//! The extractor's spans borrow from the bytes it was given, so a sink
//! cannot hold them past the call. The coordinator therefore **copies** the
//! text into a buffer it owns as the spans arrive, records the provenance
//! as offsets into that buffer, and chunks it afterwards. The alternative —
//! keeping the spans and borrowing later — would mean the extractor and the
//! chunker were in one call, and the chunker would have to be written
//! against a borrow it cannot outlive.

use alloc::collections::BTreeMap;
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::hash::Hasher;

use rgy_core::arena::Scratch;
use rgy_core::bm25::Bm25;
use rgy_core::chunk::{Block, ChunkContext, ChunkerConfig, ContentKind, Sections, chunk};
use rgy_core::format::{ChunkRecord128, EntityRecord, FileRecord, FileState};
use rgy_core::ingest::{Decision, DecisionKey, Queue, WorkItem, WorkKind};
use rgy_core::lexical::{LexicalBuilder, LexicalDoc, Posting};
use rgy_core::traits::{
    ChangeEvent, ChangeKind, ChangeSource, ContentHash, ContentHasher, Coverage, Embedder,
    ExtractedSpan, Extractor, FileSystem, PathRef, TextSink,
};

use crate::report::SyncReport;

/// The largest file the coordinator will read.
///
/// The adapters cap a file at 4 MiB of rendered text; the raw bytes are
/// capped higher because a large file may still be worth hashing. Beyond
/// this the file is indexed by name and metadata only, and counted as
/// unextracted rather than silently skipped.
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Why a pass failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexError {
    /// The filesystem failed.
    FileSystem,
    /// The change source failed.
    ChangeSource,
    /// The extractor failed.
    Extractor,
    /// The configuration is not usable.
    BadConfig(&'static str),
}

impl core::fmt::Display for IndexError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            Self::FileSystem => "the filesystem failed",
            Self::ChangeSource => "the change source failed",
            Self::Extractor => "the extractor failed",
            Self::BadConfig(why) => why,
        };
        f.write_str(s)
    }
}

/// What the coordinator knows about one indexed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexedFile {
    pub decision: DecisionKey,
    pub metadata_signature: u64,
    pub chunk_count: u32,
}

/// One extracted span, with the text copied out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OwnedSpan {
    /// The text's range in the coordinator's own buffer.
    at: u32,
    len: u32,
    /// The span's range in the ORIGINAL file.
    start_byte: u64,
    end_byte: u64,
    page: u32,
    sheet: u16,
    attachment_id: u32,
    kind: rgy_core::traits::SpanKind,
}

/// The coordinator.
pub struct Coordinator<'a, E: core::fmt::Display + 'static, X: core::fmt::Display + 'static = E> {
    pub fs: &'a dyn FileSystem<Error = E>,
    /// The extractor, whose error type is its OWN.
    ///
    /// The filesystem and the extractor are different kinds of thing: one
    /// talks to the operating system and the other to a file's format, and
    /// they have no reason to agree on how they report a failure. The
    /// default is the filesystem's, so a caller with one error type
    /// everywhere does not have to say so twice.
    pub extractor: &'a dyn Extractor<Error = X>,
    pub hasher: &'a dyn ContentHasher,
    /// What is indexed, by file identity.
    pub indexed: BTreeMap<u64, IndexedFile>,
    /// The path of each file the coordinator has seen.
    pub paths: BTreeMap<u64, Vec<u8>>,
    /// The files that are GONE, by identity.
    ///
    /// A file that was deleted is not indexed any more, but the index that
    /// is about to be published still holds its terms, its chunks, its
    /// entities and its vectors -- the merge keeps everything except the
    /// files this run re-indexed, and a deleted file is not one of them.
    /// So the deletion has to be NAMED, or the index answers with a file
    /// that no longer exists: a reader who opens the result finds nothing
    /// there, and the tool said the file was there.
    ///
    /// This is the set of identities whose old records must not survive
    /// the merge.
    pub deleted: BTreeSet<u64>,
    /// The pending work.
    pub queue: Queue,
    /// The section table of the file being chunked.
    pub sections: Sections,
    /// The chunking configuration.
    pub config: ChunkerConfig,
    /// The synthetic context.
    pub context: ChunkContext<'a>,
    /// The rules hash: the chunking rules' identity.
    pub rules_hash: u64,
    /// The extractor's version.
    pub extractor_version: u16,
    /// How many chunks are eligible for a vector.
    pub eligible_chunks: u64,
    /// How many chunks have a vector.
    pub embedded_chunks: u64,
    /// The chunk records the run produced, in order.
    pub chunks: Vec<ChunkRecord128>,
    /// The chunk store's text arena: the chunks' bodies, back to back.
    pub text: Vec<u8>,
    /// The lexical segment under construction.
    pub lexical: LexicalBuilder,
    /// The embedder, when there is one.
    ///
    /// The dense arm is OPTIONAL: a coordinator with no embedder produces a
    /// lexical index and says so, rather than producing vectors from
    /// nothing.
    pub embedder: Option<&'a dyn Embedder>,
    /// The vectors this run produced, and the chunk each belongs to.
    pub vectors: Vec<(u64, Vec<f32>)>,
    /// Content-hash (`text_hash`) -> embedding cache so unchanged chunks skip re-embedding.
    pub vector_cache: BTreeMap<[u8; 32], Vec<f32>>,
    /// Input compaction applied before calling the embedder (default `None`).
    pub compact_mode: rgy_core::compact::CompactMode,
    /// Optional model token ceiling; when set, longer chunks use Parent-Child sub-windows.
    pub embed_max_tokens: Option<u16>,
    /// Whether lexical indexing appends PT-BR/ES/EN morphological stems (`~<stem>`).
    pub enable_stemming: bool,
    /// Maximum entries kept in [`Self::vector_cache`] (`0` disables caching).
    pub max_vector_cache: usize,
    /// Reusable chunker scratch arena (lazily sized to 1 MiB once).
    scratch_arena: Vec<u8>,
    /// Bounded entity-value deduplication table (`value -> offset` in `entity_values`).
    entity_value_offsets: BTreeMap<Vec<u8>, u32>,
    /// The entity records the run produced, and the values they point into.
    ///
    /// The entities are what the KNOWLEDGE index is made of: the symbols a
    /// chunk mentions, the paths it names, the URLs it links. They are kept
    /// apart from the lexical index on purpose -- the lexical index
    /// answers "which text contains these words", and this answers "which
    /// files are about the same thing".
    pub entities: Vec<EntityRecord>,
    /// The entities' values, back to back.
    pub entity_values: Vec<u8>,
    /// The symbols each file DEFINES, folded.
    ///
    /// A definition is a definition FORM and not merely a word, and the
    /// difference is what makes "who references this" a question with an
    /// answer.
    pub definitions: BTreeMap<u64, Vec<Vec<u8>>>,
    /// The modules each file IMPORTS, folded.
    pub imports: BTreeMap<u64, Vec<Vec<u8>>>,
}

impl<'a, E: core::fmt::Display + 'static, X: core::fmt::Display + 'static> Coordinator<'a, E, X> {
    /// A coordinator with nothing indexed.
    pub fn new(
        fs: &'a dyn FileSystem<Error = E>,
        extractor: &'a dyn Extractor<Error = X>,
        hasher: &'a dyn ContentHasher,
    ) -> Self {
        Self {
            fs,
            extractor,
            hasher,
            indexed: BTreeMap::new(),
            paths: BTreeMap::new(),
            deleted: BTreeSet::new(),
            queue: Queue::new(),
            sections: Sections::new(),
            config: ChunkerConfig::for_kind(ContentKind::PlainText),
            context: ChunkContext::default(),
            rules_hash: 0,
            extractor_version: 1,
            eligible_chunks: 0,
            embedded_chunks: 0,
            chunks: Vec::new(),
            text: Vec::new(),
            lexical: LexicalBuilder::new(Bm25::DEFAULT),
            embedder: None,
            vectors: Vec::new(),
            vector_cache: BTreeMap::new(),
            compact_mode: rgy_core::compact::CompactMode::None,
            embed_max_tokens: None,
            enable_stemming: true,
            max_vector_cache: 16_384,
            scratch_arena: Vec::new(),
            entity_value_offsets: BTreeMap::new(),
            entities: Vec::new(),
            entity_values: Vec::new(),
            definitions: BTreeMap::new(),
            imports: BTreeMap::new(),
        }
    }

    /// Read the change source and turn its events into work.
    ///
    /// The change source is a transient collaborator rather than a member:
    /// the coordinator does not keep it, so a caller may hold the handle it
    /// needs and the source does not outlive the poll.
    pub fn poll(
        &mut self,
        change: &mut dyn ChangeSource<Error = E>,
        budget: usize,
    ) -> Result<u32, IndexError> {
        let mut events: Vec<ChangeEvent> = Vec::new();
        change
            .poll(
                budget,
                &mut Collector {
                    events: &mut events,
                },
            )
            .map_err(|_| IndexError::ChangeSource)?;
        let count = events.len() as u32;
        for event in events {
            self.enqueue(event);
        }
        Ok(count)
    }

    /// Turn one change event into work.
    ///
    /// A delete removes the file's record; a create or a modification
    /// enqueues a stat, which is the cheap check that decides whether
    /// anything more is needed at all.
    pub fn enqueue(&mut self, event: ChangeEvent) {
        let Some(file_id) = event.file_id else {
            return;
        };
        if event.kind == ChangeKind::Deleted {
            self.indexed.remove(&file_id);
            self.paths.remove(&file_id);
            // The file is gone, and the index that is about to be published
            // still holds its records: the merge keeps everything except
            // the files this run re-indexed. So the deletion is NAMED
            // here, or the published index answers with a file that no
            // longer exists.
            self.deleted.insert(file_id);
            let item = WorkItem::new(
                WorkKind::Tombstone {
                    chunk: [0u8; 32],
                    generation: 0,
                },
                event.observed_ns,
            );
            self.queue.push(item);
            return;
        }
        self.paths.insert(file_id, event.path.0);
        let item = WorkItem::new(
            WorkKind::Stat {
                dev: file_id,
                ino: 0,
            },
            event.observed_ns,
        );
        self.queue.push(item);
    }

    /// Do one piece of work.
    pub fn step(&mut self) -> Result<Option<SyncReport>, IndexError> {
        let Some(item) = self.queue.pop(0) else {
            return Ok(None);
        };
        let mut report = SyncReport::default();
        match item.kind {
            WorkKind::Stat { dev, .. } => {
                report.stat = 1;
                match self.compare(dev) {
                    Ok(Decision::Unchanged) => report.unchanged = 1,
                    Ok(_) => {
                        let hash = WorkKind::Hash { dev, ino: 0 };
                        self.queue.push(WorkItem::new(hash, item.enqueued_ms));
                    }
                    Err(_) => report.failed = 1,
                }
            }
            WorkKind::Hash { dev, .. } => {
                report.hashed = 1;
                match self.hash_file(dev) {
                    Ok(hash) => {
                        let extract = WorkKind::Extract { dev, ino: 0, hash };
                        self.queue.push(WorkItem::new(extract, item.enqueued_ms));
                    }
                    Err(_) => report.failed = 1,
                }
            }
            WorkKind::Extract { dev, hash, .. } => {
                report.extracted = 1;
                match self.extract(dev, hash) {
                    Ok(chunks) => {
                        report.chunks = chunks;
                        report.embed_intents = chunks;
                        self.eligible_chunks += u64::from(chunks);
                    }
                    Err(_) => report.failed = 1,
                }
            }
            WorkKind::CommitLex { .. } => {}
            WorkKind::Embed { .. } => {
                self.embedded_chunks += 1;
            }
            WorkKind::Tombstone { .. } => {}
            WorkKind::Sweep { .. } => {}
        }
        self.queue.complete(&item);
        Ok(Some(report))
    }

    /// Run the pipeline until the queue is empty, or `budget` steps are done.
    pub fn drain(&mut self, budget: usize) -> Result<SyncReport, IndexError> {
        let mut total = SyncReport::default();
        for _ in 0..budget {
            match self.step()? {
                Some(report) => total.absorb(report),
                None => break,
            }
        }
        Ok(total)
    }

    /// The chunk records, and the text they point into.
    pub fn chunk_set(&self) -> (&[ChunkRecord128], &[u8]) {
        (&self.chunks, &self.text)
    }

    /// The lexical segment's payload.
    pub fn lexical_payload(&self) -> Vec<u8> {
        self.lexical.finish()
    }

    /// The file records: the identity and the path of every indexed file.
    ///
    /// A result says "this chunk of that file"; the path is what turns the
    /// first half into something a reader can open.
    pub fn file_records(&self) -> Vec<FileRecord> {
        self.paths
            .iter()
            .map(|(file_id, path)| FileRecord {
                file_id: *file_id,
                path: path.clone(),
            })
            .collect()
    }

    /// Restore the state a previous run left.
    ///
    /// This is what makes the index INCREMENTAL: without it every run
    /// starts from nothing, and every file is read again — which is the
    /// whole cost the decision key exists to avoid. With it, a file whose
    /// metadata is unchanged is decided by a `stat` and never read.
    pub fn restore(&mut self, states: &[FileState], paths: &[FileRecord]) {
        for record in paths {
            self.paths.insert(record.file_id, record.path.clone());
        }
        for state in states {
            self.indexed.insert(
                state.file_id,
                IndexedFile {
                    decision: DecisionKey {
                        content_hash: ContentHash(state.content_hash),
                        metadata_signature: state.metadata_signature,
                        extractor_version: state.extractor_version,
                        rules_hash: state.rules_hash,
                    },
                    metadata_signature: state.metadata_signature,
                    chunk_count: state.chunk_count,
                },
            );
        }
    }

    /// The state this run holds, for the next one.
    pub fn file_states(&self) -> Vec<FileState> {
        self.indexed
            .iter()
            .map(|(file_id, file)| FileState {
                file_id: *file_id,
                content_hash: file.decision.content_hash.0,
                metadata_signature: file.metadata_signature,
                extractor_version: file.decision.extractor_version,
                rules_hash: file.decision.rules_hash,
                chunk_count: file.chunk_count,
            })
            .collect()
    }

    /// The files that are GONE, by identity.
    ///
    /// The caller that publishes the index needs them: the merge keeps
    /// everything except the files this run re-indexed, and a file that
    /// was deleted is not one of them. Without this set the published
    /// index answers with a file that no longer exists.
    pub fn deleted_files(&self) -> impl Iterator<Item = u64> + '_ {
        self.deleted.iter().copied()
    }

    /// The index state.
    pub fn coverage(&self) -> Coverage {
        Coverage {
            files_total: self.indexed.len() as u64,
            files_indexed_exact: self.indexed.len() as u64,
            files_indexed_lexical: self.indexed.len() as u64,
            files_indexed_semantic: self.embedded_chunks,
            stale_files: 0,
            last_generation: 0,
            extractor_version: self.extractor_version,
            tokenizer_version: 1,
            index_version: 1,
        }
    }

    /// Semantic coverage in per-mille.
    pub fn coverage_permille(&self) -> u16 {
        if self.eligible_chunks == 0 {
            return 0;
        }
        ((self.embedded_chunks.min(self.eligible_chunks) * 1000) / self.eligible_chunks) as u16
    }

    /// Whether the semantic index may answer.
    pub fn semantic_ready(&self) -> bool {
        self.coverage_permille() >= 950 && self.embedded_chunks == self.eligible_chunks
    }

    /// A chunk's id.
    ///
    /// Content-addressed: the same text in the same place is the same chunk.
    /// The text hash alone would collide across files, so the file and the
    /// ordinal are folded in.
    fn chunk_id_for(&self, file_id: u64, ordinal: u32, text_hash: ContentHash) -> u64 {
        compute_chunk_id(file_id, ordinal, text_hash)
    }

    fn push_entity_value(&mut self, value: &[u8]) -> Option<u32> {
        if let Some(&off) = self.entity_value_offsets.get(value) {
            return Some(off);
        }
        let end = self.entity_values.len().checked_add(value.len())?;
        if end > u32::MAX as usize {
            return None;
        }
        let offset = self.entity_values.len() as u32;
        self.entity_values.extend_from_slice(value);
        if self.entity_value_offsets.len() < 65_536 {
            self.entity_value_offsets.insert(value.to_vec(), offset);
        }
        Some(offset)
    }

    fn ensure_scratch_arena(&mut self, min_bytes: usize) -> &mut [u8] {
        let target = min_bytes.saturating_mul(2).clamp(1 << 20, 64 << 20);
        if self.scratch_arena.len() < target {
            self.scratch_arena.resize(target, 0);
        }
        &mut self.scratch_arena
    }

    /// Release all per-shard accumulated buffers and maps so committed RAM can
    /// be reclaimed before starting the next shard.
    pub fn clear_shard(&mut self) {
        self.indexed = BTreeMap::new();
        self.paths = BTreeMap::new();
        self.chunks = Vec::new();
        self.text = Vec::new();
        self.lexical = LexicalBuilder::new(Bm25::DEFAULT);
        self.vectors = Vec::new();
        self.vector_cache = BTreeMap::new();
        self.entities = Vec::new();
        self.entity_values = Vec::new();
        self.entity_value_offsets = BTreeMap::new();
        self.definitions = BTreeMap::new();
        self.imports = BTreeMap::new();
    }

    /// Commit one pre-prepared file into this coordinator sequentially.
    ///
    /// When `vector_sink` is supplied, chunk embeddings are handed directly to it
    /// instead of accumulating `Vec<f32>` copies in `self.vectors`.
    pub fn commit_prepared(
        &mut self,
        prepared: PreparedFile,
        mut vector_sink: Option<VectorSink<'_>>,
    ) -> u32 {
        let file_id = prepared.file_id;
        let count = prepared.chunks.len() as u32;
        self.paths.insert(file_id, prepared.path);
        for chunk in prepared.chunks {
            let text_offset = self.text.len() as u64;
            let text_len = chunk.body.len() as u32;
            self.text.extend_from_slice(&chunk.body);

            let slot = self.lexical.push_doc(LexicalDoc {
                doc_id: 0,
                chunk_id: chunk.chunk_id,
                file_id,
                token_count: chunk.token_count,
                total_len: chunk.token_count,
            });
            for (term, tf) in chunk.term_counts {
                self.lexical.push_posting(
                    &term,
                    Posting {
                        doc_id: slot,
                        tf,
                        field_mask: FIELD_BODY,
                    },
                );
            }

            self.chunks.push(ChunkRecord128 {
                chunk_id: chunk.chunk_id,
                file_id,
                text_hash: chunk.text_hash,
                start_byte: chunk.start_byte,
                end_byte: chunk.end_byte,
                ordinal: chunk.ordinal,
                text_offset,
                text_len,
                flags: chunk.flags,
                lang: chunk.lang,
                lang_conf_q8: chunk.lang_conf_q8,
                lang_flags: chunk.lang_flags,
            });

            for (kind, value, start_byte, end_byte) in chunk.entities {
                let Some(value_offset) = self.push_entity_value(&value) else {
                    continue;
                };
                self.entities.push(EntityRecord {
                    entity_id: rgy_core::hash::entity_id(kind, &value),
                    file_id,
                    chunk_id: chunk.chunk_id,
                    kind,
                    flags: 0,
                    value_len: value.len() as u16,
                    value_offset,
                    start_byte,
                    end_byte,
                    count: 1,
                    confidence_q8: 128,
                    extractor_version: self.extractor_version,
                    crc32c: 0,
                    reserved: 0,
                });
            }

            if let Some(vec) = chunk.vector {
                self.embedded_chunks += 1;
                if let Some(sink) = vector_sink.as_deref_mut() {
                    sink(chunk.chunk_id, &vec);
                } else {
                    self.vectors.push((chunk.chunk_id, vec));
                }
            }
        }
        if !prepared.definitions.is_empty() {
            self.definitions.insert(file_id, prepared.definitions);
        }
        if !prepared.imports.is_empty() {
            self.imports.insert(file_id, prepared.imports);
        }
        self.indexed.insert(file_id, prepared.indexed);
        self.eligible_chunks += u64::from(count);
        count
    }

    /// The path of a file, as the core's byte path.
    fn path_of(&self, file_id: u64) -> PathRef<'_> {
        match self.paths.get(&file_id) {
            Some(p) => PathRef::new(p),
            None => PathRef::new(&[]),
        }
    }

    /// Compare a file with what the index holds.
    fn compare(&self, file_id: u64) -> Result<Decision, IndexError> {
        let Some(stored) = self.indexed.get(&file_id) else {
            return Ok(Decision::ContentChanged);
        };
        let meta = self
            .fs
            .stat(self.path_of(file_id))
            .map_err(|_| IndexError::FileSystem)?;
        let signature = rgy_core::hash::metadata_signature(
            meta.size,
            meta.mtime_ns,
            meta.ctime_ns,
            meta.mode,
            meta.volume_id,
            meta.file_number,
        );
        if signature != stored.metadata_signature {
            return Ok(Decision::MetadataChanged);
        }
        let now = DecisionKey {
            content_hash: stored.decision.content_hash,
            metadata_signature: signature,
            extractor_version: self.extractor_version,
            rules_hash: self.rules_hash,
        };
        Ok(now.decide(&stored.decision))
    }

    /// Read a file and hash it.
    fn hash_file(&self, file_id: u64) -> Result<ContentHash, IndexError> {
        let bytes = self.read_file(file_id)?;
        Ok(self.hasher.hash(&bytes))
    }

    /// Read a file's bytes, up to the cap.
    fn read_file(&self, file_id: u64) -> Result<Vec<u8>, IndexError> {
        read_file_capped(self.fs, self.path_of(file_id))
    }

    /// Adopt a document from a peer.
    ///
    /// The document is the path and the text the peer indexed. It becomes a
    /// local file with the peer's namespaced identity, and it is indexed by
    /// the LOCAL pipeline.
    ///
    /// **The peer's chunks are not adopted; the peer's TEXT is.** The
    /// peer's lexical segment is a merge of the peer's terms and the
    /// peer's ANN segment is a graph over the peer's vectors, and
    /// merging a merge is not a thing. So the text comes over and the
    /// local machine chunks, indexes and embeds it itself — and the local
    /// index stays internally consistent, which is the property that
    /// matters most.
    ///
    /// The document's byte offsets are the PEER's file's offsets: they
    /// address the peer's file, not a local one, and the path says so.
    pub fn adopt(
        &mut self,
        file_id: u64,
        path: &[u8],
        text: &[u8],
        peer: &str,
    ) -> Result<u32, IndexError> {
        // The path is the peer's, and the reader must be able to see that.
        let path = if path.starts_with(peer.as_bytes()) && path.get(peer.len()) == Some(&b':') {
            path.to_vec()
        } else {
            let mut prefixed = peer.as_bytes().to_vec();
            prefixed.push(b':');
            prefixed.extend_from_slice(path);
            prefixed
        };
        self.paths.insert(file_id, path);

        // The chunker runs HERE: the peer's chunk boundaries are the
        // peer's, and the local index is the local index.
        let blocks = vec![Block {
            text,
            source_start: 0,
            section_id: 0,
            hard: true,
            page: 0,
            sheet: 0,
            attachment_id: 0,
            kind: rgy_core::traits::SpanKind::Body,
        }];
        self.ensure_scratch_arena(text.len());
        let mut arena = core::mem::take(&mut self.scratch_arena);
        let set_res = {
            let mut scratch = Scratch::new(&mut arena);
            chunk(
                &blocks,
                &self.sections,
                &self.context,
                &self.config,
                &mut scratch,
            )
        };
        let Ok(set) = set_res else {
            self.scratch_arena = arena;
            return Err(IndexError::Extractor);
        };
        let count = self.index_chunks(file_id, &set, &arena, 0);
        self.scratch_arena = arena;

        // The symbols the file DEFINES and the modules it IMPORTS.
        let defs = rgy_core::entity::definitions(text);
        if !defs.is_empty() {
            self.definitions.insert(file_id, defs);
        }
        let imps = rgy_core::entity::imports(text);
        if !imps.is_empty() {
            self.imports.insert(file_id, imps);
        }

        // The file is now indexed. Its key is the peer's content hash and
        // a signature of the peer's identity -- there is no local file to
        // stat, and the content hash is the check that matters: a peer
        // that sends the same text again has not changed anything.
        let content_hash = self.hasher.hash(text);
        let signature = rgy_core::hash::metadata_signature(text.len() as u64, 0, 0, 0, 0, file_id);
        self.indexed.insert(
            file_id,
            IndexedFile {
                decision: DecisionKey {
                    content_hash,
                    metadata_signature: signature,
                    extractor_version: self.extractor_version,
                    rules_hash: self.rules_hash,
                },
                metadata_signature: signature,
                chunk_count: count,
            },
        );
        self.eligible_chunks += u64::from(count);
        Ok(count)
    }

    /// The chunks of a document, indexed.
    ///
    /// The chunk's body joins the arena, its terms are counted, its
    /// entities are extracted and its vector is computed — the same work
    /// for a file that was read from the disk and for a document that
    /// came from a peer.
    fn index_chunks(
        &mut self,
        file_id: u64,
        set: &rgy_core::chunk::ChunkSet,
        arena: &[u8],
        flags: u32,
    ) -> u32 {
        let mut count = 0u32;
        let mut pending: Vec<(u64, [u8; 32], rgy_core::lang::LangId, Vec<u8>)> = Vec::new();
        for c in &set.chunks {
            let body_at = (c.text_offset + c.prefix_len) as usize;
            let body_len = c.text_len as usize;
            let Some(body) = arena.get(body_at..body_at + body_len) else {
                continue;
            };
            let full_start = c.text_offset as usize;
            let full_end = body_at + body_len;
            let full_bytes = arena.get(full_start..full_end).unwrap_or(body);
            let text_hash = self.hasher.hash(body);
            let chunk_id = self.chunk_id_for(file_id, c.ordinal, text_hash);

            let text_offset = self.text.len() as u64;
            let text_len = body.len() as u32;
            self.text.extend_from_slice(body);

            let lang_det = rgy_core::lang::detect(body);
            let terms = if self.enable_stemming {
                rgy_core::stem::lexical_terms_with_stems(body, lang_det.lang)
            } else {
                rgy_core::token::folded_terms(body)
            };
            let non_tilde = terms.iter().filter(|t| !t.starts_with(b"~")).count() as u32;
            let slot = self.lexical.push_doc(LexicalDoc {
                doc_id: 0,
                chunk_id,
                file_id,
                token_count: non_tilde,
                total_len: non_tilde,
            });
            let mut counts: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
            for term in terms {
                *counts.entry(term).or_insert(0) += 1;
            }
            for (term, tf) in counts {
                self.lexical.push_posting(
                    &term,
                    Posting {
                        doc_id: slot,
                        tf,
                        field_mask: FIELD_BODY,
                    },
                );
            }

            self.chunks.push(ChunkRecord128 {
                chunk_id,
                file_id,
                text_hash: text_hash.0,
                start_byte: c.start_byte,
                end_byte: c.end_byte,
                ordinal: c.ordinal,
                text_offset,
                text_len,
                flags,
                lang: lang_det.lang.as_u16(),
                lang_conf_q8: lang_det.confidence_q8,
                lang_flags: lang_det.flags,
            });

            for entity in rgy_core::entity::extract(body) {
                let Some(value_offset) = self.push_entity_value(&entity.value) else {
                    continue;
                };
                self.entities.push(EntityRecord {
                    entity_id: rgy_core::hash::entity_id(entity.kind.code(), &entity.value),
                    file_id,
                    chunk_id,
                    kind: entity.kind.code(),
                    flags: 0,
                    value_len: entity.value.len() as u16,
                    value_offset,
                    start_byte: entity.start_byte,
                    end_byte: entity.end_byte,
                    count: 1,
                    confidence_q8: 128,
                    extractor_version: self.extractor_version,
                    crc32c: 0,
                    reserved: 0,
                });
            }

            if self.embedder.is_some() {
                pending.push((chunk_id, text_hash.0, lang_det.lang, full_bytes.to_vec()));
            }
            count += 1;
        }
        self.embed_pending_chunks(pending);
        count
    }

    fn embed_pending_chunks(
        &mut self,
        pending: Vec<(u64, [u8; 32], rgy_core::lang::LangId, Vec<u8>)>,
    ) {
        let Some(embedder) = self.embedder else {
            return;
        };
        if pending.is_empty() {
            return;
        }
        let dim = embedder.dimensions();
        if dim == 0 {
            return;
        }

        let mut uncached: Vec<(u64, [u8; 32], rgy_core::lang::LangId, Vec<u8>)> = Vec::new();
        for (chunk_id, text_hash, lang, full_bytes) in pending {
            if let Some(cached) = self.vector_cache.get(&text_hash) {
                if cached.len() == dim && cached.iter().any(|v| *v != 0.0) {
                    self.vectors.push((chunk_id, cached.clone()));
                }
                continue;
            }
            uncached.push((chunk_id, text_hash, lang, full_bytes));
        }
        let computed =
            embed_passages_pooled(embedder, self.compact_mode, self.embed_max_tokens, uncached);
        for (chunk_id, text_hash, pooled) in computed {
            if self.max_vector_cache > 0 {
                if self.vector_cache.len() >= self.max_vector_cache {
                    self.vector_cache.clear();
                }
                self.vector_cache.insert(text_hash, pooled.clone());
            }
            self.vectors.push((chunk_id, pooled));
        }
    }

    /// Extract a file's text and chunk it.
    fn extract(&mut self, file_id: u64, hash: ContentHash) -> Result<u32, IndexError> {
        let bytes = self.read_file(file_id)?;
        let mut text: Vec<u8> = Vec::new();
        let mut spans: Vec<OwnedSpan> = Vec::new();
        self.extractor
            .extract_at(
                self.path_of(file_id),
                &bytes,
                &mut SpanSink {
                    text: &mut text,
                    spans: &mut spans,
                },
            )
            .map_err(|_| IndexError::Extractor)?;

        // A reader that RENDERS a document produces byte ranges that
        // address the rendered text, and those offsets mean nothing in the
        // file. The chunk carries the answer, so `rgy open` opens the file
        // at its start rather than at a place the word is not.
        let flags = if self.extractor.offsets_are_in_the_file() {
            0
        } else {
            rgy_core::format::FLAG_RENDERED
        };

        let blocks: Vec<Block<'_>> = spans
            .iter()
            .map(|s| Block {
                text: &text[s.at as usize..(s.at + s.len) as usize],
                source_start: s.start_byte,
                section_id: 0,
                hard: true,
                page: s.page,
                sheet: s.sheet,
                attachment_id: s.attachment_id,
                kind: s.kind,
            })
            .collect();

        self.ensure_scratch_arena(text.len());
        let mut arena = core::mem::take(&mut self.scratch_arena);
        let set_res = {
            let mut scratch = Scratch::new(&mut arena);
            chunk(
                &blocks,
                &self.sections,
                &self.context,
                &self.config,
                &mut scratch,
            )
        };
        let Ok(set) = set_res else {
            self.scratch_arena = arena;
            return Err(IndexError::Extractor);
        };

        let mut pending: Vec<(u64, [u8; 32], rgy_core::lang::LangId, Vec<u8>)> = Vec::new();
        for c in &set.chunks {
            let body_at = (c.text_offset + c.prefix_len) as usize;
            let body_len = c.text_len as usize;
            let Some(body) = arena.get(body_at..body_at + body_len) else {
                self.scratch_arena = arena;
                return Err(IndexError::Extractor);
            };
            let full_start = c.text_offset as usize;
            let full_end = body_at + body_len;
            let full_bytes = arena.get(full_start..full_end).unwrap_or(body);
            let text_hash = self.hasher.hash(body);
            let chunk_id = self.chunk_id_for(file_id, c.ordinal, text_hash);

            // The chunk's body joins the chunk store's arena.
            let text_offset = self.text.len() as u64;
            let text_len = body.len() as u32;
            self.text.extend_from_slice(body);

            let lang_det = rgy_core::lang::detect(body);
            // Its terms are counted, and the document takes a slot so the
            // postings have something to point at.
            let terms = if self.enable_stemming {
                rgy_core::stem::lexical_terms_with_stems(body, lang_det.lang)
            } else {
                rgy_core::token::folded_terms(body)
            };
            let non_tilde = terms.iter().filter(|t| !t.starts_with(b"~")).count() as u32;
            let slot = self.lexical.push_doc(LexicalDoc {
                doc_id: 0,
                chunk_id,
                file_id,
                token_count: non_tilde,
                total_len: non_tilde,
            });
            let mut counts: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
            for term in terms {
                *counts.entry(term).or_insert(0) += 1;
            }
            for (term, tf) in counts {
                self.lexical.push_posting(
                    &term,
                    Posting {
                        doc_id: slot,
                        tf,
                        field_mask: FIELD_BODY,
                    },
                );
            }

            self.chunks.push(ChunkRecord128 {
                chunk_id,
                file_id,
                // The chunk's text hash and the file's content hash are the
                // same 32 bytes: what differs is WHAT was hashed, not the
                // hash. The two names are kept apart because the two
                // questions are apart.
                text_hash: text_hash.0,
                start_byte: c.start_byte,
                end_byte: c.end_byte,
                ordinal: c.ordinal,
                text_offset,
                text_len,
                flags,
                lang: lang_det.lang.as_u16(),
                lang_conf_q8: lang_det.confidence_q8,
                lang_flags: lang_det.flags,
            });

            // The entities the chunk mentions.
            //
            // The entity's id is the hash of its kind and its value, so
            // the same symbol in two files is one entity, and the same
            // symbol on two hosts is one entity. The value itself is
            // stored once in the values area, and the record points into
            // it.
            for entity in rgy_core::entity::extract(body) {
                let Some(value_offset) = self.push_entity_value(&entity.value) else {
                    continue;
                };
                self.entities.push(EntityRecord {
                    entity_id: rgy_core::hash::entity_id(entity.kind.code(), &entity.value),
                    file_id,
                    chunk_id,
                    kind: entity.kind.code(),
                    flags: 0,
                    value_len: entity.value.len() as u16,
                    value_offset,
                    start_byte: entity.start_byte,
                    end_byte: entity.end_byte,
                    count: 1,
                    confidence_q8: 128,
                    extractor_version: self.extractor_version,
                    crc32c: 0,
                    reserved: 0,
                });
            }

            if self.embedder.is_some() {
                pending.push((chunk_id, text_hash.0, lang_det.lang, full_bytes.to_vec()));
            }
        }
        self.scratch_arena = arena;
        self.embed_pending_chunks(pending);

        // The symbols the file DEFINES and the modules it IMPORTS.
        //
        // These are per FILE and not per chunk: a definition belongs to the
        // file, and a chunk that holds half of it holds none of the
        // knowledge.
        let defs = rgy_core::entity::definitions(&text);
        if !defs.is_empty() {
            self.definitions.insert(file_id, defs);
        }
        let imps = rgy_core::entity::imports(&text);
        if !imps.is_empty() {
            self.imports.insert(file_id, imps);
        }

        // The file is now indexed: record the key that decided it.
        let meta = self
            .fs
            .stat(self.path_of(file_id))
            .map_err(|_| IndexError::FileSystem)?;
        let signature = rgy_core::hash::metadata_signature(
            meta.size,
            meta.mtime_ns,
            meta.ctime_ns,
            meta.mode,
            meta.volume_id,
            meta.file_number,
        );
        self.indexed.insert(
            file_id,
            IndexedFile {
                decision: DecisionKey {
                    content_hash: hash,
                    metadata_signature: signature,
                    extractor_version: self.extractor_version,
                    rules_hash: self.rules_hash,
                },
                metadata_signature: signature,
                chunk_count: set.chunks.len() as u32,
            },
        );
        Ok(set.chunks.len() as u32)
    }
}

/// The field mask a chunk's terms are recorded under.
///
/// The body is the honest answer for a first index: the chunk's text IS the
/// body. The finer fields — filename, path, metadata — belong on the chunk
/// record, and their weighting comes with the field-aware indexer.
const FIELD_BODY: u8 = 1 << 3;

/// Callback invoked for each `(chunk_id, embedding)` when streaming prepared vectors.
pub type VectorSink<'a> = &'a mut dyn FnMut(u64, &[f32]);

/// One chunk extracted and embedded by a parallel preparation worker.
#[derive(Debug, Clone)]
pub struct PreparedChunk {
    pub chunk_id: u64,
    pub text_hash: [u8; 32],
    pub start_byte: u64,
    pub end_byte: u64,
    pub ordinal: u32,
    pub flags: u32,
    pub lang: u16,
    pub lang_conf_q8: u8,
    pub lang_flags: u8,
    pub body: Vec<u8>,
    pub token_count: u32,
    pub term_counts: Vec<(Vec<u8>, u32)>,
    pub entities: Vec<(u8, Vec<u8>, u64, u64)>,
    pub vector: Option<Vec<f32>>,
}

/// Complete prepared ingestion payload for one file.
#[derive(Debug, Clone)]
pub struct PreparedFile {
    pub file_id: u64,
    pub path: Vec<u8>,
    pub indexed: IndexedFile,
    pub chunks: Vec<PreparedChunk>,
    pub definitions: Vec<Vec<u8>>,
    pub imports: Vec<Vec<u8>>,
}

/// Outcome of inspecting, hashing, and optionally extracting one file.
#[derive(Debug, Clone)]
pub enum PrepareOutcome {
    Unchanged,
    MetadataOnly {
        file_id: u64,
        path: Vec<u8>,
        indexed: IndexedFile,
    },
    Extracted(PreparedFile),
    Failed,
}

/// Per-file inputs passed to [`prepare_file`].
pub struct PrepareInput<'a> {
    pub file_id: u64,
    pub path: Vec<u8>,
    pub previous: Option<&'a IndexedFile>,
    /// Optional pre-read platform metadata so `prepare_file` avoids a second `stat` syscall.
    pub pre_stat: Option<rgy_core::traits::FileMetadata>,
}

/// Read-only configuration shared across parallel file preparation workers.
#[derive(Clone, Copy)]
pub struct PrepareSettings<'a> {
    pub config: ChunkerConfig,
    pub compact_mode: rgy_core::compact::CompactMode,
    pub embed_max_tokens: Option<u16>,
    pub enable_stemming: bool,
    pub extractor_version: u16,
    pub rules_hash: u64,
    pub embedder: Option<&'a dyn Embedder>,
}

fn compute_chunk_id(file_id: u64, ordinal: u32, text_hash: ContentHash) -> u64 {
    let mut h = rgy_core::hash::FnvHasher::default();
    h.write(&text_hash.0);
    h.write(&file_id.to_le_bytes());
    h.write(&ordinal.to_le_bytes());
    rgy_core::hash::mix64(h.finish())
}

fn read_file_capped<E: core::fmt::Display + 'static>(
    fs: &dyn FileSystem<Error = E>,
    path: PathRef<'_>,
) -> Result<Vec<u8>, IndexError> {
    let hint = fs
        .stat(path)
        .map(|m| (m.size.min(MAX_FILE_BYTES)) as usize)
        .unwrap_or(0);
    let mut out = Vec::with_capacity(hint);
    let mut buf = [0u8; 64 * 1024];
    let mut offset = 0u64;
    loop {
        let n = fs
            .read_at(path, offset, &mut buf)
            .map_err(|_| IndexError::FileSystem)?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        offset += n as u64;
        if offset >= MAX_FILE_BYTES {
            break;
        }
    }
    Ok(out)
}

pub fn embed_passages_pooled(
    embedder: &dyn Embedder,
    compact_mode: rgy_core::compact::CompactMode,
    embed_max_tokens: Option<u16>,
    items: Vec<(u64, [u8; 32], rgy_core::lang::LangId, Vec<u8>)>,
) -> Vec<(u64, [u8; 32], Vec<f32>)> {
    let dim = embedder.dimensions();
    if dim == 0 || items.is_empty() {
        return Vec::new();
    }
    let mut chunk_windows: Vec<(u64, [u8; 32], usize, usize)> = Vec::new();
    let mut flat_inputs: Vec<String> = Vec::new();
    for (chunk_id, text_hash, lang, full_bytes) in items {
        let prepared = if compact_mode != rgy_core::compact::CompactMode::None {
            rgy_core::compact::compact_for_embedding(&full_bytes, lang, compact_mode)
        } else {
            full_bytes
        };
        let spans = if let Some(max_tok) = embed_max_tokens {
            rgy_core::chunk::split_for_embedding(&prepared, max_tok, 56)
        } else {
            vec![(0, prepared.len())]
        };
        let start_idx = flat_inputs.len();
        let mut pushed = 0usize;
        for (s, e) in spans {
            if s < e && e <= prepared.len() {
                flat_inputs.push(String::from_utf8_lossy(&prepared[s..e]).into_owned());
                pushed += 1;
            }
        }
        if pushed > 0 {
            chunk_windows.push((chunk_id, text_hash, start_idx, pushed));
        }
    }
    if flat_inputs.is_empty() {
        return Vec::new();
    }
    let refs: Vec<&str> = flat_inputs.iter().map(String::as_str).collect();
    let mut raw_out = vec![0.0f32; refs.len() * dim];
    if embedder.embed_passages(&refs, &mut raw_out).is_err() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(chunk_windows.len());
    for (chunk_id, text_hash, start_idx, win_count) in chunk_windows {
        let mut pooled = vec![0.0f32; dim];
        for w in 0..win_count {
            let s = (start_idx + w) * dim;
            for (dst, &src) in pooled.iter_mut().zip(&raw_out[s..s + dim]) {
                *dst += src;
            }
        }
        if win_count > 1 {
            let ss: f64 = pooled.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
            if ss > 0.0 {
                let inv = (1.0 / coord_sqrt_f64(ss)) as f32;
                for v in &mut pooled {
                    *v *= inv;
                }
            }
        }
        if pooled.iter().any(|v| *v != 0.0) {
            out.push((chunk_id, text_hash, pooled));
        }
    }
    out
}

/// Prepare one file for ingestion using a single stat, a single read, and a reusable scratch arena.
pub fn prepare_file<E: core::fmt::Display + 'static, X: core::fmt::Display + 'static>(
    fs: &dyn FileSystem<Error = E>,
    extractor: &dyn Extractor<Error = X>,
    hasher: &dyn ContentHasher,
    settings: &PrepareSettings<'_>,
    arena: &mut Vec<u8>,
    input: PrepareInput<'_>,
) -> PrepareOutcome {
    let PrepareInput {
        file_id,
        path,
        previous,
        pre_stat,
    } = input;
    let meta = match pre_stat {
        Some(m) => m,
        None => match fs.stat(PathRef::new(&path)) {
            Ok(m) => m,
            Err(_) => return PrepareOutcome::Failed,
        },
    };
    let signature = rgy_core::hash::metadata_signature(
        meta.size,
        meta.mtime_ns,
        meta.ctime_ns,
        meta.mode,
        meta.volume_id,
        meta.file_number,
    );
    if let Some(prev) = previous {
        let meta_decision = DecisionKey {
            content_hash: prev.decision.content_hash,
            metadata_signature: signature,
            extractor_version: settings.extractor_version,
            rules_hash: settings.rules_hash,
        };
        if meta_decision.decide(&prev.decision) == Decision::Unchanged {
            return PrepareOutcome::Unchanged;
        }
    }

    let Ok(bytes) = read_file_capped(fs, PathRef::new(&path)) else {
        return PrepareOutcome::Failed;
    };
    let hash = hasher.hash(&bytes);
    if let Some(prev) = previous
        && hash == prev.decision.content_hash
        && settings.extractor_version == prev.decision.extractor_version
        && settings.rules_hash == prev.decision.rules_hash
    {
        return PrepareOutcome::MetadataOnly {
            file_id,
            path,
            indexed: IndexedFile {
                decision: DecisionKey {
                    content_hash: hash,
                    metadata_signature: signature,
                    extractor_version: settings.extractor_version,
                    rules_hash: settings.rules_hash,
                },
                metadata_signature: signature,
                chunk_count: prev.chunk_count,
            },
        };
    }

    let mut text: Vec<u8> = Vec::new();
    let mut spans: Vec<OwnedSpan> = Vec::new();
    if extractor
        .extract_at(
            PathRef::new(&path),
            &bytes,
            &mut SpanSink {
                text: &mut text,
                spans: &mut spans,
            },
        )
        .is_err()
    {
        return PrepareOutcome::Failed;
    }

    let flags = if extractor.offsets_are_in_the_file() {
        0
    } else {
        rgy_core::format::FLAG_RENDERED
    };

    let blocks: Vec<Block<'_>> = spans
        .iter()
        .map(|s| Block {
            text: &text[s.at as usize..(s.at + s.len) as usize],
            source_start: s.start_byte,
            section_id: 0,
            hard: true,
            page: s.page,
            sheet: s.sheet,
            attachment_id: s.attachment_id,
            kind: s.kind,
        })
        .collect();

    let sections = Sections::new();
    let context = ChunkContext::default();
    let needed = text.len().saturating_mul(2).clamp(1 << 20, 64 << 20);
    if arena.len() < needed {
        arena.resize(needed, 0);
    }
    let mut scratch = Scratch::new(arena);
    let Ok(set) = chunk(&blocks, &sections, &context, &settings.config, &mut scratch) else {
        return PrepareOutcome::Failed;
    };

    let mut chunks = Vec::with_capacity(set.chunks.len());
    let mut pending_embed = Vec::new();
    for (idx, c) in set.chunks.iter().enumerate() {
        let body_at = (c.text_offset + c.prefix_len) as usize;
        let body_len = c.text_len as usize;
        let Some(body) = arena.get(body_at..body_at + body_len) else {
            return PrepareOutcome::Failed;
        };
        let full_start = c.text_offset as usize;
        let full_end = body_at + body_len;
        let full_bytes = arena.get(full_start..full_end).unwrap_or(body);
        let text_hash = hasher.hash(body);
        let chunk_id = compute_chunk_id(file_id, c.ordinal, text_hash);

        let lang_det = rgy_core::lang::detect(body);
        let terms = if settings.enable_stemming {
            rgy_core::stem::lexical_terms_with_stems(body, lang_det.lang)
        } else {
            rgy_core::token::folded_terms(body)
        };
        let token_count = terms.iter().filter(|t| !t.starts_with(b"~")).count() as u32;
        let mut counts: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
        for term in terms {
            *counts.entry(term).or_insert(0) += 1;
        }
        let entities = rgy_core::entity::extract(body)
            .into_iter()
            .map(|e| (e.kind.code(), e.value, e.start_byte, e.end_byte))
            .collect();

        if settings.embedder.is_some() {
            pending_embed.push((idx, text_hash.0, lang_det.lang, full_bytes.to_vec()));
        }

        chunks.push(PreparedChunk {
            chunk_id,
            text_hash: text_hash.0,
            start_byte: c.start_byte,
            end_byte: c.end_byte,
            ordinal: c.ordinal,
            flags,
            lang: lang_det.lang.as_u16(),
            lang_conf_q8: lang_det.confidence_q8,
            lang_flags: lang_det.flags,
            body: body.to_vec(),
            token_count,
            term_counts: counts.into_iter().collect(),
            entities,
            vector: None,
        });
    }

    if let Some(embedder) = settings.embedder
        && !pending_embed.is_empty()
    {
        let mapped: Vec<(u64, [u8; 32], rgy_core::lang::LangId, Vec<u8>)> = pending_embed
            .into_iter()
            .map(|(idx, h, lang, full)| (idx as u64, h, lang, full))
            .collect();
        let computed = embed_passages_pooled(
            embedder,
            settings.compact_mode,
            settings.embed_max_tokens,
            mapped,
        );
        for (idx_u64, _, vec) in computed {
            chunks[idx_u64 as usize].vector = Some(vec);
        }
    }

    let chunk_count = chunks.len() as u32;
    let definitions = rgy_core::entity::definitions(&text);
    let imports = rgy_core::entity::imports(&text);

    PrepareOutcome::Extracted(PreparedFile {
        file_id,
        path,
        indexed: IndexedFile {
            decision: DecisionKey {
                content_hash: hash,
                metadata_signature: signature,
                extractor_version: settings.extractor_version,
                rules_hash: settings.rules_hash,
            },
            metadata_signature: signature,
            chunk_count,
        },
        chunks,
        definitions,
        imports,
    })
}

/// A change sink that collects the events.
struct Collector<'a> {
    events: &'a mut Vec<ChangeEvent>,
}

impl rgy_core::traits::ChangeSink for Collector<'_> {
    fn push(&mut self, event: ChangeEvent) -> Result<(), rgy_core::traits::SinkError> {
        self.events.push(event);
        Ok(())
    }
}

/// A text sink that copies the text out and records the provenance.
struct SpanSink<'a> {
    text: &'a mut Vec<u8>,
    spans: &'a mut Vec<OwnedSpan>,
}

impl TextSink for SpanSink<'_> {
    fn on_span(&mut self, span: ExtractedSpan<'_>) -> Result<(), rgy_core::traits::SinkError> {
        let at = self.text.len() as u32;
        self.text.extend_from_slice(span.text);
        self.spans.push(OwnedSpan {
            at,
            len: span.text.len() as u32,
            start_byte: span.start_byte,
            end_byte: span.end_byte,
            page: span.page,
            sheet: span.sheet,
            attachment_id: span.attachment_id,
            kind: span.kind,
        });
        Ok(())
    }
}

#[inline]
fn coord_sqrt_f64(x: f64) -> f64 {
    if x <= 0.0 || x.is_nan() {
        return 0.0;
    }
    let mut g = f64::from_bits((x.to_bits() >> 1) + 0x1ff0_0000_0000_0000);
    for _ in 0..6 {
        g = 0.5 * (g + x / g);
    }
    g
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;
    use rgy_core::traits::{
        EmbedError, EmbedSpec, ExtractionStats, FileMetadata, Fnv128Hasher, MediaType, PathBytes,
        ReadSink, SpanKind,
    };

    struct DummyFs;
    impl FileSystem for DummyFs {
        type Error = &'static str;
        fn stat(&self, _: PathRef<'_>) -> Result<FileMetadata, Self::Error> {
            Err("unused")
        }
        fn read_at(&self, _: PathRef<'_>, _: u64, _: &mut [u8]) -> Result<usize, Self::Error> {
            Err("unused")
        }
        fn stream_range(
            &self,
            _: PathRef<'_>,
            _: u64,
            _: usize,
            _: &mut dyn ReadSink,
        ) -> Result<u64, Self::Error> {
            Err("unused")
        }
    }

    struct DummyExt;
    impl Extractor for DummyExt {
        type Error = &'static str;
        fn supports(&self, _: MediaType, _: &[u8]) -> bool {
            false
        }
        fn extract(&self, _: &[u8], _: &mut dyn TextSink) -> Result<ExtractionStats, Self::Error> {
            Ok(ExtractionStats::default())
        }
    }

    struct RecordingEmbedder {
        batches: RefCell<Vec<usize>>,
        texts_seen: RefCell<Vec<String>>,
    }

    impl Embedder for RecordingEmbedder {
        fn spec(&self) -> EmbedSpec {
            EmbedSpec {
                model_id: 1,
                dim: 4,
                tokenizer_version: 1,
                embedding_version: 1,
            }
        }
        fn model_id(&self) -> &str {
            "recording/mock"
        }
        fn dimensions(&self) -> usize {
            4
        }
        fn embed_batch(&self, inputs: &[&str], output: &mut [f32]) -> Result<(), EmbedError> {
            self.batches.borrow_mut().push(inputs.len());
            for (i, s) in inputs.iter().enumerate() {
                self.texts_seen.borrow_mut().push(String::from(*s));
                output[i * 4] = 1.0;
                output[i * 4 + 1] = (s.len() as f32) * 0.001;
            }
            Ok(())
        }
    }

    #[test]
    fn coordinator_batches_parent_child_caches_and_indexes_stems() {
        let fs = DummyFs;
        let ext = DummyExt;
        let hasher = Fnv128Hasher;
        let emb = RecordingEmbedder {
            batches: RefCell::new(Vec::new()),
            texts_seen: RefCell::new(Vec::new()),
        };

        let mut c = Coordinator::new(&fs, &ext, &hasher);
        c.embedder = Some(&emb);
        c.compact_mode = rgy_core::compact::CompactMode::Light;
        c.embed_max_tokens = Some(10);
        c.config = ChunkerConfig {
            kind: ContentKind::PlainText,
            min_tokens: 4,
            max_tokens: 18,
            overlap_q8: 51,
        };

        // Long Portuguese text spans >1 chunk so adopt() batches multiple sub-windows
        // in one embed_passages call and indexes `~replic` stems cleanly.
        let doc = b"replicacao em banco de dados distribuido garante consistencia e tolerancia a falhas durante reinicios.\n\n\
                     autenticacao criptografica com chaves derivadas protege cada segmento antes de gravar no disco local.\n\n\
                     restauracao final garante que dados na cauda final nunca sejam truncados.";
        let count = c.adopt(1, b"doc.md", doc, "peer1").unwrap();
        assert!(count >= 2);
        assert!(emb.batches.borrow().iter().any(|&n| n >= 2));

        let first_calls = emb.texts_seen.borrow().len();
        // Adopting an identical file under another id hits `vector_cache` and calls embedder 0 more times!
        let _ = c.adopt(2, b"doc_copy.md", doc, "peer1").unwrap();
        assert_eq!(emb.texts_seen.borrow().len(), first_calls);

        // Lexical segment carries stemmed `~replic` so "replicando" finds doc 1!
        let lex_bytes = c.lexical_payload();
        let seg = rgy_core::lexical::LexicalSegment::new(&lex_bytes).unwrap();
        let q_terms =
            rgy_core::stem::expand_query_terms(b"replicando", rgy_core::lang::LangId::Pt, true);
        let q_refs: Vec<&[u8]> = q_terms.iter().map(Vec::as_slice).collect();
        let hits = seg.search(&q_refs, &[256; 8]);
        assert!(!hits.is_empty());
    }

    struct MemFs {
        files: BTreeMap<Vec<u8>, Vec<u8>>,
    }

    impl FileSystem for MemFs {
        type Error = &'static str;

        fn stat(&self, path: PathRef<'_>) -> Result<FileMetadata, Self::Error> {
            let bytes = self.files.get(path.as_bytes()).ok_or("missing")?;
            Ok(FileMetadata {
                size: bytes.len() as u64,
                mtime_ns: 42,
                ctime_ns: 42,
                is_dir: false,
                mode: 0o644,
                volume_id: 1,
                file_number: 7,
            })
        }

        fn read_at(
            &self,
            path: PathRef<'_>,
            offset: u64,
            buf: &mut [u8],
        ) -> Result<usize, Self::Error> {
            let bytes = self.files.get(path.as_bytes()).ok_or("missing")?;
            let off = offset as usize;
            if off >= bytes.len() {
                return Ok(0);
            }
            let n = buf.len().min(bytes.len() - off);
            buf[..n].copy_from_slice(&bytes[off..off + n]);
            Ok(n)
        }

        fn stream_range(
            &self,
            _: PathRef<'_>,
            _: u64,
            _: usize,
            _: &mut dyn ReadSink,
        ) -> Result<u64, Self::Error> {
            Err("unused")
        }
    }

    struct PlainTextExt;

    impl Extractor for PlainTextExt {
        type Error = &'static str;

        fn supports(&self, media: MediaType, _: &[u8]) -> bool {
            !matches!(media, MediaType::Binary)
        }

        fn extract(
            &self,
            bytes: &[u8],
            sink: &mut dyn TextSink,
        ) -> Result<ExtractionStats, Self::Error> {
            let _ = sink.on_span(ExtractedSpan {
                text: bytes,
                start_byte: 0,
                end_byte: bytes.len() as u64,
                page: 0,
                sheet: 0,
                attachment_id: 0,
                section_id: 0,
                language: 0,
                kind: SpanKind::Body,
                confidence: 100,
            });
            Ok(ExtractionStats::default())
        }
    }

    #[test]
    fn prepare_file_and_commit_prepared_match_step_and_respect_vector_sink() {
        let mut files = BTreeMap::new();
        files.insert(
            b"notes.txt".to_vec(),
            b"relatorio financeiro com replicacao de dados em servidor https://example.com"
                .to_vec(),
        );
        let fs = MemFs { files };
        let ext = PlainTextExt;
        let hasher = Fnv128Hasher;
        let emb = RecordingEmbedder {
            batches: RefCell::new(Vec::new()),
            texts_seen: RefCell::new(Vec::new()),
        };

        let mut seq_coord = Coordinator::new(&fs, &ext, &hasher);
        seq_coord.embedder = Some(&emb);
        seq_coord.enqueue(ChangeEvent {
            kind: ChangeKind::Created,
            path: PathBytes(b"notes.txt".to_vec()),
            old_path: None,
            file_id: Some(77),
            seq: 1,
            observed_ns: 0,
        });
        let _ = seq_coord.drain(16).unwrap();

        let mut par_coord = Coordinator::new(&fs, &ext, &hasher);
        par_coord.embedder = Some(&emb);
        let settings = PrepareSettings {
            config: par_coord.config,
            compact_mode: par_coord.compact_mode,
            embed_max_tokens: par_coord.embed_max_tokens,
            enable_stemming: par_coord.enable_stemming,
            extractor_version: par_coord.extractor_version,
            rules_hash: par_coord.rules_hash,
            embedder: Some(&emb),
        };
        let mut arena = vec![0u8; 1 << 20];
        let outcome = prepare_file(
            &fs,
            &ext,
            &hasher,
            &settings,
            &mut arena,
            PrepareInput {
                file_id: 77,
                path: b"notes.txt".to_vec(),
                previous: None,
                pre_stat: None,
            },
        );
        let PrepareOutcome::Extracted(prepared) = outcome else {
            panic!("expected Extracted outcome");
        };
        let mut sunk = Vec::new();
        let count = par_coord.commit_prepared(
            prepared,
            Some(&mut |cid, vec| sunk.push((cid, vec.to_vec()))),
        );
        assert_eq!(count, seq_coord.chunks.len() as u32);
        assert_eq!(par_coord.chunks, seq_coord.chunks);
        assert_eq!(par_coord.text, seq_coord.text);
        assert_eq!(par_coord.lexical_payload(), seq_coord.lexical_payload());
        assert_eq!(par_coord.entities, seq_coord.entities);
        assert_eq!(par_coord.indexed, seq_coord.indexed);
        assert!(par_coord.vectors.is_empty());
        assert_eq!(sunk.len(), seq_coord.vectors.len());
        assert_eq!(sunk[0].0, seq_coord.vectors[0].0);

        // Second prepare with identical metadata short-circuits as Unchanged.
        let prev = par_coord.indexed.get(&77);
        assert!(matches!(
            prepare_file(
                &fs,
                &ext,
                &hasher,
                &settings,
                &mut arena,
                PrepareInput {
                    file_id: 77,
                    path: b"notes.txt".to_vec(),
                    previous: prev,
                    pre_stat: None,
                },
            ),
            PrepareOutcome::Unchanged
        ));

        par_coord.clear_shard();
        assert!(par_coord.indexed.is_empty());
        assert!(par_coord.chunks.is_empty());
        assert!(par_coord.text.is_empty());
        assert!(par_coord.entities.is_empty());
    }

    #[test]
    fn coordinator_caps_vector_cache_entries() {
        let fs = DummyFs;
        let ext = DummyExt;
        let hasher = Fnv128Hasher;
        let emb = RecordingEmbedder {
            batches: RefCell::new(Vec::new()),
            texts_seen: RefCell::new(Vec::new()),
        };

        let mut c = Coordinator::new(&fs, &ext, &hasher);
        c.embedder = Some(&emb);
        c.max_vector_cache = 2;

        let _ = c
            .adopt(1, b"a.txt", b"primeiro documento de teste", "p")
            .unwrap();
        let _ = c
            .adopt(2, b"b.txt", b"segundo documento de teste", "p")
            .unwrap();
        let _ = c
            .adopt(3, b"c.txt", b"terceiro documento de teste", "p")
            .unwrap();
        assert!(c.vector_cache.len() <= 2);
    }

    #[test]
    fn prepare_file_grows_scratch_arena_for_over_1mib_document() {
        let mut big = Vec::with_capacity(1_300_000);
        for i in 0..25_000 {
            let line = format!("linha numero {i} com conteudo suficiente para testar chunking\n");
            big.extend_from_slice(line.as_bytes());
        }
        assert!(big.len() > (1 << 20));

        let mut files = BTreeMap::new();
        files.insert(b"huge.txt".to_vec(), big);
        let fs = MemFs { files };
        let ext = PlainTextExt;
        let hasher = Fnv128Hasher;
        let mut coord = Coordinator::new(&fs, &ext, &hasher);
        let settings = PrepareSettings {
            config: coord.config,
            compact_mode: coord.compact_mode,
            embed_max_tokens: coord.embed_max_tokens,
            enable_stemming: coord.enable_stemming,
            extractor_version: coord.extractor_version,
            rules_hash: coord.rules_hash,
            embedder: None,
        };
        let mut arena = vec![0u8; 1 << 20];
        let outcome = prepare_file(
            &fs,
            &ext,
            &hasher,
            &settings,
            &mut arena,
            PrepareInput {
                file_id: 505,
                path: b"huge.txt".to_vec(),
                previous: None,
                pre_stat: None,
            },
        );
        let PrepareOutcome::Extracted(prepared) = outcome else {
            panic!("expected >1 MiB file to extract cleanly");
        };
        assert!(!prepared.chunks.is_empty());
        assert!(arena.len() > (1 << 20));
        assert!(coord.commit_prepared(prepared, None) > 0);
    }
}
