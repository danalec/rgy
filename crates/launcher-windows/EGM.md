# crates/launcher-windows

## Overview
The `rgy-launcher-windows` crate: the launcher's floating Win32 overlay,
drawn with GDI, with no toolkit and no runtime. Its manifest names the package
`rgy-launcher-windows` (edition 2024) and declares exactly one dependency,
`rgy-launcher` (the model). It declares **no `std` feature**; `src/lib.rs`
declares `#![no_std]` first and `#![cfg(windows)]` second, so the crate is
empty off Windows and still `no_std`. All Win32 calls are hand-written in
`src/win.rs`.

## Subdirectories & Boundaries
- [src](./src/EGM.md) — the `.rs` sources: the window, the paint surface,
  the per-monitor placement, the keyboard hook, the actions, the tray, the single-instance guard and the
  Win32 seam.

## Interface
- `[Cargo.toml:package.name]` — package `rgy-launcher-windows`.
- `[lib.rs:pub use window::{Awareness, Compositor, Event, Key, View, Window}]`,
  `[lib.rs:pub use sole::{Sole, Taken}]`,
  `[lib.rs:session_available]`, `[lib.rs:put_the_console_away]` (from `src`).
- `[window.rs:Window]`, `[hook.rs:Hook]` (from `src`).
- `[placement.rs:Placements]` — the per-monitor places the window is dragged
  to, held by the window and stored by the host (from `src`).
- `[tray.rs:fn ico_entry]` — the image of the product's own icon that fits the
  size the notification area draws, read from `resources/rgy.ico` embedded in
  the binary (`[tray.rs:ICON_FILE]`); the drawn mark
  (`[tray.rs:pub fn magnifier]`) is the answer only when that file cannot be
  read (from `src`).

## Invariants
- The **notification-area icon** survives the logon race: `TaskbarCreated`
  is registered at the window's birth whether or not the shell took the
  icon, the sent broadcast is kept by the window procedure and answered by
  the pump — an existing icon is put back, a refused one is created again
  in the window's language (`[window.rs:Window::taskbar_was_made]` from
  `src`). The right-button menu's first line is the product's name, grayed
  and disabled — a title, not a command — and the item that opens
  `settings.json` in the editor says **Edit** (`tray_edit_json`), in both
  language columns.
- The **strip of tabs** is drawn and hit-tested here, on the same contract
  the X11 twin follows: `View::tabs` and `View::active_tab` carry it, the
  strip sits above the field and only when there are two or more tabs,
  everything under it moves down by `rgy_launcher::app::TAB_STRIP_HEIGHT`,
  `Key::CtrlPageUp` and `Key::CtrlPageDown` come from Ctrl+Page Up/Down (the
  plain pages are unchanged), and a press on a tab is `Mouse::Tab { index }`
  — asked of `[paint.rs:pub fn tab_at]` **before** the field's `index_at`, so
  a press on a tab never starts a field drag. With one tab the picture is
  what it has always been.
- The **`+`** is one dim glyph in the strip's band, at the end the view names
  (`View::plus`, the geometry's `rgy_launcher::layout::PlusSide`): from
  `rgy_launcher::layout::Layout::new_tab_left()` to
  `rgy_launcher::layout::Layout::new_tab_right()` — the box is the `+`'s own
  width on **either** side, so a `+` on the left never swallows the strip —
  and the tabs start at `Layout::tabs_left()`, after the `+` when it is on the
  left. It is drawn only where the strip is drawn; a press inside it is
  `Mouse::NewTab` — asked of `[paint.rs:pub fn new_tab_at]` **before** the
  tabs and before the field. A press with `Ctrl+Alt` on a tab title starts a
  **drag** of that tab, and a motion over another tab is
  `Mouse::TabDrag { from, to }`; a release ends it, and a press without
  `Ctrl+Alt` is the press it always was. A right-click inside the field's own
  rectangle is `Mouse::Context` and nothing anywhere else. The five keys the
  model gained — `Ctrl+Tab`, `Ctrl+Alt+Left`, `Ctrl+Alt+Right`, `Ctrl+N`,
  `Ctrl+Alt+Delete` — come out of `translate_key` with the Ctrl+Alt arms
  before the Ctrl-only ones; what they do is the bindings'.
- **Resizing the width** — with Control and Alt down, a pointer over a vertical
  edge of the window is the resize cursor and a press there starts a drag of
  the width: it answers nothing (no tab, no dialog, no drag of the field's
  text) and the pointer is captured for the length of it. Every motion answers
  `Mouse::Resize { width }` — the width the geometry asks for
  (`rgy_launcher::layout::ResizeEdge::width_from`), measured from where the
  drag started **on the screen**, because a left-edge drag moves the window —
  and the button coming up answers `Mouse::ResizeEnd`. The decision is
  `[window.rs:fn edge_state]`'s and the edge under the pointer is
  `[paint.rs:pub fn resize_edge_at]`'s; a press without Control and Alt, and a
  press with them that is not on an edge, is the press it always was. A
  left-edge drag keeps the **right** edge where it was: the window is
  repositioned in `[window.rs:pub fn Window::resize]` for as long as the drag
  runs, still clamped into the work area.
- The panels are one drawing: `Mode::Settings`, `Mode::Help`,
  `Mode::NewTab` (the dialog that creates a tab) and `Mode::Context` (the
  right-click's menu) all answer `panel_of`, and each marks its own selected
  row.
- The **star mark** is on **every** row — the filled star in the theme's
  accent on a row whose `rgy_launcher::Row::starred` says the user starred
  it, the outline of the same star in the theme's dim on a row it does not —
  at the right end of the row's own area, inside the results' width and
  clear of the actions column. It is drawn from the **model's** star
  (`[../launcher/src/mark.rs:pub fn mask]`) and not from a glyph of the row's
  face, so it is the same mark on every machine: the picture is the star's ten
  corners measured into a byte of coverage for each pixel, and the edge of the
  mark is that ink laid over the colour the row was drawn on
  (`[paint.rs:fn over]`, `[paint.rs:fn draw_star]`) — a mark drawn in cells has
  no edge to blend, and every point of a star is a diagonal. Its box is
  `[paint.rs:pub(crate) fn star_rect]`'s, measured from the same geometry the
  row itself is drawn from, so the drawing and the hit-test cannot disagree.
  A press inside that box is `Mouse::Star { index }`, counted in
  `view.rows` — asked of `[paint.rs:pub fn star_at]` through
  `[window.rs:fn star_press]` **before** the strip, the `+`, the field and
  the row itself, so a press on a mark selects no row, starts no drag of the
  field's text and opens nothing, and a press one pixel outside it is the
  press it always was. The mark takes no room from the name: the name is cut
  where it has always been cut, and the mark has its own gutter. A row with
  no mark drawn has no mark to hit — an empty list, a window too narrow to
  hold a mark beside the name, and a panel or the preview drawn over the
  results.

- `[lib.rs:no_std]` — `#![no_std]` comes before `#![cfg(windows)]`; a
  crate-level `cfg` that empties the crate would otherwise leave it with no
  `no_std` to declare (from `src`).
- `[Cargo.toml:[dependencies]]` — one dependency (`rgy-launcher`), and no
  `[features]` stanza; the crate is `no_std` unconditionally.
- `[win.rs:GetLastError]` — the error code is read where the call is (from
  `src`).

## Side Effects
- `[win.rs:CloseHandle]` — a hand-declared Win32 platform call (from `src`);
  the console's own calls are `#[cfg(test)]`, because the engine owns the
  mechanism.
- `[lib.rs:put_the_console_away]` — redirects standard streams and gives the
  console back (from `src`).
- `[hook.rs:install]` — installs a low-level keyboard hook (from `src`).
- `[actions.rs:open]` — shell-executes a path (from `src`).

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
