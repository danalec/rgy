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
pub mod commands;
pub mod elide;
pub mod highlight;
pub mod hotkey;
pub mod i18n_codec;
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
pub mod tabs;
pub mod text;
pub mod theme;
pub mod tools;
pub mod usage;
pub mod vision;

pub use actions::Action;
pub use app::{App, Mode, Preview};
pub use backdrop::{AdaptiveMode, AdaptiveStrategy, BackdropAnalysis};
pub use bindings::{Binding, Bindings, Shortcut};
pub use calc::{CalcResult, evaluate as evaluate_calc};
pub use commands::{COMMANDS, Command};
pub use elide::Cut;
pub use highlight::{TokenKind, highlight_line};
pub use hotkey::DoubleCtrl;
pub use lang_pref::{LangOrder, LangPref};
pub use latency::{Latency, LatencyDisplay, LatencyMeter};
pub use layer::{Layer, SearchMode, Split};
pub use layout::{Layout, PlusSide};
pub use newtab::{Field, NewTab, PRESET_FILTERS, suggestions_for};
pub use order::Sort;
pub use queries::Queries;
pub use query::{Query, ShortFilter};
pub use results::{Results, Row};
pub use settings::{
    CloudFilter, CornerStyle, EmptyView, Fzf, Hotkey, NewlineKey, Overlay, Overrides,
    PreviewLayout, RowKind, RowVisual, SETTINGS, Setting, Settings, SettingsCategory, SparkStyle,
    SymlinkFilter, TapKey, ZOOM_STEPS, Zoom, percent_of,
};
pub use source::{Answer, Source};
pub use stars::Stars;
pub use text::{Lang, LangMeta, Text, answer_count_sentence, counted, thousands};
pub use theme::{Palette, Rgb, Theme};
pub use tools::{ContentBackend, content_backend};
pub use vision::{
    VISION_SWATCHES, VisionPrefs, VisionProfile, VisionSurface, VisionSwatch, apply_vision,
};
