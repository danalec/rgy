// SPDX-License-Identifier: Apache-2.0

//! The tabs: presets of the engine's own filters, one of them active.
//!
//! A tab is a **label** and a **filter text**. The filter text is the
//! engine's syntax — `ext:pdf size:>10m sort:mtime`, or `grep:total` — and
//! it joins whatever the user types in the field: the query the daemon is
//! asked is the preset's filters and the typed words together.
//!
//! # Why the preset is NOT rewritten
//!
//! The launcher has short words of its own (`file:`, `folder:`, `doc:`,
//! `pic:`, `video:`, `audio:`) and rewrites them into the engine's before
//! the engine sees the query ([`crate::query::Query::engine_text`]). A
//! preset is written in the **engine's** vocabulary, and rewriting it would
//! change what it means: the engine's `folder:` is an axis — "the folder
//! the file is in matches" — and the launcher's `folder:` is a type filter
//! that becomes `type:dir`. So the preset goes to the daemon exactly as it
//! was written, and only the typed words are rewritten.
//!
//! # What joins what
//!
//! The query has two halves ([`crate::layer::Split`]): the **names** the
//! engine ranks and the **content** pattern the second layer reads. A
//! preset is split the same way, and each half joins its own:
//!
//! ```text
//! preset  ext:pdf grep:total      typed  invoice
//!   names   ext:pdf                 names   invoice        → "ext:pdf invoice"
//!   content grep:total              content —              → "grep:total"
//! ```
//!
//! The names join, because both narrow the same question. The content
//! patterns do **not** join — the second layer reads ONE pattern — so the
//! typed one wins and the preset's is the default for a field that has
//! none. That is what "pre-configured" means for a content filter: the tab
//! says what to look for, and typing your own replaces it.
//!
//! The split is the model's own, so a face cannot answer two different
//! questions for the same words.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::lang_pref::LangOrder;
use crate::layer::{Layer, SearchMode, Split};
use crate::order::Sort;
use crate::theme::Rgb;

/// Curated tab highlight accent presets (`None` resets to the active theme's accent).
pub const TAB_ACCENT_PRESETS: &[Option<Rgb>] = &[
    None,
    Some(Rgb {
        r: 0x4f,
        g: 0xa3,
        b: 0xff,
    }),
    Some(Rgb {
        r: 0x34,
        g: 0xd3,
        b: 0x99,
    }),
    Some(Rgb {
        r: 0xfb,
        g: 0xbf,
        b: 0x24,
    }),
    Some(Rgb {
        r: 0xf4,
        g: 0x3f,
        b: 0x5e,
    }),
    Some(Rgb {
        r: 0xa7,
        g: 0x8b,
        b: 0xfa,
    }),
    Some(Rgb {
        r: 0x22,
        g: 0xd3,
        b: 0xee,
    }),
];

/// Cycle to the next accent color in [`TAB_ACCENT_PRESETS`].
pub fn next_accent(current: Option<Rgb>) -> Option<Rgb> {
    let at = TAB_ACCENT_PRESETS
        .iter()
        .position(|preset| *preset == current)
        .unwrap_or(0);
    TAB_ACCENT_PRESETS[(at + 1) % TAB_ACCENT_PRESETS.len()]
}

/// One tab: what it is called, the filters it pre-configures, and its
/// per-tab polyglot language, sort, mode, pin, and accent preferences.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tab {
    /// What the strip shows.
    pub label: String,
    /// The engine's own filters, exactly as they go to the daemon.
    pub filters: String,
    /// Ordered language preference for this tab (`auto` when empty).
    pub lang_order: LangOrder,
    /// Optional per-tab sort order (`None` inherits `Settings::list_sort`).
    pub sort: Option<Sort>,
    /// Pinned tabs stay at the left edge and cannot be closed accidentally.
    pub pinned: bool,
    /// Optional default search mode for this tab (`None` / `Names` uses default).
    pub mode: Option<SearchMode>,
    /// Optional custom RGB accent color shown on the strip.
    pub accent: Option<Rgb>,
}

impl Tab {
    /// A tab with a label and no filters: the preset that changes nothing.
    pub fn of(label: &str) -> Tab {
        Tab {
            label: label.to_string(),
            filters: String::new(),
            lang_order: LangOrder::default(),
            sort: None,
            pinned: false,
            mode: None,
            accent: None,
        }
    }

    /// A tab with label and filters.
    pub fn with(label: &str, filters: &str) -> Tab {
        Tab {
            label: label.to_string(),
            filters: filters.to_string(),
            lang_order: LangOrder::default(),
            sort: None,
            pinned: false,
            mode: None,
            accent: None,
        }
    }

    /// Attach an ordered language preference list to this tab.
    pub fn with_lang_order(mut self, lang_order: LangOrder) -> Tab {
        self.lang_order = lang_order;
        self
    }

    /// Attach an explicit per-tab sort order.
    pub fn with_sort(mut self, sort: Option<Sort>) -> Tab {
        self.sort = sort;
        self
    }

    /// Mark whether the tab is pinned.
    pub fn with_pinned(mut self, pinned: bool) -> Tab {
        self.pinned = pinned;
        self
    }

    /// Attach an explicit default search mode.
    pub fn with_mode(mut self, mode: Option<SearchMode>) -> Tab {
        self.mode = mode;
        self
    }

    /// Attach an explicit custom accent color.
    pub fn with_accent(mut self, accent: Option<Rgb>) -> Tab {
        self.accent = accent;
        self
    }

    /// Label shown in the tab strip, including pin, mode, and language badges.
    pub fn display_label(&self) -> String {
        self.display_label_with_count(None)
    }

    /// Label shown in the tab strip with optional result count suffix `(N)`.
    pub fn display_label_with_count(&self, count: Option<usize>) -> String {
        let mut out = String::new();
        if self.pinned {
            out.push_str("◆ ");
        }
        out.push_str(&self.label);
        if let Some(mode) = self.mode {
            let tag = match mode {
                SearchMode::Content => Some("[grep]"),
                SearchMode::Semantic => Some("[sem]"),
                SearchMode::Hybrid => Some("[hyb]"),
                SearchMode::Names => None,
            };
            if let Some(tag) = tag {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push_str(tag);
            }
        }
        let badge = self.lang_order.badge();
        if !badge.is_empty() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push_str(&badge);
        }
        if let Some(n) = count
            && n > 0
        {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push_str(&format!("({n})"));
        }
        out
    }
}

/// The tabs, and which one is active.
///
/// There is always at least one: a strip with no tab has no row to draw and
/// no preset to name, and "no preset" is a preset — the first tab's, whose
/// filters are empty.
#[derive(Debug, Clone)]
pub struct Tabs {
    tabs: Vec<Tab>,
    active: usize,
    /// One id per tab, in the same order: what a face keys a tab's memory
    /// by. See [`Tabs::id_at`].
    ids: Vec<u64>,
}

/// Two sets of tabs are the same when they hold the same tabs in the same
/// order with the same one active. The ids are **not** part of it: they are
/// session state, and a settings file that was read twice is the same file.
impl PartialEq for Tabs {
    fn eq(&self, other: &Tabs) -> bool {
        self.tabs == other.tabs && self.active == other.active
    }
}

impl Eq for Tabs {}

impl Default for Tabs {
    fn default() -> Tabs {
        Tabs::of([Tab::default()])
    }
}

/// The ids the tabs of this process are minted from.
///
/// An id is what a face keys a tab's memory by — the list it was showing —
/// because a tab's **place** changes when a tab is inserted, closed or
/// dragged, and the memory has to follow the tab and not the place. The ids
/// are never written: the file carries the labels and the filters, so a
/// launcher that starts again remembers no list at all.
static NEXT_ID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// A new id, different from every other one this process has minted.
fn mint() -> u64 {
    NEXT_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

impl Tabs {
    /// The most tabs a strip shows.
    ///
    /// Nine, because a strip is a row and a row has a width: past that the
    /// labels stop fitting, and a tab the user cannot read is a tab they
    /// cannot pick.
    pub const MAX: usize = 9;

    /// Make there be `len` tabs.
    ///
    /// Growing adds tabs whose name is their own number and whose filters
    /// are empty — a new tab is a tab the user has not configured yet, and a
    /// number is a name that needs no language — and shrinking takes the
    /// last ones out. There is always one, and there are never more than
    /// [`Self::MAX`]. The active tab stays when it still exists.
    pub fn set_len(&mut self, len: usize) {
        let len = len.clamp(1, Self::MAX);
        while self.tabs.len() < len {
            let number = self.tabs.len() + 1;
            self.tabs.push(Tab::of(&number.to_string()));
            self.ids.push(mint());
        }
        if self.tabs.len() > len {
            self.tabs.truncate(len);
            self.ids.truncate(len);
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
    }

    /// The tabs, in the order the strip shows them.
    pub fn of(tabs: impl IntoIterator<Item = Tab>) -> Tabs {
        let tabs: Vec<Tab> = tabs.into_iter().collect();
        if tabs.is_empty() {
            return Tabs::default();
        }
        let ids = tabs.iter().map(|_| mint()).collect();
        Tabs {
            tabs,
            active: 0,
            ids,
        }
    }

    /// The id of the tab at `index`, when there is one.
    ///
    /// An id is what a face keys a tab's memory by — the list it was
    /// showing. It stays with the tab when a tab is inserted, closed or
    /// dragged, so a memory that follows the id follows the tab.
    pub fn id_at(&self, index: usize) -> Option<u64> {
        self.ids.get(index).copied()
    }

    /// Every tab, in order.
    pub fn all(&self) -> &[Tab] {
        &self.tabs
    }

    /// How many there are.
    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    /// Whether there is none. There never is: [`Tabs::of`] answers one tab
    /// for an empty list, so this is here for the reader who asks.
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// Which one is active.
    pub fn active(&self) -> usize {
        self.active
    }

    /// The active tab.
    pub fn current(&self) -> &Tab {
        &self.tabs[self.active]
    }

    /// The active tab's filters, trimmed: a preset of spaces is no preset.
    pub fn filters(&self) -> &str {
        self.tabs[self.active].filters.trim()
    }

    /// The active tab's ordered language preference.
    pub fn active_lang_order(&self) -> &LangOrder {
        &self.tabs[self.active].lang_order
    }

    /// Active tab's explicit default search mode, if any.
    pub fn active_mode(&self) -> Option<SearchMode> {
        self.tabs.get(self.active).and_then(|tab| tab.mode)
    }

    /// The active tab's explicit sort preference, if any.
    pub fn active_sort(&self) -> Option<Sort> {
        self.tabs[self.active].sort
    }

    /// Make `index` the active tab. An index past the end is the last tab,
    /// and a strip never says "there is no such tab" about a tab it shows.
    pub fn select(&mut self, index: usize) {
        if self.tabs.is_empty() {
            return;
        }
        self.active = index.min(self.tabs.len() - 1);
    }

    /// The next tab, wrapping round: the strip is a ring, and the last tab
    /// is one key from the first.
    pub fn next(&mut self) {
        if self.tabs.is_empty() {
            return;
        }
        self.active = (self.active + 1) % self.tabs.len();
    }

    /// The previous tab, wrapping round.
    pub fn prev(&mut self) {
        if self.tabs.is_empty() {
            return;
        }
        self.active = if self.active == 0 {
            self.tabs.len() - 1
        } else {
            self.active - 1
        };
    }

    /// Add a tab at the end, and make it the active one: the tab the user
    /// has just made is the tab they are looking at.
    pub fn push(&mut self, tab: Tab) {
        self.tabs.push(tab);
        self.ids.push(mint());
        self.active = self.tabs.len() - 1;
    }

    /// Take the tab at `index` out. The last tab is never taken out: there
    /// is always one, and its filters are the "no preset" the field already
    /// had. An index past the end takes nothing out.
    pub fn remove(&mut self, index: usize) -> bool {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return false;
        }
        self.tabs.remove(index);
        self.ids.remove(index);
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        true
    }

    /// The tab at `index`, when there is one.
    pub fn get(&self, index: usize) -> Option<&Tab> {
        self.tabs.get(index)
    }

    /// Mutable access to the tab at `index`, when there is one.
    pub fn get_mut(&mut self, index: usize) -> Option<&mut Tab> {
        self.tabs.get_mut(index)
    }

    /// Put a tab in right after the active one, and make it the active one.
    ///
    /// A tab the user has just made belongs beside the tab they were
    /// looking at, and it is the tab they are looking at now. `None` when
    /// the strip is full ([`Self::MAX`]): a strip that cannot grow does not
    /// take a tab it could not show.
    pub fn insert_after_active(&mut self, tab: Tab) -> Option<usize> {
        if self.tabs.len() >= Self::MAX {
            return None;
        }
        let at = (self.active + 1).min(self.tabs.len());
        self.tabs.insert(at, tab);
        self.ids.insert(at, mint());
        self.active = at;
        Some(at)
    }

    /// Close the tab at `index`, returning `(index, removed)` when allowed.
    /// Pinned tabs and the sole remaining tab cannot be closed.
    pub fn close_at(&mut self, index: usize) -> Option<(usize, Tab)> {
        if self.tabs.len() <= 1 || index >= self.tabs.len() || self.tabs[index].pinned {
            return None;
        }
        let removed = self.tabs.remove(index);
        self.ids.remove(index);
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        } else if index < self.active {
            self.active -= 1;
        }
        Some((index, removed))
    }

    /// Take the active tab out. False when it is the only one or pinned.
    pub fn close_active(&mut self) -> bool {
        self.close_at(self.active).is_some()
    }

    /// Close and return the active tab (for undo stack push).
    pub fn take_active(&mut self) -> Option<(usize, Tab)> {
        self.close_at(self.active)
    }

    /// Close every unpinned tab other than `keep`, keeping `keep` active.
    pub fn close_others(&mut self, keep: usize) -> Vec<(usize, Tab)> {
        if keep >= self.tabs.len() || self.tabs.len() <= 1 {
            return Vec::new();
        }
        let keep_id = self.ids[keep];
        let mut closed = Vec::new();
        let mut new_tabs = Vec::with_capacity(self.tabs.len());
        let mut new_ids = Vec::with_capacity(self.ids.len());
        for (idx, (tab, id)) in self.tabs.drain(..).zip(self.ids.drain(..)).enumerate() {
            if idx == keep || tab.pinned {
                new_tabs.push(tab);
                new_ids.push(id);
            } else {
                closed.push((idx, tab));
            }
        }
        self.tabs = new_tabs;
        self.ids = new_ids;
        self.active = self.ids.iter().position(|&id| id == keep_id).unwrap_or(0);
        closed
    }

    /// Duplicate the tab at `index` right after itself, making the clone active.
    pub fn duplicate_at(&mut self, index: usize) -> Option<usize> {
        if index >= self.tabs.len() || self.tabs.len() >= Self::MAX {
            return None;
        }
        let mut copy = self.tabs[index].clone();
        copy.pinned = false;
        let base = copy.label.trim_end_matches(" (2)");
        copy.label = format!("{base} (2)");
        let at = index + 1;
        self.tabs.insert(at, copy);
        self.ids.insert(at, mint());
        self.active = at;
        Some(at)
    }

    /// Toggle pin state for tab at `index`, relocating it to maintain pinned-first order.
    pub fn toggle_pin(&mut self, index: usize) -> Option<usize> {
        if index >= self.tabs.len() {
            return None;
        }
        let now_pinned = !self.tabs[index].pinned;
        self.tabs[index].pinned = now_pinned;
        let dest = if now_pinned {
            self.tabs[..index].iter().filter(|t| t.pinned).count()
        } else {
            let total_pinned = self.tabs.iter().filter(|t| t.pinned).count();
            total_pinned.min(self.tabs.len().saturating_sub(1))
        };
        if dest != index {
            self.move_tab(index, dest);
        }
        Some(dest)
    }

    /// Reinsert a previously closed tab at `at` (clamped), making it active.
    pub fn reopen(&mut self, at: usize, tab: Tab) -> Option<usize> {
        if self.tabs.len() >= Self::MAX {
            return None;
        }
        let idx = at.min(self.tabs.len());
        self.tabs.insert(idx, tab);
        self.ids.insert(idx, mint());
        self.active = idx;
        Some(idx)
    }

    /// Update editable fields of the tab at `index` while preserving pin state and session id.
    pub fn update_at(&mut self, index: usize, mut updated: Tab) -> bool {
        let Some(existing) = self.tabs.get_mut(index) else {
            return false;
        };
        updated.pinned = existing.pinned;
        if updated.sort.is_none() {
            updated.sort = existing.sort;
        }
        *existing = updated;
        true
    }

    /// Swap the active tab one slot left inside its pinned/unpinned group.
    pub fn move_active_left(&mut self) -> bool {
        let idx = self.active;
        if idx == 0 || self.tabs.len() <= 1 {
            return false;
        }
        if self.tabs[idx].pinned != self.tabs[idx - 1].pinned {
            return false;
        }
        self.move_tab(idx, idx - 1)
    }

    /// Swap the active tab one slot right inside its pinned/unpinned group.
    pub fn move_active_right(&mut self) -> bool {
        let idx = self.active;
        if idx + 1 >= self.tabs.len() {
            return false;
        }
        if self.tabs[idx].pinned != self.tabs[idx + 1].pinned {
            return false;
        }
        self.move_tab(idx, idx + 1)
    }

    /// Move the tab at `from` to `to`.
    ///
    /// The strip is a row of words and a user who drags one expects it to
    /// stay where they put it — and the tab they were on to stay the tab
    /// they are on, whichever of the two moved. False when either place is
    /// past the end, or when the two are the same place: a move that moves
    /// nothing is not a move.
    pub fn move_tab(&mut self, from: usize, to: usize) -> bool {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return false;
        }
        let active = self.active;
        let tab = self.tabs.remove(from);
        let id = self.ids.remove(from);
        self.tabs.insert(to, tab);
        self.ids.insert(to, id);
        self.active = if active == from {
            to
        } else if from < active && to < active {
            // The active tab was after the one that moved, and the moved
            // one landed before it: it is back where it was.
            active
        } else if from < active {
            // The moved tab landed after it: it shifted down one.
            active - 1
        } else if to <= active {
            // The moved tab landed on or before it: it shifted up one.
            active + 1
        } else {
            active
        };
        true
    }
}

/// What the daemon is asked, once the preset has joined the typed words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Composed {
    /// The name query, in the engine's words.
    pub names: String,
    /// The content pattern, with its prefix, when there is one.
    pub content: Option<String>,
}

impl Composed {
    /// Whether the field asks for nothing: no name and no content pattern.
    ///
    /// It is the difference the launcher's list turns on: an **empty** field
    /// is where the user was — the files opened last — and a field that
    /// matched nothing is a search that found nothing, which says so
    /// instead ([`crate::text::Text::no_result_selected`]'s neighbours).
    /// The two look the same and mean opposite things.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.content.is_none()
    }

    /// Which layer the question is about.
    pub fn layer(&self) -> Layer {
        match self.content {
            None => Layer::Names,
            Some(_) => Layer::Content,
        }
    }

    /// The question as one string: the names, then the content part.
    ///
    /// It is a **rendering**, for a record and for a line the user reads —
    /// not a query to hand back to a source, which must be given the two
    /// halves ([`Composed`] is what a source is asked). The launcher's
    /// short words come back as the engine's here, because the names are
    /// already the engine's.
    pub fn as_text(&self) -> String {
        match &self.content {
            None => self.names.clone(),
            Some(content) if self.names.is_empty() => content.clone(),
            Some(content) => {
                let mut out = String::with_capacity(self.names.len() + content.len() + 1);
                out.push_str(&self.names);
                out.push(' ');
                out.push_str(content);
                out
            }
        }
    }
}

/// Join a preset to what the user typed.
///
/// The preset's names go in **as written** (see the module documentation:
/// they are the engine's own words), and the typed names go through the
/// launcher's rewrite. The typed content pattern wins over the preset's,
/// because the second layer reads one pattern.
pub fn compose(preset: &str, typed: &str) -> Composed {
    let preset = Split::of(preset);
    let typed = Split::of(typed);

    let mut names = String::with_capacity(preset.names.len() + typed.names.len() + 1);
    names.push_str(preset.names);
    if !preset.names.is_empty() && !typed.names.is_empty() {
        names.push(' ');
    }
    names.push_str(&crate::layer::scope_query(typed.names));

    Composed {
        names,
        content: typed
            .content
            .or(preset.content)
            .map(|content| content.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// The preset's filters join the typed words, and nothing else changes.
    #[test]
    fn the_preset_joins_what_was_typed() {
        let composed = compose("ext:pdf size:>10m", "invoice");
        assert_eq!(composed.names, "ext:pdf size:>10m invoice");
        assert_eq!(composed.content, None);
        assert_eq!(composed.layer(), Layer::Names);
    }

    /// An empty preset is no preset: the query is the typed one, rewritten
    /// the way it always was.
    #[test]
    fn an_empty_preset_leaves_the_query_alone() {
        assert_eq!(compose("", "pic:invoice").names, "type:image invoice");
        assert_eq!(compose("   ", "invoice").names, "invoice");
        assert_eq!(compose("", "").names, "");
    }

    /// The preset is the ENGINE's vocabulary and is not rewritten: its
    /// `folder:` is the axis, while the typed `folder:` is the launcher's
    /// type filter.
    ///
    /// This is the collision the module exists to avoid: a preset that went
    /// through the rewrite would turn `folder:docs` into `type:dir docs`.
    #[test]
    fn the_preset_is_not_rewritten_and_the_typed_words_are() {
        assert_eq!(
            compose("folder:docs", "folder:invoice").names,
            "folder:docs type:dir invoice"
        );
    }

    /// A preset may carry a content pattern, and it is the default for a
    /// field that has none.
    #[test]
    fn the_presets_content_pattern_is_the_default() {
        let composed = compose("ext:pdf grep:total", "invoice");
        assert_eq!(composed.names, "ext:pdf invoice");
        assert_eq!(composed.content.as_deref(), Some("grep:total"));
        assert_eq!(composed.layer(), Layer::Content);
    }

    /// The typed pattern wins: the second layer reads one pattern, and the
    /// words in the field are the ones the user just wrote.
    #[test]
    fn the_typed_pattern_wins_over_the_presets() {
        let composed = compose("ext:pdf grep:total", "invoice regex:^inv");
        assert_eq!(composed.names, "ext:pdf invoice");
        assert_eq!(composed.content.as_deref(), Some("regex:^inv"));
    }

    /// The typed content prefix still splits the typed text: what comes
    /// before it is the scope, and it joins the preset's names.
    #[test]
    fn the_typed_prefix_still_splits_the_typed_text() {
        let composed = compose("type:dir", "invoice sym:main");
        assert_eq!(composed.names, "type:dir invoice");
        assert_eq!(composed.content.as_deref(), Some("sym:main"));
    }

    /// The question as one string keeps both halves, in order.
    #[test]
    fn the_question_reads_as_one_string() {
        assert_eq!(compose("", "invoice").as_text(), "invoice");
        assert_eq!(compose("", "grep:total").as_text(), "grep:total");
        assert_eq!(
            compose("ext:pdf", "invoice grep:total").as_text(),
            "ext:pdf invoice grep:total"
        );
        assert_eq!(compose("ext:pdf", "").as_text(), "ext:pdf");
    }

    /// A strip always has a tab, and the first one is the active one.
    #[test]
    fn there_is_always_a_tab() {
        assert_eq!(Tabs::default().len(), 1);
        assert_eq!(Tabs::of([]).len(), 1);
        assert_eq!(Tabs::default().filters(), "");
        assert_eq!(Tabs::default().active(), 0);
    }

    /// The strip is a ring: next from the last is the first, and back from
    /// the first is the last.
    #[test]
    fn the_strip_is_a_ring() {
        let mut tabs = Tabs::of([Tab::of("a"), Tab::of("b"), Tab::of("c")]);
        assert_eq!(tabs.active(), 0);
        tabs.next();
        assert_eq!(tabs.current().label, "b");
        tabs.next();
        tabs.next();
        assert_eq!(tabs.current().label, "a");
        tabs.prev();
        assert_eq!(tabs.current().label, "c");
    }

    /// Selecting past the end is the last tab, and a strip never refuses.
    #[test]
    fn selecting_past_the_end_is_the_last_tab() {
        let mut tabs = Tabs::of([Tab::of("a"), Tab::of("b")]);
        tabs.select(9);
        assert_eq!(tabs.current().label, "b");
        tabs.select(0);
        assert_eq!(tabs.current().label, "a");
    }

    /// An empty question is not a search that found nothing: the first asks
    /// where the user was, and the second says the search failed. The two
    /// look the same on the screen and mean opposite things.
    #[test]
    fn a_composed_question_knows_when_it_asks_for_nothing() {
        let empty = Composed {
            names: String::new(),
            content: None,
        };
        assert!(empty.is_empty(), "no name and no pattern is nothing");
        let named = Composed {
            names: "relatorio".to_string(),
            content: None,
        };
        assert!(!named.is_empty(), "a name is a question");
        let content = Composed {
            names: String::new(),
            content: Some("grep:needle".to_string()),
        };
        assert!(!content.is_empty(), "a content pattern is a question too");
    }

    /// The active tab's filters are what the query is joined with.
    #[test]
    fn the_active_tab_is_the_one_that_joins() {
        let mut tabs = Tabs::of([Tab::with("all", ""), Tab::with("pdf", "ext:pdf")]);
        assert_eq!(tabs.filters(), "");
        tabs.next();
        assert_eq!(tabs.filters(), "ext:pdf");
        assert_eq!(compose(tabs.filters(), "invoice").names, "ext:pdf invoice");
    }

    /// A new tab becomes the active one, and the last tab is never taken
    /// out: there is always one.
    #[test]
    fn a_new_tab_is_active_and_the_last_one_stays() {
        let mut tabs = Tabs::default();
        tabs.push(Tab::with("pdf", "ext:pdf"));
        assert_eq!(tabs.active(), 1);
        assert_eq!(tabs.current().label, "pdf");

        assert!(tabs.remove(1));
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs.active(), 0);
        assert!(!tabs.remove(0), "the last tab is never taken out");
        assert!(!tabs.remove(9), "an index past the end takes nothing");
        assert_eq!(tabs.len(), 1);
    }

    /// The length is clamped: there is always one tab, and never more than
    /// the strip can show.
    #[test]
    fn the_length_is_clamped_and_the_active_tab_survives() {
        let mut tabs = Tabs::of([Tab::with("a", ""), Tab::with("b", "ext:pdf")]);
        tabs.select(1);
        tabs.set_len(1);
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs.active(), 0, "the active tab went past the end");

        tabs.set_len(4);
        assert_eq!(tabs.len(), 4);
        assert_eq!(
            tabs.get(3).unwrap().label,
            "4",
            "a new tab is named by its number"
        );
        assert_eq!(tabs.get(3).unwrap().filters, "");

        tabs.set_len(0);
        assert_eq!(tabs.len(), 1, "there is always one");
        tabs.set_len(99);
        assert_eq!(tabs.len(), Tabs::MAX);
    }

    /// Taking a tab out before the active one keeps the same tab active.
    #[test]
    fn removing_a_tab_before_the_active_one_keeps_it_active() {
        let mut tabs = Tabs::of([Tab::of("a"), Tab::of("b"), Tab::of("c")]);
        tabs.select(2);
        assert!(tabs.remove(0));
        assert_eq!(tabs.current().label, "c");
    }

    /// A tab made in the dialog goes in right after the active one, and
    /// becomes the active one: it belongs beside the tab the user was
    /// looking at, and it is the tab they are looking at now.
    #[test]
    fn a_new_tab_goes_in_after_the_active_one_and_becomes_active() {
        let mut tabs = Tabs::of([Tab::of("a"), Tab::of("b"), Tab::of("c")]);
        tabs.select(0);
        assert_eq!(tabs.insert_after_active(Tab::of("new")), Some(1));
        let labels: Vec<&str> = tabs.all().iter().map(|tab| tab.label.as_str()).collect();
        assert_eq!(labels, vec!["a", "new", "b", "c"]);
        assert_eq!(tabs.current().label, "new");

        // The last tab's next place is the end.
        tabs.select(3);
        assert_eq!(tabs.insert_after_active(Tab::of("last")), Some(4));
        assert_eq!(tabs.len(), 5);
    }

    /// A strip that is full takes no tab it could not show.
    #[test]
    fn a_full_strip_takes_no_new_tab() {
        let mut tabs = Tabs::default();
        tabs.set_len(Tabs::MAX);
        assert_eq!(tabs.insert_after_active(Tab::of("one too many")), None);
        assert_eq!(tabs.len(), Tabs::MAX);
    }

    /// Closing takes the active tab out, and the last tab is never taken
    /// out: there is always one.
    #[test]
    fn closing_takes_the_active_tab_out_and_never_the_last_one() {
        let mut tabs = Tabs::of([Tab::of("a"), Tab::of("b")]);
        tabs.select(1);
        assert!(tabs.close_active());
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs.current().label, "a");
        assert!(!tabs.close_active(), "the last tab stays");
        assert_eq!(tabs.len(), 1);
    }

    /// A dragged tab lands where it was put, and the tab the user was on
    /// stays the tab they are on — whichever of the two moved.
    #[test]
    fn a_dragged_tab_lands_where_it_was_put() {
        // The dragged tab is the active one.
        let mut tabs = Tabs::of([Tab::of("a"), Tab::of("b"), Tab::of("c")]);
        tabs.select(0);
        assert!(tabs.move_tab(0, 2));
        let labels: Vec<&str> = tabs.all().iter().map(|tab| tab.label.as_str()).collect();
        assert_eq!(labels, vec!["b", "c", "a"]);
        assert_eq!(tabs.current().label, "a", "the dragged tab is still active");

        // The dragged tab was before the active one and lands before it:
        // the active tab is back where it was.
        let mut tabs = Tabs::of([Tab::of("a"), Tab::of("b"), Tab::of("c"), Tab::of("d")]);
        tabs.select(2);
        assert!(tabs.move_tab(0, 1));
        assert_eq!(tabs.current().label, "c");

        // It lands after the active one: the active tab shifted down one.
        let mut tabs = Tabs::of([Tab::of("a"), Tab::of("b"), Tab::of("c"), Tab::of("d")]);
        tabs.select(2);
        assert!(tabs.move_tab(0, 3));
        assert_eq!(tabs.current().label, "c");

        // The dragged tab was after the active one and lands on it: the
        // active tab shifted up one.
        let mut tabs = Tabs::of([Tab::of("a"), Tab::of("b"), Tab::of("c")]);
        tabs.select(0);
        assert!(tabs.move_tab(2, 0));
        assert_eq!(tabs.current().label, "a");

        // A move that moves nothing, and a place past the end, are not moves.
        let mut tabs = Tabs::of([Tab::of("a"), Tab::of("b")]);
        assert!(!tabs.move_tab(1, 1));
        assert!(!tabs.move_tab(0, 7));
        assert_eq!(tabs.len(), 2);
    }

    /// An id stays with its tab when tabs are inserted, closed or dragged:
    /// a face keys a tab's memory by it, and the memory has to follow the
    /// tab and not the place it sits at.
    #[test]
    fn an_id_stays_with_its_tab_through_every_change() {
        let mut tabs = Tabs::of([Tab::of("a"), Tab::of("b"), Tab::of("c")]);
        let a = tabs.id_at(0).expect("the first tab has an id");
        let b = tabs.id_at(1).expect("the second tab has an id");
        let c = tabs.id_at(2).expect("the third tab has an id");
        assert!(a != b && b != c, "every tab has an id of its own");

        // Inserted after the active one: the others keep theirs.
        tabs.select(0);
        let at = tabs
            .insert_after_active(Tab::of("new"))
            .expect("room for one");
        let new = tabs.id_at(at).expect("the new tab has an id");
        assert_eq!(tabs.id_at(0), Some(a));
        assert_eq!(tabs.id_at(2), Some(b));
        assert_eq!(tabs.id_at(3), Some(c));

        // Dragged: the id goes with the tab.
        assert!(tabs.move_tab(0, 3));
        assert_eq!(tabs.id_at(3), Some(a), "the dragged tab kept its id");
        assert_eq!(tabs.id_at(0), Some(new), "and the others kept theirs");
        assert_eq!(tabs.id_at(1), Some(b));

        // Closed: the id goes with it.
        assert!(tabs.remove(1));
        assert_eq!(tabs.id_at(0), Some(new));
        assert!(!tabs.ids.contains(&b), "the closed tab's id is gone");
    }

    /// Two sets holding the same tabs are the same set, whatever ids this
    /// process minted for them: a file read twice is the same file.
    #[test]
    fn two_sets_with_the_same_tabs_are_equal() {
        let one = Tabs::of([Tab::of("a"), Tab::of("b")]);
        let other = Tabs::of([Tab::of("a"), Tab::of("b")]);
        assert_eq!(one, other);
        assert_ne!(one, Tabs::of([Tab::of("a")]));
    }

    #[test]
    fn pin_duplicate_reopen_close_others_and_badges_work() {
        let mut tabs = Tabs::of([
            Tab::of("all"),
            Tab::with("docs", "ext:pdf"),
            Tab::of("logs"),
        ]);
        assert_eq!(tabs.toggle_pin(1), Some(0));
        assert!(tabs.get(0).unwrap().pinned);
        assert!(tabs.close_at(0).is_none(), "pinned tab cannot be closed");

        tabs.select(1);
        let dup_idx = tabs
            .duplicate_at(1)
            .expect("duplicate inserts after source");
        assert_eq!(tabs.get(dup_idx).unwrap().label, "all (2)");
        assert!(!tabs.get(dup_idx).unwrap().pinned);

        assert!(tabs.move_active_right());
        assert_eq!(tabs.active(), 3);
        let (closed_idx, closed_tab) = tabs.take_active().expect("unpinned closes");
        assert_eq!(closed_tab.label, "all (2)");
        assert!(tabs.reopen(closed_idx, closed_tab).is_some());

        let others = tabs.close_others(1);
        assert!(
            tabs.get(0).unwrap().pinned,
            "pinned stays during close_others"
        );
        assert!(!others.is_empty());

        let styled = Tab::with("sem", "")
            .with_pinned(true)
            .with_mode(Some(SearchMode::Semantic))
            .with_lang_order(LangOrder::parse("pt-br,en"));
        assert_eq!(
            styled.display_label_with_count(Some(14)),
            "◆ sem [sem] [PT>EN] (14)"
        );
    }
}
