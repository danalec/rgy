// SPDX-License-Identifier: AGPL-3.0-only

//! X11 override-redirect popup rendered into a client-side image buffer.

// Dispatch keeps event type, window, and payload checks as separate ordered gates.
#![allow(clippy::collapsible_if)]
// Explicit C integer casts match `x.rs` wrappers even where LP64 widths agree.
#![allow(clippy::unnecessary_cast)]

use alloc::boxed::Box;
use alloc::string::{String, ToString as _};
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};

use rgy_launcher::layout::{ResizeEdge, SCALE_PERCENT, device_pixels, model_pixels};
use rgy_launcher::text::{Lang, Text};
use rgy_launcher::theme::Theme;

pub use crate::types::{Awareness, Compositor, Control, Event, Key, Mouse, View};

use crate::decode;
use crate::geometry;
use crate::keys as k;
use crate::runtime;
use crate::x as xlib;

/// Idle poll period (ms) while visible.
const TICK_MS: i32 = 120;

/// Poll timeout (ms) while easing latency bars (~60 fps).
const ANIMATION_MS: i32 = 16;

/// Client-side double-click window (ms); midpoint between X default (200) and Windows (500).
pub(crate) const DOUBLE_CLICK_MS: c_ulong = 400;

/// Max pointer drift (px) between presses of a multi-click.
pub(crate) const DOUBLE_CLICK_SLACK: i32 = 4;

/// The middle mouse button (close tab on strip).
pub(crate) const BUTTON2: u32 = 2;

/// Right mouse button (context menu).
pub(crate) const BUTTON3: u32 = 3;

/// Default anchor in permille of work area (matches Windows launcher).
pub(crate) const DEFAULT_ANCHOR: (u32, u32) = (500, 180);

/// `XC_xterm`.
const TEXT_CURSOR: c_uint = 152;

/// `XC_sb_h_double_arrow`.
const RESIZE_CURSOR: c_uint = 108;

/// `XC_sb_v_double_arrow`.
const V_RESIZE_CURSOR: c_uint = 116;

/// Launcher window backed by native Wayland (`zwlr_layer_shell_v1` / `xdg_wm_base`)
/// or X11 override-redirect popup (`RGY_BACKEND=auto|wayland|x11`).
pub struct Window(Backend);

enum Backend {
    Wayland(Box<crate::wayland_win::WlWindow>),
    X11(Box<X11Window>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendPref {
    Auto,
    Wayland,
    X11,
}

fn backend_pref(val: Option<&str>) -> BackendPref {
    match val.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("wayland") | Some("wl") => BackendPref::Wayland,
        Some("x11") | Some("xwayland") => BackendPref::X11,
        _ => BackendPref::Auto,
    }
}

fn env_str(name: &core::ffi::CStr) -> Option<String> {
    unsafe {
        let ptr = xlib::getenv(name.as_ptr());
        if ptr.is_null() {
            return None;
        }
        let len = xlib::strlen(ptr);
        let bytes = core::slice::from_raw_parts(ptr.cast::<u8>(), len);
        core::str::from_utf8(bytes).ok().map(String::from)
    }
}

impl Window {
    pub fn new(title: &str) -> Result<Window, String> {
        let pref = backend_pref(env_str(c"RGY_BACKEND").as_deref());
        let has_wayland = env_str(c"WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        match pref {
            BackendPref::X11 => X11Window::new(title).map(|w| Window(Backend::X11(Box::new(w)))),
            BackendPref::Wayland => crate::wayland_win::WlWindow::new(title)
                .map(|w| Window(Backend::Wayland(Box::new(w)))),
            BackendPref::Auto => {
                if has_wayland && let Ok(w) = crate::wayland_win::WlWindow::new(title) {
                    return Ok(Window(Backend::Wayland(Box::new(w))));
                }
                X11Window::new(title).map(|w| Window(Backend::X11(Box::new(w))))
            }
        }
    }

    pub fn with_lang(self, lang: Lang) -> Window {
        match self.0 {
            Backend::Wayland(w) => Window(Backend::Wayland(Box::new(w.with_lang(lang)))),
            Backend::X11(w) => Window(Backend::X11(Box::new(w.with_lang(lang)))),
        }
    }

    pub fn set_colours(&mut self, theme: Theme, alpha: u32) {
        match &mut self.0 {
            Backend::Wayland(w) => w.set_colours(theme, alpha),
            Backend::X11(w) => w.set_colours(theme, alpha),
        }
    }

    pub fn set_anchor(&mut self, x: u32, y: u32) {
        match &mut self.0 {
            Backend::Wayland(w) => w.set_anchor(x, y),
            Backend::X11(w) => w.set_anchor(x, y),
        }
    }

    pub fn hwnd(&self) -> *mut c_void {
        match &self.0 {
            Backend::Wayland(w) => w.hwnd(),
            Backend::X11(w) => w.hwnd(),
        }
    }

    pub fn compositor(&self) -> Compositor {
        match &self.0 {
            Backend::Wayland(w) => w.compositor(),
            Backend::X11(w) => w.compositor(),
        }
    }

    pub fn awareness(&self) -> Awareness {
        match &self.0 {
            Backend::Wayland(w) => w.awareness(),
            Backend::X11(w) => w.awareness(),
        }
    }

    pub fn tray_error(&self) -> Option<&str> {
        match &self.0 {
            Backend::Wayland(w) => w.tray_error(),
            Backend::X11(w) => w.tray_error(),
        }
    }

    pub fn work_area_height(&self) -> u32 {
        match &self.0 {
            Backend::Wayland(w) => w.work_area_height(),
            Backend::X11(w) => w.work_area_height(),
        }
    }

    pub fn view(&self) -> &View {
        match &self.0 {
            Backend::Wayland(w) => w.view(),
            Backend::X11(w) => w.view(),
        }
    }

    pub fn set_view(&mut self, view: View) {
        match &mut self.0 {
            Backend::Wayland(w) => w.set_view(view),
            Backend::X11(w) => w.set_view(view),
        }
    }

    pub fn resize(&mut self, width: i32, height: i32) {
        match &mut self.0 {
            Backend::Wayland(w) => w.resize(width, height),
            Backend::X11(w) => w.resize(width, height),
        }
    }

    pub fn set_backdrop_sampling(&mut self, enabled: bool) {
        match &mut self.0 {
            Backend::Wayland(w) => w.set_backdrop_sampling(enabled),
            Backend::X11(w) => w.set_backdrop_sampling(enabled),
        }
    }

    pub fn sample_backdrop(&mut self) -> Vec<rgy_launcher::Rgb> {
        match &mut self.0 {
            Backend::Wayland(w) => w.sample_backdrop(),
            Backend::X11(w) => w.sample_backdrop(),
        }
    }

    pub fn show(&mut self) {
        match &mut self.0 {
            Backend::Wayland(w) => w.show(),
            Backend::X11(w) => w.show(),
        }
    }

    pub fn hide(&mut self) {
        match &mut self.0 {
            Backend::Wayland(w) => w.hide(),
            Backend::X11(w) => w.hide(),
        }
    }

    pub fn is_visible(&self) -> bool {
        match &self.0 {
            Backend::Wayland(w) => w.is_visible(),
            Backend::X11(w) => w.is_visible(),
        }
    }

    pub fn is_on_the_screen(&self) -> bool {
        match &self.0 {
            Backend::Wayland(w) => w.is_on_the_screen(),
            Backend::X11(w) => w.is_on_the_screen(),
        }
    }

    pub fn repaint(&mut self) {
        match &mut self.0 {
            Backend::Wayland(w) => w.repaint(),
            Backend::X11(w) => w.repaint(),
        }
    }

    pub fn start_clock(&self) {
        match &self.0 {
            Backend::Wayland(w) => w.start_clock(),
            Backend::X11(w) => w.start_clock(),
        }
    }

    pub fn stop_clock(&self) {
        match &self.0 {
            Backend::Wayland(w) => w.stop_clock(),
            Backend::X11(w) => w.stop_clock(),
        }
    }

    pub fn post_toggle(&self) {
        match &self.0 {
            Backend::Wayland(w) => w.post_toggle(),
            Backend::X11(w) => w.post_toggle(),
        }
    }

    pub fn pump(&mut self, on_event: impl FnMut(Event) -> Control) -> Result<(), String> {
        match &mut self.0 {
            Backend::Wayland(w) => w.pump(on_event),
            Backend::X11(w) => w.pump(on_event),
        }
    }
}

/// Override-redirect X11 launcher window backed by a client-memory `XImage`.
struct X11Window {
    display: *mut c_void,
    win: u64,
    screen: c_int,
    gc: *mut c_void,
    renderer: crate::render::Renderer,
    image: *mut c_void,
    buffer: *mut u32,
    image_w: u32,
    image_h: u32,
    width: i32,
    height: i32,
    model: (i32, i32),
    /// Work-area-clipped layout size in model units.
    fitted: (u32, u32),
    zoom: rgy_launcher::Zoom,
    scale: u32,
    anchor: (u32, u32),
    lang: Lang,
    backdrop_sampling: bool,
    view: View,
    colours: Theme,
    alpha: u32,
    visible: bool,
    tray: Option<crate::tray::Tray>,
    tray_error: Option<String>,
    wake_read: c_int,
    wake_write: c_int,
    clock_running: bool,
    wm_protocols: u64,
    wm_delete: u64,
    rgy_show: u64,
    rgy_wake: u64,
    xdnd_position: u64,
    xdnd_status: u64,
    xdnd_drop: u64,
    xdnd_finished: u64,
    xdnd_selection: u64,
    xdnd_action_copy: u64,
    text_uri_list: u64,
    xdnd_drop_prop: u64,
    xdnd_source: u64,
    last_press: Option<(c_ulong, i32, i32)>,
    field_click: Option<(c_ulong, i32, i32, u8)>,
    tab_click: Option<(usize, c_ulong)>,
    cursor: Option<c_ulong>,
    resize_cursor: Option<c_ulong>,
    v_resize_cursor: Option<c_ulong>,
    worn: Option<Pointer>,
    origin: (i32, i32),
    /// Active field text drag (relies on X11's implicit button-press grab).
    dragging: bool,
    dragging_calc: bool,
    dragging_calc_scroll: bool,
    dragging_calc_plot: Option<(i32, u16)>,
    dragging_calc_plot_pan: Option<(i32, i32)>,
    plot_click: Option<(c_ulong, i32, i32)>,
    plot_div_click: Option<(c_ulong, i32, i32)>,
    calc_click: Option<(c_ulong, i32, i32, u8)>,
    tab_drag: TabDrag,
    edge_drag: EdgeDrag,
    move_drag: Option<MoveDrag>,
    edge_click: Option<(ResizeEdge, u64)>,
    tray_show_until_ms: u64,
    hover_point: Option<(i32, i32)>,
    resize_edge: Option<ResizeEdge>,
    ctrl_alt_held: bool,
    plot_canvas_told: Option<Option<rgy_launcher::layout::PlotCanvasSize>>,
}

/// How long the display is asked for again when the first open is
/// refused and the session's question has just closed one.
const OPEN_AGAIN_MS: u64 = 2000;

/// How often it is asked, in ms.
const OPEN_AGAIN_EVERY_MS: i32 = 20;

/// The display, opened — and asked for again while the server resets
/// itself.
///
/// [`session::available`] has just asked whether the session has a
/// display by opening one and closing it, and a server whose last
/// client has gone away resets itself: it re-initialises its screens,
/// and a connection that arrives while it does is refused or kept
/// waiting. MEASURED on the CachyOS box on 2026-12-26, on a private
/// `Xvfb` with the launcher for its only client and every core busy:
/// 3 starts in 6 ended in "the X display could not be opened", 4
/// starts in 4 were answered with one other client on the display, and
/// 8 starts in 8 were answered with the launcher asking again. The
/// reset is short — asked on its own, it was over within 54 ms, the
/// longest of twenty rounds, ten of them under the same load. A desktop
/// always has other clients; a session that starts the launcher before
/// its window manager does not yet.
///
/// So the display is asked for again while the question has closed
/// one, for `again_for_ms` and no longer. With nothing closed a refused
/// open is a display that is not there, and it is said so at once: a
/// server that is not there answers every ask the same way.
fn the_display(
    mut open: impl FnMut() -> *mut xlib::Display,
    the_question_closed_one: bool,
    again_for_ms: u64,
) -> *mut xlib::Display {
    let opened = open();
    if !opened.is_null() || !the_question_closed_one {
        return opened;
    }
    let deadline = xlib::monotonic_ms().saturating_add(again_for_ms);
    loop {
        // SAFETY: no descriptor is named, so the call is a sleep.
        unsafe { xlib::poll(core::ptr::null_mut(), 0, OPEN_AGAIN_EVERY_MS) };
        let opened = open();
        if !opened.is_null() || xlib::monotonic_ms() >= deadline {
            return opened;
        }
    }
}

impl X11Window {
    /// Opens the X display and creates the hidden override-redirect popup.
    pub fn new(title: &str) -> Result<X11Window, String> {
        // Must be the first Xlib call before opening the display.
        unsafe {
            let _ = xlib::XInitThreads();
        }
        // SAFETY: the default display is asked for, and the answer is this thread's; every Xlib call below is made on the display opened here, on this thread, before any worker starts.
        let display = the_display(
            || unsafe { xlib::XOpenDisplay(core::ptr::null()) },
            crate::session::closed_one(),
            OPEN_AGAIN_MS,
        );
        if display.is_null() {
            return Err(String::from("the X display could not be opened"));
        }
        // From here on the server's refusals are kept and not died by:
        // Xlib's own handler ends the process, and a resident launcher has
        // no request worth leaving for (`x::keep_errors` says which).
        xlib::keep_errors();
        let screen = unsafe { xlib::XDefaultScreen(display) };
        let root = unsafe { xlib::XDefaultRootWindow(display) } as u64;
        let screen_w = unsafe { xlib::XDisplayWidth(display, screen) };
        let screen_h = unsafe { xlib::XDisplayHeight(display, screen) };

        // Wake self-pipe; `pipe2` takes `O_*` flags (`SOCK_CLOEXEC` differs on FreeBSD).
        let mut fds: [c_int; 2] = [-1, -1];
        let flags = (xlib::O_NONBLOCK as c_int) | (xlib::O_CLOEXEC as c_int);
        let pipe_rc = unsafe { xlib::pipe2(fds.as_mut_ptr(), flags) };
        if pipe_rc != 0 {
            unsafe {
                xlib::XCloseDisplay(display);
            }
            return Err(String::from("the wake pipe could not be created"));
        }
        let (wake_read, wake_write) = (fds[0], fds[1]);

        let mut attrs: xlib::XSetWindowAttributes = unsafe { core::mem::zeroed() };
        attrs.override_redirect = 1;
        attrs.background_pixel = 0;
        attrs.event_mask = k::KeyPressMask
            | k::KeyReleaseMask
            | k::ExposureMask
            | k::StructureNotifyMask
            | k::ButtonPressMask
            | k::ButtonReleaseMask
            | k::PointerMotionMask
            | k::LeaveWindowMask
            | k::FocusChangeMask;
        let value_mask = (xlib::CWOverrideRedirect as c_ulong)
            | (xlib::CWBackPixel as c_ulong)
            | (xlib::CWEventMask as c_ulong);

        let win_w = 600u32.min(screen_w.max(1) as u32).max(1);
        let win_h = 400u32.min(screen_h.max(1) as u32).max(1);
        let win = unsafe {
            xlib::XCreateWindow(
                display,
                root,
                0 as c_int,
                0 as c_int,
                win_w as c_uint,
                win_h as c_uint,
                0 as c_uint,
                xlib::CopyFromParent as c_int,
                xlib::InputOutput as c_int,
                core::ptr::null_mut(),
                value_mask,
                &mut attrs,
            )
        } as u64;
        if win == 0 {
            unsafe {
                xlib::XCloseDisplay(display);
                xlib::close(wake_read);
                xlib::close(wake_write);
            }
            return Err(String::from("the launcher window could not be created"));
        }

        let a_type = intern(display, b"_NET_WM_WINDOW_TYPE\0");
        let a_type_utility = intern(display, b"_NET_WM_WINDOW_TYPE_UTILITY\0");
        let a_state = intern(display, b"_NET_WM_STATE\0");
        let a_above = intern(display, b"_NET_WM_STATE_ABOVE\0");
        let a_skip = intern(display, b"_NET_WM_STATE_SKIP_TASKBAR\0");
        let wm_protocols = intern(display, b"WM_PROTOCOLS\0");
        let wm_delete = intern(display, b"WM_DELETE_WINDOW\0");
        let rgy_show = intern(display, b"_RGY_SHOW\0");
        let rgy_wake = intern(display, b"_RGY_WAKE\0");
        let xdnd_aware = intern(display, b"XdndAware\0");
        let xdnd_position = intern(display, b"XdndPosition\0");
        let xdnd_status = intern(display, b"XdndStatus\0");
        let xdnd_drop = intern(display, b"XdndDrop\0");
        let xdnd_finished = intern(display, b"XdndFinished\0");
        let xdnd_selection = intern(display, b"XdndSelection\0");
        let xdnd_action_copy = intern(display, b"XdndActionCopy\0");
        let text_uri_list = intern(display, b"text/uri-list\0");
        let xdnd_drop_prop = intern(display, b"_RGY_XDND_DROP\0");
        let xdnd_ver: c_ulong = 5;
        unsafe {
            xlib::XChangeProperty(
                display,
                win,
                xdnd_aware as c_ulong,
                xlib::XA_ATOM as c_ulong,
                32,
                xlib::PropModeReplace,
                (&xdnd_ver as *const c_ulong).cast::<u8>(),
                1,
            );
        }
        set_atoms(display, win, a_type, &[a_type_utility as c_ulong]);
        set_atoms(
            display,
            win,
            a_state,
            &[a_above as c_ulong, a_skip as c_ulong],
        );
        set_atoms(display, win, wm_protocols, &[wm_delete as c_ulong]);

        let mut name: Vec<u8> = Vec::with_capacity(title.len() + 1);
        name.extend_from_slice(title.as_bytes());
        name.push(0);
        unsafe {
            xlib::XStoreName(display, win, name.as_ptr() as *const c_char);
        }

        let gc = unsafe { xlib::XCreateGC(display, win, 0, core::ptr::null_mut()) };
        if gc.is_null() {
            unsafe {
                xlib::XDestroyWindow(display, win);
                xlib::XCloseDisplay(display);
                xlib::close(wake_read);
                xlib::close(wake_write);
            }
            return Err(String::from("the graphics context could not be created"));
        }

        // Backing buffer uses Xlib's C allocator (`malloc`/`free`).
        let depth = unsafe { xlib::XDefaultDepth(display, screen) }.max(24) as c_uint;
        let visual = unsafe { xlib::XDefaultVisual(display, screen) };
        let cap_w = win_w.max(64);
        let cap_h = win_h.max(64);
        let buffer = unsafe { xlib::malloc((cap_w as usize * cap_h as usize) * 4) }.cast::<u32>();
        let image = if buffer.is_null() {
            core::ptr::null_mut()
        } else {
            unsafe {
                xlib::XCreateImage(
                    display,
                    visual,
                    depth,
                    xlib::ZPixmap,
                    0,
                    buffer.cast::<c_char>(),
                    cap_w,
                    cap_h,
                    32,
                    (cap_w * 4) as c_int,
                )
            }
        };
        if image.is_null() {
            unsafe {
                if !buffer.is_null() {
                    xlib::free(buffer.cast::<c_void>());
                }
                xlib::XFreeGC(display, gc);
                xlib::XDestroyWindow(display, win);
                xlib::XCloseDisplay(display);
                xlib::close(wake_read);
                xlib::close(wake_write);
            }
            return Err(String::from("the frame image could not be created"));
        }

        runtime::install(display, root, win, wake_read, wake_write);

        let text = Text::for_lang(Lang::English);
        let (tray, tray_error) = match crate::tray::Tray::new(text) {
            Ok(icon) => (Some(icon), None),
            Err(reason) => (None, Some(reason)),
        };
        let view = View {
            placeholder: text.placeholder.to_string(),
            ..View::default()
        };

        apply_opacity(display, win, view.alpha);
        unsafe {
            xlib::XFlush(display);
        }
        Ok(X11Window {
            display,
            win,
            screen,
            gc,
            renderer: crate::render::Renderer::new(win_w, win_h),
            image,
            buffer,
            image_w: cap_w,
            image_h: cap_h,
            width: win_w as i32,
            height: win_h as i32,
            model: (0, 0),
            fitted: (win_w, win_h),
            zoom: rgy_launcher::Zoom::default(),
            scale: SCALE_PERCENT,
            anchor: DEFAULT_ANCHOR,
            lang: Lang::English,
            backdrop_sampling: false,
            view,
            colours: Theme::default(),
            alpha: 255,
            visible: false,
            tray,
            tray_error,
            wake_read,
            wake_write,
            clock_running: false,
            wm_protocols,
            wm_delete,
            rgy_show,
            rgy_wake,
            xdnd_position,
            xdnd_status,
            xdnd_drop,
            xdnd_finished,
            xdnd_selection,
            xdnd_action_copy,
            text_uri_list,
            xdnd_drop_prop,
            xdnd_source: 0,
            last_press: None,
            field_click: None,
            tab_click: None,
            cursor: None,
            resize_cursor: None,
            v_resize_cursor: None,
            worn: None,
            origin: (0, 0),
            dragging: false,
            dragging_calc: false,
            dragging_calc_scroll: false,
            dragging_calc_plot: None,
            dragging_calc_plot_pan: None,
            plot_click: None,
            plot_div_click: None,
            calc_click: None,
            tab_drag: TabDrag::default(),
            edge_drag: EdgeDrag::default(),
            move_drag: None,
            edge_click: None,
            tray_show_until_ms: 0,
            hover_point: None,
            resize_edge: None,
            ctrl_alt_held: false,
            plot_canvas_told: None,
        })
    }

    /// The canvas event the last paint owes the model, if the canvas is not what was last told.
    fn plot_canvas_painted(&mut self) -> Option<Option<rgy_launcher::layout::PlotCanvasSize>> {
        let canvas = self.renderer.calc_plot_size();
        let told = self.plot_canvas_told.get_or_insert(None);
        if canvas == *told {
            return None;
        }
        *told = canvas;
        Some(canvas)
    }

    pub fn with_lang(mut self, lang: Lang) -> X11Window {
        self.lang = lang;
        let text = Text::for_lang(lang);
        self.view.placeholder = text.placeholder.to_string();
        if let Some(tray) = self.tray.as_mut() {
            tray.set_text(text);
        }
        self
    }

    pub fn set_colours(&mut self, theme: Theme, alpha: u32) {
        let changed = self.colours != theme || self.alpha != alpha;
        if self.alpha != alpha {
            apply_opacity(self.display, self.win, alpha);
        }
        self.colours = theme;
        self.alpha = alpha;
        if changed && self.visible {
            self.repaint();
        }
    }

    pub fn set_anchor(&mut self, x: u32, y: u32) {
        self.anchor = geometry::clamp_anchor(x, y);
        self.place();
    }

    /// Numeric X window id cast to a pointer for shared hotkey-guard signatures.
    pub fn hwnd(&self) -> *mut c_void {
        self.win as usize as *mut c_void
    }

    /// Always `Accepted` on X11 (parity with Windows).
    pub fn compositor(&self) -> Compositor {
        Compositor::Accepted
    }

    /// Always `PerMonitor` on X11.
    pub fn awareness(&self) -> Awareness {
        Awareness::PerMonitor
    }

    pub fn tray_error(&self) -> Option<&str> {
        self.tray_error.as_deref()
    }

    /// Remaining vertical space below the anchor, in model units.
    pub fn work_area_height(&self) -> u32 {
        let h = if self.display.is_null() {
            0
        } else {
            unsafe { xlib::XDisplayHeight(self.display, self.screen) }.max(0) as u32
        };
        geometry::rows_height(h, self.scale, self.anchor.1)
    }

    pub fn view(&self) -> &View {
        &self.view
    }

    /// Installs `view` and repaints immediately when visible.
    pub fn set_view(&mut self, view: View) {
        self.install(view);
        if self.visible {
            self.repaint();
        }
    }

    /// Stores `view` and applies opacity/anchor/zoom without repainting.
    fn install(&mut self, mut view: View) {
        view.placeholder = Text::for_lang(self.lang).placeholder.to_string();
        self.colours = view.theme;
        if self.alpha != view.alpha {
            self.alpha = view.alpha;
            apply_opacity(self.display, self.win, self.alpha);
        }
        let anchor = geometry::clamp_anchor(view.anchor.0, view.anchor.1);
        if anchor != self.anchor {
            self.anchor = anchor;
            self.place();
        }
        let zoom = view.zoom.clamped();
        if zoom != self.zoom {
            self.zoom = zoom;
            self.scale = scale_of(zoom, SCALE_PERCENT);
            self.renderer.set_scale(self.scale);
            // Skip resize before the driver sets the initial non-zero size.
            let (width, height) = self.model;
            if width > 0 && height > 0 {
                self.resize_inner(width, height, false);
            }
        }
        self.backdrop_sampling = view.backdrop_sampling;
        self.view = view;
    }

    /// Resizes to `(width, height)` in model units and repaints.
    pub fn resize(&mut self, width: i32, height: i32) {
        self.resize_inner(width, height, true);
    }

    fn resize_inner(&mut self, width: i32, height: i32, repaint: bool) {
        self.model = (width, height);
        let (dw, dh) = self.device_size();
        let spot = geometry::spot_on(self.work_area(), dw, dh, self.anchor);
        let mw = model_pixels(spot.width.max(0) as u32, self.scale);
        let mh = model_pixels(spot.height.max(0) as u32, self.scale);
        // X11 rejects zero-sized windows.
        let w = device_pixels(mw, self.scale).max(1) as i32;
        let h = device_pixels(mh, self.scale).max(1) as i32;
        self.fitted = (mw, mh);
        if self.width == w && self.height == h {
            if repaint && self.visible {
                self.repaint();
            }
            return;
        }
        self.width = w;
        self.height = h;
        // Left-edge drags shift `x` so the right edge stays anchored.
        match self.edge_drag.left_for(w) {
            Some(x) => {
                self.origin.0 = x;
                unsafe {
                    xlib::XMoveResizeWindow(
                        self.display,
                        self.win,
                        x as c_int,
                        self.origin.1 as c_int,
                        w as c_uint,
                        h as c_uint,
                    );
                }
            }
            None => unsafe {
                xlib::XResizeWindow(self.display, self.win, w as c_uint, h as c_uint);
            },
        }
        if repaint {
            self.repaint();
        }
    }

    fn device_size(&self) -> (i32, i32) {
        (
            device_pixels(self.model.0.max(0) as u32, self.scale) as i32,
            device_pixels(self.model.1.max(0) as u32, self.scale) as i32,
        )
    }

    /// `_NET_WORKAREA` queried fresh (falls back to full screen).
    fn work_area(&self) -> geometry::WorkArea {
        let (sw, sh) = self.screen_size();
        work_area_of_screen(
            work_area(self.display, self.root_window(), self.screen),
            sw,
            sh,
        )
    }

    fn root_window(&self) -> u64 {
        if self.display.is_null() {
            return 0;
        }
        // SAFETY: the display is live for the window's whole life.
        unsafe { xlib::XDefaultRootWindow(self.display) }
    }
    fn screen_size(&self) -> (i32, i32) {
        if self.display.is_null() {
            return (0, 0);
        }
        unsafe {
            (
                xlib::XDisplayWidth(self.display, self.screen),
                xlib::XDisplayHeight(self.display, self.screen),
            )
        }
    }

    fn place(&mut self) {
        let spot = geometry::spot_on(self.work_area(), self.width, self.height, self.anchor);
        self.origin = (spot.x, spot.y);
        unsafe {
            xlib::XMoveResizeWindow(
                self.display,
                self.win,
                spot.x as c_int,
                spot.y as c_int,
                spot.width.max(1) as c_uint,
                spot.height.max(1) as c_uint,
            );
        }
    }

    /// Enable or disable pre-show backdrop sampling.
    pub fn set_backdrop_sampling(&mut self, enabled: bool) {
        self.backdrop_sampling = enabled;
    }

    /// Sample the desktop pixels immediately behind the launcher bar as a 16x8 RGB grid.
    pub fn sample_backdrop(&mut self) -> Vec<rgy_launcher::Rgb> {
        if self.display.is_null() {
            return Vec::new();
        }
        let root = self.root_window();
        if !self.visible {
            self.place();
            return xlib::sample_root_region(
                self.display,
                root,
                self.origin.0,
                self.origin.1,
                self.width.max(1) as u32,
                self.height.clamp(1, 240) as u32,
            );
        }
        let strip = self.height.clamp(1, 48);
        let sy = if self.origin.1 >= strip {
            self.origin.1 - strip
        } else {
            self.origin.1 + self.height.max(1)
        };
        xlib::sample_root_region(
            self.display,
            root,
            self.origin.0,
            sy,
            self.width.max(1) as u32,
            strip as u32,
        )
    }

    pub fn show(&mut self) {
        self.place();
        unsafe {
            xlib::XMapRaised(self.display, self.win);
            xlib::XSetInputFocus(
                self.display,
                self.win,
                xlib::RevertToParent as c_int,
                xlib::CurrentTime as c_ulong,
            );
        }
        self.visible = true;
        self.clock_running = true;
        self.repaint();
    }

    pub fn hide(&mut self) {
        unsafe {
            xlib::XUnmapWindow(self.display, self.win);
        }
        self.visible = false;
        self.clock_running = false;
        self.last_press = None;
        self.field_click = None;
        self.hover_point = None;
        self.ctrl_alt_held = false;
        self.resize_edge = None;
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn is_on_the_screen(&self) -> bool {
        self.visible && self.win != 0
    }

    /// Renders into client memory and uploads the complete frame via `XPutImage`.
    pub fn repaint(&mut self) {
        if self.display.is_null() || self.gc.is_null() || self.image.is_null() {
            return;
        }
        self.renderer.resize(self.fitted.0, self.fitted.1);
        self.renderer.set_overlay(
            self.hover_point,
            self.edge_drag.edge.or(self.resize_edge),
            self.edge_drag.is_active(),
        );
        self.renderer.set_ctrl_alt(self.ctrl_alt_held);
        let (pw, ph) = self.renderer.draw(&self.view, self.lang);
        if pw == 0 || ph == 0 {
            return;
        }
        if pw > self.image_w || ph > self.image_h {
            self.grow_image(pw, ph);
            if self.buffer.is_null() || self.image.is_null() {
                return;
            }
        }
        // Copy tightly packed ARGB surface into strided XImage buffer.
        let stride = self.image_w as usize;
        let surface = &self.renderer.surface;
        // SAFETY: the buffer holds `image_w * image_h` u32s, and `pw`/`ph` are inside those bounds after the growth above.
        let out =
            unsafe { core::slice::from_raw_parts_mut(self.buffer, stride * self.image_h as usize) };
        for row in 0..ph as usize {
            let from = row * pw as usize;
            let to = row * stride;
            for col in 0..pw as usize {
                out[to + col] = crate::raster::premultiplied_to_x11(surface.pixels[from + col]);
            }
        }
        // SAFETY: the image, the window and the GC are the window's own live handles, and the region is inside the image.
        unsafe {
            xlib::set_image_size(self.image, pw, ph);
            xlib::XPutImage(
                self.display,
                self.win,
                self.gc,
                self.image,
                0,
                0,
                0,
                0,
                pw,
                ph,
            );
            xlib::XFlush(self.display);
        }
    }

    /// Reallocates backing buffer; uses `XFree` because `XDestroyImage` is a C macro.
    fn grow_image(&mut self, width: u32, height: u32) {
        if self.display.is_null() {
            return;
        }
        let w = width.max(self.image_w).max(64);
        let h = height.max(self.image_h).max(64);
        // SAFETY: the handles are this window's, and the old buffer goes back to the allocator that made it.
        unsafe {
            if !self.image.is_null() {
                xlib::XFree(self.image);
                self.image = core::ptr::null_mut();
            }
            if !self.buffer.is_null() {
                xlib::free(self.buffer.cast::<c_void>());
                self.buffer = core::ptr::null_mut();
            }
            let bytes = (w as usize).saturating_mul(h as usize).saturating_mul(4);
            let buffer = xlib::malloc(bytes).cast::<u32>();
            if buffer.is_null() {
                return;
            }
            let depth = xlib::XDefaultDepth(self.display, self.screen).max(24) as c_uint;
            let visual = xlib::XDefaultVisual(self.display, self.screen);
            let image = xlib::XCreateImage(
                self.display,
                visual,
                depth,
                xlib::ZPixmap,
                0,
                buffer.cast::<c_char>(),
                w,
                h,
                32,
                (w * 4) as c_int,
            );
            if image.is_null() {
                xlib::free(buffer.cast::<c_void>());
                return;
            }
            self.buffer = buffer;
            self.image = image;
            self.image_w = w;
            self.image_h = h;
        }
    }

    /// No-op on X11; `pump`'s `poll` timeout is the clock.
    pub fn start_clock(&self) {
        // Intentionally empty: the poll timeout is the clock.
    }

    pub fn stop_clock(&self) {
        // Intentionally empty: the timeout stops with the visibility.
    }

    /// No-op on X11; hotkey grabs arrive directly inside `pump`.
    pub fn post_toggle(&self) {
        // Intentionally empty: the hotkey does not post on X11.
    }

    /// Polls X11, wake pipe, and single-instance socket; drains `XPending` after every poll.
    pub fn pump(&mut self, mut on_event: impl FnMut(Event) -> Control) -> Result<(), String> {
        let x_fd = unsafe { xlib::XConnectionNumber(self.display) };
        let wake_fd = runtime::wake_read_fd();
        let poll_in = xlib::POLLIN as core::ffi::c_short;
        loop {
            let sole_fd = crate::sole::listen_fd();
            let tray_fd = self.tray.as_ref().map_or(-1, crate::tray::Tray::fd);
            // Negative fds are ignored by `poll`.
            let mut fds = [
                xlib::pollfd {
                    fd: if x_fd >= 0 { x_fd } else { -1 },
                    events: poll_in,
                    revents: 0,
                },
                xlib::pollfd {
                    fd: if wake_fd >= 0 { wake_fd } else { -1 },
                    events: poll_in,
                    revents: 0,
                },
                xlib::pollfd {
                    fd: if sole_fd >= 0 { sole_fd } else { -1 },
                    events: poll_in,
                    revents: 0,
                },
                xlib::pollfd {
                    fd: if tray_fd >= 0 { tray_fd } else { -1 },
                    events: poll_in,
                    revents: 0,
                },
            ];
            let timeout = tick_timeout(
                self.visible && self.clock_running,
                self.renderer.is_animating(),
            );
            // SAFETY: `fds` is three contiguous pollfds that outlive the call; poll only reads `fd`/`events` and writes `revents`.
            let rc = unsafe { xlib::poll(fds.as_mut_ptr(), fds.len(), timeout as c_int) };
            if rc < 0 {
                continue;
            }
            if rc == 0 && self.visible {
                if !self.apply(on_event(Event::Tick)) {
                    return Ok(());
                }
            }

            // Drain buffered X events even on tick so queued keys are not delayed.
            let mut quit = false;
            while unsafe { xlib::XPending(self.display) } > 0 {
                let mut ev = blank_event();
                // SAFETY: the display is live and `ev` is a writable XEvent.
                unsafe { xlib::XNextEvent(self.display, &mut ev) };
                if !self.dispatch(&mut ev, &mut on_event) {
                    quit = true;
                    break;
                }
            }
            if quit {
                return Ok(());
            }
            // The paint has said how large the plot's canvas is; tell the model when it moved.
            if let Some(canvas) = self.plot_canvas_painted()
                && !self.apply(on_event(Event::PlotCanvas(canvas)))
            {
                return Ok(());
            }

            if (fds[1].revents & poll_in) != 0 {
                let mut buf = [0u8; 32];
                let mut woken = false;
                loop {
                    // SAFETY: `buf` is writable; read on the non-blocking pipe returns <= 0 on EAGAIN.
                    let n = unsafe { xlib::read(wake_fd, buf.as_mut_ptr() as *mut c_void, 32) };
                    if n <= 0 {
                        break;
                    }
                    woken = true;
                }
                if woken && !self.apply(on_event(Event::Wake)) {
                    return Ok(());
                }
            }

            if (fds[2].revents & poll_in) != 0
                && let Some(req) = crate::sole::accept_request()
            {
                let ev = match req {
                    crate::sole::SoleRequest::Show => Event::Show,
                    crate::sole::SoleRequest::Toggle => Event::Toggle,
                    crate::sole::SoleRequest::OpenTabFilter(path) => Event::OpenTabFilter(path),
                };
                if !self.deliver(ev, &mut on_event) {
                    return Ok(());
                }
            }

            if fds[3].revents != 0 {
                let events = self
                    .tray
                    .as_mut()
                    .map_or_else(Vec::new, crate::tray::Tray::read_events);
                for event in events {
                    if event == Event::Show {
                        self.tray_show_until_ms = xlib::monotonic_ms().saturating_add(500);
                    }
                    if !self.deliver(event, &mut on_event) {
                        return Ok(());
                    }
                }
            }

            if self.visible && self.renderer.is_animating() {
                self.repaint();
            }
        }
    }

    fn dispatch(
        &mut self,
        ev: &mut xlib::XEvent,
        on_event: &mut impl FnMut(Event) -> Control,
    ) -> bool {
        let t = xlib::ev_type(ev) as i32;
        if t == k::Expose {
            if crate::tray::on_expose(ev) {
                return true;
            }
            if xlib::ev_window(ev) as u64 == self.win {
                self.repaint();
            }
            return true;
        }
        if t == k::SelectionRequest {
            crate::actions::serve_selection_request(ev);
            return true;
        }
        if t == k::MappingNotify {
            return true;
        }
        if t == k::ClientMessage {
            return self.on_client_message(ev, on_event);
        }
        if t == k::SelectionNotify && xlib::ev_window(ev) as u64 == self.win {
            return self.on_selection_notify(ev, on_event);
        }
        if t == k::KeyPress {
            self.sync_ctrl_alt_key(ev, true);
            return self.on_key_press(ev, on_event);
        }
        if t == k::KeyRelease {
            self.sync_ctrl_alt_key(ev, false);
            return true;
        }
        if xlib::ev_window(ev) as u64 == self.win {
            if t == k::ButtonPress && xlib::ev_button(ev) == BUTTON2 {
                let x = model_pixels(xlib::ev_x(ev).max(0) as u32, self.scale) as i32;
                let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                if let Some(index) = self.renderer.tab_at(x, y, &self.view) {
                    return self.deliver(Event::Mouse(Mouse::TabMiddleClick { index }), on_event);
                }
                return true;
            }
            if t == k::ButtonPress && xlib::ev_button(ev) == BUTTON3 {
                let x = model_pixels(xlib::ev_x(ev).max(0) as u32, self.scale) as i32;
                let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                let dragging = self.tab_drag.is_active() || self.dragging;
                if !dragging && let Some(index) = self.renderer.tab_at(x, y, &self.view) {
                    return self.deliver(Event::Mouse(Mouse::TabContext { index }), on_event);
                }
                let over = self.renderer.field_at(x, y, &self.view);
                if let Some(mouse) =
                    right_click_event(over, dragging, x.max(0) as u32, y.max(0) as u32)
                {
                    return self.deliver(Event::Mouse(mouse), on_event);
                }
                return true;
            }
            if t == k::ButtonPress && xlib::ev_button(ev) == k::Button1 {
                let x = model_pixels(xlib::ev_x(ev).max(0) as u32, self.scale) as i32;
                let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                let state = xlib::ev_state(ev);
                if geometry::on_grip(self.model.0, x, y) {
                    let root = (
                        xlib::ev_x(ev) + self.origin.0,
                        xlib::ev_y(ev) + self.origin.1,
                    );
                    self.move_drag = Some(MoveDrag::start(root, self.origin));
                    self.field_click = None;
                    self.tab_click = None;
                    return true;
                }
                if self.renderer.backdrop_banner_at(x, y) {
                    self.field_click = None;
                    self.tab_click = None;
                    return self.deliver(Event::Mouse(Mouse::BackdropBanner), on_event);
                }
                if self.renderer.settings_filter_at(x, y, &self.view) {
                    self.field_click = None;
                    self.tab_click = None;
                    return self.deliver(Event::Mouse(Mouse::SettingsFilter), on_event);
                }
                if let Some(index) = self.renderer.settings_tab_at(x, y, &self.view) {
                    self.field_click = None;
                    self.tab_click = None;
                    return self.deliver(Event::Mouse(Mouse::SettingsTab { index }), on_event);
                }
                // Hit-test order: overlays/controls, calc pane, star, `+`, tabs, field, resize edges.
                if self.renderer.hover_settings_at(x, y) {
                    self.field_click = None;
                    self.tab_click = None;
                    return self.deliver(Event::Mouse(Mouse::QuickSettings), on_event);
                }
                if self.renderer.hover_mode_at(x, y) {
                    self.field_click = None;
                    self.tab_click = None;
                    return self.deliver(Event::Mouse(Mouse::QuickMode), on_event);
                }
                if self.renderer.calc_plot_copy_at(x, y) {
                    self.field_click = None;
                    self.tab_click = None;
                    self.plot_div_click = None;
                    let svg = crate::decode::shift_of(state);
                    return self.deliver(Event::Mouse(Mouse::CasPlotCopy { svg }), on_event);
                }
                if self.renderer.calc_plot_expand_at(x, y) {
                    self.field_click = None;
                    self.tab_click = None;
                    self.plot_div_click = None;
                    return self.deliver(Event::Mouse(Mouse::CasPlotExpandToggle), on_event);
                }
                if self.renderer.calc_load_at(x, y) {
                    self.field_click = None;
                    self.tab_click = None;
                    self.plot_div_click = None;
                    return self.deliver(Event::Mouse(Mouse::CasLoad), on_event);
                }
                if self.renderer.calc_save_at(x, y) {
                    self.field_click = None;
                    self.tab_click = None;
                    self.plot_div_click = None;
                    return self.deliver(Event::Mouse(Mouse::CasSave), on_event);
                }
                if let Some((rx, ry, rw, rh)) = self.renderer.calc_plot_canvas_rect()
                    && x >= rx
                    && x < rx + rw
                    && y >= ry
                    && y < ry + rh
                {
                    let now_t = xlib::ev_time(ev);
                    let is_dbl = self.plot_click.is_some_and(|(bt, bx, by)| {
                        now_t.wrapping_sub(bt) <= 500 && (x - bx).abs() <= 4 && (y - by).abs() <= 4
                    });
                    if is_dbl {
                        self.plot_click = None;
                        self.dragging_calc_plot_pan = None;
                        return self.deliver(Event::Mouse(Mouse::CasPlotReset), on_event);
                    }
                    self.plot_click = Some((now_t, x, y));
                    self.field_click = None;
                    self.tab_click = None;
                    self.dragging = false;
                    self.dragging_calc = false;
                    self.dragging_calc_scroll = false;
                    self.dragging_calc_plot = None;
                    self.dragging_calc_plot_pan = Some((x, y));
                    return self.deliver(Event::Mouse(Mouse::CasPlotFocus), on_event);
                }
                if self.renderer.calc_plot_divider_at(x, y)
                    && let Some(start_h) = self.renderer.calc_plot_current_height()
                {
                    let now_t = xlib::ev_time(ev);
                    let is_dbl = self.plot_div_click.is_some_and(|(bt, bx, by)| {
                        now_t.wrapping_sub(bt) <= DOUBLE_CLICK_MS
                            && (x - bx).abs() <= DOUBLE_CLICK_SLACK
                            && (y - by).abs() <= DOUBLE_CLICK_SLACK
                    });
                    self.field_click = None;
                    self.tab_click = None;
                    self.dragging = false;
                    self.dragging_calc = false;
                    self.dragging_calc_scroll = false;
                    self.dragging_calc_plot_pan = None;
                    if is_dbl {
                        self.plot_div_click = None;
                        self.dragging_calc_plot = None;
                        return self.deliver(Event::Mouse(Mouse::CasPlotExpandToggle), on_event);
                    }
                    self.plot_div_click = Some((now_t, x, y));
                    self.dragging_calc_plot = Some((y, start_h));
                    return true;
                }
                self.plot_div_click = None;
                if let Some(top) = self.renderer.calc_scroll_top_at(x, y, true) {
                    self.field_click = None;
                    self.tab_click = None;
                    self.dragging = false;
                    self.dragging_calc = false;
                    self.dragging_calc_scroll = true;
                    return self.deliver(Event::Mouse(Mouse::CalcScroll { top }), on_event);
                }
                if let Some(pane) = self.view.calc_pane.as_ref()
                    && let Some(index) = self.renderer.calc_index_at(x, y, pane.results_box.text())
                {
                    self.field_click = None;
                    self.tab_click = None;
                    self.dragging = false;
                    let extend = crate::decode::shift_of(state);
                    let mouse = match field_press_count(
                        &mut self.calc_click,
                        xlib::ev_time(ev),
                        xlib::ev_x(ev),
                        xlib::ev_y(ev),
                        extend,
                    ) {
                        2 => {
                            self.dragging_calc = false;
                            self.dragging_calc_scroll = false;
                            self.dragging_calc_plot = None;
                            Mouse::CalcResultDoubleClick { index }
                        }
                        3 => {
                            self.dragging_calc = false;
                            self.dragging_calc_scroll = false;
                            self.dragging_calc_plot = None;
                            Mouse::CalcResultTripleClick
                        }
                        _ => {
                            self.dragging_calc = true;
                            Mouse::CalcResult { index, extend }
                        }
                    };
                    return self.deliver(Event::Mouse(mouse), on_event);
                }
                self.calc_click = None;
                let star = self.renderer.star_at(x, y, &self.view);
                let new_tab = self.renderer.new_tab_at(x, y, &self.view)
                    || self.renderer.hover_new_tab_at(x, y);
                let tab = self.renderer.tab_at(x, y, &self.view);
                let field = self
                    .renderer
                    .index_at(x, y, &self.view.query)
                    .map(|index| (index, crate::decode::shift_of(state)));
                let grab = decode::ctrl_of(state) && decode::alt_of(state);
                let edge = self.renderer.resize_edge_at(x);
                match press_event(star, new_tab, tab, field, grab, edge) {
                    Press::Mouse(mouse) => {
                        let mouse = match mouse {
                            Mouse::Field { index, extend } => {
                                match field_press_count(
                                    &mut self.field_click,
                                    xlib::ev_time(ev),
                                    xlib::ev_x(ev),
                                    xlib::ev_y(ev),
                                    extend,
                                ) {
                                    2 => Mouse::FieldDoubleClick { index },
                                    3 => Mouse::FieldTripleClick,
                                    _ => Mouse::Field { index, extend },
                                }
                            }
                            Mouse::Tab { index } => {
                                self.field_click = None;
                                let now = xlib::ev_time(ev);
                                let double = matches!(
                                    self.tab_click,
                                    Some((prev, prev_time))
                                        if prev == index
                                            && now.saturating_sub(prev_time) <= DOUBLE_CLICK_MS
                                );
                                if double {
                                    self.tab_click = None;
                                    Mouse::TabDoubleClick { index }
                                } else {
                                    self.tab_click = Some((index, now));
                                    Mouse::Tab { index }
                                }
                            }
                            other => {
                                self.field_click = None;
                                self.tab_click = None;
                                other
                            }
                        };
                        self.dragging = matches!(mouse, Mouse::Field { .. });
                        return self.deliver(Event::Mouse(mouse), on_event);
                    }
                    Press::DragTab(index) => {
                        self.field_click = None;
                        self.dragging = false;
                        self.tab_drag.start(index);
                        return true;
                    }
                    Press::Resize(edge) => {
                        self.field_click = None;
                        self.dragging = false;
                        self.tab_drag.end();
                        let now = xlib::ev_time(ev);
                        let is_double = matches!(
                            self.edge_click,
                            Some((prev_edge, prev_time))
                                if prev_edge == edge
                                    && now.saturating_sub(prev_time) <= DOUBLE_CLICK_MS
                        );
                        if is_double {
                            self.edge_click = None;
                            self.resize_edge = None;
                            return self.deliver(Event::Mouse(Mouse::ResizeReset), on_event);
                        }
                        self.edge_click = Some((edge, now));
                        // Start from model width `view.width` so DPI scaling stays consistent.
                        let root_x = xlib::ev_x(ev) + self.origin.0;
                        let start_w = if self.view.width > 0 {
                            self.view.width
                        } else {
                            self.fitted.0
                        };
                        self.edge_drag
                            .start(edge, root_x, start_w, self.origin.0 + self.width);
                        self.resize_edge = Some(edge);
                        self.repaint();
                        return true;
                    }
                    Press::Click => {
                        self.field_click = None;
                    }
                }
            }
            if t == k::LeaveNotify {
                let had = self.hover_point.take().is_some()
                    || core::mem::take(&mut self.ctrl_alt_held)
                    || (!self.edge_drag.is_active() && self.resize_edge.take().is_some());
                if had && self.visible {
                    self.repaint();
                }
                return true;
            }
            if t == k::MotionNotify {
                let x = model_pixels(xlib::ev_x(ev).max(0) as u32, self.scale) as i32;
                let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                let state = xlib::ev_state(ev);
                let prev_over_plus = self.hover_point.is_some_and(|(px, py)| {
                    self.renderer.hover_new_tab_at(px, py)
                        || self.renderer.hover_settings_at(px, py)
                        || self.renderer.hover_mode_at(px, py)
                        || self.renderer.calc_load_at(px, py)
                        || self.renderer.calc_save_at(px, py)
                        || self.renderer.calc_plot_expand_at(px, py)
                        || self.renderer.calc_plot_copy_at(px, py)
                });
                let new_over_plus = self.renderer.hover_new_tab_at(x, y)
                    || self.renderer.hover_settings_at(x, y)
                    || self.renderer.hover_mode_at(x, y)
                    || self.renderer.calc_load_at(x, y)
                    || self.renderer.calc_save_at(x, y)
                    || self.renderer.calc_plot_expand_at(x, y)
                    || self.renderer.calc_plot_copy_at(x, y);
                let prev_over_plot_div = self
                    .hover_point
                    .is_some_and(|(px, py)| self.renderer.calc_plot_divider_at(px, py));
                let new_over_plot_div = self.renderer.calc_plot_divider_at(x, y);
                let over = (self.renderer.field_at(x, y, &self.view)
                    || self.renderer.calc_results_at(x, y))
                    && !new_over_plus;
                let hovered_edge = self.renderer.resize_edge_at(x);
                let ctrl_alt = decode::ctrl_of(state) && decode::alt_of(state);
                let pointer = if self.dragging_calc_plot.is_some() || new_over_plot_div {
                    Pointer::VerticalResize
                } else {
                    cursor_for(
                        over,
                        hovered_edge.is_some(),
                        ctrl_alt,
                        self.edge_drag.is_active(),
                    )
                };
                self.wear(pointer);
                let new_edge = if self.edge_drag.is_active() {
                    self.edge_drag.edge
                } else if ctrl_alt {
                    hovered_edge
                } else {
                    None
                };
                let edge_changed = new_edge != self.resize_edge;
                let prev_ctrl_alt = self.ctrl_alt_held;
                let prev_plus = rgy_launcher::show_hover_new_tab(
                    self.view.tabs.len(),
                    self.view.mode,
                    prev_ctrl_alt,
                    self.hover_point.is_some(),
                );
                let new_plus = rgy_launcher::show_hover_new_tab(
                    self.view.tabs.len(),
                    self.view.mode,
                    ctrl_alt,
                    true,
                );
                let plot_active = self
                    .view
                    .calc_pane
                    .as_ref()
                    .is_some_and(|p| p.plot.is_some());
                let hover_changed = (plot_active
                    && self.hover_point.map(|(px, _)| px / 2) != Some(x / 2))
                    || (self.view.hover_highlight
                        && (self.hover_point.map(|(_, py)| py / 4) != Some(y / 4)
                            || self.hover_point.is_none()));
                self.resize_edge = new_edge;
                self.ctrl_alt_held = ctrl_alt;
                self.hover_point = Some((x, y));
                if (edge_changed
                    || hover_changed
                    || ctrl_alt != prev_ctrl_alt
                    || new_plus != prev_plus
                    || new_over_plus != prev_over_plus
                    || new_over_plot_div != prev_over_plot_div)
                    && !self.edge_drag.is_active()
                    && self.visible
                {
                    self.repaint();
                }
            }
            if t == k::MotionNotify && self.move_drag.is_some() {
                let root = (
                    xlib::ev_x(ev) + self.origin.0,
                    xlib::ev_y(ev) + self.origin.1,
                );
                if let Some(drag) = self.move_drag {
                    let (x, y) = drag.origin_at(root, self.work_area(), (self.width, self.height));
                    if (x, y) != self.origin {
                        self.origin = (x, y);
                        unsafe {
                            xlib::XMoveWindow(self.display, self.win, x as c_int, y as c_int);
                        }
                    }
                }
                return true;
            }
            if t == k::MotionNotify && self.edge_drag.is_active() {
                // Left-edge drags move the window, so read pointer in root coords.
                let was_left = self.edge_drag.edge == Some(ResizeEdge::Left);
                let root_x = xlib::ev_x(ev) + self.origin.0;
                if let Some(mut mouse) =
                    motion_event(&mut self.edge_drag, xlib::ev_state(ev), root_x, self.scale)
                {
                    if matches!(mouse, Mouse::ResizeEnd { .. }) {
                        self.resize_edge = None;
                        if was_left {
                            mouse = Mouse::ResizeEnd {
                                across: self.current_across(),
                            };
                        }
                    }
                    return self.deliver(Event::Mouse(mouse), on_event);
                }
                return true;
            }
            if t == k::MotionNotify && self.tab_drag.is_active() {
                let x = model_pixels(xlib::ev_x(ev).max(0) as u32, self.scale) as i32;
                let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                let to = self.renderer.tab_at(x, y, &self.view);
                if let Some(mouse) = self.tab_drag.motion(to) {
                    return self.deliver(Event::Mouse(mouse), on_event);
                }
                return true;
            }
            if t == k::MotionNotify && self.dragging {
                let x = model_pixels(xlib::ev_x(ev).max(0) as u32, self.scale) as i32;
                let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                if let Some(index) = self.renderer.index_at(x, y, &self.view.query) {
                    return self.deliver(Event::Mouse(Mouse::FieldDrag { index }), on_event);
                }
            }
            if t == k::MotionNotify
                && let Some((lx, ly)) = self.dragging_calc_plot_pan
            {
                let x = model_pixels(xlib::ev_x(ev).max(0) as u32, self.scale) as i32;
                let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                self.dragging_calc_plot_pan = Some((x, y));
                if let Some((_, _, rw, rh)) = self.renderer.calc_plot_canvas_rect()
                    && rw > 0
                    && rh > 0
                    && (x != lx || y != ly)
                {
                    return self.deliver(
                        Event::Mouse(Mouse::CasPlotDrag {
                            dx_px: x - lx,
                            dy_px: y - ly,
                            plot_w: rw as u32,
                            plot_h: rh as u32,
                        }),
                        on_event,
                    );
                }
                return true;
            }
            if t == k::MotionNotify
                && let Some((grab_y, start_h)) = self.dragging_calc_plot
            {
                let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                let height = (i32::from(start_h) + (y - grab_y)).clamp(
                    rgy_launcher::layout::PLOT_MIN_HEIGHT as i32,
                    rgy_launcher::layout::PLOT_MAX_HEIGHT as i32,
                ) as u16;
                return self.deliver(Event::Mouse(Mouse::CasPlotResize { height }), on_event);
            }
            if t == k::MotionNotify && self.dragging_calc_scroll {
                let x = model_pixels(xlib::ev_x(ev).max(0) as u32, self.scale) as i32;
                let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                if let Some(top) = self.renderer.calc_scroll_top_at(x, y, false) {
                    return self.deliver(Event::Mouse(Mouse::CalcScroll { top }), on_event);
                }
                return true;
            }
            if t == k::MotionNotify && self.dragging_calc {
                let x = model_pixels(xlib::ev_x(ev).max(0) as u32, self.scale) as i32;
                let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                if let Some(top) = self.renderer.calc_scroll_top_at(x, y, true) {
                    self.field_click = None;
                    self.tab_click = None;
                    self.dragging = false;
                    self.dragging_calc = false;
                    self.dragging_calc_scroll = true;
                    return self.deliver(Event::Mouse(Mouse::CalcScroll { top }), on_event);
                }
                if let Some(pane) = self.view.calc_pane.as_ref() {
                    let index = self
                        .renderer
                        .calc_index_clamped(x, y, pane.results_box.text());
                    return self.deliver(Event::Mouse(Mouse::CalcResultDrag { index }), on_event);
                }
            }
            if t == k::ButtonRelease {
                self.dragging = false;
                self.dragging_calc = false;
                self.dragging_calc_scroll = false;
                self.dragging_calc_plot = None;
                self.dragging_calc_plot_pan = None;
                self.tab_drag.end();
                if self.move_drag.take().is_some() {
                    let anchor = geometry::anchor_of(
                        self.work_area(),
                        self.origin,
                        (self.width, self.height),
                    );
                    return self.deliver(
                        Event::Mouse(Mouse::Moved {
                            across: Some(anchor.0),
                            down: Some(anchor.1),
                        }),
                        on_event,
                    );
                }
                let was_left = self.edge_drag.edge == Some(ResizeEdge::Left);
                if let Some(mut mouse) = release_event(&mut self.edge_drag) {
                    self.resize_edge = None;
                    if was_left {
                        mouse = Mouse::ResizeEnd {
                            across: self.current_across(),
                        };
                    }
                    return self.deliver(Event::Mouse(mouse), on_event);
                }
            }
            if t == k::ButtonPress {
                let btn = xlib::ev_button(ev);
                let state = xlib::ev_state(ev);
                if (state & k::ControlMask) != 0
                    && (state & k::Mod1Mask) == 0
                    && (btn == k::Button4 || btn == k::Button5)
                {
                    let dir = if btn == k::Button4 { 1 } else { -1 };
                    return self.deliver(Event::Mouse(Mouse::ZoomWheel(dir)), on_event);
                }
                if (btn == k::Button4 || btn == k::Button5)
                    && let Some((rx, ry, rw, rh)) = self.renderer.calc_plot_canvas_rect()
                {
                    let x = model_pixels(xlib::ev_x(ev).max(0) as u32, self.scale) as i32;
                    let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                    if x >= rx && x < rx + rw && y >= ry && y < ry + rh && rw > 0 && rh > 0 {
                        let notches = if btn == k::Button4 { 1 } else { -1 };
                        let fx_pm = (((x - rx) as u32 * 1000) / rw as u32).min(1000) as u16;
                        let fy_pm = (((y - ry) as u32 * 1000) / rh as u32).min(1000) as u16;
                        return self.deliver(
                            Event::Mouse(Mouse::CasPlotZoom {
                                notches,
                                fx_pm,
                                fy_pm,
                            }),
                            on_event,
                        );
                    }
                }
                let mut last = self.last_press.take();
                let mouse = mouse_event(
                    btn,
                    xlib::ev_x(ev),
                    xlib::ev_y(ev),
                    xlib::ev_time(ev),
                    &mut last,
                    self.scale,
                );
                self.last_press = last;
                if let Some(mouse) = mouse {
                    return self.deliver(Event::Mouse(mouse), on_event);
                }
                return true;
            }
            if t == k::FocusOut && focus_out_hides(xlib::ev_mode(ev), self.visible) {
                self.ctrl_alt_held = false;
                // Ignore transient FocusOut right after tray click/double-click.
                if xlib::monotonic_ms() < self.tray_show_until_ms {
                    return true;
                }
                return self.deliver(Event::FocusLost, on_event);
            }
            return true;
        }
        if t == k::ButtonPress || t == k::ButtonRelease {
            if t == k::ButtonPress {
                if let Some(event) = crate::tray::on_event(ev) {
                    if event == Event::Show {
                        self.tray_show_until_ms = xlib::monotonic_ms().saturating_add(500);
                    }
                    return self.deliver(event, on_event);
                }
            }
            return true;
        }
        if let Some(event) = event_of_type(t) {
            if xlib::ev_window(ev) as u64 == self.win {
                return self.deliver(event, on_event);
            }
        }
        true
    }

    /// Compute horizontal anchor permille (`0..=1000`) from `self.origin.0` and the current work area so left-edge drags persist `overlay.x`.
    fn current_across(&self) -> Option<u32> {
        let (wx, _wy, ww, _wh) = self.work_area();
        let room = (ww - self.width).max(0);
        if room == 0 {
            return Some(500);
        }
        let offset = (self.origin.0 - wx).clamp(0, room) as u64;
        let room = room as u64;
        Some(((offset * 1000 + room / 2) / room) as u32)
    }

    fn on_client_message(
        &mut self,
        ev: &mut xlib::XEvent,
        on_event: &mut impl FnMut(Event) -> Control,
    ) -> bool {
        if let Some(event) = crate::tray::on_event(ev) {
            if event == Event::Show {
                self.tray_show_until_ms = xlib::monotonic_ms().saturating_add(500);
            }
            return self.deliver(event, on_event);
        }
        let mt = xlib::ev_message_type(ev) as u64;
        if mt == self.wm_delete {
            return self.deliver(Event::Quit, on_event);
        }
        if mt == self.wm_protocols && xlib::ev_client_data(ev, 0) as u64 == self.wm_delete {
            return self.deliver(Event::Quit, on_event);
        }
        if mt == self.rgy_show {
            return self.deliver(Event::Show, on_event);
        }
        if mt == self.rgy_wake {
            return self.deliver(Event::Wake, on_event);
        }
        if mt == self.xdnd_position {
            let source = xlib::ev_client_data(ev, 0) as u64;
            self.xdnd_source = source;
            if source != 0 {
                let data: [c_long; 5] = [
                    self.win as c_long,
                    1, // accept drop
                    0,
                    0,
                    self.xdnd_action_copy as c_long,
                ];
                let mut reply = blank_event();
                xlib::set_client_message(&mut reply, source, self.xdnd_status, 32, &data);
                unsafe {
                    xlib::XSendEvent(self.display, source, 0, 0, &mut reply);
                    xlib::XFlush(self.display);
                }
            }
            return true;
        }
        if mt == self.xdnd_drop {
            let source = xlib::ev_client_data(ev, 0) as u64;
            let time = xlib::ev_client_data(ev, 2) as xlib::Time;
            self.xdnd_source = source;
            unsafe {
                xlib::XConvertSelection(
                    self.display,
                    self.xdnd_selection,
                    self.text_uri_list,
                    self.xdnd_drop_prop,
                    self.win,
                    time,
                );
                xlib::XFlush(self.display);
            }
            return true;
        }
        true
    }

    fn on_selection_notify(
        &mut self,
        ev: &xlib::XEvent,
        on_event: &mut impl FnMut(Event) -> Control,
    ) -> bool {
        let prop = xlib::ev_notify_property(ev);
        let mut dropped_paths: Vec<String> = Vec::new();
        if prop != 0 {
            let mut actual_type: xlib::Atom = 0;
            let mut actual_format: c_int = 0;
            let mut nitems: c_ulong = 0;
            let mut bytes_after: c_ulong = 0;
            let mut data: *mut u8 = core::ptr::null_mut();
            let rc = unsafe {
                xlib::XGetWindowProperty(
                    self.display,
                    self.win,
                    prop,
                    0,
                    65536,
                    1,
                    0,
                    &mut actual_type,
                    &mut actual_format,
                    &mut nitems,
                    &mut bytes_after,
                    &mut data,
                )
            };
            if rc == xlib::Success && !data.is_null() && nitems > 0 {
                let bytes = unsafe { core::slice::from_raw_parts(data, nitems as usize) };
                if let Ok(text) = core::str::from_utf8(bytes) {
                    dropped_paths = decode_file_uris(text);
                }
                unsafe {
                    xlib::XFree(data.cast::<c_void>());
                }
            }
        }
        let source = self.xdnd_source;
        self.xdnd_source = 0;
        if source != 0 {
            let accepted = if !dropped_paths.is_empty() { 1 } else { 0 };
            let data: [c_long; 5] = [
                self.win as c_long,
                accepted,
                if accepted == 1 {
                    self.xdnd_action_copy as c_long
                } else {
                    0
                },
                0,
                0,
            ];
            let mut reply = blank_event();
            xlib::set_client_message(&mut reply, source, self.xdnd_finished, 32, &data);
            unsafe {
                xlib::XSendEvent(self.display, source, 0, 0, &mut reply);
                xlib::XFlush(self.display);
            }
        }
        match dropped_paths.len() {
            0 => true,
            1 => self.deliver(Event::DropPath(dropped_paths.remove(0)), on_event),
            _ => self.deliver(Event::DropPaths(dropped_paths), on_event),
        }
    }

    /// Update `ctrl_alt_held` from a `KeyPress` or `KeyRelease` on our window and repaint immediately if the modifier chord changed.
    fn sync_ctrl_alt_key(&mut self, ev: &xlib::XEvent, pressed: bool) {
        if xlib::ev_window(ev) as u64 != self.win {
            return;
        }
        let keysym = unsafe { xlib::XLookupKeysym(ev, 0 as c_int) as u64 };
        let new_ctrl_alt = ctrl_alt_after_key(xlib::ev_state(ev), keysym, pressed);
        if new_ctrl_alt && self.hover_point.is_none() {
            let mut root_ret: xlib::Window = 0;
            let mut child_ret: xlib::Window = 0;
            let mut root_x: c_int = 0;
            let mut root_y: c_int = 0;
            let mut win_x: c_int = 0;
            let mut win_y: c_int = 0;
            let mut mask: c_uint = 0;
            let ok = unsafe {
                xlib::XQueryPointer(
                    self.display,
                    self.win,
                    &mut root_ret,
                    &mut child_ret,
                    &mut root_x,
                    &mut root_y,
                    &mut win_x,
                    &mut win_y,
                    &mut mask,
                )
            };
            if ok != 0 && win_x >= 0 && win_x < self.width && win_y >= 0 && win_y < self.height {
                self.hover_point = Some((
                    model_pixels(win_x as u32, self.scale) as i32,
                    model_pixels(win_y as u32, self.scale) as i32,
                ));
            }
        }
        if new_ctrl_alt != self.ctrl_alt_held {
            self.ctrl_alt_held = new_ctrl_alt;
            let prev_edge = self.resize_edge;
            if !self.edge_drag.is_active() {
                self.resize_edge = if new_ctrl_alt {
                    self.hover_point
                        .and_then(|(hx, _)| self.renderer.resize_edge_at(hx))
                } else {
                    None
                };
            }
            let edge_changed = self.resize_edge != prev_edge;
            if self.visible && (self.hover_point.is_some() || edge_changed) {
                self.repaint();
            }
        }
    }

    fn on_key_press(
        &mut self,
        ev: &xlib::XEvent,
        on_event: &mut impl FnMut(Event) -> Control,
    ) -> bool {
        if let Some(event) = crate::hotkey::on_key_press(ev) {
            return self.deliver(event, on_event);
        }
        if xlib::ev_window(ev) as u64 != self.win {
            // Passive root-grab key: replay to the focused window instead of feeding field.
            unsafe {
                xlib::XAllowEvents(
                    self.display,
                    xlib::ReplayKeyboard as c_int,
                    xlib::ev_time(ev) as c_ulong,
                );
            }
            return true;
        }
        // Use `XLookupString` for text (Shift/Caps/AltGr); keep level-0 keysym for Ctrl/Alt chords.
        unsafe {
            let state = xlib::ev_state(ev);
            let ctrl = decode::ctrl_of(state);
            let alt = decode::alt_of(state);
            let mut keysym = xlib::XLookupKeysym(ev, 0 as c_int) as u64;
            if keysym == 0 {
                keysym = xlib::XKeycodeToKeysym(
                    self.display,
                    xlib::ev_keycode(ev) as xlib::KeyCode,
                    0 as c_int,
                ) as u64;
            }
            let mut text = [0u8; 32];
            let mut shifted: xlib::KeySym = 0;
            let written = xlib::XLookupString(
                ev,
                text.as_mut_ptr().cast::<c_char>(),
                text.len() as c_int,
                &mut shifted,
                core::ptr::null_mut(),
            );
            // Accept shifted/numpad keysym when level-0 is empty or no Ctrl/Alt is held.
            if (keysym == 0 || (!ctrl && !alt)) && shifted != 0 && shifted != 0xfe20 {
                keysym = shifted as u64;
            }
            let text = if written > 0 {
                &text[..(written as usize).min(text.len())]
            } else {
                &[][..]
            };
            let shift = decode::shift_of(state);
            let key = decode::typed_key(keysym, ctrl, shift, alt, text);
            if let Some(k) = key {
                return self.deliver(Event::Key(k), on_event);
            }
        }
        true
    }

    /// Lazily caches cursors and updates X11 only when the active cursor changes.
    fn wear(&mut self, pointer: Pointer) {
        match pointer {
            Pointer::VerticalResize => {
                if self.v_resize_cursor.is_none() {
                    let made = unsafe { xlib::XCreateFontCursor(self.display, V_RESIZE_CURSOR) };
                    self.v_resize_cursor = (made != 0).then_some(made);
                }
                if let Some(cursor) = self.v_resize_cursor {
                    if self.worn != Some(Pointer::VerticalResize) {
                        unsafe { xlib::XDefineCursor(self.display, self.win, cursor) };
                        self.worn = Some(Pointer::VerticalResize);
                    }
                }
            }
            Pointer::Edge => {
                if self.resize_cursor.is_none() {
                    let made = unsafe { xlib::XCreateFontCursor(self.display, RESIZE_CURSOR) };
                    self.resize_cursor = (made != 0).then_some(made);
                }
                if let Some(cursor) = self.resize_cursor {
                    if self.worn != Some(Pointer::Edge) {
                        unsafe { xlib::XDefineCursor(self.display, self.win, cursor) };
                        self.worn = Some(Pointer::Edge);
                    }
                }
            }
            Pointer::Text => {
                if self.cursor.is_none() {
                    let made = unsafe { xlib::XCreateFontCursor(self.display, TEXT_CURSOR) };
                    self.cursor = (made != 0).then_some(made);
                }
                if let Some(cursor) = self.cursor {
                    if self.worn != Some(Pointer::Text) {
                        unsafe { xlib::XDefineCursor(self.display, self.win, cursor) };
                        self.worn = Some(Pointer::Text);
                    }
                }
            }
            Pointer::None => {
                if self.worn.is_some() {
                    unsafe { xlib::XUndefineCursor(self.display, self.win) };
                    self.worn = None;
                }
            }
        }
    }

    fn deliver(&mut self, event: Event, on_event: &mut impl FnMut(Event) -> Control) -> bool {
        if self.backdrop_sampling
            && !self.visible
            && matches!(
                event,
                Event::Toggle | Event::Show | Event::Settings | Event::OpenTabFilter(_)
            )
        {
            let pixels = self.sample_backdrop();
            let _ = on_event(Event::Backdrop(pixels));
        }
        self.apply(on_event(event))
    }

    /// Applies a `Control`, skipping redundant `Paint` calls via `same_frame` (measured 2026-11-04).
    fn apply(&mut self, control: Control) -> bool {
        match control {
            Control::None => true,
            Control::Show(view, width, height) => {
                self.install(view);
                self.resize_inner(width, height, false);
                self.show();
                true
            }
            Control::Hide => {
                self.hide();
                true
            }
            Control::Paint(view, width, height) => {
                let same =
                    same_frame(&self.view, &view, width, height) && self.model == (width, height);
                self.install(view);
                self.resize_inner(width, height, false);
                if !same && self.visible {
                    self.repaint();
                }
                true
            }
            Control::Quit => false,
        }
    }
}

impl Drop for X11Window {
    fn drop(&mut self) {
        // Drop tray and ungrab hotkeys while `self.display` is still live.
        self.tray = None;
        crate::hotkey::reset();
        // SAFETY: every handle below was made by new() on this display and is still owned here.
        unsafe {
            if !self.display.is_null() {
                if !self.image.is_null() {
                    xlib::XFree(self.image);
                    self.image = core::ptr::null_mut();
                }
                if !self.buffer.is_null() {
                    xlib::free(self.buffer.cast::<c_void>());
                    self.buffer = core::ptr::null_mut();
                }
                if !self.gc.is_null() {
                    xlib::XFreeGC(self.display, self.gc);
                }
                if self.win != 0 {
                    xlib::XDestroyWindow(self.display, self.win);
                }
                xlib::XCloseDisplay(self.display);
            }
        }
        if self.wake_read >= 0 {
            unsafe { xlib::close(self.wake_read) };
        }
        if self.wake_write >= 0 {
            unsafe { xlib::close(self.wake_write) };
        }
        runtime::clear();
    }
}

/// Writes one byte to the wake self-pipe (`hwnd` ignored; shared signature with Windows).
pub fn wake(hwnd: usize) {
    let _ = hwnd;
    let _ = runtime::wake();
}

/// Returns the resident launcher window id from `runtime` (X11 fallback when no socket).
#[allow(dead_code)]
pub(crate) fn find_window() -> Option<u64> {
    let w = runtime::window();
    if w != 0 { Some(w) } else { None }
}

/// Sends `_RGY_SHOW` `ClientMessage` to another launcher instance.
#[allow(dead_code)]
pub(crate) fn ask_to_show(w: u64) {
    let display = runtime::display();
    if display.is_null() {
        return;
    }
    let atom = intern(display, b"_RGY_SHOW\0");
    let mut ev = blank_event();
    xlib::set_client_message(&mut ev, w, atom, 32, &[0 as c_long; 5]);
    // SAFETY: `display` is live, `w` is a window on it, and `ev` is a fully built ClientMessage whose union we hand to XSendEvent.
    unsafe {
        xlib::XSendEvent(display, w, 0, 0, &mut ev);
        xlib::XFlush(display);
    }
}

fn intern(display: *mut c_void, name: &[u8]) -> u64 {
    // SAFETY: `name` is a static NUL-terminated string XInternAtom only reads; `0` asks the server to create the atom if it is absent.
    unsafe { xlib::XInternAtom(display, name.as_ptr() as *const c_char, 0) as u64 }
}

/// Writes a format-32 `XA_ATOM` property from `c_ulong` words.
fn set_atoms(display: *mut c_void, win: u64, property: u64, atoms: &[c_ulong]) {
    // SAFETY: the handles are live and `atoms` outlives the call; the words are the exact in-memory form of a format-32 property.
    unsafe {
        xlib::XChangeProperty(
            display,
            win,
            property as c_ulong,
            xlib::XA_ATOM as c_ulong,
            32 as c_int,
            xlib::PropModeReplace as c_int,
            atoms.as_ptr() as *const u8,
            atoms.len() as c_int,
        );
    }
}

fn blank_event() -> xlib::XEvent {
    // SAFETY: XEvent is a union of `c_ulong` words with no invariant; all zero is a valid value and is overwritten before it is read.
    unsafe { core::mem::zeroed() }
}

fn work_area_of(w: i32, h: i32) -> (i32, i32, i32, i32) {
    (0, 0, w, h)
}

/// Compositor opacity property (no-op without a compositor).
const OPACITY_ATOM: &[u8] = b"_NET_WM_WINDOW_OPACITY\0";

const WORKAREA_ATOM: &[u8] = b"_NET_WORKAREA\0";

/// Sets `_NET_WM_WINDOW_OPACITY` (`alpha` 0..=255 scaled to `u32::MAX`), or deletes it when solid.
fn apply_opacity(display: *mut c_void, win: u64, alpha: u32) {
    if display.is_null() || win == 0 {
        return;
    }
    let atom = intern(display, OPACITY_ATOM);
    if atom == 0 {
        return;
    }
    // SAFETY: the handles are the window's own, and the property is the one Xlib is asked to set on the launcher's window.
    unsafe {
        // Alpha 0 (unset) and 1/255 both mean opaque; drop the property.
        if alpha <= 1 || alpha >= 255 {
            xlib::XDeleteProperty(display, win, atom);
            return;
        }
        let value: u64 = (alpha as u64) * 0xffff_ffff / 255;
        xlib::XChangeProperty(
            display,
            win,
            atom,
            xlib::XA_CARDINAL,
            32,
            xlib::PropModeReplace,
            (&value as *const u64).cast::<u8>(),
            1,
        );
    }
}

/// Reads `_NET_WORKAREA` `(x, y, w, h)`, falling back to the full screen.
fn work_area(display: *mut c_void, root: u64, screen: i32) -> (i32, i32, i32, i32) {
    if display.is_null() {
        return (0, 0, 0, 0);
    }
    // SAFETY: the display and root are live, every out-parameter is a live local, and the returned property is freed once it is read.
    unsafe {
        let width = xlib::XDisplayWidth(display, screen);
        let height = xlib::XDisplayHeight(display, screen);
        let atom = intern(display, WORKAREA_ATOM);
        if atom == 0 {
            return (0, 0, width, height);
        }
        let mut actual_type: xlib::Atom = 0;
        let mut actual_format: c_int = 0;
        let mut nitems: c_ulong = 0;
        let mut bytes_after: c_ulong = 0;
        let mut data: *mut core::ffi::c_uchar = core::ptr::null_mut();
        let status = xlib::XGetWindowProperty(
            display,
            root,
            atom,
            0,
            4,
            0,
            xlib::XA_CARDINAL,
            &mut actual_type,
            &mut actual_format,
            &mut nitems,
            &mut bytes_after,
            &mut data,
        );
        if status != 0 || data.is_null() || actual_format != 32 || nitems < 4 {
            if !data.is_null() {
                xlib::XFree(data.cast());
            }
            return (0, 0, width, height);
        }
        let values = core::slice::from_raw_parts(data.cast::<c_ulong>(), 4);
        let x = values[0] as i32;
        let y = values[1] as i32;
        let w = values[2] as i32;
        let h = values[3] as i32;
        xlib::XFree(data.cast());
        if w <= 0 || h <= 0 {
            (0, 0, width, height)
        } else {
            (x, y, x.saturating_add(w), y.saturating_add(h))
        }
    }
}

fn work_area_of_screen(area: (i32, i32, i32, i32), w: i32, h: i32) -> (i32, i32, i32, i32) {
    if area.2 <= 0 || area.3 <= 0 {
        work_area_of(w, h)
    } else {
        area
    }
}
pub(crate) fn tick_timeout(visible: bool, animating: bool) -> i32 {
    if !visible {
        -1
    } else if animating {
        ANIMATION_MS
    } else {
        TICK_MS
    }
}

/// Left-button press classification in hit-test priority order.
pub(crate) enum Press {
    Mouse(Mouse),
    DragTab(usize),
    Resize(ResizeEdge),
    Click,
}

fn ctrl_alt_after_key(state: u32, keysym: u64, pressed: bool) -> bool {
    let mut ctrl = decode::ctrl_of(state);
    let mut alt = decode::alt_of(state);
    match keysym {
        0xffe3 | 0xffe4 => ctrl = pressed, // XK_Control_L / R
        0xffe7..=0xffea => alt = pressed,  // XK_Meta_L/R, XK_Alt_L/R
        _ => {}
    }
    ctrl && alt
}

/// Classifies a left press: Ctrl+Alt edge resize, star, `+`, tab (Ctrl+Alt drags), field, or click.
pub(crate) fn press_event(
    star: Option<usize>,
    new_tab: bool,
    tab: Option<usize>,
    field: Option<(usize, bool)>,
    ctrl_alt: bool,
    edge: Option<ResizeEdge>,
) -> Press {
    match (edge, star, new_tab, tab, field) {
        (Some(edge), _, _, _, _) if ctrl_alt => Press::Resize(edge),
        (_, Some(index), _, _, _) => Press::Mouse(Mouse::Star { index }),
        (_, None, true, _, _) => Press::Mouse(Mouse::NewTab),
        (_, None, false, Some(index), _) if ctrl_alt => Press::DragTab(index),
        (_, None, false, Some(index), _) => Press::Mouse(Mouse::Tab { index }),
        (_, None, false, None, Some((index, extend))) => {
            Press::Mouse(Mouse::Field { index, extend })
        }
        (_, None, false, None, None) => Press::Click,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pointer {
    None,
    Text,
    Edge,
    VerticalResize,
}

fn cursor_for(over_text: bool, over_edge: bool, ctrl_alt: bool, drag: bool) -> Pointer {
    if drag || (ctrl_alt && over_edge) {
        Pointer::Edge
    } else if over_text {
        Pointer::Text
    } else {
        Pointer::None
    }
}

fn model_delta(pixels: i32, scale: u32) -> i32 {
    let units = model_pixels(pixels.unsigned_abs(), scale) as i32;
    if pixels < 0 { -units } else { units }
}

/// The window's own drag from the top grip: where the pointer started (root coordinates) and where the window was when it was pressed (I10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MoveDrag {
    start_root: (i32, i32),
    start_origin: (i32, i32),
}

impl MoveDrag {
    pub(crate) fn start(root: (i32, i32), origin: (i32, i32)) -> MoveDrag {
        MoveDrag {
            start_root: root,
            start_origin: origin,
        }
    }

    /// Where the window goes for a pointer at `root`: the press's offset, clamped so the window stays inside its work area.
    pub(crate) fn origin_at(
        &self,
        root: (i32, i32),
        work: geometry::WorkArea,
        size: (i32, i32),
    ) -> (i32, i32) {
        let (left, top, right, bottom) = work;
        let x = self.start_origin.0 + (root.0 - self.start_root.0);
        let y = self.start_origin.1 + (root.1 - self.start_root.1);
        let x = x.clamp(left, (right - size.0).max(left));
        let y = y.clamp(top, (bottom - size.1).max(top));
        (x, y)
    }
}

/// Vertical-edge resize drag state using root x (left-edge drags move the window).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct EdgeDrag {
    pub(crate) edge: Option<ResizeEdge>,
    pub(crate) start_root_x: i32,
    pub(crate) start_width: u32,
    right_edge: i32,
}

impl EdgeDrag {
    pub(crate) fn is_active(&self) -> bool {
        self.edge.is_some()
    }

    pub(crate) fn start(&mut self, edge: ResizeEdge, root_x: i32, width: u32, right_edge: i32) {
        self.edge = Some(edge);
        self.start_root_x = root_x;
        self.start_width = width;
        self.right_edge = right_edge;
    }

    fn motion(&self, root_x: i32, scale: u32) -> Option<Mouse> {
        let edge = self.edge?;
        let dx = model_delta(root_x - self.start_root_x, scale);
        Some(Mouse::Resize {
            width: edge.width_from(self.start_width, dx),
        })
    }

    fn end(&mut self) -> bool {
        let was = self.edge.is_some();
        self.edge = None;
        was
    }

    fn left_for(&self, width: i32) -> Option<i32> {
        (self.edge == Some(ResizeEdge::Left)).then(|| self.right_edge - width)
    }
}

fn release_event(drag: &mut EdgeDrag) -> Option<Mouse> {
    drag.end().then_some(Mouse::ResizeEnd { across: None })
}

/// Ends the drag if Button1 is already up (missed release).
fn motion_event(drag: &mut EdgeDrag, state: u32, root_x: i32, scale: u32) -> Option<Mouse> {
    if state & k::Button1Mask == 0 {
        return release_event(drag);
    }
    drag.motion(root_x, scale)
}

/// Active tab reorder drag (uses X11's implicit button-press grab).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TabDrag {
    pub(crate) from: Option<usize>,
}

impl TabDrag {
    pub(crate) fn is_active(&self) -> bool {
        self.from.is_some()
    }

    pub(crate) fn start(&mut self, index: usize) {
        self.from = Some(index);
    }

    pub(crate) fn end(&mut self) {
        self.from = None;
    }

    fn motion(&self, to: Option<usize>) -> Option<Mouse> {
        match (self.from, to) {
            (Some(from), Some(to)) => Some(Mouse::TabDrag { from, to }),
            _ => None,
        }
    }
}

#[allow(dead_code)]
fn context_event(over_field: bool, dragging: bool) -> Option<Mouse> {
    (over_field && !dragging).then_some(Mouse::Context)
}

fn right_click_event(over_field: bool, dragging: bool, x: u32, y: u32) -> Option<Mouse> {
    if dragging {
        return None;
    }
    if over_field {
        Some(Mouse::Context)
    } else {
        Some(Mouse::RowContext { x, y })
    }
}

/// Extract and percent-decode all local `file://` paths from a `text/uri-list` payload.
pub(crate) fn decode_file_uris(uri_list: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for raw in uri_list.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let rest = if let Some(p) = line.strip_prefix("file://localhost") {
            p
        } else if let Some(p) = line.strip_prefix("file://") {
            p
        } else {
            continue;
        };
        let bytes = rest.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && i + 2 < bytes.len()
                && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
            {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        }
        if let Ok(path) = String::from_utf8(out)
            && !path.is_empty()
        {
            paths.push(path);
        }
    }
    paths
}

/// Extract and percent-decode the first local `file://` path from a `text/uri-list` payload.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn decode_file_uri(uri_list: &str) -> Option<String> {
    decode_file_uris(uri_list).into_iter().next()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Converts X11 button presses into model-space `Mouse` events (4/5 = wheel; double-click slack in px).
fn mouse_event(
    button: u32,
    x: i32,
    y: i32,
    time: c_ulong,
    last: &mut Option<(c_ulong, i32, i32)>,
    scale: u32,
) -> Option<Mouse> {
    let press = match button {
        k::Button4 => return Some(Mouse::Wheel(-1)),
        k::Button5 => return Some(Mouse::Wheel(1)),
        k::Button1 => Mouse::Click {
            x: model_pixels(x.max(0) as u32, scale),
            y: model_pixels(y.max(0) as u32, scale),
        },
        _ => return None,
    };
    let twice = match *last {
        Some((before, was_x, was_y)) => {
            time.checked_sub(before)
                .is_some_and(|since| since <= DOUBLE_CLICK_MS)
                && (x - was_x).abs() <= DOUBLE_CLICK_SLACK
                && (y - was_y).abs() <= DOUBLE_CLICK_SLACK
        }
        None => false,
    };
    *last = if twice { None } else { Some((time, x, y)) };
    if twice {
        Mouse::DoubleClick {
            x: model_pixels(x.max(0) as u32, scale),
            y: model_pixels(y.max(0) as u32, scale),
        }
    } else {
        press
    }
    .into()
}

/// Click count (1, 2, or 3) for consecutive button-1 presses inside the field.
pub(crate) fn field_press_count(
    last: &mut Option<(c_ulong, i32, i32, u8)>,
    time: c_ulong,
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
            if time
                .checked_sub(before)
                .is_some_and(|since| since <= DOUBLE_CLICK_MS)
                && (x - was_x).abs() <= DOUBLE_CLICK_SLACK
                && (y - was_y).abs() <= DOUBLE_CLICK_SLACK
                && prev < 3 =>
        {
            prev + 1
        }
        _ => 1,
    };
    *last = Some((time, x, y, count));
    count
}

/// Hide only on `NotifyNormal` (ignore grabs such as the hotkey grab).
fn focus_out_hides(mode: c_int, visible: bool) -> bool {
    visible && mode == k::NOTIFY_NORMAL
}

pub(crate) fn scale_of(zoom: rgy_launcher::Zoom, screen_scale: u32) -> u32 {
    zoom.compose(screen_scale)
}

fn event_of_type(t: i32) -> Option<Event> {
    if t == k::DestroyNotify {
        Some(Event::Quit)
    } else if t == k::ConfigureNotify {
        Some(Event::Resize)
    } else {
        None
    }
}

/// Returns true when `old == new` and area is non-zero.
pub(crate) fn same_frame(old: &View, new: &View, w: i32, h: i32) -> bool {
    if w <= 0 || h <= 0 {
        return false;
    }
    old == new
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// A display that opens is asked for once, whoever asked before it.
    #[test]
    fn a_display_that_opens_is_not_asked_for_again() {
        let mut asks = 0;
        let opened = the_display(
            || {
                asks += 1;
                8usize as *mut xlib::Display
            },
            true,
            10_000,
        );
        assert_eq!(opened as usize, 8);
        assert_eq!(asks, 1);
    }

    /// With nothing closed before it, a refused open is a display that
    /// is not there: said at once, and not once more.
    #[test]
    fn a_display_that_is_not_there_is_refused_at_once() {
        let mut asks = 0;
        let opened = the_display(
            || {
                asks += 1;
                core::ptr::null_mut()
            },
            false,
            10_000,
        );
        assert!(opened.is_null());
        assert_eq!(asks, 1);
    }

    /// The reset: refused twice, answered the third time.
    #[test]
    fn a_display_refused_while_the_server_resets_itself_is_asked_for_again() {
        let mut asks = 0;
        let opened = the_display(
            || {
                asks += 1;
                if asks < 3 {
                    core::ptr::null_mut()
                } else {
                    0x1000usize as *mut xlib::Display
                }
            },
            true,
            10_000,
        );
        assert_eq!(opened as usize, 0x1000);
        assert_eq!(asks, 3);
    }

    /// And a display that stays refused is given up at its deadline —
    /// not before it, and not long after.
    #[test]
    fn a_display_that_stays_refused_is_given_up_at_its_deadline() {
        let mut asks = 0;
        let started = xlib::monotonic_ms();
        let opened = the_display(
            || {
                asks += 1;
                core::ptr::null_mut()
            },
            true,
            150,
        );
        let took = xlib::monotonic_ms() - started;
        assert!(opened.is_null());
        assert!(
            took >= 150,
            "the window waits out its budget; it waited {took} ms"
        );
        assert!(took < 2150, "and then stops; it waited {took} ms");
        assert!(
            asks >= 2,
            "a display that was closed is asked for again; {asks} asks"
        );
    }

    #[test]
    fn the_grip_drag_keeps_the_pointer_offset_and_stays_on_the_work_area() {
        let drag = MoveDrag::start((100, 100), (50, 50));
        let work = (0, 0, 1000, 800);
        let size = (600, 400);
        assert_eq!(drag.origin_at((120, 130), work, size), (70, 80));
        assert_eq!(
            drag.origin_at((-500, -500), work, size),
            (0, 0),
            "the window is clamped to the work area's corner"
        );
        assert_eq!(
            drag.origin_at((5000, 5000), work, size),
            (400, 400),
            "and to its far edge"
        );
    }

    #[test]
    fn a_press_on_the_star_mark_is_the_star_and_a_press_beside_it_is_not() {
        assert!(matches!(
            press_event(Some(2), false, None, None, false, None),
            Press::Mouse(Mouse::Star { index: 2 })
        ));
        assert!(
            matches!(
                press_event(Some(0), true, Some(1), Some((3, false)), false, None),
                Press::Mouse(Mouse::Star { index: 0 })
            ),
            "the mark wins over the +, the strip and the field"
        );
        assert!(
            matches!(
                press_event(Some(1), false, None, None, true, None),
                Press::Mouse(Mouse::Star { index: 1 })
            ),
            "and Ctrl+Alt does not turn it into anything else"
        );
        assert!(matches!(
            press_event(None, false, Some(1), None, false, None),
            Press::Mouse(Mouse::Tab { index: 1 })
        ));
        assert!(matches!(
            press_event(None, true, None, None, false, None),
            Press::Mouse(Mouse::NewTab)
        ));
        assert!(matches!(
            press_event(None, false, None, Some((3, true)), false, None),
            Press::Mouse(Mouse::Field {
                index: 3,
                extend: true
            })
        ));
        assert!(matches!(
            press_event(None, false, None, None, false, None),
            Press::Click
        ));
        assert!(matches!(
            press_event(Some(0), false, None, None, true, Some(ResizeEdge::Right)),
            Press::Resize(ResizeEdge::Right)
        ));
    }

    #[test]
    fn a_press_on_a_tab_is_a_tab_and_not_the_field() {
        assert!(matches!(
            press_event(None, false, Some(1), None, false, None),
            Press::Mouse(Mouse::Tab { index: 1 })
        ));
        assert!(
            matches!(
                press_event(None, false, Some(0), Some((3, false)), false, None),
                Press::Mouse(Mouse::Tab { index: 0 })
            ),
            "the strip wins over the field"
        );
        assert!(
            matches!(
                press_event(None, false, None, Some((3, true)), false, None),
                Press::Mouse(Mouse::Field {
                    index: 3,
                    extend: true
                })
            ),
            "and a press in the field is what it always was"
        );
        assert!(
            matches!(
                press_event(None, false, None, None, false, None),
                Press::Click
            ),
            "a press that is neither is a click"
        );
    }

    #[test]
    fn a_press_on_the_plus_is_the_plus_and_not_a_tab_or_the_field() {
        assert!(matches!(
            press_event(None, true, None, None, false, None),
            Press::Mouse(Mouse::NewTab)
        ));
        assert!(
            matches!(
                press_event(None, true, Some(1), Some((3, false)), false, None),
                Press::Mouse(Mouse::NewTab)
            ),
            "the + wins over the strip and over the field"
        );
        assert!(
            matches!(
                press_event(None, false, Some(1), Some((3, false)), false, None),
                Press::Mouse(Mouse::Tab { index: 1 })
            ),
            "and a press that is not on the + is what it always was"
        );
    }

    #[test]
    fn a_press_with_ctrl_alt_on_a_tab_starts_a_tab_drag() {
        assert!(matches!(
            press_event(None, false, Some(1), None, true, None),
            Press::DragTab(1)
        ));
        assert!(
            matches!(
                press_event(None, false, Some(0), Some((3, false)), true, None),
                Press::DragTab(0)
            ),
            "the strip wins over the field, and the drag is the strip's"
        );
        assert!(matches!(
            press_event(None, false, Some(1), None, false, None),
            Press::Mouse(Mouse::Tab { index: 1 })
        ));
        assert!(
            matches!(
                press_event(None, true, None, None, true, None),
                Press::Mouse(Mouse::NewTab)
            ),
            "the + is still the +"
        );
        assert!(
            matches!(
                press_event(None, false, None, Some((3, false)), true, None),
                Press::Mouse(Mouse::Field {
                    index: 3,
                    extend: false
                })
            ),
            "the field is still the field"
        );
        assert!(
            matches!(
                press_event(None, false, None, None, true, None),
                Press::Click
            ),
            "and a press on nothing is still a click"
        );
    }

    #[test]
    fn a_tab_drag_answers_the_tab_under_the_pointer() {
        let mut drag = TabDrag::default();
        assert!(!drag.is_active(), "no press, no drag");
        assert_eq!(drag.motion(Some(1)), None, "and a motion is nothing");
        drag.start(0);
        assert!(drag.is_active());
        assert_eq!(
            drag.motion(Some(1)),
            Some(Mouse::TabDrag { from: 0, to: 1 }),
            "the pointer is over another tab"
        );
        assert_eq!(
            drag.motion(Some(0)),
            Some(Mouse::TabDrag { from: 0, to: 0 }),
            "and over the tab it started on"
        );
        assert_eq!(drag.motion(None), None, "over no tab it answers nothing");
        drag.end();
        assert!(!drag.is_active(), "the release ends it");
        assert_eq!(
            drag.motion(Some(1)),
            None,
            "and a motion after it is nothing"
        );
    }

    #[test]
    fn a_right_click_is_the_field_s_context_menu_and_nothing_else() {
        let view = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..View::default()
        };
        let mut r = crate::render::Renderer::new(400, 200);
        let _ = r.draw(&view, Lang::English);
        let mut l = rgy_launcher::layout::Layout::default().with_width(400);
        l.tabs = rgy_launcher::app::TAB_STRIP_HEIGHT;
        let pad = l.padding as i32;
        let left = l.content_left() as i32;
        let strip_y = l.tabs_top() as i32 + 2;
        let field_y = l.input_top() as i32 + 2;
        let row_y = l.list_top() as i32 + 2;
        assert!(r.field_at(left, field_y, &view), "that point is the field");
        assert_eq!(context_event(true, false), Some(Mouse::Context));
        assert_eq!(
            context_event(r.field_at(left, field_y, &view), false),
            Some(Mouse::Context)
        );
        assert_eq!(r.tab_at(pad + 1, strip_y, &view), Some(0), "a tab");
        assert_eq!(
            context_event(r.field_at(pad + 1, strip_y, &view), false),
            None,
            "a right-click on a tab is nothing"
        );
        let plus = l.new_tab_left() as i32;
        assert!(r.new_tab_at(plus, strip_y, &view), "the +");
        assert_eq!(
            context_event(r.field_at(plus, strip_y, &view), false),
            None,
            "a right-click on the + is nothing"
        );
        assert_eq!(
            context_event(r.field_at(pad, row_y, &view), false),
            None,
            "and a right-click on a row is nothing"
        );
        assert_eq!(context_event(true, true), None);
    }

    #[test]
    fn a_press_is_a_click_and_two_soon_are_a_double_click() {
        let mut last = None;
        assert_eq!(
            mouse_event(1, 100, 200, 1_000, &mut last, SCALE_PERCENT),
            Some(Mouse::Click { x: 100, y: 200 })
        );
        assert_eq!(
            mouse_event(1, 101, 198, 1_350, &mut last, SCALE_PERCENT),
            Some(Mouse::DoubleClick { x: 101, y: 198 }),
            "inside the window of time and place"
        );
        assert_eq!(
            mouse_event(1, 101, 198, 1_600, &mut last, SCALE_PERCENT),
            Some(Mouse::Click { x: 101, y: 198 }),
            "the third press starts over"
        );
        assert_eq!(
            mouse_event(1, 100, 200, 2_100, &mut last, SCALE_PERCENT),
            Some(Mouse::Click { x: 100, y: 200 })
        );
        assert_eq!(
            mouse_event(
                1,
                100,
                200,
                2_100 + DOUBLE_CLICK_MS + 1,
                &mut last,
                SCALE_PERCENT
            ),
            Some(Mouse::Click { x: 100, y: 200 }),
            "past the window of time it is a click again"
        );
        assert_eq!(
            mouse_event(
                1,
                100 + DOUBLE_CLICK_SLACK + 1,
                200,
                2_600,
                &mut last,
                SCALE_PERCENT
            ),
            Some(Mouse::Click {
                x: (100 + DOUBLE_CLICK_SLACK + 1) as u32,
                y: 200
            }),
            "a press on another row is another click"
        );
        assert_eq!(
            mouse_event(4, 0, 0, 0, &mut last, SCALE_PERCENT),
            Some(Mouse::Wheel(-1))
        );
        assert_eq!(
            mouse_event(5, 0, 0, 0, &mut last, SCALE_PERCENT),
            Some(Mouse::Wheel(1))
        );
        assert_eq!(
            mouse_event(3, 0, 0, 0, &mut last, SCALE_PERCENT),
            None,
            "the right button"
        );
        assert_eq!(
            mouse_event(1, -2, -2, 0, &mut last, SCALE_PERCENT),
            Some(Mouse::Click { x: 0, y: 0 })
        );
        // Server clock wrap must not trigger a double-click.
        let mut last = Some((4_000_000_000, 5, 5));
        assert_eq!(
            mouse_event(1, 5, 5, 10, &mut last, SCALE_PERCENT),
            Some(Mouse::Click { x: 5, y: 5 })
        );
    }

    #[test]
    fn the_zoom_composes_with_the_screen_own_scale() {
        assert_eq!(
            scale_of(rgy_launcher::Zoom::new(150), SCALE_PERCENT),
            150,
            "the screen is at a hundred on X11, so the zoom is the scale"
        );
        assert_eq!(
            scale_of(rgy_launcher::Zoom::new(150), 200),
            300,
            "and the two multiply on a scaled screen"
        );
        assert_eq!(
            scale_of(rgy_launcher::Zoom::new(50), 200),
            100,
            "half the zoom on a doubled screen is the picture as it is"
        );
    }

    #[test]
    fn a_zoom_outside_the_range_is_clamped() {
        assert_eq!(
            scale_of(rgy_launcher::Zoom::new(10), SCALE_PERCENT),
            rgy_launcher::Zoom::MIN,
            "a zoom under the smallest is the smallest"
        );
        assert_eq!(
            scale_of(rgy_launcher::Zoom::new(500), SCALE_PERCENT),
            rgy_launcher::Zoom::MAX,
            "a zoom over the largest is the largest"
        );
    }

    #[test]
    fn a_press_is_a_place_in_the_model_s_units() {
        let mut last = None;
        assert_eq!(
            mouse_event(1, 300, 450, 1_000, &mut last, 150),
            Some(Mouse::Click { x: 200, y: 300 })
        );
    }

    #[test]
    fn only_the_user_s_focus_out_puts_the_window_down() {
        assert!(focus_out_hides(0, true), "the user went elsewhere");
        assert!(!focus_out_hides(0, false), "the window is already down");
        assert!(!focus_out_hides(1, true), "a grab moved the focus");
        assert!(!focus_out_hides(2, true), "a grab ended");
        assert_eq!(DOUBLE_CLICK_MS, 400);
    }

    #[test]
    fn default_anchor_is_the_upper_third() {
        assert_eq!(DEFAULT_ANCHOR, (500, 180));
    }

    #[test]
    fn a_type_decides_its_event() {
        assert_eq!(event_of_type(crate::keys::DestroyNotify), Some(Event::Quit));
        assert_eq!(
            event_of_type(crate::keys::ConfigureNotify),
            Some(Event::Resize)
        );
        assert_eq!(event_of_type(crate::keys::Expose), None);
        assert_eq!(event_of_type(crate::keys::SelectionRequest), None);
    }

    #[test]
    fn the_work_area_is_the_screen() {
        assert_eq!(work_area_of(1920, 1080), (0, 0, 1920, 1080));
        assert_eq!(work_area_of(800, 600), (0, 0, 800, 600));
    }

    #[test]
    fn the_desktops_area_wins_when_it_is_real() {
        assert_eq!(
            work_area_of_screen((10, 20, 900, 600), 1280, 800),
            (10, 20, 900, 600)
        );
        assert_eq!(
            work_area_of_screen((0, 0, 0, 0), 1280, 800),
            (0, 0, 1280, 800)
        );
        assert_eq!(
            work_area_of_screen((0, 0, -5, 20), 1920, 1080),
            (0, 0, 1920, 1080)
        );
    }

    #[test]
    fn the_window_lands_inside_the_work_area() {
        let area = work_area_of_screen((0, 0, 1280, 500), 1280, 800);
        let spot = geometry::spot_on(area, 600, 89, (500, 180));
        assert!(spot.y >= 0, "never above the work area");
        assert!(spot.y + spot.height <= 500, "never below it");
    }

    #[test]
    fn the_clock_ticks_only_while_visible() {
        assert_eq!(tick_timeout(true, false), 120, "the slow clock");
        assert_eq!(tick_timeout(true, true), 16, "the animation's frame");
        assert_eq!(tick_timeout(false, true), -1, "hidden waits forever");
        assert_eq!(tick_timeout(false, false), -1);
    }

    #[test]
    fn an_unchanged_frame_is_not_painted_again() {
        let a = View::default();
        let b = View::default();
        assert!(same_frame(&a, &b, 600, 200));
        assert!(!same_frame(&a, &b, 0, 200));
        assert!(!same_frame(&a, &b, 600, 0));
    }

    #[test]
    fn the_resize_band_is_at_the_edges_and_never_reaches_a_tab_or_the_plus() {
        let view = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..View::default()
        };
        let width = 400;
        let mut r = crate::render::Renderer::new(width, 200);
        let _ = r.draw(&view, Lang::English);
        let mut l = rgy_launcher::layout::Layout::default().with_width(width);
        l.tabs = rgy_launcher::app::TAB_STRIP_HEIGHT;
        let band = l.resize_edge as i32;
        let w = width as i32;
        assert_eq!(
            r.resize_edge_at(0),
            Some(ResizeEdge::Left),
            "the first pixel"
        );
        assert_eq!(
            r.resize_edge_at(band - 1),
            Some(ResizeEdge::Left),
            "the last pixel of the band"
        );
        assert_eq!(r.resize_edge_at(band), None, "the first pixel inside");
        assert_eq!(
            r.resize_edge_at(w - band),
            Some(ResizeEdge::Right),
            "the first pixel of the right band"
        );
        assert_eq!(
            r.resize_edge_at(w - 1),
            Some(ResizeEdge::Right),
            "the last pixel of the window"
        );
        let y = l.tabs_top() as i32 + 2;
        assert!(
            band < l.padding as i32,
            "the band is narrower than the padding: {band} vs {}",
            l.padding
        );
        for x in (0..band).chain(w - band..w) {
            assert_eq!(r.tab_at(x, y, &view), None, "x={x} is on no tab");
            assert!(!r.new_tab_at(x, y, &view), "x={x} is not the +");
        }
        assert_eq!(
            r.tab_at(l.content_left() as i32 + 1, y, &view),
            Some(0),
            "the first tab is where it always was"
        );
        assert!(
            r.new_tab_at(l.new_tab_left() as i32, y, &view),
            "and so is the +"
        );
    }

    #[test]
    fn a_press_with_ctrl_alt_on_an_edge_starts_a_resize_and_answers_nothing() {
        assert!(matches!(
            press_event(
                None,
                false,
                Some(1),
                Some((3, false)),
                true,
                Some(ResizeEdge::Left)
            ),
            Press::Resize(ResizeEdge::Left)
        ));
        assert!(matches!(
            press_event(
                None,
                true,
                Some(1),
                Some((3, false)),
                true,
                Some(ResizeEdge::Right)
            ),
            Press::Resize(ResizeEdge::Right)
        ));
        assert!(matches!(
            press_event(None, false, Some(1), None, false, Some(ResizeEdge::Left)),
            Press::Mouse(Mouse::Tab { index: 1 })
        ));
        assert!(matches!(
            press_event(None, false, None, None, false, Some(ResizeEdge::Right)),
            Press::Click
        ));
        assert!(matches!(
            press_event(None, false, Some(1), None, true, None),
            Press::DragTab(1)
        ));
        assert!(matches!(
            press_event(None, true, None, None, true, None),
            Press::Mouse(Mouse::NewTab)
        ));
        assert!(matches!(
            press_event(None, false, None, Some((3, false)), true, None),
            Press::Mouse(Mouse::Field {
                index: 3,
                extend: false
            })
        ));
        assert!(matches!(
            press_event(None, false, None, None, true, None),
            Press::Click
        ));
    }

    #[test]
    fn a_motion_during_an_edge_drag_asks_for_the_width_the_geometry_says() {
        let mut drag = EdgeDrag::default();
        assert!(!drag.is_active(), "no press, no drag");
        assert_eq!(
            drag.motion(500, SCALE_PERCENT),
            None,
            "and a motion is nothing"
        );
        drag.start(ResizeEdge::Right, 500, 600, 1_000);
        assert!(drag.is_active());
        assert_eq!(
            drag.motion(560, SCALE_PERCENT),
            Some(Mouse::Resize { width: 660 }),
            "the pointer moved sixty to the right"
        );
        assert_eq!(
            drag.motion(440, SCALE_PERCENT),
            Some(Mouse::Resize { width: 540 }),
            "and sixty to the left"
        );
        assert_eq!(
            drag.motion(500, SCALE_PERCENT),
            Some(Mouse::Resize { width: 600 }),
            "the pointer that did not move asks for the width it started on"
        );
        drag.start(ResizeEdge::Left, 500, 600, 1_000);
        assert_eq!(
            drag.motion(560, SCALE_PERCENT),
            Some(Mouse::Resize { width: 540 })
        );
        assert_eq!(
            drag.motion(440, SCALE_PERCENT),
            Some(Mouse::Resize { width: 660 })
        );
        assert_eq!(
            drag.motion(5_000, SCALE_PERCENT),
            Some(Mouse::Resize { width: 0 })
        );
        drag.start(ResizeEdge::Right, 500, 600, 1_000);
        assert_eq!(drag.motion(620, 150), Some(Mouse::Resize { width: 680 }));
        assert_eq!(drag.motion(380, 150), Some(Mouse::Resize { width: 520 }));
    }

    #[test]
    fn a_motion_without_the_button_ends_the_edge_drag() {
        let mut drag = EdgeDrag::default();
        drag.start(ResizeEdge::Right, 500, 600, 1_000);
        assert_eq!(
            motion_event(&mut drag, k::Button1Mask, 560, SCALE_PERCENT),
            Some(Mouse::Resize { width: 660 }),
            "with the button down the motion is the drag's"
        );
        assert_eq!(
            motion_event(&mut drag, 0, 560, SCALE_PERCENT),
            Some(Mouse::ResizeEnd { across: None }),
            "with the button up the drag is over, and the driver is told so"
        );
        assert!(!drag.is_active(), "and nothing is left running");
        assert_eq!(
            motion_event(&mut drag, 0, 560, SCALE_PERCENT),
            None,
            "the motion after it is an ordinary one"
        );
    }

    #[test]
    fn the_release_ends_the_edge_drag_and_answers_resize_end() {
        let mut drag = EdgeDrag::default();
        assert_eq!(
            release_event(&mut drag),
            None,
            "a release with no drag behind it answers nothing"
        );
        drag.start(ResizeEdge::Right, 10, 600, 700);
        assert_eq!(
            release_event(&mut drag),
            Some(Mouse::ResizeEnd { across: None })
        );
        assert!(!drag.is_active(), "the release ends it");
        assert_eq!(
            drag.motion(100, SCALE_PERCENT),
            None,
            "and a motion after it is nothing"
        );
        assert_eq!(release_event(&mut drag), None, "and so is a second release");
    }

    #[test]
    fn a_left_edge_drag_keeps_the_right_edge_where_it_was() {
        let mut drag = EdgeDrag::default();
        assert_eq!(drag.left_for(600), None, "no drag, the window is not moved");
        drag.start(ResizeEdge::Right, 500, 600, 1_000);
        assert_eq!(
            drag.left_for(700),
            None,
            "a right-edge drag keeps the top-left"
        );
        drag.start(ResizeEdge::Left, 500, 600, 1_000);
        assert_eq!(
            drag.left_for(600),
            Some(400),
            "the width it started on keeps the edge where it was"
        );
        assert_eq!(
            drag.left_for(700),
            Some(300),
            "a wider window starts further left"
        );
        assert_eq!(
            drag.left_for(500),
            Some(500),
            "and a narrower one further right"
        );
        for width in [400, 500, 600, 700, 900] {
            assert_eq!(
                drag.left_for(width).map(|x| x + width),
                Some(1_000),
                "the right edge stays at {width}"
            );
        }
        drag.end();
        assert_eq!(drag.left_for(700), None, "and the release ends it");
    }

    #[test]
    fn the_pointer_is_the_resize_arrow_on_an_edge_with_ctrl_alt() {
        assert_eq!(cursor_for(false, true, true, false), Pointer::Edge);
        assert_eq!(
            cursor_for(false, false, true, true),
            Pointer::Edge,
            "a drag keeps the arrow wherever the pointer went"
        );
        assert_eq!(
            cursor_for(false, true, false, false),
            Pointer::None,
            "without the modifiers an edge is the window's own"
        );
        assert_eq!(
            cursor_for(true, false, true, false),
            Pointer::Text,
            "the field is still the I-beam"
        );
        assert_eq!(cursor_for(false, false, false, false), Pointer::None);
        assert_eq!(TEXT_CURSOR, 152, "the I-beam Xlib carries");
        assert_eq!(RESIZE_CURSOR, 108, "the horizontal double arrow");
    }

    #[test]
    fn a_movement_is_the_model_s_units_and_keeps_its_sign() {
        assert_eq!(model_delta(120, SCALE_PERCENT), 120);
        assert_eq!(model_delta(-120, SCALE_PERCENT), -120);
        assert_eq!(model_delta(0, SCALE_PERCENT), 0);
        assert_eq!(model_delta(120, 150), 80, "a bigger picture, fewer units");
        assert_eq!(model_delta(-120, 150), -80);
        assert_eq!(model_delta(120, 200), 60);
    }

    #[test]
    fn field_multi_clicks_count_within_time_and_slack() {
        let mut last = None;
        assert_eq!(field_press_count(&mut last, 1_000, 50, 10, false), 1);
        assert_eq!(field_press_count(&mut last, 1_200, 52, 11, false), 2);
        assert_eq!(field_press_count(&mut last, 1_400, 51, 10, false), 3);
        assert_eq!(field_press_count(&mut last, 1_500, 51, 10, false), 1);
        assert_eq!(
            field_press_count(&mut last, 1_500 + DOUBLE_CLICK_MS + 1, 51, 10, false),
            1
        );
        assert_eq!(
            field_press_count(&mut last, 1_500 + DOUBLE_CLICK_MS + 50, 60, 10, false),
            1
        );
        assert_eq!(
            field_press_count(&mut last, 1_500 + DOUBLE_CLICK_MS + 80, 60, 10, true),
            1
        );
    }

    #[test]
    fn decode_file_uri_handles_percent_encoding_and_crlf() {
        assert_eq!(
            decode_file_uri("# comment\r\nfile:///home/user/My%20Docs/relat%C3%B3rio.pdf\r\n"),
            Some("/home/user/My Docs/relatório.pdf".to_string())
        );
        assert_eq!(
            decode_file_uri("file://localhost/tmp/a%2Bb"),
            Some("/tmp/a+b".to_string())
        );
        assert_eq!(decode_file_uri("https://example.com\r\n"), None);
        assert_eq!(
            decode_file_uris(
                "# list\r\nfile:///tmp/first.tabfilter\r\nhttps://skip.me\r\nfile:///tmp/second%20file.tabpack\r\n"
            ),
            vec![
                "/tmp/first.tabfilter".to_string(),
                "/tmp/second file.tabpack".to_string()
            ]
        );
    }

    #[test]
    fn right_click_outside_field_emits_row_context() {
        assert_eq!(
            right_click_event(false, false, 120, 90),
            Some(Mouse::RowContext { x: 120, y: 90 })
        );
        assert_eq!(
            right_click_event(true, false, 120, 20),
            Some(Mouse::Context)
        );
        assert_eq!(right_click_event(false, true, 120, 90), None);
    }

    #[test]
    fn ctrl_alt_after_key_tracks_press_and_release() {
        let ctrl_mask = xlib::ControlMask;
        let alt_mask = xlib::Mod1Mask;
        assert!(ctrl_alt_after_key(ctrl_mask, 0xffe9, true));
        assert!(ctrl_alt_after_key(alt_mask, 0xffe3, true));
        assert!(!ctrl_alt_after_key(ctrl_mask | alt_mask, 0xffe9, false));
        assert!(!ctrl_alt_after_key(ctrl_mask | alt_mask, 0xffe4, false));
        assert!(ctrl_alt_after_key(ctrl_mask | alt_mask, b'a' as u64, true));
        assert!(!ctrl_alt_after_key(ctrl_mask, b'a' as u64, true));
        assert!(matches!(
            press_event(None, true, None, None, true, None),
            Press::Mouse(Mouse::NewTab)
        ));
    }
}
