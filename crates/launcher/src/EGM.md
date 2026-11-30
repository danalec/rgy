# crates/launcher/src

## Overview
The sixteen library sources of `rgy-launcher`: the launcher's model — the
query, the results, the actions, the hotkey, the geometry, the usage history
and the text/theme vocabulary. The crate root declares `#![no_std]` with
`extern crate alloc`; there is no `std` half on purpose, because every piece
here is a decision that does not touch the machine. The window, the font and
the daemon client live in the binary and the platform crates. The only `std`
references in the directory are inside `#[cfg(test)]` test code in `app.rs`.

## Interface
- `[lib.rs:no_std]` — crate root `#![no_std]` and `extern crate alloc`.
- `[lib.rs:pub mod actions]`, `[lib.rs:pub mod app]`, `[lib.rs:pub mod commands]`,
  `[lib.rs:pub mod hotkey]`, `[lib.rs:pub mod latency]`, `[lib.rs:pub mod layer]`,
  `[lib.rs:pub mod elide]`, `[lib.rs:pub mod layout]`, `[lib.rs:pub mod query]`,
  `[lib.rs:pub mod queries]`, `[lib.rs:pub mod results]`,
  `[lib.rs:pub mod settings]`, `[lib.rs:pub mod source]`, `[lib.rs:pub mod text]`,
  `[lib.rs:pub mod theme]`, `[lib.rs:pub mod tools]`, `[lib.rs:pub mod usage]` —
  the public module surface.
- `[lib.rs:pub use actions::Action]`, `[lib.rs:pub use app::{App, Mode, Preview}]`,
  `[lib.rs:pub use commands::{COMMANDS, Command}]`, `[lib.rs:pub use hotkey::DoubleCtrl]`,
  `[lib.rs:pub use latency::{Latency, LatencyMeter}]`, `[lib.rs:pub use layer::{Layer, Split}]`,
  `[lib.rs:pub use elide::Cut]`, `[lib.rs:pub use queries::Queries]`,
  `[lib.rs:pub use layout::Layout]`, `[lib.rs:pub use query::{Query, ShortFilter}]`,
  `[lib.rs:pub use results::{Results, Row}]`, `[lib.rs:pub use settings::{Fzf, Hotkey, Overlay, Overrides, Settings, TapKey}]` (`Overrides` and `[settings.rs:pub fn copy_key]`: the keys a hand-edited layer holds, read-only to the panels),
  `[lib.rs:pub use source::{Answer, Source}]`, `[lib.rs:pub use text::{Lang, Text}]`,
  `[lib.rs:pub use theme::{Palette, Rgb, Theme}]`,
  `[lib.rs:pub use tools::{ContentBackend, content_backend}]` — the re-exported
  types.
- `[actions.rs:Action]`, `[app.rs:App]`, `[app.rs:Mode]`, `[app.rs:Preview]`,
  `[app.rs:Hit]`,
  `[commands.rs:Command]`, `[commands.rs:COMMANDS]`, `[hotkey.rs:DoubleCtrl]`,
  `[layout.rs:Layout]`, `[query.rs:Query]`, `[query.rs:ShortFilter]`,
  `[queries.rs:Queries]`, `[elide.rs:Cut]`,
  `[results.rs:Results]`, `[results.rs:Row]`, `[settings.rs:Settings]`,
  `[source.rs:Source]`, `[source.rs:Answer]`, `[text.rs:Lang]`,
  `[text.rs:Text]`, `[theme.rs:Theme]`, `[tools.rs:ContentBackend]`,
  `[usage.rs:History]`, `[latency.rs:LatencyMeter]`, `[layer.rs:Layer]`.

## Invariants
- `[lib.rs:no_std]` — `no_std` + `alloc`; no `std` feature and no
  `extern crate std` in production code.
- `[settings.rs:impl Default for Hotkey]` — the default global shortcut is `Hotkey::Combo { modifiers: mods::ALT, key: 0x20 }` (Alt+Space) on every desktop; the X11 backend translates it to `Mod1Mask` + `XK_space` and a window manager that already owns the chord answers `BadAccess`, which the launcher says rather than hides.
- `[app.rs:DEFAULT_VISIBLE_ROWS]` — `pub const DEFAULT_VISIBLE_ROWS: usize = 12`,
  what a host that said nothing gets.
- `[app.rs:MAX_VISIBLE_ROWS]` — `pub const MAX_VISIBLE_ROWS: usize = 30`, the
  ceiling of `[app.rs:rows_that_fit]`: the screen decides how many rows there
  is room for, up to this and no further. `overlay.rows` (1–30,
  `[settings.rs:MAX_ROWS]`, read from this same constant) is capped by what
  the screen gives, so a setting above 12 is effective on a screen with the
  room; it used to be accepted and to do nothing, the screen stopping at 12.
- `[results.rs:Results::refine]` — a second answer to the question the rows
  already answer keeps the selection on the **file** it is on, by its path,
  wherever its row went, and keeps the window where it was; a path the new
  list does not have is the first row. `[results.rs:Results::set]` is a new
  question's answer and always selects the first row.
- `[app.rs:App::layout]` — the actions column takes its room only in
  `Mode::Menu`: while the user types, the names have the whole width. The
  pictures ask the same question (`launcher-windows`' `paint::model_of`, the
  X11 renderer's `Mode::Menu` gate) and answer it the same way.
- `[query.rs:Query::word_left]`, `[query.rs:Query::word_right]` — the caret's
  walk by words agrees with the word deletions about where a word begins and
  ends, and counts characters like every other caret move.
- `[query.rs:completion_in]` — one rule for every Tab completion, the
  command words' ([commands.rs:completion]) and the filter words'
  ([query.rs:filter_completion]): what the candidates that begin with the
  word share from their start, and nothing for a whole word or the start of
  none. It is offered only at the end of a word
  ([query.rs:Query::complete_filter]). `[query.rs:FILTER_WORDS]` is every
  word with a colon the launcher and the engine read, and a test holds it to
  the three tables it comes from.
- `[text.rs:Text]` — every sentence is in the table, in both languages;
  `[text.rs:no_results_for]` (a question answered with nothing, with the
  question in it) and `[text.rs:empty_hint]` (the line under an empty field)
  came with the launcher's quality pass of 2026-11-28, with the help
  panel's own words (`help_*`), and `empty_hint` names `F1`.
- `[queries.rs:Queries]` — the queries the user used, the oldest first, and
  the walk through them. A query is kept when its answer was **used**
  (`[app.rs:App::remember_query]` is called when a result is opened), once,
  as the newest; nothing, a `>`-line and a line longer than
  `[queries.rs:MAX_CHARS]` (200 characters) are not kept
  (`Queries::keeps`), and `[queries.rs:MAX_QUERIES]` (200) is the ceiling,
  the oldest forgotten. `Ctrl+Up` walks back and `Ctrl+Down` forward
  (`[app.rs:App::query_older]`, `[app.rs:App::query_newer]`): past the
  newest the field is what it held when the walk began, and a walk the
  user typed over is over — the walk holds only while the field shows the
  entry the walk put there. The file the queries live in is the binary's
  (`bins/rgxy/src/queries.rs`).
- `[app.rs:Mode]`'s `Help` is the keys the window answers, on a panel over the results: it holds the keyboard while it is open ([`app.rs:App::open_help`], `[app.rs:App::help_closed`]), brings its own room from the count the host gives it ([`app.rs:App::set_help_rows`]), covers the rows from the pointer, and does not survive its own window — the rules the settings panel follows, because the two are one thing to the eye: a list read for a moment and closed.
- `[app.rs:App::hit]` — what is under a point of the window ([`app.rs:Hit`]): the row at that height among the rows the window shows (the first of them being the list's `top`), the action at that height while the menu has the keyboard and the point is on the column, and `Nothing` over the field, below the list, or under a panel (the preview, the settings). The question is the model's because the geometry is: a hit decided in the driver or in a picture would be a second answer to the layout's. The entry's height is `[layout.rs:Layout::entry_height]`, the one rule the Windows picture's `Column::at` draws by and the hit test asks (a test holds the two together).
- `[app.rs:App::wheel]` moves the selection `[app.rs:WHEEL_ROWS]` (3) rows a notch, down the list for a positive count, and the window follows it: the row the wheel leaves the mark on is the row `Enter` opens, and it is on the screen. `[results.rs:Results::select]` selects a row by index and keeps it in the window.
- `[elide.rs:cut]` — a name that does not fit in the room a row has is cut in its **middle**: the longest start that leaves room for `[elide.rs:ELLIPSIS]` and for the end (`[elide.rs:end_of]`: the extension, and the segment before it when it is at most `[elide.rs:MAX_INNER]` characters — `archive.tar.gz` keeps `.tar.gz` — and never more than `[elide.rs:MAX_END]`). When the end does not fit, or there is none, the name is cut at its end, the ordinary way. The model has no font: the caller measures (`width`) and the picture draws what `[elide.rs:runs]` says — runs of matched and unmatched characters, the marks of the characters that are left and none on the ellipsis — so the Windows picture and the X11 picture cannot cut a name two ways. The picture used to cut every name at its end, and the end is where the file says what it is.
- `[hotkey.rs:DEFAULT_WINDOW_MS]` — `pub const DEFAULT_WINDOW_MS: u64 = 400`,
  the double-Control window.
- `[layout.rs:BASE_DPI]` — `pub const BASE_DPI: u32 = 96`;
  `[layout.rs:SCALE_PERCENT]` — `pub const SCALE_PERCENT: u32 = 100`.
- `[usage.rs:MAX_ENTRIES]` — `pub const MAX_ENTRIES: usize = 512`;
  `[usage.rs:RECENT_SECONDS]` — 30 days.
- `[commands.rs:COMMAND_PREFIX]` — `pub const COMMAND_PREFIX: &str = ">"`.
- `[actions.rs:Action]`'s `StartDaemon` is nobody's row, like `Settings` and `Menu`: `>daemon` names it ([commands.rs:COMMANDS]), no key does (`[actions.rs:Action::shortcut]` is empty for it — a thing done once is not a key pressed by accident), and `write_a_command` names it with the others. The window carries it out (`bins/rgxy`'s `start_daemon`); the terminal has no machine behind it and its label is the notice that says the command to type (`notice_daemon`).
- `[settings.rs:HEADER]` — `pub const HEADER: &str = "# rgy settings v1"`.

## Side Effects
- None (no explicit side effects in the source)

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
