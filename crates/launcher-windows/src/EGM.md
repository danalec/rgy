# crates/launcher-windows/src

## Overview
The library sources of `rgy-launcher-windows`: the launcher's floating
Win32 overlay, drawn with GDI. The crate root declares `#![no_std]` followed
by `#![cfg(windows)]` — the `no_std` attribute comes first so an emptied crate
still declares `no_std` — and off Windows the crate is empty. The Win32 calls
are hand-written in `win.rs`; there is no `windows` crate in the tree. The
only dependency is `rgy-launcher`, the model. The manifest declares no
`std` feature.

## Interface
- `[lib.rs:no_std]` — `#![no_std]`, then `#![cfg(windows)]`, then
  `extern crate alloc`.
- `[lib.rs:pub mod actions]`, `[lib.rs:pub mod combo]`,
  `[lib.rs:pub mod hook]`, `[lib.rs:pub mod paint]`,
  `[lib.rs:pub mod session]`, `[lib.rs:pub mod sole]`,
  `[lib.rs:pub mod window]`, `[lib.rs:mod tray]`, `[lib.rs:mod win]`.
- `[lib.rs:pub use sole::{Sole, Taken}]`,
  `[lib.rs:pub use window::{Awareness, Compositor, Event, Key, View, Window}]`.
- `[lib.rs:session_available]`, `[lib.rs:put_the_console_away]` — the two free
  functions.
- `[window.rs:Window]`, `[window.rs:Key]` (including `Key::RawCombo { modifiers, key }` for physical hotkey capture), `[window.rs:Mouse]` (including `Mouse::{QuickSettings, QuickMode}`), `[window.rs:Event]`,
  `[window.rs:View]`, `[window.rs:Compositor]`, `[window.rs:Awareness]`,
  `[window.rs:WM_TOGGLE]`, `[window.rs:WM_SHOW]`, `[window.rs:WM_WAKE]`,
  `[window.rs:wake]` — the window surface (`Key::CtrlPlus` / `Key::CtrlMinus` / `Key::CtrlZero` and `Mouse::ZoomWheel` drive zoom; `View` carries `latency_display`, `spark_style`, and `corners`; `[window.rs:region_radius]` / `[window.rs:Window::apply_region]` clears the outer `HRGN` via `SetWindowRgn(hwnd, NULL, 1)` when `CornerStyle::Sharp` is active, alongside `DWMWCP_DONOTROUND`).
- `[paint.rs:OverlayState]`, `[paint.rs:paint]`, `[paint.rs:paint_with_overlay]`, `[paint.rs:hover_new_tab_rect]`, `[paint.rs:hover_settings_rect]`, `[paint.rs:hover_mode_rect]`, `[paint.rs:draw_calc_pane]`, `[paint.rs:calc_index_at]` — transient pointer hover, `Ctrl+Alt` edge-resize HUD overlay, transient `Ctrl+Alt` + hover quick-action pills (`+` when `< 2` tabs, `SET`, and active mode initial `N`/`G`/`S`/`H`) with inline hover tooltips (`text::quick_pill_tooltip`), `Preview::status_badge` in `[paint.rs:draw_preview]`, and the two-column RGXY Calculator preview pane with paired `active_line` highlight and selectable results text box (`View::calc_pane`, `Mouse::{CalcResult, CalcResultDrag, CalcResultDoubleClick, CalcResultTripleClick}`).
- `[hook.rs:Hook]`, `[hook.rs:install]`, `[hook.rs:hook_proc]` — the low-level
  keyboard hook.
- `[sole.rs:Sole]`, `[sole.rs:Taken]`, `[combo.rs:Combo]`,
  `[actions.rs:open]`, `[actions.rs:reveal]`, `[actions.rs:copy_path]`, `[actions.rs:copy_text]`,
  `[actions.rs:paste_text]`, `[session.rs:available]`,
  `[paint.rs:Colours]`, `[paint.rs:Fonts]`, `[paint.rs:Icons]`,
  `[tray.rs:Tray]`.
- `[win.rs:HWND]`, `[win.rs:RECT]`, `[win.rs:MSG]`, `[win.rs:WNDCLASSEXW]`,
  `[win.rs:WM_TIMER]`, `[win.rs:CloseHandle]`, `[win.rs:GetLastError]` —
  hand-declared Win32 types, constants and calls. The console's own calls
  (`[win.rs:GetConsoleWindow]`, `[win.rs:GetConsoleProcessList]`) and the
  constants only its tests pin are `#[cfg(test)]`: the mechanism lives in
  the engine, and this crate carries no second copy of it in its product
  build.

- `[lib.rs:pub mod placement]` with `[placement.rs:Anchor]`,
  `[placement.rs:Placements]`, `[placement.rs:ANCHOR_SCALE]`;
  `[window.rs:set_placements]`, `[window.rs:on_placements_changed]` — the
  places the window was dragged to, by monitor. The crate stores nothing: the
  host loads and saves them.

## Invariants
- `[window.rs:is_on_grip]` — only the grip (`[placement.rs:on_grip]`, in the
  padding above the query field) answers `WM_NCHITTEST` with `HTCAPTION`; the
  platform's move loop drags, and `[paint.rs:grip]` marks it in the theme's
  dim colour over the picture.
- `[window.rs:translate_key]` — Ctrl+A and Ctrl+E are the caret's home and end, and Ctrl with Left, Right, Up or Down is the caret's walk by words and the history's walk (`[window.rs:Key]`'s `CtrlA`, `CtrlE`, `CtrlLeft`, `CtrlRight`, `CtrlUp`, `CtrlDown`); alone, the letters are nothing the field sees and the arrows are one step and one row. The same keys on the same virtual keys as the other Control letters.
- `[paint.rs:model_of]` — the actions column takes its room only in `Mode::Menu`, the one question `App::layout` asks; the two answer it the same way or the column is drawn over the names. While the user types the names have the whole width.
- `[window.rs:translate_key]` answers F1 as `[window.rs:Key]`'s `F1` (`VK_F1`), plus `CtrlComma` (`Ctrl+,`), `CtrlShiftT` (`Ctrl+Shift+T`), `CtrlShiftC` (`Ctrl+Shift+C`), `CtrlAltC` (`Ctrl+Alt+C`), `AltDigit(1..=9)`, `ShiftUp`, `ShiftDown`, `CtrlEnter`, `ShiftEnter`, `AltEnter`, `CtrlSpace`, `AltM`, and `AltP`. `[paint.rs:model_of]` sizes `input_height` dynamically via `rgy_launcher::layout::input_lines_of(&view.query)` (1..=6 lines) and `[paint.rs:paint]` renders wrapped/scrolled logical `\n` lines with per-line selection and caret. `[window.rs:View]` carries `preview_split`, `preview_query`, `mode_badge`, `meta_line`, `calc_banner`, `panel_swatches`, and `marked_count`. `[paint.rs:draw_settings]` draws modal panels (`Settings`, `Help`, `NewTab`, `Context`, `Palette`) sliced from `View.panel_top` with optional accent swatches; `[paint.rs:draw_row]` draws dim `1`–`9` badges and marked-row left bars; `[paint.rs:paint]` draws dim `View.ghost`, calc banner, mode/marked pills, and side-by-side split preview; `[paint.rs:draw_preview]` renders line numbers, `rgy_launcher::highlight::highlight_line` syntax/match highlighting, and `Preview::scroll`.
- `[window.rs:Mouse]` — what the user did with the pointer, the place in the model's units. `[window.rs:fn mouse_event]` turns `WM_LBUTTONDOWN`/`WM_LBUTTONDBLCLK` into click/double-click, `WM_RBUTTONDOWN` into `Mouse::RowContext` on result rows (or `Mouse::Context` on field), and `WM_DROPFILES` into `Event::DropPath(String)` or multi-file `Event::DropPaths(Vec<String>)` (`DragAcceptFiles`). `[tray.rs:Tray]` exposes the Search, Settings, and Quit tray menu actions (`Event::OpenSettingsJson` lives in the settings panel).
- `[window.rs:Mouse::CasPlotDrag]`, `[window.rs:Mouse::CasPlotZoom]`,
  `[window.rs:Mouse::CasPlotResize]`, `[window.rs:Mouse::CasPlotExpandToggle]`,
  `[window.rs:Mouse::CasPlotCopy]`, `[window.rs:Mouse::CasPlotReset]`, `[window.rs:Key::AltG]` — the plot's
  pointer, in the model's units like every other one: a drag inside the canvas
  is a pan in 2D and an orbit in 3D (`dx_px`, `dy_px` and the canvas it was
  measured in, so the model converts pixels to the range); the wheel is a zoom
  **about the point under the pointer**, which is why it carries the permille
  `(fx_pm, fy_pm)` of that point inside the canvas rather than a factor; a drag
  on the divider above the canvas sets the plot's height (`64..=480` logical
  units); a double click inside the canvas is `CasPlotReset`, which puts pan,
  zoom and the 3D orbit back to the plot's own view; the copy button at the
  plot's corner (tooltip `rgy_launcher::text::cas_plot_copy_tooltip`) emits
  `CasPlotCopy` (PNG, or SVG with `Shift`); and `Alt+G` — or the
  expand/collapse button at the plot's corner, whose tooltip is
  `rgy_launcher::text::cas_plot_expand_tooltip` — toggles the expanded height.
  The crate draws the plot and says what the pointer did; the picture it draws
  is `[paint.rs:draw_calc_pane]`'s, from the model's `CalcPlot` and its
  `PlotViewState`, so the two faces' plots are one rule.
- `[window.rs:plot_canvas_painted]`, `[window.rs:painted_plot_canvas]`,
  `[window.rs:Event::PlotCanvas]` — the **picture** says how large the plot's
  canvas is (`[paint.rs:draw_calc_pane]` records the rect it drew in
  `Field::calc_plot_canvas_rect`, in device pixels at the window's scale) and
  the model is told only when its answer moved: a wheel or a drag
  measured against a canvas the model only guessed would zoom about the wrong
  point. Nothing is written here, and nothing waits: the plot's export and its
  clipboard copy are the host's (`/cas-plot-export`, `/cas-plot-copy`), and the
  host does them off this thread.
- `[paint.rs:plot_gpu_frame]` — when the model carries a GPU-rendered frame
  (`CalcSheet::plot_gpu_frame`, `calc.plot_gpu` on and a context available), it
  is placed **only** in the size of the canvas the picture painted: a frame of
  another size would be a picture stretched over the grid it was computed for,
  and `a_gpu_frame_is_placed_only_in_the_size_of_the_canvas_the_picture_painted`
  is the test that holds it. Without a frame the pane draws the CPU raster, so
  the plot is there either way.
- `[paint.rs:draw_row]` draws a name that does not fit the way the model says (`rgy_launcher::elide`): cut in its middle, measured with the row's own face in the context, and in runs of matched and unmatched characters — the marks of the characters that are left and none on the ellipsis. The picture decides nothing about the cut: a cut decided in each picture would be a cut the two could disagree about. The picture of a long name is the picture of the name with its middle gone, glyph for glyph, and a test holds it to that.
- `[paint.rs:draw_row]`'s selected band and marked bar are the model's shape
  (`rgy_launcher::layout::SELECTION_INSET`, `SELECTION_RADIUS`): inset from
  the list's edges and rounded, the same on both faces, drawn by
  `[paint.rs:fill_round_rect]` with the stock `DC_BRUSH` and the null pen
  (`[win.rs:NULL_PEN]`, `[win.rs:RoundRect]` — the platform's arc is twice
  the model's radius). The accent bar is the selection's own edge within
  the band, and the marked bar is shaped the same way.
- `[paint.rs:paint]` draws the list's scrollbar **after** the row loop and
  only when no modal panel is open (`panel_of(view).is_none()`): the track
  hugs the window's right edge (`px(scale, 5)` in) and starts
  `px(scale, 4)` below `[layout.rs:Layout::list_top]`; the thumb is
  `rgy_launcher::layout::scrollbar_thumb`'s answer, the one rule both faces
  draw. A bar over a list that fits is a bar that says nothing, so a
  fitting answer draws none.
- `[paint.rs:draw_settings]` gives a settings value **measured room**, not a
  character count: the label keeps its own measured width (`label_width`)
  and the value takes the rest, each ellipsised by the drawer when the
  window is truly narrow. A fixed character cap killed the value in a wide
  window too.
- `[window.rs:finish_drag]` runs from the pump after `WM_EXITSIZEMOVE`, and
  tells the host only when the window moved. `WM_DPICHANGED` is swallowed: the
  scale is followed after the drag and on placing. The move loop dispatches to
  the window procedure, so posted private messages and keys sent during a drag
  are not seen by the pump.
- `[window.rs:place]` uses the target monitor's saved anchor, else the
  configured one (`[window.rs:spot_on]`). `[placement.rs:restore]` keeps the
  whole window inside the work area, moving a low one up.
- `[window.rs:forget_placement]` — a double click on the grip, or a view with a
  new configured anchor while the window is visible, drops the current
  monitor's saved place.
- `[placement.rs:monitor_key]` — the monitor's device interface path
  (`EnumDisplayDevicesW`), lowercased, chosen independently of enumeration
  order; `device:<name>` only when there is no path.
- `[paint.rs:paint]` draws the caret over an **empty** field too (except while
  `Mode::NewTab` owns the keyboard, when the main field caret is hidden): two
  device pixels at the field's left edge, where the first character goes, with
  the placeholder after it. The field has the keyboard whenever the window is up,
  and a picture that holds the placeholder and no caret is what an unfocused
  field looks like. It is held on the surface the picture is drawn on
  (`the_caret_is_drawn_over_an_empty_field`), because a capture of this
  host's screen does not carry the window.
- `[lib.rs:no_std]` — `#![no_std]` is declared **before** `#![cfg(windows)]`;
  a crate-level `cfg` that empties the crate would otherwise leave it with no
  `no_std` to declare.
- `[lib.rs:the_console_is_the_launcher_s_own]` — one process attached means
  the console is the launcher's own; zero is the call's refusal, two or more
  means a console somebody else is typing in.
- `[win.rs:WM_TIMER]` — `0x0113`, the platform's timer message.
- `[win.rs:GetLastError]` — the error code is read where the call is; the
  wrappers return the code so a caller cannot read it too late.
- `[session.rs:available]` — a session has a desktop only when the platform
  says so; the question is asked before the window is built.

## Side Effects
- `[win.rs:CloseHandle]` — a Win32 platform call declared by hand in an
  `unsafe extern "system"` block. The console's calls
  (`[win.rs:GetConsoleWindow]`, `[win.rs:GetConsoleProcessList]`) are
  declared the same way and are `#[cfg(test)]`: the engine owns the
  mechanism.
- `[lib.rs:put_the_console_away]` — DELEGATES to the engine, which owns
  the mechanism now: the daemon gives its console back for the same reason
  and in the same way, and two copies of the rule would be two rules.
- `[lib.rs:put_the_console_away]` — opens the `NUL` device, redirects the
  standard streams and gives the console back.
- `[hook.rs:install]` — installs a low-level keyboard hook
  (`WH_KEYBOARD_LL`); `[window.rs:Window]` — creates and composites a layered
  Win32 window.
- `[actions.rs:open]`, `[actions.rs:reveal]` — shell-execute a path;
  `[actions.rs:copy_path]` — writes to the clipboard.
- `[tray.rs:Tray]` — a notification-area icon. `[tray.rs:fn menu_items]` —
  the menu the right button opens: the first line is the product's name
  (`rgy_launcher::text::Text`'s `tray_title`), grayed and disabled — a
  title, not a command, and `TrackPopupMenu` never answers a disabled item
  — then the three commands: Search, Settings, Quit (`Setting::OpenSettingsJson` handles `settings.json` in the panel). `[tray.rs:Tray::menu]` answers the ids 1..3.
- `[window.rs:Window::taskbar_was_made]` — the shell's `TaskbarCreated`
  broadcast is registered at the window's birth **whether or not the icon
  was taken**: a start that beats the taskbar to the screen has its icon
  refused, and the broadcast is the moment the refusal is undone. The
  broadcast is **sent**, not posted, so `[window.rs:is_taskbar_created]`
  recognises it in the window procedure, which keeps a flag the pump
  answers (the tray is the window's, not the state's). With an icon, it is
  put back (`[tray.rs:Tray::restore]`); without one, the creation is tried
  again in the window's own language and `tray_error` is cleared when the
  shell takes it. A handler in the pump's dispatch alone would never fire:
  a sent message never comes out of the queue.
- `[window.rs:Window]` exposes `ShiftTab`, `CtrlF`, `Mouse::SettingsTab`, `Mouse::SettingsFilter`, `Mouse::BackdropBanner`, `Event::Backdrop`, `sample_backdrop`, `set_backdrop_sampling`, and `deliver_with_backdrop` (sampling screen pixels behind the bar via `GetDC`, `CreateDIBSection`, and `StretchBlt` before showing). `[paint.rs:Field]` tracks hit rectangles for scrolled category tabs, the filter pill, and the adaptive backdrop banner, while rendering settings category tabs, filter pill, description status line, `RowVisual` switches/sliders/swatches, and `non_color_cues` (4px selection bar and matched-character underlines).

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
