// SPDX-License-Identifier: AGPL-3.0-only

//! JSON-lines client for talking to a running daemon over stdio, Unix socket, or Windows named pipe.
//!
//! One JSON request line in, response lines out ending on `done` or `error`.
//! One shared deadline covers connect (Windows `ERROR_PIPE_BUSY` retries), write,
//! and the entire response stream. Lines and JSON nesting are bounded against
//! misbehaving peers.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

use crate::endpoint::Endpoint;
use crate::{CatchUp, Feed, Hit, LineError, Request, Response};

/// Default timeout covering an entire request/response cycle.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum response line length in bytes (above pack-store replies; bounds peer allocation).
const MAX_LINE: usize = crate::MAX_LINE_BYTES;

/// Transport read chunk size in bytes.
const CHUNK: usize = 16 * 1024;

/// Shared message for answers truncated at the caller's limit.
pub const ANSWER_STOPS_AT_THE_LIMIT: &str = "the answer stops at the limit";

/// Connection to a running daemon (owns both read and write halves).
pub struct Client {
    transport: Box<dyn Transport + Send>,
    writer: Box<dyn Writer + Send>,
    /// Set once a timeout or rejected line leaves the stream desynchronized.
    broken: Option<Spent>,
    /// Incremental-search session id sent with name searches.
    session: Option<u64>,
}

impl Client {
    /// Connect to a daemon listening on `endpoint`.
    pub fn connect(endpoint: &Endpoint) -> std::io::Result<Client> {
        Client::connect_within(endpoint, None)
    }

    /// Connect, bounding Windows `ERROR_PIPE_BUSY` retries by `deadline` (`None` uses the fixed retry cap).
    pub fn connect_within(
        endpoint: &Endpoint,
        deadline: Option<Instant>,
    ) -> std::io::Result<Client> {
        let (transport, writer): (Box<dyn Transport + Send>, Box<dyn Writer + Send>) =
            match endpoint {
                // stdout has no OS write timeout; write on a dedicated thread so deadlines work.
                Endpoint::Stdio => (
                    Box::new(StdioTransport::new()),
                    Box::new(ThreadWriter::new(Box::new(std::io::stdout()))),
                ),
                Endpoint::Socket(path) => socket_transport(path)?,
                Endpoint::Pipe(name) => pipe_transport_within(name, deadline)?,
            };
        Ok(Client {
            transport,
            writer,
            broken: None,
            session: None,
        })
    }

    /// The session id this client sends, if it has one.
    pub fn session(&self) -> Option<u64> {
        self.session
    }

    /// Set the incremental-search session id (use a fresh id or `None` for a new result window).
    pub fn set_session(&mut self, id: Option<u64>) {
        self.session = id;
    }

    /// Send a request and read responses until the terminator (`warning` is non-terminal).
    pub fn request(&mut self, req: &Request) -> std::io::Result<Vec<Response>> {
        self.request_within(req, READ_TIMEOUT)
    }

    /// Like [`Self::request`], with one shared deadline covering write and full response.
    pub fn request_within(
        &mut self,
        req: &Request,
        window: Duration,
    ) -> std::io::Result<Vec<Response>> {
        if let Some(spent) = &self.broken {
            return Err(spent.refusal());
        }
        // Single deadline shared by write and read so total wait never exceeds `window`.
        let deadline = Instant::now() + window;
        let mut line = String::new();
        req.to_json_into(&mut line);
        line.push('\n');
        self.write_question(line.as_bytes(), deadline)?;

        let mut out = Vec::new();
        loop {
            let Some(raw) = self.read_line(deadline)? else {
                // EOF before any frame means the daemon is gone (ConnectionAborted);
                // mid-stream EOF means it responded and died (UnexpectedEof).
                return Err(if out.is_empty() {
                    std::io::Error::new(
                        std::io::ErrorKind::ConnectionAborted,
                        "the daemon closed the connection before the answer",
                    )
                } else {
                    std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "the daemon closed the connection in the middle of the answer",
                    )
                });
            };
            let line = raw.trim_end_matches(['\r']);
            if line.trim().is_empty() {
                continue;
            }
            let resp = match Response::from_json_checked(line) {
                Ok(resp) => resp,
                Err(e) => {
                    // Remaining frames of this response are still in flight on the stream.
                    self.broken = Some(Spent::UnreadAnswer);
                    return Err(unreadable_line(e));
                }
            };
            let terminal = ends_the_answer(req, &resp);
            out.push(resp);
            if terminal {
                break;
            }
        }
        the_count_agrees(&out)?;
        Ok(out)
    }

    /// Write the request within `deadline`; a timeout poisons the connection (possible partial write).
    fn write_question(&mut self, bytes: &[u8], deadline: Instant) -> std::io::Result<()> {
        match self.writer.write_until(bytes, deadline) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                self.broken = Some(Spent::HalfQuestion);
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    /// Read one line without its trailing `\n`. Returns `Ok(None)` on clean EOF between responses.
    fn read_line(&mut self, deadline: Instant) -> std::io::Result<Option<String>> {
        let mut scanned = 0usize;
        loop {
            let pending = self.transport.pending();
            if let Some(rel) = pending[scanned..].iter().position(|&b| b == b'\n') {
                let at = scanned + rel;
                let line = pending[..at].to_vec();
                self.transport.consume(at + 1);
                return match String::from_utf8(line) {
                    Ok(line) => Ok(Some(line)),
                    Err(_) => {
                        // Trailing frames remain unread on the stream.
                        self.broken = Some(Spent::UnreadAnswer);
                        Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "the daemon sent a line that is not text",
                        ))
                    }
                };
            }
            scanned = pending.len();
            // Bound buffering against peers that never send `\n`.
            if scanned > MAX_LINE {
                self.broken = Some(Spent::UnreadAnswer);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("the daemon sent a line longer than {MAX_LINE} bytes"),
                ));
            }
            match self.transport.fill(deadline)? {
                Filled::Data => continue,
                Filled::Timeout => {
                    // Request went out whole; a late reply would collide with the next call.
                    self.broken = Some(Spent::LateAnswer);
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "the daemon did not answer in time",
                    ));
                }
                Filled::Eof => {
                    if self.transport.pending().is_empty() {
                        return Ok(None);
                    }
                    // Transports map platform peer-gone errnos (ECONNRESET/EINVAL) to Eof; normalize here.
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "the daemon closed the connection in the middle of the answer",
                    ));
                }
            }
        }
    }

    /// Query the retrieval server and return raw `rgy.result.v1` JSON (`error` frames become `Err(Other)`).
    pub fn retrieve(&mut self, q: &str, mode: &str, limit: usize) -> std::io::Result<String> {
        self.retrieve_within(q, mode, limit, READ_TIMEOUT)
    }

    /// The same, with the window the caller asks for.
    pub fn retrieve_within(
        &mut self,
        q: &str,
        mode: &str,
        limit: usize,
        window: Duration,
    ) -> std::io::Result<String> {
        if let Some(spent) = &self.broken {
            return Err(spent.refusal());
        }
        let deadline = Instant::now() + window;
        let mut line = Request::Retrieve {
            q: q.to_string(),
            mode: mode.to_string(),
            limit,
        }
        .to_json();
        line.push('\n');
        self.write_question(line.as_bytes(), deadline)?;
        let raw = self.read_line(deadline)?.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "the retrieval server closed the connection without answering",
            )
        })?;
        // Preserve the server's error message verbatim.
        if let Some(Response::Error { message }) = Response::from_json(raw.trim()) {
            return Err(std::io::Error::other(message));
        }
        Ok(raw)
    }

    /// Search the name index.
    pub fn search(&mut self, q: &str, limit: usize) -> std::io::Result<SearchOutcome> {
        self.search_within(q, limit, READ_TIMEOUT)
    }

    /// Like [`Self::search`], with a caller-supplied deadline.
    pub fn search_within(
        &mut self,
        q: &str,
        limit: usize,
        window: Duration,
    ) -> std::io::Result<SearchOutcome> {
        self.search_inner(q, limit, window, false)
    }

    /// Name search requesting `first_phase: true`; older daemons ignore `phases` and answer one-phase.
    pub fn search_phased(&mut self, q: &str, limit: usize) -> std::io::Result<SearchOutcome> {
        self.search_phased_within(q, limit, READ_TIMEOUT)
    }

    /// Like [`Self::search_phased`], with a caller-supplied deadline.
    pub fn search_phased_within(
        &mut self,
        q: &str,
        limit: usize,
        window: Duration,
    ) -> std::io::Result<SearchOutcome> {
        self.search_inner(q, limit, window, true)
    }

    fn search_inner(
        &mut self,
        q: &str,
        limit: usize,
        window: Duration,
        phases: bool,
    ) -> std::io::Result<SearchOutcome> {
        let session = self.session;
        let req = Request::Search {
            q: q.to_string(),
            limit,
            session,
            phases,
        };
        let responses = self.request_within(&req, window)?;
        let mut out = SearchOutcome::default();
        // AND flags across frames so one partial or non-phased frame governs the outcome.
        let mut whole = true;
        let mut phased = true;
        for r in responses {
            match r {
                Response::Hits {
                    hits,
                    took_us,
                    complete,
                    first_phase,
                    session,
                } => {
                    // Accumulate across multiple frames (checked against `done.count`).
                    out.hits.extend(hits);
                    out.took_us = took_us;
                    whole &= complete;
                    out.complete = whole;
                    phased &= first_phase;
                    out.first_phase = phased;
                    // Keep the existing session when the daemon omits `session`.
                    if let Some(id) = session {
                        self.session = Some(id);
                    }
                    out.session = session;
                }
                Response::Warning { message } => out.warnings.push(message),
                Response::Error { message } => return Err(std::io::Error::other(message)),
                _ => {}
            }
        }
        Ok(out)
    }

    /// Query daemon status (entry count, journal watermark, catch-up mode, feed, pack store, pid/uptime).
    pub fn status(&mut self) -> std::io::Result<DaemonStatus> {
        self.status_within(READ_TIMEOUT)
    }

    /// Like [`Self::status`], with a caller-supplied deadline.
    pub fn status_within(&mut self, window: Duration) -> std::io::Result<DaemonStatus> {
        let responses = self.request_within(&Request::Status, window)?;
        for r in responses {
            if let Response::Status {
                docs,
                event_id,
                catch_up,
                tv,
                feed,
                pid,
                uptime_s,
            } = r
            {
                return Ok(DaemonStatus {
                    docs,
                    event_id,
                    catch_up,
                    tv,
                    feed,
                    pid,
                    uptime_s,
                });
            }
            if let Response::Error { message } = r {
                return Err(std::io::Error::other(message));
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the daemon answered the status with nothing that is a status",
        ))
    }

    /// Resolve a path via the daemon's lookup indexes.
    pub fn resolve(&mut self, path: &str) -> std::io::Result<Resolved> {
        self.resolve_within(path, READ_TIMEOUT)
    }

    /// The same, with the window the caller asks for.
    pub fn resolve_within(&mut self, path: &str, window: Duration) -> std::io::Result<Resolved> {
        let req = Request::Resolve {
            path: path.to_string(),
        };
        let responses = self.request_within(&req, window)?;
        for r in responses {
            match r {
                Response::Resolved {
                    path,
                    folder,
                    backend,
                } => {
                    return Ok(Resolved {
                        path,
                        folder,
                        backend,
                    });
                }
                Response::Error { message } => return Err(std::io::Error::other(message)),
                _ => {}
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the daemon answered the resolve with nothing that is a resolution",
        ))
    }

    /// Search the contents of the files.
    pub fn grep(&mut self, q: &str, limit: usize) -> std::io::Result<GrepOutcome> {
        self.grep_with_options(q, limit, false, false)
    }

    /// Search content across the whole tree with explicit multiline flags.
    pub fn grep_with_options(
        &mut self,
        q: &str,
        limit: usize,
        multiline: bool,
        dot_all: bool,
    ) -> std::io::Result<GrepOutcome> {
        let multiline = multiline || dot_all;
        let req = Request::Grep {
            q: q.to_string(),
            limit,
            multiline,
            dot_all,
        };
        let responses = self.request_within(&req, READ_TIMEOUT)?;
        Self::grep_outcome(responses)
    }

    /// Whole-tree content grep with a caller-supplied deadline.
    pub fn grep_within(
        &mut self,
        q: &str,
        limit: usize,
        window: Duration,
    ) -> std::io::Result<GrepOutcome> {
        self.grep_within_options(q, limit, false, false, window)
    }

    /// Whole-tree content grep with custom deadline and multiline flags.
    pub fn grep_within_options(
        &mut self,
        q: &str,
        limit: usize,
        multiline: bool,
        dot_all: bool,
        window: Duration,
    ) -> std::io::Result<GrepOutcome> {
        let multiline = multiline || dot_all;
        let req = Request::Grep {
            q: q.to_string(),
            limit,
            multiline,
            dot_all,
        };
        let responses = self.request_within(&req, window)?;
        Self::grep_outcome(responses)
    }

    /// Search file contents restricted to `paths`.
    pub fn content(
        &mut self,
        q: &str,
        paths: &[String],
        limit: usize,
    ) -> std::io::Result<GrepOutcome> {
        self.content_with_options(q, paths, limit, false, false)
    }

    /// Search the contents of `paths` with explicit multiline flags.
    pub fn content_with_options(
        &mut self,
        q: &str,
        paths: &[String],
        limit: usize,
        multiline: bool,
        dot_all: bool,
    ) -> std::io::Result<GrepOutcome> {
        self.content_within_options(q, paths, limit, multiline, dot_all, READ_TIMEOUT)
    }

    /// Scoped content search with one deadline covering the full response.
    pub fn content_within(
        &mut self,
        q: &str,
        paths: &[String],
        limit: usize,
        window: Duration,
    ) -> std::io::Result<GrepOutcome> {
        self.content_within_options(q, paths, limit, false, false, window)
    }

    /// Scoped content search with custom deadline and multiline flags.
    pub fn content_within_options(
        &mut self,
        q: &str,
        paths: &[String],
        limit: usize,
        multiline: bool,
        dot_all: bool,
        window: Duration,
    ) -> std::io::Result<GrepOutcome> {
        // Content routes carry no session; files are read directly, not re-ranked.
        let multiline = multiline || dot_all;
        let req = Request::Content {
            q: q.to_string(),
            paths: paths.to_vec(),
            limit,
            multiline,
            dot_all,
        };
        let responses = self.request_within(&req, window)?;
        Self::grep_outcome(responses)
    }

    fn grep_outcome(responses: Vec<Response>) -> std::io::Result<GrepOutcome> {
        let mut out = GrepOutcome::default();
        // AND across frames so one partial frame marks the whole answer partial.
        let mut whole = true;
        for r in responses {
            match r {
                Response::GrepFiles {
                    files,
                    took_us,
                    complete,
                    skipped,
                    skips,
                } => {
                    // Accumulate across multiple frames (checked against `done.count`).
                    out.files.extend(files);
                    out.took_us = took_us;
                    whole &= complete;
                    out.complete = whole;
                    out.skipped += skipped;
                    out.skips.extend(skips);
                }
                Response::Warning { message } => out.warnings.push(message),
                Response::Error { message } => return Err(std::io::Error::other(message)),
                _ => {}
            }
        }
        Ok(out)
    }
}

/// Result of a name search.
#[derive(Debug, Clone, Default)]
pub struct SearchOutcome {
    pub hits: Vec<Hit>,
    pub took_us: u64,
    pub warnings: Vec<String>,
    /// False unless every returned `hits` frame reported `complete: true`.
    pub complete: bool,
    /// True for the names-only first phase of [`Client::search_phased`] (distinct from `complete`).
    pub first_phase: bool,
    /// Session id returned by the daemon, if any.
    pub session: Option<u64>,
}

impl SearchOutcome {
    /// Returns the limit-truncation message when `complete` is false.
    pub fn partial(&self) -> Option<String> {
        if self.complete {
            return None;
        }
        Some(ANSWER_STOPS_AT_THE_LIMIT.to_string())
    }
}

/// Result of a `resolve` request.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub path: String,
    pub folder: bool,
    /// `folder_backend` volume id (`0` when unnamed).
    pub backend: u32,
}

/// Result of a content search.
#[derive(Debug, Clone, Default)]
pub struct GrepOutcome {
    pub files: Vec<crate::GrepFile>,
    pub took_us: u64,
    pub warnings: Vec<String>,
    /// False unless every returned `grep-files` frame reported `complete: true`.
    pub complete: bool,
    /// Total skipped files (equals the sum of `skips` when reasons are present).
    pub skipped: usize,
    /// Per-reason skip counts.
    pub skips: Vec<crate::Skip>,
}

impl GrepOutcome {
    /// Returns a partial-answer message when `complete` is false.
    pub fn partial(&self) -> Option<String> {
        if self.complete {
            return None;
        }
        if self.skipped > 0 {
            Some(format!(
                "the daemon did not read {} file(s): the answer is partial",
                self.skipped
            ))
        } else {
            // No files were skipped; the caller's limit truncated the answer.
            Some(ANSWER_STOPS_AT_THE_LIMIT.to_string())
        }
    }

    /// Formats one human-readable message per entry in `skips`.
    pub fn skip_reasons(&self) -> Vec<String> {
        self.skips
            .iter()
            .map(|s| {
                let file = match &s.path {
                    Some(p) => format!(" (first: {p})"),
                    None => String::new(),
                };
                format!(
                    "the daemon did not read {} file(s): {}{file}",
                    s.count, s.reason
                )
            })
            .collect()
    }
}

/// Status reported by the daemon.
#[derive(Debug, Clone)]
pub struct DaemonStatus {
    /// Live index entry count (required on the wire).
    pub docs: usize,
    /// Journal watermark the index is current as of.
    pub event_id: u64,
    /// Whether the last restart replayed the journal or relisted the tree.
    pub catch_up: CatchUp,
    /// Whether the daemon has a pack store (`--tv-dir`).
    pub tv: bool,
    /// State of the live filesystem feed.
    pub feed: Feed,
    /// Daemon process id, if reported.
    pub pid: Option<u32>,
    /// Daemon uptime in seconds, if reported.
    pub uptime_s: Option<u64>,
}

/// True when `e` came from a daemon `{"op":"error"}` frame (`ErrorKind::Other`), not transport I/O.
pub fn is_the_daemon_saying_no(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::Other
}

fn ends_the_answer(req: &Request, resp: &Response) -> bool {
    match resp {
        Response::Done { .. } | Response::Error { .. } => true,
        Response::Status { .. } => matches!(req, Request::Status),
        Response::Resolved { .. } => matches!(req, Request::Resolve { .. }),
        Response::Hits { .. } | Response::GrepFiles { .. } | Response::Warning { .. } => false,
    }
}

/// Verifies `done.count` matches the total entries received across frames (if `done` is present).
fn the_count_agrees(responses: &[Response]) -> std::io::Result<()> {
    let Some(said) = responses.iter().find_map(|r| match r {
        Response::Done { count } => Some(*count),
        _ => None,
    }) else {
        return Ok(());
    };
    let arrived: usize = responses
        .iter()
        .map(|r| match r {
            Response::Hits { hits, .. } => hits.len(),
            Response::GrepFiles { files, .. } => files.len(),
            _ => 0,
        })
        .sum();
    if said == arrived {
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("the answer says it carries {said} entries and {arrived} arrived"),
    ))
}

fn unreadable_line(e: LineError) -> std::io::Error {
    let message = match e {
        LineError::NotJson => "the daemon sent a line this client cannot read",
        LineError::NotAnAnswer => "the daemon sent an answer this client does not know",
        LineError::TooDeep => "the daemon sent a line that nests too deep to read",
    };
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}

/// Reason a connection can no longer be reused.
enum Spent {
    HalfQuestion,
    LateAnswer,
    UnreadAnswer,
}

impl Spent {
    fn refusal(&self) -> std::io::Error {
        match self {
            Spent::HalfQuestion => std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the daemon did not take the question in time, and the connection cannot be used again",
            ),
            Spent::LateAnswer => std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the daemon did not answer in time, and the connection cannot be used again",
            ),
            Spent::UnreadAnswer => std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the daemon's answer could not be read, and the connection cannot be used again",
            ),
        }
    }
}

// --- the transports --------------------------------------------------------

enum Filled {
    Data,
    Timeout,
    Eof,
}

/// Deadline-bounded byte reader backing [`Client`].
trait Transport: Send {
    fn fill(&mut self, deadline: Instant) -> std::io::Result<Filled>;
    fn pending(&self) -> &[u8];
    fn consume(&mut self, n: usize);
}

#[derive(Default)]
struct Pending {
    buf: Vec<u8>,
    start: usize,
}

impl Pending {
    fn bytes(&self) -> &[u8] {
        &self.buf[self.start..]
    }

    fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    fn consume(&mut self, n: usize) {
        self.start += n;
        if self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        } else if self.start >= 64 * 1024 {
            // Compact once the consumed prefix reaches 64 KiB.
            self.buf.drain(..self.start);
            self.start = 0;
        }
    }
}

/// Unix domain socket transport using per-call read timeouts.
#[cfg(unix)]
struct SocketTransport {
    stream: std::os::unix::net::UnixStream,
    pending: Pending,
}

/// `EINVAL` (22 on Linux, macOS, and BSDs), returned by macOS on disconnected sockets.
#[cfg(unix)]
const EINVAL: i32 = 22;

/// True on macOS `EINVAL` from `setsockopt` or `read` on a disconnected socket.
#[cfg(unix)]
fn the_peer_is_gone(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::InvalidInput && e.raw_os_error() == Some(EINVAL)
}

/// True on `EPIPE` or macOS dead-socket `EINVAL`.
#[cfg(unix)]
fn the_connection_is_closed(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::BrokenPipe || the_peer_is_gone(e)
}

/// Retry `EINTR` (e.g., `SIGCHLD`) while time remains; measured failing without retry on CachyOS.
#[cfg(unix)]
fn interrupted_with_time_left(kind: std::io::ErrorKind, now: Instant, deadline: Instant) -> bool {
    kind == std::io::ErrorKind::Interrupted && now < deadline
}

/// Remaining window, floored at 1 ms because a zero socket timeout waits forever.
/// Recomputed per syscall since socket timeouts apply per call, not across retries.
#[cfg(unix)]
fn window_left(now: Instant, deadline: Instant) -> Option<Duration> {
    if now >= deadline {
        return None;
    }
    Some((deadline - now).max(Duration::from_millis(1)))
}

#[cfg(unix)]
impl SocketTransport {
    fn new(stream: std::os::unix::net::UnixStream) -> SocketTransport {
        SocketTransport {
            stream,
            pending: Pending::default(),
        }
    }
}

#[cfg(unix)]
impl Transport for SocketTransport {
    fn fill(&mut self, deadline: Instant) -> std::io::Result<Filled> {
        let mut chunk = [0u8; CHUNK];
        // macOS returns EINVAL from setsockopt on a dead peer; keep reading to drain buffered bytes or hit EOF.
        loop {
            let Some(left) = window_left(Instant::now(), deadline) else {
                return Ok(Filled::Timeout);
            };
            match self.stream.set_read_timeout(Some(left)) {
                Ok(()) => {}
                Err(e) if the_peer_is_gone(&e) => {}
                Err(e) => return Err(e),
            }
            match self.stream.read(&mut chunk) {
                Ok(0) => return Ok(Filled::Eof),
                Ok(n) => {
                    self.pending.push(&chunk[..n]);
                    return Ok(Filled::Data);
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    return Ok(Filled::Timeout);
                }
                // Map peer-gone errnos (Linux ECONNRESET, macOS EINVAL) to Eof for uniform handling.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {
                    return Ok(Filled::Eof);
                }
                Err(e) if the_peer_is_gone(&e) => return Ok(Filled::Eof),
                // Retry EINTR (e.g., SIGCHLD) with the remaining window; measured failing on CachyOS.
                Err(e) if interrupted_with_time_left(e.kind(), Instant::now(), deadline) => {
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    return Ok(Filled::Timeout);
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn pending(&self) -> &[u8] {
        self.pending.bytes()
    }

    fn consume(&mut self, n: usize) {
        self.pending.consume(n)
    }
}

#[cfg(unix)]
fn socket_transport(
    path: &std::path::Path,
) -> std::io::Result<(Box<dyn Transport + Send>, Box<dyn Writer + Send>)> {
    // Shorten paths exceeding `sun_path` (104 B macOS, 108 B Linux) to match the daemon.
    let path = crate::endpoint::socket_path(path)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;
    let stream = std::os::unix::net::UnixStream::connect(&path)?;
    let write = stream.try_clone()?;
    Ok((
        Box::new(SocketTransport::new(stream)),
        Box::new(SocketWriter::new(write)),
    ))
}

#[cfg(not(unix))]
fn socket_transport(
    path: &std::path::Path,
) -> std::io::Result<(Box<dyn Transport + Send>, Box<dyn Writer + Send>)> {
    let _ = path;
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "unix sockets are not available on this platform; use a named pipe",
    ))
}

/// Windows named pipe transport using OVERLAPPED I/O with wait + cancel timeouts.
///
/// Avoids `PeekNamedPipe` polling (2026-11-27, 7950X3D release, 200 reqs: 5.5/5.7 ms
/// median/p90 -> 0.17–0.19/0.25–0.30 ms) and avoids a blocking reader thread because
/// synchronous pipe handles serialize reads and writes across duplicates.
#[cfg(windows)]
struct PipeTransport {
    io: PipeIo,
    pending: Pending,
    /// Fixed buffer written to by pending `ReadFile` calls; never reallocated.
    buf: Vec<u8>,
}

#[cfg(windows)]
impl PipeTransport {
    fn new(file: std::fs::File) -> std::io::Result<PipeTransport> {
        Ok(PipeTransport {
            io: PipeIo::new(file)?,
            pending: Pending::default(),
            buf: vec![0u8; CHUNK],
        })
    }
}

#[cfg(windows)]
impl Transport for PipeTransport {
    fn fill(&mut self, deadline: Instant) -> std::io::Result<Filled> {
        let PipeTransport { io, pending, buf } = self;
        let len = buf.len() as u32;
        let at = buf.as_mut_ptr();
        // SAFETY: `buf` stays alive and unmoved until `until` completes or cancels the read; `op` belongs to `io`.
        let read = move |file: *mut core::ffi::c_void, op: *mut Overlapped| unsafe {
            ReadFile(file, at, len, core::ptr::null_mut(), op)
        };
        match io.until(deadline, read) {
            Err(e) if the_pipe_ended(&e) => Ok(Filled::Eof),
            Err(e) => Err(e),
            Ok(Some(0)) => Ok(Filled::Eof),
            Ok(Some(n)) => {
                pending.push(&buf[..n]);
                Ok(Filled::Data)
            }
            Ok(None) => Ok(Filled::Timeout),
        }
    }

    fn pending(&self) -> &[u8] {
        self.pending.bytes()
    }

    fn consume(&mut self, n: usize) {
        self.pending.consume(n)
    }
}

/// Overlapped named-pipe writer (no background thread needed).
#[cfg(windows)]
struct PipeWriter {
    io: PipeIo,
}

#[cfg(windows)]
impl PipeWriter {
    fn new(file: std::fs::File) -> std::io::Result<PipeWriter> {
        Ok(PipeWriter {
            io: PipeIo::new(file)?,
        })
    }
}

#[cfg(windows)]
impl Writer for PipeWriter {
    fn write_until(&mut self, bytes: &[u8], deadline: Instant) -> std::io::Result<()> {
        let mut sent = 0;
        while sent < bytes.len() {
            if Instant::now() >= deadline {
                return Err(write_timeout());
            }
            let piece = &bytes[sent..];
            let len = piece.len().min(u32::MAX as usize) as u32;
            let at = piece.as_ptr();
            // SAFETY: `bytes` outlives the call and `until` completes or cancels the write before returning.
            let write = move |file: *mut core::ffi::c_void, op: *mut Overlapped| unsafe {
                WriteFile(file, at, len, core::ptr::null_mut(), op)
            };
            match self.io.until(deadline, write) {
                Ok(None) => return Err(write_timeout()),
                Ok(Some(0)) => return Err(closed_connection()),
                Ok(Some(n)) => sent += n,
                Err(e) if the_pipe_ended(&e) => return Err(closed_connection()),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// True for pipe-disconnect OS errors.
#[cfg(windows)]
fn the_pipe_ended(e: &std::io::Error) -> bool {
    const ERROR_BROKEN_PIPE: i32 = 109;
    const ERROR_NO_DATA: i32 = 232;
    const ERROR_PIPE_NOT_CONNECTED: i32 = 233;
    matches!(
        e.raw_os_error(),
        Some(ERROR_BROKEN_PIPE) | Some(ERROR_NO_DATA) | Some(ERROR_PIPE_NOT_CONNECTED)
    )
}

/// Single in-flight OVERLAPPED handle and event; read and write halves each own one.
#[cfg(windows)]
struct PipeIo {
    file: std::fs::File,
    event: std::os::windows::io::OwnedHandle,
    op: Overlapped,
}

#[cfg(windows)]
impl PipeIo {
    fn new(file: std::fs::File) -> std::io::Result<PipeIo> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        // SAFETY: unnamed event with default attributes, owned by `OwnedHandle`.
        let event = unsafe { CreateEventW(core::ptr::null_mut(), 0, 0, core::ptr::null()) };
        if event.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: freshly created handle with exclusive ownership.
        let event = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(event) };
        let mut op = Overlapped::zeroed();
        op.event = event.as_raw_handle();
        Ok(PipeIo { file, event, op })
    }

    /// Issue one overlapped op and wait until `deadline`. Returns `Ok(None)` only after cancellation completes.
    fn until(
        &mut self,
        deadline: Instant,
        issue: impl FnOnce(*mut core::ffi::c_void, *mut Overlapped) -> i32,
    ) -> std::io::Result<Option<usize>> {
        use std::os::windows::io::AsRawHandle;
        const ERROR_IO_PENDING: i32 = 997;
        const WAIT_OBJECT_0: u32 = 0;
        // Clear any signal left by a prior synchronous completion.
        // SAFETY: handle remains open for `self`'s lifetime.
        unsafe { ResetEvent(self.event.as_raw_handle()) };
        // Reset kernel status fields before reusing OVERLAPPED.
        self.op.internal = 0;
        self.op.internal_high = 0;
        let file = self.file.as_raw_handle();
        // SAFETY: caller ensures buffers outlive the wait below.
        let ok = issue(file, &mut self.op);
        if ok == 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(ERROR_IO_PENDING) {
                return Err(e);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let millis = u32::try_from(left.as_millis()).unwrap_or(u32::MAX - 1);
            // SAFETY: handle remains open for `self`'s lifetime.
            let waited = unsafe { WaitForSingleObject(self.event.as_raw_handle(), millis) };
            if waited != WAIT_OBJECT_0 {
                // Deadline expired or wait failed; cancel and wait for completion.
                // SAFETY: `self.op` is the in-flight op issued above.
                unsafe { CancelIoEx(file, &mut self.op) };
                return Ok(finished(file, &mut self.op)?.map(|n| n as usize));
            }
        }
        // SAFETY: `self.op` was issued above and signalled complete.
        Ok(Some(finished(file, &mut self.op)?.unwrap_or(0) as usize))
    }
}

/// Wait for a completed or cancelled op; returns `Ok(None)` on `ERROR_OPERATION_ABORTED`.
#[cfg(windows)]
fn finished(file: *mut core::ffi::c_void, op: *mut Overlapped) -> std::io::Result<Option<u32>> {
    const ERROR_OPERATION_ABORTED: i32 = 995;
    let mut n = 0u32;
    // SAFETY: `op` was issued on `file`; `wait = 1` blocks until completion/cancellation finishes.
    if unsafe { GetOverlappedResult(file, op, &mut n, 1) } != 0 {
        return Ok(Some(n));
    }
    let e = std::io::Error::last_os_error();
    if e.raw_os_error() == Some(ERROR_OPERATION_ABORTED) {
        return Ok(None);
    }
    Err(e)
}

/// Win32 `OVERLAPPED` layout.
#[cfg(windows)]
#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: *mut core::ffi::c_void,
}

#[cfg(windows)]
impl Overlapped {
    fn zeroed() -> Overlapped {
        Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            event: core::ptr::null_mut(),
        }
    }
}

/// SAFETY: the kernel writes through `&mut self.op` only inside `PipeIo::until`, which holds `&mut self`.
#[cfg(windows)]
unsafe impl Send for Overlapped {}

// Match Win32 OVERLAPPED size (32 B on 64-bit, 20 B on 32-bit).
#[cfg(windows)]
const _: () = {
    let want = if core::mem::size_of::<usize>() == 8 {
        32
    } else {
        20
    };
    assert!(core::mem::size_of::<Overlapped>() == want);
};

#[cfg(windows)]
unsafe extern "system" {
    fn CreateEventW(
        attributes: *mut core::ffi::c_void,
        manual_reset: i32,
        initial: i32,
        name: *const u16,
    ) -> *mut core::ffi::c_void;
    fn ResetEvent(event: *mut core::ffi::c_void) -> i32;
    fn WaitForSingleObject(handle: *mut core::ffi::c_void, millis: u32) -> u32;
    fn CancelIoEx(file: *mut core::ffi::c_void, overlapped: *mut Overlapped) -> i32;
    fn GetOverlappedResult(
        file: *mut core::ffi::c_void,
        overlapped: *mut Overlapped,
        bytes: *mut u32,
        wait: i32,
    ) -> i32;
    fn ReadFile(
        file: *mut core::ffi::c_void,
        buffer: *mut u8,
        len: u32,
        read: *mut u32,
        overlapped: *mut Overlapped,
    ) -> i32;
    fn WriteFile(
        file: *mut core::ffi::c_void,
        buffer: *const u8,
        len: u32,
        written: *mut u32,
        overlapped: *mut Overlapped,
    ) -> i32;
}

/// Open an overlapped named pipe pair bounded by `deadline`.
#[cfg(windows)]
fn pipe_transport_within(
    name: &str,
    deadline: Option<Instant>,
) -> std::io::Result<(Box<dyn Transport + Send>, Box<dyn Writer + Send>)> {
    let file = open_pipe_within(name, deadline)?;
    let write = file.try_clone()?;
    Ok((
        Box::new(PipeTransport::new(file)?),
        Box::new(PipeWriter::new(write)?),
    ))
}

#[cfg(not(windows))]
fn pipe_transport_within(
    name: &str,
    _deadline: Option<Instant>,
) -> std::io::Result<(Box<dyn Transport + Send>, Box<dyn Writer + Send>)> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!("named pipes are not available on this platform: {name}"),
    ))
}

/// Reader-thread transport for stdin, which lacks OS read timeouts.
struct StdioTransport {
    rx: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    pending: Pending,
}

impl StdioTransport {
    fn new() -> StdioTransport {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin();
            let mut chunk = vec![0u8; CHUNK];
            loop {
                match stdin.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(Ok(chunk[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        break;
                    }
                }
            }
        });
        StdioTransport {
            rx,
            pending: Pending::default(),
        }
    }
}

impl Transport for StdioTransport {
    fn fill(&mut self, deadline: Instant) -> std::io::Result<Filled> {
        let left = deadline.saturating_duration_since(Instant::now());
        match self.rx.recv_timeout(left) {
            Ok(Ok(bytes)) => {
                self.pending.push(&bytes);
                Ok(Filled::Data)
            }
            Ok(Err(e)) => Err(e),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(Filled::Timeout),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(Filled::Eof),
        }
    }

    fn pending(&self) -> &[u8] {
        self.pending.bytes()
    }

    fn consume(&mut self, n: usize) {
        self.pending.consume(n)
    }
}

/// Open a named pipe with `FILE_FLAG_OVERLAPPED`, retrying `ERROR_PIPE_BUSY` until `deadline` (or 80×25 ms).
#[cfg(windows)]
fn open_pipe_within(name: &str, deadline: Option<Instant>) -> std::io::Result<std::fs::File> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const ERROR_PIPE_BUSY: i32 = 231;
    let path = format!(r"\\.\pipe\{name}");
    let mut attempts = 0;
    loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(&path)
        {
            Ok(f) => return Ok(f),
            Err(e) => {
                if e.raw_os_error() != Some(ERROR_PIPE_BUSY) {
                    return Err(e);
                }
                match deadline {
                    Some(deadline) => {
                        if Instant::now() >= deadline {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "the named pipe stayed busy until the window ran out",
                            ));
                        }
                    }
                    None => {
                        attempts += 1;
                        if attempts >= 80 {
                            return Err(e);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

// --- the write ----------------------------------------------------------------

/// Deadline-bounded request writer (`TimedOut` if the peer stops reading).
trait Writer: Send {
    fn write_until(&mut self, bytes: &[u8], deadline: Instant) -> std::io::Result<()>;
}

fn write_timeout() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "the daemon did not take the question in time",
    )
}

fn closed_connection() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::BrokenPipe,
        "the connection to the daemon is closed",
    )
}

/// Unix domain socket writer using per-call write timeouts.
#[cfg(unix)]
struct SocketWriter {
    stream: std::os::unix::net::UnixStream,
}

#[cfg(unix)]
impl SocketWriter {
    fn new(stream: std::os::unix::net::UnixStream) -> SocketWriter {
        SocketWriter { stream }
    }
}

#[cfg(unix)]
impl Writer for SocketWriter {
    fn write_until(&mut self, bytes: &[u8], deadline: Instant) -> std::io::Result<()> {
        // Recompute remaining window per write syscall (socket timeouts apply per call).
        let mut sent = 0;
        while sent < bytes.len() {
            let Some(left) = window_left(Instant::now(), deadline) else {
                return Err(write_timeout());
            };
            // macOS returns EINVAL from setsockopt on a dead peer; let write() report it.
            match self.stream.set_write_timeout(Some(left)) {
                Ok(()) => {}
                Err(e) if the_peer_is_gone(&e) => {}
                Err(e) => return Err(e),
            }
            match self.stream.write(&bytes[sent..]) {
                Ok(0) => return Err(closed_connection()),
                Ok(n) => sent += n,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    return Err(write_timeout());
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                // Normalize peer-gone errnos (EPIPE, macOS EINVAL) to BrokenPipe.
                Err(e) if the_connection_is_closed(&e) => return Err(closed_connection()),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// Dedicated writer thread for streams without OS write timeouts (stdout).
struct ThreadWriter {
    tx: Option<std::sync::mpsc::Sender<Vec<u8>>>,
    rx: std::sync::mpsc::Receiver<std::io::Result<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ThreadWriter {
    fn new(mut stream: Box<dyn Write + Send>) -> ThreadWriter {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let (word_tx, word_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
        let thread = std::thread::spawn(move || {
            while let Ok(bytes) = rx.recv() {
                let written = stream.write_all(&bytes).and_then(|()| stream.flush());
                let failed = written.is_err();
                // Send errors back too so the caller does not wait until its deadline.
                if word_tx.send(written).is_err() {
                    break;
                }
                if failed {
                    break;
                }
            }
        });
        ThreadWriter {
            tx: Some(tx),
            rx: word_rx,
            thread: Some(thread),
        }
    }

    /// Cancel any in-flight write and drop the channel so the worker exits.
    fn give_up(&mut self) {
        stop_the_write(self.thread.as_ref());
        self.tx = None;
    }
}

impl Writer for ThreadWriter {
    fn write_until(&mut self, bytes: &[u8], deadline: Instant) -> std::io::Result<()> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(write_timeout());
        }
        let Some(tx) = self.tx.as_ref() else {
            return Err(closed_connection());
        };
        if tx.send(bytes.to_vec()).is_err() {
            return Err(closed_connection());
        }
        match self.rx.recv_timeout(left) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(e),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                self.give_up();
                Err(write_timeout())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(closed_connection()),
        }
    }
}

impl Drop for ThreadWriter {
    fn drop(&mut self) {
        self.give_up();
    }
}

/// Cancel synchronous stdout I/O on the writer thread via `CancelSynchronousIo`.
#[cfg(windows)]
fn stop_the_write(thread: Option<&std::thread::JoinHandle<()>>) {
    use std::os::windows::io::AsRawHandle;
    unsafe extern "system" {
        fn CancelSynchronousIo(thread: *mut core::ffi::c_void) -> i32;
    }
    let Some(thread) = thread else {
        return;
    };
    // Returns false if the thread is not blocked in I/O; ignore.
    unsafe { CancelSynchronousIo(thread.as_raw_handle()) };
}

/// No-op: sockets time out natively and POSIX cannot cancel a blocked stdout write.
#[cfg(not(windows))]
fn stop_the_write(_thread: Option<&std::thread::JoinHandle<()>>) {}

/// Returns the default request timeout.
pub fn read_timeout() -> Duration {
    READ_TIMEOUT
}

#[cfg(test)]
mod tests {
    use super::*;

    // Tests the predicate directly: ignored SIGCHLD won't trigger EINTR on demand.
    #[cfg(unix)]
    #[test]
    fn an_interrupted_read_is_retried_only_while_there_is_time() {
        let now = Instant::now();
        let later = now + std::time::Duration::from_secs(1);
        assert!(
            interrupted_with_time_left(std::io::ErrorKind::Interrupted, now, later),
            "a signal with time left is a read to try again"
        );
        assert!(
            !interrupted_with_time_left(std::io::ErrorKind::Interrupted, later, later),
            "the window is the caller's: a signal does not extend it"
        );
        for kind in [
            std::io::ErrorKind::ConnectionReset,
            std::io::ErrorKind::WouldBlock,
            std::io::ErrorKind::TimedOut,
            std::io::ErrorKind::BrokenPipe,
        ] {
            assert!(
                !interrupted_with_time_left(kind, now, later),
                "{kind:?} is not an interruption"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_window_a_turn_is_given_is_what_is_left_of_it() {
        let start = Instant::now();
        let deadline = start + std::time::Duration::from_secs(1);
        assert_eq!(
            window_left(start, deadline),
            Some(std::time::Duration::from_secs(1)),
            "the first turn is given the window"
        );
        assert_eq!(
            window_left(deadline - std::time::Duration::from_millis(400), deadline),
            Some(std::time::Duration::from_millis(400)),
            "a later turn is given the rest of the window, not the whole of it again"
        );
        assert_eq!(
            window_left(deadline, deadline),
            None,
            "a window with nothing left is over, and the caller reads the timeout it knows"
        );
        assert_eq!(
            window_left(deadline + std::time::Duration::from_millis(1), deadline),
            None,
            "a window that passed while the caller was looking away is still over"
        );
        // Sub-millisecond remaining time floors at 1 ms (zero means wait forever on sockets).
        assert_eq!(
            window_left(deadline - std::time::Duration::from_micros(300), deadline),
            Some(std::time::Duration::from_millis(1))
        );
    }

    #[test]
    fn a_pipe_is_not_a_socket() {
        let e = Client::connect(&Endpoint::Socket("/tmp/rgy-test.sock".into())).err();
        if cfg!(unix) {
            assert!(e.is_some(), "a socket that is not there must not connect");
        } else {
            let e = e.expect("a socket on windows is unsupported");
            assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
        }
    }

    #[test]
    fn the_read_timeout_is_a_window_and_not_a_deadline() {
        assert!(read_timeout() >= Duration::from_secs(1));
    }

    const SHORT: Duration = Duration::from_millis(500);

    fn unique() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        format!(
            "rgy-proto-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )
    }

    enum Peer {
        #[cfg(unix)]
        Socket(std::os::unix::net::UnixStream),
        #[cfg(windows)]
        Pipe(std::fs::File),
    }

    impl Peer {
        fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
            match self {
                #[cfg(unix)]
                Peer::Socket(s) => s.write_all(bytes),
                #[cfg(windows)]
                Peer::Pipe(f) => f.write_all(bytes),
            }
        }

        // Drain the request line before answering/closing so the client does not hit EPIPE on write.
        fn read_request(&mut self) -> std::io::Result<()> {
            let mut byte = [0u8; 1];
            loop {
                let read = match self {
                    #[cfg(unix)]
                    Peer::Socket(s) => s.read(&mut byte)?,
                    #[cfg(windows)]
                    Peer::Pipe(f) => f.read(&mut byte)?,
                };
                if read == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "the client closed the connection before the request",
                    ));
                }
                if byte[0] == b'\n' {
                    return Ok(());
                }
            }
        }

        fn read_request_line(&mut self) -> std::io::Result<String> {
            let mut line: Vec<u8> = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                let read = match self {
                    #[cfg(unix)]
                    Peer::Socket(s) => s.read(&mut byte)?,
                    #[cfg(windows)]
                    Peer::Pipe(f) => f.read(&mut byte)?,
                };
                if read == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "the client closed the connection before the request",
                    ));
                }
                if byte[0] == b'\n' {
                    return Ok(String::from_utf8_lossy(&line).into_owned());
                }
                line.push(byte[0]);
            }
        }

        fn read_to_the_end(&mut self) -> bool {
            let mut chunk = [0u8; 4096];
            loop {
                let read = match self {
                    #[cfg(unix)]
                    Peer::Socket(s) => s.read(&mut chunk),
                    #[cfg(windows)]
                    Peer::Pipe(f) => f.read(&mut chunk),
                };
                match read {
                    Ok(0) => return true,
                    Ok(_) => continue,
                    Err(_) => return true,
                }
            }
        }
    }

    struct Server {
        endpoint: Endpoint,
        thread: std::thread::JoinHandle<()>,
    }

    impl Server {
        fn join(self) {
            let _ = self.thread.join();
        }
    }

    #[cfg(unix)]
    fn serve(script: impl FnOnce(Peer) + Send + 'static) -> Server {
        let path = std::env::temp_dir().join(format!("{}.sock", unique()));
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("the socket binds");
        let socket = path.clone();
        let thread = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                script(Peer::Socket(stream));
            }
            let _ = std::fs::remove_file(&socket);
        });
        Server {
            endpoint: Endpoint::Socket(path),
            thread,
        }
    }

    #[cfg(windows)]
    fn serve(script: impl FnOnce(Peer) + Send + 'static) -> Server {
        use std::os::windows::io::AsRawHandle;
        unsafe extern "system" {
            fn ConnectNamedPipe(
                pipe: *mut core::ffi::c_void,
                overlapped: *mut core::ffi::c_void,
            ) -> i32;
        }
        let name = unique();
        let file = create_pipe(&name);
        let thread = std::thread::spawn(move || {
            unsafe { ConnectNamedPipe(file.as_raw_handle(), core::ptr::null_mut()) };
            script(Peer::Pipe(file));
        });
        Server {
            endpoint: Endpoint::Pipe(name),
            thread,
        }
    }

    #[cfg(windows)]
    fn create_pipe(name: &str) -> std::fs::File {
        use std::os::windows::io::FromRawHandle;
        unsafe extern "system" {
            fn CreateNamedPipeW(
                name: *const u16,
                open_mode: u32,
                pipe_mode: u32,
                max_instances: u32,
                out_size: u32,
                in_size: u32,
                timeout: u32,
                sec: *mut core::ffi::c_void,
            ) -> *mut core::ffi::c_void;
        }
        const PIPE_ACCESS_DUPLEX: u32 = 0x3;
        const PIPE_TYPE_BYTE: u32 = 0x0;
        const PIPE_UNLIMITED_INSTANCES: u32 = 255;
        let path = format!(r"\\.\pipe\{name}");
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                core::ptr::null_mut(),
            )
        };
        assert!(!handle.is_null(), "the pipe instance was created");
        unsafe { std::fs::File::from_raw_handle(handle) }
    }

    fn says_nothing(peer: Peer) {
        let _peer = peer;
        std::thread::sleep(Duration::from_millis(1000));
    }

    fn never_reads(peer: Peer) {
        let _peer = peer;
        std::thread::sleep(Duration::from_millis(1000));
    }

    /// Exceeds OS socket/pipe buffer sizes so writes block.
    fn big_request() -> Request {
        Request::Search {
            q: "x".repeat(1024 * 1024),
            limit: 10,
            session: None,
            phases: false,
        }
    }

    #[test]
    fn the_answer_says_which_partial_it_is() {
        let whole = GrepOutcome {
            complete: true,
            skipped: 0,
            ..Default::default()
        };
        assert!(
            whole.partial().is_none(),
            "a whole answer says nothing about being whole"
        );

        let hole = GrepOutcome {
            complete: false,
            skipped: 3,
            ..Default::default()
        };
        let said = hole.partial().expect("an answer that is not whole says so");
        assert!(said.contains("3 file(s)"), "the count is the count: {said}");
        assert!(
            said.contains("partial"),
            "the answer is called partial: {said}"
        );

        let cut = GrepOutcome {
            complete: false,
            skipped: 0,
            ..Default::default()
        };
        let said = cut.partial().expect("an answer that is not whole says so");
        assert!(
            !said.contains("0 file(s)"),
            "the sentence names no files it did not read: {said}"
        );
        assert!(said.contains("limit"), "the limit is what cut it: {said}");
    }

    #[test]
    fn a_name_answer_says_the_same_words_the_content_answer_says() {
        let whole = SearchOutcome {
            complete: true,
            ..Default::default()
        };
        assert!(
            whole.partial().is_none(),
            "a whole answer says nothing about being whole"
        );

        let cut = SearchOutcome {
            complete: false,
            ..Default::default()
        };
        let said = cut.partial().expect("an answer that is not whole says so");
        assert!(said.contains("limit"), "the limit is what cut it: {said}");

        let content = GrepOutcome {
            complete: false,
            skipped: 0,
            ..Default::default()
        };
        assert_eq!(
            cut.partial(),
            content.partial(),
            "the two layers say the same thing about the same answer"
        );
    }

    #[test]
    fn a_search_reads_whether_the_answer_is_whole() {
        let server = serve(|mut peer: Peer| {
            let _ = peer.read_request();
            let _ = peer.send(
                b"{\"op\":\"hits\",\"hits\":[{\"path\":\"a\",\"score\":1}],\"took_us\":2,\"complete\":false}\n",
            );
            let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let out = client.search("a", 10).expect("the daemon answers");
        assert!(
            !out.complete,
            "the answer that was cut at the limit is not whole"
        );
        assert_eq!(
            out.partial().as_deref(),
            Some(ANSWER_STOPS_AT_THE_LIMIT),
            "the client says the words the content path says"
        );
        server.join();
    }

    #[test]
    fn a_phased_search_asks_for_the_mark_and_reads_it() {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let seen = std::sync::Arc::clone(&asked);
        let server = serve(move |mut peer: Peer| {
            *seen.lock().unwrap() = peer.read_request_line().expect("the question arrives");
            let _ = peer.send(
                b"{\"op\":\"hits\",\"hits\":[{\"path\":\"a\",\"score\":1}],\"took_us\":2,\"complete\":true,\"first_phase\":true}\n",
            );
            let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let out = client
            .search_phased_within("a", 10, Duration::from_secs(5))
            .expect("the daemon answers");
        assert!(out.first_phase, "the first phase is marked on the answer");
        assert!(out.complete, "the marker is not the limit flag");
        assert!(
            out.partial().is_none(),
            "a first phase that is not cut is still whole"
        );
        assert_eq!(out.hits.len(), 1);
        let line = asked.lock().unwrap().clone();
        assert!(
            line.contains(r#""op":"search""#) && line.contains(r#""phases":true"#),
            "the caller asked the daemon for the phases: {line}"
        );
        server.join();
    }

    #[test]
    fn a_daemon_that_does_not_phase_answers_with_one_phase() {
        let server = serve(|mut peer: Peer| {
            let _ = peer.read_request();
            let _ = peer.send(
                b"{\"op\":\"hits\",\"hits\":[{\"path\":\"a\",\"score\":1}],\"took_us\":2,\"complete\":true}\n",
            );
            let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let out = client
            .search_phased_within("a", 10, Duration::from_secs(5))
            .expect("the daemon answers");
        assert!(
            !out.first_phase,
            "a daemon that does not say is not a first phase"
        );
        assert!(out.complete, "and the answer is read as it always was");
        assert_eq!(out.hits.len(), 1);
        server.join();
    }

    #[test]
    fn the_client_keeps_the_session_the_answer_names() {
        let server = serve(|mut peer: Peer| {
            let first = peer.read_request_line().expect("the request is read");
            assert!(
                !first.contains("session"),
                "the first question carries no session: {first}"
            );
            let _ = peer.send(
                b"{\"op\":\"hits\",\"hits\":[{\"path\":\"a\",\"score\":1}],\"took_us\":2,\"complete\":true,\"session\":7}\n",
            );
            let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
            let second = peer.read_request_line().expect("the request is read");
            assert!(
                second.contains("\"session\":7"),
                "the second question carries the session: {second}"
            );
            let _ = peer.send(
                b"{\"op\":\"hits\",\"hits\":[{\"path\":\"a\",\"score\":1}],\"took_us\":2,\"complete\":true,\"session\":7}\n",
            );
            let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        assert_eq!(client.session(), None, "the client has no session yet");
        let out = client.search("a", 10).expect("the daemon answers");
        assert_eq!(out.session, Some(7), "the answer names the session");
        assert_eq!(client.session(), Some(7), "the client keeps it");
        let _ = client.search("ab", 10).expect("the daemon answers again");
        server.join();
    }

    #[test]
    fn a_daemon_that_does_not_name_the_session_leaves_the_client_alone() {
        let server = serve(|mut peer: Peer| {
            let _ = peer.read_request();
            let _ = peer.send(
                b"{\"op\":\"hits\",\"hits\":[{\"path\":\"a\",\"score\":1}],\"took_us\":2,\"complete\":true}\n",
            );
            let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        client.set_session(Some(3));
        let out = client.search("a", 10).expect("the daemon answers");
        assert_eq!(out.session, None, "the answer names no session");
        assert_eq!(client.session(), Some(3), "the client keeps its own");
        server.join();
    }

    #[test]
    fn a_daemon_that_names_a_session_which_is_not_one_leaves_the_client_alone() {
        let server = serve(|mut peer: Peer| {
            let _ = peer.read_request();
            let _ = peer.send(
                b"{\"op\":\"hits\",\"hits\":[{\"path\":\"a\",\"score\":1}],\"took_us\":2,\"complete\":true,\"session\":-1}\n",
            );
            let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        client.set_session(Some(3));
        let out = client.search("a", 10).expect("the daemon answers");
        assert_eq!(out.session, None, "the answer names no session");
        assert_eq!(client.session(), Some(3), "the client keeps its own");
        server.join();
    }

    #[test]
    fn the_count_and_the_reasons_are_the_same_number() {
        let server = serve(|mut peer: Peer| {
            let _ = peer.read_request();
            let _ = peer.send(
                b"{\"op\":\"grep-files\",\"files\":[],\"took_us\":3,\"complete\":false,\"skipped\":9,\"skips\":[{\"reason\":\"a cloud placeholder\",\"count\":2},{\"reason\":\"the search's budget ran out before it reached them\",\"count\":1}]}\n",
            );
            let _ = peer.send(b"{\"op\":\"done\",\"count\":0}\n");
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let outcome = client.grep("a", 10).expect("the daemon answers");
        assert_eq!(
            outcome.skipped, 3,
            "the count is the count the reasons make"
        );
        assert_eq!(
            outcome.skips.iter().map(|s| s.count).sum::<usize>(),
            outcome.skipped,
            "the reasons add up to the count"
        );
        let said = outcome.partial().expect("the answer is not whole");
        assert!(
            said.contains("3 file(s)"),
            "the sentence names the count: {said}"
        );
        server.join();
    }

    #[test]
    fn the_client_says_why_the_files_were_not_read() {
        let server = serve(|mut peer: Peer| {
            let _ = peer.read_request();
            let _ = peer.send(
                b"{\"op\":\"grep-files\",\"files\":[],\"took_us\":3,\"complete\":false,\"skipped\":3,\"skips\":[{\"reason\":\"a cloud placeholder\",\"count\":2,\"path\":\"C:/a.txt\"},{\"reason\":\"the search's budget ran out before it reached them\",\"count\":1}]}\n",
            );
            let _ = peer.send(b"{\"op\":\"done\",\"count\":0}\n");
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let out = client.grep("hello", 10).expect("the daemon answers");
        assert_eq!(out.skipped, 3, "the count is the count");
        assert_eq!(out.skips.len(), 2, "the reasons are the reasons");
        let said = out.skip_reasons();
        assert_eq!(said.len(), 2, "one sentence per reason: {said:?}");
        assert!(
            said[0].contains("a cloud placeholder") && said[0].contains("2 file(s)"),
            "the reason and the count: {said:?}"
        );
        assert!(
            said[0].contains("C:/a.txt"),
            "the file the daemon named: {said:?}"
        );
        assert!(
            said[1].contains("budget") && said[1].contains("1 file(s)"),
            "the reason and the count: {said:?}"
        );
        server.join();
    }

    #[test]
    fn the_daemons_own_refusal_is_told_apart_from_a_broken_pipe() {
        let server = serve(|mut peer: Peer| {
            let _ = peer.read_request();
            let _ =
                peer.send(b"{\"op\":\"error\",\"message\":\"the pattern `[` does not compile\"}\n");
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let err = client.grep("hello", 10).expect_err("the daemon said no");
        assert!(
            is_the_daemon_saying_no(&err),
            "the daemon's own words are the daemon's: {err}"
        );
        assert!(
            err.to_string().contains("does not compile"),
            "and the message is the daemon's: {err}"
        );
        server.join();

        let broken = std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the pipe closed");
        assert!(
            !is_the_daemon_saying_no(&broken),
            "a broken pipe is not a report: {broken}"
        );
    }

    #[test]
    fn a_resolve_asks_the_question_and_reads_the_answer() {
        let server = serve(|mut peer: Peer| {
            let request = peer.read_request_line().expect("the request is read");
            assert!(
                request.contains(r#""op":"resolve""#),
                "the question is a resolve: {request}"
            );
            let _ = peer.send(
                b"{\"op\":\"resolved\",\"path\":\"C:/a.txt\",\"folder\":false,\"backend\":3}\n",
            );
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let out = client.resolve("C:/a.txt").expect("the daemon answers");
        assert_eq!(out.path, "C:/a.txt", "the path is the path");
        assert!(!out.folder, "a file is not a folder");
        assert_eq!(out.backend, 3, "the volume is the volume");
        server.join();
    }

    fn hangs_up(peer: Peer) {
        let mut peer = peer;
        let _ = peer.read_request();
    }

    fn says_half(peer: Peer) {
        let mut peer = peer;
        let _ = peer.read_request();
        let _ = peer.send(br#"{"op":"hits","hits":[{"path":"a""#);
    }

    fn says_a_frame_and_hangs_up(peer: Peer) {
        let mut peer = peer;
        let _ = peer.read_request();
        let _ = peer.send(
            br#"{"op":"hits","hits":[{"path":"a","score":1}],"took_us":1,"complete":true}
"#,
        );
    }

    fn counts_wrong(peer: Peer) {
        let mut peer = peer;
        let _ = peer.read_request();
        let _ = peer.send(
            br#"{"op":"hits","hits":[{"path":"a","score":1}],"took_us":1,"complete":true}
{"op":"done","count":5}
"#,
        );
    }

    fn says_too_much(peer: Peer) {
        let mut peer = peer;
        let _ = peer.read_request();
        let chunk = vec![b'x'; CHUNK];
        for _ in 0..(MAX_LINE / CHUNK + 2) {
            if peer.send(&chunk).is_err() {
                break;
            }
        }
    }

    fn says_too_deep(peer: Peer) {
        let mut peer = peer;
        let _ = peer.read_request();
        let deep = format!("{}{}", "[".repeat(500), "]".repeat(500));
        let _ = peer.send(deep.as_bytes());
        let _ = peer.send(b"\n");
    }

    fn says_something_else(peer: Peer) {
        let mut peer = peer;
        let _ = peer.read_request();
        let _ = peer.send(b"{\"op\":\"rgx\",\"ready\":true}\n");
    }

    #[test]
    fn a_daemon_that_says_nothing_times_the_client_out() {
        let server = serve(says_nothing);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let started = Instant::now();
        let err = client
            .request_within(&Request::Status, SHORT)
            .expect_err("a silent daemon has no answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::TimedOut,
            "the wait ran out: {err}"
        );
        assert!(
            err.to_string().contains("did not answer in time"),
            "the reason says what happened: {err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the client waited for the window, not forever"
        );
        server.join();
    }

    #[test]
    fn a_search_with_the_callers_window_times_out_with_it() {
        let server = serve(says_nothing);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let started = Instant::now();
        let err = client
            .search_within("invoice", 10, SHORT)
            .expect_err("a silent daemon has no answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::TimedOut,
            "the wait ran out: {err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the client waited for the window, not forever"
        );
        server.join();
    }

    #[test]
    fn a_content_search_with_the_callers_window_times_out_with_it() {
        let server = serve(says_nothing);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let started = Instant::now();
        let err = client
            .grep_within("total", 10, SHORT)
            .expect_err("a silent daemon has no answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::TimedOut,
            "the wait ran out: {err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the client waited for the window, not forever"
        );
        server.join();
    }

    #[test]
    fn a_scoped_content_search_with_the_callers_window_times_out_with_it() {
        let server = serve(says_nothing);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let started = Instant::now();
        let err = client
            .content_within("total", &[String::from("/a/notes.txt")], 10, SHORT)
            .expect_err("a silent daemon has no answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::TimedOut,
            "the wait ran out: {err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the client waited for the window, not forever"
        );
        server.join();
    }

    #[test]
    fn a_status_with_the_callers_window_times_out_with_it() {
        let server = serve(says_nothing);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let started = Instant::now();
        let err = client
            .status_within(SHORT)
            .expect_err("a silent daemon has no status");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::TimedOut,
            "the wait ran out: {err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the client waited for the window, not forever"
        );
        server.join();
    }

    #[test]
    #[cfg(unix)]
    fn the_peer_is_gone_is_einval() {
        assert!(the_peer_is_gone(&std::io::Error::from_raw_os_error(EINVAL)));
        let broken = std::io::Error::from_raw_os_error(32);
        assert!(!the_peer_is_gone(&broken));
        assert!(the_connection_is_closed(&broken));
        assert!(!the_peer_is_gone(&std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not the platform's",
        )));
    }

    #[test]
    fn an_answer_cut_in_the_middle_is_an_error() {
        let server = serve(says_half);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let err = client
            .request_within(
                &Request::Search {
                    q: "a".into(),
                    limit: 10,
                    session: None,
                    phases: false,
                },
                SHORT,
            )
            .expect_err("half an answer is not an answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::UnexpectedEof,
            "the stream was cut: {err}"
        );
        assert!(
            err.to_string().contains("in the middle of the answer"),
            "the reason says what happened: {err}"
        );
        server.join();
    }

    #[test]
    fn a_daemon_that_stops_after_a_frame_is_not_a_daemon_that_is_gone() {
        let server = serve(says_a_frame_and_hangs_up);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let err = client
            .request_within(
                &Request::Search {
                    q: "a".into(),
                    limit: 10,
                    session: None,
                    phases: false,
                },
                SHORT,
            )
            .expect_err("half an answer is not an answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::UnexpectedEof,
            "the answer was cut: {err}"
        );
        assert!(
            err.to_string().contains("in the middle of the answer"),
            "the reason says what happened: {err}"
        );
        server.join();
    }

    #[test]
    fn a_count_that_does_not_match_the_entries_fails_the_answer() {
        let server = serve(counts_wrong);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let err = client
            .request_within(
                &Request::Search {
                    q: "a".into(),
                    limit: 10,
                    session: None,
                    phases: false,
                },
                SHORT,
            )
            .expect_err("a count that does not match is not an answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::InvalidData,
            "the answer lied about its size: {err}"
        );
        assert!(
            err.to_string().contains("carries 5 entries"),
            "the reason says what did not agree: {err}"
        );
        server.join();
    }

    #[test]
    fn a_daemon_that_hangs_up_is_a_daemon_that_is_gone() {
        let server = serve(hangs_up);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let err = client
            .request_within(&Request::Status, SHORT)
            .expect_err("there is no answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::ConnectionAborted,
            "the daemon hung up: {err}"
        );
        server.join();
    }

    #[test]
    fn a_line_that_never_ends_is_refused() {
        let server = serve(says_too_much);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        // Generous deadline so slow hosts hit the line cap rather than timing out.
        let err = client
            .request_within(&Request::Status, Duration::from_secs(120))
            .expect_err("a line that never ends is not an answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::InvalidData,
            "the line was refused: {err}"
        );
        assert!(
            err.to_string().contains("longer than"),
            "the reason says what happened: {err}"
        );
        // Drop client before join so the peer's write fails instead of blocking forever (seen on macOS).
        drop(client);
        server.join();
    }

    #[test]
    fn a_line_that_nests_too_deep_is_refused() {
        let server = serve(says_too_deep);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let err = client
            .request_within(&Request::Status, SHORT)
            .expect_err("a document too deep to read is not an answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::InvalidData,
            "the document was refused: {err}"
        );
        assert!(
            err.to_string().contains("nests too deep"),
            "the reason says what happened: {err}"
        );
        server.join();
    }

    #[test]
    fn an_answer_the_client_does_not_know_is_an_error() {
        let server = serve(says_something_else);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let err = client
            .request_within(&Request::Status, SHORT)
            .expect_err("an answer in another protocol is not an answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::InvalidData,
            "the answer was refused: {err}"
        );
        assert!(
            err.to_string().contains("does not know"),
            "the reason says what happened: {err}"
        );
        server.join();
    }

    #[test]
    fn the_daemons_own_answers_are_read() {
        let server = serve(|mut peer: Peer| {
            let _ = peer.read_request();
            let _ = peer
                .send(b"{\"op\":\"hits\",\"hits\":[{\"path\":\"a\",\"score\":1}],\"took_us\":2}\n");
            let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let out = client.search("a", 10).expect("the daemon answers");
        assert_eq!(out.hits.len(), 1);
        assert_eq!(out.hits[0].path, "a");
        server.join();
    }

    #[test]
    fn a_daemon_that_never_reads_times_the_write_out() {
        let server = serve(never_reads);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let started = Instant::now();
        let err = client
            .request_within(&big_request(), SHORT)
            .expect_err("a daemon that never reads has no answer");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::TimedOut,
            "the write ran out: {err}"
        );
        assert!(
            err.to_string().contains("did not take the question"),
            "the reason says what happened: {err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the client waited for the window, not forever"
        );
        drop(client);
        server.join();
    }

    #[test]
    fn a_client_that_timed_out_on_the_write_refuses_the_next_question() {
        let server = serve(never_reads);
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let err = client
            .request_within(&big_request(), SHORT)
            .expect_err("the write runs out");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::TimedOut,
            "the write ran out: {err}"
        );
        let started = Instant::now();
        let err = client
            .request_within(&Request::Status, SHORT)
            .expect_err("a spent connection is refused");
        assert!(
            started.elapsed() < SHORT / 2,
            "the client refused at once, not after a window: {started:?}"
        );
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::TimedOut,
            "the refusal is the same fact: {err}"
        );
        assert!(
            err.to_string().contains("cannot be used again"),
            "the reason says what happened: {err}"
        );
        drop(client);
        server.join();
    }

    #[test]
    fn a_client_that_timed_out_on_the_answer_refuses_the_next_question() {
        let server = serve(|mut peer: Peer| {
            let _ = peer.read_request();
            std::thread::sleep(Duration::from_millis(1500));
            let _ = peer.send(b"{\"op\":\"hits\",\"hits\":[],\"took_us\":1}\n");
            let _ = peer.send(b"{\"op\":\"done\",\"count\":0}\n");
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let err = client
            .request_within(&Request::Status, SHORT)
            .expect_err("the answer does not come in the window");
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::TimedOut,
            "the read ran out: {err}"
        );
        let started = Instant::now();
        let err = client
            .request_within(&Request::Status, SHORT)
            .expect_err("a spent connection is refused");
        assert!(
            started.elapsed() < SHORT / 2,
            "the client refused at once, not after a window: {started:?}"
        );
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::TimedOut,
            "the refusal is the same fact: {err}"
        );
        assert!(
            err.to_string().contains("cannot be used again"),
            "the reason says what happened: {err}"
        );
        drop(client);
        server.join();
    }

    #[test]
    fn a_write_that_gave_up_does_not_outlive_the_connection() {
        let (tx, rx) = std::sync::mpsc::channel();
        let server = serve(move |mut peer: Peer| {
            // Delay reading until after the client's write timeout expires.
            std::thread::sleep(Duration::from_millis(1500));
            let _ = tx.send(peer.read_to_the_end());
        });
        {
            let mut client = Client::connect(&server.endpoint).expect("the client connects");
            let err = client
                .request_within(&big_request(), SHORT)
                .expect_err("the write runs out");
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::TimedOut,
                "the write ran out: {err}"
            );
        }
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(ended) => {
                assert!(ended, "the connection ended with the client");
                server.join();
            }
            Err(_) => panic!("the daemon was still waiting: the write outlived the connection"),
        }
    }

    /// Verifies overlapped reads wake immediately rather than polling on a 5 ms timer (spin avoids sleep granularity).
    #[cfg(windows)]
    #[test]
    fn the_answer_wakes_the_client_and_not_the_next_look() {
        const HOLD: Duration = Duration::from_millis(2);
        const ROUNDS: usize = 20;
        // Kept local to avoid dead_code warnings on non-Windows targets.
        const STATUS: &[u8] = b"{\"op\":\"status\",\"docs\":1,\"event_id\":0,\"catch_up\":\"relisted\",\"tv\":false,\"feed\":\"live\"}\n";
        let (tx, rx) = std::sync::mpsc::channel();
        let server = serve(move |mut peer: Peer| {
            for _ in 0..ROUNDS {
                peer.read_request().expect("the question arrives");
                let until = Instant::now() + HOLD;
                while Instant::now() < until {
                    std::hint::spin_loop();
                }
                peer.send(STATUS).expect("the answer goes out");
            }
            let _ = tx.send(peer.read_to_the_end());
        });
        let mut client = Client::connect(&server.endpoint).expect("the client connects");
        let mut best = Duration::MAX;
        for _ in 0..ROUNDS {
            let started = Instant::now();
            client
                .request_within(&Request::Status, SHORT)
                .expect("the answer arrives");
            best = best.min(started.elapsed());
        }
        drop(client);
        assert!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap_or(false),
            "the read outlived the connection"
        );
        server.join();
        eprintln!("the best of {ROUNDS} round trips against a {HOLD:?} hold: {best:?}");
        assert!(
            best >= HOLD,
            "the client answered in {best:?}, before the daemon had held the answer for {HOLD:?}"
        );
        assert!(
            best < HOLD + Duration::from_millis(3),
            "the client waited for its next look and not for the answer: the best of \
             {ROUNDS} round trips was {best:?}, against a hold of {HOLD:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_read_that_gave_up_does_not_outlive_the_connection() {
        let (tx, rx) = std::sync::mpsc::channel();
        let server = serve(move |mut peer: Peer| {
            let _ = peer.read_request();
            let _ = tx.send(peer.read_to_the_end());
        });
        {
            let mut client = Client::connect(&server.endpoint).expect("the client connects");
            let err = client
                .request_within(&Request::Status, SHORT)
                .expect_err("a silent daemon has no answer");
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::TimedOut,
                "the wait ran out: {err}"
            );
        }
        assert!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap_or(false),
            "the daemon was still waiting: the read outlived the connection"
        );
        server.join();
    }

    #[cfg(windows)]
    #[test]
    fn a_pipe_the_client_refused_to_read_ends_with_the_client() {
        let (tx, rx) = std::sync::mpsc::channel();
        let server = serve(move |mut peer: Peer| {
            let _ = peer.read_request();
            let chunk = vec![b'x'; CHUNK];
            for _ in 0..(MAX_LINE / CHUNK + 4) {
                if peer.send(&chunk).is_err() {
                    break;
                }
            }
            let _ = tx.send(peer.read_to_the_end());
        });
        {
            let mut client = Client::connect(&server.endpoint).expect("the client connects");
            // Generous deadline so slow hosts hit the line cap rather than timing out.
            let err = client
                .request_within(&Request::Status, Duration::from_secs(120))
                .expect_err("a line with no end is refused");
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::InvalidData,
                "the line is refused: {err}"
            );
        }
        assert!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap_or(false),
            "the daemon was still waiting: the pipe outlived the client"
        );
        server.join();
    }

    /// Manual round-trip benchmark against a live daemon:
    /// `RGY_BENCH_PIPE=<name> cargo test --release -p rgy-proto --lib a_round_trip_against_a_live_daemon -- --ignored --nocapture`
    #[cfg(windows)]
    #[test]
    #[ignore = "an instrument: it needs a daemon listening on RGY_BENCH_PIPE"]
    fn a_round_trip_against_a_live_daemon() {
        let Some(name) = std::env::var_os("RGY_BENCH_PIPE") else {
            return;
        };
        let name = name.to_string_lossy().into_owned();
        let mut client = Client::connect(&Endpoint::Pipe(name)).expect("the client connects");
        const ROUNDS: usize = 200;
        let mut wall = Vec::with_capacity(ROUNDS);
        let mut took = Vec::with_capacity(ROUNDS);
        for _ in 0..ROUNDS {
            let started = Instant::now();
            let out = client.search("cargo.toml", 50).expect("the daemon answers");
            wall.push(started.elapsed().as_secs_f64() * 1e6);
            took.push(out.took_us as f64);
        }
        wall.sort_by(|a, b| a.total_cmp(b));
        took.sort_by(|a, b| a.total_cmp(b));
        let at = |v: &[f64], f: f64| v[((v.len() as f64 - 1.0) * f) as usize];
        eprintln!(
            "round trip, us: best {:.0} median {:.0} p90 {:.0} | the daemon's own search, us: best {:.0} median {:.0} p90 {:.0}",
            at(&wall, 0.0),
            at(&wall, 0.5),
            at(&wall, 0.9),
            at(&took, 0.0),
            at(&took, 0.5),
            at(&took, 0.9)
        );
    }
}
