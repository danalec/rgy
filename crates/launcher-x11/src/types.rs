// SPDX-License-Identifier: AGPL-3.0-only

//! Shared launcher window types for Linux/X11.

use alloc::string::String;
use alloc::vec::Vec;

use rgy_launcher::latency::Latency;
use rgy_launcher::theme::Theme;
use rgy_launcher::{Action, Mode, Preview, Row};

/// A key, named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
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
    ShiftLeft,
    ShiftRight,
    ShiftHome,
    ShiftEnd,
    CtrlHome,
    CtrlEnd,
    ShiftUp,
    ShiftDown,
    ShiftEnter,
    CtrlEnter,
    AltEnter,
    CtrlC,
    CtrlV,
    CtrlP,
    CtrlK,
    CtrlW,
    CtrlBackspace,
    CtrlDelete,
    CtrlAltDelete,
    CtrlN,
    CtrlF,
    CtrlD,
    CtrlSpace,
    CtrlU,
    CtrlA,
    CtrlE,
    CtrlLeft,
    CtrlRight,
    CtrlAltLeft,
    CtrlAltRight,
    CtrlShiftLeft,
    CtrlShiftRight,
    CtrlX,
    CtrlZ,
    CtrlY,
    CtrlShiftZ,
    CtrlUp,
    CtrlDown,
    CtrlPageUp,
    CtrlPageDown,
    CtrlTab,
    CtrlComma,
    CtrlPlus,
    CtrlMinus,
    CtrlZero,
    CtrlShiftT,
    CtrlAltT,
    CtrlShiftPageUp,
    CtrlShiftPageDown,
    CtrlDigit(u8),
    CtrlShiftC,
    CtrlShiftL,
    CtrlShiftP,
    CtrlAltEqual,
    F5,
    CtrlS,
    CtrlO,
    CtrlAltC,
    AltDigit(u8),
    AltM,
    AltP,
    AltG,
    F1,
    Esc,
    Tab,
    ShiftTab,
    RawCombo { modifiers: u8, key: u32 },
    Other,
}

/// Pointer input in model units relative to the window's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mouse {
    Click {
        x: u32,
        y: u32,
    },
    DoubleClick {
        x: u32,
        y: u32,
    },
    Field {
        index: usize,
        extend: bool,
    },
    /// Pointer drag inside the query field.
    FieldDrag {
        index: usize,
    },
    FieldDoubleClick {
        index: usize,
    },
    FieldTripleClick,
    CalcResult {
        index: usize,
        extend: bool,
    },
    CalcResultDrag {
        index: usize,
    },
    CalcResultDoubleClick {
        index: usize,
    },
    CalcResultTripleClick,
    CalcScroll {
        top: usize,
    },
    CasLoad,
    CasSave,
    CasPlotCopy {
        svg: bool,
    },
    CasPlotFocus,
    CasPlotExpandToggle,
    CasPlotResize {
        height: u16,
    },
    CasPlotDrag {
        dx_px: i32,
        dy_px: i32,
        plot_w: u32,
        plot_h: u32,
    },
    CasPlotZoom {
        notches: i32,
        fx_pm: u16,
        fy_pm: u16,
    },
    CasPlotReset,
    Tab {
        index: usize,
    },
    TabDoubleClick {
        index: usize,
    },
    TabMiddleClick {
        index: usize,
    },
    TabContext {
        index: usize,
    },
    NewTab,
    Star {
        index: usize,
    },
    /// Pointer dragged from tab `from` onto tab `to`.
    TabDrag {
        from: usize,
        to: usize,
    },
    Resize {
        width: u32,
    },
    ResizeEnd {
        across: Option<u32>,
    },
    Moved {
        across: Option<u32>,
        down: Option<u32>,
    },
    ResizeReset,
    Context,
    RowContext {
        x: u32,
        y: u32,
    },
    Wheel(i32),
    ZoomWheel(i32),
    SettingsTab {
        index: usize,
    },
    SettingsFilter,
    BackdropBanner,
    QuickSettings,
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
    Key(Key),
    Mouse(Mouse),
    Resize,
    Toggle,
    FocusLost,
    Show,
    /// The launcher's settings were asked for: show the window with the panel open.
    Settings,
    OpenSettingsJson,
    DropPath(String),
    DropPaths(Vec<String>),
    OpenTabFilter(String),
    Wake,
    Quit,
    Tick,
    Backdrop(Vec<rgy_launcher::Rgb>),
    /// The plot's canvas as the last paint sized it (`None` when the frame had no plot), said once per change so a picture made elsewhere is asked for in the size the
    PlotCanvas(Option<rgy_launcher::layout::PlotCanvasSize>),
}

/// Owned snapshot of frame state (X11 event unions cannot borrow across calls).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    pub query: String,
    pub caret: usize,
    pub ghost: String,
    /// The selected characters, as a start and an end in order.
    pub selection: Option<(usize, usize)>,
    pub placeholder: String,
    pub rows: Vec<Row>,
    pub selected: usize,
    pub top: usize,
    pub mode: Mode,
    pub menu: Vec<Action>,
    pub menu_selected: usize,
    pub warnings: Vec<String>,
    pub status: String,
    pub latency: Latency,
    pub preview: Option<Preview>,
    pub settings: Vec<(String, String)>,
    /// The rows of the help panel, when it has the keyboard: the key, and what it does.
    pub help: Vec<(String, String)>,
    pub settings_selected: usize,
    pub new_tab: Vec<(String, String)>,
    pub new_tab_selected: usize,
    pub context: Vec<(String, String)>,
    pub context_selected: usize,
    pub palette: Vec<(String, String)>,
    pub palette_selected: usize,
    pub panel_top: usize,
    /// Tab labels in strip order (strip hidden when fewer than two).
    pub tabs: Vec<String>,
    pub active_tab: usize,
    pub plus: rgy_launcher::PlusSide,
    pub theme: Theme,
    pub alpha: u32,
    pub anchor: (u32, u32),
    pub width: u32,
    pub zoom: rgy_launcher::Zoom,
    pub preview_split: bool,
    pub preview_query: Option<String>,
    pub mode_badge: Option<String>,
    pub meta_line: Option<String>,
    pub calc_banner: Option<(String, String)>,
    pub calc_pane: Option<rgy_launcher::calc::CalcPaneView>,
    pub total_rows: usize,
    pub panel_visible: usize,
    pub panel_swatches: Vec<Option<rgy_launcher::Rgb>>,
    pub tab_accents: Vec<Option<rgy_launcher::Rgb>>,
    pub marked_count: usize,
    pub latency_display: rgy_launcher::LatencyDisplay,
    pub spark_style: rgy_launcher::SparkStyle,
    pub corners: rgy_launcher::CornerStyle,
    /// Whether pointer hover highlight is enabled (`overlay.hover`).
    pub hover_highlight: bool,
    pub resize_hud: bool,
    pub settings_tabs: Vec<String>,
    pub settings_tab: usize,
    pub settings_filter: String,
    pub settings_filtering: bool,
    pub settings_description: String,
    pub settings_visuals: Vec<rgy_launcher::RowVisual>,
    pub non_color_cues: bool,
    pub backdrop_banner: Option<(rgy_launcher::Rgb, String)>,
    pub backdrop_sampling: bool,
    pub icons: rgy_launcher::ResolvedIcons,
}

/// What the host says the window should do about the event it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    None,
    Show(View, i32, i32),
    Hide,
    Paint(View, i32, i32),
    Quit,
}

/// Compositor acceptance status (always `Accepted` on X11; mirrors Windows API).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compositor {
    Unknown,
    Accepted,
    Refused,
}

/// DPI awareness level (always `PerMonitor` on X11; mirrors Windows API).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Awareness {
    PerMonitor,
    System,
    Unaware,
}
