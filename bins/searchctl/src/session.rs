// SPDX-License-Identifier: AGPL-3.0-only

//! The retrieval session: the index, the model and the graph, held open.
//!
//! The command line pays its start-up on every invocation: it opens the
//! store, reads the lexical segment, loads the model (ninety megabytes
//! and a shape inference) and builds the graph. That is the right shape
//! for a one-shot command and the wrong shape for a resident daemon, whose
//! whole point is that the second question costs a fraction of the first.
//!
//! **The session is that resident shape, in one place.** It holds the
//! expensive parts -- the store, the manifest, the lexical segment, the
//! chunk and file records, the embedder, the graph, the cross-encoder --
//! and answers a question from what is already in memory. The one-shot
//! path uses it too, so there is ONE implementation of the retrieval and
//! not a fast one and a slow one that disagree.
//!
//! What is per question, and stays per question: the query's terms, its
//! vector, the plan the mode asks for, and the answer itself. Those are
//! the question, not the machine.

use rgy_core::traits::Coverage;
use rgy_core::traits::Embedder;

/// The int8 kernels this host can actually run.
///
/// `rgy-ann` is `no_std` in every build — the CI builds it for
/// `x86_64-unknown-none` — so it cannot ask the CPU, and the caller is the one
/// that hands the capability word in. This is that caller: one function, so
/// the two places that open an index cannot disagree about the kernel.
///
/// The answer is a permission and not a feature list: `avx512vnni` is set only
/// when the VNNI bit **and** the `avx512f` and `avx512bw` bits the kernel's
/// loads and compares need are all there, because a bit without the register
/// state is a SIGILL and not a capability.
pub(crate) fn host_caps() -> rgy_ann::quant::distance::SimdCaps {
    #[cfg(target_arch = "x86_64")]
    {
        rgy_ann::quant::distance::SimdCaps {
            avx2: std::is_x86_feature_detected!("avx2"),
            avx512vnni: std::is_x86_feature_detected!("avx512vnni")
                && std::is_x86_feature_detected!("avx512f")
                && std::is_x86_feature_detected!("avx512bw"),
            avx512vpopcntdq: std::is_x86_feature_detected!("avx512vpopcntdq")
                && std::is_x86_feature_detected!("avx512f")
                && std::is_x86_feature_detected!("avx512vl"),
            popcnt: std::is_x86_feature_detected!("popcnt"),
            neon_sdot: false,
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        rgy_ann::quant::distance::SimdCaps {
            avx2: false,
            avx512vnni: false,
            avx512vpopcntdq: false,
            popcnt: false,
            neon_sdot: std::arch::is_aarch64_feature_detected!("dotprod"),
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        rgy_ann::quant::distance::SimdCaps::NONE
    }
}

/// When the session started.
///
/// The age is a PROCESS fact and not a session fact, so it lives in a
/// static: the daemon's age is not the age of the last question.
static SESSION_STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn session_started() -> std::time::Instant {
    *SESSION_STARTED.get_or_init(std::time::Instant::now)
}

/// The chunk and file records, as the executor describes a hit.///
/// The executor asks for a hit's span, its file, its ordinal and its
/// text; the records are the answer, and they are read ONCE when the
/// session opens.
pub struct LoadedSegments {
    pub chunks: Vec<rgy_core::format::ChunkRecord128>,
    pub files: Vec<rgy_core::format::FileRecord>,
    chunk_index: std::collections::HashMap<u64, usize>,
    file_index: std::collections::HashMap<u64, usize>,
    norm_path_index: std::sync::OnceLock<std::collections::HashMap<String, u64>>,
    file_first_chunk: std::collections::HashMap<u64, (u32, u64)>,
}

impl LoadedSegments {
    /// Build a segment wrapper with O(1) `chunk_id`, `file_id`, and path lookup tables.
    pub fn new(
        chunks: Vec<rgy_core::format::ChunkRecord128>,
        files: Vec<rgy_core::format::FileRecord>,
    ) -> Self {
        let mut chunk_index = std::collections::HashMap::with_capacity(chunks.len());
        let mut file_first_chunk: std::collections::HashMap<u64, (u32, u64)> =
            std::collections::HashMap::with_capacity(files.len());
        for (i, c) in chunks.iter().enumerate() {
            chunk_index.insert(c.chunk_id, i);
            file_first_chunk
                .entry(c.file_id)
                .and_modify(|prev| {
                    if (c.ordinal, c.chunk_id) < *prev {
                        *prev = (c.ordinal, c.chunk_id);
                    }
                })
                .or_insert((c.ordinal, c.chunk_id));
        }
        let mut file_index = std::collections::HashMap::with_capacity(files.len());
        for (i, f) in files.iter().enumerate() {
            file_index.insert(f.file_id, i);
        }
        Self {
            chunks,
            files,
            chunk_index,
            file_index,
            norm_path_index: std::sync::OnceLock::new(),
            file_first_chunk,
        }
    }

    fn norm_path_index(&self) -> &std::collections::HashMap<String, u64> {
        self.norm_path_index.get_or_init(|| {
            let mut idx = std::collections::HashMap::with_capacity(self.files.len());
            for f in &self.files {
                let norm = normalize_match_path(&String::from_utf8_lossy(&f.path));
                idx.entry(norm).or_insert(f.file_id);
            }
            idx
        })
    }

    #[inline]
    pub(crate) fn chunk(&self, chunk_id: u64) -> Option<&rgy_core::format::ChunkRecord128> {
        self.chunk_index
            .get(&chunk_id)
            .and_then(|&i| self.chunks.get(i))
    }

    #[inline]
    pub(crate) fn path_of(&self, file_id: u64) -> Option<&[u8]> {
        self.file_index
            .get(&file_id)
            .and_then(|&i| self.files.get(i))
            .map(|r| r.path.as_slice())
    }

    #[inline]
    pub(crate) fn first_chunk_of(&self, file_id: u64) -> Option<u64> {
        self.file_first_chunk.get(&file_id).map(|&(_, cid)| cid)
    }

    /// Resolve a TV pack-store relative path (plus manifest `root_path`) to a `file_id`.
    pub(crate) fn resolve_tv_path(&self, tv_root: &str, rel: &str) -> Option<u64> {
        let norm_path_index = self.norm_path_index();
        if !tv_root.is_empty() {
            let joined = normalize_match_path(&join_tv_root(tv_root, rel));
            if let Some(&fid) = norm_path_index.get(&joined) {
                return Some(fid);
            }
        }
        let rel_norm = normalize_match_path(rel);
        if let Some(&fid) = norm_path_index.get(&rel_norm) {
            return Some(fid);
        }
        let suffix = format!("/{}", rel_norm.trim_start_matches('/'));
        norm_path_index
            .iter()
            .filter(|(k, _)| k.ends_with(&suffix))
            .min_by_key(|(k, _)| k.len())
            .map(|(_, &fid)| fid)
    }
}

impl rgy_query::exec::SegmentSource for LoadedSegments {
    fn span_of(&self, chunk_id: u64) -> Option<(u64, u64)> {
        self.chunk(chunk_id).map(|c| (c.start_byte, c.end_byte))
    }
    fn file_of(&self, chunk_id: u64) -> u64 {
        self.chunk(chunk_id).map(|c| c.file_id).unwrap_or(0)
    }
    fn ordinal_of(&self, chunk_id: u64) -> u32 {
        self.chunk(chunk_id).map(|c| c.ordinal).unwrap_or(0)
    }
    fn matched_terms(&self, _chunk_id: u64) -> Vec<u8> {
        Vec::new()
    }
    fn text_span_of(&self, chunk_id: u64) -> Option<(u64, u32)> {
        self.chunk(chunk_id).map(|c| (c.text_offset, c.text_len))
    }
    fn lang_of(&self, chunk_id: u64) -> rgy_core::lang::LangId {
        self.chunk(chunk_id)
            .map(|c| rgy_core::lang::LangId::from_u16(c.lang))
            .unwrap_or(rgy_core::lang::LangId::Unknown)
    }
    fn lang_conf_of(&self, chunk_id: u64) -> u8 {
        self.chunk(chunk_id).map(|c| c.lang_conf_q8).unwrap_or(0)
    }
    fn lang_flags_of(&self, chunk_id: u64) -> u8 {
        self.chunk(chunk_id).map(|c| c.lang_flags).unwrap_or(0)
    }
}

/// The chunk store's text, as the reranker reads it.
///
/// The passages are the document segment's bytes, and the offsets are the
/// chunk records'. The reranker reads the PASSAGE, not the file, so this
/// is the one place the two meet.
///
/// The text is shared, not copied: the session holds the bytes and the
/// reranker holds a handle on them, so the resident daemon keeps one copy
/// of the passages however many questions it answers.
pub struct LoadedText {
    pub text: std::sync::Arc<Vec<u8>>,
}

impl rgy_embed::onnx::PassageSource for LoadedText {
    fn passage(&self, candidate: &rgy_core::traits::Candidate) -> Option<&[u8]> {
        let start = candidate.text_offset as usize;
        let end = start + candidate.text_len as usize;
        self.text.get(start..end)
    }
}

/// Loaded ANN index supporting both HNSW graphs and 1-bit Binary+int8 indexes.
pub enum LoadedAnn {
    Hnsw(Box<rgy_ann::hnsw::Hnsw>),
    Binary(rgy_ann::binary::BinaryIndex),
}

impl rgy_core::traits::AnnIndex for LoadedAnn {
    type Error = rgy_ann::AnnError;

    fn config(&self) -> rgy_core::traits::AnnConfig {
        match self {
            Self::Hnsw(h) => h.config(),
            Self::Binary(b) => rgy_core::traits::AnnConfig {
                dim: b.dim() as u16,
                ..rgy_core::traits::AnnConfig::default()
            },
        }
    }

    fn len(&self) -> u64 {
        match self {
            Self::Hnsw(h) => h.len(),
            Self::Binary(b) => b.len() as u64,
        }
    }

    fn insert(
        &mut self,
        id: rgy_core::traits::VectorId,
        vector: &[f32],
    ) -> Result<(), Self::Error> {
        match self {
            Self::Hnsw(h) => h.insert(id, vector),
            Self::Binary(b) => b.insert(id, vector),
        }
    }

    fn delete(&mut self, id: rgy_core::traits::VectorId) -> Result<bool, Self::Error> {
        match self {
            Self::Hnsw(h) => h.delete(id),
            Self::Binary(b) => Ok(b.delete(id)),
        }
    }

    fn search(
        &self,
        query: &[f32],
        k: usize,
        out: &mut [rgy_core::traits::AnnHit],
    ) -> Result<usize, Self::Error> {
        match self {
            Self::Hnsw(h) => h.search(query, k, out),
            Self::Binary(b) => {
                let hits = b.search_rescore(query, k.min(out.len()), 16);
                let n = hits.len().min(out.len());
                out[..n].copy_from_slice(&hits[..n]);
                Ok(n)
            }
        }
    }

    fn compact(
        &mut self,
        live: &dyn Fn(rgy_core::traits::VectorId) -> bool,
    ) -> Result<u64, Self::Error> {
        match self {
            Self::Hnsw(h) => h.compact(live),
            Self::Binary(_) => Ok(0),
        }
    }
}

enum CachedAnn {
    Hnsw(Box<rgy_ann::hnsw::Hnsw>),
    Binary(rgy_ann::binary::BinaryIndex),
}

impl rgy_core::traits::AnnIndex for CachedAnn {
    type Error = rgy_ann::AnnError;

    fn config(&self) -> rgy_core::traits::AnnConfig {
        match self {
            Self::Hnsw(h) => h.config(),
            Self::Binary(b) => rgy_core::traits::AnnConfig {
                dim: b.dim() as u16,
                ..rgy_core::traits::AnnConfig::default()
            },
        }
    }

    fn len(&self) -> u64 {
        match self {
            Self::Hnsw(h) => h.len(),
            Self::Binary(b) => b.len() as u64,
        }
    }

    fn insert(
        &mut self,
        id: rgy_core::traits::VectorId,
        vector: &[f32],
    ) -> Result<(), Self::Error> {
        match self {
            Self::Hnsw(h) => h.insert(id, vector),
            Self::Binary(b) => b.insert(id, vector),
        }
    }

    fn delete(&mut self, id: rgy_core::traits::VectorId) -> Result<bool, Self::Error> {
        match self {
            Self::Hnsw(h) => h.delete(id),
            Self::Binary(b) => Ok(b.delete(id)),
        }
    }

    fn search(
        &self,
        query: &[f32],
        k: usize,
        out: &mut [rgy_core::traits::AnnHit],
    ) -> Result<usize, Self::Error> {
        match self {
            Self::Hnsw(h) => h.search(query, k, out),
            Self::Binary(b) => {
                let hits = b.search_rescore(query, k.min(out.len()), 16);
                let n = hits.len().min(out.len());
                out[..n].copy_from_slice(&hits[..n]);
                Ok(n)
            }
        }
    }

    fn compact(
        &mut self,
        live: &dyn Fn(rgy_core::traits::VectorId) -> bool,
    ) -> Result<u64, Self::Error> {
        match self {
            Self::Hnsw(h) => h.compact(live),
            Self::Binary(_) => Ok(0),
        }
    }
}

struct CachedShard {
    seq: u16,
    lex_bytes: Vec<u8>,
    lex_lookup: rgy_core::lexical::LexicalLookup,
    segments: LoadedSegments,
    ann: std::sync::OnceLock<Option<CachedAnn>>,
    text: std::sync::OnceLock<std::sync::Arc<Vec<u8>>>,
}

const SHARD_CACHE_CAP: usize = 16;

struct ShardedIndex {
    store: rgy_store::store::Store,
    manifest: rgy_store::manifest::Manifest,
    shard_seqs: Vec<u16>,
    total_chunks: usize,
    caps: rgy_ann::quant::distance::SimdCaps,
    shard_cache: std::sync::Mutex<Vec<std::sync::Arc<CachedShard>>>,
}

struct QueryPlan {
    terms: Vec<Vec<u8>>,
    query_vector: Vec<f32>,
    has_vector: bool,
    q_lang: rgy_core::lang::LangId,
    effective_langs: Vec<rgy_core::lang::LangId>,
    strict_lang: bool,
    plan: rgy_core::query::Plan,
    bm25_k: u16,
    dense_k: u16,
    exact_cap: u16,
}

struct RawCandidateHit {
    shard_seq: u16,
    text_offset: u64,
    text_len: u32,
    path: Vec<u8>,
    ordinal: u32,
    start_byte: u64,
    end_byte: u64,
    file_id: u64,
    score_q16: i64,
    lexical_raw_q16: i64,
    dense_raw_q16: i64,
    exact_raw_q16: i64,
    rerank_q16: i64,
    lang_boost_q16: i64,
    lang: rgy_core::lang::LangId,
    stale: bool,
}

/// Discover an active Tesla Valve pack store for this index/session.
pub(crate) fn resolve_tv_store(opts: &rgy_cli::Opts) -> Option<std::path::PathBuf> {
    if let Some(raw) = opts
        .tv_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = std::path::PathBuf::from(rgy_engine::paths::expand_home(raw));
        return p.join("manifest.tvm").is_file().then_some(p);
    }
    let default_tv = crate::commands::index_root(opts).join("tv");
    default_tv
        .join("manifest.tvm")
        .is_file()
        .then_some(default_tv)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TvRoute {
    None,
    PrimaryExact {
        pattern: String,
        allow_literal_fallback: bool,
    },
    QuotedBoost(Vec<String>),
}

/// Extract non-overlapping `"quoted phrases"` of at least 4 bytes (active 512-bit diode threshold).
fn extract_quoted_phrases(query: &str) -> Vec<String> {
    let mut phrases = Vec::new();
    let bytes = query.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let start = i + 1;
            if let Some(rel_end) = bytes[start..].iter().position(|&b| b == b'"') {
                let end = start + rel_end;
                let inner = query[start..end].trim();
                if inner.len() >= 4 && !phrases.iter().any(|p| p == inner) {
                    phrases.push(inner.to_string());
                }
                i = end + 1;
                continue;
            }
            break;
        }
        i += 1;
    }
    phrases
}

fn extract_hex_token(query: &str) -> Option<&str> {
    for raw in query.split_ascii_whitespace() {
        let tok = raw.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')' | '[' | ']' | ',' | ';' | '.' | ':' | '"' | '\'' | '`'
            )
        });
        if tok.len() >= 3
            && (tok.starts_with("0x") || tok.starts_with("0X"))
            && tok[2..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(tok);
        }
        if tok.len() >= 16 && tok.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(tok);
        }
    }
    None
}

fn extract_advisory_token(query: &str) -> Option<&str> {
    for raw in query.split_ascii_whitespace() {
        let tok = raw.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')' | '[' | ']' | ',' | ';' | '.' | ':' | '"' | '\'' | '`'
            )
        });
        let lower = tok.to_ascii_lowercase();
        for prefix in ["cve-", "ghsa-", "msrc-"] {
            if let Some(rest) = lower.strip_prefix(prefix)
                && rest.len() >= 4
                && rest.as_bytes()[..4].iter().all(u8::is_ascii_digit)
            {
                return Some(tok);
            }
        }
    }
    None
}

fn has_strong_regex_syntax(query: &str) -> bool {
    query
        .bytes()
        .any(|b| matches!(b, b'\\' | b'[' | b']' | b'{' | b'}' | b'|' | b'^' | b'$'))
        || query.contains(".*")
        || query.contains(".+")
}

/// Decide how the Tesla Valve pack store participates for `query` under `mode`.
fn classify_tv_route(query: &str, mode: rgy_cli::Mode, has_tv: bool) -> TvRoute {
    use rgy_core::query::QueryClass;

    if !has_tv {
        return TvRoute::None;
    }
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return TvRoute::None;
    }
    let features = rgy_core::query::classify(trimmed.as_bytes());
    match mode {
        rgy_cli::Mode::Lexical | rgy_cli::Mode::Semantic => TvRoute::None,
        rgy_cli::Mode::Exact => {
            let unquoted = trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(trimmed);
            if features.class == QueryClass::Regex {
                TvRoute::PrimaryExact {
                    pattern: trimmed.to_string(),
                    allow_literal_fallback: true,
                }
            } else if matches!(features.class, QueryClass::ErrorCode | QueryClass::Hex)
                && let Some(tok) = extract_hex_token(unquoted)
            {
                TvRoute::PrimaryExact {
                    pattern: crate::tv_cmd::escape_regex_literal(tok),
                    allow_literal_fallback: false,
                }
            } else if features.class == QueryClass::Cve
                && let Some(tok) = extract_advisory_token(unquoted)
            {
                TvRoute::PrimaryExact {
                    pattern: crate::tv_cmd::escape_regex_literal(tok),
                    allow_literal_fallback: false,
                }
            } else {
                TvRoute::PrimaryExact {
                    pattern: crate::tv_cmd::escape_regex_literal(unquoted),
                    allow_literal_fallback: false,
                }
            }
        }
        rgy_cli::Mode::Hybrid | rgy_cli::Mode::Auto => match features.class {
            QueryClass::Regex => {
                if features.token_count <= 4 || has_strong_regex_syntax(trimmed) {
                    TvRoute::PrimaryExact {
                        pattern: trimmed.to_string(),
                        allow_literal_fallback: true,
                    }
                } else {
                    let quoted = extract_quoted_phrases(trimmed);
                    if quoted.is_empty() {
                        TvRoute::None
                    } else {
                        TvRoute::QuotedBoost(quoted)
                    }
                }
            }
            QueryClass::ErrorCode | QueryClass::Hex => {
                let pat = extract_hex_token(trimmed)
                    .map(crate::tv_cmd::escape_regex_literal)
                    .unwrap_or_else(|| crate::tv_cmd::escape_regex_literal(trimmed));
                TvRoute::PrimaryExact {
                    pattern: pat,
                    allow_literal_fallback: false,
                }
            }
            QueryClass::Cve => {
                let pat = extract_advisory_token(trimmed)
                    .map(crate::tv_cmd::escape_regex_literal)
                    .unwrap_or_else(|| crate::tv_cmd::escape_regex_literal(trimmed));
                TvRoute::PrimaryExact {
                    pattern: pat,
                    allow_literal_fallback: false,
                }
            }
            QueryClass::Path => {
                if features.token_count <= 2 {
                    TvRoute::PrimaryExact {
                        pattern: crate::tv_cmd::escape_regex_literal(trimmed),
                        allow_literal_fallback: false,
                    }
                } else {
                    let quoted = extract_quoted_phrases(trimmed);
                    if quoted.is_empty() {
                        TvRoute::None
                    } else {
                        TvRoute::QuotedBoost(quoted)
                    }
                }
            }
            QueryClass::Uuid | QueryClass::Identifier => TvRoute::PrimaryExact {
                pattern: crate::tv_cmd::escape_regex_literal(trimmed),
                allow_literal_fallback: false,
            },
            QueryClass::Keyword | QueryClass::NaturalLanguage => {
                let quoted = extract_quoted_phrases(trimmed);
                if quoted.is_empty() {
                    TvRoute::None
                } else {
                    TvRoute::QuotedBoost(quoted)
                }
            }
        },
        rgy_cli::Mode::Structured => TvRoute::None,
    }
}

fn join_tv_root(root: &str, rel: &str) -> String {
    let rel = rel.replace('\\', "/");
    if root.is_empty() {
        return rel;
    }
    let clean_root = root.replace('\\', "/");
    let clean_root = if let Some(rest) = clean_root.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else {
        clean_root
            .strip_prefix("//?/")
            .unwrap_or(&clean_root)
            .to_string()
    };
    format!("{}/{}", clean_root.trim_end_matches('/'), rel)
}

fn normalize_match_path(raw: &str) -> String {
    let s = raw.replace('\\', "/");
    let s = if let Some(rest) = s.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else {
        s.strip_prefix("//?/").unwrap_or(&s).to_string()
    };
    let trimmed = s.strip_prefix("./").unwrap_or(&s);
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_uppercase() && bytes[1] == b':' {
        let mut out = String::with_capacity(trimmed.len());
        out.push(bytes[0].to_ascii_lowercase() as char);
        out.push_str(&trimmed[1..]);
        return out;
    }
    trimmed.to_string()
}

struct TvExactArm {
    hits: Vec<rgy_query::exec::Scored>,
}

impl rgy_query::exec::ExactRetriever for TvExactArm {
    fn search(
        &self,
        limit: u16,
    ) -> Result<Vec<rgy_query::exec::Scored>, rgy_query::result::QueryError> {
        let n = usize::from(limit).min(self.hits.len());
        Ok(self.hits[..n].to_vec())
    }
}

/// Execute a Tesla Valve pack-store search and group matches into `(rel_path, count)` ordered descending.
fn run_tv_exact_files(
    store_dir: &std::path::Path,
    mapped: Option<&rgx_core::tv_runtime::MappedStore>,
    pattern: &str,
    raw_query: &str,
    allow_literal_fallback: bool,
) -> Result<(String, Vec<(String, u32)>), String> {
    use rgx_core::tv::query::{ReadMode, SearchConfig};
    use rgx_core::tv_runtime::{
        format::load_raw_manifest,
        searcher::{search_store, search_store_pooled},
    };

    let cfg = SearchConfig {
        line_numbers: true,
        read_mode: if mapped.is_some() {
            ReadMode::Mmap
        } else {
            ReadMode::default()
        },
        ..SearchConfig::default()
    };
    let search_once = |pat: &str| {
        if let Some(store) = mapped {
            search_store_pooled(store, pat, &cfg)
        } else {
            search_store(store_dir, pat, &cfg)
        }
    };
    let matches = match search_once(pattern) {
        Ok((m, _stats)) => m,
        Err(e) if allow_literal_fallback => {
            let escaped = crate::tv_cmd::escape_regex_literal(raw_query.trim());
            search_once(&escaped)
                .map(|(m, _)| m)
                .map_err(|err| format!("TV exact search failed ({e}; literal fallback: {err})"))?
        }
        Err(e) => return Err(format!("TV exact search failed: {e}")),
    };
    let root = if let Some(store) = mapped {
        store
            .snapshot()
            .map(|s| s.manifest.root_path.clone())
            .unwrap_or_default()
    } else {
        load_raw_manifest(store_dir)
            .ok()
            .and_then(|raw| raw.with_verify_crc(false).head().ok())
            .map(|h| h.root_path)
            .unwrap_or_default()
    };
    let mut counts: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for m in matches {
        *counts.entry(m.path).or_insert(0) += 1;
    }
    let mut ranked: Vec<(String, u32)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok((root, ranked))
}

/// Intersect TV file matches across multiple quoted phrases so all phrases appear in admitted files.
fn run_tv_quoted_files(
    store_dir: &std::path::Path,
    mapped: Option<&rgx_core::tv_runtime::MappedStore>,
    phrases: &[String],
) -> Result<(String, Vec<(String, u32)>), String> {
    let mut tv_root = String::new();
    let mut acc: Option<std::collections::HashMap<String, u32>> = None;
    for phrase in phrases {
        let pat = crate::tv_cmd::escape_regex_literal(phrase);
        let (root, files) = run_tv_exact_files(store_dir, mapped, &pat, phrase, false)?;
        if tv_root.is_empty() {
            tv_root = root;
        }
        if files.is_empty() {
            return Ok((tv_root, Vec::new()));
        }
        let mut current: std::collections::HashMap<String, u32> = files.into_iter().collect();
        acc = Some(match acc {
            None => current,
            Some(prev) => {
                let mut next = std::collections::HashMap::new();
                for (path, prev_count) in prev {
                    if let Some(cur_count) = current.remove(&path) {
                        next.insert(path, prev_count.saturating_add(cur_count));
                    }
                }
                next
            }
        });
        if acc
            .as_ref()
            .is_some_and(std::collections::HashMap::is_empty)
        {
            return Ok((tv_root, Vec::new()));
        }
    }
    let mut ranked: Vec<(String, u32)> = acc.unwrap_or_default().into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok((tv_root, ranked))
}

fn build_tv_exact_arm(
    segments: &LoadedSegments,
    tv_root: &str,
    files: &[(String, u32)],
    limit: usize,
) -> Option<TvExactArm> {
    let mut hits = Vec::new();
    let mut seen_chunks = std::collections::HashSet::new();
    for (rel, count) in files {
        if hits.len() >= limit {
            break;
        }
        let Some(file_id) = segments.resolve_tv_path(tv_root, rel) else {
            continue;
        };
        let Some(chunk_id) = segments.first_chunk_of(file_id) else {
            continue;
        };
        if !seen_chunks.insert(chunk_id) {
            continue;
        }
        let score_q16 = i64::from((*count).clamp(1, 1024)) << 16;
        hits.push(rgy_query::exec::Scored {
            chunk_id,
            score_q16,
        });
    }
    if hits.is_empty() {
        None
    } else {
        Some(TvExactArm { hits })
    }
}

fn tv_lang_position_boost_q16(
    lang: rgy_core::lang::LangId,
    order: &[rgy_core::lang::LangId],
) -> i64 {
    if !lang.is_natural() {
        return 0;
    }
    let Some(pos) = order.iter().position(|&l| l == lang) else {
        return 0;
    };
    let boost_q8 = match pos {
        0 => 115,
        1 => 56,
        2 => 26,
        _ => 10,
    };
    (65_536 * boost_q8) / 256
}

fn render_tv_primary_hits(
    segments: Option<&LoadedSegments>,
    tv_root: &str,
    files: &[(String, u32)],
    limit: usize,
    effective_langs: &[rgy_core::lang::LangId],
    strict_lang: bool,
) -> Vec<rgy_cli::RenderedHit> {
    if limit == 0 || files.is_empty() {
        return Vec::new();
    }
    let window = if segments.is_some() && !effective_langs.is_empty() {
        files.len().min(limit.saturating_mul(4).max(limit))
    } else {
        files.len().min(limit)
    };
    let top = &files[..window];
    let raw_scores: Vec<i64> = top
        .iter()
        .map(|(_, c)| i64::from((*c).clamp(1, 1024)) << 16)
        .collect();
    let calibrated = rgy_core::calib::calibrate(&raw_scores);
    let mut hits: Vec<rgy_cli::RenderedHit> = top
        .iter()
        .enumerate()
        .filter_map(|(idx, (rel, _))| {
            let exact_q16 = calibrated
                .get(idx)
                .copied()
                .unwrap_or(rgy_core::calib::ONE_Q16);
            if let Some(segs) = segments
                && let Some(fid) = segs.resolve_tv_path(tv_root, rel)
                && let Some(cid) = segs.first_chunk_of(fid)
            {
                let chunk = segs.chunk(cid);
                let lang_id = chunk
                    .map(|c| rgy_core::lang::LangId::from_u16(c.lang))
                    .unwrap_or(rgy_core::lang::LangId::Unknown);
                if strict_lang
                    && !effective_langs.is_empty()
                    && lang_id != rgy_core::lang::LangId::Unknown
                    && !effective_langs.contains(&lang_id)
                {
                    return None;
                }
                let lang_boost_q16 = if effective_langs.is_empty() {
                    0
                } else {
                    tv_lang_position_boost_q16(lang_id, effective_langs)
                };
                let path = segs
                    .path_of(fid)
                    .map(|p| p.to_vec())
                    .unwrap_or_else(|| join_tv_root(tv_root, rel).into_bytes());
                return Some(rgy_cli::RenderedHit {
                    id: idx as u64 + 1,
                    path,
                    ordinal: chunk.map(|c| c.ordinal).unwrap_or(0),
                    start_byte: chunk.map(|c| c.start_byte).unwrap_or(0),
                    end_byte: chunk.map(|c| c.end_byte).unwrap_or(0),
                    score_q16: exact_q16.saturating_add(lang_boost_q16),
                    lexical_q16: 0,
                    dense_q16: 0,
                    exact_q16,
                    rerank_q16: 0,
                    lang_boost_q16,
                    lang: lang_id.code().to_string(),
                    section: String::new(),
                    stale: false,
                });
            }
            Some(rgy_cli::RenderedHit {
                id: idx as u64 + 1,
                path: join_tv_root(tv_root, rel).into_bytes(),
                ordinal: 0,
                start_byte: 0,
                end_byte: 0,
                score_q16: exact_q16,
                lexical_q16: 0,
                dense_q16: 0,
                exact_q16,
                rerank_q16: 0,
                lang_boost_q16: 0,
                lang: String::from("und"),
                section: String::new(),
                stale: false,
            })
        })
        .collect();
    if !effective_langs.is_empty() && segments.is_some() {
        hits.sort_by(|a, b| b.score_q16.cmp(&a.score_q16).then_with(|| a.id.cmp(&b.id)));
    }
    hits.truncate(limit);
    for (idx, h) in hits.iter_mut().enumerate() {
        h.id = idx as u64 + 1;
    }
    hits
}

/// The retrieval session: everything the answers are computed from.
pub struct RetrievalSession {
    /// The lexical segment's BYTES. The segment itself borrows them, and a
    /// session that owned both would have to own itself; so the session
    /// keeps the bytes and reads the segment's header per question, which
    /// is a handful of integers.
    payload: Vec<u8>,
    /// Prebuilt O(log T) term lookup index + corpus lengths for `payload` on single-shard sessions.
    lex_lookup: Option<rgy_core::lexical::LexicalLookup>,
    /// The chunk and file records, for describing a hit.
    segments: LoadedSegments,
    /// Multi-shard streaming index when the manifest holds >1 shard.
    sharded: Option<ShardedIndex>,
    /// The embedder, when the mode asks for the dense arm.
    embedder: Option<Box<dyn Embedder>>,
    /// The graph or binary ANN index, when the index holds vectors.
    ann: Option<LoadedAnn>,
    /// The cross-encoder, when the tier is installed AND the reader asked
    /// for it. It owns its backend and a handle on the passages, so the
    /// session can hand it to the executor as it is.
    reranker: Option<
        rgy_embed::rerank::cross_encoder::CrossEncoderReranker<
            rgy_embed::onnx::native::NativeCrossEncoder,
            LoadedText,
        >,
    >,
    /// Spec of the installed reranker, used to gate language compatibility.
    reranker_spec: Option<rgy_embed::registry::ModelSpec>,
    /// Corpus language distribution loaded from `lang_profile.tsv`.
    lang_profile: rgy_core::lang::LangProfile,
    /// Optional explicit `--lang-order` override passed on CLI.
    lang_order: Option<String>,
    /// Optional Tesla Valve pack store backing the `Exact` arm.
    tv_store: Option<std::path::PathBuf>,
    /// Warm mapped pool for `tv_store` (reused across queries in one session).
    tv_mapped: Option<std::sync::Arc<rgx_core::tv_runtime::MappedStore>>,
    /// The coverage the executor gates the dense arm on.
    coverage: Coverage,
    /// The arms this session answers in.
    mode: rgy_cli::Mode,
    /// The rerank tier's budget.
    rerank: bool,
    rerank_top: u16,
}

impl RetrievalSession {
    /// Open the session: the index, the model and the graph, once.
    ///
    /// The model is loaded only when the mode asks for the dense arm --
    /// loading it costs the read of ninety megabytes and the shape
    /// inference, and a reader who asked for the lexical arm alone should
    /// not pay it. The same rule the one-shot path follows.
    pub fn open(opts: &rgy_cli::Opts) -> Result<Self, String> {
        let root = crate::commands::index_root(opts);
        let store =
            rgy_store::store::Store::open_with_key(&root, crate::commands::index_key(opts)?)
                .map_err(|e| format!("cannot open the index at {}: {e}", root.display()))?;
        let Some(manifest) = store.current_manifest() else {
            return Err(String::from("no index; run `rgy sync` first"));
        };

        let mut lexical_seqs: Vec<u16> = manifest
            .segments_of(rgy_core::format::SegmentKind::Lexical)
            .map(|r| r.seq)
            .collect();
        lexical_seqs.sort_unstable();
        let Some(&first_lex_seq) = lexical_seqs.first() else {
            return Err(String::from("the index holds no lexical segment"));
        };

        let wants_dense = matches!(
            opts.mode,
            rgy_cli::Mode::Semantic | rgy_cli::Mode::Hybrid | rgy_cli::Mode::Auto
        );
        let embedder = if wants_dense {
            crate::commands::the_search_embedder(opts)
        } else {
            None
        };
        let tv_store = resolve_tv_store(opts);
        let tv_mapped = tv_store.as_deref().and_then(|d| {
            rgx_core::tv_runtime::MappedStore::open(d, rgx_core::tv_runtime::PoolLimits::default())
                .ok()
                .map(std::sync::Arc::new)
        });
        let lang_profile = crate::commands::read_lang_profile(opts);
        let coverage = Coverage {
            files_total: manifest.head.eligible_chunks,
            files_indexed_exact: manifest.head.eligible_chunks,
            files_indexed_lexical: manifest.head.eligible_chunks,
            files_indexed_semantic: manifest.head.embedded_chunks,
            stale_files: 0,
            last_generation: manifest.head.generation,
            extractor_version: 1,
            tokenizer_version: 1,
            index_version: 1,
        };

        if lexical_seqs.len() > 1 {
            let caps = host_caps();
            let total_chunks = manifest.head.eligible_chunks as usize;
            let (reranker, reranker_spec) = if opts.rerank {
                match crate::commands::the_reranker(opts) {
                    Some((backend, spec)) => {
                        let card = spec.card.clone();
                        (
                            Some(rgy_embed::rerank::cross_encoder::CrossEncoderReranker::new(
                                backend,
                                LoadedText {
                                    text: std::sync::Arc::new(Vec::new()),
                                },
                                card,
                            )),
                            Some(spec),
                        )
                    }
                    None => (None, None),
                }
            } else {
                (None, None)
            };
            return Ok(RetrievalSession {
                payload: Vec::new(),
                lex_lookup: None,
                segments: LoadedSegments::new(Vec::new(), Vec::new()),
                sharded: Some(ShardedIndex {
                    store,
                    manifest,
                    shard_seqs: lexical_seqs,
                    total_chunks,
                    caps,
                    shard_cache: std::sync::Mutex::new(Vec::with_capacity(SHARD_CACHE_CAP)),
                }),
                embedder,
                ann: None,
                reranker,
                reranker_spec,
                lang_profile,
                lang_order: opts.lang_order.clone(),
                tv_store,
                tv_mapped,
                coverage,
                mode: opts.mode,
                rerank: opts.rerank,
                rerank_top: opts.rerank_top,
            });
        }

        // Single-shard path: load the shard's segments into memory once.
        let lexical_ref = manifest
            .segments_of(rgy_core::format::SegmentKind::Lexical)
            .find(|r| r.seq == first_lex_seq)
            .ok_or_else(|| String::from("the index holds no lexical segment"))?;
        let payload = store
            .read_segment_payload(lexical_ref.generation, lexical_ref.kind, lexical_ref.seq)
            .map_err(|e| format!("cannot read the lexical segment: {e}"))?;
        // The segment borrows the bytes, so the session keeps the bytes and
        // reads the segment's header per question. The header is a handful
        // of integers, and the postings are read from the bytes.
        let lex_lookup = rgy_core::lexical::LexicalSegment::new(&payload)
            .map_err(|e| format!("the lexical segment is not readable: {e}"))?
            .build_lookup();

        // The chunk records, so a hit can say which chunk it is.
        let mut chunks: Vec<rgy_core::format::ChunkRecord128> = Vec::new();
        if let Some(chunk_ref) = manifest
            .segments_of(rgy_core::format::SegmentKind::Chunk)
            .find(|r| r.seq == first_lex_seq)
            && let Ok(body) =
                store.read_segment_payload(chunk_ref.generation, chunk_ref.kind, chunk_ref.seq)
        {
            for record in body.as_chunks::<128>().0 {
                if let Some(r) = rgy_core::format::ChunkRecord128::decode(record) {
                    chunks.push(r);
                }
            }
        }
        // The file records, so a hit can say which file it is. Only the
        // segment that HOLDS the records is read: the document kind carries
        // three different things, and the others are not file records.
        let mut files: Vec<rgy_core::format::FileRecord> = Vec::new();
        for file_ref in manifest.segments_of(rgy_core::format::SegmentKind::Document) {
            if !crate::commands::is_files_seq(file_ref.seq) {
                continue;
            }
            if let Ok(body) =
                store.read_segment_payload(file_ref.generation, file_ref.kind, file_ref.seq)
                && let Some(records) = rgy_core::format::decode_file_records(&body)
            {
                files.extend(records);
            }
        }

        let ann = if wants_dense {
            let bytes = crate::commands::segment_payload(
                &store,
                &manifest,
                rgy_core::format::SegmentKind::Vector,
                first_lex_seq,
            );
            if bytes.is_empty() {
                None
            } else if bytes.starts_with(b"RGBQ") {
                rgy_ann::binary::BinaryIndex::from_bytes(&bytes, host_caps())
                    .ok()
                    .map(LoadedAnn::Binary)
            } else {
                // The kernel this host can run: an index read from its image
                // starts on the scalar one, and this is what lets the vector
                // kernel be chosen for the search that follows.
                rgy_ann::hnsw::Hnsw::from_bytes(&bytes)
                    .ok()
                    .map(|mut index| {
                        index.set_caps(host_caps());
                        LoadedAnn::Hnsw(Box::new(index))
                    })
            }
        } else {
            None
        };

        // The rerank tier's model and passages. Both are loaded only when
        // the tier runs: the model is ninety megabytes and the passages
        // are another nine. The passages are SHARED -- the reranker holds a
        // handle on them -- so the resident daemon keeps one copy.
        let text: std::sync::Arc<Vec<u8>> = if opts.rerank {
            std::sync::Arc::new(crate::commands::segment_payload(
                &store,
                &manifest,
                rgy_core::format::SegmentKind::Document,
                crate::commands::text_seq_for(first_lex_seq),
            ))
        } else {
            std::sync::Arc::new(Vec::new())
        };
        let (reranker, reranker_spec) = if opts.rerank {
            match crate::commands::the_reranker(opts) {
                Some((backend, spec)) => {
                    let card = spec.card.clone();
                    (
                        Some(rgy_embed::rerank::cross_encoder::CrossEncoderReranker::new(
                            backend,
                            LoadedText { text: text.clone() },
                            card,
                        )),
                        Some(spec),
                    )
                }
                None => (None, None),
            }
        } else {
            (None, None)
        };

        Ok(RetrievalSession {
            payload,
            lex_lookup: Some(lex_lookup),
            segments: LoadedSegments::new(chunks, files),
            sharded: None,
            embedder,
            ann,
            reranker,
            reranker_spec,
            lang_profile,
            lang_order: opts.lang_order.clone(),
            tv_store,
            tv_mapped,
            coverage,
            mode: opts.mode,
            rerank: opts.rerank,
            rerank_top: opts.rerank_top,
        })
    }

    /// The arms this session answers in.
    pub fn mode(&self) -> rgy_cli::Mode {
        self.mode
    }

    /// How many chunks the index holds.
    ///
    /// The status frame says it, and a count of zero about an index of a
    /// thousand chunks is a wrong fact -- a wrong fact is worse than no
    /// fact.
    pub fn chunk_count(&self) -> usize {
        self.sharded
            .as_ref()
            .map_or(self.segments.chunks.len(), |s| s.total_chunks)
    }

    /// How long this session has been open, in seconds.
    ///
    /// The status frame says it, so a reader can tell this daemon from one
    /// that took the socket while it was down.
    pub fn uptime_s(&self) -> u64 {
        session_started().elapsed().as_secs()
    }

    fn prepare_query_plan(&self, query: &str, limit: usize, has_exact_hits: bool) -> QueryPlan {
        let q_lang = rgy_core::lang::detect_query(query.as_bytes()).lang;
        let terms = rgy_query::segments::query_terms_for_lang(query.as_bytes(), q_lang, true);

        let mut query_vector = vec![
            0.0f32;
            self.embedder
                .as_ref()
                .map(|e| e.dimensions())
                .unwrap_or(384)
        ];
        let has_vector = self
            .embedder
            .as_ref()
            .is_some_and(|e| e.embed_queries(&[query], &mut query_vector).is_ok());

        let (effective_langs, strict_lang) =
            resolve_effective_lang_order(q_lang, self.lang_order.as_deref(), &self.lang_profile);

        let features = rgy_core::query::classify(query.as_bytes());
        let corpus_primary = self
            .lang_profile
            .detected_order(50)
            .into_iter()
            .next()
            .unwrap_or(rgy_core::lang::LangId::Unknown);
        let (adaptive_weights, adaptive_rerank_top) =
            rgy_core::query::adaptive_hybrid_weights(features, query.as_bytes(), corpus_primary);

        let k = u16::try_from(limit).unwrap_or(u16::MAX);
        let (exact_cap, bm25_k, dense_k, mut weights, auto_rerank_top) = match self.mode {
            rgy_cli::Mode::Lexical => (0u16, k, 0u16, [256u16, 0, 0], 0u16),
            rgy_cli::Mode::Semantic => (0u16, 0u16, k, [0u16, 256, 0], self.rerank_top),
            _ => (
                if has_exact_hits { k } else { 0 },
                k,
                k,
                adaptive_weights,
                self.rerank_top.max(adaptive_rerank_top),
            ),
        };
        if exact_cap > 0 {
            weights[2] = 96;
        }
        let plan = rgy_core::query::Plan {
            class: features.class,
            mode: match self.mode {
                rgy_cli::Mode::Lexical => rgy_core::query::RetrievalMode::Lexical,
                rgy_cli::Mode::Semantic => rgy_core::query::RetrievalMode::Semantic,
                _ => rgy_core::query::RetrievalMode::Hybrid,
            },
            exact_cap,
            bm25_k,
            dense_k,
            rrf_k: 60,
            rerank_top: if self.rerank { auto_rerank_top } else { 0 },
            per_file_cap: 3,
            weights_q8: weights,
            signals: features.signals,
            degraded: false,
            reason: "the retrieval path",
        };
        QueryPlan {
            terms,
            query_vector,
            has_vector,
            q_lang,
            effective_langs,
            strict_lang,
            plan,
            bm25_k,
            dense_k,
            exact_cap,
        }
    }

    /// Answer a question, from what is already in memory (single-shard) or by streaming shards.
    pub fn answer(&self, query: &str, limit: usize) -> Result<Vec<rgy_cli::RenderedHit>, String> {
        let tv_route = classify_tv_route(query, self.mode, self.tv_store.is_some());
        let mut quoted_tv_matches: Option<(String, Vec<(String, u32)>)> = None;
        if let Some(store_dir) = self.tv_store.as_deref() {
            match tv_route {
                TvRoute::PrimaryExact {
                    ref pattern,
                    allow_literal_fallback,
                } => {
                    let (tv_root, tv_files) = run_tv_exact_files(
                        store_dir,
                        self.tv_mapped.as_deref(),
                        pattern,
                        query,
                        allow_literal_fallback,
                    )?;
                    if !tv_files.is_empty() {
                        let q_lang = rgy_core::lang::detect_query(query.as_bytes()).lang;
                        let (effective_langs, strict_lang) = resolve_effective_lang_order(
                            q_lang,
                            self.lang_order.as_deref(),
                            &self.lang_profile,
                        );
                        let segs = self.sharded.is_none().then_some(&self.segments);
                        return Ok(render_tv_primary_hits(
                            segs,
                            &tv_root,
                            &tv_files,
                            limit,
                            &effective_langs,
                            strict_lang,
                        ));
                    }
                    if self.mode == rgy_cli::Mode::Exact {
                        return Ok(Vec::new());
                    }
                }
                TvRoute::QuotedBoost(ref phrases) => {
                    let (tv_root, tv_files) =
                        run_tv_quoted_files(store_dir, self.tv_mapped.as_deref(), phrases)?;
                    if !tv_files.is_empty() {
                        quoted_tv_matches = Some((tv_root, tv_files));
                    }
                }
                TvRoute::None => {}
            }
        }

        let qp = self.prepare_query_plan(query, limit, quoted_tv_matches.is_some());
        if let Some(sharded) = self.sharded.as_ref() {
            return self.answer_sharded(sharded, query, limit, &qp, quoted_tv_matches.as_ref());
        }

        let segment = rgy_core::lexical::LexicalSegment::new(&self.payload)
            .map_err(|e| format!("the lexical segment is not readable: {e}"))?;
        let config = rgy_core::traits::CoreConfig::DEFAULT;
        let weights = rgy_query::segments::field_weights(&config);
        let retriever = match self.lex_lookup.as_ref() {
            Some(lookup) => rgy_query::segments::SegmentLexical::with_borrowed_lookup(
                segment,
                lookup,
                qp.terms.clone(),
                weights,
            ),
            None => rgy_query::segments::SegmentLexical::new(segment, qp.terms.clone(), weights),
        };

        let dense_arm = match (self.ann.as_ref(), qp.has_vector) {
            (Some(index), true) => Some(rgy_query::segments::SegmentDense::new(
                index,
                qp.query_vector.clone(),
            )),
            _ => None,
        };
        let dense_k = if dense_arm.is_some() { qp.dense_k } else { 0 };

        let exact_arm = quoted_tv_matches.as_ref().and_then(|(tv_root, files)| {
            build_tv_exact_arm(&self.segments, tv_root, files, limit.max(100))
        });
        let mut plan = qp.plan;
        if exact_arm.is_none() {
            plan.exact_cap = 0;
        }
        let exact_cap = plan.exact_cap;

        let reranker_allowed = match (self.reranker_spec.as_ref(), qp.effective_langs.first()) {
            (Some(spec), Some(primary)) if primary.is_natural() => {
                spec.supports_language(primary.code())
            }
            _ => true,
        };
        let reranker = if reranker_allowed {
            self.reranker.as_ref()
        } else {
            None
        };

        let retrievers = rgy_query::exec::Retrievers {
            exact: exact_arm
                .as_ref()
                .map(|arm| arm as &dyn rgy_query::exec::ExactRetriever),
            lexical: Some(&retriever),
            dense: dense_arm
                .as_ref()
                .map(|arm| arm as &dyn rgy_query::exec::DenseRetriever),
            reranker: reranker.map(|r| r as &dyn rgy_core::traits::Reranker),
            segments: &self.segments,
        };
        let context = rgy_query::exec::ExecContext::new(self.coverage, 0)
            .with_lang_order(&qp.effective_langs, qp.strict_lang)
            .with_relative_fusion(true)
            .with_ltr_rerank(reranker.is_none())
            .with_query_lang(qp.q_lang);
        let set = rgy_query::exec::execute(&plan, &context, &retrievers, query.as_bytes())
            .map_err(|e| format!("the query failed: {e}"))?;

        let raw_candidates: Vec<RawCandidateHit> = set
            .hits
            .iter()
            .map(|h| {
                let chunk = self.segments.chunk(h.chunk_id);
                let file_id = chunk.map(|c| c.file_id).unwrap_or(0);
                let path = self
                    .segments
                    .path_of(file_id)
                    .map(|p| p.to_vec())
                    .unwrap_or_default();
                RawCandidateHit {
                    shard_seq: 0,
                    text_offset: 0,
                    text_len: 0,
                    path,
                    ordinal: chunk.map(|c| c.ordinal).unwrap_or(0),
                    start_byte: chunk.map(|c| c.start_byte).unwrap_or(0),
                    end_byte: chunk.map(|c| c.end_byte).unwrap_or(0),
                    file_id,
                    score_q16: h.score_q16,
                    lexical_raw_q16: h.scores.lexical_q16,
                    dense_raw_q16: h.scores.dense_q16,
                    exact_raw_q16: h.scores.exact_q16,
                    rerank_q16: h.scores.rerank_q16,
                    lang_boost_q16: h.scores.lang_boost_q16,
                    lang: h.lang,
                    stale: h.stale,
                }
            })
            .collect();
        Ok(render_calibrated_hits(
            &raw_candidates,
            qp.bm25_k,
            dense_k,
            exact_cap,
            None,
        ))
    }

    fn answer_sharded(
        &self,
        sharded: &ShardedIndex,
        query: &str,
        limit: usize,
        qp: &QueryPlan,
        quoted_tv: Option<&(String, Vec<(String, u32)>)>,
    ) -> Result<Vec<rgy_cli::RenderedHit>, String> {
        use rgy_core::format::SegmentKind;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        if limit == 0 || sharded.shard_seqs.is_empty() {
            return Ok(Vec::new());
        }

        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8)
            .min(sharded.shard_seqs.len());
        let next_idx = AtomicUsize::new(0);
        let saw_any_dense = AtomicBool::new(false);
        let saw_any_exact = AtomicBool::new(false);
        let coverage = self.coverage;
        let query_bytes = query.as_bytes();
        let config = rgy_core::traits::CoreConfig::DEFAULT;
        let weights = rgy_query::segments::field_weights(&config);

        let reranker_allowed = match (self.reranker_spec.as_ref(), qp.effective_langs.first()) {
            (Some(spec), Some(primary)) if primary.is_natural() => {
                spec.supports_language(primary.code())
            }
            _ => true,
        };
        let active_reranker = if reranker_allowed && qp.plan.rerank_top > 0 {
            self.reranker.as_ref()
        } else {
            None
        };
        let use_shard_ltr = active_reranker.is_none();

        let shard_results: Vec<Result<Vec<RawCandidateHit>, String>> = std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                handles.push(s.spawn(|| {
                    let mut local_hits = Vec::new();
                    loop {
                        let i = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(&seq) = sharded.shard_seqs.get(i) else {
                            break;
                        };
                        let cached = {
                            let mut guard = sharded
                                .shard_cache
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            if let Some(pos) = guard.iter().position(|c| c.seq == seq) {
                                let last = guard.len() - 1;
                                if pos != last {
                                    let item = guard.remove(pos);
                                    guard.push(item);
                                }
                                Some(std::sync::Arc::clone(&guard[last]))
                            } else {
                                None
                            }
                        };
                        let shard = match cached {
                            Some(s) => s,
                            None => {
                                let Some(chunk_ref) = sharded
                                    .manifest
                                    .segments_of(SegmentKind::Chunk)
                                    .find(|r| r.seq == seq)
                                else {
                                    continue;
                                };
                                if chunk_ref.record_count == 0 {
                                    continue;
                                }
                                let Some(lex_ref) = sharded
                                    .manifest
                                    .segments_of(SegmentKind::Lexical)
                                    .find(|r| r.seq == seq)
                                else {
                                    continue;
                                };
                                let lex_bytes = match sharded.store.read_segment_payload(
                                    lex_ref.generation,
                                    lex_ref.kind,
                                    lex_ref.seq,
                                ) {
                                    Ok(b) => b,
                                    Err(e) => {
                                        return Err(format!(
                                            "cannot read lexical shard {seq}: {e}"
                                        ));
                                    }
                                };
                                let lex_lookup =
                                    match rgy_core::lexical::LexicalSegment::new(&lex_bytes) {
                                        Ok(seg) => seg.build_lookup(),
                                        Err(_) => {
                                            return Err(format!(
                                                "lexical shard {seq} is not readable"
                                            ));
                                        }
                                    };
                                let chunk_bytes = match sharded.store.read_segment_payload(
                                    chunk_ref.generation,
                                    chunk_ref.kind,
                                    chunk_ref.seq,
                                ) {
                                    Ok(b) => b,
                                    Err(e) => {
                                        return Err(format!("cannot read chunk shard {seq}: {e}"));
                                    }
                                };
                                let mut chunks =
                                    Vec::with_capacity(chunk_ref.record_count as usize);
                                for raw in chunk_bytes.as_chunks::<128>().0 {
                                    if let Some(c) = rgy_core::format::ChunkRecord128::decode(raw) {
                                        chunks.push(c);
                                    }
                                }
                                drop(chunk_bytes);

                                let file_bytes = crate::commands::segment_payload(
                                    &sharded.store,
                                    &sharded.manifest,
                                    SegmentKind::Document,
                                    crate::commands::files_seq_for(seq),
                                );
                                let files = rgy_core::format::decode_file_records(&file_bytes)
                                    .unwrap_or_default();
                                drop(file_bytes);
                                let segments = LoadedSegments::new(chunks, files);
                                let built = std::sync::Arc::new(CachedShard {
                                    seq,
                                    lex_bytes,
                                    lex_lookup,
                                    segments,
                                    ann: std::sync::OnceLock::new(),
                                    text: std::sync::OnceLock::new(),
                                });
                                let mut guard = sharded
                                    .shard_cache
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                if let Some(pos) = guard.iter().position(|c| c.seq == seq) {
                                    let last = guard.len() - 1;
                                    if pos != last {
                                        let item = guard.remove(pos);
                                        guard.push(item);
                                    }
                                    std::sync::Arc::clone(&guard[last])
                                } else {
                                    if guard.len() >= SHARD_CACHE_CAP {
                                        guard.remove(0);
                                    }
                                    guard.push(std::sync::Arc::clone(&built));
                                    built
                                }
                            }
                        };
                        let Ok(lex_seg) = rgy_core::lexical::LexicalSegment::new(&shard.lex_bytes)
                        else {
                            return Err(format!("lexical shard {seq} is not readable"));
                        };
                        let retriever = rgy_query::segments::SegmentLexical::with_borrowed_lookup(
                            lex_seg,
                            &shard.lex_lookup,
                            qp.terms.clone(),
                            weights,
                        );
                        let segments = &shard.segments;

                        let ann = if qp.dense_k > 0 && qp.has_vector {
                            shard
                                .ann
                                .get_or_init(|| {
                                    let vec_bytes = crate::commands::segment_payload(
                                        &sharded.store,
                                        &sharded.manifest,
                                        SegmentKind::Vector,
                                        seq,
                                    );
                                    if vec_bytes.is_empty() {
                                        None
                                    } else if vec_bytes.starts_with(b"RGBQ") {
                                        rgy_ann::binary::BinaryIndex::from_bytes(
                                            &vec_bytes,
                                            sharded.caps,
                                        )
                                        .ok()
                                        .map(CachedAnn::Binary)
                                    } else {
                                        rgy_ann::hnsw::Hnsw::from_bytes(&vec_bytes).ok().map(
                                            |mut idx| {
                                                idx.set_caps(sharded.caps);
                                                CachedAnn::Hnsw(Box::new(idx))
                                            },
                                        )
                                    }
                                })
                                .as_ref()
                        } else {
                            None
                        };
                        if ann.is_some() {
                            saw_any_dense.store(true, Ordering::Relaxed);
                        }
                        let dense_arm = ann.map(|idx| {
                            rgy_query::segments::SegmentDense::new(idx, qp.query_vector.clone())
                        });

                        let exact_arm = quoted_tv.and_then(|(tv_root, files)| {
                            build_tv_exact_arm(segments, tv_root, files, limit.max(100))
                        });
                        if exact_arm.is_some() {
                            saw_any_exact.store(true, Ordering::Relaxed);
                        }

                        let retrievers = rgy_query::exec::Retrievers {
                            exact: exact_arm
                                .as_ref()
                                .map(|arm| arm as &dyn rgy_query::exec::ExactRetriever),
                            lexical: Some(&retriever),
                            dense: dense_arm
                                .as_ref()
                                .map(|arm| arm as &dyn rgy_query::exec::DenseRetriever),
                            reranker: None,
                            segments,
                        };
                        let mut shard_plan = qp.plan;
                        if exact_arm.is_none() {
                            shard_plan.exact_cap = 0;
                        }
                        shard_plan.rerank_top = 0;
                        let context = rgy_query::exec::ExecContext::new(coverage, 0)
                            .with_lang_order(&qp.effective_langs, qp.strict_lang)
                            .with_relative_fusion(true)
                            .with_ltr_rerank(use_shard_ltr)
                            .with_query_lang(qp.q_lang);
                        let set = match rgy_query::exec::execute(
                            &shard_plan,
                            &context,
                            &retrievers,
                            query_bytes,
                        ) {
                            Ok(s) => s,
                            Err(e) => return Err(format!("query failed on shard {seq}: {e}")),
                        };
                        for h in set.hits {
                            let chunk = segments.chunk(h.chunk_id);
                            let file_id = chunk.map(|c| c.file_id).unwrap_or(0);
                            let path = segments
                                .path_of(file_id)
                                .map(|p| p.to_vec())
                                .unwrap_or_default();
                            local_hits.push(RawCandidateHit {
                                shard_seq: seq,
                                text_offset: chunk.map(|c| c.text_offset).unwrap_or(0),
                                text_len: chunk.map(|c| c.text_len).unwrap_or(0),
                                path,
                                ordinal: chunk.map(|c| c.ordinal).unwrap_or(0),
                                start_byte: chunk.map(|c| c.start_byte).unwrap_or(0),
                                end_byte: chunk.map(|c| c.end_byte).unwrap_or(0),
                                file_id,
                                score_q16: h.score_q16,
                                lexical_raw_q16: h.scores.lexical_q16,
                                dense_raw_q16: h.scores.dense_q16,
                                exact_raw_q16: h.scores.exact_q16,
                                rerank_q16: h.scores.rerank_q16,
                                lang_boost_q16: h.scores.lang_boost_q16,
                                lang: h.lang,
                                stale: h.stale,
                            });
                        }
                    }
                    Ok(local_hits)
                }));
            }
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(String::from("shard query worker panicked")))
                })
                .collect()
        });

        let mut all_candidates = Vec::new();
        for res in shard_results {
            all_candidates.extend(res?);
        }
        let dense_k = if saw_any_dense.load(Ordering::Relaxed) {
            qp.dense_k
        } else {
            0
        };
        let exact_cap = if saw_any_exact.load(Ordering::Relaxed) {
            qp.exact_cap
        } else {
            0
        };
        if let Some(reranker) = active_reranker
            && !all_candidates.is_empty()
        {
            let mut rendered = render_sharded_reranked_hits(
                sharded,
                reranker,
                query_bytes,
                &all_candidates,
                qp,
                dense_k,
                exact_cap,
                limit,
            );
            if rendered.len() > limit {
                rendered.truncate(limit);
            }
            return Ok(rendered);
        }
        let mut rendered = render_calibrated_hits(
            &all_candidates,
            qp.bm25_k,
            dense_k,
            exact_cap,
            Some((qp.plan.per_file_cap as usize, limit)),
        );
        if rendered.len() > limit {
            rendered.truncate(limit);
        }
        Ok(rendered)
    }
}

fn shard_text_bytes(sharded: &ShardedIndex, seq: u16) -> std::sync::Arc<Vec<u8>> {
    let cached_shard = {
        let guard = sharded
            .shard_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.iter().find(|s| s.seq == seq).cloned()
    };
    if let Some(shard) = cached_shard {
        return std::sync::Arc::clone(shard.text.get_or_init(|| {
            std::sync::Arc::new(crate::commands::segment_payload(
                &sharded.store,
                &sharded.manifest,
                rgy_core::format::SegmentKind::Document,
                crate::commands::text_seq_for(seq),
            ))
        }));
    }
    std::sync::Arc::new(crate::commands::segment_payload(
        &sharded.store,
        &sharded.manifest,
        rgy_core::format::SegmentKind::Document,
        crate::commands::text_seq_for(seq),
    ))
}

#[allow(clippy::too_many_arguments)]
fn render_sharded_reranked_hits(
    sharded: &ShardedIndex,
    reranker: &rgy_embed::rerank::cross_encoder::CrossEncoderReranker<
        rgy_embed::onnx::native::NativeCrossEncoder,
        LoadedText,
    >,
    query: &[u8],
    candidates: &[RawCandidateHit],
    qp: &QueryPlan,
    dense_k: u16,
    exact_cap: u16,
    limit: usize,
) -> Vec<rgy_cli::RenderedHit> {
    let lex_raw: Vec<i64> = candidates.iter().map(|h| h.lexical_raw_q16).collect();
    let lex_cal = rgy_core::calib::calibrate(&lex_raw);
    let dense_raw: Vec<i64> = candidates.iter().map(|h| h.dense_raw_q16).collect();
    let dense_cal = rgy_core::calib::calibrate(&dense_raw);
    let exact_raw: Vec<i64> = candidates.iter().map(|h| h.exact_raw_q16).collect();
    let exact_cal = rgy_core::calib::calibrate(&exact_raw);
    let base_raw: Vec<i64> = candidates
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let lex = lex_cal.get(i).copied().unwrap_or(0);
            let dense = dense_cal.get(i).copied().unwrap_or(0);
            let exact = if exact_cap > 0 {
                exact_cal.get(i).copied().unwrap_or(0)
            } else {
                0
            };
            if qp.bm25_k == 0 && dense_k == 0 && exact_cap > 0 {
                exact.saturating_add(h.lang_boost_q16)
            } else {
                let combined = rgy_core::calib::combine(
                    (qp.bm25_k > 0).then_some(lex),
                    (dense_k > 0).then_some(dense),
                );
                let exact_boost = if exact > 0 { (96 * exact) >> 8 } else { 0 };
                combined
                    .saturating_add(exact_boost)
                    .saturating_add(h.lang_boost_q16)
            }
        })
        .collect();
    let rrf_norm = rgy_core::calib::calibrate(&base_raw);

    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by(|&a, &b| {
        base_raw[b]
            .cmp(&base_raw[a])
            .then_with(|| candidates[a].path.cmp(&candidates[b].path))
    });

    let top_n = usize::from(qp.plan.rerank_top).min(order.len());
    let mut shard_texts: std::collections::HashMap<u16, std::sync::Arc<Vec<u8>>> =
        std::collections::HashMap::new();
    for &idx in &order[..top_n] {
        let seq = candidates[idx].shard_seq;
        shard_texts
            .entry(seq)
            .or_insert_with(|| shard_text_bytes(sharded, seq));
    }

    let mut passage_refs: Vec<&[u8]> = Vec::with_capacity(top_n);
    let mut passage_indices: Vec<usize> = Vec::with_capacity(top_n);
    for &idx in &order[..top_n] {
        let c = &candidates[idx];
        if let Some(buf) = shard_texts.get(&c.shard_seq) {
            let start = c.text_offset as usize;
            let end = start.saturating_add(c.text_len as usize);
            if let Some(slice) = buf.get(start..end) {
                passage_refs.push(slice);
                passage_indices.push(idx);
            }
        }
    }

    let mut rerank_cal_by_idx: std::collections::HashMap<usize, i64> =
        std::collections::HashMap::new();
    if !passage_refs.is_empty() {
        let mut raw_scores = vec![f32::NAN; passage_refs.len()];
        if reranker
            .score_passages(query, &passage_refs, &mut raw_scores)
            .is_ok()
        {
            let judged = raw_scores
                .iter()
                .take_while(|s| !s.is_nan())
                .count()
                .min(passage_refs.len());
            if judged > 0 {
                let raw_q16: Vec<i64> = raw_scores[..judged]
                    .iter()
                    .map(|s| (f64::from(*s) * 65536.0) as i64)
                    .collect();
                let cal = rgy_core::calib::calibrate(&raw_q16);
                for (&orig_idx, &ce_q16) in passage_indices[..judged].iter().zip(cal.iter()) {
                    rerank_cal_by_idx.insert(orig_idx, ce_q16);
                }
            }
        }
    }

    const W_LEXICAL: i64 = 77;
    const W_LEXICAL_ONLY: i64 = 110;
    const W_DENSE_ONLY: i64 = 146;
    const W_DENSE: i64 = 102;
    const W_CROSS_ENCODER: i64 = 77;
    const W_INNER: i64 = 218;
    const W_RRF: i64 = 38;

    let mut ranked: Vec<(usize, i64, i64, i64, i64, i64, i64)> = order
        .into_iter()
        .map(|i| {
            let lex = if qp.bm25_k > 0 {
                lex_cal.get(i).copied().unwrap_or(0)
            } else {
                0
            };
            let dense = if dense_k > 0 {
                dense_cal.get(i).copied().unwrap_or(0)
            } else {
                0
            };
            let exact = if exact_cap > 0 {
                exact_cal.get(i).copied().unwrap_or(0)
            } else {
                0
            };
            let ce = rerank_cal_by_idx.get(&i).copied();
            let lang_boost_q16 = if qp.effective_langs.is_empty() {
                0
            } else {
                tv_lang_position_boost_q16(candidates[i].lang, &qp.effective_langs)
            };
            let final_score = if rerank_cal_by_idx.is_empty() {
                base_raw[i].saturating_add(lang_boost_q16)
            } else {
                let inner_base = if let Some(ce_q16) = ce {
                    (W_LEXICAL * lex + W_DENSE * dense + W_CROSS_ENCODER * ce_q16) / 256
                } else {
                    (W_LEXICAL_ONLY * lex + W_DENSE_ONLY * dense) / 256
                };
                let inner = inner_base + exact / 4;
                ((W_INNER * inner + W_RRF * rrf_norm[i]) / 256).saturating_add(lang_boost_q16)
            };
            (
                i,
                final_score,
                lex,
                dense,
                exact,
                ce.unwrap_or(0),
                lang_boost_q16,
            )
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.4.cmp(&a.4))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| candidates[a.0].path.cmp(&candidates[b.0].path))
    });

    let cap = (qp.plan.per_file_cap as usize).max(1);
    let mut counts: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(limit.min(ranked.len()));
    for (i, score_q16, lex, dense, exact, ce, lang_boost_q16) in ranked {
        let h = &candidates[i];
        let cnt = counts.entry(h.file_id).or_insert(0);
        if *cnt >= cap {
            continue;
        }
        *cnt += 1;
        let id = out.len() as u64 + 1;
        out.push(rgy_cli::RenderedHit {
            id,
            path: h.path.clone(),
            ordinal: h.ordinal,
            start_byte: h.start_byte,
            end_byte: h.end_byte,
            score_q16,
            lexical_q16: lex,
            dense_q16: dense,
            exact_q16: exact,
            rerank_q16: ce,
            lang_boost_q16,
            lang: h.lang.code().to_string(),
            section: String::new(),
            stale: h.stale,
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn render_calibrated_hits(
    candidates: &[RawCandidateHit],
    bm25_k: u16,
    dense_k: u16,
    exact_cap: u16,
    sort_and_cap: Option<(usize, usize)>,
) -> Vec<rgy_cli::RenderedHit> {
    let raw: Vec<i64> = candidates.iter().map(|h| h.lexical_raw_q16).collect();
    let calibrated = rgy_core::calib::calibrate(&raw);
    let dense_raw: Vec<i64> = candidates.iter().map(|h| h.dense_raw_q16).collect();
    let dense_calibrated = rgy_core::calib::calibrate(&dense_raw);
    let exact_raw: Vec<i64> = candidates.iter().map(|h| h.exact_raw_q16).collect();
    let exact_calibrated = rgy_core::calib::calibrate(&exact_raw);

    let mut pairs: Vec<(usize, &RawCandidateHit, i64, i64, i64, i64)> = candidates
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let lexical = calibrated.get(i).copied().unwrap_or(0);
            let dense = dense_calibrated.get(i).copied().unwrap_or(0);
            let exact = if exact_cap > 0 {
                exact_calibrated.get(i).copied().unwrap_or(0)
            } else {
                0
            };
            let base_score = if h.rerank_q16 != 0 {
                h.score_q16
            } else if bm25_k == 0 && dense_k == 0 && exact_cap > 0 {
                exact.saturating_add(h.lang_boost_q16)
            } else {
                let combined = rgy_core::calib::combine(
                    (bm25_k > 0).then_some(lexical),
                    (dense_k > 0).then_some(dense),
                );
                let exact_boost = if exact > 0 { (96 * exact) >> 8 } else { 0 };
                combined
                    .saturating_add(exact_boost)
                    .saturating_add(h.lang_boost_q16)
            };
            (i, h, base_score, lexical, dense, exact)
        })
        .collect();

    if let Some((per_file_cap, limit)) = sort_and_cap {
        pairs.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| b.5.cmp(&a.5))
                .then_with(|| b.3.cmp(&a.3))
                .then_with(|| b.4.cmp(&a.4))
                .then_with(|| a.1.path.cmp(&b.1.path))
        });
        let cap = per_file_cap.max(1);
        let mut counts: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
        let mut capped = Vec::with_capacity(limit.min(pairs.len()));
        for item in pairs {
            let cnt = counts.entry(item.1.file_id).or_insert(0);
            if *cnt >= cap {
                continue;
            }
            *cnt += 1;
            capped.push(item);
            if capped.len() >= limit {
                break;
            }
        }
        pairs = capped;
    }

    pairs
        .into_iter()
        .enumerate()
        .map(
            |(idx, (_, h, base_score, lexical, dense, exact))| rgy_cli::RenderedHit {
                id: idx as u64 + 1,
                path: h.path.clone(),
                ordinal: h.ordinal,
                start_byte: h.start_byte,
                end_byte: h.end_byte,
                score_q16: base_score,
                lexical_q16: lexical,
                dense_q16: dense,
                exact_q16: exact,
                rerank_q16: h.rerank_q16,
                lang_boost_q16: h.lang_boost_q16,
                lang: h.lang.code().to_string(),
                section: String::new(),
                stale: h.stale,
            },
        )
        .collect()
}

fn resolve_effective_lang_order(
    q_lang: rgy_core::lang::LangId,
    explicit: Option<&str>,
    profile: &rgy_core::lang::LangProfile,
) -> (Vec<rgy_core::lang::LangId>, bool) {
    use rgy_core::lang::LangId;

    let mut strict = false;
    let mut order: Vec<LangId> = Vec::new();
    let mut saw_auto = false;

    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        for part in raw.split([',', '>']) {
            let token = part.trim();
            if token.is_empty() {
                continue;
            }
            if token.eq_ignore_ascii_case("auto") {
                saw_auto = true;
                continue;
            }
            let tag = if let Some(rest) = token.strip_prefix('=') {
                strict = true;
                rest.trim()
            } else {
                token
            };
            if let Some(id) = LangId::from_tag(tag)
                && id.is_natural()
                && !order.contains(&id)
            {
                order.push(id);
            }
        }
    } else {
        saw_auto = true;
    }

    if saw_auto {
        if q_lang.is_natural() && !order.contains(&q_lang) {
            order.push(q_lang);
        }
        for lang in profile.detected_order(50) {
            if !order.contains(&lang) {
                order.push(lang);
            }
        }
    }

    order.truncate(8);
    (order, strict)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_quoted_phrases_keeps_diode_length_and_dedups() {
        assert_eq!(
            extract_quoted_phrases(r#""alpha beta" foo "x" "alpha beta" "gamma-1""#),
            vec![String::from("alpha beta"), String::from("gamma-1")]
        );
        assert!(extract_quoted_phrases(r#""abc" unclosed "quote"#).is_empty());
    }

    #[test]
    fn classify_tv_route_handles_exact_hybrid_and_explicit_modes() {
        assert_eq!(
            classify_tv_route("0x[0-9a-fA-F]{8}", rgy_cli::Mode::Hybrid, true),
            TvRoute::PrimaryExact {
                pattern: String::from("0x[0-9a-fA-F]{8}"),
                allow_literal_fallback: true,
            }
        );
        assert_eq!(
            classify_tv_route("fn wire_match(", rgy_cli::Mode::Hybrid, true),
            TvRoute::PrimaryExact {
                pattern: String::from("fn wire_match("),
                allow_literal_fallback: true,
            }
        );
        assert_eq!(
            classify_tv_route("adaptive_hybrid_weights", rgy_cli::Mode::Hybrid, true),
            TvRoute::PrimaryExact {
                pattern: String::from("adaptive_hybrid_weights"),
                allow_literal_fallback: false,
            }
        );
        assert_eq!(
            classify_tv_route(
                "error 0x80070005 access denied",
                rgy_cli::Mode::Hybrid,
                true
            ),
            TvRoute::PrimaryExact {
                pattern: String::from("0x80070005"),
                allow_literal_fallback: false,
            }
        );
        assert_eq!(
            classify_tv_route("check CVE-2024-12345 status", rgy_cli::Mode::Hybrid, true),
            TvRoute::PrimaryExact {
                pattern: String::from("CVE-2024-12345"),
                allow_literal_fallback: false,
            }
        );
        // Long SciFact sentence with parenthetical `(+)` must stay on BM25+Dense!
        assert_eq!(
            classify_tv_route(
                "A high microerythrocyte count raises vulnerability in alpha (+)- thalassemia subjects.",
                rgy_cli::Mode::Hybrid,
                true,
            ),
            TvRoute::None
        );
        // Quoted phrase inside a natural query triggers 3-arm fusion boost.
        assert_eq!(
            classify_tv_route(
                r#"how does "reciprocal rank fusion" combine arms?"#,
                rgy_cli::Mode::Hybrid,
                true,
            ),
            TvRoute::QuotedBoost(vec![String::from("reciprocal rank fusion")])
        );
        // Explicit --lexical / --semantic never run TV.
        assert_eq!(
            classify_tv_route("0x80070005", rgy_cli::Mode::Lexical, true),
            TvRoute::None
        );
        assert_eq!(
            classify_tv_route("0x80070005", rgy_cli::Mode::Semantic, true),
            TvRoute::None
        );
        // Without a TV store, hybrid never attempts TV.
        assert_eq!(
            classify_tv_route("adaptive_hybrid_weights", rgy_cli::Mode::Hybrid, false),
            TvRoute::None
        );
    }

    #[test]
    fn normalize_and_resolve_tv_paths_cross_platform() {
        assert_eq!(
            normalize_match_path(r"\\?\C:\Tree\docs\Notes.md"),
            "c:/Tree/docs/Notes.md"
        );
        let segs = LoadedSegments::new(
            vec![rgy_core::format::ChunkRecord128 {
                chunk_id: 10,
                file_id: 1,
                text_hash: [0; 32],
                start_byte: 0,
                end_byte: 50,
                ordinal: 0,
                text_offset: 0,
                text_len: 50,
                flags: 0,
                lang: rgy_core::lang::LangId::En as u16,
                lang_conf_q8: 255,
                lang_flags: 0,
            }],
            vec![rgy_core::format::FileRecord {
                file_id: 1,
                path: b"C:\\corpus\\sub\\file.rs".to_vec(),
            }],
        );
        assert_eq!(
            segs.resolve_tv_path(r"\\?\C:\corpus", r"sub\file.rs"),
            Some(1)
        );
        assert_eq!(segs.resolve_tv_path("", "sub/file.rs"), Some(1));
        assert_eq!(segs.first_chunk_of(1), Some(10));
    }

    #[test]
    fn render_calibrated_hits_applies_exact_boost_when_active() {
        let candidates = vec![
            RawCandidateHit {
                shard_seq: 0,
                text_offset: 0,
                text_len: 0,
                path: b"a.md".to_vec(),
                ordinal: 0,
                start_byte: 0,
                end_byte: 10,
                file_id: 1,
                score_q16: 0,
                lexical_raw_q16: 30_000,
                dense_raw_q16: 40_000,
                exact_raw_q16: 0,
                rerank_q16: 0,
                lang_boost_q16: 0,
                lang: rgy_core::lang::LangId::En,
                stale: false,
            },
            RawCandidateHit {
                shard_seq: 0,
                text_offset: 0,
                text_len: 0,
                path: b"b.md".to_vec(),
                ordinal: 0,
                start_byte: 0,
                end_byte: 10,
                file_id: 2,
                score_q16: 0,
                lexical_raw_q16: 28_000,
                dense_raw_q16: 38_000,
                exact_raw_q16: 65_536,
                rerank_q16: 0,
                lang_boost_q16: 0,
                lang: rgy_core::lang::LangId::En,
                stale: false,
            },
            RawCandidateHit {
                shard_seq: 0,
                text_offset: 0,
                text_len: 0,
                path: b"c.md".to_vec(),
                ordinal: 0,
                start_byte: 0,
                end_byte: 10,
                file_id: 3,
                score_q16: 0,
                lexical_raw_q16: 10_000,
                dense_raw_q16: 10_000,
                exact_raw_q16: 0,
                rerank_q16: 0,
                lang_boost_q16: 0,
                lang: rgy_core::lang::LangId::En,
                stale: false,
            },
        ];
        let hits = render_calibrated_hits(&candidates, 100, 100, 100, Some((3, 10)));
        assert_eq!(hits[0].path, b"b.md");
        assert!(hits[0].exact_q16 > 0);
        assert_eq!(hits[1].exact_q16, 0);
    }
}
