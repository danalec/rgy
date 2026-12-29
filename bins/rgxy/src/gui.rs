// SPDX-License-Identifier: AGPL-3.0-only

//! Resident launcher GUI driver.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, OnceLock};

use rgy_launcher::HOTKEY_PRESETS;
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
// Shared driver across platforms via `crate::platform`.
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

/// Configured maximum number of items returned/shown per search (`results.limit`).
fn result_limit(state: &State) -> usize {
    (state.settings.max_results as usize).clamp(
        rgy_launcher::MIN_RESULTS_LIMIT as usize,
        rgy_launcher::MAX_RESULTS_LIMIT as usize,
    )
}

/// Bounded stderr queue; drops lines when full so a stuck pipe never blocks the UI.
const STDERR_QUEUE: usize = 64;

/// Count of stderr writer threads started (used by tests; invariant: <= 1).
static STDERR_THREADS: AtomicUsize = AtomicUsize::new(0);

/// Single non-blocking stderr writer thread fed by a bounded channel.
struct Stderr {
    /// `None` if thread creation failed; news is dropped instead of panicking.
    lines: Option<SyncSender<String>>,
}

static STDERR: OnceLock<Stderr> = OnceLock::new();

impl Stderr {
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
            // Keep answering input if the OS refuses a thread; drop stderr output instead.
            Err(_) => Stderr { lines: None },
        }
    }

    /// Enqueue stderr lines without blocking the window thread.
    fn say(&self, lines: Vec<String>) {
        let Some(tx) = &self.lines else {
            return;
        };
        for line in lines {
            // Never block the UI thread on a full stderr pipe.
            let _ = tx.try_send(line);
        }
    }
}

const PREVIEW_WORKERS: usize = 4;
const PREVIEW_QUEUE: usize = 16;
/// Bounded pool for off-thread preview reads.
static PREVIEWS: rgx::BoundedPool = rgx::BoundedPool::new(PREVIEW_WORKERS, PREVIEW_QUEUE);

/// Single worker keeps whole-state writes in submission order so an older snapshot can never overwrite a newer one.
const WRITE_WORKERS: usize = 1;
const WRITE_QUEUE: usize = 16;
/// Bounded pool for off-thread store writes and daemon/index actions.
static WRITES: rgx::BoundedPool = rgx::BoundedPool::new(WRITE_WORKERS, WRITE_QUEUE);

/// Dedicated 1-worker, 1-slot pool for window placement maps so placement saves never evict other store writes.
#[cfg(windows)]
static PLACEMENT_WRITES: rgx::BoundedPool = rgx::BoundedPool::new(1, 1);

/// Armed global hotkey guard (dropped to unregister before installing a replacement).
#[allow(dead_code)]
enum Arm {
    Tap(Hook),
    Combo(Combo),
}

impl Arm {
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

/// Latency sparkline width in characters (dropped first on narrow windows).
const SPARK_COLUMNS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waiting {
    Idle,
    Answer,
}

/// Completed preview read (`Asked` updates the pane; `Ahead` only populates cache).
#[derive(Debug)]
enum PreviewReply {
    Asked {
        path: String,
        line: u32,
        preview: Preview,
    },
    Ahead {
        path: String,
        line: u32,
        preview: Preview,
    },
    /// Result of an off-thread `Action::CopyContent` read + clipboard copy.
    CopyContent {
        message: String,
    },
    Rgy {
        lines: Vec<String>,
    },
}

/// Max prefetched preview entries kept in memory.
const AHEAD_CACHE: usize = 4;

/// Keyed by `(path, line)` because previews open at the matched content line.
#[derive(Debug, Clone)]
struct CachedPreview {
    path: String,
    line: u32,
    preview: Preview,
}

/// Window-side daemon seam (kept out of `no_std` `rgy_launcher`).
trait WindowSource {
    fn set_session(&mut self, id: u64);

    /// Probe daemon health and pack-store status; returns `false` if worker is dead.
    fn ask_who(&mut self) -> bool;

    /// Send a pre-composed query (tab filters + user text) and current `stars` snapshot.
    fn ask_composed(
        &mut self,
        composed: &rgy_launcher::tabs::Composed,
        limit: usize,
        generation: u64,
        stars: Vec<String>,
    ) -> bool;

    /// Ask the daemon worker for a lightweight match count for `filters` (`Ctrl+N` live badge or `.tabfilter` conflict preview).
    fn ask_preview_count(&mut self, _filters: &str, _token: u64) -> bool {
        false
    }

    fn take(&mut self) -> Option<Reply>;
}

enum Request {
    Who,
    Search {
        composed: rgy_launcher::tabs::Composed,
        limit: usize,
        generation: u64,
        stars: Vec<String>,
    },
    Session(u64),
    PreviewCount {
        filters: String,
        token: u64,
    },
}

enum Reply {
    Who {
        messages: Vec<String>,
        status: Status,
    },
    Search {
        generation: u64,
        answer: Answer,
        status: Status,
    },
    Progress(Phase),
    /// First-phase name results sent before the content pass completes.
    Partial {
        generation: u64,
        answer: Answer,
    },
    PreviewCount {
        token: u64,
        count: usize,
    },
}

/// Background worker trait (seam for slow/scripted test workers).
trait Worker {
    fn answer(&mut self, request: Request) -> Option<Reply>;

    /// Window handle to wake when a reply is queued (`None` in headless tests).
    fn wake(&self) -> Option<usize> {
        None
    }

    /// Called once on the worker thread before the first request for mid-search replies.
    fn attach(&mut self, _replies: Sender<Reply>) {}

    /// Called once after `attach` before the first request; must not block.
    fn start(&mut self) {}
}

/// Owns `DaemonSource` on the worker thread so blocking I/O never touches the UI thread.
struct DaemonWorker {
    source: DaemonSource,
    /// Platform window handle stored as `usize` across threads.
    wake: Option<usize>,
    replies: Option<Sender<Reply>>,
}

impl Worker for DaemonWorker {
    fn attach(&mut self, replies: Sender<Reply>) {
        self.replies = Some(replies);
    }

    /// Kick off background fallback-index prewarm without blocking the worker.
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
                // Apply the star snapshot captured when this request was issued.
                self.source.set_stars(stars);
                // Emit progress phases from inside the search and wake the window immediately.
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
                // Emit first-phase name matches and wake the window before file reads finish.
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
            Request::PreviewCount { filters, token } => {
                let composed = rgy_launcher::tabs::compose(&filters, "");
                let answer = self.source.search_composed(&composed, 100);
                Some(Reply::PreviewCount {
                    token,
                    count: answer.paths.len(),
                })
            }
        }
    }

    fn wake(&self) -> Option<usize> {
        self.wake
    }
}

type ThreadBody = Box<dyn FnOnce() + Send + 'static>;

/// Spawn the daemon worker with an injected thread starter.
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
                // Window dropped its receiver.
                break;
            }
            // Wake the window loop so replies apply immediately instead of waiting for a tick.
            if let Some(hwnd) = worker.wake() {
                crate::platform::backend::window::wake(hwnd);
            }
        }
    });
    let started = start(body).is_ok();
    (outbox, inbox, started)
}

/// Spawn the `rgxy-daemon` worker thread; returns `false` if thread creation failed.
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

/// Channel-backed handle to the daemon worker thread.
struct Daemon {
    outbox: Sender<Request>,
    inbox: Receiver<Reply>,
}

impl Daemon {
    /// Start a daemon worker waking `wake`; returns `(daemon, worker_started)`.
    fn new(source: DaemonSource, wake: Option<usize>) -> (Daemon, bool) {
        // Rebuild the source inside the worker thread so the UI thread never holds its socket.
        let endpoint = source.endpoint().clone();
        let rgx = source.rgx().map(str::to_string);
        let window = source.window();
        let lang = source.lang();
        // Keep one fallback index inside the worker source for the launcher's lifetime.
        let fallback = source.fallback().clone();
        let (outbox, inbox, started) = spawn_worker(move || DaemonWorker {
            source: DaemonSource::with_window(endpoint, rgx, window, lang).with_fallback(fallback),
            wake,
            replies: None,
        });
        (Daemon { outbox, inbox }, started)
    }

    /// Daemon handle with a closed request channel.
    #[cfg(test)]
    fn dead() -> Daemon {
        let (outbox, requests) = channel::<Request>();
        drop(requests);
        let (_answers, inbox) = channel::<Reply>();
        Daemon { outbox, inbox }
    }

    /// Daemon handle backed by a test worker.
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
        let _ = self.outbox.send(Request::Session(id));
    }

    fn ask_who(&mut self) -> bool {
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

    fn ask_preview_count(&mut self, filters: &str, token: u64) -> bool {
        self.outbox
            .send(Request::PreviewCount {
                filters: filters.to_string(),
                token,
            })
            .is_ok()
    }

    fn take(&mut self) -> Option<Reply> {
        self.inbox.try_recv().ok()
    }
}

/// Seam for opening paths or folders without touching the desktop in tests.
type Opener = Box<dyn Fn(&str) -> Result<(), String>>;

/// Seam for exporting settings + stars to a bundle file.
type Exporter = Arc<
    dyn Fn(&rgy_launcher::settings::Settings, &rgy_launcher::stars::Stars) -> Result<String, String>
        + Send
        + Sync,
>;

/// Seam for importing a bundle file.
type Importer = Arc<dyn Fn() -> Result<crate::export::Bundle, String> + Send + Sync>;

/// Settings and stars successfully written by an import.
type Applied = (rgy_launcher::settings::Settings, rgy_launcher::stars::Stars);
/// What a finished job on `WRITES` changes in the model, applied on the window's thread.
type Settled = Box<dyn FnOnce(&mut State) + Send>;
/// What a job's answer changes in the model.
type Then<T> = Box<dyn FnOnce(&mut State, T) + Send>;

/// What a job the write pool never ran says.
const NEVER_RAN: &str = "the launcher's queue of writes was full, and this one was not started";

/// Where the answer of one job on the write pool goes: to the model, once.
struct Answered<T> {
    settled: Sender<Settled>,
    wake: Option<usize>,
    then: Option<Then<T>>,
}

impl<T: Send + 'static> Answered<T> {
    fn give(mut self, answer: T) {
        if let Some(then) = self.then.take() {
            let _ = self
                .settled
                .send(Box::new(move |state| then(state, answer)));
            wake_window(self.wake);
        }
    }
}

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
    CasTheme,
    CasFont,
    CasSyntax,
    Icons,
    CasSkin,
    CasSkinRemove,
    CasSyntaxTokenList,
    CasSyntaxTokenColor(usize),
    CasIconSlotList,
    CasIconSlotValue(rgy_launcher::IconSlot),
    CasDraft,
    TabFilter,
    TabImportConflict,
    TabBatchImport,
    TabProfile,
    ProjectTabs,
    TabUriConfirm,
    Language,
    VisionColor(VisionColorTarget),
    Hotkey,
    TabMenu(usize),
}

/// Pending `.tabfilter` import waiting on user resolution for a duplicate tab or full strip.
#[derive(Debug, Clone)]
struct PendingTabImport {
    source_path: Option<std::path::PathBuf>,
    tab: rgy_launcher::tabs::Tab,
    meta: rgy_launcher::TabMeta,
    duplicate: Option<rgy_launcher::DuplicateMatch>,
    warnings: Vec<String>,
    requires_uri_confirm: bool,
}

/// Snapshot saved while live-previewing a `.cas-theme` skin in `PaletteKind::CasSkin`.
struct CasSkinPreviewOrigin {
    cas_template: String,
    cas_overrides: Vec<(&'static str, rgy_launcher::Rgb)>,
    cas_syntax: rgy_launcher::CasSyntax,
    cas_syntax_overrides: rgy_launcher::CasSyntaxOverrides,
    cas_font: String,
    cas_font_size: u8,
    icons: rgy_launcher::IconConfig,
    resolved_icons: rgy_launcher::ResolvedIcons,
    visual: Option<rgy_launcher::CasSkinVisual>,
}

struct State {
    app: App,
    settings: rgy_launcher::settings::Settings,
    /// Keys locked by `settings.json` (read-only in the panel).
    held: rgy_launcher::Overrides,
    arm: Option<Arm>,
    /// Platform window handle used when re-arming hotkeys and waking the loop.
    hwnd: *mut core::ffi::c_void,
    rows_fit: usize,
    room: u32,
    capturing: Option<Binding>,
    capturing_hotkey: bool,
    preview_tab: rgy_launcher::PreviewTab,
    /// Selectable read-only results box backing the RGXY Calculator preview pane.
    calc_results_box: rgy_launcher::Query,
    calc_results_focused: bool,
    calc_plot_focused: bool,
    calc_scroll: usize,
    calc_plot_expanded: bool,
    calc_plot_height: u16,
    calc_plot_view: rgy_launcher::PlotViewState,
    calc_plot_kind: Option<rgy_launcher::CalcPlotKind>,
    /// The plot's canvas as the window last painted it; the GPU's picture is asked for in that size, and it is `None` until a frame with a plot has been painted.
    calc_plot_size: Option<rgy_launcher::layout::PlotCanvasSize>,
    calc_prelude: String,
    cas_draft_path: Option<std::path::PathBuf>,
    cas_saved_text: String,
    pending_tab_import: Option<PendingTabImport>,
    pending_tab_imports: std::collections::VecDeque<PendingTabImport>,
    pending_tab_batch: Vec<(Option<std::path::PathBuf>, rgy_launcher::ParsedTabEntry)>,
    pending_uri_import: Option<PendingTabImport>,
    tabfilter_entries: Vec<crate::tabfilter_store::SavedPresetItem>,
    tab_profile_entries: Vec<crate::tabfilter_store::TabProfileItem>,
    project_tab_entries: Vec<crate::tabfilter_store::ProjectTabItem>,
    tab_preview_token: u64,
    last_preview_filters: String,
    tab_preview_count: Option<(u64, usize)>,
    cas_last_sheet_text: String,
    /// `None` in tests so store writes never touch the user's file.
    settings_path: Option<std::path::PathBuf>,
    source: Box<dyn WindowSource>,
    clipboard: Box<dyn Fn() -> actions::Clipboard>,
    open: Opener,
    reveal: Opener,
    open_terminal: Opener,
    confirm_delete: bool,
    confirm_clean_cache: bool,
    confirm_defaults: bool,
    confirm_import: bool,
    palette_kind: Option<PaletteKind>,
    palette_touched: bool,
    theme_preview_origin: Option<String>,
    cas_theme_preview_origin: Option<String>,
    cas_font_preview_origin: Option<String>,
    system_fonts: Option<Vec<crate::system_fonts::SystemFont>>,
    cas_syntax_preview_origin: Option<rgy_launcher::CasSyntax>,
    cas_token_preview_origin: Option<rgy_launcher::CasSyntaxOverrides>,
    cas_skin_preview_origin: Option<Box<CasSkinPreviewOrigin>>,
    cas_skin_visual: Option<rgy_launcher::CasSkinVisual>,
    currencies: Option<rgy_launcher::CurrencyTable>,
    icons_preview_origin: Option<String>,
    resolved_icons: rgy_launcher::ResolvedIcons,
    palette_filter: String,
    lang_saved: Option<Option<Lang>>,
    vision_saved: Option<VisionPrefs>,
    last_backdrop_pixels: Vec<rgy_launcher::Rgb>,
    last_backdrop: Option<rgy_launcher::BackdropAnalysis>,
    backdrop_banner_dismissed: bool,
    waiting: Waiting,
    ask_daemon: bool,
    in_flight: bool,
    index_phase: Option<Phase>,
    generation: u64,
    retry: u64,
    rows_query: Option<String>,
    meter: LatencyMeter,
    status: Status,
    note: Option<String>,
    notes: Receiver<String>,
    note_tx: Sender<String>,
    applied: Receiver<Applied>,
    applied_tx: Sender<Applied>,
    settled: Receiver<Settled>,
    settled_tx: Sender<Settled>,
    /// The pool that writes for this window: the launcher's one global pool, where the newest of the whole-state writes lands last.
    writes: &'static rgx::BoundedPool,
    /// Replies from off-thread preview reads (avoids blocking UI on slow shares).
    previews: Receiver<PreviewReply>,
    preview_tx: Sender<PreviewReply>,
    preview_pending: Option<(String, u32)>,
    preview_path: Option<String>,
    history: History,
    usage_path: Option<std::path::PathBuf>,
    stars: rgy_launcher::stars::Stars,
    stars_path: Option<std::path::PathBuf>,
    /// True on first run when no stores exist yet and the Windows service is installed.
    first_index: bool,
    stores_absent: bool,
    /// Async Windows service check so `reg.exe` never stalls startup.
    service_said: Receiver<bool>,
    daemon_starter: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    daemon_said: Receiver<String>,
    daemon_said_tx: Sender<String>,
    daemon_stopper: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    /// Local fallback index blob path (`None` if no local root or in tests).
    index_blob: Option<std::path::PathBuf>,
    /// Optional Windows service index path (`%ProgramData%\rgy\<digest>.idx`), checked read-only for display and age without redirecting delete/sync.
    index_service_blob: Option<std::path::PathBuf>,
    index_deleter: Arc<dyn Fn() -> Result<crate::index_info::Deleted, String> + Send + Sync>,
    cache_cleaner: Arc<dyn Fn() -> Result<crate::index_info::OrphanReport, String> + Send + Sync>,
    /// Cached `(orphan_count, orphan_bytes)` refreshed on startup/notes/F5 (never per frame).
    orphan_caches: (usize, u64),
    index_syncer: Arc<dyn Fn() -> Result<u64, String> + Send + Sync>,
    index_built: Option<u64>,
    ahead: Option<(String, u32)>,
    ahead_cache: Vec<CachedPreview>,
    answer_partial: bool,
    exporter: Exporter,
    importer: Importer,
    daemon_note: bool,
    queries_path: Option<std::path::PathBuf>,
    lang: Lang,
    editing: Option<(Setting, rgy_launcher::Query)>,
    said: Vec<String>,
    custom_themes: Vec<(String, rgy_launcher::Theme)>,
    system_light: bool,
    open_editor: Opener,
}

impl State {
    /// Whether the composed query requires a search reply.
    fn waiting_for(&self) -> Waiting {
        // Check composed query so tabs with preset filters still search on an empty input.
        if self.app.composed().as_text().is_empty() {
            Waiting::Idle
        } else {
            Waiting::Answer
        }
    }

    /// `/daemon`: run `rgy-autostart install` on `WRITES` and report its output via `daemon_said`.
    fn start_daemon(&mut self) {
        self.app
            .set_warnings(vec![Text::for_lang(self.lang).daemon_starting.to_string()]);
        let starter = Arc::clone(&self.daemon_starter);
        let lang = self.lang;
        let said = self.daemon_said_tx.clone();
        let wake = wake_arg(self.hwnd);
        self.writes.submit(Box::new(move || {
            let message = match starter() {
                Ok(said) => said,
                Err(reason) => format!("{} {reason}", Text::for_lang(lang).daemon_start_refused),
            };
            let _ = said.send(message);
            wake_window(wake);
        }));
    }

    /// Does `job` on the write pool and, when it has answered, gives the answer to `then` on the window's thread.
    fn settle<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> Result<T, String> + Send + 'static,
        unfinished: &str,
        then: impl FnOnce(&mut State, Result<T, String>) + Send + 'static,
    ) {
        let unfinished = unfinished.to_string();
        // Answered once, by whichever of the two runs: the job, or the pool's word that it never will.
        let answered = Arc::new(std::sync::Mutex::new(Some(Answered {
            settled: self.settled_tx.clone(),
            wake: wake_arg(self.hwnd),
            then: Some(Box::new(then)),
        })));
        let finished = Arc::clone(&answered);
        let never = answered;
        self.writes.submit_or(
            Box::new(move || {
                let outcome = job();
                if let Some(answered) = finished.lock().ok().and_then(|mut slot| slot.take()) {
                    answered.give(outcome);
                }
            }),
            Some(Box::new(move || {
                if let Some(answered) = never.lock().ok().and_then(|mut slot| slot.take()) {
                    answered.give(Err(unfinished.to_string()));
                }
            })),
        );
    }

    /// Save the query that produced the displayed rows (`rows_query`) on `WRITES`.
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
        self.writes.submit(Box::new(move || {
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

    /// Record an opened path in MRU history and persist on `WRITES`.
    fn record_use(&mut self, path: &str) {
        self.history.record(path, mru::now());
        let lang = self.lang;
        // Persist on the single-worker `WRITES` pool so store locks never stall the UI.
        let Some(file) = self.usage_path.clone() else {
            return;
        };
        let history = self.history.clone();
        let notes = self.note_tx.clone();
        let wake = wake_arg(self.hwnd);
        self.writes.submit(Box::new(move || {
            // Keep in-memory history even if saving fails; surface the error to the user.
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

    /// Toggle star on marked rows (or selected row), sync preview badge, and save on `WRITES`.
    fn toggle_star(&mut self) {
        if self.app.marked_count() > 0 {
            let paths = self.app.marked_paths().to_vec();
            let indices: Vec<Option<usize>> = {
                let index_by_path: std::collections::HashMap<&str, usize> = self
                    .app
                    .results()
                    .items()
                    .iter()
                    .enumerate()
                    .map(|(i, row)| (row.path.as_str(), i))
                    .collect();
                paths
                    .iter()
                    .map(|p| index_by_path.get(p.as_str()).copied())
                    .collect()
            };
            let mut last = None;
            for (path, idx_opt) in paths.iter().zip(indices) {
                let starred = if let Some(idx) = idx_opt {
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

    /// Update the open preview's star flag when its full path matches `path`.
    fn follow_the_star(&mut self, path: &str, starred: bool) {
        if self.preview_path.as_deref() == Some(path) {
            self.app.set_preview_starred(starred);
        }
    }

    /// Show a status notice naming the starred/unstarred path.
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

    /// Persist the full star set on `WRITES` (latest write wins).
    fn save_stars(&self) {
        let Some(file) = self.stars_path.clone() else {
            return;
        };
        let stars = self.stars.clone();
        let lang = self.lang;
        let notes = self.note_tx.clone();
        let wake = wake_arg(self.hwnd);
        self.writes.submit(Box::new(move || {
            if let Err(reason) = crate::stars::save(&file, &stars) {
                // Keep in-memory stars on write failure, but notify the user.
                let message = Text::for_lang(lang)
                    .history_not_saved
                    .replace("{reason}", &reason.to_string());
                eprintln!("rgxy: {message}");
                let _ = notes.send(message);
                wake_window(wake);
            }
        }));
    }

    /// Run `daemon_stopper` (`rgy-autostart stop --all`) on `WRITES` and post the result as a note.
    fn stop_daemon(&mut self) {
        let stopper = Arc::clone(&self.daemon_stopper);
        let notes = self.note_tx.clone();
        let wake = wake_arg(self.hwnd);
        self.writes.submit(Box::new(move || {
            let message = match stopper() {
                Ok(said) => said,
                Err(reason) => reason,
            };
            let _ = notes.send(message);
            wake_window(wake);
        }));
    }

    /// Run `index_deleter` on `WRITES` and post the result as a note.
    fn delete_index(&mut self) {
        let deleter = Arc::clone(&self.index_deleter);
        let notes = self.note_tx.clone();
        let lang = self.lang;
        let wake = wake_arg(self.hwnd);
        self.writes.submit(Box::new(move || {
            let text = Text::for_lang(lang);
            let message: String = match deleter() {
                Ok(deleted) => deleted.sentence(text),
                Err(reason) => rgy_launcher::text::fill(text.index_delete_failed, &[&reason]),
            };
            let _ = notes.send(message);
            wake_window(wake);
        }));
    }

    /// Run `cache_cleaner` on `WRITES` and post the result as a note.
    fn clean_cache(&mut self) {
        let cleaner = Arc::clone(&self.cache_cleaner);
        let notes = self.note_tx.clone();
        let lang = self.lang;
        let wake = wake_arg(self.hwnd);
        self.writes.submit(Box::new(move || {
            let message = match cleaner() {
                Ok(report) if report.indexes == 0 => {
                    rgy_launcher::text::clean_cache_none(lang).to_string()
                }
                Ok(report) => rgy_launcher::text::clean_cache_done(
                    lang,
                    report.indexes,
                    report.files,
                    &rgy_launcher::settings::size_text(report.bytes),
                ),
                Err(reason) => rgy_launcher::text::clean_cache_failed(lang, &reason),
            };
            let _ = notes.send(message);
            wake_window(wake);
        }));
    }

    /// Run `index_syncer` on `WRITES` and post the new entry count as a note.
    fn sync_index(&mut self) {
        let syncer = Arc::clone(&self.index_syncer);
        let notes = self.note_tx.clone();
        let lang = self.lang;
        let wake = wake_arg(self.hwnd);
        self.writes.submit(Box::new(move || {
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

    /// Export the live panel settings and session stars on `WRITES`.
    fn export_bundle(&mut self) {
        let exporter = Arc::clone(&self.exporter);
        let settings = self.settings.clone();
        let stars = self.stars.clone();
        let notes = self.note_tx.clone();
        let lang = self.lang;
        let wake = wake_arg(self.hwnd);
        self.writes.submit(Box::new(move || {
            let text = Text::for_lang(lang);
            let message = match exporter(&settings, &stars) {
                Ok(path) => exported_sentence(text, lang, &path, stars.len()),
                Err(reason) => text.settings_not_saved.replace("{reason}", &reason),
            };
            let _ = notes.send(message);
            wake_window(wake);
        }));
    }

    /// Import the bundle on `WRITES` (parses fully before writing).
    fn import_bundle(&mut self) {
        let importer = Arc::clone(&self.importer);
        let notes = self.note_tx.clone();
        let applied = self.applied_tx.clone();
        let lang = self.lang;
        let settings_path = self.settings_path.clone();
        let stars_path = self.stars_path.clone();
        let held = self.held.clone();
        let wake = wake_arg(self.hwnd);
        self.writes.submit(Box::new(move || {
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
                            // Send applied state even with held-key caveats, since stores were written (S3).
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

fn exported_sentence(text: &Text, lang: Lang, path: &str, stars: usize) -> String {
    let counted = rgy_launcher::counted(stars as u64, lang, text.star_one, text.star_many);
    text.settings_exported
        .replace("{path}", path)
        .replace("{}", &counted)
}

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

/// Run the launcher window loop until quit.
pub fn run(
    source: DaemonSource,
    options: &Options,
    settings: &rgy_launcher::settings::Settings,
    held: rgy_launcher::Overrides,
    settings_note: Option<String>,
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] owns_claim: bool,
) -> Result<(), String> {
    let lang = source.lang();
    // Start-up timing for `--smoke`.
    let started = std::time::Instant::now();
    let mut window = Window::new("rgxy")?.with_lang(lang);
    // Apply theme and anchor before first paint.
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
    // Warn if user overrides break contrast (built-ins pass the gate) (V10).
    let override_note = rgy_launcher::theme::override_legibility_note(
        overlay_theme,
        rgy_launcher::text::Text::for_lang(lang).theme_override_hard_to_read,
    );
    window.set_colours(overlay_theme, settings.overlay.alpha);
    window.set_anchor(settings.overlay.x, settings.overlay.y);
    let mut refused = None;
    let mut arm = None;
    #[cfg(target_os = "linux")]
    let desktop = crate::desktop_env::detect();
    #[cfg(target_os = "linux")]
    let cosmic_shortcut_bound =
        desktop == crate::desktop_env::Desktop::Cosmic && crate::cosmic_shortcut::is_registered();
    #[cfg(target_os = "linux")]
    let kde_shortcut_bound =
        desktop == crate::desktop_env::Desktop::Kde && crate::kde_shortcut::is_registered();
    #[cfg(target_os = "linux")]
    let native_de_shortcut_bound = cosmic_shortcut_bound || kde_shortcut_bound;
    #[cfg(target_os = "linux")]
    let wayland_portal_supported = desktop.supports_global_shortcuts_portal();
    #[cfg(not(target_os = "linux"))]
    let native_de_shortcut_bound = false;
    #[cfg(not(target_os = "linux"))]
    let wayland_portal_supported = true;

    // Skip X11 hotkey grab on Wayland (compositor owns keys) and when a native KDE/COSMIC
    // command shortcut (`rgxy --toggle`) is already registered (avoids false BadAccess / double-toggle).
    if options.hook && !crate::wayland::is_wayland_session() && !native_de_shortcut_bound {
        match Arm::of(window.hwnd(), &settings.overlay.hotkey) {
            Ok(armed) => arm = Some(armed),
            Err(reason) => {
                // Surface refusal in the UI as well since GUI launches have no stderr.
                #[allow(unused_mut)]
                let mut message = Text::for_lang(lang)
                    .hotkey_not_installed
                    .replace("{reason}", &reason.to_string());
                #[cfg(target_os = "linux")]
                if desktop == crate::desktop_env::Desktop::Kde
                    && reason.contains("another program already holds the key")
                {
                    let hint = match lang {
                        Lang::Portuguese => {
                            " (no KDE o KRunner usa Alt+Space; escolha outra tecla nas Configurações ou execute `rgxy --register-shortcut alt+space`)"
                        }
                        _ => {
                            " (on KDE, KRunner owns Alt+Space; pick another key in Settings or run `rgxy --register-shortcut alt+space`)"
                        }
                    };
                    message.push_str(hint);
                }
                eprintln!("rgxy: {message}");
                refused = Some(message);
            }
        }
    }

    let usage_path = mru::store_path();
    let (history, memory_note) = memory(usage_path.as_deref(), lang);
    let queries_path = crate::queries::store_path();
    let (queries, queries_note) = queries_memory(queries_path.as_deref(), lang);
    let stars_path = crate::stars::store_path();
    let (stars, stars_note) = stars_memory(stars_path.as_deref(), lang);

    // Read fallback index paths before `source` moves into the worker thread.
    let index_blob = source
        .fallback()
        .root()
        .map(rgy_name_core::persist::default_index_path);
    let index_service_blob = index_blob
        .as_deref()
        .and_then(crate::index_info::service_blob);
    let index_root = source.fallback().root().map(std::path::Path::to_path_buf);
    let index_built = index_blob
        .as_deref()
        .map(|local| crate::index_info::pick_readable_blob(local, index_service_blob.as_deref()))
        .as_deref()
        .and_then(rgy_name_core::persist::measure)
        .and_then(|(_root, _entries, _bytes, built)| built);
    let (daemon, worker_started) = Daemon::new(source, Some(window.hwnd() as usize));

    let mut facts: Vec<String> = Vec::new();
    // Raise the window when the hotkey failed so the user isn't stuck with a hidden process.
    let mut open_at_startup = options.show || options.smoke;
    if let Some(message) = refused {
        facts.push(message);
        open_at_startup = true;
    }
    // On Wayland shortcut-launch (no console), show once so the portal verdict is visible (W3).
    if options.hook
        && crate::wayland::is_wayland_session()
        && !native_de_shortcut_bound
        && wayland_portal_supported
    {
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
    for problem in theme_problems {
        facts.push(problem);
    }
    if let Some(message) = override_note {
        facts.push(message);
    }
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
    if window.compositor() == Compositor::Refused {
        facts.push(Text::for_lang(lang).screen_refused_the_surface.to_string());
    }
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
    let program = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("rgxy"));
    let stopper_program = program.clone();
    // Register per-account login entry off the UI thread (multi-account installs lack one).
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
    // Only the single-instance owner registers the Wayland portal hotkey; skip when KDE/COSMIC binds `rgxy --toggle` directly or the DE has no portal.
    #[cfg(target_os = "linux")]
    let _wayland_guard = if owns_claim
        && options.hook
        && crate::wayland::is_wayland_session()
        && !native_de_shortcut_bound
        && wayland_portal_supported
    {
        let notes = note_tx.clone();
        crate::wayland::spawn_global_shortcuts_if_available(
            || {
                let _ = crate::platform::backend::sole::ask_the_running_one_to_toggle();
            },
            settings.overlay.hotkey,
            desktop,
            notes,
            lang,
        );
        Some(WaylandShortcutsGuard)
    } else {
        None
    };
    let daemon_starter: Arc<dyn Fn() -> Result<String, String> + Send + Sync> =
        Arc::new(move || crate::start_daemon::start(&program, lang));
    let delete_program = stopper_program.clone();
    let clean_program = stopper_program.clone();
    let daemon_stopper: Arc<dyn Fn() -> Result<String, String> + Send + Sync> =
        Arc::new(move || stop_the_daemon(&stopper_program, lang));
    let deleter_blob = index_blob.clone();
    let index_deleter: Arc<dyn Fn() -> Result<crate::index_info::Deleted, String> + Send + Sync> =
        Arc::new(move || match deleter_blob.as_deref() {
            Some(blob) => crate::index_info::delete_releasing(
                || stop_index_readers(&delete_program, lang).map(|_| ()),
                blob,
            ),
            // No local index root configured is a no-op, not an error.
            None => Ok(crate::index_info::Deleted::Nothing),
        });
    let cleaner_blob = index_blob.clone();
    let cache_cleaner: Arc<
        dyn Fn() -> Result<crate::index_info::OrphanReport, String> + Send + Sync,
    > = Arc::new(move || match cleaner_blob.as_deref() {
        Some(blob) => crate::index_info::clean_orphans_releasing(
            || stop_index_readers(&clean_program, lang).map(|_| ()),
            blob,
            false,
        ),
        None => Ok(crate::index_info::OrphanReport::default()),
    });
    let orphan_caches = index_blob
        .as_deref()
        .map(crate::index_info::orphan_caches)
        .unwrap_or((0, 0));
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
    let (settled_tx, settled): (Sender<Settled>, Receiver<Settled>) = channel();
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
    // Tell `App` the row counts so panel geometry fits them.
    let mut app = App::new();
    app.set_tabs(settings.tabs.clone());
    app.select_tab(settings.tabs.active());
    app.set_tab_keep_query(settings.tab_keep_query);
    app.set_sort(settings.list_sort);
    app.set_symlinks(settings.symlinks);
    app.set_cloud(settings.cloud);
    app.set_settings_rows(settings.rows().len());
    app.set_help_rows(rgy_launcher::help::row_count(&settings.bindings));
    app.set_queries(queries);
    // Read work-area height at 100% scale; zoom divides it later.
    let room = window.work_area_height();
    let rows_fit = rgy_launcher::app::rows_that_fit(room_at_zoom(room, settings.overlay.zoom));
    // Check Windows service presence off the startup path: measured 2026-12-15, a `reg.exe` held by Windows servicing hung startup for minutes.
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
    rgy_search_ui::preview::apply_adapter_policy(settings.adapter_policy.name());
    let settings_path = crate::settings_store::store_path();
    let calc_prelude = settings_path
        .as_ref()
        .and_then(|p| p.parent())
        .map(|dir| dir.join("calc.rgy"))
        .and_then(|path| std::fs::read(&path).ok())
        .map(|bytes| {
            let capped = &bytes[..bytes.len().min(64 * 1024)];
            String::from_utf8_lossy(capped).into_owned()
        })
        .unwrap_or_default();
    let mut state = State {
        app,
        settings: settings.clone(),
        held,
        arm,
        hwnd: window.hwnd(),
        room,
        rows_fit,
        capturing: None,
        capturing_hotkey: false,
        preview_tab: rgy_launcher::PreviewTab::Content,
        calc_results_box: rgy_launcher::Query::new(),
        calc_results_focused: false,
        calc_plot_focused: false,
        calc_scroll: 0,
        calc_plot_expanded: false,
        calc_plot_height: 0,
        calc_plot_view: rgy_launcher::PlotViewState::default(),
        calc_plot_kind: None,
        calc_plot_size: None,
        calc_prelude,
        cas_draft_path: None,
        cas_saved_text: String::new(),
        pending_tab_import: None,
        pending_tab_imports: std::collections::VecDeque::new(),
        pending_tab_batch: Vec::new(),
        pending_uri_import: None,
        tabfilter_entries: Vec::new(),
        tab_profile_entries: Vec::new(),
        project_tab_entries: Vec::new(),
        tab_preview_token: 0,
        last_preview_filters: String::new(),
        tab_preview_count: None,
        cas_last_sheet_text: String::new(),
        settings_path,
        source: Box::new(daemon),
        clipboard: Box::new(actions::paste_text),
        open: Box::new(move |path: &str| actions::open(path, lang)),
        reveal: Box::new(move |path: &str| actions::reveal(path, lang)),
        open_terminal: Box::new(move |path: &str| actions::open_terminal(path, lang)),
        confirm_delete: false,
        confirm_clean_cache: false,
        confirm_defaults: false,
        confirm_import: false,
        palette_kind: None,
        palette_touched: false,
        theme_preview_origin: None,
        cas_theme_preview_origin: None,
        cas_font_preview_origin: None,
        system_fonts: None,
        cas_syntax_preview_origin: None,
        cas_token_preview_origin: None,
        cas_skin_preview_origin: None,
        cas_skin_visual: crate::cas_skins::load_active_visual(
            crate::cas_skins::skins_dir().as_deref(),
        ),
        currencies: crate::currencies::load_cached().map(|(table, _)| table),
        icons_preview_origin: None,
        resolved_icons: crate::custom_icons::resolve_icons(
            &settings.icons,
            crate::custom_icons::icons_dir().as_deref(),
        ),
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
        index_service_blob,
        index_deleter,
        cache_cleaner,
        orphan_caches,
        index_syncer,
        index_built,
        ahead: None,
        ahead_cache: Vec::new(),
        answer_partial: false,
        exporter,
        importer,
        applied,
        applied_tx,
        settled,
        settled_tx,
        writes: &WRITES,
        custom_themes,
        system_light,
        open_editor: Box::new(crate::editor::launch),
    };

    state.app.set_width(settings.overlay.width);
    state
        .app
        .set_visible_rows(settings.overlay.rows.min(state.rows_fit as u32) as usize);

    let adaptive_on = state.settings.adaptive_backdrop != AdaptiveMode::Off;
    window.set_backdrop_sampling(adaptive_on);
    if open_at_startup {
        state.app.show();
        state.source.set_session(state.app.session());
        // Show window before waiting on the daemon so startup never stalls.
        state.waiting = state.waiting_for();
        if adaptive_on {
            let pixels = window.sample_backdrop();
            let _ = handle(&mut state, Event::Backdrop(pixels));
        }
        let mut targets = options.import_tabs.clone();
        for dir in &options.import_tab_dirs {
            if let Ok(paths) =
                crate::tabfilter_store::collect_tabs_from_dir(std::path::Path::new(dir))
            {
                for p in paths {
                    targets.push(p.to_string_lossy().into_owned());
                }
            }
        }
        if !targets.is_empty() {
            let mut tf_targets = Vec::new();
            for target in targets {
                if rgy_launcher::has_cas_theme_ext(&target) {
                    let _ = cas_skin_import_from_path(&mut state, std::path::Path::new(&target));
                } else if rgy_launcher::has_cas_draft_ext(&target) {
                    let _ = cas_load_from_path(&mut state, std::path::Path::new(&target));
                } else {
                    tf_targets.push(target);
                }
            }
            if !tf_targets.is_empty() {
                let _ = tabfilter_import_many_targets(&mut state, &tf_targets);
            }
        }
        let layout = paint_layout(&state);
        window.set_view(view(&state));
        window.resize(layout.width as i32, layout.height() as i32);
        window.show();
        // `--smoke` exits right after the first frame is shown.
        if options.smoke {
            println!("window up in {} ms", started.elapsed().as_millis());
            return Ok(());
        }
    }

    window.pump(|event| handle(&mut state, event))
}

/// Load starred paths; missing file is empty, unreadable file returns a note.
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

fn stop_args() -> &'static [&'static str] {
    &["stop", "--all"]
}

/// Stop `searchd` (service + installation daemons via `rgy-autostart stop --all`) and, on Windows, end the remaining reader processes of THIS installation -- the
pub(crate) fn stop_index_readers(program: &std::path::Path, lang: Lang) -> Result<String, String> {
    let daemon_res = stop_the_daemon(program, lang);
    #[cfg(windows)]
    {
        let me = std::process::id();
        let dir = program.parent().map(|dir| dir.display().to_string());
        let readers = match dir {
            Some(dir) => rgy_autostart::windows::images()
                .into_iter()
                .filter(|(pid, image)| {
                    *pid != me && crate::index_info::is_installation_reader(image, &dir)
                })
                .map(|(pid, _)| pid)
                .collect::<Vec<_>>(),
            None => Vec::new(),
        };
        for pid in readers {
            let _ = rgy_autostart::windows::terminate(pid);
        }
    }
    daemon_res
}

/// Stop the daemon via the sibling `rgy-autostart` tool.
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
        // No administrator to ask here: what the tool said is the answer.
        return Err(crate::escalate::refused(
            lang,
            &crate::start_daemon::said(&output),
        ));
    }
    // Elevated child has no redirected stdout pipe, so poll `verify_freed`.
    if run_elevated(&tool, stop_args()).is_err() {
        // Elevation was dismissed or refused; report the manual command.
        return Err(format!(
            "{} {}",
            words.elevation_refused,
            crate::escalate::manual_command_sentence(lang)
        ));
    }
    let freed = verify_freed(program, STOP_PATIENCE);
    Ok(crate::escalate::outcome(&freed, false, lang))
}

/// Max wait polling `verify_freed` after an elevated stop.
pub(crate) const STOP_PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);

/// Poll interval for `verify_freed`.
const STOP_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// Run `tool` elevated via PowerShell `runas` (no direct `ShellExecuteW` binding here).
#[cfg(windows)]
pub(crate) fn run_elevated(
    tool: &std::path::Path,
    args: &[&str],
) -> Result<std::process::ExitStatus, String> {
    let elevated = crate::escalate::elevated_args(tool, args);
    let borrowed: Vec<&str> = elevated.iter().map(String::as_str).collect();
    // `-NonInteractive` avoids hanging on stdin with no console.
    let output = crate::start_daemon::run(std::path::Path::new("powershell.exe"), &borrowed)?;
    if output.status.success() {
        Ok(output.status)
    } else {
        Err(crate::start_daemon::said(&output))
    }
}

#[cfg(not(windows))]
pub(crate) fn run_elevated(
    _tool: &std::path::Path,
    _args: &[&str],
) -> Result<std::process::ExitStatus, String> {
    Err(String::new())
}

/// Poll service state and installation `searchd` processes until freed or `patience` elapses.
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

/// Read `rgy-searchd` service state and `searchd` processes under this install dir.
#[cfg(windows)]
fn measure(program: &std::path::Path) -> Freed {
    use rgy_autostart::windows::ServiceState;
    // Treat `None` (absent or unreadable) as not proven stopped.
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

#[cfg(not(windows))]
fn measure(_program: &std::path::Path) -> Freed {
    Freed::unstoppable()
}

/// Load MRU history; missing file is empty, unreadable file returns a note.
fn memory(path: Option<&std::path::Path>, lang: Lang) -> (History, Option<String>) {
    let Some(path) = path else {
        return (History::new(), None);
    };
    match mru::load(path) {
        Ok(history) => (history, None),
        Err(err) => {
            let message = mru::read_error(&err, lang);
            eprintln!("rgxy: {message}");
            (History::new(), Some(message))
        }
    }
}

/// Load query history; missing file is empty, unreadable file returns a note.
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

/// Revert temporary theme preview, autosave any non-empty CAS sheet, hide the model, and return `Control::Hide`.
fn hide_window(state: &mut State) -> Control {
    if state.settings_path.is_some() && active_calc_sheet(state).is_some() {
        let body = state.app.query().text();
        if !body.trim().is_empty()
            && let Some(dir) = crate::cas_drafts::drafts_dir(state.settings_path.as_deref())
        {
            // Written on `WRITES`: getting out of the user's way does not wait on the disk.
            let path = dir.join(".last-session.txt");
            let body = body.to_string();
            state.writes.submit(Box::new(move || {
                let _ = crate::cas_drafts::save_plain_text(&path, &body);
            }));
        }
    }
    revert_theme_preview(state);
    close_preview_clean(state);
    state.app.hide();
    state.waiting = Waiting::Idle;
    Control::Hide
}

fn handle(state: &mut State, event: Event) -> Control {
    let mut noted = take_notes(state);
    noted |= take_applied(state);
    noted |= take_settled(state);
    let previewed = take_preview(state);
    let answered = apply_reply(state);
    // Apply `/daemon` output after search replies.
    noted |= take_daemon_said(state);
    noted |= take_service_fact(state);
    // Prefetch next row on ticks (not keystrokes) so held arrows don't flood `PREVIEWS`.
    if matches!(&event, Event::Tick) {
        prefetch_ahead(state);
    }
    let control = match event {
        Event::FocusLost => {
            if state.settings.keep_open
                || state.app.mode() == Mode::Settings
                || (state.settings.cas_keep_open && active_calc_sheet(state).is_some())
                || state.settings.tabs.current().keep_open
                || !state.app.is_visible()
            {
                Control::None
            } else {
                hide_window(state)
            }
        }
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
                    sync_palette(state);
                }
                state.source.set_session(state.app.session());
                // Show immediately; daemon reply arrives asynchronously into the open window.
                state.waiting = state.waiting_for();
                state.ask_daemon = true;
                show(state)
            } else {
                // In-flight reply stays queued and applies if still matching when reopened.
                hide_window(state)
            }
        }
        Event::Show => {
            // Tray double-click emits Show (not Toggle) so it never hides on the second click.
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
                sync_palette(state);
                state.source.set_session(state.app.session());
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
        Event::OpenTabFilter(path) => {
            let is_cas =
                rgy_launcher::has_cas_theme_ext(&path) || rgy_launcher::has_cas_draft_ext(&path);
            prepare_external_import_ui(state, !is_cas);
            if rgy_launcher::has_cas_theme_ext(&path) {
                let _ = cas_skin_import_from_path(state, std::path::Path::new(&path));
            } else if rgy_launcher::has_cas_draft_ext(&path) {
                let _ = cas_load_from_path(state, std::path::Path::new(&path));
            } else {
                let _ = tabfilter_import_many_targets(state, &[path]);
            }
            show(state)
        }
        Event::DropPath(path) => handle_drop_paths(state, vec![path]),
        Event::DropPaths(paths) => handle_drop_paths(state, paths),
        Event::Key(key) => on_key(state, key),
        Event::Mouse(mouse) => on_mouse(state, mouse),
        Event::Tick => tick(state),
        Event::Wake => {
            // Reply was drained above; dispatch any queued query immediately.
            if state.waiting != Waiting::Idle && !state.in_flight {
                return tick(state);
            }
            Control::None
        }
        Event::Resize => paint(state),
        Event::PlotCanvas(size) => {
            // The picture has said how large the plot's canvas is.
            state.calc_plot_size = size;
            if state.settings.calc_plot_gpu {
                paint(state)
            } else {
                Control::None
            }
        }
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
        Event::Quit => {
            // A write still in the queue when the process ends is a write the user was told was on its way; the pool gets a moment to finish.
            state.writes.wait_idle(std::time::Duration::from_secs(2));
            Control::Quit
        }
    };
    if (answered || previewed || (noted && state.app.is_visible()))
        && matches!(control, Control::None)
    {
        return paint(state);
    }
    control
}

/// Drain `/daemon` output; cleared when the daemon connects.
fn take_daemon_said(state: &mut State) -> bool {
    let mut changed = false;
    while let Ok(message) = state.daemon_said.try_recv() {
        state.note = Some(message);
        state.daemon_note = true;
        changed = true;
    }
    changed
}

/// Combine async Windows service check with `stores_absent` for first-run wording.
fn take_service_fact(state: &mut State) -> bool {
    let mut changed = false;
    while let Ok(service) = state.service_said.try_recv() {
        state.first_index = state.stores_absent && service;
        changed = true;
    }
    changed
}

/// Apply what the jobs on `WRITES` changed, in the order they finished.
fn take_settled(state: &mut State) -> bool {
    let mut settled = false;
    while let Ok(apply) = state.settled.try_recv() {
        apply(state);
        settled = true;
    }
    settled
}

/// Drain background notes (latest wins) and refresh the cached index stamp.
fn take_notes(state: &mut State) -> bool {
    let mut heard = false;
    while let Ok(message) = state.notes.try_recv() {
        state.note = Some(message);
        heard = true;
    }
    // Re-stat the index sidecar only when a note arrives, never per frame.
    if heard {
        refresh_index(state);
    }
    heard
}

/// Apply imported bundle state after `WRITES` succeeded and reload held keys.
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
        .set_help_rows(rgy_launcher::help::row_count(&state.settings.bindings));
    state.app.set_tabs(state.settings.tabs.clone());
    state.app.select_tab(state.settings.tabs.active());
    state.app.set_tab_keep_query(state.settings.tab_keep_query);
    state.app.set_sort(state.settings.list_sort);
    state.app.set_symlinks(state.settings.symlinks);
    state.app.set_cloud(state.settings.cloud);
    state.app.set_width(state.settings.overlay.width);
    state.app.set_settings_rows(state.settings.rows().len());
    rearm(state);
    // Queue another question after the current one completes (without clobbering `state.in_flight` if a query is already in progress).
    state.ask_daemon = true;
    true
}

/// Drain preview replies; drop stale `Asked` replies and keep `Ahead` only while its key matches the selected or next row.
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
                // Re-check star state now in case the user toggled it during the read.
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
            PreviewReply::Rgy { lines } => {
                state.preview_path = None;
                state.preview_tab = rgy_launcher::PreviewTab::Inspect;
                state.app.set_preview(Preview {
                    title: rgy_launcher::text::action_rgy_label(state.lang).to_string(),
                    lines,
                    start_line: 0,
                    tab: rgy_launcher::PreviewTab::Inspect,
                    ..Preview::default()
                });
                applied = true;
            }
        }
    }
    applied
}

fn is_ahead_of_the_selection(state: &State, key: &(String, u32)) -> bool {
    selected_row(state).as_ref() == Some(key) || next_row(state).as_ref() == Some(key)
}

fn selected_row(state: &State) -> Option<(String, u32)> {
    let results = state.app.results();
    let index = results.selected()?;
    let row = results.items().get(index)?;
    Some((row.path.clone(), row.line))
}

fn next_row(state: &State) -> Option<(String, u32)> {
    let results = state.app.results();
    let index = results.selected()?;
    let row = results.items().get(index + 1)?;
    Some((row.path.clone(), row.line))
}

/// Insert prefetched preview (deduped by key), evicting oldest past `AHEAD_CACHE`.
fn remember_ahead(state: &mut State, preview: CachedPreview) {
    state
        .ahead_cache
        .retain(|cached| !(cached.path == preview.path && cached.line == preview.line));
    state.ahead_cache.push(preview);
    while state.ahead_cache.len() > AHEAD_CACHE {
        state.ahead_cache.remove(0);
    }
}

/// Shared preview reader for both `Ctrl+P` and prefetch.
fn read_preview(path: &str, lang: Lang, line: u32) -> Preview {
    read_preview_tab(path, lang, line, rgy_launcher::PreviewTab::Content)
}

fn read_preview_tab(path: &str, lang: Lang, line: u32, tab: rgy_launcher::PreviewTab) -> Preview {
    let mut preview = rgy_search_ui::preview::of_tab(path, lang, line, tab);
    if tab == rgy_launcher::PreviewTab::Content {
        preview.details = details_of(path, lang);
    }
    preview
}

/// Prefetch the next row (at most one job in flight).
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

fn take_ahead(state: &mut State, path: &str, line: u32) -> Option<Preview> {
    let at = state
        .ahead_cache
        .iter()
        .position(|cached| cached.path == path && cached.line == line)?;
    let cached = state.ahead_cache.remove(at);
    if state.ahead.as_ref() == Some(&(path.to_string(), line)) {
        state.ahead = None;
    }
    Some(cached.preview)
}

/// Re-read the index build timestamp and orphan cache counts from disk (never called per frame).
fn refresh_index(state: &mut State) {
    state.index_built = state
        .index_blob
        .as_deref()
        .map(|local| {
            crate::index_info::pick_readable_blob(local, state.index_service_blob.as_deref())
        })
        .as_deref()
        .and_then(rgy_name_core::persist::measure)
        .and_then(|(_root, _entries, _bytes, built)| built);
    state.orphan_caches = state
        .index_blob
        .as_deref()
        .map(crate::index_info::orphan_caches)
        .unwrap_or((0, 0));
}

/// Index age in seconds (saturates at 0 if clock precedes build stamp).
fn index_age(state: &State) -> Option<u64> {
    let built = state.index_built?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(now.saturating_sub(built))
}

/// Format preview metadata (`size · mtime · kind`); returns empty on stat error.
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

fn on_key(state: &mut State, key: Key) -> Control {
    if state.capturing.is_some() {
        return capture(state, key);
    }
    if state.capturing_hotkey {
        return capture_hotkey(state, key);
    }

    if state.app.mode() == Mode::Help {
        return help_key(state, key);
    }

    if state.app.mode() == Mode::Settings {
        return settings_key(state, key);
    }

    if state.app.mode() == Mode::NewTab {
        return new_tab_key(state, key);
    }

    if state.app.mode() == Mode::Context {
        return context_key(state, key);
    }

    if state.app.mode() == Mode::Menu {
        return menu_key(state, key);
    }

    if state.app.mode() == Mode::Palette {
        return palette_key(state, key);
    }

    // Active RGXY Calculator selectable results box owns navigation/selection/copy keys.
    if state.calc_results_focused && active_calc_sheet(state).is_some() {
        let copy_calc_box = |state: &mut State| -> Control {
            let sheet = active_calc_sheet(state);
            let value =
                if let Some(sel) = state.calc_results_box.selected().filter(|s| !s.is_empty()) {
                    sel.to_string()
                } else {
                    let lines = rgy_launcher::query::split_lines(state.calc_results_box.text());
                    let (li, _) =
                        rgy_launcher::query::caret_line_col(&lines, state.calc_results_box.caret());
                    lines
                        .get(li)
                        .map(|l| l.text.to_string())
                        .filter(|s| !s.is_empty())
                        .or_else(|| sheet.map(|s| s.last_value))
                        .unwrap_or_default()
                };
            let message = match actions::copy_path(&value, state.lang) {
                Ok(()) => Text::for_lang(state.lang).text_copied.to_string(),
                Err(reason) => reason,
            };
            state.note = Some(message.clone());
            state.app.set_warnings(vec![message]);
            paint(state)
        };
        match key {
            Key::Tab => {
                state.calc_results_focused = false;
                return paint(state);
            }
            Key::Esc => {
                state.calc_results_focused = false;
                let caret = state.calc_results_box.caret();
                state.calc_results_box.clear_selection();
                state.calc_results_box.set_caret(caret);
                return paint(state);
            }
            Key::CtrlS => return cas_quick_save(state),
            Key::CtrlO | Key::CtrlShiftL => return cas_load_interactive(state),
            Key::CtrlAltEqual | Key::CtrlShiftP => {
                return run_action(state, Action::ToggleKeepOpen);
            }
            Key::CtrlA => {
                state.calc_results_box.select_all();
                return paint(state);
            }
            Key::CtrlC | Key::Enter | Key::CtrlEnter => return copy_calc_box(state),
            Key::Left => {
                state.calc_results_box.left();
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::Right => {
                state.calc_results_box.right();
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::Home => {
                state.calc_results_box.line_home(false);
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::End => {
                state.calc_results_box.line_end(false);
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::CtrlHome => {
                state.calc_results_box.home();
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::CtrlEnd => {
                state.calc_results_box.end();
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::CtrlLeft => {
                state.calc_results_box.word_left();
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::CtrlRight => {
                state.calc_results_box.word_right();
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::ShiftLeft => {
                state.calc_results_box.extend_left();
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::ShiftRight => {
                state.calc_results_box.extend_right();
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::ShiftHome => {
                state.calc_results_box.line_home(true);
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::ShiftEnd => {
                state.calc_results_box.line_end(true);
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::CtrlShiftLeft => {
                state.calc_results_box.extend_word_left();
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::CtrlShiftRight => {
                state.calc_results_box.extend_word_right();
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::PageUp | Key::PageDown => {
                let step = active_calc_sheet(state)
                    .map(|sheet| calc_visible_rows(state, &sheet))
                    .unwrap_or(8) as isize;
                let delta = if key == Key::PageUp { -step } else { step };
                state.calc_results_box.move_line(delta, false);
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::Up => {
                state.calc_results_box.move_line(-1, false);
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::Down => {
                state.calc_results_box.move_line(1, false);
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::ShiftUp => {
                state.calc_results_box.move_line(-1, true);
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::ShiftDown => {
                state.calc_results_box.move_line(1, true);
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::Char(_)
            | Key::ShiftEnter
            | Key::Backspace
            | Key::Delete
            | Key::CtrlV
            | Key::CtrlX
            | Key::CtrlZ
            | Key::CtrlY
            | Key::CtrlShiftZ
            | Key::CtrlU
            | Key::CtrlW
            | Key::CtrlBackspace
            | Key::CtrlDelete => {
                state.calc_results_focused = false;
            }
            _ => return paint(state),
        }
    }

    // Focused CAS plot canvas owns copy/dismiss/tab keys; typing drops focus to the input box.
    if state.calc_plot_focused && active_calc_sheet(state).is_some_and(|s| s.plot.is_some()) {
        match key {
            Key::CtrlC => return cas_plot_copy(state, false),
            Key::CtrlShiftC => return cas_plot_copy(state, true),
            Key::Esc => {
                state.calc_plot_focused = false;
                return paint(state);
            }
            Key::Tab => {
                state.calc_plot_focused = false;
                state.calc_results_focused = true;
                sync_calc_scroll(state);
                return paint(state);
            }
            Key::AltG => {
                state.calc_plot_expanded = !state.calc_plot_expanded;
                state.calc_plot_height = 0;
                sync_calc_scroll(state);
                return paint(state);
            }
            _ => {
                state.calc_plot_focused = false;
            }
        }
    }

    // Active in-preview find bar (`Ctrl+F` while preview is open) owns typing keys even when the daemon is missing (e.g.
    if let Some(preview) = state.app.preview_mut()
        && preview.find_active
    {
        match key {
            Key::Char(c) if !c.is_control() => {
                preview.find_query.push(c);
                preview.recompute_find();
                return paint(state);
            }
            Key::Backspace => {
                preview.find_query.pop();
                preview.recompute_find();
                return paint(state);
            }
            Key::CtrlU | Key::CtrlW | Key::CtrlBackspace => {
                preview.find_query.clear();
                preview.recompute_find();
                return paint(state);
            }
            Key::Enter | Key::Down => {
                preview.next_find(1);
                return paint(state);
            }
            Key::Up | Key::ShiftUp => {
                preview.next_find(-1);
                return paint(state);
            }
            Key::Esc => {
                preview.find_active = false;
                return paint(state);
            }
            _ => return paint(state),
        }
    }

    // Refuse query growth while the daemon is missing, except erase keys, `/`-commands (e.g.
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
                    rgy_launcher::query::pop_archive_query(state.app.query().text()).or_else(|| {
                        rgy_launcher::query::pop_directory_query(state.app.query().text())
                    })
            {
                state.app.select_all();
                state.app.insert_str(&parent);
            } else {
                state.app.backspace();
            }
        }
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
            if active_calc_sheet(state).is_some() && state.app.query().text().contains('\n') {
                state.app.move_line_home(false);
                sync_calc_scroll(state);
            } else {
                state.app.move_home();
            }
            return paint(state);
        }
        Key::End => {
            if active_calc_sheet(state).is_some() && state.app.query().text().contains('\n') {
                state.app.move_line_end(false);
                sync_calc_scroll(state);
            } else {
                state.app.move_end();
            }
            return paint(state);
        }
        // Ctrl+Home/End jump to ends of the result list (plain Home/End move caret) (I11).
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
        Key::ShiftLeft => {
            state.app.extend_left();
            return paint(state);
        }
        Key::ShiftRight => {
            state.app.extend_right();
            return paint(state);
        }
        Key::ShiftHome => {
            if active_calc_sheet(state).is_some() && state.app.query().text().contains('\n') {
                state.app.move_line_home(true);
                sync_calc_scroll(state);
            } else {
                state.app.extend_home();
            }
            return paint(state);
        }
        Key::ShiftEnd => {
            if active_calc_sheet(state).is_some() && state.app.query().text().contains('\n') {
                state.app.move_line_end(true);
                sync_calc_scroll(state);
            } else {
                state.app.extend_end();
            }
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
            if state.app.query().text().contains('\n')
                && (active_calc_sheet(state).is_some() || state.app.results().is_empty())
                && state.app.move_query_line(-1, false)
            {
                sync_calc_scroll(state);
                return paint(state);
            }
            state.app.select_previous();
            refresh_live_preview(state);
            return paint(state);
        }
        Key::Down => {
            if state.app.query().text().contains('\n')
                && (active_calc_sheet(state).is_some() || state.app.results().is_empty())
                && state.app.move_query_line(1, false)
            {
                sync_calc_scroll(state);
                return paint(state);
            }
            state.app.select_next();
            refresh_live_preview(state);
            return paint(state);
        }
        Key::PageUp => {
            if let Some(sheet) = active_calc_sheet(state)
                && (state.app.results().is_empty() || state.calc_results_focused)
            {
                let step = calc_visible_rows(state, &sheet) as isize;
                let _ = state.app.move_query_line(-step, false);
                sync_calc_scroll(state);
            } else if state.app.preview().is_some() {
                state.app.scroll_preview(-8);
            } else {
                state.app.select_page(false);
                refresh_live_preview(state);
            }
            return paint(state);
        }
        Key::PageDown => {
            if let Some(sheet) = active_calc_sheet(state)
                && (state.app.results().is_empty() || state.calc_results_focused)
            {
                let step = calc_visible_rows(state, &sheet) as isize;
                let _ = state.app.move_query_line(step, false);
                sync_calc_scroll(state);
            } else if state.app.preview().is_some() {
                state.app.scroll_preview(8);
            } else {
                state.app.select_page(true);
                refresh_live_preview(state);
            }
            return paint(state);
        }
        Key::Enter | Key::ShiftEnter | Key::CtrlEnter | Key::AltEnter => {
            if active_calc_sheet(state).is_some() {
                let has_files = !is_calc_exclusive(state) && !state.app.results().is_empty();
                match key {
                    Key::Enter if has_files => return run_action(state, Action::Open),
                    Key::Enter | Key::ShiftEnter => {
                        insert_calc_newline(state);
                        return changed(state);
                    }
                    Key::AltEnter if state.settings.newline_key == NewlineKey::AltEnter => {
                        insert_calc_newline(state);
                        return changed(state);
                    }
                    Key::AltEnter if has_files => return run_action(state, Action::OpenEditor),
                    Key::CtrlEnter => return submit_query(state),
                    _ => return Control::None,
                }
            }
            if matches!(key, Key::Enter | Key::AltEnter)
                && !state.app.is_command()
                && let Some(preview) = state.app.preview()
                && preview.tab == rgy_launcher::PreviewTab::Outline
                && let Some(path) = state.preview_path.clone()
                && let Some(target_line) = preview
                    .lines
                    .get(preview.scroll)
                    .and_then(|l| rgy_search_ui::preview::parse_outline_line_number(l))
                    .or_else(|| {
                        preview
                            .lines
                            .iter()
                            .skip(preview.scroll)
                            .find_map(|l| rgy_search_ui::preview::parse_outline_line_number(l))
                    })
            {
                if key == Key::Enter {
                    state.preview_tab = rgy_launcher::PreviewTab::Content;
                    request_preview_tab(
                        state,
                        path,
                        target_line,
                        rgy_launcher::PreviewTab::Content,
                    );
                    return paint(state);
                }
                let opened = if state.settings_path.is_some() {
                    crate::editor::launch_at_line(&path, target_line)
                } else {
                    (state.open_editor)(&path)
                };
                return match opened {
                    Ok(()) => {
                        let control = hide_window(state);
                        state.record_use(&path);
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
                };
            }
            let is_newline = matches!(
                (state.settings.newline_key, key),
                (NewlineKey::ShiftEnter, Key::ShiftEnter)
                    | (NewlineKey::CtrlEnter, Key::CtrlEnter)
                    | (NewlineKey::AltEnter, Key::AltEnter)
                    | (NewlineKey::Enter, Key::Enter)
            );
            if is_newline {
                insert_calc_newline(state);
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
                // Shift+Enter opens parent folder unless assigned as the multiline newline key.
                Key::ShiftEnter if state.settings.newline_key != NewlineKey::ShiftEnter => {
                    return run_action(state, Action::OpenFolder);
                }
                _ => return Control::None,
            }
        }
        Key::CtrlSpace | Key::ShiftDown => {
            if key == Key::ShiftDown
                && state.app.query().text().contains('\n')
                && (active_calc_sheet(state).is_some() || state.app.results().is_empty())
            {
                state.app.move_query_line(1, true);
                sync_calc_scroll(state);
                return paint(state);
            }
            state.app.toggle_mark_selected();
            state.app.select_next();
            refresh_live_preview(state);
            return paint(state);
        }
        Key::ShiftUp => {
            if state.app.query().text().contains('\n')
                && (active_calc_sheet(state).is_some() || state.app.results().is_empty())
            {
                state.app.move_query_line(-1, true);
                sync_calc_scroll(state);
                return paint(state);
            }
            state.app.toggle_mark_selected();
            state.app.select_previous();
            refresh_live_preview(state);
            return paint(state);
        }
        Key::AltM => return run_action(state, Action::ToggleMode),
        Key::AltP => return run_action(state, Action::ToggleSplit),
        Key::AltG => {
            if active_calc_sheet(state).is_some_and(|sheet| sheet.plot.is_some()) {
                state.calc_plot_expanded = !state.calc_plot_expanded;
                state.calc_plot_height = 0;
                sync_calc_scroll(state);
                return paint(state);
            }
            return Control::None;
        }
        Key::CtrlAltEqual | Key::CtrlShiftP => return run_action(state, Action::ToggleKeepOpen),
        Key::CtrlC => {
            if let Some(sheet) = active_calc_sheet(state) {
                let to_copy = state
                    .calc_results_box
                    .selected()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        state
                            .app
                            .query()
                            .selected()
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .unwrap_or(sheet.last_value);
                let message = match actions::copy_path(&to_copy, state.lang) {
                    Ok(()) => Text::for_lang(state.lang).text_copied.to_string(),
                    Err(reason) => reason,
                };
                state.app.set_warnings(vec![message]);
                return paint(state);
            }
            // Priority: field selection -> marked paths -> selected row path.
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
            let clipboard = (state.clipboard)();
            if !paste(state, clipboard) {
                return paint(state);
            }
        }
        Key::CtrlP => return run_action(state, Action::Preview),
        Key::CtrlS => {
            if active_calc_sheet(state).is_some() && !state.app.is_command() {
                return cas_quick_save(state);
            }
            return Control::None;
        }
        Key::CtrlO => {
            if active_calc_sheet(state).is_some() && !state.app.is_command() {
                return cas_load_interactive(state);
            }
            return Control::None;
        }
        Key::CtrlShiftL => {
            if active_calc_sheet(state).is_some() && !state.app.is_command() {
                return run_action(state, Action::CasLatex);
            }
            return Control::None;
        }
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
            return run_action(state, Action::Menu);
        }
        Key::Esc => {
            // Escape clears active marks first, then closes overlay preview, palette, menu, optionally clears query if `esc.clear` is on,
            if state.app.marked_count() > 0 {
                state.app.clear_marks();
                return paint(state);
            }
            // Esc closes either overlay or split preview (I6).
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
            // Skip daemon request when cursor is at end and nothing was deleted.
            if !state.app.delete_forward() {
                return paint(state);
            }
        }
        Key::Tab => {
            if active_calc_sheet(state).is_some() && !state.app.is_command() {
                if !state.calc_results_focused && state.app.query().selection().is_none() {
                    let qtext = state.app.query().text();
                    let caret = state.app.query().caret();
                    let before: String = qtext.chars().take(caret).collect();
                    let prefix_start = before
                        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .map(|i| {
                            let ch = before[i..].chars().next().unwrap_or(' ');
                            i + ch.len_utf8()
                        })
                        .unwrap_or(0);
                    let prefix = &before[prefix_start..];
                    if prefix.len() >= 2
                        && prefix
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                        && let Some((cand, _)) =
                            rgy_launcher::cas_autocomplete_candidates(prefix, qtext)
                                .into_iter()
                                .next()
                        && cand.len() > prefix.len()
                    {
                        state.app.insert_str(&cand[prefix.len()..]);
                        return changed(state);
                    }
                }
                state.calc_results_focused = !state.calc_results_focused;
                sync_calc_scroll(state);
                return paint(state);
            }
            if state.app.preview().is_some() && !state.app.is_command() {
                state.preview_tab = state.preview_tab.next();
                if let Some(path) = state.preview_path.clone() {
                    let line = state
                        .app
                        .current()
                        .filter(|r| r.path == path)
                        .map(|r| r.line)
                        .unwrap_or(0);
                    request_preview_tab(state, path, line, state.preview_tab);
                }
                return paint(state);
            }
            let text = state.app.query().text().to_string();
            if !state.app.is_command()
                && let Some(row) = state.app.current()
                && (row.is_folder || rgy_search_ui::preview::is_archive_path(&row.path))
                && (rgy_launcher::query::is_path_browse_query(&text)
                    || state.app.complete_filter().is_none())
            {
                let next = if row.is_folder {
                    rgy_launcher::query::enter_directory_query(&row.path)
                } else {
                    rgy_launcher::query::enter_archive_query(&row.path)
                };
                state.app.select_all();
                state.app.insert_str(&next);
                return changed(state);
            }
            return complete_command(state);
        }
        Key::CtrlF => {
            if let Some(preview) = state.app.preview_mut() {
                preview.find_active = true;
                preview.recompute_find();
                return paint(state);
            }
            return Control::None;
        }
        Key::F1 => {
            state.app.open_help();
            return paint(state);
        }
        Key::F5 | Key::ShiftTab | Key::RawCombo { .. } | Key::Other => return Control::None,
    }

    changed(state)
}

/// Map a key press to a global [`Hotkey`] during capture.
fn hotkey_of_key(key: Key) -> Option<Hotkey> {
    use rgy_launcher::settings::mods;
    let combo = |modifiers: u8, vk: u32| Some(Hotkey::Combo { modifiers, key: vk });
    match key {
        Key::RawCombo { modifiers, key } if modifiers != 0 => {
            rgy_launcher::settings::combo_key_name(key)?;
            Some(Hotkey::Combo { modifiers, key })
        }
        Key::CtrlSpace => combo(mods::CONTROL, 0x20),
        Key::CtrlA => combo(mods::CONTROL, b'A' as u32),
        Key::CtrlC => combo(mods::CONTROL, b'C' as u32),
        Key::CtrlD => combo(mods::CONTROL, b'D' as u32),
        Key::CtrlE => combo(mods::CONTROL, b'E' as u32),
        Key::CtrlF => combo(mods::CONTROL, b'F' as u32),
        Key::CtrlK => combo(mods::CONTROL, b'K' as u32),
        Key::CtrlN => combo(mods::CONTROL, b'N' as u32),
        Key::CtrlP => combo(mods::CONTROL, b'P' as u32),
        Key::CtrlU => combo(mods::CONTROL, b'U' as u32),
        Key::CtrlW => combo(mods::CONTROL, b'W' as u32),
        Key::CtrlX => combo(mods::CONTROL, b'X' as u32),
        Key::CtrlY => combo(mods::CONTROL, b'Y' as u32),
        Key::CtrlZ => combo(mods::CONTROL, b'Z' as u32),
        Key::CtrlShiftC => combo(mods::CONTROL | mods::SHIFT, b'C' as u32),
        Key::CtrlShiftP => combo(mods::CONTROL | mods::SHIFT, b'P' as u32),
        Key::CtrlAltEqual => combo(mods::CONTROL | mods::ALT, 0xBB),
        Key::CtrlShiftT => combo(mods::CONTROL | mods::SHIFT, b'T' as u32),
        Key::CtrlShiftZ => combo(mods::CONTROL | mods::SHIFT, b'Z' as u32),
        Key::CtrlAltC => combo(mods::CONTROL | mods::ALT, b'C' as u32),
        Key::CtrlAltT => combo(mods::CONTROL | mods::ALT, b'T' as u32),
        Key::AltM => combo(mods::ALT, b'M' as u32),
        Key::AltP => combo(mods::ALT, b'P' as u32),
        Key::AltG => combo(mods::ALT, b'G' as u32),
        Key::AltEnter => combo(mods::ALT, 0x0D),
        Key::CtrlEnter => combo(mods::CONTROL, 0x0D),
        Key::CtrlDigit(d) if d <= 9 => combo(mods::CONTROL, b'0' as u32 + d as u32),
        Key::AltDigit(d) if d <= 9 => combo(mods::ALT, b'0' as u32 + d as u32),
        _ => None,
    }
}

fn capture_hotkey(state: &mut State, key: Key) -> Control {
    if matches!(key, Key::Esc) {
        state.capturing_hotkey = false;
        state.note = None;
        return paint(state);
    }
    let Some(hk) = hotkey_of_key(key) else {
        state.note = Some(rgy_launcher::text::hotkey_record_prompt(state.lang).to_string());
        return paint(state);
    };
    state.capturing_hotkey = false;
    state.note = None;
    state.settings.overlay.hotkey = hk;
    rearm(state);
    save_settings(state);
    let _ = state.app.close_palette();
    state.palette_kind = None;
    paint(state)
}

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

/// Dispatch a user-rebindable shortcut.
fn bound(state: &mut State, shortcut: Shortcut) -> Control {
    match state.settings.bindings.action_of(shortcut) {
        Some(Binding::DeleteWord) => {
            state.app.delete_word();
            changed(state)
        }
        Some(Binding::DeleteWordForward) => {
            // Nothing deleted: skip re-query.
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
            state.app.move_home();
            paint(state)
        }
        Some(Binding::CaretEnd) => {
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
            if state.app.query_older() {
                changed(state)
            } else {
                paint(state)
            }
        }
        Some(Binding::HistoryNewer) => {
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
            open_new_tab_dialog(state);
            paint(state)
        }
        Some(Binding::CloseTab) => close_tab_at(state, state.app.tabs().active()),
        Some(Binding::Star) => {
            state.toggle_star();
            paint(state)
        }
        None if shortcut == Shortcut::CtrlE => run_action(state, Action::OpenEditor),
        None => paint(state),
    }
}

/// Dispatch pointer events using model-space hit-testing (`App::hit_with_split`).
fn on_mouse(state: &mut State, mouse: Mouse) -> Control {
    let keep_plot_focus = matches!(
        mouse,
        Mouse::CasPlotFocus
            | Mouse::CasPlotCopy { .. }
            | Mouse::CasPlotExpandToggle
            | Mouse::CasPlotResize { .. }
            | Mouse::CasPlotDrag { .. }
            | Mouse::CasPlotZoom { .. }
            | Mouse::CasPlotReset
            | Mouse::Moved { .. }
            | Mouse::Resize { .. }
            | Mouse::ResizeEnd { .. }
            | Mouse::ResizeReset
    );
    if !keep_plot_focus && state.calc_plot_focused {
        state.calc_plot_focused = false;
    }
    match mouse {
        Mouse::Tab { index } => return switch_tab(state, index),
        Mouse::TabDoubleClick { index } => {
            if index < state.settings.tabs.len() {
                state
                    .app
                    .open_edit_tab(index, rgy_search_ui::configured_searchd_roots());
            }
            return paint(state);
        }
        Mouse::TabMiddleClick { index } => return close_tab_at(state, index),
        Mouse::TabContext { index } => return open_tab_menu(state, index),
        Mouse::NewTab => {
            open_new_tab_dialog(state);
            return paint(state);
        }
        Mouse::QuickSettings => return run_action(state, Action::Settings),
        Mouse::QuickMode => return run_action(state, Action::ToggleMode),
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
        // Active tab unchanged: persist order without re-querying.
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
            if state.app.mode() == Mode::NewTab {
                return paint(state);
            }
            state.calc_results_focused = false;
            state.app.click_at(index);
            return paint(state);
        }
        Mouse::Field { .. } | Mouse::FieldDrag { .. } => {
            if state.app.mode() == Mode::NewTab {
                return paint(state);
            }
            state.calc_results_focused = false;
            let index = match mouse {
                Mouse::Field { index, .. } | Mouse::FieldDrag { index } => index,
                _ => return paint(state),
            };
            state.app.select_to(index);
            return paint(state);
        }
        Mouse::FieldDoubleClick { index } => {
            if state.app.mode() == Mode::NewTab {
                return paint(state);
            }
            state.calc_results_focused = false;
            state.app.select_word_at(index);
            return paint(state);
        }
        Mouse::FieldTripleClick => {
            if state.app.mode() == Mode::NewTab {
                return paint(state);
            }
            state.calc_results_focused = false;
            state.app.select_all();
            return paint(state);
        }
        Mouse::CalcResult {
            index,
            extend: false,
        } => {
            if active_calc_sheet(state).is_some() {
                state.calc_results_focused = true;
                state.calc_results_box.clear_selection();
                state.calc_results_box.set_caret(index);
            }
            return paint(state);
        }
        Mouse::CalcResult { .. } | Mouse::CalcResultDrag { .. } => {
            if active_calc_sheet(state).is_some() {
                state.calc_results_focused = true;
                let index = match mouse {
                    Mouse::CalcResult { index, .. } | Mouse::CalcResultDrag { index } => index,
                    _ => return paint(state),
                };
                state.calc_results_box.select_to(index);
                sync_calc_scroll(state);
            }
            return paint(state);
        }
        Mouse::CalcResultDoubleClick { index } => {
            if active_calc_sheet(state).is_some() {
                state.calc_results_focused = true;
                state.calc_results_box.select_word_at(index);
            }
            return paint(state);
        }
        Mouse::CalcResultTripleClick => {
            if active_calc_sheet(state).is_some() {
                state.calc_results_focused = true;
                state.calc_results_box.select_all();
            }
            return paint(state);
        }
        Mouse::CalcScroll { top } => {
            if let Some(sheet) = active_calc_sheet(state) {
                let visible = calc_visible_rows(state, &sheet);
                let max_scroll = sheet.lines.len().saturating_sub(visible);
                state.calc_scroll = top.min(max_scroll);
            }
            return paint(state);
        }
        Mouse::CasLoad => return cas_load_interactive(state),
        Mouse::CasSave => return cas_save_interactive(state),
        Mouse::CasPlotCopy { svg } => return cas_plot_copy(state, svg),
        Mouse::CasPlotFocus => {
            if active_calc_sheet(state).is_some_and(|sheet| sheet.plot.is_some()) {
                state.calc_plot_focused = true;
                state.calc_results_focused = false;
            }
            return paint(state);
        }
        Mouse::CasPlotExpandToggle => {
            if active_calc_sheet(state).is_some_and(|sheet| sheet.plot.is_some()) {
                state.calc_plot_expanded = !state.calc_plot_expanded;
                state.calc_plot_height = 0;
                sync_calc_scroll(state);
            }
            return paint(state);
        }
        Mouse::CasPlotResize { height } => {
            if active_calc_sheet(state).is_some_and(|sheet| sheet.plot.is_some()) {
                let clamped = (u32::from(height)).clamp(
                    rgy_launcher::layout::PLOT_MIN_HEIGHT,
                    rgy_launcher::layout::PLOT_MAX_HEIGHT,
                ) as u16;
                state.calc_plot_height = clamped;
                state.calc_plot_expanded =
                    u32::from(clamped) > rgy_launcher::layout::PLOT_DEFAULT_MAX_HEIGHT;
                sync_calc_scroll(state);
            }
            return paint(state);
        }
        Mouse::CasPlotDrag {
            dx_px,
            dy_px,
            plot_w,
            plot_h,
        } => {
            if let Some(sheet) = active_calc_sheet(state)
                && let Some(plot) = &sheet.plot
                && plot_w > 0
                && plot_h > 0
            {
                let fx = dx_px as f64 / plot_w as f64;
                let fy = dy_px as f64 / plot_h as f64;
                if plot.kind == rgy_launcher::CalcPlotKind::Surface3D {
                    state.calc_plot_view.yaw += fx * 4.2;
                    state.calc_plot_view.pitch =
                        (state.calc_plot_view.pitch + fy * 3.4).clamp(-1.35, 1.35);
                } else {
                    let (x0, x1, y0, y1) = plot.view_bounds(state.calc_plot_view);
                    state.calc_plot_view.pan_x -= fx * (x1 - x0);
                    state.calc_plot_view.pan_y += fy * (y1 - y0);
                }
            }
            return paint(state);
        }
        Mouse::CasPlotZoom {
            notches,
            fx_pm,
            fy_pm,
        } => {
            if let Some(sheet) = active_calc_sheet(state)
                && let Some(plot) = &sheet.plot
            {
                let factor = 1.16_f64.powi(notches.clamp(-10, 10));
                if plot.kind == rgy_launcher::CalcPlotKind::Surface3D {
                    state.calc_plot_view.cam_dist =
                        (state.calc_plot_view.cam_dist / factor).clamp(1.6, 9.0);
                } else {
                    let (old_x0, old_x1, old_y0, old_y1) = plot.view_bounds(state.calc_plot_view);
                    let fx = f64::from(fx_pm) / 1000.0;
                    let fy = f64::from(fy_pm) / 1000.0;
                    let anchor_x = old_x0 + fx * (old_x1 - old_x0);
                    let anchor_y = old_y1 - fy * (old_y1 - old_y0);
                    let next_zoom = (state.calc_plot_view.zoom * factor).clamp(0.05, 50.0);
                    state.calc_plot_view.zoom = next_zoom;
                    let base_w = plot.x_max - plot.x_min;
                    let base_h = plot.y_max - plot.y_min;
                    let new_w = base_w / next_zoom;
                    let new_h = base_h / next_zoom;
                    let new_cx = anchor_x - (fx - 0.5) * new_w;
                    let new_cy = anchor_y + (fy - 0.5) * new_h;
                    state.calc_plot_view.pan_x = new_cx - (plot.x_min + plot.x_max) * 0.5;
                    state.calc_plot_view.pan_y = new_cy - (plot.y_min + plot.y_max) * 0.5;
                }
            }
            return paint(state);
        }
        Mouse::CasPlotReset => {
            state.calc_plot_view = rgy_launcher::PlotViewState::default();
            return paint(state);
        }
        // Defer saving width until mouse-up (`ResizeEnd`).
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
        // Persist width (and horizontal anchor when dragged from left edge).
        Mouse::ResizeEnd { across } => {
            if let Some(x) = across
                && !state.held.holds("overlay.x")
            {
                state.settings.set("overlay.x", &x.to_string());
            }
            save_settings(state);
            return paint(state);
        }
        // A dragged window on X11 persists its anchor the way the settings hold it (I10); Windows keeps per-monitor placements instead.
        Mouse::Moved { across, down } => {
            if let Some(x) = across
                && !state.held.holds("overlay.x")
            {
                state.settings.set("overlay.x", &x.to_string());
            }
            if let Some(y) = down
                && !state.held.holds("overlay.y")
            {
                state.settings.set("overlay.y", &y.to_string());
            }
            save_settings(state);
            return paint(state);
        }
        // Double-clicking a vertical edge while holding `Ctrl+Alt` resets the bar width back to its default.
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
        // Star click index is viewport-relative; offset by window top.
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
                disarm_settings_confirms(state);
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
                disarm_settings_confirms(state);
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
            if state.app.mode() == Mode::Typing
                && let Some(sheet) = active_calc_sheet(state)
                && (state.app.results().is_empty() || state.calc_results_focused)
            {
                let visible = calc_visible_rows(state, &sheet);
                let max_scroll = sheet.lines.len().saturating_sub(visible);
                let step = state.settings.wheel_delta.max(1).min(i32::MAX as u32) as i32;
                let delta = notches.saturating_mul(step);
                let next = if delta >= 0 {
                    state.calc_scroll.saturating_add(delta as usize)
                } else {
                    state
                        .calc_scroll
                        .saturating_sub(delta.unsigned_abs() as usize)
                };
                state.calc_scroll = next.min(max_scroll);
                return paint(state);
            }
            let split = is_split_active(state);
            state
                .app
                .wheel_with_step(notches, split, state.settings.wheel_delta);
            refresh_live_preview(state);
            return paint(state);
        }
        Mouse::ZoomWheel(steps) => return apply_zoom_step(state, steps),
        Mouse::Field { .. }
        | Mouse::FieldDrag { .. }
        | Mouse::FieldDoubleClick { .. }
        | Mouse::FieldTripleClick
        | Mouse::CalcResult { .. }
        | Mouse::CalcResultDrag { .. }
        | Mouse::CalcResultDoubleClick { .. }
        | Mouse::CalcResultTripleClick
        | Mouse::CalcScroll { .. }
        | Mouse::CasLoad
        | Mouse::CasSave
        | Mouse::CasPlotCopy { .. }
        | Mouse::CasPlotFocus
        | Mouse::CasPlotExpandToggle
        | Mouse::CasPlotResize { .. }
        | Mouse::CasPlotDrag { .. }
        | Mouse::CasPlotZoom { .. }
        | Mouse::CasPlotReset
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
        | Mouse::Moved { .. }
        | Mouse::ResizeReset
        | Mouse::Star { .. }
        | Mouse::SettingsTab { .. }
        | Mouse::SettingsFilter
        | Mouse::BackdropBanner
        | Mouse::QuickSettings
        | Mouse::QuickMode => Hit::Nothing,
    };
    match (mouse, hit) {
        (_, Hit::Nothing) => paint(state),
        (
            Mouse::Field { .. }
            | Mouse::FieldDrag { .. }
            | Mouse::FieldDoubleClick { .. }
            | Mouse::FieldTripleClick
            | Mouse::CalcResult { .. }
            | Mouse::CalcResultDrag { .. }
            | Mouse::CalcResultDoubleClick { .. }
            | Mouse::CalcResultTripleClick
            | Mouse::CalcScroll { .. }
            | Mouse::CasLoad
            | Mouse::CasSave
            | Mouse::CasPlotCopy { .. }
            | Mouse::CasPlotFocus
            | Mouse::CasPlotExpandToggle
            | Mouse::CasPlotResize { .. }
            | Mouse::CasPlotDrag { .. }
            | Mouse::CasPlotZoom { .. }
            | Mouse::CasPlotReset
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
            | Mouse::Moved { .. }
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
        (Mouse::DoubleClick { .. }, Hit::PanelRow(index)) => {
            if state.app.mode() == Mode::NewTab {
                paint(state)
            } else {
                panel_click(state, index)
            }
        }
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
        (Mouse::QuickSettings | Mouse::QuickMode, _) => {
            unreachable!("quick pills are answered above")
        }
    }
}

/// Complete a `/`-command word or trailing search filter word at the caret.
fn complete_command(state: &mut State) -> Control {
    let text = state.app.query().text().to_string();
    if let Some(word) = commands::strip_prefix(&text) {
        return complete_command_word(state, word, &text);
    }
    complete_filter(state)
}

/// Finish the trailing search filter word on Tab.
fn complete_filter(state: &mut State) -> Control {
    let Some(rest) = state.app.complete_filter() else {
        return Control::None;
    };
    state.app.insert_str(rest);
    changed(state)
}

/// Finish a command word at the end of a `/` or `>` line on Tab.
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

/// Whether `key` inserts or recalls query text (blocked when daemon is missing).
fn adds_to_the_query(key: Key) -> bool {
    matches!(key, Key::Char(_) | Key::CtrlV | Key::CtrlUp | Key::CtrlDown)
}

/// Whether `key` stays in a command line (`/` or legacy `>`) or open palette.
fn the_line_is_a_command(state: &State, key: Key) -> bool {
    if state.app.is_command()
        || state.app.mode() == Mode::Palette
        || state.palette_kind == Some(PaletteKind::Command('/'))
    {
        return true;
    }
    matches!(key, Key::Char('>' | '/')) && state.app.query().caret() == 0
}

/// Current Unix epoch time in milliseconds for RGXY Calculator `now()`.
fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Insert a newline in the query bar, automatically indenting inside RGXY Calculator functions.
fn insert_calc_newline(state: &mut State) {
    let indent = if state.settings.calc_enabled
        && (active_calc_sheet(state).is_some()
            || state.app.query().text().trim_start().starts_with('='))
    {
        let q = state.app.query();
        let byte_caret = q
            .text()
            .char_indices()
            .nth(q.caret())
            .map(|(b, _)| b)
            .unwrap_or(q.text().len());
        rgy_launcher::calc_next_line_indent(q.text(), byte_caret)
    } else {
        ""
    };
    state.app.insert_newline();
    if !indent.is_empty() {
        state.app.insert_str(indent);
    }
}

/// Active RGXY Calculator sheet evaluation when `calc.enabled` is true.
fn active_calc_sheet(state: &State) -> Option<rgy_launcher::CalcSheet> {
    if !state.settings.calc_enabled {
        return None;
    }
    let tab_langs = state.app.active_lang_order();
    let decimal =
        rgy_launcher::DecimalSep::resolve(state.settings.calc_decimal, tab_langs, state.lang);
    rgy_launcher::evaluate_calc_sheet_with_rates(
        &state.calc_prelude,
        state.app.query().text(),
        now_epoch_ms(),
        decimal,
        tab_langs,
        state.lang,
        state.currencies.as_ref(),
    )
}

/// Active inline calculator evaluation for the current query bar text.
fn active_calc(state: &State) -> Option<rgy_launcher::CalcResult> {
    let sheet = active_calc_sheet(state)?;
    if sheet.last_value.is_empty() {
        return None;
    }
    let display = sheet
        .lines
        .iter()
        .rev()
        .find(|l| !l.result.is_empty())
        .map(|l| format!("= {}", l.expr.trim()))
        .unwrap_or_else(|| state.app.query().text().trim().to_string());
    Some(rgy_launcher::CalcResult {
        display,
        copy_value: sheet.last_value,
        detail: sheet.summary,
    })
}

/// Synchronize `state.calc_results_box` and `state.calc_scroll` with the active sheet.
fn sync_calc_state(state: &mut State) {
    if let Some(sheet) = active_calc_sheet(state) {
        if let Some(plot) = sheet.plot.as_ref() {
            if state.calc_plot_kind != Some(plot.kind) {
                if state.calc_plot_kind.is_some() {
                    state.calc_plot_view = rgy_launcher::PlotViewState::default();
                }
                state.calc_plot_kind = Some(plot.kind);
            }
        } else {
            state.calc_plot_focused = false;
        }
        state.cas_last_sheet_text = state.app.query().text().to_string();
        if state.calc_results_box.text() != sheet.results_text {
            state.calc_results_box = rgy_launcher::Query::of(&sheet.results_text);
        }
        sync_calc_scroll(state);
    } else {
        if state.app.query().text().is_empty() {
            state.cas_draft_path = None;
            state.cas_saved_text.clear();
        }
        state.calc_results_focused = false;
        state.calc_plot_focused = false;
        state.calc_scroll = 0;
        if !state.calc_results_box.is_empty() {
            state.calc_results_box = rgy_launcher::Query::new();
        }
    }
}

/// What saving a draft came to: the path the disk has it at, or why it does not.
type Saved = Result<std::path::PathBuf, String>;

/// Save a draft to `path` on `WRITES`; the model hears what the disk said.
fn cas_save_to_path(state: &mut State, path: &std::path::Path, body: &str) -> Control {
    state.cas_draft_path = Some(path.to_path_buf());
    let asked = path.to_path_buf();
    let target = asked.clone();
    let body = body.to_string();
    let on_disk = body.replace("\r\n", "\n").replace('\r', "\n");
    let lang = state.lang;
    state.settle(
        move || crate::cas_drafts::save_plain_text(&asked, &body),
        NEVER_RAN,
        move |state, saved: Saved| {
            let msg = match &saved {
                Ok(saved) => {
                    let name = crate::cas_drafts::display_name(saved);
                    rgy_launcher::text::cas_saved_notice(lang, &name)
                }
                Err(err) => rgy_launcher::text::cas_io_error_notice(lang, err),
            };
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            // The sheet is clean only while it is the draft that was saved.
            if let Ok(saved) = &saved
                && state.cas_draft_path.as_deref() == Some(target.as_path())
            {
                state.cas_draft_path = Some(saved.clone());
                state.cas_saved_text = on_disk;
            }
        },
    );
    paint(state)
}

fn cas_quick_save(state: &mut State) -> Control {
    if let Some(path) = state.cas_draft_path.clone() {
        let body = current_cas_text_for_save(state);
        if !body.trim().is_empty() {
            return cas_save_to_path(state, &path, &body);
        }
    }
    cas_save_interactive(state)
}

fn cas_load_from_path(state: &mut State, path: &std::path::Path) -> Control {
    match crate::cas_drafts::load_plain_text(path) {
        Ok(text) => {
            let name = crate::cas_drafts::display_name(path);
            state.app.help_closed();
            state.app.settings_closed();
            state.app.menu_closed();
            state.app.close_palette();
            state.palette_kind = None;
            state.palette_touched = false;
            state.app.clear_query();
            state.app.insert_multiline_str(&text);
            state.cas_draft_path = Some(path.to_path_buf());
            state.cas_saved_text = state.app.query().text().to_string();
            let _ = changed(state);
            let msg = rgy_launcher::text::cas_loaded_notice(state.lang, &name);
            state.note = Some(msg);
            state.app.set_warnings(Vec::new());
        }
        Err(err) => {
            let msg = rgy_launcher::text::cas_io_error_notice(state.lang, &err);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
    }
    paint(state)
}

fn current_cas_text_for_save(state: &State) -> String {
    let q = state.app.query().text();
    let trimmed = q.trim();
    if !trimmed.is_empty() && !trimmed.starts_with('/') && !trimmed.starts_with('>') {
        return q.to_string();
    }
    state.cas_last_sheet_text.clone()
}

fn plot_palette_of(theme: &rgy_launcher::Theme) -> rgy_launcher::PlotPalette {
    let rgb = |c: rgy_launcher::Rgb| ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32;
    let bg = rgb(theme.background);
    let bd = rgb(theme.border);
    let ch = |sh: u32| {
        let a = (bg >> sh) & 0xFF;
        let b = (bd >> sh) & 0xFF;
        ((a * 45 + b * 55) / 100) << sh
    };
    rgy_launcher::PlotPalette {
        bg,
        grid: ch(16) | ch(8) | ch(0),
        axis: rgb(theme.dim),
        border: bd,
        dim: rgb(theme.dim),
        text: rgb(theme.text),
        series: [
            rgb(theme.accent),
            rgb(theme.good),
            rgb(theme.matched),
            rgb(theme.text),
        ],
    }
}

fn active_or_last_plot(state: &State) -> Option<rgy_launcher::CalcPlot> {
    active_calc_sheet(state).and_then(|s| s.plot).or_else(|| {
        if state.cas_last_sheet_text.trim().is_empty() {
            return None;
        }
        let tab_langs = state.app.active_lang_order();
        let decimal =
            rgy_launcher::DecimalSep::resolve(state.settings.calc_decimal, tab_langs, state.lang);
        rgy_launcher::evaluate_calc_sheet_with_rates(
            &state.calc_prelude,
            &state.cas_last_sheet_text,
            now_epoch_ms(),
            decimal,
            tab_langs,
            state.lang,
            state.currencies.as_ref(),
        )
        .and_then(|s| s.plot)
    })
}

/// Render the plot and put the image on the machine's clipboard.
fn copy_the_plot_image(
    plot: &rgy_launcher::CalcPlot,
    view: rgy_launcher::PlotViewState,
    pal: rgy_launcher::PlotPalette,
) -> Result<(), String> {
    let canvas = rgy_launcher::render_plot_canvas(plot, view, pal, 960, 540, 1.35, None);
    let png = rgy_launcher::encode_argb_png(&canvas.pixels, canvas.width, canvas.height);
    let dib = rgy_launcher::encode_dib_bottom_up(&canvas.pixels, canvas.width, canvas.height);
    crate::cas_drafts::copy_image_to_clipboard(&png, &dib)
}

/// Say what a copy of the plot came to.
fn say_the_plot_copy(state: &mut State, copied: Result<(), String>, as_svg: bool) {
    match copied {
        Ok(()) => {
            let msg = match (as_svg, state.lang) {
                (true, Lang::Portuguese) => "Gráfico SVG copiado para a área de transferência",
                (false, Lang::Portuguese) => "Gráfico PNG copiado para a área de transferência",
                (true, _) => "Plot SVG copied to clipboard",
                (false, _) => "Plot PNG copied to clipboard",
            };
            state.note = Some(msg.to_string());
        }
        Err(e) => {
            let msg = format!("plot copy error: {e}");
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
    }
}

fn cas_plot_copy(state: &mut State, as_svg: bool) -> Control {
    let Some(plot) = active_or_last_plot(state) else {
        let msg = if state.lang == Lang::Portuguese {
            "Nenhum gráfico CAS ativo para copiar"
        } else {
            "No active CAS plot to copy"
        };
        state.note = Some(msg.to_string());
        state.app.set_warnings(vec![msg.to_string()]);
        return paint(state);
    };
    let host_theme = resolve_overlay_theme(state);
    let cas_theme = resolve_cas_theme(state, host_theme);
    let pal = plot_palette_of(&cas_theme);
    if as_svg {
        // The SVG is text, and text goes through the window's own selection: on X11 the window owns the clipboard and its pump answers the requests, so this
        let svg = rgy_launcher::export_plot_svg(&plot, state.calc_plot_view, pal, 960, 540);
        say_the_plot_copy(state, actions::copy_path(&svg, state.lang), true);
        return paint(state);
    }
    // The image is rendered, and handed to the machine, on `WRITES`: on Linux the helper that takes it is a process to find, start and wait for, and none of
    let view = state.calc_plot_view;
    state.settle(
        move || copy_the_plot_image(&plot, view, pal),
        NEVER_RAN,
        move |state, copied| say_the_plot_copy(state, copied, false),
    );
    paint(state)
}

/// What writing the plot to a file came to: the file, or why not.
type Exported = Result<std::path::PathBuf, String>;

/// Render the plot and write it to `chosen`: a `.png` file as an image, anything else as SVG.
fn write_the_plot(
    plot: &rgy_launcher::CalcPlot,
    view: rgy_launcher::PlotViewState,
    pal: rgy_launcher::PlotPalette,
    chosen: std::path::PathBuf,
) -> Exported {
    if let Some(parent) = chosen.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let is_png = chosen
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    let written = if is_png {
        std::fs::write(
            &chosen,
            rgy_launcher::export_plot_png(plot, view, pal, 960, 540),
        )
    } else {
        std::fs::write(
            &chosen,
            rgy_launcher::export_plot_svg(plot, view, pal, 960, 540),
        )
    };
    written.map_err(|e| e.to_string())?;
    Ok(chosen)
}

fn cas_plot_export(state: &mut State, arg: Option<&str>) -> Control {
    let Some(plot) = active_or_last_plot(state) else {
        let msg = if state.lang == Lang::Portuguese {
            "Nenhum gráfico CAS ativo para exportar"
        } else {
            "No active CAS plot to export"
        };
        state.note = Some(msg.to_string());
        state.app.set_warnings(vec![msg.to_string()]);
        return paint(state);
    };
    let dir = crate::cas_drafts::drafts_dir(state.settings_path.as_deref());
    let chosen = if let Some(raw) = arg {
        let p = std::path::PathBuf::from(raw);
        let target = if p.is_absolute() {
            p
        } else {
            dir.unwrap_or_else(|| std::path::PathBuf::from(".")).join(p)
        };
        if target.extension().is_none() {
            target.with_extension("svg")
        } else {
            target
        }
    } else {
        let default_name = match plot.kind {
            rgy_launcher::CalcPlotKind::Surface3D => "cas-plot3d.svg",
            _ => "cas-plot.svg",
        };
        let title = rgy_launcher::text::action_cas_plot_export_label(state.lang);
        let picked = if !state.hwnd.is_null() {
            crate::cas_drafts::pick_plot_save_path(state.hwnd, dir.as_deref(), default_name, title)
        } else {
            dir.map(|d| d.join(default_name))
        };
        let Some(p) = picked else {
            return paint(state);
        };
        p
    };
    // The file is written on `WRITES`: the folder may be on a share, the disk may be full and slow to say so, and the window has a keyboard to answer.
    let view = state.calc_plot_view;
    let host_theme = resolve_overlay_theme(state);
    let cas_theme = resolve_cas_theme(state, host_theme);
    let pal = plot_palette_of(&cas_theme);
    let lang = state.lang;
    state.settle(
        move || write_the_plot(&plot, view, pal, chosen),
        NEVER_RAN,
        move |state, written: Exported| match written {
            Ok(chosen) => {
                let msg = format!(
                    "{}: {}",
                    if lang == Lang::Portuguese {
                        "Gráfico exportado"
                    } else {
                        "Plot exported"
                    },
                    chosen.display()
                );
                state.note = Some(msg);
            }
            Err(e) => {
                let msg = format!("plot export error: {e}");
                state.note = Some(msg.clone());
                state.app.set_warnings(vec![msg]);
            }
        },
    );
    paint(state)
}

fn cas_save_interactive(state: &mut State) -> Control {
    let body = current_cas_text_for_save(state);
    if body.trim().is_empty() {
        let msg = rgy_launcher::text::cas_empty_draft_notice(state.lang).to_string();
        state.note = Some(msg.clone());
        state.app.set_warnings(vec![msg]);
        return paint(state);
    }
    let dir = crate::cas_drafts::drafts_dir(state.settings_path.as_deref());
    let default_name = state
        .cas_draft_path
        .as_deref()
        .map(crate::cas_drafts::display_name)
        .unwrap_or_else(|| {
            if state.lang == Lang::Portuguese {
                String::from("rascunho.txt")
            } else {
                String::from("draft.txt")
            }
        });
    let title = rgy_launcher::text::action_cas_save_label(state.lang);
    let chosen = if !state.hwnd.is_null() {
        crate::cas_drafts::pick_save_path(state.hwnd, dir.as_deref(), &default_name, title)
    } else {
        dir.map(|d| d.join(&default_name))
    };
    let Some(path) = chosen else {
        return paint(state);
    };
    cas_save_to_path(state, &path, &body)
}

fn open_cas_draft_palette(state: &mut State) -> bool {
    let drafts = crate::cas_drafts::list_drafts(state.settings_path.as_deref());
    if drafts.is_empty() {
        return false;
    }
    let rows: Vec<(String, String)> = drafts
        .into_iter()
        .map(|(name, path)| (name, path.display().to_string()))
        .collect();
    state.palette_kind = Some(PaletteKind::CasDraft);
    state.palette_touched = false;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    true
}

fn cas_load_interactive(state: &mut State) -> Control {
    let dir = crate::cas_drafts::drafts_dir(state.settings_path.as_deref());
    let title = rgy_launcher::text::action_cas_load_label(state.lang);
    if !state.hwnd.is_null()
        && let Some(path) = crate::cas_drafts::pick_open_path(state.hwnd, dir.as_deref(), title)
    {
        return cas_load_from_path(state, &path);
    }
    if state.hwnd.is_null() && open_cas_draft_palette(state) {
        return paint(state);
    }
    #[cfg(not(windows))]
    if open_cas_draft_palette(state) {
        return paint(state);
    }
    if state.hwnd.is_null() {
        let msg = rgy_launcher::text::cas_no_drafts_notice(state.lang).to_string();
        state.note = Some(msg.clone());
        state.app.set_warnings(vec![msg]);
    }
    paint(state)
}

const CAS_SKIN_BROWSE_SENTINEL: &str = "::browse::";
const CAS_SKIN_EXPORT_SENTINEL: &str = "::export::";
const CAS_SKIN_BUILTIN_PREFIX: &str = "::builtin::";
const CAS_RESET_SENTINEL: &str = "::reset::";

const CAS_TOKEN_SWATCHES: &[(&str, &str)] = &[
    ("Reset (preset default)", CAS_RESET_SENTINEL),
    ("Orange · OneDark num", "#d19a66"),
    ("Amber · Tokyo num", "#ff9e64"),
    ("Blue · OneDark fn", "#61afef"),
    ("Cyan · Tokyo fn", "#7dcfff"),
    ("Sky · Catppuccin", "#89b4fa"),
    ("Purple · keyword", "#c678dd"),
    ("Magenta · Nord/Dracula", "#ff79c6"),
    ("Green · string/unit", "#98c379"),
    ("Mint · teal unit", "#73daca"),
    ("Red · Rose/error", "#e06c75"),
    ("Yellow · gold var", "#e5c07b"),
    ("Slate · comment", "#7f848e"),
    ("Silver · light ink", "#d8dee9"),
    ("Charcoal · ink", "#24292f"),
];

const CAS_ICON_GLYPHS: &[(&str, &str)] = &[
    ("Reset (style default)", CAS_RESET_SENTINEL),
    ("Folder · 📁", "📁"),
    ("Document · 📄", "📄"),
    ("Sum · ∑", "∑"),
    ("Integral · ∫", "∫"),
    ("Function · ƒ", "ƒ"),
    ("Pi · π", "π"),
    ("Lambda · λ", "λ"),
    ("Root · √", "√"),
    ("Open · ↗", "↗"),
    ("Save · 💾", "💾"),
    ("Star · ★", "★"),
    ("Palette · 🎨", "🎨"),
    ("Gear · ⚙", "⚙"),
    ("Bolt · ⚡", "⚡"),
    ("Search · 🔍", "🔍"),
];

fn capture_cas_skin_origin(state: &mut State) {
    if state.cas_skin_preview_origin.is_none() {
        state.cas_skin_preview_origin = Some(Box::new(CasSkinPreviewOrigin {
            cas_template: state.settings.cas_palette.template.clone(),
            cas_overrides: state.settings.cas_palette.overrides.clone(),
            cas_syntax: state.settings.cas_syntax,
            cas_syntax_overrides: state.settings.cas_syntax_overrides,
            cas_font: state.settings.cas_font.clone(),
            cas_font_size: state.settings.cas_font_size,
            icons: state.settings.icons.clone(),
            resolved_icons: state.resolved_icons.clone(),
            visual: state.cas_skin_visual.clone(),
        }));
    }
}

fn preview_cas_skin_bundle_in_memory(
    state: &mut State,
    bundle: &rgy_launcher::cas_skin::CasSkinBundle,
) {
    if let Some(colors) = bundle.manifest.theme_colors {
        state.settings.cas_palette.template = bundle.manifest.theme_template.clone();
        state.settings.cas_palette.overrides = vec![
            ("background", colors.background),
            ("text", colors.text),
            ("dim", colors.dim),
            ("accent", colors.accent),
            ("matched", colors.matched),
            ("good", colors.good),
            ("selected", colors.selected),
            ("border", colors.border),
        ];
    } else {
        state.settings.cas_palette.template = bundle.manifest.theme_template.clone();
        state.settings.cas_palette.overrides.clear();
    }
    state.settings.cas_syntax = bundle.manifest.syntax;
    state.settings.cas_syntax_overrides = bundle.manifest.syntax_overrides;
    state.settings.cas_font = bundle
        .manifest
        .font_family
        .clone()
        .filter(|f| !f.trim().is_empty())
        .unwrap_or_else(|| String::from(rgy_launcher::Theme::INHERIT));
    state.settings.cas_font_size = bundle.manifest.font_size.unwrap_or(0);
    state.settings.icons.style = bundle.manifest.icon_style.clone();
    state.settings.icons.color = bundle.manifest.icon_color;
    state.resolved_icons = crate::cas_skins::resolve_skin_icons(bundle);
    state.cas_skin_visual = Some(bundle.manifest.visual());
}

fn cas_skin_apply_builtin(state: &mut State, slug: &str) -> Control {
    let Some(bundle) = rgy_launcher::builtin_skins()
        .into_iter()
        .find(|b| rgy_launcher::slugify_skin_name(&b.manifest.name) == slug)
    else {
        let msg = rgy_launcher::text::cas_skin_error_notice(state.lang, "unknown built-in skin");
        state.note = Some(msg.clone());
        state.app.set_warnings(vec![msg]);
        return paint(state);
    };
    let themes_dir = crate::custom_themes::themes_dir();
    let icons_dir = crate::custom_icons::icons_dir();
    let skins_dir = crate::cas_skins::skins_dir();
    match crate::cas_skins::apply_skin_bundle(
        &bundle,
        None,
        None,
        &mut state.settings,
        themes_dir.as_deref(),
        icons_dir.as_deref(),
        skins_dir.as_deref(),
    ) {
        Ok((manifest, visual, asset_count)) => {
            state.cas_skin_preview_origin = None;
            state.cas_skin_visual = Some(visual.clone());
            crate::cas_skins::save_active_visual(skins_dir.as_deref(), Some(&visual));
            let (custom_themes, _) = crate::custom_themes::load_all_with_problems();
            state.custom_themes = custom_themes;
            refresh_resolved_icons(state);
            save_settings(state);
            let q = state.app.query().text().trim();
            if q.starts_with('/') || q.starts_with('>') {
                state.app.clear_query();
            }
            let msg = rgy_launcher::text::cas_skin_imported_notice(
                state.lang,
                &manifest.name,
                asset_count,
            );
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
        Err(reason) => {
            let msg = rgy_launcher::text::cas_skin_error_notice(state.lang, &reason);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
    }
    paint(state)
}

fn cas_skin_export_to_path(state: &mut State, path: &std::path::Path, skin_name: &str) -> Control {
    let base_theme = resolve_overlay_theme(state);
    let cas_theme = resolve_cas_theme(state, base_theme);
    let icons_dir = crate::custom_icons::icons_dir();
    match crate::cas_skins::export_skin(
        path,
        skin_name,
        &state.settings,
        cas_theme,
        icons_dir.as_deref(),
    ) {
        Ok((written, asset_count)) => {
            let display = written
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("skin.cas-theme");
            let msg =
                rgy_launcher::text::cas_skin_exported_notice(state.lang, display, asset_count);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            let q = state.app.query().text().trim();
            if q.starts_with('/') || q.starts_with('>') {
                state.app.clear_query();
            }
        }
        Err(reason) => {
            let msg = rgy_launcher::text::cas_skin_error_notice(state.lang, &reason);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
    }
    paint(state)
}

fn cas_skin_export_interactive(state: &mut State) -> Control {
    let dir = crate::cas_skins::skins_dir();
    let base_name = if rgy_launcher::Theme::is_inherit(&state.settings.cas_palette.template) {
        format!("cas-{}", state.settings.cas_syntax.name())
    } else {
        format!(
            "{}-{}",
            state.settings.cas_palette.template,
            state.settings.cas_syntax.name()
        )
    };
    let default_file = format!(
        "{}.{}",
        rgy_launcher::slugify_skin_name(&base_name),
        rgy_launcher::CAS_SKIN_EXT
    );
    let title = rgy_launcher::text::action_cas_skin_export_label(state.lang);
    let chosen = if !state.hwnd.is_null() {
        crate::cas_skins::pick_export_path(state.hwnd, dir.as_deref(), Some(&default_file), title)
    } else {
        dir.map(|d| d.join(&default_file))
    };
    let Some(path) = chosen else {
        return paint(state);
    };
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&base_name)
        .to_string();
    cas_skin_export_to_path(state, &path, &stem)
}

fn cas_skin_import_from_path(state: &mut State, path: &std::path::Path) -> Control {
    let themes_dir = crate::custom_themes::themes_dir();
    let icons_dir = crate::custom_icons::icons_dir();
    let skins_dir = crate::cas_skins::skins_dir();
    let decoded = (|| -> Result<(rgy_launcher::CasSkinManifest, rgy_launcher::CasSkinVisual, usize), String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("cannot read skin: {e}"))?;
        if !meta.is_file() || meta.len() > rgy_launcher::cas_skin::MAX_CONTAINER_BYTES as u64 {
            return Err(String::from("skin file is missing or exceeds 6 MiB limit"));
        }
        let raw_zip = std::fs::read(path).map_err(|e| format!("read failed: {e}"))?;
        let bundle = rgy_launcher::decode_cas_theme_zip(&raw_zip)?;
        crate::cas_skins::apply_skin_bundle(
            &bundle,
            Some(&raw_zip),
            Some(path),
            &mut state.settings,
            themes_dir.as_deref(),
            icons_dir.as_deref(),
            skins_dir.as_deref(),
        )
    })();
    match decoded {
        Ok((manifest, visual, asset_count)) => {
            state.cas_skin_preview_origin = None;
            state.cas_skin_visual = Some(visual.clone());
            crate::cas_skins::save_active_visual(skins_dir.as_deref(), Some(&visual));
            let (custom_themes, _) = crate::custom_themes::load_all_with_problems();
            state.custom_themes = custom_themes;
            refresh_resolved_icons(state);
            save_settings(state);
            let q = state.app.query().text().trim();
            if q.starts_with('/') || q.starts_with('>') {
                state.app.clear_query();
            }
            let msg = rgy_launcher::text::cas_skin_imported_notice(
                state.lang,
                &manifest.name,
                asset_count,
            );
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
        Err(reason) => {
            let msg = rgy_launcher::text::cas_skin_error_notice(state.lang, &reason);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
    }
    paint(state)
}

fn open_cas_skin_palette(state: &mut State) -> Control {
    capture_cas_skin_origin(state);
    let mut rows: Vec<(String, String)> = Vec::new();
    for builtin in rgy_launcher::builtin_skins() {
        let slug = rgy_launcher::slugify_skin_name(&builtin.manifest.name);
        rows.push((
            format!("★ {}", builtin.manifest.name),
            format!("{CAS_SKIN_BUILTIN_PREFIX}{slug}"),
        ));
    }
    if let Some(dir) = crate::cas_skins::skins_dir() {
        for entry in crate::cas_skins::list_skins(&dir) {
            rows.push((entry.name, entry.path.display().to_string()));
        }
    }
    rows.push((
        rgy_launcher::text::cas_skin_browse_label(state.lang).to_string(),
        CAS_SKIN_BROWSE_SENTINEL.to_string(),
    ));
    rows.push((
        rgy_launcher::text::cas_skin_export_row_label(state.lang).to_string(),
        CAS_SKIN_EXPORT_SENTINEL.to_string(),
    ));
    state.palette_kind = Some(PaletteKind::CasSkin);
    state.palette_touched = false;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    preview_highlighted_theme(state);
    paint(state)
}

fn open_cas_skin_remove_palette(state: &mut State) -> Control {
    let mut rows: Vec<(String, String)> = Vec::new();
    if let Some(dir) = crate::cas_skins::skins_dir() {
        for entry in crate::cas_skins::list_skins(&dir) {
            let slug = rgy_launcher::slugify_skin_name(&entry.name);
            rows.push((entry.name, slug));
        }
    }
    if rows.is_empty() {
        let msg = rgy_launcher::text::cas_skin_error_notice(state.lang, "no installed skins");
        state.note = Some(msg.clone());
        state.app.set_warnings(vec![msg]);
        return paint(state);
    }
    state.palette_kind = Some(PaletteKind::CasSkinRemove);
    state.palette_touched = false;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    paint(state)
}

fn open_cas_tokens_palette(state: &mut State) -> Control {
    let base_theme = resolve_overlay_theme(state);
    let cas_theme = resolve_cas_theme(state, base_theme);
    let active = state.settings.resolve_cas_syntax_colors(cas_theme);
    let rows: Vec<(String, String)> = rgy_launcher::CasSyntaxOverrides::ROLES
        .iter()
        .enumerate()
        .map(|(i, &role)| {
            let hex = match role {
                "number" => active.number.hex(),
                "command" => active.command.hex(),
                "operator" => active.operator.hex(),
                "variable" => active.variable.hex(),
                "unit" => active.unit.hex(),
                _ => active.comment.hex(),
            };
            let suffix = if state.settings.cas_syntax_overrides.get_role(role).is_some() {
                format!("{hex} *")
            } else {
                hex
            };
            (role.to_string(), format!("{i}|{suffix}"))
        })
        .collect();
    state.palette_kind = Some(PaletteKind::CasSyntaxTokenList);
    state.palette_touched = false;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    paint(state)
}

fn open_cas_token_color_palette(state: &mut State, role_idx: usize) -> Control {
    if state.cas_token_preview_origin.is_none() {
        state.cas_token_preview_origin = Some(state.settings.cas_syntax_overrides);
    }
    let rows: Vec<(String, String)> = CAS_TOKEN_SWATCHES
        .iter()
        .map(|(label, val)| ((*label).to_string(), (*val).to_string()))
        .collect();
    state.palette_kind = Some(PaletteKind::CasSyntaxTokenColor(role_idx));
    state.palette_touched = false;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    paint(state)
}

fn open_icon_slots_palette(state: &mut State) -> Control {
    let rows: Vec<(String, String)> = rgy_launcher::IconSlot::ALL
        .iter()
        .map(|&slot| {
            let cur = state
                .settings
                .icons
                .overrides
                .get(&slot)
                .map(String::as_str)
                .unwrap_or(slot.text_badge());
            (slot.name().to_string(), cur.to_string())
        })
        .collect();
    state.palette_kind = Some(PaletteKind::CasIconSlotList);
    state.palette_touched = false;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    paint(state)
}

fn open_icon_slot_value_palette(state: &mut State, slot: rgy_launcher::IconSlot) -> Control {
    let rows: Vec<(String, String)> = CAS_ICON_GLYPHS
        .iter()
        .map(|(label, val)| ((*label).to_string(), (*val).to_string()))
        .collect();
    state.palette_kind = Some(PaletteKind::CasIconSlotValue(slot));
    state.palette_touched = false;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    paint(state)
}

fn cas_skin_browse_interactive(state: &mut State) -> Control {
    let dir = crate::cas_skins::skins_dir();
    let title = rgy_launcher::text::action_cas_skin_import_label(state.lang);
    if !state.hwnd.is_null()
        && let Some(path) = crate::cas_skins::pick_import_path(state.hwnd, dir.as_deref(), title)
    {
        return cas_skin_import_from_path(state, &path);
    }
    paint(state)
}

/// Visible row count inside the active CAS pane, matching layout geometry.
fn calc_visible_rows(state: &State, sheet: &rgy_launcher::CalcSheet) -> usize {
    let (text, caret) = if state.calc_results_focused {
        (
            state.calc_results_box.text(),
            state.calc_results_box.caret(),
        )
    } else {
        (state.app.query().text(), state.app.query().caret())
    };
    let q_lines = rgy_launcher::query::split_lines(text);
    let (active_line, _) = rgy_launcher::query::caret_line_col(&q_lines, caret);
    let has_diag = sheet
        .diagnostics
        .get(active_line)
        .and_then(|d| d.as_deref())
        .is_some();
    let has_sig = !state.calc_results_focused
        && rgy_launcher::cas_signature_hint(state.app.query().text(), state.app.query().caret())
            .is_some_and(|s| !s.is_empty());
    let has_footer = !sheet.summary.is_empty() || has_diag || has_sig;
    paint_layout(state).calc_visible_rows_with(
        has_footer,
        sheet.plot.is_some(),
        state.calc_plot_expanded,
        state.calc_plot_height,
    )
}

/// Keep the active RGXY Calculator caret line inside the visible scroll window.
fn sync_calc_scroll(state: &mut State) {
    let (text, caret) = if state.calc_results_focused {
        (
            state.calc_results_box.text(),
            state.calc_results_box.caret(),
        )
    } else {
        (state.app.query().text(), state.app.query().caret())
    };
    let lines = rgy_launcher::query::split_lines(text);
    let (caret_line, _) = rgy_launcher::query::caret_line_col(&lines, caret);
    let visible = active_calc_sheet(state)
        .map(|sheet| calc_visible_rows(state, &sheet))
        .unwrap_or_else(|| lines.len().clamp(4, 12));
    let max_scroll = lines.len().saturating_sub(visible);
    let current = state.calc_scroll.min(max_scroll);
    state.calc_scroll = if caret_line < current {
        caret_line
    } else if caret_line >= current.saturating_add(visible) {
        rgy_launcher::query::visible_line_window(lines.len(), caret_line, visible).0
    } else {
        current
    };
}

/// Whether the field is an inline calculator expression (auto-detected or `= ...`).
fn the_line_is_calc(state: &State, key: Key) -> bool {
    if !state.settings.calc_enabled {
        return false;
    }
    active_calc_sheet(state).is_some()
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

/// Resolve the independent CAS theme for `state` (inheriting `overlay_theme` when `cas.theme == "inherit"`).
fn resolve_cas_theme(state: &State, overlay_theme: rgy_launcher::Theme) -> rgy_launcher::Theme {
    let custom_refs: Vec<(&str, rgy_launcher::Theme)> = state
        .custom_themes
        .iter()
        .map(|(n, t)| (n.as_str(), *t))
        .collect();
    state
        .settings
        .resolve_cas_theme(overlay_theme, !state.system_light, &custom_refs)
}

/// Ordered list of all available CAS theme names (`inherit`, `auto`, built-ins, custom).
fn all_cas_theme_names(state: &State) -> Vec<String> {
    let mut out = vec![rgy_launcher::Theme::INHERIT.to_string()];
    out.extend(all_theme_names(state, true));
    out
}

/// Matching CAS theme names (case-insensitive substring) across `inherit`, `auto`, built-ins, and custom.
fn matching_cas_theme_names(state: &State, partial: &str) -> Vec<String> {
    let needle = partial.trim().to_ascii_lowercase();
    all_cas_theme_names(state)
        .into_iter()
        .filter(|name| needle.is_empty() || name.to_ascii_lowercase().contains(&needle))
        .collect()
}

/// Format `cas.theme` value in the Settings panel.
fn format_cas_theme_value(state: &State, text: &Text) -> String {
    let name = &state.settings.cas_palette.template;
    if rgy_launcher::Theme::is_inherit(name) {
        return rgy_launcher::text::cas_theme_inherit(state.lang).to_string();
    }
    format_theme_value(state, name, text)
}

/// Summary badge shown on each `PaletteKind::CasTheme` row.
fn cas_theme_palette_summary(state: &State, name: &str) -> String {
    if rgy_launcher::Theme::is_inherit(name) {
        return rgy_launcher::text::cas_theme_inherit(state.lang).to_string();
    }
    theme_palette_summary(state, name)
}

/// Matching CAS syntax palette names (case-insensitive substring).
fn matching_cas_syntax_names(partial: &str) -> Vec<String> {
    let needle = partial.trim().to_ascii_lowercase();
    rgy_launcher::CasSyntax::ALL
        .iter()
        .map(|p| p.name().to_string())
        .filter(|name| needle.is_empty() || name.contains(&needle))
        .collect()
}

/// Summary showing hex codes for `num · cmd · op · var` on each `PaletteKind::CasSyntax` row.
fn cas_syntax_palette_summary(state: &State, name: &str) -> String {
    let Some(preset) = rgy_launcher::CasSyntax::named(name) else {
        return String::new();
    };
    let cas_theme = resolve_cas_theme(state, resolve_overlay_theme(state));
    let c = preset.colors(cas_theme);
    format!(
        "123 {} · fn {} · +- {} · x {}",
        c.number.hex(),
        c.command.hex(),
        c.operator.hex(),
        c.variable.hex()
    )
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

/// Build the dark/light + colour hex summary shown on each `/theme` palette row.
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
        Some(PaletteKind::CasTheme) => {
            if let Some((name, _)) = state.app.palette_rows().get(idx) {
                state.settings.cas_palette.template = name.clone();
            }
        }
        Some(PaletteKind::CasFont) => {
            if let Some((name, _)) = state.app.palette_rows().get(idx) {
                state.settings.cas_font = name.clone();
            }
        }
        Some(PaletteKind::CasSyntax) => {
            if let Some((name, _)) = state.app.palette_rows().get(idx)
                && let Some(preset) = rgy_launcher::CasSyntax::named(name)
            {
                state.settings.cas_syntax = preset;
            }
        }
        Some(PaletteKind::CasSyntaxTokenColor(role_idx)) => {
            if let Some(&role) = rgy_launcher::CasSyntaxOverrides::ROLES.get(role_idx)
                && let Some((_, val)) = state.app.palette_rows().get(idx).cloned()
            {
                let rgb = if val == CAS_RESET_SENTINEL {
                    None
                } else {
                    rgy_launcher::Rgb::parse(&val)
                };
                state.settings.cas_syntax_overrides.set_role(role, rgb);
            }
        }
        Some(PaletteKind::CasSkin) => {
            if let Some((_, val)) = state.app.palette_rows().get(idx).cloned() {
                if let Some(slug) = val.strip_prefix(CAS_SKIN_BUILTIN_PREFIX) {
                    if let Some(bundle) = rgy_launcher::builtin_skins()
                        .into_iter()
                        .find(|b| rgy_launcher::slugify_skin_name(&b.manifest.name) == slug)
                    {
                        preview_cas_skin_bundle_in_memory(state, &bundle);
                    }
                } else if val != CAS_SKIN_BROWSE_SENTINEL
                    && val != CAS_SKIN_EXPORT_SENTINEL
                    && let Ok(bundle) =
                        crate::cas_skins::decode_skin_preview(std::path::Path::new(&val))
                {
                    preview_cas_skin_bundle_in_memory(state, &bundle);
                }
            }
        }
        Some(PaletteKind::Icons) => {
            if let Some((name, _)) = state.app.palette_rows().get(idx) {
                state.settings.icons.style = name.clone();
                refresh_resolved_icons(state);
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
    if let Some(cas_origin) = state.cas_theme_preview_origin.take() {
        state.settings.cas_palette.template = cas_origin;
    }
    if let Some(font_origin) = state.cas_font_preview_origin.take() {
        state.settings.cas_font = font_origin;
    }
    if let Some(syn_origin) = state.cas_syntax_preview_origin.take() {
        state.settings.cas_syntax = syn_origin;
    }
    if let Some(tok_origin) = state.cas_token_preview_origin.take() {
        state.settings.cas_syntax_overrides = tok_origin;
    }
    if let Some(skin_origin) = state.cas_skin_preview_origin.take() {
        state.settings.cas_palette.template = skin_origin.cas_template;
        state.settings.cas_palette.overrides = skin_origin.cas_overrides;
        state.settings.cas_syntax = skin_origin.cas_syntax;
        state.settings.cas_syntax_overrides = skin_origin.cas_syntax_overrides;
        state.settings.cas_font = skin_origin.cas_font;
        state.settings.cas_font_size = skin_origin.cas_font_size;
        state.settings.icons = skin_origin.icons;
        state.resolved_icons = skin_origin.resolved_icons;
        state.cas_skin_visual = skin_origin.visual;
    }
    if let Some(icon_origin) = state.icons_preview_origin.take() {
        state.settings.icons.style = icon_origin;
        refresh_resolved_icons(state);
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

/// Build filtered rows for the searchable global-hotkey picker, supporting both curated presets and free-form custom shortcuts (e.g.
fn hotkey_palette_rows(filter: &str, current: Hotkey, lang: Lang) -> Vec<(String, String)> {
    let trimmed = filter.trim();
    let needle = if trimmed.is_ascii() {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_lowercase()
    };
    let mut rows = Vec::new();
    if needle.is_empty() {
        rows.push((
            rgy_launcher::text::hotkey_record_label(lang).to_string(),
            String::from("__record__"),
        ));
    }
    let preset_spells: Vec<String> = HOTKEY_PRESETS
        .iter()
        .map(|preset| preset.hotkey.spell())
        .collect();

    if !needle.is_empty() {
        if let Some(parsed) = Hotkey::parse_flexible(trimmed) {
            let spelled = parsed.spell();
            if !preset_spells.iter().any(|s| s == &spelled) {
                rows.push((format!("Custom · {}", parsed.display()), spelled));
            }
        }
    } else if !HOTKEY_PRESETS
        .iter()
        .any(|preset| current.matches_preset(preset.hotkey))
    {
        rows.push((
            format!("{} · current custom", current.display()),
            current.spell(),
        ));
    }

    for (preset, spelled) in HOTKEY_PRESETS.iter().zip(preset_spells) {
        if needle.is_empty()
            || contains_icase(preset.label, &needle)
            || contains_icase(preset.hint, &needle)
            || contains_icase(&spelled, &needle)
        {
            rows.push((format!("{} · {}", preset.label, preset.hint), spelled));
        }
    }
    rows
}

/// Open the searchable picker over [`HOTKEY_PRESETS`] and custom combos.
fn open_hotkey_palette(state: &mut State) {
    revert_theme_preview(state);
    state.palette_filter.clear();
    state.palette_kind = Some(PaletteKind::Hotkey);
    state.palette_touched = false;
    let current = state.settings.overlay.hotkey;
    let rows = hotkey_palette_rows("", current, state.lang);
    let sel = rows
        .iter()
        .position(|(_, spelled)| {
            Hotkey::parse(spelled).is_some_and(|hk| current.matches_preset(hk))
        })
        .unwrap_or(0);
    state.app.open_palette(rows);
    state.app.palette_select(sel);
}

/// Open `Mode::Palette` for choosing accessible swatches (`/vision` / `Setting::VisionAccent` / `VisionMatch`).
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

/// Open `Mode::Palette` populated with `names` for independent CAS theme selection.
fn open_cas_theme_palette(state: &mut State, names: Vec<String>, preview_first: bool) {
    if names.is_empty() {
        return;
    }
    if state.cas_theme_preview_origin.is_none() {
        state.cas_theme_preview_origin = Some(state.settings.cas_palette.template.clone());
    }
    let origin = state
        .cas_theme_preview_origin
        .as_deref()
        .unwrap_or(&state.settings.cas_palette.template);
    let rows: Vec<(String, String)> = names
        .iter()
        .map(|name| (name.clone(), cas_theme_palette_summary(state, name)))
        .collect();
    let changed_kind = state.palette_kind != Some(PaletteKind::CasTheme);
    state.palette_kind = Some(PaletteKind::CasTheme);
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

fn open_cas_font_palette(state: &mut State) {
    if state.system_fonts.is_none() {
        state.system_fonts = Some(crate::system_fonts::installed());
    }
    if state.cas_font_preview_origin.is_none() {
        state.cas_font_preview_origin = Some(state.settings.cas_font.clone());
    }
    let origin = state
        .cas_font_preview_origin
        .clone()
        .unwrap_or_else(|| state.settings.cas_font.clone());
    let rows = match state.system_fonts.as_deref() {
        Some(fonts) => crate::system_fonts::filter_rows("", fonts, state.lang),
        None => Vec::new(),
    };
    let pos = rows
        .iter()
        .position(|(name, _)| name.eq_ignore_ascii_case(&origin))
        .unwrap_or(0);
    state.palette_filter.clear();
    let changed_kind = state.palette_kind != Some(PaletteKind::CasFont);
    state.palette_kind = Some(PaletteKind::CasFont);
    if changed_kind {
        state.palette_touched = false;
    }
    state.app.open_palette(rows);
    state.app.palette_select(pos);
}

/// Open `Mode::Palette` populated with code-editor CAS syntax color palettes.
fn open_cas_syntax_palette(state: &mut State, names: Vec<String>, preview_first: bool) {
    if names.is_empty() {
        return;
    }
    if state.cas_syntax_preview_origin.is_none() {
        state.cas_syntax_preview_origin = Some(state.settings.cas_syntax);
    }
    let origin = state
        .cas_syntax_preview_origin
        .unwrap_or(state.settings.cas_syntax)
        .name();
    let rows: Vec<(String, String)> = names
        .iter()
        .map(|name| (name.clone(), cas_syntax_palette_summary(state, name)))
        .collect();
    let changed_kind = state.palette_kind != Some(PaletteKind::CasSyntax);
    state.palette_kind = Some(PaletteKind::CasSyntax);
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

/// Re-resolve `state.resolved_icons` from `state.settings.icons` and the user's `icons/` folder.
fn refresh_resolved_icons(state: &mut State) {
    let dir = crate::custom_icons::icons_dir();
    state.resolved_icons =
        crate::custom_icons::resolve_icons(&state.settings.icons, dir.as_deref());
}

/// All selectable icon styles: 7 built-in styles plus any custom user packs in `icons/`.
fn all_icon_style_names() -> Vec<String> {
    let mut names: Vec<String> = rgy_launcher::IconStyle::ALL
        .iter()
        .map(|s| s.name().to_string())
        .collect();
    if let Some(dir) = crate::custom_icons::icons_dir() {
        for pack in crate::custom_icons::discover_packs(&dir) {
            if !names.iter().any(|n| n == &pack) {
                names.push(pack);
            }
        }
    }
    names
}

fn matching_icon_style_names(query: &str) -> Vec<String> {
    let q = query.trim().to_ascii_lowercase();
    all_icon_style_names()
        .into_iter()
        .filter(|name| q.is_empty() || name.to_ascii_lowercase().contains(&q))
        .collect()
}

fn icon_style_palette_summary(name: &str, lang: Lang) -> String {
    match rgy_launcher::IconStyle::named(name) {
        Some(rgy_launcher::IconStyle::System) => match lang {
            Lang::Portuguese => "ícones nativos do sistema + pasta/disquete no CAS".to_string(),
            _ => "native OS icons + folder/floppy in CAS".to_string(),
        },
        Some(rgy_launcher::IconStyle::Minimal) => match lang {
            Lang::Portuguese => "linhas geométricas minimalistas + setas no CAS".to_string(),
            _ => "minimal geometric line-art + tray arrows in CAS".to_string(),
        },
        Some(rgy_launcher::IconStyle::Classic) => match lang {
            Lang::Portuguese => "ícones vetoriais preenchidos estilo clássico".to_string(),
            _ => "classic filled pixel-aligned vector icons".to_string(),
        },
        Some(rgy_launcher::IconStyle::Rounded) => match lang {
            Lang::Portuguese => "ícones modernos arredondados com cor do tema".to_string(),
            _ => "soft rounded theme-tinted icons".to_string(),
        },
        Some(rgy_launcher::IconStyle::Mono) => match lang {
            Lang::Portuguese => "contorno monocromático limpo".to_string(),
            _ => "clean monochrome outline icons".to_string(),
        },
        Some(rgy_launcher::IconStyle::Text) => match lang {
            Lang::Portuguese => "selos de texto (DIR, DOC, IMG, Abrir, Salvar)".to_string(),
            _ => "typographic pills (DIR, DOC, IMG, Open, Save)".to_string(),
        },
        Some(rgy_launcher::IconStyle::Hidden) => match lang {
            Lang::Portuguese => "sem ícones nas linhas · botões de texto no CAS".to_string(),
            _ => "no row icons · compact text buttons in CAS".to_string(),
        },
        None => match lang {
            Lang::Portuguese => "pacote personalizado em icons/".to_string(),
            _ => "custom icon pack in icons/".to_string(),
        },
    }
}

/// Open `Mode::Palette` populated with built-in icon styles and discovered custom packs.
fn open_icons_palette(state: &mut State, names: Vec<String>, preview_first: bool) {
    if names.is_empty() {
        return;
    }
    if state.icons_preview_origin.is_none() {
        state.icons_preview_origin = Some(state.settings.icons.style.clone());
    }
    let origin = state
        .icons_preview_origin
        .as_deref()
        .unwrap_or(&state.settings.icons.style);
    let rows: Vec<(String, String)> = names
        .iter()
        .map(|name| (name.clone(), icon_style_palette_summary(name, state.lang)))
        .collect();
    let changed_kind = state.palette_kind != Some(PaletteKind::Icons);
    state.palette_kind = Some(PaletteKind::Icons);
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
            .strip_prefix("icons")
            .or_else(|| rest.strip_prefix("icon-style"))
            .or_else(|| rest.strip_prefix("cas-icons"))
            .and_then(|s| s.strip_prefix(char::is_whitespace))
            .map(str::trim)
        {
            let matches = matching_icon_style_names(partial);
            if !matches.is_empty() {
                open_icons_palette(state, matches, true);
                return;
            }
        }
        if let Some(partial) = rest
            .strip_prefix("cas-syntax")
            .or_else(|| rest.strip_prefix("cas-palette"))
            .and_then(|s| s.strip_prefix(char::is_whitespace))
            .map(str::trim)
        {
            let matches = matching_cas_syntax_names(partial);
            if !matches.is_empty() {
                open_cas_syntax_palette(state, matches, true);
                return;
            }
        }
        if let Some(partial) = rest
            .strip_prefix("cas-theme")
            .or_else(|| rest.strip_prefix("calc-theme"))
            .and_then(|s| s.strip_prefix(char::is_whitespace))
            .map(str::trim)
        {
            let matches = matching_cas_theme_names(state, partial);
            if !matches.is_empty() {
                open_cas_theme_palette(state, matches, true);
                return;
            }
        }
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
        if !rest.chars().any(char::is_whitespace) && (lead == '>' || !rest.contains('/')) {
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
            state.pending_tab_import = None;
            state.pending_tab_imports.clear();
            state.pending_tab_batch.clear();
            state.pending_uri_import = None;
            state.palette_filter.clear();
            paint(state)
        }
        Key::Tab => accept_palette(state, false),
        Key::Enter => {
            if matches!(
                state.palette_kind,
                Some(
                    PaletteKind::Command(_)
                        | PaletteKind::Theme
                        | PaletteKind::CasTheme
                        | PaletteKind::CasFont
                        | PaletteKind::CasSyntax
                        | PaletteKind::Icons
                        | PaletteKind::CasSkin
                        | PaletteKind::CasSkinRemove
                        | PaletteKind::CasSyntaxTokenList
                        | PaletteKind::CasSyntaxTokenColor(_)
                        | PaletteKind::CasIconSlotList
                        | PaletteKind::CasIconSlotValue(_)
                        | PaletteKind::CasDraft
                        | PaletteKind::TabFilter
                        | PaletteKind::TabImportConflict
                        | PaletteKind::TabBatchImport
                        | PaletteKind::TabProfile
                        | PaletteKind::ProjectTabs
                        | PaletteKind::TabUriConfirm
                        | PaletteKind::Language
                        | PaletteKind::VisionColor(_)
                        | PaletteKind::Hotkey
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
                Some(
                    PaletteKind::Language
                        | PaletteKind::CasFont
                        | PaletteKind::VisionColor(_)
                        | PaletteKind::Hotkey
                        | PaletteKind::TabFilter
                        | PaletteKind::TabProfile
                        | PaletteKind::ProjectTabs
                )
            ) =>
        {
            if other == Key::Delete
                && matches!(
                    state.palette_kind,
                    Some(PaletteKind::TabFilter | PaletteKind::TabProfile)
                )
            {
                return tabfilter_palette_delete_selected(state);
            }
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
                Some(PaletteKind::CasFont) => match state.system_fonts.as_deref() {
                    Some(fonts) => {
                        crate::system_fonts::filter_rows(&state.palette_filter, fonts, state.lang)
                    }
                    None => Vec::new(),
                },
                Some(PaletteKind::VisionColor(_)) => {
                    vision_color_palette_rows(&state.palette_filter, text)
                }
                Some(PaletteKind::Hotkey) => hotkey_palette_rows(
                    &state.palette_filter,
                    state.settings.overlay.hotkey,
                    state.lang,
                ),
                Some(PaletteKind::TabFilter) => build_tabfilter_palette_rows(state),
                Some(PaletteKind::TabProfile) => build_tab_profile_palette_rows(state),
                Some(PaletteKind::ProjectTabs) => build_project_tabs_palette_rows(state),
                _ => Vec::new(),
            };
            state.app.set_palette_rows(rows);
            if !state.app.palette_rows().is_empty() {
                state.app.palette_select(0);
                preview_highlighted_theme(state);
            }
            paint(state)
        }
        Key::Char(d) if d.is_ascii_digit() => {
            let active = active_settings_rows(state);
            let index = state
                .app
                .settings_index()
                .min(active.len().saturating_sub(1));
            if let Some(
                setting @ (Setting::MaxResults
                | Setting::Width
                | Setting::Alpha
                | Setting::WheelDelta
                | Setting::ScrollFast),
            ) = active.get(index).copied()
            {
                if let Some(key) = setting
                    .keys(&state.settings.bindings)
                    .iter()
                    .find(|key| state.held.holds(key))
                {
                    let text = Text::for_lang(state.lang);
                    state.note = Some(text.settings_held.replace("{key}", key));
                    return paint(state);
                }
                let mut typed = rgy_launcher::Query::new();
                typed.set_text(d.to_string());
                state.editing = Some((setting, typed));
                state.note = None;
                return paint(state);
            }
            disarm_settings_confirms(state);
            state.app.settings_closed();
            on_key(state, Key::Char(d))
        }
        other => {
            let keep_filter_typing = matches!(
                state.palette_kind,
                Some(
                    PaletteKind::Theme
                        | PaletteKind::CasTheme
                        | PaletteKind::CasFont
                        | PaletteKind::CasSyntax
                        | PaletteKind::Icons,
                )
            ) && matches!(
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
            state.app.select_all();
            state.app.insert_str(&chosen);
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
            if chosen.ends_with(':') {
                state.app.insert_str(&chosen);
            } else {
                state.app.insert_str(&format!("{chosen} "));
            }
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
        Some(PaletteKind::CasTheme) => {
            let text = Text::for_lang(state.lang);
            if state.held.holds("cas.theme") || state.held.holds("calc.theme") {
                revert_theme_preview(state);
                state
                    .app
                    .set_warnings(vec![text.settings_held.replace("{key}", "cas.theme")]);
                return paint(state);
            }
            state.cas_theme_preview_origin = None;
            state.settings.cas_palette.template = chosen.clone();
            save_settings(state);
            let q = state.app.query().text().trim();
            if q.starts_with('/') || q.starts_with('>') {
                state.app.clear_query();
            }
            let display = if rgy_launcher::Theme::is_inherit(&chosen) {
                rgy_launcher::text::cas_theme_inherit(state.lang)
            } else {
                chosen.as_str()
            };
            let msg = rgy_launcher::text::cas_theme_applied(state.lang, display);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            paint(state)
        }
        Some(PaletteKind::CasFont) => {
            let text = Text::for_lang(state.lang);
            if state.held.holds("cas.font") || state.held.holds("calc.font") {
                revert_theme_preview(state);
                state
                    .app
                    .set_warnings(vec![text.settings_held.replace("{key}", "cas.font")]);
                return paint(state);
            }
            state.cas_font_preview_origin = None;
            state.settings.cas_font = chosen.clone();
            save_settings(state);
            let msg = rgy_launcher::text::cas_font_applied(state.lang, &chosen);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            paint(state)
        }
        Some(PaletteKind::CasDraft) => {
            let path = std::path::PathBuf::from(chosen_val);
            cas_load_from_path(state, &path)
        }
        Some(PaletteKind::CasSkin) => {
            if chosen_val == CAS_SKIN_BROWSE_SENTINEL {
                revert_theme_preview(state);
                cas_skin_browse_interactive(state)
            } else if chosen_val == CAS_SKIN_EXPORT_SENTINEL {
                revert_theme_preview(state);
                cas_skin_export_interactive(state)
            } else if let Some(slug) = chosen_val.strip_prefix(CAS_SKIN_BUILTIN_PREFIX) {
                cas_skin_apply_builtin(state, slug)
            } else {
                let path = std::path::PathBuf::from(chosen_val);
                cas_skin_import_from_path(state, &path)
            }
        }
        Some(PaletteKind::CasSkinRemove) => {
            let themes_dir = crate::custom_themes::themes_dir();
            let icons_dir = crate::custom_icons::icons_dir();
            let skins_dir = crate::cas_skins::skins_dir();
            match crate::cas_skins::remove_skin(
                &chosen_val,
                themes_dir.as_deref(),
                icons_dir.as_deref(),
                skins_dir.as_deref(),
            ) {
                Ok(slug) => {
                    crate::cas_skins::save_active_visual(skins_dir.as_deref(), None);
                    state.cas_skin_visual = None;
                    let (custom_themes, _) = crate::custom_themes::load_all_with_problems();
                    state.custom_themes = custom_themes;
                    refresh_resolved_icons(state);
                    let msg = rgy_launcher::text::cas_skin_removed_notice(state.lang, &slug);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                }
                Err(reason) => {
                    let msg = rgy_launcher::text::cas_skin_error_notice(state.lang, &reason);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                }
            }
            paint(state)
        }
        Some(PaletteKind::CasSyntaxTokenList) => {
            let role_idx = chosen_val
                .split('|')
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            open_cas_token_color_palette(state, role_idx)
        }
        Some(PaletteKind::CasSyntaxTokenColor(role_idx)) => {
            if let Some(&role) = rgy_launcher::CasSyntaxOverrides::ROLES.get(role_idx) {
                state.cas_token_preview_origin = None;
                let rgb = if chosen_val == CAS_RESET_SENTINEL {
                    None
                } else {
                    rgy_launcher::Rgb::parse(&chosen_val)
                };
                state.settings.cas_syntax_overrides.set_role(role, rgb);
                save_settings(state);
                let val_desc = rgb
                    .map(|c| c.hex())
                    .unwrap_or_else(|| String::from("default"));
                let msg = format!("cas.syntax.{role} = {val_desc}");
                state.note = Some(msg.clone());
                state.app.set_warnings(vec![msg]);
            }
            paint(state)
        }
        Some(PaletteKind::CasIconSlotList) => {
            if let Some(slot) = rgy_launcher::IconSlot::named(&chosen) {
                open_icon_slot_value_palette(state, slot)
            } else {
                paint(state)
            }
        }
        Some(PaletteKind::CasIconSlotValue(slot)) => {
            if chosen_val == CAS_RESET_SENTINEL {
                state.settings.icons.overrides.remove(&slot);
            } else {
                state.settings.icons.overrides.insert(slot, chosen_val);
            }
            refresh_resolved_icons(state);
            save_settings(state);
            let msg = rgy_launcher::text::icon_style_applied(state.lang, slot.name());
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            paint(state)
        }
        Some(PaletteKind::TabFilter) => {
            state.palette_filter.clear();
            match chosen_val.as_str() {
                TABFILTER_BROWSE_SENTINEL => tabfilter_import_browse_interactive(state),
                TABFILTER_EXPORT_SENTINEL => {
                    let active = state.app.tabs().active();
                    tabfilter_export_interactive(state, active)
                }
                TABFILTER_EXPORT_ALL_SENTINEL => tabfilter_export_all_interactive(state),
                TABFILTER_PASTE_SENTINEL => tabfilter_paste_from_clipboard(state),
                TABFILTER_COPY_URI_SENTINEL => {
                    let active = state.app.tabs().active();
                    tabfilter_copy_tab_at(state, active, false)
                }
                TABFILTER_COPY_TSV_SENTINEL => {
                    let active = state.app.tabs().active();
                    tabfilter_copy_tab_at(state, active, true)
                }
                TABFILTER_OPEN_DIR_SENTINEL => tabfilter_open_library_folder(state),
                _ => {
                    let path = std::path::PathBuf::from(chosen_val);
                    tabfilter_import_from_path(state, &path)
                }
            }
        }
        Some(PaletteKind::TabImportConflict) => tabfilter_conflict_execute(state, &chosen_val),
        Some(PaletteKind::TabBatchImport) => tabfilter_batch_execute(state, &chosen_val),
        Some(PaletteKind::TabProfile) => tabfilter_profile_execute(state, &chosen_val),
        Some(PaletteKind::ProjectTabs) => project_tabs_execute(state, &chosen_val),
        Some(PaletteKind::TabUriConfirm) => tabfilter_uri_confirm_execute(state, &chosen_val),
        Some(PaletteKind::CasSyntax) => {
            let text = Text::for_lang(state.lang);
            if state.held.holds("cas.syntax") || state.held.holds("calc.syntax") {
                revert_theme_preview(state);
                state
                    .app
                    .set_warnings(vec![text.settings_held.replace("{key}", "cas.syntax")]);
                return paint(state);
            }
            if let Some(preset) = rgy_launcher::CasSyntax::named(&chosen) {
                state.cas_syntax_preview_origin = None;
                state.settings.cas_syntax = preset;
                save_settings(state);
                let q = state.app.query().text().trim();
                if q.starts_with('/') || q.starts_with('>') {
                    state.app.clear_query();
                }
                let msg = rgy_launcher::text::cas_syntax_applied(state.lang, preset.name());
                state.note = Some(msg.clone());
                state.app.set_warnings(vec![msg]);
            }
            paint(state)
        }
        Some(PaletteKind::Icons) => {
            let text = Text::for_lang(state.lang);
            if state.held.holds("icons.style")
                || state.held.holds("icon.style")
                || state.held.holds("cas.icons")
            {
                revert_theme_preview(state);
                state
                    .app
                    .set_warnings(vec![text.settings_held.replace("{key}", "icons.style")]);
                return paint(state);
            }
            state.icons_preview_origin = None;
            state.settings.icons.style = chosen.clone();
            refresh_resolved_icons(state);
            save_settings(state);
            let q = state.app.query().text().trim();
            if q.starts_with('/') || q.starts_with('>') {
                state.app.clear_query();
            }
            let msg = rgy_launcher::text::icon_style_applied(state.lang, &chosen);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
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
        Some(PaletteKind::Hotkey) => {
            if state.held.holds("hotkey") {
                let text = Text::for_lang(state.lang);
                state
                    .app
                    .set_warnings(vec![text.settings_held.replace("{key}", "hotkey")]);
                return paint(state);
            }
            if chosen_val == "__record__" {
                state.palette_filter.clear();
                state.capturing_hotkey = true;
                state.note = Some(rgy_launcher::text::hotkey_record_prompt(state.lang).to_string());
                return paint(state);
            }
            state.palette_filter.clear();
            if let Some(hk) = Hotkey::parse(&chosen_val) {
                state.settings.overlay.hotkey = hk;
                rearm(state);
                save_settings(state);
            }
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
            // A click on another row moves the selection there, and a selection that moved is the user doing something else: an action armed on the row the
            if state.app.settings_index() != index {
                disarm_settings_confirms(state);
            }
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
            request_new_tab_preview_count(state);
            paint(state)
        }
        _ => paint(state),
    }
}

/// Queue a preview read for `path` at `line`, reusing the ahead cache when present.
fn request_preview(state: &mut State, path: String, line: u32) {
    let tab = if state.preview_path.as_deref() == Some(path.as_str()) {
        state.preview_tab
    } else {
        state.preview_tab = rgy_launcher::PreviewTab::Content;
        rgy_launcher::PreviewTab::Content
    };
    request_preview_tab(state, path, line, tab);
}

fn request_preview_tab(state: &mut State, path: String, line: u32, tab: rgy_launcher::PreviewTab) {
    if tab == rgy_launcher::PreviewTab::Content
        && let Some(mut preview) = take_ahead(state, &path, line)
    {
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
    waiting.tab = tab;
    state.app.set_preview(waiting);
    PREVIEWS.submit(Box::new(move || {
        let preview = read_preview_tab(&path, lang, line, tab);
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
    state.preview_tab = rgy_launcher::PreviewTab::Content;
    state.ahead_cache.clear();
    state.app.close_preview()
}

/// Apply configured `empty.show` (`Recent` or `Stars`) when the composed query is empty.
fn apply_empty_view(state: &mut State) {
    let mut answer = Answer::empty();
    answer.paths = match state.settings.empty_view {
        EmptyView::Hint => Vec::new(),
        EmptyView::Recent => state.history.recent(result_limit(state)),
        EmptyView::Stars => state
            .stars
            .paths()
            .iter()
            .take(result_limit(state))
            .cloned()
            .collect(),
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

/// Handle query changes: dispatch name searches immediately; debounce content searches on the 120 ms tick.
fn changed(state: &mut State) -> Control {
    sync_palette(state);
    state.generation = state.generation.wrapping_add(1);
    if state.app.is_command() {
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

    sync_calc_state(state);
    if is_calc_exclusive(state) {
        state.waiting = Waiting::Idle;
        cleared(state);
        return paint(state);
    }

    // Check composed query so preset-only tabs still search on an empty input.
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

    state.waiting = state.waiting_for();
    // Dispatch name searches immediately (daemon narrows in ~20 us, measured 2026-11-27 on 19.6M entries); content searches wait for the 120 ms tick.
    if state.waiting == Waiting::Answer
        && !state.in_flight
        && state.app.composed().content.is_none()
        && let Some(gone) = ask_the_question(state)
    {
        return gone;
    }
    paint(state)
}

/// Clear results and answer-scoped status metadata when the field is empty.
fn cleared(state: &mut State) {
    close_preview_clean(state);
    state.app.set_warnings(Vec::new());
    state.rows_query = None;
    state.status.matches = 0;
    state.answer_partial = false;
    state.status.layer = None;
    state.status.backend = None;
    state.status.tv = false;
    state.status.took_us = 0;
    if active_calc(state).is_none() && state.app.composed().as_text().is_empty() {
        apply_empty_view(state);
    } else {
        state.app.set_results(Vec::new());
    }
}

/// Overlay fresh machine facts while preserving the displayed answer's status fields so periodic probes never resurrect cleared answer metadata.
fn keep_the_answer(fresh: &mut Status, shown: &Status) {
    fresh.took_us = shown.took_us;
    fresh.layer = shown.layer;
    fresh.backend = shown.backend;
    fresh.tv = shown.tv;
    fresh.matches = shown.matches;
}

/// Insert clipboard text into the query; returns `false` if unchanged.
fn paste(state: &mut State, clipboard: actions::Clipboard) -> bool {
    match clipboard {
        actions::Clipboard::Text(text) if !text.is_empty() => {
            if state.settings.calc_enabled && (text.contains('\n') || text.contains('\r')) {
                let normalized = rgy_launcher::query::multi_line("", &text);
                let sanitized: Vec<String> = normalized
                    .split('\n')
                    .map(|line| {
                        let lead_tabs = line.bytes().take_while(|&b| b == b'\t').count();
                        if lead_tabs > 0 {
                            let mut expanded = "  ".repeat(lead_tabs);
                            expanded.push_str(&line[lead_tabs..]);
                            expanded
                        } else {
                            line.to_string()
                        }
                    })
                    .collect();
                let joined = sanitized.join("\n");
                let tab_langs = state.app.active_lang_order();
                let decimal = rgy_launcher::DecimalSep::resolve(
                    state.settings.calc_decimal,
                    tab_langs,
                    state.lang,
                );
                let query_replaces_all = state.app.query().is_empty()
                    || state.app.query().selection()
                        == Some((0, state.app.query().text().chars().count()));
                let keep_multiline = active_calc_sheet(state).is_some()
                    || (query_replaces_all
                        && rgy_launcher::evaluate_calc_sheet_with_rates(
                            &state.calc_prelude,
                            &joined,
                            now_epoch_ms(),
                            decimal,
                            tab_langs,
                            state.lang,
                            state.currencies.as_ref(),
                        )
                        .is_some());
                if keep_multiline {
                    state.app.insert_multiline_str(&joined);
                    return true;
                }
            }
            state.app.insert_str(&text);
            true
        }
        actions::Clipboard::Text(_) => {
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

/// Map a key to its rebindable [`Shortcut`], if any.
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

/// Arrows/Enter/Esc control the menu; any other key closes it and falls through to `on_key`.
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
        Key::Char(d) if d.is_ascii_digit() => {
            let active = active_settings_rows(state);
            let index = state
                .app
                .settings_index()
                .min(active.len().saturating_sub(1));
            if let Some(
                setting @ (Setting::MaxResults
                | Setting::Width
                | Setting::Alpha
                | Setting::WheelDelta
                | Setting::ScrollFast),
            ) = active.get(index).copied()
            {
                if let Some(key) = setting
                    .keys(&state.settings.bindings)
                    .iter()
                    .find(|key| state.held.holds(key))
                {
                    let text = Text::for_lang(state.lang);
                    state.note = Some(text.settings_held.replace("{key}", key));
                    return paint(state);
                }
                let mut typed = rgy_launcher::Query::new();
                typed.set_text(d.to_string());
                state.editing = Some((setting, typed));
                state.note = None;
                return paint(state);
            }
            disarm_settings_confirms(state);
            state.app.settings_closed();
            return on_key(state, Key::Char(d));
        }
        other => {
            state.app.menu_closed();
            return on_key(state, other);
        }
    }
    paint(state)
}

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
    if let Some(sheet) = active_calc_sheet(state) {
        let to_copy = state
            .calc_results_box
            .selected()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(sheet.last_value);
        let text = Text::for_lang(state.lang);
        let message = match actions::copy_path(&to_copy, state.lang) {
            Ok(()) => text.text_copied.to_string(),
            Err(reason) => reason,
        };
        state.app.set_warnings(vec![message]);
        return paint(state);
    }
    run_action(state, Action::Open)
}

/// Format help rows from the model's key map (unbound actions omitted).
fn help_rows(state: &State) -> Vec<(String, String)> {
    rgy_launcher::help::rows(
        state.lang,
        &state.settings.bindings,
        &state.settings.overlay.hotkey.spell(),
    )
}

/// Esc/F1/arrows/page control help; other keys close it and fall through to `on_key`.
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
        Key::Char(d) if d.is_ascii_digit() => {
            let active = active_settings_rows(state);
            let index = state
                .app
                .settings_index()
                .min(active.len().saturating_sub(1));
            if let Some(
                setting @ (Setting::MaxResults
                | Setting::Width
                | Setting::Alpha
                | Setting::WheelDelta
                | Setting::ScrollFast),
            ) = active.get(index).copied()
            {
                if let Some(key) = setting
                    .keys(&state.settings.bindings)
                    .iter()
                    .find(|key| state.held.holds(key))
                {
                    let text = Text::for_lang(state.lang);
                    state.note = Some(text.settings_held.replace("{key}", key));
                    return paint(state);
                }
                let mut typed = rgy_launcher::Query::new();
                typed.set_text(d.to_string());
                state.editing = Some((setting, typed));
                state.note = None;
                return paint(state);
            }
            disarm_settings_confirms(state);
            state.app.settings_closed();
            return on_key(state, Key::Char(d));
        }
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
    state.app.set_settings_category(SettingsCategory::General);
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
                sync_calc_state(state);
            }
            Setting::Calculator | Setting::CalcDecimal => sync_calc_state(state),
            Setting::IconStyle => refresh_resolved_icons(state),
            Setting::Width | Setting::Symlinks | Setting::Cloud => {
                state.app.set_width(state.settings.overlay.width);
                state.app.set_sort(state.settings.list_sort);
                state.app.set_symlinks(state.settings.symlinks);
                state.app.set_cloud(state.settings.cloud);
            }
            Setting::MaxResults => {
                if !state.app.composed().as_text().is_empty() {
                    let _ = ask_the_question(state);
                }
            }
            Setting::AdapterPolicy => {
                rgy_search_ui::preview::apply_adapter_policy(state.settings.adapter_policy.name());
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
            | Setting::TabSort(_)
            | Setting::TabKeepOpen(_) => {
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

/// Formatted `(label, value)` rows for the full settings list.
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
                Setting::TabKeepOpen(index) => {
                    let enabled = state
                        .settings
                        .tabs
                        .get(*index)
                        .is_some_and(|tab| tab.keep_open);
                    (
                        format!(
                            "{} {index}",
                            rgy_launcher::text::tab_keep_open_label(state.lang)
                        ),
                        if enabled {
                            text.state_on.to_string()
                        } else {
                            text.state_off.to_string()
                        },
                    )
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
                Setting::KeepOpen => (
                    rgy_launcher::text::keep_open_label(state.lang).to_string(),
                    if state.settings.keep_open {
                        text.state_on.to_string()
                    } else {
                        text.state_off.to_string()
                    },
                ),
                Setting::Calculator => (
                    rgy_launcher::text::calculator_label(state.lang).to_string(),
                    if state.settings.calc_enabled {
                        text.state_on.to_string()
                    } else {
                        text.state_off.to_string()
                    },
                ),
                Setting::CalcDecimal => (
                    rgy_launcher::text::calc_decimal_label(state.lang).to_string(),
                    rgy_launcher::text::calc_decimal_value(state.lang, state.settings.calc_decimal)
                        .to_string(),
                ),
                Setting::CasTheme => (
                    rgy_launcher::text::cas_theme_label(state.lang).to_string(),
                    format_cas_theme_value(state, text),
                ),
                Setting::CasSyntax => (
                    rgy_launcher::text::cas_syntax_label(state.lang).to_string(),
                    state.settings.cas_syntax.name().to_string(),
                ),
                Setting::CasKeepOpen => (
                    rgy_launcher::text::cas_keep_open_label(state.lang).to_string(),
                    if state.settings.cas_keep_open {
                        text.state_on.to_string()
                    } else {
                        text.state_off.to_string()
                    },
                ),
                Setting::CasPlotGpu => (
                    rgy_launcher::text::cas_plot_gpu_label(state.lang).to_string(),
                    if state.settings.calc_plot_gpu {
                        text.state_on.to_string()
                    } else {
                        text.state_off.to_string()
                    },
                ),
                Setting::CasFont => {
                    let display = if state.settings.cas_font.trim().is_empty()
                        || state
                            .settings
                            .cas_font
                            .eq_ignore_ascii_case(rgy_launcher::Theme::INHERIT)
                    {
                        match state
                            .cas_skin_visual
                            .as_ref()
                            .and_then(|s| s.font_family.as_deref())
                        {
                            Some(fam) => format!("{} ({fam})", rgy_launcher::Theme::INHERIT),
                            None => String::from(rgy_launcher::Theme::INHERIT),
                        }
                    } else if let Some(fonts) = state.system_fonts.as_deref()
                        && !crate::system_fonts::is_installed(&state.settings.cas_font, fonts)
                    {
                        format!(
                            "{} ({})",
                            state.settings.cas_font,
                            rgy_launcher::text::cas_font_fallback_tag(state.lang)
                        )
                    } else {
                        state.settings.cas_font.clone()
                    };
                    (
                        rgy_launcher::text::cas_font_label(state.lang).to_string(),
                        display,
                    )
                }
                Setting::CasFontSize => (
                    rgy_launcher::text::cas_font_size_label(state.lang).to_string(),
                    if state.settings.cas_font_size == 0 {
                        String::from("auto")
                    } else {
                        format!("{} px", state.settings.cas_font_size)
                    },
                ),
                Setting::IconStyle => (
                    rgy_launcher::text::icon_style_label(state.lang).to_string(),
                    state.settings.icons.style.clone(),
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
                // Session-only toggle (not stored in settings file).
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
                Setting::StopDaemon => (text.settings_stop_daemon.to_string(), String::new()),
                Setting::DaemonInfo => (
                    rgy_launcher::text::daemon_info_label(state.lang).to_string(),
                    daemon_line(state),
                ),
                Setting::IndexInfo => (text.settings_index_info.to_string(), index_line(state)),
                Setting::IndexSync => (text.settings_index_sync.to_string(), String::new()),
                Setting::IndexDelete => (
                    text.settings_index_delete.to_string(),
                    if state.confirm_delete {
                        text.settings_index_delete_confirm.to_string()
                    } else {
                        String::new()
                    },
                ),
                Setting::CleanCache => (
                    rgy_launcher::text::clean_cache_label(state.lang).to_string(),
                    if state.confirm_clean_cache {
                        rgy_launcher::text::clean_cache_confirm(state.lang).to_string()
                    } else if state.orphan_caches.0 > 0 {
                        format!(
                            "{} · {}",
                            state.orphan_caches.0,
                            rgy_launcher::settings::size_text(state.orphan_caches.1)
                        )
                    } else {
                        String::from("0")
                    },
                ),
                Setting::Export => (text.settings_export.to_string(), String::new()),
                Setting::Import => (
                    text.settings_import.to_string(),
                    if state.confirm_import {
                        text.settings_import_confirm.to_string()
                    } else {
                        String::new()
                    },
                ),
                Setting::WheelDelta => (
                    rgy_launcher::text::wheel_delta_label(state.lang).to_string(),
                    state.settings.wheel_delta.to_string(),
                ),
                Setting::ScrollFast => (
                    text.settings_scroll_fast.to_string(),
                    state.settings.scroll_fast.to_string(),
                ),
                Setting::MaxResults => (
                    rgy_launcher::text::max_results_label(state.lang).to_string(),
                    rgy_launcher::text::thousands(state.settings.max_results as usize, state.lang),
                ),
                Setting::AdapterPolicy => (
                    rgy_launcher::text::adapter_policy_label(state.lang).to_string(),
                    state.settings.adapter_policy.name().to_string(),
                ),
            };
            let value = match &state.editing {
                Some((being_edited, typed)) if *being_edited == *setting => {
                    format!("{}▏", typed.text())
                }
                _ => value,
            };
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

/// Execute or start editing the selected settings row.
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
        Some(Setting::CasTheme) => {
            let names = all_cas_theme_names(state);
            open_cas_theme_palette(state, names, false);
            paint(state)
        }
        Some(Setting::CasSyntax) => {
            let names = matching_cas_syntax_names("");
            open_cas_syntax_palette(state, names, false);
            paint(state)
        }
        Some(Setting::IconStyle) => {
            let names = all_icon_style_names();
            open_icons_palette(state, names, false);
            paint(state)
        }
        Some(Setting::Hotkey) => {
            open_hotkey_palette(state);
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
        Some(
            setting @ (Setting::MaxResults
            | Setting::Width
            | Setting::Alpha
            | Setting::WheelDelta
            | Setting::ScrollFast),
        ) => {
            if let Some(key) = setting
                .keys(&state.settings.bindings)
                .iter()
                .find(|key| state.held.holds(key))
            {
                let text = Text::for_lang(state.lang);
                state.note = Some(text.settings_held.replace("{key}", key));
                return paint(state);
            }
            disarm_settings_confirms(state);
            let value = match setting {
                Setting::MaxResults => state.settings.max_results.to_string(),
                Setting::Width => state.settings.overlay.width.to_string(),
                Setting::Alpha => state.settings.overlay.alpha.to_string(),
                Setting::WheelDelta => state.settings.wheel_delta.to_string(),
                _ => state.settings.scroll_fast.to_string(),
            };
            let mut typed = rgy_launcher::Query::new();
            typed.set_text(value);
            typed.select_all();
            state.editing = Some((*setting, typed));
            state.note = None;
            paint(state)
        }
        Some(Setting::CasFont) => {
            if state.held.holds("cas.font") || state.held.holds("calc.font") {
                state.note = Some(
                    Text::for_lang(state.lang)
                        .settings_held
                        .replace("{key}", "cas.font"),
                );
                return paint(state);
            }
            disarm_settings_confirms(state);
            open_cas_font_palette(state);
            state.note = None;
            paint(state)
        }
        Some(setting @ Setting::CasFontSize) => {
            if let Some(key) = setting.key()
                && state.held.holds(key)
            {
                state.note = Some(
                    Text::for_lang(state.lang)
                        .settings_held
                        .replace("{key}", key),
                );
                return paint(state);
            }
            disarm_settings_confirms(state);
            let value = if state.settings.cas_font_size == 0 {
                String::from("auto")
            } else {
                state.settings.cas_font_size.to_string()
            };
            let mut typed = rgy_launcher::Query::new();
            typed.set_text(value);
            typed.select_all();
            state.editing = Some((*setting, typed));
            state.note = None;
            paint(state)
        }
        Some(setting @ (Setting::TabLabel(_) | Setting::TabFilters(_) | Setting::TabLangs(_))) => {
            disarm_settings_confirms(state);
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

/// Every confirmation the settings panel waits for stands down together.
fn disarm_settings_confirms(state: &mut State) {
    state.confirm_delete = false;
    state.confirm_defaults = false;
    state.confirm_import = false;
    state.confirm_clean_cache = false;
}

fn settings_key(state: &mut State, key: Key) -> Control {
    if state.editing.is_some() {
        return editing_key(state, key);
    }
    let rows = active_settings_rows(state).len();
    state.app.set_settings_rows(rows);

    if state.app.settings_filtering() {
        // Filtering moves the rows under the user's hand, and an armed action does not follow the selection: only the `Enter` that runs it keeps it armed.
        if !matches!(key, Key::Enter) {
            disarm_settings_confirms(state);
        }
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
            Key::CtrlAltEqual | Key::CtrlShiftP => {
                return run_action(state, Action::ToggleKeepOpen);
            }
            Key::CtrlPlus => return apply_zoom_step(state, 1),
            Key::CtrlMinus => return apply_zoom_step(state, -1),
            Key::CtrlZero => return reset_zoom(state),
            _ => return paint(state),
        }
    }

    match key {
        Key::Up => {
            disarm_settings_confirms(state);
            state.app.settings_previous(rows);
        }
        Key::Down => {
            disarm_settings_confirms(state);
            state.app.settings_next(rows);
        }
        // Page 8 rows at a time to match the help panel (I9).
        Key::PageUp => {
            disarm_settings_confirms(state);
            for _ in 0..8 {
                state.app.settings_previous(rows);
            }
        }
        Key::PageDown => {
            disarm_settings_confirms(state);
            for _ in 0..8 {
                state.app.settings_next(rows);
            }
        }
        Key::Tab => {
            disarm_settings_confirms(state);
            state.app.step_settings_category(1);
            let next_rows = active_settings_rows(state).len();
            state.app.set_settings_rows(next_rows);
        }
        Key::ShiftTab => {
            disarm_settings_confirms(state);
            state.app.step_settings_category(-1);
            let next_rows = active_settings_rows(state).len();
            state.app.set_settings_rows(next_rows);
        }
        Key::CtrlF | Key::Char('/') => {
            disarm_settings_confirms(state);
            state.app.set_settings_filtering(true);
        }
        Key::F5 | Key::Char('r') | Key::Char('R') => {
            disarm_settings_confirms(state);
            refresh_index(state);
            state.system_fonts = None;
            let _ = state.source.ask_who();
            state.note = Some(rgy_launcher::text::settings_refreshed(state.lang).to_string());
        }
        Key::Backspace => {
            disarm_settings_confirms(state);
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
            disarm_settings_confirms(state);
            open_settings_json(state);
        }
        Key::CtrlAltEqual | Key::CtrlShiftP => return run_action(state, Action::ToggleKeepOpen),
        Key::CtrlPlus => return apply_zoom_step(state, 1),
        Key::CtrlMinus => return apply_zoom_step(state, -1),
        Key::CtrlZero => return reset_zoom(state),
        Key::Esc => {
            disarm_settings_confirms(state);
            if !state.app.settings_filter().is_empty()
                || state.app.settings_category() != SettingsCategory::General
            {
                state.app.clear_settings_filter();
                state.app.set_settings_category(SettingsCategory::General);
                let next_rows = active_settings_rows(state).len();
                state.app.set_settings_rows(next_rows);
            } else {
                state.app.settings_closed();
            }
        }
        Key::Char(d) if d.is_ascii_digit() => {
            let active = active_settings_rows(state);
            let index = state
                .app
                .settings_index()
                .min(active.len().saturating_sub(1));
            if let Some(
                setting @ (Setting::MaxResults
                | Setting::Width
                | Setting::Alpha
                | Setting::WheelDelta
                | Setting::ScrollFast),
            ) = active.get(index).copied()
            {
                if let Some(key) = setting
                    .keys(&state.settings.bindings)
                    .iter()
                    .find(|key| state.held.holds(key))
                {
                    let text = Text::for_lang(state.lang);
                    state.note = Some(text.settings_held.replace("{key}", key));
                    return paint(state);
                }
                let mut typed = rgy_launcher::Query::new();
                typed.set_text(d.to_string());
                state.editing = Some((setting, typed));
                state.note = None;
                return paint(state);
            }
            disarm_settings_confirms(state);
            state.app.settings_closed();
            return on_key(state, Key::Char(d));
        }
        other => {
            disarm_settings_confirms(state);
            state.app.settings_closed();
            return on_key(state, other);
        }
    }
    paint(state)
}

/// Handle keys while inline-editing a settings row (Enter commits, Esc cancels).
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
                match setting {
                    Setting::MaxResults => {
                        save_settings(state);
                        if !state.app.composed().as_text().is_empty() {
                            let _ = ask_the_question(state);
                        }
                    }
                    Setting::Width => {
                        state.app.set_width(state.settings.overlay.width);
                        save_settings(state);
                    }
                    Setting::Alpha
                    | Setting::WheelDelta
                    | Setting::ScrollFast
                    | Setting::CasFont
                    | Setting::CasFontSize => {
                        save_settings(state);
                    }
                    _ => tabs_changed(state),
                }
            }
        }
        Key::Esc => state.editing = None,
        _ => {}
    }
    paint(state)
}

/// Persist tab changes, apply to model, and re-query.
fn tabs_changed(state: &mut State) {
    state.app.set_tabs(state.settings.tabs.clone());
    save_settings(state);
    changed(state);
}

/// Persist tab changes (e.g. reorder) without re-querying.
fn tabs_worn(state: &mut State) {
    state.app.set_tabs(state.settings.tabs.clone());
    state.app.select_tab(state.settings.tabs.active());
    save_settings(state);
}

/// Sync `settings.tabs.active` from the model before mutating the strip.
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
        (text.action_edit_tab.to_string(), "/edit-tab".to_string()),
        (text.action_dup_tab.to_string(), "/dup-tab".to_string()),
        (text.action_pin_tab.to_string(), "/pin-tab".to_string()),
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
            // Show active binding hint (or `—` when unbound), not a hardcoded default.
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
            "/close-other-tabs".to_string(),
        ),
        (text.action_reopen_tab.to_string(), reopen_hint.to_string()),
        (
            rgy_launcher::text::action_export_tab_label(state.lang).to_string(),
            "/export-tab".to_string(),
        ),
        (
            rgy_launcher::text::action_import_tab_label(state.lang).to_string(),
            "/import-tab".to_string(),
        ),
        (
            rgy_launcher::text::tabfilter_copy_uri_row_label(state.lang).to_string(),
            "/copy-tab".to_string(),
        ),
        (
            rgy_launcher::text::tabfilter_copy_tsv_row_label(state.lang).to_string(),
            "/copy-tab tsv".to_string(),
        ),
        (
            rgy_launcher::text::action_export_all_tabs_label(state.lang).to_string(),
            "/export-all-tabs".to_string(),
        ),
        (
            rgy_launcher::text::action_tab_profile_label(state.lang).to_string(),
            "/tab-profile".to_string(),
        ),
        (
            rgy_launcher::text::action_project_tabs_label(state.lang).to_string(),
            "/project-tabs".to_string(),
        ),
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
        9 => tabfilter_export_interactive(state, tab_idx),
        10 => open_tabfilter_palette(state),
        11 => tabfilter_copy_tab_at(state, tab_idx, false),
        12 => tabfilter_copy_tab_at(state, tab_idx, true),
        13 => tabfilter_export_all_interactive(state),
        14 => open_tab_profile_palette(state),
        15 => open_project_tabs_palette(state),
        _ => paint(state),
    }
}

const TABFILTER_BROWSE_SENTINEL: &str = "::tabfilter-browse::";
const TABFILTER_EXPORT_SENTINEL: &str = "::tabfilter-export::";
const TABFILTER_EXPORT_ALL_SENTINEL: &str = "::tabfilter-export-all::";
const TABFILTER_PASTE_SENTINEL: &str = "::tabfilter-paste::";
const TABFILTER_COPY_URI_SENTINEL: &str = "::tabfilter-copy-uri::";
const TABFILTER_COPY_TSV_SENTINEL: &str = "::tabfilter-copy-tsv::";
const TABFILTER_OPEN_DIR_SENTINEL: &str = "::tabfilter-open-dir::";
const TABFILTER_CONFLICT_ADD_DUP: &str = "::tabfilter-add-dup::";
const TABFILTER_CONFLICT_SWITCH: &str = "::tabfilter-switch::";
const TABFILTER_CONFLICT_REPLACE: &str = "::tabfilter-replace::";
const TABFILTER_CONFLICT_REPLACE_ACTIVE: &str = "::tabfilter-replace-active::";
const TABFILTER_CONFLICT_CANCEL: &str = "::tabfilter-cancel::";
const TABBATCH_NEW_ONLY: &str = "::tabbatch-new-only::";
const TABBATCH_ALL_DUP: &str = "::tabbatch-all-dup::";
const TABBATCH_REPLACE_ADD: &str = "::tabbatch-replace-add::";
const TABBATCH_INSTALL_ONLY: &str = "::tabbatch-install-only::";
const TABBATCH_CANCEL: &str = "::tabbatch-cancel::";
const TABPROFILE_SAVE_PREFIX: &str = "::tabprofile-save::";
const PROJECT_TABS_LOAD_ALL: &str = "::project-tabs-load-all::";
const PROJECT_TABS_EXPORT_PREFIX: &str = "::project-tabs-export::";
const TAB_URI_CONFIRM_APPLY: &str = "::taburi-apply::";
const TAB_URI_CONFIRM_CANCEL: &str = "::taburi-cancel::";

fn open_new_tab_dialog(state: &mut State) {
    state.last_preview_filters.clear();
    let roots = rgy_search_ui::configured_searchd_roots();
    let saved = crate::tabfilter_store::list_saved_for_newtab();
    state.app.open_new_tab_with_context(roots, saved);
}

fn request_tab_preview_count_for(state: &mut State, filters: &str) {
    let trimmed = filters.trim();
    if trimmed.is_empty() {
        return;
    }
    state.tab_preview_token = state.tab_preview_token.wrapping_add(1);
    let token = state.tab_preview_token;
    state.tab_preview_count = None;
    let _ = state.source.ask_preview_count(trimmed, token);
}

fn request_new_tab_preview_count(state: &mut State) {
    if state.app.mode() != Mode::NewTab {
        return;
    }
    let filters = state.app.new_tab().filters().trim().to_string();
    if filters == state.last_preview_filters {
        return;
    }
    state.last_preview_filters = filters.clone();
    if filters.is_empty() {
        state.app.new_tab_mut().set_preview_count(None);
        return;
    }
    state.tab_preview_token = state.tab_preview_token.wrapping_add(1);
    let token = state.tab_preview_token;
    state.app.new_tab_mut().set_preview_count(None);
    let _ = state.source.ask_preview_count(&filters, token);
}

fn tab_import_prompt_open(state: &State) -> bool {
    matches!(
        state.palette_kind,
        Some(
            PaletteKind::TabImportConflict
                | PaletteKind::TabUriConfirm
                | PaletteKind::TabBatchImport
        )
    ) || state.pending_tab_import.is_some()
        || state.pending_uri_import.is_some()
}

fn prepare_external_import_ui(state: &mut State, allow_keep_prompt: bool) {
    let was_up = state.app.is_visible();
    let keep_prompt = was_up && allow_keep_prompt && tab_import_prompt_open(state);
    if !keep_prompt {
        state.app.show();
    }
    if !was_up {
        state.source.set_session(state.app.session());
        state.ask_daemon = true;
    }
    if !keep_prompt {
        state.app.help_closed();
        state.app.settings_closed();
        state.app.new_tab_closed();
        state.app.context_closed();
        state.app.menu_closed();
        state.app.close_palette();
        state.palette_kind = None;
        state.palette_touched = false;
        state.pending_tab_import = None;
        state.pending_uri_import = None;
        state.pending_tab_batch.clear();
    }
}

fn handle_drop_paths(state: &mut State, paths: Vec<String>) -> Control {
    let tf_paths: Vec<String> = paths
        .iter()
        .filter(|p| {
            let dp = std::path::Path::new(p.as_str());
            rgy_launcher::has_tabfilter_or_pack_ext(p) && dp.is_file()
        })
        .cloned()
        .collect();
    prepare_external_import_ui(state, !tf_paths.is_empty());

    if !tf_paths.is_empty() {
        let _ = tabfilter_import_many_targets(state, &tf_paths);
        return show(state);
    }

    let Some(first) = paths.into_iter().next() else {
        return show(state);
    };
    let drop_path = std::path::Path::new(&first);
    if rgy_launcher::has_cas_theme_ext(&first) && drop_path.is_file() {
        let _ = cas_skin_import_from_path(state, drop_path);
        return show(state);
    }
    let is_txt_in_cas = drop_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("txt"))
        && active_calc_sheet(state).is_some();
    if (rgy_launcher::has_cas_draft_ext(&first) || is_txt_in_cas) && drop_path.is_file() {
        let _ = cas_load_from_path(state, drop_path);
        return show(state);
    }
    let is_dir = drop_path.is_dir();
    let inserted = if is_dir {
        if first.chars().any(char::is_whitespace) {
            format!("in:\"{first}\" ")
        } else {
            format!("in:{first} ")
        }
    } else if first.chars().any(char::is_whitespace) {
        format!("\"{first}\"")
    } else {
        first
    };
    state.app.clear_query();
    state.app.insert_str(&inserted);
    let _ = changed(state);
    show(state)
}

fn held_tab_override_warning(state: &State) -> Option<String> {
    if state
        .held
        .keys()
        .any(|k| k.starts_with("tab.") || k == "tabs")
    {
        Some(rgy_launcher::text::tabfilter_settings_json_override_warning(state.lang).to_string())
    } else {
        None
    }
}

fn append_import_warnings(state: &State, entry_warnings: &[String], out: &mut Vec<String>) {
    if let Some(held) = held_tab_override_warning(state) {
        out.push(held);
    }
    for w in entry_warnings {
        if !out.contains(w) {
            out.push(w.clone());
        }
    }
}

fn tabfilter_export_to_path(state: &mut State, tab_idx: usize, path: &std::path::Path) -> Control {
    tabs_in_step(state);
    let Some(tab) = state.settings.tabs.get(tab_idx).cloned() else {
        return paint(state);
    };
    match crate::tabfilter_store::export_tab(path, &tab) {
        Ok(written) => {
            clear_command_query_if_needed(state);
            let display = written.display().to_string();
            let msg = rgy_launcher::text::tabfilter_exported_notice(state.lang, &display);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
        Err(reason) => {
            let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
    }
    paint(state)
}

fn tabfilter_export_all_to_path(state: &mut State, path: &std::path::Path) -> Control {
    tabs_in_step(state);
    let tabs = state.settings.tabs.all().to_vec();
    match crate::tabfilter_store::export_all_tabs(path, &tabs, None) {
        Ok(written) => {
            clear_command_query_if_needed(state);
            let msg = rgy_launcher::text::tabpack_exported_notice(
                state.lang,
                tabs.len(),
                &written.display().to_string(),
            );
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
        Err(reason) => {
            let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
    }
    paint(state)
}

fn tabfilter_export_interactive(state: &mut State, tab_idx: usize) -> Control {
    tabs_in_step(state);
    let Some(tab) = state.settings.tabs.get(tab_idx).cloned() else {
        return paint(state);
    };
    let dir = crate::tabfilter_store::tabfilters_dir();
    let default_name = format!(
        "{}.{}",
        rgy_launcher::slugify_tab_name(&tab.label),
        rgy_launcher::TABFILTER_EXT
    );
    let title = rgy_launcher::text::action_export_tab_label(state.lang);
    let chosen = if !state.hwnd.is_null() {
        crate::tabfilter_store::pick_export_path(
            state.hwnd,
            dir.as_deref(),
            Some(&default_name),
            title,
        )
    } else {
        dir.map(|d| d.join(&default_name))
    };
    let Some(path) = chosen else {
        return paint(state);
    };
    tabfilter_export_to_path(state, tab_idx, &path)
}

fn tabfilter_export_all_interactive(state: &mut State) -> Control {
    tabs_in_step(state);
    let dir = crate::tabfilter_store::tabfilters_dir();
    let default_name = format!("all-tabs.{}", rgy_launcher::TABPACK_EXT);
    let title = rgy_launcher::text::action_export_all_tabs_label(state.lang);
    let chosen = if !state.hwnd.is_null() {
        crate::tabfilter_store::pick_export_pack_path(
            state.hwnd,
            dir.as_deref(),
            Some(&default_name),
            title,
        )
    } else {
        dir.map(|d| d.join(&default_name))
    };
    let Some(path) = chosen else {
        return paint(state);
    };
    tabfilter_export_all_to_path(state, &path)
}

fn tabfilter_import_browse_interactive(state: &mut State) -> Control {
    let dir = crate::tabfilter_store::tabfilters_dir();
    let title = rgy_launcher::text::action_import_tab_label(state.lang);
    let chosen = if !state.hwnd.is_null() {
        crate::tabfilter_store::pick_import_paths(state.hwnd, dir.as_deref(), title)
    } else {
        Vec::new()
    };
    if chosen.is_empty() {
        return paint(state);
    }
    let targets: Vec<String> = chosen
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    tabfilter_import_many_targets(state, &targets)
}

fn build_tabfilter_palette_rows(state: &State) -> Vec<(String, String)> {
    let needle = state.palette_filter.trim();
    let mut rows: Vec<(String, String)> = Vec::new();
    let pt = matches!(state.lang, Lang::Portuguese);
    let active_tag = if pt { "[ativa]" } else { "[active]" };

    for item in &state.tabfilter_entries {
        if !needle.is_empty()
            && !item
                .meta
                .matches_query(&item.tab.label, &item.tab.filters, needle)
        {
            continue;
        }
        let is_active = rgy_launcher::find_duplicate(&state.settings.tabs, &item.tab).is_some();
        let mut shown = item.tab.label.clone();
        if item.entry_count > 1 {
            shown.push_str(&format!(" [{} tabs]", item.entry_count));
        } else if !item.tab.filters.is_empty() {
            shown.push_str(&format!("  ({})", item.tab.filters));
        }
        if is_active {
            shown.push_str(&format!(" {active_tag}"));
        }
        rows.push((shown, item.path.display().to_string()));
    }

    let push_tool = |rows: &mut Vec<(String, String)>, label: &str, sentinel: &str| {
        if needle.is_empty() || label.to_lowercase().contains(&needle.to_lowercase()) {
            rows.push((label.to_string(), sentinel.to_string()));
        }
    };
    push_tool(
        &mut rows,
        rgy_launcher::text::tabfilter_browse_label(state.lang),
        TABFILTER_BROWSE_SENTINEL,
    );
    push_tool(
        &mut rows,
        rgy_launcher::text::tabfilter_paste_row_label(state.lang),
        TABFILTER_PASTE_SENTINEL,
    );
    push_tool(
        &mut rows,
        rgy_launcher::text::tabfilter_export_row_label(state.lang),
        TABFILTER_EXPORT_SENTINEL,
    );
    push_tool(
        &mut rows,
        rgy_launcher::text::tabfilter_export_all_row_label(state.lang),
        TABFILTER_EXPORT_ALL_SENTINEL,
    );
    push_tool(
        &mut rows,
        rgy_launcher::text::tabfilter_copy_uri_row_label(state.lang),
        TABFILTER_COPY_URI_SENTINEL,
    );
    push_tool(
        &mut rows,
        rgy_launcher::text::tabfilter_copy_tsv_row_label(state.lang),
        TABFILTER_COPY_TSV_SENTINEL,
    );
    push_tool(
        &mut rows,
        rgy_launcher::text::tabfilter_open_folder_label(state.lang),
        TABFILTER_OPEN_DIR_SENTINEL,
    );
    rows
}

fn open_tabfilter_palette(state: &mut State) -> Control {
    state.tabfilter_entries = crate::tabfilter_store::list_saved_items(state.lang);
    state.palette_filter.clear();
    let rows = build_tabfilter_palette_rows(state);
    state.palette_kind = Some(PaletteKind::TabFilter);
    state.palette_touched = false;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    paint(state)
}

fn tabfilter_palette_delete_selected(state: &mut State) -> Control {
    let idx = state.app.palette_index();
    let Some((_, val)) = state.app.palette_rows().get(idx).cloned() else {
        return paint(state);
    };
    if val.starts_with("::") {
        return paint(state);
    }
    let path = std::path::PathBuf::from(&val);
    match crate::tabfilter_store::delete_saved(&path) {
        Ok(()) => {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or(&val);
            let msg = rgy_launcher::text::tabfilter_deleted_notice(state.lang, name);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            if state.palette_kind == Some(PaletteKind::TabProfile) {
                state.tab_profile_entries = crate::tabfilter_store::list_profiles(state.lang);
                let rows = build_tab_profile_palette_rows(state);
                state.app.set_palette_rows(rows);
            } else {
                state.tabfilter_entries = crate::tabfilter_store::list_saved_items(state.lang);
                let rows = build_tabfilter_palette_rows(state);
                state.app.set_palette_rows(rows);
            }
            let next_len = state.app.palette_rows().len();
            if next_len > 0 {
                state.app.palette_select(idx.min(next_len - 1));
            }
        }
        Err(reason) => {
            let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
    }
    paint(state)
}

fn clear_command_query_if_needed(state: &mut State) {
    let q = state.app.query().text().trim();
    if q.starts_with('/') || q.starts_with('>') {
        state.app.clear_query();
    }
}

fn tabfilter_open_library_folder(state: &mut State) -> Control {
    if let Some(dir) = crate::tabfilter_store::tabfilters_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let dir_str = dir.to_string_lossy().into_owned();
        if let Err(err) = (state.open)(&dir_str) {
            state.app.set_warnings(vec![err]);
        }
    }
    paint(state)
}

fn tabfilter_copy_tab_at(state: &mut State, tab_idx: usize, as_tsv: bool) -> Control {
    tabs_in_step(state);
    let Some(tab) = state.settings.tabs.get(tab_idx).cloned() else {
        return paint(state);
    };
    let mut portable_tab = tab.clone();
    portable_tab.filters =
        rgy_launcher::make_filters_portable(&tab.filters, &crate::tabfilter_store::known_dirs());
    let (payload, kind) = if as_tsv {
        (rgy_launcher::render_tabfilter(&portable_tab), ".tabfilter")
    } else {
        (
            rgy_launcher::encode_uri(&portable_tab, &rgy_launcher::TabMeta::default()),
            "rgxy://",
        )
    };
    match actions::copy_text(&payload, state.lang) {
        Ok(()) => {
            clear_command_query_if_needed(state);
            let msg = rgy_launcher::text::tabfilter_copied_notice(state.lang, kind);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
        Err(reason) => {
            state.note = Some(reason.clone());
            state.app.set_warnings(vec![reason]);
        }
    }
    paint(state)
}

fn tabfilter_paste_from_clipboard(state: &mut State) -> Control {
    let raw = match (state.clipboard)() {
        actions::Clipboard::Text(s) => s,
        actions::Clipboard::NotText => {
            let msg = Text::for_lang(state.lang).clipboard_is_empty.to_string();
            state.app.set_warnings(vec![msg]);
            return paint(state);
        }
        actions::Clipboard::Busy => {
            let msg = Text::for_lang(state.lang).clipboard_is_busy.to_string();
            state.app.set_warnings(vec![msg]);
            return paint(state);
        }
    };
    match rgy_launcher::parse_clipboard_payload(&raw) {
        Ok(rgy_launcher::ClipboardTabPayload::Uri(mut entry)) => {
            crate::tabfilter_store::prepare_entry_for_import(&mut entry, state.lang);
            enqueue_or_import_single_tab(state, None, entry)
        }
        Ok(rgy_launcher::ClipboardTabPayload::Pack(mut pack)) => {
            for e in &mut pack.tabs {
                crate::tabfilter_store::prepare_entry_for_import(e, state.lang);
            }
            if pack.tabs.len() > 1 {
                let items = pack.tabs.into_iter().map(|e| (None, e)).collect();
                open_tab_batch_palette(state, items)
            } else {
                enqueue_or_import_single_tab(state, None, pack.tabs.remove(0))
            }
        }
        Err(reason) => {
            let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            paint(state)
        }
    }
}

fn tabfilter_import_many_targets(state: &mut State, targets: &[String]) -> Control {
    let mut staged: Vec<(Option<std::path::PathBuf>, rgy_launcher::ParsedTabEntry)> = Vec::new();
    let mut uri_entries: Vec<rgy_launcher::ParsedTabEntry> = Vec::new();

    for raw in targets {
        if rgy_launcher::is_rgxy_uri(raw) {
            match rgy_launcher::decode_uri(raw) {
                Ok(mut entry) => {
                    crate::tabfilter_store::prepare_entry_for_import(&mut entry, state.lang);
                    uri_entries.push(entry);
                }
                Err(reason) => {
                    let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                    return paint(state);
                }
            }
        } else {
            let p = std::path::PathBuf::from(raw);
            match crate::tabfilter_store::read_tabfilter_pack(&p, state.lang) {
                Ok(pack) => {
                    for entry in pack.tabs {
                        staged.push((Some(p.clone()), entry));
                    }
                }
                Err(reason) => {
                    let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                    return paint(state);
                }
            }
        }
    }

    if state.palette_kind == Some(PaletteKind::TabBatchImport) {
        let mut combined = core::mem::take(&mut state.pending_tab_batch);
        for entry in uri_entries {
            combined.push((None, entry));
        }
        combined.extend(staged);
        return if combined.is_empty() {
            paint(state)
        } else {
            open_tab_batch_palette(state, combined)
        };
    }

    if tab_import_prompt_open(state) {
        for entry in uri_entries {
            let dup = rgy_launcher::find_duplicate(&state.settings.tabs, &entry.tab);
            state.pending_tab_imports.push_back(PendingTabImport {
                source_path: None,
                tab: entry.tab,
                meta: entry.meta,
                duplicate: dup,
                warnings: entry.warnings,
                requires_uri_confirm: true,
            });
        }
        for (src_path, entry) in staged {
            let dup = rgy_launcher::find_duplicate(&state.settings.tabs, &entry.tab);
            state.pending_tab_imports.push_back(PendingTabImport {
                source_path: src_path,
                tab: entry.tab,
                meta: entry.meta,
                duplicate: dup,
                warnings: entry.warnings,
                requires_uri_confirm: false,
            });
        }
        return paint(state);
    }

    // External `rgxy://` links always prompt confirmation before modifying the strip.
    if uri_entries.len() == 1 && staged.is_empty() {
        return prompt_uri_confirm(state, uri_entries.remove(0));
    }
    for entry in uri_entries {
        staged.push((None, entry));
    }
    if staged.is_empty() {
        return paint(state);
    }
    if staged.len() > 1 {
        return open_tab_batch_palette(state, staged);
    }
    let (src_path, entry) = staged.remove(0);
    enqueue_or_import_single_tab(state, src_path, entry)
}

fn prompt_uri_confirm(state: &mut State, entry: rgy_launcher::ParsedTabEntry) -> Control {
    if tab_import_prompt_open(state) {
        let dup = rgy_launcher::find_duplicate(&state.settings.tabs, &entry.tab);
        state.pending_tab_imports.push_back(PendingTabImport {
            source_path: None,
            tab: entry.tab,
            meta: entry.meta,
            duplicate: dup,
            warnings: entry.warnings,
            requires_uri_confirm: true,
        });
        return paint(state);
    }
    let alert = rgy_launcher::text::tabfilter_uri_confirm_alert(
        state.lang,
        &entry.tab.label,
        &entry.tab.filters,
    );
    let mut warnings = vec![alert.clone()];
    append_import_warnings(state, &entry.warnings, &mut warnings);
    state.note = Some(alert);
    state.app.set_warnings(warnings);
    request_tab_preview_count_for(state, &entry.tab.filters);

    let rows = vec![
        (
            rgy_launcher::text::tabfilter_uri_choice_apply(state.lang, &entry.tab.label),
            TAB_URI_CONFIRM_APPLY.to_string(),
        ),
        (
            rgy_launcher::text::tabfilter_choice_cancel(state.lang).to_string(),
            TAB_URI_CONFIRM_CANCEL.to_string(),
        ),
    ];
    state.pending_uri_import = Some(PendingTabImport {
        source_path: None,
        tab: entry.tab,
        meta: entry.meta,
        duplicate: None,
        warnings: entry.warnings,
        requires_uri_confirm: false,
    });
    state.palette_kind = Some(PaletteKind::TabUriConfirm);
    state.palette_touched = true;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    paint(state)
}

fn tabfilter_uri_confirm_execute(state: &mut State, action_code: &str) -> Control {
    let Some(pending) = state.pending_uri_import.take() else {
        return drain_next_pending_tab_import(state);
    };
    if action_code != TAB_URI_CONFIRM_APPLY {
        return drain_next_pending_tab_import(state);
    }
    enqueue_or_import_single_tab(
        state,
        pending.source_path,
        rgy_launcher::ParsedTabEntry {
            tab: pending.tab,
            meta: pending.meta,
            warnings: pending.warnings,
        },
    )
}

fn tabfilter_import_from_path(state: &mut State, path: &std::path::Path) -> Control {
    let pack = match crate::tabfilter_store::read_tabfilter_pack(path, state.lang) {
        Ok(pack) => pack,
        Err(reason) => {
            let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            return paint(state);
        }
    };
    if pack.tabs.len() > 1 {
        let items = pack
            .tabs
            .into_iter()
            .map(|e| (Some(path.to_path_buf()), e))
            .collect();
        return open_tab_batch_palette(state, items);
    }
    let Some(entry) = pack.tabs.into_iter().next() else {
        return paint(state);
    };
    enqueue_or_import_single_tab(state, Some(path.to_path_buf()), entry)
}

fn enqueue_or_import_single_tab(
    state: &mut State,
    source_path: Option<std::path::PathBuf>,
    entry: rgy_launcher::ParsedTabEntry,
) -> Control {
    if tab_import_prompt_open(state) {
        let dup = rgy_launcher::find_duplicate(&state.settings.tabs, &entry.tab);
        state.pending_tab_imports.push_back(PendingTabImport {
            source_path,
            tab: entry.tab,
            meta: entry.meta,
            duplicate: dup,
            warnings: entry.warnings,
            requires_uri_confirm: false,
        });
        return paint(state);
    }
    tabs_in_step(state);

    if let Some(dup) = rgy_launcher::find_duplicate(&state.settings.tabs, &entry.tab) {
        let base_alert =
            rgy_launcher::text::tabfilter_duplicate_alert(state.lang, &entry.tab.label, &dup);
        let diff = rgy_launcher::describe_conflict_diff(
            &state.settings.tabs.all()[dup.index],
            &entry.tab,
            state.lang,
        );
        let full_alert = format!("{base_alert} [{diff}]");
        let mut warnings = vec![full_alert.clone()];
        append_import_warnings(state, &entry.warnings, &mut warnings);
        state.note = Some(full_alert);
        state.app.set_warnings(warnings);
        request_tab_preview_count_for(state, &entry.tab.filters);

        let mut rows: Vec<(String, String)> = Vec::new();
        if state.settings.tabs.len() < rgy_launcher::tabs::Tabs::MAX {
            let dup_label =
                rgy_launcher::unique_duplicate_label(&state.settings.tabs, &entry.tab.label);
            rows.push((
                rgy_launcher::text::tabfilter_choice_add_duplicate(state.lang, &dup_label),
                TABFILTER_CONFLICT_ADD_DUP.to_string(),
            ));
        }
        rows.push((
            rgy_launcher::text::tabfilter_choice_switch_existing(
                state.lang,
                dup.index + 1,
                &dup.existing_label,
            ),
            TABFILTER_CONFLICT_SWITCH.to_string(),
        ));
        rows.push((
            rgy_launcher::text::tabfilter_choice_replace_existing(
                state.lang,
                dup.index + 1,
                &dup.existing_label,
            ),
            TABFILTER_CONFLICT_REPLACE.to_string(),
        ));
        rows.push((
            rgy_launcher::text::tabfilter_choice_cancel(state.lang).to_string(),
            TABFILTER_CONFLICT_CANCEL.to_string(),
        ));
        state.pending_tab_import = Some(PendingTabImport {
            source_path,
            tab: entry.tab,
            meta: entry.meta,
            duplicate: Some(dup),
            warnings: entry.warnings,
            requires_uri_confirm: false,
        });
        state.palette_kind = Some(PaletteKind::TabImportConflict);
        state.palette_touched = true;
        state.app.open_palette(rows);
        state.app.palette_select(0);
        return paint(state);
    }

    if state.settings.tabs.len() >= rgy_launcher::tabs::Tabs::MAX {
        let alert = rgy_launcher::text::tabfilter_limit_alert(
            state.lang,
            &entry.tab.label,
            rgy_launcher::tabs::Tabs::MAX,
        );
        let mut warnings = vec![alert.clone()];
        append_import_warnings(state, &entry.warnings, &mut warnings);
        state.note = Some(alert);
        state.app.set_warnings(warnings);
        request_tab_preview_count_for(state, &entry.tab.filters);

        let active = state.settings.tabs.active();
        let active_label = state.settings.tabs.current().label.clone();
        let rows = vec![
            (
                rgy_launcher::text::tabfilter_choice_replace_active(
                    state.lang,
                    active + 1,
                    &active_label,
                ),
                TABFILTER_CONFLICT_REPLACE_ACTIVE.to_string(),
            ),
            (
                rgy_launcher::text::tabfilter_choice_cancel(state.lang).to_string(),
                TABFILTER_CONFLICT_CANCEL.to_string(),
            ),
        ];
        state.pending_tab_import = Some(PendingTabImport {
            source_path,
            tab: entry.tab,
            meta: entry.meta,
            duplicate: None,
            warnings: entry.warnings,
            requires_uri_confirm: false,
        });
        state.palette_kind = Some(PaletteKind::TabImportConflict);
        state.palette_touched = true;
        state.app.open_palette(rows);
        state.app.palette_select(0);
        return paint(state);
    }

    let ctrl = commit_tabfilter_insert(
        state,
        source_path.as_deref(),
        entry.tab,
        &entry.meta,
        &entry.warnings,
    );
    let _ = ctrl;
    drain_next_pending_tab_import(state)
}

fn drain_next_pending_tab_import(state: &mut State) -> Control {
    while let Some(next) = state.pending_tab_imports.pop_front() {
        let entry = rgy_launcher::ParsedTabEntry {
            tab: next.tab,
            meta: next.meta,
            warnings: next.warnings,
        };
        let ctrl = if next.requires_uri_confirm {
            prompt_uri_confirm(state, entry)
        } else {
            enqueue_or_import_single_tab(state, next.source_path, entry)
        };
        if tab_import_prompt_open(state) {
            return ctrl;
        }
    }
    paint(state)
}

fn commit_tabfilter_insert(
    state: &mut State,
    source_path: Option<&std::path::Path>,
    tab: rgy_launcher::tabs::Tab,
    meta: &rgy_launcher::TabMeta,
    entry_warnings: &[String],
) -> Control {
    let label = tab.label.clone();
    let _ = crate::tabfilter_store::archive_entry(source_path, &tab, meta);
    let Some(inserted_at) = state.settings.tabs.insert_after_active(tab) else {
        let msg = rgy_launcher::text::tabfilter_limit_alert(
            state.lang,
            &label,
            rgy_launcher::tabs::Tabs::MAX,
        );
        state.note = Some(msg.clone());
        state.app.set_warnings(vec![msg]);
        return paint(state);
    };
    tabs_changed(state);
    state.app.select_tab(inserted_at);
    clear_command_query_if_needed(state);
    let msg = rgy_launcher::text::tabfilter_imported_notice(state.lang, &label);
    let mut warnings = vec![msg.clone()];
    append_import_warnings(state, entry_warnings, &mut warnings);
    state.note = Some(msg);
    state.app.set_warnings(warnings);
    changed(state)
}

fn open_tab_batch_palette(
    state: &mut State,
    items: Vec<(Option<std::path::PathBuf>, rgy_launcher::ParsedTabEntry)>,
) -> Control {
    tabs_in_step(state);
    let total = items.len();
    let mut dup_count = 0usize;
    for (_, entry) in &items {
        if rgy_launcher::find_duplicate(&state.settings.tabs, &entry.tab).is_some() {
            dup_count += 1;
        }
    }
    let new_count = total.saturating_sub(dup_count);
    let alert = rgy_launcher::text::tabpack_batch_alert(state.lang, total, new_count, dup_count);
    let mut warnings = vec![alert.clone()];
    if let Some(held) = held_tab_override_warning(state) {
        warnings.push(held);
    }
    for (_, e) in &items {
        for w in &e.warnings {
            if warnings.len() < 4 && !warnings.contains(w) {
                warnings.push(w.clone());
            }
        }
    }
    state.note = Some(alert);
    state.app.set_warnings(warnings);

    let mut rows: Vec<(String, String)> = Vec::new();
    if new_count > 0 {
        rows.push((
            rgy_launcher::text::tabpack_choice_new_only(state.lang, new_count),
            TABBATCH_NEW_ONLY.to_string(),
        ));
    }
    rows.push((
        rgy_launcher::text::tabpack_choice_all_dup(state.lang, total),
        TABBATCH_ALL_DUP.to_string(),
    ));
    if dup_count > 0 {
        rows.push((
            rgy_launcher::text::tabpack_choice_replace_and_add(state.lang, dup_count, new_count),
            TABBATCH_REPLACE_ADD.to_string(),
        ));
    }
    rows.push((
        rgy_launcher::text::tabpack_choice_install_only(state.lang, total),
        TABBATCH_INSTALL_ONLY.to_string(),
    ));
    rows.push((
        rgy_launcher::text::tabfilter_choice_cancel(state.lang).to_string(),
        TABBATCH_CANCEL.to_string(),
    ));

    state.pending_tab_batch = items;
    state.palette_kind = Some(PaletteKind::TabBatchImport);
    state.palette_touched = true;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    paint(state)
}

fn tabfilter_batch_execute(state: &mut State, action_code: &str) -> Control {
    let items = core::mem::take(&mut state.pending_tab_batch);
    if items.is_empty() || action_code == TABBATCH_CANCEL {
        return drain_next_pending_tab_import(state);
    }
    tabs_in_step(state);
    let mut added = 0usize;
    let mut replaced = 0usize;
    let mut archived = 0usize;
    let mut capped = 0usize;
    let mut last_selected = None;

    for (src_path, entry) in items {
        if crate::tabfilter_store::archive_entry(src_path.as_deref(), &entry.tab, &entry.meta)
            .is_some()
        {
            archived += 1;
        }
        if action_code == TABBATCH_INSTALL_ONLY {
            continue;
        }
        let dup = rgy_launcher::find_duplicate(&state.settings.tabs, &entry.tab);
        match (action_code, dup) {
            (TABBATCH_NEW_ONLY, Some(_)) => continue,
            (TABBATCH_REPLACE_ADD, Some(d)) => {
                state.settings.tabs.update_at(d.index, entry.tab);
                replaced += 1;
                last_selected = Some(d.index);
            }
            (TABBATCH_ALL_DUP, Some(_)) => {
                if state.settings.tabs.len() >= rgy_launcher::tabs::Tabs::MAX {
                    capped += 1;
                    continue;
                }
                let mut t = entry.tab;
                t.label = rgy_launcher::unique_duplicate_label(&state.settings.tabs, &t.label);
                t.pinned = false;
                if let Some(at) = state.settings.tabs.insert_after_active(t) {
                    added += 1;
                    last_selected = Some(at);
                } else {
                    capped += 1;
                }
            }
            (_, None) => {
                if state.settings.tabs.len() >= rgy_launcher::tabs::Tabs::MAX {
                    capped += 1;
                    continue;
                }
                if let Some(at) = state.settings.tabs.insert_after_active(entry.tab) {
                    added += 1;
                    last_selected = Some(at);
                } else {
                    capped += 1;
                }
            }
            _ => {}
        }
    }

    if added > 0 || replaced > 0 {
        tabs_changed(state);
        if let Some(at) = last_selected {
            state.app.select_tab(at);
        }
    }
    clear_command_query_if_needed(state);
    let summary = rgy_launcher::text::tabpack_batch_done_notice(
        state.lang, added, replaced, archived, capped,
    );
    let mut warnings = vec![summary.clone()];
    if let Some(held) = held_tab_override_warning(state) {
        warnings.push(held);
    }
    state.note = Some(summary);
    state.app.set_warnings(warnings);
    let ctrl = if added > 0 || replaced > 0 {
        changed(state)
    } else {
        paint(state)
    };
    if !state.pending_tab_imports.is_empty() {
        let _ = ctrl;
        return drain_next_pending_tab_import(state);
    }
    ctrl
}

fn build_tab_profile_palette_rows(state: &State) -> Vec<(String, String)> {
    let needle = state.palette_filter.trim();
    let mut rows: Vec<(String, String)> = Vec::new();
    let save_label = rgy_launcher::text::tabprofile_save_row_label(state.lang, needle);
    rows.push((save_label, format!("{TABPROFILE_SAVE_PREFIX}{needle}")));

    let q = needle.to_lowercase();
    for prof in &state.tab_profile_entries {
        if !q.is_empty()
            && !prof.name.to_lowercase().contains(&q)
            && !prof.preview.to_lowercase().contains(&q)
        {
            continue;
        }
        rows.push((
            format!("{} ({}) — {}", prof.name, prof.count, prof.preview),
            prof.path.display().to_string(),
        ));
    }
    rows
}

fn open_tab_profile_palette(state: &mut State) -> Control {
    state.tab_profile_entries = crate::tabfilter_store::list_profiles(state.lang);
    state.palette_filter.clear();
    let rows = build_tab_profile_palette_rows(state);
    state.palette_kind = Some(PaletteKind::TabProfile);
    state.palette_touched = false;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    paint(state)
}

fn tabfilter_save_profile_named(state: &mut State, name: &str) -> Control {
    tabs_in_step(state);
    let clean = name.trim();
    let effective_name = if clean.is_empty() {
        format!("profile-{}", state.settings.tabs.len())
    } else {
        clean.to_string()
    };
    let tabs = state.settings.tabs.all().to_vec();
    match crate::tabfilter_store::save_profile(&effective_name, &tabs) {
        Ok((_path, count)) => {
            clear_command_query_if_needed(state);
            let msg =
                rgy_launcher::text::tabprofile_saved_notice(state.lang, &effective_name, count);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
        Err(reason) => {
            let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
    }
    paint(state)
}

fn tabfilter_activate_profile_from_target(state: &mut State, target: &str) -> Control {
    let pack = match crate::tabfilter_store::load_profile(target, state.lang) {
        Ok(p) => p,
        Err(reason) => {
            let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            return paint(state);
        }
    };
    let profile_name = pack.profile_name.clone().unwrap_or_else(|| {
        std::path::Path::new(target)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Profile")
            .to_string()
    });
    tabs_in_step(state);
    let cap = rgy_launcher::tabs::Tabs::MAX;
    let total = pack.tabs.len();
    let mut new_tabs = Vec::new();
    let mut entry_warnings = Vec::new();
    for entry in pack.tabs.into_iter().take(cap) {
        for w in entry.warnings {
            if entry_warnings.len() < 3 && !entry_warnings.contains(&w) {
                entry_warnings.push(w);
            }
        }
        new_tabs.push(entry.tab);
    }
    if new_tabs.is_empty() {
        return paint(state);
    }
    state.settings.tabs = rgy_launcher::tabs::Tabs::of(new_tabs);
    tabs_changed(state);
    state.app.select_tab(0);
    clear_command_query_if_needed(state);
    let msg = rgy_launcher::text::tabprofile_loaded_notice(
        state.lang,
        &profile_name,
        state.settings.tabs.len(),
    );
    let mut warnings = vec![msg.clone()];
    if total > cap {
        warnings.push(rgy_launcher::text::tabfilter_limit_alert(
            state.lang,
            &profile_name,
            cap,
        ));
    }
    append_import_warnings(state, &entry_warnings, &mut warnings);
    state.note = Some(msg);
    state.app.set_warnings(warnings);
    changed(state)
}

fn tabfilter_profile_execute(state: &mut State, chosen_val: &str) -> Control {
    state.palette_filter.clear();
    if let Some(name) = chosen_val.strip_prefix(TABPROFILE_SAVE_PREFIX) {
        return tabfilter_save_profile_named(state, name);
    }
    tabfilter_activate_profile_from_target(state, chosen_val)
}

fn project_candidate_roots(state: &State) -> Vec<std::path::PathBuf> {
    let mut seeds = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        seeds.push(cwd);
    }
    let dirs = crate::tabfilter_store::known_dirs();
    let expanded =
        rgy_launcher::expand_portable_filters(&state.app.tabs().current().filters, &dirs);
    for d in expanded.dirs {
        seeds.push(std::path::PathBuf::from(d));
    }
    for root in rgy_search_ui::configured_searchd_roots() {
        seeds.push(std::path::PathBuf::from(root));
    }
    seeds
}

fn build_project_tabs_palette_rows(state: &State) -> Vec<(String, String)> {
    let needle = state.palette_filter.trim();
    let mut rows: Vec<(String, String)> = Vec::new();
    if needle.is_empty() && state.project_tab_entries.len() > 1 {
        rows.push((
            rgy_launcher::text::project_tabs_load_all_label(
                state.lang,
                state.project_tab_entries.len(),
            ),
            PROJECT_TABS_LOAD_ALL.to_string(),
        ));
    }
    for item in &state.project_tab_entries {
        if !needle.is_empty()
            && !item
                .meta
                .matches_query(&item.tab.label, &item.tab.filters, needle)
            && !item
                .project_name
                .to_lowercase()
                .contains(&needle.to_lowercase())
        {
            continue;
        }
        let detail = if item.entry_count > 1 {
            format!("{} tabs", item.entry_count)
        } else if item.tab.filters.is_empty() {
            String::from("*")
        } else {
            item.tab.filters.clone()
        };
        rows.push((
            format!("[{}] {}  ({detail})", item.project_name, item.tab.label),
            item.path.display().to_string(),
        ));
    }
    if let Some(root) = project_candidate_roots(state).into_iter().next() {
        let target_label = root.join(".rgy").join("tabs").display().to_string();
        let row_label =
            rgy_launcher::text::project_tabs_export_row_label(state.lang, &target_label);
        if needle.is_empty() || row_label.to_lowercase().contains(&needle.to_lowercase()) {
            rows.push((
                row_label,
                format!("{PROJECT_TABS_EXPORT_PREFIX}{}", root.display()),
            ));
        }
    }
    rows
}

fn open_project_tabs_palette(state: &mut State) -> Control {
    let seeds = project_candidate_roots(state);
    state.project_tab_entries = crate::tabfilter_store::discover_project_tabs(&seeds, state.lang);
    state.palette_filter.clear();
    let rows = build_project_tabs_palette_rows(state);
    if state.project_tab_entries.is_empty() && rows.is_empty() {
        let msg = rgy_launcher::text::project_tabs_empty_notice(state.lang).to_string();
        state.note = Some(msg.clone());
        state.app.set_warnings(vec![msg]);
        return paint(state);
    }
    state.palette_kind = Some(PaletteKind::ProjectTabs);
    state.palette_touched = false;
    state.app.open_palette(rows);
    state.app.palette_select(0);
    paint(state)
}

fn project_tabs_execute(state: &mut State, chosen_val: &str) -> Control {
    state.palette_filter.clear();
    if chosen_val == PROJECT_TABS_LOAD_ALL {
        let targets: Vec<String> = state
            .project_tab_entries
            .iter()
            .map(|item| item.path.display().to_string())
            .collect();
        return tabfilter_import_many_targets(state, &targets);
    }
    if let Some(root_str) = chosen_val.strip_prefix(PROJECT_TABS_EXPORT_PREFIX) {
        tabs_in_step(state);
        let active = state.app.tabs().active();
        if let Some(tab) = state.settings.tabs.get(active).cloned() {
            match crate::tabfilter_store::export_project_tab(std::path::Path::new(root_str), &tab) {
                Ok(written) => {
                    clear_command_query_if_needed(state);
                    let msg = rgy_launcher::text::tabfilter_exported_notice(
                        state.lang,
                        &written.display().to_string(),
                    );
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                }
                Err(reason) => {
                    let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                }
            }
        }
        return paint(state);
    }
    tabfilter_import_from_path(state, std::path::Path::new(chosen_val))
}

fn tabfilter_conflict_execute(state: &mut State, action_code: &str) -> Control {
    let Some(pending) = state.pending_tab_import.take() else {
        return drain_next_pending_tab_import(state);
    };
    tabs_in_step(state);
    match action_code {
        TABFILTER_CONFLICT_ADD_DUP => {
            let mut dup_tab = pending.tab;
            dup_tab.label =
                rgy_launcher::unique_duplicate_label(&state.settings.tabs, &dup_tab.label);
            dup_tab.pinned = false;
            let _ = commit_tabfilter_insert(
                state,
                pending.source_path.as_deref(),
                dup_tab,
                &pending.meta,
                &pending.warnings,
            );
            drain_next_pending_tab_import(state)
        }
        TABFILTER_CONFLICT_SWITCH => {
            if let Some(dup) = pending.duplicate
                && dup.index < state.settings.tabs.len()
            {
                state.settings.tabs.select(dup.index);
                tabs_worn(state);
                clear_command_query_if_needed(state);
                let msg = rgy_launcher::text::tabfilter_switched_notice(
                    state.lang,
                    &dup.existing_label,
                    dup.index + 1,
                );
                state.note = Some(msg.clone());
                state.app.set_warnings(vec![msg]);
                let _ = changed(state);
            }
            drain_next_pending_tab_import(state)
        }
        TABFILTER_CONFLICT_REPLACE => {
            if let Some(dup) = pending.duplicate
                && dup.index < state.settings.tabs.len()
            {
                let label = pending.tab.label.clone();
                let _ = crate::tabfilter_store::archive_entry(
                    pending.source_path.as_deref(),
                    &pending.tab,
                    &pending.meta,
                );
                state.settings.tabs.update_at(dup.index, pending.tab);
                state.settings.tabs.select(dup.index);
                tabs_changed(state);
                state.app.select_tab(dup.index);
                clear_command_query_if_needed(state);
                let msg = rgy_launcher::text::tabfilter_replaced_notice(
                    state.lang,
                    &label,
                    dup.index + 1,
                );
                let mut warnings = vec![msg.clone()];
                append_import_warnings(state, &pending.warnings, &mut warnings);
                state.note = Some(msg);
                state.app.set_warnings(warnings);
                let _ = changed(state);
            }
            drain_next_pending_tab_import(state)
        }
        TABFILTER_CONFLICT_REPLACE_ACTIVE => {
            let active = state.settings.tabs.active();
            let label = pending.tab.label.clone();
            let _ = crate::tabfilter_store::archive_entry(
                pending.source_path.as_deref(),
                &pending.tab,
                &pending.meta,
            );
            state.settings.tabs.update_at(active, pending.tab);
            tabs_changed(state);
            state.app.select_tab(active);
            clear_command_query_if_needed(state);
            let msg = rgy_launcher::text::tabfilter_replaced_notice(state.lang, &label, active + 1);
            let mut warnings = vec![msg.clone()];
            append_import_warnings(state, &pending.warnings, &mut warnings);
            state.note = Some(msg);
            state.app.set_warnings(warnings);
            let _ = changed(state);
            drain_next_pending_tab_import(state)
        }
        _ => drain_next_pending_tab_import(state),
    }
}

/// Handle keys while the sort context menu is open (unhandled keys are swallowed).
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

/// Handle keys while the New Tab dialog is open (unhandled keys are swallowed).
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
        Key::Tab => {
            if !state.app.new_tab_mut().accept() {
                state.app.new_tab_mut().switch_field();
            }
        }
        Key::ShiftTab => state.app.new_tab_mut().switch_field_prev(),
        Key::Up => state.app.new_tab_mut().mark_previous(),
        Key::Down => state.app.new_tab_mut().mark_next(),
        Key::AltM => state.app.new_tab_mut().cycle_mode(),
        Key::AltP => state.app.new_tab_mut().toggle_pinned(),
        Key::CtrlAltEqual => state.app.new_tab_mut().toggle_keep_open(),
        Key::CtrlD => state.app.new_tab_mut().cycle_accent(),
        Key::CtrlSpace => state.app.new_tab_mut().cycle_sort(),
        Key::Enter => {
            if !state.app.new_tab_mut().accept() {
                create_tab(state);
            }
        }
        Key::Esc => {
            state.app.new_tab_closed();
        }
        _ => {}
    }
    request_new_tab_preview_count(state);
    paint(state)
}

/// Append the dialog's tab after the active tab and switch to it.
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

/// Step the selected setting by `dir`, apply immediately, rearm if needed, and save.
fn adjust_setting(state: &mut State, dir: i32) {
    let rows = active_settings_rows(state);
    let index = state.app.settings_index().min(rows.len().saturating_sub(1));
    let Some(selected) = rows.get(index).copied() else {
        return;
    };
    // Key is locked by `settings.json`.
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
    if selected != Setting::CleanCache {
        state.confirm_clean_cache = false;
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
            sync_calc_state(state);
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
            rgy_search_ui::preview::apply_adapter_policy(state.settings.adapter_policy.name());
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
            state.settings.overlay.hotkey = state.settings.overlay.hotkey.step(dir);
            rearm(state);
        }
        Setting::HotkeyWindow => {
            if let Hotkey::DoubleTap { key, window_ms } = state.settings.overlay.hotkey {
                let window_ms = step(window_ms, 50, 100, 1500, dir);
                state.settings.overlay.hotkey = Hotkey::DoubleTap { key, window_ms };
                rearm(state);
            }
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
            let len = (state.settings.tabs.len() as i32 + dir)
                .clamp(1, rgy_launcher::tabs::Tabs::MAX as i32);
            state.settings.tabs.set_len(len as usize);
            tabs_changed(state);
            return;
        }
        Setting::Plus => {
            state.settings.plus = cycle(rgy_launcher::PlusSide::ALL, state.settings.plus, dir);
        }
        Setting::TabKeepQuery => {
            state.settings.tab_keep_query = !state.settings.tab_keep_query;
            state.app.set_tab_keep_query(state.settings.tab_keep_query);
        }
        // Text fields are edited via Enter, not arrows.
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
        Setting::TabKeepOpen(index) => {
            let current = state
                .settings
                .tabs
                .get(index)
                .is_some_and(|tab| tab.keep_open);
            state.settings.set(
                &format!("tab.{index}.keep_open"),
                if current { "off" } else { "on" },
            );
            tabs_changed(state);
            return;
        }
        Setting::Key(binding) => {
            // Don't write yet: key capture hasn't committed a binding.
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
        Setting::KeepOpen => {
            state.settings.keep_open = !state.settings.keep_open;
            let msg = if state.settings.keep_open {
                rgy_launcher::text::keep_open_enabled_notice(state.lang)
            } else {
                rgy_launcher::text::keep_open_disabled_notice(state.lang)
            };
            state.note = Some(msg.to_string());
        }
        Setting::Calculator => {
            state.settings.calc_enabled = !state.settings.calc_enabled;
            sync_calc_state(state);
        }
        Setting::CasTheme => {
            let names = all_cas_theme_names(state);
            step_template_list(&names, &mut state.settings.cas_palette.template, dir);
        }
        Setting::CasSyntax => {
            state.settings.cas_syntax =
                cycle(rgy_launcher::CasSyntax::ALL, state.settings.cas_syntax, dir);
        }
        Setting::CasKeepOpen => {
            state.settings.cas_keep_open = !state.settings.cas_keep_open;
        }
        Setting::CasPlotGpu => {
            state.settings.calc_plot_gpu = !state.settings.calc_plot_gpu;
            let msg = if state.settings.calc_plot_gpu {
                "CAS plot GPU acceleration enabled (runtime OpenGL with automatic CPU fallback)"
            } else {
                "CAS plot GPU acceleration disabled (using AA CPU rasterizer)"
            };
            state.note = Some(msg.to_string());
        }
        Setting::CasFont => {
            let names: Vec<String> = rgy_launcher::settings::CAS_FONT_PRESETS
                .iter()
                .map(|s| (*s).to_string())
                .collect();
            step_template_list(&names, &mut state.settings.cas_font, dir);
        }
        Setting::CasFontSize => {
            let cur = state.settings.cas_font_size;
            let min = rgy_launcher::settings::MIN_CAS_FONT_SIZE;
            let max = rgy_launcher::settings::MAX_CAS_FONT_SIZE;
            state.settings.cas_font_size = if dir > 0 {
                if cur == 0 {
                    min
                } else if cur >= max {
                    0
                } else {
                    cur + 1
                }
            } else if cur == 0 {
                max
            } else if cur <= min {
                0
            } else {
                cur - 1
            };
        }
        Setting::IconStyle => {
            let names = all_icon_style_names();
            step_template_list(&names, &mut state.settings.icons.style, dir);
            refresh_resolved_icons(state);
        }
        Setting::CalcDecimal => {
            state.settings.calc_decimal = cycle(
                rgy_launcher::DecimalPoint::ALL,
                state.settings.calc_decimal,
                dir,
            );
            sync_calc_state(state);
        }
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
            state.stop_daemon();
            return;
        }
        Setting::DaemonInfo => {
            refresh_index(state);
            state.system_fonts = None;
            let _ = state.source.ask_who();
            return;
        }
        Setting::IndexInfo => {
            if let Some(local) = state.index_blob.as_deref() {
                let blob = crate::index_info::pick_readable_blob(
                    local,
                    state.index_service_blob.as_deref(),
                );
                let path_str = blob.to_string_lossy().into_owned();
                state.note = Some(match actions::copy_path(&path_str, state.lang) {
                    Ok(()) => rgy_launcher::text::index_path_copied(state.lang, &path_str),
                    Err(reason) => reason,
                });
            }
            return;
        }
        Setting::IndexSync => {
            if displayed_index_is_service(state) {
                state.note =
                    Some(rgy_launcher::text::index_service_readonly_note(state.lang).to_string());
            }
            state.sync_index();
            return;
        }
        Setting::IndexDelete => {
            if !state.confirm_delete {
                state.confirm_delete = true;
                let base = Text::for_lang(state.lang).settings_index_delete_confirm;
                state.note = Some(if displayed_index_is_service(state) {
                    format!(
                        "{} {}",
                        rgy_launcher::text::index_service_readonly_note(state.lang),
                        base
                    )
                } else {
                    base.to_string()
                });
                return;
            }
            state.confirm_delete = false;
            state.note = Some(rgy_launcher::text::index_delete_stopping(state.lang).to_string());
            state.delete_index();
            return;
        }
        Setting::CleanCache => {
            if !state.confirm_clean_cache {
                state.confirm_clean_cache = true;
                state.note = Some(rgy_launcher::text::clean_cache_confirm(state.lang).to_string());
                return;
            }
            state.confirm_clean_cache = false;
            state.note = Some(rgy_launcher::text::clean_cache_running(state.lang).to_string());
            state.clean_cache();
            return;
        }
        Setting::Export => {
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
            refresh_resolved_icons(state);
            if !state.held.is_empty() {
                let text = Text::for_lang(state.lang);
                state.note = Some(text.settings_defaults_held.to_string());
            }
            state.app.set_width(state.settings.overlay.width);
            state.app.set_sort(state.settings.list_sort);
            state.app.set_symlinks(state.settings.symlinks);
            state.app.set_cloud(state.settings.cloud);
            rgy_search_ui::preview::apply_adapter_policy(state.settings.adapter_policy.name());
            state.rows_fit = rgy_launcher::app::rows_that_fit(state.room);
            state
                .app
                .set_visible_rows(state.settings.overlay.rows.min(state.rows_fit as u32) as usize);
            rearm(state);
            // Sync restored tabs to the model and re-query (`tabs_changed` saves, so return early).
            tabs_changed(state);
            return;
        }
        Setting::WheelDelta => {
            let next = (state.settings.wheel_delta as i64 + dir as i64).max(1);
            state.settings.set("wheel.delta", &next.to_string());
        }
        Setting::ScrollFast => {
            let next = (state.settings.scroll_fast as i64 + dir as i64).max(1);
            state.settings.set("scroll.fast", &next.to_string());
        }
        Setting::MaxResults => {
            state.settings.max_results =
                rgy_launcher::step_results_limit(state.settings.max_results, dir);
            if !state.app.composed().as_text().is_empty() {
                let _ = ask_the_question(state);
            }
        }
        Setting::AdapterPolicy => {
            state.settings.adapter_policy = cycle(
                rgy_launcher::AdapterPolicy::ALL,
                state.settings.adapter_policy,
                dir,
            );
            rgy_search_ui::preview::apply_adapter_policy(state.settings.adapter_policy.name());
        }
    }
    save_settings(state);
}

fn displayed_index_is_service(state: &State) -> bool {
    state.index_blob.as_deref().is_some_and(|local| {
        crate::index_info::pick_readable_with_origin(local, state.index_service_blob.as_deref()).1
            == crate::index_info::IndexOrigin::Service
    })
}

/// Formatted live daemon status for `Setting::DaemonInfo`.
fn daemon_line(state: &State) -> String {
    rgy_launcher::settings::Settings::daemon_line(
        state.status.connected,
        state.status.indexed,
        state.status.pid,
        state.status.uptime_s,
        state.status.feed.map(|f| f.as_str()),
        state.status.catch_up.map(|c| c.as_str()),
        state.status.daemon_tv,
        state.lang,
    )
}

/// Formatted value for `Setting::IndexInfo` (checks local cache and Windows service index).
fn index_line(state: &State) -> String {
    let text = Text::for_lang(state.lang);
    let Some(local) = state.index_blob.as_deref() else {
        return text.index_none.to_string();
    };
    let (blob, origin) =
        crate::index_info::pick_readable_with_origin(local, state.index_service_blob.as_deref());
    let Some(measured) = rgy_name_core::persist::measure(&blob) else {
        return text.index_none.to_string();
    };
    // Missing sidecar (e.g. crash between writes) renders a dash for the root.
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
    let summary =
        rgy_launcher::settings::Settings::index_line(&root, entries, bytes, built, now, state.lang);
    format!("{} · {summary}", origin.label(state.lang))
}

/// Step the overlay zoom by `steps` increments (`> 0` zooms in, `< 0` zooms out), recomputing how many rows fit on screen, showing a status note, and saving.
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

/// Divide initial 100%-scale work-area height by `zoom` (guarded against zero).
fn room_at_zoom(room: u32, zoom: u32) -> u32 {
    room * 100 / zoom.max(1)
}

fn step(value: u32, by: i32, min: u32, max: u32, dir: i32) -> u32 {
    let moved = value as i64 + by as i64 * dir as i64;
    moved.clamp(min as i64, max as i64) as u32
}

/// Step through `names`; unknown `current` starts from the first entry.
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
        Mode::Palette if state.palette_kind == Some(PaletteKind::CasTheme) => state
            .app
            .palette_rows()
            .iter()
            .map(|(name, _)| {
                if rgy_launcher::Theme::is_inherit(name) {
                    Some(resolved_theme.accent)
                } else {
                    resolve_named_theme(state, name).map(|t| t.accent)
                }
            })
            .collect(),
        Mode::Palette if state.palette_kind == Some(PaletteKind::CasSyntax) => {
            let cas_theme = resolve_cas_theme(state, resolved_theme);
            state
                .app
                .palette_rows()
                .iter()
                .map(|(name, _)| {
                    rgy_launcher::CasSyntax::named(name).map(|p| p.colors(cas_theme).command)
                })
                .collect()
        }
        Mode::Palette
            if matches!(
                state.palette_kind,
                Some(PaletteKind::VisionColor(_) | PaletteKind::CasSyntaxTokenColor(_))
            ) =>
        {
            state
                .app
                .palette_rows()
                .iter()
                .map(|(_, right)| rgy_launcher::Rgb::parse(right))
                .collect()
        }
        Mode::Settings => active_settings
            .iter()
            .map(|&setting| match setting {
                Setting::Theme => Some(resolved_theme.accent),
                Setting::CasTheme => Some(resolve_cas_theme(state, resolved_theme).accent),
                Setting::CasSyntax => {
                    let cas_theme = resolve_cas_theme(state, resolved_theme);
                    Some(state.settings.resolve_cas_syntax_colors(cas_theme).command)
                }
                Setting::IconStyle => state.settings.icons.color,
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

fn cycle<T: Copy + PartialEq>(all: &[T], current: T, dir: i32) -> T {
    let at = all
        .iter()
        .position(|one| *one == current)
        .map(|at| at as i64)
        .unwrap_or(0);
    all[(at + dir as i64).rem_euclid(all.len() as i64) as usize]
}

/// Arm the hotkey the settings now name.
fn rearm(state: &mut State) {
    drop(state.arm.take());
    #[cfg(target_os = "linux")]
    {
        let desktop = crate::desktop_env::detect();
        if desktop == crate::desktop_env::Desktop::Kde && crate::kde_shortcut::is_registered() {
            match crate::kde_shortcut::combo_from_hotkey(state.settings.overlay.hotkey) {
                Some(combo) => {
                    let exe = std::env::current_exe()
                        .unwrap_or_else(|_| std::path::PathBuf::from("rgxy"));
                    if let Err(reason) = crate::kde_shortcut::register(&exe, Some(&combo.qt_text)) {
                        let message = Text::for_lang(state.lang)
                            .hotkey_not_armed
                            .replace("{reason}", &reason);
                        let _ = state.note_tx.send(message);
                    }
                }
                None => {
                    let msg = match state.lang {
                        Lang::Portuguese => {
                            "Atalhos de duplo-toque não são suportados pelo KGlobalAccel do KDE; escolha uma combinação (ex.: Alt+Space ou Ctrl+Space)."
                                .to_string()
                        }
                        _ => {
                            "Double-tap hotkeys are not supported by KDE KGlobalAccel; pick a key chord (e.g. Alt+Space or Ctrl+Space)."
                                .to_string()
                        }
                    };
                    let _ = state.note_tx.send(msg);
                }
            }
            return;
        }
        if desktop == crate::desktop_env::Desktop::Cosmic && crate::cosmic_shortcut::is_registered()
        {
            if let Some(combo) = state.settings.overlay.hotkey.spell().strip_prefix("combo ") {
                let exe =
                    std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("rgxy"));
                if let Err(reason) = crate::cosmic_shortcut::register(&exe, Some(combo)) {
                    let message = Text::for_lang(state.lang)
                        .hotkey_not_armed
                        .replace("{reason}", &reason);
                    let _ = state.note_tx.send(message);
                }
            }
            return;
        }
        if crate::wayland::is_wayland_session() {
            if crate::wayland::is_portal_managed() {
                crate::wayland::rebind_global_shortcuts(
                    state.settings.overlay.hotkey,
                    desktop,
                    state.note_tx.clone(),
                    state.lang,
                );
            }
            return;
        }
    }
    match Arm::of(state.hwnd, &state.settings.overlay.hotkey) {
        Ok(armed) => state.arm = Some(armed),
        Err(reason) => {
            #[allow(unused_mut)]
            let mut message = Text::for_lang(state.lang)
                .hotkey_not_armed
                .replace("{reason}", &reason);
            #[cfg(target_os = "linux")]
            if crate::desktop_env::detect() == crate::desktop_env::Desktop::Kde
                && reason.contains("another program already holds the key")
            {
                let hint = match state.lang {
                    Lang::Portuguese => {
                        " (no KDE o KRunner usa Alt+Space; escolha outra tecla ou execute `rgxy --register-shortcut alt+space`)"
                    }
                    _ => {
                        " (on KDE, KRunner owns Alt+Space; pick another key or run `rgxy --register-shortcut alt+space`)"
                    }
                };
                message.push_str(hint);
            }
            let _ = state.note_tx.send(message);
        }
    }
}

/// Persist settings on the single-worker `WRITES` pool so latest state wins without spawning per keystroke.
fn save_settings(state: &State) {
    let Some(path) = state.settings_path.clone() else {
        return;
    };
    let settings = state.settings.clone();
    let held = state.held.clone();
    let lang = state.lang;
    let tx = state.note_tx.clone();
    let wake = wake_arg(state.hwnd);
    state.writes.submit(Box::new(move || {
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

/// The `/status` report (A4): the index, the daemon and the last answer's layers.
fn status_report_lines(state: &State) -> Vec<String> {
    let text = Text::for_lang(state.lang);
    let status = &state.status;
    let mut lines = Vec::new();
    lines.push(rgy_launcher::text::fill(
        text.status_index,
        &[&index_line(state)],
    ));
    let gone = status.asked && !status.connected && status.local.is_none();
    lines.push(
        if gone {
            text.status_daemon_off
        } else {
            text.status_daemon_on
        }
        .to_string(),
    );
    if let Some(pid) = status.pid {
        lines.push(format!("pid: {pid}"));
    }
    if let Some(uptime) = status.uptime_s {
        lines.push(format!("uptime: {uptime}s"));
    }
    if let Some(layer) = status.layer {
        let word = match layer {
            Layer::Names => text.layer_names,
            Layer::Content => text.layer_content,
        };
        lines.push(rgy_launcher::text::fill(text.status_layer, &[word]));
    }
    if let Some(backend) = status.backend {
        lines.push(rgy_launcher::text::fill(
            text.status_backend,
            &[backend.label(state.lang)],
        ));
    }
    if status.daemon_tv || status.tv {
        lines.push(rgy_launcher::text::fill(
            text.status_pack_store,
            &[text.status_yes],
        ));
    }
    for warning in state.app.warnings() {
        lines.push(warning.clone());
    }
    lines
}

/// Run the `rgy` command line for `/rgy <args>` (A4), off the window thread.
fn run_rgy_command(args: &[String]) -> Result<String, String> {
    let name = if cfg!(windows) {
        "searchctl.exe"
    } else {
        "searchctl"
    };
    let program = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| std::path::PathBuf::from("searchctl"));
    let mut command = std::process::Command::new(&program);
    command.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .output()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    if !output.status.success() && text.trim().is_empty() {
        return Err(format!(
            "{} exited with {}",
            program.display(),
            output.status.code().unwrap_or(-1)
        ));
    }
    Ok(text)
}

fn run_action(state: &mut State, action: Action) -> Control {
    if action == Action::Settings {
        open_settings_panel(state);
        return paint(state);
    }
    if action == Action::Doctor {
        let report = crate::doctor::lines(&crate::doctor::findings());
        state.preview_path = None;
        state.preview_tab = rgy_launcher::PreviewTab::Inspect;
        state.app.set_preview(Preview {
            title: rgy_launcher::text::action_doctor_label(state.lang).to_string(),
            lines: report,
            start_line: 0,
            tab: rgy_launcher::PreviewTab::Inspect,
            ..Preview::default()
        });
        return paint(state);
    }
    if action == Action::Adapters {
        state.preview_path = None;
        state.preview_tab = rgy_launcher::PreviewTab::Inspect;
        state
            .app
            .set_preview(rgy_search_ui::preview::adapters_report(state.lang));
        return paint(state);
    }
    if action == Action::Status {
        let lines = status_report_lines(state);
        state.preview_path = None;
        state.preview_tab = rgy_launcher::PreviewTab::Inspect;
        state.app.set_preview(Preview {
            title: rgy_launcher::text::action_status_label(state.lang).to_string(),
            lines,
            start_line: 0,
            tab: rgy_launcher::PreviewTab::Inspect,
            ..Preview::default()
        });
        return paint(state);
    }
    if action == Action::Rgy {
        let text = Text::for_lang(state.lang);
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">rgy")
            .or_else(|| trimmed.strip_prefix("/rgy"))
            .map(str::trim)
            .unwrap_or("");
        if arg.is_empty() {
            let msg = text.rgy_needs_arguments.to_string();
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            return paint(state);
        }
        let args: Vec<String> = arg.split_whitespace().map(String::from).collect();
        let tx = state.preview_tx.clone();
        let wake = wake_arg(state.hwnd);
        let lang = state.lang;
        // Off the window's thread: a slow command must not freeze the bar (A4).
        PREVIEWS.submit(Box::new(move || {
            let lines = match run_rgy_command(&args) {
                Ok(out) => {
                    let v: Vec<String> = out.lines().map(String::from).collect();
                    if v.is_empty() {
                        vec![Text::for_lang(lang).status_none.to_string()]
                    } else {
                        v
                    }
                }
                Err(reason) => vec![reason],
            };
            let _ = tx.send(PreviewReply::Rgy { lines });
            wake_window(wake);
        }));
        return paint(state);
    }
    if action == Action::CalcCopy {
        let text = Text::for_lang(state.lang);
        if let Some(sheet) = active_calc_sheet(state) {
            let pairs = sheet.formatted_pairs();
            let msg = match actions::copy_path(&pairs, state.lang) {
                Ok(()) => text.content_copied.to_string(),
                Err(reason) => reason,
            };
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        } else {
            state
                .app
                .set_warnings(vec![text.nothing_to_paste.to_string()]);
        }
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
    if action == Action::CasTheme {
        let text = Text::for_lang(state.lang);
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">cas-theme")
            .or_else(|| trimmed.strip_prefix("/cas-theme"))
            .or_else(|| trimmed.strip_prefix(">calc-theme"))
            .or_else(|| trimmed.strip_prefix("/calc-theme"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            if rgy_launcher::Theme::is_inherit(arg) || resolve_named_theme(state, arg).is_some() {
                if state.held.holds("cas.theme") || state.held.holds("calc.theme") {
                    state
                        .app
                        .set_warnings(vec![text.settings_held.replace("{key}", "cas.theme")]);
                } else {
                    let canonical = if rgy_launcher::Theme::is_inherit(arg) {
                        rgy_launcher::Theme::INHERIT
                    } else {
                        arg
                    };
                    state.cas_theme_preview_origin = None;
                    state.settings.cas_palette.template = canonical.to_string();
                    save_settings(state);
                    state.app.clear_query();
                    let display = if rgy_launcher::Theme::is_inherit(canonical) {
                        rgy_launcher::text::cas_theme_inherit(state.lang)
                    } else {
                        canonical
                    };
                    state
                        .app
                        .set_warnings(vec![rgy_launcher::text::cas_theme_applied(
                            state.lang, display,
                        )]);
                }
            } else {
                let matches = matching_cas_theme_names(state, arg);
                if matches.is_empty() {
                    state
                        .app
                        .set_warnings(vec![text.theme_unknown.replace("{name}", arg)]);
                } else {
                    open_cas_theme_palette(state, matches, true);
                }
            }
        } else {
            let names = all_cas_theme_names(state);
            open_cas_theme_palette(state, names, false);
        }
        return paint(state);
    }
    if action == Action::CasSyntax {
        let text = Text::for_lang(state.lang);
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">cas-syntax")
            .or_else(|| trimmed.strip_prefix("/cas-syntax"))
            .or_else(|| trimmed.strip_prefix(">cas-palette"))
            .or_else(|| trimmed.strip_prefix("/cas-palette"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            if let Some(preset) = rgy_launcher::CasSyntax::named(arg) {
                if state.held.holds("cas.syntax") || state.held.holds("calc.syntax") {
                    state
                        .app
                        .set_warnings(vec![text.settings_held.replace("{key}", "cas.syntax")]);
                } else {
                    state.cas_syntax_preview_origin = None;
                    state.settings.cas_syntax = preset;
                    save_settings(state);
                    state.app.clear_query();
                    let msg = rgy_launcher::text::cas_syntax_applied(state.lang, preset.name());
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                }
            } else {
                let matches = matching_cas_syntax_names(arg);
                if matches.is_empty() {
                    state
                        .app
                        .set_warnings(vec![text.theme_unknown.replace("{name}", arg)]);
                } else {
                    open_cas_syntax_palette(state, matches, true);
                }
            }
        } else {
            let names = matching_cas_syntax_names("");
            open_cas_syntax_palette(state, names, false);
        }
        return paint(state);
    }
    if action == Action::Icons {
        let text = Text::for_lang(state.lang);
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">icons")
            .or_else(|| trimmed.strip_prefix("/icons"))
            .or_else(|| trimmed.strip_prefix(">icon-style"))
            .or_else(|| trimmed.strip_prefix("/icon-style"))
            .or_else(|| trimmed.strip_prefix(">cas-icons"))
            .or_else(|| trimmed.strip_prefix("/cas-icons"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let all = all_icon_style_names();
        if let Some(arg) = arg {
            let exact = rgy_launcher::IconStyle::named(arg)
                .map(|s| s.name().to_string())
                .or_else(|| all.iter().find(|n| n.eq_ignore_ascii_case(arg)).cloned());
            if let Some(chosen) = exact {
                if state.held.holds("icons.style")
                    || state.held.holds("icon.style")
                    || state.held.holds("cas.icons")
                {
                    state
                        .app
                        .set_warnings(vec![text.settings_held.replace("{key}", "icons.style")]);
                } else {
                    state.icons_preview_origin = None;
                    state.settings.icons.style = chosen.clone();
                    refresh_resolved_icons(state);
                    save_settings(state);
                    state.app.clear_query();
                    let msg = rgy_launcher::text::icon_style_applied(state.lang, &chosen);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                }
            } else {
                let matches = matching_icon_style_names(arg);
                if matches.is_empty() {
                    state
                        .app
                        .set_warnings(vec![text.theme_unknown.replace("{name}", arg)]);
                } else {
                    open_icons_palette(state, matches, true);
                }
            }
        } else {
            open_icons_palette(state, all, false);
        }
        return paint(state);
    }
    if action == Action::CasSkinExport {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">cas-skin-export")
            .or_else(|| trimmed.strip_prefix("/cas-skin-export"))
            .or_else(|| trimmed.strip_prefix(">cas-export"))
            .or_else(|| trimmed.strip_prefix("/cas-export"))
            .or_else(|| trimmed.strip_prefix(">export-cas-theme"))
            .or_else(|| trimmed.strip_prefix("/export-cas-theme"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            match crate::cas_skins::resolve_skin_target(arg, true) {
                Ok(path) => return cas_skin_export_to_path(state, &path, arg),
                Err(reason) => {
                    let msg = rgy_launcher::text::cas_skin_error_notice(state.lang, &reason);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                    return paint(state);
                }
            }
        }
        return cas_skin_export_interactive(state);
    }
    if action == Action::CasSkinImport {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">cas-skin-import")
            .or_else(|| trimmed.strip_prefix("/cas-skin-import"))
            .or_else(|| trimmed.strip_prefix(">cas-import"))
            .or_else(|| trimmed.strip_prefix("/cas-import"))
            .or_else(|| trimmed.strip_prefix(">import-cas-theme"))
            .or_else(|| trimmed.strip_prefix("/import-cas-theme"))
            .or_else(|| trimmed.strip_prefix(">cas-skin"))
            .or_else(|| trimmed.strip_prefix("/cas-skin"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            match crate::cas_skins::resolve_skin_target(arg, false) {
                Ok(path) => return cas_skin_import_from_path(state, &path),
                Err(reason) => {
                    let msg = rgy_launcher::text::cas_skin_error_notice(state.lang, &reason);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                    return paint(state);
                }
            }
        }
        return open_cas_skin_palette(state);
    }
    if action == Action::CasSkinRemove {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix("/cas-skin-remove")
            .or_else(|| trimmed.strip_prefix(">cas-skin-remove"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            let themes_dir = crate::custom_themes::themes_dir();
            let icons_dir = crate::custom_icons::icons_dir();
            let skins_dir = crate::cas_skins::skins_dir();
            match crate::cas_skins::remove_skin(
                arg,
                themes_dir.as_deref(),
                icons_dir.as_deref(),
                skins_dir.as_deref(),
            ) {
                Ok(slug) => {
                    crate::cas_skins::save_active_visual(skins_dir.as_deref(), None);
                    state.cas_skin_visual = None;
                    let (custom_themes, _) = crate::custom_themes::load_all_with_problems();
                    state.custom_themes = custom_themes;
                    refresh_resolved_icons(state);
                    let msg = rgy_launcher::text::cas_skin_removed_notice(state.lang, &slug);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                }
                Err(reason) => {
                    let msg = rgy_launcher::text::cas_skin_error_notice(state.lang, &reason);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                }
            }
            return paint(state);
        }
        return open_cas_skin_remove_palette(state);
    }
    if action == Action::CasLatex {
        if let Some(sheet) = active_calc_sheet(state) {
            let latex = rgy_launcher::sheet_to_latex(&sheet);
            let msg = match actions::copy_path(&latex, state.lang) {
                Ok(()) => rgy_launcher::text::cas_latex_copied_notice(state.lang).to_string(),
                Err(e) => e,
            };
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        } else {
            let msg = rgy_launcher::text::cas_empty_draft_notice(state.lang).to_string();
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
        }
        return paint(state);
    }
    if action == Action::CasSyntaxTokens {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix("/cas-tokens")
            .or_else(|| trimmed.strip_prefix(">cas-tokens"))
            .or_else(|| trimmed.strip_prefix("/cas-syntax-tokens"))
            .or_else(|| trimmed.strip_prefix(">cas-syntax-tokens"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            let mut parts = arg.split_whitespace();
            if let (Some(role), Some(val)) = (parts.next(), parts.next()) {
                let is_reset = val.eq_ignore_ascii_case("reset")
                    || val.eq_ignore_ascii_case("default")
                    || val.eq_ignore_ascii_case("auto");
                let rgb = if is_reset {
                    None
                } else {
                    match rgy_launcher::Rgb::parse(val) {
                        Some(c) => Some(c),
                        None => {
                            let msg = format!("invalid color '{val}' (expected #RRGGBB or reset)");
                            state.note = Some(msg.clone());
                            state.app.set_warnings(vec![msg]);
                            return paint(state);
                        }
                    }
                };
                if state.held.holds(&format!("cas.syntax.{role}")) {
                    let msg = format!("cas.syntax.{role} is held by settings.json");
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                    return paint(state);
                }
                if state.settings.cas_syntax_overrides.set_role(role, rgb) {
                    save_settings(state);
                    let msg = format!(
                        "cas.syntax.{role} = {}",
                        rgb.map(|c| c.hex())
                            .unwrap_or_else(|| String::from("default"))
                    );
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                    return paint(state);
                }
            }
        }
        return open_cas_tokens_palette(state);
    }
    if action == Action::CasIconSlots {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix("/icon-slots")
            .or_else(|| trimmed.strip_prefix(">icon-slots"))
            .or_else(|| trimmed.strip_prefix("/cas-icon-slots"))
            .or_else(|| trimmed.strip_prefix(">cas-icon-slots"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            let mut parts = arg.splitn(2, char::is_whitespace);
            if let (Some(slot_name), Some(val)) = (parts.next(), parts.next())
                && let Some(slot) = rgy_launcher::IconSlot::named(slot_name)
            {
                let v = val.trim();
                if v.eq_ignore_ascii_case("reset") || v.eq_ignore_ascii_case("default") {
                    state.settings.icons.overrides.remove(&slot);
                } else {
                    state.settings.icons.overrides.insert(slot, v.to_string());
                }
                refresh_resolved_icons(state);
                save_settings(state);
                let msg = rgy_launcher::text::icon_style_applied(state.lang, slot.name());
                state.note = Some(msg.clone());
                state.app.set_warnings(vec![msg]);
                return paint(state);
            }
        }
        return open_icon_slots_palette(state);
    }
    if action == Action::CasSave {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">cas-save")
            .or_else(|| trimmed.strip_prefix("/cas-save"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            let body = current_cas_text_for_save(state);
            if body.trim().is_empty() {
                let msg = rgy_launcher::text::cas_empty_draft_notice(state.lang).to_string();
                state.note = Some(msg.clone());
                state.app.set_warnings(vec![msg]);
                return paint(state);
            }
            if let Some(path) =
                crate::cas_drafts::resolve_draft_target(state.settings_path.as_deref(), arg, true)
            {
                state.app.clear_query();
                state.app.insert_multiline_str(&body);
                let _ = changed(state);
                return cas_save_to_path(state, &path, &body);
            }
            let msg = format!("invalid draft target: {arg}");
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            return paint(state);
        }
        return cas_save_interactive(state);
    }
    if action == Action::CasLoad {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">cas-load")
            .or_else(|| trimmed.strip_prefix("/cas-load"))
            .or_else(|| trimmed.strip_prefix(">cas-open"))
            .or_else(|| trimmed.strip_prefix("/cas-open"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            if arg.eq_ignore_ascii_case("last")
                && let Some(dir) = crate::cas_drafts::drafts_dir(state.settings_path.as_deref())
            {
                let last_path = dir.join(".last-session.txt");
                if last_path.is_file() {
                    return cas_load_from_path(state, &last_path);
                }
            }
            if let Some(path) =
                crate::cas_drafts::resolve_draft_target(state.settings_path.as_deref(), arg, false)
            {
                return cas_load_from_path(state, &path);
            }
            let msg = format!("invalid draft target: {arg}");
            state.note = Some(msg.clone());
            state.app.set_warnings(vec![msg]);
            return paint(state);
        }
        return cas_load_interactive(state);
    }
    if action == Action::CasPlotExport {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">cas-plot-export")
            .or_else(|| trimmed.strip_prefix("/cas-plot-export"))
            .or_else(|| trimmed.strip_prefix(">plot-export"))
            .or_else(|| trimmed.strip_prefix("/plot-export"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        return cas_plot_export(state, arg);
    }
    if action == Action::CasPlotCopy {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let as_svg = if trimmed.eq_ignore_ascii_case("/cas-plot-copy-svg")
            || trimmed.eq_ignore_ascii_case(">cas-plot-copy-svg")
        {
            true
        } else {
            trimmed
                .strip_prefix(">cas-plot-copy")
                .or_else(|| trimmed.strip_prefix("/cas-plot-copy"))
                .or_else(|| trimmed.strip_prefix(">plot-copy"))
                .or_else(|| trimmed.strip_prefix("/plot-copy"))
                .is_some_and(|rest| rest.trim().eq_ignore_ascii_case("svg"))
        };
        return cas_plot_copy(state, as_svg);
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
        let is_cmd = rgy_launcher::commands::is_command(&raw);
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
    if action == Action::ExportTab {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">export-tab")
            .or_else(|| trimmed.strip_prefix("/export-tab"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let active = state.app.tabs().active();
        if let Some(arg) = arg {
            match crate::tabfilter_store::resolve_target(arg, true) {
                Ok(path) => return tabfilter_export_to_path(state, active, &path),
                Err(reason) => {
                    let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                    return paint(state);
                }
            }
        }
        return tabfilter_export_interactive(state, active);
    }
    if action == Action::ImportTab {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">import-tab")
            .or_else(|| trimmed.strip_prefix("/import-tab"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            if rgy_launcher::is_rgxy_uri(arg) {
                return tabfilter_import_many_targets(state, &[arg.to_string()]);
            }
            match crate::tabfilter_store::resolve_target(arg, false) {
                Ok(path) => return tabfilter_import_from_path(state, &path),
                Err(reason) => {
                    let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                    return paint(state);
                }
            }
        }
        return open_tabfilter_palette(state);
    }
    if action == Action::ExportAllTabs {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">export-all-tabs")
            .or_else(|| trimmed.strip_prefix("/export-all-tabs"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            match crate::tabfilter_store::resolve_target_with_ext(
                arg,
                true,
                rgy_launcher::TABPACK_EXT,
            ) {
                Ok(path) => return tabfilter_export_all_to_path(state, &path),
                Err(reason) => {
                    let msg = rgy_launcher::text::tabfilter_error_notice(state.lang, &reason);
                    state.note = Some(msg.clone());
                    state.app.set_warnings(vec![msg]);
                    return paint(state);
                }
            }
        }
        return tabfilter_export_all_interactive(state);
    }
    if action == Action::TabProfile {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim();
        let arg = trimmed
            .strip_prefix(">tab-profiles")
            .or_else(|| trimmed.strip_prefix("/tab-profiles"))
            .or_else(|| trimmed.strip_prefix(">tab-profile"))
            .or_else(|| trimmed.strip_prefix("/tab-profile"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(arg) = arg {
            if let Some(name) = arg
                .strip_prefix("save ")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return tabfilter_save_profile_named(state, name);
            }
            return tabfilter_activate_profile_from_target(state, arg);
        }
        return open_tab_profile_palette(state);
    }
    if action == Action::ProjectTabs {
        return open_project_tabs_palette(state);
    }
    if action == Action::CopyTab {
        let raw = state.app.query().text().to_string();
        let trimmed = raw.trim().to_ascii_lowercase();
        let as_tsv = trimmed.ends_with(" tsv") || trimmed.ends_with("--tsv");
        let active = state.app.tabs().active();
        return tabfilter_copy_tab_at(state, active, as_tsv);
    }
    if action == Action::PasteTab {
        return tabfilter_paste_from_clipboard(state);
    }
    if action == Action::NewTab {
        open_new_tab_dialog(state);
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
        if rgy_launcher::commands::is_command(trimmed) {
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
    if action == Action::ToggleKeepOpen {
        if state.held.holds("overlay.keep_open") {
            let text = Text::for_lang(state.lang);
            state.app.set_warnings(vec![
                text.settings_held.replace("{key}", "overlay.keep_open"),
            ]);
            return paint(state);
        }
        state.settings.keep_open = !state.settings.keep_open;
        save_settings(state);
        let msg = if state.settings.keep_open {
            rgy_launcher::text::keep_open_enabled_notice(state.lang)
        } else {
            rgy_launcher::text::keep_open_disabled_notice(state.lang)
        };
        state.note = Some(msg.to_string());
        state.app.set_warnings(vec![msg.to_string()]);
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
        state.app.set_warnings(vec![
            Text::for_lang(state.lang).no_result_selected.to_string(),
        ]);
        return paint(state);
    };
    if let Some(reason) = action.refusal(row.icon(), state.lang) {
        state.app.set_warnings(vec![reason]);
        return paint(state);
    }
    match action {
        // Intercepted above, before the row is asked for.
        Action::Status | Action::Rgy => paint(state),
        Action::Open => {
            // Record MRU only after open succeeds.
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
            // Remember the query on reveal, but don't count opening the parent folder as using the file.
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
            if state.app.marked_count() > 0 {
                let paths: Vec<String> =
                    state.app.marked_paths().iter().take(32).cloned().collect();
                let mut opened_any = false;
                let mut last_err = None;
                for p in &paths {
                    match (state.open_editor)(p) {
                        Ok(()) => {
                            opened_any = true;
                            state.record_use(p);
                        }
                        Err(e) => last_err = Some(e),
                    }
                }
                if let Some(reason) = last_err {
                    let text = Text::for_lang(state.lang);
                    state
                        .app
                        .set_warnings(vec![text.editor_failed.replace("{e}", &reason)]);
                }
                if opened_any {
                    state.remember_query();
                    return hide_window(state);
                }
                return paint(state);
            }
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
            let marked: Vec<String> = if state.app.marked_count() > 0 {
                state.app.marked_paths().iter().take(32).cloned().collect()
            } else {
                vec![row.path.clone()]
            };
            let lang = state.lang;
            let wake = wake_arg(state.hwnd);
            PREVIEWS.submit(Box::new(move || {
                let text = Text::for_lang(lang);
                let message = if marked.len() == 1 {
                    if rgy_launcher::query::split_archive_query(&marked[0])
                        .is_some_and(|(_, m)| !m.is_empty())
                    {
                        match rgy_search_ui::preview::read_archive_member_text(&marked[0]) {
                            Ok(body) => match actions::copy_path(&body, lang) {
                                Ok(()) => text.content_copied.to_string(),
                                Err(reason) => reason,
                            },
                            Err(reason) => reason,
                        }
                    } else {
                        let preview = rgy_search_ui::preview::of(&marked[0], lang, 0);
                        if preview.start_line == 0 {
                            preview.lines.join("\n")
                        } else {
                            let body = preview.lines.join("\n");
                            match actions::copy_path(&body, lang) {
                                Ok(()) => text.content_copied.to_string(),
                                Err(reason) => reason,
                            }
                        }
                    }
                } else {
                    let mut out = String::new();
                    for p in &marked {
                        let body = if rgy_launcher::query::split_archive_query(p)
                            .is_some_and(|(_, m)| !m.is_empty())
                        {
                            rgy_search_ui::preview::read_archive_member_text(p).ok()
                        } else {
                            let preview = rgy_search_ui::preview::of(p, lang, 0);
                            (preview.start_line > 0).then(|| preview.lines.join("\n"))
                        };
                        if let Some(body) = body {
                            if !out.is_empty() {
                                out.push_str("\n\n");
                            }
                            out.push_str(&format!("=== {p} ===\n"));
                            out.push_str(&body);
                        }
                    }
                    if out.is_empty() {
                        text.empty_file.to_string()
                    } else {
                        match actions::copy_path(&out, lang) {
                            Ok(()) => text.content_copied.to_string(),
                            Err(reason) => reason,
                        }
                    }
                };
                let _ = tx.send(PreviewReply::CopyContent { message });
                wake_window(wake);
            }));
            paint(state)
        }
        Action::ExtractMember => {
            let tx = state.preview_tx.clone();
            let path = row.path.clone();
            let wake = wake_arg(state.hwnd);
            PREVIEWS.submit(Box::new(move || {
                let message = match rgy_search_ui::preview::extract_archive_member(&path, None) {
                    Ok(dest) => format!("extracted -> {}", dest.display()),
                    Err(reason) => reason,
                };
                let _ = tx.send(PreviewReply::CopyContent { message });
                wake_window(wake);
            }));
            paint(state)
        }
        Action::CopyChunk => {
            let tx = state.preview_tx.clone();
            let targets: Vec<(String, u32)> = if state.app.marked_count() > 0 {
                state
                    .app
                    .marked_paths()
                    .iter()
                    .take(32)
                    .map(|p| (p.clone(), 1))
                    .collect()
            } else {
                vec![(row.path.clone(), row.line)]
            };
            let lang = state.lang;
            let wake = wake_arg(state.hwnd);
            PREVIEWS.submit(Box::new(move || {
                let text = Text::for_lang(lang);
                let mut chunks = Vec::new();
                let mut last_err = None;
                for (p, l) in &targets {
                    match rgy_search_ui::preview::chunk_for_clipboard(p, *l) {
                        Ok(c) => chunks.push(c),
                        Err(e) => last_err = Some(e),
                    }
                }
                let message = if chunks.is_empty() {
                    last_err.unwrap_or_else(|| text.empty_file.to_string())
                } else {
                    match actions::copy_path(&chunks.join("\n\n"), lang) {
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
            state.app.open_menu();
            paint(state)
        }
        // Normally intercepted above before row lookup.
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
        Action::StartDaemon => {
            state.start_daemon();
            paint(state)
        }
        // Normally intercepted above (`/stars`).
        Action::Stars => {
            state.app.clear_query();
            state.app.insert_str("star:");
            changed(state)
        }
        // Normally intercepted above (`/theme`).
        Action::Theme => {
            let names = all_theme_names(state, true);
            open_theme_palette(state, names, false);
            paint(state)
        }
        Action::CasTheme => {
            let names = all_cas_theme_names(state);
            open_cas_theme_palette(state, names, false);
            paint(state)
        }
        Action::CasSyntax => {
            let names = matching_cas_syntax_names("");
            open_cas_syntax_palette(state, names, false);
            paint(state)
        }
        Action::Icons => {
            let names = all_icon_style_names();
            open_icons_palette(state, names, false);
            paint(state)
        }
        Action::CasSkinExport => cas_skin_export_interactive(state),
        Action::CasSkinImport => open_cas_skin_palette(state),
        Action::CasSkinRemove => open_cas_skin_remove_palette(state),
        Action::CasLatex => {
            if let Some(sheet) = active_calc_sheet(state) {
                let latex = rgy_launcher::sheet_to_latex(&sheet);
                let msg = match actions::copy_path(&latex, state.lang) {
                    Ok(()) => rgy_launcher::text::cas_latex_copied_notice(state.lang).to_string(),
                    Err(e) => e,
                };
                state.note = Some(msg.clone());
                state.app.set_warnings(vec![msg]);
            }
            paint(state)
        }
        Action::CasSyntaxTokens => open_cas_tokens_palette(state),
        Action::CasIconSlots => open_icon_slots_palette(state),
        Action::CasSave => cas_save_interactive(state),
        Action::CasLoad => cas_load_interactive(state),
        Action::CasPlotExport => cas_plot_export(state, None),
        Action::CasPlotCopy => cas_plot_copy(state, false),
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
        | Action::ExportTab
        | Action::ImportTab
        | Action::ExportAllTabs
        | Action::TabProfile
        | Action::ProjectTabs
        | Action::CopyTab
        | Action::PasteTab
        | Action::ToggleMode
        | Action::ToggleSplit
        | Action::ToggleKeepOpen
        | Action::NewTab
        | Action::EditTab
        | Action::DuplicateTab
        | Action::ReopenTab
        | Action::PinTab
        | Action::CloseOtherTabs
        | Action::Doctor
        | Action::Adapters
        | Action::CalcCopy => paint(state),
    }
}

/// Deduplicate status messages so polling doesn't flood stderr.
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

/// Drain and apply waiting worker replies on the UI thread; returns `true` if view changed.
fn apply_reply(state: &mut State) -> bool {
    // Drain all queued replies so progress notices don't delay a ready answer by a tick.
    let mut applied = false;
    while let Some(reply) = state.source.take() {
        applied |= apply_one(state, reply);
    }
    applied
}

fn apply_one(state: &mut State, reply: Reply) -> bool {
    match reply {
        Reply::Progress(phase) => {
            // Ignore progress notices when idle. Generation isn't checked because the local scan is real work even after new keystrokes; the final reply is filtered.
            if !state.in_flight {
                return false;
            }
            state.index_phase = match phase {
                Phase::Searching => None,
                other => Some(other),
            };
        }
        Reply::Partial { generation, answer } => {
            if generation != state.generation || !state.in_flight {
                return false;
            }
            // Show first-phase rows while keeping `in_flight` true (`Answer::partial` suppresses counts).
            apply(state, answer);
        }
        Reply::Who {
            messages,
            mut status,
        } => {
            state.in_flight = false;
            state.index_phase = None;
            // Take fresh machine facts without resurrecting cleared answer status.
            keep_the_answer(&mut status, &state.status);
            state.status = status;
            if state.status.connected {
                state.retry = 0;
                if state.daemon_note {
                    state.note = None;
                    state.daemon_note = false;
                }
            }
            // Emit changed messages once via the single non-blocking `Stderr` writer.
            if let Some(lines) = said_once(&mut state.said, &messages) {
                Stderr::get().say(lines);
            }
            if !messages.is_empty() {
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
                return false;
            }
            state.status = status;
            // Ignore 0 us (unmeasured fallback) so it doesn't skew latency stats.
            if state.status.took_us > 0 {
                state.meter.record(u128::from(state.status.took_us));
            }
            apply(state, answer);
            state.waiting = Waiting::Idle;
        }
        Reply::PreviewCount { token, count } => {
            if token != state.tab_preview_token {
                return false;
            }
            state.tab_preview_count = Some((token, count));
            if state.app.mode() == Mode::NewTab {
                state.app.new_tab_mut().set_preview_count(Some(count));
            }
        }
    }
    true
}

/// Advance queued search, daemon probe, and absence-backoff retry timers.
fn tick(state: &mut State) -> Control {
    if state.in_flight {
        return Control::None;
    }
    if state.waiting != Waiting::Idle {
        return match ask_the_question(state) {
            Some(gone) => gone,
            None => paint(state),
        };
    }
    // User queries take priority over `Request::Who`.
    if state.ask_daemon {
        state.ask_daemon = false;
        if !state.source.ask_who() {
            return worker_gone(state);
        }
        state.in_flight = true;
        return paint(state);
    }
    // Back off absent-daemon probes to once per second (measured 2026-11-04:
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

/// Ticks between retries while daemon is absent (8 * 120 ms ≈ 1 s).
const RETRY_TICKS: u64 = 8;

/// Dispatch the composed query to the worker (caller ensures `!in_flight`).
fn ask_the_question(state: &mut State) -> Option<Control> {
    let generation = state.generation;
    // Send pre-composed query; the worker must not re-split it.
    let composed = state.app.composed();
    // Empty composed query shows MRU files through `apply` instead of querying the daemon.
    if composed.is_empty() {
        apply_empty_view(state);
        return None;
    }
    if let Some((archive, member_filter)) =
        rgy_launcher::query::split_archive_query(state.app.query().text())
    {
        let needle = member_filter.to_ascii_lowercase();
        let mut answer = Answer::empty();
        match rgy_search_ui::preview::list_archive_members(archive) {
            Ok(members) => {
                for (name, bytes) in members {
                    if !needle.is_empty() && !name.to_ascii_lowercase().contains(&needle) {
                        continue;
                    }
                    answer.paths.push(format!("{archive}!/{name}"));
                    answer.contexts.push(format!("{bytes} B"));
                    answer.folders.push(false);
                    if answer.paths.len() >= result_limit(state) {
                        break;
                    }
                }
                let count = answer.paths.len();
                state.rows_query = Some(state.app.query().text().to_string());
                apply(state, answer);
                state.status.matches = count;
                state.status.layer = Some(Layer::Names);
                state.status.backend = None;
                state.status.tv = false;
                state.answer_partial = false;
            }
            Err(err) => {
                state.app.set_warnings(vec![err]);
            }
        }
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
            .take(result_limit(state))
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
    let stars = state.stars.paths().to_vec();
    if !state
        .source
        .ask_composed(&composed, result_limit(state), generation, stars)
    {
        return Some(worker_gone(state));
    }
    state.in_flight = true;
    None
}

/// Clear waiting state and show `worker_died` when the worker channel is closed.
fn worker_gone(state: &mut State) -> Control {
    state.in_flight = false;
    state.index_phase = None;
    state.waiting = Waiting::Idle;
    state.note = Some(Text::for_lang(state.lang).worker_died.to_string());
    paint(state)
}

fn apply(state: &mut State, answer: Answer) {
    // Nudge recently opened files slightly upward within daemon relevance order.
    let answer = state.history.reorder(answer, mru::now());
    let mut answer = state.stars.reorder(answer);
    let star_set = state.stars.as_set();
    let src_paths = std::mem::take(&mut answer.paths);
    let mut src_spans = std::mem::take(&mut answer.spans);
    let mut src_contexts = std::mem::take(&mut answer.contexts);
    let src_lines = std::mem::take(&mut answer.lines);
    let src_folders = std::mem::take(&mut answer.folders);
    let src_clouds = std::mem::take(&mut answer.clouds);
    let rows: Vec<Row> = src_paths
        .into_iter()
        .enumerate()
        .map(|(i, path)| {
            let starred = star_set.contains(path.as_str());
            let mut row = Row::new(path, 0);
            if let Some(span) = src_spans.get_mut(i) {
                row.span = std::mem::take(span);
            }
            row.is_folder = src_folders.get(i).copied().unwrap_or(false);
            row.is_cloud = src_clouds.get(i).copied().unwrap_or(false);
            row.starred = starred;
            if let Some(context) = src_contexts.get_mut(i)
                && !context.is_empty()
            {
                row = row.with_context(std::mem::take(context));
                row = row.with_line(src_lines.get(i).copied().unwrap_or(0));
            }
            row
        })
        .collect();
    // Compare against the composed query (includes tab filters) and update match count before replacing the list so the footer and rows stay consistent.
    let question = state.app.composed().as_text();
    state.status.matches = rows.len();
    state.answer_partial = answer.partial;
    state.ahead_cache.clear();
    // Preserve selection by file path when refining results for the same query.
    if state.rows_query.as_deref() == Some(question.as_str()) {
        state.app.refine_results(rows);
    } else {
        state.app.set_results(rows);
    }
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

fn is_calc_exclusive(state: &State) -> bool {
    if !state.settings.calc_enabled {
        return false;
    }
    let text = state.app.query().text();
    text.trim_start().starts_with('=')
        || (text.contains('\n') && active_calc_sheet(state).is_some())
}

fn is_calc_split_active(state: &State) -> bool {
    active_calc_sheet(state).is_some()
        && !is_calc_exclusive(state)
        && !state.app.results().is_empty()
        && state.app.mode() == Mode::Typing
        && state.app.layout().width >= 480
}

fn is_split_active(state: &State) -> bool {
    state.settings.preview_layout == PreviewLayout::Split
        && state.app.preview().is_some()
        && !state.app.results().is_empty()
        && state.app.mode() == Mode::Typing
        && state.app.layout().width >= 560
}

fn calc_sheet_has_footer(state: &State, sheet: &rgy_launcher::CalcSheet) -> bool {
    if !sheet.summary.is_empty() {
        return true;
    }
    if !state.calc_results_focused
        && rgy_launcher::cas_signature_hint(state.app.query().text(), state.app.query().caret())
            .is_some()
    {
        return true;
    }
    let (text, caret) = if state.calc_results_focused {
        (
            state.calc_results_box.text(),
            state.calc_results_box.caret(),
        )
    } else {
        (state.app.query().text(), state.app.query().caret())
    };
    let q_lines = rgy_launcher::query::split_lines(text);
    let (active_line, _) = rgy_launcher::query::caret_line_col(&q_lines, caret);
    sheet
        .diagnostics
        .get(active_line)
        .and_then(|d| d.as_deref())
        .is_some_and(|s| !s.is_empty())
}

/// Geometry adjusted for inline calculator banners and side-by-side split previews.
fn paint_layout(state: &State) -> rgy_launcher::Layout {
    let mut layout = state.app.layout();
    if is_calc_split_active(state) && layout.panel == 0 {
        layout.preview = 0;
        layout.rows = layout.rows.max(6);
        if let Some(sheet) = active_calc_sheet(state)
            && sheet.plot.is_some()
        {
            let has_footer = calc_sheet_has_footer(state, &sheet);
            let footer_h = if has_footer {
                layout.preview_line_height + 6
            } else {
                6
            };
            let base_body_h = (layout.rows * layout.row_height)
                .saturating_sub(layout.preview_header_height.saturating_add(footer_h));
            layout.plot_extra = rgy_launcher::layout::calc_plot_delta_height(
                base_body_h,
                true,
                state.calc_plot_expanded,
                state.calc_plot_height,
            )
            .max(0);
        }
    } else if let Some(sheet) = active_calc_sheet(state)
        && layout.panel == 0
    {
        let base = (sheet.lines.len() as u32 + 2).clamp(6, 16);
        if sheet.plot.is_some() {
            layout.preview = base.max(11);
            let has_footer = calc_sheet_has_footer(state, &sheet);
            let footer_h = if has_footer {
                layout.preview_line_height + 6
            } else {
                6
            };
            let base_body_h = layout
                .preview_height()
                .saturating_sub(layout.preview_header_height.saturating_add(footer_h));
            layout.plot_extra = rgy_launcher::layout::calc_plot_delta_height(
                base_body_h,
                true,
                state.calc_plot_expanded,
                state.calc_plot_height,
            );
        } else {
            layout.preview = base;
        }
    } else if active_calc(state).is_some()
        && state.app.results().is_empty()
        && layout.panel == 0
        && layout.preview == 0
        && layout.rows == 0
    {
        layout.rows = 1;
    }
    if is_split_active(state) && active_calc_sheet(state).is_none() {
        layout.preview = 0;
        layout.rows = layout.rows.max(8);
    }
    layout
}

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
            Some(PaletteKind::Language | PaletteKind::VisionColor(_) | PaletteKind::Hotkey)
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
    let calc_started = std::time::Instant::now();
    let calc_sheet = active_calc_sheet(state);
    let calc_took_us = calc_sheet
        .as_ref()
        .map(|_| calc_started.elapsed().as_micros().max(1) as u64);
    let calc_pane = calc_sheet.map(|sheet| {
        let (text, caret) = if state.calc_results_focused {
            (
                state.calc_results_box.text(),
                state.calc_results_box.caret(),
            )
        } else {
            (state.app.query().text(), state.app.query().caret())
        };
        let q_lines = rgy_launcher::query::split_lines(text);
        let (active_line, _) = rgy_launcher::query::caret_line_col(&q_lines, caret);
        let mut footer = sheet.summary;
        if let Some(diag) = sheet
            .diagnostics
            .get(active_line)
            .and_then(|d| d.as_deref())
        {
            if footer.is_empty() {
                footer = format!("⚠ {diag}");
            } else {
                footer = format!("⚠ {diag} · {footer}");
            }
        }
        let cas_theme = resolve_cas_theme(state, resolved_theme);
        let signature_hint = if !state.calc_results_focused {
            rgy_launcher::cas_signature_hint(state.app.query().text(), state.app.query().caret())
                .map(str::to_string)
        } else {
            None
        };
        let draft_dirty = state.cas_draft_path.is_some()
            && state
                .app
                .query()
                .text()
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                != state.cas_saved_text;
        // The GPU's picture is asked for in the size the picture last painted.
        let (plot_gpu_frame, plot_backend) = match (
            state.settings.calc_plot_gpu,
            sheet.plot.as_ref(),
            state.calc_plot_size,
        ) {
            (true, Some(plot), Some(canvas)) => crate::plot_gpu::render_if_enabled(
                true,
                plot,
                state.calc_plot_view,
                plot_palette_of(&cas_theme),
                canvas.width,
                canvas.height,
                canvas.stroke_scale(),
                None,
            ),
            _ => (None, None),
        };
        rgy_launcher::CalcPaneView {
            lines: sheet.lines,
            results_box: state.calc_results_box.clone(),
            results_focused: state.calc_results_focused,
            scroll: state.calc_scroll,
            active_line,
            footer,
            theme: Some(cas_theme),
            syntax: Some(state.settings.resolve_cas_syntax_colors(cas_theme)),
            draft_name: state
                .cas_draft_path
                .as_deref()
                .map(crate::cas_drafts::display_name),
            draft_dirty,
            diagnostics: sheet.diagnostics,
            signature_hint,
            plot: sheet.plot.clone(),
            plot_expanded: state.calc_plot_expanded,
            plot_height: state.calc_plot_height,
            plot_view: state.calc_plot_view,
            plot_gpu_frame,
            plot_backend,
            plot_focused: state.calc_plot_focused && sheet.plot.is_some(),
            skin: {
                let mut skin = state.cas_skin_visual.clone().unwrap_or_default();
                let f = state.settings.cas_font.trim();
                if !f.is_empty()
                    && !f.eq_ignore_ascii_case("auto")
                    && !f.eq_ignore_ascii_case(rgy_launcher::Theme::INHERIT)
                {
                    skin.font_family = Some(f.to_string());
                }
                if state.settings.cas_font_size > 0 {
                    skin.font_size = Some(state.settings.cas_font_size);
                }
                if state.cas_skin_visual.is_some()
                    || skin.font_family.is_some()
                    || skin.font_size.is_some()
                {
                    Some(skin)
                } else {
                    None
                }
            },
        }
    });
    let mode_badge = {
        let badge = if calc_pane.is_some() {
            Some("CAS")
        } else {
            let mode = SearchMode::of_query(app.query().text());
            (mode != SearchMode::Names).then(|| mode.badge())
        };
        match (state.settings.keep_open, badge) {
            (true, Some(label)) => Some(format!("PIN · {label}")),
            (true, None) => Some(String::from("PIN")),
            (false, Some(label)) => Some(label.to_string()),
            (false, None) => None,
        }
    };
    let mut latency = state.meter.view(SPARK_COLUMNS);
    if let Some(us) = calc_took_us {
        latency.last_us = Some(us);
    }
    View {
        tabs: app
            .tabs()
            .all()
            .iter()
            .enumerate()
            .map(|(i, tab)| tab.display_label_with_count(app.tab_result_count(i)))
            .collect(),
        tab_accents: app.tabs().all().iter().map(|tab| tab.accent).collect(),
        active_tab: app.tabs().active(),
        plus: state.settings.plus,
        query: if modal_picker_filter {
            state.palette_filter.clone()
        } else {
            app.query().text().to_string()
        },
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
            Some(PaletteKind::Hotkey) if modal_picker_filter => {
                format!(
                    "{} — filter or type custom (e.g. ctrl+alt+k)",
                    text.settings_hotkey
                )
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
        latency,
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
        new_tab: if app.mode() == Mode::NewTab {
            app.new_tab().rows(state.lang)
        } else {
            Vec::new()
        },
        new_tab_selected: app.new_tab().selected_row(),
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
        theme: resolved_theme,
        alpha: if state.settings.adaptive_backdrop == AdaptiveMode::Auto
            && let Some(ref analysis) = state.last_backdrop
        {
            u32::from(analysis.suggested_alpha).max(state.settings.overlay.alpha)
        } else {
            state.settings.overlay.alpha
        },
        anchor: (state.settings.overlay.x, state.settings.overlay.y),
        // Carry layout width so paint doesn't fall back to default 600.
        width: app.layout().width,
        zoom: rgy_launcher::Zoom::new(state.settings.overlay.zoom),
        preview_split: is_split_active(state),
        preview_query: {
            let trimmed = app.query().text().trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        },
        mode_badge,
        meta_line: meta_line_for_row(state),
        calc_banner: active_calc(state).map(|calc| (calc.copy_value, calc.detail)),
        calc_pane,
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
        icons: state.resolved_icons.clone(),
    }
}

fn paint(state: &State) -> Control {
    let layout = paint_layout(state);
    Control::Paint(view(state), layout.width as i32, layout.height() as i32)
}

/// Show and resize the window so the backend tick timer starts running.
fn show(state: &State) -> Control {
    let layout = paint_layout(state);
    Control::Show(view(state), layout.width as i32, layout.height() as i32)
}

/// Build the status line below the input field.
fn status_line(state: &State) -> String {
    let status = &state.status;
    let words = Text::for_lang(state.lang);
    let mut parts: Vec<String> = Vec::new();
    if state.app.mode() == Mode::Help {
        parts.push(words.help_has_the_keyboard.to_string());
    }
    if state.app.mode() == Mode::Menu {
        parts.push(words.menu_has_the_keyboard.to_string());
    }
    if state.app.mode() == Mode::NewTab {
        if let Some(warn) = state.app.new_tab().filter_warning(state.lang) {
            parts.push(format!("⚠ {warn}"));
        }
        let hint = if state.app.new_tab().editing_index().is_some() {
            words.edit_tab_hint
        } else {
            words.new_tab_hint
        };
        parts.push(hint.to_string());
        if let Some(count) = state.app.new_tab().preview_count() {
            parts.push(rgy_launcher::text::tabfilter_live_preview_count(
                state.lang, count,
            ));
        }
        let badges = state.app.new_tab().meta_badges();
        if !badges.is_empty() {
            parts.push(badges);
        }
    }
    if state.app.mode() == Mode::Palette {
        if matches!(
            state.palette_kind,
            Some(PaletteKind::TabImportConflict | PaletteKind::TabUriConfirm)
        ) && let Some((tok, count)) = state.tab_preview_count
            && tok == state.tab_preview_token
        {
            parts.push(rgy_launcher::text::tabfilter_live_preview_count(
                state.lang, count,
            ));
        }
        parts.push(words.palette_has_the_keyboard.to_string());
    }
    // Prefer active local-index phase over generic "searching…" while in flight.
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
        parts.push(words.searching.to_string());
    }
    // Local index build/load time (distinct from query latency badge).
    if let Some(label) = status.local.as_ref().and_then(|l| l.took_label.as_ref()) {
        parts.push(label.clone());
    }
    if status.daemon_missing() {
        if state.first_index {
            // Omit `/daemon` hint during first-run indexing.
            parts.push(words.daemon_first_index.to_string());
        } else {
            parts.push(format!(
                "{} · {}",
                rgy_launcher::text::no_daemon(state.lang),
                words.daemon_hint
            ));
        }
    }
    // Only show match counts once an answer exists (`rows_query.is_some()`), avoiding "0 results" on first open (measured 2026-11-04).
    if state.rows_query.is_some() {
        let question = state.rows_query.as_deref().unwrap_or("");
        // Shared sentence builder with the TUI footer (X1).
        let mut count = rgy_launcher::answer_count_sentence(
            status.matches as u64,
            result_limit(state) as u64,
            state.answer_partial,
            question,
            state.lang,
        );
        if let Some(query) = &state.rows_query
            && *query != state.app.composed().as_text()
            && !state.app.results().is_empty()
        {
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
            if let Some(backend) = status.backend {
                parts.push(backend.label(state.lang).to_string());
            }
            if status.tv {
                parts.push(words.pack_store_mark.to_string());
            }
        }
    }
    if let Some(age) = index_age(state) {
        parts.push(format!(
            "{} {}",
            words.settings_index_info,
            crate::local::coarse(age)
        ));
    }
    if let Some(note) = &state.note {
        parts.push(note.clone());
    }
    for warning in state.app.warnings() {
        parts.push(warning.clone());
    }
    if parts.is_empty() && state.app.query().text().is_empty() {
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

    fn scratch(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("rgy-rgxy-{name}-{}", std::process::id()))
    }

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

    fn empty() -> State {
        let (mut state, _) = recording();
        state.status.asked = true;
        state.status.connected = false;
        state
    }

    /// Test `WindowSource` double that records submitted queries.
    struct Recording {
        asked: Rc<RefCell<Vec<String>>>,
        stars_asked: Rc<RefCell<Vec<Vec<String>>>>,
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

    fn recording() -> (State, Rc<RefCell<Vec<String>>>) {
        recording_timed(0)
    }

    fn recording_timed(us: u64) -> (State, Rc<RefCell<Vec<String>>>) {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let stars_asked = Rc::new(RefCell::new(Vec::new()));
        let took = Rc::new(Cell::new(us));
        let (note_tx, notes): (Sender<String>, Receiver<String>) = channel();
        let (preview_tx, previews): (Sender<PreviewReply>, Receiver<PreviewReply>) = channel();
        let (daemon_said_tx, daemon_said): (Sender<String>, Receiver<String>) = channel();
        let (applied_tx, applied): (Sender<Applied>, Receiver<Applied>) = channel();
        let (settled_tx, settled): (Sender<Settled>, Receiver<Settled>) = channel();
        let (_service_tx, service_said): (Sender<bool>, Receiver<bool>) = channel();
        let state = State {
            app: App::new(),
            settings: rgy_launcher::settings::Settings::default(),
            held: rgy_launcher::Overrides::default(),
            arm: None,
            hwnd: core::ptr::null_mut(),
            rows_fit: 12,
            // Work area for 12 rows.
            room: rgy_launcher::Layout::default().height() + 12 * 34,
            capturing: None,
            capturing_hotkey: false,
            preview_tab: rgy_launcher::PreviewTab::Content,
            calc_results_box: rgy_launcher::Query::new(),
            calc_results_focused: false,
            calc_plot_focused: false,
            calc_scroll: 0,
            calc_plot_expanded: false,
            calc_plot_height: 0,
            calc_plot_view: rgy_launcher::PlotViewState::default(),
            calc_plot_kind: None,
            calc_plot_size: None,
            calc_prelude: String::new(),
            cas_draft_path: None,
            cas_saved_text: String::new(),
            pending_tab_import: None,
            pending_tab_imports: std::collections::VecDeque::new(),
            pending_tab_batch: Vec::new(),
            pending_uri_import: None,
            tabfilter_entries: Vec::new(),
            tab_profile_entries: Vec::new(),
            project_tab_entries: Vec::new(),
            tab_preview_token: 0,
            last_preview_filters: String::new(),
            tab_preview_count: None,
            cas_last_sheet_text: String::new(),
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
            confirm_clean_cache: false,
            confirm_defaults: false,
            confirm_import: false,
            palette_kind: None,
            palette_touched: false,
            theme_preview_origin: None,
            cas_theme_preview_origin: None,
            cas_font_preview_origin: None,
            system_fonts: None,
            cas_syntax_preview_origin: None,
            cas_token_preview_origin: None,
            cas_skin_preview_origin: None,
            cas_skin_visual: None,
            currencies: None,
            icons_preview_origin: None,
            resolved_icons: rgy_launcher::ResolvedIcons::default(),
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
            // Keep tests isolated from the user's real index.
            index_blob: None,
            index_service_blob: None,
            index_deleter: Arc::new(|| Ok(crate::index_info::Deleted::Nothing)),
            cache_cleaner: Arc::new(|| Ok(crate::index_info::OrphanReport::default())),
            orphan_caches: (0, 0),
            index_syncer: Arc::new(|| Err("a test does not rebuild the index".to_string())),
            index_built: None,
            exporter: Arc::new(|_, _| Err(String::from("a test does not export a bundle"))),
            importer: Arc::new(|| Err(String::from("a test does not import a bundle"))),
            applied,
            applied_tx,
            settled,
            settled_tx,
            writes: &WRITES,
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

    fn recording_with(text: &str) -> (State, Rc<RefCell<Vec<String>>>) {
        let (mut state, asked) = recording();
        let text = text.to_string();
        state.clipboard = Box::new(move || actions::Clipboard::Text(text.clone()));
        (state, asked)
    }

    /// Wait for a background note by deadline (exceeds store's 2 s lock wait so busy runners don't flake like fixed retry counts).
    fn hold_the_pool(pool: &'static rgx::BoundedPool) -> std::sync::mpsc::Sender<()> {
        let (release, released) = std::sync::mpsc::channel::<()>();
        let (took, taken) = std::sync::mpsc::channel::<()>();
        pool.submit(Box::new(move || {
            let _ = took.send(());
            let _ = released.recv();
        }));
        taken
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the worker took the job that holds it");
        release
    }

    /// Waits for `count` jobs the window gave the write pool, and applies what each of them changed.
    fn let_it_settle(state: &mut State, count: usize) {
        for _ in 0..count {
            let apply = state
                .settled
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("the job on the write pool finished");
            apply(state);
        }
    }

    fn wait_for_note(state: &mut State) -> Option<String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            take_notes(state);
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

    fn note_none(state: &mut State) {
        state.note = None;
        while state.notes.try_recv().is_ok() {}
    }

    /// Test worker that delays each search reply by `delay`.
    struct SlowWorker {
        delay: std::time::Duration,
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
                Request::Session(_) | Request::PreviewCount { .. } => None,
            }
        }
    }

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

    /// Hold the store lock the same way another writer does on this platform.
    #[cfg(windows)]
    fn hold(path: &std::path::Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(path)
            .expect("the lock is held")
    }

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
        let mut state = empty();
        let control = handle(&mut state, Event::Toggle);
        assert!(
            matches!(control, Control::Show(..)),
            "the window goes up: {control:?}"
        );
    }

    /// `Event::Show` raises the window without toggling it back down.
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
        let mut state = empty();
        state.app.insert('i');
        let control = handle(&mut state, Event::Toggle);
        assert!(
            matches!(control, Control::Show(..)),
            "the window goes up: {control:?}"
        );
        assert_eq!(state.waiting, Waiting::Answer, "the answer is on its way");
    }

    #[test]
    fn the_answer_arrives_into_the_window_that_is_already_up() {
        let mut state = empty();
        state.app.insert('i');
        let _ = handle(&mut state, Event::Toggle);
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
        let mut state = empty();
        let control = handle(&mut state, Event::Toggle);
        assert!(matches!(control, Control::Show(..)), "{control:?}");
        assert_eq!(state.waiting, Waiting::Idle, "there is no question");
    }

    #[test]
    fn the_line_says_the_launcher_is_looking() {
        let mut state = empty();
        state.app.insert('i');
        let _ = handle(&mut state, Event::Toggle);
        let line = status_line(&state);
        assert!(line.contains("searching"), "{line}");
    }

    /// `Event::Settings` raises the window with the settings panel open.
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
        let state = empty();
        let line = status_line(&state);
        assert!(line.contains("no connection"), "{line}");
    }

    /// Don't show "0 results" before any query has been answered.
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

        state.rows_query = Some("zebra".to_string());
        state.status.matches = 0;
        state.status.layer = Some(Layer::Names);
        let line = status_line(&state);
        assert!(line.contains("no results for “zebra”"), "{line}");
    }

    /// Empty field shows the command/filter hint until the user types.
    #[test]
    fn an_empty_field_says_what_it_takes() {
        let mut state = empty();
        state.status.asked = false;
        state.status.connected = true;
        let line = status_line(&state);
        assert!(line.contains("/ for commands"), "{line:?}");
        assert!(!line.contains("results"), "{line:?}");
        state.lang = Lang::Portuguese;
        assert!(
            status_line(&state).contains("/ para comandos"),
            "in the user's language"
        );
        state.lang = Lang::English;
        state.app.insert('a');
        state.waiting = Waiting::Answer;
        assert!(!status_line(&state).contains("/ for commands"));
    }

    /// Zero-result replies name the query in both languages.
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

    /// Tab completes a trailing filter word.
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

    /// Tab leaves non-prefixes and finished filter words unchanged.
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

    /// Caret movement shortcuts don't trigger a search.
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
        let _ = on_key(&mut state, Key::CtrlShiftLeft);
        assert_eq!(state.app.query().selected(), Some("gamma"));
        let _ = on_key(&mut state, Key::CtrlShiftLeft);
        assert_eq!(state.app.query().selected(), Some("beta gamma"));
        let _ = on_key(&mut state, Key::CtrlShiftRight);
        assert_eq!(state.app.query().selected(), Some(" gamma"));

        let gen_before = state.generation;
        let _ = on_key(&mut state, Key::CtrlX);
        assert_eq!(state.app.query().text(), "alpha beta");
        assert!(state.generation > gen_before);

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

        let _ = on_mouse(&mut state, Mouse::FieldDoubleClick { index: 2 });
        assert_eq!(state.app.query().selected(), Some("alpha"));
        let _ = on_mouse(&mut state, Mouse::FieldTripleClick);
        assert_eq!(state.app.query().selected(), Some("alpha beta"));
    }

    /// Preserve selection by file path when refining the same query; reset on new query.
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

        apply(&mut state, answer(&["C:/a/three.toml", "C:/a/one.toml"]));
        assert_eq!(
            state.app.current().map(|row| row.path.as_str()),
            Some("C:/a/three.toml"),
            "the selection followed the file"
        );
        assert_eq!(state.app.results().selected(), Some(0));

        apply(&mut state, answer(&["C:/a/four.toml", "C:/a/five.toml"]));
        assert_eq!(
            state.app.current().map(|row| row.path.as_str()),
            Some("C:/a/four.toml")
        );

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

    /// Truncated results report that more matches exist.
    #[test]
    fn the_status_line_says_the_answer_is_not_whole() {
        let mut state = empty();
        state.status.connected = true;
        state.status.warnings = vec!["the answer stops at the limit".to_string()];
        apply(&mut state, answer_with("C:/a.txt"));
        let line = status_line(&state);
        assert!(line.contains("the answer stops at the limit"), "{line}");
    }

    #[test]
    fn a_command_with_nothing_to_act_on_says_so() {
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

        let control = run_action(&mut state, Action::OpenTerminal);
        assert_eq!(control, Control::Hide);
        assert_eq!(opened.borrow().as_slice(), ["C:/work/docs/report.txt"]);

        state.app.show();
        let _ = run_action(&mut state, Action::CopyName);
        let _ = run_action(&mut state, Action::CopyFolder);
        assert!(state.app.is_visible());
    }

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

    /// `Ctrl+V` dispatches the query immediately.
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
        let _ = handle(&mut state, Event::Tick);
        assert_eq!(asked.borrow().len(), 1, "the clock did not ask it again");
    }

    /// Name queries dispatch on keystroke instead of waiting for the 120 ms tick (daemon ~20 us on 19.6M index, 2026-11-27).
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
        let _ = handle(&mut state, Event::Tick);
        assert_eq!(asked.borrow().len(), 1, "the clock asked nothing more");
    }

    /// Content queries (`grep:`) wait for the 120 ms tick so typing bursts run once.
    #[test]
    fn a_content_question_waits_for_the_clock() {
        let (mut state, asked) = recording();
        for c in "grep:x".chars() {
            let _ = on_key(&mut state, Key::Char(c));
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

    /// Tab completes a command word without querying the daemon.
    #[test]
    fn tab_completes_a_command_word() {
        for (typed, whole) in [
            (">set", ">settings"),
            (">o", ">open"),
            (">f", ">folder"),
            (">pre", ">preview"),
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

    #[test]
    fn tab_leaves_alone_what_it_cannot_complete() {
        for typed in [">x", ">", ">copy ", ">settings "] {
            let (mut state, _) = recording();
            for c in typed.chars() {
                let _ = on_key(&mut state, Key::Char(c));
            }
            let _ = on_key(&mut state, Key::Tab);
            assert_eq!(state.app.query().text(), typed, "{typed} is left as it was");
        }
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

    /// Keys that don't edit the query don't trigger a daemon request.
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

    /// Reject search growth while the daemon is absent.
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

        let (mut state, _) = recording();
        state.status.asked = true;
        state.status.connected = true;
        let _ = on_key(&mut state, Key::Char('r'));
        assert_eq!(state.app.query().text(), "r", "the character landed");

        let (mut state, _) = recording();
        let _ = on_key(&mut state, Key::Char('r'));
        assert_eq!(
            state.app.query().text(),
            "r",
            "the character landed: nobody has said the daemon is gone"
        );
    }

    /// Absent-daemon probes back off to ~1/s (8 ticks; measured 2026-11-04: 4.3% -> 0.26% CPU).
    #[test]
    fn the_launcher_waits_between_tries_at_a_daemon_that_is_away() {
        let (mut state, _) = recording();
        state.status.asked = true;
        state.status.connected = false;

        for _ in 0..7 {
            let control = tick(&mut state);
            assert!(
                matches!(control, Control::None),
                "the launcher did not try again yet"
            );
        }
        let control = tick(&mut state);
        assert!(
            matches!(control, Control::Paint(..)),
            "the eighth clock tries the daemon again"
        );
        assert!(state.in_flight, "the question is on its way");

        state.in_flight = false;
        state.status.connected = true;
        state.retry = 0;
        assert_eq!(state.retry, 0, "a launcher with a daemon is not retrying");
    }

    /// Erase keys and command lines still work while the daemon is absent.
    #[test]
    fn the_command_line_types_while_the_daemon_is_away() {
        let (mut state, _) = recording();
        state.status.asked = true;
        state.status.connected = false;

        let _ = on_key(&mut state, Key::Char('>'));
        assert_eq!(state.app.query().text(), ">", "the command prefix landed");
        for c in "settings".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(state.app.query().text(), ">settings", "the word landed");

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

        let _ = on_key(&mut state, Key::CtrlV);
        assert_eq!(
            state.app.query().text(),
            "",
            "the clipboard did not land: the daemon is not there"
        );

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

    #[test]
    fn the_answer_feeds_the_meter() {
        let (mut state, _) = recording_timed(8_100);
        let _ = on_key(&mut state, Key::Char('r'));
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

    /// Ignore 0 us replies (unmeasured fallback) in the latency meter.
    #[test]
    fn an_answer_with_no_time_is_not_a_measurement() {
        let (mut state, _) = recording_timed(0);
        let _ = on_key(&mut state, Key::Char('r'));
        let _ = handle(&mut state, Event::Tick);
        let _ = handle(&mut state, Event::Tick);
        assert!(view(&state).latency.is_empty());
    }

    /// Test `WindowSource` serving manually queued replies.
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

    type Script = (State, Queue, Rc<RefCell<Vec<u64>>>, Rc<Cell<u32>>);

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

    /// Index build progress replaces "searching…" without entering the latency meter.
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

        queue.borrow_mut().push(Reply::Progress(Phase::Searching));
        let _ = handle(&mut state, Event::Resize);
        assert_eq!(state.index_phase, None);
        assert!(state.in_flight, "the query is still running");
        let line = status_line(&state);
        assert!(line.contains("searching"), "{line}");
        assert!(!line.contains("local index"), "{line}");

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

    /// Ignore progress notices when nothing is in flight.
    #[test]
    fn a_progress_notice_with_no_question_in_flight_is_dropped() {
        let (mut state, queue, _, _) = scripted();
        queue.borrow_mut().push(Reply::Progress(Phase::Building));
        assert!(!apply_reply(&mut state), "nothing was applied");
        assert_eq!(state.index_phase, None);
        assert!(!status_line(&state).contains("local index"));

        let _ = on_key(&mut state, Key::Char('i'));
        let _ = handle(&mut state, Event::Tick);
        queue.borrow_mut().push(search_reply(state.generation, 500));
        let _ = handle(&mut state, Event::Resize);
        queue.borrow_mut().push(Reply::Progress(Phase::Building));
        let _ = handle(&mut state, Event::Resize);
        assert_eq!(state.index_phase, None);
        assert!(!status_line(&state).contains("local index"));
    }

    #[test]
    fn an_answer_with_no_notice_never_says_building() {
        let (mut state, _) = recording();
        let _ = on_key(&mut state, Key::Char('i'));
        let line = status_line(&state);
        assert!(line.contains("searching"), "{line}");
        assert!(!line.contains("local index"), "{line}");
        let _ = handle(&mut state, Event::Tick);
        assert!(!status_line(&state).contains("local index"));
    }

    /// Stale replies are dropped and clear the in-flight progress notice.
    #[test]
    fn a_stale_answer_clears_the_notice_and_the_new_question_is_asked() {
        let (mut state, queue, asked, _) = scripted();
        let _ = on_key(&mut state, Key::Char('i'));
        let _ = handle(&mut state, Event::Tick);
        let first = state.generation;
        queue.borrow_mut().push(Reply::Progress(Phase::Building));
        let _ = handle(&mut state, Event::Resize);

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

    /// Hide/show during a scan preserves the in-flight query and applies its reply.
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
        assert!(daemon.ask_composed(
            &rgy_launcher::tabs::compose("", "i"),
            rgy_launcher::DEFAULT_RESULTS_LIMIT as usize,
            1,
            Vec::new()
        ));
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

    /// Worker runs `start()` once before any request.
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

    /// Keystrokes send to the worker channel without blocking on slow replies.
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
        assert_eq!(
            state.app.query().caret(),
            1,
            "the caret is where the deletion happened"
        );
    }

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
        let _ = on_key(&mut state, Key::Backspace);
        assert_eq!(
            state.app.query().text(),
            "c",
            "the character before the caret went"
        );
        assert_eq!(state.app.query().caret(), 0, "the caret walked back");
    }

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
        state.app.move_end();
        let _ = on_key(&mut state, Key::CtrlDelete);
        assert_eq!(state.app.query().text(), "o two ");
    }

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

    /// Unreadable MRU file is logged and surfaced in the status line.
    #[test]
    fn a_memory_that_cannot_be_read_is_said_out_loud() {
        let dir = scratch("gui-memory");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let path = dir.join("usage.tsv");
        std::fs::create_dir_all(&path).expect("the store's path is taken");

        let (history, note) = memory(Some(&path), Lang::English);
        assert!(history.is_empty(), "there is no history to show");
        let note = note.expect("the memory that could not be read is said");
        assert!(note.contains("history"), "{note}");

        let mut state = empty();
        state.note = Some(note);
        let line = status_line(&state);
        assert!(line.contains("history"), "{line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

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

    #[test]
    fn the_note_about_the_machine_is_in_the_line() {
        let mut state = empty();
        state.note = Some("the global shortcut was not installed: no permission".to_string());
        let line = status_line(&state);
        assert!(line.contains("global shortcut"), "{line}");
    }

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

    #[test]
    fn an_empty_clipboard_says_so() {
        let mut state = empty();
        assert!(!paste(&mut state, actions::Clipboard::Text(String::new())));
        let line = status_line(&state);
        assert!(line.contains("nothing to paste"), "{line}");
    }

    #[test]
    fn the_line_is_quiet_when_there_is_something_to_act_on() {
        let mut state = empty();
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        let _ = run_action(&mut state, Action::Preview);
        let line = status_line(&state);
        assert!(!line.contains("no result"), "{line}");
    }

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

    /// Failed opens are not recorded in MRU history.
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

    /// Opening the parent folder does not record the result as used.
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

    fn having_used(mut state: State, queries: &[&str]) -> State {
        state
            .app
            .set_queries(rgy_launcher::Queries::load(queries.iter().copied()));
        state
    }

    /// `Ctrl+Up`/`Ctrl+Down` cycle query history, re-query, and restore the draft.
    #[test]
    fn ctrl_up_recalls_a_query_and_asks_it() {
        let (state, asked) = recording();
        let mut state = having_used(state, &["one", "two"]);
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
        key(&mut state, Key::CtrlDown);
        assert_eq!(state.app.query().text(), "inv");
        assert_eq!(asked.borrow().len(), before + 4);
    }

    #[test]
    fn ctrl_up_with_no_history_changes_nothing() {
        let (mut state, asked) = recording();
        let _ = on_key(&mut state, Key::CtrlUp);
        assert_eq!(state.app.query().text(), "");
        assert!(asked.borrow().is_empty(), "nothing was asked");
    }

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

    /// History stores `rows_query`, not command text like `/open`.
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

    #[test]
    fn ctrl_up_is_refused_while_the_daemon_is_away() {
        let mut state = empty();
        state = having_used(state, &["invoice"]);
        let _ = on_key(&mut state, Key::CtrlUp);
        assert_eq!(state.app.query().text(), "", "the field did not grow");
    }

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
        let _ = handle(&mut state, Event::Mouse(Mouse::Click { x: 300, y: 0 }));
        assert_eq!(
            state.app.current().map(|row| row.path.as_str()),
            Some("/a/file1.txt")
        );
    }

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
        let _ = handle(&mut state, Event::Show);
        let control = handle(
            &mut state,
            Event::Mouse(Mouse::DoubleClick { x: 300, y: 0 }),
        );
        assert!(matches!(control, Control::Paint(..)), "{control:?}");
        assert!(state.app.is_visible());
    }

    #[test]
    fn the_wheel_moves_the_selection() {
        let (mut state, asked) = recording();
        state.app.set_results(
            (0..30)
                .map(|i| Row::new(format!("/a/file{i}.txt"), 0))
                .collect(),
        );
        let _ = handle(&mut state, Event::Mouse(Mouse::Wheel(1)));
        assert_eq!(state.app.results().selected(), Some(1));
        state.settings.wheel_delta = 3;
        let _ = handle(&mut state, Event::Mouse(Mouse::Wheel(1)));
        assert_eq!(state.app.results().selected(), Some(4));
        state.settings.wheel_delta = 1;
        let _ = handle(&mut state, Event::Mouse(Mouse::Wheel(-2)));
        assert_eq!(
            state.app.results().selected(),
            Some(2),
            "two notches up move two rows"
        );
        let _ = handle(&mut state, Event::Mouse(Mouse::Wheel(-5)));
        assert_eq!(
            state.app.results().selected(),
            Some(0),
            "the top is the top"
        );
        assert!(asked.borrow().is_empty(), "the wheel asks nothing");
    }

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
        assert_eq!(
            shown.help.len(),
            rgy_launcher::help::row_count(&state.settings.bindings)
        );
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
        let control = handle(&mut state, Event::Key(Key::Esc));
        assert!(matches!(control, Control::Paint(..)), "{control:?}");
        assert_eq!(state.app.mode(), Mode::Typing);
        assert!(view(&state).help.is_empty(), "the panel is gone");
        assert_eq!(state.app.results().len(), 3);
        let _ = handle(&mut state, Event::Key(Key::F1));
        let _ = handle(&mut state, Event::Key(Key::F1));
        assert_eq!(state.app.mode(), Mode::Typing);
        assert!(asked.borrow().is_empty(), "none of it asks anything");
    }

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

    /// Help rows stay in sync with the model's binding list.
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
            rgy_launcher::help::PASTE_KEY,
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
        assert_eq!(
            portuguese.len(),
            rgy_launcher::help::row_count(&other.settings.bindings)
        );
    }

    /// Help rows reflect customized user bindings.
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

    /// `/daemon` runs asynchronously, reports progress, and clears its note on connect.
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

    #[test]
    fn the_line_with_no_daemon_names_the_command_that_starts_it() {
        let mut state = empty();
        let line = status_line(&state);
        assert!(line.contains("no connection to the daemon"), "{line}");
        assert!(line.contains("/daemon starts it"), "{line}");
        state.lang = Lang::Portuguese;
        let line = status_line(&state);
        assert!(line.contains("sem ligação ao daemon"), "{line}");
        assert!(line.contains("/daemon liga-o"), "{line}");
        state.lang = Lang::English;
        state.status.connected = true;
        assert!(
            !status_line(&state).contains("/daemon"),
            "a daemon that is there needs no way out"
        );
    }

    #[test]
    fn the_field_takes_a_press_and_a_drag() {
        let (mut state, _asked) = recording();
        for c in "invoice".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_mouse(
            &mut state,
            Mouse::Field {
                index: 2,
                extend: false,
            },
        );
        assert_eq!(state.app.query().caret(), 2);
        assert_eq!(state.app.query().selected(), None);

        let _ = on_mouse(&mut state, Mouse::FieldDrag { index: 5 });
        assert_eq!(state.app.query().selected(), Some("voi"));
        assert_eq!(view(&state).selection, Some((2, 5)));

        let _ = on_mouse(
            &mut state,
            Mouse::Field {
                index: 7,
                extend: true,
            },
        );
        assert_eq!(state.app.query().selected(), Some("voice"));
    }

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

        let _ = on_key(&mut state, Key::ShiftHome);
        assert_eq!(state.app.query().selected(), Some("invoice"));

        let _ = on_key(&mut state, Key::Left);
        assert_eq!(state.app.query().selected(), None);
        assert_eq!(view(&state).selection, None);
    }

    #[test]
    fn a_first_run_says_the_first_index_is_being_built() {
        let mut state = empty();
        state.first_index = true;
        let line = status_line(&state);
        assert!(line.contains("first index is being built"), "{line}");
        assert!(!line.contains("/daemon"), "no way out is named: {line}");
        state.lang = Lang::Portuguese;
        let line = status_line(&state);
        assert!(line.contains("primeiro índice"), "{line}");
        assert!(!line.contains("/daemon liga-o"), "{line}");
        state.lang = Lang::English;
        state.first_index = false;
        assert!(status_line(&state).contains("/daemon starts it"));
    }

    /// Async Windows service check updates `first_index` without blocking startup (2026-12-15 `reg.exe` hang).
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

        tx.send(false).expect("the channel is open");
        take_service_fact(&mut state);
        assert!(!state.first_index);

        state.stores_absent = false;
        tx.send(true).expect("the channel is open");
        take_service_fact(&mut state);
        assert!(!state.first_index);

        assert!(!take_service_fact(&mut state));
    }

    /// Legacy `>daemon` types and Tab-completes while the daemon is absent.
    #[test]
    fn the_daemon_command_is_typed_while_the_daemon_is_away() {
        let mut state = empty();
        for c in ">da".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Tab);
        assert_eq!(state.app.query().text(), ">daemon");
    }

    #[test]
    fn the_menu_key_with_nothing_to_act_on_says_so() {
        let mut state = empty();
        let _ = on_key(&mut state, Key::CtrlK);
        let line = status_line(&state);
        assert!(line.contains("no result"), "{line}");
        assert_ne!(state.app.mode(), Mode::Menu, "there is no menu to open");
    }

    /// `Request::Who` waits until the window is shown and ticks.
    #[test]
    fn the_daemon_is_asked_on_the_clock_and_not_before_the_window() {
        let (mut state, _) = recording();
        state.ask_daemon = true;
        assert!(!state.status.asked, "the daemon was not asked yet");

        let _ = handle(&mut state, Event::Toggle);
        assert!(
            !state.status.asked,
            "the window goes up before the daemon is asked"
        );

        let _ = handle(&mut state, Event::Tick);
        let _ = handle(&mut state, Event::Tick);
        assert!(
            state.status.asked,
            "the clock asks the daemon, and the clock only ticks while the
            window is up"
        );
    }

    /// Answer counts remain visible when the fallback answers without a daemon.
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
        apply(&mut state, answer_with("C:/a.txt"));
        state.status.matches = 3;
        let line = status_line(&state);
        assert!(line.contains("3 results"), "{line}");
        assert!(line.contains("no connection"), "the daemon is gone: {line}");
        assert!(line.contains("content"), "{line}");
        assert!(line.contains("rgx"), "{line}");
        // Latency lives in the meter badge, not duplicated in the status text.
        assert!(!line.contains("ms"), "{line}");
    }

    /// Status line shows the daemon pack-store marker (`TV`).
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

    /// Match count is captured from the applied answer (including empty-field MRU lists).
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

    /// Results hitting the configured limit state that more matches exist.
    #[test]
    fn an_answer_that_stopped_at_the_limit_says_there_are_more() {
        let (mut state, _) = recording();
        let limit = result_limit(&state);
        let mut answer = Answer::empty();
        for i in 0..limit {
            answer.paths.push(format!("C:/a/{i}.txt"));
            answer.spans.push(Vec::new());
            answer.folders.push(false);
        }
        state.rows_query = Some("main".to_string());
        apply(&mut state, answer);
        assert_eq!(state.status.matches, limit, "the limit is the count");
        let line = status_line(&state);
        assert!(
            line.contains(&format!("{limit} shown · there are more")),
            "{line}"
        );
        assert!(
            !line.contains(&format!("{limit} results")),
            "the whole was not shown: {line}"
        );

        state.lang = Lang::Portuguese;
        let line = status_line(&state);
        assert!(
            line.contains(&format!("{limit} mostrados · há mais")),
            "{line}"
        );

        let (mut state, _) = recording();
        state.rows_query = Some("main".to_string());
        apply(&mut state, answer_with("C:/a/one.txt"));
        let line = status_line(&state);
        assert!(line.contains("1 result"), "{line}");
        assert!(!line.contains("there are more"), "{line}");
    }

    /// First-phase replies omit a final match count.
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
        state.index_built = None;
        let line = status_line(&state);
        assert!(!line.contains("index"), "{line}");
    }

    /// Clearing the query clears the answer metadata from the status line.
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

    /// `keep_the_answer` keeps cleared answer status empty across fresh machine probes.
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
        cleared(&mut state);
        assert!(!status_line(&state).contains("TV"), "the line is clear");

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
        assert!(state.status.connected, "the daemon is there");
    }

    #[test]
    fn the_line_does_not_say_the_daemon_is_not_there_before_asking() {
        let (state, _) = recording();
        let line = status_line(&state);
        assert!(!line.contains("no connection to the daemon"), "{line}");
    }

    /// `Ctrl+V` inside the actions menu closes it and pastes into the field.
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

    /// MRU write failures surface in the status line.
    #[test]
    fn the_history_that_could_not_be_written_is_said_out_loud() {
        let (mut state, _) = recording();
        // Make parent path a regular file so saving fails.
        let blocker = std::env::temp_dir().join(format!("rgy-rgxy-history-{}", std::process::id()));
        std::fs::write(&blocker, b"this is a file, not a folder").unwrap();
        state.usage_path = Some(blocker.join("history.json"));
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        state.open = Box::new(|_| Ok(()));
        let _ = run_action(&mut state, Action::Open);

        let note = wait_for_note(&mut state).expect("the note arrives");
        assert!(note.contains("history"), "{note}");
        let line = status_line(&state);
        assert!(line.contains("history"), "{line}");
        let _ = std::fs::remove_file(&blocker);
    }

    #[test]
    fn the_menu_key_with_a_result_opens_the_menu() {
        let mut state = empty();
        state
            .app
            .set_results(vec![Row::new("C:/a/notes.txt".to_string(), 0)]);
        let _ = on_key(&mut state, Key::CtrlK);
        assert_eq!(state.app.mode(), Mode::Menu, "the menu is open");
    }

    /// Typing a letter closes the actions menu and inserts into the field.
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

    #[test]
    fn the_arrows_adjust_the_setting_they_are_on() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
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
        let _ = on_key(&mut state, Key::Down);
        let _ = on_key(&mut state, Key::Right);
        assert_eq!(state.settings.overlay.width, 620, "the width stepped");
        assert_eq!(state.app.width(), 620, "the model carries the width");
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
        let hotkey_row = SETTINGS
            .iter()
            .position(|setting| *setting == Setting::Hotkey)
            .expect("the hotkey is a row");
        for _ in 0..hotkey_row {
            let _ = on_key(&mut state, Key::Down);
        }
        let _ = on_key(&mut state, Key::Right);
        assert_eq!(
            state.settings.overlay.hotkey, HOTKEY_PRESETS[1].hotkey,
            "the hotkey stepped to the next preset"
        );
        let _ = on_key(&mut state, Key::Left);
        assert_eq!(
            state.settings.overlay.hotkey,
            Hotkey::default(),
            "stepping back returns to Alt+Space"
        );
    }

    #[test]
    fn the_panel_steps_the_side_of_the_plus_and_the_view_wears_it() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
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
        let said = settings_rows(&state)
            .iter()
            .find(|(label, _)| label == "the + of the tabs")
            .map(|(_, value)| value.clone());
        assert_eq!(said.as_deref(), Some("right"), "the row says the side");
    }

    /// `room_at_zoom` divides the 100%-scale room (never double-divides zoomed height).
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
        let rows = rgy_launcher::app::rows_that_fit(room) as u32;
        let fewer = rgy_launcher::app::rows_that_fit(room_at_zoom(room, 150)) as u32;
        assert!(fewer < rows, "{fewer} rows at a bigger zoom against {rows}");
    }

    #[test]
    fn the_panel_captures_the_key_that_will_do_the_thing() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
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
        let rows = settings_rows(&state);
        assert!(
            rows.iter().any(|(_, value)| value == "press a key…"),
            "the row says it: {rows:?}"
        );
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

    /// Unbindable keys are rejected with a message while keeping capture active.
    #[test]
    fn a_key_the_launcher_does_not_know_is_refused_with_a_sentence() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
        let row = SETTINGS
            .iter()
            .position(|setting| *setting == Setting::Key(Binding::Clear))
            .expect("the clear is a row");
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }
        let _ = on_key(&mut state, Key::Right);
        let _ = on_key(&mut state, Key::F1);
        assert_eq!(
            state.capturing,
            Some(Binding::Clear),
            "the panel keeps waiting"
        );
        let note = state.note.clone().unwrap_or_default();
        assert!(note.contains("not one"), "the panel says why: {note}");
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(state.capturing, None, "the capture is over");
    }

    #[test]
    fn the_row_of_a_binding_says_which_shortcut_does_it() {
        let (mut state, _asked) = recording();
        state.app.set_settings_category(SettingsCategory::All);
        let rows = settings_rows(&state);
        let row = rows
            .iter()
            .find(|(label, _)| label == "delete word")
            .expect("the word is a row");
        assert_eq!(row.1, "Ctrl+W Ctrl+Backspace", "the two spellings");
    }

    #[test]
    fn the_zoom_row_makes_the_picture_bigger_and_the_rows_fewer() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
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
        assert_eq!(view(&state).zoom.percent(), 110);
        let _ = on_key(&mut state, Key::Left);
        assert_eq!(state.settings.overlay.zoom, 100, "the zoom stepped back");
        assert_eq!(state.rows_fit, rows_before, "and the rows came back");
    }

    /// `Setting::Defaults` is only shown in advanced mode and requires confirmation.
    #[test]
    fn the_defaults_row_restores_the_faces_as_they_were() {
        let (mut state, _asked) = recording();
        state.settings.overlay.width = 900;
        state.settings.overlay.palette.template = "light".to_string();
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
        assert!(
            !state
                .settings
                .rows_with(state.app.advanced())
                .contains(&Setting::Defaults),
            "a panel in normal mode has no defaults row"
        );
        state.app.set_advanced(true);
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

    #[test]
    fn the_defaults_row_takes_the_tabs_back() {
        let (mut state, _asked) = recording();
        state.settings.tabs.set_len(3);
        state.app.set_tabs(state.settings.tabs.clone());
        assert_eq!(state.app.tabs().len(), 3, "three tabs are worn");
        assert!(state.app.strip_visible(), "and the bar is drawn");
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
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

    /// Puts the panel in its `All` category, in the advanced mode, with the selection on the cache cleaner's row; answers the row's index.
    fn on_the_cache_row(state: &mut State) -> usize {
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
        state.app.set_advanced(true);
        let rows = state.settings.rows_with(state.app.advanced());
        let clean = rows
            .iter()
            .position(|row| *row == Setting::CleanCache)
            .expect("the advanced panel has a clean-cache row");
        for _ in 0..clean {
            let _ = on_key(state, Key::Down);
        }
        assert_eq!(
            state.app.settings_index(),
            clean,
            "the selection is on the row"
        );
        clean
    }

    /// The cache cleaner waits for its own second `Enter`, and only that key keeps it armed.
    #[test]
    fn a_key_that_is_not_the_second_enter_disarms_the_armed_cache_cleaner() {
        let (mut state, _asked) = recording();
        on_the_cache_row(&mut state);
        let _ = on_key(&mut state, Key::Enter);
        assert!(
            state.confirm_clean_cache,
            "the first enter arms the cleaner"
        );

        // A refresh is not the second enter.
        let _ = on_key(&mut state, Key::F5);
        assert!(!state.confirm_clean_cache, "F5 disarms it");
        let _ = on_key(&mut state, Key::Enter);
        assert!(
            state.confirm_clean_cache,
            "and the next enter arms it again instead of cleaning"
        );

        // Nor is a change of category.
        let _ = on_key(&mut state, Key::Tab);
        assert!(!state.confirm_clean_cache, "Tab disarms it");

        // The other three stand down with it: one rule, not four.
        state.confirm_delete = true;
        state.confirm_defaults = true;
        state.confirm_import = true;
        state.confirm_clean_cache = true;
        disarm_settings_confirms(&mut state);
        assert!(
            !state.confirm_delete
                && !state.confirm_defaults
                && !state.confirm_import
                && !state.confirm_clean_cache
        );
    }

    /// The pointer moves the selection on its own, and an action armed on the row it left is not run by the click that brings the selection back: a click away and
    #[test]
    fn a_click_on_another_row_disarms_the_action_the_row_it_left_had_armed() {
        let (mut state, _asked) = recording();
        let clean = on_the_cache_row(&mut state);
        let _ = on_key(&mut state, Key::Enter);
        assert!(
            state.confirm_clean_cache,
            "the first enter arms the cleaner"
        );

        // A row whose enter opens an editor: its own path disarmed the other three confirmations and used to leave the cleaner's standing.
        let rows = state.settings.rows_with(state.app.advanced());
        let other = rows
            .iter()
            .position(|row| *row == Setting::MaxResults)
            .expect("the result limit is a row");
        assert_ne!(other, clean);
        let _ = panel_click(&mut state, other);
        assert_eq!(
            state.app.settings_index(),
            other,
            "the click moved the selection"
        );
        assert!(
            state.editing.is_some(),
            "and its enter opened the row's editor"
        );
        assert!(
            !state.confirm_clean_cache,
            "and what the row it left had armed stands down"
        );

        let _ = panel_click(&mut state, clean);
        assert_eq!(state.app.settings_index(), clean, "the click came back");
        assert!(
            state.confirm_clean_cache,
            "and is a first one: the cleaner is armed, the cache is still there"
        );
    }

    /// `said_once` emits stderr messages only on change (2026-10-31: 8/s filled pipe and stalled UI 2 s).
    #[test]
    fn the_launcher_says_the_news_once() {
        let mut said = Vec::new();
        let news = vec![String::from("no daemon in pipe:rgy-searchd")];

        assert_eq!(
            said_once(&mut said, &news),
            Some(vec![String::from("rgxy: no daemon in pipe:rgy-searchd")]),
            "the news is said the first time"
        );

        assert_eq!(said_once(&mut said, &news), None, "the news was said again");

        assert_eq!(
            said_once(&mut said, &[String::from("the daemon is slow")]),
            Some(vec![String::from("rgxy: the daemon is slow")]),
            "the new news is said"
        );

        assert!(
            said_once(&mut said, &news).is_some(),
            "the news that changed is said again"
        );
    }

    /// A flapping daemon spawns at most one stderr writer thread.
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

    /// Full stderr channel drops lines without blocking or spawning threads.
    #[test]
    fn a_full_stderr_channel_does_not_block_or_grow() {
        // Initialize the singleton writer before counting threads.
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

    /// Thread-spawn refusal degrades cleanly without panicking.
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
        assert!(
            state.app.results().is_empty(),
            "the answer is still on its way"
        );
    }

    /// Only one request is in flight at a time; newer query dispatches once it replies.
    #[test]
    fn a_keystroke_does_not_start_a_second_question() {
        let (mut state, queue, asked, _) = scripted();
        let _ = on_key(&mut state, Key::Char('i'));
        assert_eq!(*asked.borrow(), [1], "the keystroke asked once");
        assert!(state.in_flight, "the question is on its way");

        let _ = on_key(&mut state, Key::Char('n'));
        assert_eq!(
            *asked.borrow(),
            [1],
            "the keystroke did not start a second question"
        );
        assert!(state.in_flight, "the question is still on its way");

        queue.borrow_mut().push(search_reply(1, 500));
        let _ = handle(&mut state, Event::Wake);
        assert_eq!(
            *asked.borrow(),
            [1, 2],
            "the question on the screen was asked when the answer landed"
        );
    }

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
        for _ in 0..100 {
            if !asked.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = handle(&mut state, Event::Tick);
        let _ = handle(&mut state, Event::Tick);
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "the daemon was asked once: {asked:?}");
        assert_eq!(asked[0], "i", "the daemon was asked");
    }

    #[test]
    fn an_answer_for_a_question_the_user_moved_on_from_is_dropped() {
        let (mut state, queue, asked, _) = scripted();
        let _ = on_key(&mut state, Key::Char('i'));
        assert_eq!(
            *asked.borrow(),
            [1],
            "the question went down with the keystroke"
        );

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

        queue.borrow_mut().push(search_reply(2, 500));
        let _ = handle(&mut state, Event::Wake);
        assert!(
            !state.app.results().is_empty(),
            "the answer to the question on the screen is on the screen"
        );
    }

    #[test]
    fn the_rows_on_the_screen_say_which_question_they_answer() {
        let (mut state, _) = recording();
        let _ = on_key(&mut state, Key::Char('i'));
        let _ = handle(&mut state, Event::Tick);
        let _ = handle(&mut state, Event::Tick);
        assert!(
            !state.app.results().is_empty(),
            "the answer is on the screen"
        );

        let _ = on_key(&mut state, Key::Char('n'));
        let line = status_line(&state);
        assert!(line.contains("of \"i\""), "the line marks the rows: {line}");
    }

    #[test]
    fn the_note_about_the_machine_is_one_note() {
        let mut state = empty();
        state.note = Some("the global shortcut was not installed: no permission".to_string());
        state.note = Some("the history was not saved: the disk is full".to_string());
        let line = status_line(&state);
        assert!(line.contains("history"), "{line}");
        assert!(!line.contains("global shortcut"), "{line}");
    }

    /// Verifies that a dead daemon worker clears waiting state and reports why.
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

    /// Preview reads run off the UI thread so slow shares don't freeze the window.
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

        let panel = state.app.preview().expect("the panel is there");
        assert!(
            panel.lines.join(" ").contains("reading"),
            "the panel says it is waiting: {panel:?}"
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
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn row_file(dir: &std::path::Path, name: &str, text: &str) -> String {
        let path = dir.join(name);
        std::fs::write(&path, text).expect("the file is written");
        path.to_string_lossy().into_owned()
    }

    /// Prefetch reads only the next row using the same reader as `Ctrl+P`.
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

    /// Stale prefetch replies are dropped and never replace the open preview.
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

    /// Absent-daemon retries back off to `RETRY_TICKS` (measured 2026-11-04).
    #[test]
    fn the_launcher_asks_again_while_the_daemon_is_away() {
        let (mut state, _asked) = recording();
        state.status.asked = true;
        state.status.connected = false;
        state.ask_daemon = false;
        state.waiting = Waiting::Idle;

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

    #[test]
    fn the_window_does_not_wait_for_the_store() {
        // A pool of this test's own: it holds the only worker on purpose for as long as the store is locked, and on `WRITES` it would hold every other test's
        static HELD_WRITES: rgx::BoundedPool = rgx::BoundedPool::new(WRITE_WORKERS, WRITE_QUEUE);
        let (mut state, _) = recording();
        state.writes = &HELD_WRITES;
        let dir = scratch("gui-store");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let store = dir.join("usage.tsv");
        mru::save(&store, &History::new()).expect("the store is written");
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
        assert!(!state.app.is_visible(), "the window went down first");

        let note = wait_for_note(&mut state).expect("the write is over");
        assert!(note.contains("history"), "{note}");
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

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

    /// Burst of store writes stays bounded to `WRITE_WORKERS` threads.
    #[test]
    fn a_burst_of_writes_does_not_grow_the_worker_count() {
        // Dedicated pool so parallel tests don't contend on `WRITES`.
        static BURST: rgx::BoundedPool = rgx::BoundedPool::new(WRITE_WORKERS, WRITE_QUEUE);
        let done = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..100 {
            let counter = done.clone();
            BURST.submit(Box::new(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }));
        }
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

    /// Single-worker `WRITES` preserves submission order so the newest write wins.
    #[test]
    fn the_newest_settings_write_lands_last() {
        let dir = scratch("writes");
        std::fs::create_dir_all(&dir).expect("the test folder");
        let path = dir.join("settings.tsv");
        let mut state = empty();
        state.settings_path = Some(path.clone());
        // Below queue capacity so every job executes (tests ordering, not dropping).
        let mut last = 400;
        for width in (400..=800).step_by(100) {
            state.settings.overlay.width = width;
            save_settings(&state);
            last = width;
        }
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

        let _ = handle(&mut state, Event::Mouse(Mouse::Resize { width: 5000 }));
        assert_eq!(state.settings.overlay.width, 1000, "clamped to the widest");
        let _ = handle(&mut state, Event::Mouse(Mouse::Resize { width: 10 }));
        assert_eq!(
            state.settings.overlay.width, 400,
            "clamped to the narrowest"
        );
        assert_eq!(state.app.width(), 400, "and the model wears the clamp");

        let _ = handle(&mut state, Event::Mouse(Mouse::ResizeEnd { across: None }));
        assert_eq!(
            state.settings.overlay.width, 400,
            "the drag ended where it was"
        );
    }

    #[test]
    fn a_press_on_the_plus_opens_the_dialog() {
        let (mut state, _asked) = recording();
        state.app.show();
        let _ = handle(&mut state, Event::Mouse(Mouse::NewTab));
        assert_eq!(state.app.mode(), Mode::NewTab, "the dialog is open");
        assert_eq!(state.app.new_tab().name(), "", "and it starts empty");
    }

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
        let before = state.app.query().text().to_string();
        let _ = on_key(&mut state, Key::CtrlC);
        assert_eq!(
            state.app.query().text(),
            before,
            "the field is not typed into"
        );
        let _ = on_key(&mut state, Key::Backspace);
        assert_eq!(state.app.new_tab().filters(), "ext:pd");
    }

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
        assert_eq!(v.new_tab[1].1, "s▏", "the filters are what was typed");
        assert_eq!(
            v.new_tab[2].1, "auto",
            "the languages field defaults to auto"
        );
        assert_eq!(v.new_tab[3].0, "size:", "and the suggestions follow");
        assert_eq!(v.new_tab_selected, 1, "the keyboard is on the filters");
    }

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
        state.app.set_settings_category(SettingsCategory::All);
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

    /// `Mouse::Star` index is viewport-relative (offset by window top).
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

    fn with_two_rows() -> State {
        let (mut state, _asked) = recording();
        state.app.set_results(vec![
            Row::new("C:/a/notes.txt".to_string(), 0),
            Row::new("C:/b/report.pdf".to_string(), 0),
        ]);
        state.app.select_row(1);
        state
    }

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

    #[test]
    fn the_star_key_with_nothing_selected_says_so() {
        let (mut state, _asked) = recording();
        let _ = bound(&mut state, Shortcut::CtrlD);

        assert!(state.stars.is_empty(), "nothing was starred");
        let line = status_line(&state);
        assert!(line.contains("no result selected"), "{line}");
    }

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

    #[test]
    fn a_starred_file_the_question_did_not_match_is_not_shown() {
        let (mut state, _asked) = recording();
        state.stars.add("C:/z/elsewhere.txt");
        apply(&mut state, answer_with("C:/a/notes.txt"));

        let rows = state.app.results().items();
        assert_eq!(rows.len(), 1, "the star added nothing");
        assert!(!rows[0].starred);
    }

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

    #[test]
    fn a_star_is_written_off_the_window_thread() {
        let dir = scratch("stars");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("stars.tsv");
        let mut state = with_two_rows();
        state.stars_path = Some(path.clone());

        let _ = bound(&mut state, Shortcut::CtrlD);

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

    #[test]
    fn a_star_that_could_not_be_written_is_said_out_loud() {
        let dir = scratch("stars-held");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        // Declared before the hold below, so it is dropped after it.
        let dir = crate::Temp(dir);
        let path = dir.join("stars.tsv");
        // A pool of this test's own: it holds the only worker for as long as the store is locked, as `the_window_does_not_wait_for_the_store` does.
        static HELD_WRITES: rgx::BoundedPool = rgx::BoundedPool::new(WRITE_WORKERS, WRITE_QUEUE);
        let mut state = with_two_rows();
        state.writes = &HELD_WRITES;
        state.stars_path = Some(path.clone());
        crate::stars::save(&path, &state.stars).expect("the store is written");
        let _held = hold(&lock_file(&path));

        let _ = bound(&mut state, Shortcut::CtrlD);

        let note = wait_for_note(&mut state).expect("the write said something");
        assert!(note.contains("not saved"), "{note}");
        assert!(state.stars.contains("C:/b/report.pdf"), "the star is kept");
    }

    #[test]
    fn the_advanced_row_shows_the_mode_and_makes_room_for_one_row() {
        let (mut state, _asked) = recording();
        state.app.set_settings_category(SettingsCategory::All);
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

        // Edit settings.json is always available in the normal panel with its Ctrl+E shortcut hint.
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
        let way_back = Text::for_lang(state.lang).settings_defaults;
        assert_eq!(
            on.len(),
            off.len() + 7,
            "the stop, index sync/delete/clean-cache, bundle export/import, and the way back"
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

    #[test]
    fn a_step_on_the_advanced_row_turns_the_mode_on_and_off() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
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

    /// Index rows appear only in advanced mode, between StopDaemon and Defaults.
    #[test]
    fn the_index_rows_come_with_the_advanced_mode() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
        let rows = state.settings.rows_with(state.app.advanced());
        assert!(
            rows.contains(&Setting::DaemonInfo) && rows.contains(&Setting::IndexInfo),
            "read-only diagnostic rows stay visible without advanced mode"
        );
        assert!(
            !rows.contains(&Setting::IndexSync)
                && !rows.contains(&Setting::IndexDelete)
                && !rows.contains(&Setting::CleanCache),
            "destructive index rows stay gated behind advanced mode"
        );
        state.app.set_advanced(true);
        let rows = state.settings.rows_with(state.app.advanced());
        let at = |setting: Setting| rows.iter().position(|row| *row == setting);
        let daemon = at(Setting::DaemonInfo).expect("the daemon row");
        let info = at(Setting::IndexInfo).expect("the value row");
        let stop = at(Setting::StopDaemon).expect("the stop row");
        let sync = at(Setting::IndexSync).expect("the rebuild row");
        let delete = at(Setting::IndexDelete).expect("the action row");
        let clean = at(Setting::CleanCache).expect("the clean-cache row");
        let defaults = at(Setting::Defaults).expect("the way back");
        assert!(
            daemon < info
                && info < stop
                && stop < sync
                && sync < delete
                && delete < clean
                && clean < defaults
        );
        assert_eq!(rows.last(), Some(&Setting::Defaults));
    }

    /// Bundle export/import rows appear only in advanced mode, between index rows and Defaults.
    #[test]
    fn the_bundle_rows_come_with_the_advanced_mode() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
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
        state.app.set_settings_category(SettingsCategory::All);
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
                    tabfilters: Vec::new(),
                    path: "/cache/rgy/rgy-export.tsv".to_string(),
                })
            }
        });
        state.app.set_advanced(true);
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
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
        let stored = crate::settings_store::load(&settings_path).expect("the store is read");
        assert_eq!(stored.overlay.width, 900);

        state.importer = Arc::new(|| Err(String::from("the bundle is cut short")));
        let before = state.settings.clone();
        note_none(&mut state);
        // Reopen settings because the imported tabs shifted row indices.
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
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

    #[test]
    fn the_value_row_says_what_the_index_is_or_that_there_is_none() {
        let (mut state, _asked) = recording();
        assert_eq!(
            index_line(&state),
            "there is no index",
            "a launcher with no path has no index"
        );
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
        assert!(line.starts_with("local · "), "{line}");
        assert!(line.contains("3 entries"), "{line}");
        assert!(line.contains("8 KiB"), "{line}");
        assert!(
            !line.contains("8.0 KiB"),
            "a whole size has no decimal: {line}"
        );
        assert!(line.ends_with("/home/me"), "the folder is last: {line}");
        // When the local cache blob is absent, fall back to reading the service index.
        let svc_blob = dir.join("service.idx");
        let mut svc_bytes = Vec::from(b"FSIDX015".as_slice());
        svc_bytes.resize(16384, 0);
        std::fs::write(&svc_blob, &svc_bytes).expect("the service blob");
        std::fs::write(
            crate::index_info::sidecar(&svc_blob),
            "rgy-index-meta 2\nroot-hex 2f686f6d652f6d65\nentries 12\nbuilt 2000\n",
        )
        .expect("the service sidecar");
        state.index_blob = Some(dir.join("missing.idx"));
        state.index_service_blob = Some(svc_blob);
        let svc_line = index_line(&state);
        assert!(svc_line.starts_with("service · "), "{svc_line}");
        assert!(svc_line.contains("12 entries"), "{svc_line}");
        assert!(svc_line.contains("16 KiB"), "{svc_line}");
        refresh_index(&mut state);
        assert_eq!(state.index_built, Some(2000));
        let _ = std::fs::remove_dir_all(&dir);
    }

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
        state.app.set_settings_category(SettingsCategory::All);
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
            Some(rgy_launcher::text::index_delete_stopping(state.lang))
        );
        state.note = None;
        let note = wait_for_note(&mut state).expect("the deletion said something");
        assert_eq!(note, "deleted: 3 files");
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the pool's thread did it");
    }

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
        state.app.set_settings_category(SettingsCategory::All);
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

    #[test]
    fn a_rebuild_that_fails_says_why() {
        let (mut state, _asked) = recording();
        state.index_syncer = Arc::new(|| Err("the disk is full".to_string()));
        state.app.set_advanced(true);
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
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

    fn with_stopper(state: &mut State) -> Arc<AtomicUsize> {
        let asked = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&asked);
        state.daemon_stopper = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok("stopped: the Windows task".to_string())
        });
        asked
    }

    #[test]
    fn the_stop_row_runs_the_tool_off_the_window_thread() {
        let (mut state, _asked) = recording();
        let asked = with_stopper(&mut state);
        state.app.set_advanced(true);
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
        let rows = state.settings.rows_with(state.app.advanced());
        let row = rows
            .iter()
            .position(|setting| *setting == Setting::StopDaemon)
            .expect("the advanced mode made room for the row");
        for _ in 0..row {
            let _ = on_key(&mut state, Key::Down);
        }

        let _ = on_key(&mut state, Key::Right);
        let note = wait_for_note(&mut state).expect("the tool said something");
        assert_eq!(note, "stopped: the Windows task");
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the pool's thread asked");
        // Wait on call count because the previous note is still displayed.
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

    #[test]
    fn the_tool_is_asked_to_stop_and_nothing_else() {
        assert_eq!(stop_args(), &["stop", "--all"]);
    }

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

    /// A tool that refuses is answered with what it said — the real tool, the
    /// real function, a real child process — and the answer names no Windows
    /// command. On a host with no elevator that is the whole of it: it used
    /// to end in "as administrator, run: sc stop rgy-searchd".
    #[cfg(not(windows))]
    #[test]
    fn a_stop_the_tool_refuses_is_what_the_tool_said_and_no_more() {
        let dir = scratch("stop-refused");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        let tool = dir.join(crate::start_daemon::TOOL);
        std::fs::write(&tool, b"#!/bin/sh\necho access denied >&2\nexit 1\n")
            .expect("the tool is written");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
                .expect("the tool can be run");
        }
        let program = dir.join("rgxy");
        let note = stop_the_daemon(&program, Lang::English).expect_err("the tool refused");
        assert_eq!(
            note, "access denied",
            "the tool's sentence, and nothing else"
        );
        let portuguese = stop_the_daemon(&program, Lang::Portuguese).expect_err("the tool refused");
        assert_eq!(
            portuguese, "access denied",
            "a sentence of the tool's is the tool's in any language"
        );

        // The same tool, saying nothing: the launcher's own words, in the user's language.
        std::fs::write(&tool, b"#!/bin/sh\nexit 1\n").expect("the silent tool is written");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
                .expect("the tool can be run");
        }
        let english = stop_the_daemon(&program, Lang::English).expect_err("the tool refused");
        assert_eq!(
            english,
            rgy_launcher::Text::for_lang(Lang::English).daemon_stop_refused,
            "not silence"
        );
        let portuguese = stop_the_daemon(&program, Lang::Portuguese).expect_err("the tool refused");
        assert_eq!(
            portuguese,
            rgy_launcher::Text::for_lang(Lang::Portuguese).daemon_stop_refused
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_host_with_no_service_measures_nothing() {
        let freed = verify_freed(std::path::Path::new("rgxy"), std::time::Duration::ZERO);
        if cfg!(windows) {
            // On Windows the real machine is read; only verify a reading is returned.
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
        // Declared before the state, so it is dropped after it.
        let dir = crate::Temp(dir);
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
        // The saves of this test went to the pool every window shares. They
        // are waited for, or the last of them would make the folder again
        // after the guard had taken it away.
        assert!(state.writes.wait_idle(std::time::Duration::from_secs(5)));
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
        state
            .app
            .set_settings_category(SettingsCategory::Appearance);
        let swatches = view(&state).panel_swatches;
        assert!(!swatches.is_empty());
        assert_eq!(swatches[0], Some(rgy_launcher::Theme::CATPPUCCIN.accent));
    }

    #[test]
    fn calc_mode_split_multiselect_and_actions_work_in_gui() {
        let (mut state, asked) = recording();
        state.app.show();

        // Inline calculator populates calc_pane without hitting daemon; Enter adds newline, Ctrl+Enter copies.
        for c in "= 2 + 2 * 10".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert!(asked.borrow().is_empty(), "calc must not query daemon");
        let banner = view(&state).calc_banner.expect("calc banner set");
        assert_eq!(banner.0, "22");
        let _ = on_key(&mut state, Key::Enter);
        for c in "ans + 8".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let cas_view = view(&state);
        assert_eq!(cas_view.mode_badge.as_deref(), Some("CAS"));
        assert!(cas_view.latency.last_us.is_some());
        assert_eq!(
            cas_view.calc_pane.expect("calc pane").results_box.text(),
            "22\n30"
        );
        let _ = on_key(&mut state, Key::CtrlEnter);
        let text = Text::for_lang(Lang::English);
        let warnings = view(&state).warnings;
        assert!(
            !warnings.is_empty() && warnings != [text.no_result_selected.to_string()],
            "Ctrl+Enter on calc triggers clipboard copy instead of search/open: {warnings:?}"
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
    fn cas_multiline_scroll_tracks_caret_wheel_and_plot_height() {
        let (mut state, _) = recording();
        state.app.show();
        state.settings.calc_enabled = true;

        let exprs: Vec<String> = (1..=30).map(|i| format!("{i} + 1")).collect();
        state.app.clear_query();
        for (i, expr) in exprs.iter().enumerate() {
            if i > 0 {
                state.app.insert_newline();
            }
            state.app.insert_str(expr);
        }
        sync_calc_state(&mut state);

        let sheet = active_calc_sheet(&state).expect("30-line CAS sheet");
        assert_eq!(sheet.lines.len(), 30);
        let visible = calc_visible_rows(&state, &sheet);
        assert!(
            visible < 30,
            "expected fewer than 30 visible rows, got {visible}"
        );
        let max_scroll = 30 - visible;
        assert_eq!(
            state.calc_scroll, max_scroll,
            "caret at end scrolls to bottom"
        );

        // Mouse wheel scrolls 1 line by default and clamps at 0.
        assert_eq!(state.settings.wheel_delta, 1);
        let _ = on_mouse(&mut state, Mouse::Wheel(-1));
        assert_eq!(state.calc_scroll, max_scroll.saturating_sub(1));
        let _ = on_mouse(&mut state, Mouse::Wheel(-100));
        assert_eq!(state.calc_scroll, 0);

        // Mouse wheel scrolls down 1 line and honors adjustable wheel_delta.
        let _ = on_mouse(&mut state, Mouse::Wheel(1));
        assert_eq!(state.calc_scroll, 1.min(max_scroll));
        state.settings.wheel_delta = 3;
        let _ = on_mouse(&mut state, Mouse::Wheel(1));
        assert_eq!(state.calc_scroll, 4.min(max_scroll));
        state.settings.wheel_delta = 1;
        let _ = on_mouse(&mut state, Mouse::Wheel(100));
        assert_eq!(state.calc_scroll, max_scroll);

        // Adding a plot reduces the visible row budget.
        state.app.insert_newline();
        state.app.insert_str("plot(x^2, -2, 2)");
        sync_calc_state(&mut state);
        let plot_sheet = active_calc_sheet(&state).expect("CAS sheet with plot");
        assert!(plot_sheet.plot.is_some());
        let visible_with_plot = calc_visible_rows(&state, &plot_sheet);
        assert!(
            visible_with_plot < visible,
            "plot should reduce visible rows: {visible_with_plot} vs {visible}"
        );

        // When split with file results and expression column focused, wheel scrolls the file list.
        let rows: Vec<Row> = (0..30)
            .map(|i| Row::new(format!("C:/f/{i}.rs"), 0))
            .collect();
        state.app.set_results(rows);
        state.calc_results_focused = false;
        let scroll_before = state.calc_scroll;
        let _ = on_mouse(&mut state, Mouse::Wheel(-1));
        assert_eq!(state.calc_scroll, scroll_before);

        // Focusing the CAS results column directs wheel events back to the CAS pane.
        state.calc_results_focused = true;
        let split_sheet = active_calc_sheet(&state).expect("split CAS sheet");
        let split_max = split_sheet
            .lines
            .len()
            .saturating_sub(calc_visible_rows(&state, &split_sheet));
        let _ = on_mouse(&mut state, Mouse::Wheel(-1));
        assert_eq!(
            state.calc_scroll,
            scroll_before.saturating_sub(1).min(split_max)
        );

        // Scrollbar drag event jumps directly and clamps to `0..=split_max`.
        let _ = on_mouse(&mut state, Mouse::CalcScroll { top: 4 });
        assert_eq!(state.calc_scroll, 4.min(split_max));
        let _ = on_mouse(&mut state, Mouse::CalcScroll { top: 999 });
        assert_eq!(state.calc_scroll, split_max);
        let _ = on_mouse(&mut state, Mouse::CalcScroll { top: 0 });
        assert_eq!(state.calc_scroll, 0);
    }

    #[test]
    fn cas_load_from_path_preserves_multiline_draft_and_stays_clean() {
        let dir = std::env::temp_dir().join(format!(
            "rgy-cas-draft-ml-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sheet.txt");
        std::fs::write(&path, "a = 10\r\n\r\nb = 2\t*\ta\r\nb + 5\r\n").expect("write draft");

        let (mut state, _) = recording();
        state.app.show();
        state.settings.calc_enabled = true;
        let _ = cas_load_from_path(&mut state, &path);

        assert_eq!(state.app.query().text(), "a = 10\n\nb = 2 * a\nb + 5");
        assert_eq!(state.cas_saved_text, state.app.query().text());
        assert_eq!(state.cas_draft_path.as_deref(), Some(path.as_path()));
        let sheet = active_calc_sheet(&state).expect("loaded multiline CAS sheet");
        assert_eq!(sheet.lines.len(), 4);
        assert_eq!(sheet.last_value, "25");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_line_plot_gets_headroom_and_cas_save_preserves_newlines() {
        // Declared before the state, so it is dropped after it: on Windows a
        // folder is not taken away while the state holds a file of it open.
        let dir = crate::Temp(std::env::temp_dir().join(format!(
            "rgy-cas-save-ml-{}-{}",
            std::process::id(),
            now_epoch_ms()
        )));
        let _ = std::fs::create_dir_all(&*dir);
        let (mut state, _) = recording();
        state.app.show();
        state.settings.calc_enabled = true;

        // 1-line plot must reserve enough preview height so `plot_h > 0` renders immediately.
        state.app.insert_str("plot(sin(x), -3, 3)");
        sync_calc_state(&mut state);
        let sheet = active_calc_sheet(&state).expect("1-line plot sheet");
        assert!(sheet.plot.is_some());
        let pl = paint_layout(&state);
        assert!(
            pl.preview >= 11,
            "expected preview >= 11, got {}",
            pl.preview
        );
        let base_height = pl.height();
        let _ = on_key(&mut state, Key::AltG);
        assert!(state.calc_plot_expanded);
        assert!(paint_layout(&state).height() > base_height);
        let _ = on_mouse(&mut state, Mouse::CasPlotResize { height: 280 });
        assert_eq!(state.calc_plot_height, 280);
        assert!(state.calc_plot_expanded);
        let h_280 = paint_layout(&state).height();
        let _ = on_mouse(&mut state, Mouse::CasPlotResize { height: 90 });
        assert_eq!(state.calc_plot_height, 90);
        assert!(!state.calc_plot_expanded);
        let h_90 = paint_layout(&state).height();
        assert_eq!(h_280 - h_90, 280 - 90, "1:1 pixel-exact resize delta");
        let _ = on_mouse(&mut state, Mouse::CasPlotExpandToggle);
        assert!(state.calc_plot_expanded);
        assert_eq!(state.calc_plot_height, 0);
        let _ = on_key(&mut state, Key::AltG);
        assert!(!state.calc_plot_expanded);
        assert_eq!(paint_layout(&state).height(), base_height);
        let total_body_h = pl
            .list_height()
            .saturating_sub(pl.preview_header_height + pl.preview_line_height + 6);
        assert!(
            total_body_h >= 120,
            "expected plot headroom >= 120, got {total_body_h}"
        );

        // `/cas-save <name>` must preserve multiline CAS sheets instead of flattening them.
        state.settings_path = Some(dir.join("settings.tsv"));
        state.app.clear_query();
        assert!(paste(
            &mut state,
            actions::Clipboard::Text("x = 2\rx + 3".into())
        ));
        assert_eq!(state.app.query().text(), "x = 2\nx + 3");
        sync_calc_state(&mut state);
        assert_eq!(state.cas_last_sheet_text, "x = 2\nx + 3");
        state.app.clear_query();
        state.app.insert_str("/cas-save keep-lines");
        let _ = run_action(&mut state, Action::CasSave);
        assert_eq!(state.app.query().text(), "x = 2\nx + 3");
        // The saves of this test went to the pool every window shares. They
        // are waited for, or the last of them would make the folder again
        // after the guard had taken it away.
        assert!(state.writes.wait_idle(std::time::Duration::from_secs(5)));
    }

    #[test]
    fn plot_interaction_gpu_default_off_and_export_work() {
        let (mut state, _) = recording();
        assert!(!state.settings.calc_plot_gpu);
        state.app.show();
        state.app.insert_str("plot(sin(x), -pi, pi)");
        sync_calc_state(&mut state);
        let sheet = active_calc_sheet(&state).expect("plot sheet");
        let plot = sheet.plot.expect("2d plot");
        let (frame, bk) = crate::plot_gpu::render_if_enabled(
            state.settings.calc_plot_gpu,
            &plot,
            state.calc_plot_view,
            rgy_launcher::PlotPalette::default(),
            120,
            80,
            1.0,
            None,
        );
        assert!(frame.is_none() && bk.is_none());

        let _ = on_mouse(
            &mut state,
            Mouse::CasPlotDrag {
                dx_px: 30,
                dy_px: -20,
                plot_w: 300,
                plot_h: 150,
            },
        );
        assert!(state.calc_plot_view.pan_x < 0.0);
        assert!(state.calc_plot_view.pan_y < 0.0);
        let _ = on_mouse(
            &mut state,
            Mouse::CasPlotZoom {
                notches: 2,
                fx_pm: 500,
                fy_pm: 500,
            },
        );
        assert!(state.calc_plot_view.zoom > 1.2);
        let _ = on_mouse(&mut state, Mouse::CasPlotReset);
        assert_eq!(state.calc_plot_view, rgy_launcher::PlotViewState::default());

        // 3D orbit drag updates yaw/pitch.
        state.app.clear_query();
        state.app.insert_str("plot3d(sin(x)*cos(y), -2, 2, -2, 2)");
        sync_calc_state(&mut state);
        let yaw0 = state.calc_plot_view.yaw;
        let _ = on_mouse(
            &mut state,
            Mouse::CasPlotDrag {
                dx_px: 40,
                dy_px: 20,
                plot_w: 300,
                plot_h: 150,
            },
        );
        // Switching plot kind resets pan/zoom/orbit view state automatically.
        state.app.clear_query();
        state.app.insert_str("polar(1 + cos(t), 0, 2*pi)");
        sync_calc_state(&mut state);
        assert_eq!(
            state.calc_plot_kind,
            Some(rgy_launcher::CalcPlotKind::Polar)
        );
        assert_eq!(state.calc_plot_view, rgy_launcher::PlotViewState::default());

        // Header Copy Plot mouse event routes cleanly without a plot (reports notice).
        state.app.clear_query();
        state.cas_last_sheet_text.clear();
        sync_calc_state(&mut state);
        state.note = None;
        let _ = on_mouse(&mut state, Mouse::CasPlotCopy { svg: false });
        assert!(
            state
                .note
                .as_deref()
                .is_some_and(|n| n.contains("No active CAS plot")),
            "expected no-plot notice, got {:?}",
            state.note
        );
        state.note = None;
        let _ = on_mouse(&mut state, Mouse::CasPlotCopy { svg: true });
        assert!(
            state
                .note
                .as_deref()
                .is_some_and(|n| n.contains("No active CAS plot")),
            "expected no-plot SVG notice, got {:?}",
            state.note
        );
        state.app.clear_query();
        state.app.insert_str("plot3d(sin(x)*cos(y), -2, 2, -2, 2)");
        sync_calc_state(&mut state);

        // Clicking the plot focuses it for Ctrl+C / Ctrl+Shift+C without stealing input on other keys.
        state.calc_results_focused = true;
        let _ = on_mouse(&mut state, Mouse::CasPlotFocus);
        assert!(state.calc_plot_focused);
        assert!(!state.calc_results_focused);
        assert!(
            view(&state)
                .calc_pane
                .as_ref()
                .is_some_and(|p| p.plot_focused)
        );
        // Ctrl+C while plot is focused routes to async image copy (not synchronous text copy).
        state.app.set_warnings(Vec::new());
        state.note = None;
        let _ = on_key(&mut state, Key::CtrlC);
        assert!(state.calc_plot_focused);
        assert!(
            !state
                .app
                .warnings()
                .iter()
                .any(|w| w == Text::for_lang(state.lang).text_copied),
            "plot Ctrl+C must not fall back to copying text: {:?}",
            state.app.warnings()
        );
        let_it_settle(&mut state, 1);
        assert!(
            state
                .note
                .as_deref()
                .is_some_and(|n| n.contains("Plot PNG copied") || n.contains("plot copy error:")),
            "expected plot PNG copy outcome, got {:?}",
            state.note
        );
        // Double-click reset and plot drag preserve plot focus.
        let _ = on_mouse(&mut state, Mouse::CasPlotReset);
        assert!(state.calc_plot_focused);
        // Esc exits plot focus without closing the launcher.
        let esc = on_key(&mut state, Key::Esc);
        assert!(matches!(esc, Control::Paint(..)));
        assert!(!state.calc_plot_focused);
        // Re-focus, then Tab moves focus to the results box.
        let _ = on_mouse(&mut state, Mouse::CasPlotFocus);
        assert!(state.calc_plot_focused);
        let _ = on_key(&mut state, Key::Tab);
        assert!(!state.calc_plot_focused);
        assert!(state.calc_results_focused);
        // Re-focus, then typing drops plot focus and inserts into the input field.
        let _ = on_mouse(&mut state, Mouse::CasPlotFocus);
        assert!(state.calc_plot_focused);
        let _ = on_key(&mut state, Key::Char(' '));
        assert!(!state.calc_plot_focused);
        // Re-focus, then clicking the input field clears plot focus.
        let _ = on_mouse(&mut state, Mouse::CasPlotFocus);
        let _ = on_mouse(
            &mut state,
            Mouse::Field {
                index: 0,
                extend: false,
            },
        );
        assert!(!state.calc_plot_focused);
        // Re-focus, then removing the plot clears plot focus in sync_calc_state.
        let _ = on_mouse(&mut state, Mouse::CasPlotFocus);
        assert!(state.calc_plot_focused);
        state.app.clear_query();
        state.cas_last_sheet_text.clear();
        sync_calc_state(&mut state);
        assert!(!state.calc_plot_focused);
        state.app.insert_str("plot3d(sin(x)*cos(y), -2, 2, -2, 2)");
        sync_calc_state(&mut state);
        assert_eq!(
            state.calc_plot_kind,
            Some(rgy_launcher::CalcPlotKind::Surface3D)
        );
        let _ = on_mouse(
            &mut state,
            Mouse::CasPlotDrag {
                dx_px: 40,
                dy_px: 20,
                plot_w: 300,
                plot_h: 150,
            },
        );
        assert!(state.calc_plot_view.yaw > yaw0);

        let dir = std::env::temp_dir().join(format!(
            "rgy-plot-export-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let svg_path = dir.join("out.svg");
        let png_path = dir.join("out.png");
        let _ = cas_plot_export(&mut state, Some(&svg_path.to_string_lossy()));
        let_it_settle(&mut state, 1);
        let svg = std::fs::read_to_string(&svg_path).expect("svg written");
        assert!(svg.starts_with("<svg") && svg.contains("<polygon"));
        let _ = cas_plot_export(&mut state, Some(&png_path.to_string_lossy()));
        let_it_settle(&mut state, 1);
        let png = std::fs::read(&png_path).expect("png written");
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        assert!(
            state
                .note
                .as_deref()
                .is_some_and(|note| note.contains("Plot exported")),
            "the window said where the file went: {:?}",
            state.note
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A draft is unsaved until the disk has it, and the window does not wait for the disk to say so.
    #[test]
    fn a_draft_is_saved_when_the_disk_says_so_not_when_the_key_is_pressed() {
        static HELD_WRITES: rgx::BoundedPool = rgx::BoundedPool::new(WRITE_WORKERS, WRITE_QUEUE);
        let dir = scratch("cas-save-settle");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let path = dir.join("sheet.txt");
        let (mut state, _) = recording();
        state.writes = &HELD_WRITES;
        state.app.show();
        state.app.insert_str("x = 1\nx + 1");
        state.cas_saved_text = String::from("something else");

        // The disk is busy: the key is handled all the same.
        let release = hold_the_pool(state.writes);
        let _ = cas_save_to_path(&mut state, &path, "x = 1\r\nx + 1\r\n");
        assert_eq!(
            state.cas_draft_path.as_deref(),
            Some(path.as_path()),
            "the draft's path is the model's from the key, so a second save goes there"
        );
        assert!(
            !path.exists() && state.cas_saved_text == "something else" && state.note.is_none(),
            "the window did not wait: nothing is on the disk, and nothing is said yet"
        );

        // The disk takes it, and its answer is what makes the sheet clean.
        let _ = release.send(());
        let_it_settle(&mut state, 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x = 1\nx + 1\n");
        assert_eq!(
            state.cas_saved_text, "x = 1\nx + 1\n",
            "the disk has it, and now -- not before -- the sheet is clean"
        );
        assert!(
            state
                .note
                .as_deref()
                .is_some_and(|note| note.contains("sheet.txt")),
            "and the window says it was saved: {:?}",
            state.note
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save that cannot land leaves the draft unsaved, and says why.
    #[test]
    fn a_save_the_disk_refuses_leaves_the_draft_unsaved_and_says_why() {
        let dir = scratch("cas-save-refused");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        // A file standing where the draft's folder would have to be.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").expect("the blocker");
        let path = blocker.join("sheet.txt");
        let (mut state, _) = recording();
        state.app.show();
        state.app.insert_str("x = 1");
        state.cas_saved_text = String::from("x = 0");

        let _ = cas_save_to_path(&mut state, &path, "x = 1\n");
        let_it_settle(&mut state, 1);
        assert_eq!(
            state.cas_saved_text, "x = 0",
            "the disk did not take it, so the sheet is still the one that was not saved"
        );
        let note = state.note.as_deref().expect("the window says why");
        assert!(note.contains("CAS draft error"), "{note}");
        assert!(
            !state.app.warnings().is_empty(),
            "and the field says it too"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The answer of a save belongs to the draft it saved.
    #[test]
    fn the_answer_of_a_save_does_not_follow_a_draft_loaded_while_the_disk_was_busy() {
        static BUSY_WRITES: rgx::BoundedPool = rgx::BoundedPool::new(1, WRITE_QUEUE);
        let dir = scratch("cas-save-busy");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let first = dir.join("first.txt");
        let second = dir.join("second.txt");
        std::fs::write(&second, "y = 2\n").expect("the draft to load");
        let (mut state, _) = recording();
        state.writes = &BUSY_WRITES;
        state.app.show();
        state.app.insert_str("x = 1");

        // The pool's only worker is held: the save queues behind it.
        let release = hold_the_pool(state.writes);
        let _ = cas_save_to_path(&mut state, &first, "x = 1\n");
        assert!(!first.exists(), "the save has not been started");

        // Meanwhile another draft is loaded.
        let _ = cas_load_from_path(&mut state, &second);
        assert_eq!(state.app.query().text(), "y = 2");
        assert_eq!(state.cas_saved_text, "y = 2");
        assert_eq!(state.cas_draft_path.as_deref(), Some(second.as_path()));

        // The disk takes the first draft, and its answer arrives.
        let _ = release.send(());
        let_it_settle(&mut state, 1);
        assert_eq!(
            std::fs::read_to_string(&first).unwrap(),
            "x = 1\n",
            "the first draft is on the disk"
        );
        assert_eq!(
            state.app.query().text(),
            "y = 2",
            "the sheet still shows the second"
        );
        assert_eq!(
            state.cas_saved_text, "y = 2",
            "and is clean as the second draft, not as the first"
        );
        assert_eq!(state.cas_draft_path.as_deref(), Some(second.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save the pool never runs is answered too: the queue was full of writes the disk had not taken, and this one went -- said, because a silence reads as a save.
    #[test]
    fn a_save_the_full_queue_drops_is_answered_as_not_saved() {
        static SMALL_WRITES: rgx::BoundedPool = rgx::BoundedPool::new(1, 2);
        let dir = scratch("cas-save-dropped");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is there");
        let path = dir.join("sheet.txt");
        let (mut state, _) = recording();
        state.writes = &SMALL_WRITES;
        state.app.show();
        state.app.insert_str("x = 1");
        state.cas_saved_text = String::from("x = 0");

        // The worker is held, the save takes the first place in a queue of two, and three more writes make room by dropping it.
        let release = hold_the_pool(state.writes);
        let _ = cas_save_to_path(&mut state, &path, "x = 1\n");
        for _ in 0..3 {
            state.writes.submit(Box::new(|| {}));
        }
        let_it_settle(&mut state, 1);
        assert_eq!(
            state.cas_saved_text, "x = 0",
            "it was not saved, and the sheet says so"
        );
        let note = state.note.as_deref().expect("and the window says why");
        assert!(note.contains(NEVER_RAN), "{note}");

        let _ = release.send(());
        assert!(state.writes.wait_idle(std::time::Duration::from_secs(5)));
        assert!(!path.exists(), "nothing wrote the draft afterwards");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Hiding the window saves the session off the window's thread: the file lands, and nothing made the window wait for it.
    #[test]
    fn hiding_the_window_saves_the_session_off_the_window_s_thread() {
        let dir = scratch("last-session");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let (mut state, _) = recording();
        state.settings_path = Some(dir.join("settings.tsv"));
        state.app.show();
        state.settings.calc_enabled = true;
        state.app.insert_str("2 + 2");

        assert!(matches!(hide_window(&mut state), Control::Hide));
        let session = dir.join("cas-drafts").join(".last-session.txt");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !session.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            std::fs::read_to_string(&session).unwrap(),
            "2 + 2",
            "the session is on the disk"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The GPU's picture is asked for in the size the window says its canvas is, and the size is the window's to give: nothing is asked for before the first paint.
    #[test]
    fn the_gpu_s_picture_is_asked_for_only_once_the_window_has_said_the_canvas() {
        let (mut state, _) = recording();
        state.settings.calc_plot_gpu = true;
        state.app.show();
        state.app.insert_str("plot(sin(x))");
        sync_calc_state(&mut state);
        assert!(
            active_calc_sheet(&state)
                .expect("plot sheet")
                .plot
                .is_some()
        );
        let pane = |state: &State| {
            view(state)
                .calc_pane
                .expect("the calculator is in the view")
        };

        // Nothing has been painted, so there is no canvas to ask for -- and no badge claiming a picture was made.
        assert!(state.calc_plot_size.is_none());
        assert!(pane(&state).plot_gpu_frame.is_none());
        assert!(pane(&state).plot_backend.is_none());

        // The window paints and says the size of the canvas it painted: a canvas the GPU can now draw in is drawn at once.
        let painted = rgy_launcher::layout::PlotCanvasSize {
            width: 1350,
            height: 405,
            scale: 150,
        };
        let control = handle(&mut state, Event::PlotCanvas(Some(painted)));
        assert!(
            matches!(control, Control::Paint(..)),
            "the GPU is on, so the frame is drawn again in the size the picture wants"
        );
        assert_eq!(state.calc_plot_size, Some(painted));

        // The plot goes away and the picture says so: the canvas is forgotten, and the frame that has no plot is not asked for.
        let control = handle(&mut state, Event::PlotCanvas(None));
        assert!(matches!(control, Control::Paint(..)));
        assert!(state.calc_plot_size.is_none());

        // With the GPU off the size is kept and nothing is drawn again for it.
        state.settings.calc_plot_gpu = false;
        let control = handle(&mut state, Event::PlotCanvas(Some(painted)));
        assert!(matches!(control, Control::None));
        assert_eq!(state.calc_plot_size, Some(painted));
        assert!(
            pane(&state).plot_backend.is_none(),
            "the GPU is off: no picture is asked for and no badge says one was"
        );
    }

    #[test]
    fn keep_open_blocks_focus_lost_and_toggles_via_shortcut() {
        let (mut state, _) = recording();
        state.app.show();
        assert!(!state.settings.keep_open);
        assert!(matches!(
            handle(&mut state, Event::FocusLost),
            Control::Hide
        ));
        assert!(!state.app.is_visible());

        state.app.show();
        let _ = on_key(&mut state, Key::CtrlAltEqual);
        assert!(state.settings.keep_open);
        assert!(matches!(
            handle(&mut state, Event::FocusLost),
            Control::None
        ));
        assert!(state.app.is_visible());

        // Hotkey toggle still hides even when keep_open is enabled.
        assert!(matches!(handle(&mut state, Event::Toggle), Control::Hide));
        assert!(!state.app.is_visible());

        state.app.show();
        let _ = on_key(&mut state, Key::CtrlAltEqual);
        assert!(!state.settings.keep_open);
        assert!(matches!(
            handle(&mut state, Event::FocusLost),
            Control::Hide
        ));

        // Legacy Ctrl+Shift+P alias keeps working too.
        state.app.show();
        let _ = on_key(&mut state, Key::CtrlShiftP);
        assert!(state.settings.keep_open);
        let _ = on_key(&mut state, Key::CtrlShiftP);
        assert!(!state.settings.keep_open);

        // Settings always stays open on focus loss without mutating overlay.keep_open.
        open_settings_panel(&mut state);
        assert!(!state.settings.keep_open);
        assert!(matches!(
            handle(&mut state, Event::FocusLost),
            Control::None
        ));
        assert!(state.app.is_visible());
        assert_eq!(state.app.mode(), Mode::Settings);
        state.app.settings_closed();
        assert!(matches!(
            handle(&mut state, Event::FocusLost),
            Control::Hide
        ));

        // CAS keeps the bar open automatically while active when cas.keep_open is enabled (default).
        state.app.show();
        state.settings.calc_enabled = true;
        state.settings.cas_keep_open = true;
        state.app.clear_query();
        state.app.insert_str("2+2");
        sync_calc_state(&mut state);
        assert!(active_calc_sheet(&state).is_some());
        assert!(matches!(
            handle(&mut state, Event::FocusLost),
            Control::None
        ));
        assert!(state.app.is_visible());
        state.settings.cas_keep_open = false;
        assert!(matches!(
            handle(&mut state, Event::FocusLost),
            Control::Hide
        ));

        // Per-tab keep_open keeps the bar open only while that custom tab is active.
        state.app.show();
        state.app.clear_query();
        sync_calc_state(&mut state);
        let docs_idx = state.settings.tabs.len();
        state
            .settings
            .tabs
            .push(rgy_launcher::tabs::Tab::with("Docs", "ext:pdf").with_keep_open(true));
        let all_idx = state.settings.tabs.len();
        state
            .settings
            .tabs
            .push(rgy_launcher::tabs::Tab::with("All", ""));
        state.settings.tabs.select(docs_idx);
        assert!(matches!(
            handle(&mut state, Event::FocusLost),
            Control::None
        ));
        state.settings.tabs.select(all_idx);
        assert!(matches!(
            handle(&mut state, Event::FocusLost),
            Control::Hide
        ));
    }

    #[test]
    fn reopen_restores_slash_command_palette() {
        let (mut state, _) = recording();
        state.app.show();
        for c in "/settings".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(state.app.mode(), Mode::Palette);
        assert!(matches!(
            handle(&mut state, Event::FocusLost),
            Control::Hide
        ));
        assert_eq!(state.app.mode(), Mode::Hidden);

        let _ = handle(&mut state, Event::Toggle);
        assert_eq!(state.app.mode(), Mode::Palette);
        assert!(
            state
                .app
                .palette_rows()
                .iter()
                .any(|(cmd, _)| cmd == "/settings"),
            "expected /settings command row on reopen"
        );

        let _ = handle(&mut state, Event::FocusLost);
        let _ = handle(&mut state, Event::Show);
        assert_eq!(state.app.mode(), Mode::Palette);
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

        // Step `Setting::NewlineKey` to Enter: Ctrl+Enter opens, Shift+Enter reveals folder.
        let rows = state.settings.rows_with(state.app.advanced());
        let idx = rows
            .iter()
            .position(|s| *s == Setting::NewlineKey)
            .expect("Setting::NewlineKey present");
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::All);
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
        // Seed a row since the recording source didn't reply to the newline re-query.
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
        state.app.set_settings_category(SettingsCategory::All);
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
        state.app.set_settings_category(SettingsCategory::All);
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
        state.app.set_settings_category(SettingsCategory::All);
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

        // Stepping latency_display, spark_style, corners, hover_highlight, resize_hud flows straight into View.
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

        // Mouse::ResizeEnd persists left-edge horizontal anchor, and Mouse::ResizeReset restores the default width.
        let _ = handle(&mut state, Event::Mouse(Mouse::Resize { width: 820 }));
        assert_eq!(state.settings.overlay.width, 820);
        let _ = handle(
            &mut state,
            Event::Mouse(Mouse::ResizeEnd { across: Some(320) }),
        );
        assert_eq!(state.settings.overlay.x, 320);

        // A dragged window persists both anchor axes (I10).
        let _ = handle(
            &mut state,
            Event::Mouse(Mouse::Moved {
                across: Some(420),
                down: Some(250),
            }),
        );
        assert_eq!(state.settings.overlay.x, 420);
        assert_eq!(state.settings.overlay.y, 250);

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
        assert_eq!(state.app.settings_category(), SettingsCategory::General);
        assert!(active_settings_rows(&state).contains(&Setting::KeepOpen));

        // Plain letters when NOT filtering still close Settings and land in the search bar.
        let _ = on_key(&mut state, Key::Char('a'));
        assert_eq!(state.app.mode(), Mode::Typing);
        assert_eq!(state.app.query().text(), "a");

        // Reopen, cycle category with Tab / Shift+Tab / Mouse::SettingsTab.
        open_settings_panel(&mut state);
        let _ = on_key(&mut state, Key::Tab);
        assert_eq!(state.app.settings_category(), SettingsCategory::Appearance);
        let _ = on_key(&mut state, Key::ShiftTab);
        assert_eq!(state.app.settings_category(), SettingsCategory::General);
        assert!(active_settings_rows(&state).contains(&Setting::Language));
        let _ = handle(&mut state, Event::Mouse(Mouse::SettingsTab { index: 3 }));
        assert_eq!(state.app.settings_category(), SettingsCategory::Cas);
        let cas_rows = active_settings_rows(&state);
        assert_eq!(cas_rows.first(), Some(&Setting::Calculator));
        assert!(cas_rows.contains(&Setting::CasKeepOpen));
        let _ = handle(&mut state, Event::Mouse(Mouse::SettingsTab { index: 1 }));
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

        // Colorblind swatch picker (`/vision`) previews & commits personal swatch cleanly.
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

        // Suggest + Contrast over a dark backdrop while already wearing dark WARM recommends a light theme; view shows the banner.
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

        // Typing a non-matching filter in VisionColor keeps Mode::Palette open and shows the filter query, and Backspace recovers matching swatches cleanly.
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

    #[test]
    fn hotkey_presets_cycle_preserve_combo_and_picker_accepts_custom() {
        let (mut state, _asked) = recording();
        state.app.open_settings();
        let rows = active_settings_rows(&state);
        let hk_idx = rows.iter().position(|s| *s == Setting::Hotkey).unwrap();
        let win_idx = rows
            .iter()
            .position(|s| *s == Setting::HotkeyWindow)
            .unwrap();

        // Stepping HotkeyWindow while Alt+Space is active leaves Alt+Space untouched.
        state.app.settings_select(win_idx, rows.len());
        let _ = on_key(&mut state, Key::Right);
        assert_eq!(state.settings.overlay.hotkey, Hotkey::default());

        // Stepping Hotkey forward visits all presets and wraps back to Alt+Space.
        state.app.settings_select(hk_idx, rows.len());
        for preset in &HOTKEY_PRESETS[1..] {
            let _ = on_key(&mut state, Key::Right);
            assert_eq!(state.settings.overlay.hotkey, preset.hotkey);
        }
        let _ = on_key(&mut state, Key::Right);
        assert_eq!(state.settings.overlay.hotkey, Hotkey::default());

        // Enter opens PaletteKind::Hotkey with all presets; Esc cancels cleanly.
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.app.mode(), Mode::Palette);
        assert_eq!(state.palette_kind, Some(PaletteKind::Hotkey));
        assert_eq!(state.app.palette_rows().len(), HOTKEY_PRESETS.len() + 1);
        assert_eq!(state.app.palette_rows()[0].1, "__record__");
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(state.settings.overlay.hotkey, Hotkey::default());

        // Typing a custom combo offers a Custom row and Enter applies it.
        state.app.open_settings();
        state.app.settings_select(hk_idx, rows.len());
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.app.mode(), Mode::Palette);
        assert_eq!(state.palette_kind, Some(PaletteKind::Hotkey));
        for c in "ctrl+alt+k".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert!(
            state
                .app
                .palette_rows()
                .iter()
                .any(|(label, val)| label.starts_with("Custom") && val == "combo ctrl+alt+k")
        );
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(
            state.settings.overlay.hotkey,
            Hotkey::parse("combo ctrl+alt+k").unwrap()
        );
    }

    #[test]
    fn slash_is_primary_command_prefix_paths_stay_browse_and_gt_alias_works() {
        let (mut state, _asked) = recording();
        state.app.show();

        // Bare `/` opens command palette with `/`-prefixed entries.
        let _ = on_key(&mut state, Key::Char('/'));
        assert_eq!(state.app.mode(), Mode::Palette);
        assert_eq!(state.palette_kind, Some(PaletteKind::Command('/')));
        assert!(
            state
                .app
                .palette_rows()
                .iter()
                .any(|(name, _)| name == "/settings")
        );

        // Selecting `/settings` inserts `/settings` (not `>settings`) and opens Settings.
        let idx = state
            .app
            .palette_rows()
            .iter()
            .position(|(name, _)| name == "/settings")
            .unwrap();
        state.app.palette_select(idx);
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.app.query().text(), "/settings");
        assert_eq!(state.app.mode(), Mode::Settings);

        // `/set` + Tab completes to `/settings`.
        state.app.settings_closed();
        state.app.clear_query();
        for c in "/set".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Tab);
        assert_eq!(state.app.query().text(), "/settings");

        // Unix absolute paths containing a second `/` are NOT commands.
        state.app.clear_query();
        for c in "/home/dana".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert!(!state.app.is_command());

        // Legacy `>settings` alias still works.
        state.app.clear_query();
        for c in ">settings".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert!(state.app.is_command());
        assert_eq!(state.app.command(), Some(Action::Settings));
    }

    #[test]
    fn max_results_setting_raises_query_limit_and_status_threshold() {
        struct LimitRecorder {
            limits: Rc<RefCell<Vec<usize>>>,
        }
        impl WindowSource for LimitRecorder {
            fn set_session(&mut self, _id: u64) {}
            fn ask_who(&mut self) -> bool {
                true
            }
            fn ask_composed(
                &mut self,
                _composed: &rgy_launcher::tabs::Composed,
                limit: usize,
                _generation: u64,
                _stars: Vec<String>,
            ) -> bool {
                self.limits.borrow_mut().push(limit);
                true
            }
            fn take(&mut self) -> Option<Reply> {
                None
            }
        }

        let limits = Rc::new(RefCell::new(Vec::new()));
        let (mut state, _) = recording();
        state.source = Box::new(LimitRecorder {
            limits: Rc::clone(&limits),
        });

        // Default query asks for 200 (not hardcoded 50).
        for c in "report".chars() {
            let _ = on_key(&mut state, Key::Char(c));
            state.in_flight = false;
        }
        assert!(ask_the_question(&mut state).is_none());
        assert_eq!(limits.borrow().last().copied(), Some(200));

        // At limit 200, 200 matches says "shown · there are more".
        let mut answer_200 = Answer::empty();
        for i in 0..200 {
            answer_200.paths.push(format!("C:/a/{i}.txt"));
            answer_200.spans.push(Vec::new());
            answer_200.folders.push(false);
        }
        state.rows_query = Some("report".to_string());
        apply(&mut state, answer_200);
        assert!(status_line(&state).contains("200 shown · there are more"));

        // Stepping Setting::MaxResults raises the limit to 500 and re-asks the source.
        state.in_flight = false;
        state.app.set_settings_category(SettingsCategory::Search);
        let count = active_settings_rows(&state).len();
        let idx = active_settings_rows(&state)
            .iter()
            .position(|s| *s == Setting::MaxResults)
            .expect("Setting::MaxResults present");
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::Search);
        state.app.set_settings_rows(count);
        state.app.settings_select(idx, count);
        adjust_setting(&mut state, 1);
        assert_eq!(state.settings.max_results, 500);
        assert_eq!(limits.borrow().last().copied(), Some(500));

        // Now 200 matches is a complete answer; 500 matches says "shown · there are more".
        assert!(status_line(&state).contains("200 results"));
        let mut answer_500 = Answer::empty();
        for i in 0..500 {
            answer_500.paths.push(format!("C:/a/{i}.txt"));
            answer_500.spans.push(Vec::new());
            answer_500.folders.push(false);
        }
        apply(&mut state, answer_500);
        assert!(status_line(&state).contains("500 shown · there are more"));
    }

    #[test]
    fn numeric_settings_edit_inline_and_adapter_policy_steps() {
        let (mut state, _) = recording();
        state.app.set_settings_category(SettingsCategory::Search);
        let count = active_settings_rows(&state).len();
        let max_idx = active_settings_rows(&state)
            .iter()
            .position(|s| *s == Setting::MaxResults)
            .expect("Setting::MaxResults");
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::Search);
        state.app.set_settings_rows(count);
        state.app.settings_select(max_idx, count);
        let _ = on_key(&mut state, Key::Enter);
        assert!(state.editing.is_some());
        for c in "750".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Enter);
        assert!(state.editing.is_none());
        assert_eq!(state.settings.max_results, 750);

        let pol_idx = active_settings_rows(&state)
            .iter()
            .position(|s| *s == Setting::AdapterPolicy)
            .expect("Setting::AdapterPolicy");
        state.app.settings_select(pol_idx, count);
        adjust_setting(&mut state, 1);
        assert_eq!(
            state.settings.adapter_policy,
            rgy_launcher::AdapterPolicy::Render
        );
    }

    #[test]
    fn preview_find_doctor_adapters_quick_pills_and_hotkey_capture_work() {
        let (mut state, _) = recording();
        state.app.show();
        // /doctor and /adapters populate Preview panels directly.
        let _ = run_action(&mut state, Action::Doctor);
        assert!(state.app.preview().is_some());
        let _ = run_action(&mut state, Action::Adapters);
        assert!(
            state
                .app
                .preview()
                .unwrap()
                .lines
                .iter()
                .any(|l| l.contains("registered:"))
        );

        // Ctrl+F activates in-preview find; Esc exits find while keeping preview open.
        let _ = on_key(&mut state, Key::CtrlF);
        assert!(state.app.preview().unwrap().find_active);
        for c in "policy".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert!(!state.app.preview().unwrap().find_hits.is_empty());
        let _ = on_key(&mut state, Key::Esc);
        assert!(state.app.preview().is_some());
        assert!(!state.app.preview().unwrap().find_active);

        // Physical hotkey capture accepts RawCombo and updates hotkey.
        state.capturing_hotkey = true;
        let _ = on_key(
            &mut state,
            Key::RawCombo {
                modifiers: rgy_launcher::settings::mods::CONTROL
                    | rgy_launcher::settings::mods::ALT,
                key: b'K' as u32,
            },
        );
        assert!(!state.capturing_hotkey);
        assert_eq!(
            state.settings.overlay.hotkey,
            Hotkey::Combo {
                modifiers: rgy_launcher::settings::mods::CONTROL
                    | rgy_launcher::settings::mods::ALT,
                key: b'K' as u32,
            }
        );

        // Quick-action pills open Settings and cycle mode.
        let _ = on_mouse(&mut state, Mouse::QuickSettings);
        assert_eq!(state.app.mode(), Mode::Settings);
        state.app.settings_closed();
        let _ = on_mouse(&mut state, Mouse::QuickMode);
        assert!(!state.app.query().text().is_empty());
    }

    #[test]
    fn rgxy_calculator_autodetect_toggle_multiline_ans_and_selectable_results_box_work() {
        let (mut state, asked) = recording();
        state.app.show();

        // 1. Auto-detect without `=` prefix + multi-line `ans` workflow.
        for c in "1 + 1".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(
            view(&state)
                .calc_pane
                .expect("RGXY Calculator pane visible")
                .results_box
                .text(),
            "2"
        );
        asked.borrow_mut().clear();
        let _ = on_key(&mut state, Key::Enter);
        for c in "ans * 5".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let pane = view(&state)
            .calc_pane
            .expect("RGXY Calculator pane visible");
        assert_eq!(pane.results_box.text(), "2\n10");
        assert!(
            asked.borrow().is_empty(),
            "active RGXY Calculator sheet must not query daemon"
        );

        // Shift+Enter inserts a newline while a numeric result is active (both from input and when focus is inside the selectable results box after Tab).
        let _ = on_key(&mut state, Key::ShiftEnter);
        assert_eq!(state.app.query().text(), "1 + 1\nans * 5\n");
        let _ = on_key(&mut state, Key::Tab);
        assert!(state.calc_results_focused);
        let _ = on_key(&mut state, Key::ShiftEnter);
        assert!(!state.calc_results_focused);
        assert_eq!(state.app.query().text(), "1 + 1\nans * 5\n\n");

        // Exact user flow: Shift+Enter -> `2+2` on line 2 -> Up -> `1+2+` on line 1.
        state.app.clear_query();
        state.in_flight = false;
        let _ = on_key(&mut state, Key::ShiftEnter);
        for c in "2+2".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(
            view(&state)
                .calc_pane
                .expect("line 2 calc")
                .results_box
                .text(),
            "\n4"
        );
        let _ = on_key(&mut state, Key::Up);
        let _ = on_key(&mut state, Key::Char('1'));
        assert_eq!(
            view(&state)
                .calc_pane
                .expect("1\\n2+2 keeps calc")
                .results_box
                .text(),
            "1\n4"
        );
        let _ = on_key(&mut state, Key::Char('+'));
        assert_eq!(
            view(&state)
                .calc_pane
                .expect("1+\\n2+2 continues")
                .results_box
                .text(),
            "\n5"
        );
        let _ = on_key(&mut state, Key::Char('2'));
        assert_eq!(
            view(&state)
                .calc_pane
                .expect("1+2\\n2+2")
                .results_box
                .text(),
            "3\n4"
        );
        let _ = on_key(&mut state, Key::Char('+'));
        assert_eq!(
            view(&state)
                .calc_pane
                .expect("1+2+\\n2+2 continues")
                .results_box
                .text(),
            "\n7"
        );

        // 2. Non-interference: bare numbers, dates, and filenames query the source.
        state.app.clear_query();
        for sample in ["2026", "2026-12-18", "main.rs"] {
            state.app.clear_query();
            state.in_flight = false;
            asked.borrow_mut().clear();
            for c in sample.chars() {
                let _ = on_key(&mut state, Key::Char(c));
            }
            assert!(
                view(&state).calc_pane.is_none(),
                "{sample} must not trigger calc pane"
            );
            assert!(
                !asked.borrow().is_empty(),
                "{sample} must search files normally"
            );
        }

        // 3. Mouse drag + Tab keyboard selection inside the results box.
        state.app.clear_query();
        for c in "10 + 2".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::Enter);
        for c in "ans * 3".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(state.calc_results_box.text(), "12\n36");
        let _ = on_mouse(
            &mut state,
            Mouse::CalcResult {
                index: 0,
                extend: false,
            },
        );
        assert!(state.calc_results_focused);
        let _ = on_mouse(&mut state, Mouse::CalcResultDrag { index: 2 });
        assert_eq!(state.calc_results_box.selected(), Some("12"));

        // `Tab` switches focus back to expression input; `Tab` again enters results and `Ctrl+A` selects all.
        let _ = on_key(&mut state, Key::Tab);
        assert!(!state.calc_results_focused);
        let _ = on_key(&mut state, Key::Tab);
        assert!(state.calc_results_focused);
        let _ = on_key(&mut state, Key::CtrlA);
        assert_eq!(state.calc_results_box.selected(), Some("12\n36"));

        // 4. Disabling `Setting::Calculator` turns off auto-detection and routes `1 + 1` to search.
        state.app.set_settings_category(SettingsCategory::Cas);
        let rows = active_settings_rows(&state);
        let calc_idx = rows
            .iter()
            .position(|s| *s == Setting::Calculator)
            .expect("Setting::Calculator present");
        state.app.open_settings();
        state.app.set_settings_category(SettingsCategory::Cas);
        state.app.set_settings_rows(rows.len());
        state.app.settings_select(calc_idx, rows.len());
        adjust_setting(&mut state, 1);
        assert!(!state.settings.calc_enabled);
        state.app.settings_closed();
        state.app.clear_query();
        state.in_flight = false;
        asked.borrow_mut().clear();
        for c in "1 + 1".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert!(view(&state).calc_pane.is_none());
        assert!(!asked.borrow().is_empty());
    }

    #[test]
    fn rgxy_calculator_shows_side_by_side_when_files_match_query() {
        let (mut state, asked) = recording();
        let opened = Rc::new(RefCell::new(Vec::new()));
        let opened_ref = Rc::clone(&opened);
        state.open = Box::new(move |path: &str| {
            opened_ref.borrow_mut().push(path.to_string());
            Ok(())
        });
        state.app.show();
        let folder = r"C:\Users\danalec\AppData\Local\Temp\winget-fork\manifests\b\BellSoft\LibericaJRE\25\Full\25+37";

        for c in "25+37".chars() {
            state.in_flight = false;
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert!(
            asked.borrow().iter().any(|q| q == "25+37"),
            "single-line unprefixed calc must still query matching files/folders: {:?}",
            asked.borrow()
        );
        state.app.set_results(vec![Row::new(folder.to_string(), 0)]);
        assert!(is_calc_split_active(&state));
        let v = view(&state);
        assert_eq!(v.rows.len(), 1);
        assert_eq!(v.rows[0].path, folder);
        assert_eq!(
            v.calc_pane.expect("side-by-side calc").results_box.text(),
            "62"
        );

        // Enter opens the matching folder instead of trapping the user in the calculator.
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(*opened.borrow(), vec![folder.to_string()]);

        // Shift+Enter transitions immediately into exclusive multi-line calculator mode.
        let _ = on_key(&mut state, Key::ShiftEnter);
        assert!(is_calc_exclusive(&state));
        assert!(view(&state).rows.is_empty());
        assert!(view(&state).calc_pane.is_some());

        // Explicit `= 25+37` skips file search and opens full-width calculator immediately.
        state.app.clear_query();
        state.in_flight = false;
        asked.borrow_mut().clear();
        for c in "= 25+37".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert!(is_calc_exclusive(&state));
        assert!(asked.borrow().is_empty());
        assert_eq!(
            view(&state)
                .calc_pane
                .expect("explicit calc")
                .results_box
                .text(),
            "62"
        );
    }

    #[test]
    fn rgxy_calculator_decimal_follows_tab_language_and_settings_override() {
        use rgy_launcher::DecimalPoint;
        use rgy_launcher::lang_pref::LangOrder;
        use rgy_launcher::tabs::Tab;

        let (mut state, _asked) = recording();
        state.app.show();
        state.lang = Lang::English;
        let tabs = rgy_launcher::tabs::Tabs::of([
            Tab::with("PT", "").with_lang_order(LangOrder::parse("pt-BR")),
            Tab::with("EN", "").with_lang_order(LangOrder::parse("en")),
        ]);
        state.app.set_tabs(tabs);
        state.app.set_tab_keep_query(false);
        state.app.select_tab(0);
        state.settings.calc_decimal = DecimalPoint::Auto;

        // Portuguese tab uses comma decimal automatically.
        state.app.clear_query();
        for c in "10 / 4".chars() {
            state.in_flight = false;
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(view(&state).calc_pane.unwrap().results_box.text(), "2,5");
        state.app.clear_query();
        for c in "1,5 + 2,5".chars() {
            state.in_flight = false;
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(view(&state).calc_pane.unwrap().results_box.text(), "4");

        // Switching to the English tab switches to dot decimal automatically.
        state.app.clear_query();
        state.app.select_tab(1);
        for c in "10 / 4".chars() {
            state.in_flight = false;
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(view(&state).calc_pane.unwrap().results_box.text(), "2.5");

        // Settings override disables language-based decimal selection.
        state.app.select_tab(0);
        state.settings.calc_decimal = DecimalPoint::Dot;
        sync_calc_state(&mut state);
        assert_eq!(view(&state).calc_pane.unwrap().results_box.text(), "2.5");

        state.app.select_tab(1);
        state.settings.calc_decimal = DecimalPoint::Comma;
        sync_calc_state(&mut state);
        assert_eq!(view(&state).calc_pane.unwrap().results_box.text(), "2,5");
    }

    #[test]
    fn new_tab_tab_accepts_filter_ignores_double_click_and_field_click() {
        let (mut state, _asked) = recording();
        state.app.show();
        for c in "hello".chars() {
            state.in_flight = false;
            let _ = on_key(&mut state, Key::Char(c));
        }
        let caret_before = state.app.query().caret();

        let _ = handle(&mut state, Event::Mouse(Mouse::NewTab));
        // Clicking the main search bar while NewTab is open does not move its caret.
        let _ = handle(
            &mut state,
            Event::Mouse(Mouse::Field {
                index: 1,
                extend: false,
            }),
        );
        assert_eq!(state.app.query().caret(), caret_before);

        // Tab accepts highlighted `ext:` instead of jumping to languages, letting user type `pdf`.
        let _ = on_key(&mut state, Key::Tab);
        let _ = on_key(&mut state, Key::Down);
        assert_eq!(state.app.new_tab().marked(), Some(0));
        let _ = on_key(&mut state, Key::Tab);
        assert_eq!(state.app.new_tab().field(), rgy_launcher::Field::Filters);
        assert_eq!(state.app.new_tab().filters(), "ext:");
        for c in "pdf".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        assert_eq!(state.app.new_tab().filters(), "ext:pdf");

        // Double-clicking a suggestion row (Click + DoubleClick) must not auto-accept a second row.
        state.app.new_tab_mut().clear_field();
        for c in "ty".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let top = state.app.layout().list_top() + rgy_launcher::layout::PANEL_INSET;
        let row_y = top + 3 * state.app.layout().row_height + 2;
        let _ = handle(&mut state, Event::Mouse(Mouse::Click { x: 100, y: row_y }));
        let _ = handle(
            &mut state,
            Event::Mouse(Mouse::DoubleClick { x: 100, y: row_y }),
        );
        assert_eq!(state.app.new_tab().filters(), "type:");
    }

    #[test]
    fn paste_multiline_comma_decimal_and_tab_indented_calc_sheets() {
        use rgy_launcher::DecimalPoint;
        use rgy_launcher::lang_pref::LangOrder;
        use rgy_launcher::tabs::Tab;

        let (mut state, _asked) = recording();
        state.app.show();
        state.lang = Lang::English;
        state.app.set_tabs(rgy_launcher::tabs::Tabs::of([
            Tab::with("PT", "").with_lang_order(LangOrder::parse("pt-BR"))
        ]));
        state.app.select_tab(0);
        state.settings.calc_decimal = DecimalPoint::Auto;

        // 1. Pasting comma-decimal multi-line calc into an empty bar preserves newlines.
        let simple = "taxa = 0,15\ntaxa * 2";
        assert!(paste(&mut state, actions::Clipboard::Text(simple.into())));
        sync_calc_state(&mut state);
        assert_eq!(state.app.query().text(), simple);
        assert_eq!(
            view(&state).calc_pane.unwrap().results_box.text(),
            "0,15\n0,3"
        );

        // 2. Replacing existing text via Ctrl+A + paste with function composition works.
        let _ = on_key(&mut state, Key::CtrlA);
        let composed = "taxa = 0,15\ndesc(x) = x * 0,9\npreco_final(v) = desc(v) * (1 + taxa)\npreco_final(200)";
        assert!(paste(&mut state, actions::Clipboard::Text(composed.into())));
        sync_calc_state(&mut state);
        assert_eq!(state.app.query().text(), composed);
        assert_eq!(
            view(&state).calc_pane.unwrap().results_box.text(),
            "0,15\nƒ(x)\nƒ(v)\n207"
        );

        // 3. Pasting a tab-indented multi-line function expands leading tabs to spaces.
        state.app.clear_query();
        let indented = "h(x) =\n\tt = x * 3\n\tt + 2\nh(5)";
        assert!(paste(&mut state, actions::Clipboard::Text(indented.into())));
        sync_calc_state(&mut state);
        assert_eq!(
            view(&state).calc_pane.unwrap().results_box.text(),
            "ƒ(x)\n\n\n17"
        );
    }

    #[test]
    fn calc_auto_indent_prelude_active_line_and_diagnostics_in_gui() {
        let (mut state, _asked) = recording();
        state.app.show();
        state.calc_prelude = String::from("iva = 0.2\ncom_iva(v) = v * (1 + iva)\n");

        // Prelude function works on line 1 without `=`.
        for c in "com_iva(250)".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let pane = view(&state).calc_pane.expect("prelude active calc pane");
        assert_eq!(pane.results_box.text(), "300");
        assert_eq!(pane.active_line, 0);

        // Auto-indent inserts two spaces after `{` on Enter inside a calc sheet.
        state.app.clear_query();
        for c in "=f(x) = {".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::ShiftEnter);
        assert_eq!(state.app.query().text(), "=f(x) = {\n  ");

        // Active-line diagnostic surfaces in the calc footer when the caret is on a broken line.
        state.app.clear_query();
        for c in "=10 / 0".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let err_pane = view(&state).calc_pane.expect("diagnostic calc pane");
        assert!(
            err_pane.footer.contains("div/0"),
            "expected div/0 in footer: {}",
            err_pane.footer
        );
    }

    #[test]
    fn tab_menu_uses_slash_commands_and_new_tab_surfaces_filter_warning_and_badges() {
        let (mut state, _asked) = recording();
        state.app.show();
        let _ = open_tab_menu(&mut state, 0);
        let hints: Vec<&str> = state
            .app
            .palette_rows()
            .iter()
            .map(|(_, h)| h.as_str())
            .collect();
        assert!(hints.contains(&"/edit-tab"), "{hints:?}");
        assert!(hints.contains(&"/dup-tab"), "{hints:?}");
        assert!(hints.contains(&"/pin-tab"), "{hints:?}");
        assert!(hints.contains(&"/close-other-tabs"), "{hints:?}");
        assert!(hints.iter().all(|h| !h.starts_with('>')), "{hints:?}");

        state.app.close_palette();
        state.app.open_new_tab();
        let _ = on_key(&mut state, Key::Tab);
        for c in "ex:pdf".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let _ = on_key(&mut state, Key::AltP);
        let _ = on_key(&mut state, Key::AltM);
        let status = status_line(&state);
        assert!(status.contains("ext:"), "expected typo warning: {status}");
        assert!(status.contains("pinned"), "expected pinned badge: {status}");
    }

    #[test]
    fn outline_preview_enter_jumps_to_content_tab_at_section_line() {
        let (mut state, _asked) = recording();
        state.app.show();
        state.preview_path = Some(String::from("sample.rs"));
        state.preview_tab = rgy_launcher::PreviewTab::Outline;
        state.app.set_preview(Preview {
            title: String::from("sample.rs"),
            lines: vec![
                String::from("Outline: sample.rs"),
                String::from("  L42: [fn] pub fn hello()"),
            ],
            start_line: 1,
            tab: rgy_launcher::PreviewTab::Outline,
            ..Preview::default()
        });
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.preview_tab, rgy_launcher::PreviewTab::Content);
    }

    #[test]
    fn tabfilter_open_imports_new_tab_and_alerts_with_duplicate_option_when_existing() {
        let dir = std::env::temp_dir().join(format!(
            "rgy-gui-tabfilter-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let tab = rgy_launcher::tabs::Tab::with("PDFs Recentes", "ext:pdf mtime:<7d")
            .with_mode(Some(SearchMode::Content));
        let tf_path = crate::tabfilter_store::export_tab(&dir.join("pdfs.tabfilter"), &tab)
            .expect("export tabfilter");
        let tf_str = tf_path.to_string_lossy().into_owned();

        let (mut state, _asked) = recording();
        assert_eq!(state.settings.tabs.len(), 1);

        // 1. First open: adds and selects the new tab directly.
        let _ = handle(&mut state, Event::OpenTabFilter(tf_str.clone()));
        assert_eq!(state.settings.tabs.len(), 2);
        assert_eq!(state.settings.tabs.current().label, "PDFs Recentes");
        assert_eq!(state.settings.tabs.current().filters, "ext:pdf mtime:<7d");
        assert_eq!(state.palette_kind, None);

        // 2. Second open of the same .tabfilter: alerts and opens conflict palette.
        let _ = handle(&mut state, Event::OpenTabFilter(tf_str.clone()));
        assert_eq!(state.settings.tabs.len(), 2, "not added silently");
        assert_eq!(state.palette_kind, Some(PaletteKind::TabImportConflict));
        assert!(
            state
                .note
                .as_deref()
                .is_some_and(|n| n.contains("PDFs Recentes")),
            "alert must identify colliding tab: {:?}",
            state.note
        );

        // First choice is "Add as duplicate" -> Enter adds a duplicate cleanly.
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.settings.tabs.len(), 3);
        assert_eq!(state.settings.tabs.current().label, "PDFs Recentes (2)");
        assert_eq!(state.settings.tabs.current().filters, "ext:pdf mtime:<7d");
        assert_eq!(state.palette_kind, None);

        // 3. Dropping a .tabfilter file triggers the same import + duplicate alert flow.
        let _ = handle(&mut state, Event::DropPath(tf_str.clone()));
        assert_eq!(state.palette_kind, Some(PaletteKind::TabImportConflict));
        // Second choice is "Switch to existing tab" -> Down + Enter switches without adding.
        let _ = on_key(&mut state, Key::Down);
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.settings.tabs.len(), 3);
        assert_eq!(state.settings.tabs.current().label, "PDFs Recentes");

        // 4. TabMenu includes /export-tab, /import-tab, copy/export/profile/project shortcuts.
        let _ = open_tab_menu(&mut state, 1);
        let hints: Vec<&str> = state
            .app
            .palette_rows()
            .iter()
            .map(|(_, h)| h.as_str())
            .collect();
        assert!(hints.contains(&"/export-tab"), "{hints:?}");
        assert!(hints.contains(&"/import-tab"), "{hints:?}");
        assert!(hints.contains(&"/export-all-tabs"), "{hints:?}");
        assert!(hints.contains(&"/copy-tab"), "{hints:?}");
        assert!(hints.contains(&"/tab-profile"), "{hints:?}");
        assert!(hints.contains(&"/project-tabs"), "{hints:?}");
        state.app.close_palette();
        state.palette_kind = None;

        // 5. External rgxy:// link requires explicit confirmation before adding a tab.
        let count_before = state.settings.tabs.len();
        let uri = "rgxy://tabfilter?v=1&label=SharedURI&filters=ext%3Ars";
        let _ = handle(&mut state, Event::OpenTabFilter(uri.to_string()));
        assert_eq!(state.settings.tabs.len(), count_before);
        assert_eq!(state.palette_kind, Some(PaletteKind::TabUriConfirm));
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.settings.tabs.len(), count_before + 1);
        assert_eq!(state.settings.tabs.current().label, "SharedURI");

        // 6. Multi-tab .tabpack batch summary palette and library-only install.
        let p_pack = crate::tabfilter_store::export_all_tabs(
            &dir.join("team.tabpack"),
            &[
                rgy_launcher::tabs::Tab::with("BatchOne", "ext:toml"),
                rgy_launcher::tabs::Tab::with("SharedURI", "ext:rs"),
            ],
            None,
        )
        .expect("export team pack");
        let _ = handle(
            &mut state,
            Event::DropPaths(vec![p_pack.to_string_lossy().into_owned()]),
        );
        assert_eq!(state.palette_kind, Some(PaletteKind::TabBatchImport));
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.settings.tabs.len(), count_before + 2);
        assert!(
            state
                .settings
                .tabs
                .all()
                .iter()
                .any(|t| t.label == "BatchOne")
        );

        // 7. Live PreviewCount updates NewTab status badge without touching query search.
        open_new_tab_dialog(&mut state);
        let _ = on_key(&mut state, Key::Tab);
        for c in "ext:rs".chars() {
            let _ = on_key(&mut state, Key::Char(c));
        }
        let tok = state.tab_preview_token;
        assert!(tok > 0);
        let _ = apply_one(
            &mut state,
            Reply::PreviewCount {
                token: tok,
                count: 42,
            },
        );
        let status = status_line(&state);
        assert!(status.contains("42"), "{status}");

        // 8. Sequential Event::OpenTabFilter arrivals queue instead of clobbering active confirm.
        state.app.new_tab_closed();
        let u1 = "rgxy://tabfilter?v=1&label=FirstURI&filters=ext%3Amd";
        let u2 = "rgxy://tabfilter?v=1&label=SecondURI&filters=ext%3Atxt";
        let _ = handle(&mut state, Event::OpenTabFilter(u1.to_string()));
        let _ = handle(&mut state, Event::OpenTabFilter(u2.to_string()));
        assert_eq!(state.palette_kind, Some(PaletteKind::TabUriConfirm));
        assert_eq!(
            state
                .pending_uri_import
                .as_ref()
                .map(|p| p.tab.label.as_str()),
            Some("FirstURI")
        );
        assert_eq!(state.pending_tab_imports.len(), 1);
        let _ = on_key(&mut state, Key::Enter);
        // Confirming FirstURI inserts it and drains SecondURI into its own confirmation prompt.
        assert_eq!(state.palette_kind, Some(PaletteKind::TabUriConfirm));
        assert_eq!(
            state
                .pending_uri_import
                .as_ref()
                .map(|p| p.tab.label.as_str()),
            Some("SecondURI")
        );
        let _ = on_key(&mut state, Key::Esc);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cas_font_palette_previews_filters_reverts_and_commits() {
        let (mut state, _asked) = recording();
        state.system_fonts = Some(vec![
            crate::system_fonts::SystemFont {
                name: "Consolas".to_string(),
                mono: true,
            },
            crate::system_fonts::SystemFont {
                name: "JetBrains Mono".to_string(),
                mono: true,
            },
            crate::system_fonts::SystemFont {
                name: "Segoe UI".to_string(),
                mono: false,
            },
        ]);
        state.settings.cas_font = "inherit".to_string();
        open_cas_font_palette(&mut state);
        assert_eq!(state.palette_kind, Some(PaletteKind::CasFont));

        // Moving down live-previews the highlighted font.
        let _ = on_key(&mut state, Key::Down);
        assert_eq!(state.settings.cas_font, "Consolas");

        // Esc reverts the preview back to the original setting.
        let _ = on_key(&mut state, Key::Esc);
        assert_eq!(state.settings.cas_font, "inherit");

        // Typing filters and highlights the matching row; Enter commits it.
        open_cas_font_palette(&mut state);
        let _ = on_key(&mut state, Key::Char('j'));
        let _ = on_key(&mut state, Key::Char('e'));
        let _ = on_key(&mut state, Key::Char('t'));
        // First row is custom "jet"; second is "JetBrains Mono".
        let _ = on_key(&mut state, Key::Down);
        assert_eq!(state.settings.cas_font, "JetBrains Mono");
        let _ = on_key(&mut state, Key::Enter);
        assert_eq!(state.settings.cas_font, "JetBrains Mono");
        assert!(state.cas_font_preview_origin.is_none());
    }

    #[test]
    fn the_status_and_rgy_commands_answer_in_the_window() {
        let (mut state, _asked) = recording();
        state.app.show();
        let _ = run_action(&mut state, Action::Status);
        let preview = state.app.preview().expect("the status panel is there");
        assert_eq!(
            preview.title,
            rgy_launcher::text::action_status_label(state.lang)
        );
        let text = preview.lines.join("\n");
        assert!(text.contains("index:"), "{text}");
        assert!(text.contains("daemon:"), "{text}");

        state.app.insert_str("/rgy");
        let _ = run_action(&mut state, Action::Rgy);
        assert!(
            state.app.warnings().iter().any(|w| w.contains("arguments")),
            "{:?}",
            state.app.warnings()
        );
    }
}
