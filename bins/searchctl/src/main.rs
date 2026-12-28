// SPDX-License-Identifier: AGPL-3.0-only

//! `searchctl` — name- and content-search CLI over the v2 name index.
//!
//! With `--index`, the index is mmap-reused and expires after 30 minutes unless
//! `--max-age` or `--reindex` is given; a sidecar pins the root (`rgy_name_core::persist`).
//! Exit codes: 0 = matches, 1 = no matches, 2 = error, 3 = structured/retrieval failure.
//! Parse warnings go to stderr as `warning:` lines and affected alternatives fail closed.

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
use rgy_name_core::name_query::{Alternatives, Hit, Searcher, merge_hits};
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
    max_per_file: usize,
    omitted: rgy_cli::OmittedTo,
    max_file: u64,
    max_files: usize,
    max_matches: usize,
    max_columns: usize,
    from: Option<rgy_cli::Cursor>,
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
    let mut shared = opts.clone();
    load_conf(shared.index.as_deref()).apply(&mut shared);
    let shared = shared;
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

/// The defaults in `searchctl.conf`, which lives beside the index in use.
fn load_conf(index: Option<&str>) -> rgy_cli::Conf {
    let index = match index {
        Some(p) => std::path::PathBuf::from(rgy_engine::paths::expand_home(p)),
        None => persist::default_index_path(std::path::Path::new(".")),
    };
    let path = index.with_file_name("searchctl.conf");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return rgy_cli::Conf::default(),
        Err(e) => {
            rgy_engine::errln!("warning: {}: {e}", path.display());
            return rgy_cli::Conf::default();
        }
    };
    let (conf, problems) = rgy_cli::Conf::parse(&text);
    for problem in problems {
        rgy_engine::errln!("warning: {}: {problem}", path.display());
    }
    conf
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
        max_per_file: shared.max_per_file.unwrap_or(5),
        omitted: shared.omitted.unwrap_or_default(),
        max_file: shared.max_file_size.unwrap_or(content::MAX_FILE),
        max_files: shared.max_files.unwrap_or(1000).max(1),
        max_matches: shared.max_matches.unwrap_or(10_000).max(1),
        max_columns: shared.max_columns.unwrap_or(200).max(1),
        from: shared.from,
    };
    if let Err(e) = run(&opts, query) {
        rgy_engine::errln!("searchctl: {e}");
        std::process::exit(2);
    }
}

/// Load a valid cached index or rebuild and save it, reporting which happened on stderr.
fn obtain_index(opts: &Opts) -> Result<Index, String> {
    // Scope Ctrl-C cancellation to the build so query-time interrupts still terminate.
    let cancel = interrupt::cancel_on_interrupt();
    let root_path = std::path::PathBuf::from(&opts.root);
    let index_path = match &opts.index {
        Some(p) => std::path::PathBuf::from(p),
        None => persist::default_index_path(&root_path),
    };

    if !opts.reindex {
        // A position only means something in the index it was printed from.
        let max_age = if opts.from.is_some() {
            Some(Duration::MAX)
        } else {
            opts.max_age
        };
        match persist::load_for(&root_path, &index_path, max_age) {
            Ok(idx) => {
                rgy_engine::errln!(
                    "searchctl: reusing index {} ({}, built {})",
                    index_path.display(),
                    rgy_engine::counted(idx.n, "{} entry", "{} entries"),
                    persist::age_text(age_of(&idx))
                );
                return Ok(idx);
            }
            Err(why) => rgy_engine::errln!("searchctl: rebuilding — {why}"),
        }
    }

    // Prefer the native walk where supported; falls back to portable walk without privileges.
    let (scan_threads, query_threads) = widths(opts.threads);
    rgy_par::set_workers(query_threads);
    let walk_options = rgy_discovery::ignore::WalkOptions {
        gitignore: opts.gitignore,
        rgyignore: opts.rgyignore,
        no_symlinks: opts.no_symlinks,
        skip_remote_fs: opts.skip_remote_fs,
        profile: opts.exclude_profile,
        excludes: opts.excludes.clone(),
    };
    let source = source_for_with(opts.root.as_bytes().to_vec(), scan_threads, walk_options);
    // Throttle progress lines across worker threads using an atomic timestamp.
    let started = Instant::now();
    let last_report = std::sync::atomic::AtomicU64::new(0);
    let listings = source
        .enumerate_cancellable(&cancel, &|p| {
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
        .map_err(|_| "scan cancelled — no index written".to_string())?;
    let mut idx = {
        // Load optional `<index>.rules` sidecar; warnings report fallback or parse errors.
        let (rules, why) = rgy_name_core::rules::Rules::beside(&index_path);
        if let Some(why) = why {
            rgy_engine::errln!("searchctl: {why}");
        }
        Index::build_with_rules(listings, 0, now_secs(), opts.root.as_bytes(), &rules)
    };
    match persist::save(&mut idx, &root_path, &index_path) {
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

    let idx = obtain_index(opts)?;
    let live = Live::with_root(idx, opts.root.as_bytes());
    let root_disp = opts.root.trim_end_matches(['/', '\\']).to_string();
    let limit = opts.limit;
    let carried = note.clone();
    // Reuse sibling `<index>.content` store when present to skip ruled-out files.
    let content_index = {
        let root_path = std::path::PathBuf::from(&opts.root);
        let base = opts
            .index
            .as_ref()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| persist::default_index_path(&root_path));
        let dir = base.with_extension("content");
        dir.is_dir()
            .then(|| content::Content::open_shared(dir))
            .filter(|c| !c.segs.is_empty())
    };
    let root = opts.root.clone();
    let home = home.clone();
    let ml = opts.multiline;
    let dot_all = opts.multiline_dotall;
    let search = Box::new(
        move |out: &mut (dyn Write + Send + 'static)| -> Result<bool, String> {
            if content {
                let mut any = false;
                let mut shown = 0usize;
                for alt in &alts.alts {
                    let Some(pat) = &alt.grep else { continue };
                    let g = match Grep::new_with_options(
                        pat,
                        alt.grep_mode,
                        ml || alt.multiline || dot_all || alt.dot_all,
                        dot_all || alt.dot_all,
                    ) {
                        Ok(g) => g,
                        Err(e) => {
                            rgy_engine::errln!("warning: {e}");
                            continue;
                        }
                    };
                    let res = content::answer_with(
                        &g,
                        alt,
                        content::Scope {
                            root: root.as_bytes(),
                            live: &live,
                            home: home.as_bytes(),
                            index: content_index.as_ref(),
                            // Read adapter-claimed formats (PDFs, archives, etc.) through `rgy_adapters`.
                            adapter: Some(&rgy_adapters::Adapters),
                        },
                        limit.saturating_sub(shown),
                    );
                    shown += res.files.len();
                    for f in &res.files {
                        out.write_all(&f.path)
                            .map_err(|e| format!("the results could not reach the picker: {e}"))?;
                        out.write_all(&[0])
                            .map_err(|e| format!("the results could not reach the picker: {e}"))?;
                        any = true;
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
        let printed = daemon_content_lines(&outcome.files, opts.limit, opts.json);
        print_lines(&printed.lines);
        if printed.dropped > 0 {
            eprintln!(
                "searchctl: {}",
                rgy_pick::uncarryable_paths(printed.dropped)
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
fn daemon_content_lines(files: &[rgy_proto::GrepFile], limit: usize, json: bool) -> Printed {
    let mut printed = Printed {
        lines: Vec::new(),
        found: 0,
        dropped: 0,
    };
    'files: for file in files {
        let path = rgy_engine::console::spell(file.path.as_bytes());
        for (ln, text) in &file.lines {
            if printed.found >= limit {
                break 'files;
            }
            printed.found += 1;
            if json || rgy_pick::carries_line(path.as_bytes()) {
                push_formatted_content_hit(&path, *ln, text, json, &mut printed.lines);
            } else {
                printed.dropped += 1;
            }
        }
    }
    printed
}

/// Write lines via `rgy_engine::outln!` for UTF-16 fallback on non-UTF-8 consoles.
fn print_lines(lines: &[String]) {
    for line in lines {
        rgy_engine::outln!("{line}");
    }
}

/// What a listing left out of its answer, and where to pick it up.
#[derive(Default)]
struct Omitted {
    /// Matching files with no line printed.
    files: usize,
    /// Matches cut from the files that were printed.
    lines: usize,
    /// The files `--max-per-file` cut: path, matches left, position of the next one.
    cut: Vec<(String, usize, String)>,
    oversize: usize,
    unread: usize,
    /// The size `oversize` was measured against.
    max_file: u64,
    /// The search ended early: which cap, and the files it did not get to.
    stopped: Option<(String, usize)>,
    next: Option<String>,
}

impl Omitted {
    fn notes(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.files > 0 {
            let what = rgy_engine::counted(
                self.files,
                "{} more matching file",
                "{} more matching files",
            );
            out.push(format!("{what} not listed (--limit)"));
        }
        // Naming each cut file is only worth its lines while they are few.
        if (1..=3).contains(&self.cut.len()) {
            for (path, more, at) in &self.cut {
                out.push(format!(
                    "{more} more in {path} (--max-per-file), continue with --from {at}"
                ));
            }
        } else if let Some((_, _, first)) = self.cut.first() {
            let what = rgy_engine::counted(self.lines, "{} more match", "{} more matches");
            let files = self.cut.len();
            out.push(format!(
                "{what} in {files} listed files: raise --max-per-file, or continue inside the first with --from {first}"
            ));
        } else if self.lines > 0 {
            let what = rgy_engine::counted(self.lines, "{} more match", "{} more matches");
            out.push(format!("{what} in the last listed file (--limit)"));
        }
        if self.oversize > 0 {
            let what = rgy_engine::counted(self.oversize, "{} file", "{} files");
            let cap = match self.max_file {
                n if n >= 1 << 20 && n % (1 << 20) == 0 => format!("{} MiB", n >> 20),
                n => format!("{n} bytes"),
            };
            out.push(format!("{what} over {cap} not searched (--max-file-size)"));
        }
        if self.unread > 0 {
            let what = rgy_engine::counted(self.unread, "{} file", "{} files");
            out.push(format!("{what} could not be read"));
        }
        if let Some((cap, left)) = &self.stopped {
            let what = rgy_engine::counted(*left, "{} file", "{} files");
            out.push(format!(
                "limit reached: stopped at {cap}, {what} left to search"
            ));
        }
        if let Some(next) = &self.next {
            out.push(format!("continue with --from {next}"));
        }
        out
    }

    fn report(&self, to: rgy_cli::OmittedTo, json: bool) {
        let notes = self.notes();
        if notes.is_empty() {
            return;
        }
        match to {
            rgy_cli::OmittedTo::Off => {}
            rgy_cli::OmittedTo::Stderr => {
                for note in notes {
                    rgy_engine::errln!("searchctl: {note}");
                }
            }
            rgy_cli::OmittedTo::Stdout if json => {
                let esc = rgy_proto::escape_json_string;
                let next = self
                    .next
                    .as_ref()
                    .map_or("null".to_string(), |n| format!("\"{n}\""));
                let cut: Vec<String> = self
                    .cut
                    .iter()
                    .map(|(path, more, at)| {
                        format!(
                            "{{\"path\":\"{}\",\"more\":{more},\"next\":\"{at}\"}}",
                            esc(path)
                        )
                    })
                    .collect();
                rgy_engine::outln!(
                    "{{\"omitted\":{{\"files\":{},\"lines\":{},\"oversize\":{},\"unread\":{},\"not_searched\":{},\"next\":{next},\"cut\":[{}]}}}}",
                    self.files,
                    self.lines,
                    self.oversize,
                    self.unread,
                    self.stopped.as_ref().map_or(0, |(_, left)| *left),
                    cut.join(",")
                )
            }
            rgy_cli::OmittedTo::Stdout => {
                for note in notes {
                    rgy_engine::outln!("{note}");
                }
            }
        }
    }
}

/// Candidates read between two looks at the caps.
const ROUND: usize = 256;

/// Print a content listing from `--from` on, stopping the search at `--max-files` or `--max-matches`.
/// Returns whether anything matched.
fn list_content(opts: &Opts, alts: &Alternatives, live: &Live, stamp: u32) -> bool {
    let from = opts.from.unwrap_or_default();
    let adapter = rgy_adapters::AdaptersUpTo(opts.max_file);
    let mut omitted = Omitted {
        max_file: opts.max_file,
        ..Omitted::default()
    };
    let mut next: Option<(usize, usize)> = None;
    let (mut shown, mut dropped, mut found_files, mut found) = (0usize, 0usize, 0usize, 0usize);
    // Positions number the candidates of every alternative in one sequence.
    let mut base = 0usize;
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
                // Warn and skip invalid patterns so exit behavior matches the daemon route.
                rgy_engine::errln!("warning: {e}");
                continue;
            }
        };
        // Drop the 250 ms interactive budget: a one-shot listing under load would exit 1 empty.
        g.budget = None;
        g.max_file = opts.max_file;
        g.max_columns = Some(opts.max_columns);
        let paths = content::scan_paths_up_to(
            opts.root.as_bytes(),
            live,
            content::exhaustive(alt).clone_for_scan(),
            opts.max_file,
        );
        omitted.oversize += content::oversize_count(live, alt, opts.max_file);
        if let Some((_, left)) = &mut omitted.stopped {
            *left += paths.len();
            base += paths.len();
            continue;
        }
        let mut at = from.file.saturating_sub(base).min(paths.len());
        while at < paths.len() {
            let cap = if found_files >= opts.max_files {
                Some(format!("--max-files {}", opts.max_files))
            } else if found >= opts.max_matches {
                Some(format!("--max-matches {}", opts.max_matches))
            } else {
                None
            };
            if let Some(cap) = cap {
                omitted.stopped = Some((cap, paths.len() - at));
                next.get_or_insert((base + at, 0));
                break;
            }
            let end = (at + ROUND).min(paths.len());
            let skip_of = |i: usize| if base + i == from.file { from.skip } else { 0 };
            // One past the budget, so a file that holds more is told from one that ends there.
            g.max_per_file = (opts.max_matches - found)
                .saturating_add(skip_of(at))
                .saturating_add(1);
            let want = opts.max_files - found_files;
            let res = content::verify_paths_with(&g, &paths[at..end], want, Some(&adapter));
            omitted.unread += res.skipped.len();
            let mut i = at;
            let mut resume = if res.files.len() < want { end } else { at };
            for f in &res.files {
                while paths[i] != f.path {
                    i += 1;
                }
                resume = resume.max(i + 1);
                let skip = skip_of(i);
                let mut lines = f.lines.get(skip..).unwrap_or_default();
                if lines.is_empty() {
                    continue;
                }
                let budget = opts.max_matches - found;
                let over = lines.len() > budget;
                if over {
                    omitted.stopped = Some((
                        format!("--max-matches {}", opts.max_matches),
                        paths.len() - i,
                    ));
                    lines = &lines[..budget];
                }
                if budget == 0 {
                    next.get_or_insert((base + i, skip));
                    break;
                }
                found_files += 1;
                found += lines.len();
                // Continuing inside a file is asking for that file: only `--limit` cuts it.
                let per_file = if skip > 0 {
                    usize::MAX
                } else {
                    opts.max_per_file
                };
                let take = lines
                    .len()
                    .min(per_file)
                    .min(opts.limit.saturating_sub(shown));
                let path = rgy_engine::console::spell(&f.path);
                for (ln, text) in &lines[..take] {
                    shown += 1;
                    if opts.json || rgy_pick::carries_line(path.as_bytes()) {
                        let mut formatted = Vec::new();
                        push_formatted_content_hit(&path, *ln, text, opts.json, &mut formatted);
                        print_lines(&formatted);
                    } else {
                        dropped += 1;
                    }
                }
                let left = lines.len() - take;
                if take == 0 {
                    omitted.files += 1;
                    next.get_or_insert((base + i, skip));
                } else if left > 0 {
                    omitted.lines += left;
                    if take < per_file {
                        next.get_or_insert((base + i, skip + take));
                    } else {
                        omitted.cut.push((
                            path.to_string(),
                            left,
                            format!("{}:{}@{stamp}", base + i, skip + take),
                        ));
                    }
                }
                if over {
                    next.get_or_insert((base + i, skip + budget));
                    break;
                }
            }
            if omitted.stopped.is_some() {
                break;
            }
            at = resume;
        }
        base += paths.len();
    }
    if dropped > 0 {
        eprintln!("searchctl: {}", rgy_pick::uncarryable_paths(dropped));
    }
    omitted.next = next.map(|(file, skip)| match skip {
        0 => format!("{file}@{stamp}"),
        _ => format!("{file}:{skip}@{stamp}"),
    });
    omitted.report(opts.omitted, opts.json);
    shown > 0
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

    if let Some(dir) = opts.tv_dir.as_deref()
        && alts.alts.iter().any(|a| a.grep.is_some())
    {
        return tv_cmd::run_tv_content_query(
            std::path::Path::new(dir),
            &alts,
            limit,
            count,
            json,
            opts.explain,
        );
    }

    let idx = obtain_index(opts)?;
    let stamp = idx.synced_at;
    let from = opts.from.unwrap_or_default();
    if from.stamp.is_some_and(|s| s != stamp) {
        rgy_engine::errln!(
            "warning: the index was rebuilt since --from was printed; results may repeat or be missing"
        );
    }
    let live = Live::with_root(idx, root.as_bytes());
    let searcher = Searcher { live: &live };

    // Auto-select sibling `<index>.content` when present; `Content::covers` verifies stats
    // against disk so stale entries fall back to reading the file directly.
    let content_index = {
        let root_path = std::path::PathBuf::from(&opts.root);
        let base = opts
            .index
            .as_ref()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| persist::default_index_path(&root_path));
        let dir = base.with_extension("content");
        dir.is_dir()
            .then(|| content::Content::open_shared(dir))
            .filter(|c| !c.segs.is_empty())
    };

    // Content search (`grep:`/`regex:`/`sym:`): name filters narrow candidates for rgx.
    if alts.alts.iter().any(|a| a.grep.is_some()) {
        // Count all matching lines without preview caps (per rg `-c`).
        if count {
            let mut n = 0usize;
            let mut omitted = Omitted {
                max_file: opts.max_file,
                ..Omitted::default()
            };
            // Tracks worker-lane errors so partial counts fail rather than silently under-report.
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
                        // Warn and skip invalid patterns so exit behavior matches the daemon route.
                        rgy_engine::errln!("warning: {e}");
                        continue;
                    }
                };
                // Disable preview caps (5 lines/file, 250 ms) so `--count` reports the true total.
                g.max_per_file = usize::MAX;
                g.max_file = opts.max_file;
                g.budget = None;
                let res = content::answer_with(
                    &g,
                    &content::exhaustive(alt),
                    content::Scope {
                        root: root.as_bytes(),
                        live: searcher.live,
                        home: home.as_bytes(),
                        index: content_index.as_ref(),
                        adapter: Some(&rgy_adapters::AdaptersUpTo(opts.max_file)),
                    },
                    usize::MAX,
                );
                n += res.files.iter().map(|f| f.lines.len()).sum::<usize>();
                omitted.oversize += content::oversize_count(searcher.live, alt, opts.max_file);
                omitted.unread += res.skipped.len();
                if let Some(why) = &res.error {
                    lost = Some(why.clone());
                }
            }
            if let Some(why) = lost {
                eprintln!("searchctl: {why}");
                std::process::exit(1);
            }
            if n > 0 && json {
                rgy_engine::outln!("{{\"count\":{n}}}");
            } else if n > 0 {
                rgy_engine::outln!("{n}");
            }
            omitted.report(opts.omitted, json);
            if n == 0 {
                std::process::exit(1);
            }
            return Ok(());
        }
        if !list_content(opts, &alts, searcher.live, stamp) {
            std::process::exit(1);
        }
        return Ok(());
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
    let mut hits = searcher.search_alternatives(&alts.alts, usize::MAX);
    let total = hits.len();
    hits.truncate(from.file.saturating_add(limit));
    hits.drain(..from.file.min(hits.len()));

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
    let listed = from.file.min(total) + hits.len();
    Omitted {
        files: total - listed,
        next: (listed < total).then(|| format!("{listed}@{stamp}")),
        ..Omitted::default()
    }
    .report(opts.omitted, json);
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
}
