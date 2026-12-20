// SPDX-License-Identifier: Apache-2.0

//! Shared launcher window types for Linux/X11.
//!
//! Mirrors `rgy-launcher-windows` so `bins/rgxy/src/gui.rs` stays platform-agnostic.
//! Kept un-gated by `target_os` so key and frame logic can be tested on any host.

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
    /// Ctrl+D: star or unstar the selected file.
    CtrlD,
    /// Ctrl+Space: toggle multi-select mark on the selected row.
    CtrlSpace,
    /// Ctrl+U: clear the query.
    CtrlU,
    /// Ctrl+A: the caret to the start of the field.
    CtrlA,
    /// Ctrl+E: the caret to the end of the field.
    CtrlE,
    /// Ctrl+Left: previous tab (default binding; see `rgy_launcher::Bindings`).
    CtrlLeft,
    /// Ctrl+Right: the next tab.
    CtrlRight,
    /// Ctrl+Alt+Left: move caret one word left.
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
    /// Ctrl+Tab: next tab.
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
    /// Ctrl+Shift+L: copy CAS sheet as LaTeX.
    CtrlShiftL,
    /// Ctrl+Shift+P: toggle keeping the bar open when clicking outside (`overlay.keep_open`).
    CtrlShiftP,
    /// Ctrl+S: quick-save active CAS draft.
    CtrlS,
    /// Ctrl+O: quick-load CAS draft.
    CtrlO,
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
    /// Unmapped modifier+key chord captured for physical global hotkey recording.
    RawCombo {
        modifiers: u8,
        key: u32,
    },
    Other,
}

/// Pointer input in model units relative to the window's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mouse {
    /// Left button down.
    Click { x: u32, y: u32 },
    /// Left button double-click.
    DoubleClick { x: u32, y: u32 },
    /// Left button down in the query field at character index `index`.
    Field { index: usize, extend: bool },
    /// Pointer drag inside the query field.
    FieldDrag { index: usize },
    /// Left button double-click in the query field.
    FieldDoubleClick { index: usize },
    /// Left button triple-click in the query field.
    FieldTripleClick,
    /// Left click inside the RGXY Calculator results text box.
    CalcResult { index: usize, extend: bool },
    /// Drag motion inside the RGXY Calculator results text box.
    CalcResultDrag { index: usize },
    /// Double-click inside the RGXY Calculator results text box.
    CalcResultDoubleClick { index: usize },
    /// Triple-click inside the CAS results text box (select all results).
    CalcResultTripleClick,
    /// Click or drag on the CAS pane scrollbar setting the first visible row.
    CalcScroll { top: usize },
    /// Left click on the CAS header Load (open draft / `.txt`) icon button.
    CasLoad,
    /// Left click on the CAS header Save (save draft / `.txt`) icon button.
    CasSave,
    /// Left click on tab `index` in the strip (checked before the field).
    Tab { index: usize },
    /// Left button double-click on a tab (edit tab).
    TabDoubleClick { index: usize },
    /// Middle button press on a tab (close unpinned tab).
    TabMiddleClick { index: usize },
    /// Right button press on a tab (tab context menu).
    TabContext { index: usize },
    /// Left click on the `+` button at the end of the tab strip.
    NewTab,
    /// Left click on the star icon of row `index` in `view.rows` (checked before strip, field, and row).
    Star { index: usize },
    /// Pointer dragged from tab `from` onto tab `to`.
    TabDrag { from: usize, to: usize },
    /// `Ctrl+Alt` vertical-edge drag requesting `width` in model units (clamped by the driver).
    Resize { width: u32 },
    /// Edge drag ended; persists width and optional left-edge `overlay.x` anchor (`0..=1000`).
    ResizeEnd { across: Option<u32> },
    /// Double-click on a vertical edge with `Ctrl+Alt` resets width to default.
    ResizeReset,
    /// Right button press over the input field (opens context menu).
    Context,
    /// Right button press outside the input field (e.g. on a result row).
    RowContext { x: u32, y: u32 },
    /// Wheel notches; positive scrolls down.
    Wheel(i32),
    /// `Ctrl` + mouse wheel: positive steps zoom in, negative steps zoom out.
    ZoomWheel(i32),
    /// Left click on a category tab pill in Settings (`SettingsCategory::TABS[index]`).
    SettingsTab { index: usize },
    /// Left click on the Settings filter pill (`/`) to toggle filter typing.
    SettingsFilter,
    /// Left click on the adaptive backdrop suggestion pill.
    BackdropBanner,
    /// Left click on the transient `Ctrl+Alt` + hover settings quick pill.
    QuickSettings,
    /// Left click on the transient `Ctrl+Alt` + hover mode-toggle quick pill.
    QuickMode,
}

/// Query field bounds in model units, recorded by the renderer for hit-testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Field {
    pub text_left: i32,
    pub room: i32,
    pub top: i32,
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
    /// The window lost focus (the user clicked outside): hide unless `overlay.keep_open` is enabled.
    FocusLost,
    /// Show the window without hiding it if already visible (avoids tray double-click flicker).
    Show,
    /// The launcher's settings were asked for: show the window with the
    /// panel open.
    Settings,
    /// Open `settings.json` in the system editor (from the tray menu).
    OpenSettingsJson,
    /// A file or folder was dropped onto the launcher window.
    DropPath(String),
    /// Multiple files or folders were dropped onto the launcher window at once.
    DropPaths(Vec<String>),
    /// A `.tabfilter` file path arrived from a second launcher instance (file association / CLI).
    OpenTabFilter(String),
    /// Something the window is waiting for has arrived.
    Wake,
    /// The window was closed.
    Quit,
    /// The clock ticked: the host decides whether the typing has settled.
    Tick,
    /// Sampled desktop RGB pixels captured right before showing the window.
    Backdrop(Vec<rgy_launcher::Rgb>),
}

/// Owned snapshot of frame state (X11 event unions cannot borrow across calls).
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
    /// Rows of the new-tab dialog: `(label, value)`.
    pub new_tab: Vec<(String, String)>,
    /// Selected row index in the new-tab dialog.
    pub new_tab_selected: usize,
    /// Rows of the input field context menu: header followed by sort options.
    pub context: Vec<(String, String)>,
    /// Which row of the context menu is marked.
    pub context_selected: usize,
    /// Rows of the interactive command/filter palette (`Mode::Palette`).
    pub palette: Vec<(String, String)>,
    /// Selected row index in `Mode::Palette`.
    pub palette_selected: usize,
    /// First visible row index for scrollable modal panels.
    pub panel_top: usize,
    /// Tab labels in strip order (strip hidden when fewer than two).
    pub tabs: Vec<String>,
    /// Active tab index in `tabs`.
    pub active_tab: usize,
    /// Which end of the tab strip displays `+`.
    pub plus: rgy_launcher::PlusSide,
    /// Frame colour palette.
    pub theme: Theme,
    /// Panel opacity.
    pub alpha: u32,
    /// Window position on the work area, in permille.
    pub anchor: (u32, u32),
    /// Window width in model units.
    pub width: u32,
    /// User zoom factor composed with the monitor scale.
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
    /// Two-column RGXY Calculator pane with selectable results box.
    pub calc_pane: Option<rgy_launcher::calc::CalcPaneView>,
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
    /// Resolved customizable icon style, tint color, and per-slot/per-extension overrides.
    pub icons: rgy_launcher::ResolvedIcons,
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

/// Compositor acceptance status (always `Accepted` on X11; mirrors Windows API).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compositor {
    /// Nothing was handed to it yet.
    Unknown,
    /// It took the picture.
    Accepted,
    /// It threw the picture away.
    Refused,
}

/// DPI awareness level (always `PerMonitor` on X11; mirrors Windows API).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Awareness {
    /// The process knows the scale of the monitor the window is on.
    PerMonitor,
    /// The process knows the system's scale.
    System,
    /// The process does not know the scale at all.
    Unaware,
}
