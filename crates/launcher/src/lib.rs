// SPDX-License-Identifier: Apache-2.0

//! The launcher's model.
//!
//! Everything here is a decision, and not one of them touches the machine:
//! what the user typed, what the engine answered, which result is
//! selected, what the window's geometry is, and whether two Control
//! presses in a row were the hotkey. The window, the font and the daemon
//! client are the machine — they live in the binary and in the platform
//! crates — and this crate is the part that can be tested without one.
//!
//! The crate is `no_std` + `alloc` for that reason, and it goes into the
//! bare-metal gate with the rest of the library tree.

#![no_std]

extern crate alloc;

pub mod actions;
pub mod app;
pub mod backdrop;
pub mod bindings;
pub mod calc;
pub mod calc_vocab;
pub mod cas;
pub mod cas_extras;
pub mod cas_skin;
pub mod commands;
pub mod elide;
pub mod highlight;
pub mod hotkey;
pub mod i18n_codec;
pub mod icons;
pub mod lang_pref;
pub mod lang_table;
pub mod latency;
pub mod layer;
pub mod layout;
pub mod mark;
pub mod newtab;
pub mod order;
pub mod queries;
pub mod query;
pub mod results;
pub mod settings;
pub mod source;
pub mod stars;
pub mod tabfilter;
pub mod tabs;
pub mod text;
pub mod theme;
pub mod tools;
pub mod usage;
pub mod vision;

pub use actions::Action;
pub use app::{App, Mode, Preview, PreviewTab, show_hover_new_tab};
pub use backdrop::{AdaptiveMode, AdaptiveStrategy, BackdropAnalysis};
pub use bindings::{Binding, Bindings, Shortcut};
pub use calc::{
    CalcLine, CalcPaneView, CalcResult, CalcSheet, CalcSpanKind, DecimalSep,
    evaluate as evaluate_calc, evaluate_sheet as evaluate_calc_sheet,
    evaluate_sheet_at as evaluate_calc_sheet_at, evaluate_sheet_with as evaluate_calc_sheet_with,
    evaluate_sheet_with_context as evaluate_calc_sheet_with_context,
    evaluate_sheet_with_prelude as evaluate_calc_sheet_with_prelude,
    evaluate_sheet_with_rates as evaluate_calc_sheet_with_rates,
    highlight_result as highlight_calc_result, next_line_indent as calc_next_line_indent,
};
pub use cas_extras::{
    CalcPlot, CalcPlotSeries, CurrencyTable, cas_autocomplete_candidates, cas_signature_hint,
    constants_summary, matching_bracket, physical_constant, render_plot_braille, sheet_to_latex,
    try_eval_currency_line,
};
pub use cas_skin::{
    BackgroundPattern, CAS_SKIN_EXT, CAS_SKIN_FORMAT, CasSkinBundle, CasSkinManifest,
    CasSkinVisual, builtin_skins, decode_cas_theme_zip, encode_cas_theme_zip,
    encode_cas_theme_zip_compressed, has_cas_draft_ext, has_cas_theme_ext, slugify_skin_name,
};
pub use commands::{COMMANDS, Command};
pub use elide::Cut;
pub use highlight::{TokenKind, highlight_line};
pub use hotkey::DoubleCtrl;
pub use icons::{
    CustomIconSpec, IconConfig, IconImage, IconSlot, IconStyle, ResolvedIcons, decode_icon_image,
    looks_like_icon_path,
};
pub use lang_pref::{LangOrder, LangPref};
pub use latency::{Latency, LatencyDisplay, LatencyMeter};
pub use layer::{Layer, SearchMode, Split};
pub use layout::{Layout, PlusSide};
pub use newtab::{
    Field, NewTab, PRESET_FILTERS, SavedPreset, filter_warning_text, suggestions_for,
};
pub use order::Sort;
pub use queries::Queries;
pub use query::{Query, ShortFilter};
pub use results::{Results, Row};
pub use settings::{
    AdapterPolicy, CloudFilter, CornerStyle, DEFAULT_RESULTS_LIMIT, DEFAULT_WHEEL_DELTA,
    DecimalPoint, EmptyView, Fzf, HOTKEY_PRESETS, Hotkey, HotkeyPreset, MAX_RESULTS_LIMIT,
    MAX_WHEEL_DELTA, MIN_RESULTS_LIMIT, MIN_WHEEL_DELTA, NewlineKey, Overlay, Overrides,
    PreviewLayout, RESULTS_LIMIT_STEPS, RowKind, RowVisual, SETTINGS, Setting, Settings,
    SettingsCategory, SparkStyle, SymlinkFilter, TapKey, ZOOM_STEPS, Zoom, percent_of,
    step_results_limit,
};
pub use source::{Answer, Source};
pub use stars::Stars;
pub use tabfilter::{
    ClipboardTabPayload, DuplicateKind, DuplicateMatch, ExpandedFilters, HEADER_V2, KnownDirs,
    ParsedTabEntry, ParsedTabFilter, ParsedTabPack, RGXY_URI_PREFIX, TAB_MARKER, TABFILTER_EXT,
    TABPACK_EXT, TabMeta, decode_uri, describe_conflict_diff, encode_uri, expand_portable_filters,
    find_duplicate, has_tabfilter_ext, has_tabfilter_or_pack_ext, has_tabpack_ext, is_rgxy_uri,
    make_filters_portable, parse as parse_tabfilter, parse_clipboard_payload,
    parse_many as parse_tabfilter_pack,
    parse_many_with_fallback_label as parse_tabfilter_pack_with_fallback_label,
    parse_with_fallback_label as parse_tabfilter_with_fallback_label, render as render_tabfilter,
    render_pack as render_tabfilter_pack, render_tabs_pack as render_tabs_tabpack,
    render_with_meta as render_tabfilter_with_meta, slugify_tab_name, unique_duplicate_label,
};
pub use text::{Lang, LangMeta, Text, answer_count_sentence, counted, thousands};
pub use theme::{CasSyntax, CasSyntaxColors, CasSyntaxOverrides, Palette, Rgb, Theme};
pub use tools::{ContentBackend, content_backend};
pub use vision::{
    VISION_SWATCHES, VisionPrefs, VisionProfile, VisionSurface, VisionSwatch, apply_vision,
};
