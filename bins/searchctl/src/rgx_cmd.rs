// SPDX-License-Identifier: Apache-2.0

//! Embedded `rgx 0.3.0` diagnostic & inspection CLI commands for `searchctl`/`rgy`:
//! `formats`, `inspect`, `outline`, `extract`, `doctor`, and `mcp-config`.

use std::path::Path;
use std::sync::{Arc, Mutex};

use rgx_core::filter;
use rgx_core::semantic::build_outline;
use rgx_core::{Ctx, FactsSink, Field, Found, Outcome, Policy, Reach, Registry};
use rgy_proto::escape_json_string;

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
                .map(|e| format!("\"{}\"", escape_json_string(e)))
                .collect();
            items.push_str(&format!(
                "{{\"name\":\"{}\",\"extensions\":[{}],\"available\":{}}}",
                escape_json_string(info.name),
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
        let adapters_json: Vec<String> = adapters
            .iter()
            .map(|a| format!("\"{}\"", escape_json_string(a)))
            .collect();
        let facts_json: Vec<String> = extracted
            .facts
            .iter()
            .map(|f| {
                format!(
                    "{{\"name\":\"{}\",\"value\":\"{}\"}}",
                    escape_json_string(&f.name),
                    escape_json_string(&f.value)
                )
            })
            .collect();
        let prev_json: Vec<String> = preview_lines
            .iter()
            .map(|l| format!("\"{}\"", escape_json_string(l)))
            .collect();
        rgy_engine::outln!(
            "{{\"path\":\"{}\",\"size\":{},\"adapters\":[{}],\"units\":{},\"fell_through_raw\":{},\"facts\":[{}],\"preview\":[{}]}}",
            escape_json_string(&extracted.path_str),
            extracted.data.len(),
            adapters_json.join(","),
            extracted.units.len(),
            extracted.fell_through_raw,
            facts_json.join(","),
            prev_json.join(","),
        );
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

/// `searchctl extract <file> [--member <substr>]` / `searchctl --extract <file>`
pub fn run_extract(path: &str, member: Option<&str>, opts: &rgy_cli::Opts) -> Result<(), String> {
    let extracted = extract_file_units("--extract", path)?;
    let member_needle = member
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let units: Vec<&Found> = extracted
        .units
        .iter()
        .filter(|u| {
            member_needle
                .as_ref()
                .is_none_or(|m| u.path.to_ascii_lowercase().contains(m))
        })
        .collect();

    if opts.json {
        let mut adapters: Vec<&'static str> = Vec::new();
        for u in &units {
            if !adapters.contains(&u.via) {
                adapters.push(u.via);
            }
        }
        let adapters_json: Vec<String> = adapters
            .iter()
            .map(|a| format!("\"{}\"", escape_json_string(a)))
            .collect();
        let units_json: Vec<String> = units
            .iter()
            .map(|u| {
                let text = String::from_utf8_lossy(&u.bytes);
                format!(
                    "{{\"path\":\"{}\",\"adapter\":\"{}\",\"bytes\":{},\"text\":\"{}\"}}",
                    escape_json_string(&u.path),
                    escape_json_string(u.via),
                    u.bytes.len(),
                    escape_json_string(&text)
                )
            })
            .collect();
        rgy_engine::outln!(
            "{{\"path\":\"{}\",\"size\":{},\"fell_through_raw\":{},\"adapters\":[{}],\"units\":[{}]}}",
            escape_json_string(&extracted.path_str),
            extracted.data.len(),
            extracted.fell_through_raw,
            adapters_json.join(","),
            units_json.join(","),
        );
        return Ok(());
    }

    if units.is_empty() {
        rgy_engine::outln!("(no matching units extracted)");
        return Ok(());
    }
    for (idx, u) in units.iter().enumerate() {
        if units.len() > 1 {
            if idx > 0 {
                rgy_engine::outln!("");
            }
            rgy_engine::outln!("=== {} [{}] ===", u.path, u.via);
        }
        let text = String::from_utf8_lossy(&u.bytes);
        rgy_engine::outln!("{}", text.trim_end_matches('\n'));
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

    if opts.json {
        let tools_json: Vec<String> = tools
            .iter()
            .map(|(name, role, found)| match found {
                Some(p) => format!(
                    "{{\"name\":\"{}\",\"role\":\"{}\",\"found\":true,\"path\":\"{}\"}}",
                    escape_json_string(name),
                    escape_json_string(role),
                    escape_json_string(p)
                ),
                None => format!(
                    "{{\"name\":\"{}\",\"role\":\"{}\",\"found\":false,\"path\":null}}",
                    escape_json_string(name),
                    escape_json_string(role)
                ),
            })
            .collect();
        rgy_engine::outln!(
            "{{\"version\":\"{}\",\"os\":\"{}\",\"arch\":\"{}\",\"cpu_tier\":\"{}\",\"binary\":\"{}\",\"adapters_total\":{},\"adapters_ready\":{},\"optional_tools\":[{}]}}",
            escape_json_string(env!("CARGO_PKG_VERSION")),
            escape_json_string(std::env::consts::OS),
            escape_json_string(std::env::consts::ARCH),
            escape_json_string(tier.name()),
            escape_json_string(&bin),
            total_adapters,
            ready_adapters,
            tools_json.join(","),
        );
        return Ok(());
    }

    rgy_engine::outln!("rgy {}", env!("CARGO_PKG_VERSION"));
    rgy_engine::outln!("Binary:   {bin}");
    rgy_engine::outln!(
        "Platform: {}/{} (SIMD tier: {})",
        std::env::consts::OS,
        std::env::consts::ARCH,
        tier.name()
    );
    rgy_engine::outln!("Adapters: {ready_adapters}/{total_adapters} ready in-process");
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
        .map(|a| format!("\"{}\"", escape_json_string(a)))
        .collect();
    let mcp_json = format!(
        "{{\n  \"mcpServers\": {{\n    \"rgy\": {{\n      \"command\": \"{}\",\n      \"args\": [{}]\n    }}\n  }}\n}}",
        escape_json_string(&command),
        args_json.join(", ")
    );
    let vscode_json = format!(
        "{{\n  \"servers\": {{\n    \"rgy\": {{\n      \"type\": \"stdio\",\n      \"command\": \"{}\",\n      \"args\": [{}]\n    }}\n  }}\n}}",
        escape_json_string(&command),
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
                    escape_json_string(client),
                    escape_json_string(&codex_toml)
                );
            } else {
                rgy_engine::outln!("{codex_toml}");
            }
        }
        "all" => {
            if opts.json {
                let roots_json: Vec<String> = roots
                    .iter()
                    .map(|r| format!("\"{}\"", escape_json_string(r)))
                    .collect();
                rgy_engine::outln!(
                    "{{\"command\":\"{}\",\"roots\":[{}],\"args\":[{}],\"mcpServers\":{},\"vscode\":{},\"codex_toml\":\"{}\"}}",
                    escape_json_string(&command),
                    roots_json.join(","),
                    args_json.join(","),
                    mcp_json,
                    vscode_json,
                    escape_json_string(&codex_toml),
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
