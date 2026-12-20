// SPDX-License-Identifier: Apache-2.0

//! Launcher UI state machine (`no_std`).
//!
//! Tracks the active [`Mode`] (`Hidden`, `Typing`, `Menu`, and modal overlay panels),
//! query input, tabs, selection, and pending preview. Results from the previous answer
//! remain visible across keystrokes to avoid flicker, and the preview overlays the list
//! rather than replacing the mode.

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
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

/// Default rows moved per wheel notch when `wheel.delta` is unset.
pub const WHEEL_ROWS: i32 = 1;

/// Element under a window point in model coordinates (top-left origin).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// Result row index in the full list.
    Row(usize),
    /// Action index in the menu sidebar.
    Action(usize),
    /// Row index in the full list of an active overlay panel.
    PanelRow(usize),
    /// Input field, margins, or overlay preview.
    Nothing,
}

/// Maximum rows shown regardless of screen height (ceiling of [`rows_that_fit`]).
pub const MAX_VISIBLE_ROWS: usize = 30;

/// Default row count before the host calls [`App::set_visible_rows`].
pub const DEFAULT_VISIBLE_ROWS: usize = 12;

/// Tab strip height in model units, shared by rendering and hit-testing.
pub const TAB_STRIP_HEIGHT: u32 = 26;

/// Show the transient hover `+` pill only with `< 2` tabs in `Typing`/`Menu`,
/// while `Ctrl+Alt` is held and the pointer hovers the window.
pub const fn show_hover_new_tab(
    tab_count: usize,
    mode: Mode,
    ctrl_alt: bool,
    hovering: bool,
) -> bool {
    tab_count < 2 && matches!(mode, Mode::Typing | Mode::Menu) && ctrl_alt && hovering
}

/// Rows fitting in `screen_height` (the room from [`room_below_anchor`], not the
/// full work area), clamped to `1..=MAX_VISIBLE_ROWS`.
pub fn rows_that_fit(screen_height: u32) -> usize {
    let layout = Layout::default();
    let room = screen_height.saturating_sub(layout.height());
    (room / layout.row_height).clamp(1, MAX_VISIBLE_ROWS as u32) as usize
}

/// Room remaining below `anchor_y` (permille of `area_height`), leaving at least 1 unit
/// so [`rows_that_fit`] matches the platform's clipped window height.
pub fn room_below_anchor(area_height: u32, anchor_y: u32) -> u32 {
    let taken = area_height.saturating_mul(anchor_y.min(1000)) / 1000;
    let offset = taken.min(area_height.saturating_sub(1));
    area_height.saturating_sub(offset)
}

/// Active launcher mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Window hidden; launcher stays resident waiting for the hotkey.
    #[default]
    Hidden,
    /// Input field and result list.
    Typing,
    /// Action menu for the selected result.
    Menu,
    /// Settings overlay panel.
    Settings,
    /// Keyboard-shortcut help overlay panel.
    Help,
    /// New/edit tab dialog overlay.
    NewTab,
    /// Right-click list-order context menu.
    Context,
    /// Interactive command / filter-value completion palette (`>` / `/` / `type:`).
    Palette,
}

/// Which view is currently active inside the preview panel (`Tab` cycles).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreviewTab {
    /// Decoded/raw text content of the file (default).
    #[default]
    Content,
    /// Structural outline (headings, pages, sheets, tables, JSON keys).
    Outline,
    /// Adapter & filesystem metadata facts (`rgx --inspect`).
    Inspect,
}

impl PreviewTab {
    /// Cycle `Content -> Outline -> Inspect -> Content`.
    pub const fn next(self) -> PreviewTab {
        match self {
            PreviewTab::Content => PreviewTab::Outline,
            PreviewTab::Outline => PreviewTab::Inspect,
            PreviewTab::Inspect => PreviewTab::Content,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    /// The name of the file, as the panel's title.
    pub title: String,
    /// The lines of the file.
    pub lines: Vec<String>,
    /// Whether the previewed file is starred; updated in place on star toggles.
    pub starred: bool,
    /// Pre-formatted caller metadata lines (the model has no clock or filesystem);
    /// empty when unavailable so no placeholder row is drawn.
    pub details: Vec<String>,
    /// 1-based line number of `lines[0]` (or `lines[1]` if `lines[0]` is the
    /// `"… N lines above"` sentinel); 0 when line numbers do not apply.
    pub start_line: u32,
    /// 1-based line number to highlight inside the preview (from content matches).
    pub highlight_line: Option<u32>,
    /// Current vertical scroll offset in lines inside `lines`.
    pub scroll: usize,
    /// Active preview tab (`Content`, `Outline`, `Inspect`).
    pub tab: PreviewTab,
    /// Active in-preview find query (`Ctrl+F`).
    pub find_query: String,
    /// True while the in-preview find prompt owns keyboard input.
    pub find_active: bool,
    /// Zero-based indices into `lines` matching `find_query`.
    pub find_hits: Vec<usize>,
    /// Selected index into `find_hits`.
    pub find_index: usize,
}

impl Preview {
    /// Total panel height in lines: title, `details`, and up to 14 content lines.
    pub fn line_count(&self) -> u32 {
        self.lines.len().min(14) as u32 + 1 + self.details.len() as u32
    }

    /// Recompute `find_hits` (case-insensitive substring match) from `find_query`.
    pub fn recompute_find(&mut self) {
        self.find_hits.clear();
        self.find_index = 0;
        let q = self.find_query.trim().to_lowercase();
        if q.is_empty() {
            return;
        }
        for (idx, line) in self.lines.iter().enumerate() {
            if line.to_lowercase().contains(&q) {
                self.find_hits.push(idx);
            }
        }
        if let Some(&first) = self.find_hits.first() {
            self.scroll = first.saturating_sub(3);
            if self.start_line > 0 {
                self.highlight_line = Some(self.start_line.saturating_add(first as u32));
            }
        }
    }

    /// Jump to the next (`dir >= 0`) or previous (`dir < 0`) hit in `find_hits`.
    pub fn next_find(&mut self, dir: i32) -> bool {
        if self.find_hits.is_empty() {
            return false;
        }
        let len = self.find_hits.len() as isize;
        let delta = if dir < 0 { -1isize } else { 1isize };
        self.find_index = (self.find_index as isize + delta).rem_euclid(len) as usize;
        let line_idx = self.find_hits[self.find_index];
        self.scroll = line_idx.saturating_sub(3);
        if self.start_line > 0 {
            self.highlight_line = Some(self.start_line.saturating_add(line_idx as u32));
        }
        true
    }

    /// Compact header badge showing active tab, optional find state, and line position.
    pub fn status_badge(&self, lang: crate::text::Lang) -> String {
        let tab = crate::text::preview_tab_label(self.tab, lang);
        let total = self.lines.len();
        let line_pos = self.scroll.saturating_add(1).min(total.max(1));
        if self.find_active || !self.find_query.is_empty() {
            let count = if self.find_hits.is_empty() {
                String::from("0/0")
            } else {
                alloc::format!("{}/{}", self.find_index + 1, self.find_hits.len())
            };
            alloc::format!(
                "[{tab}] · /{} ({count}) · L {line_pos}/{total}",
                self.find_query
            )
        } else if total > 0 {
            alloc::format!("[{tab}] · L {line_pos}/{total}")
        } else {
            alloc::format!("[{tab}]")
        }
    }
}

/// Exclusive upper bound of client session ids: `[0, 2^52)`.
const CLIENT_SESSIONS: u64 = 1 << 52;

/// Inclusive lower bound of daemon session ids: `[2^52, 2^53)`.
const DAEMON_SESSIONS: u64 = 1 << 52;

/// JSON `f64` exact-integer ceiling (`2^53`); both client and daemon ids stay below it.
const WIRE_SESSIONS: u64 = 1 << 53;

/// Low bits reserved for the per-process window counter.
const COUNTER_BITS: u32 = 20;

const COUNTER_MASK: u64 = (1 << COUNTER_BITS) - 1;

/// Mask for the 32-bit process seed above the counter (ids stay in `[2^20, 2^52)`).
const SEED_MASK: u64 = (CLIENT_SESSIONS >> COUNTER_BITS) - 1;

// Keep client ids disjoint from daemon ids and all ids exact across JSON f64 round trips.
const _: () = assert!(CLIENT_SESSIONS <= DAEMON_SESSIONS);
const _: () = assert!(DAEMON_SESSIONS <= WIRE_SESSIONS);

/// Process seed distinguishing launcher instances; `0` means uninitialized.
static SEED: AtomicU64 = AtomicU64::new(0);

/// Process-wide window counter shared by all `App` instances.
static COUNTER: AtomicU64 = AtomicU64::new(1);

/// Static whose relocated address contributes ASLR entropy to [`process_seed`].
static ANCHOR: u8 = 0;

/// Allocate a fresh session id in `[2^20, 2^52)` (seed << 20 | counter) so neither
/// separate processes nor separate windows collide in the daemon's result-set cache.
fn next_session() -> u64 {
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed) & COUNTER_MASK;
    let seed = seed() & SEED_MASK;
    (seed << COUNTER_BITS) | counter
}

/// Return the lazily initialized, non-zero process seed.
fn seed() -> u64 {
    let taken = SEED.load(Ordering::Relaxed);
    if taken != 0 {
        return taken;
    }
    // Keep non-zero so 0 always means uninitialized.
    let computed = process_seed() | 1;
    match SEED.compare_exchange(0, computed, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => computed,
        Err(taken) => taken,
    }
}

/// Derive a `no_std` process seed by mixing stack, heap, and image addresses
/// (no clock or PID access); requires ASLR on at least one of those regions.
fn process_seed() -> u64 {
    let here = 0u8;
    let stack = core::ptr::addr_of!(here) as usize as u64;
    let block = Box::new(0u8);
    let heap = &*block as *const u8 as usize as u64;
    let image = core::ptr::addr_of!(ANCHOR) as usize as u64;
    mix(stack) ^ mix(heap.rotate_left(21)) ^ mix(image.rotate_left(42))
}

/// SplitMix64 finalizer.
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
    /// Filter preset tabs; the active tab's filters join user input via [`crate::tabs::compose`].
    tabs: Tabs,
    results: Results,
    /// Query history and walk state.
    queries: Queries,
    hotkey: DoubleCtrl,
    /// Daemon session id regenerated on each open from `Hidden`; `0` before first show.
    session: u64,
    /// Warnings from the last daemon answer.
    warnings: Vec<String>,
    /// Active preview overlay, if any.
    preview: Option<Preview>,
    /// Selected action index in `Mode::Menu`.
    menu_index: usize,
    /// Selected row index in `Mode::Settings`.
    settings_index: usize,
    /// Active settings category tab (`All` by default on panel open).
    settings_category: crate::settings::SettingsCategory,
    /// Live search query typed inside the settings panel (`/` or `Ctrl+F`).
    settings_filter: String,
    /// Whether the settings panel search bar currently has typing focus.
    settings_filtering: bool,
    /// Host-reported settings panel row count (`0` when closed).
    settings_rows: usize,
    /// Host-reported help panel row count.
    help_rows: usize,
    /// Active new/edit tab dialog state.
    new_tab: crate::newtab::NewTab,
    /// Per-tab session state (`results` + `query`), keyed by tab id ([`Tabs::id_at`]).
    tab_views: Vec<(u64, TabSession)>,
    /// Whether tab switching isolates each tab's query text (`tabs.keep_query`).
    tab_keep_query: bool,
    /// Recently closed tabs stack `(original_index, Tab)` for `Ctrl+Shift+T`.
    closed_tabs: Vec<(usize, crate::tabs::Tab)>,
    /// Global list sort order appended last in [`App::composed`].
    sort: crate::order::Sort,
    /// Symlink filter policy (`filter.symlinks`), joined to non-empty searches
    /// unless an explicit `links:` / `symlinks:` token is present.
    symlinks: crate::settings::SymlinkFilter,
    /// Cloud filter policy (`filter.cloud`), joined to non-empty searches
    /// unless an explicit `cloud:` or `attr:[!]cloud` token is present.
    cloud: crate::settings::CloudFilter,
    /// Selected context-menu row (starts at `1` to skip the header).
    context_index: usize,
    /// Window width in model units.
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
    /// Create a hidden launcher with an empty query.
    pub fn new() -> App {
        let mut results = Results::new();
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

    /// Show the window, starting a new session when opening from `Hidden`.
    /// Keeps the query and results, but clears any open preview.
    pub fn show(&mut self) {
        if self.mode == Mode::Hidden {
            self.session = next_session();
        }
        self.mode = Mode::Typing;
        self.preview = None;
    }

    /// Hide the window while staying resident.
    pub fn hide(&mut self) {
        self.mode = Mode::Hidden;
        self.menu_closed();
        self.preview = None;
        // Preserve multi-select marks across hide/show (I8); marks are keyed by path.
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

    /// Active tab filters joined with the typed query; name filters are rewritten
    /// for the engine while content patterns stay in `composed.content`.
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

    /// Engine name query (also used as the scope for content searches).
    pub fn engine_query(&self) -> String {
        self.composed().names
    }

    /// Content search pattern, if present (typed pattern overrides the tab's).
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

    /// Whether the tab strip is visible (two or more tabs).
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

    /// Replace tabs, keeping the active index and per-tab views keyed by tab id.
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

    /// Switch to tab `index`, saving the outgoing view and restoring the incoming one.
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

    /// Restore the active tab's saved view, or initialize an empty one.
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

    /// Move the query caret vertically across logical `\n` lines.
    pub fn move_query_line(&mut self, delta: isize, extend: bool) -> bool {
        self.query.move_line(delta, extend)
    }

    /// Type a whole string, the way a paste arrives.
    pub fn insert_str(&mut self, text: &str) {
        self.query.insert_str(text);
    }

    /// Insert a multiline block preserving `\n` line breaks (e.g., CAS drafts).
    pub fn insert_multiline_str(&mut self, text: &str) {
        self.query.insert_multiline_str(text);
    }

    /// Delete the last character.
    pub fn backspace(&mut self) {
        self.query.backspace();
    }

    /// Delete the character at the caret; returns `false` if at the end.
    pub fn delete_forward(&mut self) -> bool {
        self.query.delete_forward()
    }

    /// Delete the word before the caret.
    pub fn delete_word(&mut self) {
        self.query.delete_word();
    }

    /// Delete the word after the caret; returns `false` if nothing was deleted.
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

    /// Move the caret to the start of the current logical line.
    pub fn move_line_home(&mut self, extend: bool) {
        self.query.line_home(extend);
    }

    /// Move the caret to the end of the current logical line.
    pub fn move_line_end(&mut self, extend: bool) {
        self.query.line_end(extend);
    }

    /// Move the caret to the end of the query.
    pub fn move_end(&mut self) {
        self.query.end();
    }

    /// Place the caret at `at` and clear any selection.
    pub fn click_at(&mut self, at: usize) {
        self.query.clear_selection();
        self.query.set_caret(at);
    }

    /// Anchor a drag selection at `at` and move the caret there.
    pub fn press_at(&mut self, at: usize) {
        self.query.start_selection();
        self.query.set_caret(at);
    }

    /// Extend the active selection to `at`.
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

    /// Recall the older history entry (`Ctrl+Up`); returns `false` if unchanged or at oldest.
    pub fn query_older(&mut self) -> bool {
        self.recall(true)
    }

    /// Recall the newer history entry (`Ctrl+Down`), restoring the draft past newest.
    pub fn query_newer(&mut self) -> bool {
        self.recall(false)
    }

    /// Apply a history step; returns `false` when the field text did not change.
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

    /// Record `query` (the opened result's query, not necessarily the current field text).
    /// Returns `false` if empty, a command, or identical to the newest entry.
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

    /// Move the selection by one visible page height.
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

    /// Set the number of visible result rows.
    pub fn set_visible_rows(&mut self, rows: usize) {
        self.results.set_visible(rows);
    }

    /// Replace results for a new query, resetting selection and re-applying marks.
    pub fn set_results(&mut self, mut rows: Vec<Row>) {
        if !self.marked.is_empty() {
            let marked: BTreeSet<&str> = self.marked.iter().map(String::as_str).collect();
            for row in &mut rows {
                row.marked = marked.contains(row.path.as_str());
            }
        }
        self.results.set(rows);
    }

    /// Update results for the same query, keeping selection on the same file and re-applying marks.
    pub fn refine_results(&mut self, mut rows: Vec<Row>) {
        if !self.marked.is_empty() {
            let marked: BTreeSet<&str> = self.marked.iter().map(String::as_str).collect();
            for row in &mut rows {
                row.marked = marked.contains(row.path.as_str());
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

    /// Toggle the star on the selected row, returning `(path, now_starred)`.
    pub fn toggle_star(&mut self, stars: &mut Stars) -> Option<(String, bool)> {
        let index = self.results.selected()?;
        self.star_row(index, stars)
    }

    /// Toggle the star on row `index` without reordering, returning `(path, now_starred)`.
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

    /// Window geometry for the visible rows and active mode.
    pub fn layout(&self) -> Layout {
        let (_, rows) = self.results.window();
        let mut layout = Layout::with_rows(rows as u32)
            .with_width(self.width)
            .with_input_lines(crate::layout::input_lines_of(self.query.text()));
        layout.tabs = self.strip_height();
        // Preview overlays the result area instead of resizing the window.
        if let Some(preview) = &self.preview {
            layout.preview = preview.line_count();
        }
        // Action sidebar appears only in `Mode::Menu` (must match `paint::model_of`)
        // and shares the result area's width instead of growing the window.
        if self.mode == Mode::Menu {
            let entries = self.menu_actions().len() as u32;
            if layout.column_fits(entries) {
                layout = layout.with_side_bar(SIDE_BAR_WIDTH);
            }
        }
        // Modal panels reserve their own row height because results may be empty.
        if self.mode == Mode::Settings {
            layout.panel = (self.settings_rows as u32).min(self.visible_panel_rows() as u32);
        }
        if self.mode == Mode::Help {
            layout.panel = (self.help_rows as u32).min(self.visible_panel_rows() as u32);
        }
        if self.mode == Mode::NewTab {
            layout.panel =
                (3 + self.new_tab.suggestions().len() as u32).min(self.visible_panel_rows() as u32);
        }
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

    /// Select row `index` (clamped), scrolling the window to keep it visible.
    pub fn select_row(&mut self, index: usize) {
        self.results.select(index);
    }

    /// Scroll `notches` rows (positive = down), keeping the selection visible.
    pub fn wheel(&mut self, notches: i32) {
        self.wheel_with_split(notches, false);
    }

    /// Wheel handler aware of split-pane preview (modal panels scroll first).
    pub fn wheel_with_split(&mut self, notches: i32, preview_split: bool) {
        self.wheel_with_step(notches, preview_split, WHEEL_ROWS as u32);
    }

    /// Wheel handler aware of split-pane preview and configurable lines per notch (`wheel.delta`).
    pub fn wheel_with_step(&mut self, notches: i32, preview_split: bool, wheel_delta: u32) {
        let step = wheel_delta.max(1);
        let signed_step = step.min(i32::MAX as u32) as i32;
        match self.mode {
            Mode::Help => {
                self.help_scroll_by(notches.saturating_mul(signed_step));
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
            self.scroll_preview(notches.saturating_mul(signed_step));
            return;
        }
        let steps = notches.unsigned_abs().saturating_mul(step);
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

    /// Set window width in model units, clamped to `400..=1000`.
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

    /// Actions offered for the selected row (empty when nothing is selected).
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

    /// `menu_index` clamped to the current action list (which may shrink on new results).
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

    /// Open the settings overlay (sized by [`App::set_settings_rows`]).
    pub fn open_settings(&mut self) {
        self.mode = Mode::Settings;
        self.settings_index = 0;
        self.settings_category = crate::settings::SettingsCategory::All;
        self.settings_filter.clear();
        self.settings_filtering = false;
    }

    /// Set the host-reported row count for sizing the settings overlay.
    pub fn set_settings_rows(&mut self, rows: usize) {
        self.settings_rows = rows;
    }

    /// Open the help overlay (sized by [`App::set_help_rows`]).
    pub fn open_help(&mut self) {
        self.mode = Mode::Help;
        self.help_scroll = 0;
    }

    /// Set the host-reported row count for sizing the help overlay.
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

    /// Open the new-tab dialog overlay.
    pub fn open_new_tab(&mut self) {
        self.mode = Mode::NewTab;
        self.new_tab = crate::newtab::NewTab::new();
    }

    /// Open the tab-creation dialog pre-populated with configured daemon roots.
    pub fn open_new_tab_with_roots(&mut self, roots: Vec<String>) {
        self.mode = Mode::NewTab;
        self.new_tab = crate::newtab::NewTab::new().with_roots(roots);
    }

    /// Open the tab-creation dialog pre-populated with daemon roots and saved `.tabfilter` presets.
    pub fn open_new_tab_with_context(
        &mut self,
        roots: Vec<String>,
        saved_presets: Vec<crate::newtab::SavedPreset>,
    ) {
        self.mode = Mode::NewTab;
        self.new_tab = crate::newtab::NewTab::new()
            .with_roots(roots)
            .with_saved_presets(saved_presets);
    }

    /// Open the dialog pre-populated to edit tab `index`.
    pub fn open_edit_tab(&mut self, index: usize, roots: Vec<String>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        self.mode = Mode::NewTab;
        self.new_tab = crate::newtab::NewTab::for_edit(index, tab).with_roots(roots);
    }

    /// Open the list-order context menu, starting on row `1` (skipping the header).
    pub fn open_context(&mut self) {
        self.mode = Mode::Context;
        self.context_index = 1;
    }

    /// Context menu rows: header followed by each sort order, marking the active one.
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

    /// Advance context selection, wrapping while skipping header row `0`.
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

    /// Return the selected sort order and close the context menu.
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

    /// Advance settings selection, wrapping modulo `count`.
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

    /// Mutable access to the open preview panel (for tab/find updates).
    pub fn preview_mut(&mut self) -> Option<&mut Preview> {
        self.preview.as_mut()
    }

    /// Show a preview.
    pub fn set_preview(&mut self, preview: Preview) {
        self.preview = Some(preview);
    }

    /// Update the open preview's starred flag to match the star set.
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

    /// Whether the query starts with the command prefix (`>`).
    pub fn is_command(&self) -> bool {
        commands::is_command(self.query.text())
    }

    /// The action the command line names, if it names one.
    pub fn command(&self) -> Option<Action> {
        commands::command_for(self.query.text()).map(|c| c.action)
    }

    /// Map a normalized key name to its default [`Action`].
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
        app.show();
        assert_eq!(app.session(), second);
    }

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

    /// Session ids stay in `[0, 2^52)`, below daemon space and JSON `f64` exactness (`2^53`).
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

    /// Child helper invoked by `two_launchers_in_two_processes_do_not_name_the_same_session`.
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

    /// Relies on OS ASLR randomizing at least one of stack, heap, or image base.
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
        for _ in 0..3 {
            app.select_next();
        }
        assert_eq!(app.results().selected(), Some(3));
        assert_eq!(app.results().window(), (1, 3), "the window moved down");
        for _ in 0..3 {
            app.select_previous();
        }
        assert_eq!(app.results().selected(), Some(0));
        assert_eq!(app.results().window(), (0, 3), "the window went back");
    }

    #[test]
    fn the_selection_stays_in_the_window_when_the_answer_is_long() {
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
        let layout = Layout::default();
        let room = |screen: u32| (screen - layout.height()) / layout.row_height;
        assert!(
            room(480) < DEFAULT_VISIBLE_ROWS as u32,
            "the screen is the small one"
        );
        assert_eq!(rows_that_fit(480), room(480) as usize);
        assert!(
            room(1080) > DEFAULT_VISIBLE_ROWS as u32,
            "the screen is the big one"
        );
        assert!(
            room(1080) < MAX_VISIBLE_ROWS as u32,
            "and it holds fewer rows than the ceiling"
        );
        assert_eq!(rows_that_fit(1080), room(1080) as usize);
        assert!(
            room(2160) > MAX_VISIBLE_ROWS as u32,
            "the 1440p screen holds more than the ceiling"
        );
        assert_eq!(rows_that_fit(2160), MAX_VISIBLE_ROWS);
        assert_eq!(rows_that_fit(10), 1);
    }

    /// 1080px at 200% = 540 model units; an 18% anchor leaves 443, less than 12 rows (497).
    #[test]
    fn a_short_work_area_below_an_offset_keeps_the_rows_in_the_room() {
        let area = 540u32;
        let anchor_y = 180u32;
        let room = room_below_anchor(area, anchor_y);
        assert!(room < area, "the anchor leaves less than the whole area");

        let rows = rows_that_fit(room) as u32;
        let height = Layout::with_rows(rows).height();
        assert!(
            height <= room,
            "the rows fit in the room below the anchor: {height} <= {room}"
        );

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
        app.menu_previous();
        assert_eq!(
            app.menu_action(),
            app.menu_actions().last().copied(),
            "the selection went round"
        );
    }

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
        app.set_results(Vec::new());
        assert!(app.menu_actions().is_empty());
    }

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
        app.menu_next();
        assert_eq!(app.menu_action(), Some(Action::Open));
        assert_eq!(app.menu_index(), 0);
    }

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
        assert_eq!(
            open.height(),
            Layout::with_rows(6).height(),
            "the column did not make the window taller"
        );
        app.menu_closed();
        assert_eq!(app.layout().list_width(), typing.list_width());
        assert_eq!(app.layout().width, typing.width);
    }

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
        app.open_settings();
        assert_eq!(app.mode(), Mode::Settings);
        app.settings_closed();
        app.open_help();
        assert!(app.help_closed(), "Esc goes back to the field");
        assert_eq!(app.mode(), Mode::Typing);
        app.open_help();
        app.hide();
        app.show();
        assert_eq!(
            app.mode(),
            Mode::Typing,
            "the panel does not survive its own window"
        );
    }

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
        app.select_row(7);
        assert_eq!(app.results().window().0, 5);
        assert_eq!(app.hit(300, l.list_top() + row_h), Hit::Row(6));
        app.set_preview(Preview::default());
        assert_eq!(
            app.hit(300, l.list_top()),
            Hit::Nothing,
            "under the preview"
        );
        app.close_preview();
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
        app.menu_closed();
        assert_eq!(app.hit(on_column, app.layout().list_top()), Hit::Row(0));
        app.open_settings();
        assert_eq!(app.hit(300, app.layout().list_top()), Hit::Nothing);
    }

    #[test]
    fn the_wheel_moves_the_selection_one_row_by_default_and_honors_step() {
        let mut app = App::new();
        app.show();
        app.set_visible_rows(3);
        app.set_results((0..30).map(row).collect());
        app.wheel(-2);
        assert_eq!(app.results().selected(), Some(0), "the top is the top");
        app.wheel(1);
        assert_eq!(app.results().selected(), Some(1));
        app.wheel(2);
        assert_eq!(app.results().selected(), Some(3));
        assert_eq!(app.results().window().0, 1, "and the window followed");
        app.wheel(-1);
        assert_eq!(app.results().selected(), Some(2));
        app.wheel_with_step(1, false, 3);
        assert_eq!(app.results().selected(), Some(5));
        app.wheel_with_step(2, false, 3);
        assert_eq!(app.results().selected(), Some(11));
        app.wheel_with_step(-1, false, 0);
        assert_eq!(app.results().selected(), Some(10), "zero clamps to one");
        app.wheel(100);
        assert_eq!(app.results().selected(), Some(29), "the end is the end");
        assert_eq!(WHEEL_ROWS, 1);
    }

    #[test]
    fn the_field_walks_the_queries_the_user_used() {
        let mut app = App::new();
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
        app.open_settings();
        app.hide();
        app.show();
        assert_eq!(
            app.mode(),
            Mode::Typing,
            "the panel does not survive its own window"
        );
    }

    #[test]
    fn the_settings_panel_makes_its_own_room() {
        let mut app = App::new();
        app.show();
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

        app.settings_closed();
        assert_eq!(app.layout().list_height(), 0, "the room goes with it");
    }

    /// Stale results must not reserve `SIDE_BAR_WIDTH` in `Mode::Settings`.
    #[test]
    fn the_settings_panel_has_the_same_room_with_or_without_stale_results() {
        let mut app = App::new();
        app.show();
        app.set_settings_rows(12);
        app.open_settings();

        app.set_results(Vec::new());
        let without = app.layout();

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
        app.next_tab();
        assert!(
            app.results().items().is_empty(),
            "a tab nobody has been on shows an empty list"
        );
        app.prev_tab();
        assert_eq!(app.results().items().len(), 2, "the rows came back");
        assert_eq!(app.results().selected(), Some(1), "and the selection");
    }

    #[test]
    fn the_memory_follows_a_tab_that_moved() {
        let mut app = App::new();
        app.show();
        let mut tabs =
            crate::tabs::Tabs::of([crate::tabs::Tab::of("a"), crate::tabs::Tab::of("b")]);
        app.set_tabs(tabs.clone());
        app.set_results(vec![Row::new("/a/one.txt".to_string(), 0)]);
        assert!(tabs.move_tab(0, 1));
        app.set_tabs(tabs);
        app.select_tab(1);
        assert_eq!(
            app.results().items().len(),
            1,
            "the dragged tab still has the list it was showing"
        );
    }

    /// User sort joins last to override any tab preset `sort:`; default adds nothing.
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
        assert_eq!(
            app.toggle_star(&mut stars),
            Some(("/a/file1.txt".to_string(), false))
        );
        assert!(stars.is_empty());
        assert!(!app.results().items()[1].starred);
        assert_eq!(app.results().selected(), Some(1));
    }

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
        let mut empty = App::new();
        assert_eq!(empty.toggle_star(&mut stars), None);
    }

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

    #[test]
    fn hover_new_tab_shows_only_with_single_tab_ctrl_alt_and_hover() {
        assert!(show_hover_new_tab(0, Mode::Typing, true, true));
        assert!(show_hover_new_tab(1, Mode::Typing, true, true));
        assert!(show_hover_new_tab(1, Mode::Menu, true, true));

        assert!(!show_hover_new_tab(2, Mode::Typing, true, true));
        assert!(!show_hover_new_tab(1, Mode::Settings, true, true));
        assert!(!show_hover_new_tab(1, Mode::NewTab, true, true));
        assert!(!show_hover_new_tab(1, Mode::Palette, true, true));
        assert!(!show_hover_new_tab(1, Mode::Typing, false, true));
        assert!(!show_hover_new_tab(1, Mode::Typing, true, false));
    }

    #[test]
    fn preview_tab_cycles_and_in_preview_find_jumps_between_hits() {
        assert_eq!(PreviewTab::Content.next(), PreviewTab::Outline);
        assert_eq!(PreviewTab::Outline.next(), PreviewTab::Inspect);
        assert_eq!(PreviewTab::Inspect.next(), PreviewTab::Content);

        let mut p = Preview {
            title: String::from("demo.rs"),
            lines: alloc::vec![
                String::from("fn alpha() {}"),
                String::from("let x = 1;"),
                String::from("fn beta() { alpha(); }"),
            ],
            start_line: 10,
            ..Preview::default()
        };
        p.find_active = true;
        p.find_query = String::from("ALPHA");
        p.recompute_find();
        assert_eq!(p.find_hits, alloc::vec![0, 2]);
        assert_eq!(p.find_index, 0);
        assert_eq!(p.highlight_line, Some(10));
        assert!(p.status_badge(crate::text::Lang::English).contains("1/2"));
        assert!(p.next_find(1));
        assert_eq!(p.find_index, 1);
        assert_eq!(p.highlight_line, Some(12));
        assert!(p.next_find(-1));
        assert_eq!(p.find_index, 0);
    }
}
