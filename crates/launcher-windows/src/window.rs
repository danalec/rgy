// SPDX-License-Identifier: Apache-2.0

//! The window: a compact overlay that appears over whatever is on screen.
//!
//! It is a plain Win32 popup — no window manager, no toolkit, no runtime —
//! because the launcher has to be *there* in a few milliseconds after the
//! key, and every layer between the key and the pixels is a layer that can
//! be slow.
//!
//! # What it looks like
//!
//! | | |
//! |---|---|
//! | shape | a rounded rectangle, 12 px of radius |
//! | backdrop | the window's own: a 32-bit premultiplied bitmap at ninety per cent opacity, so a tenth of the desktop shows through the near-black |
//! | shadow | the system's own drop shadow |
//! | type | Segoe UI Variable Text — Segoe UI where the platform has no variable face — and a heavier weight for the query |
//!
//! The backdrop is the window's own because the platform was asked and it
//! has none to give here: the Win11 host backdrop comes back untinted and
//! sharp, the blur-behind accent comes back ninety-six per cent opaque and
//! breaks the text GDI draws, and `DwmEnableBlurBehindWindow` paints a
//! white void. A window that believes in a blur that is not there is a
//! window that shows the screen it was opened on, so the panel carries its
//! own alpha — and the system's own shadow is left where it was.
//!
//! # How it behaves
//!
//! The window is dragged by the grip above the field, and keeps where it
//! was dropped for each monitor ([`crate::placement`]). A double click on
//! the grip, or a change of the configured position, forgets the current
//! monitor's.
//!
//! The window never takes the focus away from the window underneath for
//! longer than it is on screen, and it is always above: `WS_EX_TOPMOST`
//! and `WS_EX_TOOLWANDOW`, so it is not in the taskbar and not in the
//! alt-tab list. The keyboard focus it *does* take is the price of a
//! search box, and it gives it back the moment it is hidden.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};

use rgy_launcher::latency::Latency;
use rgy_launcher::layout::{BASE_DPI, SCALE_PERCENT, device_pixels, model_pixels};
use rgy_launcher::text::{Lang, Text};
use rgy_launcher::theme::Theme;
use rgy_launcher::{Action, Layout, Mode, Preview, Row};

use crate::paint::{self, Fonts, Icons};
use crate::placement::{self, Anchor, Bounds, Placements};
use crate::win::*;

// A struct the platform writes is the platform's struct, whole. Its
// layout is fixed at COMPILE TIME, not in a runtime test: a truncated
// struct is a buffer the platform writes past, and the size the caller
// hands to `cbSize` is the platform's own number. A runtime assertion
// protects one host, and only while the tests happen to run; these fail
// the build on every host the crate is compiled for. `win.rs` asserts
// the notification-area structs beside their definitions; the structs
// the window and its layer hand to the platform are asserted here.
//
// `MONITORINFO` (GetMonitorInfoW), `MSG` (GetMessageW), `PAINTSTRUCT`
// (BeginPaint), `RECT` (GetWindowRect) and `KBDLLHOOKSTRUCT` (the
// low-level hook) are filled in by the platform. `BitmapInfoHeader`,
// `BitmapInfo`, `BlendFunction`, `Size` and `WNDCLASSEXW` are laid out
// for it to read. Fields whose offset the code reads are fixed too, so
// a reordering fails the build rather than misreading the answer.
const _: () = assert!(core::mem::size_of::<MONITORINFO>() == 40);
const _: () = assert!(core::mem::offset_of!(MONITORINFO, rcMonitor) == 4);
const _: () = assert!(core::mem::offset_of!(MONITORINFO, rcWork) == 20);
const _: () = assert!(core::mem::offset_of!(MONITORINFO, dwFlags) == 36);
const _: () = assert!(core::mem::size_of::<MSG>() == 48);
const _: () = assert!(core::mem::offset_of!(MSG, wParam) == 16);
const _: () = assert!(core::mem::offset_of!(MSG, lParam) == 24);
const _: () = assert!(core::mem::offset_of!(MSG, pt) == 36);
const _: () = assert!(core::mem::size_of::<PAINTSTRUCT>() == 72);
const _: () = assert!(core::mem::offset_of!(PAINTSTRUCT, rcPaint) == 12);
const _: () = assert!(core::mem::offset_of!(PAINTSTRUCT, rgbReserved) == 36);
const _: () = assert!(core::mem::size_of::<BitmapInfoHeader>() == 40);
const _: () = assert!(core::mem::size_of::<BitmapInfo>() == 44);
const _: () = assert!(core::mem::size_of::<BlendFunction>() == 4);
const _: () = assert!(core::mem::size_of::<Size>() == 8);
const _: () = assert!(core::mem::size_of::<RECT>() == 16);
const _: () = assert!(core::mem::size_of::<POINT>() == 8);
const _: () = assert!(core::mem::size_of::<WNDCLASSEXW>() == 80);
const _: () = assert!(core::mem::size_of::<KBDLLHOOKSTRUCT>() == 24);

/// The window's class name. One window, one class, one registration.
const CLASS_NAME: &[u16] = &[
    b'r' as u16,
    b'g' as u16,
    b'y' as u16,
    b'x' as u16,
    b'y' as u16,
    b'W' as u16,
    b'i' as u16,
    b'n' as u16,
    b'd' as u16,
    b'o' as u16,
    b'w' as u16,
    0,
];

/// The message the hotkey posts, so the window wakes up and shows itself.
pub const WM_TOGGLE: UINT = WM_APP + 1;

/// The message that asks the window to **show** itself, and not to toggle.
///
/// A second launcher posts this to the first one's window: the user
/// started the launcher again, and what they asked for is to see it. A
/// toggle would hide a window that was already up — the same reason the
/// notification area's click asks for a showing and not for a toggle.
pub const WM_SHOW: UINT = WM_APP + 2;

/// The message the worker posts when an answer is in the channel.
///
/// The window's thread is asleep in its message loop until something
/// happens, and the something is this: the answer arrived, and the loop
/// has to look at it now. Without it the answer waits for the next tick
/// of the clock — measured on 2026-11-04, the wait was up to a clock
/// (120 ms) and the median a paint later than it had to be.
pub const WM_WAKE: UINT = WM_APP + 3;

/// The right button went down over the window's client area.
///
/// A posted message, like the left button's press, so the pump answers it
/// where the host is not inside a platform call and the place is in the
/// word's two halves. `win.rs` names the pointer's messages the window
/// answers and this one is the window's own: it is asked here and nowhere
/// else. The context menu the platform would send afterwards is not
/// answered — a right click that answered both would open the menu twice.
const WM_RBUTTONDOWN: UINT = 0x0204;
const WM_MBUTTONDOWN: UINT = 0x0207;

// Four private messages, four distinct numbers. The tray's callback is a
// message the shell sends to the window procedure, and WM_SHOW is a message
// a second launcher posts to the pump: if they shared an id, a posted
// callback would be answered as a showing (the tray's menu would never
// open) and a posted showing that reached the procedure would fabricate a
// tray click. WM_APP+4 is the next free number, and the assertion makes a
// future collision a compile error rather than a click that does nothing.
const _: () = {
    assert!(WM_TOGGLE != WM_SHOW);
    assert!(WM_TOGGLE != WM_WAKE);
    assert!(WM_TOGGLE != crate::tray::WM_TRAY);
    assert!(WM_SHOW != WM_WAKE);
    assert!(WM_SHOW != crate::tray::WM_TRAY);
    assert!(WM_WAKE != crate::tray::WM_TRAY);
};

/// The timer the debounce rides on.
const TIMER_TICK: usize = 1;

/// How often the window ticks while it is up.
///
/// A sixth of a second: long enough that a burst of typing is one search,
/// short enough that the answer feels like it came with the typing.
const TICK_MS: u32 = 120;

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
    /// Ctrl+X: cut the selection in the field to the clipboard.
    CtrlX,
    /// Ctrl+V: paste the clipboard's text into the query.
    CtrlV,
    /// Ctrl+Z: undo the last edit in the field.
    CtrlZ,
    /// Ctrl+Y: redo the last undone edit in the field.
    CtrlY,
    /// Ctrl+Shift+Z: redo the last undone edit in the field.
    CtrlShiftZ,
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
    /// Ctrl+Alt+Delete: close the tab of the strip that is active.
    ///
    /// Windows keeps the combination for its own secure attention
    /// sequence and never hands it to a window, so on that host this key
    /// is a name the bindings can carry and nothing else. The translation
    /// answers it all the same: what the platform does not deliver is the
    /// platform's business, and a key the table refused to name would be
    /// a key the panel could not rebind.
    CtrlAltDelete,
    /// Ctrl+U: clear the query.
    CtrlU,
    /// Ctrl+A: the caret to the start of the field.
    CtrlA,
    /// Ctrl+E: the caret to the end of the field.
    CtrlE,
    /// Ctrl+Left: the caret to the start of the word before it.
    CtrlLeft,
    /// Ctrl+Right: the caret to the end of the word after it.
    CtrlRight,
    /// Ctrl+Alt+Left: the caret by words, now that Ctrl+Left is a tab.
    CtrlAltLeft,
    /// Ctrl+Alt+Right: the caret by words the other way.
    CtrlAltRight,
    /// Ctrl+Shift+Left: extend the selection to the start of the word before the caret.
    CtrlShiftLeft,
    /// Ctrl+Shift+Right: extend the selection to the end of the word after the caret.
    CtrlShiftRight,
    /// Ctrl+Up: the query used before the one on the field.
    CtrlUp,
    /// Ctrl+Down: the query used after it.
    CtrlDown,
    /// Ctrl+PageUp: the previous tab of the strip.
    CtrlPageUp,
    /// Ctrl+PageDown: the next tab of the strip.
    CtrlPageDown,
    /// Ctrl+Tab: the next tab of the strip, the way a browser's tabs are
    /// walked.
    CtrlTab,
    /// Ctrl+N: the dialog that creates a tab.
    CtrlN,
    /// Ctrl+F: live-filter rows inside Settings.
    CtrlF,
    /// Ctrl+D: star the selected file, or take the star away.
    CtrlD,
    /// Ctrl+Space: toggle multi-select mark on the selected row.
    CtrlSpace,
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
    /// The wheel turned: whole notches, positive **down** the list — a
    /// turn away from the user.
    Wheel(i32),
    /// The left button went down in the field, over this character.
    ///
    /// The field's text is drawn, not edited by the platform: the only
    /// thing that measured it is the painter, and this is its answer.
    Field {
        /// How many characters into the query the point is.
        index: usize,
        /// Whether Shift was down: the click extends the selection
        /// instead of starting a new place.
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
    /// The strip is above the field and the tab is asked first: a press on
    /// a tab is a press on a tab, and it starts no drag of the field's
    /// text.
    Tab {
        /// Which tab was pressed, counted from the strip's left: its place
        /// in the view's own `tabs`.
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
    /// The pointer moved over another tab while a tab was being dragged:
    /// `from` is the tab the drag started on, `to` the tab under the pointer.
    TabDrag {
        /// The tab the drag started on.
        from: usize,
        /// The tab under the pointer now.
        to: usize,
    },
    /// The left button went down on the `+` at the right end of the strip.
    ///
    /// The `+` is asked before the tabs and before the field, exactly as
    /// the strip is asked before the field: a press on it opens the dialog
    /// that creates a tab, and it starts no drag of the field's text.
    NewTab,
    /// The left button went down on the star mark of a row.
    ///
    /// The mark is asked before the strip, before the `+`, before the
    /// field and before the row itself: a press on it is a press on the
    /// star, so it selects no row, starts no drag of the field's text
    /// and opens nothing. The index is counted in `view.rows`, the rows
    /// the picture drew.
    Star {
        /// Which row's mark was pressed, counted in `view.rows`.
        index: usize,
    },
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
    /// The pointer dragged a vertical edge of the window with `Ctrl+Alt`
    /// down: the width it asks for, in the model's units.
    ///
    /// The window does not clamp it — the settings hold the range the panel
    /// offers — and it does not resize itself: the driver wears the width
    /// and the next frame is the size the model asks for.
    Resize {
        /// The width the drag asks for, in the model's units.
        width: u32,
    },
    /// The edge drag ended: the driver writes the width (and updated horizontal
    /// anchor when dragging the left edge) to the file.
    ResizeEnd {
        /// Updated horizontal anchor (`overlay.x`, `0..=1000`) when a left-edge
        /// drag shifted the window horizontally.
        across: Option<u32>,
    },
    /// Double-clicking a vertical edge with `Ctrl+Alt` resets width to default.
    ResizeReset,
    /// `Ctrl` + mouse wheel: positive steps zoom in, negative steps zoom out.
    ZoomWheel(i32),
    /// Left click on a category tab pill in Settings (`SettingsCategory::TABS[index]`).
    SettingsTab { index: usize },
    /// Left click on the Settings filter pill (`/`) to toggle filter typing.
    SettingsFilter,
    /// Left click on the adaptive backdrop suggestion pill.
    BackdropBanner,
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
    /// toggle. A double click is two clicks, and a toggle would show the
    /// window and hide it again — a window that flickers is a window that
    /// is not there — and the shell sends the same click twice when the
    /// user double-clicks.
    Show,
    /// The launcher's settings were asked for: show the window with the
    /// panel open.
    ///
    /// The notification area's menu asks with this. The panel is opened
    /// from the field by `>settings`, and the menu is where a user who
    /// has forgotten the command looks for it.
    Settings,
    /// Open `settings.json` in the system's editor (from tray menu).
    OpenSettingsJson,
    /// A file or folder was dropped onto the launcher window.
    DropPath(String),
    /// Something the window is waiting for has arrived.
    ///
    /// The worker that asks the daemon posts this when the answer is in
    /// the channel: without it the window would look at the channel at
    /// the next tick of the clock, up to a clock later than the answer.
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
/// It owns its strings rather than borrowing them: the window's procedure
/// is called by the system, not by the host, and a borrow that outlived
/// the call would be a lie about who owns what.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    pub query: String,
    /// Where the caret is, counted in characters from the start of the
    /// query.
    pub caret: usize,
    /// Inline ghost completion suffix when caret is at end.
    pub ghost: String,
    /// The selected characters, as a start and an end in order.
    ///
    /// `None` when nothing is selected. The model owns the selection;
    /// the window draws the band it describes, behind the text.
    pub selection: Option<(usize, usize)>,
    /// The line the empty field shows.
    ///
    /// The word is the vocabulary's, and the window fills it with the
    /// word of the language it speaks: the host owns the rows and the
    /// query, and the words are the window's.
    pub placeholder: String,
    pub rows: Vec<Row>,
    pub selected: usize,
    pub top: usize,
    pub mode: Mode,
    pub menu: Vec<Action>,
    /// Which action of the menu is selected.
    pub menu_selected: usize,
    pub warnings: Vec<String>,
    /// The one line under the field: what is happening.
    pub status: String,
    /// How long the answers take.
    ///
    /// The figures are the model's: the meter lives in the model and the
    /// window draws what the model measured. An empty figure is not a
    /// measurement — before the first answer there is nothing to show,
    /// and a window that says "0 ms" then is a window that reports a
    /// measurement it never took.
    pub latency: Latency,
    /// The panel over the results, when there is one.
    pub preview: Option<Preview>,
    /// The rows of the settings panel, when it has the keyboard.
    ///
    /// Each row is a label and the value it holds, both already spelled
    /// in the language the user reads and in the words the settings
    /// say: the panel draws what it is given, and the settings are the
    /// host's.
    pub settings: Vec<(String, String)>,
    /// The rows of the help panel, when it has the keyboard: the key,
    /// and what it does.
    pub help: Vec<(String, String)>,
    /// Which row of the settings panel is selected.
    pub settings_selected: usize,
    /// The rows of the dialog that creates a tab, when it has the keyboard.
    ///
    /// The two fields first — the name and the filters — and then the
    /// suggestions under the second, already spelled in the language the
    /// user reads: the dialog is the model's
    /// ([`rgy_launcher::newtab::NewTab::rows`]), and the panel draws what
    /// it is given exactly as it draws the settings' and the help's rows.
    pub new_tab: Vec<(String, String)>,
    /// Which row of the dialog that creates a tab is marked.
    pub new_tab_selected: usize,
    /// The rows of the context menu the right-click on the field opens: the
    /// header, then one row per order the list can be shown in, with the
    /// mark on the one it is in. The panel draws them as it draws the
    /// settings' and the help's rows.
    pub context: Vec<(String, String)>,
    /// Which row of the context menu is marked.
    pub context_selected: usize,
    /// Rows of the interactive command/filter palette (`Mode::Palette`).
    pub palette: Vec<(String, String)>,
    /// Selected row index in `Mode::Palette`.
    pub palette_selected: usize,
    /// First visible row index for scrollable modal panels.
    pub panel_top: usize,
    /// The colours this frame is painted in.
    ///
    /// The view carries everything the window draws, and the colours are
    /// drawn things: a panel that changes the theme wears the new one on
    /// the very next frame, and a view that could not say its colours
    /// would be a view the window painted in the ones before.
    pub theme: rgy_launcher::theme::Theme,
    /// How opaque the panel is.
    pub alpha: u32,
    /// Where the window sits on the work area, in thousandths.
    pub anchor: (u32, u32),
    /// How wide the window is, in the model's units.
    ///
    /// The host sizes the window from `App::layout().width`, and the
    /// picture has to be drawn at that same width. The view carries it
    /// so the painting can measure itself from it: a picture measured
    /// only from the rows would keep the geometry's default 600 units,
    /// and the strip it left at the right of a wider window would be a
    /// solid bar once the compositor gave those pixels full alpha.
    pub width: u32,
    /// How big the picture is drawn, in the user's own scale.
    ///
    /// The zoom is the user's half of the scale: the screen's own scale
    /// is the platform's, and the two are one number — how big a model
    /// unit is on the glass. The view carries it because the view is
    /// what the window wears, and a window that wore the old zoom would
    /// draw the old picture one frame later.
    pub zoom: rgy_launcher::Zoom,
    /// The labels of the strip of tabs, in the order the strip shows them.
    ///
    /// The strip is drawn when there are two or more: one tab is not a
    /// choice, and a window with a single tab — or with none — is the
    /// window there has always been.
    pub tabs: Vec<String>,
    /// Which tab of the strip is active.
    pub active_tab: usize,
    /// Which end of the strip of tabs the `+` sits at.
    ///
    /// The view carries everything the window draws, and where the `+` is
    /// drawn is drawn: a panel that moves it wears the new side on the very
    /// next frame, and a view that could not say it would paint the strip
    /// the user has just moved.
    pub plus: rgy_launcher::PlusSide,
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
    /// Optional RGB colour swatches matching rows in modal panels (`Mode::Settings` / `Mode::Palette`).
    pub panel_swatches: Vec<Option<rgy_launcher::Rgb>>,
    /// Optional custom RGB accents per tab in `tabs`.
    pub tab_accents: Vec<Option<rgy_launcher::Rgb>>,
    /// Number of currently marked rows in multi-select mode.
    pub marked_count: usize,
    /// Panel row cap matching `App::visible_panel_rows()`.
    pub panel_visible: usize,
    /// Total number of results before window slicing (drives scrollbar sizing).
    pub total_rows: usize,
    /// Latency presentation mode (`latency.display`).
    pub latency_display: rgy_launcher::LatencyDisplay,
    /// Sparkline style when `latency_display == Full` (`latency.graph_style`).
    pub spark_style: rgy_launcher::SparkStyle,
    /// Window and badge corner geometry (`overlay.corners`).
    pub corners: rgy_launcher::CornerStyle,
    /// Whether pointer hover highlight is enabled (`overlay.hover`).
    pub hover_highlight: bool,
    /// Whether resize edge glow and pixel HUD pill are enabled (`overlay.resize_hud`).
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
///
/// The window owns itself, and the host owns the state: the two talk
/// through this, and the window does what it is told. A host that reached
/// into the window instead would have to borrow it while the window is
/// running the loop that calls it — and the borrow checker is right about
/// that one.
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

/// What the desktop window manager said about the window's own picture.
///
/// A layered window is composited by the compositor, and the compositor
/// has the last word: a picture it refuses leaves the window with nothing
/// to show, and a window with nothing to show is a launcher the user
/// cannot see.
///
/// The answer is asked while the window is still hidden, because there is
/// no second chance to find out.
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
/// A process that does not know it has its windows virtualized: the
/// platform stretches the picture, and every scale the launcher works out
/// is the system's instead of the monitor's. The launcher still works --
/// it is the picture that is stretched -- and the answer is kept so that
/// the line under the field can say so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Awareness {
    /// The process knows the scale of the monitor the window is on.
    PerMonitor,
    /// The process knows the system's scale, and the platform stretches
    /// the window when the monitor's is another.
    System,
    /// The process does not know the scale at all.
    Unaware,
}

/// The state the window's procedure reads.
struct State {
    view: View,
    /// The language the window is speaking.
    ///
    /// The words the window draws come from the vocabulary, and the
    /// vocabulary has a column per language: the window holds the
    /// language it was given and asks the table for the word it needs.
    lang: Lang,
    // The picture's size is not state. `paint` returns it and `present`
    // uses it in the same frame to decide how much of the layer the
    // compositor may be given; a field written every frame and read
    // nowhere only gives false assurance that a resize used it.
    /// Whether the platform really gave the window its blur.
    ///
    /// The blur is behind the window, so the painting has to leave the
    /// client area alone where there is one — and where there is not,
    /// the window has to paint its own near-black.
    backdrop: bool,
    /// What the compositor said about the window's own picture.
    ///
    /// The window paints its own alpha and the compositor is the one that
    /// puts it on the screen: a picture it refuses leaves the window with
    /// nothing to show, and a window with nothing to show is a launcher
    /// the user cannot see.
    compositor: Compositor,
    /// What the process knows about the screen's scale.
    awareness: Awareness,
    /// The window's own pixels, when the platform gave no backdrop.
    ///
    /// The shadow is still the system's own: the window is created
    /// without the layered style and made layered afterwards, and the
    /// ring around it measures the same as it did when the window was
    /// opaque.
    layer: Option<Layer>,
    /// Where the field's text was drawn in the most recent painted frame (layered or opaque).
    field: core::cell::Cell<Option<paint::Field>>,
    /// Whether the window hid itself.
    ///
    /// A window that hides itself makes the application inactive, and an
    /// inactive application says goodbye again -- and answering that would
    /// open the window the user just closed. The flag tells the two
    /// apart: the window says goodbye, or the user says it.
    hiding: bool,
    /// The user went somewhere else and the window has to get out of the
    /// way.
    ///
    /// The answer is given by the message pump and not by the window
    /// procedure: the message can arrive while the host is inside a
    /// platform call -- opening a file changes the activation -- and
    /// answering it from there would ask the host for the state it is
    /// already using.
    focus_lost: bool,
    /// The icons, one per kind, resolved the first time they are needed.
    icons: Icons,
    /// The window's fonts, made once and deleted with the window.
    fonts: Fonts,
    /// The colours the window paints in.
    ///
    /// The colours live in the state and not in the [`Window`] wrapper
    /// because the painting happens in the window's procedure, which
    /// reaches the window through this state and through nothing else:
    /// a colour the procedure could not read would be a colour the
    /// picture never wore. They start as the window's own palette and
    /// [`Window::set_colours`] is the one way they change.
    colours: paint::Colours,
    /// The panel's own alpha: ninety per cent.
    ///
    /// Almost black and slightly transparent: a tenth of the desktop
    /// shows through, and the panel keeps its colour where the desktop is
    /// dark. It is the alpha that lets the desktop through where the
    /// panel draws nothing — the rounded corners are the region's own,
    /// and the shadow is the system's own, and the alpha is what is left
    /// of the panel.
    ///
    /// It is the state's own number and not a constant because the theme
    /// carries it: [`Window::set_colours`] takes it with the palette,
    /// clamped to the range a panel is a panel in.
    panel_alpha: u8,
    /// The scale of the monitor the window is on, in per cent.
    ///
    /// The picture is drawn in device pixels and the drawing is in the
    /// model's units: the scale is what tells the two apart.
    scale: u32,
    /// The half of a character the platform is sending in two pieces.
    ///
    /// A character outside the Basic Multilingual Plane is two UTF-16
    /// code units, and the platform sends them as two messages. The
    /// window keeps the first half until the second one arrives: a
    /// surrogate is not a scalar value, and a window that reads each
    /// message on its own drops the character — the field would not
    /// move while the user typed an emoji.
    pending_char: Option<u16>,
    /// Why the notification area has no icon, when it has none.
    ///
    /// The launcher works without the icon — the hotkey does not go through
    /// the notification area — so a launcher that could not have the icon
    /// is not a launcher that could not start. But it IS a launcher with no
    /// face, and the reason is kept so that the question can be asked
    /// instead of guessed at.
    tray_error: Option<String>,
    /// The mouse's message the shell sent, waiting for the pump.
    tray_click: Option<UINT>,
    /// Tick deadline (`GetTickCount64()` ms) during which `focus_lost` from
    /// clicking/double-clicking the systray icon will NOT hide the bar.
    tray_show_until: u64,
    /// Set by `WM_CAPTURECHANGED` / `WM_CANCELMODE` when capture is stolen mid-drag.
    capture_lost: bool,
    /// Current client-area pointer position in device pixels for hover highlights.
    hover_point: Option<(i32, i32)>,
    /// Whether `TrackMouseEvent(TME_LEAVE)` is currently armed for this window.
    tracking_leave: bool,
    /// Vertical resize edge currently hovered (with `Ctrl+Alt`) or dragged.
    resize_edge: Option<rgy_launcher::layout::ResizeEdge>,
    /// True while a `Ctrl+Alt` edge resize drag is actively running.
    resize_dragging: bool,
    /// The message the shell broadcasts when the notification area is
    /// made again (`TaskbarCreated`).
    ///
    /// The number is the platform's and it changes with the session, so
    /// it is asked for and never written down. It is registered whether
    /// or not the shell took the icon: a launcher that starts before the
    /// taskbar exists has its icon refused, and this broadcast is the
    /// moment the refusal can be undone. Zero when the registration
    /// failed — a number nobody sends.
    taskbar_created: UINT,
    /// The shell made the notification area again, waiting for the pump.
    ///
    /// The broadcast is **sent** to the window's procedure, not posted:
    /// it never comes out of the queue, so the procedure keeps it and the
    /// pump answers it — the tray is the window's, not the state's, and
    /// the procedure cannot reach it.
    taskbar_made: bool,
    /// Where the window was when the platform's move loop started.
    drag_from: Option<RECT>,
    /// A move loop that ended, waiting for the pump: where it started.
    drag_ended: Option<RECT>,
    /// A double click on the grip, waiting for the pump.
    reset_asked: bool,
    /// How much of a wheel notch the last turn left over.
    ///
    /// A wheel can report less than a whole notch at a time, and a notch
    /// that was rounded down would be a turn the user made and the list
    /// never saw. What is left is kept until it makes a notch.
    wheel_left: i32,
}

/// The window's own pixels, for a window that paints its own alpha.
///
/// A layered window is composited by itself: the desktop window manager
/// does not paint behind it, and the window's own bitmap carries the
/// alpha that the compositor uses. The bitmap is the panel and nothing
/// else — the rounded corners are the region's own, and the shadow is
/// the system's own — and the alpha of every pixel is worked out after
/// the drawing, because GDI does not write the alpha channel of a
/// 32-bit bitmap.
///
/// The platform's own backdrops are better when there are any — they
/// come with the platform's blur — but on this host there are none, and
/// a window that believes in a blur that is not there is a window that
/// shows the screen it was opened on.
struct Layer {
    /// The context the panel is drawn into.
    dc: HDC,
    /// The bitmap that context holds.
    bitmap: HANDLE,
    /// The bitmap the context held before this one.
    ///
    /// A bitmap that is selected into a context cannot be deleted, and a
    /// null handle does not deselect it: the context goes back to this
    /// one before the panel's own bitmap is given back, or the panel
    /// leaks -- with its pixels -- every time the window is closed.
    previous: HANDLE,
    /// The bitmap's pixels, in the order the platform stores them.
    bits: *mut u8,
    /// The panel's width.
    width: i32,
    /// The panel's height.
    height: i32,
}

/// How far a pixel may be from the panel's own colour and still be the
/// panel's own colour.
///
/// The text is drawn with antialiasing, and its faintest edges are a
/// step away from the panel's colour. They are the panel's colour, and
/// they keep the panel's alpha: a text edge that is suddenly opaque
/// draws a dark line around every letter.
const PANEL_TOLERANCE: i32 = 8;

/// The window composites itself: its own pixels carry their own alpha.
const WS_EX_LAYERED: u32 = 0x0008_0000;

/// The window's own styles.
const GWL_EXSTYLE: i32 = -20;

/// The alpha of the window's own pixels is the alpha of the window.
const AC_SRC_ALPHA: u8 = 1;

/// The window is put on the screen with the alpha of its own pixels.
const ULW_ALPHA: u32 = 0x0000_0002;

/// The part of a layer the last picture covers, in device pixels.
///
/// The picture is measured from the view and the layer from the window;
/// the window can be clipped to the work area, so the picture is
/// normally the larger of the two. Only what the picture painted may be
/// handed to the compositor: `compose` gives every other pixel full
/// alpha, and an unpainted strip would become a solid black bar.
/// Clamping the picture to the layer is the comparison that catches a
/// picture that came out smaller than the surface it was drawn on — the
/// decision the last painted geometry is for.
fn covered_layer(layer: (i32, i32), picture: (i32, i32)) -> (i32, i32) {
    (
        picture.0.clamp(0, layer.0.max(0)),
        picture.1.clamp(0, layer.1.max(0)),
    )
}

impl Layer {
    /// A layer for a panel of this size.
    ///
    /// The bitmap is the panel's own size: the rounded corners are the
    /// region's, and the shadow is the system's, and the window's own
    /// pixels are only the panel.
    fn new(width: i32, height: i32) -> Option<Layer> {
        unsafe {
            let screen = GetDC(core::ptr::null_mut());
            if screen.is_null() {
                return None;
            }
            let dc = CreateCompatibleDC(screen);
            ReleaseDC(core::ptr::null_mut(), screen);
            if dc.is_null() {
                return None;
            }
            let (bitmap, bits, previous) = Layer::bitmap(dc, width, height);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            Some(Layer {
                dc,
                bitmap,
                previous,
                bits,
                width,
                height,
            })
        }
    }

    /// The bitmap the layer's context holds, for a panel of this size.
    ///
    /// The height is negative so that the first row of the bitmap is the
    /// top of the panel: a bitmap that grows upwards would put the
    /// panel's own picture upside down.
    ///
    /// The handle that was in the context comes back with it: the panel's
    /// own bitmap cannot be deleted while it is selected, so the context
    /// has to go back to what it held before.
    fn bitmap(dc: HDC, width: i32, height: i32) -> (HANDLE, *mut u8, HANDLE) {
        let info = Layer::info(width, height);
        let mut bits: *mut c_void = core::ptr::null_mut();
        let bitmap = unsafe {
            CreateDIBSection(
                dc,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                core::ptr::null_mut(),
                0,
            )
        };
        let mut previous = core::ptr::null_mut();
        if !bitmap.is_null() {
            previous = unsafe { SelectObject(dc, bitmap) };
        }
        (bitmap, bits.cast::<u8>(), previous)
    }

    /// The bitmap's own information: the header, and the room for the
    /// colours that a 32-bit bitmap does not need.
    fn info(width: i32, height: i32) -> BitmapInfo {
        BitmapInfo {
            header: BitmapInfoHeader {
                size: core::mem::size_of::<BitmapInfoHeader>() as u32,
                width,
                height: -height,
                planes: 1,
                bits: 32,
                compression: BI_RGB,
                image_size: 0,
                x_pixels_per_meter: 0,
                y_pixels_per_meter: 0,
                colors_used: 0,
                colors_important: 0,
            },
            colors: [0; 1],
        }
    }

    /// Give the layer a panel of another size.
    ///
    /// The bitmap is made again: the platform's bitmaps are of one size,
    /// and a launcher that is resized is a launcher that is drawn
    /// again.
    fn resize(&mut self, width: i32, height: i32) {
        if width == self.width && height == self.height {
            return;
        }
        unsafe {
            let (bitmap, bits, previous) = Layer::bitmap(self.dc, width, height);
            if bitmap.is_null() || previous.is_null() {
                // The context did not take the new bitmap: the panel keeps
                // the one it has.
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                return;
            }
            // The old bitmap is given back only after the new one is in
            // the context: a bitmap that is still selected cannot be
            // deleted. The context held the old panel's bitmap, so
            // putting the new one in deselected it -- and the old one can
            // go back now.
            let old = core::mem::replace(&mut self.bitmap, bitmap);
            DeleteObject(old);
            self.bits = bits;
        }
        self.width = width;
        self.height = height;
    }

    /// Put the window on the screen.
    ///
    /// The panel is drawn into the layer's own context, the alpha is
    /// worked out from what was drawn, and the whole thing is handed to
    /// the compositor: that is what a layered window is.
    ///
    /// The answer is the compositor's own: it took the picture or it
    /// threw it away, and a window whose picture was thrown away shows
    /// nothing at all. False says that.
    ///
    /// The picture is the window's own, and the words on it are the
    /// window's: a struct would be a struct that only this function and
    /// its caller ever see.
    #[allow(clippy::too_many_arguments)]
    fn present(
        &mut self,
        hwnd: HWND,
        view: &View,
        icons: &mut Icons,
        fonts: &Fonts,
        colours: &paint::Colours,
        alpha: u8,
        scale: u32,
        lang: Lang,
        overlay: paint::OverlayState,
        field_out: &core::cell::Cell<Option<paint::Field>>,
    ) -> bool {
        unsafe {
            // The panel's own colour is what the desktop shows through.
            // `paint` answers the size of the picture it drew: the layer
            // is measured from the window and the picture from the view,
            // and the two disagree when the window was clipped to the
            // work area. The size is used in this frame, not stored in
            // the window's state — a field written every frame and read
            // nowhere would only look like a resize used it.
            let (painted_width, painted_height, field) = paint::paint_with_overlay(
                self.dc, view, false, icons, fonts, colours, scale, lang, overlay,
            );
            field_out.set(Some(field));
            paint::grip(self.dc, painted_width, scale, colours);
            // Only the part of the layer the picture covers is handed to
            // the compositor. The picture is normally the larger of the
            // two; a smaller one would leave an unpainted strip, and
            // `compose` gives an unpainted pixel full alpha -- a solid
            // black bar. Comparing against the layer's own size is what
            // catches a picture/layer mismatch.
            let (covered_width, covered_height) =
                covered_layer((self.width, self.height), (painted_width, painted_height));
            debug_assert!(
                (covered_width, covered_height) == (self.width, self.height),
                "the picture does not cover the layer"
            );
            // The alpha is worked out after the drawing: GDI writes the
            // colour of a pixel and never its alpha.
            self.compose(colours, alpha);
            let screen = GetDC(core::ptr::null_mut());
            if screen.is_null() {
                return false;
            }
            let mut rect = RECT::default();
            GetWindowRect(hwnd, &mut rect);
            let dest = POINT {
                x: rect.left,
                y: rect.top,
            };
            let size = Size {
                width: covered_width,
                height: covered_height,
            };
            let source = POINT { x: 0, y: 0 };
            let blend = BlendFunction {
                operation: 0,
                flags: 0,
                constant_alpha: 255,
                alpha_format: AC_SRC_ALPHA,
            };
            let took = UpdateLayeredWindow(
                hwnd, screen, &dest, &size, self.dc, &source, 0, &blend, ULW_ALPHA,
            ) != 0;
            ReleaseDC(core::ptr::null_mut(), screen);
            took
        }
    }

    /// The alpha the window's own pixels carry.
    ///
    /// The panel's own colour — whatever theme painted it — is nearly
    /// opaque and the desktop shows through the rest of it; what the
    /// panel draws on it — the border, the query, the rows — is opaque,
    /// so the text keeps its edges.
    fn compose(&self, colours: &paint::Colours, alpha: u8) {
        let len = (self.width as usize) * (self.height as usize) * 4;
        let bg_b = premultiplied(colours.background_blue, alpha);
        let bg_g = premultiplied(colours.background_green, alpha);
        let bg_r = premultiplied(colours.background_red, alpha);
        let panel_b = colours.background_blue as i32;
        let panel_g = colours.background_green as i32;
        let panel_r = colours.background_red as i32;
        unsafe {
            let pixels = core::slice::from_raw_parts_mut(self.bits, len);
            for pixel in pixels.as_chunks_mut::<4>().0 {
                if (pixel[0] as i32 - panel_b).abs() <= PANEL_TOLERANCE
                    && (pixel[1] as i32 - panel_g).abs() <= PANEL_TOLERANCE
                    && (pixel[2] as i32 - panel_r).abs() <= PANEL_TOLERANCE
                {
                    // The panel's own colour: nearly opaque, and the
                    // colour it carries is the colour it has with
                    // that alpha in it.
                    pixel[0] = bg_b;
                    pixel[1] = bg_g;
                    pixel[2] = bg_r;
                    pixel[3] = alpha;
                } else {
                    // What is drawn on the panel is opaque.
                    pixel[3] = 255;
                }
            }
        }
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            // The context goes back to the bitmap it held before the
            // panel's own: a bitmap that is selected cannot be deleted,
            // and a null handle does not deselect it -- the panel's
            // bitmap and its pixels would leak with it.
            if !self.previous.is_null() {
                SelectObject(self.dc, self.previous);
            }
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

/// Whether a pixel is the panel's own colour, or one step away from it.
///
/// The text's faintest edges are the panel's colour: they are the
/// panel, and they keep the panel's alpha. The panel's colour is the
/// CURRENT theme's background — the comparison follows the colours the
/// picture was painted in, and a tolerance pinned to one theme's
/// channels would treat every other theme's panel as drawing, and paint
/// it opaque.
#[cfg(test)]
fn is_the_panel(blue: u8, green: u8, red: u8, colours: &paint::Colours) -> bool {
    let near = |value: u8, panel: u8| (value as i32 - panel as i32).abs() <= PANEL_TOLERANCE;
    near(blue, colours.background_blue)
        && near(green, colours.background_green)
        && near(red, colours.background_red)
}

/// A colour with the alpha it carries already in it.
///
/// The compositor reads a layered window's bitmap as premultiplied: the
/// colour of a pixel that is half transparent is half as bright.
fn premultiplied(colour: u8, alpha: u8) -> u8 {
    ((colour as u32 * alpha as u32) / 255) as u8
}

/// What is told that the saved places changed.
type PlacementsListener = Box<dyn FnMut(&Placements)>;

/// The window.
pub struct Window {
    hwnd: HWND,
    /// The state, as a pointer and not as a box.
    ///
    /// The window procedure reaches the state through the window's own
    /// user data, and this is the same pointer: one path to the object,
    /// one provenance, and no borrow that outlives the call that made
    /// it. A box here would be a second path, and two live `&mut` to the
    /// same object are what the compiler is free to assume cannot
    /// happen.
    state: NonNull<State>,
    /// The window's width, in device pixels.
    width: i32,
    /// The window's height, in device pixels.
    height: i32,
    /// The size the model asked for, in the model's own units.
    ///
    /// The model speaks in the units of a 96-DPI screen and the window
    /// is in device pixels: the scale is what tells the two apart, and
    /// the model's size is kept so that the window can be sized again
    /// when the scale changes.
    model: (i32, i32),
    /// The scale the picture is drawn at, in per cent.
    ///
    /// This is the **composed** scale: the screen's own scale times the
    /// user's zoom, because the two are one number — how big a model unit
    /// is on the glass — and the picture, the fonts and the window's size
    /// all answer to it.
    scale: u32,
    /// The scale of the monitor alone, in per cent.
    ///
    /// The screen's own answer, kept apart from the user's zoom so that a
    /// monitor change and a zoom change are two different questions: the
    /// monitor moves the window to another screen, the zoom does not.
    screen_scale: u32,
    /// How big the picture is drawn, in the user's own scale.
    ///
    /// A hundred is the picture as the screen draws it. The zoom is the
    /// user's: the platform says how big a unit is on this monitor, and
    /// the user says how big it is on this window.
    zoom: rgy_launcher::Zoom,
    /// Where the window sits on its work area, in permille of it: `x`
    /// across the room the window does not take, `y` down the area.
    ///
    /// The host moves it with [`Window::set_anchor`]; the default is the
    /// middle of the area, eighteen per cent down — the place the window
    /// was put before the anchor existed.
    anchor: (u32, u32),
    /// The icon in the notification area, when the shell took it.
    ///
    /// The window is a tool window on purpose — it is not in the taskbar
    /// and not in the alt-tab list — so the icon is the launcher's face
    /// while it waits. The shell can refuse it, and a launcher whose face
    /// was refused still answers the keyboard: the hotkey does not go
    /// through the notification area, and a launcher that refused to start
    /// because a tray was busy would be a worse answer than no icon.
    ///
    /// The refusal is not the end of it: the shell's `TaskbarCreated`
    /// broadcast is answered with a new attempt ([`Window::taskbar_was_made`]),
    /// so a start that beat the taskbar to the screen gets its face when
    /// the taskbar arrives.
    tray: Option<crate::tray::Tray>,
    /// Where the user dragged the window to, by monitor.
    placements: Placements,
    /// The saved place the window is on, when its monitor has one: it
    /// stands in for the anchor until the window is placed again.
    saved: Option<Anchor>,
    /// Who is told that the saved places changed, to store them.
    on_placements: Option<PlacementsListener>,
    /// Whether a press in the field is being dragged.
    ///
    /// The pointer is captured for the length of it, so a drag that
    /// leaves the field still extends the selection — a selection that
    /// stopped at the edge of the field would stop under the user's
    /// hand.
    dragging: bool,
    /// Last left-button press in the field (`time`, `x`, `y`, `count`) for double/triple clicks.
    field_click: Option<(u32, i32, i32, u8)>,
    /// Which tab a drag of the strip started on, while one is running.
    ///
    /// A drag of a tab is not a drag of the field's text: the pointer is
    /// captured for the length of it, and the window answers the tab under
    /// the pointer until the button comes up.
    tab_drag: Option<usize>,
    /// The edge drag of the width that is running, while one is.
    resize_drag: Option<ResizeDrag>,
    /// Whether to sample desktop backdrop pixels before showing the window.
    backdrop_sampling: bool,
}

/// An edge drag of the width, while one is running.
///
/// The numbers are the ones the drag started with — the pointer's place on
/// the screen, the width the window had, and the screen x of the window's
/// right edge — because a drag is measured from where it began and not from
/// where the window is now: a left-edge drag moves the window, and a drag
/// measured from the window's own place would chase itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResizeDrag {
    /// Which edge is being dragged.
    edge: rgy_launcher::layout::ResizeEdge,
    /// Where the pointer was on the screen when the drag started.
    start_x: i32,
    /// How wide the window was when the drag started, in device pixels.
    start_width: i32,
    /// Where the window's right edge was on the screen when the drag
    /// started: the edge a left-edge drag keeps where it is.
    right_edge: i32,
}

impl Window {
    /// Build the window, hidden.
    ///
    /// It is not shown until [`Window::show`]: a window that appears and
    /// disappears at start-up is a window the user did not ask for.
    pub fn new(title: &str) -> Result<Window, String> {
        Self::with_tray(title, |hwnd| {
            crate::tray::Tray::new(hwnd, Text::for_lang(Lang::English))
        })
    }

    /// Build the window, with the tray the caller's answer gives.
    ///
    /// The tray's creation is a free parameter so that a test can hand in
    /// the refusal the shell gives a start that beats the taskbar to the
    /// screen — the platform's answer on such a start, not a state the
    /// test fabricates after the fact — and watch the window recover from
    /// it. The product hands in the real creation ([`Window::new`]).
    fn with_tray(
        title: &str,
        tray_of: impl FnOnce(HWND) -> Result<crate::tray::Tray, String>,
    ) -> Result<Window, String> {
        // The process has to know the monitor's scale before the first
        // window exists: an awareness set after the window is on the
        // screen is not an awareness the window can use.
        //
        // The call can fail because somebody else set the awareness
        // already, and that is not an error to report: the platform's
        // own answer about the monitor is read anyway, and the window is
        // drawn at that scale.
        let awareness = unsafe {
            // The answer is acted upon: a process that does not know the
            // screen's scale has its window virtualized, and a virtualized
            // window is a stretched picture. The older call knows the
            // scale too, and it is the way out on a platform that does
            // not know the newer one.
            if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) != 0 {
                Awareness::PerMonitor
            } else if SetProcessDPIAware() != 0 {
                Awareness::System
            } else {
                Awareness::Unaware
            }
        };
        register_class()?;
        let mut title16: Vec<u16> = title.encode_utf16().collect();
        title16.push(0);

        // The shell's broadcast that the notification area was made
        // again: asked for before the state exists, because the state
        // carries the number and the window procedure reads it there.
        // It is registered whether or not the icon is taken — a start
        // that beats the taskbar to the screen has its icon refused, and
        // this message is how the icon comes back.
        let taskbar_created = unsafe {
            let name: Vec<u16> = "TaskbarCreated\0".encode_utf16().collect();
            RegisterWindowMessageW(name.as_ptr())
        };

        // The state is a heap allocation and the window's user data
        // holds the pointer to it: the window procedure reaches the
        // state there, and the window reaches it through the same
        // pointer.
        let raw: *mut State = Box::into_raw(Box::new(State {
            view: View {
                placeholder: Text::for_lang(Lang::English).placeholder.to_string(),
                ..View::default()
            },
            lang: Lang::English,
            backdrop: false,
            compositor: Compositor::Unknown,
            awareness,
            layer: None,
            field: core::cell::Cell::new(None),
            hiding: false,
            focus_lost: false,
            icons: Icons::new(),
            fonts: Fonts::new(SCALE_PERCENT),
            colours: paint::Colours::WARM,
            // Ninety per cent: the field's own doc says why.
            panel_alpha: 230,
            scale: SCALE_PERCENT,
            pending_char: None,
            tray_error: None,
            tray_click: None,
            tray_show_until: 0,
            capture_lost: false,
            hover_point: None,
            tracking_leave: false,
            resize_edge: None,
            resize_dragging: false,
            taskbar_created,
            taskbar_made: false,
            drag_from: None,
            drag_ended: None,
            reset_asked: false,
            wheel_left: 0,
        }));
        let state = match NonNull::new(raw) {
            Some(state) => state,
            None => {
                // The allocation is ours and nobody else has it.
                // SAFETY: the pointer came from `Box::into_raw` and was
                // never given to anyone else.
                unsafe {
                    drop(Box::from_raw(raw));
                }
                return Err("the window's state could not be allocated".to_string());
            }
        };

        unsafe {
            let hwnd = CreateWindowExW(
                // Not layered: the backdrop is the desktop window
                // manager's, and it draws it in the window's own
                // background — where the window leaves it alone. A
                // layered window would be composited by itself, and the
                // window that the compositor puts on the screen is the
                // one the user is looking at.
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS_NAME.as_ptr(),
                title16.as_ptr(),
                WS_POPUP,
                0,
                0,
                600,
                80,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                GetModuleHandleW(core::ptr::null()),
                state.as_ptr().cast::<c_void>(),
            );
            if hwnd.is_null() {
                // The state was ours and nobody else has it now.
                drop(Box::from_raw(state.as_ptr()));
                let code = GetLastError();
                return Err(format!("the window could not be created ({code})"));
            }
            SetWindowLongPtrW(hwnd, GWL_USERDATA, state.as_ptr() as isize);
            DragAcceptFiles(hwnd, 1);
            let mut w = Window {
                hwnd,
                state,
                width: 600,
                height: 80,
                model: (600, 80),
                scale: SCALE_PERCENT,
                screen_scale: SCALE_PERCENT,
                zoom: rgy_launcher::Zoom::default(),
                anchor: DEFAULT_ANCHOR,
                tray: None,
                placements: Placements::new(),
                saved: None,
                on_placements: None,
                dragging: false,
                field_click: None,
                tab_drag: None,
                resize_drag: None,
                backdrop_sampling: false,
            };
            // The icon goes into the notification area now that the window
            // exists: the shell's record holds the window's own handle, and
            // a record with no window behind it is a record of nothing.
            match tray_of(hwnd) {
                Ok(tray) => w.tray = Some(tray),
                Err(why) => w.state_mut().tray_error = Some(why),
            }
            // The window exists: the platform says what a unit is worth
            // on the monitor it is on, and the picture is drawn at that
            // size.
            let scale = scale_of(GetDpiForWindow(hwnd));
            w.screen_scale = scale;
            w.scale = scale;
            w.state_mut().scale = scale;
            // The fonts are made again: a font is a size in device
            // pixels, and the provisional ones were made for a screen
            // that may not be the one the window is on.
            w.state_mut().fonts = Fonts::new(scale);
            let (width, height) = w.device_size();
            w.width = width;
            w.height = height;
            // And the window itself is sized at that scale: it was made
            // with the model's numbers, and the model does not know the
            // scale.
            w.resize(600, 80);
            // The backdrop says what the painting has to do: with one, the
            // client area is left alone for the blur to show through.
            let backdrop = w.apply_backdrop();
            w.state_mut().backdrop = backdrop;
            if !backdrop {
                // The platform gave the window no backdrop: the window
                // paints its own alpha, and the desktop shows through it.
                w.paint_its_own_alpha();
            }
            w.apply_region();
            // The compositor's answer, asked while the window is still
            // hidden: a window that is up and has no picture is a
            // launcher the user cannot see, and the window is never
            // hidden again once the user has asked for it.
            w.ask_the_compositor();
            Ok(w)
        }
    }

    /// The window, speaking another language.
    ///
    /// The window is built in English — the language the code is written
    /// in — and the product is not: the launcher was made with
    /// Portuguese words on purpose, and the words are in the vocabulary,
    /// one column per language. The window is told which column to read.
    ///
    /// The line the empty field shows changes with it: a window whose
    /// placeholder stayed in the other language would be a window the
    /// user reads in two at once.
    pub fn with_lang(mut self, lang: Lang) -> Window {
        self.state_mut().lang = lang;
        self.state_mut().view.placeholder = Text::for_lang(lang).placeholder.to_string();
        // The icon's tip is a word the user reads too, and the shell is
        // showing the old language's one until it is told otherwise.
        if let Some(tray) = self.tray.as_mut() {
            tray.set_tip(Text::for_lang(lang).tray_tip);
        }
        self
    }

    /// Why the notification area has no icon, when it has none.
    ///
    /// The launcher works without the icon — the hotkey does not go through
    /// the notification area — so the reason is not a failure the user is
    /// shown. It is the answer to "why is there no icon?", which is a
    /// question a reader of the tree can ask and a test can check.
    pub fn tray_error(&self) -> Option<&str> {
        self.state().tray_error.as_deref()
    }

    /// The notification area was made again: the icon goes back.
    ///
    /// With an icon, the shell forgot it when it was made again, and the
    /// record is put back. Without one — the start that beat the taskbar
    /// to the screen and had its icon refused — the creation is tried
    /// again, in the window's own language: the refusal was the moment's,
    /// not the launcher's, and a launcher that never tries again is a
    /// launcher with no face for the whole session. The reason is kept
    /// when the shell refuses again, and cleared when it takes the icon.
    fn taskbar_was_made(&mut self) {
        if let Some(tray) = self.tray.as_ref() {
            let _ = tray.restore();
            return;
        }
        let lang = self.state().lang;
        match crate::tray::Tray::new(self.hwnd, Text::for_lang(lang)) {
            Ok(tray) => {
                self.tray = Some(tray);
                self.state_mut().tray_error = None;
            }
            Err(why) => self.state_mut().tray_error = Some(why),
        }
    }

    /// Make the window composite itself.
    ///
    /// A window that paints its own alpha is composited by itself: the
    /// desktop window manager does not paint behind it, and what the
    /// user sees is the window's own pixels and the alpha they carry.
    ///
    /// The window is still hidden here: the question of a backdrop was
    /// asked while it was, and the answer is what makes the window
    /// layered or not.
    fn paint_its_own_alpha(&mut self) {
        // The layer comes first: a window that composites itself and has
        // no pixels of its own is a window the user cannot see.
        let Some(layer) = Layer::new(self.width, self.height) else {
            return;
        };
        self.state_mut().layer = Some(layer);
        unsafe {
            let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, (style | WS_EX_LAYERED) as isize);
        }
    }

    /// Ask the compositor whether it takes the window's own picture.
    ///
    /// The question is asked with a real picture, while the window is
    /// still hidden: the layer is painted once and handed over, and the
    /// answer is the one the compositor gives.
    ///
    /// When the answer is no, the window gives the layered surface up and
    /// paints itself into its own device context. The translucency is
    /// lost -- the desktop stops showing through the panel -- and the
    /// launcher is still there, which is the trade the window makes: a
    /// window the user can see without its translucency beats a window
    /// the user cannot see with it.
    fn ask_the_compositor(&mut self) {
        let hwnd = self.hwnd;
        let state = self.state_mut();
        let overlay = paint::OverlayState {
            hover_point: state.hover_point,
            resize_edge: state.resize_edge,
            resize_dragging: state.resize_dragging,
        };
        let took = match state.layer.as_mut() {
            Some(layer) => layer.present(
                hwnd,
                &state.view,
                &mut state.icons,
                &state.fonts,
                &state.colours,
                state.panel_alpha,
                state.scale,
                state.lang,
                overlay,
                &state.field,
            ),
            // There is no layer: the window paints itself, and the
            // compositor has nothing to refuse.
            None => true,
        };
        state.compositor = if took {
            Compositor::Accepted
        } else {
            Compositor::Refused
        };
        if took {
            return;
        }
        // The surface goes, and the layered style with it: a window that
        // is layered and has no surface shows nothing at all. The window
        // is hidden here, and a window that has never been shown can be
        // un-layered -- the style is a promise the compositor keeps for
        // the windows that are already on the screen.
        state.layer = None;
        state.backdrop = false;
        unsafe {
            let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, (style & !WS_EX_LAYERED) as isize);
        }
    }

    /// The state, read.
    ///
    /// The pointer is the window's own: it is the one the window put in
    /// its user data, and the allocation lives as long as the window
    /// does.
    fn state(&self) -> &State {
        // SAFETY: the pointer is the one this window put in its own user
        // data, and the allocation is alive for as long as the window is.
        unsafe { &*self.state.as_ptr() }
    }

    /// The state, written.
    fn state_mut(&mut self) -> &mut State {
        // SAFETY: the pointer is the one this window put in its own user
        // data, and the allocation is alive for as long as the window is;
        // `&mut self` says that the caller is the only one who can reach
        // the window, and so the only one who can reach the state.
        unsafe { &mut *self.state.as_ptr() }
    }

    /// Start the clock.
    ///
    /// The window ticks while it is up and stops when it is hidden: a
    /// hidden window that ticks is a process that never sleeps.
    pub fn start_clock(&self) {
        unsafe {
            SetTimer(self.hwnd, TIMER_TICK, TICK_MS, core::ptr::null_mut());
        }
    }

    /// Stop the clock.
    pub fn stop_clock(&self) {
        unsafe {
            KillTimer(self.hwnd, TIMER_TICK);
        }
    }

    /// The window's handle, for the hook to post to.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// How tall the work area is, in the model's own units.
    ///
    /// The host needs it to know how many rows the window can show: the
    /// model sizes the window from the rows, and the rows have to fit
    /// between the top of the work area and the bottom of the screen.
    /// The work area and not the screen, because the taskbar is not room
    /// for rows.
    ///
    /// The answer is in the model's units and not in device pixels: the
    /// rows are counted in them, and a screen that is twice as big in
    /// device pixels is not twice as many rows.
    ///
    /// The answer is the room the window has below its anchor, and not the
    /// whole of the work area: `spot_on` puts the window `anchor.1`
    /// permille down and clips it to what is left. `rows_that_fit` has to
    /// count rows in that same room, or the model asks for rows a clipped
    /// window cannot draw.
    ///
    /// `rows_that_fit` itself clamps to at least one row, so even a work
    /// area with no room left shows a single row.
    pub fn work_area_height(&self) -> u32 {
        let work = self.target_work_area();
        let area_device = if work.bottom > work.top {
            (work.bottom - work.top) as u32
        } else {
            // The platform would not say, and the screen is the answer
            // that is always there.
            unsafe { GetSystemMetrics(SM_CYSCREEN).max(0) as u32 }
        };
        rows_height(area_device, self.scale, self.anchor.1)
    }

    /// What the window draws.
    pub fn view(&self) -> &View {
        &self.state().view
    }

    /// What the window draws, changed.
    pub fn set_view(&mut self, view: View) {
        self.install(view);
    }

    /// Paint in another theme.
    ///
    /// The theme is the whole palette at once, and the alpha goes with
    /// it: the panel's colour is the theme's background, and the alpha
    /// is how much of the desktop shows through that colour — the two
    /// are one fact about the panel and not two. The alpha is clamped,
    /// to a quarter at the bottom and to full opacity at the top: a
    /// panel below a quarter is made of nothing, and a number above 255
    /// is not an alpha a byte can carry.
    ///
    /// The window is repainted at once, in the colours it will wear from
    /// now on: a theme the user cannot see taking effect is a theme the
    /// user thinks did nothing.
    pub fn set_colours(&mut self, theme: Theme, alpha: u32) {
        self.wear(theme, alpha);
        self.repaint();
    }

    /// The view the window draws, in the language the window speaks.
    ///
    /// The placeholder is the word of that language: the host owns the
    /// rows and the query, and a window that showed its placeholder in
    /// another language would be a window the user reads in two
    /// languages at once.
    fn install(&mut self, mut view: View) {
        view.placeholder = Text::for_lang(self.state().lang).placeholder.to_string();
        // The colours ride with the view, and the window wears the ones
        // it is given: a frame that arrives in a new theme is painted in
        // it, and a frame in the same one costs nothing — the comparison
        // is a few words and the repaint it would cause is not.
        self.wear(view.theme, view.alpha);
        // The seat moves with the view too: a panel that moved the
        // window re-places it here, where the size it will be is already
        // the size the control carries.
        if view.anchor != self.anchor {
            // A position changed while the window is up is the user's
            // newest word on where it goes: the dragged place of this
            // monitor gives way to it.
            if self.is_visible() {
                self.forget_placement();
            }
            self.set_anchor(view.anchor.0, view.anchor.1);
        }
        // The zoom is the user's half of the scale: a frame that arrives
        // with another zoom is worn before the picture is drawn at it, and
        // the window is sized again — a bigger picture in the same screen
        // has fewer rows in it.
        let zoom = view.zoom;
        let corners = view.corners;
        self.backdrop_sampling = view.backdrop_sampling;
        let prev_corners = self.state().view.corners;
        self.state_mut().view = view;
        if corners != prev_corners {
            self.apply_corners(corners);
        }
        if zoom != self.zoom {
            self.zoom = zoom;
            self.apply_scale();
        }
    }

    /// Update Win11 DWM corner rounding preference (`DWMWCP_ROUND` vs `DWMWCP_DONOTROUND`).
    fn apply_corners(&self, corners: rgy_launcher::CornerStyle) {
        let pref: i32 = if corners.is_rounded() {
            DWMWCP_ROUND
        } else {
            DWMWCP_DONOTROUND
        };
        unsafe {
            DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&pref as *const i32).cast::<c_void>(),
                core::mem::size_of::<i32>() as u32,
            );
        }
    }

    /// Wear a theme and an opacity, without painting.
    ///
    /// The painting is the caller's: [`Window::set_colours`] is this
    /// wear with a repaint behind it, for the caller that has no frame
    /// on its way.
    fn wear(&mut self, theme: rgy_launcher::theme::Theme, alpha: u32) {
        let colours = paint::Colours::of(&theme);
        let alpha = alpha.clamp(64, 255) as u8;
        let state = self.state_mut();
        if colours != state.colours || alpha != state.panel_alpha {
            state.colours = colours;
            state.panel_alpha = alpha;
        }
    }

    /// Enable or disable pre-show backdrop sampling.
    pub fn set_backdrop_sampling(&mut self, enabled: bool) {
        self.backdrop_sampling = enabled;
    }

    fn deliver_with_backdrop(
        &mut self,
        event: Event,
        on_event: &mut impl FnMut(Event) -> Control,
    ) -> Control {
        if self.backdrop_sampling
            && !self.is_visible()
            && matches!(event, Event::Toggle | Event::Show | Event::Settings)
        {
            let pixels = self.sample_backdrop();
            let _ = on_event(Event::Backdrop(pixels));
        }
        on_event(event)
    }

    /// Sample the desktop pixels immediately behind the launcher bar as a 16x8 RGB grid.
    ///
    /// Called right before `show()` while the window is still hidden so `GetDC(null)`
    /// reads the underlying wallpaper or application window rather than our own surface.
    /// When the window is already visible (such as an explicit `>adapt` command), samples
    /// the adjacent desktop strip right above the bar to avoid hiding or stealing focus.
    pub fn sample_backdrop(&mut self) -> Vec<rgy_launcher::Rgb> {
        const GRID_W: i32 = 16;
        const GRID_H: i32 = 8;
        let visible = self.is_visible();
        if !visible {
            self.place();
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut rect) } == 0 {
            return Vec::new();
        }
        let rw = (rect.right - rect.left).max(1);
        let rh = (rect.bottom - rect.top).max(1);
        let (src_x, src_y, src_h) = if !visible {
            (rect.left, rect.top, rh)
        } else {
            let strip = rh.min(48);
            if rect.top >= strip {
                (rect.left, rect.top - strip, strip)
            } else {
                (rect.left, rect.bottom, strip)
            }
        };
        let screen_dc = unsafe { GetDC(core::ptr::null_mut()) };
        if screen_dc.is_null() {
            return Vec::new();
        }
        let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
        if mem_dc.is_null() {
            unsafe { ReleaseDC(core::ptr::null_mut(), screen_dc) };
            return Vec::new();
        }
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: core::mem::size_of::<BitmapInfoHeader>() as u32,
                width: GRID_W,
                height: -GRID_H, // top-down DIB
                planes: 1,
                bits: 32,
                compression: 0,
                image_size: 0,
                x_pixels_per_meter: 0,
                y_pixels_per_meter: 0,
                colors_used: 0,
                colors_important: 0,
            },
            colors: [0],
        };
        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let bmp =
            unsafe { CreateDIBSection(screen_dc, &info, 0, &mut bits, core::ptr::null_mut(), 0) };
        if bmp.is_null() || bits.is_null() {
            if !bmp.is_null() {
                unsafe { DeleteObject(bmp) };
            }
            unsafe {
                DeleteDC(mem_dc);
                ReleaseDC(core::ptr::null_mut(), screen_dc);
            }
            return Vec::new();
        }
        let old = unsafe { SelectObject(mem_dc, bmp) };
        let ok = unsafe {
            SetStretchBltMode(mem_dc, COLORONCOLOR);
            StretchBlt(
                mem_dc, 0, 0, GRID_W, GRID_H, screen_dc, src_x, src_y, rw, src_h, SRCCOPY,
            ) != 0
        };
        let out = if ok {
            let len = (GRID_W * GRID_H) as usize;
            // SAFETY: top-down 32bpp DIB has exactly `GRID_W * GRID_H` u32 BGRA pixels.
            let pixels = unsafe { core::slice::from_raw_parts(bits.cast::<u32>(), len) };
            pixels
                .iter()
                .map(|&px| rgy_launcher::Rgb {
                    r: ((px >> 16) & 0xff) as u8,
                    g: ((px >> 8) & 0xff) as u8,
                    b: (px & 0xff) as u8,
                })
                .collect()
        } else {
            Vec::new()
        };
        unsafe {
            SelectObject(mem_dc, old);
            DeleteObject(bmp);
            DeleteDC(mem_dc);
            ReleaseDC(core::ptr::null_mut(), screen_dc);
        }
        out
    }

    /// Show the window, over everything, without raising what is under it.
    ///
    /// The window is shown with `SW_SHOWNOACTIVATE` so the window
    /// underneath is not raised or restored — the desktop the user was
    /// looking at is still there, untouched — and the keyboard is taken
    /// afterwards, because a search box that cannot be typed into is not a
    /// search box.
    pub fn show(&mut self) {
        // A window that is up is not hiding: the goodbye it says when it
        // goes away belongs to this showing, not to the next one. And a
        // window that is up is not leaving either.
        self.state_mut().hiding = false;
        self.state_mut().focus_lost = false;
        unsafe {
            self.place();
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            take_the_keyboard(self.hwnd);
            // The window is invalidated before it is updated: a window
            // that composites itself has no backing store for the
            // system to mark as dirty, and a window that is never
            // painted is a window the user cannot see.
            InvalidateRect(self.hwnd, core::ptr::null_mut(), 0);
            UpdateWindow(self.hwnd);
            self.start_clock();
        }
    }

    /// Hide the window. The process stays.
    pub fn hide(&mut self) {
        // The window is the one that is going away, and it says so.
        self.state_mut().hiding = true;
        // A half character is not a character, and it does not survive
        // the session that typed it.
        self.state_mut().pending_char = None;
        // And it is not the user who left: the window is going, so the
        // answer to "the user left" is stale.
        self.state_mut().focus_lost = false;
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
        self.stop_clock();
    }

    /// Whether the window is on the screen.
    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) != 0 }
    }

    /// What the compositor said about the window's own picture.
    ///
    /// The answer is what tells the launcher that the screen is the one
    /// that is not cooperating: a window that is up and has no picture is
    /// a launcher the user cannot see, and a launcher that says nothing
    /// about it looks broken.
    pub fn compositor(&self) -> Compositor {
        self.state().compositor
    }

    /// What the process knows about the screen's scale.
    ///
    /// The answer is what tells the launcher that the picture it draws
    /// is going to be stretched: a window on a screen whose scale the
    /// process does not know is a window the platform draws at the
    /// system's scale and then stretches.
    pub fn awareness(&self) -> Awareness {
        self.state().awareness
    }

    /// Whether the window is on the screen.
    ///
    /// The three answers the platform gives: the window is visible, the
    /// compositor is not hiding it, and the bounds the compositor draws
    /// are the bounds the window has. A window that fails any of them is
    /// a window the user cannot see, and a launcher that is up and
    /// invisible looks broken -- so the launcher asks.
    ///
    /// This is the honest measurement on a host whose screen capture does
    /// not carry the windows that are put on top of it: a picture of the
    /// screen cannot answer this, and the platform can.
    pub fn is_on_the_screen(&self) -> bool {
        unsafe {
            if IsWindowVisible(self.hwnd) == 0 {
                return false;
            }
            // The compositor is not hiding it.
            let mut cloaked: i32 = 0;
            let asked = DwmGetWindowAttribute(
                self.hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut i32).cast::<core::ffi::c_void>(),
                core::mem::size_of::<i32>() as u32,
            );
            if asked != 0 || cloaked != 0 {
                return false;
            }
            // And it is where it says it is.
            let mut drawn = RECT::default();
            let asked = DwmGetWindowAttribute(
                self.hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut drawn as *mut RECT).cast::<core::ffi::c_void>(),
                core::mem::size_of::<RECT>() as u32,
            );
            if asked != 0 {
                return false;
            }
            let mut own = RECT::default();
            GetWindowRect(self.hwnd, &mut own);
            (drawn.left, drawn.top, drawn.right, drawn.bottom)
                == (own.left, own.top, own.right, own.bottom)
        }
    }

    /// Repaint the window.
    pub fn repaint(&self) {
        unsafe {
            InvalidateRect(self.hwnd, core::ptr::null_mut(), 0);
            UpdateWindow(self.hwnd);
        }
    }

    /// Ask for the window to show itself, from another thread.
    ///
    /// The hotkey's hook runs on the thread that installed it, so this is
    /// rarely a cross-thread call — but the hook must not touch the window
    /// directly, so it posts and lets the message loop do the work.
    pub fn post_toggle(&self) {
        unsafe {
            PostMessageW(self.hwnd, WM_TOGGLE, 0, 0);
        }
    }

    /// Take the places the user dragged the window to, by monitor.
    ///
    /// They are used from the next showing.
    pub fn set_placements(&mut self, placements: Placements) {
        self.placements = placements;
    }

    /// Say who stores the saved places when they change.
    ///
    /// The call is made on the window's thread, once for a finished drag or
    /// a reset: whoever takes it must not block there.
    pub fn on_placements_changed(&mut self, tell: impl FnMut(&Placements) + 'static) {
        self.on_placements = Some(Box::new(tell));
    }

    fn placements_changed(&mut self) {
        if let Some(tell) = self.on_placements.as_mut() {
            tell(&self.placements);
        }
    }

    /// The saved place of a monitor.
    fn saved_on(&self, monitor: HMONITOR) -> Option<Anchor> {
        // With nothing saved the platform is not asked which monitor it is.
        if self.placements.is_empty() {
            return None;
        }
        let key = placement::monitor_key(monitor)?;
        self.placements.get(&key).copied()
    }

    /// Drop the saved place of the monitor the window is on.
    fn forget_placement(&mut self) {
        self.saved = None;
        if let Some(key) = placement::monitor_key(self.target_monitor())
            && self.placements.remove(&key).is_some()
        {
            self.placements_changed();
        }
    }

    /// The move loop ended: keep where the window was dropped.
    ///
    /// `from` is where it started. A loop that moved nothing — a click on
    /// the grip, or a move cancelled with Escape — saves nothing.
    fn finish_drag(&mut self, from: RECT) {
        let mut at = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut at) } == 0
            || (at.left, at.top) == (from.left, from.top)
        {
            return;
        }
        let monitor = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        let work = work_area_of(monitor);
        // A saved place before the scale is followed: the resize that
        // brings must not cut the window to the room below the configured
        // anchor.
        let size = self.device_size();
        self.saved = Some(placement::anchor_of(work, (at.left, at.top), size));
        self.follow_the_monitor();
        if unsafe { GetWindowRect(self.hwnd, &mut at) } == 0 {
            return;
        }
        let anchor = placement::anchor_of(work, (at.left, at.top), self.device_size());
        self.saved = Some(anchor);
        self.settle();
        // A monitor the platform will not name keeps the place only until
        // the window is next placed.
        if let Some(key) = placement::monitor_key(monitor) {
            self.placements.insert(key, anchor);
            self.placements_changed();
        }
        self.repaint();
    }

    /// Answer what the grip was asked, here in the pump where the move loop
    /// and the window procedure have both returned.
    fn answer_the_grip(&mut self) {
        if let Some(from) = self.state_mut().drag_ended.take() {
            self.finish_drag(from);
        }
        if core::mem::take(&mut self.state_mut().reset_asked) {
            self.forget_placement();
            self.place();
            self.repaint();
        }
    }

    /// Where a window of this size goes on the work area: its monitor's
    /// saved place, or the configured anchor.
    fn spot_for(&self, work: RECT, width: i32, height: i32) -> Bounds {
        match self.saved {
            Some(anchor) => placement::restore(work, width, height, anchor),
            None => {
                let spot = spot_on(work, width, height, self.anchor);
                Bounds {
                    x: spot.x,
                    y: spot.y,
                    width: spot.width,
                    height: spot.height,
                }
            }
        }
    }

    /// Put the window where the user is looking.
    ///
    /// The monitor the cursor is on is the monitor the user is looking
    /// at, and the window sits on that monitor's work area at the place
    /// saved for it, or at the anchor's place in it.
    fn place(&mut self) {
        self.saved = self.saved_on(self.target_monitor());
        self.settle();
        // The window was made on the monitor the process started on and
        // moved to the monitor the user is looking at: a monitor has a
        // scale of its own, and the picture has to be drawn at it — and
        // placed again at the size that gives it.
        if self.follow_the_monitor() {
            self.settle();
        }
    }

    /// Move and size the window to its spot.
    fn settle(&mut self) {
        let (width, height) = self.device_size();
        let spot = self.spot_for(self.target_work_area(), width, height);
        // The spot may have cut the window, and the region is the
        // window's shape: it has to follow. The layer is the panel's own
        // bitmap, and a panel of another size is a panel of another
        // bitmap.
        self.width = spot.width;
        self.height = spot.height;
        self.apply_region();
        let (width, height) = (self.width, self.height);
        if let Some(layer) = self.state_mut().layer.as_mut() {
            layer.resize(width, height);
        }
        unsafe {
            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                spot.x,
                spot.y,
                self.width,
                self.height,
                SWP_NOACTIVATE,
            );
        }
    }

    /// Put the window at another place on its work area.
    ///
    /// The numbers are permille of the area, `x` across and `y` down,
    /// and both are clamped to the area: an anchor outside it is an
    /// anchor the window cannot honour without leaving the screen. The
    /// window is placed again at once, so the move happens where the
    /// caller made it and not at the next showing.
    pub fn set_anchor(&mut self, x: u32, y: u32) {
        self.anchor = (x.clamp(0, 1000), y.clamp(0, 1000));
        self.place();
    }

    /// Take the scale of the monitor the window is on.
    ///
    /// The window moves between monitors, and a monitor with another
    /// scale gives the window another scale: the fonts are made again —
    /// a font is a size in device pixels, and the size of the old
    /// monitor's is not the size of this one's — and the window is
    /// sized again at the new scale.
    ///
    /// True when the scale changed.
    fn follow_the_monitor(&mut self) -> bool {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi == 0 {
            // The platform would not say: the scale stays the one the
            // window was made with.
            return false;
        }
        let scale = scale_of(dpi);
        if scale == self.screen_scale {
            return false;
        }
        self.screen_scale = scale;
        self.apply_scale();
        true
    }

    /// Draw the picture at the scale the screen and the user make together.
    ///
    /// The two are one number: how big a model unit is on the glass. The
    /// fonts are made again — a font is a size in device pixels, and the
    /// size that was right for the old scale is not the size that is
    /// right for this one — and the window is sized again, because a
    /// window that is bigger inside the same screen has fewer rows in it.
    fn apply_scale(&mut self) {
        let scale = self.zoom.compose(self.screen_scale);
        self.scale = scale;
        self.state_mut().scale = scale;
        self.state_mut().fonts = Fonts::new(scale);
        // And the window is sized again, at the new scale.
        let (width, height) = self.model;
        self.resize(width, height);
    }

    /// The work area the window lives in: its target monitor's.
    fn target_work_area(&self) -> RECT {
        work_area_of(self.target_monitor())
    }

    /// The monitor the window lives on.
    ///
    /// While the window is hidden it is the monitor the
    /// cursor is on: the launcher opens where the user is looking, and
    /// the user is where the pointer is. Once the window is up it is the
    /// monitor the window is on, because a window that moved to another
    /// screen while the user is typing in it would be a window the user
    /// cannot reach.
    fn target_monitor(&self) -> HMONITOR {
        if self.is_visible() {
            unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) }
        } else {
            cursor_monitor()
        }
    }

    /// Resize the window to fit what it has to show.
    ///
    /// The numbers are the model's own — the units of a 96-DPI screen —
    /// and the window is in device pixels: the window multiplies them by
    /// its scale, and the picture is drawn at that size.
    pub fn resize(&mut self, width: i32, height: i32) {
        self.model = (width, height);
        let (width, height) = self.device_size();
        // The window is never taller than the room the work area has: the
        // model sizes it from the rows, and the rows have to fit between
        // the top of the area and the bottom of the screen.
        let spot = self.spot_for(self.target_work_area(), width, height);
        if spot.width == self.width && spot.height == self.height {
            return;
        }
        self.width = spot.width;
        self.height = spot.height;
        self.apply_region();
        // The layer is the panel's own bitmap: a panel of another size
        // is a panel of another bitmap.
        let (width, height) = (self.width, self.height);
        if let Some(layer) = self.state_mut().layer.as_mut() {
            layer.resize(width, height);
        }
        unsafe {
            // The window stays where it is: it opened on the monitor the
            // user was looking at, and a window that moved to another
            // screen while the user is typing in it would be a window the
            // user cannot reach.
            //
            // It does not stay where it is when that would take it off
            // the work area: the window's own contract is that it never
            // falls outside it, and a window wider than the room on its
            // right has to grow to the left — which is what the anchor
            // at the far end promised. The position is the one the
            // window is already at, clamped into the area, so the common
            // case does not move the window at all.
            let work = self.target_work_area();
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let known = GetWindowRect(self.hwnd, &mut rect) != 0;
            let (x, y, flags) = if known {
                // A left-edge drag keeps the **right** edge where it was: the
                // window is as wide as the drag says and its left edge follows
                // the pointer. The clamp into the work area still applies — a
                // window outside it is a window the user cannot reach — and a
                // clamp that bites moves the right edge, which is the one
                // thing this rule cannot do.
                let dragged = self
                    .resize_drag
                    .filter(|drag| drag.edge == rgy_launcher::layout::ResizeEdge::Left)
                    .map(|drag| drag.right_edge - width);
                let x = dragged
                    .unwrap_or(rect.left)
                    .clamp(work.left, (work.right - width).max(work.left));
                let y = rect
                    .top
                    .clamp(work.top, (work.bottom - height).max(work.top));
                if x == rect.left && y == rect.top {
                    // The window is not moved at all when it is already
                    // where it has to be: a window that moves under the
                    // cursor while the user is typing in it is a window
                    // the user cannot reach.
                    (0, 0, SWP_NOMOVE | SWP_NOACTIVATE)
                } else {
                    (x, y, SWP_NOACTIVATE)
                }
            } else {
                // The platform would not say where the window is: the
                // anchor says where it goes.
                (spot.x, spot.y, SWP_NOACTIVATE)
            };
            SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, width, height, flags);
        }
    }

    /// The window's size in device pixels, at this screen's scale.
    ///
    /// The model's size is in the units of a 96-DPI screen and the
    /// window is in device pixels, and the scale is what tells the two
    /// apart.
    fn device_size(&self) -> (i32, i32) {
        (
            device_pixels(self.model.0.unsigned_abs(), self.scale) as i32,
            device_pixels(self.model.1.unsigned_abs(), self.scale) as i32,
        )
    }

    /// The acrylic backdrop, when the platform has one.
    ///
    /// Win11's host backdrop is the blur behind the window, and the
    /// accent's gradient colour is the tint over it: 60% black, which is
    /// what "almost black, slightly transparent" is made of. On a platform
    /// without it the window paints its own near-black — translucent, so
    /// the desktop shows through — and the only difference the user sees
    /// is that nothing moves behind it.
    ///
    /// The tint is asked for anyway: it costs nothing, and a platform
    /// that honours it is the platform the window was written for. It was
    /// measured on this one and it is ignored — the material comes back
    /// untinted — which is one of the reasons the window does not lean
    /// on it.
    ///
    /// The answer is whether the backdrop is really there, and the accent
    /// cannot answer it: the call is undocumented, the platform is free to
    /// accept it and still have no blur to give — and on the platform that
    /// took the accent away the window is swallowed whole, not blurred.
    /// The desktop window manager's own answer is about the documented
    /// backdrop, which is a different one, so it cannot confirm the
    /// accent either. What it can say is that there is no backdrop here.
    ///
    /// So the window believes the platform only when the platform says
    /// there is something, and otherwise takes the accent back and paints
    /// its own near-black. A window that believes in a blur that is not
    /// there is a window that paints nothing at all and shows whatever the
    /// screen held before — and a window that the user cannot see is not a
    /// launcher.
    fn apply_backdrop(&self) -> bool {
        unsafe {
            // The rounded corners, when the platform rounds them itself.
            let pref: i32 = DWMWCP_ROUND;
            DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&pref as *const i32).cast::<c_void>(),
                core::mem::size_of::<i32>() as u32,
            );

            let user32 = GetModuleHandleW(wide("user32.dll").as_ptr());
            if user32.is_null() {
                return false;
            }
            // The frame is extended into the client area **before** the
            // accent is asked for: the accent is painted into the frame,
            // and a window whose frame stops at the client area's edge
            // has nowhere to paint it. The window then paints nothing
            // over its own background — that is what "letting the blur
            // through" means — and a window with a backdrop that never
            // arrived shows the screen it was opened on.
            let margins = MARGINS {
                cx_left_width: -1,
                cy_top_height: -1,
                cx_right_width: -1,
                cy_bottom_height: -1,
            };
            DwmExtendFrameIntoClientArea(self.hwnd, &margins);
            let name = b"SetWindowCompositionAttribute\0";
            let addr = GetProcAddress(user32, name.as_ptr());
            if addr.is_null() {
                return false;
            }
            let set: SetWindowCompositionAttributeFn =
                core::mem::transmute::<*mut c_void, SetWindowCompositionAttributeFn>(addr);
            // 0x99000000 is ABGR: 60% alpha, black. The tint over the blur.
            // The host backdrop is the Win11 one; the blur behind is the
            // Win10 one. The tint is 60% black either way, which is what
            // "almost black, slightly transparent" is made of.
            //
            // Both are tried, and the one that is accepted is the one
            // the platform has — the answer is not a policy, it is what
            // the platform says it can do.
            for state in [ACCENT_ENABLE_HOSTBACKDROP, ACCENT_ENABLE_BLURBEHIND] {
                let mut accent = AccentPolicy {
                    accent_state: state,
                    accent_flags: ACCENT_FLAG_DRAW_ALL_BORDERS,
                    gradient_color: 0x9900_0000,
                    animation_id: 0,
                };
                let mut data = WindowCompositionAttributeData {
                    attribute: WCA_ACCENT_POLICY,
                    data: (&mut accent as *mut AccentPolicy).cast::<c_void>(),
                    size_of_data: core::mem::size_of::<AccentPolicy>(),
                };
                if set(self.hwnd, &mut data) != 0 {
                    // The accent was accepted. That is not the same thing
                    // as a blur: the manager is asked what it gave.
                    if self.has_backdrop() {
                        return true;
                    }
                    // Accepted and nothing behind it: the other state is
                    // tried as well, because a platform may have the one
                    // and not the other — and the one it has is the one
                    // that counts.
                    continue;
                }
            }
            // The accent was accepted and there is no backdrop behind it.
            // The window takes both back: an accent with nothing to show
            // is a window whose own painting the manager throws away, and
            // the screen it was opened on takes its place.
            self.take_back_backdrop(set);
            false
        }
    }

    /// Take back what the attempt at a backdrop did.
    ///
    /// The accent off and the frame where it was. The frame covers the
    /// client area while the backdrop is there; without a backdrop the
    /// frame is a frame over a window that cannot paint.
    fn take_back_backdrop(&self, set: SetWindowCompositionAttributeFn) {
        unsafe {
            let margins = MARGINS {
                cx_left_width: 0,
                cy_top_height: 0,
                cx_right_width: 0,
                cy_bottom_height: 0,
            };
            DwmExtendFrameIntoClientArea(self.hwnd, &margins);
            let mut accent = AccentPolicy {
                accent_state: ACCENT_ENABLE_NONE,
                accent_flags: 0,
                gradient_color: 0,
                animation_id: 0,
            };
            let mut data = WindowCompositionAttributeData {
                attribute: WCA_ACCENT_POLICY,
                data: (&mut accent as *mut AccentPolicy).cast::<c_void>(),
                size_of_data: core::mem::size_of::<AccentPolicy>(),
            };
            set(self.hwnd, &mut data);
        }
    }

    /// Whether the desktop window manager really gave this window a
    /// backdrop to show.
    ///
    /// The question has an answer only on the platforms that have
    /// backdrops at all; everywhere else it is refused, and a refused
    /// question is a "no".
    fn has_backdrop(&self) -> bool {
        unsafe {
            let mut kind: i32 = DWMSBT_AUTO;
            let asked = DwmGetWindowAttribute(
                self.hwnd,
                DWMWA_SYSTEM_BACKDROP_TYPE,
                (&mut kind as *mut i32).cast::<c_void>(),
                core::mem::size_of::<i32>() as u32,
            );
            if asked != 0 {
                // The platform does not answer: it has no backdrops.
                return false;
            }
            backdrop_is_there(kind)
        }
    }

    /// The rounded corners.
    ///
    /// A region, and not the corner preference: the preference rounds the
    /// window's *frame*, and the backdrop the accent painted is square
    /// behind it. A region clips both, so the blur follows the corner.
    fn apply_region(&self) {
        let radius = Layout::default().scaled(self.scale).radius as i32;
        unsafe {
            let region = CreateRoundRectRgn(
                0,
                0,
                self.width + 1,
                self.height + 1,
                radius * 2,
                radius * 2,
            );
            if !region.is_null() {
                // The rule is the opposite of the usual GDI one: when the
                // call succeeds the system takes the region and it must
                // not be deleted, and when the call fails the region is
                // still ours and has to be given back.
                //
                // The answer is the *previous* region, so a first call
                // that succeeds answers zero as well — there was no
                // previous region. The last error is what tells the two
                // apart, and it is cleared before the call so that what
                // is read after it is this call's and not an older one.
                //
                // A resize makes a new region, and the old one is
                // already gone: the system took it.
                SetLastError(ERROR_SUCCESS);
                let previous = SetWindowRgn(self.hwnd, region, 1);
                if previous == 0 && GetLastError() != ERROR_SUCCESS {
                    // The call failed: the region is still ours.
                    DeleteObject(region);
                }
            }
        }
    }

    /// Run the message loop, until the window is closed.
    ///
    /// The events go to the host, and the host answers with what the
    /// window should do about them. The loop is the only place the window's
    /// thread lives, so it is also the only place the host's work happens:
    /// the answer to a keystroke is a query, and the query is the host's.
    ///
    /// The host answers with a [`Control`], and the window does it. The
    /// window is not lent to the host — the host is called *by* the
    /// window — so this is the only way the host can say "show yourself"
    /// without the two of them borrowing each other.
    pub fn pump(&mut self, mut on_event: impl FnMut(Event) -> Control) -> Result<(), String> {
        let mut msg = MSG {
            hwnd: core::ptr::null_mut(),
            message: 0,
            wParam: 0,
            lParam: 0,
            time: 0,
            pt: POINT { x: 0, y: 0 },
        };
        loop {
            unsafe {
                let got = GetMessageW(&mut msg, core::ptr::null_mut(), 0, 0);
                if got < 0 {
                    // The loop itself failed. The window is broken, and a
                    // launcher that leaves with the code of a clean run
                    // says nothing about it.
                    let code = GetLastError();
                    return Err(format!("the message loop failed ({code})"));
                }
                if got == 0 {
                    break;
                }
                let control = self.dispatch(&msg, &mut on_event);
                if !self.apply(control) {
                    break;
                }
                // The grip: a finished drag is saved before anything can
                // hide the window.
                self.answer_the_grip();
                // Capture stolen mid-resize (`WM_CAPTURECHANGED` / `WM_CANCELMODE`):
                // cleanly terminate any active edge drag and persist its final size.
                if core::mem::take(&mut self.state_mut().capture_lost) {
                    if let Some(drag) = self.resize_drag.take() {
                        let across = (drag.edge == rgy_launcher::layout::ResizeEdge::Left)
                            .then(|| self.current_across())
                            .flatten();
                        {
                            let st = self.state_mut();
                            st.resize_dragging = false;
                            st.resize_edge = None;
                        }
                        let control = on_event(Event::Mouse(Mouse::ResizeEnd { across }));
                        if !self.apply(control) {
                            break;
                        }
                    }
                    self.tab_drag = None;
                    self.dragging = false;
                }
                // The notification area is processed BEFORE `focus_lost`: a click
                // or double-click on the tray icon takes focus to the taskbar for
                // a moment, and clicking the systray must NEVER close the bar.
                if let Some(mouse) = self.state_mut().tray_click.take() {
                    let control = self.tray_clicked(mouse, &mut on_event);
                    if !self.apply(control) {
                        break;
                    }
                }
                // The user went somewhere else: the window gets out of the
                // way, except during the brief grace window right after a
                // systray activation (so a double-click on the tray icon never
                // closes the newly shown bar).
                if self.state().focus_lost {
                    let now = GetTickCount64();
                    if now < self.state().tray_show_until {
                        self.state_mut().focus_lost = false;
                    } else if !self.get_out_of_the_way(&mut on_event) {
                        break;
                    }
                }
                // The notification area was made again: the shell sends
                // the broadcast to the procedure, and the answer is given
                // here — the tray is the window's to make or put back,
                // and the procedure cannot reach it.
                if core::mem::take(&mut self.state_mut().taskbar_made) {
                    self.taskbar_was_made();
                }
            }
        }
        Ok(())
    }

    /// Do what the control says. False when the window is done.
    fn apply(&mut self, control: Control) -> bool {
        match control {
            Control::None => true,
            Control::Show(view, width, height) => {
                self.install(view);
                self.resize(width, height);
                self.show();
                true
            }
            Control::Hide => {
                self.hide();
                true
            }
            Control::Paint(view, width, height) => {
                // A frame that is the one on the screen is not painted
                // again, and a frame nobody can see is not painted at
                // all. Measured on 2026-11-04, with the daemon away: the
                // window repainted sixteen times a second on a clock
                // that had no news, for 4.3% of a core, and every answer
                // was painted twice. The picture is the view and the
                // size, and the platform needs a repaint for neither of
                // them changing.
                let same_frame = self.state().view == view && self.model == (width, height);
                self.install(view);
                self.resize(width, height);
                if !same_frame && self.is_visible() {
                    self.repaint();
                }
                true
            }
            Control::Quit => false,
        }
    }

    /// Answer the focus the user took away: the window gets out of the
    /// way, and the answer is given here, where the host is not inside a
    /// platform call.
    ///
    /// Only a window that is on the screen has somewhere to go. The
    /// notification area's own menu puts the window's thread in front of
    /// the user and then drops it — `SetForegroundWindow` before the menu
    /// opens, the deactivation after it closes — and the deactivation
    /// reaches a window that is not on the screen. Answering it would
    /// bring the launcher back up: the user walked away from a menu, and
    /// the launcher opened itself.
    ///
    /// False when the window is done.
    fn get_out_of_the_way(&mut self, on_event: &mut dyn FnMut(Event) -> Control) -> bool {
        self.state_mut().focus_lost = false;
        if !self.is_visible() {
            return true;
        }
        let control = on_event(Event::Toggle);
        self.apply(control)
    }

    /// Turn one message into one control.
    ///
    /// A message the window handles itself — the paint, the resize — is
    /// given to the default procedure as well, and a message it does not
    /// handle at all goes straight there. The keys are the exception: a
    /// key the host did not want is translated and dispatched, because
    /// that is what turns a key press into the character it types.
    fn dispatch(&mut self, msg: &MSG, on_event: &mut impl FnMut(Event) -> Control) -> Control {
        unsafe {
            if msg.message == WM_TOGGLE {
                return self.deliver_with_backdrop(Event::Toggle, on_event);
            }
            // The second launcher's own message: the user started the
            // launcher again, and a launcher that is there is a launcher
            // to show.
            if msg.message == WM_SHOW {
                return self.deliver_with_backdrop(Event::Show, on_event);
            }
            // The worker's own message: the answer is in the channel, and
            // the loop is awake to look at it.
            if msg.message == WM_WAKE {
                return on_event(Event::Wake);
            }
            // A registered combo: the platform posts this message when
            // the keys were pressed anywhere on the machine, and a
            // posted message comes out of the queue — the pump is where
            // the answer is given, like the hook's own message above.
            if msg.message == WM_HOTKEY {
                return self.deliver_with_backdrop(Event::Toggle, on_event);
            }
            // The notification area's clicks are NOT answered here: the
            // shell sends them to the window's procedure, and a message
            // that is sent never comes out of the queue. The procedure
            // keeps them and the pump answers them.
            // The shell was made again — it forgot every icon it was given,
            // and the launcher's face goes back into the notification area.
            // Without this the icon is there until the next restart of the
            // explorer, and the launcher that has no face is the launcher
            // the user cannot find.
            if msg.message == WM_DROPFILES {
                let hdrop = msg.wParam as HDROP;
                let len = DragQueryFileW(hdrop, 0, core::ptr::null_mut(), 0);
                let dropped = if len > 0 {
                    let mut buf = alloc::vec![0u16; len as usize + 1];
                    let copied = DragQueryFileW(hdrop, 0, buf.as_mut_ptr(), buf.len() as UINT);
                    (copied > 0).then(|| String::from_utf16_lossy(&buf[..copied as usize]))
                } else {
                    None
                };
                DragFinish(hdrop);
                if let Some(path) = dropped {
                    return on_event(Event::DropPath(path));
                }
                return Control::None;
            }
            if (msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN)
                && let Some(key) = translate_key(msg, control_down(), shift_down(), alt_down())
            {
                return on_event(Event::Key(key));
            }
            if msg.message == WM_CHAR {
                // The platform sends a character outside the Basic
                // Multilingual Plane in two messages: the high
                // surrogate and then the low one. The window keeps the
                // first half until the second one arrives.
                let pending = self.state_mut().pending_char;
                let (key, pending) = translate_char(msg.wParam as u16, pending);
                self.state_mut().pending_char = pending;
                if let Some(key) = key {
                    return on_event(Event::Key(key));
                }
            }
            // The pointer: a press, a double click and the wheel are
            // posted messages, so the pump answers them where the host is
            // not inside a platform call. The place is converted to the
            // model's units with the scale the window is drawn at.
            if let Some(mouse) = self.mouse_event(msg) {
                return on_event(Event::Mouse(mouse));
            }
            if msg.message == WM_SIZE {
                return on_event(Event::Resize);
            }
            if msg.message == WM_TIMER {
                return on_event(Event::Tick);
            }
            if msg.message == WM_CLOSE {
                return on_event(Event::Quit);
            }
            TranslateMessage(msg);
            DispatchMessageW(msg);
        }
        Control::None
    }

    /// The mouse's event for a posted message of the pointer, if it is one.
    ///
    /// A right-button press is the context menu, and only over the field:
    /// anywhere else it opens nothing, selects nothing and starts no drag,
    /// and a drag that is already running owns the pointer until its own
    /// button comes up.
    ///
    /// Then the strip of tabs: it sits above the field, and a press on a
    /// tab is a press on a tab and must not start a drag of the text under
    /// it. A press with Control and Alt down on a tab starts a **drag of
    /// the tab** instead: it selects nothing and answers nothing until the
    /// pointer moves over another tab, and the button coming up ends it.
    ///
    /// Then the field: its text is drawn, so a press in it is a place in
    /// the query and not a row, and only the last paint knows where the
    /// characters are. A press starts a drag, a move while the button is
    /// down extends it, and the button going up gives the pointer back to
    /// the system.
    /// The edge drag's answer to one message of the pointer, while one may
    /// be running.
    ///
    /// The decision is [`edge_state`]'s and the platform's part is here: the
    /// pointer is captured for the length of a drag, the cursor is the
    /// resize one while it runs, and the numbers the drag is measured from
    /// are read from the system — the pointer on the screen, the width the
    /// window has and the screen x of its right edge.
    /// Compute the window's current horizontal anchor permille (`0..=1000`) on
    /// its monitor work area (used when a left-edge drag shifts `rect.left`).
    fn current_across(&self) -> Option<u32> {
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut rect) } == 0 {
            return None;
        }
        let work = self.target_work_area();
        let size = (rect.right - rect.left, rect.bottom - rect.top);
        let anchor = placement::anchor_of(work, (rect.left, rect.top), size);
        Some(anchor.x)
    }

    fn edge_event(&mut self, msg: &MSG) -> Edge {
        let message = msg.message;
        let scale = self.state().scale;
        let x = (msg.lParam & 0xffff) as u16 as i16 as i32;
        let under = if message == WM_LBUTTONDOWN {
            paint::resize_edge_at(&self.state().view, scale, x)
        } else {
            None
        };
        let was_left = self
            .resize_drag
            .is_some_and(|drag| drag.edge == rgy_launcher::layout::ResizeEdge::Left);
        let start_bar_width = device_pixels(self.state().view.width, scale) as i32;
        let mut at = POINT { x: 0, y: 0 };
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe {
            GetCursorPos(&mut at);
            GetWindowRect(self.hwnd, &mut rect);
        }
        let answer = edge_state(
            &mut self.resize_drag,
            message,
            ctrl_alt_down(),
            under,
            at.x,
            start_bar_width,
            rect.right,
            scale,
            msg.wParam & MK_LBUTTON != 0,
        );
        match answer {
            Edge::Own if message == WM_LBUTTONDOWN => {
                unsafe { SetCapture(self.hwnd) };
                unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_SIZEWE)) };
                let edge = self.resize_drag.map(|d| d.edge);
                {
                    let st = self.state_mut();
                    st.resize_dragging = true;
                    st.resize_edge = edge;
                }
                self.repaint();
                Edge::Own
            }
            Edge::Event(Mouse::Resize { .. }) => {
                unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_SIZEWE)) };
                answer
            }
            Edge::Event(Mouse::ResizeEnd { .. }) => {
                unsafe { ReleaseCapture() };
                {
                    let st = self.state_mut();
                    st.resize_dragging = false;
                    st.resize_edge = None;
                }
                let across = was_left.then(|| self.current_across()).flatten();
                self.repaint();
                Edge::Event(Mouse::ResizeEnd { across })
            }
            other => other,
        }
    }

    fn mouse_event(&mut self, msg: &MSG) -> Option<Mouse> {
        let message = msg.message;
        // Double-click on a vertical edge with Ctrl+Alt resets width to default.
        if message == WM_LBUTTONDBLCLK && ctrl_alt_down() {
            let x = (msg.lParam & 0xffff) as u16 as i16 as i32;
            if paint::resize_edge_at(&self.state().view, self.state().scale, x).is_some() {
                return Some(Mouse::ResizeReset);
            }
        }
        // The edges are asked first: with Control and Alt down, a press on a
        // vertical edge is a drag of the width and nothing else.
        match self.edge_event(msg) {
            Edge::Event(mouse) => return Some(mouse),
            Edge::Own => return None,
            Edge::Pass => {}
        }
        // Track hover coordinates & resize-edge glow on every pointer move.
        if message == WM_MOUSEMOVE {
            if !self.state().tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: core::mem::size_of::<TRACKMOUSEEVENT>() as DWORD,
                    dwFlags: TME_LEAVE,
                    hwndTrack: self.hwnd,
                    dwHoverTime: 0,
                };
                if unsafe { TrackMouseEvent(&mut tme) } != 0 {
                    self.state_mut().tracking_leave = true;
                }
            }
            let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
            let (x, y) = (half(0), half(16));
            let ctrl_alt = ctrl_alt_down();
            let edge = if ctrl_alt {
                paint::resize_edge_at(&self.state().view, self.state().scale, x)
            } else {
                None
            };
            let prev_edge = self.state().resize_edge;
            let prev_hover = self.state().hover_point;
            let hover_enabled = self.state().view.hover_highlight;
            let need_repaint = edge != prev_edge
                || (hover_enabled && prev_hover.map(|(_, py)| py / 4) != Some(y / 4)
                    || hover_enabled && prev_hover.is_none());
            {
                let st = self.state_mut();
                st.resize_edge = edge;
                st.hover_point = Some((x, y));
            }
            if need_repaint {
                self.repaint();
            }
            if edge.is_some() {
                unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_SIZEWE)) };
                return None;
            }
        }
        if message == WM_MBUTTONDOWN {
            if self.tab_drag.is_some() || self.dragging {
                return None;
            }
            if let (Some(Mouse::Tab { index }), _) = self.strip_at_pointer(msg) {
                return Some(Mouse::TabMiddleClick { index });
            }
            return None;
        }
        if message == WM_RBUTTONDOWN {
            if self.tab_drag.is_some() || self.dragging {
                return None;
            }
            return self.context_at_pointer(msg);
        }
        // The star mark of a row is asked before the strip, the `+`, the
        // field and the row itself: a press on a mark toggles the star and
        // does nothing else — it selects no row, it starts no drag of the
        // field's text and it opens nothing. A drag that is already running
        // owns the pointer, so a second press during one is not a new press.
        if message == WM_LBUTTONDOWN && self.tab_drag.is_none() && !self.dragging {
            let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
            let (x, y) = (half(0), half(16));
            let state = self.state();
            if let Some(field) = state.field.get() {
                if let Some(banner) = field.backdrop_banner_rect
                    && x >= banner.left
                    && x < banner.left + banner.width
                    && y >= banner.top
                    && y < banner.top + banner.height
                {
                    return Some(Mouse::BackdropBanner);
                }
                if state.view.mode == Mode::Settings {
                    if let Some(filter) = field.settings_filter_rect
                        && x >= filter.left
                        && x < filter.left + filter.width
                        && y >= filter.top
                        && y < filter.top + filter.height
                    {
                        return Some(Mouse::SettingsFilter);
                    }
                    let count = (field.settings_tab_count as usize).min(field.settings_tabs.len());
                    for (slot, rect) in field.settings_tabs[..count].iter().enumerate() {
                        if x >= rect.left
                            && x < rect.left + rect.width
                            && y >= rect.top
                            && y < rect.top + rect.height
                        {
                            let index = usize::from(field.settings_tab_indices[slot]);
                            return Some(Mouse::SettingsTab { index });
                        }
                    }
                }
            }
            if let Some(mouse) = star_press(&state.view, state.scale, x, y) {
                return Some(mouse);
            }
        }
        // The strip is asked while a tab is being dragged, and on every
        // press: a message that is neither is not the strip's, and the
        // field is asked exactly as it was before the strip existed.
        let dragging = self.tab_drag;
        if message == WM_LBUTTONDOWN
            || (dragging.is_some() && (message == WM_MOUSEMOVE || message == WM_LBUTTONUP))
        {
            let (press, under) = self.strip_at_pointer(msg);
            match strip_event(&mut self.tab_drag, message, ctrl_alt_down(), press, under) {
                Strip::Event(mouse) => return Some(mouse),
                Strip::Own => {
                    // The pointer is captured for the length of a drag of a
                    // tab, so a drag that leaves the window still answers.
                    if message == WM_LBUTTONDOWN {
                        unsafe { SetCapture(self.hwnd) };
                    }
                    if message == WM_LBUTTONUP {
                        unsafe { ReleaseCapture() };
                    }
                    return None;
                }
                Strip::Pass => {}
            }
        }
        if message == WM_LBUTTONDBLCLK
            && let (Some(Mouse::Tab { index }), _) = self.strip_at_pointer(msg)
        {
            return Some(Mouse::TabDoubleClick { index });
        }
        if message == WM_LBUTTONDOWN || message == WM_LBUTTONDBLCLK || message == WM_MOUSEMOVE {
            let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
            let (x, y) = (half(0), half(16));
            if message == WM_MOUSEMOVE && !self.dragging {
                let over_field = {
                    let state = self.state();
                    state.field.get().is_some_and(|field| {
                        paint::field_at(&state.view, &field, state.scale, x, y)
                    })
                };
                if over_field {
                    unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_IBEAM)) };
                    return None;
                }
                unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_ARROW)) };
            } else if let Some(index) = self.field_index(msg) {
                if message == WM_LBUTTONDOWN || message == WM_LBUTTONDBLCLK {
                    let extend = shift_down();
                    match field_press_count(&mut self.field_click, msg.time, x, y, extend) {
                        2 => {
                            if self.dragging {
                                unsafe { ReleaseCapture() };
                                self.dragging = false;
                            }
                            return Some(Mouse::FieldDoubleClick { index });
                        }
                        3 => {
                            if self.dragging {
                                unsafe { ReleaseCapture() };
                                self.dragging = false;
                            }
                            return Some(Mouse::FieldTripleClick);
                        }
                        _ => {
                            unsafe { SetCapture(self.hwnd) };
                            self.dragging = true;
                            return Some(Mouse::Field { index, extend });
                        }
                    }
                }
                if self.dragging {
                    return Some(Mouse::FieldDrag { index });
                }
                // The pointer over the text is the text cursor.
                unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_IBEAM)) };
                return None;
            }
            if message == WM_LBUTTONDOWN || message == WM_LBUTTONDBLCLK {
                self.field_click = None;
            }
            if message == WM_MOUSEMOVE {
                unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_ARROW)) };
            }
        }
        if message == WM_LBUTTONUP && self.dragging {
            unsafe { ReleaseCapture() };
            self.dragging = false;
            return None;
        }
        let scale = self.state().scale;
        let left = &mut self.state_mut().wheel_left;
        mouse_event(message, msg.wParam, msg.lParam, scale, left)
    }

    /// The character under the pointer, when the pointer is in the field.
    ///
    /// The geometry is the last frame's — the painter measured the text
    /// and this is its answer — and the font is the window's, which is
    /// the one the painter drew with.
    fn field_index(&self, msg: &MSG) -> Option<usize> {
        let state = self.state();
        let field = state.field.get()?;
        let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
        let (x, y) = (half(0), half(16));
        if y < field.top || y >= field.bottom {
            return None;
        }
        let hdc = unsafe { GetDC(self.hwnd) };
        if hdc.is_null() {
            return None;
        }
        let index = paint::index_at(hdc, &state.fonts, &state.view.query, &field, x, y);
        unsafe { ReleaseDC(self.hwnd, hdc) };
        Some(index)
    }

    /// The right-button press over the field, when it is over the field.
    ///
    /// The band is the last frame's, like the field's own press: the
    /// painter measured where the query was drawn, and a hit-test that
    /// measured it again could disagree with the picture the user sees.
    fn context_at_pointer(&self, msg: &MSG) -> Option<Mouse> {
        if let (Some(Mouse::Tab { index }), _) = self.strip_at_pointer(msg) {
            return Some(Mouse::TabContext { index });
        }
        let state = self.state();
        let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
        let (x, y) = (half(0), half(16));
        let over_field = state
            .field
            .get()
            .is_some_and(|field| paint::field_at(&state.view, &field, state.scale, x, y));
        if over_field {
            return Some(Mouse::Context);
        }
        Some(Mouse::RowContext {
            x: rgy_launcher::layout::model_pixels(x.max(0) as u32, state.scale),
            y: rgy_launcher::layout::model_pixels(y.max(0) as u32, state.scale),
        })
    }

    /// What the point of a message of the pointer is on the strip: the
    /// press it would be, and the tab under it.
    ///
    /// The strip is measured from the view the last frame drew and with
    /// the font that frame drew with, so the tab under the pointer is the
    /// tab the user sees. `None` for both is a point that is on neither the
    /// `+` nor a tab, and the window then asks the field what it was.
    fn strip_at_pointer(&self, msg: &MSG) -> (Option<Mouse>, Option<usize>) {
        let state = self.state();
        let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
        let (x, y) = (half(0), half(16));
        let hdc = unsafe { GetDC(self.hwnd) };
        if hdc.is_null() {
            return (None, None);
        }
        let press = tab_press(hdc, &state.fonts, &state.view, state.scale, x, y);
        let under = paint::tab_at(hdc, &state.fonts, &state.view, state.scale, x, y);
        unsafe { ReleaseDC(self.hwnd, hdc) };
        (press, under)
    }

    /// What the user did with the icon in the notification area.
    ///
    /// The left button opens the window, and so does the double click:
    /// both ask for the window to be **shown**, and showing a window that
    /// is already up leaves it up. A toggle would be the wrong answer
    /// twice over — the shell sends the click again when the user
    /// double-clicks, and a toggle would open the window and close it.
    ///
    /// The right button opens the menu, and the menu says which of the two
    /// things the user wants: the window, or the end of the program.
    fn tray_clicked(
        &mut self,
        mouse: UINT,
        on_event: &mut impl FnMut(Event) -> Control,
    ) -> Control {
        if is_tray_show_message(mouse) {
            let now = unsafe { GetTickCount64() };
            let st = self.state_mut();
            st.tray_show_until = now.saturating_add(500);
            st.focus_lost = false;
            return self.deliver_with_backdrop(Event::Show, on_event);
        }
        if mouse != WM_RBUTTONUP && mouse != WM_CONTEXTMENU {
            return Control::None;
        }
        let lang = self.state().lang;
        let Some(tray) = self.tray.as_ref() else {
            return Control::None;
        };
        match tray.menu(self.hwnd, Text::for_lang(lang)) {
            Some(command) => self.deliver_with_backdrop(menu_event(command), on_event),
            None => Control::None,
        }
    }
}

/// What a press at a point of the window is, when it is on the strip.
///
/// The strip is asked **before** the field: the two are stacked, and a
/// press the field claimed would start a drag of text the user was not
/// pointing at. The `+` at the strip's right end is asked before the tabs,
/// so a press on it is the dialog and never a tab beside it. `None` is a
/// press that is on neither — above the strip, below it, between two tabs
/// or past the last one — and the window then asks the field what it was,
/// exactly as it did before the strip existed.
fn tab_press(hdc: HDC, fonts: &Fonts, view: &View, scale: u32, x: i32, y: i32) -> Option<Mouse> {
    if paint::new_tab_at(hdc, fonts, view, scale, x, y) {
        return Some(Mouse::NewTab);
    }
    paint::tab_at(hdc, fonts, view, scale, x, y).map(|index| Mouse::Tab { index })
}

/// What a press at a point of the window is, when it is on the star mark
/// of a row.
///
/// The mark is asked **before** the strip, the `+`, the field and the row
/// itself: a press on it is a press on the star, so it selects no row,
/// starts no drag of the field's text and opens nothing. `None` is a press
/// that is on no mark — on the name, on the icon, on the folder line, in
/// the gap between two rows, on the strip, on the column — and the window
/// then asks everything else exactly as it did before the mark existed.
fn star_press(view: &View, scale: u32, x: i32, y: i32) -> Option<Mouse> {
    paint::star_at(view, scale, x, y).map(|index| Mouse::Star { index })
}

/// What the strip does with one message of the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Strip {
    /// The strip answers this, and the field is not asked.
    Event(Mouse),
    /// The strip owns the message and answers nothing: a drag of a tab
    /// starts, runs or ends here, and nothing else may start while it does.
    Own,
    /// The message is not the strip's: the field is asked, exactly as it
    /// was before the strip existed.
    Pass,
}

/// What an edge drag of the width does with one message of the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    /// The edge answers this, and nothing else is asked.
    Event(Mouse),
    /// The edge owns the message and answers nothing: a drag of the width
    /// starts, runs or ends here, and nothing else may start while it does.
    Own,
    /// The message is not the edge's: the strip, the field and the rows are
    /// asked exactly as they were before the edges could be dragged.
    Pass,
}

/// The edge drag's answer to one message of the pointer, from the numbers
/// alone.
///
/// `under` is the vertical edge a press at the point is on — `None` when the
/// point is on no edge —, `pointer_x` the pointer's place **on the screen**,
/// `width` the window's width and `right_edge` the screen x of its right
/// edge, both as they are when a drag starts. `drag` is the drag that is
/// running, and `None` when none is.
///
/// A press with Control and Alt down on an edge starts a drag of the
/// **width**: it answers nothing, so no tab is selected, no dialog opens and
/// no drag of the field's text starts. While the drag runs the edge owns the
/// pointer: every motion answers [`Mouse::Resize`] with the width the drag
/// asks for — measured from where the drag started, on the screen, because a
/// left-edge drag moves the window — and the button coming up answers
/// [`Mouse::ResizeEnd`] and ends it. A press without Control and Alt, and a
/// press with them that is not on an edge, is the press it always was.
///
/// The nine are nine questions the window answers from the system, and they
/// are not grouped into a struct: a struct would say "these are numbers" and
/// the reader would still have to open it to learn which is the pointer,
/// which the width and which the edge that stays — and every test names each
/// of them at the call.
#[allow(clippy::too_many_arguments)]
fn edge_state(
    drag: &mut Option<ResizeDrag>,
    message: UINT,
    ctrl_alt: bool,
    under: Option<rgy_launcher::layout::ResizeEdge>,
    pointer_x: i32,
    width: i32,
    right_edge: i32,
    scale: u32,
    button_down: bool,
) -> Edge {
    if let Some(running) = *drag {
        return match message {
            // The button is not down and the release never came — the
            // capture was lost, or the pointer left with the button up. The
            // drag is over, and saying so writes what the user dragged: a
            // drag that went on would resize the window under a pointer that
            // is only moving.
            WM_MOUSEMOVE if !button_down => {
                *drag = None;
                Edge::Event(Mouse::ResizeEnd { across: None })
            }
            WM_MOUSEMOVE => {
                let asked = running.edge.width_from(
                    running.start_width.max(0) as u32,
                    pointer_x - running.start_x,
                );
                Edge::Event(Mouse::Resize {
                    width: model_pixels(asked, scale),
                })
            }
            WM_LBUTTONUP => {
                *drag = None;
                Edge::Event(Mouse::ResizeEnd { across: None })
            }
            // A second press while the first is still down is not a new
            // press: the drag owns the pointer until its button comes up.
            WM_LBUTTONDOWN => Edge::Own,
            _ => Edge::Pass,
        };
    }
    if message != WM_LBUTTONDOWN || !ctrl_alt {
        return Edge::Pass;
    }
    let Some(edge) = under else {
        return Edge::Pass;
    };
    *drag = Some(ResizeDrag {
        edge,
        start_x: pointer_x,
        start_width: width,
        right_edge,
    });
    Edge::Own
}

/// The strip's answer to one message of the pointer, while a tab may be
/// being dragged.
///
/// `press` is what a press at the point is on the strip — the `+` or a tab
/// — and `under` the tab under the pointer. `drag` is the tab the drag
/// started on, and `None` when none is running.
///
/// A press with Control and Alt down on a **tab** starts a drag of it: it
/// answers nothing, so the tab is not selected, and the field is not asked,
/// so no drag of the field's text starts. While the drag runs the strip
/// owns the pointer: a motion over a tab answers [`Mouse::TabDrag`], a
/// motion over no tab answers nothing, and the button coming up ends it.
/// A press without Control and Alt, and a press with them that is not on a
/// tab, is the press it always was.
fn strip_event(
    drag: &mut Option<usize>,
    message: UINT,
    ctrl_alt: bool,
    press: Option<Mouse>,
    under: Option<usize>,
) -> Strip {
    if let Some(from) = *drag {
        return match message {
            WM_LBUTTONUP => {
                *drag = None;
                Strip::Own
            }
            WM_MOUSEMOVE => match under {
                Some(to) => Strip::Event(Mouse::TabDrag { from, to }),
                None => Strip::Own,
            },
            // A second press while the first is still down is not a new
            // press: the drag owns the pointer until its button comes up.
            WM_LBUTTONDOWN => Strip::Own,
            _ => Strip::Pass,
        };
    }
    if message != WM_LBUTTONDOWN {
        return Strip::Pass;
    }
    match press {
        Some(Mouse::Tab { index }) if ctrl_alt => {
            *drag = Some(index);
            Strip::Own
        }
        Some(mouse) => Strip::Event(mouse),
        None => Strip::Pass,
    }
}

/// What a right-button press at a point of the window is, when it is on
/// the input field.
///
/// The field's own rectangle: the band the last frame measured and the
/// geometry's own content, so the hit-test and the drawing cannot disagree
/// about where the field is. `None` everywhere else — on the strip, on a
/// tab, on the `+`, on the rows, on the actions column, and outside the
/// window — because a right click that opened the menu where the user did
/// not ask for one would be a menu nobody wanted.
#[cfg(test)]
fn context_press(view: &View, field: paint::Field, scale: u32, x: i32, y: i32) -> Option<Mouse> {
    paint::field_at(view, &field, scale, x, y).then_some(Mouse::Context)
}

/// The mouse's event for a posted message, if the message is one of the
/// pointer's.
///
/// The place arrives in the word's two halves as the client's device
/// pixels, counted from the window's top-left corner, and the answer is
/// in the model's units. The wheel arrives as how far it turned, in
/// [`WHEEL_DELTA`] units and positive **up**; what is left of a notch is
/// kept in `leftover` until it makes one, and a notch down the list is a
/// positive count — the sign is turned here, once, so the driver never
/// reads the platform's sign.
fn mouse_event(
    message: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
    scale: u32,
    leftover: &mut i32,
) -> Option<Mouse> {
    let place = || {
        let half = |shift: usize| ((lparam >> shift) & 0xffff) as u16 as i16 as i32;
        (
            rgy_launcher::layout::model_pixels(half(0).max(0) as u32, scale),
            rgy_launcher::layout::model_pixels(half(16).max(0) as u32, scale),
        )
    };
    match message {
        WM_LBUTTONDOWN => {
            let (x, y) = place();
            Some(Mouse::Click { x, y })
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = place();
            Some(Mouse::DoubleClick { x, y })
        }
        WM_MOUSEWHEEL => {
            let turned = ((wparam >> 16) & 0xffff) as u16 as i16 as i32;
            *leftover += turned;
            let notches = *leftover / WHEEL_DELTA;
            *leftover -= notches * WHEEL_DELTA;
            if notches == 0 {
                return None;
            }
            if (wparam & MK_CONTROL) != 0 {
                Some(Mouse::ZoomWheel(notches))
            } else {
                Some(Mouse::Wheel(-notches))
            }
        }
        _ => None,
    }
}

/// Click count (1, 2, or 3) for consecutive left-button presses inside the field.
fn field_press_count(
    last: &mut Option<(u32, i32, i32, u8)>,
    time: u32,
    x: i32,
    y: i32,
    extend: bool,
) -> u8 {
    if extend {
        *last = None;
        return 1;
    }
    let count = match *last {
        Some((before, was_x, was_y, prev))
            if time.checked_sub(before).is_some_and(|since| since <= 500)
                && (x - was_x).abs() <= 4
                && (y - was_y).abs() <= 4
                && prev < 3 =>
        {
            prev + 1
        }
        _ => 1,
    };
    *last = Some((time, x, y, count));
    count
}

/// What one item of the notification area's menu asks the host for.
///
/// The menu is the platform's own and it is modal, so what a test can hold
/// is this mapping: the three items are the three events, and the settings
/// item opens the panel and not the field.
fn menu_event(command: crate::tray::Command) -> Event {
    match command {
        crate::tray::Command::Search => Event::Show,
        crate::tray::Command::Settings => Event::Settings,
        crate::tray::Command::Quit => Event::Quit,
    }
}

/// Whether a tray callback message activates (shows) the bar via left click,
/// left double-click, or `NOTIFYICON_VERSION_4` `NIN_SELECT` / `NIN_KEYSELECT`.
fn is_tray_show_message(mouse: UINT) -> bool {
    matches!(
        mouse,
        WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_SELECT | NIN_KEYSELECT
    )
}

/// Whether a tray callback message is actionable (never `WM_MOUSEMOVE`,
/// `WM_LBUTTONDOWN`, or `NIN_POPUPOPEN`/`CLOSE` noise that would overwrite a click).
fn is_actionable_tray_message(mouse: UINT) -> bool {
    is_tray_show_message(mouse) || mouse == WM_RBUTTONUP || mouse == WM_CONTEXTMENU
}

/// Merge an incoming tray callback into the pending slot without letting noise
/// or trailing events erase an actionable click.
fn record_tray_click(slot: &mut Option<UINT>, incoming: UINT) {
    if !is_actionable_tray_message(incoming) {
        return;
    }
    match *slot {
        Some(prev) if is_tray_show_message(prev) && is_tray_show_message(incoming) => {
            // Preserve double-click/select show activation.
            if incoming == WM_LBUTTONDBLCLK {
                *slot = Some(incoming);
            }
        }
        _ => *slot = Some(incoming),
    }
}

/// The scale of a monitor, in per cent.
///
/// The platform answers with the monitor's own DPI — 96 on a screen
/// that is not scaled, 192 on one that is twice as big — and the scale
/// is that number over the baseline.
fn scale_of(dpi: u32) -> u32 {
    if dpi == 0 {
        // The platform would not say, and a window with no scale is a
        // window at the baseline one.
        return SCALE_PERCENT;
    }
    dpi * SCALE_PERCENT / BASE_DPI
}

/// Take the keyboard for the window.
///
/// The platform has a **foreground lock**: a process that is not the
/// foreground one, and that did not receive the last input event, is
/// refused `SetForegroundWindow`. The launcher is exactly that process —
/// it is resident, the user's last keystroke went to the editor behind it,
/// and the window is shown with `SW_SHOWNOACTIVATE` so the desktop under
/// it is not restored — so the plain call is refused and the window comes
/// up with the *other* application still holding the keyboard: the user
/// types, and the text lands in the editor behind a search box that looks
/// ready for it. Measured on 2026-11-04: with Notepad focused, the
/// double-Control hotkey showed the window and `GetForegroundWindow` still
/// answered Notepad; the same call with the input queues joined answered
/// the window.
///
/// The documented way around the lock is to **join** the foreground
/// window's input queue for the length of the call: the two threads then
/// share one input state, and `SetForegroundWindow` and `SetFocus` are
/// allowed. The join is undone at once — the queue is not a thing to keep.
///
/// A foreground window that belongs to this very thread is the case where
/// the join is neither possible nor needed: the call already has the
/// right to the keyboard.
fn take_the_keyboard(hwnd: HWND) {
    // SAFETY: the calls are the platform's own, the window is this
    // process's, and the ids are the platform's answers.
    unsafe {
        let foreground = GetForegroundWindow();
        let own = GetCurrentThreadId();
        let foreground_thread = if foreground.is_null() {
            0
        } else {
            GetWindowThreadProcessId(foreground, core::ptr::null_mut())
        };
        let joined = foreground_thread != 0
            && foreground_thread != own
            && AttachThreadInput(own, foreground_thread, 1) != 0;
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
        if joined {
            AttachThreadInput(own, foreground_thread, 0);
        }
    }
}

/// Whether the backdrop the desktop window manager named is one a
/// window can leave its background empty for.
///
/// `AUTO` is the system deciding, and "the system deciding" is not the
/// same thing as a blur; `NONE` is nothing at all. The other three are
/// the backdrops that are really there.
fn backdrop_is_there(kind: i32) -> bool {
    if kind == DWMSBT_NONE {
        // The manager said there is nothing behind the window.
        return false;
    }
    matches!(
        kind,
        DWMSBT_MAIN_WINDOW | DWMSBT_TRANSIENT_WINDOW | DWMSBT_TABBED_WINDOW
    )
}

/// Where the window sits on its work area by default, in permille of it.
///
/// Halfway across and eighteen per cent down: the eye is in the upper
/// part of the screen, and the middle of it is where the user's hands
/// are.
const DEFAULT_ANCHOR: (u32, u32) = (500, 180);

/// The window's place on a work area.
struct Spot {
    /// The left edge.
    x: i32,
    /// The top edge.
    y: i32,
    /// The width the window may have: it is never wider than the area.
    width: i32,
    /// The height the window may have: it is never taller than the room
    /// it has.
    height: i32,
}

/// The height the host hands `rows_that_fit`, in the model's units.
///
/// `spot_on` puts the window `anchor_y` permille down the area and clips
/// it to the room below that place, in device pixels. The rows have to be
/// counted in that same room — converted to the model's units — and not
/// in the whole area: a row count from the whole area asks for a window
/// taller than the clipped one, and the picture draws rows the smaller
/// DIB cuts off. The model and the picture answer the same question here.
fn rows_height(area_device: u32, scale: u32, anchor_y: u32) -> u32 {
    rgy_launcher::app::room_below_anchor(model_pixels(area_device, scale), anchor_y)
}

/// Where the window goes on a work area.
///
/// The anchor says where, in permille of the area: `x` across the room
/// the window does not take — so five hundred is the middle, the place
/// the window was centred on before the anchor existed, and a thousand
/// puts the window's right edge on the area's own — and `y` down the
/// area itself, measured from its own top: the taskbar is not part of
/// the area, and neither is whatever is above it.
///
/// The window never falls outside the area. One that is wider than the
/// area is cut to the area, one that is taller than the area is pinned
/// to the top and cut to the area's height, and one that is taller than
/// the room below the anchor is cut to that room.
fn spot_on(work: RECT, width: i32, height: i32, anchor: (u32, u32)) -> Spot {
    let area_w = work.right - work.left;
    let area_h = work.bottom - work.top;
    // A window wider than the area is cut to the area: at any anchor it
    // would hang over the edge of the screen, and the window's own
    // contract is that it never falls outside it. The height is cut the
    // same way below, and the two cuts are the same cut.
    let width = width.min(area_w);
    // The left edge goes as far across the free width as the anchor
    // says: the permille is of the room the window does not take, so the
    // far end of that room is the area's own right edge.
    let x = work.left + (area_w - width).max(0) * anchor.0 as i32 / 1000;
    // The offset is where the window starts, and the room below it is
    // what the window has to fit in. The offset is capped so that there
    // is always a row of room: a window with no height is a window that
    // is not there, and an anchor is a place and not a way of not being
    // there.
    let offset = (area_h * anchor.1 as i32 / 1000).min((area_h - 1).max(0));
    if height >= area_h {
        // Taller than the area: the window starts at the top and is cut.
        return Spot {
            x,
            y: work.top,
            width,
            height: area_h,
        };
    }
    let room = (area_h - offset).max(0);
    Spot {
        x,
        y: work.top + offset,
        width,
        height: height.min(room),
    }
}

/// The monitor the cursor is on, or null when the platform will not say
/// where the cursor is.
///
/// The cursor is the monitor the user is looking at: the launcher opens
/// where the user is, and the user is where the pointer is. A launcher
/// that opens on the wrong screen is worse than no launcher.
fn cursor_monitor() -> HMONITOR {
    unsafe {
        let mut point = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut point) == 0 {
            return core::ptr::null_mut();
        }
        MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST)
    }
}

/// The work area of a monitor.
///
/// The area is the part of the monitor the taskbar and the other bars
/// did not take, and a window that lives outside it is a window under
/// the taskbar.
fn work_area_of(monitor: HMONITOR) -> RECT {
    unsafe {
        if monitor.is_null() {
            return whole_screen();
        }
        let mut info = MONITORINFO {
            cbSize: core::mem::size_of::<MONITORINFO>() as u32,
            rcMonitor: RECT::default(),
            rcWork: RECT::default(),
            dwFlags: 0,
        };
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return whole_screen();
        }
        info.rcWork
    }
}

/// The whole screen, when the platform will not say where the work is.
///
/// The screen is bigger than the work area, and a window that is a
/// little too tall is pinned to the top and cut, while an area of zero
/// would put the window in the corner and make the host show a single
/// row.
fn whole_screen() -> RECT {
    unsafe {
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.hwnd);
            // The window is gone and nothing points at the state any
            // more: the user data went with the window. The allocation
            // is ours to give back.
            drop(Box::from_raw(self.state.as_ptr()));
        }
    }
}

/// The window's procedure.
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            // The painting is begun and ended whatever the window's state
            // is: a message that does not validate its update region is a
            // message the platform sends again, and again, forever.
            let mut ps = PAINTSTRUCT {
                hdc: core::ptr::null_mut(),
                fErase: 0,
                rcPaint: RECT::default(),
                fRestore: 0,
                fIncUpdate: 0,
                rgbReserved: [0; 32],
            };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if let Some(state) = unsafe { state_of(hwnd) } {
                // SAFETY: the state lives in the window's own thread, the
                // window procedure runs on that thread, and no other
                // thread ever holds a pointer to it — the hotkey posts a
                // message and nothing more. The pointer is the one the
                // window put in its own user data, and the allocation
                // lives as long as the window does.
                unsafe {
                    let state = &mut *state;
                    let overlay = paint::OverlayState {
                        hover_point: state.hover_point,
                        resize_edge: state.resize_edge,
                        resize_dragging: state.resize_dragging,
                    };
                    match state.layer.as_mut() {
                        // The window paints its own alpha: the drawing
                        // goes into the layer's own bitmap, and the layer
                        // is what the compositor puts on the screen.
                        Some(layer) => {
                            if !layer.present(
                                hwnd,
                                &state.view,
                                &mut state.icons,
                                &state.fonts,
                                &state.colours,
                                state.panel_alpha,
                                state.scale,
                                state.lang,
                                overlay,
                                &state.field,
                            ) {
                                // The compositor threw the picture away.
                                // The window keeps the one it had -- a
                                // window with an old picture is better
                                // than a window with none -- and the
                                // answer is remembered, so the launcher
                                // can say that the screen is the one that
                                // is not cooperating.
                                state.compositor = Compositor::Refused;
                            }
                        }
                        // The platform's own backdrop is behind this
                        // window, and the drawing leaves it alone.
                        None => {
                            let (width, _, field) = paint::paint_with_overlay(
                                hdc,
                                &state.view,
                                state.backdrop,
                                &mut state.icons,
                                &state.fonts,
                                &state.colours,
                                state.scale,
                                state.lang,
                                overlay,
                            );
                            state.field.set(Some(field));
                            paint::grip(hdc, width, state.scale, &state.colours);
                        }
                    }
                }
            }
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        // The backdrop is the system's: erasing the background here would
        // paint over the blur the accent policy asked for.
        WM_ERASEBKGND => 1,
        // The user went somewhere else: the launcher gets out of the way.
        // A window floating over the editor the user just clicked into is
        // a window the user has to close by hand.
        //
        // The platform **sends** this message to every top-level window
        // of the application when the activation state changes: it is not
        // posted, so it never comes out of the message queue and the pump
        // never sees it. The window procedure is the only place it
        // arrives — and the probe that proved it posted the message
        // instead, and the window hid, and the real message did nothing.
        //
        // So the window procedure raises the flag and the pump gives the
        // answer: the decision to hide belongs to the host, and the host
        // is asked where the host is not inside a platform call.
        WM_ACTIVATEAPP => {
            if wparam == 0
                && let Some(state) = unsafe { state_of(hwnd) }
            {
                // SAFETY: the state lives in the window's own thread,
                // the window procedure runs on that thread, and the
                // pointer is the one the window put in its own user
                // data.
                unsafe {
                    let state = &mut *state;
                    // The window hiding itself does not count: that is
                    // the launcher saying goodbye, and answering it
                    // would open the window the user just closed.
                    if state.hiding {
                        state.hiding = false;
                    } else {
                        state.focus_lost = true;
                    }
                }
            }
            0
        }
        // The shell **sends** the notification area's clicks to the
        // window's procedure: the message is not posted, so it never comes
        // out of the message queue and the pump never sees it. The window
        // procedure is the only place it arrives — and a click that the
        // procedure hands to the default procedure is a click that is
        // lost, which is an icon that does not answer when it is clicked.
        //
        // So the procedure keeps the mouse's message and wakes the pump,
        // and the pump answers it: the answer belongs to the host, and the
        // host is asked where the host is not inside a platform call.
        crate::tray::WM_TRAY => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                let mouse = crate::tray::mouse_message(lparam);
                if is_actionable_tray_message(mouse) {
                    unsafe {
                        record_tray_click(&mut (*state).tray_click, mouse);
                    }
                    // The pump is asleep in the queue: the nudge is what wakes
                    // it, so the answer is given now and not at the next key
                    // press.
                    unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
                }
            }
            0
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                unsafe {
                    (*state).capture_lost = true;
                    (*state).resize_dragging = false;
                    (*state).resize_edge = None;
                }
                unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
            }
            0
        }
        WM_MOUSELEAVE => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                unsafe {
                    let st = &mut *state;
                    st.tracking_leave = false;
                    let had_visual = st.hover_point.take().is_some()
                        || (!st.resize_dragging && st.resize_edge.take().is_some());
                    if had_visual {
                        InvalidateRect(hwnd, core::ptr::null(), 0);
                    }
                }
            }
            0
        }
        // The grip answers as a caption does, and the platform's own move
        // loop does the dragging: capture, Escape to cancel and the screen
        // edges are its business. The rest of the window stays client area.
        WM_NCHITTEST => {
            if unsafe { is_on_grip(hwnd, lparam) } {
                HTCAPTION
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        // The low word is the hit-test answer.
        WM_SETCURSOR if (lparam & 0xFFFF) == HTCAPTION => {
            unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_SIZEALL)) };
            1
        }
        // Keep the horizontal resize cursor stable (zero flicker against DefWindowProcW)
        // while dragging a vertical edge or hovering one with Ctrl+Alt held.
        WM_SETCURSOR if (lparam & 0xFFFF) == HTCLIENT => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                let resize_cursor = unsafe {
                    let st = &*state;
                    st.resize_dragging || (ctrl_alt_down() && st.resize_edge.is_some())
                };
                if resize_cursor {
                    unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_SIZEWE)) };
                    return 1;
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // A caption's double click would be the platform's to maximise
        // with: here it returns the window to the configured position.
        WM_NCLBUTTONDBLCLK if wparam as LRESULT == HTCAPTION => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                // SAFETY: the window's own thread and its own state.
                unsafe { (*state).reset_asked = true };
                unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
            }
            0
        }
        // The move loop runs inside the pump's dispatch, so the host cannot
        // paint or size the window until it has ended.
        WM_ENTERSIZEMOVE => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                let mut rect = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
                    // SAFETY: the window's own thread and its own state.
                    unsafe { (*state).drag_from = Some(rect) };
                }
            }
            0
        }
        WM_EXITSIZEMOVE => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                // SAFETY: the window's own thread and its own state.
                unsafe { (*state).drag_ended = (*state).drag_from.take() };
                unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
            }
            0
        }
        // Crossing to a monitor of another scale does not resize or move
        // the window under the pointer: the scale is followed when the drag
        // has ended, and when the window is next placed.
        WM_DPICHANGED => 0,
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        // The shell made the notification area again. The broadcast is
        // **sent**, not posted: it arrives here and never in the queue,
        // so the procedure keeps it and wakes the pump, the way the
        // icon's clicks are kept — the tray is the window's, and the
        // pump is where the window can reach it. A handler in the pump's
        // dispatch would be a handler the broadcast never reaches.
        msg if unsafe { is_taskbar_created(hwnd, msg) } => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                unsafe {
                    (*state).taskbar_made = true;
                }
                // The pump is asleep in the queue: the nudge is what
                // wakes it, so the icon comes back now and not at the
                // next key press.
                unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Whether the message is the shell's "the notification area was made
/// again".
///
/// The number is the one the window registered at its birth, kept in the
/// state the procedure can reach. Zero — a registration that failed —
/// matches nothing: `WM_NULL` is zero, and a nudge must not be read as
/// the shell's broadcast.
unsafe fn is_taskbar_created(hwnd: HWND, msg: UINT) -> bool {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return false;
    };
    let made = unsafe { (*state).taskbar_created };
    made != 0 && msg == made
}

/// Whether a mouse message's screen point is on the window's grip.
unsafe fn is_on_grip(hwnd: HWND, lparam: LPARAM) -> bool {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return false;
    };
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return false;
    }
    // SAFETY: the window's own thread and its own state.
    let (view_width, scale) = unsafe { ((*state).view.width, (*state).scale) };
    let point = placement::point_of(lparam);
    placement::on_grip(
        placement::picture_width(view_width, scale),
        scale,
        point.x - rect.left,
        point.y - rect.top,
    )
}

/// The window's state, from the window's own user data.
///
/// The pointer is the only path to the state: the window holds the same
/// pointer, and both reach the object through it. The borrow is not
/// handed out here — a borrow that outlives the call that made it would
/// be a second way into the object — so what comes back is the pointer,
/// and the caller decides what to do with it.
unsafe fn state_of(hwnd: HWND) -> Option<*mut State> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWL_USERDATA) } as *mut State;
    if ptr.is_null() { None } else { Some(ptr) }
}

/// The registered window class, once.
///
/// The flag is a word: false is "not registered yet", and true is the
/// class itself. The class is registered once per process -- registering
/// the same class twice is an error on Windows, and the launcher has one
/// window -- and the flag is what the second caller reads instead of
/// registering again.
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

/// Register the window class, once.
///
/// The window is made by the class's **name**, so the platform's handle
/// for the class -- the atom -- is not needed to make it, and the only
/// thing the registration has to get right is that the class is there.
///
/// Two callers that both find the class missing are two threads, and the
/// second registration is an error that says the class is already there.
/// That is not a failure: a class that is registered is the class this
/// caller wanted.
fn register_class() -> Result<(), String> {
    if CLASS_REGISTERED.load(Ordering::Acquire) {
        return Ok(());
    }
    let atom = unsafe {
        let wc = WNDCLASSEXW {
            cbSize: core::mem::size_of::<WNDCLASSEXW>() as u32,
            // The double click is the class's to tell: a second press
            // within the platform's own time arrives as a double click.
            style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW | CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: GetModuleHandleW(core::ptr::null()),
            hIcon: core::ptr::null_mut(),
            // The shared standard arrow: with no class cursor the last
            // cursor (a busy one, after an index build) lingers over us.
            hCursor: LoadCursorW(core::ptr::null_mut(), IDC_ARROW),
            // No background brush: the accent policy paints the backdrop,
            // and a brush here would paint over it.
            hbrBackground: core::ptr::null_mut(),
            lpszMenuName: core::ptr::null(),
            lpszClassName: CLASS_NAME.as_ptr(),
            hIconSm: core::ptr::null_mut(),
        };
        RegisterClassExW(&wc)
    };
    if atom == 0 {
        let code = unsafe { GetLastError() };
        if code != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("the window class could not be registered ({code})"));
        }
        // The class is there: another thread registered it a moment ago.
    }
    CLASS_REGISTERED.store(true, Ordering::Release);
    Ok(())
}

/// Whether a Control key is down.
fn control_down() -> bool {
    unsafe { GetKeyState(VK_CONTROL as i32) < 0 }
}

/// Whether a Shift key is down.
fn shift_down() -> bool {
    unsafe { GetKeyState(VK_SHIFT as i32) < 0 }
}

/// Whether an Alt key is down.
fn alt_down() -> bool {
    unsafe { GetKeyState(VK_MENU as i32) < 0 }
}

/// Whether Control and Alt are both down: the modifier a drag of a tab
/// starts with, and the one the Ctrl+Alt keys are spelled with.
fn ctrl_alt_down() -> bool {
    control_down() && alt_down()
}

/// The control keys, from the system's own view of the keyboard.
///
/// The modifier state comes from the caller: the keyboard is read once,
/// here, and a translation that asked it again would be asking a
/// question whose answer can change between the two reads.
///
/// Enter is three keys by its modifiers: plain Enter opens, Shift+Enter
/// opens the folder, and Control or Alt with Enter is **nothing** — it is
/// neither the open nor the folder, so a Ctrl+Enter pressed from habit
/// does not submit or open anything.
///
/// The arms that need Control **and** Alt come before the arms that need
/// Control alone: a combination with both is its own key, and an arm that
/// asked only for Control would answer it as the Ctrl-only key — a
/// Ctrl+Alt+Left that arrived as Ctrl+Left would move the tab instead of
/// the caret.
fn translate_key(msg: &MSG, ctrl: bool, shift: bool, alt: bool) -> Option<Key> {
    let vk = msg.wParam as u32;
    Some(match vk {
        VK_BACK if ctrl && !alt => Key::CtrlBackspace,
        VK_BACK => Key::Backspace,
        VK_TAB if ctrl && !alt => Key::CtrlTab,
        VK_TAB if shift && !ctrl && !alt => Key::ShiftTab,
        VK_TAB => Key::Tab,
        VK_RETURN => {
            if alt && !ctrl {
                return Some(Key::AltEnter);
            }
            if ctrl && !alt {
                return Some(Key::CtrlEnter);
            }
            if ctrl {
                return None;
            }
            if shift { Key::ShiftEnter } else { Key::Enter }
        }
        VK_ESCAPE => Key::Esc,
        VK_DELETE if ctrl && alt => Key::CtrlAltDelete,
        VK_DELETE if ctrl && !alt => Key::CtrlDelete,
        VK_DELETE => Key::Delete,
        VK_LEFT if ctrl && alt => Key::CtrlAltLeft,
        VK_LEFT if ctrl && !alt && shift => Key::CtrlShiftLeft,
        VK_LEFT if ctrl && !alt => Key::CtrlLeft,
        VK_LEFT if shift => Key::ShiftLeft,
        VK_LEFT => Key::Left,
        VK_RIGHT if ctrl && alt => Key::CtrlAltRight,
        VK_RIGHT if ctrl && !alt && shift => Key::CtrlShiftRight,
        VK_RIGHT if ctrl && !alt => Key::CtrlRight,
        VK_RIGHT if shift => Key::ShiftRight,
        VK_RIGHT => Key::Right,
        VK_UP if ctrl && !alt => Key::CtrlUp,
        VK_UP if shift => Key::ShiftUp,
        VK_UP => Key::Up,
        VK_DOWN if ctrl && !alt => Key::CtrlDown,
        VK_DOWN if shift => Key::ShiftDown,
        VK_DOWN => Key::Down,
        VK_HOME if ctrl && !alt => Key::CtrlHome,
        VK_HOME if shift => Key::ShiftHome,
        VK_HOME => Key::Home,
        VK_END if ctrl && !alt => Key::CtrlEnd,
        VK_END if shift => Key::ShiftEnd,
        VK_END => Key::End,
        VK_PRIOR if ctrl && shift && !alt => Key::CtrlShiftPageUp,
        VK_PRIOR if ctrl => Key::CtrlPageUp,
        VK_PRIOR => Key::PageUp,
        VK_NEXT if ctrl && shift && !alt => Key::CtrlShiftPageDown,
        VK_NEXT if ctrl => Key::CtrlPageDown,
        VK_NEXT => Key::PageDown,
        _ if ctrl && alt && !shift && vk == b'T' as u32 => Key::CtrlAltT,
        _ if ctrl && !alt && !shift && (b'1' as u32..=b'9' as u32).contains(&vk) => {
            Key::CtrlDigit((vk - b'0' as u32) as u8)
        }
        _ if ctrl && alt && vk == b'C' as u32 => Key::CtrlAltC,
        _ if ctrl && !alt && shift && vk == b'C' as u32 => Key::CtrlShiftC,
        _ if ctrl && !alt && shift && vk == b'T' as u32 => Key::CtrlShiftT,
        _ if ctrl && !alt && vk == VK_OEM_COMMA => Key::CtrlComma,
        _ if ctrl && !alt && (vk == VK_OEM_PLUS || vk == VK_ADD) => Key::CtrlPlus,
        _ if ctrl && !alt && (vk == VK_OEM_MINUS || vk == VK_SUBTRACT) => Key::CtrlMinus,
        _ if ctrl && !alt && !shift && (vk == b'0' as u32 || vk == VK_NUMPAD0) => Key::CtrlZero,
        _ if alt && !ctrl && (b'1' as u32..=b'9' as u32).contains(&vk) => {
            Key::AltDigit((vk - b'0' as u32) as u8)
        }
        _ if alt && !ctrl && vk == b'M' as u32 => Key::AltM,
        _ if alt && !ctrl && vk == b'P' as u32 => Key::AltP,
        _ if ctrl && !alt && vk == 0x20 => Key::CtrlSpace,
        _ if ctrl && !alt && vk == b'C' as u32 => Key::CtrlC,
        _ if ctrl && !alt && vk == b'X' as u32 => Key::CtrlX,
        _ if ctrl && !alt && vk == b'V' as u32 => Key::CtrlV,
        _ if ctrl && !alt && shift && vk == b'Z' as u32 => Key::CtrlShiftZ,
        _ if ctrl && !alt && vk == b'Z' as u32 => Key::CtrlZ,
        _ if ctrl && !alt && vk == b'Y' as u32 => Key::CtrlY,
        _ if ctrl && !alt && vk == b'P' as u32 => Key::CtrlP,
        _ if ctrl && !alt && vk == b'K' as u32 => Key::CtrlK,
        _ if ctrl && !alt && vk == b'W' as u32 => Key::CtrlW,
        _ if ctrl && !alt && vk == b'U' as u32 => Key::CtrlU,
        _ if ctrl && !alt && vk == b'A' as u32 => Key::CtrlA,
        _ if ctrl && !alt && vk == b'E' as u32 => Key::CtrlE,
        _ if ctrl && !alt && !shift && vk == b'F' as u32 => Key::CtrlF,
        _ if ctrl && !alt && vk == b'N' as u32 => Key::CtrlN,
        _ if ctrl && !alt && vk == b'D' as u32 => Key::CtrlD,
        VK_F1 => Key::F1,
        _ => return None,
    })
}

/// The characters, from the system's own view of the keyboard.
///
/// `WM_CHAR` is the right message for text: it knows the keyboard layout,
/// and it is the only one that does.
///
/// A character outside the Basic Multilingual Plane arrives in two
/// messages — the high surrogate and then the low one — and the two
/// halves are one character. The window keeps the first half until the
/// second one arrives, and a half whose other half never comes is
/// dropped: it is not a character, and a character nobody finished is a
/// character the field does not get.
///
/// The answer is the character and the half that is left waiting.
fn translate_char(code: u16, pending: Option<u16>) -> (Option<Key>, Option<u16>) {
    if code == 0 {
        return (None, pending);
    }
    // The control characters the system sends for the keys it already
    // reported as a key event: they would be typed twice. The tab is one
    // of them -- the key is already a key, and a tab inside a search box
    // is a character nobody typed.
    // DEL (0x7f) is the one Ctrl+Backspace sends: not text either.
    if code < 0x20 || code == 0x7f {
        return (None, None);
    }
    // The high surrogate: the first half of a character the platform
    // sends in two pieces.
    if (0xD800..=0xDBFF).contains(&code) {
        return (None, Some(code));
    }
    // The low surrogate: it completes the half the window kept.
    if (0xDC00..=0xDFFF).contains(&code) {
        let Some(high) = pending else {
            // A low surrogate with no half before it is not a character.
            return (None, None);
        };
        let together = 0x1_0000 + ((high as u32 - 0xD800) << 10) + (code as u32 - 0xDC00);
        return match char::from_u32(together) {
            Some(c) => (Some(Key::Char(c)), None),
            None => (None, None),
        };
    }
    // A whole character: it ends whatever half was waiting.
    (char::from_u32(code as u32).map(Key::Char), None)
}

/// A UTF-16 string with a NUL, for the calls that take one.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

/// The handle of a launcher window, when one is on this session.
///
/// The class is the launcher's own and it is the only name two launcher
/// processes share: a second `rgxy` finds the first one's window with
/// this, and asks it to show itself instead of starting a second
/// launcher. Measured on 2026-11-04: two starts were two residents, two
/// keyboard hooks and two icons in the notification area.
pub(crate) fn find_window() -> Option<HWND> {
    // SAFETY: the class name is the crate's own, NUL-terminated array,
    // and the window name is null, which asks for any title.
    let hwnd = unsafe { FindWindowW(CLASS_NAME.as_ptr(), core::ptr::null()) };
    if hwnd.is_null() { None } else { Some(hwnd) }
}

/// Ask a launcher window to show itself.
///
/// The message is the window's own (`WM_SHOW`), and it is **posted**:
/// the window's pump answers it where the host is, and a message that is
/// posted comes out of the queue. The window may be up already — asking
/// it to show itself when it is up leaves it up, which is what the user
/// asked for.
pub(crate) fn ask_to_show(hwnd: HWND) {
    // SAFETY: the window is the launcher's own, and the message is one
    // the window's own dispatch handles.
    unsafe {
        PostMessageW(hwnd, WM_SHOW, 0, 0);
    }
}

/// Ask a running launcher window to toggle visibility (`WM_TOGGLE`).
pub(crate) fn ask_to_toggle(hwnd: HWND) {
    // SAFETY: the window is the launcher's own, and `WM_TOGGLE` is handled
    // by the window's message pump.
    unsafe {
        PostMessageW(hwnd, WM_TOGGLE, 0, 0);
    }
}

/// Wake a window's message loop, from any thread.
///
/// The worker that asks the daemon calls this with the window's handle
/// as a number: a window handle is the platform's, and the thread that
/// asks the daemon holds no window.
pub fn wake(hwnd: usize) {
    // SAFETY: the handle is the launcher's own, and the message is one
    // the window's own dispatch handles.
    unsafe {
        PostMessageW(hwnd as HWND, WM_WAKE, 0, 0);
    }
}

#[cfg(test)]
mod tests {
    /// The lock the tests that put a window on the screen hold.
    ///
    /// A shown window is a **process-wide** thing: the platform has one
    /// foreground window per input queue, and two tests that both take
    /// the keyboard are two tests that fail each other — measured on
    /// 2026-11-04, when `the_window_takes_the_keyboard` ran beside
    /// `a_focus_loss_under_a_hidden_window_opens_nothing`'s shown window
    /// and the foreground was the other test's window. The tests that
    /// show one take the lock; the rest only make windows, and a window
    /// nobody shows is not on the screen to be contended for.
    ///
    /// The lock is a spin: the crate has no `std` outside its tests, and
    /// the sections it guards are a handful of platform calls.
    static SCREEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

    /// Hold the screen for as long as the guard lives.
    struct Screen;

    impl Screen {
        fn take() -> Screen {
            while SCREEN
                .compare_exchange(
                    false,
                    true,
                    core::sync::atomic::Ordering::Acquire,
                    core::sync::atomic::Ordering::Relaxed,
                )
                .is_err()
            {
                core::hint::spin_loop();
            }
            Screen
        }
    }

    impl Drop for Screen {
        fn drop(&mut self) {
            SCREEN.store(false, core::sync::atomic::Ordering::Release);
        }
    }

    /// A message of the pointer, at a place.
    fn pointer_message(message: UINT, x: i32, y: i32, word: usize) -> MSG {
        MSG {
            hwnd: core::ptr::null_mut(),
            message,
            wParam: word,
            lParam: ((y as u16 as usize) << 16 | x as u16 as usize) as LPARAM,
            time: 0,
            pt: POINT { x, y },
        }
    }

    /// The pointer's messages are the mouse's events, in the model's units
    /// and with the wheel's sign turned; anything else is not the mouse.
    #[test]
    fn the_pointers_messages_are_the_mouses_events() {
        let mut leftover = 0;
        let at = |message: UINT, scale: u32, leftover: &mut i32| {
            mouse_event(message, 0, 0x0030_0040, scale, leftover)
        };
        // A client point of (64, 48) device pixels is (32, 24) model units
        // on a screen at twice the scale.
        assert_eq!(
            at(WM_LBUTTONDOWN, 200, &mut leftover),
            Some(Mouse::Click { x: 32, y: 24 })
        );
        assert_eq!(
            at(WM_LBUTTONDBLCLK, 200, &mut leftover),
            Some(Mouse::DoubleClick { x: 32, y: 24 })
        );
        // A point left of or above the window's corner is the edge: the
        // halves are signed and a negative one is not 65 000 units away.
        let off = pointer_message(WM_LBUTTONDOWN, -3, -3, 0);
        assert_eq!(
            mouse_event(off.message, off.wParam, off.lParam, 100, &mut leftover),
            Some(Mouse::Click { x: 0, y: 0 })
        );
        assert_eq!(
            at(WM_SIZE, 200, &mut leftover),
            None,
            "a resize is not the mouse"
        );
    }

    /// The wheel's sign is turned once, and a notch it did not finish is
    /// kept until it does.
    #[test]
    fn the_wheel_counts_notches_down_the_list_and_keeps_what_is_left() {
        let mut leftover = 0;
        let turn = |turned: i16, leftover: &mut i32| {
            mouse_event(
                WM_MOUSEWHEEL,
                (turned as u16 as usize) << 16,
                0,
                100,
                leftover,
            )
        };
        // A turn away from the user is the platform's negative, and the
        // list's positive.
        assert_eq!(turn(-120, &mut leftover), Some(Mouse::Wheel(1)));
        assert_eq!(turn(120, &mut leftover), Some(Mouse::Wheel(-1)));
        assert_eq!(turn(-360, &mut leftover), Some(Mouse::Wheel(3)));
        // A wheel that reports a notch in pieces.
        assert_eq!(turn(-40, &mut leftover), None, "not a notch yet");
        assert_eq!(turn(-40, &mut leftover), None);
        assert_eq!(turn(-40, &mut leftover), Some(Mouse::Wheel(1)));
        assert_eq!(leftover, 0, "and nothing is left over");
        assert_eq!(turn(0, &mut leftover), None);
    }

    /// A message with one key in it.
    fn key_message(vk: u32) -> MSG {
        MSG {
            hwnd: core::ptr::null_mut(),
            message: WM_KEYDOWN,
            wParam: vk as WPARAM,
            lParam: 0,
            time: 0,
            pt: POINT { x: 0, y: 0 },
        }
    }

    /// Ctrl+V is the paste, and only with the Control: the letter on its
    /// own is a letter, and a launcher that pasted the clipboard every
    /// time the user typed a "v" would be a launcher nobody could type
    /// in.
    #[test]
    fn the_paste_needs_the_control() {
        let msg = key_message(b'V' as u32);
        assert_eq!(translate_key(&msg, true, false, false), Some(Key::CtrlV));
        assert_eq!(translate_key(&msg, false, false, false), None);
    }

    /// Plain Enter opens, Ctrl+Enter opens/submits, Shift+Enter expands input,
    /// Alt+Enter runs alternative submit, and Ctrl+Alt+Enter is nothing.
    #[test]
    fn enter_is_plain_shifted_and_nothing_with_control_or_alt() {
        let msg = key_message(VK_RETURN);
        assert_eq!(translate_key(&msg, false, false, false), Some(Key::Enter));
        assert_eq!(
            translate_key(&msg, false, true, false),
            Some(Key::ShiftEnter)
        );
        assert_eq!(
            translate_key(&msg, true, false, false),
            Some(Key::CtrlEnter)
        );
        assert_eq!(translate_key(&msg, true, true, false), Some(Key::CtrlEnter));
        assert_eq!(translate_key(&msg, false, false, true), Some(Key::AltEnter));
        assert_eq!(translate_key(&msg, false, true, true), Some(Key::AltEnter));
        assert_eq!(translate_key(&msg, true, false, true), None);
    }

    #[test]
    fn qol_navigation_and_mode_keys_translate() {
        assert_eq!(
            translate_key(&key_message(VK_UP), false, true, false),
            Some(Key::ShiftUp)
        );
        assert_eq!(
            translate_key(&key_message(VK_DOWN), false, true, false),
            Some(Key::ShiftDown)
        );
        assert_eq!(
            translate_key(&key_message(b'M' as u32), false, false, true),
            Some(Key::AltM)
        );
        assert_eq!(
            translate_key(&key_message(b'P' as u32), false, false, true),
            Some(Key::AltP)
        );
        assert_eq!(
            translate_key(&key_message(0x20), true, false, false),
            Some(Key::CtrlSpace)
        );
    }

    /// Ctrl+C is the copy, and it is the same shape: the Control decides.
    #[test]
    fn the_copy_needs_the_control() {
        let msg = key_message(b'C' as u32);
        assert_eq!(translate_key(&msg, true, false, false), Some(Key::CtrlC));
        assert_eq!(translate_key(&msg, false, false, false), None);
    }

    /// Ctrl+A and Ctrl+E are the caret's home and end, and Ctrl with the
    /// arrows is the walk by words; alone, the letters and the arrows are
    /// a character and a one-step move.
    #[test]
    fn the_control_letters_and_arrows_are_the_caret_s_keys() {
        assert_eq!(
            translate_key(&key_message(b'A' as u32), true, false, false),
            Some(Key::CtrlA)
        );
        assert_eq!(
            translate_key(&key_message(b'E' as u32), true, false, false),
            Some(Key::CtrlE)
        );
        assert_eq!(
            translate_key(&key_message(b'A' as u32), false, false, false),
            None
        );
        assert_eq!(
            translate_key(&key_message(b'E' as u32), false, false, false),
            None
        );
        assert_eq!(
            translate_key(&key_message(VK_LEFT), true, false, false),
            Some(Key::CtrlLeft)
        );
        assert_eq!(
            translate_key(&key_message(VK_RIGHT), true, false, false),
            Some(Key::CtrlRight)
        );
        assert_eq!(
            translate_key(&key_message(VK_LEFT), false, false, false),
            Some(Key::Left)
        );
        assert_eq!(
            translate_key(&key_message(VK_RIGHT), false, false, false),
            Some(Key::Right)
        );
    }

    /// Ctrl with Up and Down walks the queries the user used; alone, the
    /// arrows move the selection.
    #[test]
    fn the_control_arrows_up_and_down_are_the_history_s_keys() {
        assert_eq!(
            translate_key(&key_message(VK_UP), true, false, false),
            Some(Key::CtrlUp)
        );
        assert_eq!(
            translate_key(&key_message(VK_DOWN), true, false, false),
            Some(Key::CtrlDown)
        );
        assert_eq!(
            translate_key(&key_message(VK_UP), false, false, false),
            Some(Key::Up)
        );
        assert_eq!(
            translate_key(&key_message(VK_DOWN), false, false, false),
            Some(Key::Down)
        );
    }

    /// Ctrl+Backspace and Ctrl+Delete are word deletions; plain ones are not.
    #[test]
    fn the_control_deletions_are_their_own_keys() {
        let back = key_message(VK_BACK);
        assert_eq!(
            translate_key(&back, true, false, false),
            Some(Key::CtrlBackspace)
        );
        assert_eq!(
            translate_key(&back, false, false, false),
            Some(Key::Backspace)
        );
        let delete = key_message(VK_DELETE);
        assert_eq!(
            translate_key(&delete, true, false, false),
            Some(Key::CtrlDelete)
        );
        assert_eq!(
            translate_key(&delete, false, false, false),
            Some(Key::Delete)
        );
    }

    /// Ctrl+PageUp and Ctrl+PageDown are the strip's keys; alone, Page Up
    /// and Page Down still move the list.
    ///
    /// The same shape as every other Control key in this table: the
    /// Control decides, and the key on its own is the key it always was.
    #[test]
    fn the_control_page_keys_are_the_tabs_keys() {
        assert_eq!(
            translate_key(&key_message(VK_PRIOR), true, false, false),
            Some(Key::CtrlPageUp)
        );
        assert_eq!(
            translate_key(&key_message(VK_NEXT), true, false, false),
            Some(Key::CtrlPageDown)
        );
        assert_eq!(
            translate_key(&key_message(VK_PRIOR), false, false, false),
            Some(Key::PageUp)
        );
        assert_eq!(
            translate_key(&key_message(VK_NEXT), false, false, false),
            Some(Key::PageDown)
        );
    }

    /// The five keys the strip's own shortcuts are spelled with, and what
    /// the arms beside them still answer.
    ///
    /// A combination with Control **and** Alt is its own key, and it is
    /// answered before the arm that asks for Control alone: a Ctrl+Alt+Left
    /// that arrived as Ctrl+Left would move the tab instead of the caret.
    #[test]
    fn the_control_alt_and_tab_keys_are_their_own_keys() {
        // Ctrl+Tab is a key of its own, and plain Tab is still the Tab.
        assert_eq!(
            translate_key(&key_message(VK_TAB), true, false, false),
            Some(Key::CtrlTab)
        );
        assert_eq!(
            translate_key(&key_message(VK_TAB), false, false, false),
            Some(Key::Tab)
        );
        assert_eq!(
            translate_key(&key_message(VK_TAB), false, true, false),
            Some(Key::ShiftTab)
        );
        assert_eq!(
            translate_key(&key_message(b'F' as u32), true, false, false),
            Some(Key::CtrlF)
        );
        // Ctrl+Alt with the arrows, and the Ctrl-only arrows behind them.
        assert_eq!(
            translate_key(&key_message(VK_LEFT), true, false, true),
            Some(Key::CtrlAltLeft)
        );
        assert_eq!(
            translate_key(&key_message(VK_RIGHT), true, false, true),
            Some(Key::CtrlAltRight)
        );
        assert_eq!(
            translate_key(&key_message(VK_LEFT), true, false, false),
            Some(Key::CtrlLeft)
        );
        assert_eq!(
            translate_key(&key_message(VK_RIGHT), true, false, false),
            Some(Key::CtrlRight)
        );
        // Shift with the arrows is neither of them.
        assert_eq!(
            translate_key(&key_message(VK_LEFT), false, true, false),
            Some(Key::ShiftLeft)
        );
        assert_eq!(
            translate_key(&key_message(VK_RIGHT), false, true, false),
            Some(Key::ShiftRight)
        );
        // Ctrl+N, spelled like every other Ctrl+letter here.
        assert_eq!(
            translate_key(&key_message(b'N' as u32), true, false, false),
            Some(Key::CtrlN)
        );
        assert_eq!(
            translate_key(&key_message(b'N' as u32), false, false, false),
            None,
            "the letter on its own is a letter"
        );
        // Ctrl+Alt+Delete, and the Ctrl-only deletion behind it.
        assert_eq!(
            translate_key(&key_message(VK_DELETE), true, false, true),
            Some(Key::CtrlAltDelete)
        );
        assert_eq!(
            translate_key(&key_message(VK_DELETE), true, false, false),
            Some(Key::CtrlDelete)
        );
        assert_eq!(
            translate_key(&key_message(VK_DELETE), false, false, false),
            Some(Key::Delete)
        );
    }

    /// A press on a tab is a tab, and a press anywhere else is not.
    ///
    /// The window asks the strip **before** the field, so this is the
    /// function the press goes through first: a press that is not on a tab
    /// answers `None` and the field is asked exactly as it was before the
    /// strip existed.
    #[test]
    fn a_press_on_a_tab_is_a_tab() {
        let view = View {
            tabs: alloc::vec!["all".to_string(), "pdf".to_string()],
            active_tab: 0,
            ..View::default()
        };
        let fonts = Fonts::new(SCALE_PERCENT);
        let hdc = unsafe { GetDC(core::ptr::null_mut()) };
        assert!(!hdc.is_null(), "the platform has a screen to draw on");
        let layout = paint::model_of(&view).scaled(SCALE_PERCENT);
        let rects = paint::tab_rects(hdc, &fonts, &view, &layout, SCALE_PERCENT);
        assert_eq!(rects.len(), 2, "both tabs are laid out");

        let press = |x: i32, y: i32| tab_press(hdc, &fonts, &view, SCALE_PERCENT, x, y);
        for (i, rect) in rects.iter().enumerate() {
            assert_eq!(
                press(rect.left + rect.width / 2, rect.top + rect.height / 2),
                Some(Mouse::Tab { index: i }),
                "a press on tab {i}"
            );
        }
        // The field is under the strip, and a press in it is not a tab.
        let field_top = layout.input_top() as i32;
        assert_eq!(
            press(rects[0].left + 2, field_top + 2),
            None,
            "a press in the field is the field's"
        );
        // Nor is a press above the strip, which is the grip's own place.
        assert_eq!(press(rects[0].left + 2, rects[0].top - 1), None);

        unsafe { ReleaseDC(core::ptr::null_mut(), hdc) };
    }

    /// A view with a single tab has no strip, so no press in it is a tab.
    #[test]
    fn a_press_is_not_a_tab_when_there_is_no_strip() {
        let view = View {
            tabs: alloc::vec!["all".to_string()],
            ..View::default()
        };
        let fonts = Fonts::new(SCALE_PERCENT);
        let hdc = unsafe { GetDC(core::ptr::null_mut()) };
        assert!(!hdc.is_null(), "the platform has a screen to draw on");
        for x in 0..600 {
            for y in 0..120 {
                assert_eq!(
                    tab_press(hdc, &fonts, &view, SCALE_PERCENT, x, y),
                    None,
                    "({x}, {y})"
                );
            }
        }
        unsafe { ReleaseDC(core::ptr::null_mut(), hdc) };
    }

    /// A press on the `+` is the dialog, and a press anywhere else is not.
    ///
    /// The `+` is asked before the tabs and before the field, so this is
    /// the first question the press goes through: a press that is on
    /// neither it nor a tab answers `None`, and the field is asked exactly
    /// as it was before the strip existed.
    #[test]
    fn a_press_on_the_plus_is_the_new_tab() {
        let view = View {
            tabs: alloc::vec!["all".to_string(), "pdf".to_string()],
            active_tab: 0,
            ..View::default()
        };
        let fonts = Fonts::new(SCALE_PERCENT);
        let hdc = unsafe { GetDC(core::ptr::null_mut()) };
        assert!(!hdc.is_null(), "the platform has a screen to draw on");
        let layout = paint::model_of(&view).scaled(SCALE_PERCENT);
        let rects = paint::tab_rects(hdc, &fonts, &view, &layout, SCALE_PERCENT);
        let plus = paint::new_tab_rect(&layout).expect("the strip is drawn, so the + is");

        let press = |x: i32, y: i32| tab_press(hdc, &fonts, &view, SCALE_PERCENT, x, y);
        let y = plus.top + plus.height / 2;
        assert_eq!(
            press(plus.left, y),
            Some(Mouse::NewTab),
            "the first pixel of the +"
        );
        assert_eq!(
            press(plus.left + plus.width / 2, y),
            Some(Mouse::NewTab),
            "the middle of the +"
        );
        assert_eq!(
            press(plus.left + plus.width - 1, y),
            Some(Mouse::NewTab),
            "the last pixel of the +"
        );

        // Just left of it, above it and below it: on nothing at all.
        assert_eq!(press(plus.left - 1, y), None, "left of the +");
        assert_eq!(press(plus.left + 1, plus.top - 1), None, "above the +");
        assert_eq!(
            press(plus.left + 1, plus.top + plus.height),
            None,
            "below the +"
        );

        // Between the last tab and the `+`: the tabs end before it does, so
        // the room between them is on nothing.
        let last = rects[rects.len() - 1];
        assert!(
            last.left + last.width < plus.left,
            "the tabs end before the +: {} against {}",
            last.left + last.width,
            plus.left
        );
        assert_eq!(
            press((last.left + last.width + plus.left) / 2, y),
            None,
            "between the last tab and the +"
        );

        // And the tabs are still the tabs'.
        for (i, rect) in rects.iter().enumerate() {
            assert_eq!(
                press(rect.left + rect.width / 2, rect.top + rect.height / 2),
                Some(Mouse::Tab { index: i }),
                "a press on tab {i}"
            );
        }

        unsafe { ReleaseDC(core::ptr::null_mut(), hdc) };
    }

    /// A view with a single tab has no strip, so no press in it opens the
    /// dialog: the `+` is drawn only where the strip is.
    #[test]
    fn a_press_is_not_the_plus_when_there_is_no_strip() {
        let view = View {
            tabs: alloc::vec!["all".to_string()],
            ..View::default()
        };
        let fonts = Fonts::new(SCALE_PERCENT);
        let hdc = unsafe { GetDC(core::ptr::null_mut()) };
        assert!(!hdc.is_null(), "the platform has a screen to draw on");
        let layout = paint::model_of(&view).scaled(SCALE_PERCENT);
        assert_eq!(paint::new_tab_rect(&layout), None, "one tab is not a strip");
        for x in 0..600 {
            for y in 0..120 {
                assert_ne!(
                    tab_press(hdc, &fonts, &view, SCALE_PERCENT, x, y),
                    Some(Mouse::NewTab),
                    "({x}, {y})"
                );
            }
        }
        unsafe { ReleaseDC(core::ptr::null_mut(), hdc) };
    }

    /// A press with Control and Alt on a tab starts a drag of it.
    ///
    /// The strip owns the press and answers nothing, so the tab is not
    /// selected and the field is never asked — a drag of a tab is not a
    /// drag of the text under it. While the drag runs, a motion over a tab
    /// answers the tab under the pointer, a motion over no tab answers
    /// nothing, and the button coming up ends it.
    #[test]
    fn a_press_with_control_and_alt_on_a_tab_starts_a_drag_of_it() {
        let view = View {
            tabs: alloc::vec!["all".to_string(), "pdf".to_string(), "code".to_string()],
            active_tab: 0,
            ..View::default()
        };
        let fonts = Fonts::new(SCALE_PERCENT);
        let hdc = unsafe { GetDC(core::ptr::null_mut()) };
        assert!(!hdc.is_null(), "the platform has a screen to draw on");
        let layout = paint::model_of(&view).scaled(SCALE_PERCENT);
        let rects = paint::tab_rects(hdc, &fonts, &view, &layout, SCALE_PERCENT);
        assert_eq!(rects.len(), 3, "every tab is laid out");
        let middle = |i: usize| {
            (
                rects[i].left + rects[i].width / 2,
                rects[i].top + rects[i].height / 2,
            )
        };
        // What the window measures for a message at a point: the press it
        // would be, and the tab under it.
        let at = |x: i32, y: i32| {
            (
                tab_press(hdc, &fonts, &view, SCALE_PERCENT, x, y),
                paint::tab_at(hdc, &fonts, &view, SCALE_PERCENT, x, y),
            )
        };

        let mut drag = None;
        // The press on the second tab, with Control and Alt down.
        let (press, under) = at(middle(1).0, middle(1).1);
        assert_eq!(press, Some(Mouse::Tab { index: 1 }));
        assert_eq!(
            strip_event(&mut drag, WM_LBUTTONDOWN, true, press, under),
            Strip::Own,
            "the press answers nothing: the tab is not selected"
        );
        assert_eq!(drag, Some(1), "and the drag started on the tab pressed");

        // A motion over the first tab, and over the third: from the tab
        // that was pressed to the tab under the pointer.
        let (_, under) = at(middle(0).0, middle(0).1);
        assert_eq!(
            strip_event(&mut drag, WM_MOUSEMOVE, true, None, under),
            Strip::Event(Mouse::TabDrag { from: 1, to: 0 })
        );
        let (_, under) = at(middle(2).0, middle(2).1);
        assert_eq!(
            strip_event(&mut drag, WM_MOUSEMOVE, true, None, under),
            Strip::Event(Mouse::TabDrag { from: 1, to: 2 })
        );

        // A motion over no tab answers nothing, and the field is not asked
        // for it: the drag is still the strip's.
        let field_top = layout.input_top() as i32;
        let (press, under) = at(rects[0].left + 2, field_top + 2);
        assert_eq!(press, None, "the field is not on the strip");
        assert_eq!(under, None, "and it is not a tab");
        assert_eq!(
            strip_event(&mut drag, WM_MOUSEMOVE, true, None, under),
            Strip::Own
        );
        assert_eq!(drag, Some(1), "the drag is still running");

        // The button coming up ends it.
        assert_eq!(
            strip_event(&mut drag, WM_LBUTTONUP, true, None, None),
            Strip::Own
        );
        assert_eq!(drag, None, "the drag is over");
        // And a motion after it is not a drag of anything: the strip passes
        // it, as it passed every motion before the strip could be dragged.
        let (_, under) = at(middle(0).0, middle(0).1);
        assert_eq!(
            strip_event(&mut drag, WM_MOUSEMOVE, true, None, under),
            Strip::Pass
        );

        unsafe { ReleaseDC(core::ptr::null_mut(), hdc) };
    }

    /// A press without Control and Alt is the press it always was, and so
    /// is a press with them that is not on a tab.
    #[test]
    fn a_press_without_control_and_alt_is_the_press_it_always_was() {
        let view = View {
            tabs: alloc::vec!["all".to_string(), "pdf".to_string()],
            active_tab: 0,
            ..View::default()
        };
        let fonts = Fonts::new(SCALE_PERCENT);
        let hdc = unsafe { GetDC(core::ptr::null_mut()) };
        assert!(!hdc.is_null(), "the platform has a screen to draw on");
        let layout = paint::model_of(&view).scaled(SCALE_PERCENT);
        let rects = paint::tab_rects(hdc, &fonts, &view, &layout, SCALE_PERCENT);
        let plus = paint::new_tab_rect(&layout).expect("the strip is drawn, so the + is");
        let at = |x: i32, y: i32| {
            (
                tab_press(hdc, &fonts, &view, SCALE_PERCENT, x, y),
                paint::tab_at(hdc, &fonts, &view, SCALE_PERCENT, x, y),
            )
        };

        let mut drag = None;
        // The same tab, without the modifiers: the tab is selected and no
        // drag of it starts.
        let (press, under) = at(
            rects[1].left + rects[1].width / 2,
            rects[1].top + rects[1].height / 2,
        );
        assert_eq!(
            strip_event(&mut drag, WM_LBUTTONDOWN, false, press, under),
            Strip::Event(Mouse::Tab { index: 1 })
        );
        assert_eq!(drag, None, "no drag of a tab started");

        // The `+`, with Control and Alt down: still the dialog.
        let (press, under) = at(plus.left + plus.width / 2, plus.top + plus.height / 2);
        assert_eq!(press, Some(Mouse::NewTab));
        assert_eq!(
            strip_event(&mut drag, WM_LBUTTONDOWN, true, press, under),
            Strip::Event(Mouse::NewTab)
        );
        assert_eq!(drag, None);

        // The field, with Control and Alt down: the strip passes it, and
        // the window asks the field what it always did.
        let field_top = layout.input_top() as i32;
        let (press, under) = at(rects[0].left + 2, field_top + 2);
        assert_eq!(press, None);
        assert_eq!(
            strip_event(&mut drag, WM_LBUTTONDOWN, true, press, under),
            Strip::Pass
        );
        assert_eq!(drag, None, "a press in the field drags no tab");

        unsafe { ReleaseDC(core::ptr::null_mut(), hdc) };
    }

    /// A right-button press is the context menu over the field, and
    /// nothing anywhere else.
    #[test]
    fn a_right_click_is_the_context_menu_only_over_the_field() {
        let view = View {
            tabs: alloc::vec!["all".to_string(), "pdf".to_string()],
            rows: alloc::vec![Row::new("C:/a/one.txt".to_string(), 0)],
            active_tab: 0,
            ..View::default()
        };
        let fonts = Fonts::new(SCALE_PERCENT);
        let hdc = unsafe { GetDC(core::ptr::null_mut()) };
        assert!(!hdc.is_null(), "the platform has a screen to draw on");
        let layout = paint::model_of(&view).scaled(SCALE_PERCENT);
        let rects = paint::tab_rects(hdc, &fonts, &view, &layout, SCALE_PERCENT);
        let plus = paint::new_tab_rect(&layout).expect("the strip is drawn, so the + is");
        // The band the last frame measured: the field's own numbers, at
        // this screen's scale.
        let field = paint::Field {
            text_left: layout.content_left() as i32,
            room: layout.content_width() as i32,
            top: layout.input_top() as i32,
            bottom: (layout.input_top() + layout.input_height) as i32,
            ..paint::Field::default()
        };
        let press = |x: i32, y: i32| context_press(&view, field, SCALE_PERCENT, x, y);
        let left = layout.content_left() as i32;
        let right = left + layout.content_width() as i32;
        let middle_y = (field.top + field.bottom) / 2;

        // Inside the field: its first pixel, its middle and its last.
        assert_eq!(press(left, field.top), Some(Mouse::Context), "the corner");
        assert_eq!(
            press((left + right) / 2, middle_y),
            Some(Mouse::Context),
            "the middle"
        );
        assert_eq!(
            press(right - 1, field.bottom - 1),
            Some(Mouse::Context),
            "the far corner"
        );

        // On the strip, on a tab and on the `+`: nothing at all.
        for (i, rect) in rects.iter().enumerate() {
            assert_eq!(
                press(rect.left + rect.width / 2, rect.top + rect.height / 2),
                None,
                "a right click on tab {i}"
            );
        }
        assert_eq!(
            press(plus.left + plus.width / 2, plus.top + plus.height / 2),
            None,
            "a right click on the +"
        );
        // On a row, under the field.
        let row_top = layout.row_top(0) as i32;
        assert!(
            row_top >= field.bottom,
            "the rows are under the field: {row_top} against {}",
            field.bottom
        );
        assert_eq!(press(left + 2, row_top + 2), None, "a right click on a row");
        // The first pixel under the field, and the first left of its
        // content: the edge of the band, not the band.
        assert_eq!(press(left + 2, field.bottom), None, "under the field");
        assert_eq!(press(left - 1, middle_y), None, "left of the field");
        // And outside the window, where the halves are negative.
        assert_eq!(press(-3, -3), None, "outside the window");

        unsafe { ReleaseDC(core::ptr::null_mut(), hdc) };
    }

    /// A press on the star mark of a row is `Mouse::Star`, and a press one
    /// pixel outside it is the press it always was.
    ///
    /// The mark is asked before the strip, before the `+`, before the field
    /// and before the row itself, so this is the first question a press
    /// goes through; a press that is on no mark answers `None` and every
    /// other question is asked exactly as it was before the mark existed.
    #[test]
    fn a_press_on_the_star_mark_is_the_star_and_a_press_beside_it_is_not() {
        let view = View {
            rows: alloc::vec![
                Row::new("C:/a/one.txt".to_string(), 0).with_starred(true),
                Row::new("C:/a/two.txt".to_string(), 0),
            ],
            ..View::default()
        };
        let mark = |index: u32| {
            paint::star_rect(&view, index as usize, SCALE_PERCENT)
                .expect("the row has room for a mark")
        };
        let press = |x: i32, y: i32| star_press(&view, SCALE_PERCENT, x, y);

        for index in 0..2u32 {
            let rect = mark(index);
            assert_eq!(
                press(rect.left, rect.top),
                Some(Mouse::Star {
                    index: index as usize
                }),
                "the first pixel of the mark of row {index}"
            );
            assert_eq!(
                press(rect.left + rect.width / 2, rect.top + rect.height / 2),
                Some(Mouse::Star {
                    index: index as usize
                }),
                "the middle of it"
            );
            assert_eq!(
                press(rect.left + rect.width - 1, rect.top + rect.height - 1),
                Some(Mouse::Star {
                    index: index as usize
                }),
                "and its last pixel"
            );
        }

        // One pixel outside it: not a mark, and the press is the click the
        // window has always answered.
        let rect = mark(0);
        let mut leftover = 0;
        for (x, y) in [
            (rect.left - 1, rect.top + rect.height / 2),
            (rect.left + rect.width, rect.top + rect.height / 2),
            (rect.left, rect.top - 1),
            (rect.left, rect.top + rect.height),
        ] {
            assert_eq!(press(x, y), None, "({x}, {y}) is on no mark");
            let message = pointer_message(WM_LBUTTONDOWN, x, y, 0);
            assert_eq!(
                mouse_event(
                    message.message,
                    message.wParam,
                    message.lParam,
                    SCALE_PERCENT,
                    &mut leftover
                ),
                Some(Mouse::Click {
                    x: x as u32,
                    y: y as u32
                }),
                "so the press is the click it always was"
            );
        }
        // A list with no rows has no mark to press.
        let empty = View::default();
        assert_eq!(
            star_press(&empty, SCALE_PERCENT, rect.left, rect.top),
            None,
            "an empty list has no mark"
        );
    }

    /// The DEL that comes with Ctrl+Backspace is not a character.
    #[test]
    fn the_delete_character_is_not_text() {
        assert_eq!(translate_char(0x7f, None), (None, None));
    }

    /// The tab is a key, not a character.
    ///
    /// The key event already carries it, and the control character that
    /// comes with it would put a tab inside the query -- and Ctrl+I, which
    /// is the same control character, would do the same.
    #[test]
    fn the_tab_is_not_a_character() {
        assert_eq!(translate_char(0x09, None).0, None);
        // A letter is still a letter.
        assert_eq!(translate_char('a' as u16, None).0, Some(Key::Char('a')));
    }

    /// A character outside the Basic Multilingual Plane is two messages
    /// and one character.
    ///
    /// The platform sends it as a high surrogate and then a low one, and
    /// a window that reads each message on its own drops both: a
    /// surrogate is not a scalar value, and the field does not move
    /// while the user types an emoji.
    #[test]
    fn a_character_outside_the_bmp_is_one_character() {
        // U+1D54F is 𝕏, and the platform sends it as the high
        // surrogate 0xD835 and then the low one, 0xDD4F.
        let (high, low) = (0xD835u16, 0xDD4Fu16);
        assert_eq!(char::from_u32(0x1D54F), Some('\u{1D54F}'));
        // The first message: the half is kept, and it is not a
        // character yet.
        let (key, pending) = translate_char(high, None);
        assert_eq!(key, None);
        assert_eq!(pending, Some(high));
        // The second message: the two halves are one character.
        let (key, pending) = translate_char(low, pending);
        assert_eq!(key, Some(Key::Char('\u{1D54F}')));
        assert_eq!(pending, None, "and the half is gone");
    }

    /// A half that never gets its other half is dropped.
    ///
    /// The next character is a whole one: the half does not join it, and
    /// the field gets what the user typed.
    #[test]
    fn a_half_character_is_dropped() {
        let (key, pending) = translate_char(0xD835, None);
        assert_eq!(key, None);
        assert_eq!(pending, Some(0xD835));
        let (key, pending) = translate_char('a' as u16, pending);
        assert_eq!(key, Some(Key::Char('a')));
        assert_eq!(pending, None);
    }

    /// A low surrogate with no half before it is not a character.
    #[test]
    fn a_low_surrogate_alone_is_not_a_character() {
        let (key, pending) = translate_char(0xDD4F, None);
        assert_eq!(key, None);
        assert_eq!(pending, None);
    }

    /// So the window believes in a blur, the platform has to say there is
    /// one: the accent's own answer is not that answer.
    #[test]
    fn only_a_real_backdrop_is_a_backdrop() {
        assert!(
            !backdrop_is_there(DWMSBT_AUTO),
            "the system deciding is not a blur"
        );
        assert!(
            !backdrop_is_there(DWMSBT_NONE),
            "nothing behind the window is not a blur"
        );
        assert!(backdrop_is_there(DWMSBT_MAIN_WINDOW), "Mica is a backdrop");
        assert!(
            backdrop_is_there(DWMSBT_TRANSIENT_WINDOW),
            "Acrylic is a backdrop"
        );
        assert!(
            backdrop_is_there(DWMSBT_TABBED_WINDOW),
            "the tab's Mica is a backdrop"
        );
    }
    use super::*;

    /// The window class carries the shared standard arrow.
    ///
    /// A class with no cursor leaves whatever cursor was last set, and a
    /// busy one lingered over the launcher after an index build.
    #[test]
    fn the_class_carries_the_standard_arrow() {
        register_class().expect("the class registers");
        let arrow = unsafe { LoadCursorW(core::ptr::null_mut(), IDC_ARROW) };
        assert!(!arrow.is_null(), "the platform has a standard arrow");
        let mut wc: WNDCLASSEXW = unsafe { core::mem::zeroed() };
        wc.cbSize = core::mem::size_of::<WNDCLASSEXW>() as u32;
        let found = unsafe {
            GetClassInfoExW(
                GetModuleHandleW(core::ptr::null()),
                CLASS_NAME.as_ptr(),
                &mut wc,
            )
        };
        assert_ne!(found, 0, "the class is registered");
        assert_eq!(wc.hCursor, arrow, "the class cursor is the shared arrow");
    }

    /// The presented region is the part of the layer the picture covers.
    ///
    /// The picture is normally the larger of the two, because the window
    /// was clipped to the work area; a picture that came out smaller must
    /// not hand its unpainted strip to the compositor. This is the
    /// decision the last painted geometry is used for now — a value
    /// returned by `paint` and read in `present`, not a field written
    /// every frame and read nowhere.
    #[test]
    fn the_picture_covers_the_layer_it_is_presented_on() {
        assert_eq!(covered_layer((600, 480), (600, 480)), (600, 480));
        assert_eq!(covered_layer((600, 480), (800, 600)), (600, 480));
        assert_eq!(covered_layer((600, 480), (500, 480)), (500, 480));
        assert_eq!(covered_layer((600, 480), (600, 400)), (600, 400));
        // A picture with no size leaves nothing to present, not a
        // negative region.
        assert_eq!(covered_layer((600, 480), (-1, -1)), (0, 0));
    }

    /// A 1920 by 1080 screen with a 40-pixel taskbar at the bottom.
    fn area() -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        }
    }

    #[test]
    fn the_window_is_centred_on_the_work_area() {
        let spot = spot_on(area(), 640, 484, DEFAULT_ANCHOR);
        assert_eq!(spot.x, 640, "the window is in the middle of the area");
    }

    #[test]
    fn the_window_sits_in_the_upper_third_of_the_work_area() {
        let spot = spot_on(area(), 640, 484, DEFAULT_ANCHOR);
        assert_eq!(spot.y, 187, "eighteen per cent down the area");
        assert_eq!(spot.height, 484, "the window keeps the height it asked for");
    }

    /// The defaults are the places the window was put before the anchor
    /// existed, to the pixel: the old centring was half of the free
    /// width and the old offset was eighteen per cent of the area, and
    /// five hundred and a thousandth of the area are the same numbers.
    #[test]
    fn the_default_anchor_is_where_the_window_was_put_before_it() {
        let work = area();
        let spot = spot_on(work, 640, 484, DEFAULT_ANCHOR);
        assert_eq!(spot.x, work.left + (1920 - 640) / 2, "centred, exactly");
        assert_eq!(spot.y, work.top + 1040 * 18 / 100, "eighteen per cent down");
    }

    #[test]
    fn the_window_never_falls_outside_the_work_area() {
        let work = area();
        for anchor in [DEFAULT_ANCHOR, (0, 0), (250, 750), (1000, 1000)] {
            for height in [0, 100, 484, 1000, 1040, 2000] {
                let spot = spot_on(work, 640, height, anchor);
                assert!(spot.y >= work.top, "the window starts inside the area");
                assert!(
                    spot.y + spot.height <= work.bottom,
                    "the window ends inside the area"
                );
                assert!(spot.x >= work.left, "the window starts inside the area");
                assert!(
                    spot.x + spot.width <= work.right,
                    "the window ends inside the area"
                );
            }
        }
    }

    #[test]
    fn a_window_taller_than_the_work_area_is_pinned_to_its_top() {
        let work = area();
        let spot = spot_on(work, 640, 2000, DEFAULT_ANCHOR);
        assert_eq!(spot.y, work.top, "the window starts at the top of the area");
        assert_eq!(
            spot.height,
            work.bottom - work.top,
            "and is cut to the height of the area"
        );
    }

    /// A short work area with a non-zero anchor leaves less room than the
    /// whole area, and the model and the picture agree on that room.
    ///
    /// `spot_on` clips the window to the room below the anchor in device
    /// pixels; `work_area_height` hands `rows_that_fit` the same room in
    /// model units. Counted from the whole area the model would ask for
    /// rows a clipped window cannot draw.
    #[test]
    fn a_short_work_area_below_an_offset_keeps_the_rows_in_the_room() {
        // 1080 device pixels at 200% are 540 model units: a short area,
        // a non-zero vertical anchor of 180 permille.
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let anchor = (500, DEFAULT_ANCHOR.1);
        let scale = 200;

        // The picture: `spot_on` clips a tall window to the room below
        // the anchor, in device pixels.
        let spot = spot_on(work, 640, 1000, anchor);
        let offset = (1080 * anchor.1 / 1000) as i32;
        assert_eq!(spot.y, offset, "the window starts at the anchor");
        assert_eq!(
            spot.height,
            1080 - offset,
            "and is clipped to the room below it"
        );

        // The model: the same room, converted to the model's units, and
        // the rows counted in it.
        let room = rows_height(1080, scale, anchor.1);
        assert_eq!(
            room,
            model_pixels(spot.height as u32, scale),
            "model and picture answer the same room"
        );
        let rows = rgy_launcher::app::rows_that_fit(room) as u32;
        let height = Layout::with_rows(rows).height();
        assert!(
            height <= room,
            "the rows fit in the room: {height} <= {room}"
        );

        // The whole area would have asked for a window taller than the
        // clipped one can be.
        let whole = model_pixels(1080, scale);
        let naive_rows = rgy_launcher::app::rows_that_fit(whole);
        let naive = Layout::with_rows(naive_rows as u32).height();
        assert!(
            naive > room,
            "the whole area asks for a clipped window: {naive} > {room}"
        );
    }

    /// The four private messages are four different numbers.
    ///
    /// The compile-time assertion at the top of the module guards the
    /// same fact; this test names the pairs so a collision says which
    /// two messages it was.
    #[test]
    fn the_private_messages_are_all_different() {
        let ids = [
            ("toggle", WM_TOGGLE),
            ("show", WM_SHOW),
            ("wake", WM_WAKE),
            ("tray", crate::tray::WM_TRAY),
        ];
        for (i, (name, id)) in ids.iter().enumerate() {
            for (other, other_id) in ids.iter().skip(i + 1) {
                assert_ne!(*id, *other_id, "{name} and {other} share a message id");
            }
        }
    }

    #[test]
    fn a_monitor_to_the_left_of_the_first_one_has_negative_coordinates() {
        // A monitor to the left of the primary one is at negative
        // coordinates, and the window has to be placed on that monitor
        // and not on the one the primary is.
        let work = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let spot = spot_on(work, 640, 484, DEFAULT_ANCHOR);
        assert_eq!(spot.x, -1280, "the window is centred on that monitor");
        assert_eq!(spot.y, 187);
    }

    /// The anchor's zero is the area's top-left corner.
    ///
    /// The permille is of the room the window does not take, so zero
    /// across is flush with the left edge and zero down is flush with
    /// the top: a launcher pinned to the corner is a launcher the hand
    /// that lives there can reach.
    #[test]
    fn an_anchor_of_zero_is_the_corner() {
        let work = area();
        let spot = spot_on(work, 640, 484, (0, 0));
        assert_eq!(spot.x, work.left, "flush with the left edge");
        assert_eq!(spot.y, work.top, "flush with the top edge");
        assert_eq!(spot.height, 484, "and the window keeps its height");
    }

    /// The anchor's thousand is the area's right edge.
    ///
    /// The permille is of the room the window does not take, so a
    /// thousand across gives the whole of that room to the left of the
    /// window and puts its right edge on the area's own — and not one
    /// pixel past it, which is the contract the cut above keeps.
    #[test]
    fn an_anchor_of_a_thousand_is_the_right_edge() {
        let work = area();
        let spot = spot_on(work, 640, 484, (1000, 180));
        assert_eq!(
            spot.x + spot.width,
            work.right,
            "the window's right edge is the area's right edge"
        );
        assert_eq!(
            spot.x, 1280,
            "and the window is not where the middle puts it"
        );
    }

    /// The anchor the host sets is the anchor the window places at.
    ///
    /// The numbers are clamped to the area: an anchor outside it is an
    /// anchor the window cannot honour without leaving the screen, and
    /// a launcher that honoured it anyway would be half off the desktop.
    #[test]
    fn the_anchor_the_host_sets_is_the_anchor_the_window_keeps() {
        let mut window = Window::new("rgxy-test").expect("the window was made");
        assert_eq!(
            window.anchor, DEFAULT_ANCHOR,
            "the window starts halfway across and eighteen per cent down"
        );
        window.set_anchor(0, 0);
        assert_eq!(window.anchor, (0, 0), "the corner");
        window.set_anchor(1000, 1000);
        assert_eq!(window.anchor, (1000, 1000), "the far corner");
        window.set_anchor(1001, 5000);
        assert_eq!(
            window.anchor,
            (1000, 1000),
            "an anchor outside the area is clamped to it"
        );
    }

    /// The theme the window is given is the theme it paints in.
    ///
    /// The colours live in the state the procedure reads, so the theme
    /// the host sets is the theme the next paint wears — and the alpha
    /// is clamped to the range a panel is a panel in: below a quarter
    /// the panel is made of nothing, and above 255 the byte cannot
    /// carry it.
    #[test]
    fn the_theme_the_window_is_given_is_the_theme_it_paints_in() {
        let mut window = Window::new("rgxy-test").expect("the window was made");
        assert_eq!(
            window.state().colours,
            paint::Colours::WARM,
            "the window starts in the palette it was drawn in"
        );
        assert_eq!(window.state().panel_alpha, 230, "ninety per cent");
        window.set_colours(Theme::NORD, 200);
        assert_eq!(window.state().colours, paint::Colours::of(&Theme::NORD));
        assert_eq!(window.state().panel_alpha, 200);
        window.set_colours(Theme::WARM, 0);
        assert_eq!(
            window.state().panel_alpha,
            64,
            "an alpha of nothing is a quarter"
        );
        window.set_colours(Theme::WARM, 4000);
        assert_eq!(
            window.state().panel_alpha,
            255,
            "an alpha above opaque is opaque"
        );
    }

    /// The panel's own colour is the theme's own, whatever the theme is.
    ///
    /// The composition reads the picture back and decides which pixels
    /// are the panel: the decision follows the colours the picture was
    /// painted in, and a tolerance pinned to one theme's channels would
    /// treat every other theme's panel as drawing — and paint it opaque,
    /// a window that is a solid rectangle in every theme but one.
    #[test]
    fn the_panel_s_own_colour_is_the_theme_s_own() {
        let warm = paint::Colours::of(&Theme::WARM);
        let light = paint::Colours::of(&Theme::LIGHT);
        // The pixel each panel paints of itself is its own...
        assert!(is_the_panel(
            warm.background_blue,
            warm.background_green,
            warm.background_red,
            &warm
        ));
        assert!(is_the_panel(
            light.background_blue,
            light.background_green,
            light.background_red,
            &light
        ));
        // ...and one theme's panel is the other theme's drawing.
        assert!(!is_the_panel(
            warm.background_blue,
            warm.background_green,
            warm.background_red,
            &light
        ));
        // The tolerance follows the theme it is given: the tolerance's
        // own width away from the panel's colour is still the panel, and
        // one past it is not.
        assert!(is_the_panel(
            warm.background_blue + PANEL_TOLERANCE as u8,
            warm.background_green,
            warm.background_red,
            &warm
        ));
        assert!(!is_the_panel(
            warm.background_blue + PANEL_TOLERANCE as u8 + 1,
            warm.background_green,
            warm.background_red,
            &warm
        ));
    }

    /// The window is the model's size at the screen's scale.
    ///
    /// The model asks for six hundred units and the window is in device
    /// pixels: a screen twice as big gets a window twice as big, and the
    /// text inside it is drawn twice as big.
    #[test]
    fn the_window_is_the_model_s_size_at_the_screen_s_scale() {
        assert_eq!(scale_of(96), SCALE_PERCENT);
        assert_eq!(scale_of(120), SCALE_PERCENT + SCALE_PERCENT / 4);
        assert_eq!(scale_of(144), SCALE_PERCENT + SCALE_PERCENT / 2);
        assert_eq!(scale_of(192), SCALE_PERCENT * 2);
        assert_eq!(device_pixels(600, scale_of(192)), 1200);
        assert_eq!(device_pixels(600, scale_of(96)), 600);
    }

    /// A screen that does not answer is the baseline one.
    #[test]
    fn a_screen_that_does_not_answer_is_the_baseline_one() {
        assert_eq!(scale_of(0), SCALE_PERCENT);
    }

    /// The zoom is the user's half of the scale.
    ///
    /// The screen says how big a unit is on this monitor and the user
    /// says how big it is on this window, and the two multiply: a window
    /// at a hundred and a half on a screen at a hundred is a hundred and
    /// a half, and the window is drawn at that size — the picture, the
    /// fonts and the window's own size together.
    #[test]
    fn the_zoom_composes_with_the_screens_own_scale() {
        let mut window = Window::new("rgxy-test").expect("the window was made");
        let screen = window.scale;
        let before = window.device_size();
        let view = View {
            zoom: rgy_launcher::Zoom::new(150),
            ..View::default()
        };
        window.set_view(view);
        assert_eq!(
            window.scale,
            screen * 150 / 100,
            "the picture is drawn at the screen's scale times the user's zoom"
        );
        let after = window.device_size();
        assert!(
            after.0 > before.0,
            "the window is bigger: {after:?} against {before:?}"
        );
        // And the zoom the window wears is the one the view carried.
        assert_eq!(window.view().zoom.percent(), 150);
    }

    #[test]
    fn a_window_wider_than_the_work_area_starts_at_its_left_edge() {
        // Centred, it would hang over the edge of the screen.
        let work = area();
        let spot = spot_on(work, 2400, 484, DEFAULT_ANCHOR);
        assert_eq!(spot.x, work.left);
    }

    /// The compositor takes the window's own picture.
    ///
    /// A layered window whose picture the compositor refuses shows
    /// nothing at all, and the launcher would be a window the user
    /// cannot see. The question is asked before the window is ever
    /// shown, and this is the answer on the machine the test runs on.
    #[test]
    fn the_compositor_takes_the_window_picture() {
        let window = Window::new("rgxy-test").expect("the window was made");
        assert_eq!(window.compositor(), Compositor::Accepted);
    }

    /// The icon goes into the notification area.
    ///
    /// The window is a tool window on purpose: it is not in the taskbar and
    /// not in the alt-tab list, so the icon in the notification area is the
    /// launcher's face while it waits for the next Control. An icon that
    /// the shell refuses is a launcher with no face, and the refusal is
    /// said out loud here rather than swallowed: the launcher still works
    /// without the icon, and a launcher that is not there is a launcher the
    /// user cannot find.
    #[test]
    fn the_icon_goes_into_the_notification_area() {
        let window = Window::new("rgxy-test").expect("the window was made");
        assert!(
            window.tray_error().is_none(),
            "the notification area refused the icon: {:?}",
            window.tray_error()
        );
    }

    /// The window listens for the shell's broadcast under the shell's own
    /// number, whether or not the icon was taken.
    ///
    /// The number is registered per session and asked for, never written
    /// down: a hard-coded number is a number the shell never sends.
    #[test]
    fn the_taskbar_message_is_the_shell_own() {
        let window = Window::new("rgxy-test").expect("the window was made");
        let name: Vec<u16> = "TaskbarCreated\0".encode_utf16().collect();
        let asked = unsafe { RegisterWindowMessageW(name.as_ptr()) };
        assert_ne!(asked, 0, "the platform registered the message");
        assert_eq!(window.state().taskbar_created, asked);
    }

    /// An icon the shell refused at start-up comes back when the taskbar
    /// is made.
    ///
    /// The launcher can start before the taskbar exists — the logon's
    /// autostart beats explorer to the screen — and the shell refuses the
    /// icon of a window whose notification area is not there yet.
    /// Measured on 2026-12-15: a session whose rgxy started two seconds
    /// before explorer had no icon in the promoted area or the overflow,
    /// and the code had no way back — the refusal was kept, and nothing
    /// tried again for the whole session.
    ///
    /// The refusal is handed in as the tray's creation answer — the
    /// platform's own answer on such a start — and the broadcast is
    /// **sent**, the way the shell sends it: the procedure must keep it
    /// and the pump must answer it. A handler in the dispatch alone would
    /// leave this test red, because a sent message never comes out of the
    /// queue. The retry creates the icon for real: the test passes only
    /// where a notification area exists to take it.
    #[test]
    fn a_refused_icon_comes_back_when_the_taskbar_is_made() {
        let mut window = Window::with_tray("rgxy-test", |_| {
            Err("the notification area refused the icon".to_string())
        })
        .expect("the window was made");
        assert!(window.tray.is_none(), "the icon was refused");
        assert!(window.tray_error().is_some());
        let made = window.state().taskbar_created;
        assert_ne!(made, 0, "the window listens even without an icon");

        unsafe {
            SendMessageW(window.hwnd(), made, 0, 0);
            PostMessageW(window.hwnd(), WM_QUIT, 0, 0);
        }
        window.pump(|_| Control::None).expect("the loop ended");

        assert!(
            window.tray.is_some(),
            "the icon was made when the taskbar came: {:?}",
            window.tray_error()
        );
        assert!(window.tray_error().is_none(), "the refusal is undone");
    }

    /// An icon the shell took is put back when the taskbar is made again.
    ///
    /// The shell forgets the icons it was given when it is made again —
    /// an explorer restart — and the record is put back, not made twice:
    /// the window keeps the one tray it had.
    #[test]
    fn a_taken_icon_is_put_back_when_the_taskbar_is_made() {
        let mut window = Window::new("rgxy-test").expect("the window was made");
        assert!(window.tray.is_some(), "the shell took the icon");
        let made = window.state().taskbar_created;

        unsafe {
            SendMessageW(window.hwnd(), made, 0, 0);
            PostMessageW(window.hwnd(), WM_QUIT, 0, 0);
        }
        window.pump(|_| Control::None).expect("the loop ended");

        assert!(window.tray.is_some(), "the icon is still the window's");
        assert!(window.tray_error().is_none());
    }

    /// The icon's click asks for the window, and so does the double click.
    ///
    /// A double click on the notification area's icon is two clicks, and a
    /// toggle would show the window on the first and hide it on the
    /// second: a window that opens and closes again is a window that is
    /// not there. So the click asks for the window to be **shown**.
    #[test]
    fn the_icons_click_asks_for_the_window() {
        extern crate std;
        let mut window = Window::new("rgxy-test").expect("the window was made");
        let asked: std::cell::RefCell<Vec<Event>> = std::cell::RefCell::new(Vec::new());
        let mut answer = |event: Event| {
            asked.borrow_mut().push(event);
            Control::None
        };

        window.tray_clicked(WM_LBUTTONUP, &mut answer);
        assert_eq!(
            asked.borrow().as_slice(),
            &[Event::Show],
            "the click asks for the window"
        );

        asked.borrow_mut().clear();
        window.tray_clicked(WM_LBUTTONDBLCLK, &mut answer);
        assert_eq!(
            asked.borrow().as_slice(),
            &[Event::Show],
            "the double click asks too"
        );
    }

    /// The icon's menu says what each of its items asks for.
    ///
    /// The menu is the platform's own and it is modal — a test cannot click
    /// an item of it — so the mapping is what a test can hold: Search shows
    /// the window, Settings shows the panel, Quit ends the program. The
    /// settings item is the one a user who has forgotten `>settings` looks
    /// for, and an item that opened the field instead of the panel would be
    /// a menu item that does not do its job.
    #[test]
    fn the_icons_menu_items_ask_for_the_three_things() {
        assert_eq!(menu_event(crate::tray::Command::Search), Event::Show);
        assert_eq!(menu_event(crate::tray::Command::Settings), Event::Settings);
        assert_eq!(menu_event(crate::tray::Command::Quit), Event::Quit);
    }

    #[test]
    fn tray_noise_does_not_clobber_left_or_double_click() {
        let mut slot = None;
        record_tray_click(&mut slot, WM_MOUSEMOVE);
        assert_eq!(slot, None, "mouse move alone is ignored");
        record_tray_click(&mut slot, WM_LBUTTONDBLCLK);
        assert_eq!(slot, Some(WM_LBUTTONDBLCLK));
        record_tray_click(&mut slot, NIN_SELECT);
        assert_eq!(
            slot,
            Some(WM_LBUTTONDBLCLK),
            "NIN_SELECT keeps double-click"
        );
        record_tray_click(&mut slot, WM_MOUSEMOVE);
        assert_eq!(
            slot,
            Some(WM_LBUTTONDBLCLK),
            "mouse move never clobbers click"
        );
        assert!(is_tray_show_message(NIN_SELECT));
        assert!(is_tray_show_message(NIN_KEYSELECT));
        assert!(is_tray_show_message(WM_LBUTTONDBLCLK));
        assert!(is_tray_show_message(WM_LBUTTONUP));
    }

    #[test]
    fn friendliness_shortcuts_translate_on_windows() {
        assert_eq!(
            translate_key(&key_message(VK_OEM_COMMA), true, false, false),
            Some(Key::CtrlComma)
        );
        assert_eq!(
            translate_key(&key_message(VK_OEM_PLUS), true, false, false),
            Some(Key::CtrlPlus)
        );
        assert_eq!(
            translate_key(&key_message(VK_OEM_PLUS), true, true, false),
            Some(Key::CtrlPlus)
        );
        assert_eq!(
            translate_key(&key_message(VK_ADD), true, false, false),
            Some(Key::CtrlPlus)
        );
        assert_eq!(
            translate_key(&key_message(VK_OEM_MINUS), true, false, false),
            Some(Key::CtrlMinus)
        );
        assert_eq!(
            translate_key(&key_message(VK_SUBTRACT), true, false, false),
            Some(Key::CtrlMinus)
        );
        assert_eq!(
            translate_key(&key_message(b'0' as u32), true, false, false),
            Some(Key::CtrlZero)
        );
        assert_eq!(
            translate_key(&key_message(VK_NUMPAD0), true, false, false),
            Some(Key::CtrlZero)
        );
        let mut leftover = 0;
        let ctrl_wheel_up = ((WHEEL_DELTA as u16 as usize) << 16) | MK_CONTROL;
        assert_eq!(
            mouse_event(
                WM_MOUSEWHEEL,
                ctrl_wheel_up,
                0,
                SCALE_PERCENT,
                &mut leftover,
            ),
            Some(Mouse::ZoomWheel(1))
        );
        let ctrl_wheel_down = (((-WHEEL_DELTA) as i16 as u16 as usize) << 16) | MK_CONTROL;
        assert_eq!(
            mouse_event(
                WM_MOUSEWHEEL,
                ctrl_wheel_down,
                0,
                SCALE_PERCENT,
                &mut leftover,
            ),
            Some(Mouse::ZoomWheel(-1))
        );
        assert_eq!(
            translate_key(&key_message(b'T' as u32), true, true, false),
            Some(Key::CtrlShiftT)
        );
        assert_eq!(
            translate_key(&key_message(b'C' as u32), true, true, false),
            Some(Key::CtrlShiftC)
        );
        assert_eq!(
            translate_key(&key_message(b'C' as u32), true, false, true),
            Some(Key::CtrlAltC)
        );
        assert_eq!(
            translate_key(&key_message(b'4' as u32), false, false, true),
            Some(Key::AltDigit(4))
        );
    }

    /// Two windows at once are two windows.
    ///
    /// The class is registered once per process, and two threads that
    /// both find it missing are two threads that both try to register
    /// it: the second one is told the class is already there, and a
    /// class that is already registered is the class the caller wanted.
    /// The window is made by the class's name, so the atom is not needed.
    #[test]
    fn two_windows_at_once_are_two_windows() {
        extern crate std;
        let handles: Vec<_> = (0..8)
            .map(|_| std::thread::spawn(|| Window::new("rgxy-test").is_ok()))
            .collect();
        for handle in handles {
            assert!(
                handle.join().expect("the thread ended"),
                "the window was made"
            );
        }
    }

    /// The window is on the screen.
    ///
    /// The screen capture of this host does not carry the windows that
    /// are put on top of it -- not the ones of this process, and not even
    /// the ones the operating system drew -- so a picture of the screen
    /// cannot answer this. The platform can: a window that is visible,
    /// that the compositor is not cloaking, that is above everything, and
    /// whose bounds the compositor agrees with, is a window the user is
    /// looking at.
    ///
    /// The window is shown without the focus: the test does not take the
    /// keyboard away from whatever the user is doing.
    #[test]
    fn the_window_is_on_the_screen() {
        let window = Window::new("rgxy-test").expect("the window was made");
        let hwnd = window.hwnd();
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        // The platform's own answer: the window is visible, the
        // compositor is not hiding it, and it is where it says it is.
        assert!(window.is_on_the_screen(), "the window is on the screen");

        // And it is above everything.
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        assert_ne!(style & WS_EX_LAYERED, 0, "the window paints its own alpha");
        assert_ne!(style & WS_EX_TOPMOST, 0, "the window is above everything");

        unsafe {
            ShowWindow(hwnd, SW_HIDE);
        }
    }

    /// The second launcher's message shows the window, and does not hide
    /// it when it is already up.
    ///
    /// The product's rule: a start of `rgxy` that finds the launcher
    /// already running asks the window to show itself and leaves, and a
    /// user who typed the command twice is a user asking to *see* the
    /// launcher. A toggle would be the wrong answer: the second start
    /// would hide a window the first one put up.
    #[test]
    fn the_second_launchers_message_shows_the_window() {
        let _screen = Screen::take();
        let mut window = Window::new("rgxy-test").expect("the window was made");
        let hwnd = window.hwnd();
        assert!(!window.is_visible(), "the window starts hidden");

        // The message the second launcher posts, and the window's own
        // dispatch answering it the way the pump does. The queue may hold
        // other messages first — a window that was created and never
        // shown still gets the platform's own — so the pump reads until
        // the message it is looking for has been read.
        fn pump_until(window: &mut Window, want: Event) -> bool {
            for _ in 0..20 {
                let mut msg = MSG {
                    hwnd: core::ptr::null_mut(),
                    message: 0,
                    wParam: 0,
                    lParam: 0,
                    time: 0,
                    pt: POINT { x: 0, y: 0 },
                };
                let got = unsafe { GetMessageW(&mut msg, core::ptr::null_mut(), 0, 0) };
                assert!(got > 0, "the message arrived: got {got}");
                let mut asked = None;
                // The host's own answer: a showing control carrying the
                // frame the window would be given. The test's frame is
                // the default one — the picture is not what this test is
                // about, the message and the showing are.
                let control = window.dispatch(&msg, &mut |event| {
                    asked = Some(event.clone());
                    match event {
                        Event::Show | Event::Toggle => Control::Show(View::default(), 600, 89),
                        _ => Control::None,
                    }
                });
                assert!(window.apply(control), "the window is not done");
                if asked.as_ref() == Some(&want) {
                    return true;
                }
            }
            false
        }

        unsafe {
            PostMessageW(hwnd, WM_SHOW, 0, 0);
        }
        assert!(
            pump_until(&mut window, Event::Show),
            "the message asks for a showing"
        );
        assert!(window.is_visible(), "the window is on the screen");

        // And again: the window is up, and the showing leaves it up.
        unsafe {
            PostMessageW(hwnd, WM_SHOW, 0, 0);
        }
        assert!(
            pump_until(&mut window, Event::Show),
            "the second message asks for a showing too"
        );
        assert!(window.is_visible(), "a showing leaves a shown window up");

        window.hide();
    }

    /// The window is shown with the keyboard.
    ///
    /// The platform refuses `SetForegroundWindow` to a process that is not
    /// the foreground one and did not receive the last input event, and the
    /// launcher is that process: the window is shown without activating the
    /// desktop under it, and the user's last keystroke went to the editor
    /// behind. Without the join the window comes up with the other
    /// application still holding the keyboard, and the user types into the
    /// editor.
    ///
    /// The unit can prove the intent — the window shown last has the
    /// keyboard — and the cross-process half is the live measurement on
    /// `take_the_keyboard`: with Notepad focused, the double-Control hotkey
    /// answered the window to `GetForegroundWindow`.
    #[test]
    fn the_window_takes_the_keyboard() {
        let _screen = Screen::take();
        // The window that had the keyboard is given it back at the end:
        // the suite runs on the machine the user is working on, and a
        // test that leaves the keyboard on a hidden window is a test the
        // user has to find their way out of. It is read before the probe,
        // so the window given back is the user's and not the probe.
        let before = unsafe { GetForegroundWindow() };
        // A session that will not let a window take the foreground cannot
        // answer this question: the CI's windows runner has no user at a
        // keyboard, the platform refuses the call for every window there,
        // and a test that failed on the refusal would say the launcher is
        // broken on a machine where nothing can be foreground. The probe
        // is a window of this test's own, and the test says nothing about
        // a session where the probe cannot take it.
        let mut probe = Window::new("rgxy-test").expect("the probe window was made");
        unsafe {
            ShowWindow(probe.hwnd(), SW_SHOWNOACTIVATE);
            SetForegroundWindow(probe.hwnd());
        }
        let can_take = unsafe { GetForegroundWindow() } == probe.hwnd();
        probe.hide();
        drop(probe);
        if !can_take {
            return;
        }
        let mut first = Window::new("rgxy-test").expect("the window was made");
        let mut second = Window::new("rgxy-test").expect("the second window was made");

        first.show();
        assert_eq!(
            unsafe { GetForegroundWindow() },
            first.hwnd(),
            "the window that is shown has the keyboard"
        );

        // A second showing takes the keyboard from the first: a launcher
        // that comes up under the keyboard is a search box the user
        // cannot type into, and the text lands in the window behind it.
        second.show();
        assert_eq!(
            unsafe { GetForegroundWindow() },
            second.hwnd(),
            "the window shown last has the keyboard"
        );

        first.hide();
        second.hide();
        if unsafe { GetForegroundWindow() } == second.hwnd() {
            unsafe {
                SetForegroundWindow(before);
            }
        }
    }

    /// The user going somewhere else is the window's own news.
    ///
    /// The platform **sends** `WM_ACTIVATEAPP` to every top-level window
    /// of the application when the activation state changes: it is not
    /// posted, so it never comes out of the message queue and the pump
    /// never sees it. The window procedure is the only place it arrives.
    ///
    /// The bug this pins: the pump used to look for the message, and the
    /// message the platform really sends never reached the pump — so the
    /// launcher stayed on the screen when the user clicked into their
    /// editor. A posted message is not the platform's message, and a
    /// probe that posts one proves nothing about the real one.
    #[test]
    fn the_user_going_somewhere_else_is_the_window_s_own_news() {
        let window = Window::new("rgxy-test").expect("the window was made");
        let hwnd = window.hwnd();
        assert!(!window.state().focus_lost, "the user has not gone anywhere");

        // The message the platform sends: the window procedure raises the
        // flag, and the pump gives the answer.
        unsafe {
            PostMessageW(hwnd, WM_ACTIVATEAPP, 0, 0);
        }
        // The message has to be pumped for the window procedure to see it:
        // a posted message waits in the queue.
        let mut msg = MSG {
            hwnd: core::ptr::null_mut(),
            message: 0,
            wParam: 0,
            lParam: 0,
            time: 0,
            pt: POINT { x: 0, y: 0 },
        };
        unsafe {
            let got = GetMessageW(&mut msg, core::ptr::null_mut(), 0, 0);
            assert!(got > 0, "the message arrived");
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        assert!(
            window.state().focus_lost,
            "the user went somewhere else and the window did not hear it"
        );
    }

    /// The window hiding itself is not the user going somewhere else.
    ///
    /// The platform says goodbye to the application when the window goes
    /// away, and answering that goodbye would open the window the user
    /// just closed.
    #[test]
    fn a_window_that_hides_itself_is_not_the_user_going_somewhere_else() {
        let mut window = Window::new("rgxy-test").expect("the window was made");
        let hwnd = window.hwnd();
        window.hide();
        assert!(window.state().hiding, "the window is saying goodbye");

        unsafe {
            PostMessageW(hwnd, WM_ACTIVATEAPP, 0, 0);
        }
        let mut msg = MSG {
            hwnd: core::ptr::null_mut(),
            message: 0,
            wParam: 0,
            lParam: 0,
            time: 0,
            pt: POINT { x: 0, y: 0 },
        };
        unsafe {
            let got = GetMessageW(&mut msg, core::ptr::null_mut(), 0, 0);
            assert!(got > 0, "the message arrived");
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        assert!(
            !window.state().focus_lost,
            "the window opened itself again after the user closed it"
        );
    }

    /// A focus loss under a window that is not on the screen opens
    /// nothing.
    ///
    /// The notification area's own menu puts the window's thread in
    /// front of the user and then drops it — `SetForegroundWindow`
    /// before the menu opens, the deactivation after it closes — and
    /// the deactivation reaches a window that is not on the screen.
    /// Answering it would bring the launcher back up: the user walked
    /// away from a menu, and the launcher opened itself.
    #[test]
    fn a_focus_loss_under_a_hidden_window_opens_nothing() {
        let _screen = Screen::take();
        let mut window = Window::new("rgxy-test").expect("the window was made");
        let hwnd = window.hwnd();
        window.hide();
        assert!(!window.is_visible(), "the window is not on the screen");

        let mut msg = MSG {
            hwnd: core::ptr::null_mut(),
            message: 0,
            wParam: 0,
            lParam: 0,
            time: 0,
            pt: POINT { x: 0, y: 0 },
        };
        // The goodbye of the hide itself is answered first, the way the
        // window procedure answers it: a LATER deactivation is not the
        // window's own.
        unsafe {
            PostMessageW(hwnd, WM_ACTIVATEAPP, 0, 0);
        }
        unsafe {
            let got = GetMessageW(&mut msg, core::ptr::null_mut(), 0, 0);
            assert!(got > 0, "the goodbye arrived");
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        assert!(
            !window.state().focus_lost,
            "the window's own goodbye is not the user going somewhere"
        );

        // The deactivation of the hidden window: the tray menu closing.
        unsafe {
            PostMessageW(hwnd, WM_ACTIVATEAPP, 0, 0);
        }
        unsafe {
            let got = GetMessageW(&mut msg, core::ptr::null_mut(), 0, 0);
            assert!(got > 0, "the deactivation arrived");
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        assert!(
            window.state().focus_lost,
            "the platform said the activation was lost"
        );

        // The pump's answer: no event is asked, the window stays where it
        // is, and the flag does not linger for the next showing.
        let mut asked = 0;
        assert!(
            window.get_out_of_the_way(&mut |_| {
                asked += 1;
                Control::Hide
            }),
            "the window is not done"
        );
        assert_eq!(asked, 0, "a hidden window has nowhere to go: {asked}");
        assert!(
            !window.state().focus_lost,
            "the flag was consumed, not saved for the next showing"
        );

        // The same focus loss under a window that IS on the screen is the
        // user going somewhere, and the host is asked.
        window.show();
        assert!(window.is_visible(), "the window is on the screen");
        window.state_mut().focus_lost = true;
        assert!(
            window.get_out_of_the_way(&mut |_| {
                asked += 1;
                Control::Hide
            }),
            "the window is not done"
        );
        assert_eq!(asked, 1, "the host was asked once: {asked}");
        // The window the test put on the screen goes away with the test:
        // a suite that leaves a window up is a suite that leaves the
        // keyboard on a window nobody is looking at.
        window.hide();
    }

    /// The platform is told that the grip is a caption, and that the rest
    /// of the window is not.
    #[test]
    fn only_the_grip_moves_the_window() {
        const HTCLIENT: LRESULT = 1;
        let window = Window::new("rgxy-test").expect("the window was made");
        let hwnd = window.hwnd();
        let mut rect = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut rect) };
        let picture = placement::picture_width(window.view().width, window.scale);
        let ask = |x: i32, y: i32| {
            let x = (rect.left + x) as u16 as u32;
            let y = (rect.top + y) as u16 as u32;
            let packed = ((y << 16) | x) as LPARAM;
            unsafe { SendMessageW(hwnd, WM_NCHITTEST, 0, packed) }
        };
        let bar = placement::grip_bar(picture, window.scale);
        assert_eq!(ask(picture / 2, bar.top), HTCAPTION);
        let field = Layout::default().scaled(window.scale).input_top() as i32;
        assert_eq!(ask(picture / 2, field + 10), HTCLIENT, "the query field");
        assert_eq!(ask(10, bar.top), HTCLIENT, "beside the grip");
    }

    /// The window speaks English until it is told otherwise.
    ///
    /// The words are in the vocabulary, and the vocabulary's base column
    /// is English: a window that said nothing about its language would
    /// be a window whose words are a guess.
    #[test]
    fn the_window_speaks_english_by_default() {
        let window = Window::new("rgxy-test").expect("the window was made");
        assert_eq!(
            window.view().placeholder,
            Text::for_lang(Lang::English).placeholder
        );
    }

    /// The window speaks the language it is given.
    ///
    /// The launcher was made with Portuguese words on purpose, and the
    /// words are the product's: the window holds the language and asks
    /// the vocabulary for the word it needs.
    #[test]
    fn the_window_speaks_the_language_it_was_given() {
        let window = Window::new("rgxy-test")
            .expect("the window was made")
            .with_lang(Lang::Portuguese);
        assert_eq!(
            window.view().placeholder,
            Text::for_lang(Lang::Portuguese).placeholder
        );
        // And the two languages are not the same word.
        assert_ne!(
            window.view().placeholder,
            Text::for_lang(Lang::English).placeholder
        );
    }

    /// The view the host installs is in the window's language.
    ///
    /// The host owns the rows and the query, and the words are the
    /// window's: a view that carried the placeholder of another
    /// language would put two languages on one screen.
    #[test]
    fn the_view_the_host_installs_is_in_the_windows_language() {
        let mut window = Window::new("rgxy-test")
            .expect("the window was made")
            .with_lang(Lang::Portuguese);
        window.set_view(View {
            placeholder: Text::for_lang(Lang::English).placeholder.to_string(),
            ..View::default()
        });
        assert_eq!(
            window.view().placeholder,
            Text::for_lang(Lang::Portuguese).placeholder
        );
    }

    /// A press with Control and Alt down on an edge starts a drag of the
    /// width and answers nothing: no tab is selected, no dialog opens and no
    /// drag of the field's text starts. A motion asks for the width the drag
    /// makes, and the button coming up ends it.
    #[test]
    fn a_press_with_ctrl_alt_on_an_edge_starts_a_resize() {
        use rgy_launcher::layout::ResizeEdge;
        let mut drag = None;
        assert_eq!(
            edge_state(
                &mut drag,
                WM_LBUTTONDOWN,
                true,
                Some(ResizeEdge::Right),
                1000,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Own,
            "the press answers nothing"
        );
        assert_eq!(
            drag,
            Some(ResizeDrag {
                edge: ResizeEdge::Right,
                start_x: 1000,
                start_width: 600,
                right_edge: 1600,
            }),
            "and the drag is measured from where it started"
        );
        assert_eq!(
            edge_state(
                &mut drag,
                WM_MOUSEMOVE,
                true,
                None,
                1040,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Event(Mouse::Resize { width: 640 }),
            "forty pixels right of where it started is a wider window"
        );
        assert_eq!(
            edge_state(
                &mut drag,
                WM_MOUSEMOVE,
                true,
                None,
                960,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Event(Mouse::Resize { width: 560 }),
            "and forty left of it is a narrower one"
        );
        // A second press while the first is still down is not a new press.
        assert_eq!(
            edge_state(
                &mut drag,
                WM_LBUTTONDOWN,
                true,
                Some(ResizeEdge::Left),
                960,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Own
        );
        // The button coming up ends it, and says so.
        assert_eq!(
            edge_state(
                &mut drag,
                WM_LBUTTONUP,
                true,
                None,
                960,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Event(Mouse::ResizeEnd { across: None })
        );
        assert_eq!(drag, None, "the drag is over");
        // And a motion after it is not a resize of anything.
        assert_eq!(
            edge_state(
                &mut drag,
                WM_MOUSEMOVE,
                true,
                None,
                960,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Pass
        );
    }

    /// The left edge follows the pointer and the right one stays: dragging
    /// the left edge right makes the window narrower, and the right edge it
    /// was measured from is the edge that does not move.
    #[test]
    fn a_left_edge_drag_keeps_the_right_edge() {
        use rgy_launcher::layout::ResizeEdge;
        let mut drag = None;
        assert_eq!(
            edge_state(
                &mut drag,
                WM_LBUTTONDOWN,
                true,
                Some(ResizeEdge::Left),
                1000,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Own
        );
        assert_eq!(
            drag.map(|drag| drag.right_edge),
            Some(1600),
            "the right edge is the one that stays"
        );
        assert_eq!(
            edge_state(
                &mut drag,
                WM_MOUSEMOVE,
                true,
                None,
                1040,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Event(Mouse::Resize { width: 560 }),
            "the left edge moved right, so the window is narrower"
        );
        assert_eq!(
            edge_state(
                &mut drag,
                WM_MOUSEMOVE,
                true,
                None,
                960,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Event(Mouse::Resize { width: 640 }),
            "and left, so it is wider"
        );
    }

    /// A press without Control and Alt, and a press with them that is not on
    /// an edge, is the press it always was.
    #[test]
    fn a_press_that_is_not_an_edge_resize_is_the_press_it_always_was() {
        use rgy_launcher::layout::ResizeEdge;
        let mut drag = None;
        assert_eq!(
            edge_state(
                &mut drag,
                WM_LBUTTONDOWN,
                false,
                Some(ResizeEdge::Right),
                1000,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Pass,
            "without Control and Alt the edge is not a handle"
        );
        assert_eq!(
            edge_state(
                &mut drag,
                WM_LBUTTONDOWN,
                true,
                None,
                1000,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Pass,
            "and with them, a press inside the window is not a resize"
        );
        assert_eq!(drag, None, "no drag started");
    }

    /// The width a drag asks for is the model's own at the screen's scale:
    /// the driver wears it as the window's width and the window multiplies it
    /// back.
    #[test]
    fn the_width_of_a_drag_is_the_model_s_own_at_the_screen_s_scale() {
        use rgy_launcher::layout::ResizeEdge;
        let mut drag = None;
        assert_eq!(
            edge_state(
                &mut drag,
                WM_LBUTTONDOWN,
                true,
                Some(ResizeEdge::Right),
                1000,
                1200,
                2200,
                200,
                true
            ),
            Edge::Own
        );
        assert_eq!(
            edge_state(
                &mut drag,
                WM_MOUSEMOVE,
                true,
                None,
                1080,
                1200,
                2200,
                200,
                true
            ),
            Edge::Event(Mouse::Resize { width: 640 }),
            "1280 device pixels at twice the scale is 640 model units"
        );
    }

    /// A motion with the button **up** ends a drag whose release never came:
    /// the capture can be lost, and a drag that went on would resize the
    /// window under a pointer that is only moving.
    #[test]
    fn a_motion_without_the_button_ends_the_drag() {
        use rgy_launcher::layout::ResizeEdge;
        let mut drag = None;
        assert_eq!(
            edge_state(
                &mut drag,
                WM_LBUTTONDOWN,
                true,
                Some(ResizeEdge::Right),
                1000,
                600,
                1600,
                SCALE_PERCENT,
                true
            ),
            Edge::Own
        );
        assert_eq!(
            edge_state(
                &mut drag,
                WM_MOUSEMOVE,
                true,
                None,
                1040,
                600,
                1600,
                SCALE_PERCENT,
                false
            ),
            Edge::Event(Mouse::ResizeEnd { across: None }),
            "the drag is over, and the driver is told so"
        );
        assert_eq!(drag, None, "and nothing is left running");
        // The motion after it is an ordinary one.
        assert_eq!(
            edge_state(
                &mut drag,
                WM_MOUSEMOVE,
                true,
                None,
                1040,
                600,
                1600,
                SCALE_PERCENT,
                false
            ),
            Edge::Pass
        );
    }

    #[test]
    fn field_editing_shortcuts_and_multi_clicks_decode() {
        assert_eq!(
            translate_key(&key_message(b'X' as u32), true, false, false),
            Some(Key::CtrlX)
        );
        assert_eq!(
            translate_key(&key_message(b'Z' as u32), true, false, false),
            Some(Key::CtrlZ)
        );
        assert_eq!(
            translate_key(&key_message(b'Y' as u32), true, false, false),
            Some(Key::CtrlY)
        );
        assert_eq!(
            translate_key(&key_message(b'Z' as u32), true, true, false),
            Some(Key::CtrlShiftZ)
        );
        assert_eq!(
            translate_key(&key_message(VK_LEFT), true, true, false),
            Some(Key::CtrlShiftLeft)
        );
        assert_eq!(
            translate_key(&key_message(VK_RIGHT), true, true, false),
            Some(Key::CtrlShiftRight)
        );

        let mut last = None;
        assert_eq!(field_press_count(&mut last, 1_000, 20, 30, false), 1);
        assert_eq!(field_press_count(&mut last, 1_200, 22, 31, false), 2);
        assert_eq!(field_press_count(&mut last, 1_400, 21, 30, false), 3);
        assert_eq!(field_press_count(&mut last, 1_500, 21, 30, false), 1);
        assert_eq!(field_press_count(&mut last, 1_650, 21, 30, true), 1);
    }

    #[test]
    fn altgr_ctrl_alt_does_not_fire_ctrl_only_or_ctrl_shift_shortcuts() {
        assert_eq!(
            translate_key(&key_message(b'W' as u32), true, false, true),
            None
        );
        assert_eq!(
            translate_key(&key_message(b'C' as u32), true, true, true),
            Some(Key::CtrlAltC)
        );
        assert_eq!(
            translate_key(&key_message(VK_LEFT), true, false, true),
            Some(Key::CtrlAltLeft)
        );
        assert_ne!(
            translate_key(&key_message(VK_BACK), true, false, true),
            Some(Key::CtrlBackspace)
        );
        assert_eq!(
            translate_key(&key_message(b'A' as u32), true, false, true),
            None
        );
        assert_eq!(
            translate_key(&key_message(b'T' as u32), true, false, true),
            Some(Key::CtrlAltT)
        );
        assert_eq!(
            translate_key(&key_message(b'2' as u32), true, false, false),
            Some(Key::CtrlDigit(2))
        );
        assert_eq!(
            translate_key(&key_message(VK_PRIOR), true, true, false),
            Some(Key::CtrlShiftPageUp)
        );
        assert_eq!(
            translate_key(&key_message(VK_NEXT), true, true, false),
            Some(Key::CtrlShiftPageDown)
        );
    }
}
