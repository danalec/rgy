// SPDX-License-Identifier: AGPL-3.0-only

//! Frameless Win32 popup overlay for the launcher.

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

// Compile-time ABI checks for Win32 structs and field offsets passed across FFI.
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
const _: () = assert!(core::mem::size_of::<COPYDATASTRUCT>() == 3 * core::mem::size_of::<usize>());

/// Magic `COPYDATASTRUCT::dwData` tag identifying an incoming `.tabfilter` file path.
pub const COPYDATA_IMPORT_TABFILTER: usize = 0x5247_5954;

/// Maximum UTF-8 byte length accepted for a `.tabfilter` path over `WM_COPYDATA`.
pub const MAX_IPC_PATH_BYTES: usize = 32 * 1024;

/// Registered Win32 window class name.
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

/// Posted by the hotkey to toggle window visibility.
pub const WM_TOGGLE: UINT = WM_APP + 1;

/// Posted by a second launcher instance to show without toggling closed.
pub const WM_SHOW: UINT = WM_APP + 2;

/// Posted by the worker thread when a response arrives (avoids waiting up to `TICK_MS`).
pub const WM_WAKE: UINT = WM_APP + 3;

/// Right button down; handled here without `WM_CONTEXTMENU` to avoid double-opening menus.
const WM_RBUTTONDOWN: UINT = 0x0204;
const WM_MBUTTONDOWN: UINT = 0x0207;

// Guard against ID collisions with `tray::WM_TRAY`; next free ID is `WM_APP + 4`.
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

/// Debounce tick interval while visible, in milliseconds.
const TICK_MS: u32 = 120;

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
    CtrlX,
    CtrlV,
    CtrlZ,
    CtrlY,
    CtrlShiftZ,
    CtrlP,
    CtrlK,
    CtrlW,
    CtrlBackspace,
    CtrlDelete,
    /// Ctrl+Alt+Delete: close active tab (reserved by Windows SAS; kept for rebinding).
    CtrlAltDelete,
    CtrlU,
    CtrlA,
    CtrlE,
    CtrlLeft,
    CtrlRight,
    CtrlAltLeft,
    CtrlAltRight,
    CtrlShiftLeft,
    CtrlShiftRight,
    CtrlUp,
    CtrlDown,
    CtrlPageUp,
    CtrlPageDown,
    CtrlTab,
    CtrlN,
    CtrlF,
    CtrlD,
    CtrlSpace,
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
    RawCombo {
        modifiers: u8,
        key: u32,
    },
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
    Wheel(i32),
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
    /// Pointer dragged from tab `from` onto tab `to`.
    TabDrag {
        from: usize,
        to: usize,
    },
    NewTab,
    Star {
        index: usize,
    },
    Context,
    RowContext {
        x: u32,
        y: u32,
    },
    Resize {
        width: u32,
    },
    ResizeEnd {
        across: Option<u32>,
    },
    /// Grip drag ended with an anchor for `overlay.x`/`overlay.y` (`0..=1000`).
    Moved {
        across: Option<u32>,
        down: Option<u32>,
    },
    ResizeReset,
    ZoomWheel(i32),
    SettingsTab {
        index: usize,
    },
    SettingsFilter,
    BackdropBanner,
    QuickSettings,
    QuickMode,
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
    Settings,
    OpenSettingsJson,
    DropPath(String),
    DropPaths(Vec<String>),
    OpenTabFilter(String),
    /// Worker thread posted `WM_WAKE` because results are ready.
    Wake,
    Quit,
    Tick,
    Backdrop(Vec<rgy_launcher::Rgb>),
    /// The plot's canvas as the last paint sized it (`None` when the frame had no plot), said once per change so a picture made elsewhere is asked for in the size the
    PlotCanvas(Option<rgy_launcher::layout::PlotCanvasSize>),
}

/// What the last paint says the plot's canvas is, or `None` when the frame had no plot canvas.
fn painted_plot_canvas(
    field: &core::cell::Cell<Option<paint::Field>>,
    scale: u32,
) -> Option<rgy_launcher::layout::PlotCanvasSize> {
    field
        .get()
        .as_ref()?
        .calc_plot_canvas_rect
        .map(|rect| rgy_launcher::layout::PlotCanvasSize {
            width: rect.width.max(0) as u32,
            height: rect.height.max(0) as u32,
            scale,
        })
}

/// Owned snapshot of everything the window draws for one frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    pub query: String,
    /// Where the caret is, counted in characters from the start of the query.
    pub caret: usize,
    pub ghost: String,
    /// Selected character range `(start, end)` in order, if any.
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
    pub theme: rgy_launcher::theme::Theme,
    pub alpha: u32,
    pub anchor: (u32, u32),
    /// Window width in model units (prevents unpainted opaque strips on wider windows).
    pub width: u32,
    pub zoom: rgy_launcher::Zoom,
    /// Tab labels in strip order (strip hidden when fewer than two).
    pub tabs: Vec<String>,
    pub active_tab: usize,
    pub plus: rgy_launcher::PlusSide,
    pub preview_split: bool,
    pub preview_query: Option<String>,
    pub mode_badge: Option<String>,
    pub meta_line: Option<String>,
    pub calc_banner: Option<(String, String)>,
    pub calc_pane: Option<rgy_launcher::calc::CalcPaneView>,
    pub panel_swatches: Vec<Option<rgy_launcher::Rgb>>,
    pub tab_accents: Vec<Option<rgy_launcher::Rgb>>,
    pub marked_count: usize,
    pub panel_visible: usize,
    pub total_rows: usize,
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

/// Action returned by the event callback to control the window loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    None,
    Show(View, i32, i32),
    Hide,
    Paint(View, i32, i32),
    Quit,
}

/// Whether DWM accepted the layered window surface (probed while hidden).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compositor {
    Unknown,
    Accepted,
    Refused,
}

/// Process DPI awareness level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Awareness {
    PerMonitor,
    /// The process knows the system's scale, and the platform stretches the window when the monitor's is another.
    System,
    Unaware,
}

/// Internal state shared with `wnd_proc` via `GWL_USERDATA`.
struct State {
    view: View,
    lang: Lang,
    backdrop: bool,
    compositor: Compositor,
    awareness: Awareness,
    layer: Option<Layer>,
    field: core::cell::Cell<Option<paint::Field>>,
    hiding: bool,
    focus_lost: bool,
    icons: Icons,
    fonts: Fonts,
    colours: paint::Colours,
    panel_alpha: u8,
    scale: u32,
    pending_char: Option<u16>,
    tray_error: Option<String>,
    tray_click: Option<UINT>,
    pending_tabfilters: Vec<String>,
    tray_show_until: u64,
    capture_lost: bool,
    /// Current client-area pointer position in device pixels for hover highlights.
    hover_point: Option<(i32, i32)>,
    tracking_leave: bool,
    resize_edge: Option<rgy_launcher::layout::ResizeEdge>,
    resize_dragging: bool,
    ctrl_alt_held: bool,
    taskbar_created: UINT,
    taskbar_made: bool,
    drag_from: Option<RECT>,
    drag_ended: Option<RECT>,
    reset_asked: bool,
    wheel_left: i32,
}

/// 32-bit DIB surface used to present premultiplied alpha via `UpdateLayeredWindow` (GDI leaves the alpha channel untouched, so [`Layer::compose`] fills it in).
struct Layer {
    dc: HDC,
    bitmap: HANDLE,
    /// Previously selected bitmap; must be re-selected before deleting `bitmap` or it leaks.
    previous: HANDLE,
    bits: *mut u8,
    width: i32,
    height: i32,
}

/// Max per-channel delta from panel background still treated as background (keeps AA edges translucent).
const PANEL_TOLERANCE: i32 = 8;

const WS_EX_LAYERED: u32 = 0x0008_0000;
const GWL_EXSTYLE: i32 = -20;
const AC_SRC_ALPHA: u8 = 1;
const ULW_ALPHA: u32 = 0x0000_0002;

/// Clamps the painted picture size to the layer size so unpainted strips never get full alpha.
fn covered_layer(layer: (i32, i32), picture: (i32, i32)) -> (i32, i32) {
    (
        picture.0.clamp(0, layer.0.max(0)),
        picture.1.clamp(0, layer.1.max(0)),
    )
}

impl Layer {
    /// Creates a compatible DC and 32-bit top-down DIB layer of the given size.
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

    /// Creates and selects a top-down 32-bit DIB; returns `(bitmap, bits, previous)`.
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

    /// Recreates the backing DIB at a new size, keeping the old one on failure.
    fn resize(&mut self, width: i32, height: i32) {
        if width == self.width && height == self.height {
            return;
        }
        unsafe {
            let (bitmap, bits, previous) = Layer::bitmap(self.dc, width, height);
            if bitmap.is_null() || previous.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                return;
            }
            // Selecting the new bitmap deselects the old one so `DeleteObject` succeeds.
            let old = core::mem::replace(&mut self.bitmap, bitmap);
            DeleteObject(old);
            self.bits = bits;
        }
        self.width = width;
        self.height = height;
    }

    /// Paints the view into the layer, fills alpha, and submits via `UpdateLayeredWindow`.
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
            let (painted_width, painted_height, field) = paint::paint_with_overlay(
                self.dc, view, false, icons, fonts, colours, scale, lang, overlay,
            );
            field_out.set(Some(field));
            paint::grip(self.dc, painted_width, scale, colours);
            // Clamp to painted bounds so unpainted strips cannot get full alpha in `compose`.
            let (covered_width, covered_height) =
                covered_layer((self.width, self.height), (painted_width, painted_height));
            debug_assert!(
                (covered_width, covered_height) == (self.width, self.height),
                "the picture does not cover the layer"
            );
            // GDI ignores alpha on 32-bit DIBs, so fill it after drawing.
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

    /// Writes premultiplied `alpha` on background pixels and `255` on foreground pixels.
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
                    pixel[0] = bg_b;
                    pixel[1] = bg_g;
                    pixel[2] = bg_r;
                    pixel[3] = alpha;
                } else {
                    pixel[3] = 255;
                }
            }
        }
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            // Re-select previous bitmap before deleting; a selected bitmap cannot be freed.
            if !self.previous.is_null() {
                SelectObject(self.dc, self.previous);
            }
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

#[cfg(test)]
fn is_the_panel(blue: u8, green: u8, red: u8, colours: &paint::Colours) -> bool {
    let near = |value: u8, panel: u8| (value as i32 - panel as i32).abs() <= PANEL_TOLERANCE;
    near(blue, colours.background_blue)
        && near(green, colours.background_green)
        && near(red, colours.background_red)
}

/// Premultiplies a colour channel by `alpha` for `UpdateLayeredWindow`.
fn premultiplied(colour: u8, alpha: u8) -> u8 {
    ((colour as u32 * alpha as u32) / 255) as u8
}

/// Outer window region corner radius in device pixels; `0` means sharp 90° corners (no clipping region via `SetWindowRgn(hwnd, NULL, 1)`).
fn region_radius(corners: rgy_launcher::CornerStyle, scale: u32) -> i32 {
    if corners.is_rounded() {
        Layout::default().scaled(scale).radius as i32
    } else {
        0
    }
}

type PlacementsListener = Box<dyn FnMut(&Placements)>;

/// Launcher Win32 popup window.
pub struct Window {
    hwnd: HWND,
    state: NonNull<State>,
    width: i32,
    height: i32,
    model: (i32, i32),
    scale: u32,
    screen_scale: u32,
    zoom: rgy_launcher::Zoom,
    anchor: (u32, u32),
    tray: Option<crate::tray::Tray>,
    placements: Placements,
    saved: Option<Anchor>,
    on_placements: Option<PlacementsListener>,
    dragging: bool,
    field_click: Option<(u32, i32, i32, u8)>,
    dragging_calc: bool,
    dragging_calc_scroll: bool,
    dragging_calc_plot: Option<(i32, u16)>,
    dragging_calc_plot_pan: Option<(i32, i32)>,
    plot_click: Option<(u32, i32, i32)>,
    calc_click: Option<(u32, i32, i32, u8)>,
    tab_drag: Option<usize>,
    resize_drag: Option<ResizeDrag>,
    backdrop_sampling: bool,
    plot_canvas_told: Option<Option<rgy_launcher::layout::PlotCanvasSize>>,
}

/// Snapshot at the start of a vertical-edge resize drag (left-edge drags move the window, so deltas are measured against the starting screen coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResizeDrag {
    edge: rgy_launcher::layout::ResizeEdge,
    start_x: i32,
    start_width: i32,
    right_edge: i32,
}

impl Window {
    /// Creates the launcher window in the hidden state.
    pub fn new(title: &str) -> Result<Window, String> {
        Self::with_tray(title, |hwnd| {
            crate::tray::Tray::new(hwnd, Text::for_lang(Lang::English))
        })
    }

    /// Creates the window using `tray_of` (injectable so tests can simulate early-boot refusal).
    fn with_tray(
        title: &str,
        tray_of: impl FnOnce(HWND) -> Result<crate::tray::Tray, String>,
    ) -> Result<Window, String> {
        // Must be set before creating the first window; failure usually means it was already set.
        let awareness = unsafe {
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

        // Registered unconditionally so early-boot tray refusal recovers when Explorer starts.
        let taskbar_created = unsafe {
            let name: Vec<u16> = "TaskbarCreated\0".encode_utf16().collect();
            RegisterWindowMessageW(name.as_ptr())
        };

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
            panel_alpha: 230,
            scale: SCALE_PERCENT,
            pending_char: None,
            tray_error: None,
            tray_click: None,
            pending_tabfilters: Vec::new(),
            tray_show_until: 0,
            capture_lost: false,
            hover_point: None,
            tracking_leave: false,
            resize_edge: None,
            resize_dragging: false,
            ctrl_alt_held: false,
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
                // SAFETY: pointer came from `Box::into_raw` and has not been shared.
                unsafe {
                    drop(Box::from_raw(raw));
                }
                return Err("the window's state could not be allocated".to_string());
            }
        };

        unsafe {
            let hwnd = CreateWindowExW(
                // Created non-layered; `WS_EX_LAYERED` is added only if DWM grants no backdrop.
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
                dragging_calc: false,
                dragging_calc_scroll: false,
                dragging_calc_plot: None,
                dragging_calc_plot_pan: None,
                plot_click: None,
                calc_click: None,
                tab_drag: None,
                resize_drag: None,
                backdrop_sampling: false,
                plot_canvas_told: None,
            };
            match tray_of(hwnd) {
                Ok(tray) => w.tray = Some(tray),
                Err(why) => w.state_mut().tray_error = Some(why),
            }
            let scale = scale_of(GetDpiForWindow(hwnd));
            w.screen_scale = scale;
            w.scale = scale;
            w.state_mut().scale = scale;
            // Rebuild fonts at the window's actual monitor DPI.
            w.state_mut().fonts = Fonts::new(scale);
            let (width, height) = w.device_size();
            w.width = width;
            w.height = height;
            w.resize(600, 80);
            let backdrop = w.apply_backdrop();
            w.state_mut().backdrop = backdrop;
            if !backdrop {
                w.paint_its_own_alpha();
            }
            w.apply_corners(w.state().view.corners);
            // Probe compositor acceptance while still hidden (cannot safely un-layer later).
            w.ask_the_compositor();
            Ok(w)
        }
    }

    /// Sets the window UI language, updating the placeholder and tray tooltip.
    pub fn with_lang(mut self, lang: Lang) -> Window {
        self.state_mut().lang = lang;
        self.state_mut().view.placeholder = Text::for_lang(lang).placeholder.to_string();
        if let Some(tray) = self.tray.as_mut() {
            tray.set_tip(Text::for_lang(lang).tray_tip);
        }
        self
    }

    /// Returns why tray icon creation failed, if it did.
    pub fn tray_error(&self) -> Option<&str> {
        self.state().tray_error.as_deref()
    }

    /// Restores an existing tray icon or retries creation after `TaskbarCreated`.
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

    /// Switches the hidden window to `WS_EX_LAYERED` backed by a software alpha DIB.
    fn paint_its_own_alpha(&mut self) {
        // Allocate the layer before enabling `WS_EX_LAYERED` so the window is never blank.
        let Some(layer) = Layer::new(self.width, self.height) else {
            return;
        };
        self.state_mut().layer = Some(layer);
        unsafe {
            let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, (style | WS_EX_LAYERED) as isize);
        }
    }

    /// Presents one hidden layered frame; falls back to opaque GDI painting if DWM refuses it.
    fn ask_the_compositor(&mut self) {
        let hwnd = self.hwnd;
        let state = self.state_mut();
        let overlay = paint::OverlayState {
            hover_point: state.hover_point,
            resize_edge: state.resize_edge,
            resize_dragging: state.resize_dragging,
            ctrl_alt_held: state.ctrl_alt_held,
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
        // Safe to clear `WS_EX_LAYERED` because the window has not been shown yet.
        state.layer = None;
        state.backdrop = false;
        unsafe {
            let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, (style & !WS_EX_LAYERED) as isize);
        }
    }

    fn state(&self) -> &State {
        // SAFETY: `self.state` lives as long as `self` on the window thread.
        unsafe { &*self.state.as_ptr() }
    }

    fn state_mut(&mut self) -> &mut State {
        // SAFETY: `self.state` lives as long as `self`, and `&mut self` grants exclusive access.
        unsafe { &mut *self.state.as_ptr() }
    }

    /// Starts the debounce timer while visible.
    pub fn start_clock(&self) {
        unsafe {
            SetTimer(self.hwnd, TIMER_TICK, TICK_MS, core::ptr::null_mut());
        }
    }

    /// Stops the debounce timer.
    pub fn stop_clock(&self) {
        unsafe {
            KillTimer(self.hwnd, TIMER_TICK);
        }
    }

    /// Returns the native window handle.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Available work-area height below `anchor.1` in model units (matches `spot_on` clipping).
    pub fn work_area_height(&self) -> u32 {
        let work = self.target_work_area();
        let area_device = if work.bottom > work.top {
            (work.bottom - work.top) as u32
        } else {
            unsafe { GetSystemMetrics(SM_CYSCREEN).max(0) as u32 }
        };
        rows_height(area_device, self.scale, self.anchor.1)
    }

    /// Returns the current frame view.
    pub fn view(&self) -> &View {
        &self.state().view
    }

    /// Installs a new frame view.
    pub fn set_view(&mut self, view: View) {
        self.install(view);
    }

    /// Applies `theme` and `alpha` (clamped to `64..=255`) and repaints immediately.
    pub fn set_colours(&mut self, theme: Theme, alpha: u32) {
        self.wear(theme, alpha);
        self.repaint();
    }

    /// Installs `view`, enforcing window language, theme, anchor, corners, and zoom.
    fn install(&mut self, mut view: View) {
        view.placeholder = Text::for_lang(self.state().lang).placeholder.to_string();
        self.wear(view.theme, view.alpha);
        if view.anchor != self.anchor {
            if self.is_visible() {
                self.forget_placement();
            }
            self.set_anchor(view.anchor.0, view.anchor.1);
        }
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

    /// Updates DWM corner rounding (`DWMWCP_ROUND` vs `DWMWCP_DONOTROUND`) and GDI clip region.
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
        self.apply_region();
    }

    /// Updates palette and clamped opacity without repainting.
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
            && matches!(
                event,
                Event::Toggle | Event::Show | Event::Settings | Event::OpenTabFilter(_)
            )
        {
            let pixels = self.sample_backdrop();
            let _ = on_event(Event::Backdrop(pixels));
        }
        on_event(event)
    }

    /// Sample the desktop pixels immediately behind the launcher bar as a 16x8 RGB grid.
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

    /// Shows the window with `SW_SHOWNOACTIVATE` (no raise/restore) and claims keyboard focus.
    pub fn show(&mut self) {
        self.state_mut().hiding = false;
        self.state_mut().focus_lost = false;
        unsafe {
            self.place();
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            take_the_keyboard(self.hwnd);
            // Layered windows have no system-managed dirty region, so invalidate explicitly.
            InvalidateRect(self.hwnd, core::ptr::null_mut(), 0);
            UpdateWindow(self.hwnd);
            self.start_clock();
        }
    }

    /// Hides the window without exiting the process.
    pub fn hide(&mut self) {
        self.state_mut().hiding = true;
        // Drop any incomplete UTF-16 surrogate across hide/show sessions.
        self.state_mut().pending_char = None;
        let st = self.state_mut();
        st.focus_lost = false;
        st.hover_point = None;
        st.ctrl_alt_held = false;
        st.resize_edge = None;
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
        self.stop_clock();
    }

    /// Returns whether the window is currently visible.
    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) != 0 }
    }

    /// Returns whether DWM accepted the layered window surface.
    pub fn compositor(&self) -> Compositor {
        self.state().compositor
    }

    /// Returns the process DPI awareness level.
    pub fn awareness(&self) -> Awareness {
        self.state().awareness
    }

    /// Checks visibility, DWM cloak state, and matching extended frame bounds.
    pub fn is_on_the_screen(&self) -> bool {
        unsafe {
            if IsWindowVisible(self.hwnd) == 0 {
                return false;
            }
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

    /// Triggers an immediate repaint.
    pub fn repaint(&self) {
        unsafe {
            InvalidateRect(self.hwnd, core::ptr::null_mut(), 0);
            UpdateWindow(self.hwnd);
        }
    }

    /// Posts `WM_TOGGLE` safely from any thread (e.g. the keyboard hook).
    pub fn post_toggle(&self) {
        unsafe {
            PostMessageW(self.hwnd, WM_TOGGLE, 0, 0);
        }
    }

    /// Sets per-monitor dragged positions, applied on subsequent shows.
    pub fn set_placements(&mut self, placements: Placements) {
        self.placements = placements;
    }

    /// Registers a non-blocking callback invoked on the window thread when placements change.
    pub fn on_placements_changed(&mut self, tell: impl FnMut(&Placements) + 'static) {
        self.on_placements = Some(Box::new(tell));
    }

    fn placements_changed(&mut self) {
        if let Some(tell) = self.on_placements.as_mut() {
            tell(&self.placements);
        }
    }

    fn saved_on(&self, monitor: HMONITOR) -> Option<Anchor> {
        if self.placements.is_empty() {
            return None;
        }
        let key = placement::monitor_key(monitor)?;
        self.placements.get(&key).copied()
    }

    fn forget_placement(&mut self) {
        self.saved = None;
        if let Some(key) = placement::monitor_key(self.target_monitor())
            && self.placements.remove(&key).is_some()
        {
            self.placements_changed();
        }
    }

    /// Persists the final position after a move loop that actually moved the window.
    fn finish_drag(&mut self, from: RECT) {
        let mut at = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut at) } == 0
            || (at.left, at.top) == (from.left, from.top)
        {
            return;
        }
        let monitor = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        let work = work_area_of(monitor);
        // Save before `follow_the_monitor()` so resizing does not clip against the default anchor.
        let size = self.device_size();
        self.saved = Some(placement::anchor_of(work, (at.left, at.top), size));
        self.follow_the_monitor();
        if unsafe { GetWindowRect(self.hwnd, &mut at) } == 0 {
            return;
        }
        let anchor = placement::anchor_of(work, (at.left, at.top), self.device_size());
        self.saved = Some(anchor);
        self.settle();
        if let Some(key) = placement::monitor_key(monitor) {
            self.placements.insert(key, anchor);
            self.placements_changed();
        }
        self.repaint();
    }

    /// Processes deferred grip drag completion and reset requests inside `pump()`.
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

    /// Places the window on the target monitor using its saved position or configured anchor.
    fn place(&mut self) {
        self.saved = self.saved_on(self.target_monitor());
        self.settle();
        // Re-settle if moving to the target monitor changed DPI.
        if self.follow_the_monitor() {
            self.settle();
        }
    }

    fn settle(&mut self) {
        let (width, height) = self.device_size();
        let spot = self.spot_for(self.target_work_area(), width, height);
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

    /// Sets the work-area anchor in permille (clamped to `0..=1000`) and repositions immediately.
    pub fn set_anchor(&mut self, x: u32, y: u32) {
        self.anchor = (x.clamp(0, 1000), y.clamp(0, 1000));
        self.place();
    }

    /// Updates `screen_scale` from the current monitor's DPI; returns `true` if it changed.
    fn follow_the_monitor(&mut self) -> bool {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi == 0 {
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

    /// Recomputes composed scale, rebuilds fonts, and resizes from cached model dimensions.
    fn apply_scale(&mut self) {
        let scale = self.zoom.compose(self.screen_scale);
        self.scale = scale;
        self.state_mut().scale = scale;
        self.state_mut().fonts = Fonts::new(scale);
        let (width, height) = self.model;
        self.resize(width, height);
    }

    fn target_work_area(&self) -> RECT {
        work_area_of(self.target_monitor())
    }

    /// Returns the cursor's monitor while hidden, or the window's current monitor while visible.
    fn target_monitor(&self) -> HMONITOR {
        if self.is_visible() {
            unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) }
        } else {
            cursor_monitor()
        }
    }

    /// Resizes the window from 96-DPI model units, clamped to the target work area.
    pub fn resize(&mut self, width: i32, height: i32) {
        self.model = (width, height);
        let (width, height) = self.device_size();
        let spot = self.spot_for(self.target_work_area(), width, height);
        if spot.width == self.width && spot.height == self.height {
            return;
        }
        self.width = spot.width;
        self.height = spot.height;
        self.apply_region();
        let (width, height) = (self.width, self.height);
        if let Some(layer) = self.state_mut().layer.as_mut() {
            layer.resize(width, height);
        }
        unsafe {
            // Keep the window in place when possible, clamping only to stay inside the work area.
            let work = self.target_work_area();
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let known = GetWindowRect(self.hwnd, &mut rect) != 0;
            let (x, y, flags) = if known {
                // Keep right edge anchored during left-edge drags (unless work-area clamping bites).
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
                    (0, 0, SWP_NOMOVE | SWP_NOACTIVATE)
                } else {
                    (x, y, SWP_NOACTIVATE)
                }
            } else {
                (spot.x, spot.y, SWP_NOACTIVATE)
            };
            SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, width, height, flags);
        }
    }

    fn device_size(&self) -> (i32, i32) {
        (
            device_pixels(self.model.0.unsigned_abs(), self.scale) as i32,
            device_pixels(self.model.1.unsigned_abs(), self.scale) as i32,
        )
    }

    /// Requests a DWM blur backdrop; reverts and returns `false` unless DWM confirms a real backdrop.
    fn apply_backdrop(&self) -> bool {
        unsafe {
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
            // Extend frame into the client area before calling `SetWindowCompositionAttribute`.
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
            // 0x99000000 is ABGR (60% alpha black). Try Win11 host backdrop, then Win10 blur-behind.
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
                    // The undocumented call can succeed with no actual blur; confirm via DWM.
                    if self.has_backdrop() {
                        return true;
                    }
                    continue;
                }
            }
            // Revert frame margins and accent so DWM does not discard our own painting.
            self.take_back_backdrop(set);
            false
        }
    }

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
                return false;
            }
            backdrop_is_there(kind)
        }
    }

    /// Applies a rounded clipping region (DWM preference alone does not clip the accent backdrop) or clears it with `NULL` when `CornerStyle::Sharp`.
    fn apply_region(&self) {
        let radius = region_radius(self.state().view.corners, self.scale);
        unsafe {
            if radius <= 0 {
                SetWindowRgn(self.hwnd, core::ptr::null_mut(), 1);
                return;
            }
            let region = CreateRoundRectRgn(
                0,
                0,
                self.width + 1,
                self.height + 1,
                radius * 2,
                radius * 2,
            );
            if !region.is_null() {
                // On success `SetWindowRgn` takes ownership of `region` and returns the previous region (0 on first call too), so clear `GetLastError` first to detect failure.
                SetLastError(ERROR_SUCCESS);
                let previous = SetWindowRgn(self.hwnd, region, 1);
                if previous == 0 && GetLastError() != ERROR_SUCCESS {
                    DeleteObject(region);
                }
            }
        }
    }

    /// Runs the Win32 message loop until quit, forwarding events to `on_event`.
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
                // The paint has said how large the plot's canvas is; tell the model when it moved.
                if let Some(canvas) = self.plot_canvas_painted() {
                    let control = on_event(Event::PlotCanvas(canvas));
                    if !self.apply(control) {
                        break;
                    }
                }
                // Persist completed grip drags before `focus_lost` can hide the window.
                self.answer_the_grip();
                // Finish any edge drag whose capture was stolen (`WM_CAPTURECHANGED` / `WM_CANCELMODE`).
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
                    self.dragging_calc_plot = None;
                    self.dragging_calc_plot_pan = None;
                }
                // Drain tray clicks BEFORE `focus_lost` so clicking the tray icon never hides the bar.
                if let Some(mouse) = self.state_mut().tray_click.take() {
                    let control = self.tray_clicked(mouse, &mut on_event);
                    if !self.apply(control) {
                        break;
                    }
                }
                // Drain `.tabfilter` `WM_COPYDATA` paths before `focus_lost` so Explorer opens focus the bar.
                let pending_tabs = core::mem::take(&mut self.state_mut().pending_tabfilters);
                if !pending_tabs.is_empty() {
                    self.state_mut().focus_lost = false;
                    let mut keep_running = true;
                    for path in pending_tabs {
                        let control =
                            self.deliver_with_backdrop(Event::OpenTabFilter(path), &mut on_event);
                        if !self.apply(control) {
                            keep_running = false;
                            break;
                        }
                    }
                    if !keep_running {
                        break;
                    }
                }
                // Honor `focus_lost` unless within the post-tray-click grace window.
                if self.state().focus_lost {
                    let now = GetTickCount64();
                    if now < self.state().tray_show_until {
                        self.state_mut().focus_lost = false;
                    } else if !self.get_out_of_the_way(&mut on_event) {
                        break;
                    }
                }
                if core::mem::take(&mut self.state_mut().taskbar_made) {
                    self.taskbar_was_made();
                }
            }
        }
        Ok(())
    }

    /// Executes a [`Control`] command; returns `false` on `Control::Quit`.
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
                // Skip identical frames and hidden repaints (idle daemon tick cost 4.3% CPU before).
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

    /// The canvas event the last paint owes the model, if the canvas is not what was last told.
    fn plot_canvas_painted(&mut self) -> Option<Option<rgy_launcher::layout::PlotCanvasSize>> {
        let canvas = painted_plot_canvas(&self.state().field, self.state().scale);
        let told = self.plot_canvas_told.get_or_insert(None);
        if canvas == *told {
            return None;
        }
        *told = canvas;
        Some(canvas)
    }

    /// Handles deferred `focus_lost`; ignores hidden windows (tray menu close sends deactivation).
    fn get_out_of_the_way(&mut self, on_event: &mut dyn FnMut(Event) -> Control) -> bool {
        self.state_mut().focus_lost = false;
        if !self.is_visible() {
            return true;
        }
        let control = on_event(Event::FocusLost);
        self.apply(control)
    }

    fn dispatch(&mut self, msg: &MSG, on_event: &mut impl FnMut(Event) -> Control) -> Control {
        unsafe {
            if msg.message == WM_TOGGLE {
                return self.deliver_with_backdrop(Event::Toggle, on_event);
            }
            if msg.message == WM_SHOW {
                return self.deliver_with_backdrop(Event::Show, on_event);
            }
            if msg.message == WM_WAKE {
                return on_event(Event::Wake);
            }
            if msg.message == WM_HOTKEY {
                return self.deliver_with_backdrop(Event::Toggle, on_event);
            }
            // Tray clicks and `TaskbarCreated` are sent (not posted), so `wnd_proc` queues them.
            if msg.message == WM_DROPFILES {
                let hdrop = msg.wParam as HDROP;
                let count = DragQueryFileW(hdrop, u32::MAX, core::ptr::null_mut(), 0);
                let mut paths = Vec::with_capacity(count.min(256) as usize);
                for idx in 0..count {
                    let len = DragQueryFileW(hdrop, idx, core::ptr::null_mut(), 0);
                    if len > 0 {
                        let mut buf = alloc::vec![0u16; len as usize + 1];
                        let copied =
                            DragQueryFileW(hdrop, idx, buf.as_mut_ptr(), buf.len() as UINT);
                        if copied > 0 {
                            paths.push(String::from_utf16_lossy(&buf[..copied as usize]));
                        }
                    }
                }
                DragFinish(hdrop);
                return match paths.len() {
                    0 => Control::None,
                    1 => on_event(Event::DropPath(paths.remove(0))),
                    _ => on_event(Event::DropPaths(paths)),
                };
            }
            if msg.message == WM_KEYDOWN
                || msg.message == WM_SYSKEYDOWN
                || msg.message == WM_KEYUP
                || msg.message == WM_SYSKEYUP
            {
                self.sync_ctrl_alt();
            }
            if (msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN)
                && let Some(key) = translate_key(msg, control_down(), shift_down(), alt_down())
            {
                return on_event(Event::Key(key));
            }
            if msg.message == WM_CHAR {
                let pending = self.state_mut().pending_char;
                let (key, pending) = translate_char(msg.wParam as u16, pending);
                self.state_mut().pending_char = pending;
                if let Some(key) = key {
                    return on_event(Event::Key(key));
                }
            }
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

    /// Computes the window's horizontal anchor permille (`0..=1000`) for left-edge resize saves.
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

    /// Syncs `ctrl_alt_held` with live keyboard state; probes cursor position if stationary.
    fn sync_ctrl_alt(&mut self) {
        let ctrl_alt = ctrl_alt_down();
        if ctrl_alt && self.state().hover_point.is_none() {
            let mut pt = POINT { x: 0, y: 0 };
            let mut rect = RECT::default();
            if unsafe { GetCursorPos(&mut pt) } != 0
                && unsafe { GetWindowRect(self.hwnd, &mut rect) } != 0
                && pt.x >= rect.left
                && pt.x < rect.right
                && pt.y >= rect.top
                && pt.y < rect.bottom
            {
                let should_track = !self.state().tracking_leave;
                if should_track {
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
                self.state_mut().hover_point = Some((pt.x - rect.left, pt.y - rect.top));
            }
        }
        let need_repaint = {
            let st = self.state_mut();
            let prev_ctrl_alt = st.ctrl_alt_held;
            st.ctrl_alt_held = ctrl_alt;
            let prev_edge = st.resize_edge;
            if !st.resize_dragging {
                st.resize_edge = if ctrl_alt {
                    st.hover_point
                        .and_then(|(hx, _)| paint::resize_edge_at(&st.view, st.scale, hx))
                } else {
                    None
                };
            }
            ctrl_alt != prev_ctrl_alt && (st.hover_point.is_some() || st.resize_edge != prev_edge)
        };
        if need_repaint {
            self.repaint();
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
        // Check vertical resize edges first when `Ctrl+Alt` is held.
        match self.edge_event(msg) {
            Edge::Event(mouse) => return Some(mouse),
            Edge::Own => return None,
            Edge::Pass => {}
        }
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
            let prev_ctrl_alt = self.state().ctrl_alt_held;
            let hover_enabled = self.state().view.hover_highlight;
            let (prev_plus, new_plus, prev_over_plus, over_plus) = {
                let st = self.state();
                let prev_p = rgy_launcher::show_hover_new_tab(
                    st.view.tabs.len(),
                    st.view.mode,
                    prev_ctrl_alt,
                    prev_hover.is_some(),
                );
                let new_p = rgy_launcher::show_hover_new_tab(
                    st.view.tabs.len(),
                    st.view.mode,
                    ctrl_alt,
                    true,
                );
                let hit = st.field.get().and_then(|f| f.hover_new_tab_rect);
                let cas_load_hit = st.field.get().and_then(|f| f.calc_load_rect);
                let cas_save_hit = st.field.get().and_then(|f| f.calc_save_rect);
                let cas_expand_hit = st.field.get().and_then(|f| f.calc_plot_expand_rect);
                let cas_copy_hit = st.field.get().and_then(|f| f.calc_plot_copy_rect);
                let plot_div_hit = st.field.get().and_then(|f| {
                    f.calc_plot_divider_y
                        .map(|dy| (f.calc_plot_left, f.calc_plot_width, dy))
                });
                let div_tol = rgy_launcher::layout::device_pixels(5, st.scale).max(5) as i32;
                let inside_div = |p: Option<(i32, i32)>| {
                    matches!(
                        (p, plot_div_hit),
                        (Some((px, py)), Some((lx, lw, dy)))
                            if px >= lx && px < lx + lw && (py - dy).abs() <= div_tol
                    )
                };
                let inside_rect = |p: Option<(i32, i32)>, rect: Option<crate::paint::Rect>| {
                    matches!(
                        (p, rect),
                        (Some((px, py)), Some(r))
                            if px >= r.left
                                && px < r.left + r.width
                                && py >= r.top
                                && py < r.top + r.height
                    )
                };
                let prev_hit = inside_rect(prev_hover, hit)
                    || inside_rect(prev_hover, cas_load_hit)
                    || inside_rect(prev_hover, cas_save_hit)
                    || inside_rect(prev_hover, cas_expand_hit)
                    || inside_rect(prev_hover, cas_copy_hit)
                    || inside_div(prev_hover);
                let new_hit = inside_rect(Some((x, y)), hit)
                    || inside_rect(Some((x, y)), cas_load_hit)
                    || inside_rect(Some((x, y)), cas_save_hit)
                    || inside_rect(Some((x, y)), cas_expand_hit)
                    || inside_rect(Some((x, y)), cas_copy_hit)
                    || inside_div(Some((x, y)));
                (prev_p, new_p, prev_hit, new_hit)
            };
            let plot_active = self
                .state()
                .view
                .calc_pane
                .as_ref()
                .is_some_and(|p| p.plot.is_some());
            let need_repaint = edge != prev_edge
                || ctrl_alt != prev_ctrl_alt
                || new_plus != prev_plus
                || over_plus != prev_over_plus
                || (plot_active && prev_hover.map(|(px, _)| px / 2) != Some(x / 2))
                || (hover_enabled && prev_hover.map(|(_, py)| py / 4) != Some(y / 4)
                    || hover_enabled && prev_hover.is_none());
            {
                let st = self.state_mut();
                st.resize_edge = edge;
                st.ctrl_alt_held = ctrl_alt;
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
        // Star marks take precedence over the tab strip, `+`, field, and row click.
        if message == WM_LBUTTONDOWN && self.tab_drag.is_none() && !self.dragging {
            let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
            let (x, y) = (half(0), half(16));
            let state = self.state();
            if let Some(field) = state.field.get() {
                if let Some(plus) = field.hover_new_tab_rect
                    && x >= plus.left
                    && x < plus.left + plus.width
                    && y >= plus.top
                    && y < plus.top + plus.height
                {
                    return Some(Mouse::NewTab);
                }
                if let Some(set_r) = field.hover_settings_rect
                    && x >= set_r.left
                    && x < set_r.left + set_r.width
                    && y >= set_r.top
                    && y < set_r.top + set_r.height
                {
                    return Some(Mouse::QuickSettings);
                }
                if let Some(mode_r) = field.hover_mode_rect
                    && x >= mode_r.left
                    && x < mode_r.left + mode_r.width
                    && y >= mode_r.top
                    && y < mode_r.top + mode_r.height
                {
                    return Some(Mouse::QuickMode);
                }
                if let Some(banner) = field.backdrop_banner_rect
                    && x >= banner.left
                    && x < banner.left + banner.width
                    && y >= banner.top
                    && y < banner.top + banner.height
                {
                    return Some(Mouse::BackdropBanner);
                }
                if let Some(r) = field.calc_plot_copy_rect
                    && x >= r.left
                    && x < r.left + r.width
                    && y >= r.top
                    && y < r.top + r.height
                {
                    return Some(Mouse::CasPlotCopy { svg: shift_down() });
                }
                if let Some(r) = field.calc_plot_expand_rect
                    && x >= r.left
                    && x < r.left + r.width
                    && y >= r.top
                    && y < r.top + r.height
                {
                    return Some(Mouse::CasPlotExpandToggle);
                }
                if let Some(r) = field.calc_load_rect
                    && x >= r.left
                    && x < r.left + r.width
                    && y >= r.top
                    && y < r.top + r.height
                {
                    return Some(Mouse::CasLoad);
                }
                if let Some(r) = field.calc_save_rect
                    && x >= r.left
                    && x < r.left + r.width
                    && y >= r.top
                    && y < r.top + r.height
                {
                    return Some(Mouse::CasSave);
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
            if let Some(field) = state.field.get().as_ref()
                && let Some(r) = field.calc_plot_canvas_rect
                && x >= r.left
                && x < r.left + r.width
                && y >= r.top
                && y < r.top + r.height
            {
                let mut is_dbl = false;
                if let Some((bt, bx, by)) = self.plot_click
                    && msg.time.checked_sub(bt).is_some_and(|dt| dt <= 500)
                    && (x - bx).abs() <= 4
                    && (y - by).abs() <= 4
                {
                    is_dbl = true;
                }
                if is_dbl {
                    self.plot_click = None;
                    self.dragging_calc_plot_pan = None;
                    return Some(Mouse::CasPlotReset);
                }
                self.plot_click = Some((msg.time, x, y));
                unsafe { SetCapture(self.hwnd) };
                self.dragging_calc_plot_pan = Some((x, y));
                return Some(Mouse::CasPlotFocus);
            }
            if let Some(field) = state.field.get().as_ref()
                && let Some(div_y) = field.calc_plot_divider_y
                && x >= field.calc_plot_left
                && x < field.calc_plot_left + field.calc_plot_width
                && (y - div_y).abs()
                    <= rgy_launcher::layout::device_pixels(5, state.scale).max(5) as i32
            {
                let start_h = rgy_launcher::layout::model_pixels(
                    (field.calc_plot_bottom - field.calc_plot_top).max(0) as u32,
                    state.scale,
                ) as u16;
                unsafe { SetCapture(self.hwnd) };
                unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_SIZENS)) };
                self.dragging_calc_plot = Some((y, start_h));
                return None;
            }
            if let Some(top) = state
                .field
                .get()
                .as_ref()
                .and_then(|field| paint::calc_scroll_top_at(field, x, y, true))
            {
                unsafe { SetCapture(self.hwnd) };
                self.dragging_calc_scroll = true;
                return Some(Mouse::CalcScroll { top });
            }
            if let Some(index) = self.calc_index(msg, true) {
                let extend = shift_down();
                match field_press_count(&mut self.calc_click, msg.time, x, y, extend) {
                    2 => {
                        self.dragging_calc = false;
                        return Some(Mouse::CalcResultDoubleClick { index });
                    }
                    3 => {
                        self.dragging_calc = false;
                        return Some(Mouse::CalcResultTripleClick);
                    }
                    _ => {
                        unsafe { SetCapture(self.hwnd) };
                        self.dragging_calc = true;
                        return Some(Mouse::CalcResult { index, extend });
                    }
                }
            }
            self.calc_click = None;
        }
        // Tab strip sits above the field and claims presses/drags first.
        let dragging = self.tab_drag;
        if message == WM_LBUTTONDOWN
            || (dragging.is_some() && (message == WM_MOUSEMOVE || message == WM_LBUTTONUP))
        {
            let (press, under) = self.strip_at_pointer(msg);
            match strip_event(&mut self.tab_drag, message, ctrl_alt_down(), press, under) {
                Strip::Event(mouse) => return Some(mouse),
                Strip::Own => {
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
        if message == WM_LBUTTONDBLCLK
            && let Some(index) = self.calc_index(msg, true)
        {
            self.dragging_calc = false;
            return Some(Mouse::CalcResultDoubleClick { index });
        }
        if message == WM_LBUTTONDBLCLK
            && let Some(field) = self.state().field.get().as_ref()
            && let Some(div_y) = field.calc_plot_divider_y
        {
            let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
            let (x, y) = (half(0), half(16));
            if x >= field.calc_plot_left
                && x < field.calc_plot_left + field.calc_plot_width
                && (y - div_y).abs()
                    <= rgy_launcher::layout::device_pixels(5, self.state().scale).max(5) as i32
            {
                self.dragging_calc_plot = None;
                return Some(Mouse::CasPlotExpandToggle);
            }
        }
        if message == WM_MOUSEMOVE
            && let Some((grab_y, start_h)) = self.dragging_calc_plot
        {
            unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_SIZENS)) };
            let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
            let y = half(16);
            let dy_px = y - grab_y;
            let scale = self.state().scale;
            let delta = if dy_px >= 0 {
                rgy_launcher::layout::model_pixels(dy_px as u32, scale) as i32
            } else {
                -(rgy_launcher::layout::model_pixels(dy_px.unsigned_abs(), scale) as i32)
            };
            let h_logical = (i32::from(start_h) + delta).clamp(
                rgy_launcher::layout::PLOT_MIN_HEIGHT as i32,
                rgy_launcher::layout::PLOT_MAX_HEIGHT as i32,
            ) as u16;
            return Some(Mouse::CasPlotResize { height: h_logical });
        }
        if message == WM_LBUTTONDBLCLK
            && let Some(field) = self.state().field.get().as_ref()
            && let Some(r) = field.calc_plot_canvas_rect
        {
            let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
            let (x, y) = (half(0), half(16));
            if x >= r.left && x < r.left + r.width && y >= r.top && y < r.top + r.height {
                self.dragging_calc_plot_pan = None;
                self.plot_click = None;
                return Some(Mouse::CasPlotReset);
            }
        }
        if message == WM_MOUSEMOVE
            && let Some((lx, ly)) = self.dragging_calc_plot_pan
        {
            let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
            let (x, y) = (half(0), half(16));
            self.dragging_calc_plot_pan = Some((x, y));
            if let Some(field) = self.state().field.get().as_ref()
                && let Some(r) = field.calc_plot_canvas_rect
                && r.width > 0
                && r.height > 0
            {
                let dx_px = x - lx;
                let dy_px = y - ly;
                if dx_px != 0 || dy_px != 0 {
                    return Some(Mouse::CasPlotDrag {
                        dx_px,
                        dy_px,
                        plot_w: r.width as u32,
                        plot_h: r.height as u32,
                    });
                }
            }
            return None;
        }
        if message == WM_LBUTTONUP && self.dragging_calc_plot_pan.is_some() {
            unsafe { ReleaseCapture() };
            self.dragging_calc_plot_pan = None;
            return None;
        }
        if message == WM_LBUTTONUP && self.dragging_calc_plot.is_some() {
            unsafe { ReleaseCapture() };
            self.dragging_calc_plot = None;
            return None;
        }
        if message == WM_MOUSEMOVE && self.dragging_calc_scroll {
            let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
            let (x, y) = (half(0), half(16));
            if let Some(top) = self
                .state()
                .field
                .get()
                .as_ref()
                .and_then(|field| paint::calc_scroll_top_at(field, x, y, false))
            {
                return Some(Mouse::CalcScroll { top });
            }
            return None;
        }
        if message == WM_LBUTTONUP && self.dragging_calc_scroll {
            unsafe { ReleaseCapture() };
            self.dragging_calc_scroll = false;
            return None;
        }
        if message == WM_MOUSEMOVE && self.dragging_calc {
            if let Some(index) = self.calc_index(msg, false) {
                return Some(Mouse::CalcResultDrag { index });
            }
            return None;
        }
        if message == WM_LBUTTONUP && self.dragging_calc {
            unsafe { ReleaseCapture() };
            self.dragging_calc = false;
            return None;
        }
        if message == WM_LBUTTONDOWN || message == WM_LBUTTONDBLCLK || message == WM_MOUSEMOVE {
            let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
            let (x, y) = (half(0), half(16));
            if message == WM_MOUSEMOVE && !self.dragging {
                let (over_plot_div, over_plus, over_field) = {
                    let state = self.state();
                    state.field.get().map_or((false, false, false), |field| {
                        let tol = rgy_launcher::layout::device_pixels(5, state.scale).max(5) as i32;
                        let div = field.calc_plot_divider_y.is_some_and(|dy| {
                            x >= field.calc_plot_left
                                && x < field.calc_plot_left + field.calc_plot_width
                                && (y - dy).abs() <= tol
                        });
                        let in_rect = |r: Option<paint::Rect>| {
                            r.is_some_and(|r| {
                                x >= r.left
                                    && x < r.left + r.width
                                    && y >= r.top
                                    && y < r.top + r.height
                            })
                        };
                        let plus = in_rect(field.hover_new_tab_rect)
                            || in_rect(field.hover_settings_rect)
                            || in_rect(field.hover_mode_rect);
                        let fld = !plus
                            && !div
                            && (paint::field_at(&state.view, &field, state.scale, x, y)
                                || in_rect(field.calc_results_rect));
                        (div, plus, fld)
                    })
                };
                if over_plot_div {
                    unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_SIZENS)) };
                    return None;
                }
                if over_plus {
                    unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_ARROW)) };
                    return None;
                }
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
        let hover_pt = self.state().hover_point;
        let plot_rect = self
            .state()
            .field
            .get()
            .as_ref()
            .and_then(|f| f.calc_plot_canvas_rect);
        let left = &mut self.state_mut().wheel_left;
        let ev = mouse_event(message, msg.wParam, msg.lParam, scale, left);
        if let Some(Mouse::Wheel(notches)) = ev
            && let (Some((hx, hy)), Some(r)) = (hover_pt, plot_rect)
            && hx >= r.left
            && hx < r.left + r.width
            && hy >= r.top
            && hy < r.top + r.height
            && r.width > 0
            && r.height > 0
        {
            let fx_pm = (((hx - r.left) as u32 * 1000) / r.width as u32).min(1000) as u16;
            let fy_pm = (((hy - r.top) as u32 * 1000) / r.height as u32).min(1000) as u16;
            return Some(Mouse::CasPlotZoom {
                notches: -notches,
                fx_pm,
                fy_pm,
            });
        }
        ev
    }

    /// Hit-tests the character index inside the calculator results box from the last frame.
    fn calc_index(&self, msg: &MSG, hit_test: bool) -> Option<usize> {
        let state = self.state();
        let field = state.field.get()?;
        let rect = field.calc_results_rect?;
        let pane = state.view.calc_pane.as_ref()?;
        let half = |shift: usize| ((msg.lParam >> shift) & 0xffff) as u16 as i16 as i32;
        let (x, y) = (half(0), half(16));
        if hit_test
            && (x < rect.left
                || x >= rect.left + rect.width
                || y < rect.top
                || y >= rect.top + rect.height)
        {
            return None;
        }
        let hdc = unsafe { GetDC(self.hwnd) };
        if hdc.is_null() {
            return None;
        }
        let index = paint::calc_index_at(hdc, &state.fonts, pane.results_box.text(), &field, x, y);
        unsafe { ReleaseDC(self.hwnd, hdc) };
        Some(index)
    }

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

    /// Maps a right-click to `TabContext`, `Context` (over the field), or `RowContext`.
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

    /// Hit-tests the tab strip at `msg`'s pointer position using the last frame's font/view.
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

    /// Handles tray icon clicks: left/double-click emits `Event::Show` (never toggle);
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

/// Hit-tests the tab strip, checking `+` before individual tabs.
fn tab_press(hdc: HDC, fonts: &Fonts, view: &View, scale: u32, x: i32, y: i32) -> Option<Mouse> {
    if paint::new_tab_at(hdc, fonts, view, scale, x, y) {
        return Some(Mouse::NewTab);
    }
    paint::tab_at(hdc, fonts, view, scale, x, y).map(|index| Mouse::Tab { index })
}

/// Hit-tests row star icons before strip, field, or row clicks.
fn star_press(view: &View, scale: u32, x: i32, y: i32) -> Option<Mouse> {
    paint::star_at(view, scale, x, y).map(|index| Mouse::Star { index })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Strip {
    Event(Mouse),
    Own,
    Pass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Event(Mouse),
    Own,
    Pass,
}

/// Pure state machine for `Ctrl+Alt` vertical-edge resize drags.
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
            // End drag if capture was lost and button-up never arrived.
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

/// Pure state machine for tab strip clicks and `Ctrl+Alt` tab-reorder drags.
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

#[cfg(test)]
fn context_press(view: &View, field: paint::Field, scale: u32, x: i32, y: i32) -> Option<Mouse> {
    paint::field_at(view, &field, scale, x, y).then_some(Mouse::Context)
}

/// Translates client pointer and wheel messages to model units.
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

fn menu_event(command: crate::tray::Command) -> Event {
    match command {
        crate::tray::Command::Search => Event::Show,
        crate::tray::Command::Settings => Event::Settings,
        crate::tray::Command::Quit => Event::Quit,
    }
}

/// Whether a tray callback message activates (shows) the bar via left click, left double-click, or `NOTIFYICON_VERSION_4` `NIN_SELECT` / `NIN_KEYSELECT`.
fn is_tray_show_message(mouse: UINT) -> bool {
    matches!(
        mouse,
        WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_SELECT | NIN_KEYSELECT
    )
}

/// Whether a tray callback message is actionable (never `WM_MOUSEMOVE`, `WM_LBUTTONDOWN`, or `NIN_POPUPOPEN`/`CLOSE` noise that would overwrite a click).
fn is_actionable_tray_message(mouse: UINT) -> bool {
    is_tray_show_message(mouse) || mouse == WM_RBUTTONUP || mouse == WM_CONTEXTMENU
}

/// Merges an incoming tray callback without letting noise or trailing events erase a click.
fn record_tray_click(slot: &mut Option<UINT>, incoming: UINT) {
    if !is_actionable_tray_message(incoming) {
        return;
    }
    match *slot {
        Some(prev) if is_tray_show_message(prev) && is_tray_show_message(incoming) => {
            if incoming == WM_LBUTTONDBLCLK {
                *slot = Some(incoming);
            }
        }
        _ => *slot = Some(incoming),
    }
}

/// Converts a monitor DPI to a percentage scale (`BASE_DPI` = `SCALE_PERCENT`).
fn scale_of(dpi: u32) -> u32 {
    if dpi == 0 {
        return SCALE_PERCENT;
    }
    dpi * SCALE_PERCENT / BASE_DPI
}

/// Claims keyboard focus despite Windows' foreground lock by briefly calling `AttachThreadInput` against the current foreground window's thread.
fn take_the_keyboard(hwnd: HWND) {
    // SAFETY: `hwnd` belongs to this thread and Win32 returns valid thread IDs or 0.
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

/// Returns `true` only for concrete DWM backdrops (neither `AUTO` nor `NONE`).
fn backdrop_is_there(kind: i32) -> bool {
    if kind == DWMSBT_NONE {
        return false;
    }
    matches!(
        kind,
        DWMSBT_MAIN_WINDOW | DWMSBT_TRANSIENT_WINDOW | DWMSBT_TABBED_WINDOW
    )
}

/// Default work-area anchor in permille (centered horizontally, 18% down).
const DEFAULT_ANCHOR: (u32, u32) = (500, 180);

struct Spot {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// Room below `anchor_y` in model units, matching `spot_on` clipping so `rows_that_fit` agrees.
fn rows_height(area_device: u32, scale: u32, anchor_y: u32) -> u32 {
    rgy_launcher::app::room_below_anchor(model_pixels(area_device, scale), anchor_y)
}

/// Computes window bounds clamped inside `work` for permille `anchor` (`x` of slack, `y` of height).
fn spot_on(work: RECT, width: i32, height: i32, anchor: (u32, u32)) -> Spot {
    let area_w = work.right - work.left;
    let area_h = work.bottom - work.top;
    let width = width.min(area_w);
    let x = work.left + (area_w - width).max(0) * anchor.0 as i32 / 1000;
    // Cap offset so at least 1 px of height remains.
    let offset = (area_h * anchor.1 as i32 / 1000).min((area_h - 1).max(0));
    if height >= area_h {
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

fn cursor_monitor() -> HMONITOR {
    unsafe {
        let mut point = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut point) == 0 {
            return core::ptr::null_mut();
        }
        MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST)
    }
}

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
            // Destroy HWND before freeing `State` so `wnd_proc` never dereferences freed memory.
            DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.state.as_ptr()));
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            // Always pair `BeginPaint`/`EndPaint` to validate the update region.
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
                // SAFETY: `wnd_proc` runs on the window thread with sole access to `State`.
                unsafe {
                    let state = &mut *state;
                    let overlay = paint::OverlayState {
                        hover_point: state.hover_point,
                        resize_edge: state.resize_edge,
                        resize_dragging: state.resize_dragging,
                        ctrl_alt_held: state.ctrl_alt_held,
                    };
                    match state.layer.as_mut() {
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
                                state.compositor = Compositor::Refused;
                            }
                        }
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
        // Suppress background erase so it cannot paint over the DWM backdrop.
        WM_ERASEBKGND => 1,
        // `WM_ACTIVATEAPP` is sent (not posted), so record deactivation here for `pump()`.
        WM_ACTIVATEAPP => {
            if wparam == 0
                && let Some(state) = unsafe { state_of(hwnd) }
            {
                // SAFETY: `wnd_proc` runs on the window thread with sole access to `State`.
                unsafe {
                    let state = &mut *state;
                    if state.hiding {
                        state.hiding = false;
                    } else {
                        state.focus_lost = true;
                    }
                }
            }
            0
        }
        WM_COPYDATA => {
            if lparam != 0
                && let Some(state) = unsafe { state_of(hwnd) }
            {
                let cds = unsafe { &*(lparam as *const COPYDATASTRUCT) };
                if let Some(path) = decode_copydata_tabfilter(cds) {
                    unsafe {
                        (*state).pending_tabfilters.push(path);
                        PostMessageW(hwnd, WM_NULL, 0, 0);
                    }
                    return 1;
                }
            }
            0
        }
        // Shell tray callbacks are sent (not posted); queue for `pump()` and wake with `WM_NULL`.
        crate::tray::WM_TRAY => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                let mouse = crate::tray::mouse_message(lparam);
                if is_actionable_tray_message(mouse) {
                    unsafe {
                        record_tray_click(&mut (*state).tray_click, mouse);
                    }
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
                        || core::mem::take(&mut st.ctrl_alt_held)
                        || (!st.resize_dragging && st.resize_edge.take().is_some());
                    if had_visual {
                        InvalidateRect(hwnd, core::ptr::null(), 0);
                    }
                }
            }
            0
        }
        // Let the OS move loop handle grip dragging via `HTCAPTION`.
        WM_NCHITTEST => {
            if unsafe { is_on_grip(hwnd, lparam) } {
                HTCAPTION
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_SETCURSOR if (lparam & 0xFFFF) == HTCAPTION => {
            unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), IDC_SIZEALL)) };
            1
        }
        // Keep the resize cursor stable against `DefWindowProcW` while hovering/dragging edges.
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
        // Double-clicking the grip resets saved position instead of maximizing.
        WM_NCLBUTTONDBLCLK if wparam as LRESULT == HTCAPTION => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                // SAFETY: window thread has sole access to `State`.
                unsafe { (*state).reset_asked = true };
                unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
            }
            0
        }
        WM_ENTERSIZEMOVE => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                let mut rect = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
                    // SAFETY: window thread has sole access to `State`.
                    unsafe { (*state).drag_from = Some(rect) };
                }
            }
            0
        }
        WM_EXITSIZEMOVE => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                // SAFETY: window thread has sole access to `State`.
                unsafe { (*state).drag_ended = (*state).drag_from.take() };
                unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
            }
            0
        }
        // Defer DPI resizes until the drag finishes so the window does not jump under the cursor.
        WM_DPICHANGED => 0,
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        // `TaskbarCreated` is sent (not posted); flag for `pump()` and wake with `WM_NULL`.
        msg if unsafe { is_taskbar_created(hwnd, msg) } => {
            if let Some(state) = unsafe { state_of(hwnd) } {
                unsafe {
                    (*state).taskbar_made = true;
                }
                unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Checks if `msg` matches the registered `TaskbarCreated` ID (0 never matches `WM_NULL`).
unsafe fn is_taskbar_created(hwnd: HWND, msg: UINT) -> bool {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return false;
    };
    let made = unsafe { (*state).taskbar_created };
    made != 0 && msg == made
}

unsafe fn is_on_grip(hwnd: HWND, lparam: LPARAM) -> bool {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return false;
    };
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return false;
    }
    // SAFETY: window thread has sole access to `State`.
    let (view_width, scale) = unsafe { ((*state).view.width, (*state).scale) };
    let point = placement::point_of(lparam);
    placement::on_grip(
        placement::picture_width(view_width, scale),
        scale,
        point.x - rect.left,
        point.y - rect.top,
    )
}

/// Returns the raw `State` pointer stored in `GWL_USERDATA`, if set.
unsafe fn state_of(hwnd: HWND) -> Option<*mut State> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWL_USERDATA) } as *mut State;
    if ptr.is_null() { None } else { Some(ptr) }
}

static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

fn register_class() -> Result<(), String> {
    if CLASS_REGISTERED.load(Ordering::Acquire) {
        return Ok(());
    }
    let atom = unsafe {
        let wc = WNDCLASSEXW {
            cbSize: core::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW | CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: GetModuleHandleW(core::ptr::null()),
            hIcon: core::ptr::null_mut(),
            // Explicitly set arrow cursor so a previous busy cursor does not linger over the window.
            hCursor: LoadCursorW(core::ptr::null_mut(), IDC_ARROW),
            // No background brush so it cannot paint over the DWM backdrop.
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
    }
    CLASS_REGISTERED.store(true, Ordering::Release);
    Ok(())
}

fn control_down() -> bool {
    unsafe { GetKeyState(VK_CONTROL as i32) < 0 }
}

fn shift_down() -> bool {
    unsafe { GetKeyState(VK_SHIFT as i32) < 0 }
}

fn alt_down() -> bool {
    unsafe { GetKeyState(VK_MENU as i32) < 0 }
}

fn ctrl_alt_down() -> bool {
    control_down() && alt_down()
}

/// Maps Win32 virtual keys and a caller-snapshotted modifier state to [`Key`].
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
        _ if ctrl && !alt && shift && vk == b'L' as u32 => Key::CtrlShiftL,
        _ if ctrl && !alt && shift && vk == b'P' as u32 => Key::CtrlShiftP,
        _ if ctrl && alt && !shift && (vk == VK_OEM_PLUS || vk == VK_ADD) => Key::CtrlAltEqual,
        _ if ctrl && !alt && !shift && vk == b'S' as u32 => Key::CtrlS,
        _ if ctrl && !alt && !shift && vk == b'O' as u32 => Key::CtrlO,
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
        _ if alt && !ctrl && vk == b'G' as u32 => Key::AltG,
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
        VK_F5 => Key::F5,
        _ if (ctrl || alt) && rgy_launcher::settings::combo_key_name(vk).is_some() => {
            let mut modifiers = 0u8;
            if alt {
                modifiers |= rgy_launcher::settings::mods::ALT;
            }
            if ctrl {
                modifiers |= rgy_launcher::settings::mods::CONTROL;
            }
            if shift {
                modifiers |= rgy_launcher::settings::mods::SHIFT;
            }
            Key::RawCombo { modifiers, key: vk }
        }
        _ => return None,
    })
}

/// Translates `WM_CHAR` UTF-16 code units, combining surrogate pairs across calls.
fn translate_char(code: u16, pending: Option<u16>) -> (Option<Key>, Option<u16>) {
    if code == 0 {
        return (None, pending);
    }
    // Filter control chars (including Tab and Ctrl+Backspace DEL 0x7f) already handled as keys.
    if code < 0x20 || code == 0x7f {
        return (None, None);
    }
    if (0xD800..=0xDBFF).contains(&code) {
        return (None, Some(code));
    }
    if (0xDC00..=0xDFFF).contains(&code) {
        let Some(high) = pending else {
            return (None, None);
        };
        let together = 0x1_0000 + ((high as u32 - 0xD800) << 10) + (code as u32 - 0xDC00);
        return match char::from_u32(together) {
            Some(c) => (Some(Key::Char(c)), None),
            None => (None, None),
        };
    }
    (char::from_u32(code as u32).map(Key::Char), None)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

/// Finds an existing launcher window in this session (single-instance check).
pub(crate) fn find_window() -> Option<HWND> {
    // SAFETY: `CLASS_NAME` is a NUL-terminated static UTF-16 array.
    let hwnd = unsafe { FindWindowW(CLASS_NAME.as_ptr(), core::ptr::null()) };
    if hwnd.is_null() { None } else { Some(hwnd) }
}

/// Posts `WM_SHOW` so a running launcher shows without toggling closed.
pub(crate) fn ask_to_show(hwnd: HWND) {
    // SAFETY: `hwnd` is a launcher window whose pump handles `WM_SHOW`.
    unsafe {
        PostMessageW(hwnd, WM_SHOW, 0, 0);
    }
}

/// Posts `WM_TOGGLE` to a running launcher window.
pub(crate) fn ask_to_toggle(hwnd: HWND) {
    // SAFETY: `hwnd` is a launcher window whose pump handles `WM_TOGGLE`.
    unsafe {
        PostMessageW(hwnd, WM_TOGGLE, 0, 0);
    }
}

/// Decode a `COPYDATASTRUCT` carrying a UTF-8 `.tabfilter` path.
fn decode_copydata_tabfilter(cds: &COPYDATASTRUCT) -> Option<String> {
    if cds.dwData != COPYDATA_IMPORT_TABFILTER {
        return None;
    }
    let len = cds.cbData as usize;
    if len == 0 || len > MAX_IPC_PATH_BYTES || cds.lpData.is_null() {
        return None;
    }
    // SAFETY: caller (Win32 `WM_COPYDATA`) guarantees `lpData` points to `cbData` readable bytes.
    let bytes = unsafe { core::slice::from_raw_parts(cds.lpData.cast::<u8>(), len) };
    core::str::from_utf8(bytes).ok().map(String::from)
}

/// Ask a running launcher window to open and import a `.tabfilter` file (`WM_COPYDATA`).
pub(crate) fn ask_to_open_tabfilter(hwnd: HWND, path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_IPC_PATH_BYTES {
        return false;
    }
    let cds = COPYDATASTRUCT {
        dwData: COPYDATA_IMPORT_TABFILTER,
        cbData: bytes.len() as DWORD,
        lpData: bytes.as_ptr() as *mut c_void,
    };
    let mut result: usize = 0;
    // SAFETY: `cds` and `bytes` remain alive for the duration of `SendMessageTimeoutW`.
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            0,
            (&cds as *const COPYDATASTRUCT) as LPARAM,
            SMTO_ABORTIFHUNG,
            2000,
            &mut result,
        )
    };
    sent != 0 && result != 0
}

/// Posts `WM_WAKE` to wake the window's message loop from a background worker.
pub fn wake(hwnd: usize) {
    // SAFETY: `hwnd` is a launcher window whose pump handles `WM_WAKE`.
    unsafe {
        PostMessageW(hwnd as HWND, WM_WAKE, 0, 0);
    }
}

#[cfg(test)]
mod tests {
    /// Spin lock serializing tests that show a window or contend for foreground focus.
    static SCREEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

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

    #[test]
    fn the_pointers_messages_are_the_mouses_events() {
        let mut leftover = 0;
        let at = |message: UINT, scale: u32, leftover: &mut i32| {
            mouse_event(message, 0, 0x0030_0040, scale, leftover)
        };
        assert_eq!(
            at(WM_LBUTTONDOWN, 200, &mut leftover),
            Some(Mouse::Click { x: 32, y: 24 })
        );
        assert_eq!(
            at(WM_LBUTTONDBLCLK, 200, &mut leftover),
            Some(Mouse::DoubleClick { x: 32, y: 24 })
        );
        // Coordinates are signed 16-bit values; negative ones clamp to 0.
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
        assert_eq!(turn(-120, &mut leftover), Some(Mouse::Wheel(1)));
        assert_eq!(turn(120, &mut leftover), Some(Mouse::Wheel(-1)));
        assert_eq!(turn(-360, &mut leftover), Some(Mouse::Wheel(3)));
        assert_eq!(turn(-40, &mut leftover), None, "not a notch yet");
        assert_eq!(turn(-40, &mut leftover), None);
        assert_eq!(turn(-40, &mut leftover), Some(Mouse::Wheel(1)));
        assert_eq!(leftover, 0, "and nothing is left over");
        assert_eq!(turn(0, &mut leftover), None);
    }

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

    #[test]
    fn the_paste_needs_the_control() {
        let msg = key_message(b'V' as u32);
        assert_eq!(translate_key(&msg, true, false, false), Some(Key::CtrlV));
        assert_eq!(translate_key(&msg, false, false, false), None);
    }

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

    #[test]
    fn the_copy_needs_the_control() {
        let msg = key_message(b'C' as u32);
        assert_eq!(translate_key(&msg, true, false, false), Some(Key::CtrlC));
        assert_eq!(translate_key(&msg, false, false, false), None);
    }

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

    #[test]
    fn the_control_alt_and_tab_keys_are_their_own_keys() {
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
        assert_eq!(
            translate_key(&key_message(VK_LEFT), false, true, false),
            Some(Key::ShiftLeft)
        );
        assert_eq!(
            translate_key(&key_message(VK_RIGHT), false, true, false),
            Some(Key::ShiftRight)
        );
        assert_eq!(
            translate_key(&key_message(b'N' as u32), true, false, false),
            Some(Key::CtrlN)
        );
        assert_eq!(
            translate_key(&key_message(b'N' as u32), false, false, false),
            None,
            "the letter on its own is a letter"
        );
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
        let field_top = layout.input_top() as i32;
        assert_eq!(
            press(rects[0].left + 2, field_top + 2),
            None,
            "a press in the field is the field's"
        );
        assert_eq!(press(rects[0].left + 2, rects[0].top - 1), None);

        unsafe { ReleaseDC(core::ptr::null_mut(), hdc) };
    }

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

        assert_eq!(press(plus.left - 1, y), None, "left of the +");
        assert_eq!(press(plus.left + 1, plus.top - 1), None, "above the +");
        assert_eq!(
            press(plus.left + 1, plus.top + plus.height),
            None,
            "below the +"
        );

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

        for (i, rect) in rects.iter().enumerate() {
            assert_eq!(
                press(rect.left + rect.width / 2, rect.top + rect.height / 2),
                Some(Mouse::Tab { index: i }),
                "a press on tab {i}"
            );
        }

        unsafe { ReleaseDC(core::ptr::null_mut(), hdc) };
    }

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
        let at = |x: i32, y: i32| {
            (
                tab_press(hdc, &fonts, &view, SCALE_PERCENT, x, y),
                paint::tab_at(hdc, &fonts, &view, SCALE_PERCENT, x, y),
            )
        };

        let mut drag = None;
        let (press, under) = at(middle(1).0, middle(1).1);
        assert_eq!(press, Some(Mouse::Tab { index: 1 }));
        assert_eq!(
            strip_event(&mut drag, WM_LBUTTONDOWN, true, press, under),
            Strip::Own,
            "the press answers nothing: the tab is not selected"
        );
        assert_eq!(drag, Some(1), "and the drag started on the tab pressed");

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

        let field_top = layout.input_top() as i32;
        let (press, under) = at(rects[0].left + 2, field_top + 2);
        assert_eq!(press, None, "the field is not on the strip");
        assert_eq!(under, None, "and it is not a tab");
        assert_eq!(
            strip_event(&mut drag, WM_MOUSEMOVE, true, None, under),
            Strip::Own
        );
        assert_eq!(drag, Some(1), "the drag is still running");

        assert_eq!(
            strip_event(&mut drag, WM_LBUTTONUP, true, None, None),
            Strip::Own
        );
        assert_eq!(drag, None, "the drag is over");
        let (_, under) = at(middle(0).0, middle(0).1);
        assert_eq!(
            strip_event(&mut drag, WM_MOUSEMOVE, true, None, under),
            Strip::Pass
        );

        unsafe { ReleaseDC(core::ptr::null_mut(), hdc) };
    }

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
        let (press, under) = at(
            rects[1].left + rects[1].width / 2,
            rects[1].top + rects[1].height / 2,
        );
        assert_eq!(
            strip_event(&mut drag, WM_LBUTTONDOWN, false, press, under),
            Strip::Event(Mouse::Tab { index: 1 })
        );
        assert_eq!(drag, None, "no drag of a tab started");

        let (press, under) = at(plus.left + plus.width / 2, plus.top + plus.height / 2);
        assert_eq!(press, Some(Mouse::NewTab));
        assert_eq!(
            strip_event(&mut drag, WM_LBUTTONDOWN, true, press, under),
            Strip::Event(Mouse::NewTab)
        );
        assert_eq!(drag, None);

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
        let row_top = layout.row_top(0) as i32;
        assert!(
            row_top >= field.bottom,
            "the rows are under the field: {row_top} against {}",
            field.bottom
        );
        assert_eq!(press(left + 2, row_top + 2), None, "a right click on a row");
        assert_eq!(press(left + 2, field.bottom), None, "under the field");
        assert_eq!(press(left - 1, middle_y), None, "left of the field");
        assert_eq!(press(-3, -3), None, "outside the window");

        unsafe { ReleaseDC(core::ptr::null_mut(), hdc) };
    }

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
        let empty = View::default();
        assert_eq!(
            star_press(&empty, SCALE_PERCENT, rect.left, rect.top),
            None,
            "an empty list has no mark"
        );
    }

    #[test]
    fn the_delete_character_is_not_text() {
        assert_eq!(translate_char(0x7f, None), (None, None));
    }

    #[test]
    fn the_tab_is_not_a_character() {
        assert_eq!(translate_char(0x09, None).0, None);
        assert_eq!(translate_char('a' as u16, None).0, Some(Key::Char('a')));
    }

    #[test]
    fn a_character_outside_the_bmp_is_one_character() {
        // U+1D54F (𝕏) encoded as UTF-16 surrogate pair (0xD835, 0xDD4F).
        let (high, low) = (0xD835u16, 0xDD4Fu16);
        assert_eq!(char::from_u32(0x1D54F), Some('\u{1D54F}'));
        let (key, pending) = translate_char(high, None);
        assert_eq!(key, None);
        assert_eq!(pending, Some(high));
        let (key, pending) = translate_char(low, pending);
        assert_eq!(key, Some(Key::Char('\u{1D54F}')));
        assert_eq!(pending, None, "and the half is gone");
    }

    #[test]
    fn a_half_character_is_dropped() {
        let (key, pending) = translate_char(0xD835, None);
        assert_eq!(key, None);
        assert_eq!(pending, Some(0xD835));
        let (key, pending) = translate_char('a' as u16, pending);
        assert_eq!(key, Some(Key::Char('a')));
        assert_eq!(pending, None);
    }

    #[test]
    fn a_low_surrogate_alone_is_not_a_character() {
        let (key, pending) = translate_char(0xDD4F, None);
        assert_eq!(key, None);
        assert_eq!(pending, None);
    }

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

    /// Guards against leaving the class cursor null (busy cursors linger after index builds).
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

    #[test]
    fn the_picture_covers_the_layer_it_is_presented_on() {
        assert_eq!(covered_layer((600, 480), (600, 480)), (600, 480));
        assert_eq!(covered_layer((600, 480), (800, 600)), (600, 480));
        assert_eq!(covered_layer((600, 480), (500, 480)), (500, 480));
        assert_eq!(covered_layer((600, 480), (600, 400)), (600, 400));
        assert_eq!(covered_layer((600, 480), (-1, -1)), (0, 0));
    }

    /// 1920x1080 screen with a 40px bottom taskbar.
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

    /// Verifies `rows_height` matches `spot_on`'s clipped room below the anchor.
    #[test]
    fn a_short_work_area_below_an_offset_keeps_the_rows_in_the_room() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let anchor = (500, DEFAULT_ANCHOR.1);
        let scale = 200;

        let spot = spot_on(work, 640, 1000, anchor);
        let offset = (1080 * anchor.1 / 1000) as i32;
        assert_eq!(spot.y, offset, "the window starts at the anchor");
        assert_eq!(
            spot.height,
            1080 - offset,
            "and is clipped to the room below it"
        );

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

        let whole = model_pixels(1080, scale);
        let naive_rows = rgy_launcher::app::rows_that_fit(whole);
        let naive = Layout::with_rows(naive_rows as u32).height();
        assert!(
            naive > room,
            "the whole area asks for a clipped window: {naive} > {room}"
        );
    }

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

    #[test]
    fn an_anchor_of_zero_is_the_corner() {
        let work = area();
        let spot = spot_on(work, 640, 484, (0, 0));
        assert_eq!(spot.x, work.left, "flush with the left edge");
        assert_eq!(spot.y, work.top, "flush with the top edge");
        assert_eq!(spot.height, 484, "and the window keeps its height");
    }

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

    #[test]
    fn the_panel_s_own_colour_is_the_theme_s_own() {
        let warm = paint::Colours::of(&Theme::WARM);
        let light = paint::Colours::of(&Theme::LIGHT);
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
        assert!(!is_the_panel(
            warm.background_blue,
            warm.background_green,
            warm.background_red,
            &light
        ));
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

    #[test]
    fn the_window_is_the_model_s_size_at_the_screen_s_scale() {
        assert_eq!(scale_of(96), SCALE_PERCENT);
        assert_eq!(scale_of(120), SCALE_PERCENT + SCALE_PERCENT / 4);
        assert_eq!(scale_of(144), SCALE_PERCENT + SCALE_PERCENT / 2);
        assert_eq!(scale_of(192), SCALE_PERCENT * 2);
        assert_eq!(device_pixels(600, scale_of(192)), 1200);
        assert_eq!(device_pixels(600, scale_of(96)), 600);
    }

    #[test]
    fn a_screen_that_does_not_answer_is_the_baseline_one() {
        assert_eq!(scale_of(0), SCALE_PERCENT);
    }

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
        assert_eq!(window.view().zoom.percent(), 150);
    }

    #[test]
    fn a_window_wider_than_the_work_area_starts_at_its_left_edge() {
        let work = area();
        let spot = spot_on(work, 2400, 484, DEFAULT_ANCHOR);
        assert_eq!(spot.x, work.left);
    }

    #[test]
    fn the_compositor_takes_the_window_picture() {
        let window = Window::new("rgxy-test").expect("the window was made");
        assert_eq!(window.compositor(), Compositor::Accepted);
    }

    #[test]
    fn the_icon_goes_into_the_notification_area() {
        let window = Window::new("rgxy-test").expect("the window was made");
        assert!(
            window.tray_error().is_none(),
            "the notification area refused the icon: {:?}",
            window.tray_error()
        );
    }

    #[test]
    fn the_taskbar_message_is_the_shell_own() {
        let window = Window::new("rgxy-test").expect("the window was made");
        let name: Vec<u16> = "TaskbarCreated\0".encode_utf16().collect();
        let asked = unsafe { RegisterWindowMessageW(name.as_ptr()) };
        assert_ne!(asked, 0, "the platform registered the message");
        assert_eq!(window.state().taskbar_created, asked);
    }

    /// Simulates early-boot tray refusal and verifies sent `TaskbarCreated` retries creation.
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
            translate_key(&key_message(VK_OEM_PLUS), true, false, true),
            Some(Key::CtrlAltEqual)
        );
        assert_eq!(
            translate_key(&key_message(VK_ADD), true, false, true),
            Some(Key::CtrlAltEqual)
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

    #[test]
    fn the_window_is_on_the_screen() {
        let window = Window::new("rgxy-test").expect("the window was made");
        let hwnd = window.hwnd();
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        assert!(window.is_on_the_screen(), "the window is on the screen");

        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        assert_ne!(style & WS_EX_LAYERED, 0, "the window paints its own alpha");
        assert_ne!(style & WS_EX_TOPMOST, 0, "the window is above everything");

        unsafe {
            ShowWindow(hwnd, SW_HIDE);
        }
    }

    #[test]
    fn the_second_launchers_message_shows_the_window() {
        let _screen = Screen::take();
        let mut window = Window::new("rgxy-test").expect("the window was made");
        let hwnd = window.hwnd();
        assert!(!window.is_visible(), "the window starts hidden");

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

    #[test]
    fn the_window_takes_the_keyboard() {
        let _screen = Screen::take();
        let before = unsafe { GetForegroundWindow() };
        // Skip on non-interactive sessions (e.g. headless CI) that forbid foreground activation.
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

    /// Regression test: `WM_ACTIVATEAPP` arrives in `wnd_proc`, not the message pump.
    #[test]
    fn the_user_going_somewhere_else_is_the_window_s_own_news() {
        let window = Window::new("rgxy-test").expect("the window was made");
        let hwnd = window.hwnd();
        assert!(!window.state().focus_lost, "the user has not gone anywhere");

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
            window.state().focus_lost,
            "the user went somewhere else and the window did not hear it"
        );
    }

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

    /// Tray menu close deactivates even a hidden window; ensure it is ignored and consumed.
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
        window.hide();
    }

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

    #[test]
    fn the_window_speaks_english_by_default() {
        let window = Window::new("rgxy-test").expect("the window was made");
        assert_eq!(
            window.view().placeholder,
            Text::for_lang(Lang::English).placeholder
        );
    }

    #[test]
    fn the_window_speaks_the_language_it_was_given() {
        let window = Window::new("rgxy-test")
            .expect("the window was made")
            .with_lang(Lang::Portuguese);
        assert_eq!(
            window.view().placeholder,
            Text::for_lang(Lang::Portuguese).placeholder
        );
        assert_ne!(
            window.view().placeholder,
            Text::for_lang(Lang::English).placeholder
        );
    }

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
        let ctrl_alt = rgy_launcher::settings::mods::CONTROL | rgy_launcher::settings::mods::ALT;
        assert_eq!(
            translate_key(&key_message(b'W' as u32), true, false, true),
            Some(Key::RawCombo {
                modifiers: ctrl_alt,
                key: b'W' as u32,
            })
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
            Some(Key::RawCombo {
                modifiers: ctrl_alt,
                key: b'A' as u32,
            })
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

    #[test]
    fn region_radius_is_zero_when_sharp_and_positive_when_rounded() {
        assert_eq!(region_radius(rgy_launcher::CornerStyle::Sharp, 100), 0);
        assert_eq!(region_radius(rgy_launcher::CornerStyle::Sharp, 150), 0);
        assert!(region_radius(rgy_launcher::CornerStyle::Rounded, 100) > 0);
        assert!(region_radius(rgy_launcher::CornerStyle::Rounded, 150) > 0);
    }

    #[test]
    fn copydata_tabfilter_decodes_valid_utf8_and_rejects_foreign_or_oversized() {
        let mut path = String::from(r"C:\Users\dan\Downloads\pdfs.tabfilter");
        let valid = COPYDATASTRUCT {
            dwData: COPYDATA_IMPORT_TABFILTER,
            cbData: path.len() as DWORD,
            lpData: path.as_mut_ptr().cast::<c_void>(),
        };
        assert_eq!(decode_copydata_tabfilter(&valid), Some(path.clone()));

        let foreign = COPYDATASTRUCT {
            dwData: 0x1234_5678,
            cbData: path.len() as DWORD,
            lpData: path.as_mut_ptr().cast::<c_void>(),
        };
        assert_eq!(decode_copydata_tabfilter(&foreign), None);

        let oversized = COPYDATASTRUCT {
            dwData: COPYDATA_IMPORT_TABFILTER,
            cbData: (MAX_IPC_PATH_BYTES + 1) as DWORD,
            lpData: path.as_mut_ptr().cast::<c_void>(),
        };
        assert_eq!(decode_copydata_tabfilter(&oversized), None);

        let mut bad_utf8 = [0xffu8, 0xfe];
        let invalid = COPYDATASTRUCT {
            dwData: COPYDATA_IMPORT_TABFILTER,
            cbData: bad_utf8.len() as DWORD,
            lpData: bad_utf8.as_mut_ptr().cast::<c_void>(),
        };
        assert_eq!(decode_copydata_tabfilter(&invalid), None);
    }

    #[test]
    fn the_canvas_the_window_says_is_the_one_the_picture_painted() {
        use rgy_launcher::layout::PlotCanvasSize;

        let field = core::cell::Cell::new(None);
        assert!(
            painted_plot_canvas(&field, 150).is_none(),
            "no picture yet, no canvas"
        );

        field.set(Some(paint::Field::default()));
        assert!(
            painted_plot_canvas(&field, 150).is_none(),
            "a picture with no plot has no canvas"
        );

        let painted = paint::Field {
            calc_plot_canvas_rect: Some(paint::Rect {
                left: 40,
                top: 90,
                width: 1350,
                height: 405,
            }),
            ..paint::Field::default()
        };
        field.set(Some(painted));
        assert_eq!(
            painted_plot_canvas(&field, 150),
            Some(PlotCanvasSize {
                width: 1350,
                height: 405,
                scale: 150,
            }),
            "the size is the picture's, in the picture's device pixels, at the window's scale"
        );
    }
}
