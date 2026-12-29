// SPDX-License-Identifier: AGPL-3.0-only

//! `searchctl` — name- and content-search CLI over the v2 name index.
//!
//! With `--index`, the index is mmap-reused and expires after 30 minutes unless
//! `--max-age` or `--reindex` is given; a sidecar pins the root (`rgy_name_core::persist`).
//! Exit codes: 0 = matches, 1 = no matches, 2 = error, 3 = structured/retrieval failure.
//! Parse warnings go to stderr as `warning:` lines and affected alternatives fail closed.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use rgy_discovery::interrupt;
mod commands;
mod mcp;
mod mcp_context;
mod mcp_security;
mod rgx_cmd;
mod session;
mod stars;
mod tv_cmd;

use rgy_discovery::walk::KIND_DIR;
use rgy_discovery_dispatch::source_for_with;
use rgy_name_core::content::{self, Grep};
use rgy_name_core::live::Live;
use rgy_name_core::name_index::Index;
use rgy_name_core::name_query::{Alternatives, Hit, Searcher, SortBy, merge_hits};
use rgy_name_core::persist;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Interval between progress lines during an index build.
const REPORT_EVERY: Duration = Duration::from_millis(500);

/// Print usage and exit (`0` to stdout for `--help`, `2` to stderr for bad invocation).
fn usage(code: i32) -> ! {
    if code == 0 {
        rgy_engine::outln!("{}", rgy_cli::usage());
    } else {
        rgy_engine::errln!("{}", rgy_cli::usage());
    }
    std::process::exit(code);
}

/// Return `(scan, query)` thread counts from `--threads`, `RGY_NUM_THREADS`, or per-stage defaults.
fn widths(threads: Option<usize>) -> (usize, usize) {
    let set = threads.or_else(rgy_par::configured);
    let query = set.unwrap_or_else(rgy_par::workers).max(1);
    let scan = set
        .unwrap_or(rgy_discovery::PortableSource::DEFAULT_THREADS)
        .max(1);
    (scan, query)
}

/// Options for the local/daemon search path.
struct Opts {
    root: String,
    limit: usize,
    json: bool,
    index: Option<String>,
    reindex: bool,
    /// Report the match count instead of the ranked hits.
    count: bool,
    /// Report which execution path answered, on stderr.
    explain: bool,
    max_age: Option<std::time::Duration>,
    /// Worker override for scan and query; `None` keeps per-stage defaults.
    threads: Option<usize>,
    /// Hand the results to a picker and print what the user chose.
    pick: bool,
    fzf_binary: Option<String>,
    /// Repeatable extra argument for the picker.
    fzf_arg: Vec<String>,
    /// Do not hand fzf a default `--preview` pane.
    no_preview: bool,
    /// Ask the running daemon, never the local index.
    daemon: bool,
    mode: rgy_cli::Mode,
    gitignore: bool,
    rgyignore: bool,
    no_symlinks: bool,
    /// Skip descending into remote/FUSE cloud mounts on Linux.
    skip_remote_fs: bool,
    exclude_profile: rgy_discovery::ignore::ExclusionProfile,
    excludes: Vec<Vec<u8>>,
    /// Prepared TV pack store directory (`--tv-dir`).
    tv_dir: Option<String>,
    multiline: bool,
    /// Allow `.` to match newlines (`--multiline-dotall`; implies `multiline`).
    multiline_dotall: bool,
    /// Max content matches listed per file (`--max-count`; `Some(0)` = unlimited).
    max_count: Option<usize>,
    /// Max file size read in content searches (`--max-filesize`; `Some(0)` = unlimited).
    max_filesize: Option<u64>,
    /// Max displayed byte width per line before match snippets (`--max-columns`; `Some(0)` = unlimited).
    max_columns: Option<usize>,
}

fn main() {
    // Enable UTF-8 console output without altering redirected stdout bytes.
    rgy_engine::console::init();

    // Apply RGY_ADAPTER_VIEW (falling back to RGX_ADAPTER_VIEW) for adapter-claimed files.
    rgy_engine::adapter_view::apply();

    let args: Vec<String> = std::env::args().skip(1).collect();

    // Answer installer CPU-tier probe immediately, ignoring other flags and disk state.
    if args.iter().any(|a| a == "--cpu") {
        rgy_engine::outln!("{}", rgy_discovery::cpu::tier().name());
        std::process::exit(0);
    }

    let command = match rgy_cli::parse(&args) {
        Ok(c) => c,
        Err(rgy_cli::CliError::HelpRequested) => usage(0),
        Err(rgy_cli::CliError::VersionRequested) => {
            rgy_engine::outln!("searchctl {}", env!("CARGO_PKG_VERSION"));
            std::process::exit(0);
        }
        Err(e) => {
            rgy_engine::errln!("searchctl: {e}");
            std::process::exit(2);
        }
    };

    let (query, opts) = match command {
        rgy_cli::Command::Search { query, opts } => (query, opts),
        rgy_cli::Command::Sync { action, opts } => {
            let outcome = match action {
                rgy_cli::SyncAction::Build => commands::run_sync(&opts),
                rgy_cli::SyncAction::Export => {
                    let Some(out) = opts.file.clone() else {
                        rgy_engine::errln!("searchctl: the export needs --file <path>");
                        std::process::exit(2);
                    };
                    commands::run_sync_export(std::path::Path::new(&out), opts.share, &opts)
                }
                rgy_cli::SyncAction::Import => {
                    let Some(from) = opts.file.clone() else {
                        rgy_engine::errln!("searchctl: the import needs --file <path>");
                        std::process::exit(2);
                    };
                    commands::run_sync_import(std::path::Path::new(&from), opts.share, &opts)
                }
                rgy_cli::SyncAction::Serve => commands::run_sync_serve(&opts),
                rgy_cli::SyncAction::Pull => commands::run_sync_pull(&opts),
            };
            if let Err(e) = outcome {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Status { opts } => {
            if let Err(e) = commands::run_status(&opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Save { name, query, opts } => {
            if let Err(e) = commands::run_save(&name, &query, &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Saved { action, name, opts } => {
            match action {
                rgy_cli::SavedAction::List => {
                    if let Err(e) = commands::run_saved(&opts) {
                        rgy_engine::errln!("searchctl: {e}");
                        std::process::exit(2);
                    }
                }
                rgy_cli::SavedAction::Run => {
                    let Some(query) = commands::saved_query(&name, &opts) else {
                        rgy_engine::errln!("searchctl: no saved search named {name}");
                        std::process::exit(2);
                    };
                    dispatch(&query, &opts);
                }
                rgy_cli::SavedAction::Remove => {
                    if let Err(e) = commands::remove_saved(&name, &opts) {
                        rgy_engine::errln!("searchctl: {e}");
                        std::process::exit(2);
                    }
                }
            }
            return;
        }
        rgy_cli::Command::Serve { opts } => {
            if let Err(e) = commands::run_serve(&opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Mcp { opts } => {
            if let Err(e) = mcp::run_mcp(&opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Tv { action, args } => match tv_cmd::run_tv(action, &args) {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
        },
        rgy_cli::Command::Formats { query, opts } => {
            if let Err(e) = rgx_cmd::run_formats(query.as_deref(), &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Inspect {
            path,
            outline,
            opts,
        } => {
            if let Err(e) = rgx_cmd::run_inspect(&path, outline, &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Outline { path, opts } => {
            if let Err(e) = rgx_cmd::run_outline(&path, &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Extract { path, member, opts } => {
            if let Err(e) = rgx_cmd::run_extract(&path, member.as_deref(), &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Preview { path, opts } => {
            if let Err(e) = rgx_cmd::run_preview(&path, &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Facts { path, opts } => {
            if let Err(e) = rgx_cmd::run_facts(&path, &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Doctor { opts } => {
            if let Err(e) = rgx_cmd::run_doctor(&opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::McpConfig { client, opts } => {
            if let Err(e) = rgx_cmd::run_mcp_config(&client, &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Model {
            action,
            id,
            grant,
            opts,
        } => {
            let outcome = match action {
                rgy_cli::ModelAction::List => commands::run_model_list(&opts),
                rgy_cli::ModelAction::Install => {
                    commands::run_model_install(&id, grant, opts.allow_network, &opts)
                }
                rgy_cli::ModelAction::Remove => commands::run_model_remove(&id, &opts),
            };
            if let Err(e) = outcome {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::History { limit, clear, opts } => {
            if let Err(e) = commands::run_history(limit, clear, &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Stars { action, path, opts } => {
            if let Err(e) = commands::run_stars(action, &path, &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Key { init, opts } => {
            if let Err(e) = commands::run_key(init, &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
        rgy_cli::Command::Open { id, opts } => {
            if let Err(e) = commands::run_open(id, &opts) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(2);
            }
            return;
        }
    };

    // Handle saved-search flags before rejecting an empty query.
    let shared = opts.clone();
    if shared.saved {
        if let Err(e) = commands::run_saved(&shared) {
            rgy_engine::errln!("searchctl: {e}");
            std::process::exit(2);
        }
        return;
    }
    if let Some(name) = &shared.use_saved {
        match commands::saved_query(name, &shared) {
            Some(saved) => {
                let query = if saved.is_empty() {
                    name.clone()
                } else {
                    saved
                };
                dispatch(&query, &shared);
                return;
            }
            None => {
                rgy_engine::errln!("searchctl: no saved search named {name}");
                std::process::exit(2);
            }
        }
    }
    if query.is_empty() {
        usage(2);
    }

    // Home-relative `~` paths are expanded in `dispatch` because PowerShell does not expand them.
    if let Some(name) = &shared.save {
        if let Err(e) = commands::run_save(name, &query, &shared) {
            rgy_engine::errln!("searchctl: {e}");
            std::process::exit(2);
        }
        return;
    }

    dispatch(&query, &shared);
}

/// Route a query to structured, retrieval, or name/daemon search.
fn dispatch(query: &str, shared: &rgy_cli::Opts) {
    commands::remember(query, shared);

    if shared.mode == rgy_cli::Mode::Structured {
        // Exit 3 distinguishes structured/retrieval failures from CLI errors (2).
        if let Err(e) = commands::run_structured(query, shared) {
            rgy_engine::errln!("searchctl: {e}");
            std::process::exit(3);
        }
        return;
    }
    let retrieval_mode = !matches!(shared.mode, rgy_cli::Mode::Auto | rgy_cli::Mode::Exact)
        || (shared.mode == rgy_cli::Mode::Exact
            && crate::session::resolve_tv_store(shared).is_some());
    if retrieval_mode {
        if let Err(e) = commands::run_retrieval(query, shared) {
            rgy_engine::errln!("searchctl: {e}");
            std::process::exit(3);
        }
        return;
    }
    let opts = Opts {
        root: rgy_engine::paths::expand_home(&shared.root),
        limit: shared.limit,
        json: shared.json,
        index: shared
            .index
            .as_ref()
            .map(|p| rgy_engine::paths::expand_home(p)),
        reindex: shared.reindex,
        count: shared.count,
        explain: shared.explain,
        max_age: shared.max_age.map(std::time::Duration::from_secs),
        threads: shared.threads,
        pick: shared.pick,
        fzf_binary: shared.fzf_binary.clone(),
        fzf_arg: shared.fzf_arg.clone(),
        no_preview: shared.no_preview,
        daemon: shared.daemon,
        mode: shared.mode,
        gitignore: shared.gitignore,
        rgyignore: shared.rgyignore,
        no_symlinks: shared.no_symlinks,
        skip_remote_fs: shared.skip_remote_fs,
        exclude_profile: shared
            .exclude_profile
            .as_deref()
            .and_then(rgy_discovery::ignore::ExclusionProfile::parse)
            .unwrap_or_default(),
        excludes: shared
            .excludes
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect(),
        tv_dir: shared
            .tv_dir
            .as_ref()
            .map(|p| rgy_engine::paths::expand_home(p)),
        multiline: shared.multiline || shared.multiline_dotall,
        multiline_dotall: shared.multiline_dotall,
        max_count: shared.max_count,
        max_filesize: shared.max_filesize,
        max_columns: shared.max_columns,
    };
    if let Err(e) = run(&opts, query) {
        rgy_engine::errln!("searchctl: {e}");
        std::process::exit(2);
    }
}

const SCAN_CANCELLED: &str = "scan cancelled — no index written";

/// Whether the answer depends on the size or time of files, which an edit in place changes
/// without changing the folder.
fn asks_file_facts(alts: &Alternatives) -> bool {
    let any = rgy_name_core::name_query::Query::default();
    alts.alts
        .iter()
        .any(|q| q.size != any.size || q.mtime != any.mtime || q.sort == SortBy::MTime)
}

/// Bring a loaded index up to date by listing the folders that changed. `Ok(None)` asks for a rebuild.
fn follow_tree(
    idx: Index,
    opts: &Opts,
    options: &rgy_discovery::ignore::WalkOptions,
    root_path: &std::path::Path,
    index_path: &std::path::Path,
    scan_threads: usize,
    cancel: &rgy_discovery::walk::Cancel,
) -> Result<Option<Index>, String> {
    use rgy_name_core::refresh;
    let root = opts.root.as_bytes();
    let began = now_secs();
    let started = Instant::now();
    if *options != Default::default() {
        // Listing one folder does not apply walk options, so any change triggers a rebuild.
        let mut rules: Vec<&[u8]> = Vec::new();
        if options.gitignore {
            rules.push(b".gitignore");
        }
        if options.rgyignore {
            rules.push(b".rgyignore");
        }
        let changed = refresh::filtered_tree_changed(&idx, root, &rules, cancel)
            .map_err(|_| SCAN_CANCELLED.to_string())?;
        return Ok((!changed).then_some(idx));
    }
    let stale = refresh::stale_folders_cancellable(&idx, root, cancel)
        .map_err(|_| SCAN_CANCELLED.to_string())?;
    if stale.is_empty() {
        return Ok(Some(idx));
    }
    let (rules, _) = rgy_name_core::rules::Rules::beside(index_path);
    let mut idx =
        refresh::relist_with_threads(&idx, root, &stale, began, &rules, scan_threads, cancel)
            .map_err(|_| SCAN_CANCELLED.to_string())?;
    let built = idx.synced_at as u64;
    if let Err(e) = persist::save_built_at(&mut idx, root_path, index_path, built) {
        rgy_engine::errln!(
            "searchctl: could not save index to {}: {e}",
            index_path.display()
        );
    }
    if opts.explain {
        rgy_engine::errln!(
            "plan: refreshed {} in {} ms",
            rgy_engine::counted(stale.len(), "{} changed folder", "{} changed folders"),
            started.elapsed().as_millis()
        );
    }
    Ok(Some(idx))
}

/// Load a valid cached index and bring it up to date, or rebuild and save it.
fn obtain_index(opts: &Opts, alts: &Alternatives) -> Result<Index, String> {
    // The handler is the build's, on every way out of this function: a
    // query-time Ctrl-C still terminates (`interrupt::restore` says what
    // happens to a process that keeps it).
    let answer = obtain_index_with_cancel(opts, alts);
    interrupt::restore();
    answer
}

/// [`obtain_index`], with the build's Ctrl-C handler left in place.
fn obtain_index_with_cancel(opts: &Opts, alts: &Alternatives) -> Result<Index, String> {
    let cancel = interrupt::cancel_on_interrupt();
    let (scan_threads, query_threads) = widths(opts.threads);
    rgy_par::set_workers(query_threads);
    let root_path = std::path::PathBuf::from(&opts.root);
    let walk_options = rgy_discovery::ignore::WalkOptions {
        gitignore: opts.gitignore,
        rgyignore: opts.rgyignore,
        no_symlinks: opts.no_symlinks,
        skip_remote_fs: opts.skip_remote_fs,
        profile: opts.exclude_profile,
        excludes: opts.excludes.clone(),
    };
    let index_path = match &opts.index {
        Some(p) => std::path::PathBuf::from(p),
        None => persist::index_path_with(&root_path, &walk_options),
    };

    if !opts.reindex && opts.max_age.is_none() && asks_file_facts(alts) {
        rgy_engine::errln!("searchctl: rebuilding — the query asks for file sizes or times");
    } else if !opts.reindex {
        match persist::load_for(&root_path, &index_path, opts.max_age) {
            Ok(idx) => {
                let age = persist::age_text(age_of(&idx));
                let Some(idx) = follow_tree(
                    idx,
                    opts,
                    &walk_options,
                    &root_path,
                    &index_path,
                    scan_threads,
                    &cancel,
                )?
                else {
                    rgy_engine::errln!("searchctl: rebuilding — the tree changed");
                    return build_index(
                        opts,
                        walk_options,
                        &root_path,
                        &index_path,
                        scan_threads,
                        &cancel,
                    );
                };
                rgy_engine::errln!(
                    "searchctl: reusing index {} ({}, built {})",
                    index_path.display(),
                    rgy_engine::counted(idx.n, "{} entry", "{} entries"),
                    age
                );
                return Ok(idx);
            }
            Err(why) => rgy_engine::errln!("searchctl: rebuilding — {why}"),
        }
    }

    build_index(
        opts,
        walk_options,
        &root_path,
        &index_path,
        scan_threads,
        &cancel,
    )
}

/// Walk the tree and save what it holds.
fn build_index(
    opts: &Opts,
    walk_options: rgy_discovery::ignore::WalkOptions,
    root_path: &std::path::Path,
    index_path: &std::path::Path,
    scan_threads: usize,
    cancel: &rgy_discovery::walk::Cancel,
) -> Result<Index, String> {
    // Prefer the native walk where supported; falls back to portable walk without privileges.
    let source = source_for_with(opts.root.as_bytes().to_vec(), scan_threads, walk_options);
    // Throttle progress lines across worker threads using an atomic timestamp.
    let started = Instant::now();
    let last_report = std::sync::atomic::AtomicU64::new(0);
    let began = now_secs();
    let mut listings = source
        .enumerate_cancellable(cancel, &|p| {
            let now = started.elapsed().as_millis() as u64;
            let prev = last_report.load(std::sync::atomic::Ordering::Relaxed);
            // Strict `>` suppresses duplicate reports within the same millisecond.
            if now > prev + REPORT_EVERY.as_millis() as u64
                && last_report
                    .compare_exchange(
                        prev,
                        now,
                        std::sync::atomic::Ordering::Relaxed,
                        std::sync::atomic::Ordering::Relaxed,
                    )
                    .is_ok()
            {
                rgy_engine::errln!("searchctl: scanning… {}", interrupt::line(p));
            }
        })
        .map_err(|_| SCAN_CANCELLED.to_string())?;
    rgy_name_core::refresh::mark_unsettled(&mut listings, began);
    let mut idx = {
        // Load optional `<index>.rules` sidecar; warnings report fallback or parse errors.
        let (rules, why) = rgy_name_core::rules::Rules::beside(index_path);
        if let Some(why) = why {
            rgy_engine::errln!("searchctl: {why}");
        }
        Index::build_with_rules(listings, 0, began, opts.root.as_bytes(), &rules)
    };
    if cancel.is_cancelled() {
        return Err(SCAN_CANCELLED.to_string());
    }
    match persist::save(&mut idx, root_path, index_path) {
        Ok(saved) => rgy_engine::errln!(
            "searchctl: indexed {} → {}",
            rgy_engine::counted(idx.n, "{} entry", "{} entries"),
            saved.index.display()
        ),
        // Saving is best-effort; keep using the freshly built index on write failure.
        Err(e) => rgy_engine::errln!(
            "searchctl: could not save index to {}: {e}",
            index_path.display()
        ),
    }
    Ok(idx)
}

/// Return a hit's relative path; overlay hits carry their own path (base index lacks them).
fn hit_rel(searcher: &Searcher, hit: &Hit, buf: &mut Vec<u8>) -> String {
    match &hit.over {
        Some(p) => rgy_engine::console::spell(p),
        None => {
            searcher.live.base.path(hit.idx as usize, buf);
            rgy_engine::console::spell(buf)
        }
    }
}

/// Join `root_disp` and `rel` without trailing folder markers (safe for pickers to open).
fn hit_path(rel: &str, root_disp: &str) -> String {
    if rel.is_empty() {
        root_disp.to_string()
    } else {
        let rel = rel.trim_start_matches(['/', '\\']);
        format!("{root_disp}{}{rel}", std::path::MAIN_SEPARATOR)
    }
}

/// Check whether `hit` is a directory using the overlay or base kind byte.
fn is_folder(live: &Live, hit: &Hit) -> bool {
    match &hit.over {
        Some(path) => live
            .over
            .get(path.as_slice())
            .map_or_else(|| spelled_as_folder(path), |o| o.kind & 3 == KIND_DIR),
        None => live.base.kind()[hit.idx as usize] & 3 == KIND_DIR,
    }
}

/// Return whether `path` ends with a directory separator.
fn spelled_as_folder(path: &[u8]) -> bool {
    matches!(path.last(), Some(b'/') | Some(b'\\'))
}

/// Append the platform separator to directory paths for display output.
fn marked(path: &str, folder: bool) -> String {
    if !folder || path.ends_with(['/', '\\']) {
        return path.to_string();
    }
    format!("{path}{}", std::path::MAIN_SEPARATOR)
}

/// Emit the additive JSON `folder` field only for directories.
fn folder_field(folder: bool) -> &'static str {
    if folder { ",\"folder\":true" } else { "" }
}

/// Return the protocol truncation notice when the daemon's name answer is incomplete.
fn daemon_name_note(outcome: &rgy_proto::SearchOutcome) -> Option<&'static str> {
    if outcome.complete {
        None
    } else {
        Some(rgy_proto::client::ANSWER_STOPS_AT_THE_LIMIT)
    }
}

/// Return the protocol truncation notice when a local name search hits `limit`.
fn local_name_note(hits: usize, limit: usize) -> Option<&'static str> {
    if rgy_proto::name_answer_is_complete(hits, limit) {
        None
    } else {
        Some(rgy_proto::client::ANSWER_STOPS_AT_THE_LIMIT)
    }
}

/// Feed results to a picker (daemon first, local fallback with stderr warning) and print selections.
/// Uses NUL separators (safe for tabs/newlines in Unix paths) and preserves rgy's ranking order.
fn run_pick(opts: &Opts, query: &str) -> Result<i32, String> {
    use std::io::Write;

    // Parse once to route content queries (`grep:`) to the content layer; previously they were
    // stripped and matched the whole tree as an empty name query.
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    let alts = Alternatives::parse(query, &home)?;
    for w in &alts.warnings {
        rgy_engine::errln!("warning: {w}");
    }
    let content = alts.alts.iter().any(|a| a.grep.is_some());

    // fzf gets a preview pane by default; `--no-preview` or a `--preview` of
    // the user's own turns it off (A3/C6).
    let mut pick_args = opts.fzf_arg.clone();
    if !opts.no_preview
        && let Ok(exe) = std::env::current_exe()
    {
        let command = rgy_pick::preview_command(&exe, "preview");
        pick_args.extend(rgy_pick::preview_args(
            opts.fzf_binary.as_deref(),
            &pick_args,
            &command,
        ));
    }
    let req = rgy_pick::Request {
        args: &pick_args,
        binary: opts.fzf_binary.as_deref(),
        separator: rgy_pick::Separator::Nul,
        order: rgy_pick::Order::Keep,
    };

    let mut client = match rgy_proto::endpoint::Endpoint::registered() {
        Some(ep) => match rgy_proto::Client::connect(&ep) {
            Ok(c) => Some(c),
            Err(e) => {
                if opts.daemon {
                    return Err(format!(
                        "the daemon at {} did not answer: {e}",
                        ep.describe()
                    ));
                }
                rgy_engine::errln!(
                    "searchctl: no daemon at {} ({e}); using the local index",
                    ep.describe()
                );
                None
            }
        },
        None => {
            if opts.daemon {
                return Err("this machine has no registered daemon to ask".to_string());
            }
            None
        }
    };

    // Defer truncation notes until the picker exits so stderr does not corrupt its UI.
    let note = std::sync::Arc::new(std::sync::Mutex::new(None::<&'static str>));

    if let Some(mut c) = client.take() {
        let limit = opts.limit;
        let q = query.to_string();
        let ml = opts.multiline;
        let dot_all = opts.multiline_dotall;
        let carried = note.clone();
        rgy_engine::errln!("searchctl: asking the running daemon (its own tree, not --root)");
        let search = Box::new(
            move |out: &mut (dyn Write + Send + 'static)| -> Result<bool, String> {
                if content {
                    let outcome = c
                        .grep_with_options(&q, limit, ml, dot_all)
                        .map_err(|e| e.to_string())?;
                    let mut any = false;
                    for file in &outcome.files {
                        out.write_all(file.path.as_bytes())
                            .map_err(|e| format!("the results could not reach the picker: {e}"))?;
                        out.write_all(&[0])
                            .map_err(|e| format!("the results could not reach the picker: {e}"))?;
                        any = true;
                    }
                    return Ok(any);
                }
                let outcome = c.search(&q, limit).map_err(|e| e.to_string())?;
                *carried.lock().unwrap() = daemon_name_note(&outcome);
                let mut any = false;
                for hit in &outcome.hits {
                    // Emit bare paths (no folder suffix) so the selected line can be opened directly.
                    out.write_all(hit.path.as_bytes())
                        .map_err(|e| format!("the results could not reach the picker: {e}"))?;
                    out.write_all(&[0])
                        .map_err(|e| format!("the results could not reach the picker: {e}"))?;
                    any = true;
                }
                Ok(any)
            },
        );
        let (code, records) = match rgy_pick::pick_records(search, &req) {
            Ok(picked) => picked,
            Err(e) => {
                // Picker launch/run failure exits 1 per the CLI exit table (not 2).
                rgy_engine::errln!("searchctl: {e}");
                return Ok(1);
            }
        };
        print_selection(&records);
        if let Some(why) = *note.lock().unwrap() {
            eprintln!("searchctl: {why}");
        }
        return Ok(code);
    }

    let idx = obtain_index(opts, &alts)?;
    let live = Live::with_root(idx, opts.root.as_bytes());
    let root_disp = opts.root.trim_end_matches(['/', '\\']).to_string();
    let limit = opts.limit;
    let carried = note.clone();
    let deferred_notes = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let deferred = deferred_notes.clone();
    let root = opts.root.clone();
    let ml = opts.multiline;
    let dot_all = opts.multiline_dotall;
    let max_filesize_opt = opts.max_filesize;
    let search = Box::new(
        move |out: &mut (dyn Write + Send + 'static)| -> Result<bool, String> {
            if content {
                let mut any = false;
                let mut shown = 0usize;
                let mut limit_stopped = false;
                let mut unread_candidates = 0usize;
                let content_alts = alts.alts.iter().filter(|a| a.grep.is_some()).count();
                let multi_alt = content_alts > 1;
                let mut seen_paths: HashSet<Vec<u8>> = HashSet::new();
                let mut oversized = 0usize;
                let mut seen_oversized: HashSet<Vec<u8>> = HashSet::new();
                let mut oversized_cap = content::MAX_FILE;
                let mut unreadable = 0usize;
                let mut seen_unread: HashSet<Vec<u8>> = HashSet::new();
                let adapter = rgy_adapters::Adapters;

                for alt in &alts.alts {
                    let Some(pat) = &alt.grep else { continue };
                    let mut g = match Grep::new_with_options(
                        pat,
                        alt.grep_mode,
                        ml || alt.multiline || dot_all || alt.dot_all,
                        dot_all || alt.dot_all,
                    ) {
                        Ok(g) => g,
                        Err(e) => {
                            if let Ok(mut notes) = deferred.lock() {
                                notes.push(format!("warning: {e}"));
                            }
                            continue;
                        }
                    };
                    // Picker wants bare file paths only: drop the 250 ms timeout and stop
                    // at the first matching byte per file with zero String allocations.
                    g.budget = None;
                    g.max_per_file = 1;
                    g.collect_mode = content::CollectMode::LineNumbersOnly;
                    g.count_omitted = false;
                    g.max_file_size = effective_max_file_size(max_filesize_opt, alt);

                    let scanned = content::scan_all_paths_ex(
                        root.as_bytes(),
                        &live,
                        alt.clone_for_scan(),
                        g.max_file_size,
                        multi_alt,
                    );
                    if scanned.oversized > 0 {
                        oversized_cap = g.max_file_size;
                        if multi_alt {
                            seen_oversized.extend(scanned.oversized_paths);
                        } else {
                            oversized += scanned.oversized;
                        }
                    }
                    if shown >= limit {
                        if !scanned.paths.is_empty() {
                            limit_stopped = true;
                            unread_candidates += scanned.paths.len();
                        }
                        continue;
                    }

                    let mut at = 0usize;
                    let mut batch_size = limit.clamp(16, 64);
                    while at < scanned.paths.len() {
                        let remaining = limit.saturating_sub(shown);
                        if remaining == 0 {
                            limit_stopped = true;
                            unread_candidates += scanned.paths.len() - at;
                            break;
                        }
                        let end = (at + batch_size).min(scanned.paths.len());
                        let batch = &scanned.paths[at..end];
                        let batch_cap = if multi_alt { usize::MAX } else { remaining };
                        let res = content::verify_paths_with(&g, batch, batch_cap, Some(&adapter));
                        if res.oversized > 0 {
                            oversized_cap = g.max_file_size;
                            if multi_alt {
                                seen_oversized.extend(res.oversized_paths);
                            } else {
                                oversized += res.oversized;
                            }
                        }
                        if multi_alt {
                            seen_unread.extend(res.skipped.into_iter().map(|s| s.path));
                        } else {
                            unreadable += res.skipped.len();
                        }
                        for f in res.files {
                            if multi_alt && !seen_paths.insert(f.path.clone()) {
                                continue;
                            }
                            if shown >= limit {
                                limit_stopped = true;
                                break;
                            }
                            out.write_all(&f.path).map_err(|e| {
                                format!("the results could not reach the picker: {e}")
                            })?;
                            out.write_all(&[0]).map_err(|e| {
                                format!("the results could not reach the picker: {e}")
                            })?;
                            shown += 1;
                            any = true;
                        }
                        let _ = out.flush();
                        if (!multi_alt && res.limit_reached) || shown >= limit {
                            limit_stopped = true;
                            unread_candidates +=
                                res.unread_candidates + (scanned.paths.len() - end);
                            break;
                        }
                        at = end;
                        batch_size = batch_size.saturating_mul(4).min(512);
                    }
                }
                if multi_alt {
                    oversized = seen_oversized.len();
                    unreadable = seen_unread.len();
                }
                if let Ok(mut notes) = deferred.lock() {
                    if limit_stopped {
                        if unread_candidates > 0 {
                            notes.push(format!(
                                "searchctl: stopped at --limit {limit} ({} not read)",
                                rgy_engine::counted(
                                    unread_candidates,
                                    "{} candidate file",
                                    "{} candidate files"
                                )
                            ));
                        } else {
                            notes.push(format!(
                                "searchctl: more matches not listed (--limit {limit})"
                            ));
                        }
                    }
                    if oversized > 0 && oversized_cap > 0 {
                        notes.push(format!(
                            "searchctl: {} over {} not read (--max-filesize)",
                            rgy_engine::counted(oversized, "{} file", "{} files"),
                            format_byte_size(oversized_cap)
                        ));
                    }
                    if unreadable > 0 {
                        notes.push(format!(
                            "searchctl: {} could not be read",
                            rgy_engine::counted(unreadable, "{} file", "{} files")
                        ));
                    }
                }
                return Ok(any);
            }
            let searcher = Searcher { live: &live };
            let hits = searcher.search_alternatives(&alts.alts, limit);
            *carried.lock().unwrap() = local_name_note(hits.len(), limit);
            let mut buf = Vec::new();
            let mut any = false;
            for h in &hits {
                let rel = hit_rel(&searcher, h, &mut buf);
                let path = hit_path(&rel, &root_disp);
                out.write_all(path.as_bytes())
                    .map_err(|e| format!("the results could not reach the picker: {e}"))?;
                out.write_all(&[0])
                    .map_err(|e| format!("the results could not reach the picker: {e}"))?;
                any = true;
            }
            Ok(any)
        },
    );
    let (code, records) = match rgy_pick::pick_records(search, &req) {
        Ok(picked) => picked,
        Err(e) => {
            // Picker launch/run failure exits 1 per the CLI exit table (not 2).
            rgy_engine::errln!("searchctl: {e}");
            return Ok(1);
        }
    };
    print_selection(&records);
    if let Some(why) = *note.lock().unwrap() {
        eprintln!("searchctl: {why}");
    }
    if let Ok(notes) = deferred_notes.lock() {
        for line in notes.iter() {
            eprintln!("{line}");
        }
    }
    Ok(code)
}

/// Print selected paths one per line, dropping and counting paths containing line breaks.
fn print_selection(records: &[Vec<u8>]) {
    use std::io::Write;
    let dropped = records
        .iter()
        .filter(|record| !rgy_pick::carries_line(record))
        .count();
    if dropped > 0 {
        eprintln!("searchctl: {}", rgy_pick::uncarryable_paths(dropped));
    }
    let mut out = std::io::stdout();
    for record in records {
        if !rgy_pick::carries_line(record) {
            continue;
        }
        let _ = out.write_all(record);
        let _ = out.write_all(b"\n");
    }
    let _ = out.flush();
}

/// Query the running daemon using the same output formats as the local path.
/// Never falls back to a local index, because the daemon searches its own tree, not `--root`.
fn run_daemon(opts: &Opts, query: &str) -> Result<(), String> {
    if opts.count {
        return Err(
            "--count cannot be answered by the daemon: its answer stops at the limit".to_string(),
        );
    }
    let endpoint = rgy_proto::endpoint::Endpoint::registered()
        .ok_or_else(|| "this machine has no registered daemon to ask".to_string())?;
    let mut client = rgy_proto::Client::connect(&endpoint)
        .map_err(|e| format!("the daemon at {} did not answer: {e}", endpoint.describe()))?;
    rgy_engine::errln!("searchctl: asking the running daemon (its own tree, not --root)");

    // Parse locally only to choose content vs name route; warnings come from the daemon response.
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    let alts = Alternatives::parse(query, &home)?;
    let content = alts.alts.iter().any(|a| a.grep.is_some());

    if content {
        let outcome = match client.grep_with_options(
            query,
            opts.limit,
            opts.multiline,
            opts.multiline_dotall,
        ) {
            Ok(o) => o,
            Err(e) => {
                // Daemon-reported errors exit 1; transport/protocol failures return Err (exit 2).
                if rgy_proto::client::is_the_daemon_saying_no(&e) {
                    rgy_engine::errln!("searchctl: {e}");
                    std::process::exit(1);
                }
                return Err(e.to_string());
            }
        };
        for w in &outcome.warnings {
            rgy_engine::errln!("warning: {w}");
        }
        let max_per_file = match opts.max_count {
            Some(0) => usize::MAX,
            Some(n) => n,
            None => usize::MAX,
        };
        let max_cols = opts.max_columns.unwrap_or(0);
        let (printed, omitted_lines, cut_files) = daemon_content_lines_with_caps(
            &outcome.files,
            opts.limit,
            max_per_file,
            max_cols,
            opts.json,
        );
        print_lines(&printed.lines);
        if printed.dropped > 0 {
            eprintln!(
                "searchctl: {}",
                rgy_pick::uncarryable_paths(printed.dropped)
            );
        }
        if omitted_lines > 0 && max_per_file < usize::MAX {
            rgy_engine::errln!(
                "searchctl: {} in {} (--max-count {max_per_file})",
                rgy_engine::counted(omitted_lines, "{} more match", "{} more matches"),
                rgy_engine::counted(cut_files, "{} listed file", "{} listed files")
            );
        }
        if let Some(why) = outcome.partial() {
            eprintln!("searchctl: {why}");
        }
        // Print per-file skip reasons alongside the partial-scan summary.
        for reason in outcome.skip_reasons() {
            eprintln!("searchctl: {reason}");
        }
        if opts.explain {
            rgy_engine::errln!(
                "searchctl: the running daemon answered the content layer in {} us",
                outcome.took_us
            );
        }
        if printed.found == 0 {
            std::process::exit(1);
        }
        return Ok(());
    }

    let outcome = match client.search(query, opts.limit) {
        Ok(o) => o,
        Err(e) => {
            // Daemon-reported errors exit 1; transport/protocol failures return Err (exit 2).
            if rgy_proto::client::is_the_daemon_saying_no(&e) {
                rgy_engine::errln!("searchctl: {e}");
                std::process::exit(1);
            }
            return Err(e.to_string());
        }
    };
    for w in &outcome.warnings {
        rgy_engine::errln!("warning: {w}");
    }
    let printed = daemon_name_lines(&outcome.hits, opts.json);
    print_lines(&printed.lines);
    if printed.dropped > 0 {
        eprintln!(
            "searchctl: {}",
            rgy_pick::uncarryable_paths(printed.dropped)
        );
    }
    if let Some(why) = daemon_name_note(&outcome) {
        eprintln!("searchctl: {why}");
    }
    if opts.explain {
        rgy_engine::errln!(
            "searchctl: the running daemon answered the name layer in {} us with {} hit(s); the daemon does not report its plan",
            outcome.took_us,
            outcome.hits.len()
        );
    }
    if printed.found == 0 {
        std::process::exit(1);
    }
    Ok(())
}

/// Formatted output lines plus total matches found and paths dropped for embedded newlines.
#[derive(Debug)]
struct Printed {
    lines: Vec<String>,
    found: usize,
    dropped: usize,
}

/// Format daemon name hits as plain paths or JSON objects (omitting empty match spans).
fn daemon_name_lines(hits: &[rgy_proto::Hit], json: bool) -> Printed {
    let mut printed = Printed {
        lines: Vec::new(),
        found: hits.len(),
        dropped: 0,
    };
    for hit in hits {
        let path = &hit.path;
        if json {
            let esc = rgy_proto::escape_json_string(path);
            let matched = (!hit.span.is_empty()).then(|| {
                hit.span
                    .iter()
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            });
            let folder = folder_field(hit.folder);
            printed.lines.push(match matched {
                Some(m) => format!(
                    "{{\"path\":\"{esc}\",\"score\":{},\"match\":[{m}]{folder}}}",
                    hit.score
                ),
                None => format!("{{\"path\":\"{esc}\",\"score\":{}{folder}}}", hit.score),
            });
        } else if rgy_pick::carries_line(path.as_bytes()) {
            printed.lines.push(marked(path, hit.folder));
        } else {
            printed.dropped += 1;
        }
    }
    printed
}

/// Format a content match (single- or multi-line) as JSON or rg-style lines.
fn push_formatted_content_hit(
    path: &str,
    ln: usize,
    text: &str,
    json: bool,
    out: &mut Vec<String>,
) {
    if json {
        let esc = rgy_proto::escape_json_string;
        let extra = text.bytes().filter(|&b| b == b'\n').count();
        if extra > 0 {
            out.push(format!(
                "{{\"path\":\"{}\",\"line\":{ln},\"end_line\":{},\"text\":\"{}\"}}",
                esc(path),
                ln + extra,
                esc(text)
            ));
        } else {
            out.push(format!(
                "{{\"path\":\"{}\",\"line\":{ln},\"text\":\"{}\"}}",
                esc(path),
                esc(text)
            ));
        }
    } else {
        for (offset, subline) in text.split('\n').enumerate() {
            out.push(format!("{path}:{}:{subline}", ln + offset));
        }
    }
}

/// Format daemon content hits as `path:line:text` or JSON, dropping uncarryable plain paths.
#[cfg(test)]
fn daemon_content_lines(files: &[rgy_proto::GrepFile], limit: usize, json: bool) -> Printed {
    daemon_content_lines_with_caps(files, limit, usize::MAX, 0, json).0
}

/// Format daemon content hits honoring `limit`, `max_per_file`, and UTF-8-safe `max_columns`.
fn daemon_content_lines_with_caps(
    files: &[rgy_proto::GrepFile],
    limit: usize,
    max_per_file: usize,
    max_columns: usize,
    json: bool,
) -> (Printed, usize, usize) {
    let mut printed = Printed {
        lines: Vec::new(),
        found: 0,
        dropped: 0,
    };
    let mut omitted_by_max = 0usize;
    let mut cut_files = 0usize;
    'files: for file in files {
        let path = rgy_engine::console::spell(file.path.as_bytes());
        let mut in_file = 0usize;
        let mut file_cut = false;
        for (ln, text) in &file.lines {
            if printed.found >= limit {
                break 'files;
            }
            if in_file >= max_per_file {
                omitted_by_max += 1;
                file_cut = true;
                continue;
            }
            in_file += 1;
            printed.found += 1;
            let disp = content::truncate_utf8_display(text, max_columns);
            if json || rgy_pick::carries_line(path.as_bytes()) {
                push_formatted_content_hit(&path, *ln, &disp, json, &mut printed.lines);
            } else {
                printed.dropped += 1;
            }
        }
        if file_cut {
            cut_files += 1;
        }
    }
    (printed, omitted_by_max, cut_files)
}

/// Format a byte limit for human-readable omission diagnostics on stderr.
fn format_byte_size(bytes: u64) -> String {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    const KIB: u64 = 1 << 10;
    if bytes >= GIB && bytes.is_multiple_of(GIB) {
        format!("{} GiB", bytes / GIB)
    } else if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else if bytes >= KIB && bytes.is_multiple_of(KIB) {
        format!("{} KiB", bytes / KIB)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

/// Resolve the content file-size cap: explicit `--max-filesize` wins (`0` = unlimited),
/// else an explicit `size:` upper bound in the query above 1 MiB, else `content::MAX_FILE`.
fn effective_max_file_size(flag: Option<u64>, q: &rgy_name_core::name_query::Query) -> u64 {
    if let Some(sz) = flag {
        return sz;
    }
    if q.size_set && q.size.1 > content::MAX_FILE {
        return if q.size.1 == u64::MAX { 0 } else { q.size.1 };
    }
    content::MAX_FILE
}

/// Write lines via `rgy_engine::outln!` for UTF-16 fallback on non-UTF-8 consoles.
fn print_lines(lines: &[String]) {
    for line in lines {
        rgy_engine::outln!("{line}");
    }
}

/// Stream or count content-search matches across all alternatives without
/// silent 800-file / 1 MiB caps, enforcing `--max-count` per file across
/// alternatives, deduplicating omissions, and bounding peak memory to one batch.
fn search_content(opts: &Opts, alts: &Alternatives, live: &Live) -> Result<(), String> {
    let root = opts.root.as_bytes();
    let limit = opts.limit;
    let json = opts.json;
    let content_alts = alts.alts.iter().filter(|a| a.grep.is_some()).count();
    let multi_alt = content_alts > 1;
    let adapter = rgy_adapters::Adapters;

    if opts.count {
        let mut n = 0usize;
        let mut seen_hits: HashSet<(Vec<u8>, usize)> = HashSet::new();
        let mut oversized = 0usize;
        let mut seen_oversized: HashSet<Vec<u8>> = HashSet::new();
        let mut oversized_cap = content::MAX_FILE;
        let mut unreadable = 0usize;
        let mut seen_unread: HashSet<Vec<u8>> = HashSet::new();
        let mut lost: Option<String> = None;

        for alt in &alts.alts {
            let Some(pat) = &alt.grep else { continue };
            let mut g = match Grep::new_with_options(
                pat,
                alt.grep_mode,
                opts.multiline || alt.multiline || opts.multiline_dotall || alt.dot_all,
                opts.multiline_dotall || alt.dot_all,
            ) {
                Ok(g) => g,
                Err(e) => {
                    rgy_engine::errln!("warning: {e}");
                    continue;
                }
            };
            g.max_per_file = usize::MAX;
            g.max_file_size = effective_max_file_size(opts.max_filesize, alt);
            g.collect_mode = if multi_alt {
                content::CollectMode::LineNumbersOnly
            } else {
                content::CollectMode::CountOnly
            };
            g.budget = None;

            let scanned = content::scan_all_paths_ex(
                root,
                live,
                alt.clone_for_scan(),
                g.max_file_size,
                multi_alt,
            );
            if opts.explain {
                let cap = if g.max_file_size == 0 {
                    "unlimited".to_string()
                } else {
                    format_byte_size(g.max_file_size)
                };
                rgy_engine::errln!(
                    "plan: content count over {} ({} over {cap}, max-filesize={cap})",
                    rgy_engine::counted(scanned.paths.len(), "{} candidate", "{} candidates"),
                    scanned.oversized
                );
            }
            if scanned.oversized > 0 {
                oversized_cap = g.max_file_size;
                if multi_alt {
                    seen_oversized.extend(scanned.oversized_paths);
                } else {
                    oversized += scanned.oversized;
                }
            }

            let res = content::verify_paths_with(&g, &scanned.paths, usize::MAX, Some(&adapter));
            if let Some(why) = &res.error {
                lost = Some(why.clone());
            }
            if res.oversized > 0 {
                oversized_cap = g.max_file_size;
                if multi_alt {
                    seen_oversized.extend(res.oversized_paths);
                } else {
                    oversized += res.oversized;
                }
            }
            if multi_alt {
                seen_unread.extend(res.skipped.into_iter().map(|s| s.path));
                for f in res.files {
                    for (ln, _) in f.lines {
                        seen_hits.insert((f.path.clone(), ln));
                    }
                }
            } else {
                unreadable += res.skipped.len();
                n += res.total_matches;
            }
        }
        if multi_alt {
            n = seen_hits.len();
            oversized = seen_oversized.len();
            unreadable = seen_unread.len();
        }
        if oversized > 0 && oversized_cap > 0 {
            rgy_engine::errln!(
                "searchctl: {} over {} not read (--max-filesize)",
                rgy_engine::counted(oversized, "{} file", "{} files"),
                format_byte_size(oversized_cap)
            );
        }
        if unreadable > 0 {
            rgy_engine::errln!(
                "searchctl: {} could not be read",
                rgy_engine::counted(unreadable, "{} file", "{} files")
            );
        }
        if let Some(why) = lost {
            eprintln!("searchctl: {why}");
            std::process::exit(1);
        }
        if n == 0 {
            std::process::exit(1);
        }
        if json {
            rgy_engine::outln!("{{\"count\":{n}}}");
        } else {
            rgy_engine::outln!("{n}");
        }
        return Ok(());
    }

    let effective_max_count = match opts.max_count {
        Some(0) => usize::MAX,
        Some(n) => n,
        None => 5,
    };
    let effective_max_columns = opts.max_columns.unwrap_or(content::DEFAULT_MAX_COLUMNS);

    let mut shown = 0usize;
    let mut dropped = 0usize;
    let mut limit_stopped = false;
    let mut unread_candidates = 0usize;
    let mut omitted_by_limit = 0usize;
    let mut omitted_by_max_count = 0usize;
    let mut cut_files: HashSet<Vec<u8>> = HashSet::new();
    let mut per_file_shown: HashMap<Vec<u8>, usize> = HashMap::new();
    let mut seen_emitted: HashSet<(Vec<u8>, usize, String)> = HashSet::new();
    let mut oversized = 0usize;
    let mut seen_oversized: HashSet<Vec<u8>> = HashSet::new();
    let mut oversized_cap = content::MAX_FILE;
    let mut unreadable = 0usize;
    let mut seen_unread: HashSet<Vec<u8>> = HashSet::new();
    let mut lost: Option<String> = None;

    for alt in &alts.alts {
        let Some(pat) = &alt.grep else { continue };
        let mut g = match Grep::new_with_options(
            pat,
            alt.grep_mode,
            opts.multiline || alt.multiline || opts.multiline_dotall || alt.dot_all,
            opts.multiline_dotall || alt.dot_all,
        ) {
            Ok(g) => g,
            Err(e) => {
                rgy_engine::errln!("warning: {e}");
                continue;
            }
        };
        g.budget = None;
        g.max_per_file = effective_max_count;
        g.max_file_size = effective_max_file_size(opts.max_filesize, alt);
        g.max_columns = effective_max_columns;
        g.count_omitted = effective_max_count < usize::MAX;

        let scanned = content::scan_all_paths_ex(
            root,
            live,
            alt.clone_for_scan(),
            g.max_file_size,
            multi_alt,
        );
        if opts.explain {
            let cap = if g.max_file_size == 0 {
                "unlimited".to_string()
            } else {
                format_byte_size(g.max_file_size)
            };
            let mc = if effective_max_count == usize::MAX {
                "unlimited".to_string()
            } else {
                effective_max_count.to_string()
            };
            rgy_engine::errln!(
                "plan: content search over {} ({} over {cap}, max-filesize={cap}, max-count={mc}, max-columns={effective_max_columns})",
                rgy_engine::counted(scanned.paths.len(), "{} candidate", "{} candidates"),
                scanned.oversized
            );
        }
        if scanned.oversized > 0 {
            oversized_cap = g.max_file_size;
            if multi_alt {
                seen_oversized.extend(scanned.oversized_paths);
            } else {
                oversized += scanned.oversized;
            }
        }
        if shown >= limit {
            if !scanned.paths.is_empty() {
                limit_stopped = true;
                unread_candidates += scanned.paths.len();
            }
            continue;
        }

        // Stream adaptive batches (small first batch for fast early stop & TTFB,
        // ramping up to 512 files for rare queries) so RAM stays strictly bounded.
        let mut at = 0usize;
        let mut batch_size = limit.clamp(16, 64);
        while at < scanned.paths.len() {
            let remaining = limit.saturating_sub(shown);
            if remaining == 0 {
                limit_stopped = true;
                unread_candidates += scanned.paths.len() - at;
                break;
            }
            let end = (at + batch_size).min(scanned.paths.len());
            let batch = &scanned.paths[at..end];
            // On multi-alt queries, duplicate lines or per-file allowances can filter
            // matches returned by a batch; leave the batch match cap uncapped so a
            // filtered duplicate cannot prematurely stop before `limit` unique hits.
            g.max_total_matches = (!multi_alt).then_some(remaining);
            let batch_file_limit = if multi_alt { usize::MAX } else { remaining };
            let res = content::verify_paths_with(&g, batch, batch_file_limit, Some(&adapter));
            if let Some(why) = &res.error {
                lost = Some(why.clone());
            }
            if res.oversized > 0 {
                oversized_cap = g.max_file_size;
                if multi_alt {
                    seen_oversized.extend(res.oversized_paths);
                } else {
                    oversized += res.oversized;
                }
            }
            if multi_alt {
                seen_unread.extend(res.skipped.into_iter().map(|s| s.path));
            } else {
                unreadable += res.skipped.len();
            }

            let mut formatted = Vec::new();
            for f in res.files {
                let already = per_file_shown.get(&f.path).copied().unwrap_or(0);
                let per_file_room = effective_max_count.saturating_sub(already);
                let mut eligible = Vec::with_capacity(f.lines.len());
                let mut dupes = 0usize;
                for (ln, text) in f.lines {
                    if multi_alt
                        && already > 0
                        && seen_emitted.contains(&(f.path.clone(), ln, text.clone()))
                    {
                        dupes += 1;
                        continue;
                    }
                    eligible.push((ln, text));
                }
                let eligible_total = f.match_count.saturating_sub(dupes);
                let limit_room = limit.saturating_sub(shown);
                let take = eligible.len().min(per_file_room).min(limit_room);

                if take > 0 {
                    let path_str = rgy_engine::console::spell(&f.path);
                    let carryable = json || rgy_pick::carries_line(path_str.as_bytes());
                    for (ln, text) in eligible.into_iter().take(take) {
                        if multi_alt {
                            seen_emitted.insert((f.path.clone(), ln, text.clone()));
                        }
                        if carryable {
                            push_formatted_content_hit(&path_str, ln, &text, json, &mut formatted);
                        } else {
                            dropped += 1;
                        }
                    }
                    shown += take;
                    *per_file_shown.entry(f.path.clone()).or_insert(0) += take;
                }

                let not_printed = eligible_total.saturating_sub(take);
                if not_printed > 0 {
                    let allowed_here = eligible_total.min(per_file_room);
                    let cut_by_limit = allowed_here.saturating_sub(take);
                    let cut_by_max = eligible_total.saturating_sub(allowed_here);
                    if cut_by_limit > 0 {
                        limit_stopped = true;
                        omitted_by_limit += cut_by_limit;
                    }
                    if cut_by_max > 0 && effective_max_count < usize::MAX {
                        omitted_by_max_count += cut_by_max;
                        cut_files.insert(f.path);
                    }
                }
            }
            if !formatted.is_empty() {
                print_lines(&formatted);
            }

            if (!multi_alt && res.limit_reached) || shown >= limit {
                limit_stopped = true;
                unread_candidates += res.unread_candidates + (scanned.paths.len() - end);
                break;
            }
            at = end;
            batch_size = batch_size.saturating_mul(4).min(512);
        }
    }

    if multi_alt {
        oversized = seen_oversized.len();
        unreadable = seen_unread.len();
    }
    if dropped > 0 {
        eprintln!("searchctl: {}", rgy_pick::uncarryable_paths(dropped));
    }
    if limit_stopped {
        if unread_candidates > 0 {
            rgy_engine::errln!(
                "searchctl: stopped at --limit {limit} ({} not read)",
                rgy_engine::counted(unread_candidates, "{} candidate file", "{} candidate files")
            );
        } else if omitted_by_limit > 0 {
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
    if oversized > 0 && oversized_cap > 0 {
        rgy_engine::errln!(
            "searchctl: {} over {} not read (--max-filesize)",
            rgy_engine::counted(oversized, "{} file", "{} files"),
            format_byte_size(oversized_cap)
        );
    }
    if unreadable > 0 {
        rgy_engine::errln!(
            "searchctl: {} could not be read",
            rgy_engine::counted(unreadable, "{} file", "{} files")
        );
    }
    if let Some(why) = lost {
        eprintln!("searchctl: {why}");
        std::process::exit(1);
    }
    if shown == 0 {
        std::process::exit(1);
    }
    Ok(())
}

fn run(opts: &Opts, query: &str) -> Result<(), String> {
    // Runs before index loading since the daemon may already serve the list.
    if opts.pick {
        let code = run_pick(opts, query)?;
        std::process::exit(code);
    }
    // Never falls back to `--root` because the daemon searches its own tree.
    if opts.daemon {
        return run_daemon(opts, query);
    }
    let root = &opts.root;
    let limit = opts.limit;
    let json = opts.json;
    let count = opts.count;

    // Merged query syntax: `|` alternatives, fail-closed filters.
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    let alts = Alternatives::parse(query, &home)?;
    for w in &alts.warnings {
        rgy_engine::errln!("warning: {w}");
    }

    let needs_direct_tv_bypass = opts.multiline
        || opts.multiline_dotall
        || alts.alts.iter().any(|a| {
            a.multiline
                || a.dot_all
                || matches!(
                    a.grep_mode,
                    rgy_name_core::name_query::GrepMode::Fuzzy
                        | rgy_name_core::name_query::GrepMode::JsonPath
                        | rgy_name_core::name_query::GrepMode::Fact
                )
        });
    if let Some(dir) = opts.tv_dir.as_deref()
        && !needs_direct_tv_bypass
        && alts.alts.iter().any(|a| a.grep.is_some())
    {
        return tv_cmd::run_tv_content_query(
            std::path::Path::new(dir),
            &alts,
            limit,
            opts.max_count,
            opts.max_columns,
            count,
            json,
            opts.explain,
        );
    }

    let idx = obtain_index(opts, &alts)?;
    let live = Live::with_root(idx, root.as_bytes());
    let searcher = Searcher { live: &live };

    // Content search (`grep:`/`regex:`/`sym:`/`fuzzy:`/`jpath:`/`fact:`): name filters narrow candidates for rgx.
    if alts.alts.iter().any(|a| a.grep.is_some()) {
        return search_content(opts, &alts, searcher.live);
    }

    // `--explain`: report chosen execution plan and rejected attempts on stderr.
    if opts.explain {
        let features = rgy_core::query::classify(query.as_bytes());
        let state = rgy_core::query::IndexState::FRESH;
        let plan = match opts.mode.as_retrieval() {
            Some(forced) => rgy_core::query::plan(query.as_bytes(), state, Some(forced)),
            None => rgy_core::query::plan(query.as_bytes(), state, None),
        };
        rgy_engine::errln!(
            "plan\tclass={:?}\tsignals=0x{:02x}\tmode={:?}\texact={} bm25={} dense={} rrf_k={} rerank={}{}",
            features.class,
            features.signals,
            plan.mode,
            plan.exact_cap,
            plan.bm25_k,
            plan.dense_k,
            plan.rrf_k,
            plan.rerank_top,
            if plan.degraded { "\tDEGRADED" } else { "" }
        );
        let mut summary = Vec::new();
        let mut all: Vec<Hit> = Vec::new();
        for alt in &alts.alts {
            let hits = searcher.search_uncapped(alt);
            let n = hits.len();
            all.extend(hits);
            let label = if alt.tokens.is_empty() {
                "(filters only)".to_string()
            } else {
                alt.tokens
                    .iter()
                    .map(|t| {
                        format!(
                            "{}{}",
                            if t.negate { "!" } else { "" },
                            String::from_utf8_lossy(&t.text)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let rejected = Searcher::rejected_attempts();
            let plan = Searcher::last_plan()
                .map(|p| p.to_string())
                .unwrap_or_else(|| "none".into());
            summary.push(format!(
                "{label}\t{} matches\tplan={plan}{}",
                n,
                if rejected.is_empty() {
                    String::new()
                } else {
                    format!("\trejected-after: {}", rejected.join(","))
                }
            ));
        }
        // Deduplicate across alternatives via `merge_hits` so total matches printed hits.
        let total = merge_hits(all, usize::MAX).len();
        // Keep `"N matches"` wording for ripgrep `--stats` compatibility.
        let entries = rgy_engine::counted(searcher.live.base.n, "{} entry", "{} entries");
        rgy_engine::errln!("searchctl: {entries} indexed, {total} matches");
        for line in &summary {
            rgy_engine::errln!("searchctl: {line}");
        }
    }

    // Count deduplicated hits across alternatives without ranking or path formatting.
    if count {
        let n = searcher.count_alternatives(&alts.alts);
        if n == 0 {
            std::process::exit(1);
        }
        if json {
            rgy_engine::outln!("{{\"count\":{n}}}");
        } else {
            rgy_engine::outln!("{n}");
        }
        return Ok(());
    }

    // `Searcher` deduplicates live entries (which share `u32::MAX` as `Hit::idx`).
    let hits = searcher.search_alternatives(&alts.alts, limit);

    let mut out = Vec::new();
    let root_disp = root.trim_end_matches(['/', '\\']);
    let mut dropped = 0usize;
    for h in &hits {
        let rel = hit_rel(&searcher, h, &mut out);
        let path = hit_path(&rel, root_disp);
        let is_dir = is_folder(searcher.live, h);
        let folder = folder_field(is_dir);
        if json {
            let esc = rgy_proto::escape_json_string(&path);
            // Omit match span when multiple alternatives could have produced the hit.
            let matched = match alts.alts.as_slice() {
                [one] => {
                    let name = rel.rsplit(['/', '\\']).next().unwrap_or(&rel);
                    let chars =
                        rgy_name_core::name_query::matched_chars(name.as_bytes(), &one.tokens);
                    (!chars.is_empty()).then(|| {
                        chars
                            .iter()
                            .map(|c| c.to_string())
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                }
                _ => None,
            };
            match matched {
                Some(m) => rgy_engine::outln!(
                    "{{\"path\":\"{esc}\",\"score\":{},\"match\":[{m}]{folder}}}",
                    h.score()
                ),
                None => {
                    rgy_engine::outln!("{{\"path\":\"{esc}\",\"score\":{}{folder}}}", h.score())
                }
            }
        } else if rgy_pick::carries_line(path.as_bytes()) {
            rgy_engine::outln!("{}", marked(&path, is_dir));
        } else {
            dropped += 1;
        }
        out.clear();
    }
    if dropped > 0 {
        eprintln!("searchctl: {}", rgy_pick::uncarryable_paths(dropped));
    }
    if let Some(why) = local_name_note(hits.len(), limit) {
        eprintln!("searchctl: {why}");
    }
    if hits.is_empty() {
        // rg convention: 0 = matches, 1 = none, 2 = error.
        std::process::exit(1);
    }
    Ok(())
}

/// Age of `idx` in seconds since `idx.synced_at`.
fn age_of(idx: &Index) -> u64 {
    (now_secs() as u64).saturating_sub(idx.synced_at as u64)
}

pub(crate) fn now_secs() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_help_names_the_picker_flags() {
        let text = rgy_cli::usage();
        for needle in ["--pick", "--fzf-binary", "--fzf-arg"] {
            assert!(text.contains(needle), "the help needs `{needle}`: {text}");
        }
    }

    #[test]
    fn the_help_offers_only_the_pickers_that_can_read_the_list() {
        let text = rgy_cli::usage();
        assert!(text.contains("the first of fzf or sk on PATH"), "{text}");
        assert!(!text.contains("peco, fz on PATH"), "{text}");
    }

    #[test]
    fn the_help_says_what_a_named_picker_gets() {
        let text = rgy_cli::usage();
        assert!(text.contains("one path per line"), "{text}");
    }

    #[test]
    fn the_daemon_names_are_printed_the_way_the_local_names_are() {
        let hits = vec![rgy_proto::Hit::new("C:/a/hello.txt".into(), 12)];
        let printed = daemon_name_lines(&hits, false);
        assert_eq!(printed.lines, vec!["C:/a/hello.txt".to_string()]);
        assert_eq!(printed.found, 1);
        assert_eq!(printed.dropped, 0);

        let printed = daemon_name_lines(&hits, true);
        assert_eq!(
            printed.lines,
            vec![r#"{"path":"C:/a/hello.txt","score":12}"#.to_string()]
        );
    }

    #[test]
    fn a_folder_is_printed_as_a_folder() {
        let hits = vec![
            rgy_proto::Hit::new("C:/a/docs".into(), 12).with_folder(true),
            rgy_proto::Hit::new("C:/a/notes.txt".into(), 9),
        ];
        let printed = daemon_name_lines(&hits, false);
        assert_eq!(
            printed.lines,
            vec![
                format!("C:/a/docs{}", std::path::MAIN_SEPARATOR),
                "C:/a/notes.txt".to_string(),
            ]
        );
    }

    #[test]
    fn the_json_says_which_hits_are_folders() {
        let hits = vec![
            rgy_proto::Hit::new("C:/a/docs".into(), 12).with_folder(true),
            rgy_proto::Hit::new("C:/a/notes.txt".into(), 9),
        ];
        let printed = daemon_name_lines(&hits, true);
        assert_eq!(
            printed.lines,
            vec![
                r#"{"path":"C:/a/docs","score":12,"folder":true}"#.to_string(),
                r#"{"path":"C:/a/notes.txt","score":9}"#.to_string(),
            ]
        );
    }

    #[test]
    fn the_daemon_json_carries_the_matched_characters() {
        let mut hit = rgy_proto::Hit::new("C:/a/hello.txt".into(), 12);
        hit.span = vec![0, 1, 2];
        let printed = daemon_name_lines(&[hit], true);
        assert_eq!(
            printed.lines,
            vec![r#"{"path":"C:/a/hello.txt","score":12,"match":[0,1,2]}"#.to_string()]
        );
    }

    #[test]
    fn a_path_that_cannot_be_one_line_is_left_out_and_counted() {
        let hits = vec![rgy_proto::Hit::new("C:/a/one\ntwo.txt".into(), 3)];
        let printed = daemon_name_lines(&hits, false);
        assert!(
            printed.lines.is_empty(),
            "the path is not one line: {printed:?}"
        );
        assert_eq!(printed.found, 1);
        assert_eq!(printed.dropped, 1);

        let printed = daemon_name_lines(&hits, true);
        assert_eq!(printed.dropped, 0);
        assert_eq!(printed.lines.len(), 1);
    }

    #[test]
    fn the_daemon_content_is_printed_as_path_line_text() {
        let files = vec![rgy_proto::GrepFile {
            path: "C:/a/notes.md".into(),
            lines: vec![(7, "the zebra".into())],
        }];
        let printed = daemon_content_lines(&files, 50, false);
        assert_eq!(printed.lines, vec!["C:/a/notes.md:7:the zebra".to_string()]);
        assert_eq!(printed.found, 1);
        assert_eq!(printed.dropped, 0);

        let printed = daemon_content_lines(&files, 50, true);
        assert_eq!(
            printed.lines,
            vec![r#"{"path":"C:/a/notes.md","line":7,"text":"the zebra"}"#.to_string()]
        );
    }

    #[test]
    fn daemon_content_lines_caps_total_matching_lines() {
        let single = vec![rgy_proto::GrepFile {
            path: "C:/a/multi.pdf".into(),
            lines: (1..=5).map(|i| (i, format!("needle line {i}"))).collect(),
        }];
        let printed = daemon_content_lines(&single, 2, false);
        assert_eq!(printed.lines.len(), 2);
        assert_eq!(printed.found, 2);

        let two_files = vec![
            rgy_proto::GrepFile {
                path: "C:/a/one.pdf".into(),
                lines: (1..=3).map(|i| (i, format!("needle a{i}"))).collect(),
            },
            rgy_proto::GrepFile {
                path: "C:/a/two.pdf".into(),
                lines: (1..=3).map(|i| (i, format!("needle b{i}"))).collect(),
            },
        ];
        let printed = daemon_content_lines(&two_files, 2, false);
        assert_eq!(printed.lines.len(), 2);
        assert_eq!(printed.found, 2);

        let zero = daemon_content_lines(&two_files, 0, false);
        assert!(zero.lines.is_empty());
        assert_eq!(zero.found, 0);
    }

    #[test]
    fn the_content_answer_counts_the_records_it_found() {
        let files = vec![rgy_proto::GrepFile {
            path: "C:/a/notes.md".into(),
            lines: Vec::new(),
        }];
        let printed = daemon_content_lines(&files, 50, false);
        assert_eq!(printed.found, 0);
        assert!(printed.lines.is_empty(), "{printed:?}");
    }

    #[test]
    fn multiline_hits_emit_all_spanned_lines_and_json_end_line() {
        let files = vec![rgy_proto::GrepFile {
            path: "C:/a/sample.rs".into(),
            lines: vec![(3, "fn alpha() {\n    beta()\n}".into())],
        }];
        let plain = daemon_content_lines(&files, 10, false);
        assert_eq!(plain.found, 1);
        assert_eq!(
            plain.lines,
            vec![
                "C:/a/sample.rs:3:fn alpha() {",
                "C:/a/sample.rs:4:    beta()",
                "C:/a/sample.rs:5:}",
            ]
        );

        let js = daemon_content_lines(&files, 10, true);
        assert_eq!(js.found, 1);
        assert_eq!(js.lines.len(), 1);
        assert!(js.lines[0].contains(r#""line":3"#), "{}", js.lines[0]);
        assert!(js.lines[0].contains(r#""end_line":5"#), "{}", js.lines[0]);
    }

    fn a_tree_with_a_folder_and_a_file() -> (Live, Vec<Hit>) {
        use rgy_discovery::walk::{KIND_FILE, Listing, NONE, RawEnt};
        let names = b"docsdocs.txt".to_vec();
        let ents = vec![
            RawEnt {
                name_off: 0,
                name_len: 4,
                kind: KIND_DIR,
                size: 0,
                mtime: 7,
                child: NONE,
            },
            RawEnt {
                name_off: 4,
                name_len: 8,
                kind: KIND_FILE,
                size: 3,
                mtime: 7,
                child: NONE,
            },
        ];
        let ls = vec![Listing { id: 0, names, ents }];
        let live = Live::with_root(Index::build(ls, 0, 1, b"/"), b"/");
        let searcher = Searcher { live: &live };
        let alts = Alternatives::parse("docs", "").expect("the query parses");
        let hits = searcher.search_alternatives(&alts.alts, 10);
        (live, hits)
    }

    #[test]
    fn the_index_says_which_hits_are_folders() {
        let (live, hits) = a_tree_with_a_folder_and_a_file();
        let folders = hits.iter().filter(|h| is_folder(&live, h)).count();
        let files = hits.iter().filter(|h| !is_folder(&live, h)).count();
        assert_eq!(folders, 1, "the folder is the folder");
        assert_eq!(files, 1, "the file is the file");
    }

    #[test]
    fn the_picker_is_handed_the_bare_path() {
        let (live, hits) = a_tree_with_a_folder_and_a_file();
        let searcher = Searcher { live: &live };
        let folder = hits
            .iter()
            .find(|h| is_folder(&live, h))
            .expect("the folder is a hit");
        let mut buf = Vec::new();
        let rel = hit_rel(&searcher, folder, &mut buf);
        let record = hit_path(&rel, ".");
        assert!(!record.ends_with(std::path::MAIN_SEPARATOR), "{record}");
        assert!(record.ends_with("docs"), "{record}");
        assert!(marked(&record, true).ends_with(std::path::MAIN_SEPARATOR));
    }

    #[test]
    fn the_daemon_name_answer_is_reported_as_cut_when_the_daemon_says_so() {
        let cut = rgy_proto::SearchOutcome {
            complete: false,
            ..Default::default()
        };
        assert_eq!(
            daemon_name_note(&cut),
            Some(rgy_proto::client::ANSWER_STOPS_AT_THE_LIMIT),
            "an answer the daemon says was cut is reported as cut"
        );
        assert_eq!(
            cut.partial().as_deref(),
            daemon_name_note(&cut),
            "the CLI says what the protocol's client says"
        );

        let whole = rgy_proto::SearchOutcome {
            complete: true,
            ..Default::default()
        };
        assert_eq!(
            daemon_name_note(&whole),
            None,
            "an answer the daemon says is whole is not reported"
        );
    }

    #[test]
    fn the_local_answer_is_reported_as_cut_when_it_reached_the_limit() {
        let (live, hits) = a_tree_with_a_folder_and_a_file();
        let searcher = Searcher { live: &live };
        let alts = Alternatives::parse("docs", "").expect("the query parses");
        assert_eq!(hits.len(), 2, "the tree has two entries that match");

        let cut = searcher.search_alternatives(&alts.alts, 1);
        assert_eq!(cut.len(), 1, "the answer is a page");
        assert_eq!(
            local_name_note(cut.len(), 1),
            Some(rgy_proto::client::ANSWER_STOPS_AT_THE_LIMIT),
            "an answer that reached the limit is reported as cut"
        );

        let whole = searcher.search_alternatives(&alts.alts, 10);
        assert_eq!(whole.len(), 2, "the answer is the whole list");
        assert_eq!(
            local_name_note(whole.len(), 10),
            None,
            "an answer under the limit is not reported as cut"
        );
    }

    #[test]
    fn the_two_routes_say_the_same_words() {
        let outcome = rgy_proto::SearchOutcome {
            complete: false,
            ..Default::default()
        };
        assert_eq!(
            daemon_name_note(&outcome),
            local_name_note(10, 10),
            "the daemon's answer and the command line's own answer say the same thing"
        );
        let whole = rgy_proto::SearchOutcome {
            complete: true,
            ..Default::default()
        };
        assert_eq!(
            daemon_name_note(&whole),
            local_name_note(9, 10),
            "and an answer under the limit is not reported by either"
        );
    }

    #[test]
    fn the_limit_is_clamped_to_the_protocol_cap() {
        assert_eq!(
            rgy_cli::clamp_limit(50),
            50,
            "a limit under the cap is the limit"
        );
        assert_eq!(
            rgy_cli::clamp_limit(rgy_proto::MAX_LIMIT),
            rgy_proto::MAX_LIMIT,
            "the cap is the cap"
        );
        assert_eq!(
            rgy_cli::clamp_limit(rgy_proto::MAX_LIMIT + 1),
            rgy_proto::MAX_LIMIT,
            "a limit over the cap is the cap"
        );
        assert_eq!(
            rgy_cli::clamp_limit(usize::MAX),
            rgy_proto::MAX_LIMIT,
            "a limit the flag cannot hold is the cap"
        );
    }

    static STARS_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn with_stars_file<T>(store: &std::path::Path, f: impl FnOnce() -> T) -> T {
        let _guard = STARS_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = std::env::var_os("RGY_STARS_FILE");
        unsafe { std::env::set_var("RGY_STARS_FILE", store) };
        let result = f();
        match previous {
            Some(value) => unsafe { std::env::set_var("RGY_STARS_FILE", value) },
            None => unsafe { std::env::remove_var("RGY_STARS_FILE") },
        }
        result
    }

    fn write_stars_store(store: &std::path::Path, paths: &[&std::path::Path]) {
        let mut body = String::from(
            "# rgy stars v1\n# the path is escaped: \\n, \\r, \\t and \\\\ are what a line cannot carry\n",
        );
        for path in paths {
            body.push_str(&path.to_string_lossy().replace('\\', "\\\\"));
            body.push('\n');
        }
        std::fs::write(store, body).expect("the star store is written");
    }

    /// Outside-root starred files are indexed once, kept across syncs, and removed when unstarred.
    #[test]
    fn a_starred_file_beside_the_root_is_indexed_once() {
        let base = std::env::temp_dir().join(format!(
            "rgy-searchctl-stars-sync-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        let elsewhere = base.join("elsewhere");
        let index = base.join("index");
        std::fs::create_dir_all(&root).expect("the root is made");
        std::fs::create_dir_all(&elsewhere).expect("the other folder is made");
        let starred = elsewhere.join("notes.txt");
        std::fs::write(&starred, "the zebra invoice\n").expect("the starred file is written");
        let store = base.join("stars.tsv");
        write_stars_store(&store, &[&starred]);

        let opts = rgy_cli::Opts {
            root: root.to_string_lossy().into_owned(),
            index: Some(index.to_string_lossy().into_owned()),
            json: true,
            // Reconcile and share both read the star store via the same coordinator.
            share: true,
            ..Default::default()
        };

        let (first, second) = with_stars_file(&store, || {
            (
                commands::run_sync_with(&opts, None),
                commands::run_sync_with(&opts, None),
            )
        });

        first.expect("the first sync runs");
        second.expect("the second sync runs");

        let kept = rgy_index::kept::load_kept(std::path::Path::new(&opts.index.clone().unwrap()))
            .expect("the sidecar is read");
        assert_eq!(kept.len(), 1, "the star is in the kept list: {kept:?}");
        assert_eq!(kept[0].0, starred.to_string_lossy(), "and it is the star");
        assert_ne!(kept[0].1, 0, "with the identity the change source gave it");

        // Second run must skip already-held stars without even statting them.
        let stars: Vec<String> = kept.iter().map(|(path, _)| path.clone()).collect();
        let still_indexed = rgy_index::kept::to_index(&stars, &kept, |_| {
            panic!("the second run must not even stat a star the index holds")
        });
        assert!(still_indexed.is_empty(), "{still_indexed:?}");

        let store_handle = rgy_store::store::Store::open_with_key(
            std::path::Path::new(&opts.index.clone().unwrap()),
            None,
        )
        .expect("the index opens");
        let manifest = store_handle
            .current_manifest()
            .expect("a generation was published");
        let body = commands::segment_payload(
            &store_handle,
            &manifest,
            rgy_core::format::SegmentKind::Document,
            commands::FILES_SEQ,
        );
        let records = rgy_core::format::decode_file_records(&body).expect("the records decode");
        assert!(
            records
                .iter()
                .any(|record| record.path == starred.to_string_lossy().as_bytes()),
            "the starred file is in the published index: {records:?}"
        );

        let chunks = commands::segment_payload(
            &store_handle,
            &manifest,
            rgy_core::format::SegmentKind::Chunk,
            0,
        );
        assert!(
            !chunks.is_empty(),
            "the starred file's chunks are in the published index"
        );

        // Unstarring removes the outside-root file on the next sync.
        std::fs::write(
            &store,
            "# rgy stars v1\n# the path is escaped: \\n, \\r, \\t and \\\\ are what a line cannot carry\n",
        )
        .expect("the star is taken away");
        let third = with_stars_file(&store, || commands::run_sync_with(&opts, None));
        third.expect("the third sync runs");
        assert!(
            rgy_index::kept::load_kept(std::path::Path::new(&opts.index.clone().unwrap()))
                .expect("the sidecar is read")
                .is_empty(),
            "the star that went away is not in the kept list"
        );
        let store_handle = rgy_store::store::Store::open_with_key(
            std::path::Path::new(&opts.index.clone().unwrap()),
            None,
        )
        .expect("the index opens");
        let manifest = store_handle
            .current_manifest()
            .expect("a generation was published");
        let body = commands::segment_payload(
            &store_handle,
            &manifest,
            rgy_core::format::SegmentKind::Document,
            commands::FILES_SEQ,
        );
        let records = rgy_core::format::decode_file_records(&body).expect("the records decode");
        assert!(
            !records
                .iter()
                .any(|record| record.path == starred.to_string_lossy().as_bytes()),
            "the file the star no longer names has left the index: {records:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unstarring_a_live_in_root_file_keeps_it_indexed() {
        let base = std::env::temp_dir().join(format!(
            "rgy-searchctl-unstar-inroot-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        let index = base.join("index");
        std::fs::create_dir_all(&root).expect("the root is made");
        let in_root = root.join("local.txt");
        std::fs::write(&in_root, "the kangaroo ledger\n").expect("the local file is written");
        let store = base.join("stars.tsv");
        write_stars_store(&store, &[&in_root]);

        let opts = rgy_cli::Opts {
            root: root.to_string_lossy().into_owned(),
            index: Some(index.to_string_lossy().into_owned()),
            json: true,
            ..Default::default()
        };
        with_stars_file(&store, || commands::run_sync_with(&opts, None))
            .expect("initial sync succeeds");

        write_stars_store(&store, &[]);
        with_stars_file(&store, || commands::run_sync_with(&opts, None))
            .expect("sync after unstarring succeeds");

        assert!(
            rgy_index::kept::load_kept(&index)
                .expect("the sidecar is read")
                .is_empty(),
            "the unstarred path leaves kept.tsv"
        );
        let store_handle =
            rgy_store::store::Store::open_with_key(&index, None).expect("the index opens");
        let manifest = store_handle
            .current_manifest()
            .expect("a generation was published");
        let body = commands::segment_payload(
            &store_handle,
            &manifest,
            rgy_core::format::SegmentKind::Document,
            commands::FILES_SEQ,
        );
        let records = rgy_core::format::decode_file_records(&body).expect("the records decode");
        let expected_path = in_root.to_string_lossy().replace('\\', "/");
        assert!(
            records.iter().any(|record| {
                String::from_utf8_lossy(&record.path).replace('\\', "/") == expected_path
            }),
            "the live file inside root must remain indexed after unstarring: {records:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn modifying_a_held_starred_file_outside_root_reextracts_its_text() {
        let base = std::env::temp_dir().join(format!(
            "rgy-searchctl-star-modify-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        let elsewhere = base.join("elsewhere");
        let index = base.join("index");
        std::fs::create_dir_all(&root).expect("the root is made");
        std::fs::create_dir_all(&elsewhere).expect("the other folder is made");
        let starred = elsewhere.join("notes.txt");
        std::fs::write(&starred, "alpha_original_token\n").expect("v1 written");
        let store = base.join("stars.tsv");
        write_stars_store(&store, &[&starred]);

        let opts = rgy_cli::Opts {
            root: root.to_string_lossy().into_owned(),
            index: Some(index.to_string_lossy().into_owned()),
            json: true,
            ..Default::default()
        };
        with_stars_file(&store, || commands::run_sync_with(&opts, None)).expect("v1 sync");

        // Change both bytes and byte length so metadata_signature changes reliably.
        std::fs::write(
            &starred,
            "beta_updated_starred_token with much longer content than before\n",
        )
        .expect("v2 written");
        with_stars_file(&store, || commands::run_sync_with(&opts, None)).expect("v2 sync");

        let session =
            crate::session::RetrievalSession::open(&opts).expect("the session opens after v2");
        let updated = session
            .answer("beta_updated_starred_token", 10)
            .expect("the query runs");
        assert!(
            !updated.is_empty(),
            "the modified outside-root starred file must be re-extracted"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_failed_starred_extraction_is_not_recorded_in_kept() {
        let base = std::env::temp_dir().join(format!(
            "rgy-searchctl-star-fail-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        let elsewhere = base.join("elsewhere");
        let failing = elsewhere.join("not_a_file_dir");
        let good = elsewhere.join("good.txt");
        let index = base.join("index");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::create_dir_all(&failing).expect("failing dir");
        std::fs::write(&good, "valid starred document\n").expect("good file");
        let store = base.join("stars.tsv");
        write_stars_store(&store, &[&failing, &good]);

        let opts = rgy_cli::Opts {
            root: root.to_string_lossy().into_owned(),
            index: Some(index.to_string_lossy().into_owned()),
            json: true,
            ..Default::default()
        };
        with_stars_file(&store, || commands::run_sync_with(&opts, None)).expect("sync runs");

        let kept = rgy_index::kept::load_kept(&index).expect("the sidecar is read");
        assert_eq!(kept.len(), 1, "only the succeeded file is kept: {kept:?}");
        assert_eq!(kept[0].0, good.to_string_lossy());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn local_model_spec_roundtrip_base_inheritance_and_validation() {
        let base = std::env::temp_dir().join(format!(
            "rgy-searchctl-local-model-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let export_dir = base.join("export");
        let index_dir = base.join("index");
        let model_dir = index_dir.join("models").join("pt_ft_v1");
        std::fs::create_dir_all(&export_dir).expect("export dir");
        std::fs::create_dir_all(&model_dir).expect("model dir");

        let weights = export_dir.join("model_int8.onnx");
        let vocab = export_dir.join("tokenizer.json");
        std::fs::write(&weights, b"not-a-real-onnx-payload").expect("write dummy weights");
        std::fs::write(&vocab, b"{}").expect("write dummy vocab");

        // Auto-detects tokenizer.json next to weights when --vocab is omitted.
        let detected_vocab =
            commands::resolve_local_vocab_path(&weights, None).expect("auto vocab");
        assert_eq!(detected_vocab, vocab);

        // Missing --dim without --base fails loudly.
        let no_dim_opts = rgy_cli::Opts::default();
        let err =
            commands::build_local_model_spec("custom/pt_ft_v1", &weights, &vocab, &no_dim_opts)
                .expect_err("dim is required without --base");
        assert!(err.contains("--dim"));

        // Mismatched --digest fails cleanly.
        let bad_digest_opts = rgy_cli::Opts {
            base_model: Some(String::from("intfloat/multilingual-e5-small")),
            digest: Some(String::from("0000")),
            ..Default::default()
        };
        assert!(
            commands::build_local_model_spec(
                "custom/pt_ft_v1",
                &weights,
                &vocab,
                &bad_digest_opts,
            )
            .is_err()
        );

        // Inheriting from --base + writing spec.json round-trips cleanly.
        let good_opts = rgy_cli::Opts {
            base_model: Some(String::from("intfloat/multilingual-e5-small")),
            languages: Some(String::from("pt,en")),
            ..Default::default()
        };
        let spec =
            commands::build_local_model_spec("custom/pt_ft_v1", &weights, &vocab, &good_opts)
                .expect("build spec with base");
        assert_eq!(spec.card.dim, 384);
        assert_eq!(spec.query_prefix, "query: ");
        assert_eq!(spec.passage_prefix, "passage: ");
        assert_eq!(spec.languages, vec!["pt", "en"]);
        assert_eq!(
            spec.tokenizer_kind,
            rgy_embed::registry::TokenizerKind::SentencePieceUnigram
        );

        commands::write_local_spec(&model_dir, &spec).expect("write spec.json");
        let loaded = commands::read_local_spec(&model_dir).expect("read spec.json");
        assert_eq!(loaded, spec);

        // Installed entry resolves local spec.json before registry lookup.
        let inst = rgy_cli::Installed {
            id: String::from("custom/pt_ft_v1"),
            dim: 384,
            digest: spec.card.sha256.clone(),
            path: model_dir.to_string_lossy().into_owned(),
        };
        assert_eq!(commands::resolve_installed_spec(&inst), Some(spec.clone()));

        // Local install without --yes prints scope without requiring --allow-network.
        let consent_opts = rgy_cli::Opts {
            index: Some(index_dir.to_string_lossy().into_owned()),
            file: Some(weights.to_string_lossy().into_owned()),
            base_model: Some(String::from("intfloat/multilingual-e5-small")),
            ..Default::default()
        };
        commands::run_model_install("custom/pt_ft_v1", false, false, &consent_opts)
            .expect("consent prompt succeeds offline");

        // With --yes on invalid ONNX bytes, NativeOnnxBackend rejects before altering models.txt.
        let err = commands::run_model_install("custom/pt_ft_v1", true, false, &consent_opts)
            .expect_err("corrupt onnx must fail");
        assert!(err.contains("cannot load local ONNX"));
        assert!(commands::read_models(&consent_opts).list().is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn daemon_content_lines_with_caps_enforces_max_count_and_utf8_columns() {
        let files = vec![rgy_proto::GrepFile {
            path: "C:/a/doc.txt".into(),
            lines: vec![
                (1, "🦀🦀🦀🦀_end".into()),
                (2, "second".into()),
                (3, "third".into()),
                (4, "fourth".into()),
            ],
        }];
        // 🦀 is 4 bytes; max_columns=10 must snap back to 8 bytes (2 crabs) + ellipsis without U+FFFD.
        let (printed, omitted, cut_files) =
            daemon_content_lines_with_caps(&files, 50, 2, 10, false);
        assert_eq!(printed.found, 2);
        assert_eq!(omitted, 2);
        assert_eq!(cut_files, 1);
        assert_eq!(printed.lines[0], "C:/a/doc.txt:1:🦀🦀…");
        assert_eq!(printed.lines[1], "C:/a/doc.txt:2:second");
    }
}
