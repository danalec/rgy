// SPDX-License-Identifier: Apache-2.0

//! The daemon's answers.
//!
//! The launcher is a **client**: the index lives in the daemon, and a
//! keystroke is a question sent down a pipe. This is the half of the
//! launcher that asks.
//!
//! # The two layers
//!
//! | layer | what the daemon is asked | what it costs |
//! |---|---|---|
//! | names | `search` | a re-rank of a warm index |
//! | content | `grep-scoped`, over the names' paths | reading the files that were chosen |
//!
//! The content layer's **scope** is the name layer's answer: the files are
//! already chosen, and the question is what is inside them. That is the
//! whole performance story of the second layer — a content search over the
//! tree reads the tree, and a content search over two hundred chosen files
//! reads two hundred files.
//!
//! # The connection
//!
//! The client is opened once and kept. A daemon that is not there yet is
//! not a failure: the launcher is a resident program, and the daemon may
//! start a second later — so the connection is made on demand and retried
//! on the next keystroke.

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

/// How many names the content layer reads.
///
/// The scope is a cap, not a promise: the content layer reads the files
/// the name layer chose, and a hundred of them is already more than a
/// person is going to look at.
const SCOPE_LIMIT: usize = 64;

/// The window the launcher gives the daemon to answer in.
///
/// The client's own window is thirty seconds — generous for a program
/// that waits for an answer in the background, and far too long for a
/// search box: thirty seconds of silence is a window that stopped
/// answering the keyboard. Two seconds is long enough for the daemon to
/// answer a warm index (which is microseconds) and for a cold one to be
/// worth waiting for, and short enough that the launcher is still a
/// launcher when the daemon is slow or stuck.
///
/// The launcher asks on a thread of its own, so the window never waits
/// for this budget at all: the budget is what the **worker** gives up.
pub const LAUNCHER_WINDOW: Duration = Duration::from_secs(2);

/// The window the count is asked in.
///
/// The count is a fact about the daemon's index and not the question the
/// user asked, so it gets a window of its own: a daemon that does not
/// answer it in a quarter of a second leaves the count unknown, and an
/// unknown count is a thing the header can say — which is better than a
/// zero that claims an index nobody saw.
const COUNT_WINDOW: Duration = Duration::from_millis(250);

/// What the launcher shows about the last answer.
///
/// It is shared with the window through a cell, because the window reads
/// it *after* the search is over — the answer and the words about the
/// answer are two different moments.
#[derive(Debug, Clone, Default)]
pub struct Status {
    /// The warnings the last answer carried.
    pub warnings: Vec<String>,
    /// How long the daemon took, in microseconds.
    pub took_us: u64,
    /// Which layer answered: the names, or the content.
    ///
    /// `None` when nothing has answered yet: the line under the field
    /// names the layer of the last answer, and a layer of an answer that
    /// never came is a layer the user did not ask about.
    pub layer: Option<Layer>,
    /// Where the content layer's answers come from.
    ///
    /// The backend is the **answer's**: the daemon's answers are the
    /// adapters' answers and the fallback's are the binary's. Deciding it
    /// from "is the daemon up" would say "adaptadores" for an answer the
    /// `rgx` binary produced while the daemon was away.
    ///
    /// `None` when nothing has answered, or when the answer came from the
    /// name layer: the backend is the content layer's, and the name layer
    /// has none.
    pub backend: Option<rgy_launcher::ContentBackend>,
    /// Whether the daemon is there.
    pub connected: bool,
    /// Whether the daemon has been asked at all.
    ///
    /// The line says "no connection to the daemon" about a daemon that is not
    /// there, and not about a daemon nobody has asked about yet.
    pub asked: bool,
    /// Whether the daemon that answered has a pack store (`--tv-dir`).
    ///
    /// The daemon says it has one, and the mark says it beside the answer:
    /// the machine behind the answer carries a content store of its own —
    /// and a daemon with a store answers the content layer **from** it,
    /// because the store searches the corpus whole and the scope filters
    /// what it found. The files are read by a daemon with no store.
    ///
    /// It belongs to the **answer** all the same: an answer the `rgx`
    /// binary produced while the daemon was away came from no daemon at
    /// all, and a mark left over from the daemon's own answer would be a
    /// mark about an answer nobody got.
    pub tv: bool,
    /// How many entries the daemon's index holds.
    ///
    /// It is the daemon's own number — the one its status carries — and
    /// not a count the client made: the client does not walk the tree
    /// and cannot know the size of an index it does not have.
    ///
    /// `None` when the daemon has not said: a daemon that is not there
    /// has no count, and a zero the client invented for it would claim
    /// an empty index nobody ever saw.
    pub indexed: Option<usize>,
    /// How many results there are.
    pub matches: usize,
    /// The local index that is answering the names in the daemon's place.
    ///
    /// `None` whenever the daemon is the one answering, or when nothing has
    /// fallen back: the line that says "no connection to the daemon" is
    /// only silent about a daemon that is missing when this says what is
    /// searched instead.
    pub local: Option<LocalStatus>,
}

impl Status {
    /// Whether the daemon was asked, is not there, and nothing answers in
    /// its place.
    ///
    /// The window refuses the keyboard and the line says "no connection to
    /// the daemon" only then: a local index that answers is not a launcher
    /// without an answer.
    ///
    /// Only the window reads it; the terminal has no keyboard gate.
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "freebsd")),
        allow(dead_code)
    )]
    pub fn daemon_missing(&self) -> bool {
        self.asked && !self.connected && self.local.is_none()
    }

    /// Whether the local index has given its answer, an empty one included.
    ///
    /// The one-shot's wait for a daemon that is still starting ends here: a
    /// settled local answer is the answer, and waiting for a daemon that
    /// may never come only delays it.
    pub fn local_answered(&self) -> bool {
        self.local.as_ref().is_some_and(|local| local.done)
    }
}

/// Whether the daemon is there.
///
/// The three are three different facts about the machine: a daemon that
/// could not be reached is gone, a daemon that took the connection and
/// said nothing in the window is up and slow, and a daemon that took
/// the connection and answered badly is up — it answered, and what it
/// said was wrong. The line that says "no connection to the daemon" under
/// a daemon that is up is a lie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Presence {
    /// The daemon is not there at all.
    Gone,
    /// The daemon is there and did not answer in the window.
    Slow,
    /// The daemon is there and answered badly.
    Answered,
}

/// Why there is no answer.
///
/// The sentence is what the user reads, and the presence says what the
/// failure is: a daemon that did not answer in the window is up and
/// slow, a daemon that answered badly is up, and a daemon that is not
/// there is not there.
struct Failure {
    /// The sentence for the user.
    reason: String,
    /// Whether the daemon is there.
    presence: Presence,
}

impl Failure {
    /// The question the daemon did not answer.
    ///
    /// The daemon's own sentence is kept: it says what happened, in the
    /// daemon's words.
    fn of(reason: &str, e: &std::io::Error) -> Failure {
        Failure {
            reason: format!("{reason}: {e}"),
            presence: presence(e),
        }
    }

    /// The daemon is not there.
    fn gone(reason: String) -> Failure {
        Failure {
            reason,
            presence: Presence::Gone,
        }
    }

    /// The window ran out before the answer did.
    ///
    /// The launcher's own budget is gone, and the daemon may well be there
    /// and busy. Only a daemon that could not be **reached** is gone, and
    /// the window running out is not the daemon being gone: a launcher that
    /// says "no connection to the daemon" about a daemon that is up is
    /// saying a lie, and it drops a connection that is still good.
    fn slow(reason: String) -> Failure {
        Failure {
            reason,
            presence: Presence::Slow,
        }
    }
}

/// Whether the daemon is there, told by what went wrong.
///
/// Only a daemon that could not be **reached** is gone: the pipe that
/// is not there, and the pipe that was closed. Everything else — the
/// daemon's own error, a line that is not an answer, an answer that
/// stops in the middle — is a daemon that IS there and answered badly,
/// and the line that says "no connection to the daemon" about it is a lie.
fn presence(e: &std::io::Error) -> Presence {
    match e.kind() {
        std::io::ErrorKind::TimedOut => Presence::Slow,
        // The daemon that is not there: the pipe that is not there, the
        // pipe that was closed, and the socket that refuses the
        // connection because nobody is listening on it. A socket file
        // left behind by a daemon that died is the common case, and a
        // launcher that calls it "connected" is a launcher that hides
        // the daemon the user has to start.
        std::io::ErrorKind::BrokenPipe
        | std::io::ErrorKind::NotFound
        | std::io::ErrorKind::ConnectionRefused
        | std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::ConnectionAborted => Presence::Gone,
        _ => Presence::Answered,
    }
}

/// The accessors the window's worker needs.
///
/// The window is the only reader: the platforms that have no window do
/// not compile the module that reads them, and a method with no reader
/// is a warning the gate fails on. Windows and Linux both have a window,
/// and both compile the same driver, so both need these accessors.
#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
impl DaemonSource {
    /// Where the daemon is asked.
    ///
    /// The window's worker builds the source that answers, and it needs
    /// to know where to ask: the source the caller made is only a
    /// description of the daemon.
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// The `rgx` binary, when the machine has one.
    pub fn rgx(&self) -> Option<&str> {
        self.rgx.as_deref()
    }

    /// The status, as a copy.
    ///
    /// The copy is what travels to the thread that draws the window:
    /// the status is about the answer, and the answer and the words
    /// about it are two different moments.
    pub fn snapshot(&self) -> Status {
        (*self.status.borrow()).clone()
    }
}

/// What one name question gave the content layer: the scope and what the
/// question warned about.
///
/// The phase that was handed to the sink is not here, and it does not need
/// to be: the caller applies the phase over what it already shows, and the
/// answer this source returns is the content answer that refines it. The
/// scope is every path the name question chose — a scope trimmed to the
/// caller's limit would read fewer files than the answer it refines.
struct Scope {
    /// Every path the scope chose, up to [`SCOPE_LIMIT`].
    paths: Vec<String>,
    /// The scope's own warnings: a word the engine does not know.
    warnings: Vec<String>,
}

/// The answers, from the daemon.
pub struct DaemonSource {
    /// The connection, when there is one.
    client: Option<Client>,
    /// Where the daemon listens.
    endpoint: Endpoint,
    /// The session the daemon knows this window by.
    session: Option<u64>,
    /// The last answer, kept so an empty pattern does not empty the list.
    last: Answer,
    /// The paths of the last name answer.
    ///
    /// This is the scope the `rgx` fallback searches: the files that were
    /// on the screen when the daemon went away. It is never the tree.
    last_scope: Vec<String>,
    /// What the window shows about the answer.
    status: Rc<RefCell<Status>>,
    /// The `rgx` binary, when the machine has one.
    ///
    /// It is the fallback for the content layer: the daemon carries the
    /// same adapters, and when the daemon is not there the binary is
    /// what is left.
    rgx: Option<String>,
    /// The window the caller gives the daemon to answer in.
    ///
    /// The window is the **caller's** and not the source's: the window
    /// that draws cannot wait the client's thirty seconds, and the
    /// command line — which waits in the background — can.
    window: Duration,
    /// The language the launcher is speaking.
    ///
    /// The source says sentences — to the window and to the terminal — and
    /// a sentence is said in the language the user reads.
    lang: Lang,
    /// What happens to the name layer when the daemon is gone.
    fallback: Fallback,
    /// The one local index of this source, opened by the background task
    /// when there is one, otherwise on the first name question that needs
    /// it, and kept for the life of the source.
    local: Option<Local>,
    /// Whether the last failure proved the daemon is not there.
    ///
    /// Only a daemon that could not be **reached** is gone: slow, refusing
    /// and badly answering daemons are up, and an index in this process
    /// would answer over their heads.
    daemon_gone: bool,
    /// Told what the local index is doing before it blocks (the window's
    /// worker uses it to say "Building local index…" while the scan runs).
    /// Never called while the daemon answers, nor for an open index.
    progress: Option<Box<dyn FnMut(Phase)>>,
    /// Told the names as soon as they are in hand, before the content pass
    /// reads them.
    ///
    /// The answer of a content question has two phases, and this is how the
    /// first one reaches the screen: the names are the scope the content
    /// pass reads, and they exist a whole content pass before the answer
    /// does. The answer handed over says it is a first phase
    /// ([`Answer::partial`]), so the caller can show the rows without
    /// calling an empty list an empty result. Never called for a query with
    /// no content half — that name answer *is* the answer — and never
    /// called for a daemon that did not mark the phase: an older daemon
    /// answers in one phase, and a phase invented here would be a phase
    /// nobody asked it for.
    first_phase: Option<FirstPhaseSink>,
    /// The background task that is opening the fallback index, until its
    /// index is adopted or it says there is none. Never set when strict.
    warm: Option<Prewarm>,
    /// The last phase the background task said, kept across polls so the
    /// notice can say it while the task is still working. Only meaningful
    /// while `warm` is set.
    warm_phase: Option<Phase>,
    /// What the daemon said when it answered its status: it has a pack
    /// store (`--tv-dir`).
    ///
    /// The daemon's own fact, and it is learned where the daemon answers:
    /// the question that asks how big its index is carries the mark with
    /// it, so the answer that comes next knows whether the daemon behind
    /// it carries a content store of its own. A source that never asks
    /// does not know, and says nothing.
    pack_store: bool,
    /// Whether this source asks the daemon how big its index is when the
    /// connection opens.
    ///
    /// The count is the **header's** fact: the window's line under the field
    /// and the terminal's footer both say it. A source that prints neither
    /// has no use for it, and asking it is not free: the count has a window
    /// of its own, and a count that answers after that window leaves the
    /// connection spent, so every question after it is refused.
    asks_the_count: bool,
    /// The paths the user starred, as they are when the question is asked.
    ///
    /// A **snapshot** the driver sets before each question
    /// ([`DaemonSource::set_stars`]): the source lives on the thread that
    /// asks, and the set lives on the thread that draws, so the two cannot
    /// share one value. The content layer always reads a starred file, with
    /// no indexing — that is what the star is for.
    stars: Vec<String>,
}

/// How often a question that waits for the warm index asks the daemon again.
const REPROBE_EVERY: Duration = Duration::from_millis(250);

/// What one such probe may spend: only a reachable daemon matters, so a
/// busy one answers "there" at once.
const REPROBE_WINDOW: Duration = Duration::from_millis(100);

/// Whether `endpoint` is proven absent: a connect that failed the way only
/// a missing daemon fails. A connection, a timeout, a refusal that is not
/// "nobody listens", an unsupported transport and a bad answer are all "not
/// proven".
fn daemon_is_gone(endpoint: &Endpoint, window: Duration) -> bool {
    match Client::connect_within(endpoint, Some(Instant::now() + window)) {
        Ok(_) => false,
        Err(e) => presence(&e) == Presence::Gone,
    }
}

impl DaemonSource {
    /// A source that asks the daemon at `endpoint`.
    ///
    /// The window is the **launcher's**: two seconds, which is what a
    /// search box — the window or the terminal interface — can afford to
    /// wait. The command line asks for the client's own window with
    /// [`DaemonSource::with_window`].
    pub fn new(endpoint: Endpoint, rgx: Option<String>, lang: Lang) -> DaemonSource {
        DaemonSource::with_window(endpoint, rgx, LAUNCHER_WINDOW, lang)
    }

    /// The same, with the window the caller asks for.
    ///
    /// The window belongs to the caller: the launcher gives the daemon
    /// two seconds and the command line gives it the client's thirty,
    /// because a program that waits in the background can afford to and
    /// a search box cannot.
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

    /// The paths the user starred, as the next question is to see them.
    ///
    /// The driver owns the set — the window's thread toggles a star and
    /// writes the file — and the source lives on the thread that asks, so
    /// the question carries a snapshot of it down the channel. An empty
    /// snapshot is a machine where nobody starred anything, and it changes
    /// nothing: no second question goes out.
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "freebsd")),
        allow(dead_code)
    )]
    pub fn set_stars(&mut self, paths: Vec<String>) {
        self.stars = paths;
    }

    /// A source that does not ask the daemon how big its index is.
    ///
    /// For the command line's one-shot: it prints paths and the warnings of
    /// the answer, and neither of them is the count. Asking it is not free —
    /// the count has a window of a quarter of a second, and a count that
    /// answers after that window leaves the connection spent, so the
    /// question the user asked is refused with "the daemon did not answer in
    /// time, and the connection cannot be used again". A one-shot has no
    /// second question to recover with: that refusal is the whole command.
    ///
    /// A question about the daemon's index must not cost the question the
    /// user asked, so a source that reads no count does not ask for one.
    pub(crate) fn without_the_count(mut self) -> DaemonSource {
        self.asks_the_count = false;
        self
    }

    /// Whether this source asks the daemon how big its index is.
    ///
    /// The count is the header's fact, and a source that prints no header
    /// has no use for it — while asking for it is not free: the count has
    /// a window of a quarter of a second, and a count that answers after
    /// it leaves the connection spent.
    #[cfg(test)]
    pub(crate) fn asks_the_count(&self) -> bool {
        self.asks_the_count
    }

    /// Open the fallback index in the background, when the default daemon
    /// is proven absent.
    ///
    /// For the resident window's worker, at its start and whether or not the
    /// window is shown. The probe and the scan run on the task's own thread,
    /// so neither stands in front of a query on this one. Nothing happens for
    /// a strict source (`--endpoint`), when an index exists already, or when
    /// the task is already running; the probe finding anything but a missing
    /// daemon ends the task without a scan.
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

    /// Say a phase to whoever listens.
    fn say(&mut self, phase: Phase) {
        if let Some(say) = self.progress.as_mut() {
            say(phase);
        }
    }

    /// Take what the task has finished, without waiting. The last phase it
    /// reached is kept in `warm_phase` while it is still working.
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

    /// Remember a phase of the task. `Searching` is its last word before the
    /// index arrives and names no work, so it does not replace the phase.
    fn note_warm_phase(&mut self, phase: Phase) {
        if phase != Phase::Searching {
            self.warm_phase = Some(phase);
        }
    }

    /// The task is over and gave no index.
    fn end_warm(&mut self) {
        self.warm = None;
        self.warm_phase = None;
    }

    /// The task is over and gave its index: it is the one index.
    fn adopt_warm(&mut self, local: Local) {
        self.local = Some(local);
        self.end_warm();
    }

    /// Wait for the task's index, asking the daemon again while it does.
    ///
    /// Called only after this very question found the daemon absent. `true`
    /// means a daemon is there now and the question belongs to it; the index
    /// is kept either way. One task, one scan: nothing here scans.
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

    /// Where the local index says what it is about to do, or `None`.
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "freebsd", test)),
        allow(dead_code)
    )]
    pub fn set_progress(&mut self, progress: Option<Box<dyn FnMut(Phase)>>) {
        self.progress = progress;
    }

    /// The same source, with a fallback for the name layer.
    ///
    /// Sources are strict until told otherwise: a source built from an
    /// explicit `--endpoint` must never answer from another tree.
    pub fn with_fallback(mut self, fallback: Fallback) -> DaemonSource {
        self.fallback = fallback;
        self
    }

    /// What the launcher does when the daemon is not there.
    ///
    /// The window's worker builds a source of its own from the description
    /// of this one, and the fallback is part of the description: a worker
    /// that did not carry it would be strict whatever the command line said.
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "freebsd", test)),
        allow(dead_code)
    )]
    pub fn fallback(&self) -> &Fallback {
        &self.fallback
    }

    /// The language the launcher is speaking.
    ///
    /// The source says sentences, and the caller that draws them needs to
    /// know in which language they are said.
    ///
    /// The caller is the window, and the window is Windows-only for now:
    /// everywhere else the terminal interface is the launcher, and it is
    /// given the language by the hand that read it. The accessor is
    /// compiled everywhere and called where the window is.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn lang(&self) -> Lang {
        self.lang
    }

    /// The window this source gives the daemon to answer in.
    ///
    /// The window is a property of the caller, and the caller that sets
    /// it is the one that reads it.
    ///
    /// The wait for a daemon that is still starting reads it on every
    /// platform: a wait that does not know what its own budget is cannot
    /// give the daemon what is left of it.
    pub fn window(&self) -> Duration {
        self.window
    }

    /// What the window shows about the last answer.
    pub fn status(&self) -> Rc<RefCell<Status>> {
        Rc::clone(&self.status)
    }

    /// Why the content layer has no answer when the daemon is not there.
    ///
    /// The `rgx` binary is the content layer's fallback, and the fallback
    /// needs a **scope**: the files the daemon's name answer chose. With
    /// no daemon there was no name answer, so there is no scope and the
    /// fallback has nothing to read — the sentence says that instead of
    /// promising a search that cannot happen.
    fn no_content_reason(&self) -> &'static str {
        let text = Text::for_lang(self.lang);
        if self.rgx.is_some() {
            text.rgx_needs_a_name_scope
        } else {
            text.content_needs_the_daemon
        }
    }

    /// The sentence the host shows when there is no daemon.
    ///
    /// The launcher is resident and the daemon may come up later, so the
    /// host says where the daemon is expected — and what the content layer
    /// can do without it, which is: nothing yet. A message that promises
    /// the `rgx` fallback promises a search that needs a scope, and
    /// without the daemon there is no scope to have.
    pub fn no_daemon_message(&self) -> String {
        rgy_launcher::text::fill(
            Text::for_lang(self.lang).no_daemon_in,
            &[&self.endpoint.describe(), self.no_content_reason()],
        )
    }

    /// Use this session id from now on.
    ///
    /// A new window is a new session: the previous window's result set is
    /// not the answer to a new question.
    #[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
    pub fn set_session(&mut self, id: u64) {
        self.session = Some(id);
        if let Some(client) = self.client.as_mut() {
            client.set_session(Some(id));
        }
    }

    /// Connect, and say what the daemon says about itself.
    ///
    /// The status is what tells the window whether there is a pack store:
    /// the content layer answers differently with one, and the user is
    /// told which.
    ///
    /// The window is the **caller's**: the connect is bounded by it, and
    /// a daemon that takes the connection and then says nothing must not
    /// hold the window off the screen. A bounded connect also makes a busy
    /// pipe a timeout: without a deadline the client retries a busy pipe
    /// and comes back with the raw `ERROR_PIPE_BUSY`, which says nothing
    /// about whether the daemon is there.
    ///
    /// `false` only when the daemon is not there at all. A daemon that is
    /// there and slow, or that answered badly, is **there**: the returned
    /// bool is about the daemon and not about the socket, and the warning
    /// says which of the three it was.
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
        // The status is a separate question: a daemon that answers it is
        // a daemon that is up.
        let status = match self.client.as_mut() {
            Some(client) => client.status_within(self.window),
            None => return false,
        };
        match status {
            Ok(status) => {
                let mut st = self.status.borrow_mut();
                st.asked = true;
                st.connected = true;
                // The daemon answers again: nothing is searched in its
                // place any more.
                st.local = None;
                self.daemon_gone = false;
                // The daemon's own fact about its pack store. It is the
                // daemon's and not the answer's: the mark on the line is
                // put by the answer the daemon gives, and this is what
                // that answer will carry.
                self.pack_store = status.tv;
                // The count is the daemon's own: how many entries its
                // index holds. The terminal's header shows it, and the
                // header would say "0" about an index of a thousand
                // entries if the client answered for a daemon that did
                // not.
                st.indexed = Some(status.docs);
                // The warning of the failure that is over: a daemon that
                // is there does not carry the sentence that said it was
                // not.
                st.warnings.clear();
                // The daemon says whether the tree is still followed. A
                // feed that died leaves it answering on a snapshot, and a
                // window that says "the daemon is there" is telling the
                // user that a live tree is behind it.
                if let Some(why) = feed_warning(status.feed, self.lang) {
                    st.warnings.push(why);
                }
                // The status answer carries two more facts — where the
                // journal is, and whether the index caught up by
                // replaying the journal or by walking the tree again —
                // and the window does not draw them.
                //
                // It does not draw them because there is no word for them:
                // the vocabulary is the launcher's
                // (`crates/launcher/src/text.rs`), it speaks two languages,
                // and a sentence written here would be English-only in a
                // launcher that is not. A number with no word to sit in is
                // a number nobody sees, so the facts are read by the client
                // and are on the wire for whoever asks for them; the window
                // draws them when the vocabulary has the words — and the
                // count is drawn, because the vocabulary has its words
                // now.
                //
                // The feed is the exception that proves the rule: it has a
                // word — "the tree is no longer followed by the daemon" —
                // and it is drawn, because a daemon on a dead feed is a
                // thing the user has to know about.
            }
            Err(e) => {
                // The connection is dropped: the answer may still be on
                // its way, and a late answer would be read as the answer
                // to the next question.
                self.client = None;
                // Three facts and not two: the status question failed the
                // same way a connect can, and the daemon's presence is
                // what the returned bool answers.
                return self.report_daemon_failure(&e);
            }
        }
        true
    }

    /// A connect or a status question failed: say what it says about the
    /// daemon, and answer whether the daemon is there.
    ///
    /// Three facts, not two. Only a daemon that could not be **reached**
    /// is gone; a pipe that stayed busy until the window ran out is a
    /// timeout, and a timeout is a daemon that is up and slow; anything
    /// else is a daemon that is there and answered badly. The line that
    /// says "no connection to the daemon" under the last two is a lie,
    /// and the `connected` flag is what the window's keyboard reads:
    /// clearing it refuses every character over a daemon that is up.
    ///
    /// The returned bool answers "is the daemon there", not "did the
    /// socket open": the caller of `connect()` takes it as the word on
    /// whether to say `no_daemon_message()`.
    ///
    /// The one exception to `presence()` is a transport this platform
    /// cannot open (a unix socket on Windows, a named pipe on unix).
    /// That is not a daemon that answered badly: there is no transport
    /// to reach one over, so the launcher says where the daemon is
    /// expected, exactly as the search path's connect failure does.
    fn report_daemon_failure(&mut self, e: &std::io::Error) -> bool {
        let presence = if e.kind() == std::io::ErrorKind::Unsupported {
            Presence::Gone
        } else {
            presence(e)
        };
        // Proven gone is narrower than the sentence: a transport this
        // platform cannot open is said as "no daemon", but it proves
        // nothing about a daemon, so nothing falls back over it.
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

    /// Ask the daemon who it is, and say what it said.
    ///
    /// The sentences are the ones the caller shows the user: the
    /// daemon's own when it is not there, and what the daemon said when
    /// it is there but slow. Nothing when the daemon is there and
    /// answering.
    pub fn ask_the_daemon(&mut self) -> Vec<String> {
        if self.connect() {
            self.status.borrow().warnings.clone()
        } else if self.may_fall_back().is_some() {
            // The daemon is proven gone and the names are searched here:
            // the sentence says where, and how old the index is. Nothing
            // is scanned to say it. The warnings about the last local
            // answer (a cut list, a filter that did not parse) are kept:
            // the window asks again every second, and a notice that wiped
            // them would take them off the line a moment after they came.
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

    /// Whether the names may be searched in this process now.
    ///
    /// Only when the daemon is **proven** gone, and only when the caller
    /// allowed it: an explicit `--endpoint` is strict.
    fn may_fall_back(&self) -> Option<std::path::PathBuf> {
        match &self.fallback {
            Fallback::Local(root) if self.daemon_gone => Some(root.clone()),
            _ => None,
        }
    }

    /// Say what is searched in the daemon's place, and return the sentence.
    ///
    /// `None` when nothing falls back. The sentence is the notice the
    /// window and the terminal already show for a missing daemon, now
    /// saying the scope and the snapshot; `extra` are the warnings about
    /// the answer itself.
    fn announce_local(&mut self, extra: Vec<String>) -> Option<String> {
        let root = self.may_fall_back()?;
        // A finished background index is what the line describes.
        self.poll_warm();
        let warming = self.warm.is_some();
        let phase = self.warm_phase;
        let local = self.local.get_or_insert_with(|| Local::new(&root));
        let mut shown = local.status(self.lang);
        if warming && !shown.done {
            // The scan is already under way in the background: the line says
            // the phase the task reached, and never that the first search
            // will build what is being built. No phase yet is the task still
            // starting (it checks for the daemon first).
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

    /// The names, from the index in this process.
    ///
    /// The index is opened by the background task when there is one, and
    /// otherwise by the first real question; never again either way: an
    /// empty field is not a question and scans nothing. The content layer's
    /// scope is **not** touched — a local name result is not a scope the
    /// daemon chose.
    fn local_names(&mut self, query: &str, limit: usize) -> Answer {
        let Some(root) = self.may_fall_back() else {
            return Answer::empty();
        };
        let asked = !query.trim().is_empty();
        // The daemon was just found absent. A background index that is
        // finished is taken as it is; one that is still being made is waited
        // for instead of scanned a second time, and a daemon that appears in
        // the meantime answers the question. This is a loop and not a call
        // back into `search_names`: every pass waits for the task (at least
        // a re-probe period) and the task ends, so the stack never grows
        // under a daemon that comes and goes.
        if asked {
            self.poll_warm();
            while self.warm.is_some() {
                if let Some(phase) = self.warm_phase {
                    self.say(phase);
                }
                if !self.await_warm() {
                    break;
                }
                // A daemon answered the probe: it has priority, over a fresh
                // connection of its own.
                if let Some(answer) = self.names_from_daemon(query, limit) {
                    return answer;
                }
                if !self.daemon_gone {
                    // Slow, refusing or answering badly: it is up, and
                    // nothing is searched here over it.
                    return Answer::empty();
                }
                // Gone again: the same task is still the wait.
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
        // The query's own time starts here: opening the index is the build,
        // reported apart in the local status, and never in the meter.
        let started = Instant::now();
        let (answer, notes) = match (&self.local, ready) {
            (Some(local), true) => local.answer(query, limit),
            _ => (Answer::empty(), Vec::new()),
        };
        let took_us = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        // The screen is local now, and the content layer's scope is the
        // daemon's alone.
        self.last_scope.clear();
        self.last = answer.clone();
        self.announce_local(notes);
        let mut st = self.status.borrow_mut();
        st.took_us = took_us;
        st.layer = Some(Layer::Names);
        // The name layer has no backend and no pack store: the content
        // layer's facts are not the name layer's.
        st.backend = None;
        st.tv = false;
        st.matches = answer.len();
        answer
    }

    /// The window, for the searches that follow.
    ///
    /// The caller's own budget: a wait that has less than a window left
    /// gives the daemon what is left of it, so the wait is bounded by the
    /// deadline and not by the deadline plus one more search.
    pub(crate) fn set_window(&mut self, window: Duration) {
        self.window = window;
    }

    /// The connection, made on demand, inside the caller's window.
    ///
    /// The deadline is the budget of the **whole** answer, and the connect
    /// is part of the answer: a pipe that stayed busy for the whole window
    /// is a window spent before the question was asked. So the connect is
    /// measured against the deadline, and so is the count question that
    /// follows it -- the count is a fact about the daemon's index and not
    /// the question the user asked, and it does not get a window of its own
    /// when the caller's window is the one that is left.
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
            // The daemon is here, so it can be asked how big its index
            // is. The question is asked once — when the connection opens
            // — and in a window of its own: a daemon that is not there
            // when the launcher starts can be there by the first
            // keystroke, and the header has to learn the count then. A
            // source that reads no count does not ask: the count's window
            // is a quarter of a second, and a count that answers after it
            // leaves the connection spent.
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

    /// The connect failed, and what that says about the daemon.
    ///
    /// A connect that failed is a daemon that could not be **reached**,
    /// and that is one fact: the line says "no connection to the daemon",
    /// and the flag is cleared. The one exception is a connect that ran
    /// out of time: the pipe was busy, which means the daemon is there and
    /// the window was spent waiting for it — so the daemon is up and slow,
    /// and a launcher that says "no connection to the daemon" about it is
    /// saying a lie.
    ///
    /// A daemon that answered badly cannot be a fact a connect knows: it
    /// never got to answer.
    fn report_connect_failure(&mut self, e: &std::io::Error) {
        // Proven gone: the pipe or the socket is not there, or nobody is
        // listening on it. Not a timeout, not a refusal, not a bad answer.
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

    /// Ask the daemon how many entries its index holds.
    ///
    /// The number is the daemon's own answer: the client does not walk
    /// the tree and cannot know the size of an index it does not have.
    ///
    /// A daemon that does not answer in the window leaves the count
    /// unknown, and the unknown count stays unknown — it is not a zero,
    /// and it is not a number the client made up.
    ///
    /// The connection is NOT dropped when the count question fails. The
    /// question the user asked is still worth asking, and the connection
    /// is the only way to ask it: a launcher that throws the connection
    /// away after a question about the daemon's index has to open a new
    /// one, and a daemon that is up and slow may not take a second
    /// connection while it holds the first. The client knows when the
    /// connection is spent, and it refuses the questions after it — and
    /// that refusal is a timeout, which is what the daemon is.
    fn learn_the_count(&mut self, deadline: Option<Instant>) {
        // The count gets the window it is given, and no more: the caller's
        // window is the budget of the whole answer, and the count is not
        // the question the user asked.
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
            // The daemon's own fact about its pack store, learned in the
            // same question as the count: the answer that comes next is
            // the daemon's, and the mark beside it is the daemon's. A
            // source that never asks does not know, and says nothing.
            self.pack_store = status.tv;
            self.status.borrow_mut().indexed = Some(status.docs);
        }
    }

    /// The answer failed: the connection is dropped, and the sentence is
    /// kept for the window.
    ///
    /// A daemon that did not answer in the window is **up and slow**, not
    /// gone: the line that says "no connection to the daemon" under a daemon
    /// that is up is a lie, and the count, the layer and the time of the
    /// last answer still belong to the line.
    fn fail(&mut self, failure: &Failure) {
        self.client = None;
        self.daemon_gone = failure.presence == Presence::Gone;
        let mut st = self.status.borrow_mut();
        st.asked = true;
        // A daemon that answered badly is there: only the one that
        // could not be reached is gone.
        st.connected = failure.presence != Presence::Gone;
        st.warnings = vec![failure.reason.clone()];
    }

    /// The names the content layer reads.
    ///
    /// The search is made **without** the session: the session belongs to
    /// the window's own question, and a scope search that shared it would
    /// make the daemon re-rank the window's results against the scope.
    ///
    /// The argument is the query in the **engine's** words — the caller
    /// asks the model for it, and the model does the rewrite. The
    /// engine fails closed on a word it does not know, so a scope sent as
    /// `doc:` comes back empty and the content layer answers "nothing
    /// found" for a file that is on the disk.
    ///
    /// The window is the **caller's**: a scope that takes thirty seconds
    /// is a window that stopped answering the keyboard.
    ///
    /// `Err` is the daemon's reason. A daemon that stopped answering is
    /// not a daemon that chose nothing, and the caller has to say which
    /// one it was.
    /// The scope the content pass reads, and the phase that chose it.
    ///
    /// Three things come back from one question, and they are three
    /// different things: the **phase** (the names trimmed to the caller's
    /// limit, marked `partial`, and handed to the sink when there is one),
    /// the **paths** the content pass reads (every name the scope chose, up
    /// to [`SCOPE_LIMIT`] — the scope is a selection, not an answer, so the
    /// caller's limit does not cut it), and the scope's own warnings.
    fn scope(
        &mut self,
        engine_query: &str,
        limit: usize,
        window: Duration,
    ) -> Result<Scope, Failure> {
        // The session that is saved is the one the daemon named, and the
        // daemon names one when the request does not carry one. The client
        // keeps the name it was given, and the daemon takes it back — the
        // ids the daemon hands out are unguessable, so the name is a
        // capability and not a claim on somebody else's answer. Saving the
        // window's own id instead would throw that name away — the
        // window's id is None on the platforms where the launcher does not
        // choose one — and the next keystroke would start a new session
        // instead of re-ranking this answer.
        let saved = self.client.as_ref().and_then(|c| c.session());
        if let Some(client) = self.client.as_mut() {
            client.set_session(None);
        }
        // The question is asked **in phases**: the names are the first
        // phase of the answer, and the daemon is asked to say so. A daemon
        // that does not know the flag answers the one-phase answer it
        // always answered, and its answer is not shown early — there is no
        // refinement coming from a daemon that did not promise one.
        let answer = match self.client.as_mut() {
            Some(client) => client
                .search_phased_within(engine_query, SCOPE_LIMIT, window)
                .map(|out| {
                    // The warnings come back with the scope. The scope was
                    // chosen with the **name** half of the question, and a
                    // word the engine does not know is said here and
                    // nowhere else: the content answer is about the other
                    // half and cannot say it.
                    //
                    // The scope's own cap is not a warning: the scope is a
                    // selection, and the answer that is on the screen is
                    // the content one — which says whether it is whole.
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
        // Only a daemon that marked the frame as the first phase is shown
        // early. The mark is the daemon's promise that a refinement is
        // coming; without it the names are the answer, and a phase claim
        // here would be this source's invention.
        if marked {
            phase.partial = true;
            {
                // The phase's own status: the name layer answered, so the
                // line under the field says names — and the count is the
                // phase's, which a caller must not read as the total of the
                // final answer ([`Answer::partial`] says so).
                //
                // The limit's sentence is not said here: a first phase does
                // not claim to be whole, and the answer that does come says
                // what it says about itself.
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
                // The phase is handed over once: the sink applies it, and
                // the answer this call returns is the refinement.
                sink(phase);
            }
        }
        Ok(Scope { paths, warnings })
    }

    /// The names, from the daemon, and from the local index only when the
    /// daemon is proven gone.
    fn search_names(&mut self, query: &str, limit: usize) -> Answer {
        match self.names_from_daemon(query, limit) {
            Some(answer) => answer,
            // The daemon could not be reached, or failed in the middle of
            // the question; its status is recorded. Only a daemon proven gone
            // hands the names to the local index; a slow or refusing one
            // keeps the empty answer and its own sentence.
            None => self.local_names(query, limit),
        }
    }

    /// The names, from the daemon alone: `None` when it could not answer
    /// (what that says about it is in `daemon_gone` and the status).
    fn names_from_daemon(&mut self, query: &str, limit: usize) -> Option<Answer> {
        let window = self.window;
        // The deadline is taken before the connect: the connect is part of
        // the answer, and a window that starts after it is a window that
        // stops answering for longer than the window it was given.
        let deadline = Instant::now() + window;
        let client = self.client_within(Some(deadline))?;
        match client.search_within(query, limit, left(deadline)) {
            Ok(outcome) => {
                let answer = Answer {
                    paths: outcome.hits.iter().map(|h| h.path.clone()).collect(),
                    spans: outcome.hits.iter().map(|h| h.span.clone()).collect(),
                    contexts: Vec::new(),
                    // The name layer answers names: there is no line to
                    // point at, and a number here would be a guess.
                    lines: Vec::new(),
                    // The daemon says which hits are folders; the path
                    // does not, and a folder shown with a file's icon is
                    // the wrong picture of the thing.
                    folders: outcome.hits.iter().map(|h| h.folder).collect(),
                    clouds: outcome.hits.iter().map(|h| h.cloud).collect(),
                    // A name query with no content half is answered by
                    // this one answer: nothing refines it, so it is not a
                    // phase.
                    partial: false,
                };
                {
                    let mut st = self.status.borrow_mut();
                    st.connected = true;
                    // The daemon's own warnings, and the sentence for an
                    // answer that is not whole: the list on the screen is
                    // the whole answer, or it is a page of a longer one,
                    // and the window has to say which.
                    st.warnings = name_warnings(&outcome);
                    st.took_us = outcome.took_us;
                    st.layer = Some(Layer::Names);
                    // The name layer has no backend and no pack store: the
                    // content layer's facts are not the name layer's, and a
                    // mark left over from the content answer would be a
                    // mark about an answer nobody got.
                    st.backend = None;
                    st.tv = false;
                    st.matches = answer.len();
                    st.local = None;
                }
                // The scope the fallback will use if the daemon goes away.
                self.last_scope = answer.paths.clone();
                self.last = answer.clone();
                Some(answer)
            }
            Err(e) => {
                self.fail(&Failure::of(
                    Text::for_lang(self.lang).name_search_failed,
                    &e,
                ));
                // A daemon that went away in the middle of the question is
                // gone (`fail` says so); one that answered badly is not.
                None
            }
        }
    }

    /// The contents, from the daemon, over the scope the names chose.
    ///
    /// The daemon first, and the `rgx` binary second: the daemon's index
    /// is warm and its scope is two hundred files, while the binary has to
    /// be started and has to walk what it is given.
    ///
    /// `engine_names` is the scope: the **name** part of the query in the
    /// **engine's** words, and empty means the **whole tree** — the
    /// daemon's own content engine answers that one, the pack store when
    /// there is one and the trigram index when there is not.
    ///
    /// The rewrite is the model's: the launcher's short words become the
    /// engine's, and the engine fails closed on a word it does not know —
    /// so a scope sent as `pic:` comes back empty and the content layer
    /// answers "nothing found" for a file that is on the disk.
    ///
    /// `content` is the content part as the user typed it. It is rebuilt
    /// here, in the engine's words, before anything goes on the wire.
    ///
    /// The window is the budget of the **whole** answer: the scope, the
    /// files and the fallback share it, so the window never stops
    /// answering for longer than the window it was given.
    fn search_content(&mut self, engine_names: &str, content: &str, limit: usize) -> Answer {
        // The daemon is asked in the **engine's** words: the canonical
        // prefix and the pattern as one unit. The engine's filter names
        // are exact and a word it does not know fails closed, and a
        // filter takes one word of the query — so the launcher's own
        // spelling and the launcher's own pattern have to be rebuilt
        // before they go on the wire.
        //
        // The fallback reads the same string, so the byte grep and the
        // daemon answer the same question.
        let content = rgy_launcher::layer::engine_content(content);
        // The window is the budget of the whole answer: the scope, the
        // files and the fallback share it. A window that answered the
        // scope in two seconds and then waited two more for the files
        // is a window that stopped answering for four.
        let deadline = Instant::now() + self.window;
        // The daemon first, connected on demand: the launcher is resident
        // and the daemon may have come up since the last keystroke. The
        // connect is inside the window: it is part of the answer.
        let connected = self.client_within(Some(deadline)).is_some();
        // The scope is the names part of the query, in the **engine's**
        // words: the model did the rewrite, and the engine fails closed
        // on a word it does not know.
        //
        // The failure, when there is one, is the reason the content layer
        // has no answer: a daemon that stopped answering is not a daemon
        // that chose nothing.
        let mut failure: Option<Failure> = None;
        let mut scope = Vec::new();
        // The scope that failed is not a scope with nothing in it: the
        // daemon died while choosing it, and the fallback has the last
        // one to work on.
        let mut scope_failed = false;
        // What the scope's own answer said. The scope is chosen with the
        // name half of the question, so a word the engine does not know
        // is said here and nowhere else.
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
                // The whole tree: the daemon's own content engine.
                match self.whole_tree_content(&content, limit, left(deadline)) {
                    Ok(answer) => {
                        // A starred file is read whatever the engine's own
                        // answer was: a second, scoped question over exactly
                        // the starred paths, and its hits go after the
                        // engine's.
                        return self.with_the_starred_files(answer, &content, limit, deadline);
                    }
                    Err(reason) => {
                        self.fail(&reason);
                        failure = Some(reason);
                    }
                }
            } else if !scope.is_empty() || !self.stars.is_empty() {
                // The scope the daemon reads is the names' and the starred
                // paths: a star is always searched by the content layer,
                // with no indexing.
                let scope = crate::rgx::scope_with_stars(&scope, &self.stars);
                match self.daemon_content(&content, &scope, &scope_warnings, limit, left(deadline))
                {
                    Ok(answer) => return answer,
                    Err(reason) => {
                        // The daemon answered with a failure: the fallback
                        // below may still answer, and a launcher that says
                        // "no results" when the machine can answer is a
                        // launcher that lies.
                        self.fail(&reason);
                        failure = Some(reason);
                    }
                }
            }
        }
        // The fallback: the `rgx` binary, over the scope the names chose.
        //
        // The scope is the one **this** query chose. The last one — the
        // files that were on the screen when the daemon went away — is
        // only used when the daemon is not there at all: a launcher that
        // answers the previous question when the current one has no scope
        // is a launcher that lies.
        //
        // It is not the whole tree either: a content search over a tree is
        // a walk, and a launcher that blocks the window for minutes is a
        // launcher nobody uses.
        let scope = if connected && !scope_failed {
            scope
        } else {
            self.last_scope.clone()
        };
        // The starred paths are read whatever the scope was, for the reason
        // the daemon's own question reads them: a star is a file the content
        // layer always reads, with no indexing.
        let scope = crate::rgx::scope_with_stars(&scope, &self.stars);
        if !scope.is_empty()
            && let Some(binary) = self.rgx.clone()
        {
            let window = left(deadline);
            if window.is_zero() {
                // The window is the budget of the whole answer and it is
                // gone: the fallback would be a process started with no
                // time to answer, and the sentence says what happened.
                //
                // The daemon is not gone, though: the launcher's own budget
                // ran out, and the daemon may well be there and busy. Only a
                // daemon that could not be reached is gone, so the flag
                // survives and the connection is not thrown away.
                let reason = Failure::slow(String::from(Text::for_lang(self.lang).no_time_for_rgx));
                self.fail(&reason);
                failure = Some(reason);
            } else {
                return self.rgx_content(&binary, &content, &scope, limit, window);
            }
        }
        // Nothing answered, and the status says why. The reason is one of
        // three, and they are three different facts about the machine: the
        // daemon failed while answering, the daemon is not there, or the
        // daemon is there and the name part chose nothing to read.
        let daemon_up = self.status.borrow().connected;
        let (connected, warning) = match failure {
            // The daemon's own sentence is the reason: it failed, and this
            // function did not. A daemon that is slow is not a daemon that
            // is gone, and the line says which one it was.
            Some(reason) => (reason.presence != Presence::Gone, reason.reason),
            // The daemon is up and answering: the name part chose nothing,
            // so there was nothing to read. Saying the daemon is down here
            // would be a lie — it is answering.
            None if daemon_up => (
                true,
                String::from(Text::for_lang(self.lang).no_files_to_read),
            ),
            // The daemon is not there. Its own reason is kept — it says
            // what went wrong — and the content layer's reason is added
            // when there is none: the fallback needs a scope, and a scope
            // comes from the daemon's name answer.
            None => {
                let warning = match self.status.borrow().warnings.first() {
                    Some(reason) => reason.clone(),
                    None => self.no_content_reason().to_string(),
                };
                (false, warning)
            }
        };
        // Nothing answered: the same empty-answer state every exit of the
        // fallback starts from. The count, the layer, the backend and the
        // time of the previous answer do not belong to this one.
        self.reset_answer_status();
        let mut st = self.status.borrow_mut();
        st.connected = connected;
        // The scope's warnings first: they say why the scope was empty,
        // and the reason below says what the content layer did about it.
        let mut warnings = scope_warnings;
        warnings.push(warning);
        st.warnings = warnings;
        Answer::empty()
    }

    /// The content answer over the **whole tree**.
    ///
    /// The daemon's own content engine answers it: the pack store when
    /// the daemon was started with one, and the trigram index when it was
    /// not. It is the answer to "which files say this", with no scope.
    ///
    /// The window is the **caller's**: the answer reads the tree, and a
    /// window that waits thirty seconds for it is a window that stopped
    /// answering the keyboard.
    ///
    /// `Err` is the daemon's reason: the caller drops the connection and
    /// says it.
    fn content_options(content: &str) -> (bool, bool) {
        let mode = rgy_launcher::layer::content_mode(content).map(|(m, _)| m);
        let dot_all = matches!(mode, Some(rgy_launcher::layer::ContentMode::DotAll));
        let multiline = dot_all
            || matches!(mode, Some(rgy_launcher::layer::ContentMode::Multiline))
            || content.contains('\n');
        (multiline, dot_all)
    }

    fn whole_tree_content(
        &mut self,
        content: &str,
        limit: usize,
        window: Duration,
    ) -> Result<Answer, Failure> {
        let (multiline, dot_all) = Self::content_options(content);
        // The connect is inside the window the caller gave: the window is
        // the budget of the whole answer, and the connect is part of it.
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
            // A content answer is a list of files: the content layer reads
            // files, and a folder has no lines to show.
            folders: Vec::new(),
            clouds: Vec::new(),
            // The content answer is the answer: it refines the name
            // phase and nothing refines it.
            partial: false,
        };
        {
            let mut st = self.status.borrow_mut();
            st.connected = true;
            st.warnings = content_warnings(&outcome);
            st.took_us = outcome.took_us;
            st.layer = Some(Layer::Content);
            // The backend is the answer's: this one came from the daemon.
            st.backend = Some(rgy_launcher::ContentBackend::Daemon);
            st.tv = self.pack_store;
            st.matches = answer.len();
        }
        self.last = answer.clone();
        Ok(answer)
    }

    /// The whole-tree answer with the starred files read as well.
    ///
    /// A whole-tree question has no scope for a star to join, so the starred
    /// paths get a **second, scoped** question of their own — the same
    /// question over exactly those files, with no index behind it — and its
    /// hits go after the engine's, de-duplicated by path. The engine's order
    /// is the ranking: a star is not a score, and the files it made visible
    /// come after the ones the engine itself answered with.
    ///
    /// The first answer stands whatever the second one does. A second
    /// question that fails is said in the warnings and the answer the user
    /// already has is not thrown away for it — the starred files are an
    /// addition, not the answer.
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
        // The second question overwrites the status, so the engine's own
        // warnings and time are kept: they are about the answer the user is
        // reading.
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
                // A daemon that failed is a fact about the machine, and the
                // launcher says it; the answer it had already given is kept.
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

    /// The content answer, from the daemon.
    ///
    /// The window is the **launcher's**, as everywhere else on the content
    /// path: the answer reads the files of the scope, and the window that
    /// waits for it is the one that draws.
    ///
    /// `Err` is the daemon's reason: the caller drops the connection, says
    /// it, and tries the fallback.
    fn daemon_content(
        &mut self,
        content: &str,
        scope: &[String],
        scope_warnings: &[String],
        limit: usize,
        window: Duration,
    ) -> Result<Answer, Failure> {
        let (multiline, dot_all) = Self::content_options(content);
        // The connect is inside the window the caller gave: the window is
        // the budget of the whole answer, and the connect is part of it.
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
            // A content answer is a list of files: the content layer reads
            // files, and a folder has no lines to show.
            folders: Vec::new(),
            clouds: Vec::new(),
            // The daemon's content answer refines the phase the scope
            // chose; it is the answer itself.
            partial: false,
        };
        {
            let mut st = self.status.borrow_mut();
            st.connected = true;
            // The scope's warnings and the content answer's: the scope was
            // chosen with the name half of the question and the answer
            // comes from the content half, and the user asked both.
            let mut warnings = scope_warnings.to_vec();
            warnings.extend(content_warnings(&outcome));
            st.warnings = warnings;
            st.took_us = outcome.took_us;
            st.layer = Some(Layer::Content);
            // The backend is the answer's: this one came from the daemon.
            st.backend = Some(rgy_launcher::ContentBackend::Daemon);
            // The daemon answered, so the mark is the daemon's: it says it
            // has a pack store, and a daemon with a store answers the
            // content layer from it — the scope filters what the store
            // searched.
            st.tv = self.pack_store;
            st.matches = answer.len();
        }
        self.last = answer.clone();
        Ok(answer)
    }

    /// The status of an answer that has not come back.
    ///
    /// Every field the status line prints belongs to the **last answer**:
    /// the count, the layer, the backend and the time. An exit that leaves
    /// one of them from the answer before it prints, say, "12 results"
    /// over an empty list. Every exit of the content path starts here, so
    /// the line always says what the rows on the screen say.
    fn reset_answer_status(&self) {
        let mut st = self.status.borrow_mut();
        st.warnings.clear();
        st.took_us = 0;
        st.layer = Some(Layer::Content);
        st.backend = None;
        // The mark belongs to the answer, and this answer has not come
        // from the daemon: a mark left over from the daemon's own answer
        // would be a mark about an answer nobody got.
        st.tv = false;
        st.matches = 0;
    }

    /// The content answer, from the `rgx` binary.
    ///
    /// The scope is the files the names chose — never the tree. The binary
    /// is a fallback for a daemon that went away, and the point of a
    /// fallback is to answer the question that was asked, not a bigger one.
    fn rgx_content(
        &mut self,
        binary: &str,
        content: &str,
        scope: &[String],
        limit: usize,
        window: Duration,
    ) -> Answer {
        // Both exits — the answer and the failure — start from the empty
        // answer's status. The failure used to only set the warning, so a
        // stale count, layer, backend and time from the previous answer
        // stayed on the line over the empty list this one returned.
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
                    // A content answer is a list of files: the content layer
                    // reads files, and a folder has no lines to show.
                    folders: Vec::new(),
                    clouds: Vec::new(),
                    // The fallback's content answer is the answer.
                    partial: false,
                };
                {
                    let mut st = self.status.borrow_mut();
                    // The backend is the answer's: this one came from the
                    // binary, and the daemon was not there to answer.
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

/// The engine's answer with a second answer's hits after it.
///
/// The second answer is the question asked again over the starred paths, so
/// a file both of them found is one row and not two: the same path twice in
/// a list is the same file twice. The engine's order is the ranking and it
/// stays; what the star made visible goes after it, in the order the second
/// answer gave.
fn after_the_engine(first: Answer, second: Answer) -> Answer {
    // The merged answer is a first phase only when both of its halves
    // are: a final answer anywhere in it makes the whole answer final.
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

/// The warnings of a name answer.
///
/// The daemon's own warnings, and the sentence for an answer that is not
/// whole. The content path says the same thing about the same answer, and
/// a window that shows a short list without saying so shows an answer that
/// looks whole.
fn name_warnings(outcome: &rgy_proto::client::SearchOutcome) -> Vec<String> {
    let mut out = outcome.warnings.clone();
    out.extend(outcome.partial());
    out
}

/// The warnings of a content answer.
///
/// The daemon's own warnings, and the sentence for an answer that did not
/// read everything. The command line says the same thing about the same
/// answer, and a window that shows a short list without saying so shows
/// an answer that looks whole.
///
/// The reasons are the daemon's own words: a file that was not read because
/// it is a cloud placeholder and a file the budget never reached are two
/// different things, and a count that does not say which of them it was
/// leaves the user guessing. The sentence is the protocol's, so the window
/// says what the daemon said and not what the window thinks of it.
fn content_warnings(outcome: &rgy_proto::client::GrepOutcome) -> Vec<String> {
    let mut out = outcome.warnings.clone();
    out.extend(outcome.partial());
    out.extend(outcome.skip_reasons());
    out
}

/// The sentence for a feed that is not live, when it is not live.
///
/// `gone` and `none` are two different facts and they get two different
/// sentences: a feed that died was there and is not, and a daemon that
/// never had one answers on a snapshot from the start. `live` is not a
/// warning at all.
///
/// The feed is the protocol's own vocabulary and not a string: a reader
/// that compared strings would have to spell the spelling again, and a
/// spelling that drifts is a warning that stops being said.
fn feed_warning(feed: rgy_proto::Feed, lang: Lang) -> Option<String> {
    let text = Text::for_lang(lang);
    match feed {
        rgy_proto::Feed::Gone => Some(text.tree_not_followed.to_string()),
        rgy_proto::Feed::None => Some(text.tree_never_followed.to_string()),
        rgy_proto::Feed::Live => None,
    }
}

/// What is left of the window.
///
/// The window is the budget of the whole answer, and every step of it
/// gets what is left: a window that answered the scope in two seconds
/// and then waited two more for the files is a window that stopped
/// answering for four.
fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// The line under the name of a content result.
///
/// The first line that matched, and how many more there are: the user is
/// asking *where* in the file the word is, and the count is what tells
/// them whether there is more to see.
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

/// The line the context of a content match came from: the number the
/// content layer found the match on, and `0` when it found nothing to
/// point at.
///
/// It travels beside [`content_line`] and not inside it: the context is a
/// sentence for a person ("12: the line (+3)") and a preview that parsed
/// the sentence back would break the day the sentence changed.
fn content_line_number(file: &rgy_proto::GrepFile) -> u32 {
    file.lines
        .first()
        .map(|(number, _)| u32::try_from(*number).unwrap_or(0))
        .unwrap_or(0)
}

impl Source for DaemonSource {
    /// How many entries the daemon's index holds.
    ///
    /// It is the daemon's own number — the one its status carries — and
    /// not a count the client made: the client does not walk the tree
    /// and cannot know the size of an index it does not have.
    ///
    /// `None` when the daemon has not said: a daemon that is not there
    /// has no count, and a zero the client made up for it would claim an
    /// empty index nobody ever saw.
    fn indexed(&self) -> Option<usize> {
        self.status.borrow().indexed
    }

    /// Which layer answered: the names, or the content.
    ///
    /// The daemon said, and the status carries it: the terminal asks the
    /// source for the layer of the last answer, and the window reads the
    /// same status through its cell.
    fn layer(&self) -> Option<Layer> {
        self.status.borrow().layer
    }

    /// What the last answer had to say about itself.
    ///
    /// The daemon's own words — the answer stops at the limit, the content
    /// layer could not read a file — and the window says them in its line
    /// under the field. The terminal says them in its footer.
    fn warnings(&self) -> Vec<String> {
        self.status.borrow().warnings.clone()
    }

    /// Which machine answered the content layer.
    ///
    /// The status carries it, and the status is the answer's: the daemon's
    /// answers are the adapters' answers and the fallback's are the
    /// binary's. The terminal asks the source for it and says it in its
    /// footer, the way the window reads the same status through its cell.
    fn backend(&self) -> Option<rgy_launcher::ContentBackend> {
        self.status.borrow().backend
    }

    /// Whether the daemon that answered has a pack store.
    ///
    /// The daemon's own fact, learned where the daemon answers, and the
    /// mark on the line is the answer's: an answer the `rgx` binary
    /// produced has no daemon behind it, and the mark does not survive it.
    fn pack_store(&self) -> bool {
        self.status.borrow().tv
    }

    /// Told the names as soon as they are in hand.
    ///
    /// The sink is the window's worker's, and it is told from inside
    /// [`DaemonSource::search_content`] — before the files are read — so
    /// the first phase is on its way while the content pass runs. Only a
    /// query with a content half has a first phase; every other answer is
    /// the answer, and the sink is not called for it.
    fn set_first_phase(&mut self, sink: Option<FirstPhaseSink>) {
        self.first_phase = sink;
    }

    fn search_composed(&mut self, composed: &Composed, limit: usize) -> Answer {
        // The model owns the split, and the question arrives already
        // composed: the names in the engine's words — the active tab's
        // filters are the engine's own vocabulary and are NOT rewritten —
        // and the content pattern with its prefix. This source does not
        // split it a second time: a second split is a second place to be
        // wrong, and the two places would answer different questions for
        // the same words.
        let Some(content) = composed.content.as_deref() else {
            return self.search_names(&composed.names, limit);
        };
        // The prefix is being typed: the question has not been asked yet,
        // and the list keeps what it has.
        let pattern = rgy_launcher::layer::content_mode(content)
            .map(|(_, pattern)| pattern)
            .unwrap_or(content);
        if pattern.is_empty() {
            return self.last.clone();
        }
        // The content part goes to the daemon **with its prefix**: the
        // engine reads `grep:` as a literal pattern and `regex:` as a
        // regular expression, and a bare word would be a name filter.
        // The prefix and the pattern are put in the engine's words on
        // the way down — the engine's filter names are exact, and a
        // filter takes one word of the query.
        self.search_content(&composed.names, content, limit)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    /// The launcher's window is the client's window shortened.
    ///
    /// The client waits thirty seconds, which is right for a program that
    /// waits in the background and wrong for a search box: thirty seconds
    /// of silence is a window that stopped answering the keyboard.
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

    /// The starred files' hits come after the engine's, and a file both
    /// answers found is one row: the same path twice in a list is the same
    /// file twice.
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

    /// Nothing starred is the engine's answer and nothing else.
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

    /// The window says the answer is partial.
    ///
    /// The daemon says what it did not read, and the command line says
    /// it. The window said nothing: a content search that was cut short
    /// showed a short list with nothing saying the list was short.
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

    /// The window says a name answer is not whole.
    ///
    /// The name layer could not say it before: the list on the screen looked
    /// like the whole answer, and a list that reached the limit was the
    /// same list as one that did not. The window says the words the
    /// content path says, because it is the same kind of answer.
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

        // The same words the content path says: the two layers cut their
        // answers at the same place, and the window says one thing about
        // it.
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

        // A whole answer says nothing about being whole.
        let whole = rgy_proto::client::SearchOutcome {
            complete: true,
            ..Default::default()
        };
        assert!(
            name_warnings(&whole).is_empty(),
            "a whole answer carries no sentence"
        );
    }

    /// An answer that stopped at the limit says that, and names no files.
    ///
    /// The daemon read what it was asked to read and the answer is still
    /// not whole: the limit cut it. A window that said "did not read 0
    /// file(s)" would be naming a number that says nothing and sounds
    /// like it does.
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

    /// A whole answer says nothing about being whole.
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

    /// A daemon that does not follow the tree says so, both ways.
    ///
    /// A feed that died and a daemon that never had one are two facts,
    /// and the window that says "the daemon is there" is telling the
    /// user that a live tree is behind it when there is none.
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
        // And in the user's language.
        let none = rgy_proto::Feed::None;
        let portuguese = feed_warning(none, Lang::Portuguese).unwrap_or_default();
        assert!(
            portuguese.contains("não segue"),
            "the sentence is not in the user's language: {portuguese:?}"
        );
    }

    /// A daemon that answered badly is a daemon that is there.
    ///
    /// The daemon's own error, a line that is not an answer and an
    /// answer that stops in the middle are three ways of saying the
    /// same thing: the daemon took the connection and said something
    /// wrong. Only the daemon that could not be reached is gone.
    #[test]
    fn a_daemon_that_answered_badly_is_a_daemon_that_is_there() {
        // The daemon's own error.
        assert_eq!(
            presence(&std::io::Error::other(
                "o índice está em modo somente-leitura"
            )),
            Presence::Answered
        );
        // A line that is not an answer.
        assert_eq!(
            presence(&std::io::Error::from(std::io::ErrorKind::InvalidData)),
            Presence::Answered
        );
        // An answer that stops in the middle.
        assert_eq!(
            presence(&std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
            Presence::Answered
        );
        // A daemon that is not there.
        assert_eq!(
            presence(&std::io::Error::from(std::io::ErrorKind::NotFound)),
            Presence::Gone
        );
        assert_eq!(
            presence(&std::io::Error::from(std::io::ErrorKind::BrokenPipe)),
            Presence::Gone
        );
        // The socket file of a daemon that died: the connection is
        // refused, and the daemon is not there.
        assert_eq!(
            presence(&std::io::Error::from(std::io::ErrorKind::ConnectionRefused)),
            Presence::Gone
        );
        // A daemon that took the connection and said nothing.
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

    /// The daemon's pack store is the answer's mark.
    ///
    /// The daemon says it has one (`--tv-dir`), and the mark the window's
    /// line and the terminal's footer show is that sentence. The fact is
    /// learned where the daemon answers — in the question that asks how
    /// big its index is — and it has to reach the source that answers, so
    /// the terminal says it about the answer the daemon gave and not about
    /// an answer it did not.
    #[test]
    fn the_daemons_pack_store_reaches_the_answer() {
        let daemon = serve(answers_with_a_pack_store);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        assert!(source.connect(), "the daemon is there");
        // Nothing has answered yet, and there is no mark to show: the
        // daemon's fact is the answer's mark, not a badge on the machine.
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

    /// The fact is learned by the first question, not by a question about it.
    ///
    /// The terminal never asks "are you there" before it asks its own
    /// question: the first question opens the connection, and the question
    /// that asks how big the daemon's index is goes with it. The fact has
    /// to be learned **there** — a fact learned only by an explicit
    /// connect would be a fact the terminal's own path never has, and the
    /// mark would never reach the footer.
    #[test]
    fn the_pack_store_is_learned_by_the_first_question() {
        let daemon = serve(answers_with_a_pack_store);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        // No connect: the question is the first contact.
        let answer = source.search("invoice grep:total", 10);
        assert!(!answer.is_empty(), "the daemon answered: {answer:?}");
        assert!(
            source.pack_store(),
            "the daemon that answered has a pack store of its own"
        );
        drop(source);
        daemon.join();
    }

    /// A name answer carries no backend and no mark.
    ///
    /// The content layer's facts are the content layer's: an answer from
    /// the names was not answered by a machine with a content store, and a
    /// mark left over from the content answer would be a mark about an
    /// answer nobody got.
    #[test]
    fn a_name_answer_carries_no_backend_and_no_mark() {
        let daemon = serve(answers_with_a_pack_store);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        // The content answer first: it is the one with a backend and a
        // mark.
        let answer = source.search("invoice grep:total", 10);
        assert!(!answer.is_empty(), "the daemon answered: {answer:?}");
        assert!(source.pack_store(), "the mark is the content answer's");

        // And now a question about the names: the content layer's facts go
        // with the content answer.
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
        // The endpoint is a socket that is not there: the launcher must
        // not panic, and must say what is wrong.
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

    /// The count is the daemon's own number.
    ///
    /// The daemon's status carries how many entries its index holds, and
    /// that is the number the terminal's header shows: the client does
    /// not walk the tree and cannot know the size of an index it does
    /// not have.
    #[test]
    fn the_count_is_the_daemons_own_number() {
        let daemon = serve(answers_with_a_count);
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        assert!(source.connect(), "the daemon is there");
        assert_eq!(source.indexed(), Some(1226));
        drop(source);
        daemon.join();
    }

    /// A source that has not heard from the daemon does not know the count.
    ///
    /// There is no daemon to ask, so there is no count — and a zero the
    /// client made up for it would claim an empty index nobody ever saw.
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

    /// A daemon that answers the count **after** the window the count is
    /// asked in, and every other question at once.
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

    /// A count that answers late costs a source that asks it the answer.
    ///
    /// The count has a window of a quarter of a second, and an answer that
    /// arrives after it is still coming: the connection is spent, and the
    /// question that follows is refused rather than read as the next
    /// question's answer. The refusal says so in words, and this test pins
    /// both the refusal and the reason — an empty answer alone would also be
    /// what a failed connect gives, and the two are different faults.
    ///
    /// This is the trap the source that does not ask exists for: a question
    /// about the daemon's index must not cost the question the user asked.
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

    /// And a source that reads no count answers the search, whatever the
    /// count would have done — it never asked, so nothing was spent.
    ///
    /// This is the command line's one-shot: it prints paths and the
    /// warnings of the answer, and neither of them is the count.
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
        // The content part goes down the pipe in the engine's spelling,
        // and the launcher's own table is what builds it: the canonical
        // prefix and the pattern as one unit.
        //
        // The engine's filter names are exact, their case is part of the
        // name, and a word it does not know fails closed — `Grep:total`
        // sent as typed is an error and not a search, and the launcher
        // would blame the daemon for a typo it made itself.
        assert_eq!(
            rgy_launcher::layer::engine_content("Grep:total"),
            "grep:total"
        );
        assert_eq!(
            rgy_launcher::layer::engine_content("grep:total"),
            "grep:total"
        );
        // And the engine gives a filter one word of the query: the
        // pattern is one unit, or the daemon answers a broader question
        // than the user asked.
        assert_eq!(
            rgy_launcher::layer::engine_content("grep:total due"),
            "grep:\"total due\""
        );
    }

    /// The test's own end of the transport.
    ///
    /// The client speaks a socket on unix and a named pipe on Windows, and
    /// the test speaks the same one: a stand-in that spoke something else
    /// would prove nothing about the transport the launcher really uses.
    enum Peer {
        #[cfg(unix)]
        Socket(std::os::unix::net::UnixStream),
        #[cfg(windows)]
        Pipe(std::fs::File),
    }

    impl Peer {
        /// Send bytes to the client.
        fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
            match self {
                #[cfg(unix)]
                Peer::Socket(s) => s.write_all(bytes),
                #[cfg(windows)]
                Peer::Pipe(f) => f.write_all(bytes),
            }
        }

        /// Read the client's request, one line, without its newline.
        ///
        /// A byte at a time: the request is one short line, and a reader
        /// that waits for a newline it may never get is a reader that
        /// hangs the test.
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

    /// A daemon of the test's own, on an endpoint of the test's own.
    struct Daemon {
        endpoint: Endpoint,
        thread: std::thread::JoinHandle<()>,
    }

    impl Daemon {
        /// Wait for the daemon to be done.
        fn join(self) {
            let _ = self.thread.join();
        }
    }

    /// A name that is the test's own.
    fn unique() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        format!(
            "rgy-rgxy-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// A daemon that takes the connection and answers: the status, and a
    /// search with nothing in it.
    ///
    /// The name search comes back **empty**, and that is the case under
    /// test: the daemon is there, it answered, and it chose nothing. The
    /// daemon answers what it is asked, in the order it is asked, and it
    /// stays until the client goes — a daemon that hangs up in the middle
    /// of an answer is a different case, and one the suite has already.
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

    /// A daemon that says how many entries its index holds.
    ///
    /// The number is the daemon's own, and it is the number the terminal's
    /// header shows: a client that counted the entries itself would be
    /// counting an index it does not have.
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

    /// A daemon that answers with an error.
    ///
    /// The daemon is there and it says that it could not do what it was
    /// asked: the sentence is its own, and it is what the user is told.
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
                // The daemon's own sentence, in the daemon's language:
                // the launcher shows what the daemon said and does not
                // translate it.
                let _ = peer.send(
                    "{\"op\":\"error\",\"message\":\"o índice está em modo somente-leitura\"}\n"
                        .as_bytes(),
                );
            }
        }
    }

    /// A daemon that takes the connection and says nothing.
    ///
    /// The client is there and the daemon is silent: the case the
    /// launcher's window is about. The daemon reads what it is asked and
    /// answers none of it, and it stays until the client goes.
    fn says_nothing(peer: Peer) {
        let mut peer = peer;
        while let Ok(request) = peer.read_line() {
            if request.is_empty() {
                break;
            }
        }
    }

    /// A daemon that records what it was asked, and answers it.
    ///
    /// The names come back with one file in them, so the content layer
    /// has a scope to read: the question that reaches the daemon is the
    /// question the test is about.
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

    /// A daemon that carries a pack store.
    ///
    /// The daemon says it in its status (`"tv":true`), and the mark the
    /// window's line and the terminal's footer show is that sentence.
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

    /// A daemon that takes one client and does what the test says.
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

    /// A daemon that takes one client and does what the test says.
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
            // The instance is already there: the only thing left to wait
            // for is the client.
            unsafe { ConnectNamedPipe(file.as_raw_handle(), core::ptr::null_mut()) };
            script(Peer::Pipe(file));
        });
        Daemon {
            endpoint: Endpoint::Pipe(name),
            thread,
        }
    }

    /// The pipe instance the test's daemon waits on.
    #[cfg(windows)]
    fn create_pipe(name: &str) -> std::fs::File {
        create_pipe_with_instances(name, 255)
    }

    /// A pipe instance with as many (or as few) instances as a test needs.
    ///
    /// One instance is what makes a pipe **busy**: a second client has no
    /// instance left to take, and the platform refuses it with
    /// `ERROR_PIPE_BUSY` for as long as the first holds it.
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
        // The file owns the handle: dropping it closes the pipe, which is
        // what tells the client the stream is over.
        unsafe { std::fs::File::from_raw_handle(handle) }
    }

    /// The source asks the model for the two halves.
    ///
    /// The split is the model's: the source asks it for the engine's
    /// question and the content layer's, and does not split the query on
    /// its own. A source that split it again would be a second place to
    /// be wrong, and the two would answer different questions for the
    /// same words.
    #[test]
    fn the_source_asks_the_model_for_the_two_halves() {
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&requests);
        let daemon = serve(move |peer| records_the_requests(peer, recorded));
        let mut source = DaemonSource::new(daemon.endpoint.clone(), None, Lang::English);
        assert!(source.connect(), "the daemon is there");
        let _ = source.search("pic: invoice grep:total", 10);

        // What the model says the two questions are.
        let model = rgy_launcher::Query::of("pic: invoice grep:total");
        let halves = model.halves();
        assert_eq!(halves.engine(), "type:image invoice");
        assert_eq!(halves.content(), Some("grep:total"));

        // And what the daemon was asked.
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

    /// A daemon that answers a content question in two phases: the names
    /// with the mark, and the files over them. It records what it was
    /// asked, so the order the source asked it in is the assertion.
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
                // Two names, and the frame says it is the first phase.
                let _ = peer.send(
                    b"{\"op\":\"hits\",\"hits\":[{\"path\":\"/a/notes.txt\",\"score\":2},{\"path\":\"/a/other.txt\",\"score\":1}],\"took_us\":1,\"complete\":true,\"first_phase\":true}\n",
                );
                let _ = peer.send(b"{\"op\":\"done\",\"count\":2}\n");
            }
        }
    }

    /// The names reach the sink **before** the content pass is asked.
    ///
    /// That is the whole point of the two phases: the scope the content
    /// pass reads is the names, and they exist before the files are read.
    /// The phase says it is one (`partial`), it is trimmed to the caller's
    /// limit, and the scope it hands the content pass is not — a scope
    /// trimmed to the limit would read fewer files than the answer it
    /// refines.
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

        // One row asked for: the phase is trimmed to it.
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
        // The question that chose the scope asked for the phases; a daemon
        // that predates the flag would read the same line as a name
        // search.
        let search_at = entries
            .iter()
            .position(|entry| entry.contains(r#""op":"search""#))
            .expect("the scope was asked for");
        assert!(
            entries[search_at].contains(r#""phases":true"#),
            "the source asks the daemon for the phase: {}",
            entries[search_at]
        );
        // The phase is marked, and it is one row: the caller's limit.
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
        // The scope is not trimmed: the content pass reads both names.
        assert!(
            entries[asked_at].contains("/a/notes.txt")
                && entries[asked_at].contains("/a/other.txt"),
            "the scope is every name the question chose: {}",
            entries[asked_at]
        );
        // And the answer the call returns is the refinement: the content
        // row, with its line, and not a phase.
        assert_eq!(answer.paths, ["/a/notes.txt"]);
        assert_eq!(answer.context(0), "1: total");
        assert!(!answer.partial, "the refinement is the final answer");
    }

    /// A daemon that does not mark the phase is not shown early.
    ///
    /// The mark is the daemon's promise that a refinement is coming. A
    /// daemon that does not know the flag answers in one phase, and a
    /// phase invented by the client would be a refinement nobody promised
    /// — so the sink is not called, and the answer is the answer it has
    /// always been.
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
                    // The v1 frame: no phase marker at all.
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

    /// A daemon that chooses nothing is not a daemon that is down.
    ///
    /// The name part of `invoice grep:zebra` matched nothing, so there was
    /// nothing to read: the daemon is up and it answered. The status line
    /// that says "no daemon" under a running daemon is a lie, and it is
    /// the lie this test pins.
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
        // The daemon waits for the client to go.
        drop(source);
        daemon.join();
    }

    /// The scope's warnings are said.
    ///
    /// The scope is chosen with the name half of the question and the
    /// content answer comes from the other half, so a warning about the
    /// name half -- a word the engine does not know -- was lost. A window
    /// that says "no files to read" without saying why the scope was
    /// empty leaves the user guessing.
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

    /// A daemon that takes the connection and says nothing does not hold
    /// the launcher.
    ///
    /// The window is the **launcher's**: the client waits thirty seconds,
    /// and a window that waits thirty seconds is a window that stopped
    /// answering the keyboard.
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
        // The daemon took the connection and said nothing: it is up and
        // slow, and the status says that.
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

    /// A daemon that answers with an error is not a daemon that is down.
    ///
    /// The daemon is there — it took the connection and it answered —
    /// and what it said is what the user is told. The line that says
    /// "no connection to the daemon" under it is a lie, and the daemon's
    /// own sentence is the one that belongs there.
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

    /// A daemon that is too slow is not a daemon that is down.
    ///
    /// The daemon took the connection and did not answer in the window:
    /// it is up and slow. The line that says "no connection to the daemon"
    /// under a daemon that is up is a lie, and the count, the layer and
    /// the time of the last answer still belong to the line.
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

    /// The message the host shows without a daemon does not promise the
    /// `rgx` fallback.
    ///
    /// The fallback needs a **scope**, and a scope comes from the daemon's
    /// name answer: without the daemon there was no name answer, so there
    /// is no scope, and the message says that instead of promising a
    /// search that cannot happen.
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

    /// A connect failure is classified by the daemon's presence, not by
    /// the socket.
    ///
    /// The old `connect()` answered `false` and cleared `connected` on
    /// **any** error, so `ask_the_daemon()` said "no daemon" and the
    /// window refused every character and paste over a daemon that was
    /// up. All three states are pinned here, and the daemon that really
    /// is not there is still reported as gone.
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

        // Slow: a busy pipe held until the window ran out.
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

        // Answered: the daemon is there and said something wrong.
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

        // Gone: the pipe is not there.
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

        // A transport this platform cannot open is not a bad answer.
        assert!(
            !source.report_daemon_failure(&std::io::Error::from(std::io::ErrorKind::Unsupported))
        );
        assert!(
            !st.borrow().connected,
            "there is nothing to reach a daemon over"
        );
    }

    /// A daemon that really is not there is still reported as gone.
    ///
    /// The three-state rule does not change the one case it was always
    /// about: a pipe that is not there, or a socket that refuses the
    /// connection, is a daemon the user has to start.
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

    /// A busy daemon is there and slow, not gone.
    ///
    /// Every instance of the pipe is in use: the daemon is up and busy.
    /// Without a deadline the client retries a busy pipe and comes back
    /// with the raw `ERROR_PIPE_BUSY`, which `presence()` does not call
    /// "gone" — and the old `connect()` cleared `connected` on ANY error,
    /// so the window refused every character over a daemon that was up.
    /// With a deadline the wait ends in a timeout, which is the "up and
    /// slow" the rest of the module already knows.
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
            // The server holds the only instance until the test says it
            // is over: a server that dropped its handle would destroy
            // the pipe, and the busy answer with it.
            unsafe { ConnectNamedPipe(pipe.as_raw_handle(), core::ptr::null_mut()) };
            let _ = wait.recv();
        });
        // The one instance is taken by a client: the next CreateFile is
        // refused with ERROR_PIPE_BUSY for as long as this handle lives.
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

    /// A failed `rgx` fallback does not leave the last answer's status.
    ///
    /// The Err arm used to set only the warning, so the count, the layer,
    /// the backend and the time of the **previous** answer stayed on the
    /// line: `status_line` printed "12 results" over the empty list the
    /// fallback returned. Every exit now starts from the empty answer.
    #[test]
    fn a_failed_fallback_does_not_leave_the_last_answers_status() {
        let dir = std::env::temp_dir().join(format!("rgy-rgxy-fallback-{}", unique()));
        std::fs::create_dir_all(&dir).expect("the test's folder is made");
        let file = dir.join("notes.txt");
        std::fs::write(&file, "total due\n").expect("the test's file is made");
        // A binary that cannot be started: the fallback fails before it
        // answers, which is the Err arm under test.
        let binary = std::env::temp_dir()
            .join(format!("rgy-no-such-rgx-{}", unique()))
            .to_string_lossy()
            .into_owned();
        let mut source = DaemonSource::new(
            Endpoint::Socket(std::path::PathBuf::from("/tmp/rgy-rgxy-unused.sock")),
            Some(binary.clone()),
            Lang::English,
        );
        // The status of an answer that came before this one.
        {
            let mut st = source.status.borrow_mut();
            st.matches = 12;
            st.layer = Some(Layer::Names);
            st.backend = Some(rgy_launcher::ContentBackend::Daemon);
            // The mark of the daemon's pack store, from that answer.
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

    // --- the local name fallback ------------------------------------------

    /// An endpoint nobody listens on: the daemon is proven gone.
    fn gone_endpoint() -> Endpoint {
        #[cfg(windows)]
        let endpoint = Endpoint::Pipe(unique());
        #[cfg(not(windows))]
        let endpoint = Endpoint::Socket(std::env::temp_dir().join(format!("{}.sock", unique())));
        endpoint
    }

    /// A folder standing in for the user's home.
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

    /// With no daemon at all the names are found in the user's folder, and
    /// the line says where, instead of "no connection to the daemon".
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
        // docs and invoice-march.txt: the root is not an entry.
        assert_eq!(st.indexed, Some(2), "{:?}", st.indexed);
        let said = st.warnings.join(" | ");
        assert!(said.contains("names are searched locally ("), "{said}");
        assert!(said.contains("index built,"), "{said}");
        assert!(
            !said.contains(" ms"),
            "the duration is the status fragment's: {said}"
        );
        assert!(said.contains("content search needs the daemon"), "{said}");
        // The build time is its own figure; the query's time is the answer's.
        let opened = st.local.as_ref().and_then(|l| l.opened_in);
        assert!(opened.is_some(), "{:?}", st.local);
        // A local name result is not a scope the daemon chose.
        assert!(source.last_scope.is_empty(), "{:?}", source.last_scope);
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    /// No hit is an answer of a settled index, and says so; it is not "no
    /// daemon" and it ends the one-shot's wait.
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

    /// The Portuguese sentence is the same fact in the user's language.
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

    /// The local index says what it is doing, once, before it blocks; the
    /// daemon that answers never makes it say anything.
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
        // The index is open: the next keystroke announces nothing.
        phases.borrow_mut().clear();
        assert_eq!(source.search("invoice", 10).len(), 1);
        assert!(phases.borrow().is_empty(), "{:?}", phases.borrow());
        // The query's time is the search's own and is still reported.
        assert_eq!(source.status().borrow().clone().layer, Some(Layer::Names));
        // And the source says the layer to whoever asks: the terminal's
        // footer names it, the way the window's line does.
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

    /// One index per source, opened by the first real question: an empty
    /// field, the notice and a second keystroke never scan again.
    #[test]
    fn the_local_index_is_opened_by_the_first_question_and_kept() {
        let home = a_home("once");
        let mut source = local_source(gone_endpoint(), &home);
        // The notice names the scope and scans nothing.
        let notice = source.ask_the_daemon();
        assert_eq!(notice.len(), 1, "{notice:?}");
        assert!(notice[0].contains("not scanned yet"), "{notice:?}");
        assert!(!source.local.as_ref().is_some_and(Local::is_open));
        // An empty field is not a question.
        assert!(source.search("", 10).is_empty());
        assert!(!source.local.as_ref().is_some_and(Local::is_open));
        // The first name question opens it, the next ones reuse it.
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

    /// An explicit `--endpoint` is strict: nothing is searched in its place.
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

    /// A daemon that is there is asked, and its answer is the answer — an
    /// empty one included.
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

    /// A daemon that is slow, or that answers badly, is up: nothing falls
    /// back over it.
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

    /// The daemon comes back: it is asked again and the local notice goes.
    #[test]
    fn the_daemon_that_comes_back_replaces_the_local_notice() {
        let home = a_home("back");
        let mut source = local_source(gone_endpoint(), &home);
        let _ = source.search("invoice", 10);
        assert!(source.status().borrow().clone().local.is_some());
        // The same source, pointed at a daemon that is there.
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

    /// The content layer is not given the local names as a scope.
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

    // --- the background warm of the local index ---------------------------

    /// Take what the task has finished until it has nothing more to say.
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

    /// A task that opens the index of `home` after `delay`, counting its makes.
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

    /// Only a daemon that cannot be reached is absent: a daemon that takes
    /// the connection and says nothing, or says something wrong, is there.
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

    /// A launcher that is never shown has its index when the first question
    /// comes: it is the one the task made, kept for the next questions, and
    /// nothing is announced or scanned again.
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
        // A file made after the warm is not in the one snapshot.
        std::fs::write(home.join("invoice-april.txt"), b"x").expect("a file");
        let phases = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&phases);
        source.set_progress(Some(Box::new(move |p| seen.borrow_mut().push(p))));
        assert_eq!(source.search("invoice", 10).len(), 1);
        assert_eq!(source.search("invoice", 10).len(), 1);
        assert!(phases.borrow().is_empty(), "{:?}", phases.borrow());
        let st = source.status().borrow().clone();
        assert!(st.local_answered());
        // The build time is the warm's own, and the meter holds the query.
        assert!(
            st.local.as_ref().and_then(|l| l.opened_in).is_some(),
            "{:?}",
            st.local
        );
        assert_eq!(st.layer, Some(Layer::Names));
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    /// A question that arrives while the task still works waits for it and
    /// says its phases; there is one make, one scan and one index.
    #[test]
    fn a_question_during_the_warm_waits_for_it_and_does_not_scan_twice() {
        let home = a_home("during");
        let made = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut source = local_source(gone_endpoint(), &home);
        source.warm = slow_warm(&home, Duration::from_millis(500), &made);
        let phases = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&phases);
        source.set_progress(Some(Box::new(move |p| seen.borrow_mut().push(p))));
        // An empty field is not a question and does not wait.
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

    /// A daemon that starts while the index warms wins the wait, and the
    /// index stays with the task for later.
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

    /// While the task works, the notice says so — in the phase it last
    /// reached, kept across polls — and never that the first search builds
    /// the index. Without a task the old sentence is the true one.
    #[test]
    fn the_notice_tells_the_warm_that_is_under_way() {
        let home = a_home("notice");
        let made = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut source = local_source(gone_endpoint(), &home);
        source.warm = slow_warm(&home, Duration::from_millis(3000), &made);
        // No phase yet: the task is still starting, and nothing is promised.
        let said = source.ask_the_daemon().join(" | ");
        assert!(said.contains("index starting in the background"), "{said}");
        assert!(!said.contains("first search"), "{said}");
        assert!(!said.contains("not scanned yet"), "{said}");
        // The phase it reached stays on the line from poll to poll.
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
        // In the user's language too.
        source.lang = Lang::Portuguese;
        let said = source.ask_the_daemon().join(" | ");
        assert!(
            said.contains("a preparar o índice em segundo plano"),
            "{said}"
        );
        // No task, no promise broken: the first question is what builds it.
        let mut plain = local_source(gone_endpoint(), &home);
        let said = plain.ask_the_daemon().join(" | ");
        assert!(said.contains("not scanned yet"), "{said}");
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    /// A warm notice never speaks over a daemon that is there.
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

    /// A daemon that is up (slow, or answering badly) and `--endpoint` never
    /// start a scan: the task ends at the probe and nothing is opened.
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
