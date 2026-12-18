// SPDX-License-Identifier: Apache-2.0

//! The window: a plain X11 override-redirect popup drawn into an
//! off-screen pixmap, with no toolkit and no window manager of its own.
//!
//! The **driver is shared with Windows**. `bins/rgxy/src/gui.rs` reaches
//! the platform through a module alias, so this module exports the very
//! same `Window`, `Event`, `View`, `Control`, `Compositor`, `Awareness` and
//! `Key` that `rgy-launcher-windows` does. A Linux port that invented a
//! second vocabulary would need a second driver.
//!
//! The event loop is a single [`poll`] over **three** file descriptors:
//! the X connection (`XConnectionNumber`), the read end of a self-pipe
//! (`runtime::wake_read_fd`) that another thread wakes with one byte, and
//! the single-instance listening socket (`sole::listen_fd`). A 120 ms
//! timeout *is* the clock while the window is up; there is no OS timer to
//! arm. Xlib buffers events, so `XPending`/`XNextEvent` are drained after
//! every poll, even on a tick.
//!
//! Everything Xlib touches is declared once in [`crate::x`]; the rest is
//! `no_std` + `alloc`. The only `unsafe` here is the FFI itself.
//!
//! [`poll`]: crate::x::poll

// The dispatch keeps the event's type, its window and its payload as
// three separate gates, in that order: a collapsed `if` would read as
// one condition where the reader needs to see the order the loop takes.
// The same shape is used by the two wake checks in `pump`.
#![allow(clippy::collapsible_if)]
// Every FFI call spells Xlib's own `c_int` / `c_uint` / `c_ulong` alias at
// the boundary. On LP64 Linux those aliases resolve to the same primitive
// width as the plain integers being cast, so a few casts are intentionally
// redundant; spelling the platform's type at the call is the house style in
// `x.rs`'s wrappers, and clearer than trimming them to the lint.
#![allow(clippy::unnecessary_cast)]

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

/// The clock's period, in milliseconds, while the window is visible.
const TICK_MS: i32 = 120;

/// The `poll` timeout while the latency bars are easing: one frame of the
/// animation, at about sixty a second.
const ANIMATION_MS: i32 = 16;

/// How far apart two presses of the left button may be and be one
/// double click, in the server's milliseconds.
///
/// X has no double click of its own: the server reports every press, and
/// the client decides when two of them are one gesture. X's resource for
/// it (`multiClickTime`) is 200 by default and Windows answers 500; the
/// launcher takes the middle and does not read the resource — a number
/// it would have to read through a call the seam does not make, for a
/// gesture a tenth of a second either way does not change.
const DOUBLE_CLICK_MS: c_ulong = 400;

/// How far the pointer may move between the two presses of a double
/// click, in pixels.
const DOUBLE_CLICK_SLACK: i32 = 4;

/// The middle mouse button (close tab on strip).
const BUTTON2: u32 = 2;

/// The right button.
///
/// `crate::keys` names the left one and the two wheel buttons; the right
/// one is the field's own context menu and nothing else, so its number
/// lives here with the rule that reads it.
const BUTTON3: u32 = 3;

/// Where the window sits by default, in thousandths of the work area.
///
/// Centred across, a little under a fifth of the way down — the same
/// upper-third seat the Windows launcher opens on.
const DEFAULT_ANCHOR: (u32, u32) = (500, 180);

/// The I-beam, out of the font Xlib carries: `XC_xterm` is 152.
const TEXT_CURSOR: c_uint = 152;

/// The horizontal double arrow, out of the same font:
/// `XC_sb_h_double_arrow` is 108.
const RESIZE_CURSOR: c_uint = 108;

/// The launcher's window on X11.
///
/// The handles are the machine's: an X `Display`, the popup `Window`, a
/// `GC`, and the off-screen `Pixmap` the frame is drawn into before one
/// `XCopyArea` puts it on the window. The `model` is the size the driver
/// asked for; `width`/`height` are the device pixels actually used (clipped
/// to the work area by [`geometry::spot_on`]). Everything the driver draws
/// lives in `view`.
pub struct Window {
    /// The X connection, opened by [`Window::new`] and owned by this thread.
    display: *mut c_void,
    /// The launcher's own override-redirect popup.
    win: u64,
    /// The root window, parent of the popup and of the off-screen pixmap.
    /// The default screen number, for `XDisplayWidth`/`XDisplayHeight`.
    screen: c_int,
    /// The graphics context used for every drawing call.
    gc: *mut c_void,
    /// The frame's pixels, computed in client memory by [`crate::render`].
    renderer: crate::render::Renderer,
    /// The `XImage` the finished frame is handed to the server in.
    image: *mut c_void,
    /// The `malloc` buffer behind `image`: Xlib's own allocator, because an
    /// image's buffer is the library's to free.
    buffer: *mut u32,
    /// The buffer's stride, in pixels.
    image_w: u32,
    /// The buffer's height, in pixels.
    image_h: u32,
    /// The window's width in device pixels.
    width: i32,
    /// The window's height in device pixels.
    height: i32,
    /// The size the driver last asked for, `(width, height)`, in the
    /// model's own units.
    ///
    /// The model speaks in the units of a 96-DPI screen and the window is
    /// in device pixels: the scale is what tells the two apart, and the
    /// model's size is kept so that the window can be sized again when the
    /// scale changes.
    model: (i32, i32),
    /// The size the picture is laid out in, in the model's own units: the
    /// size the driver asked for, clipped to the work area.
    ///
    /// The picture is laid out in the model's units and the surface is in
    /// device pixels, and this is the model's size of the picture that is
    /// on the glass.
    fitted: (u32, u32),
    /// How big the picture is drawn, in the user's own scale.
    ///
    /// A hundred is the picture as the screen draws it. The zoom is the
    /// user's: X11 has no scale of its own, and the user says how big the
    /// picture is on this window.
    zoom: rgy_launcher::Zoom,
    /// The scale the picture is drawn at, in per cent.
    ///
    /// The screen's own scale times the user's zoom: both say how big a
    /// model unit is on the glass, and the window multiplies them once.
    scale: u32,
    /// Where the window sits, in thousandths of the work area.
    anchor: (u32, u32),
    /// The language the window's own words are read in.
    lang: Lang,
    /// Whether to sample desktop backdrop pixels before showing the window.
    backdrop_sampling: bool,
    /// The frame the driver wants on the screen.
    view: View,
    /// The colours the panel wears (kept in step with `view.theme`).
    colours: Theme,
    /// How opaque the panel is (kept in step with `view.alpha`).
    alpha: u32,
    /// Whether the window is mapped.
    visible: bool,
    /// The tray icon, when the notification area gave us one.
    tray: Option<crate::tray::Tray>,
    /// Why the tray icon is missing, when it is.
    tray_error: Option<String>,
    /// The read end of the self-pipe the loop polls.
    wake_read: c_int,
    /// The write end other threads write a byte to.
    wake_write: c_int,
    /// Whether the poll timeout should act as a ticking clock. Kept equal
    /// to `visible`; read by [`Window::pump`].
    clock_running: bool,
    /// `WM_PROTOCOLS`, for the standard close message.
    wm_protocols: u64,
    /// `WM_DELETE_WINDOW`, a request to close.
    wm_delete: u64,
    /// `_RGY_SHOW`, a second launcher asking this one to show itself.
    rgy_show: u64,
    /// `_RGY_WAKE`, a private wake message (the pipe's other route).
    rgy_wake: u64,
    /// Xdnd atoms for inbound file/folder drag-and-drop.
    xdnd_position: u64,
    xdnd_status: u64,
    xdnd_drop: u64,
    xdnd_finished: u64,
    xdnd_selection: u64,
    xdnd_action_copy: u64,
    text_uri_list: u64,
    xdnd_drop_prop: u64,
    xdnd_source: u64,
    /// The last press of the left button: when, and where.
    ///
    /// X reports every press on its own, and the second one inside
    /// [`DOUBLE_CLICK_MS`] of the first, at the same place, is a double
    /// click ([`mouse_event`]).
    last_press: Option<(c_ulong, i32, i32)>,
    /// Last left-button press in the field (`time`, `x`, `y`, `count`) for double/triple clicks.
    field_click: Option<(c_ulong, i32, i32, u8)>,
    /// Last left-button press on a tab (`index`, `time`) for double-click editing.
    tab_click: Option<(usize, c_ulong)>,
    /// The text cursor, made once and kept: Xlib's own I-beam, shown
    /// while the pointer is over the field.
    cursor: Option<c_ulong>,
    /// The horizontal-resize cursor, made once and kept: the horizontal
    /// double arrow Xlib carries in its font, shown over a vertical edge
    /// with `Ctrl+Alt` down and for as long as an edge drag runs.
    resize_cursor: Option<c_ulong>,
    /// Which cursor the window defines at the moment, when it defines one.
    ///
    /// The window is asked for a cursor on every motion, and this is what
    /// keeps a motion inside one band from asking the server again.
    worn: Option<Pointer>,
    /// The window's own left and top edge, in the root's coordinates and in
    /// device pixels.
    ///
    /// An override-redirect window is placed by this module and by nothing
    /// else — no window manager moves it — so remembering what was asked of
    /// the server is reading the window's place and not guessing it. It is
    /// what turns the pointer's client x into a root x, which a drag of the
    /// **left** edge needs: that drag moves the window, so a client
    /// coordinate alone would answer a movement the pointer never made.
    origin: (i32, i32),
    /// Whether a press in the field is being dragged.
    ///
    /// The pointer is not captured on this backend — X11 keeps
    /// sending the motion while the button is held — so this is the
    /// whole of the state a drag needs.
    dragging: bool,
    /// The tab drag in progress, when there is one.
    tab_drag: TabDrag,
    /// The drag of a vertical edge in progress, when there is one.
    edge_drag: EdgeDrag,
    /// Last `(edge, time_ms)` click on a resize edge with `Ctrl+Alt` for double-click reset.
    edge_click: Option<(ResizeEdge, u64)>,
    /// Monotonic ms deadline during which `FocusOut` from clicking/double-clicking
    /// the tray icon will NOT hide the bar.
    tray_show_until_ms: u64,
    /// Pointer hover position in model units for subtle row/tab/setting hover highlights.
    hover_point: Option<(i32, i32)>,
    /// Currently hovered (with `Ctrl+Alt`) or actively dragged resize edge.
    resize_edge: Option<ResizeEdge>,
}

impl Window {
    /// Open the display and build the (still hidden) window.
    ///
    /// `XOpenDisplay(null)` reads `DISPLAY`; a null answer is an error.
    /// `XInitThreads` is called (its result ignored) and the default screen,
    /// root, and screen size are read. A non-blocking, close-on-exec
    /// self-pipe is made with `pipe2`. The window is an `InputOutput`
    /// override-redirect popup at `CopyFromParent` depth with a null visual,
    /// a black background pixel and a key/button/expose/structure event
    /// mask. Its `_NET_WM_WINDOW_TYPE` is a utility and its
    /// `_NET_WM_STATE` is above and skip-taskbar, both set as format-32
    /// `XA_ATOM` properties. `XStoreName` carries a NUL-terminated copy of
    /// `title`. A GC and an off-screen pixmap are made, the machine state
    /// is installed in [`runtime`], and the tray is built — a missing tray
    /// is *not* fatal, its reason is kept in `tray_error`.
    ///
    /// The window is **not** mapped here: the compositor answer on X11 is
    /// always `Accepted` (a window always gets its drawable), and the first
    /// frame is drawn by the driver through `set_view`/`resize`/`show`.
    pub fn new(title: &str) -> Result<Window, String> {
        // `XInitThreads` has to be the FIRST Xlib call, before the display
        // is opened. The launcher never calls Xlib from another thread —
        // the worker wakes the loop through a pipe — but the library still
        // wants its threading set up before it builds the connection.
        unsafe {
            let _ = xlib::XInitThreads();
        }
        // SAFETY: every Xlib call below is made on the display opened here,
        // on this thread, before any worker starts.
        let display = unsafe { xlib::XOpenDisplay(core::ptr::null()) };
        if display.is_null() {
            return Err(String::from("the X display could not be opened"));
        }
        let screen = unsafe { xlib::XDefaultScreen(display) };
        let root = unsafe { xlib::XDefaultRootWindow(display) } as u64;
        let screen_w = unsafe { xlib::XDisplayWidth(display, screen) };
        let screen_h = unsafe { xlib::XDisplayHeight(display, screen) };

        // A byte in this pipe is a Wake. O_NONBLOCK keeps a worker from
        // stalling on a full pipe and O_CLOEXEC closes both ends on exec.
        // `pipe2` takes `O_*` flags on both kernels; `SOCK_CLOEXEC` is for
        // `socket()`/`accept4()` instead and has a DIFFERENT value on
        // FreeBSD, so the socket flag must not be used here.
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

        // The event mask is a `long`; the masks in `crate::keys` are plain
        // i64 integers, so they combine without a single cast.
        let mut attrs: xlib::XSetWindowAttributes = unsafe { core::mem::zeroed() };
        attrs.override_redirect = 1;
        attrs.background_pixel = 0;
        // The focus is watched too: the window takes the keyboard when it
        // is shown, and the user going somewhere else is how it knows to
        // get out of the way.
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

        // The window manager hints: a utility window, kept above the rest
        // and out of the taskbar. Both are format-32 atom lists.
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

        // XStoreName wants a NUL-terminated byte string, so the title is
        // copied into one rather than passed borrowed.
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

        // The frame's image: a buffer from Xlib's own allocator (an image's
        // buffer is the library's to free) and the XImage that carries it.
        // It is allocated once and grown only when a frame outgrows it.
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

        // The one launcher's machine state, shared with workers through
        // atomics. The single-instance socket is deliberately NOT stored
        // here — `pump` asks `sole::listen_fd()` directly.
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

        // The panel's opacity is a compositor property, and the default view
        // is already the one the window opens with.
        apply_opacity(display, win, view.alpha);
        unsafe {
            xlib::XFlush(display);
        }
        Ok(Window {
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
            worn: None,
            origin: (0, 0),
            dragging: false,
            tab_drag: TabDrag::default(),
            edge_drag: EdgeDrag::default(),
            edge_click: None,
            tray_show_until_ms: 0,
            hover_point: None,
            resize_edge: None,
        })
    }

    /// Read the window's own words in `lang`, and tell the tray icon too.
    ///
    /// The empty field's placeholder and the icon's tip are the two words
    /// the window speaks itself; the host owns the rows and the query.
    pub fn with_lang(mut self, lang: Lang) -> Window {
        self.lang = lang;
        let text = Text::for_lang(lang);
        self.view.placeholder = text.placeholder.to_string();
        if let Some(tray) = self.tray.as_mut() {
            tray.set_tip(text.tray_tip);
        }
        self
    }

    /// Paint in another theme.
    ///
    /// The theme is the whole palette at once and the alpha goes with it.
    /// The panel is repainted at once if the window is already up, so a
    /// theme the user chose is on the screen the moment the arrow leaves
    /// the key. (The view itself is the authority on colours — the next
    /// `set_view` carries them — so these two fields are kept in step.)
    pub fn set_colours(&mut self, theme: Theme, alpha: u32) {
        // Wearing the same theme again costs nothing: the comparison is a
        // few words and the repaint it would cause is not. This is also
        // where the stored colours are read, kept in step with the view.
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

    /// Move the window to another place on its work area.
    ///
    /// The numbers are permille; `geometry::clamp_anchor` keeps an anchor
    /// the screen cannot honour from pushing the window off it, and the
    /// window is re-placed at once.
    pub fn set_anchor(&mut self, x: u32, y: u32) {
        self.anchor = geometry::clamp_anchor(x, y);
        self.place();
    }

    /// The window's token, for the hotkey's guards.
    ///
    /// X11 has no `HWND`: this is the numeric window id cast to a pointer,
    /// a real, non-null token whose *value* the hotkey guards ignore.
    pub fn hwnd(&self) -> *mut c_void {
        self.win as usize as *mut c_void
    }

    /// What the compositor said about the window's own picture.
    ///
    /// X11 always gives a window its drawable, so the answer is always
    /// `Accepted`; the variants exist so the Windows driver's question has
    /// one answer on both hosts.
    pub fn compositor(&self) -> Compositor {
        Compositor::Accepted
    }

    /// What the process knows about the screen's scale.
    ///
    /// X11 reports pixels, not a scale, and the launcher draws one unit
    /// per pixel — the `PerMonitor` answer that says nothing is stretched.
    pub fn awareness(&self) -> Awareness {
        Awareness::PerMonitor
    }

    /// Why the notification area has no icon, when it has none.
    ///
    /// The launcher works without the icon (the hotkey does not go through
    /// it), so the reason is not shown to the user — it is the answer to a
    /// reader's "why is there no icon?".
    pub fn tray_error(&self) -> Option<&str> {
        self.tray_error.as_deref()
    }

    /// How much room there is below the anchor, in the model's units.
    ///
    /// The host sizes the window from `rows_that_fit` of this number: on
    /// X11 the screen's device pixels are the model's units at a hundred,
    /// and the zoom divides the room — a bigger picture in the same screen
    /// has fewer rows in it.
    pub fn work_area_height(&self) -> u32 {
        let h = if self.display.is_null() {
            0
        } else {
            unsafe { xlib::XDisplayHeight(self.display, self.screen) }.max(0) as u32
        };
        geometry::rows_height(h, self.scale, self.anchor.1)
    }

    /// What the window draws.
    pub fn view(&self) -> &View {
        &self.view
    }

    /// Change what the window draws.
    ///
    /// The view carries its own theme and anchor: `install` wears them and
    /// re-places the window if the seat moved. A visible window is
    /// repainted at once (the driver calls this before the first `show`,
    /// when it is still hidden, so that costs nothing). The pump's
    /// `Control::Paint` path uses `install` directly so *it* owns the
    /// repaint decision and can skip a frame nobody can see.
    pub fn set_view(&mut self, view: View) {
        self.install(view);
        if self.visible {
            self.repaint();
        }
    }

    /// Store a frame without painting it.
    ///
    /// The placeholder is overwritten with the window's own language, and
    /// the theme, alpha and anchor are worn from the view. Painting is the
    /// caller's: `set_view` repaints, `apply` decides for itself.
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
        // The zoom is the user's half of the scale: a frame that arrives
        // with another zoom is worn before the picture is drawn at it, and
        // the window is sized again — a bigger picture in the same screen
        // has fewer rows in it.
        let zoom = view.zoom.clamped();
        if zoom != self.zoom {
            self.zoom = zoom;
            self.scale = scale_of(zoom, SCALE_PERCENT);
            self.renderer.set_scale(self.scale);
            // The window is sized again at the new scale. There is no size
            // to size it to on the very first frame — the driver asks for
            // one right after this — and a window of no size is one the
            // server refuses.
            let (width, height) = self.model;
            if width > 0 && height > 0 {
                self.resize_inner(width, height, false);
            }
        }
        self.backdrop_sampling = view.backdrop_sampling;
        self.view = view;
    }

    /// Resize the window to `(width, height)` and repaint it.
    ///
    /// The public setter, used by the driver before the first `show`. The
    /// numbers are the **model's own** — the units of a 96-DPI screen —
    /// and the window is in device pixels: the window multiplies them by
    /// its scale, and the picture is drawn at that size. The pump's
    /// `Control::Paint` calls `resize_inner(.., false)` instead so a
    /// frame that has not changed is not painted sixteen times a second.
    pub fn resize(&mut self, width: i32, height: i32) {
        self.resize_inner(width, height, true);
    }

    /// The geometry of a resize, with repainting left to the caller.
    fn resize_inner(&mut self, width: i32, height: i32, repaint: bool) {
        self.model = (width, height);
        // The device size: the model's own size at this window's scale.
        let (dw, dh) = self.device_size();
        let spot = geometry::spot_on(self.work_area(), dw, dh, self.anchor);
        // The clipped size, back in the model's units: the picture is laid
        // out in the model's units and the surface is in device pixels, and
        // the two are the same picture.
        let mw = model_pixels(spot.width.max(0) as u32, self.scale);
        let mh = model_pixels(spot.height.max(0) as u32, self.scale);
        // A window of no size is a window the server refuses: X has no
        // window of zero, and the request would be an error the client
        // does not survive.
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
        // The frame is computed at the window's size, which the renderer
        // learns on the next repaint.
        //
        // A drag of the **right** edge keeps the top-left, which is what a
        // resize alone already does. A drag of the **left** edge keeps the
        // right edge where the drag found it: the window is moved by as
        // much as it grew, so the edge the user is not holding stays put.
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

    /// The window's size in device pixels, at this window's scale.
    ///
    /// The model's size is in the units of a 96-DPI screen and the window
    /// is in device pixels, and the scale is what tells the two apart.
    fn device_size(&self) -> (i32, i32) {
        (
            device_pixels(self.model.0.max(0) as u32, self.scale) as i32,
            device_pixels(self.model.1.max(0) as u32, self.scale) as i32,
        )
    }

    /// The desktop's work area: the screen minus its panels.
    ///
    /// `_NET_WORKAREA` is what a desktop with a panel publishes, and asking
    /// on each placement (rather than caching) keeps a panel the user moved
    /// where it now is. A desktop that says nothing answers with the screen,
    /// which is what the launcher assumed before.
    fn work_area(&self) -> geometry::WorkArea {
        let (sw, sh) = self.screen_size();
        work_area_of_screen(
            work_area(self.display, self.root_window(), self.screen),
            sw,
            sh,
        )
    }

    /// The root window this display was opened on.
    fn root_window(&self) -> u64 {
        if self.display.is_null() {
            return 0;
        }
        // SAFETY: the display is live for the window's whole life.
        unsafe { xlib::XDefaultRootWindow(self.display) }
    }
    /// The screen's device size, in pixels.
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

    /// Put the window at its seat on the work area.
    fn place(&mut self) {
        let spot = geometry::spot_on(self.work_area(), self.width, self.height, self.anchor);
        // What the server is asked for is what the window's place now is:
        // `origin` is read back by a drag of the left edge, which needs the
        // pointer's root x and not its client x.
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

    /// Map the window, take the keyboard, start the clock, paint.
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

    /// Unmap the window and stop the clock. The process stays.
    pub fn hide(&mut self) {
        unsafe {
            xlib::XUnmapWindow(self.display, self.win);
        }
        self.visible = false;
        self.clock_running = false;
        // A press before the window went down is not half of a double
        // click when it comes back.
        self.last_press = None;
        self.field_click = None;
    }

    /// Whether the window is mapped.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Whether the window is up and has a real X id.
    pub fn is_on_the_screen(&self) -> bool {
        self.visible && self.win != 0
    }

    /// Compute the frame in client memory, then hand it to the server.
    ///
    /// The pixels are the tree's own (see [`crate::render`]); the server is
    /// asked for one thing, `XPutImage`, and that is the only server-side
    /// call a frame makes. A frame is never seen half-finished because the
    /// buffer is complete before it is sent.
    pub fn repaint(&mut self) {
        if self.display.is_null() || self.gc.is_null() || self.image.is_null() {
            return;
        }
        // The picture is laid out in the model's own units, and the
        // surface is that size at the window's scale: the two are the same
        // picture, and the window is as big as the picture.
        self.renderer.resize(self.fitted.0, self.fitted.1);
        self.renderer.set_overlay(
            self.hover_point,
            self.edge_drag.edge.or(self.resize_edge),
            self.edge_drag.is_active(),
        );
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
        // The surface is straight ARGB with no padding; the image is 24-bit
        // with a stride. One row at a time, because the two widths differ.
        let stride = self.image_w as usize;
        let surface = &self.renderer.surface;
        // SAFETY: the buffer holds `image_w * image_h` u32s, and `pw`/`ph`
        // are inside those bounds after the growth above.
        let out =
            unsafe { core::slice::from_raw_parts_mut(self.buffer, stride * self.image_h as usize) };
        for row in 0..ph as usize {
            let from = row * pw as usize;
            let to = row * stride;
            for col in 0..pw as usize {
                out[to + col] = crate::raster::premultiplied_to_x11(surface.pixels[from + col]);
            }
        }
        // SAFETY: the image, the window and the GC are the window's own live
        // handles, and the region is inside the image.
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

    /// Grow the frame buffer, and rebuild the image around it.
    ///
    /// `XDestroyImage` is a macro in Xlib and not a symbol, so the image is
    /// given back with `XFree` when it has to change size at all — and it
    /// changes size only when a frame outgrows the buffer, which is a resize
    /// and not a keystroke.
    fn grow_image(&mut self, width: u32, height: u32) {
        if self.display.is_null() {
            return;
        }
        let w = width.max(self.image_w).max(64);
        let h = height.max(self.image_h).max(64);
        // SAFETY: the handles are this window's, and the old buffer goes
        // back to the allocator that made it.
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

    /// Start the clock.
    ///
    /// On X11 there is **no timer to arm**: the clock is the `poll` timeout
    /// in `pump`, which ticks for as long as the window is visible. This
    /// entry point exists for parity with the Windows twin; `show`/`hide`
    /// move the `clock_running` marker, and `pump` reads it.
    pub fn start_clock(&self) {
        // Intentionally empty: the poll timeout is the clock.
    }

    /// Stop the clock. See [`Window::start_clock`].
    pub fn stop_clock(&self) {
        // Intentionally empty: the timeout stops with the visibility.
    }

    /// Ask for a toggle from another thread.
    ///
    /// On X11 the hotkey is delivered *inside* the pump: a passive root
    /// grab produces a `KeyPress` that `hotkey::on_key_press` turns into a
    /// `Toggle` on the loop's own thread. There is no posted message to
    /// synthesize, and the self-pipe carries only `Wake` bytes, so this
    /// compatibility entry point is honestly a no-op.
    pub fn post_toggle(&self) {
        // Intentionally empty: the hotkey does not post on X11.
    }

    /// The main loop: `poll` three fds, dispatch X events, answer controls.
    ///
    /// While visible the timeout is 120 ms and a timeout delivers
    /// `Event::Tick`; hidden, the timeout is infinite. `XPending` is drained
    /// after every poll (Xlib buffers events). Each X event is turned into
    /// an `Option<Event>`, delivered to `on_event`, and the returned
    /// `Control` is applied. `poll` returning < 0 (EINTR) just waits again.
    /// A `Control::Quit` ends the loop with `Ok(())`.
    pub fn pump(&mut self, mut on_event: impl FnMut(Event) -> Control) -> Result<(), String> {
        let x_fd = unsafe { xlib::XConnectionNumber(self.display) };
        let wake_fd = runtime::wake_read_fd();
        let poll_in = xlib::POLLIN as core::ffi::c_short;
        loop {
            let sole_fd = crate::sole::listen_fd();
            // A negative fd is ignored by poll, so skipped fds are simply
            // parked at -1 and the array is always three entries long.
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
            ];
            let timeout = tick_timeout(
                self.visible && self.clock_running,
                self.renderer.is_animating(),
            );
            // SAFETY: `fds` is three contiguous pollfds that outlive the
            // call; poll only reads `fd`/`events` and writes `revents`.
            let rc = unsafe { xlib::poll(fds.as_mut_ptr(), fds.len(), timeout as c_int) };
            if rc < 0 {
                // EINTR: a signal is no reason to leave the loop.
                continue;
            }
            if rc == 0 && self.visible {
                // A clock tick: the host decides whether typing settled.
                if !self.apply(on_event(Event::Tick)) {
                    return Ok(());
                }
            }

            // Drain the X connection even on a tick — a buffered KeyPress
            // must not wait a whole clock to reach the field.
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

            // The self-pipe: drain every byte and deliver one Wake.
            if (fds[1].revents & poll_in) != 0 {
                let mut buf = [0u8; 32];
                let mut woken = false;
                loop {
                    // SAFETY: `buf` is writable; read on the non-blocking
                    // pipe returns <= 0 on EAGAIN.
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

            // The single-instance socket: a second launcher asked to show or toggle.
            if (fds[2].revents & poll_in) != 0
                && let Some(req) = crate::sole::accept_request()
            {
                let ev = match req {
                    crate::sole::SoleRequest::Show => Event::Show,
                    crate::sole::SoleRequest::Toggle => Event::Toggle,
                };
                if !self.deliver(ev, &mut on_event) {
                    return Ok(());
                }
            }

            // The bars ease towards the meter's newest sample one frame at a
            // time, so while anything still moves the loop paints.
            if self.visible && self.renderer.is_animating() {
                self.repaint();
            }
        }
    }

    /// Turn one X event into an optional launcher event and apply it.
    ///
    /// Returns false when a `Control::Quit` came back, which ends the loop.
    fn dispatch(
        &mut self,
        ev: &mut xlib::XEvent,
        on_event: &mut impl FnMut(Event) -> Control,
    ) -> bool {
        let t = xlib::ev_type(ev) as i32;
        if t == k::Expose {
            // A paint request is answered here, not by the driver: the
            // frame is already in the pixmap, so one copy is enough.
            self.repaint();
            return true;
        }
        if t == k::SelectionRequest {
            crate::actions::serve_selection_request(ev);
            return true;
        }
        if t == k::MappingNotify {
            // The keyboard map changed: the hotkey re-reads keycodes; the
            // field sees no key from this.
            return true;
        }
        if t == k::ClientMessage {
            return self.on_client_message(ev, on_event);
        }
        if t == k::SelectionNotify && xlib::ev_window(ev) as u64 == self.win {
            return self.on_selection_notify(ev, on_event);
        }
        if t == k::KeyPress {
            return self.on_key_press(ev, on_event);
        }
        if xlib::ev_window(ev) as u64 == self.win {
            // The launcher's own window: the pointer and the focus.
            // The field comes first: its text is drawn, so a press in it
            // is a place in the query and not a row.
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
                // The strip is above the field, so it is asked first: a
                // press on a tab is a choice of tab and never a place in
                // the query, and it must not start a drag in the field. The
                // `+` is the last thing in the strip and is asked before the
                // tabs, so a press on it is the dialog and never a tab.
                // The star mark of a row is asked before the strip, the `+`,
                // the field and the row itself: a press on it toggles the
                // star and does nothing else. It cannot sit on the strip or
                // in the field — it is at the right end of a row, under the
                // field — so asking it first takes nothing from them.
                let star = self.renderer.star_at(x, y, &self.view);
                let new_tab = self.renderer.new_tab_at(x, y, &self.view);
                let tab = self.renderer.tab_at(x, y, &self.view);
                let field = self
                    .renderer
                    .index_at(x, y, &self.view.query)
                    .map(|index| (index, crate::decode::shift_of(state)));
                // Ctrl+Alt with the press is the gesture that drags a tab:
                // the press on a tab title stops being a choice of tab. On
                // a vertical edge of the window it is the gesture that
                // resizes the width, and the press answers nothing at all.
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
                        // The press that starts a drag of a tab answers
                        // nothing: it neither selects the tab nor starts a
                        // drag of the field's text, so no drag of the field
                        // may be left behind it.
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
                        // Start from `self.view.width` (model bar width) so the
                        // width matches the settings value cleanly even at non-100% scale.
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
                    // None of them: the click `mouse_event` answers.
                    Press::Click => {
                        self.field_click = None;
                    }
                }
            }
            if t == k::LeaveNotify {
                let had = self.hover_point.take().is_some()
                    || (!self.edge_drag.is_active() && self.resize_edge.take().is_some());
                if had && self.visible {
                    self.repaint();
                }
                return true;
            }
            if t == k::MotionNotify {
                // Over the text the pointer is an I-beam; over a vertical
                // edge with Ctrl+Alt down — and for as long as an edge drag
                // runs — it is the horizontal double arrow; anywhere else it
                // is the window's own. Each cursor is made once.
                let x = model_pixels(xlib::ev_x(ev).max(0) as u32, self.scale) as i32;
                let y = model_pixels(xlib::ev_y(ev).max(0) as u32, self.scale) as i32;
                let state = xlib::ev_state(ev);
                let over = self.renderer.field_at(x, y, &self.view);
                let hovered_edge = self.renderer.resize_edge_at(x);
                let ctrl_alt = decode::ctrl_of(state) && decode::alt_of(state);
                let pointer = cursor_for(
                    over,
                    hovered_edge.is_some(),
                    ctrl_alt,
                    self.edge_drag.is_active(),
                );
                self.wear(pointer);
                let new_edge = if self.edge_drag.is_active() {
                    self.edge_drag.edge
                } else if ctrl_alt {
                    hovered_edge
                } else {
                    None
                };
                let edge_changed = new_edge != self.resize_edge;
                let hover_changed = self.view.hover_highlight
                    && (self.hover_point.map(|(_, py)| py / 4) != Some(y / 4)
                        || self.hover_point.is_none());
                self.resize_edge = new_edge;
                self.hover_point = Some((x, y));
                if (edge_changed || hover_changed) && !self.edge_drag.is_active() && self.visible {
                    self.repaint();
                }
            }
            if t == k::MotionNotify && self.edge_drag.is_active() {
                // A drag of a vertical edge is a gesture of its own: every
                // motion answers the width the pointer asks for and nothing
                // else — no motion of an edge drag ever reaches the field or
                // the strip. The pointer is read in the **root's**
                // coordinates, because a drag of the left edge moves the
                // window under the pointer.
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
                // A drag of a tab is a gesture of its own: the motion
                // answers the tab under the pointer and nothing else, and a
                // motion over no tab answers nothing at all. No motion of a
                // tab drag ever reaches the field.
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
            if t == k::ButtonRelease {
                self.dragging = false;
                self.tab_drag.end();
                // The release of an edge drag is the driver's cue to write
                // the width (and updated horizontal anchor on left-edge drags).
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
                // Ignore transient FocusOut right after a tray left/double-click
                // so clicking the systray never closes the bar.
                if xlib::monotonic_ms() < self.tray_show_until_ms {
                    return true;
                }
                // The user went somewhere else: the window gets out of the
                // way, and the answer is the host's, as on Windows.
                return self.deliver(Event::Toggle, on_event);
            }
            return true;
        }
        if t == k::ButtonPress || t == k::ButtonRelease {
            // The tray's icon and its menu live on their own X window, and
            // XNextEvent returns their events too.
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
        // The structural events are a pure type -> event decision.
        if let Some(event) = event_of_type(t) {
            if xlib::ev_window(ev) as u64 == self.win {
                return self.deliver(event, on_event);
            }
        }
        true
    }

    /// Compute horizontal anchor permille (`0..=1000`) from `self.origin.0`
    /// and the current work area so left-edge drags persist `overlay.x`.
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

    /// A `ClientMessage`: the tray, a close, or a private show/wake atom.
    fn on_client_message(
        &mut self,
        ev: &mut xlib::XEvent,
        on_event: &mut impl FnMut(Event) -> Control,
    ) -> bool {
        // The tray's own menu also speaks in client messages.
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
        // The standard close routes through WM_PROTOCOLS + data[0].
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
        let mut dropped_path = None;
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
                    dropped_path = decode_file_uri(text);
                }
                unsafe {
                    xlib::XFree(data.cast::<c_void>());
                }
            }
        }
        let source = self.xdnd_source;
        self.xdnd_source = 0;
        if source != 0 {
            let accepted = if dropped_path.is_some() { 1 } else { 0 };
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
        if let Some(path) = dropped_path {
            return self.deliver(Event::DropPath(path), on_event);
        }
        true
    }

    /// A `KeyPress`: the hotkey first, then the field, then a replay.
    fn on_key_press(
        &mut self,
        ev: &xlib::XEvent,
        on_event: &mut impl FnMut(Event) -> Control,
    ) -> bool {
        // Every key press goes to the global hotkey first. Some(Toggle)
        // means the key fired the hotkey and must NOT reach the field.
        if let Some(event) = crate::hotkey::on_key_press(ev) {
            return self.deliver(event, on_event);
        }
        if xlib::ev_window(ev) as u64 != self.win {
            // A key from a passive root grab: replay it so the window that
            // really has the focus receives it, and never feed the field.
            unsafe {
                xlib::XAllowEvents(
                    self.display,
                    xlib::ReplayKeyboard as c_int,
                    xlib::ev_time(ev) as c_ulong,
                );
            }
            return true;
        }
        // Our window. `XLookupKeysym(event, 0)` is the UNSHIFTED level:
        // with Shift held it still answers `XK_period` for the key that
        // spells `>`. So the character comes from `XLookupString`, which
        // applies Shift, Caps Lock and AltGr; the keysym still decides
        // the special keys and every Ctrl combination.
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
            // Prefer the level-0 keysym for modifier shortcuts, but accept
            // `XLookupString`'s shifted/numpad keysym when level-0 was empty
            // or non-control/alt keys need the shifted symbol.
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

    /// Show the cursor a motion over the window asked for.
    ///
    /// The I-beam and the horizontal double arrow are each made once and
    /// kept; the server is asked again only when the cursor changes, and a
    /// pointer that is the window's own gets the window's own cursor back
    /// with `XUndefineCursor`.
    fn wear(&mut self, pointer: Pointer) {
        match pointer {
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

    /// Deliver one event to the driver and apply its control.
    fn deliver(&mut self, event: Event, on_event: &mut impl FnMut(Event) -> Control) -> bool {
        if self.backdrop_sampling
            && !self.visible
            && matches!(event, Event::Toggle | Event::Show | Event::Settings)
        {
            let pixels = self.sample_backdrop();
            let _ = on_event(Event::Backdrop(pixels));
        }
        self.apply(on_event(event))
    }

    /// Do what a `Control` says. False when the window is done (Quit).
    ///
    /// `Paint` compares the old view and the old model to the incoming
    /// frame first: a frame that is already on the screen is not painted
    /// again, and a frame nobody can see is not painted at all. This is the
    /// no-news repaint guard the Windows driver measured on 2026-11-04.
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

impl Drop for Window {
    fn drop(&mut self) {
        // Drop the tray and ungrab hotkeys while `self.display` is still
        // live: `Tray::drop` destroys its windows on `self.display`, and
        // `hotkey::reset` ungrabs keys through `runtime::display()`.
        self.tray = None;
        crate::hotkey::reset();
        // SAFETY: every handle below was made by new() on this display and
        // is still owned here. The image is given back with `XFree` (its
        // `XDestroyImage` is a macro, not a symbol) and the buffer behind
        // it with the allocator that made it.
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

/// Wake a window's loop from any thread.
///
/// `hwnd` is ignored on X11: a wake is **one byte in a pipe**, not a posted
/// window message, and `runtime::wake` writes it to the write end set by
/// `install`. The handle is kept in the signature because the worker that
/// asks the daemon is shared with the Windows build.
pub fn wake(hwnd: usize) {
    let _ = hwnd;
    let _ = runtime::wake();
}

/// The launcher window of this session, when there is one.
///
/// X11 has no `FindWindowW`: the one resident launcher publishes its own
/// window id in [`runtime`], and a second launcher asks it to show itself
/// (or reaches it over the session socket — both routes are fine). The
/// socket is an abstract name on Linux and a `/tmp` path on FreeBSD;
/// these two are the X11 route, kept for a second launcher that has a
/// display but no socket.
#[allow(dead_code)]
pub(crate) fn find_window() -> Option<u64> {
    let w = runtime::window();
    if w != 0 { Some(w) } else { None }
}

/// Ask another launcher's window to show itself.
///
/// A private `_RGY_SHOW` `ClientMessage` is sent to `w` with `XSendEvent`
/// and a flush. The receiving pump maps its message type to `Event::Show`.
/// `runtime::display()` is the connection a second instance opened; when it
/// is null there is nothing to send on.
#[allow(dead_code)]
pub(crate) fn ask_to_show(w: u64) {
    let display = runtime::display();
    if display.is_null() {
        return;
    }
    let atom = intern(display, b"_RGY_SHOW\0");
    let mut ev = blank_event();
    xlib::set_client_message(&mut ev, w, atom, 32, &[0 as c_long; 5]);
    // SAFETY: `display` is live, `w` is a window on it, and `ev` is a
    // fully built ClientMessage whose union we hand to XSendEvent.
    unsafe {
        xlib::XSendEvent(display, w, 0, 0, &mut ev);
        xlib::XFlush(display);
    }
}

/// Intern one atom from a NUL-terminated byte string.
fn intern(display: *mut c_void, name: &[u8]) -> u64 {
    // SAFETY: `name` is a static NUL-terminated string XInternAtom only
    // reads; `0` asks the server to create the atom if it is absent.
    unsafe { xlib::XInternAtom(display, name.as_ptr() as *const c_char, 0) as u64 }
}

/// Set a format-32 `XA_ATOM` property from a slice of `c_ulong` words.
///
/// A format-32 property is carried in memory as `long` words, so the atom
/// list is handed to Xlib as `[c_ulong; N]` cast to a byte pointer with
/// `nelements = N` — exactly the shape XChangeProperty expects.
fn set_atoms(display: *mut c_void, win: u64, property: u64, atoms: &[c_ulong]) {
    // SAFETY: the handles are live and `atoms` outlives the call; the
    // words are the exact in-memory form of a format-32 property.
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

/// A zeroed `XEvent`, ready for `XNextEvent` or `set_client_message`.
fn blank_event() -> xlib::XEvent {
    // SAFETY: XEvent is a union of `c_ulong` words with no invariant; all
    // zero is a valid value and is overwritten before it is read.
    unsafe { core::mem::zeroed() }
}

/// The work area as `(left, top, right, bottom)` for a screen of `w x h`.
///
/// X11 gives the launcher no taskbar insets, so the work area is the whole
/// screen. Factored out so the pure geometry can be tested on this host.
fn work_area_of(w: i32, h: i32) -> (i32, i32, i32, i32) {
    (0, 0, w, h)
}

/// The compositor's window-opacity property.
///
/// X11 has no layered window: translucency is a property the **compositor**
/// reads, so this is the same setting the Windows backend composes itself,
/// asked of the desktop. Without a compositor nothing reads it, which is why
/// the panel stays opaque there.
const OPACITY_ATOM: &[u8] = b"_NET_WM_WINDOW_OPACITY\0";

/// The desktop's work area, which is the screen minus its panels.
const WORKAREA_ATOM: &[u8] = b"_NET_WORKAREA\0";

/// Ask the compositor for a panel opacity, or drop the property when the
/// panel is meant to be stone.
///
/// The value is a 32-bit fraction of `0xffff_ffff`, which is what the
/// freedesktop specification says and what every compositor reads; `alpha`
/// is the model's 0..=255, so the two are the same number scaled.
fn apply_opacity(display: *mut c_void, win: u64, alpha: u32) {
    if display.is_null() || win == 0 {
        return;
    }
    let atom = intern(display, OPACITY_ATOM);
    if atom == 0 {
        return;
    }
    // SAFETY: the handles are the window's own, and the property is the one
    // Xlib is asked to set on the launcher's window.
    unsafe {
        // A `View` that has not yet been given a frame has alpha 0; that
        // means "no setting yet", not "one 255th opaque". Both ends of the
        // range mean a solid panel: drop the property so the compositor
        // has nothing to blend.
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

/// The desktop's work area, or the whole screen when it does not say.
///
/// `_NET_WORKAREA` is four cardinals — `x, y, width, height` — of the
/// region the desktop leaves for windows. A bare X server never sets it, so
/// the screen is the answer there.
fn work_area(display: *mut c_void, root: u64, screen: i32) -> (i32, i32, i32, i32) {
    if display.is_null() {
        return (0, 0, 0, 0);
    }
    // SAFETY: the display and root are live, every out-parameter is a live
    // local, and the returned property is freed once it is read.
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
        // A format-32 property arrives as an array of `c_ulong` words:
        // `(x, y, w, h)` -> `WorkArea = (left, top, right, bottom)`.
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

/// The work area the launcher settles on.
///
/// Kept apart from the read so the choice can be tested without a display:
/// reading is the platform's job and choosing is the model's.
fn work_area_of_screen(area: (i32, i32, i32, i32), w: i32, h: i32) -> (i32, i32, i32, i32) {
    if area.2 <= 0 || area.3 <= 0 {
        work_area_of(w, h)
    } else {
        area
    }
}
/// The `poll` timeout: the clock ticks at 120 ms while visible, and waits
/// forever when hidden.
fn tick_timeout(visible: bool, animating: bool) -> i32 {
    if !visible {
        -1
    } else if animating {
        // Fast enough that the ease reads as movement, and only while a
        // frame would actually differ.
        ANIMATION_MS
    } else {
        TICK_MS
    }
}

/// What a press of the left button asks for, once the renderer has said
/// what is under it.
///
/// The answers are the renderer's — only it measured the text and the
/// labels — and this is the order they are read in: a vertical edge of the
/// window with `Ctrl+Alt` down first, then the `+` at the right end of the
/// strip, then the strip of tabs above the field, then the field. A press
/// that lands on an edge with `Ctrl+Alt` down is a resize of the width and
/// nothing else; a press on the `+` is the dialog that creates a tab and
/// nothing else; a press on a tab is a choice of tab and never a place in
/// the query, and it does not start a drag in the field either. `Click` is a
/// press that is none of them, which is the click the driver answers with
/// [`mouse_event`].
enum Press {
    /// A mouse event the driver is told about.
    Mouse(Mouse),
    /// A drag of this tab starts, and the driver is told **nothing**: the
    /// press neither selects the tab nor starts a drag of the field's text.
    DragTab(usize),
    /// A drag of this vertical edge starts, and the driver is told
    /// **nothing**: the press neither selects a tab, nor opens the `+`, nor
    /// starts a drag of the field's text, nor becomes a click.
    Resize(ResizeEdge),
    /// None of them: the click [`mouse_event`] answers.
    Click,
}

/// The press decision: what the renderer found under the pointer, and
/// whether Ctrl+Alt was held.
///
/// Ctrl+Alt is read on a vertical edge and on a tab title. A press with
/// Ctrl+Alt on an edge is a resize of the width and answers nothing; on a
/// tab it starts a drag of that tab. A press with Ctrl+Alt on the `+`, in
/// the field or anywhere else answers exactly what it answered without it —
/// the gesture is the edges' and the strip's, not the window's.
///
/// The star mark of a row is asked **before** the `+`, the tabs and the
/// field: a press on it is a press on the star, so it selects no row, it
/// starts no drag in the field and it opens nothing.
fn press_event(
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

/// The cursor a motion over the window asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pointer {
    /// The window's own cursor: nothing is defined.
    None,
    /// The I-beam, over the field's text.
    Text,
    /// The horizontal double arrow, over a vertical edge with `Ctrl+Alt`
    /// down — and for as long as a drag of an edge runs, wherever the
    /// pointer has gone.
    Edge,
}

/// Which cursor a motion asks for.
///
/// The edge's arrow needs `Ctrl+Alt` down as well as the band: a pointer
/// that merely crosses an edge on its way to a tab is not a pointer that
/// says "drag me". A drag that has started keeps the arrow until its
/// release, because the pointer has left the band by then.
fn cursor_for(over_text: bool, over_edge: bool, ctrl_alt: bool, drag: bool) -> Pointer {
    if drag || (ctrl_alt && over_edge) {
        Pointer::Edge
    } else if over_text {
        Pointer::Text
    } else {
        Pointer::None
    }
}

/// A movement in device pixels, in the model's units.
///
/// The scale is read in the one place the model keeps it
/// ([`model_pixels`]) and the sign is kept, because an edge is dragged both
/// ways.
fn model_delta(pixels: i32, scale: u32) -> i32 {
    let units = model_pixels(pixels.unsigned_abs(), scale) as i32;
    if pixels < 0 { -units } else { units }
}

/// The drag of a vertical edge in progress, when there is one.
///
/// It is the whole of the state such a drag needs. The pointer is read in
/// the **root's** coordinates and not the window's own: a drag of the left
/// edge moves the window under the pointer, so a client coordinate would
/// answer a movement the pointer never made. The pointer is not captured on
/// this backend — X11's own implicit grab on a button press keeps sending
/// the motion while the button is held — so the press that starts the drag
/// and the release that ends it are the only two things to remember.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct EdgeDrag {
    /// The edge the drag started on.
    edge: Option<ResizeEdge>,
    /// The pointer's root x at the press, in device pixels.
    start_root_x: i32,
    /// The window's width at the press, in the model's units.
    start_width: u32,
    /// The window's right edge at the press, in the root's coordinates and
    /// in device pixels. A drag of the left edge keeps it where it was.
    right_edge: i32,
}

impl EdgeDrag {
    /// Whether a drag is in progress.
    fn is_active(&self) -> bool {
        self.edge.is_some()
    }

    /// Start a drag of this edge, from where the pointer and the window are.
    fn start(&mut self, edge: ResizeEdge, root_x: i32, width: u32, right_edge: i32) {
        self.edge = Some(edge);
        self.start_root_x = root_x;
        self.start_width = width;
        self.right_edge = right_edge;
    }

    /// What a motion answers while the drag runs: the width the pointer
    /// asks for, in the model's units. `None` when no drag is running.
    ///
    /// The width is the geometry's own answer
    /// ([`ResizeEdge::width_from`]) and is not clamped here: the settings
    /// clamp it, and a window that clamped it too would be a second answer
    /// to one question.
    fn motion(&self, root_x: i32, scale: u32) -> Option<Mouse> {
        let edge = self.edge?;
        let dx = model_delta(root_x - self.start_root_x, scale);
        Some(Mouse::Resize {
            width: edge.width_from(self.start_width, dx),
        })
    }

    /// End the drag: the release. Answers whether a drag was running.
    fn end(&mut self) -> bool {
        let was = self.edge.is_some();
        self.edge = None;
        was
    }

    /// Where the window's left edge goes at this device width, when a drag
    /// of the **left** edge is running: the right edge stays where the drag
    /// found it. `None` for a drag of the right edge and for no drag at all
    /// — the top-left stays, which is what a resize alone already does.
    fn left_for(&self, width: i32) -> Option<i32> {
        (self.edge == Some(ResizeEdge::Left)).then(|| self.right_edge - width)
    }
}

/// What a release answers: `Mouse::ResizeEnd` when a drag of a vertical
/// edge was running, and nothing when there was none.
fn release_event(drag: &mut EdgeDrag) -> Option<Mouse> {
    drag.end().then_some(Mouse::ResizeEnd { across: None })
}

/// What a motion answers while a drag of a vertical edge runs.
///
/// The button has to be **down**: a motion with it up is a motion whose
/// release never came — the pointer left with the button released, or the
/// desktop took it — and the drag is over. Saying so writes the width the
/// user dragged; a drag that went on would resize the window under a pointer
/// that is only moving.
fn motion_event(drag: &mut EdgeDrag, state: u32, root_x: i32, scale: u32) -> Option<Mouse> {
    if state & k::Button1Mask == 0 {
        return release_event(drag);
    }
    drag.motion(root_x, scale)
}

/// The drag of a tab in progress, when there is one.
///
/// It is the whole of the state a drag of a tab needs, and the pointer is
/// not captured on this backend: X11 keeps sending the motion while the
/// button is held, so the press that starts it and the release that ends it
/// are the only two things to remember.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TabDrag {
    /// The tab the drag started on, counted from the strip's left.
    from: Option<usize>,
}

impl TabDrag {
    /// Whether a drag is in progress.
    fn is_active(&self) -> bool {
        self.from.is_some()
    }

    /// Start a drag on this tab.
    fn start(&mut self, index: usize) {
        self.from = Some(index);
    }

    /// End the drag: the release.
    fn end(&mut self) {
        self.from = None;
    }

    /// What a motion answers while the drag runs: the tab under the
    /// pointer, and nothing at all when the pointer is over no tab.
    fn motion(&self, to: Option<usize>) -> Option<Mouse> {
        match (self.from, to) {
            (Some(from), Some(to)) => Some(Mouse::TabDrag { from, to }),
            _ => None,
        }
    }
}

/// What a press of the right button asks for, once the renderer has said
/// whether the pointer is over the field.
///
/// The context menu is the **field's** own: the pointer has to be inside
/// the field's own rectangle. A right-click anywhere else is not the
/// window's to answer, and a right-click while a drag is in progress is not
/// a second gesture — it answers nothing, so it can neither interrupt the
/// drag nor select a row.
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

/// Extract and percent-decode the first local `file://` path from a `text/uri-list` payload.
pub(crate) fn decode_file_uri(uri_list: &str) -> Option<String> {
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
            return Some(path);
        }
    }
    None
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The mouse's event for a press on the window, if the button is one the
/// window answers.
///
/// X reports every press on its own and has no double click: the second
/// press of the left button inside [`DOUBLE_CLICK_MS`] of the last one,
/// within [`DOUBLE_CLICK_SLACK`] pixels of it, is a double click, and
/// anything else is a click. The two together are answered and the last
/// press is forgotten, so a third press starts over. The wheel is two
/// buttons — four towards the user, five away — and a notch of it is one
/// event, down the list for a turn away from the user. Any other button
/// is not the window's.
///
/// The place is in the **model's units**: the server counts in device
/// pixels and the driver counts in the model's, and the scale is what
/// tells the two apart. The slack of the double click stays in pixels: it
/// is the server's own gesture and not the model's.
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
    // The two presses are one gesture and are answered together: the
    // last press is forgotten, so a third press starts over.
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
fn field_press_count(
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

/// Whether a `FocusOut` is the user going somewhere else.
///
/// It is when the window is on the screen and the focus moved for an
/// ordinary reason (`NotifyNormal`, the mode's zero). A focus the window
/// gave up itself — it went down, and the server moved the focus off it —
/// arrives after `visible` is false, and a focus a grab moved is not the
/// user's doing: the hotkey's own passive grab is a grab, and hiding on
/// it would put the window down on the very key that raises it.
fn focus_out_hides(mode: c_int, visible: bool) -> bool {
    visible && mode == k::NOTIFY_NORMAL
}

/// The scale the picture is drawn at, in per cent.
///
/// The screen's own scale times the user's zoom: both say how big a model
/// unit is on the glass, and the window multiplies them once — the same
/// rule the Windows window keeps, so that the two backends answer the
/// same question the same way. The zoom is clamped to the range the
/// panel offers, so a file that carries a number outside it is drawn at
/// the nearest scale that exists.
fn scale_of(zoom: rgy_launcher::Zoom, screen_scale: u32) -> u32 {
    zoom.compose(screen_scale)
}

/// The pure message -> event decision: the event types that name a whole
/// launcher event without looking at any other field.
///
/// `ClientMessage`, `KeyPress` and `ButtonPress` need their atoms / keysyms
/// / tray and are handled in the pump; everything else is `None` here.
fn event_of_type(t: i32) -> Option<Event> {
    if t == k::DestroyNotify {
        Some(Event::Quit)
    } else if t == k::ConfigureNotify {
        Some(Event::Resize)
    } else {
        None
    }
}

/// Whether a `Paint` would draw the frame already on the screen.
///
/// The picture is a function of the view and the size. The view comparison
/// is the expensive, pure half; the caller adds the remembered model's
/// `(width, height)` comparison. A frame with no area was never drawn, so
/// repainting it is never a no-op.
fn same_frame(old: &View, new: &View, w: i32, h: i32) -> bool {
    if w <= 0 || h <= 0 {
        return false;
    }
    old == new
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// A press on the star mark of a row is the star, and nothing else: it
    /// is asked before the `+`, before the tabs and before the field, so a
    /// press on a mark selects no row, opens no dialog and starts no drag
    /// in the field. A press that is on no mark is what it always was.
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
        // Without a mark under the pointer every other answer is what it
        // has always been.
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
        // And the edge with Ctrl+Alt down is still the resize: the mark
        // cannot be on a vertical edge of the window, and the edge is asked
        // first.
        assert!(matches!(
            press_event(Some(0), false, None, None, true, Some(ResizeEdge::Right)),
            Press::Resize(ResizeEdge::Right)
        ));
    }

    /// A press on a tab is a choice of tab, and never a place in the
    /// query: the strip is above the field and is asked first.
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

    /// A press on the `+` is the dialog that creates a tab, and never a tab
    /// nor a place in the query: the `+` is the last thing in the strip and
    /// is asked before both.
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

    /// A press with Ctrl+Alt on a tab starts a drag of that tab: the press
    /// itself answers nothing — it does not select the tab, and it does not
    /// start a drag of the field's text either.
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
        // Without Ctrl+Alt the same press is the choice of tab it always was.
        assert!(matches!(
            press_event(None, false, Some(1), None, false, None),
            Press::Mouse(Mouse::Tab { index: 1 })
        ));
        // And Ctrl+Alt anywhere but on a tab title changes nothing at all.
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

    /// A drag of a tab answers the tab under the pointer, with the tab the
    /// drag started on; a motion over no tab answers nothing, and the
    /// release ends it.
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

    /// The right button is the field's own context menu: inside the field's
    /// own rectangle it opens the menu, and on the strip, on a tab, on the
    /// `+` and on a row it answers nothing.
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
        // The field's own band.
        assert!(r.field_at(left, field_y, &view), "that point is the field");
        assert_eq!(context_event(true, false), Some(Mouse::Context));
        assert_eq!(
            context_event(r.field_at(left, field_y, &view), false),
            Some(Mouse::Context)
        );
        // The strip, a tab of it, and the `+` at its right end.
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
        // A drag in progress answers nothing, even over the field.
        assert_eq!(context_event(true, true), None);
    }

    /// A press is a click, and the second one soon enough at the same
    /// place is a double click; the wheel is a notch down the list for a
    /// turn away from the user; any other button is nobody's.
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
        // Too late.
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
        // Too far.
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
        // The wheel, and the buttons that are nobody's.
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
        // The server's clock can wrap: a time before the last press is a
        // long time after it, and never a double click.
        let mut last = Some((4_000_000_000, 5, 5));
        assert_eq!(
            mouse_event(1, 5, 5, 10, &mut last, SCALE_PERCENT),
            Some(Mouse::Click { x: 5, y: 5 })
        );
    }

    /// The zoom is the user's half of the scale.
    ///
    /// The screen says how big a unit is on this monitor and the user
    /// says how big it is on this window, and the two multiply: a window
    /// at a hundred and a half on a screen at a hundred is a hundred and
    /// a half, and the picture, the fonts and the window's own size are
    /// drawn at it together.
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

    /// A zoom outside the range the panel offers is clamped.
    ///
    /// The number is the shared rule's: a picture cannot be drawn at a
    /// scale the panel does not offer, and the nearest one it does is
    /// what the window wears.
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

    /// A press is a place in the model's units.
    ///
    /// The server counts in device pixels and the driver counts in the
    /// model's, and the scale is what tells the two apart: a press on the
    /// third row of a picture drawn at a hundred and a half is the
    /// model's third row and not the pixel the pointer was on.
    #[test]
    fn a_press_is_a_place_in_the_model_s_units() {
        let mut last = None;
        assert_eq!(
            mouse_event(1, 300, 450, 1_000, &mut last, 150),
            Some(Mouse::Click { x: 200, y: 300 })
        );
    }

    /// A focus the user took away puts the window down, and only that.
    #[test]
    fn only_the_user_s_focus_out_puts_the_window_down() {
        assert!(focus_out_hides(0, true), "the user went elsewhere");
        assert!(!focus_out_hides(0, false), "the window is already down");
        assert!(!focus_out_hides(1, true), "a grab moved the focus");
        assert!(!focus_out_hides(2, true), "a grab ended");
        assert_eq!(DOUBLE_CLICK_MS, 400);
    }

    /// The window opens centred across and in the upper third of the work
    /// area, the seat the Windows twin uses.
    #[test]
    fn default_anchor_is_the_upper_third() {
        assert_eq!(DEFAULT_ANCHOR, (500, 180));
    }

    /// A structural event type decides its launcher event; the ones that
    /// need more of the XEvent do not decide anything here.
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

    /// The work area is the whole screen on X11.
    #[test]
    fn the_work_area_is_the_screen() {
        assert_eq!(work_area_of(1920, 1080), (0, 0, 1920, 1080));
        assert_eq!(work_area_of(800, 600), (0, 0, 800, 600));
    }

    /// A desktop that publishes `_NET_WORKAREA` gets it honoured, and one
    /// that publishes nothing gets the screen.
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

    /// A window placed on a short work area stays inside it.
    #[test]
    fn the_window_lands_inside_the_work_area() {
        let area = work_area_of_screen((0, 0, 1280, 500), 1280, 800);
        let spot = geometry::spot_on(area, 600, 89, (500, 180));
        assert!(spot.y >= 0, "never above the work area");
        assert!(spot.y + spot.height <= 500, "never below it");
    }

    /// The clock ticks only while the window is visible.
    #[test]
    fn the_clock_ticks_only_while_visible() {
        assert_eq!(tick_timeout(true, false), 120, "the slow clock");
        assert_eq!(tick_timeout(true, true), 16, "the animation's frame");
        assert_eq!(tick_timeout(false, true), -1, "hidden waits forever");
        assert_eq!(tick_timeout(false, false), -1);
    }

    /// A frame that has not changed is not painted again, and a frame with
    /// no area is never a no-op.
    #[test]
    fn an_unchanged_frame_is_not_painted_again() {
        let a = View::default();
        let b = View::default();
        assert!(same_frame(&a, &b, 600, 200));
        assert!(!same_frame(&a, &b, 0, 200));
        assert!(!same_frame(&a, &b, 600, 0));
    }

    /// The band a resize is hit on is at the window's own edges, and no
    /// point of it is a tab of the strip or the `+`: the band is narrower
    /// than the padding, so a press on an edge can never be a drag of a tab
    /// and a press on a tab can never be a resize.
    #[test]
    fn the_resize_band_is_at_the_edges_and_never_reaches_a_tab_or_the_plus() {
        let view = View {
            tabs: vec!["all".to_string(), "pdf".to_string()],
            ..View::default()
        };
        let width = 400;
        let mut r = crate::render::Renderer::new(width, 200);
        let _ = r.draw(&view, Lang::English);
        // The geometry the renderer itself lays the strip out in.
        let mut l = rgy_launcher::layout::Layout::default().with_width(width);
        l.tabs = rgy_launcher::app::TAB_STRIP_HEIGHT;
        let band = l.resize_edge as i32;
        let w = width as i32;
        // The edges, and nothing between them.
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
        // And no point of either band is a tab or the `+`.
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
        // While the strip's own points are still the strip's.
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

    /// A press with Ctrl+Alt on a vertical edge starts a resize and answers
    /// nothing; on a tab it is still the tab's drag; and without Ctrl+Alt
    /// the same press is the press it always was.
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
        // Without Ctrl+Alt the edge is nobody's: the press is what it was.
        assert!(matches!(
            press_event(None, false, Some(1), None, false, Some(ResizeEdge::Left)),
            Press::Mouse(Mouse::Tab { index: 1 })
        ));
        assert!(matches!(
            press_event(None, false, None, None, false, Some(ResizeEdge::Right)),
            Press::Click
        ));
        // Ctrl+Alt inside the window is unchanged: the tab's drag, the `+`,
        // the field and the click.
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

    /// A motion during a drag of an edge asks for the width the geometry
    /// says, for both edges and in both directions; a motion with no drag
    /// behind it asks for nothing.
    #[test]
    fn a_motion_during_an_edge_drag_asks_for_the_width_the_geometry_says() {
        let mut drag = EdgeDrag::default();
        assert!(!drag.is_active(), "no press, no drag");
        assert_eq!(
            drag.motion(500, SCALE_PERCENT),
            None,
            "and a motion is nothing"
        );
        // The right edge: dragging it right widens, left narrows.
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
        // The left edge: dragging it right narrows, left widens.
        drag.start(ResizeEdge::Left, 500, 600, 1_000);
        assert_eq!(
            drag.motion(560, SCALE_PERCENT),
            Some(Mouse::Resize { width: 540 })
        );
        assert_eq!(
            drag.motion(440, SCALE_PERCENT),
            Some(Mouse::Resize { width: 660 })
        );
        // The geometry's answer is never negative.
        assert_eq!(
            drag.motion(5_000, SCALE_PERCENT),
            Some(Mouse::Resize { width: 0 })
        );
        // The movement is device pixels and the answer is the model's units:
        // a hundred and twenty pixels at a hundred and a half is eighty.
        drag.start(ResizeEdge::Right, 500, 600, 1_000);
        assert_eq!(drag.motion(620, 150), Some(Mouse::Resize { width: 680 }));
        assert_eq!(drag.motion(380, 150), Some(Mouse::Resize { width: 520 }));
    }

    /// A motion with the button **up** ends a drag whose release never came:
    /// the pointer can leave with the button released, and a drag that went
    /// on would resize the window under a pointer that is only moving.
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

    /// The release of a drag of an edge is `Mouse::ResizeEnd` and ends the
    /// drag: a motion after it is nothing, and a second release answers
    /// nothing.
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

    /// A drag of the left edge keeps the right edge where the drag found
    /// it: the window moves by as much as it grows. A drag of the right edge
    /// keeps the top-left, which is what a resize alone already does.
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

    /// The pointer is the horizontal double arrow on an edge with Ctrl+Alt
    /// down, and for as long as a drag of an edge runs; everywhere else it
    /// is what it always was — the I-beam over the text, and the window's
    /// own cursor anywhere else.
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

    /// A movement is converted with the model's own scale, and keeps its
    /// sign: an edge is dragged both ways.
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
        // Outside time window starts over at 1.
        assert_eq!(
            field_press_count(&mut last, 1_500 + DOUBLE_CLICK_MS + 1, 51, 10, false),
            1
        );
        // Outside pixel slack starts over at 1.
        assert_eq!(
            field_press_count(&mut last, 1_500 + DOUBLE_CLICK_MS + 50, 60, 10, false),
            1
        );
        // Shift+click never turns into a double/triple click.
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
}
