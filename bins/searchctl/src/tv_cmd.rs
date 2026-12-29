// SPDX-License-Identifier: AGPL-3.0-only

//! Prepared TV pack-store subcommand (`rgy tv <build|search|update|inspect>`)
//! and `--tv-dir` content-query route.
//!
//! Wraps the embedded `rgx_core::tv_runtime` pack builder, incremental updater,
//! CRC32 inspector, and parallel pack searcher directly inside `searchctl`/`rgy`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rgx_core::tanukijson::write_escaped;
use rgx_core::tv::query::{EngineMode, SearchConfig, Unmap};
use rgx_core::tv_runtime::{
    BuildConfig, PreExtractor, ReadMode, SearchStats, UnitSigner, append_hot_tail, build_store,
    build_store_with_extractor, compact_store, default_threads, inspect_store, load_manifest,
    seal_hot_tail, search_store, stale_list_in, update_store, update_store_with,
};
use rgx_core::{Ctx, Registry};
use rgy_name_core::name_query::{Alternatives, GrepMode};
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

/// Expand a `~`-prefixed directory argument into a canonicalized `PathBuf` input.
fn expand_path(raw: &str) -> PathBuf {
    PathBuf::from(rgy_engine::paths::expand_home(raw))
}

/// Escape regex metacharacters for literal matching in `ByteRegex`.
pub fn escape_regex_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Build an effective `ByteRegex` pattern for TV search from `pattern`, `GrepMode`, and optional
/// case-insensitivity.
pub fn effective_tv_pattern(pattern: &str, mode: GrepMode, case_insensitive: bool) -> String {
    rgy_name_core::content::effective_tv_pattern(pattern, mode, case_insensitive)
}

/// Parse a size string such as `300`, `64k`, `10m`, or `1g` into bytes.
pub fn parse_size_bytes(raw: &str) -> Result<u64, String> {
    let t = raw.trim();
    let split = t.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(t.len());
    let (num, mult) = t.split_at(split);
    let n: f64 = num
        .trim()
        .parse()
        .map_err(|_| format!("invalid size '{raw}'"))?;
    if n.is_sign_negative() || !n.is_finite() {
        return Err(format!("invalid size '{raw}'"));
    }
    let m = match mult.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        other => return Err(format!("unknown size suffix '{other}'")),
    };
    Ok((n * m) as u64)
}

fn parse_read_mode(raw: &str) -> Result<ReadMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "buffered" | "parallel-buffered" | "no-mmap" => Ok(ReadMode::ParallelBuffered),
        "mmap" => Ok(ReadMode::Mmap),
        "serial" | "serial-buffered" => Ok(ReadMode::Buffered),
        other => Err(format!(
            "unknown read mode '{other}'; expected buffered, mmap, or serial"
        )),
    }
}

/// Build a reusable `rgx` adapter pre-extractor closure for TV pack stores (`--pre-extract`).
pub fn make_adapter_pre_extractor(registry: Arc<Registry>) -> Box<PreExtractor> {
    Box::new(move |rel_path: &str, data: &[u8]| {
        if !registry.may_claim_for_path(rel_path) {
            return None;
        }
        let mut found = Vec::new();
        let fell_through =
            rgx_core::process(&registry, rel_path, data, 0, &Ctx::default(), &mut found);
        if fell_through || found.is_empty() {
            return None;
        }
        Some(found.into_iter().map(|d| (d.path, d.bytes)).collect())
    })
}

/// Build a reusable `rgx` adapter unit signer (`UnitSigner`) for raw TV pack builds so
/// container/document adapters contribute extracted n-grams without storing extracted text.
pub fn make_adapter_unit_signer(registry: Arc<Registry>) -> Box<UnitSigner> {
    Box::new(move |rel_path: &str, data: &[u8]| {
        if rgy_adapters::adapters_disabled() || !registry.may_claim_for_path(rel_path) {
            return Vec::new();
        }
        let mut found = Vec::new();
        let fell_through =
            rgx_core::process(&registry, rel_path, data, 0, &Ctx::default(), &mut found);
        if fell_through || found.is_empty() {
            return Vec::new();
        }
        found.into_iter().map(|d| d.bytes).collect()
    })
}

/// Deterministic non-zero fingerprint describing the active adapter extraction pipeline.
pub fn adapter_extract_fp() -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for info in rgy_adapters::adapter_catalog() {
        for &b in info.name.as_bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= u64::from(info.available);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash.max(1)
}

fn tv_usage() -> &'static str {
    "rgy tv — high-throughput prepared pack store\n\
     \n\
     usage:\n\
       rgy tv build <root> --store <dir> [--pack-size-mb <N>] [--pre-extract] [--max-pre-extract-ratio <N>] [--max-pre-extract-bytes <size>] [--max-depth <N>] [-g <pat>] [--hidden] [-L] [--no-ignore] [--json]\n\
       rgy tv search <pattern> --store <dir> [-j <N>] [-c] [-A|-B|-C <N>] [-a] [-M <size>] [--mmap|--no-mmap|--serial-buffered] [--no-verify-crc] [--validate] [--stats] [--limit <N>] [--json]\n\
       rgy tv update <root> --store <dir> [--compact] [--pre-extract] [--max-pre-extract-ratio <N>] [--max-pre-extract-bytes <size>] [--max-depth <N>] [-g <pat>] [--hidden] [-L] [--no-ignore] [--json]\n\
       rgy tv inspect --store <dir> [--stale] [--json]\n\
       rgy tv compact --store <dir> [--min-waste <ratio>] [--force] [--json]\n\
       rgy tv seal --store <dir> [--json]\n\
       rgy tv hot-tail <file> --store <dir> [--root <dir>] [--rel-path <rel>] [--json]"
}

/// Execute `rgy tv <build|search|update|inspect|compact|seal|hot-tail>` and return the desired process exit code.
pub fn run_tv(action: rgy_cli::TvAction, args: &[String]) -> Result<i32, String> {
    match action {
        rgy_cli::TvAction::Build => run_tv_build(args),
        rgy_cli::TvAction::Update => run_tv_update(args),
        rgy_cli::TvAction::Inspect => run_tv_inspect(args),
        rgy_cli::TvAction::Search => run_tv_search(args),
        rgy_cli::TvAction::Compact => run_tv_compact(args),
        rgy_cli::TvAction::Seal => run_tv_seal(args),
        rgy_cli::TvAction::HotTail => run_tv_hot_tail(args),
    }
}

struct WalkCli {
    root: PathBuf,
    store: PathBuf,
    pack_size_mb: u64,
    compact: bool,
    pre_extract: bool,
    json: bool,
    build: BuildConfig,
}

fn parse_walk_args(
    verb: &str,
    args: &[String],
    allow_compact: bool,
) -> Result<Option<WalkCli>, String> {
    let mut root: Option<PathBuf> = None;
    let mut store: Option<PathBuf> = None;
    let mut pack_size_mb: u64 = 16;
    let mut compact = false;
    let mut pre_extract = false;
    let mut json = false;
    let mut hidden = false;
    let mut follow = false;
    let mut no_ignore = false;
    let mut max_depth: Option<usize> = None;
    let mut max_pre_extract_ratio: Option<u64> = None;
    let mut max_pre_extract_bytes: Option<u64> = None;
    let mut globs: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                rgy_engine::outln!("{}", tv_usage());
                return Ok(None);
            }
            "--store" | "--tv-dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| format!("tv {verb}: missing value for --store"))?;
                store = Some(expand_path(v));
            }
            "--root" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| format!("tv {verb}: missing value for --root"))?;
                root = Some(expand_path(v));
            }
            "--pack-size-mb" if !allow_compact => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| format!("tv {verb}: missing value for --pack-size-mb"))?;
                pack_size_mb = v
                    .parse::<u64>()
                    .map_err(|_| format!("tv {verb}: invalid --pack-size-mb '{v}'"))?;
            }
            "--max-depth" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| format!("tv {verb}: missing value for --max-depth"))?;
                max_depth = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("tv {verb}: invalid --max-depth '{v}'"))?,
                );
            }
            "-g" | "--glob" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| format!("tv {verb}: missing value for -g/--glob"))?;
                globs.push(v.clone());
            }
            "--hidden" => hidden = true,
            "-L" | "--follow" => follow = true,
            "--no-ignore" => no_ignore = true,
            "--compact" if allow_compact => compact = true,
            "--pre-extract" => pre_extract = true,
            "--max-pre-extract-ratio" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| {
                    format!("tv {verb}: missing value for --max-pre-extract-ratio")
                })?;
                max_pre_extract_ratio =
                    Some(v.parse::<u64>().map_err(|_| {
                        format!("tv {verb}: invalid --max-pre-extract-ratio '{v}'")
                    })?);
            }
            "--max-pre-extract-bytes" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| {
                    format!("tv {verb}: missing value for --max-pre-extract-bytes")
                })?;
                max_pre_extract_bytes = Some(parse_size_bytes(v)?);
            }
            "--json" => json = true,
            arg if !arg.starts_with('-') && root.is_none() => {
                root = Some(expand_path(arg));
            }
            other => return Err(format!("tv {verb}: unrecognized option '{other}'")),
        }
        i += 1;
    }

    let store = store.ok_or_else(|| format!("tv {verb}: missing --store <dir>"))?;
    let root = root.unwrap_or_else(|| PathBuf::from("."));
    let mut build = BuildConfig {
        target_pack_size: pack_size_mb.max(1) * 1024 * 1024,
        hidden,
        gitignore: !no_ignore,
        parents: !no_ignore,
        follow_symlinks: follow,
        max_depth,
        globs,
        compact_after_update: compact,
        ..BuildConfig::default()
    };
    if let Some(r) = max_pre_extract_ratio {
        build.max_pre_extract_ratio = r;
    }
    if let Some(b) = max_pre_extract_bytes {
        build.max_pre_extract_bytes = b;
    }

    Ok(Some(WalkCli {
        root,
        store,
        pack_size_mb,
        compact,
        pre_extract,
        json,
        build,
    }))
}

fn run_tv_build(args: &[String]) -> Result<i32, String> {
    let Some(cli) = parse_walk_args("build", args, false)? else {
        return Ok(0);
    };
    let stats = if cli.pre_extract {
        let reg = Arc::new(rgy_adapters::registry());
        let fp = adapter_extract_fp();
        let extractor = make_adapter_pre_extractor(reg);
        build_store_with_extractor(
            &cli.root,
            &cli.store,
            &cli.build,
            Some(&*extractor),
            None,
            fp,
        )
    } else if !rgy_adapters::adapters_disabled() {
        let reg = Arc::new(rgy_adapters::registry());
        let signer = make_adapter_unit_signer(reg);
        build_store_with_extractor(&cli.root, &cli.store, &cli.build, None, Some(&*signer), 0)
    } else {
        build_store(&cli.root, &cli.store, &cli.build)
    }
    .map_err(|e| format!("tv build: {e}"))?;
    if cli.json {
        rgy_engine::outln!(
            "{{\"op\":\"tv-build\",\"root\":\"{}\",\"store\":\"{}\",\"preExtract\":{},\"totalFiles\":{},\"totalPacks\":{},\"totalBytesIngested\":{},\"totalPackBytes\":{},\"packSizeMb\":{},\"elapsedMs\":{:.2}}}",
            json_escaped(&cli.root.display().to_string()),
            json_escaped(&cli.store.display().to_string()),
            cli.pre_extract,
            stats.total_files,
            stats.total_packs,
            stats.total_bytes_ingested,
            stats.total_pack_bytes,
            cli.pack_size_mb,
            stats.elapsed_ms,
        );
    } else {
        rgy_engine::outln!(
            "tv build: {} files ({:.2} MB) into {} packs ({:.2} MB) in {:.2} ms",
            stats.total_files,
            stats.total_bytes_ingested as f64 / 1_000_000.0,
            stats.total_packs,
            stats.total_pack_bytes as f64 / 1_000_000.0,
            stats.elapsed_ms,
        );
    }
    Ok(0)
}

fn run_tv_update(args: &[String]) -> Result<i32, String> {
    let Some(cli) = parse_walk_args("update", args, true)? else {
        return Ok(0);
    };
    let stats = if cli.pre_extract {
        let reg = Arc::new(rgy_adapters::registry());
        let fp = adapter_extract_fp();
        let extractor = make_adapter_pre_extractor(reg);
        update_store_with(
            &cli.root,
            &cli.store,
            &cli.build,
            Some(&*extractor),
            None,
            fp,
        )
    } else if !rgy_adapters::adapters_disabled() {
        let reg = Arc::new(rgy_adapters::registry());
        let signer = make_adapter_unit_signer(reg);
        update_store_with(&cli.root, &cli.store, &cli.build, None, Some(&*signer), 0)
    } else {
        update_store(&cli.root, &cli.store, &cli.build)
    }
    .map_err(|e| format!("tv update: {e}"))?;
    if cli.json {
        rgy_engine::outln!(
            "{{\"op\":\"tv-update\",\"root\":\"{}\",\"store\":\"{}\",\"generation\":{},\"filesAdded\":{},\"filesModified\":{},\"filesDeleted\":{},\"newPacks\":{},\"newBytes\":{},\"compacted\":{},\"elapsedMs\":{:.2}}}",
            json_escaped(&cli.root.display().to_string()),
            json_escaped(&cli.store.display().to_string()),
            stats.new_generation,
            stats.files_added,
            stats.files_modified,
            stats.files_deleted,
            stats.new_packs_written,
            stats.new_bytes_written,
            cli.compact,
            stats.elapsed_ms,
        );
    } else {
        rgy_engine::outln!(
            "tv update: generation {} in {:.2} ms (+{} ~{} -{}, {} new packs)",
            stats.new_generation,
            stats.elapsed_ms,
            stats.files_added,
            stats.files_modified,
            stats.files_deleted,
            stats.new_packs_written,
        );
    }
    Ok(0)
}

fn run_tv_inspect(args: &[String]) -> Result<i32, String> {
    let mut store: Option<PathBuf> = None;
    let mut show_stale = false;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                rgy_engine::outln!("{}", tv_usage());
                return Ok(0);
            }
            "--store" | "--tv-dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| String::from("tv inspect: missing value for --store"))?;
                store = Some(expand_path(v));
            }
            "--stale" => show_stale = true,
            "--json" => json = true,
            other => return Err(format!("tv inspect: unrecognized option '{other}'")),
        }
        i += 1;
    }
    let store = store.ok_or_else(|| String::from("tv inspect: missing --store <dir>"))?;
    let rep = inspect_store(&store).map_err(|e| format!("tv inspect: {e}"))?;
    let stale_info = if show_stale {
        let manifest = load_manifest(&store).map_err(|e| format!("tv inspect --stale: {e}"))?;
        let (checked, indices) = stale_list_in(&manifest);
        let paths: Vec<String> = indices
            .into_iter()
            .filter_map(|idx| manifest.files.get(idx).map(|f| f.rel_path.clone()))
            .collect();
        Some((checked, paths))
    } else {
        None
    };
    if json {
        let mut corrupt_json = String::from("[");
        for (idx, (pack, err)) in rep.corrupted_packs.iter().enumerate() {
            if idx > 0 {
                corrupt_json.push(',');
            }
            corrupt_json.push_str("{\"pack\":");
            push_quoted_json(&mut corrupt_json, pack);
            corrupt_json.push_str(",\"error\":");
            push_quoted_json(&mut corrupt_json, err);
            corrupt_json.push('}');
        }
        corrupt_json.push(']');
        let stale_json = match stale_info.as_ref() {
            Some((checked, paths)) => {
                let mut arr = String::from("[");
                for (idx, p) in paths.iter().enumerate() {
                    if idx > 0 {
                        arr.push(',');
                    }
                    push_quoted_json(&mut arr, p);
                }
                arr.push(']');
                format!(
                    ",\"staleChecked\":{checked},\"staleCount\":{},\"staleFiles\":{arr}",
                    paths.len()
                )
            }
            None => String::new(),
        };
        rgy_engine::outln!(
            "{{\"op\":\"tv-inspect\",\"store\":\"{}\",\"root\":\"{}\",\"generation\":{},\"timestampSecs\":{},\"corpus\":\"{:#018x}\",\"totalFiles\":{},\"activeFiles\":{},\"emptyFiles\":{},\"deletedFiles\":{},\"totalPacks\":{},\"totalPayloadBytes\":{},\"corruptedPacks\":{}{}}}",
            json_escaped(&store.display().to_string()),
            json_escaped(&rep.root_path),
            rep.generation,
            rep.timestamp_secs,
            rep.corpus,
            rep.total_files,
            rep.active_files,
            rep.empty_files,
            rep.deleted_files,
            rep.total_packs,
            rep.total_payload_bytes,
            corrupt_json,
            stale_json,
        );
    } else {
        rgy_engine::outln!(
            "tv inspect: store={} root={} gen={} files={} (active={} empty={} deleted={}) packs={} payload={:.2} MB corrupted={}",
            store.display(),
            rep.root_path,
            rep.generation,
            rep.total_files,
            rep.active_files,
            rep.empty_files,
            rep.deleted_files,
            rep.total_packs,
            rep.total_payload_bytes as f64 / 1_000_000.0,
            rep.corrupted_packs.len(),
        );
        if let Some((checked, paths)) = stale_info.as_ref() {
            rgy_engine::outln!("tv inspect: stale={}/{}", paths.len(), checked);
            for p in paths {
                rgy_engine::outln!("  stale: {p}");
            }
        }
    }
    if rep.corrupted_packs.is_empty() {
        Ok(0)
    } else {
        Err(format!(
            "tv inspect: {} corrupted pack(s) detected",
            rep.corrupted_packs.len()
        ))
    }
}

fn run_tv_compact(args: &[String]) -> Result<i32, String> {
    let mut store: Option<PathBuf> = None;
    let mut min_waste: f64 = 0.10;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                rgy_engine::outln!("{}", tv_usage());
                return Ok(0);
            }
            "--store" | "--tv-dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| String::from("tv compact: missing value for --store"))?;
                store = Some(expand_path(v));
            }
            "--min-waste" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| String::from("tv compact: missing value for --min-waste"))?;
                min_waste = v
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite() && (0.0..=1.0).contains(n))
                    .ok_or_else(|| format!("tv compact: invalid --min-waste '{v}' (0.0..=1.0)"))?;
            }
            "--force" => min_waste = 0.0,
            "--json" => json = true,
            other => return Err(format!("tv compact: unrecognized option '{other}'")),
        }
        i += 1;
    }
    let store = store.ok_or_else(|| String::from("tv compact: missing --store <dir>"))?;
    let stats = compact_store(&store, min_waste).map_err(|e| format!("tv compact: {e}"))?;
    match stats {
        Some(s) => {
            if json {
                rgy_engine::outln!(
                    "{{\"op\":\"tv-compact\",\"compacted\":true,\"store\":\"{}\",\"packsBefore\":{},\"packsAfter\":{},\"bytesBefore\":{},\"bytesAfter\":{},\"reclaimedBytes\":{},\"liveFiles\":{},\"packsRemoved\":{},\"orphansRemoved\":{},\"elapsedMs\":{:.2}}}",
                    json_escaped(&store.display().to_string()),
                    s.packs_before,
                    s.packs_after,
                    s.bytes_before,
                    s.bytes_after,
                    s.reclaimed(),
                    s.live_files,
                    s.packs_removed,
                    s.orphans_removed,
                    s.elapsed_ms,
                );
            } else {
                rgy_engine::outln!(
                    "tv compact: {} -> {} packs, reclaimed {} bytes in {:.2} ms",
                    s.packs_before,
                    s.packs_after,
                    s.reclaimed(),
                    s.elapsed_ms,
                );
            }
        }
        None => {
            if json {
                rgy_engine::outln!(
                    "{{\"op\":\"tv-compact\",\"compacted\":false,\"store\":\"{}\"}}",
                    json_escaped(&store.display().to_string()),
                );
            } else {
                rgy_engine::outln!("tv compact: {} (waste below threshold)", store.display());
            }
        }
    }
    Ok(0)
}

fn run_tv_seal(args: &[String]) -> Result<i32, String> {
    let mut store: Option<PathBuf> = None;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                rgy_engine::outln!("{}", tv_usage());
                return Ok(0);
            }
            "--store" | "--tv-dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| String::from("tv seal: missing value for --store"))?;
                store = Some(expand_path(v));
            }
            "--json" => json = true,
            other => return Err(format!("tv seal: unrecognized option '{other}'")),
        }
        i += 1;
    }
    let store = store.ok_or_else(|| String::from("tv seal: missing --store <dir>"))?;
    let sealed = seal_hot_tail(&store).map_err(|e| format!("tv seal: {e}"))?;
    if json {
        rgy_engine::outln!(
            "{{\"op\":\"tv-seal\",\"store\":\"{}\",\"sealed\":{}}}",
            json_escaped(&store.display().to_string()),
            sealed,
        );
    } else {
        rgy_engine::outln!("tv seal: store={} sealed={}", store.display(), sealed);
    }
    Ok(0)
}

fn derive_tv_rel_path(file: &Path, root: Option<&Path>, store: &Path) -> Result<String, String> {
    let root_path = match root {
        Some(r) => r.to_path_buf(),
        None => {
            let head = rgx_core::tv_runtime::format::load_raw_manifest(store)
                .and_then(|r| {
                    r.with_verify_crc(false)
                        .head()
                        .map_err(rgx_core::tv_runtime::format::to_io)
                })
                .map_err(|e| format!("tv hot-tail: cannot read store manifest: {e}"))?;
            PathBuf::from(head.root_path)
        }
    };
    let canon_root = std::fs::canonicalize(&root_path).unwrap_or(root_path);
    let canon_file = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let rel = canon_file
        .strip_prefix(&canon_root)
        .map_err(|_| {
            format!(
                "tv hot-tail: file '{}' is not inside corpus root '{}'; pass --rel-path explicitly",
                file.display(),
                canon_root.display()
            )
        })?
        .to_string_lossy()
        .replace('\\', "/");
    let rel = rel.trim_start_matches('/').to_string();
    if rel.is_empty() {
        return Err(String::from("tv hot-tail: empty derived relative path"));
    }
    Ok(rel)
}

fn run_tv_hot_tail(args: &[String]) -> Result<i32, String> {
    let mut store: Option<PathBuf> = None;
    let mut root: Option<PathBuf> = None;
    let mut file: Option<PathBuf> = None;
    let mut rel_path: Option<String> = None;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                rgy_engine::outln!("{}", tv_usage());
                return Ok(0);
            }
            "--store" | "--tv-dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| String::from("tv hot-tail: missing value for --store"))?;
                store = Some(expand_path(v));
            }
            "--root" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| String::from("tv hot-tail: missing value for --root"))?;
                root = Some(expand_path(v));
            }
            "--rel-path" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| String::from("tv hot-tail: missing value for --rel-path"))?;
                rel_path = Some(v.replace('\\', "/").trim_start_matches('/').to_string());
            }
            "--json" => json = true,
            arg if !arg.starts_with('-') && file.is_none() => {
                file = Some(expand_path(arg));
            }
            other => return Err(format!("tv hot-tail: unrecognized option '{other}'")),
        }
        i += 1;
    }
    let store = store.ok_or_else(|| String::from("tv hot-tail: missing --store <dir>"))?;
    let file = file.ok_or_else(|| String::from("tv hot-tail: missing <file>"))?;
    let rel = match rel_path {
        Some(r) if !r.is_empty() => r,
        Some(_) => return Err(String::from("tv hot-tail: empty --rel-path")),
        None => derive_tv_rel_path(&file, root.as_deref(), &store)?,
    };
    let meta = std::fs::metadata(&file)
        .map_err(|e| format!("tv hot-tail: cannot stat '{}': {e}", file.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "tv hot-tail: '{}' is not a regular file",
            file.display()
        ));
    }
    let bytes = std::fs::read(&file)
        .map_err(|e| format!("tv hot-tail: cannot read '{}': {e}", file.display()))?;
    let (secs, nanos) = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0));
    let file_id = append_hot_tail(&store, &rel, &bytes, secs, nanos)
        .map_err(|e| format!("tv hot-tail: {e}"))?;
    if json {
        rgy_engine::outln!(
            "{{\"op\":\"tv-hot-tail\",\"store\":\"{}\",\"relPath\":\"{}\",\"fileId\":{},\"bytes\":{}}}",
            json_escaped(&store.display().to_string()),
            json_escaped(&rel),
            file_id,
            bytes.len(),
        );
    } else {
        rgy_engine::outln!(
            "tv hot-tail: appended {} ({} bytes, file_id={}) to {}",
            rel,
            bytes.len(),
            file_id,
            store.display(),
        );
    }
    Ok(0)
}

fn split_bundled(arg: &str) -> Option<(&str, &str)> {
    let (name, value) = arg.split_once('=')?;
    if name.is_empty() || value.is_empty() || !name.starts_with('-') {
        return None;
    }
    Some((name, value))
}

fn parse_threads_arg(raw: &str, opt: &str) -> Result<usize, String> {
    match raw.parse::<usize>() {
        Ok(0) => Ok(std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)),
        Ok(n) => Ok(n),
        Err(_) => Err(format!("tv search: {opt}: '{raw}' is not a thread count")),
    }
}

fn pin_threads(config: &mut SearchConfig, n: usize) {
    config.threads = n;
    config.start_threads = Some(n);
    config.widen = false;
}

fn parse_lines_arg(raw: &str, opt: &str) -> Result<usize, String> {
    raw.parse::<usize>()
        .map_err(|_| format!("tv search: {opt}: '{raw}' is not a line count"))
}

fn apply_kv_search_opt(
    name: &str,
    value: &str,
    whole: &str,
    config: &mut SearchConfig,
    store: &mut Option<PathBuf>,
    limit: &mut Option<usize>,
) -> Result<(), String> {
    match name {
        "--store" | "--tv-dir" => *store = Some(expand_path(value)),
        "-j" | "--threads" => pin_threads(config, parse_threads_arg(value, whole)?),
        "--packs-per-thread" => {
            let n = value
                .parse::<usize>()
                .ok()
                .filter(|&n| n >= 1)
                .ok_or_else(|| format!("tv search: {whole}: '{value}' is not a positive count"))?;
            config.packs_per_thread = n;
        }
        "-A" | "--after-context" => config.after_context = parse_lines_arg(value, whole)?,
        "-B" | "--before-context" => config.before_context = parse_lines_arg(value, whole)?,
        "-C" | "--context" => {
            let c = parse_lines_arg(value, whole)?;
            config.before_context = c;
            config.after_context = c;
        }
        "-M" | "--max-filesize" => config.max_file_size = Some(parse_size_bytes(value)?),
        "--limit" => {
            let n = value
                .parse::<usize>()
                .map(rgy_cli::clamp_limit)
                .map_err(|_| format!("tv search: --limit '{value}' is not a number"))?;
            *limit = Some(n);
        }
        "--read-mode" => config.read_mode = parse_read_mode(value)?,
        "--engine" => {
            config.engine = match value {
                "auto" => EngineMode::Auto,
                "rgx" => EngineMode::Rgx,
                other => return Err(format!("tv search: --engine '{other}' (want auto or rgx)")),
            };
        }
        _ => return Err(format!("tv search: unrecognized option '{whole}'")),
    }
    Ok(())
}

fn print_tv_stats(config: &SearchConfig, stats: &SearchStats) {
    let s = &stats.stages;
    let mode = match config.read_mode {
        ReadMode::Mmap => "mmap",
        ReadMode::Buffered => "buffered-serial",
        ReadMode::ParallelBuffered => "buffered-parallel",
    };
    let start = config.start_threads.unwrap_or_else(default_threads);
    let width = if start == stats.workers {
        format!("{}", stats.workers)
    } else {
        format!("{start}->{}", stats.workers)
    };
    rgy_engine::errln!(
        "tv: mode={mode} engine={} threads={width} packs={} files_searched={} files_pruned={} lines={} elapsed={:.2}ms",
        stats.engine,
        stats.total_packs_scanned,
        stats.total_files_searched,
        stats.total_files_pruned,
        stats.total_lines_matched,
        s.in_process_ms,
    );
    if let Some((checked, stale)) = stats.stale_files {
        rgy_engine::errln!("tv: validated {checked} files, {stale} stale");
    }
}

fn run_tv_search(args: &[String]) -> Result<i32, String> {
    let mut pattern: Option<String> = None;
    let mut store: Option<PathBuf> = None;
    let mut config = SearchConfig::default();
    let mut show_stats = false;
    let mut json = false;
    let mut limit: Option<usize> = None;

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => {
                rgy_engine::outln!("{}", tv_usage());
                return Ok(0);
            }
            "--store" | "--tv-dir" | "-j" | "--threads" | "--packs-per-thread" | "-A"
            | "--after-context" | "-B" | "--before-context" | "-C" | "--context" | "-M"
            | "--max-filesize" | "--limit" | "--read-mode" | "--engine" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| format!("tv search: missing value for {a}"))?;
                apply_kv_search_opt(a, v, a, &mut config, &mut store, &mut limit)?;
                i += 1;
            }
            other if split_bundled(other).is_some() => {
                let (name, value) = split_bundled(other).unwrap();
                apply_kv_search_opt(name, value, other, &mut config, &mut store, &mut limit)?;
            }
            other
                if other.len() > 2
                    && other.starts_with('-')
                    && !other.starts_with("--")
                    && !other[1..].starts_with('-') =>
            {
                let (name, value) = other.split_at(2);
                apply_kv_search_opt(name, value, other, &mut config, &mut store, &mut limit)?;
            }
            "-c" | "--count" => config.count_only = true,
            "-n" | "--line-number" => config.line_numbers = true,
            "-a" | "--text" => config.search_binary = true,
            "--mmap" => config.read_mode = ReadMode::Mmap,
            "--no-mmap" => config.read_mode = ReadMode::ParallelBuffered,
            "--serial-buffered" => config.read_mode = ReadMode::Buffered,
            "--no-verify-crc" => config.verify_crc = false,
            "--leak-mmap" => config.unmap = Unmap::Leak,
            "--validate" => config.validate_freshness = true,
            "--stats" => show_stats = true,
            "--json" => json = true,
            arg if !arg.starts_with('-') && pattern.is_none() => {
                pattern = Some(arg.to_string());
            }
            other => return Err(format!("tv search: unrecognized option '{other}'")),
        }
        i += 1;
    }

    let pat = pattern.ok_or_else(|| String::from("tv search: missing <pattern>"))?;
    let store = store.ok_or_else(|| String::from("tv search: missing --store <dir>"))?;
    let (matches, stats) =
        search_store(&store, &pat, &config).map_err(|e| format!("tv search: {e}"))?;

    if show_stats {
        print_tv_stats(&config, &stats);
    }

    if config.count_only {
        if stats.total_lines_matched == 0 {
            return Ok(1);
        }
        if json {
            rgy_engine::outln!(
                "{{\"store\":\"{}\",\"count\":{},\"filesMatched\":{}}}",
                json_escaped(&store.display().to_string()),
                stats.total_lines_matched,
                stats.total_files_matched,
            );
        } else {
            rgy_engine::outln!("{}:{}", store.display(), stats.total_lines_matched);
        }
        return Ok(0);
    }

    if matches.is_empty() {
        return Ok(1);
    }

    let max_out = limit.unwrap_or(usize::MAX);
    let mut emitted = 0usize;
    let mut dropped = 0usize;
    let mut line_buf = String::with_capacity(256);
    for m in matches {
        if emitted >= max_out {
            break;
        }
        let text = String::from_utf8_lossy(&m.line);
        let trimmed = text.trim_end_matches(&['\r', '\n'][..]);
        if json {
            emitted += 1;
            line_buf.clear();
            line_buf.push_str("{\"path\":");
            push_quoted_json(&mut line_buf, &m.path);
            if let Some(ln) = m.line_number {
                let _ = write!(line_buf, ",\"line\":{ln}");
            }
            line_buf.push_str(",\"text\":");
            push_quoted_json(&mut line_buf, trimmed);
            line_buf.push('}');
            rgy_engine::outln!("{line_buf}");
        } else if rgy_pick::carries_line(m.path.as_bytes()) {
            emitted += 1;
            if let Some(ln) = m.line_number {
                rgy_engine::outln!("{}:{}:{}", m.path, ln, trimmed);
            } else {
                rgy_engine::outln!("{}:{}", m.path, trimmed);
            }
        } else {
            dropped += 1;
        }
    }
    if dropped > 0 {
        eprintln!("searchctl: {}", rgy_pick::uncarryable_paths(dropped));
    }
    Ok(if emitted > 0 { 0 } else { 1 })
}

/// Answer `grep:` / `regex:` / `sym:` queries from a prepared TV pack store (`--tv-dir`),
/// honoring smart-case, `--max-count`, `--max-columns`, OR deduplication, and omission notes.
#[allow(clippy::too_many_arguments)]
pub fn run_tv_content_query(
    store_dir: &Path,
    alts: &Alternatives,
    limit: usize,
    max_count: Option<usize>,
    max_columns: Option<usize>,
    count: bool,
    json: bool,
    explain: bool,
) -> Result<(), String> {
    use std::collections::{HashMap, HashSet};

    let content_alts = alts.alts.iter().filter(|a| a.grep.is_some()).count();
    let multi_alt = content_alts > 1;
    let effective_max_count = match max_count {
        Some(0) => usize::MAX,
        Some(n) => n,
        None => 5,
    };
    let effective_max_columns = max_columns.unwrap_or(rgy_name_core::content::DEFAULT_MAX_COLUMNS);

    let mut shown = 0usize;
    let mut total_count = 0usize;
    let mut seen_count_hits: HashSet<(String, u64)> = HashSet::new();
    let mut per_file_shown: HashMap<String, usize> = HashMap::new();
    let mut seen_emitted: HashSet<(String, u64, String)> = HashSet::new();
    let mut omitted_by_limit = 0usize;
    let mut omitted_by_max_count = 0usize;
    let mut cut_files: HashSet<String> = HashSet::new();
    let mut limit_stopped = false;
    let mut dropped = 0usize;

    let mut line_buf = String::with_capacity(256);
    for alt in &alts.alts {
        if alt.never {
            continue;
        }
        let Some(pat) = &alt.grep else {
            continue;
        };
        let smart_ci = !pat.chars().any(char::is_uppercase) && alt.grep_mode != GrepMode::Symbol;
        let effective = effective_tv_pattern(pat, alt.grep_mode, smart_ci);
        let files = rgy_engine::tv::grep_tv(store_dir, &effective)
            .map_err(|e| format!("tv store '{}': {e}", store_dir.display()))?;
        if count {
            if multi_alt {
                for f in files {
                    for (ln, _) in f.lines {
                        seen_count_hits.insert((f.path.clone(), ln));
                    }
                }
            } else {
                total_count += files.iter().map(|f| f.lines.len()).sum::<usize>();
            }
            continue;
        }
        for f in &files {
            let path = rgy_engine::console::spell(f.path.as_bytes());
            let already = per_file_shown.get(&path).copied().unwrap_or(0);
            let per_file_room = effective_max_count.saturating_sub(already);
            let mut eligible = Vec::with_capacity(f.lines.len());
            for (ln, text) in &f.lines {
                if multi_alt
                    && already > 0
                    && seen_emitted.contains(&(path.clone(), *ln, text.clone()))
                {
                    continue;
                }
                eligible.push((*ln, text.as_str()));
            }
            let eligible_total = eligible.len();
            let limit_room = limit.saturating_sub(shown);
            let take = eligible_total.min(per_file_room).min(limit_room);
            if take > 0 {
                let carryable = json || rgy_pick::carries_line(path.as_bytes());
                for (ln, raw_text) in eligible.into_iter().take(take) {
                    if multi_alt {
                        seen_emitted.insert((path.clone(), ln, raw_text.to_string()));
                    }
                    let disp = rgy_name_core::content::truncate_utf8_display(
                        raw_text,
                        effective_max_columns,
                    );
                    if json {
                        line_buf.clear();
                        line_buf.push_str("{\"path\":");
                        push_quoted_json(&mut line_buf, &path);
                        let _ = write!(line_buf, ",\"line\":{ln},\"text\":");
                        push_quoted_json(&mut line_buf, &disp);
                        line_buf.push('}');
                        rgy_engine::outln!("{line_buf}");
                    } else if carryable {
                        rgy_engine::outln!("{path}:{ln}:{disp}");
                    } else {
                        dropped += 1;
                    }
                }
                shown += take;
                *per_file_shown.entry(path.clone()).or_insert(0) += take;
            }
            let not_printed = eligible_total.saturating_sub(take);
            if not_printed > 0 {
                let allowed_here = eligible_total.min(per_file_room);
                let cut_by_lim = allowed_here.saturating_sub(take);
                let cut_by_max = eligible_total.saturating_sub(allowed_here);
                if cut_by_lim > 0 {
                    limit_stopped = true;
                    omitted_by_limit += cut_by_lim;
                }
                if cut_by_max > 0 && effective_max_count < usize::MAX {
                    omitted_by_max_count += cut_by_max;
                    cut_files.insert(path);
                }
            }
        }
    }

    if count && multi_alt {
        total_count = seen_count_hits.len();
    }

    if explain {
        rgy_engine::errln!(
            "searchctl: answered content query from TV pack store {}",
            store_dir.display()
        );
    }
    if dropped > 0 {
        eprintln!("searchctl: {}", rgy_pick::uncarryable_paths(dropped));
    }
    if !count {
        if limit_stopped {
            if omitted_by_limit > 0 {
                rgy_engine::errln!(
                    "searchctl: {} not listed (--limit {limit})",
                    rgy_engine::counted(omitted_by_limit, "{} more match", "{} more matches")
                );
            } else {
                rgy_engine::errln!("searchctl: more matches not listed (--limit {limit})");
            }
        }
        if omitted_by_max_count > 0 && effective_max_count < usize::MAX {
            rgy_engine::errln!(
                "searchctl: {} in {} (--max-count {effective_max_count})",
                rgy_engine::counted(omitted_by_max_count, "{} more match", "{} more matches"),
                rgy_engine::counted(cut_files.len(), "{} listed file", "{} listed files")
            );
        }
    }

    if count {
        if total_count == 0 {
            std::process::exit(1);
        }
        if json {
            rgy_engine::outln!("{{\"count\":{total_count}}}");
        } else {
            rgy_engine::outln!("{total_count}");
        }
        return Ok(());
    }

    if shown == 0 {
        std::process::exit(1);
    }
    Ok(())
}
