// SPDX-License-Identifier: AGPL-3.0-only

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
use std::fmt::Write as _;

use rgx_core::regex::ByteRegex;
use rgx_core::tanukijson::{
    self, LazyOndemand, LazyValue, ParserScratch, Tape, TapeValue, write_escaped,
};

#[inline]
fn push_json_str(out: &mut String, s: &str) {
    let _ = write_escaped(out, s);
}

#[inline]
fn push_quoted_json(out: &mut String, s: &str) {
    out.push('"');
    let _ = write_escaped(out, s);
    out.push('"');
}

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
    json_scratch: ParserScratch,
    json_tape: Tape<'static>,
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
            json_scratch: ParserScratch::new(),
            json_tape: Tape::new(),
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
        let (top_keys, primary_array) = self.extract_top_meta(payload);
        let mut out = String::with_capacity(320 + preview.len());
        out.push_str("{\"spilled\":true,\"artifactId\":");
        push_quoted_json(&mut out, &id);
        out.push_str(",\"tool\":");
        push_quoted_json(&mut out, tool);
        let _ = write!(
            out,
            ",\"totalBytes\":{},\"lineCount\":{},\"topKeys\":",
            payload.len(),
            line_count
        );
        push_json_string_array(&mut out, &top_keys);
        out.push_str(",\"summary\":");
        push_quoted_json(&mut out, &preview);
        out.push_str(",\"hint\":\"Use artifact_query with id=\\\"");
        push_json_str(&mut out, &id);
        if let Some(ref arr) = primary_array {
            out.push_str("\\\" and mode=\\\"stats\\\"|\\\"slice\\\" (path=\\\"");
            push_json_str(&mut out, arr);
            out.push_str("\\\")|\\\"path\\\" (path=\\\"");
            push_json_str(&mut out, arr);
            out.push_str("[*].path\\\")|\\\"search\\\".\"}");
        } else {
            out.push_str(
                "\\\" and mode=\\\"stats\\\"|\\\"slice\\\"|\\\"path\\\"|\\\"search\\\".\"}",
            );
        }
        Some(out)
    }

    fn extract_top_meta(&mut self, payload: &str) -> (Vec<String>, Option<String>) {
        let mut tape = std::mem::take(&mut self.json_tape).reset();
        let meta =
            if tanukijson::parse_tape_into(payload, &mut self.json_scratch, &mut tape).is_ok() {
                let mut keys = Vec::new();
                let mut first_arr: Option<String> = None;
                let mut preferred_arr: Option<String> = None;
                for (k, v) in tape.root().object_iter() {
                    keys.push(k.to_string());
                    if v.is_array() {
                        if first_arr.is_none() {
                            first_arr = Some(k.to_string());
                        }
                        if preferred_arr.is_none() && is_primary_array_name(k) {
                            preferred_arr = Some(k.to_string());
                        }
                    }
                }
                (keys, preferred_arr.or(first_arr))
            } else {
                (Vec::new(), None)
            };
        self.json_tape = tape.reset();
        meta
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
        let mut out = String::with_capacity(128 + self.map.len() * 64);
        let _ = write!(
            out,
            "{{\"mode\":\"list\",\"count\":{},\"totalBytes\":{},\"maxTotalBytes\":{},\"evictions\":{},\"artifacts\":[",
            self.map.len(),
            self.total_bytes,
            self.max_total_bytes,
            self.evictions
        );
        let mut first = true;
        for id in &self.lru {
            let Some(entry) = self.map.get(id) else {
                continue;
            };
            if !first {
                out.push(',');
            }
            first = false;
            let lines = entry.payload.lines().count();
            out.push_str("{\"id\":");
            push_quoted_json(&mut out, &entry.id);
            out.push_str(",\"tool\":");
            push_quoted_json(&mut out, &entry.tool);
            let _ = write!(out, ",\"bytes\":{},\"lines\":{lines}}}", entry.bytes);
        }
        out.push_str("]}");
        out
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
        if !self.map.contains_key(id) {
            return Err(format!("unknown or evicted artifact: {id}"));
        }
        self.touch_lru(id);
        let capped_limit = limit.clamp(1, 200);
        let Self {
            map,
            json_scratch,
            json_tape,
            ..
        } = self;
        let entry = map
            .get(id)
            .ok_or_else(|| format!("unknown or evicted artifact: {id}"))?;

        match mode {
            "stats" => {
                let line_count = entry.payload.lines().count();
                let mut top_keys_json = String::from("[");
                let mut array_lens = String::from("{");
                if let Ok(mut od) = LazyOndemand::from_scratch(&entry.payload, json_scratch)
                    && let Ok(mut root) = od.root()
                    && root.is_object().unwrap_or(false)
                {
                    let mut first_key = true;
                    let mut first_arr = true;
                    let _ = root.object_entries(|k, mut v| {
                        if !first_key {
                            top_keys_json.push(',');
                        }
                        first_key = false;
                        push_quoted_json(&mut top_keys_json, k.as_ref());
                        if v.is_array().unwrap_or(false) {
                            let mut arr_len = 0usize;
                            v.array_items(|_, elem| {
                                arr_len += 1;
                                elem.skip()?;
                                Ok(true)
                            })?;
                            if !first_arr {
                                array_lens.push(',');
                            }
                            first_arr = false;
                            push_quoted_json(&mut array_lens, k.as_ref());
                            let _ = write!(array_lens, ":{arr_len}");
                        } else {
                            v.skip()?;
                        }
                        Ok(true)
                    });
                }
                top_keys_json.push(']');
                array_lens.push('}');

                let mut out = String::with_capacity(128 + top_keys_json.len() + array_lens.len());
                out.push_str("{\"id\":");
                push_quoted_json(&mut out, &entry.id);
                out.push_str(",\"tool\":");
                push_quoted_json(&mut out, &entry.tool);
                let _ = write!(
                    out,
                    ",\"totalBytes\":{},\"lineCount\":{line_count},\"topKeys\":{top_keys_json},\"arrayLengths\":{array_lens}}}",
                    entry.bytes
                );
                Ok(out)
            }
            "path" => {
                let p =
                    path.ok_or_else(|| String::from("artifact_query mode='path' requires 'path'"))?;
                let segs = split_path_segments(p)?;
                let use_ondemand = !segs.iter().any(|s| {
                    matches!(s, PathSeg::Index(i) if *i < 0)
                        || matches!(s, PathSeg::Slice(..))
                        || matches!(s, PathSeg::Wildcard)
                });
                let resolved = if use_ondemand {
                    match LazyOndemand::from_scratch(&entry.payload, json_scratch) {
                        Ok(mut od) => match od.root() {
                            Ok(root) => resolve_lazy_step(root, &segs, p)?,
                            Err(e) => return Err(format!("artifact is not JSON: {e}")),
                        },
                        Err(e) => return Err(format!("artifact is not JSON: {e}")),
                    }
                } else {
                    let mut tape = std::mem::take(json_tape).reset();
                    let res = match tanukijson::parse_tape_into(
                        &entry.payload,
                        json_scratch,
                        &mut tape,
                    ) {
                        Ok(()) => resolve_json_path(tape.root(), p),
                        Err(e) => Err(format!("artifact is not JSON: {e}")),
                    };
                    *json_tape = tape.reset();
                    res?
                };
                let mut out = String::with_capacity(64 + entry.id.len() + p.len() + resolved.len());
                out.push_str("{\"id\":");
                push_quoted_json(&mut out, &entry.id);
                out.push_str(",\"path\":");
                push_quoted_json(&mut out, p);
                let _ = write!(out, ",\"value\":{resolved}}}");
                Ok(out)
            }
            "slice" => {
                if let Some(p) = path
                    && !p.trim().is_empty()
                {
                    let segs = split_path_segments(p)?;
                    let has_wildcard = segs.iter().any(|s| matches!(s, PathSeg::Wildcard));
                    let mut tape = std::mem::take(json_tape).reset();
                    let res: Result<String, String> = (|| {
                        tanukijson::parse_tape_into(&entry.payload, json_scratch, &mut tape)
                            .map_err(|e| format!("artifact is not JSON: {e}"))?;
                        if has_wildcard {
                            let projected = resolve_json_projection(tape.root(), &segs, p)?;
                            let total = projected.len();
                            let start = offset.min(total);
                            let end = (start + capped_limit).min(total);
                            let mut items = String::from("[");
                            for (i, item) in projected[start..end].iter().enumerate() {
                                if i > 0 {
                                    items.push(',');
                                }
                                items.push_str(item);
                            }
                            items.push(']');
                            let mut out =
                                String::with_capacity(96 + entry.id.len() + p.len() + items.len());
                            out.push_str("{\"id\":");
                            push_quoted_json(&mut out, &entry.id);
                            out.push_str(",\"mode\":\"slice\",\"path\":");
                            push_quoted_json(&mut out, p);
                            let _ = write!(
                                out,
                                ",\"offset\":{start},\"returned\":{},\"total\":{total},\"items\":{items}}}",
                                end - start
                            );
                            return Ok(out);
                        }
                        let val = resolve_json_value(tape.root(), p)?;
                        if !val.is_array() {
                            return Err(format!(
                                "path '{p}' is not a JSON array; omit 'path' or target an array field"
                            ));
                        }
                        let total = val.len();
                        let start = offset.min(total);
                        let end = (start + capped_limit).min(total);
                        let mut item_bytes: Vec<u8> = Vec::new();
                        let mut items = String::from("[");
                        for (idx, item) in
                            val.array_iter().enumerate().skip(start).take(end - start)
                        {
                            if idx > start {
                                items.push(',');
                            }
                            item_bytes.clear();
                            item.to_json_into(&mut item_bytes);
                            items.push_str(&String::from_utf8_lossy(&item_bytes));
                        }
                        items.push(']');
                        let mut out =
                            String::with_capacity(96 + entry.id.len() + p.len() + items.len());
                        out.push_str("{\"id\":");
                        push_quoted_json(&mut out, &entry.id);
                        out.push_str(",\"mode\":\"slice\",\"path\":");
                        push_quoted_json(&mut out, p);
                        let _ = write!(
                            out,
                            ",\"offset\":{start},\"returned\":{},\"total\":{total},\"items\":{items}}}",
                            end - start
                        );
                        Ok(out)
                    })();
                    *json_tape = tape.reset();
                    return res;
                }

                // When no path is supplied on a single-line JSON payload, auto-slice its
                // primary array field instead of dumping the entire minified JSON line at once.
                let line_count = entry.payload.lines().count();
                if line_count <= 1 && entry.bytes > 256 {
                    let mut tape = std::mem::take(json_tape).reset();
                    let auto_res = if tanukijson::parse_tape_into(
                        &entry.payload,
                        json_scratch,
                        &mut tape,
                    )
                    .is_ok()
                        && let Some((arr_key, arr_val)) = find_primary_array(tape.root())
                    {
                        let total = arr_val.len();
                        let start = offset.min(total);
                        let end = (start + capped_limit).min(total);
                        let mut item_bytes: Vec<u8> = Vec::new();
                        let mut items = String::from("[");
                        for (idx, item) in arr_val
                            .array_iter()
                            .enumerate()
                            .skip(start)
                            .take(end - start)
                        {
                            if idx > start {
                                items.push(',');
                            }
                            item_bytes.clear();
                            item.to_json_into(&mut item_bytes);
                            items.push_str(&String::from_utf8_lossy(&item_bytes));
                        }
                        items.push(']');
                        let mut out = String::with_capacity(
                            112 + entry.id.len() + arr_key.len() + items.len(),
                        );
                        out.push_str("{\"id\":");
                        push_quoted_json(&mut out, &entry.id);
                        out.push_str(",\"mode\":\"slice\",\"autoPath\":");
                        push_quoted_json(&mut out, arr_key);
                        let _ = write!(
                            out,
                            ",\"offset\":{start},\"returned\":{},\"total\":{total},\"items\":{items}}}",
                            end - start
                        );
                        Some(out)
                    } else {
                        None
                    };
                    *json_tape = tape.reset();
                    if let Some(out) = auto_res {
                        return Ok(out);
                    }

                    if entry.bytes > 4096 {
                        // Non-JSON single-line payload: slice into bounded 2048-char chunks.
                        const CHUNK_CHARS: usize = 2048;
                        let char_offsets: Vec<usize> =
                            entry.payload.char_indices().map(|(i, _)| i).collect();
                        let total_chunks = char_offsets.len().div_ceil(CHUNK_CHARS).max(1);
                        let end = offset.saturating_add(capped_limit).min(total_chunks);
                        let start = offset.min(total_chunks);
                        let mut items = String::from("[");
                        for ci in start..end {
                            if ci > start {
                                items.push(',');
                            }
                            let b0 = char_offsets[ci * CHUNK_CHARS];
                            let next_c = (ci + 1) * CHUNK_CHARS;
                            let b1 = if next_c < char_offsets.len() {
                                char_offsets[next_c]
                            } else {
                                entry.payload.len()
                            };
                            let _ = write!(items, "{{\"line\":1,\"chunk\":{ci},\"text\":");
                            push_quoted_json(&mut items, &entry.payload[b0..b1]);
                            items.push('}');
                        }
                        items.push(']');
                        let mut out = String::with_capacity(96 + entry.id.len() + items.len());
                        out.push_str("{\"id\":");
                        push_quoted_json(&mut out, &entry.id);
                        let _ = write!(
                            out,
                            ",\"mode\":\"slice\",\"chunked\":true,\"offset\":{start},\"returned\":{},\"total\":{total_chunks},\"lines\":{items}}}",
                            end - start
                        );
                        return Ok(out);
                    }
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
                        let _ = write!(items, "{{\"line\":{},\"text\":", i + 1);
                        push_quoted_json(&mut items, line);
                        items.push('}');
                    }
                }
                items.push(']');
                let start = offset.min(total);
                let mut out = String::with_capacity(96 + entry.id.len() + items.len());
                out.push_str("{\"id\":");
                push_quoted_json(&mut out, &entry.id);
                let _ = write!(
                    out,
                    ",\"mode\":\"slice\",\"offset\":{start},\"returned\":{returned},\"total\":{total},\"lines\":{items}}}"
                );
                Ok(out)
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
                {
                    let mut tape = std::mem::take(json_tape).reset();
                    let searched =
                        if tanukijson::parse_tape_into(&entry.payload, json_scratch, &mut tape)
                            .is_ok()
                            && let Ok(val) = resolve_json_value(tape.root(), p)
                            && val.is_array()
                        {
                            let mut item_bytes: Vec<u8> = Vec::new();
                            let mut scored: Vec<(f64, usize, String)> = Vec::new();
                            for (idx, item) in val.array_iter().enumerate() {
                                item_bytes.clear();
                                item.to_json_into(&mut item_bytes);
                                let txt = match String::from_utf8(std::mem::take(&mut item_bytes)) {
                                    Ok(s) => s,
                                    Err(e) => {
                                        let lossy =
                                            String::from_utf8_lossy(e.as_bytes()).into_owned();
                                        item_bytes = e.into_bytes();
                                        lossy
                                    }
                                };
                                if let Some(s) =
                                    score_fragment(&txt, &q_low, &q_tokens, compiled.as_ref())
                                {
                                    scored.push((s, idx, txt));
                                } else {
                                    item_bytes = txt.into_bytes();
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
                                let _ = write!(hits_json, "{{\"index\":{idx},\"item\":{raw}}}");
                            }
                            hits_json.push(']');
                            let mut out = String::with_capacity(
                                96 + entry.id.len() + p.len() + hits_json.len(),
                            );
                            out.push_str("{\"id\":");
                            push_quoted_json(&mut out, &entry.id);
                            out.push_str(",\"mode\":\"search\",\"path\":");
                            push_quoted_json(&mut out, p);
                            let _ =
                                write!(out, ",\"matches\":{total_hits},\"items\":{hits_json}}}");
                            Some(out)
                        } else {
                            None
                        };
                    *json_tape = tape.reset();
                    if let Some(out) = searched {
                        return Ok(out);
                    }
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
                    let _ = write!(hits_json, "{{\"line\":{line_no},\"text\":");
                    push_quoted_json(&mut hits_json, line);
                    hits_json.push('}');
                }
                hits_json.push(']');
                let mut out = String::with_capacity(96 + entry.id.len() + hits_json.len());
                out.push_str("{\"id\":");
                push_quoted_json(&mut out, &entry.id);
                let _ = write!(
                    out,
                    ",\"mode\":\"search\",\"matches\":{total_hits},\"lines\":{hits_json}}}"
                );
                Ok(out)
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

fn push_json_string_array(out: &mut String, items: &[String]) {
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_quoted_json(out, item);
    }
    out.push(']');
}

fn resolve_lazy_step<'a>(
    mut val: LazyValue<'_, 'a>,
    segs: &[PathSeg<'_>],
    full_path: &str,
) -> Result<String, String> {
    let Some((first, rest)) = segs.split_first() else {
        return val
            .to_compact_string()
            .map_err(|e| format!("artifact is not JSON: {e}"));
    };
    match first {
        PathSeg::Key(k) => {
            if !val
                .is_object()
                .map_err(|e| format!("artifact is not JSON: {e}"))?
            {
                return Err(format!("key '{k}' not found in path '{full_path}'"));
            }
            let Some(inner) = val
                .find_field_with(k, |child| Ok(resolve_lazy_step(child, rest, full_path)))
                .map_err(|e| format!("artifact is not JSON: {e}"))?
            else {
                return Err(format!("key '{k}' not found in path '{full_path}'"));
            };
            inner
        }
        PathSeg::Index(idx) => {
            if !val
                .is_array()
                .map_err(|e| format!("artifact is not JSON: {e}"))?
            {
                return Err(format!("expected array before [{idx}]"));
            }
            let target = *idx as usize;
            let mut found: Option<Result<String, String>> = None;
            val.array_items(|i, elem| {
                if i == target {
                    found = Some(resolve_lazy_step(elem, rest, full_path));
                    return Ok(false);
                }
                elem.skip()?;
                Ok(true)
            })
            .map_err(|e| format!("artifact is not JSON: {e}"))?;
            found.unwrap_or_else(|| Err(format!("index [{idx}] out of bounds")))
        }
        PathSeg::Slice(_, _) | PathSeg::Wildcard => Err(String::from(
            "slice or wildcard path requires tape fallback",
        )),
    }
}

fn is_primary_array_name(name: &str) -> bool {
    matches!(
        name,
        "files" | "hits" | "matches" | "items" | "results" | "artifacts"
    )
}

fn find_primary_array<'t, 'a>(root: TapeValue<'t, 'a>) -> Option<(&'t str, TapeValue<'t, 'a>)> {
    let mut first: Option<(&'t str, TapeValue<'t, 'a>)> = None;
    for (k, v) in root.object_iter() {
        if v.is_array() {
            if is_primary_array_name(k) {
                return Some((k, v));
            }
            if first.is_none() {
                first = Some((k, v));
            }
        }
    }
    first
}

fn resolve_json_projection<'t, 'a>(
    root: TapeValue<'t, 'a>,
    segs: &[PathSeg<'_>],
    full_path: &str,
) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    collect_projection(root, segs, full_path, false, &mut out)?;
    Ok(out)
}

fn collect_projection<'t, 'a>(
    cur: TapeValue<'t, 'a>,
    segs: &[PathSeg<'_>],
    full_path: &str,
    in_wildcard: bool,
    out: &mut Vec<String>,
) -> Result<(), String> {
    let Some((first, rest)) = segs.split_first() else {
        out.push(cur.to_json_string());
        return Ok(());
    };
    match first {
        PathSeg::Key(k) => match cur.get(k) {
            Some(child) => collect_projection(child, rest, full_path, in_wildcard, out),
            None if in_wildcard => Ok(()),
            None => Err(format!("key '{k}' not found in path '{full_path}'")),
        },
        PathSeg::Index(idx) => {
            if !cur.is_array() {
                return Err(format!("expected array before [{idx}]"));
            }
            let len = cur.len();
            let real = if *idx < 0 {
                len.checked_sub((-*idx) as usize)
                    .ok_or_else(|| format!("index [{idx}] out of bounds"))?
            } else {
                *idx as usize
            };
            match cur.get_index(real) {
                Some(child) => collect_projection(child, rest, full_path, in_wildcard, out),
                None if in_wildcard => Ok(()),
                None => Err(format!("index [{idx}] out of bounds")),
            }
        }
        PathSeg::Wildcard => {
            if !cur.is_array() {
                return Err(format!("expected array before [*] in path '{full_path}'"));
            }
            for item in cur.array_iter() {
                collect_projection(item, rest, full_path, true, out)?;
            }
            Ok(())
        }
        PathSeg::Slice(_, _) => Err(String::from(
            "slice cannot be combined with wildcard projection",
        )),
    }
}

/// Resolve a JSON dot/bracket/slice path (e.g. `files[0].lines`, `files[*].path`,
/// `hits[0..3]`, `security.memoryLimit`) to serialized JSON.
fn resolve_json_path<'t, 'a>(root: TapeValue<'t, 'a>, path: &str) -> Result<String, String> {
    let segs = split_path_segments(path)?;
    if segs.iter().any(|s| matches!(s, PathSeg::Wildcard)) {
        let items = resolve_json_projection(root, &segs, path)?;
        let mut out = String::from("[");
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(item);
        }
        out.push(']');
        return Ok(out);
    }
    let mut cur = root;
    for seg in segs {
        match seg {
            PathSeg::Key(k) => {
                cur = cur
                    .get(k)
                    .ok_or_else(|| format!("key '{k}' not found in path '{path}'"))?;
            }
            PathSeg::Index(idx) => {
                if !cur.is_array() {
                    return Err(format!("expected array before [{idx}]"));
                }
                let len = cur.len();
                let real = if idx < 0 {
                    len.checked_sub((-idx) as usize)
                        .ok_or_else(|| format!("index [{idx}] out of bounds"))?
                } else {
                    idx as usize
                };
                cur = cur
                    .get_index(real)
                    .ok_or_else(|| format!("index [{idx}] out of bounds"))?;
            }
            PathSeg::Slice(start, end) => {
                if !cur.is_array() {
                    return Err(String::from("expected array for slice"));
                }
                let len = cur.len();
                let s = start.min(len);
                let e = end.unwrap_or(len).min(len);
                let mut item_bytes = Vec::new();
                let mut out = String::from("[");
                if s <= e {
                    for (i, v) in cur.array_iter().enumerate().skip(s).take(e - s) {
                        if i > s {
                            out.push(',');
                        }
                        item_bytes.clear();
                        v.to_json_into(&mut item_bytes);
                        out.push_str(&String::from_utf8_lossy(&item_bytes));
                    }
                }
                out.push(']');
                return Ok(out);
            }
            PathSeg::Wildcard => unreachable!(),
        }
    }
    Ok(cur.to_json_string())
}

fn resolve_json_value<'t, 'a>(
    root: TapeValue<'t, 'a>,
    path: &str,
) -> Result<TapeValue<'t, 'a>, String> {
    let mut cur = root;
    for seg in split_path_segments(path)? {
        match seg {
            PathSeg::Key(k) => {
                cur = cur.get(k).ok_or_else(|| format!("key '{k}' not found"))?;
            }
            PathSeg::Index(idx) => {
                if !cur.is_array() {
                    return Err(String::from("not an array"));
                }
                let len = cur.len();
                let real = if idx < 0 {
                    len.checked_sub((-idx) as usize)
                        .ok_or_else(|| String::from("index out of bounds"))?
                } else {
                    idx as usize
                };
                cur = cur
                    .get_index(real)
                    .ok_or_else(|| String::from("index out of bounds"))?;
            }
            PathSeg::Slice(_, _) | PathSeg::Wildcard => {
                return Err(String::from("nested slice or wildcard unsupported here"));
            }
        }
    }
    Ok(cur)
}

enum PathSeg<'a> {
    Key(&'a str),
    Index(isize),
    Slice(usize, Option<usize>),
    Wildcard,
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
            if inside.trim() == "*" {
                out.push(PathSeg::Wildcard);
            } else if let Some((a, b)) = inside.split_once("..") {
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

        let mut out = String::with_capacity(64 + query.len());
        let _ = write!(out, "{{\"totalIndexed\":{},\"query\":", self.docs.len());
        push_quoted_json(&mut out, query);
        out.push_str(",\"matches\":[");
        for (i, (score, doc)) in scored.into_iter().take(k).enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"name\":");
            push_quoted_json(&mut out, &doc.meta.name);
            let _ = write!(
                out,
                ",\"exposure\":\"{}\",\"score\":{score:.3},\"description\":",
                doc.meta.exposure
            );
            push_quoted_json(&mut out, &doc.meta.description);
            out.push_str(",\"required\":");
            push_json_string_array(&mut out, &doc.meta.required);
            out.push_str(",\"params\":");
            push_json_string_array(&mut out, &doc.meta.params);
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

        // Wildcard `[*]` in both `path` and `slice` modes
        let wild_path = store
            .query(
                "art-0001",
                "path",
                Some("files[*].path"),
                0,
                20,
                None,
                false,
                false,
            )
            .unwrap();
        assert!(
            wild_path.contains(r#"["a.rs","b.rs","c.rs"]"#),
            "wild_path={wild_path}"
        );

        let wild_slice = store
            .query(
                "art-0001",
                "slice",
                Some("files[*].path"),
                1,
                2,
                None,
                false,
                false,
            )
            .unwrap();
        assert!(
            wild_slice.contains(r#""total":3"#)
                && wild_slice.contains(r#""returned":2"#)
                && wild_slice.contains(r#"["b.rs","c.rs"]"#),
            "wild_slice={wild_slice}"
        );

        // Explicit invalid path in `slice` returns Err rather than dumping whole payload
        let bad_slice = store.query(
            "art-0001",
            "slice",
            Some("missing_array"),
            0,
            5,
            None,
            false,
            false,
        );
        assert!(bad_slice.is_err(), "expected Err on missing slice path");

        // Large single-line minified JSON auto-slices primary array when path omitted
        let mut big = String::from(r#"{"tool":"rgx_grep","files":["#);
        for i in 0..120 {
            if i > 0 {
                big.push(',');
            }
            big.push_str(&format!(
                r#"{{"path":"src/mod_{i:03}_extra_padding_for_size.rs","matches":1}}"#
            ));
        }
        big.push_str("]}");
        let _ = store.maybe_spill("rgx_grep", &big, false).unwrap();
        let auto_slice = store
            .query("art-0002", "slice", None, 2, 3, None, false, false)
            .unwrap();
        assert!(
            auto_slice.contains(r#""autoPath":"files""#)
                && auto_slice.contains(r#""returned":3"#)
                && auto_slice.contains("mod_002")
                && !auto_slice.contains("mod_119"),
            "auto_slice={auto_slice}"
        );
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
