// SPDX-License-Identifier: Apache-2.0

//! Token-reduction context layer for `rgy --mcp`, adapted from `ahk-mcp`'s
//! `ArtifactStore` (Session RAG) and `ToolIndex` (Tool RAG):
//!
//! 1. **`ArtifactStore`**: spills oversized JSON/text payloads into a RAM LRU
//!    cache (`art-XXXX`), returning a compact structural summary envelope to
//!    protect the LLM context window. `artifact_query` inspects spilled artifacts
//!    surgically via `stats`, `slice`, JSON `path`, or `search` (BM25 / regex).
//! 2. **`ToolIndex`**: identifier-aware (`snake_case`, `camelCase`) BM25 index
//!    over all MCP tools so `--mcp-profile compact` can keep `tools/list` lean
//!    and let models discover deferred tools via `tool_search`.

use std::collections::{BTreeMap, HashMap, VecDeque};

use rgx_core::regex::ByteRegex;
use rgx_core::tanukijson::{self, Arena, Value, escape_json_string};

const DEFAULT_MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ArtifactEntry {
    pub id: String,
    pub tool: String,
    pub payload: String,
    pub bytes: usize,
}

/// LRU-bounded RAM store for oversized MCP tool responses.
pub struct ArtifactStore {
    max_inline_bytes: usize,
    max_total_bytes: usize,
    next_seq: u64,
    total_bytes: usize,
    evictions: u64,
    lru: VecDeque<String>, // front = MRU, back = LRU
    map: HashMap<String, ArtifactEntry>,
}

impl ArtifactStore {
    pub fn new(max_inline_bytes: usize, resolved_memory_limit_bytes: u64) -> Self {
        let mem_cap = if resolved_memory_limit_bytes == 0 {
            DEFAULT_MAX_TOTAL_BYTES
        } else {
            usize::try_from(resolved_memory_limit_bytes / 8)
                .unwrap_or(DEFAULT_MAX_TOTAL_BYTES)
                .clamp(256 * 1024, DEFAULT_MAX_TOTAL_BYTES)
        };
        Self {
            max_inline_bytes,
            max_total_bytes: mem_cap,
            next_seq: 0,
            total_bytes: 0,
            evictions: 0,
            lru: VecDeque::new(),
            map: HashMap::new(),
        }
    }

    pub fn max_inline_bytes(&self) -> usize {
        self.max_inline_bytes
    }

    pub fn set_max_inline_bytes(&mut self, bytes: usize) {
        self.max_inline_bytes = bytes;
    }

    pub fn should_spill(tool: &str) -> bool {
        !matches!(
            tool,
            "artifact_query" | "tool_search" | "rgy_status" | "rgy_policy"
        )
    }

    /// Spill `payload` into the LRU cache when larger than `max_inline_bytes`
    /// and not forced inline. Returns `Some(compact_envelope_json)` when spilled.
    pub fn maybe_spill(&mut self, tool: &str, payload: &str, force_inline: bool) -> Option<String> {
        if force_inline || self.max_inline_bytes == 0 || !Self::should_spill(tool) {
            return None;
        }
        if payload.len() <= self.max_inline_bytes {
            return None;
        }
        let id = self.put(tool, payload.to_string());
        let line_count = payload.lines().count();
        let preview: String = payload.chars().take(360).collect();
        let top_keys = extract_top_keys(payload);
        let keys_json = json_string_array(&top_keys);
        Some(format!(
            "{{\"spilled\":true,\"artifactId\":\"{}\",\"tool\":\"{}\",\"totalBytes\":{},\"lineCount\":{},\"topKeys\":{},\"summary\":\"{}\",\"hint\":\"Use artifact_query with id=\\\"{}\\\" and mode=\\\"stats\\\"|\\\"slice\\\"|\\\"path\\\"|\\\"search\\\".\"}}",
            escape_json_string(&id),
            escape_json_string(tool),
            payload.len(),
            line_count,
            keys_json,
            escape_json_string(&preview),
            escape_json_string(&id),
        ))
    }

    pub fn put(&mut self, tool: &str, payload: String) -> String {
        self.next_seq += 1;
        let id = format!("art-{:04}", self.next_seq);
        let bytes = payload.len();
        self.total_bytes += bytes;
        self.lru.push_front(id.clone());
        self.map.insert(
            id.clone(),
            ArtifactEntry {
                id: id.clone(),
                tool: tool.to_string(),
                payload,
                bytes,
            },
        );
        self.evict_if_needed();
        id
    }

    pub fn get(&mut self, id: &str) -> Option<&ArtifactEntry> {
        if !self.map.contains_key(id) {
            return None;
        }
        self.touch_lru(id);
        self.map.get(id)
    }

    fn touch_lru(&mut self, id: &str) {
        if let Some(pos) = self.lru.iter().position(|x| x == id) {
            self.lru.remove(pos);
            self.lru.push_front(id.to_string());
        }
    }

    fn evict_if_needed(&mut self) {
        while self.total_bytes > self.max_total_bytes && self.lru.len() > 1 {
            let Some(oldest) = self.lru.pop_back() else {
                break;
            };
            if let Some(entry) = self.map.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(entry.bytes);
                self.evictions += 1;
            }
        }
    }

    pub fn list_json(&self) -> String {
        let mut items = String::from("[");
        for (idx, id) in self.lru.iter().enumerate() {
            let Some(entry) = self.map.get(id) else {
                continue;
            };
            if idx > 0 {
                items.push(',');
            }
            let lines = entry.payload.lines().count();
            items.push_str(&format!(
                "{{\"id\":\"{}\",\"tool\":\"{}\",\"bytes\":{},\"lines\":{}}}",
                escape_json_string(&entry.id),
                escape_json_string(&entry.tool),
                entry.bytes,
                lines
            ));
        }
        items.push(']');
        format!(
            "{{\"mode\":\"list\",\"count\":{},\"totalBytes\":{},\"maxTotalBytes\":{},\"evictions\":{},\"artifacts\":{}}}",
            self.map.len(),
            self.total_bytes,
            self.max_total_bytes,
            self.evictions,
            items
        )
    }

    /// Execute `artifact_query` over stored artifacts (`list`, `stats`, `slice`, `path`, `search`).
    #[allow(clippy::too_many_arguments)]
    pub fn query(
        &mut self,
        id: &str,
        mode: &str,
        path: Option<&str>,
        offset: usize,
        limit: usize,
        query: Option<&str>,
        is_regex: bool,
        case_insensitive: bool,
    ) -> Result<String, String> {
        if mode == "list" {
            return Ok(self.list_json());
        }
        let entry = self
            .get(id)
            .ok_or_else(|| format!("unknown or evicted artifact: {id}"))?;
        let capped_limit = limit.clamp(1, 200);

        match mode {
            "stats" => {
                let line_count = entry.payload.lines().count();
                let mut array_lens = String::from("{");
                let mut first = true;
                let top_keys = if let Ok(arena) = tanukijson::parse(&entry.payload) {
                    let root = arena.root();
                    let keys: Vec<String> =
                        root.keys(&arena).into_iter().map(str::to_string).collect();
                    for k in &keys {
                        if let Some(v) = root.get(&arena, k)
                            && let Some(arr) = v.as_array(&arena)
                        {
                            if !first {
                                array_lens.push(',');
                            }
                            first = false;
                            array_lens.push_str(&format!(
                                "\"{}\":{}",
                                escape_json_string(k),
                                arr.len()
                            ));
                        }
                    }
                    keys
                } else {
                    Vec::new()
                };
                array_lens.push('}');
                Ok(format!(
                    "{{\"id\":\"{}\",\"tool\":\"{}\",\"totalBytes\":{},\"lineCount\":{},\"topKeys\":{},\"arrayLengths\":{}}}",
                    escape_json_string(&entry.id),
                    escape_json_string(&entry.tool),
                    entry.bytes,
                    line_count,
                    json_string_array(&top_keys),
                    array_lens
                ))
            }
            "path" => {
                let p =
                    path.ok_or_else(|| String::from("artifact_query mode='path' requires 'path'"))?;
                let arena = tanukijson::parse(&entry.payload)
                    .map_err(|e| format!("artifact is not JSON: {e}"))?;
                let resolved = resolve_json_path(&arena, arena.root(), p)?;
                Ok(format!(
                    "{{\"id\":\"{}\",\"path\":\"{}\",\"value\":{}}}",
                    escape_json_string(&entry.id),
                    escape_json_string(p),
                    resolved
                ))
            }
            "slice" => {
                if let Some(p) = path
                    && !p.trim().is_empty()
                    && let Ok(arena) = tanukijson::parse(&entry.payload)
                    && let Ok(val) = resolve_json_value(&arena, arena.root(), p)
                    && let Some(arr) = val.as_array(&arena)
                {
                    let total = arr.len();
                    let start = offset.min(total);
                    let end = (start + capped_limit).min(total);
                    let mut items = String::from("[");
                    for (idx, item) in arr[start..end].iter().enumerate() {
                        if idx > 0 {
                            items.push(',');
                        }
                        items.push_str(&tanukijson::to_string(*item, &arena));
                    }
                    items.push(']');
                    return Ok(format!(
                        "{{\"id\":\"{}\",\"mode\":\"slice\",\"path\":\"{}\",\"offset\":{},\"returned\":{},\"total\":{},\"items\":{}}}",
                        escape_json_string(&entry.id),
                        escape_json_string(p),
                        start,
                        end - start,
                        total,
                        items
                    ));
                }
                let end = offset.saturating_add(capped_limit);
                let mut total = 0usize;
                let mut returned = 0usize;
                let mut items = String::from("[");
                for (i, line) in entry.payload.lines().enumerate() {
                    total += 1;
                    if i >= offset && i < end {
                        if returned > 0 {
                            items.push(',');
                        }
                        returned += 1;
                        items.push_str(&format!(
                            "{{\"line\":{},\"text\":\"{}\"}}",
                            i + 1,
                            escape_json_string(line)
                        ));
                    }
                }
                items.push(']');
                let start = offset.min(total);
                Ok(format!(
                    "{{\"id\":\"{}\",\"mode\":\"slice\",\"offset\":{},\"returned\":{},\"total\":{},\"lines\":{}}}",
                    escape_json_string(&entry.id),
                    start,
                    returned,
                    total,
                    items
                ))
            }
            "search" => {
                let q = query
                    .ok_or_else(|| String::from("artifact_query mode='search' requires 'query'"))?;
                if q.trim().is_empty() {
                    return Err(String::from("artifact_query query cannot be empty"));
                }
                let compiled = if is_regex {
                    Some(
                        ByteRegex::new_multiline(q.as_bytes(), case_insensitive, false)
                            .map_err(|e| format!("invalid regex '{q}': {e}"))?,
                    )
                } else {
                    None
                };
                let q_tokens = tokenize_identifier(q);
                let q_low = q.to_ascii_lowercase();

                // Prefer searching array items when `path` targets a JSON array, else search lines.
                if let Some(p) = path
                    && !p.trim().is_empty()
                    && let Ok(arena) = tanukijson::parse(&entry.payload)
                    && let Ok(val) = resolve_json_value(&arena, arena.root(), p)
                    && let Some(arr) = val.as_array(&arena)
                {
                    let mut scored: Vec<(f64, usize, String)> = Vec::new();
                    for (idx, item) in arr.iter().enumerate() {
                        let txt = tanukijson::to_string(*item, &arena);
                        if let Some(s) = score_fragment(&txt, &q_low, &q_tokens, compiled.as_ref())
                        {
                            scored.push((s, idx, txt));
                        }
                    }
                    scored.sort_by(|a, b| {
                        b.0.partial_cmp(&a.0)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| a.1.cmp(&b.1))
                    });
                    let total_hits = scored.len();
                    let take_n = total_hits.min(capped_limit);
                    let mut hits_json = String::from("[");
                    for (i, (_, idx, raw)) in scored.into_iter().take(take_n).enumerate() {
                        if i > 0 {
                            hits_json.push(',');
                        }
                        hits_json.push_str(&format!("{{\"index\":{idx},\"item\":{raw}}}"));
                    }
                    hits_json.push(']');
                    return Ok(format!(
                        "{{\"id\":\"{}\",\"mode\":\"search\",\"path\":\"{}\",\"matches\":{},\"items\":{}}}",
                        escape_json_string(&entry.id),
                        escape_json_string(p),
                        total_hits,
                        hits_json
                    ));
                }

                let mut scored: Vec<(f64, usize, &str)> = Vec::new();
                for (idx, line) in entry.payload.lines().enumerate() {
                    if let Some(s) = score_fragment(line, &q_low, &q_tokens, compiled.as_ref()) {
                        scored.push((s, idx + 1, line));
                    }
                }
                scored.sort_by(|a, b| {
                    b.0.partial_cmp(&a.0)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| a.1.cmp(&b.1))
                });
                let total_hits = scored.len();
                let take_n = total_hits.min(capped_limit);
                let mut hits_json = String::from("[");
                for (i, (_, line_no, line)) in scored.into_iter().take(take_n).enumerate() {
                    if i > 0 {
                        hits_json.push(',');
                    }
                    hits_json.push_str(&format!(
                        "{{\"line\":{line_no},\"text\":\"{}\"}}",
                        escape_json_string(line)
                    ));
                }
                hits_json.push(']');
                Ok(format!(
                    "{{\"id\":\"{}\",\"mode\":\"search\",\"matches\":{},\"lines\":{}}}",
                    escape_json_string(&entry.id),
                    total_hits,
                    hits_json
                ))
            }
            other => Err(format!(
                "unknown artifact_query mode '{other}'; expected list|stats|slice|path|search"
            )),
        }
    }

    pub fn stats_json(&self) -> String {
        format!(
            "{{\"count\":{},\"totalBytes\":{},\"maxTotalBytes\":{},\"maxInlineBytes\":{},\"evictions\":{}}}",
            self.map.len(),
            self.total_bytes,
            self.max_total_bytes,
            self.max_inline_bytes,
            self.evictions
        )
    }
}

fn score_fragment(
    text: &str,
    q_low: &str,
    q_tokens: &[String],
    compiled: Option<&ByteRegex>,
) -> Option<f64> {
    if let Some(re) = compiled {
        if re.search(text.as_bytes(), 0).is_some() {
            return Some(10.0);
        }
        return None;
    }
    let hay = text.as_bytes();
    let needle = q_low.as_bytes();
    if needle.is_empty()
        || hay.len() >= needle.len()
            && hay
                .windows(needle.len())
                .any(|w| w.eq_ignore_ascii_case(needle))
    {
        return Some(5.0 + (q_low.len() as f64) * 0.01);
    }
    if q_tokens.is_empty() {
        return None;
    }
    let mut matched = alloc_token_flags(q_tokens.len());
    let mut cur = String::new();
    let mut prev_lower = false;
    let mut mark = |tok: &str| {
        for (i, qt) in q_tokens.iter().enumerate() {
            if !matched[i] && tok.eq_ignore_ascii_case(qt) {
                matched[i] = true;
            }
        }
    };
    for c in text.chars() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                mark(&cur);
                cur.clear();
            }
            prev_lower = false;
            continue;
        }
        if prev_lower && c.is_uppercase() && !cur.is_empty() {
            mark(&cur);
            cur.clear();
        }
        cur.push(c);
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
    }
    if !cur.is_empty() {
        mark(&cur);
    }
    let hits = matched.iter().filter(|&&b| b).count();
    if hits > 0 { Some(hits as f64) } else { None }
}

fn alloc_token_flags(n: usize) -> Vec<bool> {
    vec![false; n]
}

fn extract_top_keys(payload: &str) -> Vec<String> {
    let Ok(arena) = tanukijson::parse(payload) else {
        return Vec::new();
    };
    arena
        .root()
        .keys(&arena)
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn json_string_array(items: &[String]) -> String {
    let mut out = String::from("[");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('"');
        out.push_str(&escape_json_string(item));
        out.push('"');
    }
    out.push(']');
    out
}

/// Resolve a JSON dot/bracket/slice path (e.g. `files[0].lines`, `hits[0..3]`,
/// `security.memoryLimit`) to serialized JSON.
fn resolve_json_path(arena: &Arena, root: Value, path: &str) -> Result<String, String> {
    let mut cur = root;
    for seg in split_path_segments(path)? {
        match seg {
            PathSeg::Key(k) => {
                cur = cur
                    .get(arena, k)
                    .ok_or_else(|| format!("key '{k}' not found in path '{path}'"))?;
            }
            PathSeg::Index(idx) => {
                let arr = cur
                    .as_array(arena)
                    .ok_or_else(|| format!("expected array before [{idx}]"))?;
                let real = if idx < 0 {
                    let abs = (-idx) as usize;
                    arr.len()
                        .checked_sub(abs)
                        .ok_or_else(|| format!("index [{idx}] out of bounds"))?
                } else {
                    idx as usize
                };
                cur = *arr
                    .get(real)
                    .ok_or_else(|| format!("index [{idx}] out of bounds"))?;
            }
            PathSeg::Slice(start, end) => {
                // Terminal or array slice projection.
                let arr = cur
                    .as_array(arena)
                    .ok_or_else(|| String::from("expected array for slice"))?;
                let s = start.min(arr.len());
                let e = end.unwrap_or(arr.len()).min(arr.len());
                let slice = if s <= e { &arr[s..e] } else { &[] };
                let mut out = String::from("[");
                for (i, v) in slice.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&tanukijson::to_string(*v, arena));
                }
                out.push(']');
                return Ok(out);
            }
        }
    }
    Ok(tanukijson::to_string(cur, arena))
}

fn resolve_json_value(arena: &Arena, root: Value, path: &str) -> Result<Value, String> {
    let mut cur = root;
    for seg in split_path_segments(path)? {
        match seg {
            PathSeg::Key(k) => {
                cur = cur
                    .get(arena, k)
                    .ok_or_else(|| format!("key '{k}' not found"))?;
            }
            PathSeg::Index(idx) => {
                let arr = cur
                    .as_array(arena)
                    .ok_or_else(|| String::from("not an array"))?;
                let real = if idx < 0 {
                    arr.len()
                        .checked_sub((-idx) as usize)
                        .ok_or_else(|| String::from("index out of bounds"))?
                } else {
                    idx as usize
                };
                cur = *arr
                    .get(real)
                    .ok_or_else(|| String::from("index out of bounds"))?;
            }
            PathSeg::Slice(_, _) => return Err(String::from("nested slice unsupported here")),
        }
    }
    Ok(cur)
}

enum PathSeg<'a> {
    Key(&'a str),
    Index(isize),
    Slice(usize, Option<usize>),
}

fn split_path_segments(path: &str) -> Result<Vec<PathSeg<'_>>, String> {
    let mut out = Vec::new();
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(String::from("empty JSON path"));
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'.' {
            i += 1;
            continue;
        }
        if bytes[i] == b'[' {
            let Some(close) = bytes[i + 1..].iter().position(|&b| b == b']') else {
                return Err(format!("unclosed '[' in path '{path}'"));
            };
            let inside = &trimmed[i + 1..i + 1 + close];
            if let Some((a, b)) = inside.split_once("..") {
                let start = if a.trim().is_empty() {
                    0
                } else {
                    a.trim()
                        .parse::<usize>()
                        .map_err(|_| format!("invalid slice start '{a}'"))?
                };
                let end = if b.trim().is_empty() {
                    None
                } else {
                    Some(
                        b.trim()
                            .parse::<usize>()
                            .map_err(|_| format!("invalid slice end '{b}'"))?,
                    )
                };
                out.push(PathSeg::Slice(start, end));
            } else {
                let idx = inside
                    .trim()
                    .parse::<isize>()
                    .map_err(|_| format!("invalid array index '{inside}'"))?;
                out.push(PathSeg::Index(idx));
            }
            i += 1 + close + 1;
        } else {
            let start = i;
            while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
                i += 1;
            }
            let key = &trimmed[start..i];
            if !key.is_empty() {
                out.push(PathSeg::Key(key));
            }
        }
    }
    Ok(out)
}

/// Tokenize identifiers (`snake_case`, `camelCase`, `PascalCase`, punctuation).
pub fn tokenize_identifier(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in text.chars() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                tokens.push(cur.to_ascii_lowercase());
                cur.clear();
            }
            prev_lower = false;
            continue;
        }
        if prev_lower && c.is_uppercase() && !cur.is_empty() {
            tokens.push(cur.to_ascii_lowercase());
            cur.clear();
        }
        cur.push(c);
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
    }
    if !cur.is_empty() {
        tokens.push(cur.to_ascii_lowercase());
    }
    tokens
}

#[derive(Debug, Clone)]
pub struct IndexedTool {
    pub name: String,
    pub exposure: &'static str, // "direct" | "deferred"
    pub description: String,
    pub required: Vec<String>,
    pub params: Vec<String>,
    pub tags: String,
    pub schema_json: String,
}

struct ToolDoc {
    meta: IndexedTool,
    name_low: String,
    tf: BTreeMap<String, f64>,
    doc_len: f64,
}

/// In-memory field-weighted BM25 Tool RAG index (sub-millisecond lookup).
pub struct ToolIndex {
    docs: Vec<ToolDoc>,
    idf: HashMap<String, f64>,
    avg_doc_len: f64,
}

impl ToolIndex {
    pub fn build(tools: Vec<IndexedTool>) -> Self {
        let n = tools.len().max(1) as f64;
        let mut docs = Vec::with_capacity(tools.len());
        let mut df: HashMap<String, usize> = HashMap::new();
        let mut total_len = 0.0f64;

        for tool in tools {
            let mut tf: BTreeMap<String, f64> = BTreeMap::new();
            for t in tokenize_identifier(&tool.name) {
                *tf.entry(t).or_insert(0.0) += 3.0;
            }
            for t in tokenize_identifier(&tool.tags) {
                *tf.entry(t).or_insert(0.0) += 2.0;
            }
            for t in tokenize_identifier(&tool.description) {
                *tf.entry(t).or_insert(0.0) += 1.5;
            }
            for p in &tool.params {
                for t in tokenize_identifier(p) {
                    *tf.entry(t).or_insert(0.0) += 1.0;
                }
            }
            let doc_len: f64 = tf.values().sum::<f64>().max(1.0);
            total_len += doc_len;
            for term in tf.keys() {
                *df.entry(term.clone()).or_insert(0) += 1;
            }
            let name_low = tool.name.to_ascii_lowercase();
            docs.push(ToolDoc {
                meta: tool,
                name_low,
                tf,
                doc_len,
            });
        }

        let mut idf = HashMap::new();
        for (term, count) in df {
            let df_f = count as f64;
            let val = ((n - df_f + 0.5) / (df_f + 0.5) + 1.0).ln();
            idf.insert(term, val);
        }
        let avg_doc_len = (total_len / (docs.len().max(1) as f64)).max(1.0);
        Self {
            docs,
            idf,
            avg_doc_len,
        }
    }

    pub fn search(&self, query: &str, top_k: usize, include_schema: bool) -> String {
        let q_low = query.trim().to_ascii_lowercase();
        let k = top_k.clamp(1, 20);
        let prefix_star = q_low.strip_suffix('*');
        let q_tokens = tokenize_identifier(query);

        let k1 = 1.2f64;
        let b = 0.75f64;

        let mut scored: Vec<(f64, &ToolDoc)> = self
            .docs
            .iter()
            .filter_map(|doc| {
                let mut score = 0.0f64;
                if q_low.is_empty() {
                    score = if doc.meta.exposure == "deferred" {
                        1.0
                    } else {
                        0.5
                    };
                } else {
                    if let Some(pref) = prefix_star
                        && doc.name_low.starts_with(pref)
                    {
                        score += 20.0;
                    }
                    if doc.name_low == q_low {
                        score += 25.0;
                    } else if doc.name_low.contains(&q_low) {
                        score += 10.0;
                    }
                    for qt in &q_tokens {
                        if let Some(&f) = doc.tf.get(qt) {
                            let idf = self.idf.get(qt).copied().unwrap_or(0.5);
                            let denom = f + k1 * (1.0 - b + b * (doc.doc_len / self.avg_doc_len));
                            score += idf * (f * (k1 + 1.0)) / denom;
                        } else {
                            for (term, &f) in &doc.tf {
                                if term.starts_with(qt) && qt.len() >= 2 {
                                    score += 0.35 * f.min(3.0);
                                }
                            }
                        }
                    }
                }
                (score > 0.0).then_some((score, doc))
            })
            .collect();

        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.meta.name.cmp(&b.1.meta.name))
        });

        let mut out = format!(
            "{{\"totalIndexed\":{},\"query\":\"{}\",\"matches\":[",
            self.docs.len(),
            escape_json_string(query)
        );
        for (i, (score, doc)) in scored.into_iter().take(k).enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"name\":\"{}\",\"exposure\":\"{}\",\"score\":{:.3},\"description\":\"{}\",\"required\":{},\"params\":{}",
                escape_json_string(&doc.meta.name),
                doc.meta.exposure,
                score,
                escape_json_string(&doc.meta.description),
                json_string_array(&doc.meta.required),
                json_string_array(&doc.meta.params),
            ));
            if include_schema {
                out.push_str(",\"inputSchema\":");
                out.push_str(&doc.meta.schema_json);
            }
            out.push('}');
        }
        out.push_str("]}");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_store_spills_evicts_and_queries() {
        let mut store = ArtifactStore::new(64, 1024 * 1024);
        let payload = r#"{"tool":"rgx_grep","matches":3,"files":[{"path":"a.rs","line":10,"text":"alpha"},{"path":"b.rs","line":22,"text":"needle_here"},{"path":"c.rs","line":31,"text":"omega"}]}"#;
        let empty_list = store
            .query("", "list", None, 0, 20, None, false, false)
            .unwrap();
        assert!(empty_list.contains("\"count\":0"));

        let env = store
            .maybe_spill("rgx_grep", payload, false)
            .expect("should spill");
        assert!(env.contains("\"spilled\":true"));
        assert!(env.contains("art-0001"));

        let listed = store
            .query("", "list", None, 0, 20, None, false, false)
            .unwrap();
        assert!(
            listed.contains("\"count\":1") && listed.contains("art-0001"),
            "listed={listed}"
        );

        let stats = store
            .query("art-0001", "stats", None, 0, 20, None, false, false)
            .unwrap();
        assert!(stats.contains("\"files\":3"), "stats={stats}");

        let path_val = store
            .query(
                "art-0001",
                "path",
                Some("files[1].path"),
                0,
                20,
                None,
                false,
                false,
            )
            .unwrap();
        assert!(path_val.contains("b.rs"), "path={path_val}");

        let slice_val = store
            .query("art-0001", "slice", Some("files"), 1, 2, None, false, false)
            .unwrap();
        assert!(slice_val.contains("b.rs") && slice_val.contains("c.rs"));

        let search_val = store
            .query(
                "art-0001",
                "search",
                Some("files"),
                0,
                10,
                Some("needle_[a-z]+"),
                true,
                false,
            )
            .unwrap();
        assert!(search_val.contains("needle_here"), "search={search_val}");

        let ci_search = store
            .query(
                "art-0001",
                "search",
                Some("files"),
                0,
                10,
                Some("NEEDLE_[A-Z]+"),
                true,
                true,
            )
            .unwrap();
        assert!(ci_search.contains("needle_here"), "ci_search={ci_search}");
    }

    #[test]
    fn tool_index_discovers_deferred_tools_by_bm25_and_wildcard() {
        let index = ToolIndex::build(vec![
            IndexedTool {
                name: String::from("rgx_grep"),
                exposure: "direct",
                description: String::from(
                    "Search regex and literal content inside files and archives",
                ),
                required: vec![String::from("pattern")],
                params: vec![String::from("pattern"), String::from("path")],
                tags: String::from("regex search content"),
                schema_json: String::from("{}"),
            },
            IndexedTool {
                name: String::from("rgx_extract"),
                exposure: "deferred",
                description: String::from(
                    "Extract readable text and archive members from PDF, DOCX, ZIP, 7z, SQLite",
                ),
                required: vec![String::from("path")],
                params: vec![String::from("path"), String::from("member")],
                tags: String::from("pdf zip office sqlite adapter decode"),
                schema_json: String::from("{}"),
            },
        ]);
        let res = index.search("extract pdf archive", 5, false);
        assert!(res.contains("rgx_extract"), "res={res}");
        let wild = index.search("rgx_*", 5, false);
        assert!(wild.contains("rgx_grep") && wild.contains("rgx_extract"));
    }
}
