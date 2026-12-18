// SPDX-License-Identifier: Apache-2.0

//! The launcher's state.
//!
//! What the window is showing, what the user has typed, which result is
//! selected, and what the daemon is being asked. It is the whole of the
//! launcher's behaviour that is not a platform call — and a platform call
//! is a window, a font, a key and a file.
//!
//! The state machine has three shapes, and they are the three things the
//! launcher can be:
//!
//! | mode | what is on the screen |
//! |---|---|
//! | `Hidden` | nothing; the launcher is resident and waiting |
//! | `Typing` | the input field, and the results under it |
//! | `Menu` | the actions of the selected result |
//!
//! The results are the **last** answer's until a new one arrives: the list
//! is not emptied on a keystroke. A launcher that blanks the list on every
//! keystroke is a launcher that flickers.
//!
//! The preview is not a mode either: it is a panel **over** the results,
//! and it can be there while the user is still typing. Esc closes it, and
//! then closes the window.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::actions::Action;
use crate::commands;
use crate::hotkey::DoubleCtrl;
use crate::layout::{Layout, SIDE_BAR_WIDTH};
use crate::queries::Queries;
use crate::query::Query;
use crate::results::{Results, Row};
use crate::stars::Stars;
use crate::tabs::Tabs;

/// How many rows the wheel moves the selection by for one notch.
///
/// Three rows is a step a user can follow: one row a notch is a list that
/// crawls under a wheel, and a page a notch skips past what was looked for.
pub const WHEEL_ROWS: i32 = 3;

/// What is under a point of the window.
///
/// The point is in the model's units, from the window's top-left corner.
/// The question is the model's because the geometry is: the picture draws
/// where the layout says, and a hit decided in each picture would be a
/// hit that could land beside what that picture drew.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// The row at this index in the whole list.
    Row(usize),
    /// The action at this index of the menu's list.
    Action(usize),
    /// A row in an active overlay panel (`Settings`, `Help`, `NewTab`,
    /// `Context`, or `Palette`), indexed across the full panel list.
    PanelRow(usize),
    /// The field, the margins, or a preview panel.
    Nothing,
}

/// How many rows the window shows at the very most, however tall the screen.
///
/// The ceiling of [`rows_that_fit`]. A list that filled a tall screen would
/// be a list nobody scans to the bottom of, and the arrow keys scroll the
/// rest; thirty rows are two and a half screens of the default, and they
/// are what a 1440p screen has room for below the field.
pub const MAX_VISIBLE_ROWS: usize = 30;

/// How many rows the window shows when the host has not said otherwise.
///
/// The window's height is computed from the rows, so a list of fifty
/// rows on a 1080p screen puts half of it under the bottom of the
/// screen — the row the user is navigating with the arrow keys included.
/// Twelve rows are 408 pixels of list and 76 of chrome: 484 pixels,
/// which fits on the smallest laptop screen there is with room to
/// spare, and which is less than half of a 1080p one.
///
/// The host knows the screen and the model does not, so the host can say
/// another number with [`App::set_visible_rows`].
pub const DEFAULT_VISIBLE_ROWS: usize = 12;

/// The height of the strip of tabs, in the model's units.
///
/// One line of labels and the margin under it. It is the geometry's own
/// number so the two backends draw the same strip and the model's hit-test
/// agrees with both.
pub const TAB_STRIP_HEIGHT: u32 = 26;

/// How many rows of the launcher's geometry fit in the height it is given.
///
/// The window's chrome — the field, the padding and the border — is what
/// is left over, and the rest is rows. The host knows the height the window
/// can use and the model knows the height of a row, and this is where the
/// two meet.
///
/// That height is not the whole of the work area: the host hands this the
/// room the window can actually occupy (see [`room_below_anchor`]). The
/// window does not start at the top of the area, and a clipped window
/// cannot show rows the model counted for a taller one.
///
/// A screen too short for the window still gets a row: a window that
/// shows nothing cannot show the selection either.
///
/// The screen decides how many rows there is room for, up to
/// [`MAX_VISIBLE_ROWS`]: a launcher that shows every result the daemon has
/// is a launcher that fills the screen, and the list scrolls with the
/// arrow keys anyway. It used to stop at [`DEFAULT_VISIBLE_ROWS`] however
/// tall the screen was — twelve rows on a 1440p display, and two thirds of
/// the screen empty under them.
pub fn rows_that_fit(screen_height: u32) -> usize {
    let layout = Layout::default();
    let room = screen_height.saturating_sub(layout.height());
    (room / layout.row_height).clamp(1, MAX_VISIBLE_ROWS as u32) as usize
}

/// The room a window has below its vertical anchor, in the model's units.
///
/// The window is placed `anchor_y` permille down the work area and is
/// clipped to the room below that place (the platform's `spot_on`). So
/// [`rows_that_fit`] must be given that room, not the whole area: counted
/// from the whole area it would ask for rows a clipped window cannot draw,
/// and the picture would silently cut off the bottom rows and the last
/// entries of the actions column.
///
/// The offset is capped so that a window pinned to the very bottom of the
/// area still has a row of room: an anchor is a place, not a way of not
/// being there.
pub fn room_below_anchor(area_height: u32, anchor_y: u32) -> u32 {
    let taken = area_height.saturating_mul(anchor_y.min(1000)) / 1000;
    let offset = taken.min(area_height.saturating_sub(1));
    area_height.saturating_sub(offset)
}

/// What the launcher is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// The window is not on the screen. The launcher is resident and
    /// waiting for the hotkey.
    #[default]
    Hidden,
    /// The input field, and the results under it.
    Typing,
    /// The actions of the selected result.
    Menu,
    /// The launcher's own settings.
    Settings,
    /// The keys the window answers, listed on a panel over the results.
    Help,
    /// The dialog that creates a tab: a name and the engine's filters.
    NewTab,
    /// The context menu the right-click on the field opens: the order of
    /// the list.
    Context,
    /// Interactive command / filter-value completion palette (`>` / `/` / `type:`).
    Palette,
}

/// What the preview panel shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    /// The name of the file, as the panel's title.
    pub title: String,
    /// The lines of the file.
    pub lines: Vec<String>,
    /// Whether the file the panel is about is starred right now.
    ///
    /// The window's driver fills it from the star set when the panel is
    /// built, and follows the star key while the panel is open: the panel
    /// says whether the file is starred, and an answer that stopped being
    /// true when the user pressed the key would be an answer about the
    /// past. A panel built by a source that knows nothing about stars is
    /// `false`, which is what an unstarred file is.
    pub starred: bool,
    /// The panel's second line: what the caller made of the file.
    ///
    /// The size, the modification time and the kind of thing are the
    /// caller's to write, in the caller's words, because the model owns
    /// no clock and no file system. A face draws the lines it is given
    /// and formats no number of its own. Empty when the metadata could
    /// not be read, and then the panel draws no such line at all — a row
    /// of dashes would say the file was read and was empty.
    pub details: Vec<String>,
    /// 1-based line number of `lines[0]` (or `lines[1]` if `lines[0]` is the
    /// `"… N lines above"` sentinel); 0 when line numbers do not apply.
    pub start_line: u32,
    /// 1-based line number to highlight inside the preview (from content matches).
    pub highlight_line: Option<u32>,
    /// Current vertical scroll offset in lines inside `lines`.
    pub scroll: usize,
}

impl Preview {
    /// The number of lines the panel is: the title, the details (one line
    /// each), and the visible lines of the file (capped at 14 for layout).
    pub fn line_count(&self) -> u32 {
        self.lines.len().min(14) as u32 + 1 + self.details.len() as u32
    }
}

/// The line the ids a client names stay under.
///
/// The client's space is `[0, 2^52)`: below the daemon's and below the
/// wire's. An id above the wire's line would reach the daemon as a
/// different number, and the daemon would keep the answer under a key the
/// launcher never named.
const CLIENT_SESSIONS: u64 = 1 << 52;

/// The line the daemon's own session ids live above.
///
/// The daemon's space is `[2^52, 2^53)`: the ids it names are above the
/// ones a client names and below the wire's limit, and the two spaces
/// cannot meet — a client that names an id the daemon would have named
/// does not land on a session of somebody else's.
const DAEMON_SESSIONS: u64 = 1 << 52;

/// The line the wire's numbers stay under.
///
/// The protocol's JSON reader has no integer and reads a number as an
/// `f64`, and an integer above `2^53` is not exactly representable there:
/// a session id above it reaches the peer as a different number. Both
/// spaces stay under this line — the client's and the daemon's.
const WIRE_SESSIONS: u64 = 1 << 53;

/// How many bits the window's own number takes.
///
/// A counter of the windows this process has opened: a million of them is
/// a launcher opened once a second for twelve days.
const COUNTER_BITS: u32 = 20;

/// The mask of the counter's bits.
const COUNTER_MASK: u64 = (1 << COUNTER_BITS) - 1;

/// The mask of the seed's bits: the ones above the counter's, up to the
/// client's line.
///
/// The client's space is `[0, 2^52)` and the counter takes the low 20 of
/// its bits, so the seed has the 32 above them: the seed is in
/// `[1, 2^32)` — never zero, because zero is the marker of a seed that has
/// not been computed — and a session id is in `[2^20, 2^52)`.
const SEED_MASK: u64 = (CLIENT_SESSIONS >> COUNTER_BITS) - 1;

// The two spaces must not meet: the client's ends where the daemon's
// begins, and the daemon's ends below the wire's `2^53` — a number above
// that does not survive the JSON round trip, and an id the launcher never
// named would keep the answer under a key nobody can name again. Checked
// here, where the lines are written down, so that a line that moves
// cannot break the rule quietly.
const _: () = assert!(CLIENT_SESSIONS <= DAEMON_SESSIONS);
const _: () = assert!(DAEMON_SESSIONS <= WIRE_SESSIONS);

/// The seed of this process: the part of a session id that says which
/// launcher named it.
///
/// Zero means "not computed yet" — the seed is never zero, because an
/// un-computed seed and a zero one cannot be told apart.
static SEED: AtomicU64 = AtomicU64::new(0);

/// The counter of the windows this process has opened.
///
/// It is the counter of the **process** and not of the window: two models
/// in one process take their numbers from the same counter, so two
/// windows never land on the same session.
static COUNTER: AtomicU64 = AtomicU64::new(1);

/// Something with an address, for the seed to read.
///
/// A static in this crate: the image is loaded at a random base where the
/// loader relocates it, and two processes of the same binary do not get
/// the same base. The address of a static is the address of the image.
static ANCHOR: u8 = 0;

/// A session id this process has not named before.
///
/// The id is the seed above and the counter below: the high bits say
/// which launcher named the session, and the low bits say which window it
/// is. Two launchers therefore name different sessions for the same
/// window, and two windows of one launcher name different sessions too.
///
/// The id is in `[2^20, 2^52)`: the client's own space, and under the
/// wire's limit, so the daemon reads the very number that was sent.
///
/// The daemon keys its result sets by this id, so two launchers that
/// named the same one would share a result set: one launcher's answer
/// would be re-ranked against the other's, and the answer to a question
/// would come back as the answer to another.
fn next_session() -> u64 {
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed) & COUNTER_MASK;
    let seed = seed() & SEED_MASK;
    (seed << COUNTER_BITS) | counter
}

/// The seed of this process, computed once.
///
/// The first caller computes it and the rest read it: the seed is the
/// same for every window of the process, and a seed that changed from one
/// window to the next would put two windows of one launcher in two spaces.
fn seed() -> u64 {
    let taken = SEED.load(Ordering::Relaxed);
    if taken != 0 {
        return taken;
    }
    // The low bit is set so that the seed is never zero: zero is the
    // marker of a seed that has not been computed yet.
    let computed = process_seed() | 1;
    match SEED.compare_exchange(0, computed, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => computed,
        Err(taken) => taken,
    }
}

/// The seed of this process, out of the addresses the loader gave it.
///
/// Two launcher processes must not name the same session: the daemon keys
/// its result sets by the id, and one launcher's answer re-ranked against
/// the other's is an answer to somebody else's question.
///
/// The addresses are where the uniqueness comes from. The loader puts the
/// stack at a random address, the heap at another, and the image at a
/// third where it relocates it — and two processes of the same binary do
/// not get the same three. The mixture of them is what the seed is.
///
/// There is no clock and no process id in it, and no call to either: this
/// crate is `no_std`, and the tree's seam (`rgy_discovery`) is not this
/// crate's to call — a platform call in the model would be a call the
/// tree does not declare. The addresses are what `core` has on every
/// platform the launcher runs on, and the seed is computed once per
/// process, so the cost is one small allocation.
///
/// The entropy is the loader's, and the loader's is not the same on every
/// platform: on a host that randomizes none of the three, two processes
/// would take the same seed and the ids would meet. The three sources are
/// mixed because they are randomized apart from each other — a host that
/// randomizes one of them is enough.
fn process_seed() -> u64 {
    // The address of a local: the stack is at a random address, and two
    // processes of one binary do not get the same one.
    let here = 0u8;
    let stack = core::ptr::addr_of!(here) as usize as u64;
    // The address of a block on the heap: the heap is randomized apart
    // from the stack, and this is another randomizer again.
    let block = Box::new(0u8);
    let heap = &*block as *const u8 as usize as u64;
    // The address of a static in this crate: the image is loaded at a
    // random base where the loader relocates it.
    let image = core::ptr::addr_of!(ANCHOR) as usize as u64;
    mix(stack) ^ mix(heap.rotate_left(21)) ^ mix(image.rotate_left(42))
}

/// The mixer: the bits of an address into the bits of a seed.
///
/// The splitmix64 finalizer — a multiply, a shift and a multiply — and
/// every bit of the address reaches every bit of the seed. The seed is
/// cut to its own bits afterwards, so the bits that are kept are the
/// mixed ones and not the raw address.
fn mix(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The launcher's state.
#[derive(Debug, Clone)]
pub struct App {
    mode: Mode,
    query: Query,
    /// The tabs: presets of the engine's own filters, one of them active.
    /// Their filters join what the user types, so the daemon is asked the
    /// preset and the field together ([`crate::tabs::compose`]).
    tabs: Tabs,
    results: Results,
    /// The queries the user used before, and the walk through them.
    queries: Queries,
    hotkey: DoubleCtrl,
    /// The session the daemon knows this window by.
    ///
    /// A new one every time the window opens: the previous window's result
    /// set is not the answer to a new question, and a stale session would
    /// make the daemon re-rank against it.
    ///
    /// The id is this process's seed above the window's own number, so two
    /// launcher processes never name the same session: they would share a
    /// result set in the daemon, and one launcher's answer would be
    /// re-ranked against the other's.
    ///
    /// Zero is the session of a window that has not opened yet: a real one
    /// is never zero, because the seed is never zero.
    session: u64,
    /// The warnings the last answer carried.
    warnings: Vec<String>,
    /// The panel over the results, when there is one.
    preview: Option<Preview>,
    /// Which action of the menu is selected.
    menu_index: usize,
    /// Which row of the settings panel is selected.
    settings_index: usize,
    /// Active settings category tab (`All` by default on panel open).
    settings_category: crate::settings::SettingsCategory,
    /// Live search query typed inside the settings panel (`/` or `Ctrl+F`).
    settings_filter: String,
    /// Whether the settings panel search bar currently has typing focus.
    settings_filtering: bool,
    /// How many rows the settings panel draws while it has the keyboard.
    ///
    /// The panel is the **host's** list — the settings are the host's, and
    /// it is the host that knows how many rows it has to draw — and the
    /// room for them is the geometry's. Zero when no panel is open, which
    /// is what makes the window's height the results'.
    settings_rows: usize,
    /// How many rows the help panel draws while it has the keyboard.
    ///
    /// The help is the host's list, like the settings, for the same
    /// reason: the words are the vocabulary's and the count is the
    /// host's, and the room is the geometry's.
    help_rows: usize,
    /// The dialog that creates a tab, while it has the keyboard.
    ///
    /// It is the model's own and not the host's: the words it suggests are
    /// the engine's filters, and the two faces have to suggest the same
    /// ones. The room for its rows is the geometry's, like every panel's.
    new_tab: crate::newtab::NewTab,
    /// Per-tab session state (`results` + `query`), keyed by tab id ([`Tabs::id_at`]).
    tab_views: Vec<(u64, TabSession)>,
    /// Whether tab switching isolates each tab's query text (`tabs.keep_query`).
    tab_keep_query: bool,
    /// Recently closed tabs stack `(original_index, Tab)` for `Ctrl+Shift+T`.
    closed_tabs: Vec<(usize, crate::tabs::Tab)>,
    /// The order the list is shown in: the launcher's own preference, which
    /// joins the question last (see [`App::composed`]).
    sort: crate::order::Sort,
    /// Symlink filter policy (`filter.symlinks`), joined to non-empty searches
    /// unless an explicit `links:` / `symlinks:` token is present.
    symlinks: crate::settings::SymlinkFilter,
    /// Cloud filter policy (`filter.cloud`), joined to non-empty searches
    /// unless an explicit `cloud:` or `attr:[!]cloud` token is present.
    cloud: crate::settings::CloudFilter,
    /// Which row of the context menu is marked. The first row is the
    /// header, so the mark starts on the first order.
    context_index: usize,
    /// How wide the window is, in model units.
    ///
    /// The width is the user's dimension: the height is the rows', and
    /// the rows are the screen's. The default is the width the window
    /// has always had.
    width: u32,
    /// Whether the settings panel shows the advanced rows.
    advanced: bool,
    /// Entries shown in `Mode::Palette`.
    palette_rows: Vec<(String, String)>,
    /// Highlighted row index in `Mode::Palette`.
    palette_selected: usize,
    /// Vertical scroll offset (in rows) for `Mode::Help`.
    help_scroll: usize,
    /// Paths selected for multi-select batch operations.
    marked: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct TabSession {
    results: Results,
    query: Query,
}

impl Default for App {
    fn default() -> App {
        App::new()
    }
}

impl App {
    /// A launcher that is hidden, with an empty query.
    pub fn new() -> App {
        let mut results = Results::new();
        // The window is sized for the rows it shows, so the model has to
        // know how many it shows. Without this the window is sized for
        // every result, and half the list ends up under the bottom of the
        // screen.
        results.set_visible(DEFAULT_VISIBLE_ROWS);
        App {
            mode: Mode::Hidden,
            query: Query::new(),
            tabs: Tabs::default(),
            results,
            queries: Queries::new(),
            hotkey: DoubleCtrl::new(),
            session: 0,
            warnings: Vec::new(),
            preview: None,
            menu_index: 0,
            settings_index: 0,
            settings_category: crate::settings::SettingsCategory::All,
            settings_filter: String::new(),
            settings_filtering: false,
            settings_rows: 0,
            help_rows: 0,
            new_tab: crate::newtab::NewTab::new(),
            tab_views: Vec::new(),
            tab_keep_query: true,
            closed_tabs: Vec::new(),
            sort: crate::order::Sort::default(),
            symlinks: crate::settings::SymlinkFilter::default(),
            cloud: crate::settings::CloudFilter::default(),
            context_index: 1,
            width: Layout::default().width,
            advanced: false,
            palette_rows: Vec::new(),
            palette_selected: 0,
            help_scroll: 0,
            marked: Vec::new(),
        }
    }

    /// What the launcher is showing.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Whether the window is on the screen.
    pub fn is_visible(&self) -> bool {
        self.mode != Mode::Hidden
    }

    /// Show the window, and start a new session.
    ///
    /// The query is kept: a user who closes the launcher to look at
    /// something and comes back wants the same question, and the results
    /// are kept too because they are the answer to it.
    ///
    /// The preview is **not** kept: it belongs to the result that was
    /// selected, and a new window selects a new one.
    pub fn show(&mut self) {
        if self.mode == Mode::Hidden {
            self.session = next_session();
        }
        self.mode = Mode::Typing;
        self.preview = None;
    }

    /// Hide the window. The launcher stays resident.
    pub fn hide(&mut self) {
        self.mode = Mode::Hidden;
        self.menu_closed();
        self.preview = None;
        // The multi-selection survives the window going away (I8): marks are
        // keyed by path and re-applied to the rows on return, so a focus loss
        // does not throw away a selection the user made. Clearing them here
        // lost the marks in silence every time the window hid.
    }

    /// Show the window, or hide it if it is already on the screen.
    pub fn toggle(&mut self) {
        if self.is_visible() {
            self.hide();
        } else {
            self.show();
        }
    }

    /// The session the daemon knows this window by.
    pub fn session(&self) -> u64 {
        self.session
    }

    /// The query, as the user typed it.
    pub fn query(&self) -> &Query {
        &self.query
    }

    /// What the daemon is asked: the active tab's filters joined to what
    /// the user typed.
    ///
    /// The preset is the **engine's** vocabulary and is not rewritten; the
    /// typed words are the launcher's and are. The name part is what the
    /// engine ranks — the content part is the second layer's, and the
    /// engine never sees it.
    pub fn composed(&self) -> crate::tabs::Composed {
        let mut composed = crate::tabs::compose(self.tabs.filters(), self.query.text());
        if composed.content.is_none()
            && !self.query.text().trim().is_empty()
            && let Some(mode) = self.tabs.active_mode()
            && mode != crate::layer::SearchMode::Names
        {
            let rewritten = mode.apply_to_query(&composed.names);
            let split = crate::layer::Split::of(&rewritten);
            composed.names = split.names.to_string();
            composed.content = split.content.map(str::to_string);
        }
        self.symlinks
            .apply_to_names(&mut composed.names, composed.content.is_some());
        self.cloud
            .apply_to_names(&mut composed.names, composed.content.is_some());
        // Per-tab sort wins over global list_sort; the chosen order joins last
        // so it overrides any `sort:` in the tab's preset filters.
        if let Some(word) = self.effective_sort().word() {
            if !composed.names.is_empty() {
                composed.names.push(' ');
            }
            composed.names.push_str(word);
        }
        composed
    }

    /// The effective list sort order for the active tab.
    pub fn effective_sort(&self) -> crate::order::Sort {
        self.tabs.active_sort().unwrap_or(self.sort)
    }

    /// The active tab's ordered language preference.
    pub fn active_lang_order(&self) -> &crate::lang_pref::LangOrder {
        self.tabs.active_lang_order()
    }

    /// The order the list is shown in.
    pub fn sort(&self) -> crate::order::Sort {
        self.sort
    }

    /// Show the list in this order.
    pub fn set_sort(&mut self, sort: crate::order::Sort) {
        self.sort = sort;
    }

    /// The global symlink filter policy applied to searches.
    pub fn symlinks(&self) -> crate::settings::SymlinkFilter {
        self.symlinks
    }

    /// Set the global symlink filter policy applied to searches.
    pub fn set_symlinks(&mut self, symlinks: crate::settings::SymlinkFilter) {
        self.symlinks = symlinks;
    }

    /// The global cloud filter policy applied to searches.
    pub fn cloud(&self) -> crate::settings::CloudFilter {
        self.cloud
    }

    /// Set the global cloud filter policy applied to searches.
    pub fn set_cloud(&mut self, cloud: crate::settings::CloudFilter) {
        self.cloud = cloud;
    }

    /// The query the engine is asked for.
    ///
    /// The same string is the scope of a content search: the files the
    /// content layer reads are the files the engine chose, and the engine is
    /// asked for them in the engine's own words.
    pub fn engine_query(&self) -> String {
        self.composed().names
    }

    /// The content pattern, when the query or the active tab carries the
    /// prefix.
    ///
    /// The typed pattern wins over the tab's: the second layer reads one
    /// pattern, and the words in the field are the ones the user just wrote.
    pub fn content_query(&self) -> Option<String> {
        self.composed().content
    }

    /// The layer the question is about, once the tab has joined it.
    pub fn layer(&self) -> crate::layer::Layer {
        self.composed().layer()
    }

    /// The tabs, and which one is active.
    pub fn tabs(&self) -> &Tabs {
        &self.tabs
    }

    /// Whether the strip is drawn.
    ///
    /// One tab is not a choice: a launcher with a single tab looks exactly
    /// as it always did, and the strip appears when there are two.
    pub fn strip_visible(&self) -> bool {
        self.tabs.len() >= 2
    }

    /// The height the strip takes, in the model's units. Zero when it is not
    /// drawn.
    pub fn strip_height(&self) -> u32 {
        if self.strip_visible() {
            TAB_STRIP_HEIGHT
        } else {
            0
        }
    }

    /// Replace the tabs: the settings file's, handed in by whoever read it.
    ///
    /// The active tab is kept when it still exists, so opening a window
    /// does not throw away the tab the user was on. The lists the tabs were
    /// showing follow their tabs by id, and the tabs that are gone take
    /// theirs with them.
    pub fn set_tabs(&mut self, tabs: Tabs) {
        let active = self.tabs.active();
        self.leave_tab();
        self.tabs = tabs;
        self.tabs.select(active);
        let ids: Vec<u64> = (0..self.tabs.len())
            .filter_map(|at| self.tabs.id_at(at))
            .collect();
        self.tab_views.retain(|(id, _)| ids.contains(id));
        self.enter_tab();
    }

    /// The next tab, wrapping round.
    pub fn next_tab(&mut self) {
        self.leave_tab();
        self.tabs.next();
        self.enter_tab();
    }

    /// The previous tab, wrapping round.
    pub fn prev_tab(&mut self) {
        self.leave_tab();
        self.tabs.prev();
        self.enter_tab();
    }

    /// Make tab `index` the active one.
    ///
    /// The tab being left keeps the list it was showing, and the tab being
    /// entered shows the list it was left with — the rows, the selection and
    /// the place the list was scrolled to. A tab nobody has been on shows an
    /// empty list. An index that is the active one changes nothing.
    pub fn select_tab(&mut self, index: usize) {
        let index = index.min(self.tabs.len().saturating_sub(1));
        if index == self.tabs.active() {
            return;
        }
        self.leave_tab();
        self.tabs.select(index);
        self.enter_tab();
    }

    /// Whether per-tab queries are preserved independently on tab switch.
    pub fn set_tab_keep_query(&mut self, keep: bool) {
        self.tab_keep_query = keep;
    }

    /// Push a closed tab onto the undo stack (capped at 16 entries).
    pub fn record_closed_tab(&mut self, index: usize, tab: crate::tabs::Tab) {
        if self.closed_tabs.len() >= 16 {
            self.closed_tabs.remove(0);
        }
        self.closed_tabs.push((index, tab));
    }

    /// Pop the most recently closed tab for `Ctrl+Shift+T` / `>reopen-tab`.
    pub fn pop_closed_tab(&mut self) -> Option<(usize, crate::tabs::Tab)> {
        self.closed_tabs.pop()
    }

    /// Whether there is a closed tab waiting on the undo stack.
    pub fn has_closed_tabs(&self) -> bool {
        !self.closed_tabs.is_empty()
    }

    /// Result count for tab `index`, when that tab has an active/saved search.
    pub fn tab_result_count(&self, index: usize) -> Option<usize> {
        if index == self.tabs.active() {
            return (!self.composed().is_empty()).then_some(self.results.len());
        }
        let id = self.tabs.id_at(index)?;
        let tab = self.tabs.get(index)?;
        let (_, session) = self.tab_views.iter().find(|(known, _)| *known == id)?;
        if session.query.text().trim().is_empty() && tab.filters.trim().is_empty() {
            return None;
        }
        (!session.results.items().is_empty()).then_some(session.results.len())
    }

    /// Put what the tab being left was showing away.
    fn leave_tab(&mut self) {
        let Some(id) = self.tabs.id_at(self.tabs.active()) else {
            return;
        };
        self.tab_views.retain(|(known, _)| *known != id);
        self.tab_views.push((
            id,
            TabSession {
                results: self.results.clone(),
                query: self.query.clone(),
            },
        ));
    }

    /// Take what the tab being entered was showing, or start it empty with
    /// the room the window has.
    fn enter_tab(&mut self) {
        let Some(id) = self.tabs.id_at(self.tabs.active()) else {
            return;
        };
        let visible = self.results.visible();
        match self.tab_views.iter().position(|(known, _)| *known == id) {
            Some(at) => {
                let (_, mut saved) = self.tab_views.remove(at);
                for idx in 0..saved.results.len() {
                    let is_m = self
                        .marked
                        .iter()
                        .any(|p| p == &saved.results.items()[idx].path);
                    saved.results.set_marked(idx, is_m);
                }
                self.results = saved.results;
                if self.tab_keep_query {
                    self.query = saved.query;
                }
            }
            None => {
                self.results = Results::new();
                self.results.set_visible(visible);
                if self.tab_keep_query {
                    self.query = Query::new();
                }
            }
        }
    }

    /// Type one character.
    pub fn insert(&mut self, ch: char) {
        self.query.insert(ch);
    }

    /// Insert an explicit line break (`\n`) at the caret, expanding the input box.
    pub fn insert_newline(&mut self) -> bool {
        self.query.insert_newline()
    }

    /// Type a whole string, the way a paste arrives.
    pub fn insert_str(&mut self, text: &str) {
        self.query.insert_str(text);
    }

    /// Delete the last character.
    pub fn backspace(&mut self) {
        self.query.backspace();
    }

    /// Delete the character at the caret.
    ///
    /// The **forward** deletion: `Delete` takes the character under the
    /// caret, and `Backspace` the one before it.
    ///
    /// False when there was nothing to delete — the caret is at the end of
    /// the field — and the caller has nothing to ask the daemon about.
    pub fn delete_forward(&mut self) -> bool {
        self.query.delete_forward()
    }

    /// Delete the word before the caret.
    pub fn delete_word(&mut self) {
        self.query.delete_word();
    }

    /// Delete the word after the caret.
    ///
    /// False when there was nothing to delete.
    pub fn delete_word_forward(&mut self) -> bool {
        self.query.delete_word_forward()
    }

    /// Empty the query.
    pub fn clear_query(&mut self) {
        self.query.clear();
        self.results.clear();
    }

    /// Move the caret one character to the left.
    pub fn move_left(&mut self) {
        self.query.left();
    }

    /// Move the caret one character to the right.
    pub fn move_right(&mut self) {
        self.query.right();
    }

    /// Move the caret to the start of the query.
    pub fn move_home(&mut self) {
        self.query.home();
    }

    /// Move the caret to the end of the query.
    pub fn move_end(&mut self) {
        self.query.end();
    }

    /// A click in the field: the caret goes where the point is, and the
    /// selection it had is dropped — a click is a new place, not an
    /// extension of the old one.
    pub fn click_at(&mut self, at: usize) {
        self.query.clear_selection();
        self.query.set_caret(at);
    }

    /// A press that starts a drag: the anchor goes here, and the drag
    /// moves only the caret.
    pub fn press_at(&mut self, at: usize) {
        self.query.start_selection();
        self.query.set_caret(at);
    }

    /// A drag in flight, or a shift+click: the caret moves and the
    /// anchor stays where it was.
    pub fn select_to(&mut self, at: usize) {
        self.query.select_to(at);
    }

    /// Extend the selection one character to the left.
    pub fn extend_left(&mut self) {
        self.query.extend_left();
    }

    /// Extend the selection one character to the right.
    pub fn extend_right(&mut self) {
        self.query.extend_right();
    }

    /// Extend the selection to the start of the text.
    pub fn extend_home(&mut self) {
        self.query.extend_home();
    }

    /// Extend the selection to the end of the text.
    pub fn extend_end(&mut self) {
        self.query.extend_end();
    }

    /// Select all text in the query, leaving the caret at the end.
    pub fn select_all(&mut self) {
        self.query.select_all();
    }

    /// Cut the selected text in the query (`Ctrl+X`), returning it when non-empty.
    pub fn cut_selected(&mut self) -> Option<String> {
        self.query.cut_selected()
    }

    /// Select the word under `at` (in characters) on a double click in the field.
    pub fn select_word_at(&mut self, at: usize) {
        self.query.select_word_at(at);
    }

    /// Undo the last query edit (`Ctrl+Z`).
    pub fn undo(&mut self) -> bool {
        self.query.undo()
    }

    /// Redo the last undone query edit (`Ctrl+Y` / `Ctrl+Shift+Z`).
    pub fn redo(&mut self) -> bool {
        self.query.redo()
    }

    /// Move the caret to the start of the word before it (`Ctrl+Left`).
    pub fn move_word_left(&mut self) {
        self.query.word_left();
    }

    /// Move the caret to the end of the word after it (`Ctrl+Right`).
    pub fn move_word_right(&mut self) {
        self.query.word_right();
    }

    /// Extend the selection to the start of the word before the caret (`Ctrl+Shift+Left`).
    pub fn extend_word_left(&mut self) {
        self.query.extend_word_left();
    }

    /// Extend the selection to the end of the word after the caret (`Ctrl+Shift+Right`).
    pub fn extend_word_right(&mut self) {
        self.query.extend_word_right();
    }

    /// What Tab adds at the caret to finish the filter word it ends.
    pub fn complete_filter(&self) -> Option<&'static str> {
        self.query.complete_filter()
    }

    /// The queries the user used before.
    pub fn queries(&self) -> &Queries {
        &self.queries
    }

    /// The queries a store gave, read when the launcher starts.
    pub fn set_queries(&mut self, queries: Queries) {
        self.queries = queries;
    }

    /// Recall the query before the one on the field (`Ctrl+Up`), and ask
    /// it: the field holds the recalled query and the caret is at its end.
    ///
    /// False when there is none older. The walk is the history's
    /// ([`Queries::older`]): what the field held when the walk began comes
    /// back with [`App::query_newer`], and a walk the user typed over is
    /// over.
    pub fn query_older(&mut self) -> bool {
        self.recall(true)
    }

    /// Recall the query after the one on the field (`Ctrl+Down`).
    ///
    /// Past the newest the field is what the user was typing when the walk
    /// began. False when there is no walk.
    pub fn query_newer(&mut self) -> bool {
        self.recall(false)
    }

    /// Put a recalled query on the field, and say whether the field
    /// changed.
    ///
    /// The two answers are not the same question: a recall can put on the
    /// field the very text that is already there — the user's draft was
    /// the newest query — and then the walk moved and nothing else did.
    /// The window asks nothing about a field that did not change.
    fn recall(&mut self, older: bool) -> bool {
        let before = String::from(self.query.text());
        let recalled = if older {
            self.queries.older(&before)
        } else {
            self.queries.newer(&before)
        };
        let Some(text) = recalled else {
            return false;
        };
        if text == before {
            return false;
        }
        self.query.set_text(text);
        true
    }

    /// Remember the query on the field as one the user used.
    ///
    /// `query` is the question the opened result answered, and not
    /// necessarily what the field holds: a command line (`>open`) has the
    /// search it acts on in the rows and not in the field, and a search
    /// the user is still editing has the rows of the question before it.
    /// False when nothing changed — nothing, a command line, or the query
    /// that is already the newest — and then the caller has no file to
    /// write.
    pub fn remember_query(&mut self, query: &str) -> bool {
        self.queries.record(query)
    }

    /// The results.
    pub fn results(&self) -> &Results {
        &self.results
    }

    /// Keep only result rows matching `keep`, adjusting the selection bounds.
    pub fn retain_results<F>(&mut self, keep: F)
    where
        F: FnMut(&Row) -> bool,
    {
        self.results.retain_rows(keep);
    }

    /// The selected row.
    pub fn current(&self) -> Option<&Row> {
        self.results.current()
    }

    /// Select the next row.
    pub fn select_next(&mut self) {
        self.results.select_next();
    }

    /// Select the previous row.
    pub fn select_previous(&mut self) {
        self.results.select_previous();
    }

    /// Select the row `n` places down.
    ///
    /// A page is the height of the list: the user pressed "page down", so
    /// the selection moves by what is on the page, not by one.
    pub fn select_page(&mut self, down: bool) {
        let (_, rows) = self.results.window();
        let step = rows.max(1);
        for _ in 0..step {
            if down {
                self.results.select_next();
            } else {
                self.results.select_previous();
            }
        }
    }

    /// The rows the window shows.
    ///
    /// This is the host's way of saying how many rows fit on the screen:
    /// the window is sized from them, and the list scrolls when there are
    /// more of them than that. A host that says nothing gets the
    /// default.
    pub fn set_visible_rows(&mut self, rows: usize) {
        self.results.set_visible(rows);
    }

    /// The answer came back, to a question the rows on the screen do not
    /// answer.
    ///
    /// A new question's answer is a new list, and the selection starts at
    /// its first row: the row that was selected belonged to another
    /// question's list.
    pub fn set_results(&mut self, mut rows: Vec<Row>) {
        if !self.marked.is_empty() {
            for row in &mut rows {
                row.marked = self.marked.iter().any(|p| p == &row.path);
            }
        }
        self.results.set(rows);
    }

    /// The answer came back, to the question the rows on the screen already
    /// answer.
    ///
    /// A second answer to the same question — a refined one, a re-ranked
    /// list — keeps the selection on the file it is on
    /// ([`Results::refine`]): the user may have walked down the list while
    /// it was on its way, and the row they reached is the same file.
    pub fn refine_results(&mut self, mut rows: Vec<Row>) {
        if !self.marked.is_empty() {
            for row in &mut rows {
                row.marked = self.marked.iter().any(|p| p == &row.path);
            }
        }
        self.results.refine(rows);
    }

    /// Toggle multi-select mark on `index`, returning `(path, now_marked)`.
    pub fn toggle_mark(&mut self, index: usize) -> Option<(String, bool)> {
        let path = self.results.items().get(index)?.path.clone();
        let now_marked = if let Some(pos) = self.marked.iter().position(|p| p == &path) {
            self.marked.remove(pos);
            false
        } else {
            self.marked.push(path.clone());
            true
        };
        for idx in 0..self.results.len() {
            if self.results.items()[idx].path == path {
                self.results.set_marked(idx, now_marked);
            }
        }
        Some((path, now_marked))
    }

    /// Toggle multi-select mark on the currently selected row.
    pub fn toggle_mark_selected(&mut self) -> Option<(String, bool)> {
        let idx = self.results.selected()?;
        self.toggle_mark(idx)
    }

    /// Whether `path` is in the active multi-selection.
    pub fn is_marked(&self, path: &str) -> bool {
        self.marked.iter().any(|p| p == path)
    }

    /// All marked paths in selection order.
    pub fn marked_paths(&self) -> &[String] {
        &self.marked
    }

    /// Count of marked paths.
    pub fn marked_count(&self) -> usize {
        self.marked.len()
    }

    /// Clear all multi-select marks across `App` and the visible rows.
    pub fn clear_marks(&mut self) {
        self.marked.clear();
        self.results.clear_marked();
        for (_, saved) in &mut self.tab_views {
            saved.results.clear_marked();
        }
    }

    /// Format compact metadata footer for a selected item (`12.4 KiB · 3 h · rs · EN`).
    pub fn format_item_meta(
        size_bytes: Option<u64>,
        modified_age_secs: Option<u64>,
        ext: Option<&str>,
        lang_tag: Option<&str>,
    ) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(bytes) = size_bytes {
            parts.push(crate::settings::size_text(bytes));
        }
        if let Some(secs) = modified_age_secs {
            let age = match secs {
                0..=59 => alloc::format!("{secs}s"),
                60..=3_599 => alloc::format!("{}m", secs / 60),
                3_600..=86_399 => alloc::format!("{}h", secs / 3_600),
                _ => alloc::format!("{}d", secs / 86_400),
            };
            parts.push(age);
        }
        if let Some(ext) = ext.filter(|s| !s.is_empty()) {
            parts.push(String::from(ext));
        }
        if let Some(tag) = lang_tag.filter(|s| !s.is_empty()) {
            parts.push(tag.to_ascii_uppercase());
        }
        parts.join(" · ")
    }

    /// Star the selected row's file, or take the star away.
    ///
    /// The star is the user's word about a **file**, so the answer is the
    /// path and whether it is starred now: the caller is the one that
    /// writes the set to disk and the one that redraws, and neither is this
    /// crate's business. `None` when there is no row to star — an empty
    /// list has no selection, and a key that did nothing would be a key
    /// that said nothing.
    pub fn toggle_star(&mut self, stars: &mut Stars) -> Option<(String, bool)> {
        let index = self.results.selected()?;
        self.star_row(index, stars)
    }

    /// Star the file of the row at `index`, or take the star away.
    ///
    /// The same decision as [`App::toggle_star`] for a row the pointer
    /// named: the mark on the row is what the picture draws, so the row's
    /// own flag follows the set, and the list does not move — a star is a
    /// mark and not an order. `None` when there is no such row.
    pub fn star_row(&mut self, index: usize, stars: &mut Stars) -> Option<(String, bool)> {
        let path = self.results.items().get(index)?.path.clone();
        let starred = stars.toggle(&path);
        self.results.set_starred(index, starred);
        Some((path, starred))
    }

    /// Whether the settings panel shows the advanced rows.
    pub fn advanced(&self) -> bool {
        self.advanced
    }

    /// Show the advanced rows of the settings panel, or hide them.
    pub fn set_advanced(&mut self, advanced: bool) {
        self.advanced = advanced;
    }

    /// The answer carried these warnings.
    pub fn set_warnings(&mut self, warnings: Vec<String>) {
        self.warnings = warnings;
    }

    /// The warnings the last answer carried.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The geometry, for the rows the window shows.
    ///
    /// The rows are the ones the window shows and not the ones there are:
    /// the height is computed from them, and a window sized for a list
    /// that does not fit on the screen is a window with its bottom half
    /// under the bottom of the screen.
    pub fn layout(&self) -> Layout {
        let (_, rows) = self.results.window();
        let mut layout = Layout::with_rows(rows as u32)
            .with_width(self.width)
            .with_input_lines(crate::layout::input_lines_of(self.query.text()));
        // The strip of tabs is above the field, so the window is taller by
        // its height and the field and the list start lower.
        layout.tabs = self.strip_height();
        // The preview panel takes the room the results would have taken:
        // it is a panel **over** them, and a window that grew for it would
        // jump every time the user opened one.
        if let Some(preview) = &self.preview {
            layout.preview = preview.line_count();
        }
        // The column of actions takes its room only while the menu has
        // the keyboard. The window does not grow for it — the results give
        // up the room, and a window that grew when the actions opened would
        // move under the user's hands — so the names have the whole width
        // while the user is typing, and make room when the menu opens.
        //
        // It used to be there from the first result on, as a legend of the
        // actions with the selected one marked whether or not the menu had
        // the keyboard: a fifth of the window spent on a list the arrows
        // did not move. Now it is on the screen exactly when Up and Down
        // move its mark, and not one moment before.
        //
        // The room is the geometry's rule and not the picture's: the
        // picture asks the same question (`paint::model_of`), and the two
        // have to answer it the same way or the column is drawn over the
        // names.
        if self.mode == Mode::Menu {
            let entries = self.menu_actions().len() as u32;
            if layout.column_fits(entries) {
                layout = layout.with_side_bar(SIDE_BAR_WIDTH);
            }
        }
        // The settings panel is its own list: the results give up the
        // room to it, and a command line has no results at all — so the
        // room is made from the panel's rows and not from the list's.
        if self.mode == Mode::Settings {
            layout.panel = (self.settings_rows as u32).min(self.visible_panel_rows() as u32);
        }
        // The help panel brings its own room the same way: the keys are a
        // list, and a list drawn nowhere is help nobody can read.
        if self.mode == Mode::Help {
            layout.panel = (self.help_rows as u32).min(self.visible_panel_rows() as u32);
        }
        // And so does the dialog that creates a tab: three fields, and the
        // suggestions under the active one.
        if self.mode == Mode::NewTab {
            layout.panel =
                (3 + self.new_tab.suggestions().len() as u32).min(self.visible_panel_rows() as u32);
        }
        // And so does the context menu: a header and one row per order.
        if self.mode == Mode::Context {
            layout.panel = 1 + crate::order::Sort::ALL.len() as u32;
        }
        if self.mode == Mode::Palette {
            layout.panel = (self.palette_rows.len() as u32).min(self.visible_panel_rows() as u32);
        }
        layout
    }

    /// How many rows an overlay panel displays at once before scrolling.
    pub fn visible_panel_rows(&self) -> usize {
        let (_, rows) = self.results.window();
        rows.max(20)
    }

    /// Total number of rows in the currently active modal panel.
    pub fn panel_row_count(&self) -> usize {
        match self.mode {
            Mode::Settings => self.settings_rows,
            Mode::Help => self.help_rows,
            Mode::NewTab => 3 + self.new_tab.suggestions().len(),
            Mode::Context => 1 + crate::order::Sort::ALL.len(),
            Mode::Palette => self.palette_rows.len(),
            _ => 0,
        }
    }

    /// First visible row index inside the currently active modal panel.
    pub fn panel_top(&self) -> usize {
        let visible = self.visible_panel_rows().max(1);
        let total = self.panel_row_count();
        if total <= visible {
            return 0;
        }
        if self.mode == Mode::Help {
            return self.help_scroll.min(total - visible);
        }
        let selected = match self.mode {
            Mode::Settings => self.settings_index,
            Mode::NewTab => self.new_tab.selected_row(),
            Mode::Context => self.context_index,
            Mode::Palette => self.palette_selected,
            _ => 0,
        };
        let selected = selected.min(total.saturating_sub(1));
        if selected < visible {
            0
        } else {
            (selected + 1 - visible).min(total - visible)
        }
    }

    /// Scroll the help panel by `delta` rows (positive = down).
    pub fn help_scroll_by(&mut self, delta: i32) {
        let visible = self.visible_panel_rows().max(1);
        let max_scroll = self.help_rows.saturating_sub(visible);
        let next = if delta >= 0 {
            self.help_scroll.saturating_add(delta as usize)
        } else {
            self.help_scroll
                .saturating_sub(delta.unsigned_abs() as usize)
        };
        self.help_scroll = next.min(max_scroll);
    }

    /// Select visible result slot `slot` (0-based within current window).
    pub fn select_visible(&mut self, slot: usize) -> bool {
        let (top, count) = self.results.window();
        if slot >= count {
            return false;
        }
        self.results.select(top + slot);
        true
    }

    /// Scroll the open preview by `delta` lines (positive = down).
    pub fn scroll_preview(&mut self, delta: i32) -> bool {
        let Some(preview) = self.preview.as_mut() else {
            return false;
        };
        let max_scroll = preview.lines.len().saturating_sub(12);
        let next = if delta >= 0 {
            preview.scroll.saturating_add(delta as usize)
        } else {
            preview.scroll.saturating_sub(delta.unsigned_abs() as usize)
        }
        .min(max_scroll);
        if next == preview.scroll {
            return false;
        }
        preview.scroll = next;
        true
    }

    /// Select the row at this index in the whole list.
    ///
    /// The window follows the selection. An index past the end is the last
    /// row, and an empty list stays empty.
    pub fn select_row(&mut self, index: usize) {
        self.results.select(index);
    }

    /// The wheel turned `notches` notches over the window.
    ///
    /// The selection moves [`WHEEL_ROWS`] rows a notch, down the list for
    /// a positive count, and the window follows it: the row the wheel
    /// leaves the mark on is the row `Enter` opens, and it is on the
    /// screen. A wheel that scrolled the list and left the mark out of
    /// sight would open, on `Enter`, a row the user could not see.
    pub fn wheel(&mut self, notches: i32) {
        self.wheel_with_split(notches, false);
    }

    /// Wheel handler aware of split-pane preview (modal panels scroll first).
    pub fn wheel_with_split(&mut self, notches: i32, preview_split: bool) {
        match self.mode {
            Mode::Help => {
                self.help_scroll_by(notches * 3);
                return;
            }
            Mode::Settings => {
                let count = self.settings_rows;
                let steps = notches.unsigned_abs();
                for _ in 0..steps {
                    if notches > 0 {
                        self.settings_next(count);
                    } else {
                        self.settings_previous(count);
                    }
                }
                return;
            }
            Mode::Palette => {
                let steps = notches.unsigned_abs();
                for _ in 0..steps {
                    if notches > 0 {
                        self.palette_next();
                    } else {
                        self.palette_previous();
                    }
                }
                return;
            }
            Mode::Context => {
                let steps = notches.unsigned_abs();
                for _ in 0..steps {
                    if notches > 0 {
                        self.context_next();
                    } else {
                        self.context_previous();
                    }
                }
                return;
            }
            Mode::NewTab => {
                let steps = notches.unsigned_abs();
                for _ in 0..steps {
                    if notches > 0 {
                        self.new_tab.mark_next();
                    } else {
                        self.new_tab.mark_previous();
                    }
                }
                return;
            }
            _ => {}
        }
        if self.preview.is_some() && !preview_split {
            self.scroll_preview(notches * 3);
            return;
        }
        let steps = notches.unsigned_abs() * WHEEL_ROWS as u32;
        for _ in 0..steps {
            if notches > 0 {
                self.results.select_next();
            } else {
                self.results.select_previous();
            }
        }
    }

    /// What is under a point of the window ([`Hit`]).
    pub fn hit(&self, x: u32, y: u32) -> Hit {
        self.hit_with_split(x, y, false)
    }

    /// Hit-test aware of side-by-side split preview (clicks inside the right preview pane are ignored).
    pub fn hit_with_split(&self, x: u32, y: u32, preview_split: bool) -> Hit {
        let layout = self.layout();
        if matches!(
            self.mode,
            Mode::Settings | Mode::Help | Mode::NewTab | Mode::Context | Mode::Palette
        ) {
            if layout.panel == 0 {
                return Hit::Nothing;
            }
            let top = layout.list_top() + crate::layout::PANEL_INSET;
            let bottom = top + layout.panel * layout.row_height;
            if y < top || y >= bottom {
                return Hit::Nothing;
            }
            let row_in_view = ((y - top) / layout.row_height) as usize;
            let idx = self.panel_top() + row_in_view;
            if idx < self.panel_row_count() {
                return Hit::PanelRow(idx);
            }
            return Hit::Nothing;
        }
        if self.preview.is_some() && !preview_split {
            return Hit::Nothing;
        }
        let (top, count) = self.results.window();
        let list_top = layout.list_top();
        if y < list_top || count == 0 {
            // The field, or a list with nothing in it.
            return Hit::Nothing;
        }
        let entries = self.menu_actions().len() as u32;
        if let Some(height) = layout.entry_height(entries)
            && x >= layout.side_bar_left()
        {
            let index = (y - list_top) / height;
            return if index < entries {
                Hit::Action(index as usize)
            } else {
                Hit::Nothing
            };
        }
        if preview_split && x >= (layout.width * 52) / 100 {
            return Hit::Nothing;
        }
        let index = ((y - list_top) / layout.row_height) as usize;
        if index >= count {
            // Below the last row: the window is taller than the list.
            return Hit::Nothing;
        }
        Hit::Row(top + index)
    }

    /// The hotkey's state machine.
    pub fn hotkey(&mut self) -> &mut DoubleCtrl {
        &mut self.hotkey
    }

    /// How wide the window is, in model units.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Set how wide the window is, in model units.
    ///
    /// The width is the settings' to give and the geometry's to use: a
    /// value outside the range the settings hold is clamped here, so the
    /// window can never be asked for a width the layout cannot carry.
    pub fn set_width(&mut self, width: u32) {
        self.width = width.clamp(400, 1000);
    }

    /// Open the actions of the selected result.
    pub fn open_menu(&mut self) -> bool {
        if self.current().is_none() {
            return false;
        }
        self.mode = Mode::Menu;
        self.menu_index = 0;
        true
    }

    /// The actions the menu offers for the selected result.
    ///
    /// The list follows the row: a folder cannot be previewed and does
    /// not get the preview in its list. It is empty when there is no
    /// result, because there is nothing to act on.
    pub fn menu_actions(&self) -> &'static [Action] {
        match self.current() {
            Some(row) => Action::for_kind(row.icon()),
            None => &[],
        }
    }

    /// Which action of the menu is selected.
    pub fn menu_index(&self) -> usize {
        self.selected_index()
    }

    /// Select the next action of the menu.
    pub fn menu_next(&mut self) {
        let count = self.menu_actions().len();
        if count == 0 {
            return;
        }
        self.menu_index = (self.selected_index() + 1) % count;
    }

    /// Select the previous action of the menu.
    pub fn menu_previous(&mut self) {
        let count = self.menu_actions().len();
        if count == 0 {
            return;
        }
        let index = self.selected_index();
        self.menu_index = if index == 0 { count - 1 } else { index - 1 };
    }

    /// The action the menu has selected.
    pub fn menu_action(&self) -> Option<Action> {
        self.menu_actions().get(self.selected_index()).copied()
    }

    /// The index of the selected action, inside the list that is offered.
    ///
    /// The list follows the row, and the row can change while the menu
    /// is open — an answer that lands replaces the results. The index is
    /// clamped so that it always names an action that is on the screen.
    fn selected_index(&self) -> usize {
        let count = self.menu_actions().len();
        if count == 0 {
            return 0;
        }
        self.menu_index.min(count - 1)
    }

    /// Close the actions.
    pub fn menu_closed(&mut self) {
        if self.mode == Mode::Menu {
            self.mode = Mode::Typing;
        }
    }

    /// Open the settings panel.
    ///
    /// The panel is over the results, like the preview: the window does
    /// not grow for it, and the results give up the room. The settings
    /// themselves are the host's — the panel shows them and the host
    /// adjusts them — and the model owns the part that is a decision
    /// about the keyboard: which row is selected, and that the panel
    /// has the keyboard while it is open.
    ///
    /// A panel over **no** results has no room, and a list of settings
    /// that is drawn nowhere is a panel the user adjusts blind. So the
    /// host says how many rows the panel draws (see
    /// [`App::set_settings_rows`]) and the geometry makes room for them:
    /// the panel is a list, like the results, and the window is as tall
    /// as the taller of the two.
    pub fn open_settings(&mut self) {
        self.mode = Mode::Settings;
        self.settings_index = 0;
        self.settings_category = crate::settings::SettingsCategory::All;
        self.settings_filter.clear();
        self.settings_filtering = false;
    }

    /// How many rows the settings panel draws.
    ///
    /// The host owns the list and the model owns the room: the host says
    /// the count once, and the geometry uses it while the panel is open.
    /// A panel whose count the geometry did not know was a panel the
    /// window had no room for — the settings were adjusted by keys on a
    /// list that was drawn nowhere.
    pub fn set_settings_rows(&mut self, rows: usize) {
        self.settings_rows = rows;
    }

    /// Open the help panel: the keys the window answers.
    ///
    /// Like the settings, it is a panel over the results that holds the
    /// keyboard while it is open and brings its own room. It needs no
    /// daemon and no result: it is the one place a user who has forgotten
    /// a key can read it without leaving the launcher.
    pub fn open_help(&mut self) {
        self.mode = Mode::Help;
        self.help_scroll = 0;
    }

    /// How many rows the help panel draws ([`App::set_settings_rows`] says
    /// why the count is the host's).
    pub fn set_help_rows(&mut self, rows: usize) {
        self.help_rows = rows;
    }

    /// Close the help panel, back to the field. False when it was not open.
    pub fn help_closed(&mut self) -> bool {
        if self.mode == Mode::Help {
            self.mode = Mode::Typing;
            true
        } else {
            false
        }
    }

    /// Close the settings panel, back to the field.
    pub fn settings_closed(&mut self) {
        if self.mode == Mode::Settings {
            self.mode = Mode::Typing;
            self.settings_filtering = false;
        }
    }

    /// Open the dialog that creates a tab.
    ///
    /// It is a panel over the results like the settings and the help, and
    /// it brings its own room: two fields, and the suggestions under the
    /// second. The dialog itself is the model's ([`crate::newtab::NewTab`]),
    /// because the words it suggests are the engine's filters and the two
    /// faces have to suggest the same ones.
    pub fn open_new_tab(&mut self) {
        self.mode = Mode::NewTab;
        self.new_tab = crate::newtab::NewTab::new();
    }

    /// Open the tab-creation dialog pre-populated with configured daemon roots.
    pub fn open_new_tab_with_roots(&mut self, roots: Vec<String>) {
        self.mode = Mode::NewTab;
        self.new_tab = crate::newtab::NewTab::new().with_roots(roots);
    }

    /// Open the dialog pre-populated to edit tab `index`.
    pub fn open_edit_tab(&mut self, index: usize, roots: Vec<String>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        self.mode = Mode::NewTab;
        self.new_tab = crate::newtab::NewTab::for_edit(index, tab).with_roots(roots);
    }

    /// Open the context menu: the order of the list.
    ///
    /// It is the right-click on the field's menu, and it is a panel over
    /// the results like the others. The mark starts on the first order:
    /// the first row is the header, and a mark on a header would be a mark
    /// on nothing.
    pub fn open_context(&mut self) {
        self.mode = Mode::Context;
        self.context_index = 1;
    }

    /// The rows of the context menu: the header, then one row per order,
    /// with the mark on the one the list is in.
    pub fn context_rows(&self, lang: crate::text::Lang) -> Vec<(String, String)> {
        let text = crate::text::Text::for_lang(lang);
        let mut rows = Vec::new();
        rows.push((text.context_list_order.to_string(), String::new()));
        for sort in crate::order::Sort::ALL {
            let label = match sort {
                crate::order::Sort::Score => text.context_order_score,
                crate::order::Sort::Name => text.context_order_name,
                crate::order::Sort::Modified => text.context_order_modified,
                crate::order::Sort::Index => text.context_order_index,
            };
            let active_sort = self.effective_sort();
            let mark = if *sort == active_sort {
                text.context_mark
            } else {
                ""
            };
            rows.push((label.to_string(), mark.to_string()));
        }
        rows
    }

    /// Which row of the context menu is marked.
    pub fn context_index(&self) -> usize {
        self.context_index
    }

    /// Mark the next order, wrapping round. The mark never lands on the
    /// header: it is a title, and a title is not a choice.
    pub fn context_next(&mut self) {
        let count = crate::order::Sort::ALL.len();
        self.context_index = if self.context_index >= count {
            1
        } else {
            self.context_index + 1
        };
    }

    /// Mark the previous order, wrapping round.
    pub fn context_previous(&mut self) {
        let count = crate::order::Sort::ALL.len();
        self.context_index = if self.context_index <= 1 {
            count
        } else {
            self.context_index - 1
        };
    }

    /// The order the marked row names, and the menu closes. `None` when
    /// the mark is not on an order, which cannot happen while the mark
    /// walks the orders — but a caller that never has to trust that is a
    /// caller that cannot be wrong.
    pub fn context_choose(&mut self) -> Option<crate::order::Sort> {
        let chosen = self
            .context_index
            .checked_sub(1)
            .and_then(|at| crate::order::Sort::ALL.get(at).copied());
        self.mode = Mode::Typing;
        chosen
    }

    /// Close the context menu, back to the field. False when it was not
    /// open.
    pub fn context_closed(&mut self) -> bool {
        if self.mode == Mode::Context {
            self.mode = Mode::Typing;
            true
        } else {
            false
        }
    }

    /// The dialog that creates a tab, while it has the keyboard.
    pub fn new_tab(&self) -> &crate::newtab::NewTab {
        &self.new_tab
    }

    /// The dialog, to be typed into.
    pub fn new_tab_mut(&mut self) -> &mut crate::newtab::NewTab {
        &mut self.new_tab
    }

    /// Close the dialog, back to the field. False when it was not open.
    pub fn new_tab_closed(&mut self) -> bool {
        if self.mode == Mode::NewTab {
            self.mode = Mode::Typing;
            true
        } else {
            false
        }
    }

    /// Open (or update) the interactive command/filter palette.
    pub fn open_palette(&mut self, rows: Vec<(String, String)>) {
        if rows.is_empty() {
            if self.mode == Mode::Palette {
                self.mode = Mode::Typing;
            }
            self.palette_rows.clear();
            self.palette_selected = 0;
            return;
        }
        self.mode = Mode::Palette;
        self.palette_rows = rows;
        if self.palette_selected >= self.palette_rows.len() {
            self.palette_selected = 0;
        }
    }

    /// Replace palette rows without leaving `Mode::Palette` when `rows` is empty,
    /// so typing a non-matching picker filter keeps the modal active.
    pub fn set_palette_rows(&mut self, rows: Vec<(String, String)>) {
        self.mode = Mode::Palette;
        self.palette_rows = rows;
        if self.palette_selected >= self.palette_rows.len() {
            self.palette_selected = 0;
        }
    }

    /// Close the palette back to typing mode.
    pub fn close_palette(&mut self) -> bool {
        if self.mode == Mode::Palette {
            self.mode = Mode::Typing;
            self.palette_rows.clear();
            self.palette_selected = 0;
            true
        } else {
            false
        }
    }

    /// Rows currently shown in `Mode::Palette`.
    pub fn palette_rows(&self) -> &[(String, String)] {
        &self.palette_rows
    }

    /// Currently selected row index in `Mode::Palette`.
    pub fn palette_index(&self) -> usize {
        self.palette_selected
    }

    /// Move palette selection down, wrapping.
    pub fn palette_next(&mut self) {
        let count = self.palette_rows.len();
        if count > 0 {
            self.palette_selected = (self.palette_selected + 1) % count;
        }
    }

    /// Move palette selection up, wrapping.
    pub fn palette_previous(&mut self) {
        let count = self.palette_rows.len();
        if count > 0 {
            self.palette_selected = if self.palette_selected == 0 {
                count - 1
            } else {
                self.palette_selected - 1
            };
        }
    }

    /// Set palette selection explicitly (clamped).
    pub fn palette_select(&mut self, idx: usize) {
        if !self.palette_rows.is_empty() {
            self.palette_selected = idx.min(self.palette_rows.len() - 1);
        }
    }

    /// Which row of the settings panel is selected.
    pub fn settings_index(&self) -> usize {
        self.settings_index
    }

    /// Select a specific settings row (clamped when `count > 0`).
    pub fn settings_select(&mut self, index: usize, count: usize) {
        self.settings_index = if count == 0 { 0 } else { index.min(count - 1) };
    }

    /// Active settings category tab.
    pub fn settings_category(&self) -> crate::settings::SettingsCategory {
        self.settings_category
    }

    /// Switch to a specific settings category tab and reset selection to row 0.
    pub fn set_settings_category(&mut self, cat: crate::settings::SettingsCategory) {
        self.settings_category = cat;
        self.settings_index = 0;
    }

    /// Step to the next (`dir >= 0`) or previous (`dir < 0`) settings category tab.
    pub fn step_settings_category(&mut self, dir: i32) {
        let cats = crate::settings::SettingsCategory::TABS;
        let idx = cats
            .iter()
            .position(|c| *c == self.settings_category)
            .unwrap_or(0);
        let next = if dir >= 0 {
            (idx + 1) % cats.len()
        } else if idx == 0 {
            cats.len() - 1
        } else {
            idx - 1
        };
        self.set_settings_category(cats[next]);
    }

    /// Current live filter query inside the settings panel.
    pub fn settings_filter(&self) -> &str {
        &self.settings_filter
    }

    /// True while `/` / `Ctrl+F` search input is focused in the settings panel.
    pub fn settings_filtering(&self) -> bool {
        self.settings_filtering
    }

    /// Enable or disable settings search typing focus.
    pub fn set_settings_filtering(&mut self, active: bool) {
        self.settings_filtering = active;
        if !active {
            self.settings_filter.clear();
            self.settings_index = 0;
        }
    }

    /// Append a printable character to the settings filter and reset row cursor.
    pub fn push_settings_filter(&mut self, ch: char) {
        if !ch.is_control() {
            self.settings_filter.push(ch);
            self.settings_index = 0;
        }
    }

    /// Remove the last character from the settings filter (returning `false` if already empty).
    pub fn pop_settings_filter(&mut self) -> bool {
        let popped = self.settings_filter.pop().is_some();
        self.settings_index = 0;
        popped
    }

    /// Clear settings filter string without turning off focus unless requested.
    pub fn clear_settings_filter(&mut self) {
        self.settings_filter.clear();
        self.settings_index = 0;
    }

    /// Select the next row of the settings panel.
    ///
    /// The count is the caller's: the rows are the host's — the settings
    /// are — and the model wraps the way every list of the launcher
    /// wraps.
    pub fn settings_next(&mut self, count: usize) {
        if count > 0 {
            self.settings_index = (self.settings_index + 1) % count;
        }
    }

    /// Select the previous row of the settings panel.
    pub fn settings_previous(&mut self, count: usize) {
        if count > 0 {
            self.settings_index = if self.settings_index == 0 {
                count - 1
            } else {
                self.settings_index - 1
            };
        }
    }

    /// The preview panel, when there is one.
    pub fn preview(&self) -> Option<&Preview> {
        self.preview.as_ref()
    }

    /// Show a preview.
    pub fn set_preview(&mut self, preview: Preview) {
        self.preview = Some(preview);
    }

    /// Whether the panel's file is starred, changed.
    ///
    /// The star key works with the panel open, and the panel says whether
    /// the file it is about is starred: a panel that kept the answer it
    /// had when it opened would be wrong from the frame the key changed
    /// it, and the user would have to close the panel and open it again
    /// to see something the window already knows. A window with no panel
    /// has nothing to change.
    pub fn set_preview_starred(&mut self, starred: bool) {
        if let Some(preview) = self.preview.as_mut() {
            preview.starred = starred;
        }
    }

    /// Close the preview.
    pub fn close_preview(&mut self) -> bool {
        if self.preview.is_some() {
            self.preview = None;
            true
        } else {
            false
        }
    }

    /// Whether the query is a command line.
    ///
    /// A command line is not a search, and the launcher takes it before
    /// the engine sees it: the engine does not know `>`, and it would
    /// search for the literal text of the line and answer nothing.
    pub fn is_command(&self) -> bool {
        commands::is_command(self.query.text())
    }

    /// The action the command line names, if it names one.
    pub fn command(&self) -> Option<Action> {
        commands::command_for(self.query.text()).map(|c| c.action)
    }

    /// The action the key means, if the key means one.
    ///
    /// The key is named, not the byte: the platform crate turns a key event
    /// into this and asks.
    pub fn action_for(&self, key: &str) -> Option<Action> {
        match key {
            "enter" | "ctrl+enter" => Some(Action::Open),
            "ctrl+e" => Some(Action::OpenEditor),
            "ctrl+c" => Some(Action::CopyPath),
            "ctrl+p" => Some(Action::Preview),
            "alt+m" => Some(Action::ToggleMode),
            "alt+p" => Some(Action::ToggleSplit),
            "ctrl+k" => Some(Action::Menu),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    fn row(i: usize) -> Row {
        Row::new(alloc::format!("/a/file{i}.txt"), i as i32)
    }

    #[test]
    fn a_new_launcher_is_hidden_and_empty() {
        let app = App::new();
        assert_eq!(app.mode(), Mode::Hidden);
        assert!(!app.is_visible());
        assert_eq!(app.query().text(), "");
        assert!(app.results().is_empty());
    }

    #[test]
    fn showing_the_window_starts_a_new_session() {
        let mut app = App::new();
        let first = app.session();
        app.show();
        let second = app.session();
        assert_ne!(first, second, "a new window is a new session");
        // And the same window keeps its session while it is open.
        app.show();
        assert_eq!(app.session(), second);
    }

    /// Two windows of one launcher do not share a session.
    ///
    /// The window's own number is the counter's, and the counter moves on
    /// every time a window opens: a window that took a number another one
    /// has taken would share a result set in the daemon, and the answer to
    /// one question would come back re-ranked against the other's.
    #[test]
    fn two_windows_of_one_launcher_do_not_share_a_session() {
        let mut app = App::new();
        app.show();
        let first = app.session();
        app.hide();
        app.show();
        let second = app.session();
        assert_ne!(first, second, "two windows are two sessions");
    }

    /// The session ids stay in the client's own space.
    ///
    /// The client's space is `[0, 2^52)` and the daemon's is
    /// `[2^52, 2^53)`: the two cannot meet, and a client that names an id
    /// the daemon would have named does not land on a session of somebody
    /// else's.
    ///
    /// They stay below the wire's line as well: the protocol's JSON reader
    /// has no integer and reads a number as an `f64`, and an integer above
    /// `2^53` is not exactly representable there — the daemon would keep
    /// the answer under a key the launcher never named.
    #[test]
    fn the_sessions_stay_in_the_clients_own_space() {
        let mut app = App::new();
        for _ in 0..8 {
            app.show();
            let session = app.session();
            assert!(
                session < DAEMON_SESSIONS,
                "the session is in the daemon's own space: {session}"
            );
            assert!(
                session < CLIENT_SESSIONS,
                "the session is not in the client's own space: {session}"
            );
            assert!(
                session < WIRE_SESSIONS,
                "the session does not survive the wire exactly: {session}"
            );
            app.hide();
        }
    }

    /// The child: it says which session it named, and it says it where the
    /// parent can read it.
    ///
    /// It is ignored in an ordinary run and is run by the test below, which
    /// is the one that sets the variable that says where to write.
    #[test]
    #[ignore]
    fn the_child_process_names_a_session() {
        extern crate std;
        let Some(path) = std::env::var_os("RGY_LAUNCHER_SESSION_FILE") else {
            return;
        };
        let mut app = App::new();
        app.show();
        std::fs::write(path, app.session().to_string()).expect("the session is written");
    }

    /// Two launchers in two processes do not name the same session.
    ///
    /// The invariant is about **processes**, so the test is about
    /// processes: the test binary runs again as a child, the child names a
    /// session of its own, and the two ids must not be the same. A counter
    /// on its own cannot show this — two processes would both start at
    /// one — and this is the test that shows what the seed is for.
    ///
    /// What it shows: two processes of this binary, on this machine, name
    /// different sessions. What it does not show: that every pair of
    /// processes on every machine does — the seed is the loader's address
    /// randomization, and a host that randomizes none of the three
    /// addresses the seed is mixed from would give two processes the same
    /// seed. The three are randomized apart from each other.
    #[test]
    fn two_launchers_in_two_processes_do_not_name_the_same_session() {
        extern crate std;
        let dir = std::env::temp_dir().join(alloc::format!(
            "rgy-launcher-session-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the folder is made");
        let file = dir.join("session");
        let exe = std::env::current_exe().expect("the test binary");
        let child = std::process::Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                "app::tests::the_child_process_names_a_session",
            ])
            .env("RGY_LAUNCHER_SESSION_FILE", &file)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("the test binary runs");
        let out = child.wait_with_output().expect("the child finishes");
        assert!(
            out.status.success(),
            "the child must succeed; stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let said = std::fs::read_to_string(&file).expect("the child said which session it named");
        let theirs: u64 = said
            .trim()
            .parse()
            .expect("the child's session is a number");
        let mut app = App::new();
        app.show();
        let ours = app.session();
        assert_ne!(ours, theirs, "two launchers named the same session: {ours}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_toggle_shows_and_hides() {
        let mut app = App::new();
        app.toggle();
        assert!(app.is_visible());
        app.toggle();
        assert!(!app.is_visible());
    }

    #[test]
    fn the_short_words_reach_the_engine_rewritten() {
        let mut app = App::new();
        app.show();
        for ch in "pic: invoice".chars() {
            app.insert(ch);
        }
        assert_eq!(app.engine_query(), "type:image invoice");
    }

    /// A keystroke changes the question the engine is asked.
    ///
    /// The question is the model: the engine is asked what the user typed,
    /// and a keystroke that did not change it would be a keystroke the
    /// daemon never hears about.
    #[test]
    fn typing_asks_the_daemon_again() {
        let mut app = App::new();
        app.show();
        app.insert('a');
        assert_eq!(app.query().text(), "a");
        assert_eq!(
            app.engine_query(),
            "a",
            "the engine is asked the new question"
        );
    }

    /// A paste is a keystroke that arrived in bulk: the launcher has to
    /// ask the daemon again, exactly as it does for a letter.
    ///
    /// What is checked is the **question**: the text the user pasted is
    /// the text the engine is asked, in the engine's own words.
    #[test]
    fn a_paste_asks_the_daemon_again() {
        let mut app = App::new();
        app.show();
        app.insert_str("invoice");
        assert_eq!(app.query().text(), "invoice");
        assert_eq!(
            app.engine_query(),
            "invoice",
            "the engine is asked the pasted question"
        );
        assert_eq!(app.content_query(), None, "and there is no content part");
        // A paste that carries the content prefix is the second layer's:
        // the names go to the engine and the pattern stays with the
        // content layer.
        app.insert_str(" grep:total");
        assert_eq!(app.query().text(), "invoice grep:total");
        assert_eq!(app.engine_query(), "invoice");
        assert_eq!(app.content_query().as_deref(), Some("grep:total"));
    }

    #[test]
    fn the_menu_needs_a_result_to_act_on() {
        let mut app = App::new();
        app.show();
        assert!(!app.open_menu(), "there is nothing to act on");
        app.set_results(vec![row(0)]);
        assert!(app.open_menu());
        assert_eq!(app.mode(), Mode::Menu);
        app.menu_closed();
        assert_eq!(app.mode(), Mode::Typing);
    }

    #[test]
    fn the_menu_is_closed_when_the_window_goes_away() {
        let mut app = App::new();
        app.show();
        app.set_results(vec![row(0)]);
        app.open_menu();
        app.hide();
        assert_eq!(app.mode(), Mode::Hidden);
    }

    #[test]
    fn the_keys_mean_the_actions() {
        let app = App::new();
        assert_eq!(app.action_for("enter"), Some(Action::Open));
        assert_eq!(app.action_for("ctrl+enter"), Some(Action::Open));
        // Shift+Enter expands the multiline input box; Alt+Enter is not Open.
        assert_eq!(app.action_for("shift+enter"), None);
        assert_eq!(app.action_for("alt+enter"), None);
        assert_eq!(app.action_for("ctrl+shift+enter"), None);
        assert_eq!(app.action_for("ctrl+c"), Some(Action::CopyPath));
        assert_eq!(app.action_for("ctrl+p"), Some(Action::Preview));
        assert_eq!(app.action_for("ctrl+k"), Some(Action::Menu));
        assert_eq!(app.action_for("f5"), None);
    }

    #[test]
    fn the_window_is_the_field_and_the_results() {
        let mut app = App::new();
        app.show();
        app.set_results(vec![row(0), row(1), row(2)]);
        let l = app.layout();
        assert_eq!(l.rows, 3);
        assert!(
            l.height() > l.input_height,
            "the window grew for the results"
        );
    }

    #[test]
    fn a_command_line_is_not_a_search() {
        let mut app = App::new();
        app.show();
        for ch in ">folder".chars() {
            app.insert(ch);
        }
        assert!(app.is_command());
        assert_eq!(app.command(), Some(Action::OpenFolder));
    }

    #[test]
    fn a_word_without_the_prefix_is_a_search() {
        let mut app = App::new();
        app.show();
        for ch in "folder".chars() {
            app.insert(ch);
        }
        assert!(!app.is_command());
        assert_eq!(app.command(), None);
    }

    #[test]
    fn the_preview_is_closed_by_the_window_going_away() {
        let mut app = App::new();
        app.show();
        app.set_preview(Preview {
            title: "notes.txt".to_string(),
            lines: alloc::vec!["first line".to_string()],
            ..Preview::default()
        });
        assert!(app.preview().is_some());
        assert!(app.close_preview());
        assert!(app.preview().is_none());
        app.set_preview(Preview::default());
        app.hide();
        assert!(app.preview().is_none());
    }

    /// The details are a line of the panel, and the geometry counts them.
    ///
    /// The panel is measured in lines, and the caller's second line is one
    /// of them: a panel that did not count it would cut the last line of
    /// the file off, and a panel that counted it when it was empty would
    /// leave a blank line under the title.
    #[test]
    fn the_panel_counts_the_details_as_one_of_its_lines() {
        let mut app = App::new();
        app.show();
        app.set_preview(Preview {
            title: "notes.txt".to_string(),
            lines: alloc::vec!["first".to_string(), "second".to_string()],
            ..Preview::default()
        });
        let without = app.layout().preview;
        app.set_preview(Preview {
            title: "notes.txt".to_string(),
            lines: alloc::vec!["first".to_string(), "second".to_string()],
            details: alloc::vec!["840 B · document".to_string()],
            ..Preview::default()
        });
        assert_eq!(
            app.layout().preview,
            without + 1,
            "the details take one line"
        );
        assert_eq!(
            app.preview().map(Preview::line_count),
            Some(without + 1),
            "and the count is the panel's own"
        );
    }

    /// The star key is followed by the panel while it is open.
    ///
    /// The panel says whether its file is starred, and the key changes
    /// that answer with the panel on the screen: a panel that kept the
    /// answer it had when it opened sends the user to close it and open
    /// it again for a fact the window already has.
    #[test]
    fn the_panel_follows_the_star_key() {
        let mut app = App::new();
        app.show();
        app.set_preview(Preview {
            title: "notes.txt".to_string(),
            ..Preview::default()
        });
        assert!(!app.preview().expect("the panel is there").starred);
        app.set_preview_starred(true);
        assert!(app.preview().expect("the panel is there").starred);
        app.set_preview_starred(false);
        assert!(!app.preview().expect("the panel is there").starred);
        // And a window with no panel has nothing to change.
        app.close_preview();
        app.set_preview_starred(true);
        assert!(app.preview().is_none());
    }

    #[test]
    fn the_page_moves_by_the_height_of_the_list() {
        let mut app = App::new();
        app.show();
        app.set_visible_rows(3);
        app.set_results((0..10).map(row).collect());
        app.select_page(true);
        assert_eq!(app.results().selected(), Some(3));
        app.select_page(false);
        assert_eq!(app.results().selected(), Some(0));
    }

    #[test]
    fn the_window_is_sized_for_the_rows_it_shows_and_not_for_all_of_them() {
        let mut app = App::new();
        app.show();
        app.set_results((0..50).map(row).collect());
        assert_eq!(
            app.results().window(),
            (0, DEFAULT_VISIBLE_ROWS),
            "the window shows a screenful and not the whole answer"
        );
        assert_eq!(
            app.layout().rows as usize,
            DEFAULT_VISIBLE_ROWS,
            "the window is sized for what it shows"
        );
    }

    #[test]
    fn the_host_can_narrow_the_window() {
        let mut app = App::new();
        app.show();
        app.set_results((0..50).map(row).collect());
        app.set_visible_rows(5);
        assert_eq!(app.results().window(), (0, 5));
        assert_eq!(app.layout().rows, 5);
    }

    #[test]
    fn the_list_scrolls_when_it_is_longer_than_the_window() {
        let mut app = App::new();
        app.show();
        app.set_visible_rows(3);
        app.set_results((0..10).map(row).collect());
        assert_eq!(app.results().window(), (0, 3));
        // The selection walks down and the window follows it.
        for _ in 0..3 {
            app.select_next();
        }
        assert_eq!(app.results().selected(), Some(3));
        assert_eq!(app.results().window(), (1, 3), "the window moved down");
        // And it comes back up.
        for _ in 0..3 {
            app.select_previous();
        }
        assert_eq!(app.results().selected(), Some(0));
        assert_eq!(app.results().window(), (0, 3), "the window went back");
    }

    #[test]
    fn the_selection_stays_in_the_window_when_the_answer_is_long() {
        // The window is the default's, and the answer is longer than it:
        // the row the user is on is a row the user can see.
        let mut app = App::new();
        app.show();
        app.set_results((0..50).map(row).collect());
        for _ in 0..DEFAULT_VISIBLE_ROWS {
            app.select_next();
        }
        let (top, count) = app.results().window();
        let selected = app.results().selected().unwrap_or(0);
        assert!(selected >= top, "the selection is not above the window");
        assert!(
            selected < top + count,
            "the selection is not below the window: {selected} in {top}..{top}"
        );
    }

    #[test]
    fn the_rows_that_fit_are_the_ones_the_geometry_holds() {
        // The chrome is the field, the padding and the border; the rest of
        // the screen is rows.
        let layout = Layout::default();
        let room = |screen: u32| (screen - layout.height()) / layout.row_height;
        // A screen that holds fewer rows than the launcher wants gets the
        // rows it holds: the geometry is the first rule.
        assert!(
            room(480) < DEFAULT_VISIBLE_ROWS as u32,
            "the screen is the small one"
        );
        assert_eq!(rows_that_fit(480), room(480) as usize);
        // A screen that holds more than the default gets the room, up to
        // the ceiling: the twelve rows it used to stop at left two thirds
        // of a 1080p display empty under the list.
        assert!(
            room(1080) > DEFAULT_VISIBLE_ROWS as u32,
            "the screen is the big one"
        );
        assert!(
            room(1080) < MAX_VISIBLE_ROWS as u32,
            "and it holds fewer rows than the ceiling"
        );
        assert_eq!(rows_that_fit(1080), room(1080) as usize);
        // A screen that holds more than the ceiling gets the ceiling and
        // not the room: a box that covers the display is a box the user
        // cannot see past, and the list scrolls with the arrow keys.
        assert!(
            room(2160) > MAX_VISIBLE_ROWS as u32,
            "the 1440p screen holds more than the ceiling"
        );
        assert_eq!(rows_that_fit(2160), MAX_VISIBLE_ROWS);
        // And a screen too short for the window still gets a row.
        assert_eq!(rows_that_fit(10), 1);
    }

    /// A short work area with the window below its top leaves less room
    /// than the whole area, and the rows have to be counted in that room.
    ///
    /// 1080 device pixels at 200% are 540 model units; an anchor 18% down
    /// leaves 443 of them. Counted from the whole 540 the launcher asks
    /// for twelve rows (497 units) into a window the platform clips to
    /// 443, and the bottom rows are cut off.
    #[test]
    fn a_short_work_area_below_an_offset_keeps_the_rows_in_the_room() {
        let area = 540u32;
        let anchor_y = 180u32; // the default vertical anchor, in permille
        let room = room_below_anchor(area, anchor_y);
        assert!(room < area, "the anchor leaves less than the whole area");

        let rows = rows_that_fit(room) as u32;
        let height = Layout::with_rows(rows).height();
        assert!(
            height <= room,
            "the rows fit in the room below the anchor: {height} <= {room}"
        );

        // Counted from the whole area (what the bug did), the same window
        // asks for more rows than the clipped window can show.
        let naive = Layout::with_rows(rows_that_fit(area) as u32).height();
        assert!(
            naive > room,
            "the whole area asks for a window taller than the room: {naive} > {room}"
        );
    }

    #[test]
    fn the_default_window_fits_on_the_smallest_screen_there_is() {
        let layout = Layout::with_rows(DEFAULT_VISIBLE_ROWS as u32);
        assert!(
            layout.height() <= 768,
            "the default window is {} pixels tall",
            layout.height()
        );
    }

    #[test]
    fn the_engine_query_and_the_scope_are_the_same_string() {
        // The names the content layer reads are the names the engine
        // ranks, and the engine is asked for both in its own words: the
        // launcher has a `pic:` and the engine has a `type:image`.
        let mut app = App::new();
        app.show();
        for ch in "pic: grep:total".chars() {
            app.insert(ch);
        }
        let split = app.query().split();
        assert_eq!(split.names, "pic:");
        assert_eq!(app.engine_query(), "type:image");
        assert_eq!(
            app.engine_query(),
            crate::layer::scope_query(split.names),
            "the scope and the query are one string"
        );
    }

    #[test]
    fn a_delete_deletes_at_the_caret() {
        let mut app = App::new();
        app.insert_str("abc");
        app.move_left();
        app.move_left();
        assert!(app.delete_forward(), "the character under the caret went");
        assert_eq!(app.query().text(), "ac");
        assert_eq!(app.query().caret(), 1, "the caret stayed where it was");
    }

    #[test]
    fn a_delete_at_the_end_of_the_field_deletes_nothing() {
        let mut app = App::new();
        app.insert_str("abc");
        assert!(
            !app.delete_forward(),
            "the end of the field has nothing to delete"
        );
        assert_eq!(app.query().text(), "abc");
    }

    /// The app asks the two layers the two questions.
    ///
    /// The engine is asked the name part in the engine's words, and the
    /// content layer is asked the content part as it was typed: the
    /// launcher's `pic:` is the engine's `type:image`.
    #[test]
    fn the_app_asks_the_two_layers_the_two_questions() {
        let mut app = App::new();
        app.show();
        for ch in "pic: invoice grep:total".chars() {
            app.insert(ch);
        }
        assert_eq!(app.layer(), crate::layer::Layer::Content);
        assert_eq!(app.engine_query(), "type:image invoice");
        assert_eq!(app.content_query().as_deref(), Some("grep:total"));
    }

    #[test]
    fn the_menu_has_a_selection_that_moves() {
        let mut app = App::new();
        app.show();
        app.set_results(vec![row(0)]);
        app.open_menu();
        assert_eq!(app.menu_index(), 0);
        assert_eq!(app.menu_action(), Some(Action::Open));
        app.menu_next();
        assert_eq!(app.menu_action(), Some(Action::OpenFolder));
        app.menu_previous();
        assert_eq!(app.menu_action(), Some(Action::Open));
        // And it wraps: the menu is a circle, not a list with a bottom.
        app.menu_previous();
        assert_eq!(
            app.menu_action(),
            app.menu_actions().last().copied(),
            "the selection went round"
        );
    }

    /// The menu lists the actions of the selected row.
    ///
    /// The list follows the row: a folder is not offered the preview and
    /// a document is. What the keyboard walks is what the menu shows,
    /// and what it shows depends on what is selected.
    #[test]
    fn the_menu_lists_the_actions_of_the_selected_row() {
        let mut app = App::new();
        app.show();
        app.set_results(vec![
            Row::new("/a/folder".to_string(), 0).with_folder(true),
            Row::new("/a/notes.txt".to_string(), 1),
        ]);
        assert!(
            !app.menu_actions().contains(&Action::Preview),
            "a folder is not previewed"
        );
        app.select_next();
        assert!(
            app.menu_actions().contains(&Action::Preview),
            "a document is"
        );
        // And with no row there is nothing to act on.
        app.set_results(Vec::new());
        assert!(app.menu_actions().is_empty());
    }

    /// The keyboard walks the actions that are offered.
    ///
    /// The circle the menu walks is the list the row offers: a folder's
    /// list has three entries and a document's has four, and the walk
    /// never lands on an action that is not there.
    #[test]
    fn the_menu_walks_the_actions_that_are_offered() {
        let mut app = App::new();
        app.show();
        app.set_results(vec![Row::new("/a/folder".to_string(), 0).with_folder(true)]);
        app.open_menu();
        assert_eq!(app.menu_action(), Some(Action::Open));
        app.menu_next();
        assert_eq!(app.menu_action(), Some(Action::OpenFolder));
        app.menu_next();
        assert_eq!(app.menu_action(), Some(Action::CopyPath));
        app.menu_next();
        assert_eq!(app.menu_action(), Some(Action::OpenTerminal));
        app.menu_next();
        assert_eq!(app.menu_action(), Some(Action::CopyName));
        app.menu_next();
        assert_eq!(app.menu_action(), Some(Action::CopyFolder));
        app.menu_next();
        assert_eq!(app.menu_action(), Some(Action::Ignore));
        // And the circle closes on the first one: there is no preview to
        // walk to.
        app.menu_next();
        assert_eq!(app.menu_action(), Some(Action::Open));
        assert_eq!(app.menu_index(), 0);
    }

    /// The window carries the column of actions while the menu has the
    /// keyboard, and only then.
    ///
    /// The column is inside the window: the results give up the room and
    /// the window does not grow — a window that moved under the user's
    /// hands every time the actions opened is a window they fight. It used
    /// to be there from the first answer on, as a legend: a fifth of the
    /// window spent on a list the arrows did not move. While the user
    /// types, the names have the whole width.
    #[test]
    fn the_layout_carries_the_column_while_the_menu_has_the_keyboard() {
        let mut app = App::new();
        app.show();
        app.set_results(vec![row(0), row(1), row(2), row(3), row(4), row(5)]);
        let typing = app.layout();
        assert_eq!(
            typing.side_bar_width(),
            0,
            "the column is not there while the user types"
        );
        app.open_menu();
        let open = app.layout();
        assert_eq!(
            open.side_bar_width(),
            SIDE_BAR_WIDTH,
            "and it is while the menu is up"
        );
        assert_eq!(open.width, typing.width, "the window did not grow");
        assert!(
            open.list_width() < typing.list_width(),
            "the results gave up the room of the column"
        );
        // The column lives in the room the results give up: the window
        // is as tall as the results and not a unit more.
        assert_eq!(
            open.height(),
            Layout::with_rows(6).height(),
            "the column did not make the window taller"
        );
        // The menu closed is the whole width again, and the window is
        // where it was.
        app.menu_closed();
        assert_eq!(app.layout().list_width(), typing.list_width());
        assert_eq!(app.layout().width, typing.width);
    }

    /// A window with one result is shorter than the column: a column that
    /// does not fit is not drawn half of itself, menu or no menu.
    #[test]
    fn the_column_is_not_carried_where_it_does_not_fit() {
        let mut app = App::new();
        app.show();
        app.set_results(vec![row(0)]);
        app.open_menu();
        assert_eq!(app.mode(), Mode::Menu);
        assert_eq!(
            app.layout().side_bar_width(),
            0,
            "one result is not room for the column"
        );
    }

    /// A refined answer keeps the selection on the file, and a new
    /// question's answer does not.
    #[test]
    fn a_refined_answer_keeps_the_selection_and_a_new_one_does_not() {
        let mut app = App::new();
        app.show();
        app.set_results(vec![row(0), row(1), row(2)]);
        app.select_next();
        app.select_next();
        app.refine_results(vec![row(9), row(2), row(0)]);
        assert_eq!(
            app.current().map(|row| row.path.as_str()),
            Some("/a/file2.txt"),
            "the selection followed the file"
        );
        app.set_results(vec![row(9), row(2), row(0)]);
        assert_eq!(
            app.current().map(|row| row.path.as_str()),
            Some("/a/file9.txt"),
            "a new question's answer starts at its first row"
        );
    }

    /// Ctrl+Left and Ctrl+Right walk the caret by words, and Tab finishes
    /// a filter word at the caret.
    #[test]
    fn the_caret_walks_by_words_and_tab_finishes_a_filter() {
        let mut app = App::new();
        app.show();
        app.insert_str("one two");
        app.move_word_left();
        assert_eq!(&app.query().text()[..app.query().caret()], "one ");
        app.move_word_right();
        assert_eq!(app.query().caret(), 7, "the end of the text");
        assert_eq!(app.complete_filter(), None, "no filter word is being typed");
        app.clear_query();
        app.insert_str("invoice gr");
        assert_eq!(app.complete_filter(), Some("ep:"));
    }

    /// The help panel holds the keyboard while it is open, brings its own
    /// room, covers the rows from the pointer, and does not survive its
    /// own window.
    #[test]
    fn the_help_panel_holds_the_keyboard_and_brings_its_own_room() {
        let mut app = App::new();
        app.show();
        app.set_results(Vec::new());
        let empty = app.layout();
        assert_eq!(empty.list_height(), 0, "no results, no list");
        assert!(!app.help_closed(), "nothing was open");
        app.set_help_rows(17);
        app.open_help();
        assert_eq!(app.mode(), Mode::Help);
        assert_eq!(
            app.layout().panel,
            17,
            "the geometry knows the panel's rows"
        );
        assert!(
            app.layout().height() > empty.height(),
            "the window grows for it"
        );
        assert_eq!(
            app.hit(300, app.layout().list_top()),
            Hit::Nothing,
            "the rows are covered"
        );
        // Any other panel is replaced: there is one keyboard.
        app.open_settings();
        assert_eq!(app.mode(), Mode::Settings);
        app.settings_closed();
        app.open_help();
        assert!(app.help_closed(), "Esc goes back to the field");
        assert_eq!(app.mode(), Mode::Typing);
        // And the window going away takes the help with it.
        app.open_help();
        app.hide();
        app.show();
        assert_eq!(
            app.mode(),
            Mode::Typing,
            "the panel does not survive its own window"
        );
    }

    /// A click lands on the row under it, on the action under it while the
    /// menu has the keyboard, and on nothing over a panel or the field.
    #[test]
    fn a_click_lands_on_what_is_under_it() {
        let mut app = App::new();
        app.show();
        app.set_visible_rows(3);
        app.set_results((0..10).map(row).collect());
        let l = app.layout();
        let row_h = l.row_height;
        assert_eq!(app.hit(300, 0), Hit::Nothing, "the field");
        assert_eq!(app.hit(300, l.list_top()), Hit::Row(0));
        assert_eq!(app.hit(300, l.list_top() + 2 * row_h), Hit::Row(2));
        assert_eq!(
            app.hit(300, l.list_top() + 3 * row_h),
            Hit::Nothing,
            "below the list"
        );
        // A list that has scrolled: the rows on the screen are the window's.
        app.select_row(7);
        // The window keeps the selection in it: the top is 5, and the
        // second row on the screen is the sixth of the list.
        assert_eq!(app.results().window().0, 5);
        assert_eq!(app.hit(300, l.list_top() + row_h), Hit::Row(6));
        // The preview covers the rows.
        app.set_preview(Preview::default());
        assert_eq!(
            app.hit(300, l.list_top()),
            Hit::Nothing,
            "under the preview"
        );
        app.close_preview();
        // The actions column, while the menu has the keyboard.
        app.set_visible_rows(12);
        app.set_results((0..10).map(row).collect());
        app.open_menu();
        let l = app.layout();
        let entry = l
            .entry_height(app.menu_actions().len() as u32)
            .expect("the column fits");
        let on_column = l.side_bar_left() + 10;
        assert_eq!(app.hit(on_column, l.list_top()), Hit::Action(0));
        assert_eq!(app.hit(on_column, l.list_top() + entry), Hit::Action(1));
        assert_eq!(
            app.hit(on_column, l.list_top() + 9 * entry),
            Hit::Nothing,
            "below the actions"
        );
        assert_eq!(
            app.hit(300, l.list_top()),
            Hit::Row(0),
            "the names are still rows"
        );
        // Without the keyboard for the menu there is no column.
        app.menu_closed();
        assert_eq!(app.hit(on_column, app.layout().list_top()), Hit::Row(0));
        // And the settings panel is over everything.
        app.open_settings();
        assert_eq!(app.hit(300, app.layout().list_top()), Hit::Nothing);
    }

    /// The wheel moves the selection three rows a notch, down the list
    /// for a turn away from the user, and the window follows.
    #[test]
    fn the_wheel_moves_the_selection_by_three_rows_a_notch() {
        let mut app = App::new();
        app.show();
        app.set_visible_rows(3);
        app.set_results((0..30).map(row).collect());
        app.wheel(-2);
        assert_eq!(app.results().selected(), Some(0), "the top is the top");
        app.wheel(1);
        assert_eq!(app.results().selected(), Some(3));
        app.wheel(2);
        assert_eq!(app.results().selected(), Some(9));
        assert_eq!(app.results().window().0, 7, "and the window followed");
        app.wheel(-1);
        assert_eq!(app.results().selected(), Some(6));
        app.wheel(100);
        assert_eq!(app.results().selected(), Some(29), "the end is the end");
        assert_eq!(WHEEL_ROWS, 3);
    }

    /// Ctrl+Up and Ctrl+Down walk the queries the user used, and the
    /// field goes back to what it held when the walk began.
    #[test]
    fn the_field_walks_the_queries_the_user_used() {
        let mut app = App::new();
        // Nothing was ever used: the keys do nothing and ask nothing.
        assert!(!app.query_older());
        assert!(!app.query_newer());
        app.show();
        app.insert_str("one");
        let one = app.query().text().to_string();
        assert!(
            app.remember_query(&one),
            "the query of a result that was opened"
        );
        app.clear_query();
        app.insert_str("two");
        let two = app.query().text().to_string();
        assert!(app.remember_query(&two));
        assert!(
            !app.remember_query(&two),
            "the same query again is already the newest: nothing to write"
        );
        assert_eq!(app.queries().len(), 2);

        // A draft is typed, and the walk begins from it.
        app.clear_query();
        app.insert_str("inv");
        assert!(app.query_older());
        assert_eq!(app.query().text(), "two", "the newest comes first");
        assert_eq!(
            app.query().caret(),
            3,
            "the caret is at the end of the recalled query"
        );
        assert!(app.query_older());
        assert_eq!(app.query().text(), "one");
        assert!(!app.query_older(), "and the oldest is the end of the walk");
        assert_eq!(app.query().text(), "one");
        assert!(app.query_newer());
        assert_eq!(app.query().text(), "two");
        assert!(app.query_newer());
        assert_eq!(app.query().text(), "inv", "past the newest, the draft");
        assert!(!app.query_newer(), "and the walk is over");
        assert_eq!(app.query().text(), "inv");

        // A walk the user typed over starts again from the field.
        assert!(app.query_older());
        app.backspace();
        assert!(app.query_older());
        assert_eq!(
            app.query().text(),
            "two",
            "the newest, from the field as it is"
        );
        assert!(app.query_newer());
        assert_eq!(
            app.query().text(),
            "tw",
            "and the draft is what was typed over it"
        );
    }

    /// A draft that is the newest query is left on the field by the first
    /// Ctrl+Up, which asks nothing, and the second gives the one before.
    #[test]
    fn a_draft_that_is_the_newest_changes_nothing_and_walks_on() {
        let mut app = App::new();
        app.show();
        app.insert_str("one");
        let one = app.query().text().to_string();
        app.remember_query(&one);
        app.clear_query();
        app.insert_str("two");
        let two = app.query().text().to_string();
        app.remember_query(&two);
        assert!(!app.query_older(), "the field already holds the newest");
        assert_eq!(app.query().text(), "two");
        assert!(app.query_older());
        assert_eq!(app.query().text(), "one");
    }

    /// A command line and an empty field are not remembered.
    #[test]
    fn a_command_line_is_not_a_query_the_user_used() {
        let mut app = App::new();
        app.show();
        assert!(!app.remember_query(""), "an empty field");
        app.insert_str(">copy");
        let line = app.query().text().to_string();
        assert!(
            !app.remember_query(&line),
            "a command line is not a question"
        );
        assert!(app.queries().is_empty());
    }

    /// The width is the user's dimension, and the layout carries it.
    ///
    /// The default is the width the window has always had, a wider
    /// window is a wider layout, and a width outside the range the
    /// settings hold is clamped: the layout is asked for nothing it
    /// cannot carry.
    #[test]
    fn the_width_is_the_user_s_dimension_and_the_layout_carries_it() {
        let mut app = App::new();
        app.show();
        app.set_results(vec![row(0), row(1)]);
        assert_eq!(app.layout().width, 600, "the default is today's width");
        app.set_width(820);
        assert_eq!(app.width(), 820);
        assert_eq!(app.layout().width, 820, "the layout carries the width");
        assert_eq!(app.layout().height(), Layout::with_rows(2).height());
        app.set_width(10);
        assert_eq!(app.width(), 400, "the narrowest is the floor");
        app.set_width(100_000);
        assert_eq!(app.width(), 1000, "the widest is the ceiling");
    }

    /// The settings panel holds the keyboard while it is open, and gives
    /// it back when it closes.
    ///
    /// Like the menu: the rows wrap, the panel opens from the command
    /// bar and closes on Escape, and the window it returns to is the
    /// field it came from.
    #[test]
    fn the_settings_panel_holds_the_keyboard_while_it_is_open() {
        let mut app = App::new();
        app.show();
        app.open_settings();
        assert_eq!(app.mode(), Mode::Settings);
        assert_eq!(app.settings_index(), 0, "the first row is selected");
        app.settings_next(3);
        assert_eq!(app.settings_index(), 1);
        app.settings_next(3);
        app.settings_next(3);
        assert_eq!(app.settings_index(), 0, "the rows wrap");
        app.settings_previous(3);
        assert_eq!(app.settings_index(), 2, "the rows wrap backwards");
        app.settings_closed();
        assert_eq!(app.mode(), Mode::Typing, "the field has the keyboard back");
        // Hiding the window takes the panel with it: a window that comes
        // back up comes back to the field.
        app.open_settings();
        app.hide();
        app.show();
        assert_eq!(
            app.mode(),
            Mode::Typing,
            "the panel does not survive its own window"
        );
    }

    /// The settings panel makes its own room.
    ///
    /// The panel is a list the host draws, and a command line has **no
    /// results** — so a window sized from the results had no room for the
    /// panel at all, and the settings were adjusted by keys on a list that
    /// was drawn nowhere. The host says how many rows the panel draws and
    /// the geometry makes room for them, which is the same rule the
    /// preview follows.
    #[test]
    fn the_settings_panel_makes_its_own_room() {
        let mut app = App::new();
        app.show();
        // The field a command is typed into: the rows are empty, and the
        // window is as short as the field and the line under it.
        app.set_results(Vec::new());
        let empty = app.layout();
        assert_eq!(empty.list_height(), 0, "no results, no list");

        app.set_settings_rows(12);
        app.open_settings();
        let panel = app.layout();
        assert_eq!(panel.panel, 12, "the geometry knows the panel's rows");
        assert_eq!(
            panel.list_height(),
            12 * panel.row_height + crate::layout::PANEL_INSET * 2,
            "the panel brings the room it draws in"
        );
        assert!(
            panel.height() > empty.height(),
            "the window grows for the panel: {} against {}",
            panel.height(),
            empty.height()
        );

        // The panel closed is the results' size again.
        app.settings_closed();
        assert_eq!(app.layout().list_height(), 0, "the room goes with it");
    }

    /// The settings panel owns the whole content width, with or without
    /// stale results on the screen.
    ///
    /// The actions column used to be added in `Mode::Settings` too: an
    /// inert legend while the panel had the keyboard. With results left
    /// over from the last answer the column took `SIDE_BAR_WIDTH` away
    /// from the panel, so its label and value columns changed width
    /// depending on whether stale results happened to be there. The
    /// column is gated on the modes where the actions are reachable, and
    /// `paint::model_of` gates it the same way.
    #[test]
    fn the_settings_panel_has_the_same_room_with_or_without_stale_results() {
        let mut app = App::new();
        app.show();
        app.set_settings_rows(12);
        app.open_settings();

        // A command line: `>settings` has no results at all.
        app.set_results(Vec::new());
        let without = app.layout();

        // The same panel with the last answer's rows still on the screen:
        // four rows are enough that the column would have fit before the
        // gate.
        app.set_results(vec![row(0), row(1), row(2), row(3)]);
        let with = app.layout();

        assert_eq!(app.mode(), Mode::Settings);
        assert_eq!(
            without.side_bar_width(),
            0,
            "the panel, not the actions, has the keyboard"
        );
        assert_eq!(
            with.side_bar_width(),
            0,
            "stale results do not put the actions column back"
        );
        assert_eq!(
            with.list_width(),
            without.list_width(),
            "the panel owns the whole content width either way"
        );
        assert_eq!(with.panel, without.panel, "the panel has the same rows");
    }

    /// Each tab keeps the list it was showing: switching away and back
    /// shows the same rows, the same selection and the same place.
    #[test]
    fn each_tab_keeps_the_list_it_was_showing() {
        let mut app = App::new();
        app.show();
        app.set_tabs(crate::tabs::Tabs::of([
            crate::tabs::Tab::of("a"),
            crate::tabs::Tab::of("b"),
        ]));
        app.set_results(vec![
            Row::new("/a/one.txt".to_string(), 0),
            Row::new("/a/two.txt".to_string(), 0),
        ]);
        app.select_row(1);
        // The other tab has never been looked at: it shows nothing.
        app.next_tab();
        assert!(
            app.results().items().is_empty(),
            "a tab nobody has been on shows an empty list"
        );
        // And back: the list is as it was left.
        app.prev_tab();
        assert_eq!(app.results().items().len(), 2, "the rows came back");
        assert_eq!(app.results().selected(), Some(1), "and the selection");
    }

    /// The memory follows the tab and not the place: a tab that was dragged
    /// to another place still shows the list it was showing.
    #[test]
    fn the_memory_follows_a_tab_that_moved() {
        let mut app = App::new();
        app.show();
        let mut tabs =
            crate::tabs::Tabs::of([crate::tabs::Tab::of("a"), crate::tabs::Tab::of("b")]);
        app.set_tabs(tabs.clone());
        app.set_results(vec![Row::new("/a/one.txt".to_string(), 0)]);
        // The settings drag the first tab to the end.
        assert!(tabs.move_tab(0, 1));
        app.set_tabs(tabs);
        app.select_tab(1);
        assert_eq!(
            app.results().items().len(),
            1,
            "the dragged tab still has the list it was showing"
        );
    }

    /// The order the user chose joins the question **last**, so it wins
    /// over a `sort:` a tab's preset carries; the default adds nothing.
    #[test]
    fn the_chosen_order_joins_the_question_last() {
        let mut app = App::new();
        app.show();
        app.set_tabs(crate::tabs::Tabs::of([crate::tabs::Tab::with(
            "a",
            "ext:pdf sort:score",
        )]));
        assert_eq!(
            app.composed().names,
            "ext:pdf sort:score",
            "the default adds nothing, so a tab's own order stands"
        );
        app.set_sort(crate::order::Sort::Modified);
        assert_eq!(
            app.composed().names,
            "ext:pdf sort:score sort:mtime",
            "the chosen order is last, and the engine keeps the last one"
        );
    }

    /// The context menu is a header and one row per order, the mark is on
    /// the order the list is in, and the mark never lands on the header.
    #[test]
    fn the_context_menu_offers_the_orders_and_marks_the_one_in_use() {
        let mut app = App::new();
        app.show();
        app.open_context();
        assert_eq!(app.mode(), Mode::Context);
        let rows = app.context_rows(crate::text::Lang::English);
        assert_eq!(rows.len(), 1 + crate::order::Sort::ALL.len());
        assert_eq!(rows[0].0, "list order", "the first row is the header");
        assert_eq!(rows[1].1, "✓", "the mark is on the order in use");
        assert_eq!(rows[2].1, "", "and on no other");
        assert_eq!(app.context_index(), 1, "the mark starts on the first order");
        app.context_next();
        assert_eq!(app.context_index(), 2);
        app.context_previous();
        app.context_previous();
        assert_eq!(
            app.context_index(),
            crate::order::Sort::ALL.len(),
            "it wraps to the last order and never to the header"
        );
        assert_eq!(app.context_choose(), Some(crate::order::Sort::Index));
        assert_eq!(app.mode(), Mode::Typing, "choosing closes the menu");
        assert!(!app.context_closed(), "and it is not open to close again");
    }

    /// A star is the user's word about the file under the mark: the model
    /// toggles it in the set, flips the row's own flag and answers the path
    /// and the state it is in now. Nothing here touches a file.
    #[test]
    fn toggling_the_star_answers_the_path_and_the_new_state() {
        let mut app = App::new();
        let mut stars = Stars::new();
        app.set_results(alloc::vec![row(0), row(1)]);
        app.select_next();
        assert_eq!(
            app.toggle_star(&mut stars),
            Some(("/a/file1.txt".to_string(), true)),
            "the selected row's file is starred"
        );
        assert!(stars.contains("/a/file1.txt"));
        assert!(app.results().items()[1].starred, "the row carries the mark");
        assert!(!app.results().items()[0].starred, "and no other row does");
        // The same key takes it away again.
        assert_eq!(
            app.toggle_star(&mut stars),
            Some(("/a/file1.txt".to_string(), false))
        );
        assert!(stars.is_empty());
        assert!(!app.results().items()[1].starred);
        // The list did not move: a star is a mark and not an order.
        assert_eq!(app.results().selected(), Some(1));
    }

    /// A click names a row, and a row that is not there is no star at all.
    #[test]
    fn a_click_stars_the_row_it_names_and_nothing_else() {
        let mut app = App::new();
        let mut stars = Stars::new();
        app.set_results(alloc::vec![row(0), row(1)]);
        assert_eq!(
            app.star_row(0, &mut stars),
            Some(("/a/file0.txt".to_string(), true))
        );
        assert!(app.results().items()[0].starred);
        assert_eq!(app.star_row(7, &mut stars), None, "there is no seventh row");
        assert_eq!(stars.len(), 1, "and no star was made for it");
        // An empty list has no selection to star.
        let mut empty = App::new();
        assert_eq!(empty.toggle_star(&mut stars), None);
    }

    /// The advanced mode is the session's own: off to begin with, and what
    /// the model says it is.
    #[test]
    fn the_advanced_mode_is_off_until_it_is_turned_on() {
        let mut app = App::new();
        assert!(!app.advanced(), "a launcher nobody asked is not advanced");
        app.set_advanced(true);
        assert!(app.advanced());
        app.set_advanced(false);
        assert!(!app.advanced());
    }

    #[test]
    fn panels_hit_test_scroll_and_palette_work() {
        let mut app = App::new();
        app.show();
        app.set_results((0..5).map(row).collect());
        assert!(app.select_visible(2));
        assert_eq!(app.results().selected(), Some(2));

        app.open_context();
        let layout = app.layout();
        let y = layout.list_top() + crate::layout::PANEL_INSET + layout.row_height * 2 + 2;
        assert_eq!(app.hit(100, y), Hit::PanelRow(2));

        app.open_palette(alloc::vec![
            (">open".to_string(), "Open".to_string()),
            (">settings".to_string(), "Settings".to_string()),
        ]);
        assert_eq!(app.mode(), Mode::Palette);
        app.palette_next();
        assert_eq!(app.palette_index(), 1);
        assert!(app.close_palette());

        app.set_preview(Preview {
            title: "a.txt".to_string(),
            lines: (1..=30).map(|i| alloc::format!("line {i}")).collect(),
            ..Preview::default()
        });
        assert!(app.scroll_preview(5));
        assert_eq!(app.preview().unwrap().scroll, 5);
    }

    #[test]
    fn multi_select_marks_and_item_metadata_formatting() {
        let mut app = App::new();
        app.show();
        app.set_results(vec![row(0), row(1), row(2)]);
        assert_eq!(app.toggle_mark(1), Some(("/a/file1.txt".to_string(), true)));
        assert!(app.is_marked("/a/file1.txt"));
        assert!(app.results().items()[1].marked);
        assert_eq!(app.marked_count(), 1);

        // Refining results keeps the mark intact.
        app.refine_results(vec![row(1), row(0)]);
        assert!(app.results().items()[0].marked);
        assert!(!app.results().items()[1].marked);

        assert_eq!(
            app.toggle_mark(0),
            Some(("/a/file1.txt".to_string(), false))
        );
        assert_eq!(app.marked_count(), 0);
        app.toggle_mark(1);
        app.clear_marks();
        assert_eq!(app.marked_count(), 0);
        assert!(!app.results().items()[1].marked);

        let meta = App::format_item_meta(Some(1536), Some(7200), Some("rs"), Some("pt-br"));
        assert_eq!(meta, "1.5 KiB · 2h · rs · PT-BR");

        // `hide()` keeps the marks (I8) and split preview still allows left-pane clicks & modal wheel.
        app.toggle_mark(1);
        assert_eq!(app.marked_count(), 1);
        let y = app.layout().list_top() + 5;
        assert!(matches!(app.hit_with_split(40, y, true), Hit::Row(_)));
        assert_eq!(app.hit_with_split(400, y, true), Hit::Nothing);

        app.open_settings();
        app.set_settings_rows(10);
        app.wheel_with_split(1, true);
        assert_eq!(app.settings_index(), 1);

        app.hide();
        assert_eq!(
            app.marked_count(),
            1,
            "marks survive the window hiding (I8)"
        );
        app.show();
        assert_eq!(app.marked_count(), 1, "and come back with the window");
    }

    #[test]
    fn symlinks_setting_applies_only_to_non_empty_queries_and_respects_override() {
        let mut app = App::new();
        app.set_symlinks(crate::settings::SymlinkFilter::Dedup);
        assert!(
            app.composed().as_text().is_empty(),
            "empty bar must stay empty for hint/recent/stars views"
        );

        app.insert_str("report");
        assert_eq!(app.composed().names, "report links:dedup");

        app.clear_query();
        app.insert_str("links:show report");
        assert_eq!(app.composed().names, "links:show report");
    }
}
