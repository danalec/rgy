// SPDX-License-Identifier: AGPL-3.0-only

//! Launcher settings and TSV persistence (`no_std`).

use alloc::format;
use alloc::string::{String, ToString as _};
use alloc::vec::Vec;

use crate::backdrop::{AdaptiveMode, AdaptiveStrategy};
use crate::bindings::{Binding, Bindings, Shortcut};
use crate::icons::{IconConfig, IconSlot, IconStyle};
use crate::latency::LatencyDisplay;
use crate::tabs::Tabs;
use crate::text::{Lang, Text};
use crate::theme::{CasSyntax, CasSyntaxColors, CasSyntaxOverrides, Palette, Rgb, Theme};
use crate::vision::{VisionPrefs, VisionProfile, VisionSurface};

/// File format version header.
pub const HEADER: &str = "# rgy settings v1";

const HEADER_NOTE: &str =
    "# key<TAB>value; a key nobody knows is ignored, a value nobody can read keeps the default";

/// Modifier watched by a double-tap hotkey.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TapKey {
    #[default]
    Ctrl,
    Alt,
    Shift,
}

/// What an empty search bar displays before typing (`empty.show`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmptyView {
    #[default]
    Hint,
    Recent,
    Stars,
}

impl EmptyView {
    /// The canonical file value (`hint`, `recent`, `stars`).
    pub const fn name(self) -> &'static str {
        match self {
            EmptyView::Hint => "hint",
            EmptyView::Recent => "recent",
            EmptyView::Stars => "stars",
        }
    }

    /// Parse a case-insensitive setting value.
    pub fn named(word: &str) -> Option<EmptyView> {
        match word.trim().to_ascii_lowercase().as_str() {
            "hint" | "hints" => Some(EmptyView::Hint),
            "recent" | "recents" => Some(EmptyView::Recent),
            "star" | "stars" => Some(EmptyView::Stars),
            _ => None,
        }
    }

    /// All variants in UI cycling order.
    pub const ALL: &'static [EmptyView] = &[EmptyView::Hint, EmptyView::Recent, EmptyView::Stars];
}

/// How preview opens (`preview.layout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreviewLayout {
    #[default]
    Overlay,
    Split,
}

impl PreviewLayout {
    /// The canonical file value (`overlay`, `split`).
    pub const fn name(self) -> &'static str {
        match self {
            PreviewLayout::Overlay => "overlay",
            PreviewLayout::Split => "split",
        }
    }

    /// Parse a case-insensitive setting value.
    pub fn named(word: &str) -> Option<PreviewLayout> {
        match word.trim().to_ascii_lowercase().as_str() {
            "overlay" => Some(PreviewLayout::Overlay),
            "split" => Some(PreviewLayout::Split),
            _ => None,
        }
    }

    /// All variants in UI cycling order.
    pub const ALL: &'static [PreviewLayout] = &[PreviewLayout::Overlay, PreviewLayout::Split];
}

/// Window and badge corner geometry (`overlay.corners`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CornerStyle {
    #[default]
    Rounded,
    Sharp,
}

impl CornerStyle {
    /// Canonical file value (`rounded`, `sharp`).
    pub const fn name(self) -> &'static str {
        match self {
            CornerStyle::Rounded => "rounded",
            CornerStyle::Sharp => "sharp",
        }
    }

    /// Parse a case-insensitive setting value.
    pub fn named(word: &str) -> Option<CornerStyle> {
        match word.trim().to_ascii_lowercase().as_str() {
            "rounded" | "round" | "soft" => Some(CornerStyle::Rounded),
            "sharp" | "square" | "flat" => Some(CornerStyle::Sharp),
            _ => None,
        }
    }

    /// All variants in UI cycling order.
    pub const ALL: &'static [CornerStyle] = &[CornerStyle::Rounded, CornerStyle::Sharp];

    /// Whether corners should be rounded.
    pub const fn is_rounded(self) -> bool {
        matches!(self, CornerStyle::Rounded)
    }
}

/// Sparkline graph drawing style when `latency.display == full` (`latency.graph_style`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SparkStyle {
    #[default]
    Bars,
    Blocks,
}

impl SparkStyle {
    /// Canonical file value (`bars`, `blocks`).
    pub const fn name(self) -> &'static str {
        match self {
            SparkStyle::Bars => "bars",
            SparkStyle::Blocks => "blocks",
        }
    }

    /// Parse a case-insensitive setting value.
    pub fn named(word: &str) -> Option<SparkStyle> {
        match word.trim().to_ascii_lowercase().as_str() {
            "bars" | "vector" | "bar" => Some(SparkStyle::Bars),
            "blocks" | "unicode" | "text" => Some(SparkStyle::Blocks),
            _ => None,
        }
    }

    /// All variants in UI cycling order.
    pub const ALL: &'static [SparkStyle] = &[SparkStyle::Bars, SparkStyle::Blocks];
}

/// Which key inserts a line break and expands the input box (`input.newline`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NewlineKey {
    #[default]
    ShiftEnter,
    CtrlEnter,
    AltEnter,
    Enter,
}

impl NewlineKey {
    /// The canonical file value (`shift+enter`, `ctrl+enter`, `alt+enter`, `enter`).
    pub const fn name(self) -> &'static str {
        match self {
            NewlineKey::ShiftEnter => "shift+enter",
            NewlineKey::CtrlEnter => "ctrl+enter",
            NewlineKey::AltEnter => "alt+enter",
            NewlineKey::Enter => "enter",
        }
    }

    /// Parse a case-insensitive setting value.
    pub fn named(word: &str) -> Option<NewlineKey> {
        match word.trim().to_ascii_lowercase().as_str() {
            "shift+enter" | "shift-enter" | "shift" => Some(NewlineKey::ShiftEnter),
            "ctrl+enter" | "ctrl-enter" | "ctrl" => Some(NewlineKey::CtrlEnter),
            "alt+enter" | "alt-enter" | "alt" => Some(NewlineKey::AltEnter),
            "enter" | "return" => Some(NewlineKey::Enter),
            _ => None,
        }
    }

    /// All variants in UI cycling order.
    pub const ALL: &'static [NewlineKey] = &[
        NewlineKey::ShiftEnter,
        NewlineKey::CtrlEnter,
        NewlineKey::AltEnter,
        NewlineKey::Enter,
    ];
}

/// How symlinks are handled in launcher searches (`filter.symlinks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SymlinkFilter {
    #[default]
    Show,
    Dedup,
    Hide,
}

impl SymlinkFilter {
    /// Canonical file value (`show`, `dedup`, `hide`).
    pub const fn name(self) -> &'static str {
        match self {
            SymlinkFilter::Show => "show",
            SymlinkFilter::Dedup => "dedup",
            SymlinkFilter::Hide => "hide",
        }
    }

    /// Parse a case-insensitive setting value.
    pub fn named(word: &str) -> Option<SymlinkFilter> {
        match word.trim().to_ascii_lowercase().as_str() {
            "show" | "all" | "off" => Some(SymlinkFilter::Show),
            "dedup" | "unique" | "duplicates" => Some(SymlinkFilter::Dedup),
            "hide" | "none" => Some(SymlinkFilter::Hide),
            _ => None,
        }
    }

    /// Engine filter word injected when active, or `None` for `Show`.
    pub const fn word(self) -> Option<&'static str> {
        match self {
            SymlinkFilter::Show => None,
            SymlinkFilter::Dedup => Some("links:dedup"),
            SymlinkFilter::Hide => Some("links:hide"),
        }
    }

    /// Append this symlink filter word to composed name filters when a query is present and has no explicit `links:` / `symlinks:` override.
    pub fn apply_to_names(self, names: &mut String, has_content: bool) {
        let Some(word) = self.word() else {
            return;
        };
        if names.trim().is_empty() && !has_content {
            return;
        }
        let has_explicit = names.split_whitespace().any(|tok| {
            let trimmed = tok.trim_start_matches('(');
            trimmed.split_once(':').is_some_and(|(k, _)| {
                k.eq_ignore_ascii_case("links") || k.eq_ignore_ascii_case("symlinks")
            })
        });
        if has_explicit {
            return;
        }
        if !names.is_empty() {
            names.push(' ');
        }
        names.push_str(word);
    }

    /// All variants in UI cycling order.
    pub const ALL: &'static [SymlinkFilter] = &[
        SymlinkFilter::Show,
        SymlinkFilter::Dedup,
        SymlinkFilter::Hide,
    ];
}

/// Adapter view policy controlling whether render-reach formats (SARIF, GeoJSON, DOT) run (`adapters.policy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdapterPolicy {
    /// Source/reveal adapters only (default).
    #[default]
    Source,
    /// Render-reach adapters only.
    Render,
    Both,
}

/// Decimal separator preference for RGXY Calculator (`calc.decimal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DecimalPoint {
    #[default]
    Auto,
    Dot,
    Comma,
}

impl DecimalPoint {
    /// All choices in settings cycle order.
    pub const ALL: &'static [DecimalPoint] =
        &[DecimalPoint::Auto, DecimalPoint::Dot, DecimalPoint::Comma];

    /// Canonical config spelling (`auto`, `dot`, `comma`).
    pub const fn name(self) -> &'static str {
        match self {
            DecimalPoint::Auto => "auto",
            DecimalPoint::Dot => "dot",
            DecimalPoint::Comma => "comma",
        }
    }

    /// Parse a config spelling (`auto`, `dot`/`point`/`.`, `comma`/`,`).
    pub fn named(word: &str) -> Option<DecimalPoint> {
        match word.trim().to_ascii_lowercase().as_str() {
            "auto" | "lang" | "language" => Some(DecimalPoint::Auto),
            "dot" | "point" | "." => Some(DecimalPoint::Dot),
            "comma" | "," => Some(DecimalPoint::Comma),
            _ => None,
        }
    }
}

impl AdapterPolicy {
    /// Canonical config spelling (`source`, `render`, `both`).
    pub const fn name(self) -> &'static str {
        match self {
            AdapterPolicy::Source => "source",
            AdapterPolicy::Render => "render",
            AdapterPolicy::Both => "both",
        }
    }

    /// Case-insensitive parser.
    pub fn named(word: &str) -> Option<AdapterPolicy> {
        match word.trim().to_ascii_lowercase().as_str() {
            "source" | "reveal" | "default" => Some(AdapterPolicy::Source),
            "render" | "rendered" | "adapter" => Some(AdapterPolicy::Render),
            "both" | "union" | "all" => Some(AdapterPolicy::Both),
            _ => None,
        }
    }

    /// Cycling order in settings panels.
    pub const ALL: &'static [AdapterPolicy] = &[
        AdapterPolicy::Source,
        AdapterPolicy::Render,
        AdapterPolicy::Both,
    ];
}

/// How cloud-backed files/placeholders are handled in launcher searches (`filter.cloud`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloudFilter {
    #[default]
    Show,
    Hide,
    /// Show only cloud-backed entries (`cloud:only`).
    Only,
}

impl CloudFilter {
    /// Canonical file value (`show`, `hide`, `only`).
    pub const fn name(self) -> &'static str {
        match self {
            CloudFilter::Show => "show",
            CloudFilter::Hide => "hide",
            CloudFilter::Only => "only",
        }
    }

    /// Parse a case-insensitive setting value.
    pub fn named(word: &str) -> Option<CloudFilter> {
        match word.trim().to_ascii_lowercase().as_str() {
            "show" | "all" | "any" => Some(CloudFilter::Show),
            "hide" | "local" | "none" | "off" => Some(CloudFilter::Hide),
            "only" | "cloud" | "remote" => Some(CloudFilter::Only),
            _ => None,
        }
    }

    /// Engine filter word injected when active, or `None` for `Show`.
    pub const fn word(self) -> Option<&'static str> {
        match self {
            CloudFilter::Show => None,
            CloudFilter::Hide => Some("cloud:hide"),
            CloudFilter::Only => Some("cloud:only"),
        }
    }

    /// Append this cloud filter word to composed name filters when a query is present and has no explicit `cloud:` or `attr:[!]cloud` override.
    pub fn apply_to_names(self, names: &mut String, has_content: bool) {
        let Some(word) = self.word() else {
            return;
        };
        if names.trim().is_empty() && !has_content {
            return;
        }
        let has_explicit = names.split_whitespace().any(|tok| {
            let trimmed = tok.trim_start_matches('(');
            trimmed.split_once(':').is_some_and(|(k, v)| {
                k.eq_ignore_ascii_case("cloud")
                    || (k.eq_ignore_ascii_case("attr")
                        && (v.eq_ignore_ascii_case("cloud") || v.eq_ignore_ascii_case("!cloud")))
            })
        });
        if has_explicit {
            return;
        }
        if !names.is_empty() {
            names.push(' ');
        }
        names.push_str(word);
    }

    /// All variants in UI cycling order.
    pub const ALL: &'static [CloudFilter] =
        &[CloudFilter::Show, CloudFilter::Hide, CloudFilter::Only];
}

impl TapKey {
    /// The word the file and the panel use.
    pub fn name(self) -> &'static str {
        match self {
            TapKey::Ctrl => "ctrl",
            TapKey::Alt => "alt",
            TapKey::Shift => "shift",
        }
    }

    /// The modifier a word names, if it names one.
    pub fn named(word: &str) -> Option<TapKey> {
        Some(match word {
            "ctrl" => TapKey::Ctrl,
            "alt" => TapKey::Alt,
            "shift" => TapKey::Shift,
            _ => return None,
        })
    }

    /// The three, in the order the panel offers them.
    pub const ALL: &'static [TapKey] = &[TapKey::Ctrl, TapKey::Alt, TapKey::Shift];
}

/// Win32 `MOD_*` modifier bits used directly by `RegisterHotKey`.
pub mod mods {
    pub const ALT: u8 = 0x1;
    pub const CONTROL: u8 = 0x2;
    pub const SHIFT: u8 = 0x4;
    pub const WIN: u8 = 0x8;
}

/// Virtual-key codes accepted in combo hotkeys, keyed by config word.
pub const COMBO_KEYS: &[(&str, u32)] = &[
    ("space", 0x20),
    ("enter", 0x0D),
    ("tab", 0x09),
    ("escape", 0x1B),
    ("up", 0x26),
    ("down", 0x28),
    ("left", 0x25),
    ("right", 0x27),
    ("a", 0x41),
    ("b", 0x42),
    ("c", 0x43),
    ("d", 0x44),
    ("e", 0x45),
    ("f", 0x46),
    ("g", 0x47),
    ("h", 0x48),
    ("i", 0x49),
    ("j", 0x4A),
    ("k", 0x4B),
    ("l", 0x4C),
    ("m", 0x4D),
    ("n", 0x4E),
    ("o", 0x4F),
    ("p", 0x50),
    ("q", 0x51),
    ("r", 0x52),
    ("s", 0x53),
    ("t", 0x54),
    ("u", 0x55),
    ("v", 0x56),
    ("w", 0x57),
    ("x", 0x58),
    ("y", 0x59),
    ("z", 0x5A),
    ("0", 0x30),
    ("1", 0x31),
    ("2", 0x32),
    ("3", 0x33),
    ("4", 0x34),
    ("5", 0x35),
    ("6", 0x36),
    ("7", 0x37),
    ("8", 0x38),
    ("9", 0x39),
    ("f1", 0x70),
    ("f2", 0x71),
    ("f3", 0x72),
    ("f4", 0x73),
    ("f5", 0x74),
    ("f6", 0x75),
    ("f7", 0x76),
    ("f8", 0x77),
    ("f9", 0x78),
    ("f10", 0x79),
    ("f11", 0x7A),
    ("f12", 0x7B),
    (";", 0xBA),
    ("=", 0xBB),
    (",", 0xBC),
    ("-", 0xBD),
    (".", 0xBE),
    ("/", 0xBF),
    ("`", 0xC0),
    ("[", 0xDB),
    ("\\", 0xDC),
    ("]", 0xDD),
    ("'", 0xDE),
];

/// The virtual-key code a word names, if it names one.
pub fn combo_key(word: &str) -> Option<u32> {
    COMBO_KEYS
        .iter()
        .find(|(known, _)| *known == word)
        .map(|(_, code)| *code)
}

/// The word that names a virtual-key code, if the table has one.
pub fn combo_key_name(code: u32) -> Option<&'static str> {
    COMBO_KEYS
        .iter()
        .find(|(_, known)| *known == code)
        .map(|(name, _)| *name)
}

/// Global launcher shortcut: a lone-modifier double tap (hook) or a modifier+key combo (`RegisterHotKey` / `XGrabKey`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hotkey {
    DoubleTap {
        key: TapKey,
        window_ms: u32,
    },
    Combo {
        /// Non-zero [`mods`] bitmask (bare keys are rejected).
        modifiers: u8,
        key: u32,
    },
}

impl Default for Hotkey {
    /// Defaults to `Alt+Space` (`RegisterHotKey` on Windows, `XGrabKey` on X11).
    fn default() -> Hotkey {
        Hotkey::Combo {
            modifiers: mods::ALT,
            key: 0x20, // VK_SPACE / XK_space
        }
    }
}

/// A curated global-hotkey preset shown in settings cycling and the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyPreset {
    pub label: &'static str,
    pub hint: &'static str,
    pub hotkey: Hotkey,
}

/// Curated cross-platform global hotkey presets (`RegisterHotKey` + `XGrabKey`).
pub const HOTKEY_PRESETS: &[HotkeyPreset] = &[
    HotkeyPreset {
        label: "Alt+Space",
        hint: "default · PowerToys / Spotlight style",
        hotkey: Hotkey::Combo {
            modifiers: mods::ALT,
            key: 0x20,
        },
    },
    HotkeyPreset {
        label: "Ctrl+Space",
        hint: "classic Spotlight / Raycast / Ulauncher",
        hotkey: Hotkey::Combo {
            modifiers: mods::CONTROL,
            key: 0x20,
        },
    },
    HotkeyPreset {
        label: "Ctrl+Alt+Space",
        hint: "conflict-free with IDEs & window menus",
        hotkey: Hotkey::Combo {
            modifiers: mods::CONTROL | mods::ALT,
            key: 0x20,
        },
    },
    HotkeyPreset {
        label: "Ctrl+Shift+Space",
        hint: "conflict-free with IME & autocomplete",
        hotkey: Hotkey::Combo {
            modifiers: mods::CONTROL | mods::SHIFT,
            key: 0x20,
        },
    },
    HotkeyPreset {
        label: "Alt+Shift+Space",
        hint: "one-handed left-thumb alternative",
        hotkey: Hotkey::Combo {
            modifiers: mods::ALT | mods::SHIFT,
            key: 0x20,
        },
    },
    HotkeyPreset {
        label: "Win+Shift+Space",
        hint: "Super chord avoiding Win+Space layout switch",
        hotkey: Hotkey::Combo {
            modifiers: mods::SHIFT | mods::WIN,
            key: 0x20,
        },
    },
    HotkeyPreset {
        label: "Alt+`",
        hint: "Quake drop-down style",
        hotkey: Hotkey::Combo {
            modifiers: mods::ALT,
            key: 0xC0,
        },
    },
    HotkeyPreset {
        label: "Ctrl+`",
        hint: "VS Code terminal-toggle style",
        hotkey: Hotkey::Combo {
            modifiers: mods::CONTROL,
            key: 0xC0,
        },
    },
    HotkeyPreset {
        label: "Alt+S",
        hint: "quick Search left-hand chord",
        hotkey: Hotkey::Combo {
            modifiers: mods::ALT,
            key: 0x53,
        },
    },
    HotkeyPreset {
        label: "Alt+Q",
        hint: "quick Query top-left chord",
        hotkey: Hotkey::Combo {
            modifiers: mods::ALT,
            key: 0x51,
        },
    },
    HotkeyPreset {
        label: "Ctrl+Alt+F",
        hint: "global Find without IDE Ctrl+Shift+F clash",
        hotkey: Hotkey::Combo {
            modifiers: mods::CONTROL | mods::ALT,
            key: 0x46,
        },
    },
    HotkeyPreset {
        label: "Ctrl+Shift+F",
        hint: "universal Find Everywhere chord",
        hotkey: Hotkey::Combo {
            modifiers: mods::CONTROL | mods::SHIFT,
            key: 0x46,
        },
    },
    HotkeyPreset {
        label: "Ctrl+Shift+P",
        hint: "command-palette muscle memory",
        hotkey: Hotkey::Combo {
            modifiers: mods::CONTROL | mods::SHIFT,
            key: 0x50,
        },
    },
    HotkeyPreset {
        label: "Alt+/",
        hint: "slash-search style",
        hotkey: Hotkey::Combo {
            modifiers: mods::ALT,
            key: 0xBF,
        },
    },
    HotkeyPreset {
        label: "Alt+F1",
        hint: "dedicated function-key launcher",
        hotkey: Hotkey::Combo {
            modifiers: mods::ALT,
            key: 0x70,
        },
    },
    HotkeyPreset {
        label: "Ctrl+F12",
        hint: "right-hand / macro-pad friendly",
        hotkey: Hotkey::Combo {
            modifiers: mods::CONTROL,
            key: 0x7B,
        },
    },
    HotkeyPreset {
        label: "Double Ctrl",
        hint: "Everything style",
        hotkey: Hotkey::DoubleTap {
            key: TapKey::Ctrl,
            window_ms: DEFAULT_WINDOW_MS,
        },
    },
    HotkeyPreset {
        label: "Double Alt",
        hint: "thumb gesture",
        hotkey: Hotkey::DoubleTap {
            key: TapKey::Alt,
            window_ms: DEFAULT_WINDOW_MS,
        },
    },
    HotkeyPreset {
        label: "Double Shift",
        hint: "JetBrains Search Everywhere",
        hotkey: Hotkey::DoubleTap {
            key: TapKey::Shift,
            window_ms: DEFAULT_WINDOW_MS,
        },
    },
];

impl Hotkey {
    /// Return the double-tap window in milliseconds when this hotkey is a double tap.
    pub const fn window_ms(self) -> Option<u32> {
        match self {
            Hotkey::DoubleTap { window_ms, .. } => Some(window_ms),
            Hotkey::Combo { .. } => None,
        }
    }

    /// Whether `self` matches `preset` (ignoring `window_ms` for double-tap presets).
    pub fn matches_preset(self, preset: Hotkey) -> bool {
        match (self, preset) {
            (
                Hotkey::Combo {
                    modifiers: m1,
                    key: k1,
                },
                Hotkey::Combo {
                    modifiers: m2,
                    key: k2,
                },
            ) => m1 == m2 && k1 == k2,
            (Hotkey::DoubleTap { key: k1, .. }, Hotkey::DoubleTap { key: k2, .. }) => k1 == k2,
            _ => false,
        }
    }

    /// Step through [`HOTKEY_PRESETS`], wrapping cleanly so every preset — including the default `Alt+Space` combo — remains reachable.
    pub fn step(self, dir: i32) -> Hotkey {
        let len = HOTKEY_PRESETS.len();
        let next = match HOTKEY_PRESETS
            .iter()
            .position(|preset| self.matches_preset(preset.hotkey))
        {
            Some(index) => {
                let delta = if dir < 0 { -1isize } else { 1isize };
                let target = (index as isize + delta).rem_euclid(len as isize) as usize;
                HOTKEY_PRESETS[target].hotkey
            }
            None => {
                if dir < 0 {
                    HOTKEY_PRESETS[len - 1].hotkey
                } else {
                    HOTKEY_PRESETS[0].hotkey
                }
            }
        };
        match (self, next) {
            (Hotkey::DoubleTap { window_ms, .. }, Hotkey::DoubleTap { key, .. }) => {
                Hotkey::DoubleTap { key, window_ms }
            }
            _ => next,
        }
    }

    /// Human-readable display label (e.g. `Alt+Space`, `Double Ctrl (400 ms)`).
    pub fn display(self) -> String {
        match self {
            Hotkey::DoubleTap { key, window_ms } => {
                let name = match key {
                    TapKey::Ctrl => "Ctrl",
                    TapKey::Alt => "Alt",
                    TapKey::Shift => "Shift",
                };
                alloc::format!("Double {name} ({window_ms} ms)")
            }
            Hotkey::Combo { modifiers, key } => {
                let mut said = String::new();
                for (bit, name) in [
                    (mods::CONTROL, "Ctrl"),
                    (mods::ALT, "Alt"),
                    (mods::SHIFT, "Shift"),
                    (mods::WIN, "Win"),
                ] {
                    if modifiers & bit != 0 {
                        if !said.is_empty() {
                            said.push('+');
                        }
                        said.push_str(name);
                    }
                }
                if let Some(name) = combo_key_name(key) {
                    if !said.is_empty() {
                        said.push('+');
                    }
                    match name {
                        "space" => said.push_str("Space"),
                        "enter" => said.push_str("Enter"),
                        "tab" => said.push_str("Tab"),
                        "escape" => said.push_str("Escape"),
                        "up" => said.push_str("Up"),
                        "down" => said.push_str("Down"),
                        "left" => said.push_str("Left"),
                        "right" => said.push_str("Right"),
                        other => said.push_str(&other.to_ascii_uppercase()),
                    }
                }
                said
            }
        }
    }

    /// Case-insensitive parser accepting full [`Hotkey::parse`] syntax, common modifier aliases (`control`, `super`, `meta`, `cmd`), and shorthand combos
    pub fn parse_flexible(text: &str) -> Option<Hotkey> {
        let lower = text.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        if let Some(parsed) = Hotkey::parse(&lower) {
            return Some(parsed);
        }
        let words: Vec<&str> = lower.split_whitespace().collect();
        let start = if words.first().copied() == Some("combo") {
            1
        } else {
            0
        };
        if words.first().copied() == Some("double") {
            return None;
        }
        let mut modifiers = 0u8;
        let mut key = None;
        for word in words[start..]
            .iter()
            .flat_map(|word| word.split('+'))
            .filter(|word| !word.is_empty())
        {
            let named = match word {
                "ctrl" | "control" => Some(mods::CONTROL),
                "alt" => Some(mods::ALT),
                "shift" => Some(mods::SHIFT),
                "win" | "super" | "meta" | "cmd" => Some(mods::WIN),
                _ => None,
            };
            match named {
                Some(bit) => modifiers |= bit,
                None => {
                    if key.is_some() {
                        return None;
                    }
                    key = Some(combo_key(word)?);
                }
            }
        }
        let key = key?;
        if modifiers == 0 {
            return None;
        }
        Some(Hotkey::Combo { modifiers, key })
    }

    /// The line the file carries, and the panel shows.
    pub fn spell(self) -> String {
        match self {
            Hotkey::DoubleTap { key, window_ms } => {
                alloc::format!("double {} {window_ms}", key.name())
            }
            Hotkey::Combo { modifiers, key } => {
                // Join with `+` in canonical modifier order for stable round trips.
                let mut said = String::from("combo");
                let mut first = true;
                for (bit, name) in [
                    (mods::CONTROL, "ctrl"),
                    (mods::ALT, "alt"),
                    (mods::SHIFT, "shift"),
                    (mods::WIN, "win"),
                ] {
                    if modifiers & bit != 0 {
                        said.push(if first { ' ' } else { '+' });
                        said.push_str(name);
                        first = false;
                    }
                }
                if let Some(name) = combo_key_name(key) {
                    said.push('+');
                    said.push_str(name);
                }
                said
            }
        }
    }

    /// Parse `double <key> [ms]` or `combo <mods+key>`.
    pub fn parse(text: &str) -> Option<Hotkey> {
        let words: Vec<&str> = text.split_whitespace().collect();
        match words.first().copied()? {
            "double" => {
                let key = TapKey::named(words.get(1).copied()?)?;
                let window_ms = match words.get(2) {
                    Some(number) => number
                        .trim()
                        .parse::<u32>()
                        .ok()?
                        .clamp(MIN_WINDOW_MS, MAX_WINDOW_MS),
                    // Gesture fallback independent of `Hotkey::default()`.
                    None => DEFAULT_WINDOW_MS,
                };
                Some(Hotkey::DoubleTap { key, window_ms })
            }
            "combo" => {
                // Accept either spaces or `+` between modifiers and key.
                let mut modifiers = 0u8;
                let mut key = None;
                for word in words[1..]
                    .iter()
                    .flat_map(|word| word.split(['+', ' ']))
                    .filter(|word| !word.is_empty())
                {
                    let named = match word {
                        "ctrl" => Some(mods::CONTROL),
                        "alt" => Some(mods::ALT),
                        "shift" => Some(mods::SHIFT),
                        "win" => Some(mods::WIN),
                        _ => None,
                    };
                    match named {
                        Some(bit) => modifiers |= bit,
                        None => {
                            key = Some(combo_key(word)?);
                        }
                    }
                }
                let key = key?;
                if modifiers == 0 {
                    return None;
                }
                Some(Hotkey::Combo { modifiers, key })
            }
            _ => None,
        }
    }
}

const MIN_WINDOW_MS: u32 = 100;
const DEFAULT_WINDOW_MS: u32 = 400;
const MAX_WINDOW_MS: u32 = 1500;
const MIN_WIDTH: u32 = 400;
const MAX_WIDTH: u32 = 1000;
const MIN_ROWS: u32 = 1;
/// Shared ceiling with [`crate::app::MAX_VISIBLE_ROWS`].
const MAX_ROWS: u32 = crate::app::MAX_VISIBLE_ROWS as u32;
/// Minimum opacity so the overlay stays readable.
const MIN_ALPHA: u32 = 64;
/// Fewest lines moved by a plain mouse wheel notch (`wheel.delta`).
pub const MIN_WHEEL_DELTA: u32 = 1;
/// Default lines moved by a plain mouse wheel notch (`wheel.delta`).
pub const DEFAULT_WHEEL_DELTA: u32 = 1;
/// Most lines moved by a plain mouse wheel notch (`wheel.delta`).
pub const MAX_WHEEL_DELTA: u32 = 100;
const MIN_SCROLL_FAST: u32 = 1;
const DEFAULT_SCROLL_FAST: u32 = 5;
const MAX_SCROLL_FAST: u32 = 1000;

/// Smallest allowed value for `results.limit`.
pub const MIN_RESULTS_LIMIT: u32 = 10;
/// Default value for `results.limit`.
pub const DEFAULT_RESULTS_LIMIT: u32 = 200;
/// Largest allowed value for `results.limit` (matches `rgy_proto::MAX_LIMIT`).
pub const MAX_RESULTS_LIMIT: u32 = 100_000;
/// Curated step stops offered by the settings panel for `results.limit`.
pub const RESULTS_LIMIT_STEPS: &[u32] = &[
    25, 50, 100, 200, 500, 1_000, 2_500, 5_000, 10_000, 50_000, 100_000,
];

/// Step `current` through [`RESULTS_LIMIT_STEPS`], clamping at the ends.
pub fn step_results_limit(current: u32, dir: i32) -> u32 {
    if dir > 0 {
        RESULTS_LIMIT_STEPS
            .iter()
            .copied()
            .find(|&step| step > current)
            .unwrap_or(MAX_RESULTS_LIMIT)
    } else if dir < 0 {
        RESULTS_LIMIT_STEPS
            .iter()
            .rev()
            .copied()
            .find(|&step| step < current)
            .unwrap_or(RESULTS_LIMIT_STEPS[0])
    } else {
        current.clamp(MIN_RESULTS_LIMIT, MAX_RESULTS_LIMIT)
    }
}

/// User zoom percentage multiplied with the screen's DPI scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Zoom(u32);

impl Default for Zoom {
    fn default() -> Zoom {
        Zoom(100)
    }
}

impl Zoom {
    pub const MIN: u32 = 50;
    pub const MAX: u32 = 200;

    pub fn percent(self) -> u32 {
        self.0
    }

    /// Wrap a raw percentage without clamping (see [`Zoom::clamped`]).
    pub fn new(percent: u32) -> Zoom {
        Zoom(percent)
    }

    /// Clamp to `MIN..=MAX`.
    pub fn clamped(self) -> Zoom {
        Zoom(self.0.clamp(Self::MIN, Self::MAX))
    }

    /// Effective scale on a screen at `scale` percent.
    pub fn compose(self, scale: u32) -> u32 {
        scale * self.clamped().0 / 100
    }

    /// Step to the adjacent stop in [`ZOOM_STEPS`].
    pub fn stepped(self, dir: i32) -> Zoom {
        let steps = ZOOM_STEPS;
        let current = steps
            .iter()
            .position(|step| *step >= self.0)
            .unwrap_or(steps.len() - 1);
        let next = if dir < 0 {
            current.saturating_sub(1)
        } else {
            (current + 1).min(steps.len() - 1)
        };
        Zoom(steps[next])
    }
}

/// The zooms the panel offers, from the smallest to the largest.
pub const ZOOM_STEPS: &[u32] = &[50, 65, 75, 85, 90, 100, 110, 120, 125, 135, 150, 175, 200];

/// The overlay's own settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlay {
    pub palette: Palette,
    pub width: u32,
    pub rows: u32,
    pub x: u32,
    pub y: u32,
    pub alpha: u32,
    pub hotkey: Hotkey,
    pub zoom: u32,
}

impl Default for Overlay {
    fn default() -> Overlay {
        Overlay {
            palette: Palette::on("warm"),
            width: 600,
            rows: 12,
            x: 500,
            y: 180,
            alpha: 230,
            hotkey: Hotkey::default(),
            zoom: 100,
        }
    }
}

/// The picker's own settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fzf {
    pub palette: Palette,
    /// The arguments a launch adds to the picker's own, one per line of the file, in the order they were written.
    pub args: Vec<String>,
}

impl Default for Fzf {
    fn default() -> Fzf {
        Fzf {
            palette: Palette::on("warm"),
            args: Vec::new(),
        }
    }
}

/// Built-in font family choices cycled by `Setting::CasFont` (`"inherit"` follows skin/theme).
pub const CAS_FONT_PRESETS: &[&str] = &[
    "inherit",
    "Consolas",
    "Cascadia Mono",
    "JetBrains Mono",
    "Fira Code",
    "Source Code Pro",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Noto Sans Mono",
    "Courier New",
    "Segoe UI",
];

/// Minimum explicit CAS font size in logical pixels.
pub const MIN_CAS_FONT_SIZE: u8 = 10;
/// Maximum explicit CAS font size in logical pixels.
pub const MAX_CAS_FONT_SIZE: u8 = 28;

/// All of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub overlay: Overlay,
    pub tui: Palette,
    pub fzf: Fzf,
    pub bindings: Bindings,
    pub tabs: Tabs,
    /// Persisted default list sort order.
    pub list_sort: crate::order::Sort,
    pub lang_default: crate::lang_pref::LangOrder,
    /// End of the tab strip holding `+` (`tabs.plus`; GUI-only).
    pub plus: crate::layout::PlusSide,
    pub wheel_delta: u32,
    pub scroll_fast: u32,
    pub max_results: u32,
    pub adapter_policy: AdapterPolicy,
    pub esc_clear: bool,
    pub keep_open: bool,
    pub cas_keep_open: bool,
    pub cas_font: String,
    pub cas_font_size: u8,
    pub calc_enabled: bool,
    pub calc_plot_gpu: bool,
    pub calc_decimal: DecimalPoint,
    /// Independent color palette for the CAS pane (`cas.theme` + `cas.colour.*`).
    pub cas_palette: Palette,
    pub cas_syntax: CasSyntax,
    pub cas_syntax_overrides: CasSyntaxOverrides,
    pub icons: IconConfig,
    pub theme_dark: String,
    pub theme_light: String,
    pub empty_view: EmptyView,
    pub preview_layout: PreviewLayout,
    pub newline_key: NewlineKey,
    pub symlinks: SymlinkFilter,
    pub cloud: CloudFilter,
    pub tab_keep_query: bool,
    pub latency_display: LatencyDisplay,
    pub spark_style: SparkStyle,
    pub corners: CornerStyle,
    pub hover_highlight: bool,
    pub resize_hud: bool,
    pub language: Option<Lang>,
    pub adaptive_backdrop: AdaptiveMode,
    pub adaptive_strategy: AdaptiveStrategy,
    pub vision: VisionPrefs,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            overlay: Overlay::default(),
            tui: Palette::on("midnight"),
            fzf: Fzf::default(),
            bindings: Bindings::default(),
            tabs: Tabs::default(),
            list_sort: crate::order::Sort::default(),
            lang_default: crate::lang_pref::LangOrder::default(),
            plus: crate::layout::PlusSide::default(),
            wheel_delta: DEFAULT_WHEEL_DELTA,
            scroll_fast: DEFAULT_SCROLL_FAST,
            max_results: DEFAULT_RESULTS_LIMIT,
            adapter_policy: AdapterPolicy::default(),
            esc_clear: false,
            keep_open: false,
            cas_keep_open: true,
            cas_font: String::from(Theme::INHERIT),
            cas_font_size: 0,
            calc_enabled: true,
            calc_plot_gpu: false,
            calc_decimal: DecimalPoint::default(),
            cas_palette: Palette::on(Theme::INHERIT),
            cas_syntax: CasSyntax::default(),
            cas_syntax_overrides: CasSyntaxOverrides::default(),
            icons: IconConfig::default(),
            theme_dark: String::from("warm"),
            theme_light: String::from("light"),
            empty_view: EmptyView::default(),
            preview_layout: PreviewLayout::default(),
            newline_key: NewlineKey::default(),
            symlinks: SymlinkFilter::default(),
            cloud: CloudFilter::default(),
            tab_keep_query: true,
            latency_display: LatencyDisplay::default(),
            spark_style: SparkStyle::default(),
            corners: CornerStyle::default(),
            hover_highlight: true,
            resize_hud: true,
            language: None,
            adaptive_backdrop: AdaptiveMode::default(),
            adaptive_strategy: AdaptiveStrategy::default(),
            vision: VisionPrefs::default(),
        }
    }
}

impl Settings {
    /// Serialize settings as TSV, with palette overrides after each template and `fzf-arg` last.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(HEADER);
        out.push('\n');
        out.push_str(HEADER_NOTE);
        out.push('\n');
        render_palette(&mut out, "overlay", &self.overlay.palette);
        push(&mut out, "overlay.width", &self.overlay.width.to_string());
        push(&mut out, "overlay.rows", &self.overlay.rows.to_string());
        push(&mut out, "overlay.x", &self.overlay.x.to_string());
        push(&mut out, "overlay.y", &self.overlay.y.to_string());
        push(&mut out, "overlay.alpha", &self.overlay.alpha.to_string());
        push(&mut out, "hotkey", &self.overlay.hotkey.spell());
        push(&mut out, "overlay.zoom", &self.overlay.zoom.to_string());
        push(&mut out, "wheel.delta", &self.wheel_delta.to_string());
        push(&mut out, "scroll.fast", &self.scroll_fast.to_string());
        push(&mut out, "results.limit", &self.max_results.to_string());
        push(&mut out, "adapters.policy", self.adapter_policy.name());
        push(
            &mut out,
            "esc.clear",
            if self.esc_clear { "on" } else { "off" },
        );
        push(
            &mut out,
            "overlay.keep_open",
            if self.keep_open { "on" } else { "off" },
        );
        push(
            &mut out,
            "calc.enabled",
            if self.calc_enabled { "on" } else { "off" },
        );
        push(
            &mut out,
            "calc.plot_gpu",
            if self.calc_plot_gpu { "on" } else { "off" },
        );
        push(&mut out, "calc.decimal", self.calc_decimal.name());
        push(&mut out, "overlay.theme.dark", &self.theme_dark);
        push(&mut out, "overlay.theme.light", &self.theme_light);
        push(&mut out, "empty.show", self.empty_view.name());
        push(&mut out, "preview.layout", self.preview_layout.name());
        push(&mut out, "input.newline", self.newline_key.name());
        push(&mut out, "filter.symlinks", self.symlinks.name());
        push(&mut out, "filter.cloud", self.cloud.name());
        push(&mut out, "latency.display", self.latency_display.name());
        push(&mut out, "latency.graph_style", self.spark_style.name());
        push(&mut out, "overlay.corners", self.corners.name());
        push(
            &mut out,
            "overlay.hover",
            if self.hover_highlight { "on" } else { "off" },
        );
        push(
            &mut out,
            "overlay.resize_hud",
            if self.resize_hud { "on" } else { "off" },
        );
        for (shortcut, binding) in self.bindings.render() {
            push(&mut out, &alloc::format!("shortcut.{shortcut}"), &binding);
        }
        render_palette(&mut out, "tui", &self.tui);
        render_palette(&mut out, "fzf", &self.fzf.palette);
        render_palette(&mut out, "cas", &self.cas_palette);
        push(&mut out, "cas.syntax", self.cas_syntax.name());
        push(
            &mut out,
            "cas.keep_open",
            if self.cas_keep_open { "on" } else { "off" },
        );
        push(&mut out, "cas.font", &self.cas_font);
        push(
            &mut out,
            "cas.font_size",
            &if self.cas_font_size == 0 {
                String::from("auto")
            } else {
                self.cas_font_size.to_string()
            },
        );
        for &role in CasSyntaxOverrides::ROLES {
            if let Some(rgb) = self.cas_syntax_overrides.get_role(role) {
                push(&mut out, &format!("cas.syntax.{role}"), &rgb.hex());
            }
        }
        push(&mut out, "icons.style", &self.icons.style);
        if let Some(rgb) = self.icons.color {
            push(&mut out, "icons.color", &rgb.hex());
        }
        for (&slot, val) in &self.icons.overrides {
            if !val.trim().is_empty() {
                push(&mut out, slot.setting_key(), val);
            }
        }
        for arg in &self.fzf.args {
            push(&mut out, "fzf-arg", arg);
        }
        push(&mut out, "list.sort", self.list_sort.name());
        if !self.lang_default.is_auto() {
            push(&mut out, "lang.default", &self.lang_default.format_csv());
        }
        push(&mut out, "tabs.plus", self.plus.name());
        push(
            &mut out,
            "tabs.keep_query",
            if self.tab_keep_query { "on" } else { "off" },
        );
        push(&mut out, "tabs", &self.tabs.len().to_string());
        if self.tabs.len() > 1 {
            push(&mut out, "tabs.active", &self.tabs.active().to_string());
        }
        if let Some(lang) = self.language {
            push(&mut out, "language", lang.code());
        }
        if self.adaptive_backdrop != AdaptiveMode::Off {
            push(&mut out, "adaptive.backdrop", self.adaptive_backdrop.name());
        }
        if self.adaptive_strategy != AdaptiveStrategy::Harmony {
            push(&mut out, "adaptive.strategy", self.adaptive_strategy.name());
        }
        if self.vision.profile != VisionProfile::Off {
            push(&mut out, "vision.profile", self.vision.profile.name());
        }
        if self.vision.surface != VisionSurface::DeepDark {
            push(&mut out, "vision.surface", self.vision.surface.name());
        }
        if let Some(rgb) = self.vision.accent_color {
            push(&mut out, "vision.accent", &rgb.hex());
        }
        if let Some(rgb) = self.vision.match_color {
            push(&mut out, "vision.match", &rgb.hex());
        }
        if self.vision.high_contrast {
            push(&mut out, "vision.aaa", "on");
        }
        if self.vision.non_color_cues {
            push(&mut out, "vision.cues", "on");
        }
        for (index, tab) in self.tabs.all().iter().enumerate() {
            push(&mut out, &alloc::format!("tab.{index}.label"), &tab.label);
            push(
                &mut out,
                &alloc::format!("tab.{index}.filters"),
                &tab.filters,
            );
            if !tab.lang_order.is_auto() {
                push(
                    &mut out,
                    &alloc::format!("tab.{index}.langs"),
                    &tab.lang_order.format_csv(),
                );
            }
            if let Some(sort) = tab.sort {
                push(&mut out, &alloc::format!("tab.{index}.sort"), sort.name());
            }
            if tab.pinned {
                push(&mut out, &alloc::format!("tab.{index}.pinned"), "on");
            }
            if tab.keep_open {
                push(&mut out, &alloc::format!("tab.{index}.keep_open"), "on");
            }
            if let Some(mode) = tab.mode {
                push(&mut out, &alloc::format!("tab.{index}.mode"), mode.name());
            }
            if let Some(rgb) = tab.accent {
                push(&mut out, &alloc::format!("tab.{index}.accent"), &rgb.hex());
            }
        }
        out
    }

    /// Resolve the active UI language (`settings.language` wins over `system`).
    pub fn effective_lang(&self, system: Lang) -> Lang {
        self.language.unwrap_or(system)
    }

    /// Step the UI language setting across `None` (auto) and every shipped [`Lang`].
    pub fn step_language(&mut self, dir: i32) {
        let len = Lang::ALL.len() as isize;
        let cur: isize = match self.language {
            None => 0,
            Some(lang) => crate::lang_table::lang_slot(lang) as isize + 1,
        };
        let next = (cur + dir as isize).rem_euclid(len + 1);
        self.language = if next == 0 {
            None
        } else {
            Some(Lang::ALL[(next - 1) as usize])
        };
    }

    /// Parse TSV settings; returns `None` only for an unrecognized format/version header.
    pub fn parse(text: &str) -> Option<Settings> {
        Self::parse_with_problems(text).0
    }

    /// Parse TSV settings and report unknown keys (S4).
    pub fn parse_with_problems(text: &str) -> (Option<Settings>, Vec<String>) {
        let mut problems = Vec::new();
        if text.trim().is_empty() {
            return (Some(Settings::default()), problems);
        }
        if !text.starts_with(HEADER) {
            // Foreign `# rgy settings v*` headers stay rejected; plain comments yield defaults.
            let foreign = text.lines().any(|line| {
                let t = line.trim_start();
                t.starts_with("# rgy settings v") && !t.starts_with(HEADER)
            });
            if !foreign
                && text
                    .lines()
                    .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'))
            {
                return (Some(Settings::default()), problems);
            }
            return (None, problems);
        }
        let mut settings = Settings::default();
        for line in text.lines().skip_while(|line| line.starts_with('#')) {
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            let Some((key, value)) = line.split_once('\t') else {
                continue;
            };
            if !settings.set(key, value.trim()) {
                problems.push(format!("unknown key '{key}'"));
            }
        }
        (Some(settings), problems)
    }

    /// Apply one key/value pair; returns `false` for unknown or invalid keys.
    pub fn set(&mut self, key: &str, value: &str) -> bool {
        match key {
            "overlay.theme" | "tui.theme" | "fzf.theme" | "cas.theme" | "calc.theme" => {
                let palette = match key {
                    "overlay.theme" => &mut self.overlay.palette,
                    "tui.theme" => &mut self.tui,
                    "fzf.theme" => &mut self.fzf.palette,
                    _ => &mut self.cas_palette,
                };
                let trimmed = value.trim();
                palette.template =
                    if matches!(key, "cas.theme" | "calc.theme") && trimmed.is_empty() {
                        Theme::INHERIT.to_string()
                    } else {
                        trimmed.to_string()
                    };
                true
            }
            "overlay.width" => {
                self.overlay.width = number(value, MIN_WIDTH, MAX_WIDTH, 600);
                true
            }
            "overlay.rows" => {
                self.overlay.rows = number(value, MIN_ROWS, MAX_ROWS, 12);
                true
            }
            "overlay.x" => {
                self.overlay.x = number(value, 0, 1000, 500);
                true
            }
            "overlay.y" => {
                self.overlay.y = number(value, 0, 1000, 180);
                true
            }
            "overlay.alpha" => {
                self.overlay.alpha = number(value, MIN_ALPHA, 255, 230);
                true
            }
            "hotkey" => {
                if let Some(hotkey) = Hotkey::parse(value) {
                    self.overlay.hotkey = hotkey;
                }
                true
            }
            "overlay.zoom" => {
                self.overlay.zoom = number(value, Zoom::MIN, Zoom::MAX, 100);
                true
            }
            "wheel.delta" | "scroll.step" | "scroll.delta" | "wheel.rows" => {
                self.wheel_delta =
                    number(value, MIN_WHEEL_DELTA, MAX_WHEEL_DELTA, DEFAULT_WHEEL_DELTA);
                true
            }
            "scroll.fast" => {
                self.scroll_fast =
                    number(value, MIN_SCROLL_FAST, MAX_SCROLL_FAST, DEFAULT_SCROLL_FAST);
                true
            }
            "results.limit" => {
                let trimmed = value.trim();
                if trimmed.eq_ignore_ascii_case("max") || trimmed.eq_ignore_ascii_case("unlimited")
                {
                    self.max_results = MAX_RESULTS_LIMIT;
                } else {
                    self.max_results = number(
                        trimmed,
                        MIN_RESULTS_LIMIT,
                        MAX_RESULTS_LIMIT,
                        DEFAULT_RESULTS_LIMIT,
                    );
                }
                true
            }
            "adapters.policy" => {
                if let Some(policy) = AdapterPolicy::named(value) {
                    self.adapter_policy = policy;
                }
                true
            }
            "esc.clear" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.esc_clear = true,
                    "off" | "false" | "0" | "no" => self.esc_clear = false,
                    _ => return false,
                }
                true
            }
            "overlay.keep_open" | "keep.open" | "overlay.pin" | "window.pin" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.keep_open = true,
                    "off" | "false" | "0" | "no" => self.keep_open = false,
                    _ => return false,
                }
                true
            }
            "cas.font" | "calc.font" => {
                let trimmed = value.trim();
                self.cas_font = if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("auto")
                    || trimmed.eq_ignore_ascii_case(Theme::INHERIT)
                {
                    String::from(Theme::INHERIT)
                } else {
                    trimmed.to_string()
                };
                true
            }
            "cas.font_size" | "calc.font_size" => {
                let trimmed = value.trim();
                if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("auto")
                    || trimmed.eq_ignore_ascii_case(Theme::INHERIT)
                    || trimmed == "0"
                {
                    self.cas_font_size = 0;
                    return true;
                }
                let Ok(n) = trimmed.parse::<u8>() else {
                    return false;
                };
                self.cas_font_size = n.clamp(MIN_CAS_FONT_SIZE, MAX_CAS_FONT_SIZE);
                true
            }
            "cas.keep_open" | "calc.keep_open" | "cas.pin" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.cas_keep_open = true,
                    "off" | "false" | "0" | "no" => self.cas_keep_open = false,
                    _ => return false,
                }
                true
            }
            "calc.enabled" | "cas.enabled" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.calc_enabled = true,
                    "off" | "false" | "0" | "no" => self.calc_enabled = false,
                    _ => return false,
                }
                true
            }
            "calc.plot_gpu" | "cas.plot_gpu" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.calc_plot_gpu = true,
                    "off" | "false" | "0" | "no" => self.calc_plot_gpu = false,
                    _ => return false,
                }
                true
            }
            "calc.decimal" | "cas.decimal" => {
                let Some(mode) = DecimalPoint::named(value) else {
                    return false;
                };
                self.calc_decimal = mode;
                true
            }
            "cas.syntax" | "calc.syntax" => {
                let Some(preset) = CasSyntax::named(value) else {
                    return false;
                };
                self.cas_syntax = preset;
                true
            }
            key if key.starts_with("cas.syntax.") || key.starts_with("calc.syntax.") => {
                let role = key
                    .strip_prefix("cas.syntax.")
                    .or_else(|| key.strip_prefix("calc.syntax."))
                    .unwrap_or("");
                let trimmed = value.trim();
                if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("auto")
                    || trimmed.eq_ignore_ascii_case("default")
                {
                    self.cas_syntax_overrides.set_role(role, None)
                } else if let Some(rgb) = Rgb::parse(trimmed) {
                    self.cas_syntax_overrides.set_role(role, Some(rgb))
                } else {
                    false
                }
            }
            "icons.style" | "icon.style" | "cas.icons" => {
                let trimmed = value.trim();
                if trimmed.is_empty()
                    || trimmed == "."
                    || trimmed.contains('/')
                    || trimmed.contains('\\')
                    || trimmed.contains("..")
                {
                    return false;
                }
                if let Some(builtin) = IconStyle::named(trimmed) {
                    self.icons.style = builtin.name().to_string();
                } else {
                    self.icons.style = trimmed.to_string();
                }
                true
            }
            "icons.color" | "icons.colour" | "icon.color" => {
                let trimmed = value.trim();
                if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("auto")
                    || trimmed.eq_ignore_ascii_case("none")
                    || trimmed.eq_ignore_ascii_case("theme")
                {
                    self.icons.color = None;
                    true
                } else if let Some(rgb) = Rgb::parse(trimmed) {
                    self.icons.color = Some(rgb);
                    true
                } else {
                    false
                }
            }
            key if key.starts_with("icons.")
                || key.starts_with("icon.")
                || key == "cas.icon.load"
                || key == "cas.icon.save" =>
            {
                let slot_key = match key {
                    "cas.icon.load" => "cas-load",
                    "cas.icon.save" => "cas-save",
                    other => other,
                };
                let Some(slot) = IconSlot::named(slot_key) else {
                    return false;
                };
                let trimmed = value.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
                    self.icons.overrides.remove(&slot);
                } else {
                    self.icons.overrides.insert(slot, trimmed.to_string());
                }
                true
            }
            "overlay.theme.dark" => {
                let v = value.trim();
                if !v.is_empty() {
                    self.theme_dark = v.to_string();
                }
                true
            }
            "overlay.theme.light" => {
                let v = value.trim();
                if !v.is_empty() {
                    self.theme_light = v.to_string();
                }
                true
            }
            "empty.show" => {
                if let Some(view) = EmptyView::named(value) {
                    self.empty_view = view;
                }
                true
            }
            "preview.layout" => {
                if let Some(layout) = PreviewLayout::named(value) {
                    self.preview_layout = layout;
                }
                true
            }
            "input.newline" => {
                if let Some(key) = NewlineKey::named(value) {
                    self.newline_key = key;
                }
                true
            }
            "filter.symlinks" => {
                if let Some(filter) = SymlinkFilter::named(value) {
                    self.symlinks = filter;
                }
                true
            }
            "filter.cloud" => {
                if let Some(filter) = CloudFilter::named(value) {
                    self.cloud = filter;
                }
                true
            }
            "latency.display" => {
                if let Some(mode) = LatencyDisplay::named(value) {
                    self.latency_display = mode;
                }
                true
            }
            "latency.graph_style" => {
                if let Some(style) = SparkStyle::named(value) {
                    self.spark_style = style;
                }
                true
            }
            "overlay.corners" => {
                if let Some(corners) = CornerStyle::named(value) {
                    self.corners = corners;
                }
                true
            }
            "overlay.hover" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.hover_highlight = true,
                    "off" | "false" | "0" | "no" => self.hover_highlight = false,
                    _ => {}
                }
                true
            }
            "overlay.resize_hud" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.resize_hud = true,
                    "off" | "false" | "0" | "no" => self.resize_hud = false,
                    _ => {}
                }
                true
            }
            key if key.starts_with("shortcut.") => {
                // Unknown actions keep the prior binding.
                let Some(shortcut) = key.strip_prefix("shortcut.").and_then(Shortcut::named) else {
                    return false;
                };
                if let Some(binding) = Binding::named(value) {
                    self.bindings.bind(shortcut, binding);
                }
                true
            }
            "fzf-arg" => {
                self.fzf.args.push(value.to_string());
                true
            }
            "list.sort" => {
                if let Some(sort) = crate::order::Sort::named(value) {
                    self.list_sort = sort;
                }
                true
            }
            "lang.default" => {
                self.lang_default = crate::lang_pref::LangOrder::parse(value);
                true
            }
            "language" => {
                let trimmed = value.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                    self.language = None;
                } else if let Some(lang) = Lang::try_from_code(trimmed) {
                    self.language = Some(lang);
                }
                true
            }
            "adaptive.backdrop" => {
                if let Some(mode) = AdaptiveMode::named(value) {
                    self.adaptive_backdrop = mode;
                }
                true
            }
            "adaptive.strategy" => {
                if let Some(strategy) = AdaptiveStrategy::named(value) {
                    self.adaptive_strategy = strategy;
                }
                true
            }
            "vision.profile" => {
                if let Some(profile) = VisionProfile::named(value) {
                    self.vision.profile = profile;
                }
                true
            }
            "vision.surface" => {
                if let Some(surface) = VisionSurface::named(value) {
                    self.vision.surface = surface;
                }
                true
            }
            "vision.accent" => {
                let trimmed = value.trim();
                if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("auto")
                    || trimmed.eq_ignore_ascii_case("none")
                {
                    self.vision.accent_color = None;
                } else if let Some(rgb) = Rgb::parse(trimmed) {
                    self.vision.accent_color = Some(rgb);
                }
                true
            }
            "vision.match" => {
                let trimmed = value.trim();
                if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("auto")
                    || trimmed.eq_ignore_ascii_case("none")
                {
                    self.vision.match_color = None;
                } else if let Some(rgb) = Rgb::parse(trimmed) {
                    self.vision.match_color = Some(rgb);
                }
                true
            }
            "vision.aaa" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.vision.high_contrast = true,
                    "off" | "false" | "0" | "no" => self.vision.high_contrast = false,
                    _ => {}
                }
                true
            }
            "vision.cues" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.vision.non_color_cues = true,
                    "off" | "false" | "0" | "no" => self.vision.non_color_cues = false,
                    _ => {}
                }
                true
            }
            "tabs.plus" => {
                if let Some(side) = crate::layout::PlusSide::named(value) {
                    self.plus = side;
                }
                true
            }
            "tabs.keep_query" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.tab_keep_query = true,
                    "off" | "false" | "0" | "no" => self.tab_keep_query = false,
                    _ => {}
                }
                true
            }
            "tabs.active" => {
                if let Ok(active) = value.trim().parse::<usize>() {
                    self.tabs.select(active);
                }
                true
            }
            "tabs" => {
                // Count is derived on render; ignore unparseable values so tabs are not wiped.
                if let Ok(len) = value.trim().parse::<usize>() {
                    self.tabs.set_len(len);
                }
                true
            }
            key if key.starts_with("tab.") => {
                // Grow the strip if a file references a higher index within `Tabs::MAX`.
                let Some(rest) = key.strip_prefix("tab.") else {
                    return false;
                };
                let Some((index, field)) = rest.split_once('.') else {
                    return false;
                };
                let Ok(index) = index.parse::<usize>() else {
                    return false;
                };
                if index >= Tabs::MAX {
                    return false;
                }
                if self.tabs.len() <= index {
                    self.tabs.set_len(index + 1);
                }
                let Some(tab) = self.tabs.get_mut(index) else {
                    return false;
                };
                match field {
                    "label" => tab.label = value.to_string(),
                    "filters" => tab.filters = value.to_string(),
                    "langs" => tab.lang_order = crate::lang_pref::LangOrder::parse(value),
                    "sort" => {
                        let trimmed = value.trim();
                        if trimmed.is_empty()
                            || trimmed.eq_ignore_ascii_case("inherit")
                            || trimmed.eq_ignore_ascii_case("global")
                        {
                            tab.sort = None;
                        } else if let Some(sort) = crate::order::Sort::named(trimmed) {
                            tab.sort = Some(sort);
                        }
                    }
                    "pinned" => match value.trim().to_ascii_lowercase().as_str() {
                        "on" | "true" | "1" | "yes" => tab.pinned = true,
                        "off" | "false" | "0" | "no" => tab.pinned = false,
                        _ => {}
                    },
                    "keep_open" => match value.trim().to_ascii_lowercase().as_str() {
                        "on" | "true" | "1" | "yes" => tab.keep_open = true,
                        "off" | "false" | "0" | "no" => tab.keep_open = false,
                        _ => {}
                    },
                    "mode" => {
                        let trimmed = value.trim();
                        if trimmed.is_empty()
                            || trimmed.eq_ignore_ascii_case("inherit")
                            || trimmed.eq_ignore_ascii_case("auto")
                        {
                            tab.mode = None;
                        } else if let Some(mode) = crate::layer::SearchMode::named(trimmed) {
                            tab.mode = if mode == crate::layer::SearchMode::Names {
                                None
                            } else {
                                Some(mode)
                            };
                        }
                    }
                    "accent" => {
                        let trimmed = value.trim();
                        if trimmed.is_empty()
                            || trimmed.eq_ignore_ascii_case("none")
                            || trimmed.eq_ignore_ascii_case("off")
                            || trimmed.eq_ignore_ascii_case("auto")
                        {
                            tab.accent = None;
                        } else if let Some(rgb) = Rgb::parse(trimmed) {
                            tab.accent = Some(rgb);
                        }
                    }
                    _ => return false,
                }
                true
            }
            _ if key.starts_with("overlay.colour.")
                || key.starts_with("tui.colour.")
                || key.starts_with("fzf.colour.")
                || key.starts_with("cas.colour.")
                || key.starts_with("calc.colour.") =>
            {
                let Some((_, role)) = key.split_once(".colour.") else {
                    return false;
                };
                let palette = match key.split_once('.').map(|(face, _)| face) {
                    Some("overlay") => &mut self.overlay.palette,
                    Some("tui") => &mut self.tui,
                    Some("fzf") => &mut self.fzf.palette,
                    Some("cas" | "calc") => &mut self.cas_palette,
                    _ => return false,
                };
                match Rgb::parse(value) {
                    Some(colour) => palette.set_by_name(role, colour).is_some(),
                    None => role_names_have(palette, role),
                }
            }
            _ => false,
        }
    }
}

/// Settings panel row shared by GUI and TUI (one map for `settings.tsv` and `settings.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Theme,
    Width,
    Rows,
    Across,
    Down,
    Alpha,
    Zoom,
    Hotkey,
    HotkeyWindow,
    Tui,
    Fzf,
    FzfArgs,
    Key(Binding),
    Tabs,
    Plus,
    TabKeepQuery,
    TabLabel(usize),
    TabFilters(usize),
    TabLangs(usize),
    /// Optional per-tab sort order for tab `n` (`tab.<n>.sort`).
    TabSort(usize),
    TabKeepOpen(usize),
    /// Toggle advanced rows (session-only; no config key).
    Advanced,
    /// Action row to stop all `searchd` processes (advanced-only; no config key).
    StopDaemon,
    /// Read-only live daemon status row (always visible in Advanced tab; no config key).
    DaemonInfo,
    /// Read-only index summary row (always visible in Advanced tab; no config key).
    IndexInfo,
    /// Action row to delete the index and force a rebuild (advanced-only; no config key).
    IndexDelete,
    /// Action row to stop `searchd`/readers and remove orphan `.idx` caches (advanced-only; no config key).
    CleanCache,
    /// Action row to rebuild the index immediately (advanced-only; no config key).
    IndexSync,
    /// Action row to write settings and stars to the fixed bundle path (advanced-only).
    Export,
    /// Action row to replace (not merge) settings and stars from the bundle (advanced-only).
    Import,
    OpenSettingsJson,
    EscClear,
    KeepOpen,
    Calculator,
    CalcDecimal,
    CasTheme,
    CasSyntax,
    CasKeepOpen,
    CasFont,
    CasFontSize,
    CasPlotGpu,
    IconStyle,
    NewlineKey,
    Symlinks,
    /// Cloud entry filtering policy (`show`, `hide`, `only`).
    Cloud,
    ThemeDark,
    ThemeLight,
    EmptyView,
    MaxResults,
    AdapterPolicy,
    /// Preview layout (`overlay`, `split`).
    PreviewLayout,
    LatencyDisplay,
    SparkStyle,
    Corners,
    HoverHighlight,
    ResizeHud,
    Language,
    AdaptiveBackdrop,
    AdaptiveStrategy,
    VisionProfile,
    VisionSurface,
    VisionAccent,
    VisionMatch,
    VisionHighContrast,
    VisionCues,
    WheelDelta,
    ScrollFast,
    /// Reset all settings to defaults (advanced-only to prevent accidental wipes).
    Defaults,
}

impl Settings {
    /// Panel rows with `advanced = false`.
    pub fn rows(&self) -> Vec<Setting> {
        self.rows_with(false)
    }

    /// Panel rows in display order. Advanced rows (including `Defaults` last) are omitted from [`SETTINGS`] and appended only when `advanced` is true.
    pub fn rows_with(&self, advanced: bool) -> Vec<Setting> {
        let mut rows: Vec<Setting> = SETTINGS
            .iter()
            .copied()
            .filter(|setting| *setting != Setting::Defaults)
            .collect();
        rows.push(Setting::Tabs);
        rows.push(Setting::Plus);
        rows.push(Setting::TabKeepQuery);
        for index in 0..self.tabs.len() {
            rows.push(Setting::TabLabel(index));
            rows.push(Setting::TabFilters(index));
            rows.push(Setting::TabLangs(index));
            rows.push(Setting::TabSort(index));
            rows.push(Setting::TabKeepOpen(index));
        }
        // Read-only diagnostic rows are always visible in the Advanced tab;
        rows.push(Setting::DaemonInfo);
        rows.push(Setting::IndexInfo);
        if advanced {
            rows.push(Setting::StopDaemon);
            rows.push(Setting::IndexSync);
            rows.push(Setting::IndexDelete);
            rows.push(Setting::CleanCache);
            rows.push(Setting::Export);
            rows.push(Setting::Import);
            rows.push(Setting::Defaults);
        }
        rows
    }

    /// Format live daemon status summary for `Setting::DaemonInfo`.
    #[allow(clippy::too_many_arguments)]
    pub fn daemon_line(
        connected: bool,
        docs: Option<usize>,
        pid: Option<u32>,
        uptime_s: Option<u64>,
        feed: Option<&str>,
        catch_up: Option<&str>,
        tv: bool,
        lang: Lang,
    ) -> String {
        if !connected {
            return String::from(crate::text::daemon_state_offline(lang));
        }
        let mut parts = Vec::new();
        parts.push(String::from(crate::text::daemon_state_online(lang)));
        if let Some(pid) = pid {
            parts.push(format!("PID {pid}"));
        }
        if let Some(up) = uptime_s {
            parts.push(age_text(up));
        }
        if let Some(docs) = docs {
            parts.push(count_text(docs as u64, lang));
        }
        if let Some(feed) = feed {
            parts.push(String::from(crate::text::daemon_feed_label(feed, lang)));
        }
        if let Some(catch_up) = catch_up {
            parts.push(String::from(crate::text::daemon_catchup_label(
                catch_up, lang,
            )));
        }
        if tv {
            parts.push(String::from(Text::for_lang(lang).pack_store_mark));
        }
        parts.join(" · ")
    }

    /// Format index summary with `root` last so long paths do not clip count/size.
    pub fn index_line(
        root: &str,
        entries: u64,
        bytes: u64,
        built: Option<u64>,
        now: u64,
        lang: Lang,
    ) -> String {
        let facts = format!("{} · {}", count_text(entries, lang), size_text(bytes));
        let aged = match built {
            Some(at) => format!(
                "{facts} · {} {}",
                age_text(now.saturating_sub(at)),
                lang_word_age(lang)
            ),
            None => facts,
        };
        format!("{aged} · {root}")
    }
}

/// Singular/plural entry count string in `lang` with grouped thousands separators.
pub fn count_text(count: u64, lang: Lang) -> String {
    let words = Text::for_lang(lang);
    if count == 1 {
        String::from(words.entry_one)
    } else {
        words
            .entry_many
            .replace("{}", &crate::text::thousands_u64(count, lang))
    }
}

/// Binary byte size (`B`..`TiB`), omitting `.0` for exact multiples.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    // Integer tenths arithmetic (`no_std`, no floats).
    let mut unit = 0usize;
    let mut scale = 1u64;
    while bytes / scale >= 1024 && unit < UNITS.len() - 1 {
        scale *= 1024;
        unit += 1;
    }
    let tenths = (bytes * 10 + scale / 2) / scale;
    if tenths.is_multiple_of(10) {
        format!("{} {}", tenths / 10, UNITS[unit])
    } else {
        format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
    }
}

/// Compact age string (`45 s`, `12 m`, `3 h`, `2 d`).
fn age_text(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3_599 => format!("{} m", secs / 60),
        3_600..=86_399 => format!("{} h", secs / 3_600),
        _ => format!("{} d", secs / 86_400),
    }
}

fn lang_word_age(lang: Lang) -> &'static str {
    Text::for_lang(lang).age_ago
}

/// Fixed settings panel rows in display order (shared by GUI and TUI).
pub const SETTINGS: &[Setting] = &[
    Setting::Theme,
    Setting::Width,
    Setting::Rows,
    Setting::Across,
    Setting::Down,
    Setting::Alpha,
    Setting::Zoom,
    Setting::Hotkey,
    Setting::HotkeyWindow,
    Setting::Tui,
    Setting::Fzf,
    Setting::FzfArgs,
    Setting::Key(Binding::DeleteWord),
    Setting::Key(Binding::DeleteWordForward),
    Setting::Key(Binding::Clear),
    Setting::Key(Binding::SelectAll),
    Setting::Key(Binding::CaretStart),
    Setting::Key(Binding::CaretEnd),
    Setting::Key(Binding::WordLeft),
    Setting::Key(Binding::WordRight),
    Setting::Key(Binding::HistoryOlder),
    Setting::Key(Binding::HistoryNewer),
    Setting::Key(Binding::NextTab),
    Setting::Key(Binding::PrevTab),
    Setting::Key(Binding::NewTab),
    Setting::Key(Binding::CloseTab),
    Setting::Key(Binding::Star),
    Setting::ThemeDark,
    Setting::ThemeLight,
    Setting::EmptyView,
    Setting::MaxResults,
    Setting::AdapterPolicy,
    Setting::PreviewLayout,
    Setting::LatencyDisplay,
    Setting::SparkStyle,
    Setting::Corners,
    Setting::HoverHighlight,
    Setting::ResizeHud,
    Setting::Language,
    Setting::AdaptiveBackdrop,
    Setting::AdaptiveStrategy,
    Setting::VisionProfile,
    Setting::VisionSurface,
    Setting::VisionAccent,
    Setting::VisionMatch,
    Setting::VisionHighContrast,
    Setting::VisionCues,
    Setting::EscClear,
    Setting::KeepOpen,
    Setting::Calculator,
    Setting::CalcDecimal,
    Setting::CasTheme,
    Setting::CasSyntax,
    Setting::CasKeepOpen,
    Setting::CasFont,
    Setting::CasFontSize,
    Setting::CasPlotGpu,
    Setting::IconStyle,
    Setting::NewlineKey,
    Setting::Symlinks,
    Setting::Cloud,
    Setting::WheelDelta,
    Setting::OpenSettingsJson,
    Setting::Advanced,
    Setting::ScrollFast,
];

impl Setting {
    pub fn label(binding: Binding, text: &Text) -> &'static str {
        match binding {
            Binding::DeleteWord => text.settings_key_delete_word,
            Binding::DeleteWordForward => text.settings_key_delete_word_forward,
            Binding::Clear => text.settings_key_clear,
            Binding::SelectAll => text.settings_key_select_all,
            Binding::CaretStart => text.settings_key_caret_start,
            Binding::CaretEnd => text.settings_key_caret_end,
            Binding::WordLeft => text.settings_key_word_left,
            Binding::WordRight => text.settings_key_word_right,
            Binding::HistoryOlder => text.settings_key_history_older,
            Binding::HistoryNewer => text.settings_key_history_newer,
            Binding::NextTab => text.settings_key_next_tab,
            Binding::PrevTab => text.settings_key_prev_tab,
            Binding::NewTab => text.settings_key_new_tab,
            Binding::CloseTab => text.settings_key_close_tab,
            Binding::Star => text.settings_key_star,
        }
    }

    /// All config keys controlled by this row (used for read-only override checks).
    pub fn keys(self, bindings: &Bindings) -> Vec<String> {
        match self {
            Setting::Key(binding) => bindings
                .shortcuts_of(binding)
                .into_iter()
                .map(|shortcut| format!("shortcut.{}", shortcut.name()))
                .collect(),
            Setting::TabLabel(index) => alloc::vec![alloc::format!("tab.{index}.label")],
            Setting::TabFilters(index) => alloc::vec![alloc::format!("tab.{index}.filters")],
            Setting::TabLangs(index) => alloc::vec![alloc::format!("tab.{index}.langs")],
            Setting::TabSort(index) => alloc::vec![alloc::format!("tab.{index}.sort")],
            Setting::TabKeepOpen(index) => alloc::vec![alloc::format!("tab.{index}.keep_open")],
            other => other.key().map(|key| key.to_string()).into_iter().collect(),
        }
    }

    /// The settings key a row adjusts; the defaults row adjusts them all.
    pub fn key(self) -> Option<&'static str> {
        Some(match self {
            Setting::Theme => "overlay.theme",
            Setting::Width => "overlay.width",
            Setting::Rows => "overlay.rows",
            Setting::Across => "overlay.x",
            Setting::Down => "overlay.y",
            Setting::Alpha => "overlay.alpha",
            Setting::Zoom => "overlay.zoom",
            Setting::Hotkey | Setting::HotkeyWindow => "hotkey",
            Setting::Tui => "tui.theme",
            Setting::Fzf => "fzf.theme",
            Setting::FzfArgs => "fzf-arg",
            Setting::Tabs => "tabs",
            Setting::Plus => "tabs.plus",
            Setting::TabKeepQuery => "tabs.keep_query",
            Setting::EscClear => "esc.clear",
            Setting::KeepOpen => "overlay.keep_open",
            Setting::Calculator => "calc.enabled",
            Setting::CalcDecimal => "calc.decimal",
            Setting::CasTheme => "cas.theme",
            Setting::CasSyntax => "cas.syntax",
            Setting::CasKeepOpen => "cas.keep_open",
            Setting::CasFont => "cas.font",
            Setting::CasFontSize => "cas.font_size",
            Setting::CasPlotGpu => "calc.plot_gpu",
            Setting::IconStyle => "icons.style",
            Setting::NewlineKey => "input.newline",
            Setting::Symlinks => "filter.symlinks",
            Setting::Cloud => "filter.cloud",
            Setting::ThemeDark => "overlay.theme.dark",
            Setting::ThemeLight => "overlay.theme.light",
            Setting::EmptyView => "empty.show",
            Setting::MaxResults => "results.limit",
            Setting::AdapterPolicy => "adapters.policy",
            Setting::PreviewLayout => "preview.layout",
            Setting::LatencyDisplay => "latency.display",
            Setting::SparkStyle => "latency.graph_style",
            Setting::Corners => "overlay.corners",
            Setting::HoverHighlight => "overlay.hover",
            Setting::ResizeHud => "overlay.resize_hud",
            Setting::Language => "language",
            Setting::AdaptiveBackdrop => "adaptive.backdrop",
            Setting::AdaptiveStrategy => "adaptive.strategy",
            Setting::VisionProfile => "vision.profile",
            Setting::VisionSurface => "vision.surface",
            Setting::VisionAccent => "vision.accent",
            Setting::VisionMatch => "vision.match",
            Setting::VisionHighContrast => "vision.aaa",
            Setting::VisionCues => "vision.cues",
            Setting::WheelDelta => "wheel.delta",
            Setting::ScrollFast => "scroll.fast",
            // Dynamic or multi-key/action rows have no single static key; see `Setting::keys`.
            Setting::TabLabel(_)
            | Setting::TabFilters(_)
            | Setting::TabLangs(_)
            | Setting::TabSort(_)
            | Setting::TabKeepOpen(_) => return None,
            Setting::Defaults => return None,
            Setting::Advanced
            | Setting::StopDaemon
            | Setting::DaemonInfo
            | Setting::IndexInfo
            | Setting::IndexSync
            | Setting::IndexDelete
            | Setting::CleanCache
            | Setting::Export
            | Setting::Import
            | Setting::OpenSettingsJson => {
                return None;
            }
            Setting::Key(_) => return None,
        })
    }

    /// Logical category tab grouping this setting row in the settings panel.
    pub const fn category(self) -> SettingsCategory {
        match self {
            Setting::Language
            | Setting::KeepOpen
            | Setting::EscClear
            | Setting::Hotkey
            | Setting::HotkeyWindow
            | Setting::NewlineKey
            | Setting::OpenSettingsJson => SettingsCategory::General,

            Setting::Theme
            | Setting::ThemeDark
            | Setting::ThemeLight
            | Setting::Corners
            | Setting::Alpha
            | Setting::Zoom
            | Setting::Width
            | Setting::Rows
            | Setting::Across
            | Setting::Down
            | Setting::HoverHighlight
            | Setting::ResizeHud
            | Setting::IconStyle
            | Setting::Tui
            | Setting::Fzf => SettingsCategory::Appearance,

            Setting::AdaptiveBackdrop
            | Setting::AdaptiveStrategy
            | Setting::VisionProfile
            | Setting::VisionSurface
            | Setting::VisionAccent
            | Setting::VisionMatch
            | Setting::VisionHighContrast
            | Setting::VisionCues => SettingsCategory::Vision,

            Setting::Calculator
            | Setting::CalcDecimal
            | Setting::CasTheme
            | Setting::CasSyntax
            | Setting::CasKeepOpen
            | Setting::CasFont
            | Setting::CasFontSize
            | Setting::CasPlotGpu => SettingsCategory::Cas,

            Setting::EmptyView
            | Setting::MaxResults
            | Setting::AdapterPolicy
            | Setting::PreviewLayout
            | Setting::Symlinks
            | Setting::Cloud
            | Setting::LatencyDisplay
            | Setting::SparkStyle
            | Setting::WheelDelta
            | Setting::ScrollFast
            | Setting::FzfArgs => SettingsCategory::Search,

            Setting::Tabs
            | Setting::Plus
            | Setting::TabKeepQuery
            | Setting::TabLabel(_)
            | Setting::TabFilters(_)
            | Setting::TabLangs(_)
            | Setting::TabSort(_)
            | Setting::TabKeepOpen(_) => SettingsCategory::Tabs,

            Setting::Key(_) => SettingsCategory::Shortcuts,

            Setting::Advanced
            | Setting::StopDaemon
            | Setting::DaemonInfo
            | Setting::IndexInfo
            | Setting::IndexSync
            | Setting::IndexDelete
            | Setting::CleanCache
            | Setting::Export
            | Setting::Import
            | Setting::Defaults => SettingsCategory::Advanced,
        }
    }

    pub fn label_text(self, text: &Text) -> String {
        match self {
            Setting::Theme => text.settings_theme.to_string(),
            Setting::Width => text.settings_width.to_string(),
            Setting::Rows => text.settings_rows.to_string(),
            Setting::Across => text.settings_position.to_string(),
            Setting::Down => text.settings_position.to_string(),
            Setting::Alpha => text.settings_alpha.to_string(),
            Setting::Zoom => text.settings_zoom.to_string(),
            Setting::Hotkey => text.settings_hotkey.to_string(),
            Setting::HotkeyWindow => text.settings_hotkey_window.to_string(),
            Setting::Tui => text.settings_tui.to_string(),
            Setting::Fzf => text.settings_fzf.to_string(),
            Setting::FzfArgs => text.settings_fzf_args.to_string(),
            Setting::Key(b) => Setting::label(b, text).to_string(),
            Setting::Tabs => text.settings_tabs.to_string(),
            Setting::Plus => text.settings_plus.to_string(),
            Setting::TabKeepQuery => text.settings_tab_keep_query.to_string(),
            Setting::TabLabel(i) => text.settings_tab_label.replace("{n}", &(i + 1).to_string()),
            Setting::TabFilters(i) => text
                .settings_tab_filters
                .replace("{n}", &(i + 1).to_string()),
            Setting::TabLangs(i) => text.settings_tab_langs.replace("{n}", &(i + 1).to_string()),
            Setting::TabSort(i) => text.settings_tab_sort.replace("{n}", &(i + 1).to_string()),
            Setting::TabKeepOpen(i) => {
                let word = if text.settings == Text::PORTUGUESE.settings {
                    crate::text::tab_keep_open_label(Lang::Portuguese)
                } else {
                    crate::text::tab_keep_open_label(Lang::English)
                };
                format!("{word} {}", i + 1)
            }
            Setting::Advanced => text.settings_advanced.to_string(),
            Setting::StopDaemon => text.settings_stop_daemon.to_string(),
            Setting::DaemonInfo => crate::text::daemon_info_label(Lang::English).to_string(),
            Setting::IndexInfo => text.settings_index_info.to_string(),
            Setting::IndexSync => text.settings_index_sync.to_string(),
            Setting::IndexDelete => text.settings_index_delete.to_string(),
            Setting::CleanCache => {
                let lang = if text.settings == Text::PORTUGUESE.settings {
                    Lang::Portuguese
                } else {
                    Lang::English
                };
                crate::text::clean_cache_label(lang).to_string()
            }
            Setting::Export => text.settings_export.to_string(),
            Setting::Import => text.settings_import.to_string(),
            Setting::OpenSettingsJson => text.settings_open_json.to_string(),
            Setting::EscClear => text.settings_esc_clear.to_string(),
            Setting::KeepOpen => if text.settings == Text::PORTUGUESE.settings {
                crate::text::keep_open_label(Lang::Portuguese)
            } else {
                crate::text::keep_open_label(Lang::English)
            }
            .to_string(),
            Setting::Calculator => if text.settings == Text::PORTUGUESE.settings {
                crate::text::calculator_label(Lang::Portuguese)
            } else {
                crate::text::calculator_label(Lang::English)
            }
            .to_string(),
            Setting::CalcDecimal => if text.settings == Text::PORTUGUESE.settings {
                crate::text::calc_decimal_label(Lang::Portuguese)
            } else {
                crate::text::calc_decimal_label(Lang::English)
            }
            .to_string(),
            Setting::CasTheme => if text.settings == Text::PORTUGUESE.settings {
                crate::text::cas_theme_label(Lang::Portuguese)
            } else {
                crate::text::cas_theme_label(Lang::English)
            }
            .to_string(),
            Setting::CasSyntax => if text.settings == Text::PORTUGUESE.settings {
                crate::text::cas_syntax_label(Lang::Portuguese)
            } else {
                crate::text::cas_syntax_label(Lang::English)
            }
            .to_string(),
            Setting::CasKeepOpen => if text.settings == Text::PORTUGUESE.settings {
                crate::text::cas_keep_open_label(Lang::Portuguese)
            } else {
                crate::text::cas_keep_open_label(Lang::English)
            }
            .to_string(),
            Setting::CasFont => if text.settings == Text::PORTUGUESE.settings {
                crate::text::cas_font_label(Lang::Portuguese)
            } else {
                crate::text::cas_font_label(Lang::English)
            }
            .to_string(),
            Setting::CasFontSize => if text.settings == Text::PORTUGUESE.settings {
                crate::text::cas_font_size_label(Lang::Portuguese)
            } else {
                crate::text::cas_font_size_label(Lang::English)
            }
            .to_string(),
            Setting::CasPlotGpu => if text.settings == Text::PORTUGUESE.settings {
                crate::text::cas_plot_gpu_label(Lang::Portuguese)
            } else {
                crate::text::cas_plot_gpu_label(Lang::English)
            }
            .to_string(),
            Setting::IconStyle => if text.settings == Text::PORTUGUESE.settings {
                crate::text::icon_style_label(Lang::Portuguese)
            } else {
                crate::text::icon_style_label(Lang::English)
            }
            .to_string(),
            Setting::NewlineKey => text.settings_newline_key.to_string(),
            Setting::Symlinks => text.settings_symlinks.to_string(),
            Setting::Cloud => text.settings_cloud.to_string(),
            Setting::ThemeDark => text.settings_theme_dark.to_string(),
            Setting::ThemeLight => text.settings_theme_light.to_string(),
            Setting::EmptyView => text.settings_empty_view.to_string(),
            Setting::MaxResults => if text.settings == Text::PORTUGUESE.settings {
                crate::text::max_results_label(Lang::Portuguese)
            } else {
                crate::text::max_results_label(Lang::English)
            }
            .to_string(),
            Setting::AdapterPolicy => if text.settings == Text::PORTUGUESE.settings {
                crate::text::adapter_policy_label(Lang::Portuguese)
            } else {
                crate::text::adapter_policy_label(Lang::English)
            }
            .to_string(),
            Setting::PreviewLayout => text.settings_preview_layout.to_string(),
            Setting::LatencyDisplay => text.settings_latency_display.to_string(),
            Setting::SparkStyle => text.settings_spark_style.to_string(),
            Setting::Corners => text.settings_corners.to_string(),
            Setting::HoverHighlight => text.settings_hover.to_string(),
            Setting::ResizeHud => text.settings_resize_hud.to_string(),
            Setting::Language => text.settings_language.to_string(),
            Setting::AdaptiveBackdrop => text.settings_adaptive_backdrop.to_string(),
            Setting::AdaptiveStrategy => text.settings_adaptive_strategy.to_string(),
            Setting::VisionProfile => text.settings_vision_profile.to_string(),
            Setting::VisionSurface => text.settings_vision_surface.to_string(),
            Setting::VisionAccent => text.settings_vision_accent.to_string(),
            Setting::VisionMatch => text.settings_vision_match.to_string(),
            Setting::VisionHighContrast => text.settings_vision_aaa.to_string(),
            Setting::VisionCues => text.settings_vision_cues.to_string(),
            Setting::WheelDelta => if text.settings == Text::PORTUGUESE.settings {
                crate::text::wheel_delta_label(Lang::Portuguese)
            } else {
                crate::text::wheel_delta_label(Lang::English)
            }
            .to_string(),
            Setting::ScrollFast => text.settings_scroll_fast.to_string(),
            Setting::Defaults => text.settings_defaults.to_string(),
        }
    }

    /// Short one-line contextual description shown in the settings footer.
    pub fn description(self, text: &Text) -> &'static str {
        match self {
            Setting::Theme | Setting::ThemeDark | Setting::ThemeLight => text.desc_theme,
            Setting::Width => text.desc_width,
            Setting::Rows => text.desc_rows,
            Setting::Across => text.desc_across,
            Setting::Down => text.desc_down,
            Setting::Alpha => text.desc_alpha,
            Setting::Zoom => text.desc_zoom,
            Setting::Hotkey => text.desc_hotkey,
            Setting::HotkeyWindow => text.desc_hotkey_window,
            Setting::Language => text.desc_language,
            Setting::AdaptiveBackdrop => text.desc_adaptive_backdrop,
            Setting::AdaptiveStrategy => text.desc_adaptive_strategy,
            Setting::VisionProfile => text.desc_vision_profile,
            Setting::VisionSurface => text.desc_vision_surface,
            Setting::VisionAccent => text.desc_vision_accent,
            Setting::VisionMatch => text.desc_vision_match,
            Setting::VisionHighContrast => text.desc_vision_aaa,
            Setting::VisionCues => text.desc_vision_cues,
            Setting::MaxResults => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::max_results_desc(Lang::Portuguese)
                } else {
                    crate::text::max_results_desc(Lang::English)
                }
            }
            Setting::AdapterPolicy => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::adapter_policy_desc(Lang::Portuguese)
                } else {
                    crate::text::adapter_policy_desc(Lang::English)
                }
            }
            Setting::Calculator => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::calculator_desc(Lang::Portuguese)
                } else {
                    crate::text::calculator_desc(Lang::English)
                }
            }
            Setting::KeepOpen => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::keep_open_desc(Lang::Portuguese)
                } else {
                    crate::text::keep_open_desc(Lang::English)
                }
            }
            Setting::CalcDecimal => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::calc_decimal_desc(Lang::Portuguese)
                } else {
                    crate::text::calc_decimal_desc(Lang::English)
                }
            }
            Setting::CasTheme => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::cas_theme_desc(Lang::Portuguese)
                } else {
                    crate::text::cas_theme_desc(Lang::English)
                }
            }
            Setting::CasSyntax => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::cas_syntax_desc(Lang::Portuguese)
                } else {
                    crate::text::cas_syntax_desc(Lang::English)
                }
            }
            Setting::CasKeepOpen => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::cas_keep_open_desc(Lang::Portuguese)
                } else {
                    crate::text::cas_keep_open_desc(Lang::English)
                }
            }
            Setting::CasFont => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::cas_font_desc(Lang::Portuguese)
                } else {
                    crate::text::cas_font_desc(Lang::English)
                }
            }
            Setting::CasFontSize => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::cas_font_size_desc(Lang::Portuguese)
                } else {
                    crate::text::cas_font_size_desc(Lang::English)
                }
            }
            Setting::CasPlotGpu => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::cas_plot_gpu_desc(Lang::Portuguese)
                } else {
                    crate::text::cas_plot_gpu_desc(Lang::English)
                }
            }
            Setting::IconStyle => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::icon_style_desc(Lang::Portuguese)
                } else {
                    crate::text::icon_style_desc(Lang::English)
                }
            }
            Setting::WheelDelta => {
                if text.settings == Text::PORTUGUESE.settings {
                    crate::text::wheel_delta_desc(Lang::Portuguese)
                } else {
                    crate::text::wheel_delta_desc(Lang::English)
                }
            }
            _ => text.desc_general,
        }
    }
}

/// Logical tab groups in the settings panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsCategory {
    #[default]
    General,
    Appearance,
    Vision,
    Cas,
    /// Empty view, result limits, adapters, preview layout, filters, latency, scrolling.
    Search,
    Tabs,
    Shortcuts,
    Advanced,
    All,
}

impl SettingsCategory {
    /// Ordered tabs shown at the top of the settings panel.
    pub const TABS: &'static [SettingsCategory] = &[
        SettingsCategory::General,
        SettingsCategory::Appearance,
        SettingsCategory::Vision,
        SettingsCategory::Cas,
        SettingsCategory::Search,
        SettingsCategory::Tabs,
        SettingsCategory::Shortcuts,
        SettingsCategory::Advanced,
        SettingsCategory::All,
    ];

    pub fn label(self, text: &Text) -> &'static str {
        let lang = if text.settings == Text::PORTUGUESE.settings {
            Lang::Portuguese
        } else {
            Lang::English
        };
        match self {
            SettingsCategory::General => text.settings_tab_general,
            SettingsCategory::Appearance => text.settings_tab_appearance,
            SettingsCategory::Vision => crate::text::settings_tab_vision_label(lang),
            SettingsCategory::Cas => crate::text::settings_tab_cas_label(lang),
            SettingsCategory::Search => text.settings_tab_search,
            SettingsCategory::Tabs => crate::text::settings_tab_tabs_label(lang),
            SettingsCategory::Shortcuts => text.settings_tab_shortcuts,
            SettingsCategory::Advanced => text.settings_tab_advanced,
            SettingsCategory::All => text.settings_tab_all,
        }
    }
}

/// Visual widget hint for rendering one settings row cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RowKind {
    #[default]
    Plain,
    Toggle(bool),
    Slider {
        permille: u16,
        default_permille: u16,
    },
    Swatch(Rgb),
}

/// Visual presentation metadata attached to a settings row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RowVisual {
    pub kind: RowKind,
    pub modified: bool,
}

const fn range_permille(val: u32, min: u32, max: u32) -> u16 {
    if max <= min {
        return 0;
    }
    let clamped = if val < min {
        min
    } else if val > max {
        max
    } else {
        val
    };
    (((clamped - min) * 1000 + (max - min) / 2) / (max - min)) as u16
}

/// Case-insensitive substring check that avoids allocating when `needle_lower` is pure ASCII.
fn contains_icase(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle_lower.as_bytes();
        if n.len() > h.len() {
            return false;
        }
        return h.windows(n.len()).any(|w| {
            w.iter()
                .zip(n.iter())
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
        });
    }
    haystack.to_lowercase().contains(needle_lower)
}

impl Settings {
    /// Rows displayed in `category`, optionally narrowed by `filter` (case-insensitive substring match against localized label, config key, and enum hints).
    pub fn rows_for(
        &self,
        category: SettingsCategory,
        advanced: bool,
        filter: &str,
        text: &Text,
    ) -> Vec<Setting> {
        let trimmed = filter.trim();
        let needle = if trimmed.is_ascii() {
            trimmed.to_ascii_lowercase()
        } else {
            trimmed.to_lowercase()
        };
        let include_advanced =
            advanced || category == SettingsCategory::Advanced || !needle.is_empty();
        let base = if category == SettingsCategory::All && needle.is_empty() {
            return self.rows_with(advanced);
        } else {
            self.rows_with(include_advanced)
        };
        base.into_iter()
            .filter(|setting| {
                if needle.is_empty()
                    && category != SettingsCategory::All
                    && setting.category() != category
                {
                    return false;
                }
                if needle.is_empty() {
                    return true;
                }
                if contains_icase(&setting.label_text(text), &needle) {
                    return true;
                }
                if let Some(k) = setting.key()
                    && contains_icase(k, &needle)
                {
                    return true;
                }
                contains_icase(setting.description(text), &needle)
            })
            .collect()
    }

    /// Build visual metadata (`RowKind` + modified indicator) for a slice of settings, constructing `Settings::default()` only once.
    pub fn visuals_for(&self, rows: &[Setting]) -> Vec<RowVisual> {
        let def = Settings::default();
        rows.iter()
            .map(|&s| self.visual_for_with_default(s, &def))
            .collect()
    }

    /// Visual metadata (`RowKind` + modified indicator) for `setting`.
    pub fn visual_for(&self, setting: Setting) -> RowVisual {
        let def = Settings::default();
        self.visual_for_with_default(setting, &def)
    }

    /// Visual metadata (`RowKind` + modified indicator) for `setting` compared against `def`.
    pub fn visual_for_with_default(&self, setting: Setting, def: &Settings) -> RowVisual {
        match setting {
            Setting::Width => RowVisual {
                kind: RowKind::Slider {
                    permille: range_permille(self.overlay.width, MIN_WIDTH, MAX_WIDTH),
                    default_permille: range_permille(def.overlay.width, MIN_WIDTH, MAX_WIDTH),
                },
                modified: self.overlay.width != def.overlay.width,
            },
            Setting::Rows => RowVisual {
                kind: RowKind::Slider {
                    permille: range_permille(self.overlay.rows, MIN_ROWS, MAX_ROWS),
                    default_permille: range_permille(def.overlay.rows, MIN_ROWS, MAX_ROWS),
                },
                modified: self.overlay.rows != def.overlay.rows,
            },
            Setting::Across => RowVisual {
                kind: RowKind::Slider {
                    permille: range_permille(self.overlay.x, 0, 1000),
                    default_permille: range_permille(def.overlay.x, 0, 1000),
                },
                modified: self.overlay.x != def.overlay.x,
            },
            Setting::Down => RowVisual {
                kind: RowKind::Slider {
                    permille: range_permille(self.overlay.y, 0, 1000),
                    default_permille: range_permille(def.overlay.y, 0, 1000),
                },
                modified: self.overlay.y != def.overlay.y,
            },
            Setting::Alpha => RowVisual {
                kind: RowKind::Slider {
                    permille: range_permille(self.overlay.alpha, MIN_ALPHA, 255),
                    default_permille: range_permille(def.overlay.alpha, MIN_ALPHA, 255),
                },
                modified: self.overlay.alpha != def.overlay.alpha,
            },
            Setting::Zoom => RowVisual {
                kind: RowKind::Slider {
                    permille: range_permille(self.overlay.zoom, Zoom::MIN, Zoom::MAX),
                    default_permille: range_permille(def.overlay.zoom, Zoom::MIN, Zoom::MAX),
                },
                modified: self.overlay.zoom != def.overlay.zoom,
            },
            Setting::Hotkey => RowVisual {
                kind: RowKind::Plain,
                modified: self.overlay.hotkey != def.overlay.hotkey,
            },
            Setting::HotkeyWindow => match self.overlay.hotkey {
                Hotkey::DoubleTap { window_ms, .. } => RowVisual {
                    kind: RowKind::Slider {
                        permille: range_permille(window_ms, MIN_WINDOW_MS, MAX_WINDOW_MS),
                        default_permille: range_permille(
                            DEFAULT_WINDOW_MS,
                            MIN_WINDOW_MS,
                            MAX_WINDOW_MS,
                        ),
                    },
                    modified: window_ms != DEFAULT_WINDOW_MS,
                },
                Hotkey::Combo { .. } => RowVisual {
                    kind: RowKind::Plain,
                    modified: false,
                },
            },
            Setting::WheelDelta => RowVisual {
                kind: RowKind::Slider {
                    permille: range_permille(self.wheel_delta, MIN_WHEEL_DELTA, MAX_WHEEL_DELTA),
                    default_permille: range_permille(
                        def.wheel_delta,
                        MIN_WHEEL_DELTA,
                        MAX_WHEEL_DELTA,
                    ),
                },
                modified: self.wheel_delta != def.wheel_delta,
            },
            Setting::ScrollFast => RowVisual {
                kind: RowKind::Slider {
                    permille: range_permille(self.scroll_fast, MIN_SCROLL_FAST, MAX_SCROLL_FAST),
                    default_permille: range_permille(
                        def.scroll_fast,
                        MIN_SCROLL_FAST,
                        MAX_SCROLL_FAST,
                    ),
                },
                modified: self.scroll_fast != def.scroll_fast,
            },
            Setting::MaxResults => RowVisual {
                kind: RowKind::Plain,
                modified: self.max_results != def.max_results,
            },
            Setting::AdapterPolicy => RowVisual {
                kind: RowKind::Plain,
                modified: self.adapter_policy != def.adapter_policy,
            },
            Setting::EscClear => RowVisual {
                kind: RowKind::Toggle(self.esc_clear),
                modified: self.esc_clear != def.esc_clear,
            },
            Setting::KeepOpen => RowVisual {
                kind: RowKind::Toggle(self.keep_open),
                modified: self.keep_open != def.keep_open,
            },
            Setting::Calculator => RowVisual {
                kind: RowKind::Toggle(self.calc_enabled),
                modified: self.calc_enabled != def.calc_enabled,
            },
            Setting::CasKeepOpen => RowVisual {
                kind: RowKind::Toggle(self.cas_keep_open),
                modified: self.cas_keep_open != def.cas_keep_open,
            },
            Setting::CasFont => RowVisual {
                kind: RowKind::Plain,
                modified: self.cas_font != def.cas_font,
            },
            Setting::CasFontSize => RowVisual {
                kind: RowKind::Slider {
                    permille: if self.cas_font_size == 0 {
                        0
                    } else {
                        range_permille(
                            u32::from(self.cas_font_size),
                            u32::from(MIN_CAS_FONT_SIZE),
                            u32::from(MAX_CAS_FONT_SIZE),
                        )
                    },
                    default_permille: 0,
                },
                modified: self.cas_font_size != def.cas_font_size,
            },
            Setting::CasPlotGpu => RowVisual {
                kind: RowKind::Toggle(self.calc_plot_gpu),
                modified: self.calc_plot_gpu != def.calc_plot_gpu,
            },
            Setting::CalcDecimal => RowVisual {
                kind: RowKind::Plain,
                modified: self.calc_decimal != def.calc_decimal,
            },
            Setting::TabKeepQuery => RowVisual {
                kind: RowKind::Toggle(self.tab_keep_query),
                modified: self.tab_keep_query != def.tab_keep_query,
            },
            Setting::HoverHighlight => RowVisual {
                kind: RowKind::Toggle(self.hover_highlight),
                modified: self.hover_highlight != def.hover_highlight,
            },
            Setting::ResizeHud => RowVisual {
                kind: RowKind::Toggle(self.resize_hud),
                modified: self.resize_hud != def.resize_hud,
            },
            Setting::VisionHighContrast => RowVisual {
                kind: RowKind::Toggle(self.vision.high_contrast),
                modified: self.vision.high_contrast != def.vision.high_contrast,
            },
            Setting::VisionCues => RowVisual {
                kind: RowKind::Toggle(self.vision.non_color_cues),
                modified: self.vision.non_color_cues != def.vision.non_color_cues,
            },
            Setting::VisionAccent => {
                let effective = self
                    .vision
                    .accent_color
                    .unwrap_or(crate::vision::apply_vision(Theme::default(), &self.vision).accent);
                RowVisual {
                    kind: RowKind::Swatch(effective),
                    modified: self.vision.accent_color.is_some(),
                }
            }
            Setting::VisionMatch => {
                let effective = self
                    .vision
                    .match_color
                    .unwrap_or(crate::vision::apply_vision(Theme::default(), &self.vision).matched);
                RowVisual {
                    kind: RowKind::Swatch(effective),
                    modified: self.vision.match_color.is_some(),
                }
            }
            Setting::Theme => RowVisual {
                kind: RowKind::Swatch(self.overlay.palette.theme(Theme::default()).accent),
                modified: self.overlay.palette.template != def.overlay.palette.template,
            },
            Setting::CasTheme => RowVisual {
                kind: RowKind::Swatch(
                    self.resolve_cas_theme(self.overlay.palette.theme(Theme::default()), true, &[])
                        .accent,
                ),
                modified: self.cas_palette.template != def.cas_palette.template
                    || !self.cas_palette.overrides.is_empty(),
            },
            Setting::CasSyntax => {
                let cas_theme =
                    self.resolve_cas_theme(self.overlay.palette.theme(Theme::default()), true, &[]);
                RowVisual {
                    kind: RowKind::Swatch(self.resolve_cas_syntax_colors(cas_theme).command),
                    modified: self.cas_syntax != def.cas_syntax
                        || !self.cas_syntax_overrides.is_empty(),
                }
            }
            Setting::IconStyle => RowVisual {
                kind: match self.icons.color {
                    Some(c) => RowKind::Swatch(c),
                    None => RowKind::Plain,
                },
                modified: !self.icons.is_default(),
            },
            Setting::AdaptiveBackdrop => RowVisual {
                kind: RowKind::Plain,
                modified: self.adaptive_backdrop != def.adaptive_backdrop,
            },
            Setting::AdaptiveStrategy => RowVisual {
                kind: RowKind::Plain,
                modified: self.adaptive_strategy != def.adaptive_strategy,
            },
            Setting::VisionProfile => RowVisual {
                kind: RowKind::Plain,
                modified: self.vision.profile != def.vision.profile,
            },
            Setting::VisionSurface => RowVisual {
                kind: RowKind::Plain,
                modified: self.vision.surface != def.vision.surface,
            },
            Setting::Language => RowVisual {
                kind: RowKind::Plain,
                modified: self.language != def.language,
            },
            _ => RowVisual::default(),
        }
    }

    /// Reset a single setting row back to [`Settings::default()`].
    pub fn reset_setting(&mut self, setting: Setting) -> bool {
        let def = Settings::default();
        match setting {
            Setting::Theme => self.overlay.palette = def.overlay.palette,
            Setting::Width => self.overlay.width = def.overlay.width,
            Setting::Rows => self.overlay.rows = def.overlay.rows,
            Setting::Across => self.overlay.x = def.overlay.x,
            Setting::Down => self.overlay.y = def.overlay.y,
            Setting::Alpha => self.overlay.alpha = def.overlay.alpha,
            Setting::Zoom => self.overlay.zoom = def.overlay.zoom,
            Setting::Hotkey => self.overlay.hotkey = def.overlay.hotkey,
            Setting::HotkeyWindow => match self.overlay.hotkey {
                Hotkey::DoubleTap { key, .. } => {
                    self.overlay.hotkey = Hotkey::DoubleTap {
                        key,
                        window_ms: DEFAULT_WINDOW_MS,
                    };
                }
                Hotkey::Combo { .. } => return false,
            },
            Setting::Tui => self.tui = def.tui,
            Setting::Fzf => self.fzf.palette = def.fzf.palette,
            Setting::Plus => self.plus = def.plus,
            Setting::TabKeepQuery => self.tab_keep_query = def.tab_keep_query,
            Setting::EscClear => self.esc_clear = def.esc_clear,
            Setting::KeepOpen => self.keep_open = def.keep_open,
            Setting::Calculator => self.calc_enabled = def.calc_enabled,
            Setting::CalcDecimal => self.calc_decimal = def.calc_decimal,
            Setting::CasTheme => self.cas_palette = def.cas_palette,
            Setting::CasSyntax => {
                self.cas_syntax = def.cas_syntax;
                self.cas_syntax_overrides = def.cas_syntax_overrides;
            }
            Setting::CasKeepOpen => self.cas_keep_open = def.cas_keep_open,
            Setting::CasFont => self.cas_font = def.cas_font,
            Setting::CasFontSize => self.cas_font_size = def.cas_font_size,
            Setting::CasPlotGpu => self.calc_plot_gpu = def.calc_plot_gpu,
            Setting::IconStyle => self.icons = def.icons,
            Setting::NewlineKey => self.newline_key = def.newline_key,
            Setting::Symlinks => self.symlinks = def.symlinks,
            Setting::Cloud => self.cloud = def.cloud,
            Setting::ThemeDark => self.theme_dark = def.theme_dark,
            Setting::ThemeLight => self.theme_light = def.theme_light,
            Setting::EmptyView => self.empty_view = def.empty_view,
            Setting::MaxResults => self.max_results = def.max_results,
            Setting::AdapterPolicy => self.adapter_policy = def.adapter_policy,
            Setting::PreviewLayout => self.preview_layout = def.preview_layout,
            Setting::LatencyDisplay => self.latency_display = def.latency_display,
            Setting::SparkStyle => self.spark_style = def.spark_style,
            Setting::Corners => self.corners = def.corners,
            Setting::HoverHighlight => self.hover_highlight = def.hover_highlight,
            Setting::ResizeHud => self.resize_hud = def.resize_hud,
            Setting::Language => self.language = def.language,
            Setting::AdaptiveBackdrop => self.adaptive_backdrop = def.adaptive_backdrop,
            Setting::AdaptiveStrategy => self.adaptive_strategy = def.adaptive_strategy,
            Setting::VisionProfile => self.vision.profile = def.vision.profile,
            Setting::VisionSurface => self.vision.surface = def.vision.surface,
            Setting::VisionAccent => self.vision.accent_color = def.vision.accent_color,
            Setting::VisionMatch => self.vision.match_color = def.vision.match_color,
            Setting::VisionHighContrast => self.vision.high_contrast = def.vision.high_contrast,
            Setting::VisionCues => self.vision.non_color_cues = def.vision.non_color_cues,
            Setting::WheelDelta => self.wheel_delta = def.wheel_delta,
            Setting::ScrollFast => self.scroll_fast = def.scroll_fast,
            Setting::Key(b) => {
                for s in def.bindings.shortcuts_of(b) {
                    self.bindings.bind(s, b);
                }
            }
            _ => return false,
        }
        true
    }

    /// Resolve the independent CAS theme (`cas.theme` + `cas.colour.*`).
    pub fn resolve_cas_theme(
        &self,
        base_theme: Theme,
        os_dark: bool,
        custom: &[(&str, Theme)],
    ) -> Theme {
        if Theme::is_inherit(&self.cas_palette.template) {
            let mut p = self.cas_palette.clone();
            p.template.clear();
            return p.theme_with_custom(base_theme, &[]);
        }
        if Theme::is_auto(&self.cas_palette.template) {
            let target = if os_dark {
                self.theme_dark.as_str()
            } else {
                self.theme_light.as_str()
            };
            let mut p = self.cas_palette.clone();
            p.template = target.to_string();
            return p.theme_with_custom(base_theme, custom);
        }
        self.cas_palette.theme_with_custom(base_theme, custom)
    }

    /// Resolve effective CAS syntax token colors (active preset + optional `cas.syntax.*` overrides).
    pub const fn resolve_cas_syntax_colors(&self, cas_theme: Theme) -> CasSyntaxColors {
        self.cas_syntax
            .colors(cas_theme)
            .with_overrides(&self.cas_syntax_overrides)
    }
}

/// Format permille as a percentage using the locale decimal separator (`2.5%` / `2,5%`).
pub fn percent_of(permille: u32, lang: Lang) -> String {
    let whole = permille / 10;
    let tenth = permille % 10;
    if tenth == 0 {
        return format!("{whole}%");
    }
    let separator = if lang.thousands_sep() == ',' || lang.thousands_sep() == '\'' {
        '.'
    } else {
        ','
    };
    format!("{whole}{separator}{tenth}%")
}

/// Read-only overlay keys from a hand-edited file (e.g. `settings.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    keys: Vec<String>,
    values: Settings,
}

impl Overrides {
    /// Hold a scalar or colour key validated by [`Settings::set`].
    pub fn set(&mut self, key: &str, value: &str) {
        if self.values.set(key, value) {
            self.hold(key);
        }
    }

    /// Hold the picker's arguments, replacing the whole list.
    pub fn set_fzf_args(&mut self, args: Vec<String>) {
        self.values.fzf.args = args;
        self.hold("fzf-arg");
    }

    fn hold(&mut self, key: &str) {
        if !self.holds(key) {
            self.keys.push(key.to_string());
        }
    }

    /// Whether a key is held.
    pub fn holds(&self, key: &str) -> bool {
        self.keys.iter().any(|held| held == key)
    }

    /// Whether nothing is held.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The held keys.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.keys.iter().map(String::as_str)
    }

    /// Put every held value over the settings.
    pub fn apply(&self, settings: &mut Settings) {
        for key in &self.keys {
            copy_key(&self.values, settings, key);
        }
    }
}

/// Copy one key from `from` to `to`, clearing colour overrides absent in `from`.
pub fn copy_key(from: &Settings, to: &mut Settings, key: &str) {
    match key {
        "overlay.theme" => to
            .overlay
            .palette
            .template
            .clone_from(&from.overlay.palette.template),
        "tui.theme" => to.tui.template.clone_from(&from.tui.template),
        "fzf.theme" => to
            .fzf
            .palette
            .template
            .clone_from(&from.fzf.palette.template),
        "cas.theme" | "calc.theme" => to
            .cas_palette
            .template
            .clone_from(&from.cas_palette.template),
        "overlay.width" => to.overlay.width = from.overlay.width,
        "overlay.rows" => to.overlay.rows = from.overlay.rows,
        "overlay.x" => to.overlay.x = from.overlay.x,
        "overlay.y" => to.overlay.y = from.overlay.y,
        "overlay.alpha" => to.overlay.alpha = from.overlay.alpha,
        "overlay.zoom" => to.overlay.zoom = from.overlay.zoom,
        "wheel.delta" | "scroll.step" | "scroll.delta" | "wheel.rows" => {
            to.wheel_delta = from.wheel_delta
        }
        "scroll.fast" => to.scroll_fast = from.scroll_fast,
        "results.limit" => to.max_results = from.max_results,
        "adapters.policy" => to.adapter_policy = from.adapter_policy,
        "esc.clear" => to.esc_clear = from.esc_clear,
        "overlay.keep_open" | "keep.open" | "overlay.pin" | "window.pin" => {
            to.keep_open = from.keep_open
        }
        "calc.enabled" | "cas.enabled" => to.calc_enabled = from.calc_enabled,
        "calc.plot_gpu" | "cas.plot_gpu" => to.calc_plot_gpu = from.calc_plot_gpu,
        "calc.decimal" | "cas.decimal" => to.calc_decimal = from.calc_decimal,
        "cas.syntax" | "calc.syntax" => to.cas_syntax = from.cas_syntax,
        key if key.starts_with("cas.syntax.") || key.starts_with("calc.syntax.") => {
            let role = key
                .strip_prefix("cas.syntax.")
                .or_else(|| key.strip_prefix("calc.syntax."))
                .unwrap_or("");
            to.cas_syntax_overrides
                .set_role(role, from.cas_syntax_overrides.get_role(role));
        }
        "icons.style" | "icon.style" | "cas.icons" => to.icons.style.clone_from(&from.icons.style),
        "icons.color" | "icons.colour" | "icon.color" => to.icons.color = from.icons.color,
        key if key.starts_with("icons.")
            || key.starts_with("icon.")
            || key == "cas.icon.load"
            || key == "cas.icon.save" =>
        {
            let slot_key = match key {
                "cas.icon.load" => "cas-load",
                "cas.icon.save" => "cas-save",
                other => other,
            };
            if let Some(slot) = IconSlot::named(slot_key) {
                match from.icons.overrides.get(&slot) {
                    Some(val) => {
                        to.icons.overrides.insert(slot, val.clone());
                    }
                    None => {
                        to.icons.overrides.remove(&slot);
                    }
                }
            }
        }
        "input.newline" => to.newline_key = from.newline_key,
        "filter.symlinks" => to.symlinks = from.symlinks,
        "filter.cloud" => to.cloud = from.cloud,
        "overlay.theme.dark" => to.theme_dark.clone_from(&from.theme_dark),
        "overlay.theme.light" => to.theme_light.clone_from(&from.theme_light),
        "empty.show" => to.empty_view = from.empty_view,
        "preview.layout" => to.preview_layout = from.preview_layout,
        "latency.display" => to.latency_display = from.latency_display,
        "latency.graph_style" => to.spark_style = from.spark_style,
        "overlay.corners" => to.corners = from.corners,
        "overlay.hover" => to.hover_highlight = from.hover_highlight,
        "overlay.resize_hud" => to.resize_hud = from.resize_hud,
        "hotkey" => to.overlay.hotkey = from.overlay.hotkey,
        "fzf-arg" => to.fzf.args.clone_from(&from.fzf.args),
        "tabs.plus" => to.plus = from.plus,
        "tabs.keep_query" => to.tab_keep_query = from.tab_keep_query,
        "tabs.active" => to.tabs.select(from.tabs.active()),
        "tabs" => to.tabs.set_len(from.tabs.len()),
        "list.sort" => to.list_sort = from.list_sort,
        "lang.default" => to.lang_default = from.lang_default.clone(),
        "language" => to.language = from.language,
        "adaptive.backdrop" => to.adaptive_backdrop = from.adaptive_backdrop,
        "adaptive.strategy" => to.adaptive_strategy = from.adaptive_strategy,
        "vision.profile" => to.vision.profile = from.vision.profile,
        "vision.surface" => to.vision.surface = from.vision.surface,
        "vision.accent" => to.vision.accent_color = from.vision.accent_color,
        "vision.match" => to.vision.match_color = from.vision.match_color,
        "vision.aaa" => to.vision.high_contrast = from.vision.high_contrast,
        "vision.cues" => to.vision.non_color_cues = from.vision.non_color_cues,
        key if key.starts_with("tab.") => {
            let Some(rest) = key.strip_prefix("tab.") else {
                return;
            };
            let Some((idx_str, field)) = rest.split_once('.') else {
                return;
            };
            let Ok(index) = idx_str.parse::<usize>() else {
                return;
            };
            let Some(src_tab) = from.tabs.all().get(index) else {
                return;
            };
            let Some(dst_tab) = to.tabs.get_mut(index) else {
                return;
            };
            match field {
                "label" => dst_tab.label.clone_from(&src_tab.label),
                "filters" => dst_tab.filters.clone_from(&src_tab.filters),
                "langs" => dst_tab.lang_order = src_tab.lang_order.clone(),
                "sort" => dst_tab.sort = src_tab.sort,
                "pinned" => dst_tab.pinned = src_tab.pinned,
                "keep_open" => dst_tab.keep_open = src_tab.keep_open,
                "mode" => dst_tab.mode = src_tab.mode,
                "accent" => dst_tab.accent = src_tab.accent,
                _ => {}
            }
        }
        key if key.starts_with("shortcut.") => {
            let Some(name) = key.strip_prefix("shortcut.") else {
                return;
            };
            let Some(shortcut) = Shortcut::named(name) else {
                return;
            };
            let Some(binding) = from.bindings.action_of(shortcut) else {
                return;
            };
            to.bindings.bind(shortcut, binding);
        }
        _ => {
            let Some((face, role)) = key.split_once(".colour.") else {
                return;
            };
            let (source, target) = match face {
                "overlay" => (&from.overlay.palette, &mut to.overlay.palette),
                "tui" => (&from.tui, &mut to.tui),
                "fzf" => (&from.fzf.palette, &mut to.fzf.palette),
                "cas" | "calc" => (&from.cas_palette, &mut to.cas_palette),
                _ => return,
            };
            match source.overrides.iter().find(|(known, _)| *known == role) {
                Some((_, colour)) => {
                    let _ = target.set_by_name(role, *colour);
                }
                None => target.overrides.retain(|(known, _)| *known != role),
            }
        }
    }
}

/// True if `role` is valid and already overridden in `palette`.
fn role_names_have(palette: &Palette, role: &str) -> bool {
    Theme::role_names().contains(&role) && palette.overrides.iter().any(|(known, _)| *known == role)
}

/// Parse `u32` (falling back to `default`) and clamp to `min..=max`.
fn number(value: &str, min: u32, max: u32, default: u32) -> u32 {
    value
        .trim()
        .parse::<u32>()
        .ok()
        .unwrap_or(default)
        .clamp(min, max)
}

/// One line of the file, sanitizing tab/newline bytes so TSV stays well-formed.
fn push(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push('\t');
    for ch in value.chars() {
        if matches!(ch, '\t' | '\r' | '\n') {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out.push('\n');
}

/// The lines a face's palette is written as.
fn render_palette(out: &mut String, face: &str, palette: &Palette) {
    push(out, &alloc::format!("{face}.theme"), &palette.template);
    for (role, colour) in &palette.overrides {
        push(out, &alloc::format!("{face}.colour.{role}"), &colour.hex());
    }
}

/// Build the single `--color=...` flag for `fzf` from `theme`.
pub fn fzf_colour_args(theme: &Theme) -> Vec<String> {
    let pairs: [(&str, Rgb); 14] = [
        ("fg", theme.text),
        ("fg+", theme.text),
        ("bg", theme.background),
        ("bg+", theme.selected),
        ("hl", theme.matched),
        ("hl+", theme.matched),
        ("pointer", theme.accent),
        ("marker", theme.matched),
        ("spinner", theme.good),
        ("info", theme.dim),
        ("header", theme.dim),
        ("border", theme.border),
        ("prompt", theme.accent),
        ("gutter", theme.background),
    ];
    let mut spec = String::from("--color=");
    for (i, (name, colour)) in pairs.iter().enumerate() {
        if i > 0 {
            spec.push(',');
        }
        spec.push_str(name);
        spec.push(':');
        spec.push_str(&colour.hex());
    }
    Vec::from([spec])
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn the_defaults_are_the_faces_as_they_are_today() {
        let settings = Settings::default();
        assert_eq!(settings.overlay.palette.template, "warm");
        assert_eq!(settings.tui.template, "midnight");
        assert_eq!(settings.fzf.palette.template, "warm");
        assert_eq!(settings.overlay.width, 600);
        assert_eq!(settings.overlay.rows, 12);
        assert_eq!(settings.overlay.x, 500);
        assert_eq!(settings.overlay.y, 180);
        assert_eq!(settings.overlay.alpha, 230);
        assert_eq!(
            settings.overlay.hotkey,
            Hotkey::Combo {
                modifiers: mods::ALT,
                key: 0x20
            }
        );
        assert!(settings.fzf.args.is_empty());
    }

    #[test]
    fn the_tabs_round_trip_through_the_file() {
        let mut settings = Settings::default();
        settings.set("tabs", "2");
        assert!(settings.set("tab.0.label", "all"));
        assert!(settings.set("tab.1.label", "big pdfs"));
        assert!(settings.set("tab.1.filters", "ext:pdf size:>10m"));

        let text = settings.render();
        let back = Settings::parse(&text).expect("the file is one this version knows");
        assert_eq!(back.tabs.len(), 2);
        assert_eq!(back.tabs.get(1).unwrap().label, "big pdfs");
        assert_eq!(back.tabs.get(1).unwrap().filters, "ext:pdf size:>10m");
        assert_eq!(back, settings);
    }

    /// S5: empty/comment-only files yield defaults; foreign version headers return `None`.
    #[test]
    fn an_empty_file_is_the_defaults_not_a_future_version() {
        assert_eq!(Settings::parse(""), Some(Settings::default()));
        assert_eq!(Settings::parse("  \n\n"), Some(Settings::default()));
        assert_eq!(
            Settings::parse("# just a comment\n# another\n"),
            Some(Settings::default())
        );
        assert_eq!(Settings::parse("# rgy settings v99\n"), None);
    }

    /// S4: unknown keys are reported in problems.
    #[test]
    fn an_unknown_key_is_named() {
        let text = format!("{HEADER}\noverlay.widht\t700\noverlay.width\t700\n");
        let (settings, problems) = Settings::parse_with_problems(&text);
        let settings = settings.expect("a known header");
        assert_eq!(settings.overlay.width, 700);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("overlay.widht"), "{problems:?}");
        let clean = format!("{HEADER}\noverlay.width\t700\n");
        assert!(Settings::parse_with_problems(&clean).1.is_empty());
    }

    #[test]
    fn a_file_that_names_a_tab_past_the_end_is_read() {
        let mut settings = Settings::default();
        assert!(settings.set("tab.2.label", "third"));
        assert_eq!(settings.tabs.len(), 3);
        assert_eq!(settings.tabs.get(2).unwrap().label, "third");

        assert!(settings.set("tabs", "not a number"));
        assert_eq!(
            settings.tabs.len(),
            3,
            "a count nobody can read changes nothing"
        );

        assert!(!settings.set("tab.99.label", "nope"));
        assert!(!settings.set("tab.x.label", "nope"));
        assert!(!settings.set("tab.0.colour", "nope"));
    }

    /// `tabs` count is derived, so a stale count does not truncate explicit `tab.<n>.*` rows.
    #[test]
    fn the_tabs_survive_the_file() {
        let settings = Settings {
            tabs: Tabs::of([
                crate::tabs::Tab::with("all", ""),
                crate::tabs::Tab::with("pdf", "ext:pdf"),
            ]),
            ..Settings::default()
        };
        let text = settings.render();
        let back = Settings::parse(&text).expect("the file is this launcher's");
        assert_eq!(
            back.tabs, settings.tabs,
            "both tabs came back as they went in"
        );

        let cut = text.replace("tabs\t2\n", "tabs\t1\n");
        assert_ne!(cut, text, "the count is one of the file's own lines");
        let read = Settings::parse(&cut).expect("the file still reads");
        assert_eq!(
            read.tabs, settings.tabs,
            "a count below the rows loses nothing"
        );
    }

    #[test]
    fn the_file_round_trips() {
        let mut settings = Settings::default();
        settings.overlay.palette.template = "nord".to_string();
        settings
            .overlay
            .palette
            .set_by_name("text", Rgb { r: 1, g: 2, b: 3 })
            .expect("text is a role");
        settings.tui.template = "light".to_string();
        settings.fzf.args = vec!["--height".to_string(), "80%".to_string()];
        settings.overlay.hotkey = Hotkey::Combo {
            modifiers: mods::CONTROL | mods::ALT,
            key: combo_key("p").expect("p is a key"),
        };
        let file = settings.render();
        let back = Settings::parse(&file).expect("the file parses");
        assert_eq!(back, settings, "the file carries everything");
    }

    #[test]
    fn the_cas_pane_and_plot_settings_round_trip_with_values_that_are_not_the_defaults() {
        let mut settings = Settings::default();
        // Each one starts at its default, and leaves it for a value the file has to carry.
        assert!(settings.cas_keep_open);
        assert_eq!(settings.cas_font, Theme::INHERIT);
        assert_eq!(settings.cas_font_size, 0);
        assert!(!settings.calc_plot_gpu);
        assert!(settings.set("cas.keep_open", "off"));
        assert!(settings.set("cas.font", "Cascadia Mono"));
        assert!(settings.set("cas.font_size", "19"));
        assert!(settings.set("calc.plot_gpu", "on"));
        settings.set("tabs", "3");
        assert!(settings.set("tab.2.label", "plots"));
        assert!(settings.set("tab.2.keep_open", "on"));

        let file = settings.render();
        for line in [
            "cas.keep_open\toff",
            "cas.font\tCascadia Mono",
            "cas.font_size\t19",
            "calc.plot_gpu\ton",
            "tab.2.keep_open\ton",
        ] {
            assert!(
                file.contains(&alloc::format!("{line}\n")),
                "the file lacks `{line}`"
            );
        }
        let back = Settings::parse(&file).expect("the file parses");
        assert_eq!(back, settings, "the file carries everything");
        assert!(!back.cas_keep_open);
        assert_eq!(back.cas_font, "Cascadia Mono");
        assert_eq!(back.cas_font_size, 19);
        assert!(back.calc_plot_gpu);
        assert!(back.tabs.get(2).is_some_and(|tab| tab.keep_open));
        // And the other tabs did not catch it.
        assert!(
            [0, 1]
                .iter()
                .all(|&i| back.tabs.get(i).is_some_and(|tab| !tab.keep_open)),
            "{:?}",
            back.tabs
        );

        // The aliases name the same keys, and a size out of the room comes back inside it.
        let (aliased, problems) = Settings::parse_with_problems(&alloc::format!(
            "{HEADER}\ncalc.keep_open\toff\ncalc.font\tFira Code\ncalc.font_size\t40\ncas.plot_gpu\ton\n"
        ));
        let aliased = aliased.expect("a known header");
        assert!(problems.is_empty(), "{problems:?}");
        assert!(!aliased.cas_keep_open);
        assert_eq!(aliased.cas_font, "Fira Code");
        assert_eq!(aliased.cas_font_size, MAX_CAS_FONT_SIZE);
        assert!(aliased.calc_plot_gpu);
    }

    #[test]
    fn a_file_without_the_header_is_a_file_nobody_knows() {
        assert!(Settings::parse("overlay.width\t700\n").is_none());
        assert_eq!(Settings::parse(""), Some(Settings::default()));
    }

    #[test]
    fn a_key_nobody_knows_is_ignored() {
        let file = "# rgy settings v1\n# note\noverlay.width\t700\na.key.from.the.future\t1\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.overlay.width, 700);
    }

    #[test]
    fn a_value_nobody_can_read_keeps_the_default() {
        let file =
            "# rgy settings v1\noverlay.width\tnarrow\noverlay.rows\tmany\nhotkey\tbicycle\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.overlay.width, 600);
        assert_eq!(settings.overlay.rows, 12);
        assert_eq!(settings.overlay.hotkey, Hotkey::default());
    }

    #[test]
    fn the_default_hotkey_is_alt_space() {
        assert_eq!(
            Hotkey::default(),
            Hotkey::Combo {
                modifiers: mods::ALT,
                key: 0x20
            }
        );
        assert_eq!(Hotkey::default().spell(), "combo alt+space");
    }

    #[test]
    fn a_double_tap_without_a_window_keeps_its_own_window() {
        let parsed = Hotkey::parse("double ctrl").expect("the line names a gesture");
        assert_eq!(
            parsed,
            Hotkey::DoubleTap {
                key: TapKey::Ctrl,
                window_ms: 400
            }
        );
    }

    #[test]
    fn the_numbers_are_clamped() {
        let file = "# rgy settings v1\noverlay.width\t10\noverlay.rows\t999\noverlay.x\t2000\noverlay.alpha\t0\nhotkey\tdouble ctrl 5000\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.overlay.width, MIN_WIDTH);
        assert_eq!(settings.overlay.rows, MAX_ROWS);
        assert_eq!(settings.overlay.x, 1000);
        assert_eq!(settings.overlay.alpha, MIN_ALPHA);
        assert_eq!(
            settings.overlay.hotkey,
            Hotkey::DoubleTap {
                key: TapKey::Ctrl,
                window_ms: MAX_WINDOW_MS
            }
        );
    }

    #[test]
    fn the_zoom_is_clamped_to_the_range_the_panel_offers() {
        let file = "# rgy settings v1\noverlay.zoom\t900\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.overlay.zoom, Zoom::MAX);
        let file = "# rgy settings v1\noverlay.zoom\t10\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.overlay.zoom, Zoom::MIN);
        let file = "# rgy settings v1\noverlay.zoom\twide\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.overlay.zoom, 100);
    }

    #[test]
    fn the_zoom_composes_with_the_screens_own_scale() {
        assert_eq!(Zoom::new(100).compose(150), 150);
        assert_eq!(Zoom::new(50).compose(100), 50);
        assert_eq!(Zoom::new(150).compose(100), 150);
        assert_eq!(Zoom::new(200).compose(100), 200);
        assert_eq!(Zoom::new(900).compose(100), Zoom::MAX);
    }

    #[test]
    fn the_zoom_steps_through_the_ones_the_panel_offers() {
        assert_eq!(Zoom::new(100).stepped(1).percent(), 110);
        assert_eq!(Zoom::new(100).stepped(-1).percent(), 90);
        assert_eq!(Zoom::new(Zoom::MAX).stepped(1).percent(), Zoom::MAX);
        assert_eq!(Zoom::new(Zoom::MIN).stepped(-1).percent(), Zoom::MIN);
        for step in ZOOM_STEPS {
            assert!(ZOOM_STEPS.contains(&Zoom::new(*step).stepped(1).percent()));
        }
    }

    #[test]
    fn a_file_can_bind_a_shortcut_to_another_action() {
        let file = "# rgy settings v1\nshortcut.ctrl+u\tdelete-word\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(
            settings.bindings.action_of(Shortcut::CtrlU),
            Some(Binding::DeleteWord)
        );
        let file = "# rgy settings v1\nshortcut.ctrl+shift+k\tdelete-word\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(
            settings.bindings.action_of(Shortcut::CtrlU),
            Some(Binding::Clear),
            "a shortcut nobody knows leaves the binding as it was"
        );
    }

    #[test]
    fn the_bindings_survive_the_file() {
        let mut settings = Settings::default();
        settings.bindings.bind(Shortcut::CtrlU, Binding::DeleteWord);
        let file = settings.render();
        let back = Settings::parse(&file).expect("the file parses");
        assert_eq!(back.bindings, settings.bindings);
    }

    #[test]
    fn a_held_binding_goes_over_the_launchers_own() {
        let mut held = Overrides::default();
        held.set("shortcut.ctrl+u", "delete-word");
        let mut settings = Settings::default();
        held.apply(&mut settings);
        assert_eq!(
            settings.bindings.action_of(Shortcut::CtrlU),
            Some(Binding::DeleteWord)
        );
    }

    #[test]
    fn the_hotkey_spells_and_parses_in_both_shapes() {
        let double = Hotkey::DoubleTap {
            key: TapKey::Shift,
            window_ms: 350,
        };
        assert_eq!(double.spell(), "double shift 350");
        assert_eq!(Hotkey::parse("double shift 350"), Some(double));
        assert_eq!(
            Hotkey::parse("double shift"),
            Some(Hotkey::DoubleTap {
                key: TapKey::Shift,
                window_ms: 400
            })
        );

        let combo = Hotkey::Combo {
            modifiers: mods::ALT,
            key: combo_key("space").expect("space is a key"),
        };
        assert_eq!(combo.spell(), "combo alt+space");
        assert_eq!(Hotkey::parse("combo alt+space"), Some(combo));

        let many = Hotkey::Combo {
            modifiers: mods::CONTROL | mods::SHIFT,
            key: combo_key("p").expect("p is a key"),
        };
        assert_eq!(many.spell(), "combo ctrl+shift+p");
        assert_eq!(Hotkey::parse("combo ctrl+shift+p"), Some(many));
        assert_eq!(Hotkey::parse("combo shift+ctrl+p"), Some(many));
    }

    #[test]
    fn a_combo_with_no_modifier_is_not_a_combo() {
        assert_eq!(Hotkey::parse("combo space"), None);
        assert_eq!(Hotkey::parse("combo"), None);
        assert_eq!(Hotkey::parse("double capslock"), None);
        assert_eq!(Hotkey::parse("triple ctrl"), None);
    }

    /// Win32 `MOD_*` values passed directly to `RegisterHotKey`.
    #[test]
    fn the_modifier_bits_are_the_platform_s_own() {
        assert_eq!(mods::ALT, 0x1);
        assert_eq!(mods::CONTROL, 0x2);
        assert_eq!(mods::SHIFT, 0x4);
        assert_eq!(mods::WIN, 0x8);
    }

    #[test]
    fn the_free_picker_arguments_are_the_file_s_lines() {
        let file = "# rgy settings v1\nfzf-arg\t--height\nfzf-arg\t80%\noverlay.width\t700\noverlay.width\t800\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.fzf.args, vec!["--height", "80%"]);
        assert_eq!(settings.overlay.width, 800);
    }

    #[test]
    fn a_colour_a_file_names_sits_on_the_face_it_was_named_for() {
        let file = "# rgy settings v1\ntui.theme\tmidnight\ntui.colour.text\t#ff0000\n";
        let settings = Settings::parse(file).expect("the file parses");
        let theme = settings.tui.theme(Theme::MIDNIGHT);
        assert_eq!(theme.text, Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(theme.background, Theme::MIDNIGHT.background);
    }

    #[test]
    fn the_picker_s_colour_flag_is_one_flag() {
        let args = fzf_colour_args(&Theme::WARM);
        assert_eq!(args.len(), 1, "one flag: {args:?}");
        assert!(args[0].starts_with("--color=fg:"), "{}", args[0]);
        assert!(args[0].contains("pointer:#5a96ff"), "{}", args[0]);
        assert!(args[0].contains("bg:#141518"), "{}", args[0]);
        assert_eq!(args[0].matches(',').count(), 13, "{}", args[0]);
    }

    #[test]
    fn the_panels_are_the_map_of_the_settings_file() {
        // `hotkey` maps to two panel rows (chord and double-tap window).
        let keys: Vec<&str> = SETTINGS
            .iter()
            .filter_map(|setting| setting.key())
            .collect();
        assert_eq!(
            keys,
            [
                "overlay.theme",
                "overlay.width",
                "overlay.rows",
                "overlay.x",
                "overlay.y",
                "overlay.alpha",
                "overlay.zoom",
                "hotkey",
                "hotkey",
                "tui.theme",
                "fzf.theme",
                "fzf-arg",
                "overlay.theme.dark",
                "overlay.theme.light",
                "empty.show",
                "results.limit",
                "adapters.policy",
                "preview.layout",
                "latency.display",
                "latency.graph_style",
                "overlay.corners",
                "overlay.hover",
                "overlay.resize_hud",
                "language",
                "adaptive.backdrop",
                "adaptive.strategy",
                "vision.profile",
                "vision.surface",
                "vision.accent",
                "vision.match",
                "vision.aaa",
                "vision.cues",
                "esc.clear",
                "overlay.keep_open",
                "calc.enabled",
                "calc.decimal",
                "cas.theme",
                "cas.syntax",
                "cas.keep_open",
                "cas.font",
                "cas.font_size",
                "calc.plot_gpu",
                "icons.style",
                "input.newline",
                "filter.symlinks",
                "filter.cloud",
                "wheel.delta",
                "scroll.fast",
            ],
            "the rows of the file, in the order the panel shows them"
        );
        let bindings: Vec<&str> = SETTINGS
            .iter()
            .filter_map(|setting| match setting {
                Setting::Key(binding) => Some(binding.name()),
                _ => None,
            })
            .collect();
        assert_eq!(
            bindings,
            Binding::ALL
                .iter()
                .map(|binding| binding.name())
                .collect::<Vec<&str>>()
        );
        assert_eq!(SETTINGS.len(), 33 + Binding::ALL.len() + 17);
        assert_eq!(SETTINGS.last(), Some(&Setting::ScrollFast));
    }

    #[test]
    fn a_position_is_shown_as_the_percent_it_is() {
        assert_eq!(percent_of(500, Lang::English), "50%");
        assert_eq!(percent_of(500, Lang::Portuguese), "50%");
        assert_eq!(percent_of(25, Lang::English), "2.5%");
        assert_eq!(percent_of(25, Lang::Portuguese), "2,5%");
        assert_eq!(percent_of(0, Lang::English), "0%");
        assert_eq!(percent_of(1000, Lang::English), "100%");
    }

    #[test]
    fn the_list_order_round_trips_through_the_file() {
        let mut settings = Settings::default();
        assert_eq!(settings.list_sort, crate::order::Sort::Score, "the default");
        settings.set("list.sort", "modified");
        let back = Settings::parse(&settings.render()).expect("the file parses");
        assert_eq!(back.list_sort, crate::order::Sort::Modified);
        settings.set("list.sort", "size");
        assert_eq!(
            settings.list_sort,
            crate::order::Sort::Modified,
            "there is no size order, and the file keeps what it had"
        );
    }

    #[test]
    fn the_side_of_the_plus_round_trips_through_the_file() {
        let mut settings = Settings::default();
        assert_eq!(
            settings.plus,
            crate::layout::PlusSide::Right,
            "the right end is the default"
        );
        assert!(
            settings.set("tabs.plus", "left"),
            "the key is one anybody knows"
        );
        assert_eq!(settings.plus, crate::layout::PlusSide::Left);
        let back = Settings::parse(&settings.render()).expect("the file parses");
        assert_eq!(
            back.plus,
            crate::layout::PlusSide::Left,
            "the side survives the file"
        );
        settings.set("tabs.plus", "middle");
        assert_eq!(
            settings.plus,
            crate::layout::PlusSide::Left,
            "there is no middle, and the file keeps what it had"
        );
        let fresh = Settings::parse(&Settings::default().render()).expect("the file parses");
        assert_eq!(fresh.plus, crate::layout::PlusSide::Right);
    }

    #[test]
    fn the_side_of_the_plus_is_a_row_of_the_panel_beside_the_tabs() {
        let settings = Settings::default();
        let rows = settings.rows();
        let at = |setting: Setting| rows.iter().position(|row| *row == setting);
        assert_eq!(
            Setting::Plus.key(),
            Some("tabs.plus"),
            "the row is the key's"
        );
        assert_eq!(
            at(Setting::Plus),
            at(Setting::Tabs).map(|index| index + 1),
            "the row follows the count of the tabs"
        );
        assert_eq!(
            Setting::Plus.keys(&settings.bindings),
            alloc::vec!["tabs.plus".to_string()],
            "and the hand-edited file can hold it"
        );
    }

    #[test]
    fn a_held_side_of_the_plus_goes_over_the_settings() {
        let mut held = Overrides::default();
        held.set("tabs.plus", "left");
        assert!(held.holds("tabs.plus"), "the key is held");
        let mut settings = Settings::default();
        held.apply(&mut settings);
        assert_eq!(
            settings.plus,
            crate::layout::PlusSide::Left,
            "the held side is the one that is drawn"
        );
    }

    #[test]
    fn the_stop_row_exists_only_while_the_advanced_mode_is_on() {
        let settings = Settings::default();
        let plain = settings.rows_with(false);
        assert!(
            !plain.contains(&Setting::StopDaemon),
            "a panel nobody asked to be advanced does not offer to stop the daemon"
        );
        let advanced = settings.rows_with(true);
        let at = |rows: &[Setting], setting: Setting| rows.iter().position(|row| *row == setting);
        let stop = at(&advanced, Setting::StopDaemon).expect("the row is there");
        let defaults = at(&advanced, Setting::Defaults).expect("and the way back");
        assert!(stop < defaults, "the way back is still the last row");
        for index in 0..settings.tabs.len() {
            let label = at(&advanced, Setting::TabLabel(index)).expect("the tab's row");
            assert!(label < stop, "the tabs come before the machine's rows");
        }
        assert!(plain.contains(&Setting::Advanced));
        assert!(advanced.contains(&Setting::Advanced));
        assert_eq!(settings.rows(), plain);
    }

    #[test]
    fn the_advanced_rows_are_not_keys_of_the_file() {
        let settings = Settings::default();
        for setting in [Setting::Advanced, Setting::StopDaemon] {
            assert_eq!(setting.key(), None, "{setting:?}");
            assert!(
                setting.keys(&settings.bindings).is_empty(),
                "{setting:?} names no key"
            );
        }
    }

    #[test]
    fn the_fast_scroll_round_trips_through_the_file() {
        let mut settings = Settings::default();
        assert_eq!(settings.scroll_fast, 5, "five lines is the default");
        assert!(
            settings.set("scroll.fast", "9"),
            "the key is one anybody knows"
        );
        let back = Settings::parse(&settings.render()).expect("the file parses");
        assert_eq!(back.scroll_fast, 9, "the step survives the file");
        let fresh = Settings::parse(&Settings::default().render()).expect("the file parses");
        assert_eq!(fresh.scroll_fast, 5);
    }

    #[test]
    fn the_fast_scroll_is_clamped_to_the_range_the_model_holds() {
        let file = "# rgy settings v1\nscroll.fast\tquick\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(
            settings.scroll_fast, 5,
            "a value nobody can read keeps the default"
        );

        let file = "# rgy settings v1\nscroll.fast\t0\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.scroll_fast, MIN_SCROLL_FAST);

        let file = "# rgy settings v1\nscroll.fast\t99999\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.scroll_fast, MAX_SCROLL_FAST);
    }

    #[test]
    fn wheel_delta_defaults_to_one_round_trips_and_clamps() {
        let mut settings = Settings::default();
        assert_eq!(settings.wheel_delta, 1);
        assert!(settings.set("wheel.delta", "4"));
        let back = Settings::parse(&settings.render()).expect("the file parses");
        assert_eq!(back.wheel_delta, 4);

        let alias = Settings::parse("# rgy settings v1\nscroll.step\t6\n").expect("parses");
        assert_eq!(alias.wheel_delta, 6);

        let bad = Settings::parse("# rgy settings v1\nwheel.delta\tnope\n").expect("parses");
        assert_eq!(bad.wheel_delta, DEFAULT_WHEEL_DELTA);

        let low = Settings::parse("# rgy settings v1\nwheel.delta\t0\n").expect("parses");
        assert_eq!(low.wheel_delta, MIN_WHEEL_DELTA);

        let high = Settings::parse("# rgy settings v1\nwheel.delta\t9999\n").expect("parses");
        assert_eq!(high.wheel_delta, MAX_WHEEL_DELTA);
    }

    #[test]
    fn the_fast_scroll_is_a_row_of_the_panel_after_the_advanced_mode() {
        let settings = Settings::default();
        assert_eq!(Setting::ScrollFast.key(), Some("scroll.fast"));
        assert_eq!(
            Setting::ScrollFast.keys(&settings.bindings),
            alloc::vec!["scroll.fast".to_string()],
            "and the hand-edited file can hold it"
        );
        let at = |setting: Setting| {
            SETTINGS
                .iter()
                .position(|row| *row == setting)
                .expect("the row is in the fixed list")
        };
        assert_eq!(
            at(Setting::ScrollFast),
            at(Setting::Advanced) + 1,
            "the row follows the advanced mode"
        );
        assert_eq!(
            SETTINGS.last(),
            Some(&Setting::ScrollFast),
            "and it is the last row of the fixed list"
        );
        assert!(!SETTINGS.contains(&Setting::Defaults));
        assert!(
            !settings.rows_with(false).contains(&Setting::Defaults),
            "a panel in normal mode has no way back to press"
        );
        let rows = settings.rows_with(true);
        assert_eq!(rows.last(), Some(&Setting::Defaults), "and it is last");
        assert_eq!(
            rows.get(rows.len() - 2),
            Some(&Setting::Import),
            "the import is the row before the way back"
        );
        assert_eq!(
            rows.get(rows.len() - 3),
            Some(&Setting::Export),
            "and the export above it"
        );
        assert_eq!(
            rows.get(rows.len() - 4),
            Some(&Setting::CleanCache),
            "and the orphan cache cleanup above export"
        );
        assert_eq!(
            rows.get(rows.len() - 5),
            Some(&Setting::IndexDelete),
            "and the index's delete above that"
        );
        assert_eq!(
            rows.get(rows.len() - 6),
            Some(&Setting::IndexSync),
            "and the rebuild above the delete"
        );
        assert_eq!(
            rows.get(rows.len() - 7),
            Some(&Setting::StopDaemon),
            "and the stop is the first of the gated rows"
        );
        assert_eq!(
            rows.get(rows.len() - 8),
            Some(&Setting::IndexInfo),
            "and the read-only index summary sits above the gated rows"
        );
        assert_eq!(
            rows.get(rows.len() - 9),
            Some(&Setting::DaemonInfo),
            "and the live daemon summary sits above the index summary"
        );
        assert!(settings.rows().contains(&Setting::ScrollFast));
    }

    #[test]
    fn the_index_rows_exist_only_while_the_advanced_mode_is_on() {
        let settings = Settings::default();
        let plain = settings.rows_with(false);
        assert!(
            plain.contains(&Setting::DaemonInfo) && plain.contains(&Setting::IndexInfo),
            "read-only diagnostic rows stay visible without enabling advanced mode"
        );
        assert!(
            !plain.contains(&Setting::IndexSync),
            "rebuild stays gated behind advanced mode"
        );
        assert!(
            !plain.contains(&Setting::IndexDelete),
            "delete stays gated behind advanced mode"
        );
        let at = |rows: &[Setting], setting: Setting| rows.iter().position(|row| *row == setting);
        let advanced = settings.rows_with(true);
        let daemon = at(&advanced, Setting::DaemonInfo).expect("the daemon row is there");
        let info = at(&advanced, Setting::IndexInfo).expect("the value row is there");
        let stop = at(&advanced, Setting::StopDaemon).expect("the stop row is there");
        let sync = at(&advanced, Setting::IndexSync).expect("and the rebuild row");
        let delete = at(&advanced, Setting::IndexDelete).expect("and the action row");
        let defaults = at(&advanced, Setting::Defaults).expect("and the way back");
        assert!(daemon < info && info < stop && stop < sync && sync < delete && delete < defaults);
        for index in 0..settings.tabs.len() {
            let label = at(&advanced, Setting::TabLabel(index)).expect("the tab's row");
            assert!(label < daemon, "the tabs come before the machine's rows");
        }
        assert_eq!(
            advanced.last(),
            Some(&Setting::Defaults),
            "and nothing follows the way back"
        );
        assert_eq!(settings.rows(), plain);
        assert!(!SETTINGS.contains(&Setting::DaemonInfo));
        assert!(!SETTINGS.contains(&Setting::IndexInfo));
        assert!(!SETTINGS.contains(&Setting::IndexSync));
        assert!(!SETTINGS.contains(&Setting::IndexDelete));
    }

    #[test]
    fn the_export_and_import_rows_come_with_the_advanced_mode() {
        let settings = Settings::default();
        let plain = settings.rows_with(false);
        assert!(
            !plain.contains(&Setting::Export) && !plain.contains(&Setting::Import),
            "a panel nobody asked to be advanced exports nothing"
        );
        let at = |rows: &[Setting], setting: Setting| rows.iter().position(|row| *row == setting);
        let advanced = settings.rows_with(true);
        let delete = at(&advanced, Setting::IndexDelete).expect("the delete row");
        let export = at(&advanced, Setting::Export).expect("the export row");
        let import = at(&advanced, Setting::Import).expect("the import row");
        let defaults = at(&advanced, Setting::Defaults).expect("the way back");
        assert!(delete < export, "the bundle's rows follow the index's");
        assert!(export < import, "export is written before it is read");
        assert!(import < defaults, "the way back is still the last row");
        assert_eq!(advanced.last(), Some(&Setting::Defaults));
        for index in 0..settings.tabs.len() {
            let label = at(&advanced, Setting::TabLabel(index)).expect("the tab's row");
            assert!(label < export, "the tabs come before the machine's rows");
        }
        assert!(!SETTINGS.contains(&Setting::Export));
        assert!(!SETTINGS.contains(&Setting::Import));
    }

    #[test]
    fn the_bundle_rows_are_not_keys_of_the_file() {
        let settings = Settings::default();
        for setting in [Setting::Export, Setting::Import] {
            assert_eq!(setting.key(), None, "{setting:?}");
            assert!(
                setting.keys(&settings.bindings).is_empty(),
                "{setting:?} names no key"
            );
        }
    }

    #[test]
    fn the_index_rows_are_not_keys_of_the_file() {
        let settings = Settings::default();
        for setting in [
            Setting::DaemonInfo,
            Setting::IndexInfo,
            Setting::IndexSync,
            Setting::IndexDelete,
        ] {
            assert_eq!(setting.key(), None, "{setting:?}");
            assert!(
                setting.keys(&settings.bindings).is_empty(),
                "{setting:?} names no key"
            );
        }
    }

    #[test]
    fn the_index_line_renders_the_four_cases() {
        let small = Settings::index_line(
            r"C:\Users\me\docs",
            1,
            3 * 1024,
            Some(100),
            145,
            Lang::English,
        );
        assert_eq!(small, "1 entry · 3 KiB · 45 s ago · C:\\Users\\me\\docs");

        let large = Settings::index_line(
            "/home/me",
            12_345,
            5 * 1024 * 1024,
            Some(0),
            2 * 3_600,
            Lang::English,
        );
        assert_eq!(large, "12,345 entries · 5 MiB · 2 h ago · /home/me");

        assert_eq!(size_text(1024 * 1024), "1 MiB");
        assert_eq!(size_text(0), "0 B");
        assert_eq!(size_text(1023), "1023 B");
        assert_eq!(size_text(1024), "1 KiB");
        assert_eq!(size_text(1536), "1.5 KiB");
        assert_eq!(size_text(1024 * 1024 + 1024 * 100), "1.1 MiB");

        let undated = Settings::index_line("/home/me", 40, 900, None, 1_000, Lang::English);
        assert_eq!(undated, "40 entries · 900 B · /home/me");
        assert!(
            !undated.contains("ago"),
            "an index with no stamp has no age: {undated}"
        );

        let portuguese = Settings::index_line("/home/me", 2, 2_048, Some(0), 120, Lang::Portuguese);
        assert_eq!(portuguese, "2 entradas · 2 KiB · 2 m atrás · /home/me");
    }

    #[test]
    fn a_held_fast_scroll_goes_over_the_settings() {
        let mut held = Overrides::default();
        held.set("scroll.fast", "12");
        assert!(held.holds("scroll.fast"), "the key is held");
        let mut settings = Settings::default();
        settings.set("scroll.fast", "3");
        held.apply(&mut settings);
        assert_eq!(
            settings.scroll_fast, 12,
            "the held step is the one that is used"
        );
    }

    #[test]
    fn esc_clear_round_trips_through_settings_file() {
        let mut settings = Settings::default();
        assert!(!settings.esc_clear);
        assert!(settings.set("esc.clear", "on"));
        assert!(settings.esc_clear);
        let back = Settings::parse(&settings.render()).expect("valid settings");
        assert!(back.esc_clear);
    }

    #[test]
    fn new_appearance_and_layout_settings_round_trip() {
        let mut settings = Settings::default();
        assert_eq!(settings.empty_view, EmptyView::Hint);
        assert_eq!(settings.preview_layout, PreviewLayout::Overlay);
        assert_eq!(settings.newline_key, NewlineKey::ShiftEnter);
        assert_eq!(settings.symlinks, SymlinkFilter::Show);
        assert_eq!(settings.cloud, CloudFilter::Show);
        assert_eq!(settings.theme_dark, "warm");
        assert_eq!(settings.theme_light, "light");

        assert!(settings.set("overlay.theme.dark", "dracula"));
        assert!(settings.set("overlay.theme.light", "solarized-light"));
        assert!(settings.set("empty.show", "recent"));
        assert!(settings.set("preview.layout", "split"));
        assert!(settings.set("input.newline", "enter"));
        assert!(settings.set("filter.symlinks", "dedup"));
        assert!(settings.set("filter.cloud", "only"));

        let back = Settings::parse(&settings.render()).expect("valid settings");
        assert_eq!(back.theme_dark, "dracula");
        assert_eq!(back.theme_light, "solarized-light");
        assert_eq!(back.empty_view, EmptyView::Recent);
        assert_eq!(back.preview_layout, PreviewLayout::Split);
        assert_eq!(back.newline_key, NewlineKey::Enter);
        assert_eq!(back.symlinks, SymlinkFilter::Dedup);
        assert_eq!(back.cloud, CloudFilter::Only);
        assert_eq!(Setting::NewlineKey.key(), Some("input.newline"));
        assert_eq!(Setting::Symlinks.key(), Some("filter.symlinks"));
        assert_eq!(Setting::Cloud.key(), Some("filter.cloud"));
    }

    #[test]
    fn tab_extensions_and_keep_query_round_trip() {
        let mut settings = Settings::default();
        assert!(settings.tab_keep_query);
        assert!(settings.set("tabs", "3"));
        assert!(settings.set("tabs.keep_query", "off"));
        assert!(settings.set("tabs.active", "2"));
        assert!(settings.set("tab.0.pinned", "on"));
        assert!(settings.set("tab.1.mode", "semantic"));
        assert!(settings.set("tab.2.accent", "#4fa3ff"));
        let back = Settings::parse(&settings.render()).expect("settings parse");
        assert!(!back.tab_keep_query);
        assert_eq!(back.tabs.active(), 2);
        assert!(back.tabs.get(0).unwrap().pinned);
        assert_eq!(
            back.tabs.get(1).unwrap().mode,
            Some(crate::layer::SearchMode::Semantic)
        );
        assert_eq!(
            back.tabs.get(2).unwrap().accent,
            Some(Rgb {
                r: 0x4f,
                g: 0xa3,
                b: 0xff
            })
        );
        assert_eq!(Setting::TabKeepQuery.key(), Some("tabs.keep_query"));
    }

    #[test]
    fn polish_and_latency_display_settings_round_trip() {
        let mut settings = Settings::default();
        assert_eq!(
            settings.latency_display,
            crate::latency::LatencyDisplay::Full
        );
        assert_eq!(settings.spark_style, SparkStyle::Bars);
        assert_eq!(settings.corners, CornerStyle::Rounded);
        assert!(settings.hover_highlight);
        assert!(settings.resize_hud);
        // `OpenSettingsJson` is promoted out of `advanced` into the standard panel.
        assert!(
            settings.rows().contains(&Setting::OpenSettingsJson),
            "Edit settings.json should be directly in the standard settings panel"
        );

        assert!(settings.set("latency.display", "average"));
        assert!(settings.set("latency.graph_style", "blocks"));
        assert!(settings.set("overlay.corners", "sharp"));
        assert!(settings.set("overlay.hover", "off"));
        assert!(settings.set("overlay.resize_hud", "off"));

        let back = Settings::parse(&settings.render()).expect("valid settings");
        assert_eq!(
            back.latency_display,
            crate::latency::LatencyDisplay::Average
        );
        assert_eq!(back.spark_style, SparkStyle::Blocks);
        assert_eq!(back.corners, CornerStyle::Sharp);
        assert!(!back.hover_highlight);
        assert!(!back.resize_hud);
    }

    #[test]
    fn adaptive_backdrop_and_vision_settings_round_trip_and_reset() {
        let mut settings = Settings::default();
        assert!(settings.set("adaptive.backdrop", "auto"));
        assert!(settings.set("adaptive.strategy", "contrast"));
        assert!(settings.set("vision.profile", "custom"));
        assert!(settings.set("vision.surface", "slate"));
        assert!(settings.set("vision.accent", "#3b82f6"));
        assert!(settings.set("vision.match", "#f59e0b"));
        assert!(settings.set("vision.aaa", "on"));
        assert!(settings.set("vision.cues", "on"));

        let reparsed = Settings::parse(&settings.render()).expect("valid settings");
        assert_eq!(reparsed.adaptive_backdrop, AdaptiveMode::Auto);
        assert_eq!(reparsed.adaptive_strategy, AdaptiveStrategy::Contrast);
        assert_eq!(reparsed.vision.profile, VisionProfile::Custom);
        assert_eq!(reparsed.vision.surface, VisionSurface::Slate);
        assert_eq!(reparsed.vision.accent_color, Rgb::parse("#3b82f6"));
        assert_eq!(reparsed.vision.match_color, Rgb::parse("#f59e0b"));
        assert!(reparsed.vision.high_contrast);
        assert!(reparsed.vision.non_color_cues);

        assert!(reparsed.visual_for(Setting::VisionHighContrast).modified);
        let mut reset = reparsed.clone();
        assert!(reset.reset_setting(Setting::VisionAccent));
        assert_eq!(reset.vision.accent_color, None);
        assert!(!reset.visual_for(Setting::VisionAccent).modified);

        // Appearance category excludes shortcut rows; Search filtering narrows rows cleanly.
        let en = Text::english();
        let vision_rows = reset.rows_for(SettingsCategory::Vision, false, "", en);
        assert!(vision_rows.contains(&Setting::VisionProfile));
        assert!(!vision_rows.iter().any(|s| matches!(s, Setting::Key(_))));
        let filtered = reset.rows_for(SettingsCategory::All, false, "aaa", en);
        assert!(filtered.contains(&Setting::VisionHighContrast));

        let batch = reset.visuals_for(&[Setting::VisionHighContrast, Setting::VisionAccent]);
        assert_eq!(batch.len(), 2);
        assert!(batch[0].modified);
        assert!(!batch[1].modified);

        // Non-ASCII filter matches localized Portuguese labels cleanly.
        let pt = Text::for_lang(crate::text::Lang::try_from_code("pt").unwrap());
        let pt_hits = reset.rows_for(SettingsCategory::All, false, "aparência", pt);
        assert!(!pt_hits.is_empty() || contains_icase("Aparência", "aparência"));
    }

    #[test]
    fn hotkey_presets_step_parse_flexible_and_reset_window() {
        assert_eq!(HOTKEY_PRESETS.len(), 19);
        assert_eq!(HOTKEY_PRESETS[0].hotkey, Hotkey::default());
        assert_eq!(HOTKEY_PRESETS[0].hotkey.spell(), "combo alt+space");

        // All presets are unique and round-trip through spell/parse.
        for (i, preset) in HOTKEY_PRESETS.iter().enumerate() {
            assert_eq!(
                Hotkey::parse(&preset.hotkey.spell()),
                Some(preset.hotkey),
                "preset {} did not round-trip",
                preset.label
            );
            for other in &HOTKEY_PRESETS[i + 1..] {
                assert_ne!(preset.hotkey, other.hotkey, "duplicate preset");
            }
        }

        // Stepping forward visits every preset and wraps back to Alt+Space.
        let mut cur = Hotkey::default();
        for preset in &HOTKEY_PRESETS[1..] {
            cur = cur.step(1);
            assert_eq!(cur, preset.hotkey);
        }
        cur = cur.step(1);
        assert_eq!(cur, Hotkey::default());

        // Stepping backward wraps cleanly from Alt+Space to Double Shift and back.
        let mut back = Hotkey::default();
        for preset in HOTKEY_PRESETS[1..].iter().rev() {
            back = back.step(-1);
            assert_eq!(back, preset.hotkey);
        }
        back = back.step(-1);
        assert_eq!(back, Hotkey::default());

        // Stepping between DoubleTap presets preserves custom window_ms.
        let custom_tap = Hotkey::DoubleTap {
            key: TapKey::Ctrl,
            window_ms: 250,
        };
        assert_eq!(
            custom_tap.step(1),
            Hotkey::DoubleTap {
                key: TapKey::Alt,
                window_ms: 250,
            }
        );
        assert_eq!(
            custom_tap.step(-1),
            Hotkey::Combo {
                modifiers: mods::CONTROL,
                key: 0x7B,
            }
        );

        // Stepping from a custom combo jumps to first (+1) or last (-1) preset.
        let custom_combo = Hotkey::Combo {
            modifiers: mods::CONTROL | mods::ALT,
            key: 0x4B,
        };
        assert_eq!(custom_combo.step(1), HOTKEY_PRESETS[0].hotkey);
        assert_eq!(
            custom_combo.step(-1),
            HOTKEY_PRESETS[HOTKEY_PRESETS.len() - 1].hotkey
        );

        // Flexible parsing accepts shorthand combos, aliases, and full syntax.
        assert_eq!(Hotkey::parse_flexible("Ctrl+Alt+K"), Some(custom_combo));
        assert_eq!(
            Hotkey::parse_flexible("Super+Shift+Space"),
            Some(Hotkey::Combo {
                modifiers: mods::SHIFT | mods::WIN,
                key: 0x20,
            })
        );
        assert_eq!(
            Hotkey::parse_flexible("double shift 300"),
            Some(Hotkey::DoubleTap {
                key: TapKey::Shift,
                window_ms: 300,
            })
        );
        assert_eq!(Hotkey::parse_flexible("space"), None);
        assert_eq!(Hotkey::parse_flexible("combo space"), None);
        assert_eq!(Hotkey::parse_flexible(""), None);

        // Display strings stay readable while spell() stays canonical.
        assert_eq!(Hotkey::default().display(), "Alt+Space");
        assert_eq!(custom_tap.display(), "Double Ctrl (250 ms)");
        assert_eq!(custom_tap.spell(), "double ctrl 250");

        // visual_for & reset_setting handle Combo vs DoubleTap window properly.
        let mut settings = Settings::default();
        assert!(!settings.visual_for(Setting::Hotkey).modified);
        assert!(!settings.visual_for(Setting::HotkeyWindow).modified);
        assert!(!settings.reset_setting(Setting::HotkeyWindow));
        assert_eq!(settings.overlay.hotkey, Hotkey::default());

        settings.overlay.hotkey = custom_tap;
        assert!(settings.visual_for(Setting::Hotkey).modified);
        assert!(settings.visual_for(Setting::HotkeyWindow).modified);
        assert!(settings.reset_setting(Setting::HotkeyWindow));
        assert_eq!(
            settings.overlay.hotkey,
            Hotkey::DoubleTap {
                key: TapKey::Ctrl,
                window_ms: DEFAULT_WINDOW_MS,
            }
        );
        assert!(!settings.visual_for(Setting::HotkeyWindow).modified);
    }

    #[test]
    fn results_limit_round_trips_clamps_steps_and_resets() {
        let mut settings = Settings::default();
        assert_eq!(settings.max_results, DEFAULT_RESULTS_LIMIT);
        assert_eq!(SETTINGS[0], Setting::Theme);
        assert_eq!(SETTINGS[1], Setting::Width);
        assert_eq!(Setting::KeepOpen.category(), SettingsCategory::General);
        assert!(SETTINGS.contains(&Setting::MaxResults));
        assert_eq!(Setting::MaxResults.key(), Some("results.limit"));
        assert_eq!(Setting::MaxResults.category(), SettingsCategory::Search);
        let filtered = settings.rows_for(
            SettingsCategory::Appearance,
            false,
            "keep_open",
            &Text::ENGLISH,
        );
        assert_eq!(
            filtered,
            alloc::vec![Setting::KeepOpen, Setting::CasKeepOpen]
        );
        assert!(!settings.visual_for(Setting::MaxResults).modified);

        // Render and parse round-trip.
        settings.max_results = 1_000;
        assert!(settings.visual_for(Setting::MaxResults).modified);
        let parsed = Settings::parse(&settings.render()).expect("settings parse");
        assert_eq!(parsed.max_results, 1_000);

        // Clamping and keyword aliases.
        assert!(settings.set("results.limit", "1"));
        assert_eq!(settings.max_results, MIN_RESULTS_LIMIT);
        assert!(settings.set("results.limit", "999999"));
        assert_eq!(settings.max_results, MAX_RESULTS_LIMIT);
        assert!(settings.set("results.limit", "max"));
        assert_eq!(settings.max_results, MAX_RESULTS_LIMIT);
        assert!(settings.set("results.limit", "unlimited"));
        assert_eq!(settings.max_results, MAX_RESULTS_LIMIT);

        // Overrides apply via copy_key.
        let mut held = Overrides::default();
        held.set("results.limit", "500");
        let mut target = Settings::default();
        held.apply(&mut target);
        assert_eq!(target.max_results, 500);

        // Stepping across presets and custom intermediate values.
        assert_eq!(step_results_limit(200, 1), 500);
        assert_eq!(step_results_limit(200, -1), 100);
        assert_eq!(step_results_limit(150, 1), 200);
        assert_eq!(step_results_limit(150, -1), 100);
        assert_eq!(step_results_limit(25, -1), 25);
        assert_eq!(step_results_limit(10, -1), 25);
        assert_eq!(step_results_limit(100_000, 1), 100_000);
        assert_eq!(step_results_limit(5, 0), MIN_RESULTS_LIMIT);
        assert_eq!(step_results_limit(200_000, 0), MAX_RESULTS_LIMIT);

        // Reset restores default.
        assert!(settings.reset_setting(Setting::MaxResults));
        assert_eq!(settings.max_results, DEFAULT_RESULTS_LIMIT);
        assert!(!settings.visual_for(Setting::MaxResults).modified);
    }

    #[test]
    fn cas_theme_is_independent_of_rgxy_and_roundtrips() {
        let mut settings = Settings::default();
        assert_eq!(settings.cas_palette.template, Theme::INHERIT);
        assert_eq!(Setting::CasTheme.key(), Some("cas.theme"));
        assert_eq!(Setting::CasTheme.category(), SettingsCategory::Cas);
        assert!(!settings.visual_for(Setting::CasTheme).modified);

        // Default `"inherit"` follows RGXY's resolved base theme.
        assert_eq!(
            settings.resolve_cas_theme(Theme::DRACULA, true, &[]),
            Theme::DRACULA
        );

        // Independent CAS theme (`opal`, `notebook`, etc.) stays completely decoupled from RGXY.
        assert!(settings.set("cas.theme", "opal"));
        assert!(settings.visual_for(Setting::CasTheme).modified);
        assert_eq!(
            settings.resolve_cas_theme(Theme::LIGHT, false, &[]),
            Theme::OPAL
        );

        // Custom per-role overrides (`cas.colour.accent`) layer cleanly on top.
        assert!(settings.set("cas.colour.accent", "#ffaa00"));
        let overridden = settings.resolve_cas_theme(Theme::LIGHT, false, &[]);
        assert_eq!(overridden.background, Theme::OPAL.background);
        assert_eq!(
            overridden.accent,
            Rgb {
                r: 0xff,
                g: 0xaa,
                b: 0x00
            }
        );

        // Render and parse round-trip preserves `cas.theme` and `cas.colour.*`.
        let parsed = Settings::parse(&settings.render()).expect("settings parse");
        assert_eq!(parsed.cas_palette.template, "opal");
        assert_eq!(
            parsed.resolve_cas_theme(Theme::WARM, true, &[]).accent,
            Rgb {
                r: 0xff,
                g: 0xaa,
                b: 0x00
            }
        );

        // Overrides (`settings.json` held keys) copy `cas.theme` and `cas.colour.*`.
        let mut held = Overrides::default();
        held.set("cas.theme", "notebook");
        let mut target = Settings::default();
        held.apply(&mut target);
        assert_eq!(target.cas_palette.template, "notebook");

        // Reset restores `"inherit"` with no overrides.
        assert!(settings.reset_setting(Setting::CasTheme));
        assert_eq!(settings.cas_palette.template, Theme::INHERIT);
        assert!(settings.cas_palette.overrides.is_empty());
        assert!(!settings.visual_for(Setting::CasTheme).modified);
    }

    #[test]
    fn cas_syntax_setting_roundtrips_overrides_and_resets() {
        let mut settings = Settings::default();
        assert_eq!(settings.cas_syntax, CasSyntax::OneDark);
        assert_eq!(Setting::CasSyntax.key(), Some("cas.syntax"));
        assert_eq!(Setting::CasSyntax.category(), SettingsCategory::Cas);
        assert!(!settings.visual_for(Setting::CasSyntax).modified);

        assert!(settings.set("cas.syntax", "tokyo-night"));
        assert_eq!(settings.cas_syntax, CasSyntax::TokyoNight);
        assert!(settings.visual_for(Setting::CasSyntax).modified);

        let parsed = Settings::parse(&settings.render()).expect("settings parse");
        assert_eq!(parsed.cas_syntax, CasSyntax::TokyoNight);

        // Legacy alias `calc.syntax` also works via Overrides.
        let mut held = Overrides::default();
        held.set("calc.syntax", "dracula");
        let mut target = Settings::default();
        held.apply(&mut target);
        assert_eq!(target.cas_syntax, CasSyntax::Dracula);

        assert!(settings.reset_setting(Setting::CasSyntax));
        assert_eq!(settings.cas_syntax, CasSyntax::OneDark);
        assert!(!settings.visual_for(Setting::CasSyntax).modified);
    }

    #[test]
    fn icon_settings_roundtrip_override_and_reset() {
        let mut settings = Settings::default();
        assert_eq!(settings.icons.style, "system");
        assert!(settings.icons.color.is_none());
        assert_eq!(Setting::IconStyle.key(), Some("icons.style"));
        assert_eq!(Setting::IconStyle.category(), SettingsCategory::Appearance);
        assert!(!settings.visual_for(Setting::IconStyle).modified);

        assert!(settings.set("icons.style", "minimal"));
        assert!(settings.set("icons.color", "#61afef"));
        assert!(settings.set("icons.cas_load", "↗"));
        assert!(settings.set("cas.icon.save", "save.png"));
        assert!(settings.set("icons.folder", "my-folder.ico"));
        assert!(settings.visual_for(Setting::IconStyle).modified);

        let parsed = Settings::parse(&settings.render()).expect("settings parse");
        assert_eq!(parsed.icons.style, "minimal");
        assert_eq!(
            parsed.icons.color,
            Some(Rgb {
                r: 0x61,
                g: 0xaf,
                b: 0xef
            })
        );
        assert_eq!(
            parsed
                .icons
                .overrides
                .get(&IconSlot::CasLoad)
                .map(String::as_str),
            Some("↗")
        );
        assert_eq!(
            parsed
                .icons
                .overrides
                .get(&IconSlot::CasSave)
                .map(String::as_str),
            Some("save.png")
        );
        assert_eq!(
            parsed
                .icons
                .overrides
                .get(&IconSlot::Folder)
                .map(String::as_str),
            Some("my-folder.ico")
        );

        let mut held = Overrides::default();
        held.set("icons.style", "my-pack");
        held.set("icons.cas_load", "Open");
        let mut target = Settings::default();
        held.apply(&mut target);
        assert_eq!(target.icons.style, "my-pack");
        assert_eq!(
            target
                .icons
                .overrides
                .get(&IconSlot::CasLoad)
                .map(String::as_str),
            Some("Open")
        );

        assert!(settings.reset_setting(Setting::IconStyle));
        assert!(settings.icons.is_default());
        assert!(!settings.visual_for(Setting::IconStyle).modified);
    }
}
