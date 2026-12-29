# crates/launcher-x11/src

## Overview

Source of the `rgy-launcher-x11` backend: one X11 implementation shared by
Linux and FreeBSD. `lib.rs` declares the crate `#![no_std]` + `alloc`
unconditionally and splits the tree in two: the un-gated decisions
(`types.rs`, `keys.rs`, `decode.rs`, `geometry.rs`, `mark.rs`) have tests
that run on every host, while the Xlib bodies (`x.rs`, `runtime.rs`,
`window.rs`, `raster.rs`, `render.rs`, `paint.rs`, `font.rs`, `icons.rs`,
`tray.rs`, `hotkey.rs`, `sole.rs`, `session.rs`, `actions.rs`) are behind
`#[cfg(any(target_os = "linux", target_os = "freebsd"))]`. `hook` and `combo`
are inline re-export modules of `hotkey.rs` so the module names match the
Windows backend.

`x.rs` is the one seam: 63 Xlib calls declared by hand as Rust wrappers that
resolve their addresses with `dlopen("libX11.so.6")` + `dlsym` on first use,
libc calls in a bare `extern "C"` block (no link attribute anywhere), and the
platform's structs whole with compile-time size/offset assertions. All 63 symbol names are verified against `nm -D libX11.so.6` on both kernels.

**The frame is computed in client memory, not by the server.** `raster.rs` is
a plain `u32`-per-pixel surface with integer source-over blending, a 4x4
supersampled antialiased rounded rectangle and an inner shadow; `render.rs`
lays the panel out on it; `window.rs` hands the finished buffer to the server
with one `XPutImage`. The one server-side primitive left is the tray's
`XFillRectangles` (`paint.rs:pub fn text`), which draws the menu's title
and three command labels once.

**Typography and icons come from the machine.** `font.rs` dlopens
`libfreetype.so.6` and reads a face's fields through the LP64 layout of
`FT_FaceRec`/`FT_GlyphSlotRec`, guarded at load time: a face whose
`num_glyphs`, `units_per_EM`, ascender or descender cannot be right is given
back, so a wrong layout can only cost the bitmap fallback and never a read
through the wrong offsets. `icons.rs` carries its own PNG decoder — inflate,
the five row filters and the four colour types a theme icon uses — because
`libpng` reports errors with `longjmp`, which is undefined behaviour across
Rust frames; the icons themselves are the freedesktop theme's own files under
`/usr/share/icons` and `/usr/local/share/icons`. `paint.rs` keeps the 8x8
bitmap font as the fallback for a machine with neither.

The per-kernel facts are here too, `#[cfg]`-gated on the OS: `O_NONBLOCK`,
`O_CLOEXEC`, `SOCK_CLOEXEC`, `SOCK_NONBLOCK`, `SIGCHLD`, and the two
`sockaddr_un` layouts (Linux 110 bytes, no length byte; FreeBSD 106 bytes
with `sun_len`, a one-byte family and a 104-byte path). FreeBSD has no
abstract Unix sockets, so `sole.rs` uses a filesystem socket in `/tmp`
there, with a connect-first probe, `unlink` of a stale file and `unlink`
on drop. Nothing else in the crate knows which kernel it is on.

## Subdirectories & Boundaries
- No child directories. Every source file is a module of this crate; the parent contract is [../EGM.md](../EGM.md).

## Interface
- `[lib.rs:pub use window::{Awareness, Compositor, Event, Key, View, Window}]`, `[lib.rs:pub use sole::{Sole, Taken}]`, `[lib.rs:session_available]`, `[lib.rs:put_the_console_away]`.
- `[types.rs:pub enum Key]` (including `Key::RawCombo { modifiers, key }` for physical hotkey capture), `[types.rs:pub enum Mouse]` (including `Mouse::{QuickSettings, QuickMode}`), `[types.rs:pub enum Event]`, `[types.rs:pub struct View]`, `[types.rs:pub enum Control]`, `[types.rs:pub enum Compositor]`, `[types.rs:pub enum Awareness]` — the shared vocabulary (`Key::CtrlPlus`/`CtrlMinus`/`CtrlZero` and `Mouse::ZoomWheel` drive zoom; `View` carries `latency_display`, `spark_style`, and `corners`).
- `[window.rs:Window::new]`, `[window.rs:Window::pump]`, `[window.rs:Window::set_view]`, `[window.rs:Window::resize]`, `[window.rs:Window::show]`, `[window.rs:Window::hwnd]`, `[window.rs:Window::work_area_height]`, `[window.rs:pub fn wake]`.
- `[render.rs:pub struct Renderer]`, `[render.rs:Renderer::new]`, `[render.rs:Renderer::set_overlay]`, `[render.rs:Renderer::set_ctrl_alt]`, `[render.rs:Renderer::hover_new_tab_at]`, `[render.rs:Renderer::hover_settings_at]`, `[render.rs:Renderer::hover_mode_at]`, `[render.rs:Renderer::calc_results_at]`, `[render.rs:Renderer::calc_index_at]`, `[render.rs:Renderer::calc_index_clamped]`, `[render.rs:Renderer::draw]`, `[render.rs:Renderer::resize]`, `[render.rs:Renderer::set_scale]`, `[render.rs:pub enum IconFamily]` (including hover highlight, `Ctrl+Alt` edge-resize HUD overlay, transient `Ctrl+Alt` + hover quick-action pills `+`/`SET`/`N|G|S|H` with inline hover tooltips via `text::quick_pill_tooltip`, `Preview::status_badge` in `draw_preview_in`, and the two-column RGXY Calculator preview pane with paired `active_line` highlight and selectable results box `View::calc_pane` / `Mouse::CalcResult*`).
- `[raster.rs:pub struct Surface]`, `[raster.rs:Surface::blend]`, `[raster.rs:Surface::fill_round_rect]`, `[raster.rs:Surface::blend_mask]`, `[raster.rs:Surface::inner_shadow]`, `[raster.rs:Surface::set_scale]`, `[raster.rs:Surface::px]`, `[raster.rs:pub fn argb]`, `[raster.rs:pub fn lerp]`, `[raster.rs:pub fn premultiplied_to_x11]`.
- `[font.rs:pub struct Font]`, `[font.rs:Font::load]`, `[font.rs:Font::load_bold]`, `[font.rs:Font::load_small]`, `[font.rs:Font::from_path_size]`, `[font.rs:Font::glyph]`, `[font.rs:Font::measure]`, `[font.rs:pub fn candidate_paths]`, `[font.rs:pub fn fallback_candidate_paths]` — primary face plus lazy multi-script FreeType fallback chain (`FT_Get_Char_Index` across CJK, Arabic, Hebrew, Devanagari, Bengali, Thai, Ethiopic, Myanmar, and general Unicode system fonts).
- `[icons.rs:pub fn decode_png]`, `[icons.rs:pub fn inflate]`, `[icons.rs:pub fn load]`, `[icons.rs:Icon::from_rgba]`, `[icons.rs:pub fn candidate_dirs]`, `[icons.rs:pub const ICON_SIZE]`.
- `[paint.rs:pub fn text]`, `[paint.rs:pub fn rectangles]`, `[paint.rs:pub fn glyph]` — the fallback font and the tray's labels.
- `[tray.rs:pub enum Command]`, `[tray.rs:pub struct Tray]`, `[tray.rs:pub fn menu_event]`; `[hotkey.rs:pub struct Hook]`, `[hotkey.rs:pub struct Combo]`, `[hotkey.rs:pub fn combo_keysym]`, `[hotkey.rs:pub fn combo_mask]`.
- `[sole.rs:pub enum Taken]`, `[sole.rs:pub struct Sole]`, `[sole.rs:pub fn socket_name]`, `[sole.rs:pub fn display_hash]`, `[sole.rs:pub fn ask_the_running_one_to_show]`; `[session.rs:pub fn available]`; `[actions.rs:pub fn open]`, `[actions.rs:pub fn reveal]`, `[actions.rs:pub fn copy_path]`, `[actions.rs:pub fn copy_text]`, `[actions.rs:pub fn paste_text]`, `[actions.rs:pub enum Clipboard]`, `[actions.rs:wayland_copy_fallback]`, `[actions.rs:copy_through]`, `[actions.rs:WRITER_PATIENCE_MS]`.
- `[decode.rs:pub fn key_of]`, `[decode.rs:pub fn modifier_of]`, `[geometry.rs:pub fn spot_on]`, `[mark.rs:pub fn magnifier]`, `[keys.rs:pub const XK_Control_L]`, `[runtime.rs:wake]`.

## Invariants
- `[lib.rs:#![no_std]]` — unconditional; a crate-level `cfg` would hide the portable half from the only host this house can run the tests on.
- `[x.rs:size_of::<XEvent>()]` — `XEvent` is `24 * size_of::<c_ulong>()`; `XSetWindowAttributes` is 112 bytes with `event_mask` at 72 and `override_redirect` at 88 (LP64, both kernels).
- `[x.rs:size_of::<SockaddrUn>()]` — 110 on Linux, 106 on FreeBSD; each has its own compile-time assertion and struct definition.
- `[x.rs:set_image_size]` — an `XImage` is reused and re-advertised by writing its first two `int`s; the pixels behind it come from `malloc`, because an image's buffer is Xlib's to free.
- `[window.rs:apply_opacity]` — the compositor property is dropped at both ends of the range (`alpha <= 1` or `>= 255`): a `View` that no frame has reached has alpha 0 and must mean "solid", not one 255th opaque. Measured under `xcompmgr`: alpha 64 blended to `#c50607` over red, alpha 255 left `#18191c` solid.
- `[render.rs:Renderer::draw]` — the panel is opaque everywhere inside the rounded shape and transparent at the corners, which is why the fill is drawn one inset row at a time instead of as a rectangle. `[render.rs:Renderer::draw]` and `[render.rs:Renderer::draw_preview]` adapt card highlights, inner shadows, and preview backdrops to `[theme.rs:Theme::is_light]` so light themes render on light surfaces instead of hardcoded dark boxes.
- `[font.rs:face_looks_sane]` — a face is only read once `num_glyphs`, `units_per_EM`, the ascender and the descender all land in ranges a real face uses; a refusal is the bitmap font, never a wrong read.
- `[icons.rs:decode_png]` — bit depth 8 and no interlacing, and anything else is `None`; the decoder refuses rather than guesses.
- `[icons.rs:Icon::from_rgba]` — the scale-down is a coverage-weighted average, so a transparent pixel cannot darken the icon's colour.
- `[decode.rs:typed_key]` — a printable key is what `XLookupString` spells, not the unshifted keysym: `Shift+.` must be `>` or every `>` command (settings, menu, preview) is unreachable. Control and Alt keep the keysym path.
- `[decode.rs:enter_of]` — Return is `Enter`, Shift+Return is `ShiftEnter`, Control+Return is `CtrlEnter`, Alt+Return is `AltEnter`, and Ctrl+Alt+Return answers `None`. `typed_key` takes `shift` for this and reads Return before the text path.
- `[decode.rs:key_of]` — control letters are actions before characters; a modifier keysym answers `None`; Ctrl+Return answers `None`. Ctrl+A and Ctrl+E are the caret's home and end, and Ctrl with Left, Right, Up or Down is the caret's walk by words and the history's walk (`[types.rs:Key]`'s `CtrlUp`, `CtrlDown`). Ctrl+Home and Ctrl+End are `CtrlHome`/`CtrlEnd` — the selection to the first/last row of the list (I11), where Home/End alone are the caret's.
- `[render.rs:Renderer]`'s caret is where the model's is: the width of the text up to `View.caret`, and not the width of the whole field (and hidden while `Mode::NewTab` owns the keyboard). It used to stand after the last character whatever the model said, so Left and Right moved nothing a user could see move.
- `[render.rs:Renderer]`'s mark is on `View.selected` among `View.rows`, and those rows are the window's own: the model took `View.top` off the list before it made the view. `top` used to be skipped a second time, so a list that had scrolled lost its first rows and the mark with them.
- `[decode.rs:key_of]` answers `XK_F1` as `[types.rs:Key]`'s `F1`, plus `CtrlComma` (`Ctrl+,`), `CtrlShiftT`, `CtrlShiftC`, `CtrlAltC`, `AltDigit(1..=9)`, `ShiftUp`, `ShiftDown`, `CtrlEnter`, `ShiftEnter`, `AltEnter`, `CtrlSpace`, `AltM`, and `AltP`. `[types.rs:View]` carries `preview_split`, `preview_query`, `mode_badge`, `meta_line`, `calc_banner`, `panel_swatches`, and `marked_count`. `[render.rs:Renderer]` expands `field_layout`, `draw`, `star_box`, and `index_at` dynamically across up to 6 logical `\n` lines via `input_lines_of` and `split_lines`, draws `View.ghost` completion, `1`–`9` row badges, marked-row left bars, inline calc banner, mode/marked pills, modal panel slicing from `View.panel_top` with optional accent swatches, `Mode::Palette`, and split/overlay scrollable previews highlighted via `rgy_launcher::highlight::highlight_line`.
- `[window.rs]` handles Xdnd (`XdndAware`, `XdndPosition`, `XdndDrop`, `SelectionNotify`) to emit `[types.rs:Event::DropPath]` (single URI) or `[types.rs:Event::DropPaths]` (multiple URIs) for dropped files/folders, `[window.rs:right_click_event]` emits `[types.rs:Mouse::RowContext]` outside the field, and `[tray.rs:Tray]` exposes the Search, Settings, and Quit tray menu actions (`Event::OpenSettingsJson` lives in the settings panel).
- `[types.rs:Mouse]` — what the user did with the pointer, the place in the **model's units** (the server counts in device pixels and the zoom divides them). `[window.rs:fn mouse_event]` is the pure decision for a press on the launcher's own window: X reports every press and has no double click, so the second press of button 1 within `[window.rs:const DOUBLE_CLICK_MS]` (400 — between X's own default of 200 and Windows' 500, and the resource is not read) and `[window.rs:const DOUBLE_CLICK_SLACK]` pixels is a double click, a third press starts over, and the server's clock wrapping is never a double click; buttons 4 and 5 are a notch of the wheel, down the list for a turn away from the user; any other button is nobody's.
- `[types.rs:Mouse::CasPlotDrag]`, `[types.rs:Mouse::CasPlotZoom]`,
  `[types.rs:Mouse::CasPlotResize]`, `[types.rs:Mouse::CasPlotExpandToggle]`,
  `[types.rs:Mouse::CasPlotCopy]`, `[types.rs:Mouse::CasPlotReset]`, `[types.rs:Key::AltG]` — the CAS plot's
  pointer, in the model's units like the list's: a press that lands inside the
  canvas (`[render.rs:Renderer::calc_plot_canvas_rect]`) and moves is a drag,
  which pans a 2D plot and orbits a 3D surface (`dx_px`, `dy_px` and the canvas
  it was measured in); a notch of the wheel over the canvas is a zoom **about
  the point under the pointer**, so it carries the permille `(fx_pm, fy_pm)` of
  that point rather than a factor; a press on the resize grip bar below the
  canvas (`[render.rs:Renderer::calc_plot_divider_at]`) is a `CasPlotResize`
  whose `height` is the plot's new height in the model's units (pulling down
  expands, pushing up shrinks), and a double click on that bottom grip bar
  (`DOUBLE_CLICK_MS`/`DOUBLE_CLICK_SLACK`) is `CasPlotExpandToggle`; a double click inside
  the canvas — the same `DOUBLE_CLICK_MS`/`DOUBLE_CLICK_SLACK` rule the rows
  use — is `CasPlotReset`, which puts pan, zoom and the orbit back to the plot's
  own view; a press on the copy button
  (`[render.rs:Renderer::calc_plot_copy_at]`) is `CasPlotCopy` (PNG, or SVG
  with `Shift`); a press on the expand/collapse button at the plot's corner
  (`[render.rs:Renderer::calc_plot_expand_at]`) or `Alt+G` toggles the expanded
  height. The picture is `[render.rs:Renderer]`'s, from the model's `CalcPlot`
  and its `PlotViewState`, so the two faces draw one plot.
- `[window.rs:plot_canvas_painted]`, `[types.rs:Event::PlotCanvas]` — the
  **picture** says how large the plot's canvas is
  (`[render.rs:Renderer::calc_plot_size]`, in the model's units) and the model
  is told only when its answer moved, because the zoom and the drag are
  measured against it: a canvas the model only guessed would zoom about the
  wrong point, and a message per frame would be a message per frame. Nothing is
  written here and nothing waits: the plot's export and its clipboard copy are
  the host's (`/cas-plot-export`, `/cas-plot-copy`), and the host does them off
  this thread — the window draws the picture and hands the bytes to it.
- `[window.rs:scale_of]` — the screen's own scale times the user's zoom: both say how big a model unit is on the glass, and the window multiplies them once, the same rule the Windows window keeps. The zoom is clamped to the range the panel offers, so a file that carries a number outside it is drawn at the nearest scale that exists.
- `[window.rs:Window::resize]` — the numbers are the **model's own** (the units of a 96-DPI screen) and the window is in device pixels: the window multiplies them by its scale, and the picture is drawn at that size. The picture is laid out in the model's units and the surface is the model's size at the scale, and the two are the same picture.
- `[render.rs:Renderer]` — the picture is the model's own drawing at the renderer's scale: the padding, the rows and the radius are the model's numbers whichever way the picture is drawn, and the zoom is what makes them bigger on the glass. The faces are made again when the zoom changes, because a font is a size in device pixels and the size of the old zoom is not the size of this one.
- `[raster.rs:Surface]` — the size is in device pixels and the drawing is in the **model's units**: the far edge of every shape is converted on its own, so two shapes that touch in the model touch in the picture and no row of it is left out.
- `[window.rs:fn focus_out_hides]` — a `FocusOut` for an ordinary reason (`NOTIFY_NORMAL`) on a window that is up is the user going somewhere else, and the pump answers it with `Event::Toggle`, as the Windows pump answers `WM_ACTIVATEAPP`. A focus a grab moved is not the user's doing (the hotkey's own grab), and the focus the window gives up when it goes down arrives after `visible` is false. The window selects `[keys.rs:FocusChangeMask]` for it.
- `[render.rs:Renderer]` draws a name that does not fit the way the model says (`rgy_launcher::elide`): cut in its middle, measured with the strong face, and run by run in the matched and the text colour. The matched characters used to be drawn on top of the whole name; they are their own runs now, so a match in the part that was cut is not drawn over the ellipsis. The picture of a long name is the picture of the name with its middle gone, glyph for glyph, and a test holds it to that.
- `[render.rs:Renderer]`'s selected band and marked bar are the model's
  shape (`rgy_launcher::layout::SELECTION_INSET`, `SELECTION_RADIUS`),
  inset and rounded the same as the Windows face draws them.
- `[render.rs:Renderer]` draws the list's scrollbar after the row loop,
  only when no panel is open and the answer is longer than the screen:
  the track hugs the list's right edge (5 units in) and starts 4 units
  below the list's top; the thumb is
  `rgy_launcher::layout::scrollbar_thumb`'s answer — the one rule both
  faces draw, so a bar over a list that fits is drawn by neither.
- `[render.rs:Renderer::draw_preview_in]` takes the `Layout` and draws the
  preview's lines at `layout.preview_line_height` — the model's pitch, the
  same number the pane's height was computed from and the Windows face
  draws with. A pitch of the font's own leaves the pane a quarter empty.
- `[geometry.rs:spot_on]` — the window never falls outside the work area; `clamp_anchor` pins an anchor to 0..1000.
- `[mark.rs:magnifier]` — the lens is a ring and the mark is the accent's blue; the same bytes the Windows tray uses.
- `[sole.rs:socket_name]` — an abstract name on Linux, a `/tmp` path on FreeBSD; both carry the uid and a hash of the session's display so two sessions never collide. The display is `WAYLAND_DISPLAY` first (`wayland:<name>`) when the session is Wayland — **with or without XWayland's `DISPLAY`** — else `DISPLAY`, else `:0` (`[sole.rs:fn pick_display]`): keying on `DISPLAY` first made a launcher started without it (a compositor binding, a systemd unit, XWayland off) form a different name and become a second resident launcher with a second binding (W8). A test holds the same Wayland session to one name either way.
- `[hotkey.rs:Hook::drop]` + `[gui.rs:rearm]` — a settings change drops the armed grab and installs the new one in the same process. Measured under openbox on FreeBSD 15.1: `combo ctrl+space` -> `double alt 400` changed at runtime; the old chord stopped toggling the hidden window and the new double tap showed it.
- `[hotkey.rs:on_key_press]` — passive root grabs are replayed with `XAllowEvents(ReplayKeyboard)` so the user's Control still works.
- `[actions.rs:serve_selection_request]` — the launcher owns CLIPBOARD until another client takes it; every request is answered.
- `[x.rs:sample_root_region]` samples root-window backdrop pixels before showing (`XGetImage` guarded by `XSetErrorHandler`); `[window.rs:Window]` exposes `sample_backdrop`, `set_backdrop_sampling`, and `Event::Backdrop`, `[decode.rs:key_of]` decodes `ShiftTab` (`XK_ISO_Left_Tab`) and `CtrlF`, `[types.rs:Mouse]` adds `SettingsTab`, `SettingsFilter`, and `BackdropBanner`, `[render.rs:Renderer::settings_filter_at]` hit-tests the filter pill, and `[render.rs:Renderer]` renders horizontally scrolled settings category tabs, filter pill, description status line, `RowVisual` controls, backdrop suggestion banner, and `non_color_cues` (4px selection bar, matched-character pixel underlines, and focus outline).
- `[wayland_wire.rs:WlConn]`, `[xkb.rs:Xkb]`, `[wayland_win.rs:WlWindow]` — native zero-dependency Wayland window backend sharing `[render.rs:Renderer]`, `[tray.rs:Tray]`, `[sole.rs]`, `[geometry.rs]`, `[decode.rs]`, and `[types.rs]`: `[window.rs:Window]` dispatches between `Wayland` and `X11` (`RGY_BACKEND=auto|wayland|x11`, preferring native Wayland when `WAYLAND_DISPLAY` is set and falling back to X11/XWayland on `auto`). Uses `zwlr_layer_shell_v1` (overlay layer, exclusive keyboard, `exclusive_zone = -1`) with an `xdg_wm_base` fallback, `wl_shm` `ARGB8888` double-buffering via `memfd_create`/`shm_open` with premultiplied alpha, `wp_fractional_scale_manager_v1` + `wp_viewporter`, `wp_cursor_shape_manager_v1`, `dlopen("libxkbcommon.so.0")` key translation with repeat timer, and `wl_data_device_manager` clipboard ownership and `text/uri-list` drag-and-drop (reading clipboard text via `wl-paste --no-newline` in `[actions.rs:wayland_paste_text]`). `[session.rs:available]` accepts pure Wayland sessions without `DISPLAY`.
- `[dbus.rs:Connection]`, `[sni.rs:SniTray]`, `[tray.rs:Tray]`, `[portal.rs:connect_and_run_session]`, `[portal_trigger.rs:xdg_trigger]`, `[portal_trigger.rs:qt_key_sequence]` — zero-dependency D-Bus session-bus client powering both the freedesktop StatusNotifierItem + `com.canonical.dbusmenu` tray (`rgy` disabled title, `Search`, `Settings`, `Edit settings.json`, `Quit`) and the persistent `org.freedesktop.portal.GlobalShortcuts` + `org.kde.KGlobalAccel` shortcut clients. `[tray.rs:Tray::new]` prefers SNI on both Wayland and X11 (preventing KDE X11's `xembedsniproxy` from swallowing XEmbed icons, falling back to XEmbed when no D-Bus session bus is reachable). `[dbus.rs:Connection::wait_for_reply]` stashes concurrent incoming `METHOD_CALL` and `SIGNAL` messages in `pending` so early `Properties.GetAll` requests and `Request.Response` signals are never dropped, and `[wayland_win.rs:WlWindow::show]` consumes incoming `XDG_ACTIVATION_TOKEN` values from SNI, the `GlobalShortcuts` portal, and `[sole.rs:ask_the_running_one_to_toggle]` via `xdg_activation_v1::activate`.

- `[dbus.rs:TX_CAP]`, `[dbus.rs:WAIT_MS]` — a tray answer is written whole or not at all. The `GetAll` reply carries about 17 kB (two icon pixmaps at three sizes, in 126 languages), and the buffer that held 4 kB made a tray that was listed and answered nothing. Measured 2026-12-26 on a real `dbus-daemon`: 0 of the bar's 4 questions before, 4 of 4 after. Every wait on the bus has a deadline — the handshake, the hello, the write (`[dbus.rs:ready_by]`, `[dbus.rs:write_all_by]`, `[dbus.rs:read_line_by]`) — and a bus that says nothing is given up in two seconds: the window's first frame came after 2.1 s through silence, and never before.
- `[sole.rs:peer_is_us]`, `[sole.rs:READ_BUDGET_MS]` — a second start asks the socket who holds it and reads the answer for at most 250 ms. Measured 2026-12-26: a socket that took the question and answered nothing held the window's thread 3.92 s; 0.28 s after.
- `[session.rs:closed_one]`, `[window.rs:the_display]` — the session probe opens a display and closes it, and a server whose last client left resets itself; the window asks again for its display for up to `[window.rs:OPEN_AGAIN_MS]` when the probe closed one. Measured 2026-12-26, as the only client of a private server under load: 3 starts in 6 said "the X display could not be opened" before, 8 in 8 were answered after.
- `[actions.rs:in_folder_arguments]`, `[actions.rs:open_terminal_with]` — the terminal is told its folder in its own words (`alacritty --working-directory`, `kitty --directory=`, foot `--working-directory=`, `wezterm start --cwd`, `konsole --workdir`), read from `$TERMINAL` or the first the machine has.
- `[actions.rs:ToRun]` — a program is started by `fork`, `setsid`, `chdir` and `execve`, with the argv and the environment made before the fork (`[x.rs:execve]`, `[x.rs:environ]`); a program that is nowhere is said so (`[actions.rs:where_to_look]`).
- `[actions.rs:wayland_copy_fallback]` — the window's thread waits for nobody. `[actions.rs:copy_through]` is `[actions.rs:ToRun]`'s shape: the launcher forks a middle child and waits only for it, the middle forks the writer and leaves at once, and the writer feeds `wl-copy` through a pipe. It used to wait for the writer, and the writer waited for the reader: a pipe holds 64 KiB, and past that a reader that did not read held the window for good. Measured on Linux on 2026-12-26 with a stand-in `wl-copy` that never read: 17 bytes came back in 0.7 ms, and 256 KiB never came back (the probe was killed at 25 s); 0.6 ms after, through the same probe. Three rules hold it: the writer's end of the pipe is non-blocking (`fcntl` on the one descriptor — `pipe2`'s flag would reach the reader's blocking stdin too), so a write returns as soon as the pipe is full and the deadline holds however large the bytes are (one byte per write measured 0.59 s for 300,000 bytes, and the writer's own pace would have cut a large copy against its `[actions.rs:WRITER_PATIENCE_MS]`; 0.02 s after); the writer offers its bytes for that patience only, and a reader that reads nothing gets nothing; and the program, its places, the argv and the environment are made before the first fork and the reader `execve`s them — `execvp` between a fork and an exec is not async-signal-safe. Five tests hold it with stand-ins (never reads, reads every byte, stalls past the patience, is nowhere, a 4 MiB copy).
- `[actions.rs:read_property]`, `[actions.rs:Property]`, `[actions.rs:the_property]` — a selection's property is read by its type and format, and one that comes in pieces is refused rather than half-read.
- `[icons.rs:read_file]` — opened without waiting: a FIFO under an icon's name held the read for ever; 0.01 s after.
- `[raster.rs:Surface::blend_mask]` — a mask cut off at the left or the top keeps its own columns and rows.
- `[wayland_win.rs:WlWindow]` — a window that got no `configure` by its deadline is not marked configured (xdg-shell `unconfigured_buffer`), and the selection the compositor already sent is kept for the paste (`[runtime.rs:set_wayland_paste_cache]`). Both read from the protocol's text and unit-tested; neither was driven against a compositor.
- `[runtime.rs:WAYLAND_ACTIVATION_TOKEN]` is one for the process, and so is the paste cache beside it: every test that sets, takes or empties them takes one turn (`[runtime.rs:tests::the_turn]`, poisoned or not), and a test clears the runtime only through `[runtime.rs:tests::clear_in_a_test]` — `clear` empties both. Measured 2026-12-26: with the hotkey test's clear and the missing-program test's `spawn` (`[actions.rs:spawn]`, which takes the token before it says the program is nowhere) off the turn, the whole suite failed three tests on one run and none on another.
## Side Effects
- `[x.rs:XOpenDisplay]`, `[x.rs:XCreateWindow]`, `[x.rs:XCreateImage]`, `[x.rs:XPutImage]`, `[x.rs:XLookupString]`, `[x.rs:XFillRectangles]`, `[x.rs:XGrabKey]`, `[x.rs:XSetSelectionOwner]`, `[x.rs:XConvertSelection]`, `[x.rs:XSendEvent]` — the X11 platform calls, each a runtime-resolved wrapper.
- `[x.rs:pipe2]`, `[x.rs:poll]`, `[x.rs:fork]`, `[x.rs:execvp]`, `[x.rs:socket]`, `[x.rs:bind]`, `[x.rs:unlink]`, `[x.rs:open]`, `[x.rs:read]`, `[x.rs:malloc]`, `[x.rs:free]` — the libc calls; `unlink` is FreeBSD's stale-socket cleanup, and `open`/`read` are how an icon file is read.
- `[font.rs:dlopen]` — `libfreetype.so.6`, resolved once; a machine without it keeps the bitmap font. `[icons.rs:read_file]` — reads a theme PNG, capped at 512 KiB.
- `[tray.rs:Tray::new]` — docks the icon and draws it; `[hotkey.rs:Hook::install]` — takes a global key grab; `[sole.rs:Sole::take]` — binds the session's socket; `[actions.rs:open]` — starts `xdg-open` in a detached process; `[window.rs:Window::repaint]` — one `XPutImage` per frame.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`