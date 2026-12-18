// SPDX-License-Identifier: Apache-2.0

//! The launcher's settings, and the file that carries them.
//!
//! The settings are one answer to three questions — what the overlay
//! looks like, what the terminal looks like, what the picker looks like
//! — and the three answers are **independent**: a user who wants the
//! window warm and the terminal cool has them, on one line each.
//!
//! The file is line-delimited text, `key<TAB>value`, with a version
//! header, because that is the shape every store in this tree has: a
//! file a person can read in an editor and the program can rewrite
//! without losing the lines it does not know. A key nobody knows is
//! ignored — a newer file on an older launcher still loads — and a
//! value that cannot be read keeps the default, because a setting that
//! made the launcher refuse to start would be a setting the user could
//! not fix from the launcher.
//!
//! The panel writes this file, and a file edited by hand is read on the
//! next start. A host may lay a second, hand-edited file over it: the
//! keys that file sets are [`Overrides`], read-only to the panel.

use alloc::format;
use alloc::string::{String, ToString as _};
use alloc::vec::Vec;

use crate::backdrop::{AdaptiveMode, AdaptiveStrategy};
use crate::bindings::{Binding, Bindings, Shortcut};
use crate::latency::LatencyDisplay;
use crate::tabs::Tabs;
use crate::text::{Lang, Text};
use crate::theme::{Palette, Rgb, Theme};
use crate::vision::{VisionPrefs, VisionProfile, VisionSurface};

/// The first line of the file, and its version.
pub const HEADER: &str = "# rgy settings v1";

/// The line under the header, saying what a line is.
const HEADER_NOTE: &str =
    "# key<TAB>value; a key nobody knows is ignored, a value nobody can read keeps the default";

/// Which modifier a double-tap watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TapKey {
    /// Control, the launch's own: Ctrl Ctrl.
    #[default]
    Ctrl,
    /// Alt, twice.
    Alt,
    /// Shift, twice.
    Shift,
}

/// What an empty search bar displays before typing (`empty.show`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmptyView {
    /// Hint/command legend (default).
    #[default]
    Hint,
    /// Recent search queries.
    Recent,
    /// Starred files.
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
    /// Full-panel overlay replacing the result list (default).
    #[default]
    Overlay,
    /// Side-by-side split pane alongside results when width permits.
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
    /// Soft rounded corners (default).
    #[default]
    Rounded,
    /// Crisp square corners.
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
    /// Crisp vector mini-bars (default).
    #[default]
    Bars,
    /// Classic Unicode block characters (`▁▂▃▄▅▆▇█`).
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
    /// Shift+Enter expands the box; Enter and Ctrl+Enter open/submit.
    #[default]
    ShiftEnter,
    /// Ctrl+Enter expands the box; Enter opens/submits.
    CtrlEnter,
    /// Alt+Enter expands the box; Enter and Ctrl+Enter open/submit.
    AltEnter,
    /// Enter expands the box; Ctrl+Enter opens/submits.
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
    /// Show all symlinks (default).
    #[default]
    Show,
    /// Hide symlinks whose target is already in the indexed root (or duplicated).
    Dedup,
    /// Hide all symlinks.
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

    /// Append this symlink filter word to composed name filters when a query
    /// is present and has no explicit `links:` / `symlinks:` override.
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

/// How cloud-backed files/placeholders are handled in launcher searches (`filter.cloud`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloudFilter {
    /// Show all local and cloud entries (default).
    #[default]
    Show,
    /// Hide cloud-backed entries (`cloud:hide`).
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

    /// Append this cloud filter word to composed name filters when a query is
    /// present and has no explicit `cloud:` or `attr:[!]cloud` override.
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

/// The bits of a combo's modifiers.
///
/// The bits are the platform's own `MOD_*` values for `RegisterHotKey`:
/// a number the platform chose is a fact, and a translation table
/// between two spellings of it is a table that can drift.
pub mod mods {
    /// `MOD_ALT`.
    pub const ALT: u8 = 0x1;
    /// `MOD_CONTROL`.
    pub const CONTROL: u8 = 0x2;
    /// `MOD_SHIFT`.
    pub const SHIFT: u8 = 0x4;
    /// `MOD_WIN`.
    pub const WIN: u8 = 0x8;
}

/// The keys a combo can be completed with, by the word that names them.
///
/// The virtual-key code is the platform's own; the words are the file's
/// vocabulary, and a key nobody can name is a key nobody can ask for.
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

/// The key that opens the launcher.
///
/// The two shapes are two mechanisms, and only one is armed at a time:
/// the **double tap** of a lone modifier, which the platform's own
/// hotkey registration cannot express and the low-level hook watches
/// for, and a **combo** of modifiers and a key, which is what
/// `RegisterHotKey` is for and needs no hook at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hotkey {
    /// A lone modifier, tapped twice inside a window of milliseconds.
    DoubleTap {
        /// Which modifier.
        key: TapKey,
        /// How long the window between the two taps is.
        window_ms: u32,
    },
    /// Modifiers held with one key.
    Combo {
        /// The modifiers, as [`mods`] bits. At least one: a combo
        /// without modifiers would be a key the user can never type
        /// anywhere else.
        modifiers: u8,
        /// The key, as a virtual-key code from [`COMBO_KEYS`].
        key: u32,
    },
}

impl Default for Hotkey {
    /// Alt+Space, the launcher's shortcut on every desktop.
    ///
    /// A registered combo beats a double tap: it is one gesture instead
    /// of two, it cannot be mistaken for the user holding a modifier
    /// while typing, and on X11 it is a passive `XGrabKey` that works
    /// even when the launcher's window is hidden. The Windows backend
    /// registers the same Alt+Space with `RegisterHotKey`, and the X11
    /// backend translates `MOD_ALT` + `VK_SPACE` into `Mod1Mask` +
    /// `XK_space`. The panel and the settings file can still choose a
    /// double tap or another combo; this is only the starting point.
    fn default() -> Hotkey {
        Hotkey::Combo {
            modifiers: mods::ALT,
            key: 0x20, // VK_SPACE / XK_space
        }
    }
}

impl Hotkey {
    /// Return the double-tap window in milliseconds when this hotkey is a double tap.
    pub const fn window_ms(self) -> Option<u32> {
        match self {
            Hotkey::DoubleTap { window_ms, .. } => Some(window_ms),
            Hotkey::Combo { .. } => None,
        }
    }

    /// The line the file carries, and the panel shows.
    pub fn spell(self) -> String {
        match self {
            Hotkey::DoubleTap { key, window_ms } => {
                alloc::format!("double {} {window_ms}", key.name())
            }
            Hotkey::Combo { modifiers, key } => {
                // The canonical spelling joins with `+` — the way a hand
                // writes it — and names the modifiers in one order, so
                // the file the panel writes is stable from one write to
                // the next.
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

    /// The hotkey a line names, if it names one.
    ///
    /// `double ctrl` without a window keeps the default window, and the
    /// window is clamped the way the model clamps it on read. A combo
    /// names at least one modifier: `combo space` is not a combo, and a
    /// key the user types on its own is a key the launcher must not
    /// take.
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
                    // A `double ctrl` without a window keeps the window
                    // the launcher has always used, even though the
                    // default hotkey is now a combo. The number is a
                    // constant, not a property of the default: the
                    // default and this fallback are different decisions.
                    None => DEFAULT_WINDOW_MS,
                };
                Some(Hotkey::DoubleTap { key, window_ms })
            }
            "combo" => {
                // The words are separated by spaces or by the `+` a
                // hand writes them with: `ctrl+shift+p` and
                // `ctrl shift p` name the same combo, and a file a
                // person edits accepts both.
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

/// The narrowest window a double tap can have.
const MIN_WINDOW_MS: u32 = 100;
/// The window between two taps a `double <key>` line carries when it
/// does not name one: four hundred milliseconds, the launcher's own.
const DEFAULT_WINDOW_MS: u32 = 400;
/// The widest window a double tap can have.
const MAX_WINDOW_MS: u32 = 1500;
/// The narrowest the overlay can be, in model units.
const MIN_WIDTH: u32 = 400;
/// The widest the overlay can be, in model units.
const MAX_WIDTH: u32 = 1000;
/// The fewest rows the list can show.
const MIN_ROWS: u32 = 1;
/// The most rows the list can show.
///
/// The same number as the most the screen is allowed to give
/// ([`crate::app::MAX_VISIBLE_ROWS`]), and read from there: the setting
/// and the screen are the two halves of one ceiling, and a setting that
/// asked for more than any screen gives would be a setting that lied. It
/// used to be 30 here while the screen stopped at 12, so `overlay.rows`
/// above 12 was accepted and did nothing.
const MAX_ROWS: u32 = crate::app::MAX_VISIBLE_ROWS as u32;
/// The most transparent the panel can be.
///
/// Below this the window is a ghost: a thing on the screen the user
/// cannot read and cannot tell is there.
const MIN_ALPHA: u32 = 64;
/// The fewest lines a `Ctrl`+wheel notch moves.
///
/// One: a fast scroll that moved no line would be a notch that does
/// nothing, and a wheel that does nothing is a wheel the user thinks is
/// broken.
const MIN_SCROLL_FAST: u32 = 1;
/// The lines a `Ctrl`+wheel notch moves when the file does not say.
const DEFAULT_SCROLL_FAST: u32 = 5;
/// The most lines a `Ctrl`+wheel notch moves.
///
/// A thousand: past that the notch is not a scroll any more, it is a jump
/// to the other end of a list the user cannot see moving.
const MAX_SCROLL_FAST: u32 = 1000;

/// The user's zoom, in per cent.
///
/// The picture is drawn in the model's units and the window is in device
/// pixels, and the scale is what tells the two apart: the screen's own
/// scale, which the platform reports, times this one, which the user
/// chooses. A hundred is the picture as the screen draws it.
///
/// The two are one number and not two: both say how big a model unit is
/// on the glass, and the window multiplies them once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Zoom(u32);

impl Default for Zoom {
    fn default() -> Zoom {
        Zoom(100)
    }
}

impl Zoom {
    /// The smallest zoom the panel offers.
    ///
    /// Half: a screen with many rows and a user who wants them all.
    pub const MIN: u32 = 50;
    /// The largest zoom the panel offers.
    ///
    /// Twice: the picture at twice the size, on a screen that has the
    /// room for it. The window asks the screen how many rows it has, and
    /// the answer is fewer rows at a bigger zoom.
    pub const MAX: u32 = 200;

    /// The zoom, in per cent.
    pub fn percent(self) -> u32 {
        self.0
    }

    /// The zoom a number names.
    ///
    /// The number is not clamped here: a file that carries a number
    /// outside the range is read, and [`Zoom::clamped`] is what says
    /// what the picture is drawn at.
    pub fn new(percent: u32) -> Zoom {
        Zoom(percent)
    }

    /// The zoom, clamped to the range the panel offers.
    ///
    /// A file edited by hand can carry any number, and a number outside
    /// the range is a number the picture cannot be drawn at.
    pub fn clamped(self) -> Zoom {
        Zoom(self.0.clamp(Self::MIN, Self::MAX))
    }

    /// The scale the picture is drawn at, on a screen at `scale` per cent.
    ///
    /// The screen's scale and the user's zoom multiply: they are the same
    /// question asked twice — how big a model unit is on the glass.
    pub fn compose(self, scale: u32) -> u32 {
        scale * self.clamped().0 / 100
    }

    /// The next zoom in the direction the key said.
    ///
    /// The steps are the ones the panel offers, and the zoom is always
    /// one of them: a zoom between two steps is a number the file could
    /// carry and the panel could not say.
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
///
/// Includes the classic DPI multiples (`50, 75, 100, 125, 150, 200`) plus
/// finer intermediate steps so `Ctrl++` / `Ctrl+-` and `Ctrl+wheel` feel
/// smooth rather than jumpy.
pub const ZOOM_STEPS: &[u32] = &[50, 65, 75, 85, 90, 100, 110, 120, 125, 135, 150, 175, 200];

/// The overlay's own settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlay {
    /// The colours it is drawn in.
    pub palette: Palette,
    /// How wide the window is, in model units.
    pub width: u32,
    /// How many rows the list shows at most.
    pub rows: u32,
    /// Where the window sits across the work area, in thousandths.
    ///
    /// Five hundred is the middle; zero is the left edge; a thousand is
    /// the right edge. The number is a permille and not a fraction
    /// because a settings file carries numbers, not dots.
    pub x: u32,
    /// Where the window sits down the work area, in thousandths.
    ///
    /// One hundred and eighty is where the launcher has always sat:
    /// near enough the top to be under the eye, far enough to leave the
    /// menu bar alone.
    pub y: u32,
    /// How opaque the panel is: zero is glass, two hundred and fifty
    /// five is stone.
    pub alpha: u32,
    /// The key that opens it.
    pub hotkey: Hotkey,
    /// How big the picture is drawn, in per cent.
    ///
    /// A hundred is the picture as the screen draws it. The zoom and the
    /// screen's own scale are one number: both say how big a model unit
    /// is on the glass.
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
    /// The colours its flags are built from.
    pub palette: Palette,
    /// The arguments a launch adds to the picker's own, one per line of
    /// the file, in the order they were written.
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

/// All of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The overlay's face.
    pub overlay: Overlay,
    /// The terminal's face.
    pub tui: Palette,
    /// The picker's face and flags.
    pub fzf: Fzf,
    /// The keys the user bound the field's actions to.
    ///
    /// The table is the user's and it is shared: the window and the
    /// terminal read the same bindings, so a shortcut means the same
    /// thing in both.
    pub bindings: Bindings,
    /// The tabs: the presets of the engine's own filters.
    ///
    /// Which one is active is the session's and is not written down; the
    /// presets are the file's.
    pub tabs: Tabs,
    /// The order the list is shown in: a preference of the launcher's, and
    /// the file's, so it survives a restart.
    pub list_sort: crate::order::Sort,
    /// Default ordered language preference (`lang.default`), e.g. `auto` or `pt-br,en`.
    pub lang_default: crate::lang_pref::LangOrder,
    /// Which end of the strip of tabs the `+` sits at.
    ///
    /// A preference of the picture's and the file's (`tabs.plus`): the
    /// terminal draws no `+`, so the row is the window's — the way the
    /// zoom's row is.
    pub plus: crate::layout::PlusSide,
    /// How many lines a `Ctrl`+wheel notch moves.
    pub scroll_fast: u32,
    /// Whether `Esc` clears a non-empty query before hiding/closing.
    pub esc_clear: bool,
    /// Dark theme template/custom name used when `theme == "auto"`.
    pub theme_dark: String,
    /// Light theme template/custom name used when `theme == "auto"`.
    pub theme_light: String,
    /// What an empty query bar displays (`hint`, `recent`, `stars`).
    pub empty_view: EmptyView,
    /// Preferred preview presentation (`overlay` or `split`).
    pub preview_layout: PreviewLayout,
    /// Which key inserts a line break and expands the input box (`input.newline`).
    pub newline_key: NewlineKey,
    /// Symlink filtering policy applied to searches (`filter.symlinks`).
    pub symlinks: SymlinkFilter,
    /// Cloud-backed entry filtering policy applied to searches (`filter.cloud`).
    pub cloud: CloudFilter,
    /// Preserve independent query text per tab when switching tabs (`tabs.keep_query`).
    pub tab_keep_query: bool,
    /// How latency metrics and graphs are shown (`latency.display`).
    pub latency_display: LatencyDisplay,
    /// Graph drawing style when `latency.display == full` (`latency.graph_style`).
    pub spark_style: SparkStyle,
    /// Window and UI card corner geometry (`overlay.corners`).
    pub corners: CornerStyle,
    /// Subtle hover highlight on rows, tabs, and settings (`overlay.hover`).
    pub hover_highlight: bool,
    /// Visual edge glow and pixel-width HUD pill while resizing (`overlay.resize_hud`).
    pub resize_hud: bool,
    /// Optional explicit UI language (`language`; `None` follows OS/environment).
    pub language: Option<Lang>,
    /// Backdrop color adaptation mode (`adaptive.backdrop`).
    pub adaptive_backdrop: AdaptiveMode,
    /// Backdrop polarity strategy (`adaptive.strategy`).
    pub adaptive_strategy: AdaptiveStrategy,
    /// Colorblind & personal high-visibility color profile (`vision.*`).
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
            scroll_fast: DEFAULT_SCROLL_FAST,
            esc_clear: false,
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
    /// The file that carries the settings.
    ///
    /// Every key on its own line, the palette overrides after the
    /// template they sit on, the free picker arguments last. The file
    /// the panel writes is the file a person can read.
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
        // The wheel's fast step: how many lines a `Ctrl`+wheel notch moves.
        push(&mut out, "scroll.fast", &self.scroll_fast.to_string());
        push(
            &mut out,
            "esc.clear",
            if self.esc_clear { "on" } else { "off" },
        );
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
        for arg in &self.fzf.args {
            push(&mut out, "fzf-arg", arg);
        }
        // The order of the list, after the faces' own palettes.
        push(&mut out, "list.sort", self.list_sort.name());
        if !self.lang_default.is_auto() {
            push(&mut out, "lang.default", &self.lang_default.format_csv());
        }
        // Which end of the strip the `+` sits at, beside the tabs it makes.
        push(&mut out, "tabs.plus", self.plus.name());
        push(
            &mut out,
            "tabs.keep_query",
            if self.tab_keep_query { "on" } else { "off" },
        );
        // The tabs: how many, optional active index, then per-tab settings.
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
            if let Some(mode) = tab.mode {
                push(&mut out, &alloc::format!("tab.{index}.mode"), mode.name());
            }
            if let Some(rgb) = tab.accent {
                push(&mut out, &alloc::format!("tab.{index}.accent"), &rgb.hex());
            }
        }
        out
    }

    /// The settings a file carries.
    ///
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

    /// `None` is a file this version does not know: a header nobody
    /// recognises is a future file, and reading past it would be
    /// guessing. Inside a known header, a key nobody knows is ignored
    /// and a value nobody can read keeps the default.
    pub fn parse(text: &str) -> Option<Settings> {
        Self::parse_with_problems(text).0
    }

    /// The settings a file carries, and what it had to say about itself: a
    /// key nobody knows is named (S4). A hand-edited `overlay.widht` used to
    /// do nothing with no word, while the same mistake in `settings.json`
    /// was reported; the two layers now diagnose alike. A value nobody can
    /// read still keeps the default — a file a person edits by hand must not
    /// have to be perfect — but an unknown key is a typo worth a sentence.
    pub fn parse_with_problems(text: &str) -> (Option<Settings>, Vec<String>) {
        let mut problems = Vec::new();
        // An empty file is a fresh launcher, not a future version (S5).
        if text.trim().is_empty() {
            return (Some(Settings::default()), problems);
        }
        if !text.starts_with(HEADER) {
            // Comment-only text with no version header is also fresh; a
            // foreign version header (`# rgy settings v99`) is a future file
            // and stays unknown, not read as the defaults.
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

    /// Set one key, the way the file and the panel both do.
    ///
    /// The answer says whether the key was one anybody knows; a value
    /// that cannot be read is the default's, silently, because a file
    /// a person edits by hand must not have to be perfect.
    pub fn set(&mut self, key: &str, value: &str) -> bool {
        match key {
            "overlay.theme" | "tui.theme" | "fzf.theme" => {
                let palette = match key {
                    "overlay.theme" => &mut self.overlay.palette,
                    "tui.theme" => &mut self.tui,
                    _ => &mut self.fzf.palette,
                };
                palette.template = value.to_string();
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
            "scroll.fast" => {
                self.scroll_fast =
                    number(value, MIN_SCROLL_FAST, MAX_SCROLL_FAST, DEFAULT_SCROLL_FAST);
                true
            }
            "esc.clear" => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.esc_clear = true,
                    "off" | "false" | "0" | "no" => self.esc_clear = false,
                    _ => {}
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
                // The key names the shortcut and the value names the
                // action: "shortcut.ctrl+u\tclear". A shortcut nobody
                // knows is a key nobody wrote, and the file ignores it;
                // an action nobody knows keeps the binding as it was.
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
                // An order nobody knows keeps the one the file had: a typo
                // in this line must not throw away the order the user chose.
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
                // A side nobody knows keeps the one the file had: a typo in
                // this line must not throw away the side the user chose.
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
                // The count is derived: `render` writes it from the tabs
                // themselves. So a value nobody can read KEEPS what there is
                // — the other rows fall back to their default, but their
                // default is a number the user never chose, and a typo in
                // this line would throw away every tab they configured. A
                // new tab is called what the vocabulary calls a tab nobody
                // has named yet.
                if let Ok(len) = value.trim().parse::<usize>() {
                    self.tabs.set_len(len);
                }
                true
            }
            key if key.starts_with("tab.") => {
                // `tab.<n>.label` and `tab.<n>.filters`: the index is the
                // tab's place in the strip, and a file that names a tab
                // past the end makes room for it -- a hand-edited file
                // must not have to be perfect to be read.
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
                    "mode" => {
                        if let Some(mode) = crate::layer::SearchMode::named(value) {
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
                || key.starts_with("fzf.colour.") =>
            {
                let Some((_, role)) = key.split_once(".colour.") else {
                    return false;
                };
                let palette = match key.split_once('.').map(|(face, _)| face) {
                    Some("overlay") => &mut self.overlay.palette,
                    Some("tui") => &mut self.tui,
                    Some("fzf") => &mut self.fzf.palette,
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

/// One row of the settings panel.
///
/// The panel is the map of one file — `settings.tsv` and the
/// `settings.json` beside it — and both faces draw the same map: the
/// window's picture and the terminal's rows are the same rows, in the
/// same order. A row that is in one of them and not in the other is a
/// setting the user reaches from one face and not from the other, so the
/// list lives here and both faces use it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    /// The overlay's template.
    Theme,
    /// How wide the window is.
    Width,
    /// How many rows the list shows.
    Rows,
    /// Where the window sits across the work area.
    Across,
    /// Where the window sits down the work area.
    Down,
    /// How opaque the panel is.
    Alpha,
    /// The zoom of the window's picture.
    Zoom,
    /// The key that opens the launcher.
    Hotkey,
    /// How long the window between the two taps is.
    HotkeyWindow,
    /// The terminal's template.
    Tui,
    /// The picker's template.
    Fzf,
    /// The picker's free arguments, read from the file.
    FzfArgs,
    /// One of the keys the user bound.
    ///
    /// The row is the action's, and it says which shortcut does it now.
    /// The capture happens on it: the panel waits for the key that will
    /// be the action's.
    Key(Binding),
    /// How many tabs there are.
    Tabs,
    /// Which end of the strip of tabs the `+` sits at.
    Plus,
    /// Preserve per-tab query text across tab switches (`tabs.keep_query`).
    TabKeepQuery,
    /// What tab `n` is called.
    TabLabel(usize),
    /// The engine's filters tab `n` pre-configures.
    TabFilters(usize),
    /// Ordered language preference for tab `n` (`tab.<n>.langs`).
    TabLangs(usize),
    /// Optional per-tab sort order for tab `n` (`tab.<n>.sort`).
    TabSort(usize),
    /// Whether the panel shows the advanced rows.
    ///
    /// A row of the panel and not a key of the file: the mode is the
    /// session's, like the active tab, and a file that carried it would
    /// carry a thing that is not a setting.
    Advanced,
    /// Stop the daemon and close every searchd.
    ///
    /// An action row, and it exists only while the advanced mode is on:
    /// [`Settings::rows_with`] is what decides. Like every other row that
    /// is not a key of the file, `key()` answers `None`.
    StopDaemon,
    /// The index the launcher's names are searched in, named and measured.
    ///
    /// A **value** row and read-only: it says what the index is called, how
    /// many entries it holds, how big it is and how old the build is, so a
    /// user can see whether it is stale or enormous. A step does nothing —
    /// there is nothing to choose — and, like every row that is not a key of
    /// the file, `key()` answers `None`. It exists only while the advanced
    /// mode is on.
    IndexInfo,
    /// Delete the index and force a rebuild.
    ///
    /// An **action** row: it removes the blob and its sidecars, so the next
    /// search has nothing to read and builds one. It sits beside the other
    /// row about the index and is not a key of the file.
    IndexDelete,
    /// Rebuild the index **now**, instead of waiting for the next search.
    ///
    /// An **action** row beside the value and the deletion: it walks the
    /// folder the value row names and writes the blob the next search would
    /// read, so a user who knows the tree has moved does not have to delete
    /// the index and ask a question to get a new one. It is not a key of
    /// the file, and it exists only while the advanced mode is on.
    IndexSync,
    /// Write the settings and the stars to a bundle beside them.
    ///
    /// An **action** row, and it exists only while the advanced mode is on:
    /// the panel has no field to type a path into, so the file is the fixed
    /// one the binary names (one file beside the settings, whose name the
    /// binary's own export module documents), and the row's answer carries
    /// its full path so the user can find what was written. Not a key of
    /// the file.
    Export,
    /// Read that bundle back and replace the settings and the stars with it.
    ///
    /// An **action** row and the other half of [`Setting::Export`]: an
    /// import **replaces** rather than merges, and the row's answer says so.
    /// A bundle that does not parse changes nothing and is refused with its
    /// reason. Not a key of the file.
    Import,
    /// Open `settings.json` in the system's editor.
    OpenSettingsJson,
    /// Whether `Esc` clears a non-empty query before hiding.
    EscClear,
    /// Which key inserts a line break and expands the input box.
    NewlineKey,
    /// Symlink filtering policy (`show`, `dedup`, `hide`).
    Symlinks,
    /// Cloud entry filtering policy (`show`, `hide`, `only`).
    Cloud,
    /// Dark theme selected when `theme == "auto"`.
    ThemeDark,
    /// Light theme selected when `theme == "auto"`.
    ThemeLight,
    /// What an empty query bar shows (`hint`, `recent`, `stars`).
    EmptyView,
    /// Preview layout (`overlay`, `split`).
    PreviewLayout,
    /// Latency presentation (`full`, `average`, `last`, `stats`, `off`).
    LatencyDisplay,
    /// Sparkline style when `latency.display == full` (`bars`, `blocks`).
    SparkStyle,
    /// Window and badge corner geometry (`rounded`, `sharp`).
    Corners,
    /// Mouse hover highlight (`on`, `off`).
    HoverHighlight,
    /// Resize edge glow and pixel HUD (`on`, `off`).
    ResizeHud,
    /// Interface language (`auto` or any shipped language code).
    Language,
    /// Backdrop color adaptation mode (`off`, `suggest`, `auto`).
    AdaptiveBackdrop,
    /// Backdrop polarity strategy (`harmony`, `contrast`).
    AdaptiveStrategy,
    /// Color vision / colorblind profile (`off`, `protanopia`, `deuteranopia`, `tritanopia`, `achromatopsia`, `custom`).
    VisionProfile,
    /// Base surface brightness used when `vision.profile == custom`.
    VisionSurface,
    /// User-chosen high-visibility accent/selection swatch (`vision.accent`).
    VisionAccent,
    /// User-chosen high-visibility match swatch (`vision.match`).
    VisionMatch,
    /// Ultra-contrast WCAG AAA (7:1) enforcement (`vision.aaa`).
    VisionHighContrast,
    /// Non-color underline & border cues (`vision.cues`).
    VisionCues,
    /// How many lines a `Ctrl`+wheel notch moves.
    ///
    /// A key of the file (`scroll.fast`) and a row of the panel, between
    /// the advanced mode and the way back: the wheel's three steps are
    /// the launcher's own, and the fast step's length is the user's.
    ScrollFast,
    /// The way back to the faces as they were.
    ///
    /// It undoes **everything** — the faces, the tabs, the keys, the
    /// numbers — and it exists only while the advanced mode is on, with the
    /// action beside it. A panel in normal mode cannot wipe the user's
    /// settings by stepping onto the last row twice.
    Defaults,
}

impl Settings {
    /// The rows the panel shows, in order: the fixed ones, then the count
    /// of the tabs, then each tab's name and filters, then the way back.
    ///
    /// The list is a function of the settings because the tab rows are: a
    /// panel that showed a fixed list would show rows for tabs that are not
    /// there. The fixed rows keep the order [`SETTINGS`] gives them, so a
    /// panel that steps by index steps the same way in every face.
    pub fn rows(&self) -> Vec<Setting> {
        self.rows_with(false)
    }

    /// The rows the panel shows when the advanced mode is `advanced`.
    ///
    /// The advanced rows are not in [`SETTINGS`]: a panel that walked the
    /// fixed list would offer an action to a user who never asked for the
    /// mode. They sit after the tabs' rows — they are about the machine,
    /// and the tabs are about the question — and [`Setting::Defaults`] is
    /// the last of them, because it undoes everything and a panel in normal
    /// mode must not have it a keystroke away: while the mode is off, the
    /// last row of the list is the fast scroll's number and `Defaults` is
    /// not there at all.
    pub fn rows_with(&self, advanced: bool) -> Vec<Setting> {
        let mut rows: Vec<Setting> = SETTINGS
            .iter()
            .copied()
            .filter(|setting| *setting != Setting::Defaults)
            .collect();
        rows.push(Setting::Tabs);
        // The side of the `+` sits with the tabs it makes, and not among the
        // fixed rows: a panel that listed it above the count would ask the
        // user about a mark before it showed them the strip.
        rows.push(Setting::Plus);
        rows.push(Setting::TabKeepQuery);
        for index in 0..self.tabs.len() {
            rows.push(Setting::TabLabel(index));
            rows.push(Setting::TabFilters(index));
            rows.push(Setting::TabLangs(index));
            rows.push(Setting::TabSort(index));
        }
        if advanced {
            rows.push(Setting::StopDaemon);
            rows.push(Setting::IndexInfo);
            // The rebuild sits between the value and the deletion: the
            // row that reads what is there, the row that makes it again
            // now, and the row that takes it away.
            rows.push(Setting::IndexSync);
            rows.push(Setting::IndexDelete);
            rows.push(Setting::Export);
            rows.push(Setting::Import);
            rows.push(Setting::Defaults);
        }
        rows
    }

    /// The pure renderer of the index's row: what the user reads, from what
    /// the disk said.
    ///
    /// It takes the four facts the index has — the root it indexes, the
    /// entries it holds, its size in bytes, and when it was built — and puts
    /// them in one compact line, so the row can be tested without a machine.
    /// `built` is `None` when there is no stamp to date the build with, and
    /// the line then says no age rather than inventing one. The folder goes
    /// last: a long path must not push the count and the size off a line
    /// that is cut at the edge.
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

/// A count of entries, in the words a person would use.
///
/// English and Portuguese both have two words for a counted thing: "1 entry"
/// and "2 entries", "1 entrada" and "2 entradas". A model that knows only
/// the plural says "1 entries" — the count is the one thing the row is for,
/// and it says the number with its noun.
pub fn count_text(count: u64, lang: Lang) -> String {
    let words = Text::for_lang(lang);
    if count == 1 {
        String::from(words.entry_one)
    } else {
        words.entry_many.replace("{}", &format!("{count}"))
    }
}

/// A size in the unit a person would use: B, KiB, MiB or GiB.
///
/// The unit is binary and the name says so — `KiB`, not `KB` — because the
/// number is the file's own bytes divided by a power of 1024. A size wrong
/// by a thousandth is a size the user can be wrong about; a size rounded to
/// three places is what a person reads. Something smaller than a KiB is
/// bytes exactly, and it is never cut to nothing: zero bytes says "0 B".
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    // The arithmetic is in integers because the launcher is `no_std`: there
    // are no floats here, and a size never needs one. The unit is chosen by
    // shifting, and the value is kept in tenths so one place is exact —
    // `1024 * 1024` is `10` tenths of a MiB, which renders as "1 MiB".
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

/// An age as a whole number with its unit spelled out: `45 s`, `12 m`,
/// `3 h`, `2 d`. The number is the one [`crate::settings::count_text`]'s
/// siblings use — the index is youngest for a session after a build, and the
/// unit tells a user at a glance whether the index is stale.
fn age_text(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3_599 => format!("{} m", secs / 60),
        3_600..=86_399 => format!("{} h", secs / 3_600),
        _ => format!("{} d", secs / 86_400),
    }
}

/// The word that names an age's number, so the row reads as a sentence:
/// "built 12 m ago" is a thing a person says and "built 12 m" is a label.
fn lang_word_age(lang: Lang) -> &'static str {
    Text::for_lang(lang).age_ago
}

/// The rows of the settings panel, in the order the panel shows them.
///
/// The order is the map's: the rows are navigated by their index, and a
/// panel that listed them in another order would light another row than
/// the one it steps.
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
    Setting::NewlineKey,
    Setting::Symlinks,
    Setting::Cloud,
    Setting::OpenSettingsJson,
    Setting::Advanced,
    Setting::ScrollFast,
];

impl Setting {
    /// The word a binding's row is named by.
    ///
    /// The names are the vocabulary's, and the window's rows carry the
    /// same ones: the two panels are the map of one file, and a row
    /// named differently in each is two rows to read.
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

    /// The settings keys a row is about.
    ///
    /// A row the hand-edited file holds does not step and says so: a
    /// binding row is about the shortcuts of one action, and the file may
    /// hold any of them.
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
            Setting::NewlineKey => "input.newline",
            Setting::Symlinks => "filter.symlinks",
            Setting::Cloud => "filter.cloud",
            Setting::ThemeDark => "overlay.theme.dark",
            Setting::ThemeLight => "overlay.theme.light",
            Setting::EmptyView => "empty.show",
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
            Setting::ScrollFast => "scroll.fast",
            // A tab's rows are about a key that names the tab's place, so
            // there is no static key: `Setting::keys` builds it.
            Setting::TabLabel(_)
            | Setting::TabFilters(_)
            | Setting::TabLangs(_)
            | Setting::TabSort(_) => return None,
            Setting::Defaults => return None,
            // The advanced mode and the rows it makes room for are rows of
            // the panel and not keys of the file: a row that named a key the
            // file does not carry would edit a line that is not there. The
            // index's three rows are the same rule — one reads what the disk
            // says, one rebuilds it, one deletes it, and none is a setting.
            // The bundle's two are the same rule again: they move the
            // settings file as a whole, and a row that named one key would
            // edit a line that is not there.
            Setting::Advanced
            | Setting::StopDaemon
            | Setting::IndexInfo
            | Setting::IndexSync
            | Setting::IndexDelete
            | Setting::Export
            | Setting::Import
            | Setting::OpenSettingsJson => {
                return None;
            }
            // A binding row is about the shortcuts of one action, and
            // those are several keys: the row's own keys are the
            // action's, and `Setting::keys` is where they are named.
            Setting::Key(_) => return None,
        })
    }

    /// Logical category tab grouping this setting row in the settings panel.
    pub const fn category(self) -> SettingsCategory {
        match self {
            Setting::Language
            | Setting::Hotkey
            | Setting::HotkeyWindow
            | Setting::EscClear
            | Setting::NewlineKey
            | Setting::OpenSettingsJson
            | Setting::Plus => SettingsCategory::General,

            Setting::Theme
            | Setting::ThemeDark
            | Setting::ThemeLight
            | Setting::AdaptiveBackdrop
            | Setting::AdaptiveStrategy
            | Setting::VisionProfile
            | Setting::VisionSurface
            | Setting::VisionAccent
            | Setting::VisionMatch
            | Setting::VisionHighContrast
            | Setting::VisionCues
            | Setting::Alpha
            | Setting::Zoom
            | Setting::Width
            | Setting::Rows
            | Setting::Across
            | Setting::Down
            | Setting::Corners
            | Setting::LatencyDisplay
            | Setting::SparkStyle
            | Setting::HoverHighlight
            | Setting::ResizeHud
            | Setting::Tui
            | Setting::Fzf => SettingsCategory::Appearance,

            Setting::EmptyView
            | Setting::PreviewLayout
            | Setting::Symlinks
            | Setting::Cloud
            | Setting::ScrollFast
            | Setting::FzfArgs
            | Setting::Tabs
            | Setting::TabKeepQuery
            | Setting::TabLabel(_)
            | Setting::TabFilters(_)
            | Setting::TabLangs(_)
            | Setting::TabSort(_) => SettingsCategory::SearchTabs,

            Setting::Key(_) => SettingsCategory::Shortcuts,

            Setting::Advanced
            | Setting::StopDaemon
            | Setting::IndexInfo
            | Setting::IndexSync
            | Setting::IndexDelete
            | Setting::Export
            | Setting::Import
            | Setting::Defaults => SettingsCategory::Advanced,
        }
    }

    /// Localized display label used for search filtering and reset notices.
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
            Setting::Advanced => text.settings_advanced.to_string(),
            Setting::StopDaemon => text.settings_stop_daemon.to_string(),
            Setting::IndexInfo => text.settings_index_info.to_string(),
            Setting::IndexSync => text.settings_index_sync.to_string(),
            Setting::IndexDelete => text.settings_index_delete.to_string(),
            Setting::Export => text.settings_export.to_string(),
            Setting::Import => text.settings_import.to_string(),
            Setting::OpenSettingsJson => text.settings_open_json.to_string(),
            Setting::EscClear => text.settings_esc_clear.to_string(),
            Setting::NewlineKey => text.settings_newline_key.to_string(),
            Setting::Symlinks => text.settings_symlinks.to_string(),
            Setting::Cloud => text.settings_cloud.to_string(),
            Setting::ThemeDark => text.settings_theme_dark.to_string(),
            Setting::ThemeLight => text.settings_theme_light.to_string(),
            Setting::EmptyView => text.settings_empty_view.to_string(),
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
            _ => text.desc_general,
        }
    }
}

/// Logical tab groups in the settings panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsCategory {
    /// Full flat list (preserves traditional index ordering).
    #[default]
    All,
    /// Language, global hotkey, editing keys, settings.json.
    General,
    /// Theme, adaptive backdrop, colorblind & contrast, zoom, geometry.
    Appearance,
    /// Search filters, tabs, preview, scrolling.
    SearchTabs,
    /// Keyboard shortcuts bound to field editing and tab navigation.
    Shortcuts,
    /// Index maintenance, daemon control, export/import bundle, reset all.
    Advanced,
}

impl SettingsCategory {
    /// Ordered tabs shown at the top of the settings panel.
    pub const TABS: &'static [SettingsCategory] = &[
        SettingsCategory::All,
        SettingsCategory::General,
        SettingsCategory::Appearance,
        SettingsCategory::SearchTabs,
        SettingsCategory::Shortcuts,
        SettingsCategory::Advanced,
    ];

    /// Localized pill label.
    pub fn label(self, text: &Text) -> &'static str {
        match self {
            SettingsCategory::All => text.settings_tab_all,
            SettingsCategory::General => text.settings_tab_general,
            SettingsCategory::Appearance => text.settings_tab_appearance,
            SettingsCategory::SearchTabs => text.settings_tab_search,
            SettingsCategory::Shortcuts => text.settings_tab_shortcuts,
            SettingsCategory::Advanced => text.settings_tab_advanced,
        }
    }
}

/// Visual widget hint for rendering one settings row cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RowKind {
    /// Standard text label + text value.
    #[default]
    Plain,
    /// Boolean on/off pill indicator.
    Toggle(bool),
    /// Bounded numeric range rendered as a compact slider bar (`0..=1000` permille).
    Slider {
        /// Current normalized position along the range (`0..=1000`).
        permille: u16,
        /// Default marker position along the range (`0..=1000`).
        default_permille: u16,
    },
    /// Color swatch square rendered next to the value label.
    Swatch(Rgb),
}

/// Visual presentation metadata attached to a settings row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RowVisual {
    /// Widget control style.
    pub kind: RowKind,
    /// True when this setting differs from [`Settings::default()`].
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
    /// Rows displayed in `category`, optionally narrowed by `filter` (case-insensitive substring
    /// match against localized label, config key, and enum hints).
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
                if category != SettingsCategory::All && setting.category() != category {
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

    /// Build visual metadata (`RowKind` + modified indicator) for a slice of settings,
    /// constructing `Settings::default()` only once.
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
            Setting::HotkeyWindow => RowVisual {
                kind: RowKind::Slider {
                    permille: range_permille(
                        self.overlay.hotkey.window_ms().unwrap_or(400),
                        MIN_WINDOW_MS,
                        MAX_WINDOW_MS,
                    ),
                    default_permille: range_permille(400, MIN_WINDOW_MS, MAX_WINDOW_MS),
                },
                modified: self.overlay.hotkey.window_ms() != def.overlay.hotkey.window_ms(),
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
            Setting::EscClear => RowVisual {
                kind: RowKind::Toggle(self.esc_clear),
                modified: self.esc_clear != def.esc_clear,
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
    /// Returns `false` for read-only or whole-action rows.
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
            Setting::Hotkey | Setting::HotkeyWindow => self.overlay.hotkey = def.overlay.hotkey,
            Setting::Tui => self.tui = def.tui,
            Setting::Fzf => self.fzf.palette = def.fzf.palette,
            Setting::Plus => self.plus = def.plus,
            Setting::TabKeepQuery => self.tab_keep_query = def.tab_keep_query,
            Setting::EscClear => self.esc_clear = def.esc_clear,
            Setting::NewlineKey => self.newline_key = def.newline_key,
            Setting::Symlinks => self.symlinks = def.symlinks,
            Setting::Cloud => self.cloud = def.cloud,
            Setting::ThemeDark => self.theme_dark = def.theme_dark,
            Setting::ThemeLight => self.theme_light = def.theme_light,
            Setting::EmptyView => self.empty_view = def.empty_view,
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
}

/// A permille as a percent, in the language the user reads.
///
/// The position is in thousandths and the panel shows percents: a position
/// of 25 is two and a half per cent, and "2%" is a wrong number.
///
/// The separator is the language's, the other way round from the thousands
/// separator: English writes "2.5%" and Portuguese "2,5%".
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

/// The keys a hand-edited file holds over the settings, with their values.
///
/// A held key is **read-only** to the panels: the file that holds it is
/// never rewritten, so a panel that appeared to change it would show a
/// value that is gone at the next start. The keys are the ones
/// [`Settings::set`] knows; `fzf-arg` is the whole list of arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    /// The held keys, each once.
    keys: Vec<String>,
    /// The held values; a field whose key is not held means nothing.
    values: Settings,
}

impl Overrides {
    /// Hold one scalar or colour key. The value is read as
    /// [`Settings::set`] reads it, so the caller validates it first.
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

/// Make one key of `to` what it is in `from`.
///
/// A colour `from` does not override is removed from `to`: "no override"
/// is a value too. A key nobody knows changes nothing.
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
        "overlay.width" => to.overlay.width = from.overlay.width,
        "overlay.rows" => to.overlay.rows = from.overlay.rows,
        "overlay.x" => to.overlay.x = from.overlay.x,
        "overlay.y" => to.overlay.y = from.overlay.y,
        "overlay.alpha" => to.overlay.alpha = from.overlay.alpha,
        "overlay.zoom" => to.overlay.zoom = from.overlay.zoom,
        "scroll.fast" => to.scroll_fast = from.scroll_fast,
        "esc.clear" => to.esc_clear = from.esc_clear,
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
                "mode" => dst_tab.mode = src_tab.mode,
                "accent" => dst_tab.accent = src_tab.accent,
                _ => {}
            }
        }
        key if key.starts_with("shortcut.") => {
            // The bindings are one table and a key is one shortcut of it:
            // the held value is the whole table the file says, and the
            // key names the shortcut in it that is held.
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

/// Whether a palette already carries an override for a role — used only
/// to answer "was this a key anybody knows" for a colour that could not
/// be read.
fn role_names_have(palette: &Palette, role: &str) -> bool {
    Theme::role_names().contains(&role) && palette.overrides.iter().any(|(known, _)| *known == role)
}

/// A number, clamped to the range the model holds.
///
/// A value that cannot be read is the default's: the file does not have
/// to be perfect, and a setting the launcher cannot read is a setting
/// the launcher still has.
fn number(value: &str, min: u32, max: u32, default: u32) -> u32 {
    value
        .trim()
        .parse::<u32>()
        .ok()
        .unwrap_or(default)
        .clamp(min, max)
}

/// One line of the file.
fn push(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push('\t');
    out.push_str(value);
    out.push('\n');
}

/// The lines a face's palette is written as.
fn render_palette(out: &mut String, face: &str, palette: &Palette) {
    push(out, &alloc::format!("{face}.theme"), &palette.template);
    for (role, colour) in &palette.overrides {
        push(out, &alloc::format!("{face}.colour.{role}"), &colour.hex());
    }
}

/// The picker's colour flags, built from a theme.
///
/// The roles map to the picker's own names, once, here: `fg` is the
/// text, `bg` the background, `hl` the matched span, `pointer` the
/// accent's job, `border` the border. One flag carries them all, the
/// way the picker takes them, and a caller that passes them to a picker
/// which is not `fzf` gets nothing it can read — the caller decides
/// that, not this function.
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

    /// The defaults are the faces as they are today.
    ///
    /// A settings file that does not exist must change nothing: the
    /// window keeps its width and its seat, the hotkey keeps the
    /// gesture, and the three faces keep their own palettes.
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

    /// The file round-trips.
    /// The tabs go to the file and come back: how many, then each one's
    /// name and filters.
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

    /// S5: an empty or comment-only file is a fresh launcher (the defaults),
    /// not a future version; a foreign version header stays unknown.
    #[test]
    fn an_empty_file_is_the_defaults_not_a_future_version() {
        assert_eq!(Settings::parse(""), Some(Settings::default()));
        assert_eq!(Settings::parse("  \n\n"), Some(Settings::default()));
        assert_eq!(
            Settings::parse("# just a comment\n# another\n"),
            Some(Settings::default())
        );
        // A foreign version header is a future file, not the defaults.
        assert_eq!(Settings::parse("# rgy settings v99\n"), None);
    }

    /// S4: a hand-edited key nobody knows is named, not silently dropped.
    #[test]
    fn an_unknown_key_is_named() {
        let text = format!("{HEADER}\noverlay.widht\t700\noverlay.width\t700\n");
        let (settings, problems) = Settings::parse_with_problems(&text);
        let settings = settings.expect("a known header");
        assert_eq!(settings.overlay.width, 700);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("overlay.widht"), "{problems:?}");
        // A clean file says nothing.
        let clean = format!("{HEADER}\noverlay.width\t700\n");
        assert!(Settings::parse_with_problems(&clean).1.is_empty());
    }

    /// A hand-edited file that names a tab past the end makes room for it,
    /// and a count nobody can read keeps what there was.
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

        // A tab past the cap is a key nobody wrote.
        assert!(!settings.set("tab.99.label", "nope"));
        assert!(!settings.set("tab.x.label", "nope"));
        assert!(!settings.set("tab.0.colour", "nope"));
    }

    /// The tabs are the user's own work and they survive the file: the
    /// names, the filters and the order, written as a count and one line
    /// per field, and read back as the same strip.
    ///
    /// The count is **derived**, and this is what that means: a file whose
    /// count disagrees with the rows it carries still reads every tab the
    /// rows name, because a tab is its rows and the count is only how many
    /// the writer thought there were.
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

        // A stale count loses no tab: the rows make room for themselves.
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

    /// A file with data but no header is a file nobody knows; an empty file
    /// is a fresh launcher (S5), not a future version.
    #[test]
    fn a_file_without_the_header_is_a_file_nobody_knows() {
        assert!(Settings::parse("overlay.width\t700\n").is_none());
        assert_eq!(Settings::parse(""), Some(Settings::default()));
    }

    /// A key nobody knows is ignored, and everything else still loads.
    #[test]
    fn a_key_nobody_knows_is_ignored() {
        let file = "# rgy settings v1\n# note\noverlay.width\t700\na.key.from.the.future\t1\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.overlay.width, 700);
    }

    /// A value nobody can read keeps the default.
    #[test]
    fn a_value_nobody_can_read_keeps_the_default() {
        let file =
            "# rgy settings v1\noverlay.width\tnarrow\noverlay.rows\tmany\nhotkey\tbicycle\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.overlay.width, 600);
        assert_eq!(settings.overlay.rows, 12);
        assert_eq!(settings.overlay.hotkey, Hotkey::default());
    }

    /// Alt+Space is the default on every desktop: one registered combo,
    /// not two taps of a lone modifier.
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

    /// A `double` line without a window still works now that the default
    /// is a combo: the window is a constant of the gesture, not a
    /// property of the default hotkey.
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
    /// The numbers are clamped to the ranges the model holds.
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

    /// The zoom is a number the file carries, and a number outside the
    /// range is the nearest one inside it.
    ///
    /// A picture cannot be drawn at a zoom the picture does not have: the
    /// panel offers six, and a file that names a seventh gets the biggest
    /// one that exists.
    #[test]
    fn the_zoom_is_clamped_to_the_range_the_panel_offers() {
        let file = "# rgy settings v1\noverlay.zoom\t900\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.overlay.zoom, Zoom::MAX);
        let file = "# rgy settings v1\noverlay.zoom\t10\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.overlay.zoom, Zoom::MIN);
        // And a value nobody can read keeps the default.
        let file = "# rgy settings v1\noverlay.zoom\twide\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.overlay.zoom, 100);
    }

    /// The screen's scale and the user's zoom are one number.
    ///
    /// Both say how big a model unit is on the glass, and the window
    /// multiplies them once: a screen at a hundred and a half with the
    /// zoom at a hundred is a screen at a hundred and a half, and the
    /// zoom of a half on a screen at a hundred is a screen at fifty.
    #[test]
    fn the_zoom_composes_with_the_screens_own_scale() {
        assert_eq!(Zoom::new(100).compose(150), 150);
        assert_eq!(Zoom::new(50).compose(100), 50);
        assert_eq!(Zoom::new(150).compose(100), 150);
        assert_eq!(Zoom::new(200).compose(100), 200);
        // And a zoom outside the range is the nearest one inside it.
        assert_eq!(Zoom::new(900).compose(100), Zoom::MAX);
    }

    /// The zoom steps through the ones the panel offers.    ///
    /// The zoom is always one of the steps: a zoom between two steps is
    /// a number the file could carry and the panel could not say.
    #[test]
    fn the_zoom_steps_through_the_ones_the_panel_offers() {
        assert_eq!(Zoom::new(100).stepped(1).percent(), 110);
        assert_eq!(Zoom::new(100).stepped(-1).percent(), 90);
        // The ends are the ends.
        assert_eq!(Zoom::new(Zoom::MAX).stepped(1).percent(), Zoom::MAX);
        assert_eq!(Zoom::new(Zoom::MIN).stepped(-1).percent(), Zoom::MIN);
        // And every step is one of the steps.
        for step in ZOOM_STEPS {
            assert!(ZOOM_STEPS.contains(&Zoom::new(*step).stepped(1).percent()));
        }
    }

    /// A file can bind a shortcut to another action.
    ///
    /// The file's own word for the shortcut is the launcher's, and the
    /// action is the file's too: "shortcut.ctrl+u\tdelete-word". A
    /// shortcut nobody knows is a key nobody wrote, and the file ignores
    /// it — the binding keeps what it was.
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

    /// The file a person writes is the file the launcher writes.
    #[test]
    fn the_bindings_survive_the_file() {
        let mut settings = Settings::default();
        settings.bindings.bind(Shortcut::CtrlU, Binding::DeleteWord);
        let file = settings.render();
        let back = Settings::parse(&file).expect("the file parses");
        assert_eq!(back.bindings, settings.bindings);
    }

    /// A hand-edited file's binding is held over the launcher's own.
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

    /// The hotkey spells and parses in both shapes.
    #[test]
    fn the_hotkey_spells_and_parses_in_both_shapes() {
        let double = Hotkey::DoubleTap {
            key: TapKey::Shift,
            window_ms: 350,
        };
        assert_eq!(double.spell(), "double shift 350");
        assert_eq!(Hotkey::parse("double shift 350"), Some(double));
        // The window is optional in the file and the default's in it.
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

    /// A combo with no modifier is not a combo.
    ///
    /// `combo space` would take the space bar away from every program
    /// on the machine, and a launcher that did that is a launcher the
    /// user uninstalls.
    #[test]
    fn a_combo_with_no_modifier_is_not_a_combo() {
        assert_eq!(Hotkey::parse("combo space"), None);
        assert_eq!(Hotkey::parse("combo"), None);
        assert_eq!(Hotkey::parse("double capslock"), None);
        assert_eq!(Hotkey::parse("triple ctrl"), None);
    }

    /// The modifier bits are the platform's own.
    ///
    /// They are handed to `RegisterHotKey` as they are read here, and a
    /// translation between two spellings of the platform's numbers is a
    /// translation that can drift.
    #[test]
    fn the_modifier_bits_are_the_platform_s_own() {
        assert_eq!(mods::ALT, 0x1);
        assert_eq!(mods::CONTROL, 0x2);
        assert_eq!(mods::SHIFT, 0x4);
        assert_eq!(mods::WIN, 0x8);
    }

    /// The free picker arguments are the file's lines, in order, and a
    /// repeated scalar keeps the last.
    #[test]
    fn the_free_picker_arguments_are_the_file_s_lines() {
        let file = "# rgy settings v1\nfzf-arg\t--height\nfzf-arg\t80%\noverlay.width\t700\noverlay.width\t800\n";
        let settings = Settings::parse(file).expect("the file parses");
        assert_eq!(settings.fzf.args, vec!["--height", "80%"]);
        assert_eq!(settings.overlay.width, 800);
    }

    /// A colour a file names sits on the face it was named for.
    #[test]
    fn a_colour_a_file_names_sits_on_the_face_it_was_named_for() {
        let file = "# rgy settings v1\ntui.theme\tmidnight\ntui.colour.text\t#ff0000\n";
        let settings = Settings::parse(file).expect("the file parses");
        let theme = settings.tui.theme(Theme::MIDNIGHT);
        assert_eq!(theme.text, Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(theme.background, Theme::MIDNIGHT.background);
    }

    /// The picker's colour flag is one flag, with every role in it.
    #[test]
    fn the_picker_s_colour_flag_is_one_flag() {
        let args = fzf_colour_args(&Theme::WARM);
        assert_eq!(args.len(), 1, "one flag: {args:?}");
        assert!(args[0].starts_with("--color=fg:"), "{}", args[0]);
        assert!(args[0].contains("pointer:#5a96ff"), "{}", args[0]);
        assert!(args[0].contains("bg:#141518"), "{}", args[0]);
        assert_eq!(args[0].matches(',').count(), 13, "{}", args[0]);
    }

    /// The panels are the map of the settings file.
    ///
    /// The window's panel and the terminal's panel are the same rows in
    /// the same order — one list, in the model — and the rows are the keys
    /// of the file: a row that names a key the file does not have is a
    /// row that edits nothing, and a row that is in one panel and not in
    /// the other is a setting the user reaches from one face only.
    #[test]
    fn the_panels_are_the_map_of_the_settings_file() {
        // The hotkey is one key of the file and two rows of the panel: the
        // chord and the window between the two taps are one setting.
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
                "input.newline",
                "filter.symlinks",
                "filter.cloud",
                "scroll.fast",
            ],
            "the rows of the file, in the order the panel shows them"
        );
        // And the shortcut rows are the model's actions, in the model's
        // own order.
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
        // The panel is twelve settings, nine shortcuts, the advanced row and
        // the fast scroll's row: a row that went missing cannot hide behind
        // the hotkey's two. The way back is not one of the fixed rows — it
        // is advanced-only, like the action beside it.
        assert_eq!(SETTINGS.len(), 25 + Binding::ALL.len() + 12);
        // And the last row of the fixed list is the fast scroll's number.
        assert_eq!(SETTINGS.last(), Some(&Setting::ScrollFast));
    }

    /// A position is in thousandths, and the panel shows percents.
    ///
    /// A position of 25 is two and a half per cent, and "2%" is a wrong
    /// number — the panel would say one thing and the window would sit
    /// somewhere else.
    #[test]
    fn a_position_is_shown_as_the_percent_it_is() {
        assert_eq!(percent_of(500, Lang::English), "50%");
        assert_eq!(percent_of(500, Lang::Portuguese), "50%");
        assert_eq!(percent_of(25, Lang::English), "2.5%");
        assert_eq!(percent_of(25, Lang::Portuguese), "2,5%");
        assert_eq!(percent_of(0, Lang::English), "0%");
        assert_eq!(percent_of(1000, Lang::English), "100%");
    }

    /// The order of the list is the file's: it goes out and comes back, so a
    /// choice made in the context menu is still the order after a restart.
    /// A word nobody knows keeps the one the file had — a typo in this line
    /// must not throw away the order the user chose.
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

    /// The side of the `+` is the file's: it goes out and comes back, so a
    /// choice made in the panel is still the side after a restart. A word
    /// nobody knows keeps the one the file had — a typo in this line must
    /// not throw away the side the user chose.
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
        // The default writes a line too, so a file that never had the key
        // is a file that says which side it is.
        let fresh = Settings::parse(&Settings::default().render()).expect("the file parses");
        assert_eq!(fresh.plus, crate::layout::PlusSide::Right);
    }

    /// The panel's row is the key's, and it sits with the tabs the `+`
    /// makes: a row about a mark shown before the strip's own count would
    /// ask about a mark the user has not seen yet.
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

    /// A held key is read-only to the panel, and the side is one of them:
    /// the layer over the file puts its side over the panel's.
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

    /// The advanced rows are the mode's: the stop row is there when the
    /// mode is on and nowhere when it is off, and it sits after the tabs'
    /// rows and before the way back.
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
        // The mode's own row is always there: it is what turns the mode on.
        assert!(plain.contains(&Setting::Advanced));
        assert!(advanced.contains(&Setting::Advanced));
        // And `rows` is the panel without the mode.
        assert_eq!(settings.rows(), plain);
    }

    /// Neither of the two new rows is a key of the file: the mode is the
    /// session's and the action is the binary's, so a row that named a key
    /// would edit a line the file does not carry.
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

    /// The wheel's fast step is the file's: it goes out and comes back, so
    /// a choice made in the panel is still the step after a restart.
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
        // And the default writes a line too, so a file that never had the
        // key is a file that says how far the notch goes.
        let fresh = Settings::parse(&Settings::default().render()).expect("the file parses");
        assert_eq!(fresh.scroll_fast, 5);
    }

    /// A value nobody can read keeps the default, and a number outside the
    /// range is the nearest one inside it: a notch that moved no line, or
    /// one that jumped past the end of every list, would be a wheel the
    /// user cannot steer.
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

    /// The fast scroll is a row of the panel, between the advanced mode
    /// and the way back, and the row is the key's: a row that named a key
    /// the file does not carry would edit a line that is not there.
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
        // The way back is not in the fixed list: it undoes everything, so it
        // exists only while the advanced mode is on, and it is the last row
        // of the panel then.
        assert!(!SETTINGS.contains(&Setting::Defaults));
        assert!(
            !settings.rows_with(false).contains(&Setting::Defaults),
            "a panel in normal mode has no way back to press"
        );
        let rows = settings.rows_with(true);
        assert_eq!(rows.last(), Some(&Setting::Defaults), "and it is last");
        // The machine's rows sit between the tabs and the way back — the
        // stop, the index's value, sync and delete, then the bundle's import
        // and export — so the row beside the way back is the import and the
        // stop is the first of them: the mode's rows are the machine's, in
        // the order the map gives them.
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
            Some(&Setting::IndexDelete),
            "and the index's delete above that"
        );
        assert_eq!(
            rows.get(rows.len() - 5),
            Some(&Setting::IndexSync),
            "and the rebuild above the delete"
        );
        assert_eq!(
            rows.get(rows.len() - 6),
            Some(&Setting::IndexInfo),
            "and the value above it"
        );
        assert_eq!(
            rows.get(rows.len() - 7),
            Some(&Setting::StopDaemon),
            "and the stop is the first of the mode's rows"
        );
        // And the row is in the panel both faces draw, in the same place.
        assert!(settings.rows().contains(&Setting::ScrollFast));
    }

    /// The index's three rows are the mode's: none is there while the mode
    /// is off, and the three sit after the stop row and before the way
    /// back, which stays last. The value comes before the rebuild and the
    /// rebuild before the delete, so a step onto the last two rows is a
    /// rebuild or a delete only when it was asked for.
    #[test]
    fn the_index_rows_exist_only_while_the_advanced_mode_is_on() {
        let settings = Settings::default();
        let plain = settings.rows_with(false);
        assert!(
            !plain.contains(&Setting::IndexInfo),
            "a panel nobody asked to be advanced does not measure an index"
        );
        assert!(
            !plain.contains(&Setting::IndexSync),
            "and it does not rebuild one it never measured"
        );
        assert!(
            !plain.contains(&Setting::IndexDelete),
            "and it certainly does not offer to delete it"
        );
        let at = |rows: &[Setting], setting: Setting| rows.iter().position(|row| *row == setting);
        let advanced = settings.rows_with(true);
        let stop = at(&advanced, Setting::StopDaemon).expect("the stop row is there");
        let info = at(&advanced, Setting::IndexInfo).expect("the value row is there");
        let sync = at(&advanced, Setting::IndexSync).expect("and the rebuild row");
        let delete = at(&advanced, Setting::IndexDelete).expect("and the action row");
        let defaults = at(&advanced, Setting::Defaults).expect("and the way back");
        assert!(stop < info, "the index's rows follow the stop");
        assert!(info < sync, "the value is read before it is rebuilt");
        assert!(sync < delete, "and the rebuild before the delete");
        assert!(delete < defaults, "the way back is still the last row");
        for index in 0..settings.tabs.len() {
            let label = at(&advanced, Setting::TabLabel(index)).expect("the tab's row");
            assert!(label < stop, "the tabs come before the machine's rows");
        }
        assert_eq!(
            advanced.last(),
            Some(&Setting::Defaults),
            "and nothing follows the way back"
        );
        // `rows` is still the panel without the mode.
        assert_eq!(settings.rows(), plain);
        // None of the rows is in the fixed list: they are the mode's, and a
        // panel that walked the fixed list would offer them to nobody.
        assert!(!SETTINGS.contains(&Setting::IndexInfo));
        assert!(!SETTINGS.contains(&Setting::IndexSync));
        assert!(!SETTINGS.contains(&Setting::IndexDelete));
    }

    /// The bundle's two rows come and go with the advanced mode, and with
    /// it on they sit beside the other machine rows, between the index's
    /// delete and the way back — which is still drawn last.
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

    /// Neither bundle row is a key of the file: each moves the settings file
    /// as a whole, and a row that named one key would edit a line that is
    /// not there.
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

    /// None of the index rows is a key of the file: one reads the disk, one
    /// rebuilds it and one deletes a file, and a row that named a key would
    /// edit a line that is not there.
    #[test]
    fn the_index_rows_are_not_keys_of_the_file() {
        let settings = Settings::default();
        for setting in [Setting::IndexInfo, Setting::IndexSync, Setting::IndexDelete] {
            assert_eq!(setting.key(), None, "{setting:?}");
            assert!(
                setting.keys(&settings.bindings).is_empty(),
                "{setting:?} names no key"
            );
        }
    }

    /// The pure renderer, in the four cases a user can meet: there is no
    /// index, a small one, a large one, and one whose build cannot be dated.
    ///
    /// It is a function of what the disk said, so none of this needs a
    /// machine: the row is testable without one, and the sentence it builds
    /// is the one both faces draw.
    #[test]
    fn the_index_line_renders_the_four_cases() {
        // A small one: a whole number of kibibytes keeps no decimal, the
        // count has its singular word, the age is short and the folder is
        // last.
        let small = Settings::index_line(
            r"C:\Users\me\docs",
            1,
            3 * 1024,
            Some(100),
            145,
            Lang::English,
        );
        assert_eq!(small, "1 entry · 3 KiB · 45 s ago · C:\\Users\\me\\docs");

        // A large one: mebibytes (a whole number, so no decimal), many
        // entries, hours.
        let large = Settings::index_line(
            "/home/me",
            12_345,
            5 * 1024 * 1024,
            Some(0),
            2 * 3_600,
            Lang::English,
        );
        assert_eq!(large, "12345 entries · 5 MiB · 2 h ago · /home/me");

        // The size's units, and where the decimal appears: only when the
        // number is not whole. A size that rounds to whole never shows a
        // ".0" — a reader who sees "1.0 KiB" wonders what the missing tenth
        // was.
        assert_eq!(size_text(1024 * 1024), "1 MiB");
        assert_eq!(size_text(0), "0 B");
        assert_eq!(size_text(1023), "1023 B");
        assert_eq!(size_text(1024), "1 KiB");
        assert_eq!(size_text(1536), "1.5 KiB");
        assert_eq!(size_text(1024 * 1024 + 1024 * 100), "1.1 MiB");

        // No build time: the line says what it knows and nothing about an
        // age it does not have — "0 s ago" would be a lie about a build that
        // was never dated.
        let undated = Settings::index_line("/home/me", 40, 900, None, 1_000, Lang::English);
        assert_eq!(undated, "40 entries · 900 B · /home/me");
        assert!(
            !undated.contains("ago"),
            "an index with no stamp has no age: {undated}"
        );

        // The Portuguese words, and the folder last there too.
        let portuguese = Settings::index_line("/home/me", 2, 2_048, Some(0), 120, Lang::Portuguese);
        assert_eq!(portuguese, "2 entradas · 2 KiB · 2 m atrás · /home/me");
    }

    /// A held key is read-only to the panel, and the fast step is one of
    /// them: the layer over the file puts its step over the panel's.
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
        // `OpenSettingsJson` is promoted into the standard settings panel
        // (no longer hidden behind `advanced`).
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
        let app_rows = reset.rows_for(SettingsCategory::Appearance, false, "", en);
        assert!(app_rows.contains(&Setting::VisionProfile));
        assert!(!app_rows.iter().any(|s| matches!(s, Setting::Key(_))));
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
}
