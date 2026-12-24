// SPDX-License-Identifier: AGPL-3.0-only

//! Client for the `searchd` daemon and its local/`rgx` fallbacks.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rgy_launcher::source::FirstPhaseSink;
use rgy_launcher::tabs::Composed;
use rgy_launcher::text::{Lang, Text};
use rgy_launcher::{Answer, Layer, Source};
use rgy_proto::client::Client;
use rgy_proto::endpoint::Endpoint;

use crate::local::{self, Fallback, Local, LocalStatus, Phase, Prewarm, Warm};

/// Maximum number of paths passed from the name layer as the content scope.
const SCOPE_LIMIT: usize = 64;

/// Per-query timeout budget for interactive launchers (the client default is 30 s).
pub const LAUNCHER_WINDOW: Duration = Duration::from_secs(2);

/// Timeout for the one-time index status/count query on connect.
const COUNT_WINDOW: Duration = Duration::from_millis(250);

/// Status metadata for the last search answer, shared with the UI via `Rc<RefCell<_>>`.
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub warnings: Vec<String>,
    pub took_us: u64,
    pub layer: Option<Layer>,
    pub backend: Option<rgy_launcher::ContentBackend>,
    pub connected: bool,
    pub asked: bool,
    pub tv: bool,
    pub daemon_tv: bool,
    pub indexed: Option<usize>,
    pub pid: Option<u32>,
    pub uptime_s: Option<u64>,
    pub feed: Option<rgy_proto::Feed>,
    pub catch_up: Option<rgy_proto::CatchUp>,
    pub matches: usize,
    /// Active local fallback index status, or `None` when using the daemon.
    pub local: Option<LocalStatus>,
}

impl Status {
    /// True when the daemon was queried, is unreachable, and no local fallback is active.
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "freebsd")),
        allow(dead_code)
    )]
    pub fn daemon_missing(&self) -> bool {
        self.asked && !self.connected && self.local.is_none()
    }

    /// True once the local fallback index has produced an answer (including empty).
    pub fn local_answered(&self) -> bool {
        self.local.as_ref().is_some_and(|local| local.done)
    }
}

/// Daemon reachability state; only `Gone` warrants "no connection" or local fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Presence {
    Gone,
    Slow,
    Answered,
}

struct Failure {
    reason: String,
    presence: Presence,
}

impl Failure {
    fn of(reason: &str, e: &std::io::Error) -> Failure {
        Failure {
            reason: format!("{reason}: {e}"),
            presence: presence(e),
        }
    }

    fn gone(reason: String) -> Failure {
        Failure {
            reason,
            presence: Presence::Gone,
        }
    }

    /// Timeout means the daemon is busy/up, not gone.
    fn slow(reason: String) -> Failure {
        Failure {
            reason,
            presence: Presence::Slow,
        }
    }
}

/// Classifies an I/O error by daemon reachability.
fn presence(e: &std::io::Error) -> Presence {
    match e.kind() {
        std::io::ErrorKind::TimedOut => Presence::Slow,
        // Stale socket files from a dead daemon fail with ConnectionRefused.
        std::io::ErrorKind::BrokenPipe
        | std::io::ErrorKind::NotFound
        | std::io::ErrorKind::ConnectionRefused
        | std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::ConnectionAborted => Presence::Gone,
        _ => Presence::Answered,
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
impl DaemonSource {
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn rgx(&self) -> Option<&str> {
        self.rgx.as_deref()
    }

    pub fn snapshot(&self) -> Status {
        (*self.status.borrow()).clone()
    }
}

/// Result of a name-layer scope lookup for the content pass.
struct Scope {
    paths: Vec<String>,
    warnings: Vec<String>,
}

/// Search [`Source`] backed by `searchd`, with optional local and `rgx` fallbacks.
pub struct DaemonSource {
    client: Option<Client>,
    endpoint: Endpoint,
    session: Option<u64>,
    last: Answer,
    /// Scope from the last daemon name answer; used by the `rgx` fallback when disconnected.
    last_scope: Vec<String>,
    status: Rc<RefCell<Status>>,
    /// Fallback `rgx` binary for content searches.
    rgx: Option<String>,
    window: Duration,
    lang: Lang,
    fallback: Fallback,
    /// Lazily opened (or prewarmed) local fallback index, reused for this source's lifetime.
    local: Option<Local>,
    /// True only when the last failure proved the daemon unreachable (not slow or erroring).
    daemon_gone: bool,
    /// Callback for local index build phases; never called while the daemon answers.
    progress: Option<Box<dyn FnMut(Phase)>>,
    first_phase: Option<FirstPhaseSink>,
    /// Background prewarm task for the local fallback index; never set when strict.
    warm: Option<Prewarm>,
    warm_phase: Option<Phase>,
    pack_store: bool,
    /// Whether to query daemon status on connect; disabled for one-shot CLI to avoid poisoning the single connection if status arrives late.
    asks_the_count: bool,
    stars: Vec<String>,
}

/// Interval between daemon re-probes while waiting for a prewarmed local index.
const REPROBE_EVERY: Duration = Duration::from_millis(250);

/// Timeout per re-probe; only reachability matters.
const REPROBE_WINDOW: Duration = Duration::from_millis(100);

/// Returns true only when connecting fails with `Presence::Gone`.
fn daemon_is_gone(endpoint: &Endpoint, window: Duration) -> bool {
    match Client::connect_within(endpoint, Some(Instant::now() + window)) {
        Ok(_) => false,
        Err(e) => presence(&e) == Presence::Gone,
    }
}

impl DaemonSource {
    /// Creates a source using [`LAUNCHER_WINDOW`].
    pub fn new(endpoint: Endpoint, rgx: Option<String>, lang: Lang) -> DaemonSource {
        DaemonSource::with_window(endpoint, rgx, LAUNCHER_WINDOW, lang)
    }

    /// Creates a source with an explicit per-query timeout budget.
    pub fn with_window(
        endpoint: Endpoint,
        rgx: Option<String>,
        window: Duration,
        lang: Lang,
    ) -> DaemonSource {
        DaemonSource {
            client: None,
            endpoint,
            session: None,
            last: Answer::empty(),
            last_scope: Vec::new(),
            status: Rc::new(RefCell::new(Status::default())),
            rgx,
            window,
            lang,
            fallback: Fallback::Strict,
            local: None,
            daemon_gone: false,
            progress: None,
            first_phase: None,
            warm: None,
            warm_phase: None,
            pack_store: false,
            asks_the_count: true,
            stars: Vec::new(),
        }
    }

    /// Replaces the starred-path snapshot seen by subsequent content queries.
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "freebsd")),
        allow(dead_code)
    )]
    pub fn set_stars(&mut self, paths: Vec<String>) {
        self.stars = paths;
    }

    /// Disables the status query on connect (used by one-shot CLI so a late status reply cannot poison the single connection before the search runs).
    pub(crate) fn without_the_count(mut self) -> DaemonSource {
        self.asks_the_count = false;
        self
    }

    #[cfg(test)]
    pub(crate) fn asks_the_count(&self) -> bool {
        self.asks_the_count
    }

    /// Starts opening the local fallback index in the background when the default daemon is proven absent.
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "freebsd", test)),
        allow(dead_code)
    )]
    pub fn prewarm(&mut self) {
        let Fallback::Local(root) = &self.fallback else {
            return;
        };
        if self.warm.is_some() || self.local.is_some() {
            return;
        }
        let root = root.clone();
        let endpoint = self.endpoint.clone();
        let window = self.window;
        self.warm = Prewarm::start(
            move || Local::new(&root),
            move || daemon_is_gone(&endpoint, window),
        );
    }

    fn say(&mut self, phase: Phase) {
        if let Some(say) = self.progress.as_mut() {
            say(phase);
        }
    }

    /// Drains ready prewarm updates without blocking.
    fn poll_warm(&mut self) {
        while let Some(warm) = self.warm.as_ref() {
            match warm.next(Duration::ZERO) {
                Warm::Phase(phase) => self.note_warm_phase(phase),
                Warm::Ready(local) => self.adopt_warm(*local),
                Warm::Skipped => self.end_warm(),
                Warm::Pending => return,
            }
        }
    }

    /// Ignores `Phase::Searching` because it does not name build work.
    fn note_warm_phase(&mut self, phase: Phase) {
        if phase != Phase::Searching {
            self.warm_phase = Some(phase);
        }
    }

    fn end_warm(&mut self) {
        self.warm = None;
        self.warm_phase = None;
    }

    fn adopt_warm(&mut self, local: Local) {
        self.local = Some(local);
        self.end_warm();
    }

    /// Waits for the prewarm task while re-probing the daemon; returns `true` if the daemon became reachable in the meantime.
    fn await_warm(&mut self) -> bool {
        let mut waited = false;
        while let Some(warm) = self.warm.as_ref() {
            match warm.next(REPROBE_EVERY) {
                Warm::Phase(phase) => {
                    self.note_warm_phase(phase);
                    self.say(phase);
                }
                Warm::Ready(local) => self.adopt_warm(*local),
                Warm::Skipped => self.end_warm(),
                Warm::Pending => {
                    waited = true;
                    if !daemon_is_gone(&self.endpoint, REPROBE_WINDOW) {
                        return true;
                    }
                }
            }
        }
        waited && !daemon_is_gone(&self.endpoint, REPROBE_WINDOW)
    }

    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "freebsd", test)),
        allow(dead_code)
    )]
    pub fn set_progress(&mut self, progress: Option<Box<dyn FnMut(Phase)>>) {
        self.progress = progress;
    }

    /// Configures name-layer fallback; defaults to `Strict` so `--endpoint` never searches another tree.
    pub fn with_fallback(mut self, fallback: Fallback) -> DaemonSource {
        self.fallback = fallback;
        self
    }

    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "freebsd", test)),
        allow(dead_code)
    )]
    pub fn fallback(&self) -> &Fallback {
        &self.fallback
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn lang(&self) -> Lang {
        self.lang
    }

    pub fn window(&self) -> Duration {
        self.window
    }

    pub fn status(&self) -> Rc<RefCell<Status>> {
        Rc::clone(&self.status)
    }

    /// Explains why content search cannot run without a daemon (`rgx` needs a name scope).
    fn no_content_reason(&self) -> &'static str {
        let text = Text::for_lang(self.lang);
        if self.rgx.is_some() {
            text.rgx_needs_a_name_scope
        } else {
            text.content_needs_the_daemon
        }
    }

    /// Formats the missing-daemon message without promising a scoped `rgx` fallback.
    pub fn no_daemon_message(&self) -> String {
        rgy_launcher::text::fill(
            Text::for_lang(self.lang).no_daemon_in,
            &[&self.endpoint.describe(), self.no_content_reason()],
        )
    }

    /// Sets the session ID sent on subsequent requests.
    #[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
    pub fn set_session(&mut self, id: u64) {
        self.session = Some(id);
        if let Some(client) = self.client.as_mut() {
            client.set_session(Some(id));
        }
    }

    /// Connects within `self.window` and fetches daemon status.
    pub fn connect(&mut self) -> bool {
        let deadline = Instant::now() + self.window;
        let client = match Client::connect_within(&self.endpoint, Some(deadline)) {
            Ok(c) => c,
            Err(e) => return self.report_daemon_failure(&e),
        };
        self.client = Some(client);
        if let Some(client) = self.client.as_mut() {
            client.set_session(self.session);
        }
        let status = match self.client.as_mut() {
            Some(client) => client.status_within(self.window),
            None => return false,
        };
        match status {
            Ok(status) => {
                let mut st = self.status.borrow_mut();
                st.asked = true;
                st.connected = true;
                st.local = None;
                self.daemon_gone = false;
                self.pack_store = status.tv;
                st.daemon_tv = status.tv;
                st.indexed = Some(status.docs);
                st.pid = status.pid;
                st.uptime_s = status.uptime_s;
                st.feed = Some(status.feed);
                st.catch_up = Some(status.catch_up);
                st.warnings.clear();
                // Warn if the daemon is no longer watching the live tree.
                if let Some(why) = feed_warning(status.feed, self.lang) {
                    st.warnings.push(why);
                }
            }
            Err(e) => {
                // Drop the connection so a late reply cannot desync the next request.
                self.client = None;
                return self.report_daemon_failure(&e);
            }
        }
        true
    }

    /// Records a connect or status failure and returns whether the daemon is still reachable.
    fn report_daemon_failure(&mut self, e: &std::io::Error) -> bool {
        let presence = if e.kind() == std::io::ErrorKind::Unsupported {
            Presence::Gone
        } else {
            presence(e)
        };
        // Unsupported transport shows "no daemon" but does not trigger local fallback.
        self.daemon_gone =
            presence == Presence::Gone && e.kind() != std::io::ErrorKind::Unsupported;
        let mut st = self.status.borrow_mut();
        st.asked = true;
        st.connected = presence != Presence::Gone;
        let text = Text::for_lang(self.lang);
        st.warnings = vec![match presence {
            Presence::Gone => {
                format!("{}: {e}", rgy_launcher::text::no_daemon(self.lang))
            }
            Presence::Slow => text.daemon_slow.replace("{e}", &e.to_string()),
            Presence::Answered => text.daemon_bad.replace("{e}", &e.to_string()),
        }];
        presence != Presence::Gone
    }

    /// Probes the daemon and returns the status warnings to display.
    pub fn ask_the_daemon(&mut self) -> Vec<String> {
        if self.connect() {
            self.status.borrow().warnings.clone()
        } else if self.may_fall_back().is_some() {
            // Preserve warnings from the last local answer (index 0 is replaced by the notice).
            let kept: Vec<String> = {
                let st = self.status.borrow();
                if st.local.is_some() {
                    st.warnings.iter().skip(1).cloned().collect()
                } else {
                    Vec::new()
                }
            };
            let mut said: Vec<String> = self.announce_local(kept.clone()).into_iter().collect();
            said.extend(kept);
            said
        } else {
            vec![self.no_daemon_message()]
        }
    }

    /// Returns the local fallback root only when allowed and the daemon is proven gone.
    fn may_fall_back(&self) -> Option<std::path::PathBuf> {
        match &self.fallback {
            Fallback::Local(root) if self.daemon_gone => Some(root.clone()),
            _ => None,
        }
    }

    /// Publishes the local fallback notice (plus `extra` warnings) into `status`.
    fn announce_local(&mut self, extra: Vec<String>) -> Option<String> {
        let root = self.may_fall_back()?;
        self.poll_warm();
        let warming = self.warm.is_some();
        let phase = self.warm_phase;
        let local = self.local.get_or_insert_with(|| Local::new(&root));
        let mut shown = local.status(self.lang);
        if warming && !shown.done {
            // Reflect the active background prewarm phase instead of promising a future scan.
            let text = Text::for_lang(self.lang);
            shown.snapshot = match phase {
                Some(Phase::Preparing) => text.local_warm_preparing,
                Some(Phase::Building | Phase::Searching) => text.local_warm_building,
                None => text.local_warm_starting,
            }
            .to_string();
        }
        let sentence = local::sentence(&self.endpoint.describe(), &shown, self.lang);
        let mut st = self.status.borrow_mut();
        st.asked = true;
        st.connected = false;
        st.indexed = shown.entries;
        let mut warnings = vec![sentence.clone()];
        warnings.extend(extra);
        st.warnings = warnings;
        st.local = Some(shown);
        Some(sentence)
    }

    /// Answers a name query from the local index without touching `last_scope`.
    fn local_names(&mut self, query: &str, limit: usize) -> Answer {
        let Some(root) = self.may_fall_back() else {
            return Answer::empty();
        };
        let asked = !query.trim().is_empty();
        // Loop instead of recursing into search_names while waiting on the finite prewarm task.
        if asked {
            self.poll_warm();
            while self.warm.is_some() {
                if let Some(phase) = self.warm_phase {
                    self.say(phase);
                }
                if !self.await_warm() {
                    break;
                }
                // Daemon reappeared: prefer it over the local index.
                if let Some(answer) = self.names_from_daemon(query, limit) {
                    return answer;
                }
                if !self.daemon_gone {
                    // Daemon is reachable (slow/erroring); do not fall back.
                    return Answer::empty();
                }
            }
        }
        let ready = {
            let local = self.local.get_or_insert_with(|| Local::new(&root));
            let progress = &mut self.progress;
            asked
                && local.ensure_with(&mut |phase| {
                    if let Some(say) = progress.as_mut() {
                        say(phase);
                    }
                })
        };
        // Measure query time separately from index build time.
        let started = Instant::now();
        let (answer, notes) = match (&self.local, ready) {
            (Some(local), true) => local.answer(query, limit),
            _ => (Answer::empty(), Vec::new()),
        };
        let took_us = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        // Clear daemon scope; local results must not feed the content fallback.
        self.last_scope.clear();
        self.last = answer.clone();
        self.announce_local(notes);
        let mut st = self.status.borrow_mut();
        st.took_us = took_us;
        st.layer = Some(Layer::Names);
        st.backend = None;
        st.tv = false;
        st.matches = answer.len();
        answer
    }

    /// Updates the per-query timeout budget.
    pub(crate) fn set_window(&mut self, window: Duration) {
        self.window = window;
    }

    /// Lazily connects within `deadline` and optionally reads daemon status.
    fn client_within(&mut self, deadline: Option<Instant>) -> Option<&mut Client> {
        if self.client.is_none() {
            let client = match Client::connect_within(&self.endpoint, deadline) {
                Ok(client) => client,
                Err(e) => {
                    self.report_connect_failure(&e);
                    return None;
                }
            };
            self.client = Some(client);
            if let Some(client) = self.client.as_mut() {
                client.set_session(self.session);
            }
            if self.asks_the_count {
                self.learn_the_count(deadline);
            }
            let mut st = self.status.borrow_mut();
            st.asked = true;
            st.connected = true;
            st.local = None;
            self.daemon_gone = false;
        }
        self.client.as_mut()
    }

    /// Records a connect failure; timeouts keep `connected = true` (busy pipe = up and slow).
    fn report_connect_failure(&mut self, e: &std::io::Error) {
        self.daemon_gone = presence(e) == Presence::Gone;
        let mut st = self.status.borrow_mut();
        st.asked = true;
        let slow = e.kind() == std::io::ErrorKind::TimedOut;
        st.connected = slow;
        let text = Text::for_lang(self.lang);
        st.warnings = vec![if slow {
            text.daemon_slow.replace("{e}", &e.to_string())
        } else {
            format!("{}: {e}", rgy_launcher::text::no_daemon(self.lang))
        }];
    }

    /// Queries daemon status (entry count and pack-store flag) within `min(remaining, COUNT_WINDOW)`.
    fn learn_the_count(&mut self, deadline: Option<Instant>) {
        let window = match deadline {
            Some(deadline) => {
                let left = left(deadline);
                if left.is_zero() {
                    return;
                }
                if left < COUNT_WINDOW {
                    left
                } else {
                    COUNT_WINDOW
                }
            }
            None => COUNT_WINDOW,
        };
        let answered = match self.client.as_mut() {
            Some(client) => client.status_within(window).ok(),
            None => None,
        };
        if let Some(status) = answered {
            self.pack_store = status.tv;
            let mut st = self.status.borrow_mut();
            st.daemon_tv = status.tv;
            st.indexed = Some(status.docs);
            st.pid = status.pid;
            st.uptime_s = status.uptime_s;
            st.feed = Some(status.feed);
            st.catch_up = Some(status.catch_up);
        }
    }

    /// Drops the connection and records `failure`; keeps `connected = true` unless `Presence::Gone`.
    fn fail(&mut self, failure: &Failure) {
        self.client = None;
        self.daemon_gone = failure.presence == Presence::Gone;
        let mut st = self.status.borrow_mut();
        st.asked = true;
        st.connected = failure.presence != Presence::Gone;
        st.warnings = vec![failure.reason.clone()];
    }

    /// Runs the name-layer scope query (up to [`SCOPE_LIMIT`]) without session re-ranking.
    fn scope(
        &mut self,
        engine_query: &str,
        limit: usize,
        window: Duration,
    ) -> Result<Scope, Failure> {
        // Preserve the daemon-assigned session ID (self.session may be None).
        let saved = self.client.as_ref().and_then(|c| c.session());
        if let Some(client) = self.client.as_mut() {
            client.set_session(None);
        }
        // Request phased search; older daemons ignore the flag and omit `first_phase`.
        let answer = match self.client.as_mut() {
            Some(client) => client
                .search_phased_within(engine_query, SCOPE_LIMIT, window)
                .map(|out| {
                    // Forward scope warnings (unknown name filters) to the content answer.
                    let paths = out.hits.iter().map(|h| h.path.clone()).collect();
                    let mut phase = Answer::empty();
                    for hit in out.hits.into_iter().take(limit) {
                        phase.paths.push(hit.path);
                        phase.spans.push(hit.span);
                        phase.folders.push(hit.folder);
                        phase.clouds.push(hit.cloud);
                    }
                    (out.first_phase, phase, paths, out.warnings, out.took_us)
                })
                .map_err(|e| Failure::of(Text::for_lang(self.lang).name_search_failed, &e)),
            None => Err(Failure::gone(String::from(rgy_launcher::text::no_daemon(
                self.lang,
            )))),
        };
        if let Some(client) = self.client.as_mut() {
            client.set_session(saved);
        }
        let (marked, mut phase, paths, warnings, took_us) = answer?;
        // Only emit an early phase when the daemon explicitly promised refinement.
        if marked {
            phase.partial = true;
            {
                // Report phase status; omit truncation warnings until the final answer arrives.
                let mut st = self.status.borrow_mut();
                st.connected = true;
                st.warnings = warnings.clone();
                st.took_us = took_us;
                st.layer = Some(Layer::Names);
                st.backend = None;
                st.tv = false;
                st.local = None;
                st.matches = phase.len();
            }
            if let Some(sink) = self.first_phase.as_mut() {
                sink(phase);
            }
        }
        Ok(Scope { paths, warnings })
    }

    /// Queries names from the daemon, falling back locally only when proven gone.
    fn search_names(&mut self, query: &str, limit: usize) -> Answer {
        match self.names_from_daemon(query, limit) {
            Some(answer) => answer,
            None => self.local_names(query, limit),
        }
    }

    /// Queries names from the daemon; returns `None` on failure (recorded in `status`).
    fn names_from_daemon(&mut self, query: &str, limit: usize) -> Option<Answer> {
        let window = self.window;
        // Start the deadline before connecting so connect time counts against the budget.
        let deadline = Instant::now() + window;
        let client = self.client_within(Some(deadline))?;
        match client.search_within(query, limit, left(deadline)) {
            Ok(outcome) => {
                let answer = Answer {
                    paths: outcome.hits.iter().map(|h| h.path.clone()).collect(),
                    spans: outcome.hits.iter().map(|h| h.span.clone()).collect(),
                    contexts: Vec::new(),
                    lines: Vec::new(),
                    folders: outcome.hits.iter().map(|h| h.folder).collect(),
                    clouds: outcome.hits.iter().map(|h| h.cloud).collect(),
                    partial: false,
                };
                {
                    let mut st = self.status.borrow_mut();
                    st.connected = true;
                    st.warnings = name_warnings(&outcome);
                    st.took_us = outcome.took_us;
                    st.layer = Some(Layer::Names);
                    // Clear content-layer markers so they do not leak into name answers.
                    st.backend = None;
                    st.tv = false;
                    st.matches = answer.len();
                    st.local = None;
                }
                self.last_scope = answer.paths.clone();
                self.last = answer.clone();
                Some(answer)
            }
            Err(e) => {
                self.fail(&Failure::of(
                    Text::for_lang(self.lang).name_search_failed,
                    &e,
                ));
                None
            }
        }
    }

    /// Runs a content query via the daemon (whole-tree if `engine_names` is empty, otherwise scoped) and falls back to `rgx` over the scope within a single shared
    fn search_content(&mut self, engine_names: &str, content: &str, limit: usize) -> Answer {
        // Canonicalize prefix/quoting for the engine; the `rgx` fallback reads the same string.
        let content = rgy_launcher::layer::engine_content(content);
        // Single deadline shared across connect, scope, content, and fallback.
        let deadline = Instant::now() + self.window;
        let connected = self.client_within(Some(deadline)).is_some();
        let mut failure: Option<Failure> = None;
        let mut scope = Vec::new();
        // Distinguishes a failed scope lookup (use `last_scope`) from an empty scope.
        let mut scope_failed = false;
        let mut scope_warnings: Vec<String> = Vec::new();
        if connected && !engine_names.is_empty() {
            match self.scope(engine_names, limit, left(deadline)) {
                Ok(scope_answer) => {
                    scope = scope_answer.paths;
                    scope_warnings = scope_answer.warnings;
                }
                Err(reason) => {
                    self.fail(&reason);
                    failure = Some(reason);
                    scope_failed = true;
                }
            }
        }
        if connected {
            if engine_names.is_empty() {
                match self.whole_tree_content(&content, limit, left(deadline)) {
                    Ok(answer) => {
                        // Append hits from starred paths via a separate scoped query.
                        return self.with_the_starred_files(answer, &content, limit, deadline);
                    }
                    Err(reason) => {
                        self.fail(&reason);
                        failure = Some(reason);
                    }
                }
            } else if !scope.is_empty() || !self.stars.is_empty() {
                let scope = crate::rgx::scope_with_stars(&scope, &self.stars);
                match self.daemon_content(&content, &scope, &scope_warnings, limit, left(deadline))
                {
                    Ok(answer) => return answer,
                    Err(reason) => {
                        self.fail(&reason);
                        failure = Some(reason);
                    }
                }
            }
        }
        // Reuse `last_scope` only when disconnected or scope lookup failed; never scan the whole tree.
        let scope = if connected && !scope_failed {
            scope
        } else {
            self.last_scope.clone()
        };
        let scope = crate::rgx::scope_with_stars(&scope, &self.stars);
        if !scope.is_empty()
            && let Some(binary) = self.rgx.clone()
        {
            let window = left(deadline);
            if window.is_zero() {
                // Budget exhausted: report Slow without treating the daemon as gone.
                let reason = Failure::slow(String::from(Text::for_lang(self.lang).no_time_for_rgx));
                self.fail(&reason);
                failure = Some(reason);
            } else {
                return self.rgx_content(&binary, &content, &scope, limit, window);
            }
        }
        let daemon_up = self.status.borrow().connected;
        let (connected, warning) = match failure {
            Some(reason) => (reason.presence != Presence::Gone, reason.reason),
            // Daemon is reachable; the name filter simply matched nothing.
            None if daemon_up => (
                true,
                String::from(Text::for_lang(self.lang).no_files_to_read),
            ),
            None => {
                let warning = match self.status.borrow().warnings.first() {
                    Some(reason) => reason.clone(),
                    None => self.no_content_reason().to_string(),
                };
                (false, warning)
            }
        };
        self.reset_answer_status();
        let mut st = self.status.borrow_mut();
        st.connected = connected;
        // Scope warnings first so they explain why the scope may be empty.
        let mut warnings = scope_warnings;
        warnings.push(warning);
        st.warnings = warnings;
        Answer::empty()
    }

    /// Extracts `(multiline, dot_all)` flags from the content prefix or embedded newline.
    fn content_options(content: &str) -> (bool, bool) {
        let mode = rgy_launcher::layer::content_mode(content).map(|(m, _)| m);
        let dot_all = matches!(mode, Some(rgy_launcher::layer::ContentMode::DotAll));
        let multiline = dot_all
            || matches!(mode, Some(rgy_launcher::layer::ContentMode::Multiline))
            || content.contains('\n');
        (multiline, dot_all)
    }

    /// Runs a whole-tree content query via the daemon's content engine.
    fn whole_tree_content(
        &mut self,
        content: &str,
        limit: usize,
        window: Duration,
    ) -> Result<Answer, Failure> {
        let (multiline, dot_all) = Self::content_options(content);
        let deadline = Instant::now() + window;
        let Some(client) = self.client_within(Some(deadline)) else {
            return Err(Failure::gone(String::from(rgy_launcher::text::no_daemon(
                self.lang,
            ))));
        };
        let outcome = client
            .grep_within_options(content, limit, multiline, dot_all, window)
            .map_err(|e| Failure::of(Text::for_lang(self.lang).content_search_failed, &e))?;
        let mut paths = Vec::new();
        let mut spans = Vec::new();
        let mut contexts = Vec::new();
        for file in &outcome.files {
            paths.push(file.path.clone());
            spans.push(Vec::new());
            contexts.push(content_line(file));
        }
        let answer = Answer {
            paths,
            spans,
            contexts,
            lines: outcome.files.iter().map(content_line_number).collect(),
            folders: Vec::new(),
            clouds: Vec::new(),
            partial: false,
        };
        {
            let mut st = self.status.borrow_mut();
            st.connected = true;
            st.warnings = content_warnings(&outcome);
            st.took_us = outcome.took_us;
            st.layer = Some(Layer::Content);
            st.backend = Some(rgy_launcher::ContentBackend::Daemon);
            st.tv = self.pack_store;
            st.matches = answer.len();
        }
        self.last = answer.clone();
        Ok(answer)
    }

    /// Appends de-duplicated hits from starred paths after a whole-tree answer.
    fn with_the_starred_files(
        &mut self,
        answer: Answer,
        content: &str,
        limit: usize,
        deadline: Instant,
    ) -> Answer {
        if self.stars.is_empty() {
            return answer;
        }
        let stars = self.stars.clone();
        // Preserve the primary answer's warnings and timing across the second query.
        let (engine_warnings, engine_took) = {
            let st = self.status.borrow();
            (st.warnings.clone(), st.took_us)
        };
        match self.daemon_content(content, &stars, &[], limit, left(deadline)) {
            Ok(extra) => {
                let merged = after_the_engine(answer, extra);
                let mut st = self.status.borrow_mut();
                let mut warnings = engine_warnings;
                warnings.extend(st.warnings.iter().cloned());
                st.warnings = warnings;
                st.took_us = engine_took.saturating_add(st.took_us);
                st.matches = merged.len();
                drop(st);
                self.last = merged.clone();
                merged
            }
            Err(reason) => {
                self.fail(&reason);
                let mut st = self.status.borrow_mut();
                let mut warnings = engine_warnings;
                warnings.push(reason.reason.clone());
                st.warnings = warnings;
                st.took_us = engine_took;
                st.matches = answer.len();
                drop(st);
                self.last = answer.clone();
                answer
            }
        }
    }

    /// Runs a scoped content query against the daemon.
    fn daemon_content(
        &mut self,
        content: &str,
        scope: &[String],
        scope_warnings: &[String],
        limit: usize,
        window: Duration,
    ) -> Result<Answer, Failure> {
        let (multiline, dot_all) = Self::content_options(content);
        let deadline = Instant::now() + window;
        let Some(client) = self.client_within(Some(deadline)) else {
            return Err(Failure::gone(String::from(rgy_launcher::text::no_daemon(
                self.lang,
            ))));
        };
        let outcome = client
            .content_within_options(content, scope, limit, multiline, dot_all, window)
            .map_err(|e| Failure::of(Text::for_lang(self.lang).content_search_failed, &e))?;
        let mut paths = Vec::new();
        let mut spans = Vec::new();
        let mut contexts = Vec::new();
        for file in &outcome.files {
            paths.push(file.path.clone());
            spans.push(Vec::new());
            contexts.push(content_line(file));
        }
        let answer = Answer {
            paths,
            spans,
            contexts,
            lines: outcome.files.iter().map(content_line_number).collect(),
            folders: Vec::new(),
            clouds: Vec::new(),
            partial: false,
        };
        {
            let mut st = self.status.borrow_mut();
            st.connected = true;
            let mut warnings = scope_warnings.to_vec();
            warnings.extend(content_warnings(&outcome));
            st.warnings = warnings;
            st.took_us = outcome.took_us;
            st.layer = Some(Layer::Content);
            st.backend = Some(rgy_launcher::ContentBackend::Daemon);
            st.tv = self.pack_store;
            st.matches = answer.len();
        }
        self.last = answer.clone();
        Ok(answer)
    }

    /// Clears last-answer fields so failed exits cannot leave stale counts, timings, or markers.
    fn reset_answer_status(&self) {
        let mut st = self.status.borrow_mut();
        st.warnings.clear();
        st.took_us = 0;
        st.layer = Some(Layer::Content);
        st.backend = None;
        st.tv = false;
        st.matches = 0;
    }

    /// Runs the `rgx` binary fallback over `scope` (never the whole tree).
    fn rgx_content(
        &mut self,
        binary: &str,
        content: &str,
        scope: &[String],
        limit: usize,
        window: Duration,
    ) -> Answer {
        self.reset_answer_status();
        match crate::rgx::grep(binary, content, scope, window, self.lang) {
            Ok(files) => {
                let mut paths = Vec::new();
                let mut spans = Vec::new();
                let mut contexts = Vec::new();
                for file in files.iter().take(limit) {
                    paths.push(file.path.clone());
                    spans.push(Vec::new());
                    contexts.push(content_line(file));
                }
                let answer = Answer {
                    paths,
                    spans,
                    contexts,
                    lines: files.iter().take(limit).map(content_line_number).collect(),
                    folders: Vec::new(),
                    clouds: Vec::new(),
                    partial: false,
                };
                {
                    let mut st = self.status.borrow_mut();
                    st.backend = Some(rgy_launcher::ContentBackend::Rgx);
                    st.matches = answer.len();
                }
                self.last = answer.clone();
                answer
            }
            Err(reason) => {
                self.status.borrow_mut().warnings = vec![reason];
                Answer::empty()
            }
        }
    }
}

/// Appends hits from `second` after `first`, de-duplicating by path.
fn after_the_engine(first: Answer, second: Answer) -> Answer {
    // Partial only when both halves are partial.
    let partial = first.partial && second.partial;
    let mut out = first;
    for index in 0..second.len() {
        let path = second.paths[index].clone();
        if out.paths.contains(&path) {
            continue;
        }
        out.paths.push(path);
        out.spans.push(second.span(index).to_vec());
        out.contexts.push(second.context(index).to_string());
        out.folders.push(second.folder(index));
        out.clouds.push(second.cloud(index));
    }
    out.partial = partial;
    out
}

/// Combines daemon name warnings with the truncation notice.
fn name_warnings(outcome: &rgy_proto::client::SearchOutcome) -> Vec<String> {
    let mut out = outcome.warnings.clone();
    out.extend(outcome.partial());
    out
}

/// Combines daemon content warnings, truncation notice, and skip reasons.
fn content_warnings(outcome: &rgy_proto::client::GrepOutcome) -> Vec<String> {
    let mut out = outcome.warnings.clone();
    out.extend(outcome.partial());
    out.extend(outcome.skip_reasons());
    out
}

/// Maps a non-live daemon feed state to its localized warning.
fn feed_warning(feed: rgy_proto::Feed, lang: Lang) -> Option<String> {
    let text = Text::for_lang(lang);
    match feed {
        rgy_proto::Feed::Gone => Some(text.tree_not_followed.to_string()),
        rgy_proto::Feed::None => Some(text.tree_never_followed.to_string()),
        rgy_proto::Feed::Live => None,
    }
}

/// Remaining time until `deadline`, saturating at zero.
fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// Formats the first matched line and remaining-match count for display.
fn content_line(file: &rgy_proto::GrepFile) -> String {
    match file.lines.first() {
        Some((number, text)) => {
            let preview = if text.contains('\n') {
                text.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ↵ ")
            } else {
                text.clone()
            };
            if file.lines.len() > 1 {
                format!("{number}: {preview}  (+{})", file.lines.len() - 1)
            } else {
                format!("{number}: {preview}")
            }
        }
        None => String::new(),
    }
}

/// First match line number, kept separate from the formatted preview string.
fn content_line_number(file: &rgy_proto::GrepFile) -> u32 {
    file.lines
        .first()
        .map(|(number, _)| u32::try_from(*number).unwrap_or(0))
        .unwrap_or(0)
}

impl Source for DaemonSource {
    fn indexed(&self) -> Option<usize> {
        self.status.borrow().indexed
    }

    fn refresh(&mut self) {
        // The probe the window makes when it shows: a connection, and the daemon's status behind it -- the count, the pack store, whether it is there at all.
        let _ = self.ask_the_daemon();
    }

    fn layer(&self) -> Option<Layer> {
        self.status.borrow().layer
    }

    fn warnings(&self) -> Vec<String> {
        self.status.borrow().warnings.clone()
    }

    fn backend(&self) -> Option<rgy_launcher::ContentBackend> {
        self.status.borrow().backend
    }

    fn pack_store(&self) -> bool {
        self.status.borrow().tv
    }

    fn set_first_phase(&mut self, sink: Option<FirstPhaseSink>) {
        self.first_phase = sink;
    }

    fn search_composed(&mut self, composed: &Composed, limit: usize) -> Answer {
        // The model already split name filters (engine syntax) from the content query.
        let Some(content) = composed.content.as_deref() else {
            return self.search_names(&composed.names, limit);
        };
        // Content prefix typed with no pattern yet: keep showing the last answer.
        let pattern = rgy_launcher::layer::content_mode(content)
            .map(|(_, pattern)| pattern)
            .unwrap_or(content);
        if pattern.is_empty() {
            return self.last.clone();
        }
        self.search_content(&composed.names, content, limit)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    #[test]
    fn the_launcher_asks_in_a_window_it_can_survive() {
        assert!(
            LAUNCHER_WINDOW < rgy_proto::client::read_timeout(),
            "the launcher does not wait as long as the client"
        );
        assert!(
            LAUNCHER_WINDOW >= std::time::Duration::from_millis(250),
            "the launcher waits long enough for an answer to arrive"
        );
    }
    use super::*;

    #[test]
    fn the_starred_hits_go_after_the_engine_and_a_path_is_there_once() {
        let engine = Answer {
            paths: vec!["a".to_string(), "b".to_string()],
            spans: vec![vec![0], vec![1]],
            contexts: vec!["line a".to_string(), "line b".to_string()],
            lines: vec![7, 8],
            folders: vec![false, false],
            clouds: vec![false, false],
            partial: false,
        };
        let starred = Answer {
            paths: vec!["b".to_string(), "z".to_string()],
            spans: vec![Vec::new(), vec![2]],
            contexts: vec!["other b".to_string(), "line z".to_string()],
            lines: vec![9, 10],
            folders: vec![false, false],
            clouds: vec![false, false],
            partial: false,
        };
        let merged = after_the_engine(engine, starred);
        assert_eq!(merged.paths, ["a", "b", "z"], "the engine's order first");
        assert_eq!(merged.span(1), &[1], "b kept the engine's own span");
        assert_eq!(merged.context(1), "line b", "and the engine's own line");
        assert_eq!(merged.span(2), &[2], "z came with its own span");
        assert_eq!(merged.context(2), "line z");
    }

    #[test]
    fn an_answer_with_nothing_after_it_is_the_answer() {
        let engine = Answer {
            paths: vec!["a".to_string()],
            spans: vec![Vec::new()],
            contexts: Vec::new(),
            lines: Vec::new(),
            folders: vec![false],
            clouds: vec![false],
            partial: false,
        };
        assert_eq!(after_the_engine(engine.clone(), Answer::empty()), engine);
    }

    #[test]
    fn the_window_says_the_answer_is_partial() {
        let outcome = rgy_proto::client::GrepOutcome {
            complete: false,
            skipped: 3,
            ..Default::default()
        };
        let warnings = content_warnings(&outcome);
        assert!(
            warnings.iter().any(|w| w.contains("3 file(s)")),
            "the window does not say what the daemon did not read: {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("partial")),
            "the window does not say the answer is partial: {warnings:?}"
        );
    }

    #[test]
    fn the_window_says_a_name_answer_is_not_whole() {
        let cut = rgy_proto::client::SearchOutcome {
            complete: false,
            ..Default::default()
        };
        let warnings = name_warnings(&cut);
        assert!(
            warnings.iter().any(|w| w.contains("limit")),
            "the window does not say what cut the answer: {warnings:?}"
        );

        let content = rgy_proto::client::GrepOutcome {
            complete: false,
            skipped: 0,
            ..Default::default()
        };
        assert_eq!(
            warnings,
            content_warnings(&content),
            "the two layers say the same words about the same answer"
        );

        let whole = rgy_proto::client::SearchOutcome {
            complete: true,
            ..Default::default()
        };
        assert!(
            name_warnings(&whole).is_empty(),
            "a whole answer carries no sentence"
        );
    }

    #[test]
    fn an_answer_cut_short_by_the_limit_names_no_files() {
        let outcome = rgy_proto::client::GrepOutcome {
            complete: false,
            skipped: 0,
            ..Default::default()
        };
        let warnings = content_warnings(&outcome);
        assert!(
            !warnings.iter().any(|w| w.contains("0 file(s)")),
            "the window names files it did not read: {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("limit")),
            "the window does not say what cut the answer: {warnings:?}"
        );
    }

    #[test]
    fn a_whole_answer_carries_no_partial_sentence() {
        let outcome = rgy_proto::client::GrepOutcome {
            complete: true,
            ..Default::default()
        };
        assert!(
            content_warnings(&outcome).is_empty(),
            "a whole answer was called partial"
        );
    }

    #[test]
    fn a_daemon_that_does_not_follow_the_tree_says_so() {
        let live = feed_warning(rgy_proto::Feed::Live, Lang::English);
        assert!(live.is_none(), "a live feed is not a warning: {live:?}");
        for feed in [rgy_proto::Feed::Gone, rgy_proto::Feed::None] {
            let warning = feed_warning(feed, Lang::English);
            assert!(
                warning.as_deref().is_some_and(|w| !w.is_empty()),
                "the feed {feed:?} is not warned about"
            );
        }
        let none = rgy_proto::Feed::None;
        let portuguese = feed_warning(none, Lang::Portuguese).unwrap_or_default();
        assert!(
            portuguese.contains("não segue"),
            "the sentence is not in the user's language: {portuguese:?}"
        );
    }

    #[test]
    fn a_daemon_that_answered_badly_is_a_daemon_that_is_there() {
        assert_eq!(
            presence(&std::io::Error::other(
                "o índice está em modo somente-leitura"
            )),
            Presence::Answered
        );
        assert_eq!(
            presence(&std::io::Error::from(std::io::ErrorKind::InvalidData)),
            Presence::Answered
        );
        assert_eq!(
            presence(&std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
            Presence::Answered
        );
        assert_eq!(
            presence(&std::io::Error::from(std::io::ErrorKind::NotFound)),
            Presence::Gone
        );
        assert_eq!(
            presence(&std::io::Error::from(std::io::ErrorKind::BrokenPipe)),
            Presence::Gone
        );
        assert_eq!(
            presence(&std::io::Error::from(std::io::ErrorKind::ConnectionRefused)),
            Presence::Gone
        );
        assert_eq!(
            presence(&std::io::Error::from(std::io::ErrorKind::TimedOut)),
            Presence::Slow
        );
    }

    #[test]
    fn a_content_line_says_where_the_word_is() {
        let file = rgy_proto::GrepFile {
            path: "/a/notes.txt".to_string(),
            lines: vec![(42, "the invoice total".to_string())],
        };
        assert_eq!(content_line(&file), "42: the invoice total");
    }

    #[test]
    fn a_content_line_with_more_lines_says_how_many() {
        let file = rgy_proto::GrepFile {
            path: "/a/notes.txt".to_string(),
            lines: vec![
                (1, "first".to_string()),
                (2, "second".to_string()),
                (3, "third".to_string()),
            ],
        };
        assert_eq!(content_line(&file), "1: first  (+2)");
    }

    #[test]
    fn a_content_line_with_no_lines_is_empty() {
        let file = rgy_proto::GrepFile {
            path: "/a/notes.txt".to_string(),
            lines: Vec::new(),
        };
        assert_eq!(content_line(&file), "");
    }

    #[test]
    fn a_multiline_content_line_renders_compactly_on_one_row() {
        let file = rgy_proto::GrepFile {
            path: "/a/sample.rs".to_string(),
            lines: vec![(12, "alpha one\n    beta two".to_string())],
        };
        assert_eq!(content_line(&file), "12: alpha one ↵ beta two");
    }

    #[test]
    fn the_daemons_pack_store_reaches_the_answer() {
        let daemon = serve(answers_with_a_pack_store);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        assert!(source.connect(), "the daemon is there");
        assert!(!source.pack_store(), "no answer, no mark");

        let answer = source.search("invoice grep:total", 10);
        assert!(!answer.is_empty(), "the daemon answered: {answer:?}");
        assert_eq!(
            source.backend(),
            Some(rgy_launcher::ContentBackend::Daemon),
            "the daemon answered the content layer"
        );
        assert!(
            source.pack_store(),
            "the daemon that answered has a pack store of its own"
        );
        drop(source);
        daemon.join();
    }

    #[test]
    fn the_pack_store_is_learned_by_the_first_question() {
        let daemon = serve(answers_with_a_pack_store);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        let answer = source.search("invoice grep:total", 10);
        assert!(!answer.is_empty(), "the daemon answered: {answer:?}");
        assert!(
            source.pack_store(),
            "the daemon that answered has a pack store of its own"
        );
        drop(source);
        daemon.join();
    }

    #[test]
    fn a_name_answer_carries_no_backend_and_no_mark() {
        let daemon = serve(answers_with_a_pack_store);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        let answer = source.search("invoice grep:total", 10);
        assert!(!answer.is_empty(), "the daemon answered: {answer:?}");
        assert!(source.pack_store(), "the mark is the content answer's");

        let answer = source.search("invoice", 10);
        assert!(!answer.is_empty(), "the daemon answered: {answer:?}");
        assert_eq!(
            source.layer(),
            Some(Layer::Names),
            "the names answered the question"
        );
        assert!(
            source.backend().is_none(),
            "the name answer carries a backend: {:?}",
            source.backend()
        );
        assert!(
            !source.pack_store(),
            "the name answer carries the mark of the content answer"
        );
        drop(source);
        daemon.join();
    }

    #[test]
    fn a_source_without_a_daemon_answers_nothing_and_says_why() {
        let mut source = DaemonSource::new(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-nope.sock")),
            None,
            Lang::English,
        );
        let answer = source.search("invoice", 10);
        assert!(answer.is_empty());
        let st = source.status();
        assert!(!st.borrow().connected);
        assert!(!st.borrow().warnings.is_empty());
    }

    #[test]
    fn the_count_is_the_daemons_own_number() {
        let daemon = serve(answers_with_a_count);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        assert!(source.connect(), "the daemon is there");
        assert_eq!(source.indexed(), Some(1226));
        drop(source);
        daemon.join();
    }

    /// What the source says about the daemon is what the daemon said when it was last asked: a refresh asks again, and the count is the daemon's new one.
    #[test]
    fn a_refresh_asks_the_daemon_for_its_count_again() {
        let asks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&asks);
        let daemon = serve_many(3, move |peer: Peer| {
            let mut peer = peer;
            while let Ok(request) = peer.read_line() {
                if request.is_empty() {
                    break;
                }
                if request.contains("\"op\":\"status\"") {
                    // A daemon that has been working: a thousand more every time.
                    let asked = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = peer.send(
                        format!(
                            "{{\"op\":\"status\",\"docs\":{},\"event_id\":0,\"catch_up\":\"replayed\",\"tv\":false}}\n",
                            1226 + 1000 * asked
                        )
                        .as_bytes(),
                    );
                } else {
                    let _ = peer.send(b"{\"op\":\"hits\",\"hits\":[],\"took_us\":1}\n");
                    let _ = peer.send(b"{\"op\":\"done\",\"count\":0}\n");
                }
            }
        });
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        assert!(source.connect(), "the daemon is there");
        assert_eq!(source.indexed(), Some(1226));

        // Asked once: the count is the one that answer carried, however long it was ago.
        assert_eq!(asks.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(source.indexed(), Some(1226));

        Source::refresh(&mut source);
        assert_eq!(source.indexed(), Some(2226), "a refresh asked again");
        Source::refresh(&mut source);
        assert_eq!(source.indexed(), Some(3226));
        assert_eq!(asks.load(std::sync::atomic::Ordering::SeqCst), 3);
        drop(source);
        daemon.join();
    }

    #[test]
    fn a_source_without_a_daemon_does_not_know_the_count() {
        let mut source = DaemonSource::new(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-no-count.sock")),
            None,
            Lang::English,
        );
        assert_eq!(source.indexed(), None);
        let _ = source.search("invoice", 10);
        assert_eq!(source.indexed(), None);
    }

    /// Test daemon that delays `status` past `COUNT_WINDOW`.
    fn answers_the_count_late(peer: Peer) {
        let mut peer = peer;
        while let Ok(request) = peer.read_line() {
            if request.is_empty() {
                break;
            }
            if request.contains("\"op\":\"status\"") {
                std::thread::sleep(Duration::from_millis(400));
                let _ = peer.send(
                    b"{\"op\":\"status\",\"docs\":1226,\"event_id\":0,\"catch_up\":\"replayed\",\"tv\":false}\n",
                );
            } else {
                let _ = peer.send(
                    b"{\"op\":\"hits\",\"hits\":[{\"path\":\"/a/notes.txt\",\"score\":1}],\"took_us\":1}\n",
                );
                let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
            }
        }
    }

    /// Regression: a late status reply poisons the connection for the following search.
    #[test]
    fn a_count_that_answers_late_refuses_the_search_of_a_source_that_asks_it() {
        let daemon = serve(answers_the_count_late);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        let answer = source.search("invoice", 10);
        assert!(
            answer.is_empty(),
            "the spent connection answered anyway: {answer:?}"
        );
        let warnings = source.warnings();
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("did not answer in time")),
            "the refusal does not say the count was late: {warnings:?}"
        );
        drop(source);
        daemon.join();
    }

    #[test]
    fn a_source_that_does_not_ask_the_count_answers_the_search() {
        let daemon = serve(answers_the_count_late);
        let mut source =
            DaemonSource::new(daemon.endpoint.clone(), None, Lang::English).without_the_count();
        let answer = source.search("invoice", 10);
        assert!(!answer.is_empty(), "the search was refused: {answer:?}");
        drop(source);
        daemon.join();
    }

    #[test]
    fn the_daemon_is_asked_in_the_engines_own_words() {
        assert_eq!(
            rgy_launcher::layer::engine_content("Grep:total"),
            "grep:total"
        );
        assert_eq!(
            rgy_launcher::layer::engine_content("grep:total"),
            "grep:total"
        );
        assert_eq!(
            rgy_launcher::layer::engine_content("grep:total due"),
            "grep:\"total due\""
        );
    }

    /// Server end of the test IPC transport (Unix socket or Windows named pipe).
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

        /// Reads one line byte-at-a-time to avoid blocking on missing newlines.
        fn read_line(&mut self) -> std::io::Result<String> {
            let mut line = Vec::new();
            loop {
                let mut byte = [0u8; 1];
                let got = match self {
                    #[cfg(unix)]
                    Peer::Socket(s) => s.read(&mut byte)?,
                    #[cfg(windows)]
                    Peer::Pipe(f) => f.read(&mut byte)?,
                };
                if got == 0 || byte[0] == b'\n' {
                    break;
                }
                line.push(byte[0]);
            }
            Ok(String::from_utf8_lossy(&line).into_owned())
        }
    }

    struct Daemon {
        endpoint: Endpoint,
        thread: std::thread::JoinHandle<()>,
    }

    impl Daemon {
        fn join(self) {
            let _ = self.thread.join();
        }
    }

    fn unique() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        format!(
            "rgy-rgxy-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn answers_with_no_names(peer: Peer) {
        let mut peer = peer;
        while let Ok(request) = peer.read_line() {
            if request.is_empty() {
                break;
            }
            if request.contains("\"op\":\"status\"") {
                let _ = peer.send(
                    b"{\"op\":\"status\",\"docs\":0,\"event_id\":0,\"catch_up\":\"replayed\",\"tv\":false}\n",
                );
            } else {
                let _ = peer.send(b"{\"op\":\"hits\",\"hits\":[],\"took_us\":1}\n");
                let _ = peer.send(b"{\"op\":\"done\",\"count\":0}\n");
            }
        }
    }

    fn answers_with_a_count(peer: Peer) {
        let mut peer = peer;
        while let Ok(request) = peer.read_line() {
            if request.is_empty() {
                break;
            }
            if request.contains("\"op\":\"status\"") {
                let _ = peer.send(
                    b"{\"op\":\"status\",\"docs\":1226,\"event_id\":0,\"catch_up\":\"replayed\",\"tv\":false}\n",
                );
            } else {
                let _ = peer.send(b"{\"op\":\"hits\",\"hits\":[],\"took_us\":1}\n");
                let _ = peer.send(b"{\"op\":\"done\",\"count\":0}\n");
            }
        }
    }

    fn says_an_error(peer: Peer) {
        let mut peer = peer;
        while let Ok(request) = peer.read_line() {
            if request.is_empty() {
                break;
            }
            if request.contains("\"op\":\"status\"") {
                let _ = peer.send(
                    b"{\"op\":\"status\",\"docs\":0,\"event_id\":0,\"catch_up\":\"replayed\",\"tv\":false}\n",
                );
            } else {
                let _ = peer.send(
                    "{\"op\":\"error\",\"message\":\"o índice está em modo somente-leitura\"}\n"
                        .as_bytes(),
                );
            }
        }
    }

    fn says_nothing(peer: Peer) {
        let mut peer = peer;
        while let Ok(request) = peer.read_line() {
            if request.is_empty() {
                break;
            }
        }
    }

    fn records_the_requests(peer: Peer, requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let mut peer = peer;
        while let Ok(request) = peer.read_line() {
            if request.is_empty() {
                break;
            }
            requests.lock().unwrap().push(request.clone());
            if request.contains("\"op\":\"status\"") {
                let _ = peer.send(
                    b"{\"op\":\"status\",\"docs\":0,\"event_id\":0,\"catch_up\":\"replayed\",\"tv\":false}\n",
                );
            } else if request.contains("\"op\":\"grep-scoped\"") {
                let _ = peer.send(
                    b"{\"op\":\"grep-files\",\"files\":[{\"path\":\"/a/notes.txt\",\"lines\":[[1,\"total\"]]}],\"took_us\":1}\n",
                );
                let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
            } else {
                let _ = peer.send(
                    b"{\"op\":\"hits\",\"hits\":[{\"path\":\"/a/notes.txt\",\"score\":1}],\"took_us\":1}\n",
                );
                let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
            }
        }
    }

    fn answers_with_a_pack_store(peer: Peer) {
        let mut peer = peer;
        while let Ok(request) = peer.read_line() {
            if request.is_empty() {
                break;
            }
            if request.contains("\"op\":\"status\"") {
                let _ = peer.send(
                    b"{\"op\":\"status\",\"docs\":1226,\"event_id\":0,\"catch_up\":\"replayed\",\"tv\":true}\n",
                );
            } else if request.contains("\"op\":\"grep-scoped\"") {
                let _ = peer.send(
                    b"{\"op\":\"grep-files\",\"files\":[{\"path\":\"/a/notes.txt\",\"lines\":[[1,\"total\"]]}],\"took_us\":1}\n",
                );
                let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
            } else {
                let _ = peer.send(
                    b"{\"op\":\"hits\",\"hits\":[{\"path\":\"/a/notes.txt\",\"score\":1}],\"took_us\":1}\n",
                );
                let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
            }
        }
    }

    #[cfg(unix)]
    fn serve(script: impl FnOnce(Peer) + Send + 'static) -> Daemon {
        let path = std::env::temp_dir().join(format!("{}.sock", unique()));
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("the socket binds");
        let socket = path.clone();
        let thread = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                script(Peer::Socket(stream));
            }
            let _ = std::fs::remove_file(&socket);
        });
        Daemon {
            endpoint: Endpoint::Socket(path),
            thread,
        }
    }

    #[cfg(windows)]
    fn serve(script: impl FnOnce(Peer) + Send + 'static) -> Daemon {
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
            // Wait for a client on the already-created pipe instance.
            unsafe { ConnectNamedPipe(file.as_raw_handle(), core::ptr::null_mut()) };
            script(Peer::Pipe(file));
        });
        Daemon {
            endpoint: Endpoint::Pipe(name),
            thread,
        }
    }

    /// A daemon that takes `connections` clients one after another, as the real one takes a client that connects again: the next instance is listening before the
    #[cfg(unix)]
    fn serve_many(connections: usize, script: impl Fn(Peer) + Send + 'static) -> Daemon {
        let path = std::env::temp_dir().join(format!("{}.sock", unique()));
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("the socket binds");
        let socket = path.clone();
        let thread = std::thread::spawn(move || {
            for _ in 0..connections {
                if let Ok((stream, _)) = listener.accept() {
                    script(Peer::Socket(stream));
                }
            }
            let _ = std::fs::remove_file(&socket);
        });
        Daemon {
            endpoint: Endpoint::Socket(path),
            thread,
        }
    }

    #[cfg(windows)]
    fn serve_many(connections: usize, script: impl Fn(Peer) + Send + 'static) -> Daemon {
        use std::os::windows::io::AsRawHandle;
        unsafe extern "system" {
            fn ConnectNamedPipe(
                pipe: *mut core::ffi::c_void,
                overlapped: *mut core::ffi::c_void,
            ) -> i32;
        }
        let name = unique();
        let mut listening: Option<std::fs::File> = Some(create_pipe(&name));
        let pipe_name = name.clone();
        let thread = std::thread::spawn(move || {
            for _ in 0..connections {
                let current = listening.take().expect("an instance is listening");
                // Returns when a client has this instance.
                unsafe { ConnectNamedPipe(current.as_raw_handle(), core::ptr::null_mut()) };
                // The next client's instance exists from here on, before this one closes.
                listening = Some(create_pipe(&pipe_name));
                script(Peer::Pipe(current));
            }
        });
        Daemon {
            endpoint: Endpoint::Pipe(name),
            thread,
        }
    }

    #[cfg(windows)]
    fn create_pipe(name: &str) -> std::fs::File {
        create_pipe_with_instances(name, 255)
    }

    /// Creates a named pipe with `max_instances` (pass `1` to force `ERROR_PIPE_BUSY`).
    #[cfg(windows)]
    fn create_pipe_with_instances(name: &str, max_instances: u32) -> std::fs::File {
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
        let path = format!(r"\\.\pipe\{name}");
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE,
                max_instances,
                64 * 1024,
                64 * 1024,
                0,
                core::ptr::null_mut(),
            )
        };
        assert!(!handle.is_null(), "the pipe instance was created");
        // File takes ownership and closes the pipe on drop.
        unsafe { std::fs::File::from_raw_handle(handle) }
    }

    #[test]
    fn the_source_asks_the_model_for_the_two_halves() {
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&requests);
        let daemon = serve(move |peer| records_the_requests(peer, recorded));
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        assert!(source.connect(), "the daemon is there");
        let _ = source.search("pic: invoice grep:total", 10);

        let model = rgy_launcher::Query::of("pic: invoice grep:total");
        let halves = model.halves();
        assert_eq!(halves.engine(), "type:image invoice");
        assert_eq!(halves.content(), Some("grep:total"));

        let asked = requests.lock().unwrap().clone();
        assert!(
            asked
                .iter()
                .any(|r| r.contains(r#""q":"type:image invoice""#)),
            "the engine was asked in its own words: {asked:?}"
        );
        assert!(
            asked.iter().any(|r| r.contains(r#""q":"grep:total""#)),
            "the content layer was asked with the content part: {asked:?}"
        );
    }

    /// Test daemon returning `first_phase: true` on name searches and logging request order.
    fn answers_in_phases(peer: Peer, log: std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let mut peer = peer;
        while let Ok(request) = peer.read_line() {
            if request.is_empty() {
                break;
            }
            log.lock().unwrap().push(format!("asked: {request}"));
            if request.contains("\"op\":\"status\"") {
                let _ = peer.send(
                    b"{\"op\":\"status\",\"docs\":0,\"event_id\":0,\"catch_up\":\"replayed\",\"tv\":false}\n",
                );
            } else if request.contains("\"op\":\"grep-scoped\"") {
                let _ = peer.send(
                    b"{\"op\":\"grep-files\",\"files\":[{\"path\":\"/a/notes.txt\",\"lines\":[[1,\"total\"]]}],\"took_us\":1}\n",
                );
                let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
            } else {
                let _ = peer.send(
                    b"{\"op\":\"hits\",\"hits\":[{\"path\":\"/a/notes.txt\",\"score\":2},{\"path\":\"/a/other.txt\",\"score\":1}],\"took_us\":1,\"complete\":true,\"first_phase\":true}\n",
                );
                let _ = peer.send(b"{\"op\":\"done\",\"count\":2}\n");
            }
        }
    }

    #[test]
    fn the_names_arrive_before_the_content_pass_reads_the_files() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let recorded = std::sync::Arc::clone(&log);
        let daemon = serve(move |peer| answers_in_phases(peer, recorded));
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        assert!(source.connect(), "the daemon is there");
        let seen = std::sync::Arc::clone(&log);
        source.set_first_phase(Some(Box::new(move |answer: Answer| {
            seen.lock().unwrap().push(format!(
                "phase: paths={:?} partial={}",
                answer.paths, answer.partial
            ));
        })));

        let answer = source.search("invoice grep:total", 1);
        drop(source);
        daemon.join();

        let entries = log.lock().unwrap().clone();
        let phase_at = entries
            .iter()
            .position(|entry| entry.starts_with("phase:"))
            .unwrap_or_else(|| panic!("the sink was told: {entries:?}"));
        let asked_at = entries
            .iter()
            .position(|entry| entry.contains(r#""op":"grep-scoped""#))
            .unwrap_or_else(|| panic!("the content pass was asked: {entries:?}"));
        assert!(
            phase_at < asked_at,
            "the names arrive before the files are read: {entries:?}"
        );
        let search_at = entries
            .iter()
            .position(|entry| entry.contains(r#""op":"search""#))
            .expect("the scope was asked for");
        assert!(
            entries[search_at].contains(r#""phases":true"#),
            "the source asks the daemon for the phase: {}",
            entries[search_at]
        );
        assert!(
            entries[phase_at].contains("partial=true"),
            "the phase says it is one: {}",
            entries[phase_at]
        );
        assert!(
            entries[phase_at].contains("/a/notes.txt") && !entries[phase_at].contains("other"),
            "the phase is trimmed to the caller's limit: {}",
            entries[phase_at]
        );
        assert!(
            entries[asked_at].contains("/a/notes.txt")
                && entries[asked_at].contains("/a/other.txt"),
            "the scope is every name the question chose: {}",
            entries[asked_at]
        );
        assert_eq!(answer.paths, ["/a/notes.txt"]);
        assert_eq!(answer.context(0), "1: total");
        assert!(!answer.partial, "the refinement is the final answer");
    }

    #[test]
    fn a_daemon_that_does_not_mark_the_phase_is_not_shown_early() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let recorded = std::sync::Arc::clone(&log);
        let daemon = serve(move |peer| {
            let mut peer = peer;
            while let Ok(request) = peer.read_line() {
                if request.is_empty() {
                    break;
                }
                recorded.lock().unwrap().push(format!("asked: {request}"));
                if request.contains("\"op\":\"status\"") {
                    let _ = peer.send(
                        b"{\"op\":\"status\",\"docs\":0,\"event_id\":0,\"catch_up\":\"replayed\",\"tv\":false}\n",
                    );
                } else if request.contains("\"op\":\"grep-scoped\"") {
                    let _ = peer.send(
                        b"{\"op\":\"grep-files\",\"files\":[{\"path\":\"/a/notes.txt\",\"lines\":[[1,\"total\"]]}],\"took_us\":1}\n",
                    );
                    let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
                } else {
                    // Legacy frame without `first_phase`.
                    let _ = peer.send(
                        b"{\"op\":\"hits\",\"hits\":[{\"path\":\"/a/notes.txt\",\"score\":2}],\"took_us\":1,\"complete\":true}\n",
                    );
                    let _ = peer.send(b"{\"op\":\"done\",\"count\":1}\n");
                }
            }
        });
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        assert!(source.connect(), "the daemon is there");
        let seen = std::sync::Arc::clone(&log);
        source.set_first_phase(Some(Box::new(move |answer: Answer| {
            seen.lock()
                .unwrap()
                .push(format!("phase: {:?}", answer.paths));
        })));
        let answer = source.search("invoice grep:total", 10);
        drop(source);
        daemon.join();

        let entries = log.lock().unwrap().clone();
        assert!(
            !entries.iter().any(|entry| entry.starts_with("phase:")),
            "a daemon that does not phase shows one answer: {entries:?}"
        );
        assert_eq!(answer.paths, ["/a/notes.txt"], "and it is the answer");
        assert!(!answer.partial);
    }

    #[test]
    fn a_daemon_that_chooses_nothing_is_not_a_daemon_that_is_down() {
        let daemon = serve(answers_with_no_names);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        assert!(source.connect(), "the daemon is there");
        let answer = source.search("invoice grep:zebra", 10);
        assert!(answer.is_empty(), "there was nothing to read");
        let st = source.status();
        assert!(st.borrow().connected, "the daemon is answering");
        let warnings = st.borrow().warnings.clone();
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("no connection to the daemon")),
            "the daemon is up: {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("no result")),
            "the status says the names chose nothing: {warnings:?}"
        );
        drop(source);
        daemon.join();
    }

    #[test]
    fn the_scope_search_says_what_it_warned_about() {
        let daemon = serve(|peer| {
            let mut peer = peer;
            while let Ok(request) = peer.read_line() {
                if request.is_empty() {
                    break;
                }
                if request.contains("\"op\":\"status\"") {
                    let _ = peer.send(
                        b"{\"op\":\"status\",\"docs\":0,\"event_id\":0,\"catch_up\":\"replayed\",\"tv\":false}\n",
                    );
                } else {
                    let _ =
                        peer.send(b"{\"op\":\"warning\",\"message\":\"unknown type: banana\"}\n");
                    let _ = peer.send(b"{\"op\":\"hits\",\"hits\":[],\"took_us\":1}\n");
                    let _ = peer.send(b"{\"op\":\"done\",\"count\":0}\n");
                }
            }
        });
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        assert!(source.connect(), "the daemon is there");
        let _ = source.search("banana grep:zebra", 10);
        let st = source.status();
        let warnings = st.borrow().warnings.clone();
        assert!(
            warnings.iter().any(|w| w.contains("unknown type: banana")),
            "the scope's warning is lost: {warnings:?}"
        );
        drop(source);
        daemon.join();
    }

    #[test]
    fn a_daemon_that_says_nothing_does_not_hold_the_launcher() {
        let daemon = serve(says_nothing);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        let started = std::time::Instant::now();
        let _ = source.connect();
        let waited = started.elapsed();
        assert!(
            waited < std::time::Duration::from_secs(5),
            "the launcher waited for the client's window: {waited:?}"
        );
        let st = source.status();
        assert!(st.borrow().connected, "the daemon is there");
        let warnings = st.borrow().warnings.clone();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("did not answer in time")),
            "the status says the daemon did not answer in time: {warnings:?}"
        );
        drop(source);
        daemon.join();
    }

    #[test]
    fn a_daemon_that_answers_with_an_error_is_not_a_daemon_that_is_down() {
        let daemon = serve(says_an_error);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        let answer = source.search("invoice", 10);
        assert!(answer.is_empty(), "there was no answer");
        let st = source.status();
        assert!(st.borrow().connected, "the daemon is there: it answered");
        let warnings = st.borrow().warnings.clone();
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("no connection to the daemon")),
            "the daemon is not down: {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("o índice está em modo somente-leitura")),
            "the daemon's own sentence is kept: {warnings:?}"
        );
        drop(source);
        daemon.join();
    }

    #[test]
    fn a_daemon_that_is_too_slow_is_not_a_daemon_that_is_down() {
        let daemon = serve(says_nothing);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        let answer = source.search("invoice", 10);
        assert!(answer.is_empty(), "there was no answer");
        let st = source.status();
        assert!(
            st.borrow().connected,
            "the daemon took the connection: it is up and slow"
        );
        let warnings = st.borrow().warnings.clone();
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("no connection to the daemon")),
            "the daemon is not down: {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("did not answer in time")),
            "the status says the daemon did not answer in time: {warnings:?}"
        );
        drop(source);
        daemon.join();
    }

    #[test]
    fn the_message_without_a_daemon_does_not_promise_the_fallback() {
        let source = DaemonSource::new(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-nope.sock")),
            Some(String::from("/usr/bin/rgx")),
            Lang::English,
        );
        let message = source.no_daemon_message();
        assert!(message.contains("no daemon"), "{message}");
        assert!(
            !message.contains("will use rgx"),
            "the message does not promise a search that cannot happen: {message}"
        );
        assert!(
            message.contains("scope"),
            "the scope is what is missing: {message}"
        );
    }

    #[test]
    fn a_connect_failure_keeps_a_daemon_that_is_there_up() {
        #[cfg(windows)]
        let endpoint = Endpoint::Pipe(unique());
        #[cfg(not(windows))]
        let endpoint = Endpoint::Socket(std::path::PathBuf::from(
            "/tmp/rgy-rgxy-connect-failure.sock",
        ));
        let mut source = DaemonSource::new(endpoint, None, Lang::English);
        let st = source.status();

        assert!(source.report_daemon_failure(&std::io::Error::from(std::io::ErrorKind::TimedOut)));
        assert!(st.borrow().connected, "a slow daemon is there");
        assert!(
            st.borrow()
                .warnings
                .iter()
                .any(|w| w.contains("did not answer in time")),
            "the slow daemon says so: {:?}",
            st.borrow().warnings
        );

        assert!(source.report_daemon_failure(&std::io::Error::other("a bad line")));
        assert!(
            st.borrow().connected,
            "a daemon that answered badly is there"
        );
        assert!(
            st.borrow()
                .warnings
                .iter()
                .any(|w| w.contains("answered badly")),
            "the bad answer says so: {:?}",
            st.borrow().warnings
        );

        assert!(!source.report_daemon_failure(&std::io::Error::from(std::io::ErrorKind::NotFound)));
        assert!(!st.borrow().connected, "a daemon that is not there is gone");
        assert!(
            st.borrow()
                .warnings
                .iter()
                .any(|w| w.contains("no connection to the daemon")),
            "the gone daemon says so: {:?}",
            st.borrow().warnings
        );

        assert!(
            !source.report_daemon_failure(&std::io::Error::from(std::io::ErrorKind::Unsupported))
        );
        assert!(
            !st.borrow().connected,
            "there is nothing to reach a daemon over"
        );
    }

    #[test]
    fn a_daemon_that_is_not_there_is_still_gone() {
        #[cfg(windows)]
        let endpoint = Endpoint::Pipe(unique());
        #[cfg(not(windows))]
        let endpoint = Endpoint::Socket(std::path::PathBuf::from(format!(
            "/tmp/rgy-rgxy-no-daemon-{}.sock",
            unique()
        )));
        let mut source = DaemonSource::new(endpoint, None, Lang::English);
        assert!(!source.connect(), "the daemon is not there");
        let st = source.status();
        assert!(st.borrow().asked, "the daemon was asked");
        assert!(!st.borrow().connected, "the daemon is reported as gone");
        let warnings = st.borrow().warnings.clone();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("no connection to the daemon")),
            "the status says there is no daemon: {warnings:?}"
        );
    }

    /// Verifies that a busy pipe (`ERROR_PIPE_BUSY`) times out as `Slow`, not `Gone`.
    #[cfg(windows)]
    #[test]
    fn a_busy_daemon_is_there_and_slow() {
        use std::os::windows::io::AsRawHandle;

        unsafe extern "system" {
            fn ConnectNamedPipe(
                pipe: *mut core::ffi::c_void,
                overlapped: *mut core::ffi::c_void,
            ) -> i32;
        }

        let name = unique();
        let pipe = create_pipe_with_instances(&name, 1);
        let path = format!(r"\\.\pipe\{name}");
        let (done, wait) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            // Hold the only instance until signaled so dropping it does not destroy the pipe.
            unsafe { ConnectNamedPipe(pipe.as_raw_handle(), core::ptr::null_mut()) };
            let _ = wait.recv();
        });
        // Occupy the sole instance so the next connect hits ERROR_PIPE_BUSY.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the only pipe instance is taken by a client");

        let mut source = DaemonSource::with_window(
            Endpoint::Pipe(name),
            None,
            std::time::Duration::from_millis(200),
            Lang::English,
        );
        let started = std::time::Instant::now();
        assert!(
            source.connect(),
            "a busy daemon is not a daemon that is gone"
        );
        let waited = started.elapsed();
        assert!(
            waited >= std::time::Duration::from_millis(100),
            "the connect did not wait out the busy pipe: {waited:?}"
        );
        assert!(
            waited < std::time::Duration::from_secs(5),
            "the connect waited longer than its window: {waited:?}"
        );
        let st = source.status();
        assert!(st.borrow().connected, "the daemon is there and slow");
        let warnings = st.borrow().warnings.clone();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("did not answer in time")),
            "the status says the daemon is slow: {warnings:?}"
        );
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("no connection to the daemon")),
            "the daemon is not gone: {warnings:?}"
        );
        drop(source);
        drop(held);
        done.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn a_failed_fallback_does_not_leave_the_last_answers_status() {
        let dir = std::env::temp_dir().join(format!("rgy-rgxy-fallback-{}", unique()));
        std::fs::create_dir_all(&dir).expect("the test's folder is made");
        let file = dir.join("notes.txt");
        std::fs::write(&file, "total due\n").expect("the test's file is made");
        // Nonexistent binary forces the fallback error path.
        let binary = std::env::temp_dir()
            .join(format!("rgy-no-such-rgx-{}", unique()))
            .to_string_lossy()
            .into_owned();
        let mut source = DaemonSource::new(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-unused.sock")),
            Some(binary.clone()),
            Lang::English,
        );
        {
            let mut st = source.status.borrow_mut();
            st.matches = 12;
            st.layer = Some(Layer::Names);
            st.backend = Some(rgy_launcher::ContentBackend::Daemon);
            st.tv = true;
            st.took_us = 4321;
            st.warnings = vec![String::from("a warning from the last answer")];
        }
        let scope = vec![file.to_string_lossy().into_owned()];
        let answer = source.rgx_content(
            &binary,
            "grep:total",
            &scope,
            10,
            std::time::Duration::from_millis(500),
        );
        assert!(answer.is_empty(), "the fallback did not answer");
        let status = source.status();
        let st = status.borrow();
        assert_eq!(
            st.matches, 0,
            "the last answer's count is still on the line"
        );
        assert_eq!(st.took_us, 0, "the last answer's time is still on the line");
        assert!(
            st.backend.is_none(),
            "the last answer's backend is still on the line: {:?}",
            st.backend
        );
        assert!(
            !st.tv,
            "the last answer's pack store is still on the line: the fallback answered"
        );
        assert_eq!(st.layer, Some(Layer::Content), "the layer is this answer's");
        assert_eq!(st.warnings.len(), 1, "the failure is the only warning");
        assert!(
            !st.warnings[0].contains("a warning from the last answer"),
            "the last answer's warning is still on the line: {:?}",
            st.warnings
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- local name fallback ----------------------------------------------

    fn gone_endpoint() -> Endpoint {
        #[cfg(windows)]
        let endpoint = Endpoint::Pipe(unique());
        #[cfg(not(windows))]
        let endpoint = Endpoint::Socket(std::env::temp_dir().join(format!("{}.sock", unique())));
        endpoint
    }

    fn a_home(tag: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!("{}-{tag}", unique()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        std::fs::create_dir_all(home.join("docs")).expect("the folder is made");
        std::fs::write(home.join("docs").join("invoice-march.txt"), b"x").expect("a file");
        home
    }

    fn local_source(endpoint: Endpoint, home: &std::path::Path) -> DaemonSource {
        DaemonSource::new(endpoint, None, Lang::English)
            .with_fallback(Fallback::Local(home.to_path_buf()))
    }

    #[test]
    fn with_no_daemon_the_names_are_found_in_the_local_scope() {
        let home = a_home("hit");
        let mut source = local_source(gone_endpoint(), &home);
        let answer = source.search("invoice", 10);
        assert_eq!(answer.paths.len(), 1, "{:?}", answer.paths);
        assert!(
            answer.paths[0].ends_with("invoice-march.txt"),
            "{:?}",
            answer.paths
        );
        let st = source.status().borrow().clone();
        assert!(!st.connected, "the daemon is still not there");
        assert!(!st.daemon_missing(), "something answers in its place");
        assert!(st.local_answered());
        assert_eq!(st.layer, Some(Layer::Names));
        assert_eq!(st.matches, 1);
        // `docs` + `invoice-march.txt`; root is excluded.
        assert_eq!(st.indexed, Some(2), "{:?}", st.indexed);
        let said = st.warnings.join(" | ");
        assert!(said.contains("names are searched locally ("), "{said}");
        assert!(said.contains("index built,"), "{said}");
        assert!(
            !said.contains(" ms"),
            "the duration is the status fragment's: {said}"
        );
        assert!(said.contains("content search needs the daemon"), "{said}");
        let opened = st.local.as_ref().and_then(|l| l.opened_in);
        assert!(opened.is_some(), "{:?}", st.local);
        assert!(source.last_scope.is_empty(), "{:?}", source.last_scope);
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn with_no_daemon_a_name_that_is_not_there_is_no_match_and_not_no_daemon() {
        let home = a_home("miss");
        let mut source = local_source(gone_endpoint(), &home);
        let answer = source.search("zzzqqqxxx", 10);
        assert!(answer.is_empty());
        let st = source.status().borrow().clone();
        assert!(st.local_answered(), "an empty answer of a settled index");
        assert!(!st.daemon_missing());
        assert_eq!(st.matches, 0);
        assert!(
            st.warnings[0].contains("names are searched locally ("),
            "{:?}",
            st.warnings
        );
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn the_local_scope_is_said_in_portuguese_too() {
        let home = a_home("pt");
        let mut source = DaemonSource::new(gone_endpoint(), None, Lang::Portuguese)
            .with_fallback(Fallback::Local(home.clone()));
        let _ = source.search("invoice", 10);
        let said = source.status().borrow().clone().warnings.join(" | ");
        assert!(said.contains("buscados localmente ("), "{said}");
        assert!(said.contains("índice construído,"), "{said}");
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn the_scan_is_announced_once_and_a_healthy_daemon_announces_nothing() {
        let phases = Rc::new(RefCell::new(Vec::new()));
        let sink = |p: &Rc<RefCell<Vec<Phase>>>| {
            let p = Rc::clone(p);
            Some(Box::new(move |phase: Phase| p.borrow_mut().push(phase)) as Box<dyn FnMut(Phase)>)
        };

        let home = a_home("progress");
        let mut source = local_source(gone_endpoint(), &home);
        source.set_progress(sink(&phases));
        assert_eq!(source.search("invoice", 10).len(), 1);
        assert_eq!(
            *phases.borrow(),
            vec![Phase::Preparing, Phase::Building, Phase::Searching]
        );
        phases.borrow_mut().clear();
        assert_eq!(source.search("invoice", 10).len(), 1);
        assert!(phases.borrow().is_empty(), "{:?}", phases.borrow());
        assert_eq!(source.status().borrow().clone().layer, Some(Layer::Names));
        assert_eq!(source.layer(), Some(Layer::Names));
        let _ = std::fs::remove_dir_all(home.parent().unwrap());

        let home = a_home("progress-daemon");
        let daemon = serve(answers_with_no_names);
        let mut source = local_source(daemon.endpoint.clone(), &home);
        source.set_progress(sink(&phases));
        phases.borrow_mut().clear();
        let _ = source.search("invoice", 10);
        assert!(
            phases.borrow().is_empty(),
            "a healthy daemon: {:?}",
            phases.borrow()
        );
        drop(source);
        daemon.join();
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn the_local_index_is_opened_by_the_first_question_and_kept() {
        let home = a_home("once");
        let mut source = local_source(gone_endpoint(), &home);
        let notice = source.ask_the_daemon();
        assert_eq!(notice.len(), 1, "{notice:?}");
        assert!(notice[0].contains("not scanned yet"), "{notice:?}");
        assert!(!source.local.as_ref().is_some_and(Local::is_open));
        assert!(source.search("", 10).is_empty());
        assert!(!source.local.as_ref().is_some_and(Local::is_open));
        assert_eq!(source.search("invoice", 10).len(), 1);
        assert!(source.local.as_ref().is_some_and(Local::is_open));
        std::fs::write(home.join("invoice-april.txt"), b"x").expect("a file");
        assert_eq!(
            source.search("invoice", 10).len(),
            1,
            "the snapshot is kept, not scanned per keystroke"
        );
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn a_strict_source_never_falls_back() {
        let home = a_home("strict");
        let mut source = DaemonSource::new(gone_endpoint(), None, Lang::English);
        assert_eq!(source.fallback(), &Fallback::Strict);
        assert!(source.search("invoice", 10).is_empty());
        let st = source.status().borrow().clone();
        assert!(st.local.is_none());
        assert!(source.local.is_none(), "no index was even made");
        assert!(st.daemon_missing());
        assert!(
            st.warnings
                .iter()
                .any(|w| w.contains("no connection to the daemon")),
            "{:?}",
            st.warnings
        );
        assert_eq!(source.ask_the_daemon(), vec![source.no_daemon_message()]);
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn a_daemon_that_is_there_is_preferred_even_when_it_answers_nothing() {
        let home = a_home("prefer");
        let daemon = serve(answers_with_no_names);
        let mut source = local_source(daemon.endpoint.clone(), &home);
        let answer = source.search("invoice", 10);
        assert!(answer.is_empty(), "the daemon's empty answer is the answer");
        let st = source.status().borrow().clone();
        assert!(st.connected);
        assert!(st.local.is_none());
        assert!(source.local.is_none(), "the local index was never made");
        drop(source);
        daemon.join();

        let daemon = serve(move |peer| {
            records_the_requests(peer, std::sync::Arc::new(std::sync::Mutex::new(Vec::new())))
        });
        let mut source = local_source(daemon.endpoint.clone(), &home);
        let answer = source.search("invoice", 10);
        assert_eq!(answer.paths, vec!["/a/notes.txt".to_string()]);
        assert!(source.local.is_none());
        drop(source);
        daemon.join();
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn a_slow_or_badly_answering_daemon_is_not_replaced() {
        let home = a_home("up");
        for script in [says_nothing as fn(Peer), says_an_error as fn(Peer)] {
            let daemon = serve(script);
            let mut source = DaemonSource::with_window(
                daemon.endpoint.clone(),
                None,
                std::time::Duration::from_millis(300),
                Lang::English,
            )
            .with_fallback(Fallback::Local(home.clone()));
            assert!(source.search("invoice", 10).is_empty());
            let st = source.status().borrow().clone();
            assert!(st.connected, "the daemon is there");
            assert!(st.local.is_none(), "{:?}", st.local);
            assert!(source.local.is_none(), "no local index was made");
            drop(source);
            daemon.join();
        }
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn the_daemon_that_comes_back_replaces_the_local_notice() {
        let home = a_home("back");
        let mut source = local_source(gone_endpoint(), &home);
        let _ = source.search("invoice", 10);
        assert!(source.status().borrow().clone().local.is_some());
        let daemon = serve(answers_with_no_names);
        source.endpoint = daemon.endpoint.clone();
        assert!(source.search("invoice", 10).is_empty());
        let st = source.status().borrow().clone();
        assert!(st.connected);
        assert!(st.local.is_none());
        drop(source);
        daemon.join();
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn the_content_layer_does_not_take_the_local_names_as_its_scope() {
        let home = a_home("scope");
        let mut source = local_source(gone_endpoint(), &home);
        assert_eq!(source.search("invoice", 10).len(), 1);
        let answer = source.search("invoice grep:x", 10);
        assert!(answer.is_empty(), "the content layer needs the daemon");
        let st = source.status().borrow().clone();
        assert_eq!(st.layer, Some(Layer::Content));
        assert!(st.backend.is_none(), "{:?}", st.backend);
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    // --- background warm of the local index -------------------------------

    fn settle(source: &mut DaemonSource) {
        for _ in 0..1000 {
            source.poll_warm();
            if source.warm.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the prewarm task never finished");
    }

    fn slow_warm(
        home: &std::path::Path,
        delay: Duration,
        made: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> Option<Prewarm> {
        let (home, made) = (home.to_path_buf(), std::sync::Arc::clone(made));
        Prewarm::start(
            move || {
                made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::sleep(delay);
                Local::new(&home)
            },
            || true,
        )
    }

    #[test]
    fn only_a_missing_daemon_is_proven_absent() {
        let window = Duration::from_millis(300);
        assert!(daemon_is_gone(&gone_endpoint(), window));
        for script in [says_nothing as fn(Peer), says_an_error as fn(Peer)] {
            let daemon = serve(script);
            assert!(
                !daemon_is_gone(&daemon.endpoint, window),
                "the daemon is there"
            );
            daemon.join();
        }
    }

    #[test]
    fn a_prewarmed_index_answers_the_first_question_and_is_kept() {
        let home = a_home("prewarm");
        let mut source = local_source(gone_endpoint(), &home);
        source.prewarm();
        assert!(
            source.warm.is_some(),
            "the task started with no window and no question"
        );
        settle(&mut source);
        assert!(source.local.as_ref().is_some_and(Local::is_open));
        std::fs::write(home.join("invoice-april.txt"), b"x").expect("a file");
        let phases = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&phases);
        source.set_progress(Some(Box::new(move |p| seen.borrow_mut().push(p))));
        assert_eq!(source.search("invoice", 10).len(), 1);
        assert_eq!(source.search("invoice", 10).len(), 1);
        assert!(phases.borrow().is_empty(), "{:?}", phases.borrow());
        let st = source.status().borrow().clone();
        assert!(st.local_answered());
        assert!(
            st.local.as_ref().and_then(|l| l.opened_in).is_some(),
            "{:?}",
            st.local
        );
        assert_eq!(st.layer, Some(Layer::Names));
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn a_question_during_the_warm_waits_for_it_and_does_not_scan_twice() {
        let home = a_home("during");
        let made = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut source = local_source(gone_endpoint(), &home);
        source.warm = slow_warm(&home, Duration::from_millis(500), &made);
        let phases = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&phases);
        source.set_progress(Some(Box::new(move |p| seen.borrow_mut().push(p))));
        let began = Instant::now();
        assert!(source.search("", 10).is_empty());
        assert!(began.elapsed() < Duration::from_millis(400));
        assert_eq!(source.search("invoice", 10).len(), 1);
        assert!(source.warm.is_none(), "the index was taken");
        assert_eq!(made.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            *phases.borrow(),
            vec![Phase::Preparing, Phase::Building, Phase::Searching]
        );
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn a_daemon_that_appears_during_the_warm_wins() {
        let home = a_home("appears");
        let made = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let daemon = serve(says_nothing);
        let mut source = local_source(daemon.endpoint.clone(), &home);
        source.warm = slow_warm(&home, Duration::from_millis(1500), &made);
        let began = Instant::now();
        assert!(
            source.await_warm(),
            "the daemon is there: the question is its"
        );
        assert!(
            began.elapsed() < Duration::from_millis(1200),
            "not the whole warm"
        );
        assert!(source.warm.is_some() && source.local.is_none());
        drop(source);
        daemon.join();
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn the_notice_tells_the_warm_that_is_under_way() {
        let home = a_home("notice");
        let made = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut source = local_source(gone_endpoint(), &home);
        source.warm = slow_warm(&home, Duration::from_millis(3000), &made);
        let said = source.ask_the_daemon().join(" | ");
        assert!(said.contains("index starting in the background"), "{said}");
        assert!(!said.contains("first search"), "{said}");
        assert!(!said.contains("not scanned yet"), "{said}");
        source.warm_phase = Some(Phase::Building);
        for _ in 0..2 {
            let said = source.ask_the_daemon().join(" | ");
            assert!(
                said.contains("building the index in the background"),
                "{said}"
            );
        }
        source.warm_phase = Some(Phase::Preparing);
        let said = source.ask_the_daemon().join(" | ");
        assert!(
            said.contains("preparing the index in the background"),
            "{said}"
        );
        let st = source.status().borrow().clone();
        assert!(!st.local_answered(), "an index being made is not an answer");
        source.lang = Lang::Portuguese;
        let said = source.ask_the_daemon().join(" | ");
        assert!(
            said.contains("a preparar o índice em segundo plano"),
            "{said}"
        );
        let mut plain = local_source(gone_endpoint(), &home);
        let said = plain.ask_the_daemon().join(" | ");
        assert!(said.contains("not scanned yet"), "{said}");
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn a_stale_warm_notice_does_not_override_a_daemon_that_is_up() {
        let home = a_home("notice-up");
        let made = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let daemon = serve(says_nothing);
        let mut source = DaemonSource::with_window(
            daemon.endpoint.clone(),
            None,
            Duration::from_millis(300),
            Lang::English,
        )
        .with_fallback(Fallback::Local(home.clone()));
        source.warm = slow_warm(&home, Duration::from_millis(3000), &made);
        source.warm_phase = Some(Phase::Building);
        let said = source.ask_the_daemon().join(" | ");
        assert!(!said.contains("background"), "{said}");
        assert!(!source.daemon_gone);
        assert!(source.status().borrow().clone().local.is_none());
        drop(source);
        daemon.join();
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn a_present_or_strict_source_never_warms() {
        let home = a_home("never");
        let mut strict = DaemonSource::new(gone_endpoint(), None, Lang::English);
        strict.prewarm();
        assert!(strict.warm.is_none(), "no task for --endpoint");

        let daemon = serve(says_nothing);
        let mut source = local_source(daemon.endpoint.clone(), &home);
        source.prewarm();
        assert!(source.warm.is_some(), "the probe is the task's own");
        settle(&mut source);
        assert!(
            source.local.is_none(),
            "no index was made over a daemon that is up"
        );
        drop(source);
        daemon.join();
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }
}
