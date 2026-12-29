// SPDX-License-Identifier: AGPL-3.0-only

//! Native Wayland overlay window sharing [`crate::render::Renderer`] and [`crate::tray::Tray`].
//!
//! Uses `zwlr_layer_shell_v1` (overlay layer, exclusive keyboard focus, no
//! taskbar entry) on COSMIC, Sway, Hyprland, Niri, Labwc, and River, with an
//! `xdg_wm_base` fallback for compositors without layer-shell. Pixel rendering,
//! icons, SNI tray, single-instance locking, and key/mouse semantics are
//! shared verbatim with the X11 backend.

#![allow(clippy::collapsible_if)]

use alloc::string::{String, ToString as _};
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_ulong, c_void};

use rgy_launcher::layout::{ResizeEdge, SCALE_PERCENT, device_pixels};
use rgy_launcher::text::{Lang, Text};
use rgy_launcher::theme::Theme;

use crate::decode;
use crate::geometry;
use crate::render::Renderer;
use crate::runtime;
use crate::tray::Tray;
use crate::types::{Awareness, Compositor, Control, Event, Key, Mouse, View};
use crate::wayland_wire::{
    self as wl, Msg, Reader, WL_DISPLAY_ID, WlConn, wp_cursor_shape_device_v1,
    wp_cursor_shape_manager_v1, wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
    wp_viewport, wp_viewporter, xdg_activation_token_v1, xdg_activation_v1, xdg_surface,
    xdg_toplevel, xdg_wm_base, zwlr_layer_shell_v1, zwlr_layer_surface_v1, zxdg_output_manager_v1,
    zxdg_output_v1,
};
use crate::window::{
    BUTTON2, BUTTON3, DEFAULT_ANCHOR, DOUBLE_CLICK_MS, DOUBLE_CLICK_SLACK, EdgeDrag, MoveDrag,
    Press, TabDrag, field_press_count, press_event, same_frame, scale_of, tick_timeout,
};
use crate::x;
use crate::xkb::Xkb;

/// Double-buffered SHM backing store mapped read/write.
struct ShmBuf {
    pool_id: u32,
    buf_id: u32,
    fd: c_int,
    ptr: *mut u32,
    len_bytes: usize,
    width: u32,
    height: u32,
    busy: bool,
}

impl ShmBuf {
    fn create(conn: &mut WlConn, shm_id: u32, width: u32, height: u32) -> Result<ShmBuf, String> {
        let w = width.max(1);
        let h = height.max(1);
        let stride = w * 4;
        let len_bytes = (stride as usize) * (h as usize);
        let fd = wl::create_shm_file(len_bytes)?;
        let ptr = unsafe {
            x::mmap(
                core::ptr::null_mut(),
                len_bytes,
                x::PROT_READ | x::PROT_WRITE,
                x::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == x::MAP_FAILED || ptr.is_null() {
            unsafe { x::close(fd) };
            return Err("mmap failed for Wayland SHM buffer".to_string());
        }
        let pool_id = conn.alloc_id();
        let msg = Msg::new(shm_id, wl::wl_shm::CREATE_POOL)
            .u32(pool_id)
            .i32(len_bytes as i32)
            .finish();
        if let Err(e) = conn.send_with_fd(&msg, Some(fd)) {
            unsafe {
                x::munmap(ptr, len_bytes);
                x::close(fd);
            }
            return Err(e);
        }
        let buf_id = conn.alloc_id();
        let bmsg = Msg::new(pool_id, wl::wl_shm_pool::CREATE_BUFFER)
            .u32(buf_id)
            .u32(0)
            .i32(w as i32)
            .i32(h as i32)
            .i32(stride as i32)
            .u32(wl::wl_shm::FORMAT_ARGB8888)
            .finish();
        if let Err(e) = conn.send(&bmsg) {
            unsafe {
                x::munmap(ptr, len_bytes);
                x::close(fd);
            }
            return Err(e);
        }
        Ok(ShmBuf {
            pool_id,
            buf_id,
            fd,
            ptr: ptr.cast::<u32>(),
            len_bytes,
            width: w,
            height: h,
            busy: false,
        })
    }

    fn destroy(self, conn: &mut WlConn) {
        let _ = conn.send(&Msg::new(self.buf_id, wl::wl_buffer::DESTROY).finish());
        let _ = conn.send(&Msg::new(self.pool_id, wl::wl_shm_pool::DESTROY).finish());
        unsafe {
            x::munmap(self.ptr.cast::<c_void>(), self.len_bytes);
            x::close(self.fd);
        }
    }
}

/// Premultiply straight ARGB pixels by `alpha` (0..=255) for `wl_shm::FORMAT_ARGB8888`.
fn copy_premultiplied(dst: *mut u32, src: &[u32], opacity: u32) {
    let op = opacity.min(255);
    for (i, &px) in src.iter().enumerate() {
        let a = ((px >> 24) & 0xFF) * op / 255;
        let out = if a == 255 {
            px
        } else if a == 0 {
            0
        } else {
            let r = ((px >> 16) & 0xFF) * a / 255;
            let g = ((px >> 8) & 0xFF) * a / 255;
            let b = (px & 0xFF) * a / 255;
            (a << 24) | (r << 16) | (g << 8) | b
        };
        unsafe { dst.add(i).write(out) };
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct OutputInfo {
    id: u32,
    xdg_output_id: u32,
    pixel_w: i32,
    pixel_h: i32,
    scale: i32,
    logical_w: i32,
    logical_h: i32,
}

impl OutputInfo {
    /// Resolves logical output dimensions independent of `EV_MODE`/`EV_SCALE` arrival order,
    /// preferring `zxdg_output_v1::EV_LOGICAL_SIZE` when provided by the compositor.
    fn resolved_logical_size(self) -> (i32, i32) {
        if self.logical_w > 0 && self.logical_h > 0 {
            return (self.logical_w, self.logical_h);
        }
        let s = self.scale.max(1);
        let w = if self.pixel_w > 0 {
            self.pixel_w / s
        } else {
            1920
        };
        let h = if self.pixel_h > 0 {
            self.pixel_h / s
        } else {
            1080
        };
        (w.max(1), h.max(1))
    }
}

/// Computes the dragged model width from start width, signed model delta, and output bound.
fn edge_drag_width(edge: ResizeEdge, start_width: u32, dx_model: i32, max_width: u32) -> u32 {
    let hi = max_width.max(320);
    edge.width_from(start_width, dx_model).clamp(320, hi)
}

/// Signed logical-to-model delta for pointer drags under overlay zoom.
fn signed_model_delta(dx_dev: i32, zoom_pct: u32) -> i32 {
    let zp = i64::from(zoom_pct.max(1));
    (i64::from(dx_dev) * 100 / zp) as i32
}

/// Whether `flush_pending_clipboard` should spawn `wl-copy` instead of `wl_data_device.set_selection`.
fn needs_clipboard_fallback(data_dev_mgr: u32, data_device: u32, last_serial: u32) -> bool {
    data_dev_mgr == 0 || data_device == 0 || last_serial == 0
}

/// Whether holding `key` should trigger Wayland client-side key repeat.
fn is_repeatable_key(key: Key) -> bool {
    matches!(
        key,
        Key::Char(_)
            | Key::Backspace
            | Key::Delete
            | Key::Left
            | Key::Right
            | Key::Up
            | Key::Down
            | Key::Home
            | Key::End
            | Key::PageUp
            | Key::PageDown
            | Key::ShiftLeft
            | Key::ShiftRight
            | Key::ShiftHome
            | Key::ShiftEnd
            | Key::ShiftUp
            | Key::ShiftDown
            | Key::CtrlLeft
            | Key::CtrlRight
            | Key::CtrlShiftLeft
            | Key::CtrlShiftRight
            | Key::CtrlUp
            | Key::CtrlDown
            | Key::CtrlBackspace
            | Key::CtrlDelete
            | Key::CtrlPlus
            | Key::CtrlMinus
            | Key::CtrlZ
            | Key::CtrlY
            | Key::CtrlShiftZ
    )
}

/// Picks the preferred UTF-8 text MIME type advertised by a `wl_data_offer`.
fn best_text_mime(current: Option<&'static str>, offered: &str) -> Option<&'static str> {
    let rank = |m: &str| match m {
        "text/plain;charset=utf-8" => 3,
        "UTF8_STRING" => 2,
        "text/plain" => 1,
        _ => 0,
    };
    let candidate = match offered {
        "text/plain;charset=utf-8" => Some("text/plain;charset=utf-8"),
        "UTF8_STRING" => Some("UTF8_STRING"),
        "text/plain" => Some("text/plain"),
        _ => None,
    }?;
    if current.is_none_or(|cur| rank(candidate) > rank(cur)) {
        Some(candidate)
    } else {
        current
    }
}

/// Picks the index of a free SHM buffer matching `(target_w, target_h)`.
fn pick_free_buffer(states: &[(bool, u32, u32)], target_w: u32, target_h: u32) -> Option<usize> {
    states
        .iter()
        .position(|&(busy, w, h)| !busy && w == target_w && h == target_h)
}

/// Converts a Wayland `axis_value120` delta into clamped scroll notches.
fn notches_from_v120(v120: i32) -> Option<i32> {
    if v120 == 0 {
        return None;
    }
    let notches = -(v120 / 120).clamp(-10, 10);
    Some(if notches == 0 {
        if v120 > 0 { -1 } else { 1 }
    } else {
        notches
    })
}

/// Converts a Wayland `axis_discrete` delta into clamped scroll notches.
fn notches_from_discrete(discrete: i32) -> Option<i32> {
    if discrete == 0 {
        return None;
    }
    Some((-discrete).clamp(-10, 10))
}

#[derive(Clone)]
struct PendingRepeat {
    evdev: u32,
    next_ms: u64,
}

struct DataOffer {
    id: u32,
    has_uri_list: bool,
    text_mime: Option<&'static str>,
}

impl DataOffer {
    fn record_mime(&mut self, mime: &str) {
        if mime == "text/uri-list" {
            self.has_uri_list = true;
        }
        self.text_mime = best_text_mime(self.text_mime, mime);
    }
}

pub(crate) struct WlWindow {
    conn: WlConn,
    title: String,
    renderer: Renderer,
    tray: Option<Tray>,
    tray_error: Option<String>,
    wake_read: c_int,
    wake_write: c_int,

    // Bound Wayland globals and negotiated interface versions.
    _registry: u32,
    compositor: u32,
    compositor_ver: u32,
    shm: u32,
    seat: u32,
    seat_ver: u32,
    layer_shell: u32,
    xdg_wm_base: u32,
    viewporter: u32,
    frac_scale_mgr: u32,
    cursor_shape_mgr: u32,
    data_dev_mgr: u32,
    data_dev_mgr_ver: u32,
    data_device: u32,
    data_source: u32,
    data_source_bytes: Vec<u8>,
    pointer: u32,
    keyboard: u32,
    cursor_shape_dev: u32,
    xdg_activation: u32,
    xdg_output_mgr: u32,
    outputs: Vec<OutputInfo>,
    active_output: usize,

    // Per-show surface objects (created on show, destroyed on hide).
    surface: u32,
    layer_surface: u32,
    xdg_surface: u32,
    xdg_toplevel: u32,
    viewport: u32,
    frac_scale: u32,
    configured: bool,
    buffers: Vec<ShmBuf>,

    // Window & layout state.
    model: (i32, i32),
    fitted: (u32, u32),
    zoom: rgy_launcher::Zoom,
    display_scale_pct: u32,
    scale: u32,
    anchor: (u32, u32),
    current_spot: (i32, i32),
    lang: Lang,
    view: View,
    colours: Theme,
    alpha: u32,
    visible: bool,
    clock_running: bool,
    tray_show_until_ms: u64,
    shown_at_ms: u64,

    // Input state.
    xkb: Option<Xkb>,
    repeat_rate: i32,
    repeat_delay: i32,
    repeat: Option<PendingRepeat>,
    last_serial: u32,
    pointer_enter_serial: u32,
    last_cursor: u32,
    hover_point: Option<(i32, i32)>,
    pointer_dev: (f64, f64),
    axis_accum: f64,
    axis_discrete_seen: bool,
    axis_v120_seen: bool,
    last_press: Option<(c_ulong, i32, i32)>,
    field_click: Option<(c_ulong, i32, i32, u8)>,
    calc_click: Option<(c_ulong, i32, i32, u8)>,
    tab_click: Option<(usize, c_ulong)>,
    plot_click: Option<(c_ulong, i32, i32)>,
    plot_div_click: Option<(c_ulong, i32, i32)>,
    dragging: bool,
    dragging_calc: bool,
    dragging_calc_scroll: bool,
    dragging_calc_plot: Option<(i32, u16)>,
    dragging_calc_plot_pan: Option<(i32, i32)>,
    tab_drag: TabDrag,
    move_drag: Option<MoveDrag>,
    edge_drag: EdgeDrag,
    edge_drag_right_dev: i32,
    resize_edge: Option<ResizeEdge>,
    ctrl_alt_held: bool,
    plot_canvas_told: Option<Option<rgy_launcher::layout::PlotCanvasSize>>,
    pending_offer: Option<DataOffer>,
    dnd_offer: Option<DataOffer>,
    dnd_serial: u32,
    sel_offer: Option<DataOffer>,
    queued_events: Vec<Event>,
}

impl WlWindow {
    pub fn new(title: &str) -> Result<WlWindow, String> {
        let mut conn = WlConn::connect()?;
        let mut fds = [0 as c_int; 2];
        if unsafe { x::pipe2(fds.as_mut_ptr(), x::O_NONBLOCK | x::O_CLOEXEC) } != 0 {
            return Err("could not create Wayland wake pipe".to_string());
        }
        let (wake_read, wake_write) = (fds[0], fds[1]);

        let registry = conn.alloc_id();
        if let Err(e) = conn.send(
            &Msg::new(WL_DISPLAY_ID, wl::wl_display::GET_REGISTRY)
                .u32(registry)
                .finish(),
        ) {
            unsafe {
                x::close(wake_read);
                x::close(wake_write);
            }
            return Err(e);
        }

        let mut compositor = 0u32;
        let mut compositor_ver = 1u32;
        let mut shm = 0u32;
        let mut seat = 0u32;
        let mut layer_shell = 0u32;
        let mut xdg_wm_base = 0u32;
        let mut viewporter = 0u32;
        let mut frac_scale_mgr = 0u32;
        let mut cursor_shape_mgr = 0u32;
        let mut xdg_activation = 0u32;
        let mut data_dev_mgr = 0u32;
        let mut data_dev_mgr_ver = 1u32;
        let mut xdg_output_mgr = 0u32;
        let mut output_ids: Vec<u32> = Vec::new();
        let mut seat_ver = 1u32;

        let rt = conn.roundtrip(|c, obj, op, payload| {
            if obj == registry && op == wl::wl_registry::EV_GLOBAL {
                let mut r = Reader::new(payload);
                let (Some(name), Some(iface), Some(ver)) = (r.u32(), r.str(), r.u32()) else {
                    return;
                };
                let bind = |c: &mut WlConn, want_ver: u32| -> u32 {
                    let id = c.alloc_id();
                    let _ = c.send(
                        &Msg::new(registry, wl::wl_registry::BIND)
                            .u32(name)
                            .str(iface)
                            .u32(ver.min(want_ver))
                            .u32(id)
                            .finish(),
                    );
                    id
                };
                match iface {
                    "wl_compositor" if compositor == 0 => {
                        compositor_ver = ver.min(4);
                        compositor = bind(c, compositor_ver);
                    }
                    "wl_shm" if shm == 0 => shm = bind(c, 1),
                    "wl_seat" if seat == 0 => {
                        seat_ver = ver.min(9);
                        seat = bind(c, seat_ver);
                    }
                    "wl_output" => output_ids.push(bind(c, 4)),
                    "zxdg_output_manager_v1" if xdg_output_mgr == 0 => xdg_output_mgr = bind(c, 3),
                    "zwlr_layer_shell_v1" if layer_shell == 0 => layer_shell = bind(c, 4),
                    "xdg_wm_base" if xdg_wm_base == 0 => xdg_wm_base = bind(c, 5),
                    "wp_viewporter" if viewporter == 0 => viewporter = bind(c, 1),
                    "wp_fractional_scale_manager_v1" if frac_scale_mgr == 0 => {
                        frac_scale_mgr = bind(c, 1)
                    }
                    "wp_cursor_shape_manager_v1" if cursor_shape_mgr == 0 => {
                        cursor_shape_mgr = bind(c, 1)
                    }
                    "xdg_activation_v1" if xdg_activation == 0 => xdg_activation = bind(c, 1),
                    "wl_data_device_manager" if data_dev_mgr == 0 => {
                        data_dev_mgr_ver = ver.min(3);
                        data_dev_mgr = bind(c, data_dev_mgr_ver);
                    }
                    _ => {}
                }
            }
        });
        if let Err(e) = rt {
            unsafe {
                x::close(wake_read);
                x::close(wake_write);
            }
            return Err(e);
        }
        if compositor == 0 || shm == 0 || (layer_shell == 0 && xdg_wm_base == 0) {
            unsafe {
                x::close(wake_read);
                x::close(wake_write);
            }
            return Err("Wayland compositor lacks required globals".to_string());
        }

        let mut outputs: Vec<OutputInfo> = output_ids
            .into_iter()
            .map(|id| {
                let xdg_output_id = if xdg_output_mgr != 0 {
                    let xo = conn.alloc_id();
                    let _ = conn.send(
                        &Msg::new(xdg_output_mgr, zxdg_output_manager_v1::GET_XDG_OUTPUT)
                            .u32(xo)
                            .u32(id)
                            .finish(),
                    );
                    xo
                } else {
                    0
                };
                OutputInfo {
                    id,
                    xdg_output_id,
                    pixel_w: 0,
                    pixel_h: 0,
                    scale: 1,
                    logical_w: 0,
                    logical_h: 0,
                }
            })
            .collect();
        if outputs.is_empty() {
            outputs.push(OutputInfo {
                scale: 1,
                ..OutputInfo::default()
            });
        }

        let mut data_device = 0u32;
        if data_dev_mgr != 0 && seat != 0 {
            data_device = conn.alloc_id();
            let _ = conn.send(
                &Msg::new(data_dev_mgr, wl::wl_data_device_manager::GET_DATA_DEVICE)
                    .u32(data_device)
                    .u32(seat)
                    .finish(),
            );
        }

        runtime::install_wayland(wake_read, wake_write);
        let text = Text::for_lang(Lang::English);
        let (tray, tray_error) = match Tray::new(text) {
            Ok(icon) => (Some(icon), None),
            Err(reason) => (None, Some(reason)),
        };
        let view = View {
            placeholder: text.placeholder.to_string(),
            ..View::default()
        };

        let mut win = WlWindow {
            conn,
            title: title.to_string(),
            renderer: Renderer::new(680, 56),
            tray,
            tray_error,
            wake_read,
            wake_write,
            _registry: registry,
            compositor,
            compositor_ver,
            shm,
            seat,
            seat_ver,
            layer_shell,
            xdg_wm_base,
            viewporter,
            frac_scale_mgr,
            cursor_shape_mgr,
            data_dev_mgr,
            data_dev_mgr_ver,
            data_device,
            data_source: 0,
            data_source_bytes: Vec::new(),
            pointer: 0,
            keyboard: 0,
            cursor_shape_dev: 0,
            xdg_activation,
            xdg_output_mgr,
            outputs,
            active_output: 0,
            surface: 0,
            layer_surface: 0,
            xdg_surface: 0,
            xdg_toplevel: 0,
            viewport: 0,
            frac_scale: 0,
            configured: false,
            buffers: Vec::new(),
            model: (680, 56),
            fitted: (680, 56),
            zoom: rgy_launcher::Zoom::default(),
            display_scale_pct: SCALE_PERCENT,
            scale: SCALE_PERCENT,
            anchor: DEFAULT_ANCHOR,
            current_spot: (0, 0),
            lang: Lang::English,
            view,
            colours: Theme::default(),
            alpha: 255,
            visible: false,
            clock_running: false,
            tray_show_until_ms: 0,
            shown_at_ms: 0,
            xkb: Xkb::load(),
            repeat_rate: 25,
            repeat_delay: 500,
            repeat: None,
            last_serial: 0,
            pointer_enter_serial: 0,
            last_cursor: 0,
            hover_point: None,
            pointer_dev: (0.0, 0.0),
            axis_accum: 0.0,
            axis_discrete_seen: false,
            axis_v120_seen: false,
            last_press: None,
            field_click: None,
            calc_click: None,
            tab_click: None,
            plot_click: None,
            plot_div_click: None,
            dragging: false,
            dragging_calc: false,
            dragging_calc_scroll: false,
            dragging_calc_plot: None,
            dragging_calc_plot_pan: None,
            tab_drag: TabDrag::default(),
            move_drag: None,
            edge_drag: EdgeDrag::default(),
            edge_drag_right_dev: 0,
            resize_edge: None,
            ctrl_alt_held: false,
            plot_canvas_told: None,
            pending_offer: None,
            dnd_offer: None,
            dnd_serial: 0,
            sel_offer: None,
            queued_events: Vec::new(),
        };

        // Roundtrip once to collect seat capabilities and output geometry/scale.
        let mut init_events = Vec::new();
        let cb = win.conn.alloc_id();
        let _ = win.conn.send(
            &Msg::new(WL_DISPLAY_ID, wl::wl_display::SYNC)
                .u32(cb)
                .finish(),
        );
        loop {
            while let Some((obj, op, payload)) = win.conn.next_event() {
                if obj == cb && op == wl::wl_callback::EV_DONE {
                    return Ok(win);
                }
                win.handle_wl_event(obj, op, &payload, &mut init_events);
                if win.conn.is_dead() {
                    return Err(win.conn.take_error().unwrap_or_else(|| {
                        "Wayland compositor closed the connection".to_string()
                    }));
                }
            }
            win.conn.read_available(true)?;
        }
    }

    pub fn with_lang(mut self, lang: Lang) -> WlWindow {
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
        self.colours = theme;
        self.alpha = alpha;
        if changed && self.visible {
            self.repaint();
        }
    }

    pub fn set_anchor(&mut self, x: u32, y: u32) {
        self.anchor = geometry::clamp_anchor(x, y);
        if self.visible {
            self.update_layer_geometry();
        }
    }

    pub fn hwnd(&self) -> *mut c_void {
        core::ptr::dangling_mut::<c_void>()
    }

    pub fn compositor(&self) -> Compositor {
        Compositor::Accepted
    }

    pub fn awareness(&self) -> Awareness {
        Awareness::PerMonitor
    }

    pub fn tray_error(&self) -> Option<&str> {
        self.tray_error.as_deref()
    }

    fn active_output_size(&self) -> (i32, i32) {
        self.outputs
            .get(self.active_output)
            .copied()
            .unwrap_or_default()
            .resolved_logical_size()
    }

    pub fn work_area_height(&self) -> u32 {
        let logical_h = self.active_output_size().1.max(400) as u32;
        geometry::rows_height(logical_h, self.zoom.percent(), self.anchor.1)
    }

    pub fn view(&self) -> &View {
        &self.view
    }

    pub fn set_view(&mut self, view: View) {
        self.install(view);
        if self.visible {
            self.repaint();
        }
    }

    fn install(&mut self, mut view: View) {
        view.placeholder = Text::for_lang(self.lang).placeholder.to_string();
        self.colours = view.theme;
        self.alpha = view.alpha;
        let anchor = geometry::clamp_anchor(view.anchor.0, view.anchor.1);
        let pin_anchor = self.move_drag.is_some() || self.edge_drag.is_active();
        let anchor_changed = !pin_anchor && anchor != self.anchor;
        if !pin_anchor {
            self.anchor = anchor;
        }
        let zoom = view.zoom.clamped();
        if zoom != self.zoom {
            self.zoom = zoom;
            self.scale = scale_of(zoom, self.display_scale_pct);
            self.renderer.set_scale(self.scale);
        }
        self.view = view;
        if anchor_changed && self.visible {
            self.update_layer_geometry();
        }
    }

    pub fn resize(&mut self, width: i32, height: i32) {
        self.resize_inner(width, height, true);
    }

    fn resize_inner(&mut self, width: i32, height: i32, repaint: bool) {
        self.model = (width.max(1), height.max(1));
        let mw = self.model.0 as u32;
        let mh = self.model.1 as u32;
        self.fitted = (mw, mh);
        if self.visible {
            self.update_layer_geometry();
            if repaint {
                self.repaint();
            }
        }
    }

    pub fn set_backdrop_sampling(&mut self, _enabled: bool) {}

    pub fn sample_backdrop(&mut self) -> Vec<rgy_launcher::Rgb> {
        // Wayland prohibits reading compositor root pixels without capture portals.
        Vec::new()
    }

    fn logical_size(&self) -> (u32, u32) {
        let zp = self.zoom.percent();
        (
            device_pixels(self.fitted.0, zp).max(1),
            device_pixels(self.fitted.1, zp).max(1),
        )
    }

    fn buffer_size(&self) -> (u32, u32) {
        (
            device_pixels(self.fitted.0, self.scale).max(1),
            device_pixels(self.fitted.1, self.scale).max(1),
        )
    }

    fn current_across(&self) -> u32 {
        let (lw, _) = self.logical_size();
        let out_w = self.active_output_size().0.max(lw as i32);
        geometry::anchor_of(
            (0, 0, out_w, 1000),
            (self.current_spot.0, 0),
            (lw as i32, 1),
        )
        .0
    }

    fn update_layer_geometry(&mut self) {
        let (lw, lh) = self.logical_size();
        if self.layer_surface != 0 {
            let (out_w, out_h) = self.active_output_size();
            let out_w = out_w.max(lw as i32);
            let out_h = out_h.max(lh as i32);
            let mut spot =
                geometry::spot_on((0, 0, out_w, out_h), lw as i32, lh as i32, self.anchor);
            if self.edge_drag.edge == Some(ResizeEdge::Left) {
                let desired_x =
                    (self.edge_drag_right_dev - lw as i32).clamp(0, (out_w - lw as i32).max(0));
                spot.x = desired_x;
            }
            self.current_spot = (spot.x.max(0), spot.y.max(0));
            let _ = self.conn.send(
                &Msg::new(self.layer_surface, zwlr_layer_surface_v1::SET_SIZE)
                    .u32(lw)
                    .u32(lh)
                    .finish(),
            );
            let _ = self.conn.send(
                &Msg::new(self.layer_surface, zwlr_layer_surface_v1::SET_ANCHOR)
                    .u32(zwlr_layer_surface_v1::ANCHOR_TOP | zwlr_layer_surface_v1::ANCHOR_LEFT)
                    .finish(),
            );
            let _ = self.conn.send(
                &Msg::new(self.layer_surface, zwlr_layer_surface_v1::SET_MARGIN)
                    .i32(spot.y.max(0))
                    .i32(0)
                    .i32(0)
                    .i32(spot.x.max(0))
                    .finish(),
            );
        } else if self.xdg_toplevel != 0 {
            if self.xdg_surface != 0 {
                let _ = self.conn.send(
                    &Msg::new(self.xdg_surface, xdg_surface::SET_WINDOW_GEOMETRY)
                        .i32(0)
                        .i32(0)
                        .i32(lw as i32)
                        .i32(lh as i32)
                        .finish(),
                );
            }
            let _ = self.conn.send(
                &Msg::new(self.xdg_toplevel, xdg_toplevel::SET_MIN_SIZE)
                    .i32(lw as i32)
                    .i32(lh as i32)
                    .finish(),
            );
            let _ = self.conn.send(
                &Msg::new(self.xdg_toplevel, xdg_toplevel::SET_MAX_SIZE)
                    .i32(lw as i32)
                    .i32(lh as i32)
                    .finish(),
            );
        }
        if self.viewport != 0 {
            let _ = self.conn.send(
                &Msg::new(self.viewport, wp_viewport::SET_DESTINATION)
                    .i32(lw as i32)
                    .i32(lh as i32)
                    .finish(),
            );
        } else if self.surface != 0 && self.compositor_ver >= 3 {
            let int_scale = (self.display_scale_pct / 100).max(1) as i32;
            let _ = self.conn.send(
                &Msg::new(self.surface, wl::wl_surface::SET_BUFFER_SCALE)
                    .i32(int_scale)
                    .finish(),
            );
        }
    }

    fn consume_incoming_activation(&mut self) {
        if self.xdg_activation == 0 || self.surface == 0 {
            return;
        }
        if let Some(tok) = runtime::take_wayland_incoming_activation_token() {
            let _ = self.conn.send(
                &Msg::new(self.xdg_activation, xdg_activation_v1::ACTIVATE)
                    .str(&tok)
                    .u32(self.surface)
                    .finish(),
            );
        }
    }

    pub fn show(&mut self) {
        if self.visible && self.surface != 0 {
            self.repaint();
            self.consume_incoming_activation();
            return;
        }
        self.destroy_surface();
        let surf = self.conn.alloc_id();
        if self
            .conn
            .send(
                &Msg::new(self.compositor, wl::wl_compositor::CREATE_SURFACE)
                    .u32(surf)
                    .finish(),
            )
            .is_err()
        {
            return;
        }
        self.surface = surf;
        self.configured = false;
        if self.viewporter != 0 {
            let vp = self.conn.alloc_id();
            let _ = self.conn.send(
                &Msg::new(self.viewporter, wp_viewporter::GET_VIEWPORT)
                    .u32(vp)
                    .u32(surf)
                    .finish(),
            );
            self.viewport = vp;
        }
        if self.frac_scale_mgr != 0 {
            let fs = self.conn.alloc_id();
            let _ = self.conn.send(
                &Msg::new(
                    self.frac_scale_mgr,
                    wp_fractional_scale_manager_v1::GET_FRACTIONAL_SCALE,
                )
                .u32(fs)
                .u32(surf)
                .finish(),
            );
            self.frac_scale = fs;
        }
        if self.layer_shell != 0 {
            let ls = self.conn.alloc_id();
            let _ = self.conn.send(
                &Msg::new(self.layer_shell, zwlr_layer_shell_v1::GET_LAYER_SURFACE)
                    .u32(ls)
                    .u32(surf)
                    .u32(0) // compositor picks active output
                    .u32(zwlr_layer_shell_v1::LAYER_OVERLAY)
                    .str("rgxy")
                    .finish(),
            );
            self.layer_surface = ls;
            let _ = self.conn.send(
                &Msg::new(ls, zwlr_layer_surface_v1::SET_EXCLUSIVE_ZONE)
                    .i32(-1)
                    .finish(),
            );
            let _ = self.conn.send(
                &Msg::new(ls, zwlr_layer_surface_v1::SET_KEYBOARD_INTERACTIVITY)
                    .u32(zwlr_layer_surface_v1::KB_EXCLUSIVE)
                    .finish(),
            );
            self.update_layer_geometry();
        } else if self.xdg_wm_base != 0 {
            let xs = self.conn.alloc_id();
            let _ = self.conn.send(
                &Msg::new(self.xdg_wm_base, xdg_wm_base::GET_XDG_SURFACE)
                    .u32(xs)
                    .u32(surf)
                    .finish(),
            );
            let tl = self.conn.alloc_id();
            let _ = self
                .conn
                .send(&Msg::new(xs, xdg_surface::GET_TOPLEVEL).u32(tl).finish());
            let _ = self.conn.send(
                &Msg::new(tl, xdg_toplevel::SET_TITLE)
                    .str(&self.title)
                    .finish(),
            );
            let _ = self
                .conn
                .send(&Msg::new(tl, xdg_toplevel::SET_APP_ID).str("rgxy").finish());
            self.xdg_surface = xs;
            self.xdg_toplevel = tl;
            self.update_layer_geometry();
        }
        let _ = self
            .conn
            .send(&Msg::new(surf, wl::wl_surface::COMMIT).finish());

        // Bounded wait for the first configure, so that a slow compositor
        // does not hold `show` for long. It is a wait and nothing more: a
        // compositor that has not answered in 400 ms is not said to have
        // answered. A buffer may be attached only to a configured surface,
        // and both shell protocols name anything else `unconfigured_buffer`
        // (xdg-shell: "Attaching a buffer to an unconfigured surface") — a
        // protocol error, which is the compositor closing the connection.
        // The wait used to set `configured` itself at the deadline, and the
        // frame it then drew was that error. `configured` stays what the
        // compositor said now; `repaint` holds the frame back until the
        // configure comes, and the clock's next tick after it draws.
        let deadline = x::monotonic_ms().saturating_add(400);
        let mut events = Vec::new();
        while !self.configured && !self.conn.is_dead() {
            while let Some((obj, op, payload)) = self.conn.next_event() {
                self.handle_wl_event(obj, op, &payload, &mut events);
            }
            if self.configured {
                break;
            }
            let now = x::monotonic_ms();
            if now >= deadline {
                break;
            }
            let mut pfd = x::pollfd {
                fd: self.conn.fd(),
                events: x::POLLIN,
                revents: 0,
            };
            let ready = unsafe { x::poll(&mut pfd, 1, (deadline - now).min(40) as c_int) };
            if ready > 0 {
                let _ = self.conn.read_available(false);
            }
        }
        self.queued_events.extend(events);
        self.visible = true;
        self.clock_running = true;
        self.shown_at_ms = x::monotonic_ms();
        self.repaint();
        self.consume_incoming_activation();
    }

    pub fn hide(&mut self) {
        self.destroy_surface();
        self.visible = false;
        self.clock_running = false;
        self.repeat = None;
        if let Some(xkb) = self.xkb.as_mut() {
            xkb.reset_compose();
        }
        runtime::set_wayland_paste_cache(None);
        self.last_press = None;
        self.field_click = None;
        self.calc_click = None;
        self.plot_click = None;
        self.plot_div_click = None;
        self.hover_point = None;
        self.ctrl_alt_held = false;
        self.resize_edge = None;
        self.dragging = false;
        self.dragging_calc = false;
        self.dragging_calc_scroll = false;
        self.dragging_calc_plot = None;
        self.dragging_calc_plot_pan = None;
        self.tab_drag.end();
        self.move_drag = None;
        self.edge_drag = EdgeDrag::default();
        self.edge_drag_right_dev = 0;
    }

    fn destroy_surface(&mut self) {
        for buf in self.buffers.drain(..) {
            buf.destroy(&mut self.conn);
        }
        if self.xdg_toplevel != 0 {
            let _ = self
                .conn
                .send(&Msg::new(self.xdg_toplevel, xdg_toplevel::DESTROY).finish());
            self.xdg_toplevel = 0;
        }
        if self.xdg_surface != 0 {
            let _ = self
                .conn
                .send(&Msg::new(self.xdg_surface, xdg_surface::DESTROY).finish());
            self.xdg_surface = 0;
        }
        if self.layer_surface != 0 {
            let _ = self
                .conn
                .send(&Msg::new(self.layer_surface, zwlr_layer_surface_v1::DESTROY).finish());
            self.layer_surface = 0;
        }
        if self.frac_scale != 0 {
            let _ = self
                .conn
                .send(&Msg::new(self.frac_scale, wp_fractional_scale_v1::DESTROY).finish());
            self.frac_scale = 0;
        }
        if self.viewport != 0 {
            let _ = self
                .conn
                .send(&Msg::new(self.viewport, wp_viewport::DESTROY).finish());
            self.viewport = 0;
        }
        if self.surface != 0 {
            let _ = self
                .conn
                .send(&Msg::new(self.surface, wl::wl_surface::DESTROY).finish());
            self.surface = 0;
        }
        self.configured = false;
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn is_on_the_screen(&self) -> bool {
        self.visible && self.surface != 0
    }

    pub fn repaint(&mut self) {
        if !self.visible || self.surface == 0 || !self.configured || self.conn.is_dead() {
            return;
        }
        self.renderer.set_scale(self.scale);
        self.renderer.set_overlay(
            self.hover_point,
            self.resize_edge,
            self.edge_drag.is_active(),
        );
        self.renderer.set_ctrl_alt(self.ctrl_alt_held);
        let (bw, bh) = self.buffer_size();
        self.renderer.resize(self.fitted.0, self.fitted.1);
        let _ = self.renderer.draw(&self.view, self.lang);
        let sw = self.renderer.surface.width;
        let sh = self.renderer.surface.height;
        let target_w = sw.max(1);
        let target_h = sh.max(1);

        // Reclaim any released buffers whose dimensions no longer match, and never destroy a busy buffer.
        let mut kept = Vec::with_capacity(self.buffers.len());
        for buf in self.buffers.drain(..) {
            if !buf.busy && (buf.width != target_w || buf.height != target_h) {
                buf.destroy(&mut self.conn);
            } else {
                kept.push(buf);
            }
        }
        self.buffers = kept;
        let states: Vec<(bool, u32, u32)> = self
            .buffers
            .iter()
            .map(|b| (b.busy, b.width, b.height))
            .collect();
        let idx = match pick_free_buffer(&states, target_w, target_h) {
            Some(i) => i,
            None => {
                if self.buffers.len() >= 4 {
                    return;
                }
                match ShmBuf::create(&mut self.conn, self.shm, target_w, target_h) {
                    Ok(b) => {
                        self.buffers.push(b);
                        self.buffers.len() - 1
                    }
                    Err(_) => return,
                }
            }
        };
        let buf_id = {
            let b = &mut self.buffers[idx];
            copy_premultiplied(b.ptr, &self.renderer.surface.pixels, self.alpha);
            b.busy = true;
            b.buf_id
        };
        let _ = (bw, bh);
        self.update_layer_geometry();
        let _ = self.conn.send(
            &Msg::new(self.surface, wl::wl_surface::ATTACH)
                .u32(buf_id)
                .i32(0)
                .i32(0)
                .finish(),
        );
        if self.compositor_ver >= 4 {
            let _ = self.conn.send(
                &Msg::new(self.surface, wl::wl_surface::DAMAGE_BUFFER)
                    .i32(0)
                    .i32(0)
                    .i32(target_w as i32)
                    .i32(target_h as i32)
                    .finish(),
            );
        }
        let _ = self.conn.send(
            &Msg::new(self.surface, wl::wl_surface::DAMAGE)
                .i32(0)
                .i32(0)
                .i32(i32::MAX / 2)
                .i32(i32::MAX / 2)
                .finish(),
        );
        let _ = self
            .conn
            .send(&Msg::new(self.surface, wl::wl_surface::COMMIT).finish());
    }

    pub fn start_clock(&self) {}
    pub fn stop_clock(&self) {}
    pub fn post_toggle(&self) {}

    fn plot_canvas_painted(&mut self) -> Option<Option<rgy_launcher::layout::PlotCanvasSize>> {
        let canvas = self.renderer.calc_plot_size();
        if self.plot_canvas_told == Some(canvas) {
            return None;
        }
        self.plot_canvas_told = Some(canvas);
        Some(canvas)
    }

    fn flush_pending_clipboard(&mut self) {
        if !runtime::take_wayland_copy_pending() {
            return;
        }
        let bytes = crate::actions::clipboard_bytes();
        if needs_clipboard_fallback(self.data_dev_mgr, self.data_device, self.last_serial) {
            crate::actions::wayland_copy_fallback(&bytes);
            return;
        }
        if self.data_source != 0 {
            let _ = self
                .conn
                .send(&Msg::new(self.data_source, wl::wl_data_source::DESTROY).finish());
            self.data_source = 0;
        }
        let src = self.conn.alloc_id();
        let _ = self.conn.send(
            &Msg::new(
                self.data_dev_mgr,
                wl::wl_data_device_manager::CREATE_DATA_SOURCE,
            )
            .u32(src)
            .finish(),
        );
        for mime in ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"] {
            let _ = self
                .conn
                .send(&Msg::new(src, wl::wl_data_source::OFFER).str(mime).finish());
        }
        let _ = self.conn.send(
            &Msg::new(self.data_device, wl::wl_data_device::SET_SELECTION)
                .u32(src)
                .u32(self.last_serial)
                .finish(),
        );
        self.data_source = src;
        self.data_source_bytes = bytes;
    }

    fn set_cursor(&mut self, shape: u32) {
        if self.cursor_shape_dev == 0 || shape == self.last_cursor {
            return;
        }
        self.last_cursor = shape;
        let _ = self.conn.send(
            &Msg::new(self.cursor_shape_dev, wp_cursor_shape_device_v1::SET_SHAPE)
                .u32(self.pointer_enter_serial)
                .u32(shape)
                .finish(),
        );
    }

    pub fn pump(&mut self, mut on_event: impl FnMut(Event) -> Control) -> Result<(), String> {
        let wake_fd = runtime::wake_read_fd();
        let poll_in = x::POLLIN;
        loop {
            if self.conn.is_dead() {
                return Err(self
                    .conn
                    .take_error()
                    .unwrap_or_else(|| "Wayland compositor connection closed".to_string()));
            }
            for ev in core::mem::take(&mut self.queued_events) {
                let go = self.apply(on_event(ev));
                self.flush_pending_clipboard();
                if !go {
                    return Ok(());
                }
            }
            let wl_fd = self.conn.fd();
            let sole_fd = crate::sole::listen_fd();
            let tray_fd = self.tray.as_ref().map_or(-1, Tray::fd);
            let mut fds = [
                x::pollfd {
                    fd: wl_fd,
                    events: poll_in,
                    revents: 0,
                },
                x::pollfd {
                    fd: wake_fd,
                    events: poll_in,
                    revents: 0,
                },
                x::pollfd {
                    fd: sole_fd,
                    events: poll_in,
                    revents: 0,
                },
                x::pollfd {
                    fd: tray_fd,
                    events: poll_in,
                    revents: 0,
                },
            ];
            let mut timeout = tick_timeout(
                self.visible && self.clock_running,
                self.renderer.is_animating(),
            );
            if let Some(rep) = &self.repeat
                && self.visible
            {
                let now = x::monotonic_ms();
                let left = rep.next_ms.saturating_sub(now) as i32;
                timeout = timeout.min(left.max(1));
            }
            let rc = unsafe { x::poll(fds.as_mut_ptr(), fds.len(), timeout) };
            if rc < 0 {
                continue;
            }
            if rc == 0 && self.visible {
                let go = self.apply(on_event(Event::Tick));
                self.flush_pending_clipboard();
                if !go {
                    return Ok(());
                }
            }
            if fds[0].revents != 0 {
                self.conn.read_available(false)?;
            }
            let mut events = Vec::new();
            while let Some((obj, op, payload)) = self.conn.next_event() {
                self.handle_wl_event(obj, op, &payload, &mut events);
            }
            for ev in events {
                let go = self.apply(on_event(ev));
                self.flush_pending_clipboard();
                if !go {
                    return Ok(());
                }
            }
            // Key repeat tick.
            if self.visible
                && let Some(rep) = self.repeat.clone()
                && x::monotonic_ms() >= rep.next_ms
                && self.repeat_rate > 0
            {
                let interval = (1000 / self.repeat_rate).max(10) as u64;
                self.repeat = Some(PendingRepeat {
                    evdev: rep.evdev,
                    next_ms: x::monotonic_ms().saturating_add(interval),
                });
                if let Some(key) = self.translate_key(rep.evdev) {
                    let go = self.apply(on_event(Event::Key(key)));
                    self.flush_pending_clipboard();
                    if !go {
                        return Ok(());
                    }
                }
            }
            if let Some(canvas) = self.plot_canvas_painted() {
                let go = self.apply(on_event(Event::PlotCanvas(canvas)));
                self.flush_pending_clipboard();
                if !go {
                    return Ok(());
                }
            }
            if (fds[1].revents & poll_in) != 0 {
                let mut buf = [0u8; 32];
                let mut woken = false;
                loop {
                    let n = unsafe { x::read(wake_fd, buf.as_mut_ptr().cast::<c_void>(), 32) };
                    if n <= 0 {
                        break;
                    }
                    woken = true;
                }
                if woken {
                    let go = self.apply(on_event(Event::Wake));
                    self.flush_pending_clipboard();
                    if !go {
                        return Ok(());
                    }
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
                let go = self.apply(on_event(ev));
                self.flush_pending_clipboard();
                if !go {
                    return Ok(());
                }
            }
            if fds[3].revents != 0 {
                let tray_events = self.tray.as_mut().map_or_else(Vec::new, Tray::read_events);
                for ev in tray_events {
                    if ev == Event::Show {
                        self.tray_show_until_ms = x::monotonic_ms().saturating_add(500);
                    }
                    let go = self.apply(on_event(ev));
                    self.flush_pending_clipboard();
                    if !go {
                        return Ok(());
                    }
                }
            }
            if self.visible && self.renderer.is_animating() {
                self.repaint();
            }
        }
    }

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

    fn translate_key(&mut self, evdev: u32) -> Option<Key> {
        let (sym, mask, text) = self.xkb.as_mut()?.translate(evdev)?;
        let ctrl = decode::ctrl_of(mask);
        let shift = decode::shift_of(mask);
        let alt = decode::alt_of(mask);
        decode::typed_key(sym, ctrl, shift, alt, text.as_bytes())
            .or_else(|| decode::key_of(sym, ctrl, alt))
    }

    /// Mint a one-shot `xdg_activation_v1` token so apps launched via `xdg-open`
    /// or `$EDITOR` receive compositor focus without focus-stealing prevention.
    fn request_activation_token(&mut self) {
        if self.xdg_activation == 0 || self.surface == 0 || self.seat == 0 || self.last_serial == 0
        {
            return;
        }
        let tok_id = self.conn.alloc_id();
        let _ = self.conn.send(
            &Msg::new(self.xdg_activation, xdg_activation_v1::GET_ACTIVATION_TOKEN)
                .u32(tok_id)
                .finish(),
        );
        let _ = self.conn.send(
            &Msg::new(tok_id, xdg_activation_token_v1::SET_SERIAL)
                .u32(self.last_serial)
                .u32(self.seat)
                .finish(),
        );
        let _ = self.conn.send(
            &Msg::new(tok_id, xdg_activation_token_v1::SET_APP_ID)
                .str("rgxy")
                .finish(),
        );
        let _ = self.conn.send(
            &Msg::new(tok_id, xdg_activation_token_v1::SET_SURFACE)
                .u32(self.surface)
                .finish(),
        );
        let _ = self
            .conn
            .send(&Msg::new(tok_id, xdg_activation_token_v1::COMMIT).finish());

        let deadline = x::monotonic_ms().saturating_add(40);
        let mut received = false;
        let mut deferred = Vec::new();
        while !received && !self.conn.is_dead() {
            while let Some((obj, op, payload)) = self.conn.next_event() {
                if obj == tok_id && op == xdg_activation_token_v1::EV_DONE {
                    if let Some(tok) = Reader::new(&payload).str() {
                        runtime::set_wayland_activation_token(tok);
                    }
                    received = true;
                } else {
                    self.handle_wl_event(obj, op, &payload, &mut deferred);
                }
            }
            if received {
                break;
            }
            let now = x::monotonic_ms();
            if now >= deadline {
                break;
            }
            let mut pfd = x::pollfd {
                fd: self.conn.fd(),
                events: x::POLLIN,
                revents: 0,
            };
            let ready = unsafe { x::poll(&mut pfd, 1, (deadline - now).min(20) as c_int) };
            if ready > 0 {
                let _ = self.conn.read_available(false);
            }
        }
        let _ = self
            .conn
            .send(&Msg::new(tok_id, xdg_activation_token_v1::DESTROY).finish());
        self.queued_events.extend(deferred);
    }

    fn handle_wl_event(&mut self, obj: u32, op: u16, payload: &[u8], events: &mut Vec<Event>) {
        if obj == WL_DISPLAY_ID {
            if op == wl::wl_display::EV_ERROR {
                let mut r = Reader::new(payload);
                let eobj = r.u32().unwrap_or(0);
                let ecode = r.u32().unwrap_or(0);
                let emsg = r.str().unwrap_or("");
                self.conn
                    .set_error(wl::format_display_error(eobj, ecode, emsg));
            } else if op == wl::wl_display::EV_DELETE_ID {
                if let Some(id) = Reader::new(payload).u32() {
                    self.conn.recycle_id(id);
                }
            }
            return;
        }
        // Buffer release events.
        if op == wl::wl_buffer::EV_RELEASE
            && let Some(pos) = self.buffers.iter().position(|b| b.buf_id == obj)
        {
            self.buffers[pos].busy = false;
            let cur_w = self.renderer.surface.width.max(1);
            let cur_h = self.renderer.surface.height.max(1);
            let mismatch = self.buffers[pos].width != cur_w || self.buffers[pos].height != cur_h;
            let free_matching = self
                .buffers
                .iter()
                .filter(|b| !b.busy && b.width == cur_w && b.height == cur_h)
                .count();
            if mismatch || free_matching > 2 {
                let old = self.buffers.remove(pos);
                old.destroy(&mut self.conn);
            }
            return;
        }
        if obj == self.surface && self.surface != 0 && op == wl::wl_surface::EV_ENTER {
            if let Some(output_id) = Reader::new(payload).u32()
                && let Some(idx) = self.outputs.iter().position(|o| o.id == output_id)
                && idx != self.active_output
            {
                let prev_size = self.active_output_size();
                let prev_scale = self.display_scale_pct;
                self.active_output = idx;
                if self.frac_scale == 0 {
                    let s = self.outputs[idx].scale.max(1) as u32;
                    let pct = (s * 100).clamp(100, 400);
                    self.display_scale_pct = pct;
                    self.scale = scale_of(self.zoom, self.display_scale_pct);
                    self.renderer.set_scale(self.scale);
                }
                let next_size = self.active_output_size();
                if self.visible && (prev_size != next_size || prev_scale != self.display_scale_pct)
                {
                    self.repaint();
                }
            }
            return;
        }
        if let Some(idx) = self.outputs.iter().position(|o| o.id == obj) {
            let mut r = Reader::new(payload);
            match op {
                wl::wl_output::EV_MODE => {
                    let (Some(flags), Some(w), Some(h)) = (r.u32(), r.i32(), r.i32()) else {
                        return;
                    };
                    if flags & wl::wl_output::MODE_CURRENT != 0 && w > 0 && h > 0 {
                        self.outputs[idx].pixel_w = w;
                        self.outputs[idx].pixel_h = h;
                    }
                }
                wl::wl_output::EV_SCALE => {
                    if let Some(s) = r.i32()
                        && s > 0
                    {
                        self.outputs[idx].scale = s;
                        if idx == self.active_output && self.frac_scale == 0 {
                            self.display_scale_pct = (s as u32 * 100).clamp(100, 400);
                            self.scale = scale_of(self.zoom, self.display_scale_pct);
                            self.renderer.set_scale(self.scale);
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        if let Some(idx) = self
            .outputs
            .iter()
            .position(|o| o.xdg_output_id != 0 && o.xdg_output_id == obj)
        {
            if op == zxdg_output_v1::EV_LOGICAL_SIZE {
                let mut r = Reader::new(payload);
                if let (Some(w), Some(h)) = (r.i32(), r.i32())
                    && w > 0
                    && h > 0
                {
                    let prev = self.active_output_size();
                    self.outputs[idx].logical_w = w;
                    self.outputs[idx].logical_h = h;
                    if idx == self.active_output && self.visible && prev != (w, h) {
                        self.update_layer_geometry();
                    }
                }
            }
            return;
        }
        if obj == self.frac_scale && op == wp_fractional_scale_v1::EV_PREFERRED_SCALE {
            if let Some(s120) = Reader::new(payload).u32()
                && s120 > 0
            {
                let pct = ((s120 * 100 + 60) / 120).clamp(100, 400);
                if pct != self.display_scale_pct {
                    self.display_scale_pct = pct;
                    self.scale = scale_of(self.zoom, self.display_scale_pct);
                    self.renderer.set_scale(self.scale);
                    if self.visible {
                        self.repaint();
                    }
                }
            }
            return;
        }
        if obj == self.layer_surface {
            match op {
                zwlr_layer_surface_v1::EV_CONFIGURE => {
                    let mut r = Reader::new(payload);
                    if let Some(serial) = r.u32() {
                        let _ = self.conn.send(
                            &Msg::new(self.layer_surface, zwlr_layer_surface_v1::ACK_CONFIGURE)
                                .u32(serial)
                                .finish(),
                        );
                        self.configured = true;
                    }
                }
                zwlr_layer_surface_v1::EV_CLOSED => {
                    self.hide();
                    events.push(Event::FocusLost);
                }
                _ => {}
            }
            return;
        }
        if obj == self.xdg_wm_base && op == xdg_wm_base::EV_PING {
            if let Some(serial) = Reader::new(payload).u32() {
                let _ = self.conn.send(
                    &Msg::new(self.xdg_wm_base, xdg_wm_base::PONG)
                        .u32(serial)
                        .finish(),
                );
            }
            return;
        }
        if obj == self.xdg_surface && op == xdg_surface::EV_CONFIGURE {
            if let Some(serial) = Reader::new(payload).u32() {
                let _ = self.conn.send(
                    &Msg::new(self.xdg_surface, xdg_surface::ACK_CONFIGURE)
                        .u32(serial)
                        .finish(),
                );
                self.configured = true;
            }
            return;
        }
        if obj == self.xdg_toplevel && op == xdg_toplevel::EV_CLOSE {
            self.hide();
            events.push(Event::FocusLost);
            return;
        }
        if obj == self.seat && op == wl::wl_seat::EV_CAPABILITIES {
            let Some(caps) = Reader::new(payload).u32() else {
                return;
            };
            if caps & wl::wl_seat::CAP_POINTER != 0 {
                if self.pointer == 0 {
                    let p = self.conn.alloc_id();
                    let _ = self.conn.send(
                        &Msg::new(self.seat, wl::wl_seat::GET_POINTER)
                            .u32(p)
                            .finish(),
                    );
                    self.pointer = p;
                    if self.cursor_shape_mgr != 0 {
                        let dev = self.conn.alloc_id();
                        let _ = self.conn.send(
                            &Msg::new(
                                self.cursor_shape_mgr,
                                wp_cursor_shape_manager_v1::GET_POINTER,
                            )
                            .u32(dev)
                            .u32(p)
                            .finish(),
                        );
                        self.cursor_shape_dev = dev;
                    }
                }
            } else if self.pointer != 0 {
                if self.cursor_shape_dev != 0 {
                    let _ = self.conn.send(
                        &Msg::new(self.cursor_shape_dev, wp_cursor_shape_device_v1::DESTROY)
                            .finish(),
                    );
                    self.cursor_shape_dev = 0;
                }
                if self.seat_ver >= 3 {
                    let _ = self
                        .conn
                        .send(&Msg::new(self.pointer, wl::wl_pointer::RELEASE).finish());
                }
                self.pointer = 0;
                self.last_cursor = 0;
                self.hover_point = None;
            }
            if caps & wl::wl_seat::CAP_KEYBOARD != 0 {
                if self.keyboard == 0 {
                    let kb = self.conn.alloc_id();
                    let _ = self.conn.send(
                        &Msg::new(self.seat, wl::wl_seat::GET_KEYBOARD)
                            .u32(kb)
                            .finish(),
                    );
                    self.keyboard = kb;
                }
            } else if self.keyboard != 0 {
                if self.seat_ver >= 3 {
                    let _ = self
                        .conn
                        .send(&Msg::new(self.keyboard, wl::wl_keyboard::RELEASE).finish());
                }
                self.keyboard = 0;
                self.repeat = None;
                self.ctrl_alt_held = false;
                if let Some(xkb) = self.xkb.as_mut() {
                    xkb.reset_compose();
                }
            }
            return;
        }
        if obj == self.keyboard {
            self.handle_keyboard(op, payload, events);
            return;
        }
        if obj == self.pointer {
            self.handle_pointer(op, payload, events);
            return;
        }
        if obj == self.data_source && self.data_source != 0 {
            if op == wl::wl_data_source::EV_SEND {
                if let Some(fd) = self.conn.take_fd() {
                    let mut off = 0usize;
                    while off < self.data_source_bytes.len() {
                        let n = unsafe {
                            x::write(
                                fd,
                                self.data_source_bytes[off..].as_ptr().cast::<c_void>(),
                                self.data_source_bytes.len() - off,
                            )
                        };
                        if n <= 0 {
                            break;
                        }
                        off += n as usize;
                    }
                    unsafe { x::close(fd) };
                }
            } else if op == wl::wl_data_source::EV_CANCELLED {
                let _ = self
                    .conn
                    .send(&Msg::new(self.data_source, wl::wl_data_source::DESTROY).finish());
                self.data_source = 0;
                self.data_source_bytes.clear();
            }
            return;
        }
        if obj == self.data_device && self.data_device != 0 {
            self.handle_data_device(op, payload, events);
            return;
        }
        if op == wl::wl_data_offer::EV_OFFER {
            if let Some(mime) = Reader::new(payload).str() {
                if let Some(offer) = self.pending_offer.as_mut()
                    && obj == offer.id
                {
                    offer.record_mime(mime);
                } else if let Some(offer) = self.sel_offer.as_mut()
                    && obj == offer.id
                {
                    offer.record_mime(mime);
                } else if let Some(offer) = self.dnd_offer.as_mut()
                    && obj == offer.id
                {
                    offer.record_mime(mime);
                }
            }
        }
    }

    fn receive_offer(
        &mut self,
        offer_id: u32,
        mime: &str,
        max_bytes: usize,
        timeout_ms: u64,
    ) -> Option<Vec<u8>> {
        let mut fds = [0 as c_int; 2];
        if unsafe { x::pipe2(fds.as_mut_ptr(), x::O_CLOEXEC) } != 0 {
            return None;
        }
        let sent = self.conn.send_with_fd(
            &Msg::new(offer_id, wl::wl_data_offer::RECEIVE)
                .str(mime)
                .finish(),
            Some(fds[1]),
        );
        unsafe { x::close(fds[1]) };
        if sent.is_err() {
            unsafe { x::close(fds[0]) };
            return None;
        }
        let _ = self.conn.read_available(false);
        let mut bytes = Vec::new();
        let mut buf = [0u8; 4096];
        let deadline = x::monotonic_ms().saturating_add(timeout_ms);
        loop {
            let now = x::monotonic_ms();
            if now >= deadline {
                break;
            }
            let mut pfd = x::pollfd {
                fd: fds[0],
                events: x::POLLIN,
                revents: 0,
            };
            if unsafe { x::poll(&mut pfd, 1, (deadline - now).min(50) as c_int) } <= 0 {
                continue;
            }
            let n = unsafe { x::read(fds[0], buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
            if n <= 0 {
                break;
            }
            let take = (n as usize).min(max_bytes.saturating_sub(bytes.len()));
            bytes.extend_from_slice(&buf[..take]);
            if bytes.len() >= max_bytes {
                break;
            }
        }
        unsafe { x::close(fds[0]) };
        Some(bytes)
    }

    /// Prefetch clipboard text natively so `actions::paste_text` avoids spawning
    /// `wl-paste` (and never deadlocks when this window owns `data_source`).
    fn prefetch_selection_text(&mut self) {
        if self.data_source != 0 {
            runtime::set_wayland_paste_cache(Some(self.data_source_bytes.clone()));
            return;
        }
        if let Some(offer) = self.sel_offer.as_ref() {
            if let Some(mime) = offer.text_mime {
                let offer_id = offer.id;
                // An owner that did not answer in time answered nothing:
                // `None` is kept as that, and the paste falls through to
                // `wl-paste` and asks again. The nothing used to be kept
                // as an empty answer — "the clipboard has no text" — and
                // every paste after it did nothing until the clipboard
                // changed.
                let bytes = self.receive_offer(offer_id, mime, 1024 * 1024, 250);
                runtime::set_wayland_paste_cache(bytes);
            } else {
                // The owner has no text to give at all (an image, files):
                // that is an answer, and it is kept as one.
                runtime::set_wayland_paste_cache(Some(Vec::new()));
            }
        } else {
            runtime::set_wayland_paste_cache(None);
        }
    }

    fn handle_keyboard(&mut self, op: u16, payload: &[u8], events: &mut Vec<Event>) {
        let mut r = Reader::new(payload);
        match op {
            wl::wl_keyboard::EV_KEYMAP => {
                let (Some(format), Some(size)) = (r.u32(), r.u32()) else {
                    return;
                };
                let Some(fd) = self.conn.take_fd() else {
                    return;
                };
                if format == wl::wl_keyboard::KEYMAP_XKB_V1 && size > 0 {
                    let ptr = unsafe {
                        x::mmap(
                            core::ptr::null_mut(),
                            size as usize,
                            x::PROT_READ,
                            x::MAP_SHARED,
                            fd,
                            0,
                        )
                    };
                    if ptr != x::MAP_FAILED && !ptr.is_null() {
                        if let Some(xkb) = self.xkb.as_mut() {
                            xkb.set_keymap_nul(ptr.cast::<c_char>());
                        }
                        unsafe { x::munmap(ptr, size as usize) };
                    }
                }
                unsafe { x::close(fd) };
            }
            wl::wl_keyboard::EV_ENTER => {
                if let Some(serial) = r.u32() {
                    self.last_serial = serial;
                }
            }
            wl::wl_keyboard::EV_LEAVE => {
                self.repeat = None;
                if let Some(xkb) = self.xkb.as_mut() {
                    xkb.reset_compose();
                }
                let now = x::monotonic_ms();
                if self.visible
                    && now >= self.tray_show_until_ms
                    && now.saturating_sub(self.shown_at_ms) > 150
                {
                    events.push(Event::FocusLost);
                }
            }
            wl::wl_keyboard::EV_MODIFIERS => {
                let (Some(_serial), Some(dep), Some(lat), Some(loc), Some(grp)) =
                    (r.u32(), r.u32(), r.u32(), r.u32(), r.u32())
                else {
                    return;
                };
                if let Some(xkb) = self.xkb.as_mut() {
                    xkb.update_modifiers(dep, lat, loc, grp);
                    let mask = xkb.current_mask();
                    let next = decode::ctrl_of(mask) && decode::alt_of(mask);
                    if next != self.ctrl_alt_held {
                        self.ctrl_alt_held = next;
                        if self.visible {
                            self.repaint();
                        }
                    }
                }
            }
            wl::wl_keyboard::EV_REPEAT_INFO => {
                if let (Some(rate), Some(delay)) = (r.i32(), r.i32()) {
                    self.repeat_rate = rate;
                    self.repeat_delay = delay;
                }
            }
            wl::wl_keyboard::EV_KEY => {
                let (Some(serial), Some(_time), Some(evdev), Some(state)) =
                    (r.u32(), r.u32(), r.u32(), r.u32())
                else {
                    return;
                };
                self.last_serial = serial;
                if state == wl::wl_keyboard::KEY_PRESSED {
                    if let Some(key) = self.translate_key(evdev) {
                        if matches!(key, Key::Enter | Key::CtrlEnter | Key::AltEnter) {
                            self.request_activation_token();
                        } else if key == Key::CtrlV {
                            self.prefetch_selection_text();
                        }
                        events.push(Event::Key(key));
                        if self.repeat_rate > 0 && is_repeatable_key(key) {
                            self.repeat = Some(PendingRepeat {
                                evdev,
                                next_ms: x::monotonic_ms()
                                    .saturating_add(self.repeat_delay.max(150) as u64),
                            });
                        } else {
                            self.repeat = None;
                        }
                    } else {
                        self.repeat = None;
                    }
                } else if self.repeat.as_ref().is_some_and(|rep| rep.evdev == evdev) {
                    self.repeat = None;
                }
            }
            _ => {}
        }
    }

    fn pointer_model_xy(&self) -> (i32, i32) {
        let zp = self.zoom.percent().max(1) as f64;
        let mx = (self.pointer_dev.0 * 100.0 / zp) as i32;
        let my = (self.pointer_dev.1 * 100.0 / zp) as i32;
        (mx, my)
    }

    fn handle_pointer(&mut self, op: u16, payload: &[u8], events: &mut Vec<Event>) {
        let mut r = Reader::new(payload);
        match op {
            wl::wl_pointer::EV_ENTER => {
                let (Some(serial), Some(_surf), Some(px), Some(py)) =
                    (r.u32(), r.u32(), r.fixed(), r.fixed())
                else {
                    return;
                };
                self.pointer_enter_serial = serial;
                self.last_serial = serial;
                self.pointer_dev = (px, py);
                self.last_cursor = 0;
                self.hover_point = Some(self.pointer_model_xy());
                if self.visible {
                    self.repaint();
                }
            }
            wl::wl_pointer::EV_LEAVE => {
                self.hover_point = None;
                self.dragging = false;
                self.dragging_calc = false;
                self.dragging_calc_scroll = false;
                self.dragging_calc_plot = None;
                self.dragging_calc_plot_pan = None;
                if self.visible {
                    self.repaint();
                }
            }
            wl::wl_pointer::EV_MOTION => {
                let (Some(_time), Some(px), Some(py)) = (r.u32(), r.fixed(), r.fixed()) else {
                    return;
                };
                self.pointer_dev = (px, py);
                let (x, y) = self.pointer_model_xy();
                let prev = self.hover_point;
                self.hover_point = Some((x, y));

                // Cursor feedback.
                let prev_over_plot_div =
                    prev.is_some_and(|(px, py)| self.renderer.calc_plot_divider_at(px, py));
                let over_edge = self.renderer.resize_edge_at(x).is_some();
                let over_plot_div = self.renderer.calc_plot_divider_at(x, y);
                let over_btn = self.renderer.hover_new_tab_at(x, y)
                    || self.renderer.hover_settings_at(x, y)
                    || self.renderer.hover_mode_at(x, y)
                    || self.renderer.backdrop_banner_at(x, y)
                    || self.renderer.star_at(x, y, &self.view).is_some()
                    || self.renderer.calc_load_at(x, y)
                    || self.renderer.calc_save_at(x, y)
                    || self.renderer.calc_plot_expand_at(x, y)
                    || self.renderer.calc_plot_copy_at(x, y);
                let over_text = (self.renderer.field_at(x, y, &self.view)
                    || self.renderer.calc_results_at(x, y))
                    && !over_btn;
                let shape = if self.dragging_calc_plot.is_some() || over_plot_div {
                    wp_cursor_shape_device_v1::SHAPE_NS_RESIZE
                } else if self.edge_drag.is_active() || (self.ctrl_alt_held && over_edge) {
                    wp_cursor_shape_device_v1::SHAPE_EW_RESIZE
                } else if over_btn {
                    wp_cursor_shape_device_v1::SHAPE_POINTER
                } else if over_text {
                    wp_cursor_shape_device_v1::SHAPE_TEXT
                } else {
                    wp_cursor_shape_device_v1::SHAPE_DEFAULT
                };
                self.set_cursor(shape);

                if let Some((lx, ly)) = self.dragging_calc_plot_pan {
                    self.dragging_calc_plot_pan = Some((x, y));
                    if let Some((_, _, pw, ph)) = self.renderer.calc_plot_canvas_rect()
                        && pw > 0
                        && ph > 0
                    {
                        let (dx_px, dy_px) = (x - lx, y - ly);
                        if dx_px != 0 || dy_px != 0 {
                            events.push(Event::Mouse(Mouse::CasPlotDrag {
                                dx_px,
                                dy_px,
                                plot_w: pw as u32,
                                plot_h: ph as u32,
                            }));
                        }
                    }
                    return;
                }
                if let Some((grab_y, start_h)) = self.dragging_calc_plot {
                    let h = (i32::from(start_h) + (y - grab_y)).clamp(
                        rgy_launcher::layout::PLOT_MIN_HEIGHT as i32,
                        rgy_launcher::layout::PLOT_MAX_HEIGHT as i32,
                    ) as u16;
                    events.push(Event::Mouse(Mouse::CasPlotResize { height: h }));
                    return;
                }
                if self.dragging_calc_scroll {
                    if let Some(top) = self.renderer.calc_scroll_top_at(x, y, false) {
                        events.push(Event::Mouse(Mouse::CalcScroll { top }));
                    }
                    return;
                }
                if self.dragging_calc
                    && let Some(pane) = self.view.calc_pane.as_ref()
                {
                    let index = self
                        .renderer
                        .calc_index_clamped(x, y, pane.results_box.text());
                    events.push(Event::Mouse(Mouse::CalcResultDrag { index }));
                    return;
                }
                if self.dragging
                    && let Some(index) = self.renderer.index_at(x, y, &self.view.query)
                {
                    events.push(Event::Mouse(Mouse::FieldDrag { index }));
                    return;
                }
                if self.tab_drag.is_active() {
                    if let Some(to) = self.renderer.tab_at(x, y, &self.view)
                        && let Some(from) = self.tab_drag.from
                        && from != to
                    {
                        self.tab_drag.start(to);
                        events.push(Event::Mouse(Mouse::TabDrag { from, to }));
                    }
                    return;
                }
                if let Some(drag) = self.move_drag {
                    let (out_w, out_h) = self.active_output_size();
                    let (lw, lh) = self.logical_size();
                    let root = (
                        self.current_spot.0 + self.pointer_dev.0 as i32,
                        self.current_spot.1 + self.pointer_dev.1 as i32,
                    );
                    let (nx, ny) =
                        drag.origin_at(root, (0, 0, out_w, out_h), (lw as i32, lh as i32));
                    if (nx, ny) != self.current_spot {
                        self.anchor = geometry::anchor_of(
                            (0, 0, out_w, out_h),
                            (nx, ny),
                            (lw as i32, lh as i32),
                        );
                        self.update_layer_geometry();
                        if self.surface != 0 {
                            let _ = self
                                .conn
                                .send(&Msg::new(self.surface, wl::wl_surface::COMMIT).finish());
                        }
                    }
                    return;
                }
                if self.edge_drag.is_active()
                    && let Some(edge) = self.edge_drag.edge
                {
                    let root_dev_x = self.current_spot.0 + self.pointer_dev.0 as i32;
                    let dx_model = signed_model_delta(
                        root_dev_x - self.edge_drag.start_root_x,
                        self.zoom.percent(),
                    );
                    let max_model_w = rgy_launcher::layout::model_pixels(
                        self.active_output_size().0.max(320) as u32,
                        self.zoom.percent(),
                    );
                    let w =
                        edge_drag_width(edge, self.edge_drag.start_width, dx_model, max_model_w);
                    events.push(Event::Mouse(Mouse::Resize { width: w }));
                    return;
                }
                let plot_active = self
                    .view
                    .calc_pane
                    .as_ref()
                    .is_some_and(|p| p.plot.is_some());
                let need = (plot_active && prev.map(|(px, _)| px / 2) != Some(x / 2))
                    || over_btn
                    || over_plot_div != prev_over_plot_div
                    || (self.view.hover_highlight
                        && (prev.map(|(_, py)| py / 4) != Some(y / 4) || prev.is_none()));
                if need && self.visible {
                    self.repaint();
                }
            }
            wl::wl_pointer::EV_BUTTON => {
                let (Some(serial), Some(time), Some(btn), Some(state)) =
                    (r.u32(), r.u32(), r.u32(), r.u32())
                else {
                    return;
                };
                self.last_serial = serial;
                let (x, y) = self.pointer_model_xy();
                let mods = self.xkb.as_ref().map_or(0, Xkb::current_mask);
                if state != wl::wl_pointer::BTN_PRESSED {
                    if self.move_drag.take().is_some() {
                        events.push(Event::Mouse(Mouse::Moved {
                            across: Some(self.anchor.0),
                            down: Some(self.anchor.1),
                        }));
                    }
                    if self.edge_drag.is_active() {
                        let was_left = self.edge_drag.edge == Some(ResizeEdge::Left);
                        let across = was_left.then(|| self.current_across());
                        if let Some(a) = across {
                            self.anchor.0 = a;
                        }
                        self.edge_drag = EdgeDrag::default();
                        self.edge_drag_right_dev = 0;
                        self.resize_edge = None;
                        events.push(Event::Mouse(Mouse::ResizeEnd { across }));
                    }
                    self.dragging = false;
                    self.dragging_calc = false;
                    self.dragging_calc_scroll = false;
                    self.dragging_calc_plot = None;
                    self.dragging_calc_plot_pan = None;
                    self.tab_drag.end();
                    return;
                }
                let t = c_ulong::from(time);
                if btn == wl::wl_pointer::BTN_RIGHT || btn == BUTTON3 {
                    if self.renderer.field_at(x, y, &self.view) {
                        self.prefetch_selection_text();
                        events.push(Event::Mouse(Mouse::Context));
                    } else if let Some(index) = self.renderer.tab_at(x, y, &self.view) {
                        events.push(Event::Mouse(Mouse::TabContext { index }));
                    } else {
                        events.push(Event::Mouse(Mouse::RowContext {
                            x: x.max(0) as u32,
                            y: y.max(0) as u32,
                        }));
                    }
                    return;
                }
                if btn == wl::wl_pointer::BTN_MIDDLE || btn == BUTTON2 {
                    if let Some(index) = self.renderer.tab_at(x, y, &self.view) {
                        events.push(Event::Mouse(Mouse::TabMiddleClick { index }));
                    }
                    return;
                }
                if btn != wl::wl_pointer::BTN_LEFT {
                    return;
                }
                // Left button hit-testing (exact parity with X11).
                if geometry::on_grip(self.model.0, x, y) {
                    if self.layer_surface == 0 && self.xdg_toplevel != 0 && self.seat != 0 {
                        let _ = self.conn.send(
                            &Msg::new(self.xdg_toplevel, xdg_toplevel::MOVE)
                                .u32(self.seat)
                                .u32(serial)
                                .finish(),
                        );
                    } else {
                        let root = (
                            self.current_spot.0 + self.pointer_dev.0 as i32,
                            self.current_spot.1 + self.pointer_dev.1 as i32,
                        );
                        self.move_drag = Some(MoveDrag::start(root, self.current_spot));
                    }
                    self.field_click = None;
                    self.tab_click = None;
                    return;
                }
                if self.renderer.settings_filter_at(x, y, &self.view) {
                    events.push(Event::Mouse(Mouse::SettingsFilter));
                    return;
                }
                if let Some(index) = self.renderer.settings_tab_at(x, y, &self.view) {
                    events.push(Event::Mouse(Mouse::SettingsTab { index }));
                    return;
                }
                if self.renderer.hover_settings_at(x, y) {
                    events.push(Event::Mouse(Mouse::QuickSettings));
                    return;
                }
                if self.renderer.hover_mode_at(x, y) {
                    events.push(Event::Mouse(Mouse::QuickMode));
                    return;
                }
                if self.renderer.backdrop_banner_at(x, y) {
                    events.push(Event::Mouse(Mouse::BackdropBanner));
                    return;
                }
                if self.renderer.calc_plot_copy_at(x, y) {
                    self.plot_div_click = None;
                    let svg = decode::shift_of(mods);
                    events.push(Event::Mouse(Mouse::CasPlotCopy { svg }));
                    return;
                }
                if self.renderer.calc_plot_expand_at(x, y) {
                    self.plot_div_click = None;
                    events.push(Event::Mouse(Mouse::CasPlotExpandToggle));
                    return;
                }
                if self.renderer.calc_load_at(x, y) {
                    self.plot_div_click = None;
                    events.push(Event::Mouse(Mouse::CasLoad));
                    return;
                }
                if self.renderer.calc_save_at(x, y) {
                    self.plot_div_click = None;
                    events.push(Event::Mouse(Mouse::CasSave));
                    return;
                }
                if let Some((rx, ry, rw, rh)) = self.renderer.calc_plot_canvas_rect()
                    && x >= rx
                    && x < rx + rw
                    && y >= ry
                    && y < ry + rh
                {
                    let is_dbl = self.plot_click.is_some_and(|(bt, bx, by)| {
                        t.wrapping_sub(bt) <= DOUBLE_CLICK_MS
                            && (x - bx).abs() <= DOUBLE_CLICK_SLACK
                            && (y - by).abs() <= DOUBLE_CLICK_SLACK
                    });
                    self.plot_div_click = None;
                    if is_dbl {
                        self.plot_click = None;
                        self.dragging_calc_plot_pan = None;
                        events.push(Event::Mouse(Mouse::CasPlotReset));
                    } else {
                        self.plot_click = Some((t, x, y));
                        self.dragging_calc_plot_pan = Some((x, y));
                        events.push(Event::Mouse(Mouse::CasPlotFocus));
                    }
                    return;
                }
                if self.renderer.calc_plot_divider_at(x, y)
                    && let Some(start_h) = self.renderer.calc_plot_current_height()
                {
                    let is_dbl = self.plot_div_click.is_some_and(|(bt, bx, by)| {
                        t.wrapping_sub(bt) <= DOUBLE_CLICK_MS
                            && (x - bx).abs() <= DOUBLE_CLICK_SLACK
                            && (y - by).abs() <= DOUBLE_CLICK_SLACK
                    });
                    if is_dbl {
                        self.plot_div_click = None;
                        self.dragging_calc_plot = None;
                        events.push(Event::Mouse(Mouse::CasPlotExpandToggle));
                    } else {
                        self.plot_div_click = Some((t, x, y));
                        self.dragging_calc_plot = Some((y, start_h));
                    }
                    return;
                }
                self.plot_div_click = None;
                if let Some(top) = self.renderer.calc_scroll_top_at(x, y, true) {
                    self.dragging_calc_scroll = true;
                    events.push(Event::Mouse(Mouse::CalcScroll { top }));
                    return;
                }
                if let Some(pane) = self.view.calc_pane.as_ref()
                    && let Some(index) = self.renderer.calc_index_at(x, y, pane.results_box.text())
                {
                    let extend = decode::shift_of(mods);
                    let mouse = match field_press_count(&mut self.calc_click, t, x, y, extend) {
                        2 => Mouse::CalcResultDoubleClick { index },
                        3 => Mouse::CalcResultTripleClick,
                        _ => {
                            self.dragging_calc = true;
                            Mouse::CalcResult { index, extend }
                        }
                    };
                    events.push(Event::Mouse(mouse));
                    return;
                }
                let star = self.renderer.star_at(x, y, &self.view);
                let new_tab = self.renderer.new_tab_at(x, y, &self.view)
                    || self.renderer.hover_new_tab_at(x, y);
                let tab = self.renderer.tab_at(x, y, &self.view);
                let field = self
                    .renderer
                    .index_at(x, y, &self.view.query)
                    .map(|idx| (idx, decode::shift_of(mods)));
                let grab = decode::ctrl_of(mods) && decode::alt_of(mods);
                let edge = self.renderer.resize_edge_at(x);
                match press_event(star, new_tab, tab, field, grab, edge) {
                    Press::Mouse(Mouse::Field { index, extend }) => {
                        let mouse = match field_press_count(&mut self.field_click, t, x, y, extend)
                        {
                            2 => Mouse::FieldDoubleClick { index },
                            3 => Mouse::FieldTripleClick,
                            _ => {
                                self.dragging = true;
                                Mouse::Field { index, extend }
                            }
                        };
                        events.push(Event::Mouse(mouse));
                    }
                    Press::Mouse(Mouse::Tab { index }) => {
                        let is_dbl = self.tab_click.is_some_and(|(prev, pt)| {
                            prev == index && t.wrapping_sub(pt) <= DOUBLE_CLICK_MS
                        });
                        if is_dbl {
                            self.tab_click = None;
                            events.push(Event::Mouse(Mouse::TabDoubleClick { index }));
                        } else {
                            self.tab_click = Some((index, t));
                            events.push(Event::Mouse(Mouse::Tab { index }));
                        }
                    }
                    Press::Mouse(other) => events.push(Event::Mouse(other)),
                    Press::DragTab(index) => self.tab_drag.start(index),
                    Press::Resize(edge) => {
                        let root_dev_x = self.current_spot.0 + self.pointer_dev.0 as i32;
                        let start_w = if self.view.width > 0 {
                            self.view.width
                        } else {
                            self.fitted.0
                        };
                        let right_dev = self.current_spot.0 + self.logical_size().0 as i32;
                        self.edge_drag_right_dev = right_dev;
                        self.edge_drag.start(edge, root_dev_x, start_w, right_dev);
                        self.resize_edge = Some(edge);
                    }
                    Press::Click => {
                        let is_dbl = self.last_press.is_some_and(|(pt, px, py)| {
                            t.wrapping_sub(pt) <= DOUBLE_CLICK_MS
                                && (x - px).abs() <= DOUBLE_CLICK_SLACK
                                && (y - py).abs() <= DOUBLE_CLICK_SLACK
                        });
                        self.last_press = if is_dbl { None } else { Some((t, x, y)) };
                        let mouse = if is_dbl {
                            self.request_activation_token();
                            Mouse::DoubleClick {
                                x: x.max(0) as u32,
                                y: y.max(0) as u32,
                            }
                        } else {
                            Mouse::Click {
                                x: x.max(0) as u32,
                                y: y.max(0) as u32,
                            }
                        };
                        events.push(Event::Mouse(mouse));
                    }
                }
            }
            wl::wl_pointer::EV_AXIS => {
                let (Some(_time), Some(axis), Some(val)) = (r.u32(), r.u32(), r.fixed()) else {
                    return;
                };
                if axis == wl::wl_pointer::AXIS_VERTICAL {
                    self.axis_accum += val;
                    if self.seat_ver < 5 && self.axis_accum.abs() >= 10.0 {
                        let notches = -(self.axis_accum / 15.0) as i32;
                        let notches = if notches == 0 {
                            if self.axis_accum > 0.0 { -1 } else { 1 }
                        } else {
                            notches
                        };
                        self.axis_accum = 0.0;
                        self.emit_wheel(notches, events);
                    }
                }
            }
            wl::wl_pointer::EV_AXIS_DISCRETE => {
                let (Some(axis), Some(discrete)) = (r.u32(), r.i32()) else {
                    return;
                };
                if axis == wl::wl_pointer::AXIS_VERTICAL
                    && !self.axis_v120_seen
                    && let Some(notches) = notches_from_discrete(discrete)
                {
                    self.axis_discrete_seen = true;
                    self.emit_wheel(notches, events);
                }
            }
            wl::wl_pointer::EV_AXIS_VALUE120 => {
                let (Some(axis), Some(v120)) = (r.u32(), r.i32()) else {
                    return;
                };
                if axis == wl::wl_pointer::AXIS_VERTICAL
                    && let Some(notches) = notches_from_v120(v120)
                {
                    self.axis_v120_seen = true;
                    self.emit_wheel(notches, events);
                }
            }
            wl::wl_pointer::EV_FRAME => {
                if !self.axis_v120_seen && !self.axis_discrete_seen && self.axis_accum.abs() >= 10.0
                {
                    let notches = -(self.axis_accum / 15.0) as i32;
                    let notches = if notches == 0 {
                        if self.axis_accum > 0.0 { -1 } else { 1 }
                    } else {
                        notches
                    };
                    self.axis_accum = 0.0;
                    self.emit_wheel(notches, events);
                }
                self.axis_v120_seen = false;
                self.axis_discrete_seen = false;
            }
            _ => {}
        }
    }

    fn emit_wheel(&mut self, notches: i32, events: &mut Vec<Event>) {
        let mods = self.xkb.as_ref().map_or(0, Xkb::current_mask);
        if decode::ctrl_of(mods) && !decode::alt_of(mods) {
            events.push(Event::Mouse(Mouse::ZoomWheel(notches)));
            return;
        }
        let (x, y) = self.pointer_model_xy();
        if let Some((rx, ry, rw, rh)) = self.renderer.calc_plot_canvas_rect()
            && x >= rx
            && x < rx + rw
            && y >= ry
            && y < ry + rh
            && rw > 0
            && rh > 0
        {
            let fx_pm = (((x - rx) as u32 * 1000) / rw as u32).min(1000) as u16;
            let fy_pm = (((y - ry) as u32 * 1000) / rh as u32).min(1000) as u16;
            events.push(Event::Mouse(Mouse::CasPlotZoom {
                notches,
                fx_pm,
                fy_pm,
            }));
            return;
        }
        events.push(Event::Mouse(Mouse::Wheel(-notches)));
    }

    fn handle_data_device(&mut self, op: u16, payload: &[u8], events: &mut Vec<Event>) {
        let mut r = Reader::new(payload);
        match op {
            wl::wl_data_device::EV_DATA_OFFER => {
                if let Some(id) = r.u32() {
                    if let Some(old) = self.pending_offer.take() {
                        let _ = self
                            .conn
                            .send(&Msg::new(old.id, wl::wl_data_offer::DESTROY).finish());
                    }
                    self.pending_offer = Some(DataOffer {
                        id,
                        has_uri_list: false,
                        text_mime: None,
                    });
                }
            }
            wl::wl_data_device::EV_ENTER => {
                let Some(serial) = r.u32() else { return };
                let _surf = r.u32();
                let _x = r.fixed();
                let _y = r.fixed();
                let _offer = r.u32();
                self.dnd_serial = serial;
                if let Some(old) = self.dnd_offer.take() {
                    let _ = self
                        .conn
                        .send(&Msg::new(old.id, wl::wl_data_offer::DESTROY).finish());
                }
                if let Some(offer) = self.pending_offer.take() {
                    if offer.has_uri_list {
                        let _ = self.conn.send(
                            &Msg::new(offer.id, wl::wl_data_offer::ACCEPT)
                                .u32(serial)
                                .str("text/uri-list")
                                .finish(),
                        );
                        if self.data_dev_mgr_ver >= 3 {
                            let _ = self.conn.send(
                                &Msg::new(offer.id, wl::wl_data_offer::SET_ACTIONS)
                                    .u32(wl::wl_data_offer::DND_ACTION_COPY)
                                    .u32(wl::wl_data_offer::DND_ACTION_COPY)
                                    .finish(),
                            );
                        }
                    }
                    self.dnd_offer = Some(offer);
                }
            }
            wl::wl_data_device::EV_LEAVE => {
                if let Some(offer) = self.dnd_offer.take() {
                    let _ = self
                        .conn
                        .send(&Msg::new(offer.id, wl::wl_data_offer::DESTROY).finish());
                }
            }
            wl::wl_data_device::EV_DROP => {
                if let Some(offer) = self.dnd_offer.take() {
                    if offer.has_uri_list {
                        if let Some(bytes) =
                            self.receive_offer(offer.id, "text/uri-list", 256 * 1024, 300)
                        {
                            let text = String::from_utf8_lossy(&bytes);
                            let paths = crate::window::decode_file_uris(&text);
                            if paths.len() == 1 {
                                events.push(Event::DropPath(paths.into_iter().next().unwrap()));
                            } else if paths.len() > 1 {
                                events.push(Event::DropPaths(paths));
                            }
                        }
                        if self.data_dev_mgr_ver >= 3 {
                            let _ = self
                                .conn
                                .send(&Msg::new(offer.id, wl::wl_data_offer::FINISH).finish());
                        }
                    }
                    let _ = self
                        .conn
                        .send(&Msg::new(offer.id, wl::wl_data_offer::DESTROY).finish());
                }
            }
            wl::wl_data_device::EV_SELECTION => {
                let id = r.u32().unwrap_or(0);
                if let Some(old) = self.sel_offer.take() {
                    let _ = self
                        .conn
                        .send(&Msg::new(old.id, wl::wl_data_offer::DESTROY).finish());
                }
                if id == 0 {
                    return;
                }
                match self.pending_offer.take() {
                    Some(p) if p.id == id => self.sel_offer = Some(p),
                    other => {
                        if let Some(p) = other {
                            let _ = self
                                .conn
                                .send(&Msg::new(p.id, wl::wl_data_offer::DESTROY).finish());
                        }
                        self.sel_offer = Some(DataOffer {
                            id,
                            has_uri_list: false,
                            text_mime: None,
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

impl Drop for WlWindow {
    fn drop(&mut self) {
        self.tray = None;
        self.destroy_surface();
        for out in &self.outputs {
            if out.xdg_output_id != 0 {
                let _ = self
                    .conn
                    .send(&Msg::new(out.xdg_output_id, zxdg_output_v1::DESTROY).finish());
            }
        }
        let _ = self.xdg_output_mgr;
        if self.data_source != 0 {
            let _ = self
                .conn
                .send(&Msg::new(self.data_source, wl::wl_data_source::DESTROY).finish());
        }
        if let Some(offer) = self.sel_offer.take() {
            let _ = self
                .conn
                .send(&Msg::new(offer.id, wl::wl_data_offer::DESTROY).finish());
        }
        if let Some(offer) = self.pending_offer.take() {
            let _ = self
                .conn
                .send(&Msg::new(offer.id, wl::wl_data_offer::DESTROY).finish());
        }
        if let Some(offer) = self.dnd_offer.take() {
            let _ = self
                .conn
                .send(&Msg::new(offer.id, wl::wl_data_offer::DESTROY).finish());
        }
        if self.cursor_shape_dev != 0 {
            let _ = self.conn.send(
                &Msg::new(self.cursor_shape_dev, wp_cursor_shape_device_v1::DESTROY).finish(),
            );
        }
        if self.pointer != 0 && self.seat_ver >= 3 {
            let _ = self
                .conn
                .send(&Msg::new(self.pointer, wl::wl_pointer::RELEASE).finish());
        }
        if self.keyboard != 0 && self.seat_ver >= 3 {
            let _ = self
                .conn
                .send(&Msg::new(self.keyboard, wl::wl_keyboard::RELEASE).finish());
        }
        if self.wake_read >= 0 {
            unsafe { x::close(self.wake_read) };
        }
        if self.wake_write >= 0 {
            unsafe { x::close(self.wake_write) };
        }
        runtime::clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_size_ignores_mode_scale_order_and_prefers_xdg_logical_size() {
        let mode_only = OutputInfo {
            id: 1,
            pixel_w: 3840,
            pixel_h: 2160,
            scale: 2,
            ..OutputInfo::default()
        };
        assert_eq!(mode_only.resolved_logical_size(), (1920, 1080));

        let with_xdg = OutputInfo {
            logical_w: 2560,
            logical_h: 1440,
            ..mode_only
        };
        assert_eq!(with_xdg.resolved_logical_size(), (2560, 1440));

        let empty = OutputInfo::default();
        assert_eq!(empty.resolved_logical_size(), (1920, 1080));
    }

    #[test]
    fn edge_drag_width_tracks_signed_delta_and_clamps() {
        assert_eq!(edge_drag_width(ResizeEdge::Right, 680, 120, 1920), 800);
        assert_eq!(edge_drag_width(ResizeEdge::Right, 680, -100, 1920), 580);
        assert_eq!(edge_drag_width(ResizeEdge::Left, 680, -120, 1920), 800);
        assert_eq!(edge_drag_width(ResizeEdge::Left, 680, 100, 1920), 580);
        assert_eq!(edge_drag_width(ResizeEdge::Right, 680, -1000, 1920), 320);
        assert_eq!(edge_drag_width(ResizeEdge::Right, 680, 5000, 1280), 1280);
        assert_eq!(signed_model_delta(-150, 150), -100);
        assert_eq!(signed_model_delta(120, 100), 120);
    }

    #[test]
    fn clipboard_fallback_triggers_when_serial_or_device_missing() {
        assert!(needs_clipboard_fallback(10, 11, 0));
        assert!(needs_clipboard_fallback(0, 11, 42));
        assert!(needs_clipboard_fallback(10, 0, 42));
        assert!(!needs_clipboard_fallback(10, 11, 42));
    }

    #[test]
    fn key_repeat_skips_action_and_dismiss_keys() {
        assert!(is_repeatable_key(Key::Char('a')));
        assert!(is_repeatable_key(Key::Backspace));
        assert!(is_repeatable_key(Key::Delete));
        assert!(is_repeatable_key(Key::Down));
        assert!(is_repeatable_key(Key::CtrlLeft));
        assert!(is_repeatable_key(Key::CtrlBackspace));

        assert!(!is_repeatable_key(Key::Enter));
        assert!(!is_repeatable_key(Key::Esc));
        assert!(!is_repeatable_key(Key::Tab));
        assert!(!is_repeatable_key(Key::CtrlC));
        assert!(!is_repeatable_key(Key::CtrlV));
        assert!(!is_repeatable_key(Key::CtrlS));
        assert!(!is_repeatable_key(Key::F5));
    }

    #[test]
    fn text_mime_prefers_utf8_over_plain_and_ignores_binary() {
        let mut mime = None;
        mime = best_text_mime(mime, "image/png");
        assert_eq!(mime, None);
        mime = best_text_mime(mime, "text/plain");
        assert_eq!(mime, Some("text/plain"));
        mime = best_text_mime(mime, "UTF8_STRING");
        assert_eq!(mime, Some("UTF8_STRING"));
        mime = best_text_mime(mime, "text/plain;charset=utf-8");
        assert_eq!(mime, Some("text/plain;charset=utf-8"));
        mime = best_text_mime(mime, "text/plain");
        assert_eq!(mime, Some("text/plain;charset=utf-8"));
    }

    #[test]
    fn buffer_picker_skips_busy_and_mismatched_buffers() {
        let states = [(true, 680, 56), (false, 800, 56), (false, 680, 56)];
        assert_eq!(pick_free_buffer(&states, 680, 56), Some(2));
        assert_eq!(pick_free_buffer(&states[..2], 680, 56), None);
    }

    #[test]
    fn wheel_notches_convert_v120_and_discrete_deltas() {
        assert_eq!(notches_from_v120(0), None);
        assert_eq!(notches_from_v120(120), Some(-1));
        assert_eq!(notches_from_v120(-240), Some(2));
        assert_eq!(notches_from_v120(30), Some(-1));
        assert_eq!(notches_from_v120(-30), Some(1));
        assert_eq!(notches_from_v120(5000), Some(-10));

        assert_eq!(notches_from_discrete(0), None);
        assert_eq!(notches_from_discrete(1), Some(-1));
        assert_eq!(notches_from_discrete(-3), Some(3));
        assert_eq!(notches_from_discrete(99), Some(-10));
    }
}
