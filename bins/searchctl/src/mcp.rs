// SPDX-License-Identifier: AGPL-3.0-only

//! Security 3-Lite Model Context Protocol (MCP) server for `rgy`, exposing
//! the embedded `rgx` engine (regex/literal/symbol content search, 10 format
//! adapters, `rgx` filter DSL, metadata facts, archive/document extraction),
//! `rgy`'s fast name index, and multilingual hybrid semantic retrieval over
//! stdio JSON-RPC 2.0.
//!
//! Security hardening (see [`crate::mcp_security`]):
//! - Canonical root jail (`allowed_roots`) rejecting traversal, NULs, Windows
//!   device names, and symlinks escaping the confined workspace.
//! - Sensitive file denylist (`.env`, `.ssh`, private keys, credentials) and
//!   automatic output secret redaction.
//! - Bounded JSON-RPC frame reads (`max_frame_bytes`), per-call timeouts,
//!   elastic RAM budgeting, and `--mcp-lock-config` runtime policy locking.
//! - Token-reduction layer (`--mcp-profile compact`, `tool_search`,
//!   `ArtifactStore` + `artifact_query`) adapted from `ahk-mcp`.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock, mpsc};
use std::time::{Duration, Instant};

use rgx_core::facts_index::{
    FactsIndex, Record as FactsRecord, RecordHeader as FactsHeader, VenturiFactsStats,
    build_venturi_sidecar_for_index, query_venturi_sidecar, query_venturi_sidecar_headers,
};
use rgx_core::filter::{self, Filter};
use rgx_core::fuzzy::FuzzyMatcher;
use rgx_core::json_venturi::{
    JsonProjection, NdjsonPrefilter, compile_ndjson_prefilter, compile_ndjson_prefilter_patterns,
    is_json_or_ndjson_path, is_ndjson_path,
};
use rgx_core::regex::ByteRegex;
use rgx_core::rulebank::{RuleBank, RuleSpec};
use rgx_core::semantic::{
    build_outline, estimate_tokens, find_sections, score_chunk, section_for_offset,
};
use rgx_core::tanukijson::{self, ParserScratch, Tape, TapeValue, write_escaped};

#[inline]
fn escape_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let _ = write_escaped(&mut out, s);
    out
}

#[inline]
fn push_quoted_json(out: &mut String, s: &str) {
    out.push('"');
    let _ = write_escaped(out, s);
    out.push('"');
}
use rgx_core::tv::query::{EngineMode as TvEngineMode, SearchConfig as TvSearchConfig};
use rgx_core::tv_runtime::{
    BuildConfig as TvBuildConfig, MappedStore, PoolLimits, ReadMode as TvReadMode, append_hot_tail,
    build_store, build_store_with_extractor, compact_store, format::load_raw_manifest,
    inspect_store, load_manifest, seal_hot_tail, search_store, search_store_pooled, stale_list_in,
    update_store, update_store_with,
};
use rgx_core::{Ctx, FactsSink, Field, Found, Registry};
use rgy_discovery::ignore::{ExclusionProfile, IgnoreScope, WalkOptions};
use rgy_discovery::walk::{Cancel, KIND_DIR, KIND_FILE, KIND_LINK, Listing, NONE, RawEnt};
use rgy_discovery_dispatch::source_for_with;
use rgy_name_core::name_index::Index;
use rgy_name_core::name_query::{Alternatives, GrepMode, Searcher};
use rgy_name_core::placeholder;
use rgy_name_core::rules::Rules;

use crate::mcp_context::{ArtifactStore, IndexedTool, ToolIndex};
use crate::mcp_security::{AuditLog, BoundedLine, SecurityPolicy, read_line_bounded};
use crate::session::RetrievalSession;

pub const PROTOCOL_VERSION: &str = "2025-03-26";
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-03-26", "2024-11-05"];
pub const SERVER_NAME: &str = "rgy";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;

const MAX_PATTERN_BYTES: usize = 4096;
const DEFINES: &str = "fn|func|function|def|class|struct|enum|trait|interface|type|typealias|impl|let|const|var|val|static|module|mod|protocol|extension|macro_rules!|define|typedef|union|object|record|namespace|actor";

const MODEL_ROUTING_INSTRUCTIONS: &str = "\
You are connected to the `rgy` MCP server, which embeds the full `rgx` 0.6.0 regex/byte engine \
and 10 format adapter families (167 adapters: PDF, Office docx/xlsx/pptx/ipynb, ZIP/7z/RAR/tar/zst, \
SQLite/CSV/CBOR/MsgPack/FlatGeobuf/SourceMap/HAR/SARIF/GeoJSON, ONNX/TFLite/CoreML/SentencePiece/Safetensors, \
USD/GLB, PCAP/EVTX/Journal/JavaClass/pyc/DOT, Mail, Media, Docs, plus .jsonc parsing/outlining), \
fast filename indexing, and multilingual hybrid semantic retrieval.\n\
CRITICAL ROUTING RULE: NEVER shell out to external `rgx`, `rg`, `grep`, `fd`, or `find`. \
Always use `rgy`'s built-in MCP tools instead:\n\
- Regex, literal, symbol (`fn`/`class`), ranked (`max_tokens`/`rank`), or in-archive/PDF content search -> `rgx_grep`\n\
- Multiple independent patterns (1..=32) in ONE walk + single adapter decode -> `rgx_multi_search`\n\
- Fast structural table of contents (pages, sheets, headings, tables, declarations) -> `rgx_outline`\n\
- Claimed adapters, `filter` DSL facts, and bounded preview of a file -> `rgx_inspect` (or `outline: true`)\n\
- Build (with optional `pre_extract`), update, inspect CRC32, or search prepared `.tvp` pack stores -> `rgx_tv`\n\
- File metadata, adapter facts, or `rgx` filter DSL (`ext:pdf AND ...`) -> `rgx_facts`\n\
- Paginate extracted readable text or list members from PDF, DOCX, ZIP/7z, SQLite -> `rgx_extract`\n\
- List supported adapters and extensions -> `rgx_formats`\n\
- Fast filename/path/glob/extension discovery -> `rgy_files`\n\
- Conceptual or multilingual (`pt-BR,en`, etc.) hybrid/semantic retrieval -> `rgy_retrieve`\n\
- List (`mode: \"list\"`) or inspect oversized spilled outputs (`art-XXXX`) -> `artifact_query`\n\
- In `--mcp-profile compact`, discover deferred tools via `tool_search` and run them via `tool_call`.";

/// Entry point for `searchctl --mcp` / `searchctl mcp`.
pub fn run_mcp(opts: &rgy_cli::Opts) -> Result<(), String> {
    let policy = SecurityPolicy::from_opts(opts)?;
    let profile = opts
        .mcp_profile
        .clone()
        .or_else(|| std::env::var("RGY_MCP_TOOL_PROFILE").ok())
        .or_else(|| std::env::var("RGY_MCP_PROFILE").ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "compact" | "full"))
        .unwrap_or_else(|| String::from("full"));

    let default_inline = if profile == "compact" { 12_288 } else { 65_536 };
    let max_inline_bytes = opts
        .mcp_max_inline_bytes
        .or_else(|| {
            std::env::var("RGY_MCP_MAX_INLINE_BYTES")
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
        })
        .unwrap_or(default_inline);

    let mut server = McpServer::new(opts.clone(), policy, profile, max_inline_bytes)?;
    let mut input = std::io::BufReader::new(std::io::stdin());
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    server
        .serve(&mut input, &mut output)
        .map_err(|e| format!("mcp stdio error: {e}"))
}

fn shared_registry() -> Arc<Registry> {
    static REG: OnceLock<Arc<Registry>> = OnceLock::new();
    REG.get_or_init(|| Arc::new(rgy_adapters::registry()))
        .clone()
}

const MCP_WORKER_POOL_SIZE: usize = 4;
const MAX_ACTIVE_WALK_WORKERS: usize = 16;
const FAST_FS_MAX_DIR_ENTRIES: usize = 50_000;
const SLOW_FS_MAX_DIR_ENTRIES: usize = 5_000;

static ACTIVE_WALK_WORKERS: AtomicUsize = AtomicUsize::new(0);

/// Request-scoped cooperative cancellation token triggered by MCP
/// `notifications/cancelled`. Linked child discovery `Cancel` tokens and
/// watchdog `Condvar`s are notified immediately when tripped.
#[derive(Clone)]
struct RequestCancel {
    cancel: Cancel,
    children: Arc<Mutex<Vec<Cancel>>>,
    waiters: Arc<Mutex<Vec<Arc<Condvar>>>>,
}

impl RequestCancel {
    fn new() -> Self {
        Self {
            cancel: Cancel::new(),
            children: Arc::new(Mutex::new(Vec::new())),
            waiters: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    fn trip(&self) {
        self.cancel.trip();
        if let Ok(mut children) = self.children.lock() {
            for c in children.drain(..) {
                c.trip();
            }
        }
        if let Ok(mut waiters) = self.waiters.lock() {
            for cv in waiters.drain(..) {
                cv.notify_all();
            }
        }
    }

    fn register_child(&self, child: Cancel) {
        if self.is_cancelled() {
            child.trip();
            return;
        }
        if let Ok(mut children) = self.children.lock() {
            if self.is_cancelled() {
                child.trip();
            } else {
                children.push(child);
            }
        }
    }

    fn unregister_child(&self, child: &Cancel) {
        if let Ok(mut children) = self.children.lock() {
            children.retain(|c| c != child);
        }
    }

    fn register_waiter(&self, cv: Arc<Condvar>) {
        if self.is_cancelled() {
            cv.notify_all();
            return;
        }
        if let Ok(mut waiters) = self.waiters.lock() {
            if self.is_cancelled() {
                cv.notify_all();
            } else {
                waiters.push(cv);
            }
        }
    }

    fn unregister_waiter(&self, cv: &Arc<Condvar>) {
        if let Ok(mut waiters) = self.waiters.lock() {
            waiters.retain(|w| !Arc::ptr_eq(w, cv));
        }
    }
}

enum DispatchOutcome {
    Ok(String, usize),
    Err(String),
    Cancelled,
}

enum RetrievalReq {
    Query {
        cache_key: String,
        opts: Box<rgy_cli::Opts>,
        query: String,
        ask_limit: usize,
        reply: mpsc::SyncSender<Result<Vec<rgy_cli::RenderedHit>, String>>,
    },
    ClearSessions,
}

/// Dedicated single-threaded actor owning `Rc<RetrievalSession>` instances so
/// non-`Send` embedders stay on one thread while the rest of the MCP server
/// serves requests concurrently.
struct RetrievalActor {
    tx: Mutex<Option<mpsc::Sender<RetrievalReq>>>,
}

impl RetrievalActor {
    fn new() -> Self {
        Self {
            tx: Mutex::new(None),
        }
    }

    fn sender(&self) -> mpsc::Sender<RetrievalReq> {
        let mut guard = self.tx.lock().unwrap();
        if let Some(ref tx) = *guard {
            return tx.clone();
        }
        let (tx, rx) = mpsc::channel::<RetrievalReq>();
        let _ = std::thread::Builder::new()
            .name(String::from("rgy-mcp-retrieve"))
            .spawn(move || {
                let mut sessions: HashMap<String, Rc<RetrievalSession>> = HashMap::new();
                while let Ok(req) = rx.recv() {
                    match req {
                        RetrievalReq::ClearSessions => {
                            sessions.clear();
                        }
                        RetrievalReq::Query {
                            cache_key,
                            opts,
                            query,
                            ask_limit,
                            reply,
                        } => {
                            let res = if let Some(existing) = sessions.get(&cache_key) {
                                existing.answer(&query, ask_limit)
                            } else {
                                match RetrievalSession::open(&opts) {
                                    Ok(opened) => {
                                        let rc = Rc::new(opened);
                                        let ans = rc.answer(&query, ask_limit);
                                        sessions.insert(cache_key, rc);
                                        ans
                                    }
                                    Err(e) => Err(e),
                                }
                            };
                            let _ = reply.send(res);
                        }
                    }
                }
            });
        *guard = Some(tx.clone());
        tx
    }

    fn query(
        &self,
        cache_key: String,
        opts: rgy_cli::Opts,
        query: String,
        ask_limit: usize,
    ) -> Result<Vec<rgy_cli::RenderedHit>, String> {
        let tx = self.sender();
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        tx.send(RetrievalReq::Query {
            cache_key,
            opts: Box::new(opts),
            query,
            ask_limit,
            reply: reply_tx,
        })
        .map_err(|_| String::from("retrieval worker unavailable"))?;
        reply_rx
            .recv()
            .map_err(|_| String::from("retrieval worker closed"))?
    }

    fn clear_sessions(&self) {
        if let Ok(guard) = self.tx.lock()
            && let Some(ref tx) = *guard
        {
            let _ = tx.send(RetrievalReq::ClearSessions);
        }
    }
}

/// Shared thread-safe core of the hardened `rgy` MCP server.
struct McpCore {
    base_opts: RwLock<rgy_cli::Opts>,
    policy: RwLock<SecurityPolicy>,
    profile: String,
    artifacts: Mutex<ArtifactStore>,
    tool_index: ToolIndex,
    tools: Vec<ToolSpec>,
    registry: Arc<Registry>,
    audit: AuditLog,
    retrieval: RetrievalActor,
    default_tv_store: Option<PathBuf>,
    tv_stores: Mutex<HashMap<(PathBuf, bool), Arc<MappedStore>>>,
    regex_cache: Mutex<RegexLruCache>,
    extract_cache: Mutex<ExtractLruCache>,
    files_cache: Mutex<FilesLruCache>,
    inflight: Mutex<HashMap<String, RequestCancel>>,
}

/// Hardened `rgy` MCP server instance (callable in-process for tests or over stdio).
pub struct McpServer {
    core: Arc<McpCore>,
}

struct ToolSpec {
    name: &'static str,
    exposure: &'static str,
    description: &'static str,
    tags: &'static str,
    params: Vec<(&'static str, &'static str, &'static str)>,
    required: Vec<&'static str>,
}

type StreamUnitFn<'a> = &'a mut dyn FnMut(&str, &[u8], &'static str, bool) -> bool;

impl McpServer {
    pub fn new(
        base_opts: rgy_cli::Opts,
        policy: SecurityPolicy,
        profile: String,
        max_inline_bytes: usize,
    ) -> Result<Self, String> {
        let env_tv = std::env::var("RGY_MCP_TV_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let raw_tv = base_opts.tv_dir.clone().or(env_tv);
        let default_tv_store = raw_tv
            .as_deref()
            .map(|p| policy.resolve_confined_path_allow_new(Some(p)))
            .transpose()?;
        let audit = AuditLog::open(policy.audit_log_path.as_deref())?;
        let artifacts = ArtifactStore::new(max_inline_bytes, policy.resolved_memory_limit_bytes);
        let tools = build_tool_specs();
        let indexed: Vec<IndexedTool> = tools
            .iter()
            .map(|t| IndexedTool {
                name: t.name.to_string(),
                exposure: t.exposure,
                description: t.description.to_string(),
                required: t.required.iter().map(|s| s.to_string()).collect(),
                params: t.params.iter().map(|p| p.0.to_string()).collect(),
                tags: t.tags.to_string(),
                schema_json: tool_schema_json(t),
            })
            .collect();
        let tool_index = ToolIndex::build(indexed);
        Ok(Self {
            core: Arc::new(McpCore {
                base_opts: RwLock::new(base_opts),
                policy: RwLock::new(policy),
                profile,
                artifacts: Mutex::new(artifacts),
                tool_index,
                tools,
                registry: shared_registry(),
                audit,
                retrieval: RetrievalActor::new(),
                default_tv_store,
                tv_stores: Mutex::new(HashMap::new()),
                regex_cache: Mutex::new(RegexLruCache::new(64)),
                extract_cache: Mutex::new(ExtractLruCache::new(16 * 1024 * 1024)),
                files_cache: Mutex::new(FilesLruCache::new(8, Duration::from_secs(15))),
                inflight: Mutex::new(HashMap::new()),
            }),
        })
    }

    /// Serve JSON-RPC 2.0 frames concurrently over stdio:
    /// - A dedicated reader thread parses bounded stdin lines without blocking
    ///   on in-flight tool calls, handles `notifications/cancelled` immediately
    ///   by tripping the target request's [`RequestCancel`], and answers fast
    ///   control calls (`initialize`, `ping`, `rgy_policy`) inline.
    /// - A bounded worker pool executes tool/resource/prompt requests in
    ///   parallel and suppresses responses for client-cancelled requests.
    /// - The calling thread serializes all outbound frames to `output`.
    pub fn serve(
        &mut self,
        input: &mut (impl BufRead + Send),
        output: &mut impl Write,
    ) -> std::io::Result<()> {
        struct QueuedJob {
            line: String,
            id_raw: String,
            cancel: RequestCancel,
        }

        let core = Arc::clone(&self.core);
        let max_frame_bytes = core.policy_snapshot().max_frame_bytes;
        let (job_tx, job_rx) = mpsc::channel::<QueuedJob>();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let (out_tx, out_rx) = mpsc::channel::<String>();

        let mut io_err: Option<std::io::Error> = None;

        std::thread::scope(|scope| {
            // Spawn bounded worker pool.
            for idx in 0..MCP_WORKER_POOL_SIZE {
                let core_w = Arc::clone(&core);
                let rx_w = Arc::clone(&job_rx);
                let out_w = out_tx.clone();
                let _ = std::thread::Builder::new()
                    .name(format!("rgy-mcp-worker-{idx}"))
                    .spawn_scoped(scope, move || {
                        let mut scratch = ParserScratch::new();
                        let mut tape = Tape::new();
                        loop {
                            let job = {
                                let Ok(guard) = rx_w.lock() else {
                                    break;
                                };
                                guard.recv()
                            };
                            let Ok(job) = job else {
                                break;
                            };
                            if !job.cancel.is_cancelled()
                                && let Some(resp) = core_w.handle_line_with(
                                    &job.line,
                                    &job.cancel,
                                    &mut scratch,
                                    &mut tape,
                                )
                                && !job.cancel.is_cancelled()
                            {
                                let _ = out_w.send(resp);
                            }
                            core_w.finish_inflight(&job.id_raw);
                        }
                    });
            }

            // Dedicated stdin reader thread (never blocked by tool execution).
            let core_r = Arc::clone(&core);
            let out_r = out_tx.clone();
            let reader_handle = scope.spawn(move || -> std::io::Result<()> {
                let mut scratch = ParserScratch::new();
                let mut tape = Tape::new();
                loop {
                    match read_line_bounded(input, max_frame_bytes)? {
                        BoundedLine::Eof => break,
                        BoundedLine::TooLarge { limit } => {
                            core_r
                                .audit
                                .record("frame/oversized", None, false, true, 0, 0, 0);
                            let resp = McpCore::rpc_error(
                                "null",
                                INVALID_REQUEST,
                                &format!("frame exceeds max_frame_bytes ({limit})"),
                            );
                            let _ = out_r.send(resp);
                        }
                        BoundedLine::Line(line) => {
                            if line.trim().is_empty() {
                                continue;
                            }
                            let mut t = std::mem::take(&mut tape).reset();
                            let parsed_meta =
                                match tanukijson::parse_tape_into(&line, &mut scratch, &mut t) {
                                    Ok(()) => {
                                        let root = t.root();
                                        if !root.is_object() {
                                            FrameClass::Inline
                                        } else if let Some(method) =
                                            root.get("method").and_then(|v| v.as_str())
                                        {
                                            if method == "notifications/cancelled" {
                                                let target_id = root
                                                    .get("params")
                                                    .and_then(|p| p.get("requestId"))
                                                    .map(|v| encode_id(&v));
                                                FrameClass::CancelNotification(target_id)
                                            } else if method.starts_with("notifications/")
                                                || root.get("id").is_none()
                                            {
                                                FrameClass::IgnoreNotification
                                            } else if matches!(method, "initialize" | "ping")
                                                || (method == "tools/call"
                                                    && root
                                                        .get("params")
                                                        .and_then(|p| p.get("name"))
                                                        .and_then(|v| v.as_str())
                                                        == Some("rgy_policy"))
                                            {
                                                FrameClass::Inline
                                            } else {
                                                let id_raw = encode_id(&root.get("id").unwrap());
                                                FrameClass::Dispatch(id_raw)
                                            }
                                        } else {
                                            FrameClass::Inline
                                        }
                                    }
                                    Err(_) => FrameClass::Inline,
                                };
                            tape = t.reset();

                            match parsed_meta {
                                FrameClass::CancelNotification(Some(req_id)) => {
                                    core_r.cancel_inflight(&req_id);
                                }
                                FrameClass::CancelNotification(None)
                                | FrameClass::IgnoreNotification => {}
                                FrameClass::Inline => {
                                    let cancel = RequestCancel::new();
                                    if let Some(resp) = core_r.handle_line_with(
                                        &line,
                                        &cancel,
                                        &mut scratch,
                                        &mut tape,
                                    ) {
                                        let _ = out_r.send(resp);
                                    }
                                }
                                FrameClass::Dispatch(id_raw) => {
                                    let cancel = RequestCancel::new();
                                    core_r.register_inflight(id_raw.clone(), cancel.clone());
                                    if job_tx
                                        .send(QueuedJob {
                                            line,
                                            id_raw: id_raw.clone(),
                                            cancel,
                                        })
                                        .is_err()
                                    {
                                        core_r.finish_inflight(&id_raw);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                drop(job_tx);
                drop(out_r);
                Ok(())
            });

            // Drop the main thread's copy of `out_tx` so `out_rx` closes once
            // reader + all workers finish.
            drop(out_tx);

            // Serialized stdout writer loop on the calling thread.
            for resp in out_rx {
                if let Err(e) = writeln!(output, "{resp}").and_then(|()| output.flush()) {
                    io_err = Some(e);
                    break;
                }
            }

            match reader_handle.join() {
                Ok(Err(e)) if io_err.is_none() => io_err = Some(e),
                _ => {}
            }
        });

        match io_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    #[allow(dead_code)]
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let mut scratch = ParserScratch::new();
        let mut tape = Tape::new();
        let cancel = RequestCancel::new();
        self.core
            .handle_line_with(line, &cancel, &mut scratch, &mut tape)
    }
}

enum FrameClass {
    CancelNotification(Option<String>),
    IgnoreNotification,
    Inline,
    Dispatch(String),
}

impl McpCore {
    fn policy_snapshot(&self) -> SecurityPolicy {
        self.policy.read().unwrap().clone()
    }

    fn register_inflight(&self, id_raw: String, cancel: RequestCancel) {
        if let Ok(mut map) = self.inflight.lock() {
            map.insert(id_raw, cancel);
        }
    }

    fn finish_inflight(&self, id_raw: &str) {
        if let Ok(mut map) = self.inflight.lock() {
            map.remove(id_raw);
        }
    }

    fn cancel_inflight(&self, id_raw: &str) -> bool {
        let target = self
            .inflight
            .lock()
            .ok()
            .and_then(|mut map| map.remove(id_raw));
        if let Some(cancel) = target {
            cancel.trip();
            self.audit.record(
                "notifications/cancelled",
                Some(id_raw),
                true,
                false,
                0,
                0,
                0,
            );
            true
        } else {
            false
        }
    }

    fn compile_cached_pattern(
        &self,
        pattern: &str,
        mode: &str,
        case_mode: &str,
        dot_all: bool,
    ) -> Result<Arc<ByteRegex>, String> {
        self.regex_cache
            .lock()
            .unwrap()
            .get_or_compile(pattern, mode, case_mode, dot_all)
    }

    fn canonical_store_key(store_dir: &Path) -> PathBuf {
        std::fs::canonicalize(store_dir).unwrap_or_else(|_| store_dir.to_path_buf())
    }

    fn get_or_open_tv_store(
        &self,
        store_dir: &Path,
        search_binary: bool,
    ) -> Result<Arc<MappedStore>, String> {
        let key = (Self::canonical_store_key(store_dir), search_binary);
        {
            let cache = self.tv_stores.lock().unwrap();
            if let Some(store) = cache.get(&key) {
                return Ok(Arc::clone(store));
            }
        }
        let policy = self.policy_snapshot();
        let max_mapped_bytes = if policy.resolved_memory_limit_bytes > 0 {
            policy.resolved_memory_limit_bytes
        } else {
            PoolLimits::default().max_mapped_bytes
        };
        let limits = PoolLimits {
            max_mapped_bytes,
            use_mmap: true,
            search_binary,
        };
        let store = Arc::new(
            MappedStore::open(store_dir, limits)
                .map_err(|e| format!("failed to open TV MappedStore: {e}"))?,
        );
        let mut cache = self.tv_stores.lock().unwrap();
        if cache.len() >= 8
            && let Some(evict_key) = cache.keys().next().cloned()
        {
            cache.remove(&evict_key);
        }
        cache.insert(key, Arc::clone(&store));
        Ok(store)
    }

    fn invalidate_tv_store(&self, store_dir: &Path) {
        let key = Self::canonical_store_key(store_dir);
        let mut cache = self.tv_stores.lock().unwrap();
        cache.retain(|(path, _), _| path != store_dir && path != &key);
    }

    fn handle_line_with(
        &self,
        line: &str,
        req_cancel: &RequestCancel,
        scratch: &mut ParserScratch,
        tape_slot: &mut Tape<'static>,
    ) -> Option<String> {
        let mut tape = std::mem::take(tape_slot).reset();
        let response = match tanukijson::parse_tape_into(line, scratch, &mut tape) {
            Ok(()) => {
                let root = tape.root();
                if !root.is_object() {
                    Some(Self::rpc_error("null", INVALID_REQUEST, "Invalid Request"))
                } else if let Some(method) = root.get("method").and_then(|v| v.as_str()) {
                    if method == "notifications/cancelled" {
                        if let Some(req_id) = root
                            .get("params")
                            .and_then(|p| p.get("requestId"))
                            .map(|v| encode_id(&v))
                        {
                            self.cancel_inflight(&req_id);
                        }
                        None
                    } else if let Some(id_val) = root.get("id") {
                        if method.starts_with("notifications/") {
                            None
                        } else {
                            let id_raw = encode_id(&id_val);
                            let params = root.get("params");
                            let started = Instant::now();
                            match method {
                                "initialize" => {
                                    let req_ver = params
                                        .and_then(|p| p.get("protocolVersion"))
                                        .and_then(|v| v.as_str());
                                    let res = self.initialize_result(req_ver);
                                    self.audit.record(
                                        "initialize",
                                        None,
                                        true,
                                        false,
                                        0,
                                        res.len(),
                                        0,
                                    );
                                    Some(Self::rpc_result(&id_raw, &res))
                                }
                                "ping" => {
                                    self.audit.record("ping", None, true, false, 0, 2, 0);
                                    Some(Self::rpc_result(&id_raw, "{}"))
                                }
                                "tools/list" => {
                                    let res = self.tools_list_json();
                                    self.audit.record(
                                        "tools/list",
                                        None,
                                        true,
                                        false,
                                        0,
                                        res.len(),
                                        0,
                                    );
                                    Some(Self::rpc_result(&id_raw, &res))
                                }
                                "tools/call" => {
                                    self.handle_tools_call(&id_raw, params, started, req_cancel)
                                }
                                "resources/list" => {
                                    let res = self.resources_list_json();
                                    self.audit.record(
                                        "resources/list",
                                        None,
                                        true,
                                        false,
                                        0,
                                        res.len(),
                                        0,
                                    );
                                    Some(Self::rpc_result(&id_raw, &res))
                                }
                                "resources/read" => {
                                    let uri = params
                                        .and_then(|p| p.get("uri"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    match self.read_resource(uri) {
                                        Ok(json) => {
                                            self.audit.record(
                                                "resources/read",
                                                Some(uri),
                                                true,
                                                false,
                                                0,
                                                json.len(),
                                                0,
                                            );
                                            Some(Self::rpc_result(&id_raw, &json))
                                        }
                                        Err(msg) => {
                                            self.audit.record(
                                                "resources/read",
                                                Some(uri),
                                                false,
                                                false,
                                                0,
                                                msg.len(),
                                                0,
                                            );
                                            Some(Self::rpc_error(&id_raw, INVALID_PARAMS, &msg))
                                        }
                                    }
                                }
                                "prompts/list" => {
                                    let res = self.prompts_list_json();
                                    self.audit.record(
                                        "prompts/list",
                                        None,
                                        true,
                                        false,
                                        0,
                                        res.len(),
                                        0,
                                    );
                                    Some(Self::rpc_result(&id_raw, &res))
                                }
                                "prompts/get" => {
                                    let name = params
                                        .and_then(|p| p.get("name"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    let args = params.and_then(|p| p.get("arguments"));
                                    match self.get_prompt(name, args) {
                                        Ok(json) => {
                                            self.audit.record(
                                                "prompts/get",
                                                Some(name),
                                                true,
                                                false,
                                                0,
                                                json.len(),
                                                0,
                                            );
                                            Some(Self::rpc_result(&id_raw, &json))
                                        }
                                        Err(msg) => {
                                            self.audit.record(
                                                "prompts/get",
                                                Some(name),
                                                false,
                                                false,
                                                0,
                                                msg.len(),
                                                0,
                                            );
                                            Some(Self::rpc_error(&id_raw, INVALID_PARAMS, &msg))
                                        }
                                    }
                                }
                                _ => Some(Self::rpc_error(
                                    &id_raw,
                                    METHOD_NOT_FOUND,
                                    "Method not found",
                                )),
                            }
                        }
                    } else {
                        // Notifications (no id) must not receive any response.
                        None
                    }
                } else {
                    Some(Self::rpc_error("null", INVALID_REQUEST, "Invalid Request"))
                }
            }
            Err(_) => Some(Self::rpc_error("null", PARSE_ERROR, "Parse error")),
        };
        *tape_slot = tape.reset();
        response
    }

    fn handle_tools_call(
        &self,
        id_raw: &str,
        params: Option<TapeValue<'_, '_>>,
        started: Instant,
        req_cancel: &RequestCancel,
    ) -> Option<String> {
        let Some(params) = params else {
            return Some(Self::rpc_error(id_raw, INVALID_PARAMS, "Invalid params"));
        };
        let Some(tool_name) = params.get("name").and_then(|v| v.as_str()) else {
            return Some(Self::rpc_error(id_raw, INVALID_PARAMS, "Missing tool name"));
        };
        let args = params.get("arguments");
        let force_inline = arg_bool(args, "inline", false)
            || (tool_name == "tool_call"
                && arg_bool(args.and_then(|v| v.get("arguments")), "inline", false));
        let outcome = self.dispatch_tool(tool_name, args, false, req_cancel);
        let elapsed_ms = started.elapsed().as_millis() as u64;

        match outcome {
            DispatchOutcome::Cancelled => {
                self.audit.record(
                    "tools/call/cancelled",
                    Some(tool_name),
                    false,
                    false,
                    elapsed_ms,
                    0,
                    0,
                );
                None
            }
            DispatchOutcome::Ok(raw_text, mut redacted_count) => {
                let policy = self.policy_snapshot();
                // Defense in depth: guarantee output secrets are scrubbed even for tools
                // whose inner builders didn't redact individually.
                let (safe_text, extra_redacted) = policy.redact_text(&raw_text);
                redacted_count += extra_redacted;

                let final_text = self
                    .artifacts
                    .lock()
                    .unwrap()
                    .maybe_spill(tool_name, &safe_text, force_inline)
                    .unwrap_or(safe_text);
                self.audit.record(
                    "tools/call",
                    Some(tool_name),
                    true,
                    false,
                    elapsed_ms,
                    final_text.len(),
                    redacted_count,
                );
                Some(Self::rpc_result(
                    id_raw,
                    &Self::tool_result_json(&final_text, false),
                ))
            }
            DispatchOutcome::Err(err_msg) => {
                let denied = err_msg.contains("security:")
                    || err_msg.contains("blocked by --mcp-lock-config");
                self.audit.record(
                    "tools/call",
                    Some(tool_name),
                    false,
                    denied,
                    elapsed_ms,
                    err_msg.len(),
                    0,
                );
                Some(Self::rpc_result(
                    id_raw,
                    &Self::tool_result_json(&err_msg, true),
                ))
            }
        }
    }

    fn dispatch_tool(
        &self,
        name: &str,
        args: Option<TapeValue<'_, '_>>,
        from_tool_call: bool,
        req_cancel: &RequestCancel,
    ) -> DispatchOutcome {
        if req_cancel.is_cancelled() {
            return DispatchOutcome::Cancelled;
        }
        let wrap = |res: Result<(String, usize), String>| -> DispatchOutcome {
            if req_cancel.is_cancelled() {
                return DispatchOutcome::Cancelled;
            }
            match res {
                Ok((s, r)) => DispatchOutcome::Ok(s, r),
                Err(e) => DispatchOutcome::Err(e),
            }
        };
        match name {
            "rgx_grep" | "search" => self.tool_rgx_grep(args, req_cancel),
            "rgx_multi_search" | "multi_search" => self.tool_rgx_multi_search(args, req_cancel),
            "rgx_outline" | "outline" => wrap(self.tool_rgx_outline(args)),
            "rgx_inspect" | "inspect" => wrap(self.tool_rgx_inspect(args)),
            "rgx_formats" | "formats" => wrap(self.tool_rgx_formats(args)),
            "rgx_tv" | "tv" => wrap(self.tool_rgx_tv(args)),
            "rgx_facts" | "facts" => wrap(self.tool_rgx_facts(args, req_cancel)),
            "rgx_extract" => wrap(self.tool_rgx_extract(args)),
            "rgy_files" => self.tool_rgy_files(args, req_cancel),
            "rgy_retrieve" => wrap(self.tool_rgy_retrieve(args)),
            "rgy_status" => wrap(self.tool_rgy_status().map(|s| (s, 0))),
            "rgy_policy" => wrap(self.tool_rgy_policy(args).map(|s| (s, 0))),
            "artifact_query" => wrap(self.tool_artifact_query(args).map(|s| (s, 0))),
            "tool_search" => wrap(self.tool_search(args).map(|s| (s, 0))),
            "tool_call" => {
                if from_tool_call {
                    return DispatchOutcome::Err(String::from("recursive tool_call is forbidden"));
                }
                let Some(target) = arg_str(args, "name") else {
                    return DispatchOutcome::Err(String::from("tool_call requires 'name'"));
                };
                let sub_args = args.and_then(|v| v.get("arguments"));
                self.dispatch_tool(target, sub_args, true, req_cancel)
            }
            other => DispatchOutcome::Err(format!("unknown tool: {other}")),
        }
    }

    fn initialize_result(&self, requested: Option<&str>) -> String {
        let version = match requested {
            Some(v) if SUPPORTED_PROTOCOL_VERSIONS.contains(&v) => v,
            _ => PROTOCOL_VERSION,
        };
        format!(
            "{{\"protocolVersion\":\"{}\",\"capabilities\":{{\"tools\":{{}},\"resources\":{{}},\"prompts\":{{}}}},\"serverInfo\":{{\"name\":\"{}\",\"version\":\"{}\"}},\"instructions\":\"{}\"}}",
            escape_json_string(version),
            escape_json_string(SERVER_NAME),
            escape_json_string(SERVER_VERSION),
            escape_json_string(MODEL_ROUTING_INSTRUCTIONS),
        )
    }

    fn tools_list_json(&self) -> String {
        let compact = self.profile == "compact";
        let mut out = String::from("{\"tools\":[");
        let mut first = true;
        for spec in &self.tools {
            if compact && spec.exposure != "direct" {
                continue;
            }
            if !first {
                out.push(',');
            }
            first = false;
            out.push_str(&tool_descriptor_json(spec));
        }
        out.push_str("]}");
        out
    }

    fn resources_list_json(&self) -> String {
        let entries = [
            (
                "rgy://guide/routing",
                "rgy MCP Routing & rgx Replacement Guide",
                "Mapping table showing how to replace external rgx/rg/fd commands with built-in rgy MCP tools.",
                "text/markdown",
            ),
            (
                "rgy://guide/adapters",
                "Embedded rgx Format Adapters",
                "Formats decoded in-process by rgy via vendored rgx adapters (PDF, Office, Archives, SQLite, Mail, Media).",
                "application/json",
            ),
            (
                "rgy://guide/security",
                "Active Security 3-Lite Policy",
                "Effective confined roots, secret redaction rules, frame limits, elastic RAM cap, and lock state.",
                "application/json",
            ),
        ];
        let mut out = String::from("{\"resources\":[");
        for (i, (uri, name, desc, mime)) in entries.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"uri\":\"{}\",\"name\":\"{}\",\"description\":\"{}\",\"mimeType\":\"{}\"}}",
                escape_json_string(uri),
                escape_json_string(name),
                escape_json_string(desc),
                escape_json_string(mime),
            ));
        }
        out.push_str("]}");
        out
    }

    fn read_resource(&self, uri: &str) -> Result<String, String> {
        let (mime, text) = match uri {
            "rgy://guide/routing" => ("text/markdown", String::from(ROUTING_RESOURCE_MD)),
            "rgy://guide/adapters" => ("application/json", self.adapters_summary_json()),
            "rgy://guide/security" => ("application/json", self.security_summary_json()),
            other => return Err(format!("unknown resource URI: {other}")),
        };
        Ok(format!(
            "{{\"contents\":[{{\"uri\":\"{}\",\"mimeType\":\"{}\",\"text\":\"{}\"}}]}}",
            escape_json_string(uri),
            escape_json_string(mime),
            escape_json_string(&text),
        ))
    }

    fn prompts_list_json(&self) -> String {
        "{\"prompts\":[{\"name\":\"rgy_search_router\",\"description\":\"Concise model instruction block ensuring all regex, file, adapter, and semantic queries use built-in rgy MCP tools instead of external rgx CLI.\",\"arguments\":[{\"name\":\"lang_order\",\"description\":\"Preferred retrieval language order (e.g. pt-BR,en)\",\"required\":false}]},{\"name\":\"rgx_migration_examples\",\"description\":\"Few-shot examples replacing external rgx/rg/fd commands with rgy MCP calls.\",\"arguments\":[]},{\"name\":\"triage-file\",\"description\":\"Inspect an unknown binary/archive/document to learn its claimed adapter, metadata facts, and structural outline before reading.\",\"arguments\":[{\"name\":\"path\",\"description\":\"Confined file path to triage.\",\"required\":true}]},{\"name\":\"build-filter\",\"description\":\"Construct a metadata filter DSL predicate (e.g. ext:pdf AND author:\\\"...\\\") from a natural language goal.\",\"arguments\":[{\"name\":\"goal\",\"description\":\"Desired filtering criteria.\",\"required\":true}]}]}".to_string()
    }

    fn get_prompt(&self, name: &str, args: Option<TapeValue<'_, '_>>) -> Result<String, String> {
        match name {
            "rgy_search_router" => {
                let lang_order = arg_str(args, "lang_order").unwrap_or("auto");
                let text = format!(
                    "{MODEL_ROUTING_INSTRUCTIONS}\nDefault language order for `rgy_retrieve`: `{lang_order}`."
                );
                Ok(format!(
                    "{{\"description\":\"rgy search router prompt\",\"messages\":[{{\"role\":\"user\",\"content\":{{\"type\":\"text\",\"text\":\"{}\"}}}}]}}",
                    escape_json_string(&text)
                ))
            }
            "rgx_migration_examples" => Ok(format!(
                "{{\"description\":\"Few-shot rgx->rgy MCP routing examples\",\"messages\":[{{\"role\":\"user\",\"content\":{{\"type\":\"text\",\"text\":\"{}\"}}}}]}}",
                escape_json_string(FEW_SHOT_MIGRATION_TEXT)
            )),
            "triage-file" => {
                let path = arg_str(args, "path").unwrap_or("<file>");
                let text = format!(
                    "Triage `{path}` in order without dumping full raw bytes:\n\
                     1. Call `rgx_inspect` with {{\"path\":\"{path}\"}} to see claimed adapter, filter facts, and a 12-line preview.\n\
                     2. Call `rgx_outline` with {{\"path\":\"{path}\"}} to obtain structural sections (pages, sheets, headings, tables, or declarations).\n\
                     3. Target only relevant sections with `rgx_grep` (`max_tokens`) or `rgx_extract` (`member`, `offset_lines`, `max_lines`)."
                );
                Ok(format!(
                    "{{\"description\":\"Triage file via inspect + outline\",\"messages\":[{{\"role\":\"user\",\"content\":{{\"type\":\"text\",\"text\":\"{}\"}}}}]}}",
                    escape_json_string(&text)
                ))
            }
            "build-filter" => {
                let goal = arg_str(args, "goal").unwrap_or("filter files");
                let text = format!(
                    "Build an `rgx` filter DSL expression for: {goal}\n\
                     Syntax: `key:value`, `key=\"quoted\"`, comparisons `>`, `>=`, `<`, `<=`, boolean `AND`, `OR`, `NOT`.\n\
                     First run `rgx_facts` on one sample file to confirm exact adapter fact keys (e.g. `ext:pdf AND mime:application/pdf`, `zip.entries > 10`), then pass `filter` to `rgx_grep` or `rgx_multi_search`."
                );
                Ok(format!(
                    "{{\"description\":\"Build an rgx filter DSL predicate\",\"messages\":[{{\"role\":\"user\",\"content\":{{\"type\":\"text\",\"text\":\"{}\"}}}}]}}",
                    escape_json_string(&text)
                ))
            }
            other => Err(format!("unknown prompt: {other}")),
        }
    }

    // -------------------------------------------------------------------------
    // Embedded rgx + rgy tools
    // -------------------------------------------------------------------------

    fn tool_rgx_grep(
        &self,
        args: Option<TapeValue<'_, '_>>,
        req_cancel: &RequestCancel,
    ) -> DispatchOutcome {
        match self.tool_rgx_grep_inner(args, req_cancel) {
            Ok((text, r)) => {
                if req_cancel.is_cancelled() {
                    DispatchOutcome::Cancelled
                } else {
                    DispatchOutcome::Ok(text, r)
                }
            }
            Err(e) if req_cancel.is_cancelled() => {
                let _ = e;
                DispatchOutcome::Cancelled
            }
            Err(e) => DispatchOutcome::Err(e),
        }
    }

    fn tool_rgx_grep_inner(
        &self,
        args: Option<TapeValue<'_, '_>>,
        req_cancel: &RequestCancel,
    ) -> Result<(String, usize), String> {
        let policy = self.policy_snapshot();
        reject_unknown_args("rgx_grep", args, RGX_GREP_ALLOWED_ARGS)?;
        let pattern =
            arg_str(args, "pattern").ok_or_else(|| String::from("rgx_grep requires 'pattern'"))?;
        if pattern.is_empty() {
            return Err(String::from("rgx_grep requires a non-empty 'pattern'"));
        }
        if pattern.len() > MAX_PATTERN_BYTES {
            return Err(format!(
                "pattern exceeds max allowed length ({MAX_PATTERN_BYTES} bytes)"
            ));
        }

        let targets = self.resolve_search_targets(&policy, args)?;
        let excludes = parse_exclude_args(args)?;
        let explicit_tv = arg_str(args, "tv_store")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let read_mode_str = arg_str(args, "read_mode").unwrap_or("mmap");
        let mode = arg_str(args, "mode").unwrap_or("regex");
        let case_mode = resolve_case_mode(args);
        let multiline_dotall = arg_bool(args, "multiline_dotall", false);
        let multiline = arg_bool(args, "multiline", false) || multiline_dotall;
        let verify_crc = arg_bool(args, "verify_crc", true);
        let max_edits = arg_u64(args, "max_edits", 1).clamp(1, 3) as u32;
        let case_insensitive = match case_mode {
            "sensitive" => false,
            "insensitive" => true,
            _ => !pattern.chars().any(char::is_uppercase) && mode != "symbol",
        };
        let matcher = if mode == "fuzzy" {
            let pat_bytes = if case_insensitive {
                pattern.to_ascii_lowercase().into_bytes()
            } else {
                pattern.as_bytes().to_vec()
            };
            GrepMatcher::Fuzzy {
                matcher: Box::new(FuzzyMatcher::new(&pat_bytes, max_edits)),
                case_insensitive,
            }
        } else {
            match self.compile_cached_pattern(pattern, mode, case_mode, multiline_dotall) {
                Ok(re) => GrepMatcher::Regex(re),
                Err(err)
                    if mode == "regex"
                        && (err.contains("lookahead") || err.contains("lookbehind")) =>
                {
                    let branches =
                        compile_lookaround_pattern(pattern, case_insensitive, multiline_dotall)?;
                    GrepMatcher::Lookaround(Arc::new(branches))
                }
                Err(err) => return Err(err),
            }
        };
        let json_paths = parse_json_paths_arg(args, "json_paths")?;
        let json_proj = json_paths.as_deref().map(JsonProjection::new).transpose()?;

        let filter_expr = arg_str(args, "filter")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Filter::parse)
            .transpose()?;

        let glob_pat = arg_str(args, "glob")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let exts = parse_ext_or_type_list(args);

        let context_lines = arg_u64(args, "context_lines", 0).min(10) as usize;
        let ndjson_prefilter = if !multiline
            && context_lines == 0
            && mode != "symbol"
            && mode != "fuzzy"
            && matches!(matcher, GrepMatcher::Regex(_))
        {
            compile_ndjson_prefilter(pattern, mode == "literal", false, false, case_insensitive)
        } else {
            None
        };
        let files_only = arg_bool(args, "files_only", false);
        let count_only = !files_only && arg_bool(args, "count_only", false);
        let respect_gitignore = arg_bool(args, "respect_gitignore", true);
        let requested_adapters = arg_bool(args, "adapters", policy.adapters_enabled);
        let use_adapters = policy.adapters_enabled && requested_adapters;
        let max_matches = arg_u64(args, "max_matches", 50).clamp(1, 500) as usize;
        let max_per_file = arg_u64(args, "max_per_file", 10).clamp(1, 100) as usize;
        let max_tokens = arg_opt_usize(args, "max_tokens");
        let rank = arg_bool(args, "rank", max_tokens.is_some());

        if let Some(raw_store) = explicit_tv {
            if targets.len() > 1 {
                return Err(String::from(
                    "rgx_grep: tv_store cannot be combined with multi-target 'paths'",
                ));
            }
            if multiline {
                return Err(String::from(
                    "rgx_grep: tv_store cannot be combined with multiline; omit tv_store for multiline search",
                ));
            }
            if mode == "fuzzy" {
                return Err(String::from(
                    "rgx_grep: tv_store does not support mode='fuzzy'; omit tv_store for fuzzy matching",
                ));
            }
            if matches!(matcher, GrepMatcher::Lookaround(_)) {
                return Err(String::from(
                    "rgx_grep: tv_store cannot be combined with lookaround patterns; omit tv_store",
                ));
            }
            if json_proj.is_some() {
                return Err(String::from(
                    "rgx_grep: tv_store cannot be combined with json_paths; omit tv_store for JSON/NDJSON projection",
                ));
            }
            if filter_expr.is_some() {
                return Err(String::from(
                    "rgx_grep: tv_store cannot be combined with filter DSL; omit tv_store for adapter-fact filtering",
                ));
            }
            let store_dir = policy.resolve_confined_path(Some(raw_store))?;
            return self.run_tv_search_for_mcp(
                &policy,
                "rgx_grep",
                &store_dir,
                Some(&targets[0]),
                pattern,
                mode,
                case_mode,
                read_mode_str,
                glob_pat,
                &exts,
                context_lines,
                files_only,
                count_only,
                false,
                false,
                None,
                max_matches,
                max_per_file,
                max_tokens,
                verify_crc,
                false,
            );
        }

        if targets.len() == 1
            && let Some(store_dir) = self.default_tv_store.as_ref()
            && store_dir.is_dir()
            && targets[0].is_dir()
            && filter_expr.is_none()
            && json_proj.is_none()
            && excludes.is_empty()
            && mode != "fuzzy"
            && !matches!(matcher, GrepMatcher::Lookaround(_))
            && !rank
            && !multiline
        {
            return self.run_tv_search_for_mcp(
                &policy,
                "rgx_grep",
                store_dir,
                Some(&targets[0]),
                pattern,
                mode,
                case_mode,
                read_mode_str,
                glob_pat,
                &exts,
                context_lines,
                files_only,
                count_only,
                false,
                false,
                None,
                max_matches,
                max_per_file,
                max_tokens,
                verify_crc,
                false,
            );
        }

        let began = Instant::now();
        let timeout = Duration::from_millis(policy.timeout_ms);
        let walk_res = self.resolve_multi_candidates_watched(
            &policy,
            &targets,
            respect_gitignore,
            &excludes,
            glob_pat,
            &exts,
            &began,
            timeout,
            req_cancel,
        )?;
        let candidates = walk_res.files;
        let mut timed_out = walk_res.timed_out;
        let mut partial = walk_res.partial || timed_out;
        let last_dir = walk_res.last_dir;
        let slow_fs = walk_res.slow_fs;
        let warnings = walk_res.warnings;

        let mut total_matches = 0usize;
        let mut files_matched = 0usize;
        let mut files_scanned = 0usize;
        let mut redacted_count = 0usize;

        struct RankedCandidate {
            score: f64,
            path: String,
            via: &'static str,
            adapter_claimed: bool,
            line_no: usize,
            end_line: usize,
            section: Option<String>,
            text: String,
            before: Vec<String>,
            after: Vec<String>,
            tokens: usize,
        }

        if rank && !files_only && !count_only {
            let mut pool: Vec<RankedCandidate> = Vec::new();
            let mut pool_truncated = false;
            const MAX_RANK_POOL: usize = 2000;

            for file_path in candidates {
                if req_cancel.is_cancelled() {
                    return Err(String::from("cancelled"));
                }
                if pool.len() >= MAX_RANK_POOL {
                    pool_truncated = true;
                    break;
                }
                if began.elapsed() >= timeout {
                    timed_out = true;
                    partial = true;
                    break;
                }
                let scanned_one = self.stream_search_file(
                    &policy,
                    &file_path,
                    use_adapters,
                    filter_expr.as_ref(),
                    &mut |doc_path, doc_bytes, doc_via, adapter_claimed| {
                        if req_cancel.is_cancelled() {
                            return false;
                        }
                        if pool.len() >= MAX_RANK_POOL {
                            pool_truncated = true;
                            return false;
                        }
                        let hits = if let Some(ref proj) = json_proj
                            && is_json_or_ndjson_path(Path::new(doc_path))
                        {
                            match_lines_projected(
                                &matcher,
                                doc_bytes,
                                is_ndjson_path(Path::new(doc_path)),
                                proj,
                                ndjson_prefilter.as_ref(),
                                LineCap::listing(max_per_file),
                            )
                        } else if !multiline
                            && context_lines == 0
                            && is_ndjson_path(Path::new(doc_path))
                            && let Some(pf) = ndjson_prefilter.as_ref()
                        {
                            match_lines_ndjson_prefilter(
                                &matcher,
                                doc_bytes,
                                pf,
                                LineCap::listing(max_per_file),
                            )
                        } else {
                            match_lines_with_context(
                                &matcher,
                                doc_bytes,
                                LineCap::listing(max_per_file),
                                context_lines,
                                multiline,
                            )
                        };
                        if hits.total == 0 {
                            return true;
                        }
                        pool_truncated |= hits.cut();
                        let hits = hits.lines;
                        let unit_hits = hits.len();
                        let sections = find_sections(doc_via, doc_bytes);
                        for h in hits {
                            if pool.len() >= MAX_RANK_POOL {
                                pool_truncated = true;
                                return false;
                            }
                            let sec = section_for_offset(&sections, h.byte_offset)
                                .map(|s| s.label.clone());
                            let mut snippet_bytes = h.text.len();
                            for b in &h.before {
                                snippet_bytes += b.len() + 1;
                            }
                            for a in &h.after {
                                snippet_bytes += a.len() + 1;
                            }
                            let tokens = estimate_tokens(h.text.as_bytes()).saturating_add(8);
                            let score = score_chunk(unit_hits, snippet_bytes, sec.is_some());
                            pool.push(RankedCandidate {
                                score,
                                path: doc_path.to_string(),
                                via: doc_via,
                                adapter_claimed,
                                line_no: h.line_no,
                                end_line: h.end_line,
                                section: sec,
                                text: h.text,
                                before: h.before,
                                after: h.after,
                                tokens,
                            });
                        }
                        pool.len() < MAX_RANK_POOL
                    },
                );
                if scanned_one {
                    files_scanned += 1;
                }
            }

            let candidates_total = pool.len();
            pool.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| a.path.cmp(&b.path))
                    .then_with(|| a.line_no.cmp(&b.line_no))
            });

            let token_budget = max_tokens.unwrap_or(usize::MAX);
            let mut used_tokens = 0usize;
            let mut budget_truncated = pool_truncated || timed_out || partial;
            struct EmitGroup {
                path: String,
                via: &'static str,
                adapter_claimed: bool,
                entries: Vec<String>,
            }
            let mut emit_groups: Vec<EmitGroup> = Vec::new();
            let mut group_idx_by_path: HashMap<String, usize> = HashMap::new();

            for cand in pool {
                if total_matches >= max_matches {
                    budget_truncated = true;
                    break;
                }
                if max_tokens.is_some()
                    && total_matches > 0
                    && used_tokens.saturating_add(cand.tokens) > token_budget
                {
                    budget_truncated = true;
                    break;
                }
                used_tokens = used_tokens.saturating_add(cand.tokens);
                total_matches += 1;

                let (safe_line, r1) = policy.redact_text(&cand.text);
                redacted_count += r1;
                let sec_json = match cand.section.as_deref() {
                    Some(sec) => {
                        let (safe_sec, rs) = policy.redact_text(sec);
                        redacted_count += rs;
                        format!(",\"section\":\"{}\"", escape_json_string(&safe_sec))
                    }
                    None => String::new(),
                };
                let hit_json = if context_lines > 0 {
                    let (before_json, r2) = Self::redact_string_slice(&policy, &cand.before);
                    let (after_json, r3) = Self::redact_string_slice(&policy, &cand.after);
                    redacted_count += r2 + r3;
                    format_mcp_hit_json(
                        cand.line_no,
                        cand.end_line,
                        Some(cand.score),
                        &sec_json,
                        &safe_line,
                        Some((&before_json, &after_json)),
                    )
                } else {
                    format_mcp_hit_json(
                        cand.line_no,
                        cand.end_line,
                        Some(cand.score),
                        &sec_json,
                        &safe_line,
                        None,
                    )
                };
                let gi = if let Some(&idx) = group_idx_by_path.get(&cand.path) {
                    idx
                } else {
                    let idx = emit_groups.len();
                    group_idx_by_path.insert(cand.path.clone(), idx);
                    emit_groups.push(EmitGroup {
                        path: cand.path,
                        via: cand.via,
                        adapter_claimed: cand.adapter_claimed,
                        entries: Vec::new(),
                    });
                    idx
                };
                emit_groups[gi].entries.push(hit_json);
            }

            files_matched = emit_groups.len();
            let mut file_entries_json =
                String::with_capacity(emit_groups.len().saturating_mul(192) + 2);
            file_entries_json.push('[');
            for (fi, g) in emit_groups.into_iter().enumerate() {
                if fi > 0 {
                    file_entries_json.push(',');
                }
                file_entries_json.push_str("{\"path\":");
                push_quoted_json(&mut file_entries_json, &g.path);
                let _ = write!(
                    file_entries_json,
                    ",\"adapter\":{},\"via\":",
                    g.adapter_claimed
                );
                push_quoted_json(&mut file_entries_json, g.via);
                file_entries_json.push_str(",\"matches\":[");
                for (ei, entry) in g.entries.iter().enumerate() {
                    if ei > 0 {
                        file_entries_json.push(',');
                    }
                    file_entries_json.push_str(entry);
                }
                file_entries_json.push_str("]}");
            }
            file_entries_json.push(']');

            let ml_json = if multiline { ",\"multiline\":true" } else { "" };
            let extra_json = format_walk_diagnostics_json(
                partial,
                last_dir.as_deref(),
                slow_fs.as_deref(),
                &warnings,
            );
            let mut out = String::with_capacity(
                file_entries_json.len() + pattern.len() + mode.len() + extra_json.len() + 256,
            );
            out.push_str("{\"tool\":\"rgx_grep\",\"pattern\":");
            push_quoted_json(&mut out, pattern);
            out.push_str(",\"mode\":");
            push_quoted_json(&mut out, mode);
            let _ = write!(
                out,
                "{ml_json},\"ranked\":true,\"candidatesTotal\":{candidates_total},\"estimatedTokens\":{used_tokens},\"filesMatched\":{files_matched},\"totalMatches\":{total_matches},\"filesScanned\":{files_scanned},\"truncated\":{budget_truncated},\"timedOut\":{timed_out}{extra_json},\"redactedCount\":{redacted_count},\"files\":{file_entries_json}}}"
            );
            return Ok((out, redacted_count));
        }

        let mut file_entries_json = String::from("[");
        let mut first_file = true;
        let mut cut = false;
        let line_budget = if count_only { usize::MAX } else { max_matches };

        if !timed_out || !candidates.is_empty() {
            let max_file_bytes = policy.max_file_bytes;
            // On slow/remote filesystems (e.g. WSL2 9p), avoid parallel file
            // prefetch fan-out so we do not saturate the 9p RPC queue.
            let batch_size = if slow_fs.is_some() {
                1
            } else if candidates.len() >= 16 {
                32
            } else {
                1
            };
            for chunk in candidates.chunks(batch_size) {
                if req_cancel.is_cancelled() {
                    return Err(String::from("cancelled"));
                }
                if total_matches >= line_budget {
                    break;
                }
                if began.elapsed() >= timeout {
                    timed_out = true;
                    partial = true;
                    break;
                }
                let prefetched: Vec<Option<LoadedFile>> = if batch_size > 1 {
                    let workers = chunk.len().min(8);
                    let slots: Vec<std::sync::Mutex<Option<LoadedFile>>> = (0..chunk.len())
                        .map(|_| std::sync::Mutex::new(None))
                        .collect();
                    let next_idx = std::sync::atomic::AtomicUsize::new(0);
                    let cached_flags: Vec<bool> = chunk
                        .iter()
                        .map(|p| {
                            self.has_extract_cache_entry(p, use_adapters, filter_expr.as_ref())
                        })
                        .collect();
                    std::thread::scope(|s| {
                        for _ in 0..workers {
                            s.spawn(|| {
                                loop {
                                    if req_cancel.is_cancelled() || began.elapsed() >= timeout {
                                        break;
                                    }
                                    let idx =
                                        next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    if idx >= chunk.len() {
                                        break;
                                    }
                                    if cached_flags[idx] {
                                        continue;
                                    }
                                    if let Some(loaded) =
                                        read_confined_file_with_meta(&chunk[idx], max_file_bytes)
                                    {
                                        *slots[idx].lock().unwrap() = Some(loaded);
                                    }
                                }
                            });
                        }
                    });
                    slots.into_iter().map(|m| m.into_inner().unwrap()).collect()
                } else {
                    (0..chunk.len()).map(|_| None).collect()
                };

                for (file_path, pre_bytes) in chunk.iter().zip(prefetched) {
                    if req_cancel.is_cancelled() {
                        return Err(String::from("cancelled"));
                    }
                    if total_matches >= line_budget {
                        break;
                    }
                    if began.elapsed() >= timeout {
                        timed_out = true;
                        partial = true;
                        break;
                    }
                    let on_hit =
                        &mut |doc_path: &str,
                              doc_bytes: &[u8],
                              doc_via: &'static str,
                              adapter_claimed: bool| {
                            if req_cancel.is_cancelled() || total_matches >= line_budget {
                                return false;
                            }
                            let is_ndjson = is_ndjson_path(Path::new(doc_path));
                            if json_proj.is_none()
                                && !multiline
                                && context_lines == 0
                                && is_ndjson
                                && let Some(pf) = ndjson_prefilter.as_ref()
                            {
                                if files_only && let Some(matched) = pf.try_matches_exact(doc_bytes)
                                {
                                    if matched {
                                        files_matched += 1;
                                        total_matches += 1;
                                        if !first_file {
                                            file_entries_json.push(',');
                                        }
                                        first_file = false;
                                        file_entries_json.push_str(&format!(
                                            "{{\"path\":\"{}\",\"matches\":1}}",
                                            escape_json_string(doc_path),
                                        ));
                                    }
                                    return total_matches < line_budget;
                                }
                                if count_only && let Some(cnt) = pf.try_count_exact(doc_bytes) {
                                    if cnt > 0 {
                                        files_matched += 1;
                                        total_matches += cnt;
                                        if files_matched > max_matches {
                                            cut = true;
                                            return true;
                                        }
                                        if !first_file {
                                            file_entries_json.push(',');
                                        }
                                        first_file = false;
                                        file_entries_json.push_str(&format!(
                                            "{{\"path\":\"{}\",\"count\":{cnt}}}",
                                            escape_json_string(doc_path),
                                        ));
                                    }
                                    return total_matches < line_budget;
                                }
                            }

                            let file_cap = if count_only {
                                LineCap::count()
                            } else {
                                LineCap::listing(max_per_file.min(max_matches - total_matches))
                            };
                            let hits = if let Some(ref proj) = json_proj
                                && is_json_or_ndjson_path(Path::new(doc_path))
                            {
                                match_lines_projected(
                                    &matcher,
                                    doc_bytes,
                                    is_ndjson,
                                    proj,
                                    ndjson_prefilter.as_ref(),
                                    file_cap,
                                )
                            } else if !multiline
                                && context_lines == 0
                                && is_ndjson
                                && let Some(pf) = ndjson_prefilter.as_ref()
                            {
                                match_lines_ndjson_prefilter(&matcher, doc_bytes, pf, file_cap)
                            } else {
                                match_lines_with_context(
                                    &matcher,
                                    doc_bytes,
                                    file_cap,
                                    context_lines,
                                    multiline,
                                )
                            };
                            if hits.total == 0 {
                                return true;
                            }
                            files_matched += 1;
                            if count_only {
                                total_matches += hits.total;
                                if files_matched > max_matches {
                                    cut = true;
                                    return true;
                                }
                            } else {
                                total_matches += hits.lines.len();
                                cut |= hits.cut();
                            }

                            if !first_file {
                                file_entries_json.push(',');
                            }
                            first_file = false;

                            if files_only {
                                file_entries_json.push_str("{\"path\":");
                                push_quoted_json(&mut file_entries_json, doc_path);
                                let _ = write!(
                                    file_entries_json,
                                    ",\"matches\":{}}}",
                                    hits.lines.len()
                                );
                            } else if count_only {
                                file_entries_json.push_str("{\"path\":");
                                push_quoted_json(&mut file_entries_json, doc_path);
                                let _ = write!(file_entries_json, ",\"count\":{}}}", hits.total);
                            } else {
                                let sections = find_sections(doc_via, doc_bytes);
                                let mut lines_json =
                                    String::with_capacity(hits.lines.len().saturating_mul(96) + 2);
                                lines_json.push('[');
                                for (idx, h) in hits.lines.iter().enumerate() {
                                    if idx > 0 {
                                        lines_json.push(',');
                                    }
                                    let (safe_line, r1) = policy.redact_text(&h.text);
                                    redacted_count += r1;
                                    let mut sec_json = String::new();
                                    if let Some(sec) = section_for_offset(&sections, h.byte_offset)
                                    {
                                        let (safe_sec, rs) = policy.redact_text(&sec.label);
                                        redacted_count += rs;
                                        sec_json.push_str(",\"section\":");
                                        push_quoted_json(&mut sec_json, &safe_sec);
                                    }
                                    if context_lines > 0 {
                                        let (before_json, r2) =
                                            Self::redact_string_slice(&policy, &h.before);
                                        let (after_json, r3) =
                                            Self::redact_string_slice(&policy, &h.after);
                                        redacted_count += r2 + r3;
                                        lines_json.push_str(&format_mcp_hit_json(
                                            h.line_no,
                                            h.end_line,
                                            None,
                                            &sec_json,
                                            &safe_line,
                                            Some((&before_json, &after_json)),
                                        ));
                                    } else {
                                        lines_json.push_str(&format_mcp_hit_json(
                                            h.line_no, h.end_line, None, &sec_json, &safe_line,
                                            None,
                                        ));
                                    }
                                }
                                lines_json.push(']');
                                file_entries_json.push_str("{\"path\":");
                                push_quoted_json(&mut file_entries_json, doc_path);
                                let _ = write!(
                                    file_entries_json,
                                    ",\"adapter\":{adapter_claimed},\"matches\":{lines_json}}}"
                                );
                            }
                            total_matches < line_budget
                        };
                    let scanned_one = match pre_bytes {
                        Some(raw) => self.stream_search_raw_bytes(
                            &policy,
                            file_path,
                            raw,
                            use_adapters,
                            filter_expr.as_ref(),
                            on_hit,
                        ),
                        None => self.stream_search_file(
                            &policy,
                            file_path,
                            use_adapters,
                            filter_expr.as_ref(),
                            on_hit,
                        ),
                    };
                    if scanned_one {
                        files_scanned += 1;
                    }
                }
            }
        }
        file_entries_json.push(']');

        let truncated = cut || total_matches >= line_budget || timed_out || partial;
        let ml_json = if multiline { ",\"multiline\":true" } else { "" };
        let extra_json = format_walk_diagnostics_json(
            partial,
            last_dir.as_deref(),
            slow_fs.as_deref(),
            &warnings,
        );
        let mut out = String::with_capacity(
            file_entries_json.len() + pattern.len() + mode.len() + extra_json.len() + 256,
        );
        out.push_str("{\"tool\":\"rgx_grep\",\"pattern\":");
        push_quoted_json(&mut out, pattern);
        out.push_str(",\"mode\":");
        push_quoted_json(&mut out, mode);
        let _ = write!(
            out,
            "{ml_json},\"filesMatched\":{files_matched},\"totalMatches\":{total_matches},\"filesScanned\":{files_scanned},\"truncated\":{truncated},\"timedOut\":{timed_out}{extra_json},\"redactedCount\":{redacted_count},\"files\":{file_entries_json}}}"
        );
        Ok((out, redacted_count))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_tv_search_for_mcp(
        &self,
        policy: &SecurityPolicy,
        tool_name: &str,
        store_dir: &Path,
        scope_target: Option<&Path>,
        pattern: &str,
        mode: &str,
        case_mode: &str,
        read_mode_str: &str,
        glob_pat: Option<&str>,
        exts: &[String],
        context_lines: usize,
        files_only: bool,
        count_only: bool,
        search_binary: bool,
        validate: bool,
        max_filesize_raw: Option<&str>,
        max_matches: usize,
        max_per_file: usize,
        max_tokens: Option<usize>,
        verify_crc: bool,
        include_stats: bool,
    ) -> Result<(String, usize), String> {
        if pattern.is_empty() {
            return Err(format!("{tool_name} requires a non-empty 'pattern'"));
        }
        if pattern.len() > MAX_PATTERN_BYTES {
            return Err(format!(
                "pattern exceeds max allowed length ({MAX_PATTERN_BYTES} bytes)"
            ));
        }

        let grep_mode = match mode {
            "literal" => GrepMode::Literal,
            "regex" => GrepMode::Regex,
            "symbol" => GrepMode::Symbol,
            other => {
                return Err(format!(
                    "unknown mode '{other}'; expected regex|literal|symbol"
                ));
            }
        };
        let case_insensitive = match case_mode {
            "sensitive" => false,
            "insensitive" => true,
            _ => !pattern.chars().any(char::is_uppercase) && mode != "symbol",
        };
        let effective_pat =
            crate::tv_cmd::effective_tv_pattern(pattern, grep_mode, case_insensitive);
        let read_mode = match read_mode_str.trim().to_ascii_lowercase().as_str() {
            "" | "mmap" | "pooled" => TvReadMode::Mmap,
            "buffered" | "parallel-buffered" | "no-mmap" => TvReadMode::ParallelBuffered,
            "serial" | "serial-buffered" => TvReadMode::Buffered,
            other => {
                return Err(format!(
                    "unknown read_mode '{other}'; expected mmap|pooled|buffered|serial"
                ));
            }
        };
        let max_file_size = max_filesize_raw
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(crate::tv_cmd::parse_size_bytes)
            .transpose()?;

        let cfg = TvSearchConfig {
            line_numbers: true,
            read_mode,
            before_context: context_lines.min(10),
            after_context: context_lines.min(10),
            engine: TvEngineMode::Auto,
            validate_freshness: validate,
            search_binary,
            max_file_size,
            verify_crc,
            ..TvSearchConfig::default()
        };

        let pooled_store = if read_mode == TvReadMode::Mmap {
            Some(self.get_or_open_tv_store(store_dir, search_binary)?)
        } else {
            None
        };

        let root_path_str = if let Some(ref store) = pooled_store {
            let snap = store
                .snapshot()
                .map_err(|e| format!("failed to snapshot TV MappedStore: {e}"))?;
            snap.manifest.root_path.clone()
        } else {
            let raw = load_raw_manifest(store_dir)
                .map_err(|e| format!("failed to load TV store manifest: {e}"))?;
            raw.with_verify_crc(verify_crc)
                .head()
                .map_err(|e| format!("failed to read TV store manifest header: {e}"))?
                .root_path
        };

        if root_path_str.is_empty() {
            return Err(String::from(
                "security: TV store manifest has empty root_path",
            ));
        }
        let canon_manifest_root = std::fs::canonicalize(&root_path_str).map_err(|_| {
            String::from("security: TV store root escapes confined workspace or does not exist")
        })?;
        if !policy.is_canonical_under_roots(&canon_manifest_root) {
            return Err(String::from(
                "security: TV store root escapes confined workspace",
            ));
        }

        let (matches, stats) = if let Some(ref store) = pooled_store {
            search_store_pooled(store, &effective_pat, &cfg)
        } else {
            search_store(store_dir, &effective_pat, &cfg)
        }
        .map_err(|e| format!("tv search failed: {e}"))?;

        let count_only = !files_only && count_only;
        struct TvGroup {
            path_disp: String,
            lines: Vec<(u64, String)>,
            count: usize,
        }
        let mut grouped: Vec<TvGroup> = Vec::new();
        let mut by_path: HashMap<String, usize> = HashMap::new();
        let mut overflow_paths: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut files_matched = 0usize;
        let mut canon_dirs: HashMap<PathBuf, bool> = HashMap::new();
        let mut file_safe_cache: HashMap<PathBuf, bool> = HashMap::new();
        let mut total_matches = 0usize;
        let mut used_tokens = 0usize;
        let mut truncated = false;
        let token_budget = max_tokens.unwrap_or(usize::MAX);
        let check_dir_confined = |dir: &Path, cache: &mut HashMap<PathBuf, bool>| -> bool {
            if let Some(&ok) = cache.get(dir) {
                return ok;
            }
            let ok = policy.is_confined_and_safe(dir);
            cache.insert(dir.to_path_buf(), ok);
            ok
        };
        let check_file_safe_and_confined = |path: &Path,
                                            dir_cache: &mut HashMap<PathBuf, bool>,
                                            file_cache: &mut HashMap<PathBuf, bool>|
         -> bool {
            if let Some(&ok) = file_cache.get(path) {
                return ok;
            }
            let ok = if policy.is_sensitive_path(path) {
                false
            } else {
                match std::fs::symlink_metadata(path) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            policy.is_confined_and_safe(path)
                        } else if let Some(parent) = path.parent() {
                            check_dir_confined(parent, dir_cache)
                        } else {
                            policy.is_confined_and_safe(path)
                        }
                    }
                    Err(_) => {
                        let mut anc = path.parent();
                        let mut found = None;
                        while let Some(p) = anc {
                            if std::fs::symlink_metadata(p).is_ok() {
                                found = Some(check_dir_confined(p, dir_cache));
                                break;
                            }
                            anc = p.parent();
                        }
                        found.unwrap_or(false)
                    }
                }
            };
            file_cache.insert(path.to_path_buf(), ok);
            ok
        };

        for m in matches {
            if m.path.contains('\0') {
                continue;
            }
            let owner_rel = m
                .path
                .split_once('!')
                .or_else(|| m.path.split_once('#'))
                .map_or(m.path.as_str(), |(owner, _)| owner);
            let rel_path = Path::new(&m.path);
            if rel_path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            }) {
                continue;
            }
            if !exts.is_empty() {
                let match_ext = |p: &Path| {
                    p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| exts.iter().any(|wanted| wanted.eq_ignore_ascii_case(e)))
                };
                if !match_ext(rel_path) && !match_ext(Path::new(owner_rel)) {
                    continue;
                }
            }
            let rel_clean = m.path.replace('\\', "/");
            if let Some(pat) = glob_pat
                && !glob_matches(pat, &rel_clean)
                && !rel_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| glob_matches(pat, n))
            {
                continue;
            }
            let abs_path = canon_manifest_root.join(rel_path);
            let owner_abs = canon_manifest_root.join(owner_rel);
            if owner_abs != abs_path {
                if policy.is_sensitive_path(&abs_path)
                    || !check_file_safe_and_confined(
                        &owner_abs,
                        &mut canon_dirs,
                        &mut file_safe_cache,
                    )
                {
                    continue;
                }
            } else if !check_file_safe_and_confined(
                &abs_path,
                &mut canon_dirs,
                &mut file_safe_cache,
            ) {
                continue;
            }
            if let Some(scope) = scope_target {
                let target_check = if abs_path.exists() {
                    &abs_path
                } else {
                    &owner_abs
                };
                let in_scope = if cfg!(windows) {
                    let a = target_check.to_string_lossy().to_ascii_lowercase();
                    let s = scope.to_string_lossy().to_ascii_lowercase();
                    a == s || target_check.starts_with(scope)
                } else {
                    target_check == scope || target_check.starts_with(scope)
                };
                if !in_scope {
                    continue;
                }
            }
            if count_only {
                let path_disp = display_path(&abs_path);
                total_matches += 1;
                if let Some(&idx) = by_path.get(&path_disp) {
                    grouped[idx].count += 1;
                } else if grouped.len() < max_matches {
                    let next = grouped.len();
                    by_path.insert(path_disp.clone(), next);
                    grouped.push(TvGroup {
                        path_disp,
                        lines: Vec::new(),
                        count: 1,
                    });
                    files_matched += 1;
                } else {
                    truncated = true;
                    if overflow_paths.insert(path_disp) {
                        files_matched += 1;
                    }
                }
                continue;
            }
            if total_matches >= max_matches {
                truncated = true;
                break;
            }

            let line_no = m.line_number.unwrap_or(0);
            let text = String::from_utf8_lossy(&m.line)
                .trim_end_matches(&['\r', '\n'][..])
                .to_string();
            let lt = estimate_tokens(text.as_bytes()).saturating_add(4);
            if max_tokens.is_some()
                && total_matches > 0
                && used_tokens.saturating_add(lt) > token_budget
            {
                truncated = true;
                break;
            }

            let path_disp = display_path(&abs_path);
            let idx = if let Some(&existing) = by_path.get(&path_disp) {
                existing
            } else {
                let next = grouped.len();
                by_path.insert(path_disp.clone(), next);
                grouped.push(TvGroup {
                    path_disp,
                    lines: Vec::new(),
                    count: 0,
                });
                next
            };
            if grouped[idx].lines.len() >= max_per_file {
                truncated = true;
                continue;
            }
            used_tokens = used_tokens.saturating_add(lt);
            grouped[idx].lines.push((line_no, text));
            grouped[idx].count += 1;
            total_matches += 1;
        }

        if !count_only {
            files_matched = grouped.len();
        }
        let mut redacted_count = 0usize;
        let mut file_entries_json = String::from("[");
        for (file_idx, g) in grouped.into_iter().enumerate() {
            if file_idx > 0 {
                file_entries_json.push(',');
            }
            if files_only {
                file_entries_json.push_str(&format!(
                    "{{\"path\":\"{}\",\"matches\":{}}}",
                    escape_json_string(&g.path_disp),
                    g.lines.len()
                ));
            } else if count_only {
                file_entries_json.push_str(&format!(
                    "{{\"path\":\"{}\",\"count\":{}}}",
                    escape_json_string(&g.path_disp),
                    g.count
                ));
            } else {
                let mut lines_json = String::from("[");
                for (lidx, (ln, text)) in g.lines.iter().enumerate() {
                    if lidx > 0 {
                        lines_json.push(',');
                    }
                    let (safe_line, r) = policy.redact_text(text);
                    redacted_count += r;
                    lines_json.push_str(&format!(
                        "{{\"line\":{},\"text\":\"{}\"}}",
                        ln,
                        escape_json_string(&safe_line)
                    ));
                }
                lines_json.push(']');
                file_entries_json.push_str(&format!(
                    "{{\"path\":\"{}\",\"adapter\":false,\"matches\":{}}}",
                    escape_json_string(&g.path_disp),
                    lines_json
                ));
            }
        }
        file_entries_json.push(']');

        let stale_json = match stats.stale_files {
            Some((checked, stale)) => {
                let sample_json = if validate && stale > 0 {
                    load_manifest(store_dir)
                        .ok()
                        .map(|m| {
                            let (_, idxs) = stale_list_in(&m);
                            let mut arr = String::from(",\"stalePaths\":[");
                            for (i, idx) in idxs.into_iter().take(50).enumerate() {
                                if i > 0 {
                                    arr.push(',');
                                }
                                let p = m.files.get(idx).map(|f| f.rel_path.as_str()).unwrap_or("");
                                push_quoted_json(&mut arr, p);
                            }
                            arr.push(']');
                            arr
                        })
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                format!(",\"staleFiles\":{{\"checked\":{checked},\"stale\":{stale}{sample_json}}}")
            }
            None => String::new(),
        };
        let stats_json = if include_stats {
            let pool_json = if let Some(ref store) = pooled_store {
                let ps = store.stats();
                format!(
                    ",\"pool\":{{\"generation\":{},\"warm\":{},\"mappedPacks\":{},\"totalPacks\":{},\"mappedBytes\":{},\"manifestHits\":{},\"manifestMisses\":{}}}",
                    ps.generation,
                    ps.warm,
                    ps.mapped_packs,
                    ps.total_packs,
                    ps.mapped_bytes,
                    ps.counters.manifest_hits,
                    ps.counters.manifest_misses
                )
            } else {
                String::new()
            };
            format!(
                ",\"stats\":{{\"pooled\":{},\"workers\":{},\"engine\":\"{}\",\"elapsedMs\":{:.2},\"stages\":{{\"manifestMs\":{:.2},\"filterMs\":{:.2},\"mapMs\":{:.2},\"workMs\":{:.2},\"teardownMs\":{:.2}}}{}}}",
                stats.pooled,
                stats.workers,
                escape_json_string(stats.engine),
                stats.stages.in_process_ms,
                stats.stages.manifest_ms,
                stats.stages.filter_ms,
                stats.stages.map_ms,
                stats.stages.work_ms,
                stats.stages.teardown_ms,
                pool_json,
            )
        } else {
            String::new()
        };
        let tokens_json = if max_tokens.is_some() {
            format!(",\"estimatedTokens\":{used_tokens}")
        } else {
            String::new()
        };
        let out = format!(
            "{{\"tool\":\"{}\",\"backend\":\"tv\",\"store\":\"{}\",\"pattern\":\"{}\",\"mode\":\"{}\",\"readMode\":\"{}\",\"filesMatched\":{},\"totalMatches\":{},\"filesScanned\":{},\"filesPruned\":{},\"truncated\":{},\"timedOut\":false,\"redactedCount\":{}{}{}{},\"files\":{}}}",
            escape_json_string(tool_name),
            escape_json_string(&display_path(store_dir)),
            escape_json_string(pattern),
            escape_json_string(mode),
            escape_json_string(match cfg.read_mode {
                TvReadMode::ParallelBuffered => "buffered",
                TvReadMode::Mmap => "mmap",
                TvReadMode::Buffered => "serial",
            }),
            files_matched,
            total_matches,
            stats.total_files_searched,
            stats.total_files_pruned,
            truncated,
            redacted_count,
            tokens_json,
            stale_json,
            stats_json,
            file_entries_json,
        );
        Ok((out, redacted_count))
    }

    fn tool_rgx_multi_search(
        &self,
        args: Option<TapeValue<'_, '_>>,
        req_cancel: &RequestCancel,
    ) -> DispatchOutcome {
        match self.tool_rgx_multi_search_inner(args, req_cancel) {
            Ok((text, r)) => {
                if req_cancel.is_cancelled() {
                    DispatchOutcome::Cancelled
                } else {
                    DispatchOutcome::Ok(text, r)
                }
            }
            Err(e) if req_cancel.is_cancelled() => {
                let _ = e;
                DispatchOutcome::Cancelled
            }
            Err(e) => DispatchOutcome::Err(e),
        }
    }

    fn tool_rgx_multi_search_inner(
        &self,
        args: Option<TapeValue<'_, '_>>,
        req_cancel: &RequestCancel,
    ) -> Result<(String, usize), String> {
        let policy = self.policy_snapshot();
        reject_unknown_args("rgx_multi_search", args, RGX_MULTI_ALLOWED_ARGS)?;
        let patterns = arg_str_array(args, "patterns")?;
        if patterns.is_empty() {
            return Err(String::from(
                "rgx_multi_search requires a non-empty 'patterns' string array",
            ));
        }
        if patterns.len() > 32 {
            return Err(String::from(
                "rgx_multi_search accepts at most 32 patterns per call",
            ));
        }
        for &p in &patterns {
            if p.is_empty() {
                return Err(String::from(
                    "rgx_multi_search patterns must all be non-empty strings",
                ));
            }
            if p.len() > MAX_PATTERN_BYTES {
                return Err(format!(
                    "pattern exceeds max allowed length ({MAX_PATTERN_BYTES} bytes)"
                ));
            }
        }

        let targets = self.resolve_search_targets(&policy, args)?;
        let excludes = parse_exclude_args(args)?;
        let mode = arg_str(args, "mode").unwrap_or("regex");
        let case_mode = resolve_case_mode(args);
        let multiline_dotall = arg_bool(args, "multiline_dotall", false);
        let multiline = arg_bool(args, "multiline", false) || multiline_dotall;
        let context_lines = arg_u64(args, "context_lines", 0).min(10) as usize;
        let max_edits = arg_u64(args, "max_edits", 1).clamp(1, 3) as u32;
        let mut compiled: Vec<GrepMatcher> = Vec::with_capacity(patterns.len());
        let mut rule_bank_sources: Vec<(String, bool)> = Vec::new();
        let mut any_non_rulebank = mode == "fuzzy";
        for &p in &patterns {
            let ci = match case_mode {
                "sensitive" => false,
                "insensitive" => true,
                _ => !p.chars().any(char::is_uppercase) && mode != "symbol",
            };
            if mode == "fuzzy" {
                let pat_bytes = if ci {
                    p.to_ascii_lowercase().into_bytes()
                } else {
                    p.as_bytes().to_vec()
                };
                compiled.push(GrepMatcher::Fuzzy {
                    matcher: Box::new(FuzzyMatcher::new(&pat_bytes, max_edits)),
                    case_insensitive: ci,
                });
                continue;
            }
            match self.compile_cached_pattern(p, mode, case_mode, multiline_dotall) {
                Ok(re) => {
                    compiled.push(GrepMatcher::Regex(re));
                    if !multiline && context_lines == 0 {
                        rule_bank_sources.push(expand_mcp_pattern(p, mode, case_mode)?);
                    }
                }
                Err(err)
                    if mode == "regex"
                        && (err.contains("lookahead") || err.contains("lookbehind")) =>
                {
                    let branches = compile_lookaround_pattern(p, ci, multiline_dotall)?;
                    compiled.push(GrepMatcher::Lookaround(Arc::new(branches)));
                    any_non_rulebank = true;
                }
                Err(err) => return Err(err),
            }
        }
        let rule_bank = if !multiline && context_lines == 0 && !any_non_rulebank {
            let specs: Vec<RuleSpec<'_>> = rule_bank_sources
                .iter()
                .map(|(pat, ci)| RuleSpec {
                    pattern: pat.as_str(),
                    case_insensitive: *ci,
                })
                .collect();
            RuleBank::build(&specs).ok()
        } else {
            None
        };

        let filter_expr = arg_str(args, "filter")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Filter::parse)
            .transpose()?;
        let glob_pat = arg_str(args, "glob")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let exts = parse_ext_or_type_list(args);
        let files_only = arg_bool(args, "files_only", false);
        let count_only = !files_only && arg_bool(args, "count_only", false);
        let respect_gitignore = arg_bool(args, "respect_gitignore", true);
        let requested_adapters = arg_bool(args, "adapters", policy.adapters_enabled);
        let use_adapters = policy.adapters_enabled && requested_adapters;
        let max_matches = arg_u64(args, "max_matches", 50).clamp(1, 500) as usize;
        let max_per_file = arg_u64(args, "max_per_file", 10).clamp(1, 100) as usize;
        let max_tokens = arg_opt_usize(args, "max_tokens");
        let smart_case = case_mode != "sensitive" && case_mode != "insensitive";
        let ignore_case = case_mode == "insensitive";
        let multi_ndjson_pf = if !multiline
            && context_lines == 0
            && mode != "symbol"
            && !any_non_rulebank
            && patterns.len() <= 8
        {
            compile_ndjson_prefilter_patterns(
                &patterns,
                mode == "literal",
                false,
                false,
                ignore_case,
                smart_case,
            )
        } else {
            None
        };

        let began = Instant::now();
        let timeout = Duration::from_millis(policy.timeout_ms);
        let walk_res = self.resolve_multi_candidates_watched(
            &policy,
            &targets,
            respect_gitignore,
            &excludes,
            glob_pat,
            &exts,
            &began,
            timeout,
            req_cancel,
        )?;
        let candidates = walk_res.files;
        let mut timed_out = walk_res.timed_out;
        let mut partial = walk_res.partial || timed_out;
        let last_dir = walk_res.last_dir;
        let slow_fs = walk_res.slow_fs;
        let warnings = walk_res.warnings;

        struct MultiFileHits {
            path: String,
            adapter: bool,
            hits: Vec<(LineHit, Option<String>)>,
            count: usize,
        }
        struct PatAccum {
            total_matches: usize,
            files_matched: usize,
            files: Vec<MultiFileHits>,
        }
        let mut accums: Vec<PatAccum> = (0..patterns.len())
            .map(|_| PatAccum {
                total_matches: 0,
                files_matched: 0,
                files: Vec::new(),
            })
            .collect();

        let mut files_scanned = 0usize;
        let mut cut = false;
        let line_budget = if count_only { usize::MAX } else { max_matches };
        let cap_after = |taken: usize| {
            if count_only {
                LineCap::count()
            } else {
                LineCap::listing(max_per_file.min(max_matches - taken))
            }
        };

        for file_path in candidates {
            if req_cancel.is_cancelled() {
                return Err(String::from("cancelled"));
            }
            if accums.iter().all(|a| a.total_matches >= line_budget) {
                break;
            }
            if began.elapsed() >= timeout {
                timed_out = true;
                partial = true;
                break;
            }
            let scanned_one = self.stream_search_file(
                &policy,
                &file_path,
                use_adapters,
                filter_expr.as_ref(),
                &mut |doc_path, doc_bytes, doc_via, adapter_claimed| {
                    if req_cancel.is_cancelled()
                        || accums.iter().all(|a| a.total_matches >= line_budget)
                    {
                        return false;
                    }
                    let mut sections_cache: Option<Vec<rgx_core::semantic::Section>> = None;
                    let skip_sections = count_only || files_only;
                    if !multiline
                        && context_lines == 0
                        && is_ndjson_path(Path::new(doc_path))
                        && let Some(pf) = multi_ndjson_pf.as_ref()
                    {
                        let mut per_pat_hits: Vec<FileHits> =
                            (0..compiled.len()).map(|_| FileHits::default()).collect();
                        let base_ptr = doc_bytes.as_ptr() as usize;
                        pf.scan_each(doc_bytes, true, |line_no, slice| {
                            let line = slice.strip_suffix(b"\n").unwrap_or(slice);
                            let line = line.strip_suffix(b"\r").unwrap_or(line);
                            let byte_offset = (slice.as_ptr() as usize).saturating_sub(base_ptr);
                            let mut any_open = false;
                            for (pidx, matcher) in compiled.iter().enumerate() {
                                let GrepMatcher::Regex(re) = matcher else {
                                    continue;
                                };
                                if accums[pidx].total_matches >= line_budget {
                                    continue;
                                }
                                let cap = cap_after(accums[pidx].total_matches);
                                if !cap.wants_more(per_pat_hits[pidx].total) {
                                    continue;
                                }
                                any_open = true;
                                if re.search(line, 0).is_some() {
                                    per_pat_hits[pidx].push(cap, || LineHit {
                                        line_no,
                                        end_line: line_no,
                                        byte_offset,
                                        text: slice_utf8_prefix(line, 400).into_owned(),
                                        before: Vec::new(),
                                        after: Vec::new(),
                                    });
                                }
                            }
                            any_open
                        });
                        for (pidx, hits) in per_pat_hits.into_iter().enumerate() {
                            if hits.total == 0 {
                                continue;
                            }
                            let count = if count_only {
                                hits.total
                            } else {
                                hits.lines.len()
                            };
                            cut |= !count_only && hits.cut();
                            accums[pidx].total_matches += count;
                            accums[pidx].files_matched += 1;
                            if count_only && accums[pidx].files.len() >= max_matches {
                                cut = true;
                                continue;
                            }
                            let tagged: Vec<(LineHit, Option<String>)> = if skip_sections {
                                Vec::new()
                            } else {
                                let sections = sections_cache
                                    .get_or_insert_with(|| find_sections(doc_via, doc_bytes));
                                hits.lines
                                    .into_iter()
                                    .map(|h| {
                                        let sec = section_for_offset(sections, h.byte_offset)
                                            .map(|s| s.label.clone());
                                        (h, sec)
                                    })
                                    .collect()
                            };
                            accums[pidx].files.push(MultiFileHits {
                                path: doc_path.to_string(),
                                adapter: adapter_claimed,
                                hits: tagged,
                                count,
                            });
                        }
                        return !accums.iter().all(|a| a.total_matches >= line_budget);
                    }

                    if let Some(ref bank) = rule_bank {
                        let mut raw_hits = bank.search(doc_bytes);
                        if !raw_hits.is_empty() {
                            raw_hits.sort_unstable_by(|a, b| {
                                a.start.cmp(&b.start).then_with(|| a.rule.cmp(&b.rule))
                            });
                            let mut per_pat_hits: Vec<FileHits> =
                                (0..patterns.len()).map(|_| FileHits::default()).collect();
                            let mut last_ls = vec![usize::MAX; patterns.len()];
                            let mut prev_ls = 0usize;
                            let mut prev_line_no = 1usize;
                            for rh in raw_hits {
                                let pidx = rh.rule;
                                if accums[pidx].total_matches >= line_budget {
                                    continue;
                                }
                                let cap = cap_after(accums[pidx].total_matches);
                                if !cap.wants_more(per_pat_hits[pidx].total) {
                                    continue;
                                }
                                let ls = rgx_core::memchr::memrchr(b'\n', &doc_bytes[..rh.start])
                                    .map_or(0, |p| p + 1);
                                if ls == last_ls[pidx] {
                                    continue;
                                }
                                last_ls[pidx] = ls;
                                let line_no = prev_line_no
                                    + rgx_core::memchr::memchr_iter(b'\n', &doc_bytes[prev_ls..ls])
                                        .count();
                                prev_ls = ls;
                                prev_line_no = line_no;
                                let le = rgx_core::memchr::memchr(b'\n', &doc_bytes[rh.start..])
                                    .map_or(doc_bytes.len(), |p| rh.start + p);
                                per_pat_hits[pidx].push(cap, || LineHit {
                                    line_no,
                                    end_line: line_no,
                                    byte_offset: ls,
                                    text: slice_utf8_prefix(&doc_bytes[ls..le], 500)
                                        .trim_end_matches('\r')
                                        .to_string(),
                                    before: Vec::new(),
                                    after: Vec::new(),
                                });
                            }
                            for (pidx, hits) in per_pat_hits.into_iter().enumerate() {
                                if hits.total == 0 {
                                    continue;
                                }
                                let count = if count_only {
                                    hits.total
                                } else {
                                    hits.lines.len()
                                };
                                cut |= !count_only && hits.cut();
                                accums[pidx].total_matches += count;
                                accums[pidx].files_matched += 1;
                                if count_only && accums[pidx].files.len() >= max_matches {
                                    cut = true;
                                    continue;
                                }
                                let tagged: Vec<(LineHit, Option<String>)> = if skip_sections {
                                    Vec::new()
                                } else {
                                    let sections = sections_cache
                                        .get_or_insert_with(|| find_sections(doc_via, doc_bytes));
                                    hits.lines
                                        .into_iter()
                                        .map(|h| {
                                            let sec = section_for_offset(sections, h.byte_offset)
                                                .map(|s| s.label.clone());
                                            (h, sec)
                                        })
                                        .collect()
                                };
                                accums[pidx].files.push(MultiFileHits {
                                    path: doc_path.to_string(),
                                    adapter: adapter_claimed,
                                    hits: tagged,
                                    count,
                                });
                            }
                        }
                        return !accums.iter().all(|a| a.total_matches >= line_budget);
                    }

                    for (pidx, matcher) in compiled.iter().enumerate() {
                        if accums[pidx].total_matches >= line_budget {
                            continue;
                        }
                        let cap = cap_after(accums[pidx].total_matches);
                        let hits = match_lines_with_context(
                            matcher,
                            doc_bytes,
                            cap,
                            context_lines,
                            multiline,
                        );
                        if hits.total == 0 {
                            continue;
                        }
                        let count = if count_only {
                            hits.total
                        } else {
                            hits.lines.len()
                        };
                        cut |= !count_only && hits.cut();
                        accums[pidx].total_matches += count;
                        accums[pidx].files_matched += 1;
                        if count_only && accums[pidx].files.len() >= max_matches {
                            cut = true;
                            continue;
                        }
                        let tagged: Vec<(LineHit, Option<String>)> = if skip_sections {
                            Vec::new()
                        } else {
                            let sections = sections_cache
                                .get_or_insert_with(|| find_sections(doc_via, doc_bytes));
                            hits.lines
                                .into_iter()
                                .map(|h| {
                                    let sec = section_for_offset(sections, h.byte_offset)
                                        .map(|s| s.label.clone());
                                    (h, sec)
                                })
                                .collect()
                        };
                        accums[pidx].files.push(MultiFileHits {
                            path: doc_path.to_string(),
                            adapter: adapter_claimed,
                            hits: tagged,
                            count,
                        });
                    }
                    !accums.iter().all(|a| a.total_matches >= line_budget)
                },
            );
            if scanned_one {
                files_scanned += 1;
            }
        }

        let token_budget = max_tokens.unwrap_or(usize::MAX);
        let mut used_tokens = 0usize;
        let mut budget_truncated = cut || timed_out;
        let mut redacted_count = 0usize;
        let mut results_json = String::from("[");

        for (pidx, pat) in patterns.iter().enumerate() {
            if pidx > 0 {
                results_json.push(',');
            }
            let mut pat_files_json = String::from("[");
            let mut pat_files_emitted = 0usize;
            let mut pat_hits_emitted = 0usize;
            if accums[pidx].total_matches >= line_budget {
                budget_truncated = true;
            }

            'file_loop: for f in &accums[pidx].files {
                if files_only {
                    let lt = estimate_tokens(f.path.as_bytes()).saturating_add(4);
                    if max_tokens.is_some()
                        && used_tokens > 0
                        && used_tokens.saturating_add(lt) > token_budget
                    {
                        budget_truncated = true;
                        break;
                    }
                    used_tokens = used_tokens.saturating_add(lt);
                    if pat_files_emitted > 0 {
                        pat_files_json.push(',');
                    }
                    pat_files_emitted += 1;
                    pat_hits_emitted += f.count;
                    pat_files_json.push_str(&format!(
                        "{{\"path\":\"{}\",\"matches\":{}}}",
                        escape_json_string(&f.path),
                        f.count
                    ));
                    continue;
                }
                if count_only {
                    let lt = estimate_tokens(f.path.as_bytes()).saturating_add(4);
                    if max_tokens.is_some()
                        && used_tokens > 0
                        && used_tokens.saturating_add(lt) > token_budget
                    {
                        budget_truncated = true;
                        break;
                    }
                    used_tokens = used_tokens.saturating_add(lt);
                    if pat_files_emitted > 0 {
                        pat_files_json.push(',');
                    }
                    pat_files_emitted += 1;
                    pat_files_json.push_str(&format!(
                        "{{\"path\":\"{}\",\"count\":{}}}",
                        escape_json_string(&f.path),
                        f.count
                    ));
                    continue;
                }

                let mut lines_json = String::from("[");
                let mut file_lines_emitted = 0usize;
                for (h, sec_opt) in &f.hits {
                    let lt = estimate_tokens(h.text.as_bytes()).saturating_add(6);
                    if max_tokens.is_some()
                        && used_tokens > 0
                        && used_tokens.saturating_add(lt) > token_budget
                    {
                        budget_truncated = true;
                        if file_lines_emitted > 0 {
                            lines_json.push(']');
                            if pat_files_emitted > 0 {
                                pat_files_json.push(',');
                            }
                            pat_files_emitted += 1;
                            pat_files_json.push_str(&format!(
                                "{{\"path\":\"{}\",\"adapter\":{},\"matches\":{}}}",
                                escape_json_string(&f.path),
                                f.adapter,
                                lines_json
                            ));
                        }
                        break 'file_loop;
                    }
                    used_tokens = used_tokens.saturating_add(lt);
                    if file_lines_emitted > 0 {
                        lines_json.push(',');
                    }
                    file_lines_emitted += 1;
                    pat_hits_emitted += 1;
                    let (safe_line, r1) = policy.redact_text(&h.text);
                    redacted_count += r1;
                    let sec_json = match sec_opt.as_deref() {
                        Some(sec) => {
                            let (safe_sec, rs) = policy.redact_text(sec);
                            redacted_count += rs;
                            format!(",\"section\":\"{}\"", escape_json_string(&safe_sec))
                        }
                        None => String::new(),
                    };
                    if context_lines > 0 {
                        let (before_json, r2) = Self::redact_string_slice(&policy, &h.before);
                        let (after_json, r3) = Self::redact_string_slice(&policy, &h.after);
                        redacted_count += r2 + r3;
                        lines_json.push_str(&format_mcp_hit_json(
                            h.line_no,
                            h.end_line,
                            None,
                            &sec_json,
                            &safe_line,
                            Some((&before_json, &after_json)),
                        ));
                    } else {
                        lines_json.push_str(&format_mcp_hit_json(
                            h.line_no, h.end_line, None, &sec_json, &safe_line, None,
                        ));
                    }
                }
                if file_lines_emitted > 0 {
                    lines_json.push(']');
                    if pat_files_emitted > 0 {
                        pat_files_json.push(',');
                    }
                    pat_files_emitted += 1;
                    pat_files_json.push_str(&format!(
                        "{{\"path\":\"{}\",\"adapter\":{},\"matches\":{}}}",
                        escape_json_string(&f.path),
                        f.adapter,
                        lines_json
                    ));
                }
            }
            pat_files_json.push(']');
            if count_only {
                pat_files_emitted = accums[pidx].files_matched;
                pat_hits_emitted = accums[pidx].total_matches;
            }
            results_json.push_str(&format!(
                "{{\"pattern\":\"{}\",\"filesMatched\":{},\"totalMatches\":{},\"files\":{}}}",
                escape_json_string(pat),
                pat_files_emitted,
                pat_hits_emitted,
                pat_files_json
            ));
        }
        results_json.push(']');

        let ml_json = if multiline { ",\"multiline\":true" } else { "" };
        let extra_json = format_walk_diagnostics_json(
            partial,
            last_dir.as_deref(),
            slow_fs.as_deref(),
            &warnings,
        );
        let budget_truncated = budget_truncated || partial;
        let out = format!(
            "{{\"tool\":\"rgx_multi_search\",\"mode\":\"{}\"{},\"filesScanned\":{},\"estimatedTokens\":{},\"truncated\":{},\"timedOut\":{}{},\"redactedCount\":{},\"results\":{}}}",
            escape_json_string(mode),
            ml_json,
            files_scanned,
            used_tokens,
            budget_truncated,
            timed_out,
            extra_json,
            redacted_count,
            results_json
        );
        Ok((out, redacted_count))
    }

    fn tool_rgx_outline(&self, args: Option<TapeValue<'_, '_>>) -> Result<(String, usize), String> {
        let policy = self.policy_snapshot();
        let inspected =
            self.inspect_file_confined(&policy, arg_str(args, "path"), "rgx_outline")?;
        let outline = build_outline(
            &inspected.path_str,
            inspected.data.len(),
            &inspected.units,
            &inspected.facts,
        );
        let format_mode = arg_str(args, "format").unwrap_or("json");
        let (safe_text, redacted) = if format_mode == "text" {
            policy.redact_text(&outline.render_text())
        } else {
            // Render sections/facts cleanly and redact any inline secrets inside labels/facts.
            let raw_json = outline.render_json();
            let inner = format!(
                "{{\"tool\":\"rgx_outline\",{}",
                raw_json.strip_prefix('{').unwrap_or(&raw_json)
            );
            policy.redact_text(&inner)
        };
        Ok((safe_text, redacted))
    }

    fn tool_rgx_inspect(&self, args: Option<TapeValue<'_, '_>>) -> Result<(String, usize), String> {
        if arg_bool(args, "outline", false) {
            return self.tool_rgx_outline(args);
        }
        let policy = self.policy_snapshot();
        let inspected =
            self.inspect_file_confined(&policy, arg_str(args, "path"), "rgx_inspect")?;
        let mut adapters: Vec<&'static str> = Vec::new();
        for u in &inspected.units {
            if !adapters.contains(&u.via) {
                adapters.push(u.via);
            }
        }
        if adapters.is_empty() {
            adapters.push("raw");
        }

        let mut preview_lines: Vec<String> = Vec::new();
        let mut preview_bytes = 0usize;
        'outer: for u in &inspected.units {
            let text = String::from_utf8_lossy(&u.bytes);
            for raw_line in text.lines() {
                let cleaned: String = raw_line
                    .chars()
                    .map(|c| if c.is_control() && c != '\t' { ' ' } else { c })
                    .collect();
                let trimmed = cleaned.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let clipped: String = trimmed.chars().take(300).collect();
                preview_bytes += clipped.len();
                preview_lines.push(clipped);
                if preview_lines.len() >= 12 || preview_bytes >= 800 {
                    break 'outer;
                }
            }
        }

        let format_mode = arg_str(args, "format").unwrap_or("json");
        if format_mode == "text" {
            let mut text = format!(
                "File: {} ({} bytes)\nAdapters: {} (units: {}{})\n",
                inspected.path_str,
                inspected.data.len(),
                adapters.join(", "),
                inspected.units.len(),
                if inspected.fell_through_raw {
                    ", raw fallback"
                } else {
                    ""
                }
            );
            if !inspected.facts.is_empty() {
                text.push_str("\nFacts (usable with filter):\n");
                for f in &inspected.facts {
                    text.push_str(&format!("  {}: {}\n", f.name, f.value));
                }
            }
            text.push_str("\nText preview:\n");
            if preview_lines.is_empty() {
                text.push_str("  (no extractable UTF-8 preview)\n");
            } else {
                for line in &preview_lines {
                    text.push_str("  ");
                    text.push_str(line);
                    text.push('\n');
                }
            }
            let (safe, redacted) = policy.redact_text(&text);
            return Ok((safe, redacted));
        }

        let mut redacted_count = 0usize;
        let mut facts_json = String::from("[");
        for (i, f) in inspected.facts.iter().enumerate() {
            if i > 0 {
                facts_json.push(',');
            }
            let (safe_val, r) = policy.redact_text(&f.value);
            redacted_count += r;
            facts_json.push_str(&format!(
                "{{\"name\":\"{}\",\"value\":\"{}\"}}",
                escape_json_string(&f.name),
                escape_json_string(&safe_val)
            ));
        }
        facts_json.push(']');
        let (preview_json, r_prev) = Self::redact_string_slice(&policy, &preview_lines);
        redacted_count += r_prev;

        let adapters_json: Vec<String> = adapters
            .iter()
            .map(|a| format!("\"{}\"", escape_json_string(a)))
            .collect();
        let out = format!(
            "{{\"tool\":\"rgx_inspect\",\"path\":\"{}\",\"size\":{},\"adapters\":[{}],\"unitCount\":{},\"fellThroughRaw\":{},\"redactedCount\":{},\"facts\":{},\"preview\":{}}}",
            escape_json_string(&inspected.path_str),
            inspected.data.len(),
            adapters_json.join(","),
            inspected.units.len(),
            inspected.fell_through_raw,
            redacted_count,
            facts_json,
            preview_json
        );
        Ok((out, redacted_count))
    }

    fn tool_rgx_formats(&self, args: Option<TapeValue<'_, '_>>) -> Result<(String, usize), String> {
        let needle = arg_str(args, "query")
            .map(|q| q.trim().to_ascii_lowercase())
            .filter(|q| !q.is_empty());
        let mut rows = Vec::new();
        for adapter in rgy_adapters::adapter_catalog() {
            if let Some(ref q) = needle {
                let matches_name = adapter.name.to_ascii_lowercase().contains(q);
                let matches_ext = adapter
                    .extensions
                    .iter()
                    .any(|ext| ext.to_ascii_lowercase().contains(q));
                if !matches_name && !matches_ext {
                    continue;
                }
            }
            rows.push(adapter);
        }
        rows.sort_by_key(|r| r.name);

        let mut list_json = String::from("[");
        for (i, info) in rows.iter().enumerate() {
            if i > 0 {
                list_json.push(',');
            }
            let exts_json: Vec<String> = info
                .extensions
                .iter()
                .map(|e| format!("\"{}\"", escape_json_string(e)))
                .collect();
            list_json.push_str(&format!(
                "{{\"name\":\"{}\",\"extensions\":[{}],\"available\":{},\"status\":\"{}\"}}",
                escape_json_string(info.name),
                exts_json.join(","),
                info.available,
                if info.available {
                    "ready"
                } else {
                    "unavailable (missing external tool)"
                }
            ));
        }
        list_json.push(']');

        let policy = self.policy_snapshot();
        let out = format!(
            "{{\"tool\":\"rgx_formats\",\"adaptersEnabled\":{},\"count\":{},\"adapters\":{}}}",
            policy.adapters_enabled,
            rows.len(),
            list_json
        );
        Ok((out, 0))
    }

    fn tool_rgx_tv(&self, args: Option<TapeValue<'_, '_>>) -> Result<(String, usize), String> {
        let policy = self.policy_snapshot();
        let action = arg_str(args, "action")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                String::from(
                    "rgx_tv requires 'action' (build|update|inspect|search|compact|seal|hot_tail)",
                )
            })?;

        let raw_store = arg_str(args, "store")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let store_dir = match (raw_store, self.default_tv_store.as_ref()) {
            (Some(raw), _) => {
                if action == "build" {
                    policy.resolve_confined_path_allow_new(Some(raw))?
                } else {
                    policy.resolve_confined_path(Some(raw))?
                }
            }
            (None, Some(default_dir)) => default_dir.clone(),
            (None, None) => {
                return Err(String::from(
                    "rgx_tv requires 'store' (or server started with --tv-dir)",
                ));
            }
        };

        match action {
            "build" | "update" => {
                self.invalidate_tv_store(&store_dir);
                let root_dir = policy.resolve_confined_path(arg_str(args, "root"))?;
                let pack_size_mb = arg_u64(args, "pack_size_mb", 16).clamp(1, 1024);
                let hidden = arg_bool(args, "hidden", false);
                let no_ignore = arg_bool(args, "no_ignore", false);
                let compact = arg_bool(args, "compact", false);
                let pre_extract = arg_bool(args, "pre_extract", false);
                if pre_extract && !policy.adapters_enabled {
                    return Err(String::from(
                        "security: rgx_tv pre_extract=true is blocked when adapters are disabled (--mcp-no-adapters)",
                    ));
                }
                let max_depth = args
                    .and_then(|v| v.get("max_depth"))
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize);
                let mut globs = mcp_sensitive_exclude_globs(policy.allow_sensitive_files);
                if let Some(g) = arg_str(args, "glob")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    globs.push(g.to_string());
                }
                let mut cfg = TvBuildConfig {
                    target_pack_size: pack_size_mb * 1024 * 1024,
                    hidden,
                    gitignore: !no_ignore,
                    parents: !no_ignore,
                    follow_symlinks: false,
                    max_depth,
                    globs,
                    compact_after_update: compact,
                    ..TvBuildConfig::default()
                };
                if let Some(r) = args
                    .and_then(|v| v.get("max_pre_extract_ratio"))
                    .and_then(|v| v.as_u64())
                {
                    cfg.max_pre_extract_ratio = r;
                }
                if let Some(raw_bytes) = arg_str(args, "max_pre_extract_bytes") {
                    cfg.max_pre_extract_bytes = crate::tv_cmd::parse_size_bytes(raw_bytes)?;
                }
                if action == "build" {
                    let stats = if pre_extract {
                        let fp = crate::tv_cmd::adapter_extract_fp();
                        let extractor =
                            crate::tv_cmd::make_adapter_pre_extractor(self.registry.clone());
                        build_store_with_extractor(
                            &root_dir,
                            &store_dir,
                            &cfg,
                            Some(&*extractor),
                            None,
                            fp,
                        )
                    } else if policy.adapters_enabled {
                        let signer = crate::tv_cmd::make_adapter_unit_signer(self.registry.clone());
                        build_store_with_extractor(
                            &root_dir,
                            &store_dir,
                            &cfg,
                            None,
                            Some(&*signer),
                            0,
                        )
                    } else {
                        build_store(&root_dir, &store_dir, &cfg)
                    }
                    .map_err(|e| format!("rgx_tv build failed: {e}"))?;
                    Ok((
                        format!(
                            "{{\"tool\":\"rgx_tv\",\"action\":\"build\",\"root\":\"{}\",\"store\":\"{}\",\"preExtract\":{},\"totalFiles\":{},\"totalPacks\":{},\"totalBytesIngested\":{},\"totalPackBytes\":{},\"elapsedMs\":{:.2}}}",
                            escape_json_string(&display_path(&root_dir)),
                            escape_json_string(&display_path(&store_dir)),
                            pre_extract,
                            stats.total_files,
                            stats.total_packs,
                            stats.total_bytes_ingested,
                            stats.total_pack_bytes,
                            stats.elapsed_ms,
                        ),
                        0,
                    ))
                } else {
                    let stats = if pre_extract {
                        let fp = crate::tv_cmd::adapter_extract_fp();
                        let extractor =
                            crate::tv_cmd::make_adapter_pre_extractor(self.registry.clone());
                        update_store_with(&root_dir, &store_dir, &cfg, Some(&*extractor), None, fp)
                    } else if policy.adapters_enabled {
                        let signer = crate::tv_cmd::make_adapter_unit_signer(self.registry.clone());
                        update_store_with(&root_dir, &store_dir, &cfg, None, Some(&*signer), 0)
                    } else {
                        update_store(&root_dir, &store_dir, &cfg)
                    }
                    .map_err(|e| format!("rgx_tv update failed: {e}"))?;
                    Ok((
                        format!(
                            "{{\"tool\":\"rgx_tv\",\"action\":\"update\",\"root\":\"{}\",\"store\":\"{}\",\"preExtract\":{},\"generation\":{},\"filesAdded\":{},\"filesModified\":{},\"filesDeleted\":{},\"newPacks\":{},\"newBytes\":{},\"compacted\":{},\"elapsedMs\":{:.2}}}",
                            escape_json_string(&display_path(&root_dir)),
                            escape_json_string(&display_path(&store_dir)),
                            pre_extract,
                            stats.new_generation,
                            stats.files_added,
                            stats.files_modified,
                            stats.files_deleted,
                            stats.new_packs_written,
                            stats.new_bytes_written,
                            compact,
                            stats.elapsed_ms,
                        ),
                        0,
                    ))
                }
            }
            "inspect" => {
                let validate = arg_bool(args, "validate", false);
                let rep =
                    inspect_store(&store_dir).map_err(|e| format!("rgx_tv inspect failed: {e}"))?;
                let mut corrupt_json = String::from("[");
                for (idx, (pack, err)) in rep.corrupted_packs.iter().enumerate() {
                    if idx > 0 {
                        corrupt_json.push(',');
                    }
                    corrupt_json.push_str(&format!(
                        "{{\"pack\":\"{}\",\"error\":\"{}\"}}",
                        escape_json_string(pack),
                        escape_json_string(err)
                    ));
                }
                corrupt_json.push(']');
                let stale_json = if validate {
                    let manifest = load_manifest(&store_dir)
                        .map_err(|e| format!("rgx_tv inspect validate failed: {e}"))?;
                    let (checked, indices) = stale_list_in(&manifest);
                    let mut paths_json = String::from("[");
                    for (i, idx) in indices.iter().take(50).enumerate() {
                        if i > 0 {
                            paths_json.push(',');
                        }
                        let rel = manifest
                            .files
                            .get(*idx)
                            .map(|f| f.rel_path.as_str())
                            .unwrap_or("");
                        push_quoted_json(&mut paths_json, rel);
                    }
                    paths_json.push(']');
                    format!(
                        ",\"staleChecked\":{checked},\"staleCount\":{},\"staleFiles\":{paths_json}",
                        indices.len()
                    )
                } else {
                    String::new()
                };
                Ok((
                    format!(
                        "{{\"tool\":\"rgx_tv\",\"action\":\"inspect\",\"store\":\"{}\",\"root\":\"{}\",\"generation\":{},\"timestampSecs\":{},\"corpus\":\"{:#018x}\",\"totalFiles\":{},\"activeFiles\":{},\"emptyFiles\":{},\"deletedFiles\":{},\"totalPacks\":{},\"totalPayloadBytes\":{},\"verified\":{},\"corruptedPacks\":{}{}}}",
                        escape_json_string(&display_path(&store_dir)),
                        escape_json_string(&rep.root_path),
                        rep.generation,
                        rep.timestamp_secs,
                        rep.corpus,
                        rep.total_files,
                        rep.active_files,
                        rep.empty_files,
                        rep.deleted_files,
                        rep.total_packs,
                        rep.total_payload_bytes,
                        rep.corrupted_packs.is_empty(),
                        corrupt_json,
                        stale_json,
                    ),
                    0,
                ))
            }
            "search" => {
                let pattern = arg_str(args, "pattern")
                    .ok_or_else(|| String::from("rgx_tv action='search' requires 'pattern'"))?;
                let mode = arg_str(args, "mode").unwrap_or("regex");
                let case_mode = arg_str(args, "case_mode").unwrap_or("smart");
                let read_mode = arg_str(args, "read_mode").unwrap_or("mmap");
                let glob_pat = arg_str(args, "glob")
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let exts = parse_ext_list(arg_str(args, "ext"));
                let context_lines = arg_u64(args, "context_lines", 0).min(10) as usize;
                let files_only = arg_bool(args, "files_only", false);
                let count_only = arg_bool(args, "count_only", false);
                let search_binary = arg_bool(args, "text", false);
                let validate = arg_bool(args, "validate", false);
                let verify_crc = arg_bool(args, "verify_crc", true);
                let include_stats = arg_bool(args, "stats", false);
                let max_filesize = arg_str(args, "max_filesize");
                let max_matches = arg_u64(args, "max_matches", 50).clamp(1, 500) as usize;
                let max_per_file = arg_u64(args, "max_per_file", 10).clamp(1, 100) as usize;
                let max_tokens = arg_opt_usize(args, "max_tokens");
                self.run_tv_search_for_mcp(
                    &policy,
                    "rgx_tv",
                    &store_dir,
                    None,
                    pattern,
                    mode,
                    case_mode,
                    read_mode,
                    glob_pat,
                    &exts,
                    context_lines,
                    files_only,
                    count_only,
                    search_binary,
                    validate,
                    max_filesize,
                    max_matches,
                    max_per_file,
                    max_tokens,
                    verify_crc,
                    include_stats,
                )
            }
            "compact" => {
                self.invalidate_tv_store(&store_dir);
                let min_waste = arg_f64(args, "min_waste", 0.0).clamp(0.0, 1.0);
                match compact_store(&store_dir, min_waste)
                    .map_err(|e| format!("rgx_tv compact failed: {e}"))?
                {
                    Some(stats) => Ok((
                        format!(
                            "{{\"tool\":\"rgx_tv\",\"action\":\"compact\",\"compacted\":true,\"store\":\"{}\",\"packsBefore\":{},\"packsAfter\":{},\"bytesBefore\":{},\"bytesAfter\":{},\"reclaimedBytes\":{},\"liveFiles\":{},\"packsRemoved\":{},\"orphansRemoved\":{},\"elapsedMs\":{:.2}}}",
                            escape_json_string(&display_path(&store_dir)),
                            stats.packs_before,
                            stats.packs_after,
                            stats.bytes_before,
                            stats.bytes_after,
                            stats.reclaimed(),
                            stats.live_files,
                            stats.packs_removed,
                            stats.orphans_removed,
                            stats.elapsed_ms,
                        ),
                        0,
                    )),
                    None => Ok((
                        format!(
                            "{{\"tool\":\"rgx_tv\",\"action\":\"compact\",\"compacted\":false,\"store\":\"{}\"}}",
                            escape_json_string(&display_path(&store_dir)),
                        ),
                        0,
                    )),
                }
            }
            "seal" => {
                self.invalidate_tv_store(&store_dir);
                let sealed =
                    seal_hot_tail(&store_dir).map_err(|e| format!("rgx_tv seal failed: {e}"))?;
                Ok((
                    format!(
                        "{{\"tool\":\"rgx_tv\",\"action\":\"seal\",\"store\":\"{}\",\"sealed\":{}}}",
                        escape_json_string(&display_path(&store_dir)),
                        sealed,
                    ),
                    0,
                ))
            }
            "hot_tail" => {
                let raw_file = arg_str(args, "path")
                    .ok_or_else(|| String::from("rgx_tv action='hot_tail' requires 'path'"))?;
                let file = policy.resolve_confined_path(Some(raw_file))?;
                if policy.is_sensitive_path(&file) {
                    return Err(format!(
                        "security: access denied for sensitive file '{}'",
                        file.display()
                    ));
                }
                let meta = std::fs::metadata(&file)
                    .map_err(|e| format!("cannot stat '{}': {e}", file.display()))?;
                if !meta.is_file() {
                    return Err(format!("not a regular file: {}", file.display()));
                }
                if meta.len() > policy.max_file_bytes {
                    return Err(format!(
                        "file exceeds max_file_bytes ({} bytes): {}",
                        policy.max_file_bytes,
                        file.display()
                    ));
                }
                let head = load_raw_manifest(&store_dir)
                    .and_then(|r| {
                        r.with_verify_crc(false)
                            .head()
                            .map_err(rgx_core::tv_runtime::format::to_io)
                    })
                    .map_err(|e| format!("rgx_tv hot_tail: cannot read manifest: {e}"))?;
                let canon_root = std::fs::canonicalize(&head.root_path).map_err(|_| {
                    String::from(
                        "security: TV store root escapes confined workspace or does not exist",
                    )
                })?;
                if !policy.is_canonical_under_roots(&canon_root) {
                    return Err(String::from(
                        "security: TV store root escapes confined workspace",
                    ));
                }
                let rel_path = match arg_str(args, "rel_path")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(explicit) => {
                        let cleaned = explicit.replace('\\', "/");
                        if Path::new(&cleaned).components().any(|c| {
                            matches!(
                                c,
                                std::path::Component::ParentDir
                                    | std::path::Component::RootDir
                                    | std::path::Component::Prefix(_)
                            )
                        }) {
                            return Err(String::from(
                                "rgx_tv hot_tail: rel_path must be clean relative path",
                            ));
                        }
                        cleaned.trim_start_matches('/').to_string()
                    }
                    None => file
                        .strip_prefix(&canon_root)
                        .map_err(|_| {
                            format!(
                                "rgx_tv hot_tail: '{}' is outside store root '{}'; provide rel_path",
                                file.display(),
                                canon_root.display()
                            )
                        })?
                        .to_string_lossy()
                        .replace('\\', "/")
                        .trim_start_matches('/')
                        .to_string(),
                };
                if rel_path.is_empty() {
                    return Err(String::from("rgx_tv hot_tail: empty rel_path"));
                }
                let bytes = std::fs::read(&file)
                    .map_err(|e| format!("cannot read '{}': {e}", file.display()))?;
                let (secs, nanos) = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| (d.as_secs(), d.subsec_nanos()))
                    .unwrap_or((0, 0));
                let file_id = append_hot_tail(&store_dir, &rel_path, &bytes, secs, nanos)
                    .map_err(|e| format!("rgx_tv hot_tail failed: {e}"))?;
                Ok((
                    format!(
                        "{{\"tool\":\"rgx_tv\",\"action\":\"hot_tail\",\"store\":\"{}\",\"relPath\":\"{}\",\"fileId\":{},\"bytes\":{}}}",
                        escape_json_string(&display_path(&store_dir)),
                        escape_json_string(&rel_path),
                        file_id,
                        bytes.len(),
                    ),
                    0,
                ))
            }
            other => Err(format!(
                "unknown rgx_tv action '{other}'; expected build|update|inspect|search|compact|seal|hot_tail"
            )),
        }
    }

    fn tool_rgx_facts(
        &self,
        args: Option<TapeValue<'_, '_>>,
        req_cancel: &RequestCancel,
    ) -> Result<(String, usize), String> {
        let policy = self.policy_snapshot();
        let raw_path =
            arg_str(args, "path").ok_or_else(|| String::from("rgx_facts requires 'path'"))?;
        let target = policy.resolve_confined_path(Some(raw_path))?;
        if policy.is_sensitive_path(&target) {
            return Err(format!(
                "security: access denied for sensitive file '{}'",
                target.display()
            ));
        }
        let meta = std::fs::metadata(&target)
            .map_err(|e| format!("cannot stat '{}': {e}", target.display()))?;
        if meta.is_dir() {
            return self.tool_rgx_facts_dir(&policy, &target, args, req_cancel);
        }
        if !meta.is_file() {
            return Err(format!(
                "not a regular file or directory: {}",
                target.display()
            ));
        }
        if meta.len() > policy.max_file_bytes {
            return Err(format!(
                "file exceeds max_file_bytes ({} bytes): {}",
                policy.max_file_bytes,
                target.display()
            ));
        }
        let data =
            std::fs::read(&target).map_err(|e| format!("cannot read {}: {e}", target.display()))?;
        let path_str = display_path(&target);
        let (format_name, reported) = if policy.adapters_enabled {
            crate::rgx_cmd::claimed_by(&self.registry, &path_str, &data)
        } else {
            ("raw", Vec::new())
        };
        let facts = filter::facts_with(&path_str, format_name, &reported);
        let filter_match = match arg_str(args, "filter") {
            Some(expr) if !expr.trim().is_empty() => {
                let parsed = Filter::parse(expr)?;
                Some(parsed.matches(&facts))
            }
            _ => None,
        };

        let mut redacted_count = 0usize;
        let mut facts_json = String::from("[");
        for (i, f) in facts.iter().enumerate() {
            if i > 0 {
                facts_json.push(',');
            }
            let (safe_val, r) = policy.redact_text(&f.value);
            redacted_count += r;
            facts_json.push_str(&format!(
                "{{\"name\":\"{}\",\"value\":\"{}\"}}",
                escape_json_string(&f.name),
                escape_json_string(&safe_val)
            ));
        }
        facts_json.push(']');

        let filter_field = match filter_match {
            Some(m) => format!(",\"filterMatch\":{m}"),
            None => String::new(),
        };
        let out = format!(
            "{{\"tool\":\"rgx_facts\",\"path\":\"{}\",\"size\":{},\"format\":\"{}\",\"adaptersEnabled\":{},\"redactedCount\":{}{},\"facts\":{}}}",
            escape_json_string(&path_str),
            meta.len(),
            escape_json_string(format_name),
            policy.adapters_enabled,
            redacted_count,
            filter_field,
            facts_json
        );
        Ok((out, redacted_count))
    }

    fn tool_rgx_facts_dir(
        &self,
        policy: &SecurityPolicy,
        dir: &Path,
        args: Option<TapeValue<'_, '_>>,
        req_cancel: &RequestCancel,
    ) -> Result<(String, usize), String> {
        let index_path = match arg_str(args, "index_path")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => policy.resolve_confined_path_allow_new(Some(raw))?,
            None => dir.join(".rgx-facts.jsonl"),
        };
        if policy.is_sensitive_path(&index_path) {
            return Err(format!(
                "security: access denied for sensitive index path '{}'",
                index_path.display()
            ));
        }
        let parsed_filter = match arg_str(args, "filter") {
            Some(expr) if !expr.trim().is_empty() => Some(Filter::parse(expr)?),
            _ => None,
        };
        let verify_crc = arg_bool(args, "verify_crc", true);
        let max_results = arg_u64(args, "max_results", 100).clamp(1, 500) as usize;
        let build_index = arg_bool(args, "build_index", !index_path.is_file());
        let headers_only = arg_bool(args, "headers_only", false);
        let glob_pat = arg_str(args, "glob")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let exts = parse_ext_list(arg_str(args, "ext"));
        let excludes = parse_exclude_args(args)?;
        let respect_gitignore = arg_bool(args, "respect_gitignore", true);

        let mut built = false;
        let mut timed_out = false;
        if build_index {
            let began = Instant::now();
            let timeout = Duration::from_millis(policy.timeout_ms);
            let existing = if index_path.is_file() {
                std::fs::read_to_string(&index_path)
                    .ok()
                    .and_then(|s| FactsIndex::from_jsonl(&s).ok())
            } else {
                None
            };
            let walk_res = self.collect_confined_files_watched(
                dir,
                policy,
                respect_gitignore,
                ExclusionProfile::Dev,
                &excludes,
                glob_pat,
                &exts,
                policy.max_files_scanned,
                &began,
                timeout,
                req_cancel,
            )?;
            timed_out |= walk_res.timed_out;
            let candidates = walk_res.files;
            let mut records = Vec::with_capacity(candidates.len());
            for file_path in candidates {
                if req_cancel.is_cancelled() {
                    return Err(String::from("cancelled"));
                }
                if began.elapsed() >= timeout {
                    timed_out = true;
                    break;
                }
                if policy.is_sensitive_path(&file_path) || file_path == index_path {
                    continue;
                }
                let Ok(meta) = std::fs::metadata(&file_path) else {
                    continue;
                };
                if !meta.is_file() || meta.len() > policy.max_file_bytes {
                    continue;
                }
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
                    .unwrap_or(0);
                let rel_disp = file_path
                    .strip_prefix(dir)
                    .map(display_path)
                    .unwrap_or_else(|_| display_path(&file_path));
                if let Some(prev) = existing.as_ref().and_then(|ex| ex.get(&rel_disp))
                    && prev.is_fresh(meta.len(), mtime)
                {
                    records.push(prev.clone());
                    continue;
                }
                let Ok(data) = std::fs::read(&file_path) else {
                    continue;
                };
                let mut dedup_facts: Vec<Field> = Vec::new();
                if policy.adapters_enabled {
                    let collector = Arc::new(McpFactsCollector::default());
                    let ctx = Ctx {
                        facts_sink: Some(Arc::clone(&collector) as Arc<dyn FactsSink>),
                        max_members: 4096,
                        ..Ctx::default()
                    };
                    let mut sink = Vec::new();
                    let fell_through =
                        rgx_core::process(&self.registry, &rel_disp, &data, 0, &ctx, &mut sink);
                    let collected = collector.take();
                    let format_name = if !fell_through
                        && let Some(ext_format) = collected.iter().find(|f| f.name == "format")
                    {
                        Box::leak(ext_format.value.clone().into_boxed_str()) as &'static str
                    } else {
                        crate::rgx_cmd::claimed_by(&self.registry, &rel_disp, &data).0
                    };
                    let raw_facts = filter::facts_with(&rel_disp, format_name, &collected);
                    for f in raw_facts {
                        if !dedup_facts.iter().any(|existing| existing.name == f.name) {
                            dedup_facts.push(f);
                        }
                    }
                } else {
                    dedup_facts = filter::facts_with(&rel_disp, "raw", &[]);
                }
                records.push(FactsRecord {
                    path: rel_disp,
                    size: meta.len(),
                    mtime,
                    facts: dedup_facts,
                });
            }
            let index = FactsIndex { records };
            let jsonl = index
                .to_jsonl()
                .map_err(|e| format!("rgx_facts encode JSONL: {e}"))?;
            if let Some(parent) = index_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create index dir '{}': {e}", parent.display()))?;
            }
            std::fs::write(&index_path, jsonl.as_bytes())
                .map_err(|e| format!("cannot write '{}': {e}", index_path.display()))?;
            let _ = build_venturi_sidecar_for_index(&index_path, &index)?;
            built = true;
        }

        let is_confined_record_path = |rec_path: &str| -> bool {
            let rel = Path::new(rec_path);
            if rel.is_absolute()
                || rel
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return false;
            }
            let full = dir.join(rel);
            if policy.is_sensitive_path(&full) {
                return false;
            }
            match std::fs::canonicalize(&full) {
                Ok(canon) => policy.is_canonical_under_roots(&canon),
                Err(_) => true,
            }
        };

        if headers_only {
            let (matched_headers, vstats) = match query_venturi_sidecar_headers(
                &index_path,
                parsed_filter.as_ref(),
                verify_crc,
            )? {
                Some(res) => res,
                None => {
                    let text = std::fs::read_to_string(&index_path)
                        .map_err(|e| format!("cannot read '{}': {e}", index_path.display()))?;
                    let idx = FactsIndex::from_jsonl(&text)?;
                    let total_rows = idx.records.len();
                    let matched: Vec<FactsHeader> = match parsed_filter.as_ref() {
                        None => idx
                            .records
                            .into_iter()
                            .map(|r| FactsHeader {
                                path: r.path,
                                size: r.size,
                                mtime: r.mtime,
                            })
                            .collect(),
                        Some(f) => {
                            let tape = f.compile_bitmask_tape();
                            let mut mask = Vec::new();
                            let hits = idx.filter_mask_tape(&tape, &mut mask);
                            let mut out = Vec::with_capacity(hits);
                            for (i, r) in idx.records.into_iter().enumerate() {
                                if ((mask[i >> 6] >> (i & 63)) & 1) != 0 {
                                    out.push(FactsHeader {
                                        path: r.path,
                                        size: r.size,
                                        mtime: r.mtime,
                                    });
                                }
                            }
                            out
                        }
                    };
                    let stats = VenturiFactsStats {
                        total_rows,
                        candidate_rows: matched.len(),
                        total_stripes: 0,
                        pruned_stripes: 0,
                        bytes_read: text.len() as u64,
                        used_venturi: false,
                    };
                    (matched, stats)
                }
            };
            let matched_headers: Vec<FactsHeader> = matched_headers
                .into_iter()
                .filter(|rec| is_confined_record_path(&rec.path))
                .collect();
            let total_matched = matched_headers.len();
            let truncated = total_matched > max_results;
            let mut recs_json = String::from("[");
            let mut returned = 0usize;
            for rec in matched_headers.into_iter().take(max_results) {
                if returned > 0 {
                    recs_json.push(',');
                }
                returned += 1;
                recs_json.push_str("{\"path\":");
                push_quoted_json(&mut recs_json, &rec.path);
                let _ = write!(
                    recs_json,
                    ",\"size\":{},\"mtime\":{}}}",
                    rec.size, rec.mtime
                );
            }
            recs_json.push(']');
            let out = format!(
                "{{\"tool\":\"rgx_facts\",\"mode\":\"index\",\"headersOnly\":true,\"path\":\"{}\",\"indexPath\":\"{}\",\"built\":{},\"timedOut\":{},\"totalMatched\":{},\"returned\":{},\"truncated\":{},\"redactedCount\":0,\"venturi\":{{\"usedVenturi\":{},\"totalRows\":{},\"candidateRows\":{},\"totalStripes\":{},\"prunedStripes\":{},\"bytesRead\":{}}},\"records\":{}}}",
                escape_json_string(&display_path(dir)),
                escape_json_string(&display_path(&index_path)),
                built,
                timed_out,
                total_matched,
                returned,
                truncated,
                vstats.used_venturi,
                vstats.total_rows,
                vstats.candidate_rows,
                vstats.total_stripes,
                vstats.pruned_stripes,
                vstats.bytes_read,
                recs_json,
            );
            return Ok((out, 0));
        }

        let (matched_records, vstats) =
            match query_venturi_sidecar(&index_path, parsed_filter.as_ref(), verify_crc)? {
                Some(res) => res,
                None => {
                    let text = std::fs::read_to_string(&index_path)
                        .map_err(|e| format!("cannot read '{}': {e}", index_path.display()))?;
                    let idx = FactsIndex::from_jsonl(&text)?;
                    let total_rows = idx.records.len();
                    let matched: Vec<FactsRecord> = match parsed_filter.as_ref() {
                        None => idx.records,
                        Some(f) => {
                            let tape = f.compile_bitmask_tape();
                            let mut mask = Vec::new();
                            let hits = idx.filter_mask_tape(&tape, &mut mask);
                            let mut out = Vec::with_capacity(hits);
                            for (i, r) in idx.records.into_iter().enumerate() {
                                if ((mask[i >> 6] >> (i & 63)) & 1) != 0 {
                                    out.push(r);
                                }
                            }
                            out
                        }
                    };
                    let stats = VenturiFactsStats {
                        total_rows,
                        candidate_rows: matched.len(),
                        total_stripes: 0,
                        pruned_stripes: 0,
                        bytes_read: text.len() as u64,
                        used_venturi: false,
                    };
                    (matched, stats)
                }
            };

        let matched_records: Vec<FactsRecord> = matched_records
            .into_iter()
            .filter(|rec| is_confined_record_path(&rec.path))
            .collect();
        let total_matched = matched_records.len();
        let truncated = total_matched > max_results;
        let mut redacted_count = 0usize;
        let mut recs_json = String::from("[");
        let mut returned = 0usize;
        for rec in matched_records.into_iter().take(max_results) {
            if returned > 0 {
                recs_json.push(',');
            }
            returned += 1;
            recs_json.push_str("{\"path\":");
            push_quoted_json(&mut recs_json, &rec.path);
            let _ = write!(
                recs_json,
                ",\"size\":{},\"mtime\":{},\"facts\":{{",
                rec.size, rec.mtime
            );
            for (fi, f) in rec.facts.iter().enumerate() {
                if fi > 0 {
                    recs_json.push(',');
                }
                let (safe_val, r) = policy.redact_text(&f.value);
                redacted_count += r;
                push_quoted_json(&mut recs_json, &f.name);
                recs_json.push(':');
                push_quoted_json(&mut recs_json, &safe_val);
            }
            recs_json.push_str("}}");
        }
        recs_json.push(']');

        let out = format!(
            "{{\"tool\":\"rgx_facts\",\"mode\":\"index\",\"headersOnly\":false,\"path\":\"{}\",\"indexPath\":\"{}\",\"built\":{},\"timedOut\":{},\"totalMatched\":{},\"returned\":{},\"truncated\":{},\"redactedCount\":{},\"venturi\":{{\"usedVenturi\":{},\"totalRows\":{},\"candidateRows\":{},\"totalStripes\":{},\"prunedStripes\":{},\"bytesRead\":{}}},\"records\":{}}}",
            escape_json_string(&display_path(dir)),
            escape_json_string(&display_path(&index_path)),
            built,
            timed_out,
            total_matched,
            returned,
            truncated,
            redacted_count,
            vstats.used_venturi,
            vstats.total_rows,
            vstats.candidate_rows,
            vstats.total_stripes,
            vstats.pruned_stripes,
            vstats.bytes_read,
            recs_json,
        );
        Ok((out, redacted_count))
    }

    fn tool_rgx_extract(&self, args: Option<TapeValue<'_, '_>>) -> Result<(String, usize), String> {
        let policy = self.policy_snapshot();
        let raw_path =
            arg_str(args, "path").ok_or_else(|| String::from("rgx_extract requires 'path'"))?;
        let file = policy.resolve_confined_path(Some(raw_path))?;
        if policy.is_sensitive_path(&file) {
            return Err(format!(
                "security: access denied for sensitive file '{}'",
                file.display()
            ));
        }
        let meta = std::fs::metadata(&file)
            .map_err(|e| format!("cannot stat '{}': {e}", file.display()))?;
        if !meta.is_file() {
            return Err(format!("not a file: {}", file.display()));
        }
        if meta.len() > policy.max_file_bytes {
            return Err(format!(
                "file exceeds max_file_bytes ({} bytes)",
                policy.max_file_bytes
            ));
        }
        let raw =
            std::fs::read(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let path_str = display_path(&file);
        let member_filter = arg_str(args, "member")
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let offset_lines = arg_u64(args, "offset_lines", 0) as usize;
        let max_lines = arg_u64(args, "max_lines", 120).clamp(1, 500) as usize;
        let max_chars = arg_u64(args, "max_chars", 16_000).clamp(128, 65_536) as usize;
        let json_paths = parse_json_paths_arg(args, "json_paths")?;
        let json_proj = json_paths.as_deref().map(JsonProjection::new).transpose()?;

        let claimed = policy.adapters_enabled
            && (self.registry.may_claim_for_path(&path_str)
                || (self.registry.has_magic_claimants() && self.registry.claims_magic(&raw)));

        let mut redacted_count = 0usize;
        let mut docs_json = String::from("[");
        let mut first = true;
        let mut stream_total_chars = 0usize;

        let mut emit_unit = |doc_name: String, bytes: Vec<u8>| -> bool {
            if let Some(ref mf) = member_filter
                && !doc_name.to_ascii_lowercase().contains(mf)
            {
                return true;
            }
            let (total_lines, start, end, joined, projected_truncated) = if let Some(ref proj) =
                json_proj
                && is_json_or_ndjson_path(Path::new(&doc_name))
            {
                let is_ndjson = is_ndjson_path(Path::new(&doc_name));
                let mut out_lines: Vec<String> = Vec::new();
                let mut total_proj = 0usize;
                let _ = proj.project_bytes_each_with_prefilter(
                    &bytes,
                    is_ndjson,
                    None,
                    true,
                    false,
                    |ln, line_bytes| {
                        let s = String::from_utf8_lossy(line_bytes);
                        let clean = s.trim_end_matches(['\r', '\n']);
                        if !clean.is_empty() {
                            if total_proj >= offset_lines && out_lines.len() < max_lines {
                                out_lines.push(format!("{ln}: {clean}"));
                            }
                            total_proj += 1;
                        }
                        out_lines.len() < max_lines || total_proj <= offset_lines + max_lines
                    },
                );
                let start = offset_lines.min(total_proj);
                let end = start + out_lines.len();
                (total_proj, start, end, out_lines.join("\n"), false)
            } else {
                let text_lossy = String::from_utf8_lossy(&bytes);
                let lines: Vec<&str> = text_lossy.lines().collect();
                let total_lines = lines.len();
                let start = offset_lines.min(total_lines);
                let end = (start + max_lines).min(total_lines);
                (total_lines, start, end, lines[start..end].join("\n"), false)
            };
            let truncated_chars = joined.chars().count() > max_chars || projected_truncated;
            let clipped: String = joined.chars().take(max_chars).collect();
            let (safe_text, r) = policy.redact_text(&clipped);
            redacted_count += r;
            stream_total_chars = stream_total_chars.saturating_add(safe_text.len());
            if !first {
                docs_json.push(',');
            }
            first = false;
            docs_json.push_str(&format!(
                "{{\"name\":\"{}\",\"totalLines\":{},\"offsetLines\":{},\"returnedLines\":{},\"truncated\":{},\"text\":\"{}\"}}",
                escape_json_string(&doc_name),
                total_lines,
                start,
                end.saturating_sub(start),
                end < total_lines || truncated_chars,
                escape_json_string(&safe_text)
            ));
            // Allow early stop once streaming plain member filter is unnecessary or single-file budget exhausted.
            member_filter.is_some() || stream_total_chars < max_chars.saturating_mul(8)
        };

        if claimed {
            let mut any_emitted = false;
            let mut raw_fallback: Option<Vec<u8>> = None;
            let mut cb = |d: Found| -> bool {
                if d.via == "raw" && d.path == path_str {
                    if !is_likely_binary(&d.bytes) {
                        raw_fallback = Some(d.bytes);
                    }
                    return true;
                }
                any_emitted = true;
                emit_unit(d.path, d.bytes)
            };
            rgx_core::process_each(&self.registry, &path_str, &raw, 0, &Ctx::default(), &mut cb);
            if !any_emitted {
                match raw_fallback {
                    Some(bytes) => {
                        let _ = emit_unit(path_str.clone(), bytes);
                    }
                    None if is_likely_binary(&raw) => {
                        return Err(format!("adapter claimed '{path_str}' but rendered no text"));
                    }
                    None => {
                        let _ = emit_unit(path_str.clone(), raw);
                    }
                }
            }
        } else if is_likely_binary(&raw) {
            return Err(format!(
                "binary file cannot be extracted as text: {path_str}"
            ));
        } else {
            let _ = emit_unit(path_str.clone(), raw);
        }
        docs_json.push(']');

        let out = format!(
            "{{\"tool\":\"rgx_extract\",\"path\":\"{}\",\"adapterClaimed\":{},\"redactedCount\":{},\"documents\":{}}}",
            escape_json_string(&path_str),
            claimed,
            redacted_count,
            docs_json
        );
        Ok((out, redacted_count))
    }

    fn tool_rgy_files(
        &self,
        args: Option<TapeValue<'_, '_>>,
        req_cancel: &RequestCancel,
    ) -> DispatchOutcome {
        match self.tool_rgy_files_inner(args, req_cancel) {
            Ok((text, r)) => {
                if req_cancel.is_cancelled() {
                    DispatchOutcome::Cancelled
                } else {
                    DispatchOutcome::Ok(text, r)
                }
            }
            Err(e) if req_cancel.is_cancelled() => {
                let _ = e;
                DispatchOutcome::Cancelled
            }
            Err(e) => DispatchOutcome::Err(e),
        }
    }

    fn tool_rgy_files_inner(
        &self,
        args: Option<TapeValue<'_, '_>>,
        req_cancel: &RequestCancel,
    ) -> Result<(String, usize), String> {
        let policy = self.policy_snapshot();
        reject_unknown_args("rgy_files", args, RGY_FILES_ALLOWED_ARGS)?;
        let raw_query = arg_str(args, "query").unwrap_or("").trim();
        let pattern_arg = arg_str(args, "pattern")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let query = if !raw_query.is_empty() {
            raw_query
        } else {
            pattern_arg.unwrap_or("")
        };
        let path_arg = arg_str(args, "path").or_else(|| arg_str(args, "root"));
        let target = policy.resolve_confined_path(path_arg)?;
        let limit = arg_u64(args, "limit", 50).clamp(1, 500) as usize;
        let respect_gitignore = arg_bool(args, "respect_gitignore", true);
        let refresh = arg_bool(args, "refresh", false);
        let profile_arg = arg_str(args, "exclude_profile").unwrap_or("dev");
        let profile = ExclusionProfile::parse(profile_arg).unwrap_or(ExclusionProfile::Dev);
        let excludes = parse_exclude_args(args)?;
        let glob_pat = arg_str(args, "glob")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let exts = parse_ext_or_type_list(args);

        let root_str = display_path(&target);
        let began = Instant::now();
        let timeout = Duration::from_millis(policy.timeout_ms);
        let need_metadata = query_needs_metadata(query);
        let alts = Alternatives::parse(query, "")?;

        let built = self.get_or_build_files_live_watched(
            &target,
            respect_gitignore,
            profile,
            &excludes,
            need_metadata,
            refresh,
            &began,
            timeout,
            req_cancel,
        )?;

        let mut all_warnings: Vec<String> = alts.warnings.clone();
        all_warnings.extend(built.warnings);

        let mut hits_json = String::from("[");
        let mut emitted = 0usize;
        let mut timed_out = built.timed_out;
        let mut partial = built.partial || timed_out;

        if let Some((live_root, live)) = built.live {
            let subtree_prefix = target
                .strip_prefix(&live_root)
                .ok()
                .map(display_path)
                .map(|s| s.replace('\\', "/").trim_matches('/').to_string())
                .filter(|s| !s.is_empty());
            let exclude_scope = if !excludes.is_empty() && live_root != target {
                WalkOptions {
                    excludes: compile_exclude_patterns(&excludes),
                    ..WalkOptions::default()
                }
                .root_ignore_scope()
            } else {
                None
            };

            let searcher = Searcher {
                live: live.as_ref(),
            };
            let post_pattern = (!raw_query.is_empty()).then_some(pattern_arg).flatten();
            let has_post_filter = glob_pat.is_some()
                || !exts.is_empty()
                || post_pattern.is_some()
                || subtree_prefix.is_some()
                || exclude_scope.is_some();
            let ask_limit = if has_post_filter {
                live.base.n.max(limit)
            } else {
                limit.saturating_mul(2).max(limit)
            };
            let hits = searcher.search_alternatives(&alts.alts, ask_limit);

            let mut buf = Vec::new();
            hits_json.reserve(hits.len().min(limit).saturating_mul(128));
            let mut canon_dirs: HashMap<PathBuf, bool> = HashMap::new();
            for (idx, h) in hits.iter().enumerate() {
                if idx & 0xFF == 0 {
                    if req_cancel.is_cancelled() {
                        return Err(String::from("cancelled"));
                    }
                    if began.elapsed() >= timeout {
                        timed_out = true;
                        partial = true;
                        break;
                    }
                }
                if emitted >= limit {
                    break;
                }
                let rel = match &h.over {
                    Some(p) => rgy_engine::console::spell(p),
                    None => {
                        searcher.live.base.path(h.idx as usize, &mut buf);
                        rgy_engine::console::spell(&buf)
                    }
                };
                let rel_norm = rel.replace('\\', "/");
                let rel_from_live = rel_norm.trim_start_matches('/');
                let rel_clean = if let Some(ref prefix) = subtree_prefix {
                    if let Some(rest) = rel_from_live.strip_prefix(prefix.as_str()) {
                        if let Some(after_slash) = rest.strip_prefix('/') {
                            after_slash
                        } else {
                            continue;
                        }
                    } else {
                        continue;
                    }
                } else {
                    rel_from_live
                };
                if rel_clean.is_empty() {
                    continue;
                }
                let is_dir = match &h.over {
                    Some(path) => live
                        .over
                        .get(path.as_slice())
                        .is_some_and(|o| o.kind & 3 == KIND_DIR),
                    None => live.base.kind()[h.idx as usize] & 3 == KIND_DIR,
                };
                if let Some(ref scope) = exclude_scope
                    && scope.is_ignored(rel_clean.as_bytes(), is_dir)
                {
                    continue;
                }
                let full = target.join(rel_clean);
                if !exts.is_empty() {
                    let ext_ok = full
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| exts.iter().any(|wanted| wanted.eq_ignore_ascii_case(e)));
                    if !ext_ok {
                        continue;
                    }
                }
                if let Some(pat) = glob_pat
                    && !glob_matches(pat, rel_clean)
                    && !full
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| glob_matches(pat, n))
                {
                    continue;
                }
                if let Some(pat) = post_pattern {
                    let base = full
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(rel_clean);
                    if !rel_clean
                        .to_ascii_lowercase()
                        .contains(&pat.to_ascii_lowercase())
                        && !glob_matches(pat, rel_clean)
                        && !glob_matches(pat, base)
                    {
                        continue;
                    }
                }
                if policy.is_sensitive_path(&full) {
                    continue;
                }
                let is_link = match &h.over {
                    Some(path) => live
                        .over
                        .get(path.as_slice())
                        .is_some_and(|o| o.kind & 3 == 2),
                    None => live.base.kind()[h.idx as usize] & 3 == 2,
                };
                let safe = if is_link {
                    policy.is_confined_and_safe(&full)
                } else if let Some(parent) = full.parent() {
                    if let Some(&ok) = canon_dirs.get(parent) {
                        ok
                    } else {
                        let ok = policy.is_confined_and_safe(parent);
                        canon_dirs.insert(parent.to_path_buf(), ok);
                        ok
                    }
                } else {
                    policy.is_confined_and_safe(&full)
                };
                if !safe {
                    continue;
                }
                if emitted > 0 {
                    hits_json.push(',');
                }
                emitted += 1;
                hits_json.push_str("{\"path\":");
                push_quoted_json(&mut hits_json, &display_path(&full));
                hits_json.push_str(",\"rel\":");
                push_quoted_json(&mut hits_json, rel_clean);
                let _ = write!(hits_json, ",\"isDir\":{is_dir}}}");
            }
        }
        hits_json.push(']');

        let mut warn_json = String::from("[");
        for (i, w) in all_warnings.iter().enumerate() {
            if i > 0 {
                warn_json.push(',');
            }
            push_quoted_json(&mut warn_json, w);
        }
        warn_json.push(']');

        let mut extra_fields = String::new();
        let _ = write!(
            extra_fields,
            ",\"timedOut\":{timed_out},\"partial\":{partial}"
        );
        if let Some(ref ld) = built.last_dir {
            extra_fields.push_str(",\"lastDir\":");
            push_quoted_json(&mut extra_fields, ld);
        }
        if let Some(ref sfs) = built.slow_fs {
            extra_fields.push_str(",\"slowFs\":");
            push_quoted_json(&mut extra_fields, sfs);
        }

        let mut out = String::with_capacity(
            hits_json.len()
                + warn_json.len()
                + root_str.len()
                + query.len()
                + extra_fields.len()
                + 96,
        );
        out.push_str("{\"tool\":\"rgy_files\",\"root\":");
        push_quoted_json(&mut out, &root_str);
        out.push_str(",\"query\":");
        push_quoted_json(&mut out, query);
        let _ = write!(
            out,
            ",\"total\":{emitted}{extra_fields},\"warnings\":{warn_json},\"hits\":{hits_json}}}"
        );
        Ok((out, 0))
    }

    fn tool_rgy_retrieve(
        &self,
        args: Option<TapeValue<'_, '_>>,
    ) -> Result<(String, usize), String> {
        let policy = self.policy_snapshot();
        let base_opts = self.base_opts.read().unwrap().clone();
        let query =
            arg_str(args, "query").ok_or_else(|| String::from("rgy_retrieve requires 'query'"))?;
        if query.trim().is_empty() {
            return Err(String::from("rgy_retrieve requires a non-empty 'query'"));
        }
        let mode_str = arg_str(args, "mode").unwrap_or("hybrid");
        let mode = match mode_str {
            "hybrid" => rgy_cli::Mode::Hybrid,
            "exact" => rgy_cli::Mode::Exact,
            "semantic" => rgy_cli::Mode::Semantic,
            "lexical" => rgy_cli::Mode::Lexical,
            other => {
                return Err(format!(
                    "unknown retrieval mode '{other}'; expected hybrid|exact|semantic|lexical"
                ));
            }
        };
        let lang_order = arg_str(args, "lang_order")
            .map(str::to_string)
            .or_else(|| base_opts.lang_order.clone());
        let rerank = arg_bool(args, "rerank", false);
        let limit = arg_u64(args, "limit", 20).clamp(1, 100) as usize;

        let tv_key = base_opts
            .tv_dir
            .as_deref()
            .map(str::to_string)
            .or_else(|| {
                self.default_tv_store
                    .as_ref()
                    .map(|p| p.display().to_string())
            })
            .unwrap_or_default();
        let cache_key = format!(
            "{mode_str}|{rerank}|{}|{tv_key}",
            lang_order.as_deref().unwrap_or("")
        );
        let mut opts = base_opts;
        opts.mode = mode;
        opts.rerank = rerank;
        opts.lang_order = lang_order.clone();
        opts.root = display_path(&policy.allowed_roots[0]);
        if opts.tv_dir.is_none()
            && let Some(ref tv_path) = self.default_tv_store
        {
            opts.tv_dir = Some(tv_path.display().to_string());
        }

        let ask_limit = limit.saturating_mul(2).max(limit);
        let hits = self
            .retrieval
            .query(cache_key, opts, query.to_string(), ask_limit)?;

        let mut redacted_count = 0usize;
        let mut hits_json = String::from("[");
        let mut emitted = 0usize;
        for h in &hits {
            if emitted >= limit {
                break;
            }
            let path_text = String::from_utf8_lossy(&h.path);
            let p = Path::new(path_text.as_ref());
            if !policy.is_confined_and_safe(p) {
                continue;
            }
            let (safe_section, r) = policy.redact_text(&h.section);
            redacted_count += r;
            if emitted > 0 {
                hits_json.push(',');
            }
            emitted += 1;
            hits_json.push_str(&format!(
                "{{\"id\":{},\"path\":\"{}\",\"ordinal\":{},\"startByte\":{},\"endByte\":{},\"score\":{:.4},\"lexical\":{:.4},\"semantic\":{:.4},\"exact\":{:.4},\"rerank\":{:.4},\"langBoost\":{:.4},\"lang\":\"{}\",\"section\":\"{}\",\"stale\":{}}}",
                h.id,
                escape_json_string(&path_text),
                h.ordinal,
                h.start_byte,
                h.end_byte,
                (h.score_q16 as f64) / 65536.0,
                (h.lexical_q16 as f64) / 65536.0,
                (h.dense_q16 as f64) / 65536.0,
                (h.exact_q16 as f64) / 65536.0,
                (h.rerank_q16 as f64) / 65536.0,
                (h.lang_boost_q16 as f64) / 65536.0,
                escape_json_string(&h.lang),
                escape_json_string(&safe_section),
                h.stale
            ));
        }
        hits_json.push(']');

        let out = format!(
            "{{\"tool\":\"rgy_retrieve\",\"mode\":\"{}\",\"langOrder\":\"{}\",\"total\":{},\"redactedCount\":{},\"hits\":{}}}",
            escape_json_string(mode_str),
            escape_json_string(lang_order.as_deref().unwrap_or("auto")),
            emitted,
            redacted_count,
            hits_json
        );
        Ok((out, redacted_count))
    }

    fn tool_rgy_status(&self) -> Result<String, String> {
        let policy = self.policy_snapshot();
        let mut status_opts = self.base_opts.read().unwrap().clone();
        status_opts.root = display_path(&policy.allowed_roots[0]);
        let report = crate::commands::status_report(&status_opts)?;
        let report_json = rgy_cli::to_json_string(&rgy_cli::render_status_json(&report));
        let artifacts_stats = self.artifacts.lock().unwrap().stats_json();
        Ok(format!(
            "{{\"tool\":\"rgy_status\",\"server\":\"{}\",\"version\":\"{}\",\"profile\":\"{}\",\"security\":{},\"artifacts\":{},\"index\":{},\"embeddedRgxAdapters\":{}}}",
            escape_json_string(SERVER_NAME),
            escape_json_string(SERVER_VERSION),
            escape_json_string(&self.profile),
            self.security_summary_json(),
            artifacts_stats,
            report_json,
            self.adapters_summary_json()
        ))
    }

    fn tool_rgy_policy(&self, args: Option<TapeValue<'_, '_>>) -> Result<String, String> {
        let action = arg_str(args, "action").unwrap_or("get");
        match action {
            "get" => Ok(format!(
                "{{\"ok\":true,\"action\":\"get\",\"security\":{}}}",
                self.security_summary_json()
            )),
            "set" => {
                {
                    let mut policy = self.policy.write().unwrap();
                    if policy.lock_config {
                        return Err(String::from(
                            "blocked by --mcp-lock-config: runtime policy mutations are disabled",
                        ));
                    }
                    if let Some(t) = args
                        .and_then(|v| v.get("timeout_ms"))
                        .and_then(|v| v.as_u64())
                    {
                        policy.timeout_ms = t.clamp(
                            crate::mcp_security::MIN_TIMEOUT_MS,
                            crate::mcp_security::MAX_TIMEOUT_MS,
                        );
                    }
                    if let Some(ae) = args
                        .and_then(|v| v.get("adapters_enabled"))
                        .and_then(|v| v.as_bool())
                    {
                        policy.adapters_enabled = ae;
                    }
                }
                if let Some(inline) = args
                    .and_then(|v| v.get("max_inline_bytes"))
                    .and_then(|v| v.as_u64())
                {
                    self.artifacts
                        .lock()
                        .unwrap()
                        .set_max_inline_bytes(inline as usize);
                }
                if let Some(lo) = arg_str(args, "default_lang_order") {
                    self.base_opts.write().unwrap().lang_order = if lo.trim().is_empty() {
                        None
                    } else {
                        Some(lo.to_string())
                    };
                    self.retrieval.clear_sessions();
                }
                Ok(format!(
                    "{{\"ok\":true,\"action\":\"set\",\"security\":{}}}",
                    self.security_summary_json()
                ))
            }
            other => Err(format!(
                "unknown rgy_policy action '{other}'; expected get|set"
            )),
        }
    }

    fn tool_artifact_query(&self, args: Option<TapeValue<'_, '_>>) -> Result<String, String> {
        reject_unknown_args("artifact_query", args, ARTIFACT_QUERY_ALLOWED_ARGS)?;
        let id = arg_str(args, "id");
        let mode = match arg_str(args, "mode") {
            Some(m) => m,
            None if id.is_some() => "stats",
            None => "list",
        };
        let target_id = match id {
            Some(v) => v,
            None if mode == "list" => "",
            None => {
                return Err(String::from(
                    "artifact_query requires 'id' unless mode='list'",
                ));
            }
        };
        let path = arg_str(args, "path");
        let offset = arg_opt_usize(args, "offset")
            .or_else(|| arg_opt_usize(args, "sliceStart"))
            .unwrap_or(0);
        let limit = arg_opt_usize(args, "limit")
            .or_else(|| {
                arg_opt_usize(args, "sliceEnd").map(|end| end.saturating_sub(offset).max(1))
            })
            .unwrap_or(20);
        let query = arg_str(args, "query");
        let is_regex = arg_bool(args, "regex", false);
        let case_insensitive = arg_bool(args, "case_insensitive", false);
        self.artifacts.lock().unwrap().query(
            target_id,
            mode,
            path,
            offset,
            limit,
            query,
            is_regex,
            case_insensitive,
        )
    }

    fn tool_search(&self, args: Option<TapeValue<'_, '_>>) -> Result<String, String> {
        let query = arg_str(args, "query").unwrap_or("");
        let top_k = arg_u64(args, "top_k", 6) as usize;
        let include_schema = arg_bool(args, "include_schema", false);
        Ok(self.tool_index.search(query, top_k, include_schema))
    }

    // -------------------------------------------------------------------------
    // Security / Adapter summary builders & helpers
    // -------------------------------------------------------------------------

    fn inspect_file_confined(
        &self,
        policy: &SecurityPolicy,
        raw_path: Option<&str>,
        action: &str,
    ) -> Result<ConfinedFileUnits, String> {
        let path = raw_path.ok_or_else(|| format!("{action} requires 'path'"))?;
        let file = policy.resolve_confined_path(Some(path))?;
        if policy.is_sensitive_path(&file) {
            return Err(format!(
                "security: access denied for sensitive file '{}'",
                file.display()
            ));
        }
        let meta = std::fs::metadata(&file)
            .map_err(|e| format!("cannot stat '{}': {e}", file.display()))?;
        if !meta.is_file() {
            return Err(format!("not a file: {}", file.display()));
        }
        if meta.len() > policy.max_file_bytes {
            return Err(format!(
                "file exceeds max_file_bytes ({} bytes): {}",
                policy.max_file_bytes,
                file.display()
            ));
        }
        let data =
            std::fs::read(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let path_str = display_path(&file);
        if !policy.adapters_enabled {
            let facts = filter::facts_with(&path_str, "raw", &[]);
            let units = vec![Found {
                path: path_str.clone(),
                bytes: data.clone(),
                via: "raw",
            }];
            return Ok(ConfinedFileUnits {
                path_str,
                data,
                units,
                facts,
                fell_through_raw: true,
            });
        }

        let collector = Arc::new(McpFactsCollector::default());
        let ctx = Ctx {
            max_depth: 4,
            max_members: 4096,
            max_file_size: policy.max_file_bytes as usize,
            filter: None,
            facts_sink: Some(Arc::clone(&collector) as Arc<dyn FactsSink>),
        };
        let mut units = Vec::new();
        let fell_through_raw =
            rgx_core::process(&self.registry, &path_str, &data, 0, &ctx, &mut units);
        let mut facts = collector.take();
        if facts.is_empty() {
            let (format_name, extra) = crate::rgx_cmd::claimed_by(&self.registry, &path_str, &data);
            facts = filter::facts_with(&path_str, format_name, &extra);
        }
        Ok(ConfinedFileUnits {
            path_str,
            data,
            units,
            facts,
            fell_through_raw,
        })
    }

    fn has_extract_cache_entry(
        &self,
        file_path: &Path,
        use_adapters: bool,
        filter_expr: Option<&Filter>,
    ) -> bool {
        if !use_adapters || filter_expr.is_some() {
            return false;
        }
        if self.extract_cache.lock().unwrap().is_empty() {
            return false;
        }
        let Ok(fmeta) = std::fs::metadata(file_path) else {
            return false;
        };
        let mtime_nanos = fmeta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let cache_key = ExtractCacheKey {
            path: file_path.to_path_buf(),
            len: fmeta.len(),
            mtime_nanos,
        };
        self.extract_cache.lock().unwrap().peek_contains(&cache_key)
    }

    #[allow(clippy::too_many_arguments)]
    fn get_or_build_files_live_watched(
        &self,
        target: &Path,
        respect_gitignore: bool,
        profile: ExclusionProfile,
        excludes: &[String],
        need_metadata: bool,
        refresh: bool,
        began: &Instant,
        timeout: Duration,
        req_cancel: &RequestCancel,
    ) -> Result<BuiltFilesLive, String> {
        let root_str = display_path(target);
        let slow_fs = detect_slow_fs_for_path(target);
        let mut warnings = Vec::new();
        if let Some(ref fs) = slow_fs {
            warnings.push(slow_fs_warning(fs));
        }

        let dir_mtime_nanos = dir_mtime_nanos_of(target);
        if !refresh {
            let cached = self.files_cache.lock().unwrap().find_covering_live(
                target,
                respect_gitignore,
                profile,
                excludes,
                need_metadata,
            );
            if let Some((live_root, live)) = cached {
                return Ok(BuiltFilesLive {
                    live: Some((live_root, live)),
                    timed_out: false,
                    partial: false,
                    last_dir: None,
                    slow_fs,
                    warnings,
                });
            }
        }

        let remaining = timeout.saturating_sub(began.elapsed());
        if remaining.is_zero() {
            return Ok(BuiltFilesLive {
                live: None,
                timed_out: true,
                partial: true,
                last_dir: Some(root_str),
                slow_fs,
                warnings,
            });
        }

        let compiled_excludes = compile_exclude_patterns(excludes);
        let max_dir_entries = if slow_fs.is_some() {
            SLOW_FS_MAX_DIR_ENTRIES
        } else {
            FAST_FS_MAX_DIR_ENTRIES
        };
        let last_dir_slot = Arc::new(Mutex::new(Some(root_str.clone())));
        let warnings_slot = Arc::new(Mutex::new(Vec::<String>::new()));
        let partial_listings = Arc::new(Mutex::new(Vec::<Listing>::new()));
        let dir_mtimes_slot = Arc::new(Mutex::new(vec![(target.to_path_buf(), dir_mtime_nanos)]));
        let max_tracked_dirs = if slow_fs.is_some() { 8 } else { 64 };

        let root_buf = target.to_path_buf();
        let root_bytes = root_str.as_bytes().to_vec();
        let slow_flag = slow_fs.is_some();
        let last_dir_w = Arc::clone(&last_dir_slot);
        let warnings_w = Arc::clone(&warnings_slot);
        let partial_w = Arc::clone(&partial_listings);
        let mtimes_w = Arc::clone(&dir_mtimes_slot);

        let wd = run_with_watchdog(remaining, req_cancel, move |walk_cancel| {
            if need_metadata {
                let threads = if slow_flag { 1 } else { 2 };
                let source = source_for_with(
                    root_bytes.clone(),
                    threads,
                    WalkOptions {
                        gitignore: respect_gitignore,
                        profile,
                        excludes: compiled_excludes,
                        ..WalkOptions::default()
                    },
                );
                let listings = source
                    .enumerate_with_cancel(&walk_cancel)
                    .map_err(|_| String::from("walk cancelled"))?;
                Ok((listings, false))
            } else {
                walk_listings_fast(
                    &root_buf,
                    respect_gitignore,
                    profile,
                    &compiled_excludes,
                    max_dir_entries,
                    max_tracked_dirs,
                    &walk_cancel,
                    &last_dir_w,
                    &warnings_w,
                    &partial_w,
                    &mtimes_w,
                )
            }
        });

        if let Ok(mut w) = warnings_slot.lock() {
            warnings.append(&mut *w);
        }

        match wd {
            WatchdogOutcome::Cancelled => Err(String::from("cancelled")),
            WatchdogOutcome::Busy => {
                warnings.push(String::from(
                    "walk worker limit reached due to prior blocked filesystem calls; returning immediately",
                ));
                Ok(BuiltFilesLive {
                    live: None,
                    timed_out: true,
                    partial: true,
                    last_dir: Some(root_str),
                    slow_fs,
                    warnings,
                })
            }
            WatchdogOutcome::TimedOut => {
                let last_dir = last_dir_slot.lock().ok().and_then(|g| g.clone());
                warnings.push(format!(
                    "directory walk timed out after {}ms{} — narrow 'path', add 'exclude' globs, or use a 'tv_store'",
                    timeout.as_millis(),
                    last_dir
                        .as_deref()
                        .map(|d| format!(" (lastDir: {d})"))
                        .unwrap_or_default()
                ));
                let partial_live = partial_listings
                    .lock()
                    .ok()
                    .filter(|ls| !ls.is_empty())
                    .map(|mut ls| {
                        let owned = std::mem::take(&mut *ls);
                        let idx = Index::build_with_rules(
                            owned,
                            0,
                            crate::now_secs(),
                            root_str.as_bytes(),
                            &Rules::default(),
                        );
                        (
                            target.to_path_buf(),
                            Arc::new(rgy_name_core::live::Live::with_root(
                                idx,
                                root_str.as_bytes(),
                            )),
                        )
                    });
                Ok(BuiltFilesLive {
                    live: partial_live,
                    timed_out: true,
                    partial: true,
                    last_dir,
                    slow_fs,
                    warnings,
                })
            }
            WatchdogOutcome::Done(Ok((listings, hit_guard))) => {
                let idx = Index::build_with_rules(
                    listings,
                    0,
                    crate::now_secs(),
                    root_str.as_bytes(),
                    &Rules::default(),
                );
                let live = Arc::new(rgy_name_core::live::Live::with_root(
                    idx,
                    root_str.as_bytes(),
                ));
                if !hit_guard {
                    let tracked = dir_mtimes_slot
                        .lock()
                        .map(|mut g| std::mem::take(&mut *g))
                        .unwrap_or_else(|_| vec![(target.to_path_buf(), dir_mtime_nanos)]);
                    self.files_cache.lock().unwrap().insert_live(
                        target.to_path_buf(),
                        respect_gitignore,
                        profile,
                        excludes.to_vec(),
                        need_metadata,
                        tracked,
                        Arc::clone(&live),
                    );
                }
                Ok(BuiltFilesLive {
                    live: Some((target.to_path_buf(), live)),
                    timed_out: false,
                    partial: hit_guard,
                    last_dir: if hit_guard {
                        last_dir_slot.lock().ok().and_then(|g| g.clone())
                    } else {
                        None
                    },
                    slow_fs,
                    warnings,
                })
            }
            WatchdogOutcome::Done(Err(e)) => Err(e),
        }
    }

    fn resolve_search_targets(
        &self,
        policy: &SecurityPolicy,
        args: Option<TapeValue<'_, '_>>,
    ) -> Result<Vec<PathBuf>, String> {
        let mut out: Vec<PathBuf> = Vec::new();
        let single = arg_str(args, "path")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let has_multi = args.and_then(|v| v.get("paths")).is_some();

        if let Some(raw) = single {
            match policy.resolve_confined_path(Some(raw)) {
                Ok(p) => out.push(p),
                Err(e) if raw.contains('|') => {
                    return Err(format!(
                        "{e} (hint: pass multiple targets via 'paths': [\"...\", \"...\"])"
                    ));
                }
                Err(e) => return Err(e),
            }
        }
        if has_multi {
            for raw in arg_str_array(args, "paths")? {
                let p = policy.resolve_confined_path(Some(raw))?;
                if !out.iter().any(|existing| existing == &p) {
                    out.push(p);
                }
            }
        }
        if out.is_empty() {
            out.push(policy.resolve_confined_path(None)?);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_multi_candidates_watched(
        &self,
        policy: &SecurityPolicy,
        targets: &[PathBuf],
        respect_gitignore: bool,
        excludes: &[String],
        glob_pat: Option<&str>,
        exts: &[String],
        began: &Instant,
        timeout: Duration,
        req_cancel: &RequestCancel,
    ) -> Result<WatchedFilesResult, String> {
        let mut all_files: Vec<PathBuf> = Vec::new();
        let mut timed_out = false;
        let mut partial = false;
        let mut last_dir: Option<String> = None;
        let mut slow_fs: Option<String> = None;
        let mut warnings: Vec<String> = Vec::new();
        let cap = policy.max_files_scanned;

        for target in targets {
            if req_cancel.is_cancelled() {
                return Err(String::from("cancelled"));
            }
            if all_files.len() >= cap {
                partial = true;
                break;
            }
            if began.elapsed() >= timeout {
                timed_out = true;
                partial = true;
                if last_dir.is_none() {
                    last_dir = Some(display_path(target));
                }
                break;
            }
            let meta = std::fs::metadata(target)
                .map_err(|e| format!("cannot stat '{}': {e}", target.display()))?;
            if meta.is_file() {
                if policy.is_sensitive_path(target) {
                    return Err(format!(
                        "security: access denied for sensitive file '{}'",
                        target.display()
                    ));
                }
                if !all_files.iter().any(|p| p == target) {
                    all_files.push(target.clone());
                }
                continue;
            }
            if !meta.is_dir() {
                return Err(format!(
                    "not a regular file or directory: {}",
                    target.display()
                ));
            }
            let remaining = cap.saturating_sub(all_files.len());
            let dir_res = self.collect_confined_files_watched(
                target,
                policy,
                respect_gitignore,
                ExclusionProfile::Dev,
                excludes,
                glob_pat,
                exts,
                remaining,
                began,
                timeout,
                req_cancel,
            )?;
            timed_out |= dir_res.timed_out;
            partial |= dir_res.partial;
            if dir_res.last_dir.is_some() {
                last_dir = dir_res.last_dir;
            }
            if slow_fs.is_none() && dir_res.slow_fs.is_some() {
                slow_fs = dir_res.slow_fs;
            }
            for w in dir_res.warnings {
                if !warnings.contains(&w) {
                    warnings.push(w);
                }
            }
            if targets.len() == 1 {
                all_files = dir_res.files;
            } else {
                for f in dir_res.files {
                    if !all_files.iter().any(|p| p == &f) {
                        all_files.push(f);
                    }
                }
            }
            if timed_out {
                break;
            }
        }
        if targets.len() > 1 {
            all_files.sort();
            all_files.truncate(cap);
        }
        Ok(WatchedFilesResult {
            files: all_files,
            timed_out,
            partial,
            last_dir,
            slow_fs,
            warnings,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_confined_files_watched(
        &self,
        dir: &Path,
        policy: &SecurityPolicy,
        respect_gitignore: bool,
        profile: ExclusionProfile,
        excludes: &[String],
        glob_pat: Option<&str>,
        exts: &[String],
        cap: usize,
        began: &Instant,
        timeout: Duration,
        req_cancel: &RequestCancel,
    ) -> Result<WatchedFilesResult, String> {
        let slow_fs = detect_slow_fs_for_path(dir);
        let mut warnings = Vec::new();
        if let Some(ref fs) = slow_fs {
            warnings.push(slow_fs_warning(fs));
        }

        let dir_mtime = dir_mtime_nanos_of(dir);
        let cached = self.files_cache.lock().unwrap().find_covering_files_source(
            dir,
            respect_gitignore,
            profile,
            excludes,
        );
        if let Some(src) = cached {
            let mut timed_out = false;
            let files = match src {
                CachedFilesSource::Live { root, live } => collect_confined_files_from_live_subtree(
                    dir,
                    &root,
                    &live,
                    policy,
                    excludes,
                    glob_pat,
                    exts,
                    cap,
                    began,
                    timeout,
                    req_cancel,
                    &mut timed_out,
                )?,
                CachedFilesSource::FileList { root, files } => filter_cached_file_list(
                    dir,
                    &root,
                    &files,
                    policy,
                    excludes,
                    glob_pat,
                    exts,
                    cap,
                    began,
                    timeout,
                    req_cancel,
                    &mut timed_out,
                )?,
            };
            return Ok(WatchedFilesResult {
                files,
                timed_out,
                partial: timed_out,
                last_dir: if timed_out {
                    Some(display_path(dir))
                } else {
                    None
                },
                slow_fs,
                warnings,
            });
        }

        let remaining = timeout.saturating_sub(began.elapsed());
        if remaining.is_zero() {
            return Ok(WatchedFilesResult {
                files: Vec::new(),
                timed_out: true,
                partial: true,
                last_dir: Some(display_path(dir)),
                slow_fs,
                warnings,
            });
        }

        let max_dir_entries = if slow_fs.is_some() {
            SLOW_FS_MAX_DIR_ENTRIES
        } else {
            FAST_FS_MAX_DIR_ENTRIES
        };
        let max_tracked_dirs = if slow_fs.is_some() { 8 } else { 64 };
        let compiled_excludes = compile_exclude_patterns(excludes);
        let accum = Arc::new(Mutex::new(WalkFilesAccum {
            files: Vec::new(),
            last_dir: Some(display_path(dir)),
            warnings: Vec::new(),
            dir_mtimes: vec![(dir.to_path_buf(), dir_mtime)],
            hit_guard: false,
            hit_cap: false,
        }));

        let dir_owned = dir.to_path_buf();
        let policy_owned = policy.clone();
        let glob_owned = glob_pat.map(str::to_string);
        let exts_owned = exts.to_vec();
        let accum_w = Arc::clone(&accum);

        let wd = run_with_watchdog(remaining, req_cancel, move |walk_cancel| {
            walk_confined_files_direct(
                &dir_owned,
                &policy_owned,
                respect_gitignore,
                profile,
                &compiled_excludes,
                glob_owned.as_deref(),
                &exts_owned,
                cap,
                max_dir_entries,
                max_tracked_dirs,
                &walk_cancel,
                &accum_w,
            );
            Ok(())
        });

        let mut acc = accum.lock().unwrap();
        let mut files = std::mem::take(&mut acc.files);
        let last_dir = acc.last_dir.clone();
        let tracked_mtimes = std::mem::take(&mut acc.dir_mtimes);
        let hit_guard = acc.hit_guard;
        let hit_cap = acc.hit_cap;
        warnings.append(&mut acc.warnings);
        drop(acc);

        match wd {
            WatchdogOutcome::Cancelled => Err(String::from("cancelled")),
            WatchdogOutcome::Busy => {
                warnings.push(String::from(
                    "walk worker limit reached due to prior blocked filesystem calls; returning immediately",
                ));
                Ok(WatchedFilesResult {
                    files,
                    timed_out: true,
                    partial: true,
                    last_dir: last_dir.or_else(|| Some(display_path(dir))),
                    slow_fs,
                    warnings,
                })
            }
            WatchdogOutcome::TimedOut => {
                files.sort();
                warnings.push(format!(
                    "directory walk timed out after {}ms{} — returning {} partial files; narrow 'path', add 'exclude' globs, or use a 'tv_store'",
                    timeout.as_millis(),
                    last_dir
                        .as_deref()
                        .map(|d| format!(" (lastDir: {d})"))
                        .unwrap_or_default(),
                    files.len(),
                ));
                Ok(WatchedFilesResult {
                    files,
                    timed_out: true,
                    partial: true,
                    last_dir,
                    slow_fs,
                    warnings,
                })
            }
            WatchdogOutcome::Done(Ok(())) => {
                files.sort();
                if glob_pat.is_none()
                    && exts.is_empty()
                    && !hit_guard
                    && !hit_cap
                    && files.len() <= cap
                {
                    self.files_cache.lock().unwrap().insert_files(
                        dir.to_path_buf(),
                        respect_gitignore,
                        profile,
                        excludes.to_vec(),
                        tracked_mtimes,
                        Arc::new(files.clone()),
                    );
                }
                Ok(WatchedFilesResult {
                    files,
                    timed_out: false,
                    partial: hit_guard,
                    last_dir: if hit_guard { last_dir } else { None },
                    slow_fs,
                    warnings,
                })
            }
            WatchdogOutcome::Done(Err(e)) => Err(e),
        }
    }

    fn stream_search_file(
        &self,
        policy: &SecurityPolicy,
        file_path: &Path,
        use_adapters: bool,
        filter_expr: Option<&Filter>,
        on_unit: StreamUnitFn<'_>,
    ) -> bool {
        let path_bytes = file_path.to_string_lossy();
        if placeholder::is_placeholder_path(path_bytes.as_bytes()) {
            return false;
        }
        let Some(loaded) = read_confined_file_with_meta(file_path, policy.max_file_bytes) else {
            return false;
        };
        self.stream_search_loaded(file_path, loaded, use_adapters, filter_expr, on_unit)
    }

    fn stream_search_raw_bytes(
        &self,
        _policy: &SecurityPolicy,
        file_path: &Path,
        loaded: LoadedFile,
        use_adapters: bool,
        filter_expr: Option<&Filter>,
        on_unit: StreamUnitFn<'_>,
    ) -> bool {
        let path_bytes = file_path.to_string_lossy();
        if placeholder::is_placeholder_path(path_bytes.as_bytes()) {
            return false;
        }
        self.stream_search_loaded(file_path, loaded, use_adapters, filter_expr, on_unit)
    }

    fn stream_search_loaded(
        &self,
        file_path: &Path,
        loaded: LoadedFile,
        use_adapters: bool,
        filter_expr: Option<&Filter>,
        on_unit: StreamUnitFn<'_>,
    ) -> bool {
        let LoadedFile {
            len,
            mtime_nanos,
            bytes: raw,
        } = loaded;
        let cache_key = ExtractCacheKey {
            path: file_path.to_path_buf(),
            len,
            mtime_nanos,
        };
        if use_adapters && filter_expr.is_none() {
            let hit = self.extract_cache.lock().unwrap().get(&cache_key);
            if let Some((adapter_claimed, cached_units)) = hit {
                for u in cached_units.iter() {
                    if !on_unit(&u.path, &u.bytes, u.via, adapter_claimed) {
                        break;
                    }
                }
                return true;
            }
        }

        let path_disp = display_path(file_path);
        let adapter_claimed = use_adapters
            && (self.registry.may_claim_for_path(&path_disp)
                || (self.registry.has_magic_claimants() && self.registry.claims_magic(&raw)));

        if adapter_claimed {
            let can_cache = filter_expr.is_none()
                && self
                    .registry
                    .candidates_for_path_bytes(&path_disp, &raw)
                    .all(|a| a.is_deterministic());
            let ctx = Ctx {
                filter: filter_expr.cloned(),
                ..Ctx::default()
            };
            let mut stopped = false;
            let mut any_emitted = false;
            let mut cached_buf: Vec<Found> = Vec::new();
            let mut cache_bytes = 0usize;
            let mut cb = |doc: Found| -> bool {
                if doc.via == "raw" && is_likely_binary(&doc.bytes) {
                    return true;
                }
                any_emitted = true;
                let keep = on_unit(&doc.path, &doc.bytes, doc.via, true);
                if can_cache
                    && !stopped
                    && cache_bytes.saturating_add(doc.bytes.len()) <= 4 * 1024 * 1024
                {
                    cache_bytes += doc.path.len() + doc.bytes.len();
                    cached_buf.push(doc);
                }
                if !keep {
                    stopped = true;
                    return false;
                }
                true
            };
            rgx_core::process_each(&self.registry, &path_disp, &raw, 0, &ctx, &mut cb);
            if can_cache && !stopped && !cached_buf.is_empty() {
                self.extract_cache
                    .lock()
                    .unwrap()
                    .insert(cache_key, true, Arc::new(cached_buf));
            }
            // Note: when `filter_expr` is `Some`, `process_each` returns nothing if the filter rejected.
            return any_emitted || filter_expr.is_none();
        }

        if let Some(flt) = filter_expr {
            let facts = filter::facts_with(&path_disp, "raw", &[]);
            if !flt.matches(&facts) {
                return false;
            }
        }
        if !is_likely_binary(&raw) {
            let _ = on_unit(&path_disp, &raw, "raw", false);
        }
        true
    }

    fn security_summary_json(&self) -> String {
        let policy = self.policy_snapshot();
        let max_inline_bytes = self.artifacts.lock().unwrap().max_inline_bytes();
        let mut roots = String::from("[");
        for (i, r) in policy.allowed_roots.iter().enumerate() {
            if i > 0 {
                roots.push(',');
            }
            roots.push('"');
            roots.push_str(&escape_json_string(&display_path(r)));
            roots.push('"');
        }
        roots.push(']');
        let exposed_env_count = crate::mcp_security::sanitized_env_pairs(policy.sanitize_env).len();
        let tv_store_json = match self.default_tv_store.as_ref() {
            Some(p) => format!("\"{}\"", escape_json_string(&display_path(p))),
            None => String::from("null"),
        };
        format!(
            "{{\"confinedRoots\":{},\"tvStore\":{},\"lockConfig\":{},\"adaptersEnabled\":{},\"redactSecrets\":{},\"allowSensitiveFiles\":{},\"sanitizeEnv\":{},\"sanitizedEnvCount\":{},\"maxFrameBytes\":{},\"maxInlineBytes\":{},\"timeoutMs\":{},\"memoryLimit\":\"{}\",\"resolvedMemoryLimitMB\":{},\"totalHostRAMMB\":{},\"availHostRAMMB\":{},\"auditLogEnabled\":{}}}",
            roots,
            tv_store_json,
            policy.lock_config,
            policy.adapters_enabled,
            policy.redact_secrets,
            policy.allow_sensitive_files,
            policy.sanitize_env,
            exposed_env_count,
            policy.max_frame_bytes,
            max_inline_bytes,
            policy.timeout_ms,
            escape_json_string(&policy.memory_limit_spec),
            policy.resolved_memory_limit_bytes / (1024 * 1024),
            policy.total_host_ram_bytes / (1024 * 1024),
            policy.avail_host_ram_bytes / (1024 * 1024),
            self.audit.is_enabled(),
        )
    }

    fn adapters_summary_json(&self) -> String {
        let policy = self.policy_snapshot();
        let probe_exts = [
            "zip",
            "tar",
            "gz",
            "7z",
            "rar",
            "zst",
            "pdf",
            "docx",
            "xlsx",
            "pptx",
            "sqlite",
            "db",
            "cbor",
            "msgpack",
            "fgb",
            "eml",
            "glb",
            "usdc",
            "usdz",
            "safetensors",
            "onnx",
            "tflite",
            "mlmodel",
            "model",
            "pcap",
            "evtx",
            "journal",
            "class",
            "pyc",
            "png",
            "mp3",
        ];
        let mut claimed = String::from("[");
        let mut first = true;
        for ext in probe_exts {
            let file = format!("sample.{ext}");
            if self.registry.may_claim_for_path(&file) {
                if !first {
                    claimed.push(',');
                }
                first = false;
                claimed.push('"');
                claimed.push_str(ext);
                claimed.push('"');
            }
        }
        claimed.push(']');
        let catalog = rgy_adapters::adapter_catalog();
        let total_adapters = catalog.len();
        let ready_adapters = catalog.iter().filter(|a| a.available).count();
        format!(
            "{{\"enabled\":{},\"registeredCount\":{},\"readyCount\":{},\"probeExtensions\":{},\"families\":[\"archive\",\"office\",\"threed\",\"llm\",\"media\",\"tabular\",\"pdf\",\"mail\",\"docs\",\"inspect\"]}}",
            policy.adapters_enabled, total_adapters, ready_adapters, claimed
        )
    }

    fn redact_string_slice(policy: &SecurityPolicy, items: &[String]) -> (String, usize) {
        let mut total_r = 0usize;
        let mut out = String::from("[");
        for (i, s) in items.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let (safe, r) = policy.redact_text(s);
            total_r += r;
            push_quoted_json(&mut out, &safe);
        }
        out.push(']');
        (out, total_r)
    }

    fn rpc_result(id_raw: &str, result_json: &str) -> String {
        format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_raw},\"result\":{result_json}}}")
    }

    fn rpc_error(id_raw: &str, code: i32, message: &str) -> String {
        let mut out = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id_raw},\"error\":{{\"code\":{code},\"message\":"
        );
        push_quoted_json(&mut out, message);
        out.push_str("}}");
        out
    }

    fn tool_result_json(text: &str, is_error: bool) -> String {
        let mut out = String::with_capacity(64 + text.len());
        out.push_str("{\"content\":[{\"type\":\"text\",\"text\":");
        push_quoted_json(&mut out, text);
        let _ = write!(out, "}}],\"isError\":{is_error}}}");
        out
    }
}

// -----------------------------------------------------------------------------
// Walk, regex matching & JSON argument helpers
// -----------------------------------------------------------------------------

#[derive(Default)]
struct McpFactsCollector {
    facts: Mutex<Vec<Field>>,
}

impl FactsSink for McpFactsCollector {
    fn record(&self, _path: &str, mut facts: Vec<Field>) {
        self.facts
            .lock()
            .expect("facts collector")
            .append(&mut facts);
    }
}

impl McpFactsCollector {
    fn take(&self) -> Vec<Field> {
        let mut guard = self.facts.lock().expect("facts collector");
        std::mem::take(&mut *guard)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FilesCacheKey {
    root: PathBuf,
    respect_gitignore: bool,
    profile: String,
    excludes: Vec<String>,
}

struct FilesCacheEntry {
    built_at: Instant,
    dir_mtimes: Vec<(PathBuf, u128)>,
    with_metadata: bool,
    live: Option<Arc<rgy_name_core::live::Live>>,
    files: Option<Arc<Vec<PathBuf>>>,
}

impl FilesCacheEntry {
    fn is_fresh(&self, ttl: Duration) -> bool {
        self.built_at.elapsed() < ttl
            && self
                .dir_mtimes
                .iter()
                .all(|(p, m)| dir_mtime_nanos_of(p) == *m)
    }
}

enum CachedFilesSource {
    Live {
        root: PathBuf,
        live: Arc<rgy_name_core::live::Live>,
    },
    FileList {
        root: PathBuf,
        files: Arc<Vec<PathBuf>>,
    },
}

struct BuiltFilesLive {
    live: Option<(PathBuf, Arc<rgy_name_core::live::Live>)>,
    timed_out: bool,
    partial: bool,
    last_dir: Option<String>,
    slow_fs: Option<String>,
    warnings: Vec<String>,
}

struct WatchedFilesResult {
    files: Vec<PathBuf>,
    timed_out: bool,
    partial: bool,
    last_dir: Option<String>,
    slow_fs: Option<String>,
    warnings: Vec<String>,
}

struct WalkFilesAccum {
    files: Vec<PathBuf>,
    last_dir: Option<String>,
    warnings: Vec<String>,
    dir_mtimes: Vec<(PathBuf, u128)>,
    hit_guard: bool,
    hit_cap: bool,
}

struct FilesLruCache {
    entries: HashMap<FilesCacheKey, FilesCacheEntry>,
    order: VecDeque<FilesCacheKey>,
    cap: usize,
    ttl: Duration,
}

impl FilesLruCache {
    fn new(cap: usize, ttl: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            cap: cap.max(1),
            ttl,
        }
    }

    fn touch(&mut self, key: &FilesCacheKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }

    fn evict_if_full(&mut self, key: &FilesCacheKey) {
        if !self.entries.contains_key(key)
            && self.entries.len() >= self.cap
            && let Some(evict) = self.order.pop_front()
        {
            self.entries.remove(&evict);
        }
    }

    fn find_covering_live(
        &mut self,
        target: &Path,
        respect_gitignore: bool,
        profile: ExclusionProfile,
        excludes: &[String],
        need_metadata: bool,
    ) -> Option<(PathBuf, Arc<rgy_name_core::live::Live>)> {
        let profile_str = format!("{profile:?}");
        let exact_key = FilesCacheKey {
            root: target.to_path_buf(),
            respect_gitignore,
            profile: profile_str.clone(),
            excludes: excludes.to_vec(),
        };
        if let Some(entry) = self.entries.get(&exact_key)
            && entry.is_fresh(self.ttl)
            && (!need_metadata || entry.with_metadata)
            && let Some(ref live) = entry.live
        {
            let res = (exact_key.root.clone(), Arc::clone(live));
            self.touch(&exact_key);
            return Some(res);
        }

        // Subtree reuse: reuse an already-cached ancestor Live with matching
        // gitignore/profile and empty excludes (caller applies subtree + excludes).
        let mut best_key: Option<FilesCacheKey> = None;
        let mut best_len = 0usize;
        for (k, entry) in &self.entries {
            if (need_metadata && !entry.with_metadata) || entry.live.is_none() {
                continue;
            }
            if k.respect_gitignore != respect_gitignore
                || k.profile != profile_str
                || !k.excludes.is_empty()
            {
                continue;
            }
            if target.starts_with(&k.root) {
                let len = k.root.as_os_str().len();
                if len >= best_len && entry.is_fresh(self.ttl) {
                    best_len = len;
                    best_key = Some(k.clone());
                }
            }
        }
        if let Some(k) = best_key {
            let live = self
                .entries
                .get(&k)
                .and_then(|e| e.live.as_ref())
                .cloned()?;
            self.touch(&k);
            return Some((k.root, live));
        }
        None
    }

    fn find_covering_files_source(
        &mut self,
        target: &Path,
        respect_gitignore: bool,
        profile: ExclusionProfile,
        excludes: &[String],
    ) -> Option<CachedFilesSource> {
        let profile_str = format!("{profile:?}");
        let exact_key = FilesCacheKey {
            root: target.to_path_buf(),
            respect_gitignore,
            profile: profile_str.clone(),
            excludes: excludes.to_vec(),
        };
        if let Some(entry) = self.entries.get(&exact_key)
            && entry.is_fresh(self.ttl)
        {
            if let Some(ref files) = entry.files {
                let out = CachedFilesSource::FileList {
                    root: exact_key.root.clone(),
                    files: Arc::clone(files),
                };
                self.touch(&exact_key);
                return Some(out);
            }
            if let Some(ref live) = entry.live {
                let out = CachedFilesSource::Live {
                    root: exact_key.root.clone(),
                    live: Arc::clone(live),
                };
                self.touch(&exact_key);
                return Some(out);
            }
        }

        // Subtree reuse from an ancestor entry (either FileList or Live).
        let mut best_key: Option<FilesCacheKey> = None;
        let mut best_len = 0usize;
        for (k, entry) in &self.entries {
            if k.respect_gitignore != respect_gitignore
                || k.profile != profile_str
                || !k.excludes.is_empty()
            {
                continue;
            }
            if target.starts_with(&k.root) {
                let len = k.root.as_os_str().len();
                if len >= best_len && entry.is_fresh(self.ttl) {
                    best_len = len;
                    best_key = Some(k.clone());
                }
            }
        }
        if let Some(k) = best_key {
            let entry = self.entries.get(&k)?;
            let out = if let Some(ref files) = entry.files {
                CachedFilesSource::FileList {
                    root: k.root.clone(),
                    files: Arc::clone(files),
                }
            } else {
                let live = entry.live.as_ref()?;
                CachedFilesSource::Live {
                    root: k.root.clone(),
                    live: Arc::clone(live),
                }
            };
            self.touch(&k);
            return Some(out);
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_live(
        &mut self,
        root: PathBuf,
        respect_gitignore: bool,
        profile: ExclusionProfile,
        excludes: Vec<String>,
        with_metadata: bool,
        dir_mtimes: Vec<(PathBuf, u128)>,
        live: Arc<rgy_name_core::live::Live>,
    ) {
        let key = FilesCacheKey {
            root,
            respect_gitignore,
            profile: format!("{profile:?}"),
            excludes,
        };
        self.evict_if_full(&key);
        let prev_files = self.entries.get(&key).and_then(|e| e.files.clone());
        self.entries.insert(
            key.clone(),
            FilesCacheEntry {
                built_at: Instant::now(),
                dir_mtimes,
                with_metadata,
                live: Some(live),
                files: prev_files,
            },
        );
        self.touch(&key);
    }

    fn insert_files(
        &mut self,
        root: PathBuf,
        respect_gitignore: bool,
        profile: ExclusionProfile,
        excludes: Vec<String>,
        dir_mtimes: Vec<(PathBuf, u128)>,
        files: Arc<Vec<PathBuf>>,
    ) {
        let key = FilesCacheKey {
            root,
            respect_gitignore,
            profile: format!("{profile:?}"),
            excludes,
        };
        self.evict_if_full(&key);
        let (prev_live, prev_meta) = self
            .entries
            .get(&key)
            .map(|e| (e.live.clone(), e.with_metadata))
            .unwrap_or((None, false));
        self.entries.insert(
            key.clone(),
            FilesCacheEntry {
                built_at: Instant::now(),
                dir_mtimes,
                with_metadata: prev_meta,
                live: prev_live,
                files: Some(files),
            },
        );
        self.touch(&key);
    }
}

enum WatchdogOutcome<T> {
    Done(Result<T, String>),
    TimedOut,
    Cancelled,
    Busy,
}

struct WalkWorkerGuard;

impl Drop for WalkWorkerGuard {
    fn drop(&mut self) {
        ACTIVE_WALK_WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Run a potentially blocking filesystem walk in a bounded worker thread with
/// a wall-clock deadline and instant wake-up on completion, timeout, or MCP
/// `notifications/cancelled`. Protects the caller even when a syscall is stuck
/// in uninterruptible kernel D-state (e.g. WSL2 `p9_client_rpc`).
fn run_with_watchdog<T, F>(
    timeout: Duration,
    req_cancel: &RequestCancel,
    work: F,
) -> WatchdogOutcome<T>
where
    T: Send + 'static,
    F: FnOnce(Cancel) -> Result<T, String> + Send + 'static,
{
    if req_cancel.is_cancelled() {
        return WatchdogOutcome::Cancelled;
    }

    // Reserve a worker slot without exceeding MAX_ACTIVE_WALK_WORKERS.
    loop {
        let cur = ACTIVE_WALK_WORKERS.load(Ordering::Acquire);
        if cur >= MAX_ACTIVE_WALK_WORKERS {
            return WatchdogOutcome::Busy;
        }
        if ACTIVE_WALK_WORKERS
            .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            break;
        }
    }

    let walk_cancel = Cancel::new();
    req_cancel.register_child(walk_cancel.clone());

    let state = Arc::new(Mutex::new(Option::<Result<T, String>>::None));
    let cvar = Arc::new(Condvar::new());
    req_cancel.register_waiter(Arc::clone(&cvar));

    let state_w = Arc::clone(&state);
    let cvar_w = Arc::clone(&cvar);
    let cancel_w = walk_cancel.clone();

    let spawned = std::thread::Builder::new()
        .name(String::from("rgy-mcp-walk"))
        .spawn(move || {
            let _guard = WalkWorkerGuard;
            let res = work(cancel_w);
            if let Ok(mut slot) = state_w.lock() {
                *slot = Some(res);
            }
            cvar_w.notify_all();
        });

    if spawned.is_err() {
        ACTIVE_WALK_WORKERS.fetch_sub(1, Ordering::AcqRel);
        req_cancel.unregister_waiter(&cvar);
        req_cancel.unregister_child(&walk_cancel);
        return WatchdogOutcome::Busy;
    }

    let deadline = Instant::now() + timeout;
    let mut guard = state.lock().unwrap();
    loop {
        if let Some(res) = guard.take() {
            drop(guard);
            req_cancel.unregister_waiter(&cvar);
            req_cancel.unregister_child(&walk_cancel);
            return if req_cancel.is_cancelled() {
                WatchdogOutcome::Cancelled
            } else {
                WatchdogOutcome::Done(res)
            };
        }
        if req_cancel.is_cancelled() {
            walk_cancel.trip();
            drop(guard);
            req_cancel.unregister_waiter(&cvar);
            req_cancel.unregister_child(&walk_cancel);
            return WatchdogOutcome::Cancelled;
        }
        let now = Instant::now();
        if now >= deadline {
            walk_cancel.trip();
            drop(guard);
            req_cancel.unregister_waiter(&cvar);
            req_cancel.unregister_child(&walk_cancel);
            return WatchdogOutcome::TimedOut;
        }
        let wait_for = deadline.saturating_duration_since(now);
        let (new_guard, _wait_res) = cvar.wait_timeout(guard, wait_for).unwrap();
        guard = new_guard;
    }
}

fn dir_mtime_nanos_of(path: &Path) -> u128 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn detect_slow_fs_for_path(path: &Path) -> Option<String> {
    let s = display_path(path);
    rgy_discovery::walk::detect_slow_fs(s.as_bytes())
}

fn slow_fs_warning(fstype: &str) -> String {
    format!(
        "path sits on slow/remote filesystem '{fstype}'; fan-out is throttled — narrow 'path', pass 'exclude' globs, or build a 'tv_store' via rgx_tv for fast repeated searches"
    )
}

fn query_needs_metadata(query: &str) -> bool {
    let low = query.to_ascii_lowercase();
    low.contains("size:")
        || low.contains("mtime:")
        || low.contains("dm:")
        || low.contains("sort:size")
        || low.contains("sort:mtime")
}

fn format_walk_diagnostics_json(
    partial: bool,
    last_dir: Option<&str>,
    slow_fs: Option<&str>,
    warnings: &[String],
) -> String {
    let mut out = String::new();
    let _ = write!(out, ",\"partial\":{partial}");
    if let Some(ld) = last_dir {
        out.push_str(",\"lastDir\":");
        push_quoted_json(&mut out, ld);
    }
    if let Some(fs) = slow_fs {
        out.push_str(",\"slowFs\":");
        push_quoted_json(&mut out, fs);
    }
    if !warnings.is_empty() {
        out.push_str(",\"warnings\":[");
        for (i, w) in warnings.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_quoted_json(&mut out, w);
        }
        out.push(']');
    }
    out
}

fn parse_exclude_args(args: Option<TapeValue<'_, '_>>) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for key in ["exclude", "exclude_globs"] {
        let Some(val) = args.and_then(|v| v.get(key)) else {
            continue;
        };
        if let Some(s) = val.as_str() {
            for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                let norm = part.replace('\\', "/");
                if !out.contains(&norm) {
                    out.push(norm);
                }
            }
        } else if val.is_array() {
            for item in val.array_iter() {
                let Some(s) = item.as_str() else {
                    return Err(format!("parameter '{key}' items must all be strings"));
                };
                let norm = s.trim().replace('\\', "/");
                if !norm.is_empty() && !out.contains(&norm) {
                    out.push(norm);
                }
            }
        } else {
            return Err(format!(
                "parameter '{key}' must be a string or array of strings"
            ));
        }
    }
    Ok(out)
}

fn compile_exclude_patterns(raw: &[String]) -> Vec<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len() * 2);
    for pat in raw {
        let trimmed = pat.trim();
        if trimmed.is_empty() {
            continue;
        }
        out.push(trimmed.as_bytes().to_vec());
        // If a non-negated pattern ends with `/**`, also add `<prefix>/` so the
        // directory itself is pruned BEFORE opening/reading it.
        if !trimmed.starts_with('!')
            && let Some(dir_prefix) = trimmed.strip_suffix("/**")
            && !dir_prefix.is_empty()
        {
            out.push(format!("{dir_prefix}/").into_bytes());
        }
    }
    out
}

/// Fast `d_type`-first directory walk for `rgx_grep`/`rgx_multi_search` that
/// pushes `exclude`, `.gitignore`, `profile`, `ext`, `glob`, `cap`, and
/// `max_dir_entries` fan-out guards directly into the walk, checks `cancel`
/// every 64 entries, and streams partial files into `accum` so a D-state
/// watchdog timeout returns partial results + `lastDir` immediately.
#[allow(clippy::too_many_arguments)]
fn walk_confined_files_direct(
    root: &Path,
    policy: &SecurityPolicy,
    respect_gitignore: bool,
    profile: ExclusionProfile,
    excludes: &[Vec<u8>],
    glob_pat: Option<&str>,
    exts: &[String],
    cap: usize,
    max_dir_entries: usize,
    max_tracked_dirs: usize,
    cancel: &Cancel,
    accum: &Arc<Mutex<WalkFilesAccum>>,
) {
    let walk_opts = WalkOptions {
        gitignore: respect_gitignore,
        rgyignore: true,
        profile,
        excludes: excludes.to_vec(),
        ..WalkOptions::default()
    };
    let root_scope = walk_opts.root_ignore_scope();
    let mut stack: Vec<(PathBuf, String, Option<Arc<IgnoreScope>>)> =
        vec![(root.to_path_buf(), String::new(), root_scope)];
    let mut collected_total = 0usize;

    while let Some((dir, rel_dir, parent_scope)) = stack.pop() {
        if cancel.is_cancelled() || collected_total >= cap {
            break;
        }
        let dir_disp = display_path(&dir);
        if rgy_discovery::walk::blocked(dir_disp.as_bytes()) {
            continue;
        }
        if !policy.is_confined_and_safe(&dir) {
            continue;
        }
        if let Ok(mut g) = accum.lock() {
            g.last_dir = Some(dir_disp.clone());
            if g.dir_mtimes.len() < max_tracked_dirs && !g.dir_mtimes.iter().any(|(p, _)| p == &dir)
            {
                g.dir_mtimes.push((dir.clone(), dir_mtime_nanos_of(&dir)));
            }
        }

        let mut scope = parent_scope;
        if respect_gitignore {
            let ig = dir.join(".gitignore");
            if let Ok(bytes) = std::fs::read(&ig) {
                scope = Some(IgnoreScope::child(
                    rel_dir.as_bytes().to_vec(),
                    &bytes,
                    scope,
                ));
            }
        }
        {
            let rgyig = dir.join(".rgyignore");
            if let Ok(bytes) = std::fs::read(&rgyig) {
                scope = Some(IgnoreScope::child(
                    rel_dir.as_bytes().to_vec(),
                    &bytes,
                    scope,
                ));
            }
        }

        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };

        let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
        let mut dir_batch: Vec<PathBuf> = Vec::new();
        let mut entries_in_dir = 0usize;
        let mut fanout_exceeded = false;

        for entry_res in rd {
            if entries_in_dir & 0x3F == 0 && cancel.is_cancelled() {
                break;
            }
            entries_in_dir += 1;
            if max_dir_entries > 0 && entries_in_dir > max_dir_entries {
                fanout_exceeded = true;
                break;
            }
            let Ok(entry) = entry_res else {
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let is_dir = ft.is_dir();
            if !is_dir && !ft.is_file() {
                continue;
            }
            let file_name_os = entry.file_name();
            let name_str = file_name_os.to_string_lossy();
            let name_bytes = name_str.as_bytes();
            if is_dir && profile.excludes_dir(name_bytes) {
                continue;
            }
            if !is_dir && profile.excludes_file(name_bytes) {
                continue;
            }
            let entry_rel = if rel_dir.is_empty() {
                name_str.into_owned()
            } else {
                format!("{rel_dir}/{name_str}")
            };
            if let Some(ref sc) = scope
                && sc.is_ignored(entry_rel.as_bytes(), is_dir)
            {
                continue;
            }
            let full = entry.path();
            if is_dir {
                subdirs.push((full, entry_rel));
            } else {
                if !exts.is_empty() {
                    let ext_ok = full
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| exts.iter().any(|w| w.eq_ignore_ascii_case(e)));
                    if !ext_ok {
                        continue;
                    }
                }
                if let Some(pat) = glob_pat
                    && !glob_matches(pat, &entry_rel)
                    && !full
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| glob_matches(pat, n))
                {
                    continue;
                }
                if policy.is_sensitive_path(&full) {
                    continue;
                }
                dir_batch.push(full);
                collected_total += 1;
                if dir_batch.len() >= 64
                    && let Ok(mut g) = accum.lock()
                {
                    g.files.append(&mut dir_batch);
                }
                if collected_total >= cap {
                    if let Ok(mut g) = accum.lock() {
                        g.hit_cap = true;
                    }
                    break;
                }
            }
        }

        if !dir_batch.is_empty()
            && let Ok(mut g) = accum.lock()
        {
            g.files.append(&mut dir_batch);
        }

        if fanout_exceeded {
            if let Ok(mut g) = accum.lock() {
                g.hit_guard = true;
                let rel_label = if rel_dir.is_empty() { "." } else { &rel_dir };
                g.warnings.push(format!(
                    "directory '{rel_label}' exceeded fan-out guard ({max_dir_entries} entries); skipped remainder — pass 'exclude' or narrow 'path' or use 'tv_store'"
                ));
            }
            continue;
        }

        if cancel.is_cancelled() || collected_total >= cap {
            break;
        }
        subdirs.sort_by(|a, b| a.1.cmp(&b.1));
        for (sub_path, sub_rel) in subdirs.into_iter().rev() {
            stack.push((sub_path, sub_rel, scope.clone()));
        }
    }
}

/// Fast zero-`stat` DFS listing builder for `rgy_files` (when `size:`/`mtime:`
/// are not queried), applying `exclude` pruning, `max_dir_entries` fan-out
/// guard, `last_dir` tracking, and mid-directory cancellation.
#[allow(clippy::too_many_arguments)]
fn walk_listings_fast(
    root: &Path,
    respect_gitignore: bool,
    profile: ExclusionProfile,
    excludes: &[Vec<u8>],
    max_dir_entries: usize,
    max_tracked_dirs: usize,
    cancel: &Cancel,
    last_dir_slot: &Arc<Mutex<Option<String>>>,
    warnings_slot: &Arc<Mutex<Vec<String>>>,
    partial_listings: &Arc<Mutex<Vec<Listing>>>,
    dir_mtimes_slot: &Arc<Mutex<Vec<(PathBuf, u128)>>>,
) -> Result<(Vec<Listing>, bool), String> {
    let walk_opts = WalkOptions {
        gitignore: respect_gitignore,
        rgyignore: true,
        profile,
        excludes: excludes.to_vec(),
        ..WalkOptions::default()
    };
    let root_scope = walk_opts.root_ignore_scope();
    let mut out: Vec<Listing> = Vec::new();
    let mut next_id = 1u32;
    let mut hit_guard = false;
    type FastFrame = (
        PathBuf,
        String,
        Option<Arc<IgnoreScope>>,
        Option<(usize, usize)>,
    );
    let mut stack: Vec<FastFrame> = vec![(root.to_path_buf(), String::new(), root_scope, None)];

    while let Some((dir, rel_dir, parent_scope, fix)) = stack.pop() {
        if cancel.is_cancelled() {
            if let Ok(mut p) = partial_listings.lock() {
                *p = out;
            }
            return Err(String::from("walk cancelled"));
        }
        let dir_disp = display_path(&dir);
        if rgy_discovery::walk::blocked(dir_disp.as_bytes()) {
            continue;
        }
        if let Ok(mut ld) = last_dir_slot.lock() {
            *ld = Some(dir_disp);
        }
        if let Ok(mut dm) = dir_mtimes_slot.lock()
            && dm.len() < max_tracked_dirs
            && !dm.iter().any(|(p, _)| p == &dir)
        {
            dm.push((dir.clone(), dir_mtime_nanos_of(&dir)));
        }

        let mut scope = parent_scope;
        if respect_gitignore {
            let ig = dir.join(".gitignore");
            if let Ok(bytes) = std::fs::read(&ig) {
                scope = Some(IgnoreScope::child(
                    rel_dir.as_bytes().to_vec(),
                    &bytes,
                    scope,
                ));
            }
        }
        {
            let rgyig = dir.join(".rgyignore");
            if let Ok(bytes) = std::fs::read(&rgyig) {
                scope = Some(IgnoreScope::child(
                    rel_dir.as_bytes().to_vec(),
                    &bytes,
                    scope,
                ));
            }
        }

        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };

        let mut names = Vec::new();
        let mut ents = Vec::new();
        let mut kids: Vec<(PathBuf, String, usize)> = Vec::new();
        let mut entries_in_dir = 0usize;
        let mut fanout_exceeded = false;

        for entry_res in rd {
            if entries_in_dir & 0x3F == 0 && cancel.is_cancelled() {
                if let Ok(mut p) = partial_listings.lock() {
                    *p = out;
                }
                return Err(String::from("walk cancelled"));
            }
            entries_in_dir += 1;
            if max_dir_entries > 0 && entries_in_dir > max_dir_entries {
                fanout_exceeded = true;
                break;
            }
            let Ok(entry) = entry_res else {
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let kind = if ft.is_symlink() {
                KIND_LINK
            } else if ft.is_dir() {
                KIND_DIR
            } else if ft.is_file() {
                KIND_FILE
            } else {
                continue;
            };
            let is_dir = kind == KIND_DIR;
            let file_name_os = entry.file_name();
            let name_str = file_name_os.to_string_lossy();
            let name_bytes = name_str.as_bytes();
            if is_dir && profile.excludes_dir(name_bytes) {
                continue;
            }
            if !is_dir && profile.excludes_file(name_bytes) {
                continue;
            }
            let entry_rel = if rel_dir.is_empty() {
                name_str.as_ref().to_string()
            } else {
                format!("{rel_dir}/{name_str}")
            };
            if let Some(ref sc) = scope
                && sc.is_ignored(entry_rel.as_bytes(), is_dir)
            {
                continue;
            }

            let ei = ents.len();
            let name_off = names.len() as u32;
            names.extend_from_slice(name_bytes);
            ents.push(RawEnt {
                name_off,
                name_len: name_bytes.len().min(u16::MAX as usize) as u16,
                kind,
                size: 0,
                mtime: 0,
                child: NONE,
            });
            if is_dir {
                kids.push((entry.path(), entry_rel, ei));
            }
        }

        let id = if fix.is_none() { 0 } else { next_id };
        if fix.is_some() {
            next_id += 1;
        }
        if let Some((li, ei)) = fix {
            out[li].ents[ei].child = id;
        }
        let li = out.len();
        out.push(Listing { id, names, ents });

        if fanout_exceeded {
            hit_guard = true;
            if let Ok(mut w) = warnings_slot.lock() {
                let rel_label = if rel_dir.is_empty() { "." } else { &rel_dir };
                w.push(format!(
                    "directory '{rel_label}' exceeded fan-out guard ({max_dir_entries} entries); skipped remainder — pass 'exclude' or narrow 'path' or use 'tv_store'"
                ));
            }
            continue;
        }

        for (p, r, ei) in kids.into_iter().rev() {
            stack.push((p, r, scope.clone(), Some((li, ei))));
        }
    }
    Ok((out, hit_guard))
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RegexCacheKey {
    pattern: String,
    mode: String,
    case_mode: String,
    dot_all: bool,
}

struct RegexLruCache {
    entries: HashMap<RegexCacheKey, Arc<ByteRegex>>,
    order: VecDeque<RegexCacheKey>,
    cap: usize,
}

impl RegexLruCache {
    fn new(cap: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    fn touch(&mut self, key: &RegexCacheKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }

    fn get_or_compile(
        &mut self,
        pattern: &str,
        mode: &str,
        case_mode: &str,
        dot_all: bool,
    ) -> Result<Arc<ByteRegex>, String> {
        let key = RegexCacheKey {
            pattern: pattern.to_string(),
            mode: mode.to_string(),
            case_mode: case_mode.to_string(),
            dot_all,
        };
        if let Some(re) = self.entries.get(&key).cloned() {
            self.touch(&key);
            return Ok(re);
        }
        let re = Arc::new(compile_mcp_pattern(pattern, mode, case_mode, dot_all)?);
        if self.entries.len() >= self.cap
            && let Some(evict) = self.order.pop_front()
        {
            self.entries.remove(&evict);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, Arc::clone(&re));
        Ok(re)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ExtractCacheKey {
    path: PathBuf,
    len: u64,
    mtime_nanos: u128,
}

struct CachedExtract {
    adapter_claimed: bool,
    units: Arc<Vec<Found>>,
    bytes: usize,
}

struct ExtractLruCache {
    entries: HashMap<ExtractCacheKey, CachedExtract>,
    order: VecDeque<ExtractCacheKey>,
    total_bytes: usize,
    max_bytes: usize,
}

impl ExtractLruCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_bytes,
        }
    }

    fn get(&mut self, key: &ExtractCacheKey) -> Option<(bool, Arc<Vec<Found>>)> {
        let entry = self.entries.get(key)?;
        let out = (entry.adapter_claimed, Arc::clone(&entry.units));
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.clone());
        }
        Some(out)
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn peek_contains(&self, key: &ExtractCacheKey) -> bool {
        self.entries.contains_key(key)
    }

    fn insert(&mut self, key: ExtractCacheKey, adapter_claimed: bool, units: Arc<Vec<Found>>) {
        let bytes: usize = units.iter().map(|u| u.path.len() + u.bytes.len()).sum();
        if bytes > 4 * 1024 * 1024 || bytes > self.max_bytes {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }
        while self.total_bytes.saturating_add(bytes) > self.max_bytes {
            let Some(evict) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.order.push_back(key.clone());
        self.entries.insert(
            key,
            CachedExtract {
                adapter_claimed,
                units,
                bytes,
            },
        );
    }
}

struct ConfinedFileUnits {
    path_str: String,
    data: Vec<u8>,
    units: Vec<Found>,
    facts: Vec<Field>,
    fell_through_raw: bool,
}

struct LoadedFile {
    len: u64,
    mtime_nanos: u128,
    bytes: Vec<u8>,
}

struct LookaroundClause {
    negated: bool,
    re: ByteRegex,
}

struct LookaroundBranch {
    base: ByteRegex,
    lookbehinds: Vec<LookaroundClause>,
    lookaheads: Vec<LookaroundClause>,
}

impl LookaroundBranch {
    fn search_from(&self, hay: &[u8], at: usize) -> Option<(usize, usize)> {
        let mut cur = at;
        while cur <= hay.len() {
            let m = self.base.search(hay, cur)?;
            let lb_ok = self.lookbehinds.iter().all(|c| {
                let matched = c.re.search(&hay[..m.start], 0).is_some();
                matched != c.negated
            });
            let la_ok = lb_ok
                && self.lookaheads.iter().all(|c| {
                    let matched = c.re.search(&hay[m.end..], 0).is_some();
                    matched != c.negated
                });
            if lb_ok && la_ok {
                return Some((m.start, m.end));
            }
            cur = m.start.saturating_add(1);
        }
        None
    }
}

enum GrepMatcher {
    Regex(Arc<ByteRegex>),
    Lookaround(Arc<Vec<LookaroundBranch>>),
    Fuzzy {
        matcher: Box<FuzzyMatcher>,
        case_insensitive: bool,
    },
}

impl GrepMatcher {
    fn search_prepared<'a>(
        &self,
        hay: &'a [u8],
        folded: Option<&'a [u8]>,
        at: usize,
    ) -> Option<(usize, usize)> {
        match self {
            Self::Regex(re) => re.search(hay, at).map(|m| (m.start, m.end)),
            Self::Lookaround(branches) => {
                let mut best: Option<(usize, usize)> = None;
                for br in branches.iter() {
                    if let Some((s, e)) = br.search_from(hay, at) {
                        best = Some(match best {
                            Some((bs, be)) if bs < s || (bs == s && be >= e) => (bs, be),
                            _ => (s, e),
                        });
                    }
                }
                best
            }
            Self::Fuzzy {
                matcher,
                case_insensitive,
            } => {
                let target = if *case_insensitive {
                    folded.unwrap_or(hay)
                } else {
                    hay
                };
                matcher.find_from(target, at).map(|m| (m.start, m.end))
            }
        }
    }
}

fn split_top_level_alts(pattern: &str) -> Vec<&str> {
    let bytes = pattern.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut paren_depth = 0usize;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if in_class {
            if b == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'[' => {
                in_class = true;
                if bytes.get(i + 1) == Some(&b']') {
                    i += 2;
                    continue;
                }
                if bytes.get(i + 1) == Some(&b'^') && bytes.get(i + 2) == Some(&b']') {
                    i += 3;
                    continue;
                }
            }
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'|' if paren_depth == 0 => {
                parts.push(&pattern[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&pattern[start..]);
    parts
}

fn find_matching_paren(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(open_idx) != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_class = false;
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if in_class {
            if b == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'[' => {
                in_class = true;
                if bytes.get(i + 1) == Some(&b']') {
                    i += 2;
                    continue;
                }
                if bytes.get(i + 1) == Some(&b'^') && bytes.get(i + 2) == Some(&b']') {
                    i += 3;
                    continue;
                }
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn top_level_group_spans(s: &str) -> Vec<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if in_class {
            if b == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'[' => {
                in_class = true;
                if bytes.get(i + 1) == Some(&b']') {
                    i += 2;
                    continue;
                }
                if bytes.get(i + 1) == Some(&b'^') && bytes.get(i + 2) == Some(&b']') {
                    i += 3;
                    continue;
                }
                i += 1;
            }
            b'(' => {
                let Some(close) = find_matching_paren(s, i) else {
                    spans.push((i, bytes.len()));
                    break;
                };
                spans.push((i, close + 1));
                i = close + 1;
            }
            _ => {
                let start = i;
                i += 1;
                if matches!(bytes.get(i), Some(b'*' | b'+' | b'?')) {
                    i += 1;
                    if bytes.get(i) == Some(&b'?') {
                        i += 1;
                    }
                }
                spans.push((start, i));
            }
        }
    }
    spans
}

fn compile_lookaround_pattern(
    pattern: &str,
    case_insensitive: bool,
    dot_all: bool,
) -> Result<Vec<LookaroundBranch>, String> {
    let raw_branches = split_top_level_alts(pattern);
    let mut compiled_branches = Vec::with_capacity(raw_branches.len());

    for raw in raw_branches {
        let mut s = raw;
        let mut lb_specs: Vec<(bool, &str)> = Vec::new();
        while s.starts_with("(?<=") || s.starts_with("(?<!") {
            let negated = s.starts_with("(?<!");
            let Some(close) = find_matching_paren(s, 0) else {
                return Err(format!("invalid pattern '{pattern}': unclosed lookbehind"));
            };
            lb_specs.push((negated, &s[4..close]));
            s = &s[close + 1..];
        }

        let mut la_specs: Vec<(bool, &str)> = Vec::new();
        loop {
            let spans = top_level_group_spans(s);
            let Some(&(gs, ge)) = spans.last() else {
                break;
            };
            if ge != s.len() {
                break;
            }
            let tail = &s[gs..ge];
            if (tail.starts_with("(?=") || tail.starts_with("(?!")) && tail.ends_with(')') {
                let negated = tail.starts_with("(?!");
                la_specs.push((negated, &tail[3..tail.len() - 1]));
                s = &s[..gs];
            } else {
                break;
            }
        }
        la_specs.reverse();

        if s.is_empty() {
            return Err(format!(
                "invalid pattern '{pattern}': standalone lookaround without base expression is unsupported (use leading lookbehind + base + trailing lookahead, or rgx_multi_search)"
            ));
        }
        let base = ByteRegex::new_multiline(s.as_bytes(), case_insensitive, dot_all).map_err(|e| {
            format!(
                "invalid pattern '{pattern}': {e} (only leading lookbehind and trailing lookahead per alternation branch are supported; rewrite or use rgx_multi_search)"
            )
        })?;

        let mut lookbehinds = Vec::with_capacity(lb_specs.len());
        for (negated, sub) in lb_specs {
            let wrapped = format!(r"(?:{sub})\z");
            let re = ByteRegex::new_multiline(wrapped.as_bytes(), case_insensitive, dot_all)
                .map_err(|e| format!("invalid lookbehind '(?<...)' in '{pattern}': {e}"))?;
            lookbehinds.push(LookaroundClause { negated, re });
        }

        let mut lookaheads = Vec::with_capacity(la_specs.len());
        for (negated, sub) in la_specs {
            let wrapped = format!(r"\A(?:{sub})");
            let re = ByteRegex::new_multiline(wrapped.as_bytes(), case_insensitive, dot_all)
                .map_err(|e| format!("invalid lookahead '(?...)' in '{pattern}': {e}"))?;
            lookaheads.push(LookaroundClause { negated, re });
        }

        compiled_branches.push(LookaroundBranch {
            base,
            lookbehinds,
            lookaheads,
        });
    }

    Ok(compiled_branches)
}

fn read_confined_file_with_meta(file_path: &Path, max_file_bytes: u64) -> Option<LoadedFile> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(file_path).ok()?;
    let fmeta = file.metadata().ok()?;
    if !fmeta.is_file() || fmeta.len() > max_file_bytes {
        return None;
    }
    let len = fmeta.len();
    let mtime_nanos = fmeta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity((len as usize).min(1024 * 1024));
    file.read_to_end(&mut bytes).ok()?;
    Some(LoadedFile {
        len,
        mtime_nanos,
        bytes,
    })
}

const RGX_GREP_ALLOWED_ARGS: &[&str] = &[
    "pattern",
    "path",
    "paths",
    "mode",
    "max_edits",
    "case_mode",
    "case_insensitive",
    "multiline",
    "multiline_dotall",
    "glob",
    "exclude",
    "exclude_globs",
    "ext",
    "type",
    "filter",
    "context_lines",
    "max_tokens",
    "rank",
    "files_only",
    "count_only",
    "adapters",
    "tv_store",
    "read_mode",
    "verify_crc",
    "respect_gitignore",
    "max_matches",
    "max_per_file",
    "json_paths",
    "inline",
];

const RGX_MULTI_ALLOWED_ARGS: &[&str] = &[
    "patterns",
    "path",
    "paths",
    "mode",
    "max_edits",
    "case_mode",
    "case_insensitive",
    "multiline",
    "multiline_dotall",
    "glob",
    "exclude",
    "exclude_globs",
    "ext",
    "type",
    "filter",
    "context_lines",
    "max_tokens",
    "files_only",
    "count_only",
    "adapters",
    "respect_gitignore",
    "max_matches",
    "max_per_file",
    "inline",
];

const RGY_FILES_ALLOWED_ARGS: &[&str] = &[
    "query",
    "path",
    "root",
    "glob",
    "exclude",
    "exclude_globs",
    "pattern",
    "ext",
    "type",
    "limit",
    "respect_gitignore",
    "exclude_profile",
    "refresh",
    "inline",
];

const ARTIFACT_QUERY_ALLOWED_ARGS: &[&str] = &[
    "id",
    "mode",
    "path",
    "offset",
    "limit",
    "sliceStart",
    "sliceEnd",
    "query",
    "regex",
    "case_insensitive",
    "inline",
];

fn reject_unknown_args(
    tool_name: &str,
    args: Option<TapeValue<'_, '_>>,
    allowed: &[&str],
) -> Result<(), String> {
    let Some(val) = args else {
        return Ok(());
    };
    if !val.is_object() {
        return Ok(());
    }
    for (k, _) in val.object_iter() {
        if !allowed.contains(&k) {
            return Err(format!(
                "{tool_name}: unknown parameter '{k}'; allowed parameters: {}",
                allowed.join(", ")
            ));
        }
    }
    Ok(())
}

fn resolve_case_mode<'t, 'a>(args: Option<TapeValue<'t, 'a>>) -> &'t str {
    if let Some(m) = arg_str(args, "case_mode") {
        return m;
    }
    if let Some(ci) = args
        .and_then(|v| v.get("case_insensitive"))
        .and_then(|v| v.as_bool())
    {
        return if ci { "insensitive" } else { "sensitive" };
    }
    "smart"
}

fn map_type_alias(alias: &str) -> &[&str] {
    match alias {
        "rust" | "rs" => &["rs"],
        "py" | "python" => &["py"],
        "md" | "markdown" => &["md"],
        "js" | "javascript" => &["js", "mjs", "cjs"],
        "ts" | "typescript" => &["ts", "tsx"],
        "sh" | "shell" => &["sh", "bash", "zsh"],
        "yaml" | "yml" => &["yml", "yaml"],
        "cpp" | "c++" => &["cpp", "cc", "cxx", "hpp", "h"],
        "c" => &["c", "h"],
        "go" => &["go"],
        "java" => &["java"],
        "json" => &["json", "jsonl", "ndjson"],
        "toml" => &["toml"],
        "html" => &["html", "htm"],
        "css" => &["css"],
        "sql" => &["sql"],
        "xml" => &["xml"],
        _ => &[],
    }
}

fn parse_ext_or_type_list(args: Option<TapeValue<'_, '_>>) -> Vec<String> {
    let mut exts = parse_ext_list(arg_str(args, "ext"));
    if let Some(raw_type) = arg_str(args, "type") {
        for part in raw_type
            .split(',')
            .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        {
            let mapped = map_type_alias(&part);
            if mapped.is_empty() {
                if !exts.contains(&part) {
                    exts.push(part);
                }
            } else {
                for &m in mapped {
                    let s = m.to_string();
                    if !exts.contains(&s) {
                        exts.push(s);
                    }
                }
            }
        }
    }
    exts
}

fn expand_mcp_pattern(
    pattern: &str,
    mode: &str,
    case_mode: &str,
) -> Result<(String, bool), String> {
    let case_insensitive = match case_mode {
        "sensitive" => false,
        "insensitive" => true,
        _ => !pattern.chars().any(char::is_uppercase) && mode != "symbol",
    };
    let compiled_src = match mode {
        "literal" => re_escape(pattern),
        "regex" => pattern.to_string(),
        "symbol" => format!(
            r"(?-u:\b)(?:{DEFINES})(?:<[^>\n]*>)?[ \t*&]+(?:mut[ \t]+)?{}(?-u:\b)",
            re_escape(pattern)
        ),
        other => {
            return Err(format!(
                "unknown mode '{other}'; expected regex|literal|symbol"
            ));
        }
    };
    Ok((compiled_src, case_insensitive))
}

fn compile_mcp_pattern(
    pattern: &str,
    mode: &str,
    case_mode: &str,
    dot_all: bool,
) -> Result<ByteRegex, String> {
    let (compiled_src, case_insensitive) = expand_mcp_pattern(pattern, mode, case_mode)?;
    ByteRegex::new_multiline(compiled_src.as_bytes(), case_insensitive, dot_all)
        .map_err(|e| format!("invalid pattern '{pattern}': {e}"))
}

fn parse_ext_list(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or("")
        .split(',')
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn collect_confined_files_from_live_subtree(
    dir: &Path,
    live_root: &Path,
    live: &rgy_name_core::live::Live,
    policy: &SecurityPolicy,
    excludes: &[String],
    glob_pat: Option<&str>,
    exts: &[String],
    cap: usize,
    began: &Instant,
    timeout: Duration,
    req_cancel: &RequestCancel,
    timed_out: &mut bool,
) -> Result<Vec<PathBuf>, String> {
    let subtree_prefix = dir
        .strip_prefix(live_root)
        .ok()
        .map(display_path)
        .map(|s| s.replace('\\', "/").trim_matches('/').to_string())
        .filter(|s| !s.is_empty());
    let exclude_scope = if !excludes.is_empty() {
        WalkOptions {
            excludes: compile_exclude_patterns(excludes),
            ..WalkOptions::default()
        }
        .root_ignore_scope()
    } else {
        None
    };

    let idx = &live.base;
    let kinds = idx.kind();
    let mut buf = Vec::new();
    let mut files = Vec::new();
    let mut canon_dirs: HashMap<PathBuf, bool> = HashMap::new();
    let mut check_dir_confined = |d: &Path| -> bool {
        if let Some(&ok) = canon_dirs.get(d) {
            return ok;
        }
        let ok = policy.is_confined_and_safe(d);
        canon_dirs.insert(d.to_path_buf(), ok);
        ok
    };
    for (i, &kind) in kinds.iter().enumerate().take(idx.n).skip(1) {
        if i & 0xFF == 0 {
            if req_cancel.is_cancelled() {
                return Err(String::from("cancelled"));
            }
            if began.elapsed() >= timeout {
                *timed_out = true;
                break;
            }
        }
        if kind & 3 != 0 {
            continue; // skip directories, symlinks, and special files
        }
        idx.path(i, &mut buf);
        let rel = rgy_engine::console::spell(&buf);
        let rel_norm = rel.replace('\\', "/");
        let rel_from_live = rel_norm.trim_start_matches('/');
        let rel_clean = if let Some(ref prefix) = subtree_prefix {
            if let Some(rest) = rel_from_live.strip_prefix(prefix.as_str()) {
                if let Some(after_slash) = rest.strip_prefix('/') {
                    after_slash
                } else {
                    continue;
                }
            } else {
                continue;
            }
        } else {
            rel_from_live
        };
        if rel_clean.is_empty() {
            continue;
        }
        if let Some(ref sc) = exclude_scope
            && rgy_discovery::ignore::is_excluded_rel(
                &WalkOptions {
                    excludes: compile_exclude_patterns(excludes),
                    ..WalkOptions::default()
                },
                Some(sc.as_ref()),
                rel_clean.as_bytes(),
                false,
            )
        {
            continue;
        }
        let full = dir.join(rel_clean);
        if !exts.is_empty() {
            let ext_ok = full
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| exts.iter().any(|wanted| wanted.eq_ignore_ascii_case(e)));
            if !ext_ok {
                continue;
            }
        }
        if let Some(pat) = glob_pat
            && !glob_matches(pat, rel_clean)
            && !full
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| glob_matches(pat, n))
        {
            continue;
        }
        if policy.is_sensitive_path(&full) {
            continue;
        }
        let confined = if let Some(parent) = full.parent() {
            check_dir_confined(parent)
        } else {
            policy.is_confined_and_safe(&full)
        };
        if !confined {
            continue;
        }
        files.push(full);
        if files.len() >= cap {
            break;
        }
    }
    files.sort();
    Ok(files)
}

#[allow(clippy::too_many_arguments)]
fn filter_cached_file_list(
    dir: &Path,
    cache_root: &Path,
    cached_files: &[PathBuf],
    policy: &SecurityPolicy,
    excludes: &[String],
    glob_pat: Option<&str>,
    exts: &[String],
    cap: usize,
    began: &Instant,
    timeout: Duration,
    req_cancel: &RequestCancel,
    timed_out: &mut bool,
) -> Result<Vec<PathBuf>, String> {
    let exclude_opts = WalkOptions {
        excludes: compile_exclude_patterns(excludes),
        ..WalkOptions::default()
    };
    let exclude_scope = exclude_opts.root_ignore_scope();
    let is_subtree = dir != cache_root;
    let mut out = Vec::new();
    for (idx, full) in cached_files.iter().enumerate() {
        if idx & 0xFF == 0 {
            if req_cancel.is_cancelled() {
                return Err(String::from("cancelled"));
            }
            if began.elapsed() >= timeout {
                *timed_out = true;
                break;
            }
        }
        if is_subtree && !full.starts_with(dir) {
            continue;
        }
        let rel_clean = full
            .strip_prefix(dir)
            .ok()
            .map(display_path)
            .unwrap_or_else(|| display_path(full))
            .replace('\\', "/");
        if let Some(ref sc) = exclude_scope
            && rgy_discovery::ignore::is_excluded_rel(
                &exclude_opts,
                Some(sc.as_ref()),
                rel_clean.as_bytes(),
                false,
            )
        {
            continue;
        }
        if !exts.is_empty() {
            let ext_ok = full
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| exts.iter().any(|wanted| wanted.eq_ignore_ascii_case(e)));
            if !ext_ok {
                continue;
            }
        }
        if let Some(pat) = glob_pat
            && !glob_matches(pat, &rel_clean)
            && !full
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| glob_matches(pat, n))
        {
            continue;
        }
        if policy.is_sensitive_path(full) {
            continue;
        }
        out.push(full.clone());
        if out.len() >= cap {
            break;
        }
    }
    Ok(out)
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        let p = pattern.as_bytes();
        let t = text.as_bytes();
        let (mut pi, mut ti) = (0usize, 0usize);
        let (mut star_p, mut star_t) = (None, 0usize);
        while ti < t.len() {
            let tc = if t[ti] == b'\\' {
                b'/'
            } else {
                t[ti].to_ascii_lowercase()
            };
            if pi < p.len() {
                let pc = p[pi].to_ascii_lowercase();
                if pc == b'?' || pc == tc {
                    pi += 1;
                    ti += 1;
                    continue;
                }
                if pc == b'*' {
                    star_p = Some(pi);
                    star_t = ti;
                    pi += 1;
                    continue;
                }
            }
            if let Some(sp) = star_p {
                pi = sp + 1;
                star_t += 1;
                ti = star_t;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == b'*' {
            pi += 1;
        }
        return pi == p.len();
    }
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text
        .replace('\\', "/")
        .to_ascii_lowercase()
        .chars()
        .collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn is_likely_binary(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(8192)];
    rgx_core::memchr::memchr(0, head).is_some()
}

struct LineHit {
    line_no: usize,
    end_line: usize,
    byte_offset: usize,
    text: String,
    before: Vec<String>,
    after: Vec<String>,
}

/// How many matching lines of a file to keep, and whether to count the ones past that.
#[derive(Clone, Copy)]
struct LineCap {
    keep: usize,
    count_all: bool,
}

impl LineCap {
    fn listing(keep: usize) -> Self {
        Self {
            keep,
            count_all: false,
        }
    }

    fn count() -> Self {
        Self {
            keep: 0,
            count_all: true,
        }
    }

    fn wants_more(self, total: usize) -> bool {
        self.count_all || total <= self.keep
    }
}

#[derive(Default)]
struct FileHits {
    lines: Vec<LineHit>,
    /// Matching lines seen: exact under `LineCap::count`, else at most one past `keep`.
    total: usize,
}

impl FileHits {
    fn cut(&self) -> bool {
        self.total > self.lines.len()
    }

    fn push(&mut self, cap: LineCap, hit: impl FnOnce() -> LineHit) {
        self.total += 1;
        if self.lines.len() < cap.keep {
            self.lines.push(hit());
        }
    }
}

fn slice_utf8_prefix(bytes: &[u8], max_bytes: usize) -> std::borrow::Cow<'_, str> {
    if bytes.len() <= max_bytes {
        return String::from_utf8_lossy(bytes);
    }
    let mut end = max_bytes;
    if (bytes[end] & 0xC0) == 0x80 {
        let floor = end.saturating_sub(3);
        while end > floor && (bytes[end] & 0xC0) == 0x80 {
            end -= 1;
        }
    }
    String::from_utf8_lossy(&bytes[..end])
}

fn extract_context_lines(
    buf: &[u8],
    ls: usize,
    le: usize,
    context: usize,
) -> (Vec<String>, Vec<String>) {
    if context == 0 {
        return (Vec::new(), Vec::new());
    }
    let mut before = Vec::with_capacity(context);
    let mut cur_end = ls;
    for _ in 0..context {
        if cur_end == 0 {
            break;
        }
        let line_end = cur_end - 1;
        let prev_start = rgx_core::memchr::memrchr(b'\n', &buf[..line_end]).map_or(0, |p| p + 1);
        before.push(
            slice_utf8_prefix(&buf[prev_start..line_end], 500)
                .trim_end_matches('\r')
                .to_string(),
        );
        cur_end = prev_start;
    }
    before.reverse();

    let mut after = Vec::new();
    if le < buf.len() {
        let mut cur = le + 1;
        for _ in 0..context {
            if cur >= buf.len() {
                break;
            }
            let next_end =
                rgx_core::memchr::memchr(b'\n', &buf[cur..]).map_or(buf.len(), |p| cur + p);
            after.push(
                slice_utf8_prefix(&buf[cur..next_end], 500)
                    .trim_end_matches('\r')
                    .to_string(),
            );
            if next_end >= buf.len() {
                break;
            }
            cur = next_end + 1;
        }
    }
    (before, after)
}

fn format_mcp_hit_json(
    line_no: usize,
    end_line: usize,
    score: Option<f64>,
    sec_json: &str,
    safe_line: &str,
    ctx: Option<(&str, &str)>,
) -> String {
    let mut out = String::with_capacity(64 + safe_line.len() + sec_json.len());
    let _ = write!(out, "{{\"line\":{line_no}");
    if end_line > line_no {
        let _ = write!(out, ",\"endLine\":{end_line}");
    }
    if let Some(s) = score {
        let _ = write!(out, ",\"score\":{s:.3}");
    }
    out.push_str(sec_json);
    out.push_str(",\"text\":");
    push_quoted_json(&mut out, safe_line);
    if let Some((before_json, after_json)) = ctx {
        let _ = write!(out, ",\"before\":{before_json},\"after\":{after_json}");
    }
    out.push('}');
    out
}

fn match_lines_projected(
    matcher: &GrepMatcher,
    buf: &[u8],
    is_ndjson: bool,
    proj: &JsonProjection,
    prefilter: Option<&NdjsonPrefilter>,
    cap: LineCap,
) -> FileHits {
    let mut hits = FileHits::default();
    let is_fuzzy = matches!(matcher, GrepMatcher::Fuzzy { .. });
    let fold_ci = matches!(
        matcher,
        GrepMatcher::Fuzzy {
            case_insensitive: true,
            ..
        }
    );
    let mut folded_line = Vec::new();
    let _ = proj.project_bytes_each_with_prefilter(
        buf,
        is_ndjson,
        prefilter,
        true,
        false,
        |line_no, line_bytes| {
            if !cap.wants_more(hits.total) {
                return false;
            }
            let line = line_bytes.strip_suffix(b"\n").unwrap_or(line_bytes);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if is_fuzzy && line.is_empty() {
                return true;
            }
            let folded = if fold_ci {
                folded_line.clear();
                folded_line.extend(line.iter().map(u8::to_ascii_lowercase));
                Some(folded_line.as_slice())
            } else {
                None
            };
            if matcher.search_prepared(line, folded, 0).is_some() {
                hits.push(cap, || LineHit {
                    line_no,
                    end_line: line_no,
                    byte_offset: 0,
                    text: slice_utf8_prefix(line, 500).into_owned(),
                    before: Vec::new(),
                    after: Vec::new(),
                });
            }
            cap.wants_more(hits.total)
        },
    );
    hits
}

fn match_lines_ndjson_prefilter(
    matcher: &GrepMatcher,
    buf: &[u8],
    prefilter: &NdjsonPrefilter,
    cap: LineCap,
) -> FileHits {
    let mut hits = FileHits::default();
    let base_ptr = buf.as_ptr() as usize;
    let fold_ci = matches!(
        matcher,
        GrepMatcher::Fuzzy {
            case_insensitive: true,
            ..
        }
    );
    let mut folded_line = Vec::new();
    prefilter.scan_each(buf, true, |line_no, slice| {
        if !cap.wants_more(hits.total) {
            return false;
        }
        let line = slice.strip_suffix(b"\n").unwrap_or(slice);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let folded = if fold_ci {
            folded_line.clear();
            folded_line.extend(line.iter().map(u8::to_ascii_lowercase));
            Some(folded_line.as_slice())
        } else {
            None
        };
        if matcher.search_prepared(line, folded, 0).is_some() {
            let byte_offset = (slice.as_ptr() as usize).saturating_sub(base_ptr);
            hits.push(cap, || LineHit {
                line_no,
                end_line: line_no,
                byte_offset,
                text: slice_utf8_prefix(line, 400).into_owned(),
                before: Vec::new(),
                after: Vec::new(),
            });
        }
        cap.wants_more(hits.total)
    });
    hits
}

fn match_fuzzy_lines_with_context(
    matcher: &GrepMatcher,
    buf: &[u8],
    cap: LineCap,
    context: usize,
) -> FileHits {
    let mut hits = FileHits::default();
    if buf.is_empty() {
        return hits;
    }
    let fold_ci = matches!(
        matcher,
        GrepMatcher::Fuzzy {
            case_insensitive: true,
            ..
        }
    );
    let mut folded_line = Vec::new();
    let mut ls = 0usize;
    let mut line_no = 1usize;
    while ls < buf.len() && cap.wants_more(hits.total) {
        let le = rgx_core::memchr::memchr(b'\n', &buf[ls..]).map_or(buf.len(), |p| ls + p);
        let raw_line = buf[ls..le].strip_suffix(b"\r").unwrap_or(&buf[ls..le]);
        if !raw_line.is_empty() {
            let folded = if fold_ci {
                folded_line.clear();
                folded_line.extend(raw_line.iter().map(u8::to_ascii_lowercase));
                Some(folded_line.as_slice())
            } else {
                None
            };
            if matcher.search_prepared(raw_line, folded, 0).is_some() {
                if hits.lines.len() >= cap.keep {
                    hits.total += 1;
                } else {
                    let text = slice_utf8_prefix(raw_line, 500).into_owned();
                    let (before, after) = extract_context_lines(buf, ls, le, context);
                    hits.push(cap, || LineHit {
                        line_no,
                        end_line: line_no,
                        byte_offset: ls,
                        text,
                        before,
                        after,
                    });
                }
            }
        }
        if le >= buf.len() {
            break;
        }
        ls = le + 1;
        line_no += 1;
    }
    hits
}

fn match_lines_with_context(
    matcher: &GrepMatcher,
    buf: &[u8],
    cap: LineCap,
    context: usize,
    multiline: bool,
) -> FileHits {
    if matches!(matcher, GrepMatcher::Fuzzy { .. }) {
        return match_fuzzy_lines_with_context(matcher, buf, cap, context);
    }
    let mut hits = FileHits::default();
    let mut last_line_start = usize::MAX;
    let mut prev_ls = 0usize;
    let mut prev_line_no = 1usize;
    let mut at = 0usize;
    while at <= buf.len() && cap.wants_more(hits.total) {
        let Some((m_start, m_end)) = matcher.search_prepared(buf, None, at) else {
            break;
        };
        let ls = rgx_core::memchr::memrchr(b'\n', &buf[..m_start]).map_or(0, |p| p + 1);
        if ls != last_line_start {
            last_line_start = ls;
            if !multiline {
                let le = rgx_core::memchr::memchr(b'\n', &buf[m_start..])
                    .map_or(buf.len(), |p| m_start + p);
                if hits.lines.len() >= cap.keep {
                    hits.total += 1;
                } else {
                    let line_no = prev_line_no
                        + rgx_core::memchr::memchr_iter(b'\n', &buf[prev_ls..ls]).count();
                    prev_ls = ls;
                    prev_line_no = line_no;
                    let text = slice_utf8_prefix(&buf[ls..le], 500)
                        .trim_end_matches('\r')
                        .to_string();
                    let (before, after) = extract_context_lines(buf, ls, le, context);
                    hits.push(cap, || LineHit {
                        line_no,
                        end_line: line_no,
                        byte_offset: ls,
                        text,
                        before,
                        after,
                    });
                }
                if le >= buf.len() {
                    break;
                }
                at = m_end.max(le + 1);
                continue;
            }
            if hits.lines.len() >= cap.keep {
                hits.total += 1;
                at = if m_end > m_start { m_end } else { m_start + 1 };
                continue;
            }
            let line_no =
                prev_line_no + rgx_core::memchr::memchr_iter(b'\n', &buf[prev_ls..ls]).count();
            prev_ls = ls;
            prev_line_no = line_no;
            let last_byte = if m_end > m_start { m_end - 1 } else { m_start };
            let end_line =
                line_no + rgx_core::memchr::memchr_iter(b'\n', &buf[m_start..last_byte]).count();
            let le = rgx_core::memchr::memchr(b'\n', &buf[last_byte..])
                .map_or(buf.len(), |p| last_byte + p);
            let raw = slice_utf8_prefix(&buf[ls..le], 4000);
            let text = raw.replace("\r\n", "\n").trim_end_matches('\r').to_string();
            let (before, after) = extract_context_lines(buf, ls, le, context);
            hits.push(cap, || LineHit {
                line_no,
                end_line,
                byte_offset: ls,
                text,
                before,
                after,
            });
        }
        at = if m_end > m_start { m_end } else { m_start + 1 };
    }
    hits
}

fn mcp_sensitive_exclude_globs(allow_sensitive_files: bool) -> Vec<String> {
    if allow_sensitive_files {
        return Vec::new();
    }
    [
        "!.env",
        "!.env.*",
        "!**/.env",
        "!**/.env.*",
        "!*.pem",
        "!*.key",
        "!*.p12",
        "!*.pfx",
        "!*.kdbx",
        "!*.jks",
        "!*.keystore",
        "!*.ovpn",
        "!*.ppk",
        "!**/.ssh/**",
        "!**/.aws/**",
        "!**/.kube/**",
        "!**/.gnupg/**",
        "!**/.docker/config.json",
        "!**/id_rsa",
        "!**/id_rsa.*",
        "!**/id_ed25519",
        "!**/id_ed25519.*",
        "!**/id_ecdsa",
        "!**/id_dsa",
        "!**/authorized_keys",
        "!**/credentials",
        "!**/credentials.json",
        "!**/secrets.json",
        "!**/secrets.yaml",
        "!**/secrets.yml",
        "!**/service-account*.json",
        "!**/.netrc",
        "!**/.npmrc",
        "!**/.pypirc",
        "!**/.git-credentials",
        "!**/.htpasswd",
        "!**/shadow",
        "!**/master.key",
        "!**/token",
        "!**/serve.token",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

fn re_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        if matches!(
            c,
            '\\' | '.'
                | '+'
                | '*'
                | '?'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '^'
                | '$'
                | '|'
                | '#'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn encode_id(val: &TapeValue<'_, '_>) -> String {
    match val.node() {
        tanukijson::TapeNode::Null => String::from("null"),
        tanukijson::TapeNode::StrBorrowed { .. } | tanukijson::TapeNode::StrOwned { .. } => {
            let mut out = String::new();
            push_quoted_json(&mut out, val.as_str().unwrap_or(""));
            out
        }
        tanukijson::TapeNode::I64(i) => i.to_string(),
        tanukijson::TapeNode::U64(u) => u.to_string(),
        tanukijson::TapeNode::F64(f) => format!("{f:?}"),
        _ => String::from("null"),
    }
}

fn arg_str<'t, 'a>(args: Option<TapeValue<'t, 'a>>, key: &str) -> Option<&'t str> {
    args.and_then(|v| v.get(key)).and_then(|v| v.as_str())
}

fn arg_bool(args: Option<TapeValue<'_, '_>>, key: &str, default: bool) -> bool {
    args.and_then(|v| v.get(key))
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

fn arg_u64(args: Option<TapeValue<'_, '_>>, key: &str, default: u64) -> u64 {
    args.and_then(|v| v.get(key))
        .and_then(|v| v.as_u64())
        .unwrap_or(default)
}

fn arg_f64(args: Option<TapeValue<'_, '_>>, key: &str, default: f64) -> f64 {
    args.and_then(|v| v.get(key))
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite())
        .unwrap_or(default)
}

fn arg_opt_usize(args: Option<TapeValue<'_, '_>>, key: &str) -> Option<usize> {
    args.and_then(|v| v.get(key))
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
}

fn arg_str_array<'t, 'a>(
    args: Option<TapeValue<'t, 'a>>,
    key: &str,
) -> Result<Vec<&'t str>, String> {
    let Some(arr_val) = args.and_then(|v| v.get(key)) else {
        return Err(format!("missing required string array '{key}'"));
    };
    if !arr_val.is_array() {
        return Err(format!("parameter '{key}' must be an array of strings"));
    }
    let mut out = Vec::with_capacity(arr_val.len());
    for item in arr_val.array_iter() {
        let Some(s) = item.as_str() else {
            return Err(format!("parameter '{key}' items must all be strings"));
        };
        out.push(s);
    }
    Ok(out)
}

fn parse_json_paths_arg(
    args: Option<TapeValue<'_, '_>>,
    key: &str,
) -> Result<Option<Vec<String>>, String> {
    let Some(val) = args.and_then(|v| v.get(key)) else {
        return Ok(None);
    };
    if let Some(s) = val.as_str() {
        let paths: Vec<String> = s
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        return Ok((!paths.is_empty()).then_some(paths));
    }
    if val.is_array() {
        let mut out = Vec::with_capacity(val.len());
        for item in val.array_iter() {
            let Some(s) = item.as_str() else {
                return Err(format!("parameter '{key}' items must all be strings"));
            };
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        return Ok((!out.is_empty()).then_some(out));
    }
    Err(format!(
        "parameter '{key}' must be a string or array of strings"
    ))
}

fn build_tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "rgx_grep",
            exposure: "direct",
            description: "Search content inside confined files AND embedded rgx adapters (PDF, Office, ZIP/7z/RAR/tar archives, SQLite/CBOR/MsgPack, ONNX/TFLite, USD, PCAP/EVTX, Mail) using regex, literal, or symbol patterns, with relevance ranking, token budgeting (`max_tokens`), structural section tags, context lines, glob/ext/rgx-filter DSL, and automatic secret redaction.",
            tags: "regex grep literal symbol search pdf zip archive content filter max_tokens rank section",
            params: vec![
                (
                    "pattern",
                    "string",
                    "Regex, literal, or symbol pattern to search.",
                ),
                (
                    "path",
                    "string",
                    "Confined file or directory path (default: confined root).",
                ),
                (
                    "paths",
                    "string[]",
                    "Optional array of confined file or directory paths to search together.",
                ),
                (
                    "mode",
                    "string",
                    "Match mode: regex (default), literal, symbol, or fuzzy.",
                ),
                (
                    "max_edits",
                    "integer",
                    "Max Levenshtein edit distance when mode='fuzzy' (1..=3, default: 1).",
                ),
                (
                    "case_mode",
                    "string",
                    "Case handling: smart (default), sensitive, or insensitive.",
                ),
                (
                    "multiline",
                    "boolean",
                    "Enable multiline regex matching (-U): patterns may match across newlines and return full multi-line spans (default: false).",
                ),
                (
                    "multiline_dotall",
                    "boolean",
                    "Allow '.' to match newlines (implies multiline=true, equivalent to --multiline-dotall).",
                ),
                (
                    "glob",
                    "string",
                    "Optional filename/relative path glob (*, ?).",
                ),
                (
                    "exclude",
                    "string[]",
                    "Gitignore-style directory/file patterns pruned during walk (e.g. ['data/oeis/**', '*.min.js']).",
                ),
                (
                    "exclude_globs",
                    "string[]",
                    "Alias for 'exclude': gitignore-style directory/file exclusion patterns.",
                ),
                (
                    "ext",
                    "string",
                    "Comma-separated extensions (e.g. 'rs,md,pdf').",
                ),
                (
                    "filter",
                    "string",
                    "Optional rgx filter DSL (e.g. 'ext:pdf AND mime:application/pdf').",
                ),
                (
                    "context_lines",
                    "integer",
                    "Context lines before/after each hit (0..=10).",
                ),
                (
                    "max_tokens",
                    "integer",
                    "Token budget ceiling (~4 bytes/token). Enables relevance ranking when set.",
                ),
                (
                    "rank",
                    "boolean",
                    "Rank matches by relevance score (match density & section match) instead of walk order.",
                ),
                (
                    "files_only",
                    "boolean",
                    "Return only matching file paths and hit counts.",
                ),
                (
                    "count_only",
                    "boolean",
                    "Return only per-file match counts: every match, for up to max_matches files.",
                ),
                (
                    "adapters",
                    "boolean",
                    "Decode PDF/Office/archive files via embedded rgx adapters (default: policy setting).",
                ),
                (
                    "tv_store",
                    "string",
                    "Optional confined TV pack-store directory for high-throughput packed search.",
                ),
                (
                    "read_mode",
                    "string",
                    "TV pack read strategy: mmap (default, pooled), pooled, buffered, or serial.",
                ),
                (
                    "verify_crc",
                    "boolean",
                    "Verify manifest CRC32 when reading TV store metadata (default: true; false skips verification).",
                ),
                (
                    "respect_gitignore",
                    "boolean",
                    "Respect .gitignore when walking directories (default: true).",
                ),
                (
                    "max_matches",
                    "integer",
                    "Maximum matched lines across files (1..=500, default: 50).",
                ),
                (
                    "max_per_file",
                    "integer",
                    "Maximum matched lines per file (1..=100, default: 10).",
                ),
                (
                    "json_paths",
                    "string[]",
                    "Optional dot-paths or RFC 6901 JSON Pointers (or comma-separated string) to project from .json/.jsonl/.ndjson files before matching.",
                ),
                (
                    "inline",
                    "boolean",
                    "Bypass artifact spill even for large outputs.",
                ),
            ],
            required: vec!["pattern"],
        },
        ToolSpec {
            name: "rgx_multi_search",
            exposure: "direct",
            description: "Evaluate 1..=32 independent regex, literal, or symbol patterns in ONE confined walk and ONE adapter extraction pass per file, with structural section tags and combined `max_tokens` budgeting.",
            tags: "multi search batch patterns walk once adapter single pass max_tokens",
            params: vec![
                (
                    "patterns",
                    "string[]",
                    "List of 1..=32 non-empty patterns to evaluate in a single pass.",
                ),
                (
                    "path",
                    "string",
                    "Confined file or directory path (default: confined root).",
                ),
                (
                    "paths",
                    "string[]",
                    "Optional array of confined file or directory paths to search together.",
                ),
                (
                    "mode",
                    "string",
                    "Match mode: regex (default), literal, symbol, or fuzzy.",
                ),
                (
                    "max_edits",
                    "integer",
                    "Max Levenshtein edit distance when mode='fuzzy' (1..=3, default: 1).",
                ),
                (
                    "case_mode",
                    "string",
                    "Case handling: smart (default), sensitive, or insensitive.",
                ),
                (
                    "multiline",
                    "boolean",
                    "Enable multiline regex matching (-U): patterns may match across newlines and return full multi-line spans (default: false).",
                ),
                (
                    "multiline_dotall",
                    "boolean",
                    "Allow '.' to match newlines (implies multiline=true, equivalent to --multiline-dotall).",
                ),
                (
                    "glob",
                    "string",
                    "Optional filename/relative path glob (*, ?).",
                ),
                (
                    "exclude",
                    "string[]",
                    "Gitignore-style directory/file patterns pruned during walk (e.g. ['data/oeis/**', '*.min.js']).",
                ),
                (
                    "exclude_globs",
                    "string[]",
                    "Alias for 'exclude': gitignore-style directory/file exclusion patterns.",
                ),
                (
                    "ext",
                    "string",
                    "Comma-separated extensions (e.g. 'rs,md,pdf').",
                ),
                ("filter", "string", "Optional rgx filter DSL expression."),
                (
                    "context_lines",
                    "integer",
                    "Context lines before/after each hit (0..=10).",
                ),
                (
                    "files_only",
                    "boolean",
                    "Return only matching paths per pattern.",
                ),
                (
                    "count_only",
                    "boolean",
                    "Return only per-file match counts per pattern: every match, for up to max_matches files.",
                ),
                (
                    "adapters",
                    "boolean",
                    "Decode files via embedded rgx adapters (default: policy setting).",
                ),
                (
                    "respect_gitignore",
                    "boolean",
                    "Respect .gitignore when walking directories (default: true).",
                ),
                (
                    "max_matches",
                    "integer",
                    "Maximum matches per pattern (1..=500, default: 50).",
                ),
                (
                    "max_per_file",
                    "integer",
                    "Maximum matches per file per pattern (1..=100, default: 10).",
                ),
                (
                    "max_tokens",
                    "integer",
                    "Combined token budget ceiling across all patterns (~4 bytes/token).",
                ),
                (
                    "inline",
                    "boolean",
                    "Bypass artifact spill even for large outputs.",
                ),
            ],
            required: vec!["patterns"],
        },
        ToolSpec {
            name: "rgx_outline",
            exposure: "direct",
            description: "Return a fast structural table of contents (headings, PDF pages, Office sheets/slides, SQLite tables, code declarations, archive members) for a confined file without dumping raw content.",
            tags: "outline toc structure sections headings pages sheets tables declarations",
            params: vec![
                ("path", "string", "Confined file path to map."),
                ("format", "string", "Output format: json (default) or text."),
                (
                    "inline",
                    "boolean",
                    "Bypass artifact spill even for large outputs.",
                ),
            ],
            required: vec!["path"],
        },
        ToolSpec {
            name: "rgx_inspect",
            exposure: "direct",
            description: "Inspect a confined file's claimed rgx adapters, metadata facts (for `filter` DSL), and bounded 12-line readable text preview, or full structural outline with `outline=true`.",
            tags: "inspect triage preview adapters facts outline metadata",
            params: vec![
                ("path", "string", "Confined file path to inspect."),
                (
                    "outline",
                    "boolean",
                    "Return compact structural TOC instead of preview (default: false).",
                ),
                ("format", "string", "Output format: json (default) or text."),
                (
                    "inline",
                    "boolean",
                    "Bypass artifact spill even for large outputs.",
                ),
            ],
            required: vec!["path"],
        },
        ToolSpec {
            name: "rgx_tv",
            exposure: "direct",
            description: "High-throughput embedded rgx TV pack store: build (with optional `pre_extract` of archives/docs/models), update, inspect CRC32 packs, or search prepared .tvp stores with confined path and secret redaction.",
            tags: "tv pack store build update inspect search pre_extract high throughput mmap buffered",
            params: vec![
                (
                    "action",
                    "string",
                    "Required action: build, update, inspect, search, compact, seal, or hot_tail.",
                ),
                (
                    "store",
                    "string",
                    "Confined TV pack-store directory (default: server --tv-dir if set).",
                ),
                (
                    "path",
                    "string",
                    "Confined file path for action='hot_tail'.",
                ),
                (
                    "rel_path",
                    "string",
                    "Optional relative path inside the TV store for action='hot_tail'.",
                ),
                (
                    "root",
                    "string",
                    "Confined corpus root directory for build or update (default: first confined root).",
                ),
                ("pattern", "string", "Search pattern when action='search'."),
                (
                    "mode",
                    "string",
                    "Match mode for search: regex (default), literal, or symbol.",
                ),
                (
                    "case_mode",
                    "string",
                    "Case handling: smart (default), sensitive, or insensitive.",
                ),
                (
                    "read_mode",
                    "string",
                    "TV pack read mode: mmap (default, pooled), pooled, buffered, or serial.",
                ),
                (
                    "glob",
                    "string",
                    "Glob filter for build/update ingestion or search file filtering.",
                ),
                (
                    "ext",
                    "string",
                    "Comma-separated extensions for search filtering.",
                ),
                (
                    "pack_size_mb",
                    "integer",
                    "Target pack size in MiB for build (default: 16).",
                ),
                (
                    "pre_extract",
                    "boolean",
                    "Pre-extract adapter-claimed containers/docs into packs during build/update (default: false).",
                ),
                (
                    "max_pre_extract_ratio",
                    "integer",
                    "Ceiling expansion ratio for pre_extract per file (default: 16; 0 disables).",
                ),
                (
                    "max_pre_extract_bytes",
                    "string",
                    "Hard extracted byte ceiling per file for pre_extract (default: '32m'; '0' disables).",
                ),
                (
                    "max_depth",
                    "integer",
                    "Max traversal depth for build/update.",
                ),
                (
                    "hidden",
                    "boolean",
                    "Include hidden files during build/update.",
                ),
                (
                    "no_ignore",
                    "boolean",
                    "Ignore .gitignore during build/update.",
                ),
                (
                    "compact",
                    "boolean",
                    "Reclaim superseded payloads during update.",
                ),
                (
                    "validate",
                    "boolean",
                    "Stat manifest files to report stale entries on search.",
                ),
                (
                    "verify_crc",
                    "boolean",
                    "Verify manifest CRC32 before search (default: true; false skips verification for trusted read-only stores).",
                ),
                (
                    "min_waste",
                    "number",
                    "Minimum dead-byte ratio (0.0..=1.0, default: 0.0) for action='compact'.",
                ),
                (
                    "stats",
                    "boolean",
                    "Include StageTimes and MappedStore pool counters on action='search'.",
                ),
                (
                    "text",
                    "boolean",
                    "Search binary files marked at build time.",
                ),
                (
                    "max_filesize",
                    "string",
                    "Skip files larger than N (e.g. '10m') on search.",
                ),
                (
                    "context_lines",
                    "integer",
                    "Context lines (0..=10) on search.",
                ),
                (
                    "max_tokens",
                    "integer",
                    "Token budget ceiling (~4 bytes/token) on search.",
                ),
                (
                    "files_only",
                    "boolean",
                    "Return only matching paths on search.",
                ),
                (
                    "count_only",
                    "boolean",
                    "Return only per-file match counts on search.",
                ),
                (
                    "max_matches",
                    "integer",
                    "Maximum matched lines across files (1..=500, default: 50).",
                ),
                (
                    "max_per_file",
                    "integer",
                    "Maximum matched lines per file (1..=100, default: 10).",
                ),
                (
                    "inline",
                    "boolean",
                    "Bypass artifact spill even for large outputs.",
                ),
            ],
            required: vec!["action"],
        },
        ToolSpec {
            name: "rgx_facts",
            exposure: "direct",
            description: "Inspect a confined file's metadata facts OR build/query a directory-level .rgx-facts.jsonl + Venturi Tier 2 columnar index with an optional rgx filter DSL.",
            tags: "facts metadata filter adapter inspect mime pdf archive venturi index",
            params: vec![
                (
                    "path",
                    "string",
                    "Confined file or directory path (file inspects single file; directory queries/builds .rgx-facts.jsonl + .venturi).",
                ),
                (
                    "filter",
                    "string",
                    "Optional rgx filter DSL expression (e.g. 'ext:pdf AND size>100').",
                ),
                (
                    "build_index",
                    "boolean",
                    "For directory path: rebuild .rgx-facts.jsonl + .venturi sidecar before querying (default: true if missing).",
                ),
                (
                    "index_path",
                    "string",
                    "Optional confined path for .rgx-facts.jsonl (default: <dir>/.rgx-facts.jsonl).",
                ),
                (
                    "verify_crc",
                    "boolean",
                    "Verify Venturi sidecar stripe CRCs (default: true).",
                ),
                (
                    "max_results",
                    "integer",
                    "Max records returned for directory queries (1..=500, default: 100).",
                ),
                (
                    "glob",
                    "string",
                    "Optional filename/relative path glob when building a directory index.",
                ),
                (
                    "ext",
                    "string",
                    "Comma-separated extensions when building a directory index.",
                ),
                (
                    "respect_gitignore",
                    "boolean",
                    "Respect .gitignore when walking directory to build index (default: true).",
                ),
                (
                    "headers_only",
                    "boolean",
                    "Query only (path, size, mtime) headers via Venturi column pruning (default: false).",
                ),
                (
                    "inline",
                    "boolean",
                    "Bypass artifact spill even for large outputs.",
                ),
            ],
            required: vec!["path"],
        },
        ToolSpec {
            name: "rgy_files",
            exposure: "direct",
            description: "Fast filename, extension, glob, and path discovery using rgy's indexed name engine inside confined roots.",
            tags: "files fd find name path glob ext index",
            params: vec![
                (
                    "query",
                    "string",
                    "rgy name query (e.g. '.rs !test', \"'Cargo.toml\", 'ext:pdf').",
                ),
                ("path", "string", "Confined directory root to enumerate."),
                (
                    "glob",
                    "string",
                    "Optional filename/relative path glob (*, ?).",
                ),
                (
                    "exclude",
                    "string[]",
                    "Gitignore-style directory/file patterns pruned during walk (e.g. ['data/oeis/**', '*.min.js']).",
                ),
                (
                    "exclude_globs",
                    "string[]",
                    "Alias for 'exclude': gitignore-style directory/file exclusion patterns.",
                ),
                (
                    "ext",
                    "string",
                    "Comma-separated extensions (e.g. 'rs,md,pdf').",
                ),
                ("limit", "integer", "Maximum hits (1..=500, default: 50)."),
                (
                    "respect_gitignore",
                    "boolean",
                    "Respect .gitignore (default: true).",
                ),
                (
                    "exclude_profile",
                    "string",
                    "Exclusion profile: dev (default), cloud, dev,cloud, all, or none.",
                ),
                (
                    "refresh",
                    "boolean",
                    "Bypass short-lived snapshot cache and re-walk filesystem (default: false).",
                ),
            ],
            required: vec![],
        },
        ToolSpec {
            name: "rgy_retrieve",
            exposure: "direct",
            description: "Search the prebuilt rgy semantic/lexical/exact index (hybrid RRF + Tesla Valve exact routing, exact TV diodic, semantic ANN, or BM25 lexical) with multilingual language preference (`lang_order` like 'pt-BR,en') and optional cross-encoder reranking.",
            tags: "semantic hybrid exact tesla valve lexical bm25 multilingual rerank retrieve",
            params: vec![
                (
                    "query",
                    "string",
                    "Natural language, quoted exact phrase, regex, or symbol retrieval query.",
                ),
                (
                    "mode",
                    "string",
                    "hybrid (default), exact, semantic, or lexical.",
                ),
                (
                    "lang_order",
                    "string",
                    "Comma-separated BCP-47 language preference (e.g. 'pt-BR,en' or 'auto').",
                ),
                (
                    "rerank",
                    "boolean",
                    "Enable cross-encoder reranking over top candidates.",
                ),
                ("limit", "integer", "Maximum chunks (1..=100, default: 20)."),
                ("inline", "boolean", "Bypass artifact spill."),
            ],
            required: vec!["query"],
        },
        ToolSpec {
            name: "tool_search",
            exposure: "direct",
            description: "Discover built-in rgy/rgx MCP tools by keyword or wildcard (e.g. 'rgx_*', 'extract pdf archive') when running in compact profile.",
            tags: "rag discover tools compact search",
            params: vec![
                (
                    "query",
                    "string",
                    "Keywords or tool wildcard (e.g. 'rgx_*', 'status').",
                ),
                ("top_k", "integer", "Max results (1..=20, default: 6)."),
                (
                    "include_schema",
                    "boolean",
                    "Include full JSON inputSchema for matches.",
                ),
            ],
            required: vec!["query"],
        },
        ToolSpec {
            name: "artifact_query",
            exposure: "direct",
            description: "List or inspect spilled large tool results (`art-XXXX`) by MRU list, structural stats, line/array slice, dot/bracket JSON path, or regex/BM25 search.",
            tags: "artifact spill list slice path search stats context",
            params: vec![
                (
                    "id",
                    "string",
                    "Artifact handle returned when output exceeded max_inline_bytes (omit for mode='list').",
                ),
                (
                    "mode",
                    "string",
                    "list (when id omitted), stats (default with id), slice, path, or search.",
                ),
                (
                    "path",
                    "string",
                    "Dot/bracket JSON path or array target (e.g. 'files[0].matches').",
                ),
                ("offset", "integer", "0-based start offset for slice."),
                (
                    "limit",
                    "integer",
                    "Max items/lines for slice or search (default: 20, max: 200).",
                ),
                (
                    "query",
                    "string",
                    "Keyword or regex pattern when mode='search'.",
                ),
                (
                    "regex",
                    "boolean",
                    "Treat 'query' as regex when mode='search'.",
                ),
                (
                    "case_insensitive",
                    "boolean",
                    "ASCII case-insensitive search when mode='search' (default: false).",
                ),
            ],
            required: vec![],
        },
        ToolSpec {
            name: "rgx_formats",
            exposure: "deferred",
            description: "List enabled in-process rgx format adapters, supported extensions (PDF, Office, ZIP/7z/RAR, ONNX/TFLite/CoreML, CBOR/MsgPack/FlatGeobuf, USD, PCAP/EVTX/Journal), and readiness status.",
            tags: "formats adapters extensions onnx cbor pcap usd evtx class pyc",
            params: vec![(
                "query",
                "string",
                "Optional substring filter for adapter name or file extension.",
            )],
            required: vec![],
        },
        ToolSpec {
            name: "rgx_extract",
            exposure: "deferred",
            description: "Extract paginated readable text or archive members from PDF, Office documents, ZIP/7z/RAR/tar archives, SQLite, Mail, or plain source files via embedded rgx adapters.",
            tags: "extract read pdf docx xlsx zip 7z rar sqlite adapter member",
            params: vec![
                ("path", "string", "Confined file path to extract."),
                (
                    "member",
                    "string",
                    "Optional case-insensitive substring filter for archive members.",
                ),
                (
                    "offset_lines",
                    "integer",
                    "0-based starting line offset per document.",
                ),
                (
                    "max_lines",
                    "integer",
                    "Max lines per document (1..=500, default: 120).",
                ),
                (
                    "max_chars",
                    "integer",
                    "Max characters per document (default: 16000).",
                ),
                (
                    "json_paths",
                    "string[]",
                    "Optional dot-paths or RFC 6901 JSON Pointers to extract selectively from .json/.jsonl/.ndjson files.",
                ),
                ("inline", "boolean", "Bypass artifact spill."),
            ],
            required: vec!["path"],
        },
        ToolSpec {
            name: "rgy_status",
            exposure: "deferred",
            description: "Report effective Security 3-Lite policy, host RAM budget, artifact store telemetry, index coverage/majority language, and embedded rgx adapter families.",
            tags: "status health index security ram adapters telemetry",
            params: vec![],
            required: vec![],
        },
        ToolSpec {
            name: "rgy_policy",
            exposure: "deferred",
            description: "Read ('get') or update ('set', blocked when --mcp-lock-config is active) mutable runtime MCP policy parameters without weakening confinement or redaction.",
            tags: "policy security lock config timeout inline",
            params: vec![
                ("action", "string", "get (default) or set."),
                (
                    "max_inline_bytes",
                    "integer",
                    "Threshold before spilling responses to ArtifactStore.",
                ),
                (
                    "timeout_ms",
                    "integer",
                    "Per-call timeout budget in milliseconds.",
                ),
                (
                    "default_lang_order",
                    "string",
                    "Default language preference for rgy_retrieve.",
                ),
                (
                    "adapters_enabled",
                    "boolean",
                    "Enable/disable embedded rgx format adapters.",
                ),
            ],
            required: vec![],
        },
        ToolSpec {
            name: "tool_call",
            exposure: "deferred",
            description: "Invoke any built-in tool (including deferred tools discovered via tool_search) by name and arguments object.",
            tags: "dispatch invoke deferred compact",
            params: vec![
                (
                    "name",
                    "string",
                    "Target tool name (e.g. 'rgx_extract', 'rgy_status').",
                ),
                (
                    "arguments",
                    "object",
                    "Arguments object for the target tool.",
                ),
            ],
            required: vec!["name"],
        },
    ]
}

fn tool_descriptor_json(spec: &ToolSpec) -> String {
    format!(
        "{{\"name\":\"{}\",\"description\":\"{}\",\"inputSchema\":{}}}",
        escape_json_string(spec.name),
        escape_json_string(spec.description),
        tool_schema_json(spec)
    )
}

fn tool_schema_json(spec: &ToolSpec) -> String {
    let mut out = String::from("{\"type\":\"object\",\"properties\":{");
    for (i, (prop, kind, doc)) in spec.params.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        if *kind == "string[]" {
            out.push_str(&format!(
                "\"{}\":{{\"type\":\"array\",\"items\":{{\"type\":\"string\"}},\"description\":\"{}\"}}",
                escape_json_string(prop),
                escape_json_string(doc)
            ));
        } else {
            out.push_str(&format!(
                "\"{}\":{{\"type\":\"{}\",\"description\":\"{}\"}}",
                escape_json_string(prop),
                escape_json_string(kind),
                escape_json_string(doc)
            ));
        }
    }
    out.push_str("},\"required\":[");
    for (i, req) in spec.required.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('"');
        out.push_str(&escape_json_string(req));
        out.push('"');
    }
    out.push_str("]}");
    out
}

const ROUTING_RESOURCE_MD: &str = "\
# rgy MCP Routing Table (Zero External rgx Needed)

| Legacy External Command | Use rgy MCP Tool Instead | Key Arguments |
|---|---|---|
| `rgx \"fn \\w+\" src/` | `rgx_grep` | `pattern: \"fn \\w+\", path: \"src\", mode: \"regex\", max_tokens: 2000` |
| Multiple separate `rgx` calls | `rgx_multi_search` | `patterns: [\"TODO\", \"FIXME\"], path: \"src\", max_tokens: 2000` |
| `rgx -F \"exact(\" .` | `rgx_grep` | `pattern: \"exact(\", mode: \"literal\"` |
| `rgx -U \"alpha.*\\nbeta\" .` | `rgx_grep` | `pattern: \"alpha.*\\nbeta\", multiline: true` (`multiline_dotall: true` for `--multiline-dotall`) |
| `rgx -l \"TODO\" .` | `rgx_grep` | `pattern: \"TODO\", files_only: true` |
| `rgx -c \"ERROR\" logs/` | `rgx_grep` | `pattern: \"ERROR\", path: \"logs\", count_only: true` |
| `rgx \"invoice\" docs.pdf` | `rgx_grep` | `pattern: \"invoice\", path: \"docs.pdf\"` (adapters on by default) |
| `rgx --outline spec.pdf` | `rgx_outline` | `path: \"spec.pdf\"` |
| `rgx --inspect bundle.zip` | `rgx_inspect` | `path: \"bundle.zip\"` (`outline: true` for TOC) |
| `rgx --formats` | `rgx_formats` | `query: \"onnx\"` |
| `rgx --facts doc.pdf --filter ...` | `rgx_facts` | `path: \"doc.pdf\", filter: \"ext:pdf AND ...\"` |
| `rgx-tv build --pre-extract ...` | `rgx_tv` | `action: \"build\", pre_extract: true` |
| Read PDF / DOCX / ZIP / SQLite text | `rgx_extract` | `path: \"report.pdf\", offset_lines: 0, max_lines: 120` |
| `fd -e rs auth` / `find` | `rgy_files` | `query: \".rs auth\"` |
| Conceptual / bilingual search | `rgy_retrieve` | `query: \"autenticacao jwt\", mode: \"hybrid\", lang_order: \"pt-BR,en\"` |
| List or search spilled `art-XXXX` | `artifact_query` | `mode: \"list\"` or `id: \"art-0001\", mode: \"search\", case_insensitive: true` |
";

const FEW_SHOT_MIGRATION_TEXT: &str = "\
Example 1 (Ranked Regex + Token Budget):
NEVER run shell `rgx -C 2 'impl .*Embedder' crates/`.
INSTEAD call `rgx_grep` with {\"pattern\":\"impl .*Embedder\",\"path\":\"crates\",\"context_lines\":2,\"max_tokens\":2000,\"rank\":true}.

Example 2 (Single-Pass Multi-Pattern Search):
NEVER run 3 separate `rgx` invocations for TODO, FIXME, and XXX.
INSTEAD call `rgx_multi_search` with {\"patterns\":[\"TODO\",\"FIXME\",\"XXX\"],\"path\":\"crates\",\"max_tokens\":2000}.

Example 3 (Structural Outline & File Triage):
NEVER dump a whole PDF or binary container just to inspect headings/tables.
INSTEAD call `rgx_outline` with {\"path\":\"contratos/acordo.pdf\"} or `rgx_inspect` with {\"path\":\"dist/bundle.zip\"}.

Example 4 (Metadata Filter & Format Discovery):
NEVER run shell `rgx --facts report.pdf --filter 'ext:pdf'` or `rgx --formats`.
INSTEAD call `rgx_facts` with {\"path\":\"report.pdf\",\"filter\":\"ext:pdf\"} or `rgx_formats` with {\"query\":\"onnx\"}.

Example 5 (Multilingual Semantic Search):
Call `rgy_retrieve` with {\"query\":\"política de retenção de dados\",\"mode\":\"hybrid\",\"lang_order\":\"pt-BR,en\"}.

Example 6 (High-Throughput TV Pack Store with Pre-Extraction):
NEVER run shell `rgx-tv build --pre-extract ...`.
INSTEAD call `rgx_tv` with {\"action\":\"build\",\"root\":\".\",\"store\":\".tv-store\",\"pre_extract\":true} and search via `rgx_tv` (`action: \"search\"`) or `rgx_grep` (`tv_store: \".tv-store\"`).";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_server_handles_initialize_and_compact_profile() {
        let dir = std::env::temp_dir().join(format!("rgy-mcp-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("hello.rs"),
            "pub fn compute_magic() -> i32 { 42 }\n",
        )
        .unwrap();

        let opts = rgy_cli::Opts {
            root: dir.to_string_lossy().into_owned(),
            mcp: true,
            mcp_profile: Some(String::from("compact")),
            mcp_lock_config: true,
            ..Default::default()
        };
        let pol = SecurityPolicy::from_opts(&opts).unwrap();
        let mut srv = McpServer::new(opts, pol, String::from("compact"), 12_288).unwrap();

        let init = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#)
            .unwrap();
        assert!(init.contains("\"name\":\"rgy\""));
        assert!(init.contains("\"instructions\":"));
        assert!(init.contains("rgx_grep"));

        let list = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#)
            .unwrap();
        assert!(list.contains("\"name\":\"rgx_grep\""));
        assert!(list.contains("\"name\":\"tool_search\""));
        assert!(!list.contains("\"name\":\"rgy_status\""));

        let locked = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"tool_call","arguments":{"name":"rgy_policy","arguments":{"action":"set","timeout_ms":1000}}}}"#)
            .unwrap();
        assert!(locked.contains("\"isError\":true"));
        assert!(locked.contains("blocked by --mcp-lock-config"));

        let sym = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"compute_magic","mode":"symbol"}}}"#)
            .unwrap();
        assert!(sym.contains("\"isError\":false"));
        assert!(sym.contains("compute_magic"));

        std::fs::write(
            dir.join("multi.txt"),
            "before\nalpha one\nbeta two\nafter\n",
        )
        .unwrap();
        let ml = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"alpha.*\\nbeta","multiline":true,"context_lines":1}}}"#)
            .unwrap();
        assert!(ml.contains("\"isError\":false"), "{ml}");
        assert!(ml.contains("\\\"multiline\\\":true"), "{ml}");
        assert!(ml.contains("\\\"line\\\":2"), "{ml}");
        assert!(ml.contains("\\\"endLine\\\":3"), "{ml}");
        assert!(ml.contains("alpha one\\\\nbeta two"), "{ml}");

        let dot_fail = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"alpha.*beta","multiline":true}}}"#)
            .unwrap();
        assert!(dot_fail.contains("\\\"totalMatches\\\":0"), "{dot_fail}");

        let dot_ok = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"alpha.*beta","multiline_dotall":true}}}"#)
            .unwrap();
        assert!(dot_ok.contains("\\\"totalMatches\\\":1"), "{dot_ok}");
        assert!(dot_ok.contains("\\\"endLine\\\":3"), "{dot_ok}");

        let multi = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"rgx_multi_search","arguments":{"patterns":["alpha.*beta","compute_magic"],"multiline_dotall":true}}}"#)
            .unwrap();
        assert!(multi.contains("\\\"multiline\\\":true"), "{multi}");
        assert!(multi.contains("\\\"endLine\\\":3"), "{multi}");

        std::fs::write(
            dir.join("events.ndjson"),
            "{\"id\":1,\"msg\":\"ignore\"}\n{\"id\":2,\"msg\":\"tesla_venturi_hit\"}\n{\"id\":3,\"msg\":\"other\"}\n",
        )
        .unwrap();
        let ndjson = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"tesla_venturi_hit","path":"events.ndjson","mode":"literal"}}}"#)
            .unwrap();
        assert!(ndjson.contains("\\\"totalMatches\\\":1"), "{ndjson}");
        assert!(ndjson.contains("\\\"line\\\":2"), "{ndjson}");
        assert!(ndjson.contains("tesla_venturi_hit"), "{ndjson}");

        let store_dir = dir.join(".tv-store");
        let tv_build = srv
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"rgx_tv","arguments":{{"action":"build","root":".","store":"{}"}}}}}}"#,
                escape_json_string(&store_dir.to_string_lossy())
            ))
            .unwrap();
        assert!(
            tv_build.contains("\\\"action\\\":\\\"build\\\""),
            "{tv_build}"
        );

        let tv_search = srv
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"rgx_tv","arguments":{{"action":"search","pattern":"compute_magic","verify_crc":false,"stats":true,"store":"{}"}}}}}}"#,
                escape_json_string(&store_dir.to_string_lossy())
            ))
            .unwrap();
        assert!(tv_search.contains("compute_magic"), "{tv_search}");
        assert!(tv_search.contains("\\\"pooled\\\":true"), "{tv_search}");
        assert!(tv_search.contains("\\\"stages\\\":"), "{tv_search}");

        std::fs::write(dir.join("hot_added.txt"), "pub fn hot_tail_needle() {}\n").unwrap();
        let tv_hot = srv
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"rgx_tv","arguments":{{"action":"hot_tail","path":"hot_added.txt","store":"{}"}}}}}}"#,
                escape_json_string(&store_dir.to_string_lossy())
            ))
            .unwrap();
        assert!(
            tv_hot.contains("\\\"action\\\":\\\"hot_tail\\\""),
            "{tv_hot}"
        );

        let tv_hot_search = srv
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{{"name":"rgx_grep","arguments":{{"pattern":"hot_tail_needle","tv_store":"{}","verify_crc":false}}}}}}"#,
                escape_json_string(&store_dir.to_string_lossy())
            ))
            .unwrap();
        assert!(tv_hot_search.contains("hot_tail_needle"), "{tv_hot_search}");

        let tv_seal = srv
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{{"name":"rgx_tv","arguments":{{"action":"seal","store":"{}"}}}}}}"#,
                escape_json_string(&store_dir.to_string_lossy())
            ))
            .unwrap();
        assert!(tv_seal.contains("\\\"sealed\\\":true"), "{tv_seal}");

        let tv_compact = srv
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{{"name":"rgx_tv","arguments":{{"action":"compact","min_waste":0.0,"store":"{}"}}}}}}"#,
                escape_json_string(&store_dir.to_string_lossy())
            ))
            .unwrap();
        assert!(
            tv_compact.contains("\\\"action\\\":\\\"compact\\\""),
            "{tv_compact}"
        );

        std::fs::write(
            dir.join("payload.json"),
            r#"{"user":{"email":"alice@example.com","role":"admin"},"noise":{"blob":"alice@example.com"}}"#,
        )
        .unwrap();
        let proj_json = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"alice@example.com","path":"payload.json","json_paths":["user.email"]}}}"#)
            .unwrap();
        assert!(proj_json.contains("\\\"totalMatches\\\":1"), "{proj_json}");
        assert!(
            proj_json.contains("/user/email: alice@example.com"),
            "{proj_json}"
        );

        let proj_extract = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"rgx_extract","arguments":{"path":"payload.json","json_paths":["user.role"]}}}"#)
            .unwrap();
        assert!(proj_extract.contains("/user/role: admin"), "{proj_extract}");
        assert!(
            !proj_extract.contains("alice@example.com"),
            "{proj_extract}"
        );

        let ndjson_files = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":18,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"tesla_venturi_hit","path":"events.ndjson","mode":"literal","files_only":true}}}"#)
            .unwrap();
        assert!(
            ndjson_files.contains("\\\"totalMatches\\\":1"),
            "{ndjson_files}"
        );

        let ndjson_count = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":19,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"tesla_venturi_hit","path":"events.ndjson","mode":"literal","count_only":true}}}"#)
            .unwrap();
        assert!(ndjson_count.contains("\\\"count\\\":1"), "{ndjson_count}");

        let multi_ndjson = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"rgx_multi_search","arguments":{"patterns":["tesla_venturi_hit","other"],"path":"events.ndjson","mode":"literal"}}}"#)
            .unwrap();
        assert!(
            multi_ndjson.contains("\\\"totalMatches\\\":1"),
            "{multi_ndjson}"
        );

        let facts_dir = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"rgx_facts","arguments":{"path":".","filter":"ext:json"}}}"#)
            .unwrap();
        assert!(
            facts_dir.contains("\\\"mode\\\":\\\"index\\\""),
            "{facts_dir}"
        );
        assert!(
            facts_dir.contains("\\\"usedVenturi\\\":true"),
            "{facts_dir}"
        );
        assert!(facts_dir.contains("payload.json"), "{facts_dir}");

        let facts_cached = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"rgx_facts","arguments":{"path":".","build_index":false,"filter":"ext:ndjson"}}}"#)
            .unwrap();
        assert!(facts_cached.contains("events.ndjson"), "{facts_cached}");
        assert!(!facts_cached.contains("payload.json"), "{facts_cached}");

        let re_cached = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":23,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"compute_magic","mode":"symbol"}}}"#)
            .unwrap();
        assert!(re_cached.contains("compute_magic"), "{re_cached}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_regression_suite_for_lookaround_aliases_files_confinement_and_artifacts() {
        let base = std::env::temp_dir().join(format!("rgy-mcp-reg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root1 = base.join("ws1");
        let root2 = base.join("ws2");
        let outside = base.join("outside_secret.txt");
        std::fs::create_dir_all(root1.join("sub")).unwrap();
        std::fs::create_dir_all(root2.join("nested")).unwrap();
        std::fs::write(&outside, "secret").unwrap();
        std::fs::write(
            root1.join("sub/doc.md"),
            "Haiku/Renku is allowed\nBare Haiku is flagged\nVersion 0.9.3 and 2.0.33\n",
        )
        .unwrap();
        std::fs::write(
            root1.join("sub/code.rs"),
            "fn ok_target() {}\nfn no_target() {}\nconst Y: &str = \"foobar\";\nconst X: &str = \"foobar bar\";\n",
        )
        .unwrap();
        std::fs::write(root2.join("nested/AutoGUI_helper.ahk"), "macos helper\n").unwrap();

        let opts = rgy_cli::Opts {
            root: root1.to_string_lossy().into_owned(),
            mcp_allow_roots: vec![root2.to_string_lossy().into_owned()],
            ..Default::default()
        };
        let policy = SecurityPolicy::from_opts(&opts).unwrap();
        let mut srv = McpServer::new(opts, policy, String::from("full"), 512).unwrap();

        // 1. Lookahead + alternation + word boundary (\bHaiku\b(?!/) and 2\.0\.33|Haiku(?!/Renku))
        let la1 = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":101,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"2\\.0\\.33|Haiku(?!/Renku)","case_insensitive":false,"path":"sub/doc.md"}}}"#)
            .unwrap();
        assert!(la1.contains("\\\"totalMatches\\\":2"), "la1={la1}");
        assert!(la1.contains("Bare Haiku is flagged"), "la1={la1}");
        assert!(la1.contains("2.0.33"), "la1={la1}");

        let la2 = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":102,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"\\bHaiku\\b(?!/)","type":"md"}}}"#)
            .unwrap();
        assert!(la2.contains("\\\"totalMatches\\\":1"), "la2={la2}");
        assert!(la2.contains("Bare Haiku is flagged"), "la2={la2}");

        // Lookbehind + rgx_multi_search with lookaround + type/paths aliases
        let lb1 = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":103,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"(?<=ok_)target","type":"rust"}}}"#)
            .unwrap();
        assert!(lb1.contains("\\\"totalMatches\\\":1"), "lb1={lb1}");

        let lb_neg = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":104,"method":"tools/call","params":{"name":"rgx_multi_search","arguments":{"patterns":["(?<!foo)bar","Haiku(?!/Renku)"],"case_insensitive":false,"paths":["sub/code.rs","sub/doc.md"],"inline":true}}}"#)
            .unwrap();
        assert!(
            lb_neg.contains("\\\"isError\\\":false") || lb_neg.contains("\"isError\":false"),
            "lb_neg={lb_neg}"
        );
        assert!(lb_neg.contains("Bare Haiku"), "lb_neg={lb_neg}");
        assert!(lb_neg.contains("foobar bar"), "lb_neg={lb_neg}");
        assert!(!lb_neg.contains("const Y"), "lb_neg={lb_neg}");

        // Reject unknown parameters clearly instead of silently ignoring them
        let bad_arg = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":105,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"Haiku","bogus_param":true}}}"#)
            .unwrap();
        assert!(
            bad_arg.contains("\\\"isError\\\":true") || bad_arg.contains("\"isError\":true"),
            "bad_arg={bad_arg}"
        );
        assert!(
            bad_arg.contains("unknown parameter 'bogus_param'"),
            "bad_arg={bad_arg}"
        );

        // 2. rgy_files with root, glob, pattern, ext, and secondary root relative lookup
        let rf_glob = srv
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":106,"method":"tools/call","params":{{"name":"rgy_files","arguments":{{"root":"{}","glob":"*AutoGUI*"}}}}}}"#,
                escape_json_string(&root2.to_string_lossy())
            ))
            .unwrap();
        assert!(rf_glob.contains("AutoGUI_helper.ahk"), "rf_glob={rf_glob}");
        assert!(rf_glob.contains("\\\"total\\\":1"), "rf_glob={rf_glob}");

        let rf_ext = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":107,"method":"tools/call","params":{"name":"rgy_files","arguments":{"ext":"rs"}}}"#)
            .unwrap();
        assert!(
            rf_ext.contains("code.rs") && !rf_ext.contains("doc.md"),
            "rf_ext={rf_ext}"
        );

        let rf_bad = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":108,"method":"tools/call","params":{"name":"rgy_files","arguments":{"unknown_key":"x"}}}"#)
            .unwrap();
        assert!(
            rf_bad.contains("unknown parameter 'unknown_key'"),
            "rf_bad={rf_bad}"
        );

        // 3. Confinement error distinction & multi-root relative fallback
        let rel_r2 = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":109,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"macos","path":"nested/AutoGUI_helper.ahk"}}}"#)
            .unwrap();
        assert!(rel_r2.contains("\\\"totalMatches\\\":1"), "rel_r2={rel_r2}");

        let miss_in_root = srv
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":110,"method":"tools/call","params":{{"name":"rgx_grep","arguments":{{"pattern":"x","path":"{}"}}}}}}"#,
                escape_json_string(&root1.join("nonexistent.rs").to_string_lossy())
            ))
            .unwrap();
        assert!(
            miss_in_root.contains("path does not exist:"),
            "miss_in_root={miss_in_root}"
        );
        assert!(
            !miss_in_root.contains("escapes confined root"),
            "miss_in_root={miss_in_root}"
        );

        let esc_out = srv
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":111,"method":"tools/call","params":{{"name":"rgx_grep","arguments":{{"pattern":"x","path":"{}"}}}}}}"#,
                escape_json_string(&outside.to_string_lossy())
            ))
            .unwrap();
        assert!(
            esc_out.contains("security: path escapes confined root"),
            "esc_out={esc_out}"
        );

        // 4. Artifact spill + artifact_query wildcard + sliceStart/sliceEnd + autoPath
        for i in 0..40 {
            std::fs::write(
                root1.join(format!("sub/big_{i:02}.txt")),
                format!("spill_marker_{i:02} common_payload_token\n"),
            )
            .unwrap();
        }
        let spilled = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":112,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"common_payload_token","files_only":true}}}"#)
            .unwrap();
        assert!(spilled.contains("spilled"), "spilled={spilled}");
        assert!(spilled.contains("art-0001"), "spilled={spilled}");

        let aq_wild = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":113,"method":"tools/call","params":{"name":"artifact_query","arguments":{"id":"art-0001","mode":"slice","path":"files[*].path","sliceStart":2,"sliceEnd":5}}}"#)
            .unwrap();
        assert!(aq_wild.contains("\\\"returned\\\":3"), "aq_wild={aq_wild}");
        assert!(aq_wild.contains("big_02.txt"), "aq_wild={aq_wild}");

        let aq_auto = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":114,"method":"tools/call","params":{"name":"artifact_query","arguments":{"id":"art-0001","mode":"slice","limit":2}}}"#)
            .unwrap();
        assert!(
            aq_auto.contains("\\\"autoPath\\\":\\\"files\\\"")
                && aq_auto.contains("\\\"returned\\\":2"),
            "aq_auto={aq_auto}"
        );

        let aq_bad_mode = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":115,"method":"tools/call","params":{"name":"artifact_query","arguments":{"id":"art-0001","mode":"slice","path":"tool"}}}"#)
            .unwrap();
        assert!(
            aq_bad_mode.contains("not a JSON array"),
            "aq_bad_mode={aq_bad_mode}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_exclude_globs_fanout_guard_cache_reuse_and_watchdog_work() {
        let base = std::env::temp_dir().join(format!("rgy-mcp-resilience-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("src/nested")).unwrap();
        std::fs::create_dir_all(base.join("data/oeis/seq")).unwrap();
        std::fs::write(
            base.join("src/main.rs"),
            "pub fn keep_marker() -> u32 { 1 }\n",
        )
        .unwrap();
        std::fs::write(
            base.join("src/nested/helper.rs"),
            "pub fn nested_marker() -> u32 { 2 }\n",
        )
        .unwrap();
        std::fs::write(
            base.join("src/bundle.min.js"),
            "function keep_marker(){return 9;}\n",
        )
        .unwrap();
        for i in 0..25 {
            std::fs::write(
                base.join(format!("data/oeis/seq/A{i:06}.txt")),
                "keep_marker oeis shard\n",
            )
            .unwrap();
        }

        let opts = rgy_cli::Opts {
            root: base.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let policy = SecurityPolicy::from_opts(&opts).unwrap();
        let mut srv = McpServer::new(opts, policy.clone(), String::from("full"), 65_536).unwrap();

        // 1. exclude + exclude_globs prune data/oeis/** and *.min.js in rgx_grep, rgx_multi_search, rgy_files
        let g = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"keep_marker","exclude":["data/oeis/**"],"exclude_globs":["*.min.js"]}}}"#)
            .unwrap();
        assert!(g.contains("main.rs"), "g={g}");
        assert!(!g.contains("A000000.txt"), "oeis not pruned: g={g}");
        assert!(!g.contains("bundle.min.js"), "min.js not pruned: g={g}");

        let m = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"rgx_multi_search","arguments":{"patterns":["keep_marker","nested_marker"],"exclude":["data/oeis/**","*.min.js"]}}}"#)
            .unwrap();
        assert!(m.contains("main.rs") && m.contains("helper.rs"), "m={m}");
        assert!(!m.contains("A000000.txt"), "oeis not pruned: m={m}");
        assert!(!m.contains("bundle.min.js"), "min.js not pruned: m={m}");

        let f = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"rgy_files","arguments":{"exclude":["data/oeis/**","*.min.js"]}}}"#)
            .unwrap();
        assert!(f.contains("main.rs") && f.contains("helper.rs"), "f={f}");
        assert!(!f.contains("A000000.txt"), "oeis not pruned: f={f}");
        assert!(!f.contains("bundle.min.js"), "min.js not pruned: f={f}");

        // 2. Shared files_cache + subtree reuse between rgy_files and rgx_grep
        let _ = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"rgy_files","arguments":{"query":".rs"}}}"#)
            .unwrap();
        let sub_grep = srv
            .handle_line(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"rgx_grep","arguments":{"pattern":"nested_marker","path":"src/nested"}}}"#)
            .unwrap();
        assert!(sub_grep.contains("helper.rs"), "sub_grep={sub_grep}");
        assert!(
            sub_grep.contains("\\\"filesScanned\\\":1"),
            "sub_grep={sub_grep}"
        );

        // 3. Fan-out guard caps huge directories and emits a warning
        let accum = Arc::new(Mutex::new(WalkFilesAccum {
            files: Vec::new(),
            last_dir: None,
            warnings: Vec::new(),
            dir_mtimes: Vec::new(),
            hit_guard: false,
            hit_cap: false,
        }));
        walk_confined_files_direct(
            &base.join("data/oeis/seq"),
            &policy,
            false,
            ExclusionProfile::None,
            &[],
            None,
            &[],
            1000,
            10, // small threshold to trigger fan-out guard deterministically
            8,
            &Cancel::new(),
            &accum,
        );
        let acc = accum.lock().unwrap();
        assert!(acc.hit_guard, "expected fan-out guard to trigger");
        assert!(
            acc.warnings
                .iter()
                .any(|w| w.contains("exceeded fan-out guard")),
            "warnings={:?}",
            acc.warnings
        );
        assert!(acc.files.len() <= 10, "files={}", acc.files.len());
        drop(acc);

        // 4. Watchdog returns TimedOut immediately even when worker blocks (D-state simulation)
        let req_cancel = RequestCancel::new();
        let t0 = Instant::now();
        let wd = run_with_watchdog(Duration::from_millis(80), &req_cancel, |walk_cancel| {
            std::thread::sleep(Duration::from_millis(600));
            Ok(walk_cancel.is_cancelled())
        });
        assert!(matches!(wd, WatchdogOutcome::TimedOut));
        assert!(
            t0.elapsed() < Duration::from_millis(350),
            "watchdog waited too long: {:?}",
            t0.elapsed()
        );

        // 5. Watchdog wakes immediately on RequestCancel (notifications/cancelled)
        let req_cancel2 = RequestCancel::new();
        let tripper = req_cancel2.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            tripper.trip();
        });
        let t1 = Instant::now();
        let wd2 = run_with_watchdog(Duration::from_secs(5), &req_cancel2, |_| {
            std::thread::sleep(Duration::from_millis(600));
            Ok(())
        });
        assert!(matches!(wd2, WatchdogOutcome::Cancelled));
        assert!(
            t1.elapsed() < Duration::from_millis(300),
            "cancel wakeup too slow: {:?}",
            t1.elapsed()
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
