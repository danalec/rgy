// SPDX-License-Identifier: AGPL-3.0-only

//! searchd — merged search daemon indexing `--root` once and answering JSON lines.
//!
//! - Transports: stdio (default), `--listen uds:<path>` (Unix), `--listen pipe:<name>` (Windows).
//! - Framings: proto JSON-lines (default) and `--serve` (rgx argv/JSON compat).
//!
//! Keeps the index warm in memory (250 ms keep-warm window). Content `grep:` uses
//! direct verification or the `--tv-dir` pack store.
//!
//! `--index` reuses a saved index unless `--reindex`, root mismatch, or `--max-age`
//! (default [`persist::DEFAULT_MAX_AGE`]) forces a rebuild. On Windows, restarts
//! resume the USN change journal from the saved watermark when still covered;
//! otherwise the tree is relisted.

use std::io::{BufRead, IsTerminal, Write};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use rgy_discovery::walk::KIND_DIR;
use rgy_discovery::{PortableSource, interrupt, walk::Cancelled};
use rgy_engine::{keep_warm, warm_stop};
use rgy_name_core::content::{self, Grep};
use rgy_name_core::live::Live;
use rgy_name_core::name_index::Index;
use rgy_name_core::name_query::{Alternatives, Hit, Query, Searcher};
use rgy_name_core::persist;
use rgy_proto::{CatchUp, GrepFile, Hit as WireHit, Request, Response};

/// The daemon's optional `searchd.toml` configuration file.
mod config;

/// The daemon as a Windows service (`--service`).
#[cfg(windows)]
mod service;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

// `mi_option_set` is linked via the global allocator. Purge freed build buffers immediately:
// Windows mimalloc otherwise holds the ~190 B/name peak (158 MB vs ~25 MB live at 800k names); Linux is a no-op (19 MB).
unsafe extern "C" {
    fn mi_option_set(option: i32, value: std::ffi::c_long);
}

#[cfg(test)]
unsafe extern "C" {
    fn mi_option_get(option: i32) -> std::ffi::c_long;
}

/// `mi_option_purge_delay` enum index in bundled mimalloc v2/v3 headers (not re-exported).
/// Guarded by `tests::the_purge_delay_option_is_the_one_we_set`.
const MI_OPTION_PURGE_DELAY: i32 = 15;

/// Purge freed pages immediately; must run before index build allocates transient Vecs.
fn purge_on_free() {
    // SAFETY: a plain mimalloc entry point with scalar arguments; the symbol
    // is linked through the global allocator.
    unsafe {
        mi_option_set(MI_OPTION_PURGE_DELAY, 0);
    }
}

const REPORT_EVERY: Duration = Duration::from_millis(500);

const CATCH_UP_REPLAYED: u8 = 0;
const CATCH_UP_RELISTED: u8 = 1;

/// Bounded startup wait for the live feed to arm before relisting the tree.
const FEED_ARM_WAIT: Duration = Duration::from_secs(5);

struct ExtraRoot {
    root: Vec<u8>,
    live: std::sync::RwLock<Live>,
}

enum TvSyncEvent {
    Changed(Vec<(String, u32)>),
    Rescan,
}

struct Ctx {
    root: Vec<u8>,
    home: String,
    tv_dir: Option<std::path::PathBuf>,
    tv_store: std::sync::RwLock<Option<std::sync::Arc<rgx_core::tv_runtime::MappedStore>>>,
    tv_sync_tx: Option<std::sync::mpsc::SyncSender<TvSyncEvent>>,
    tv_rescan_pending: std::sync::atomic::AtomicBool,
    /// Live name index (`read()` per query, `write()` per watch batch so applies never land mid-query).
    /// Watch feeds normalize paths to `/` before `apply_dir`; Windows leaks `Volume`/`Indexer` for `'static`.
    live: std::sync::RwLock<Live>,
    /// What this process actually did (`CATCH_UP_REPLAYED` vs `CATCH_UP_RELISTED`); flipped on rescan.
    catch_up: std::sync::atomic::AtomicU8,
    /// Live-change feed state (`FEED_NONE`/`FEED_LIVE`/`FEED_GONE`) reported in status.
    feed: std::sync::atomic::AtomicU8,
    /// Signals the content thread when the watch thread updates the overlay.
    changed: Changed,
    /// Lazily built trigram content index, locked separately from `live`.
    content: std::sync::Mutex<Option<content::Content>>,
    wants_content: std::sync::atomic::AtomicBool,
    /// Per-client incremental search sessions behind `Arc` so the map lock is dropped
    /// before searching.
    sessions: std::sync::Mutex<
        std::collections::HashMap<u64, std::sync::Arc<rgy_name_core::session::Session>>,
    >,
    /// Counter salted into daemon-issued session IDs in `[DAEMON_SESSIONS, SESSION_LIMIT)`.
    sessions_next: std::sync::atomic::AtomicU64,
    extra_roots: Vec<ExtraRoot>,
}

impl Ctx {
    /// Daemon session IDs live in `[2^52, 2^53)`: above small client counters and below
    /// the JSON `f64` exact-integer limit (`2^53`) used by `rgy_proto`.
    const DAEMON_SESSIONS: u64 = 1 << 52;
    const SESSION_LIMIT: u64 = 1 << 53;

    /// Allocate an unguessable daemon session ID in `[DAEMON_SESSIONS, SESSION_LIMIT)` and
    /// register an empty receipt immediately so follow-up queries accept it (even after `|`).
    fn new_session(&self) -> Option<u64> {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};

        // RandomState re-keys per call; mixing `n` prevents intra-process collisions.
        let n = self.sessions_next.fetch_add(1, Ordering::Relaxed);
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(n);
        let raw = hasher.finish();

        let width = Self::SESSION_LIMIT - Self::DAEMON_SESSIONS;
        let id = Self::DAEMON_SESSIONS | (raw & (width - 1));
        // Register before returning: queries with `|` skip session lookup in search.
        let session = std::sync::Arc::new(rgy_name_core::session::Session::new(id));
        self.sessions.lock().unwrap().insert(id, session);
        Some(id)
    }

    /// Whether this daemon issued `id` and has not trimmed it yet.
    fn has_session(&self, id: u64) -> bool {
        self.sessions.lock().unwrap().contains_key(&id)
    }

    fn catch_up(&self) -> CatchUp {
        match self.catch_up.load(Ordering::Relaxed) {
            CATCH_UP_REPLAYED => CatchUp::Replayed,
            _ => CatchUp::Relisted,
        }
    }

    fn set_relisted(&self) {
        self.catch_up.store(CATCH_UP_RELISTED, Ordering::Relaxed);
    }

    fn feed_state(&self) -> rgy_proto::Feed {
        match self.feed.load(Ordering::Relaxed) {
            FEED_LIVE => rgy_proto::Feed::Live,
            FEED_GONE => rgy_proto::Feed::Gone,
            _ => rgy_proto::Feed::None,
        }
    }

    fn set_feed_gone(&self) {
        self.feed.store(FEED_GONE, Ordering::Relaxed);
    }

    /// Run a single query through session `id` (alternatives bypass the session).
    /// Fail-closed queries (e.g. unknown `type:`) return empty inside the engine on both paths.
    fn search_with_session(
        &self,
        id: u64,
        searcher: &Searcher<'_>,
        alts: &[Query],
        limit: usize,
    ) -> Vec<rgy_name_core::name_query::Hit> {
        if alts.len() != 1 {
            return searcher.search_alternatives(alts, limit);
        }
        // Apply request limit so the session path matches the non-session path.
        let mut q = alts[0].clone();
        q.limit = limit;
        // Clone Arc and drop the map lock before searching so clients do not block each other.
        let session = {
            let mut sessions = self.sessions.lock().unwrap();
            sessions
                .entry(id)
                .or_insert_with(|| std::sync::Arc::new(rgy_name_core::session::Session::new(id)))
                .clone()
        };
        session.search_replaying_facets(searcher, &q)
    }

    fn trim_sessions(&self, idle: std::time::Duration) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, s| !s.idle_for(idle));
    }
}

const FEED_NONE: u8 = 0;
const FEED_LIVE: u8 = 1;
const FEED_GONE: u8 = 2;

/// Signals the content thread when the watch thread changes the overlay (avoids 20 Hz polling).
struct Changed {
    times: std::sync::Mutex<u64>,
    bell: std::sync::Condvar,
}

impl Changed {
    const fn new() -> Changed {
        Changed {
            times: std::sync::Mutex::new(0),
            bell: std::sync::Condvar::new(),
        }
    }

    fn ring(&self) {
        let mut times = self.times.lock().unwrap();
        *times += 1;
        self.bell.notify_all();
    }

    fn count(&self) -> u64 {
        *self.times.lock().unwrap()
    }

    fn wait(&self, after: u64) -> u64 {
        let mut times = self.times.lock().unwrap();
        while *times <= after {
            times = self.bell.wait(times).unwrap();
        }
        *times
    }
}

#[derive(Debug)]
enum Answer {
    Frame(Response),
    Line(String),
}

impl Answer {
    /// The line as the wire writes it. A frame is written whole here; the
    /// cut to the client's line cap happens in `write_answers`, the one
    /// place that writes answers.
    fn to_json(&self) -> String {
        match self {
            Answer::Frame(r) => r.to_json(),
            Answer::Line(l) => l.clone(),
        }
    }
}

fn status_frame(ctx: &Ctx) -> String {
    let live = ctx.live.read().unwrap();
    let mut docs = live.base.n - live.dead_count + live.over.len();
    for extra in &ctx.extra_roots {
        let g = extra.live.read().unwrap();
        docs += g.base.n - g.dead_count + g.over.len();
    }
    Response::Status {
        docs,
        event_id: live.event_id,
        catch_up: ctx.catch_up(),
        tv: ctx.tv_dir.is_some(),
        feed: ctx.feed_state(),
        pid: Some(std::process::id()),
        uptime_s: Some(started().elapsed().as_secs()),
    }
    .to_json()
}

/// Process start time (static so tests rebuilding `Ctx` do not reset uptime).
static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn started() -> Instant {
    *STARTED.get_or_init(Instant::now)
}

/// Print usage (stdout for exit 0, stderr otherwise) and exit with `code`.
fn usage(code: i32) -> ! {
    if code == 0 {
        rgy_engine::outln!("{}", usage_text());
    } else {
        rgy_engine::errln!("{}", usage_text());
    }
    std::process::exit(code);
}

fn usage_text() -> String {
    "searchd [--config <file>] [--no-config] [--root <dir>]... [--index <file>] [--reindex] [--max-age <dur>]\n         [--gitignore] [--rgyignore] [--no-symlinks] [--skip-remote-fs]\n         [--exclude-profile <none|dev|cloud|dev,cloud|all>] [--exclude <pattern>]\n         [--tv-dir <store>] [--listen stdio|uds:<path>|pipe:<name>] [--serve]\n         [--threads <n>] [--index-once] [--idle-timeout <dur>] [--log <file>]\n         (Windows) --service --user <account>\n\n\
         proto framing (default): one JSON request per line\n  \
           {\"op\":\"search\",\"q\":\"...\",\"limit\":50}\n  \
           {\"op\":\"grep\",\"q\":\"...\"}\n  \
           {\"op\":\"status\"}\n  \
         --serve: rgx compat — a JSON argv-array per line, answers framed\n  \
           by {\"rgx\":\"begin\"}/{\"rgx\":\"end\"} with rg --json match lines.\n\n\
         --threads: workers for the scan and the query (default: 4 for the\n\
         scan, the machine's cores for the query; RGY_NUM_THREADS sets\n\
         both).\n\n\
         --index-once: the daemon's startup without the daemon — walk the tree,\n\
         build the index, save it, leave (exit 0). It is what a timer runs\n\
         where a login runs the daemon. A daemon that already answers on\n\
         --listen's endpoint (or on the registered one, when --listen names\n\
         none) owns the index: nothing is built, the file on disk is left\n\
         alone, and the exit is 0. A tree walked whose index could not be\n\
         saved is a failure (exit 2).\n\n\
         exit 3: something is already listening where this one was going to\n\
         — another searchd, most likely. One daemon per name.\n\n\
         --service: be a Windows service, started by the Service Control\n\
         Manager as LocalSystem and running before anybody signs in. --user\n\
         names the account served: its profile is the root, its own pipe the\n\
         endpoint (the flags override both), and only that account connects.\n\
         A daemon already on that pipe is ended: the service owns the name.\n\
         The service is \"running\" from the moment the account is read; the\n\
         pipe answers once the first index is built, which on a large profile\n\
         takes minutes.\n\
         --log <file> sends what the daemon says to a file, on every platform: a service has no\n\
         console and logs to %ProgramData%\\rgy\\searchd.log unless\n\
         told otherwise, and a login entry whose manager keeps no journal names one too. The index lives under %ProgramData%\\rgy too.".to_string()
}

/// Detach the console unless `listen == "stdio"` (where stdout is the protocol).
fn should_give_the_console_away(listen: &str) -> bool {
    listen != "stdio"
}

/// Redirect diagnostics to `log`, or `<cache>/searchd.log` on Windows when stderr has no reader
/// (console/pipe/journal). No-op on other platforms unless `log` is explicit.
fn send_diagnostics_to_a_file(log: Option<&str>) {
    #[cfg(windows)]
    if log.is_none() && rgy_engine::console::stderr_has_a_reader() {
        return;
    }
    #[cfg(not(windows))]
    if log.is_none() {
        return;
    }
    let path = match log {
        Some(path) => std::path::PathBuf::from(path),
        None => match rgy_proto::endpoint::cache_dir() {
            Some(cache) => cache.join("searchd.log"),
            None => return,
        },
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = rgy_engine::console::set_diagnostics_file(&path) {
        eprintln!(
            "searchd: cannot write the diagnostics to {}: {e}",
            path.display()
        );
    }
}

/// Exit code when another daemon already owns the endpoint (neither success nor bad args).
const EXIT_ANOTHER_DAEMON: i32 = 3;

/// Timeout for probing whether another daemon already answers on the endpoint.
const PROBE_WINDOW: Duration = Duration::from_secs(2);

/// Endpoint to probe for an existing daemon (`--index-once` on stdio checks the registered one).
fn daemon_endpoint(listen: &str, index_once: bool) -> Option<rgy_proto::Endpoint> {
    match listen.split_once(':') {
        Some(("pipe", name)) => Some(rgy_proto::Endpoint::Pipe(name.to_string())),
        Some(("uds", path)) => Some(rgy_proto::Endpoint::Socket(std::path::PathBuf::from(path))),
        _ if index_once && listen == "stdio" => rgy_proto::Endpoint::registered(),
        _ => None,
    }
}

fn a_daemon_answers(endpoint: &rgy_proto::Endpoint) -> bool {
    let deadline = std::time::Instant::now() + PROBE_WINDOW;
    rgy_proto::Client::connect_within(endpoint, Some(deadline)).is_ok()
}

fn spelled(endpoint: &rgy_proto::Endpoint) -> String {
    match endpoint {
        rgy_proto::Endpoint::Pipe(name) => format!("pipe:{name}"),
        rgy_proto::Endpoint::Socket(path) => format!("uds:{}", path.display()),
        rgy_proto::Endpoint::Stdio => "stdio".to_string(),
    }
}

fn leave_to_the_daemon_that_is_there(name: &str) -> ! {
    rgy_engine::errln!(
        "searchd: something is already listening on {name} — another searchd, most likely. \
         Its index is the live one: this one is leaving (exit {EXIT_ANOTHER_DAEMON})."
    );
    std::process::exit(EXIT_ANOTHER_DAEMON);
}

/// Parse `30m` / `2h` / `7d` / `90s` / `1w` into a duration. Bare numbers are
/// seconds, so `--max-age 0` means "expire anything a second old".
fn parse_age(s: &str) -> Option<Duration> {
    let s = s.trim();
    let (digits, mult) = match s.as_bytes().last()? {
        b's' | b'S' => (&s[..s.len() - 1], 1u64),
        b'm' | b'M' => (&s[..s.len() - 1], 60),
        b'h' | b'H' => (&s[..s.len() - 1], 3600),
        b'd' | b'D' => (&s[..s.len() - 1], 86_400),
        b'w' | b'W' => (&s[..s.len() - 1], 604_800),
        _ => (s, 1),
    };
    digits
        .trim()
        .parse::<u64>()
        .ok()
        .map(|n| Duration::from_secs(n.saturating_mul(mult)))
}

fn main() {
    // Must run before any allocation so transient index-build buffers purge on free.
    purge_on_free();

    // Under `--service`, SCM owns this thread and invokes `run` on its service thread.
    let service = std::env::args().skip(1).any(|a| a == "--service");
    #[cfg(windows)]
    if service {
        service::dispatch();
    }
    #[cfg(not(windows))]
    let _ = service;
    run();
}

fn arguments() -> Vec<String> {
    std::env::args().skip(1).collect()
}

/// Under `--service`, an explicit `--listen` must be `pipe:<name>`.
#[cfg(windows)]
fn service_listen_ok(explicit: bool, listen: &str) -> bool {
    !explicit || matches!(listen.split_once(':'), Some(("pipe", name)) if !name.is_empty())
}

/// Catch bare interactive launches (no args on a TTY), which would otherwise index `.`
/// and block on stdin; piped clients pass args or redirect stdin.
fn bare_interactive_invocation(args_empty: bool, stdin_is_terminal: bool) -> bool {
    args_empty && stdin_is_terminal
}

#[derive(Default)]
struct CliArgs {
    config: Option<String>,
    no_config: bool,
    roots: Vec<String>,
    index: Option<String>,
    reindex: bool,
    index_once: bool,
    gitignore: bool,
    rgyignore: bool,
    no_symlinks: bool,
    skip_remote_fs: bool,
    exclude_profile: Option<rgy_discovery::ignore::ExclusionProfile>,
    excludes: Vec<Vec<u8>>,
    max_age: Option<Duration>,
    idle_timeout: Option<Duration>,
    threads: Option<usize>,
    tv_dir: Option<std::path::PathBuf>,
    listen: Option<String>,
    serve: bool,
    service: bool,
    user: Option<String>,
    log: Option<String>,
}

struct EffectiveOpts {
    roots: Vec<String>,
    index: Option<String>,
    reindex: bool,
    index_once: bool,
    gitignore: bool,
    rgyignore: bool,
    no_symlinks: bool,
    skip_remote_fs: bool,
    exclude_profile: rgy_discovery::ignore::ExclusionProfile,
    excludes: Vec<Vec<u8>>,
    max_age: Option<Duration>,
    idle_timeout: Option<Duration>,
    threads: Option<usize>,
    tv_dir: Option<std::path::PathBuf>,
    listen: String,
    serve: bool,
    service: bool,
    user: Option<String>,
    log: Option<String>,
}

fn parse_cli(args: &[String]) -> CliArgs {
    let mut cli = CliArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" => {
                i += 1;
                cli.config = Some(args.get(i).cloned().unwrap_or_else(|| usage(2)));
            }
            arg if arg.starts_with("--config=") => {
                cli.config = Some(arg["--config=".len()..].to_string());
            }
            "--no-config" => cli.no_config = true,
            "--root" => {
                i += 1;
                cli.roots
                    .push(args.get(i).cloned().unwrap_or_else(|| usage(2)));
            }
            arg if arg.starts_with("--root=") => {
                cli.roots.push(arg["--root=".len()..].to_string());
            }
            "--index" => {
                i += 1;
                cli.index = Some(args.get(i).cloned().unwrap_or_else(|| usage(2)));
            }
            "--reindex" => cli.reindex = true,
            "--index-once" => cli.index_once = true,
            "--gitignore" => cli.gitignore = true,
            "--rgyignore" => cli.rgyignore = true,
            "--no-symlinks" => cli.no_symlinks = true,
            "--skip-remote-fs" => cli.skip_remote_fs = true,
            "--exclude-profile" => {
                i += 1;
                let value = args.get(i).cloned().unwrap_or_else(|| usage(2));
                cli.exclude_profile = Some(
                    rgy_discovery::ignore::ExclusionProfile::parse(&value)
                        .unwrap_or_else(|| usage(2)),
                );
            }
            "--exclude" => {
                i += 1;
                let value = args.get(i).cloned().unwrap_or_else(|| usage(2));
                cli.excludes.push(value.into_bytes());
            }
            "--max-age" => {
                i += 1;
                cli.max_age = Some(
                    args.get(i)
                        .and_then(|s| parse_age(s))
                        .unwrap_or_else(|| usage(2)),
                );
            }
            "--idle-timeout" => {
                i += 1;
                cli.idle_timeout = Some(
                    args.get(i)
                        .and_then(|s| parse_age(s))
                        .filter(|d| !d.is_zero())
                        .unwrap_or_else(|| usage(2)),
                );
            }
            "--tv-dir" => {
                i += 1;
                cli.tv_dir = Some(std::path::PathBuf::from(
                    args.get(i).cloned().unwrap_or_else(|| usage(2)),
                ));
            }
            "--listen" => {
                i += 1;
                cli.listen = Some(args.get(i).cloned().unwrap_or_else(|| usage(2)));
            }
            "--serve" => cli.serve = true,
            "--threads" => {
                i += 1;
                cli.threads = Some(
                    args.get(i)
                        .and_then(|s| s.parse::<usize>().ok())
                        .filter(|&n| n > 0)
                        .unwrap_or_else(|| usage(2)),
                );
            }
            "--service" => cli.service = true,
            "--user" => {
                i += 1;
                cli.user = Some(args.get(i).cloned().unwrap_or_else(|| usage(2)));
            }
            "--log" => {
                i += 1;
                cli.log = Some(args.get(i).cloned().unwrap_or_else(|| usage(2)));
            }
            "-h" | "--help" => usage(0),
            "-V" | "--version" => {
                rgy_engine::outln!("searchd {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => {
                rgy_engine::errln!("searchd: unknown argument {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    cli
}

fn merge_options(cli: CliArgs, cfg: &config::SearchdConfig) -> EffectiveOpts {
    let roots = if !cli.roots.is_empty() {
        cli.roots
    } else {
        let cfg_roots = cfg.effective_roots();
        if cfg_roots.is_empty() {
            vec![String::from(".")]
        } else {
            cfg_roots
        }
    };
    let max_age = cli.max_age.or_else(|| {
        cfg.max_age.as_deref().and_then(|s| {
            parse_age(s).or_else(|| {
                rgy_engine::errln!("searchd: ignoring invalid config max_age `{s}`");
                None
            })
        })
    });
    let exclude_profile = cli.exclude_profile.unwrap_or_else(|| {
        cfg.exclude_profile
            .as_deref()
            .and_then(|s| {
                rgy_discovery::ignore::ExclusionProfile::parse(s).or_else(|| {
                    rgy_engine::errln!("searchd: ignoring invalid config exclude_profile `{s}`");
                    None
                })
            })
            .unwrap_or(rgy_discovery::ignore::ExclusionProfile::None)
    });
    let mut excludes: Vec<Vec<u8>> = cfg
        .excludes
        .iter()
        .map(|pat| pat.as_bytes().to_vec())
        .collect();
    excludes.extend(cli.excludes);
    EffectiveOpts {
        roots,
        index: cli.index.or_else(|| cfg.index.clone()),
        reindex: cli.reindex,
        index_once: cli.index_once,
        gitignore: cli.gitignore || cfg.gitignore.unwrap_or(false),
        rgyignore: cli.rgyignore || cfg.rgyignore.unwrap_or(false),
        no_symlinks: cli.no_symlinks || cfg.no_symlinks.unwrap_or(false),
        skip_remote_fs: cli.skip_remote_fs || cfg.skip_remote_fs.unwrap_or(false),
        exclude_profile,
        excludes,
        max_age,
        idle_timeout: cli.idle_timeout,
        threads: cli.threads.or(cfg.threads.filter(|&n| n > 0)),
        tv_dir: cli
            .tv_dir
            .or_else(|| cfg.tv_dir.clone().map(std::path::PathBuf::from)),
        listen: cli
            .listen
            .or_else(|| cfg.listen.clone())
            .unwrap_or_else(|| String::from("stdio")),
        serve: cli.serve,
        service: cli.service,
        user: cli.user,
        log: cli.log.or_else(|| cfg.log.clone()),
    }
}

fn load_daemon_config(explicit: Option<&str>, no_config: bool) -> (config::SearchdConfig, bool) {
    if no_config {
        return (config::SearchdConfig::default(), false);
    }
    if let Some(path) = explicit {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) => {
                rgy_engine::errln!("searchd: could not read config {path}: {e} (exit 2)");
                std::process::exit(2);
            }
        };
        let (cfg, warnings) = config::SearchdConfig::parse(&text);
        for w in warnings {
            rgy_engine::errln!("searchd: config {path}: {w}");
        }
        return (cfg, true);
    }
    let Some(path) = config::default_config_path() else {
        return (config::SearchdConfig::default(), false);
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return (config::SearchdConfig::default(), false);
    };
    let (cfg, warnings) = config::SearchdConfig::parse(&text);
    for w in warnings {
        rgy_engine::errln!("searchd: config {}: {w}", path.display());
    }
    (cfg, true)
}

fn run() {
    let args = arguments();
    // Redirect stdio to `--log` before console init captures the handles once.
    #[cfg(windows)]
    if !service::in_service() {
        service::log_before_anything(&args, false);
        service::detach_for_background(&args);
    }

    // Switch console to UTF-8 (input too for stdio mode); redirected stdout stays raw.
    rgy_engine::console::init_with_input();

    // Apply RGY_ADAPTER_VIEW (falling back to RGX_ADAPTER_VIEW).
    rgy_engine::adapter_view::apply();

    let cli = parse_cli(&args);
    let _cli_has_root = !cli.roots.is_empty();
    let _cli_has_listen = cli.listen.is_some();
    let (cfg, cfg_loaded) = load_daemon_config(cli.config.as_deref(), cli.no_config);
    let cfg_has_root = !cfg.effective_roots().is_empty();
    let cfg_has_listen = cfg.listen.is_some();
    let cfg_has_startup = cfg_loaded && (cfg_has_root || cfg_has_listen);
    if bare_interactive_invocation(
        args.is_empty() && !cfg_has_startup,
        std::io::stdin().is_terminal(),
    ) {
        rgy_engine::errln!(
            "searchd: started with no arguments on a terminal (default --listen stdio is for piped clients).\n\
             To start the background daemon, register and start it with:\n  \
             rgy-autostart install && rgy-autostart start\n\
             Or pass --root <dir> --listen <endpoint> explicitly (use --listen stdio to speak JSON-lines interactively, or --help for options)."
        );
        std::process::exit(2);
    }
    #[allow(unused_mut)]
    let EffectiveOpts {
        mut roots,
        index,
        reindex,
        index_once,
        gitignore,
        rgyignore,
        no_symlinks,
        skip_remote_fs,
        exclude_profile,
        excludes,
        max_age,
        idle_timeout,
        threads,
        tv_dir,
        #[allow(unused_mut)]
        mut listen,
        serve,
        service,
        user,
        log,
    } = merge_options(cli, &cfg);

    // Detach the console before choosing the diagnostics file so readerless stderr logs to disk.
    let console =
        should_give_the_console_away(&listen).then(rgy_engine::console::put_the_console_away);

    send_diagnostics_to_a_file(log.as_deref());

    if let Some(outcome) = console {
        match outcome {
            Ok(rgy_engine::console::ConsoleOutcome::Gone) => {
                rgy_engine::errln!("searchd: the console was given back")
            }
            Ok(rgy_engine::console::ConsoleOutcome::NotOurs) => {
                rgy_engine::errln!("searchd: the console belongs to somebody else and stayed")
            }
            Ok(rgy_engine::console::ConsoleOutcome::None) => {
                rgy_engine::errln!("searchd: there was no console to give back")
            }
            Err(why) => rgy_engine::errln!("searchd: the console stayed: {why}"),
        }
    }

    // `--service` and `--user` are Windows-only; `--log` is supported everywhere.
    #[cfg(not(windows))]
    if service || user.is_some() {
        rgy_engine::errln!(
            "searchd: --service and --user are the Windows service's flags (exit 2)"
        );
        std::process::exit(2);
    }
    #[cfg(windows)]
    if let Some(path) = log.as_deref() {
        rgy_engine::errln!("searchd: logging to {path}");
    }
    #[cfg(windows)]
    if service && index_once {
        rgy_engine::errln!(
            "searchd: --service is the daemon, and --index-once is its startup without it (exit 2)"
        );
        std::process::exit(2);
    }
    #[cfg(windows)]
    if !service && user.is_some() {
        rgy_engine::errln!(
            "searchd: --user names the account a service serves, and goes with --service (exit 2)"
        );
        std::process::exit(2);
    }

    #[cfg(windows)]
    let mut home: Option<String> = None;
    #[cfg(windows)]
    if service {
        // ERROR_BAD_ARGUMENTS (160) / ERROR_NO_SUCH_USER (1317) / ERROR_INVALID_PARAMETER (87)
        const ERROR_INVALID_PARAMETER: u32 = 87;
        let Some(user) = user.as_deref().filter(|u| !u.is_empty()) else {
            rgy_engine::errln!(
                "searchd: --service is told whose files it indexes: --user <account> (exit 2)"
            );
            service::stop_with_error(ERROR_INVALID_PARAMETER);
            std::process::exit(2);
        };
        let explicit_listen = _cli_has_listen || cfg_has_listen;
        if !service_listen_ok(explicit_listen, &listen) {
            rgy_engine::errln!(
                "searchd: --service listens on a pipe: --listen pipe:<name> (exit 2)"
            );
            service::stop_with_error(ERROR_INVALID_PARAMETER);
            std::process::exit(2);
        }
        let account = match service::Account::of(user) {
            Ok(account) => account,
            Err(e) => {
                rgy_engine::errln!(
                    "searchd: --user {user}: {e} — no such account, or no profile for it (exit 2)"
                );
                service::stop_with_error(
                    e.raw_os_error()
                        .map_or(ERROR_INVALID_PARAMETER, |c| c as u32),
                );
                std::process::exit(2);
            }
        };
        let security = match account.security() {
            Ok(security) => security,
            Err(e) => {
                rgy_engine::errln!("searchd: --user {user}: {e} — the pipe's descriptor (exit 2)");
                service::stop_with_error(
                    e.raw_os_error()
                        .map_or(ERROR_INVALID_PARAMETER, |c| c as u32),
                );
                std::process::exit(2);
            }
        };
        let _ = service::keep_pipe_security(security);
        // Explicit --root / --listen override account defaults.
        if !_cli_has_root && !cfg_has_root {
            roots = vec![account.profile().to_string_lossy().into_owned()];
        }
        if !_cli_has_listen && !cfg_has_listen {
            listen = format!("pipe:{}", account.pipe());
        }
        home = Some(roots[0].clone());
        // Store the service index beside its shared log instead of the system account's profile.
        if std::env::var_os("RGY_INDEX_DIR").is_none() {
            // SAFETY: nothing else runs in the process yet — the threads
            // the daemon starts all come after this.
            unsafe {
                std::env::set_var("RGY_INDEX_DIR", service::shared_dir());
            }
        }
        rgy_engine::errln!(
            "searchd: the service serves {user}: root {}, {}",
            roots[0],
            spelled(&rgy_proto::Endpoint::Pipe(account.pipe()))
        );
    }

    // Expand leading `~` here because PowerShell does not.
    let mut resolved_roots = Vec::with_capacity(roots.len());
    for raw in roots {
        let expanded = rgy_engine::paths::expand_home(&raw);
        let abs = absolute_root(&expanded);
        if !resolved_roots.contains(&abs) {
            resolved_roots.push(abs);
        }
    }
    let root = resolved_roots.remove(0);
    let extra_root_paths = resolved_roots;
    let index = index.map(|p| rgy_engine::paths::expand_home(&p));
    let tv_dir = tv_dir.map(|p| {
        let expanded = rgy_engine::paths::expand_home(&p.to_string_lossy());
        std::path::PathBuf::from(expanded)
    });

    // Read RGY_NUM_THREADS once so scan and query widths stay consistent.
    let set = threads.or_else(rgy_par::configured);
    let query_threads = set.unwrap_or_else(rgy_par::workers).max(1);
    let scan_threads = set.unwrap_or(PortableSource::DEFAULT_THREADS).max(1);
    rgy_par::set_workers(query_threads);

    // Fail fast if another daemon owns the endpoint (pipe creation enforces atomicity under races).
    // Services skip this because they take over the pipe name.
    if index_once {
        let known = match listen.split_once(':') {
            Some(("pipe", _)) | Some(("uds", _)) => true,
            None => listen == "stdio",
            _ => false,
        };
        if !known {
            usage(2);
        }
    }
    if !service
        && !has_systemd_listen_fds()
        && let Some(endpoint) = daemon_endpoint(&listen, index_once)
        && a_daemon_answers(&endpoint)
    {
        if index_once {
            rgy_engine::errln!(
                "searchd: a daemon answers on {}: its index is the live one, \
                 and the file on disk is left alone",
                spelled(&endpoint)
            );
            return;
        }
        leave_to_the_daemon_that_is_there(&spelled(&endpoint));
    }

    // Report RUNNING before indexing: SCM/MSI waits 30 s, while initial build can take
    // minutes (measured 2026-11-27: 226 s for 24.1M entries). Argument errors exited above.
    #[cfg(windows)]
    service::running();

    let walk_options = rgy_discovery::ignore::WalkOptions {
        gitignore,
        rgyignore,
        no_symlinks,
        skip_remote_fs,
        profile: exclude_profile,
        excludes,
    };
    let startup = open_index(
        &root,
        index.as_deref(),
        reindex || index_once,
        max_age,
        scan_threads,
        walk_options.clone(),
    );
    let mut extra_ready: Vec<(String, Ready)> = Vec::with_capacity(extra_root_paths.len());
    for extra in &extra_root_paths {
        extra_ready.push((
            extra.clone(),
            open_index(
                extra,
                None,
                reindex || index_once,
                max_age,
                scan_threads,
                walk_options.clone(),
            ),
        ));
    }
    // `--index-once` exits right after building; unsaved indexes are fatal (no live daemon keeps them).
    if index_once {
        if !startup.saved || extra_ready.iter().any(|(_, r)| !r.saved) {
            rgy_engine::errln!(
                "searchd: --index-once wrote no index — the tree was walked and nothing was saved (exit 2)"
            );
            std::process::exit(2);
        }
        return;
    }
    // Content index lives at `<index>.content/`, matching the CLI.
    let content_dir = {
        let root_path = std::path::PathBuf::from(&root);
        let base = match index.as_deref() {
            Some(p) => std::path::PathBuf::from(p),
            None => persist::index_path_with(&root_path, &walk_options),
        };
        base.with_extension("content")
    };
    let mut live = Live::with_root(startup.index, root.as_bytes());
    live.set_walk_options(walk_options.clone());
    let mut extra_roots = Vec::with_capacity(extra_ready.len());
    let mut extra_watches = Vec::with_capacity(extra_ready.len());
    for (extra_path, ready) in extra_ready {
        let mut extra_live = Live::with_root(ready.index, extra_path.as_bytes());
        extra_live.set_walk_options(walk_options.clone());
        extra_roots.push(ExtraRoot {
            root: extra_path.into_bytes(),
            live: std::sync::RwLock::new(extra_live),
        });
        extra_watches.push((ready.journal, ready.watermark, ready.relist));
    }
    #[cfg(windows)]
    let home = home.unwrap_or_else(environment_home);
    #[cfg(not(windows))]
    let home = environment_home();
    let (tv_sync_tx, tv_sync_rx) = if tv_dir
        .as_ref()
        .is_some_and(|dir| dir.join("manifest.tvm").is_file())
    {
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let ctx = std::sync::Arc::new(Ctx {
        root: root.as_bytes().to_vec(),
        home,
        tv_dir,
        tv_store: std::sync::RwLock::new(None),
        tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
        tv_sync_tx,
        live: std::sync::RwLock::new(live),
        catch_up: std::sync::atomic::AtomicU8::new(match startup.catch_up {
            CatchUp::Replayed => CATCH_UP_REPLAYED,
            CatchUp::Relisted => CATCH_UP_RELISTED,
        }),
        feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
        changed: Changed::new(),
        content: std::sync::Mutex::new(None),
        wants_content: std::sync::atomic::AtomicBool::new(false),
        sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
        sessions_next: std::sync::atomic::AtomicU64::new(0),
        extra_roots,
    });

    // Arm the watch feed before relisting so concurrent changes are not missed by both.
    let armed = spawn_watch(&ctx, &startup.journal, startup.watermark);
    if let Some(store_dir) = ctx.tv_dir.clone()
        && store_dir.join("manifest.tvm").is_file()
    {
        let warm_ctx = std::sync::Arc::clone(&ctx);
        if let Err(e) = std::thread::Builder::new()
            .name(String::from("rgy-tv-warm"))
            .spawn(move || {
                match rgx_core::tv_runtime::MappedStore::open(
                    &store_dir,
                    rgx_core::tv_runtime::PoolLimits::default(),
                ) {
                    Ok(store) => {
                        if let Err(e) = store.warm() {
                            rgy_engine::errln!("searchd: tv MappedStore::warm failed: {e}");
                        } else if let Ok(mut g) = warm_ctx.tv_store.write()
                            && g.is_none()
                        {
                            *g = Some(std::sync::Arc::new(store));
                        }
                    }
                    Err(e) => {
                        rgy_engine::errln!("searchd: tv MappedStore::open failed: {e}");
                    }
                }
            })
        {
            rgy_engine::errln!("searchd: cannot spawn tv warm thread: {e}");
        }
    }
    if armed.recv_timeout(FEED_ARM_WAIT).is_err() {
        rgy_engine::errln!(
            "searchd: the live feed is not armed yet: a change may be missed while it opens"
        );
    }
    if startup.relist {
        // Relist before answering so status=Relisted reflects an actual walk.
        let (listed, stats) = {
            let live = ctx.live.read().unwrap();
            list_all(&live, root.as_bytes())
        };
        {
            let mut live = ctx.live.write().unwrap();
            apply_all(&mut live, listed);
        }
        rgy_engine::errln!(
            "searchd: the tree was walked again and diffed (folders={}, skipped_dead={}, skipped_excluded={}, elapsed_ms={})",
            stats.folders,
            stats.skipped_dead,
            stats.skipped_excluded,
            stats.elapsed_ms
        );
    }
    for (idx, (journal, watermark, relist)) in extra_watches.into_iter().enumerate() {
        let extra_root = ctx.extra_roots[idx].root.clone();
        let armed = spawn_watch_root(&ctx, extra_root.clone(), Some(idx), &journal, watermark);
        if armed.recv_timeout(FEED_ARM_WAIT).is_err() {
            rgy_engine::errln!(
                "searchd: the live feed is not armed yet for extra root: a change may be missed while it opens"
            );
        }
        if relist {
            let (listed, stats) = {
                let live = ctx.extra_roots[idx].live.read().unwrap();
                list_all(&live, &extra_root)
            };
            {
                let mut live = ctx.extra_roots[idx].live.write().unwrap();
                apply_all(&mut live, listed);
            }
            rgy_engine::errln!(
                "searchd: extra root walked again and diffed (folders={}, skipped_dead={}, skipped_excluded={}, elapsed_ms={})",
                stats.folders,
                stats.skipped_dead,
                stats.skipped_excluded,
                stats.elapsed_ms
            );
        }
    }

    spawn_trim(&ctx);

    spawn_content(&ctx, content_dir);

    if let Some(rx) = tv_sync_rx {
        spawn_tv_sync(&ctx, rx);
    }

    match listen.split_once(':') {
        None if listen == "stdio" => {
            let stdin = std::io::stdin();
            run_stream(stdin.lock(), rgy_engine::console::stdout(), &ctx, serve);
        }
        Some(("uds", path)) => serve_uds(path, &ctx, serve, idle_timeout),
        Some(("pipe", name)) => serve_pipe(name, &ctx, serve),
        _ => usage(2),
    }
}

fn environment_home() -> String {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default()
}

/// Canonical absolute root with Windows `\\?\` stripped (keeping `\\` for UNC paths).
fn absolute_root(root: &str) -> String {
    let path = std::path::Path::new(root);
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let resolved = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    let text = resolved.as_os_str().to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
}

struct Ready {
    index: Index,
    catch_up: CatchUp,
    /// True when the tree must be walked and diffed before answering.
    relist: bool,
    journal: Journal,
    /// Journal position saved in index header `event_id` (0 = none).
    watermark: u64,
    /// True if this startup persisted the index to disk.
    saved: bool,
}

/// OS change-journal state for resume decisions (Windows USN; empty elsewhere).
#[derive(Clone, Copy)]
struct Journal {
    /// Journal identity (0 = none); changes if deleted and recreated.
    #[cfg_attr(not(windows), allow(dead_code))]
    id: u64,
    head: u64,
    lowest: u64,
    /// Empty if available; otherwise why no journal could be opened.
    reason: &'static str,
    /// Win32 error code (0 = none).
    code: u32,
}

impl Journal {
    fn none_with(reason: &'static str, code: u32) -> Journal {
        Journal {
            id: 0,
            head: 0,
            lowest: 0,
            reason,
            code,
        }
    }

    /// True if `position` is still within `[lowest, head]` (not wrapped or recreated).
    fn covers(&self, position: u64) -> bool {
        self.head != 0 && position >= self.lowest && position <= self.head
    }

    fn gap_note(&self) -> String {
        if self.head != 0 {
            return String::new();
        }
        let mut note = String::from(" — no change journal: ");
        note.push_str(self.reason);
        if self.code != 0 {
            note.push_str(&format!(" (win32 error {})", self.code));
        }
        note.push_str(", so the changes made since the index was built are not in it");
        note
    }
}

#[cfg(windows)]
impl Journal {
    /// Query the volume's USN journal, preserving the failure cause (e.g. `ERROR_ACCESS_DENIED`).
    fn open(root: &[u8]) -> Journal {
        let Ok(path) = std::str::from_utf8(root) else {
            return Journal::none_with("the root is not a UTF-8 path", 0);
        };
        let Some(vol_root) = std::path::Path::new(path)
            .ancestors()
            .last()
            .and_then(|p| p.to_str())
        else {
            return Journal::none_with("the root has no volume root to name", 0);
        };
        let volume = match rgy_discovery_windows::volume::Volume::open(vol_root) {
            Ok(volume) => volume,
            Err(e) => {
                return Journal::none_with(
                    "the volume would not open; a volume handle on Windows needs the rights an elevated process has",
                    volume_error_code(&e),
                );
            }
        };
        let j = match volume.query_usn_journal() {
            Ok(j) => j,
            Err(e) => {
                return Journal::none_with("the journal would not answer", volume_error_code(&e));
            }
        };
        Journal {
            id: j.usn_journal_id,
            head: j.next_usn.max(0) as u64,
            lowest: j.lowest_valid_usn.max(0) as u64,
            reason: "",
            code: 0,
        }
    }
}

#[cfg(windows)]
fn volume_error_code(e: &rgy_discovery_windows::volume::VolumeError) -> u32 {
    use rgy_discovery_windows::volume::VolumeError;
    match e {
        VolumeError::Open { code, .. } => *code,
        VolumeError::IoControl { code, .. } => *code,
        VolumeError::JournalUnavailable { code } => *code,
    }
}

#[cfg(not(windows))]
impl Journal {
    /// No journal: inotify and kqueue keep no history to replay.
    fn open(_root: &[u8]) -> Journal {
        Journal::none_with("this platform keeps no change history", 0)
    }
}

fn age_of(idx: &Index) -> u64 {
    (now_secs() as u64).saturating_sub(idx.synced_at as u64)
}

/// Startup action for an age-accepted saved index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Startup {
    Replay(u64),
    Reuse,
    Rebuild,
}

fn startup_plan(watermark: u64, journal: &Journal) -> Startup {
    if watermark == 0 || journal.head == 0 {
        Startup::Reuse
    } else if journal.covers(watermark) {
        Startup::Replay(watermark)
    } else {
        Startup::Rebuild
    }
}

/// Load a usable saved index (replaying or relisting as needed), or walk and build one.
fn open_index(
    root: &str,
    index: Option<&str>,
    reindex: bool,
    max_age: Option<Duration>,
    threads: usize,
    walk_options: rgy_discovery::ignore::WalkOptions,
) -> Ready {
    let root_path = std::path::PathBuf::from(root);
    let index_path = match index {
        Some(p) => std::path::PathBuf::from(p),
        None => persist::index_path_with(&root_path, &walk_options),
    };
    let journal = Journal::open(root.as_bytes());

    if !reindex {
        match persist::load_for(&root_path, &index_path, max_age) {
            Ok(idx) => {
                let watermark = idx.event_id;
                match startup_plan(watermark, &journal) {
                    Startup::Replay(at) => {
                        // Resume from watermark; `--max-age` still caps how old the base walk may be.
                        rgy_engine::errln!(
                            "searchd: reusing index {} ({}, built {}) — resuming the change journal at {}",
                            index_path.display(),
                            rgy_engine::counted(idx.n, "{} entry", "{} entries"),
                            persist::age_text(age_of(&idx)),
                            at
                        );
                        idx.prefault();
                        return Ready {
                            index: idx,
                            catch_up: CatchUp::Replayed,
                            relist: false,
                            journal,
                            watermark: at,
                            saved: false,
                        };
                    }
                    Startup::Reuse => {
                        rgy_engine::errln!(
                            "searchd: reusing index {} ({}, built {}){}",
                            index_path.display(),
                            rgy_engine::counted(idx.n, "{} entry", "{} entries"),
                            persist::age_text(age_of(&idx)),
                            journal.gap_note()
                        );
                        idx.prefault();
                        return Ready {
                            index: idx,
                            catch_up: CatchUp::Relisted,
                            relist: true,
                            journal,
                            watermark: 0,
                            saved: false,
                        };
                    }
                    Startup::Rebuild => {
                        rgy_engine::errln!(
                            "searchd: rebuilding — the change journal no longer covers the saved position ({watermark}); the tree is walked again"
                        );
                    }
                }
            }
            Err(why) => rgy_engine::errln!("searchd: rebuilding — {why}"),
        }
    }

    let source =
        rgy_discovery_dispatch::source_for_with(root.as_bytes().to_vec(), threads, walk_options);
    rgy_engine::errln!(
        "searchd: walking the tree with the {} backend",
        source.backend_name()
    );
    let cancel = interrupt::cancel_on_interrupt();
    let started = Instant::now();
    let last_report = std::sync::atomic::AtomicU64::new(0);
    let listings = match source.enumerate_cancellable(&cancel, &|p| {
        let now = started.elapsed().as_millis() as u64;
        let prev = last_report.load(std::sync::atomic::Ordering::Relaxed);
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
            rgy_engine::errln!("searchd: scanning… {}", interrupt::line(p));
        }
    }) {
        Ok(l) => l,
        Err(Cancelled) => {
            rgy_engine::errln!("searchd: scan cancelled — no index written, exiting");
            std::process::exit(2);
        }
    };
    // Watermark stays at walk start because only the base index (not the overlay) is saved;
    // `--max-age` bounds drift until overlay persistence exists.
    let watermark = journal.head;
    // Optional priority rules file at `<index>.rules`.
    let (rules, why) = rgy_name_core::rules::Rules::beside(&index_path);
    if let Some(why) = why {
        rgy_engine::errln!("searchd: {why}");
    }
    let mut idx = Index::build_with_rules(listings, watermark, now_secs(), root.as_bytes(), &rules);
    let saved = match persist::save(&mut idx, &root_path, &index_path) {
        Ok(saved) => {
            rgy_engine::errln!(
                "searchd: indexed {} → {}",
                rgy_engine::counted(idx.n, "{} entry", "{} entries"),
                saved.index.display()
            );
            // Replace the anonymous build mmap with a file-backed mapping so the OS can evict clean pages.
            if let Some(mapped) = Index::load(&saved.index) {
                // Swap only if the on-disk file matches what we just built.
                if mapped.n == idx.n && mapped.bytes() == idx.bytes() {
                    idx = mapped;
                }
            }
            true
        }
        Err(e) => {
            rgy_engine::errln!(
                "searchd: could not save index to {}: {e}",
                index_path.display()
            );
            false
        }
    };
    // The handler was the scan's and the save's. A daemon that serves on is
    // neither, and a Ctrl-C at it means what it always meant.
    interrupt::restore();
    Ready {
        index: idx,
        catch_up: CatchUp::Relisted,
        relist: false,
        journal,
        watermark,
        saved,
    }
}
const MAX_REQUEST_LINE_BYTES: usize = 4 * 1024 * 1024;

fn read_line_capped(
    input: &mut impl BufRead,
    out: &mut String,
    max_bytes: usize,
) -> std::io::Result<Option<bool>> {
    out.clear();
    let mut raw = Vec::new();
    loop {
        let avail = input.fill_buf()?;
        if avail.is_empty() {
            return if raw.is_empty() {
                Ok(None)
            } else {
                *out = String::from_utf8_lossy(&raw).into_owned();
                Ok(Some(true))
            };
        }
        if let Some(nl) = avail.iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            if raw.len() + take > max_bytes {
                input.consume(take);
                return Ok(Some(false));
            }
            raw.extend_from_slice(&avail[..take]);
            input.consume(take);
            *out = String::from_utf8_lossy(&raw).into_owned();
            return Ok(Some(true));
        }
        let avail_len = avail.len();
        if raw.len() + avail_len > max_bytes {
            input.consume(avail_len);
            loop {
                let rest = input.fill_buf()?;
                if rest.is_empty() {
                    break;
                }
                if let Some(nl) = rest.iter().position(|&b| b == b'\n') {
                    input.consume(nl + 1);
                    break;
                }
                let rlen = rest.len();
                input.consume(rlen);
            }
            return Ok(Some(false));
        }
        raw.extend_from_slice(avail);
        input.consume(avail_len);
    }
}

/// Tracks request activity for `--idle-timeout` hibernation.
struct IdleTracker {
    started: Instant,
    in_flight: std::sync::atomic::AtomicUsize,
    last_activity_ms: std::sync::atomic::AtomicU64,
}

impl IdleTracker {
    #[cfg_attr(windows, allow(dead_code))]
    fn new() -> Self {
        Self {
            started: Instant::now(),
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            last_activity_ms: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn touch(&self) {
        let ms = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.last_activity_ms.store(ms, Ordering::Release);
    }

    fn begin_request(&self) {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        self.touch();
    }

    fn end_request(&self) {
        self.touch();
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
    }

    #[cfg_attr(windows, allow(dead_code))]
    fn is_idle_for(&self, limit: Duration) -> bool {
        if self.in_flight.load(Ordering::Acquire) > 0 {
            return false;
        }
        let now = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let last = self.last_activity_ms.load(Ordering::Acquire);
        Duration::from_millis(now.saturating_sub(last)) >= limit
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn systemd_listen_fds_match(
    listen_pid: Option<&str>,
    listen_fds: Option<&str>,
    my_pid: u32,
) -> bool {
    let Some(pid_s) = listen_pid else {
        return false;
    };
    let Some(fds_s) = listen_fds else {
        return false;
    };
    pid_s.trim().parse::<u32>().ok() == Some(my_pid)
        && fds_s.trim().parse::<u32>().ok().is_some_and(|n| n >= 1)
}

#[cfg(unix)]
fn has_systemd_listen_fds() -> bool {
    systemd_listen_fds_match(
        std::env::var("LISTEN_PID").ok().as_deref(),
        std::env::var("LISTEN_FDS").ok().as_deref(),
        std::process::id(),
    )
}

#[cfg(not(unix))]
fn has_systemd_listen_fds() -> bool {
    false
}

/// Adopt fd 3 when started via systemd socket activation (`SD_LISTEN_FDS_START = 3`).
#[cfg(unix)]
fn take_systemd_uds_listener() -> Option<std::os::unix::net::UnixListener> {
    use std::os::unix::io::FromRawFd;
    if !has_systemd_listen_fds() {
        return None;
    }
    const SD_LISTEN_FDS_START: std::os::unix::io::RawFd = 3;
    // SAFETY: systemd guarantees fd 3 is an open listening Unix stream socket
    // when LISTEN_PID matches our PID and LISTEN_FDS >= 1.
    Some(unsafe { std::os::unix::net::UnixListener::from_raw_fd(SD_LISTEN_FDS_START) })
}

fn run_stream(input: impl BufRead, out: impl Write, ctx: &std::sync::Arc<Ctx>, serve: bool) {
    run_stream_tracked(input, out, ctx, serve, None);
}

/// Write one request's answers, each on its own line: a frame too long for
/// the client's cap is cut to what fits, and what the frames left off comes
/// off the `Done` count, so the terminator counts what was sent. Measured on
/// Linux on 2026-12-26: `--limit 30000` printed nothing, exit 2 — the line was
/// cut, the count was not ("carries 30000 entries and 25890 arrived").
fn write_answers(out: &mut impl Write, responses: Vec<Answer>) {
    let mut left_off = 0usize;
    for answer in responses {
        let answer = match answer {
            Answer::Frame(mut frame) => {
                left_off += frame.cut_to_fit(rgy_proto::MAX_LINE_BYTES - 1);
                if let Response::Done { count } = &mut frame {
                    *count = count.saturating_sub(left_off);
                    left_off = 0;
                }
                Answer::Frame(frame)
            }
            other => other,
        };
        let _ = writeln!(out, "{}", answer.to_json());
    }
}

fn run_stream_tracked(
    mut input: impl BufRead,
    mut out: impl Write,
    ctx: &std::sync::Arc<Ctx>,
    serve: bool,
    idle: Option<&IdleTracker>,
) {
    if serve {
        if let Some(t) = idle {
            t.begin_request();
        }
        serve_stream(input, out, ctx);
        if let Some(t) = idle {
            t.end_request();
        }
        return;
    }
    let mut buf = String::new();
    loop {
        match read_line_capped(&mut input, &mut buf, MAX_REQUEST_LINE_BYTES) {
            Ok(None) | Err(_) => break,
            Ok(Some(false)) => {
                if let Some(t) = idle {
                    t.touch();
                }
                let frame = Response::Error {
                    message: format!("request exceeds {MAX_REQUEST_LINE_BYTES} byte limit"),
                };
                if writeln!(out, "{}", frame.to_json()).is_err() || out.flush().is_err() {
                    break;
                }
                continue;
            }
            Ok(Some(true)) => {}
        }
        // Strip a leading UTF-8 BOM so a client's first JSON request parses.
        let line = buf
            .trim_end_matches(['\r', '\n'])
            .trim_start_matches('\u{feff}');
        if line.trim().is_empty() {
            continue;
        }
        if let Some(t) = idle {
            t.begin_request();
        }
        let responses = match Request::from_json(line) {
            None => vec![Answer::Frame(Response::Error {
                message: "malformed request".into(),
            })],
            Some(req) => handle(req, ctx),
        };
        if let Some(t) = idle {
            t.end_request();
        }
        write_answers(&mut out, responses);
        let _ = out.flush();
    }
}

fn handle(req: Request, ctx: &Ctx) -> Vec<Answer> {
    warm_stop();
    let t0 = Instant::now();
    let mut responses = Vec::new();
    match req {
        Request::Status => {
            responses.push(Answer::Line(status_frame(ctx)));
        }
        Request::Search {
            q,
            limit,
            session,
            phases,
        } => match Alternatives::parse(&q, &ctx.home) {
            Err(e) => responses.push(Answer::Frame(Response::Error { message: e })),
            Ok(alts) => {
                for w in &alts.warnings {
                    responses.push(Answer::Frame(Response::Warning { message: w.clone() }));
                }
                let live_guard = ctx.live.read().unwrap();
                let searcher = Searcher { live: &live_guard };
                let single = match alts.alts.as_slice() {
                    [one] => Some(&one.tokens),
                    _ => None,
                };
                let mut buf = Vec::new();
                let (wire, session) = if ctx.extra_roots.is_empty() {
                    let session = match session {
                        Some(id) if id >= Ctx::DAEMON_SESSIONS => {
                            if ctx.has_session(id) {
                                Some(id)
                            } else {
                                ctx.new_session()
                            }
                        }
                        Some(id) => Some(id),
                        None => ctx.new_session(),
                    };
                    let hits = match session {
                        Some(id) => ctx.search_with_session(id, &searcher, &alts.alts, limit),
                        None => searcher.search_alternatives(&alts.alts, limit),
                    };
                    let root_text = rgy_engine::console::spell(&ctx.root);
                    let wire = hits
                        .iter()
                        .map(|h| {
                            format_hit_path(
                                &root_text,
                                &live_guard,
                                h,
                                single.map(|s| s.as_slice()),
                                &mut buf,
                            )
                        })
                        .collect();
                    (wire, session)
                } else {
                    let mut combined: Vec<WireHit> = Vec::new();
                    let root_text = rgy_engine::console::spell(&ctx.root);
                    for h in searcher.search_alternatives(&alts.alts, limit) {
                        combined.push(format_hit_path(
                            &root_text,
                            &live_guard,
                            &h,
                            single.map(|s| s.as_slice()),
                            &mut buf,
                        ));
                    }
                    drop(live_guard);
                    for extra in &ctx.extra_roots {
                        let extra_guard = extra.live.read().unwrap();
                        let extra_searcher = Searcher { live: &extra_guard };
                        let extra_text = rgy_engine::console::spell(&extra.root);
                        for h in extra_searcher.search_alternatives(&alts.alts, limit) {
                            combined.push(format_hit_path(
                                &extra_text,
                                &extra_guard,
                                &h,
                                single.map(|s| s.as_slice()),
                                &mut buf,
                            ));
                        }
                    }
                    combined.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.path.cmp(&b.path)));
                    combined.truncate(limit);
                    (combined, None)
                };
                let count = wire.len();
                let took = t0.elapsed().as_micros() as u64;
                responses.push(Answer::Frame(Response::Hits {
                    hits: wire,
                    took_us: took,
                    complete: rgy_proto::name_answer_is_complete(count, limit),
                    // Marks this as phase 1 of 2 (distinct from `complete`, which reflects `limit`).
                    first_phase: phases,
                    session,
                }));
                responses.push(Answer::Frame(Response::Done { count }));
            }
        },
        Request::Grep {
            q,
            limit,
            multiline,
            dot_all,
        } => responses.extend(grep_with_options(&q, limit, multiline, dot_all, ctx)),
        Request::Content {
            q,
            paths,
            limit,
            multiline,
            dot_all,
        } => responses.extend(scoped_content_with_options(
            &q, &paths, limit, multiline, dot_all, ctx,
        )),
        Request::Resolve { path } => responses.push(resolve(&path, ctx)),
        Request::Retrieve { .. } => responses.push(Answer::Frame(Response::Error {
            message: "this daemon answers the name index; the retrieval is served by the retrieval daemon"
                .to_string(),
        })),
    }
    keep_warm(Duration::from_millis(250));
    responses
}

fn format_hit_path(
    root_text: &str,
    live: &Live,
    h: &Hit,
    single: Option<&[rgy_name_core::name_query::Token]>,
    buf: &mut Vec<u8>,
) -> WireHit {
    let (full, name) = match &h.over {
        Some(path) => {
            let text = rgy_engine::console::spell(path);
            let name = text.rsplit(['/', '\\']).next().unwrap_or(&text).to_string();
            (text.replace('/', std::path::MAIN_SEPARATOR_STR), name)
        }
        None => {
            live.base.path(h.idx as usize, buf);
            let rel = rgy_engine::console::spell(buf);
            buf.clear();
            let name = rel.rsplit(['/', '\\']).next().unwrap_or(&rel).to_string();
            let rel = rel.replace('/', std::path::MAIN_SEPARATOR_STR);
            let mut full = root_text.to_string();
            let rel = rel.trim_start_matches(['/', '\\']);
            if !rel.is_empty() {
                if !full.ends_with(['/', '\\']) {
                    full.push(std::path::MAIN_SEPARATOR);
                }
                full.push_str(rel);
            }
            (full, name)
        }
    };
    let span = match single {
        Some(tokens) => rgy_name_core::name_query::matched_chars(name.as_bytes(), tokens),
        None => Vec::new(),
    };
    let folder = is_folder(live, h);
    let cloud = is_cloud(live, h);
    WireHit {
        path: full,
        score: h.score(),
        span,
        folder,
        cloud,
    }
}

fn is_folder(live: &Live, hit: &Hit) -> bool {
    match &hit.over {
        Some(path) => live
            .over
            .get(path.as_slice())
            .map_or_else(|| spelled_as_folder(path), |o| o.kind & 3 == KIND_DIR),
        None => live.base.kind()[hit.idx as usize] & 3 == KIND_DIR,
    }
}

fn is_cloud(live: &Live, hit: &Hit) -> bool {
    let flag = rgy_discovery::walk::FLAG_CLOUD;
    match &hit.over {
        Some(path) => live
            .over
            .get(path.as_slice())
            .is_some_and(|o| o.kind & flag != 0),
        None => live.base.kind()[hit.idx as usize] & flag != 0,
    }
}

fn spelled_as_folder(path: &[u8]) -> bool {
    matches!(path.last(), Some(b'/') | Some(b'\\'))
}

/// Content search scoped to `paths`: uses the `--tv-dir` pack store if enabled,
/// otherwise runs direct/adapter matching via `rgy_adapters::Adapters`.
#[cfg(test)]
fn scoped_content(q: &str, paths: &[String], limit: usize, ctx: &Ctx) -> Vec<Answer> {
    scoped_content_with_options(q, paths, limit, false, false, ctx)
}

fn scoped_content_with_options(
    q: &str,
    paths: &[String],
    limit: usize,
    multiline: bool,
    dot_all: bool,
    ctx: &Ctx,
) -> Vec<Answer> {
    let t0 = Instant::now();
    let home = ctx.home.clone();
    let alts = match Alternatives::parse(q, &home) {
        Ok(a) => a,
        Err(e) => return vec![Answer::Frame(Response::Error { message: e })],
    };
    let mut out: Vec<Answer> = alts
        .warnings
        .iter()
        .map(|w| Answer::Frame(Response::Warning { message: w.clone() }))
        .collect();
    // Fail closed when every alternative was rejected (e.g. unknown `type:` or invalid `re:`).
    let refused_every = !alts.alts.is_empty() && alts.alts.iter().all(|a| a.never);
    if refused_every {
        out.push(Answer::Frame(Response::GrepFiles {
            files: Vec::new(),
            took_us: t0.elapsed().as_micros() as u64,
            complete: true,
            skipped: 0,
            skips: Vec::new(),
        }));
        out.push(Answer::Frame(Response::Done { count: 0 }));
        return out;
    }
    let (pattern, mode, q_ml, q_dot) = alts
        .alts
        .iter()
        .filter(|a| !a.never)
        .find_map(|a| {
            a.grep
                .as_ref()
                .map(|p| (p.clone(), a.grep_mode, a.multiline, a.dot_all))
        })
        .unwrap_or_else(|| {
            (
                q.to_string(),
                rgy_name_core::name_query::GrepMode::Literal,
                false,
                false,
            )
        });
    let effective_dot = dot_all || q_dot;
    let effective_ml = multiline || q_ml || effective_dot;

    let scope: Vec<Vec<u8>> = paths.iter().map(|p| p.as_bytes().to_vec()).collect();
    if scope.is_empty() {
        out.push(Answer::Frame(Response::GrepFiles {
            files: Vec::new(),
            took_us: t0.elapsed().as_micros() as u64,
            complete: true,
            skipped: 0,
            skips: Vec::new(),
        }));
        out.push(Answer::Frame(Response::Done { count: 0 }));
        return out;
    }

    // 1. The pack store (bypassed for multiline, fuzzy, jpath, and fact queries).
    let needs_direct = effective_ml
        || matches!(
            mode,
            rgy_name_core::name_query::GrepMode::Fuzzy
                | rgy_name_core::name_query::GrepMode::JsonPath
                | rgy_name_core::name_query::GrepMode::Fact
        );
    if !needs_direct && ctx.tv_dir.is_some() {
        let case_insensitive = !pattern.chars().any(char::is_uppercase)
            && mode != rgy_name_core::name_query::GrepMode::Symbol;
        return match ctx_grep_tv(ctx, &pattern, mode, case_insensitive) {
            Ok(fs) => {
                // Filter by scope before applying `limit`. Match both raw and canonicalized paths so
                // Windows 8.3 short names (`RUNNER~1`) hit canonicalized store keys.
                let resolved: Vec<Vec<u8>> = scope
                    .iter()
                    .map(|p| rgy_discovery::file::canonicalize(p).unwrap_or_else(|| p.clone()))
                    .collect();
                let exact_targets: std::collections::HashSet<&[u8]> = scope
                    .iter()
                    .chain(resolved.iter())
                    .map(|s| s.as_slice())
                    .collect();
                let normalized_targets: std::collections::HashSet<String> = scope
                    .iter()
                    .chain(resolved.iter())
                    .map(|s| norm_same_path_key(s))
                    .collect();
                let files: Vec<GrepFile> = fs
                    .into_iter()
                    .filter(|f| {
                        let path = f.path.as_bytes();
                        exact_targets.contains(path)
                            || normalized_targets.contains(&norm_same_path_key(path))
                    })
                    .take(limit)
                    .map(|f| GrepFile {
                        path: platform_path(f.path.as_bytes()),
                        lines: f.lines.into_iter().map(|(n, t)| (n as usize, t)).collect(),
                    })
                    .collect();
                let count = files.len();
                out.push(Answer::Frame(Response::GrepFiles {
                    files,
                    took_us: t0.elapsed().as_micros() as u64,
                    // `complete` still tracks `limit` even though the store scanned the whole scope.
                    complete: rgy_proto::name_answer_is_complete(count, limit),
                    skipped: 0,
                    skips: Vec::new(),
                }));
                out.push(Answer::Frame(Response::Done { count }));
                out
            }
            Err(e) => vec![Answer::Frame(Response::Error {
                message: format!("tv store: {e}"),
            })],
        };
    }

    let g = match Grep::new_with_options(&pattern, mode, effective_ml, effective_dot) {
        Ok(g) => g,
        Err(e) => {
            // Match whole-tree grep: an uncompilable pattern emits Warning + empty answer, not Error.
            out.push(Answer::Frame(Response::Warning { message: e }));
            out.push(Answer::Frame(Response::GrepFiles {
                files: Vec::new(),
                took_us: t0.elapsed().as_micros() as u64,
                complete: true,
                skipped: 0,
                skips: Vec::new(),
            }));
            out.push(Answer::Frame(Response::Done { count: 0 }));
            return out;
        }
    };

    // Direct read through the shared adapter registry.
    let res = content::verify_paths_with(&g, &scope, limit, Some(&rgy_adapters::Adapters));
    if let Some(why) = res.error.clone() {
        // Lane panicked; return the error instead of pretending the scan succeeded.
        return vec![Answer::Frame(Response::Error { message: why })];
    }
    let scanned_complete = res.complete;
    let (mut skipped, mut skips) =
        unread_files(scope.len(), res.read, scanned_complete, &res.skipped);
    if res.oversized > 0 {
        skipped += res.oversized;
        skips.push(rgy_proto::Skip {
            count: res.oversized,
            reason: content::SKIP_TOO_LARGE.to_string(),
            path: None,
        });
    }
    let mut files: Vec<GrepFile> = Vec::new();
    for f in res.files {
        files.push(GrepFile {
            path: platform_path(&f.path),
            lines: f.lines,
        });
    }

    let count = files.len();
    let complete = content_answer_is_complete(count, limit, scanned_complete, skipped);
    out.push(Answer::Frame(Response::GrepFiles {
        files,
        took_us: t0.elapsed().as_micros() as u64,
        complete,
        skipped,
        skips,
    }));
    out.push(Answer::Frame(Response::Done { count }));
    out
}

/// Convert internal `/`-separated paths to the platform separator.
fn platform_path(path: &[u8]) -> String {
    rgy_engine::console::spell(path).replace('/', std::path::MAIN_SEPARATOR_STR)
}

fn norm_same_path_key(p: &[u8]) -> String {
    let s = rgy_engine::console::spell(p).replace('\\', "/");
    let s = s.trim_start_matches("./").trim_end_matches('/');
    // Fold case only on Windows.
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s.to_owned()
    }
}

fn norm_scope_key(p: &[u8]) -> String {
    let s = rgy_engine::console::spell(p).replace('\\', "/");
    let s = s.trim_start_matches("./");
    let s = if s == "/" { s } else { s.trim_end_matches('/') };
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s.to_owned()
    }
}

fn norm_key_in_scope(s: &str, p: &str) -> bool {
    if s.is_empty() || s == "." || s == "/" {
        return true;
    }
    p == s || p.strip_prefix(s).is_some_and(|rest| rest.starts_with('/'))
}

/// Whether `path` matches `scope` or lies beneath it as a directory entry.
#[cfg(test)]
fn path_in_scope(scope: &[u8], path: &[u8]) -> bool {
    let s = norm_scope_key(scope);
    let p = norm_scope_key(path);
    norm_key_in_scope(&s, &p)
}

fn resolve_in(live: &Live, root: &[u8], path: &str) -> Option<Answer> {
    let norm_input: Vec<u8> = path
        .as_bytes()
        .iter()
        .map(|&b| if b == b'\\' { b'/' } else { b })
        .collect();
    let disk_path = on_disk(root, &norm_input);
    if let Some(oent) = live.over.get(&disk_path) {
        let folder = (oent.kind & 3) == rgy_discovery::walk::KIND_DIR;
        return Some(Answer::Frame(Response::Resolved {
            path: platform_path(&disk_path),
            folder,
            backend: 0,
        }));
    }
    let index = &live.base;
    let lookup = rgy_name_core::lookup::Lookup::new(index);
    let entry = index.lookup(path.as_bytes())?;
    if live.is_dead(entry) {
        return None;
    }
    let kind = index.kind()[entry as usize] & 3;
    let folder = kind == rgy_discovery::walk::KIND_DIR;
    let backend = if folder {
        lookup.folder_backend(entry).map_or(0, |b| b.id())
    } else {
        match index.parent()[entry as usize] {
            0 => 0,
            d => lookup
                .folder_backend(index.dir_entry()[d as usize])
                .map_or(0, |b| b.id()),
        }
    };
    let rel = rgy_engine::console::spell(&lookup.file_path(entry));
    let rel = rel.trim_start_matches(['/', '\\']);
    let mut full = rgy_engine::console::spell(root);
    if !rel.is_empty() {
        if !full.ends_with(['/', '\\']) {
            full.push('/');
        }
        full.push_str(rel);
    }
    Some(Answer::Frame(Response::Resolved {
        path: platform_path(full.as_bytes()),
        folder,
        backend,
    }))
}

fn resolve(path: &str, ctx: &Ctx) -> Answer {
    {
        let live_guard = ctx.live.read().unwrap();
        if let Some(ans) = resolve_in(&live_guard, &ctx.root, path) {
            return ans;
        }
    }
    for extra in &ctx.extra_roots {
        let live_guard = extra.live.read().unwrap();
        if let Some(ans) = resolve_in(&live_guard, &extra.root, path) {
            return ans;
        }
    }
    Answer::Frame(Response::Error {
        message: format!("no entry at {path}"),
    })
}

/// Group unread files (explicit skips with paths, budget-exhausted count without paths).
/// Excludes files omitted solely due to the caller's `limit`.
fn unread_files(
    candidates: usize,
    read: usize,
    complete: bool,
    skipped: &[rgy_name_core::content::Skipped],
) -> (usize, Vec<rgy_proto::Skip>) {
    let never_reached = if complete {
        0
    } else {
        candidates.saturating_sub(read)
    };
    // Group named skips by reason to keep wire output compact.
    let mut groups: Vec<(String, usize, Option<String>)> = Vec::new();
    for s in skipped {
        let path = Some(platform_path(&s.path));
        match groups.iter_mut().find(|(reason, _, _)| reason == s.reason) {
            Some((_, count, first)) => {
                *count += 1;
                if first.is_none() {
                    *first = path;
                }
            }
            None => groups.push((s.reason.to_string(), 1, path)),
        }
    }
    let mut out: Vec<rgy_proto::Skip> = groups
        .into_iter()
        .map(|(reason, count, path)| rgy_proto::Skip {
            reason,
            count,
            path,
        })
        .collect();
    if never_reached > 0 {
        out.push(rgy_proto::Skip {
            reason: "the search's budget ran out before it reached them".to_string(),
            count: never_reached,
            path: None,
        });
    }
    (never_reached + skipped.len(), out)
}

/// True iff the limit did not cut the answer, the scan finished, and nothing was skipped.
fn content_answer_is_complete(
    count: usize,
    limit: usize,
    scanned_complete: bool,
    skipped: usize,
) -> bool {
    rgy_proto::name_answer_is_complete(count, limit) && scanned_complete && skipped == 0
}

#[cfg(test)]
fn grep(q: &str, limit: usize, ctx: &Ctx) -> Vec<Answer> {
    grep_with_options(q, limit, false, false, ctx)
}

fn grep_with_options(
    q: &str,
    limit: usize,
    multiline: bool,
    dot_all: bool,
    ctx: &Ctx,
) -> Vec<Answer> {
    let t0 = Instant::now();
    let mut files: Vec<GrepFile> = Vec::new();
    let alts_parsed = Alternatives::parse(q, &ctx.home);
    let query_wants_direct = alts_parsed.as_ref().is_ok_and(|a| {
        a.alts.iter().any(|x| {
            !x.never
                && (x.multiline
                    || x.dot_all
                    || matches!(
                        x.grep_mode,
                        rgy_name_core::name_query::GrepMode::Fuzzy
                            | rgy_name_core::name_query::GrepMode::JsonPath
                            | rgy_name_core::name_query::GrepMode::Fact
                    ))
        })
    });
    let any_direct = multiline || dot_all || query_wants_direct;
    // TV pack store answers when the daemon was given one and direct-only modes are not requested.
    if !any_direct && ctx.tv_dir.is_some() {
        let mut out: Vec<Answer> = Vec::new();
        match alts_parsed {
            Ok(alts) => {
                // Forward parse warnings on the store route too so behavior matches direct grep.
                for w in &alts.warnings {
                    out.push(Answer::Frame(Response::Warning { message: w.clone() }));
                }
                let mut seen_paths = std::collections::HashSet::new();
                for alt in &alts.alts {
                    if alt.never {
                        continue;
                    }
                    if files.len() >= limit {
                        break;
                    }
                    let pat = alt.grep.clone().unwrap_or_else(|| q.to_string());
                    let mode = if alt.grep.is_some() {
                        alt.grep_mode
                    } else {
                        rgy_name_core::name_query::GrepMode::Literal
                    };
                    let case_insensitive = !pat.chars().any(char::is_uppercase)
                        && mode != rgy_name_core::name_query::GrepMode::Symbol;
                    match ctx_grep_tv(ctx, &pat, mode, case_insensitive) {
                        Ok(fs) => {
                            for f in fs {
                                if files.len() >= limit {
                                    break;
                                }
                                if !alt.matches_tv_path(f.path.as_bytes()) {
                                    continue;
                                }
                                let p = platform_path(f.path.as_bytes());
                                if !seen_paths.insert(p.clone()) {
                                    continue;
                                }
                                files.push(GrepFile {
                                    path: p,
                                    lines: f
                                        .lines
                                        .into_iter()
                                        .map(|(n, t)| (n as usize, t))
                                        .collect(),
                                });
                            }
                        }
                        Err(e) => {
                            return vec![Answer::Frame(Response::Error {
                                message: format!("tv store: {e}"),
                            })];
                        }
                    }
                }
            }
            Err(e) => return vec![Answer::Frame(Response::Error { message: e })],
        }
        let count = files.len();
        let took = t0.elapsed().as_micros() as u64;
        out.push(Answer::Frame(Response::GrepFiles {
            files,
            took_us: took,
            complete: rgy_proto::name_answer_is_complete(count, limit),
            skipped: 0,
            skips: Vec::new(),
        }));
        out.push(Answer::Frame(Response::Done { count }));
        return out;
    }
    match alts_parsed {
        Err(e) => vec![Answer::Frame(Response::Error { message: e })],
        Ok(alts) => {
            let mut out = Vec::new();
            for w in &alts.warnings {
                out.push(Answer::Frame(Response::Warning { message: w.clone() }));
            }
            let mut jobs: Vec<(
                String,
                rgy_name_core::name_query::GrepMode,
                bool,
                bool,
                Query,
            )> = Vec::new();
            for alt in &alts.alts {
                let job_dot = dot_all || alt.dot_all;
                let job_ml = multiline || alt.multiline || job_dot;
                match &alt.grep {
                    Some(pat) => jobs.push((
                        pat.clone(),
                        alt.grep_mode,
                        job_ml,
                        job_dot,
                        alt.clone_for_scan(),
                    )),
                    None => jobs.push((
                        q.to_string(),
                        rgy_name_core::name_query::GrepMode::Literal,
                        job_ml,
                        job_dot,
                        alt.clone_for_scan(),
                    )),
                }
            }
            let mut complete = true;
            let mut skipped = 0usize;
            let mut skips: Vec<rgy_proto::Skip> = Vec::new();
            let mut refused: Vec<String> = Vec::new();
            for (pat, mode, job_ml, job_dot, filt) in jobs {
                let g = match Grep::new_with_options(&pat, mode, job_ml, job_dot) {
                    Ok(g) => g,
                    Err(e) => {
                        refused.push(e);
                        continue;
                    }
                };
                ctx.wants_content.store(true, Ordering::Relaxed);
                for (root_bytes, live_lock) in std::iter::once((&ctx.root, &ctx.live))
                    .chain(ctx.extra_roots.iter().map(|e| (&e.root, &e.live)))
                {
                    if files.len() >= limit {
                        break;
                    }
                    let mut root_filt = filt.clone();
                    root_filt.limit = limit.saturating_sub(files.len());
                    let (covered, bare, mut r) = {
                        let index = ctx.content.lock().unwrap();
                        let live = live_lock.read().unwrap();
                        content::plan(
                            &g,
                            &root_filt,
                            root_bytes,
                            &live,
                            ctx.home.as_bytes(),
                            index.as_ref(),
                        )
                    };
                    r.files.retain(|f| covered.contains(&f.path));
                    let room = limit.saturating_sub(files.len() + r.files.len());
                    let rest =
                        content::verify_paths_with(&g, &bare, room, Some(&rgy_adapters::Adapters));
                    if let Some(why) = r.error.clone().or_else(|| rest.error.clone()) {
                        return vec![Answer::Frame(Response::Error { message: why })];
                    }
                    let index_candidates = if r.complete { 0 } else { r.candidates };
                    let index_read = if r.complete { 0 } else { r.read };
                    let bare_candidates = if rest.complete { 0 } else { bare.len() };
                    let bare_read = if rest.complete { 0 } else { rest.read };
                    r.files.extend(rest.files);
                    r.read += rest.read;
                    let mut not_read = std::mem::take(&mut r.skipped);
                    not_read.extend(rest.skipped);
                    r.candidates = covered.len() + bare.len();
                    r.complete = r.complete && rest.complete;
                    complete = complete && r.complete;
                    let (n, groups) = unread_files(
                        index_candidates + bare_candidates,
                        index_read + bare_read,
                        r.complete,
                        &not_read,
                    );
                    skipped += n;
                    skips.extend(groups);
                    let total_oversized = r.oversized + rest.oversized;
                    if total_oversized > 0 {
                        skipped += total_oversized;
                        skips.push(rgy_proto::Skip {
                            count: total_oversized,
                            reason: content::SKIP_TOO_LARGE.to_string(),
                            path: None,
                        });
                    }
                    for f in r.files {
                        files.push(GrepFile {
                            path: platform_path(&f.path),
                            lines: f.lines,
                        });
                    }
                }
            }
            // Enforce `limit` across all alternatives combined (including indexed hits).
            files.truncate(limit);
            let count = files.len();
            let took = t0.elapsed().as_micros() as u64;
            for w in &refused {
                out.push(Answer::Frame(Response::Warning { message: w.clone() }));
            }
            out.push(Answer::Frame(Response::GrepFiles {
                files,
                took_us: took,
                complete: content_answer_is_complete(count, limit, complete, skipped),
                skipped,
                skips,
            }));
            out.push(Answer::Frame(Response::Done { count }));
            out
        }
    }
}

// --- the rgx --serve compatibility front -----------------------------------

const SERVE_LIMIT: usize = 100;

fn serve_stream(mut input: impl BufRead, mut out: impl Write, ctx: &Ctx) {
    use rgx_core::tanukijson;
    let tag = format!("{:016x}", std::process::id());
    let _ = writeln!(
        out,
        "{{\"rgx\":\"ready\",\"tag\":\"{tag}\",\"pid\":{}}}",
        std::process::id()
    );
    let _ = out.flush();
    let mut seq = 0u64;
    let mut line = String::new();
    let mut scratch = tanukijson::ParserScratch::new();
    let mut tape: tanukijson::Tape<'static> = tanukijson::Tape::new();
    let mut out_buf: Vec<u8> = Vec::with_capacity(512);
    loop {
        match read_line_capped(&mut input, &mut line, MAX_REQUEST_LINE_BYTES) {
            Ok(None) | Err(_) => break,
            Ok(Some(false)) => {
                serve_end(
                    &mut out,
                    seq,
                    &tag,
                    2,
                    false,
                    Some("query exceeds maximum frame length"),
                );
                continue;
            }
            Ok(Some(true)) => {}
        }
        if line.trim().is_empty() {
            continue;
        }
        seq += 1;
        let argv: Vec<String> = {
            let mut t = std::mem::take(&mut tape).reset();
            let parsed = match tanukijson::parse_tape_into(&line, &mut scratch, &mut t) {
                Ok(()) => {
                    let root = t.root();
                    if root.is_array() {
                        Ok(root
                            .array_iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect())
                    } else {
                        Err("query must be a JSON array".to_string())
                    }
                }
                Err(e) => Err(format!("invalid JSON query: {e}")),
            };
            tape = t.reset();
            match parsed {
                Ok(v) => v,
                Err(msg) => {
                    serve_end(&mut out, seq, &tag, 2, false, Some(&msg));
                    continue;
                }
            }
        };
        let (pattern, fixed, multiline, dot_all, scope) = match serve_pattern(&argv) {
            Some(p) => p,
            None => {
                serve_end(&mut out, seq, &tag, 2, false, Some("no pattern given"));
                continue;
            }
        };
        let _ = writeln!(out, "{{\"rgx\":\"begin\",\"seq\":{seq},\"tag\":\"{tag}\"}}");
        let _ = out.flush();
        let mode = if fixed {
            rgy_name_core::name_query::GrepMode::Literal
        } else {
            rgy_name_core::name_query::GrepMode::Regex
        };
        let case_insensitive = !pattern.chars().any(char::is_uppercase)
            && mode != rgy_name_core::name_query::GrepMode::Symbol;
        let mut matched = false;
        if !multiline && ctx.tv_dir.is_some() {
            match ctx_grep_tv(ctx, &pattern, mode, case_insensitive) {
                Ok(fs) => {
                    let scope_bytes: Vec<Vec<u8>> =
                        scope.iter().map(|p| p.as_bytes().to_vec()).collect();
                    let resolved: Vec<Vec<u8>> = scope_bytes
                        .iter()
                        .map(|p| rgy_discovery::file::canonicalize(p).unwrap_or_else(|| p.clone()))
                        .collect();
                    let normalized_scopes: Vec<String> = scope_bytes
                        .iter()
                        .chain(resolved.iter())
                        .map(|s| norm_scope_key(s))
                        .collect();
                    let allow_all = normalized_scopes
                        .iter()
                        .any(|s| s.is_empty() || s == "." || s == "/");
                    for f in fs
                        .into_iter()
                        .filter(|f| {
                            if scope_bytes.is_empty() || allow_all {
                                return true;
                            }
                            let pnorm = norm_scope_key(f.path.as_bytes());
                            normalized_scopes
                                .iter()
                                .any(|s| norm_key_in_scope(s, &pnorm))
                        })
                        .take(SERVE_LIMIT)
                    {
                        matched = true;
                        serve_file(
                            &mut out,
                            &mut out_buf,
                            &platform_path(f.path.as_bytes()),
                            &f.lines
                                .iter()
                                .map(|(n, t)| (*n as usize, t.clone()))
                                .collect::<Vec<_>>(),
                        );
                    }
                }
                Err(e) => {
                    serve_end(
                        &mut out,
                        seq,
                        &tag,
                        2,
                        false,
                        Some(&format!("tv store: {e}")),
                    );
                    continue;
                }
            }
        } else {
            let g = match Grep::new_with_options(&pattern, mode, multiline, dot_all) {
                Ok(g) => g,
                Err(e) => {
                    serve_end(&mut out, seq, &tag, 2, false, Some(&e));
                    continue;
                }
            };
            let paths: Vec<Vec<u8>> = {
                if scope.is_empty() {
                    let mut collected = Vec::new();
                    for (root_bytes, live_lock) in std::iter::once((&ctx.root, &ctx.live))
                        .chain(ctx.extra_roots.iter().map(|e| (&e.root, &e.live)))
                    {
                        let room = SERVE_LIMIT.saturating_sub(collected.len());
                        if room == 0 {
                            break;
                        }
                        let live_guard = live_lock.read().unwrap();
                        let q = Query {
                            limit: room,
                            ..Default::default()
                        };
                        collected.extend(
                            content::scan_all_paths(root_bytes, &live_guard, q, g.max_file_size)
                                .paths,
                        );
                    }
                    collected
                } else {
                    scope.iter().map(|p| p.as_bytes().to_vec()).collect()
                }
            };
            let res = content::verify(&g, &paths, SERVE_LIMIT);
            if let Some(why) = res.error.clone() {
                // Lane panicked; return the error instead of pretending the scan succeeded.
                serve_end(&mut out, seq, &tag, 2, false, Some(&why));
                continue;
            }
            for f in &res.files {
                matched = true;
                serve_file(&mut out, &mut out_buf, &platform_path(&f.path), &f.lines);
            }
        }
        serve_end(
            &mut out,
            seq,
            &tag,
            if matched { 0 } else { 1 },
            matched,
            None,
        );
    }
}

/// Parse rgx argv: `-e`/first positional is pattern, `-F` literal, `-U`/`--multiline-dotall`, rest is scope.
fn serve_pattern(argv: &[String]) -> Option<(String, bool, bool, bool, Vec<String>)> {
    let mut fixed = false;
    let mut multiline = false;
    let mut dot_all = false;
    let mut pattern = None;
    let mut scope = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "-F" | "--fixed-strings" => fixed = true,
            "-U" | "--multiline" => multiline = true,
            "--multiline-dotall" => {
                multiline = true;
                dot_all = true;
            }
            "-e" | "--regexp" => {
                i += 1;
                pattern = argv.get(i).cloned();
            }
            "-g" | "--glob" | "-t" | "--type" | "-T" | "--type-not" | "-m" | "--max-count"
            | "-A" | "--after-context" | "-B" | "--before-context" | "-C" | "--context" | "-f"
            | "--file" | "--max-depth" | "-j" | "--threads" | "--color" | "--encoding" => {
                i += 1;
            }
            a if a.starts_with('-') => {}
            a if pattern.is_none() => pattern = Some(a.to_string()),
            a => scope.push(a.to_string()),
        }
        i += 1;
    }
    pattern.map(|p| (p, fixed, multiline, dot_all, scope))
}

fn serve_file(out: &mut impl Write, line_buf: &mut Vec<u8>, path: &str, lines: &[(usize, String)]) {
    use rgx_core::tanukijson::JsonWriter;

    line_buf.clear();
    {
        let mut w = JsonWriter::new(line_buf);
        w.object(|w| {
            w.field_str("type", "begin");
            w.field_object("data", |w| {
                w.field_object("path", |w| {
                    w.field_str("text", path);
                });
            });
        });
        w.finish_line();
    }
    let _ = out.write_all(line_buf);

    let mut text_nl = String::new();
    for (n, text) in lines {
        line_buf.clear();
        text_nl.clear();
        text_nl.push_str(text);
        text_nl.push('\n');
        {
            let mut w = JsonWriter::new(line_buf);
            w.object(|w| {
                w.field_str("type", "match");
                w.field_object("data", |w| {
                    w.field_object("path", |w| {
                        w.field_str("text", path);
                    });
                    w.field_object("lines", |w| {
                        w.field_str("text", &text_nl);
                    });
                    w.field_u64("line_number", *n as u64);
                });
            });
            w.finish_line();
        }
        let _ = out.write_all(line_buf);
    }

    line_buf.clear();
    {
        let mut w = JsonWriter::new(line_buf);
        w.object(|w| {
            w.field_str("type", "end");
            w.field_object("data", |w| {
                w.field_object("path", |w| {
                    w.field_str("text", path);
                });
            });
        });
        w.finish_line();
    }
    let _ = out.write_all(line_buf);
    let _ = out.flush();
}

fn serve_end(
    out: &mut impl Write,
    seq: u64,
    tag: &str,
    status: i32,
    matched: bool,
    error: Option<&str>,
) {
    use rgx_core::tanukijson::JsonWriter;

    let mut line = Vec::with_capacity(128);
    {
        let mut w = JsonWriter::new(&mut line);
        w.object(|w| {
            w.field_str("rgx", "end");
            w.field_u64("seq", seq);
            w.field_str("tag", tag);
            w.field_i64("status", i64::from(status));
            w.field_bool("matched", matched);
            if let Some(e) = error {
                w.field_str("error", e);
            }
        });
        w.finish_line();
    }
    let _ = out.write_all(&line);
    let _ = out.flush();
}

// --- transports -----------------------------------------------------------

struct Feed {
    name: &'static str,
    watch: Box<dyn rgy_discovery::Watch>,
}

/// Open the platform live-change feed for `root`, resuming from `watermark` (0 = head)
/// when supported. Returns `None` if unavailable.
#[cfg(windows)]
fn open_watch(root: &[u8], journal: &Journal, watermark: u64) -> Option<Feed> {
    match usn_watch(root, journal, watermark) {
        Ok(feed) => return Some(feed),
        Err(reason) => {
            let root_disp = String::from_utf8_lossy(root);
            rgy_engine::errln!(
                "searchd: USN journal unavailable for {root_disp} ({reason}); falling back to ReadDirectoryChangesW"
            );
        }
    }
    // Fallback when USN volume access is denied: no replay history, but works unprivileged.
    match rgy_discovery_windows::RdcwWatch::new(root) {
        Ok(watch) => Some(Feed {
            name: "the tree's directory notifications",
            watch: Box::new(watch),
        }),
        Err(err) => {
            let root_disp = String::from_utf8_lossy(root);
            rgy_engine::errln!("searchd: cannot open directory watch on {root_disp}: {err}");
            None
        }
    }
}

#[cfg(windows)]
fn usn_watch(root: &[u8], journal: &Journal, watermark: u64) -> Result<Feed, String> {
    let path = std::str::from_utf8(root).map_err(|e| format!("root is not valid UTF-8: {e}"))?;
    let vol_root = std::path::Path::new(path)
        .ancestors()
        .last()
        .and_then(|p| p.to_str())
        .ok_or_else(|| format!("cannot determine volume root for {path}"))?;
    // The volume lives for the process; leak it so the UsnWatch owns a
    // 'static borrow and can move into the update thread.
    let volume = rgy_discovery_windows::volume::Volume::open(vol_root)
        .map_err(|e| format!("cannot open volume {vol_root}: {e:?}"))?;
    let volume: &'static rgy_discovery_windows::volume::Volume = Box::leak(Box::new(volume));
    let indexer = rgy_discovery_windows::indexer::Indexer::new(volume);
    let mut watch = rgy_discovery_windows::UsnWatch::new(indexer);
    if watermark != 0 && watermark <= i64::MAX as u64 {
        watch.start_usn = watermark as i64;
        // Pass journal id so a recreated journal triggers a rescan.
        watch.journal_id = journal.id;
    }
    Ok(Feed {
        name: "the USN journal",
        watch: Box::new(watch),
    })
}

#[cfg(target_os = "linux")]
fn open_watch(root: &[u8], _journal: &Journal, _watermark: u64) -> Option<Feed> {
    // Pass raw OS bytes; Unix paths need not be UTF-8.
    let watch = rgy_discovery_linux::LinuxWatch::new(root).ok()?;
    let name = watch.backend_name();
    if let Some(summary) = watch.watch_summary() {
        rgy_engine::errln!("searchd: {summary}");
    }
    Some(Feed {
        name,
        watch: Box::new(watch),
    })
}

/// FSEvents pull adapter; dropping it stops the stream. Events are directory-granular,
/// so records carry the directory bit to re-list the changed folder itself.
#[cfg(target_os = "macos")]
fn open_watch(root: &[u8], _journal: &Journal, watermark: u64) -> Option<Feed> {
    // Passing 0 would replay all retained FSEvents history.
    let since = if watermark > 0 {
        watermark
    } else {
        rgy_discovery_macos::current_id()
    };
    let watch = rgy_discovery_macos::FseventsWatch::open(root, since, FSEVENTS_LATENCY);
    Some(Feed {
        name: "FSEvents",
        watch: Box::new(watch),
    })
}

/// FSEvents coalescing window in seconds.
#[cfg(target_os = "macos")]
const FSEVENTS_LATENCY: f64 = 0.5;

/// No wired feed on other targets (kqueue needs directory-level events); serves snapshot.
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn open_watch(_root: &[u8], _journal: &Journal, _watermark: u64) -> Option<Feed> {
    None
}

fn ctx_grep_tv(
    ctx: &Ctx,
    pattern: &str,
    mode: rgy_name_core::name_query::GrepMode,
    case_insensitive: bool,
) -> std::io::Result<Vec<rgy_engine::tv::TvFile>> {
    let Some(dir) = ctx.tv_dir.as_ref() else {
        return Ok(Vec::new());
    };
    let effective = rgy_name_core::content::effective_tv_pattern(pattern, mode, case_insensitive);
    let rguard = ctx.tv_store.read().unwrap_or_else(|e| e.into_inner());
    if let Some(store) = rguard.as_ref() {
        return rgy_engine::tv::grep_tv_pooled(store, &effective);
    }
    drop(rguard);
    {
        let mut wguard = ctx.tv_store.write().unwrap_or_else(|e| e.into_inner());
        if wguard.is_none() {
            let opened = std::sync::Arc::new(rgx_core::tv_runtime::MappedStore::open(
                dir,
                rgx_core::tv_runtime::PoolLimits::default(),
            )?);
            *wguard = Some(opened);
        }
    }
    let rguard = ctx.tv_store.read().unwrap_or_else(|e| e.into_inner());
    let Some(store) = rguard.as_ref() else {
        return Ok(Vec::new());
    };
    rgy_engine::tv::grep_tv_pooled(store, &effective)
}

fn norm_slash_str(s: &str) -> String {
    let t = s.replace('\\', "/");
    if let Some(rest) = t.strip_prefix("//?/UNC/") {
        return format!("//{rest}");
    }
    t.strip_prefix("//?/").unwrap_or(&t).to_string()
}

fn rel_under_root(root_norm: &str, abs_or_rel: &std::path::Path) -> Option<String> {
    let resolved = std::fs::canonicalize(abs_or_rel).unwrap_or_else(|_| abs_or_rel.to_path_buf());
    let cand = norm_slash_str(&resolved.to_string_lossy());
    let root_trim = root_norm.trim_end_matches('/');
    let rel = if cfg!(windows) {
        let cand_lc = cand.to_ascii_lowercase();
        let root_lc = root_trim.to_ascii_lowercase();
        if cand_lc.starts_with(&root_lc) && cand.as_bytes().get(root_lc.len()) == Some(&b'/') {
            &cand[root_lc.len() + 1..]
        } else {
            return None;
        }
    } else {
        let rest = cand.strip_prefix(root_trim)?;
        rest.strip_prefix('/')?
    };
    if rel.is_empty()
        || rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    Some(rel.to_string())
}

fn spawn_tv_sync(ctx: &std::sync::Arc<Ctx>, rx: std::sync::mpsc::Receiver<TvSyncEvent>) {
    const DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(300);
    const IDLE_SEAL: std::time::Duration = std::time::Duration::from_secs(5);
    const MAX_HOT_TAIL_BATCH: usize = 32;
    const MAX_HOT_TAIL_FILE_BYTES: u64 = 4 * 1024 * 1024;
    const DELETE_MASK: u32 = rgy_discovery::USN_REASON_FILE_DELETE
        | rgy_discovery::USN_REASON_RENAME_OLD_NAME
        | rgy_discovery::USN_REASON_RENAME_DUPLICATE_SOURCE
        | rgy_discovery::USN_REASON_JOURNAL_DELETE;

    let Some(store_dir) = ctx.tv_dir.clone() else {
        return;
    };
    let root_path = std::path::PathBuf::from(String::from_utf8_lossy(&ctx.root).into_owned());
    let canon_root = std::fs::canonicalize(&root_path).unwrap_or_else(|_| root_path.clone());
    let root_norm = norm_slash_str(&canon_root.to_string_lossy());
    let (pre_extracted, store_extract_fp) =
        rgx_core::tv_runtime::format::load_raw_manifest(&store_dir)
            .ok()
            .and_then(|r| r.with_verify_crc(false).head().ok())
            .map_or((false, 0), |h| (h.extract_fp != 0, h.extract_fp));
    let registry = std::sync::Arc::new(rgy_adapters::registry());
    let adapter_pre_extractor: Option<Box<rgx_core::tv_runtime::PreExtractor>> = if pre_extracted {
        let pre_reg = std::sync::Arc::clone(&registry);
        Some(Box::new(move |rel_path: &str, data: &[u8]| {
            if !pre_reg.may_claim_for_path(rel_path) {
                return None;
            }
            let mut found = Vec::new();
            let fell_through = rgx_core::process(
                &pre_reg,
                rel_path,
                data,
                0,
                &rgx_core::Ctx::default(),
                &mut found,
            );
            if fell_through || found.is_empty() {
                return None;
            }
            Some(found.into_iter().map(|d| (d.path, d.bytes)).collect())
        }))
    } else {
        None
    };

    let ctx = ctx.clone();
    let _ = std::thread::Builder::new()
        .name("searchd-tv-sync".into())
        .spawn(move || {
            let mut pending_hot_tail: usize = 0;
            loop {
                let first = if pending_hot_tail > 0 {
                    match rx.recv_timeout(IDLE_SEAL) {
                        Ok(ev) => ev,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                            if let Err(e) = rgx_core::tv_runtime::seal_hot_tail(&store_dir) {
                                rgy_engine::errln!("searchd: tv seal_hot_tail failed: {e}");
                            }
                            pending_hot_tail = 0;
                            continue;
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(ev) => ev,
                        Err(_) => break,
                    }
                };

                let mut needs_full = matches!(first, TvSyncEvent::Rescan)
                    || ctx.tv_rescan_pending.swap(false, Ordering::AcqRel);
                let mut paths: Vec<(String, u32)> = match first {
                    TvSyncEvent::Changed(v) => v,
                    TvSyncEvent::Rescan => Vec::new(),
                };
                let deadline = std::time::Instant::now() + DEBOUNCE;
                while let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) {
                    match rx.recv_timeout(rem) {
                        Ok(TvSyncEvent::Changed(v)) => paths.extend(v),
                        Ok(TvSyncEvent::Rescan) => needs_full = true,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                if ctx.tv_rescan_pending.swap(false, Ordering::AcqRel) {
                    needs_full = true;
                }

                if pre_extracted {
                    needs_full = true;
                }
                if !needs_full {
                    let has_delete = paths.iter().any(|(_, r)| (*r & DELETE_MASK) != 0);
                    if has_delete {
                        needs_full = true;
                    }
                }

                let mut hot_files: Vec<(std::path::PathBuf, String)> = Vec::new();
                if !needs_full {
                    let mut seen_rel = std::collections::HashSet::new();
                    for (raw_name, _) in &paths {
                        let candidate = {
                            let p = std::path::Path::new(raw_name);
                            if p.is_absolute() {
                                p.to_path_buf()
                            } else {
                                canon_root.join(p)
                            }
                        };
                        let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
                            needs_full = true;
                            break;
                        };
                        if !meta.is_file() || meta.len() > MAX_HOT_TAIL_FILE_BYTES {
                            needs_full = true;
                            break;
                        }
                        let Some(rel) = rel_under_root(&root_norm, &candidate) else {
                            continue;
                        };
                        if registry.may_claim_for_path(&rel) {
                            needs_full = true;
                            break;
                        }
                        if seen_rel.insert(rel.clone()) {
                            hot_files.push((candidate, rel));
                            if hot_files.len() > MAX_HOT_TAIL_BATCH {
                                needs_full = true;
                                break;
                            }
                        }
                    }
                }

                if needs_full {
                    // Hold write lock so concurrent readers finish and nobody re-mmaps
                    // old packs while Windows unlinks during update/compaction.
                    let mut wguard = ctx.tv_store.write().unwrap_or_else(|e| e.into_inner());
                    *wguard = None;
                    let cfg = rgx_core::tv_runtime::BuildConfig::default();
                    let update_res = if let Some(ref pre) = adapter_pre_extractor {
                        rgx_core::tv_runtime::update_store_with(
                            &root_path,
                            &store_dir,
                            &cfg,
                            Some(pre.as_ref()),
                            None,
                            store_extract_fp,
                        )
                    } else {
                        rgx_core::tv_runtime::update_store(&root_path, &store_dir, &cfg)
                    };
                    if let Err(e) = update_res {
                        rgy_engine::errln!("searchd: tv update_store failed: {e}");
                    } else if let Err(e) =
                        rgx_core::tv_runtime::compact_store_if_worth_it(&store_dir)
                    {
                        rgy_engine::errln!("searchd: tv compact_store_if_worth_it failed: {e}");
                    }
                    pending_hot_tail = 0;
                    continue;
                }

                for (abs, rel) in hot_files {
                    let Ok(meta) = std::fs::metadata(&abs) else {
                        continue;
                    };
                    let Ok(bytes) = std::fs::read(&abs) else {
                        continue;
                    };
                    let (secs, nanos) = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| (d.as_secs(), d.subsec_nanos()))
                        .unwrap_or((0, 0));
                    if let Err(e) =
                        rgx_core::tv_runtime::append_hot_tail(&store_dir, &rel, &bytes, secs, nanos)
                    {
                        rgy_engine::errln!("searchd: tv append_hot_tail failed ({rel}): {e}");
                    } else {
                        pending_hot_tail += 1;
                    }
                }
                if pending_hot_tail >= MAX_HOT_TAIL_BATCH {
                    if let Err(e) = rgx_core::tv_runtime::seal_hot_tail(&store_dir) {
                        rgy_engine::errln!("searchd: tv seal_hot_tail failed: {e}");
                    }
                    pending_hot_tail = 0;
                }
            }
        });
}

/// Periodically trim idle name caches and expired client sessions.
fn spawn_trim(ctx: &std::sync::Arc<Ctx>) {
    const IDLE: std::time::Duration = std::time::Duration::from_secs(30);
    const TICK: std::time::Duration = std::time::Duration::from_secs(5);

    let ctx = ctx.clone();
    let _ = std::thread::Builder::new()
        .name("searchd-trim".into())
        .spawn(move || {
            loop {
                std::thread::sleep(TICK);
                // Read lock suffices because `trim_if_idle` only locks internal cache state.
                if let Ok(live) = ctx.live.read() {
                    live.names_cache.trim_if_idle(IDLE);
                }
                for extra in &ctx.extra_roots {
                    if let Ok(live) = extra.live.read() {
                        live.names_cache.trim_if_idle(IDLE);
                    }
                }
                ctx.trim_sessions(IDLE);
            }
        });
}

/// Lazily build and maintain the trigram content index in batches once a grep requests it.
fn spawn_content(ctx: &std::sync::Arc<Ctx>, dir: std::path::PathBuf) {
    const BATCH: usize = 512;
    const TICK: std::time::Duration = std::time::Duration::from_millis(50);

    let ctx = ctx.clone();
    let _ = std::thread::Builder::new()
        .name("searchd-content".into())
        .spawn(move || {
            while !ctx.wants_content.load(Ordering::Relaxed) {
                std::thread::sleep(TICK);
            }
            // Diff full index once per tree change rather than per batch.
            let diff = || {
                let mut wants = {
                    let live = ctx.live.read().unwrap();
                    content::wants(
                        &live,
                        ctx.home.as_bytes(),
                        &[],
                        std::slice::from_ref(&ctx.root),
                        &ctx.root,
                    )
                };
                for extra in &ctx.extra_roots {
                    let live = extra.live.read().unwrap();
                    wants.extend(content::wants(
                        &live,
                        ctx.home.as_bytes(),
                        &[],
                        std::slice::from_ref(&extra.root),
                        &extra.root,
                    ));
                }
                let mut g = ctx.content.lock().unwrap();
                let c = g.get_or_insert_with(|| content::Content::open(dir.clone()));
                c.diff(wants)
            };
            let mut todo: Option<content::Docs> = None;
            let mut at = 0usize;
            let mut seen = ctx.changed.count();
            loop {
                let done = match &todo {
                    None => true,
                    Some(docs) => at >= docs.len(),
                };
                if done {
                    if todo.is_some() {
                        seen = ctx.changed.wait(seen);
                    }
                    todo = Some(diff());
                    at = 0;
                    continue;
                }
                if ctx.changed.count() != seen {
                    seen = ctx.changed.count();
                    todo = Some(diff());
                    at = 0;
                    continue;
                }
                let Some(docs) = todo.as_ref() else { continue };
                let n = (docs.len() - at).min(BATCH);
                let id = {
                    let mut g = ctx.content.lock().unwrap();
                    let c = g.get_or_insert_with(|| content::Content::open(dir.clone()));
                    c.alloc_id()
                };
                // Build with the lock dropped so concurrent greps do not stall on file I/O.
                if let Some(seg) = content::build_segment(&dir, id, docs, at..at + n) {
                    let (ids, segs, mid) = {
                        let mut g = ctx.content.lock().unwrap();
                        let Some(c) = g.as_mut() else { continue };
                        c.push(seg);
                        let Some(ids) = c.merge_plan() else { continue };
                        // Clone shared-mmap segments so merge runs outside the lock.
                        let segs: Vec<content::Segment> =
                            c.segments(&ids).into_iter().cloned().collect();
                        let mid = c.alloc_id();
                        (ids, segs, mid)
                    };
                    let refs: Vec<&content::Segment> = segs.iter().collect();
                    if let Some(merged) = content::merge(&dir, mid, &refs) {
                        let mut g = ctx.content.lock().unwrap();
                        if let Some(c) = g.as_mut() {
                            c.replace(&ids, merged);
                        }
                    }
                }
                at += n;
            }
        });
}

/// Empty batches are skipped to avoid busy-locking and waking content (measured 99% + 25% CPU).
fn batch_is_a_change(events: &[rgy_discovery::UsnRecord]) -> bool {
    !events.is_empty()
}

/// Backoff after an empty batch (Windows USN polls without blocking; 99% CPU without it).
const EMPTY_BATCH_WAIT: Duration = Duration::from_millis(50);

/// How often a feed that cannot watch the whole tree has the rest re-listed.
///
/// An `inotify` watch that spent its budget has folders it never hears
/// from, and without this it never heard from them again: the feed
/// waited for a change in the folders it did watch, and the index was a
/// snapshot of the rest for the life of the daemon. A minute finds a
/// file a minute late, which is what a snapshot never does.
const INCOMPLETE_RELIST_EVERY: Duration = Duration::from_secs(60);

/// The feed's answer with the clock's: a feed that cannot see all of the
/// tree is re-listed when its own answer is "nothing" and a minute has
/// passed — a change it did bring is applied first, and a feed that
/// covers the tree is never re-listed here.
fn on_the_clock(answered: Turn, incomplete: bool, since_relist: Duration) -> Turn {
    match answered {
        Turn::Wait if incomplete && since_relist >= INCOMPLETE_RELIST_EVERY => Turn::Rescan,
        other => other,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Turn {
    Wait,
    Change(Vec<rgy_discovery::UsnRecord>),
    Rescan,
    Stopped(String),
}

fn turn_of(answer: Result<rgy_discovery::ChangeBatch, String>) -> Turn {
    match answer {
        Ok(rgy_discovery::ChangeBatch::Events(events)) if !batch_is_a_change(&events) => Turn::Wait,
        Ok(rgy_discovery::ChangeBatch::Events(events)) => Turn::Change(events),
        Ok(rgy_discovery::ChangeBatch::Rescan) => Turn::Rescan,
        Err(reason) => Turn::Stopped(reason),
    }
}

/// Spawn the watch thread, locking `ctx.live` for writes per batch only.
fn spawn_watch(
    ctx: &std::sync::Arc<Ctx>,
    journal: &Journal,
    watermark: u64,
) -> std::sync::mpsc::Receiver<()> {
    spawn_watch_root(ctx, ctx.root.clone(), None, journal, watermark)
}

/// Maximum queued incremental events before upgrading to a coalesced rescan.
const WATCH_PENDING_EVENT_CAP: usize = 16_384;

/// Quiet window used to coalesce bursts of watch overflows into one rescan.
const RESCAN_DEBOUNCE: Duration = Duration::from_secs(2);

/// Upper bound before a pending rescan runs even if overflows keep arriving.
const RESCAN_MAX_DELAY: Duration = Duration::from_secs(5);

/// Minimum pause between the end of one rescan and the start of the next.
const RESCAN_COOLDOWN: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
struct RescanSchedule {
    pending: bool,
    reason: Option<String>,
    overflow_count: usize,
    first_at: Option<std::time::Instant>,
    last_at: Option<std::time::Instant>,
    last_finished: Option<std::time::Instant>,
}

impl RescanSchedule {
    fn record_rescan(&mut self, now: std::time::Instant, reason: String) {
        if !self.pending {
            self.pending = true;
            self.first_at = Some(now);
            self.reason = Some(reason);
            self.overflow_count = 1;
        } else {
            self.overflow_count += 1;
            if self.reason.is_none() {
                self.reason = Some(reason);
            }
        }
        self.last_at = Some(now);
    }

    fn due_at(&self) -> Option<std::time::Instant> {
        if !self.pending {
            return None;
        }
        let first = self.first_at?;
        let last = self.last_at?;
        let mut target = (last + RESCAN_DEBOUNCE).min(first + RESCAN_MAX_DELAY);
        if let Some(finished) = self.last_finished {
            let cool = finished + RESCAN_COOLDOWN;
            if cool > target {
                target = cool;
            }
        }
        Some(target)
    }

    fn next_wait(&self, now: std::time::Instant) -> Option<Duration> {
        self.due_at().map(|t| t.saturating_duration_since(now))
    }

    fn take_if_due(&mut self, now: std::time::Instant) -> Option<(String, usize)> {
        let due = self.due_at()?;
        if now < due {
            return None;
        }
        self.take_now()
    }

    fn take_now(&mut self) -> Option<(String, usize)> {
        if !self.pending {
            return None;
        }
        let reason = self
            .reason
            .take()
            .unwrap_or_else(|| String::from("rescan requested"));
        let count = self.overflow_count;
        self.pending = false;
        self.overflow_count = 0;
        self.first_at = None;
        self.last_at = None;
        Some((reason, count))
    }

    fn mark_finished(&mut self, now: std::time::Instant) {
        self.last_finished = Some(now);
    }
}

#[derive(Default)]
struct WatchState {
    events: Vec<rgy_discovery::UsnRecord>,
    position: Option<u64>,
    schedule: RescanSchedule,
    stopped: Option<String>,
    no_feed: bool,
}

struct RescanStats {
    folders: usize,
    skipped_dead: usize,
    skipped_excluded: usize,
    elapsed_ms: u64,
}

#[cfg(windows)]
struct BackgroundGuard {
    active: bool,
}

#[cfg(windows)]
impl BackgroundGuard {
    fn enter() -> BackgroundGuard {
        const THREAD_MODE_BACKGROUND_BEGIN: i32 = 0x0001_0000;
        unsafe extern "system" {
            fn GetCurrentThread() -> *mut core::ffi::c_void;
            fn SetThreadPriority(thread: *mut core::ffi::c_void, priority: i32) -> i32;
        }
        // SAFETY: `GetCurrentThread` returns the calling thread's pseudo-handle, and
        // `each_owned` creates and drops `BackgroundGuard` on that same worker thread.
        let active =
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) != 0 };
        BackgroundGuard { active }
    }
}

#[cfg(windows)]
impl Drop for BackgroundGuard {
    fn drop(&mut self) {
        if self.active {
            const THREAD_MODE_BACKGROUND_END: i32 = 0x0002_0000;
            unsafe extern "system" {
                fn GetCurrentThread() -> *mut core::ffi::c_void;
                fn SetThreadPriority(thread: *mut core::ffi::c_void, priority: i32) -> i32;
            }
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
            }
        }
    }
}

#[cfg(not(windows))]
struct BackgroundGuard;

#[cfg(not(windows))]
impl BackgroundGuard {
    fn enter() -> BackgroundGuard {
        BackgroundGuard
    }
}

fn spawn_watch_root(
    ctx: &std::sync::Arc<Ctx>,
    root: Vec<u8>,
    target: Option<usize>,
    journal: &Journal,
    watermark: u64,
) -> std::sync::mpsc::Receiver<()> {
    let (armed, signal) = std::sync::mpsc::sync_channel(1);
    let ctx = ctx.clone();
    let journal = *journal;
    let _ = std::thread::Builder::new()
        .name("searchd-watch".into())
        .spawn(move || {
            let live_lock = match target {
                None => &ctx.live,
                Some(idx) => &ctx.extra_roots[idx].live,
            };
            let shared = std::sync::Arc::new((
                std::sync::Mutex::new(WatchState::default()),
                std::sync::Condvar::new(),
            ));
            let reader_shared = std::sync::Arc::clone(&shared);
            let reader_ctx = ctx.clone();
            let reader_root = root.clone();
            let armed_fallback = armed.clone();
            let reader_spawn = std::thread::Builder::new()
                .name("searchd-watch-reader".into())
                .spawn(move || {
                    let Some(feed) = open_watch(&reader_root, &journal, watermark) else {
                        rgy_engine::errln!(
                            "searchd: no live feed for this tree: the index is a snapshot until the next rebuild"
                        );
                        let (lock, cvar) = &*reader_shared;
                        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                        state.no_feed = true;
                        cvar.notify_one();
                        let _ = armed.send(());
                        return;
                    };
                    let mut watch = feed.watch;
                    if let Some(notice) = watch.take_notice() {
                        rgy_engine::errln!("searchd: {notice}");
                    }
                    if target.is_none() {
                        reader_ctx.feed.store(FEED_LIVE, Ordering::Relaxed);
                    }
                    rgy_engine::errln!("searchd: following the tree with {}", feed.name);
                    let _ = armed.send(());
                    // A feed that cannot see all of the tree is re-listed on a clock.
                    let mut relisted = std::time::Instant::now();
                    let mut said_the_clock = false;
                    loop {
                        let answered = turn_of(watch.next_batch());
                        if let Some(notice) = watch.take_notice() {
                            rgy_engine::errln!("searchd: {notice}");
                        }
                        let incomplete = watch.incomplete();
                        let was_wait = matches!(&answered, Turn::Wait);
                        let turn = on_the_clock(answered, incomplete, relisted.elapsed());
                        let is_clock_rescan = was_wait && matches!(&turn, Turn::Rescan);
                        if matches!(&turn, Turn::Rescan) && incomplete && !said_the_clock {
                            said_the_clock = true;
                            rgy_engine::errln!(
                                "searchd: the watch does not cover the whole tree: re-listing it every {} s",
                                INCOMPLETE_RELIST_EVERY.as_secs()
                            );
                        }
                        let (lock, cvar) = &*reader_shared;
                        match turn {
                            Turn::Wait => {
                                std::thread::sleep(EMPTY_BATCH_WAIT);
                            }
                            Turn::Change(events) => {
                                let pos = watch.position();
                                let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(p) = pos {
                                    state.position = Some(p);
                                }
                                if !state.schedule.pending {
                                    if state.events.len().saturating_add(events.len())
                                        > WATCH_PENDING_EVENT_CAP
                                    {
                                        state.events.clear();
                                        state.schedule.record_rescan(
                                            std::time::Instant::now(),
                                            format!(
                                                "pending event queue exceeded {WATCH_PENDING_EVENT_CAP} events"
                                            ),
                                        );
                                    } else {
                                        state.events.extend(events);
                                    }
                                    cvar.notify_one();
                                }
                            }
                            Turn::Rescan => {
                                relisted = std::time::Instant::now();
                                let reason = watch.take_rescan_reason().unwrap_or_else(|| {
                                    if is_clock_rescan {
                                        format!(
                                            "incomplete watch periodic relist ({}s)",
                                            INCOMPLETE_RELIST_EVERY.as_secs()
                                        )
                                    } else {
                                        String::from("feed requested rescan")
                                    }
                                });
                                let pos = watch.position();
                                let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(p) = pos {
                                    state.position = Some(p);
                                }
                                state.events.clear();
                                state
                                    .schedule
                                    .record_rescan(std::time::Instant::now(), reason);
                                cvar.notify_one();
                            }
                            Turn::Stopped(e) => {
                                let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                                state.stopped = Some(e);
                                cvar.notify_one();
                                break;
                            }
                        }
                    }
                });
            if let Err(e) = reader_spawn {
                rgy_engine::errln!("searchd: cannot spawn watch reader thread: {e}");
                if target.is_none() {
                    ctx.set_feed_gone();
                }
                let _ = armed_fallback.send(());
                return;
            }

            let (lock, cvar) = &*shared;
            loop {
                enum Action {
                    Events(Vec<rgy_discovery::UsnRecord>, Option<u64>),
                    Rescan(String, usize, Option<u64>),
                    Stop(String),
                    NoFeed,
                }
                let action = {
                    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if state.no_feed {
                            break Action::NoFeed;
                        }
                        let now = std::time::Instant::now();
                        if state.schedule.pending {
                            if state.stopped.is_some()
                                && let Some((reason, count)) = state.schedule.take_now()
                            {
                                break Action::Rescan(reason, count, state.position.take());
                            }
                            if let Some((reason, count)) = state.schedule.take_if_due(now) {
                                break Action::Rescan(reason, count, state.position.take());
                            }
                            if let Some(wait) = state.schedule.next_wait(now) {
                                let (g, _) = cvar
                                    .wait_timeout(state, wait)
                                    .unwrap_or_else(|e| e.into_inner());
                                state = g;
                                continue;
                            }
                        }
                        if !state.events.is_empty() {
                            let events = std::mem::take(&mut state.events);
                            break Action::Events(events, state.position.take());
                        }
                        if let Some(e) = state.stopped.take() {
                            break Action::Stop(e);
                        }
                        state = cvar.wait(state).unwrap_or_else(|e| e.into_inner());
                    }
                };

                match action {
                    Action::NoFeed => break,
                    Action::Events(events, pos) => {
                        if target.is_none()
                            && let Some(tx) = &ctx.tv_sync_tx
                        {
                            let batch: Vec<(String, u32)> =
                                events.iter().map(|e| (e.name.clone(), e.reason)).collect();
                            if tx.try_send(TvSyncEvent::Changed(batch)).is_err() {
                                ctx.tv_rescan_pending.store(true, Ordering::Release);
                            }
                        }
                        let fetched = {
                            let live = live_lock.read().unwrap();
                            live.fetch_events(&events)
                        };
                        {
                            let mut live = live_lock.write().unwrap();
                            live.apply_fetched_events(fetched);
                            if let Some(p) = pos {
                                live.event_id = p;
                            }
                        }
                        ctx.changed.ring();
                    }
                    Action::Rescan(reason, coalesced, pos) => {
                        if target.is_none()
                            && let Some(tx) = &ctx.tv_sync_tx
                            && tx.try_send(TvSyncEvent::Rescan).is_err()
                        {
                            ctx.tv_rescan_pending.store(true, Ordering::Release);
                        }
                        let (listed, stats) = {
                            let live = live_lock.read().unwrap();
                            list_all(&live, &root)
                        };
                        {
                            let mut live = live_lock.write().unwrap();
                            apply_all(&mut live, listed);
                            if let Some(p) = pos {
                                live.event_id = p;
                            }
                        }
                        {
                            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                            state.schedule.mark_finished(std::time::Instant::now());
                        }
                        rgy_engine::errln!(
                            "searchd: rescanned tree (reason={reason}, coalesced={coalesced}, folders={}, skipped_dead={}, skipped_excluded={}, elapsed_ms={})",
                            stats.folders,
                            stats.skipped_dead,
                            stats.skipped_excluded,
                            stats.elapsed_ms
                        );
                        if target.is_none() {
                            ctx.set_relisted();
                        }
                        ctx.changed.ring();
                    }
                    Action::Stop(e) => {
                        rgy_engine::errln!(
                            "searchd: the live feed stopped: {e} — the index is a snapshot from here on"
                        );
                        if target.is_none() {
                            ctx.set_feed_gone();
                        }
                        break;
                    }
                }
            }
        });
    signal
}

/// Re-list all indexed, live, non-excluded folders in parallel under the caller's read lock.
fn list_all(live: &Live, root: &[u8]) -> (Vec<rgy_name_core::live::Fetched>, RescanStats) {
    let started = std::time::Instant::now();
    let (folders, skipped_dead, skipped_excluded) = folders_of(live, root);
    let folder_count = folders.len();
    let listed = rgy_par::each_owned(folders, BackgroundGuard::enter, |_bg, _, f| {
        live.fetch(&f, false)
    });
    let stats = RescanStats {
        folders: folder_count,
        skipped_dead,
        skipped_excluded,
        elapsed_ms: started.elapsed().as_millis() as u64,
    };
    (listed, stats)
}

fn apply_all(live: &mut Live, listed: Vec<rgy_name_core::live::Fetched>) {
    for f in listed {
        live.apply(f);
    }
}

fn folders_of(live: &Live, root: &[u8]) -> (Vec<Vec<u8>>, usize, usize) {
    let base = &live.base;
    let check_excl = live.walk_options().is_active();
    let mut buf = Vec::new();
    let mut out = Vec::with_capacity(base.d);
    let mut skipped_dead = 0usize;
    let mut skipped_excluded = 0usize;
    for &entry in base.dir_entry() {
        if (entry as usize) < base.n && live.is_dead(entry) {
            skipped_dead += 1;
            continue;
        }
        base.path(entry as usize, &mut buf);
        let full = on_disk(root, &buf);
        if check_excl && live.is_path_excluded(&full, true) {
            skipped_excluded += 1;
            continue;
        }
        out.push(full);
    }
    (out, skipped_dead, skipped_excluded)
}

fn on_disk(root: &[u8], rel: &[u8]) -> Vec<u8> {
    let mut full: Vec<u8> = root
        .iter()
        .map(|&b| if b == b'\\' { b'/' } else { b })
        .collect();
    let rel = rel.strip_prefix(b"/").unwrap_or(rel);
    if !full.is_empty() && !full.ends_with(b"/") && !rel.is_empty() {
        full.push(b'/');
    }
    full.extend_from_slice(rel);
    full
}

/// Bind a Unix socket and chmod it `0600` (non-fatal warning if chmod fails).
/// Explicit paths may live in world-accessible dirs such as `/tmp`.
#[cfg(unix)]
fn bind_private_socket(
    path: &std::path::Path,
) -> std::io::Result<std::os::unix::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        rgy_engine::errln!(
            "searchd: the socket {} could not be made private (0600): {e}",
            path.display()
        );
    }
    Ok(listener)
}

#[cfg(unix)]
fn poll_fd_readable(fd: std::os::unix::io::RawFd, timeout_ms: i32) -> bool {
    #[repr(C)]
    struct PollFd {
        fd: std::ffi::c_int,
        events: i16,
        revents: i16,
    }
    const POLLIN: i16 = 0x1;
    unsafe extern "C" {
        fn poll(
            fds: *mut PollFd,
            nfds: std::ffi::c_ulong,
            timeout: std::ffi::c_int,
        ) -> std::ffi::c_int;
    }
    let mut pfd = PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    };
    unsafe { poll(&mut pfd, 1, timeout_ms) > 0 }
}

#[cfg(unix)]
fn serve_uds(path: &str, ctx: &std::sync::Arc<Ctx>, serve: bool, idle_timeout: Option<Duration>) {
    use std::os::unix::io::AsRawFd;

    let (listener, path, inherited) = if let Some(inherited_listener) = take_systemd_uds_listener()
    {
        rgy_engine::errln!("searchd: adopted systemd socket activation fd");
        (inherited_listener, std::path::PathBuf::from(path), true)
    } else {
        // Shorten paths exceeding `sun_path` (104 B macOS / 108 B Linux) to match client logic.
        let path = match rgy_proto::endpoint::socket_path(std::path::Path::new(path)) {
            Ok(p) => p,
            Err(e) => {
                rgy_engine::errln!("searchd: {e}");
                std::process::exit(2);
            }
        };
        if let Some(dir) = path.parent()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            rgy_engine::errln!("searchd: create {}: {e}", dir.display());
            std::process::exit(2);
        }
        // Refuse to unlink a socket another live daemon still answers on.
        if std::os::unix::net::UnixStream::connect(&path).is_ok() {
            leave_to_the_daemon_that_is_there(&format!("uds:{}", path.display()));
        }
        let _ = std::fs::remove_file(&path);
        let listener = match bind_private_socket(&path) {
            Ok(l) => l,
            Err(e) => {
                rgy_engine::errln!("searchd: bind {}: {e}", path.display());
                std::process::exit(2);
            }
        };
        (listener, path, false)
    };

    let idle_tracker = idle_timeout.map(|_| std::sync::Arc::new(IdleTracker::new()));
    if idle_timeout.is_some() {
        let _ = listener.set_nonblocking(true);
    }

    loop {
        if let (Some(limit), Some(tracker)) = (idle_timeout, idle_tracker.as_ref())
            && !poll_fd_readable(listener.as_raw_fd(), 250)
        {
            if tracker.is_idle_for(limit) {
                rgy_engine::errln!(
                    "searchd: idle for {}s; hibernating cleanly (0 MB RAM until next query)",
                    limit.as_secs()
                );
                if !inherited {
                    let _ = std::fs::remove_file(&path);
                }
                return;
            }
            continue;
        }
        let stream = match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                stream
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => continue,
        };
        if let Some(t) = idle_tracker.as_ref() {
            t.touch();
        }
        let ctx = ctx.clone();
        let tracker = idle_tracker.clone();
        let _ = std::thread::spawn(move || {
            let r = match stream.try_clone() {
                Ok(r) => r,
                Err(e) => {
                    rgy_engine::errln!("searchd: accept stream clone: {e}");
                    return;
                }
            };
            run_stream_tracked(
                std::io::BufReader::new(r),
                std::io::BufWriter::new(stream),
                &ctx,
                serve,
                tracker.as_deref(),
            );
        });
    }
}

#[cfg(not(unix))]
fn serve_uds(
    _path: &str,
    _ctx: &std::sync::Arc<Ctx>,
    _serve: bool,
    _idle_timeout: Option<Duration>,
) {
    rgy_engine::errln!("searchd: uds listen is unix-only; use pipe:<name> or stdio");
    std::process::exit(2);
}

#[cfg(windows)]
fn serve_pipe(name: &str, ctx: &std::sync::Arc<Ctx>, serve: bool) {
    // Keep 16 acceptors that replenish immediately so clients never hit zero listeners (`ERROR_PIPE_BUSY`).
    const ACCEPTORS: usize = 16;
    // Returned by `FILE_FLAG_FIRST_PIPE_INSTANCE` when the pipe name already exists.
    const ERROR_ACCESS_DENIED: i32 = 5;
    let path = format!(r"\\.\pipe\{name}");
    // Services take over an existing `searchd.exe` holding the pipe name.
    if service::in_service() {
        service::take_over(&path);
    }
    // First instance claims the pipe name atomically to close startup races.
    let first = match create_pipe_instance(&path, true, service::pipe_attributes()) {
        Ok(instance) => instance,
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => {
            leave_to_the_daemon_that_is_there(&format!("pipe:{name}"));
        }
        Err(e) => {
            rgy_engine::errln!("searchd: pipe {path}: {e}");
            std::process::exit(2);
        }
    };
    serve_instance(first, &path, ctx.clone(), serve);
    for _ in 1..ACCEPTORS {
        spawn_pipe_acceptor(&path, ctx.clone(), serve);
    }
    loop {
        std::thread::park();
    }
}

/// Create a named pipe instance; `first` claims the name exclusively (`ERROR_ACCESS_DENIED` if taken).
/// `security` is null for default ACL or the service account's descriptor.
#[cfg(windows)]
fn create_pipe_instance(
    path: &str,
    first: bool,
    security: *mut core::ffi::c_void,
) -> std::io::Result<std::fs::File> {
    // SAFETY: the descriptor is the caller's own — the service's, from
    // `service::pipe_attributes`, or null — and it outlives the call.
    unsafe { rgy_platform::adapters::listener::pipe_instance(path, first, security) }
}

#[cfg(windows)]
fn serve_instance(instance: std::fs::File, path: &str, ctx: std::sync::Arc<Ctx>, serve: bool) {
    let path = path.to_string();
    std::thread::spawn(move || {
        match connect_pipe(instance) {
            Ok(conn) => {
                std::thread::spawn({
                    let path = path.clone();
                    let ctx = ctx.clone();
                    move || match conn.try_clone() {
                        Ok(r) => run_stream(
                            std::io::BufReader::new(r),
                            std::io::BufWriter::new(conn),
                            &ctx,
                            serve,
                        ),
                        Err(e) => rgy_engine::errln!("searchd: pipe {path}: {e}"),
                    }
                });
            }
            Err(e) => rgy_engine::errln!("searchd: pipe {path}: {e}"),
        }
        run_pipe_acceptor_loop(&path, ctx, serve);
    });
}

#[cfg(windows)]
fn spawn_pipe_acceptor(path: &str, ctx: std::sync::Arc<Ctx>, serve: bool) {
    let path = path.to_string();
    std::thread::spawn(move || run_pipe_acceptor_loop(&path, ctx, serve));
}

#[cfg(windows)]
fn run_pipe_acceptor_loop(path: &str, ctx: std::sync::Arc<Ctx>, serve: bool) {
    let mut backoff = std::time::Duration::from_millis(50);
    let max_backoff = std::time::Duration::from_millis(2000);
    let mut last_err: Option<String> = None;
    loop {
        match open_pipe_server(path) {
            Ok(conn) => {
                backoff = std::time::Duration::from_millis(50);
                last_err = None;
                let path = path.to_string();
                let ctx = ctx.clone();
                std::thread::spawn(move || match conn.try_clone() {
                    Ok(r) => run_stream(
                        std::io::BufReader::new(r),
                        std::io::BufWriter::new(conn),
                        &ctx,
                        serve,
                    ),
                    Err(e) => rgy_engine::errln!("searchd: pipe {path}: {e}"),
                });
            }
            Err(e) => {
                let msg = e.to_string();
                if last_err.as_deref() != Some(msg.as_str()) {
                    rgy_engine::errln!("searchd: pipe {path}: {msg}");
                    last_err = Some(msg);
                }
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(max_backoff);
            }
        }
    }
}

#[cfg(windows)]
fn open_pipe_server(path: &str) -> std::io::Result<std::fs::File> {
    connect_pipe(create_pipe_instance(
        path,
        false,
        service::pipe_attributes(),
    )?)
}

#[cfg(windows)]
fn connect_pipe(file: std::fs::File) -> std::io::Result<std::fs::File> {
    rgy_platform::adapters::listener::pipe_connect(file)
}

#[cfg(not(windows))]
fn serve_pipe(name: &str, _ctx: &std::sync::Arc<Ctx>, _serve: bool) {
    rgy_engine::errln!("searchd: pipe:{name} is windows-only; use uds:<path> or stdio");
    std::process::exit(2);
}

fn now_secs() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as u32)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_console_is_given_back_except_on_the_stdio_front() {
        assert!(crate::should_give_the_console_away("pipe:rgy-searchd"));
        assert!(crate::should_give_the_console_away("uds:/tmp/rgy.sock"));
        assert!(!crate::should_give_the_console_away("stdio"));
    }

    /// Fails if a mimalloc upgrade reorders `MI_OPTION_PURGE_DELAY` (default 1000 ms v3 / 10 ms v2).
    #[test]
    fn the_purge_delay_option_is_the_one_we_set() {
        // SAFETY: both are plain mimalloc entry points with scalar arguments.
        unsafe {
            let default = mi_option_get(super::MI_OPTION_PURGE_DELAY);
            assert!(
                default == 1000 || default == 10,
                "option 15 is mi_option_purge_delay (default {default})"
            );
            mi_option_set(super::MI_OPTION_PURGE_DELAY, 0);
            let got = mi_option_get(super::MI_OPTION_PURGE_DELAY);
            // Restore default: other tests share this heap.
            mi_option_set(super::MI_OPTION_PURGE_DELAY, default);
            assert_eq!(got, 0, "the purge delay can be set to immediate");
        }
    }

    /// Pre-fix mode on CachyOS was `srwxr-xr-x`.
    #[cfg(unix)]
    #[test]
    fn the_socket_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!(
            "rgy-searchd-socket-mode-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = super::bind_private_socket(&path).expect("the socket binds");
        let mode = std::fs::metadata(&path)
            .expect("the socket exists")
            .permissions()
            .mode()
            & 0o777;
        drop(listener);
        let _ = std::fs::remove_file(&path);
        assert_eq!(mode, 0o600, "the socket is the user's alone");
    }

    /// Temp directory removed on drop -- and a file too, so a guard held
    /// over a symlink takes the link with it.
    struct TempTree(std::path::PathBuf);

    impl TempTree {
        fn new(tag: &str) -> TempTree {
            let dir = std::env::temp_dir().join(format!(
                "{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TempTree(dir)
        }
    }

    impl std::ops::Deref for TempTree {
        type Target = std::path::Path;

        fn deref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            // Try the folder and then the file, so a guard held over a
            // symlink takes the link out however the test ends. Measured
            // on the Linux box on 2026-12-26: one leftover
            // rgy-searchd-tv-spelling-<pid>-<ns>.link per suite run, ten
            // accumulated since 2026-12-23.
            let _ = std::fs::remove_dir_all(&self.0).or_else(|_| std::fs::remove_file(&self.0));
        }
    }
    use super::*;
    use rgy_discovery::Source;

    /// Both RFC 8259 §7 escapers must agree byte-for-byte across proto and rgx fronts.
    #[test]
    fn the_two_json_escapers_agree() {
        let cases = [
            "plain",
            "with \"quotes\"",
            "with \\ backslash",
            "with / solidus",
            "tab\there",
            "line\nbreak",
            "carriage\rreturn",
            "back\u{0008}space",
            "form\u{000C}feed",
            "nul\u{0000}byte",
            "unit\u{001F}separator",
            "del\u{007F}elete",
            "non-ascii \u{00e9}\u{4e2d}\u{1f600}",
        ];
        for c in cases {
            assert_eq!(
                rgy_proto::escape_json_string(c),
                rgx_core::tanukijson::escape_json_string(c),
                "the two escapers disagree on {c:?}"
            );
        }
    }

    #[test]
    fn the_root_is_one_absolute_spelling() {
        let root = absolute_root(".");
        assert!(
            std::path::Path::new(&root).is_absolute(),
            "the root is absolute: {root}"
        );
        assert!(
            !root.starts_with(r"\\?\"),
            "the canonical prefix comes off: {root}"
        );
        assert_eq!(
            absolute_root(&root),
            root,
            "resolving twice changes nothing"
        );
    }

    fn journal(id: u64, head: u64, lowest: u64) -> Journal {
        Journal {
            id,
            head,
            lowest,
            reason: "",
            code: 0,
        }
    }

    #[test]
    fn the_note_names_the_cause_and_not_the_platform() {
        let refused = Journal::none_with(
            "the volume would not open; a volume handle on Windows needs the rights an elevated process has",
            5,
        );
        let note = refused.gap_note();
        assert!(note.contains("the volume would not open"), "{note}");
        assert!(note.contains("win32 error 5"), "{note}");
        assert!(
            !note.contains("on this platform"),
            "the platform is not the cause: {note}"
        );
    }

    #[test]
    fn a_journal_that_is_there_has_no_note() {
        assert_eq!(journal(7, 1_000, 500).gap_note(), "");
    }

    #[test]
    fn the_startup_decision_is_the_watermark_and_the_journal() {
        assert_eq!(startup_plan(0, &journal(7, 1_000, 500)), Startup::Reuse);

        assert_eq!(
            startup_plan(700, &journal(7, 1_000, 500)),
            Startup::Replay(700)
        );

        assert_eq!(startup_plan(100, &journal(7, 1_000, 500)), Startup::Rebuild);
        assert_eq!(
            startup_plan(5_000, &journal(7, 1_000, 500)),
            Startup::Rebuild
        );

        assert_eq!(startup_plan(700, &journal(0, 0, 0)), Startup::Reuse);
    }

    #[test]
    fn the_journal_window_decides_what_it_covers() {
        let j = journal(7, 1_000, 500);
        assert!(j.covers(500));
        assert!(j.covers(700));
        assert!(j.covers(1_000));
        assert!(!j.covers(499), "a recycled position is not covered");
        assert!(
            !j.covers(1_001),
            "a position ahead of the journal is not covered"
        );
        assert!(!journal(0, 0, 0).covers(0));
    }

    #[test]
    fn the_status_answer_reports_what_the_process_did() {
        let ctx = std::sync::Arc::new(Ctx {
            root: b"/tmp".to_vec(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(Live::new(Index::build(Vec::new(), 0, 0, b"/"))),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_REPLAYED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });
        assert_eq!(ctx.catch_up(), CatchUp::Replayed);

        ctx.set_relisted();
        assert_eq!(ctx.catch_up(), CatchUp::Relisted);
    }

    #[test]
    fn a_path_resolves_through_the_lookup_surface() {
        let dir = std::env::temp_dir().join(format!(
            "rgy-searchd-lookup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let responses = handle(
            Request::Resolve {
                path: "/docs/hello.txt".to_string(),
            },
            &ctx,
        );
        let r = responses.iter().find_map(|r| match r {
            Answer::Frame(Response::Resolved {
                path,
                folder,
                backend,
            }) => Some((path.clone(), *folder, *backend)),
            _ => None,
        });
        assert!(r.is_some(), "the path resolves: {responses:?}");
        let (path, folder, backend) = r.expect("a resolved frame");
        assert!(
            path.ends_with("hello.txt"),
            "the path is the file's: {path}"
        );
        let root_text = String::from_utf8(root.clone()).expect("the temp root is text");
        assert_eq!(
            path,
            format!(
                "{root_text}{}docs{}hello.txt",
                std::path::MAIN_SEPARATOR,
                std::path::MAIN_SEPARATOR
            ),
            "the path is spelled the way the platform spells it"
        );
        assert!(!folder, "it is a file, not a folder");
        assert_eq!(backend, 0, "the volume that owns it");

        let responses = handle(
            Request::Resolve {
                path: "/docs".to_string(),
            },
            &ctx,
        );
        let folder = responses.iter().find_map(|r| match r {
            Answer::Frame(Response::Resolved { folder, .. }) => Some(*folder),
            _ => None,
        });
        assert_eq!(folder, Some(true), "the folder is a folder");

        let responses = handle(
            Request::Resolve {
                path: "/nosuchpath".to_string(),
            },
            &ctx,
        );
        assert!(
            responses
                .iter()
                .any(|r| matches!(r, Answer::Frame(Response::Error { .. }))),
            "a path that is not there is an error"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Overlay entries use `idx = u32::MAX` and must not index into `base`.
    #[test]
    fn a_live_change_is_answered_from_the_overlay() {
        let dir = TempTree::new("rgy-searchd-live");
        std::fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let mut live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );

        std::fs::write(dir.join("late.txt"), b"late\n").unwrap();
        live.apply_events(&[rgy_discovery::UsnRecord {
            file_reference: 0,
            parent_reference: 0,
            usn: 0,
            reason: 0,
            file_attributes: rgy_discovery::FILE_ATTRIBUTE_DIRECTORY,
            name: rgy_engine::console::spell(&root),
        }]);

        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let responses = handle(
            Request::Search {
                q: "late".to_string(),
                limit: 10,
                session: None,
                phases: false,
            },
            &ctx,
        );
        let hits = responses
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::Hits { hits, .. }) => Some(hits),
                _ => None,
            })
            .expect("a hits frame");
        assert!(
            hits.iter().any(|h| h.path.ends_with("late.txt")),
            "the new file must be answered; hits={hits:?}"
        );
    }

    #[test]
    fn an_overlay_folder_is_a_folder_on_the_wire() {
        let dir = TempTree::new("rgy-searchd-overlay-folder");
        std::fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let mut live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );

        std::fs::create_dir(dir.join("freshfolder")).unwrap();
        live.apply_events(&[rgy_discovery::UsnRecord {
            file_reference: 0,
            parent_reference: 0,
            usn: 0,
            reason: 0,
            file_attributes: rgy_discovery::FILE_ATTRIBUTE_DIRECTORY,
            name: rgy_engine::console::spell(&root),
        }]);

        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let responses = handle(
            Request::Search {
                q: "freshfolder".to_string(),
                limit: 10,
                session: None,
                phases: false,
            },
            &ctx,
        );
        let hits = responses
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::Hits { hits, .. }) => Some(hits),
                _ => None,
            })
            .expect("a hits frame");
        assert!(
            hits.iter()
                .any(|h| h.path.ends_with("freshfolder") && h.folder),
            "the folder in the overlay must be answered as a folder; hits={hits:?}"
        );
    }

    #[test]
    fn an_overlay_hit_without_its_entry_falls_back_to_the_path() {
        let live = Live::new(Index::build(Vec::new(), 0, 0, b"/"));
        let folder = Hit {
            key: rgy_name_core::rank::RankKey::default(),
            idx: u32::MAX,
            mtime: 0,
            over: Some(b"/tree/gone/".to_vec()),
        };
        assert!(
            is_folder(&live, &folder),
            "a path that ends in the separator is a folder"
        );
        let file = Hit {
            key: rgy_name_core::rank::RankKey::default(),
            idx: u32::MAX,
            mtime: 0,
            over: Some(b"/tree/gone.txt".to_vec()),
        };
        assert!(
            !is_folder(&live, &file),
            "a path that does not end in the separator is not a folder"
        );
    }

    #[test]
    fn a_folder_is_a_folder_on_the_wire() {
        let dir = TempTree::new("rgy-searchd-folder");
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/notes.txt"), b"notes\n").unwrap();
        std::fs::write(dir.join("top.txt"), b"top\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let hits_of = |q: &str| {
            let responses = handle(
                Request::Search {
                    q: q.to_string(),
                    limit: 10,
                    session: None,
                    phases: false,
                },
                &ctx,
            );
            responses
                .iter()
                .find_map(|r| match r {
                    Answer::Frame(Response::Hits { hits, .. }) => Some(hits.clone()),
                    _ => None,
                })
                .expect("a hits frame")
        };

        let folders = hits_of("docs");
        assert!(
            folders.iter().any(|h| h.path.ends_with("docs") && h.folder),
            "the folder is a folder on the wire: {folders:?}"
        );
        let files = hits_of("top");
        assert!(
            files
                .iter()
                .any(|h| h.path.ends_with("top.txt") && !h.folder),
            "the file is a file on the wire: {files:?}"
        );
    }

    #[test]
    fn a_name_answer_says_whether_it_is_whole() {
        let dir = TempTree::new("rgy-searchd-complete");
        std::fs::create_dir_all(dir.join("rgy-scope")).unwrap();
        for i in 0..3 {
            std::fs::write(dir.join(format!("rgy-scope/hello{i}.txt")), b"hello\n").unwrap();
        }
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let answer = |q: &str, limit: usize, session: Option<u64>| {
            let responses = handle(
                Request::Search {
                    q: q.to_string(),
                    limit,
                    session,
                    phases: false,
                },
                &ctx,
            );
            responses
                .iter()
                .find_map(|r| match r {
                    Answer::Frame(Response::Hits { hits, complete, .. }) => {
                        Some((hits.len(), *complete))
                    }
                    _ => None,
                })
                .expect("a hits frame")
        };

        let scope = "in:rgy-scope hello".to_string();
        let routes: [(&str, &str, Option<u64>); 3] = [
            ("the whole tree", "hello", None),
            ("the scope", scope.as_str(), None),
            ("the session", "hello", Some(7)),
        ];

        for (what, q, session) in routes {
            let (hits, complete) = answer(q, 10, session);
            assert_eq!(hits, 3, "{what} found the three files: {hits}");
            assert!(complete, "{what} says a whole answer is not whole");

            let (hits, complete) = answer(q, 3, session);
            assert_eq!(hits, 3, "{what} found the three files: {hits}");
            assert!(!complete, "{what} says a cut answer is whole");
        }
    }

    #[test]
    fn a_name_answer_says_when_it_is_the_first_phase() {
        let dir = TempTree::new("rgy-searchd-phases");
        std::fs::create_dir_all(dir.join("rgy-scope")).unwrap();
        for i in 0..3 {
            std::fs::write(dir.join(format!("rgy-scope/hello{i}.txt")), b"hello\n").unwrap();
        }
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let answer = |phases: bool| {
            handle(
                Request::Search {
                    q: "hello".to_string(),
                    limit: 10,
                    session: None,
                    phases,
                },
                &ctx,
            )
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::Hits {
                    hits,
                    complete,
                    first_phase,
                    ..
                }) => Some((hits.len(), *complete, *first_phase)),
                _ => None,
            })
            .expect("a hits frame")
        };

        let (hits, complete, first_phase) = answer(true);
        assert_eq!(hits, 3);
        assert!(
            first_phase,
            "the caller asked for the phases, and the answer says which phase it is"
        );
        assert!(
            complete,
            "the marker is not the limit flag: a whole first phase is whole"
        );

        let (hits, complete, first_phase) = answer(false);
        assert_eq!(hits, 3);
        assert!(
            !first_phase,
            "a request that does not phase is answered in one phase"
        );
        assert!(complete, "and the limit fact is read as it always was");
        let line = Response::Hits {
            hits: Vec::new(),
            took_us: 0,
            complete: true,
            first_phase: false,
            session: None,
        }
        .to_json();
        assert!(
            !line.contains("first_phase"),
            "a frame that is not a first phase is the frame every reader knows: {line}"
        );
    }

    #[test]
    fn an_answer_no_client_would_read_is_cut_before_it_is_written() {
        let hits: Vec<WireHit> = (0..30_000)
            .map(|i| WireHit::new(format!("{i:05}{}", "p".repeat(295)), 1))
            .collect();
        let mut frame = Response::Hits {
            hits,
            took_us: 6,
            complete: true,
            first_phase: false,
            session: None,
        };
        // The cut happens where the answer is written, in `write_answers`;
        // here it is done by hand, the same way.
        let left_off = frame.cut_to_fit(rgy_proto::MAX_LINE_BYTES - 1);
        assert!(left_off > 0, "the answer is longer than the client's line");
        let line = Answer::Frame(frame).to_json();
        assert!(
            line.len() < rgy_proto::MAX_LINE_BYTES,
            "the frame fits the client's line: {} bytes",
            line.len()
        );
        let back = Response::from_json(&line).expect("the cut line still decodes");
        let complete = match back {
            Response::Hits { complete, .. } => complete,
            other => panic!("the line is a hits answer: {other:?}"),
        };
        assert!(!complete, "the cut says the answer is not whole");
        let line_answer = Answer::Line(r#"{"op":"done","count":7}"#.into());
        assert_eq!(line_answer.to_json(), r#"{"op":"done","count":7}"#);
    }

    /// The terminator counts what was sent, not what was asked.
    #[test]
    fn the_terminator_counts_what_was_sent() {
        let hits: Vec<WireHit> = (0..30_000)
            .map(|i| WireHit::new(format!("{i:05}{}", "p".repeat(295)), 1))
            .collect();
        let mut out: Vec<u8> = Vec::new();
        write_answers(
            &mut out,
            vec![
                Answer::Frame(Response::Hits {
                    hits,
                    took_us: 6,
                    complete: true,
                    first_phase: false,
                    session: None,
                }),
                Answer::Frame(Response::Done { count: 30_000 }),
            ],
        );
        let text = String::from_utf8(out).expect("the answers are text");
        let mut lines = text.lines();
        let first = lines.next().expect("the frame is written");
        assert!(
            first.len() < rgy_proto::MAX_LINE_BYTES,
            "the frame fits the client's line: {} bytes",
            first.len()
        );
        let back = Response::from_json(first).expect("the cut line still decodes");
        let k = match back {
            Response::Hits { hits, complete, .. } => {
                assert!(!complete, "the cut says the answer is not whole");
                hits.len()
            }
            other => panic!("the line is a hits answer: {other:?}"),
        };
        assert!(k < 30_000, "something was left off the line");
        let second = lines.next().expect("the terminator is written");
        assert_eq!(
            second,
            format!(r#"{{"op":"done","count":{k}}}"#),
            "the terminator counts what was sent"
        );
        assert!(lines.next().is_none(), "nothing else is written");
    }

    #[test]
    fn the_two_phases_come_in_order_and_the_second_refines_the_first() {
        let dir = TempTree::new("rgy-searchd-two-phases");
        std::fs::create_dir_all(dir.join("rgy-scope")).unwrap();
        std::fs::write(dir.join("rgy-scope/hello0.txt"), b"the needle is here\n").unwrap();
        std::fs::write(dir.join("rgy-scope/hello1.txt"), b"the needle is here\n").unwrap();
        std::fs::write(dir.join("rgy-scope/hello2.txt"), b"nothing to find\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let names = handle(
            Request::Search {
                q: "hello".to_string(),
                limit: 10,
                session: None,
                phases: true,
            },
            &ctx,
        );
        let (phase, complete) = names
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::Hits { hits, complete, .. }) => {
                    Some((hits.clone(), *complete))
                }
                _ => None,
            })
            .expect("the first phase is a name answer");
        assert_eq!(phase.len(), 3, "every name the query has: {phase:?}");
        assert!(complete, "no limit cut this phase");
        let scope: Vec<String> = phase.iter().map(|h| h.path.clone()).collect();

        let refined = scoped_content("grep:needle", &scope, 10, &ctx);
        let (files, complete) = refined
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::GrepFiles {
                    files, complete, ..
                }) => Some((files.clone(), *complete)),
                _ => None,
            })
            .expect("the second phase is a content answer");
        assert_eq!(files.len(), 2, "the file without the text is not kept");
        assert!(complete, "every file in the scope was read");

        let frames: Vec<String> = names
            .iter()
            .chain(refined.iter())
            .map(|r| r.to_json())
            .collect();
        let first = frames
            .iter()
            .position(|f| f.contains(r#""op":"hits""#))
            .expect("the first phase is on the wire");
        let second = frames
            .iter()
            .position(|f| f.contains(r#""op":"grep-files""#))
            .expect("the second phase is on the wire");
        assert!(first < second, "the phase arrives before its refinement");
        assert!(
            frames[first].contains(r#""first_phase":true"#),
            "the first phase says so: {}",
            frames[first]
        );
        assert!(
            !frames[second].contains("first_phase"),
            "the refinement is the final answer: {}",
            frames[second]
        );

        for file in &files {
            assert!(
                scope.contains(&file.path),
                "the refinement reads the phase's scope: {} is not in {scope:?}",
                file.path
            );
            assert!(
                !file.lines.is_empty(),
                "a content row says where the text is: {file:?}"
            );
        }
    }

    #[test]
    fn a_name_answer_names_the_session_it_belongs_to() {
        let dir = TempTree::new("rgy-searchd-session");
        std::fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let session_of = |session: Option<u64>| {
            handle(
                Request::Search {
                    q: "hello".to_string(),
                    limit: 10,
                    session,
                    phases: false,
                },
                &ctx,
            )
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::Hits { session, .. }) => Some(*session),
                _ => None,
            })
            .expect("a hits frame")
        };

        let first = session_of(None);
        assert!(first.is_some(), "the daemon names the session");
        assert!(
            first.unwrap() >= Ctx::DAEMON_SESSIONS,
            "the daemon's own ids live above the clients': {first:?}"
        );
        assert!(
            first.unwrap() < Ctx::SESSION_LIMIT,
            "the daemon's own ids live under the wire's limit: {first:?}"
        );
        let second = session_of(None);
        assert_ne!(first, second, "each answer names its own session");
        assert_eq!(session_of(Some(7)), Some(7));
    }

    #[test]
    fn the_daemon_takes_back_the_session_it_issued_for_a_query_with_alternatives() {
        let dir = TempTree::new("rgy-searchd-session-alts");
        std::fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let session_of = |session: Option<u64>| {
            handle(
                Request::Search {
                    q: "hello | world".to_string(),
                    limit: 10,
                    session,
                    phases: false,
                },
                &ctx,
            )
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::Hits { session, .. }) => Some(*session),
                _ => None,
            })
            .expect("a hits frame")
        };

        let first = session_of(None);
        assert!(first.is_some(), "the daemon names the session");
        assert_eq!(
            session_of(Some(first.unwrap())),
            Some(first.unwrap()),
            "the daemon takes back the id it issued, alternatives or not"
        );
    }

    #[test]
    fn a_query_that_fails_closed_answers_nothing_with_a_session_too() {
        let dir = TempTree::new("rgy-searchd-never");
        std::fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let hits_of = |q: &str, session: Option<u64>| {
            handle(
                Request::Search {
                    q: q.to_string(),
                    limit: 10,
                    session,
                    phases: false,
                },
                &ctx,
            )
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::Hits { hits, .. }) => Some(hits.len()),
                _ => None,
            })
            .expect("a hits frame")
        };

        assert_eq!(hits_of("hello", None), 1, "the query that is asked for");
        assert_eq!(
            hits_of("hello", Some(7)),
            1,
            "the same query, with a session"
        );
        assert_eq!(
            hits_of("hello type:banana", None),
            0,
            "the refused query answers nothing"
        );
        assert_eq!(
            hits_of("hello type:banana", Some(7)),
            0,
            "the refused query answers nothing with a session too"
        );
    }

    #[test]
    fn the_daemon_takes_back_the_sessions_it_issued() {
        let dir = TempTree::new("rgy-searchd-session-space");
        std::fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let session_of = |session: Option<u64>| {
            handle(
                Request::Search {
                    q: "hello".to_string(),
                    limit: 10,
                    session,
                    phases: false,
                },
                &ctx,
            )
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::Hits { session, .. }) => Some(*session),
                _ => None,
            })
            .expect("a hits frame")
        };

        let named = session_of(None).expect("the daemon names a session");
        assert!(
            (Ctx::DAEMON_SESSIONS..Ctx::SESSION_LIMIT).contains(&named),
            "the daemon's own id lives in its own space and under the wire's limit: {named}"
        );

        assert_eq!(
            session_of(Some(named)),
            Some(named),
            "the daemon takes back the session it issued"
        );

        let guessed = named.wrapping_add(1_000_003) % (Ctx::SESSION_LIMIT - Ctx::DAEMON_SESSIONS)
            + Ctx::DAEMON_SESSIONS;
        assert_ne!(
            session_of(Some(guessed)),
            Some(guessed),
            "a client cannot take a session the daemon never issued"
        );

        assert_eq!(session_of(Some(7)), Some(7));

        let first = session_of(None).expect("a session");
        let second = session_of(None).expect("a session");
        assert_ne!(first, second, "the daemon's own ids are not a counter");
    }

    /// Regression: JSON `-1` must not saturate to client session `0`.
    #[test]
    fn the_reader_never_hands_the_daemon_a_session_it_would_trust() {
        let dir = TempTree::new("rgy-searchd-wire-session");
        std::fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let on_the_wire = |session: &str| {
            let line = format!(r#"{{"op":"search","q":"hello","limit":10,"session":{session}}}"#);
            rgy_proto::Request::from_json(&line).expect("the line reads back")
        };
        let answered = |req: &Request| {
            handle(req.clone(), &ctx)
                .iter()
                .find_map(|r| match r {
                    Answer::Frame(Response::Hits { session, .. }) => Some(*session),
                    _ => None,
                })
                .expect("a hits frame")
        };

        let refused = on_the_wire("-1");
        assert_eq!(
            refused.session(),
            None,
            "a negative id is not a session: the reader refuses it"
        );
        let named = answered(&refused);
        assert_ne!(
            named,
            Some(0),
            "a `-1` on the wire must not become the session `0` in the daemon's hand"
        );
        assert!(
            named.is_some_and(|id| id >= Ctx::DAEMON_SESSIONS),
            "a request that names no session is answered with one of the daemon's own: {named:?}"
        );

        let held = on_the_wire("7");
        assert_eq!(held.session(), Some(7), "the session reaches the daemon");
        assert_eq!(
            answered(&held),
            Some(7),
            "the daemon takes back the session the client holds"
        );
    }

    #[test]
    fn a_content_search_answers_the_same_after_the_index_is_wanted() {
        let dir = std::env::temp_dir().join("rgy-searchd-content-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hello.txt"), b"hello world\n").unwrap();
        let root = dir.to_string_lossy().into_owned().into_bytes();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });
        let names = |rs: Vec<Answer>| -> Vec<String> {
            rs.iter()
                .filter_map(|r| match r {
                    Answer::Frame(Response::GrepFiles { files, .. }) => {
                        Some(files.iter().map(|f| f.path.clone()).collect::<Vec<_>>())
                    }
                    _ => None,
                })
                .flatten()
                .collect()
        };

        let before = names(grep("hello", 10, &ctx));
        assert!(
            before.iter().any(|p| p.ends_with("hello.txt")),
            "{before:?}"
        );

        // `sync` builds no segments; direct verification remains the answer path.
        let mut c = rgy_name_core::content::Content::open(dir.join("content"));
        let n = c.sync(
            &ctx.live.read().unwrap(),
            b"",
            &[],
            std::slice::from_ref(&root),
            &root,
        );
        assert_eq!(n, 0, "no persisted content index is built");
        assert!(c.segs.is_empty(), "the index holds no segments");
        *ctx.content.lock().unwrap() = Some(c);

        let after = names(grep("hello", 10, &ctx));
        assert_eq!(
            before, after,
            "wanting an index changes what is read, not what is answered"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_files_the_search_did_not_read_are_the_ones_it_never_reached() {
        assert_eq!(unread_files(100, 100, true, &[]).0, 0);
        assert_eq!(unread_files(100, 100, true, &placeholders(2)).0, 2);
        assert_eq!(unread_files(100, 40, false, &[]).0, 60);
        assert_eq!(unread_files(100, 40, false, &placeholders(3)).0, 63);
    }

    #[test]
    fn an_answer_that_left_a_file_unread_is_not_whole() {
        assert!(content_answer_is_complete(3, 10, true, 0));
        assert!(!content_answer_is_complete(10, 10, true, 0));
        assert!(!content_answer_is_complete(3, 10, true, 1));
        assert!(!content_answer_is_complete(3, 10, false, 0));
    }

    #[test]
    fn the_answer_says_why_the_files_were_not_read() {
        let (n, skips) = unread_files(100, 100, true, &placeholders(2));
        assert_eq!(n, 2);
        assert_eq!(skips.len(), 1, "one thing happened: {skips:?}");
        assert_eq!(skips[0].count, 2);
        assert_eq!(
            skips[0].reason, "a cloud placeholder",
            "the reason is the daemon's own: {skips:?}"
        );
        let spelled = platform_path(b"C:/placeholder0.txt");
        assert_eq!(skips[0].path.as_deref(), Some(spelled.as_str()), "the file");

        let (n, skips) = unread_files(100, 40, false, &[]);
        assert_eq!(n, 60);
        assert_eq!(skips.len(), 1);
        assert_eq!(skips[0].count, 60);
        assert_eq!(skips[0].path, None, "no file was named");

        let (n, skips) = unread_files(100, 40, false, &placeholders(3));
        assert_eq!(n, 63);
        assert_eq!(
            skips.iter().map(|s| s.count).sum::<usize>(),
            n,
            "the reasons account for every file: {skips:?}"
        );
    }

    fn placeholders(n: usize) -> Vec<rgy_name_core::content::Skipped> {
        (0..n)
            .map(|i| rgy_name_core::content::Skipped {
                path: format!("C:/placeholder{i}.txt").into_bytes(),
                reason: "a cloud placeholder",
            })
            .collect()
    }

    #[test]
    fn an_answer_cut_short_by_the_limit_names_no_files() {
        let dir = std::env::temp_dir().join("rgy-searchd-limit-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..3 {
            std::fs::write(dir.join(format!("hello{i}.txt")), b"hello world\n").unwrap();
        }
        let root = dir.to_string_lossy().into_owned().into_bytes();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let answer = grep("hello", 1, &ctx);
        let (files, complete, skipped) = answer
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::GrepFiles {
                    files,
                    complete,
                    skipped,
                    ..
                }) => Some((files.len(), *complete, *skipped)),
                _ => None,
            })
            .expect("the answer carries the files");
        assert_eq!(files, 1, "the limit is the limit");
        assert!(!complete, "an answer cut short is not whole");
        assert_eq!(
            skipped, 0,
            "the daemon read what it was asked to read, so it skipped nothing"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_pack_store_answer_is_a_page_when_the_limit_cuts_it() {
        let tree = TempTree::new("rgy-searchd-tv-scope");
        let mut scope = Vec::new();
        for name in ["a.txt", "b.txt", "c.txt"] {
            let path = tree.join(name);
            std::fs::write(&path, b"the needle is here\n").unwrap();
            scope.push(path.to_string_lossy().into_owned());
        }
        let store = TempTree::new("rgy-searchd-tv-store");
        rgx_core::tv_runtime::builder::build_store(
            &tree,
            &store,
            &rgx_core::tv_runtime::builder::BuildConfig::default(),
        )
        .expect("the pack store is built");

        let ctx = std::sync::Arc::new(Ctx {
            root: tree.as_os_str().as_encoded_bytes().to_vec(),
            home: String::new(),
            tv_dir: Some(store.0.clone()),
            live: std::sync::RwLock::new(Live::new(Index::build(Vec::new(), 0, 0, b"/"))),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let answer = |limit: usize| {
            scoped_content("grep:needle", &scope, limit, &ctx)
                .iter()
                .find_map(|r| match r {
                    Answer::Frame(Response::GrepFiles {
                        files, complete, ..
                    }) => Some((files.len(), *complete)),
                    _ => None,
                })
                .expect("the answer carries the files")
        };

        let (files, complete) = answer(1);
        assert_eq!(files, 1, "the limit is the limit");
        assert!(!complete, "an answer cut short is not whole");

        let (files, complete) = answer(10);
        assert_eq!(files, 3, "every file in the scope is in the answer");
        assert!(complete, "an answer under the limit is the whole answer");
    }

    #[test]
    fn a_refused_pattern_is_a_warning_on_the_scoped_route_too() {
        let tree = TempTree::new("rgy-searchd-refused");
        let path = tree.join("a.txt");
        std::fs::write(&path, b"the needle is here\n").unwrap();
        let scope = vec![path.to_string_lossy().into_owned()];

        let ctx = std::sync::Arc::new(Ctx {
            root: tree.as_os_str().as_encoded_bytes().to_vec(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(Live::new(Index::build(Vec::new(), 0, 0, b"/"))),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let answers = scoped_content("regex:[", &scope, 10, &ctx);
        assert!(
            answers
                .iter()
                .any(|a| matches!(a, Answer::Frame(Response::Warning { .. }))),
            "the refusal is said out loud: {answers:?}"
        );
        assert!(
            !answers
                .iter()
                .any(|a| matches!(a, Answer::Frame(Response::Error { .. }))),
            "and it is not the end of the answer: {answers:?}"
        );
        assert!(
            answers
                .iter()
                .any(|a| matches!(a, Answer::Frame(Response::GrepFiles { .. }))),
            "the answer is still there, and it is empty: {answers:?}"
        );
    }

    /// Windows short names vs canonicalized store roots; symlink case on Unix.
    #[test]
    fn the_scope_matches_the_store_however_the_path_is_spelled() {
        let tree = TempTree::new("rgy-searchd-tv-spelling");
        let mut scope = Vec::new();
        for name in ["a.txt", "b.txt"] {
            let path = tree.join(name);
            std::fs::write(&path, b"the needle is here\n").unwrap();
            scope.push(path.to_string_lossy().into_owned());
        }
        let store = TempTree::new("rgy-searchd-tv-spelling-store");
        rgx_core::tv_runtime::builder::build_store(
            &tree,
            &store,
            &rgx_core::tv_runtime::builder::BuildConfig::default(),
        )
        .expect("the pack store is built");

        let ctx = std::sync::Arc::new(Ctx {
            root: tree.as_os_str().as_encoded_bytes().to_vec(),
            home: String::new(),
            tv_dir: Some(store.0.clone()),
            live: std::sync::RwLock::new(Live::new(Index::build(Vec::new(), 0, 0, b"/"))),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let count = |scope: &[String]| {
            scoped_content("grep:needle", scope, 10, &ctx)
                .iter()
                .find_map(|r| match r {
                    Answer::Frame(Response::GrepFiles { files, .. }) => Some(files.len()),
                    _ => None,
                })
                .expect("the answer carries the files")
        };

        assert_eq!(count(&scope), 2, "the scope names the files it lists");

        #[cfg(unix)]
        {
            let link = tree.with_extension("link");
            let _ = std::fs::remove_dir_all(&link);
            std::os::unix::fs::symlink(&*tree, &link).expect("a link to the tree");
            // The link is a file, not a directory: hold it in a TempTree
            // so it goes however the test ends.
            let _link_guard = TempTree(link.clone());
            let through = vec![link.join("a.txt").to_string_lossy().into_owned()];
            assert_eq!(
                count(&through),
                1,
                "the scope names the file through the link to it"
            );
        }
    }

    #[test]
    fn an_answer_filled_by_several_alternatives_is_not_whole() {
        let dir = std::env::temp_dir().join("rgy-searchd-alts-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..3 {
            std::fs::write(dir.join(format!("a{i}.txt")), b"alpha\n").unwrap();
            std::fs::write(dir.join(format!("b{i}.txt")), b"beta\n").unwrap();
        }
        let root = dir.to_string_lossy().into_owned().into_bytes();

        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let answer = grep("grep:alpha|grep:beta", 4, &ctx);
        let (files, complete) = answer
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::GrepFiles {
                    files, complete, ..
                }) => Some((files.len(), *complete)),
                _ => None,
            })
            .expect("the answer carries the files");
        assert_eq!(files, 4, "the limit is the limit");
        assert!(
            !complete,
            "the limit cut the answer, so the answer is not whole"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_relist_finds_a_file_the_index_does_not_have() {
        let dir = TempTree::new("rgy-searchd-relist");
        std::fs::write(dir.join("old.txt"), b"old\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let mut live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );

        std::fs::write(dir.join("new.txt"), b"new\n").unwrap();
        let (listed, _stats) = list_all(&live, &root);
        apply_all(&mut live, listed);

        let searcher = Searcher { live: &live };
        let q = Query::parse("new", "").expect("the query parses");
        let hits = searcher.search_alternatives(&[q], 10);
        assert!(
            hits.iter()
                .any(|h| h.over.as_ref().is_some_and(|p| p.ends_with(b"new.txt"))),
            "the file the index did not have is in the answer; {} hits",
            hits.len()
        );
    }

    #[test]
    fn the_limit_is_the_limit_across_the_alternatives() {
        let dir = TempTree::new("rgy-searchd-limit");
        for i in 0..4 {
            std::fs::write(dir.join(format!("alpha{i}.txt")), b"alpha alpha\n").unwrap();
            std::fs::write(dir.join(format!("multi{i}.txt")), b"multi multi\n").unwrap();
        }
        let root = dir.as_os_str().as_encoded_bytes().to_vec();
        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let count = |q: &str, limit: usize| {
            grep(q, limit, &ctx)
                .iter()
                .filter_map(|r| match r {
                    Answer::Frame(Response::GrepFiles { files, .. }) => Some(files.len()),
                    _ => None,
                })
                .sum::<usize>()
        };
        assert_eq!(
            count("grep:alpha|grep:multi", 2),
            2,
            "the limit is the limit, across the alternatives"
        );
        assert_eq!(
            count("grep:alpha|grep:multi", 10),
            8,
            "every match is answered"
        );
    }

    /// Uses `\p{L}+` because `?` is parsed as a name glob before reaching regex.
    #[test]
    fn a_refused_pattern_is_said_and_not_dropped() {
        let dir = TempTree::new("rgy-searchd-refused");
        std::fs::write(dir.join("alpha.txt"), b"alpha\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();
        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let warnings = |answers: &[Answer]| -> Vec<String> {
            answers
                .iter()
                .filter_map(|r| match r {
                    Answer::Frame(Response::Warning { message }) => Some(message.clone()),
                    _ => None,
                })
                .collect()
        };
        let files = |answers: &[Answer]| -> usize {
            answers
                .iter()
                .filter_map(|r| match r {
                    Answer::Frame(Response::GrepFiles { files, .. }) => Some(files.len()),
                    _ => None,
                })
                .sum::<usize>()
        };

        let answers = grep(r"regex:\p{L}+", 10, &ctx);
        let said = warnings(&answers);
        assert_eq!(said.len(), 1, "the refusal is said: {answers:?}");
        assert!(
            said[0].contains("unicode property"),
            "the reason is said: {}",
            said[0]
        );
        assert_eq!(files(&answers), 0, "a refused pattern finds nothing");

        let answers = grep(r"grep:alpha|regex:\p{L}+", 10, &ctx);
        assert_eq!(
            files(&answers),
            1,
            "the alternative that could be run is answered"
        );
        assert_eq!(
            warnings(&answers).len(),
            1,
            "the refusal is said: {answers:?}"
        );
    }

    /// Overlay hits share `idx = u32::MAX` and must not collapse during merge.
    #[test]
    fn every_live_change_is_answered() {
        let dir = TempTree::new("rgy-searchd-live-many");
        std::fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let mut live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );

        std::fs::write(dir.join("late-one.txt"), b"one\n").unwrap();
        std::fs::write(dir.join("late-two.txt"), b"two\n").unwrap();
        live.apply_events(&[rgy_discovery::UsnRecord {
            file_reference: 0,
            parent_reference: 0,
            usn: 0,
            reason: 0,
            file_attributes: rgy_discovery::FILE_ATTRIBUTE_DIRECTORY,
            name: rgy_engine::console::spell(&root),
        }]);

        let ctx = std::sync::Arc::new(Ctx {
            root: root.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });

        let responses = handle(
            Request::Search {
                q: "late".to_string(),
                limit: 10,
                session: None,
                phases: false,
            },
            &ctx,
        );
        let hits = responses
            .iter()
            .find_map(|r| match r {
                Answer::Frame(Response::Hits { hits, .. }) => Some(hits),
                _ => None,
            })
            .expect("a hits frame");
        assert!(
            hits.iter().any(|h| h.path.ends_with("late-one.txt")),
            "the first new file must be answered; hits={hits:?}"
        );
        assert!(
            hits.iter().any(|h| h.path.ends_with("late-two.txt")),
            "the second new file must be answered too, not collapsed into the first; hits={hits:?}"
        );
    }

    // --- one daemon per name --------------------------------------------------

    #[cfg(windows)]
    #[test]
    fn the_first_instance_claims_the_name_and_the_platform_keeps_it() {
        let path = format!(r"\\.\pipe\rgy-searchd-claim-{}", std::process::id());
        let first =
            create_pipe_instance(&path, true, std::ptr::null_mut()).expect("the name is free");
        let refused =
            create_pipe_instance(&path, true, std::ptr::null_mut()).expect_err("the name is taken");
        assert_eq!(
            refused.raw_os_error(),
            Some(5),
            "ERROR_ACCESS_DENIED is the platform's word for a name that is taken: {refused}"
        );
        let next = create_pipe_instance(&path, false, std::ptr::null_mut())
            .expect("the pool is made beside the first");
        drop(next);
        drop(first);
    }

    #[test]
    fn the_code_of_a_daemon_that_found_another_is_its_own() {
        assert_eq!(EXIT_ANOTHER_DAEMON, 3);
        assert_ne!(EXIT_ANOTHER_DAEMON, 0);
        assert_ne!(EXIT_ANOTHER_DAEMON, 2);
    }

    #[cfg(windows)]
    #[test]
    fn the_question_is_asked_where_the_name_is() {
        use rgy_proto::Endpoint;
        let pipe = daemon_endpoint("pipe:rgy-name", false);
        assert_eq!(pipe, Some(Endpoint::Pipe("rgy-name".to_string())));
        assert_eq!(daemon_endpoint("pipe:rgy-name", true), pipe);
        assert_eq!(
            daemon_endpoint("uds:/tmp/s.sock", false),
            Some(Endpoint::Socket(std::path::PathBuf::from("/tmp/s.sock")))
        );
        assert_eq!(
            daemon_endpoint("stdio", false),
            None,
            "stdio is nobody's name"
        );
        assert_eq!(
            daemon_endpoint("stdio", true),
            Endpoint::registered(),
            "--index-once asks where the registered daemon answers"
        );
        assert_eq!(
            daemon_endpoint("bogus", true),
            None,
            "a transport nobody knows names nothing"
        );
        assert_eq!(spelled(&Endpoint::Pipe("rgy-name".into())), "pipe:rgy-name");
        assert_eq!(spelled(&Endpoint::Stdio), "stdio");
    }

    #[cfg(windows)]
    #[test]
    fn service_listen_accepts_default_and_pipe_only() {
        assert!(service_listen_ok(false, "stdio"));
        assert!(service_listen_ok(true, "pipe:rgy-searchd-alice"));
        assert!(!service_listen_ok(true, "stdio"));
        assert!(!service_listen_ok(true, "uds:/tmp/rgy.sock"));
        assert!(!service_listen_ok(true, "pipe:"));
    }

    #[test]
    fn bare_interactive_launch_is_caught_without_breaking_piped_or_explicit_stdio() {
        assert!(bare_interactive_invocation(true, true));
        assert!(!bare_interactive_invocation(true, false));
        assert!(!bare_interactive_invocation(false, true));
        assert!(!bare_interactive_invocation(false, false));
    }

    #[test]
    fn an_empty_batch_is_not_a_change() {
        assert!(
            !batch_is_a_change(&[]),
            "nothing is not a change, and must not ring the bell"
        );
        let record = rgy_discovery::UsnRecord {
            file_reference: 0,
            parent_reference: 0,
            usn: 0,
            reason: rgy_discovery::USN_REASON_FILE_CREATE,
            file_attributes: 0,
            name: String::from("/tmp/one.txt"),
        };
        assert!(batch_is_a_change(&[record]), "a record is a change");
    }

    #[test]
    fn the_watch_loop_waits_after_a_feed_answered_nothing() {
        assert_eq!(
            turn_of(Ok(rgy_discovery::ChangeBatch::Events(Vec::new()))),
            Turn::Wait,
            "nothing is a wait, and not a change"
        );
        let record = rgy_discovery::UsnRecord {
            file_reference: 0,
            parent_reference: 0,
            usn: 0,
            reason: rgy_discovery::USN_REASON_FILE_CREATE,
            file_attributes: 0,
            name: String::from("/tmp/one.txt"),
        };
        assert_eq!(
            turn_of(Ok(rgy_discovery::ChangeBatch::Events(vec![record.clone()]))),
            Turn::Change(vec![record]),
            "a record is a change"
        );
        assert_eq!(
            turn_of(Ok(rgy_discovery::ChangeBatch::Rescan)),
            Turn::Rescan,
            "a lost history is a rescan"
        );
        assert_eq!(
            turn_of(Err("the feed is gone".to_string())),
            Turn::Stopped("the feed is gone".to_string()),
            "a dead feed ends the loop, and says why"
        );
        assert!(
            EMPTY_BATCH_WAIT >= Duration::from_millis(20)
                && EMPTY_BATCH_WAIT <= Duration::from_secs(1),
            "the wait is bounded: {EMPTY_BATCH_WAIT:?}"
        );
    }

    /// A feed that cannot see all of the tree is re-listed on the clock,
    /// and only when it had nothing to say.
    #[test]
    fn an_incomplete_feed_is_relisted_on_the_clock_when_it_has_nothing_to_say() {
        let due = INCOMPLETE_RELIST_EVERY;
        assert_eq!(on_the_clock(Turn::Wait, true, due), Turn::Rescan);
        assert_eq!(
            on_the_clock(Turn::Wait, true, due - Duration::from_millis(1)),
            Turn::Wait,
            "not before the minute"
        );
        assert_eq!(
            on_the_clock(Turn::Wait, false, due + due),
            Turn::Wait,
            "a feed that covers the tree is left alone"
        );
        let record = rgy_discovery::UsnRecord {
            file_reference: 0,
            parent_reference: 0,
            usn: 0,
            reason: rgy_discovery::USN_REASON_FILE_CREATE,
            file_attributes: 0,
            name: String::from("/tmp/one.txt"),
        };
        assert_eq!(
            on_the_clock(Turn::Change(vec![record.clone()]), true, due + due),
            Turn::Change(vec![record]),
            "a change the feed brought is the change applied"
        );
        assert_eq!(
            on_the_clock(Turn::Rescan, false, Duration::ZERO),
            Turn::Rescan
        );
        assert_eq!(
            on_the_clock(Turn::Stopped("the feed is gone".to_string()), true, due),
            Turn::Stopped("the feed is gone".to_string()),
            "and a dead feed is still dead"
        );
        assert!(
            INCOMPLETE_RELIST_EVERY >= Duration::from_secs(10)
                && INCOMPLETE_RELIST_EVERY <= Duration::from_secs(300),
            "slow enough not to be a load, quick enough to be useful: {INCOMPLETE_RELIST_EVERY:?}"
        );
    }

    #[test]
    fn joining_root_with_trailing_separator_does_not_double_slash() {
        let join_root = |root: &str, rel: &str, sep: char| {
            let rel = rel.trim_start_matches(['/', '\\']);
            let mut full = root.to_string();
            if !rel.is_empty() {
                if !full.ends_with(['/', '\\']) {
                    full.push(sep);
                }
                full.push_str(rel);
            }
            full
        };
        assert_eq!(join_root("/", "/etc/hosts", '/'), "/etc/hosts");
        assert_eq!(join_root("/", "", '/'), "/");
        assert_eq!(
            join_root("C:\\", "\\Windows\\a.txt", '\\'),
            "C:\\Windows\\a.txt"
        );
    }

    #[test]
    fn serve_scope_and_flags_behave_accurately() {
        assert!(path_in_scope(b"/repo", b"/repo/src/main.rs"));
        assert!(path_in_scope(b"/repo/", b"/repo/src/main.rs"));
        assert!(path_in_scope(b"/repo/src/main.rs", b"/repo/src/main.rs"));
        assert!(!path_in_scope(b"/repo", b"/repo2/src/main.rs"));
        assert!(path_in_scope(b"/", b"/any/file"));

        let argv: Vec<String> = ["-g", "*.rs", "needle", "/repo"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (pat, fixed, ml, da, scope) = serve_pattern(&argv).unwrap();
        assert_eq!(pat, "needle");
        assert!(!fixed);
        assert!(!ml);
        assert!(!da);
        assert_eq!(scope, vec!["/repo"]);

        let ml_argv: Vec<String> = ["--multiline-dotall", "alpha.*beta", "/repo"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (pat, fixed, ml, da, scope) = serve_pattern(&ml_argv).unwrap();
        assert_eq!(pat, "alpha.*beta");
        assert!(!fixed);
        assert!(ml);
        assert!(da);
        assert_eq!(scope, vec!["/repo"]);
    }

    #[test]
    fn daemon_grep_supports_multiline_and_dotall() {
        let dir = TempTree::new("ml-grep");
        std::fs::write(dir.join("sample.txt"), "one\nalpha mid\nbeta end\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();
        let source = PortableSource::new(root.clone(), 2);
        let live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );
        let ctx = Ctx {
            root,
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(live),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        };

        let hits = grep_with_options(r"regex:alpha.*\nbeta", 10, true, false, &ctx);
        let found = hits.iter().find_map(|a| match a {
            Answer::Frame(Response::GrepFiles { files, .. }) => Some(files),
            _ => None,
        });
        let files = found.expect("grep files frame");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].lines[0].0, 2);
        assert_eq!(files[0].lines[0].1, "alpha mid\nbeta end");

        let dot_hits = grep_with_options("regex:alpha.*beta", 10, true, true, &ctx);
        let dot_files = dot_hits.iter().find_map(|a| match a {
            Answer::Frame(Response::GrepFiles { files, .. }) => Some(files),
            _ => None,
        });
        assert_eq!(dot_files.unwrap().len(), 1);
    }

    #[test]
    fn usage_mentions_walk_exclusion_flags() {
        let u = usage_text();
        assert!(u.contains("--rgyignore"));
        assert!(u.contains("--no-symlinks"));
        assert!(u.contains("--skip-remote-fs"));
        assert!(u.contains("--exclude-profile <none|dev|cloud|dev,cloud|all>"));
        assert!(u.contains("--exclude <pattern>"));
        assert!(u.contains("--config <file>"));
        assert!(u.contains("--no-config"));
    }

    #[test]
    fn searchd_config_merges_with_cli_overrides() {
        let toml = r#"
            roots = ["/alpha", "/beta"]
            listen = "uds:/tmp/cfg.sock"
            threads = 6
            gitignore = true
            skip_remote_fs = true
            exclude_profile = "cloud"
            excludes = ["*.bak"]
            max_age = "30m"
        "#;
        let (cfg, warnings) = config::SearchdConfig::parse(toml);
        assert!(warnings.is_empty(), "{warnings:?}");

        let cli = parse_cli(&["--exclude".into(), "*.tmp".into()]);
        let opts = merge_options(cli, &cfg);
        assert_eq!(opts.roots, vec!["/alpha", "/beta"]);
        assert_eq!(opts.listen, "uds:/tmp/cfg.sock");
        assert_eq!(opts.threads, Some(6));
        assert!(opts.gitignore);
        assert!(opts.skip_remote_fs);
        assert_eq!(
            opts.exclude_profile,
            rgy_discovery::ignore::ExclusionProfile::Cloud
        );
        assert_eq!(opts.excludes, vec![b"*.bak".to_vec(), b"*.tmp".to_vec()]);
        assert_eq!(opts.max_age, Some(Duration::from_secs(30 * 60)));

        let cli_over = parse_cli(&[
            "--root".into(),
            "/gamma".into(),
            "--root=/delta".into(),
            "--listen".into(),
            "stdio".into(),
        ]);
        let opts_over = merge_options(cli_over, &cfg);
        assert_eq!(opts_over.roots, vec!["/gamma", "/delta"]);
        assert_eq!(opts_over.listen, "stdio");
    }

    #[test]
    fn multi_root_search_status_and_resolve() {
        let base_tmp = std::env::temp_dir().join(format!("rgy-multi-root-{}", std::process::id()));
        let dir_a = base_tmp.join("a");
        let dir_b = base_tmp.join("b");
        let _ = std::fs::remove_dir_all(&base_tmp);
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::write(dir_a.join("alpha_report.txt"), b"alpha").unwrap();
        std::fs::write(dir_b.join("beta_report.txt"), b"beta").unwrap();

        let root_a = dir_a.to_string_lossy().into_owned().into_bytes();
        let root_b = dir_b.to_string_lossy().into_owned().into_bytes();
        let idx_a = Index::build(
            PortableSource::new(root_a.clone(), 1).enumerate().unwrap(),
            0,
            0,
            &root_a,
        );
        let idx_b = Index::build(
            PortableSource::new(root_b.clone(), 1).enumerate().unwrap(),
            0,
            0,
            &root_b,
        );
        let ctx = Ctx {
            root: root_a.clone(),
            home: String::new(),
            tv_dir: None,
            live: std::sync::RwLock::new(Live::with_root(idx_a, &root_a)),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_REPLAYED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: vec![ExtraRoot {
                root: root_b.clone(),
                live: std::sync::RwLock::new(Live::with_root(idx_b, &root_b)),
            }],
        };

        let status = status_frame(&ctx);
        assert!(status.contains("\"docs\":4"), "{status}");

        let answers = handle(
            Request::Search {
                q: "report".into(),
                limit: 10,
                phases: false,
                session: None,
            },
            &ctx,
        );
        let paths: Vec<String> = answers
            .iter()
            .find_map(|a| match a {
                Answer::Frame(Response::Hits { hits, .. }) => {
                    Some(hits.iter().map(|h| h.path.clone()).collect())
                }
                _ => None,
            })
            .expect("hits frame");
        assert!(
            paths.iter().any(|p| p.ends_with("alpha_report.txt")),
            "{paths:?}"
        );
        assert!(
            paths.iter().any(|p| p.ends_with("beta_report.txt")),
            "{paths:?}"
        );

        let res_b = resolve("beta_report.txt", &ctx);
        match res_b {
            Answer::Frame(Response::Resolved { path, .. }) => {
                assert!(path.ends_with("beta_report.txt"), "{path}");
            }
            other => panic!("unexpected resolve response: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&base_tmp);
    }

    #[test]
    fn idle_timeout_cli_and_systemd_listen_fds_validation() {
        let cli = parse_cli(&[
            "--root".into(),
            ".".into(),
            "--idle-timeout".into(),
            "15m".into(),
        ]);
        assert_eq!(cli.idle_timeout, Some(Duration::from_secs(900)));

        assert!(systemd_listen_fds_match(Some("4242"), Some("1"), 4242));
        assert!(!systemd_listen_fds_match(Some("4242"), Some("1"), 9999));
        assert!(!systemd_listen_fds_match(Some("4242"), Some("0"), 4242));
        assert!(!systemd_listen_fds_match(None, Some("1"), 4242));
    }

    #[cfg(unix)]
    #[test]
    fn serve_uds_answers_then_hibernates_on_idle_timeout() {
        use std::io::{BufRead, Write};
        let dir = std::path::PathBuf::from("/tmp").join(format!(
            "rgy-sd1-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("d.sock");
        let root_b = dir.to_string_lossy().as_bytes().to_vec();
        let idx = Index::build(vec![], 0, 0, b"");
        let ctx = std::sync::Arc::new(Ctx {
            root: root_b.clone(),
            home: String::new(),
            tv_dir: None,
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            live: std::sync::RwLock::new(Live::with_root(idx, &root_b)),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });
        let sock_str = sock.to_string_lossy().into_owned();
        let server = std::thread::spawn(move || {
            serve_uds(&sock_str, &ctx, false, Some(Duration::from_millis(1200)));
        });
        for _ in 0..80 {
            if sock.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut client = std::os::unix::net::UnixStream::connect(&sock).expect("connect");
        writeln!(client, "{{\"op\":\"status\"}}").unwrap();
        client.flush().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(client)
            .read_line(&mut line)
            .unwrap();
        assert!(line.contains("\"op\":\"status\""), "{line}");
        server.join().expect("server exits cleanly after idle");
        assert!(!sock.exists(), "socket removed on clean hibernation");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn serve_uds_resets_idle_timer_across_multiple_queries_then_hibernates() {
        use std::io::{BufRead, Write};
        let dir = std::path::PathBuf::from("/tmp").join(format!(
            "rgy-sd2-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("d.sock");
        let root_b = dir.to_string_lossy().as_bytes().to_vec();
        let idx = Index::build(vec![], 0, 0, b"");
        let ctx = std::sync::Arc::new(Ctx {
            root: root_b.clone(),
            home: String::new(),
            tv_dir: None,
            tv_store: std::sync::RwLock::new(None),
            tv_rescan_pending: std::sync::atomic::AtomicBool::new(false),
            tv_sync_tx: None,
            live: std::sync::RwLock::new(Live::with_root(idx, &root_b)),
            catch_up: std::sync::atomic::AtomicU8::new(CATCH_UP_RELISTED),
            feed: std::sync::atomic::AtomicU8::new(FEED_NONE),
            changed: Changed::new(),
            content: std::sync::Mutex::new(None),
            wants_content: std::sync::atomic::AtomicBool::new(false),
            sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
            sessions_next: std::sync::atomic::AtomicU64::new(0),
            extra_roots: Vec::new(),
        });
        let sock_str = sock.to_string_lossy().into_owned();
        let server = std::thread::spawn(move || {
            serve_uds(&sock_str, &ctx, false, Some(Duration::from_millis(1800)));
        });
        for _ in 0..80 {
            if sock.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Four queries 650ms apart (1950ms cumulative > 1800ms window) prove each query resets
        // the idle timer while giving >1.1s per-query scheduler headroom on busy CI VMs.
        for round in 0..4 {
            let mut client = std::os::unix::net::UnixStream::connect(&sock)
                .unwrap_or_else(|e| panic!("round {round} connect failed: {e}"));
            writeln!(client, "{{\"op\":\"status\"}}").unwrap();
            client.flush().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(client)
                .read_line(&mut line)
                .unwrap();
            assert!(line.contains("\"op\":\"status\""), "round {round}: {line}");
            if round < 3 {
                std::thread::sleep(Duration::from_millis(650));
            }
        }
        server
            .join()
            .expect("server exits cleanly after final idle");
        assert!(!sock.exists(), "socket removed after idle hibernation");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rescan_schedule_coalesces_caps_delay_and_respects_cooldown() {
        let t0 = std::time::Instant::now();
        let mut sched = RescanSchedule::default();

        sched.record_rescan(t0, String::from("overflow 1"));
        assert!(
            sched
                .take_if_due(t0 + Duration::from_millis(1900))
                .is_none()
        );

        // Another overflow extends debounce, keeping the original reason and counting both.
        sched.record_rescan(t0 + Duration::from_millis(1500), String::from("overflow 2"));
        assert!(
            sched
                .take_if_due(t0 + Duration::from_millis(3400))
                .is_none()
        );
        assert_eq!(
            sched.take_if_due(t0 + Duration::from_millis(3500)),
            Some((String::from("overflow 1"), 2))
        );

        // Continuous overflows are capped by RESCAN_MAX_DELAY from the first overflow.
        sched.record_rescan(t0, String::from("storm"));
        for step in [1500u64, 3000, 4500] {
            sched.record_rescan(t0 + Duration::from_millis(step), String::from("storm"));
        }
        assert!(
            sched
                .take_if_due(t0 + Duration::from_millis(4999))
                .is_none()
        );
        assert_eq!(
            sched.take_if_due(t0 + RESCAN_MAX_DELAY),
            Some((String::from("storm"), 4))
        );

        // Cooldown holds back the next rescan for RESCAN_COOLDOWN after mark_finished.
        let done = t0 + Duration::from_secs(10);
        sched.mark_finished(done);
        sched.record_rescan(done + Duration::from_secs(1), String::from("after"));
        assert!(
            sched
                .take_if_due(done + Duration::from_millis(4999))
                .is_none()
        );
        assert_eq!(
            sched.take_if_due(done + RESCAN_COOLDOWN),
            Some((String::from("after"), 1))
        );
    }

    #[test]
    fn folders_of_and_list_all_skip_dead_and_excluded_dirs() {
        let dir = TempTree::new("rescan-skip");
        std::fs::create_dir_all(dir.join("keep")).unwrap();
        std::fs::create_dir_all(dir.join("drop")).unwrap();
        std::fs::create_dir_all(dir.join("excluded")).unwrap();
        std::fs::write(dir.join("keep/a.txt"), b"ok").unwrap();
        std::fs::write(dir.join("drop/b.txt"), b"gone").unwrap();
        std::fs::write(dir.join("excluded/c.txt"), b"skip").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        let source = PortableSource::new(root.clone(), 2);
        let mut live = Live::with_root(
            Index::build(source.enumerate().expect("walk"), 0, 1, b"/"),
            &root,
        );
        let opts = rgy_discovery::ignore::WalkOptions {
            excludes: vec![b"excluded/".to_vec()],
            ..Default::default()
        };
        live.set_walk_options(opts);

        // Before refreshing root, `excluded/` is still alive in `base`, so `folders_of` skips it by rule.
        let (before, before_dead, before_excluded) = folders_of(&live, &root);
        assert_eq!(before_dead, 0);
        assert_eq!(before_excluded, 1, "excluded folder should be skipped");
        assert!(
            !before.iter().any(|f| f.ends_with(b"/excluded")),
            "excluded folder leaked: {before:?}"
        );

        // Remove `drop/` and refresh root: `apply_dir` kills both deleted `drop/` and newly excluded `excluded/`.
        std::fs::remove_dir_all(dir.join("drop")).unwrap();
        live.apply_dir(&root, false);

        let (folders, skipped_dead, skipped_excluded) = folders_of(&live, &root);
        assert_eq!(
            skipped_dead, 2,
            "deleted and pruned excluded base folders should be skipped"
        );
        assert_eq!(skipped_excluded, 0);
        assert!(
            folders.iter().any(|f| f.ends_with(b"/keep")),
            "keep folder missing: {folders:?}"
        );
        assert!(
            !folders.iter().any(|f| f.ends_with(b"/drop")),
            "dead folder leaked: {folders:?}"
        );
        assert!(
            !folders.iter().any(|f| f.ends_with(b"/excluded")),
            "excluded folder leaked: {folders:?}"
        );

        let (_listed, stats) = list_all(&live, &root);
        assert_eq!(stats.folders, folders.len());
        assert_eq!(stats.skipped_dead, 2);
        assert_eq!(stats.skipped_excluded, 0);
    }
}
