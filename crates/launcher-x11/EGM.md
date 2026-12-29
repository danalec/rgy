# crates/launcher-x11

## Overview

The `rgy-launcher-x11` crate: the launcher's floating X11 overlay and its
XEmbed system-tray icon, drawn in pure Rust with no toolkit and no runtime.
Its manifest names the package `rgy-launcher-x11` (edition 2024) and declares
exactly one dependency, `rgy-launcher` (the model). **One X11 backend serves
Linux and FreeBSD**: both desktops speak X11, so the bodies are gated
`#[cfg(any(target_os = "linux", target_os = "freebsd"))]` rather than copied
into a second crate. All Xlib and libc calls are hand-written in
[src](./src/EGM.md)'s `x.rs` seam; Xlib is resolved at runtime with
`dlopen("libX11.so.6")` + `dlsym`, so no target needs a `libX11.so`
development symlink at build time and a machine without X11 falls back to the
terminal interface. It exports the SAME interface as the Windows backend —
`Window`, `Event`, `Key`, `View`, `Control`, `Hook`, `Combo`, `Sole`, `Taken`,
`actions`, `session_available` — so `bins/rgxy`'s window driver is one
driver reached through `src/platform.rs`.

**The picture is drawn at the scale the screen and the user make together.**
X11 reports pixels and has no scale of its own, so the scale is the user's
zoom: the model's own drawing is laid out in the model's units and the
window, the fonts and the icons grow together with it, the same rule the
Windows backend keeps.

The crate is `no_std` + `alloc`. Unlike the Windows backend it does NOT empty
itself off its two hosts with a crate-level `cfg`: the decisions that need no
display (the vocabulary, the keysym decoder, the geometry, the icon's pixels)
are un-gated modules with tests that run on every host; only the bodies that
call Xlib are behind the shared `cfg`.

The kernels differ in a handful of libc facts, and those differences live in
`x.rs` and `sole.rs` only: `O_NONBLOCK`, `O_CLOEXEC`, `SOCK_CLOEXEC`,
`SOCK_NONBLOCK` and `SIGCHLD` have FreeBSD values, and FreeBSD's
`sockaddr_un` has a length byte, a one-byte family and a 104-byte path —
and **no abstract Unix sockets**, so the single-instance claim uses a
filesystem socket in `/tmp` there.

## Subdirectories & Boundaries
- [src](./src/EGM.md) — the seam, the window and its renderer, the tray, the hotkey, the single-instance guard, the session check and the actions.

## Interface
- `[Cargo.toml:package.name]` — `rgy-launcher-x11`; one dependency (`rgy-launcher`), no `[features]` stanza.
- `[lib.rs:pub use window::{Awareness, Compositor, Event, Key, View, Window}]`, `[lib.rs:pub use sole::{Sole, Taken}]`, `[lib.rs:session_available]`, `[lib.rs:put_the_console_away]`.
- `[src/lib.rs:pub mod window]`, `[src/lib.rs:pub mod actions]`, `[src/lib.rs:pub mod sole]`, `[src/lib.rs:pub mod hook]`, `[src/lib.rs:pub mod combo]` — the module names the driver uses on every host.

## Invariants
- The field draws the **selection** it is given ([render.rs], the band under
  the text), and the keys that extend it are the decoder's
  ([decode.rs:pub fn typed_key], `Shift` with an arrow, `Home` or `End`).
  The pointer is wired too: the renderer keeps where the text was drawn
  ([render.rs:pub fn index_at]) and a press in the field becomes the
  character under it, a motion while the button is held extends the
  selection, and the release ends it ([window.rs], over
  `Mouse::Field` and `Mouse::FieldDrag`). The text cursor over the
  field is not drawn on this backend.
- `[Cargo.toml:[dependencies]]` — one dependency (`rgy-launcher`); no external Rust crate, no toolkit, no `std` feature.
- `[src/lib.rs:#![no_std]]` — `#![no_std]` is unconditional, and no `#[link]` declaration is compiled on any host; Xlib is resolved at runtime.
- `[src/types.rs:Key]`, `[src/types.rs:Event]`, `[src/types.rs:View]`, `[src/types.rs:Control]` — the same types `rgy-launcher-windows` exports; the driver does not know the platform.
- The **strip of tabs** is this backend's to draw and to hit-test, and it is
  the same contract on both backends: `View::tabs` and `View::active_tab`
  carry it, the strip is drawn above the field only when there are two or
  more tabs, everything under it moves down by
  `rgy_launcher::app::TAB_STRIP_HEIGHT`, `Key::CtrlPageUp` and
  `Key::CtrlPageDown` are decoded from Ctrl+Page Up/Down (the plain pages
  are unchanged), and a press on a tab is `Mouse::Tab { index }` — asked of
  `[render.rs:pub fn Renderer::tab_at]` **before** `index_at` claims the press
  for the field, so a press on a tab never starts a field drag. With one tab
  the picture is what it has always been.
- The **`+`** is one dim glyph in the strip's band, at the end the view names
  (`View::plus`, the geometry's `rgy_launcher::layout::PlusSide`): from
  `rgy_launcher::layout::Layout::new_tab_left()` to
  `rgy_launcher::layout::Layout::new_tab_right()` — the box is the `+`'s own
  width on **either** side, so a `+` on the left never swallows the strip —
  and the tabs start at `Layout::tabs_left()`, after the `+` when it is on the
  left. It is drawn only where the strip is drawn; a press inside it is
  `Mouse::NewTab` — asked of `[render.rs:pub fn Renderer::new_tab_at]`
  **before** the tabs and before the field. A press with `Ctrl+Alt` on a tab
  title starts a **drag** of that tab and a motion over another tab is
  `Mouse::TabDrag { from, to }`; a release ends it, and a press without
  `Ctrl+Alt` is the press it always was. A Button3 press inside the field's
  own rectangle is `Mouse::Context` and nothing anywhere else. The five keys
  the model gained — `Ctrl+Tab`, `Ctrl+Alt+Left`, `Ctrl+Alt+Right`, `Ctrl+N`,
  `Ctrl+Alt+Delete` — are decoded by `[decode.rs:pub fn key_of]`, which now
  reads **alt** as well and answers a Ctrl+Alt combination before the
  Ctrl-only arm; what they do is the bindings'.
- The **width is dragged by its edges** with `Ctrl+Alt` down, and it is the
  same gesture on both backends. The band is the geometry's own
  (`rgy_launcher::layout::Layout::resize_edge_at`, asked of
  `[render.rs:pub fn Renderer::resize_edge_at]` in the model's units), it is
  narrower than the padding and so it never reaches the strip's tabs or the
  `+`. A `Button1` press with `Ctrl+Alt` down on a band is
  `Press::Resize` in `[window.rs:fn press_event]` and **answers nothing** —
  it selects no tab, opens no `+`, starts no field drag and is no
  `Mouse::Click`; a press with `Ctrl+Alt` on a tab is still the tab's drag,
  and a press without `Ctrl+Alt` is the press it always was. Every motion
  while the drag runs is `Mouse::Resize { width }` — the width
  `rgy_launcher::layout::ResizeEdge::width_from` asks for, in the model's
  units, from the pointer's movement read in the **root's** coordinates
  (a drag of the left edge moves the window, so a client coordinate would
  answer a movement the pointer never made) — and the release is
  `Mouse::ResizeEnd`, which ends the drag. The width is proposed and never
  clamped here: the driver clamps it through the settings and repaints. A
  drag of the **right** edge keeps the top-left; a drag of the **left** edge
  keeps the right edge where the drag found it
  (`[window.rs:struct EdgeDrag]`, `EdgeDrag::left_for`, and
  `[window.rs:fn Window::resize_inner]` moves the window by as much as it
  grew). The pointer is the horizontal double arrow over a band with
  `Ctrl+Alt` down and for as long as such a drag runs, the I-beam over the
  field's text and the window's own cursor everywhere else
  (`[window.rs:fn cursor_for]`, `Window::wear`).
- The panels are one drawing: `Mode::Settings`, `Mode::Help`,
  `Mode::NewTab` (the dialog that creates a tab) and `Mode::Context` (the
  right-click's menu) each answer their own rows, and each marks its own
  selected row.
- The **star mark** is on **every** row — the filled star in the theme's
  accent on a row whose `rgy_launcher::Row::starred` says the user starred
  it, the outline of the same star in the theme's dim on a row it does not —
  at the right end of the row's own area, inside the content and clear of the
  actions column's hairline while the menu has the keyboard. It is drawn
  from the same picture the Windows twin draws — the model's own star
  (`[../launcher/src/mark.rs:pub fn mask]`) — and not from a glyph of the
  row's face: the built-in bitmap font holds nothing but ASCII, so a mark
  that needed a glyph would be a mark only some machines can show. The mask
  is asked for in **device pixels** and laid down through its own coverage
  (`[raster.rs:pub fn Surface::blend_mask]`), so the edge of the mark is
  blended with whatever the row is already made of. Its box is
  `[render.rs:fn Renderer::star_box]`'s, measured from the same numbers the
  picture draws the row from, so the drawing and the hit-test cannot
  disagree; a press inside it is `Mouse::Star { index }` of
  `[src/types.rs:Mouse]`, counted in `view.rows` — asked of
  `[render.rs:pub fn Renderer::star_at]` and read first by
  `[window.rs:fn press_event]`, **before** the `+`, the strip, the field and
  the row itself, so a press on a mark selects no row, starts no drag in the
  field and opens nothing, and a press one unit outside it is the press it
  always was. The mark takes no room from the name or from the line under
  it. A row with no mark drawn has no mark to hit — an empty list, a row the
  picture did not draw because it does not fit the window, a window with no
  room for a mark beside the name, and a panel or the preview drawn over the
  rows.
- `[src/keys.rs]` — X11's protocol numbers are plain Rust integers in an un-gated module, so a `c_ulong` that is four bytes on Windows cannot change their meaning.
- `[src/x.rs:XEvent]` — `XEvent` is the whole 24-word union the platform writes; its size and every struct's offsets are asserted at compile time, on both LP64 kernels.
- `[src/x.rs:SockaddrUn]` — two compile-time layouts: 110 bytes on Linux, 106 on FreeBSD; the difference is confined to this seam and `sole.rs`.
- `[src/runtime.rs:wake]` — the daemon's worker wakes the loop with a byte in a non-blocking pipe; no Xlib call is made from a thread that did not open the display.

## Side Effects
- `[src/x.rs:XOpenDisplay]`, `[src/x.rs:XCreateWindow]`, `[src/x.rs:XGrabKey]`, `[src/x.rs:XSetSelectionOwner]` — hand-declared Xlib calls (from [src](./src/EGM.md)).
- `[src/actions.rs:open]` — double-fork + `execvp` of `xdg-open`; `[src/actions.rs:copy_path]` takes the CLIPBOARD selection.
- `[src/tray.rs:Tray::new]` — registers a `StatusNotifierItem` over D-Bus on both Wayland and X11 (with deferred watcher recovery and XEmbed fallback).
- `[src/sole.rs:Sole::take]` — binds an abstract Unix socket on Linux, a filesystem socket in `/tmp` on FreeBSD (with a connect-first probe and `unlink` of a stale file); one launcher per session on both.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
