// SPDX-License-Identifier: Apache-2.0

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

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rgx_core::filter::{self, Filter};
use rgx_core::regex::ByteRegex;
use rgx_core::semantic::{
    build_outline, estimate_tokens, find_sections, score_chunk, section_for_offset,
};
use rgx_core::tanukijson::{self, Arena, Value, escape_json_string};
use rgx_core::tv::query::{EngineMode as TvEngineMode, SearchConfig as TvSearchConfig};
use rgx_core::tv_runtime::{
    BuildConfig as TvBuildConfig, ReadMode as TvReadMode, build_store, build_store_with_extractor,
    inspect_store, search_store, update_store, update_store_with,
};
use rgx_core::{Ctx, FactsSink, Field, Found, Registry};
use rgy_discovery::ignore::{ExclusionProfile, WalkOptions};
use rgy_discovery::walk::KIND_DIR;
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
You are connected to the `rgy` MCP server, which embeds the full `rgx` 0.3.0 regex/byte engine \
and 10 format adapters (PDF, Office docx/xlsx/pptx, ZIP/7z/RAR/tar/zst, SQLite/CSV/CBOR/MsgPack/FlatGeobuf, \
ONNX/TFLite/CoreML/SentencePiece/Safetensors, USD/GLB, PCAP/EVTX/Journal/JavaClass/pyc, Mail, Media, Docs), \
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
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = stdin.lock();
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

/// Hardened `rgy` MCP server instance (callable in-process for tests or over stdio).
pub struct McpServer {
    base_opts: rgy_cli::Opts,
    policy: SecurityPolicy,
    profile: String,
    artifacts: ArtifactStore,
    tool_index: ToolIndex,
    tools: Vec<ToolSpec>,
    registry: Arc<Registry>,
    audit: AuditLog,
    sessions: HashMap<String, Rc<RetrievalSession>>,
    default_tv_store: Option<PathBuf>,
}

struct ToolSpec {
    name: &'static str,
    exposure: &'static str,
    description: &'static str,
    tags: &'static str,
    params: Vec<(&'static str, &'static str, &'static str)>,
    required: Vec<&'static str>,
}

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
            base_opts,
            policy,
            profile,
            artifacts,
            tool_index,
            tools,
            registry: shared_registry(),
            audit,
            sessions: HashMap::new(),
            default_tv_store,
        })
    }

    pub fn serve(
        &mut self,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> std::io::Result<()> {
        loop {
            match read_line_bounded(input, self.policy.max_frame_bytes)? {
                BoundedLine::Eof => break,
                BoundedLine::TooLarge { limit } => {
                    self.audit
                        .record("frame/oversized", None, false, true, 0, 0, 0);
                    let resp = Self::rpc_error(
                        "null",
                        INVALID_REQUEST,
                        &format!("frame exceeds max_frame_bytes ({limit})"),
                    );
                    writeln!(output, "{resp}")?;
                    output.flush()?;
                }
                BoundedLine::Line(line) => {
                    if line.trim().is_empty() {
                        continue;
                    }
                    if let Some(resp) = self.handle_line(&line) {
                        writeln!(output, "{resp}")?;
                        output.flush()?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let arena = match tanukijson::parse(line) {
            Ok(a) => a,
            Err(_) => {
                return Some(Self::rpc_error("null", PARSE_ERROR, "Parse error"));
            }
        };
        let root = arena.root();
        if !root.is_object() {
            return Some(Self::rpc_error("null", INVALID_REQUEST, "Invalid Request"));
        }
        let Some(method) = root.get(&arena, "method").and_then(|v| v.as_str(&arena)) else {
            return Some(Self::rpc_error("null", INVALID_REQUEST, "Invalid Request"));
        };
        // Notifications (no id) must not receive any response.
        let id_val = root.get(&arena, "id")?;
        if method.starts_with("notifications/") {
            return None;
        }
        let id_raw = encode_id(&id_val, &arena);
        let params = root.get(&arena, "params");

        let started = Instant::now();
        let response = match method {
            "initialize" => {
                let req_ver = params
                    .and_then(|p| p.get(&arena, "protocolVersion"))
                    .and_then(|v| v.as_str(&arena));
                let res = self.initialize_result(req_ver);
                self.audit
                    .record("initialize", None, true, false, 0, res.len(), 0);
                Self::rpc_result(&id_raw, &res)
            }
            "ping" => {
                self.audit.record("ping", None, true, false, 0, 2, 0);
                Self::rpc_result(&id_raw, "{}")
            }
            "tools/list" => {
                let res = self.tools_list_json();
                self.audit
                    .record("tools/list", None, true, false, 0, res.len(), 0);
                Self::rpc_result(&id_raw, &res)
            }
            "tools/call" => self.handle_tools_call(&id_raw, params, &arena, started),
            "resources/list" => {
                let res = self.resources_list_json();
                self.audit
                    .record("resources/list", None, true, false, 0, res.len(), 0);
                Self::rpc_result(&id_raw, &res)
            }
            "resources/read" => {
                let uri = params
                    .and_then(|p| p.get(&arena, "uri"))
                    .and_then(|v| v.as_str(&arena))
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
                        Self::rpc_result(&id_raw, &json)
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
                        Self::rpc_error(&id_raw, INVALID_PARAMS, &msg)
                    }
                }
            }
            "prompts/list" => {
                let res = self.prompts_list_json();
                self.audit
                    .record("prompts/list", None, true, false, 0, res.len(), 0);
                Self::rpc_result(&id_raw, &res)
            }
            "prompts/get" => {
                let name = params
                    .and_then(|p| p.get(&arena, "name"))
                    .and_then(|v| v.as_str(&arena))
                    .unwrap_or("");
                let args = params.and_then(|p| p.get(&arena, "arguments"));
                match self.get_prompt(name, args.as_ref(), &arena) {
                    Ok(json) => {
                        self.audit
                            .record("prompts/get", Some(name), true, false, 0, json.len(), 0);
                        Self::rpc_result(&id_raw, &json)
                    }
                    Err(msg) => {
                        self.audit
                            .record("prompts/get", Some(name), false, false, 0, msg.len(), 0);
                        Self::rpc_error(&id_raw, INVALID_PARAMS, &msg)
                    }
                }
            }
            _ => Self::rpc_error(&id_raw, METHOD_NOT_FOUND, "Method not found"),
        };
        Some(response)
    }

    fn handle_tools_call(
        &mut self,
        id_raw: &str,
        params: Option<Value>,
        arena: &Arena,
        started: Instant,
    ) -> String {
        let Some(params) = params else {
            return Self::rpc_error(id_raw, INVALID_PARAMS, "Invalid params");
        };
        let Some(tool_name) = params.get(arena, "name").and_then(|v| v.as_str(arena)) else {
            return Self::rpc_error(id_raw, INVALID_PARAMS, "Missing tool name");
        };
        let args = params.get(arena, "arguments");
        let force_inline = arg_bool(args.as_ref(), arena, "inline", false)
            || (tool_name == "tool_call"
                && arg_bool(
                    args.and_then(|v| v.get(arena, "arguments")).as_ref(),
                    arena,
                    "inline",
                    false,
                ));
        let outcome = self.dispatch_tool(tool_name, args.as_ref(), arena, false);
        let elapsed_ms = started.elapsed().as_millis() as u64;

        match outcome {
            Ok((raw_text, mut redacted_count)) => {
                // Defense in depth: guarantee output secrets are scrubbed even for tools
                // whose inner builders didn't redact individually.
                let (safe_text, extra_redacted) = self.policy.redact_text(&raw_text);
                redacted_count += extra_redacted;

                let final_text = self
                    .artifacts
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
                Self::rpc_result(id_raw, &Self::tool_result_json(&final_text, false))
            }
            Err(err_msg) => {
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
                Self::rpc_result(id_raw, &Self::tool_result_json(&err_msg, true))
            }
        }
    }

    fn dispatch_tool(
        &mut self,
        name: &str,
        args: Option<&Value>,
        arena: &Arena,
        from_tool_call: bool,
    ) -> Result<(String, usize), String> {
        match name {
            "rgx_grep" | "search" => self.tool_rgx_grep(args, arena),
            "rgx_multi_search" | "multi_search" => self.tool_rgx_multi_search(args, arena),
            "rgx_outline" | "outline" => self.tool_rgx_outline(args, arena),
            "rgx_inspect" | "inspect" => self.tool_rgx_inspect(args, arena),
            "rgx_formats" | "formats" => self.tool_rgx_formats(args, arena),
            "rgx_tv" | "tv" => self.tool_rgx_tv(args, arena),
            "rgx_facts" | "facts" => self.tool_rgx_facts(args, arena),
            "rgx_extract" => self.tool_rgx_extract(args, arena),
            "rgy_files" => self.tool_rgy_files(args, arena),
            "rgy_retrieve" => self.tool_rgy_retrieve(args, arena),
            "rgy_status" => self.tool_rgy_status().map(|s| (s, 0)),
            "rgy_policy" => self.tool_rgy_policy(args, arena).map(|s| (s, 0)),
            "artifact_query" => self.tool_artifact_query(args, arena).map(|s| (s, 0)),
            "tool_search" => self.tool_search(args, arena).map(|s| (s, 0)),
            "tool_call" => {
                if from_tool_call {
                    return Err(String::from("recursive tool_call is forbidden"));
                }
                let target = arg_str(args, arena, "name")
                    .ok_or_else(|| String::from("tool_call requires 'name'"))?;
                let sub_args = args.and_then(|v| v.get(arena, "arguments"));
                self.dispatch_tool(target, sub_args.as_ref(), arena, true)
            }
            other => Err(format!("unknown tool: {other}")),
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

    fn get_prompt(
        &self,
        name: &str,
        args: Option<&Value>,
        arena: &Arena,
    ) -> Result<String, String> {
        match name {
            "rgy_search_router" => {
                let lang_order = arg_str(args, arena, "lang_order").unwrap_or("auto");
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
                let path = arg_str(args, arena, "path").unwrap_or("<file>");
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
                let goal = arg_str(args, arena, "goal").unwrap_or("filter files");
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
        args: Option<&Value>,
        arena: &Arena,
    ) -> Result<(String, usize), String> {
        let pattern = arg_str(args, arena, "pattern")
            .ok_or_else(|| String::from("rgx_grep requires 'pattern'"))?;
        if pattern.is_empty() {
            return Err(String::from("rgx_grep requires a non-empty 'pattern'"));
        }
        if pattern.len() > MAX_PATTERN_BYTES {
            return Err(format!(
                "pattern exceeds max allowed length ({MAX_PATTERN_BYTES} bytes)"
            ));
        }

        let target = self
            .policy
            .resolve_confined_path(arg_str(args, arena, "path"))?;
        let explicit_tv = arg_str(args, arena, "tv_store")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let read_mode_str = arg_str(args, arena, "read_mode").unwrap_or("buffered");
        let mode = arg_str(args, arena, "mode").unwrap_or("regex");
        let case_mode = arg_str(args, arena, "case_mode").unwrap_or("smart");
        let multiline_dotall = arg_bool(args, arena, "multiline_dotall", false);
        let multiline = arg_bool(args, arena, "multiline", false) || multiline_dotall;
        let re = compile_mcp_pattern(pattern, mode, case_mode, multiline_dotall)?;

        let filter_expr = arg_str(args, arena, "filter")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Filter::parse)
            .transpose()?;

        let glob_pat = arg_str(args, arena, "glob")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let exts = parse_ext_list(arg_str(args, arena, "ext"));

        let context_lines = arg_u64(args, arena, "context_lines", 0).min(10) as usize;
        let files_only = arg_bool(args, arena, "files_only", false);
        let count_only = arg_bool(args, arena, "count_only", false);
        let respect_gitignore = arg_bool(args, arena, "respect_gitignore", true);
        let requested_adapters = arg_bool(args, arena, "adapters", self.policy.adapters_enabled);
        let use_adapters = self.policy.adapters_enabled && requested_adapters;
        let max_matches = arg_u64(args, arena, "max_matches", 50).clamp(1, 500) as usize;
        let max_per_file = arg_u64(args, arena, "max_per_file", 10).clamp(1, 100) as usize;
        let max_tokens = arg_opt_usize(args, arena, "max_tokens");
        let rank = arg_bool(args, arena, "rank", max_tokens.is_some());

        let meta = std::fs::metadata(&target)
            .map_err(|e| format!("cannot stat '{}': {e}", target.display()))?;

        if let Some(raw_store) = explicit_tv {
            if multiline {
                return Err(String::from(
                    "rgx_grep: tv_store cannot be combined with multiline; omit tv_store for multiline search",
                ));
            }
            if filter_expr.is_some() {
                return Err(String::from(
                    "rgx_grep: tv_store cannot be combined with filter DSL; omit tv_store for adapter-fact filtering",
                ));
            }
            let store_dir = self.policy.resolve_confined_path(Some(raw_store))?;
            return self.run_tv_search_for_mcp(
                "rgx_grep",
                &store_dir,
                Some(&target),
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
            );
        }

        if let Some(store_dir) = self.default_tv_store.as_ref()
            && store_dir.is_dir()
            && !meta.is_file()
            && filter_expr.is_none()
            && !rank
            && !multiline
        {
            return self.run_tv_search_for_mcp(
                "rgx_grep",
                store_dir,
                Some(&target),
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
            );
        }
        let candidates = resolve_search_candidates(
            &target,
            &meta,
            &self.policy,
            respect_gitignore,
            glob_pat,
            &exts,
        )?;

        let began = Instant::now();
        let timeout = Duration::from_millis(self.policy.timeout_ms);
        let mut timed_out = false;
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
                if pool.len() >= MAX_RANK_POOL {
                    pool_truncated = true;
                    break;
                }
                if began.elapsed() >= timeout {
                    timed_out = true;
                    break;
                }
                let Some(decoded) =
                    self.read_and_decode_for_search(&file_path, use_adapters, filter_expr.as_ref())
                else {
                    continue;
                };
                files_scanned += 1;
                for doc in decoded.units {
                    if pool.len() >= MAX_RANK_POOL {
                        pool_truncated = true;
                        break;
                    }
                    let hits = match_lines_with_context(
                        &re,
                        &doc.bytes,
                        max_per_file,
                        context_lines,
                        multiline,
                    );
                    if hits.is_empty() {
                        continue;
                    }
                    let unit_hits = hits.len();
                    let sections = find_sections(doc.via, &doc.bytes);
                    for h in hits {
                        if pool.len() >= MAX_RANK_POOL {
                            pool_truncated = true;
                            break;
                        }
                        let sec =
                            section_for_offset(&sections, h.byte_offset).map(|s| s.label.clone());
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
                            path: doc.path.clone(),
                            via: doc.via,
                            adapter_claimed: decoded.adapter_claimed,
                            line_no: h.line_no,
                            end_line: h.end_line,
                            section: sec,
                            text: h.text,
                            before: h.before,
                            after: h.after,
                            tokens,
                        });
                    }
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
            let mut budget_truncated = pool_truncated || timed_out;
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

                let (safe_line, r1) = self.policy.redact_text(&cand.text);
                redacted_count += r1;
                let sec_json = match cand.section.as_deref() {
                    Some(sec) => {
                        let (safe_sec, rs) = self.policy.redact_text(sec);
                        redacted_count += rs;
                        format!(",\"section\":\"{}\"", escape_json_string(&safe_sec))
                    }
                    None => String::new(),
                };
                let hit_json = if context_lines > 0 {
                    let (before_json, r2) = self.redact_string_slice(&cand.before);
                    let (after_json, r3) = self.redact_string_slice(&cand.after);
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
            let mut file_entries_json = String::from("[");
            for (fi, g) in emit_groups.into_iter().enumerate() {
                if fi > 0 {
                    file_entries_json.push(',');
                }
                file_entries_json.push_str(&format!(
                    "{{\"path\":\"{}\",\"adapter\":{},\"via\":\"{}\",\"matches\":[{}]}}",
                    escape_json_string(&g.path),
                    g.adapter_claimed,
                    escape_json_string(g.via),
                    g.entries.join(",")
                ));
            }
            file_entries_json.push(']');

            let ml_json = if multiline { ",\"multiline\":true" } else { "" };
            let out = format!(
                "{{\"tool\":\"rgx_grep\",\"pattern\":\"{}\",\"mode\":\"{}\"{},\"ranked\":true,\"candidatesTotal\":{},\"estimatedTokens\":{},\"filesMatched\":{},\"totalMatches\":{},\"filesScanned\":{},\"truncated\":{},\"timedOut\":{},\"redactedCount\":{},\"files\":{}}}",
                escape_json_string(pattern),
                escape_json_string(mode),
                ml_json,
                candidates_total,
                used_tokens,
                files_matched,
                total_matches,
                files_scanned,
                budget_truncated,
                timed_out,
                redacted_count,
                file_entries_json
            );
            return Ok((out, redacted_count));
        }

        let mut file_entries_json = String::from("[");
        let mut first_file = true;

        for file_path in candidates {
            if total_matches >= max_matches {
                break;
            }
            if began.elapsed() >= timeout {
                timed_out = true;
                break;
            }
            let Some(decoded) =
                self.read_and_decode_for_search(&file_path, use_adapters, filter_expr.as_ref())
            else {
                continue;
            };
            files_scanned += 1;

            for doc in decoded.units {
                if total_matches >= max_matches {
                    break;
                }
                let remaining = max_matches - total_matches;
                let file_cap = max_per_file.min(remaining);
                let hits =
                    match_lines_with_context(&re, &doc.bytes, file_cap, context_lines, multiline);
                if hits.is_empty() {
                    continue;
                }
                files_matched += 1;
                total_matches += hits.len();

                if !first_file {
                    file_entries_json.push(',');
                }
                first_file = false;

                if files_only {
                    file_entries_json.push_str(&format!(
                        "{{\"path\":\"{}\",\"matches\":{}}}",
                        escape_json_string(&doc.path),
                        hits.len()
                    ));
                } else if count_only {
                    file_entries_json.push_str(&format!(
                        "{{\"path\":\"{}\",\"count\":{}}}",
                        escape_json_string(&doc.path),
                        hits.len()
                    ));
                } else {
                    let sections = find_sections(doc.via, &doc.bytes);
                    let mut lines_json = String::from("[");
                    for (idx, h) in hits.iter().enumerate() {
                        if idx > 0 {
                            lines_json.push(',');
                        }
                        let (safe_line, r1) = self.policy.redact_text(&h.text);
                        redacted_count += r1;
                        let sec_json = match section_for_offset(&sections, h.byte_offset) {
                            Some(sec) => {
                                let (safe_sec, rs) = self.policy.redact_text(&sec.label);
                                redacted_count += rs;
                                format!(",\"section\":\"{}\"", escape_json_string(&safe_sec))
                            }
                            None => String::new(),
                        };
                        if context_lines > 0 {
                            let (before_json, r2) = self.redact_string_slice(&h.before);
                            let (after_json, r3) = self.redact_string_slice(&h.after);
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
                    lines_json.push(']');
                    file_entries_json.push_str(&format!(
                        "{{\"path\":\"{}\",\"adapter\":{},\"matches\":{}}}",
                        escape_json_string(&doc.path),
                        decoded.adapter_claimed,
                        lines_json
                    ));
                }
            }
        }
        file_entries_json.push(']');

        let truncated = total_matches >= max_matches || timed_out;
        let ml_json = if multiline { ",\"multiline\":true" } else { "" };
        let out = format!(
            "{{\"tool\":\"rgx_grep\",\"pattern\":\"{}\",\"mode\":\"{}\"{},\"filesMatched\":{},\"totalMatches\":{},\"filesScanned\":{},\"truncated\":{},\"timedOut\":{},\"redactedCount\":{},\"files\":{}}}",
            escape_json_string(pattern),
            escape_json_string(mode),
            ml_json,
            files_matched,
            total_matches,
            files_scanned,
            truncated,
            timed_out,
            redacted_count,
            file_entries_json
        );
        Ok((out, redacted_count))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_tv_search_for_mcp(
        &self,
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
            "" | "buffered" | "parallel-buffered" | "no-mmap" => TvReadMode::ParallelBuffered,
            "mmap" => TvReadMode::Mmap,
            "serial" | "serial-buffered" => TvReadMode::Buffered,
            other => {
                return Err(format!(
                    "unknown read_mode '{other}'; expected buffered|mmap|serial"
                ));
            }
        };
        let max_file_size = max_filesize_raw
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(crate::tv_cmd::parse_size_bytes)
            .transpose()?;

        let manifest = rgx_core::tv_runtime::format::load_manifest(store_dir)
            .map_err(|e| format!("failed to load TV store manifest: {e}"))?;
        if manifest.root_path.is_empty() {
            return Err(String::from(
                "security: TV store manifest has empty root_path",
            ));
        }
        let canon_manifest_root = std::fs::canonicalize(&manifest.root_path).map_err(|_| {
            String::from("security: TV store root escapes confined workspace or does not exist")
        })?;
        if !self.policy.is_canonical_under_roots(&canon_manifest_root) {
            return Err(String::from(
                "security: TV store root escapes confined workspace",
            ));
        }

        let cfg = TvSearchConfig {
            line_numbers: true,
            read_mode,
            before_context: context_lines.min(10),
            after_context: context_lines.min(10),
            engine: TvEngineMode::Auto,
            validate_freshness: validate,
            search_binary,
            max_file_size,
            ..TvSearchConfig::default()
        };

        let (matches, stats) = search_store(store_dir, &effective_pat, &cfg)
            .map_err(|e| format!("tv search failed: {e}"))?;

        struct TvGroup {
            path_disp: String,
            lines: Vec<(u64, String)>,
        }
        let mut grouped: Vec<TvGroup> = Vec::new();
        let mut by_path: HashMap<String, usize> = HashMap::new();
        let mut canon_dirs: HashMap<PathBuf, bool> = HashMap::new();
        let mut total_matches = 0usize;
        let mut used_tokens = 0usize;
        let mut truncated = false;
        let token_budget = max_tokens.unwrap_or(usize::MAX);
        let check_dir_confined = |dir: &Path, cache: &mut HashMap<PathBuf, bool>| -> bool {
            if let Some(&ok) = cache.get(dir) {
                return ok;
            }
            let ok = self.policy.is_confined_path(dir);
            cache.insert(dir.to_path_buf(), ok);
            ok
        };
        let check_file_confined = |path: &Path, cache: &mut HashMap<PathBuf, bool>| -> bool {
            match std::fs::symlink_metadata(path) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        self.policy.is_confined_path(path)
                    } else if let Some(parent) = path.parent() {
                        check_dir_confined(parent, cache)
                    } else {
                        self.policy.is_confined_path(path)
                    }
                }
                Err(_) => true,
            }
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
            if self.policy.is_sensitive_path(&abs_path) || self.policy.is_sensitive_path(&owner_abs)
            {
                continue;
            }
            if !check_file_confined(&abs_path, &mut canon_dirs) {
                continue;
            }
            if owner_abs != abs_path && !check_file_confined(&owner_abs, &mut canon_dirs) {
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
                });
                next
            };
            if grouped[idx].lines.len() >= max_per_file {
                truncated = true;
                continue;
            }
            used_tokens = used_tokens.saturating_add(lt);
            grouped[idx].lines.push((line_no, text));
            total_matches += 1;
        }

        let files_matched = grouped.len();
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
                    g.lines.len()
                ));
            } else {
                let mut lines_json = String::from("[");
                for (lidx, (ln, text)) in g.lines.iter().enumerate() {
                    if lidx > 0 {
                        lines_json.push(',');
                    }
                    let (safe_line, r) = self.policy.redact_text(text);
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
                format!(",\"staleFiles\":{{\"checked\":{checked},\"stale\":{stale}}}")
            }
            None => String::new(),
        };
        let tokens_json = if max_tokens.is_some() {
            format!(",\"estimatedTokens\":{used_tokens}")
        } else {
            String::new()
        };
        let out = format!(
            "{{\"tool\":\"{}\",\"backend\":\"tv\",\"store\":\"{}\",\"pattern\":\"{}\",\"mode\":\"{}\",\"readMode\":\"{}\",\"filesMatched\":{},\"totalMatches\":{},\"filesScanned\":{},\"filesPruned\":{},\"truncated\":{},\"timedOut\":false,\"redactedCount\":{}{}{},\"files\":{}}}",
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
            file_entries_json,
        );
        Ok((out, redacted_count))
    }

    fn tool_rgx_multi_search(
        &self,
        args: Option<&Value>,
        arena: &Arena,
    ) -> Result<(String, usize), String> {
        let patterns = arg_str_array(args, arena, "patterns")?;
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

        let target = self
            .policy
            .resolve_confined_path(arg_str(args, arena, "path"))?;
        let mode = arg_str(args, arena, "mode").unwrap_or("regex");
        let case_mode = arg_str(args, arena, "case_mode").unwrap_or("smart");
        let multiline_dotall = arg_bool(args, arena, "multiline_dotall", false);
        let multiline = arg_bool(args, arena, "multiline", false) || multiline_dotall;
        let mut compiled = Vec::with_capacity(patterns.len());
        for &p in &patterns {
            compiled.push(compile_mcp_pattern(p, mode, case_mode, multiline_dotall)?);
        }

        let filter_expr = arg_str(args, arena, "filter")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Filter::parse)
            .transpose()?;
        let glob_pat = arg_str(args, arena, "glob")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let exts = parse_ext_list(arg_str(args, arena, "ext"));
        let context_lines = arg_u64(args, arena, "context_lines", 0).min(10) as usize;
        let files_only = arg_bool(args, arena, "files_only", false);
        let count_only = arg_bool(args, arena, "count_only", false);
        let respect_gitignore = arg_bool(args, arena, "respect_gitignore", true);
        let requested_adapters = arg_bool(args, arena, "adapters", self.policy.adapters_enabled);
        let use_adapters = self.policy.adapters_enabled && requested_adapters;
        let max_matches = arg_u64(args, arena, "max_matches", 50).clamp(1, 500) as usize;
        let max_per_file = arg_u64(args, arena, "max_per_file", 10).clamp(1, 100) as usize;
        let max_tokens = arg_opt_usize(args, arena, "max_tokens");

        let meta = std::fs::metadata(&target)
            .map_err(|e| format!("cannot stat '{}': {e}", target.display()))?;
        let candidates = resolve_search_candidates(
            &target,
            &meta,
            &self.policy,
            respect_gitignore,
            glob_pat,
            &exts,
        )?;

        struct MultiFileHits {
            path: String,
            adapter: bool,
            hits: Vec<(LineHit, Option<String>)>,
        }
        struct PatAccum {
            total_matches: usize,
            files: Vec<MultiFileHits>,
        }
        let mut accums: Vec<PatAccum> = (0..patterns.len())
            .map(|_| PatAccum {
                total_matches: 0,
                files: Vec::new(),
            })
            .collect();

        let began = Instant::now();
        let timeout = Duration::from_millis(self.policy.timeout_ms);
        let mut timed_out = false;
        let mut files_scanned = 0usize;

        for file_path in candidates {
            if accums.iter().all(|a| a.total_matches >= max_matches) {
                break;
            }
            if began.elapsed() >= timeout {
                timed_out = true;
                break;
            }
            let Some(decoded) =
                self.read_and_decode_for_search(&file_path, use_adapters, filter_expr.as_ref())
            else {
                continue;
            };
            files_scanned += 1;

            for doc in &decoded.units {
                let mut sections_cache: Option<Vec<rgx_core::semantic::Section>> = None;
                for (pidx, re) in compiled.iter().enumerate() {
                    if accums[pidx].total_matches >= max_matches {
                        continue;
                    }
                    let remaining = max_matches - accums[pidx].total_matches;
                    let cap = max_per_file.min(remaining);
                    let hits =
                        match_lines_with_context(re, &doc.bytes, cap, context_lines, multiline);
                    if hits.is_empty() {
                        continue;
                    }
                    let sections =
                        sections_cache.get_or_insert_with(|| find_sections(doc.via, &doc.bytes));
                    accums[pidx].total_matches += hits.len();
                    let tagged: Vec<(LineHit, Option<String>)> = hits
                        .into_iter()
                        .map(|h| {
                            let sec = section_for_offset(sections, h.byte_offset)
                                .map(|s| s.label.clone());
                            (h, sec)
                        })
                        .collect();
                    accums[pidx].files.push(MultiFileHits {
                        path: doc.path.clone(),
                        adapter: decoded.adapter_claimed,
                        hits: tagged,
                    });
                }
            }
        }

        let token_budget = max_tokens.unwrap_or(usize::MAX);
        let mut used_tokens = 0usize;
        let mut budget_truncated = timed_out;
        let mut redacted_count = 0usize;
        let mut results_json = String::from("[");

        for (pidx, pat) in patterns.iter().enumerate() {
            if pidx > 0 {
                results_json.push(',');
            }
            let mut pat_files_json = String::from("[");
            let mut pat_files_emitted = 0usize;
            let mut pat_hits_emitted = 0usize;
            if accums[pidx].total_matches >= max_matches {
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
                    pat_hits_emitted += f.hits.len();
                    pat_files_json.push_str(&format!(
                        "{{\"path\":\"{}\",\"matches\":{}}}",
                        escape_json_string(&f.path),
                        f.hits.len()
                    ));
                    continue;
                }
                if count_only {
                    if pat_files_emitted > 0 {
                        pat_files_json.push(',');
                    }
                    pat_files_emitted += 1;
                    pat_hits_emitted += f.hits.len();
                    pat_files_json.push_str(&format!(
                        "{{\"path\":\"{}\",\"count\":{}}}",
                        escape_json_string(&f.path),
                        f.hits.len()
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
                    let (safe_line, r1) = self.policy.redact_text(&h.text);
                    redacted_count += r1;
                    let sec_json = match sec_opt.as_deref() {
                        Some(sec) => {
                            let (safe_sec, rs) = self.policy.redact_text(sec);
                            redacted_count += rs;
                            format!(",\"section\":\"{}\"", escape_json_string(&safe_sec))
                        }
                        None => String::new(),
                    };
                    if context_lines > 0 {
                        let (before_json, r2) = self.redact_string_slice(&h.before);
                        let (after_json, r3) = self.redact_string_slice(&h.after);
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
        let out = format!(
            "{{\"tool\":\"rgx_multi_search\",\"mode\":\"{}\"{},\"filesScanned\":{},\"estimatedTokens\":{},\"truncated\":{},\"timedOut\":{},\"redactedCount\":{},\"results\":{}}}",
            escape_json_string(mode),
            ml_json,
            files_scanned,
            used_tokens,
            budget_truncated,
            timed_out,
            redacted_count,
            results_json
        );
        Ok((out, redacted_count))
    }

    fn tool_rgx_outline(
        &self,
        args: Option<&Value>,
        arena: &Arena,
    ) -> Result<(String, usize), String> {
        let inspected = self.inspect_file_confined(arg_str(args, arena, "path"), "rgx_outline")?;
        let outline = build_outline(
            &inspected.path_str,
            inspected.data.len(),
            &inspected.units,
            &inspected.facts,
        );
        let format_mode = arg_str(args, arena, "format").unwrap_or("json");
        let (safe_text, redacted) = if format_mode == "text" {
            self.policy.redact_text(&outline.render_text())
        } else {
            // Render sections/facts cleanly and redact any inline secrets inside labels/facts.
            let raw_json = outline.render_json();
            let inner = format!(
                "{{\"tool\":\"rgx_outline\",{}",
                raw_json.strip_prefix('{').unwrap_or(&raw_json)
            );
            self.policy.redact_text(&inner)
        };
        Ok((safe_text, redacted))
    }

    fn tool_rgx_inspect(
        &self,
        args: Option<&Value>,
        arena: &Arena,
    ) -> Result<(String, usize), String> {
        if arg_bool(args, arena, "outline", false) {
            return self.tool_rgx_outline(args, arena);
        }
        let inspected = self.inspect_file_confined(arg_str(args, arena, "path"), "rgx_inspect")?;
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

        let format_mode = arg_str(args, arena, "format").unwrap_or("json");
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
            let (safe, redacted) = self.policy.redact_text(&text);
            return Ok((safe, redacted));
        }

        let mut redacted_count = 0usize;
        let mut facts_json = String::from("[");
        for (i, f) in inspected.facts.iter().enumerate() {
            if i > 0 {
                facts_json.push(',');
            }
            let (safe_val, r) = self.policy.redact_text(&f.value);
            redacted_count += r;
            facts_json.push_str(&format!(
                "{{\"name\":\"{}\",\"value\":\"{}\"}}",
                escape_json_string(&f.name),
                escape_json_string(&safe_val)
            ));
        }
        facts_json.push(']');
        let (preview_json, r_prev) = self.redact_string_slice(&preview_lines);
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

    fn tool_rgx_formats(
        &self,
        args: Option<&Value>,
        arena: &Arena,
    ) -> Result<(String, usize), String> {
        let needle = arg_str(args, arena, "query")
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

        let out = format!(
            "{{\"tool\":\"rgx_formats\",\"adaptersEnabled\":{},\"count\":{},\"adapters\":{}}}",
            self.policy.adapters_enabled,
            rows.len(),
            list_json
        );
        Ok((out, 0))
    }

    fn tool_rgx_tv(&self, args: Option<&Value>, arena: &Arena) -> Result<(String, usize), String> {
        let action = arg_str(args, arena, "action")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                String::from("rgx_tv requires 'action' (build|update|inspect|search)")
            })?;

        let raw_store = arg_str(args, arena, "store")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let store_dir = match (raw_store, self.default_tv_store.as_ref()) {
            (Some(raw), _) => {
                if action == "build" {
                    self.policy.resolve_confined_path_allow_new(Some(raw))?
                } else {
                    self.policy.resolve_confined_path(Some(raw))?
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
                let root_dir = self
                    .policy
                    .resolve_confined_path(arg_str(args, arena, "root"))?;
                let pack_size_mb = arg_u64(args, arena, "pack_size_mb", 16).clamp(1, 1024);
                let hidden = arg_bool(args, arena, "hidden", false);
                let no_ignore = arg_bool(args, arena, "no_ignore", false);
                let compact = arg_bool(args, arena, "compact", false);
                let pre_extract = arg_bool(args, arena, "pre_extract", false);
                if pre_extract && !self.policy.adapters_enabled {
                    return Err(String::from(
                        "security: rgx_tv pre_extract=true is blocked when adapters are disabled (--mcp-no-adapters)",
                    ));
                }
                let max_depth = args
                    .and_then(|v| v.get(arena, "max_depth"))
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize);
                let mut globs = mcp_sensitive_exclude_globs(self.policy.allow_sensitive_files);
                if let Some(g) = arg_str(args, arena, "glob")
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
                    .and_then(|v| v.get(arena, "max_pre_extract_ratio"))
                    .and_then(|v| v.as_u64())
                {
                    cfg.max_pre_extract_ratio = r;
                }
                if let Some(raw_bytes) = arg_str(args, arena, "max_pre_extract_bytes") {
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
                Ok((
                    format!(
                        "{{\"tool\":\"rgx_tv\",\"action\":\"inspect\",\"store\":\"{}\",\"root\":\"{}\",\"generation\":{},\"timestampSecs\":{},\"corpus\":\"{:#018x}\",\"totalFiles\":{},\"activeFiles\":{},\"emptyFiles\":{},\"deletedFiles\":{},\"totalPacks\":{},\"totalPayloadBytes\":{},\"verified\":{},\"corruptedPacks\":{}}}",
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
                    ),
                    0,
                ))
            }
            "search" => {
                let pattern = arg_str(args, arena, "pattern")
                    .ok_or_else(|| String::from("rgx_tv action='search' requires 'pattern'"))?;
                let mode = arg_str(args, arena, "mode").unwrap_or("regex");
                let case_mode = arg_str(args, arena, "case_mode").unwrap_or("smart");
                let read_mode = arg_str(args, arena, "read_mode").unwrap_or("buffered");
                let glob_pat = arg_str(args, arena, "glob")
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let exts = parse_ext_list(arg_str(args, arena, "ext"));
                let context_lines = arg_u64(args, arena, "context_lines", 0).min(10) as usize;
                let files_only = arg_bool(args, arena, "files_only", false);
                let count_only = arg_bool(args, arena, "count_only", false);
                let search_binary = arg_bool(args, arena, "text", false);
                let validate = arg_bool(args, arena, "validate", false);
                let max_filesize = arg_str(args, arena, "max_filesize");
                let max_matches = arg_u64(args, arena, "max_matches", 50).clamp(1, 500) as usize;
                let max_per_file = arg_u64(args, arena, "max_per_file", 10).clamp(1, 100) as usize;
                let max_tokens = arg_opt_usize(args, arena, "max_tokens");
                self.run_tv_search_for_mcp(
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
                )
            }
            other => Err(format!(
                "unknown rgx_tv action '{other}'; expected build|update|inspect|search"
            )),
        }
    }

    fn tool_rgx_facts(
        &self,
        args: Option<&Value>,
        arena: &Arena,
    ) -> Result<(String, usize), String> {
        let raw_path = arg_str(args, arena, "path")
            .ok_or_else(|| String::from("rgx_facts requires 'path'"))?;
        let file = self.policy.resolve_confined_path(Some(raw_path))?;
        if self.policy.is_sensitive_path(&file) {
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
        if meta.len() > self.policy.max_file_bytes {
            return Err(format!(
                "file exceeds max_file_bytes ({} bytes): {}",
                self.policy.max_file_bytes,
                file.display()
            ));
        }
        let data =
            std::fs::read(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let path_str = display_path(&file);
        let (format_name, reported) = if self.policy.adapters_enabled {
            crate::rgx_cmd::claimed_by(&self.registry, &path_str, &data)
        } else {
            ("raw", Vec::new())
        };
        let facts = filter::facts_with(&path_str, format_name, &reported);
        let filter_match = match arg_str(args, arena, "filter") {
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
            let (safe_val, r) = self.policy.redact_text(&f.value);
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
            self.policy.adapters_enabled,
            redacted_count,
            filter_field,
            facts_json
        );
        Ok((out, redacted_count))
    }

    fn tool_rgx_extract(
        &self,
        args: Option<&Value>,
        arena: &Arena,
    ) -> Result<(String, usize), String> {
        let raw_path = arg_str(args, arena, "path")
            .ok_or_else(|| String::from("rgx_extract requires 'path'"))?;
        let file = self.policy.resolve_confined_path(Some(raw_path))?;
        if self.policy.is_sensitive_path(&file) {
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
        if meta.len() > self.policy.max_file_bytes {
            return Err(format!(
                "file exceeds max_file_bytes ({} bytes)",
                self.policy.max_file_bytes
            ));
        }
        let raw =
            std::fs::read(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let path_str = display_path(&file);
        let member_filter = arg_str(args, arena, "member")
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let offset_lines = arg_u64(args, arena, "offset_lines", 0) as usize;
        let max_lines = arg_u64(args, arena, "max_lines", 120).clamp(1, 500) as usize;
        let max_chars = arg_u64(args, arena, "max_chars", 16_000).clamp(128, 65_536) as usize;

        let claimed = self.policy.adapters_enabled && self.registry.may_claim_for_path(&path_str);
        let docs: Vec<(String, Vec<u8>)> = if claimed {
            let mut found = Vec::new();
            rgx_core::process(
                &self.registry,
                &path_str,
                &raw,
                0,
                &Ctx::default(),
                &mut found,
            );
            if found.is_empty() {
                if is_likely_binary(&raw) {
                    return Err(format!("adapter claimed '{path_str}' but rendered no text"));
                }
                vec![(path_str.clone(), raw)]
            } else {
                found.into_iter().map(|d| (d.path, d.bytes)).collect()
            }
        } else if is_likely_binary(&raw) {
            return Err(format!(
                "binary file cannot be extracted as text: {path_str}"
            ));
        } else {
            vec![(path_str.clone(), raw)]
        };

        let mut redacted_count = 0usize;
        let mut docs_json = String::from("[");
        let mut first = true;
        for (doc_name, bytes) in docs {
            if let Some(ref mf) = member_filter
                && !doc_name.to_ascii_lowercase().contains(mf)
            {
                continue;
            }
            if !first {
                docs_json.push(',');
            }
            first = false;
            let text_lossy = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text_lossy.lines().collect();
            let total_lines = lines.len();
            let start = offset_lines.min(total_lines);
            let end = (start + max_lines).min(total_lines);
            let joined = lines[start..end].join("\n");
            let truncated_chars = joined.chars().count() > max_chars;
            let clipped: String = joined.chars().take(max_chars).collect();
            let (safe_text, r) = self.policy.redact_text(&clipped);
            redacted_count += r;
            docs_json.push_str(&format!(
                "{{\"name\":\"{}\",\"totalLines\":{},\"offsetLines\":{},\"returnedLines\":{},\"truncated\":{},\"text\":\"{}\"}}",
                escape_json_string(&doc_name),
                total_lines,
                start,
                end - start,
                end < total_lines || truncated_chars,
                escape_json_string(&safe_text)
            ));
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
        args: Option<&Value>,
        arena: &Arena,
    ) -> Result<(String, usize), String> {
        let query = arg_str(args, arena, "query").unwrap_or("");
        let target = self
            .policy
            .resolve_confined_path(arg_str(args, arena, "path"))?;
        let limit = arg_u64(args, arena, "limit", 50).clamp(1, 500) as usize;
        let respect_gitignore = arg_bool(args, arena, "respect_gitignore", true);
        let profile = arg_str(args, arena, "exclude_profile")
            .and_then(ExclusionProfile::parse)
            .unwrap_or(ExclusionProfile::Dev);

        let root_str = display_path(&target);
        let source = source_for_with(
            root_str.as_bytes().to_vec(),
            2,
            WalkOptions {
                gitignore: respect_gitignore,
                profile,
                ..WalkOptions::default()
            },
        );
        let listings = source.enumerate()?;
        let idx = Index::build_with_rules(
            listings,
            0,
            crate::now_secs(),
            root_str.as_bytes(),
            &Rules::default(),
        );
        let live = rgy_name_core::live::Live::with_root(idx, root_str.as_bytes());
        let alts = Alternatives::parse(query, "")?;
        let searcher = Searcher { live: &live };
        let ask_limit = limit.saturating_mul(2).max(limit);
        let hits = searcher.search_alternatives(&alts.alts, ask_limit);

        let mut buf = Vec::new();
        let mut hits_json = String::from("[");
        let mut emitted = 0usize;
        for h in &hits {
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
            let rel_clean = rel.trim_start_matches(['/', '\\']);
            let full = target.join(rel_clean);
            if !self.policy.is_confined_path(&full) || self.policy.is_sensitive_path(&full) {
                continue;
            }
            let is_dir = match &h.over {
                Some(path) => live
                    .over
                    .get(path.as_slice())
                    .is_some_and(|o| o.kind & 3 == KIND_DIR),
                None => live.base.kind()[h.idx as usize] & 3 == KIND_DIR,
            };
            if emitted > 0 {
                hits_json.push(',');
            }
            emitted += 1;
            hits_json.push_str(&format!(
                "{{\"path\":\"{}\",\"rel\":\"{}\",\"isDir\":{}}}",
                escape_json_string(&display_path(&full)),
                escape_json_string(rel_clean),
                is_dir
            ));
        }
        hits_json.push(']');

        let mut warn_json = String::from("[");
        for (i, w) in alts.warnings.iter().enumerate() {
            if i > 0 {
                warn_json.push(',');
            }
            warn_json.push('"');
            warn_json.push_str(&escape_json_string(w));
            warn_json.push('"');
        }
        warn_json.push(']');

        Ok((
            format!(
                "{{\"tool\":\"rgy_files\",\"root\":\"{}\",\"query\":\"{}\",\"total\":{},\"warnings\":{},\"hits\":{}}}",
                escape_json_string(&root_str),
                escape_json_string(query),
                emitted,
                warn_json,
                hits_json
            ),
            0,
        ))
    }

    fn tool_rgy_retrieve(
        &mut self,
        args: Option<&Value>,
        arena: &Arena,
    ) -> Result<(String, usize), String> {
        let query = arg_str(args, arena, "query")
            .ok_or_else(|| String::from("rgy_retrieve requires 'query'"))?;
        if query.trim().is_empty() {
            return Err(String::from("rgy_retrieve requires a non-empty 'query'"));
        }
        let mode_str = arg_str(args, arena, "mode").unwrap_or("hybrid");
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
        let lang_order = arg_str(args, arena, "lang_order")
            .map(str::to_string)
            .or_else(|| self.base_opts.lang_order.clone());
        let rerank = arg_bool(args, arena, "rerank", false);
        let limit = arg_u64(args, arena, "limit", 20).clamp(1, 100) as usize;

        let tv_key = self
            .base_opts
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
        let session = if let Some(existing) = self.sessions.get(&cache_key) {
            existing.clone()
        } else {
            let mut opts = self.base_opts.clone();
            opts.mode = mode;
            opts.rerank = rerank;
            opts.lang_order = lang_order.clone();
            opts.root = display_path(&self.policy.allowed_roots[0]);
            if opts.tv_dir.is_none()
                && let Some(ref tv_path) = self.default_tv_store
            {
                opts.tv_dir = Some(tv_path.display().to_string());
            }
            let opened = Rc::new(RetrievalSession::open(&opts)?);
            self.sessions.insert(cache_key, opened.clone());
            opened
        };

        let ask_limit = limit.saturating_mul(2).max(limit);
        let hits = session.answer(query, ask_limit)?;

        let mut redacted_count = 0usize;
        let mut hits_json = String::from("[");
        let mut emitted = 0usize;
        for h in &hits {
            if emitted >= limit {
                break;
            }
            let path_text = String::from_utf8_lossy(&h.path);
            let p = Path::new(path_text.as_ref());
            if !self.policy.is_confined_path(p) || self.policy.is_sensitive_path(p) {
                continue;
            }
            let (safe_section, r) = self.policy.redact_text(&h.section);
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
        let mut status_opts = self.base_opts.clone();
        status_opts.root = display_path(&self.policy.allowed_roots[0]);
        let report = crate::commands::status_report(&status_opts)?;
        let report_json = rgy_cli::to_json_string(&rgy_cli::render_status_json(&report));
        Ok(format!(
            "{{\"tool\":\"rgy_status\",\"server\":\"{}\",\"version\":\"{}\",\"profile\":\"{}\",\"security\":{},\"artifacts\":{},\"index\":{},\"embeddedRgxAdapters\":{}}}",
            escape_json_string(SERVER_NAME),
            escape_json_string(SERVER_VERSION),
            escape_json_string(&self.profile),
            self.security_summary_json(),
            self.artifacts.stats_json(),
            report_json,
            self.adapters_summary_json()
        ))
    }

    fn tool_rgy_policy(&mut self, args: Option<&Value>, arena: &Arena) -> Result<String, String> {
        let action = arg_str(args, arena, "action").unwrap_or("get");
        match action {
            "get" => Ok(format!(
                "{{\"ok\":true,\"action\":\"get\",\"security\":{}}}",
                self.security_summary_json()
            )),
            "set" => {
                if self.policy.lock_config {
                    return Err(String::from(
                        "blocked by --mcp-lock-config: runtime policy mutations are disabled",
                    ));
                }
                if let Some(inline) = args
                    .and_then(|v| v.get(arena, "max_inline_bytes"))
                    .and_then(|v| v.as_u64())
                {
                    self.artifacts.set_max_inline_bytes(inline as usize);
                }
                if let Some(t) = args
                    .and_then(|v| v.get(arena, "timeout_ms"))
                    .and_then(|v| v.as_u64())
                {
                    self.policy.timeout_ms = t.clamp(
                        crate::mcp_security::MIN_TIMEOUT_MS,
                        crate::mcp_security::MAX_TIMEOUT_MS,
                    );
                }
                if let Some(lo) = arg_str(args, arena, "default_lang_order") {
                    self.base_opts.lang_order = if lo.trim().is_empty() {
                        None
                    } else {
                        Some(lo.to_string())
                    };
                    self.sessions.clear();
                }
                if let Some(ae) = args
                    .and_then(|v| v.get(arena, "adapters_enabled"))
                    .and_then(|v| v.as_bool())
                {
                    self.policy.adapters_enabled = ae;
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

    fn tool_artifact_query(
        &mut self,
        args: Option<&Value>,
        arena: &Arena,
    ) -> Result<String, String> {
        let id = arg_str(args, arena, "id");
        let mode = match arg_str(args, arena, "mode") {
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
        let path = arg_str(args, arena, "path");
        let offset = arg_u64(args, arena, "offset", 0) as usize;
        let limit = arg_u64(args, arena, "limit", 20) as usize;
        let query = arg_str(args, arena, "query");
        let is_regex = arg_bool(args, arena, "regex", false);
        let case_insensitive = arg_bool(args, arena, "case_insensitive", false);
        self.artifacts.query(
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

    fn tool_search(&self, args: Option<&Value>, arena: &Arena) -> Result<String, String> {
        let query = arg_str(args, arena, "query").unwrap_or("");
        let top_k = arg_u64(args, arena, "top_k", 6) as usize;
        let include_schema = arg_bool(args, arena, "include_schema", false);
        Ok(self.tool_index.search(query, top_k, include_schema))
    }

    // -------------------------------------------------------------------------
    // Security / Adapter summary builders & helpers
    // -------------------------------------------------------------------------

    fn inspect_file_confined(
        &self,
        raw_path: Option<&str>,
        action: &str,
    ) -> Result<ConfinedFileUnits, String> {
        let path = raw_path.ok_or_else(|| format!("{action} requires 'path'"))?;
        let file = self.policy.resolve_confined_path(Some(path))?;
        if self.policy.is_sensitive_path(&file) {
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
        if meta.len() > self.policy.max_file_bytes {
            return Err(format!(
                "file exceeds max_file_bytes ({} bytes): {}",
                self.policy.max_file_bytes,
                file.display()
            ));
        }
        let data =
            std::fs::read(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let path_str = display_path(&file);
        if !self.policy.adapters_enabled {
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
            max_file_size: self.policy.max_file_bytes as usize,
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

    fn read_and_decode_for_search(
        &self,
        file_path: &Path,
        use_adapters: bool,
        filter_expr: Option<&Filter>,
    ) -> Option<DecodedSearchFile> {
        let path_bytes = file_path.to_string_lossy();
        if placeholder::is_placeholder_path(path_bytes.as_bytes()) {
            return None;
        }
        let fmeta = std::fs::metadata(file_path).ok()?;
        if !fmeta.is_file() || fmeta.len() > self.policy.max_file_bytes {
            return None;
        }
        let raw = std::fs::read(file_path).ok()?;
        let path_disp = display_path(file_path);
        let adapter_claimed = use_adapters && self.registry.may_claim_for_path(&path_disp);

        if let Some(flt) = filter_expr {
            let (format_name, extra_facts) = if adapter_claimed {
                crate::rgx_cmd::claimed_by(&self.registry, &path_disp, &raw)
            } else {
                ("raw", Vec::new())
            };
            let facts = filter::facts_with(&path_disp, format_name, &extra_facts);
            if !flt.matches(&facts) {
                return None;
            }
        }

        let units = if adapter_claimed {
            let mut found = Vec::new();
            rgx_core::process(
                &self.registry,
                &path_disp,
                &raw,
                0,
                &Ctx::default(),
                &mut found,
            );
            if found.is_empty() {
                if is_likely_binary(&raw) {
                    Vec::new()
                } else {
                    vec![Found {
                        path: path_disp,
                        bytes: raw,
                        via: "raw",
                    }]
                }
            } else {
                found
            }
        } else if is_likely_binary(&raw) {
            Vec::new()
        } else {
            vec![Found {
                path: path_disp,
                bytes: raw,
                via: "raw",
            }]
        };

        if units.is_empty() {
            return None;
        }
        Some(DecodedSearchFile {
            adapter_claimed,
            units,
        })
    }

    fn security_summary_json(&self) -> String {
        let mut roots = String::from("[");
        for (i, r) in self.policy.allowed_roots.iter().enumerate() {
            if i > 0 {
                roots.push(',');
            }
            roots.push('"');
            roots.push_str(&escape_json_string(&display_path(r)));
            roots.push('"');
        }
        roots.push(']');
        let exposed_env_count =
            crate::mcp_security::sanitized_env_pairs(self.policy.sanitize_env).len();
        let tv_store_json = match self.default_tv_store.as_ref() {
            Some(p) => format!("\"{}\"", escape_json_string(&display_path(p))),
            None => String::from("null"),
        };
        format!(
            "{{\"confinedRoots\":{},\"tvStore\":{},\"lockConfig\":{},\"adaptersEnabled\":{},\"redactSecrets\":{},\"allowSensitiveFiles\":{},\"sanitizeEnv\":{},\"sanitizedEnvCount\":{},\"maxFrameBytes\":{},\"maxInlineBytes\":{},\"timeoutMs\":{},\"memoryLimit\":\"{}\",\"resolvedMemoryLimitMB\":{},\"totalHostRAMMB\":{},\"availHostRAMMB\":{},\"auditLogEnabled\":{}}}",
            roots,
            tv_store_json,
            self.policy.lock_config,
            self.policy.adapters_enabled,
            self.policy.redact_secrets,
            self.policy.allow_sensitive_files,
            self.policy.sanitize_env,
            exposed_env_count,
            self.policy.max_frame_bytes,
            self.artifacts.max_inline_bytes(),
            self.policy.timeout_ms,
            escape_json_string(&self.policy.memory_limit_spec),
            self.policy.resolved_memory_limit_bytes / (1024 * 1024),
            self.policy.total_host_ram_bytes / (1024 * 1024),
            self.policy.avail_host_ram_bytes / (1024 * 1024),
            self.audit.is_enabled(),
        )
    }

    fn adapters_summary_json(&self) -> String {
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
            self.policy.adapters_enabled, total_adapters, ready_adapters, claimed
        )
    }

    fn redact_string_slice(&self, items: &[String]) -> (String, usize) {
        let mut total_r = 0usize;
        let mut out = String::from("[");
        for (i, s) in items.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let (safe, r) = self.policy.redact_text(s);
            total_r += r;
            out.push('"');
            out.push_str(&escape_json_string(&safe));
            out.push('"');
        }
        out.push(']');
        (out, total_r)
    }

    fn rpc_result(id_raw: &str, result_json: &str) -> String {
        format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_raw},\"result\":{result_json}}}")
    }

    fn rpc_error(id_raw: &str, code: i32, message: &str) -> String {
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id_raw},\"error\":{{\"code\":{code},\"message\":\"{}\"}}}}",
            escape_json_string(message)
        )
    }

    fn tool_result_json(text: &str, is_error: bool) -> String {
        format!(
            "{{\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}],\"isError\":{is_error}}}",
            escape_json_string(text)
        )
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

struct ConfinedFileUnits {
    path_str: String,
    data: Vec<u8>,
    units: Vec<Found>,
    facts: Vec<Field>,
    fell_through_raw: bool,
}

struct DecodedSearchFile {
    adapter_claimed: bool,
    units: Vec<Found>,
}

fn compile_mcp_pattern(
    pattern: &str,
    mode: &str,
    case_mode: &str,
    dot_all: bool,
) -> Result<ByteRegex, String> {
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

fn resolve_search_candidates(
    target: &Path,
    meta: &std::fs::Metadata,
    policy: &SecurityPolicy,
    respect_gitignore: bool,
    glob_pat: Option<&str>,
    exts: &[String],
) -> Result<Vec<PathBuf>, String> {
    if meta.is_file() {
        if policy.is_sensitive_path(target) {
            return Err(format!(
                "security: access denied for sensitive file '{}'",
                target.display()
            ));
        }
        Ok(vec![target.to_path_buf()])
    } else if meta.is_dir() {
        collect_confined_files(
            target,
            policy,
            respect_gitignore,
            glob_pat,
            exts,
            policy.max_files_scanned,
        )
    } else {
        Err(format!(
            "not a regular file or directory: {}",
            target.display()
        ))
    }
}

fn collect_confined_files(
    dir: &Path,
    policy: &SecurityPolicy,
    respect_gitignore: bool,
    glob_pat: Option<&str>,
    exts: &[String],
    cap: usize,
) -> Result<Vec<PathBuf>, String> {
    let dir_str = display_path(dir);
    let source = source_for_with(
        dir_str.as_bytes().to_vec(),
        2,
        WalkOptions {
            gitignore: respect_gitignore,
            profile: ExclusionProfile::Dev,
            ..WalkOptions::default()
        },
    );
    let listings = source.enumerate()?;
    let idx = Index::build_with_rules(
        listings,
        0,
        crate::now_secs(),
        dir_str.as_bytes(),
        &Rules::default(),
    );
    let kinds = idx.kind();
    let mut buf = Vec::new();
    let mut files = Vec::new();
    let mut canon_dirs: HashMap<PathBuf, bool> = HashMap::new();
    let check_dir_confined = |d: &Path, cache: &mut HashMap<PathBuf, bool>| -> bool {
        if let Some(&ok) = cache.get(d) {
            return ok;
        }
        let ok = policy.is_confined_path(d);
        cache.insert(d.to_path_buf(), ok);
        ok
    };
    for (i, &kind) in kinds.iter().enumerate().take(idx.n).skip(1) {
        if kind & 3 != 0 {
            continue; // skip directories and symlinks
        }
        idx.path(i, &mut buf);
        let rel = rgy_engine::console::spell(&buf);
        let rel_clean = rel.trim_start_matches(['/', '\\']);
        if rel_clean.is_empty() {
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
        let confined = match std::fs::symlink_metadata(&full) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    policy.is_confined_path(&full)
                } else if let Some(parent) = full.parent() {
                    check_dir_confined(parent, &mut canon_dirs)
                } else {
                    policy.is_confined_path(&full)
                }
            }
            Err(_) => false,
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

fn format_mcp_hit_json(
    line_no: usize,
    end_line: usize,
    score: Option<f64>,
    sec_json: &str,
    safe_line: &str,
    ctx: Option<(&str, &str)>,
) -> String {
    let end_json = if end_line > line_no {
        format!(",\"endLine\":{end_line}")
    } else {
        String::new()
    };
    let score_json = match score {
        Some(s) => format!(",\"score\":{s:.3}"),
        None => String::new(),
    };
    match ctx {
        Some((before_json, after_json)) => format!(
            "{{\"line\":{}{end_json}{score_json}{sec_json},\"text\":\"{}\",\"before\":{before_json},\"after\":{after_json}}}",
            line_no,
            escape_json_string(safe_line)
        ),
        None => format!(
            "{{\"line\":{}{end_json}{score_json}{sec_json},\"text\":\"{}\"}}",
            line_no,
            escape_json_string(safe_line)
        ),
    }
}

fn match_lines_with_context(
    re: &ByteRegex,
    buf: &[u8],
    max_per_file: usize,
    context: usize,
    multiline: bool,
) -> Vec<LineHit> {
    let mut hits = Vec::new();
    let mut last_line_start = usize::MAX;
    let mut prev_ls = 0usize;
    let mut prev_line_no = 1usize;
    let mut at = 0usize;
    while at <= buf.len() && hits.len() < max_per_file {
        let Some(m) = re.search(buf, at) else {
            break;
        };
        let ls = rgx_core::memchr::memrchr(b'\n', &buf[..m.start]).map_or(0, |p| p + 1);
        if ls != last_line_start {
            last_line_start = ls;
            let line_no =
                prev_line_no + rgx_core::memchr::memchr_iter(b'\n', &buf[prev_ls..ls]).count();
            prev_ls = ls;
            prev_line_no = line_no;
            let last_byte = if multiline && m.end > m.start {
                m.end - 1
            } else {
                m.start
            };
            let end_line = if multiline {
                line_no + rgx_core::memchr::memchr_iter(b'\n', &buf[m.start..last_byte]).count()
            } else {
                line_no
            };
            let le = rgx_core::memchr::memchr(b'\n', &buf[last_byte..])
                .map_or(buf.len(), |p| last_byte + p);
            let max_bytes = if multiline { 4000 } else { 500 };
            let raw = String::from_utf8_lossy(&buf[ls..le.min(ls + max_bytes)]);
            let text = if multiline {
                raw.replace("\r\n", "\n").trim_end_matches('\r').to_string()
            } else {
                raw.trim_end_matches('\r').to_string()
            };

            let mut before = Vec::new();
            if context > 0 {
                let mut cur_end = ls;
                for _ in 0..context {
                    if cur_end == 0 {
                        break;
                    }
                    let line_end = cur_end - 1; // points at '\n'
                    let prev_start =
                        rgx_core::memchr::memrchr(b'\n', &buf[..line_end]).map_or(0, |p| p + 1);
                    before.push(
                        String::from_utf8_lossy(&buf[prev_start..line_end.min(prev_start + 500)])
                            .trim_end_matches('\r')
                            .to_string(),
                    );
                    cur_end = prev_start;
                }
                before.reverse();
            }

            let mut after = Vec::new();
            if context > 0 && le < buf.len() {
                let mut cur = le + 1;
                for _ in 0..context {
                    if cur >= buf.len() {
                        break;
                    }
                    let next_end =
                        rgx_core::memchr::memchr(b'\n', &buf[cur..]).map_or(buf.len(), |p| cur + p);
                    after.push(
                        String::from_utf8_lossy(&buf[cur..next_end.min(cur + 500)])
                            .trim_end_matches('\r')
                            .to_string(),
                    );
                    if next_end >= buf.len() {
                        break;
                    }
                    cur = next_end + 1;
                }
            }

            hits.push(LineHit {
                line_no,
                end_line,
                byte_offset: ls,
                text,
                before,
                after,
            });
        }
        at = if m.end > m.start { m.end } else { m.start + 1 };
    }
    hits
}

fn mcp_sensitive_exclude_globs(allow_sensitive_files: bool) -> Vec<String> {
    if allow_sensitive_files {
        return Vec::new();
    }
    vec![
        String::from("!.env"),
        String::from("!.env.*"),
        String::from("!*.pem"),
        String::from("!*.key"),
        String::from("!*.p12"),
        String::from("!*.pfx"),
        String::from("!**/.ssh/**"),
        String::from("!**/.aws/credentials"),
        String::from("!**/.gnupg/**"),
    ]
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

fn encode_id(val: &Value, arena: &Arena) -> String {
    match val {
        Value::Null => String::from("null"),
        Value::String(idx) => format!("\"{}\"", escape_json_string(arena.get_string(*idx))),
        Value::I64(_) | Value::U64(_) | Value::F64(_) => {
            let n = val.to_number().expect("numeric value");
            match n.as_i64() {
                Some(i) => i.to_string(),
                None => format!("{:?}", n.as_f64()),
            }
        }
        _ => String::from("null"),
    }
}

fn arg_str<'a>(args: Option<&Value>, arena: &'a Arena, key: &str) -> Option<&'a str> {
    args.and_then(|v| v.get(arena, key))
        .and_then(|v| v.as_str(arena))
}

fn arg_bool(args: Option<&Value>, arena: &Arena, key: &str, default: bool) -> bool {
    args.and_then(|v| v.get(arena, key))
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

fn arg_u64(args: Option<&Value>, arena: &Arena, key: &str, default: u64) -> u64 {
    args.and_then(|v| v.get(arena, key))
        .and_then(|v| v.as_u64())
        .unwrap_or(default)
}

fn arg_opt_usize(args: Option<&Value>, arena: &Arena, key: &str) -> Option<usize> {
    args.and_then(|v| v.get(arena, key))
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
}

fn arg_str_array<'a>(
    args: Option<&Value>,
    arena: &'a Arena,
    key: &str,
) -> Result<Vec<&'a str>, String> {
    let Some(arr_val) = args.and_then(|v| v.get(arena, key)) else {
        return Err(format!("missing required string array '{key}'"));
    };
    let Some(items) = arr_val.as_array(arena) else {
        return Err(format!("parameter '{key}' must be an array of strings"));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str(arena) else {
            return Err(format!("parameter '{key}' items must all be strings"));
        };
        out.push(s);
    }
    Ok(out)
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
                    "mode",
                    "string",
                    "Match mode: regex (default), literal, or symbol.",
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
                    "Return only per-file match counts.",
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
                    "TV pack read strategy: buffered (default), mmap, or serial.",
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
                    "mode",
                    "string",
                    "Match mode: regex (default), literal, or symbol.",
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
                    "Return only per-file match counts per pattern.",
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
                    "Required action: build, update, inspect, or search.",
                ),
                (
                    "store",
                    "string",
                    "Confined TV pack-store directory (default: server --tv-dir if set).",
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
                    "TV pack read mode: buffered (default), mmap, or serial.",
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
            description: "Inspect a confined file's path, extension, format, and embedded rgx adapter metadata facts, optionally evaluating an rgx filter DSL predicate.",
            tags: "facts metadata filter adapter inspect mime pdf archive",
            params: vec![
                ("path", "string", "Confined file path to inspect."),
                (
                    "filter",
                    "string",
                    "Optional rgx filter DSL expression (e.g. 'ext:zip AND format:zip').",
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

        let _ = std::fs::remove_dir_all(&dir);
    }
}
