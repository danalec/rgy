// SPDX-License-Identifier: AGPL-3.0-only

//! Embedded `rgx 0.7.0` diagnostic & inspection CLI commands for `searchctl`/`rgy`:
//! `formats`, `inspect`, `outline`, `extract`, `doctor`, and `mcp-config`.

use std::path::Path;
use std::sync::{Arc, Mutex};

use rgx_core::facts_index::{
    FactsIndex, Record as FactsRecord, VenturiFactsStats, build_venturi_sidecar_for_index,
    query_venturi_sidecar, query_venturi_sidecar_headers,
};
use rgx_core::filter::{self, Filter};
use rgx_core::json_venturi::{JsonProjection, is_json_or_ndjson_path, is_ndjson_path};
use rgx_core::semantic::build_outline;
use rgx_core::tanukijson::write_escaped;
use rgx_core::{Ctx, FactsSink, Field, Found, Outcome, Policy, Reach, Registry};
use std::fmt::Write as _;

#[inline]
fn push_quoted_json(out: &mut String, s: &str) {
    out.push('"');
    let _ = write_escaped(out, s);
    out.push('"');
}

#[inline]
fn json_escaped(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let _ = write_escaped(&mut out, s);
    out
}

#[derive(Default)]
struct CliFactsCollector {
    facts: Mutex<Vec<Field>>,
}

impl FactsSink for CliFactsCollector {
    fn record(&self, _path: &str, mut facts: Vec<Field>) {
        self.facts
            .lock()
            .expect("facts collector")
            .append(&mut facts);
    }
}

struct ExtractedFile {
    path_str: String,
    data: Vec<u8>,
    units: Vec<Found>,
    facts: Vec<Field>,
    fell_through_raw: bool,
}

pub(crate) fn claimed_by(
    registry: &Registry,
    path: &str,
    data: &[u8],
) -> (&'static str, Vec<Field>) {
    let pol = rgx_core::policy();
    for adapter in registry.candidates_for_path_bytes(path, data) {
        if pol == Policy::Source
            && adapter.reach_for(data) == Reach::Render
            && !adapter.reach_needs_bytes()
        {
            continue;
        }
        match adapter.extract(data, path) {
            Ok(Outcome::Text(_)) | Ok(Outcome::Members(_)) => {
                return (adapter.name(), adapter.facts(data, path));
            }
            Ok(Outcome::Bail(_)) | Err(_) => continue,
        }
    }
    ("raw", Vec::new())
}

fn extract_file_units(flag: &str, target: &str) -> Result<ExtractedFile, String> {
    let p = Path::new(target);
    let meta =
        std::fs::metadata(p).map_err(|e| format!("{flag}: cannot access '{target}': {e}"))?;
    if !meta.is_file() {
        return Err(format!("{flag}: '{target}' is not a regular file"));
    }
    const MAX_CLI_INSPECT_BYTES: u64 = 128 * 1024 * 1024;
    if meta.len() > MAX_CLI_INSPECT_BYTES {
        return Err(format!(
            "{flag}: '{target}' ({} bytes) exceeds 128 MiB limit",
            meta.len()
        ));
    }
    let data = std::fs::read(p).map_err(|e| format!("{flag}: cannot read '{target}': {e}"))?;
    let registry = rgy_adapters::registry();
    let collector = Arc::new(CliFactsCollector::default());
    let ctx = Ctx {
        max_depth: 4,
        max_members: 4096,
        max_file_size: MAX_CLI_INSPECT_BYTES as usize,
        filter: None,
        facts_sink: Some(Arc::clone(&collector) as Arc<dyn FactsSink>),
    };
    let mut units = Vec::new();
    let fell_through_raw = rgx_core::process(&registry, target, &data, 0, &ctx, &mut units);
    let mut facts = std::mem::take(&mut *collector.facts.lock().expect("facts collector"));
    if facts.is_empty() {
        let (fmt, extra) = claimed_by(&registry, target, &data);
        facts = filter::facts_with(target, fmt, &extra);
    }
    Ok(ExtractedFile {
        path_str: target.to_string(),
        data,
        units,
        facts,
        fell_through_raw,
    })
}

/// `searchctl formats [query]` / `searchctl --formats`
pub fn run_formats(query: Option<&str>, opts: &rgy_cli::Opts) -> Result<(), String> {
    let needle = query
        .map(|q| q.trim().to_ascii_lowercase())
        .filter(|q| !q.is_empty());
    let mut rows = Vec::new();
    for adapter in rgy_adapters::adapter_catalog() {
        if let Some(ref q) = needle {
            let hit_name = adapter.name.to_ascii_lowercase().contains(q);
            let hit_ext = adapter
                .extensions
                .iter()
                .any(|e| e.to_ascii_lowercase().contains(q));
            if !hit_name && !hit_ext {
                continue;
            }
        }
        rows.push(adapter);
    }
    rows.sort_by_key(|r| r.name);

    if opts.json {
        let mut items = String::from("[");
        for (i, info) in rows.iter().enumerate() {
            if i > 0 {
                items.push(',');
            }
            let exts_json: Vec<String> = info
                .extensions
                .iter()
                .map(|e| format!("\"{}\"", json_escaped(e)))
                .collect();
            items.push_str(&format!(
                "{{\"name\":\"{}\",\"extensions\":[{}],\"available\":{}}}",
                json_escaped(info.name),
                exts_json.join(","),
                info.available
            ));
        }
        items.push(']');
        rgy_engine::outln!("{{\"count\":{},\"adapters\":{}}}", rows.len(), items);
        return Ok(());
    }

    if rows.is_empty() {
        rgy_engine::outln!("no registered adapters matched query");
        return Ok(());
    }
    rgy_engine::outln!("Registered adapters ({}):", rows.len());
    for info in rows {
        let status = if info.available {
            "ready"
        } else {
            "unavailable (missing external tool)"
        };
        if info.extensions.is_empty() {
            rgy_engine::outln!("  {}: {status}", info.name);
        } else {
            rgy_engine::outln!("  {} [{}]: {status}", info.name, info.extensions.join(","));
        }
    }
    Ok(())
}

/// `searchctl inspect <file> [--outline]` / `searchctl --inspect <file>`
pub fn run_inspect(path: &str, outline: bool, opts: &rgy_cli::Opts) -> Result<(), String> {
    if outline {
        return run_outline(path, opts);
    }
    let extracted = extract_file_units("--inspect", path)?;
    let mut adapters: Vec<&'static str> = Vec::new();
    for u in &extracted.units {
        if !adapters.contains(&u.via) {
            adapters.push(u.via);
        }
    }
    if adapters.is_empty() {
        adapters.push("raw");
    }

    let mut preview_lines: Vec<String> = Vec::new();
    let mut preview_bytes = 0usize;
    'outer: for u in &extracted.units {
        let text = String::from_utf8_lossy(&u.bytes);
        for raw_line in text.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let clipped: String = trimmed.chars().take(240).collect();
            preview_bytes += clipped.len();
            preview_lines.push(clipped);
            if preview_lines.len() >= 12 || preview_bytes >= 800 {
                break 'outer;
            }
        }
    }

    if opts.json {
        let mut out = String::from("{\"path\":");
        push_quoted_json(&mut out, &extracted.path_str);
        let _ = write!(out, ",\"size\":{},\"adapters\":[", extracted.data.len());
        for (i, a) in adapters.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_quoted_json(&mut out, a);
        }
        let _ = write!(
            out,
            "],\"units\":{},\"fell_through_raw\":{},\"facts\":[",
            extracted.units.len(),
            extracted.fell_through_raw
        );
        for (i, f) in extracted.facts.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"name\":");
            push_quoted_json(&mut out, &f.name);
            out.push_str(",\"value\":");
            push_quoted_json(&mut out, &f.value);
            out.push('}');
        }
        out.push_str("],\"preview\":[");
        for (i, l) in preview_lines.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_quoted_json(&mut out, l);
        }
        out.push_str("]}");
        rgy_engine::outln!("{out}");
        return Ok(());
    }

    rgy_engine::outln!(
        "File: {} ({} bytes)\nAdapters: {} (units: {}{})",
        extracted.path_str,
        extracted.data.len(),
        adapters.join(", "),
        extracted.units.len(),
        if extracted.fell_through_raw {
            ", raw fallback"
        } else {
            ""
        }
    );
    if !extracted.facts.is_empty() {
        rgy_engine::outln!("\nFacts (usable with filter):");
        for f in &extracted.facts {
            rgy_engine::outln!("  {}: {}", f.name, f.value);
        }
    }
    rgy_engine::outln!("\nText preview:");
    if preview_lines.is_empty() {
        rgy_engine::outln!("  (no extractable text preview)");
    } else {
        for line in &preview_lines {
            rgy_engine::outln!("  {line}");
        }
    }
    Ok(())
}

/// `searchctl preview <file>` — the head of a file as plain lines.
///
/// This is the pane the picker's `--preview` calls (A3/C6): text as it is, a
/// format an adapter claims through its text, a folder as its first entries,
/// and a file too big to read whole as its first 64 KiB. At most 60 lines.
pub fn run_preview(path: &str, _opts: &rgy_cli::Opts) -> Result<(), String> {
    use std::io::{Read as _, Write as _};
    const LIMIT: usize = 60;
    const MAX_WHOLE: u64 = 16 * 1024 * 1024;

    let p = Path::new(path);
    let meta = std::fs::metadata(p).map_err(|e| format!("preview: cannot access '{path}': {e}"))?;
    let mut out = std::io::stdout();
    if meta.is_dir() {
        let mut names: Vec<String> = std::fs::read_dir(p)
            .map_err(|e| format!("preview: cannot read '{path}': {e}"))?
            .flatten()
            .map(|entry| {
                let mut name = entry.file_name().to_string_lossy().into_owned();
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    name.push('/');
                }
                name
            })
            .collect();
        names.sort();
        names.truncate(LIMIT);
        for name in names {
            let _ = writeln!(out, "{name}");
        }
        let _ = out.flush();
        return Ok(());
    }
    if !meta.is_file() {
        return Err(format!("preview: '{path}' is not a regular file"));
    }
    if meta.len() <= MAX_WHOLE
        && let Ok(extracted) = extract_file_units("preview", path)
    {
        let mut printed = 0usize;
        'outer: for unit in &extracted.units {
            let text = String::from_utf8_lossy(&unit.bytes);
            for raw in text.lines() {
                let line: String = raw.chars().take(240).collect();
                let _ = writeln!(out, "{line}");
                printed += 1;
                if printed >= LIMIT {
                    break 'outer;
                }
            }
        }
        let _ = out.flush();
        return Ok(());
    }
    let file = std::fs::File::open(p).map_err(|e| format!("preview: cannot read '{path}': {e}"))?;
    let mut head = Vec::new();
    file.take(64 * 1024)
        .read_to_end(&mut head)
        .map_err(|e| format!("preview: cannot read '{path}': {e}"))?;
    let text = String::from_utf8_lossy(&head);
    for raw in text.lines().take(LIMIT) {
        let line: String = raw.chars().take(240).collect();
        let _ = writeln!(out, "{line}");
    }
    let _ = out.flush();
    Ok(())
}

/// `searchctl outline <file>` / `searchctl --outline <file>`
pub fn run_outline(path: &str, opts: &rgy_cli::Opts) -> Result<(), String> {
    let extracted = extract_file_units("--outline", path)?;
    let outline = build_outline(
        &extracted.path_str,
        extracted.data.len(),
        &extracted.units,
        &extracted.facts,
    );
    if opts.json {
        rgy_engine::outln!("{}", outline.render_json());
    } else {
        rgy_engine::outln!("{}", outline.render_text().trim_end_matches('\n'));
    }
    Ok(())
}

/// `searchctl extract <file> [--member <substr>] [--json-path <ptr>]`
pub fn run_extract(path: &str, member: Option<&str>, opts: &rgy_cli::Opts) -> Result<(), String> {
    let extracted = extract_file_units("--extract", path)?;
    let member_needle = member
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let json_proj = if opts.json_paths.is_empty() {
        None
    } else {
        Some(JsonProjection::new(&opts.json_paths)?)
    };

    let units: Vec<&Found> = extracted
        .units
        .iter()
        .filter(|u| {
            member_needle
                .as_ref()
                .is_none_or(|m| u.path.to_ascii_lowercase().contains(m))
        })
        .collect();

    let project_unit_text = |unit_path: &str, bytes: &[u8]| -> Result<String, String> {
        if let Some(ref proj) = json_proj
            && is_json_or_ndjson_path(Path::new(unit_path))
        {
            let is_ndjson = is_ndjson_path(Path::new(unit_path));
            let mut buf = String::new();
            proj.project_bytes_each(bytes, is_ndjson, |line_no, line_bytes| {
                let s = String::from_utf8_lossy(line_bytes);
                if is_ndjson {
                    let _ = writeln!(buf, "{line_no}: {}", s.trim_end_matches(['\r', '\n']));
                } else {
                    buf.push_str(&s);
                    if !s.ends_with('\n') {
                        buf.push('\n');
                    }
                }
                true
            })?;
            return Ok(buf);
        }
        Ok(String::from_utf8_lossy(bytes).into_owned())
    };

    if opts.json {
        let mut adapters: Vec<&'static str> = Vec::new();
        for u in &units {
            if !adapters.contains(&u.via) {
                adapters.push(u.via);
            }
        }
        let mut out = String::from("{\"path\":");
        push_quoted_json(&mut out, &extracted.path_str);
        let _ = write!(
            out,
            ",\"size\":{},\"fell_through_raw\":{},\"adapters\":[",
            extracted.data.len(),
            extracted.fell_through_raw
        );
        for (i, a) in adapters.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_quoted_json(&mut out, a);
        }
        out.push_str("],\"units\":[");
        for (i, u) in units.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let text = project_unit_text(&u.path, &u.bytes)?;
            out.push_str("{\"path\":");
            push_quoted_json(&mut out, &u.path);
            out.push_str(",\"adapter\":");
            push_quoted_json(&mut out, u.via);
            let _ = write!(out, ",\"bytes\":{},\"text\":", u.bytes.len());
            push_quoted_json(&mut out, &text);
            out.push('}');
        }
        out.push_str("]}");
        rgy_engine::outln!("{out}");
        return Ok(());
    }

    if units.is_empty() {
        rgy_engine::outln!("(no matching units extracted)");
        return Ok(());
    }
    for (idx, u) in units.iter().enumerate() {
        let text = project_unit_text(&u.path, &u.bytes)?;
        if units.len() > 1 {
            if idx > 0 {
                rgy_engine::outln!("");
            }
            rgy_engine::outln!("=== {} [{}] ===", u.path, u.via);
        }
        rgy_engine::outln!("{}", text.trim_end_matches('\n'));
    }
    Ok(())
}

/// `searchctl facts <path> [--filter <expr>] [--build-index] [--headers-only] [--json]`
pub fn run_facts(path: &str, opts: &rgy_cli::Opts) -> Result<(), String> {
    let target = Path::new(path);
    let meta = std::fs::metadata(target)
        .map_err(|e| format!("--facts: cannot stat '{}': {e}", target.display()))?;
    let parsed_filter = opts
        .filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Filter::parse)
        .transpose()?;

    if meta.is_file() {
        let extracted = extract_file_units("--facts", path)?;
        let filter_ok = parsed_filter
            .as_ref()
            .is_none_or(|f| f.matches(&extracted.facts));
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        if opts.json {
            let mut out = String::from("{\"mode\":\"file\",\"path\":");
            push_quoted_json(&mut out, &extracted.path_str);
            let _ = write!(
                out,
                ",\"size\":{},\"mtime\":{},\"matched\":{filter_ok},\"facts\":{{",
                meta.len(),
                mtime
            );
            if !opts.headers_only {
                for (i, f) in extracted.facts.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    push_quoted_json(&mut out, &f.name);
                    out.push(':');
                    push_quoted_json(&mut out, &f.value);
                }
            }
            out.push_str("}}");
            rgy_engine::outln!("{out}");
            return Ok(());
        }
        if !filter_ok {
            return Ok(());
        }
        rgy_engine::outln!(
            "{} ({} bytes, mtime={})",
            extracted.path_str,
            meta.len(),
            mtime
        );
        if !opts.headers_only {
            for f in &extracted.facts {
                rgy_engine::outln!("  {:<22} {}", f.name, f.value);
            }
        }
        return Ok(());
    }

    if !meta.is_dir() {
        return Err(format!(
            "facts: '{}' is not a file or directory",
            target.display()
        ));
    }

    let index_path = target.join(".rgx-facts.jsonl");
    let mut built = false;
    if opts.build_index || !index_path.is_file() {
        let existing = if index_path.is_file() {
            std::fs::read_to_string(&index_path)
                .ok()
                .and_then(|s| FactsIndex::from_jsonl(&s).ok())
        } else {
            None
        };
        let dir_str = target.to_string_lossy().into_owned();
        let profile = opts
            .exclude_profile
            .as_deref()
            .and_then(rgy_discovery::ignore::ExclusionProfile::parse)
            .unwrap_or(rgy_discovery::ignore::ExclusionProfile::Dev);
        let source = rgy_discovery_dispatch::source_for_with(
            dir_str.as_bytes().to_vec(),
            opts.threads.unwrap_or(2),
            rgy_discovery::ignore::WalkOptions {
                gitignore: opts.gitignore,
                no_symlinks: opts.no_symlinks,
                profile,
                ..rgy_discovery::ignore::WalkOptions::default()
            },
        );
        let listings = source.enumerate()?;
        let idx = rgy_name_core::name_index::Index::build_with_rules(
            listings,
            0,
            crate::now_secs(),
            dir_str.as_bytes(),
            &rgy_name_core::rules::Rules::default(),
        );
        let kinds = idx.kind();
        let mut pbuf = Vec::new();
        let mut records = Vec::new();
        let reg = Arc::new(rgy_adapters::registry());
        let adapters_on = !rgy_adapters::adapters_disabled();
        for (i, &k) in kinds.iter().enumerate() {
            if (k & 3) != rgy_discovery::walk::KIND_FILE {
                continue;
            }
            idx.path(i, &mut pbuf);
            let rel = rgy_engine::console::spell(&pbuf);
            let rel_clean = rel.trim_start_matches(['/', '\\']).replace('\\', "/");
            if rel_clean.is_empty()
                || rel_clean == ".rgx-facts.jsonl"
                || rel_clean.ends_with(".venturi")
            {
                continue;
            }
            let file_path = target.join(&rel_clean);
            let Ok(fmeta) = std::fs::metadata(&file_path) else {
                continue;
            };
            if !fmeta.is_file() {
                continue;
            }
            let mtime = fmeta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
                .unwrap_or(0);
            if let Some(prev) = existing.as_ref().and_then(|ex| ex.get(&rel_clean))
                && prev.is_fresh(fmeta.len(), mtime)
            {
                records.push(prev.clone());
                continue;
            }
            let Ok(data) = std::fs::read(&file_path) else {
                continue;
            };
            let mut dedup_facts: Vec<Field> = Vec::new();
            let mut format_name = "raw";
            if adapters_on {
                let collector = Arc::new(CliFactsCollector::default());
                let ctx = Ctx {
                    facts_sink: Some(Arc::clone(&collector) as Arc<dyn FactsSink>),
                    max_members: 4096,
                    ..Ctx::default()
                };
                let mut sink = Vec::new();
                let fell_through = rgx_core::process(&reg, &rel_clean, &data, 0, &ctx, &mut sink);
                let mut collected = collector
                    .facts
                    .lock()
                    .map(|mut g| std::mem::take(&mut *g))
                    .unwrap_or_default();
                if !fell_through
                    && let Some(ext_format) = collected.iter().find(|f| f.name == "format")
                {
                    format_name = Box::leak(ext_format.value.clone().into_boxed_str());
                } else {
                    let (claimed, _) = claimed_by(&reg, &rel_clean, &data);
                    format_name = claimed;
                }
                let raw_facts = filter::facts_with(&rel_clean, format_name, &collected);
                for f in raw_facts {
                    if !dedup_facts.iter().any(|e| e.name == f.name) {
                        dedup_facts.push(f);
                    }
                }
                collected.clear();
            } else {
                dedup_facts = filter::facts_with(&rel_clean, format_name, &[]);
            }
            records.push(FactsRecord {
                path: rel_clean,
                size: fmeta.len(),
                mtime,
                facts: dedup_facts,
            });
        }
        let fidx = FactsIndex { records };
        let jsonl = fidx
            .to_jsonl()
            .map_err(|e| format!("facts encode JSONL: {e}"))?;
        std::fs::write(&index_path, jsonl.as_bytes())
            .map_err(|e| format!("cannot write '{}': {e}", index_path.display()))?;
        let _ = build_venturi_sidecar_for_index(&index_path, &fidx)?;
        built = true;
    }

    if opts.headers_only {
        let (headers, vstats) = if let Some(res) =
            query_venturi_sidecar_headers(&index_path, parsed_filter.as_ref(), true)?
        {
            res
        } else {
            let text = std::fs::read_to_string(&index_path)
                .map_err(|e| format!("cannot read '{}': {e}", index_path.display()))?;
            let fidx = FactsIndex::from_jsonl(&text)?;
            let total_rows = fidx.records.len();
            let headers: Vec<rgx_core::facts_index::RecordHeader> = match parsed_filter.as_ref() {
                None => fidx
                    .records
                    .into_iter()
                    .map(|r| rgx_core::facts_index::RecordHeader {
                        path: r.path,
                        size: r.size,
                        mtime: r.mtime,
                    })
                    .collect(),
                Some(f) => {
                    let tape = f.compile_bitmask_tape();
                    let mut mask = Vec::new();
                    let hits = fidx.filter_mask_tape(&tape, &mut mask);
                    let mut out = Vec::with_capacity(hits);
                    for (idx, r) in fidx.records.into_iter().enumerate() {
                        if ((mask[idx >> 6] >> (idx & 63)) & 1) != 0 {
                            out.push(rgx_core::facts_index::RecordHeader {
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
                candidate_rows: headers.len(),
                total_stripes: 0,
                pruned_stripes: 0,
                bytes_read: text.len() as u64,
                used_venturi: false,
            };
            (headers, stats)
        };
        let returned = headers.len().min(opts.limit.max(1));
        if opts.json {
            let mut recs = String::from("[");
            for (i, h) in headers.iter().take(returned).enumerate() {
                if i > 0 {
                    recs.push(',');
                }
                recs.push_str("{\"path\":");
                push_quoted_json(&mut recs, &h.path);
                let _ = write!(recs, ",\"size\":{},\"mtime\":{}}}", h.size, h.mtime);
            }
            recs.push(']');
            rgy_engine::outln!(
                "{{\"mode\":\"index\",\"headersOnly\":true,\"built\":{built},\"totalMatched\":{},\"returned\":{},\"usedVenturi\":{},\"records\":{recs}}}",
                headers.len(),
                returned,
                vstats.used_venturi
            );
        } else {
            rgy_engine::outln!(
                "facts: {} matched (headers-only, venturi={})",
                headers.len(),
                vstats.used_venturi
            );
            for h in headers.iter().take(returned) {
                rgy_engine::outln!("  {}\t{} B\tmtime={}", h.path, h.size, h.mtime);
            }
        }
        return Ok(());
    }

    let (records, vstats) =
        if let Some(res) = query_venturi_sidecar(&index_path, parsed_filter.as_ref(), true)? {
            res
        } else {
            let text = std::fs::read_to_string(&index_path)
                .map_err(|e| format!("cannot read '{}': {e}", index_path.display()))?;
            let fidx = FactsIndex::from_jsonl(&text)?;
            let total_rows = fidx.records.len();
            let matched: Vec<FactsRecord> = match parsed_filter.as_ref() {
                None => fidx.records,
                Some(f) => {
                    let tape = f.compile_bitmask_tape();
                    let mut mask = Vec::new();
                    let hits = fidx.filter_mask_tape(&tape, &mut mask);
                    let mut out = Vec::with_capacity(hits);
                    for (idx, r) in fidx.records.into_iter().enumerate() {
                        if ((mask[idx >> 6] >> (idx & 63)) & 1) != 0 {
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
        };
    let returned = records.len().min(opts.limit.max(1));
    if opts.json {
        let mut recs = String::from("[");
        for (i, r) in records.iter().take(returned).enumerate() {
            if i > 0 {
                recs.push(',');
            }
            recs.push_str("{\"path\":");
            push_quoted_json(&mut recs, &r.path);
            let _ = write!(
                recs,
                ",\"size\":{},\"mtime\":{},\"facts\":{{",
                r.size, r.mtime
            );
            for (fi, f) in r.facts.iter().enumerate() {
                if fi > 0 {
                    recs.push(',');
                }
                push_quoted_json(&mut recs, &f.name);
                recs.push(':');
                push_quoted_json(&mut recs, &f.value);
            }
            recs.push_str("}}");
        }
        recs.push(']');
        rgy_engine::outln!(
            "{{\"mode\":\"index\",\"headersOnly\":false,\"built\":{built},\"totalMatched\":{},\"returned\":{},\"usedVenturi\":{},\"records\":{recs}}}",
            records.len(),
            returned,
            vstats.used_venturi
        );
    } else {
        rgy_engine::outln!(
            "facts: {} matched (venturi={}, stripes={}/{})",
            records.len(),
            vstats.used_venturi,
            vstats.pruned_stripes,
            vstats.total_stripes
        );
        for r in records.iter().take(returned) {
            let summary: Vec<String> = r
                .facts
                .iter()
                .take(6)
                .map(|f| format!("{}={}", f.name, f.value))
                .collect();
            rgy_engine::outln!("  {} ({} B): {}", r.path, r.size, summary.join(", "));
        }
    }
    Ok(())
}

fn find_on_path(candidates: &[&str]) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for cand in candidates {
            let full = dir.join(cand);
            if full.is_file() {
                return Some(full.display().to_string());
            }
            #[cfg(windows)]
            {
                let exe = dir.join(format!("{cand}.exe"));
                if exe.is_file() {
                    return Some(exe.display().to_string());
                }
            }
        }
    }
    None
}

/// `searchctl doctor` / `searchctl --doctor`
pub fn run_doctor(opts: &rgy_cli::Opts) -> Result<(), String> {
    let catalog = rgy_adapters::adapter_catalog();
    let total_adapters = catalog.len();
    let ready_adapters = catalog.iter().filter(|a| a.available).count();
    let tier = rgy_discovery::cpu::tier();
    let bin = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| String::from("searchctl"));

    let tools = [
        (
            "tesseract",
            "OCR for scanned images/PDFs",
            find_on_path(&["tesseract"]),
        ),
        (
            "soffice",
            "Legacy Office (.doc/.ppt/.xls) rendering",
            find_on_path(&["soffice", "libreoffice"]),
        ),
        (
            "pdftotext",
            "Fallback PDF text CLI",
            find_on_path(&["pdftotext"]),
        ),
        (
            "fzf",
            "Interactive fuzzy picker",
            find_on_path(&["fzf", "sk"]),
        ),
    ];

    let index_status = crate::commands::status_report(opts).ok();
    let retrieval_daemon = crate::commands::ask_the_daemon();
    let name_daemon = rgy_proto::endpoint::Endpoint::registered().map(|ep| {
        let live = rgy_proto::Client::connect(&ep)
            .ok()
            .and_then(|mut c| c.status_within(std::time::Duration::from_millis(400)).ok());
        (ep.describe(), live)
    });
    let models = crate::commands::read_models(opts);
    let env_adapters = std::env::var("RGY_ADAPTERS").ok();
    let env_adapter_view = std::env::var("RGY_ADAPTER_VIEW").ok();
    let adapters_off = rgy_adapters::adapters_disabled();

    if opts.json {
        let tools_json: Vec<String> = tools
            .iter()
            .map(|(name, role, found)| match found {
                Some(p) => format!(
                    "{{\"name\":\"{}\",\"role\":\"{}\",\"found\":true,\"path\":\"{}\"}}",
                    json_escaped(name),
                    json_escaped(role),
                    json_escaped(p)
                ),
                None => format!(
                    "{{\"name\":\"{}\",\"role\":\"{}\",\"found\":false,\"path\":null}}",
                    json_escaped(name),
                    json_escaped(role)
                ),
            })
            .collect();
        let idx_json = match index_status.as_ref() {
            Some(st) => format!(
                "{{\"generation\":{},\"files\":{},\"chunks\":{},\"embedded_chunks\":{},\"model\":\"{}\",\"model_dim\":{},\"lexical_fresh\":{},\"semantic_stale\":{}}}",
                st.generation,
                st.files_indexed,
                st.chunks,
                st.embedded_chunks,
                json_escaped(&st.model),
                st.model_dim,
                st.lexical_fresh,
                st.semantic_stale,
            ),
            None => String::from("null"),
        };
        let ret_json = match retrieval_daemon.as_ref() {
            Some(d) => format!(
                "{{\"running\":true,\"pid\":{},\"uptime_s\":{},\"docs\":{}}}",
                d.pid
                    .map_or_else(|| String::from("null"), |p| p.to_string()),
                d.uptime_s
                    .map_or_else(|| String::from("null"), |u| u.to_string()),
                d.docs
            ),
            None => String::from("{\"running\":false}"),
        };
        let name_json = match name_daemon.as_ref() {
            Some((ep, Some(st))) => format!(
                "{{\"registered\":true,\"endpoint\":\"{}\",\"running\":true,\"pid\":{},\"docs\":{},\"tv\":{}}}",
                json_escaped(ep),
                st.pid
                    .map_or_else(|| String::from("null"), |p| p.to_string()),
                st.docs,
                st.tv
            ),
            Some((ep, None)) => format!(
                "{{\"registered\":true,\"endpoint\":\"{}\",\"running\":false}}",
                json_escaped(ep),
            ),
            None => String::from("{\"registered\":false,\"running\":false}"),
        };
        let models_json: Vec<String> = models
            .list()
            .iter()
            .map(|m| {
                format!(
                    "{{\"id\":\"{}\",\"dim\":{},\"path\":\"{}\"}}",
                    json_escaped(&m.id),
                    m.dim,
                    json_escaped(&m.path),
                )
            })
            .collect();
        let env_adapters_json = env_adapters
            .as_deref()
            .map(|v| format!("\"{}\"", json_escaped(v)))
            .unwrap_or_else(|| String::from("null"));
        let env_view_json = env_adapter_view
            .as_deref()
            .map(|v| format!("\"{}\"", json_escaped(v)))
            .unwrap_or_else(|| String::from("null"));
        rgy_engine::outln!(
            "{{\"version\":\"{}\",\"os\":\"{}\",\"arch\":\"{}\",\"cpu_tier\":\"{}\",\"binary\":\"{}\",\"adapters_total\":{},\"adapters_ready\":{},\"adapters_disabled\":{},\"env_rgy_adapters\":{},\"env_rgy_adapter_view\":{},\"index\":{},\"retrieval_daemon\":{},\"searchd\":{},\"installed_models\":[{}],\"optional_tools\":[{}]}}",
            json_escaped(env!("CARGO_PKG_VERSION")),
            json_escaped(std::env::consts::OS),
            json_escaped(std::env::consts::ARCH),
            json_escaped(tier.name()),
            json_escaped(&bin),
            total_adapters,
            ready_adapters,
            adapters_off,
            env_adapters_json,
            env_view_json,
            idx_json,
            ret_json,
            name_json,
            models_json.join(","),
            tools_json.join(","),
        );
        return Ok(());
    }

    // The same name `--version` answers: one program, one name, whichever
    // door the user came through.
    rgy_engine::outln!("searchctl {}", env!("CARGO_PKG_VERSION"));
    rgy_engine::outln!("Binary:   {bin}");
    rgy_engine::outln!(
        "Platform: {}/{} (SIMD tier: {})",
        std::env::consts::OS,
        std::env::consts::ARCH,
        tier.name()
    );
    rgy_engine::outln!(
        "Adapters: {ready_adapters}/{total_adapters} ready in-process (disabled={adapters_off}, RGY_ADAPTERS={}, RGY_ADAPTER_VIEW={})",
        env_adapters.as_deref().unwrap_or("<unset>"),
        env_adapter_view.as_deref().unwrap_or("<unset>"),
    );
    if let Some(st) = index_status.as_ref() {
        rgy_engine::outln!(
            "Index:    gen={} files={} chunks={} embedded={} model={} ({}d) fresh={}",
            st.generation,
            st.files_indexed,
            st.chunks,
            st.embedded_chunks,
            st.model,
            st.model_dim,
            st.lexical_fresh
        );
    }
    match retrieval_daemon.as_ref() {
        Some(d) => rgy_engine::outln!(
            "Retrieve: running (pid={}, uptime={}s, docs={})",
            d.pid.unwrap_or(0),
            d.uptime_s.unwrap_or(0),
            d.docs
        ),
        None => rgy_engine::outln!("Retrieve: not running"),
    }
    match name_daemon.as_ref() {
        Some((ep, Some(st))) => rgy_engine::outln!(
            "searchd:  running at {ep} (pid={}, docs={}, tv={})",
            st.pid.unwrap_or(0),
            st.docs,
            st.tv
        ),
        Some((ep, None)) => rgy_engine::outln!("searchd:  registered at {ep} (not answering)"),
        None => rgy_engine::outln!("searchd:  not registered"),
    }
    if models.list().is_empty() {
        rgy_engine::outln!("Models:   none installed (using built-in hash embedder)");
    } else {
        rgy_engine::outln!("Models:   {} installed", models.list().len());
        for m in models.list() {
            rgy_engine::outln!("  - {} ({}d) -> {}", m.id, m.dim, m.path);
        }
    }
    rgy_engine::outln!("\nOptional external tools:");
    for (name, role, found) in tools {
        match found {
            Some(p) => rgy_engine::outln!("  [ok]      {name:<12} ({role}) -> {p}"),
            None => rgy_engine::outln!("  [missing] {name:<12} ({role})"),
        }
    }
    Ok(())
}

fn slash_path(raw: &str) -> String {
    raw.replace('\\', "/")
}

fn mcp_binary_command() -> String {
    let Ok(exe) = std::env::current_exe() else {
        return String::from("rgy");
    };
    let resolved = std::fs::canonicalize(&exe).unwrap_or(exe);
    let s = slash_path(&resolved.display().to_string());
    s.strip_prefix("//?/").unwrap_or(&s).to_string()
}

fn mcp_server_args(opts: &rgy_cli::Opts) -> (Vec<String>, Vec<String>) {
    let mut roots = Vec::new();
    let cwd = std::env::current_dir()
        .map(|p| slash_path(&p.display().to_string()))
        .unwrap_or_else(|_| String::from("."));
    let primary = if opts.root != "." {
        slash_path(&opts.root)
    } else {
        cwd
    };
    roots.push(primary.clone());
    for extra in &opts.mcp_allow_roots {
        roots.push(slash_path(extra));
    }

    let mut cli_args = vec![String::from("--mcp"), String::from("--root"), primary];
    for extra in &opts.mcp_allow_roots {
        cli_args.push(String::from("--mcp-allow-root"));
        cli_args.push(slash_path(extra));
    }
    if let Some(ref prof) = opts.mcp_profile {
        cli_args.push(String::from("--mcp-profile"));
        cli_args.push(prof.clone());
    }
    if let Some(ref tv) = opts.tv_dir {
        cli_args.push(String::from("--tv-dir"));
        cli_args.push(slash_path(tv));
    }
    if opts.mcp_lock_config {
        cli_args.push(String::from("--mcp-lock-config"));
    }
    (roots, cli_args)
}

fn toml_esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// `searchctl mcp-config [client]` / `searchctl --mcp-config [client]`
pub fn run_mcp_config(client: &str, opts: &rgy_cli::Opts) -> Result<(), String> {
    let command = mcp_binary_command();
    let (roots, cli_args) = mcp_server_args(opts);

    let args_json: Vec<String> = cli_args
        .iter()
        .map(|a| format!("\"{}\"", json_escaped(a)))
        .collect();
    let mcp_json = format!(
        "{{\n  \"mcpServers\": {{\n    \"rgy\": {{\n      \"command\": \"{}\",\n      \"args\": [{}]\n    }}\n  }}\n}}",
        json_escaped(&command),
        args_json.join(", ")
    );
    let vscode_json = format!(
        "{{\n  \"servers\": {{\n    \"rgy\": {{\n      \"type\": \"stdio\",\n      \"command\": \"{}\",\n      \"args\": [{}]\n    }}\n  }}\n}}",
        json_escaped(&command),
        args_json.join(", ")
    );
    let args_toml: Vec<String> = cli_args
        .iter()
        .map(|a| format!("\"{}\"", toml_esc(a)))
        .collect();
    let codex_toml = format!(
        "[mcp_servers.rgy]\ncommand = \"{}\"\nargs = [{}]",
        toml_esc(&command),
        args_toml.join(", ")
    );

    match client {
        "claude" | "cursor" | "antigravity" | "json" => {
            rgy_engine::outln!("{mcp_json}");
        }
        "vscode" => {
            rgy_engine::outln!("{vscode_json}");
        }
        "codex" | "toml" => {
            if opts.json {
                rgy_engine::outln!(
                    "{{\"client\":\"{}\",\"format\":\"toml\",\"toml\":\"{}\"}}",
                    json_escaped(client),
                    json_escaped(&codex_toml)
                );
            } else {
                rgy_engine::outln!("{codex_toml}");
            }
        }
        "all" => {
            if opts.json {
                let roots_json: Vec<String> = roots
                    .iter()
                    .map(|r| format!("\"{}\"", json_escaped(r)))
                    .collect();
                rgy_engine::outln!(
                    "{{\"command\":\"{}\",\"roots\":[{}],\"args\":[{}],\"mcpServers\":{},\"vscode\":{},\"codex_toml\":\"{}\"}}",
                    json_escaped(&command),
                    roots_json.join(","),
                    args_json.join(","),
                    mcp_json,
                    vscode_json,
                    json_escaped(&codex_toml),
                );
            } else {
                rgy_engine::outln!("=== Claude Desktop / Cursor / Antigravity ===\n{mcp_json}\n");
                rgy_engine::outln!("=== VS Code (.vscode/mcp.json) ===\n{vscode_json}\n");
                rgy_engine::outln!("=== OpenAI Codex (~/.codex/config.toml) ===\n{codex_toml}");
            }
        }
        other => {
            return Err(format!(
                "unknown mcp-config client '{other}'; expected claude|cursor|vscode|codex|antigravity|json|toml|all"
            ));
        }
    }
    Ok(())
}
