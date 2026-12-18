// SPDX-License-Identifier: Apache-2.0

//! searchd — the merged search daemon.
//!
//! Indexes `--root` once at startup and answers JSON-lines requests. Three
//! fronts, two framings:
//!
//! - transports: **stdio** (default), **`--listen uds:<path>`** (Unix),
//!   **`--listen pipe:<name>`** (Windows named pipe `\\.\pipe\<name>`);
//! - framings: the **proto** lines shared with `searchctl` (default) and
//!   **`--serve`**, the rgx compatibility front (argv-array per line in,
//!   `{"rgx":"begin"/"end"}` framing and rg `--json` match messages out).
//!
//! The index stays warm in memory: every query opens a 250 ms keep-warm
//! window (the keep-warm spinner) so typing stays at latency. Content
//! `grep:` runs the trigram candidate scan + rgx-engine confirm; with
//! `--tv-dir` it is answered by the TV pack store instead.
//!
//! `--index` reuses an index built by an earlier run (or `searchctl`) instead
//! of walking the tree at every daemon start. As there, freshness is explicit:
//! `--reindex` forces a rebuild, `--max-age` expires one, and a sidecar pins
//! the root so another tree's index is refused rather than loaded. An index
//! with no `--max-age` of its own expires after [`persist::DEFAULT_MAX_AGE`]
//! — a saved index is a snapshot, and a snapshot of any age served without
//! saying so is how a search ends up missing a file created yesterday.
//!
//! Where the OS keeps a change journal (Windows), the index carries the
//! position it is current as of, and a restart resumes the journal there:
//! the changes that happened while the daemon was off are replayed instead of
//! being missed. Where there is no journal, the tree is walked again — and
//! the status answer says which of the two happened, because "replayed" and
//! "relisted" are the difference between an index that caught up and one that
//! did not.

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

// One of mimalloc's own tuning knobs. `mimalloc` (the crate) does not
// re-export the sys crate, but its symbols are linked into this binary
// because it is the global allocator, so declaring the one we need here
// resolves at link time.
//
// Why it matters: building an index allocates a dozen per-entry `Vec`s plus
// the walk's `Listing`s -- roughly 190 bytes per name at peak -- and then drops
// them all when the finished blob is returned. On Windows mimalloc keeps freed
// pages in its arenas for reuse and only purges them after a quiet window
// (1000 ms by default in mimalloc v3, 10 ms in v2) with *no* allocations at
// all. A daemon that is answering requests or following a change feed never
// gets such a window, so the whole build peak stays resident for the life of
// the process: measured 158 MB for 800k names when only ~25 MB is actually
// live. Setting the purge delay to 0 releases those pages as they are freed.
// (On Linux the same pages are decommitted anyway, so the option is a no-op
// there -- measured 19 MB with and without it.)
unsafe extern "C" {
    fn mi_option_set(option: i32, value: std::ffi::c_long);
}

// Only the test that pins the enum position needs to read an option back.
#[cfg(test)]
unsafe extern "C" {
    fn mi_option_get(option: i32) -> std::ffi::c_long;
}

/// mimalloc's `mi_option_purge_delay` (see `mimalloc.h`: "memory purging is
/// delayed by N milli seconds; use 0 for immediate purging"). It is position
/// 15 in the `mi_option_t` enum of both the v2 and v3 headers bundled with
/// `libmimalloc-sys`; neither Rust crate re-exports the name, so the numeric
/// position lives here and `tests::the_purge_delay_option_is_the_one_we_set`
/// reads the default back to catch a reorder after an allocator upgrade.
const MI_OPTION_PURGE_DELAY: i32 = 15;

/// Ask the allocator to purge freed pages immediately.
///
/// This has to run **before** the index build allocates its transient Vecs:
/// purging happens on free, so setting the option afterwards is too late for
/// the memory we actually want back. mimalloc reads its options lazily on
/// first use, so a call at the top of `main` is early enough.
fn purge_on_free() {
    // SAFETY: a plain mimalloc entry point with scalar arguments; the symbol
    // is linked through the global allocator.
    unsafe {
        mi_option_set(MI_OPTION_PURGE_DELAY, 0);
    }
}

/// How often the startup walk reports what it has covered.
const REPORT_EVERY: Duration = Duration::from_millis(500);

/// The two values the catch-up answer carries, as the atomic holds them.
const CATCH_UP_REPLAYED: u8 = 0;
const CATCH_UP_RELISTED: u8 = 1;

/// How long the startup waits for the live feed to be armed.
///
/// The feed has to be armed before the tree is walked again — a change that
/// happens while the walk runs must not be missed by both — and the status
/// answer has to know whether the tree is followed. The wait is bounded: a
/// feed that takes this long to open is a platform that is slow, and the
/// daemon answers rather than waits for it.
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
    /// The live name index. `RwLock` because a live-update feed (the `Watch`
    /// thread) applies changes to it while query threads read it: readers
    /// take `read()`, the updater `write()`. Searchers hold a read guard for
    /// the length of one query, so an apply waits for in-flight answers and
    /// never lands mid-query.
    ///
    /// The `Watch` thread applies the feed's changes to this index. Its
    /// shape, so the next hand does not re-derive it:
    /// - A platform `rgy_discovery::Watch` (InotifyWatch / UsnWatch / fsevents)
    ///   is constructed on a background thread and polled with `next_batch`;
    ///   `Live::run_watch_feed` is the loop body (already tested), so this is
    ///   just the factory + `spawn`.
    /// - Each `UsnRecord` names the changed path in `name`, and
    ///   `parent_reference` is the file reference of the folder the change
    ///   happened in. So the folder to re-list is the parent of `name`,
    ///   applied via `Live::apply_dir(parent, false)`; `ChangeBatch::Rescan`
    ///   becomes `apply_dir(root, true)`.
    /// - The Windows feed rebuilds the path from the MFT: the journal names
    ///   a file and its parent's file reference, and nothing else, so the
    ///   record's name is a path the disk can open.
    /// - The separators are normalized before `apply_dir`: the record's
    ///   name arrives in the platform's separator (`\` on Windows) while
    ///   this index stores `/`-separated paths (`openable`/`join`/
    ///   `dir_prefix` all push `/`). Without that, the overlay's keys land
    ///   in a different spelling than `wanted`'s `dir_prefix` and the
    ///   change is silently missed -- the same class of path-space bug
    ///   `wanted`/`wants` already crossed once.
    /// - The Windows factory is the heavy one: `UsnWatch::new(Indexer)` and
    ///   `Indexer::new(&Volume)` borrow up a chain (Volume ->
    ///   Indexer<'a> -> UsnWatch<'a>), so a `'static` thread either holds all
    ///   three or `Box::leak`s the Volume/Indexer for the daemon's life. The
    ///   Volume open + USN journal setup is OS-specific and hard to test here;
    ///   `discovery-linux`'s `InotifyWatch::new(&root)` is the simple case.
    live: std::sync::RwLock<Live>,
    /// How this process caught up, as the status answer reports it.
    ///
    /// The platform's capability (`rgy_discovery_dispatch::catch_up_for`) says
    /// what the OS *could* do; this says what this process *did*, which is
    /// the only claim the answer can honestly make — and nothing replays
    /// unless a watermark was saved and the journal still covers it. The
    /// watch thread corrects it to "relisted" when the feed loses its
    /// history, because then nothing was replayed.
    catch_up: std::sync::atomic::AtomicU8,
    /// The state of the live-change feed, as the status answer reports it.
    ///
    /// The protocol's status shape has no room for it, and a daemon whose
    /// feed died answers on a frozen index: a reader that is not told that
    /// the tree is no longer followed is told a tree that is.
    feed: std::sync::atomic::AtomicU8,
    /// The bell the content thread waits on.
    ///
    /// The content thread used to re-diff the whole index twenty times a
    /// second; the tree does not change twenty times a second. It waits
    /// here instead, and the watch thread rings the bell when the overlay
    /// moved.
    changed: Changed,
    /// The content index, when the daemon has built one.
    ///
    /// The trigram postings are what let a `grep:` rule most files out
    /// before they are read: with the index the search opens the
    /// candidates, without it the search opens everything the name filters
    /// name. The daemon builds it the first time a content search asks for
    /// it -- a daemon that is never asked to grep never pays for it.
    ///
    /// It is behind a lock of its own: the thread that builds it takes the
    /// lock for the cheap half (what should be indexed) and the search
    /// takes it for the postings.
    content: std::sync::Mutex<Option<content::Content>>,
    /// Set when a content search has been asked for: what tells the
    /// content thread there is something to build an index for.
    wants_content: std::sync::atomic::AtomicBool,
    /// The incremental search sessions, one per client.
    ///
    /// A session holds the last result set and re-ranks it when the query
    /// narrows, instead of walking the index again. The id is the client's
    /// own: the protocol carries it, so two clients (two windows of the
    /// TUI) do not share a session and neither one's keystrokes disturb
    /// the other's.
    ///
    /// The session is held behind an `Arc`, because the search takes it out
    /// of the map and runs with the map's lock dropped: the lock is held
    /// for the length of a search otherwise, and every client would wait
    /// for every other client's keystroke.
    sessions: std::sync::Mutex<
        std::collections::HashMap<u64, std::sync::Arc<rgy_name_core::session::Session>>,
    >,
    /// The ids the daemon names itself.
    ///
    /// The session id is the client's to keep, and the daemon's to hand
    /// out: a client that does not name one gets one from here, and the
    /// answer says which — that is the round trip that lets the next
    /// keystroke be answered from the previous answer instead of from the
    /// index.
    ///
    /// The ids the daemon names live above the ones the clients name: a
    /// client's id is a counter of its own (the launcher's starts at one),
    /// and the daemon's has the top bit set. The two spaces cannot meet,
    /// and a client that names an id the daemon would have named does not
    /// land on a session of somebody else's.
    sessions_next: std::sync::atomic::AtomicU64,
    extra_roots: Vec<ExtraRoot>,
}

impl Ctx {
    /// The daemon's own session ids live above the clients' and below the
    /// wire's exactness limit.
    ///
    /// The two bounds are both real. The ids a client names are small
    /// counters, and the daemon's own are above them, so the two spaces
    /// cannot meet — a client that names a daemon id does not land on
    /// somebody else's session. And the wire carries a number as an
    /// `f64` (`rgy_proto`'s own JSON reader), so an integer above `2^53`
    /// does not survive the round trip: the daemon's id would reach the
    /// client as a different number, and the client would ask for the
    /// re-rank of the wrong session. `2^52` and `2^53` are the two ends
    /// of the space the daemon may name in.
    const DAEMON_SESSIONS: u64 = 1 << 52;
    /// The first id above the daemon's space: the wire's exactness limit.
    const SESSION_LIMIT: u64 = 1 << 53;

    /// A session id the daemon names.
    ///
    /// The id is the session the daemon keeps the answer under, and the
    /// answer says which one it is: a client that does not name a session
    /// gets one from here, sends it back with the next question, and the
    /// daemon re-ranks the answer it already has.
    ///
    /// **The id is unguessable, and that is what makes the round trip
    /// safe.** The id is a capability: a client that names it re-ranks the
    /// answer the daemon keeps under it, and a client that guesses it
    /// lands on somebody else's result set. The ids used to come out of a
    /// counter, and a counter cannot be a capability — the second client
    /// could name the first client's id, because the first client's id
    /// was the first number after the line — so the daemon refused every
    /// id in its own space, including the ones it had just issued. The
    /// answer it put on the wire was a name it would not take back, and
    /// the round trip the protocol promises never happened.
    ///
    /// The id comes from the process's own random seed instead, so a
    /// client that holds one is holding a capability and a client that
    /// does not hold one cannot reach the answer.
    ///
    /// The id is in the daemon's space, `[2^52, 2^53)`: above the ids a
    /// client names and below the wire's exactness limit, so the number
    /// the daemon sends is the number the daemon reads back.
    fn new_session(&self) -> Option<u64> {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};

        // The entropy: the hash map's own hasher, which every process
        // seeds differently and every call re-keys. The counter goes in
        // so that two calls in the same process do not collide.
        let n = self.sessions_next.fetch_add(1, Ordering::Relaxed);
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(n);
        let raw = hasher.finish();

        // Into the daemon's space: the line itself, and the 52 bits below
        // it that the hash filled. The id is under the wire's limit, so it
        // survives the round trip as the very number that was sent.
        let width = Self::SESSION_LIMIT - Self::DAEMON_SESSIONS;
        let id = Self::DAEMON_SESSIONS | (raw & (width - 1));
        // The id enters the map here: the daemon issues it, and an id the
        // daemon issues is one the daemon takes back.
        //
        // The id used to enter the map only inside the search that used it,
        // and a query with alternatives (`|`) never got that far -- the
        // search returns before the session is looked up. So the daemon
        // handed out an id, put it on the wire, and then refused it: the
        // client's next keystroke named an id the daemon said was not
        // its own, and the answer came back with a different session. The
        // session is empty here, and that is right: it is the receipt for
        // the id, not the results.
        let session = std::sync::Arc::new(rgy_name_core::session::Session::new(id));
        self.sessions.lock().unwrap().insert(id, session);
        Some(id)
    }

    /// Whether the daemon has issued this session and still keeps it.
    ///
    /// The sessions that have been idle for too long are trimmed away, so
    /// an id the daemon issued can stop being one: the client that holds
    /// it gets a fresh session, and the answer it was re-ranking is gone.
    ///
    /// This is the whole of the daemon's answer to "is this id yours?".
    /// The ids are unguessable, so a client that names one of them is
    /// holding it — and a client that names an id the daemon never issued
    /// is refused, and given a fresh one.
    fn has_session(&self, id: u64) -> bool {
        self.sessions.lock().unwrap().contains_key(&id)
    }

    /// How the index caught up after the last restart (the live-feed
    /// honesty rule).
    ///
    /// What this process did: the change journal was resumed at the saved
    /// watermark and the backlog applied (`Replayed`), or it was not
    /// (`Relisted` — the tree was walked, or the platform keeps no journal
    /// to resume).
    fn catch_up(&self) -> CatchUp {
        match self.catch_up.load(Ordering::Relaxed) {
            CATCH_UP_REPLAYED => CatchUp::Replayed,
            _ => CatchUp::Relisted,
        }
    }

    /// Record that the feed lost its history: nothing was replayed, so the
    /// tree was walked again and the answer has to change with it.
    fn set_relisted(&self) {
        self.catch_up.store(CATCH_UP_RELISTED, Ordering::Relaxed);
    }

    /// The feed's state, as the status answer reports it.
    fn feed_state(&self) -> rgy_proto::Feed {
        match self.feed.load(Ordering::Relaxed) {
            FEED_LIVE => rgy_proto::Feed::Live,
            FEED_GONE => rgy_proto::Feed::Gone,
            _ => rgy_proto::Feed::None,
        }
    }

    /// The feed died: the tree is not followed any more, and the answer
    /// has to say so.
    fn set_feed_gone(&self) {
        self.feed.store(FEED_GONE, Ordering::Relaxed);
    }

    /// Search the alternatives through the client's session.
    ///
    /// The session is the incremental-search id: the
    /// daemon keeps one per id, and a query that narrows the previous one
    /// is answered by re-ranking the previous result set instead of
    /// walking the index again. The facet replay path is
    /// the same session: a facet selection that has not changed replays
    /// the previous answer instead of searching again.
    ///
    /// The answers are the same either way -- the session is an
    /// optimisation, not a different search -- so this is only about the
    /// work. An alternative (`|`) is searched on its own: a session holds
    /// one result set, and a query with alternatives is not one query.
    ///
    /// **A query that fails closed answers nothing on every route.** The
    /// engine refuses a query with an unknown `type:` and answers it with
    /// nothing. The session's path knows the flag too — it is a property of
    /// the query, not of one caller's routing — so the route that named a
    /// session answers with nothing like the route that did not. The
    /// session route used to break the rule, and the workaround that hid
    /// it is gone: the refusal now lives in the engine, where the fresh
    /// path keeps it, and the two cannot drift.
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
        // The request's own cap becomes the query's cap, the way it does
        // without a session: the query's `limit:` is the query's, and the
        // request carries one too. The session path used to ignore the
        // request's, and answered with the query's default -- a request
        // for ten hits came back with fifty.
        let mut q = alts[0].clone();
        q.limit = limit;
        // The session is taken out of the map under the lock and the lock is
        // dropped before the search. The search is the slow part, and a lock
        // held across it makes every client wait for every other client's
        // keystroke -- which is the opposite of what a session is for.
        let session = {
            let mut sessions = self.sessions.lock().unwrap();
            sessions
                .entry(id)
                .or_insert_with(|| std::sync::Arc::new(rgy_name_core::session::Session::new(id)))
                .clone()
        };
        session.search_replaying_facets(searcher, &q)
    }

    /// Drop the sessions that have been idle for `idle`.
    ///
    /// The map grew by one entry for every id a client ever used, and a
    /// client that reconnects with a new id leaves one behind for every
    /// connection it ever made. A session nobody has used for a while is
    /// worth nothing: the next query reads the index again anyway.
    fn trim_sessions(&self, idle: std::time::Duration) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, s| !s.idle_for(idle));
    }
}

/// The feed's state, as the status answer reports it.
///
/// The protocol's status shape has no room for it, and a daemon whose
/// feed died answers on a frozen index: a reader that is not told that
/// the tree is no longer followed is told a tree that is.
const FEED_NONE: u8 = 0;
/// The feed runs: the tree is followed.
const FEED_LIVE: u8 = 1;
/// The feed died: the index is a snapshot from here on.
const FEED_GONE: u8 = 2;

/// The bell the content thread waits on.
///
/// The content thread used to re-diff the whole index twenty times a
/// second — a full pass over every path, a `Vec` per file and a sort —
/// and the tree does not change twenty times a second. It waits here
/// instead: the watch thread rings the bell when the overlay moved (the
/// feed's position and the overlay's own revision both move with the
/// tree), and the thread wakes for that and for nothing else.
struct Changed {
    /// How many times the tree has moved.
    times: std::sync::Mutex<u64>,
    /// Woken when it has.
    bell: std::sync::Condvar,
}

impl Changed {
    const fn new() -> Changed {
        Changed {
            times: std::sync::Mutex::new(0),
            bell: std::sync::Condvar::new(),
        }
    }

    /// The tree moved: wake the thread that waits for it.
    fn ring(&self) {
        let mut times = self.times.lock().unwrap();
        *times += 1;
        self.bell.notify_all();
    }

    /// How many times the tree has moved so far.
    fn count(&self) -> u64 {
        *self.times.lock().unwrap()
    }

    /// Wait until the tree has moved more than `after` times.
    fn wait(&self, after: u64) -> u64 {
        let mut times = self.times.lock().unwrap();
        while *times <= after {
            times = self.bell.wait(times).unwrap();
        }
        *times
    }
}

/// What the daemon answers with.
///
/// The frames of the protocol, and the one the daemon writes itself: the
/// status frame carries a fact the protocol's status shape has no room
/// for — whether the tree is still being followed — and the field is
/// additive, so a reader that does not know it reads the status as it
/// was before it existed.
#[derive(Debug)]
enum Answer {
    /// A frame of the protocol.
    Frame(Response),
    /// A line the daemon wrote.
    Line(String),
}

impl Answer {
    /// The line this answer is written as.
    fn to_json(&self) -> String {
        match self {
            Answer::Frame(r) => r.to_json(),
            Answer::Line(l) => l.clone(),
        }
    }
}

/// The status answer: the protocol's frame with the feed's state added.
///
/// The protocol's status shape is four fields, and the daemon knows a
/// fifth one: whether the tree is still being followed. The four fields
/// are the protocol's, byte for byte — the frame is the protocol's own —
/// and the fifth is added to it. The field is additive: a reader that
/// does not know it reads the status as it was before it existed.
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
        // Whether the content layer is answered by the pack store
        // or by a walk. A client that knows the difference can say
        // which one it is getting.
        tv: ctx.tv_dir.is_some(),
        // Whether the tree is still being followed. The field is the
        // protocol's: the daemon says what the feed is doing, and the
        // wire is where the things that go on it are spelled.
        feed: ctx.feed_state(),
        // Who the daemon is: its process id and how long it has been up.
        // A reader that is told a daemon is running wants to be able to
        // point at it, and to tell it from another daemon that took the
        // socket while this one was down.
        pid: Some(std::process::id()),
        uptime_s: Some(started().elapsed().as_secs()),
    }
    .to_json()
}

/// When the daemon started.
///
/// The uptime is a PROCESS fact and not a context fact, so it lives in a
/// static: the context is rebuilt by twenty tests, and the daemon's age
/// is not theirs.
static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn started() -> Instant {
    *STARTED.get_or_init(Instant::now)
}

/// Print the usage and leave. `code` is the exit status: 0 when the
/// user asked for help, 2 for the rg convention's "bad invocation".
///
/// The stream follows the status: the help is an answer, and an answer
/// goes to stdout — `searchd --help | less` shows the reader nothing
/// when the help goes to stderr. The complaint about a bad invocation
/// goes to stderr, because that one is not an answer.
fn usage(code: i32) -> ! {
    if code == 0 {
        rgy_engine::outln!("{}", usage_text());
    } else {
        rgy_engine::errln!("{}", usage_text());
    }
    std::process::exit(code);
}

/// The usage text.
fn usage_text() -> String {
    "searchd [--config <file>] [--no-config] [--root <dir>]... [--index <file>] [--reindex] [--max-age <dur>]\n         [--gitignore] [--rgyignore] [--no-symlinks] [--skip-remote-fs]\n         [--exclude-profile <none|dev|cloud|dev,cloud|all>] [--exclude <pattern>]\n         [--tv-dir <store>] [--listen stdio|uds:<path>|pipe:<name>] [--serve]\n         [--threads <n>] [--index-once] [--log <file>]\n         (Windows) --service --user <account>\n\n\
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

/// Whether the daemon should give its console back.
///
/// The stdio front is the exception: there the standard output IS the
/// protocol, and a console given back would take it with it.
///
/// Everywhere else the daemon answers a socket, and the console Windows
/// gave it is a window the reader did not ask for.
fn should_give_the_console_away(listen: &str) -> bool {
    listen != "stdio"
}

/// Where the diagnostics go.
///
/// A Windows background service has no console: the task scheduler starts
/// the daemon without one, so a diagnostic written to the standard error is
/// a diagnostic that is LOST — and a lost diagnostic is how a daemon dies
/// quietly. So on Windows the daemon writes them to a file when it has no
/// terminal to write them to, and the file is named by `--log` or defaults
/// to the cache directory's `searchd.log`.
///
/// The other platforms need nothing: systemd keeps the journal and launchd
/// keeps the log, and the daemon's output goes where the platform's own
/// tools can read it.
fn send_diagnostics_to_a_file(log: Option<&str>) {
    // A named file is the reader's own instruction, and it is obeyed on
    // every platform.
    //
    // Without one, the question is whether the standard error has a
    // READER at all. A console is a reader. A pipe is a reader — something
    // on the other end is collecting it, which is what systemd's journal
    // and a test's pipe are. A daemon the task scheduler started as a GUI
    // application on Windows has NEITHER, and a diagnostic written to a
    // handle that is not there is a diagnostic that is lost.
    #[cfg(windows)]
    if log.is_none() && rgy_engine::console::stderr_has_a_reader() {
        return;
    }
    #[cfg(not(windows))]
    if log.is_none() {
        // Everywhere else the journal reads the diagnostics, and a file
        // would take them from the place the platform's own tools read.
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
        // There is nowhere to write the diagnostics, and saying so on the
        // diagnostics channel would be circular.
        eprintln!(
            "searchd: cannot write the diagnostics to {}: {e}",
            path.display()
        );
    }
}

/// The exit code of a daemon that found another one where it was going to
/// listen.
///
/// Not 2: nothing is wrong with the machine or with the arguments, and a
/// supervisor that restarts on every failure would restart this one for
/// ever. Not 0 either: the daemon is not up, and anything that ran it in
/// order to have a daemon has to be able to tell.
const EXIT_ANOTHER_DAEMON: i32 = 3;

/// How long the question "is anybody there" may take to connect.
///
/// A pipe nobody holds refuses by name at once, so the window is spent
/// only where something holds the name and is slow to take a connection.
const PROBE_WINDOW: Duration = Duration::from_secs(2);

/// The endpoint a daemon answering on it would own this daemon's index, if
/// `listen` names one.
///
/// `listen` is the `--listen` spelling. A pipe and a socket are names two
/// daemons could share. `stdio` is the caller's own streams and names
/// nobody — except for `--index-once`, which writes the file the REGISTERED
/// daemon reads, and so has to ask the registered endpoint.
fn daemon_endpoint(listen: &str, index_once: bool) -> Option<rgy_proto::Endpoint> {
    match listen.split_once(':') {
        Some(("pipe", name)) => Some(rgy_proto::Endpoint::Pipe(name.to_string())),
        Some(("uds", path)) => Some(rgy_proto::Endpoint::Socket(std::path::PathBuf::from(path))),
        _ if index_once && listen == "stdio" => rgy_proto::Endpoint::registered(),
        _ => None,
    }
}

/// Whether something already answers on `endpoint`.
///
/// The question is asked the way any client asks: a connection. A connection
/// that cannot be made says nobody is there. A connection that IS made says
/// the name is taken, whatever answers on the other side and however
/// slowly: two daemons on one name are two indexes behind one door, and a
/// client cannot tell which it walked into. The connection is dropped at
/// once, and the daemon on the other side reads the end of it and moves on.
fn a_daemon_answers(endpoint: &rgy_proto::Endpoint) -> bool {
    let deadline = std::time::Instant::now() + PROBE_WINDOW;
    rgy_proto::Client::connect_within(endpoint, Some(deadline)).is_ok()
}

/// An endpoint the way a person spells it on the command line.
fn spelled(endpoint: &rgy_proto::Endpoint) -> String {
    match endpoint {
        rgy_proto::Endpoint::Pipe(name) => format!("pipe:{name}"),
        rgy_proto::Endpoint::Socket(path) => format!("uds:{}", path.display()),
        rgy_proto::Endpoint::Stdio => "stdio".to_string(),
    }
}

/// Say that the name is taken, and leave.
///
/// One sentence for the two places that find it: the question asked before
/// anything is indexed, and the pipe's first instance — which is the
/// platform's own answer when two daemons start in the same instant and
/// both asked first.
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
    // Before anything allocates: a build of a large index frees ~190 bytes
    // per name of transient buffers, and mimalloc's default 1000 ms purge
    // delay never elapses in a daemon that keeps allocating. Those freed
    // pages would otherwise stay in the process's working set for its whole
    // life. Purge them as they are freed instead.
    purge_on_free();

    // A service's process is the Service Control Manager's. The dispatcher
    // owns this thread from here, and `run` is called on the thread the SCM
    // gives the service. A process the SCM did not start is refused there,
    // on the console of whoever ran it: the log comes after, inside the
    // service.
    let service = std::env::args().skip(1).any(|a| a == "--service");
    #[cfg(windows)]
    if service {
        service::dispatch();
    }
    // On a platform with no SCM to hand the process to, `run` says so.
    #[cfg(not(windows))]
    let _ = service;
    run();
}

/// The arguments after the program's name.
fn arguments() -> Vec<String> {
    std::env::args().skip(1).collect()
}

/// Whether a `--service` invocation's `--listen` value is allowed.
///
/// With no `--listen`, the service defaults to the served account's pipe
/// (`pipe:<account>`), filled in once the account is resolved; an explicit
/// `--listen` must name a pipe and never `stdio` or `uds:`.
#[cfg(windows)]
fn service_listen_ok(explicit: bool, listen: &str) -> bool {
    !explicit || matches!(listen.split_once(':'), Some(("pipe", name)) if !name.is_empty())
}

/// Whether `searchd` was launched interactively with zero arguments (e.g.
/// double-clicked, started via Start/Run, or typed bare in a terminal).
///
/// With no arguments, `searchd` defaults to `--root . --listen stdio`, which
/// silently indexes the inherited directory (often `C:\Windows\System32`) and
/// blocks on stdin without opening any named pipe or socket. Programmatic
/// stdio clients either pass `--root` / `--listen stdio` / `--serve` or pipe
/// stdin, so refusing only the bare interactive case catches human launches
/// without breaking any scripted consumer.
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

/// The daemon: what `main` does once the process is somebody's.
fn run() {
    let args = arguments();
    // A daemon asked to write its words to a file points its standard
    // handles there before the console is asked about anything: the library
    // reads each handle once and keeps it. A service's were pointed already.
    #[cfg(windows)]
    if !service::in_service() {
        service::log_before_anything(&args, false);
        service::detach_for_background(&args);
    }

    // The console decides how the UTF-8 bytes are decoded, so it is put
    // into UTF-8 before anything is printed. The input
    // side too: in stdio mode the requests are typed by a person, and the
    // console encodes the keystrokes with the input code page. A
    // redirected stdout keeps its raw bytes -- a machine consumer wants
    // UTF-8, not a console's idea of it.
    rgy_engine::console::init_with_input();

    // Which view of an adapter-claimed file a search reads. rgy answers to
    // RGY_ADAPTER_VIEW and falls back to rgx's RGX_ADAPTER_VIEW, so a shell
    // configured for rgx is configured for rgy too.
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
        threads,
        tv_dir,
        #[allow(unused_mut)]
        mut listen,
        serve,
        service,
        user,
        log,
    } = merge_options(cli, &cfg);

    // The console is given back first when the daemon is a service, BEFORE
    // deciding whether diagnostics need a file of their own: once a console
    // is given away, standard error points at NUL and has no reader, so
    // diagnostics go to the log file instead of being discarded.
    //
    // The stdio front is the exception: there the standard output IS the
    // protocol, and a console given back would take it with it.
    let console =
        should_give_the_console_away(&listen).then(rgy_engine::console::put_the_console_away);

    // The diagnostics go where a reader can find them, before the daemon
    // says anything: on Windows there is no console to write them to.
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

    // The two flags name a Windows service. On a platform with no
    // Service Control Manager they name nothing, and are refused by name
    // rather than read as something else. `--log` is not one of them: it
    // is obeyed everywhere (see `send_diagnostics_to_a_file`), and a
    // login entry whose manager keeps no journal names the file for it.
    #[cfg(not(windows))]
    if service || user.is_some() {
        rgy_engine::errln!(
            "searchd: --service and --user are the Windows service's flags (exit 2)"
        );
        std::process::exit(2);
    }
    // The first line of a log says where it is: a file found on a disk has
    // to say what wrote it.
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

    // What a console daemon is told by its environment, a service is told
    // by `--user`: the tree, the endpoint, the home the queries are read
    // against, and — for the pipe — who may connect.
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
        // Said once, here; a second call would only hand back what it was given.
        let _ = service::keep_pipe_security(security);
        // The flags win over the account: a service may be pointed at
        // another tree, or put on another name.
        if !_cli_has_root && !cfg_has_root {
            roots = vec![account.profile().to_string_lossy().into_owned()];
        }
        if !_cli_has_listen && !cfg_has_listen {
            listen = format!("pipe:{}", account.pipe());
        }
        home = Some(roots[0].clone());
        // A service has a profile of its own, under the system folder, and
        // an index left there is an index nobody looking for it would find.
        // Its index belongs with its log, unless the one who installed it
        // said otherwise.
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

    // A path that begins with `~` names the home directory. A POSIX shell
    // expands it before the command runs and Windows PowerShell does not,
    // so the tree expands it here: a daemon that held a root of `~` would
    // index a folder that does not exist, and answer about it as if it were
    // a tree.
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

    // The width the scan and the query use. The flag wins; then the
    // environment (`RGY_NUM_THREADS`), which is the project's own setting
    // and says how wide everything is; then each one's own default -- four
    // for the scan (the config's default), and the machine's own core
    // count for the query, which is what the pool it replaced did.
    //
    // The environment is asked once, so the two widths cannot come from
    // two different answers.
    let set = threads.or_else(rgy_par::configured);
    let query_threads = set.unwrap_or_else(rgy_par::workers).max(1);
    let scan_threads = set.unwrap_or(PortableSource::DEFAULT_THREADS).max(1);
    // Pinned here so every parallel path in the daemon agrees on the width.
    rgy_par::set_workers(query_threads);

    // One daemon per name. The question is asked before anything is
    // indexed: a second daemon that rebuilt the index would write the file
    // under the first one's feet, and the pipe is claimed only once the
    // index is ready. Found here, the daemon leaves having touched nothing.
    //
    // The pipe's own first instance is the other half of the rule, and the
    // one that holds when two daemons start in the same instant and both
    // ask first: the platform refuses the second instance by name.
    //
    // `--index-once` asks the same question for its own reason: the daemon
    // that answers owns the index, and the file is not written under it.
    //
    // It also leaves before the listen spec is read for what it names, so
    // a spec nobody knows is refused here instead of leaving the process
    // unexamined.
    //
    // A service asks nothing: the name is its own, and a daemon found on
    // it is ended when the pipe is created.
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

    // The Service Control Manager is told the service runs here, before the
    // first index and not after it: Windows Installer waits thirty seconds
    // for a service to start, and a first index is minutes on a large
    // profile (measured 2026-11-27: 226 s for 24.1 million entries). Every
    // refusal a start has was said above this line, so a start that cannot
    // work still fails inside the installer's wait. The rule and its
    // reason are `service::running`'s.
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
    // `--index-once` is the daemon's startup and not the daemon: the index
    // on disk is current now — the rebuild saved it before this point — and
    // the process leaves, before the feed is armed and before anything
    // listens.
    //
    // A daemon that could not save goes on: it has the index in memory.
    // This one has not, and a timer that ran it would read a success. So
    // the walk that wrote nothing is a failure, said in one sentence.
    if index_once {
        if !startup.saved || extra_ready.iter().any(|(_, r)| !r.saved) {
            rgy_engine::errln!(
                "searchd: --index-once wrote no index — the tree was walked and nothing was saved (exit 2)"
            );
            std::process::exit(2);
        }
        return;
    }
    // The content index lives beside the name index: `<index>.content/`,
    // which is where the CLI looks for it.
    let content_dir = {
        let root_path = std::path::PathBuf::from(&root);
        let base = match index.as_deref() {
            Some(p) => std::path::PathBuf::from(p),
            None => persist::default_index_path(&root_path),
        };
        base.with_extension("content")
    };
    let live = Live::with_root(startup.index, root.as_bytes());
    let mut extra_roots = Vec::with_capacity(extra_ready.len());
    let mut extra_watches = Vec::with_capacity(extra_ready.len());
    for (extra_path, ready) in extra_ready {
        let extra_live = Live::with_root(ready.index, extra_path.as_bytes());
        extra_roots.push(ExtraRoot {
            root: extra_path.into_bytes(),
            live: std::sync::RwLock::new(extra_live),
        });
        extra_watches.push((ready.journal, ready.watermark, ready.relist));
    }
    // The home the queries are read against: the account a service serves,
    // or the environment's.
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

    // Keep the index fresh as the tree changes (the Watch thread); queries
    // keep answering on the last state while an apply is in flight.
    //
    // The feed is armed before the tree is walked again: a change that
    // happens while the walk runs must not be missed by both.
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
    // The feed is armed before the daemon answers: the tree may be walked
    // again (a change that happens while the walk runs must not be missed by
    // both), and the status answer says whether the tree is followed.
    if armed.recv_timeout(FEED_ARM_WAIT).is_err() {
        rgy_engine::errln!(
            "searchd: the live feed is not armed yet: a change may be missed while it opens"
        );
    }
    if startup.relist {
        // The tree is walked again and diffed, so "relisted" means what the
        // protocol says it means. The walk happens before the first answer:
        // a daemon that said "relisted" without having walked would be
        // answering on a snapshot and saying it had not.
        let listed = {
            let live = ctx.live.read().unwrap();
            list_all(&live, root.as_bytes())
        };
        {
            let mut live = ctx.live.write().unwrap();
            apply_all(&mut live, listed);
        }
        rgy_engine::errln!("searchd: the tree was walked again and diffed");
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
            let listed = {
                let live = ctx.extra_roots[idx].live.read().unwrap();
                list_all(&live, &extra_root)
            };
            {
                let mut live = ctx.extra_roots[idx].live.write().unwrap();
                apply_all(&mut live, listed);
            }
        }
    }

    // Give the query cache back while nobody is typing (the trim thread).
    spawn_trim(&ctx);

    // Keep the content index fresh, once something asks for one (the
    // content thread).
    spawn_content(&ctx, content_dir);

    if let Some(rx) = tv_sync_rx {
        spawn_tv_sync(&ctx, rx);
    }

    match listen.split_once(':') {
        None if listen == "stdio" => {
            let stdin = std::io::stdin();
            run_stream(stdin.lock(), rgy_engine::console::stdout(), &ctx, serve);
        }
        Some(("uds", path)) => serve_uds(path, &ctx, serve),
        Some(("pipe", name)) => serve_pipe(name, &ctx, serve),
        _ => usage(2),
    }
}

/// The home the environment names: what a console daemon's queries are
/// read against.
fn environment_home() -> String {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default()
}

/// The root as the disk and the feeds spell it: absolute, symlinks
/// resolved.
///
/// The Windows canonical form carries a `\\?\` prefix. That prefix is not
/// what the user wrote and not what an answer should carry, so it comes off
/// again — except on a UNC path, where it is the only thing that says the
/// path is a UNC path.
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

/// What the startup decided: the index to answer from, how this process
/// caught up with the disk, and where the change feed has to pick up.
struct Ready {
    /// The index to serve.
    index: Index,
    /// How this process caught up.
    catch_up: CatchUp,
    /// Whether the tree has to be walked again before the daemon answers.
    ///
    /// "Relisted" is the protocol's word for a tree that was walked again
    /// and diffed, so a daemon that says it has to have done it. A saved
    /// index is a snapshot: the files created since it was built are not
    /// in it, and the answer would be missing them.
    relist: bool,
    /// The platform's change journal, when there is one.
    journal: Journal,
    /// The change-feed position the index is current as of (0: none).
    ///
    /// On Windows this is the USN journal position the walk started at, and
    /// the position the next start resumes the journal from. It travels with
    /// the index in its header (`event_id`), so it is read back from disk
    /// rather than guessed.
    watermark: u64,
    /// Whether this start wrote the index to disk.
    ///
    /// A daemon that cannot save goes on serving from memory and says so on
    /// stderr; `--index-once` has nothing else to leave behind, and the
    /// timer that runs it has to be told that nothing was written.
    saved: bool,
}

/// The platform's change journal, as the daemon needs it: where it is now,
/// how far back it reaches, and which journal it is.
///
/// Windows has one (the USN journal). The other platforms keep no history
/// to replay, and this says so rather than leaving the caller to guess from
/// a `cfg`: a daemon that cannot resume a journal has to walk the tree, and
/// has to say that out loud.
#[derive(Clone, Copy)]
struct Journal {
    /// The journal's identity (0: no journal). A journal that was deleted
    /// and recreated gets a new identity, and the records of the old one
    /// are not the records of the new one.
    ///
    /// Only the Windows feed reads it — it is what tells a recreated
    /// journal from the one the index was built against — so on the
    /// platforms without a journal the field is carried and never read.
    #[cfg_attr(not(windows), allow(dead_code))]
    id: u64,
    /// The position the journal is at now (0: no journal).
    head: u64,
    /// The oldest position the journal still covers (0: no journal).
    lowest: u64,
    /// Why there is no journal (empty: there is one).
    ///
    /// The note the reader gets has to name the cause. "This platform keeps
    /// no history" and "this process was not allowed to open the volume"
    /// are different facts, and only one of them is the platform's: the old
    /// note said the platform, and on a machine where the journal is there
    /// and the process may not ask for it, that was the platform being
    /// blamed for a permission.
    reason: &'static str,
    /// The win32 error that stopped it (0: nothing failed, or there was no
    /// journal to ask).
    code: u32,
}

impl Journal {
    /// No journal, and the reason why.
    fn none_with(reason: &'static str, code: u32) -> Journal {
        Journal {
            id: 0,
            head: 0,
            lowest: 0,
            reason,
            code,
        }
    }

    /// Does the journal still cover `position`?
    ///
    /// A journal that wrapped (its oldest record moved past the position)
    /// or was recreated (the positions went back to the beginning) cannot:
    /// the history between the position and the oldest record is gone, and
    /// a resume from there would skip it without saying so — the exact
    /// failure this row is about.
    fn covers(&self, position: u64) -> bool {
        self.head != 0 && position >= self.lowest && position <= self.head
    }

    /// What goes with an index this platform cannot bring up to date: a
    /// journal-less platform keeps no history, so the changes made since
    /// the index was built are not in it, and the reader has to be told.
    ///
    /// The note names the cause, because the causes are not the same fact:
    /// a platform that keeps no history cannot be fixed by a different
    /// process, and a volume that would not open can. It also says what the
    /// daemon does about it -- nothing, while it runs -- because a reader
    /// who finds a stale index has to know whether to wait for it.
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
    /// The USN journal of the volume `root` is on, when this process can
    /// read it.
    ///
    /// The handle is opened and closed again here: the feed opens its own
    /// for the daemon's life, and a journal is a property of the volume, not
    /// of the handle.
    ///
    /// Every way this can fail says which way it failed. The volume handle
    /// is opened with GENERIC_READ, and a process without the rights that
    /// needs is refused with ERROR_ACCESS_DENIED -- so a daemon with no
    /// journal said "no change journal on this platform", and on a machine
    /// where the journal is there and the process may not ask for it, that
    /// was the platform being blamed for a permission.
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

/// The win32 error behind a volume failure.
///
/// The variants carry the code and the operation; the note the daemon prints
/// wants the code, because the code is the part a reader can look up and the
/// part that says which of the failures happened.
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

/// How old the index is, in seconds: the header's `synced_at` is the
/// wall-clock second the index was built at.
fn age_of(idx: &Index) -> u64 {
    (now_secs() as u64).saturating_sub(idx.synced_at as u64)
}

/// What the daemon does with a saved index the age policy accepted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Startup {
    /// Reuse it and resume the change journal at the watermark: the changes
    /// that happened while the daemon was off are replayed.
    Replay(u64),
    /// Reuse it. There is no journal to replay the gap from, so the age
    /// policy is the only freshness rule there is — and it accepted this
    /// index.
    Reuse,
    /// Walk the tree again: the gap cannot be replayed, and an index that
    /// is missing the gap would answer wrongly.
    Rebuild,
}

/// The decision the startup makes about a saved index.
///
/// * the index carries no watermark → there is nothing to replay from;
/// * the platform has no journal to ask → the age policy decides, and it
///   already accepted this index;
/// * the journal covers the watermark → resume it there: the changes that
///   happened while the daemon was off are replayed;
/// * the journal does not cover it (it wrapped, or it was recreated) → the
///   gap cannot be replayed, so the tree is walked again.
fn startup_plan(watermark: u64, journal: &Journal) -> Startup {
    if watermark == 0 || journal.head == 0 {
        Startup::Reuse
    } else if journal.covers(watermark) {
        Startup::Replay(watermark)
    } else {
        Startup::Rebuild
    }
}

/// Load a usable index for this root, or walk and build one.
///
/// The startup path is where skipping the walk matters most: the daemon runs
/// exactly once per boot, so a saved index turns a full tree walk into an
/// mmap. A refusal (wrong root, expired, corrupt) always rebuilds and says so
/// rather than starting on a suspect index.
///
/// A saved index that the age policy accepts is reused only when the
/// platform's journal still covers the position it carries: then the feed
/// resumes there and the changes that happened while the daemon was off are
/// replayed. A journal that no longer covers it (it wrapped, or it was
/// recreated) cannot replay the gap, so the tree is walked again — and said
/// to be.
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
        None => persist::default_index_path(&root_path),
    };
    let journal = Journal::open(root.as_bytes());

    if !reindex {
        match persist::load_for(&root_path, &index_path, max_age) {
            Ok(idx) => {
                // The index carries the change-feed position it is current as
                // of, in its header. It is the point the next start resumes
                // the journal from.
                let watermark = idx.event_id;
                match startup_plan(watermark, &journal) {
                    Startup::Replay(at) => {
                        // The journal is resumed at the watermark the index
                        // carries, and the backlog it delivers is applied to
                        // the live overlay. Each record's path is rebuilt
                        // from the MFT, so the folder to re-list is known.
                        // The age limit still applies to a resumed index:
                        // the journal says what changed, but the index is
                        // only as current as the walk that built it.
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
                            // The journal is resumed: the backlog it
                            // delivers is the gap, and nothing has to be
                            // walked.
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
                            // The tree is walked again: the saved index is
                            // a snapshot, and the files created since it
                            // was built are not in it. "Relisted" means the
                            // tree was walked again and diffed, so the walk
                            // has to happen before the daemon answers.
                            relist: true,
                            journal,
                            watermark: 0,
                            saved: false,
                        };
                    }
                    Startup::Rebuild => {
                        // The journal does not reach back to the saved
                        // position: the gap cannot be replayed, so the tree
                        // is walked again.
                        rgy_engine::errln!(
                            "searchd: rebuilding — the change journal no longer covers the saved position ({watermark}); the tree is walked again"
                        );
                    }
                }
            }
            Err(why) => rgy_engine::errln!("searchd: rebuilding — {why}"),
        }
    }

    // The platform walk where one exists,
    // the portable walk where none does or where the native one refuses.
    let source =
        rgy_discovery_dispatch::source_for_with(root.as_bytes().to_vec(), threads, walk_options);
    // Which backend walks the tree: the MFT where the platform has one,
    // the portable walk where it does not or where the native one
    // refuses. The pick is the dispatch crate's whole reason to exist,
    // and a reader that cannot see it cannot tell a fast walk from a
    // slow one.
    rgy_engine::errln!(
        "searchd: walking the tree with the {} backend",
        source.backend_name()
    );
    // The first thing a daemon does is walk a tree it was pointed at, and
    // that is the longest silent stretch in the program. Report it, and let
    // Ctrl-C stop it cleanly instead of killing the daemon mid-build.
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
        // A daemon with no index has nothing to answer with, and a partial
        // one would answer wrongly. Exit rather than start.
        Err(Cancelled) => {
            rgy_engine::errln!("searchd: scan cancelled — no index written, exiting");
            std::process::exit(2);
        }
    };
    // The walk is current as of the position the journal was at when it
    // started: everything after it gets a higher position, and is replayed
    // by the next start. The index carries it, so the next daemon resumes
    // the journal there instead of at its head.
    //
    // The position moves with the walk, not with the daemon's life: a
    // checkpoint that advanced it while the daemon runs would have to save
    // the live state (base plus overlay) as the index, and the daemon saves
    // the base alone. Until it saves the overlay too, the watermark is the
    // position of the walk, and the age limit is what keeps the served index
    // honest.
    let watermark = journal.head;
    // The user's priority rules, beside the index: `<index>.rules`. No file
    // is not an error -- the defaults are the rules. The message the rules
    // file comes back with says what is in use: the defaults when the file
    // could not be read, the parsed rules when a line of it did not parse.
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
            // The blob `build_with_rules` returned is an *anonymous* mmap:
            // every page it touches is charged to this process's private
            // memory for its whole life. Now that the same bytes are on
            // disk, map the file instead. The pages become file-backed, so
            // the OS can evict them under pressure and re-read them on the
            // next touch -- the same index, with no private copy. A machine
            // that cannot map the saved file (a read-only or exotic cache
            // directory) simply keeps the in-memory one.
            if let Some(mapped) = Index::load(&saved.index) {
                // Only take the mapped one when it is the same index: a
                // truncated or foreign file must not replace the blob we
                // just built and validated.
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
    Ready {
        index: idx,
        catch_up: CatchUp::Relisted,
        // The tree was just walked: there is nothing left to walk.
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

fn run_stream(
    mut input: impl BufRead,
    mut out: impl Write,
    ctx: &std::sync::Arc<Ctx>,
    serve: bool,
) {
    if serve {
        serve_stream(input, out, ctx);
        return;
    }
    let mut buf = String::new();
    loop {
        match read_line_capped(&mut input, &mut buf, MAX_REQUEST_LINE_BYTES) {
            Ok(None) | Err(_) => break,
            Ok(Some(false)) => {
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
        // A client that writes a UTF-8 BOM before its first request would
        // lose that request: the BOM is not JSON, so the answer would be
        // "malformed request" and the client's first keystroke would go
        // unanswered.
        let line = buf
            .trim_end_matches(['\r', '\n'])
            .trim_start_matches('\u{feff}');
        if line.trim().is_empty() {
            continue;
        }
        let responses = match Request::from_json(line) {
            None => vec![Answer::Frame(Response::Error {
                message: "malformed request".into(),
            })],
            Some(req) => handle(req, ctx),
        };
        for r in responses {
            let _ = writeln!(out, "{}", r.to_json());
        }
        let _ = out.flush();
    }
}

fn handle(req: Request, ctx: &Ctx) -> Vec<Answer> {
    warm_stop();
    let t0 = Instant::now();
    let mut responses = Vec::new();
    match req {
        Request::Status => {
            // The live index, not the snapshot it was built from: a reader
            // asking how big the index is wants the answer as it stands.
            //
            // The frame is the daemon's own: the protocol's status shape
            // has no room for the feed's state, and a daemon whose feed
            // died answers on a frozen index.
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
                    // The answer says whether it is whole: a list shorter
                    // than the limit is the whole answer, and one that
                    // reached the limit may have been cut short. The rule
                    // is the one every route that answers a name query
                    // follows — the whole tree and the scope, the fresh
                    // search and the session's re-rank.
                    complete: rgy_proto::name_answer_is_complete(count, limit),
                    // The phase the caller asked for. The daemon computes
                    // the same name answer either way; the flag says the
                    // answer is the first of two, so the caller can put
                    // the names on the screen and refine them with the
                    // content pass over these paths. It is NOT the
                    // limit's flag: `complete` says whether this answer
                    // was cut, and this says which phase it is — a whole
                    // name answer can still be a first phase.
                    //
                    // A request from a client that does not know the
                    // field never sets it, and the frame it gets is the
                    // frame it always got, byte for byte.
                    first_phase: phases,
                    // The session the answer belongs to. The client sends
                    // it back with the next question, and the daemon
                    // re-ranks this answer instead of walking the index
                    // again. It is absent when the daemon could not name
                    // one, and an answer with no session on it says the
                    // client has nothing to re-rank.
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
        // The content route has no session: the name session holds the
        // name hits and the content answer is the files on the disk, so
        // there is nothing to re-rank. The request does not carry one, and
        // a request that does is read as the request it was before the
        // field existed.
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
        // The RETRIEVAL is the new stack's question -- "which text says X"
        // -- and this daemon answers the name engine's questions over the
        // name index. So it refuses the request, and says what it
        // answers: a daemon that answered a retrieval from a name index
        // would answer about something else.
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

/// Whether the hit is a folder.
///
/// The index knows and the path does not say: a folder's path is spelled
/// like a file's. The base's kind byte says it for an indexed entry, and
/// the overlay's own entry says it for the entries added since the last
/// compaction.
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

/// Whether the path says it is a folder: it ends in the separator the
/// platform spells a folder with.
///
/// The tree reads a path that way already -- `rgy_launcher`'s `IconKind`
/// takes a trailing separator as a folder.
fn spelled_as_folder(path: &[u8]) -> bool {
    matches!(path.last(), Some(b'/') | Some(b'\\'))
}

/// A content search over a scope: the files a name search already chose.
///
/// This is the second layer of an interface, and **the scope is what makes
/// it affordable**. A content search over the tree reads the tree; a
/// content search over the two hundred files a name search chose reads two
/// hundred files.
///
/// Three ways to answer, and the daemon takes the cheapest one it has:
///
/// 1. **the pack store** (`--tv-dir`): the corpus is packed once and
///    mmap'd, and the scope is applied to its answer — the fastest answer
///    there is, and the scope costs nothing on top of it;
/// 2. **the adapters**: a PDF, a `.docx`, a zip, a mail file — the bytes on
///    disk are not searchable text, and an adapter is what turns them into
///    text. This is the rgx layer, and it is the reason the vendored
///    adapters exist at all;
/// 3. **the files**: the plain path, which is rgx's own regex engine over
///    raw bytes, read by the daemon's read threads.
///
/// The pattern is the query language's: `grep:` is literal and `regex:` is
/// a regex, and a bare word is literal — the same words the rest of rgy
/// answers with, so the second layer speaks the first layer's language.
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
    // The warnings travel with the answer: a query that failed closed is
    // part of what the client has to show.
    let mut out: Vec<Answer> = alts
        .warnings
        .iter()
        .map(|w| Answer::Frame(Response::Warning { message: w.clone() }))
        .collect();
    // The pattern and its mode, from the first alternative that carries
    // one. A bare word is a literal, and `regex:` asks for the engine.
    //
    // A rejected alternative carries no pattern the search may use: the
    // query language refused it -- an unknown `type:` or a `re:` that does
    // not compile -- and the reason was said above, so it matches nothing.
    // The same rule the store route follows, so the same query is answered
    // the same way by every route.
    //
    // And when every alternative was refused, the answer is no files at
    // all: the query failed closed, and a search that ran anyway would be
    // the "searches everything" the refusal exists to prevent.
    let refused_every = !alts.alts.is_empty() && alts.alts.iter().all(|a| a.never);
    if refused_every {
        out.push(Answer::Frame(Response::GrepFiles {
            files: Vec::new(),
            took_us: t0.elapsed().as_micros() as u64,
            // Nothing was read, and nothing was left out: the answer is
            // whole because it is empty.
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

    // The scope, in the bytes the filesystem speaks.
    let scope: Vec<Vec<u8>> = paths.iter().map(|p| p.as_bytes().to_vec()).collect();
    if scope.is_empty() {
        out.push(Answer::Frame(Response::GrepFiles {
            files: Vec::new(),
            took_us: t0.elapsed().as_micros() as u64,
            // Nothing was to be read, and nothing was left out.
            complete: true,
            skipped: 0,
            skips: Vec::new(),
        }));
        out.push(Answer::Frame(Response::Done { count: 0 }));
        return out;
    }

    // 1. The pack store (bypassed for multiline queries, which match across newlines).
    if !effective_ml && ctx.tv_dir.is_some() {
        let case_insensitive = !pattern.chars().any(char::is_uppercase)
            && mode != rgy_name_core::name_query::GrepMode::Symbol;
        return match ctx_grep_tv(ctx, &pattern, mode, case_insensitive) {
            Ok(fs) => {
                // The scope filters the store's answer and the limit cuts
                // what is left — the store searched the corpus whole, the
                // scope says which of those files the caller asked about,
                // and the limit says how many of them the caller gets.
                //
                // The order is the contract: the limit bounds the ANSWER,
                // so it comes after the scope and not before it. A limit
                // that came first would cut the corpus-wide answer, and the
                // scope would then filter what was left — a different
                // answer, and one that is missing the scope's files.
                //
                // The scope is ALSO the same scope in the spelling the
                // filesystem resolves it to. The store indexes its corpus
                // under the canonical root — the root it resolved — and the
                // caller's scope may spell that root the way the caller
                // was given it. On Windows the two spellings are the same
                // file and different bytes: `C:\Users\RUNNER~1\AppData\...`
                // and `C:\Users\runneradmin\AppData\...` are one folder,
                // and a scope that carried the first one matched nothing
                // in a store that holds the second. The bytes are
                // compared the cheap way first, and the resolved spelling
                // is the fallback: the answer is the same file either
                // way, and a scope that names a file that is not there
                // resolves to nothing and falls back to its own bytes.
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
                    // The store searched the corpus whole, and the scope is
                    // what its answer was filtered by: every file in the
                    // scope was read. **That is not what `complete` says.**
                    // The flag is about the limit — the answer may have been
                    // cut short by it — so it is the rule the other routes
                    // follow: an answer with fewer files than the limit is
                    // the whole answer, and one that reached the limit is a
                    // page.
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
            // A pattern the engine refuses is a warning and not the end of
            // the answer: the whole-tree route says it that way, and the
            // manual says the warning is part of the answer, not the end
            // of it. This route used to answer `{"op":"error"}` and
            // nothing else — the one path that stopped instead of
            // answering with nothing and saying why.
            out.push(Answer::Frame(Response::Warning { message: e }));
            out.push(Answer::Frame(Response::GrepFiles {
                files: Vec::new(),
                took_us: t0.elapsed().as_micros() as u64,
                // Nothing was read, and nothing was left out: the answer is
                // whole because it is empty.
                complete: true,
                skipped: 0,
                skips: Vec::new(),
            }));
            out.push(Answer::Frame(Response::Done { count: 0 }));
            return out;
        }
    };

    // 2. The files: the ones the adapters claim are read through them, and
    // the rest are read as the bytes they are.
    //
    // The reader is the registry, and the registry is built ONCE, on the
    // first search that needs it, and kept: it is ten families of adapters,
    // and building it again for every keystroke of the second layer would
    // cost more than the search it serves.
    let res = content::verify_paths_with(&g, &scope, limit, Some(&rgy_adapters::Adapters));
    if let Some(why) = res.error.clone() {
        // A lane panicked: the answer is what the other lanes found, and it
        // says so rather than pretending.
        return vec![Answer::Frame(Response::Error { message: why })];
    }
    // What the search did not read, said on the wire: a truncated search
    // and a complete one are different answers. The files are the ones a
    // budget stopped the search from reaching, and the placeholders it
    // refused to download: the files the limit left behind are not among
    // them, because the limit is the caller's own.
    let scanned_complete = res.complete;
    let (skipped, skips) = unread_files(scope.len(), res.read, scanned_complete, &res.skipped);
    let mut files: Vec<GrepFile> = Vec::new();
    for f in res.files {
        files.push(GrepFile {
            path: platform_path(&f.path),
            lines: f.lines,
        });
    }

    let count = files.len();
    // The answer is whole when the search read everything it was given and
    // the limit did not cut it short -- the same rule the whole-tree grep
    // follows, so the two routes say the same thing about the same answer.
    //
    // A file that was not read is a file the answer does not cover: the
    // search was given it and could not open it, and an answer that says
    // "whole" about a file nobody read is a wrong fact. The count of the
    // files that were not read is on the wire next to the flag, and the
    // flag has to agree with it.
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

/// A path, spelled the way the platform spells it.
///
/// The tree's own form uses `/` everywhere — that is the tree's form, not
/// the platform's — and the name layer's answers are already spelled with
/// the platform's separator. The content layer's answers came out with the
/// tree's form, so one daemon said one file two ways, and a window that
/// shows both layers showed the same file twice.
fn platform_path(path: &[u8]) -> String {
    rgy_engine::console::spell(path).replace('/', std::path::MAIN_SEPARATOR_STR)
}

fn norm_same_path_key(p: &[u8]) -> String {
    let s = rgy_engine::console::spell(p).replace('\\', "/");
    let s = s.trim_start_matches("./").trim_end_matches('/');
    // The case is folded only where the filesystem folds it: two names
    // that differ in case are two files on Linux and macOS, and one file
    // on Windows.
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

/// Resolve a path through the lookup surface.
///
/// The five indexes answer it: the `file_path` and `folder_path` indexes
/// give the path of the entry, and the `folder_backend` index the volume
/// that owns the folder.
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

/// The files the search did not read for a reason of its own, and why.
///
/// The ones a budget stopped it from reaching, and the placeholders it
/// refused to download. The files the limit left behind are not among
/// them: the limit is the caller's, and a search that stopped because it
/// already had enough read what it was asked to read.
///
/// The count is what the protocol has always carried, and it stays: a
/// reader that does not know the reasons keeps working. The reasons are
/// what make the count worth reading — "skipped" alone leaves the user
/// wondering whether the file was empty, locked, or never there.
///
/// The files fall into two kinds, and the kinds are different facts:
///
/// * the files the search named and refused — a cloud placeholder it would
///   have to download — carry their path and their reason;
/// * the files the budget stopped the search from reaching were never
///   named, so they carry the reason and no path: a path made up would be
///   a path the user cannot open.
///
/// The whole-tree route and the scoped route both answer this, and the
/// rule lives here so that the two cannot drift.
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
    // The files the search named, grouped by the reason: a tree with a
    // thousand placeholders is one thing that happened, and a thousand
    // entries would be a thousand lines of wire for one fact.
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

/// Whether the content answer is whole.
///
/// The answer is whole when the limit did not cut it and every candidate
/// was read. A file that was not read is a file the answer does not
/// cover: the search was given it and could not open it, and an answer
/// that says "whole" about a file nobody read is a wrong fact. The count
/// of the files that were not read is on the wire next to the flag, and
/// the flag has to agree with it.
///
/// The rule lives here so that the scoped route and the whole-tree route
/// cannot drift: they answered the same search two different ways when
/// the flag was computed in two places.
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
    let query_wants_ml = alts_parsed.as_ref().is_ok_and(|a| {
        a.alts
            .iter()
            .any(|x| !x.never && (x.multiline || x.dot_all))
    });
    let any_multiline = multiline || dot_all || query_wants_ml;
    // TV pack store answers when the daemon was given one and multiline is not requested:
    // multiline queries fall through to the direct regex engine.
    if !any_multiline && ctx.tv_dir.is_some() {
        let mut out: Vec<Answer> = Vec::new();
        match alts_parsed {
            Ok(alts) => {
                // The warnings travel with the answer, as they do on the
                // route below: a query that failed closed is part of what
                // the client has to show. The store route used to drop
                // them, so the same daemon answered the same query two
                // different ways depending on whether it had a store.
                for w in &alts.warnings {
                    out.push(Answer::Frame(Response::Warning { message: w.clone() }));
                }
                let mut seen_paths = std::collections::HashSet::new();
                for alt in &alts.alts {
                    // A rejected alternative matches nothing, and the
                    // reason was said above: the store is not asked.
                    if alt.never {
                        continue;
                    }
                    // The limit is the limit. The store answers with every
                    // file that matched, and a launcher that draws fifty
                    // thousand rows is a launcher that froze.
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
            // The store searched the corpus whole; the limit is what
            // can cut the answer short.
            complete: rgy_proto::name_answer_is_complete(count, limit),
            skipped: 0,
            // The store read every file it was asked to read: there is
            // nothing it did not read.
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
            // What the search did not read, said on the wire: the facts
            // of every alternative are the facts of the answer.
            let mut complete = true;
            let mut skipped = 0usize;
            // Why the search did not read them, said the same way: the
            // count alone left the user wondering whether the file was
            // empty, locked, or never there.
            let mut skips: Vec<rgy_proto::Skip> = Vec::new();
            // A pattern the engine refuses is said, not dropped. The
            // alternative it belonged to matches nothing, and the answer
            // says so: a query that answered with the other alternatives
            // and said nothing would be a query that quietly searched less
            // than it was asked for.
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
                    for f in r.files {
                        files.push(GrepFile {
                            path: platform_path(&f.path),
                            lines: f.lines,
                        });
                    }
                }
            }
            // The limit is the limit, across the alternatives: the request
            // asked for ten files and ten files is what it gets. The room
            // above keeps the reads inside it; this keeps the index's own
            // matches inside it too.
            files.truncate(limit);
            let count = files.len();
            let took = t0.elapsed().as_micros() as u64;
            // The warning comes before the answer it belongs to, so a reader
            // that reads the frames in order hears the refusal first.
            for w in &refused {
                out.push(Answer::Frame(Response::Warning { message: w.clone() }));
            }
            out.push(Answer::Frame(Response::GrepFiles {
                files,
                took_us: took,
                // The answer is whole when the limit did not cut it and
                // every scan read everything it was given. The same rule
                // the other two routes follow, so the three routes say the
                // same thing about the same answer.
                //
                // A file that was not read is a file the answer does not
                // cover, and the count of them is on the wire next to the
                // flag: the flag says "whole" only when it agrees with it.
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

/// How many files the compatibility front answers with.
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
        // Compat mode always answers content search (rgx is a content
        // grep); the pattern is literal under -F, regex otherwise.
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
                        collected.extend(content::scan_paths(root_bytes, &live_guard, q));
                    }
                    collected
                } else {
                    scope.iter().map(|p| p.as_bytes().to_vec()).collect()
                }
            };
            let res = content::verify(&g, &paths, SERVE_LIMIT);
            if let Some(why) = res.error.clone() {
                // A lane panicked: the answer is what the other lanes found,
                // and it says so rather than pretending.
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

/// rgx argv: pattern is `-e`/`--regexp`'s value or the first positional;
/// `-F`/`--fixed-strings` makes it literal; `-U`/`--multiline` and
/// `--multiline-dotall` enable multiline regex matching; the positionals after
/// the pattern are the **scope** — the files to search, and not the tree.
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

/// A live-change feed, and the name of the platform it comes from.
///
/// The name is for the daemon's own line: a reader who watches the index
/// change wants to know what is watching it, and a silent thread says
/// nothing.
struct Feed {
    name: &'static str,
    watch: Box<dyn rgy_discovery::Watch>,
}

/// The platform live-change feed for the tree at `root`, or `None` where none
/// is available (unsupported OS, or the volume/journal could not be opened).
/// See the note on `Ctx::live` for the Windows chain and its lifetime.
///
/// `watermark` is the change-feed position the index is current as of. On
/// Windows the feed starts there, so the records between it and the
/// journal's head — the changes that happened while the daemon was off — are
/// delivered instead of being missed. It is 0 when the index carries no
/// position, and the feed then starts at the journal's head.
#[cfg(windows)]
fn open_watch(root: &[u8], journal: &Journal, watermark: u64) -> Option<Feed> {
    // The journal first: it has the history, and the changes that happened
    // while the daemon was off are in it.
    if let Some(feed) = usn_watch(root, journal, watermark) {
        return Some(feed);
    }
    // The fallback: the tree's own directory notifications. They have no
    // history -- the gap the journal would have replayed stays a gap -- but
    // they need no privileges, and a volume handle needs the rights an
    // elevated process has. So the daemon follows the tree from the moment
    // it starts, where the journal is out of reach.
    let watch = rgy_discovery_windows::RdcwWatch::new(root).ok()?;
    Some(Feed {
        name: "the tree's directory notifications",
        watch: Box::new(watch),
    })
}

/// The journal's feed, where this process may read the journal.
#[cfg(windows)]
fn usn_watch(root: &[u8], journal: &Journal, watermark: u64) -> Option<Feed> {
    let path = std::str::from_utf8(root).ok()?;
    let vol_root = std::path::Path::new(path).ancestors().last()?.to_str()?;
    // The volume lives for the process; leak it so the UsnWatch owns a
    // 'static borrow and can move into the update thread.
    let volume: &'static rgy_discovery_windows::volume::Volume = Box::leak(Box::new(
        rgy_discovery_windows::volume::Volume::open(vol_root).ok()?,
    ));
    let indexer = rgy_discovery_windows::indexer::Indexer::new(volume);
    let mut watch = rgy_discovery_windows::UsnWatch::new(indexer);
    if watermark != 0 && watermark <= i64::MAX as u64 {
        watch.start_usn = watermark as i64;
        // The journal's identity travels with it: a journal that was deleted
        // and recreated has a new id, and the feed reports that as a rescan
        // instead of reading the new journal as if it were the old one.
        watch.journal_id = journal.id;
    }
    Some(Feed {
        name: "the USN journal",
        watch: Box::new(watch),
    })
}

#[cfg(target_os = "linux")]
fn open_watch(root: &[u8], _journal: &Journal, _watermark: u64) -> Option<Feed> {
    // The root is the bytes the filesystem gave, and the watch takes them
    // the same way: a Unix path is not a UTF-8 string.
    let watch = rgy_discovery_linux::LinuxWatch::new(root).ok()?;
    let name = watch.backend_name();
    Some(Feed {
        name,
        watch: Box::new(watch),
    })
}

/// The macOS feed: FSEvents, pulled.
///
/// FSEvents is a callback feed — the stream pushes batches of events into a
/// channel — and the daemon speaks a pull, so the adapter in
/// `discovery-macos` sits between the two. The adapter owns the stream:
/// dropping the stream stops the feed, and a stopped feed is a daemon that
/// stopped noticing changes.
///
/// The stream is directory-granular (`Event.path` is the folder whose
/// contents changed); the adapter marks the record with the directory bit,
/// and the live overlay re-lists that folder — re-listing its parent would
/// see only the folder's own mtime and miss the edit inside.
#[cfg(target_os = "macos")]
fn open_watch(root: &[u8], _journal: &Journal, watermark: u64) -> Option<Feed> {
    // Start where the index stands, and from now otherwise: an event id of
    // zero asks the framework for the whole history it still keeps, which
    // is a flood of folders to re-list at startup.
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

/// How long FSEvents may wait to coalesce events into one batch.
///
/// The framework calls back once per window, so this is the delay between a
/// change on disk and the daemon seeing it. Half a second is short enough to
/// feel live and long enough that a build touching a thousand files does not
/// wake the daemon a thousand times.
#[cfg(target_os = "macos")]
const FSEVENTS_LATENCY: f64 = 0.5;

/// Every remaining target (FreeBSD and the long tail): no wired feed.
/// kqueue would be per-directory fd registration against a file-granular
/// batch vocabulary — the same granularity gap the macOS note above names —
/// so FreeBSD joins it until the seam grows a directory-level event. The
/// daemon answers on its snapshot rather than failing to start.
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

/// Spawn the trim thread: give the query cache back while nobody is
/// typing.
///
/// The name table a broad query leaves behind is tens of megabytes on a
/// large index, and it is worth keeping only while the user is typing:
/// the next query after a pause reads the index again anyway, and the
/// table is what the pause leaves holding the memory. The daemon has no
/// idle moment of its own -- it blocks on the next request -- so the
/// trim is a thread of its own, ticking.
fn spawn_trim(ctx: &std::sync::Arc<Ctx>) {
    /// How long the cache has to be unused before it is dropped.
    const IDLE: std::time::Duration = std::time::Duration::from_secs(30);
    /// How often the thread looks.
    const TICK: std::time::Duration = std::time::Duration::from_secs(5);

    let ctx = ctx.clone();
    let _ = std::thread::Builder::new()
        .name("searchd-trim".into())
        .spawn(move || {
            loop {
                std::thread::sleep(TICK);
                // A read guard is enough: the trim only touches the cache's
                // own locks, and a query reads the table under them.
                if let Ok(live) = ctx.live.read() {
                    live.names_cache.trim_if_idle(IDLE);
                }
                for extra in &ctx.extra_roots {
                    if let Ok(live) = extra.live.read() {
                        live.names_cache.trim_if_idle(IDLE);
                    }
                }
                // The sessions go with it: a client that reconnects with a
                // new id would otherwise leave a session behind for every
                // connection it ever made.
                ctx.trim_sessions(IDLE);
            }
        });
}

/// Spawn the content thread: keep the content index fresh, so a `grep:`
/// reads less.
///
/// The index is the trigram postings of the tree's files. With it, the
/// grams rule most files out before they are read; without it, the search
/// reads every candidate the name filters name. The daemon is the only
/// process that lives long enough to pay for building it, so it is the one
/// that builds it -- but only once a content search has asked for one: a
/// daemon that is never asked to grep never pays for the index either.
///
/// The build reads the files it indexes, so it goes in batches: a burst
/// that reads the whole disk would make every keystroke of a search running
/// beside it slower.
fn spawn_content(ctx: &std::sync::Arc<Ctx>, dir: std::path::PathBuf) {
    /// How many files a batch indexes.
    const BATCH: usize = 512;
    /// How long the thread waits for a content search to ask for an index.
    const TICK: std::time::Duration = std::time::Duration::from_millis(50);

    let ctx = ctx.clone();
    let _ = std::thread::Builder::new()
        .name("searchd-content".into())
        .spawn(move || {
            // Nothing to build until a content search asks for one.
            while !ctx.wants_content.load(Ordering::Relaxed) {
                std::thread::sleep(TICK);
            }
            // The diff: what should be indexed there, against what is indexed
            // now.
            //
            // It is the expensive half — it walks the whole index, rebuilds
            // every path and sorts them — and the tree does not change twenty
            // times a second. So it runs when the tree moved, and the build
            // works through what it returned instead of asking again after
            // every batch.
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
            // The docs to index, and how far the build got through them.
            // `None` until the first diff: the content index is empty then,
            // and everything in the tree is missing from it.
            let mut todo: Option<content::Docs> = None;
            let mut at = 0usize;
            // The tree as it was when the todo was made.
            let mut seen = ctx.changed.count();
            loop {
                let done = match &todo {
                    None => true,
                    Some(docs) => at >= docs.len(),
                };
                if done {
                    if todo.is_some() {
                        // Nothing left to build: wait for the tree to move.
                        // The watch thread rings the bell when the overlay
                        // moved, and the tree does not move on its own.
                        seen = ctx.changed.wait(seen);
                    }
                    todo = Some(diff());
                    at = 0;
                    continue;
                }
                if ctx.changed.count() != seen {
                    // The tree moved while the batch was being built: the diff
                    // runs again, so the build works on what the tree holds
                    // now.
                    seen = ctx.changed.count();
                    todo = Some(diff());
                    at = 0;
                    continue;
                }
                let Some(docs) = todo.as_ref() else { continue };
                let n = (docs.len() - at).min(BATCH);
                // Each batch is a segment of its own, and the segment's id
                // comes from the index that will hold it.
                let id = {
                    let mut g = ctx.content.lock().unwrap();
                    let c = g.get_or_insert_with(|| content::Content::open(dir.clone()));
                    c.alloc_id()
                };
                // The build reads the files, so it happens with
                // the lock released: a search that runs beside it
                // must not wait for a read of the whole batch.
                if let Some(seg) = content::build_segment(&dir, id, docs, at..at + n) {
                    // The segments pile up: a batch of files is a
                    // segment, and a thousand batches are a
                    // thousand segments to read on every query. The
                    // plan says when enough of them have gathered
                    // to be worth merging into one.
                    let (ids, segs, mid) = {
                        let mut g = ctx.content.lock().unwrap();
                        let Some(c) = g.as_mut() else { continue };
                        c.push(seg);
                        let Some(ids) = c.merge_plan() else { continue };
                        // The segments are cloned (the postings are
                        // a shared mmap) so the merge can run with
                        // the lock released: it reads eight
                        // segments and writes a new one, and a
                        // search running beside it must not wait.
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

/// Whether a batch from the feed is a change the index has to hear about.
///
/// A feed that answers "nothing" is not a change. Applying it would take the
/// live write lock to apply nothing, and ringing the content bell would wake
/// the content thread to diff the whole index against itself: measured on a
/// tree of eight files, a daemon whose feed answered empty batches at once
/// held the watch thread at 99% of one core and the content thread at 25%.
fn batch_is_a_change(events: &[rgy_discovery::UsnRecord]) -> bool {
    !events.is_empty()
}

/// How long the watch loop waits after a feed answered "nothing".
///
/// The feeds that wait for a change never need it: inotify blocks in `poll`,
/// FSEvents blocks on its stream, the directory notifications block in
/// `ReadDirectoryChangesW`. The Windows journal does not wait -- it reads
/// whatever is pending and comes back -- so a loop that asked again at once
/// was a loop with no work in it, measured at 99% of one core on a tree of
/// eight files. Fifty milliseconds is the tick the content thread already
/// uses: short enough that a change still feels live, long enough that asking
/// costs nothing.
const EMPTY_BATCH_WAIT: Duration = Duration::from_millis(50);

/// What the watch loop does with one answer of the feed.
#[derive(Debug, PartialEq, Eq)]
enum Turn {
    /// Nothing happened: the loop waits before it asks again.
    Wait,
    /// A change: the events are applied and the content bell rings.
    Change(Vec<rgy_discovery::UsnRecord>),
    /// The feed lost its history: the tree is listed again.
    Rescan,
    /// The feed died: the reason is said and the loop ends.
    Stopped(String),
}

/// Read one answer of the feed as the turn it is.
fn turn_of(answer: Result<rgy_discovery::ChangeBatch, String>) -> Turn {
    match answer {
        Ok(rgy_discovery::ChangeBatch::Events(events)) if !batch_is_a_change(&events) => Turn::Wait,
        Ok(rgy_discovery::ChangeBatch::Events(events)) => Turn::Change(events),
        Ok(rgy_discovery::ChangeBatch::Rescan) => Turn::Rescan,
        Err(reason) => Turn::Stopped(reason),
    }
}

/// Spawn the live-update thread: apply the platform `Watch`'s change batches
/// to `ctx.live`, taking the write lock *per batch* so queries interleave
/// (holding it across the feed would block them all).
///
/// The feed is opened before the thread starts: the tree is walked again
/// after that, and a change that happens during the walk must not be missed
/// by both. If there is no feed, the thread just stops -- the daemon answers
/// on its snapshot rather than refusing to start.
fn spawn_watch(
    ctx: &std::sync::Arc<Ctx>,
    journal: &Journal,
    watermark: u64,
) -> std::sync::mpsc::Receiver<()> {
    spawn_watch_root(ctx, ctx.root.clone(), None, journal, watermark)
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
            let Some(feed) = open_watch(&root, &journal, watermark) else {
                rgy_engine::errln!(
                    "searchd: no live feed for this tree: the index is a snapshot until the next rebuild"
                );
                let _ = armed.send(());
                return;
            };
            if target.is_none() {
                ctx.feed.store(FEED_LIVE, Ordering::Relaxed);
            }
            rgy_engine::errln!("searchd: following the tree with {}", feed.name);
            let _ = armed.send(());
            let mut watch = feed.watch;
            loop {
                match turn_of(watch.next_batch()) {
                    Turn::Wait => {
                        std::thread::sleep(EMPTY_BATCH_WAIT);
                    }
                    Turn::Change(events) => {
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
                            if let Some(pos) = watch.position() {
                                live.event_id = pos;
                            }
                        }
                        ctx.changed.ring();
                    }
                    Turn::Rescan => {
                        if target.is_none()
                            && let Some(tx) = &ctx.tv_sync_tx
                            && tx.try_send(TvSyncEvent::Rescan).is_err()
                        {
                            ctx.tv_rescan_pending.store(true, Ordering::Release);
                        }
                        let listed = {
                            let live = live_lock.read().unwrap();
                            list_all(&live, &root)
                        };
                        {
                            let mut live = live_lock.write().unwrap();
                            apply_all(&mut live, listed);
                        }
                        if target.is_none() {
                            ctx.set_relisted();
                        }
                        ctx.changed.ring();
                    }
                    Turn::Stopped(e) => {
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

/// The tree, walked again: every folder of the index listed from the disk.
///
/// The listing is the slow half and it only reads, so it runs across the
/// worker pool under a read lock: queries keep answering while the disk is
/// read, and only the diff waits for the write lock.
fn list_all(live: &Live, root: &[u8]) -> Vec<rgy_name_core::live::Fetched> {
    rgy_par::map_owned(folders_of(&live.base, root), |_, f| live.fetch(&f, false))
}

/// The diff: what the listing says, applied to the index.
///
/// The listing is the tree as it is now and the index is the tree as it
/// was; what changed lands in the overlay and the base keeps the shape the
/// search is fast on. A folder the index does not have is found through its
/// parent — the parent's listing names it, and the new folder is added with
/// its subtree — so the walk reaches the whole tree.
fn apply_all(live: &mut Live, listed: Vec<rgy_name_core::live::Fetched>) {
    for f in listed {
        live.apply(f);
    }
}

/// The folders the index holds, as the disk spells them.
///
/// The index holds the tree's paths relative to its root ("/a/b") and the
/// disk spells them from the root down ("<root>/a/b"): one crossing, and the
/// daemon needs it to name the folders it walks.
fn folders_of(base: &Index, root: &[u8]) -> Vec<Vec<u8>> {
    let mut buf = Vec::new();
    let mut out = Vec::with_capacity(base.d);
    for &entry in base.dir_entry() {
        base.path(entry as usize, &mut buf);
        out.push(on_disk(root, &buf));
    }
    out
}

/// The path on the disk of a path of the index.
///
/// The index's paths are relative to its root and the disk's are not, and the
/// separators are the index's (`/`): the disk spells a path with `\` on
/// Windows and this tree speaks `/` everywhere.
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

/// Bind a unix socket and make it the user's alone.
///
/// The mode is set **after** the bind, where the socket exists to be set:
/// a socket another local user can connect to is a daemon that answers
/// somebody else's questions, and the path the caller asked for need not
/// be private — `uds:/tmp/rgy.sock` is in a directory every user can
/// write, and the manual showed exactly that spelling. The cache
/// directory the registered daemon uses is the user's (`~/.cache/rgy`),
/// but a path the caller names is the caller's to choose.
///
/// A mode that could not be set is said out loud and is **not fatal**: the
/// daemon is bound and answering, and a warning is the truth about a
/// socket that is still shared. A daemon that refused to start would be a
/// launcher with no daemon at all, which is worse than a socket the user
/// has to narrow.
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
fn serve_uds(path: &str, ctx: &std::sync::Arc<Ctx>, serve: bool) {
    // The path the caller asked for is not always a path the platform can
    // carry: `sun_path` is 104 bytes on macOS and 108 on Linux, and a
    // deeper cache directory is a daemon that cannot start at all. The
    // rule that shortens it lives in `rgy_proto::endpoint`, because the
    // client shortens the same path the same way — and a daemon that
    // bound one path and a client that looked for another is a client
    // that waits for a socket that is not there.
    let path = match rgy_proto::endpoint::socket_path(std::path::Path::new(path)) {
        Ok(p) => p,
        Err(e) => {
            rgy_engine::errln!("searchd: {e}");
            std::process::exit(2);
        }
    };
    // The socket's directory has to be there before the bind: a bind on a
    // missing directory is a daemon that exits and is restarted for ever.
    // The short path lives in the user's own cache, which the daemon may
    // not have made yet.
    //
    // The two conditions are one: the folder is made when there is one to
    // make, and the failure is the failure of making it. The two
    // clippy versions in this house read the nested form differently --
    // the older one asks for the collapsed one -- and the collapsed one
    // is the one both of them accept.
    if let Some(dir) = path.parent()
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        rgy_engine::errln!("searchd: create {}: {e}", dir.display());
        std::process::exit(2);
    }
    // The socket that is there may be a daemon's. It used to be removed
    // before anything was asked: a second daemon took the name out from
    // under the one that was listening, and every client after that walked
    // into the new one. A socket nobody answers on is a stale one, and only
    // a stale one is removed.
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
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let ctx = ctx.clone();
        let _ = std::thread::spawn(move || {
            // std UnixStream has no into_split (that is tokio's); clone the
            // handle the way serve_pipe does and split the directions.
            let r = match stream.try_clone() {
                Ok(r) => r,
                Err(e) => {
                    rgy_engine::errln!("searchd: accept stream clone: {e}");
                    return;
                }
            };
            run_stream(
                std::io::BufReader::new(r),
                std::io::BufWriter::new(stream),
                &ctx,
                serve,
            );
        });
    }
}

#[cfg(not(unix))]
fn serve_uds(_path: &str, _ctx: &std::sync::Arc<Ctx>, _serve: bool) {
    rgy_engine::errln!("searchd: uds listen is unix-only; use pipe:<name> or stdio");
    std::process::exit(2);
}

#[cfg(windows)]
fn serve_pipe(name: &str, ctx: &std::sync::Arc<Ctx>, serve: bool) {
    // Named pipe server, proto framing.
    //
    // A pool of instances is created up front and each one replenishes itself
    // the moment it takes a client, so there is always a listening slot. The
    // previous shape created the next instance only after `run_stream`
    // returned, which made the daemon answer exactly one client at a time —
    // the bottleneck on Windows, the platform this front exists for.
    //
    // The pool matters for more than throughput: a single acceptor that only
    // creates its replacement after connecting leaves a window where no
    // instance is listening at all, and a client arriving in that window gets
    // ERROR_PIPE_BUSY instead of waiting.
    const ACCEPTORS: usize = 16;
    /// The name is taken: that is what `FILE_FLAG_FIRST_PIPE_INSTANCE`
    /// answers when an instance of the name exists already.
    const ERROR_ACCESS_DENIED: i32 = 5;
    let path = format!(r"\\.\pipe\{name}");
    // The service takes the name. Two daemons leave it to the one that
    // holds it; a service cannot, or it would never start for as long as a
    // sign-in that started a daemon before it lasted. Only a `searchd.exe`
    // is ended: anything else on the name is left, and refused below.
    if service::in_service() {
        service::take_over(&path);
    }
    // The FIRST instance is created here, on the thread that starts the
    // daemon, and it is created first: the flag makes its creation fail
    // when any instance of the name exists already. That is the platform's
    // own answer to "is another daemon listening", and it cannot be raced —
    // where the question asked before the index was opened can: two daemons
    // started in the same instant both hear nothing.
    //
    // The pool used to be created without the flag, and the name was
    // nobody's: a second daemon on the same name put its own sixteen
    // acceptors beside the first one's, a client was answered by whichever
    // it walked into, and two indexes stood behind one door.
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
    // Acceptors are detached and keep themselves alive; the main thread just
    // stays up so the process is not reaped.
    loop {
        std::thread::park();
    }
}

/// Create one instance of the pipe, without waiting for anybody.
///
/// With `first`, the call claims the name for this process: it fails with
/// `ERROR_ACCESS_DENIED` when an instance of the name exists already. The
/// handle is the `File`'s: closing the file closes it, and nothing here
/// closes it twice.
///
/// `security` is the descriptor the instance is created with, or none. None
/// is the platform's default, whose creator is the user who runs the daemon;
/// a service is not the account it serves, and passes the one that account
/// is named in.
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

/// Wait on one instance for a client, and hand the connection to a thread —
/// leaving a fresh acceptor listening as soon as the client lands.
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

/// Create the next instance, wait on it for a client, and hand the
/// connection to a thread — keeping this acceptor slot alive across transient
/// pipe errors so the pool never drains.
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

/// Create one instance that claims nothing, and wait on it for a client:
/// the one-connection server, for every acceptor after the first.
#[cfg(windows)]
fn open_pipe_server(path: &str) -> std::io::Result<std::fs::File> {
    connect_pipe(create_pipe_instance(
        path,
        false,
        service::pipe_attributes(),
    )?)
}

/// Wait on an instance for a client: `ConnectNamedPipe`.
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
    /// The daemon gives its console back, except on the stdio front.
    ///
    /// The stdio front is the exception because there the standard output
    /// IS the protocol: a console given back would take the protocol's
    /// channel with it.
    #[test]
    fn the_console_is_given_back_except_on_the_stdio_front() {
        assert!(crate::should_give_the_console_away("pipe:rgy-searchd"));
        assert!(crate::should_give_the_console_away("uds:/tmp/rgy.sock"));
        assert!(!crate::should_give_the_console_away("stdio"));
    }

    /// The purge-delay knob really is option 15, and setting it to 0 sticks.
    ///
    /// The enum is a numeric position in mimalloc's `mimalloc.h`, not a name
    /// either Rust crate re-exports. A mimalloc upgrade that reorders it would
    /// make `purge_on_free` silently tune the wrong option -- and the daemon
    /// would quietly go back to hoarding its build peak. This reads the value
    /// back through mimalloc itself, so it fails on the upgrade that breaks
    /// it instead of on a user's memory report.
    #[test]
    fn the_purge_delay_option_is_the_one_we_set() {
        // SAFETY: both are plain mimalloc entry points with scalar arguments.
        unsafe {
            // Read the default first. mimalloc v3 defaults purge_delay to
            // 1000 ms and v2 to 10 ms; no other option at this position has
            // either value. A reorder after an upgrade changes this number,
            // and the test fails on that upgrade instead of on a user's
            // memory report.
            let default = mi_option_get(super::MI_OPTION_PURGE_DELAY);
            assert!(
                default == 1000 || default == 10,
                "option 15 is mi_option_purge_delay (default {default})"
            );
            // And the setter works: the daemon calls it before the build.
            mi_option_set(super::MI_OPTION_PURGE_DELAY, 0);
            let got = mi_option_get(super::MI_OPTION_PURGE_DELAY);
            // Leave the process as it was found: other tests share this heap.
            mi_option_set(super::MI_OPTION_PURGE_DELAY, default);
            assert_eq!(got, 0, "the purge delay can be set to immediate");
        }
    }

    /// The socket is the user's alone.
    ///
    /// A socket in a folder another local user can reach is a daemon that
    /// answers somebody else's questions, and the manual's own example,
    /// `uds:/tmp/rgy.sock`, is in exactly such a folder. Measured on the
    /// CachyOS box before the mode was set: `srwxr-xr-x`.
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

    /// A tree in the temporary directory that takes itself away.
    ///
    /// A test that leaves a folder behind is a test that fills the
    /// temporary directory, and that directory is the one place every
    /// test on the machine shares. The tree is removed when it is
    /// dropped, so a test that panics takes its folder with it.
    struct TempTree(std::path::PathBuf);

    impl TempTree {
        /// A tree of its own, named after what it is for.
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
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    use super::*;
    use rgy_discovery::Source;

    /// The JSON escaper this repository uses and the one upstream's rgx
    /// uses must agree on the same input, byte for byte.
    ///
    /// They are two implementations of one rule — RFC 8259 §7 — and this
    /// daemon speaks to both kinds of client: the rgy protocol and the rgx
    /// compatibility front. If they ever disagree, a path or a grep line
    /// would be readable by one reader and not the other. The upstream
    /// escaper is upstream's and is not edited here; this test is what
    /// keeps the two honest.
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

    /// The root is one spelling: absolute, and the one the change feeds
    /// report. A relative root is resolved against the working directory,
    /// and the Windows canonical prefix comes off — it is not what the
    /// user wrote and not what an answer should carry.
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

    /// A journal that reaches back to `lowest` and is at `head`.
    fn journal(id: u64, head: u64, lowest: u64) -> Journal {
        Journal {
            id,
            head,
            lowest,
            reason: "",
            code: 0,
        }
    }

    /// The note a reader gets when the daemon has no journal.
    ///
    /// It has to name the cause: the causes are not the same fact, and a
    /// reader told "no change journal on this platform" on a machine whose
    /// platform has one is left looking in the wrong place.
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

    /// A journal that is there says nothing about a missing one.
    #[test]
    fn a_journal_that_is_there_has_no_note() {
        assert_eq!(journal(7, 1_000, 500).gap_note(), "");
    }

    /// The decision the startup makes about a saved index, as the pure
    /// function it is written as.
    ///
    /// The three answers are the three the daemon can give: resume the
    /// journal at the watermark, reuse the index as it is, or walk the tree
    /// again. The middle one is the case the age policy already decided;
    /// the last one is the case where the gap cannot be replayed and an
    /// index that misses it would answer wrongly.
    #[test]
    fn the_startup_decision_is_the_watermark_and_the_journal() {
        // No watermark: there is nothing to replay from.
        assert_eq!(startup_plan(0, &journal(7, 1_000, 500)), Startup::Reuse);

        // A journal that covers the watermark: resume it there.
        assert_eq!(
            startup_plan(700, &journal(7, 1_000, 500)),
            Startup::Replay(700)
        );

        // A journal that no longer reaches back to it (it wrapped, or it
        // was recreated): the gap cannot be replayed, so the tree is walked
        // again.
        assert_eq!(startup_plan(100, &journal(7, 1_000, 500)), Startup::Rebuild);
        // A watermark ahead of the journal's head is the same case: the
        // journal was recreated and its positions went back to the start.
        assert_eq!(
            startup_plan(5_000, &journal(7, 1_000, 500)),
            Startup::Rebuild
        );

        // No journal at all: the age policy is the only freshness rule
        // there is, and it has already accepted the index.
        assert_eq!(startup_plan(700, &journal(0, 0, 0)), Startup::Reuse);
    }

    /// The journal's window decides whether a watermark can be resumed
    /// from: a position inside the window is covered, one before it is not
    /// (the journal recycled those records), and one after it is not
    /// either (the journal was recreated).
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
        // No journal covers nothing.
        assert!(!journal(0, 0, 0).covers(0));
    }

    /// The status answer is what this process did, not what the platform
    /// could have done: a daemon that walked the tree says "relisted", and
    /// only a daemon that resumed the journal says "replayed".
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

        // A feed that loses its history turns a replay into a relist.
        ctx.set_relisted();
        assert_eq!(ctx.catch_up(), CatchUp::Relisted);
    }

    /// The lookup surface answers a path.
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

        // The file resolves, and it is a file.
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
        // The spelling is the platform's, root and all: the `search`
        // answer is spelled that way, and the resolve answer does not
        // say the same file another way.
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

        // The folder resolves too, and it is a folder.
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

        // A path nobody has is an error, not a wrong answer.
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

    /// A file that appears after the daemon started has to be findable.
    ///
    /// The feed applies it to the live index and the answer names it. The
    /// entry is an overlay entry — it is not in the base index — so the
    /// answer has to come from the overlay's own path: reading it back from
    /// the base would index `parent[u32::MAX]`, out of bounds, and panic.
    ///
    /// This is the whole point of the live feed. A daemon that answers on
    /// its snapshot says "no such file" for a file that exists, which is
    /// the worst thing a search can do.
    #[test]
    fn a_live_change_is_answered_from_the_overlay() {
        let dir = TempTree::new("rgy-searchd-live");
        std::fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        // The index as it was before the file appeared.
        let source = PortableSource::new(root.clone(), 2);
        let mut live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );

        // The file appears, and the feed says the folder whose contents
        // changed (what a directory-granular feed says).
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

    /// A folder that appeared after the snapshot is a folder on the wire.
    ///
    /// The overlay holds the entries the base index does not have, and it
    /// holds their kind: a folder created since the last compaction is an
    /// overlay entry, and its kind says it is a folder. The base's kind
    /// byte cannot say it — the base has no entry for it at all — so the
    /// answer has to come from the overlay's own entry.
    ///
    /// The daemon used to answer every overlay hit as a file, on the
    /// ground that the overlay holds files. It holds folders too, and an
    /// interface that draws a file's icon over a folder shows the user
    /// the wrong picture of the thing they are about to open.
    #[test]
    fn an_overlay_folder_is_a_folder_on_the_wire() {
        let dir = TempTree::new("rgy-searchd-overlay-folder");
        std::fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        // The index as it was before the folder appeared.
        let source = PortableSource::new(root.clone(), 2);
        let mut live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );

        // The folder appears, and the feed says the folder whose contents
        // changed (what a directory-granular feed says).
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

    /// An overlay hit without an entry falls back to the path.
    ///
    /// The overlay's map is consulted by the path the hit carries, and a
    /// hit can name a path the map does not hold: the entry was not there
    /// when the answer was built. Then the path is all that is left, and a
    /// path that ends in the separator is a folder's path.
    ///
    /// The rule is the CLI's, and the two sides of the tree have to agree:
    /// the same hit, the same path, the same answer.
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

    /// A folder is a folder on the wire.
    ///
    /// A folder's path is spelled like a file's, and the icon beside a
    /// result is the icon of the thing: the daemon says which hits are
    /// folders, and it says it from the index's own kind byte — not from
    /// a guess about the spelling.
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

    /// The name answer says whether it is whole, and every route says it
    /// the same way.
    ///
    /// A list of hits looks like the whole answer, and a list that reached
    /// the limit is the same list as one that did not: the answer has to
    /// say which it is, or the reader cannot tell a whole answer from a
    /// page of a longer one.
    ///
    /// The routes are the whole tree, the scope and the session's re-rank,
    /// and they are the same question with different starting points — so
    /// they must not disagree about the same answer.
    #[test]
    fn a_name_answer_says_whether_it_is_whole() {
        let dir = TempTree::new("rgy-searchd-complete");
        // The scope is a folder of the tree, and its name is not a name the
        // working directory has: the scope is a path in the index, and a
        // path that resolved against the working directory would be a
        // different question.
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

        // The answer of a route: how many hits it carried, and whether it
        // said it was whole.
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

        // The routes that answer a name query.
        let scope = "in:rgy-scope hello".to_string();
        let routes: [(&str, &str, Option<u64>); 3] = [
            ("the whole tree", "hello", None),
            ("the scope", scope.as_str(), None),
            ("the session", "hello", Some(7)),
        ];

        for (what, q, session) in routes {
            // Below the limit: the whole answer.
            let (hits, complete) = answer(q, 10, session);
            assert_eq!(hits, 3, "{what} found the three files: {hits}");
            assert!(complete, "{what} says a whole answer is not whole");

            // At the limit: the answer may have been cut short.
            let (hits, complete) = answer(q, 3, session);
            assert_eq!(hits, 3, "{what} found the three files: {hits}");
            assert!(!complete, "{what} says a cut answer is whole");
        }
    }

    /// A name answer says when it is the **first phase** of two.
    ///
    /// The marker is the caller's own request, said back as a fact about
    /// the answer: with `phases` the frame carries it, without it the frame
    /// is the frame every client has read. It is not the limit's flag —
    /// `complete` says whether this answer was cut, and this says which
    /// phase it is, so a whole name answer can still be a first phase.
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

        // The answer of the name route: how many hits, whether it is whole,
        // and whether it says it is a first phase.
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

        // The v1 request — the one a client that does not know the field
        // writes — gets the v1 answer, and the marker is not on it at all.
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

    /// The two phases come in order, and the second refines the first.
    ///
    /// The name answer is the first phase: it is marked, and it carries
    /// every name the query has. The content pass over those paths is the
    /// second: the files that carry the text, which may be fewer than the
    /// names. A client applies the second over the first — the rows may be
    /// replaced, reordered or added to — and the first phase's paths are
    /// what the second was asked about.
    #[test]
    fn the_two_phases_come_in_order_and_the_second_refines_the_first() {
        let dir = TempTree::new("rgy-searchd-two-phases");
        std::fs::create_dir_all(dir.join("rgy-scope")).unwrap();
        // Two files carry the text, and the third is a name the content
        // pass does not keep: the refinement is smaller than the phase it
        // refines, which is one of the ways the second phase is allowed to
        // differ from the first.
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

        // Phase one: the names, asked for in phases.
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

        // Phase two: the content over the paths phase one chose.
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

        // In order: the name answer and its terminator, then the content
        // answer and its terminator. That is what the caller reads, frame
        // by frame.
        let frames: Vec<String> = names
            .iter()
            .chain(refined.iter())
            .map(|r| r.to_json())
            .collect();
        // (The first line may be a warning; the phases are the hits and
        // the files.)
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

        // The refinement is about the paths the phase chose: every file it
        // kept is one of the names, and every one of them carries a line
        // the user can be taken to.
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

    /// The answer names the session it belongs to.
    ///
    /// The session is the incremental-search id: the daemon keeps the answer
    /// under it and the next request that carries the same id is answered
    /// from that answer instead of from the index. A client that cannot
    /// name the session it is in cannot ask for that — so the id is on the
    /// answer, and the daemon names one when the request does not.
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

        // The session the answer was computed for.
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

        // A request that names no session gets one from the daemon: the
        // client has no way to name a session it was never given.
        let first = session_of(None);
        assert!(first.is_some(), "the daemon names the session");
        // And the id it names is its own: the clients' ids are small
        // counters, and the two spaces must not meet.
        assert!(
            first.unwrap() >= Ctx::DAEMON_SESSIONS,
            "the daemon's own ids live above the clients': {first:?}"
        );
        // And under the wire's limit: the protocol carries a number as an
        // `f64`, and an id above `2^53` would reach the client as a
        // different number — the client would then ask for the re-rank of
        // somebody else's session.
        assert!(
            first.unwrap() < Ctx::SESSION_LIMIT,
            "the daemon's own ids live under the wire's limit: {first:?}"
        );
        // A second request that names no session gets a session of its own:
        // two clients that never name a session do not share one.
        let second = session_of(None);
        assert_ne!(first, second, "each answer names its own session");
        // A request that names a session gets that session back: the
        // client's id is the session's id, and the answer says which.
        assert_eq!(session_of(Some(7)), Some(7));
    }

    /// The daemon takes back the session it issued, alternatives or not.
    ///
    /// A query with a `|` is searched on its own: the session holds one
    /// result set, and a query with alternatives is not one query. So the
    /// search returns before the session is looked up — and the id the
    /// daemon issued used to enter the map only there. The daemon put an
    /// id on the wire and then refused it: the client's next keystroke
    /// named an id the daemon said was not its own, and the answer came
    /// back with a different session. The answers were right, so nothing
    /// looked broken; the session was simply never the same one twice.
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

        // The daemon names a session, and the answer carries it.
        let first = session_of(None);
        assert!(first.is_some(), "the daemon names the session");
        // And the next request that names it gets it back: the id the
        // daemon issued is the daemon's own, and it takes back the ones it
        // issued and only those.
        assert_eq!(
            session_of(Some(first.unwrap())),
            Some(first.unwrap()),
            "the daemon takes back the id it issued, alternatives or not"
        );
    }

    /// A query the engine refuses answers nothing, on every route.
    ///
    /// The unknown `type:` fails closed: the engine refuses the whole
    /// alternative and the answer is empty. The session's path knows the
    /// flag too — the refusal is a property of the query, not of one
    /// caller's routing — so the route that named a session answers with
    /// nothing like the route that did not. The session route used to
    /// answer with hits where the route without a session answered with
    /// nothing, and the daemon worked around it by routing around the
    /// session; the workaround is gone and the rule is in the engine.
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

        // The query the engine refuses, and the query it does not: the
        // refused one is the whole difference.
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
        // And the refused one answers nothing on both routes.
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

    /// The daemon takes back the sessions it issued, and only those.
    ///
    /// The ids the daemon hands out live above the top bit, and the ids a
    /// client names are supposed to be small counters. A client that named
    /// one above the line would meet a session the daemon handed to
    /// somebody else, and the two would share a result set — one client's
    /// answer re-ranked against another's.
    ///
    /// The ids are unguessable, so a client that names one of them is
    /// holding it: that is the round trip the protocol promises, and it
    /// is the re-rank that makes the next keystroke cheap. The daemon
    /// takes back the ids it issued and refuses the ones it did not, and
    /// a client that does not hold one is given a fresh session.
    ///
    /// The daemon used to refuse all of them — the ids came out of a
    /// counter then, so a client could name somebody else's — and the
    /// answer it put on the wire was a name it would not take back. The
    /// round trip never happened, and the failure was silent: the same
    /// answers, slower.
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

        // The daemon names one when the client names none.
        let named = session_of(None).expect("the daemon names a session");
        assert!(
            (Ctx::DAEMON_SESSIONS..Ctx::SESSION_LIMIT).contains(&named),
            "the daemon's own id lives in its own space and under the wire's limit: {named}"
        );

        // **The round trip.** The client sends it back and the answer is
        // computed for the same session: that is the re-rank, and it is
        // what the protocol promises.
        assert_eq!(
            session_of(Some(named)),
            Some(named),
            "the daemon takes back the session it issued"
        );

        // And an id the daemon never issued is refused, and a fresh one
        // is named instead: a client that guesses cannot reach somebody
        // else's answer.
        let guessed = named.wrapping_add(1_000_003) % (Ctx::SESSION_LIMIT - Ctx::DAEMON_SESSIONS)
            + Ctx::DAEMON_SESSIONS;
        assert_ne!(
            session_of(Some(guessed)),
            Some(guessed),
            "a client cannot take a session the daemon never issued"
        );

        // The small counters are still the client's to name.
        assert_eq!(session_of(Some(7)), Some(7));

        // And two sessions the daemon named are two different sessions:
        // the ids are not a counter, so one client cannot walk into
        // another's by naming the next number.
        let first = session_of(None).expect("a session");
        let second = session_of(None).expect("a session");
        assert_ne!(first, second, "the daemon's own ids are not a counter");
    }

    /// The reader and the daemon, proven together.
    ///
    /// The bug this pairs with lived in the space BETWEEN the two: the
    /// reader cast the session number to `u64`, and a cast saturates — a
    /// client that sent `-1` was read as the session `0`, which is in the
    /// *client's* space, the space the daemon trusts. The test that paired
    /// with it built its request in Rust, where a negative id is not even
    /// representable, so the reader was not in the path and the bug was
    /// invisible to it.
    ///
    /// So this one goes through the wire: the JSON line is built, the
    /// protocol's own reader parses it, and the request the reader made is
    /// the request the daemon answers. A `-1` on the wire must not reach
    /// the daemon as the session `0`.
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

        // The line a client sends, and the reader that reads it.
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

        // A negative id is not an id: the reader refuses it, and what the
        // daemon is handed is a request that names no session at all.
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

        // And the session a client legitimately holds still survives the
        // wire: the reader does not mangle what it can carry, and the
        // daemon takes the id back.
        let held = on_the_wire("7");
        assert_eq!(held.session(), Some(7), "the session reaches the daemon");
        assert_eq!(
            answered(&held),
            Some(7),
            "the daemon takes back the session the client holds"
        );
    }

    /// A content search answers the same before and after the daemon has
    /// been asked for an index.
    ///
    /// There is no persisted content index: the answer is the name-filtered
    /// candidates confirmed against the bytes on disk, and asking the
    /// daemon to want an index changes what it reads, not what it answers.
    /// This is the property that has to hold, and it is the whole reason a
    /// second index is not worth its sync cost.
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

        // Now the daemon has been asked for an index. `sync` writes
        // nothing: the direct confirmation path is the only answer, and
        // the content thread waits on the tree changing instead of
        // building segments.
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

    /// The rule for the number, in one place.
    ///
    /// A search that stopped because it already had the limit read what
    /// it was asked to read: nothing is missing, and the number is zero.
    /// A budget that ran out is a hole, and the hole is the files the
    /// search never reached.
    #[test]
    fn the_files_the_search_did_not_read_are_the_ones_it_never_reached() {
        // It read everything it was asked to read: the limit stopped it,
        // and the limit is the caller's.
        assert_eq!(unread_files(100, 100, true, &[]).0, 0);
        // The placeholders are files it did not read, whoever stopped it.
        assert_eq!(unread_files(100, 100, true, &placeholders(2)).0, 2);
        // A budget that ran out: the files it never reached are missing.
        assert_eq!(unread_files(100, 40, false, &[]).0, 60);
        assert_eq!(unread_files(100, 40, false, &placeholders(3)).0, 63);
    }

    /// The answer is whole only when every file was read.
    ///
    /// A file that could not be opened was not read, and an answer that
    /// says "whole" about a file nobody read is a wrong fact: the client
    /// reads the flag as "the search read every candidate it was given",
    /// and the count of the files it did not read is on the wire next to
    /// it.
    #[test]
    fn an_answer_that_left_a_file_unread_is_not_whole() {
        // Everything was read: the answer is whole.
        assert!(content_answer_is_complete(3, 10, true, 0));
        // The limit cut it short: a page, not the whole answer.
        assert!(!content_answer_is_complete(10, 10, true, 0));
        // A file that could not be opened was not read.
        assert!(!content_answer_is_complete(3, 10, true, 1));
        // The budget ran out before it reached them all.
        assert!(!content_answer_is_complete(3, 10, false, 0));
    }

    /// The count is not enough: the answer says why.
    ///
    /// A file that was not read because it is a cloud placeholder is a file
    /// the user can ask for, and a file the budget never reached is a file
    /// the user has to ask for again — and a count that does not say which
    /// of the two it was leaves the reader guessing.
    #[test]
    fn the_answer_says_why_the_files_were_not_read() {
        // The placeholders the search named carry their path and their
        // reason.
        let (n, skips) = unread_files(100, 100, true, &placeholders(2));
        assert_eq!(n, 2);
        assert_eq!(skips.len(), 1, "one thing happened: {skips:?}");
        assert_eq!(skips[0].count, 2);
        assert_eq!(
            skips[0].reason, "a cloud placeholder",
            "the reason is the daemon's own: {skips:?}"
        );
        // The path is spelled the way the platform spells it: the answer's
        // own files are spelled that way, and one file spelled two ways is
        // two files to the reader.
        let spelled = platform_path(b"C:/placeholder0.txt");
        assert_eq!(skips[0].path.as_deref(), Some(spelled.as_str()), "the file");

        // The files the budget stopped the search from reaching were never
        // named, so they carry the reason and no path: a path made up would
        // be a path the user cannot open.
        let (n, skips) = unread_files(100, 40, false, &[]);
        assert_eq!(n, 60);
        assert_eq!(skips.len(), 1);
        assert_eq!(skips[0].count, 60);
        assert_eq!(skips[0].path, None, "no file was named");

        // The counts add up to the count: every file the search did not
        // read is in one of the groups.
        let (n, skips) = unread_files(100, 40, false, &placeholders(3));
        assert_eq!(n, 63);
        assert_eq!(
            skips.iter().map(|s| s.count).sum::<usize>(),
            n,
            "the reasons account for every file: {skips:?}"
        );
    }

    /// The placeholders a search refused, for the rule above.
    fn placeholders(n: usize) -> Vec<rgy_name_core::content::Skipped> {
        (0..n)
            .map(|i| rgy_name_core::content::Skipped {
                path: format!("C:/placeholder{i}.txt").into_bytes(),
                reason: "a cloud placeholder",
            })
            .collect()
    }

    /// An answer cut short by the limit names no files.
    ///
    /// The daemon read what it was asked to read and the answer is still
    /// not whole: the limit cut it. The wire's `skipped` says how many
    /// files the search did not read for a reason of its own, and the
    /// limit is not a reason of its own -- so the number is zero, and a
    /// sentence that said "did not read 0 file(s)" would be naming a
    /// number that says nothing and sounds like it does.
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

    /// The pack store's answer is a page when the limit cuts it.
    ///
    /// The store searched the corpus whole and the scope filtered its
    /// answer — every file in the scope was read, and that is true — but
    /// the limit cuts what the caller gets, and the answer has to say so.
    /// The route used to ignore the limit and to claim the answer was
    /// whole: a caller that asked for one file got every file in the scope
    /// and was told it had seen them all.
    #[test]
    fn the_pack_store_answer_is_a_page_when_the_limit_cuts_it() {
        // A tree of three files that all carry the needle.
        let tree = TempTree::new("rgy-searchd-tv-scope");
        let mut scope = Vec::new();
        for name in ["a.txt", "b.txt", "c.txt"] {
            let path = tree.join(name);
            std::fs::write(&path, b"the needle is here\n").unwrap();
            scope.push(path.to_string_lossy().into_owned());
        }
        // And the pack store over it.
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

        // The scope holds three files and the caller asks for one: the
        // answer is a page, and it says so.
        let (files, complete) = answer(1);
        assert_eq!(files, 1, "the limit is the limit");
        assert!(!complete, "an answer cut short is not whole");

        // And the whole scope is whole when the limit is above it: the
        // store read every file in the scope, and the limit left the
        // answer alone.
        let (files, complete) = answer(10);
        assert_eq!(files, 3, "every file in the scope is in the answer");
        assert!(complete, "an answer under the limit is the whole answer");
    }

    /// A pattern the engine refuses is a warning, and the answer goes on.
    ///
    /// The whole-tree route answers a refusal with a warning frame and an
    /// empty answer, and the manual says the warning is part of the answer
    /// and not the end of it. The scoped route used to answer the same
    /// refusal with an `{"op":"error"}` frame and nothing else — the one
    /// path that stopped instead of answering with nothing and saying why.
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

        // The pattern the engine refuses: an unclosed character class.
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

    /// The scope names the file however the path is spelled.
    ///
    /// The store indexes its corpus under the root it resolved, and the
    /// caller spells the scope the way the caller was given it. Two
    /// spellings of one folder — a link, an alias, a short name — are
    /// bytes that differ, and a scope that did not resolve matched
    /// nothing: the answer came back empty, and it said it was whole.
    ///
    /// The Windows runner is where this bites by itself: its temporary
    /// directory is spelled the short way (`C:\Users\RUNNER~1\...`) and the
    /// store holds the long one (`C:\Users\runneradmin\...`), because the
    /// store resolves the root and the caller does not.
    #[test]
    fn the_scope_matches_the_store_however_the_path_is_spelled() {
        // A tree of two files that carry the needle.
        let tree = TempTree::new("rgy-searchd-tv-spelling");
        let mut scope = Vec::new();
        for name in ["a.txt", "b.txt"] {
            let path = tree.join(name);
            std::fs::write(&path, b"the needle is here\n").unwrap();
            scope.push(path.to_string_lossy().into_owned());
        }
        // And the pack store over it.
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

        // The scope as the caller spells it.
        assert_eq!(count(&scope), 2, "the scope names the files it lists");

        // And the same scope through a link to the tree: the same folder,
        // spelled another way. The store holds the tree it resolved, and
        // the scope holds the link.
        #[cfg(unix)]
        {
            let link = tree.with_extension("link");
            let _ = std::fs::remove_dir_all(&link);
            // The tree is handed over as the path it is: the tree borrows
            // a path, and `&TempTree` is not a path the operating system
            // is asked to make a link to.
            std::os::unix::fs::symlink(&*tree, &link).expect("a link to the tree");
            let through = vec![link.join("a.txt").to_string_lossy().into_owned()];
            assert_eq!(
                count(&through),
                1,
                "the scope names the file through the link to it"
            );
        }
    }

    /// An answer that several alternatives filled is not whole.
    ///
    /// The completeness used to be decided by each alternative's own
    /// count: two alternatives that each found fewer files than the limit
    /// could fill the limit between them, and the answer said it was
    /// whole. The limit is the total's fact.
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

        // Three files match the first alternative and one the second: the
        // limit of four is filled by the two of them together.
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

    /// The tree, walked again: a file the index does not have is found.
    ///
    /// A saved index is a snapshot, and "relisted" is the protocol's word for
    /// a tree that was walked again and diffed — so the walk has to reach the
    /// file the snapshot does not have. A daemon that says "relisted"
    /// without having walked answers "no such file" for a file that exists,
    /// which is the worst thing a search can do.
    #[test]
    fn the_relist_finds_a_file_the_index_does_not_have() {
        let dir = TempTree::new("rgy-searchd-relist");
        std::fs::write(dir.join("old.txt"), b"old\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        // The index as it was before the file appeared.
        let source = PortableSource::new(root.clone(), 2);
        let mut live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );

        // The file appears while the daemon is off, and the tree is walked
        // again and diffed.
        std::fs::write(dir.join("new.txt"), b"new\n").unwrap();
        let listed = list_all(&live, &root);
        apply_all(&mut live, listed);

        // The answer names it.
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

    /// The limit is the limit, across the alternatives.
    ///
    /// A query with two alternatives used to answer with two times the limit:
    /// each alternative read its own limit and the answers were
    /// concatenated. The name path merges its alternatives and truncates
    /// (name_query::merge_hits), and the content path has to say the same
    /// thing.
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
        // Two alternatives and a limit of two: two files, not four.
        assert_eq!(
            count("grep:alpha|grep:multi", 2),
            2,
            "the limit is the limit, across the alternatives"
        );
        // Eight files match, and a limit of ten keeps all eight.
        assert_eq!(
            count("grep:alpha|grep:multi", 10),
            8,
            "every match is answered"
        );
    }

    /// A pattern the engine refuses is said, not dropped.
    ///
    /// The whole-tree grep used to skip an alternative whose pattern the
    /// engine would not compile, and answer with the others and no word
    /// about it. A query that searched less than it was asked for, and
    /// said nothing, is a query whose answer cannot be trusted.
    ///
    /// The pattern is a Unicode property: the byte engine has no answer for
    /// one. A lookahead would do as well, but a word with a `?` in it is a
    /// name glob before it is a pattern, so it never reaches this layer.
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

        // The refused alternative alone: the refusal is said, and nothing
        // is claimed to have been found.
        let answers = grep(r"regex:\p{L}+", 10, &ctx);
        let said = warnings(&answers);
        assert_eq!(said.len(), 1, "the refusal is said: {answers:?}");
        assert!(
            said[0].contains("unicode property"),
            "the reason is said: {}",
            said[0]
        );
        assert_eq!(files(&answers), 0, "a refused pattern finds nothing");

        // And beside an alternative that runs: the answer is the one that
        // could be given, and the refusal is still said.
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

    /// Two files that appear after the daemon started both have to be
    /// found.
    ///
    /// The overlay holds the entries the base does not have, and they all
    /// carry the same `Hit::idx` -- the `u32::MAX` sentinel. A merge keyed
    /// on that key keeps one of them and drops the rest, so a query that
    /// matched three files added since the last compaction answered with
    /// one of them, and the daemon said the other two did not exist.
    ///
    /// The test above cannot see this: with one live entry there is
    /// nothing to collapse.
    #[test]
    fn every_live_change_is_answered() {
        let dir = TempTree::new("rgy-searchd-live-many");
        std::fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
        let root = dir.as_os_str().as_encoded_bytes().to_vec();

        // The index as it was before the files appeared.
        let source = PortableSource::new(root.clone(), 2);
        let mut live = Live::with_root(
            Index::build(source.enumerate().expect("the walk"), 0, 1, b"/"),
            &root,
        );

        // Two files appear, and the feed says the folder whose contents
        // changed (what a directory-granular feed says).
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

    /// The first instance claims the name, and it is the platform that
    /// keeps it.
    ///
    /// `FILE_FLAG_FIRST_PIPE_INSTANCE` makes the creation of a second FIRST
    /// instance fail while any instance of the name exists — which is what
    /// two daemons started in the same instant need, because both asked
    /// "is anybody there" first and both heard nothing. An ordinary instance
    /// is not refused: that is the pool, created beside the first.
    #[cfg(windows)]
    #[test]
    fn the_first_instance_claims_the_name_and_the_platform_keeps_it() {
        let path = format!(r"\\.\pipe\rgy-searchd-claim-{}", std::process::id());
        // The name is free: the first instance is made, and making it waits
        // for nobody.
        let first =
            create_pipe_instance(&path, true, std::ptr::null_mut()).expect("the name is free");
        // A second daemon's first instance is refused by name.
        let refused =
            create_pipe_instance(&path, true, std::ptr::null_mut()).expect_err("the name is taken");
        assert_eq!(
            refused.raw_os_error(),
            Some(5),
            "ERROR_ACCESS_DENIED is the platform's word for a name that is taken: {refused}"
        );
        // The pool's own instances are not: they claim nothing.
        let next = create_pipe_instance(&path, false, std::ptr::null_mut())
            .expect("the pool is made beside the first");
        drop(next);
        drop(first);
    }

    /// The exit code of a daemon that found another one is its own: not a
    /// failure a supervisor restarts on, and not a success either.
    #[test]
    fn the_code_of_a_daemon_that_found_another_is_its_own() {
        assert_eq!(EXIT_ANOTHER_DAEMON, 3);
        assert_ne!(EXIT_ANOTHER_DAEMON, 0);
        assert_ne!(EXIT_ANOTHER_DAEMON, 2);
    }

    /// What a daemon asked, and where.
    ///
    /// `--index-once` writes the file the registered daemon reads, so with
    /// no `--listen` it asks the registered endpoint; a daemon that is
    /// going to LISTEN on stdio asks nothing, because stdio is nobody's
    /// name. A pipe or a socket is asked by its own name in both cases.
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
        // And the spelling a person used is the spelling the sentence carries.
        assert_eq!(spelled(&Endpoint::Pipe("rgy-name".into())), "pipe:rgy-name");
        assert_eq!(spelled(&Endpoint::Stdio), "stdio");
    }

    /// `--service --user <account>` without `--listen` defaults to the
    /// account's pipe; an explicit `--listen` must name a pipe.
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

    /// A batch with nothing in it is not a change.
    ///
    /// The feed answers "nothing" for a tree that did not move, and for the
    /// events this daemon does not turn into records (a file written and
    /// closed is watched for and not translated). Applying such a batch
    /// would take the live write lock for nothing and ring the content
    /// bell, and a bell rung for nothing wakes the content thread to diff
    /// the whole index against itself.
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

    /// The loop's turn for every answer a feed can give.
    ///
    /// An empty batch is a wait, and the wait is bounded: the loop sleeps
    /// `EMPTY_BATCH_WAIT` before it asks again, so a feed that answers at
    /// once -- the Windows journal reads whatever is pending and comes
    /// back -- is asked twenty times a second and not two hundred thousand.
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

        // Config provides defaults when CLI omits them.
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

        // Explicit CLI --root and --listen override config.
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
}
