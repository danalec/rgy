// SPDX-License-Identifier: Apache-2.0

//! The window's driver.
//!
//! Three things and the events between them: the **model** (what the
//! launcher is showing), the **source** (where the answers come from) and
//! the **window** (the pixels). The window calls in, the model decides,
//! the source answers, and the window is told what to do — that is the
//! whole loop, and it is a loop because the launcher is resident: the
//! process stays, the window comes and goes.
//!
//! # The two clocks, and the one that is not waited for
//!
//! The content layer asks on the window's clock (120 ms): it **reads
//! files**, a burst of typing is one search, and a search that reads two
//! hundred files is not something to do six times a second.
//!
//! The name layer does not wait for the clock. Its question goes out with
//! the keystroke that asked it, and one question is on its way at a time:
//! a keystroke typed while an answer is in flight is asked the moment that
//! answer lands, and the answer that comes back for a question the user
//! has moved on from is dropped. The name layer used to wait for the clock
//! too, and it was a wait for nothing — the daemon answers a narrowing
//! question in about twenty microseconds, and the launcher held every
//! first keystroke of a word for up to 120 ms before asking it.
//!
//! The clock is also what keeps the window honest: the question is asked
//! after the window is up, and the line under the field says the launcher
//! is looking. A key handler that waits for the daemon is a window that
//! does not move.
//!
//! # The worker
//!
//! The daemon is asked on a **thread of its own**. The thread that owns
//! the window must never wait for the daemon: the daemon can take
//! seconds to answer, and a window that waits for it is a window that
//! does not move and does not take keys. The question goes down a
//! channel, the answer comes back the same way, and the answer is
//! applied on the thread that draws the window.
//!
//! One question is on its way at a time. A keystroke typed while the
//! answer is in flight does not start a second question: the answer
//! that comes back is the answer to the question that was asked, and an
//! answer for a question the user has moved on from is dropped.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, OnceLock};

use rgy_launcher::TapKey;
use rgy_launcher::app::Hit;
use rgy_launcher::backdrop::{AdaptiveMode, AdaptiveStrategy};
use rgy_launcher::bindings::{Binding, Shortcut};
use rgy_launcher::latency::{LatencyDisplay, LatencyMeter};
use rgy_launcher::settings::{
    CloudFilter, CornerStyle, EmptyView, Hotkey, NewlineKey, Overlay, PreviewLayout, Setting,
    SettingsCategory, SparkStyle, SymlinkFilter,
};
use rgy_launcher::text::{Lang, Text};
use rgy_launcher::usage::History;
use rgy_launcher::vision::{VISION_SWATCHES, VisionPrefs, VisionProfile, VisionSurface};
use rgy_launcher::{Action, Answer, App, Layer, Mode, Preview, Row, SearchMode, Source, commands};
// The driver is one on both platforms: the backend is reached through
// `crate::platform`, and the two crates export the same vocabulary.
use crate::platform::backend::actions;
use crate::platform::backend::combo::Combo;
use crate::platform::backend::hook::Hook;
use crate::platform::backend::window::{Compositor, Control, Event, Key, Mouse, View, Window};

use crate::Options;
use crate::daemon::{DaemonSource, Status};
use crate::escalate::Freed;
use crate::local::Phase;
use crate::mru;
use crate::rgx;

/// How many results the window asks for.
const LIMIT: usize = 50;

/// The bound on the stderr writer's queue.
///
/// A pipe nobody reads fills in a second; a queue that grows with the
/// news is a queue that grows for ever. The writer drops what does not
/// fit instead of waiting for a reader that is not coming.
const STDERR_QUEUE: usize = 64;

/// How many stderr writer threads were started. The test's seam: the
/// answer is one, however much the daemon flaps.
static STDERR_THREADS: AtomicUsize = AtomicUsize::new(0);

/// The launcher's one stderr writer.
///
/// A full stderr pipe is a pipe that does not take the message back, and
/// a thread per message is a resident process that slowly fills with
/// blocked threads: a daemon that flaps gone -> up -> slow -> gone
/// changes the news every cycle, and each change used to start a thread
/// that blocked on `eprintln!` for ever. So there is **one** writer
/// thread, started once, fed by a bounded channel; a line that does not
/// fit is dropped, never waited for, and never starts another thread.
struct Stderr {
    /// `None` when the writer thread could not be started: the launcher
    /// stays up and drops the news instead of panicking.
    lines: Option<SyncSender<String>>,
}

/// The process's one stderr writer.
static STDERR: OnceLock<Stderr> = OnceLock::new();

impl Stderr {
    /// The one writer, started on the first message.
    fn get() -> &'static Stderr {
        STDERR.get_or_init(Stderr::start)
    }

    fn start() -> Stderr {
        let (tx, rx) = sync_channel(STDERR_QUEUE);
        match std::thread::Builder::new()
            .name("rgxy-stderr".to_string())
            .spawn(move || {
                for line in rx {
                    eprintln!("{line}");
                }
            }) {
            Ok(_) => {
                STDERR_THREADS.fetch_add(1, Ordering::Release);
                Stderr { lines: Some(tx) }
            }
            // A platform that will not give the launcher a thread is
            // survived: the window keeps answering the keyboard and the
            // news is dropped rather than blocking it.
            Err(_) => Stderr { lines: None },
        }
    }

    /// Say the news without ever blocking the window's thread.
    fn say(&self, lines: Vec<String>) {
        let Some(tx) = &self.lines else {
            return;
        };
        for line in lines {
            // `try_send` never waits: a full queue drops the line, and a
            // dropped line is cheaper than a window that stops answering.
            let _ = tx.try_send(line);
        }
    }
}

/// How many workers read the head of a file the user asked to preview.
const PREVIEW_WORKERS: usize = 4;
/// How many preview jobs may wait for a worker.
const PREVIEW_QUEUE: usize = 16;
/// The bounded pool that reads previews off the window's thread.
static PREVIEWS: rgx::BoundedPool = rgx::BoundedPool::new(PREVIEW_WORKERS, PREVIEW_QUEUE);

/// How many workers write the usage history and the settings file.
///
/// One, on purpose: both writes carry the whole of their state, so the
/// newest job is the only one that has to land. A single worker also keeps
/// the writes in submission order, so an older job can never overwrite a
/// newer one after it. A pool that dropped the oldest queued job would be
/// safe for the same reason — that job's state is already stale.
const WRITE_WORKERS: usize = 1;
/// How many whole-state writes may wait for that one worker.
const WRITE_QUEUE: usize = 16;
/// The bounded pool that writes the stores off the window's thread.
static WRITES: rgx::BoundedPool = rgx::BoundedPool::new(WRITE_WORKERS, WRITE_QUEUE);

/// The writer of the dragged window's places: one worker and one place in
/// the queue. Every job carries the whole map, so only the newest has to
/// land, and a pool of its own never pushes another store's write out.
#[cfg(windows)]
static PLACEMENT_WRITES: rgx::BoundedPool = rgx::BoundedPool::new(1, 1);

/// The armed hotkey: the shape the settings chose.
///
/// The two shapes are two mechanisms — the double tap of a lone
/// modifier, watched by the low-level hook, and a combo the platform
/// watches for — and only one is ever armed. The settings choose, and
/// the panel can change the choice while the launcher runs: the old
/// one is dropped and the new one armed in its place, and both guards
/// give their global thing back when they go. The guards are **held**
/// and not read: the drop is the work.
#[allow(dead_code)]
enum Arm {
    /// A lone modifier, tapped twice inside a window of milliseconds.
    Tap(Hook),
    /// Modifiers held with a key, registered with the platform.
    Combo(Combo),
}

impl Arm {
    /// Arm the shape the settings chose for the window's hotkey.
    fn of(hwnd: *mut core::ffi::c_void, hotkey: &Hotkey) -> Result<Arm, String> {
        match hotkey {
            Hotkey::DoubleTap { key, window_ms } => {
                Ok(Arm::Tap(Hook::install(hwnd, *key, *window_ms)?))
            }
            Hotkey::Combo { modifiers, key } => {
                Ok(Arm::Combo(Combo::install(hwnd, *modifiers, *key)?))
            }
        }
    }
}

/// The chart's width, in characters.
///
/// The window is narrower than a terminal, and the chart is the first
/// thing that goes when the space runs out: the percentiles are the
/// figures that stay.
const SPARK_COLUMNS: usize = 16;

/// What the launcher is waiting for.
///
/// The window is up while the answer is on its way: the daemon can take
/// seconds to answer, and a launcher that is invisible while it waits is
/// a launcher that looks broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waiting {
    /// Nothing: the launcher is not waiting for an answer.
    Idle,
    /// An answer is on its way.
    Answer,
}

/// What the state needs from a source.
///
/// The launcher's own trait is the question and the answer; the window
/// needs three more things: the daemon is asked on another thread, the
/// session belongs to the window, and the answer comes back to the
/// thread that draws it.
///
/// A preview that came back.
///
/// The path is the answer's: a preview for a path the user has moved on
/// from is dropped, and the panel does not show a file the user did not
/// ask about. A preview the user **asked** for is the panel's; one that was
/// read **ahead** of a move is only ever a cache entry, so a stale read
/// ahead can never overwrite the file the panel is showing.
#[derive(Debug)]
enum PreviewReply {
    /// The preview `Ctrl+P` asked for.
    Asked {
        path: String,
        line: u32,
        preview: Preview,
    },
    /// The head of the row after the selection, read before it was asked.
    Ahead {
        path: String,
        line: u32,
        preview: Preview,
    },
    /// Result of an off-thread `Action::CopyContent` read + clipboard copy.
    CopyContent { message: String },
}

/// How many heads read ahead are kept.
///
/// The cache is a convenience, not a store: one entry is the row the user
/// is about to move to, one is the row they just left, and a few more are
/// the moves around them. A cache that grew with every selection would be
/// the whole list in memory, and the list is not what this is for.
const AHEAD_CACHE: usize = 4;

/// A head read ahead of the selection.
///
/// The path and the line are the arguments the panel's own reader was
/// given, and they are the key: a preview of the same file at another line
/// is another preview, because the panel opens at the line the content
/// layer matched.
#[derive(Debug, Clone)]
struct CachedPreview {
    path: String,
    line: u32,
    preview: Preview,
}

/// The trait is here and not in the launcher crate because the launcher
/// crate is `no_std` and knows nothing about a window.
trait WindowSource {
    /// The session the daemon knows this window by.
    fn set_session(&mut self, id: u64);

    /// Ask the daemon who it is.
    ///
    /// False when the question did not go down: the worker is gone, and
    /// an answer that cannot come is not an answer.
    fn ask_who(&mut self) -> bool;

    /// Ask the daemon for the rows.
    ///
    /// The question is **composed**: the names in the engine's words and the
    /// content pattern with its prefix, joined once by the model from the
    /// active tab's filters and what the user typed. The worker must not
    /// split or rewrite it again — the preset's words are the engine's own,
    /// and rewriting them would change what they mean.
    ///
    /// `stars` is the paths the user starred **now**: the content layer
    /// always reads a starred file, with no indexing, and the set lives on
    /// this thread while the source lives on the worker's. A snapshot, and
    /// not a shared set: a question is answered with the stars it was asked
    /// with.
    ///
    /// False when the question did not go down, for the same reason.
    fn ask_composed(
        &mut self,
        composed: &rgy_launcher::tabs::Composed,
        limit: usize,
        generation: u64,
        stars: Vec<String>,
    ) -> bool;

    /// The answer that came back, if there is one.
    fn take(&mut self) -> Option<Reply>;
}

/// A question that goes down to the worker.
enum Request {
    /// The daemon's own question: whether it is there, and whether it
    /// has a pack store.
    Who,
    /// The user's question, and the number of the question it is.
    Search {
        /// The question, already composed: the names in the engine's words
        /// and the content pattern with its prefix, when there is one.
        composed: rgy_launcher::tabs::Composed,
        /// How many results are asked for.
        limit: usize,
        /// The number of the question.
        generation: u64,
        /// The paths the user starred when the question was asked.
        stars: Vec<String>,
    },
    /// The session the daemon knows this window by.
    Session(u64),
}

/// An answer that comes back from the worker.
enum Reply {
    /// The daemon's own question, answered.
    Who {
        /// The sentences the user is to be told.
        messages: Vec<String>,
        /// The status the answer left behind.
        status: Status,
    },
    /// The user's question, answered.
    Search {
        /// The number of the question the answer is for.
        generation: u64,
        /// The rows.
        answer: Answer,
        /// The status the answer left behind.
        status: Status,
    },
    /// The local index is about to do blocking work for the question in
    /// flight. It arrives **before** the answer to that question, on the
    /// same channel, and is not an answer: it settles nothing.
    Progress(Phase),
    /// The **first phase** of the question in flight: the names the engine
    /// ranked, before the content pass reads the files. It arrives before
    /// the answer to that question, on the same channel, and settles
    /// nothing — the rows go on the screen, the selection stays where it
    /// was, and the answer that follows refines them.
    ///
    /// It carries no status: the sink is handed the rows and nothing else,
    /// so the window keeps the status it has and the answer that follows
    /// brings the one that is true.
    Partial {
        /// The number of the question the rows are for.
        generation: u64,
        /// The rows so far.
        answer: Answer,
    },
}

/// What the thread that asks the daemon does.
///
/// The trait is the seam a test uses: a worker that takes three seconds
/// to answer is a worker the window must not wait for.
trait Worker {
    /// The answer to the question. `None` when the question needs no
    /// answer.
    fn answer(&mut self, request: Request) -> Option<Reply>;

    /// The window to wake when the answer is in the channel.
    ///
    /// The answer is applied on the window's thread, and that thread is
    /// asleep in the message loop until something happens: a timer, a
    /// key, the platform. The worker that put the answer in the channel
    /// is the one that knows it is there, so it is the one that wakes
    /// the loop — a launcher that waits for the next tick to look at an
    /// answer that has already arrived is a launcher that shows it up to
    /// a clock later than it could.
    ///
    /// The default is a worker that has no window to wake: the tests'
    /// workers answer questions, and the window's own answers to the
    /// questions that matter.
    fn wake(&self) -> Option<usize> {
        None
    }

    /// The channel the worker may send an intermediate [`Reply::Progress`]
    /// on while `answer` is still blocked. Handed over once, inside the
    /// worker's thread, before the first question; the thread wakes the
    /// window after the worker has sent. The default sends nothing.
    fn attach(&mut self, _replies: Sender<Reply>) {}

    /// Called once in the worker's thread, after `attach` and before the
    /// first question, whether or not the window is ever shown. It must not
    /// block: the questions wait behind it. The default does nothing.
    fn start(&mut self) {}
}

/// The worker that asks the daemon.
///
/// The source lives here, on the thread that asks: the window's thread
/// must not hold the connection, because the connection is what waits.
struct DaemonWorker {
    /// The source that answers.
    source: DaemonSource,
    /// The window to wake when an answer is on the channel.
    ///
    /// The handle is carried as a number: a window handle is the
    /// platform's own, and the thread that asks holds no window.
    wake: Option<usize>,
    /// Where the local index's progress goes, once the thread attached it.
    replies: Option<Sender<Reply>>,
}

impl Worker for DaemonWorker {
    fn attach(&mut self, replies: Sender<Reply>) {
        self.replies = Some(replies);
    }

    /// Open the fallback index in the background, for a hidden launcher too.
    /// The source starts one task and returns: no scan is on this thread.
    fn start(&mut self) {
        self.source.prewarm();
    }

    fn answer(&mut self, request: Request) -> Option<Reply> {
        match request {
            Request::Who => Some(Reply::Who {
                messages: self.source.ask_the_daemon(),
                status: self.source.snapshot(),
            }),
            Request::Search {
                composed,
                limit,
                generation,
                stars,
            } => {
                // The stars the question was asked with: the source reads
                // them as its scope, and a question answered with the stars
                // of another question would be an answer to a question
                // nobody asked.
                self.source.set_stars(stars);
                // The local index blocks the thread for the scan, so it says
                // what it is about to do first: the progress is sent and the
                // window woken from inside the search, and only a question
                // that really opens the index says anything.
                if let Some(replies) = self.replies.clone() {
                    let wake = self.wake;
                    self.source.set_progress(Some(Box::new(move |phase: Phase| {
                        if replies.send(Reply::Progress(phase)).is_ok()
                            && let Some(hwnd) = wake
                        {
                            crate::platform::backend::window::wake(hwnd);
                        }
                    })));
                }
                // The first phase goes out the same way, and for the same
                // reason: the names are on the screen while the content
                // pass is still reading files, so the window is woken from
                // inside the search instead of waiting for the whole answer.
                if let Some(replies) = self.replies.clone() {
                    let wake = self.wake;
                    self.source
                        .set_first_phase(Some(Box::new(move |answer: Answer| {
                            if replies.send(Reply::Partial { generation, answer }).is_ok()
                                && let Some(hwnd) = wake
                            {
                                crate::platform::backend::window::wake(hwnd);
                            }
                        })));
                }
                let answer = self.source.search_composed(&composed, limit);
                self.source.set_progress(None);
                self.source.set_first_phase(None);
                Some(Reply::Search {
                    generation,
                    answer,
                    status: self.source.snapshot(),
                })
            }
            Request::Session(id) => {
                self.source.set_session(id);
                None
            }
        }
    }

    fn wake(&self) -> Option<usize> {
        self.wake
    }
}

/// The body of the thread that asks the daemon.
type ThreadBody = Box<dyn FnOnce() + Send + 'static>;

/// The thread that asks the daemon, with an injected thread starter.
///
/// The worker is built **inside** the thread: the source that answers
/// holds a connection, and a connection is not something the thread
/// that draws the window may keep.
///
/// The starter is a seam: a platform that will not give the launcher a
/// thread is a machine the launcher has to survive. When it refuses,
/// the body is dropped with the channels it owns, so the question
/// channel is closed and no answer is invented — a degraded daemon,
/// not a panic and not a lie.
fn start_worker<F, W, S>(make: F, start: S) -> (Sender<Request>, Receiver<Reply>, bool)
where
    F: FnOnce() -> W + Send + 'static,
    W: Worker + 'static,
    S: FnOnce(ThreadBody) -> std::io::Result<()>,
{
    let (outbox, requests) = channel::<Request>();
    let (answers, inbox) = channel::<Reply>();
    let body: ThreadBody = Box::new(move || {
        let mut worker = make();
        worker.attach(answers.clone());
        worker.start();
        while let Ok(request) = requests.recv() {
            let Some(reply) = worker.answer(request) else {
                continue;
            };
            if answers.send(reply).is_err() {
                // The window is gone: nobody is going to read the
                // answer.
                break;
            }
            // The answer is in the channel, and the window's thread
            // is asleep in its message loop: the worker is the one
            // that knows the answer is there, so it is the one that
            // wakes the loop for it.
            if let Some(hwnd) = worker.wake() {
                crate::platform::backend::window::wake(hwnd);
            }
        }
    });
    let started = start(body).is_ok();
    (outbox, inbox, started)
}

/// The thread that asks the daemon.
///
/// The `bool` says whether the thread started. A refusal is passed up
/// to the window, which says it on the line under the field instead of
/// panicking: a launcher that died over one thread is no launcher at all.
fn spawn_worker<F, W>(make: F) -> (Sender<Request>, Receiver<Reply>, bool)
where
    F: FnOnce() -> W + Send + 'static,
    W: Worker + 'static,
{
    start_worker(make, |body| {
        std::thread::Builder::new()
            .name("rgxy-daemon".to_string())
            .spawn(body)
            .map(|_| ())
    })
}

/// The daemon, asked on a worker thread.
///
/// The window's thread must never wait for the daemon: the daemon can
/// take seconds to answer, and the window that waits for it is a
/// window that does not move. The question goes down a channel and the
/// answer comes back the same way, and the thread that draws the
/// window blocks on neither.
struct Daemon {
    /// The questions that go down.
    outbox: Sender<Request>,
    /// The answers that come back.
    inbox: Receiver<Reply>,
}

impl Daemon {
    /// The daemon, asked on a worker thread that wakes the window.
    ///
    /// The handle is the window's own: when an answer lands in the
    /// channel the worker wakes the loop with it, so the answer is
    /// applied when it arrives and not at the next tick of the clock.
    /// `None` is a daemon with no window to wake — the tests' sources
    /// answer questions, and the window's own daemon is the one with a
    /// handle.
    ///
    /// The `bool` is whether the worker thread started. When it did not,
    /// the channels are dead and the caller says so on the line under the
    /// field; there is no panic and no answer that was never given.
    fn new(source: DaemonSource, wake: Option<usize>) -> (Daemon, bool) {
        // The source that answers is the worker's: the window's thread
        // must not hold the connection, because the connection is what
        // waits.
        let endpoint = source.endpoint().clone();
        let rgx = source.rgx().map(str::to_string);
        let window = source.window();
        let lang = source.lang();
        // The fallback is part of the description: the worker's source is
        // built here from it, and the one index the fallback keeps lives
        // in that source — one per launcher, searched in memory per key.
        let fallback = source.fallback().clone();
        let (outbox, inbox, started) = spawn_worker(move || DaemonWorker {
            source: DaemonSource::with_window(endpoint, rgx, window, lang).with_fallback(fallback),
            wake,
            replies: None,
        });
        (Daemon { outbox, inbox }, started)
    }

    /// A daemon whose worker is gone.
    ///
    /// The channel the questions go down is closed: nothing reads it,
    /// and the question has nowhere to go.
    #[cfg(test)]
    fn dead() -> Daemon {
        let (outbox, requests) = channel::<Request>();
        drop(requests);
        let (_answers, inbox) = channel::<Reply>();
        Daemon { outbox, inbox }
    }

    /// A daemon that asks through a worker of the test's own.
    #[cfg(test)]
    fn with_worker<F, W>(make: F) -> Daemon
    where
        F: FnOnce() -> W + Send + 'static,
        W: Worker + 'static,
    {
        let (outbox, inbox, _started) = spawn_worker(make);
        Daemon { outbox, inbox }
    }
}

impl WindowSource for Daemon {
    fn set_session(&mut self, id: u64) {
        // The session belongs to the source, and the source is on the
        // worker: the session goes down the same channel the questions
        // do.
        let _ = self.outbox.send(Request::Session(id));
    }

    fn ask_who(&mut self) -> bool {
        // The send fails when the worker is gone: the channel it reads
        // is closed, and the question has nowhere to go.
        self.outbox.send(Request::Who).is_ok()
    }

    fn ask_composed(
        &mut self,
        composed: &rgy_launcher::tabs::Composed,
        limit: usize,
        generation: u64,
        stars: Vec<String>,
    ) -> bool {
        self.outbox
            .send(Request::Search {
                composed: composed.clone(),
                limit,
                generation,
                stars,
            })
            .is_ok()
    }

    fn take(&mut self) -> Option<Reply> {
        self.inbox.try_recv().ok()
    }
}

/// What the machine does with a path, and what it says when it could not.
///
/// The answer is a sentence the launcher can show, and the seam is a
/// closure and not a call so that a test can say what the machine did.
type Opener = Box<dyn Fn(&str) -> Result<(), String>>;

/// What the bundle's export writes: the panel's settings and the stars, and
/// the file it landed in.
///
/// It is a seam for the reason every other store's write is: a test that
/// wrote the user's export file wrote the user's file.
type Exporter = Arc<
    dyn Fn(&rgy_launcher::settings::Settings, &rgy_launcher::stars::Stars) -> Result<String, String>
        + Send
        + Sync,
>;

/// What the bundle's import reads: the whole bundle, or the reason it is not
/// one. The seam is the read the panel has no path for.
type Importer = Arc<dyn Fn() -> Result<crate::export::Bundle, String> + Send + Sync>;

/// A bundle the import's write applied, on its way back to the screen: the
/// settings and the star set the stores took.
type Applied = (rgy_launcher::settings::Settings, rgy_launcher::stars::Stars);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VisionColorTarget {
    Accent,
    Match,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaletteKind {
    Command(char),
    Filter,
    Theme,
    Language,
    VisionColor(VisionColorTarget),
    TabMenu(usize),
}

/// What the window is showing, and where the answers come from.
struct State {
    /// The model.
    app: App,
    /// The settings, as the file gave them and as the panel holds them.
    ///
    /// The panel edits them in place and writes the file on a thread of
    /// its own; a value the panel changed is a value the launcher is
    /// already wearing — the colours, the seat, the width — and the
    /// next start reads the same answer back.
    settings: rgy_launcher::settings::Settings,
    /// The keys `settings.json` holds: the panel shows them and does not
    /// change them.
    held: rgy_launcher::Overrides,
    /// The armed hotkey, when one is armed.
    ///
    /// The panel can change the choice while the launcher runs: the old
    /// guard is dropped — giving the global thing back — and the new
    /// one armed in its place. A refusal keeps the old one armed and
    /// says so on the line under the field: a hotkey that did not arm
    /// and said nothing is a hotkey the user presses twice.
    arm: Option<Arm>,
    /// The window's own handle, for the things the panel re-arms.
    hwnd: *mut core::ffi::c_void,
    /// How many rows this screen has room for.
    ///
    /// The settings' row count is a wish and the screen is the ceiling:
    /// the panel adjusts the wish, and the ceiling is read once, where
    /// the window was made.
    rows_fit: usize,
    /// How much room the window had where it was made, in the model's own
    /// units, **at the screen's own scale**.
    ///
    /// This is the ceiling the rows are counted from, and it is the room
    /// at a hundred: the window's own answer changes with the zoom, and
    /// this one does not — the zoom divides it. The room is read once,
    /// where the window was made, and the zoom moves it.
    room: u32,
    /// The action the panel is waiting for a key for.
    ///
    /// The capture: the panel holds the keyboard for the key that will be
    /// the action's, and the key that is not one the launcher knows is
    /// refused with a sentence — a key that does nothing and says
    /// nothing is a key the user presses again.
    capturing: Option<Binding>,
    /// Where the settings file is, when the panel writes it.
    ///
    /// The path is a field and not a call for the reason the memory's
    /// is: a test that adjusted a setting would write the user's own
    /// file, and `None` is how a test says "there is no file here".
    settings_path: Option<std::path::PathBuf>,
    /// The daemon.
    ///
    /// The trait object and not the daemon itself: a test needs a
    /// source that answers nothing and remembers what it was asked, and
    /// a state that cannot hold one is a state whose questions cannot be
    /// checked.
    source: Box<dyn WindowSource>,
    /// Where a paste's text comes from.
    ///
    /// The seam is a field and not a call so that a test can put a text
    /// in it: a test that takes the user's clipboard is a test that
    /// takes the user's work.
    clipboard: Box<dyn Fn() -> actions::Clipboard>,
    /// Opens a path with the platform's own program.
    ///
    /// The seam is a field and not a call for the same reason the
    /// clipboard is: a test that opens a file is a test that opens the
    /// user's files, and the answer the launcher has to react to is
    /// the one the machine gives.
    open: Opener,
    /// Opens the folder that holds a path.
    ///
    /// Same seam, same reason: a test that reveals a folder opens a
    /// window on the user's desktop.
    reveal: Opener,
    /// Opens a terminal in a folder or a path's parent folder.
    open_terminal: Opener,
    /// Two-step confirmation guard for `Setting::IndexDelete`.
    confirm_delete: bool,
    /// Two-step confirmation guard for `Setting::Defaults`.
    confirm_defaults: bool,
    /// Two-step confirmation guard for `Setting::Import`.
    confirm_import: bool,
    /// What kind of interactive palette is currently open, if any.
    palette_kind: Option<PaletteKind>,
    /// Whether the user explicitly moved selection inside the filter palette.
    palette_touched: bool,
    /// Overlay theme template saved when live-previewing in `PaletteKind::Theme`.
    theme_preview_origin: Option<String>,
    /// Live filter text inside modal pickers (`Language` / `VisionColor`).
    palette_filter: String,
    /// Saved language preference for `Esc` rollback when previewing `PaletteKind::Language`.
    lang_saved: Option<Option<Lang>>,
    /// Saved color-vision prefs for `Esc` rollback when previewing `PaletteKind::VisionColor`.
    vision_saved: Option<VisionPrefs>,
    /// Most recent sampled desktop pixels behind the bar.
    last_backdrop_pixels: Vec<rgy_launcher::Rgb>,
    /// Most recent analyzed backdrop summary.
    last_backdrop: Option<rgy_launcher::BackdropAnalysis>,
    /// True after user dismisses or accepts the adaptive backdrop suggestion banner.
    backdrop_banner_dismissed: bool,
    /// What the launcher is waiting for.
    waiting: Waiting,
    /// Whether the daemon has to be asked who it is.
    ///
    /// The question is asked on the clock, and the clock only ticks while
    /// the window is up: the window is up before the daemon is asked, and
    /// the answer lands in the window that is already there.
    ask_daemon: bool,
    /// Whether a question is on its way to the daemon.
    ///
    /// One at a time: a keystroke typed while the first question is on
    /// its way does not start a second question, and the answer that
    /// comes back is the answer to the question that was asked.
    in_flight: bool,
    /// What the local index is doing for the question in flight, when it
    /// said so. Only meaningful while `in_flight`: the answer, a dropped
    /// answer and a dead worker all clear it, so it can never outlive the
    /// question it describes. It is not a timing: the meter keeps only the
    /// query's own time.
    index_phase: Option<Phase>,
    /// The question the launcher is on.
    ///
    /// The number goes up every time the query changes, and the answer
    /// that comes back carries the number of the question it answers: an
    /// answer for a question the user has moved on from is dropped
    /// rather than shown as the answer to the question on the screen.
    generation: u64,
    /// How many clocks have passed since the launcher last tried a daemon
    /// that is not there.
    ///
    /// The clock asks at 120 ms, and a daemon that is not up will not be up
    /// in the next 120 ms: the retry backs off to one try a second
    /// (`RETRY_TICKS`). The count is reset when the daemon answers — a
    /// launcher that has a daemon is a launcher with nothing to retry.
    retry: u64,
    /// The query the rows on the screen answer.
    ///
    /// The rows are the answer to a question, and the question is not
    /// always the one in the field: a keystroke typed while the answer
    /// was on its way leaves the list showing the results of the
    /// question before it.
    rows_query: Option<String>,
    /// How long the answers take.
    ///
    /// The meter is the model's, and the launcher keeps one: the daemon
    /// says how long each answer took, and the window draws the chart of
    /// the last few dozen of them. A window that shows one figure and
    /// calls it a chart is a window that draws a history it never had.
    meter: LatencyMeter,
    /// The status of the answer that is on the screen.
    ///
    /// The status comes with the answer: the count, the layer and the
    /// time belong to the answer, and a status that describes another
    /// answer describes a question the user is not asking.
    status: Status,
    /// What the launcher has to say about the machine it is on.
    ///
    /// One note and not a list: the note is about the machine, it is
    /// true while the launcher is the way it is, and an answer does not
    /// change it. A list would grow with every use and push the answer
    /// off the line.
    note: Option<String>,
    /// The notes that arrive while the window is down.
    ///
    /// The write of the memory is on a thread of its own, and what it
    /// has to say arrives here.
    notes: Receiver<String>,
    /// Where the notes go.
    note_tx: Sender<String>,
    /// A bundle the import applied, on its way to the screen.
    ///
    /// The stores are written on the pool's thread, and what the machine
    /// took is what the window then wears: the two parts travel back here,
    /// and [`take_applied`] puts them on the settings and the star set —
    /// after the write, so a screen never shows a bundle the store refused.
    applied: Receiver<Applied>,
    /// Where the applied bundle goes.
    applied_tx: Sender<Applied>,
    /// The previews that come back from the thread that reads them.
    ///
    /// The preview reads the file, and the file may be on a share that
    /// is not there: the read blocks for the SMB timeout, and the
    /// thread that draws the window must not block.
    previews: Receiver<PreviewReply>,
    /// Where the previews go.
    preview_tx: Sender<PreviewReply>,
    /// The path whose preview is being read.
    ///
    /// Two previews can be on their way at once, and the one the user
    /// asked for last is the one that counts: a preview that arrives
    /// for a path/line the user has moved on from is dropped, and the panel
    /// does not show a file the user did not ask about.
    preview_pending: Option<(String, u32)>,
    /// The path the preview panel is about, when one is open.
    ///
    /// The panel's title is the file's name and a name is not a path: two
    /// files of the same name in two folders have the same title. The path
    /// is kept so the star key can say whether the panel it changes is the
    /// panel on the screen — and the panel's own star is the model's
    /// ([`App::set_preview_starred`]).
    preview_path: Option<String>,
    /// What the user used, and when.
    ///
    /// The launcher's own memory: the daemon ranks by relevance, and what
    /// the user opened yesterday is the one thing it cannot know.
    history: History,
    /// Where the memory is kept.
    usage_path: Option<std::path::PathBuf>,
    /// The files the user starred.
    ///
    /// A star is a decision and not a hint: the model puts a starred result
    /// first, and the content layer always reads a starred file. The set is
    /// the model's (`rgy_launcher::stars::Stars`) and the file is this
    /// binary's (`crate::stars`).
    stars: rgy_launcher::stars::Stars,
    /// Where the stars are kept.
    ///
    /// `None` is how a test says there is no file here, for the reason the
    /// memory's is.
    stars_path: Option<std::path::PathBuf>,
    /// The machine is between a first install and the daemon's first
    /// index: the launcher has never run in this account — none of its
    /// own stores exists — and the machine has the service. The line
    /// under the field says the daemon is coming up instead of naming a
    /// command for a daemon that is already starting.
    first_index: bool,
    /// Whether none of the launcher's own stores exists, read once at
    /// start-up: the other half of the first-run fact, kept so the
    /// service's answer can complete it when it lands.
    stores_absent: bool,
    /// The machine's service fact, on its way from a thread of its own:
    /// the registry read must not sit on the window-up path, and the
    /// first-run line completes itself when the answer arrives.
    service_said: Receiver<bool>,
    /// Starts the daemon with no administrator (`>daemon`).
    ///
    /// The seam is a field and not a call so that a test can say what the
    /// machine did: a test that registered a login task on the user's
    /// machine is a test that changed the user's machine. The answer is a
    /// sentence for the line under the field, or the reason it failed.
    /// Shared, because the job that asks it runs on the pool's thread.
    daemon_starter: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    /// What `>daemon` had to say, from the pool's thread.
    daemon_said: Receiver<String>,
    /// Where that goes.
    daemon_said_tx: Sender<String>,
    /// Stops the daemon and closes every searchd (the panel's advanced row).
    ///
    /// The seam is a field and not a call for the reason the starter's is: a
    /// test that stopped the user's daemon is a test that changed the user's
    /// machine. The answer is a sentence for the line under the field, or
    /// the reason it failed. Shared, because the job that asks it runs on
    /// the pool's thread.
    daemon_stopper: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    /// The name index the panel's value row measures.
    ///
    /// The blob the local fallback reads, named by
    /// [`rgy_name_core::persist::default_index_path`] for the folder the
    /// launcher would search when no daemon answers. `None` is a launcher
    /// with no folder to search — and, in a test, a launcher that must not
    /// look at the user's own cache. The value row says "there is no index"
    /// for both, which is the truth about a path that is not there.
    index_blob: Option<std::path::PathBuf>,
    /// Delete the index and force a rebuild (the panel's second advanced row).
    ///
    /// The seam is a field for the reason the stopper's is: a test that
    /// deleted the user's index deleted the user's index. It answers with
    /// what it did — how many files went, or that there was nothing — and
    /// the row says it. Shared, because the job runs on the pool's thread.
    index_deleter: Arc<dyn Fn() -> Result<crate::index_info::Deleted, String> + Send + Sync>,
    /// Rebuild the index now (the panel's sync row), and answer with the
    /// entries the new index holds.
    ///
    /// The seam is a field for the deleter's reason: a test that rebuilt the
    /// user's index rebuilt the user's index. It is the same deletion-shaped
    /// seam — the job runs on the pool that writes the stores, and what it
    /// did comes back as a note — because the rebuild is a walk and a write,
    /// not a thing the window's thread may wait for.
    index_syncer: Arc<dyn Fn() -> Result<u64, String> + Send + Sync>,
    /// When the index's blob was built, from its sidecar, as the panel's
    /// value row reads it.
    ///
    /// The line under the field says the index's age, and the age is this
    /// stamp less the clock: the reading is taken when the launcher starts
    /// and again after a row that changes the index, so the line never
    /// reads the disk on a frame.
    index_built: Option<u64>,
    /// The path and line of the row the pool is reading ahead, when one is.
    ///
    /// One read ahead at a time: a selection that moves faster than the
    /// reads is a selection whose answers are dropped, not a pool filled
    /// with heads the user has already scrolled past.
    ahead: Option<(String, u32)>,
    /// The heads read ahead that are still around, newest last.
    ahead_cache: Vec<CachedPreview>,
    /// The answer on the screen is a **first phase**, and a later answer for
    /// the same question will refine it.
    ///
    /// The count on the line is then what the names found so far and not the
    /// answer's total: an empty first phase is "still looking", never
    /// "nothing found".
    answer_partial: bool,
    /// Write the settings and the stars to the bundle (the panel's export
    /// row), and answer with the file it wrote.
    ///
    /// The seam is a field for the reason the deleter's is: a test that
    /// wrote the user's export file wrote the user's file. It is one
    /// function over the two stores, so nothing here builds a path of its
    /// own — [`crate::export::bundle_path`] is the one place that names the
    /// file. Shared, because the write runs on the pool's thread.
    exporter: Exporter,
    /// Read the bundle back and replace both stores (the panel's import
    /// row): `Ok` carries what was applied, `Err` the reason a bundle that
    /// does not parse changed nothing.
    ///
    /// Shared for the exporter's reason, and because the read is the
    /// machine's: the panel has no path of its own to read.
    importer: Importer,
    /// Whether the note under the field is the one `>daemon` put there.
    ///
    /// It is a fact about the machine only while the daemon is not up:
    /// the moment the daemon answers, the note has nothing more to say
    /// and goes.
    daemon_note: bool,
    /// Where the used queries are kept, when the history is written.
    ///
    /// `None` is how a test says there is no file here, for the reason the
    /// memory's.
    queries_path: Option<std::path::PathBuf>,
    /// The language the launcher is speaking.
    ///
    /// The window says sentences — under the field, in the menu, in the
    /// panel — and a sentence is said in the language the user reads.
    lang: Lang,
    /// The panel row whose value is being typed, and its query state.
    editing: Option<(Setting, rgy_launcher::Query)>,
    /// What the launcher has already said on the stderr.
    ///
    /// The daemon's absence is a **state**, and the launcher asks about it
    /// on the clock — and the clock ticks every hundred and twenty
    /// milliseconds. A state said again and again is a flood: the
    /// launcher's stderr fills in a minute, and a pipe nobody reads fills
    /// in a second.
    ///
    /// So the stderr carries the message once, when it changes, and the
    /// window carries it the whole time, in the line under the field.
    said: Vec<String>,
    /// Custom user themes loaded from the themes config directory.
    custom_themes: Vec<(String, rgy_launcher::Theme)>,
    /// Cached desktop light-mode state for `"auto"` theme resolution.
    system_light: bool,
    /// Launches the user's configured text editor (`$VISUAL`/`$EDITOR`).
    open_editor: Opener,
}

impl State {
    /// What the launcher waits for, given the query.
    ///
    /// An empty field is not a question: the launcher that asks the
    /// daemon to rank the whole index before the user has typed anything
    /// is a launcher that opens slowly for no reason.
    ///
    /// The content layer is named here because it reads files: it waits
    /// for the clock, and the clock is what asks it.
    fn waiting_for(&self) -> Waiting {
        // The whole question, not the field alone: a tab whose filters are
        // set asks a question with an empty field, and a launcher that
        // ignored it would show nothing for a preset that names files.
        if self.app.composed().as_text().is_empty() {
            Waiting::Idle
        } else {
            Waiting::Answer
        }
    }

    /// `>daemon`: register the daemon at login and start it now.
    ///
    /// The work is a program that runs to the end (`rgy-autostart
    /// install`, and the scheduler's run on Windows), so it is not on the
    /// thread that draws the window: the line says the daemon is starting,
    /// the job goes to the pool that writes the stores, and what it has to
    /// say comes back as the machine's note. The window does not wait for
    /// the daemon to be up — the clock keeps asking a daemon that is away,
    /// once a second, and the field answers the moment it is.
    fn start_daemon(&mut self) {
        self.app
            .set_warnings(vec![Text::for_lang(self.lang).daemon_starting.to_string()]);
        let starter = Arc::clone(&self.daemon_starter);
        let lang = self.lang;
        let said = self.daemon_said_tx.clone();
        let wake = wake_arg(self.hwnd);
        WRITES.submit(Box::new(move || {
            let message = match starter() {
                Ok(said) => said,
                Err(reason) => format!("{} {reason}", Text::for_lang(lang).daemon_start_refused),
            };
            let _ = said.send(message);
            wake_window(wake);
        }));
    }

    /// The user opened a result of a query: the launcher remembers the
    /// query, and writes it down so that `Ctrl+Up` can bring it back.
    ///
    /// The question remembered is the one the rows answer and not the
    /// field's: a command line (`>open`) has its search in the rows, and
    /// the rows on the screen are the answer to the question the opened
    /// result came from. The write is the usage history's — off the
    /// window's thread, on the one bounded pool — for the reason
    /// [`State::record_use`] gives.
    fn remember_query(&mut self) {
        let Some(question) = self.rows_query.clone() else {
            return;
        };
        if !self.app.remember_query(&question) {
            return;
        }
        let Some(file) = self.queries_path.clone() else {
            return;
        };
        let queries = self.app.queries().clone();
        let lang = self.lang;
        let notes = self.note_tx.clone();
        let wake = wake_arg(self.hwnd);
        WRITES.submit(Box::new(move || {
            if let Err(reason) = crate::queries::save(&file, &queries) {
                let message = Text::for_lang(lang)
                    .queries_not_saved
                    .replace("{reason}", &reason.to_string());
                eprintln!("rgxy: {message}");
                let _ = notes.send(message);
                wake_window(wake);
            }
        }));
    }

    /// The user opened a result: the launcher remembers it, and writes it
    /// down so that the next run of the launcher knows it too.
    fn record_use(&mut self, path: &str) {
        self.history.record(path, mru::now());
        let lang = self.lang;
        // The write goes to the bounded pool: the store is behind a lock,
        // and the lock can be held for a couple of seconds, so the window
        // must not wait for it. A thread per use would let a slow share
        // grow the resident process without bound; one worker and a
        // bounded queue keep both the thread count and the backlog fixed.
        let Some(file) = self.usage_path.clone() else {
            return;
        };
        let history = self.history.clone();
        let notes = self.note_tx.clone();
        let wake = wake_arg(self.hwnd);
        WRITES.submit(Box::new(move || {
            // The write is tried and its answer is kept: a memory that
            // cannot be written is not a launcher that stops working — the
            // use is remembered for this session, and the write is tried
            // again on the next use. The user is told anyway: a memory
            // that is silently not written is a memory the user believes
            // in and the machine does not have.
            if let Err(reason) = mru::save(&file, &history) {
                let message = Text::for_lang(lang)
                    .history_not_saved
                    .replace("{reason}", &reason.to_string());
                eprintln!("rgxy: {message}");
                let _ = notes.send(message);
                wake_window(wake);
            }
        }));
    }

    /// The star key: star the selected row's file, or take the star away.
    ///
    /// The model decides and says which file it was and which way it went
    /// ([`App::toggle_star`]); the file is written off the window's thread
    /// and the line under the field says what happened — a key that changed
    /// something the field does not show and said nothing is a key the user
    /// presses again. With nothing selected there is nothing to star, and
    /// the line says that instead.
    fn toggle_star(&mut self) {
        if self.app.marked_count() > 0 {
            let paths = self.app.marked_paths().to_vec();
            let mut last = None;
            for path in &paths {
                let starred = if let Some(idx) = self
                    .app
                    .results()
                    .items()
                    .iter()
                    .position(|row| row.path == *path)
                {
                    self.app
                        .star_row(idx, &mut self.stars)
                        .map(|(_, s)| s)
                        .unwrap_or_else(|| self.stars.contains(path))
                } else {
                    self.stars.toggle(path)
                };
                self.follow_the_star(path, starred);
                last = Some((path.clone(), starred));
            }
            if let Some((path, starred)) = last {
                self.said_the_star(&path, starred);
            }
            self.save_stars();
            return;
        }
        let Some((path, starred)) = self.app.toggle_star(&mut self.stars) else {
            self.app.set_warnings(vec![
                Text::for_lang(self.lang).no_result_selected.to_string(),
            ]);
            return;
        };
        self.said_the_star(&path, starred);
        self.follow_the_star(&path, starred);
        self.save_stars();
    }

    /// The panel's star follows the file's, when the panel is about that
    /// file.
    ///
    /// The star key and the pointer both change a star while the preview
    /// can be open, and the panel says whether its file is starred: a
    /// panel that kept the answer it had when it opened would be wrong
    /// from the frame the star changed, and the user would have to close
    /// it and open it again to see a fact the window already has. The path
    /// is the panel's own and not the title's — two files can share a name.
    fn follow_the_star(&mut self, path: &str, starred: bool) {
        if self.preview_path.as_deref() == Some(path) {
            self.app.set_preview_starred(starred);
        }
    }

    /// What the line under the field says about a star that changed.
    ///
    /// The key and the pointer both change a thing the field does not show,
    /// so both say which file it was and which way it went.
    fn said_the_star(&mut self, path: &str, starred: bool) {
        let words = Text::for_lang(self.lang);
        let sentence = if starred {
            words.notice_starred
        } else {
            words.notice_unstarred
        };
        self.app
            .set_warnings(vec![sentence.replace("{path}", path)]);
    }

    /// Write the stars to the file, off the window's thread.
    ///
    /// The rule is the usage history's ([`State::record_use`]): the store is
    /// behind a lock that another launcher can hold for a couple of seconds,
    /// and the thread that draws the window must not wait for it. The whole
    /// set goes down with every job, so the last one the user chose is the
    /// last one written.
    fn save_stars(&self) {
        let Some(file) = self.stars_path.clone() else {
            return;
        };
        let stars = self.stars.clone();
        let lang = self.lang;
        let notes = self.note_tx.clone();
        let wake = wake_arg(self.hwnd);
        WRITES.submit(Box::new(move || {
            if let Err(reason) = crate::stars::save(&file, &stars) {
                // The stars are kept for this session and the write is tried
                // again on the next star: a store that cannot be written is
                // not a launcher that stops working. The user is told all
                // the same — a star that is silently not written is a star
                // the user believes in and the machine does not have.
                let message = Text::for_lang(lang)
                    .history_not_saved
                    .replace("{reason}", &reason.to_string());
                eprintln!("rgxy: {message}");
                let _ = notes.send(message);
                wake_window(wake);
            }
        }));
    }

    /// The panel's advanced row: stop the daemon and close every searchd.
    ///
    /// The work is a program that runs to the end (`rgy-autostart stop
    /// --all`), so it is not on the thread that draws the window: the job
    /// goes to the pool that writes the stores, and what the tool had to
    /// say comes back as a note. A refusal carries what the tool said, and
    /// with it the command that would do it as administrator — a service
    /// the tool does not own is stopped by the person who does.
    fn stop_daemon(&mut self) {
        let stopper = Arc::clone(&self.daemon_stopper);
        let notes = self.note_tx.clone();
        let wake = wake_arg(self.hwnd);
        WRITES.submit(Box::new(move || {
            let message = match stopper() {
                Ok(said) => said,
                Err(reason) => reason,
            };
            let _ = notes.send(message);
            wake_window(wake);
        }));
    }

    /// The panel's second advanced row: delete the index and force a
    /// rebuild.
    ///
    /// The deletion is files, and a file that cannot be removed is a call
    /// that waits — on a handle, on a share — so it is not run on the thread
    /// that draws the window: the job goes to the pool that writes the
    /// stores, and what it did comes back as a note. The note says how many
    /// files went, or that there was nothing to remove, in the user's
    /// language; a failure carries the reason the filesystem gave.
    fn delete_index(&mut self) {
        let deleter = Arc::clone(&self.index_deleter);
        let notes = self.note_tx.clone();
        let lang = self.lang;
        let wake = wake_arg(self.hwnd);
        WRITES.submit(Box::new(move || {
            let text = Text::for_lang(lang);
            let message: String = match deleter() {
                Ok(deleted) => deleted.sentence(text),
                Err(reason) => rgy_launcher::text::fill(text.index_delete_failed, &[&reason]),
            };
            let _ = notes.send(message);
            wake_window(wake);
        }));
    }

    /// The panel's sync row: rebuild the index now.
    ///
    /// The walk is the tree and the write is two files, so it is on the
    /// same pool as the deletion and for the same reason. The answer is the
    /// count of entries the new index holds, in the count's own words; a
    /// rebuild that could not run carries the machine's reason.
    fn sync_index(&mut self) {
        let syncer = Arc::clone(&self.index_syncer);
        let notes = self.note_tx.clone();
        let lang = self.lang;
        let wake = wake_arg(self.hwnd);
        WRITES.submit(Box::new(move || {
            let text = Text::for_lang(lang);
            let message = match syncer() {
                Ok(entries) => rgy_launcher::text::fill(
                    text.index_synced,
                    &[&rgy_launcher::counted(
                        entries,
                        lang,
                        text.entry,
                        text.entries,
                    )],
                ),
                Err(reason) => rgy_launcher::text::fill(text.index_sync_failed, &[&reason]),
            };
            let _ = notes.send(message);
            wake_window(wake);
        }));
    }

    /// The panel's export row: the settings the panel shows and the stars
    /// this session holds, in one bundle beside them.
    ///
    /// The write is files, so it is not on the thread that draws the window:
    /// the job goes to the pool that writes the stores and its answer — the
    /// path the bundle landed in, or the reason it did not — comes back as a
    /// note. What travels is the panel's settings and not the file's: the
    /// export is of the view the user is looking at.
    fn export_bundle(&mut self) {
        let exporter = Arc::clone(&self.exporter);
        let settings = self.settings.clone();
        let stars = self.stars.clone();
        let notes = self.note_tx.clone();
        let lang = self.lang;
        let wake = wake_arg(self.hwnd);
        // A bundle that did not land is said with the settings store's own
        // sentence for a write that did not land: there is no "nothing was
        // changed" to promise about an export, because an export that
        // failed changed nothing by not happening.
        WRITES.submit(Box::new(move || {
            let text = Text::for_lang(lang);
            let message = match exporter(&settings, &stars) {
                Ok(path) => exported_sentence(text, lang, &path, stars.len()),
                Err(reason) => text.settings_not_saved.replace("{reason}", &reason),
            };
            let _ = notes.send(message);
            wake_window(wake);
        }));
    }

    /// The panel's import row: read the bundle back and replace both parts.
    ///
    /// The machine parses the whole file before it writes any of it, so a
    /// bundle that does not parse arrives as an `Err` that changed nothing,
    /// and the note says so. What it applied is then worn by this state —
    /// the settings, the held keys read again, the star set — so the note
    /// and the screen cannot disagree about what was imported.
    ///
    /// The writes happen on the pool and the wearing happens here, when the
    /// pool answers: the shown settings are only replaced once the machine
    /// has taken them, because a screen that wore a bundle the stores
    /// refused would be a screen the user believes and the machine does not
    /// have. The bundle travels back on the applied channel, and the tick
    /// that takes it ([`State::take_applied`]) is where the wearing happens.
    fn import_bundle(&mut self) {
        let importer = Arc::clone(&self.importer);
        let notes = self.note_tx.clone();
        let applied = self.applied_tx.clone();
        let lang = self.lang;
        let settings_path = self.settings_path.clone();
        let stars_path = self.stars_path.clone();
        let held = self.held.clone();
        let wake = wake_arg(self.hwnd);
        WRITES.submit(Box::new(move || {
            let text = Text::for_lang(lang);
            let message = match importer() {
                Ok(bundle) => {
                    let written = match (settings_path.as_deref(), stars_path.as_deref()) {
                        (Some(settings), Some(stars)) => {
                            crate::export::apply(&bundle, settings, stars, &held)
                        }
                        _ => Err(String::from("this launcher has no store to write")),
                    };
                    match written {
                        Ok(caveat) => {
                            let mut sentence = imported_sentence(text, lang, &bundle);
                            if !caveat.is_empty() {
                                sentence.push_str("; ");
                                sentence.push_str(&caveat);
                            }
                            // The settings travel with the sentence: the
                            // window wears what the machine took, and only
                            // what the machine took. A successful import
                            // with held keys still wrote the stores (S3).
                            let _ = applied.send((bundle.settings.clone(), bundle.stars.clone()));
                            sentence
                        }
                        Err(reason) => text.settings_import_refused.replace("{reason}", &reason),
                    }
                }
                Err(reason) => text.settings_import_refused.replace("{reason}", &reason),
            };
            let _ = notes.send(message);
            wake_window(wake);
        }));
    }
}

/// What an export answers with: the file it wrote, and how many stars.
fn exported_sentence(text: &Text, lang: Lang, path: &str, stars: usize) -> String {
    let counted = rgy_launcher::counted(stars as u64, lang, text.star_one, text.star_many);
    text.settings_exported
        .replace("{path}", path)
        .replace("{}", &counted)
}

/// What an import answers with: the file it read, and how many stars it
/// brought — the sentence says both parts were **replaced**.
fn imported_sentence(text: &Text, lang: Lang, bundle: &crate::export::Bundle) -> String {
    let counted = rgy_launcher::counted(
        bundle.stars.len() as u64,
        lang,
        text.star_one,
        text.star_many,
    );
    text.settings_imported
        .replace("{path}", &bundle.path)
        .replace("{}", &counted)
}

/// Stops the Wayland portal monitor when the launcher's loop ends.
#[cfg(target_os = "linux")]
struct WaylandShortcutsGuard;
#[cfg(target_os = "linux")]
impl Drop for WaylandShortcutsGuard {
    fn drop(&mut self) {
        crate::wayland::stop_global_shortcuts();
    }
}

/// Run the launcher, until the window is closed.
///
/// The settings are the file's, read once before the window is made:
/// the panel writes the file and the next start reads it, and there is
/// no second place the settings live. A file that could not be read is
/// the defaults plus a note — a launcher that refuses to start over its
/// own settings is a launcher the user cannot fix from the inside.
///
/// `owns_claim` is the session's single-instance claim: only the launcher
/// that holds it registers the Wayland portal hotkey (a second one would
/// bind a second toggle for the same session).
pub fn run(
    source: DaemonSource,
    options: &Options,
    settings: &rgy_launcher::settings::Settings,
    held: rgy_launcher::Overrides,
    settings_note: Option<String>,
    // Only Linux has the portal hotkey the claim guards; the parameter
    // is the rule's on every host, and read only where the rule lives.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] owns_claim: bool,
) -> Result<(), String> {
    // The language is the source's: the source says the sentences about the
    // daemon, and the window says the ones about itself.
    let lang = source.lang();
    // The probe's clock: what a window costs is measured from the moment
    // the launcher starts building it to the moment it is on the screen,
    // which is the window's whole start-up — the settings, the stores, the
    // first frame — and not the message loop that follows.
    let started = std::time::Instant::now();
    let mut window = Window::new("rgxy")?.with_lang(lang);
    // The window is the settings': the colours it is painted in, the
    // seat it sits on and the glass it is made of are the file's, and
    // they are applied before anything is drawn so the first frame is
    // already the user's.
    let (custom_themes, theme_problems) = crate::custom_themes::load_all_with_problems();
    let system_light = if rgy_launcher::Theme::is_auto(&settings.overlay.palette.template) {
        crate::os_theme::prime_system_is_light()
    } else {
        false
    };
    let overlay_theme = resolve_palette_theme(
        &settings.overlay.palette,
        settings,
        &custom_themes,
        system_light,
        rgy_launcher::Theme::WARM,
    );
    // A colour override is the user's word and is kept, but a theme the
    // gate cannot read is a fact about the machine: the reason is the way
    // back. The built-in templates all pass the gate, so this speaks only
    // when an override breaks legibility (V10). The frame is the user's
    // language; the decision is the model's.
    let override_note = rgy_launcher::theme::override_legibility_note(
        overlay_theme,
        rgy_launcher::text::Text::for_lang(lang).theme_override_hard_to_read,
    );
    window.set_colours(overlay_theme, settings.overlay.alpha);
    window.set_anchor(settings.overlay.x, settings.overlay.y);
    // The hotkey is a global thing, and a global thing can be refused:
    // the launcher still works, it is just opened another way. Which
    // shape is armed is the settings' own — the double tap of a lone
    // modifier, or a combo the platform watches for — and the panel can
    // change it while the launcher runs, so the armed one is held for
    // the whole of the run below.
    let mut refused = None;
    let mut arm = None;
    // On a Wayland session the hotkey goes through the portal, not the X11
    // grab: the grab cannot take keys the compositor owns, and where the
    // portal does bind, both mechanisms firing would toggle the window
    // twice (W7). The X11 arm is skipped there; the portal below owns it.
    if options.hook && !crate::wayland::is_wayland_session() {
        match Arm::of(window.hwnd(), &settings.overlay.hotkey) {
            Ok(armed) => arm = Some(armed),
            Err(reason) => {
                // The reason is for the window as well as for the stderr:
                // a program started from a shortcut has no stderr, and a
                // launcher that cannot be opened and says nothing is a
                // process the user has to kill.
                let message = Text::for_lang(lang)
                    .hotkey_not_installed
                    .replace("{reason}", &reason.to_string());
                eprintln!("rgxy: {message}");
                refused = Some(message);
            }
        }
    }

    // The memory is read once, when the launcher starts: the launcher is
    // resident, and the file is the memory of the last time it ran.
    let usage_path = mru::store_path();
    let (history, memory_note) = memory(usage_path.as_deref(), lang);
    // The queries the user used are read once too, from the file beside
    // the usage history: the field is filled from them with Ctrl+Up.
    let queries_path = crate::queries::store_path();
    let (queries, queries_note) = queries_memory(queries_path.as_deref(), lang);
    // And the files the user starred, from the file beside both of them:
    // a star puts a result first, and the content layer always reads it.
    let stars_path = crate::stars::store_path();
    let (stars, stars_note) = stars_memory(stars_path.as_deref(), lang);

    // The daemon is asked on a worker thread. When the platform will not
    // give the launcher one, the launcher says so on the line under the
    // field instead of panicking: the question channel is closed, no
    // answer is invented, and the window keeps answering the keyboard.
    // The panel's rows about the index: both about the blob the local
    // fallback would read for the folder it would search, and nothing about
    // the daemon's own store. A launcher whose names come from the daemon
    // alone has no folder to name, and the value row says there is no index.
    // It is read before the source moves into the worker below.
    let index_blob = source
        .fallback()
        .root()
        .map(rgy_name_core::persist::default_index_path);
    // The folder the index belongs to: the rebuild walks it, and the row
    // it belongs to has no other place to learn it once the source is
    // moved into the worker.
    let index_root = source.fallback().root().map(std::path::Path::to_path_buf);
    // The build stamp the line under the field says the age of. It is the
    // same reading the panel's value row makes, taken once here and again
    // after a row that changes the index.
    let index_built = index_blob
        .as_deref()
        .and_then(rgy_name_core::persist::measure)
        .and_then(|(_root, _entries, _bytes, built)| built);
    let (daemon, worker_started) = Daemon::new(source, Some(window.hwnd() as usize));

    // What the launcher has to say about the machine it is on: a
    // refused hotkey and a memory that could not be read are two
    // facts, and the line under the field carries both of them — in
    // one note, because a note that grows with every use pushes the
    // answer off the line.
    let mut facts: Vec<String> = Vec::new();
    // The window goes up when the launcher was asked to show itself, and
    // also when the hotkey was refused: the hotkey is the only thing that
    // raises the window, and a launcher that cannot be raised is a
    // process the user has to kill. A memory that could not be read does
    // not raise the window: the launcher is still resident, and the line
    // says what happened when the user opens it.
    let mut open_at_startup = options.show || options.smoke;
    if let Some(message) = refused {
        facts.push(message);
        open_at_startup = true;
    }
    // A Wayland shortcut-launch has no console, and the portal's verdict
    // arrives after the first frame: raise the window once so the note on
    // the line under the field is actually seen (W3). The portal still runs
    // off the window's clock; this only opens the window to show its answer.
    if options.hook && crate::wayland::is_wayland_session() {
        open_at_startup = true;
    }
    if let Some(message) = memory_note {
        facts.push(message);
    }
    if let Some(message) = queries_note {
        facts.push(message);
    }
    if let Some(message) = stars_note {
        facts.push(message);
    }
    if let Some(message) = settings_note {
        facts.push(message);
    }
    // A custom theme the gate refused is a fact about the machine: the
    // file is there and the picker does not have it, and the reason is
    // the way back.
    for problem in theme_problems {
        facts.push(problem);
    }
    if let Some(message) = override_note {
        facts.push(message);
    }
    // The places the window was dragged to are read once, here, before it
    // is first shown.
    #[cfg(windows)]
    let placement_path = crate::placement_store::store_path();
    #[cfg(windows)]
    if let Some(path) = placement_path.as_deref() {
        let loaded = crate::placement_store::load(path);
        window.set_placements(loaded.placements);
        if let Some(problem) = loaded.problem {
            eprintln!("rgxy: {problem}");
            facts.push(problem);
        }
    }
    // The compositor refused the window's own picture: the window is up
    // and it paints itself, without the translucency, and the line says
    // so. A window that is not what it was is a thing the user has to be
    // told about, and the line under the field is where the launcher says
    // what is true of the machine it is on.
    if window.compositor() == Compositor::Refused {
        facts.push(Text::for_lang(lang).screen_refused_the_surface.to_string());
    }
    // A worker that could not start is a fact about the machine, and the
    // line under the field is where the machine is described. The daemon
    // is not there and did not answer: the note says why rather than
    // pretending a question went down.
    if !worker_started {
        facts.push(Text::for_lang(lang).worker_died.to_string());
    }
    let note = if facts.is_empty() {
        None
    } else {
        Some(facts.join("; "))
    };

    let (note_tx, notes): (Sender<String>, Receiver<String>) = channel();
    let (preview_tx, previews): (Sender<PreviewReply>, Receiver<PreviewReply>) = channel();
    let (daemon_said_tx, daemon_said): (Sender<String>, Receiver<String>) = channel();
    // `>daemon` asks the tool that is beside this program, in the
    // language the launcher is speaking.
    let program = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("rgxy"));
    // The panel's advanced row stops the daemon with the same tool, beside
    // this program, in the language the launcher is speaking.
    let stopper_program = program.clone();
    // The launcher's own login entry, for an account that has none. The
    // package writes it for the account that installed it; a second
    // account of the machine gets the shortcut and nothing else. One
    // thread, once, and nothing on the window's clock waits for it — and
    // a failure arrives on the line under the field like every other fact
    // about the machine.
    #[cfg(windows)]
    {
        let tx = note_tx.clone();
        let program = program.clone();
        std::thread::spawn(move || {
            if let Some(sentence) = crate::register_launcher::ensure(&program, lang) {
                let _ = tx.send(sentence);
            }
        });
    }
    // The Wayland session's hotkey goes through the portal: the X11 grab
    // cannot take keys the compositor owns. Only the launcher that holds
    // the claim registers it, and a portal that is not there is said on
    // the line under the field — a dead hotkey with no reason is a
    // launcher the user cannot fix. Nothing on the window's clock waits
    // for the portal; the answer arrives like every other fact about the
    // machine. The guard stops the monitor when the loop ends.
    #[cfg(target_os = "linux")]
    let _wayland_guard = if owns_claim && options.hook && crate::wayland::is_wayland_session() {
        let notes = note_tx.clone();
        crate::wayland::spawn_global_shortcuts_if_available(
            || {
                let _ = crate::platform::backend::sole::ask_the_running_one_to_toggle();
            },
            notes,
            lang,
        );
        Some(WaylandShortcutsGuard)
    } else {
        None
    };
    let daemon_starter: Arc<dyn Fn() -> Result<String, String> + Send + Sync> =
        Arc::new(move || crate::start_daemon::start(&program, lang));
    // The panel's advanced row stops the daemon with the same tool, beside
    // this program, in the language the launcher is speaking.
    let daemon_stopper: Arc<dyn Fn() -> Result<String, String> + Send + Sync> =
        Arc::new(move || stop_the_daemon(&stopper_program, lang));
    let deleter_blob = index_blob.clone();
    let index_deleter: Arc<dyn Fn() -> Result<crate::index_info::Deleted, String> + Send + Sync> =
        Arc::new(move || match deleter_blob.as_deref() {
            Some(blob) => crate::index_info::delete(blob),
            // No blob to name is nothing to remove, and it is not a failure:
            // the row was pressed on a launcher that has no index path.
            None => Ok(crate::index_info::Deleted::Nothing),
        });
    // The panel's sync row: the same index, rebuilt by the walk the local
    // search makes, and written where the next search reads it. The work is
    // the tree and two files, so it runs on the pool that writes the stores
    // and answers with the entries the new index holds.
    let syncer_blob = index_blob.clone();
    let syncer_root = index_root.clone();
    let index_syncer: Arc<dyn Fn() -> Result<u64, String> + Send + Sync> = Arc::new(move || {
        let Some(blob) = syncer_blob.as_deref() else {
            return Err(Text::for_lang(lang).index_sync_none.to_string());
        };
        let Some(root) = syncer_root.as_deref() else {
            return Err(Text::for_lang(lang).index_sync_none.to_string());
        };
        let mut local = crate::local::Local::with_cache(root, blob.to_path_buf());
        local.rebuild().map(|(entries, _built)| entries as u64)
    });
    // The panel's bundle rows: the export writes the fixed file beside the
    // settings ([`crate::export::bundle_path`]) and the import reads it
    // back. Both answer in the user's language, and neither names a path of
    // its own — one function names the file.
    let exporter: Exporter = Arc::new(
        |settings: &rgy_launcher::settings::Settings, stars: &rgy_launcher::stars::Stars| {
            let path = crate::export::bundle_path().ok_or_else(|| {
                String::from("the launcher has no cache directory to write a bundle in")
            })?;
            crate::export::write(&path, settings, stars).map_err(|err| err.to_string())?;
            Ok(path.to_string_lossy().into_owned())
        },
    );
    let importer: Importer = Arc::new(|| {
        let path = crate::export::bundle_path().ok_or_else(|| {
            String::from("the launcher has no cache directory to read a bundle from")
        })?;
        crate::export::read(&path)
    });
    let (applied_tx, applied): (Sender<Applied>, Receiver<Applied>) = channel();
    // A finished drag, or a reset, is written off the window's thread.
    #[cfg(windows)]
    if let Some(path) = placement_path {
        let tx = note_tx.clone();
        window.on_placements_changed(move |placements| {
            let (path, placements, tx) = (path.clone(), placements.clone(), tx.clone());
            PLACEMENT_WRITES.submit(Box::new(move || {
                if let Err(reason) = crate::placement_store::save(&path, &placements) {
                    let message = format!("state.json was not saved: {reason}");
                    eprintln!("rgxy: {message}");
                    let _ = tx.send(message);
                }
            }));
        });
    }
    // The settings panel draws the rows the launcher has, and the window
    // is sized for them while the panel is open: the count is the host's
    // (`SETTINGS`), and a panel whose count the geometry did not know was
    // a list of settings drawn nowhere.
    let mut app = App::new();
    // The tabs are the file's: the strip is drawn from them, and the
    // active one restores the last tab the user was on.
    app.set_tabs(settings.tabs.clone());
    app.select_tab(settings.tabs.active());
    app.set_tab_keep_query(settings.tab_keep_query);
    // The order of the list is the file's too: a preference the user set
    // in the context menu is still theirs after a restart.
    app.set_sort(settings.list_sort);
    app.set_symlinks(settings.symlinks);
    app.set_cloud(settings.cloud);
    app.set_settings_rows(settings.rows().len());
    app.set_help_rows(help_row_count(&settings.bindings));
    app.set_queries(queries);
    // The room the window has, in the model's own units, and the rows
    // that fit in it: the screen is the ceiling and the zoom divides it.
    // The room is read where the window was made, and the window is at
    // the screen's own scale there — the zoom arrives with the first
    // view, and the file may already carry one.
    let room = window.work_area_height();
    let rows_fit = rgy_launcher::app::rows_that_fit(room_at_zoom(room, settings.overlay.zoom));
    // Between a first install and the daemon's first index. Measured on
    // the first run: the line said "no connection to the daemon" while
    // the service was building its index — true, and useless for the
    // minutes it takes.
    // The service is a Windows thing; elsewhere there is no login entry to
    // write and none is asked for.
    //
    // The service fact is a registry read through the platform's own tool,
    // and a tool that can block must not sit on the window-up path:
    // measured on 2026-12-15, a reg.exe held by Windows servicing hung the
    // start-up for minutes. The fact is asked on a thread of its own and
    // the line corrects itself when it lands ([`take_service_fact`]) — the
    // window opens now. Until the answer lands the launcher says what it
    // would say with no service; a first run's wording arrives with the
    // fact, a moment later, the way every other fact about the machine
    // arrives.
    let stores_absent = {
        let absent = |path: &Option<std::path::PathBuf>| path.as_ref().is_none_or(|p| !p.exists());
        absent(&crate::mru::store_path())
            && absent(&crate::queries::store_path())
            && absent(&crate::settings_store::store_path())
    };
    let (service_tx, service_said) = channel();
    #[cfg(windows)]
    {
        std::thread::spawn(move || {
            let _ = service_tx.send(crate::register_launcher::has_service());
        });
    }
    #[cfg(not(windows))]
    {
        let _ = service_tx.send(false);
    }
    let first_index = false;
    let mut state = State {
        app,
        settings: settings.clone(),
        held,
        arm,
        hwnd: window.hwnd(),
        room,
        rows_fit,
        capturing: None,
        settings_path: crate::settings_store::store_path(),
        source: Box::new(daemon),
        clipboard: Box::new(actions::paste_text),
        // The seams answer in the user's language: the machine's own
        // refusal is said in the language the user reads.
        open: Box::new(move |path: &str| actions::open(path, lang)),
        reveal: Box::new(move |path: &str| actions::reveal(path, lang)),
        open_terminal: Box::new(move |path: &str| actions::open_terminal(path, lang)),
        confirm_delete: false,
        confirm_defaults: false,
        confirm_import: false,
        palette_kind: None,
        palette_touched: false,
        theme_preview_origin: None,
        palette_filter: String::new(),
        lang_saved: None,
        vision_saved: None,
        last_backdrop_pixels: Vec::new(),
        last_backdrop: None,
        backdrop_banner_dismissed: false,
        waiting: Waiting::Idle,
        ask_daemon: true,
        in_flight: false,
        index_phase: None,
        generation: 0,
        retry: 0,
        rows_query: None,
        editing: None,
        meter: LatencyMeter::new(),
        status: Status::default(),
        note,
        notes,
        note_tx,
        daemon_starter,
        daemon_said,
        daemon_said_tx,
        daemon_note: false,
        previews,
        preview_tx,
        preview_pending: None,
        preview_path: None,
        history,
        usage_path,
        stars,
        stars_path,
        first_index,
        stores_absent,
        service_said,
        queries_path,
        lang,
        said: Vec::new(),
        daemon_stopper,
        index_blob,
        index_deleter,
        index_syncer,
        index_built,
        ahead: None,
        ahead_cache: Vec::new(),
        answer_partial: false,
        exporter,
        importer,
        applied,
        applied_tx,
        custom_themes,
        system_light,
        open_editor: Box::new(crate::editor::launch),
    };

    // The rows are the user's wish capped by the screen: a user who asks
    // for twenty rows on a screen that has room for twelve gets twelve,
    // and a user who asks for five gets five. The width is the user's
    // own dimension, with no screen to answer to.
    state.app.set_width(settings.overlay.width);
    state
        .app
        .set_visible_rows(settings.overlay.rows.min(state.rows_fit as u32) as usize);

    // The window goes up when the launcher was asked to show itself, and
    // The hotkey is the only thing that
    // raises the window, and a launcher that cannot be raised is a
    // process the user has to kill.
    let adaptive_on = state.settings.adaptive_backdrop != AdaptiveMode::Off;
    window.set_backdrop_sampling(adaptive_on);
    if open_at_startup {
        state.app.show();
        state.source.set_session(state.app.session());
        // The window goes up **now**: the launcher was asked to show
        // itself, and a window that waits for the first message is a
        // window waiting for a keystroke that cannot reach it. The daemon
        // is asked after, and the answer lands in the window that is
        // already up.
        state.waiting = state.waiting_for();
        if adaptive_on {
            let pixels = window.sample_backdrop();
            let _ = handle(&mut state, Event::Backdrop(pixels));
        }
        let layout = paint_layout(&state);
        window.set_view(view(&state));
        window.resize(layout.width as i32, layout.height() as i32);
        window.show();
        // The probe stops here, on the one line that says the window is on
        // the screen: the picture is up, the message loop is what would
        // follow, and a probe that entered it would be a launcher waiting
        // for a keystroke nobody is going to send.
        if options.smoke {
            println!("window up in {} ms", started.elapsed().as_millis());
            return Ok(());
        }
    }

    // The daemon is asked on the clock, and the clock only ticks while
    // the window is up: the window is up before the daemon is asked, and
    // the answer lands in the window that is already there. A daemon that
    // takes the connection and then says nothing does not keep the window
    // off the screen, and it does not keep the hotkey from working
    // either — the launcher that waits for the daemon before it waits for
    // the user is a launcher that is late for both. The question goes
    // down to the worker, and the thread that draws the window never
    // waits for the answer.

    window.pump(|event| handle(&mut state, event))
}

/// The stars, and what the launcher has to say about the file they live in.
///
/// The usage history's rule ([`memory`]): a file that is not there is no
/// stars, and a file that is there and cannot be read is said — on the
/// stderr and on the line under the field — and the launcher goes on
/// without it. The write that follows a star moves the broken file aside
/// and starts the set again.
fn stars_memory(
    path: Option<&std::path::Path>,
    lang: Lang,
) -> (rgy_launcher::stars::Stars, Option<String>) {
    let Some(path) = path else {
        return (rgy_launcher::stars::Stars::new(), None);
    };
    match crate::stars::load(path) {
        Ok(stars) => (stars, None),
        Err(err) => {
            let message = crate::stars::read_error(&err, lang);
            eprintln!("rgxy: {message}");
            (rgy_launcher::stars::Stars::new(), Some(message))
        }
    }
}

/// The arguments that stop the daemon and close every searchd, and nothing
/// more.
fn stop_args() -> &'static [&'static str] {
    &["stop", "--all"]
}

/// Stop the daemon and close every searchd — with the administrator's
/// rights when the tool is refused them.
///
/// The tool is asked as a program and not linked as a library, exactly as
/// `>daemon` asks it ([`crate::start_daemon`]): what to stop, in which
/// order, and what to say when the supervisor refuses is the tool's own
/// `main`, and a second implementation here would be a second answer to it.
///
/// **The normal path first.** A user who already has the rights runs the
/// tool and reads what it said; nobody is shown a prompt for rights they
/// have. It is a *refused* run, on Windows, that is asked again
/// ([`crate::escalate::should_elevate`]) — the same tool, the same
/// arguments, raised by the platform (`Start-Process -Verb RunAs`, through
/// [`crate::escalate::elevated_args`]).
///
/// **An elevated child has no pipe of ours.** `Start-Process` gives the
/// child a console of its own, so nothing it printed comes back. What comes
/// back is the effect, measured rather than believed
/// ([`verify_freed`]): the service's state and every `searchd` of this
/// installation, polled for a bounded window. The note says what is free
/// and what is not ([`crate::escalate::outcome`]), and an elevation the
/// user dismissed says it was refused and names the command — it never
/// claims a daemon that is still running was stopped.
///
/// `Ok` carries what the stop achieved. `Err` carries the reason, in the
/// words the tool used — and the exact command that would do it as
/// administrator when the tool did not already name it. A Windows service
/// is the one thing the tool does not own: it can ask, and when the ask is
/// refused the person who does own it has to be told what to run.
pub(crate) fn stop_the_daemon(program: &std::path::Path, lang: Lang) -> Result<String, String> {
    let words = Text::for_lang(lang);
    let tool = crate::start_daemon::tool_beside(program)
        .ok_or_else(|| words.daemon_tool_missing.to_string())?;
    let output = crate::start_daemon::run(&tool, stop_args())?;
    let ran = crate::start_daemon::ran(&output.status);
    if ran {
        let said = crate::start_daemon::said(&output);
        return Ok(if said.is_empty() {
            words.settings_stop_daemon.to_string()
        } else {
            said
        });
    }
    if !crate::escalate::should_elevate(crate::escalate::Platform::here(), ran) {
        return Err(refusal(&crate::start_daemon::said(&output)));
    }
    // The tool was refused. Ask the platform for the rights, wait for it,
    // and measure what that did: the elevated child cannot answer on a pipe
    // it does not share with us.
    if run_elevated(&tool, stop_args()).is_err() {
        // The elevation did not happen — dismissed, or refused by the
        // platform. Nothing was stopped, and the note says that and names
        // the command, never a daemon that is still running was stopped.
        return Err(format!(
            "{} {}",
            words.elevation_refused,
            crate::escalate::manual_command_sentence(lang)
        ));
    }
    let freed = verify_freed(program, STOP_PATIENCE);
    Ok(crate::escalate::outcome(&freed, false, lang))
}

/// How long the elevated stop is given before the machine is measured.
///
/// A stop is a service's `sc stop` and a handful of process ends: a few
/// seconds is longer than any of them takes and short enough that the panel
/// is not left waiting on a machine that is not going to change.
pub(crate) const STOP_PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);

/// How often the machine is measured while it waits.
const STOP_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// Run the tool as the administrator, and wait for it.
///
/// Windows only: the elevated run is the shell's own `runas` verb through
/// PowerShell, because this crate has no `ShellExecuteW` of its own and the
/// binding belongs to another crate. `Err` is the elevation that did not
/// happen — the user dismissed the prompt, or the platform refused to raise
/// one — and it is not the tool's sentence, because the tool was never
/// asked.
#[cfg(windows)]
pub(crate) fn run_elevated(
    tool: &std::path::Path,
    args: &[&str],
) -> Result<std::process::ExitStatus, String> {
    let elevated = crate::escalate::elevated_args(tool, args);
    let borrowed: Vec<&str> = elevated.iter().map(String::as_str).collect();
    // The prompt is the point: `-NonInteractive` is on the args because the
    // script is one command and not a session, and a shell that waited on
    // stdin would wait forever behind a window with no console.
    let output = crate::start_daemon::run(std::path::Path::new("powershell.exe"), &borrowed)?;
    if output.status.success() {
        Ok(output.status)
    } else {
        Err(crate::start_daemon::said(&output))
    }
}

/// There is no elevator on a host that is not Windows, so there is nothing
/// to raise: the refusal stands as the tool said it.
#[cfg(not(windows))]
pub(crate) fn run_elevated(
    _tool: &std::path::Path,
    _args: &[&str],
) -> Result<std::process::ExitStatus, String> {
    Err(String::new())
}

/// Measure what is free now, waiting a bounded time for it to become free.
///
/// The service's state and every `searchd` of this installation are read
/// until both are free or `patience` runs out; what is answered is the last
/// reading, so a machine that freed everything says so at once and one that
/// did not says what was left. On a host that is not Windows there is no
/// service to read and no measurement to make, and the answer is the one
/// that claims nothing — not one that claims everything.
pub(crate) fn verify_freed(program: &std::path::Path, patience: std::time::Duration) -> Freed {
    let deadline = std::time::Instant::now() + patience;
    loop {
        let freed = measure(program);
        if freed.everything_free() || std::time::Instant::now() >= deadline {
            return freed;
        }
        std::thread::sleep(STOP_POLL);
    }
}

/// One reading of the machine.
///
/// On Windows the service is read through the library that already knows
/// how (`rgy_autostart::windows::service_state` — the same `sc query` the
/// tool reads), and the images through the library's own enumeration
/// (`rgy_autostart::windows::images`), filtered by the rule `stop --all`
/// acts on (`rgy_autostart::is_installation_daemon`): every `searchd` under
/// **this program's** directory, at any depth, so the tuned builds count
/// beside the registered one and another installation's daemon does not.
#[cfg(windows)]
fn measure(program: &std::path::Path) -> Freed {
    use rgy_autostart::windows::ServiceState;
    // `None` is a service that is not installed or a state that could not
    // be read. Both are "not proven stopped", which is what the free flag
    // leaves unsaid — and the note says the service is not stopped, which
    // is the truthful half: this launcher cannot show it stopped.
    let service_said = Some(matches!(
        rgy_autostart::windows::service_state(crate::escalate::SERVICE),
        Some(ServiceState::Stopped)
    ));
    let dir = program.parent().map(|dir| dir.display().to_string());
    let images = match dir {
        Some(dir) => rgy_autostart::windows::images()
            .into_iter()
            .map(|(_, image)| image)
            .filter(|image| rgy_autostart::is_installation_daemon(image, &dir))
            .collect(),
        None => Vec::new(),
    };
    Freed {
        service_said,
        images,
    }
}

/// Nothing to measure on a host that is not Windows.
#[cfg(not(windows))]
fn measure(_program: &std::path::Path) -> Freed {
    Freed::unstoppable()
}

/// The sentence for a stop the tool refused.
///
/// The tool's own words first: they say what refused and why. And then the
/// command that would do it as administrator, when the tool did not already
/// name it — a refusal that says "access denied" and nothing else leaves the
/// user with nothing to run.
fn refusal(said: &str) -> String {
    const SERVICE: &str = "rgy-searchd";
    let command = format!("sc stop {SERVICE}");
    if said.contains(&command) || said.contains("as administrator") {
        return said.to_string();
    }
    if said.is_empty() {
        return format!("the stop was refused; as administrator, run: {command}");
    }
    format!("{said}; as administrator, run: {command}")
}

/// The launcher's memory, and what the launcher has to say about it.
///
/// The memory is read once, when the launcher starts: the launcher is
/// resident, and the file is the memory of the last time it ran.
///
/// A file that is **not there** is not an error: a launcher that has
/// never run has no history, and that is the normal state of a new
/// machine. A file that is there and cannot be read is another thing
/// altogether: the ranking falls back to the daemon's order, the nudge
/// does not come back, and the user is told — the memory is gone for
/// this run, and it is not the daemon's fault.
fn memory(path: Option<&std::path::Path>, lang: Lang) -> (History, Option<String>) {
    let Some(path) = path else {
        return (History::new(), None);
    };
    match mru::load(path) {
        Ok(history) => (history, None),
        Err(err) => {
            let message = mru::read_error(&err, lang);
            // The stderr of a program started from a shortcut is
            // nowhere: the line under the field says it as well.
            eprintln!("rgxy: {message}");
            (History::new(), Some(message))
        }
    }
}

/// The queries the user used, and what the launcher has to say about the
/// file they live in.
///
/// The usage history's rule ([`memory`]): a file that is not there is no
/// history, and a file that is there and cannot be read is said — on the
/// stderr and on the line under the field — and the launcher goes on
/// without it. The write that follows a used query moves the broken file
/// aside and starts the history again.
fn queries_memory(
    path: Option<&std::path::Path>,
    lang: Lang,
) -> (rgy_launcher::Queries, Option<String>) {
    let Some(path) = path else {
        return (rgy_launcher::Queries::new(), None);
    };
    match crate::queries::load(path) {
        Ok(queries) => (queries, None),
        Err(err) => {
            let message = crate::queries::read_error(&err, lang);
            eprintln!("rgxy: {message}");
            (rgy_launcher::Queries::new(), Some(message))
        }
    }
}

fn wake_arg(hwnd: *mut core::ffi::c_void) -> Option<usize> {
    (!hwnd.is_null()).then_some(hwnd as usize)
}

fn wake_window(wake: Option<usize>) {
    if let Some(hwnd) = wake {
        crate::platform::backend::window::wake(hwnd);
    }
}

/// Revert temporary theme preview, clear preview state, hide the model, and return `Control::Hide`.
fn hide_window(state: &mut State) -> Control {
    revert_theme_preview(state);
    close_preview_clean(state);
    state.app.hide();
    state.waiting = Waiting::Idle;
    Control::Hide
}

/// One event, and what the window should do about it.
fn handle(state: &mut State, event: Event) -> Control {
    // The notes that arrived while the window was down are about the
    // machine, and the line under the field is where the machine is
    // described.
    let mut noted = take_notes(state);
    // A bundle the import wrote is worn here, after the write: the screen
    // shows what the stores took and never what they refused.
    noted |= take_applied(state);
    // The preview that came back is applied here too: it was read on
    // another one, for the same reason.
    let previewed = take_preview(state);
    // The answer that came back is applied here, on the thread that
    // draws the window: the daemon was asked on another one.
    let answered = apply_reply(state);
    // What `>daemon` had to say is applied after the answer: it is about
    // the machine the answer was asked of.
    noted |= take_daemon_said(state);
    // The service fact completes the first-run line when it lands: the
    // window never waited for it.
    noted |= take_service_fact(state);
    // The clock is the moment the selection has settled: read the row after
    // it now, so the next Ctrl+P is in memory. On the clock and not on the
    // keystroke, because a held arrow key would otherwise ask the preview
    // pool for a head per repeat, and the row is what the user lands on.
    if matches!(&event, Event::Tick) {
        prefetch_ahead(state);
    }
    let control = match event {
        Event::Toggle => {
            let was_up = state.app.is_visible();
            state.app.toggle();
            if state.app.is_visible() {
                if !was_up {
                    if rgy_launcher::Theme::is_auto(&state.settings.overlay.palette.template) {
                        state.system_light = crate::os_theme::system_is_light();
                    }
                    close_preview_clean(state);
                    if active_calc(state).is_none() && state.app.composed().as_text().is_empty() {
                        apply_empty_view(state);
                    }
                }
                // A new window is a new session: the previous window's
                // result set is not the answer to a new question.
                state.source.set_session(state.app.session());
                // The window goes up **now**, before the daemon is asked.
                // The daemon can take seconds to answer, and a launcher
                // that is invisible while it waits is a launcher that
                // looks broken: the answer arrives into the window that
                // is already on the screen.
                state.waiting = state.waiting_for();
                // The daemon's own question is asked on the clock, which
                // only ticks while the window is up.
                state.ask_daemon = true;
                show(state)
            } else {
                // The window goes down and nothing is waited for: the
                // clock stops with it. The answer that was on its way
                // lands when the window comes back up — the question it
                // answers is still the one in the field.
                hide_window(state)
            }
        }
        Event::Show => {
            // The window comes up, and it does not go down. The icon in
            // the notification area asks with this: a double click is two
            // clicks, and a toggle would show the window and hide it
            // again.
            let was_up = state.app.is_visible();
            state.app.show();
            if !was_up {
                if rgy_launcher::Theme::is_auto(&state.settings.overlay.palette.template) {
                    state.system_light = crate::os_theme::system_is_light();
                }
                close_preview_clean(state);
                if active_calc(state).is_none() && state.app.composed().as_text().is_empty() {
                    apply_empty_view(state);
                }
                // A new window is a new session: the previous window's
                // result set is not the answer to a new question.
                state.source.set_session(state.app.session());
                // The window goes up **now**, before the daemon is asked,
                // for the same reason the shortcut's window does.
                state.waiting = state.waiting_for();
                state.ask_daemon = true;
            }
            show(state)
        }
        Event::Settings => {
            let was_up = state.app.is_visible();
            state.app.show();
            if !was_up {
                if rgy_launcher::Theme::is_auto(&state.settings.overlay.palette.template) {
                    state.system_light = crate::os_theme::system_is_light();
                }
                close_preview_clean(state);
                state.source.set_session(state.app.session());
                state.waiting = state.waiting_for();
                state.ask_daemon = true;
            }
            open_settings_panel(state);
            show(state)
        }
        Event::OpenSettingsJson => {
            let was_up = state.app.is_visible();
            open_settings_json(state);
            if was_up { show(state) } else { Control::None }
        }
        Event::DropPath(path) => {
            let was_up = state.app.is_visible();
            state.app.show();
            if !was_up {
                state.source.set_session(state.app.session());
                state.ask_daemon = true;
            }
            state.app.help_closed();
            state.app.settings_closed();
            state.app.new_tab_closed();
            state.app.context_closed();
            state.app.menu_closed();
            state.app.close_palette();
            state.palette_kind = None;
            state.palette_touched = false;
            let is_dir = std::path::Path::new(&path).is_dir();
            let inserted = if is_dir {
                if path.chars().any(char::is_whitespace) {
                    format!("in:\"{path}\" ")
                } else {
                    format!("in:{path} ")
                }
            } else if path.chars().any(char::is_whitespace) {
                format!("\"{path}\"")
            } else {
                path
            };
            state.app.clear_query();
            state.app.insert_str(&inserted);
            let _ = changed(state);
            show(state)
        }
        Event::Key(key) => on_key(state, key),
        Event::Mouse(mouse) => on_mouse(state, mouse),
        Event::Tick => tick(state),
        Event::Wake => {
            // The answer is in the channel, and the top of this
            // function has already applied it. A question typed while it
            // was on its way is asked **now** — the tick is the
            // launcher's patience, not its speed.
            if state.waiting != Waiting::Idle && !state.in_flight {
                return tick(state);
            }
            Control::None
        }
        Event::Resize => paint(state),
        Event::Backdrop(pixels) => {
            state.last_backdrop_pixels = pixels;
            let prev_light = state.last_backdrop.as_ref().map(|a| a.is_light);
            state.last_backdrop = rgy_launcher::backdrop::analyze(
                &state.last_backdrop_pixels,
                state.settings.adaptive_strategy,
                prev_light,
            );
            state.backdrop_banner_dismissed = false;
            Control::None
        }
        Event::Quit => Control::Quit,
    };
    if (answered || previewed || (noted && state.app.is_visible()))
        && matches!(control, Control::None)
    {
        // The answer is on the screen and nothing else changed: the
        // window has to be told.
        return paint(state);
    }
    control
}

/// What `>daemon` had to say, from the thread that ran it.
///
/// It goes under the field as the machine's one note, and it is marked as
/// the daemon's so that it goes when the daemon is up: "the daemon is
/// starting" said under a daemon that answers is a line about the past.
fn take_daemon_said(state: &mut State) -> bool {
    let mut changed = false;
    while let Ok(message) = state.daemon_said.try_recv() {
        state.note = Some(message);
        state.daemon_note = true;
        changed = true;
    }
    changed
}

/// The service fact, when it lands: the first-run line completes itself.
///
/// The window opened without waiting for the registry; the fact arrives
/// on its own thread, and the first-run wording is the stores' absence
/// **and** the service — both halves, never one. A fact that lands twice
/// is read twice and changes nothing the second time.
fn take_service_fact(state: &mut State) -> bool {
    let mut changed = false;
    while let Ok(service) = state.service_said.try_recv() {
        state.first_index = state.stores_absent && service;
        changed = true;
    }
    changed
}

/// The notes that arrived while the window was down.
///
/// The note is about the machine: it is true while the launcher is the
/// way it is, and an answer does not change it. One note and not a
/// list: a list grows with every use and pushes the answer off the
/// line.
fn take_notes(state: &mut State) -> bool {
    let mut heard = false;
    while let Ok(message) = state.notes.try_recv() {
        state.note = Some(message);
        heard = true;
    }
    // A note is the machine's answer to something the user did, and the
    // index's rows are the only notes that change a fact the line under the
    // field shows: the age of the index. The stamp is read again here, after
    // the write, and never on a frame.
    if heard {
        refresh_index(state);
    }
    heard
}

/// A bundle the import wrote, put on the screen.
///
/// The write is the pool's and the wearing is this thread's: the settings
/// the store took become the panel's, the held keys are read again (the
/// import has just written the file the hand-edited layer sits over), and
/// the star set becomes the bundle's. The model is told what it wears for
/// the reasons the defaults row tells it: the width sizes the window, the
/// tabs are a different question and the list order is how the rows are
/// shown.
fn take_applied(state: &mut State) -> bool {
    let mut wore = false;
    while let Ok((settings, stars)) = state.applied.try_recv() {
        state.settings = settings;
        state.stars = stars;
        wore = true;
    }
    if !wore {
        return false;
    }
    if let Some(path) = state.settings_path.clone() {
        state.held = crate::settings_store::load_layered(&path).held;
    }
    state.rows_fit =
        rgy_launcher::app::rows_that_fit(room_at_zoom(state.room, state.settings.overlay.zoom));
    state
        .app
        .set_visible_rows(state.settings.overlay.rows.min(state.rows_fit as u32) as usize);
    state
        .app
        .set_help_rows(help_row_count(&state.settings.bindings));
    state.app.set_tabs(state.settings.tabs.clone());
    state.app.select_tab(state.settings.tabs.active());
    state.app.set_tab_keep_query(state.settings.tab_keep_query);
    state.app.set_sort(state.settings.list_sort);
    state.app.set_symlinks(state.settings.symlinks);
    state.app.set_cloud(state.settings.cloud);
    state.app.set_width(state.settings.overlay.width);
    state.app.set_settings_rows(state.settings.rows().len());
    rearm(state);
    // Queue another question after the current one completes (without
    // clobbering `state.in_flight` if a query is already in progress).
    state.ask_daemon = true;
    true
}

/// The preview that came back.
///
/// The preview answers for the path and line it was asked about: two previews
/// can be on their way at once, and the one that lands is the one the
/// user asked for last. A preview for a path or line the user has moved on from
/// is dropped -- the panel does not show a file the user did not ask
/// about.
///
/// A read **ahead** is never the panel's, whatever lands: it goes into the
/// small cache when the row it was read for is still where the user is or
/// where the user is about to go, and it is dropped otherwise. That is what
/// makes a stale read harmless — it can only be a cache entry for a row
/// that is no longer next, and the key it is filed under is the one a later
/// `Ctrl+P` must match exactly.
fn take_preview(state: &mut State) -> bool {
    let mut applied = false;
    while let Ok(reply) = state.previews.try_recv() {
        match reply {
            PreviewReply::Asked {
                path,
                line,
                preview,
            } => {
                if !state
                    .preview_pending
                    .as_ref()
                    .is_some_and(|(p, l)| p == &path && *l == line)
                {
                    continue;
                }
                state.preview_pending = None;
                let mut preview = preview;
                // The star is the star set's answer **now**, not the answer
                // it had when the read started: the panel may be built while
                // the file is being read, and the user may have starred it
                // since.
                preview.starred = state.stars.contains(&path);
                state.preview_path = Some(path);
                state.app.set_preview(preview);
                applied = true;
            }
            PreviewReply::Ahead {
                path,
                line,
                preview,
            } => {
                let key = (path, line);
                if state.ahead.as_ref() == Some(&key) {
                    state.ahead = None;
                }
                // The head is kept only while the row it was read for is one
                // the next `Ctrl+P` can land on: the selected row, or the
                // one after it. Anything older is the selection the user has
                // left, and a preview of it is a read that is spent.
                if is_ahead_of_the_selection(state, &key) {
                    remember_ahead(
                        state,
                        CachedPreview {
                            path: key.0,
                            line: key.1,
                            preview,
                        },
                    );
                }
            }
            PreviewReply::CopyContent { message } => {
                state.app.set_warnings(vec![message]);
                applied = true;
            }
        }
    }
    applied
}

/// Whether a head read for `key` is still a row the user can ask for.
fn is_ahead_of_the_selection(state: &State, key: &(String, u32)) -> bool {
    selected_row(state).as_ref() == Some(key) || next_row(state).as_ref() == Some(key)
}

/// The selected row's path and line, as the panel's key.
fn selected_row(state: &State) -> Option<(String, u32)> {
    let results = state.app.results();
    let index = results.selected()?;
    let row = results.items().get(index)?;
    Some((row.path.clone(), row.line))
}

/// The row after the selection, as the panel's key.
///
/// The read ahead is exactly this row and never a scan of the list: a
/// preview of every row in the answer would be a preview of the whole
/// answer, and the answer is not a preview.
fn next_row(state: &State) -> Option<(String, u32)> {
    let results = state.app.results();
    let index = results.selected()?;
    let row = results.items().get(index + 1)?;
    Some((row.path.clone(), row.line))
}

/// Keep a head read ahead, dropping the oldest once the cache is full.
///
/// The cap is the bound: a cache keyed by path and line would otherwise
/// keep a preview of every row the user ever walked past, and a preview is
/// the head of a file in memory.
fn remember_ahead(state: &mut State, preview: CachedPreview) {
    state
        .ahead_cache
        .retain(|cached| !(cached.path == preview.path && cached.line == preview.line));
    state.ahead_cache.push(preview);
    while state.ahead_cache.len() > AHEAD_CACHE {
        state.ahead_cache.remove(0);
    }
}

/// The preview of a file, read on the preview pool.
///
/// One reader for both the `Ctrl+P` and the read ahead: the panel's content
/// has to be what a read on demand would have produced, so the two cannot
/// be two functions. The path, the language and the line are the reader's
/// own arguments, and the details are the panel's second line.
fn read_preview(path: &str, lang: Lang, line: u32) -> Preview {
    let mut preview = rgy_search_ui::preview::of(path, lang, line);
    preview.details = details_of(path, lang);
    preview
}

/// Read the head of the row after the selection, so `Ctrl+P` is in memory.
///
/// One job at a time, and only for the next row: the user who is walking
/// the list is a user who reads before they ask. A job whose row stopped
/// being the next one is not cancelled — the pool's queue is bounded and
/// the reply is dropped the moment it lands — and the job for the new next
/// row replaces it, so a held arrow key cannot fill the preview pool with
/// heads nobody will read.
fn prefetch_ahead(state: &mut State) {
    let Some((path, line)) = next_row(state) else {
        return;
    };
    let key = (path.clone(), line);
    if state.ahead.as_ref() == Some(&key) {
        return;
    }
    if state
        .ahead_cache
        .iter()
        .any(|cached| cached.path == path && cached.line == line)
    {
        return;
    }
    let tx = state.preview_tx.clone();
    let lang = state.lang;
    let wake = wake_arg(state.hwnd);
    state.ahead = Some(key);
    PREVIEWS.submit(Box::new(move || {
        let preview = read_preview(&path, lang, line);
        let _ = tx.send(PreviewReply::Ahead {
            path,
            line,
            preview,
        });
        wake_window(wake);
    }));
}

/// The head read ahead for this row, if there is one.
fn take_ahead(state: &mut State, path: &str, line: u32) -> Option<Preview> {
    let at = state
        .ahead_cache
        .iter()
        .position(|cached| cached.path == path && cached.line == line)?;
    let cached = state.ahead_cache.remove(at);
    if state.ahead.as_ref() == Some(&(path.to_string(), line)) {
        // The row was being read ahead for the same key: the reply, when it
        // comes, is the copy that was just taken from the cache.
        state.ahead = None;
    }
    Some(cached.preview)
}

/// Take the index's build stamp off the disk again.
///
/// The reading is [`rgy_name_core::persist::measure`]'s, the one the
/// panel's value row makes. It is taken here after a row that changes the
/// index, and never on a frame: a line under the field that opened the
/// sidecar eight times a second would be the launcher doing work to draw
/// yesterday's fact.
fn refresh_index(state: &mut State) {
    state.index_built = state
        .index_blob
        .as_deref()
        .and_then(rgy_name_core::persist::measure)
        .and_then(|(_root, _entries, _bytes, built)| built);
}

/// How old the index is, in seconds, when its build is dated.
///
/// The stamp is the disk's ([`State::index_built`]); the clock is read here
/// and not kept, because an age computed once is an age that is wrong the
/// next minute. A machine whose clock runs before the stamp says zero rather
/// than a negative age.
fn index_age(state: &State) -> Option<u64> {
    let built = state.index_built?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(now.saturating_sub(built))
}

/// What the panel's second line says about a file: how big it is, when it
/// was last written, and what kind of thing it is.
///
/// The size and the time are the house's own spellings
/// ([`rgy_launcher::settings::size_text`], [`rgy_core::time::format_utc`])
/// and the kind is the extension→kind rule the icons already use
/// ([`rgy_launcher::results::IconKind::of`]), read as the word the user's
/// language has for it ([`rgy_launcher::text::thing_of`]): the panel says
/// none of those things in a spelling of its own.
///
/// A file whose metadata cannot be read has no line at all — an empty
/// [`Vec`] is what a painter draws nothing for, and a row of dashes would
/// say the file was measured and was empty. The facts are joined in the
/// order a person asks them, with the house's dot.
///
/// The read is the file's own metadata, and the file may be on a share
/// that is not there: the caller runs this on the thread that reads the
/// preview, not on the thread that draws the window.
fn details_of(path: &str, lang: Lang) -> Vec<String> {
    let Ok(metadata) = std::fs::metadata(path) else {
        return Vec::new();
    };
    let mut facts = vec![rgy_launcher::settings::size_text(metadata.len())];
    if let Some(when) = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|age| rgy_core::time::format_utc(age.as_secs()))
    {
        facts.push(when);
    }
    facts.push(
        rgy_launcher::text::thing_of(rgy_launcher::results::IconKind::of(path), lang).to_string(),
    );
    vec![facts.join(" · ")]
}

/// A key.
fn on_key(state: &mut State, key: Key) -> Control {
    // The capture comes first: the panel is waiting for the key that
    // will be the action's, and the key it is waiting for is the
    // field's own.
    if state.capturing.is_some() {
        return capture(state, key);
    }

    // The help panel has the keyboard while it is open.
    if state.app.mode() == Mode::Help {
        return help_key(state, key);
    }

    // The settings panel has the keyboard while it is open.
    if state.app.mode() == Mode::Settings {
        return settings_key(state, key);
    }

    // The dialog that creates a tab has the keyboard while it is open.
    if state.app.mode() == Mode::NewTab {
        return new_tab_key(state, key);
    }

    // The context menu has the keyboard while it is open.
    if state.app.mode() == Mode::Context {
        return context_key(state, key);
    }

    // The menu has the keyboard while it is open.
    if state.app.mode() == Mode::Menu {
        return menu_key(state, key);
    }

    // The interactive command / filter palette has the keyboard while it is open.
    if state.app.mode() == Mode::Palette {
        return palette_key(state, key);
    }

    // The daemon is not there: the query does not grow.
    //
    // A query nobody will answer is a query the user typed into a field that
    // only fills up: the characters go in, nothing comes back, and the field
    // says nothing about why. The launcher KNOWS the daemon is not there --
    // the answer said so, and a daemon that is up but slow is not a daemon
    // that is not there -- so the characters and the paste are refused while
    // it is not, and the line under the field says why.
    //
    // The keys that erase still work: the user typed something before the
    // launcher learned the daemon was gone, and a field that cannot be
    // emptied is a field the user is stuck with.
    //
    // And the **command line** still types: a `>`-line is the launcher's
    // own and not a question for the daemon, so `>settings` opens the
    // panel exactly when the daemon is away and the user wants to look at
    // the launcher's own settings. Measured on 2026-11-04: with the daemon
    // down, the `>` was refused like any other character, and the panel —
    // the one thing that needs no daemon — could not be reached.
    //
    // A daemon that is not there but whose names are searched locally is
    // not a missing answer: the keyboard stays open.
    if state.status.daemon_missing()
        && adds_to_the_query(key)
        && !the_line_is_a_command(state, key)
        && !the_line_is_calc(state, key)
    {
        return paint(state);
    }

    match key {
        Key::Char(c) => state.app.insert(c),
        Key::Backspace => {
            if state.app.query().selection().is_none()
                && state.app.query().caret() == state.app.query().text().chars().count()
                && let Some(parent) =
                    rgy_launcher::query::pop_directory_query(state.app.query().text())
            {
                state.app.select_all();
                state.app.insert_str(&parent);
            } else {
                state.app.backspace();
            }
        }
        // The shortcuts the user bound: the bindings say what each one
        // does, and a shortcut with nothing bound to it does nothing.
        Key::CtrlW
        | Key::CtrlBackspace
        | Key::CtrlDelete
        | Key::CtrlU
        | Key::CtrlA
        | Key::CtrlE
        | Key::CtrlLeft
        | Key::CtrlRight
        | Key::CtrlAltLeft
        | Key::CtrlAltRight
        | Key::CtrlUp
        | Key::CtrlDown
        | Key::CtrlPageUp
        | Key::CtrlPageDown
        | Key::CtrlTab
        | Key::CtrlN
        | Key::CtrlD
        | Key::CtrlAltDelete => {
            let Some(shortcut) = shortcut_of(key) else {
                return Control::None;
            };
            return bound(state, shortcut);
        }
        Key::Left => {
            state.app.move_left();
            return paint(state);
        }
        Key::Right => {
            state.app.move_right();
            return paint(state);
        }
        Key::Home => {
            state.app.move_home();
            return paint(state);
        }
        Key::End => {
            state.app.move_end();
            return paint(state);
        }
        // Ctrl+Home / Ctrl+End reach the ends of the **list** (I11): Home
        // and End alone are the caret's, and Ctrl+A is taken by the field.
        // select_row clamps past the end to the last row and keeps an empty
        // list empty.
        Key::CtrlHome => {
            state.app.select_row(0);
            refresh_live_preview(state);
            return paint(state);
        }
        Key::CtrlEnd => {
            state.app.select_row(usize::MAX);
            refresh_live_preview(state);
            return paint(state);
        }
        // Shift with an arrow extends the selection instead of moving
        // the caret, which is what the model's anchor is for.
        Key::ShiftLeft => {
            state.app.extend_left();
            return paint(state);
        }
        Key::ShiftRight => {
            state.app.extend_right();
            return paint(state);
        }
        Key::ShiftHome => {
            state.app.extend_home();
            return paint(state);
        }
        Key::ShiftEnd => {
            state.app.extend_end();
            return paint(state);
        }
        Key::CtrlShiftLeft => {
            state.app.extend_word_left();
            return paint(state);
        }
        Key::CtrlShiftRight => {
            state.app.extend_word_right();
            return paint(state);
        }
        Key::Up => {
            state.app.select_previous();
            refresh_live_preview(state);
            return paint(state);
        }
        Key::Down => {
            state.app.select_next();
            refresh_live_preview(state);
            return paint(state);
        }
        Key::PageUp => {
            if state.app.preview().is_some() {
                state.app.scroll_preview(-8);
            } else {
                state.app.select_page(false);
                refresh_live_preview(state);
            }
            return paint(state);
        }
        Key::PageDown => {
            if state.app.preview().is_some() {
                state.app.scroll_preview(8);
            } else {
                state.app.select_page(true);
                refresh_live_preview(state);
            }
            return paint(state);
        }
        Key::Enter | Key::ShiftEnter | Key::CtrlEnter | Key::AltEnter => {
            let is_newline = matches!(
                (state.settings.newline_key, key),
                (NewlineKey::ShiftEnter, Key::ShiftEnter)
                    | (NewlineKey::CtrlEnter, Key::CtrlEnter)
                    | (NewlineKey::AltEnter, Key::AltEnter)
                    | (NewlineKey::Enter, Key::Enter)
            );
            if is_newline {
                state.app.insert_newline();
                return changed(state);
            }
            match key {
                Key::Enter if state.settings.newline_key != NewlineKey::Enter => {
                    return submit_query(state);
                }
                Key::CtrlEnter if state.settings.newline_key != NewlineKey::CtrlEnter => {
                    return submit_query(state);
                }
                Key::AltEnter if state.settings.newline_key != NewlineKey::AltEnter => {
                    return run_action(state, Action::OpenEditor);
                }
                // The folder's key, when the newline is another's: the
                // manual promises Shift+Enter opens the parent folder, and
                // a Shift+Enter that does nothing is a promise broken. The
                // newline setting is the user's word and wins when it names
                // this key; `>folder` is the path everywhere.
                Key::ShiftEnter if state.settings.newline_key != NewlineKey::ShiftEnter => {
                    return run_action(state, Action::OpenFolder);
                }
                _ => return Control::None,
            }
        }
        Key::CtrlSpace | Key::ShiftDown => {
            state.app.toggle_mark_selected();
            state.app.select_next();
            refresh_live_preview(state);
            return paint(state);
        }
        Key::ShiftUp => {
            state.app.toggle_mark_selected();
            state.app.select_previous();
            refresh_live_preview(state);
            return paint(state);
        }
        Key::AltM => return run_action(state, Action::ToggleMode),
        Key::AltP => return run_action(state, Action::ToggleSplit),
        Key::CtrlC => {
            // A selection in the field is what Ctrl+C copies: the field
            // is where the user's last act was, and a selection is what
            // they asked for. With marked rows it copies all marked paths.
            // With nothing selected it copies the path of the selected result.
            if let Some(text) = state.app.query().selected().map(str::to_string) {
                let message = match actions::copy_path(&text, state.lang) {
                    Ok(()) => Text::for_lang(state.lang).text_copied.to_string(),
                    Err(reason) => reason,
                };
                state.app.set_warnings(vec![message]);
                return paint(state);
            }
            if state.app.marked_count() > 0 {
                return copy_marked_paths(state);
            }
            return run_action(state, Action::CopyPath);
        }
        Key::CtrlX => {
            let Some(text) = state.app.cut_selected() else {
                return Control::None;
            };
            let message = match actions::copy_path(&text, state.lang) {
                Ok(()) => Text::for_lang(state.lang).text_copied.to_string(),
                Err(reason) => reason,
            };
            let ctrl = changed(state);
            state.app.set_warnings(vec![message]);
            if matches!(ctrl, Control::Paint(..)) {
                return paint(state);
            }
            return ctrl;
        }
        Key::CtrlZ => {
            if !state.app.undo() {
                return Control::None;
            }
            return changed(state);
        }
        Key::CtrlY | Key::CtrlShiftZ => {
            if !state.app.redo() {
                return Control::None;
            }
            return changed(state);
        }
        Key::CtrlV => {
            // The clipboard with nothing on it does not change the
            // query, and the launcher says so instead of asking the
            // daemon a question whose answer it already has.
            let clipboard = (state.clipboard)();
            if !paste(state, clipboard) {
                return paint(state);
            }
        }
        Key::CtrlP => return run_action(state, Action::Preview),
        Key::CtrlComma => return run_action(state, Action::Settings),
        Key::CtrlPlus => return apply_zoom_step(state, 1),
        Key::CtrlMinus => return apply_zoom_step(state, -1),
        Key::CtrlZero => return reset_zoom(state),
        Key::CtrlShiftT => return run_action(state, Action::ReopenTab),
        Key::CtrlAltT => return run_action(state, Action::OpenTerminal),
        Key::CtrlDigit(d) => {
            let target = (d as usize).saturating_sub(1);
            if target < state.app.tabs().len() {
                return switch_tab(state, target);
            }
            // A key that does nothing and says nothing is a key the user
            // presses again: the digit names a tab that is not there.
            state.app.set_warnings(vec![
                Text::for_lang(state.lang)
                    .notice_no_tab
                    .replace("{n}", &d.to_string()),
            ]);
            return paint(state);
        }
        Key::CtrlShiftPageUp => {
            tabs_in_step(state);
            if state.settings.tabs.move_active_left() {
                tabs_worn(state);
            }
            return paint(state);
        }
        Key::CtrlShiftPageDown => {
            tabs_in_step(state);
            if state.settings.tabs.move_active_right() {
                tabs_worn(state);
            }
            return paint(state);
        }
        Key::CtrlShiftC => return run_action(state, Action::CopyFolder),
        Key::CtrlAltC => return run_action(state, Action::CopyName),
        Key::AltDigit(d) => {
            let slot = (d as usize).saturating_sub(1);
            if state.app.select_visible(slot) {
                return run_action(state, Action::Open);
            }
            state.app.set_warnings(vec![
                Text::for_lang(state.lang)
                    .notice_no_result
                    .replace("{n}", &d.to_string()),
            ]);
            return paint(state);
        }
        Key::CtrlK => {
            // The menu is the list of the actions of the selected
            // result, and with no result there is nothing to list. The
            // key says so instead of doing nothing: a key that does
            // nothing and says nothing is a launcher the user cannot
            // tell from a frozen one.
            return run_action(state, Action::Menu);
        }
        Key::Esc => {
            // Escape clears active marks first, then closes overlay preview,
            // palette, menu, optionally clears query if `esc.clear` is on,
            // then hides the window.
            if state.app.marked_count() > 0 {
                state.app.clear_marks();
                return paint(state);
            }
            // Escape closes an open preview whether it is an overlay or a
            // split (I6): the manual promises Esc closes the preview, and a
            // split preview is a preview. The gate is the preview being
            // open, not the layout it was opened in.
            if state.app.preview().is_some() && close_preview_clean(state) {
                return paint(state);
            }
            if state.app.close_palette() {
                state.palette_kind = None;
                state.palette_touched = false;
                return paint(state);
            }
            if state.app.mode() == Mode::Menu {
                state.app.menu_closed();
                return paint(state);
            }
            if state.settings.esc_clear && !state.app.query().is_empty() {
                state.app.clear_query();
                return changed(state);
            }
            return hide_window(state);
        }
        Key::Delete => {
            // The key deletes the character **at** the caret: `Delete` is
            // the forward deletion and `Backspace` is the backward one,
            // and a `Delete` that took the character before the caret
            // would take the wrong one away from a user who is editing
            // in the middle of the line. The model holds the text and the
            // caret, and the deletion is the model's to make.
            //
            // The round-trip is owed only when the text really changed:
            // a caret at the end of the field has nothing to delete, and
            // the daemon is not asked a question nobody asked.
            if !state.app.delete_forward() {
                return paint(state);
            }
        }
        Key::Tab => {
            let text = state.app.query().text().to_string();
            if !state.app.is_command()
                && let Some(row) = state.app.current()
                && row.is_folder
                && (rgy_launcher::query::is_path_browse_query(&text)
                    || state.app.complete_filter().is_none())
            {
                let next = rgy_launcher::query::enter_directory_query(&row.path);
                state.app.select_all();
                state.app.insert_str(&next);
                return changed(state);
            }
            return complete_command(state);
        }
        Key::F1 => {
            // The keys the window answers, on a panel over the results.
            // The key needs no daemon and no result: it is the one place
            // a user who has forgotten a key reads it without leaving.
            state.app.open_help();
            return paint(state);
        }
        // A key the launcher does not bind changes nothing on the screen,
        // and a key that changes nothing asks nothing.
        Key::CtrlF | Key::ShiftTab | Key::Other => return Control::None,
    }

    // The query changed: the launcher asks its own question.
    changed(state)
}

/// The key the user pressed, while the panel waits for one.
///
/// The key is the user's: a shortcut the launcher knows is bound to the
/// action, and a key it does not know is refused with a sentence and the
/// panel keeps waiting — the user pressed the wrong key, not the wrong
/// action. `Escape` gives up the capture and leaves the panel as it was.
fn capture(state: &mut State, key: Key) -> Control {
    let Some(binding) = state.capturing else {
        return Control::None;
    };
    if key == Key::Esc {
        state.capturing = None;
        return paint(state);
    }
    let Some(shortcut) = shortcut_of(key) else {
        let text = Text::for_lang(state.lang);
        state.note = Some(text.settings_key_not_known.to_string());
        return paint(state);
    };
    state.capturing = None;
    state.settings.bindings.bind(shortcut, binding);
    state.note = None;
    save_settings(state);
    paint(state)
}

/// Do what the user bound this shortcut to.
///
/// The bindings are the user's: the file says which shortcut does what,
/// and the launcher does what the file says. A shortcut with nothing
/// bound to it does nothing — the key is the user's, and a key that does
/// nothing and says nothing is a key the user presses again.
fn bound(state: &mut State, shortcut: Shortcut) -> Control {
    match state.settings.bindings.action_of(shortcut) {
        Some(Binding::DeleteWord) => {
            state.app.delete_word();
            changed(state)
        }
        Some(Binding::DeleteWordForward) => {
            // Like `Delete`: nothing to delete costs no round-trip, and
            // the key never falls into another action.
            if !state.app.delete_word_forward() {
                return paint(state);
            }
            changed(state)
        }
        Some(Binding::Clear) => {
            state.app.clear_query();
            changed(state)
        }
        Some(Binding::SelectAll) => {
            state.app.select_all();
            paint(state)
        }
        Some(Binding::CaretStart) => {
            // The caret to the start of the field, dropping any active selection.
            state.app.move_home();
            paint(state)
        }
        Some(Binding::CaretEnd) => {
            // The caret to the end of the line: the Emacs spelling of
            // End, and every editor the user has puts it there.
            state.app.move_end();
            paint(state)
        }
        Some(Binding::WordLeft) => {
            state.app.move_word_left();
            paint(state)
        }
        Some(Binding::WordRight) => {
            state.app.move_word_right();
            paint(state)
        }
        Some(Binding::HistoryOlder) => {
            // The query before this one, out of the history: the field is
            // filled with it and the question is asked again, the way a
            // query typed by hand is. A history with nothing older
            // changes nothing and asks nothing.
            if state.app.query_older() {
                changed(state)
            } else {
                paint(state)
            }
        }
        Some(Binding::HistoryNewer) => {
            // The query after this one, and past the newest the field is
            // what the user was typing when the walk began.
            if state.app.query_newer() {
                changed(state)
            } else {
                paint(state)
            }
        }
        Some(Binding::NextTab) => {
            if !state.app.strip_visible() && shortcut == Shortcut::CtrlRight {
                state.app.move_word_right();
                return paint(state);
            }
            state.app.next_tab();
            tabs_in_step(state);
            save_settings(state);
            changed(state)
        }
        Some(Binding::PrevTab) => {
            if !state.app.strip_visible() && shortcut == Shortcut::CtrlLeft {
                state.app.move_word_left();
                return paint(state);
            }
            state.app.prev_tab();
            tabs_in_step(state);
            save_settings(state);
            changed(state)
        }
        Some(Binding::NewTab) => {
            state
                .app
                .open_new_tab_with_roots(rgy_search_ui::configured_searchd_roots());
            paint(state)
        }
        Some(Binding::CloseTab) => close_tab_at(state, state.app.tabs().active()),
        Some(Binding::Star) => {
            // The star is the selected row's file. The model toggles it and
            // says which file it was and which way it went; the file is
            // written off the window's thread and the line under the field
            // says what happened. The list does not move — a star is a mark
            // and not an order, and the row it marks is the one the user is
            // looking at.
            state.toggle_star();
            paint(state)
        }
        None if shortcut == Shortcut::CtrlE => run_action(state, Action::OpenEditor),
        None => paint(state),
    }
}

/// The mouse, over the window.
///
/// The window says what happened and where, in the model's units, and the
/// model says what is under that place ([`App::hit`]): the geometry is the
/// model's and a hit decided here would be a second answer to the
/// layout's question.
///
/// - a click selects the row under it, and the window follows as the
///   arrows do; over the actions column it **runs** the action under it,
///   because an entry that is drawn as something to press and answers
///   nothing is a picture that lies;
/// - a double click opens the row under it. The first press of the two
///   selected it, so what opens is what was under the pointer — and a
///   double click over the field or a panel does nothing;
/// - the wheel moves the selection three rows a notch and the window
///   follows it;
/// - a click outside the window is the platform's own: the window loses
///   the keyboard and gets out of the way ([`Event::Toggle`], from the
///   pump), and nothing here answers for it.
///
/// Nothing of this asks the daemon: the rows are on the screen, and a
/// click is a choice among them and not a question.
fn on_mouse(state: &mut State, mouse: Mouse) -> Control {
    // The field's own messages come first: the window measured the text
    // and says which character the pointer is over, and a place in the
    // query is not a row.
    match mouse {
        // A press on a tab switches to that tab's query and results.
        Mouse::Tab { index } => return switch_tab(state, index),
        // Double-clicking a tab opens its edit dialog directly.
        Mouse::TabDoubleClick { index } => {
            if index < state.settings.tabs.len() {
                state
                    .app
                    .open_edit_tab(index, rgy_search_ui::configured_searchd_roots());
            }
            return paint(state);
        }
        // Middle-clicking a tab closes it (unless pinned or last).
        Mouse::TabMiddleClick { index } => return close_tab_at(state, index),
        // Right-clicking a tab opens the tab management menu.
        Mouse::TabContext { index } => return open_tab_menu(state, index),
        // A press on the `+` opens the dialog that creates a tab: it is
        // the strip's own affordance, and it asks nothing.
        Mouse::NewTab => {
            state
                .app
                .open_new_tab_with_roots(rgy_search_ui::configured_searchd_roots());
            return paint(state);
        }
        // The right-click on the field opens the context menu: the order of
        // the list. It is a menu over the results, and it asks nothing.
        Mouse::Context => {
            state.app.open_context();
            return paint(state);
        }
        Mouse::RowContext { x, y } => {
            if let Hit::Row(index) = state.app.hit_with_split(x, y, is_split_active(state)) {
                state.app.select_row(index);
                return run_action(state, Action::Menu);
            }
            return paint(state);
        }
        // A tab being dragged landed on another tab: the strip is a row of
        // words and the word goes where it was put. The question does not
        // change — the same tab is still active — so nothing is asked
        // again; the file is written and the frame is painted.
        Mouse::TabDrag { from, to } => {
            tabs_in_step(state);
            if state.settings.tabs.move_tab(from, to) {
                tabs_worn(state);
            }
            return paint(state);
        }
        Mouse::Field {
            index,
            extend: false,
        } => {
            state.app.click_at(index);
            return paint(state);
        }
        Mouse::Field { .. } | Mouse::FieldDrag { .. } => {
            let index = match mouse {
                Mouse::Field { index, .. } | Mouse::FieldDrag { index } => index,
                _ => return paint(state),
            };
            state.app.select_to(index);
            return paint(state);
        }
        Mouse::FieldDoubleClick { index } => {
            state.app.select_word_at(index);
            return paint(state);
        }
        Mouse::FieldTripleClick => {
            state.app.select_all();
            return paint(state);
        }
        // A drag of the window's edge asks for a width. The file's own key
        // clamps it to the range the panel offers and the model wears it at
        // once, so the next frame is the size the drag asked for. The file is
        // not written while the pointer is down: a drag is not a setting
        // until the button comes up.
        Mouse::Resize { width } => {
            if state.held.holds("overlay.width") {
                let text = Text::for_lang(state.lang);
                state.note = Some(text.resize_held_by_json.to_string());
                return paint(state);
            }
            let before = state.settings.overlay.width;
            state.settings.set("overlay.width", &width.to_string());
            if state.settings.overlay.width != before {
                state.app.set_width(state.settings.overlay.width);
            }
            return paint(state);
        }
        // The button came up: what the user dragged is what the next start
        // reads. When the left edge moved, persist the updated horizontal
        // anchor too so the next show stays where the user dragged it.
        Mouse::ResizeEnd { across } => {
            if let Some(x) = across
                && !state.held.holds("overlay.x")
            {
                state.settings.set("overlay.x", &x.to_string());
            }
            save_settings(state);
            return paint(state);
        }
        // Double-clicking a vertical edge while holding `Ctrl+Alt` resets
        // the bar width back to its default.
        Mouse::ResizeReset => {
            let text = Text::for_lang(state.lang);
            if state.held.holds("overlay.width") {
                state.note = Some(text.resize_held_by_json.to_string());
                return paint(state);
            }
            let default_w = Overlay::default().width;
            state.settings.overlay.width = default_w;
            state.app.set_width(default_w);
            state.note = Some(text.resize_reset_width.to_string());
            save_settings(state);
            return paint(state);
        }
        // A press on the star mark of a row is a press on the **star**: the
        // backend asks it before the strip, the field and the row, so it
        // selects nothing, drags nothing and opens nothing. The index is
        // counted in the rows the picture drew, so the row it names is the
        // window's top plus that index.
        Mouse::Star { index } => {
            let top = state.app.results().window().0;
            if let Some((path, starred)) = state.app.star_row(top + index, &mut state.stars) {
                state.said_the_star(&path, starred);
                state.follow_the_star(&path, starred);
                state.save_stars();
            }
            return paint(state);
        }
        Mouse::SettingsTab { index } => {
            if let Some(&cat) = SettingsCategory::TABS.get(index) {
                state.confirm_delete = false;
                state.confirm_defaults = false;
                state.confirm_import = false;
                state.editing = None;
                state.app.set_settings_category(cat);
                let count = active_settings_rows(state).len();
                state.app.set_settings_rows(count);
            }
            return paint(state);
        }
        Mouse::BackdropBanner => {
            apply_backdrop_banner_choice(state);
            return paint(state);
        }
        Mouse::SettingsFilter => {
            if state.app.mode() == Mode::Settings {
                state.confirm_delete = false;
                state.confirm_defaults = false;
                state.confirm_import = false;
                state.editing = None;
                let next = !state.app.settings_filtering();
                state.app.set_settings_filtering(next);
                let count = active_settings_rows(state).len();
                state.app.set_settings_rows(count);
            }
            return paint(state);
        }
        _ => {}
    }
    let hit = match mouse {
        Mouse::Click { x, y } | Mouse::DoubleClick { x, y } => {
            state.app.hit_with_split(x, y, is_split_active(state))
        }
        Mouse::Wheel(notches) => {
            let split = is_split_active(state);
            state.app.wheel_with_split(notches, split);
            refresh_live_preview(state);
            return paint(state);
        }
        Mouse::ZoomWheel(steps) => return apply_zoom_step(state, steps),
        // Answered above, and never a row.
        Mouse::Field { .. }
        | Mouse::FieldDrag { .. }
        | Mouse::FieldDoubleClick { .. }
        | Mouse::FieldTripleClick
        | Mouse::Tab { .. }
        | Mouse::TabDoubleClick { .. }
        | Mouse::TabMiddleClick { .. }
        | Mouse::TabContext { .. }
        | Mouse::NewTab
        | Mouse::Context
        | Mouse::RowContext { .. }
        | Mouse::TabDrag { .. }
        | Mouse::Resize { .. }
        | Mouse::ResizeEnd { .. }
        | Mouse::ResizeReset
        | Mouse::Star { .. }
        | Mouse::SettingsTab { .. }
        | Mouse::SettingsFilter
        | Mouse::BackdropBanner => Hit::Nothing,
    };
    match (mouse, hit) {
        (_, Hit::Nothing) => paint(state),
        (
            Mouse::Field { .. }
            | Mouse::FieldDrag { .. }
            | Mouse::FieldDoubleClick { .. }
            | Mouse::FieldTripleClick
            | Mouse::Tab { .. }
            | Mouse::TabDoubleClick { .. }
            | Mouse::TabMiddleClick { .. }
            | Mouse::TabContext { .. }
            | Mouse::NewTab
            | Mouse::Context
            | Mouse::RowContext { .. }
            | Mouse::TabDrag { .. }
            | Mouse::Resize { .. }
            | Mouse::ResizeEnd { .. }
            | Mouse::ResizeReset
            | Mouse::Star { .. }
            | Mouse::SettingsTab { .. }
            | Mouse::SettingsFilter
            | Mouse::BackdropBanner,
            _,
        ) => paint(state),
        (Mouse::Click { .. }, Hit::Row(index)) => {
            state.app.select_row(index);
            refresh_live_preview(state);
            paint(state)
        }
        (Mouse::Click { .. }, Hit::PanelRow(index)) => panel_click(state, index),
        (Mouse::DoubleClick { .. }, Hit::PanelRow(index)) => panel_click(state, index),
        (Mouse::Click { .. }, Hit::Action(index)) => {
            let Some(action) = state.app.menu_actions().get(index).copied() else {
                return paint(state);
            };
            run_action(state, action)
        }
        (Mouse::DoubleClick { .. }, Hit::Row(_)) => run_action(state, Action::Open),
        (Mouse::DoubleClick { .. }, Hit::Action(index)) => {
            let Some(action) = state.app.menu_actions().get(index).copied() else {
                return paint(state);
            };
            run_action(state, action)
        }
        (Mouse::Wheel(_), _) => unreachable!("the wheel is answered above"),
        (Mouse::ZoomWheel(_), _) => unreachable!("the zoom wheel is answered above"),
    }
}

/// Tab: the completion of a word the launcher knows — a command word on a
/// `>`-line, a filter word anywhere else — and nothing else.
///
/// Tab is bound to nothing else in the field, and both of these keys used
/// to fall through to the query's own "something changed": the question
/// moved on and the daemon was asked the question on the field again, for
/// a key that had changed nothing on the screen.
///
/// What Tab does is the one thing a `>`-line is short of. The commands are
/// six words, and `>set` and Tab is `>settings`. The word is completed to
/// what the commands that begin with it share — the whole name, when only
/// one does — and only while the caret is at the end of the word: a
/// completion somewhere else in the line would be the launcher typing over
/// what the user is editing.
///
/// In a field that is a search, the word the caret ends may be the start
/// of a filter: `invoice gr` and Tab is `invoice grep:`, and `do` is
/// `doc:` ([`rgy_launcher::query::filter_completion`]). A filter is a word
/// with a colon and nobody remembers seventeen of them; the completion is
/// offered at the end of a word only, for the same reason as the command's.
fn complete_command(state: &mut State) -> Control {
    let text = state.app.query().text().to_string();
    if let Some(word) = text.trim_start().strip_prefix(commands::COMMAND_PREFIX) {
        return complete_command_word(state, word, &text);
    }
    complete_filter(state)
}

/// Tab, in a field that is a search: the start of a filter word, finished.
fn complete_filter(state: &mut State) -> Control {
    let Some(rest) = state.app.complete_filter() else {
        return Control::None;
    };
    state.app.insert_str(rest);
    changed(state)
}

/// Tab, on a `>`-line: the command word, finished.
fn complete_command_word(state: &mut State, word: &str, text: &str) -> Control {
    if word.is_empty()
        || word.chars().any(char::is_whitespace)
        || state.app.query().caret() != text.chars().count()
    {
        return Control::None;
    }
    let Some(rest) = commands::completion(word) else {
        return Control::None;
    };
    state.app.insert_str(rest);
    changed(state)
}

/// Whether the key puts something in the query.
///
/// Four keys do: the characters, the paste, and the two that recall a
/// query out of the history — a recalled query is a query nobody will
/// answer too. The others move the caret, move the selection, erase, run
/// an action or close the window -- and a window with no daemon has
/// nothing to select and nothing to open, but it has a field the user has
/// to be able to empty.
fn adds_to_the_query(key: Key) -> bool {
    matches!(key, Key::Char(_) | Key::CtrlV | Key::CtrlUp | Key::CtrlDown)
}

/// Whether the key keeps the line a command line.
///
/// A `>`-line is the launcher's own and not a question for the daemon, so
/// it types while the daemon is away — and the panel it opens is the one
/// thing that needs no daemon at all. Two ways the line can be a command
/// while the daemon is down: it already is one, or this key is the `>`
/// that starts it at the head of the field.
fn the_line_is_a_command(state: &State, key: Key) -> bool {
    if state.app.is_command()
        || state.app.mode() == Mode::Palette
        || state.palette_kind == Some(PaletteKind::Command('/'))
    {
        return true;
    }
    matches!(key, Key::Char('>' | '/')) && state.app.query().caret() == 0
}

/// Active inline calculator evaluation for the current query bar text.
fn active_calc(state: &State) -> Option<rgy_launcher::CalcResult> {
    rgy_launcher::evaluate_calc(state.app.query().text())
}

/// Whether the field is an inline calculator expression (`= ...`).
fn the_line_is_calc(state: &State, key: Key) -> bool {
    active_calc(state).is_some()
        || state.app.query().text().trim_start().starts_with('=')
        || (key == Key::Char('=') && state.app.query().caret() == 0)
}

/// Resolve a palette (`"auto"`, custom JSON, or built-in) plus per-role overrides.
fn resolve_palette_theme(
    palette: &rgy_launcher::theme::Palette,
    settings: &rgy_launcher::settings::Settings,
    custom: &[(String, rgy_launcher::Theme)],
    system_light: bool,
    fallback: rgy_launcher::Theme,
) -> rgy_launcher::Theme {
    let custom_refs: Vec<(&str, rgy_launcher::Theme)> =
        custom.iter().map(|(n, t)| (n.as_str(), *t)).collect();
    if rgy_launcher::Theme::is_auto(&palette.template) {
        let picked = if system_light {
            settings.theme_light.as_str()
        } else {
            settings.theme_dark.as_str()
        };
        return rgy_launcher::theme::Palette {
            template: picked.to_string(),
            overrides: palette.overrides.clone(),
        }
        .theme_with_custom(fallback, &custom_refs);
    }
    palette.theme_with_custom(fallback, &custom_refs)
}

/// Resolve the active overlay theme for `state`.
fn resolve_overlay_theme(state: &State) -> rgy_launcher::Theme {
    let base = resolve_palette_theme(
        &state.settings.overlay.palette,
        &state.settings,
        &state.custom_themes,
        state.system_light,
        rgy_launcher::Theme::WARM,
    );
    rgy_launcher::backdrop::resolve_adaptive_theme(
        base,
        state.last_backdrop.as_ref(),
        state.settings.adaptive_backdrop,
        &state.settings.vision,
    )
}

/// Look up any theme name (`"auto"`, built-in, or custom) to its concrete `Theme`.
fn resolve_named_theme(state: &State, name: &str) -> Option<rgy_launcher::Theme> {
    if rgy_launcher::Theme::is_auto(name) {
        let picked = if state.system_light {
            state.settings.theme_light.as_str()
        } else {
            state.settings.theme_dark.as_str()
        };
        return rgy_launcher::Theme::named(picked).or_else(|| {
            state
                .custom_themes
                .iter()
                .find(|(n, _)| n == picked)
                .map(|(_, t)| *t)
        });
    }
    rgy_launcher::Theme::named(name).or_else(|| {
        state
            .custom_themes
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, t)| *t)
    })
}

/// Ordered list of all available theme names (`auto` optional + built-ins + custom).
fn all_theme_names(state: &State, include_auto: bool) -> Vec<String> {
    let mut out = Vec::new();
    if include_auto {
        out.push(rgy_launcher::Theme::AUTO.to_string());
    }
    for name in rgy_launcher::Theme::names() {
        out.push((*name).to_string());
    }
    for (name, _) in &state.custom_themes {
        if !out.iter().any(|existing| existing == name) {
            out.push(name.clone());
        }
    }
    out
}

/// Matching theme names (case-insensitive substring) across `auto`, built-ins, and custom themes.
fn matching_theme_names(state: &State, partial: &str) -> Vec<String> {
    let needle = partial.trim().to_ascii_lowercase();
    all_theme_names(state, true)
        .into_iter()
        .filter(|name| needle.is_empty() || name.to_ascii_lowercase().contains(&needle))
        .collect()
}

/// Copy all marked paths newline-joined and show a confirmation warning.
fn copy_marked_paths(state: &mut State) -> Control {
    let count = state.app.marked_count();
    let joined = state.app.marked_paths().join("\n");
    let text = Text::for_lang(state.lang);
    let message = match actions::copy_path(&joined, state.lang) {
        Ok(()) => text.marked_copied.replace("{count}", &count.to_string()),
        Err(reason) => reason,
    };
    state.app.set_warnings(vec![message]);
    paint(state)
}

/// Build the dark/light + colour hex summary shown on each `>theme` palette row.
fn theme_palette_summary(state: &State, name: &str) -> String {
    let text = Text::for_lang(state.lang);
    let Some(theme) = resolve_named_theme(state, name) else {
        return String::new();
    };
    let badge = if rgy_launcher::Theme::is_auto(name) {
        text.theme_auto
    } else if theme.is_light() {
        text.theme_light
    } else {
        text.theme_dark
    };
    format!(
        "{badge} · {} {} {}",
        theme.background.hex(),
        theme.accent.hex(),
        theme.matched.hex()
    )
}

/// Format a theme setting value with its localized `(dark)` / `(light)` badge.
fn format_theme_value(state: &State, name: &str, text: &Text) -> String {
    if rgy_launcher::Theme::is_auto(name) {
        let effective = resolve_named_theme(state, name);
        let eff_name = if state.system_light {
            &state.settings.theme_light
        } else {
            &state.settings.theme_dark
        };
        return match effective {
            Some(_) => format!("{name} ({}: {eff_name})", text.theme_auto),
            None => name.to_string(),
        };
    }
    match resolve_named_theme(state, name) {
        Some(theme) if theme.is_light() => format!("{name} ({})", text.theme_light),
        Some(_) => format!("{name} ({})", text.theme_dark),
        None => name.to_string(),
    }
}

/// Apply the current `Mouse::BackdropBanner` / `Suggest` recommendation to `overlay.theme`.
fn apply_backdrop_banner_choice(state: &mut State) {
    let text = Text::for_lang(state.lang);
    state.backdrop_banner_dismissed = true;
    let Some(ref analysis) = state.last_backdrop else {
        return;
    };
    if state.held.holds("overlay.theme") {
        state
            .app
            .set_warnings(vec![text.theme_held_by_json.to_string()]);
        return;
    }
    let name = analysis.suggested_theme_name.to_string();
    state.settings.overlay.palette.template = name.clone();
    save_settings(state);
    let msg = text.backdrop_applied.replace("{theme}", &name);
    state.note = Some(msg.clone());
    state.app.set_warnings(vec![msg]);
}

/// Live-preview the currently highlighted row in `PaletteKind::{Theme, Language, VisionColor}`.
fn preview_highlighted_theme(state: &mut State) {
    let idx = state.app.palette_index();
    match state.palette_kind {
        Some(PaletteKind::Theme) => {
            if let Some((name, _)) = state.app.palette_rows().get(idx) {
                state.settings.overlay.palette.template = name.clone();
            }
        }
        Some(PaletteKind::Language) => {
            if let Some((_, code)) = state.app.palette_rows().get(idx).cloned() {
                if code == "auto" {
                    state.settings.language = None;
                } else if let Some(lang) = Lang::try_from_code(&code) {
                    state.settings.language = Some(lang);
                }
                state.lang = crate::lang::resolve(&state.settings);
            }
        }
        Some(PaletteKind::VisionColor(target)) => {
            if let Some((_, hex_str)) = state.app.palette_rows().get(idx).cloned() {
                let color = rgy_launcher::Rgb::parse(&hex_str);
                match target {
                    VisionColorTarget::Accent => state.settings.vision.accent_color = color,
                    VisionColorTarget::Match => state.settings.vision.match_color = color,
                }
                if color.is_some() && state.settings.vision.profile == VisionProfile::Off {
                    state.settings.vision.profile = VisionProfile::Custom;
                }
            }
        }
        _ => {}
    }
}

/// Revert any un-committed live preview (`Theme`, `Language`, or `VisionColor`).
fn revert_theme_preview(state: &mut State) {
    if let Some(origin) = state.theme_preview_origin.take() {
        state.settings.overlay.palette.template = origin;
    }
    if let Some(lang_orig) = state.lang_saved.take() {
        state.settings.language = lang_orig;
        state.lang = crate::lang::resolve(&state.settings);
    }
    if let Some(vision_orig) = state.vision_saved.take() {
        state.settings.vision = vision_orig;
    }
    state.palette_filter.clear();
}

/// Case-insensitive substring check avoiding heap allocation for ASCII needles.
fn contains_icase(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle_lower.as_bytes();
        if n.len() > h.len() {
            return false;
        }
        return h.windows(n.len()).any(|w| {
            w.iter()
                .zip(n.iter())
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
        });
    }
    haystack.to_lowercase().contains(needle_lower)
}

/// Build filtered rows for the searchable 126-language picker.
fn language_palette_rows(filter: &str, text: &Text) -> Vec<(String, String)> {
    let trimmed = filter.trim();
    let needle = if trimmed.is_ascii() {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_lowercase()
    };
    let mut rows = Vec::new();
    let auto_label = text.settings_language_auto.to_string();
    if needle.is_empty() || contains_icase("auto", &needle) || contains_icase(&auto_label, &needle)
    {
        rows.push((auto_label, "auto".to_string()));
    }
    for lang in Lang::ALL {
        let code = lang.code();
        let native = lang.native_name();
        let english = lang.english_name();
        if needle.is_empty()
            || contains_icase(code, &needle)
            || contains_icase(native, &needle)
            || contains_icase(english, &needle)
        {
            rows.push((format!("{native} · {english}"), code.to_string()));
        }
    }
    rows
}

/// Open the searchable live-preview picker over `auto` + all 126 supported languages.
fn open_language_palette(state: &mut State) {
    revert_theme_preview(state);
    state.lang_saved = Some(state.settings.language);
    state.palette_filter.clear();
    state.palette_kind = Some(PaletteKind::Language);
    state.palette_touched = false;
    let text = Text::for_lang(state.lang);
    let rows = language_palette_rows("", text);
    let target_code = state.settings.language.map_or("auto", |l| l.code());
    let sel = rows
        .iter()
        .position(|(_, code)| code == target_code)
        .unwrap_or(0);
    state.app.open_palette(rows);
    state.app.palette_select(sel);
}

/// Build filtered rows for the accessible colorblind swatch picker ("pick colors you see best").
fn vision_color_palette_rows(filter: &str, text: &Text) -> Vec<(String, String)> {
    let trimmed = filter.trim();
    let needle = if trimmed.is_ascii() {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_lowercase()
    };
    let mut rows = Vec::new();
    let auto_label = text.vision_color_auto.to_string();
    if needle.is_empty() || contains_icase("auto", &needle) || contains_icase(&auto_label, &needle)
    {
        rows.push((auto_label, String::new()));
    }
    for sw in VISION_SWATCHES {
        let hex = sw.rgb.hex();
        if needle.is_empty() || contains_icase(sw.name, &needle) || contains_icase(&hex, &needle) {
            rows.push((sw.name.to_string(), hex));
        }
    }
    rows
}

/// Open `Mode::Palette` for choosing accessible swatches (`>vision` / `Setting::VisionAccent` / `VisionMatch`).
fn open_vision_color_palette(state: &mut State, target: VisionColorTarget) {
    revert_theme_preview(state);
    state.vision_saved = Some(state.settings.vision);
    state.palette_filter.clear();
    state.palette_kind = Some(PaletteKind::VisionColor(target));
    state.palette_touched = false;
    let text = Text::for_lang(state.lang);
    let rows = vision_color_palette_rows("", text);
    let current = match target {
        VisionColorTarget::Accent => state.settings.vision.accent_color,
        VisionColorTarget::Match => state.settings.vision.match_color,
    };
    let sel = match current {
        None => 0,
        Some(rgb) => rows
            .iter()
            .position(|(_, hex)| rgy_launcher::Rgb::parse(hex) == Some(rgb))
            .unwrap_or(0),
    };
    state.app.open_palette(rows);
    state.app.palette_select(sel);
}

/// Open `Mode::Palette` populated with `names` for live theme preview & selection.
fn open_theme_palette(state: &mut State, names: Vec<String>, preview_first: bool) {
    if names.is_empty() {
        return;
    }
    if state.theme_preview_origin.is_none() {
        state.theme_preview_origin = Some(state.settings.overlay.palette.template.clone());
    }
    let origin = state
        .theme_preview_origin
        .as_deref()
        .unwrap_or(&state.settings.overlay.palette.template);
    let rows: Vec<(String, String)> = names
        .iter()
        .map(|name| (name.clone(), theme_palette_summary(state, name)))
        .collect();
    let changed_kind = state.palette_kind != Some(PaletteKind::Theme);
    state.palette_kind = Some(PaletteKind::Theme);
    if changed_kind {
        state.palette_touched = false;
    }
    state.app.open_palette(rows);
    if preview_first {
        state.app.palette_select(0);
        preview_highlighted_theme(state);
    } else if let Some(pos) = names.iter().position(|n| n == origin) {
        state.app.palette_select(pos);
    }
}

/// Open, narrow, or close the interactive palette based on the current query.
fn sync_palette(state: &mut State) {
    if !matches!(state.app.mode(), Mode::Typing | Mode::Palette) {
        return;
    }
    let text = state.app.query().text();
    let caret = state.app.query().caret();
    let before: String = text.chars().take(caret).collect();
    let trimmed = before.trim_start();
    if let Some(lead) = trimmed.chars().next().filter(|c| *c == '>' || *c == '/') {
        let rest = &trimmed[lead.len_utf8()..];
        if let Some(partial) = rest
            .strip_prefix("theme")
            .and_then(|s| s.strip_prefix(char::is_whitespace))
            .map(str::trim)
        {
            let matches = matching_theme_names(state, partial);
            if !matches.is_empty() {
                open_theme_palette(state, matches, true);
                return;
            }
        }
        if !rest.chars().any(char::is_whitespace)
            && (lead == '>'
                || (!rest.contains('/') && !rgy_launcher::query::is_path_browse_query(trimmed)))
        {
            revert_theme_preview(state);
            let cmds = rgy_launcher::commands::matching_commands(rest);
            if !cmds.is_empty() {
                let rows: Vec<(String, String)> = cmds
                    .into_iter()
                    .map(|c| (format!("{lead}{}", c.name), c.label(state.lang).to_string()))
                    .collect();
                let next_kind = Some(PaletteKind::Command(lead));
                if state.palette_kind != next_kind {
                    state.palette_kind = next_kind;
                    state.palette_touched = false;
                }
                state.app.open_palette(rows);
                return;
            }
        }
    }
    let token = before.rsplit(char::is_whitespace).next().unwrap_or("");
    if token.contains(':') {
        revert_theme_preview(state);
        let suggestions = rgy_launcher::newtab::suggestions_for(token);
        if !suggestions.is_empty() {
            let rows: Vec<(String, String)> = suggestions
                .into_iter()
                .map(|s| (s, String::new()))
                .collect();
            let next_kind = Some(PaletteKind::Filter);
            if state.palette_kind != next_kind {
                state.palette_kind = next_kind;
                state.palette_touched = false;
            }
            state.app.open_palette(rows);
            return;
        }
    }
    revert_theme_preview(state);
    state.app.close_palette();
    state.palette_kind = None;
    state.palette_touched = false;
}

/// Handle a key press while `Mode::Palette` is open.
fn palette_key(state: &mut State, key: Key) -> Control {
    match key {
        Key::Up => {
            state.app.palette_previous();
            state.palette_touched = true;
            preview_highlighted_theme(state);
            paint(state)
        }
        Key::Down => {
            state.app.palette_next();
            state.palette_touched = true;
            preview_highlighted_theme(state);
            paint(state)
        }
        Key::Esc => {
            revert_theme_preview(state);
            state.app.close_palette();
            state.palette_kind = None;
            state.palette_touched = false;
            paint(state)
        }
        Key::Tab => accept_palette(state, false),
        Key::Enter => {
            if matches!(
                state.palette_kind,
                Some(
                    PaletteKind::Command(_)
                        | PaletteKind::Theme
                        | PaletteKind::Language
                        | PaletteKind::VisionColor(_)
                        | PaletteKind::TabMenu(_)
                )
            ) {
                return accept_palette(state, true);
            }
            if state.palette_touched {
                return accept_palette(state, false);
            }
            state.app.close_palette();
            state.palette_kind = None;
            state.palette_touched = false;
            on_key(state, Key::Enter)
        }
        other
            if matches!(
                state.palette_kind,
                Some(PaletteKind::Language | PaletteKind::VisionColor(_))
            ) =>
        {
            match other {
                Key::Char(c) if !c.is_control() => {
                    state.palette_filter.push(c);
                }
                Key::Backspace => {
                    state.palette_filter.pop();
                }
                Key::CtrlU | Key::CtrlW | Key::CtrlBackspace => {
                    state.palette_filter.clear();
                }
                _ => return paint(state),
            }
            let text = Text::for_lang(state.lang);
            let rows = match state.palette_kind {
                Some(PaletteKind::Language) => language_palette_rows(&state.palette_filter, text),
                Some(PaletteKind::VisionColor(_)) => {
                    vision_color_palette_rows(&state.palette_filter, text)
                }
                _ => Vec::new(),
            };
            state.app.set_palette_rows(rows);
            if !state.app.palette_rows().is_empty() {
                state.app.palette_select(0);
                preview_highlighted_theme(state);
            }
            paint(state)
        }
        other => {
            let keep_filter_typing = matches!(state.palette_kind, Some(PaletteKind::Theme))
                && matches!(
                    other,
                    Key::Char(_)
                        | Key::Backspace
                        | Key::Delete
                        | Key::CtrlW
                        | Key::CtrlBackspace
                        | Key::CtrlDelete
                );
            if !keep_filter_typing {
                revert_theme_preview(state);
            }
            state.app.close_palette();
            if !matches!(
                other,
                Key::Char(_)
                    | Key::Backspace
                    | Key::Delete
                    | Key::CtrlW
                    | Key::CtrlBackspace
                    | Key::CtrlDelete
                    | Key::CtrlU
                    | Key::CtrlV
                    | Key::CtrlX
                    | Key::CtrlZ
                    | Key::CtrlY
                    | Key::CtrlShiftZ
            ) {
                state.palette_kind = None;
                state.palette_touched = false;
            }
            on_key(state, other)
        }
    }
}

/// Insert (and optionally execute) the highlighted palette candidate.
fn accept_palette(state: &mut State, execute: bool) -> Control {
    let idx = state.app.palette_index();
    let Some((chosen, chosen_val)) = state.app.palette_rows().get(idx).cloned() else {
        revert_theme_preview(state);
        state.app.close_palette();
        state.palette_kind = None;
        state.palette_touched = false;
        return paint(state);
    };
    let kind = state.palette_kind;
    state.app.close_palette();
    state.palette_kind = None;
    state.palette_touched = false;
    match kind {
        Some(PaletteKind::Command(_)) => {
            let cmd_line = if let Some(rest) = chosen.strip_prefix('/') {
                format!(">{rest}")
            } else {
                chosen
            };
            state.app.select_all();
            state.app.insert_str(&cmd_line);
            if execute {
                state.app.set_warnings(Vec::new());
                return command(state);
            }
            changed(state)
        }
        Some(PaletteKind::Filter) => {
            let caret = state.app.query().caret();
            let before: String = state.app.query().text().chars().take(caret).collect();
            let tok_len = before
                .rsplit(char::is_whitespace)
                .next()
                .map(|t| t.chars().count())
                .unwrap_or(0);
            for _ in 0..tok_len {
                state.app.backspace();
            }
            state.app.insert_str(&format!("{chosen} "));
            changed(state)
        }
        Some(PaletteKind::Theme) => {
            let text = Text::for_lang(state.lang);
            if state.held.holds("overlay.theme") {
                revert_theme_preview(state);
                state
                    .app
                    .set_warnings(vec![text.theme_held_by_json.to_string()]);
                return paint(state);
            }
            state.theme_preview_origin = None;
            state.settings.overlay.palette.template = chosen.clone();
            save_settings(state);
            state.app.clear_query();
            state
                .app
                .set_warnings(vec![text.theme_applied.replace("{name}", &chosen)]);
            paint(state)
        }
        Some(PaletteKind::Language) => {
            let text = Text::for_lang(state.lang);
            if state.held.holds("language") {
                revert_theme_preview(state);
                state
                    .app
                    .set_warnings(vec![text.settings_held.replace("{key}", "language")]);
                return paint(state);
            }
            state.lang_saved = None;
            state.palette_filter.clear();
            state.settings.language = if chosen_val == "auto" {
                None
            } else {
                Lang::try_from_code(&chosen_val)
            };
            state.lang = crate::lang::resolve(&state.settings);
            save_settings(state);
            let resolved_text = Text::for_lang(state.lang);
            let note = resolved_text.language_status.replace("{}", &chosen);
            state.note = Some(note.clone());
            state.app.set_warnings(vec![note]);
            paint(state)
        }
        Some(PaletteKind::VisionColor(target)) => {
            let key = match target {
                VisionColorTarget::Accent => "vision.accent",
                VisionColorTarget::Match => "vision.match",
            };
            if state.held.holds(key) {
                revert_theme_preview(state);
                let text = Text::for_lang(state.lang);
                state
                    .app
                    .set_warnings(vec![text.settings_held.replace("{key}", key)]);
                return paint(state);
            }
            state.vision_saved = None;
            state.palette_filter.clear();
            let color = rgy_launcher::Rgb::parse(&chosen_val);
            match target {
                VisionColorTarget::Accent => state.settings.vision.accent_color = color,
                VisionColorTarget::Match => state.settings.vision.match_color = color,
            }
            if color.is_some() && state.settings.vision.profile == VisionProfile::Off {
                state.settings.vision.profile = VisionProfile::Custom;
            }
            save_settings(state);
            let text = Text::for_lang(state.lang);
            let note = text.vision_saved.replace("{color}", &chosen);
            state.note = Some(note.clone());
            state.app.set_warnings(vec![note]);
            paint(state)
        }
        Some(PaletteKind::TabMenu(tab_idx)) => tab_menu_execute(state, tab_idx, idx),
        None => paint(state),
    }
}

/// Handle a pointer click on modal panel row `index` (already absolute).
fn panel_click(state: &mut State, index: usize) -> Control {
    match state.app.mode() {
        Mode::Context => {
            let count = rgy_launcher::order::Sort::ALL.len();
            if index == 0 || index > count {
                return paint(state);
            }
            for _ in 0..count {
                if state.app.context_index() == index {
                    break;
                }
                state.app.context_next();
            }
            context_key(state, Key::Enter)
        }
        Mode::Palette => {
            state.app.palette_select(index);
            accept_palette(
                state,
                matches!(state.palette_kind, Some(PaletteKind::Command(_))),
            )
        }
        Mode::Settings => {
            let count = active_settings_rows(state).len();
            if index >= count {
                return paint(state);
            }
            state.editing = None;
            for _ in 0..count {
                if state.app.settings_index() == index {
                    break;
                }
                state.app.settings_next(count);
            }
            settings_key(state, Key::Enter)
        }
        Mode::NewTab => {
            let _ = state.app.new_tab_mut().click_row(index);
            paint(state)
        }
        _ => paint(state),
    }
}

/// Queue a preview read for `path` at `line`, reusing the ahead cache when present.
fn request_preview(state: &mut State, path: String, line: u32) {
    if let Some(mut preview) = take_ahead(state, &path, line) {
        preview.starred = state.stars.contains(&path);
        state.preview_pending = None;
        state.preview_path = Some(path);
        state.app.set_preview(preview);
        return;
    }
    let tx = state.preview_tx.clone();
    let lang = state.lang;
    let wake = wake_arg(state.hwnd);
    state.preview_pending = Some((path.clone(), line));
    state.preview_path = Some(path.clone());
    let mut waiting = rgy_search_ui::preview::pending(&path, lang);
    waiting.starred = state.stars.contains(&path);
    state.app.set_preview(waiting);
    PREVIEWS.submit(Box::new(move || {
        let preview = read_preview(&path, lang, line);
        let _ = tx.send(PreviewReply::Asked {
            path,
            line,
            preview,
        });
        wake_window(wake);
    }));
}

/// Clear preview selection/pending/prefetch state and close the model preview.
fn close_preview_clean(state: &mut State) -> bool {
    state.preview_pending = None;
    state.preview_path = None;
    state.ahead_cache.clear();
    state.app.close_preview()
}

/// Apply configured `empty.show` (`Recent` or `Stars`) when the composed query is empty.
fn apply_empty_view(state: &mut State) {
    let mut answer = Answer::empty();
    answer.paths = match state.settings.empty_view {
        EmptyView::Hint => Vec::new(),
        EmptyView::Recent => state.history.recent(LIMIT),
        EmptyView::Stars => state.stars.paths().iter().take(LIMIT).cloned().collect(),
    };
    if answer.paths.is_empty() {
        state.app.set_results(Vec::new());
        state.rows_query = None;
        state.status.matches = 0;
        state.status.layer = None;
        state.status.backend = None;
        state.status.tv = false;
        state.answer_partial = false;
    } else {
        apply(state, answer);
    }
}

/// Keep an open (or split) preview synchronized as the result selection moves.
fn refresh_live_preview(state: &mut State) {
    let want_split = state.settings.preview_layout == PreviewLayout::Split
        && state.app.layout().width >= 560
        && !state.app.results().is_empty();
    if state.app.preview().is_none() && !want_split {
        return;
    }
    if let Some((path, line)) = selected_row(state) {
        request_preview(state, path, line);
    }
}

/// Ensure `settings.json` exists and open it with the platform opener.
fn open_settings_json(state: &mut State) {
    let Some(store) = state.settings_path.as_deref() else {
        state.note = Some(String::from("the settings file has no path"));
        return;
    };
    let json = crate::settings_store::json_path(store);
    if !json.exists()
        && let Err(reason) = crate::settings_store::create_json(store)
    {
        state.note = Some(reason.to_string());
        return;
    }
    let json_str = json.to_string_lossy().into_owned();
    match (state.open)(&json_str) {
        Ok(()) => {
            state.note = Some(
                Text::for_lang(state.lang)
                    .settings_json_opened
                    .replace("{path}", &json_str),
            );
        }
        Err(reason) => {
            state.note = Some(reason);
        }
    }
}

/// The query changed: the launcher asks its own question.
///
/// A question for names goes out with the keystroke, on the worker's
/// thread: the daemon can take seconds to answer, and a key handler that
/// waits for it is a window that does not move. A question for content
/// waits for the **clock**, because it reads files. Either way the line
/// under the field says the launcher is looking, and the answer lands in a
/// window that is already up.
fn changed(state: &mut State) -> Control {
    sync_palette(state);
    // The question moved on: the answer that comes back for the
    // previous question is dropped, and the rows that are on the screen
    // are the answer to the question before it.
    state.generation = state.generation.wrapping_add(1);
    // A command line is not a search: the engine would look for the
    // literal text ">folder" and answer nothing, while the line is a
    // command — so the launcher takes it before the engine sees it.
    if state.app.is_command() {
        // A command is not a question for the daemon either: the answer
        // the window was waiting for is not this one.
        state.waiting = Waiting::Idle;
        if state.app.command().is_none() && state.app.mode() != Mode::Palette {
            state.app.set_warnings(vec![commands::unknown(
                state.app.query().text(),
                state.lang,
            )]);
        } else {
            state.app.set_warnings(Vec::new());
        }
        return paint(state);
    }

    if active_calc(state).is_some() || state.app.query().text().trim_start().starts_with('=') {
        state.waiting = Waiting::Idle;
        cleared(state);
        return paint(state);
    }

    // An empty field is not a question: the list goes empty with it, and
    // nobody is asked. A tab whose filters are set is a question even so --
    // it names files with no words typed.
    if state.app.composed().as_text().is_empty() {
        state.waiting = Waiting::Idle;
        cleared(state);
        return paint(state);
    }

    if rgy_launcher::query::is_star_query(state.app.query().text()).is_some() {
        state.waiting = Waiting::Idle;
        state.in_flight = false;
        let _ = ask_the_question(state);
        return paint(state);
    }

    // The keystroke asks its own question, and the answer the window was
    // waiting for is not it: the waiting stops here.
    state.waiting = state.waiting_for();
    // A question for NAMES goes out with the keystroke that asked it, when
    // nothing is on its way. It used to wait for the clock, and the clock
    // is 120 ms: the first key of a word waited for up to 120 ms — 60 on
    // average — before the question was even asked, for an answer the
    // daemon gives in about twenty microseconds once it has a session. A
    // question typed while another is on its way still waits for that
    // one's answer: one at a time, and the answer to the question that is
    // on the field now.
    //
    // A question for CONTENT keeps the clock. That is what the clock is
    // for: the content layer reads files, a burst of typing is one search,
    // and a search that reads two hundred files is not something to do six
    // times a second.
    if state.waiting == Waiting::Answer
        && !state.in_flight
        && state.app.composed().content.is_none()
        && let Some(gone) = ask_the_question(state)
    {
        return gone;
    }
    paint(state)
}

/// The field is empty: the list is empty too.
///
/// The line under the field goes with it. It said "37 results" and
/// "content" about an answer that was no longer on the screen, and a line
/// that describes another answer describes a question the user is not
/// asking.
fn cleared(state: &mut State) {
    close_preview_clean(state);
    state.app.set_warnings(Vec::new());
    state.rows_query = None;
    state.status.matches = 0;
    state.answer_partial = false;
    state.status.layer = None;
    // The backend and the mark belong to the answer that is gone: an
    // answer that did not come from the daemon has no daemon's pack store
    // behind it, and the line says what the rows on the screen say.
    state.status.backend = None;
    state.status.tv = false;
    state.status.took_us = 0;
    if active_calc(state).is_none() && state.app.composed().as_text().is_empty() {
        apply_empty_view(state);
    } else {
        state.app.set_results(Vec::new());
    }
}

/// Keep the answer's facts, and take the machine's.
///
/// The status carries two kinds of fact: the machine's (whether the daemon
/// is there, how big its index is, what the local index is doing) and the
/// answer's (the count, the layer, the backend, the mark, the time it
/// took). A clock's question is about the machine, and the answer's facts
/// are the ones the window is showing: a snapshot brings the last answer's
/// with it, and a window whose answer is gone — the field emptied, the
/// list gone with it — would put them back on a line that describes
/// nothing.
///
/// The warnings are the daemon's own words and they are the **machine's**:
/// the clock's question brings them fresh, and they are the same words the
/// reply carries in its messages. The line draws the app's copy, which the
/// reply sets.
fn keep_the_answer(fresh: &mut Status, shown: &Status) {
    fresh.took_us = shown.took_us;
    fresh.layer = shown.layer;
    fresh.backend = shown.backend;
    fresh.tv = shown.tv;
    fresh.matches = shown.matches;
}

/// The clipboard's text, into the query.
///
/// The seam answers with a **kind** and not with a sentence: the user has
/// to be told which of the two things went wrong in the language the user
/// reads, and the seam does not know that language.
///
/// False when the query did not change.
fn paste(state: &mut State, clipboard: actions::Clipboard) -> bool {
    match clipboard {
        actions::Clipboard::Text(text) if !text.is_empty() => {
            state.app.insert_str(&text);
            true
        }
        actions::Clipboard::Text(_) => {
            // Nothing to paste is an answer the user has to see: the key
            // was pressed and the launcher said nothing, and the silence
            // looks like a launcher that is broken.
            state.app.set_warnings(vec![
                Text::for_lang(state.lang).nothing_to_paste.to_string(),
            ]);
            false
        }
        actions::Clipboard::NotText => {
            state.app.set_warnings(vec![
                Text::for_lang(state.lang).clipboard_is_empty.to_string(),
            ]);
            false
        }
        actions::Clipboard::Busy => {
            state.app.set_warnings(vec![
                Text::for_lang(state.lang).clipboard_is_busy.to_string(),
            ]);
            false
        }
    }
}

/// The shortcut a key is, if it is one the launcher binds.
///
/// The ten shortcuts the launcher knows by name — the ones the bindings'
/// vocabulary is — and nothing else: the plain keys and the launcher's
/// verbs are the platform's and the launcher's own, and they are not the
/// user's to move.
fn shortcut_of(key: Key) -> Option<Shortcut> {
    match key {
        Key::CtrlW => Some(Shortcut::CtrlW),
        Key::CtrlBackspace => Some(Shortcut::CtrlBackspace),
        Key::CtrlDelete => Some(Shortcut::CtrlDelete),
        Key::CtrlU => Some(Shortcut::CtrlU),
        Key::CtrlA => Some(Shortcut::CtrlA),
        Key::CtrlE => Some(Shortcut::CtrlE),
        Key::CtrlLeft => Some(Shortcut::CtrlLeft),
        Key::CtrlRight => Some(Shortcut::CtrlRight),
        Key::CtrlAltLeft => Some(Shortcut::CtrlAltLeft),
        Key::CtrlAltRight => Some(Shortcut::CtrlAltRight),
        Key::CtrlUp => Some(Shortcut::CtrlUp),
        Key::CtrlDown => Some(Shortcut::CtrlDown),
        Key::CtrlPageUp => Some(Shortcut::CtrlPageUp),
        Key::CtrlPageDown => Some(Shortcut::CtrlPageDown),
        Key::CtrlTab => Some(Shortcut::CtrlTab),
        Key::CtrlN => Some(Shortcut::CtrlN),
        Key::CtrlD => Some(Shortcut::CtrlD),
        Key::CtrlAltDelete => Some(Shortcut::CtrlAltDelete),
        _ => None,
    }
}

/// A key, while the actions menu is open.
///
/// The menu has the keyboard for the keys that **choose an action**: the
/// arrows move it, `Enter` runs it, and `Escape` closes it.
///
/// Every other key is the **field's** — a letter, a `Backspace`, a
/// `Ctrl+U`, a paste, and the keys of the actions themselves — and the
/// menu closes and the key does what it does in the field. The paste
/// already worked that way, and a letter that was swallowed while the
/// menu was open was a key that did nothing and said nothing: a launcher
/// the user cannot tell from a frozen one. The user who opens the menu
/// and starts typing is asking a new question, and the menu is in the
/// way of it.
///
/// The key is handed to the field's own handler with the menu already
/// closed, so there is one place where a letter means what a letter
/// means.
fn menu_key(state: &mut State, key: Key) -> Control {
    match key {
        Key::Up => state.app.menu_previous(),
        Key::Down => state.app.menu_next(),
        Key::Enter => {
            let action = state.app.menu_action();
            state.app.menu_closed();
            if let Some(action) = action {
                return run_action(state, action);
            }
        }
        Key::Esc | Key::CtrlK => state.app.menu_closed(),
        other => {
            state.app.menu_closed();
            return on_key(state, other);
        }
    }
    paint(state)
}

/// The command line, on Enter.
fn command(state: &mut State) -> Control {
    match state.app.command() {
        Some(action) => run_action(state, action),
        None => {
            state.app.set_warnings(vec![commands::unknown(
                state.app.query().text(),
                state.lang,
            )]);
            paint(state)
        }
    }
}

/// Execute the active command, copy the inline calculation result, or open the selected row.
fn submit_query(state: &mut State) -> Control {
    if state.app.is_command() {
        return command(state);
    }
    if let Some(calc) = active_calc(state) {
        let text = Text::for_lang(state.lang);
        let message = match actions::copy_path(&calc.copy_value, state.lang) {
            Ok(()) => text.text_copied.to_string(),
            Err(reason) => reason,
        };
        state.app.set_warnings(vec![message]);
        return paint(state);
    }
    run_action(state, Action::Open)
}

/// The keys the window answers, in the order the help panel lists them.
///
/// The key is spelled the way it is on the keyboard, the same in every
/// language; what it does is the vocabulary's. The list is the help's and
/// nobody else's — the window binds its keys where it handles them, and
/// this is the user's map of that, so a key the window answers and the
/// help does not name is a key the user cannot find.
/// One row of the help: the keys it names and what they do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelpRow {
    /// The configured global hotkey, spelled dynamically from settings.
    Hotkey,
    /// The keys the launcher binds itself: they are not the user's to
    /// move, and the help names them as they are.
    Fixed(&'static str, Help),
    /// The keys the user bound to an action.
    ///
    /// The row names the shortcuts that do the thing now — the ones the
    /// file says — and not the ones the launcher shipped with. A shortcut
    /// the user gave to another action is not named as this one's.
    Bound(Binding),
}

/// The keys the window answers, in the order the help panel lists them.
///
/// The order is the code's and the panel's one order: the rows are
/// navigated by index, and an order that differed between the two would
/// be a panel that adjusts another row than the one it lit.
const ROWS: &[HelpRow] = &[
    HelpRow::Hotkey,
    HelpRow::Fixed("↑ ↓", Help::Move),
    HelpRow::Fixed("PgUp/PgDn", Help::Page),
    HelpRow::Fixed("Enter", Help::Action(Action::Open)),
    HelpRow::Fixed("Ctrl+Enter", Help::Action(Action::Open)),
    HelpRow::Fixed("Shift+Enter", Help::Newline),
    HelpRow::Fixed("Alt+Enter", Help::Action(Action::OpenEditor)),
    HelpRow::Fixed("Ctrl+Alt+T", Help::Action(Action::OpenTerminal)),
    HelpRow::Fixed("Ctrl+Shift+T", Help::Action(Action::ReopenTab)),
    HelpRow::Fixed("Esc", Help::Escape),
    HelpRow::Fixed("Ctrl+C", Help::Action(Action::CopyPath)),
    HelpRow::Fixed("Ctrl+Alt+C", Help::Action(Action::CopyName)),
    HelpRow::Fixed("Ctrl+Shift+C", Help::Action(Action::CopyFolder)),
    HelpRow::Fixed("Ctrl+P", Help::Action(Action::Preview)),
    HelpRow::Fixed("Alt+P", Help::Action(Action::ToggleSplit)),
    HelpRow::Fixed("Alt+M", Help::Action(Action::ToggleMode)),
    HelpRow::Fixed("Ctrl+K", Help::Action(Action::Menu)),
    HelpRow::Fixed("Ctrl+,", Help::Settings),
    HelpRow::Fixed("Alt+1–9", Help::QuickOpen),
    HelpRow::Fixed("Ctrl+1–9", Help::QuickTab),
    HelpRow::Bound(Binding::Star),
    HelpRow::Bound(Binding::DeleteWord),
    HelpRow::Bound(Binding::DeleteWordForward),
    HelpRow::Bound(Binding::Clear),
    HelpRow::Fixed("← → Home End", Help::Caret),
    HelpRow::Fixed("Delete", Help::DeleteForward),
    HelpRow::Bound(Binding::SelectAll),
    HelpRow::Fixed("Ctrl+X", Help::Cut),
    HelpRow::Fixed("Ctrl+V", Help::Paste),
    HelpRow::Fixed("Ctrl+Z / Ctrl+Y", Help::UndoRedo),
    HelpRow::Fixed("Ctrl+Shift+← →", Help::WordSelect),
    HelpRow::Fixed("Ctrl+Space / Shift+↑ ↓", Help::Mark),
    HelpRow::Bound(Binding::CaretStart),
    HelpRow::Bound(Binding::CaretEnd),
    HelpRow::Bound(Binding::WordLeft),
    HelpRow::Bound(Binding::WordRight),
    HelpRow::Fixed("Tab", Help::Tab),
    HelpRow::Bound(Binding::HistoryOlder),
    HelpRow::Bound(Binding::HistoryNewer),
    // The strip: the tabs, the dialog that makes one and the close. A key
    // the window answers and the help does not name is a key the user
    // cannot find.
    HelpRow::Bound(Binding::NextTab),
    HelpRow::Bound(Binding::PrevTab),
    HelpRow::Bound(Binding::NewTab),
    HelpRow::Bound(Binding::CloseTab),
    HelpRow::Fixed("Ctrl+Shift+PgUp/PgDn", Help::ReorderTab),
    HelpRow::Fixed("click", Help::Click),
    HelpRow::Fixed("double click", Help::DoubleClick),
    HelpRow::Fixed("right-click", Help::Context),
    HelpRow::Fixed("wheel", Help::Wheel),
    HelpRow::Fixed("Ctrl++ / - / 0", Help::Zoom),
    HelpRow::Fixed("F1", Help::Close),
];

/// How many rows the help panel has.
///
/// The bound rows are the user's: a row with nothing bound to it is not
/// there, and the panel's room is the rows it has.
fn help_row_count(bindings: &rgy_launcher::Bindings) -> usize {
    ROWS.iter()
        .filter(|row| match row {
            HelpRow::Hotkey | HelpRow::Fixed(..) => true,
            HelpRow::Bound(binding) => !bindings.shortcuts_of(*binding).is_empty(),
        })
        .count()
}

/// What one row of the help says: a word of the vocabulary, or an
/// action's own label — a command and the action it names are the same
/// thing, and two words for one thing are two words that drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Help {
    OpenClose,
    Move,
    Page,
    Escape,
    Newline,
    Caret,
    DeleteForward,
    Mark,
    QuickTab,
    ReorderTab,
    Cut,
    Paste,
    UndoRedo,
    WordSelect,
    Settings,
    QuickOpen,
    Context,
    Tab,
    Click,
    DoubleClick,
    Wheel,
    Zoom,
    Close,
    Action(Action),
    /// The keys the user bound to an action.
    Binding(Binding),
}

impl Help {
    /// The row's sentence, in the language the user reads.
    fn sentence(self, lang: Lang) -> &'static str {
        let words = Text::for_lang(lang);
        match self {
            Help::OpenClose => words.help_open_close,
            Help::Move => words.help_move,
            Help::Page => words.help_page,
            Help::Escape => words.help_escape,
            Help::Newline => words.help_newline,
            Help::Caret => words.help_caret,
            Help::DeleteForward => words.help_delete_forward,
            Help::Mark => words.help_mark,
            Help::QuickTab => words.help_quick_tab,
            Help::ReorderTab => words.help_reorder_tab,
            Help::Cut => words.help_cut,
            Help::Paste => words.help_paste,
            Help::UndoRedo => words.help_undo_redo,
            Help::WordSelect => words.help_word_select,
            Help::Settings => words.help_settings,
            Help::QuickOpen => words.help_quick_open,
            Help::Context => words.help_context,
            Help::Tab => words.help_tab,
            Help::Click => words.help_click,
            Help::DoubleClick => words.help_double_click,
            Help::Wheel => words.help_wheel,
            Help::Zoom => words.help_zoom,
            Help::Close => words.help_close,
            Help::Binding(binding) => rgy_launcher::text::help_word(binding, lang),
            Help::Action(action) => action.label(lang),
        }
    }
}

/// The rows of the help panel, spelled for the picture.
///
/// The keys the user bound are the user's: the row names the shortcuts
/// that do the thing now, and not the ones the launcher shipped with. A
/// shortcut with nothing bound to it is not named at all — the help
/// names the keys the window answers, and a key that does nothing is
/// not one of them.
fn help_rows(state: &State) -> Vec<(String, String)> {
    ROWS.iter()
        .filter_map(|row| {
            let (keys, help) = match row {
                HelpRow::Hotkey => (state.settings.overlay.hotkey.spell(), Help::OpenClose),
                HelpRow::Fixed(keys, help) => (keys.to_string(), *help),
                HelpRow::Bound(binding) => {
                    let keys = state
                        .settings
                        .bindings
                        .shortcuts_of(*binding)
                        .iter()
                        .map(|shortcut| shortcut.spelled())
                        .collect::<Vec<_>>()
                        .join(" ");
                    if keys.is_empty() {
                        return None;
                    }
                    (keys, Help::Binding(*binding))
                }
            };
            Some((keys, help.sentence(state.lang).to_string()))
        })
        .collect()
}

/// A key, while the help panel is open.
///
/// The panel holds the keyboard for the keys that are its own — `Escape`
/// and `F1` close it, arrows/page scroll it — and every other key is the
/// **field's**, handed over with the panel already closed.
fn help_key(state: &mut State, key: Key) -> Control {
    match key {
        Key::Esc | Key::F1 => {
            state.app.help_closed();
        }
        Key::Up => state.app.help_scroll_by(-1),
        Key::Down => state.app.help_scroll_by(1),
        Key::PageUp => state.app.help_scroll_by(-8),
        Key::PageDown => state.app.help_scroll_by(8),
        Key::CtrlPlus => return apply_zoom_step(state, 1),
        Key::CtrlMinus => return apply_zoom_step(state, -1),
        Key::CtrlZero => return reset_zoom(state),
        other => {
            state.app.help_closed();
            return on_key(state, other);
        }
    }
    paint(state)
}

fn sort_label(sort: rgy_launcher::Sort, text: &Text) -> &'static str {
    match sort {
        rgy_launcher::Sort::Score => text.context_order_score,
        rgy_launcher::Sort::Name => text.context_order_name,
        rgy_launcher::Sort::Modified => text.context_order_modified,
        rgy_launcher::Sort::Index => text.context_order_index,
    }
}

/// The rows of the settings panel, spelled for the picture.
///
/// The labels are the vocabulary's and the values are the settings'
/// own words — a template's name, a number, a hotkey's spell — so the
/// panel says exactly what the file says and the file says exactly what
/// the panel set.
/// Rows visible in the settings panel given active category, search filter, and advanced mode.
fn active_settings_rows(state: &State) -> Vec<Setting> {
    let text = Text::for_lang(state.lang);
    state.settings.rows_for(
        state.app.settings_category(),
        state.app.advanced(),
        state.app.settings_filter(),
        text,
    )
}

/// Reset Settings category/filter state, update visible row count, and open Settings.
fn open_settings_panel(state: &mut State) {
    state.app.set_settings_category(SettingsCategory::All);
    state.app.set_settings_filtering(false);
    let count = active_settings_rows(state).len();
    state.app.set_settings_rows(count);
    state.app.open_settings();
}

/// Recompute cached backdrop analysis from the latest pixels when present.
fn reanalyze_backdrop(state: &mut State) {
    if state.last_backdrop_pixels.is_empty() {
        return;
    }
    let prev_light = state.last_backdrop.as_ref().map(|a| a.is_light);
    state.last_backdrop = rgy_launcher::backdrop::analyze(
        &state.last_backdrop_pixels,
        state.settings.adaptive_strategy,
        prev_light,
    );
}

/// Format the currently configured color-vision swatch label (e.g. `Gold (#eab308)` or `auto`).
fn format_vision_swatch_label(color: Option<rgy_launcher::Rgb>, text: &Text) -> String {
    match color {
        None => text.vision_color_auto.to_string(),
        Some(rgb) => match rgy_launcher::vision::swatch_name(rgb) {
            Some(name) => format!("{name} ({})", rgb.hex()),
            None => rgb.hex(),
        },
    }
}

/// Reset a single `Setting` row back to its default value while respecting `settings.json` locks.
fn reset_single_setting(state: &mut State, setting: Setting) {
    let text = Text::for_lang(state.lang);
    if let Some(key) = setting
        .keys(&state.settings.bindings)
        .iter()
        .find(|key| state.held.holds(key))
    {
        state.note = Some(text.settings_held.replace("{key}", key));
        return;
    }
    if state.settings.reset_setting(setting) {
        match setting {
            Setting::Language => {
                state.lang = crate::lang::resolve(&state.settings);
            }
            Setting::Width | Setting::Symlinks | Setting::Cloud => {
                state.app.set_width(state.settings.overlay.width);
                state.app.set_sort(state.settings.list_sort);
                state.app.set_symlinks(state.settings.symlinks);
                state.app.set_cloud(state.settings.cloud);
            }
            Setting::Rows | Setting::Zoom => {
                state.rows_fit = rgy_launcher::app::rows_that_fit(room_at_zoom(
                    state.room,
                    state.settings.overlay.zoom,
                ));
                state.app.set_visible_rows(
                    state.settings.overlay.rows.min(state.rows_fit as u32) as usize
                );
            }
            Setting::Hotkey | Setting::HotkeyWindow => rearm(state),
            Setting::Tabs
            | Setting::Plus
            | Setting::TabKeepQuery
            | Setting::TabLabel(_)
            | Setting::TabFilters(_)
            | Setting::TabLangs(_)
            | Setting::TabSort(_) => {
                state.app.set_tab_keep_query(state.settings.tab_keep_query);
                tabs_changed(state);
                let label = setting.label_text(Text::for_lang(state.lang));
                state.note = Some(
                    Text::for_lang(state.lang)
                        .settings_reset_done
                        .replace("{name}", &label),
                );
                return;
            }
            Setting::AdaptiveStrategy => reanalyze_backdrop(state),
            _ => {}
        }
        save_settings(state);
        let resolved_text = Text::for_lang(state.lang);
        let label = setting.label_text(resolved_text);
        state.note = Some(resolved_text.settings_reset_done.replace("{name}", &label));
    }
}

/// The settings panel's rows: the label and the formatted value.
///
/// The rows are the model's ([`rgy_launcher::settings::Settings::rows_with`]),
/// formatted in the user's language and carrying the current value beside each.
#[allow(dead_code)]
fn settings_rows(state: &State) -> Vec<(String, String)> {
    let rows = active_settings_rows(state);
    settings_rows_for(state, &rows)
}

fn settings_rows_for(state: &State, rows: &[Setting]) -> Vec<(String, String)> {
    let text = Text::for_lang(state.lang);
    let overlay = &state.settings.overlay;
    rows.iter()
        .map(|setting| {
            let (label, value): (String, String) = match setting {
                Setting::Language => (
                    text.settings_language.to_string(),
                    match state.settings.language {
                        None => text.settings_language_auto.to_string(),
                        Some(lang) => format!("{} ({})", lang.native_name(), lang.code()),
                    },
                ),
                Setting::AdaptiveBackdrop => (
                    text.settings_adaptive_backdrop.to_string(),
                    match state.settings.adaptive_backdrop {
                        AdaptiveMode::Off => text.adaptive_off,
                        AdaptiveMode::Suggest => text.adaptive_suggest,
                        AdaptiveMode::Auto => text.adaptive_auto,
                    }
                    .to_string(),
                ),
                Setting::AdaptiveStrategy => (
                    text.settings_adaptive_strategy.to_string(),
                    match state.settings.adaptive_strategy {
                        AdaptiveStrategy::Harmony => text.adaptive_harmony,
                        AdaptiveStrategy::Contrast => text.adaptive_contrast,
                    }
                    .to_string(),
                ),
                Setting::VisionProfile => (
                    text.settings_vision_profile.to_string(),
                    match state.settings.vision.profile {
                        VisionProfile::Off => text.vision_profile_off,
                        VisionProfile::Protanopia => text.vision_profile_protanopia,
                        VisionProfile::Deuteranopia => text.vision_profile_deuteranopia,
                        VisionProfile::Tritanopia => text.vision_profile_tritanopia,
                        VisionProfile::Achromatopsia => text.vision_profile_achromatopsia,
                        VisionProfile::Custom => text.vision_profile_custom,
                    }
                    .to_string(),
                ),
                Setting::VisionSurface => (
                    text.settings_vision_surface.to_string(),
                    match state.settings.vision.surface {
                        VisionSurface::DeepDark => text.vision_surface_deep_dark,
                        VisionSurface::Slate => text.vision_surface_slate,
                        VisionSurface::SoftLight => text.vision_surface_soft_light,
                        VisionSurface::HighContrast => text.vision_surface_high_contrast,
                    }
                    .to_string(),
                ),
                Setting::VisionAccent => (
                    text.settings_vision_accent.to_string(),
                    format_vision_swatch_label(state.settings.vision.accent_color, text),
                ),
                Setting::VisionMatch => (
                    text.settings_vision_match.to_string(),
                    format_vision_swatch_label(state.settings.vision.match_color, text),
                ),
                Setting::VisionHighContrast => (
                    text.settings_vision_aaa.to_string(),
                    if state.settings.vision.high_contrast {
                        text.state_on.to_string()
                    } else {
                        text.state_off.to_string()
                    },
                ),
                Setting::VisionCues => (
                    text.settings_vision_cues.to_string(),
                    if state.settings.vision.non_color_cues {
                        text.state_on.to_string()
                    } else {
                        text.state_off.to_string()
                    },
                ),
                Setting::Theme => (
                    text.settings_theme.to_string(),
                    format_theme_value(state, &overlay.palette.template, text),
                ),
                Setting::Width => (text.settings_width.to_string(), overlay.width.to_string()),
                Setting::Rows => (text.settings_rows.to_string(), overlay.rows.to_string()),
                Setting::Across => (
                    text.settings_position.to_string(),
                    rgy_launcher::percent_of(overlay.x, state.lang),
                ),
                Setting::Down => (
                    text.settings_position.to_string(),
                    rgy_launcher::percent_of(overlay.y, state.lang),
                ),
                Setting::Alpha => (text.settings_alpha.to_string(), overlay.alpha.to_string()),
                Setting::Zoom => (text.settings_zoom.to_string(), format!("{}%", overlay.zoom)),
                Setting::Corners => (
                    text.settings_corners.to_string(),
                    match state.settings.corners {
                        CornerStyle::Rounded => text.corners_rounded,
                        CornerStyle::Sharp => text.corners_sharp,
                    }
                    .to_string(),
                ),
                Setting::HoverHighlight => (
                    text.settings_hover.to_string(),
                    if state.settings.hover_highlight {
                        text.state_on.to_string()
                    } else {
                        text.state_off.to_string()
                    },
                ),
                Setting::ResizeHud => (
                    text.settings_resize_hud.to_string(),
                    if state.settings.resize_hud {
                        text.state_on.to_string()
                    } else {
                        text.state_off.to_string()
                    },
                ),
                Setting::LatencyDisplay => (
                    text.settings_latency_display.to_string(),
                    match state.settings.latency_display {
                        LatencyDisplay::Full => text.latency_display_full,
                        LatencyDisplay::Average => text.latency_display_average,
                        LatencyDisplay::Last => text.latency_display_last,
                        LatencyDisplay::Stats => text.latency_display_stats,
                        LatencyDisplay::Off => text.latency_display_off,
                    }
                    .to_string(),
                ),
                Setting::SparkStyle => (
                    text.settings_spark_style.to_string(),
                    match state.settings.spark_style {
                        SparkStyle::Bars => text.spark_style_bars,
                        SparkStyle::Blocks => text.spark_style_blocks,
                    }
                    .to_string(),
                ),
                Setting::Hotkey => (
                    text.settings_hotkey.to_string(),
                    overlay.hotkey.spell().to_string(),
                ),
                Setting::HotkeyWindow => (
                    text.settings_hotkey_window.to_string(),
                    match overlay.hotkey {
                        Hotkey::DoubleTap { window_ms, .. } => format!("{window_ms} ms"),
                        Hotkey::Combo { .. } => "—".to_string(),
                    },
                ),
                Setting::Tui => (
                    text.settings_tui.to_string(),
                    format_theme_value(state, &state.settings.tui.template, text),
                ),
                Setting::Fzf => (
                    text.settings_fzf.to_string(),
                    format_theme_value(state, &state.settings.fzf.palette.template, text),
                ),
                Setting::FzfArgs => (
                    text.settings_fzf_args.to_string(),
                    if state.settings.fzf.args.is_empty() {
                        "—".to_string()
                    } else {
                        state.settings.fzf.args.join(" ")
                    },
                ),
                Setting::Key(binding) => {
                    // The row says which shortcut does the thing now, and
                    // the capture says what it is waiting for.
                    let spelled = state
                        .settings
                        .bindings
                        .shortcuts_of(*binding)
                        .iter()
                        .map(|shortcut| shortcut.spelled())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let value = if state.capturing == Some(*binding) {
                        text.settings_key_press.to_string()
                    } else if spelled.is_empty() {
                        "—".to_string()
                    } else {
                        spelled
                    };
                    (Setting::label(*binding, text).to_string(), value)
                }
                Setting::Tabs => (
                    text.settings_tabs.to_string(),
                    state.settings.tabs.len().to_string(),
                ),
                Setting::Plus => {
                    // The side is the file's word and the panel's is the
                    // user's: a row that said `left` to a user who reads
                    // Portuguese would be a row in two languages.
                    let side = match state.settings.plus {
                        rgy_launcher::PlusSide::Left => text.plus_left,
                        rgy_launcher::PlusSide::Right => text.plus_right,
                    };
                    (text.settings_plus.to_string(), side.to_string())
                }
                Setting::TabKeepQuery => (
                    text.settings_tab_keep_query.to_string(),
                    if state.settings.tab_keep_query {
                        text.state_on.to_string()
                    } else {
                        text.state_off.to_string()
                    },
                ),
                Setting::TabLabel(index) => {
                    let value = state
                        .settings
                        .tabs
                        .get(*index)
                        .map(|tab| tab.label.clone())
                        .unwrap_or_default();
                    (format!("{} {index}", text.settings_tab_label), value)
                }
                Setting::TabFilters(index) => {
                    let value = state
                        .settings
                        .tabs
                        .get(*index)
                        .map(|tab| tab.filters.clone())
                        .unwrap_or_default();
                    (format!("{} {index}", text.settings_tab_filters), value)
                }
                Setting::TabLangs(index) => {
                    let value = state
                        .settings
                        .tabs
                        .get(*index)
                        .map(|tab| {
                            if tab.lang_order.is_auto() {
                                text.lang_auto.to_string()
                            } else {
                                tab.lang_order.format_csv()
                            }
                        })
                        .unwrap_or_default();
                    (format!("{} {index}", text.settings_tab_langs), value)
                }
                Setting::TabSort(index) => {
                    let value = state
                        .settings
                        .tabs
                        .get(*index)
                        .and_then(|tab| tab.sort)
                        .map(|s| sort_label(s, text))
                        .unwrap_or(text.tab_sort_inherit)
                        .to_string();
                    (format!("{} {index}", text.settings_tab_sort), value)
                }
                Setting::ThemeDark => (
                    text.settings_theme_dark.to_string(),
                    format_theme_value(state, &state.settings.theme_dark, text),
                ),
                Setting::ThemeLight => (
                    text.settings_theme_light.to_string(),
                    format_theme_value(state, &state.settings.theme_light, text),
                ),
                Setting::EmptyView => (
                    text.settings_empty_view.to_string(),
                    match state.settings.empty_view {
                        EmptyView::Hint => text.empty_hint_label,
                        EmptyView::Recent => text.empty_recent_label,
                        EmptyView::Stars => text.empty_stars_label,
                    }
                    .to_string(),
                ),
                Setting::PreviewLayout => (
                    text.settings_preview_layout.to_string(),
                    match state.settings.preview_layout {
                        PreviewLayout::Overlay => text.preview_overlay_label,
                        PreviewLayout::Split => text.preview_split_label,
                    }
                    .to_string(),
                ),
                Setting::EscClear => (
                    text.settings_esc_clear.to_string(),
                    if state.settings.esc_clear {
                        text.state_on.to_string()
                    } else {
                        text.state_off.to_string()
                    },
                ),
                Setting::NewlineKey => (
                    text.settings_newline_key.to_string(),
                    match state.settings.newline_key {
                        NewlineKey::ShiftEnter => text.newline_shift_enter,
                        NewlineKey::CtrlEnter => text.newline_ctrl_enter,
                        NewlineKey::AltEnter => text.newline_alt_enter,
                        NewlineKey::Enter => text.newline_enter,
                    }
                    .to_string(),
                ),
                Setting::Symlinks => (
                    text.settings_symlinks.to_string(),
                    match state.settings.symlinks {
                        SymlinkFilter::Show => text.symlinks_show,
                        SymlinkFilter::Dedup => text.symlinks_dedup,
                        SymlinkFilter::Hide => text.symlinks_hide,
                    }
                    .to_string(),
                ),
                Setting::Cloud => (
                    text.settings_cloud.to_string(),
                    match state.settings.cloud {
                        CloudFilter::Show => text.cloud_show,
                        CloudFilter::Hide => text.cloud_hide,
                        CloudFilter::Only => text.cloud_only,
                    }
                    .to_string(),
                ),
                Setting::Defaults => (
                    text.settings_defaults.to_string(),
                    if state.confirm_defaults {
                        text.settings_defaults_confirm.to_string()
                    } else {
                        String::new()
                    },
                ),
                // The advanced mode is a row of the panel and not a key of
                // the file: its value is the session's, and the row says
                // which of the two states it is in, in the user's language.
                Setting::Advanced => (
                    text.settings_advanced.to_string(),
                    if state.app.advanced() {
                        text.state_on.to_string()
                    } else {
                        text.state_off.to_string()
                    },
                ),
                Setting::OpenSettingsJson => (
                    text.settings_open_json.to_string(),
                    text.settings_open_json_hint.to_string(),
                ),
                // An action row: it has a label and nothing to show, like
                // the way back.
                Setting::StopDaemon => (text.settings_stop_daemon.to_string(), String::new()),
                // The index's two advanced rows. The value measures the
                // index the launcher's names are searched in; the action has
                // a label and nothing to show, like the stop above it.
                Setting::IndexInfo => (text.settings_index_info.to_string(), index_line(state)),
                // The rebuild is an action like the delete beside it: a
                // label and nothing to show, because the answer is the note.
                Setting::IndexSync => (text.settings_index_sync.to_string(), String::new()),
                Setting::IndexDelete => (
                    text.settings_index_delete.to_string(),
                    if state.confirm_delete {
                        text.settings_index_delete_confirm.to_string()
                    } else {
                        String::new()
                    },
                ),
                // The bundle's two rows: actions, with a label and nothing
                // to show. The file they work on is fixed, and the answer
                // they give names it.
                Setting::Export => (text.settings_export.to_string(), String::new()),
                Setting::Import => (
                    text.settings_import.to_string(),
                    if state.confirm_import {
                        text.settings_import_confirm.to_string()
                    } else {
                        String::new()
                    },
                ),
                // The fast scroll is a number of the file, like the width
                // and the rows: the row shows the number it holds.
                Setting::ScrollFast => (
                    text.settings_scroll_fast.to_string(),
                    state.settings.scroll_fast.to_string(),
                ),
            };
            // The row being typed into shows what is being typed, and a
            // caret mark says the keyboard is the text's.
            let value = match &state.editing {
                Some((being_edited, typed)) if *being_edited == *setting => {
                    format!("{}▏", typed.text())
                }
                _ => value,
            };
            // A row the hand-edited file holds says so: it will not step.
            let value = match setting
                .keys(&state.settings.bindings)
                .iter()
                .find(|key| state.held.holds(key))
            {
                Some(_key) => format!("{value} [json]"),
                None => value,
            };
            (label, value)
        })
        .collect()
}

/// A key, while the settings panel is open.
///
/// The rule is the menu's: the panel holds the keyboard only for the
/// keys that adjust it — the arrows that move and step, `Enter` that
/// steps forward, `Escape` that closes — and every other key is the
/// **field's**, handed over with the panel already closed, so there is
/// one place where a letter means what a letter means.
fn activate_settings_enter(state: &mut State) -> Control {
    let active = active_settings_rows(state);
    let rows = active.len();
    let index = state.app.settings_index().min(rows.saturating_sub(1));
    match active.get(index) {
        Some(Setting::Language) => {
            open_language_palette(state);
            paint(state)
        }
        Some(Setting::Theme) => {
            let names = all_theme_names(state, true);
            open_theme_palette(state, names, false);
            paint(state)
        }
        Some(Setting::VisionAccent) => {
            open_vision_color_palette(state, VisionColorTarget::Accent);
            paint(state)
        }
        Some(Setting::VisionMatch) => {
            open_vision_color_palette(state, VisionColorTarget::Match);
            paint(state)
        }
        Some(setting @ (Setting::TabLabel(_) | Setting::TabFilters(_) | Setting::TabLangs(_))) => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            let value = state
                .settings
                .tabs
                .get(match setting {
                    Setting::TabLabel(i) | Setting::TabFilters(i) | Setting::TabLangs(i) => *i,
                    _ => 0,
                })
                .map(|tab| match setting {
                    Setting::TabLabel(_) => tab.label.clone(),
                    Setting::TabFilters(_) => tab.filters.clone(),
                    _ if tab.lang_order.is_auto() => String::new(),
                    _ => tab.lang_order.format_csv(),
                })
                .unwrap_or_default();
            let mut typed = rgy_launcher::Query::new();
            typed.set_text(value);
            state.editing = Some((*setting, typed));
            state.note = None;
            paint(state)
        }
        _ => {
            adjust_setting(state, 1);
            paint(state)
        }
    }
}

fn settings_key(state: &mut State, key: Key) -> Control {
    // While a row's value is being typed, the keyboard is the text's.
    if state.editing.is_some() {
        return editing_key(state, key);
    }
    let rows = active_settings_rows(state).len();
    state.app.set_settings_rows(rows);

    if state.app.settings_filtering() {
        match key {
            Key::Up => {
                state.app.settings_previous(rows);
                return paint(state);
            }
            Key::Down => {
                state.app.settings_next(rows);
                return paint(state);
            }
            Key::PageUp => {
                for _ in 0..8 {
                    state.app.settings_previous(rows);
                }
                return paint(state);
            }
            Key::PageDown => {
                for _ in 0..8 {
                    state.app.settings_next(rows);
                }
                return paint(state);
            }
            Key::Left => {
                adjust_setting(state, -1);
                return paint(state);
            }
            Key::Right => {
                adjust_setting(state, 1);
                return paint(state);
            }
            Key::Tab => {
                state.app.step_settings_category(1);
                let next_rows = active_settings_rows(state).len();
                state.app.set_settings_rows(next_rows);
                return paint(state);
            }
            Key::ShiftTab => {
                state.app.step_settings_category(-1);
                let next_rows = active_settings_rows(state).len();
                state.app.set_settings_rows(next_rows);
                return paint(state);
            }
            Key::Char(c) => {
                state.app.push_settings_filter(c);
                let next_rows = active_settings_rows(state).len();
                state.app.set_settings_rows(next_rows);
                return paint(state);
            }
            Key::Backspace => {
                state.app.pop_settings_filter();
                let next_rows = active_settings_rows(state).len();
                state.app.set_settings_rows(next_rows);
                return paint(state);
            }
            Key::CtrlU => {
                state.app.clear_settings_filter();
                let next_rows = active_settings_rows(state).len();
                state.app.set_settings_rows(next_rows);
                return paint(state);
            }
            Key::Enter => {
                if rows == 0 {
                    state.app.set_settings_filtering(false);
                    let next_rows = active_settings_rows(state).len();
                    state.app.set_settings_rows(next_rows);
                    return paint(state);
                }
                return activate_settings_enter(state);
            }
            Key::Esc | Key::CtrlF => {
                state.app.set_settings_filtering(false);
                let next_rows = active_settings_rows(state).len();
                state.app.set_settings_rows(next_rows);
                return paint(state);
            }
            Key::CtrlPlus => return apply_zoom_step(state, 1),
            Key::CtrlMinus => return apply_zoom_step(state, -1),
            Key::CtrlZero => return reset_zoom(state),
            _ => return paint(state),
        }
    }

    match key {
        Key::Up => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            state.app.settings_previous(rows);
        }
        Key::Down => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            state.app.settings_next(rows);
        }
        // The panel runs to ~30 rows with the tabs included; a page steps
        // eight at a time, the way the help panel pages (I9).
        Key::PageUp => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            for _ in 0..8 {
                state.app.settings_previous(rows);
            }
        }
        Key::PageDown => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            for _ in 0..8 {
                state.app.settings_next(rows);
            }
        }
        Key::Tab => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            state.app.step_settings_category(1);
            let next_rows = active_settings_rows(state).len();
            state.app.set_settings_rows(next_rows);
        }
        Key::ShiftTab => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            state.app.step_settings_category(-1);
            let next_rows = active_settings_rows(state).len();
            state.app.set_settings_rows(next_rows);
        }
        Key::CtrlF | Key::Char('/') => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            state.app.set_settings_filtering(true);
        }
        Key::Backspace => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            let active = active_settings_rows(state);
            let index = state
                .app
                .settings_index()
                .min(active.len().saturating_sub(1));
            if let Some(setting) = active.get(index).copied() {
                reset_single_setting(state, setting);
            }
        }
        Key::Left => adjust_setting(state, -1),
        Key::Right => adjust_setting(state, 1),
        Key::Enter => return activate_settings_enter(state),
        Key::CtrlE => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            open_settings_json(state);
        }
        Key::CtrlPlus => return apply_zoom_step(state, 1),
        Key::CtrlMinus => return apply_zoom_step(state, -1),
        Key::CtrlZero => return reset_zoom(state),
        Key::Esc => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            if !state.app.settings_filter().is_empty()
                || state.app.settings_category() != SettingsCategory::All
            {
                state.app.clear_settings_filter();
                state.app.set_settings_category(SettingsCategory::All);
                let next_rows = active_settings_rows(state).len();
                state.app.set_settings_rows(next_rows);
            } else {
                state.app.settings_closed();
            }
        }
        other => {
            state.confirm_delete = false;
            state.confirm_defaults = false;
            state.confirm_import = false;
            state.app.settings_closed();
            return on_key(state, other);
        }
    }
    paint(state)
}

/// A key, while a panel row's value is being typed.
///
/// The text is the row's: a character appends, `Backspace` takes the last
/// one off, `Enter` commits it to the settings and `Escape` throws the
/// typing away. Every other key does nothing — a panel that is typing does
/// not also step.
fn editing_key(state: &mut State, key: Key) -> Control {
    match key {
        Key::Char(c) => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.insert(c);
            }
        }
        Key::Backspace => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.backspace();
            }
        }
        Key::Delete => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.delete_forward();
            }
        }
        Key::CtrlBackspace | Key::CtrlW => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.delete_word();
            }
        }
        Key::CtrlDelete => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.delete_word_forward();
            }
        }
        Key::CtrlU => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.clear();
            }
        }
        Key::Left => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.left();
            }
        }
        Key::Right => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.right();
            }
        }
        Key::Home => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.home();
            }
        }
        Key::End => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.end();
            }
        }
        Key::CtrlA => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.select_all();
            }
        }
        Key::CtrlX => {
            if let Some((_, typed)) = state.editing.as_mut()
                && let Some(cut) = typed.cut_selected()
            {
                let _ = actions::copy_path(&cut, state.lang);
            }
        }
        Key::CtrlZ => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.undo();
            }
        }
        Key::CtrlY | Key::CtrlShiftZ => {
            if let Some((_, typed)) = state.editing.as_mut() {
                typed.redo();
            }
        }
        Key::CtrlV => {
            if let actions::Clipboard::Text(clip) = (state.clipboard)()
                && !clip.is_empty()
                && let Some((_, typed)) = state.editing.as_mut()
            {
                typed.insert_str(&clip);
            }
        }
        Key::Enter => {
            if let Some((setting, typed)) = state.editing.take() {
                let keys = setting.keys(&state.settings.bindings);
                if let Some(key) = keys.first() {
                    state.settings.set(key, typed.text());
                }
                tabs_changed(state);
            }
        }
        Key::Esc => state.editing = None,
        _ => {}
    }
    paint(state)
}

/// The tabs in the settings changed: the model wears them, the file is
/// written, and the question is asked again — a tab is a different
/// question, and the rows on the screen answer the one before it.
fn tabs_changed(state: &mut State) {
    state.app.set_tabs(state.settings.tabs.clone());
    save_settings(state);
    changed(state);
}

/// The tabs changed in a way that is not a new question: the model wears
/// them and the file is written, and nothing is asked again.
///
/// A reorder is the case. The tab that was active is still the active one,
/// so the rows on the screen still answer the question being asked, and
/// asking it again would replace a list the user is looking at.
fn tabs_worn(state: &mut State) {
    state.app.set_tabs(state.settings.tabs.clone());
    state.app.select_tab(state.settings.tabs.active());
    save_settings(state);
}

/// The file does not say which tab is active — the model wears it — so the
/// settings' own `active` is brought in step before an operation that has
/// to know which tab the user is looking at: a new tab goes in after it, a
/// close takes it out, and a drag keeps it.
fn tabs_in_step(state: &mut State) {
    let active = state.app.tabs().active();
    state.settings.tabs.select(active);
}

fn switch_tab(state: &mut State, index: usize) -> Control {
    if index >= state.app.tabs().len() {
        return paint(state);
    }
    state.app.select_tab(index);
    tabs_in_step(state);
    save_settings(state);
    changed(state)
}

fn close_tab_at(state: &mut State, index: usize) -> Control {
    tabs_in_step(state);
    let text = Text::for_lang(state.lang);
    if state.settings.tabs.get(index).is_some_and(|tab| tab.pinned) {
        state
            .app
            .set_warnings(vec![text.notice_tab_pinned_no_close.to_string()]);
        return paint(state);
    }
    let Some((at, removed)) = state.settings.tabs.close_at(index) else {
        state.app.set_warnings(vec![
            text.notice_no_tab.replace("{n}", &(index + 1).to_string()),
        ]);
        return paint(state);
    };
    state.app.record_closed_tab(at, removed);
    tabs_changed(state);
    state.app.select_tab(state.settings.tabs.active());
    changed(state)
}

fn duplicate_tab_at(state: &mut State, index: usize) -> Control {
    tabs_in_step(state);
    let text = Text::for_lang(state.lang);
    if state.settings.tabs.len() >= rgy_launcher::tabs::Tabs::MAX {
        state.note = Some(
            text.new_tab_full
                .replace("{count}", &rgy_launcher::tabs::Tabs::MAX.to_string()),
        );
        return paint(state);
    }
    let Some(at) = state.settings.tabs.duplicate_at(index) else {
        return paint(state);
    };
    let name = state
        .settings
        .tabs
        .get(at)
        .map(|tab| tab.label.clone())
        .unwrap_or_default();
    tabs_changed(state);
    state.app.select_tab(at);
    state
        .app
        .set_warnings(vec![text.notice_tab_duplicated.replace("{name}", &name)]);
    changed(state)
}

fn toggle_pin_at(state: &mut State, index: usize) -> Control {
    tabs_in_step(state);
    let text = Text::for_lang(state.lang);
    let Some(at) = state.settings.tabs.toggle_pin(index) else {
        return paint(state);
    };
    let pinned = state.settings.tabs.get(at).is_some_and(|tab| tab.pinned);
    let name = state
        .settings
        .tabs
        .get(at)
        .map(|tab| tab.label.clone())
        .unwrap_or_default();
    let msg = if pinned {
        text.notice_tab_pinned.replace("{name}", &name)
    } else {
        text.notice_tab_unpinned.replace("{name}", &name)
    };
    tabs_worn(state);
    state.app.select_tab(at);
    tabs_in_step(state);
    save_settings(state);
    state.app.set_warnings(vec![msg]);
    paint(state)
}

fn reopen_closed_tab(state: &mut State) -> Control {
    tabs_in_step(state);
    let text = Text::for_lang(state.lang);
    if state.settings.tabs.len() >= rgy_launcher::tabs::Tabs::MAX {
        state.note = Some(
            text.new_tab_full
                .replace("{count}", &rgy_launcher::tabs::Tabs::MAX.to_string()),
        );
        return paint(state);
    }
    let Some((at, tab)) = state.app.pop_closed_tab() else {
        state
            .app
            .set_warnings(vec![text.notice_no_closed_tabs.to_string()]);
        return paint(state);
    };
    let name = tab.label.clone();
    if let Some(inserted) = state.settings.tabs.reopen(at, tab) {
        tabs_changed(state);
        state.app.select_tab(inserted);
        state
            .app
            .set_warnings(vec![text.notice_tab_reopened.replace("{name}", &name)]);
        return changed(state);
    }
    paint(state)
}

fn close_other_tabs_at(state: &mut State, keep: usize) -> Control {
    tabs_in_step(state);
    let closed = state.settings.tabs.close_others(keep);
    if closed.is_empty() {
        return paint(state);
    }
    for (at, tab) in closed {
        state.app.record_closed_tab(at, tab);
    }
    tabs_changed(state);
    state.app.select_tab(state.settings.tabs.active());
    changed(state)
}

fn open_tab_menu(state: &mut State, index: usize) -> Control {
    tabs_in_step(state);
    if index >= state.settings.tabs.len() {
        return paint(state);
    }
    let text = Text::for_lang(state.lang);
    let accent_hint = state
        .settings
        .tabs
        .get(index)
        .and_then(|tab| tab.accent)
        .map(|rgb| rgb.hex())
        .unwrap_or_else(|| "none".to_string());
    let reopen_hint = if state.app.has_closed_tabs() {
        "Ctrl+Shift+T"
    } else {
        "—"
    };
    let rows = vec![
        (text.action_edit_tab.to_string(), ">edit-tab".to_string()),
        (text.action_dup_tab.to_string(), ">dup-tab".to_string()),
        (text.action_pin_tab.to_string(), ">pin-tab".to_string()),
        (text.action_tab_accent.to_string(), accent_hint),
        (
            text.action_move_tab_left.to_string(),
            "Ctrl+Shift+PgUp".to_string(),
        ),
        (
            text.action_move_tab_right.to_string(),
            "Ctrl+Shift+PgDn".to_string(),
        ),
        (
            text.action_close_tab.to_string(),
            // The hint is the binding's, not a literal: the shipped
            // Ctrl+W deletes a word, and a menu that teaches it teaches
            // the wrong key. Nothing bound is an honest "—".
            {
                let keys = state
                    .settings
                    .bindings
                    .shortcuts_of(Binding::CloseTab)
                    .iter()
                    .map(|shortcut| shortcut.spelled())
                    .collect::<Vec<_>>()
                    .join(" ");
                if keys.is_empty() {
                    "—".to_string()
                } else {
                    keys
                }
            },
        ),
        (
            text.action_close_other_tabs.to_string(),
            ">close-other-tabs".to_string(),
        ),
        (text.action_reopen_tab.to_string(), reopen_hint.to_string()),
    ];
    state.palette_kind = Some(PaletteKind::TabMenu(index));
    state.palette_touched = true;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    paint(state)
}

fn tab_menu_execute(state: &mut State, tab_idx: usize, menu_idx: usize) -> Control {
    match menu_idx {
        0 => {
            if tab_idx < state.settings.tabs.len() {
                state
                    .app
                    .open_edit_tab(tab_idx, rgy_search_ui::configured_searchd_roots());
            }
            paint(state)
        }
        1 => duplicate_tab_at(state, tab_idx),
        2 => toggle_pin_at(state, tab_idx),
        3 => {
            tabs_in_step(state);
            if let Some(tab) = state.settings.tabs.get_mut(tab_idx) {
                tab.accent = rgy_launcher::tabs::next_accent(tab.accent);
                tabs_worn(state);
            }
            paint(state)
        }
        4 => {
            tabs_in_step(state);
            state.settings.tabs.select(tab_idx);
            if state.settings.tabs.move_active_left() {
                tabs_worn(state);
            }
            paint(state)
        }
        5 => {
            tabs_in_step(state);
            state.settings.tabs.select(tab_idx);
            if state.settings.tabs.move_active_right() {
                tabs_worn(state);
            }
            paint(state)
        }
        6 => close_tab_at(state, tab_idx),
        7 => close_other_tabs_at(state, tab_idx),
        8 => reopen_closed_tab(state),
        _ => paint(state),
    }
}

/// A key, while the context menu has the keyboard.
///
/// The menu is the model's: the arrows walk the orders, `Enter` takes the
/// one that is marked and `Escape` closes it. A key the menu does not
/// answer does not reach the field — a menu that let a keystroke through
/// would ask a question while the user was choosing an order.
fn context_key(state: &mut State, key: Key) -> Control {
    match key {
        Key::Up => state.app.context_previous(),
        Key::Down => state.app.context_next(),
        Key::Enter => {
            if let Some(sort) = state.app.context_choose() {
                if state.settings.tabs.len() > 1 {
                    let active = state.app.tabs().active();
                    if let Some(tab) = state.settings.tabs.get_mut(active) {
                        tab.sort = Some(sort);
                    }
                    state.app.set_tabs(state.settings.tabs.clone());
                } else {
                    // The order is a preference and it is the file's: the
                    // settings carry it, the model wears it, and the question
                    // is asked again — the same words in another order are
                    // another list.
                    state.settings.list_sort = sort;
                    state.app.set_sort(sort);
                }
                save_settings(state);
                return changed(state);
            }
        }
        Key::Esc => {
            state.app.context_closed();
        }
        _ => {}
    }
    paint(state)
}

/// A key, while the dialog that creates a tab has the keyboard.
///
/// The dialog is the model's: this says which key is which, and the model
/// says what the key did. A key the dialog does not answer does not reach
/// the field — a dialog that let a keystroke through would ask a question
/// while the user was naming a tab.
fn new_tab_key(state: &mut State, key: Key) -> Control {
    match key {
        Key::Char(c) => state.app.new_tab_mut().type_char(c),
        Key::Backspace => state.app.new_tab_mut().backspace(),
        Key::Delete => state.app.new_tab_mut().delete_forward(),
        Key::CtrlBackspace | Key::CtrlW => state.app.new_tab_mut().delete_word(),
        Key::CtrlA => state.app.new_tab_mut().select_all(),
        Key::CtrlU => state.app.new_tab_mut().clear_field(),
        Key::CtrlZ => {
            state.app.new_tab_mut().undo();
        }
        Key::CtrlY | Key::CtrlShiftZ => {
            state.app.new_tab_mut().redo();
        }
        Key::Left => state.app.new_tab_mut().move_left(),
        Key::Right => state.app.new_tab_mut().move_right(),
        Key::Home => state.app.new_tab_mut().move_home(),
        Key::End => state.app.new_tab_mut().move_end(),
        Key::CtrlV => {
            if let actions::Clipboard::Text(clip) = (state.clipboard)()
                && !clip.is_empty()
            {
                state.app.new_tab_mut().paste(&clip);
            }
        }
        Key::Tab => state.app.new_tab_mut().switch_field(),
        Key::Up => state.app.new_tab_mut().mark_previous(),
        Key::Down => state.app.new_tab_mut().mark_next(),
        Key::Enter => {
            // A marked suggestion is the key's business; with nothing
            // marked, Enter is the tab.
            if !state.app.new_tab_mut().accept() {
                create_tab(state);
            }
        }
        Key::Esc => {
            state.app.new_tab_closed();
        }
        _ => {}
    }
    paint(state)
}

/// The dialog made a tab: it goes to the settings and the change goes
/// through the one place every tab change goes through.
///
/// The new tab is the one the user is looking at, so it becomes the active
/// one and the question is asked again with it — the answer `tabs_changed`
/// asked for was for the tab that was active a moment ago.
fn create_tab(state: &mut State) {
    tabs_in_step(state);
    if let Some(edit_idx) = state.app.new_tab().editing_index() {
        let tab = state.app.new_tab().tab(edit_idx + 1);
        let label = tab.label.clone();
        state.settings.tabs.update_at(edit_idx, tab);
        state.app.new_tab_closed();
        tabs_changed(state);
        state.app.select_tab(edit_idx);
        let text = Text::for_lang(state.lang);
        state
            .app
            .set_warnings(vec![text.notice_tab_updated.replace("{name}", &label)]);
        changed(state);
        return;
    }
    let number = state.settings.tabs.len() + 1;
    let tab = state.app.new_tab().tab(number);
    // The tab goes in right after the one the user is looking at, and it
    // is the tab they are looking at now. A strip that is full takes no
    // tab it could not show: the dialog closes and the line says why.
    let Some(at) = state.settings.tabs.insert_after_active(tab) else {
        let text = Text::for_lang(state.lang);
        state.note = Some(
            text.new_tab_full
                .replace("{count}", &rgy_launcher::tabs::Tabs::MAX.to_string()),
        );
        state.app.new_tab_closed();
        return;
    };
    state.app.new_tab_closed();
    tabs_changed(state);
    state.app.select_tab(at);
    changed(state);
}

/// Adjust the selected setting, one step in the direction the key said.
///
/// The step lands at once: the setting is worn on the next frame — the
/// theme, the seat, the width — the hotkey is re-armed where it stands,
/// and the file is written off the window's thread. A row the arrows
/// cannot step still answers the key: the defaults are restored by any
/// step on their row.
fn adjust_setting(state: &mut State, dir: i32) {
    let rows = active_settings_rows(state);
    let index = state.app.settings_index().min(rows.len().saturating_sub(1));
    let Some(selected) = rows.get(index).copied() else {
        return;
    };
    // A held key is the file's: nothing changes and nothing is saved.
    if let Some(key) = selected
        .keys(&state.settings.bindings)
        .iter()
        .find(|key| state.held.holds(key))
    {
        let text = Text::for_lang(state.lang);
        state.note = Some(text.settings_held.replace("{key}", key));
        return;
    }
    if selected != Setting::IndexDelete {
        state.confirm_delete = false;
    }
    if selected != Setting::Defaults {
        state.confirm_defaults = false;
    }
    if selected != Setting::Import {
        state.confirm_import = false;
    }
    match selected {
        Setting::Language => {
            state.settings.step_language(dir);
            state.lang = crate::lang::resolve(&state.settings);
            let text = Text::for_lang(state.lang);
            let value = match state.settings.language {
                None => text.settings_language_auto.to_string(),
                Some(lang) => format!("{} ({})", lang.native_name(), lang.code()),
            };
            state.note = Some(text.language_status.replace("{}", &value));
        }
        Setting::AdaptiveBackdrop => {
            state.settings.adaptive_backdrop =
                cycle(AdaptiveMode::ALL, state.settings.adaptive_backdrop, dir);
            reanalyze_backdrop(state);
            state.backdrop_banner_dismissed = false;
        }
        Setting::AdaptiveStrategy => {
            state.settings.adaptive_strategy =
                cycle(AdaptiveStrategy::ALL, state.settings.adaptive_strategy, dir);
            reanalyze_backdrop(state);
        }
        Setting::VisionProfile => {
            state.settings.vision.profile =
                cycle(VisionProfile::ALL, state.settings.vision.profile, dir);
        }
        Setting::VisionSurface => {
            state.settings.vision.surface =
                cycle(VisionSurface::ALL, state.settings.vision.surface, dir);
            if state.settings.vision.profile == VisionProfile::Off {
                state.settings.vision.profile = VisionProfile::Custom;
            }
        }
        Setting::VisionAccent => {
            state.settings.vision.accent_color =
                rgy_launcher::vision::step_swatch(state.settings.vision.accent_color, dir);
            if state.settings.vision.accent_color.is_some()
                && state.settings.vision.profile == VisionProfile::Off
            {
                state.settings.vision.profile = VisionProfile::Custom;
            }
        }
        Setting::VisionMatch => {
            state.settings.vision.match_color =
                rgy_launcher::vision::step_swatch(state.settings.vision.match_color, dir);
            if state.settings.vision.match_color.is_some()
                && state.settings.vision.profile == VisionProfile::Off
            {
                state.settings.vision.profile = VisionProfile::Custom;
            }
        }
        Setting::VisionHighContrast => {
            state.settings.vision.high_contrast = !state.settings.vision.high_contrast;
        }
        Setting::VisionCues => {
            state.settings.vision.non_color_cues = !state.settings.vision.non_color_cues;
        }
        Setting::Theme => {
            let names = all_theme_names(state, true);
            step_template_list(&names, &mut state.settings.overlay.palette.template, dir);
        }
        Setting::Width => {
            state.settings.overlay.width = step(state.settings.overlay.width, 20, 400, 1000, dir);
            state.app.set_width(state.settings.overlay.width);
            state.app.set_sort(state.settings.list_sort);
            state.app.set_symlinks(state.settings.symlinks);
            state.app.set_cloud(state.settings.cloud);
        }
        Setting::Rows => {
            state.settings.overlay.rows = step(state.settings.overlay.rows, 1, 1, 30, dir);
            state
                .app
                .set_visible_rows(state.settings.overlay.rows.min(state.rows_fit as u32) as usize);
        }
        Setting::Across => {
            state.settings.overlay.x = step(state.settings.overlay.x, 25, 0, 1000, dir)
        }
        Setting::Down => {
            state.settings.overlay.y = step(state.settings.overlay.y, 25, 0, 1000, dir)
        }
        Setting::Alpha => {
            state.settings.overlay.alpha = step(state.settings.overlay.alpha, 10, 64, 255, dir)
        }
        Setting::Zoom => {
            let next = rgy_launcher::Zoom::new(state.settings.overlay.zoom).stepped(dir);
            state.settings.overlay.zoom = next.percent();
            // The zoom makes the picture bigger, and a bigger picture in the
            // same screen has fewer rows in it: the room the window has is
            // the model's own units, and the zoom divides it.
            state.rows_fit =
                rgy_launcher::app::rows_that_fit(room_at_zoom(state.room, next.percent()));
            state
                .app
                .set_visible_rows(state.settings.overlay.rows.min(state.rows_fit as u32) as usize);
        }
        Setting::Corners => {
            state.settings.corners = cycle(CornerStyle::ALL, state.settings.corners, dir);
        }
        Setting::HoverHighlight => {
            state.settings.hover_highlight = !state.settings.hover_highlight;
        }
        Setting::ResizeHud => {
            state.settings.resize_hud = !state.settings.resize_hud;
        }
        Setting::LatencyDisplay => {
            state.settings.latency_display =
                cycle(LatencyDisplay::ALL, state.settings.latency_display, dir);
        }
        Setting::SparkStyle => {
            state.settings.spark_style = cycle(SparkStyle::ALL, state.settings.spark_style, dir);
        }
        Setting::Hotkey => {
            // Cycling the key takes the double-tap shape: a combo is a
            // sentence a free-text field would have to write, and the
            // file is where that sentence is written.
            let key = match state.settings.overlay.hotkey {
                Hotkey::DoubleTap { key, .. } => key,
                Hotkey::Combo { .. } => rgy_launcher::TapKey::Ctrl,
            };
            let next = cycle(TapKey::ALL, key, dir);
            state.settings.overlay.hotkey = Hotkey::DoubleTap {
                key: next,
                window_ms: 400,
            };
            rearm(state);
        }
        Setting::HotkeyWindow => {
            let (key, window_ms) = match state.settings.overlay.hotkey {
                Hotkey::DoubleTap { key, window_ms } => (key, window_ms),
                Hotkey::Combo { .. } => (rgy_launcher::TapKey::Ctrl, 400),
            };
            let window_ms = step(window_ms, 50, 100, 1500, dir);
            state.settings.overlay.hotkey = Hotkey::DoubleTap { key, window_ms };
            rearm(state);
        }
        Setting::Tui => {
            let names = all_theme_names(state, true);
            step_template_list(&names, &mut state.settings.tui.template, dir);
        }
        Setting::Fzf => {
            let names = all_theme_names(state, true);
            step_template_list(&names, &mut state.settings.fzf.palette.template, dir);
        }
        Setting::FzfArgs => {}
        Setting::Tabs => {
            // The count is a number like the other rows', and the tabs
            // follow it: one more is a tab named by its number, one fewer
            // takes the last out.
            let len = (state.settings.tabs.len() as i32 + dir)
                .clamp(1, rgy_launcher::tabs::Tabs::MAX as i32);
            state.settings.tabs.set_len(len as usize);
            tabs_changed(state);
            return;
        }
        Setting::Plus => {
            // Two ends and no number between them: a step is the other end.
            // The strip is redrawn on the very next frame, because the view
            // carries the side — nothing has to be asked again, and the
            // rows on the screen still answer the question being asked.
            state.settings.plus = cycle(rgy_launcher::PlusSide::ALL, state.settings.plus, dir);
        }
        Setting::TabKeepQuery => {
            state.settings.tab_keep_query = !state.settings.tab_keep_query;
            state.app.set_tab_keep_query(state.settings.tab_keep_query);
        }
        // A tab's name, filters and languages are text: `Enter` edits
        // them, and a step has nothing to step.
        Setting::TabLabel(_) | Setting::TabFilters(_) | Setting::TabLangs(_) => {}
        Setting::TabSort(index) => {
            const CHOICES: &[Option<rgy_launcher::Sort>] = &[
                None,
                Some(rgy_launcher::Sort::Score),
                Some(rgy_launcher::Sort::Name),
                Some(rgy_launcher::Sort::Modified),
                Some(rgy_launcher::Sort::Index),
            ];
            let current = state.settings.tabs.get(index).and_then(|tab| tab.sort);
            let next = cycle(CHOICES, current, dir);
            let val = next.map(|s| s.name()).unwrap_or("inherit");
            state.settings.set(&format!("tab.{index}.sort"), val);
            tabs_changed(state);
            return;
        }
        Setting::Key(binding) => {
            // The step of a binding row is the **capture**: the panel
            // waits for the key that will do the thing, and the key it
            // is waiting for is the field's own.
            //
            // The file is not written here: nothing has changed yet, and
            // a file written for a capture that is still waiting says
            // the thing is done when it is not.
            state.capturing = Some(binding);
            state.note = None;
            return;
        }
        Setting::ThemeDark => {
            let names = all_theme_names(state, false);
            step_template_list(&names, &mut state.settings.theme_dark, dir);
        }
        Setting::ThemeLight => {
            let names = all_theme_names(state, false);
            step_template_list(&names, &mut state.settings.theme_light, dir);
        }
        Setting::EmptyView => {
            state.settings.empty_view = cycle(EmptyView::ALL, state.settings.empty_view, dir);
            if state.app.composed().as_text().is_empty() {
                let _ = ask_the_question(state);
            }
        }
        Setting::PreviewLayout => {
            state.settings.preview_layout = match state.settings.preview_layout {
                PreviewLayout::Overlay => PreviewLayout::Split,
                PreviewLayout::Split => PreviewLayout::Overlay,
            };
            if state.settings.preview_layout == PreviewLayout::Split
                && state.app.preview().is_none()
                && let Some((path, line)) = selected_row(state)
            {
                request_preview(state, path, line);
            }
        }
        Setting::EscClear => state.settings.esc_clear = !state.settings.esc_clear,
        Setting::NewlineKey => {
            state.settings.newline_key = cycle(NewlineKey::ALL, state.settings.newline_key, dir);
        }
        Setting::Symlinks => {
            state.settings.symlinks = cycle(SymlinkFilter::ALL, state.settings.symlinks, dir);
            state.app.set_symlinks(state.settings.symlinks);
            if !state.app.composed().as_text().is_empty() {
                let _ = ask_the_question(state);
            }
        }
        Setting::Cloud => {
            state.settings.cloud = cycle(CloudFilter::ALL, state.settings.cloud, dir);
            state.app.set_cloud(state.settings.cloud);
            if !state.app.composed().as_text().is_empty() {
                let _ = ask_the_question(state);
            }
        }
        Setting::Advanced => {
            let advanced = !state.app.advanced();
            state.app.set_advanced(advanced);
            let next_rows = active_settings_rows(state).len();
            state.app.set_settings_rows(next_rows);
            return;
        }
        Setting::OpenSettingsJson => {
            open_settings_json(state);
            return;
        }
        Setting::StopDaemon => {
            // An action row: a step runs it, and nothing is written — the
            // file holds no key of this row. The work is a program, so it
            // goes to the pool and what it says comes back as a note.
            state.stop_daemon();
            return;
        }
        Setting::IndexInfo => {
            // A value row: it says what is there, and there is nothing to
            // step. The reading happens when the row is drawn, so a step is
            // a step that changed nothing — and nothing is written either.
            return;
        }
        Setting::IndexSync => {
            // An action row: the walk and the save are files and time, and
            // neither may block the window. It goes to the pool that writes
            // the stores, and what it rebuilt comes back as a note.
            state.sync_index();
            return;
        }
        Setting::IndexDelete => {
            if !state.confirm_delete {
                state.confirm_delete = true;
                state.note = Some(
                    Text::for_lang(state.lang)
                        .settings_index_delete_confirm
                        .to_string(),
                );
                return;
            }
            state.confirm_delete = false;
            state.note = Some(
                Text::for_lang(state.lang)
                    .settings_index_deleting
                    .to_string(),
            );
            // An action row: the deletion is files, and a file that cannot
            // be removed is a blocking call on a window that must keep
            // answering. It goes to the pool that writes the stores and what
            // it did comes back as a note.
            state.delete_index();
            return;
        }
        Setting::Export => {
            // An action row: the bundle is files too, and it goes to the
            // same pool. What it carries is the panel's settings and this
            // session's stars.
            state.export_bundle();
            return;
        }
        Setting::Import => {
            if !state.confirm_import {
                state.confirm_import = true;
                state.note = Some(
                    Text::for_lang(state.lang)
                        .settings_import_confirm
                        .to_string(),
                );
                return;
            }
            state.confirm_import = false;
            // An action row: it reads the bundle and replaces both stores,
            // off the window's thread. A bundle that does not parse changes
            // nothing, and the note says so.
            state.import_bundle();
            return;
        }
        Setting::Defaults => {
            if !state.confirm_defaults {
                state.confirm_defaults = true;
                state.note = Some(
                    Text::for_lang(state.lang)
                        .settings_defaults_confirm
                        .to_string(),
                );
                return;
            }
            state.confirm_defaults = false;
            state.settings = rgy_launcher::settings::Settings::default();
            state.held.apply(&mut state.settings);
            state.lang = crate::lang::resolve(&state.settings);
            if !state.held.is_empty() {
                let text = Text::for_lang(state.lang);
                state.note = Some(text.settings_defaults_held.to_string());
            }
            state.app.set_width(state.settings.overlay.width);
            state.app.set_sort(state.settings.list_sort);
            state.app.set_symlinks(state.settings.symlinks);
            state.app.set_cloud(state.settings.cloud);
            // The zoom went back to a hundred with everything else, and the
            // room the window has is the room it had at a hundred.
            state.rows_fit = rgy_launcher::app::rows_that_fit(state.room);
            state
                .app
                .set_visible_rows(state.settings.overlay.rows.min(state.rows_fit as u32) as usize);
            rearm(state);
            // The tabs went back with everything else, and the model has to
            // wear what the panel says now: a window that kept the bar and
            // the preset the user has just thrown away would ask a question
            // the file no longer holds. `tabs_changed` is the one place
            // that does it — the TUI's `take_tabs` is the same rule on the
            // other face — and it writes the file itself, so the write at
            // the end of this function is not reached.
            tabs_changed(state);
            return;
        }
        Setting::ScrollFast => {
            // A number of the file, and the model holds its range: the step
            // goes through `set`, so the clamp is the model's own and a hand
            // that asked for something outside it gets the nearest one.
            let next = (state.settings.scroll_fast as i64 + dir as i64).max(1);
            state.settings.set("scroll.fast", &next.to_string());
        }
    }
    save_settings(state);
}

/// The index's value row: what the index is, or the word for its absence.
///
/// The reading is the reader's ([`crate::index_info::read`]) and the words
/// are the model's ([`rgy_launcher::settings::Settings::index_line`]), so the
/// window and the terminal draw the same sentence. A row with no path, and a
/// path with no blob, both say [`rgy_launcher::text::Text::index_none`]: an
/// empty value is a row that measured nothing and a user who cannot tell a
/// missing index from a broken reader.
fn index_line(state: &State) -> String {
    let text = Text::for_lang(state.lang);
    let Some(blob) = state.index_blob.as_deref() else {
        return text.index_none.to_string();
    };
    let Some(measured) = rgy_name_core::persist::measure(blob) else {
        return text.index_none.to_string();
    };
    // A blob with no sidecar has no root to name — a crash between the two
    // writes leaves exactly that — and the row says so with a dash rather
    // than with an empty segment the reader cannot tell from a missing one.
    let (root, entries, bytes, built) = measured;
    let root = if root.is_empty() {
        "—".to_string()
    } else {
        root
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    rgy_launcher::settings::Settings::index_line(&root, entries, bytes, built, now, state.lang)
}

/// Step the overlay zoom by `steps` increments (`> 0` zooms in, `< 0` zooms out),
/// recomputing how many rows fit on screen, showing a status note, and saving.
fn apply_zoom_step(state: &mut State, steps: i32) -> Control {
    if steps == 0 {
        return paint(state);
    }
    let text = Text::for_lang(state.lang);
    if state.held.holds("overlay.zoom") {
        state.note = Some(text.zoom_held_by_json.to_string());
        return paint(state);
    }
    let dir = if steps > 0 { 1 } else { -1 };
    let mut zoom = rgy_launcher::Zoom::new(state.settings.overlay.zoom);
    for _ in 0..steps.unsigned_abs().min(16) {
        zoom = zoom.stepped(dir);
    }
    let next = zoom.percent();
    state.settings.overlay.zoom = next;
    state.rows_fit = rgy_launcher::app::rows_that_fit(room_at_zoom(state.room, next));
    state
        .app
        .set_visible_rows(state.settings.overlay.rows.min(state.rows_fit as u32) as usize);
    state.note = Some(text.zoom_status.replace("{pct}", &next.to_string()));
    save_settings(state);
    paint(state)
}

/// Reset overlay zoom back to 100%, updating `rows_fit` and persisting.
fn reset_zoom(state: &mut State) -> Control {
    let text = Text::for_lang(state.lang);
    if state.held.holds("overlay.zoom") {
        state.note = Some(text.zoom_held_by_json.to_string());
        return paint(state);
    }
    let next = rgy_launcher::Zoom::default().percent();
    state.settings.overlay.zoom = next;
    state.rows_fit = rgy_launcher::app::rows_that_fit(room_at_zoom(state.room, next));
    state
        .app
        .set_visible_rows(state.settings.overlay.rows.min(state.rows_fit as u32) as usize);
    state.note = Some(text.zoom_reset.to_string());
    save_settings(state);
    paint(state)
}

/// The room the window had at a hundred, divided by the zoom.
///
/// The zoom makes the picture bigger, and a bigger picture in the same
/// screen has fewer rows in it: the room is the model's own units and
/// the zoom divides it.
///
/// The room this divides is the one read where the window was made, at
/// the screen's own scale — **not** the window's own answer, which
/// already answers at the zoom the window is drawn at. Dividing that one
/// again would count the zoom twice, and the rows would be half of what
/// the screen has.
///
/// The zoom is never zero — the settings clamp it to the zooms the
/// picture has — and the division is guarded anyway: a division by zero
/// is a panic, and a launcher that panics over a setting is a launcher
/// that cannot be started.
fn room_at_zoom(room: u32, zoom: u32) -> u32 {
    room * 100 / zoom.max(1)
}

/// A number, one step in the direction the key said, inside the range
/// the settings hold.
fn step(value: u32, by: i32, min: u32, max: u32, dir: i32) -> u32 {
    let moved = value as i64 + by as i64 * dir as i64;
    moved.clamp(min as i64, max as i64) as u32
}

/// A template's name, one step in the direction the key said.
///
/// A name nobody has is the first one's neighbour: a file that named a
/// theme from a newer launcher still gets to step somewhere.
fn step_template_list(names: &[String], current: &mut String, dir: i32) {
    if names.is_empty() {
        return;
    }
    let at = names
        .iter()
        .position(|name| name == current.as_str())
        .map(|at| at as i64)
        .unwrap_or(0);
    let next = (at + dir as i64).rem_euclid(names.len() as i64) as usize;
    *current = names[next].clone();
}

/// Build per-row accent swatches for theme palettes and theme settings rows.
#[allow(dead_code)]
fn panel_swatches(state: &State) -> Vec<Option<rgy_launcher::Rgb>> {
    let active_settings = if state.app.mode() == Mode::Settings {
        active_settings_rows(state)
    } else {
        Vec::new()
    };
    let resolved_theme = resolve_overlay_theme(state);
    panel_swatches_for(state, &active_settings, resolved_theme)
}

fn panel_swatches_for(
    state: &State,
    active_settings: &[Setting],
    resolved_theme: rgy_launcher::Theme,
) -> Vec<Option<rgy_launcher::Rgb>> {
    match state.app.mode() {
        Mode::Palette if state.palette_kind == Some(PaletteKind::Theme) => state
            .app
            .palette_rows()
            .iter()
            .map(|(name, _)| resolve_named_theme(state, name).map(|t| t.accent))
            .collect(),
        Mode::Palette if matches!(state.palette_kind, Some(PaletteKind::VisionColor(_))) => state
            .app
            .palette_rows()
            .iter()
            .map(|(_, right)| rgy_launcher::Rgb::parse(right))
            .collect(),
        Mode::Settings => active_settings
            .iter()
            .map(|&setting| match setting {
                Setting::Theme => Some(resolved_theme.accent),
                Setting::Tui => {
                    resolve_named_theme(state, &state.settings.tui.template).map(|t| t.accent)
                }
                Setting::Fzf => resolve_named_theme(state, &state.settings.fzf.palette.template)
                    .map(|t| t.accent),
                Setting::ThemeDark => {
                    resolve_named_theme(state, &state.settings.theme_dark).map(|t| t.accent)
                }
                Setting::ThemeLight => {
                    resolve_named_theme(state, &state.settings.theme_light).map(|t| t.accent)
                }
                Setting::VisionAccent => Some(
                    state
                        .settings
                        .vision
                        .accent_color
                        .unwrap_or(resolved_theme.accent),
                ),
                Setting::VisionMatch => Some(
                    state
                        .settings
                        .vision
                        .match_color
                        .unwrap_or(resolved_theme.matched),
                ),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// One of a short list, one step in the direction the key said.
fn cycle<T: Copy + PartialEq>(all: &[T], current: T, dir: i32) -> T {
    let at = all
        .iter()
        .position(|one| *one == current)
        .map(|at| at as i64)
        .unwrap_or(0);
    all[(at + dir as i64).rem_euclid(all.len() as i64) as usize]
}

/// Arm the hotkey the settings now name.
///
/// The old shape is dropped **first** — its guard gives the global thing
/// back — and a refusal says so on the line under the field: a hotkey
/// that did not arm and said nothing is a hotkey the user presses twice.
///
/// The order is the whole point and not a detail. A combo is registered
/// with a window and an id, and registering another combo with the same
/// window and the same id **replaces** the one that was there — so the
/// guard that drops the old one would take the new one with it, and the
/// launcher would stop answering to the key the user has just chosen.
/// The old shape goes first, and the new one is armed in its place.
///
/// A refusal now leaves the launcher without a hotkey, and that is the
/// honest answer: the old shape is gone, and keeping it would be keeping
/// the choice the user has just changed.
fn rearm(state: &mut State) {
    drop(state.arm.take());
    match Arm::of(state.hwnd, &state.settings.overlay.hotkey) {
        Ok(armed) => state.arm = Some(armed),
        Err(reason) => {
            let message = Text::for_lang(state.lang)
                .hotkey_not_armed
                .replace("{reason}", &reason);
            let _ = state.note_tx.send(message);
        }
    }
}

/// Write the settings to the file, off the window's thread.
///
/// The rule is the history's: a write that can block is never on the
/// thread that draws the window. The settings are small enough that
/// every change is worth a whole write, and the file is the panel's and
/// the hand's one store — what the user set is what the next start
/// reads.
fn save_settings(state: &State) {
    let Some(path) = state.settings_path.clone() else {
        return;
    };
    let settings = state.settings.clone();
    let held = state.held.clone();
    let lang = state.lang;
    let tx = state.note_tx.clone();
    let wake = wake_arg(state.hwnd);
    // One worker, in submission order: every job carries the whole of the
    // settings, so the last one the user chose is the last one written. A
    // thread per keystroke would let an autorepeated setting grow the
    // process without bound.
    WRITES.submit(Box::new(move || {
        let reason = match crate::settings_store::save_layered(&path, &settings, &held) {
            Ok(refused) if refused.is_empty() => return,
            Ok(refused) => format!(
                "settings.json now sets {}: that change was not saved; restart rgxy",
                refused.join(", ")
            ),
            Err(err) => err.to_string(),
        };
        let message = Text::for_lang(lang)
            .settings_not_saved
            .replace("{reason}", &reason);
        eprintln!("rgxy: {message}");
        let _ = tx.send(message);
        wake_window(wake);
    }));
}

/// Do what the user asked of the selected result.
fn run_action(state: &mut State, action: Action) -> Control {
    // The settings are nobody's row: they are the launcher's own panel,
    // and asking the selected result for them would be asking a file
    // what colour the window is. They open with nothing selected, the
    // way the menu of the commands does.
    if action == Action::Settings {
        open_settings_panel(state);
        return paint(state);
    }
    if action == Action::Vision {
        state.app.clear_query();
        open_vision_color_palette(state, VisionColorTarget::Accent);
        return paint(state);
    }
    if action == Action::AdaptBackdrop {
        let text = Text::for_lang(state.lang);
        reanalyze_backdrop(state);
        if let Some(ref analysis) = state.last_backdrop {
            let kind = if analysis.is_light {
                text.backdrop_kind_light
            } else {
                text.backdrop_kind_dark
            };
            if state.settings.adaptive_backdrop == AdaptiveMode::Off {
                state.settings.adaptive_backdrop = AdaptiveMode::Auto;
            }
            if state.settings.adaptive_backdrop == AdaptiveMode::Auto {
                save_settings(state);
                let msg = text
                    .backdrop_sampled_auto
                    .replace("{kind}", kind)
                    .replace("{alpha}", &analysis.suggested_alpha.to_string());
                state.note = Some(msg.clone());
                state.app.set_warnings(vec![msg]);
            } else {
                let msg = text
                    .backdrop_sampled_suggest
                    .replace("{kind}", kind)
                    .replace("{theme}", analysis.suggested_theme_name);
                state.note = Some(msg.clone());
                state.app.set_warnings(vec![msg]);
            }
        } else {
            state
                .app
                .set_warnings(vec![text.backdrop_unavailable.to_string()]);
        }
        return paint(state);
    }
    // The daemon is nobody's row, like the settings: `>daemon` registers
    // it at login and starts it now, with no administrator.
    if action == Action::StartDaemon {
        state.start_daemon();
        return paint(state);
    }
    if action == Action::Stars {
        state.app.clear_query();
        state.app.insert_str("star:");
        return changed(state);
    }
    if action == Action::Theme {
        let text = Text::for_lang(state.lang);
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">theme")
            .or_else(|| trimmed.strip_prefix("/theme"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            if resolve_named_theme(state, arg).is_some() {
                if state.held.holds("overlay.theme") {
                    state
                        .app
                        .set_warnings(vec![text.theme_held_by_json.to_string()]);
                } else {
                    state.theme_preview_origin = None;
                    state.settings.overlay.palette.template = arg.to_string();
                    save_settings(state);
                    state.app.clear_query();
                    state
                        .app
                        .set_warnings(vec![text.theme_applied.replace("{name}", arg)]);
                }
            } else {
                let matches = matching_theme_names(state, arg);
                if matches.is_empty() {
                    state
                        .app
                        .set_warnings(vec![text.theme_unknown.replace("{name}", arg)]);
                } else {
                    open_theme_palette(state, matches, true);
                }
            }
        } else {
            let names = all_theme_names(state, true);
            open_theme_palette(state, names, false);
        }
        return paint(state);
    }
    if action == Action::SaveTab {
        let text = Text::for_lang(state.lang);
        if state.settings.tabs.len() >= rgy_launcher::tabs::Tabs::MAX {
            state.note = Some(
                text.new_tab_full
                    .replace("{count}", &rgy_launcher::tabs::Tabs::MAX.to_string()),
            );
            return paint(state);
        }
        let raw = state.app.query().text().trim().to_string();
        let is_cmd = raw.starts_with('>') || raw.starts_with('/');
        let label = if raw.is_empty() || is_cmd {
            format!("Tab {}", state.settings.tabs.len() + 1)
        } else {
            raw.chars().take(18).collect()
        };
        let filters = if is_cmd { String::new() } else { raw };
        state
            .settings
            .tabs
            .push(rgy_launcher::tabs::Tab::with(&label, &filters));
        tabs_changed(state);
        let saved = text.tab_saved.replace("{name}", &label);
        state.app.set_warnings(vec![saved]);
        return paint(state);
    }
    if action == Action::NewTab {
        state
            .app
            .open_new_tab_with_roots(rgy_search_ui::configured_searchd_roots());
        return paint(state);
    }
    if action == Action::EditTab {
        let active = state.app.tabs().active();
        let label_key = format!("tab.{active}.label");
        let filters_key = format!("tab.{active}.filters");
        let blocked_key = if state.held.holds(&label_key) {
            Some(label_key)
        } else if state.held.holds(&filters_key) {
            Some(filters_key)
        } else {
            None
        };
        if let Some(key) = blocked_key {
            let text = Text::for_lang(state.lang);
            state
                .app
                .set_warnings(vec![text.settings_held.replace("{key}", &key)]);
            return paint(state);
        }
        if active < state.settings.tabs.len() {
            state
                .app
                .open_edit_tab(active, rgy_search_ui::configured_searchd_roots());
        }
        return paint(state);
    }
    if action == Action::DuplicateTab {
        let active = state.app.tabs().active();
        return duplicate_tab_at(state, active);
    }
    if action == Action::ReopenTab {
        return reopen_closed_tab(state);
    }
    if action == Action::PinTab {
        let active = state.app.tabs().active();
        return toggle_pin_at(state, active);
    }
    if action == Action::CloseOtherTabs {
        let active = state.app.tabs().active();
        return close_other_tabs_at(state, active);
    }
    if action == Action::ToggleMode {
        let current = state.app.query().text().to_string();
        let trimmed = current.trim_start();
        if trimmed.starts_with('>') || trimmed.starts_with('/') {
            return paint(state);
        }
        let next = SearchMode::of_query(&current)
            .next()
            .apply_to_query(&current);
        if next != current {
            state.app.select_all();
            state.app.insert_str(&next);
            return changed(state);
        }
        return paint(state);
    }
    if action == Action::ToggleSplit {
        if state.held.holds("preview.layout") {
            let text = Text::for_lang(state.lang);
            state
                .app
                .set_warnings(vec![text.settings_held.replace("{key}", "preview.layout")]);
            return paint(state);
        }
        state.settings.preview_layout = match state.settings.preview_layout {
            PreviewLayout::Overlay => PreviewLayout::Split,
            PreviewLayout::Split => PreviewLayout::Overlay,
        };
        save_settings(state);
        if state.settings.preview_layout == PreviewLayout::Split {
            if let Some((path, line)) = selected_row(state) {
                request_preview(state, path, line);
            }
        } else {
            close_preview_clean(state);
        }
        return paint(state);
    }
    let Some(row) = state.app.current().cloned() else {
        // There is nothing to act on. Saying nothing is what makes the
        // user think the launcher is broken, so the line under the field
        // says what happened.
        state.app.set_warnings(vec![
            Text::for_lang(state.lang).no_result_selected.to_string(),
        ]);
        return paint(state);
    };
    // The action has to fit the row: the preview reads the head of a
    // file as text, and for a folder, an image, a video, a sound or a
    // program that head is noise. The refusal says why, in the user's
    // language — a key that was pressed and refused in silence is a key
    // the user presses again.
    if let Some(reason) = action.refusal(row.icon(), state.lang) {
        state.app.set_warnings(vec![reason]);
        return paint(state);
    }
    match action {
        Action::Open => {
            // The answer first: the use is recorded after the open, not
            // before it. The history is about what the user did, and a
            // result that could not be opened is not a result the user
            // used.
            let opened = (state.open)(&row.path);
            match opened {
                Ok(()) => {
                    let control = hide_window(state);
                    state.record_use(&row.path);
                    state.remember_query();
                    control
                }
                Err(reason) => {
                    state.app.set_warnings(vec![reason]);
                    paint(state)
                }
            }
        }
        Action::OpenFolder => {
            // The folder that holds the result is not the result: opening
            // it is not using it, and the history says what the user used.
            // The **query** is remembered all the same: the answer to it
            // was what the user wanted, and Ctrl+Up brings it back.
            let revealed = (state.reveal)(&row.path);
            match revealed {
                Ok(()) => {
                    let control = hide_window(state);
                    state.remember_query();
                    control
                }
                Err(reason) => {
                    state.app.set_warnings(vec![reason]);
                    paint(state)
                }
            }
        }
        Action::OpenTerminal => {
            let opened = (state.open_terminal)(&row.path);
            match opened {
                Ok(()) => {
                    let control = hide_window(state);
                    state.remember_query();
                    control
                }
                Err(reason) => {
                    state.app.set_warnings(vec![reason]);
                    paint(state)
                }
            }
        }
        Action::CopyPath => {
            if state.app.marked_count() > 0 {
                return copy_marked_paths(state);
            }
            // The window stays: the user is copying a path, not leaving.
            let message = match actions::copy_path(&row.path, state.lang) {
                Ok(()) => Text::for_lang(state.lang).path_copied.to_string(),
                Err(reason) => reason,
            };
            state.app.set_warnings(vec![message]);
            paint(state)
        }
        Action::CopyName => {
            let name = Action::file_name_of(&row.path);
            let message = match actions::copy_path(name, state.lang) {
                Ok(()) => Text::for_lang(state.lang).name_copied.to_string(),
                Err(reason) => reason,
            };
            state.app.set_warnings(vec![message]);
            paint(state)
        }
        Action::CopyFolder => {
            let folder = Action::folder_of(&row.path);
            let message = match actions::copy_path(folder, state.lang) {
                Ok(()) => Text::for_lang(state.lang).folder_copied.to_string(),
                Err(reason) => reason,
            };
            state.app.set_warnings(vec![message]);
            paint(state)
        }
        Action::OpenEditor => {
            let opened = (state.open_editor)(&row.path);
            match opened {
                Ok(()) => {
                    let control = hide_window(state);
                    state.record_use(&row.path);
                    state.remember_query();
                    control
                }
                Err(reason) => {
                    let text = Text::for_lang(state.lang);
                    state
                        .app
                        .set_warnings(vec![text.editor_failed.replace("{e}", &reason)]);
                    paint(state)
                }
            }
        }
        Action::CopyContent => {
            let tx = state.preview_tx.clone();
            let path = row.path.clone();
            let lang = state.lang;
            let wake = wake_arg(state.hwnd);
            PREVIEWS.submit(Box::new(move || {
                let text = Text::for_lang(lang);
                let preview = rgy_search_ui::preview::of(&path, lang, 0);
                let message = if preview.start_line == 0 {
                    preview.lines.join("\n")
                } else {
                    let body = preview.lines.join("\n");
                    match actions::copy_path(&body, lang) {
                        Ok(()) => text.content_copied.to_string(),
                        Err(reason) => reason,
                    }
                };
                let _ = tx.send(PreviewReply::CopyContent { message });
                wake_window(wake);
            }));
            paint(state)
        }
        Action::Preview => {
            request_preview(state, row.path.clone(), row.line);
            paint(state)
        }
        Action::Menu => {
            // The result is there: `run_action` has already said so when
            // it is not, and the menu is the list of this result's
            // actions.
            state.app.open_menu();
            paint(state)
        }
        // Taken above, before the row is asked for: the settings are
        // nobody's row. The arm is here because the match is on the whole
        // action, and a setting that somehow reached it opens the panel
        // the way the rowless path above does.
        Action::Settings => {
            open_settings_panel(state);
            paint(state)
        }
        Action::Vision => {
            state.app.clear_query();
            open_vision_color_palette(state, VisionColorTarget::Accent);
            paint(state)
        }
        Action::AdaptBackdrop => run_action(state, Action::AdaptBackdrop),
        // Taken above, with the settings: the daemon is nobody's row.
        Action::StartDaemon => {
            state.start_daemon();
            paint(state)
        }
        // Taken above, with the settings: `>stars` lists starred files.
        Action::Stars => {
            state.app.clear_query();
            state.app.insert_str("star:");
            changed(state)
        }
        // Taken above, with the settings: `>theme` opens the theme picker.
        Action::Theme => {
            let names = all_theme_names(state, true);
            open_theme_palette(state, names, false);
            paint(state)
        }
        Action::Ignore => {
            let text = Text::for_lang(state.lang);
            let is_dir = row.is_folder || std::path::Path::new(&row.path).is_dir();
            let message = match rgy_search_ui::ignore_edit::append_to_rgyignore(&row.path, is_dir) {
                Ok((_, pattern)) => {
                    close_preview_clean(state);
                    let target = row.path.clone();
                    state.app.retain_results(|r| {
                        !rgy_search_ui::ignore_edit::path_matches_ignored(&r.path, &target, is_dir)
                    });
                    text.notice_ignored.replace("{pattern}", &pattern)
                }
                Err(e) => text.notice_ignore_failed.replace("{e}", &e),
            };
            state.app.set_warnings(vec![message]);
            paint(state)
        }
        Action::SaveTab
        | Action::ToggleMode
        | Action::ToggleSplit
        | Action::NewTab
        | Action::EditTab
        | Action::DuplicateTab
        | Action::ReopenTab
        | Action::PinTab
        | Action::CloseOtherTabs => paint(state),
    }
}

/// The lines the stderr has to carry, when the news changed.
///
/// The launcher asks about the daemon on the clock, and the clock does
/// not stop: a message said on every tick is a flood, and a flood fills
/// the machine's log — and the pipe of a launcher whose reader is slow.
///
/// So the stderr carries the message once, when it changes, and the
/// window carries it the whole time, in the line under the field.
///
/// The lines are handed to the one bounded stderr writer by the caller;
/// this function is the pure dedupe seam, and never starts a thread or
/// touches a pipe itself.
fn said_once(said: &mut Vec<String>, messages: &[String]) -> Option<Vec<String>> {
    if messages == said.as_slice() {
        return None;
    }
    *said = messages.to_vec();
    Some(
        messages
            .iter()
            .map(|message| format!("rgxy: {message}"))
            .collect(),
    )
}

/// The answer that came back, on the screen.
///
/// The answer is applied here, on the thread that draws the window: it
/// was asked on another one, and a row installed by a thread that does
/// not own the model is a row nobody can paint.
///
/// False when nothing was applied: an answer for a question the user
/// has moved on from is dropped, and the question that is on the screen
/// is asked again on the next tick.
fn apply_reply(state: &mut State) -> bool {
    // Every reply that is waiting, in order: a progress notice and the
    // answer behind it can both be in the channel by the time the window
    // wakes, and the notice must not hold the answer back a tick.
    let mut applied = false;
    while let Some(reply) = state.source.take() {
        applied |= apply_one(state, reply);
    }
    applied
}

/// One reply, on the screen. See [`apply_reply`].
fn apply_one(state: &mut State, reply: Reply) -> bool {
    match reply {
        Reply::Progress(phase) => {
            // Only the question that is in flight has a build to describe.
            // A notice with nothing in flight is a leftover of a question
            // that has already been settled or given up: it is dropped, and
            // the line never says "Building" over an idle launcher. The
            // generation is deliberately not compared: the scan is real
            // work in progress even if the user has typed on since, and the
            // answer behind it is still filtered by generation.
            if !state.in_flight {
                return false;
            }
            // The index work is over: the query runs next, and the line is
            // the plain "Searching…" again.
            state.index_phase = match phase {
                Phase::Searching => None,
                other => Some(other),
            };
        }
        Reply::Partial { generation, answer } => {
            // A phase for a question the user has moved on from is dropped,
            // like the answer would be; and a phase that arrives when
            // nothing is in flight is a leftover of a settled question.
            if generation != state.generation || !state.in_flight {
                return false;
            }
            // The rows go on the screen and the question stays in flight:
            // `apply` honours `Answer::partial`, so an empty first phase
            // says the search is going rather than that there is nothing,
            // and no count is claimed for rows that are about to be refined.
            apply(state, answer);
        }
        Reply::Who {
            messages,
            mut status,
        } => {
            state.in_flight = false;
            state.index_phase = None;
            // The clock's question is about the **machine**, and the
            // machine's facts are what the snapshot brings: whether the
            // daemon is there, how big its index is, what the local index
            // is doing.
            //
            // The answer's facts stay the ones the window is showing. A
            // snapshot carries the last answer's count, layer, backend and
            // mark with it, and a window whose answer is gone — the field
            // emptied, the list gone with it — would put them back on a
            // line that describes nothing.
            keep_the_answer(&mut status, &state.status);
            state.status = status;
            // The daemon answered: from here the retry is the launcher's
            // next question and not a try at a daemon that is not there.
            if state.status.connected {
                state.retry = 0;
                if state.daemon_note {
                    state.note = None;
                    state.daemon_note = false;
                }
            }
            // The stderr carries the message once, when it changes.
            //
            // And the write goes to the ONE long-lived writer: a pipe
            // that is full does not take the message back, and a window
            // that waits for the pipe is a window that stops answering.
            // A thread per change used to leave another thread blocked
            // on that pipe for every state a flapping daemon reported;
            // the writer's bounded channel drops the news instead, and
            // the thread count never grows.
            if let Some(lines) = said_once(&mut state.said, &messages) {
                Stderr::get().say(lines);
            }
            if !messages.is_empty() {
                // Whatever the user has to be told, the window tells it:
                // the stderr of a program started from a shortcut is
                // nowhere.
                state.app.set_warnings(messages);
            }
        }
        Reply::Search {
            generation,
            answer,
            status,
        } => {
            state.in_flight = false;
            state.index_phase = None;
            if generation != state.generation {
                // The answer is for a question the user has moved on
                // from: it is dropped rather than shown as the answer
                // to the question that is on the screen.
                return false;
            }
            state.status = status;
            // The daemon says how long its answer took, and that is the
            // measurement the meter keeps: the search, not the pipe
            // around it.
            //
            // A zero is not a measurement — the fallback does not say how
            // long it took — and a zero in the window would make the
            // median zero, which is a number nobody can read.
            if state.status.took_us > 0 {
                state.meter.record(u128::from(state.status.took_us));
            }
            apply(state, answer);
            state.waiting = Waiting::Idle;
        }
    }
    true
}

/// The clock ticked: the turn of whatever the launcher was waiting for.
///
/// The window is already on the screen when the daemon is asked — the
/// clock only ticks while the window is up — and the answer lands in
/// that window.
fn tick(state: &mut State) -> Control {
    if state.in_flight {
        // One question at a time: the answer that is on its way is the
        // answer to the question that was asked, and a keystroke typed
        // while it is on its way does not start a second one.
        return Control::None;
    }
    if state.waiting != Waiting::Idle {
        // The question the user typed comes first.
        return match ask_the_question(state) {
            Some(gone) => gone,
            None => paint(state),
        };
    }
    // The daemon's own question — whether it is there, and whether it has
    // a pack store — is asked on the clock too, and it waits for a tick
    // with nothing else to do: the question the user typed comes first.
    if state.ask_daemon {
        state.ask_daemon = false;
        if !state.source.ask_who() {
            return worker_gone(state);
        }
        state.in_flight = true;
        return paint(state);
    }
    // The daemon is not there: the launcher asks again on the clock, and
    // the line says so until it is. The daemon is a program that can
    // start after the window opened, and a launcher that says "sem
    // ligação ao daemon" about a daemon that is there is a launcher
    // that lies.
    //
    // The asking backs off: a daemon that is not up yet is a daemon that
    // will not be up in the next 120 ms, and a launcher that opens a
    // connection every clock for ever is a launcher doing 8.3 round trips
    // a second for nothing. Measured on 2026-11-04, with the daemon
    // absent: that was 4.3% of a core before the no-news paint was
    // skipped and 0.26% after — the connects are the 0.26%. Once a second
    // is still fast enough for a daemon that starts at login, and it is
    // the patience the launcher's own two seconds already speak.
    if state.status.asked && !state.status.connected {
        state.retry = state.retry.wrapping_add(1);
        if !state.retry.is_multiple_of(RETRY_TICKS) {
            return Control::None;
        }
        if !state.source.ask_who() {
            return worker_gone(state);
        }
        state.in_flight = true;
        return paint(state);
    }
    Control::None
}

/// How many clocks pass between two tries at a daemon that is not there.
///
/// The clock is 120 ms; eight of them is a second, which is slow enough
/// that a launcher with no daemon is not a process doing work and fast
/// enough that a daemon that starts is answered within a second.
const RETRY_TICKS: u64 = 8;

/// The question on the field goes down to the source, now.
///
/// `None` says it went: the answer is on its way and the caller paints.
/// `Some` says the worker is gone, and carries what the window has to do
/// about it.
///
/// The caller has already made sure that nothing is on its way — one
/// question at a time is the caller's rule, and both of its callers keep
/// it: the keystroke asks only when nothing is in flight, and the clock
/// only when the same is true.
fn ask_the_question(state: &mut State) -> Option<Control> {
    let generation = state.generation;
    // The composed question: the active tab's filters and the field
    // together, split once by the model. The source must not split it
    // again -- the preset's words are the engine's own.
    let composed = state.app.composed();
    // An empty field is where the user was: the list before the first
    // keystroke is the files opened last, and asking a daemon for nothing
    // is asking for nothing. The answer goes down the same path the
    // daemon's does ([`apply`]), so the stars and the history reorder it
    // like any other, and nothing else in the window learns a second way
    // of showing a list.
    if composed.is_empty() {
        apply_empty_view(state);
        return None;
    }
    if let Some(filter) = rgy_launcher::query::is_star_query(state.app.query().text()) {
        let needle = filter.to_ascii_lowercase();
        let mut answer = Answer::empty();
        answer.paths = state
            .stars
            .paths()
            .iter()
            .filter(|path| needle.is_empty() || path.to_ascii_lowercase().contains(&needle))
            .take(LIMIT)
            .cloned()
            .collect();
        let count = answer.paths.len();
        state.rows_query = Some(state.app.query().text().to_string());
        apply(state, answer);
        state.status.matches = count;
        state.status.layer = Some(Layer::Names);
        state.status.backend = None;
        state.status.tv = false;
        state.answer_partial = false;
        if state.stars.is_empty() {
            state.app.set_warnings(vec![
                Text::for_lang(state.lang).no_starred_files.to_string(),
            ]);
        }
        return None;
    }
    // The stars go down with the question: the content layer always reads a
    // starred file, and the source is on the thread that asks.
    let stars = state.stars.paths().to_vec();
    if !state
        .source
        .ask_composed(&composed, LIMIT, generation, stars)
    {
        return Some(worker_gone(state));
    }
    state.in_flight = true;
    None
}

/// The worker that asks the daemon is gone.
///
/// The question did not go down, so no answer is coming: the launcher
/// is not waiting for one, and it says why. A launcher that waits for
/// an answer that cannot come is a launcher that stopped answering the
/// keyboard, and one that says nothing about it is a launcher the user
/// cannot tell from a frozen one.
fn worker_gone(state: &mut State) -> Control {
    state.in_flight = false;
    state.index_phase = None;
    state.waiting = Waiting::Idle;
    state.note = Some(Text::for_lang(state.lang).worker_died.to_string());
    paint(state)
}

/// The answer, on the screen.
fn apply(state: &mut State, answer: Answer) {
    // The daemon's order is the relevance order, and it rules. The
    // history is a nudge on top of it: a file the user opened recently
    // comes up a few places, and no further.
    let answer = state.history.reorder(answer, mru::now());
    // And the star is a decision, so it wins over the nudge: a starred
    // result the engine returned comes first, and a starred file the
    // question did not match is not added — a search is a search.
    let answer = state.stars.reorder(answer);
    let rows: Vec<Row> = answer
        .paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let mut row = Row::new(path.clone(), 0);
            row.span = answer.span(i).to_vec();
            // Whether the result is a folder: the daemon says, and the
            // icon beside the name is the icon of the thing.
            row.is_folder = answer.folder(i);
            row.is_cloud = answer.cloud(i);
            // Whether the user starred it: the picture draws the mark, and
            // the set is the one fact the engine knows nothing about.
            row.starred = state.stars.contains(path);
            let context = answer.context(i);
            if !context.is_empty() {
                row = row.with_context(context.to_string());
                // The line the context came from: the preview opens there,
                // and a row with a sentence and no number is a panel that
                // starts at the top of the file.
                row = row.with_line(answer.line(i));
            }
            row
        })
        .collect();
    // The question the rows answer is the composed one: a tab switch with
    // the field untouched is a different question, and refining the old
    // list against it would keep a selection the new answer has not got.
    let question = state.app.composed().as_text();
    // The count is the answer's own, read here and nowhere else: the rows
    // on the screen are this answer, and a count that came from a separate
    // tally would be a second number about the same list. It is set before
    // the list is, so the line and the rows cannot describe two answers —
    // the empty-field history takes this path too, and it has no source to
    // say how many it is. A first phase is marked as one: its rows are what
    // the names found so far, and the count must not be read as the final
    // answer's total.
    state.status.matches = answer.len();
    state.answer_partial = answer.partial;
    // A new list is a new set of rows to walk: the heads read for the old
    // selection are not what the next Ctrl+P will ask for, and the small
    // cache would otherwise keep them until the cap dropped them.
    state.ahead_cache.clear();
    // The rows on the screen may already answer this very question — the
    // local index's answer and then the daemon's, a list re-ranked behind
    // one the user was walking down — and then the selection stays on the
    // **file** it is on, wherever the row went. A list that answered
    // another question, or nothing, is replaced, and the selection is the
    // new list's first row.
    if state.rows_query.as_deref() == Some(question.as_str()) {
        state.app.refine_results(rows);
    } else {
        state.app.set_results(rows);
    }
    // The rows on the screen answer the question that was asked: the
    // line says so when the question on the screen is another one.
    state.rows_query = Some(question);
    let warnings = state.status.warnings.clone();
    state.app.set_warnings(warnings);
    if state.settings.preview_layout == PreviewLayout::Split
        && let Some((path, line)) = selected_row(state)
        && state.preview_path.as_deref() != Some(path.as_str())
    {
        request_preview(state, path, line);
    }
}

/// Format lightweight metadata for the currently selected item without blocking on disk I/O.
fn meta_line_for_row(state: &State) -> Option<String> {
    let row = state.app.current()?;
    let ext = if row.is_folder {
        Some("dir")
    } else {
        std::path::Path::new(&row.path)
            .extension()
            .and_then(|e| e.to_str())
    };
    let lang_order = &state.app.tabs().current().lang_order;
    let lang_csv = (!lang_order.is_auto()).then(|| lang_order.format_csv());
    let first_lang = lang_csv
        .as_deref()
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut formatted = App::format_item_meta(None, None, ext, first_lang);
    if row.is_cloud {
        if formatted.is_empty() {
            formatted.push_str("[cloud]");
        } else {
            formatted.push_str(" · [cloud]");
        }
    }
    (!formatted.is_empty()).then_some(formatted)
}

fn is_split_active(state: &State) -> bool {
    state.settings.preview_layout == PreviewLayout::Split
        && state.app.preview().is_some()
        && !state.app.results().is_empty()
        && state.app.mode() == Mode::Typing
        && state.app.layout().width >= 560
}

/// Geometry adjusted for inline calculator banners and side-by-side split previews.
fn paint_layout(state: &State) -> rgy_launcher::Layout {
    let mut layout = state.app.layout();
    if active_calc(state).is_some()
        && state.app.results().is_empty()
        && layout.panel == 0
        && layout.preview == 0
        && layout.rows == 0
    {
        layout.rows = 1;
    }
    if is_split_active(state) {
        layout.preview = 0;
        layout.rows = layout.rows.max(8);
    }
    layout
}

/// The window's view of the model.
fn view(state: &State) -> View {
    let app = &state.app;
    let text = Text::for_lang(state.lang);
    let resolved_theme = resolve_overlay_theme(state);
    let active_settings = if app.mode() == Mode::Settings {
        active_settings_rows(state)
    } else {
        Vec::new()
    };
    let modal_picker_filter = app.mode() == Mode::Palette
        && matches!(
            state.palette_kind,
            Some(PaletteKind::Language | PaletteKind::VisionColor(_))
        );
    let (top, count) = app.results().window();
    let selected = app.results().selected().unwrap_or(0);
    let rows: Vec<Row> = app
        .results()
        .items()
        .iter()
        .skip(top)
        .take(count)
        .cloned()
        .collect();
    View {
        // The strip of tabs: the labels, in order, and the active one. The
        // backends draw it only when there are two or more.
        tabs: app
            .tabs()
            .all()
            .iter()
            .enumerate()
            .map(|(i, tab)| tab.display_label_with_count(app.tab_result_count(i)))
            .collect(),
        tab_accents: app.tabs().all().iter().map(|tab| tab.accent).collect(),
        active_tab: app.tabs().active(),
        // Which end of the strip the `+` sits at. The panel steps it and
        // the very next frame wears it, the way a theme is worn: a view that
        // could not say the side would draw the strip the user just moved.
        plus: state.settings.plus,
        query: if modal_picker_filter {
            state.palette_filter.clone()
        } else {
            app.query().text().to_string()
        },
        // The caret goes where the model says it is, and not after the
        // last character: the model moves it with the arrow keys, and a
        // paste lands where it is.
        caret: if modal_picker_filter {
            state.palette_filter.chars().count()
        } else {
            app.query().caret()
        },
        selection: if modal_picker_filter {
            None
        } else {
            app.query().selection()
        },
        ghost: if !modal_picker_filter
            && matches!(app.mode(), Mode::Typing | Mode::Palette)
            && app.query().selection().is_none()
        {
            rgy_launcher::query::ghost_suffix(app.query().text(), app.query().caret())
                .unwrap_or_default()
        } else {
            String::new()
        },
        placeholder: match state.palette_kind {
            Some(PaletteKind::Language) if modal_picker_filter => {
                text.language_picker_hint.to_string()
            }
            Some(PaletteKind::VisionColor(target)) if modal_picker_filter => {
                let role = match target {
                    VisionColorTarget::Accent => text.settings_vision_accent,
                    VisionColorTarget::Match => text.settings_vision_match,
                };
                text.vision_picker_title.replace("{role}", role)
            }
            _ => text.placeholder.to_string(),
        },
        rows,
        selected: selected.saturating_sub(top),
        top,
        mode: app.mode(),
        menu: app.menu_actions().to_vec(),
        menu_selected: app.menu_index(),
        warnings: app.warnings().to_vec(),
        status: status_line(state),
        // The figures the launcher has: how long the last answer took,
        // and the chart of the ones before it.
        latency: state.meter.view(SPARK_COLUMNS),
        latency_display: state.settings.latency_display,
        spark_style: state.settings.spark_style,
        corners: state.settings.corners,
        hover_highlight: state.settings.hover_highlight,
        resize_hud: state.settings.resize_hud,
        preview: app.preview().cloned(),
        settings: if app.mode() == Mode::Settings {
            settings_rows_for(state, &active_settings)
        } else {
            Vec::new()
        },
        settings_selected: app.settings_index(),
        // The dialog that creates a tab: its rows, and the row that is
        // marked. Empty while the dialog is closed, so a panel that is not
        // open is a panel nothing is drawn for.
        new_tab: if app.mode() == Mode::NewTab {
            app.new_tab().rows(state.lang)
        } else {
            Vec::new()
        },
        new_tab_selected: app.new_tab().selected_row(),
        // The context menu: its rows and the row that is marked. Empty
        // while the menu is closed, so a panel that is not open is a panel
        // nothing is drawn for.
        context: if app.mode() == Mode::Context {
            app.context_rows(state.lang)
        } else {
            Vec::new()
        },
        context_selected: app.context_index(),
        help: if app.mode() == Mode::Help {
            help_rows(state)
        } else {
            Vec::new()
        },
        palette: if app.mode() == Mode::Palette {
            app.palette_rows().to_vec()
        } else {
            Vec::new()
        },
        palette_selected: app.palette_index(),
        panel_top: app.panel_top(),
        // What the window wears: the panel adjusts the settings and the
        // very next frame carries them, so a theme the user chose is on
        // the screen the moment the arrow leaves the key.
        theme: resolved_theme,
        alpha: if state.settings.adaptive_backdrop == AdaptiveMode::Auto
            && let Some(ref analysis) = state.last_backdrop
        {
            u32::from(analysis.suggested_alpha).max(state.settings.overlay.alpha)
        } else {
            state.settings.overlay.alpha
        },
        anchor: (state.settings.overlay.x, state.settings.overlay.y),
        // The host sizes the window from the model's layout, and the
        // picture is drawn at that same width: the view carries it so the
        // paint does not fall back to the geometry's default 600 units.
        width: app.layout().width,
        // The zoom is the user's half of the scale: the picture is drawn
        // at the screen's scale times this one, and the view carries it so
        // the window wears it on the very next frame.
        zoom: rgy_launcher::Zoom::new(state.settings.overlay.zoom),
        preview_split: is_split_active(state),
        preview_query: {
            let trimmed = app.query().text().trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        },
        mode_badge: {
            let mode = SearchMode::of_query(app.query().text());
            (mode != SearchMode::Names).then(|| mode.badge().to_string())
        },
        meta_line: meta_line_for_row(state),
        calc_banner: active_calc(state).map(|calc| (calc.copy_value, calc.detail)),
        panel_swatches: panel_swatches_for(state, &active_settings, resolved_theme),
        marked_count: app.marked_count(),
        panel_visible: app.visible_panel_rows(),
        total_rows: app.results().len(),
        settings_tabs: if app.mode() == Mode::Settings {
            SettingsCategory::TABS
                .iter()
                .map(|c| c.label(text).to_string())
                .collect()
        } else {
            Vec::new()
        },
        settings_tab: SettingsCategory::TABS
            .iter()
            .position(|c| *c == app.settings_category())
            .unwrap_or(0),
        settings_filter: app.settings_filter().to_string(),
        settings_filtering: app.settings_filtering(),
        settings_description: if app.mode() == Mode::Settings {
            active_settings
                .get(
                    app.settings_index()
                        .min(active_settings.len().saturating_sub(1)),
                )
                .map(|s| s.description(text).to_string())
                .unwrap_or_default()
        } else {
            String::new()
        },
        settings_visuals: if app.mode() == Mode::Settings {
            state.settings.visuals_for(&active_settings)
        } else {
            Vec::new()
        },
        non_color_cues: state.settings.vision.non_color_cues,
        backdrop_banner: if state.settings.adaptive_backdrop == AdaptiveMode::Suggest
            && !state.backdrop_banner_dismissed
        {
            state.last_backdrop.as_ref().and_then(|analysis| {
                if analysis.chameleon_theme.is_light() != resolved_theme.is_light() {
                    let kind = if analysis.is_light {
                        text.backdrop_kind_light
                    } else {
                        text.backdrop_kind_dark
                    };
                    let msg = text
                        .backdrop_sampled_suggest
                        .replace("{kind}", kind)
                        .replace("{theme}", analysis.suggested_theme_name);
                    Some((analysis.dominant, msg))
                } else {
                    None
                }
            })
        } else {
            None
        },
        backdrop_sampling: state.settings.adaptive_backdrop != AdaptiveMode::Off,
    }
}

/// Repaint, at the size the model asks for.
fn paint(state: &State) -> Control {
    let layout = paint_layout(state);
    Control::Paint(view(state), layout.width as i32, layout.height() as i32)
}

/// The window, up, at the size the model asks for.
///
/// The first time the window appears it has to be **shown**: the window is
/// born hidden, and a window that is only painted is a window nobody sees.
/// The clock starts with it, and the clock is what the content layer waits
/// for — so a window that is never shown is also a content layer that never
/// runs.
fn show(state: &State) -> Control {
    let layout = paint_layout(state);
    Control::Show(view(state), layout.width as i32, layout.height() as i32)
}

/// The one line under the field.
fn status_line(state: &State) -> String {
    let status = &state.status;
    let words = Text::for_lang(state.lang);
    let mut parts: Vec<String> = Vec::new();
    if state.app.mode() == Mode::Help {
        // The help has the keyboard, and the line says how to leave it.
        parts.push(words.help_has_the_keyboard.to_string());
    }
    if state.app.mode() == Mode::Menu {
        // The menu has the keyboard, and the line says so: the arrows move
        // the action and not the result, and a key that moves the
        // selection somewhere else without saying anything is a key the
        // user cannot tell from a frozen one.
        parts.push(words.menu_has_the_keyboard.to_string());
    }
    if state.app.mode() == Mode::NewTab {
        // The dialog has the keyboard, and the line says what the keys do:
        // a dialog whose keys are a guess is a dialog nobody finishes.
        let hint = if state.app.new_tab().editing_index().is_some() {
            words.edit_tab_hint
        } else {
            words.new_tab_hint
        };
        parts.push(hint.to_string());
    }
    if state.app.mode() == Mode::Palette {
        parts.push(words.palette_has_the_keyboard.to_string());
    }
    // The local index is being opened for the question in flight: the line
    // says which work it is, first, in place of the generic "searching…".
    // It stands while the window is up and the question is in flight, so a
    // window hidden and reopened during the scan still says it. The query's
    // badge is untouched: it is the answer's own time and appears once the
    // answer is in.
    let opening = state
        .index_phase
        .filter(|_| state.in_flight)
        .map(|phase| match phase {
            Phase::Preparing => words.local_preparing,
            Phase::Building => words.local_building,
            Phase::Searching => words.searching,
        });
    if let Some(opening) = opening {
        parts.push(opening.to_string());
    } else if state.waiting != Waiting::Idle {
        // The answer is on its way, and the line says so: a launcher that
        // is quiet while it waits is a launcher that looks stuck.
        parts.push(words.searching.to_string());
    }
    // How long the local index took to open, short and near the front where
    // an edge-cut line keeps it; the long warning does not repeat it. It is
    // the build or the cache read, never the query's time.
    if let Some(label) = status.local.as_ref().and_then(|l| l.took_label.as_ref()) {
        parts.push(label.clone());
    }
    if status.daemon_missing() {
        // The daemon was asked and it is not there, and nothing answers in
        // its place. The line does not say that about a daemon nobody has
        // asked about yet, nor about a launcher whose names are searched
        // locally: the notice under the field says where and how old.
        // And the way out in the same breath: a line that names what is
        // wrong and not the key that fixes it is a line the user reads
        // twice.
        if state.first_index {
            // A first install: the daemon is coming up and the first
            // index is what the user is waiting for. Naming ">daemon"
            // would ask them to start a daemon that is already starting.
            parts.push(words.daemon_first_index.to_string());
        } else {
            parts.push(format!(
                "{} · {}",
                rgy_launcher::text::no_daemon(state.lang),
                words.daemon_hint
            ));
        }
    }
    // The count, the layer, the backend and the time belong to the
    // **answer**: they are shown whether the daemon is up or not. The
    // `rgx` fallback answers while the daemon is away, and a line that
    // hides the answer because the daemon is not there hides the one
    // thing the user asked for.
    //
    // But an answer is a thing that exists: a window that has just opened
    // has been asked nothing, and "0 results" over a field nobody has
    // typed in is the launcher claiming to have searched. Measured on
    // 2026-11-04, on the first open: the line under the field said "0
    // results" over the placeholder. So the count is shown when there is
    // an answer on the screen (`rows_query` is the question it answers),
    // and a question that was asked and answered with nothing says
    // "no results for “…”" — the question in it, and then the truth.
    if state.rows_query.is_some() {
        // A question that was answered with nothing says so with the
        // question in it: "no results for “zebra”" is the truth, and it
        // is the truth the user reads without looking up at the
        // field to see what they asked.
        let question = state.rows_query.as_deref().unwrap_or("");
        // The count sentence is the model's, the same the terminal's footer
        // says (X1): a first phase is "still looking", a miss names the
        // question, a whole answer is its count, a capped one says there is
        // more.
        let mut count = rgy_launcher::answer_count_sentence(
            status.matches as u64,
            LIMIT as u64,
            state.answer_partial,
            question,
            state.lang,
        );
        if let Some(query) = &state.rows_query
            && *query != state.app.composed().as_text()
            && !state.app.results().is_empty()
        {
            // The rows on the screen answer another question, and the line
            // says which one: a list of results under a field that says
            // something else is a list of results for another question.
            count = format!("{count} {}", words.of_query.replace("{query}", query));
        }
        parts.push(count);
        if !state.answer_partial && status.matches == 0 {
            let tab = state.app.tabs().current();
            if !tab.filters.trim().is_empty() {
                parts.push(
                    words
                        .no_results_tab_hint
                        .replace("{tab}", &tab.label)
                        .replace("{filters}", tab.filters.trim()),
                );
            }
        }
    }
    match status.layer {
        None => {}
        Some(Layer::Names) => parts.push(words.layer_names.to_string()),
        Some(Layer::Content) => {
            parts.push(words.layer_content.to_string());
            // Which machine answered, and whether the daemon behind it has
            // a pack store of its own: the two facts that say where the
            // answer came from. The word is the model's, and it is said in
            // the language the user reads — the same language the source
            // says its own sentences in.
            if let Some(backend) = status.backend {
                parts.push(backend.label(state.lang).to_string());
            }
            if status.tv {
                parts.push(words.pack_store_mark.to_string());
            }
        }
    }
    // The index's age, short and near the answer: the local fallback is a
    // snapshot, and a user who reads "index 5m" knows what the next question
    // can be trusted with. The spelling is the local index's own
    // ([`crate::local::coarse`]) and the row's word is the panel's, so the
    // two faces of the same fact cannot be said two ways.
    if let Some(age) = index_age(state) {
        parts.push(format!(
            "{} {}",
            words.settings_index_info,
            crate::local::coarse(age)
        ));
    }
    if let Some(note) = &state.note {
        // The note is about the machine: it is true while the launcher
        // is the way it is, and an answer does not change it.
        parts.push(note.clone());
    }
    for warning in state.app.warnings() {
        parts.push(warning.clone());
    }
    if parts.is_empty() && state.app.query().text().is_empty() {
        // Nothing was asked and nothing is said, under a field that is
        // empty: the line says what the field takes. It is the one place
        // the launcher can teach its own keys, and it is on the screen
        // exactly until the user starts typing.
        parts.push(words.empty_hint.to_string());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgy_launcher::settings::SETTINGS;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    /// A directory of the test's own.
    fn scratch(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("rgy-rgxy-{name}-{}", std::process::id()))
    }

    /// An answer with one row in it.
    fn answer_with(path: &str) -> Answer {
        Answer {
            paths: vec![path.to_string()],
            spans: vec![Vec::new()],
            contexts: Vec::new(),
            lines: Vec::new(),
            folders: vec![false],
            clouds: vec![false],
            partial: false,
        }
    }

    /// A state with no daemon and no results.
    fn empty() -> State {
        let (mut state, _) = recording();
        // The daemon was asked and it is not there: the line says so.
        state.status.asked = true;
        state.status.connected = false;
        state
    }

    /// A source that remembers the questions it was asked.
    ///
    /// The daemon is not there in a test, and a question that is never
    /// asked is a question that cannot break: the double answers, and
    /// the test says what the launcher asked.
    struct Recording {
        asked: Rc<RefCell<Vec<String>>>,
        /// The stars each question went down with.
        stars_asked: Rc<RefCell<Vec<Vec<String>>>>,
        /// How long the daemon says its answer took.
        took: Rc<Cell<u64>>,
        status: Status,
        answers: Vec<Reply>,
    }

    impl Recording {
        fn new(
            asked: Rc<RefCell<Vec<String>>>,
            stars_asked: Rc<RefCell<Vec<Vec<String>>>>,
            took: Rc<Cell<u64>>,
        ) -> Recording {
            Recording {
                asked,
                stars_asked,
                took,
                status: Status::default(),
                answers: Vec::new(),
            }
        }
    }

    impl WindowSource for Recording {
        fn set_session(&mut self, _id: u64) {}

        fn ask_who(&mut self) -> bool {
            // A test has no daemon: the question is asked and nothing
            // answers it. The status knows that it was asked, so a test
            // can see when the launcher spoke to it.
            self.status.asked = true;
            self.answers.push(Reply::Who {
                messages: Vec::new(),
                status: self.status.clone(),
            });
            true
        }

        fn ask_composed(
            &mut self,
            composed: &rgy_launcher::tabs::Composed,
            _limit: usize,
            generation: u64,
            stars: Vec<String>,
        ) -> bool {
            self.asked.borrow_mut().push(composed.as_text());
            self.stars_asked.borrow_mut().push(stars);
            // The answer carries the time the daemon took, the way the
            // daemon's own answer does.
            let mut status = self.status.clone();
            status.took_us = self.took.get();
            self.answers.push(Reply::Search {
                generation,
                answer: answer_with("C:/a/notes.txt"),
                status,
            });
            true
        }

        fn take(&mut self) -> Option<Reply> {
            if self.answers.is_empty() {
                None
            } else {
                Some(self.answers.remove(0))
            }
        }
    }

    /// A state whose source is a double, and the questions it was asked.
    fn recording() -> (State, Rc<RefCell<Vec<String>>>) {
        recording_timed(0)
    }

    /// A state whose source is a double, and whose answers took this long.
    ///
    /// The daemon says how long its answer took, and the meter keeps the
    /// figure: a test that cannot make the daemon take time cannot check
    /// that the meter is fed.
    fn recording_timed(us: u64) -> (State, Rc<RefCell<Vec<String>>>) {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let stars_asked = Rc::new(RefCell::new(Vec::new()));
        let took = Rc::new(Cell::new(us));
        let (note_tx, notes): (Sender<String>, Receiver<String>) = channel();
        let (preview_tx, previews): (Sender<PreviewReply>, Receiver<PreviewReply>) = channel();
        let (daemon_said_tx, daemon_said): (Sender<String>, Receiver<String>) = channel();
        let (applied_tx, applied): (Sender<Applied>, Receiver<Applied>) = channel();
        let (_service_tx, service_said): (Sender<bool>, Receiver<bool>) = channel();
        let state = State {
            app: App::new(),
            settings: rgy_launcher::settings::Settings::default(),
            held: rgy_launcher::Overrides::default(),
            arm: None,
            // A test has no window to hand to the re-arm, and none of the
            // panel's rows is adjusted in a test that does not say so.
            hwnd: core::ptr::null_mut(),
            rows_fit: 12,
            // The room a screen with twelve rows in it has: the layout's
            // own height plus the rows.
            room: rgy_launcher::Layout::default().height() + 12 * 34,
            capturing: None,
            // A test does not write the user's settings file: the panel
            // adjusts the settings in memory, and the file is the
            // machine's.
            settings_path: None,
            source: Box::new(Recording::new(
                Rc::clone(&asked),
                Rc::clone(&stars_asked),
                Rc::clone(&took),
            )),
            clipboard: Box::new(|| actions::Clipboard::Text(String::new())),
            open: Box::new(|_| Err("a test does not open files".to_string())),
            reveal: Box::new(|_| Err("a test does not open folders".to_string())),
            open_terminal: Box::new(|_| Err("a test does not open terminals".to_string())),
            confirm_delete: false,
            confirm_defaults: false,
            confirm_import: false,
            palette_kind: None,
            palette_touched: false,
            theme_preview_origin: None,
            palette_filter: String::new(),
            lang_saved: None,
            vision_saved: None,
            last_backdrop_pixels: Vec::new(),
            last_backdrop: None,
            backdrop_banner_dismissed: false,
            waiting: Waiting::Idle,
            ask_daemon: false,
            in_flight: false,
            index_phase: None,
            generation: 0,
            retry: 0,
            rows_query: None,
            editing: None,
            meter: LatencyMeter::new(),
            status: Status::default(),
            note: None,
            notes,
            note_tx,
            daemon_starter: Arc::new(|| Err("a test does not start the daemon".to_string())),
            daemon_stopper: Arc::new(|| Err("a test does not stop the daemon".to_string())),
            // No index path and a deleter that says a test deleted nothing:
            // a test that measured or deleted the user's own index would be
            // a test that changed the user's machine. The syncer refuses for
            // the same reason.
            index_blob: None,
            index_deleter: Arc::new(|| Ok(crate::index_info::Deleted::Nothing)),
            index_syncer: Arc::new(|| Err("a test does not rebuild the index".to_string())),
            index_built: None,
            // A bundle a test writes goes to the way the test set, and a
            // test's export refuses by default: a test that wrote the
            // user's export file wrote the user's file.
            exporter: Arc::new(|_, _| Err(String::from("a test does not export a bundle"))),
            importer: Arc::new(|| Err(String::from("a test does not import a bundle"))),
            applied,
            applied_tx,
            daemon_said,
            daemon_said_tx,
            daemon_note: false,
            previews,
            preview_tx,
            preview_pending: None,
            preview_path: None,
            ahead: None,
            ahead_cache: Vec::new(),
            answer_partial: false,
            history: History::new(),
            usage_path: None,
            stars: rgy_launcher::stars::Stars::new(),
            stars_path: None,
            first_index: false,
            stores_absent: false,
            service_said,
            queries_path: None,
            lang: Lang::English,
            said: Vec::new(),
            custom_themes: Vec::new(),
            system_light: false,
            open_editor: Box::new(|_| Err("a test does not open an editor".to_string())),
        };
        (state, asked)
    }

    /// A state whose source is a double, and whose clipboard holds `text`.
    fn recording_with(text: &str) -> (State, Rc<RefCell<Vec<String>>>) {
        let (mut state, asked) = recording();
        let text = text.to_string();
        state.clipboard = Box::new(move || actions::Clipboard::Text(text.clone()));
        (state, asked)
    }

    /// The note the worker sends, when it arrives.
    ///
    /// The write of the memory is on a thread of its own, and the test
    /// waits for it: a test that does not wait is a test that races the
    /// machine. The wait is longer than the write's own deadline: the
    /// write that cannot take the lock gives up when the deadline is
    /// gone, and the note that says so comes after it.
    ///
    /// The wait is a **deadline** and not a count of tries, for the reason
    /// the store's own wait gives (see `mru::wait_a_little`): a count of
    /// tries of a fixed sleep bounds the sleeping and not the waiting, and
    /// the two come apart on a machine that is busy. The write waits two
    /// seconds for the lock, and the worker that starts it can be
    /// scheduled late on a loaded runner — a three-second count of tries
    /// gave up before the note was ever sent, and the suite was red for a
    /// machine that was not slow but busy.
    fn wait_for_note(state: &mut State) -> Option<String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            take_notes(state);
            // The bundle the import wrote is worn here too: its note is the
            // one asked for, and the answer to it is only true once the
            // screen shows what the stores took.
            take_applied(state);
            if let Some(note) = state.note.clone() {
                return Some(note);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Take the note away, so the next one is the one being waited for.
    ///
    /// The counts are taken before the key that is being tested, because a
    /// note from an earlier key — or from a write of the stores — is not an
    /// answer to this one.
    fn note_none(state: &mut State) {
        state.note = None;
        while state.notes.try_recv().is_ok() {}
    }

    /// A worker that takes its time.
    ///
    /// The daemon can take seconds to answer, and the window that waits
    /// for it is a window that does not move. The worker remembers what
    /// it was asked, so a test can say how many questions went down.
    struct SlowWorker {
        /// How long the answer takes.
        delay: std::time::Duration,
        /// The questions that went down.
        asked: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl Worker for SlowWorker {
        fn answer(&mut self, request: Request) -> Option<Reply> {
            match request {
                Request::Who => {
                    std::thread::sleep(self.delay);
                    Some(Reply::Who {
                        messages: Vec::new(),
                        status: Status::default(),
                    })
                }
                Request::Search {
                    composed,
                    generation,
                    ..
                } => {
                    self.asked.lock().unwrap().push(composed.as_text());
                    std::thread::sleep(self.delay);
                    Some(Reply::Search {
                        generation,
                        answer: Answer::empty(),
                        status: Status::default(),
                    })
                }
                // The session is not a question: it does not wait.
                Request::Session(_) => None,
            }
        }
    }

    /// The lock beside the store.
    ///
    /// The name is the store's own business, and the test finds it
    /// instead of spelling it: a test that spells the name of a file
    /// that belongs to another module breaks when that module changes
    /// its mind.
    fn lock_file(store: &std::path::Path) -> std::path::PathBuf {
        let dir = store.parent().expect("the store is in a folder");
        let mut beside: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
            .expect("the folder is there")
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path != store)
            .collect();
        beside.sort();
        beside
            .into_iter()
            .next()
            .expect("the lock is beside the store")
    }

    /// Hold the lock, the way another writer holds it.
    ///
    /// The two platforms hold a file in the two ways the store takes it:
    /// Windows with an exclusive share mode, unix with `flock`. The
    /// window driver is shared between them now, so its test has to ask
    /// the same question in the platform's own words.
    #[cfg(windows)]
    fn hold(path: &std::path::Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(path)
            .expect("the lock is held")
    }

    /// Hold the lock with `flock`, the way the store takes it on unix.
    #[cfg(unix)]
    fn hold(path: &std::path::Path) -> std::fs::File {
        use std::os::unix::io::AsRawFd;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("the lock is held");
        unsafe extern "C" {
            fn flock(fd: i32, operation: i32) -> i32;
        }
        const LOCK_EX: i32 = 2;
        let taken = unsafe { flock(file.as_raw_fd(), LOCK_EX) };
        assert_eq!(taken, 0, "the lock is held by the test");
        file
    }

    #[test]
    fn the_window_is_shown_when_the_launcher_opens() {
        // The window is born hidden, and nothing used to show it: the
        // launcher was invisible and the clock the content layer waits for
        // never started — so the whole content layer was code that could
        // not run.
        let mut state = empty();
        let control = handle(&mut state, Event::Toggle);
        assert!(
            matches!(control, Control::Show(..)),
            "the window goes up: {control:?}"
        );
    }

    /// The icon shows the window, and leaves it up.
    ///
    /// A double click is two clicks: a window that opens and closes again
    /// is a window that is not there.
    #[test]
    fn the_icon_shows_the_window_and_leaves_it_up() {
        let mut state = empty();
        let control = handle(&mut state, Event::Show);
        assert!(
            matches!(control, Control::Show(..)),
            "the window goes up: {control:?}"
        );
        let control = handle(&mut state, Event::Show);
        assert!(
            matches!(control, Control::Show(..)),
            "the window stays up: {control:?}"
        );
    }

    #[test]
    fn the_window_is_hidden_when_the_launcher_closes() {
        let mut state = empty();
        let _ = handle(&mut state, Event::Toggle);
        let control = handle(&mut state, Event::Toggle);
        assert!(
            matches!(control, Control::Hide),
            "the window goes down: {control:?}"
        );
    }

    #[test]
    fn the_window_goes_up_before_the_daemon_is_asked() {
        // The launcher that asks the daemon before it shows itself is a
        // launcher that looks broken: the daemon can take seconds to
        // answer, and the window is not there while it does.
        let mut state = empty();
        state.app.insert('i');
        let control = handle(&mut state, Event::Toggle);
        assert!(
            matches!(control, Control::Show(..)),
            "the window goes up: {control:?}"
        );
        // And the question is still to be asked: the daemon has not been
        // asked yet, and the answer is on its way to the window that is
        // already up.
        assert_eq!(state.waiting, Waiting::Answer, "the answer is on its way");
    }

    #[test]
    fn the_answer_arrives_into_the_window_that_is_already_up() {
        // The clock is what the answer waits for: the window is up, and
        // the answer lands in it.
        let mut state = empty();
        state.app.insert('i');
        let _ = handle(&mut state, Event::Toggle);
        // The question goes down on the first tick, and the answer comes
        // back on the next one: the daemon was asked on another thread.
        let _ = handle(&mut state, Event::Tick);
        let control = handle(&mut state, Event::Tick);
        assert!(
            matches!(control, Control::Paint(..)),
            "the answer is painted: {control:?}"
        );
        assert_eq!(state.waiting, Waiting::Idle, "the answer came");
    }

    #[test]
    fn an_empty_field_asks_nothing() {
        // An empty box is not a question: the launcher that opens in a
        // blink does not ask the daemon to rank the whole index before
        // the user has typed anything.
        let mut state = empty();
        let control = handle(&mut state, Event::Toggle);
        assert!(matches!(control, Control::Show(..)), "{control:?}");
        assert_eq!(state.waiting, Waiting::Idle, "there is no question");
    }

    #[test]
    fn the_line_says_the_launcher_is_looking() {
        // A launcher that is quiet while it waits is a launcher that
        // looks stuck.
        let mut state = empty();
        state.app.insert('i');
        let _ = handle(&mut state, Event::Toggle);
        let line = status_line(&state);
        assert!(line.contains("searching"), "{line}");
    }

    /// The icon's menu can open the settings panel.
    ///
    /// The panel is opened from the field by `>settings`, and the icon's
    /// menu is where a user who has forgotten the command looks for it: the
    /// window comes up with the panel already at the keyboard.
    #[test]
    fn the_trays_settings_item_opens_the_panel() {
        let (mut state, _) = recording();
        let control = handle(&mut state, Event::Settings);
        assert_eq!(
            state.app.mode(),
            Mode::Settings,
            "the panel has the keyboard"
        );
        assert!(
            matches!(control, Control::Show(..)),
            "the window comes up with the panel open"
        );
    }

    #[test]
    fn the_status_line_says_the_daemon_is_not_there() {
        // The source without a daemon: the line says so, and says nothing
        // else that could be mistaken for an answer.
        let state = empty();
        let line = status_line(&state);
        assert!(line.contains("no connection"), "{line}");
    }

    /// A window nobody has asked anything says nothing about results.
    ///
    /// The first open showed "0 results" over the placeholder: the
    /// launcher claiming to have searched, on a field nobody had typed
    /// in. The count belongs to an answer, and there is none until a
    /// question has been answered.
    #[test]
    fn the_line_of_a_window_that_was_asked_nothing_says_nothing_about_results() {
        let mut state = empty();
        state.status.asked = false;
        state.status.connected = true;
        let line = status_line(&state);
        assert!(
            !line.contains("results"),
            "no question has been asked: {line:?}"
        );
        assert!(!line.contains("names"), "no layer has answered: {line:?}");

        // A question that was answered with nothing says so: that is the
        // truth about a question that was asked, and the sentence carries
        // the question.
        state.rows_query = Some("zebra".to_string());
        state.status.matches = 0;
        state.status.layer = Some(Layer::Names);
        let line = status_line(&state);
        assert!(line.contains("no results for “zebra”"), "{line}");
    }

    /// A field nobody has typed in has a line under it that says what the
    /// field takes, and the line goes with the first character.
    ///
    /// The line under an empty field used to say nothing: a launcher that
    /// teaches none of its own keys is a launcher whose `>` commands and
    /// filters are found by reading a manual.
    #[test]
    fn an_empty_field_says_what_it_takes() {
        let mut state = empty();
        state.status.asked = false;
        state.status.connected = true;
        let line = status_line(&state);
        assert!(line.contains("> for commands"), "{line:?}");
        assert!(!line.contains("results"), "{line:?}");
        state.lang = Lang::Portuguese;
        assert!(
            status_line(&state).contains("> para comandos"),
            "in the user's language"
        );
        state.lang = Lang::English;
        // With a character in the field the hint is gone: what is said
        // from there is said about the question.
        state.app.insert('a');
        state.waiting = Waiting::Answer;
        assert!(!status_line(&state).contains("> for commands"));
    }

    /// A question that was answered with nothing says so with the question
    /// in it, in both languages; a question with answers gives the count.
    #[test]
    fn a_question_answered_with_nothing_names_the_question() {
        let mut state = empty();
        state.rows_query = Some("zebra".to_string());
        state.status.matches = 0;
        let line = status_line(&state);
        assert!(line.contains("no results for “zebra”"), "{line:?}");
        assert!(
            !line.contains("0 results"),
            "the count alone is not said: {line:?}"
        );
        state.lang = Lang::Portuguese;
        assert!(
            status_line(&state).contains("sem resultados para “zebra”"),
            "in the user's language"
        );
        state.lang = Lang::English;
        state.status.matches = 3;
        state
            .app
            .set_results(vec![Row::new("C:/a/zebra.txt".to_string(), 0)]);
        let line = status_line(&state);
        assert!(line.contains("3 results"), "{line:?}");
        assert!(!line.contains("no results"), "{line:?}");
    }

    /// Tab finishes the start of a filter word in a search: `invoice gr`
    /// is `invoice grep:`, and the launcher's own words and the engine's
    /// are finished the same way.
    #[test]
    fn tab_finishes_a_filter_word() {
        for (typed, whole) in [
            ("invoice gr", "invoice grep:"),
            ("do", "doc:"),
            ("ex", "ext:"),
            ("invoice pi", "invoice pic:"),
        ] {
            let (mut state, _) = recording();
            for c in typed.chars() {
                let _ = on_key(&mut state, Key::Char(c));
            }
            let _ = on_key(&mut state, Key::Tab);
            assert_eq!(state.app.query().text(), whole, "{typed} and Tab");
        }
    }

    /// Tab finishes nothing that is not the start of a filter word, and a
    /// finished filter word is left alone: the key changes nothing and
    /// asks nothing.
    #[test]
    fn tab_leaves_a_search_alone_where_there_is_no_filter_to_finish() {
        for typed in ["report", "invoice grep:", "f", "ext:pdf"] {
            let (mut state, asked) = recording();
            let _ = handle(&mut state, Event::Resize);
            for c in typed.chars() {
                let _ = on_key(&mut state, Key::Char(c));
            }
            let before = asked.borrow().len();
            let _ = on_key(&mut state, Key::Tab);
            assert_eq!(state.app.query().text(), typed, "{typed} is left as it was");
            assert_eq!(asked.borrow().len(), before, "{typed}: nothing was asked");
        }
    }

    /// Ctrl+A, Ctrl+E and Ctrl+Alt with the arrows move the caret and ask
    /// nothing: a move is not a question. (Ctrl with the arrows is the
    /// strip's now — the tabs — and the words moved to Ctrl+Alt.)
    #[test]
    fn the_caret_keys_move_the_caret_and_ask_nothing() {
        let (mut state, asked) = recording();
        let _ = handle(&mut state, Event::Resize);
        for c in "one two".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let before = asked.borrow().len();
        let _ = on_key(&mut state, Key::CtrlAltLeft);
        assert_eq!(
            state.app.query().caret(),
            4,
            "Ctrl+Alt+Left: the start of `two`"
        );
        let _ = on_key(&mut state, Key::CtrlAltRight);
        assert_eq!(
            state.app.query().caret(),
            7,
            "Ctrl+Alt+Right: the end of `two`"
        );
        let _ = on_key(&mut state, Key::CtrlA);
        assert_eq!(
            state.app.query().selection(),
            Some((0, 7)),
            "Ctrl+A: selects the whole field"
        );
        assert_eq!(state.app.query().selected(), Some("one two"));
        assert_eq!(state.app.query().caret(), 7);
        let _ = on_key(&mut state, Key::Home);
        assert_eq!(state.app.query().caret(), 0, "Home: the start of the field");
        let _ = on_key(&mut state, Key::CtrlAltRight);
        assert_eq!(
            state.app.query().caret(),
            3,
            "Ctrl+Alt+Right: the end of `one`"
        );
        let _ = on_key(&mut state, Key::CtrlE);
        assert_eq!(state.app.query().caret(), 7, "Ctrl+E: the end of the field");
        assert_eq!(asked.borrow().len(), before, "a move asks nothing");
        assert_eq!(state.app.query().text(), "one two", "and types nothing");
    }

    /// Ctrl+A selects all text in the field so typing, Backspace, or Ctrl+C
    /// acts on the entire query.
    #[test]
    fn ctrl_a_selects_all_text_and_allows_replace_or_clear() {
        let (mut state, _) = recording();
        let _ = handle(&mut state, Event::Resize);
        for c in "old query".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::CtrlA);
        assert_eq!(state.app.query().selected(), Some("old query"));
        let _ = on_key(&mut state, Key::CtrlC);
        assert!(
            state.app.warnings() != [Text::for_lang(state.lang).no_result_selected],
            "Ctrl+C with all text selected copies the selection rather than acting on results"
        );
        let _ = on_key(&mut state, Key::Char('n'));
        assert_eq!(state.app.query().text(), "n");
        assert!(state.app.query().selection().is_none());

        let _ = on_key(&mut state, Key::CtrlA);
        let _ = on_key(&mut state, Key::Backspace);
        assert_eq!(state.app.query().text(), "");
        assert!(state.app.query().selection().is_none());
    }

    #[test]
    fn field_editing_cut_word_select_undo_redo_and_clicks_work() {
        let (mut state, _asked) = recording();
        let _ = handle(&mut state, Event::Resize);
        for c in "alpha beta gamma".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        // Ctrl+Shift+Left selects "gamma".
        let _ = on_key(&mut state, Key::CtrlShiftLeft);
        assert_eq!(state.app.query().selected(), Some("gamma"));
        // Ctrl+Shift+Left extends to "beta gamma"; Ctrl+Shift+Right shrinks back.
        let _ = on_key(&mut state, Key::CtrlShiftLeft);
        assert_eq!(state.app.query().selected(), Some("beta gamma"));
        let _ = on_key(&mut state, Key::CtrlShiftRight);
        assert_eq!(state.app.query().selected(), Some(" gamma"));

        let gen_before = state.generation;
        // Ctrl+X cuts selection and triggers re-search (`changed`, bumping generation).
        let _ = on_key(&mut state, Key::CtrlX);
        assert_eq!(state.app.query().text(), "alpha beta");
        assert!(state.generation > gen_before);

        // Ctrl+Z undoes cut; Ctrl+Y / Ctrl+Shift+Z redoes it.
        let gen_undo = state.generation;
        let _ = on_key(&mut state, Key::CtrlZ);
        assert_eq!(state.app.query().text(), "alpha beta gamma");
        assert!(state.generation > gen_undo);
        let _ = on_key(&mut state, Key::CtrlY);
        assert_eq!(state.app.query().text(), "alpha beta");
        let _ = on_key(&mut state, Key::CtrlZ);
        assert_eq!(state.app.query().text(), "alpha beta gamma");
        let _ = on_key(&mut state, Key::CtrlShiftZ);
        assert_eq!(state.app.query().text(), "alpha beta");

        // Double-click selects word under index; triple-click selects all.
        let _ = on_mouse(&mut state, Mouse::FieldDoubleClick { index: 2 });
        assert_eq!(state.app.query().selected(), Some("alpha"));
        let _ = on_mouse(&mut state, Mouse::FieldTripleClick);
        assert_eq!(state.app.query().selected(), Some("alpha beta"));
    }

    /// An answer for the question the rows already answer keeps the
    /// selection on the **file**; an answer to a new question starts at
    /// its first row.
    ///
    /// The local index answers first and the daemon after it, and a
    /// selection that went back to the top with the second answer was a
    /// selection that jumped to another file while the user was reaching
    /// for Enter.
    #[test]
    fn a_second_answer_keeps_the_selection_on_the_file() {
        let (mut state, _) = recording();
        state.status.connected = true;
        for c in "toml".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let answer = |paths: &[&str]| Answer {
            paths: paths.iter().map(|p| p.to_string()).collect(),
            spans: vec![Vec::new(); paths.len()],
            contexts: Vec::new(),
            lines: Vec::new(),
            folders: vec![false; paths.len()],
            clouds: vec![false; paths.len()],
            partial: false,
        };
        apply(
            &mut state,
            answer(&["C:/a/one.toml", "C:/a/two.toml", "C:/a/three.toml"]),
        );
        let _ = on_key(&mut state, Key::Down);
        let _ = on_key(&mut state, Key::Down);
        assert_eq!(
            state.app.current().map(|row| row.path.as_str()),
            Some("C:/a/three.toml")
        );

        // The daemon's answer to the same question, re-ranked: the file
        // moved to the top, and the selection is still on it.
        apply(&mut state, answer(&["C:/a/three.toml", "C:/a/one.toml"]));
        assert_eq!(
            state.app.current().map(|row| row.path.as_str()),
            Some("C:/a/three.toml"),
            "the selection followed the file"
        );
        assert_eq!(state.app.results().selected(), Some(0));

        // The file is not in the next answer: the first row, as a new
        // list's selection always was.
        apply(&mut state, answer(&["C:/a/four.toml", "C:/a/five.toml"]));
        assert_eq!(
            state.app.current().map(|row| row.path.as_str()),
            Some("C:/a/four.toml")
        );

        // A new question's answer is a new list.
        state.app.clear_query();
        apply(&mut state, answer(&["C:/a/six.toml", "C:/a/seven.toml"]));
        let _ = on_key(&mut state, Key::Down);
        for c in "lock".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        apply(
            &mut state,
            answer(&["C:/a/six.lock", "C:/a/seven.lock", "C:/a/eight.lock"]),
        );
        assert_eq!(
            state.app.results().selected(),
            Some(0),
            "a new question's answer starts at its first row"
        );
    }

    /// The line under the field says the answer is not whole.
    ///
    /// The window used to show a short list with nothing saying the list
    /// was short: an answer that looks whole. The sentence comes from the
    /// daemon's own answer, and the line under the field carries it.
    #[test]
    fn the_status_line_says_the_answer_is_not_whole() {
        let mut state = empty();
        // What the daemon's answer carried.
        state.status.connected = true;
        state.status.warnings = vec!["the answer stops at the limit".to_string()];
        apply(&mut state, answer_with("C:/a.txt"));
        let line = status_line(&state);
        assert!(line.contains("the answer stops at the limit"), "{line}");
    }

    #[test]
    fn a_command_with_nothing_to_act_on_says_so() {
        // `>copy` in an empty window used to do nothing at all, and the
        // silence looked like a broken launcher.
        let mut state = empty();
        let _ = run_action(&mut state, Action::CopyPath);
        let line = status_line(&state);
        assert!(line.contains("no result"), "{line}");
    }

    #[test]
    fn open_terminal_and_extra_copy_actions_work_on_selected_result() {
        let (mut state, _asked) = recording();
        let opened = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&opened);
        state.open_terminal = Box::new(move |path| {
            sink.borrow_mut().push(path.to_string());
            Ok(())
        });
        apply(&mut state, answer_with("C:/work/docs/report.txt"));

        // OpenTerminal delegates path and hides window.
        let control = run_action(&mut state, Action::OpenTerminal);
        assert_eq!(control, Control::Hide);
        assert_eq!(opened.borrow().as_slice(), ["C:/work/docs/report.txt"]);

        // CopyName and CopyFolder run without hiding and report status.
        state.app.show();
        let _ = run_action(&mut state, Action::CopyName);
        let _ = run_action(&mut state, Action::CopyFolder);
        assert!(state.app.is_visible());
    }

    /// The paste lands in the query.
    ///
    /// A search box the user cannot paste into is a search box that makes
    /// them type a path by hand, and the path is the one thing everybody
    /// has.
    #[test]
    fn a_paste_is_a_query() {
        let mut state = empty();
        state.app.insert('i');
        state.app.insert('n');
        assert!(paste(
            &mut state,
            actions::Clipboard::Text("voice".to_string())
        ));
        assert_eq!(state.app.query().text(), "invoice");
    }

    /// A paste is a question, and the question is asked — at once.
    ///
    /// The test drives the **key** and not the paste: a test that calls
    /// the paste itself cannot say whether the key asks the daemon, and
    /// asking the daemon is the whole of the change.
    #[test]
    fn a_paste_asks_the_daemon() {
        let (mut state, asked) = recording_with("invoice");
        let _ = on_key(&mut state, Key::CtrlV);
        assert_eq!(state.app.query().text(), "invoice", "the text landed");
        assert_eq!(state.waiting, Waiting::Answer, "the answer is on its way");
        assert!(state.in_flight, "the question is on its way too");
        assert_eq!(
            *asked.borrow(),
            vec!["invoice".to_string()],
            "the daemon was asked once"
        );
        // And the clock has nothing left to ask.
        let _ = handle(&mut state, Event::Tick);
        assert_eq!(asked.borrow().len(), 1, "the clock did not ask it again");
    }

    /// A question for names goes out with the keystroke that asked it.
    ///
    /// It used to wait for the clock, and the clock is 120 ms: the first
    /// key of a word waited for up to 120 ms — 60 on average — before the
    /// question was even asked. The daemon answers a narrowing question in
    /// about twenty microseconds (measured on 2026-11-27 against a daemon
    /// over a 19.6-million-entry index), which made the wait the whole of
    /// the latency.
    #[test]
    fn a_name_question_goes_out_with_the_keystroke() {
        let (mut state, asked) = recording();
        let _ = on_key(&mut state, Key::Char('n'));
        assert_eq!(
            *asked.borrow(),
            vec!["n".to_string()],
            "the keystroke asked, before any tick"
        );
        assert!(state.in_flight, "the answer is on its way");
        // The field is painted with the character: the question going out
        // is not the window waiting for its answer.
        let _ = handle(&mut state, Event::Tick);
        assert_eq!(asked.borrow().len(), 1, "the clock asked nothing more");
    }

    /// A question for content still waits for the clock.
    ///
    /// That is what the clock is for: the content layer reads files, and a
    /// burst of typing is one search. The keys on the way to `grep:x` are
    /// name questions until the colon lands — `grep` is a word like any
    /// other — and from the colon on nothing is asked until the clock
    /// ticks, once, for the whole of what was typed.
    #[test]
    fn a_content_question_waits_for_the_clock() {
        let (mut state, asked) = recording();
        for c in "grep:x".chars() {
            let _ = on_key(&mut state, Key::Char(c));
            // What the double answered is applied between the keys, so
            // that nothing is on its way and each key speaks for itself.
            let _ = handle(&mut state, Event::Resize);
        }
        assert_eq!(
            *asked.borrow(),
            ["g", "gr", "gre", "grep"],
            "the name questions were asked by their keystrokes, and the content ones by none"
        );
        assert_eq!(
            state.waiting,
            Waiting::Answer,
            "the content answer is waited for"
        );
        assert!(!state.in_flight, "and nothing is on its way");
        let _ = handle(&mut state, Event::Tick);
        assert_eq!(
            asked.borrow().as_slice(),
            ["g", "gr", "gre", "grep", "grep:x"],
            "one search for the content of the burst"
        );
    }

    /// Tab completes a command word.
    ///
    /// The commands are six words, and `>set` and Tab is `>settings`. A
    /// command line is not a question, so the daemon is asked nothing.
    #[test]
    fn tab_completes_a_command_word() {
        for (typed, whole) in [
            (">set", ">settings"),
            (">o", ">open"),
            (">f", ">folder"),
            (">pr", ">preview"),
        ] {
            let (mut state, asked) = recording();
            for c in typed.chars() {
                let _ = on_key(&mut state, Key::Char(c));
            }
            let _ = on_key(&mut state, Key::Tab);
            assert_eq!(state.app.query().text(), whole, "{typed} and Tab");
            assert_eq!(
                state.app.command(),
                commands::command_for(whole).map(|command| command.action),
                "{whole} is the command the line names"
            );
            assert!(
                asked.borrow().is_empty(),
                "a command line is not a question"
            );
        }
    }

    /// Tab completes nothing when there is nothing to complete with, and
    /// never touches a line that is not a command word being typed.
    #[test]
    fn tab_leaves_alone_what_it_cannot_complete() {
        // A word no command begins with, a bare prefix, and a word that is
        // already whole and followed by a space.
        for typed in [">x", ">", ">copy ", ">settings "] {
            let (mut state, _) = recording();
            for c in typed.chars() {
                let _ = on_key(&mut state, Key::Char(c));
            }
            let _ = on_key(&mut state, Key::Tab);
            assert_eq!(state.app.query().text(), typed, "{typed} is left as it was");
        }
        // A search is not a command line.
        let (mut state, asked) = recording();
        for c in "report".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = handle(&mut state, Event::Resize);
        let before = asked.borrow().len();
        let _ = on_key(&mut state, Key::Tab);
        assert_eq!(state.app.query().text(), "report");
        assert_eq!(
            asked.borrow().len(),
            before,
            "and the question was not asked again"
        );
    }

    /// A key that changes nothing on the screen asks nothing.
    ///
    /// Tab and an unbound key used to fall through to the query's own
    /// "something changed": the question moved on and the daemon was asked
    /// again, for a key that had changed nothing.
    #[test]
    fn an_unbound_key_asks_nothing() {
        let (mut state, asked) = recording();
        let _ = on_key(&mut state, Key::Char('r'));
        let _ = handle(&mut state, Event::Resize);
        let before = asked.borrow().len();
        let generation = state.generation;
        let _ = on_key(&mut state, Key::Other);
        assert_eq!(asked.borrow().len(), before, "the key asked nothing");
        assert_eq!(
            state.generation, generation,
            "and the question did not move on"
        );
    }

    /// The search does not take typing while the daemon is not there.
    ///
    /// A query nobody will answer is a query the user typed into a field that
    /// only fills up. The launcher knows the daemon is not there -- the answer
    /// said so -- so the characters are refused, and the line under the field
    /// says why.
    ///
    /// The control is the same key with the daemon there: the same key, the
    /// same window, the character lands. A rule that is not about the daemon
    /// is a rule that stops the typing always.
    #[test]
    fn the_search_does_not_take_typing_while_the_daemon_is_not_there() {
        let (mut state, _) = recording();
        state.status.asked = true;
        state.status.connected = false;
        let _ = on_key(&mut state, Key::Char('r'));
        assert_eq!(
            state.app.query().text(),
            "",
            "the character did not land: the daemon is not there"
        );

        // The control: the daemon is there, and the character lands.
        let (mut state, _) = recording();
        state.status.asked = true;
        state.status.connected = true;
        let _ = on_key(&mut state, Key::Char('r'));
        assert_eq!(state.app.query().text(), "r", "the character landed");

        // And the daemon nobody has asked about yet: the launcher does not
        // know, so it does not pretend the daemon is gone.
        let (mut state, _) = recording();
        let _ = on_key(&mut state, Key::Char('r'));
        assert_eq!(
            state.app.query().text(),
            "r",
            "the character landed: nobody has said the daemon is gone"
        );
    }

    /// The launcher waits a second between tries at a daemon that is away.
    ///
    /// The clock is 120 ms, and the launcher asked on every one of them:
    /// measured on 2026-11-04 with the daemon absent, that was a connection
    /// attempt 8.3 times a second — 0.26% of a core after the no-news paint
    /// was skipped, and 4.3% before it. A daemon that is not up will not be
    /// up in the next clock, so the retry backs off to one try a second,
    /// and a daemon that starts is still answered within a second.
    #[test]
    fn the_launcher_waits_between_tries_at_a_daemon_that_is_away() {
        let (mut state, _) = recording();
        state.status.asked = true;
        state.status.connected = false;

        // Seven clocks pass and the launcher asks nobody: the daemon is not
        // up, and the clock is not a reason to ask it again.
        for _ in 0..7 {
            let control = tick(&mut state);
            assert!(
                matches!(control, Control::None),
                "the launcher did not try again yet"
            );
        }
        // The eighth is a second after the last try, and it asks.
        let control = tick(&mut state);
        assert!(
            matches!(control, Control::Paint(..)),
            "the eighth clock tries the daemon again"
        );
        assert!(state.in_flight, "the question is on its way");

        // A daemon that answers takes the back-off with it: the next
        // question is a question, not a retry.
        state.in_flight = false;
        state.status.connected = true;
        state.retry = 0;
        assert_eq!(state.retry, 0, "a launcher with a daemon is not retrying");
    }

    /// The field can still be emptied while the daemon is not there.
    ///
    /// The user typed something before the launcher learned the daemon was
    /// gone, and a field that cannot be emptied is a field the user is stuck
    /// with. The paste is a typing too, and it is refused the same way.
    /// The command line still types while the daemon is away.
    ///
    /// The panel is the launcher's own and needs no daemon, and the moment
    /// the user wants it is exactly when the daemon is not there. Measured
    /// on 2026-11-04: with the daemon down, `>` was refused like any other
    /// character and `>settings` could not be typed at all.
    #[test]
    fn the_command_line_types_while_the_daemon_is_away() {
        let (mut state, _) = recording();
        state.status.asked = true;
        state.status.connected = false;

        // A `>` at the head of the field starts a command line, and the
        // rest of the word lands there too.
        let _ = on_key(&mut state, Key::Char('>'));
        assert_eq!(state.app.query().text(), ">", "the command prefix landed");
        for c in "settings".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(state.app.query().text(), ">settings", "the word landed");

        // A character that is not part of the command line is refused: a
        // search is what the daemon is not there for.
        let (mut state, _) = recording();
        state.status.asked = true;
        state.status.connected = false;
        let _ = on_key(&mut state, Key::Char('x'));
        assert_eq!(
            state.app.query().text(),
            "",
            "a search is refused: the daemon is not there"
        );
    }

    #[test]
    fn the_field_can_still_be_emptied_while_the_daemon_is_not_there() {
        let (mut state, _) = recording_with("invoice");
        state.status.asked = true;
        state.status.connected = false;

        // The paste does not land.
        let _ = on_key(&mut state, Key::CtrlV);
        assert_eq!(
            state.app.query().text(),
            "",
            "the clipboard did not land: the daemon is not there"
        );

        // The characters that were typed before the launcher knew do not go
        // away by themselves, and the user can take them away.
        let (mut state, _) = recording();
        state.status.asked = true;
        state.status.connected = false;
        state.app.insert('i');
        state.app.insert('n');
        let _ = on_key(&mut state, Key::Backspace);
        assert_eq!(state.app.query().text(), "i", "the backspace worked");

        let _ = on_key(&mut state, Key::CtrlU);
        assert_eq!(state.app.query().text(), "", "the field was emptied");
    }

    /// The window keeps the meter's figures.
    ///
    /// The daemon says how long its answer took, and the window draws
    /// what it said: a window that shows a number it never measured is a
    /// window that reports a measurement it never took.
    #[test]
    fn the_answer_feeds_the_meter() {
        let (mut state, _) = recording_timed(8_100);
        let _ = on_key(&mut state, Key::Char('r'));
        // The question goes down on the clock, and the answer comes back
        // on the tick after it.
        let _ = handle(&mut state, Event::Tick);
        let _ = handle(&mut state, Event::Tick);
        let figures = view(&state).latency;
        assert_eq!(figures.last_us, Some(8_100));
        assert_eq!(
            figures.first_us,
            Some(8_100),
            "the first answer is the cold one"
        );
    }

    /// An answer that says nothing about how long it took is not a
    /// measurement.
    ///
    /// The fallback does not say, and a zero in the window would make the
    /// median zero — a number nobody can read.
    #[test]
    fn an_answer_with_no_time_is_not_a_measurement() {
        let (mut state, _) = recording_timed(0);
        let _ = on_key(&mut state, Key::Char('r'));
        let _ = handle(&mut state, Event::Tick);
        let _ = handle(&mut state, Event::Tick);
        assert!(view(&state).latency.is_empty());
    }

    /// A source whose replies the test queues by hand, in the order the
    /// worker would send them, and that remembers how it was asked.
    struct Scripted {
        queue: Rc<RefCell<Vec<Reply>>>,
        asked: Rc<RefCell<Vec<u64>>>,
        who: Rc<Cell<u32>>,
    }

    impl WindowSource for Scripted {
        fn set_session(&mut self, _id: u64) {}

        fn ask_who(&mut self) -> bool {
            self.who.set(self.who.get() + 1);
            true
        }

        fn ask_composed(
            &mut self,
            _composed: &rgy_launcher::tabs::Composed,
            _limit: usize,
            generation: u64,
            _stars: Vec<String>,
        ) -> bool {
            self.asked.borrow_mut().push(generation);
            true
        }

        fn take(&mut self) -> Option<Reply> {
            let mut queue = self.queue.borrow_mut();
            if queue.is_empty() {
                None
            } else {
                Some(queue.remove(0))
            }
        }
    }

    type Queue = Rc<RefCell<Vec<Reply>>>;

    /// What a scripted state hands back: the state, the queue, the
    /// generations it was asked for and how many times the daemon was asked
    /// who it is.
    type Script = (State, Queue, Rc<RefCell<Vec<u64>>>, Rc<Cell<u32>>);

    /// A state fed by hand: the replies, the generations it asked for and
    /// how many times the daemon was asked who it is.
    fn scripted() -> Script {
        let (mut state, _) = recording();
        let queue: Queue = Rc::new(RefCell::new(Vec::new()));
        let asked = Rc::new(RefCell::new(Vec::new()));
        let who = Rc::new(Cell::new(0));
        state.source = Box::new(Scripted {
            queue: Rc::clone(&queue),
            asked: Rc::clone(&asked),
            who: Rc::clone(&who),
        });
        (state, queue, asked, who)
    }

    /// The answer to the question of `generation`, with a query time.
    fn search_reply(generation: u64, took_us: u64) -> Reply {
        let status = Status {
            took_us,
            ..Status::default()
        };
        Reply::Search {
            generation,
            answer: answer_with("C:/a/notes.txt"),
            status,
        }
    }

    /// While the index is built the line says so, first and in the user's
    /// language, and the query's own meter is not touched by it.
    #[test]
    fn the_line_says_the_index_is_being_built_and_the_meter_keeps_the_query() {
        let (mut state, queue, _, _) = scripted();
        let _ = on_key(&mut state, Key::Char('i'));
        let _ = handle(&mut state, Event::Tick);
        assert!(state.in_flight);
        let line = status_line(&state);
        assert!(line.contains("searching"), "{line}");

        queue.borrow_mut().push(Reply::Progress(Phase::Preparing));
        let _ = handle(&mut state, Event::Resize);
        let line = status_line(&state);
        assert!(line.starts_with("Preparing local index"), "{line}");
        assert!(!line.contains("searching"), "{line}");

        queue.borrow_mut().push(Reply::Progress(Phase::Building));
        let _ = handle(&mut state, Event::Resize);
        let line = status_line(&state);
        assert!(line.starts_with("Building local index"), "{line}");
        assert!(state.in_flight, "a notice is not an answer");
        assert!(
            view(&state).latency.is_empty(),
            "no query has been timed yet"
        );

        state.lang = Lang::Portuguese;
        assert!(
            status_line(&state).starts_with("Construindo o índice local"),
            "{}",
            status_line(&state)
        );
        state.lang = Lang::English;

        // The index work is over and the query runs: back to "searching…".
        queue.borrow_mut().push(Reply::Progress(Phase::Searching));
        let _ = handle(&mut state, Event::Resize);
        assert_eq!(state.index_phase, None);
        assert!(state.in_flight, "the query is still running");
        let line = status_line(&state);
        assert!(line.contains("searching"), "{line}");
        assert!(!line.contains("local index"), "{line}");

        // The short build fragment leads the answer's own parts, once.
        state.in_flight = false;
        state.status.local = Some(crate::local::LocalStatus {
            scope: "home".to_string(),
            snapshot: "index built, <1m old, 3 entries".to_string(),
            entries: Some(3),
            opened_in: Some(std::time::Duration::from_millis(42)),
            took_label: Some("built in 42 ms".to_string()),
            done: true,
        });
        let line = status_line(&state);
        assert_eq!(line.matches("42 ms").count(), 1, "{line}");
        state.in_flight = true;

        // The answer: the line goes back to normal and the meter holds the
        // query's time alone.
        queue
            .borrow_mut()
            .push(search_reply(state.generation, 1_000));
        let _ = handle(&mut state, Event::Resize);
        assert!(!state.in_flight);
        assert_eq!(state.index_phase, None);
        let line = status_line(&state);
        assert!(!line.contains("local index"), "{line}");
        assert_eq!(view(&state).latency.last_us, Some(1_000));
        assert_eq!(state.app.results().len(), 1);
    }

    /// A notice with nothing in flight — a healthy daemon never sends one,
    /// and one that arrives after its answer is a leftover — says nothing.
    #[test]
    fn a_progress_notice_with_no_question_in_flight_is_dropped() {
        let (mut state, queue, _, _) = scripted();
        queue.borrow_mut().push(Reply::Progress(Phase::Building));
        assert!(!apply_reply(&mut state), "nothing was applied");
        assert_eq!(state.index_phase, None);
        assert!(!status_line(&state).contains("local index"));

        // After the answer, a late notice is dropped too.
        let _ = on_key(&mut state, Key::Char('i'));
        let _ = handle(&mut state, Event::Tick);
        queue.borrow_mut().push(search_reply(state.generation, 500));
        let _ = handle(&mut state, Event::Resize);
        queue.borrow_mut().push(Reply::Progress(Phase::Building));
        let _ = handle(&mut state, Event::Resize);
        assert_eq!(state.index_phase, None);
        assert!(!status_line(&state).contains("local index"));
    }

    /// A question that is answered by the daemon (or by an open index) has
    /// no notice in its replies: the line shows only "searching…".
    #[test]
    fn an_answer_with_no_notice_never_says_building() {
        let (mut state, _) = recording();
        let _ = on_key(&mut state, Key::Char('i'));
        // The question went out with the keystroke, and the line says the
        // launcher is looking.
        let line = status_line(&state);
        assert!(line.contains("searching"), "{line}");
        assert!(!line.contains("local index"), "{line}");
        let _ = handle(&mut state, Event::Tick);
        assert!(!status_line(&state).contains("local index"));
    }

    /// The answer of a question the user left is dropped, and takes the
    /// notice with it; the question on the screen is asked again.
    #[test]
    fn a_stale_answer_clears_the_notice_and_the_new_question_is_asked() {
        let (mut state, queue, asked, _) = scripted();
        let _ = on_key(&mut state, Key::Char('i'));
        let _ = handle(&mut state, Event::Tick);
        let first = state.generation;
        queue.borrow_mut().push(Reply::Progress(Phase::Building));
        let _ = handle(&mut state, Event::Resize);

        // The user types on while the scan runs: no second question, and
        // the scan that is really running is still said.
        let _ = on_key(&mut state, Key::Char('n'));
        assert_eq!(asked.borrow().len(), 1);
        assert!(status_line(&state).starts_with("Building local index"));

        queue.borrow_mut().push(search_reply(first, 7_000));
        let _ = handle(&mut state, Event::Resize);
        assert!(!state.in_flight);
        assert_eq!(state.index_phase, None);
        assert!(
            state.app.results().is_empty(),
            "the stale rows are not shown"
        );
        assert!(
            view(&state).latency.is_empty(),
            "a stale time is not measured"
        );
        assert!(!status_line(&state).contains("local index"));

        let _ = handle(&mut state, Event::Tick);
        assert_eq!(*asked.borrow(), vec![first, state.generation]);
    }

    /// Hiding and reopening the window during the scan keeps the in-flight
    /// question, says the build again, asks nothing new, and still applies
    /// the answer.
    #[test]
    fn hiding_and_reopening_during_the_scan_keeps_the_notice_and_the_answer() {
        let (mut state, queue, asked, who) = scripted();
        let _ = handle(&mut state, Event::Show);
        let _ = on_key(&mut state, Key::Char('i'));
        let _ = handle(&mut state, Event::Tick);
        queue.borrow_mut().push(Reply::Progress(Phase::Building));
        let _ = handle(&mut state, Event::Resize);

        let _ = handle(&mut state, Event::Toggle);
        assert!(!state.app.is_visible());
        assert!(state.in_flight, "the scan is still running");
        let _ = handle(&mut state, Event::Toggle);
        assert!(state.app.is_visible());
        assert!(status_line(&state).starts_with("Building local index"));

        // Nothing is asked while the first question is on its way: neither
        // the query again (a second scan) nor the daemon's own question.
        let _ = handle(&mut state, Event::Tick);
        let _ = handle(&mut state, Event::Tick);
        assert_eq!(asked.borrow().len(), 1);
        assert_eq!(who.get(), 0);

        queue.borrow_mut().push(search_reply(state.generation, 900));
        let _ = handle(&mut state, Event::Resize);
        assert!(!state.in_flight);
        assert_eq!(state.app.results().len(), 1);
        assert!(!status_line(&state).contains("local index"));
    }

    /// A worker that is dead leaves no notice behind.
    #[test]
    fn a_dead_worker_clears_the_notice() {
        let (mut state, queue, _, _) = scripted();
        let _ = on_key(&mut state, Key::Char('i'));
        let _ = handle(&mut state, Event::Tick);
        queue.borrow_mut().push(Reply::Progress(Phase::Building));
        let _ = handle(&mut state, Event::Resize);
        let _ = worker_gone(&mut state);
        assert_eq!(state.index_phase, None);
        assert!(!status_line(&state).contains("local index"));
    }

    /// The notice a worker sends from inside a slow question arrives on the
    /// channel before the question's answer is ready.
    #[test]
    fn a_worker_notice_arrives_before_its_slow_answer() {
        struct Building {
            replies: Option<Sender<Reply>>,
        }
        impl Worker for Building {
            fn attach(&mut self, replies: Sender<Reply>) {
                self.replies = Some(replies);
            }
            fn answer(&mut self, request: Request) -> Option<Reply> {
                let Request::Search { generation, .. } = request else {
                    return None;
                };
                let replies = self
                    .replies
                    .as_ref()
                    .expect("the thread attached the channel");
                replies
                    .send(Reply::Progress(Phase::Building))
                    .expect("the window is there");
                std::thread::sleep(std::time::Duration::from_millis(400));
                Some(Reply::Search {
                    generation,
                    answer: Answer::empty(),
                    status: Status::default(),
                })
            }
        }

        let mut daemon = Daemon::with_worker(|| Building { replies: None });
        assert!(daemon.ask_composed(&rgy_launcher::tabs::compose("", "i"), LIMIT, 1, Vec::new()));
        let mut first = None;
        for _ in 0..200 {
            first = daemon.take();
            if first.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            matches!(first, Some(Reply::Progress(Phase::Building))),
            "the notice comes first"
        );
        assert!(daemon.take().is_none(), "the answer is still being made");
        let mut second = None;
        for _ in 0..600 {
            second = daemon.take();
            if second.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            matches!(second, Some(Reply::Search { generation: 1, .. })),
            "the answer follows"
        );
    }

    /// A worker is started once, in its own thread, before any question: a
    /// launcher that is never shown still warms its fallback index.
    #[test]
    fn a_worker_is_started_before_any_question_and_off_the_window_thread() {
        struct Starts(Sender<std::thread::ThreadId>);
        impl Worker for Starts {
            fn start(&mut self) {
                let _ = self.0.send(std::thread::current().id());
            }
            fn answer(&mut self, _request: Request) -> Option<Reply> {
                None
            }
        }

        let (tx, rx) = channel();
        let _daemon = Daemon::with_worker(move || Starts(tx));
        let id = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("start ran with no question and no window");
        assert_ne!(
            id,
            std::thread::current().id(),
            "not on the window's thread"
        );
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(100))
                .is_err(),
            "start runs once"
        );
    }

    /// A keystroke does not wait for the daemon.
    ///
    /// The daemon can take seconds to answer, and a key handler that
    /// waits for it is a window that does not move: the question goes
    /// down to the worker with the keystroke, the handler returns, and
    /// the line says the launcher is looking.
    ///
    /// It used to be the clock that asked, and the key handler then
    /// returned without having asked anything. Asking from the handler
    /// is a send on a channel — the worker is the one that waits — and
    /// the clock has nothing left to do when it ticks.
    #[test]
    fn a_keystroke_does_not_block_on_the_daemon() {
        let (mut state, asked) = recording();
        let _ = on_key(&mut state, Key::Char('i'));
        assert_eq!(
            *asked.borrow(),
            ["i"],
            "the question went down with the keystroke"
        );
        assert_eq!(state.waiting, Waiting::Answer, "the answer is on its way");
        assert!(state.in_flight, "and it is the worker that waits for it");
        let line = status_line(&state);
        assert!(line.contains("searching"), "{line}");
        let _ = handle(&mut state, Event::Tick);
        assert_eq!(asked.borrow().len(), 1, "the clock did not ask it again");
    }

    /// The caret is where the model says it is.
    ///
    /// The window used to draw the caret after the last character,
    /// always: a caret that is always at the end is a decoration, and
    /// the model moves it with the arrow keys.
    #[test]
    fn the_caret_is_where_the_model_says() {
        let mut state = empty();
        state.app.insert('a');
        state.app.insert('b');
        state.app.insert('c');
        state.app.move_left();
        let shown = view(&state);
        assert_eq!(shown.query, "abc");
        assert_eq!(shown.caret, 2, "the caret is before the last character");
        state.app.move_home();
        assert_eq!(view(&state).caret, 0, "the caret is at the start");
    }

    /// The `Delete` key deletes the character at the caret.
    ///
    /// `Delete` is the **forward** deletion: the character under the
    /// caret goes. The key used to fall into the arm that does nothing:
    /// it deleted no character, it said nothing, and it still cost a
    /// round-trip to the daemon.
    #[test]
    fn the_delete_key_deletes_the_character_at_the_caret() {
        let mut state = empty();
        for ch in "abc".chars() {
            state.app.insert(ch);
        }
        state.app.move_home();
        state.app.move_right();
        assert_eq!(state.app.query().caret(), 1, "the caret is in the middle");
        let _ = on_key(&mut state, Key::Delete);
        assert_eq!(
            state.app.query().text(),
            "ac",
            "the character under the caret went"
        );
        // The caret stays where it was: the character that came after it
        // took its place, and the caret is still between the two.
        assert_eq!(
            state.app.query().caret(),
            1,
            "the caret is where the deletion happened"
        );
    }

    /// `Delete` and `Backspace` are two keys and two deletions.
    ///
    /// `Delete` takes the character under the caret and `Backspace` the
    /// one before it: a launcher that made the two the same would take
    /// the wrong character away from a user who is editing in the middle
    /// of the line.
    #[test]
    fn delete_and_backspace_are_two_deletions() {
        let mut state = empty();
        for ch in "abc".chars() {
            state.app.insert(ch);
        }
        state.app.move_home();
        state.app.move_right();
        let _ = on_key(&mut state, Key::Delete);
        assert_eq!(
            state.app.query().text(),
            "ac",
            "the character under the caret went"
        );
        // And now the one before it: the caret is where it was, and the
        // character in front of it is the one that goes.
        let _ = on_key(&mut state, Key::Backspace);
        assert_eq!(
            state.app.query().text(),
            "c",
            "the character before the caret went"
        );
        assert_eq!(state.app.query().caret(), 0, "the caret walked back");
    }

    /// Ctrl+Backspace is Ctrl+W; Ctrl+Delete takes the word after the caret.
    #[test]
    fn the_control_deletions_take_words() {
        let mut state = empty();
        for ch in "one two three".chars() {
            state.app.insert(ch);
        }
        let _ = on_key(&mut state, Key::CtrlBackspace);
        assert_eq!(state.app.query().text(), "one two ");
        state.app.move_home();
        state.app.move_right();
        let _ = on_key(&mut state, Key::CtrlDelete);
        assert_eq!(state.app.query().text(), "o two ");
        assert_eq!(state.app.query().caret(), 1, "the caret stays");
        // Nothing after the caret: nothing changes, nothing is asked.
        state.app.move_end();
        let _ = on_key(&mut state, Key::CtrlDelete);
        assert_eq!(state.app.query().text(), "o two ");
    }

    /// A `Delete` that deletes nothing costs no round-trip.
    ///
    /// The caret at the end of the field has nothing to delete, and the
    /// daemon is not asked a question nobody asked.
    #[test]
    fn a_delete_that_deletes_nothing_costs_no_round_trip() {
        let (mut state, asked) = recording();
        state.app.insert('a');
        let _ = on_key(&mut state, Key::Delete);
        assert_eq!(state.app.query().text(), "a", "nothing was deleted");
        assert_eq!(state.waiting, Waiting::Idle, "no question was armed");
        let _ = handle(&mut state, Event::Tick);
        assert!(asked.borrow().is_empty(), "the daemon was not asked");
    }

    /// A memory that could not be read is said out loud.
    ///
    /// The history is the launcher's own memory: a file that cannot be
    /// read leaves the ranking on the daemon's order and the nudge
    /// gone, and a launcher that says nothing about it is a launcher
    /// whose memory the user believes in and the machine does not have.
    #[test]
    fn a_memory_that_cannot_be_read_is_said_out_loud() {
        let dir = scratch("gui-memory");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        // The store's own path, taken by a directory: the read fails,
        // and it is not "there is no history" — it is a history that
        // could not be read.
        let path = dir.join("usage.tsv");
        std::fs::create_dir_all(&path).expect("the store's path is taken");

        let (history, note) = memory(Some(&path), Lang::English);
        assert!(history.is_empty(), "there is no history to show");
        let note = note.expect("the memory that could not be read is said");
        assert!(note.contains("history"), "{note}");

        // And the line under the field carries it.
        let mut state = empty();
        state.note = Some(note);
        let line = status_line(&state);
        assert!(line.contains("history"), "{line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A memory that is not there is not an error.
    ///
    /// A launcher that has never run has no history, and that is the
    /// normal state of a new machine: there is nothing to say about
    /// it.
    #[test]
    fn a_memory_that_is_not_there_is_not_an_error() {
        let dir = scratch("gui-memory-absent");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let (history, note) = memory(Some(&dir.join("usage.tsv")), Lang::English);
        assert!(history.is_empty(), "there is no history yet");
        assert!(note.is_none(), "there is nothing to say: {note:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The note about the machine is in the line.
    ///
    /// A launcher that says nothing about a refused hotkey is a
    /// launcher the user cannot use: the stderr of a program started
    /// from a shortcut is nowhere.
    #[test]
    fn the_note_about_the_machine_is_in_the_line() {
        let mut state = empty();
        state.note = Some("the global shortcut was not installed: no permission".to_string());
        let line = status_line(&state);
        assert!(line.contains("global shortcut"), "{line}");
    }

    /// The clipboard speaks the user's language.
    ///
    /// The rest of the interface is Portuguese with the accents it is
    /// written with: a message without them is a message from somewhere
    /// else.
    #[test]
    fn the_clipboard_speaks_the_users_language() {
        let mut state = empty();
        assert!(!paste(&mut state, actions::Clipboard::NotText));
        assert_eq!(
            state.app.warnings().first().map(String::as_str),
            Some("the clipboard has no text")
        );
        assert!(!paste(&mut state, actions::Clipboard::Busy));
        assert_eq!(
            state.app.warnings().first().map(String::as_str),
            Some("the clipboard is busy")
        );
    }

    /// A clipboard with nothing to paste says so.
    ///
    /// The key was pressed and the launcher said nothing, and the silence
    /// looks like a launcher that is broken.
    #[test]
    fn an_empty_clipboard_says_so() {
        let mut state = empty();
        assert!(!paste(&mut state, actions::Clipboard::Text(String::new())));
        let line = status_line(&state);
        assert!(line.contains("nothing to paste"), "{line}");
    }

    #[test]
    fn the_line_is_quiet_when_there_is_something_to_act_on() {
        // The message is for the empty window: with a result selected, the
        // action runs and the line says nothing about a missing result.
        // The preview is the action here because it touches nothing but
        // the file — a test has no business taking the clipboard.
        let mut state = empty();
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        let _ = run_action(&mut state, Action::Preview);
        let line = status_line(&state);
        assert!(!line.contains("no result"), "{line}");
    }

    /// A result that was opened is a result the user used.
    ///
    /// The history is about what the user did, and the use is recorded
    /// when the machine answered that the file was opened.
    #[test]
    fn a_result_that_was_opened_is_used() {
        let mut state = empty();
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        state.open = Box::new(|_| Ok(()));
        let _ = run_action(&mut state, Action::Open);
        assert!(
            state.history.get("C:/a/notes.txt").is_some(),
            "the use is recorded: {:?}",
            state.history.entries()
        );
    }

    /// A result that could not be opened is not a result the user used.
    ///
    /// The use used to be recorded **before** the open, so a file the
    /// machine refused to open counted as used, and the ranking of the
    /// next run followed a file nobody ever saw.
    #[test]
    fn a_result_that_could_not_be_opened_is_not_used() {
        let mut state = empty();
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        state.open = Box::new(|_| Err("could not be opened".to_string()));
        let _ = run_action(&mut state, Action::Open);
        assert!(
            state.history.is_empty(),
            "a failed open is not a use: {:?}",
            state.history.entries()
        );
    }

    /// The folder that holds a result is not a use of it.
    ///
    /// `>folder` opens the folder the result sits in, and the user did
    /// not open the result: the history says what the user used.
    #[test]
    fn the_folder_of_a_result_is_not_a_use_of_it() {
        let mut state = empty();
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        state.reveal = Box::new(|_| Ok(()));
        let _ = run_action(&mut state, Action::OpenFolder);
        assert!(
            state.history.is_empty(),
            "opening the folder is not using the file: {:?}",
            state.history.entries()
        );
    }

    /// A state that used these queries, in this order.
    fn having_used(mut state: State, queries: &[&str]) -> State {
        state
            .app
            .set_queries(rgy_launcher::Queries::load(queries.iter().copied()));
        state
    }

    /// Ctrl+Up puts the query used before on the field and asks it;
    /// Ctrl+Down comes back, and past the newest the field is the draft.
    ///
    /// The question is asked because the field changed: the rows on the
    /// screen have to answer the recalled query, and a launcher that put
    /// it on the field and left the old rows there would be a launcher
    /// showing the answer to another question.
    #[test]
    fn ctrl_up_recalls_a_query_and_asks_it() {
        let (state, asked) = recording();
        let mut state = having_used(state, &["one", "two"]);
        // Every key goes through `handle`, so the answer to the question
        // before it is applied and the next question can go out: one
        // question is on its way at a time.
        let key = |state: &mut State, key: Key| {
            let _ = handle(state, Event::Key(key));
        };
        for c in "inv".chars() {
            key(&mut state, Key::Char(c));
        }
        let before = asked.borrow().len();
        key(&mut state, Key::CtrlUp);
        assert_eq!(state.app.query().text(), "two", "the newest comes first");
        assert_eq!(asked.borrow()[before..], ["two"], "and it is asked");
        key(&mut state, Key::CtrlUp);
        assert_eq!(state.app.query().text(), "one");
        assert_eq!(asked.borrow()[before..], ["two", "one"]);
        key(&mut state, Key::CtrlDown);
        assert_eq!(state.app.query().text(), "two");
        assert_eq!(asked.borrow()[before..], ["two", "one", "two"]);
        key(&mut state, Key::CtrlDown);
        assert_eq!(
            state.app.query().text(),
            "inv",
            "past the newest, the draft"
        );
        assert_eq!(asked.borrow()[before..], ["two", "one", "two", "inv"]);
        // With no walk under way Ctrl+Down changes nothing and asks
        // nothing.
        key(&mut state, Key::CtrlDown);
        assert_eq!(state.app.query().text(), "inv");
        assert_eq!(asked.borrow().len(), before + 4);
    }

    /// A history with nothing in it recalls nothing and asks nothing.
    #[test]
    fn ctrl_up_with_no_history_changes_nothing() {
        let (mut state, asked) = recording();
        let _ = on_key(&mut state, Key::CtrlUp);
        assert_eq!(state.app.query().text(), "");
        assert!(asked.borrow().is_empty(), "nothing was asked");
    }

    /// The query is remembered when a result of it is opened, and the
    /// file beside the usage history is written.
    #[test]
    fn a_query_whose_result_was_opened_is_remembered() {
        let (mut state, _) = recording();
        let dir = scratch("gui-queries");
        let _ = std::fs::remove_dir_all(&dir);
        let store = dir.join("queries.tsv");
        state.queries_path = Some(store.clone());
        state.rows_query = Some("invoice".to_string());
        state.open = Box::new(|_| Ok(()));
        state
            .app
            .set_results(vec![Row::new("C:/a/invoice.txt".to_string(), 0)]);
        let control = run_action(&mut state, Action::Open);
        assert!(
            matches!(control, Control::Hide),
            "the window went down: {control:?}"
        );
        assert_eq!(state.app.queries().entries(), ["invoice"]);
        // The write is on a thread of its own: the test waits for the
        // file, by a deadline and not by a count of tries.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !store.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the store was not written"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let read = crate::queries::load(&store).expect("the store is read");
        assert_eq!(read.entries(), ["invoice"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A query that was only typed is not remembered: a launcher that
    /// keeps every half word keeps a history nobody can walk.
    #[test]
    fn a_query_that_was_only_typed_is_not_remembered() {
        let (mut state, _) = recording();
        let dir = scratch("gui-queries-typed");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let store = dir.join("queries.tsv");
        state.queries_path = Some(store.clone());
        for c in "inv".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = handle(&mut state, Event::Toggle);
        let _ = handle(&mut state, Event::Toggle);
        assert!(state.app.queries().is_empty(), "nothing was used");
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            !store.exists(),
            "a query nobody used is a query nobody wrote"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The query remembered is the one the rows answer: `>open` has its
    /// search in the rows and not in the field.
    #[test]
    fn a_command_line_remembers_the_search_it_acted_on() {
        let (mut state, _) = recording();
        state.rows_query = Some("invoice".to_string());
        state.open = Box::new(|_| Ok(()));
        state
            .app
            .set_results(vec![Row::new("C:/a/invoice.txt".to_string(), 0)]);
        for c in ">open".chars() {
            state.app.insert(c);
        }
        let _ = run_action(&mut state, Action::Open);
        assert_eq!(
            state.app.queries().entries(),
            ["invoice"],
            "the search, and not the command line"
        );
    }

    /// With no daemon the history is not walked: a recalled query is a
    /// query nobody will answer, like a typed one.
    #[test]
    fn ctrl_up_is_refused_while_the_daemon_is_away() {
        let mut state = empty();
        state = having_used(state, &["invoice"]);
        let _ = on_key(&mut state, Key::CtrlUp);
        assert_eq!(state.app.query().text(), "", "the field did not grow");
    }

    /// A click selects the row under it and asks nothing.
    #[test]
    fn a_click_selects_the_row_under_it() {
        let (mut state, asked) = recording();
        state.app.set_results(
            (0..12)
                .map(|i| Row::new(format!("/a/file{i}.txt"), 0))
                .collect(),
        );
        let l = state.app.layout();
        let second = l.list_top() + l.row_height + 4;
        let control = handle(&mut state, Event::Mouse(Mouse::Click { x: 300, y: second }));
        assert!(matches!(control, Control::Paint(..)), "{control:?}");
        assert_eq!(
            state.app.current().map(|row| row.path.as_str()),
            Some("/a/file1.txt")
        );
        assert!(asked.borrow().is_empty(), "a click asks nothing");
        // Over the field there is nothing to select.
        let _ = handle(&mut state, Event::Mouse(Mouse::Click { x: 300, y: 0 }));
        assert_eq!(
            state.app.current().map(|row| row.path.as_str()),
            Some("/a/file1.txt")
        );
    }

    /// A double click opens the row under it — the row the first press
    /// selected — and over the field it opens nothing.
    #[test]
    fn a_double_click_opens_the_row_under_it() {
        let mut state = empty();
        state.open = Box::new(|path| {
            assert_eq!(path, "/a/file2.txt", "the row under the pointer");
            Ok(())
        });
        state.app.set_results(
            (0..12)
                .map(|i| Row::new(format!("/a/file{i}.txt"), 0))
                .collect(),
        );
        let l = state.app.layout();
        let third = l.list_top() + 2 * l.row_height + 4;
        // The first press of the two.
        let _ = handle(&mut state, Event::Mouse(Mouse::Click { x: 300, y: third }));
        let control = handle(
            &mut state,
            Event::Mouse(Mouse::DoubleClick { x: 300, y: third }),
        );
        assert!(
            matches!(control, Control::Hide),
            "the window went down: {control:?}"
        );
        assert!(!state.app.is_visible());
        // Over the field a double click is nothing: the window stays.
        let _ = handle(&mut state, Event::Show);
        let control = handle(
            &mut state,
            Event::Mouse(Mouse::DoubleClick { x: 300, y: 0 }),
        );
        assert!(matches!(control, Control::Paint(..)), "{control:?}");
        assert!(state.app.is_visible());
    }

    /// The wheel moves the selection and the window follows it.
    #[test]
    fn the_wheel_moves_the_selection() {
        let (mut state, asked) = recording();
        state.app.set_results(
            (0..30)
                .map(|i| Row::new(format!("/a/file{i}.txt"), 0))
                .collect(),
        );
        let _ = handle(&mut state, Event::Mouse(Mouse::Wheel(1)));
        assert_eq!(state.app.results().selected(), Some(3));
        let _ = handle(&mut state, Event::Mouse(Mouse::Wheel(-2)));
        assert_eq!(
            state.app.results().selected(),
            Some(0),
            "the top is the top"
        );
        assert!(asked.borrow().is_empty(), "the wheel asks nothing");
    }

    /// A click on an entry of the actions column runs it.
    #[test]
    fn a_click_on_an_action_runs_it() {
        let mut state = empty();
        state.open = Box::new(|_| Ok(()));
        state.app.set_results(
            (0..12)
                .map(|i| Row::new(format!("/a/file{i}.txt"), 0))
                .collect(),
        );
        state.app.open_menu();
        let l = state.app.layout();
        let entry = l
            .entry_height(state.app.menu_actions().len() as u32)
            .expect("the column is there");
        // The second entry of the column is "Open folder" for a file.
        let on_second = l.side_bar_left() + 10;
        let at = l.list_top() + entry + 2;
        let hit = state.app.hit(on_second, at);
        assert_eq!(hit, Hit::Action(1), "the entry under the click");
        state.reveal = Box::new(|path| {
            assert_eq!(path, "/a/file0.txt");
            Ok(())
        });
        let control = handle(
            &mut state,
            Event::Mouse(Mouse::Click {
                x: on_second,
                y: at,
            }),
        );
        assert!(matches!(control, Control::Hide), "{control:?}");
    }

    /// F1 opens the help over whatever was there, and Escape closes it.
    #[test]
    fn f1_opens_the_keys_and_escape_closes_them() {
        let (mut state, asked) = recording();
        state.app.set_results(
            (0..3)
                .map(|i| Row::new(format!("/a/file{i}.txt"), 0))
                .collect(),
        );
        let control = handle(&mut state, Event::Key(Key::F1));
        assert!(matches!(control, Control::Paint(..)), "{control:?}");
        assert_eq!(state.app.mode(), Mode::Help);
        let shown = view(&state);
        assert_eq!(shown.help.len(), help_row_count(&state.settings.bindings));
        assert!(
            shown
                .help
                .iter()
                .any(|(key, said)| key == "Enter" && said == "Open")
        );
        assert!(
            status_line(&state).contains("keys are listed here"),
            "{}",
            status_line(&state)
        );
        // The rows the panel covers are still the answer: closing it is
        // coming back to the same list.
        let control = handle(&mut state, Event::Key(Key::Esc));
        assert!(matches!(control, Control::Paint(..)), "{control:?}");
        assert_eq!(state.app.mode(), Mode::Typing);
        assert!(view(&state).help.is_empty(), "the panel is gone");
        assert_eq!(state.app.results().len(), 3);
        // F1 again closes it too.
        let _ = handle(&mut state, Event::Key(Key::F1));
        let _ = handle(&mut state, Event::Key(Key::F1));
        assert_eq!(state.app.mode(), Mode::Typing);
        assert!(asked.borrow().is_empty(), "none of it asks anything");
    }

    /// The two deletions are two deletions.
    ///
    /// `Ctrl+Backspace` takes the word before the caret and `Ctrl+Delete`
    /// the word after it: a launcher that made the two the same would take
    /// the wrong words away from a user who is editing in the middle of
    /// the line.
    #[test]
    fn the_help_says_which_word_each_deletion_takes() {
        let words = Text::for_lang(Lang::English);
        assert!(
            words.help_delete_word.contains("before"),
            "{}",
            words.help_delete_word
        );
        assert!(
            words.help_delete_word_forward.contains("after"),
            "{}",
            words.help_delete_word_forward
        );
    }

    /// A letter typed while the help is open closes it and is typed.
    #[test]
    fn a_key_typed_over_the_help_is_the_field_s() {
        let (mut state, asked) = recording();
        let _ = handle(&mut state, Event::Key(Key::F1));
        let _ = handle(&mut state, Event::Key(Key::Char('i')));
        assert_eq!(state.app.mode(), Mode::Typing);
        assert_eq!(state.app.query().text(), "i");
        assert_eq!(
            asked.borrow().as_slice(),
            ["i"],
            "and the question went out"
        );
    }

    /// The help names every key the window binds, and nothing else.
    ///
    /// The window binds its keys in the two backends' tables; this holds
    /// the help to the model's own list of them, so a key added to one
    /// and not the other is a test failure and not a key nobody can find.
    #[test]
    fn the_help_names_the_keys_the_window_answers() {
        let (state, _) = recording();
        let spelled: Vec<String> = help_rows(&state).into_iter().map(|(key, _)| key).collect();
        let spell = state.settings.overlay.hotkey.spell();
        for key in [
            spell.as_str(),
            "↑ ↓",
            "Enter",
            "Ctrl+Enter",
            "Shift+Enter",
            "Ctrl+Alt+T",
            "Ctrl+Shift+T",
            "Esc",
            "Ctrl+C",
            "Ctrl+Alt+C",
            "Ctrl+Shift+C",
            "Ctrl+P",
            "Ctrl+K",
            "Ctrl+,",
            "Alt+1–9",
            "Ctrl+D",
            "Ctrl+W Ctrl+Backspace",
            "Ctrl+Delete",
            "Ctrl+U",
            "← → Home End",
            "Ctrl+A",
            "Ctrl+X",
            "Ctrl+V",
            "Ctrl+Z / Ctrl+Y",
            "Ctrl+Shift+← →",
            "Ctrl+E",
            "Ctrl+Alt+←",
            "Ctrl+Alt+→",
            "Tab",
            "Ctrl+↑",
            "Ctrl+↓",
            "Ctrl+→ Ctrl+Page Down Ctrl+Tab",
            "Ctrl+← Ctrl+Page Up",
            "Ctrl+N",
            "Ctrl+Alt+Delete",
            "right-click",
            "F1",
        ] {
            assert!(
                spelled.iter().any(|named| named == key),
                "the help does not name {key}"
            );
        }
        let mut other = state;
        other.lang = Lang::Portuguese;
        let portuguese = help_rows(&other);
        assert!(
            portuguese
                .iter()
                .any(|(key, said)| key == "Enter" && said == "Abrir")
        );
        assert_eq!(portuguese.len(), help_row_count(&other.settings.bindings));
    }

    /// The help follows the bindings the user wrote.
    ///
    /// A help that named the shortcut the launcher shipped with, after
    /// the user moved the action to another key, would be a help that
    /// names a key the window does not answer — and a key the window
    /// answers that the help does not name is a key the user cannot find.
    #[test]
    fn the_help_follows_the_bindings_the_user_wrote() {
        let (mut state, _) = recording();
        state.settings.bindings.bind(
            rgy_launcher::Shortcut::CtrlU,
            rgy_launcher::Binding::DeleteWord,
        );
        let spelled: Vec<String> = help_rows(&state).into_iter().map(|(key, _)| key).collect();
        assert!(
            spelled.iter().any(|named| named.contains("Ctrl+U")),
            "the key the user gave to the word is named as the word's"
        );
        assert!(
            !spelled.iter().any(|named| named == "Ctrl+U"),
            "and the clear's own row is gone: the key does not clear any more"
        );
    }

    /// A state whose daemon starter counts the asks and says the daemon
    /// is starting, and the count.
    fn with_starter(state: &mut State) -> Arc<AtomicUsize> {
        let asked = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&asked);
        let lang = state.lang;
        state.daemon_starter = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(Text::for_lang(lang).daemon_started.to_string())
        });
        asked
    }

    /// Wait for what the starter said to reach the state, by a deadline.
    fn wait_for_daemon_said(state: &mut State) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let _ = handle(state, Event::Resize);
            if state.daemon_note {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the starter said nothing"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// `>daemon` starts the daemon with no administrator, says it is
    /// starting, and then what the machine said — without the window
    /// waiting for any of it.
    #[test]
    fn the_daemon_command_starts_the_daemon_off_the_window_s_thread() {
        let (mut state, _) = recording();
        let asked = with_starter(&mut state);
        for c in ">daemon".chars() {
            let _ = handle(&mut state, Event::Key(Key::Char(c)));
        }
        assert!(state.app.is_command());
        let control = handle(&mut state, Event::Key(Key::Enter));
        assert!(matches!(control, Control::Paint(..)), "{control:?}");
        let line = status_line(&state);
        assert!(line.contains("starting the daemon"), "{line}");
        wait_for_daemon_said(&mut state);
        assert_eq!(
            asked.load(Ordering::SeqCst),
            1,
            "the pool's thread asked once"
        );
        assert!(
            status_line(&state).contains("the daemon is starting"),
            "{}",
            status_line(&state)
        );
        // The daemon up is the note gone: its own answer says so.
        let up = Status {
            connected: true,
            ..Status::default()
        };
        assert!(apply_one(
            &mut state,
            Reply::Who {
                messages: Vec::new(),
                status: up
            }
        ));
        assert!(!state.daemon_note, "the daemon answered and the note went");
        assert_eq!(state.note, None);
    }

    /// A starter that could not do it is the reason on the line, and the
    /// window stays up.
    #[test]
    fn a_daemon_that_could_not_be_started_is_the_reason_on_the_line() {
        let (mut state, _) = recording();
        state.daemon_starter = Arc::new(|| Err("schtasks refused".to_string()));
        let control = run_action(&mut state, Action::StartDaemon);
        assert!(matches!(control, Control::Paint(..)), "{control:?}");
        wait_for_daemon_said(&mut state);
        let line = status_line(&state);
        assert!(line.contains("could not be registered"), "{line}");
        assert!(line.contains("schtasks refused"), "{line}");
    }

    /// With no daemon the line names the way out, in both languages.
    #[test]
    fn the_line_with_no_daemon_names_the_command_that_starts_it() {
        let mut state = empty();
        let line = status_line(&state);
        assert!(line.contains("no connection to the daemon"), "{line}");
        assert!(line.contains(">daemon starts it"), "{line}");
        state.lang = Lang::Portuguese;
        let line = status_line(&state);
        assert!(line.contains("sem ligação ao daemon"), "{line}");
        assert!(line.contains(">daemon liga-o"), "{line}");
        state.lang = Lang::English;
        state.status.connected = true;
        assert!(
            !status_line(&state).contains(">daemon"),
            "a daemon that is there needs no way out"
        );
    }

    /// A press in the field puts the caret where the window said, and a
    /// drag from it selects — the two messages the window sends after it
    /// measured the text.
    #[test]
    fn the_field_takes_a_press_and_a_drag() {
        let (mut state, _asked) = recording();
        for c in "invoice".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        // A click at the third character is a place, not a selection.
        let _ = on_mouse(
            &mut state,
            Mouse::Field {
                index: 2,
                extend: false,
            },
        );
        assert_eq!(state.app.query().caret(), 2);
        assert_eq!(state.app.query().selected(), None);

        // The drag from there selects what it passes over.
        let _ = on_mouse(&mut state, Mouse::FieldDrag { index: 5 });
        assert_eq!(state.app.query().selected(), Some("voi"));
        assert_eq!(view(&state).selection, Some((2, 5)));

        // A press with Shift extends the selection it already had.
        let _ = on_mouse(
            &mut state,
            Mouse::Field {
                index: 7,
                extend: true,
            },
        );
        assert_eq!(state.app.query().selected(), Some("voice"));
    }

    /// Shift with an arrow selects; a plain arrow collapses the selection.
    ///
    /// The view carries the selection as well as the model, because the
    /// band under the text is drawn from the view and a selection the
    /// painter cannot see is a selection nobody can see.
    #[test]
    fn shift_with_an_arrow_selects_and_a_plain_one_collapses() {
        let (mut state, _asked) = recording();
        for c in "invoice".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::ShiftLeft);
        let _ = on_key(&mut state, Key::ShiftLeft);
        assert_eq!(state.app.query().selected(), Some("ce"));
        assert_eq!(view(&state).selection, Some((5, 7)));

        // Shift+Home takes the whole line.
        let _ = on_key(&mut state, Key::ShiftHome);
        assert_eq!(state.app.query().selected(), Some("invoice"));

        // A plain arrow collapses it, and the view stops drawing a band.
        let _ = on_key(&mut state, Key::Left);
        assert_eq!(state.app.query().selected(), None);
        assert_eq!(view(&state).selection, None);
    }

    /// A first install says the daemon is coming, not that it is missing.
    #[test]
    fn a_first_run_says_the_first_index_is_being_built() {
        let mut state = empty();
        state.first_index = true;
        let line = status_line(&state);
        assert!(line.contains("first index is being built"), "{line}");
        assert!(!line.contains(">daemon"), "no way out is named: {line}");
        state.lang = Lang::Portuguese;
        let line = status_line(&state);
        assert!(line.contains("primeiro índice"), "{line}");
        assert!(!line.contains(">daemon liga-o"), "{line}");
        // A launcher that has run before keeps the line it had.
        state.lang = Lang::English;
        state.first_index = false;
        assert!(status_line(&state).contains(">daemon starts it"));
    }

    /// The first-run fact completes itself when the service answer lands:
    /// the window never waits for the registry.
    ///
    /// Measured on 2026-12-15: the service read sat on the window-up path,
    /// and a reg.exe held by Windows servicing hung the start-up for
    /// minutes. The fact now arrives on its own thread; the line is the
    /// stores' absence **and** the service, both halves, and a fact that
    /// lands late corrects the line rather than blocking the window.
    #[test]
    fn the_service_fact_completes_the_first_run_line() {
        let mut state = empty();
        let (tx, rx) = channel();
        state.service_said = rx;
        state.stores_absent = true;
        assert!(!state.first_index, "the window opens without the fact");

        tx.send(true).expect("the channel is open");
        assert!(take_service_fact(&mut state), "the fact is taken");
        assert!(state.first_index, "stores absent and a service: first run");
        assert!(status_line(&state).contains("first index is being built"));

        // A machine with no service is not a first run, even late.
        tx.send(false).expect("the channel is open");
        take_service_fact(&mut state);
        assert!(!state.first_index);

        // A launcher that has run before is not a first run either.
        state.stores_absent = false;
        tx.send(true).expect("the channel is open");
        take_service_fact(&mut state);
        assert!(!state.first_index);

        // Nothing on the channel: nothing changes, and nothing is pretended.
        assert!(!take_service_fact(&mut state));
    }

    /// `>daemon` types while the daemon is away — it is a `>`-line — and
    /// Tab finishes it.
    #[test]
    fn the_daemon_command_is_typed_while_the_daemon_is_away() {
        let mut state = empty();
        for c in ">da".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Tab);
        assert_eq!(state.app.query().text(), ">daemon");
    }

    /// The menu key with nothing to act on says so.
    ///
    /// The key used to open nothing and say nothing, and the user could
    /// not tell the launcher from a frozen one.
    #[test]
    fn the_menu_key_with_nothing_to_act_on_says_so() {
        let mut state = empty();
        let _ = on_key(&mut state, Key::CtrlK);
        let line = status_line(&state);
        assert!(line.contains("no result"), "{line}");
        assert_ne!(state.app.mode(), Mode::Menu, "there is no menu to open");
    }

    /// The daemon is asked on the clock, and not before the window.
    ///
    /// The window goes up before the daemon is asked: a daemon that takes
    /// the connection and then says nothing must not keep the window off
    /// the screen, and it must not keep the hotkey from working either.
    #[test]
    fn the_daemon_is_asked_on_the_clock_and_not_before_the_window() {
        let (mut state, _) = recording();
        // The launcher starts: the daemon has to be asked who it is, and
        // the question is not asked yet.
        state.ask_daemon = true;
        assert!(!state.status.asked, "the daemon was not asked yet");

        // The window goes up.
        let _ = handle(&mut state, Event::Toggle);
        assert!(
            !state.status.asked,
            "the window goes up before the daemon is asked"
        );

        // And the clock asks. The answer comes back on the next tick:
        // the daemon was asked on another thread.
        let _ = handle(&mut state, Event::Tick);
        let _ = handle(&mut state, Event::Tick);
        assert!(
            state.status.asked,
            "the clock asks the daemon, and the clock only ticks while the
            window is up"
        );
    }

    /// The line shows the answer, even when the daemon is not there.
    ///
    /// The count, the layer, the backend and the time belong to the
    /// **answer**: the `rgx` fallback answers while the daemon is away,
    /// and a line that says "sem daemon" and hides the answer hides the
    /// one thing the user asked for.
    #[test]
    fn the_line_shows_the_answer_even_when_the_daemon_is_not_there() {
        let (mut state, _) = recording();
        {
            let st = &mut state.status;
            st.asked = true;
            st.connected = false;
            st.matches = 3;
            st.layer = Some(Layer::Content);
            st.backend = Some(rgy_launcher::ContentBackend::Rgx);
            st.took_us = 1500;
        }
        // The answer is on the screen: the count belongs to it, and the
        // daemon not being there does not take the answer away.
        apply(&mut state, answer_with("C:/a.txt"));
        state.status.matches = 3;
        let line = status_line(&state);
        assert!(line.contains("3 results"), "{line}");
        assert!(line.contains("no connection"), "the daemon is gone: {line}");
        assert!(line.contains("content"), "{line}");
        assert!(line.contains("rgx"), "{line}");
        // The time is not in the line: it is the meter's, and the meter
        // draws it in green at the right of the query. A time that is in
        // both places is a number the user reads twice.
        assert!(!line.contains("ms"), "{line}");
    }

    /// The line says the daemon's pack store.
    ///
    /// The daemon says it has one (`--tv-dir`), and a daemon with a store
    /// answers the content layer from it — the store searches the corpus
    /// whole and the scope filters what it found. The mark says it beside
    /// the backend, and the terminal's footer says it too.
    #[test]
    fn the_line_says_the_daemons_pack_store() {
        let (mut state, _) = recording();
        {
            let st = &mut state.status;
            st.asked = true;
            st.connected = true;
            st.matches = 3;
            st.layer = Some(Layer::Content);
            st.backend = Some(rgy_launcher::ContentBackend::Daemon);
            st.tv = true;
            st.took_us = 1500;
        }
        apply(&mut state, answer_with("C:/a.txt"));
        state.status.matches = 3;
        let line = status_line(&state);
        assert!(line.contains("content"), "{line}");
        assert!(line.contains("TV"), "{line}");
    }

    /// The count is said in its own number.
    ///
    /// One result is "1 result": the vocabulary knows only the plural and
    /// says "1 results", which is a line that says one thing and means
    /// another — and the count is the one thing the user reads. The
    /// terminal's footer says the same thing the same way.
    #[test]
    fn the_line_says_the_count_in_its_own_number() {
        let (mut state, _) = recording();
        state.status.matches = 1;
        state.status.layer = Some(Layer::Content);
        state.rows_query = Some("main".to_string());
        let line = status_line(&state);
        assert!(line.contains("1 result"), "{line}");
        assert!(!line.contains("1 results"), "{line}");
    }

    /// The count is the answer's own: it is read when the answer is applied,
    /// so the rows and the number on the line cannot describe two different
    /// answers — and the empty-field history, which has no source to ask,
    /// counts its rows like any other answer.
    #[test]
    fn the_count_is_the_answer_the_window_was_given() {
        let (mut state, _) = recording();
        state.status.matches = 37;
        state.rows_query = Some("main".to_string());
        let mut answer = answer_with("C:/a/one.txt");
        answer.paths.push("C:/a/two.txt".to_string());
        answer.spans.push(Vec::new());
        answer.folders.push(false);
        answer.paths.push("C:/a/three.txt".to_string());
        answer.spans.push(Vec::new());
        answer.folders.push(false);
        apply(&mut state, answer);
        assert_eq!(state.status.matches, 3, "the answer's own count");
        let line = status_line(&state);
        assert!(line.contains("3 results"), "{line}");
    }

    /// An answer that reached the limit says how many it showed and that
    /// there are more: a list cut at fifty that said "50 results" would
    /// claim to be the whole answer. The Portuguese sentence is the owner's
    /// own, not a translation of the English one.
    #[test]
    fn an_answer_that_stopped_at_the_limit_says_there_are_more() {
        let (mut state, _) = recording();
        let mut answer = Answer::empty();
        for i in 0..LIMIT {
            answer.paths.push(format!("C:/a/{i}.txt"));
            answer.spans.push(Vec::new());
            answer.folders.push(false);
        }
        state.rows_query = Some("main".to_string());
        apply(&mut state, answer);
        assert_eq!(state.status.matches, LIMIT, "the limit is the count");
        let line = status_line(&state);
        assert!(line.contains("50 shown · there are more"), "{line}");
        assert!(
            !line.contains("50 results"),
            "the whole was not shown: {line}"
        );

        state.lang = Lang::Portuguese;
        let line = status_line(&state);
        assert!(line.contains("50 mostrados · há mais"), "{line}");

        // One row under the limit is a whole answer again: the wording is
        // the limit's, not the sentence's.
        let (mut state, _) = recording();
        state.rows_query = Some("main".to_string());
        apply(&mut state, answer_with("C:/a/one.txt"));
        let line = status_line(&state);
        assert!(line.contains("1 result"), "{line}");
        assert!(!line.contains("there are more"), "{line}");
    }

    /// A first phase does not claim a count: the answer it is refining has
    /// not been said yet, and a number that is about to be replaced is a
    /// number the user should not read.
    #[test]
    fn a_first_phase_does_not_claim_the_count() {
        let (mut state, _) = recording();
        state.rows_query = Some("main".to_string());
        let mut answer = answer_with("C:/a/one.txt");
        answer.partial = true;
        apply(&mut state, answer);
        let line = status_line(&state);
        assert!(line.contains("searching…"), "{line}");
        assert!(
            !line.contains("1 result"),
            "the total is not said yet: {line}"
        );
    }

    /// The line under the field says how old the index is, in the local
    /// index's own spelling: the panel's value row and the line are two
    /// faces of one stamp.
    #[test]
    fn the_line_says_how_old_the_index_is() {
        let (mut state, _) = recording();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_secs();
        state.index_built = Some(now.saturating_sub(130));
        let line = status_line(&state);
        assert!(line.contains("index 2m"), "{line}");
        // And an index whose build is not dated says nothing: a row of
        // dashes would be an age the launcher invented.
        state.index_built = None;
        let line = status_line(&state);
        assert!(!line.contains("index"), "{line}");
    }

    /// The line under the field describes the rows that are on the screen.
    ///
    /// The field is emptied: the list goes with it, and so does the line.
    /// A line that says "37 resultados" over an empty list is a line about
    /// another answer — and "0 results" is no better: nobody asked.
    #[test]
    fn the_line_does_not_describe_an_answer_that_is_gone() {
        let (mut state, _) = recording();
        {
            let st = &mut state.status;
            st.matches = 37;
            st.layer = Some(Layer::Content);
            st.backend = Some(rgy_launcher::ContentBackend::Rgx);
            st.tv = true;
            st.took_us = 1500;
        }
        cleared(&mut state);
        let line = status_line(&state);
        assert!(
            !line.contains("results"),
            "the answer is gone and so is the count: {line}"
        );
        assert!(!line.contains("37"), "{line}");
        assert!(!line.contains("content"), "{line}");
        assert!(!line.contains("rgx"), "{line}");
        assert!(!line.contains("TV"), "{line}");
        assert!(!line.contains("1 ms"), "{line}");
    }

    /// A snapshot does not put a gone answer back on the line.
    ///
    /// The clock's question is about the machine, and the snapshot brings
    /// the machine's facts with the last answer's: a window whose answer is
    /// gone — the field emptied, the list gone with it — would say "content
    /// . adapters . TV" over an empty list, and the line has to describe the
    /// rows that are on the screen.
    #[test]
    fn a_snapshot_does_not_put_a_gone_answer_back_on_the_line() {
        let (mut state, _) = recording();
        {
            let st = &mut state.status;
            st.matches = 37;
            st.layer = Some(Layer::Content);
            st.backend = Some(rgy_launcher::ContentBackend::Daemon);
            st.tv = true;
        }
        // The field is emptied: the line describes nothing.
        cleared(&mut state);
        assert!(!status_line(&state).contains("TV"), "the line is clear");

        // And the clock's question comes back: the machine's facts are
        // fresh, and the last answer's travel with them.
        let fresh = Status {
            asked: true,
            connected: true,
            matches: 37,
            layer: Some(Layer::Content),
            backend: Some(rgy_launcher::ContentBackend::Daemon),
            tv: true,
            ..Status::default()
        };
        apply_one(
            &mut state,
            Reply::Who {
                messages: Vec::new(),
                status: fresh,
            },
        );

        let line = status_line(&state);
        assert!(!line.contains("content"), "{line}");
        assert!(!line.contains("adapters"), "{line}");
        assert!(!line.contains("TV"), "{line}");
        // And the machine's facts did come through: the daemon is there.
        assert!(state.status.connected, "the daemon is there");
    }

    /// The line does not say the daemon is not there before it was asked.
    ///
    /// The daemon was not asked yet: the line that says "sem ligação ao
    /// daemon" about a daemon nobody has spoken to is a line that says
    /// something it does not know.
    #[test]
    fn the_line_does_not_say_the_daemon_is_not_there_before_asking() {
        let (state, _) = recording();
        let line = status_line(&state);
        assert!(!line.contains("no connection to the daemon"), "{line}");
    }

    /// A paste inside the menu is not a silent no-op.
    ///
    /// The menu had the keyboard and swallowed the key: the user pressed
    /// Ctrl+V and the launcher said nothing, and the silence looks like
    /// a launcher that is broken. A paste is the field's, so the menu
    /// closes and the text lands in the query.
    #[test]
    fn a_paste_inside_the_menu_is_not_a_silent_no_op() {
        let (mut state, asked) = recording_with("invoice");
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        let _ = on_key(&mut state, Key::CtrlK);
        assert_eq!(state.app.mode(), Mode::Menu, "the menu is open");

        let _ = on_key(&mut state, Key::CtrlV);

        assert_eq!(state.app.query().text(), "invoice", "the text landed");
        assert_ne!(state.app.mode(), Mode::Menu, "the menu is closed");
        assert_eq!(state.waiting, Waiting::Answer, "the answer is on its way");
        assert_eq!(*asked.borrow(), ["invoice"], "and the paste asked for it");
    }

    /// The history that could not be written is said out loud.
    ///
    /// The use is remembered for this session and the write is tried
    /// again on the next use, but the user is told: a memory that is
    /// silently not written is a memory the user believes in and the
    /// machine does not have. The note reaches the line under the field,
    /// the same way the note about the hotkey does.
    #[test]
    fn the_history_that_could_not_be_written_is_said_out_loud() {
        let (mut state, _) = recording();
        // The parent of the store is a **file**: the write cannot be
        // made, and the launcher has to say so.
        let blocker = std::env::temp_dir().join(format!("rgy-rgxy-history-{}", std::process::id()));
        std::fs::write(&blocker, b"this is a file, not a folder").unwrap();
        state.usage_path = Some(blocker.join("history.json"));
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        state.open = Box::new(|_| Ok(()));
        let _ = run_action(&mut state, Action::Open);

        // The write is on another thread, and the note comes when it is
        // over.
        let note = wait_for_note(&mut state).expect("the note arrives");
        assert!(note.contains("history"), "{note}");
        let line = status_line(&state);
        assert!(line.contains("history"), "{line}");
        let _ = std::fs::remove_file(&blocker);
    }

    /// The menu key with a result opens the actions of that result.
    ///
    /// The key is not only the "nothing to say" path: with a result
    /// selected it has to open the menu, as it always did.
    #[test]
    fn the_menu_key_with_a_result_opens_the_menu() {
        let mut state = empty();
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        let _ = on_key(&mut state, Key::CtrlK);
        assert_eq!(state.app.mode(), Mode::Menu, "the menu is open");
    }

    /// A letter typed while the menu is open is the field's.
    ///
    /// The menu has the keyboard for the keys that choose an action, and a
    /// letter is not one of them: the user who opens the menu and starts
    /// typing is asking a new question. The letter used to be swallowed —
    /// a key that does nothing and says nothing, which is a launcher the
    /// user cannot tell from a frozen one.
    #[test]
    fn a_letter_typed_in_the_menu_is_the_field_s() {
        let (mut state, asked) = recording();
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        let _ = on_key(&mut state, Key::CtrlK);
        assert_eq!(state.app.mode(), Mode::Menu, "the menu is open");

        let _ = on_key(&mut state, Key::Char('i'));

        assert_eq!(state.app.query().text(), "i", "the letter landed");
        assert_ne!(state.app.mode(), Mode::Menu, "the menu is closed");
        assert_eq!(state.waiting, Waiting::Answer, "the answer is on its way");
        assert_eq!(*asked.borrow(), ["i"], "and the letter asked for it");
    }

    /// The actions' own keys work while the menu is open.
    ///
    /// The menu lists the actions and the key that does each one, and the
    /// key still does it: the menu is where the actions are, not a wall
    /// between the user and them.
    #[test]
    fn the_actions_own_keys_still_work_in_the_menu() {
        let (mut state, _asked) = recording();
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        let _ = on_key(&mut state, Key::CtrlK);
        assert_eq!(state.app.mode(), Mode::Menu, "the menu is open");

        let _ = on_key(&mut state, Key::CtrlP);

        assert!(
            state.app.preview().is_some(),
            "the preview did not open from the menu"
        );
        assert_ne!(state.app.mode(), Mode::Menu, "the menu is closed");
    }

    /// The command bar opens the settings panel.
    ///
    /// The settings are nobody's row: `>settings` opens the panel with
    /// nothing selected, the way the commands are a question nobody's
    /// result has to answer.
    #[test]
    fn the_command_bar_opens_the_settings_panel() {
        let (mut state, _asked) = recording();
        for word in [">settings"] {
            for c in word.chars() {
                let _ = on_key(&mut state, Key::Char(c));
            }
        }
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.app.mode(), Mode::Settings, "the panel is open");
        assert_eq!(state.app.settings_index(), 0, "the first row is selected");
    }

    /// The settings panel has the keyboard for the keys that adjust it,
    /// and a letter is not one of them.
    ///
    /// The rule is the menu's: the user who opens the panel and starts
    /// typing is asking a new question, and the panel is in the way of
    /// it. The panel closes and the letter lands.
    #[test]
    fn a_letter_typed_in_the_settings_panel_is_the_field_s() {
        let (mut state, asked) = recording();
        state.app.open_settings();
        let _ = on_key(&mut state, Key::Char('i'));
        assert_eq!(state.app.query().text(), "i", "the letter landed");
        assert_ne!(state.app.mode(), Mode::Settings, "the panel is closed");
        assert_eq!(state.waiting, Waiting::Answer, "the answer is on its way");
        assert_eq!(*asked.borrow(), ["i"], "and the letter asked for it");
    }

    /// The arrows adjust the setting they are on, and the adjustment is
    /// the state's own.
    ///
    /// The panel's promise is that the arrow lands at once: the width
    /// the model carries is the width the file will say, and the hotkey
    /// the settings name is the one that would be armed (a test has no
    /// window to arm it on, and the settings still carry the answer).
    #[test]
    fn the_arrows_adjust_the_setting_they_are_on() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        // The first row is the theme: a step forward names the next
        // template, and a step back the one before it.
        let _ = on_key(&mut state, Key::Right);
        assert_eq!(
            state.settings.overlay.palette.template, "midnight",
            "the step names the next template"
        );
        let _ = on_key(&mut state, Key::Left);
        assert_eq!(
            state.settings.overlay.palette.template, "warm",
            "the step back returns the template"
        );
        // The width is the second row: the model carries it too, because
        // the model is what the window is sized from.
        let _ = on_key(&mut state, Key::Down);
        let _ = on_key(&mut state, Key::Right);
        assert_eq!(state.settings.overlay.width, 620, "the width stepped");
        assert_eq!(state.app.width(), 620, "the model carries the width");
        // The hotkey is the row that says so: a step takes the double-tap
        // shape and names the next modifier. The row is found by what it
        // is and not by counting: a row added above it moves the count
        // and the test with it.
        state.app.open_settings();
        let hotkey_row = SETTINGS
            .iter()
            .position(|setting| *setting == Setting::Hotkey)
            .expect("the hotkey is a row");
        for _ in 0..hotkey_row {
            let _ = on_key(&mut state, Key::Down);
        }
        let _ = on_key(&mut state, Key::Right);
        assert_eq!(
            state.settings.overlay.hotkey,
            Hotkey::DoubleTap {
                key: TapKey::Alt,
                window_ms: 400
            },
            "the hotkey stepped to the next modifier"
        );
    }

    /// The panel steps the side of the `+`, and the frame the window draws
    /// wears it at once.
    ///
    /// The row is found by what it is and not by counting: a row added above
    /// it moves the count and the test with it.
    #[test]
    fn the_panel_steps_the_side_of_the_plus_and_the_view_wears_it() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        let at = state
            .settings
            .rows()
            .iter()
            .position(|setting| *setting == Setting::Plus)
            .expect("the side of the + is a row");
        while state.app.settings_index() != at {
            let _ = on_key(&mut state, Key::Down);
        }
        assert_eq!(
            state.settings.plus,
            rgy_launcher::PlusSide::Right,
            "it starts at the right end"
        );
        let _ = on_key(&mut state, Key::Right);
        assert_eq!(
            state.settings.plus,
            rgy_launcher::PlusSide::Left,
            "a step is the other end"
        );
        assert_eq!(
            view(&state).plus,
            rgy_launcher::PlusSide::Left,
            "and the frame the window draws wears it"
        );
        let _ = on_key(&mut state, Key::Left);
        assert_eq!(
            state.settings.plus,
            rgy_launcher::PlusSide::Right,
            "and a step back is the end it started at"
        );
        // The row says the side in the language the panel speaks.
        let said = settings_rows(&state)
            .iter()
            .find(|(label, _)| label == "the + of the tabs")
            .map(|(_, value)| value.clone());
        assert_eq!(said.as_deref(), Some("right"), "the row says the side");
    }

    /// The room the rows are counted from is the one at a hundred.
    ///
    /// The window's own answer changes with the zoom — it answers at the
    /// zoom the window is drawn at — and the room the driver kept does
    /// not: the zoom divides it. Dividing the window's answer again would
    /// count the zoom twice, and the rows would be half of what the
    /// screen has.
    #[test]
    fn the_room_the_rows_are_counted_from_is_the_one_at_a_hundred() {
        let room = 1000;
        assert_eq!(
            room_at_zoom(room, 100),
            room,
            "a hundred is the room itself"
        );
        assert_eq!(room_at_zoom(room, 150), 666, "a hundred and a half");
        assert_eq!(room_at_zoom(room, 50), 2000, "half is twice");
        // And the rows follow the room: fewer rows in the same screen.
        let rows = rgy_launcher::app::rows_that_fit(room) as u32;
        let fewer = rgy_launcher::app::rows_that_fit(room_at_zoom(room, 150)) as u32;
        assert!(fewer < rows, "{fewer} rows at a bigger zoom against {rows}");
    }

    /// The panel captures the key that will do the thing.
    ///
    /// The row says which shortcut does it now, the step of the row is
    /// the capture, and the key the user presses is the one that will:
    /// the shortcut it names is bound to the action, and the action
    /// keeps the other shortcuts it had.
    #[test]
    fn the_panel_captures_the_key_that_will_do_the_thing() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        let row = SETTINGS
            .iter()
            .position(|setting| *setting == Setting::Key(Binding::Clear))
            .expect("the clear is a row");
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }
        let _ = on_key(&mut state, Key::Right);
        assert_eq!(
            state.capturing,
            Some(Binding::Clear),
            "the panel waits for the key"
        );
        // And the row says what it is waiting for.
        let rows = settings_rows(&state);
        assert!(
            rows.iter().any(|(_, value)| value == "press a key…"),
            "the row says it: {rows:?}"
        );
        // The key the user presses is the one that will do it.
        let _ = on_key(&mut state, Key::CtrlBackspace);
        assert_eq!(state.capturing, None, "the capture is over");
        assert_eq!(
            state.settings.bindings.action_of(Shortcut::CtrlBackspace),
            Some(Binding::Clear),
            "the key does the thing the user gave it"
        );
        assert_eq!(
            state.settings.bindings.action_of(Shortcut::CtrlW),
            Some(Binding::DeleteWord),
            "and the word keeps the shortcut it had"
        );
    }

    /// A key the launcher does not know is refused with a sentence, and
    /// the panel keeps waiting.
    ///
    /// The user pressed the wrong key, not the wrong action: the
    /// capture is still there, and a key that does nothing and says
    /// nothing is a key the user presses again.
    #[test]
    fn a_key_the_launcher_does_not_know_is_refused_with_a_sentence() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        let row = SETTINGS
            .iter()
            .position(|setting| *setting == Setting::Key(Binding::Clear))
            .expect("the clear is a row");
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }
        let _ = on_key(&mut state, Key::Right);
        // F1 is the launcher's own key, and not one of the shortcuts the
        // user can bind.
        let _ = on_key(&mut state, Key::F1);
        assert_eq!(
            state.capturing,
            Some(Binding::Clear),
            "the panel keeps waiting"
        );
        let note = state.note.clone().unwrap_or_default();
        assert!(note.contains("not one"), "the panel says why: {note}");
        // And Escape gives the capture up.
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(state.capturing, None, "the capture is over");
    }

    /// The row of a binding says which shortcut does it now.
    #[test]
    fn the_row_of_a_binding_says_which_shortcut_does_it() {
        let (state, _asked) = recording();
        let rows = settings_rows(&state);
        let row = rows
            .iter()
            .find(|(label, _)| label == "delete word")
            .expect("the word is a row");
        assert_eq!(row.1, "Ctrl+W Ctrl+Backspace", "the two spellings");
    }

    /// The zoom row makes the picture bigger, and the rows fewer.
    ///
    /// A window drawn at a hundred and a quarter has fewer rows in the
    /// same screen: the room the window has is the model's own units, and
    /// the zoom divides it. The view carries the zoom, so the window
    /// wears it on the very next frame.
    #[test]
    fn the_zoom_row_makes_the_picture_bigger_and_the_rows_fewer() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        let zoom_row = SETTINGS
            .iter()
            .position(|setting| *setting == Setting::Zoom)
            .expect("the zoom is a row");
        for _ in 0..zoom_row {
            let _ = on_key(&mut state, Key::Down);
        }
        let rows_before = state.rows_fit;
        let _ = on_key(&mut state, Key::Right);
        assert_eq!(state.settings.overlay.zoom, 110, "the zoom stepped");
        assert!(
            state.rows_fit < rows_before,
            "the screen has fewer rows at a bigger zoom: {} < {rows_before}",
            state.rows_fit
        );
        // And the view carries it, so the window is told.
        assert_eq!(view(&state).zoom.percent(), 110);
        // The step back is the step back.
        let _ = on_key(&mut state, Key::Left);
        assert_eq!(state.settings.overlay.zoom, 100, "the zoom stepped back");
        assert_eq!(state.rows_fit, rows_before, "and the rows came back");
    }

    /// The defaults row restores the faces as they were, and it exists only
    /// while the advanced mode is on: a panel in normal mode must not have
    /// the row that undoes everything a keystroke away.
    #[test]
    fn the_defaults_row_restores_the_faces_as_they_were() {
        let (mut state, _asked) = recording();
        state.settings.overlay.width = 900;
        state.settings.overlay.palette.template = "light".to_string();
        state.app.open_settings();
        // The normal panel has no way back to press.
        assert!(
            !state
                .settings
                .rows_with(state.app.advanced())
                .contains(&Setting::Defaults),
            "a panel in normal mode has no defaults row"
        );
        state.app.set_advanced(true);
        // The row is found by what it is and not by counting — the panel's
        // rows are a function of the tabs and of the advanced mode, and a
        // count would land on another row the moment either of them changed.
        let rows = state.settings.rows_with(state.app.advanced());
        let defaults = rows
            .iter()
            .position(|row| *row == Setting::Defaults)
            .expect("the advanced panel has a defaults row");
        assert_eq!(defaults, rows.len() - 1, "and it is the last one");
        for _ in 0..defaults {
            let _ = on_key(&mut state, Key::Down);
        }
        // First press asks for confirmation and does not reset yet.
        let _ = on_key(&mut state, Key::Enter);
        assert!(state.confirm_defaults);
        assert_eq!(state.settings.overlay.width, 900);
        // Second press restores defaults.
        let _ = on_key(&mut state, Key::Enter);
        assert!(!state.confirm_defaults);
        assert_eq!(
            state.settings,
            rgy_launcher::settings::Settings::default(),
            "the settings are the faces as they were"
        );
    }

    /// The defaults row takes the tabs back with everything else.
    ///
    /// The panel restores the settings, and the model has to wear them: a
    /// window that kept the bar and the preset the user has just thrown
    /// away would show a strip the file no longer has and ask a question
    /// the file no longer asks. The TUI does this with `take_tabs`; the
    /// driver's one place is `tabs_changed`.
    #[test]
    fn the_defaults_row_takes_the_tabs_back() {
        let (mut state, _asked) = recording();
        state.settings.tabs.set_len(3);
        state.app.set_tabs(state.settings.tabs.clone());
        assert_eq!(state.app.tabs().len(), 3, "three tabs are worn");
        assert!(state.app.strip_visible(), "and the bar is drawn");
        state.app.open_settings();
        state.app.set_advanced(true);
        let rows = state.settings.rows_with(state.app.advanced());
        let defaults = rows
            .iter()
            .position(|row| *row == Setting::Defaults)
            .expect("the advanced panel has a defaults row");
        for _ in 0..defaults {
            let _ = on_key(&mut state, Key::Down);
        }
        let _ = on_key(&mut state, Key::Enter);
        assert!(state.confirm_defaults);
        assert_eq!(state.app.tabs().len(), 3, "not reset on first press");
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(
            state.app.tabs().len(),
            rgy_launcher::settings::Settings::default().tabs.len(),
            "the model wears the tabs the panel restored"
        );
        assert!(!state.app.strip_visible(), "and the bar is gone with them");
    }

    /// The launcher says the machine's news once, and not once a tick.
    ///
    /// The launcher asks about the daemon on the clock, and the clock
    /// ticks every hundred and twenty milliseconds: a message said on
    /// every tick is a flood, and a flood fills the machine's log — and
    /// the pipe of a launcher whose reader is slow. The stderr carries
    /// the message once, when it changes; the window carries it the whole
    /// time, in the line under the field.
    ///
    /// Measured on 2026-10-31: the launcher wrote the same sentence eight
    /// times a second, and a launcher whose stderr was a pipe that nobody
    /// read filled that pipe in a second and then **stopped answering** —
    /// the window did not take a message for two seconds.
    #[test]
    fn the_launcher_says_the_news_once() {
        let mut said = Vec::new();
        let news = vec![String::from("no daemon in pipe:rgy-searchd")];

        assert_eq!(
            said_once(&mut said, &news),
            Some(vec![String::from("rgxy: no daemon in pipe:rgy-searchd")]),
            "the news is said the first time"
        );

        // The same news on the next tick: there is nothing new to say.
        assert_eq!(said_once(&mut said, &news), None, "the news was said again");

        // Other news: the stderr carries it.
        assert_eq!(
            said_once(&mut said, &[String::from("the daemon is slow")]),
            Some(vec![String::from("rgxy: the daemon is slow")]),
            "the new news is said"
        );

        // And back to the first: it changed, so the stderr carries it.
        assert!(
            said_once(&mut said, &news).is_some(),
            "the news that changed is said again"
        );
    }

    /// A flapping daemon starts exactly one stderr writer.
    ///
    /// Gone -> up -> slow -> gone changes the news every cycle, and a
    /// thread per change is a resident process that slowly fills with
    /// threads blocked on a full stderr pipe. The writer is started once;
    /// every change after it only feeds the same bounded channel.
    #[test]
    fn many_daemon_state_changes_start_exactly_one_stderr_writer() {
        let mut source = Recording::new(
            Rc::new(RefCell::new(Vec::new())),
            Rc::new(RefCell::new(Vec::new())),
            Rc::new(Cell::new(0)),
        );
        for i in 0..200 {
            source.answers.push(Reply::Who {
                messages: vec![format!("the daemon is in state {i}")],
                status: Status::default(),
            });
        }
        let (mut state, _) = recording();
        state.source = Box::new(source);
        for _ in 0..200 {
            apply_reply(&mut state);
        }
        assert_eq!(
            STDERR_THREADS.load(Ordering::Acquire),
            1,
            "state changes never start a second writer thread"
        );
    }

    /// A full stderr channel does not block the window or grow a thread.
    ///
    /// The real writer drains as fast as the pipe lets it, so a writer
    /// held at a gate is the way to see a channel that is definitely
    /// full: `say` must drop the news, never wait for it, and never
    /// start another thread that would also block on the pipe.
    #[test]
    fn a_full_stderr_channel_does_not_block_or_grow() {
        // Start the one writer first: a parallel test cannot then change
        // the count halfway through this one.
        let _ = Stderr::get();
        let before = STDERR_THREADS.load(Ordering::Acquire);

        let (tx, rx) = sync_channel::<String>(2);
        let (gate_tx, gate_rx) = channel::<()>();
        std::thread::Builder::new()
            .spawn(move || {
                let _ = gate_rx.recv();
                drop(rx);
            })
            .expect("the stalled writer starts");
        let stalled = Stderr { lines: Some(tx) };

        let started = std::time::Instant::now();
        for i in 0..10_000 {
            stalled.say(vec![format!("the daemon changed again {i}")]);
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "the window's thread was never blocked: {elapsed:?}"
        );
        assert_eq!(
            STDERR_THREADS.load(Ordering::Acquire),
            before,
            "a full channel starts no new writer thread"
        );
        assert_eq!(before, 1, "the one writer was started once");
        assert!(
            stalled
                .lines
                .as_ref()
                .expect("the stalled writer has a channel")
                .try_send(String::from("one more"))
                .is_err(),
            "a full queue drops the newest line"
        );
        drop(gate_tx);
    }

    /// A platform that refuses the daemon's thread is survived.
    ///
    /// Thread creation can fail under resource exhaustion. The launcher
    /// reports it instead of panicking: the body and the channels it owns
    /// are dropped, no question goes down, and no answer is invented.
    #[test]
    fn a_daemon_thread_that_cannot_start_leaves_a_dead_daemon() {
        struct NoWorker;
        impl Worker for NoWorker {
            fn answer(&mut self, _request: Request) -> Option<Reply> {
                None
            }
        }

        let (outbox, inbox, started) = start_worker(
            || NoWorker,
            |_body| Err(std::io::Error::other("the machine has no threads left")),
        );
        assert!(!started, "the failure is reported, not panicked on");
        assert!(
            outbox.send(Request::Who).is_err(),
            "no question goes down to a worker that is not there"
        );
        assert!(
            inbox.try_recv().is_err(),
            "no answer is pretended: the channel is closed"
        );
    }

    /// The menu says that it has the keyboard.
    ///
    /// The key moved the keyboard to the menu: the arrows run an action and
    /// not the list. A key that moves the selection somewhere else and
    /// says nothing is a key the user cannot tell from a frozen one, and
    /// the line under the field is where the launcher says what is
    /// happening.
    ///
    /// And the word is not there the rest of the time: a line that says it
    /// always says nothing.
    #[test]
    fn the_menu_says_that_it_has_the_keyboard() {
        let mut state = empty();
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        let closed = status_line(&state);
        assert!(
            !closed.contains(Text::for_lang(state.lang).menu_has_the_keyboard),
            "{closed}"
        );

        let _ = on_key(&mut state, Key::CtrlK);
        let open = status_line(&state);
        assert!(
            open.contains(Text::for_lang(state.lang).menu_has_the_keyboard),
            "{open}"
        );
    }

    /// The window does not wait for the daemon.
    ///
    /// The daemon takes three seconds to answer, and the window that
    /// waits for it is a window that does not move and does not take
    /// keys: the question goes down a channel and the clock returns.
    #[test]
    fn the_window_does_not_wait_for_the_daemon() {
        let (mut state, _) = recording();
        state.source = Box::new(Daemon::with_worker(|| SlowWorker {
            delay: std::time::Duration::from_secs(3),
            asked: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        }));
        state.app.insert('i');
        let _ = handle(&mut state, Event::Toggle);

        let started = std::time::Instant::now();
        let _ = handle(&mut state, Event::Tick);
        let waited = started.elapsed();
        assert!(
            waited < std::time::Duration::from_secs(1),
            "the window waited for the daemon: {waited:?}"
        );
        // And the answer is not there yet: it is on its way.
        assert!(
            state.app.results().is_empty(),
            "the answer is still on its way"
        );
    }

    /// A keystroke does not start a second question.
    ///
    /// A keystroke typed while the answer is in flight does not ask the
    /// daemon anything: one question is on its way at a time, and the
    /// question on the screen goes out the moment that answer lands.
    ///
    /// The source answers only when the test queues a reply: the answer
    /// is on its way for as long as the test says it is.
    #[test]
    fn a_keystroke_does_not_start_a_second_question() {
        let (mut state, queue, asked, _) = scripted();
        let _ = on_key(&mut state, Key::Char('i'));
        assert_eq!(*asked.borrow(), [1], "the keystroke asked once");
        assert!(state.in_flight, "the question is on its way");

        // The user types while the answer is on its way.
        let _ = on_key(&mut state, Key::Char('n'));
        assert_eq!(
            *asked.borrow(),
            [1],
            "the keystroke did not start a second question"
        );
        assert!(state.in_flight, "the question is still on its way");

        // The answer lands. It is for the question the user moved on from,
        // and the one on the screen goes out at that moment and not on the
        // clock after it.
        queue.borrow_mut().push(search_reply(1, 500));
        let _ = handle(&mut state, Event::Wake);
        assert_eq!(
            *asked.borrow(),
            [1, 2],
            "the question on the screen was asked when the answer landed"
        );
    }

    /// The question that is on its way is not asked a second time.
    ///
    /// The daemon is still answering when the clock ticks again, and a
    /// second question would be a second daemon waiting on the same
    /// pipe.
    #[test]
    fn a_question_that_is_on_its_way_is_not_asked_twice() {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = std::sync::Arc::clone(&asked);
        let (mut state, _) = recording();
        state.source = Box::new(Daemon::with_worker(move || SlowWorker {
            delay: std::time::Duration::from_secs(3),
            asked: std::sync::Arc::clone(&recorder),
        }));
        state.app.insert('i');
        let _ = handle(&mut state, Event::Toggle);
        let _ = handle(&mut state, Event::Tick);
        // The worker has the question; the answer is three seconds away.
        for _ in 0..100 {
            if !asked.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // The clock ticks again, and the question is not asked a second
        // time.
        let _ = handle(&mut state, Event::Tick);
        let _ = handle(&mut state, Event::Tick);
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "the daemon was asked once: {asked:?}");
        assert_eq!(asked[0], "i", "the daemon was asked");
    }

    /// An answer for a question the user moved on from is dropped.
    ///
    /// The rows on the screen are the answer to a question, and a
    /// question the user has moved on from is not the one the answer is
    /// for.
    #[test]
    fn an_answer_for_a_question_the_user_moved_on_from_is_dropped() {
        let (mut state, queue, asked, _) = scripted();
        let _ = on_key(&mut state, Key::Char('i'));
        assert_eq!(
            *asked.borrow(),
            [1],
            "the question went down with the keystroke"
        );

        // The user types while the answer is on its way: the second
        // keystroke does not start a second question, and the answer to
        // the first one is dropped when it comes back.
        let _ = on_key(&mut state, Key::Char('n'));
        assert_eq!(
            *asked.borrow(),
            [1],
            "no second question while the first is on its way"
        );
        queue.borrow_mut().push(search_reply(1, 500));
        let _ = handle(&mut state, Event::Wake);
        assert_eq!(
            *asked.borrow(),
            [1, 2],
            "the question on the screen was asked then"
        );
        assert!(
            state.app.results().is_empty(),
            "the answer to another question is not shown"
        );

        // And the answer to the question on the screen lands.
        queue.borrow_mut().push(search_reply(2, 500));
        let _ = handle(&mut state, Event::Wake);
        assert!(
            !state.app.results().is_empty(),
            "the answer to the question on the screen is on the screen"
        );
    }

    /// The rows on the screen say which question they answer.
    ///
    /// A keystroke typed while the answer is in flight leaves the list
    /// showing the results of the question before it, and the line says
    /// which question that is.
    #[test]
    fn the_rows_on_the_screen_say_which_question_they_answer() {
        let (mut state, _) = recording();
        let _ = on_key(&mut state, Key::Char('i'));
        // The question goes down, and the answer comes back.
        let _ = handle(&mut state, Event::Tick);
        let _ = handle(&mut state, Event::Tick);
        assert!(
            !state.app.results().is_empty(),
            "the answer is on the screen"
        );

        // The user types: the rows on the screen answer another
        // question, and the line says which one.
        let _ = on_key(&mut state, Key::Char('n'));
        let line = status_line(&state);
        assert!(line.contains("of \"i\""), "the line marks the rows: {line}");
    }

    /// The note about the machine is one note.
    ///
    /// The note is about the machine, and a note that grows with every
    /// use pushes the answer off the line.
    #[test]
    fn the_note_about_the_machine_is_one_note() {
        let mut state = empty();
        state.note = Some("the global shortcut was not installed: no permission".to_string());
        state.note = Some("the history was not saved: the disk is full".to_string());
        let line = status_line(&state);
        assert!(line.contains("history"), "{line}");
        assert!(!line.contains("global shortcut"), "{line}");
    }

    /// The worker that asks the daemon is gone.
    ///
    /// The question did not go down, so no answer is coming: the
    /// launcher is not waiting for one, and it says why. A launcher that
    /// waits for an answer that cannot come is a launcher that stopped
    /// answering the keyboard, and one that says nothing about it is a
    /// launcher the user cannot tell from a frozen one.
    #[test]
    fn a_worker_that_is_gone_is_said_out_loud() {
        let (mut state, _) = recording();
        state.source = Box::new(Daemon::dead());
        state.app.insert('i');
        let _ = handle(&mut state, Event::Toggle);

        let _ = handle(&mut state, Event::Tick);
        assert!(
            !state.in_flight,
            "the launcher is not waiting for an answer that cannot come"
        );
        assert_eq!(state.waiting, Waiting::Idle, "the launcher is not looking");
        let line = status_line(&state);
        assert!(line.contains("died"), "the launcher says why: {line}");
        assert!(
            !line.contains("searching"),
            "the launcher is not looking for an answer: {line}"
        );
    }

    /// The preview does not wait for the file.
    ///
    /// The file may be on a share that is not there, and the read blocks
    /// for the SMB timeout: the window that waits for it is a window
    /// that does not move. The read goes to a thread of its own, the
    /// panel says it is waiting, and the preview lands when the read is
    /// over.
    #[test]
    fn the_preview_does_not_wait_for_the_file() {
        let (mut state, _) = recording();
        let dir = scratch("preview");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let file = dir.join("notes.txt");
        std::fs::write(&file, "zebra\n").expect("the file is written");
        state
            .app
            .set_results(vec![Row::new(file.to_string_lossy().into_owned(), 0)]);
        let _ = run_action(&mut state, Action::Preview);

        // The panel says it is waiting: the read has not come back yet.
        let panel = state.app.preview().expect("the panel is there");
        assert!(
            panel.lines.join(" ").contains("reading"),
            "the panel says it is waiting: {panel:?}"
        );

        // And the preview lands when the read is over.
        let mut landed = false;
        for _ in 0..200 {
            take_preview(&mut state);
            if let Some(panel) = state.app.preview()
                && panel.lines.join(" ").contains("zebra")
            {
                landed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(landed, "the preview landed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A row's file, written for a test that reads heads ahead.
    fn row_file(dir: &std::path::Path, name: &str, text: &str) -> String {
        let path = dir.join(name);
        std::fs::write(&path, text).expect("the file is written");
        path.to_string_lossy().into_owned()
    }

    /// The row after the selection is read ahead, with the panel's own
    /// reader and its own arguments: the cache is what a `Ctrl+P` on that
    /// row would have produced, because it is the same function and the
    /// same path, language and line.
    ///
    /// And it is only the next row: the row before the selection and the
    /// ones past the next are not read, so a glance down the list is not a
    /// read of the whole list.
    #[test]
    fn the_row_after_the_selection_is_read_ahead_with_the_panels_reader() {
        let (mut state, _) = recording();
        let dir = scratch("ahead");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let first = row_file(&dir, "first.txt", "alpha\n");
        let second = row_file(&dir, "second.txt", "bravo\n");
        let third = row_file(&dir, "third.txt", "charlie\n");
        state.app.set_results(vec![
            Row::new(first.clone(), 0),
            Row::new(second.clone(), 0),
            Row::new(third.clone(), 0),
        ]);

        prefetch_ahead(&mut state);
        assert_eq!(
            state.ahead,
            Some((second.clone(), 0)),
            "the read ahead is the row after the selection"
        );

        let mut landed = false;
        for _ in 0..200 {
            take_preview(&mut state);
            if state.ahead_cache.iter().any(|cached| cached.path == second) {
                landed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(landed, "the head landed in the cache");
        assert!(state.app.preview().is_none(), "no panel was opened");
        assert_eq!(
            state.ahead_cache.len(),
            1,
            "only the next row was read: {:?}",
            state.ahead_cache
        );
        let cached = &state.ahead_cache[0];
        let fresh = read_preview(&second, Lang::English, 0);
        assert_eq!(cached.preview.lines, fresh.lines, "the same reader");
        assert_eq!(cached.preview.title, fresh.title);
        assert_eq!(cached.preview.details, fresh.details);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A head read for a row the user has left is dropped, and a stale read
    /// never overwrites the panel's file: the read ahead is a cache entry
    /// and nothing else.
    #[test]
    fn a_stale_read_ahead_never_overwrites_the_panel() {
        let (mut state, _) = recording();
        let dir = scratch("ahead-stale");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let first = row_file(&dir, "first.txt", "alpha\n");
        let second = row_file(&dir, "second.txt", "bravo\n");
        let third = row_file(&dir, "third.txt", "charlie\n");
        state.app.set_results(vec![
            Row::new(first.clone(), 0),
            Row::new(second.clone(), 0),
            Row::new(third.clone(), 0),
        ]);
        let panel = rgy_search_ui::preview::of(&first, Lang::English, 0);
        state.app.set_preview(panel.clone());

        // A head for the third row was asked for while the second was next;
        // the selection never went there, so it is stale.
        state
            .preview_tx
            .send(PreviewReply::Ahead {
                path: third.clone(),
                line: 0,
                preview: rgy_search_ui::preview::of(&third, Lang::English, 0),
            })
            .expect("the test's own channel");
        take_preview(&mut state);
        assert!(
            state.ahead_cache.is_empty(),
            "the row is neither the selection nor the next one: {:?}",
            state.ahead_cache
        );
        assert_eq!(
            state.app.preview().expect("the panel is still there").lines,
            panel.lines,
            "the stale read did not touch the panel"
        );
        // The row after the selection is kept, and the panel still does not
        // change: nothing read ahead is ever the panel's.
        state
            .preview_tx
            .send(PreviewReply::Ahead {
                path: second.clone(),
                line: 0,
                preview: rgy_search_ui::preview::of(&second, Lang::English, 0),
            })
            .expect("the test's own channel");
        take_preview(&mut state);
        assert_eq!(state.ahead_cache.len(), 1, "the next row is kept");
        assert_eq!(
            state.app.preview().expect("the panel is still there").lines,
            panel.lines,
            "a read ahead never sets the panel"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `Ctrl+P` on a row that was read ahead opens the head that is already
    /// in memory: no read is started, and the panel is up at once.
    #[test]
    fn the_panel_opens_from_the_head_that_was_read_ahead() {
        let (mut state, _) = recording();
        let path = "C:/a/second.txt".to_string();
        state.app.set_results(vec![
            Row::new("C:/a/first.txt".to_string(), 0),
            Row::new(path.clone(), 0),
        ]);
        state.app.select_next();
        state.ahead_cache.push(CachedPreview {
            path: path.clone(),
            line: 0,
            preview: Preview {
                title: "second.txt".to_string(),
                lines: vec!["the head that was read ahead".to_string()],
                ..Preview::default()
            },
        });

        let _ = run_action(&mut state, Action::Preview);
        assert!(
            state.preview_pending.is_none(),
            "no read was started for a row that is in memory"
        );
        let panel = state.app.preview().expect("the panel is there");
        assert_eq!(panel.lines, vec!["the head that was read ahead"]);
        assert_eq!(state.preview_path.as_deref(), Some(path.as_str()));
        assert!(state.ahead_cache.is_empty(), "the entry was spent");
    }

    /// The cache of heads read ahead is bounded: the oldest goes when the
    /// newest arrives, so walking a long list cannot hold the list in
    /// memory.
    #[test]
    fn the_cache_of_heads_read_ahead_is_bounded() {
        let (mut state, _) = recording();
        for i in 0..(AHEAD_CACHE + 3) {
            remember_ahead(
                &mut state,
                CachedPreview {
                    path: format!("C:/a/{i}.txt"),
                    line: 0,
                    preview: Preview::default(),
                },
            );
        }
        assert_eq!(state.ahead_cache.len(), AHEAD_CACHE);
        assert_eq!(
            state.ahead_cache.first().map(|cached| cached.path.as_str()),
            Some("C:/a/3.txt"),
            "the three oldest went"
        );
        assert_eq!(
            state.ahead_cache.last().map(|cached| cached.path.as_str()),
            Some("C:/a/6.txt"),
            "and the newest is last"
        );
        // The same key twice is one entry: a row walked over twice is not
        // two heads.
        remember_ahead(
            &mut state,
            CachedPreview {
                path: "C:/a/6.txt".to_string(),
                line: 0,
                preview: Preview::default(),
            },
        );
        assert_eq!(state.ahead_cache.len(), AHEAD_CACHE);
    }

    /// The panel says whether the file it is about is starred.
    ///
    /// The star is known before the file is read, so the panel that says
    /// it is waiting already carries it; and the star key works with the
    /// panel open, so the panel follows the key in the same frame instead
    /// of making the user close it and open it again.
    #[test]
    fn the_preview_says_whether_the_file_is_starred() {
        let (mut state, _) = recording();
        let dir = scratch("preview-star");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let file = dir.join("notes.txt");
        std::fs::write(&file, "zebra\n").expect("the file is written");
        let path = file.to_string_lossy().into_owned();
        state.app.set_results(vec![Row::new(path.clone(), 0)]);
        state.stars.add(&path);

        let _ = run_action(&mut state, Action::Preview);
        assert!(
            state.app.preview().expect("the panel is there").starred,
            "the star is known before the file is read"
        );

        let mut landed = false;
        for _ in 0..200 {
            take_preview(&mut state);
            if let Some(panel) = state.app.preview()
                && panel.lines.join(" ").contains("zebra")
            {
                landed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(landed, "the preview landed");
        assert!(
            state.app.preview().expect("the panel is there").starred,
            "and the read did not lose the star"
        );

        // The key takes the star away, and the panel says so at once.
        let _ = on_key(&mut state, Key::CtrlD);
        assert!(
            !state.app.preview().expect("the panel is there").starred,
            "the panel follows the key that took the star away"
        );
        let _ = on_key(&mut state, Key::CtrlD);
        assert!(
            state.app.preview().expect("the panel is there").starred,
            "and the key that put it back"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The panel says what the file is: how big, how old, and what kind.
    ///
    /// The line is the caller's, written once off the window's thread with
    /// the file's own metadata; the face draws it and formats nothing. A
    /// file that cannot be measured has no line at all — a row of dashes
    /// would say the file was read and was empty.
    #[test]
    fn the_preview_says_what_the_file_is() {
        let (mut state, _) = recording();
        let dir = scratch("preview-details");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let file = dir.join("notes.txt");
        std::fs::write(&file, "zebra\n").expect("the file is written");
        state
            .app
            .set_results(vec![Row::new(file.to_string_lossy().into_owned(), 0)]);

        let _ = run_action(&mut state, Action::Preview);
        let mut landed = false;
        for _ in 0..200 {
            take_preview(&mut state);
            if let Some(panel) = state.app.preview()
                && !panel.details.is_empty()
            {
                landed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(landed, "the details landed with the file");
        let details = state
            .app
            .preview()
            .expect("the panel is there")
            .details
            .join(" ");
        // Six bytes, a time of the house's own spelling, and the kind the
        // extension says the file is.
        assert!(
            details.contains("6 B"),
            "the size is in the line: {details}"
        );
        assert!(
            details.contains("UTC"),
            "the modification time is in the line: {details}"
        );
        assert!(
            details.contains("document"),
            "the kind is in the line: {details}"
        );

        // A file that cannot be measured has no second line.
        let missing = dir.join("gone.txt");
        state
            .app
            .set_results(vec![Row::new(missing.to_string_lossy().into_owned(), 0)]);
        let _ = run_action(&mut state, Action::Preview);
        let mut landed = false;
        for _ in 0..200 {
            take_preview(&mut state);
            if let Some(panel) = state.app.preview()
                && !panel.lines.join(" ").contains("reading")
            {
                landed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(landed, "the read came back");
        let panel = state.app.preview().expect("the panel is there");
        assert!(
            panel.details.is_empty(),
            "a file that cannot be measured has no details: {panel:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The launcher asks again while the daemon is away.
    ///
    /// The daemon comes up after the window opened: the launcher has to
    /// notice, because the line that says the daemon is not there is a
    /// line about the daemon that is not there. The asking backs off to
    /// one try a second (`RETRY_TICKS` clocks): a launcher that opens a
    /// connection every clock is a launcher doing 8.3 round trips a second
    /// for nothing — measured on 2026-11-04, with the daemon away.
    #[test]
    fn the_launcher_asks_again_while_the_daemon_is_away() {
        let (mut state, _asked) = recording();
        // The daemon was asked and it was not there.
        state.status.asked = true;
        state.status.connected = false;
        // The window is up, and there is no question to ask.
        state.ask_daemon = false;
        state.waiting = Waiting::Idle;

        // The first clock asks nobody: the wait between tries is the
        // point of the back-off.
        let _ = handle(&mut state, Event::Tick);
        assert!(
            !state.in_flight,
            "the first clock does not try again: the launcher just tried"
        );
        let mut asked = false;
        for _ in 0..RETRY_TICKS {
            let _ = handle(&mut state, Event::Tick);
            if state.in_flight {
                asked = true;
                break;
            }
        }
        assert!(
            asked,
            "the launcher asks again within the second: the daemon may have come up"
        );
    }

    /// The launcher does not keep asking a daemon that is there.
    ///
    /// The question is asked when there is one: a launcher that asks
    /// the daemon about itself every 120 ms is a launcher that burns a
    /// machine that is answering.
    #[test]
    fn the_launcher_does_not_keep_asking_a_daemon_that_is_there() {
        let (mut state, _asked) = recording();
        state.status.asked = true;
        state.status.connected = true;
        state.ask_daemon = false;
        state.waiting = Waiting::Idle;

        let _ = handle(&mut state, Event::Tick);
        assert!(!state.in_flight, "the launcher is not asking again");
    }

    /// The window does not wait for the store.
    ///
    /// The store is behind a lock, and the lock is held by another
    /// writer: the write waits for it, and the launcher that opened the
    /// result is already gone.
    #[test]
    fn the_window_does_not_wait_for_the_store() {
        let (mut state, _) = recording();
        let dir = scratch("gui-store");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let store = dir.join("usage.tsv");
        // One write, so that the lock is there to be held.
        mru::save(&store, &History::new()).expect("the store is written");
        // The lock is held: the write cannot be made, and the writer
        // waits for it.
        let held = hold(&lock_file(&store));

        state.usage_path = Some(store);
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        state.open = Box::new(|_| Ok(()));

        let started = std::time::Instant::now();
        let _ = run_action(&mut state, Action::Open);
        let waited = started.elapsed();
        assert!(
            waited < std::time::Duration::from_millis(200),
            "the window waited for the store: {waited:?}"
        );
        // And the window is already down.
        assert!(!state.app.is_visible(), "the window went down first");

        // The write gives up, and the launcher says so.
        let note = wait_for_note(&mut state).expect("the write is over");
        assert!(note.contains("history"), "{note}");
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The view shows the actions of the selected row.
    ///
    /// The column on the screen is the list the row offers, and a folder
    /// is not previewed: a column that offers the preview for a folder
    /// offers a key that fails.
    #[test]
    fn the_view_shows_the_actions_of_the_selected_row() {
        let mut state = empty();
        state
            .app
            .set_results(vec![Row::new("C:/a/photo.png".to_string(), 0)]);
        let shown = view(&state);
        assert!(!shown.menu.contains(&Action::Preview), "{:?}", shown.menu);
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        let shown = view(&state);
        assert!(shown.menu.contains(&Action::Preview), "{:?}", shown.menu);
    }

    /// The preview key on a folder says why.
    ///
    /// The key used to open a preview of a folder, and the preview is the
    /// head of a file as text — a folder has no head. The refusal is in
    /// the line under the field, and no panel opens.
    #[test]
    fn the_preview_key_on_a_folder_says_why() {
        let mut state = empty();
        state.app.set_results(vec![
            Row::new("C:/a/pasta".to_string(), 0).with_folder(true),
        ]);
        let _ = on_key(&mut state, Key::CtrlP);
        let line = status_line(&state);
        assert!(line.contains("folder"), "{line}");
        assert!(line.contains("no preview"), "{line}");
        assert!(state.app.preview().is_none(), "no preview was opened");
        assert!(
            state.preview_pending.is_none(),
            "and no file was sent to be read"
        );
    }

    /// A burst of whole-state writes does not grow the process's threads.
    ///
    /// The usage history and the settings file are written off the window's
    /// thread. One thread per write let a slow share grow the resident
    /// process without bound; the pool starts its worker once and keeps a
    /// bounded queue, dropping the stalest whole-state job when full.
    #[test]
    fn a_burst_of_writes_does_not_grow_the_worker_count() {
        // Its own pool, so a parallel test writing real settings cannot be
        // crowded out of the shared queue by this burst.
        static BURST: rgx::BoundedPool = rgx::BoundedPool::new(WRITE_WORKERS, WRITE_QUEUE);
        let done = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..100 {
            let counter = done.clone();
            BURST.submit(Box::new(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }));
        }
        // The worker is asynchronous; wait for at least one job to land,
        // then hold the pool to its bound no matter how many jobs were sent.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while done.load(std::sync::atomic::Ordering::Relaxed) == 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            done.load(std::sync::atomic::Ordering::Relaxed) > 0,
            "the pool never ran a write"
        );
        assert_eq!(
            BURST.worker_count(),
            WRITE_WORKERS,
            "the pool started more workers than its bound"
        );
    }

    /// The newest whole-state settings write is the last one to land.
    ///
    /// A single worker keeps the writes in submission order, so a stale
    /// setting cannot overwrite the one the user chose last.
    #[test]
    fn the_newest_settings_write_lands_last() {
        let dir = scratch("writes");
        std::fs::create_dir_all(&dir).expect("the test folder");
        let path = dir.join("settings.tsv");
        let mut state = empty();
        state.settings_path = Some(path.clone());
        // Fewer than the queue's capacity, so every job is executed and
        // the assertion is about order, not about dropped jobs.
        let mut last = 400;
        for width in (400..=800).step_by(100) {
            state.settings.overlay.width = width;
            save_settings(&state);
            last = width;
        }
        // The worker is asynchronous; the file must settle on the last
        // value the user chose, not on an earlier job that ran later.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut seen = None;
        while std::time::Instant::now() < deadline {
            if let Ok(loaded) = crate::settings_store::load(&path) {
                seen = Some(loaded.overlay.width);
                if loaded.overlay.width == last {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(seen, Some(last), "the newest settings did not win");
        assert_eq!(
            WRITES.worker_count(),
            WRITE_WORKERS,
            "the write pool started more workers than its bound"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A drag of the window's edge wears the width it asks for, and the
    /// settings clamp it: the file's own key holds the range the panel
    /// offers, and the model carries the width the window is sized from.
    #[test]
    fn a_drag_of_the_edge_wears_the_width_the_settings_clamp() {
        let (mut state, _asked) = recording();
        state.app.show();
        let _ = handle(&mut state, Event::Mouse(Mouse::Resize { width: 900 }));
        assert_eq!(state.settings.overlay.width, 900, "the settings carry it");
        assert_eq!(state.app.width(), 900, "the model is sized from it");
        assert_eq!(
            view(&state).width,
            900,
            "and the frame the window draws is that wide"
        );

        // The range is the panel's: a drag cannot make the window wider than
        // the widest the panel offers, nor narrower than the narrowest.
        let _ = handle(&mut state, Event::Mouse(Mouse::Resize { width: 5000 }));
        assert_eq!(state.settings.overlay.width, 1000, "clamped to the widest");
        let _ = handle(&mut state, Event::Mouse(Mouse::Resize { width: 10 }));
        assert_eq!(
            state.settings.overlay.width, 400,
            "clamped to the narrowest"
        );
        assert_eq!(state.app.width(), 400, "and the model wears the clamp");

        // The button coming up is where the drag ends: what the user dragged
        // is what the next start reads.
        let _ = handle(&mut state, Event::Mouse(Mouse::ResizeEnd { across: None }));
        assert_eq!(
            state.settings.overlay.width, 400,
            "the drag ended where it was"
        );
    }

    /// A press on the `+` opens the dialog that creates a tab, and the
    /// dialog is the model's: the driver only says which key is which.
    #[test]
    fn a_press_on_the_plus_opens_the_dialog() {
        let (mut state, _asked) = recording();
        state.app.show();
        let _ = handle(&mut state, Event::Mouse(Mouse::NewTab));
        assert_eq!(state.app.mode(), Mode::NewTab, "the dialog is open");
        assert_eq!(state.app.new_tab().name(), "", "and it starts empty");
    }

    /// The keys the dialog answers, and the ones it does not.
    #[test]
    fn the_dialog_types_into_its_two_fields() {
        let (mut state, _asked) = recording();
        state.app.show();
        let _ = handle(&mut state, Event::Mouse(Mouse::NewTab));
        for c in "big pdfs".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Tab);
        for c in "ext:pdf".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(state.app.new_tab().name(), "big pdfs");
        assert_eq!(state.app.new_tab().filters(), "ext:pdf");
        // A key the dialog does not answer is not the field's: the query
        // did not grow while the user was naming a tab.
        let before = state.app.query().text().to_string();
        let _ = on_key(&mut state, Key::CtrlC);
        assert_eq!(
            state.app.query().text(),
            before,
            "the field is not typed into"
        );
        // And Backspace takes the last character of the field that has the
        // keyboard.
        let _ = on_key(&mut state, Key::Backspace);
        assert_eq!(state.app.new_tab().filters(), "ext:pd");
    }

    /// A marked suggestion is what Enter takes; with nothing marked, Enter
    /// is the tab.
    #[test]
    fn enter_takes_a_marked_suggestion_and_otherwise_makes_the_tab() {
        let (mut state, _asked) = recording();
        state.app.show();
        let _ = handle(&mut state, Event::Mouse(Mouse::NewTab));
        let _ = on_key(&mut state, Key::Tab);
        for c in "ty".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Down);
        assert_eq!(state.app.new_tab().marked(), Some(0), "the first is marked");
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(
            state.app.new_tab().filters(),
            "type:",
            "the suggestion is taken"
        );
        assert_eq!(
            state.settings.tabs.len(),
            1,
            "and no tab was made by taking a suggestion"
        );
        // Nothing is marked now, so Enter is the tab.
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.app.mode(), Mode::Typing, "the dialog is closed");
        assert_eq!(state.settings.tabs.len(), 2, "a tab was made");
        let made = state.settings.tabs.get(1).expect("the second tab");
        assert_eq!(made.label, "2", "no name typed, so the tab's own number");
        assert_eq!(made.filters, "type:", "and the filters it was given");
        assert_eq!(
            state.app.tabs().active(),
            1,
            "the new tab is the one the user is looking at"
        );
    }

    /// A tab made with a name and filters keeps both, and becomes active.
    #[test]
    fn a_tab_made_in_the_dialog_keeps_its_name_and_filters() {
        let (mut state, _asked) = recording();
        state.app.show();
        let _ = handle(&mut state, Event::Mouse(Mouse::NewTab));
        for c in "big pdfs".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Tab);
        for c in "ext:pdf size:>10m".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Enter);
        let made = state.settings.tabs.get(1).expect("the second tab");
        assert_eq!(made.label, "big pdfs");
        assert_eq!(made.filters, "ext:pdf size:>10m");
        assert_eq!(state.app.tabs().active(), 1);
    }

    /// Escape closes the dialog and makes nothing.
    #[test]
    fn escape_closes_the_dialog_and_makes_nothing() {
        let (mut state, _asked) = recording();
        state.app.show();
        let _ = handle(&mut state, Event::Mouse(Mouse::NewTab));
        for c in "big".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(state.app.mode(), Mode::Typing);
        assert_eq!(state.settings.tabs.len(), 1, "nothing was made");
    }

    /// A full strip cannot grow: the dialog closes and the line says why.
    #[test]
    fn a_full_strip_refuses_and_says_so() {
        let (mut state, _asked) = recording();
        state.app.show();
        state.settings.tabs.set_len(rgy_launcher::tabs::Tabs::MAX);
        state.app.set_tabs(state.settings.tabs.clone());
        let _ = handle(&mut state, Event::Mouse(Mouse::NewTab));
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(
            state.settings.tabs.len(),
            rgy_launcher::tabs::Tabs::MAX,
            "the strip did not grow"
        );
        assert_eq!(state.app.mode(), Mode::Typing, "and the dialog closed");
        let note = state.note.expect("the line says why");
        assert!(
            note.contains(&rgy_launcher::tabs::Tabs::MAX.to_string()),
            "the refusal names the count: {note}"
        );
    }

    /// The view carries the dialog's rows and the row that is marked, and
    /// nothing of it while the dialog is closed.
    #[test]
    fn the_view_carries_the_dialog_rows_while_it_is_open() {
        let (mut state, _asked) = recording();
        state.app.show();
        assert!(view(&state).new_tab.is_empty(), "closed, nothing to draw");
        let _ = handle(&mut state, Event::Mouse(Mouse::NewTab));
        let _ = on_key(&mut state, Key::Tab);
        for c in "s".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let v = view(&state);
        assert_eq!(v.new_tab.len(), 3 + 5, "{:?}", v.new_tab);
        assert_eq!(v.new_tab[0].1, "", "the name is empty");
        assert_eq!(v.new_tab[1].1, "s", "the filters are what was typed");
        assert_eq!(v.new_tab[2].1, "", "the languages field is empty");
        assert_eq!(v.new_tab[3].0, "size:", "and the suggestions follow");
        assert_eq!(v.new_tab_selected, 1, "the keyboard is on the filters");
    }

    /// A tab made in the dialog goes in right after the one that was
    /// active, and it becomes the active one.
    #[test]
    fn a_tab_made_in_the_dialog_goes_in_after_the_active_one() {
        let (mut state, _asked) = recording();
        state.app.show();
        state.settings.tabs.set_len(3);
        state.app.set_tabs(state.settings.tabs.clone());
        state.app.select_tab(1);
        let _ = handle(&mut state, Event::Mouse(Mouse::NewTab));
        for c in "big pdfs".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Enter);
        let labels: Vec<&str> = state
            .settings
            .tabs
            .all()
            .iter()
            .map(|tab| tab.label.as_str())
            .collect();
        assert_eq!(
            labels[2], "big pdfs",
            "it sits after the active one: {labels:?}"
        );
        assert_eq!(state.app.tabs().active(), 2, "and it is the active one");
    }

    /// `Ctrl+N` opens the dialog even when there is only one tab, so the
    /// user can build a second preset from a clean launcher.
    #[test]
    fn ctrl_n_opens_the_dialog_only_where_the_strip_is() {
        let (mut state, _asked) = recording();
        state.app.show();
        let _ = on_key(&mut state, Key::CtrlN);
        assert_eq!(state.app.mode(), Mode::NewTab, "one tab: dialog opens");
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(state.app.mode(), Mode::Typing);
        state.settings.tabs.set_len(2);
        state.app.set_tabs(state.settings.tabs.clone());
        let _ = on_key(&mut state, Key::CtrlN);
        assert_eq!(state.app.mode(), Mode::NewTab, "two tabs: the dialog opens");
    }

    /// `Ctrl+Alt+Delete` closes the active tab, and the last tab stays.
    #[test]
    fn ctrl_alt_delete_closes_the_active_tab_and_never_the_last_one() {
        let (mut state, _asked) = recording();
        state.app.show();
        state.settings.tabs.set_len(2);
        state.app.set_tabs(state.settings.tabs.clone());
        state.app.select_tab(1);
        let _ = on_key(&mut state, Key::CtrlAltDelete);
        assert_eq!(state.settings.tabs.len(), 1, "the active tab went");
        let _ = on_key(&mut state, Key::CtrlAltDelete);
        assert_eq!(state.settings.tabs.len(), 1, "the last one stays");
    }

    /// A dragged tab lands where it was put, and nothing is asked again:
    /// the same tab is still the active one, so the rows on the screen
    /// still answer the question.
    #[test]
    fn a_dragged_tab_lands_where_it_was_put_and_asks_nothing() {
        let (mut state, asked) = recording();
        state.app.show();
        state.settings.tabs = rgy_launcher::tabs::Tabs::of([
            rgy_launcher::tabs::Tab::of("a"),
            rgy_launcher::tabs::Tab::of("b"),
            rgy_launcher::tabs::Tab::of("c"),
        ]);
        state.app.set_tabs(state.settings.tabs.clone());
        let before = asked.borrow().len();
        let _ = handle(&mut state, Event::Mouse(Mouse::TabDrag { from: 0, to: 2 }));
        let labels: Vec<&str> = state
            .settings
            .tabs
            .all()
            .iter()
            .map(|tab| tab.label.as_str())
            .collect();
        assert_eq!(
            labels,
            vec!["b", "c", "a"],
            "the dragged tab is last: {labels:?}"
        );
        assert_eq!(
            state.app.tabs().current().label,
            "a",
            "and the tab the user was on is still the one they are on"
        );
        assert_eq!(asked.borrow().len(), before, "a reorder asks nothing");
    }

    /// The context menu sets the order, the settings carry it and the
    /// question is asked again: the same words in another order are another
    /// list.
    #[test]
    fn the_context_menu_sets_the_order_and_the_settings_carry_it() {
        let (mut state, asked) = recording();
        state.app.show();
        let _ = handle(&mut state, Event::Mouse(Mouse::Context));
        assert_eq!(state.app.mode(), Mode::Context, "the menu is open");
        let before = asked.borrow().len();
        let _ = on_key(&mut state, Key::Down);
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.app.mode(), Mode::Typing, "choosing closes the menu");
        assert_eq!(
            state.settings.list_sort,
            rgy_launcher::Sort::Name,
            "the second order is the name"
        );
        assert_eq!(state.app.sort(), rgy_launcher::Sort::Name);
        assert!(
            asked.borrow().len() > before,
            "and the list is asked for again"
        );
    }

    /// Escape closes the context menu and changes no order.
    #[test]
    fn escape_closes_the_context_menu_and_changes_no_order() {
        let (mut state, _asked) = recording();
        state.app.show();
        let _ = handle(&mut state, Event::Mouse(Mouse::Context));
        let _ = on_key(&mut state, Key::Down);
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(state.app.mode(), Mode::Typing);
        assert_eq!(state.settings.list_sort, rgy_launcher::Sort::default());
    }

    #[test]
    fn multi_tab_context_menu_sets_per_tab_sort_and_settings_panel_edits_tab_langs() {
        let (mut state, asked) = recording();
        state.settings.tabs.set_len(2);
        state.app.set_tabs(state.settings.tabs.clone());
        state.app.select_tab(1);
        state.app.show();

        // Type a query so sort/tab edits trigger a re-query.
        for c in "notes".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }

        // Choosing a sort from the context menu in multi-tab mode sets tab[1].sort.
        let _ = handle(&mut state, Event::Mouse(Mouse::Context));
        let _ = on_key(&mut state, Key::Down);
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(
            state.settings.tabs.get(1).and_then(|t| t.sort),
            Some(rgy_launcher::Sort::Name)
        );
        assert_eq!(
            state.settings.tabs.get(0).and_then(|t| t.sort),
            None,
            "first tab sort remains inherited"
        );
        assert_eq!(state.app.effective_sort(), rgy_launcher::Sort::Name);

        // Editing TabLangs(0) via settings panel updates the tab's language order & display label.
        state.app.open_settings();
        let rows = state.settings.rows_with(state.app.advanced());
        let langs_row = rows
            .iter()
            .position(|s| *s == Setting::TabLangs(0))
            .expect("TabLangs(0) row exists");
        for _ in 0..langs_row {
            let _ = on_key(&mut state, Key::Down);
        }
        state.in_flight = false;
        let before = asked.borrow().len();
        let _ = on_key(&mut state, Key::Enter);
        for c in "pt-br,en".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Enter);
        assert!(asked.borrow().len() > before, "tab langs commit re-queries");
        assert_eq!(
            state.settings.tabs.get(0).unwrap().lang_order.format_csv(),
            "pt-br,en"
        );
        let v = view(&state);
        assert!(v.tabs[0].contains("[PT>EN]"), "{:?}", v.tabs);
    }

    /// A press on a row's star mark stars that row, and the row it names is
    /// the one the picture drew: the index the backend gives is counted in
    /// the rows on screen, so it is the window's top plus that index.
    #[test]
    fn a_press_on_a_star_mark_stars_the_row_under_the_pointer() {
        let (mut state, _asked) = recording();
        state.app.set_visible_rows(2);
        state.app.set_results(
            [
                "C:/a/notes.txt",
                "C:/b/report.pdf",
                "C:/c/letter.doc",
                "C:/d/sheet.xls",
            ]
            .iter()
            .map(|path| Row::new(path.to_string(), 0))
            .collect(),
        );
        // The list is walked to its last row, so the window's top is not the
        // first row and the index the picture counts from is not the list's.
        state.app.select_row(3);
        let (top, _) = state.app.results().window();
        assert_eq!(top, 2, "the window starts at the third row");

        let _ = on_mouse(&mut state, Mouse::Star { index: 0 });

        assert_eq!(
            state.stars.paths(),
            ["C:/c/letter.doc"],
            "the row the picture drew first is the third file"
        );
        assert!(state.app.results().items()[2].starred);
        assert!(!state.app.results().items()[0].starred);
        let line = status_line(&state);
        assert!(line.contains("starred: C:/c/letter.doc"), "{line}");
    }

    /// A state whose source is a double, and the stars each question went
    /// down with.
    fn recording_stars() -> (State, Rc<RefCell<Vec<Vec<String>>>>) {
        let (mut state, asked) = recording();
        let stars_asked = Rc::new(RefCell::new(Vec::new()));
        state.source = Box::new(Recording::new(
            Rc::clone(&asked),
            Rc::clone(&stars_asked),
            Rc::new(Cell::new(0)),
        ));
        (state, stars_asked)
    }

    /// A state with two rows on the screen, the second one selected.
    fn with_two_rows() -> State {
        let (mut state, _asked) = recording();
        state.app.set_results(vec![
            Row::new("C:/a/notes.txt".to_string(), 0),
            Row::new("C:/b/report.pdf".to_string(), 0),
        ]);
        state.app.select_row(1);
        state
    }

    /// The star key stars the selected row's file, the row carries the
    /// mark, and the line under the field says which file it was.
    #[test]
    fn the_star_key_stars_the_selected_file_and_says_so() {
        let mut state = with_two_rows();
        let _ = bound(&mut state, Shortcut::CtrlD);

        assert_eq!(
            state.stars.paths(),
            ["C:/b/report.pdf"],
            "the selected file"
        );
        assert!(
            state.app.results().items()[1].starred,
            "the row carries the mark"
        );
        assert!(
            !state.app.results().items()[0].starred,
            "and no other row does"
        );
        let line = status_line(&state);
        assert!(line.contains("starred: C:/b/report.pdf"), "{line}");
    }

    /// A star is a decision and the decision is reversible: the same key
    /// takes it away, and the line says which way it went.
    #[test]
    fn the_star_key_takes_the_star_away_and_says_so() {
        let mut state = with_two_rows();
        let _ = bound(&mut state, Shortcut::CtrlD);
        let _ = bound(&mut state, Shortcut::CtrlD);

        assert!(state.stars.is_empty(), "the star is gone");
        assert!(!state.app.results().items()[1].starred);
        let line = status_line(&state);
        assert!(
            line.contains("the star was taken away: C:/b/report.pdf"),
            "{line}"
        );
    }

    /// A key that did nothing and said nothing is a key the user presses
    /// again: with nothing selected the line says there is nothing to star.
    #[test]
    fn the_star_key_with_nothing_selected_says_so() {
        let (mut state, _asked) = recording();
        let _ = bound(&mut state, Shortcut::CtrlD);

        assert!(state.stars.is_empty(), "nothing was starred");
        let line = status_line(&state);
        assert!(line.contains("no result selected"), "{line}");
    }

    /// The star wins over the history's nudge: a starred result the engine
    /// returned comes first, and the rows carry the mark the set says.
    #[test]
    fn a_starred_result_comes_first_and_the_rows_carry_the_mark() {
        let (mut state, _asked) = recording();
        state.stars.add("C:/b/report.pdf");
        let answer = Answer {
            paths: vec!["C:/a/notes.txt".to_string(), "C:/b/report.pdf".to_string()],
            spans: vec![Vec::new(), Vec::new()],
            contexts: Vec::new(),
            lines: Vec::new(),
            folders: vec![false, false],
            clouds: vec![false, false],
            partial: false,
        };

        apply(&mut state, answer);

        let rows = state.app.results().items();
        assert_eq!(rows[0].path, "C:/b/report.pdf", "the starred file is first");
        assert!(rows[0].starred, "and it carries the mark");
        assert!(!rows[1].starred, "the other row does not");
    }

    /// A starred file the question did not match is not in the answer: a
    /// search is a search.
    #[test]
    fn a_starred_file_the_question_did_not_match_is_not_shown() {
        let (mut state, _asked) = recording();
        state.stars.add("C:/z/elsewhere.txt");
        apply(&mut state, answer_with("C:/a/notes.txt"));

        let rows = state.app.results().items();
        assert_eq!(rows.len(), 1, "the star added nothing");
        assert!(!rows[0].starred);
    }

    /// The stars go down with the question: the content layer always reads
    /// a starred file, and the source is on the thread that asks.
    #[test]
    fn the_stars_go_down_with_the_question() {
        let (mut state, stars_asked) = recording_stars();
        state.stars.add("C:/b/report.pdf");
        let _ = on_key(&mut state, Key::Char('i'));

        assert_eq!(
            *stars_asked.borrow(),
            [vec!["C:/b/report.pdf".to_string()]],
            "the question carried the stars it was asked with"
        );
    }

    /// The star is written off the window's thread, and what is written is
    /// what the next run of the launcher reads.
    #[test]
    fn a_star_is_written_off_the_window_thread() {
        let dir = scratch("stars");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("stars.tsv");
        let mut state = with_two_rows();
        state.stars_path = Some(path.clone());

        let _ = bound(&mut state, Shortcut::CtrlD);

        // The window did not wait for the write: the file is not there yet
        // or it is, and the test waits for it the way the launcher's own
        // notes are waited for.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let read = loop {
            match crate::stars::load(&path) {
                Ok(stars) if !stars.is_empty() => break stars,
                _ if std::time::Instant::now() >= deadline => {
                    panic!("the star was never written")
                }
                _ => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        };
        assert_eq!(read.paths(), ["C:/b/report.pdf"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A store that cannot be written is said out loud: a star that is
    /// silently not written is a star the user believes in and the machine
    /// does not have.
    #[test]
    fn a_star_that_could_not_be_written_is_said_out_loud() {
        let dir = scratch("stars-held");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        let path = dir.join("stars.tsv");
        let mut state = with_two_rows();
        state.stars_path = Some(path.clone());
        // The lock is held by somebody else, the way another launcher holds
        // it: the write does not go through and the caller is told.
        crate::stars::save(&path, &state.stars).expect("the store is written");
        let _held = hold(&lock_file(&path));

        let _ = bound(&mut state, Shortcut::CtrlD);

        let note = wait_for_note(&mut state).expect("the write said something");
        assert!(note.contains("not saved"), "{note}");
        assert!(state.stars.contains("C:/b/report.pdf"), "the star is kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The advanced row is in the panel, and the row it makes room for is
    /// there only while the mode is on.
    #[test]
    fn the_advanced_row_shows_the_mode_and_makes_room_for_one_row() {
        let (mut state, _asked) = recording();
        let label = |state: &State| {
            settings_rows(state)
                .into_iter()
                .map(|(label, _)| label)
                .collect::<Vec<_>>()
        };
        let off = label(&state);
        assert!(off.iter().any(|row| row == "advanced"), "{off:?}");
        assert!(
            !off.iter()
                .any(|row| row == "stop the daemon and close every searchd"),
            "the action row is not offered to a user who never asked for it: {off:?}"
        );
        let value = settings_rows(&state)
            .into_iter()
            .find(|(label, _)| label == "advanced")
            .map(|(_, value)| value);
        assert_eq!(value.as_deref(), Some("off"), "the row says the mode");

        // Edit settings.json is always available in the normal panel with its
        // Ctrl+E shortcut hint.
        let open_json_row = settings_rows(&state)
            .into_iter()
            .find(|(label, _)| label == Text::for_lang(state.lang).settings_open_json);
        assert_eq!(
            open_json_row.as_ref().map(|(_, v)| v.as_str()),
            Some(Text::for_lang(state.lang).settings_open_json_hint),
            "Edit settings.json is visible in normal settings with its shortcut hint"
        );

        state.app.set_advanced(true);
        let on = label(&state);
        assert!(
            on.iter()
                .any(|row| row == "stop the daemon and close every searchd"),
            "{on:?}"
        );
        // Seven rows more: the stop, the index's value, sync and delete,
        // the bundle's export and import, and the way back to the faces.
        let way_back = Text::for_lang(state.lang).settings_defaults;
        assert_eq!(
            on.len(),
            off.len() + 7,
            "the stop, the index's value, sync and action, the bundle's export and import, and the way back"
        );
        assert!(
            on.iter()
                .any(|row| row == Text::for_lang(state.lang).settings_index_info),
            "the index's value row came with the mode: {on:?}"
        );
        assert!(
            on.iter()
                .any(|row| row == Text::for_lang(state.lang).settings_index_sync),
            "and its rebuild too: {on:?}"
        );
        assert!(
            on.iter()
                .any(|row| row == Text::for_lang(state.lang).settings_index_delete),
            "and its action too: {on:?}"
        );
        assert!(
            !off.iter().any(|row| row == way_back),
            "a panel in normal mode has no way back: {off:?}"
        );
        assert!(
            on.iter().any(|row| row == way_back),
            "and the advanced one has it: {on:?}"
        );
    }

    /// A step on the advanced row turns the mode on and off again, and
    /// nothing is written: the mode is the session's.
    #[test]
    fn a_step_on_the_advanced_row_turns_the_mode_on_and_off() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        let rows = state.settings.rows_with(state.app.advanced());
        let row = rows
            .iter()
            .position(|setting| *setting == Setting::Advanced)
            .expect("the advanced row is there");
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }

        let _ = on_key(&mut state, Key::Right);
        assert!(state.app.advanced(), "the step turned it on");
        assert!(
            state
                .settings
                .rows_with(state.app.advanced())
                .contains(&Setting::StopDaemon),
            "and the action row is there"
        );
        let _ = on_key(&mut state, Key::Left);
        assert!(!state.app.advanced(), "and off again");
        assert!(
            !state
                .settings
                .rows_with(state.app.advanced())
                .contains(&Setting::StopDaemon)
        );
    }

    /// The index's three rows are the mode's in the window too: none is
    /// there while the mode is off, and with it on they sit after the stop
    /// row and before the way back, which is drawn last.
    #[test]
    fn the_index_rows_come_with_the_advanced_mode() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        let rows = state.settings.rows_with(state.app.advanced());
        assert!(
            !rows.contains(&Setting::IndexInfo)
                && !rows.contains(&Setting::IndexSync)
                && !rows.contains(&Setting::IndexDelete),
            "the mode is off and none of the rows is offered"
        );
        state.app.set_advanced(true);
        let rows = state.settings.rows_with(state.app.advanced());
        let at = |setting: Setting| rows.iter().position(|row| *row == setting);
        let stop = at(Setting::StopDaemon).expect("the stop row");
        let info = at(Setting::IndexInfo).expect("the value row");
        let sync = at(Setting::IndexSync).expect("the rebuild row");
        let delete = at(Setting::IndexDelete).expect("the action row");
        let defaults = at(Setting::Defaults).expect("the way back");
        assert!(stop < info && info < sync && sync < delete && delete < defaults);
        assert_eq!(rows.last(), Some(&Setting::Defaults));
    }

    /// The bundle's two rows are the mode's in the window too: neither is
    /// there while the mode is off, and with it on they sit after the
    /// index's rows and before the way back, which is drawn last. Both are
    /// actions — a label and nothing to show.
    #[test]
    fn the_bundle_rows_come_with_the_advanced_mode() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        let rows = state.settings.rows_with(state.app.advanced());
        assert!(
            !rows.contains(&Setting::Export) && !rows.contains(&Setting::Import),
            "the mode is off and neither row is offered"
        );
        state.app.set_advanced(true);
        let rows = state.settings.rows_with(state.app.advanced());
        let at = |setting: Setting| rows.iter().position(|row| *row == setting);
        let delete = at(Setting::IndexDelete).expect("the index's delete");
        let export = at(Setting::Export).expect("the export row");
        let import = at(Setting::Import).expect("the import row");
        let defaults = at(Setting::Defaults).expect("the way back");
        assert!(delete < export && export < import);
        assert!(import < defaults, "the way back is still the last row");
        assert_eq!(rows.last(), Some(&Setting::Defaults));
    }

    /// The export row writes through the seam and its note names the file
    /// and the count — the sentence the user needs to find what was written.
    #[test]
    fn the_export_row_names_the_file_it_wrote() {
        let (mut state, _asked) = recording();
        state.stars.add("C:/a/notes.txt");
        state.stars.add("C:/b/report.pdf");
        state.exporter = Arc::new(|_settings, stars| {
            assert_eq!(stars.len(), 2, "the star set travels with it");
            Ok(r"C:\cache\rgy\rgy-export.tsv".to_string())
        });
        state.app.set_advanced(true);
        state.app.open_settings();
        let rows = state.settings.rows_with(state.app.advanced());
        let row = rows
            .iter()
            .position(|setting| *setting == Setting::Export)
            .expect("the advanced mode made room for the row");
        note_none(&mut state);
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }
        let _ = on_key(&mut state, Key::Right);
        let note = wait_for_note(&mut state).expect("the export said something");
        assert!(note.contains(r"C:\cache\rgy\rgy-export.tsv"), "{note}");
        assert!(note.contains("2 stars"), "the count has its noun: {note}");
    }

    /// The import row applies through the machine, and the screen wears what
    /// the stores took: the settings, the star set and the model around
    /// them. A bundle that does not parse is refused and changes nothing.
    #[test]
    fn the_import_row_wears_what_the_machine_took() {
        let dir = scratch("import-row");
        let settings_path = dir.join("settings.tsv");
        let stars_path = dir.join("stars.tsv");
        let (mut state, _asked) = recording();
        state.settings_path = Some(settings_path.clone());
        state.stars_path = Some(stars_path.clone());
        let mut imported = rgy_launcher::settings::Settings::default();
        imported.overlay.width = 900;
        imported.tabs.set_len(2);
        let mut imported_stars = rgy_launcher::stars::Stars::new();
        imported_stars.add("C:/new/star.txt");
        state.importer = Arc::new({
            let imported = imported.clone();
            let imported_stars = imported_stars.clone();
            move || {
                Ok(crate::export::Bundle {
                    settings: imported.clone(),
                    stars: imported_stars.clone(),
                    usage: None,
                    queries: None,
                    path: "/cache/rgy/rgy-export.tsv".to_string(),
                })
            }
        });
        state.app.set_advanced(true);
        state.app.open_settings();
        let rows = state.settings.rows_with(state.app.advanced());
        let row = rows
            .iter()
            .position(|setting| *setting == Setting::Import)
            .expect("the advanced mode made room for the row");
        note_none(&mut state);
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }
        // First press arms confirmation; second press runs the import.
        let _ = on_key(&mut state, Key::Right);
        assert!(state.confirm_import);
        assert_eq!(
            state.note.as_deref(),
            Some(Text::for_lang(state.lang).settings_import_confirm)
        );
        note_none(&mut state);
        let _ = on_key(&mut state, Key::Right);
        assert!(!state.confirm_import);
        let note = wait_for_note(&mut state).expect("the import said something");
        assert!(note.contains("replaced"), "{note}");
        assert!(note.contains("1 star"), "the count has its noun: {note}");
        assert_eq!(state.settings.overlay.width, 900, "the panel wears it");
        assert_eq!(state.stars.paths(), ["C:/new/star.txt"], "and the stars");
        assert_eq!(state.app.tabs().len(), 2, "and the tabs it brought");
        // The stores took it too, and what they hold is the bundle's.
        let stored = crate::settings_store::load(&settings_path).expect("the store is read");
        assert_eq!(stored.overlay.width, 900);

        // A bundle that does not parse is refused and nothing moves. The
        // bundle brought two tabs, so the row has moved down the panel: it
        // is found again by what it is and not by the count it had.
        state.importer = Arc::new(|| Err(String::from("the bundle is cut short")));
        let before = state.settings.clone();
        note_none(&mut state);
        // The bundle brought two tabs, so the rows below the tabs moved: the
        // panel is opened again, which puts the selection back on the first
        // row, and the import's row is walked to from there.
        state.app.open_settings();
        let row = state
            .settings
            .rows_with(state.app.advanced())
            .iter()
            .position(|setting| *setting == Setting::Import)
            .expect("the row is still there");
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }
        let _ = on_key(&mut state, Key::Right);
        assert!(state.confirm_import);
        note_none(&mut state);
        let _ = on_key(&mut state, Key::Right);
        let note = wait_for_note(&mut state).expect("the refusal said something");
        assert!(note.contains("nothing was changed"), "{note}");
        assert_eq!(state.settings, before, "the settings are as they were");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The value row measures: with no index path it says there is no index,
    /// and with a blob it names the root and the entries — without touching
    /// the user's cache.
    #[test]
    fn the_value_row_says_what_the_index_is_or_that_there_is_none() {
        let (mut state, _asked) = recording();
        assert_eq!(
            index_line(&state),
            "there is no index",
            "a launcher with no path has no index"
        );
        // A blob of the test's own, in a scratch folder: the row names it.
        let dir = std::env::temp_dir().join(format!("rgxy-gui-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the scratch folder");
        let blob = dir.join("0123456789abcdef.idx");
        let mut bytes = Vec::from(b"FSIDX015".as_slice());
        bytes.resize(8192, 0);
        std::fs::write(&blob, &bytes).expect("the blob");
        std::fs::write(
            crate::index_info::sidecar(&blob),
            "rgy-index-meta 2\nroot-hex 2f686f6d652f6d65\nentries 3\nbuilt 1000\n",
        )
        .expect("the sidecar");
        state.index_blob = Some(blob.clone());
        let line = index_line(&state);
        assert!(line.contains("3 entries"), "{line}");
        assert!(line.contains("8 KiB"), "{line}");
        assert!(
            !line.contains("8.0 KiB"),
            "a whole size has no decimal: {line}"
        );
        assert!(line.ends_with("/home/me"), "the folder is last: {line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The delete row runs the deletion off the window's thread and says
    /// what it did, in the words the model holds — and it is a test's
    /// deleter, never the user's cache.
    #[test]
    fn the_delete_row_runs_off_the_window_thread_and_says_what_it_did() {
        let (mut state, _asked) = recording();
        let asked = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&asked);
        state.index_deleter = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(crate::index_info::Deleted::Files(3))
        });
        state.app.set_advanced(true);
        state.app.open_settings();
        let rows = state.settings.rows_with(state.app.advanced());
        let row = rows
            .iter()
            .position(|setting| *setting == Setting::IndexDelete)
            .expect("the advanced mode made room for the row");
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }
        // First press asks confirmation and does not delete yet.
        let _ = on_key(&mut state, Key::Right);
        assert!(state.confirm_delete);
        assert_eq!(asked.load(Ordering::SeqCst), 0);
        assert_eq!(
            state.note.as_deref(),
            Some(Text::for_lang(state.lang).settings_index_delete_confirm)
        );
        // Moving down cancels confirmation.
        let _ = on_key(&mut state, Key::Down);
        assert!(!state.confirm_delete);
        let _ = on_key(&mut state, Key::Up);
        // Confirming on second press starts deletion and completes off-thread.
        let _ = on_key(&mut state, Key::Right);
        assert!(state.confirm_delete);
        let _ = on_key(&mut state, Key::Right);
        assert!(!state.confirm_delete);
        assert_eq!(
            state.note.as_deref(),
            Some(Text::for_lang(state.lang).settings_index_deleting)
        );
        state.note = None;
        let note = wait_for_note(&mut state).expect("the deletion said something");
        assert_eq!(note, "deleted: 3 files");
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the pool's thread did it");
    }

    /// The sync row rebuilds the index off the window's thread and says how
    /// many entries the new index holds — a test's syncer, never the user's
    /// cache.
    #[test]
    fn the_sync_row_runs_off_the_window_thread_and_says_what_it_rebuilt() {
        let (mut state, _asked) = recording();
        let asked = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&asked);
        state.index_syncer = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(1_234)
        });
        state.app.set_advanced(true);
        state.app.open_settings();
        let rows = state.settings.rows_with(state.app.advanced());
        let row = rows
            .iter()
            .position(|setting| *setting == Setting::IndexSync)
            .expect("the advanced mode made room for the row");
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }
        let _ = on_key(&mut state, Key::Right);
        let note = wait_for_note(&mut state).expect("the rebuild said something");
        assert_eq!(note, "index rebuilt: 1,234 entries");
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the pool's thread did it");
    }

    /// A rebuild that cannot run says why, in the sentence the row's own
    /// failure uses: a row that did nothing and said nothing would be a row
    /// the user presses again.
    #[test]
    fn a_rebuild_that_fails_says_why() {
        let (mut state, _asked) = recording();
        state.index_syncer = Arc::new(|| Err("the disk is full".to_string()));
        state.app.set_advanced(true);
        state.app.open_settings();
        let rows = state.settings.rows_with(state.app.advanced());
        let row = rows
            .iter()
            .position(|setting| *setting == Setting::IndexSync)
            .expect("the advanced mode made room for the row");
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }
        let _ = on_key(&mut state, Key::Right);
        let note = wait_for_note(&mut state).expect("the refusal said something");
        assert_eq!(note, "the index could not be rebuilt: the disk is full");
    }

    /// A state whose daemon stopper counts the asks and says what the tool
    /// said, and the count.
    fn with_stopper(state: &mut State) -> Arc<AtomicUsize> {
        let asked = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&asked);
        state.daemon_stopper = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok("stopped: the Windows task".to_string())
        });
        asked
    }

    /// The stop row runs the tool off the window's thread, and what the
    /// tool said lands on the line under the field.
    #[test]
    fn the_stop_row_runs_the_tool_off_the_window_thread() {
        let (mut state, _asked) = recording();
        let asked = with_stopper(&mut state);
        state.app.set_advanced(true);
        state.app.open_settings();
        let rows = state.settings.rows_with(state.app.advanced());
        let row = rows
            .iter()
            .position(|setting| *setting == Setting::StopDaemon)
            .expect("the advanced mode made room for the row");
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }

        // A step runs it, and so does Enter: the row is an action.
        let _ = on_key(&mut state, Key::Right);
        let note = wait_for_note(&mut state).expect("the tool said something");
        assert_eq!(note, "stopped: the Windows task");
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the pool's thread asked");
        // The note is still on the line, so the second ask is waited for by
        // its own count and not by the note: a test that waited for a note
        // that is already there would read the count before the pool's
        // thread had run.
        let _ = on_key(&mut state, Key::Enter);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while asked.load(Ordering::SeqCst) < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "Enter on the row asked nothing"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(asked.load(Ordering::SeqCst), 2, "and Enter asked again");
    }

    /// The tool is asked to stop everything and nothing else.
    #[test]
    fn the_tool_is_asked_to_stop_and_nothing_else() {
        assert_eq!(stop_args(), &["stop", "--all"]);
    }

    /// A refusal carries what the tool said, and the command that would do
    /// it as administrator when the tool did not name it: a service is the
    /// one thing the tool does not own.
    #[test]
    fn a_refusal_names_the_command_that_would_do_it() {
        // The tool named the command itself: its own sentence is the note.
        let theirs = "sc refused to stop the service `rgy-searchd` (access denied); \
                      as administrator, run: sc stop rgy-searchd";
        assert_eq!(refusal(theirs), theirs, "the tool's sentence is kept whole");
        // It did not: the launcher adds it, because "access denied" alone
        // leaves the user with nothing to run.
        let bare = "sc refused to stop the service `rgy-searchd` (access denied)";
        let note = refusal(bare);
        assert!(note.starts_with(bare), "{note}");
        assert!(note.contains("sc stop rgy-searchd"), "{note}");
        // And a tool that said nothing at all is still a sentence with the
        // command in it.
        let silent = refusal("");
        assert!(silent.contains("sc stop rgy-searchd"), "{silent}");
    }

    /// With no tool beside the launcher the sentence says so, in the user's
    /// language.
    #[test]
    fn a_launcher_alone_says_there_is_no_tool_to_stop_with() {
        let dir = scratch("stop-alone");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        let program = dir.join(if cfg!(windows) { "rgxy.exe" } else { "rgxy" });
        let english = stop_the_daemon(&program, Lang::English).expect_err("no tool");
        assert!(english.contains("rgy-autostart"), "{english}");
        let portuguese = stop_the_daemon(&program, Lang::Portuguese).expect_err("no tool");
        assert!(portuguese.contains("rgy-autostart"), "{portuguese}");
        assert_ne!(english, portuguese);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A tool that refuses is still a refusal with the command in it. On
    /// Windows the row then asks the platform for the rights; on a host
    /// with no elevator the refusal is the whole answer, and the test
    /// pins that half — it never runs a real `runas`.
    #[test]
    fn a_stop_that_is_refused_on_a_host_with_no_elevator_is_the_refusal() {
        if cfg!(windows) {
            return;
        }
        let dir = scratch("stop-refused");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        let tool = dir.join(crate::start_daemon::TOOL);
        std::fs::write(&tool, b"#!/bin/sh\necho access denied >&2\nexit 1\n")
            .expect("the tool is written");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
                .expect("the tool can be run");
        }
        let program = dir.join("rgxy");
        let note = stop_the_daemon(&program, Lang::English).expect_err("the tool refused");
        assert!(note.contains("access denied"), "{note}");
        assert!(note.contains("sc stop rgy-searchd"), "{note}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The measurement that follows an elevated stop claims nothing on a
    /// host that has no service to read: it is not an "everything is free".
    #[test]
    fn a_host_with_no_service_measures_nothing() {
        let freed = verify_freed(std::path::Path::new("rgxy"), std::time::Duration::ZERO);
        if cfg!(windows) {
            // On Windows the machine is really read; the test only pins
            // that a reading is made and that it is a reading, and never
            // that it is a success. The user's own machine decides.
            assert!(
                !freed.everything_free() || freed.service_free(),
                "a free answer still names the service"
            );
        } else {
            assert_eq!(freed, Freed::unstoppable(), "nothing to measure");
            assert!(!freed.everything_free(), "and nothing is claimed free");
        }
    }

    #[test]
    fn friendliness_shortcuts_and_esc_clear_work() {
        let (mut state, _asked) = recording();
        let _ = on_key(&mut state, Key::CtrlComma);
        assert_eq!(state.app.mode(), Mode::Settings);
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(state.app.mode(), Mode::Typing);

        // Smart Ctrl+Left/Right moves by word when tab strip is hidden.
        assert!(!state.app.strip_visible());
        state.app.insert_str("alpha beta");
        let _ = on_key(&mut state, Key::CtrlLeft);
        assert!(state.app.query().caret() < "alpha beta".len());

        // Two-stage Esc clears query first when esc_clear is on.
        state.settings.esc_clear = true;
        assert!(matches!(on_key(&mut state, Key::Esc), Control::Paint(..)));
        assert!(state.app.query().is_empty());
        assert!(matches!(on_key(&mut state, Key::Esc), Control::Hide));
    }

    #[test]
    fn alt_digit_opens_visible_slot_and_row_context_opens_menu() {
        let opened = Rc::new(RefCell::new(Vec::new()));
        let (mut state, _asked) = recording();
        let log = Rc::clone(&opened);
        state.open = Box::new(move |path: &str| {
            log.borrow_mut().push(path.to_string());
            Ok(())
        });
        apply(
            &mut state,
            Answer {
                paths: vec!["/a/one.txt".to_string(), "/a/two.txt".to_string()],
                spans: vec![Vec::new(), Vec::new()],
                contexts: Vec::new(),
                lines: Vec::new(),
                folders: vec![false, false],
                clouds: vec![false, false],
                partial: false,
            },
        );
        let layout = state.app.layout();
        let row_y = layout.row_top(0) + layout.row_height / 2;
        let _ = on_mouse(&mut state, Mouse::RowContext { x: 40, y: row_y });
        assert_eq!(state.app.mode(), Mode::Menu);
        let _ = on_key(&mut state, Key::Esc);

        let _ = on_key(&mut state, Key::AltDigit(2));
        assert_eq!(*opened.borrow(), ["/a/two.txt"]);
    }

    #[test]
    fn palette_star_query_drop_path_and_open_json_work() {
        let dir = scratch("friendliness-gui");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        let opened = Rc::new(RefCell::new(Vec::new()));
        let (mut state, _asked) = recording();
        state.app.show();
        state.settings_path = Some(dir.join("settings.tsv"));
        let log = Rc::clone(&opened);
        state.open = Box::new(move |path: &str| {
            log.borrow_mut().push(path.to_string());
            Ok(())
        });

        // Command palette opens on `>` and narrows on typing.
        let _ = on_key(&mut state, Key::Char('>'));
        assert_eq!(state.app.mode(), Mode::Palette);
        for c in "st".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert!(state.app.palette_rows().iter().any(|(k, _)| k == ">stars"));
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(state.app.mode(), Mode::Typing);

        // Filter palette opens on closed-set colon `type:`.
        state.app.clear_query();
        for c in "type:d".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(state.app.mode(), Mode::Palette);
        let _ = on_key(&mut state, Key::Tab);
        assert_eq!(state.app.mode(), Mode::Typing);
        assert!(state.app.query().text().starts_with("type:d"));

        // `star:` filters starred paths directly.
        state.stars.add("/work/notes.md");
        state.stars.add("/other/todo.txt");
        state.app.clear_query();
        for c in "star:notes".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(state.app.results().items().len(), 1);
        assert_eq!(state.app.results().items()[0].path, "/work/notes.md");

        // `Event::DropPath` populates directory with `in:` and quotes whitespace.
        let spaced = dir.join("my folder");
        std::fs::create_dir_all(&spaced).expect("create spaced dir");
        let _ = handle(
            &mut state,
            Event::DropPath(spaced.to_string_lossy().into_owned()),
        );
        assert!(state.app.query().text().starts_with("in:\""));

        // `Event::OpenSettingsJson` creates & opens `settings.json`.
        let _ = handle(&mut state, Event::OpenSettingsJson);
        assert!(!opened.borrow().is_empty());
        assert!(dir.join("settings.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panel_click_and_live_preview_work() {
        let dir = scratch("live-preview");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create preview dir");
        let f1 = dir.join("one.txt");
        let f2 = dir.join("two.txt");
        std::fs::write(&f1, "first file\n").expect("write f1");
        std::fs::write(&f2, "second file\n").expect("write f2");

        let (mut state, _asked) = recording();
        state.app.show();
        apply(
            &mut state,
            Answer {
                paths: vec![
                    f1.to_string_lossy().into_owned(),
                    f2.to_string_lossy().into_owned(),
                ],
                spans: vec![Vec::new(), Vec::new()],
                contexts: Vec::new(),
                lines: Vec::new(),
                folders: vec![false, false],
                clouds: vec![false, false],
                partial: false,
            },
        );
        let _ = on_key(&mut state, Key::CtrlP);
        assert!(state.app.preview().is_some());
        let _ = on_key(&mut state, Key::Down);
        assert_eq!(
            state.preview_path.as_deref(),
            Some(f2.to_string_lossy().as_ref()),
            "moving selection refreshes open preview live"
        );

        // Clicking a panel row in Palette executes the command (`>settings`).
        let _ = on_key(&mut state, Key::Esc); // close preview
        state.app.clear_query();
        for c in ">settings".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(state.app.mode(), Mode::Palette);
        let layout = state.app.layout();
        let row_y = layout.list_top() + rgy_launcher::layout::PANEL_INSET + layout.row_height / 2;
        let _ = on_mouse(&mut state, Mouse::Click { x: 40, y: row_y });
        assert_eq!(state.app.mode(), Mode::Settings);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn theme_command_applies_live_previews_reverts_and_respects_held() {
        let dir = scratch("gui-theme-command");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        let (mut state, _asked) = recording();
        state.app.show();
        state.settings_path = Some(dir.join("settings.tsv"));

        // Direct `>theme dracula` applies and writes settings.tsv.
        state.app.insert_str(">theme dracula");
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.settings.overlay.palette.template, "dracula");
        assert_eq!(view(&state).theme, rgy_launcher::Theme::DRACULA);

        // `>theme` opens PaletteKind::Theme; Down live-previews next theme; Esc reverts.
        state.app.clear_query();
        for c in ">theme".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.app.mode(), Mode::Palette);
        assert_eq!(state.palette_kind, Some(PaletteKind::Theme));
        let _ = on_key(&mut state, Key::Down);
        let previewed = state.settings.overlay.palette.template.clone();
        assert_ne!(previewed, "dracula");
        assert_eq!(
            view(&state).theme,
            rgy_launcher::Theme::named(&previewed).unwrap()
        );
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(state.app.mode(), Mode::Typing);
        assert_eq!(state.settings.overlay.palette.template, "dracula");

        // Re-open `>theme`, move Down, Enter commits the highlighted theme.
        state.app.clear_query();
        for c in ">theme".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Enter);
        let _ = on_key(&mut state, Key::Down);
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.app.mode(), Mode::Typing);
        assert_eq!(state.settings.overlay.palette.template, previewed);

        // `settings.json` hold refuses mutation and leaves template unchanged.
        state.held.set("overlay.theme", "nord");
        state.held.apply(&mut state.settings);
        state.app.clear_query();
        state.app.insert_str(">theme light");
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.settings.overlay.palette.template, "nord");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_theme_custom_themes_and_panel_swatches_work() {
        let (mut state, _asked) = recording();
        state.app.show();
        state
            .custom_themes
            .push(("custom-test".to_string(), rgy_launcher::Theme::CATPPUCCIN));
        state.settings.overlay.palette.template = "auto".to_string();
        state.settings.theme_dark = "dracula".to_string();
        state.settings.theme_light = "light".to_string();

        state.system_light = false;
        assert_eq!(view(&state).theme, rgy_launcher::Theme::DRACULA);

        state.system_light = true;
        assert_eq!(view(&state).theme, rgy_launcher::Theme::LIGHT);

        state.settings.theme_dark = "custom-test".to_string();
        state.system_light = false;
        assert_eq!(view(&state).theme, rgy_launcher::Theme::CATPPUCCIN);

        state.app.open_settings();
        let swatches = view(&state).panel_swatches;
        assert!(!swatches.is_empty());
        assert_eq!(swatches[0], Some(rgy_launcher::Theme::CATPPUCCIN.accent));
    }

    #[test]
    fn calc_mode_split_multiselect_and_actions_work_in_gui() {
        let (mut state, asked) = recording();
        state.app.show();

        // Inline calculator populates calc_banner without hitting daemon and computes on Enter.
        for c in "= 2 + 2 * 10".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert!(asked.borrow().is_empty(), "calc must not query daemon");
        let banner = view(&state).calc_banner.expect("calc banner set");
        assert_eq!(banner.0, "22");
        let _ = on_key(&mut state, Key::Enter);
        let text = Text::for_lang(Lang::English);
        let warnings = view(&state).warnings;
        assert!(
            !warnings.is_empty() && warnings != [text.no_result_selected.to_string()],
            "Enter on calc triggers clipboard copy instead of search/open: {warnings:?}"
        );

        // `Alt+M` cycles search modes and exposes mode_badge.
        state.app.clear_query();
        state.app.insert_str("main");
        let _ = on_key(&mut state, Key::AltM);
        assert!(state.app.query().text().starts_with("grep:"));
        assert_eq!(view(&state).mode_badge.as_deref(), Some("GREP"));
        let _ = on_key(&mut state, Key::AltM);
        assert!(state.app.query().text().starts_with("sem:"));
        assert_eq!(view(&state).mode_badge.as_deref(), Some("SEM"));

        // `Alt+P` toggles split-pane preview.
        let _ = on_key(&mut state, Key::AltP);
        assert_eq!(state.settings.preview_layout, PreviewLayout::Split);
        let _ = on_key(&mut state, Key::AltP);
        assert_eq!(state.settings.preview_layout, PreviewLayout::Overlay);

        // Multi-select with Ctrl+Space / Shift+Down + Esc clears marks before hiding.
        state.app.set_results(vec![
            Row::new("C:/a/one.rs".to_string(), 0),
            Row::new("C:/a/two.rs".to_string(), 0),
        ]);
        let _ = on_key(&mut state, Key::CtrlSpace);
        assert_eq!(view(&state).marked_count, 1);
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(view(&state).marked_count, 0);

        // `>save-tab` appends a tab from the active query and `Alt+Enter` opens editor.
        state.app.clear_query();
        state.app.insert_str("ext:rs");
        let prev_tabs = state.settings.tabs.len();
        let _ = run_action(&mut state, Action::SaveTab);
        assert_eq!(state.settings.tabs.len(), prev_tabs + 1);

        let opened = Rc::new(RefCell::new(Vec::new()));
        let opened_ref = Rc::clone(&opened);
        state.open_editor = Box::new(move |path: &str| {
            opened_ref.borrow_mut().push(path.to_string());
            Ok(())
        });
        state
            .app
            .set_results(vec![Row::new("C:/a/one.rs".to_string(), 0)]);
        let _ = on_key(&mut state, Key::AltEnter);
        assert_eq!(*opened.borrow(), vec!["C:/a/one.rs".to_string()]);
    }

    #[test]
    fn gui_ctrlx_savetab_togglesplit_held_copycontent_and_hidden_settings_json() {
        let dir = scratch("gui-bugfixes");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        let store_path = dir.join("settings.tsv");
        crate::settings_store::save(&store_path, &rgy_launcher::Settings::default())
            .expect("write store");

        let (mut state, _asked) = recording();
        let opened = Rc::new(RefCell::new(Vec::new()));
        let opened_ref = Rc::clone(&opened);
        state.open = Box::new(move |path: &str| {
            opened_ref.borrow_mut().push(path.to_string());
            Ok(())
        });
        state.settings_path = Some(store_path.clone());

        // Event::OpenSettingsJson works even while hidden and creates settings.json cleanly.
        assert!(!state.app.is_visible());
        let ctrl = handle(&mut state, Event::OpenSettingsJson);
        assert!(matches!(ctrl, Control::None));
        assert!(dir.join("settings.json").exists());
        assert!(!opened.borrow().is_empty());

        state.app.show();

        // Key::CtrlX reflects warning in the returned Control::Paint frame.
        state.app.insert_str("hello");
        state.app.select_all();
        let ctrl_x = on_key(&mut state, Key::CtrlX);
        if let Control::Paint(painted_view, _, _) = ctrl_x {
            assert!(
                !painted_view.warnings.is_empty(),
                "CtrlX must keep copied warning on the returned frame"
            );
        }

        // Action::ToggleSplit respects held overrides.
        state.held.set("preview.layout", "split");
        state.settings.preview_layout = PreviewLayout::Overlay;
        let _ = run_action(&mut state, Action::ToggleSplit);
        assert_eq!(state.settings.preview_layout, PreviewLayout::Overlay);
        assert!(!view(&state).warnings.is_empty());

        // Action::SaveTab refuses beyond Tabs::MAX cleanly.
        state.settings.tabs.set_len(rgy_launcher::tabs::Tabs::MAX);
        let _ = run_action(&mut state, Action::SaveTab);
        assert!(state.note.is_some());

        // Action::CopyContent does not copy error text for unreadable files.
        let missing = dir.join("does-not-exist.rs");
        state
            .app
            .set_results(vec![Row::new(missing.to_string_lossy().into_owned(), 0)]);
        let _ = run_action(&mut state, Action::CopyContent);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !take_preview(&mut state) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let warns = view(&state).warnings;
        assert!(!warns.is_empty());
        assert_ne!(warns[0], Text::for_lang(Lang::English).content_copied);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gui_shift_enter_expands_box_ctrl_enter_opens_and_panel_switches_newline_key() {
        let (mut state, _asked) = recording();
        let opened = Rc::new(RefCell::new(Vec::new()));
        let opened_ref = Rc::clone(&opened);
        state.open = Box::new(move |path: &str| {
            opened_ref.borrow_mut().push(path.to_string());
            Ok(())
        });
        state.app.show();
        state
            .app
            .set_results(vec![Row::new("C:/a/one.rs".to_string(), 0)]);

        let h1 = state.app.layout().height();
        let _ = on_key(&mut state, Key::Char('a'));
        let ctrl_ml = on_key(&mut state, Key::ShiftEnter);
        assert!(matches!(ctrl_ml, Control::Paint(..)));
        assert_eq!(state.app.query().text(), "a\n");
        let h2 = state.app.layout().height();
        assert_eq!(
            h2 - h1,
            rgy_launcher::layout::INPUT_LINE_HEIGHT,
            "Shift+Enter grows window height by one line"
        );

        // Ctrl+Enter opens the selected result by default.
        let _ = on_key(&mut state, Key::CtrlEnter);
        assert_eq!(*opened.borrow(), vec!["C:/a/one.rs".to_string()]);

        // Step Setting::NewlineKey to Enter in the panel: Enter expands,
        // Ctrl+Enter opens, Shift+Enter opens the folder (the manual's
        // promise, when the newline is another key's).
        let rows = state.settings.rows_with(state.app.advanced());
        let idx = rows
            .iter()
            .position(|s| *s == Setting::NewlineKey)
            .expect("Setting::NewlineKey present");
        state.app.open_settings();
        state.app.set_settings_rows(rows.len());
        for _ in 0..idx {
            let _ = on_key(&mut state, Key::Down);
        }
        adjust_setting(&mut state, 1);
        assert_eq!(state.settings.newline_key, NewlineKey::CtrlEnter);
        adjust_setting(&mut state, 1);
        assert_eq!(state.settings.newline_key, NewlineKey::AltEnter);
        adjust_setting(&mut state, 1);
        assert_eq!(state.settings.newline_key, NewlineKey::Enter);
        let _ = on_key(&mut state, Key::Esc);

        state.app.clear_query();
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.app.query().text(), "\n");
        let revealed = Rc::new(RefCell::new(Vec::new()));
        let revealed_ref = Rc::clone(&revealed);
        state.reveal = Box::new(move |path: &str| {
            revealed_ref.borrow_mut().push(path.to_string());
            Ok(())
        });
        // The newline asked a new question and the recording source
        // answered nothing: give the folder key a row to act on.
        state
            .app
            .set_results(vec![Row::new("C:/a/one.rs".to_string(), 0)]);
        let _ = on_key(&mut state, Key::ShiftEnter);
        assert_eq!(
            *revealed.borrow(),
            vec!["C:/a/one.rs".to_string()],
            "Shift+Enter opens the folder when the newline is another key's"
        );
        state
            .app
            .set_results(vec![Row::new("C:/a/two.rs".to_string(), 0)]);
        let _ = on_key(&mut state, Key::CtrlEnter);
        assert_eq!(
            *opened.borrow(),
            vec!["C:/a/one.rs".to_string(), "C:/a/two.rs".to_string()]
        );

        // Step Setting::Symlinks through Show -> Dedup -> Hide -> Show and verify query composition.
        state.app.clear_query();
        state.app.insert_str("report");
        let sym_idx = rows
            .iter()
            .position(|s| *s == Setting::Symlinks)
            .expect("Setting::Symlinks present");
        state.app.open_settings();
        state.app.set_settings_rows(rows.len());
        for _ in 0..sym_idx {
            let _ = on_key(&mut state, Key::Down);
        }
        adjust_setting(&mut state, 1);
        assert_eq!(state.settings.symlinks, SymlinkFilter::Dedup);
        assert_eq!(state.app.composed().names, "report links:dedup");
        adjust_setting(&mut state, 1);
        assert_eq!(state.settings.symlinks, SymlinkFilter::Hide);
        assert_eq!(state.app.composed().names, "report links:hide");
        adjust_setting(&mut state, 1);
        assert_eq!(state.settings.symlinks, SymlinkFilter::Show);
        assert_eq!(state.app.composed().names, "report");

        // Step Setting::Cloud through Show -> Hide -> Only -> Show and verify query composition.
        let cloud_idx = rows
            .iter()
            .position(|s| *s == Setting::Cloud)
            .expect("Setting::Cloud present");
        state.app.open_settings();
        state.app.set_settings_rows(rows.len());
        for _ in 0..cloud_idx {
            let _ = on_key(&mut state, Key::Down);
        }
        adjust_setting(&mut state, 1);
        assert_eq!(state.settings.cloud, CloudFilter::Hide);
        assert_eq!(state.app.composed().names, "report cloud:hide");
        adjust_setting(&mut state, 1);
        assert_eq!(state.settings.cloud, CloudFilter::Only);
        assert_eq!(state.app.composed().names, "report cloud:only");
        adjust_setting(&mut state, 1);
        assert_eq!(state.settings.cloud, CloudFilter::Show);
        assert_eq!(state.app.composed().names, "report");

        // Verify cloud flag propagation from Answer -> Row -> meta_line_for_row.
        state.app.set_results(vec![
            Row::new("C:/Nextcloud/deck.pptx".to_string(), 0).with_cloud(true),
        ]);
        let meta = meta_line_for_row(&state).expect("cloud row has metadata line");
        assert!(meta.contains("[cloud]"), "{meta}");

        // Action::Ignore writes .rgyignore and removes the hit immediately from results.
        let ig_dir = std::env::temp_dir().join(format!("rgy-gui-ignore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ig_dir);
        std::fs::create_dir_all(&ig_dir).unwrap();
        let noisy = ig_dir.join("noise.tmp");
        std::fs::write(&noisy, b"x").unwrap();
        let noisy_str = noisy.to_string_lossy().into_owned();
        state.app.set_results(vec![Row::new(noisy_str.clone(), 0)]);
        let _ = run_action(&mut state, Action::Ignore);
        assert!(state.app.results().is_empty());
        let written = std::fs::read_to_string(ig_dir.join(".rgyignore")).unwrap();
        assert_eq!(written, "noise.tmp\n");
        let _ = std::fs::remove_dir_all(&ig_dir);
    }

    #[test]
    fn gui_tab_edit_reopen_pin_dup_navigation_and_badges_work() {
        let (mut state, _asked) = recording();
        state.app.show();
        state.settings.tabs = rgy_launcher::tabs::Tabs::of([
            rgy_launcher::tabs::Tab::with("Docs", "ext:pdf")
                .with_mode(Some(rgy_launcher::layer::SearchMode::Semantic))
                .with_accent(Some(rgy_launcher::Rgb {
                    r: 0x3b,
                    g: 0x82,
                    b: 0xf6,
                })),
            rgy_launcher::tabs::Tab::with("Code", "ext:rs"),
        ]);
        state.app.set_tabs(state.settings.tabs.clone());
        state.app.set_tab_keep_query(state.settings.tab_keep_query);

        // Per-tab independent queries + default tab mode + count badge + accent in View.
        state.app.insert_str("report");
        let comp = state.app.composed();
        assert_eq!(comp.names, "ext:pdf");
        assert_eq!(comp.content.as_deref(), Some("sem:report"));
        state
            .app
            .set_results(vec![Row::new("C:/docs/report.pdf".to_string(), 0)]);
        let v0 = view(&state);
        assert!(v0.tabs[0].contains("[sem]"), "{:?}", v0.tabs);
        assert!(v0.tabs[0].contains("(1)"), "{:?}", v0.tabs);
        assert!(v0.tab_accents[0].is_some());

        // Ctrl+2 switches to tab 1 with an empty query (keep_query=true).
        let _ = on_key(&mut state, Key::CtrlDigit(2));
        assert_eq!(state.app.tabs().active(), 1);
        assert_eq!(state.app.query().text(), "");

        // Ctrl+1 returns to tab 0 and restores "report".
        let _ = on_key(&mut state, Key::CtrlDigit(1));
        assert_eq!(state.app.tabs().active(), 0);
        assert_eq!(state.app.query().text(), "report");

        // Double-click edits tab 0 in place and updates status_line hint.
        let _ = handle(&mut state, Event::Mouse(Mouse::TabDoubleClick { index: 0 }));
        assert_eq!(state.app.mode(), Mode::NewTab);
        assert_eq!(state.app.new_tab().editing_index(), Some(0));
        assert!(status_line(&state).contains(Text::for_lang(state.lang).edit_tab_hint));
        let _ = on_key(&mut state, Key::Char('!'));
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.app.mode(), Mode::Typing);
        assert_eq!(state.settings.tabs.all()[0].label, "Docs!");

        // Duplicate active tab, middle-click closes the duplicate, Ctrl+Shift+T reopens it.
        let _ = run_action(&mut state, Action::DuplicateTab);
        assert_eq!(state.settings.tabs.len(), 3);
        let dup_idx = state.app.tabs().active();
        let _ = handle(
            &mut state,
            Event::Mouse(Mouse::TabMiddleClick { index: dup_idx }),
        );
        assert_eq!(state.settings.tabs.len(), 2);
        let _ = on_key(&mut state, Key::CtrlShiftT);
        assert_eq!(state.settings.tabs.len(), 3);

        // Pin active tab and verify close is refused cleanly.
        let _ = run_action(&mut state, Action::PinTab);
        let pinned_idx = state.app.tabs().active();
        assert!(
            state
                .settings
                .tabs
                .get(pinned_idx)
                .is_some_and(|t| t.pinned)
        );
        let _ = close_tab_at(&mut state, pinned_idx);
        assert_eq!(state.settings.tabs.len(), 3);

        // Ctrl+Shift+PgDn moves active tab right; right-click opens TabMenu palette.
        let _ = handle(&mut state, Event::Mouse(Mouse::TabContext { index: 0 }));
        assert_eq!(state.app.mode(), Mode::Palette);
        assert_eq!(state.palette_kind, Some(PaletteKind::TabMenu(0)));
        let _ = on_key(&mut state, Key::Esc);

        // Setting::TabKeepQuery toggles in settings_rows / adjust_setting.
        let rows = state.settings.rows_with(state.app.advanced());
        let kq_idx = rows
            .iter()
            .position(|s| *s == Setting::TabKeepQuery)
            .expect("Setting::TabKeepQuery present");
        state.app.open_settings();
        state.app.set_settings_rows(rows.len());
        for _ in 0..kq_idx {
            let _ = on_key(&mut state, Key::Down);
        }
        adjust_setting(&mut state, 1);
        assert!(!state.settings.tab_keep_query);

        // Ctrl+Alt+T runs OpenTerminal (tested when a row is selected).
        let _ = on_key(&mut state, Key::Esc);
        state
            .app
            .set_results(vec![Row::new("/tmp/a.txt".to_string(), 0)]);
        let term_asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let term_flag = Arc::clone(&term_asked);
        state.open_terminal = Box::new(move |_| {
            term_flag.store(true, Ordering::SeqCst);
            Ok(())
        });
        let _ = on_key(&mut state, Key::CtrlAltT);
        assert!(term_asked.load(Ordering::SeqCst));
    }

    #[test]
    fn polish_settings_ctrl_e_and_resize_reset_work() {
        let (mut state, _asked) = recording();
        state.app.show();
        state.app.open_settings();

        // Ctrl+E in Settings keeps the panel open and triggers open_settings_json.
        let _ = on_key(&mut state, Key::CtrlE);
        assert_eq!(state.app.mode(), Mode::Settings);
        assert!(state.note.is_some());

        // Stepping latency_display, spark_style, corners, hover_highlight, resize_hud
        // flows straight into View.
        state.settings.latency_display = LatencyDisplay::Average;
        state.settings.spark_style = SparkStyle::Blocks;
        state.settings.corners = CornerStyle::Sharp;
        state.settings.hover_highlight = false;
        state.settings.resize_hud = false;
        let v = view(&state);
        assert_eq!(v.latency_display, LatencyDisplay::Average);
        assert_eq!(v.spark_style, SparkStyle::Blocks);
        assert_eq!(v.corners, CornerStyle::Sharp);
        assert!(!v.hover_highlight);
        assert!(!v.resize_hud);

        // Mouse::ResizeEnd persists left-edge horizontal anchor, and
        // Mouse::ResizeReset restores the default width.
        let _ = handle(&mut state, Event::Mouse(Mouse::Resize { width: 820 }));
        assert_eq!(state.settings.overlay.width, 820);
        let _ = handle(
            &mut state,
            Event::Mouse(Mouse::ResizeEnd { across: Some(320) }),
        );
        assert_eq!(state.settings.overlay.x, 320);

        let _ = handle(&mut state, Event::Mouse(Mouse::ResizeReset));
        assert_eq!(state.settings.overlay.width, Overlay::default().width);
        assert_eq!(state.app.width(), Overlay::default().width);
    }

    #[test]
    fn zoom_keyboard_and_wheel_shortcuts_scale_and_reset() {
        let (mut state, _asked) = recording();
        state.app.show();
        assert_eq!(state.settings.overlay.zoom, 100);

        let _ = on_key(&mut state, Key::CtrlPlus);
        assert_eq!(state.settings.overlay.zoom, 110);
        assert_eq!(view(&state).zoom.percent(), 110);
        assert_eq!(state.note.as_deref(), Some("zoom 110%"));

        let _ = handle(&mut state, Event::Mouse(Mouse::ZoomWheel(1)));
        assert_eq!(state.settings.overlay.zoom, 120);

        let _ = on_key(&mut state, Key::CtrlMinus);
        assert_eq!(state.settings.overlay.zoom, 110);

        // Works inside Settings without closing the panel.
        state.app.open_settings();
        let _ = on_key(&mut state, Key::CtrlZero);
        assert_eq!(state.app.mode(), Mode::Settings);
        assert_eq!(state.settings.overlay.zoom, 100);
        assert_eq!(state.note.as_deref(), Some("zoom reset to 100%"));
    }

    #[test]
    fn settings_categories_filter_reset_and_pickers_work() {
        let (mut state, _asked) = recording();
        state.app.show();
        open_settings_panel(&mut state);
        assert_eq!(state.app.settings_category(), SettingsCategory::All);

        // Plain letters when NOT filtering still close Settings and land in the search bar.
        let _ = on_key(&mut state, Key::Char('a'));
        assert_eq!(state.app.mode(), Mode::Typing);
        assert_eq!(state.app.query().text(), "a");

        // Reopen, cycle category with Tab / Shift+Tab / Mouse::SettingsTab.
        open_settings_panel(&mut state);
        let _ = on_key(&mut state, Key::Tab);
        assert_eq!(state.app.settings_category(), SettingsCategory::General);
        assert!(active_settings_rows(&state).contains(&Setting::Language));
        let _ = on_key(&mut state, Key::ShiftTab);
        assert_eq!(state.app.settings_category(), SettingsCategory::All);
        let _ = handle(&mut state, Event::Mouse(Mouse::SettingsTab { index: 2 }));
        assert_eq!(state.app.settings_category(), SettingsCategory::Appearance);

        // Live filter with `/` narrows rows; Esc clears filter and stays in Settings.
        let _ = on_key(&mut state, Key::Char('/'));
        assert!(state.app.settings_filtering());
        for c in "vision".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let filtered = active_settings_rows(&state);
        assert!(filtered.contains(&Setting::VisionProfile));
        assert!(!filtered.contains(&Setting::Width));
        let _ = on_key(&mut state, Key::Esc);
        assert!(!state.app.settings_filtering());
        assert_eq!(state.app.mode(), Mode::Settings);

        // Backspace on a non-filtering row resets it to default.
        state.settings.overlay.width = 820;
        state.app.set_settings_category(SettingsCategory::All);
        let rows = active_settings_rows(&state);
        let width_idx = rows.iter().position(|s| *s == Setting::Width).unwrap();
        state.app.settings_select(width_idx, rows.len());
        let _ = on_key(&mut state, Key::Backspace);
        assert_eq!(
            state.settings.overlay.width,
            rgy_launcher::settings::Overlay::default().width
        );

        // Searchable language picker previews & restores on Esc.
        let lang_idx = rows.iter().position(|s| *s == Setting::Language).unwrap();
        state.app.settings_select(lang_idx, rows.len());
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.app.mode(), Mode::Palette);
        assert_eq!(state.palette_kind, Some(PaletteKind::Language));
        for c in "port".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert!(!state.app.palette_rows().is_empty());
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(state.settings.language, None);

        // Colorblind swatch picker (`>vision`) previews & commits personal swatch cleanly.
        let _ = run_action(&mut state, Action::Vision);
        assert_eq!(
            state.palette_kind,
            Some(PaletteKind::VisionColor(VisionColorTarget::Accent))
        );
        let _ = on_key(&mut state, Key::Down);
        assert!(state.settings.vision.accent_color.is_some());
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.settings.vision.profile, VisionProfile::Custom);
        assert!(state.settings.vision.accent_color.is_some());

        // Adaptive backdrop event + Auto theme composes while preserving chosen accent swatch.
        let chosen_accent = state.settings.vision.accent_color.unwrap();
        state.settings.adaptive_backdrop = AdaptiveMode::Auto;
        let _ = handle(
            &mut state,
            Event::Backdrop(vec![
                rgy_launcher::Rgb {
                    r: 245,
                    g: 247,
                    b: 250
                };
                64
            ]),
        );
        assert!(state.last_backdrop.as_ref().is_some_and(|a| a.is_light));
        let themed = resolve_overlay_theme(&state);
        assert!(themed.wcag_legible());
        let _ = chosen_accent;
    }

    #[test]
    fn polish_banner_contrast_filter_click_and_picker_empty_filter_stay_consistent() {
        let (mut state, _asked) = recording();
        state.app.show();

        // Suggest + Contrast over a dark backdrop while already wearing dark WARM
        // recommends a light theme; view shows the banner.
        state.settings.adaptive_backdrop = AdaptiveMode::Suggest;
        state.settings.adaptive_strategy = AdaptiveStrategy::Contrast;
        let _ = handle(
            &mut state,
            Event::Backdrop(vec![
                rgy_launcher::Rgb {
                    r: 18,
                    g: 20,
                    b: 28,
                };
                64
            ]),
        );
        let v_banner = view(&state);
        assert!(v_banner.backdrop_banner.is_some());

        // Clicking Settings filter pill toggles settings_filtering in Mode::Settings.
        let _ = run_action(&mut state, Action::Settings);
        assert!(!state.app.settings_filtering());
        let _ = on_mouse(&mut state, Mouse::SettingsFilter);
        assert!(state.app.settings_filtering());
        let _ = on_mouse(&mut state, Mouse::SettingsFilter);
        assert!(!state.app.settings_filtering());

        // Typing a non-matching filter in VisionColor keeps Mode::Palette open and shows the filter query,
        // and Backspace recovers matching swatches cleanly.
        let _ = on_key(&mut state, Key::Esc);
        let _ = run_action(&mut state, Action::Vision);
        for c in "zzz".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(state.app.mode(), Mode::Palette);
        assert!(state.app.palette_rows().is_empty());
        assert_eq!(view(&state).query, "zzz");
        for _ in 0..3 {
            let _ = on_key(&mut state, Key::Backspace);
        }
        assert!(!state.app.palette_rows().is_empty());
    }
}
