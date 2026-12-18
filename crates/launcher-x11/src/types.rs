// SPDX-License-Identifier: Apache-2.0

//! The words the window and the driver share.
//!
//! These are the launcher's public types on Linux. They are the **same**
//! types `rgy-launcher-windows` exports — the same `Key`, `Event`, `View`,
//! `Control`, `Compositor` and `Awareness` — because the window driver in
//! `bins/rgxy/src/gui.rs` is one driver: it does not know which platform it
//! is drawing on. A port that invented a second vocabulary would need a
//! second driver, and two drivers are two places for the same bug to live.
//!
//! The types live in their own module, un-gated by `target_os`, for one
//! reason beyond the shape of the interface: the decisions they carry —
//! which key a keysym is, what a frame says — are bytes, and bytes can be
//! tested on the host that a Linux binary cannot run on.

use alloc::string::String;
use alloc::vec::Vec;

use rgy_launcher::latency::Latency;
use rgy_launcher::theme::Theme;
use rgy_launcher::{Action, Mode, Preview, Row};

/// A key, named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// A character the user typed.
    Char(char),
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    /// Shift+Left: extend the selection one character to the left.
    ShiftLeft,
    /// Shift+Right: one character to the right.
    ShiftRight,
    /// Shift+Home: extend the selection to the start.
    ShiftHome,
    /// Shift+End: extend the selection to the end.
    ShiftEnd,
    /// Ctrl+Home: the selection to the first row of the list.
    CtrlHome,
    /// Ctrl+End: the selection to the last row of the list.
    CtrlEnd,
    /// Shift+Up: mark row and move up.
    ShiftUp,
    /// Shift+Down: mark row and move down.
    ShiftDown,
    /// Shift+Enter: expand input / insert line break (or configurable).
    ShiftEnter,
    /// Ctrl+Enter: open result (or insert line break when configured).
    CtrlEnter,
    /// Alt+Enter: alternative action submit (or insert line break when configured).
    AltEnter,
    /// Ctrl+C: copy the path.
    CtrlC,
    /// Ctrl+V: paste the clipboard's text into the query.
    CtrlV,
    /// Ctrl+P: preview.
    CtrlP,
    /// Ctrl+K: the actions menu.
    CtrlK,
    /// Ctrl+W: delete the word.
    CtrlW,
    /// Ctrl+Backspace: delete the word before the caret, like Ctrl+W.
    CtrlBackspace,
    /// Ctrl+Delete: delete the word after the caret.
    CtrlDelete,
    /// Ctrl+Alt+Delete: close the active tab.
    CtrlAltDelete,
    /// Ctrl+N: the dialog that creates a tab.
    CtrlN,
    /// Ctrl+F: live-filter rows inside Settings.
    CtrlF,
    /// Ctrl+D: star the selected file, or take the star away.
    ///
    /// The key the star was missing on this face too: the binding table has
    /// named it since the star existed, and the window had no such key to
    /// answer with.
    CtrlD,
    /// Ctrl+Space: toggle multi-select mark on the selected row.
    CtrlSpace,
    /// Ctrl+U: clear the query.
    CtrlU,
    /// Ctrl+A: the caret to the start of the field.
    CtrlA,
    /// Ctrl+E: the caret to the end of the field.
    CtrlE,
    /// Ctrl+Left: the previous tab. What a key does is the bindings'
    /// (`rgy_launcher::Bindings`); this is what the defaults bind it to.
    CtrlLeft,
    /// Ctrl+Right: the next tab.
    CtrlRight,
    /// Ctrl+Alt+Left: the caret to the start of the word before it — the
    /// walk by words, now that Ctrl+Left is a tab.
    CtrlAltLeft,
    /// Ctrl+Alt+Right: the caret to the end of the word after it.
    CtrlAltRight,
    /// Ctrl+Shift+Left: extend the selection to the start of the word before the caret.
    CtrlShiftLeft,
    /// Ctrl+Shift+Right: extend the selection to the end of the word after the caret.
    CtrlShiftRight,
    /// Ctrl+X: cut the selected query text to the clipboard.
    CtrlX,
    /// Ctrl+Z: undo the last edit in the field.
    CtrlZ,
    /// Ctrl+Y: redo the last undone edit in the field.
    CtrlY,
    /// Ctrl+Shift+Z: redo the last undone edit in the field.
    CtrlShiftZ,
    /// Ctrl+Up: the query used before the one on the field.
    CtrlUp,
    /// Ctrl+Down: the query used after it.
    CtrlDown,
    /// Ctrl+Page Up: the tab before the active one.
    CtrlPageUp,
    /// Ctrl+Page Down: the tab after the active one.
    CtrlPageDown,
    /// Ctrl+Tab: the tab after the active one, the way a browser's tabs are
    /// walked.
    CtrlTab,
    /// Ctrl+,: open settings.
    CtrlComma,
    /// Ctrl++ / Ctrl+= / Ctrl+Numpad+: zoom in.
    CtrlPlus,
    /// Ctrl+- / Ctrl+Numpad-: zoom out.
    CtrlMinus,
    /// Ctrl+0 / Ctrl+Numpad0: reset zoom to 100%.
    CtrlZero,
    /// Ctrl+Shift+T: reopen last closed tab.
    CtrlShiftT,
    /// Ctrl+Alt+T: open terminal in result's folder.
    CtrlAltT,
    /// Ctrl+Shift+PageUp: move active tab left.
    CtrlShiftPageUp,
    /// Ctrl+Shift+PageDown: move active tab right.
    CtrlShiftPageDown,
    /// Ctrl+1..9: jump directly to tab 1..9.
    CtrlDigit(u8),
    /// Ctrl+Shift+C: copy result's parent folder path.
    CtrlShiftC,
    /// Ctrl+Alt+C: copy result's file/folder name.
    CtrlAltC,
    /// Alt+1..9: quick-open visible result slot.
    AltDigit(u8),
    /// Alt+M: cycle search mode.
    AltM,
    /// Alt+P: toggle split preview.
    AltP,
    /// F1: the keys the window answers.
    F1,
    Esc,
    Tab,
    /// Shift+Tab: previous category tab in Settings.
    ShiftTab,
    Other,
}

/// What the user did with the mouse over the window.
///
/// The place is in the **model's units**, from the window's top-left
/// corner: the backend knows the scale and the driver does not, and a
/// click the driver had to convert would be a second place the scale is
/// read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mouse {
    /// The left button went down at this place.
    Click {
        /// How far across the window, in the model's units.
        x: u32,
        /// How far down the window, in the model's units.
        y: u32,
    },
    /// The left button went down twice, quickly, at this place.
    DoubleClick {
        /// How far across the window, in the model's units.
        x: u32,
        /// How far down the window, in the model's units.
        y: u32,
    },
    /// The left button went down in the field, over this character.
    ///
    /// The field is drawn, not edited by the display: only the
    /// renderer measured the text, and this is its answer.
    Field {
        /// How many characters into the query the point is.
        index: usize,
        /// Whether Shift was down.
        extend: bool,
    },
    /// The pointer moved with the button down, still in the field.
    FieldDrag {
        /// How many characters into the query the point is now.
        index: usize,
    },
    /// The left button was double-clicked in the field, over this character.
    FieldDoubleClick {
        /// How many characters into the query the point is.
        index: usize,
    },
    /// The left button was triple-clicked in the field.
    FieldTripleClick,
    /// The left button went down on a tab of the strip.
    ///
    /// The strip is above the field, so it is asked first: a press on a
    /// tab is a choice of tab and never a place in the query, and it does
    /// not start a drag in the field either.
    Tab {
        /// Which tab the press was on, counted from the strip's left.
        index: usize,
    },
    /// Left button double-clicked on a tab (edit tab).
    TabDoubleClick {
        /// Which tab was double-clicked.
        index: usize,
    },
    /// Middle button pressed on a tab (close unpinned tab).
    TabMiddleClick {
        /// Which tab was middle-clicked.
        index: usize,
    },
    /// Right button pressed on a tab (tab context menu).
    TabContext {
        /// Which tab was right-clicked.
        index: usize,
    },
    /// The left button went down on the `+` at the right end of the strip.
    ///
    /// The `+` opens the dialog that creates a tab. It is asked before the
    /// tabs and before the field: it is the last thing in the strip, so a
    /// press on it is never a choice of tab and never a place in the query,
    /// and it does not start a drag in the field either.
    NewTab,
    /// The left button went down on the star mark of a row.
    ///
    /// The mark is asked before the strip, before the `+`, before the field
    /// and before the row itself: a press on it is a press on the star, so
    /// it selects no row, starts no drag in the field and opens nothing.
    /// The index is counted in `view.rows`, the rows the picture drew.
    Star {
        /// Which row's mark was pressed, counted in `view.rows`.
        index: usize,
    },
    /// The pointer moved over another tab while a tab was being dragged:
    /// `from` is the tab the drag started on, `to` the tab under the pointer.
    TabDrag {
        /// Which tab the drag started on, counted from the strip's left.
        from: usize,
        /// Which tab the pointer is over now, counted from the strip's left.
        to: usize,
    },
    /// The pointer dragged a vertical edge of the window with `Ctrl+Alt`
    /// down: the width it asks for, in the model's units.
    ///
    /// The number is what the drag asks for and not what the window gets:
    /// the driver clamps it through the settings and repaints at the width
    /// the settings allow. A press that starts such a drag answers nothing.
    Resize {
        /// How wide the window asks to be, in the model's units.
        width: u32,
    },
    /// The drag of a vertical edge ended: the driver writes the width (and
    /// updated horizontal anchor when dragging the left edge) to the settings file.
    ResizeEnd {
        /// Updated horizontal anchor (`overlay.x`, `0..=1000`) when dragging
        /// the left edge moved the window horizontally.
        across: Option<u32>,
    },
    /// Double-clicking a vertical edge with `Ctrl+Alt` resets width to default.
    ResizeReset,
    /// The right button went down over the input field — the bar where the
    /// query is typed. The driver opens the context menu.
    Context,
    /// The right button went down outside the field (e.g. on a result row).
    RowContext {
        /// How far across the window, in the model's units.
        x: u32,
        /// How far down the window, in the model's units.
        y: u32,
    },
    /// The wheel turned: whole notches, positive **down** the list — a
    /// turn away from the user.
    Wheel(i32),
    /// `Ctrl` + mouse wheel: positive steps zoom in, negative steps zoom out.
    ZoomWheel(i32),
    /// Left click on a category tab pill in Settings (`SettingsCategory::TABS[index]`).
    SettingsTab { index: usize },
    /// Left click on the Settings filter pill (`/`) to toggle filter typing.
    SettingsFilter,
    /// Left click on the adaptive backdrop suggestion pill.
    BackdropBanner,
}

/// Where the field's text is, in the model's units.
///
/// The renderer lays the field out and keeps this: a press cannot work
/// out which character it is over without the face the text was drawn
/// with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Field {
    /// The x where the query's text starts.
    pub text_left: i32,
    /// The width the field's text has.
    pub room: i32,
    /// The top of the field's band.
    pub top: i32,
    /// Its bottom.
    pub bottom: i32,
}

/// What the window says to the world.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A key was pressed.
    Key(Key),
    /// The user used the mouse over the window.
    Mouse(Mouse),
    /// The window's size changed.
    Resize,
    /// The hotkey fired: show the window, or hide it if it is already up.
    Toggle,
    /// The search window was asked for: show it, and leave it up.
    ///
    /// The icon in the notification area asks with this and not with a
    /// toggle: a double click is two clicks, and a toggle would show the
    /// window and hide it again.
    Show,
    /// The launcher's settings were asked for: show the window with the
    /// panel open.
    Settings,
    /// Open `settings.json` in the system editor (from the tray menu).
    OpenSettingsJson,
    /// A file or folder was dropped onto the launcher window.
    DropPath(String),
    /// Something the window is waiting for has arrived.
    Wake,
    /// The window was closed.
    Quit,
    /// The clock ticked: the host decides whether the typing has settled.
    Tick,
    /// Sampled desktop RGB pixels captured right before showing the window.
    Backdrop(Vec<rgy_launcher::Rgb>),
}

/// What the window draws.
///
/// It owns its strings rather than borrowing them: X11 hands the window a
/// byte-sized event union, not a borrow, and the driver's frame is a value
/// that has to outlive the call that made it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    /// The query as the user typed it.
    pub query: String,
    /// Where the caret is, counted in characters from the start.
    pub caret: usize,
    /// Inline ghost completion suffix when caret is at end.
    pub ghost: String,
    /// The selected characters, as a start and an end in order.
    pub selection: Option<(usize, usize)>,
    /// The line the empty field shows.
    pub placeholder: String,
    /// The rows on the screen.
    pub rows: Vec<Row>,
    /// Which row is selected, relative to `top`.
    pub selected: usize,
    /// The index of the first row on the screen.
    pub top: usize,
    /// The panel that has the keyboard.
    pub mode: Mode,
    /// The actions of the selected result.
    pub menu: Vec<Action>,
    /// Which action of the menu is selected.
    pub menu_selected: usize,
    /// The warnings under the field.
    pub warnings: Vec<String>,
    /// The one line under the field: what is happening.
    pub status: String,
    /// How long the answers take.
    pub latency: Latency,
    /// The panel over the results, when there is one.
    pub preview: Option<Preview>,
    /// The rows of the settings panel: label, value.
    pub settings: Vec<(String, String)>,
    /// The rows of the help panel, when it has the keyboard: the key,
    /// and what it does.
    pub help: Vec<(String, String)>,
    /// Which row of the settings panel is selected.
    pub settings_selected: usize,
    /// The rows of the dialog that creates a tab: label, value.
    ///
    /// The two fields and then the suggestions under the second, in the
    /// order the dialog has them — the picture draws them with the panel's
    /// own brush, exactly as it draws the settings and the help.
    pub new_tab: Vec<(String, String)>,
    /// Which row of the dialog that creates a tab is marked.
    ///
    /// The field that has the keyboard, or the suggestion that is marked:
    /// the dialog's own answer, and the picture marks the row it names.
    pub new_tab_selected: usize,
    /// The rows of the context menu the right-click on the field opens: the
    /// header, then one row per order the list can be shown in, with the
    /// mark on the one it is in.
    pub context: Vec<(String, String)>,
    /// Which row of the context menu is marked.
    pub context_selected: usize,
    /// Rows of the interactive command/filter palette (`Mode::Palette`).
    pub palette: Vec<(String, String)>,
    /// Selected row index in `Mode::Palette`.
    pub palette_selected: usize,
    /// First visible row index for scrollable modal panels.
    pub panel_top: usize,
    /// The labels of the tabs, in the order the strip draws them.
    ///
    /// Fewer than two means there is no strip: one tab is not a choice, so
    /// a launcher with a single tab looks exactly as it always did. The
    /// labels are the strip's own words and nothing else — the filters a
    /// tab pre-configures are the model's, and the picture never sees them.
    pub tabs: Vec<String>,
    /// Which tab is active, counted in `tabs`.
    pub active_tab: usize,
    /// Which end of the strip of tabs the `+` sits at.
    ///
    /// The view carries everything the window draws, and where the `+` is
    /// drawn is drawn: a panel that moves it wears the new side on the very
    /// next frame, and a view that could not say it would paint the strip
    /// the user has just moved.
    pub plus: rgy_launcher::PlusSide,
    /// The colours this frame is painted in.
    pub theme: Theme,
    /// How opaque the panel is.
    pub alpha: u32,
    /// Where the window sits on the work area, in thousandths.
    pub anchor: (u32, u32),
    /// How wide the window is, in the model's units.
    pub width: u32,
    /// How big the picture is drawn, in the user's own scale.
    ///
    /// The zoom is the user's half of the scale: the screen's own scale
    /// is the platform's, and the two are one number — how big a model
    /// unit is on the glass. The view carries it because the view is
    /// what the window wears, and a window that wore the old zoom would
    /// draw the old picture one frame later.
    pub zoom: rgy_launcher::Zoom,
    /// Whether preview is presented side-by-side in a split pane when wide enough.
    pub preview_split: bool,
    /// Active search query highlighted inside preview lines.
    pub preview_query: Option<String>,
    /// Compact search mode badge pill shown near the input (`GREP`, `SEM`, `HYBRID`).
    pub mode_badge: Option<String>,
    /// Compact metadata summary shown in the footer (`1.5 KiB · 2h · rs · PT-BR`).
    pub meta_line: Option<String>,
    /// Inline calculator banner `(result, hint)` when typing `= <expr>`.
    pub calc_banner: Option<(String, String)>,
    /// Total number of results before window slicing (drives scrollbar sizing).
    pub total_rows: usize,
    /// Panel row cap matching `App::visible_panel_rows()`.
    pub panel_visible: usize,
    /// Optional RGB colour swatches matching rows in modal panels (`Mode::Settings` / `Mode::Palette`).
    pub panel_swatches: Vec<Option<rgy_launcher::Rgb>>,
    /// Optional custom RGB accents per tab in `tabs`.
    pub tab_accents: Vec<Option<rgy_launcher::Rgb>>,
    /// Number of currently marked rows in multi-select mode.
    pub marked_count: usize,
    /// Latency presentation mode (`latency.display`).
    pub latency_display: rgy_launcher::LatencyDisplay,
    /// Sparkline style when `latency_display == Full` (`latency.graph_style`).
    pub spark_style: rgy_launcher::SparkStyle,
    /// Window and UI card corner geometry (`overlay.corners`).
    pub corners: rgy_launcher::CornerStyle,
    /// Whether pointer hover highlight is enabled (`overlay.hover`).
    pub hover_highlight: bool,
    /// Whether resize edge glow and width HUD pill are enabled (`overlay.resize_hud`).
    pub resize_hud: bool,
    /// Category pill labels displayed across the top of `Mode::Settings`.
    pub settings_tabs: Vec<String>,
    /// Active category index inside `settings_tabs`.
    pub settings_tab: usize,
    /// Live search query filtering Settings rows (`/` or `Ctrl+F`).
    pub settings_filter: String,
    /// True while typing inside the Settings filter box.
    pub settings_filtering: bool,
    /// One-line contextual description for the highlighted Settings row.
    pub settings_description: String,
    /// Visual widget hints (`Toggle`, `Slider`, `Swatch`, modified dot) matching `settings`.
    pub settings_visuals: Vec<rgy_launcher::RowVisual>,
    /// Whether non-color accessibility cues (matched underline + bolder active bar) are enabled.
    pub non_color_cues: bool,
    /// Optional backdrop polarity suggestion banner `(sampled_rgb, message)`.
    pub backdrop_banner: Option<(rgy_launcher::Rgb, String)>,
    /// Whether the backend should sample desktop backdrop pixels right before showing.
    pub backdrop_sampling: bool,
}

/// What the host says the window should do about the event it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// Nothing: the window has done what the event asked.
    None,
    /// Show the window, with this view, at this size.
    Show(View, i32, i32),
    /// Hide the window. The process stays.
    Hide,
    /// Repaint, with this view, at this size.
    Paint(View, i32, i32),
    /// End the loop.
    Quit,
}

/// What the compositor said about the window's own picture.
///
/// X11 has no compositor refusing a window's own pixels: a window always
/// gets its drawable. The answer is kept so that the driver's question —
/// the one it asks a Windows compositor — has one answer on both hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compositor {
    /// Nothing was handed to it yet.
    Unknown,
    /// It took the picture.
    Accepted,
    /// It threw the picture away.
    Refused,
}

/// What the process knows about the screen's scale.
///
/// X11 reports pixels, not a scale: the launcher is drawn at one unit per
/// pixel and the answer is `PerMonitor`, the answer that says nothing has
/// to be stretched. The variants are the Windows ones because the driver
/// does not ask which platform it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Awareness {
    /// The process knows the scale of the monitor the window is on.
    PerMonitor,
    /// The process knows the system's scale.
    System,
    /// The process does not know the scale at all.
    Unaware,
}
