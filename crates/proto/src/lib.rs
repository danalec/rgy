// SPDX-License-Identifier: AGPL-3.0-only

//! `no_std` JSON-lines protocol types shared by `searchd`, stdio, and `searchctl`.
//!
//! One JSON request line in, one response line out over named pipe, UDS, or
//! stdio. Uses a hand-rolled encoder/decoder and float parser ([`num_value`])
//! to avoid external dependencies and `std`.

#![no_std]

extern crate alloc;
/// Link `std` for the client transport and test macros; core protocol stays `no_std`.
#[cfg(any(test, feature = "std"))]
#[macro_use]
extern crate std;

use alloc::borrow::Cow;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;

pub mod endpoint;
pub mod result;

#[cfg(feature = "std")]
pub mod client;

#[cfg(feature = "std")]
pub use client::{Client, DaemonStatus, GrepOutcome, Resolved, SearchOutcome};
#[cfg(feature = "std")]
pub use endpoint::Endpoint;
pub use result::{
    RESULT_SCHEMA, ResultParseError, ResultSetV1, ResultV1, parse_result_set,
    parse_result_set_bytes, parse_result_set_bytes_checked, parse_result_set_checked,
};

/// A request line: an op plus its arguments.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Name search: `{"op":"search","q":…,"limit":…}`.
    /// `session` enables incremental re-ranking; `phases` asks for `first_phase: true` on `hits`.
    Search {
        q: String,
        limit: usize,
        session: Option<u64>,
        /// Ask the daemon to mark `hits` frames with `first_phase: true`.
        phases: bool,
    },
    /// Whole-tree content grep: `{"op":"grep","q":…,"limit":…}`.
    Grep {
        q: String,
        limit: usize,
        multiline: bool,
        dot_all: bool,
    },
    /// Scoped content search: `{"op":"content"|"grep-scoped","q":…,"paths":[…]}`.
    ///
    /// Encoded as `"grep-scoped"` for older daemons that treat `"content"` as whole-tree;
    /// carries no `session` because content reads files directly rather than re-ranking.
    Content {
        q: String,
        paths: Vec<String>,
        limit: usize,
        multiline: bool,
        dot_all: bool,
    },
    /// Retrieval query returning `rgy.result.v1`: `{"op":"retrieve","q":…,"mode":…,"limit":…}`.
    /// `mode` (`lexical`, `semantic`, or `hybrid`) is required and never widened.
    Retrieve {
        q: String,
        mode: String,
        limit: usize,
    },
    /// Path lookup across the daemon's five lookup indexes: `{"op":"resolve","path":…}`.
    Resolve { path: String },
    /// `{"op":"status"}` — index size, event id, uptime.
    Status,
}

/// How the index caught up after restart (reports what actually happened).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatchUp {
    /// Resumed the OS journal (USN / FSEvents) from the saved watermark.
    Replayed,
    /// Re-walked and diffed the tree (no journal or expired watermark).
    Relisted,
}

impl CatchUp {
    /// Wire spelling.
    pub fn as_str(&self) -> &'static str {
        match self {
            CatchUp::Replayed => "replayed",
            CatchUp::Relisted => "relisted",
        }
    }
}

/// Whether the live filesystem feed is still following the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feed {
    Live,
    /// Feed died; the index is a frozen snapshot.
    Gone,
    None,
}

impl Feed {
    /// Wire spelling.
    pub fn as_str(&self) -> &'static str {
        match self {
            Feed::Live => "live",
            Feed::Gone => "gone",
            Feed::None => "none",
        }
    }
}

/// A response line.
#[derive(Debug, Clone, PartialEq)]
pub enum Response {
    /// `{"op":"hits","hits":[…],"took_us":…,"complete":…}` — `complete` (limit cut)
    /// and `first_phase` (names-only phase) are independent; missing fields default to `false`.
    Hits {
        hits: Vec<Hit>,
        took_us: u64,
        /// True when fewer hits than `limit` were produced.
        complete: bool,
        /// True only when the request sent `phases: true` (names-only first phase).
        first_phase: bool,
        /// Incremental-search session id (invalid/negative values decode to `None`).
        session: Option<u64>,
    },
    /// `{"op":"done","count":…}` — stream terminator (`count` is required, `0..=min(usize::MAX, 2^53)`).
    Done { count: usize },
    /// `{"op":"status","docs":…,"event_id":…,"catch_up":…,"tv":…,"feed":…}`.
    /// Additive fields default conservatively (`event_id: 0`, `catch_up: relisted`, `feed: none`, `tv: false`).
    Status {
        /// Live index entry count (required; negative or `> 2^53` rejected).
        docs: usize,
        /// Journal watermark (report-only `f64`, imprecise above `2^53`; negative rejected, missing -> `0`).
        event_id: u64,
        catch_up: CatchUp,
        /// Live feed state (missing -> `Feed::None`).
        feed: Feed,
        /// Whether the daemon has a pack store (`--tv-dir`).
        tv: bool,
        /// Daemon process id (additive).
        pid: Option<u32>,
        /// Daemon uptime in seconds (additive).
        uptime_s: Option<u64>,
    },
    /// `{"op":"grep-files","files":[…],"took_us":…,"complete":…,"skipped":…,"skips":[…]}`.
    /// `skipped` excludes files left behind by `limit`; missing additive fields default conservatively.
    GrepFiles {
        files: Vec<GrepFile>,
        took_us: u64,
        complete: bool,
        /// Unread file count (recomputed as the sum of `skips` when non-empty).
        skipped: usize,
        /// Per-reason skip groups whose counts sum to `skipped`.
        skips: Vec<Skip>,
    },
    /// `{"op":"resolved","path":…,"folder":…,"backend":…}` (`backend` is the `folder_backend` volume id).
    Resolved {
        path: String,
        folder: bool,
        backend: u32,
    },
    /// `{"op":"error","message":…}` — the request failed; the stream lives.
    Error { message: String },
    /// `{"op":"warning","message":…}` — fail-closed query warning (unknown
    /// `type:`, bad `re:`), matching zen-rs's `warning:` lines.
    Warning { message: String },
}

/// One name search hit.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub path: String,
    pub score: i32,
    /// 0-based character offsets matched in the display name (empty when ambiguous).
    pub span: Vec<u32>,
    /// True if the entry is a folder (additive; defaults to `false`).
    pub folder: bool,
    /// Whether the entry is a cloud-backed placeholder or remote cloud mount
    /// (`FLAG_CLOUD`). Additive on the wire: older daemons omit it (`false`).
    pub cloud: bool,
}

impl Hit {
    pub fn new(path: String, score: i32) -> Hit {
        Hit {
            path,
            score,
            span: Vec::new(),
            folder: false,
            cloud: false,
        }
    }

    pub fn with_folder(mut self, folder: bool) -> Hit {
        self.folder = folder;
        self
    }

    pub fn with_cloud(mut self, cloud: bool) -> Hit {
        self.cloud = cloud;
        self
    }
}

/// True when `hits < limit`; shared by daemon and CLI so truncation rules match.
pub fn name_answer_is_complete(hits: usize, limit: usize) -> bool {
    hits < limit
}

/// One file's content matches: path and 1-based `(line_number, text)` pairs.
#[derive(Debug, Clone, PartialEq)]
pub struct GrepFile {
    pub path: String,
    pub lines: Vec<(usize, String)>,
}

/// Grouped reason why files were skipped during a content search.
#[derive(Debug, Clone, PartialEq)]
pub struct Skip {
    pub reason: String,
    pub count: usize,
    /// Example skipped path, if known (absent when the budget stopped early).
    pub path: Option<String>,
}

impl Request {
    /// Hit limit for hit-bearing requests (`0` for `Resolve` and `Status`).
    pub fn limit(&self) -> usize {
        match self {
            Request::Search { limit, .. } | Request::Grep { limit, .. } => *limit,
            Request::Content { limit, .. } => *limit,
            _ => 0,
        }
    }

    /// Incremental-search session id (always `None` for content routes).
    pub fn session(&self) -> Option<u64> {
        match self {
            Request::Search { session, .. } => *session,
            _ => None,
        }
    }

    /// Parse one JSON line. Returns `None` on anything malformed.
    pub fn from_json(line: &str) -> Option<Request> {
        let v = parse_json_ref(line).ok()?;
        let obj = v.as_object()?;
        let op = obj.get("op")?.as_str()?;
        // Floor negative limits at 0 (empty answer with `complete: false`), cap at `MAX_LIMIT`,
        // and reject non-integers instead of truncating.
        let limit = match obj.get("limit").and_then(|l| l.as_num()) {
            Some(n) if n < 0.0 => 0,
            Some(n) if n >= MAX_LIMIT as f64 => MAX_LIMIT,
            Some(n) if !whole_number(n) => return None,
            Some(n) => n as usize,
            None => 50,
        };
        match op {
            "search" => Some(Request::Search {
                q: obj.get("q")?.as_str()?.to_string(),
                limit,
                session: obj
                    .get("session")
                    .and_then(|s| s.as_num())
                    .and_then(session_id),
                // Additive; missing or non-boolean defaults to false (one-phase).
                phases: obj.get("phases").and_then(|p| p.as_bool()).unwrap_or(false),
            }),
            "grep" => {
                let dot_all = obj
                    .get("dot_all")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let multiline = obj
                    .get("multiline")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                    || dot_all;
                Some(Request::Grep {
                    q: obj.get("q")?.as_str()?.to_string(),
                    limit,
                    multiline,
                    dot_all,
                })
            }
            // Accept both spellings; require an explicit string `paths` array (never widen to whole-tree).
            "content" | "grep-scoped" => {
                let mut paths = Vec::new();
                for p in obj.get("paths")?.as_array()? {
                    paths.push(p.as_str()?.to_string());
                }
                let dot_all = obj
                    .get("dot_all")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let multiline = obj
                    .get("multiline")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                    || dot_all;
                Some(Request::Content {
                    q: obj.get("q")?.as_str()?.to_string(),
                    paths,
                    limit,
                    multiline,
                    dot_all,
                })
            }
            "retrieve" => Some(Request::Retrieve {
                q: obj.get("q")?.as_str()?.to_string(),
                // Mode is required; never default to another arm.
                mode: obj.get("mode")?.as_str()?.to_string(),
                limit,
            }),
            "resolve" => Some(Request::Resolve {
                path: obj.get("path")?.as_str()?.to_string(),
            }),
            "status" => Some(Request::Status),
            _ => None,
        }
    }

    pub fn to_json(&self) -> String {
        let mut out = String::new();
        self.to_json_into(&mut out);
        out
    }

    /// Encode this request as a single-line JSON string directly into `out`
    /// without intermediate string or vector allocations.
    pub fn to_json_into(&self, out: &mut String) {
        match self {
            Request::Search {
                q,
                limit,
                session,
                phases,
            } => {
                // Omit absent `session` and `phases=false` to preserve pinned v1 bytes.
                out.reserve(32 + q.len());
                out.push_str(r#"{"op":"search","q":""#);
                push_escaped_json(out, q);
                out.push_str(r#"","limit":"#);
                let _ = write!(out, "{limit}");
                if let Some(s) = session {
                    let _ = write!(out, r#","session":{s}"#);
                }
                if *phases {
                    out.push_str(r#","phases":true"#);
                }
                out.push('}');
            }
            Request::Grep {
                q,
                limit,
                multiline,
                dot_all,
            } => {
                let dot_all = *dot_all;
                let multiline = *multiline || dot_all;
                out.reserve(32 + q.len());
                out.push_str(r#"{"op":"grep","q":""#);
                push_escaped_json(out, q);
                out.push_str(r#"","limit":"#);
                let _ = write!(out, "{limit}");
                if multiline {
                    out.push_str(r#","multiline":true"#);
                }
                if dot_all {
                    out.push_str(r#","dot_all":true"#);
                }
                out.push('}');
            }
            Request::Content {
                q,
                paths,
                limit,
                multiline,
                dot_all,
            } => {
                let extra: usize = paths.iter().map(|p| p.len() + 3).sum();
                out.reserve(64 + q.len() + extra);
                // Emit `"grep-scoped"` for older daemons that treat `"content"` as whole-tree; no session.
                out.push_str(r#"{"op":"grep-scoped","q":""#);
                push_escaped_json(out, q);
                out.push_str(r#"","paths":["#);
                for (i, p) in paths.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push('"');
                    push_escaped_json(out, p);
                    out.push('"');
                }
                out.push_str(r#"],"limit":"#);
                let _ = write!(out, "{limit}");
                let dot_all = *dot_all;
                let multiline = *multiline || dot_all;
                if multiline {
                    out.push_str(r#","multiline":true"#);
                }
                if dot_all {
                    out.push_str(r#","dot_all":true"#);
                }
                out.push('}');
            }
            Request::Retrieve { q, mode, limit } => {
                out.reserve(48 + q.len() + mode.len());
                out.push_str(r#"{"op":"retrieve","q":""#);
                push_escaped_json(out, q);
                out.push_str(r#"","mode":""#);
                push_escaped_json(out, mode);
                out.push_str(r#"","limit":"#);
                let _ = write!(out, "{limit}}}");
            }
            Request::Resolve { path } => {
                out.reserve(24 + path.len());
                out.push_str(r#"{"op":"resolve","path":""#);
                push_escaped_json(out, path);
                out.push_str(r#""}"#);
            }
            Request::Status => out.push_str(r#"{"op":"status"}"#),
        }
    }
}

/// Maximum JSON nesting depth to prevent stack-overflow aborts in the recursive parser.
const MAX_DEPTH: usize = 64;

/// Maximum hits per request (prevents `1e30` -> `usize::MAX` materializing the whole index).
pub const MAX_LIMIT: usize = 100_000;

/// The largest line the client reads (`client.rs` reads until it, then refuses the line),
/// and so the largest line the daemon writes: an answer longer than it is cut to fit
/// (`Response::to_json_within`) rather than sent to be refused.
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Largest integer exact in IEEE-754 `f64` (`2^53`, inclusive).
pub const WIRE_LIMIT: u64 = 1 << 53;

/// True if `n` has no fractional part (avoids `std`-only `f64::fract`; caller checks bounds first).
fn whole_number(n: f64) -> bool {
    (n as u64) as f64 == n
}

/// Validates a whole-number session id in `0..=WIRE_LIMIT` (prevents `-1` saturating to `0`).
pub(crate) fn session_id(n: f64) -> Option<u64> {
    if n >= 0.0 && n <= WIRE_LIMIT as f64 && whole_number(n) {
        Some(n as u64)
    } else {
        None
    }
}

/// Validates a whole-number char offset in `0..=u32::MAX` (one invalid offset drops the whole span).
pub(crate) fn span_offset(n: f64) -> Option<u32> {
    if n >= 0.0 && n <= u32::MAX as f64 && whole_number(n) {
        Some(n as u32)
    } else {
        None
    }
}

/// Validates a whole-number count in `0..=min(usize::MAX, WIRE_LIMIT)`.
pub(crate) fn count_of(n: f64) -> Option<usize> {
    let limit = if (usize::MAX as f64) < (WIRE_LIMIT as f64) {
        usize::MAX as f64
    } else {
        WIRE_LIMIT as f64
    };
    if n >= 0.0 && n <= limit && whole_number(n) {
        Some(n as usize)
    } else {
        None
    }
}

/// Failure kind returned when decoding a response line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineError {
    NotJson,
    /// Valid JSON, but missing/unknown `op` or invalid field.
    NotAnAnswer,
    TooDeep,
}

/// One hit as the wire writes it, without the comma that separates it from the next.
fn push_hit(out: &mut String, h: &Hit) {
    use core::fmt::Write as _;

    out.push_str(r#"{"path":""#);
    push_escaped_json(out, &h.path);
    out.push_str(r#"","score":"#);
    let _ = write!(out, "{}", h.score);
    if !h.span.is_empty() {
        out.push_str(r#","span":["#);
        for (j, c) in h.span.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            let _ = write!(out, "{c}");
        }
        out.push(']');
    }
    if h.folder {
        out.push_str(r#","folder":true"#);
    }
    if h.cloud {
        out.push_str(r#","cloud":true"#);
    }
    out.push('}');
}

/// One content file as the wire writes it, without the separating comma.
fn push_grep_file(out: &mut String, f: &GrepFile) {
    use core::fmt::Write as _;

    out.push_str(r#"{"path":""#);
    push_escaped_json(out, &f.path);
    out.push_str(r#"","lines":["#);
    for (j, (n, t)) in f.lines.iter().enumerate() {
        if j > 0 {
            out.push(',');
        }
        let _ = write!(out, r#"[{n},""#);
        push_escaped_json(out, t);
        out.push_str(r#""]"#);
    }
    out.push_str("]}");
}

/// The tail of a hits line, from the closing bracket of `hits` on.
fn hits_tail(took_us: u64, complete: bool, first_phase: bool, session: Option<u64>) -> String {
    use core::fmt::Write as _;

    let mut out = String::with_capacity(48);
    let _ = write!(out, r#"],"took_us":{took_us},"complete":{complete}"#);
    // Omit `first_phase` when false and `session` when None to preserve v1 bytes.
    if first_phase {
        out.push_str(r#","first_phase":true"#);
    }
    if let Some(s) = session {
        let _ = write!(out, r#","session":{s}"#);
    }
    out.push('}');
    out
}

/// The tail of a content line, from the closing bracket of `files` on.
fn grep_files_tail(took_us: u64, complete: bool, skipped: usize, skips: &[Skip]) -> String {
    use core::fmt::Write as _;

    let mut out = String::with_capacity(64);
    let _ = write!(
        out,
        r#"],"took_us":{took_us},"complete":{complete},"skipped":{skipped},"skips":["#
    );
    for (i, s) in skips.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(r#"{"reason":""#);
        push_escaped_json(&mut out, &s.reason);
        let _ = write!(out, r#"","count":{}"#, s.count);
        if let Some(p) = &s.path {
            out.push_str(r#","path":""#);
            push_escaped_json(&mut out, p);
            out.push('"');
        }
        out.push('}');
    }
    out.push_str("]}");
    out
}

impl Response {
    pub fn to_json(&self) -> String {
        use core::fmt::Write as _;

        match self {
            // One writer for the two answers that can outgrow the line cap: an
            // uncapped call is the line as it always was.
            Response::Hits { .. } | Response::GrepFiles { .. } => self.to_json_within(usize::MAX),
            Response::Done { count } => format!(r#"{{"op":"done","count":{count}}}"#),
            Response::Status {
                docs,
                event_id,
                catch_up,
                tv,
                feed,
                pid,
                uptime_s,
            } => {
                let mut out = String::with_capacity(128);
                let _ = write!(
                    out,
                    r#"{{"op":"status","docs":{docs},"event_id":{event_id},"catch_up":"{}","tv":{tv},"feed":"{}""#,
                    catch_up.as_str(),
                    feed.as_str()
                );
                if let Some(pid) = pid {
                    let _ = write!(out, r#","pid":{pid}"#);
                }
                if let Some(uptime) = uptime_s {
                    let _ = write!(out, r#","uptime_s":{uptime}"#);
                }
                out.push('}');
                out
            }
            Response::Resolved {
                path,
                folder,
                backend,
            } => {
                let mut out = String::with_capacity(48 + path.len());
                out.push_str(r#"{"op":"resolved","path":""#);
                push_escaped_json(&mut out, path);
                let _ = write!(out, r#"","folder":{folder},"backend":{backend}}}"#);
                out
            }
            Response::Error { message } => {
                let mut out = String::with_capacity(28 + message.len());
                out.push_str(r#"{"op":"error","message":""#);
                push_escaped_json(&mut out, message);
                out.push_str(r#""}"#);
                out
            }
            Response::Warning { message } => {
                let mut out = String::with_capacity(30 + message.len());
                out.push_str(r#"{"op":"warning","message":""#);
                push_escaped_json(&mut out, message);
                out.push_str(r#""}"#);
                out
            }
        }
    }

    /// The line as [`Self::to_json`] writes it, and never longer than `cap` bytes.
    ///
    /// `Hits` and `GrepFiles` keep whole items, from the first, while the line
    /// fits; when any were left off the line says `"complete":false`, and
    /// `skipped`/`skips` are kept as they are. Every other variant is written
    /// as [`Self::to_json`] writes it. A cap too small even for the empty
    /// answer still gets that answer, saying `complete: false`: never a broken
    /// line, never a silent lie.
    pub fn to_json_within(&self, cap: usize) -> String {
        match self {
            Response::Hits {
                hits,
                took_us,
                complete,
                first_phase,
                session,
            } => {
                let head = r#"{"op":"hits","hits":["#;
                let mut out = String::with_capacity(head.len() + hits.len().saturating_mul(64));
                out.push_str(head);
                // Each item's end is remembered, so a cut keeps whole items
                // without writing them twice.
                let mut ends = Vec::with_capacity(hits.len());
                for (i, h) in hits.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    push_hit(&mut out, h);
                    ends.push(out.len());
                }
                let own_tail = hits_tail(*took_us, *complete, *first_phase, *session);
                let full = ends.last().copied().unwrap_or(head.len()) + own_tail.len();
                if full <= cap {
                    out.push_str(&own_tail);
                } else {
                    // The line is cut, so it carries `complete:false` — one byte
                    // longer than `true` — and that is the tail measured here.
                    // How many items keep is `kept_within`, the one rule this
                    // and `cut_to_fit` count by.
                    let cut_tail = hits_tail(*took_us, false, *first_phase, *session);
                    let kept = self.kept_within(cap);
                    out.truncate(if kept == 0 {
                        head.len()
                    } else {
                        ends[kept - 1]
                    });
                    out.push_str(&cut_tail);
                }
                out
            }
            Response::GrepFiles {
                files,
                took_us,
                complete,
                skipped,
                skips,
            } => {
                let head = r#"{"op":"grep-files","files":["#;
                let mut out = String::with_capacity(head.len() + files.len().saturating_mul(96));
                out.push_str(head);
                let mut ends = Vec::with_capacity(files.len());
                for (i, f) in files.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    push_grep_file(&mut out, f);
                    ends.push(out.len());
                }
                let own_tail = grep_files_tail(*took_us, *complete, *skipped, skips);
                let full = ends.last().copied().unwrap_or(head.len()) + own_tail.len();
                if full <= cap {
                    out.push_str(&own_tail);
                } else {
                    // Only the files are cut; `skipped` and `skips` stay as they are.
                    let cut_tail = grep_files_tail(*took_us, false, *skipped, skips);
                    let kept = self.kept_within(cap);
                    out.truncate(if kept == 0 {
                        head.len()
                    } else {
                        ends[kept - 1]
                    });
                    out.push_str(&cut_tail);
                }
                out
            }
            // The other answers are written as `to_json` writes them; it sends
            // only the two variants above here, so the two cannot recurse.
            _ => self.to_json(),
        }
    }

    /// Leaves off, from the end, the items that do not fit `cap` bytes as one
    /// line, and says how many were left off.
    ///
    /// `Hits` keeps the longest prefix of hits whose line — the items and the
    /// `complete: false` tail together — fits in `cap`; when any is left off,
    /// `hits` is truncated and `complete` set to `false`. `GrepFiles` does the
    /// same by whole files, `skipped`/`skips` untouched. Every other variant
    /// is left as it is and 0 is returned, and a frame that already fits is
    /// returned untouched and 0.
    ///
    /// How many items keep is `kept_within`, the same rule `to_json_within`
    /// cuts by, so a frame cut here and a line written there agree.
    pub fn cut_to_fit(&mut self, cap: usize) -> usize {
        let kept = self.kept_within(cap);
        match self {
            Response::Hits { hits, complete, .. } => {
                let left_off = hits.len() - kept;
                if left_off > 0 {
                    hits.truncate(kept);
                    *complete = false;
                }
                left_off
            }
            Response::GrepFiles {
                files, complete, ..
            } => {
                let left_off = files.len() - kept;
                if left_off > 0 {
                    files.truncate(kept);
                    *complete = false;
                }
                left_off
            }
            _ => 0,
        }
    }

    /// How many items of this frame keep `cap` bytes as one line, counted
    /// from the first: all of them when the line fits, and otherwise the
    /// longest prefix whose line — the items and the `complete: false` tail
    /// together — fits. The items are written to a measuring string and
    /// their ends remembered, exactly as `to_json_within` writes them, so
    /// the two cannot disagree. Every other variant has no items and
    /// returns 0.
    fn kept_within(&self, cap: usize) -> usize {
        match self {
            Response::Hits {
                hits,
                took_us,
                complete,
                first_phase,
                session,
            } => {
                let head = r#"{"op":"hits","hits":["#;
                let mut measure = String::with_capacity(head.len() + hits.len().saturating_mul(64));
                measure.push_str(head);
                let mut ends = Vec::with_capacity(hits.len());
                for (i, h) in hits.iter().enumerate() {
                    if i > 0 {
                        measure.push(',');
                    }
                    push_hit(&mut measure, h);
                    ends.push(measure.len());
                }
                let own_tail = hits_tail(*took_us, *complete, *first_phase, *session);
                let full = ends.last().copied().unwrap_or(head.len()) + own_tail.len();
                if full <= cap {
                    return hits.len();
                }
                // The line is cut, so it carries `complete:false` — one byte
                // longer than `true` — and that is the tail measured here.
                let cut_tail = hits_tail(*took_us, false, *first_phase, *session);
                let mut kept = 0usize;
                while kept < ends.len() && ends[kept] + cut_tail.len() <= cap {
                    kept += 1;
                }
                kept
            }
            Response::GrepFiles {
                files,
                took_us,
                complete,
                skipped,
                skips,
            } => {
                let head = r#"{"op":"grep-files","files":["#;
                let mut measure =
                    String::with_capacity(head.len() + files.len().saturating_mul(96));
                measure.push_str(head);
                let mut ends = Vec::with_capacity(files.len());
                for (i, f) in files.iter().enumerate() {
                    if i > 0 {
                        measure.push(',');
                    }
                    push_grep_file(&mut measure, f);
                    ends.push(measure.len());
                }
                let own_tail = grep_files_tail(*took_us, *complete, *skipped, skips);
                let full = ends.last().copied().unwrap_or(head.len()) + own_tail.len();
                if full <= cap {
                    return files.len();
                }
                // Only the files are cut; `skipped` and `skips` stay as they are.
                let cut_tail = grep_files_tail(*took_us, false, *skipped, skips);
                let mut kept = 0usize;
                while kept < ends.len() && ends[kept] + cut_tail.len() <= cap {
                    kept += 1;
                }
                kept
            }
            _ => 0,
        }
    }

    /// Decode one JSON response line, returning the specific [`LineError`] on failure.
    pub fn from_json_checked(line: &str) -> Result<Response, LineError> {
        let v = parse_json_ref(line)?;
        let obj = v.as_object().ok_or(LineError::NotAnAnswer)?;
        let op = obj
            .get("op")
            .and_then(|o| o.as_str())
            .ok_or(LineError::NotAnAnswer)?;
        Ok(match op {
            "hits" => {
                let mut hits = Vec::new();
                for it in obj
                    .get("hits")
                    .and_then(|h| h.as_array())
                    .ok_or(LineError::NotAnAnswer)?
                {
                    // Reject malformed hits rather than dropping them and skewing the count.
                    let o = it.as_object().ok_or(LineError::NotAnAnswer)?;
                    let path = o
                        .get("path")
                        .and_then(|p| p.as_str())
                        .ok_or(LineError::NotAnAnswer)?
                        .to_string();
                    let score = o.get("score").and_then(|n| n.as_num()).unwrap_or(0.0) as i32;
                    // Any invalid offset drops the entire span.
                    let span = match o.get("span").and_then(|s| s.as_array()) {
                        Some(items) => items
                            .iter()
                            .map(|n| n.as_num().and_then(span_offset))
                            .collect::<Option<Vec<u32>>>()
                            .unwrap_or_default(),
                        None => Vec::new(),
                    };
                    let folder = o.get("folder").and_then(|f| f.as_bool()).unwrap_or(false);
                    let cloud = o.get("cloud").and_then(|c| c.as_bool()).unwrap_or(false);
                    hits.push(Hit {
                        path,
                        score,
                        span,
                        folder,
                        cloud,
                    });
                }
                let took_us = obj.get("took_us").and_then(|n| n.as_num()).unwrap_or(0.0) as u64;
                let complete = obj
                    .get("complete")
                    .and_then(|b| b.as_bool())
                    .unwrap_or(false);
                let session = obj
                    .get("session")
                    .and_then(|n| n.as_num())
                    .and_then(session_id);
                // Default false so older daemons are treated as one-phase.
                let first_phase = obj
                    .get("first_phase")
                    .and_then(|b| b.as_bool())
                    .unwrap_or(false);
                Response::Hits {
                    hits,
                    took_us,
                    complete,
                    first_phase,
                    session,
                }
            }
            "done" => {
                // `count` is required and validated; missing cannot default to 0.
                let count = match obj.get("count").and_then(|n| n.as_num()) {
                    Some(n) => count_of(n).ok_or(LineError::NotAnAnswer)?,
                    None => return Err(LineError::NotAnAnswer),
                };
                Response::Done { count }
            }
            "status" => {
                // `docs` is required and validated; missing cannot default to 0.
                let docs = match obj.get("docs").and_then(|n| n.as_num()) {
                    Some(n) => count_of(n).ok_or(LineError::NotAnAnswer)?,
                    None => return Err(LineError::NotAnAnswer),
                };
                let event_id = match obj.get("event_id").and_then(|n| n.as_num()) {
                    Some(n) if n < 0.0 => return Err(LineError::NotAnAnswer),
                    // Report-only f64: values above `2^53` are allowed even though imprecise.
                    Some(n) => n as u64,
                    None => 0,
                };
                let catch_up = match obj.get("catch_up").and_then(|s| s.as_str()) {
                    Some("replayed") => CatchUp::Replayed,
                    _ => CatchUp::Relisted,
                };
                let feed = match obj.get("feed").and_then(|s| s.as_str()) {
                    Some("live") => Feed::Live,
                    Some("gone") => Feed::Gone,
                    _ => Feed::None,
                };
                let tv = obj.get("tv").and_then(|v| v.as_bool()).unwrap_or(false);
                let pid = match obj.get("pid").and_then(|n| n.as_num()) {
                    Some(n) if n < 0.0 || n > u32::MAX as f64 || !whole_number(n) => {
                        return Err(LineError::NotAnAnswer);
                    }
                    Some(n) => Some(n as u32),
                    None => None,
                };
                let uptime_s = match obj.get("uptime_s").and_then(|n| n.as_num()) {
                    Some(n) if n < 0.0 => return Err(LineError::NotAnAnswer),
                    Some(n) => Some(n as u64),
                    None => None,
                };
                Response::Status {
                    docs,
                    event_id,
                    catch_up,
                    tv,
                    feed,
                    pid,
                    uptime_s,
                }
            }
            "grep-files" => {
                let mut files = Vec::new();
                for it in obj
                    .get("files")
                    .and_then(|f| f.as_array())
                    .ok_or(LineError::NotAnAnswer)?
                {
                    let o = it.as_object().ok_or(LineError::NotAnAnswer)?;
                    let path = o
                        .get("path")
                        .and_then(|p| p.as_str())
                        .ok_or(LineError::NotAnAnswer)?
                        .to_string();
                    let lines = match o.get("lines").and_then(|l| l.as_array()) {
                        Some(ls) => {
                            let mut lines = Vec::with_capacity(ls.len());
                            for l in ls {
                                let pair = l.as_array().ok_or(LineError::NotAnAnswer)?;
                                // Line numbers are 1-based; reject invalid/incomplete pairs.
                                let n = pair
                                    .first()
                                    .and_then(|n| n.as_num())
                                    .and_then(count_of)
                                    .filter(|line| *line >= 1)
                                    .ok_or(LineError::NotAnAnswer)?;
                                let t = pair
                                    .get(1)
                                    .and_then(|t| t.as_str())
                                    .ok_or(LineError::NotAnAnswer)?
                                    .to_string();
                                lines.push((n, t));
                            }
                            lines
                        }
                        None => Vec::new(),
                    };
                    files.push(GrepFile { path, lines });
                }
                let took_us = obj.get("took_us").and_then(|n| n.as_num()).unwrap_or(0.0) as u64;
                let complete = obj
                    .get("complete")
                    .and_then(|b| b.as_bool())
                    .unwrap_or(false);
                let wire_count = match obj.get("skipped").and_then(|n| n.as_num()) {
                    Some(n) => count_of(n).ok_or(LineError::NotAnAnswer)?,
                    None => 0,
                };
                let mut skips = Vec::new();
                let mut counted = 0usize;
                if let Some(items) = obj.get("skips").and_then(|s| s.as_array()) {
                    for it in items {
                        // Reject malformed skip groups rather than dropping them from the sum.
                        let o = match it.as_object() {
                            Some(o) => o,
                            None => return Err(LineError::NotAnAnswer),
                        };
                        let reason = o
                            .get("reason")
                            .and_then(|r| r.as_str())
                            .ok_or(LineError::NotAnAnswer)?
                            .to_string();
                        let count = o
                            .get("count")
                            .and_then(|n| n.as_num())
                            .and_then(count_of)
                            .ok_or(LineError::NotAnAnswer)?;
                        counted = counted.saturating_add(count);
                        let path = o
                            .get("path")
                            .and_then(|p| p.as_str())
                            .map(|p| p.to_string());
                        skips.push(Skip {
                            reason,
                            count,
                            path,
                        });
                    }
                }
                // Prefer the sum of `skips` over `skipped` so both stay consistent.
                let skipped = if skips.is_empty() {
                    wire_count
                } else {
                    counted
                };
                Response::GrepFiles {
                    files,
                    took_us,
                    complete,
                    skipped,
                    skips,
                }
            }
            "resolved" => {
                let path = obj
                    .get("path")
                    .and_then(|p| p.as_str())
                    .ok_or(LineError::NotAnAnswer)?
                    .to_string();
                let folder = obj.get("folder").and_then(|v| v.as_bool()).unwrap_or(false);
                // Report-only id; negative saturates to 0 (unnamed volume), large values to u32::MAX.
                let backend = obj.get("backend").and_then(|n| n.as_num()).unwrap_or(0.0) as u32;
                Response::Resolved {
                    path,
                    folder,
                    backend,
                }
            }
            "error" => Response::Error {
                message: obj
                    .get("message")
                    .and_then(|m| m.as_str())
                    .ok_or(LineError::NotAnAnswer)?
                    .to_string(),
            },
            "warning" => Response::Warning {
                message: obj
                    .get("message")
                    .and_then(|m| m.as_str())
                    .ok_or(LineError::NotAnAnswer)?
                    .to_string(),
            },
            _ => return Err(LineError::NotAnAnswer),
        })
    }

    /// Parse one JSON line. Returns `None` on anything malformed.
    pub fn from_json(line: &str) -> Option<Response> {
        Self::from_json_checked(line).ok()
    }
}

/// Append the JSON-escaped contents of `s` (without quotes) per RFC 8259 §7; leaves `/` and DEL raw.
pub fn push_escaped_json(out: &mut String, s: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let bytes = s.as_bytes();
    // Byte-indexed: splits occur only at ASCII bytes, preserving multi-byte UTF-8 verbatim.
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b < 0x20 && !matches!(b, 0x08 | 0x0C | b'\n' | b'\r' | b'\t') {
            out.push_str(&s[start..i]);
            out.push_str("\\u00");
            out.push(char::from(HEX[(b >> 4) as usize]));
            out.push(char::from(HEX[(b & 0x0F) as usize]));
            start = i + 1;
            continue;
        }
        let esc: &str = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            0x08 => "\\b",
            0x0C => "\\f",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            _ => continue,
        };
        out.push_str(&s[start..i]);
        out.push_str(esc);
        start = i + 1;
    }
    out.push_str(&s[start..]);
}

/// RFC 8259 §7, down to the uppercase hex digits.
pub fn escape_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_escaped_json(&mut out, s);
    out
}

// --- a deliberately small JSON value reader (objects/strings/numbers) -----

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Str(String),
    Num(f64),
    Bool(bool),
    Null,
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_num(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Vec<(String, Json)>> {
        match self {
            Json::Obj(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// Parse one JSON line into an owned [`Json`] value.
pub fn read_json(line: &str) -> Option<Json> {
    parse_json(line).ok()
}

fn parse_json(s: &str) -> Result<Json, LineError> {
    parse_json_ref(s).map(JsonRef::into_owned)
}

pub(crate) enum JsonRef<'a> {
    Str(Cow<'a, str>),
    Num(f64),
    Bool(bool),
    Null,
    Arr(Vec<JsonRef<'a>>),
    Obj(Vec<(Cow<'a, str>, JsonRef<'a>)>),
}

impl<'a> JsonRef<'a> {
    fn as_str(&self) -> Option<&str> {
        match self {
            JsonRef::Str(s) => Some(s.as_ref()),
            _ => None,
        }
    }

    fn as_num(&self) -> Option<f64> {
        match self {
            JsonRef::Num(n) => Some(*n),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            JsonRef::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&Vec<(Cow<'a, str>, JsonRef<'a>)>> {
        match self {
            JsonRef::Obj(o) => Some(o),
            _ => None,
        }
    }

    pub(crate) fn as_array(&self) -> Option<&Vec<JsonRef<'a>>> {
        match self {
            JsonRef::Arr(a) => Some(a),
            _ => None,
        }
    }
    pub(crate) fn get(&self, k: &str) -> Option<&JsonRef<'a>> {
        self.as_object()?.get(k)
    }

    fn into_owned(self) -> Json {
        match self {
            JsonRef::Str(s) => Json::Str(s.into_owned()),
            JsonRef::Num(n) => Json::Num(n),
            JsonRef::Bool(b) => Json::Bool(b),
            JsonRef::Null => Json::Null,
            JsonRef::Arr(a) => Json::Arr(a.into_iter().map(JsonRef::into_owned).collect()),
            JsonRef::Obj(o) => Json::Obj(
                o.into_iter()
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect(),
            ),
        }
    }
}

pub(crate) trait ObjRefGet<'a> {
    fn get(&self, k: &str) -> Option<&JsonRef<'a>>;
}

impl<'a> ObjRefGet<'a> for Vec<(Cow<'a, str>, JsonRef<'a>)> {
    fn get(&self, k: &str) -> Option<&JsonRef<'a>> {
        self.iter()
            .find(|(key, _)| key.as_ref() == k)
            .map(|(_, v)| v)
    }
}

pub(crate) fn parse_json_ref<'a>(s: &'a str) -> Result<JsonRef<'a>, LineError> {
    let b = s.as_bytes();
    let (v, i) = value_ref(s, b, 0, 0)?;
    // Trailing whitespace only.
    if skip_ws(s, b, i) != b.len() {
        return Err(LineError::NotJson);
    }
    Ok(v)
}

fn value_ref<'a>(
    s: &'a str,
    b: &[u8],
    i: usize,
    depth: usize,
) -> Result<(JsonRef<'a>, usize), LineError> {
    if depth > MAX_DEPTH {
        return Err(LineError::TooDeep);
    }
    let mut i = skip_ws(s, b, i);
    match *b.get(i).ok_or(LineError::NotJson)? {
        b'"' => {
            let (st, j) = string_cow(s, b, i)?;
            Ok((JsonRef::Str(st), j))
        }
        b'{' => {
            i += 1;
            let mut out = Vec::new();
            i = skip_ws(s, b, i);
            if b.get(i) == Some(&b'}') {
                return Ok((JsonRef::Obj(out), i + 1));
            }
            loop {
                i = skip_ws(s, b, i);
                let (k, j) = string_cow(s, b, i)?;
                i = skip_ws(s, b, j);
                if b.get(i) != Some(&b':') {
                    return Err(LineError::NotJson);
                }
                let (v, j) = value_ref(s, b, i + 1, depth + 1)?;
                out.push((k, v));
                i = skip_ws(s, b, j);
                match *b.get(i).ok_or(LineError::NotJson)? {
                    b',' => i += 1,
                    b'}' => return Ok((JsonRef::Obj(out), i + 1)),
                    _ => return Err(LineError::NotJson),
                }
            }
        }
        b'[' => {
            i += 1;
            let mut out = Vec::new();
            i = skip_ws(s, b, i);
            if b.get(i) == Some(&b']') {
                return Ok((JsonRef::Arr(out), i + 1));
            }
            loop {
                let (v, j) = value_ref(s, b, i, depth + 1)?;
                out.push(v);
                i = skip_ws(s, b, j);
                match *b.get(i).ok_or(LineError::NotJson)? {
                    b',' => i += 1,
                    b']' => return Ok((JsonRef::Arr(out), i + 1)),
                    _ => return Err(LineError::NotJson),
                }
            }
        }
        b't' if b[i..].starts_with(b"true") => Ok((JsonRef::Bool(true), i + 4)),
        b'f' if b[i..].starts_with(b"false") => Ok((JsonRef::Bool(false), i + 5)),
        b'n' if b[i..].starts_with(b"null") => Ok((JsonRef::Null, i + 4)),
        _ => num_ref(b, i),
    }
}

fn string_cow<'a>(s: &'a str, b: &[u8], i: usize) -> Result<(Cow<'a, str>, usize), LineError> {
    if b.get(i) != Some(&b'"') {
        return Err(LineError::NotJson);
    }
    let mut i = i + 1;
    let first = i;
    while let Some(&c) = b.get(i) {
        if c == b'"' {
            return Ok((Cow::Borrowed(&s[first..i]), i + 1));
        } else if c == b'\\' {
            break;
        } else if c < 0x20 {
            return Err(LineError::NotJson);
        }
        i += 1;
    }
    let mut out = String::new();
    let mut chunk_start = first;
    while let Some(&c) = b.get(i) {
        if c == b'"' {
            out.push_str(&s[chunk_start..i]);
            return Ok((Cow::Owned(out), i + 1));
        } else if c == b'\\' {
            out.push_str(&s[chunk_start..i]);
            let e = *b.get(i + 1).ok_or(LineError::NotJson)?;
            i += 2;
            match e {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000C}'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' => {
                    let (cp, j) = unicode_escape(b, i).ok_or(LineError::NotJson)?;
                    out.push(char::from_u32(cp).ok_or(LineError::NotJson)?);
                    i = j;
                }
                _ => return Err(LineError::NotJson),
            }
            chunk_start = i;
        } else if c < 0x20 {
            return Err(LineError::NotJson);
        } else {
            i += 1;
        }
    }
    Err(LineError::NotJson)
}

/// One `\uXXXX` escape, and the surrogate pair that may follow it.
///
/// Returns the code point and the index just past the escape.
fn unicode_escape(b: &[u8], i: usize) -> Option<(u32, usize)> {
    let hi = hex4(b, i)?;
    let j = i + 4;
    if (0xD800..=0xDBFF).contains(&hi) {
        // Reject lone surrogates per RFC 8259 §8.2.
        if b.get(j) != Some(&b'\\') || b.get(j + 1) != Some(&b'u') {
            return None;
        }
        let lo = hex4(b, j + 2)?;
        if !(0xDC00..=0xDFFF).contains(&lo) {
            return None;
        }
        let cp = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
        Some((cp, j + 6))
    } else if (0xDC00..=0xDFFF).contains(&hi) {
        None
    } else {
        Some((hi, j))
    }
}

fn hex4(b: &[u8], i: usize) -> Option<u32> {
    let mut v = 0u32;
    for k in 0..4 {
        let d = match *b.get(i + k)? {
            x @ b'0'..=b'9' => u32::from(x - b'0'),
            x @ b'a'..=b'f' => u32::from(x - b'a' + 10),
            x @ b'A'..=b'F' => u32::from(x - b'A' + 10),
            _ => return None,
        };
        v = v * 16 + d;
    }
    Some(v)
}

fn num_ref<'a>(b: &[u8], i: usize) -> Result<(JsonRef<'a>, usize), LineError> {
    let start = i;
    let mut i = i;
    while matches!(b.get(i), Some(&c) if c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.' | b'e' | b'E'))
    {
        i += 1;
    }
    if i == start {
        return Err(LineError::NotJson);
    }
    Ok((
        JsonRef::Num(num_value(&b[start..i]).ok_or(LineError::NotJson)?),
        i,
    ))
}

/// `no_std` RFC 8259 §6 number parser (integers up to `2^53` stay exact; rejects `inf`, `NaN`, leading `+`).
fn num_value(b: &[u8]) -> Option<f64> {
    let mut i = 0usize;
    let neg = match b.first() {
        Some(b'-') => {
            i = 1;
            true
        }
        _ => false,
    };
    let mut mant = 0.0f64;
    let mut digits = false;
    while let Some(&d) = b.get(i) {
        if !d.is_ascii_digit() {
            break;
        }
        mant = mant * 10.0 + f64::from(d - b'0');
        i += 1;
        digits = true;
    }
    let mut exp = 0i32;
    if b.get(i) == Some(&b'.') {
        i += 1;
        while let Some(&d) = b.get(i) {
            if !d.is_ascii_digit() {
                break;
            }
            mant = mant * 10.0 + f64::from(d - b'0');
            exp -= 1;
            i += 1;
            digits = true;
        }
    }
    if !digits {
        return None;
    }
    if matches!(b.get(i), Some(b'e') | Some(b'E')) {
        i += 1;
        let esign: i32 = match b.get(i) {
            Some(b'+') => {
                i += 1;
                1
            }
            Some(b'-') => {
                i += 1;
                -1
            }
            _ => 1,
        };
        let mut e = 0i32;
        let mut edigits = false;
        while let Some(&d) = b.get(i) {
            if !d.is_ascii_digit() {
                break;
            }
            e = e.saturating_mul(10).saturating_add(i32::from(d - b'0'));
            i += 1;
            edigits = true;
        }
        if !edigits {
            return None;
        }
        exp = exp.saturating_add(esign.saturating_mul(e));
    }
    if i != b.len() {
        return None;
    }
    // Bound scaling loop past f64 range.
    let mut v = mant;
    let mut e = exp;
    while e > 0 {
        if e > 400 {
            return Some(if neg {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            });
        }
        v *= 10.0;
        e -= 1;
    }
    while e < 0 {
        if e < -400 {
            return Some(if neg { -0.0 } else { 0.0 });
        }
        v /= 10.0;
        e += 1;
    }
    Some(if neg { -v } else { v })
}

fn skip_ws(s: &str, b: &[u8], mut i: usize) -> usize {
    while let Some(&byte) = b.get(i) {
        if byte < 0x80 {
            if matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
                i += 1;
            } else {
                break;
            }
        } else if let Some(ch) = s[i..].chars().next()
            && ch.is_whitespace()
        {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Golden wire format: the exact bytes each variant emits. If one of these
    /// fails, the on-the-wire JSON changed -- update it deliberately (and any
    /// client), never by regenerating the expectation.
    #[test]
    fn wire_format_is_pinned() {
        assert_eq!(
            Request::Search {
                q: "a".into(),
                limit: 1,
                session: None,
                phases: false,
            }
            .to_json(),
            r#"{"op":"search","q":"a","limit":1}"#
        );
        assert_eq!(
            Request::Search {
                q: "a".into(),
                limit: 1,
                session: Some(7),
                phases: false,
            }
            .to_json(),
            r#"{"op":"search","q":"a","limit":1,"session":7}"#
        );
        assert_eq!(
            Request::Search {
                q: "a".into(),
                limit: 1,
                session: None,
                phases: true,
            }
            .to_json(),
            r#"{"op":"search","q":"a","limit":1,"phases":true}"#
        );
        assert_eq!(
            Request::from_json(r#"{"op":"search","q":"a","limit":1,"phases":true}"#),
            Some(Request::Search {
                q: "a".into(),
                limit: 1,
                session: None,
                phases: true,
            })
        );
        assert_eq!(
            Request::from_json(r#"{"op":"search","q":"a","limit":1}"#),
            Some(Request::Search {
                q: "a".into(),
                limit: 1,
                session: None,
                phases: false,
            }),
            "a v1 request is a request that does not phase"
        );
        assert_eq!(
            Request::Resolve {
                path: "/a/b".into()
            }
            .to_json(),
            r#"{"op":"resolve","path":"/a/b"}"#
        );
        assert_eq!(
            Request::Grep {
                q: "g".into(),
                limit: 2,
                multiline: false,
                dot_all: false,
            }
            .to_json(),
            r#"{"op":"grep","q":"g","limit":2}"#
        );
        assert_eq!(Request::Status.to_json(), r#"{"op":"status"}"#);
        assert_eq!(
            Request::Retrieve {
                q: "flux capacitors".into(),
                mode: "hybrid".into(),
                limit: 10
            }
            .to_json(),
            r#"{"op":"retrieve","q":"flux capacitors","mode":"hybrid","limit":10}"#
        );
    }

    #[test]
    fn the_retrieval_request_is_read_whole() {
        let line = r#"{"op":"retrieve","q":"flux capacitors","mode":"hybrid","limit":10}"#;
        assert_eq!(
            Request::from_json(line),
            Some(Request::Retrieve {
                q: "flux capacitors".into(),
                mode: "hybrid".into(),
                limit: 10
            })
        );
        assert!(
            Request::from_json(r#"{"op":"retrieve","q":"x","limit":1}"#).is_none(),
            "a retrieval without a mode is refused"
        );
        assert!(
            Request::from_json(r#"{"op":"retrieve","mode":"hybrid","limit":1}"#).is_none(),
            "a retrieval without a question is refused"
        );
        assert_eq!(
            Response::Hits {
                hits: vec![Hit {
                    path: "p".into(),
                    score: 5,
                    span: Vec::new(),
                    folder: false,
                    cloud: false,
                }],
                took_us: 6,
                complete: true,
                first_phase: false,
                session: None,
            }
            .to_json(),
            r#"{"op":"hits","hits":[{"path":"p","score":5}],"took_us":6,"complete":true}"#
        );
        assert_eq!(
            Response::Hits {
                hits: vec![Hit::new("p".into(), 5)],
                took_us: 6,
                complete: true,
                first_phase: false,
                session: Some(7),
            }
            .to_json(),
            r#"{"op":"hits","hits":[{"path":"p","score":5}],"took_us":6,"complete":true,"session":7}"#
        );
        assert_eq!(
            Response::Hits {
                hits: vec![Hit::new("p".into(), 5)],
                took_us: 6,
                complete: true,
                first_phase: true,
                session: Some(7),
            }
            .to_json(),
            r#"{"op":"hits","hits":[{"path":"p","score":5}],"took_us":6,"complete":true,"first_phase":true,"session":7}"#
        );
        assert_eq!(
            Response::Done { count: 7 }.to_json(),
            r#"{"op":"done","count":7}"#
        );
        assert_eq!(
            Response::Status {
                docs: 3,
                event_id: 9,
                catch_up: CatchUp::Relisted,
                tv: false,
                feed: Feed::Live,
                pid: None,
                uptime_s: None,
            }
            .to_json(),
            r#"{"op":"status","docs":3,"event_id":9,"catch_up":"relisted","tv":false,"feed":"live"}"#
        );
        assert_eq!(
            Response::Status {
                docs: 3,
                event_id: 9,
                catch_up: CatchUp::Replayed,
                tv: false,
                feed: Feed::None,
                pid: None,
                uptime_s: None,
            }
            .to_json(),
            r#"{"op":"status","docs":3,"event_id":9,"catch_up":"replayed","tv":false,"feed":"none"}"#
        );
        assert_eq!(
            Response::GrepFiles {
                files: vec![GrepFile {
                    path: "f".into(),
                    lines: vec![(1, "t".into())]
                }],
                took_us: 8,
                complete: true,
                skipped: 0,
                skips: Vec::new(),
            }
            .to_json(),
            r#"{"op":"grep-files","files":[{"path":"f","lines":[[1,"t"]]}],"took_us":8,"complete":true,"skipped":0,"skips":[]}"#
        );
        assert_eq!(
            Response::GrepFiles {
                files: Vec::new(),
                took_us: 8,
                complete: false,
                skipped: 3,
                skips: vec![Skip {
                    reason: "a cloud placeholder".into(),
                    count: 2,
                    path: Some("C:/a.txt".into()),
                }],
            }
            .to_json(),
            r#"{"op":"grep-files","files":[],"took_us":8,"complete":false,"skipped":3,"skips":[{"reason":"a cloud placeholder","count":2,"path":"C:/a.txt"}]}"#
        );
        assert_eq!(
            Response::Error {
                message: "e".into()
            }
            .to_json(),
            r#"{"op":"error","message":"e"}"#
        );
        assert_eq!(
            Response::Warning {
                message: "w".into()
            }
            .to_json(),
            r#"{"op":"warning","message":"w"}"#
        );
    }

    #[test]
    fn the_catch_up_spellings_are_the_two_the_design_doc_uses() {
        assert_eq!(CatchUp::Replayed.as_str(), "replayed");
        assert_eq!(CatchUp::Relisted.as_str(), "relisted");
    }

    #[test]
    fn request_round_trips() {
        let r = Request::Search {
            q: "report type:pdf".into(),
            limit: 25,
            session: None,
            phases: false,
        };
        let line = r.to_json();
        assert_eq!(Request::from_json(&line), Some(r));
        assert_eq!(
            Request::from_json(r#"{"op":"status"}"#),
            Some(Request::Status)
        );
        assert!(Request::from_json("{not json").is_none());
        assert!(Request::from_json(r#"{"op":"unknown"}"#).is_none());
    }

    #[test]
    fn response_lines_encode() {
        let r = Response::Hits {
            hits: vec![Hit {
                path: "C:\\a\"b.txt".into(),
                score: 12,
                span: Vec::new(),
                folder: false,
                cloud: false,
            }],
            took_us: 40,
            complete: false,
            first_phase: false,
            session: None,
        };
        let line = r.to_json();
        // C:\a"b.txt → escaped backslash, escaped quote.
        assert!(line.contains("a\\\"b.txt"), "quote escaped: {line}");
        assert!(line.contains("C:\\\\a"), "backslash escaped: {line}");
        assert!(line.starts_with(r#"{"op":"hits""#));
        assert_eq!(
            Response::Error {
                message: "boom".into()
            }
            .to_json(),
            r#"{"op":"error","message":"boom"}"#
        );
    }

    #[test]
    fn nested_arrays_parse() {
        let v = parse_json(r#"{"op":"search","q":"x","limit":5}"#).unwrap();
        assert_eq!(v.get("q").unwrap().as_str(), Some("x"));
    }

    /// RFC 8259 §7: escape `"`, `\`, and C0 controls (U+0000..=U+001F); leave `/` and DEL raw.
    #[test]
    fn every_character_that_must_be_escaped_is() {
        assert_eq!(escape_json_string("a\"b"), r#"a\"b"#);
        assert_eq!(escape_json_string("a\\b"), r#"a\\b"#);
        assert_eq!(escape_json_string("a\nb"), r#"a\nb"#);
        assert_eq!(escape_json_string("a\rb"), r#"a\rb"#);
        assert_eq!(escape_json_string("a\tb"), r#"a\tb"#);
        assert_eq!(escape_json_string("a\u{0008}b"), r#"a\bb"#);
        assert_eq!(escape_json_string("a\u{000C}b"), r#"a\fb"#);
        assert_eq!(escape_json_string("a\u{0000}b"), r#"a\u0000b"#);
        assert_eq!(escape_json_string("a\u{001F}b"), r#"a\u001Fb"#);
        // Legal raw, and left raw: the solidus, DEL, and non-ASCII.
        assert_eq!(escape_json_string("a/b"), "a/b");
        assert_eq!(escape_json_string("a\u{007F}b"), "a\u{007F}b");
        assert_eq!(escape_json_string("a\u{00e9}b"), "a\u{00e9}b");
    }

    #[test]
    fn a_response_with_awkward_text_stays_one_line() {
        let line = Response::GrepFiles {
            files: vec![GrepFile {
                path: "C:\\dir\there".into(),
                lines: vec![(1, "a\tb\nc\u{0001}d".into())],
            }],
            took_us: 3,
            complete: true,
            skipped: 0,
            skips: Vec::new(),
        }
        .to_json();
        assert!(!line.contains('\n'), "the line carries a newline: {line:?}");
        assert!(!line.contains('\t'), "the line carries a tab: {line:?}");
        assert_eq!(
            line,
            r#"{"op":"grep-files","files":[{"path":"C:\\dir\there","lines":[[1,"a\tb\nc\u0001d"]]}],"took_us":3,"complete":true,"skipped":0,"skips":[]}"#
        );
    }

    /// The frames of `a_line_that_fits_is_what_to_json_wrote`, shared with
    /// `a_frame_that_fits_is_left_alone`: each one fits its own line.
    fn frames_that_fit() -> Vec<Response> {
        vec![
            Response::Hits {
                hits: vec![
                    Hit {
                        path: "p".into(),
                        score: 5,
                        span: vec![1, 2],
                        folder: false,
                        cloud: false,
                    },
                    Hit::new("d".into(), 3).with_folder(true),
                    Hit::new("c".into(), 2).with_cloud(true),
                ],
                took_us: 6,
                complete: true,
                first_phase: true,
                session: Some(7),
            },
            Response::Hits {
                hits: vec![Hit::new("p".into(), 5)],
                took_us: 6,
                complete: false,
                first_phase: false,
                session: None,
            },
            Response::GrepFiles {
                files: vec![
                    GrepFile {
                        path: "f".into(),
                        lines: vec![(1, "t".into())],
                    },
                    GrepFile {
                        path: "g".into(),
                        lines: vec![(2, "u".into())],
                    },
                ],
                took_us: 8,
                complete: true,
                skipped: 3,
                skips: vec![Skip {
                    reason: "a cloud placeholder".into(),
                    count: 3,
                    path: None,
                }],
            },
        ]
    }

    #[test]
    fn a_line_that_fits_is_what_to_json_wrote() {
        for r in frames_that_fit() {
            let line = r.to_json();
            assert_eq!(
                r.to_json_within(line.len()),
                line,
                "a cap of the line's own length changes nothing"
            );
            assert_eq!(r.to_json_within(usize::MAX), line, "an uncapped call");
        }
    }

    #[test]
    fn a_long_answer_is_cut_to_whole_hits_and_says_so() {
        let cap = MAX_LINE_BYTES - 1;
        let hits: Vec<Hit> = (0..30_000)
            .map(|i| Hit::new(format!("{i:05}{}", "p".repeat(295)), 1))
            .collect();
        let answer = |n: usize, complete: bool| Response::Hits {
            hits: hits[..n].to_vec(),
            took_us: 6,
            complete,
            first_phase: false,
            session: None,
        };
        let line = answer(30_000, true).to_json_within(cap);
        assert!(
            line.len() <= cap,
            "the line fits the cap: {} > {cap}",
            line.len()
        );
        assert!(
            line.ends_with(r#""complete":false}"#),
            "the cut says the answer is not whole"
        );
        let back = Response::from_json(&line).expect("the cut line still decodes");
        let (kept, complete) = match back {
            Response::Hits { hits, complete, .. } => (hits, complete),
            other => panic!("the line is a hits answer: {other:?}"),
        };
        assert!(!complete, "the decoded line says the answer is not whole");
        let k = kept.len();
        assert!(k < 30_000, "something was left off");
        assert_eq!(
            kept,
            hits[..k].to_vec(),
            "the hits kept are whole, from the first"
        );
        assert!(
            answer(k, false).to_json().len() <= cap,
            "the first {k} hits fit with the cut tail"
        );
        assert!(
            answer(k + 1, false).to_json().len() > cap,
            "the first {} hits do not fit",
            k + 1
        );
    }

    #[test]
    fn a_long_content_answer_is_cut_to_whole_files() {
        let cap = MAX_LINE_BYTES - 1;
        let text = "t".repeat(600);
        let files: Vec<GrepFile> = (0..20_000)
            .map(|i| GrepFile {
                path: format!("{i:05}{}", "f".repeat(295)),
                lines: vec![(1, text.clone())],
            })
            .collect();
        let skips = vec![Skip {
            reason: "a cloud placeholder".into(),
            count: 3,
            path: None,
        }];
        let answer = |n: usize, complete: bool| Response::GrepFiles {
            files: files[..n].to_vec(),
            took_us: 8,
            complete,
            skipped: 3,
            skips: skips.clone(),
        };
        let line = answer(20_000, true).to_json_within(cap);
        assert!(
            line.len() <= cap,
            "the line fits the cap: {} > {cap}",
            line.len()
        );
        let back = Response::from_json(&line).expect("the cut line still decodes");
        let (kept, complete, skipped, kept_skips) = match back {
            Response::GrepFiles {
                files,
                complete,
                skipped,
                skips,
                ..
            } => (files, complete, skipped, skips),
            other => panic!("the line is a content answer: {other:?}"),
        };
        assert!(!complete, "the decoded line says the answer is not whole");
        assert_eq!(skipped, 3, "the skipped count is kept as it is");
        assert_eq!(kept_skips, skips, "the skip groups are kept as they are");
        let k = kept.len();
        assert!(k < 20_000, "something was left off");
        for f in &kept {
            assert!(!f.lines.is_empty(), "every kept file is whole: {}", f.path);
        }
        assert_eq!(
            kept,
            files[..k].to_vec(),
            "the files kept are whole, from the first"
        );
        assert!(
            answer(k, false).to_json().len() <= cap,
            "the first {k} files fit with the cut tail"
        );
        assert!(
            answer(k + 1, false).to_json().len() > cap,
            "the first {} files do not fit",
            k + 1
        );
    }

    #[test]
    fn one_hit_too_big_for_the_line_leaves_no_hit_and_says_so() {
        let r = Response::Hits {
            hits: vec![Hit::new("p".repeat(400), 1)],
            took_us: 2,
            complete: true,
            first_phase: false,
            session: None,
        };
        let line = r.to_json_within(300);
        let back = Response::from_json(&line).expect("the cut line still decodes");
        let (hits, complete) = match back {
            Response::Hits { hits, complete, .. } => (hits, complete),
            other => panic!("the line is a hits answer: {other:?}"),
        };
        assert!(hits.is_empty(), "no whole hit fits, so none is sent");
        assert!(!complete, "the line says the answer is not whole");
        // A cap too small even for the empty answer still gets that answer.
        let tiny = r.to_json_within(10);
        assert!(
            Response::from_json(&tiny).is_some(),
            "the line still decodes: {tiny}"
        );
    }

    /// A frame longer than the cap is cut to what fits, and says how much
    /// was left off.
    #[test]
    fn a_frame_is_cut_to_what_fits_and_says_how_much_was_left_off() {
        let cap = MAX_LINE_BYTES - 1;
        let hits: Vec<Hit> = (0..30_000)
            .map(|i| Hit::new(format!("{i:05}{}", "p".repeat(295)), 1))
            .collect();
        let mut frame = Response::Hits {
            hits,
            took_us: 6,
            complete: true,
            first_phase: false,
            session: None,
        };
        let left_off = frame.cut_to_fit(cap);
        assert!(left_off > 0, "the answer is longer than the cap");
        let line = frame.to_json();
        assert!(
            line.len() <= cap,
            "the cut line fits the cap: {} > {cap}",
            line.len()
        );
        assert!(
            line.ends_with(r#""complete":false}"#),
            "the cut says the answer is not whole"
        );
        let back = Response::from_json(&line).expect("the cut line still decodes");
        let (kept, complete) = match back {
            Response::Hits { hits, complete, .. } => (hits, complete),
            other => panic!("the line is a hits answer: {other:?}"),
        };
        assert!(!complete, "the decoded line says the answer is not whole");
        assert_eq!(
            kept.len() + left_off,
            30_000,
            "what the line holds plus what was left off is the whole answer"
        );

        // The same by whole files.
        let text = "t".repeat(600);
        let files: Vec<GrepFile> = (0..20_000)
            .map(|i| GrepFile {
                path: format!("{i:05}{}", "f".repeat(295)),
                lines: vec![(1, text.clone())],
            })
            .collect();
        let mut frame = Response::GrepFiles {
            files,
            took_us: 8,
            complete: true,
            skipped: 3,
            skips: vec![Skip {
                reason: "a cloud placeholder".into(),
                count: 3,
                path: None,
            }],
        };
        let left_off = frame.cut_to_fit(cap);
        assert!(left_off > 0, "the content answer is longer than the cap");
        let line = frame.to_json();
        assert!(
            line.len() <= cap,
            "the cut line fits the cap: {} > {cap}",
            line.len()
        );
        let back = Response::from_json(&line).expect("the cut line still decodes");
        let (kept, complete, skipped) = match back {
            Response::GrepFiles {
                files,
                complete,
                skipped,
                ..
            } => (files, complete, skipped),
            other => panic!("the line is a content answer: {other:?}"),
        };
        assert!(!complete, "the decoded line says the answer is not whole");
        assert_eq!(skipped, 3, "the skipped count is kept as it is");
        assert_eq!(
            kept.len() + left_off,
            20_000,
            "what the line holds plus what was left off is the whole answer"
        );
    }

    /// A frame that already fits is left alone, byte for byte.
    #[test]
    fn a_frame_that_fits_is_left_alone() {
        for frame in frames_that_fit() {
            let line = frame.to_json();
            let mut cut = frame;
            let left_off = cut.cut_to_fit(line.len());
            assert_eq!(left_off, 0, "a frame that fits loses nothing");
            assert_eq!(
                cut.to_json(),
                line,
                "a frame that fits is written byte for byte as it was"
            );
        }
    }

    /// A cap too small for even one item leaves nothing and says so.
    #[test]
    fn a_cap_too_small_leaves_nothing_and_says_so() {
        let mut frame = Response::Hits {
            hits: vec![Hit::new("p".repeat(400), 1)],
            took_us: 2,
            complete: true,
            first_phase: false,
            session: None,
        };
        let left_off = frame.cut_to_fit(10);
        assert_eq!(left_off, 1, "the one hit does not fit and is left off");
        let line = frame.to_json();
        let back = Response::from_json(&line).expect("the line still decodes: {line}");
        match back {
            Response::Hits { hits, complete, .. } => {
                assert!(hits.is_empty(), "no hit is left");
                assert!(!complete, "the line says the answer is not whole");
            }
            other => panic!("the line is a hits answer: {other:?}"),
        }
    }

    #[test]
    fn strings_survive_the_round_trip() {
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
            "combining e\u{0301}",
        ];
        for c in cases {
            let req = Request::Search {
                q: c.into(),
                limit: 7,
                session: None,
                phases: false,
            };
            let line = req.to_json();
            assert!(
                !line.bytes().any(|b| b < 0x20),
                "the line carries a raw control character: {c:?} -> {line:?}"
            );
            assert_eq!(
                Request::from_json(&line),
                Some(req),
                "round trip: {c:?} -> {line}"
            );
        }
    }

    #[test]
    fn the_reader_understands_every_escape() {
        let q = |s: &str| Request::Search {
            q: s.into(),
            limit: 1,
            session: None,
            phases: false,
        };
        assert_eq!(
            Request::from_json(r#"{"op":"search","q":"A\u00e9","limit":1}"#),
            Some(q("A\u{00e9}"))
        );
        assert_eq!(
            Request::from_json(r#"{"op":"search","q":"\uD83D\uDE00","limit":1}"#),
            Some(q("\u{1f600}"))
        );
        assert_eq!(
            Request::from_json(r#"{"op":"search","q":"a\/b","limit":1}"#),
            Some(q("a/b"))
        );
        assert_eq!(
            Request::from_json(r#"{"op":"search","q":"a\u0000b","limit":1}"#),
            Some(q("a\u{0000}b"))
        );
        // Invalid JSON: unknown escape, short \u, lone surrogate, raw control char.
        assert!(Request::from_json(r#"{"op":"search","q":"a\xb","limit":1}"#).is_none());
        assert!(Request::from_json(r#"{"op":"search","q":"a\u00","limit":1}"#).is_none());
        assert!(Request::from_json(r#"{"op":"search","q":"\uD800","limit":1}"#).is_none());
        assert!(Request::from_json("{\"op\":\"search\",\"q\":\"a\tb\",\"limit\":1}").is_none());
    }

    #[test]
    fn a_hit_carries_the_span_it_matched() {
        let h = Hit {
            path: "C:/notes/report.txt".into(),
            score: 9,
            span: vec![8, 9, 10],
            folder: false,
            cloud: false,
        };
        let line = Response::Hits {
            hits: vec![h.clone()],
            took_us: 3,
            complete: true,
            first_phase: false,
            session: None,
        }
        .to_json();
        assert!(
            line.contains(r#""span":[8,9,10]"#),
            "span on the wire: {line}"
        );
        let back = Response::from_json(&line).expect("the line reads back");
        assert_eq!(
            back,
            Response::Hits {
                hits: vec![h],
                took_us: 3,
                complete: true,
                first_phase: false,
                session: None,
            }
        );
    }

    #[test]
    fn a_hit_without_a_span_still_reads() {
        let back =
            Response::from_json(r#"{"op":"hits","hits":[{"path":"p","score":5}],"took_us":6}"#)
                .expect("the line reads back");
        assert_eq!(
            back,
            Response::Hits {
                hits: vec![Hit::new("p".into(), 5)],
                took_us: 6,
                complete: false,
                first_phase: false,
                session: None,
            }
        );
    }

    #[test]
    fn the_name_answer_rule_is_the_number_of_hits() {
        assert!(name_answer_is_complete(0, 1), "an empty answer is whole");
        assert!(
            name_answer_is_complete(9, 10),
            "a list under the limit is whole"
        );
        assert!(
            !name_answer_is_complete(10, 10),
            "a list at the limit may have been cut short"
        );
        assert!(
            !name_answer_is_complete(11, 10),
            "a list over the limit was cut short"
        );
        assert!(
            !name_answer_is_complete(0, 0),
            "a limit of zero cuts every answer"
        );
    }

    #[test]
    fn a_hits_line_says_whether_the_answer_is_whole() {
        let whole = Response::Hits {
            hits: vec![Hit::new("p".into(), 1)],
            took_us: 2,
            complete: true,
            first_phase: false,
            session: None,
        };
        let cut = Response::Hits {
            hits: vec![Hit::new("p".into(), 1)],
            took_us: 2,
            complete: false,
            first_phase: false,
            session: None,
        };
        assert!(
            whole.to_json().contains(r#""complete":true"#),
            "a whole answer says so: {}",
            whole.to_json()
        );
        assert!(
            cut.to_json().contains(r#""complete":false"#),
            "a cut answer says so: {}",
            cut.to_json()
        );
        for answer in [whole, cut] {
            let back = Response::from_json(&answer.to_json()).expect("the line reads back");
            assert_eq!(back, answer);
        }
    }

    #[test]
    fn the_first_phase_is_not_the_limit_flag() {
        let phased = Response::Hits {
            hits: vec![Hit::new("p".into(), 1)],
            took_us: 2,
            complete: true,
            first_phase: true,
            session: None,
        };
        let line = phased.to_json();
        assert!(line.contains(r#""complete":true"#), "{line}");
        assert!(line.contains(r#""first_phase":true"#), "{line}");
        assert_eq!(
            Response::from_json(&line),
            Some(phased),
            "the two facts read back as the two facts they are"
        );

        let cut = Response::Hits {
            hits: vec![Hit::new("p".into(), 1)],
            took_us: 2,
            complete: false,
            first_phase: true,
            session: None,
        };
        let line = cut.to_json();
        assert!(line.contains(r#""complete":false"#), "{line}");
        assert!(line.contains(r#""first_phase":true"#), "{line}");

        let v1 = r#"{"op":"hits","hits":[],"took_us":2,"complete":true}"#;
        match Response::from_json_checked(v1).expect("the v1 line reads back") {
            Response::Hits {
                complete,
                first_phase,
                ..
            } => {
                assert!(complete, "the limit fact is read as it always was");
                assert!(!first_phase, "a line that does not phase is not a phase");
            }
            other => panic!("the line is a hits answer: {other:?}"),
        }
        let odd = r#"{"op":"hits","hits":[],"took_us":2,"complete":true,"first_phase":"yes"}"#;
        match Response::from_json_checked(odd).expect("the line still reads") {
            Response::Hits { first_phase, .. } => assert!(!first_phase),
            other => panic!("the line is a hits answer: {other:?}"),
        }
    }

    #[test]
    fn a_folder_says_it_is_a_folder() {
        let folder = Hit::new("C:/docs".into(), 7).with_folder(true);
        let line = Response::Hits {
            hits: vec![folder.clone()],
            took_us: 1,
            complete: true,
            first_phase: false,
            session: None,
        }
        .to_json();
        assert!(
            line.contains(r#""folder":true"#),
            "the flag on the wire: {line}"
        );
        let back = Response::from_json(&line).expect("the line reads back");
        assert_eq!(
            back,
            Response::Hits {
                hits: vec![folder],
                took_us: 1,
                complete: true,
                first_phase: false,
                session: None,
            }
        );

        let cloud = Hit::new("C:/Nextcloud/deck.pptx".into(), 9).with_cloud(true);
        let cloud_line = Response::Hits {
            hits: vec![cloud.clone()],
            took_us: 1,
            complete: true,
            first_phase: false,
            session: None,
        }
        .to_json();
        assert!(cloud_line.contains(r#""cloud":true"#), "{cloud_line}");
        assert_eq!(
            Response::from_json(&cloud_line).expect("cloud round-trips"),
            Response::Hits {
                hits: vec![cloud],
                took_us: 1,
                complete: true,
                first_phase: false,
                session: None,
            }
        );

        let file = Hit::new("C:/a/notes.txt".into(), 2);
        let line = Response::Hits {
            hits: vec![file.clone()],
            took_us: 1,
            complete: true,
            first_phase: false,
            session: None,
        }
        .to_json();
        assert!(!line.contains("folder"), "a file says nothing: {line}");
        let back = Response::from_json(&line).expect("the line reads back");
        assert_eq!(
            back,
            Response::Hits {
                hits: vec![file],
                took_us: 1,
                complete: true,
                first_phase: false,
                session: None,
            }
        );
    }

    #[test]
    fn every_response_reads_back_from_its_own_writing() {
        let responses = vec![
            Response::Hits {
                hits: vec![Hit::new("p".into(), 1)],
                took_us: 2,
                complete: true,
                first_phase: false,
                session: Some(11),
            },
            Response::Done { count: 3 },
            Response::Status {
                docs: 4,
                event_id: 5,
                catch_up: CatchUp::Replayed,
                tv: true,
                feed: Feed::Live,
                pid: None,
                uptime_s: None,
            },
            Response::GrepFiles {
                files: vec![GrepFile {
                    path: "f".into(),
                    lines: vec![(7, "line".into())],
                }],
                took_us: 8,
                complete: true,
                skipped: 2,
                skips: vec![Skip {
                    reason: "a cloud placeholder".into(),
                    count: 2,
                    path: Some("f".into()),
                }],
            },
            Response::Resolved {
                path: "p".into(),
                folder: true,
                backend: 9,
            },
            Response::Error {
                message: "boom".into(),
            },
            Response::Warning {
                message: "careful".into(),
            },
        ];
        for r in responses {
            let line = r.to_json();
            assert_eq!(Response::from_json(&line), Some(r), "the line is: {line}");
        }
    }

    #[test]
    fn a_catch_up_the_client_does_not_know_is_the_conservative_one() {
        let back = Response::from_json(r#"{"op":"status","docs":1,"event_id":2}"#)
            .expect("the line reads back");
        assert_eq!(
            back,
            Response::Status {
                docs: 1,
                event_id: 2,
                catch_up: CatchUp::Relisted,
                tv: false,
                feed: Feed::None,
                pid: None,
                uptime_s: None,
            }
        );
    }

    #[test]
    fn a_scoped_content_request_round_trips_with_its_scope() {
        let req = Request::Content {
            q: "tesla".to_string(),
            paths: vec!["C:/a.txt".to_string(), "C:/b\".txt".to_string()],
            limit: 10,
            multiline: false,
            dot_all: false,
        };
        let line = req.to_json();
        assert!(line.contains(r#""op":"grep-scoped""#), "the op is: {line}");
        assert_eq!(Request::from_json(&line), Some(req));
    }

    #[test]
    fn multiline_and_dot_all_round_trip_on_grep_and_content() {
        let g = Request::Grep {
            q: r"alpha\nbeta".to_string(),
            limit: 25,
            multiline: true,
            dot_all: true,
        };
        let gs = g.to_json();
        assert!(gs.contains(r#""multiline":true"#), "{gs}");
        assert!(gs.contains(r#""dot_all":true"#), "{gs}");
        assert_eq!(Request::from_json(&gs), Some(g));

        let c = Request::Content {
            q: r"alpha.*beta".to_string(),
            paths: vec!["C:/a.txt".to_string()],
            limit: 15,
            multiline: true,
            dot_all: false,
        };
        let cs = c.to_json();
        assert!(cs.contains(r#""multiline":true"#), "{cs}");
        assert!(!cs.contains("dot_all"), "{cs}");
        assert_eq!(Request::from_json(&cs), Some(c));
    }

    #[test]
    fn a_scoped_content_request_with_a_session_is_the_request_as_it_was() {
        let line =
            r#"{"op":"grep-scoped","q":"tesla","paths":["C:/a.txt"],"limit":10,"session":7}"#;
        assert_eq!(
            Request::from_json(line),
            Some(Request::Content {
                q: "tesla".to_string(),
                paths: vec!["C:/a.txt".to_string()],
                limit: 10,
                multiline: false,
                dot_all: false,
            })
        );
        let req = Request::Content {
            q: "tesla".to_string(),
            paths: vec!["C:/a.txt".to_string()],
            limit: 10,
            multiline: false,
            dot_all: false,
        };
        assert!(!req.to_json().contains("session"), "the session is absent");
    }

    #[test]
    fn the_whole_tree_grep_keeps_its_own_op() {
        let req = Request::Grep {
            q: "tesla".to_string(),
            limit: 10,
            multiline: false,
            dot_all: false,
        };
        assert_eq!(Request::from_json(&req.to_json()), Some(req));
        assert_eq!(
            Request::from_json(r#"{"op":"grep","q":"x","limit":1}"#),
            Some(Request::Grep {
                q: "x".to_string(),
                limit: 1,
                multiline: false,
                dot_all: false,
            })
        );
    }

    #[test]
    fn a_scoped_request_spelled_the_way_the_documentation_spells_it_keeps_its_scope() {
        let line = r#"{"op":"content","q":"tesla","paths":["C:/a.txt","C:/b.txt"],"limit":10}"#;
        assert_eq!(
            Request::from_json(line),
            Some(Request::Content {
                q: "tesla".to_string(),
                paths: vec!["C:/a.txt".to_string(), "C:/b.txt".to_string()],
                limit: 10,
                multiline: false,
                dot_all: false,
            })
        );
    }

    #[test]
    fn the_older_spelling_of_the_scoped_request_is_the_same_request() {
        let line = r#"{"op":"grep-scoped","q":"tesla","paths":["C:/a.txt"],"limit":10}"#;
        assert_eq!(
            Request::from_json(line),
            Some(Request::Content {
                q: "tesla".to_string(),
                paths: vec!["C:/a.txt".to_string()],
                limit: 10,
                multiline: false,
                dot_all: false,
            })
        );
    }

    #[test]
    fn a_scoped_request_without_a_scope_is_refused_and_not_widened() {
        assert_eq!(
            Request::from_json(r#"{"op":"content","q":"x","limit":1}"#),
            None
        );
        assert_eq!(
            Request::from_json(r#"{"op":"grep-scoped","q":"x","limit":1}"#),
            None
        );
    }

    #[test]
    fn a_scope_that_cannot_be_read_fails_the_request() {
        assert_eq!(
            Request::from_json(r#"{"op":"content","q":"x","paths":["C:/a.txt",7],"limit":1}"#),
            None
        );
        assert_eq!(
            Request::from_json(r#"{"op":"content","q":"x","paths":"C:/a.txt","limit":1}"#),
            None
        );
    }

    #[test]
    fn a_hit_the_protocol_cannot_read_fails_the_line() {
        assert_eq!(
            Response::from_json_checked(r#"{"op":"hits","hits":[{"score":5}],"took_us":6}"#),
            Err(LineError::NotAnAnswer)
        );
        assert_eq!(
            Response::from_json_checked(
                r#"{"op":"hits","hits":[{"path":7,"score":5}],"took_us":6}"#
            ),
            Err(LineError::NotAnAnswer)
        );
        let good = Response::from_json_checked(
            r#"{"op":"hits","hits":[{"path":"p","score":5}],"took_us":6}"#,
        );
        assert!(good.is_ok(), "the good line reads: {good:?}");
    }

    #[test]
    fn the_content_answer_says_what_it_did_not_read() {
        let r = Response::GrepFiles {
            files: vec![GrepFile {
                path: "f".into(),
                lines: vec![(1, "t".into())],
            }],
            took_us: 8,
            complete: false,
            skipped: 3,
            skips: Vec::new(),
        };
        let line = r.to_json();
        assert!(line.contains(r#""complete":false"#), "the flag: {line}");
        assert!(line.contains(r#""skipped":3"#), "the count: {line}");
        assert_eq!(Response::from_json(&line), Some(r));
    }

    #[test]
    fn the_content_answer_says_why_it_did_not_read_them() {
        let r = Response::GrepFiles {
            files: Vec::new(),
            took_us: 8,
            complete: false,
            skipped: 3,
            skips: vec![
                Skip {
                    reason: "a cloud placeholder; reading it would download it".into(),
                    count: 2,
                    path: Some("C:/a.txt".into()),
                },
                Skip {
                    reason: "the search's budget ran out before it reached them".into(),
                    count: 1,
                    path: None,
                },
            ],
        };
        let line = r.to_json();
        assert!(line.contains(r#""skipped":3"#), "the count: {line}");
        assert!(line.contains(r#""count":2"#), "the group's count: {line}");
        assert!(line.contains(r#""path":"C:/a.txt""#), "the file: {line}");
        assert_eq!(Response::from_json(&line), Some(r));
        let back = Response::from_json(&line).expect("the line reads back");
        let Response::GrepFiles { skipped, skips, .. } = back else {
            panic!("the line is a content answer");
        };
        assert_eq!(
            skips.iter().map(|s| s.count).sum::<usize>(),
            skipped,
            "the reasons account for every file"
        );
    }

    #[test]
    fn a_skip_group_that_is_not_a_group_fails_the_line() {
        assert_eq!(
            Response::from_json_checked(
                r#"{"op":"grep-files","files":[],"took_us":8,"complete":false,"skipped":5,"skips":[{"reason":"it is a cloud placeholder","count":3},"oops"]}"#
            ),
            Err(LineError::NotAnAnswer)
        );
    }

    #[test]
    fn a_fractional_number_is_refused() {
        assert_eq!(
            Response::from_json_checked(r#"{"op":"done","count":1.5}"#),
            Err(LineError::NotAnAnswer)
        );
        assert_eq!(
            Response::from_json_checked(
                r#"{"op":"grep-files","files":[],"took_us":8,"complete":false,"skipped":1.5}"#
            ),
            Err(LineError::NotAnAnswer)
        );
        let back = Response::from_json_checked(
            r#"{"op":"hits","hits":[],"took_us":1,"complete":true,"session":1.5}"#,
        )
        .expect("the line reads back");
        let Response::Hits { session, .. } = back else {
            panic!("the line is a hits answer");
        };
        assert_eq!(session, None, "a fractional session is no session");
    }

    #[test]
    fn a_fractional_offset_takes_the_span_with_it() {
        let back = Response::from_json_checked(
            r#"{"op":"hits","hits":[{"path":"C:/a.txt","score":1,"span":[1.5]}],"took_us":1}"#,
        )
        .expect("the line reads back");
        let Response::Hits { hits, .. } = back else {
            panic!("the line is a hits answer");
        };
        assert!(
            hits[0].span.is_empty(),
            "the span is gone: {:?}",
            hits[0].span
        );
    }

    #[test]
    fn a_grep_files_line_without_the_reasons_reads_the_count_it_carries() {
        let back = Response::from_json(
            r#"{"op":"grep-files","files":[],"took_us":8,"complete":true,"skipped":2}"#,
        )
        .expect("the line reads back");
        assert_eq!(
            back,
            Response::GrepFiles {
                files: Vec::new(),
                took_us: 8,
                complete: true,
                skipped: 2,
                skips: Vec::new(),
            }
        );
    }

    #[test]
    fn a_grep_files_line_without_the_two_facts_does_not_promise_completeness() {
        let back = Response::from_json(r#"{"op":"grep-files","files":[],"took_us":8}"#)
            .expect("the line reads back");
        assert_eq!(
            back,
            Response::GrepFiles {
                files: Vec::new(),
                took_us: 8,
                complete: false,
                skipped: 0,
                skips: Vec::new(),
            }
        );
    }

    #[test]
    fn a_hits_line_names_the_session_the_answer_belongs_to() {
        let r = Response::Hits {
            hits: vec![Hit::new("p".into(), 1)],
            took_us: 2,
            complete: true,
            first_phase: false,
            session: Some(7),
        };
        let line = r.to_json();
        assert!(line.contains(r#""session":7"#), "the session is: {line}");
        assert_eq!(Response::from_json(&line), Some(r));
        let back =
            Response::from_json(r#"{"op":"hits","hits":[{"path":"p","score":1}],"took_us":2}"#)
                .expect("the line reads back");
        assert_eq!(
            back,
            Response::Hits {
                hits: vec![Hit::new("p".into(), 1)],
                took_us: 2,
                complete: false,
                first_phase: false,
                session: None,
            }
        );
    }

    /// Daemon sessions live in `[2^52, 2^53)`, client sessions below `2^52`; `2^53` is exact in `f64`.
    #[test]
    fn a_session_id_survives_the_wire() {
        for id in [0u64, 1, 7, (1 << 52) - 1, 1 << 52, (1 << 53) - 1, 1 << 53] {
            let r = Response::Hits {
                hits: vec![],
                took_us: 2,
                complete: true,
                first_phase: false,
                session: Some(id),
            };
            let line = r.to_json();
            let back = Response::from_json(&line);
            assert_eq!(back, Some(r), "the session {id} did not survive: {line}");
        }
        let r = Response::Hits {
            hits: vec![],
            took_us: 2,
            complete: true,
            first_phase: false,
            session: Some((1 << 53) + 1),
        };
        let line = r.to_json();
        assert_ne!(
            Response::from_json(&line),
            Some(r),
            "an id above the wire's limit cannot survive, which is why nothing names one"
        );
    }

    #[test]
    fn a_limit_is_clamped_and_a_session_that_is_not_one_is_not_one() {
        let huge = Request::from_json(r#"{"op":"search","q":"x","limit":1e30}"#)
            .expect("the request is read");
        assert_eq!(huge.limit(), MAX_LIMIT, "a limit beyond the cap is the cap");

        let normal = Request::from_json(r#"{"op":"search","q":"x","limit":20}"#)
            .expect("the request is read");
        assert_eq!(normal.limit(), 20, "a limit under the cap is the limit");

        let negative = Request::from_json(r#"{"op":"search","q":"x","session":-1}"#)
            .expect("the request is read");
        assert_eq!(negative.session(), None, "a negative id is no session");

        let over = Request::from_json(r#"{"op":"search","q":"x","session":9007199254740994}"#)
            .expect("the request is read");
        assert_eq!(over.session(), None, "an id above the limit is no session");

        let at = Request::from_json(r#"{"op":"search","q":"x","session":9007199254740992}"#)
            .expect("the request is read");
        assert_eq!(at.session(), Some(WIRE_LIMIT), "the limit is inclusive");

        let seven = Request::from_json(r#"{"op":"search","q":"x","session":7}"#)
            .expect("the request is read");
        assert_eq!(seven.session(), Some(7), "an id under the line is read");
    }

    fn session_of(r: &Response) -> Option<u64> {
        match r {
            Response::Hits { session, .. } => *session,
            _ => panic!("the answer is a hits answer"),
        }
    }

    fn span_of(r: &Response) -> Vec<u32> {
        match r {
            Response::Hits { hits, .. } => match hits.first() {
                Some(hit) => hit.span.clone(),
                None => Vec::new(),
            },
            _ => panic!("the answer is a hits answer"),
        }
    }

    #[test]
    fn an_answer_names_a_session_only_when_the_number_is_one() {
        let negative = Response::from_json(
            r#"{"op":"hits","hits":[],"took_us":1,"complete":true,"session":-1}"#,
        )
        .expect("the answer is read");
        assert_eq!(
            session_of(&negative),
            None,
            "a negative id is no session on the answer side either"
        );

        let over = Response::from_json(
            r#"{"op":"hits","hits":[],"took_us":1,"complete":true,"session":9007199254740994}"#,
        )
        .expect("the answer is read");
        assert_eq!(
            session_of(&over),
            None,
            "an id above the wire's limit is no session"
        );

        let at = Response::from_json(
            r#"{"op":"hits","hits":[],"took_us":1,"complete":true,"session":9007199254740992}"#,
        )
        .expect("the answer is read");
        assert_eq!(
            session_of(&at),
            Some(WIRE_LIMIT),
            "the limit is inclusive on the answer side too"
        );
    }

    #[test]
    fn a_limit_below_zero_is_zero_hits_and_a_limit_above_the_cap_is_the_cap() {
        let negative = Request::from_json(r#"{"op":"search","q":"x","limit":-1}"#)
            .expect("the request is read");
        assert_eq!(negative.limit(), 0, "a negative limit is no hits");

        let over = Request::from_json(r#"{"op":"search","q":"x","limit":100001}"#)
            .expect("the request is read");
        assert_eq!(over.limit(), MAX_LIMIT, "a limit above the cap is the cap");

        let ordinary = Request::from_json(r#"{"op":"search","q":"x","limit":20}"#)
            .expect("the request is read");
        assert_eq!(ordinary.limit(), 20, "an ordinary limit is itself");

        let none = Request::from_json(r#"{"op":"search","q":"x"}"#).expect("the request is read");
        assert_eq!(none.limit(), 50, "no limit is the default");
    }

    #[test]
    fn a_limit_that_is_not_a_whole_number_is_refused() {
        assert_eq!(
            Request::from_json(r#"{"op":"search","q":"x","limit":1.9}"#),
            None,
            "a limit of 1.9 hits is not a limit"
        );
        assert_eq!(
            Request::from_json(r#"{"op":"search","q":"x","limit":0.5}"#),
            None,
            "a limit of half a hit is not a limit"
        );
        assert_eq!(
            Request::from_json(r#"{"op":"grep","q":"x","limit":99.999}"#),
            None,
            "and the same on the grep route"
        );
        let whole = Request::from_json(r#"{"op":"search","q":"x","limit":20.0}"#)
            .expect("the request is read");
        assert_eq!(whole.limit(), 20, "20.0 is 20");
    }

    #[test]
    fn a_request_that_names_a_session_and_one_that_names_none() {
        let zero = Request::from_json(r#"{"op":"search","q":"x","session":0}"#)
            .expect("the request is read");
        assert_eq!(zero.session(), Some(0), "the first id is a session");

        let none = Request::from_json(r#"{"op":"search","q":"x"}"#).expect("the request is read");
        assert_eq!(none.session(), None, "no id is no session");
    }

    #[test]
    fn a_span_with_an_offset_that_is_not_an_offset_is_no_span() {
        let negative = Response::from_json(
            r#"{"op":"hits","hits":[{"path":"a.txt","score":1,"span":[-1]}],"took_us":1,"complete":true}"#,
        )
        .expect("the answer is read");
        assert_eq!(
            span_of(&negative),
            Vec::new(),
            "a negative offset is not an offset, and the span is none of it"
        );

        let ordinary = Response::from_json(
            r#"{"op":"hits","hits":[{"path":"a.txt","score":1,"span":[0,2]}],"took_us":1,"complete":true}"#,
        )
        .expect("the answer is read");
        assert_eq!(span_of(&ordinary), vec![0, 2], "an ordinary span is read");
    }

    #[test]
    fn a_status_whose_count_is_not_a_count_is_not_an_answer() {
        let negative = Response::from_json_checked(
            r#"{"op":"status","docs":-1,"event_id":0,"catch_up":"replayed","tv":false,"feed":"live"}"#,
        );
        assert_eq!(
            negative,
            Err(LineError::NotAnAnswer),
            "a negative count is not a count"
        );

        let over = Response::from_json_checked(
            r#"{"op":"status","docs":9007199254740994,"event_id":0,"catch_up":"replayed","tv":false,"feed":"live"}"#,
        );
        assert_eq!(
            over,
            Err(LineError::NotAnAnswer),
            "a count above the wire's limit is not a count"
        );

        let ordinary = Response::from_json(
            r#"{"op":"status","docs":1226,"event_id":0,"catch_up":"replayed","tv":false,"feed":"live"}"#,
        )
        .expect("the answer is read");
        match ordinary {
            Response::Status { docs, .. } => {
                assert_eq!(docs, 1226, "the count is the count");
            }
            _ => panic!("the answer is a status"),
        }
    }

    #[test]
    fn the_status_carries_the_pid_and_the_uptime() {
        let line = r#"{"op":"status","docs":3,"event_id":9,"catch_up":"relisted","tv":false,"feed":"live","pid":8142,"uptime_s":530460}"#;
        match Response::from_json(line) {
            Some(Response::Status { pid, uptime_s, .. }) => {
                assert_eq!(pid, Some(8142));
                assert_eq!(uptime_s, Some(530_460));
            }
            other => panic!("the answer is a status: {other:?}"),
        }

        let old = r#"{"op":"status","docs":3,"event_id":9,"catch_up":"relisted","tv":false,"feed":"live"}"#;
        match Response::from_json(old) {
            Some(Response::Status { pid, uptime_s, .. }) => {
                assert_eq!(pid, None, "a daemon that did not say has no pid to report");
                assert_eq!(uptime_s, None, "a daemon that did not say has no uptime");
            }
            other => panic!("the answer is a status: {other:?}"),
        }

        let bad = r#"{"op":"status","docs":3,"event_id":9,"catch_up":"relisted","tv":false,"feed":"live","pid":-1}"#;
        assert!(
            Response::from_json_checked(bad).is_err(),
            "a negative pid is not a pid"
        );
    }

    #[test]
    fn a_status_without_the_count_is_not_a_status() {
        let absent = Response::from_json_checked(
            r#"{"op":"status","event_id":0,"catch_up":"replayed","tv":false,"feed":"live"}"#,
        );
        assert_eq!(
            absent,
            Err(LineError::NotAnAnswer),
            "a status without the count is not an answer the reader can use"
        );

        let present = Response::from_json(
            r#"{"op":"status","docs":1226,"event_id":0,"catch_up":"replayed","tv":false,"feed":"live"}"#,
        )
        .expect("the answer is read");
        match present {
            Response::Status { docs, .. } => {
                assert_eq!(docs, 1226, "the count is the count");
            }
            _ => panic!("the answer is a status"),
        }
    }

    #[test]
    fn a_done_whose_count_is_not_a_count_is_not_an_answer() {
        let negative = Response::from_json_checked(r#"{"op":"done","count":-1}"#);
        assert_eq!(
            negative,
            Err(LineError::NotAnAnswer),
            "a negative count is not a count"
        );

        let over = Response::from_json_checked(r#"{"op":"done","count":9007199254740994}"#);
        assert_eq!(
            over,
            Err(LineError::NotAnAnswer),
            "a count above the wire's limit is not a count"
        );

        let ordinary =
            Response::from_json(r#"{"op":"done","count":7}"#).expect("the answer is read");
        match ordinary {
            Response::Done { count } => {
                assert_eq!(count, 7, "the count is the count");
            }
            _ => panic!("the answer is a terminator"),
        }
    }

    #[test]
    fn a_done_without_the_count_is_not_a_done() {
        let absent = Response::from_json_checked(r#"{"op":"done"}"#);
        assert_eq!(
            absent,
            Err(LineError::NotAnAnswer),
            "a terminator without the count is not an answer the reader can use"
        );
    }

    #[test]
    fn a_status_whose_journal_position_is_not_a_position_is_not_an_answer() {
        let negative = Response::from_json_checked(
            r#"{"op":"status","docs":1226,"event_id":-1,"catch_up":"replayed","tv":false,"feed":"live"}"#,
        );
        assert_eq!(
            negative,
            Err(LineError::NotAnAnswer),
            "a negative position is not a position"
        );

        // `event_id` is report-only f64, so values above `2^53` are accepted.
        let over = Response::from_json(
            r#"{"op":"status","docs":1226,"event_id":9007199254740994,"catch_up":"replayed","tv":false,"feed":"live"}"#,
        )
        .expect("the answer is read");
        match over {
            Response::Status { event_id, .. } => {
                assert_eq!(
                    event_id, 9_007_199_254_740_994,
                    "a report above the wire's limit is read, not refused"
                );
            }
            _ => panic!("the answer is a status"),
        }
    }

    #[test]
    fn a_status_without_the_journal_position_reads_back_as_the_start_of_the_journal() {
        let absent = Response::from_json(
            r#"{"op":"status","docs":1226,"catch_up":"replayed","tv":true,"feed":"live"}"#,
        )
        .expect("the answer is read");
        match absent {
            Response::Status {
                docs,
                event_id,
                catch_up,
                tv,
                feed,
                ..
            } => {
                assert_eq!(
                    event_id, 0,
                    "a line that does not say reads as the start of the journal"
                );
                assert_eq!(docs, 1226, "the count is the count");
                assert_eq!(catch_up, CatchUp::Replayed, "the catch-up is the catch-up");
                assert!(tv, "the store is the store");
                assert_eq!(feed, Feed::Live, "the feed is the feed");
            }
            _ => panic!("the answer is a status"),
        }
    }

    #[test]
    fn a_line_number_that_is_not_a_line_refuses_the_frame() {
        let zero = Response::from_json_checked(
            r#"{"op":"grep-files","files":[{"path":"a.txt","lines":[[0,"text"]]}],"took_us":1,"complete":true}"#,
        );
        assert_eq!(
            zero,
            Err(LineError::NotAnAnswer),
            "the line 0 is a line no file has"
        );

        let negative = Response::from_json_checked(
            r#"{"op":"grep-files","files":[{"path":"a.txt","lines":[[-1,"text"]]}],"took_us":1,"complete":true}"#,
        );
        assert_eq!(
            negative,
            Err(LineError::NotAnAnswer),
            "a negative line is not a line"
        );

        let ordinary = Response::from_json(
            r#"{"op":"grep-files","files":[{"path":"a.txt","lines":[[7,"text"]]}],"took_us":1,"complete":true}"#,
        )
        .expect("the answer is read");
        match ordinary {
            Response::GrepFiles { files, .. } => {
                assert_eq!(
                    files[0].lines,
                    vec![(7, "text".to_string())],
                    "the line is the line"
                );
            }
            _ => panic!("the answer is a grep answer"),
        }
    }

    #[test]
    fn a_skip_count_that_cannot_be_true_refuses_the_frame() {
        let negative = Response::from_json_checked(
            r#"{"op":"grep-files","files":[],"took_us":1,"complete":false,"skipped":-1}"#,
        );
        assert_eq!(
            negative,
            Err(LineError::NotAnAnswer),
            "a negative count is not a count"
        );

        let group = Response::from_json_checked(
            r#"{"op":"grep-files","files":[],"took_us":1,"complete":false,"skipped":2,"skips":[{"reason":"a cloud placeholder","count":-1}]}"#,
        );
        assert_eq!(
            group,
            Err(LineError::NotAnAnswer),
            "a group's negative count is not a count"
        );

        let without = Response::from_json_checked(
            r#"{"op":"grep-files","files":[],"took_us":1,"complete":false,"skipped":2,"skips":[{"reason":"a cloud placeholder"}]}"#,
        );
        assert_eq!(
            without,
            Err(LineError::NotAnAnswer),
            "a group without a count is a group the reader cannot count"
        );
    }

    #[test]
    fn the_count_the_reader_reports_is_the_count_the_reasons_make() {
        let frame = Response::from_json(
            r#"{"op":"grep-files","files":[],"took_us":1,"complete":false,"skipped":7,"skips":[{"reason":"a cloud placeholder","count":2},{"reason":"the search's budget ran out before it reached them","count":1}]}"#,
        )
        .expect("the answer is read");
        match frame {
            Response::GrepFiles { skipped, skips, .. } => {
                assert_eq!(skipped, 3, "the count is the count the reasons make");
                assert_eq!(
                    skips.iter().map(|s| s.count).sum::<usize>(),
                    skipped,
                    "the reasons add up to the count"
                );
            }
            _ => panic!("the answer is a grep answer"),
        }

        let bare = Response::from_json(
            r#"{"op":"grep-files","files":[],"took_us":1,"complete":false,"skipped":4}"#,
        )
        .expect("the answer is read");
        match bare {
            Response::GrepFiles { skipped, .. } => {
                assert_eq!(
                    skipped, 4,
                    "the wire's count is the count when there are no reasons"
                );
            }
            _ => panic!("the answer is a grep answer"),
        }
    }

    /// `backend` is report-only: negative saturates to 0, > `u32::MAX` saturates to `u32::MAX`.
    #[test]
    fn the_backend_is_a_report_and_is_read_as_it_arrives() {
        let negative = Response::from_json(
            r#"{"op":"resolved","path":"C:/a.txt","folder":false,"backend":-1}"#,
        )
        .expect("the answer is read");
        match negative {
            Response::Resolved { backend, .. } => {
                assert_eq!(
                    backend, 0,
                    "a negative id is the volume the index does not name"
                );
            }
            _ => panic!("the answer is a resolution"),
        }

        let big = Response::from_json(
            r#"{"op":"resolved","path":"C:/a.txt","folder":false,"backend":9007199254740994}"#,
        )
        .expect("the answer is read");
        match big {
            Response::Resolved { backend, .. } => {
                assert_eq!(backend, u32::MAX, "a report is read as it arrives");
            }
            _ => panic!("the answer is a resolution"),
        }
    }

    #[test]
    fn a_document_that_nests_too_deep_is_refused() {
        let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
        assert_eq!(read_json(&deep), None, "the reader refuses it");
        assert_eq!(
            Response::from_json_checked(&deep),
            Err(LineError::TooDeep),
            "and it says why"
        );
        let shallow = format!("{}{}", "[".repeat(8), "]".repeat(8));
        assert!(read_json(&shallow).is_some(), "eight levels are nothing");
    }
}
