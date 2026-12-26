# crates/launcher/src

## Overview
The launcher's model: the query, the results, the actions, the hotkey, the geometry, the usage history,
the tabs, inline calculator, syntax highlighter, and the text/theme vocabulary. The crate root declares `#![no_std]` with
`extern crate alloc`; there is no `std` half on purpose, because every piece
here is a decision that does not touch the machine. The window, the font and
the daemon client live in the binary and the platform crates. The only `std`
references in the directory are inside `#[cfg(test)]` test code in `app.rs`.

## Subdirectories & Boundaries
- [cas](./cas/EGM.md) — pure `#![no_std]` + `alloc` Computer Algebra System (CAS)
  for exact rationals/complex numbers, simplification, polynomials, calculus,
  solvers/ODEs, linear algebra, number theory, and 126-language CAS commands.

## Interface
- `[lib.rs:no_std]` — crate root `#![no_std]` and `extern crate alloc`.
- `[lib.rs:pub mod help]`, `[help.rs:ROWS]` (the key map both faces draw on F1, X3: `[help.rs:rows]` formats it from the active bindings, `[help.rs:format_row]` formats one row, `[help.rs:PASTE_KEY]` spells the paste key the platform's terminal delivers), `[lib.rs:pub mod actions]`, `[lib.rs:pub mod app]`, `[lib.rs:pub mod bindings]`, `[lib.rs:pub mod calc]`, `[lib.rs:pub mod calc_vocab]`, `[lib.rs:pub mod cas]`, `[lib.rs:pub mod cas_extras]`, `[lib.rs:pub mod cas_skin]`, `[lib.rs:pub mod commands]`, `[lib.rs:pub mod icons]`,
  `[lib.rs:pub mod highlight]`, `[lib.rs:pub mod hotkey]`, `[lib.rs:pub mod i18n_codec]`, `[lib.rs:pub mod latency]`, `[lib.rs:pub mod layer]`,
  `[lib.rs:pub mod elide]`, `[lib.rs:pub mod lang_pref]`, `[lib.rs:pub mod layout]`, `[lib.rs:pub mod mark]`, `[lib.rs:pub mod query]`,
  `[lib.rs:pub mod queries]`, `[lib.rs:pub mod results]`,
  `[lib.rs:pub mod settings]`, `[lib.rs:pub mod source]`, `[lib.rs:pub mod stars]`,
  `[lib.rs:pub mod tabs]`, `[lib.rs:pub mod tabfilter]`,
  `[lib.rs:pub mod text]`,
  `[lib.rs:pub mod newtab]`, `[lib.rs:pub mod order]`,
  `[lib.rs:pub mod theme]`, `[lib.rs:pub mod tools]`, `[lib.rs:pub mod usage]` —
  the public module surface (with generated `[lang_table.rs:Lang]` and packed `locales.rgyi18n` decoded by `[i18n_codec.rs:decode_locale]`).
- `[lib.rs:pub use actions::Action]`, `[lib.rs:pub use app::{App, Mode, Preview, PreviewTab}]`,
  `[lib.rs:pub use commands::{COMMANDS, Command}]`, `[lib.rs:pub use hotkey::DoubleCtrl]`,
  `[lib.rs:pub use lang_pref::{LangOrder, LangPref}]`,
  `[lib.rs:pub use latency::{Latency, LatencyMeter}]`, `[lib.rs:pub use layer::{Layer, Split}]`,
  `[lib.rs:pub use elide::Cut]`, `[lib.rs:pub use queries::Queries]`,
  `[lib.rs:pub use layout::Layout]`, `[lib.rs:pub use query::{Query, ShortFilter}]`,
  `[lib.rs:pub use results::{Results, Row}]`, `[lib.rs:pub use settings::{Fzf, HOTKEY_PRESETS, Hotkey, HotkeyPreset, Overlay, Overrides, SETTINGS, Setting, Settings, TapKey}]` (`Overrides` and `[settings.rs:pub fn copy_key]`: the keys a hand-edited layer holds, read-only to the panels; `[settings.rs:pub enum Setting]` and `[settings.rs:pub const SETTINGS]`: the rows of the settings panel, one list for both faces; `[settings.rs:pub fn percent_of]`: a position in thousandths as the percent it is; `[settings.rs:pub const HOTKEY_PRESETS]`, `[settings.rs:Hotkey::step]`, and `[settings.rs:Hotkey::parse_flexible]`: curated cross-platform hotkey presets starting with `Alt+Space`, wrap-around stepping preserving `DoubleTap` `window_ms`, and flexible shorthand combo parsing),
  `[lib.rs:pub use source::{Answer, Source}]`, `[lib.rs:pub use stars::Stars]`,
  `[lib.rs:pub use text::{Lang, Text}]`,
  `[lib.rs:pub use theme::{Palette, Rgb, Theme}]`,
  `[lib.rs:pub use tools::{ContentBackend, content_backend}]` — the re-exported
  types.
- `[actions.rs:Action]`, `[app.rs:App]`, `[app.rs:Mode]`, `[app.rs:Preview]`,
  `[actions.rs:Action::Stars]`, `[actions.rs:Action::Theme]`, `[actions.rs:Action::shortcut]`, `[app.rs:App]`, `[app.rs:Mode::Palette]`, `[app.rs:Preview]`,
  `[app.rs:Hit::PanelRow]`, `[commands.rs:matching_commands]`, `[commands.rs:strip_prefix]`, `[query.rs:is_star_query]`, `[query.rs:ghost_suffix]`,
  `[settings.rs:Setting::EscClear]`, `[settings.rs:Setting::Language]`, `[settings.rs:Setting::OpenSettingsJson]`, `[settings.rs:Setting::MaxResults]` (`results.limit`, `[settings.rs:MIN_RESULTS_LIMIT]`..=`[settings.rs:MAX_RESULTS_LIMIT]`, `[settings.rs:DEFAULT_RESULTS_LIMIT]`, `[settings.rs:step_results_limit]`), `[settings.rs:AdapterPolicy]` / `[settings.rs:Setting::AdapterPolicy]` (`adapters.policy`: `source` / `render` / `both`), `[text.rs:pub fn max_results_label]`, `[text.rs:pub fn max_results_desc]`, `[text.rs:pub fn adapter_policy_label]`, `[text.rs:pub fn adapter_policy_desc]`, `[text.rs:pub fn preview_tab_label]`, `[text.rs:pub fn action_copy_chunk_label]`, `[text.rs:pub fn action_doctor_label]`, `[text.rs:pub fn action_adapters_label]`,
  `[bindings.rs:Bindings]`, `[bindings.rs:Binding]`, `[bindings.rs:Shortcut]`,
  `[commands.rs:Command]`, `[commands.rs:COMMANDS]`, `[hotkey.rs:DoubleCtrl]`,
  `[layout.rs:Layout]`, `[query.rs:Query]`, `[query.rs:ShortFilter]`,
  `[query.rs:field_char]`, `[query.rs:one_line]`, `[queries.rs:Queries]`,
  `[elide.rs:Cut]`,
  `[results.rs:Results]`, `[results.rs:Row]`, `[settings.rs:Settings]`,
  `[source.rs:Source]`, `[source.rs:Answer]`, `[source.rs:pub fn Source::layer]`,
  `[source.rs:pub fn Source::warnings]`, `[source.rs:pub fn Source::backend]`,
  `[source.rs:pub fn Source::pack_store]`, `[text.rs:Lang]`,
  `[text.rs:pub fn help_word]`,
  `[text.rs:Text]`, `[text.rs:pub fn thousands]`, `[text.rs:pub fn counted]`,
  `[text.rs:window_already_running]`, `[text.rs:window_already_running_unreachable]`,
- `[layer.rs:ContentMode]` (`Literal`, `Regex`, `Multiline`, `DotAll`, `Fuzzy`, `JsonPath`, `Fact`, `Symbol`, `Semantic`, `Hybrid`, `Lexical`), `[layer.rs:CONTENT_PREFIXES]` (including `multiline:`, `ml:`, `multiline-dotall:`, `fuzzy:`, `fz:`, `jpath:`, `json:`, `fact:`),
  `[theme.rs:Theme]` (`Theme::TEMPLATES`: 37 built-in WCAG-AA dark, light, OLED, and high-contrast palettes; `[theme.rs:Theme::is_light]`, `[theme.rs:Theme::role]`, `[theme.rs:Theme::matching_names]`). The gate follows the role's job: `text`/`dim`/`matched`/`good` are words and meet 4.5:1 on **both** the background and the selected band; `accent` is the mark and meets 3.0:1 on both; the band is a surface the eye must find (≥1.4:1 against the background); the hairline is neither the background nor the dim words. The published palettes were lifted to this gate on 2026-12-15 (hue kept, lightness moved) — `[theme.rs:Theme::wcag_legible]` and the `every_template_is_legible` test are the one rule; `[theme.rs:Theme::wcag_report]` is that rule asked as a sentence (`None` when legible) — the words a rejected custom theme is told with, so the report and the gate cannot disagree; `[theme.rs:override_legibility_note]` fills a localized frame with that sentence for a resolved theme whose overrides break legibility (`None` when legible),
  `[tools.rs:ContentBackend]`,
  `[usage.rs:History]`, `[latency.rs:Latency]`, `[latency.rs:LatencyDisplay]`, `[latency.rs:LatencyMeter]`, `[layer.rs:Layer]`,
  `[settings.rs:SparkStyle]`, `[settings.rs:CornerStyle]`, `[settings.rs:Zoom]`,
  `[tabs.rs:Tab]`, `[tabs.rs:Tab::display_label]`, `[tabs.rs:Tabs]`, `[tabs.rs:Tabs::active_lang_order]`, `[tabs.rs:Tabs::active_sort]`, `[tabs.rs:Composed]`,
  `[tabs.rs:pub fn compose]`, `[tabs.rs:pub fn Composed::as_text]`,
  `[app.rs:pub fn App::tabs]`, `[app.rs:pub fn App::set_tabs]`,
  `[app.rs:pub fn App::next_tab]`, `[app.rs:pub fn App::prev_tab]`,
  `[app.rs:pub fn App::select_tab]`, `[app.rs:pub fn App::strip_visible]`, `[app.rs:pub const fn show_hover_new_tab]`,
  `[app.rs:pub fn App::strip_height]`, `[app.rs:pub fn App::composed]`,
  `[app.rs:TAB_STRIP_HEIGHT]`, `[layout.rs:Layout::tabs]`,
  `[layout.rs:Layout::tabs_top]`, `[settings.rs:pub fn Settings::rows]`,
  `[source.rs:pub fn Source::search_composed]`,
  `[newtab.rs:NewTab]`, `[newtab.rs:Field]`, `[newtab.rs:PRESET_FILTERS]`,
  `[newtab.rs:pub fn suggestions_for]`, `[order.rs:Sort]`,
  `[tabs.rs:pub fn Tabs::insert_after_active]`, `[tabs.rs:pub fn Tabs::close_active]`,
  `[tabs.rs:pub fn Tabs::move_tab]`, `[tabs.rs:pub fn Tabs::id_at]`,
  `[layout.rs:NEW_TAB_WIDTH]`, `[layout.rs:Layout::new_tab_left]`,
  `[layout.rs:Layout::new_tab_right]`, `[layout.rs:Layout::tabs_left]`,
  `[layout.rs:PlusSide]`, `[layout.rs:NEW_TAB_GAP]`,
  `[layout.rs:RESIZE_EDGE]` (10 model units), `[layout.rs:ResizeEdge]`, `[layout.rs:model_pixels]` (rounded integer division),
  `[layout.rs:Layout::resize_edge]`, `[layout.rs:Layout::resize_edge_at]`,
  `[settings.rs:pub enum Setting::Plus] — and `Setting::Advanced` and
  `Setting::Defaults`: the way back undoes everything, so it is offered only
  with the advanced mode on, after the stop, the index's value and the
  index's delete. — [settings.rs:Setting::Defaults]`,
  `[app.rs:pub fn App::open_new_tab]`, `[app.rs:pub fn App::new_tab]`,
  `[app.rs:pub fn App::open_context]`, `[app.rs:pub fn App::context_rows]`,
  `[app.rs:pub fn App::set_sort]`, `[app.rs:pub fn App::sort]`,
  `[app.rs:pub fn App::effective_sort]`, `[app.rs:pub fn App::active_lang_order]`.

- `[calc.rs:evaluate]`, `[calc.rs:evaluate_sheet]`, `[calc.rs:evaluate_sheet_at]`, `[calc.rs:evaluate_sheet_with]`, `[calc.rs:evaluate_sheet_with_prelude]`, `[calc.rs:evaluate_sheet_with_context]`, `[calc.rs:evaluate_sheet_with_rates]`, `[calc.rs:next_line_indent]`, `[cas_extras.rs:CurrencyTable]`, `[cas_extras.rs:physical_constant]`, `[cas_extras.rs:constants_summary]`, `[cas_extras.rs:try_eval_dim_call]`, `[cas_extras.rs:CalcPlot]`, `[cas_extras.rs:try_eval_plot_call]`, `[cas_extras.rs:render_plot_braille]`, `[cas_extras.rs:try_eval_steps_call]`, `[cas_extras.rs:matching_bracket]`, `[cas_extras.rs:cas_signature_hint]`, `[cas_extras.rs:cas_autocomplete_candidates]`, `[cas_extras.rs:sheet_to_latex]`, `[cas_skin.rs:BackgroundPattern]`, `[cas_skin.rs:CasSkinVisual]`, `[cas_skin.rs:builtin_skins]`, `[cas_skin.rs:deflate_raw]`, `[cas_skin.rs:encode_cas_theme_zip_compressed]`, `[cas_skin.rs:has_cas_theme_ext]`, `[cas_skin.rs:has_cas_draft_ext]`, `[icons.rs:IconImage::cache_hash]`, `[icons.rs:IconImage::is_monochrome]`, `[icons.rs:IconImage::tinted]`, `[cas/mod.rs:Expr]`, `[cas/mod.rs:Rat]`, `[cas/mod.rs:simplify]`, `[cas/mod.rs:expand]`, `[cas/mod.rs:trigsimp]`, `[calc_vocab.rs:CalcVocab]`, `[calc_vocab.rs:VocabChain]`, `[calc_vocab.rs:CalcKw]`, `[calc_vocab.rs:VocabTag]`, `[calc_vocab.rs:detect_script_langs]`, `[calc_vocab.rs:normalize_input_chars]`, `[calc_vocab.rs:fold_ident_unicode]`, `[calc.rs:DecimalSep]`, `[calc.rs:CalcResult]`, `[calc.rs:CalcSheet]` (`diagnostics`, `formatted_pairs`), `[calc.rs:CalcLine]`, `[calc.rs:CalcSpanKind]`, `[calc.rs:CalcPaneView]` (`active_line`), `[query.rs:Query::move_line]`, `[app.rs:App::move_query_line]`, `[settings.rs:DecimalPoint]`, `[settings.rs:Setting::Calculator]` (`calc.enabled`), `[settings.rs:Setting::CalcDecimal]` (`calc.decimal`), `[text.rs:calculator_label]`, `[text.rs:calculator_desc]`, `[text.rs:calc_header_hint]`, `[text.rs:calc_decimal_label]`, `[text.rs:calc_decimal_desc]`, `[text.rs:calc_decimal_value]`, `[text.rs:new_tab_type_any_value]`, `[text.rs:new_tab_filter_empty_warning]`, `[text.rs:new_tab_filter_did_you_mean]`, `[text.rs:action_calc_copy_label]`, `[text.rs:action_extract_member_label]`, `[text.rs:quick_pill_tooltip]` — pure `#![no_std]` RGXY Calculator with full 126-language offline vocabulary (`calc_vocab.rgyi18n` compiled from Unicode CLDR 49.0.0 unit plurals/cases + curated SVO/SOV particles, operators, written functions & localized diagnostics; Unicode lexer with native digits & fullwidth operators; longest-prefix spaceless segmentation for CJK/Thai/Korean; multi-word CLDR units; script auto-detection + `LangOrder` cascade; short-circuit `if`/`se` & ternary `? :` supporting recursion; multi-line braced/indented functions with continuation & auto-indent; thousands-grouped summary `>= 10_000`; `expr = result` export; and personal `calc.rgy` prelude library); `[newtab.rs:NewTab]` also provides comma-chained `ext:` suggestions, `with_top_exts`, `with_saved_presets` (`SavedPreset`), `preview_count`, `cycle_mode`/`cycle_sort`/`toggle_pinned`/`cycle_accent`, `meta_badges`, and non-blocking `[newtab.rs:filter_warning_text]`; `[tabfilter.rs:parse_many]` / `[tabfilter.rs:render_pack]` / `[tabfilter.rs:encode_uri]` / `[tabfilter.rs:decode_uri]` / `[tabfilter.rs:parse_clipboard_payload]` / `[tabfilter.rs:make_filters_portable]` / `[tabfilter.rs:expand_portable_filters]` / `[tabfilter.rs:describe_conflict_diff]` implement v1 `.tabfilter` and v2 `.tabpack` (`@@tab`, optional `TabMeta`), `rgxy://tabfilter?...` links, clipboard parsing, portable `$HOME`/`$DOCUMENTS`/`$DOWNLOADS`/`$DESKTOP` variable expansion, and conflict diff formatting; `[app.rs:App::open_new_tab_with_context]` attaches saved presets; `[highlight.rs:highlight_line]`, `[highlight.rs:TokenKind]` — syntax/match highlighter; `[layer.rs:SearchMode]` (`Names`, `Content`, `Semantic`, `Hybrid`) and `[query.rs:is_path_browse_query]`, `[query.rs:enter_directory_query]`, `[query.rs:pop_directory_query]`.
- `[app.rs:App::toggle_mark]`, `[app.rs:App::toggle_mark_selected]`, `[app.rs:App::marked_paths]`, `[app.rs:App::marked_count]`, `[app.rs:App::clear_marks]`, `[app.rs:App::format_item_meta]`, `[results.rs:ADAPTER_PREVIEW_EXTENSIONS]`, `[results.rs:is_adapter_previewable]`. The multi-selection survives `[app.rs:App::hide]` (I8): marks are keyed by path and re-applied to the rows on return, so a focus loss does not throw away a selection the user made in silence.
- `[actions.rs:Action::{OpenEditor, CopyContent, CopyChunk, SaveTab, ToggleMode, ToggleSplit, Doctor, Adapters, CalcCopy, ExtractMember}]`, `[actions.rs:BATCH_ACTIONS]`, `[app.rs:PreviewTab]` (`Content`, `Outline`, `Inspect`) and in-preview find state (`Preview::{find_query, find_active, find_hits, find_index, recompute_find, next_find, status_badge}`, `App::preview_mut`), `[query.rs:ARCHIVE_SEP]`, `[query.rs:split_archive_query]`, `[query.rs:enter_archive_query]`, `[query.rs:pop_archive_query]`, `[stars.rs:Stars::as_set]` / `[usage.rs:History::order]` (`BTreeSet`/`BTreeMap` move-based reordering for high `results.limit`), `[settings.rs:EmptyView]`, `[settings.rs:PreviewLayout]`, `[settings.rs:NewlineKey]`, `[settings.rs:Setting::{ThemeDark, ThemeLight, EmptyView, PreviewLayout, NewlineKey}]` (`input.newline`), `[layout.rs:INPUT_LINE_HEIGHT]`, `[layout.rs:MAX_INPUT_LINES]`, `[layout.rs:input_lines_of]`, `[query.rs:InputLine]`, `[query.rs:split_lines]`, `[query.rs:caret_line_col]`, `[query.rs:visible_line_window]`, `[query.rs:Query::insert_newline]`, `[layer.rs:Split::of]` / `[layer.rs:engine_content]` (bare `\n` auto-activates multiline literal content search), `[theme.rs:Theme::AUTO]`, `[theme.rs:Theme::is_auto]`, `[theme.rs:Theme::wcag_legible]`, `[theme.rs:Palette::theme_with_custom]`.
- `[mark.rs:pub fn mask]` — the star that marks a row, as ink: one byte of
  coverage for every pixel of a `side`-by-`side` box, the star filled when
  `starred` and its own outline when not. The picture is the **model's** and
  not either window's: the two windows each carried a nine-by-nine table of
  blocks, and a star's points are diagonals, so the mark was a staircase two
  pixels a step. `[mark.rs:STAR]` is the ten corners of a regular star in
  thousandths of the box, `[mark.rs:fn inside]` the even-odd rule over them
  and `[mark.rs:fn near_edge]` the distance to them, both cross-multiplied so
  that no division rounds — the module is `no_std` and asks for no root; and
  each pixel is measured by `[mark.rs:SAMPLES]` by itself samples of the
  shape, so the edge of the mark is as much ink as the shape covers of it.
  `[mark.rs:Mark]` is the two pictures of one box measured once
  (`[mark.rs:Mark::ink]`, `[mark.rs:Mark::side]`), because every row of a
  list draws the same star in the same box and a mask asked for again on
  each row is the same arithmetic a dozen times a frame.

- `[settings.rs:pub enum Setting::Export]` and
  `[settings.rs:pub enum Setting::Import]` — the bundle's two advanced rows,
  after the index's rows and before the way back, made and taken by
  `[settings.rs:pub fn Settings::rows_with]` with the mode. Both are
  **action** rows: `[settings.rs:pub fn Setting::key]` answers `None` for
  each, because a bundle moves the settings file as a whole and a row that
  named one key would edit a line that is not there. The file they work on
  is the binary's to name (one file beside the settings); the panel only
  says what happened. Their words are `[text.rs:settings_export]`,
  `[text.rs:settings_import]`, `[text.rs:settings_exported]` (which carries
  the path), `[text.rs:settings_imported]` (which says both parts were
  **replaced**, not merged), `[text.rs:settings_import_refused]` (which says
  nothing was changed), and the counted noun `[text.rs:star_one]` /
  `[text.rs:star_many]`.

- `[settings.rs:pub fn Settings::index_line]` — the pure renderer of the
  index's value row: it takes the root, the entries, the size in bytes, the
  build stamp (or `None`) and the clock, and answers one compact line with
  the folder last, so a long path cannot push the count and the size off a
  line that is cut at the edge. It is the model's on purpose: both faces
  draw the same sentence from it and cannot disagree about a count or a
  size. `[settings.rs:pub fn count_text]` is the counted noun ("1 entry" /
  "2 entries", "1 entrada" / "2 entradas") and `[settings.rs:pub fn
  size_text]` is the size in B/KiB/MiB/GiB/TiB, in integer arithmetic
  because the launcher is `no_std`, and without a `.0` on a whole number.
- `[settings.rs:pub fn Settings::parse]` / `[settings.rs:pub fn
  Settings::parse_with_problems]` — the file's settings, and what it had to
  say about itself. An empty or comment-only file is a fresh launcher (the
  defaults), not a future version, and is not quarantined (S5); a foreign
  version header (`# rgy settings v99`) stays unknown. A key nobody knows is
  named in the problems (S4) — a hand-edited `overlay.widht` used to do
  nothing with no word — while a value nobody can read keeps the default,
  because a file a person edits by hand must not have to be perfect.

## Invariants
- `[lib.rs:no_std]` — `no_std` + `alloc`; no `std` feature and no
  `extern crate std` in production code.
- `[tabs.rs:pub fn compose]` — a preset is the **engine's** vocabulary and is
  NOT rewritten: the launcher rewrites its own short words
  (`[query.rs:pub fn Query::engine_text]`) and a preset that went through it
  would change meaning — the engine's `folder:` is an axis and the launcher's
  becomes `type:dir`. The names of the preset and of the field join; the
  content patterns do not, because the second layer reads one: the typed
  pattern wins and the preset's is the default.
- `[source.rs:pub fn Source::search_composed]` — a source is asked the two
  halves, already composed, and must not split or rewrite them again;
  `[source.rs:pub fn Source::search]` is provided in terms of it, so there is
  one split and one place to be wrong.
- `[app.rs:pub fn App::strip_visible]` — the strip is drawn only when there
  are two or more tabs: one tab is not a choice, and a launcher with a single
  tab looks exactly as it always did.
- `[newtab.rs:PRESET_FILTERS]` — the words the dialog that creates a tab
  suggests are the **engine's** filters, read key by key from its parser, and
  never the launcher's short words: a preset is not rewritten, so a short word
  in one would reach the engine as a word it does not know. A word with no
  colon offers the keys that begin with it (with parameter syntax hints in
  `NewTab::rows`); `[newtab.rs:pub fn suggestions_for]` offers only a key's
  **closed** set (`type:`, `kind:`, `sort:`, `lang:`, `links:`, `cloud:`, `attr:`)
  and nothing for an open value, while `NewTab::suggestions` additionally shows
  curated open-filter examples (`ext:`, `size:`, `mtime:`, `limit:`, `re:`,
  `path:`, `grep:`, `sym:`) when empty or prefix-matched. `NewTab::type_char`
  accepts a highlighted key ending in `:` when pressing `:`, `NewTab::switch_field_prev`
  cycles backward (`Shift+Tab`), and `NewTab::rows` renders a visible caret (`▏`)
  inside the active field when no suggestion is marked.
- `[tabs.rs:pub fn Tabs::id_at]` — every tab carries an id of the session,
  and a face keys the list a tab was showing by it. A tab's **place** changes
  when a tab is inserted, closed or dragged, and a memory keyed by place
  would show another tab's list. The ids are never written: the file carries
  the labels and the filters, so a launcher that starts again remembers no
  list at all, and two sets holding the same tabs are the same set.
- `[tabs.rs:pub fn Tabs::insert_after_active]` — a tab made in the dialog goes
  in right after the tab the user was looking at and becomes the active one;
  `[tabs.rs:pub fn Tabs::close_active]` takes the active one out and never
  the last (there is always a tab); `[tabs.rs:pub fn Tabs::move_tab]` puts a
  dragged tab where it was put and keeps the tab the user was on the tab
  they are on, whichever of the two moved.
- `[app.rs:pub fn App::select_tab]` — the tab being left keeps the rows, the
  selection and the scroll place it was showing, and the tab being entered
  shows what it was left with; a tab nobody has been on shows an empty list.
  The question is asked again either way, and the answer replaces the rows
  while keeping the selection on the file that is still there.
- `[order.rs:Sort]` — the order of the list is the launcher's own preference
  and the file's (`list.sort`), and it joins the question **last**, so it
  wins over a `sort:` a tab's preset carries. The default (`score`) adds
  nothing, so a tab with an order of its own is left alone. The four orders
  are the engine's whole `sort:` vocabulary: there is no size order and no
  creation date, because the index does not carry one.
- `[app.rs:pub fn App::open_context]` — the right-click on the field opens a
  menu over the results: a header and one row per order, the mark on the one
  the list is in. The mark walks the orders and never the header, and
  choosing an order closes the menu.
- `[layout.rs:PlusSide]` — which end of the strip the `+` sits at is the
  **geometry's** answer (`[layout.rs:Layout::new_tab_left]`,
  `[layout.rs:Layout::new_tab_right]`, `[layout.rs:Layout::tabs_left]`), so the
  picture and the hit-test read one place: a window that drew the `+` on the
  left and answered a press on the right would open a dialog the user never
  asked for. The box is `[layout.rs:NEW_TAB_WIDTH]` wide on **either** side —
  measured to the content's far edge it would be the whole strip on the left —
  and the tabs start after the `+` when it is on the left, with
  `[layout.rs:NEW_TAB_GAP]` of room. The side is the file's (`tabs.plus`) and
  the default is the right end, where the `+` has always been; a word nobody
  knows keeps the side the file had.
- `[layout.rs:ResizeEdge]` — a drag of the width is measured from where it
  **started**, and the width it asks for is
  `[layout.rs:ResizeEdge::width_from]`: the right edge grows with the pointer
  and the left edge shrinks with it, because the left edge follows the
  pointer and the right one stays. The answer is not clamped here — the
  settings hold the range the panel offers, and a geometry that clamped it
  too would be two answers to one question — and it is never negative.
  `[layout.rs:Layout::resize_edge_at]` answers the edge a point is on from the
  band `[layout.rs:RESIZE_EDGE]` wide at each vertical edge, which is narrower
  than the padding: a press on an edge is a resize and never a drag of a tab,
  and a press on a tab or on the `+` is never a resize.
- `[settings.rs:pub fn Settings::rows]` — the panel's rows are a function of
  the settings: the tab rows are there only for the tabs that are, and a
  panel that walked the fixed `[settings.rs:pub const SETTINGS]` would show
  rows for tabs that are not there.
- `[settings.rs:pub fn Settings::set]` — a `tabs` count nobody can read
  KEEPS the tabs: the line is derived from the tabs themselves, and a typo in
  it must not throw away every preset the user configured.
- `[settings.rs:impl Default for Hotkey]` — the default global shortcut is `Hotkey::Combo { modifiers: mods::ALT, key: 0x20 }` (Alt+Space) on every desktop; the X11 backend translates it to `Mod1Mask` + `XK_space` and a window manager that already owns the chord answers `BadAccess`, which the launcher says rather than hides.
- `[settings.rs:pub const SETTINGS]` — the rows of the settings panel, one list for both faces: the window's picture and the terminal's rows are the same rows in the same order, and a row that is in one of them and not in the other is a setting the user reaches from one face only. The rows are the keys of the settings file (`[settings.rs:pub fn Setting::key]`), the shortcut rows are the model's own actions in the model's order, and the last row is the way back to the faces as they were. The list lives here because the two faces kept two copies of it, and the copies drifted: the window's panel grew a zoom row and the terminal's did not.
- `[settings.rs:pub fn percent_of]` — a position in thousandths as the percent it is: the panel steps the position by 25 thousandths, and 25 is two and a half per cent — "2%" was a number the panel said and the window was not at. The separator is the language's, the other way round from the thousands separator ("2.5%" and "2,5%").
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
- `[query.rs:Query::selection]`, `[query.rs:Query::select_to]`,
  `[query.rs:Query::extend_left]`, `[query.rs:Query::cut_selection]` — the
  field's selection: an anchor beside the caret, read in order (a selection
  made backwards is the same selection), replaced by what is typed and taken
  whole by a backspace or a delete. `[query.rs:Query::left]` and `right`
  collapse it instead of stepping over it, and `[query.rs:Query::set_caret]`
  is the place a click asks for (from `src`).
- `[query.rs:Query::word_left]`, `[query.rs:Query::word_right]` — the caret's
  walk by words agrees with the word deletions about where a word begins and
  ends, and counts characters like every other caret move.
- `[query.rs:field_char]`, `[query.rs:one_line]` — what a one-line field
  holds. A character that the terminal reads as something other than text — a
  line break, an escape — is not in the field: in the terminal it would put
  the rest of the row on the row below, and a pasted `ESC [ 2 J` would clear
  the screen; in the window the daemon would be asked a question the field
  does not show. Such a character is the separator between two words: it
  becomes a space when there is text before it, and nothing when there is
  not. The set is the model's own — a query with a control character in it is
  not a query (`[queries.rs:Queries::keeps]`) — and both faces hold the
  field to it: the window through the shared model
  ([query.rs:Query::insert] and [query.rs:Query::insert_str]), the terminal
  through `[query.rs:field_char]` in its own field
  (`rgy_search_ui`'s `App::insert`).
- `[query.rs:completion_in]` — one rule for every Tab completion, the
  command words' ([commands.rs:completion]) and the filter words'
  ([query.rs:filter_completion]): what the candidates that begin with the
  word share from their start, and nothing for a whole word or the start of
  none. It is offered only at the end of a word
  ([query.rs:Query::complete_filter]). `[query.rs:FILTER_WORDS]` is every
  word with a colon the launcher and the engine read, and a test holds it to
  the three tables it comes from.
- `[text.rs:Text]` — every UI sentence is in the table across all 126 supported languages (compiled-in English/Portuguese plus LZSS-packed `locales.rgyi18n` decoded on demand via `[i18n_codec.rs:decode_locale]`, with `Setting::Language` selecting `auto` or any BCP-47 code);
  `[text.rs:no_results_for]` (a question answered with nothing, with the
  question in it) and `[text.rs:empty_hint]` (the line under an empty field)
  came with the launcher's quality pass of 2026-11-28, with the help
  panel's own words (`help_*`), and `empty_hint` names `F1`.
  `[text.rs:terminal_prose_search]` names `> commands · / palette · F1 keys`
  so the terminal's empty field teaches what the window's does (X2);
  `[text.rs:cloud_tag]` (`[cloud]`/`[nuvem]`) and `[text.rs:pack_store_mark]`
  (`TV`) are the marks a row and an answer wear, in the table so the three
  faces paint one word and a Portuguese reader is not left with unexplained
  English (X4). `[text.rs:answer_count_sentence]` is the one count sentence
  both faces draw (X1): a first phase is "still looking", a miss names the
  question, a whole answer is its count, an answer cut at the limit says
  there is more — the window's line under the field and the terminal's
  footer cannot disagree about a capped answer or a miss.
  `[text.rs:daemon_stop_refused]` is what the row says when the daemon was
  not stopped and the tool said nothing (`bins/rgxy/src/escalate.rs` keeps
  the tool's own sentence when it said one): it is the LAST field of the
  table, because a field is appended and never inserted — its index is the
  key of every translation catalog (`scripts/i18n/EGM.md`).
- `[text.rs:Text]`'s notification-area words — `tray_tip`, `tray_title`
  (the menu's title: the product's name, the same in both columns, and the
  platform makes it unchooseable), `tray_search`, `tray_settings`,
  `tray_edit_json` (the item that opens `settings.json` in the system's
  editor says what the user goes there to do — edit it), `tray_quit`. The
  menu's words are the product's, one column per language, and both
  backends read the same table.
- `[text.rs:Text]`'s Wayland words — `wayland_no_gdbus`, `wayland_no_portal`,
  `wayland_bind_refused`, `wayland_portal_lost`: the reasons the portal hotkey
  can be absent or lost, each a full sentence in both columns, and every one
  names the way out — binding `rgxy --toggle` in the compositor. A dead hotkey
  with no reason is a launcher the user cannot fix.
  `theme_override_hard_to_read` is the frame a colour override that breaks
  legibility is told with (`{reason}` filled by the gate's sentence); the
  decision is `[theme.rs:override_legibility_note]` — pure, the model's,
  `None` when the resolved theme is legible (an override that keeps the
  theme readable is the user's word and says nothing).
- `[text.rs:pub fn help_word]` — the sentence a bound key's row says. The
  window's help and the terminal's legend are the same map, and the word
  is in one place: a key that says one thing in one face and another in
  the other is a key the user has to learn twice.
- `[text.rs:pub fn thousands]` — a count in threes, in the language the user
  reads: a comma in English and a dot in Portuguese. The rule is the model's
  because both faces count the same things: the terminal's header grouped
  its count and the window wrote the same number raw ("5151234"), and a
  number spelled two ways is a number the reader has to read twice.
- `[text.rs:pub fn counted]` — a counted thing in the number's own number:
  one is "1 result" and more are "2 results". The words are the
  vocabulary's (`[text.rs:result]` and `[text.rs:results]`,
  `[text.rs:terminal_file_and_folder]` and
  `[text.rs:terminal_files_and_folders]`, `[text.rs:entry]` and
  `[text.rs:entries]`, `[text.rs:byte]` and `[text.rs:bytes]`) and the rule
  is here, so the two faces say it the same way: a vocabulary that knew
  only the plural said "1 results", which is a line that says one thing and
  means another — and the count is the one thing the user reads. The
  number is the model's own spelling (grouped in threes), so a count that
  is written two ways does not come back. The number keeps its size: a
  file's size is a `u64` and the rule takes one, because a size that did
  not fit a smaller type would be a wrong fact — and a wrong fact is worse
  than no fact.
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
- `[app.rs:Mode]`'s `Help` is the keys the window answers, on a panel over the results: it holds the keyboard while it is open ([`app.rs:App::open_help`], `[app.rs:App::help_closed`], `[app.rs:App::help_scroll_by]`), brings its own room from the count the host gives it ([`app.rs:App::set_help_rows`]), covers the rows from the pointer, and does not survive its own window. `Mode::Palette` holds the interactive command/filter completion list ([`app.rs:App::open_palette`], `[app.rs:App::close_palette`], `[app.rs:App::palette_next`], `[app.rs:App::palette_previous`], `[app.rs:App::palette_select`]).
- `[app.rs:App::select_visible]` quick-selects one of the first 9 visible rows (`Alt+1`..`9`); `[app.rs:App::scroll_preview]` scrolls an open preview window (`Preview::start_line`, `Preview::highlight_line`, `Preview::scroll`); `[newtab.rs:NewTab::click_row]` handles modal field/suggestion clicks with `Query`-backed field editing.
- `[app.rs:App::hit]` — what is under a point of the window ([`app.rs:Hit`]): `Hit::PanelRow(idx)` returns absolute panel row indices (`self.panel_top() + row_in_view`) when a modal panel (`Settings`, `Help`, `NewTab`, `Context`, `Palette`) is open, `Hit::Row` selects visible rows, `Hit::Action` hits menu actions, and `Hit::Nothing` elsewhere.
- `[app.rs:App::wheel]` moves the selection `[app.rs:WHEEL_ROWS]` (3) rows a notch, down the list for a positive count, and the window follows it: the row the wheel leaves the mark on is the row `Enter` opens, and it is on the screen. `[results.rs:Results::select]` selects a row by index and keeps it in the window.
- `[elide.rs:cut]` — a name that does not fit in the room a row has is cut in its **middle**: the longest start that leaves room for `[elide.rs:ELLIPSIS]` and for the end (`[elide.rs:end_of]`: the extension, and the segment before it when it is at most `[elide.rs:MAX_INNER]` characters — `archive.tar.gz` keeps `.tar.gz` — and never more than `[elide.rs:MAX_END]`). When the end does not fit, or there is none, the name is cut at its end, the ordinary way. The model has no font: the caller measures (`width`) and the picture draws what `[elide.rs:runs]` says — runs of matched and unmatched characters, the marks of the characters that are left and none on the ellipsis — so the Windows picture and the X11 picture cannot cut a name two ways. The picture used to cut every name at its end, and the end is where the file says what it is.
- `[hotkey.rs:DEFAULT_WINDOW_MS]` — `pub const DEFAULT_WINDOW_MS: u64 = 400`,
  the double-Control window.
- `[layout.rs:BASE_DPI]` — `pub const BASE_DPI: u32 = 96`;
  `[layout.rs:SCALE_PERCENT]` — `pub const SCALE_PERCENT: u32 = 100`.
- `[layout.rs:SELECTION_INSET]` (4) and `[layout.rs:SELECTION_RADIUS]` (8) —
  the selected row's band is inset from the list's edges and rounded, in
  the model's units, the same shape on both faces: a full-bleed square on
  one face and an inset pill on the other are two products.
  `[layout.rs:scrollbar_thumb]` answers the thumb's height and offset
  within the track (`None` when the whole answer fits — a bar over a list
  that fits is a bar that says nothing): the thumb is the visible share of
  the track (at least twelve units so it can be seen) and its place is the
  scrolled share of the room the thumb does not take. One rule, both
  faces; a test holds the ends, the minimum and the fit.
- `[usage.rs:MAX_ENTRIES]` — `pub const MAX_ENTRIES: usize = 512`;
  `[usage.rs:RECENT_SECONDS]` — 30 days.
- `[commands.rs:COMMAND_PREFIX]` — `pub const COMMAND_PREFIX: &str = "/"` (with `[commands.rs:LEGACY_COMMAND_PREFIX]` `">"` retained as a backwards-compatible alias via `[commands.rs:strip_prefix]`, which returns `None` when a `/`-prefixed first word contains a second `/` so Unix path browsing is preserved).
- `[actions.rs:Action]`'s `StartDaemon` is nobody's row, like `Settings` and `Menu`: `/daemon` names it ([commands.rs:COMMANDS]), no key does (`[actions.rs:Action::shortcut]` is empty for it — a thing done once is not a key pressed by accident), and `write_a_command` names it with the others. The window carries it out (`bins/rgxy`'s `start_daemon`); the terminal's seam has no way to start a daemon, and its label is the notice that says the command to type (`notice_daemon`).
- `[source.rs:Source]`'s `indexed`, `layer`, `warnings`, `backend` and
  `pack_store` — what the source knows about itself: how many entries its
  index holds, which layer answered the last question (the names, or the
  content), what the last answer had to say about itself (the answer stops
  at the limit, the content layer could not read a file), which machine
  answered the content layer (the daemon's warm index, or the `rgx` binary
  the launcher runs when the daemon is not there), and whether the daemon
  that answered carries a pack store of its own. The first two are `None`
  by default, the third is empty and the last is `false`, because a source
  that cannot say is not obliged to say — a zero the client invented for an
  index it cannot see would claim an empty index nobody ever saw, the
  layer of an answer that never came is a layer the user did not ask
  about, and a mark about a pack store behind an answer nobody got is a
  mark about nothing. The daemon says all five, and the terminal says them
  in its footer the way the window says them in its line under the field.
- `[settings.rs:HEADER]` — `pub const HEADER: &str = "# rgy settings v1"`.
- The advanced rows are a running list the mode makes room for, and the
  order is load-bearing because the panel is walked by index:
  `Setting::Advanced` is in the fixed table, then the tabs', then with the
  mode on `Setting::StopDaemon`, `Setting::IndexInfo`, `Setting::IndexDelete`,
  `Setting::Export`, `Setting::Import`, and `Setting::Defaults` last in both
  modes. A row inserted anywhere but that tail moves every row below it, so
  the tests find a row by what it is rather than by a count.
- `[bindings.rs:Bindings]` — the keys the user bound the field's actions to,
  and the defaults the launcher has always had (`ctrl+w` and `ctrl+backspace`
  both delete the word, `ctrl+delete` deletes the word after the caret,
  `ctrl+u` clears, `ctrl+a`/`ctrl+e` are home and end, `ctrl+left`/`ctrl+right`
  walk by words, `ctrl+up`/`ctrl+down` are the history). The vocabulary is the
  launcher's own (`[bindings.rs:Shortcut::ALL]`): a shortcut nobody can press
  is a binding to nothing, and the file names only the ones that exist. The
  table is the shortcut's, not the action's — two shortcuts can be the same
  action, and a key the user gives to another action leaves the first one
  (`[bindings.rs:Bindings::bind]`). The window and the terminal read the same
  table, so the same key means the same thing in both.

- `[stars.rs:Stars]` — a star is the user's word about a file, and the policy is the model's: a starred result the engine returned comes **first**, the starred ones keeping the engine's order among themselves and everything else keeping the order it had, and a starred file the question did not match is not shown at all — a search is a search. The four vectors of an `[source.rs:Answer]` are permuted together, so a row's span and its context travel with its path. The set is a value and the file that carries it is the **binary's**: `[app.rs:pub fn App::toggle_star]` and `[app.rs:pub fn App::star_row]` flip the set and the row's own flag, and touch no file, no socket and no clock.
- `[settings.rs:SettingsCategory]`, `[settings.rs:RowVisual]`, `[settings.rs:rows_for]`, `[settings.rs:visual_for]`, `[settings.rs:visual_for_with_default]`, `[settings.rs:visuals_for]`, and `[settings.rs:reset_setting]` organize the settings panel by category tabs (`All`, `General`, `Appearance`, `Search & Tabs`, `Shortcuts`, `Advanced`), live filtering (`/` or `Ctrl+F`), per-row reset (`Backspace`), modified markers, 1-line descriptions, and rich visual controls (`Toggle`, `Slider`, `Swatch`) using only `no_std` + `alloc`. `[app.rs:App::set_palette_rows]` updates modal picker rows in place while keeping `Mode::Palette` open on empty filter matches.
- `[backdrop.rs:analyze]` and `[backdrop.rs:resolve_adaptive_theme]` implement `no_std` desktop backdrop color sensing (`AdaptiveMode`, `AdaptiveStrategy`) with median luminance (138/118 hysteresis), dominant hue/saturation, variance-driven translucent alpha, one-click `Suggest` banner data, and `>adapt` (`Action::AdaptBackdrop`).
- `[vision.rs:VisionProfile]` and `[vision.rs:VisionSurface]` (`Off`, `Protanopia`, `Deuteranopia`, `Tritanopia`, `Achromatopsia`, `Custom`; four high-legibility surfaces; 12 curated swatches via `[vision.rs:swatch_name]`), `[theme.rs:wcag_luminance]`, `[theme.rs:meets_contrast_tenths]`, `>vision` (`Action::Vision`), and `non_color_cues` enforce WCAG AA/AAA legibility thresholds, color-vision-deficiency separation checks, and shape cues alongside color.
- `[calc.rs:evaluate_sheet_with]` — RGXY Calculator supports 1-line, 0-arg, optional `fn`/`func`/`def` prefixed, and multi-line function declarations (`{ ... }` braced and Python-style indented blocks) with scoped local variables, explicit `return`/`retorna`/`retornar`, and `ƒ(...)` declaration badges in the results column (excluded from `ans`/`block_sum`/`grand_total`); on multi-line or `=`-prefixed sheets, assignments referencing unbound identifiers (`expr_can_be_lazy_formula`) are stored in `state.formulas` with a `ƒ` badge and evaluated lazily in the caller's active scope (depth-bounded by `MAX_DEPTH` against cycles); when line 1 is strictly mathematical (or the sheet starts with `=`), `natural_mode` enables written PT/EN operators (`mais`, `menos`, `vezes`, `dividido por`, `multiplicado por`, `elevado a`, `por cento`, `em`/`para`, `de`/`da`/`do`), unparenthesized written unary calls (`raiz de 9`, `dobro de a`, etc.), localized block aggregates (`soma`, `media`, `mediana`, `contagem`, `totalgeral`), accented Latin identifiers (`fold_ident_ascii`), and notepad-style `label: expr` lines without ever hijacking non-math file searches.

- `[cas_extras.rs:PlotCall]`, `[cas_extras.rs:PlotRefusal]`,
  `[cas_extras.rs:try_eval_plot_call]` — `plot(...)`, `polar(...)`,
  `param(...)` and `plot3d(...)` are tried before the parser, so a plot call
  that is well formed and cannot be drawn is **refused on its own line** and
  not answered as `unknown: plot`. The five reasons are `Arguments` (the
  arguments do not fit the signature: a `param` whose expressions are not
  pairs, a `plot3d` with a number of arguments it does not take), `Reversed`
  (`plot(x, 2, 1)`), `TooNarrow` (the samples would not be distinct numbers —
  `plot(x, 2e17, 2e17 + 30)`; `[cas_extras.rs:walkable_range]` asks for a step
  of at least twice `[cas_extras.rs:space_at]`), `TooWide` (a width that is
  not a number — `-1e308` to `1e308`), and `NothingToDraw` (no sample of the
  curve is a value the picture holds). A range as narrow as `1e-10` and as
  wide as `1e308` plots. `[text.rs:plot_refusal]` is the sentence, in English
  and in Portuguese; `[calc.rs:evaluate_sheet_with]` puts it on the line's own
  diagnostic and leaves the result empty, which is why a reader never gets the
  parser's `unknown: plot` for a function the tool has.
- `[cas_extras.rs:CalcPlot::view_bounds]` — a viewport grows **out of the
  range's own start** and not out of its middle: a middle is
  `(start + end) / 2`, and two ends of one sign can add up past the widest
  number, which is how `plot(sin(x), 1e308, 1.7e308)` drew into a viewport of
  `inf`. The zoom is clamped to `0.05..=50`, and the share of the range that
  lies outside the viewport is `0.5 - 0.5 / zoom` on each side.
- `[cas_extras.rs:nice_ticks]`, `[cas_extras.rs:format_tick_num]`,
  `[cas_extras.rs:pow10]` — ticks come from π fractions or `1/2/5 × 10ⁿ`
  steps; the cells between them are counted in **saturating** arithmetic and a
  range wider than the number line answers no ticks (`-1e308` to `1.5e308`
  used to overflow the count, a panic in a debug build). A label carries the
  digits **the step** is worth, in the exponential form when a short decimal
  would not say them: three fixed decimals for every step below `0.001` made
  a range from `0` to `1e-8` a row of `0`s. `[cas_extras.rs:pow10]` takes its
  power in two factors below `10^-308`, because `10^-321` as `1 / 10^321` is
  `1 / inf`.
- `[cas/mod.rs:Rat::from_f64_exact]` — a number that is not zero never
  converts to zero. Both tolerances are absolute next to a rounded value of
  `0`, so `1e-10` scaled by ten is `1e-9`, which is within `1e-9` of nothing,
  and reading it as `0/10` turned every number of that size into zero:
  `rat(1e-10)` answered `0`, and `plot(x, 0, 9.9e-11)` had an empty range.
  `[cas/mod.rs:Expr::from_f64]` keeps what does not convert exactly as a
  float, which is what keeps a tiny value a value.

## Side Effects
- None (no explicit side effects in the source)

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
