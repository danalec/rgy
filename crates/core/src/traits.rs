// SPDX-License-Identifier: AGPL-3.0-only

//! Pure platform interfaces. Every OS capability the core needs is a trait it
//! *declares*; no OS type crosses this boundary.
//!
//! These traits are object-safe (`dyn`-compatible) wherever practical:
//! associated types are pinned at the use site, generic arguments are erased
//! into concrete slices or argument structs, and no method returns `Self`.
//! Dispatch is hoisted out of hot loops — one vtable call per stage (one file
//! read, one extract, one embed batch, one ANN search), never per candidate.

use alloc::vec::Vec;
use core::fmt;

use crate::bm25::Bm25;
use crate::query::IndexState;
use crate::{CoreError, Result};

pub type FileId = u64;
pub type ChunkId = u64;
pub type VectorId = u64;
pub type DocId = u64;
pub type TermId = u32;
pub type ModelId = u64;
pub type TxnId = u64;
pub type Generation = u64;

// ---- bytes, paths, metadata ---------------------------------------------

/// A path is bytes. `std::path::Path` does not exist in `no_std`, and a Unix
/// path is not guaranteed to be UTF-8. The separator is `/` in the core; the
/// platform seam converts to the OS spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PathRef<'a>(&'a [u8]);

impl<'a> PathRef<'a> {
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }
    pub const fn as_bytes(self) -> &'a [u8] {
        self.0
    }
    pub const fn is_absolute(self) -> bool {
        matches!(self.0.first(), Some(b'/'))
    }
}

/// An owned path, for change events that outlive the poll call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathBytes(pub Vec<u8>);

impl PathBytes {
    pub fn as_ref(&self) -> PathRef<'_> {
        PathRef::new(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileMetadata {
    pub size: u64,
    pub mtime_ns: u64,
    pub ctime_ns: u64,
    /// Windows: volume serial number. POSIX: `st_dev`.
    pub volume_id: u64,
    /// Windows: MFT file reference number. POSIX: `st_ino`.
    pub file_number: u64,
    pub mode: u32,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MediaType {
    Unknown = 0,
    PlainText = 1,
    Markdown = 2,
    SourceCode = 3,
    Pdf = 4,
    OfficeDoc = 5,
    Spreadsheet = 6,
    Email = 7,
    Archive = 8,
    Image = 9,
    Audio = 10,
    Video = 11,
    Binary = 12,
}

/// BLAKE3-256 of raw file bytes (computed in the platform crate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentHash(pub [u8; 32]);

/// BLAKE3-256 of `synthetic_prefix || normalized_text`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextHash(pub [u8; 32]);

/// The hash that gives a file and a chunk their identity.
///
/// The core does not carry a cryptographic hash: the library tree links no
/// external crate, and a hash is not an algorithm the retrieval core owns.
/// The interface is here instead, and the implementation is injected — a
/// cryptographic one where the caller wants one, and the core's own
/// FNV-based one where the caller does not care.
///
/// The choice is a real trade-off and the design states it: a 128-bit
/// FNV-1a over a corpus of a million files gives a collision probability of
/// about `2^-57`, which is far past the point where a collision would be
/// noticed, but it is NOT a security property. The content hash decides
/// whether a file changed; it does not authenticate anything.
pub trait ContentHasher {
    /// The hash of `bytes`.
    fn hash(&self, bytes: &[u8]) -> ContentHash;
    /// The hash of two byte ranges, without joining them first.
    fn hash_parts(&self, parts: &[&[u8]]) -> ContentHash;
    /// The name of the hash, for the generation manifest.
    fn name(&self) -> &'static str;
}

/// The core's own content hash: two FNV-1a 64 passes with different
/// offset bases, concatenated into 32 bytes.
///
/// Not cryptographic, and the manifest records that it is not. It is fast,
/// it is deterministic across every host and target, and it needs no table
/// and no dependency — which is what the core's rules require.
#[derive(Debug, Clone, Copy, Default)]
pub struct Fnv128Hasher;

impl ContentHasher for Fnv128Hasher {
    fn hash(&self, bytes: &[u8]) -> ContentHash {
        self.hash_parts(&[bytes])
    }

    fn hash_parts(&self, parts: &[&[u8]]) -> ContentHash {
        let mut lo = crate::hash::FNV_OFFSET;
        let mut hi = crate::hash::FNV_OFFSET ^ 0x9e37_79b9_7f4a_7c15;
        for part in parts {
            for &b in *part {
                lo ^= u64::from(b);
                lo = lo.wrapping_mul(crate::hash::FNV_PRIME);
                hi ^= u64::from(b);
                hi = hi.wrapping_mul(crate::hash::FNV_PRIME.rotate_left(7));
            }
            // The end of a part is folded in, so that ("ab", "c") and
            // ("a", "bc") do not hash the same.
            lo ^= 0xff;
            lo = lo.wrapping_mul(crate::hash::FNV_PRIME);
            hi ^= 0xff;
            hi = hi.wrapping_mul(crate::hash::FNV_PRIME.rotate_left(7));
        }
        let mut out = [0u8; 32];
        out[..8].copy_from_slice(&lo.to_le_bytes());
        out[8..16].copy_from_slice(&hi.to_le_bytes());
        ContentHash(out)
    }

    fn name(&self) -> &'static str {
        "fnv1a-128"
    }
}

// ---- reading -------------------------------------------------------------

/// Why a sink refused a chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SinkError {
    BufferFull = 1,
    Cancelled = 2,
    Decode = 3,
    Budget = 4,
}

impl fmt::Display for SinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferFull => f.write_str("buffer full"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Decode => f.write_str("decode failed"),
            Self::Budget => f.write_str("budget exceeded"),
        }
    }
}

/// A scoped read callback. `bytes` cannot escape the call.
pub trait ReadSink {
    fn on_chunk(&mut self, offset: u64, bytes: &[u8]) -> Result<(), SinkError>;
    fn on_end(&mut self, _total: u64) {}
}

/// **Corrected `FileSystem`.** The brief's sketch returns
/// `Result<&[u8], Self::Error>` from `read_range`; that is unsound for an
/// object-safe trait over arbitrary sources:
///
/// 1. The elided output lifetime binds to `&self`, so the returned slice would
///    have to live inside `self` forever — impossible for a `ReadFile` scratch
///    page, a decrypted block, or a decompressor window.
/// 2. The sound fix (an owned `Vec<u8>`) needs `alloc` and breaks the
///    bare-metal build; a `&'static` buffer would force global mutable state
///    and alias two overlapping reads.
/// 3. With `dyn`, the caller cannot name the concrete impl's arena lifetime.
///
/// `read_at` writes into a **caller-owned** buffer and returns the byte count
/// (0 = EOF). `stream_range` invokes a `ReadSink` with scoped slices. The
/// zero-copy mmap fast path is `with_bytes` below, applied by `rgy-platform`;
/// `MappedRegion` never appears in a core signature.
pub trait FileSystem {
    type Error: fmt::Display + 'static;
    fn stat(&self, path: PathRef<'_>) -> Result<FileMetadata, Self::Error>;
    fn read_at(&self, path: PathRef<'_>, offset: u64, buf: &mut [u8])
    -> Result<usize, Self::Error>;
    fn stream_range(
        &self,
        path: PathRef<'_>,
        offset: u64,
        len: usize,
        sink: &mut dyn ReadSink,
    ) -> Result<u64, Self::Error>;
}

/// The erased read interface the extraction layer actually uses.
pub trait ChunkReader {
    type Error: fmt::Display + 'static;
    fn read_chunks(
        &self,
        path: PathRef<'_>,
        offset: u64,
        len: usize,
        sink: &mut dyn ReadSink,
    ) -> Result<u64, Self::Error>;
}

/// Closure adapter for one contiguous region (mmap, decrypted block, `&[u8]`).
pub fn with_bytes<R>(bytes: &[u8], f: impl FnOnce(&[u8]) -> R) -> R {
    f(bytes)
}

// ---- change feed ---------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ChangeKind {
    Created = 1,
    Modified = 2,
    Deleted = 3,
    Renamed = 4,
    Attributes = 5,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEvent {
    pub kind: ChangeKind,
    pub path: PathBytes,
    pub old_path: Option<PathBytes>,
    pub file_id: Option<FileId>,
    /// USN / inotify cookie / FSEvents id. Ordering comes from this, never
    /// from `observed_ns`: a wall clock must not decide index freshness.
    pub seq: u64,
    pub observed_ns: u64,
}

pub trait ChangeSink {
    fn push(&mut self, event: ChangeEvent) -> Result<(), SinkError>;
}

pub trait ChangeSource {
    type Error: fmt::Display + 'static;
    /// Poll up to `budget` events into `out`. Returns how many were produced.
    /// A caller-owned sink avoids allocating a `Vec` inside the platform impl.
    fn poll(&mut self, budget: usize, out: &mut dyn ChangeSink) -> Result<usize, Self::Error>;
    /// Opaque resume token persisted in the generation manifest (<= 64 bytes).
    ///
    /// The default writes nothing: a source that keeps no history has no
    /// position to name, and there is nothing to resume from. The same is
    /// true of `restore`.
    fn checkpoint(&self, _out: &mut [u8]) -> usize {
        0
    }
    /// Resume from a token written by `checkpoint`.
    fn restore(&mut self, _token: &[u8]) -> Result<(), Self::Error> {
        Ok(())
    }
}

// ---- extraction ----------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SpanKind {
    Body = 0,
    Heading = 1,
    Code = 2,
    Table = 3,
    Header = 4,
    Ocr = 5,
    Transcript = 6,
    Caption = 7,
    Footnote = 8,
}

/// One extracted text span with full provenance back to the source bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractedSpan<'a> {
    pub text: &'a [u8],
    pub start_byte: u64,
    pub end_byte: u64,
    pub page: u32,
    pub sheet: u16,
    pub attachment_id: u32,
    pub section_id: u32,
    pub language: u16,
    pub kind: SpanKind,
    /// 0..=100; 100 for born-digital text.
    pub confidence: u8,
}

pub trait TextSink {
    fn on_span(&mut self, span: ExtractedSpan<'_>) -> Result<(), SinkError>;
    fn on_end(&mut self, _file: PathRef<'_>, _content_hash: ContentHash) {}
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtractionStats {
    pub spans: u32,
    pub bytes_in: u64,
    pub bytes_out: u64,
}

pub trait Extractor {
    type Error: fmt::Display + 'static;
    fn supports(&self, media: MediaType, head: &[u8]) -> bool;
    fn extract(
        &self,
        input: &[u8],
        sink: &mut dyn TextSink,
    ) -> Result<ExtractionStats, Self::Error>;
    /// Bumped whenever the extracted text for unchanged bytes would change.
    fn version(&self) -> u16 {
        1
    }
    /// Extract with the file's PATH, for the readers that need it.
    ///
    /// A format reader decides by the file's NAME -- a `.pdf` is a PDF and a
    /// `.zip` is an archive -- so it needs the path and not only the
    /// bytes. The default answers with [`Extractor::extract`], because a
    /// reader that works from the bytes alone does not need the path.
    fn extract_at(
        &self,
        path: PathRef<'_>,
        input: &[u8],
        sink: &mut dyn TextSink,
    ) -> Result<ExtractionStats, Self::Error> {
        let _ = path;
        self.extract(input, sink)
    }
    /// Whether the spans' byte ranges address the FILE.
    ///
    /// The default is yes: a reader that works from the file's own bytes
    /// produces ranges that address the file, and `rgy open` can open the
    /// file at one. A reader that RENDERS a document -- a PDF's text layer,
    /// an archive's member -- produces ranges that address the RENDERED
    /// text, and those offsets mean nothing in the file: opening the file
    /// at the offset of a word in a PDF's text layer would open it at
    /// somewhere the word is not.
    ///
    /// So the reader says which it is, and the chunk carries the answer.
    fn offsets_are_in_the_file(&self) -> bool {
        true
    }
}

// ---- embedding and reranking ---------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EmbedError {
    Unsupported,
    DimensionMismatch,
    OutputTooSmall,
    ModelUnavailable,
    TokenOverflow,
    BudgetExceeded,
    Backend,
}

impl fmt::Display for EmbedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Unsupported => "unsupported model",
            Self::DimensionMismatch => "dimension mismatch",
            Self::OutputTooSmall => "output buffer too small",
            Self::ModelUnavailable => "model unavailable",
            Self::TokenOverflow => "token overflow",
            Self::BudgetExceeded => "budget exceeded",
            Self::Backend => "backend error",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbedSpec {
    pub model_id: ModelId,
    pub dim: u16,
    pub tokenizer_version: u16,
    pub embedding_version: u16,
}

pub trait Embedder {
    fn spec(&self) -> EmbedSpec;
    fn model_id(&self) -> &str;
    fn dimensions(&self) -> usize;
    /// Maximum token window accepted by the underlying model before truncation.
    fn max_tokens(&self) -> u16 {
        512
    }
    /// Writes `inputs.len() * dimensions` L2-normalized `f32`s, row-major.
    fn embed_batch(&self, inputs: &[&str], output: &mut [f32]) -> Result<(), EmbedError>;
    /// Embeds search queries (applies model-specific query prefix when required).
    fn embed_queries(&self, inputs: &[&str], output: &mut [f32]) -> Result<(), EmbedError> {
        self.embed_batch(inputs, output)
    }
    /// Embeds document passages (applies model-specific passage prefix when required).
    fn embed_passages(&self, inputs: &[&str], output: &mut [f32]) -> Result<(), EmbedError> {
        self.embed_batch(inputs, output)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RerankTier {
    None,
    CrossEncoder,
    ColBert { token_dim: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub chunk_id: ChunkId,
    pub score_q16: i64,
    pub text_offset: u64,
    pub text_len: u32,
}

pub trait Reranker {
    fn tier(&self) -> RerankTier;
    fn score_pairs(
        &self,
        query: &[u8],
        pairs: &[Candidate],
        out: &mut [f32],
    ) -> Result<(), EmbedError>;
}

// ---- ANN -----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VectorMetric {
    Dot,
    Cosine,
    L2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuantKind {
    F32,
    F16,
    I8,
    Pq8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnnConfig {
    pub dim: u16,
    pub metric: VectorMetric,
    pub quant: QuantKind,
    pub m: u16,
    pub m0: u16,
    pub ef_construction: u16,
    pub ef_search: u16,
    pub nlist: u16,
    pub nprobe: u8,
    pub pq_m: u8,
    pub pq_bits: u8,
}

impl Default for AnnConfig {
    fn default() -> Self {
        Self {
            dim: 384,
            metric: VectorMetric::Cosine,
            quant: QuantKind::I8,
            m: 16,
            m0: 32,
            ef_construction: 200,
            ef_search: 64,
            nlist: 1024,
            nprobe: 8,
            pq_m: 8,
            pq_bits: 8,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnnHit {
    pub id: VectorId,
    pub score_q16: i32,
}

pub trait AnnIndex {
    type Error: fmt::Display + 'static;
    fn config(&self) -> AnnConfig;
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn insert(&mut self, id: VectorId, vector: &[f32]) -> Result<(), Self::Error>;
    /// Tombstone, not a physical delete: segments are append-only.
    fn delete(&mut self, id: VectorId) -> Result<bool, Self::Error>;
    fn search(&self, query: &[f32], k: usize, out: &mut [AnnHit]) -> Result<usize, Self::Error>;
    fn compact(&mut self, live: &dyn Fn(VectorId) -> bool) -> Result<u64, Self::Error>;
}

// ---- index writing -------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileRecord {
    pub file_id: FileId,
    pub content_hash: ContentHash,
    pub extractor_version: u16,
    pub index_version: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkRecord {
    pub chunk_id: ChunkId,
    pub file_id: FileId,
    pub text_hash: TextHash,
    pub start_byte: u64,
    pub end_byte: u64,
    pub ordinal: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Posting {
    pub doc_id: DocId,
    pub tf: u16,
    /// Bit 0 filename, 1 title, 2 path, 3 body, 4 code, 5 metadata, 6 OCR,
    /// 7 transcript.
    pub field_mask: u8,
}

pub trait IndexWriter {
    type Error: fmt::Display + 'static;
    fn begin(&mut self) -> Result<TxnId, Self::Error>;
    fn put_file(&mut self, t: TxnId, record: &FileRecord) -> Result<(), Self::Error>;
    fn put_chunk(&mut self, t: TxnId, record: &ChunkRecord) -> Result<(), Self::Error>;
    fn put_posting(&mut self, t: TxnId, term: TermId, posting: &Posting)
    -> Result<(), Self::Error>;
    fn put_vector(&mut self, t: TxnId, id: VectorId, code: &[u8]) -> Result<(), Self::Error>;
    fn delete_file(&mut self, t: TxnId, file_id: FileId) -> Result<(), Self::Error>;
    /// Segments are fsynced, then the generation is published. A crash before
    /// publish leaves the previous generation live.
    fn commit(&mut self, t: TxnId) -> Result<Generation, Self::Error>;
    fn abort(&mut self, t: TxnId) -> Result<(), Self::Error>;
}

// ---- clock, ids, diagnostics, config -------------------------------------

pub trait Clock {
    /// Monotonic, for latency diagnostics only.
    fn monotonic_ns(&self) -> u64;
    /// Wall clock, for display only. Never used for ordering.
    fn wall_ns(&self) -> i64;
}

pub trait IdGenerator {
    fn file_id(&self, meta: &FileMetadata, path: PathRef<'_>) -> FileId;
    fn next_nonce(&mut self, out: &mut [u8; 24]);
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Coverage {
    pub files_total: u64,
    pub files_indexed_exact: u64,
    pub files_indexed_lexical: u64,
    pub files_indexed_semantic: u64,
    pub stale_files: u64,
    pub last_generation: Generation,
    pub extractor_version: u16,
    pub tokenizer_version: u16,
    pub index_version: u16,
}

impl Coverage {
    pub fn lexical_ratio_permille(self) -> u16 {
        if self.files_total == 0 {
            return 0;
        }
        (self.files_indexed_lexical.min(self.files_total) * 1000 / self.files_total) as u16
    }
    pub fn semantic_fresh(self) -> bool {
        self.stale_files == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StageId {
    Exact = 1,
    Lexical = 2,
    Dense = 3,
    Rrf = 4,
    Rerank = 5,
    Dedup = 6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiagRow {
    pub stage: StageId,
    pub ns: u64,
    pub candidates: u32,
    pub code: u16,
}

pub trait Diagnostics {
    fn coverage(&self) -> Coverage;
    fn record(&mut self, row: DiagRow);
    fn snapshot(&self, out: &mut [DiagRow]) -> usize;
}

/// The configuration schema. Every field is a fixed-width integer so the
/// config can be encoded into a segment header and diffed byte-for-byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreConfig {
    pub chunk_tokens_min: u16,
    pub chunk_tokens_max: u16,
    /// Q0.8; 51..=64 is 20..=25% overlap.
    pub chunk_overlap_q8: u8,
    pub rrf_k: u16,
    pub lexical_k: u16,
    pub dense_k: u16,
    pub rrf_out: u16,
    pub rerank_k: u16,
    pub per_file_cap: u8,
    /// Q0.8 field weights, bit order as [`Posting::field_mask`].
    pub field_weights_q8: [u16; 8],
    pub scratch_bytes: u32,
    pub ram_ceiling_mb: u32,
    pub min_coverage_permille: u16,
    pub bm25: Bm25,
}

impl CoreConfig {
    pub const DEFAULT: Self = Self {
        chunk_tokens_min: 500,
        chunk_tokens_max: 1500,
        chunk_overlap_q8: 56, // ~22%
        rrf_k: 60,
        lexical_k: 100,
        dense_k: 100,
        rrf_out: 50,
        rerank_k: 20,
        per_file_cap: 3,
        field_weights_q8: [256, 230, 179, 256, 205, 128, 102, 115],
        scratch_bytes: 1 << 20,
        ram_ceiling_mb: 512,
        min_coverage_permille: 950,
        bm25: Bm25::DEFAULT,
    };

    pub fn validate(self) -> Result<()> {
        if self.chunk_tokens_min == 0 || self.chunk_tokens_min > self.chunk_tokens_max {
            return Err(CoreError::Malformed("config: chunk token range"));
        }
        if !(51..=64).contains(&self.chunk_overlap_q8) {
            return Err(CoreError::Malformed("config: overlap must be 20..=25%"));
        }
        if self.rrf_k == 0 || self.lexical_k == 0 || self.dense_k == 0 || self.rrf_out == 0 {
            return Err(CoreError::Malformed("config: zero candidate cap"));
        }
        if self.min_coverage_permille > 1000 {
            return Err(CoreError::Malformed("config: coverage"));
        }
        if self.field_weights_q8.contains(&0) {
            return Err(CoreError::Malformed("config: zero field weight"));
        }
        if self.ram_ceiling_mb == 0 {
            return Err(CoreError::Malformed("config: RAM ceiling"));
        }
        Ok(())
    }

    /// Whether the state permits a semantic arm. Mirrors
    /// [`crate::query::IndexState::semantic_ready`] so the planner and the
    /// config cannot disagree about the hard freshness rule.
    pub fn semantic_allowed(self, state: IndexState) -> bool {
        state.lexical_ready
            && state.coverage_permille >= self.min_coverage_permille
            && state.pending_chunks == 0
    }
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// A tiny in-memory `FileSystem`, used to prove `dyn` compatibility.
    struct MemFs {
        data: Vec<u8>,
    }

    impl FileSystem for MemFs {
        type Error = CoreError;

        fn stat(&self, _path: PathRef<'_>) -> Result<FileMetadata, Self::Error> {
            Ok(FileMetadata {
                size: self.data.len() as u64,
                mtime_ns: 0,
                ctime_ns: 0,
                volume_id: 1,
                file_number: 2,
                mode: 0o644,
                is_dir: false,
            })
        }

        fn read_at(
            &self,
            _path: PathRef<'_>,
            offset: u64,
            buf: &mut [u8],
        ) -> Result<usize, Self::Error> {
            let at = offset as usize;
            if at >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.data.len() - at);
            buf[..n].copy_from_slice(&self.data[at..at + n]);
            Ok(n)
        }

        fn stream_range(
            &self,
            path: PathRef<'_>,
            offset: u64,
            len: usize,
            sink: &mut dyn ReadSink,
        ) -> Result<u64, Self::Error> {
            let mut buf = vec![0u8; len];
            let n = self.read_at(path, offset, &mut buf)?;
            sink.on_chunk(offset, &buf[..n])
                .map_err(|_| CoreError::Capacity)?;
            sink.on_end(n as u64);
            Ok(n as u64)
        }
    }

    #[test]
    fn filesystem_is_object_safe_and_reads_into_a_caller_buffer() {
        let fs = MemFs {
            data: b"hello rgy".to_vec(),
        };
        let fs: &dyn FileSystem<Error = CoreError> = &fs;
        let meta = fs.stat(PathRef::new(b"/x")).unwrap();
        assert_eq!(meta.size, 9);
        let mut buf = [0u8; 4];
        assert_eq!(fs.read_at(PathRef::new(b"/x"), 6, &mut buf).unwrap(), 3);
        assert_eq!(&buf[..3], b"rgy");
        assert_eq!(fs.read_at(PathRef::new(b"/x"), 99, &mut buf).unwrap(), 0);
    }

    #[test]
    fn with_bytes_exposes_the_zero_copy_fast_path() {
        let region = b"mmap bytes";
        let len = with_bytes(region, |b| b.len());
        assert_eq!(len, 10);
    }

    #[test]
    fn path_ref_carries_bytes_without_assuming_utf8() {
        let p = PathRef::new(b"/tmp/\xff\xfe");
        assert!(p.is_absolute());
        assert_eq!(p.as_bytes(), b"/tmp/\xff\xfe");
    }

    #[test]
    fn default_config_validates_and_rejects_bad_overlap() {
        assert_eq!(CoreConfig::DEFAULT.validate(), Ok(()));
        let mut bad = CoreConfig::DEFAULT;
        bad.chunk_overlap_q8 = 200;
        assert!(bad.validate().is_err());
        let mut bad = CoreConfig::DEFAULT;
        bad.rrf_k = 0;
        assert!(bad.validate().is_err());
    }

    #[test]
    fn config_and_planner_agree_on_semantic_freshness() {
        let cfg = CoreConfig::DEFAULT;
        assert!(cfg.semantic_allowed(IndexState::FRESH));
        let stale = IndexState {
            coverage_permille: 984,
            pending_chunks: 137,
            lexical_ready: true,
        };
        assert!(!cfg.semantic_allowed(stale));
    }

    #[test]
    fn coverage_is_recomputed_not_trusted() {
        let c = Coverage {
            files_total: 100,
            files_indexed_exact: 100,
            files_indexed_lexical: 98,
            files_indexed_semantic: 98,
            stale_files: 2,
            last_generation: 7,
            extractor_version: 1,
            tokenizer_version: 1,
            index_version: 2,
        };
        assert_eq!(c.lexical_ratio_permille(), 980);
        assert!(!c.semantic_fresh());
    }

    #[test]
    fn the_content_hasher_is_deterministic_and_part_sensitive() {
        let h = Fnv128Hasher;
        assert_eq!(h.hash(b"abc"), h.hash(b"abc"));
        assert_ne!(h.hash(b"abc"), h.hash(b"abd"));
        // The part boundary is folded in, so a split differs from a join.
        assert_ne!(h.hash_parts(&[b"ab", b"c"]), h.hash_parts(&[b"a", b"bc"]));
        assert_eq!(h.hash_parts(&[b"abc"]), h.hash(b"abc"));
        assert_eq!(h.name(), "fnv1a-128");
    }

    #[test]
    fn the_content_hash_is_thirty_two_bytes_and_non_zero() {
        let h = Fnv128Hasher.hash(b"");
        assert_ne!(h.0, [0u8; 32]);
        assert_eq!(h.0.len(), 32);
    }
}
