// SPDX-License-Identifier: Apache-2.0

//! Interactive full-screen search over a loaded [`Index`].
//!
//! The whole MFT-derived index already sits in memory, so every keystroke can
//! re-scan all of it: the search has no debounce and no async work. What makes
//! that legible is measuring it — the last query's latency sits flush right of
//! the prompt and the footer carries a first/p50/p90 plus a sparkline of the
//! last few dozen queries, so a scan that quietly got slower is visible while
//! typing rather than after the fact.
//!
//! The commands are the launcher's, and the terminal knows them: a line
//! that starts with `>` is a command and not a query, and the terminal
//! takes it before the daemon sees it — the daemon would look for the
//! literal text of the line and answer nothing. What the terminal
//! cannot do, it says: it has no window to open a file in and owns no
//! clipboard.
//!
//! A line that starts with `/` is the same commands as a **palette**:
//! the list of them, filtered as the user types, so a command can be
//! chosen from a list instead of remembered. `>` and `/` are one table
//! of commands, not two.
//!
//! The keys are the launcher's too, with one of its own: `Control+C` is
//! how a user asks to leave a terminal, so it asks here — it opens the
//! box that says whether to leave and does not end the session on the
//! key, and the copy is the `>copy` command.

use crate::preview;
use crate::runner::{NoRunner, Runner};
use crate::term::{self, Color, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, Paint};
use rgy_launcher::Action as LauncherAction;
use rgy_launcher::ContentBackend;
use rgy_launcher::Layer;
use rgy_launcher::Overrides;
use rgy_launcher::Settings;
use rgy_launcher::TapKey;
use rgy_launcher::latency::{LatencyDisplay, LatencyMeter, duration};
use rgy_launcher::newtab::NewTab;
use rgy_launcher::results::IconInfo;
use rgy_launcher::settings::{
    CloudFilter, CornerStyle, EmptyView, Hotkey, NewlineKey, PreviewLayout, SparkStyle,
    SymlinkFilter,
};
use rgy_launcher::tabs::{Tabs, compose};
use rgy_launcher::text::{Brand, Lang, Text, fill};
use rgy_launcher::theme::{Rgb, Theme};
use rgy_launcher::{
    AdaptiveMode, AdaptiveStrategy, Binding, Bindings, CalcResult, Queries, SearchMode, Setting,
    SettingsCategory, Shortcut, TokenKind, VisionProfile, VisionSurface, highlight_line,
};
use rgy_name_core::live::Live;
use rgy_name_core::name_query::{Alternatives, Hit, Searcher};
use std::io::Write;
use std::time::Instant;

/// Whether the host advertises 24-bit colour. `COLORTERM` is the standard
/// signal; `WT_SESSION` is Windows Terminal and `TERM_PROGRAM` covers
/// iTerm2/WezTerm/VS Code. A console that advertises none of them must not
/// be sent RGB.
mod palette {
    pub fn truecolor() -> bool {
        use std::sync::OnceLock;
        static OK: OnceLock<bool> = OnceLock::new();
        *OK.get_or_init(|| {
            let colorterm = std::env::var("COLORTERM").unwrap_or_default();
            let colorterm = colorterm.trim().to_ascii_lowercase();
            if matches!(colorterm.as_str(), "truecolor" | "24bit") {
                return true;
            }
            if std::env::var("WT_SESSION").is_ok() {
                return true;
            }
            let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
            let program = program.trim().to_ascii_lowercase();
            matches!(
                program.as_str(),
                "iterm.app" | "wezterm" | "vscode" | "ghostty" | "hyper"
            )
        })
    }

    /// Whether the environment said the terminal is not to be painted.
    ///
    /// `NO_COLOR` is the convention: a terminal that is not to be painted
    /// says so in the environment. The rule lives here, beside the other
    /// question the environment answers, and it is answered **once**: the
    /// palette is what carries the answer, and the emitter that turns a
    /// colour into bytes writes what it is given. A colour read from the
    /// environment at emit time was the same answer a dozen times a frame,
    /// and it made every test that pins a colour's bytes depend on the
    /// shell it ran in.
    pub fn no_colour() -> bool {
        use std::sync::OnceLock;
        static DISABLED: OnceLock<bool> = OnceLock::new();
        *DISABLED.get_or_init(|| !std::env::var("NO_COLOR").unwrap_or_default().is_empty())
    }
}

/// The colours one frame is drawn in.
///
/// The theme is the launcher's vocabulary of roles and this is six of them,
/// resolved once when the app is built: a frame has no business asking the
/// environment per row. 24-bit SGR is not universal, and a terminal that
/// cannot honour it shows what it can — which is how the "colours look old
/// and the background is pure black" symptom happens — so each role carries
/// both the theme's RGB and the nearest ANSI-16 colour, and
/// [`palette::truecolor`] picks. The fallback keeps the theme's hues (blue
/// prompt, green timings) at the 16-colour palette's saturation; the RGB is
/// used only where it will actually render.
struct Palette {
    /// What the screen is cleared with.
    bg: Color,
    /// Names, the query — what the user is reading.
    ink: Color,
    /// Header subtitle, parent directories, footer prose, `p50/p90`.
    dim: Color,
    /// The `❯` prompt and the caret — the machine's own mark.
    accent: Color,
    /// The characters of a name the query matched: the span that earned
    /// the score.
    matched: Color,
    /// Latency figures, the sparkline, first/p50/p90.
    good: Color,
    /// The band a selected row sits on (carried for 8-role parity with
    /// `rgy_launcher::Theme`; portable selection still uses `.reverse()`).
    #[allow(dead_code)]
    selected: Color,
    /// Rules and box borders.
    border: Color,
}

impl Palette {
    /// The palette a theme resolves to on this terminal.
    fn of(theme: Theme) -> Palette {
        let palette = Palette::resolved(theme, palette::truecolor());
        if palette::no_colour() {
            return palette.without_colour();
        }
        palette
    }

    /// The palette a terminal that was told not to paint gets: no colour at
    /// all, and every role the terminal's own.
    ///
    /// The attributes still apply — the bold of a header and the reverse of
    /// the selected row are not colours — and a frame drawn in this palette
    /// is a frame the terminal paints in its own colour, which is what
    /// `NO_COLOR` asks for.
    fn without_colour(self) -> Palette {
        Palette {
            bg: Color::Reset,
            ink: Color::Reset,
            dim: Color::Reset,
            accent: Color::Reset,
            matched: Color::Reset,
            good: Color::Reset,
            selected: Color::Reset,
            border: Color::Reset,
        }
    }

    /// The palette a theme resolves to, given whether the terminal takes
    /// 24-bit colour.
    ///
    /// Split out of [`Palette::of`] so the resolution is a fact the tests
    /// can pin on both branches: the environment decides which one the app
    /// runs in, and it decides it once.
    fn resolved(theme: Theme, truecolor: bool) -> Palette {
        let light = theme.is_light();
        let role = |rgb: Rgb, ansi: Color| {
            if truecolor {
                Color::Rgb {
                    r: rgb.r,
                    g: rgb.g,
                    b: rgb.b,
                }
            } else {
                ansi
            }
        };
        Palette {
            bg: role(
                theme.background,
                if light { Color::White } else { Color::Black },
            ),
            ink: role(theme.text, if light { Color::Black } else { Color::White }),
            dim: role(theme.dim, Color::DarkGrey),
            accent: role(
                theme.accent,
                if light { Color::DarkBlue } else { Color::Blue },
            ),
            matched: role(
                theme.matched,
                if light {
                    Color::DarkYellow
                } else {
                    Color::Yellow
                },
            ),
            good: role(
                theme.good,
                if light {
                    Color::DarkGreen
                } else {
                    Color::Green
                },
            ),
            selected: role(
                theme.selected,
                if light { Color::Grey } else { Color::DarkGrey },
            ),
            border: role(
                theme.border,
                if light { Color::Grey } else { Color::DarkGrey },
            ),
        }
    }
}

/// Matches kept for ranking. Beyond this the list is already far longer than a
/// screen, and the true total is reported separately.
const MAX_RESULTS: usize = 20_000;
/// How many screens one question asks the source for.
///
/// The list is a **screen**: the arrows page through the answer it was
/// given, so a question asks for the screens they can reach — not for
/// every path the source holds. The daemon pays for the answer on the
/// wire and the terminal pays for it on the thread that draws. Measured
/// against the daemon on a 971,675-entry index on the CachyOS box: asking
/// for twenty thousand hits cost **1,255 ms of one keystroke**; asking for
/// a window of pages costs milliseconds, and `PgDn` still walks it.
const PAGE_WINDOW: usize = 8;
/// Keystrokes remembered for the footer sparkline and percentiles.
/// Mirrors `LatencyMeter`'s window; used by the cap test.
#[cfg_attr(not(test), allow(dead_code))]
const LATENCY_SAMPLES: usize = 64;
const MIN_WIDTH: usize = 40;
const MIN_HEIGHT: usize = 8;

/// How long after one `Esc` a second one is still a double.
///
/// A single `Esc` closes a panel and, with no panel open, does not leave:
/// it opens the box that asks (never trap a user in a terminal). Two in
/// a row is the habit of a user who means to leave, so the second one
/// within this window opens the box as well, and the box is where the
/// session ends. The window is generous — a deliberate double press is
/// two hundred milliseconds apart and a slow one half a second — and a
/// press after it is a fresh press.
const ESCAPE_WINDOW: std::time::Duration = std::time::Duration::from_millis(600);

/// The mark a starred row carries in front of its name.
///
/// It is **ASCII**, and that is the whole choice: the row's room is measured
/// in cells by this face's own accounting, and a `★` or a `✦` is a character
/// whose width depends on the terminal that draws it — a console that says a
/// wide glyph is two cells while the accounting says one puts every row
/// after it one cell out, and on the Windows console a glyph that is not in
/// the code page does not draw at all. `*` is one cell on every terminal
/// there is, it is the mark a person already reads as a star, and it cannot
/// be mistaken for the `❯` of the prompt or the `>` of a command line.
const STAR_MARK: &str = "* ";

/// Every command the palette can run, in the order the `>` menu lists
/// them, with the aliases after their command.
///
/// It is **derived** from [`rgy_launcher::COMMANDS`], never written out
/// again: a second list of the commands is a second place to be wrong,
/// and the test that walks both sets is what keeps them one. The `>`
/// spelling knows a command by its `name`; the palette's `/` is the same
/// name with the other prefix, and an alias is a second spelling of a
/// word the table already holds (`/config` is `>settings`, as the brief
/// asks). A command whose action is `Settings` is the one the alias
/// names, so adding a settings command to the table moves the alias with
/// it.
const PALETTE_ALIASES: &[(&str, LauncherAction)] = &[("config", LauncherAction::Settings)];

/// The word a command is typed after: the `/` of the palette.
const PALETTE_PREFIX: char = '/';

/// One row of the palette: what it is called, the word that does it and
/// the action it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PaletteEntry {
    /// The word without its prefix: `open`, `settings`, `config`.
    name: &'static str,
    /// What it does, in the vocabulary's words.
    word: &'static str,
    /// What running it does.
    action: LauncherAction,
}

/// The rows the palette lists, with empty words.
fn palette_entries() -> Vec<PaletteEntry> {
    rgy_launcher::COMMANDS
        .iter()
        .map(|command| PaletteEntry {
            name: command.name,
            word: "",
            action: command.action,
        })
        .chain(PALETTE_ALIASES.iter().map(|(name, action)| PaletteEntry {
            name,
            word: "",
            action: *action,
        }))
        .collect()
}

/// The palette's rows, in the words of the language the user reads.
///
/// The word follows the machine the way the `>` menu's does
/// ([`describe`]): with a runner the terminal does what the window does,
/// and without one it says the honest half.
fn palette_entries_for(lang: Lang, available: bool) -> Vec<PaletteEntry> {
    palette_entries()
        .into_iter()
        .map(|entry| PaletteEntry {
            word: describe(entry.action, lang, available),
            ..entry
        })
        .collect()
}

/// The palette: `/` typed at the start of the field opens the list of
/// the commands, filtered as the user types.
///
/// The list is the commands the `>` spelling has — one table, not two —
/// and the field is where the words go: typing a letter narrows the
/// list by the name, `↑`/`↓` walk it, `Tab` completes the highlighted
/// name into the field and `Enter` runs it. A `/` that is not at the
/// start of the field is an ordinary character, because a path may
/// contain one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CommandPalette {
    /// Which row the highlight is on, into the filtered list.
    selected: usize,
}

impl CommandPalette {
    /// Whether the palette belongs on the screen for this field.
    ///
    /// The prefix is the rule and the caret is the other half: the list is
    /// about what the user is typing at the start of the line, so a `/`
    /// typed at the front of a field whose caret has walked behind it is
    /// not asking for the list — the user is editing, not choosing.
    fn wanted(input: &str, caret: usize) -> bool {
        input.starts_with(PALETTE_PREFIX) && caret == input.chars().count()
    }

    /// The word the user has typed after the `/`: the line's first word.
    ///
    /// The command is the line's first word, the same rule
    /// [`rgy_launcher::commands::command_for`] follows for `>`, so a
    /// space after the word is what tells the word from what follows.
    fn typed(input: &str) -> &str {
        input
            .strip_prefix(PALETTE_PREFIX)
            .unwrap_or(input)
            .split_whitespace()
            .next()
            .unwrap_or("")
    }

    /// The rows that match what is typed, in the table's order.
    ///
    /// The rule is the launcher's own completion rule
    /// ([`rgy_launcher::commands::completion`], over the same names), so
    /// `/set` lists `/settings` here exactly as `>set` completes to
    /// `>settings` there — and an empty word lists every command, which is
    /// the list a bare `/` opens.
    fn filtered(input: &str, entries: &[PaletteEntry]) -> Vec<PaletteEntry> {
        let word = CommandPalette::typed(input);
        entries
            .iter()
            .filter(|entry| word.is_empty() || entry.name.starts_with(word) || entry.name == word)
            .copied()
            .collect()
    }
}

/// The box that asks before the session ends.
///
/// Leaving is a thing the user does on purpose: a terminal that went away
/// on a `Ctrl+C` pressed by habit took the search with it. So both ways
/// out — `Ctrl+C` and a double `Esc` — open this box instead, and the box
/// says which answer it is on. The two answers are the only thing that
/// ends the session: `Enter` takes the lit one, `y` and `n` take theirs by
/// name, `←`/`→` move the light and `Esc` is the second answer.
///
/// **Never a trap.** The way out works with no mouse and no exotic keys:
/// plain letters and the arrows, the keys every terminal sends, and the
/// escape that opened the box stays a way to leave it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitAnswer {
    /// End the session, the way it always ended.
    Leave,
    /// Close the box and carry on: nothing changed.
    Stay,
}

/// What the exit box holds: which answer is lit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExitDialog {
    answer: ExitAnswer,
}

impl ExitDialog {
    /// The box as it opens: the answer that does **not** end the
    /// session is lit.
    ///
    /// The box exists because a key was pressed by habit; a box that lit
    /// "leave" would let a second habit — `Enter` — end the session the
    /// first habit was meant to spare. So `Enter` alone never leaves, and
    /// leaving is a key pressed on purpose.
    fn new() -> ExitDialog {
        ExitDialog {
            answer: ExitAnswer::Stay,
        }
    }

    /// The box answering the keys it takes.
    ///
    /// The keys are read in [`handle_key`], where the session's answer to
    /// them lives; this holds only the two facts the box is — which
    /// answer is lit, and which one `Enter` takes.
    fn with(self, answer: ExitAnswer) -> ExitDialog {
        ExitDialog { answer }
    }

    /// The answer `Enter` takes.
    fn taken(&self) -> ExitAnswer {
        self.answer
    }
}

/// The mark a row that is **not** starred carries in the same place.
///
/// Every row has a mark now, because a mark only the starred rows carry is
/// a mark there is nothing to click: the pointer needs a cell to press, and
/// a row with no mark in it has none. So the unstarred row carries a dim
/// middle dot — the same shape of mark, saying the same thing in the other
/// direction — and it takes **exactly** the cells the star takes, so the
/// row's own accounting does not move when a star is put on it or taken off.
///
/// It is one cell wide for the same reason the star is: a glyph whose width
/// depends on the terminal would put every row after it out.
const STAR_MARK_OFF: &str = "· ";

/// The column the star mark's own glyph is drawn in.
///
/// The mark is the glyph in column 0 and the space after it in column 1, and
/// only the glyph is the mark: a press on the space beside it is a press
/// beside the mark, the way a press on the name is.
const STAR_CELL: u16 = 0;

/// Restores the console on drop, so a panic or an early error still leaves a
/// usable terminal behind.
struct TerminalGuard;

impl TerminalGuard {
    /// Enter the raw mode and the alternate screen, painted with the
    /// background the frames are drawn on.
    ///
    /// The guard has no app to ask, so the background comes in the way the
    /// code already threads values: the caller hands over the palette's
    /// `bg`, and the whole alternate screen is painted with it so the ink
    /// colours read the way they do in the theme, whatever the host
    /// terminal's own is.
    fn enter(out: &mut impl Write, bg: Color) -> Result<Self, String> {
        term::enable_raw_mode().map_err(|e| format!("cannot enter raw mode: {e}"))?;
        // The guard exists from here on. If any screen write below fails, the
        // `?` drops it on the way out, so the terminal is restored even on an
        // early return — the case the guard exists for. Creating it only at
        // the end left the console in raw mode and the alternate screen when
        // a write to a broken stdout failed.
        let guard = TerminalGuard;
        let mut screen = term::Screen::new(&mut *out);
        screen
            .enter_alternate_screen()
            .and_then(|()| screen.enable_bracketed_paste())
            // The mouse is asked for here, for the life of the screen: a
            // terminal that is not asked reports nothing and scrolls its own
            // screen under the wheel instead.
            .and_then(|()| screen.enable_mouse_reporting())
            .and_then(|()| screen.hide())
            .and_then(|()| screen.background(bg))
            .and_then(|()| screen.clear_all())
            .and_then(|()| screen.flush())
            .map_err(|e| format!("cannot set up the screen: {e}"))?;
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut out = rgy_engine::console::stdout();
        let mut screen = term::Screen::new(&mut out);
        let _ = screen.reset_colour();
        let _ = screen.disable_bracketed_paste();
        // The mouse reporting goes before the screen does: a shell that
        // inherits it answers every click with escape sequences.
        let _ = screen.disable_mouse_reporting();
        let _ = screen.show();
        let _ = screen.leave_alternate_screen();
        let _ = screen.flush();
        let _ = term::disable_raw_mode();
    }
}

/// What a tab was showing when the user left it.
///
/// A tab is a different question, and the answer on screen is the answer to
/// the question the tab before it asked — so the rows a tab was showing, the
/// row that was selected and the place the list was scrolled to are kept
/// here and shown again when the tab is entered. The question is asked again
/// all the same: the answer that arrives replaces the rows, and it keeps the
/// selection on the same file when it is still there.
///
/// It is session state and nothing else: a tab's rows are not written to any
/// file, and a tab nobody has been on has none.
#[derive(Clone, Default)]
struct TabView {
    /// The rows the tab was showing.
    results: Vec<String>,
    /// The characters of each row the query matched.
    matched: Vec<Vec<u32>>,
    /// Whether each row is a cloud-backed entry.
    clouds: Vec<bool>,
    /// How many entries the answer held.
    total: usize,
    /// Whether that answer was a first phase, still to be refined.
    partial: bool,
    /// Which row was selected.
    selected: usize,
    /// The place the list was scrolled to.
    top: usize,
    /// Which layer answered.
    layer: Option<Layer>,
    /// What the answer had to say about itself.
    warnings: Vec<String>,
    /// Which machine answered the content layer.
    backend: Option<ContentBackend>,
    /// Whether the daemon that answered has a pack store.
    pack_store: bool,
    /// Whether the question carried a filter or a search term at all.
    filtered: bool,
    /// The question the rows answer.
    rows_query: Option<String>,
    /// Input field text remembered for this tab when `tabs.keep_query` is on.
    query: String,
    /// Caret byte offset remembered for this tab.
    caret: usize,
    /// Matched line numbers from content search (`0` when name-only).
    lines: Vec<u32>,
    /// Context snippets for each result row from content search.
    contexts: Vec<String>,
}

/// A snapshot of the TUI input field before an edit, for `Ctrl+Z` / `Ctrl+Y`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FieldSnapshot {
    input: String,
    caret: usize,
    anchor: Option<usize>,
}

const FIELD_UNDO_CAP: usize = 64;

struct App {
    /// The language the launcher speaks.
    ///
    /// The terminal is the launcher without a desktop, so it says the same
    /// words in the same language; the words are the launcher's, and the
    /// language is a byte the caller hands over.
    lang: Lang,
    /// The OS/environment fallback language used when `settings.language` is `None` (Auto).
    system_lang: Lang,
    /// The name the header carries.
    ///
    /// The terminal is one face of the launcher and the graphical window
    /// is the other, and the window's title says "rgxy", so the header
    /// says it too: two faces that carry two names are a launcher the
    /// user has to learn twice.
    ///
    /// The tool that keeps an index in its own process is a different
    /// program, and it says its own name.
    brand: Brand,
    /// The colours the frame is drawn in.
    ///
    /// The theme is the caller's the way the language is: the terminal is
    /// one face of the launcher and the theme is an answer every face
    /// gives. An entry point that names no theme stays with MIDNIGHT, the
    /// palette this interface was drawn in, so the default is today's
    /// colours byte for byte.
    palette: Palette,
    /// The name index + live overlay, the same searcher `searchctl` uses.
    /// Volume root, shown in the header.
    root: String,
    /// How many entries the index holds, when the source can say.
    ///
    /// `None` is "not known", and it is not zero: zero is a fact —
    /// "there is nothing here" — and a header that says "0" about an
    /// index of a thousand entries is a wrong fact. A source that cannot
    /// say how big its index is leaves the header saying that it does
    /// not know.
    indexed: Option<usize>,
    input: String,
    /// The other end of the selection, when there is one.
    ///
    /// A selection is two places and an order: the anchor is where it
    /// began and the caret is where it is now, read in either
    /// direction. The window has one too (`rgy_launcher::Query`); this
    /// interface keeps its own field, and both answer the same way.
    anchor: Option<usize>,
    /// Caret offset into `input`, counted in `char`s.
    caret: usize,
    /// Snapshots saved before edits, newest at the end.
    undo: Vec<FieldSnapshot>,
    /// Snapshots popped by [`App::undo`], cleared on any new edit.
    redo: Vec<FieldSnapshot>,
    /// Matching paths, best match first (already resolved from hits).
    results: Vec<String>,
    /// The characters of each result the query matched, so the row can show
    /// the span that earned the score.
    matched: Vec<Vec<u32>>,
    /// Whether each result is a cloud-backed placeholder or remote cloud mount.
    clouds: Vec<bool>,
    /// Content-match line numbers parallel to `results` (`0` for name-only hits).
    lines: Vec<u32>,
    /// Content-match context snippets parallel to `results`.
    contexts: Vec<String>,
    /// How many entries the last answer held.
    ///
    /// The matches the source sent — or, when the field asks for nothing,
    /// the whole index the browse view shows. It is not the number of
    /// matches before a cap: the cap is the answer.
    total: usize,
    /// Whether the rows on screen are a **first phase**: the source said the
    /// answer is partial and that a later answer for the same question will
    /// refine it.
    ///
    /// It changes two things, and both are the same rule — a partial answer
    /// is not an answer yet. An empty first phase is not "no result": the
    /// second phase may still find the file, and a screen that says the file
    /// does not exist while it is still being read is the one lie this face
    /// cannot afford. And the count is not claimed either: a number that is
    /// about to be replaced is a number nobody should read.
    partial: bool,
    /// Which layer answered the last question: the names, or the content.
    ///
    /// `None` when nothing has answered: the layer of an answer that never
    /// came is a layer the user did not ask about.
    layer: Option<Layer>,
    /// What the last answer had to say about itself.
    ///
    /// The daemon's own words: the answer stops at the limit, the content
    /// layer could not read a file. The window says them in the line under
    /// the field, and the terminal says them in the footer.
    warnings: Vec<String>,
    /// Which machine answered the content layer's last question.
    ///
    /// The daemon, whose index is warm, or the `rgx` binary the launcher
    /// runs when the daemon is not there. The window names it in the line
    /// under the field, and the terminal names it in the footer.
    ///
    /// `None` when nothing has answered, or when the answer came from the
    /// name layer: the backend is the content layer's.
    backend: Option<ContentBackend>,
    /// Whether the daemon that answered has a pack store.
    ///
    /// The daemon's own fact, said beside the backend: the machine behind
    /// the answer carries a content store of its own. The window says the
    /// mark, and the terminal's footer is that line.
    pack_store: bool,
    /// Whether the query carries any filter or search term at all.
    ///
    /// It decides the **browse view**: an empty question is not a question
    /// (the window's rule, and the product's), so the list shows what the
    /// index holds instead of an answer to a question nobody asked.
    filtered: bool,
    selected: usize,
    top: usize,
    page: usize,
    /// The screen row the list's first row was last drawn at.
    ///
    /// A click is read against the frame that is on the screen, and this is
    /// the frame's own measurement rather than a second copy of the layout
    /// [`App::draw`] computes: a click that recomputed the header and the
    /// strip would be a click that drifts the moment the frame changes.
    list_row: usize,
    /// Whether the list itself was on screen in the last frame.
    ///
    /// False when a panel is drawn over it, and false for an empty list:
    /// there is no row under the pointer then, whatever cell it pressed.
    list_drawn: bool,
    /// What is on screen now, one rendered row per line, so a frame only
    /// repaints what changed (see [`App::paint`]).
    painted: Vec<String>,
    /// The width `painted` was rendered at. A resize invalidates every row.
    painted_width: usize,
    /// Per-keystroke search latency: cold `first` kept out of the window,
    /// which reports nearest-rank p50/p90 and the sparkline.
    meter: LatencyMeter,
    /// Where the answers come from, when they come from somewhere else.
    ///
    /// `None` is the index in this process, which is what the UI has
    /// always done. `Some` is a source the caller owns — the daemon, for
    /// the launcher — and then the index in this process is not built at
    /// all, which is the whole point: the answers are already there.
    source: Option<Box<dyn rgy_launcher::Source>>,
    /// The index in this process, when there is one.
    live: Option<Live>,
    /// What a command had to say, drawn over the results.
    ///
    /// The window shows the preview and the menu as panels over the
    /// list; the terminal's answer is the same shape, because a command
    /// that does something and says nothing is a launcher the user
    /// cannot tell from a frozen one.
    notice: Option<Notice>,
    /// The preview's worker: the read happens off the thread that draws.
    ///
    /// The file may be on a share that is not there, and the read blocks
    /// for the SMB timeout — so the read is the machine's work and it
    /// happens on a thread of its own. One thread and one job at a time:
    /// a terminal that froze while it waited was a terminal that looked
    /// broken.
    previewer: Previewer,
    /// The file the panel is waiting for.
    ///
    /// The answer that comes for another file is dropped: the user asked
    /// for another preview in the meantime, and the answer to the older
    /// one is about a file that is not on the screen.
    previewing: Option<String>,
    /// What the panel said when the daemon's start began.
    ///
    /// The last word belongs to the panel that is on the screen: an answer
    /// that arrived after the user opened the menu is an answer to a
    /// question that is no longer being asked. Empty when nothing is
    /// starting.
    daemon_said: String,
    /// The machine behind the launcher's actions.
    ///
    /// [`NoRunner`] keeps the old, honest notices; a real runner — the
    /// window's own platform actions, wired by `rgxy` — really opens
    /// files, folders and the clipboard, reads the clipboard and carries
    /// the settings store.
    runner: Box<dyn Runner>,
    /// The settings the editable panel reads and writes.
    settings: Settings,
    /// The tabs: presets of the engine's own filters, one of them active.
    ///
    /// The settings hold the file's tabs and this is the session's: the
    /// panel edits the settings and the model is refreshed from them, while
    /// a switch moves the active tab here and is never written down. The
    /// active tab's filters join what the user types, so the question the
    /// source is asked is the preset and the field together
    /// ([`rgy_launcher::tabs::compose`]).
    tabs: Tabs,
    /// What each tab was showing when the user left it, keyed by the tab's
    /// own id ([`Tabs::id_at`]).
    views: std::collections::HashMap<u64, TabView>,
    /// Recently closed tabs `(original_index, tab)` for browser-style `Ctrl+Shift+T` reopen.
    closed_tabs: Vec<(usize, rgy_launcher::tabs::Tab)>,
    /// The file a restored tab had selected.
    ///
    /// The question is asked again when a tab is entered, and the answer
    /// replaces the rows the tab was left with: this is the file the
    /// selection was on, so the answer keeps the selection on it when it is
    /// still there. It is consumed by the next answer.
    keep_selected: Option<String>,
    /// The keys a hand-edited file holds, which the panel does not step.
    held: Overrides,
    /// The interactive actions menu, when it is open.
    action_menu: Option<ActionMenu>,
    /// Target path captured when executing an action from `action_menu`.
    menu_path: Option<String>,
    /// Last drawn list width in cells (used to bound split-pane mouse hits).
    list_width: usize,
    /// Suppress reopening `CommandPalette` right after `pop_directory_query` reaches `"/"`.
    suppress_root_palette: bool,
    /// The selected row of the settings panel, when it is open.
    settings_panel: Option<usize>,
    /// Two-step confirmation guard for `Setting::IndexDelete`.
    confirm_delete: bool,
    /// Two-step confirmation guard for `Setting::Defaults`.
    confirm_defaults: bool,
    /// Two-step confirmation guard for `Setting::Import`.
    confirm_import: bool,
    /// Scroll offset when the `F1` help panel is open.
    help_scroll: Option<usize>,
    /// Interactive live-preview theme picker opened by `>theme` / `/theme`.
    theme_picker: Option<ThemePicker>,
    /// Screen row where the tab strip was drawn in the last frame, if visible.
    tab_row: Option<usize>,
    /// Column spans `[start, end)` and tab indices in the last drawn tab strip.
    tab_spans: Vec<(u16, u16, usize)>,
    /// Last left-click row index and timestamp for double-click detection.
    last_click: Option<(usize, Instant)>,
    /// The command palette, when it is open.
    ///
    /// It is open when the field starts with `/` and its caret is at the
    /// end of what is typed ([`CommandPalette::wanted`]): the palette has
    /// no state of its own beyond the highlight, because the field is
    /// where the words go and is where they are read from.
    commands: Option<CommandPalette>,
    /// The box that asks before the session ends, when it is open.
    ///
    /// `Ctrl+C` and a double `Esc` open it instead of leaving; only its
    /// answers end the session, and `Esc` is the one that does not.
    exit: Option<ExitDialog>,
    /// When the last bare `Esc` was pressed, for the double `Esc`.
    ///
    /// `Esc` closes a panel before it does anything else, so a bare `Esc`
    /// does not leave: it opens the box by habit (**never trap**), and two
    /// of them in a row open it here. The first press opens the box and
    /// this stamp is what a second press within [`ESCAPE_WINDOW`] is
    /// compared with, so the pair works with the box already gone.
    escaped: Option<Instant>,
    /// The dialog that creates a tab, when it is open.
    ///
    /// The state is the model's ([`rgy_launcher::newtab::NewTab`]) and this
    /// is the terminal's own: the terminal has an `App` of its own and does
    /// not use the launcher's, so it holds a dialog of its own and asks the
    /// model the same questions the window asks — the two faces suggest the
    /// same filters and make the same tab out of the same words. `Ctrl+N`
    /// opens it, and only where the strip of tabs is drawn: the window's
    /// `+` lives in the strip, so a terminal with one tab has no `+`.
    new_tab: Option<NewTab>,
    /// The action the panel is waiting for a key for.
    ///
    /// The capture: the panel holds the keyboard for the key that will
    /// be the action's, and a key the launcher does not know is refused
    /// with a sentence — a key that does nothing and says nothing is a
    /// key the user presses again.
    capturing: Option<Binding>,
    /// The tab row the panel is editing in place, when it is editing one.
    ///
    /// A tab's name and its filters are **text**: there is nothing to step,
    /// so the step of the row opens the value for editing and `Enter` writes
    /// it through the settings' own `set`.
    editing: Option<TabEdit>,
    /// The queries the user used before, and the walk through them.
    ///
    /// The list and the walk are the model's ([`Queries`]): the terminal
    /// asks the machine for the file and keeps the walk here, the way the
    /// window does. A terminal with no machine has no file and no history,
    /// and the keys that walk it do nothing.
    queries: Queries,
    /// The question the rows on the screen answer.
    ///
    /// It is not always the field's own text: a command line (`>open`)
    /// keeps the rows of the query before it, and the query that is
    /// remembered is the one the opened result came from.
    rows_query: Option<String>,
    /// The model's launcher state, for the two things it owns.
    ///
    /// The terminal has an `App` of its own and keeps its own rows, so it
    /// does not use the launcher's for the field, the list or the tabs. Two
    /// things are the model's all the same, and both are asked here rather
    /// than answered a second way in this face: the settings panel's
    /// **advanced mode** ([`rgy_launcher::App::advanced`], which decides
    /// which rows [`Settings::rows_with`] hands out) and the **star mark**
    /// on a row ([`rgy_launcher::App::toggle_star`], which is the model's
    /// decision about a file and says which way it went).
    ///
    /// The rows are handed over when a star is asked for
    /// ([`App::sync_model`]), so the model's list and this face's list
    /// cannot drift: the mark is computed on the rows that are on the
    /// screen, at the moment the key asks for them.
    app: rgy_launcher::App,
    /// The files the user starred.
    ///
    /// The set and what a star does to the order are the model's
    /// ([`rgy_launcher::Stars`]); the file it lives in is the machine's
    /// ([`Runner::stars`], [`Runner::save_stars`]). A starred result the
    /// source returned comes first, and a starred file the question did not
    /// match is not in the answer at all — a search is a search.
    stars: rgy_launcher::Stars,
    /// Whether side-by-side split preview is active (`width >= 100`).
    split_preview: bool,
    /// The width of the last frame drawn: the split's minimum is the
    /// frame's, and a key that asks for the split on a narrow terminal
    /// is told so instead of flipping a flag the picture refuses.
    last_width: usize,
    /// Cached `(path, Preview)` rendered in the split pane.
    split_data: Option<(String, rgy_launcher::Preview)>,
    /// Path currently queued for background split preview refresh.
    previewing_split: Option<String>,
    /// Full path associated with the active overlay preview notice.
    preview_path: Option<String>,
    /// Live inline calculator evaluation result when input begins with `=`.
    calc_result: Option<CalcResult>,
    /// Multi-selected paths for batch copy/star actions.
    marked: Vec<String>,
    /// Cached metadata footer label `(selected_path, lang_csv, computed_at, formatted)`.
    meta_cache: std::cell::RefCell<Option<MetaCacheEntry>>,
    /// Preview target line paired with `previewing` so two lines in the same file are distinct.
    previewing_line: u32,
    /// Pending foreground terminal editor path to run while raw/alt screen is suspended.
    pending_editor: Option<String>,
    /// Target path whose content copy job is running on `Previewer`.
    copying_content: Option<String>,
    /// Metadata request key currently queued or last requested `(path, lang_key)`.
    meta_requested: Option<(String, String)>,
}

type MetaCacheEntry = (String, String, std::time::Instant, Option<String>);

/// What a key press did to the app.
#[derive(PartialEq, Debug)]
enum Action {
    None,
    Moved,
    Edited,
    Quit,
    /// Do one of the launcher's actions to the selected result.
    Run(LauncherAction),
    /// Print the selected path and end the session — the picker contract.
    /// `Enter` on a result still does this; an action from the menu or a
    /// command does not.
    Choose,
    /// The line names a command that does not exist.
    Unknown,
}

/// Why the session ended.
#[derive(PartialEq, Debug)]
enum Outcome {
    /// Still running.
    None,
    /// The user quit.
    Quit,
    /// A result was chosen: its path is printed after the screen is
    /// restored.
    Chosen,
    /// The terminal changed size: draw the frame again at the new size.
    /// This is a repaint, not a key — it chooses no path and quits nothing.
    Repaint,
}

/// What a command has to say.
///
/// The window shows the preview and the menu as panels over the results,
/// and the terminal's answer is the same shape: the outcome of the
/// command is where the results were, and `Escape` takes it away.
///
/// The terminal cannot do what the window does — it has no window to open
/// a file in and owns no clipboard — so every line here says what was
/// really done.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Notice {
    /// The first line: what the notice is about.
    title: String,
    /// The lines under it.
    lines: Vec<String>,
    /// Rich scrollable preview payload when displaying a file preview.
    preview: Option<rgy_launcher::Preview>,
}

/// The interactive menu of actions for one result.
///
/// The window offers the actions of the selected row as a menu; the
/// terminal used to show them as a static legend. With a machine behind
/// it the list is a real one: the arrows move a highlight and `Enter`
/// runs the highlighted action on the path the menu was opened for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActionMenu {
    /// The path whose actions are listed.
    path: String,
    /// The actions offered for that path, in the launcher's order.
    actions: Vec<LauncherAction>,
    /// Which action the highlight is on.
    selected: usize,
}

/// A tab's row, while the panel is editing it in place.
///
/// The two tab rows — the name and the filters — are text, and a step has
/// nothing to step: so the step of the row opens the value, the keys that
/// follow are the field's, `Enter` writes what they made through the
/// settings' own `set` and `Escape` leaves the value as it was.
#[derive(Debug, Clone)]
struct TabEdit {
    /// Which row: a tab's name, or its filters.
    setting: Setting,
    /// Query editor backing this row.
    query: rgy_launcher::Query,
    /// Whether the next character **replaces** the value instead of joining
    /// it.
    ///
    /// The row opens holding what it had, and the first thing a user types
    /// after opening it is nearly always the value they meant instead: a
    /// field that appended to the old text would make them delete it
    /// character by character first.
    fresh: bool,
}

impl Notice {
    /// Nothing to act on: the command had no result to work on.
    ///
    /// The words are the vocabulary's: the terminal says every sentence the
    /// window says in the language the launcher read once at start-up, and
    /// a panel written in English inside a Portuguese launcher is a panel
    /// the user has to read twice.
    fn nothing(lang: Lang) -> Notice {
        let text = Text::for_lang(lang);
        Notice {
            title: text.notice_nothing.to_string(),
            lines: vec![text.no_result_selected.to_string()],
            preview: None,
        }
    }

    /// The folder that holds the selected path.
    ///
    /// The window opens it; the terminal has no file manager to open it
    /// with, so it says which folder that is and leaves it there.
    fn folder(path: &str, lang: Lang) -> Notice {
        let text = Text::for_lang(lang);
        Notice {
            title: text.notice_folder_title.to_string(),
            lines: vec![text.notice_folder.to_string(), parent_of(path).to_string()],
            preview: None,
        }
    }

    /// The path, for the user to copy.
    ///
    /// The window puts it on the clipboard; the terminal owns no
    /// clipboard, so it prints the path and says that is what it did.
    fn copy(path: &str, lang: Lang) -> Notice {
        let text = Text::for_lang(lang);
        Notice {
            title: text.notice_copy_title.to_string(),
            lines: vec![text.notice_copy.to_string(), path.to_string()],
            preview: None,
        }
    }

    /// The preview that is being read.
    ///
    /// The read is the machine's work and it is not done yet, so the panel
    /// says so instead of showing nothing: a panel that is empty looks
    /// like a bug.
    fn preview_pending(path: &str, lang: Lang) -> Notice {
        let preview = preview::pending(path, lang);
        let title = preview.title;
        Notice {
            title: rgy_launcher::text::fill(Text::for_lang(lang).notice_preview_title, &[&title]),
            lines: preview.lines,
            preview: None,
        }
    }

    /// The preview that is ready.
    fn preview_ready(preview: rgy_launcher::Preview, lang: Lang) -> Notice {
        let title = preview.title.clone();
        Notice {
            title: rgy_launcher::text::fill(Text::for_lang(lang).notice_preview_title, &[&title]),
            lines: preview.lines.clone(),
            preview: Some(preview),
        }
    }

    /// The outcome of an action the machine really carried out.
    ///
    /// The title names what was attempted and the line says what the
    /// machine did (or why it refused). An empty line is a panel with
    /// only a title, which is the honest shape of "nothing to report".
    fn outcome(title: &str, line: String) -> Notice {
        Notice {
            title: title.to_string(),
            lines: if line.is_empty() { vec![] } else { vec![line] },
            preview: None,
        }
    }

    /// The actions of the launcher, with the key that does each one, and
    /// the keys the field answers to.
    ///
    /// What each action does is the vocabulary's own word, and the word
    /// follows the machine: with a runner behind it the terminal says the
    /// window's labels and advertises the window's keys, and without one
    /// it keeps the honest older words and the keys a terminal can send.
    ///
    /// The field's own keys are here too — the ones the user bound and
    /// the ones the platform owns — because a key the user cannot find is
    /// a key the user does not press. The window's help panel lists the
    /// same map, and the words are the model's.
    fn menu(lang: Lang, available: bool, bindings: &Bindings) -> Notice {
        let text = Text::for_lang(lang);
        let name_width = rgy_launcher::COMMANDS
            .iter()
            .map(|c| c.name.len() + 1)
            .max()
            .unwrap_or(10)
            + 1;
        let key_width = 14usize;
        let mut lines = rgy_launcher::COMMANDS
            .iter()
            .map(|command| {
                let name = format!(">{}", command.name);
                let key = shortcut(command.action, available);
                format!(
                    "{name:<name_width$}{key:<key_width$}{}",
                    describe(command.action, lang, available)
                )
            })
            .collect::<Vec<String>>();
        // The field's keys: the user's own shortcuts, and the ones the
        // platform owns. A key with nothing bound to it is not named: a
        // key that does nothing is not one of them.
        for (keys, word) in field_keys(bindings, lang) {
            // The same two columns as the commands' rows, so the two
            // groups read as one list: the name column is empty here, the
            // key column holds the key.
            lines.push(format!("{:name_width$}{keys:key_width$}{word}", ""));
        }
        Notice {
            title: text.notice_keys.to_string(),
            lines,
            preview: None,
        }
    }

    /// The line names a command that does not exist.
    ///
    /// The sentence is the launcher's own: the two faces say the same
    /// thing about the same mistake, in the same language.
    fn unknown(text: &str, lang: Lang) -> Notice {
        Notice {
            title: Text::for_lang(lang).notice_unknown_command.to_string(),
            lines: vec![rgy_launcher::commands::unknown(text, lang)],
            preview: None,
        }
    }

    /// The panel's rows, wrapped to the width.
    ///
    /// The notice is not the app's, so the palette comes in the way the
    /// code already threads values: the caller hands over the colours the
    /// frame is drawn in.
    ///
    /// The text is made safe before it is painted: a notice can carry a
    /// path and a preview's own lines, and both come from the disk.
    fn rows_with(
        &self,
        width: usize,
        palette: &Palette,
        ext: Option<&str>,
        query: Option<&str>,
    ) -> Vec<String> {
        let mut out = vec![
            term::safe_text(&self.title)
                .with(palette.ink)
                .bold()
                .to_string(),
        ];
        if let Some(p) = &self.preview {
            let above_header =
                p.start_line > 1 && p.lines.first().is_some_and(|l| l.starts_with('…'));
            let numbered_start = p.start_line > 0;
            let gutter_w = (p.start_line as usize + p.lines.len())
                .to_string()
                .len()
                .max(3);
            for (idx, line) in p.lines.iter().enumerate().skip(p.scroll) {
                let safe = term::safe_text(line);
                let line_num = if numbered_start {
                    if idx == 0 && above_header {
                        None
                    } else {
                        Some(p.start_line + (idx - usize::from(above_header)) as u32)
                    }
                } else {
                    Some(idx as u32 + 1)
                };
                let is_match = line_num.is_some() && p.highlight_line == line_num;
                let gutter = if !numbered_start {
                    String::new()
                } else if idx == 0 && above_header {
                    format!("{:gutter_w$}  ", "")
                } else {
                    let ln = line_num.unwrap_or(0);
                    format!("{ln:>gutter_w$}  ")
                };
                if is_match {
                    let formatted = format!("{gutter}{safe}");
                    for piece in wrap(&formatted, width) {
                        out.push(piece.with(palette.accent).bold().reverse().to_string());
                    }
                } else if idx == 0 && above_header {
                    let formatted = format!("{gutter}{safe}");
                    for piece in wrap(&formatted, width) {
                        out.push(piece.with(palette.dim).to_string());
                    }
                } else {
                    let gutter_len = gutter.chars().count();
                    let body_room = width.saturating_sub(gutter_len).max(1);
                    let clipped = elide_head(&safe, body_room);
                    let highlighted = render_highlighted_preview(&clipped, ext, query, palette);
                    let gutter_styled = if gutter.is_empty() {
                        String::new()
                    } else {
                        gutter.as_str().with(palette.dim).to_string()
                    };
                    out.push(format!("{gutter_styled}{highlighted}"));
                }
            }
            return out;
        }
        out.extend(self.body(width, palette));
        out
    }

    /// The notice's lines, wrapped to the width.
    ///
    /// The title is left out: a panel that carries the notice has a title
    /// of its own, and two titles over one sentence is a title too many.
    fn body(&self, width: usize, palette: &Palette) -> Vec<String> {
        let mut out = Vec::new();
        for line in &self.lines {
            for piece in wrap(&term::safe_text(line), width) {
                out.push(piece.with(palette.ink).to_string());
            }
        }
        out
    }
}

/// The keys the field answers to, with what each of them does.
///
/// The order is the window's help panel's: the platform's own keys first,
/// then the ones the user bound — and the words are the model's, so the
/// two faces say the same thing about the same key. A shortcut with
/// nothing bound to it is not named: a key that does nothing is not one
/// of them.
fn field_keys(bindings: &Bindings, lang: Lang) -> Vec<(String, &'static str)> {
    let text = Text::for_lang(lang);
    let mut out = vec![
        ("↑ ↓".to_string(), text.help_move),
        ("PgUp/PgDn".to_string(), text.help_page),
        ("← → Home End".to_string(), text.help_caret),
        ("Delete".to_string(), text.help_delete_forward),
        ("Tab".to_string(), text.help_tab),
        ("Alt+1–9".to_string(), text.help_quick_open),
        ("Ctrl+,".to_string(), text.help_settings),
        ("Ctrl+X".to_string(), text.help_cut),
        ("Ctrl+Z / Ctrl+Y".to_string(), text.help_undo_redo),
        ("Ctrl+Shift+← →".to_string(), text.help_word_select),
        ("Ctrl+Space / Shift+↑ ↓".to_string(), text.help_mark),
        (
            "Ctrl+Shift+C".to_string(),
            rgy_launcher::Action::CopyFolder.label(lang),
        ),
        ("Ctrl+C".to_string(), text.notice_quit),
        ("F1".to_string(), text.help_close),
        ("Esc".to_string(), text.notice_close_panel),
    ];
    // Paste is the platform's: the Windows console hands Ctrl+V to the
    // launcher, a POSIX terminal pastes with its own key and the bytes
    // arrive as text. A legend that names a key the terminal cannot
    // deliver teaches a key that does nothing.
    #[cfg(windows)]
    out.insert(7, ("Ctrl+V".to_string(), text.help_paste));
    #[cfg(not(windows))]
    out.insert(7, ("Ctrl+Shift+V".to_string(), text.help_paste_unix));
    for binding in Binding::ALL {
        let keys = bindings.shortcuts_of(*binding);
        if keys.is_empty() {
            continue;
        }
        let spelled = keys
            .iter()
            .map(|shortcut| shortcut.spelled())
            .collect::<Vec<&str>>()
            .join(" ");
        out.push((spelled, rgy_launcher::text::help_word(*binding, lang)));
    }
    out
}

/// Live-preview theme switcher panel opened by `>theme` / `/theme`.
#[derive(Debug, Clone)]
struct ThemePicker {
    /// Theme template before the picker opened, restored on `Esc`.
    original: String,
    /// Highlighted theme index in `names`.
    selected: usize,
    /// Filtered or full list of theme names.
    names: Vec<String>,
}

/// What each action does, in the words the two faces share.
///
/// With a machine behind it the terminal does what the window does, so
/// it says the window's own label for the action. Without one it keeps
/// the terminal's older words, which say the honest half — the path it
/// prints, the folder it names, the path it cannot copy.
fn describe(action: LauncherAction, lang: Lang, available: bool) -> &'static str {
    if available {
        return action.label(lang);
    }
    let text = Text::for_lang(lang);
    match action {
        LauncherAction::Open => text.terminal_open,
        LauncherAction::OpenFolder => text.terminal_open_folder,
        LauncherAction::OpenEditor => text.open_editor,
        LauncherAction::OpenTerminal => text.open_terminal,
        LauncherAction::CopyPath => text.terminal_copy_path,
        LauncherAction::CopyName => text.copy_name,
        LauncherAction::CopyFolder => text.copy_folder,
        LauncherAction::CopyContent => text.copy_content,
        LauncherAction::Preview => text.terminal_preview,
        LauncherAction::SaveTab => text.action_save_tab,
        LauncherAction::NewTab => text.action_new_tab,
        LauncherAction::EditTab => text.action_edit_tab,
        LauncherAction::DuplicateTab => text.action_dup_tab,
        LauncherAction::ReopenTab => text.action_reopen_tab,
        LauncherAction::PinTab => text.action_pin_tab,
        LauncherAction::CloseOtherTabs => text.action_close_other_tabs,
        LauncherAction::ToggleMode => text.action_toggle_mode,
        LauncherAction::ToggleSplit => text.action_toggle_split,
        LauncherAction::Menu => text.terminal_menu,
        LauncherAction::Settings => text.terminal_settings,
        LauncherAction::StartDaemon => text.notice_daemon,
        LauncherAction::Stars => text.action_stars,
        LauncherAction::Theme => text.terminal_theme,
        LauncherAction::Ignore => text.action_ignore,
        LauncherAction::Vision => text.terminal_vision,
        LauncherAction::AdaptBackdrop => text.terminal_adapt_backdrop,
    }
}

/// The key that does the action in the terminal, and the command where
/// there is no key.
///
/// With a machine behind it the terminal advertises the window's keys:
/// `Enter` is the picker's answer now, so opening a file is `Ctrl+O`, and
/// the settings are `Ctrl+S`. Without one it keeps the older, honest
/// list — described below — where a menu that sent the user to a key the
/// terminal cannot send would be a menu that lies.
///
/// The launcher's menu says `Ctrl+C` for the copy; in a terminal that
/// key quits, and a menu that sends the user to the wrong key is a menu
/// that lies. The copy is the `>copy` command there.
///
/// The folder is the same kind of lie for a different reason. `Shift+Enter`
/// is a key only where the terminal reports Shift on Enter: the Windows
/// console does, but in the raw mode a POSIX terminal is put in, Shift+Enter
/// arrives as the same carriage return as Enter (the extended keyboard
/// protocols are not enabled, and this backend does not decode their
/// sequences), so a menu that advertised it there would send the user to a
/// key that cannot arrive. The `>folder` command is how the terminal opens
/// the folder everywhere — and the handler for the Shift modifier stays,
/// because a backend that reported it would not need the menu to change.
fn shortcut(action: LauncherAction, available: bool) -> &'static str {
    if available {
        return match action {
            LauncherAction::Open => "Ctrl+O",
            LauncherAction::OpenFolder => ">folder",
            LauncherAction::OpenTerminal => "Ctrl+Alt+T",
            LauncherAction::OpenEditor => "Ctrl+E / >edit",
            LauncherAction::CopyPath => ">copy",
            LauncherAction::CopyName => "Ctrl+Alt+C",
            LauncherAction::CopyFolder => "Ctrl+Shift+C",
            LauncherAction::CopyContent => ">copy-content",
            LauncherAction::Preview => "Ctrl+P",
            LauncherAction::SaveTab => ">save-tab",
            LauncherAction::NewTab => "Ctrl+N",
            LauncherAction::EditTab => ">edit-tab",
            LauncherAction::DuplicateTab => ">dup-tab",
            LauncherAction::ReopenTab => "Ctrl+Shift+T",
            LauncherAction::PinTab => ">pin-tab",
            LauncherAction::CloseOtherTabs => ">close-other-tabs",
            LauncherAction::ToggleMode => "Alt+M",
            LauncherAction::ToggleSplit => "Alt+P",
            LauncherAction::Menu => "Ctrl+K",
            LauncherAction::Settings => "Ctrl+, / Ctrl+S",
            LauncherAction::StartDaemon => ">daemon",
            LauncherAction::Stars => ">stars",
            LauncherAction::Theme => ">theme",
            LauncherAction::Ignore => ">ignore",
            LauncherAction::Vision => ">vision",
            LauncherAction::AdaptBackdrop => ">adapt",
        };
    }
    match action {
        LauncherAction::Open => "Enter",
        LauncherAction::OpenFolder => ">folder",
        LauncherAction::OpenEditor => ">edit",
        LauncherAction::OpenTerminal => ">terminal",
        LauncherAction::CopyPath => ">copy",
        LauncherAction::CopyName => ">copy-name",
        LauncherAction::CopyFolder => ">copy-folder",
        LauncherAction::CopyContent => ">copy-content",
        LauncherAction::Preview => "Ctrl+P",
        LauncherAction::SaveTab => ">save-tab",
        LauncherAction::NewTab => "Ctrl+N",
        LauncherAction::EditTab => ">edit-tab",
        LauncherAction::DuplicateTab => ">dup-tab",
        LauncherAction::ReopenTab => "Ctrl+Shift+T",
        LauncherAction::PinTab => ">pin-tab",
        LauncherAction::CloseOtherTabs => ">close-other-tabs",
        LauncherAction::ToggleMode => "Alt+M",
        LauncherAction::ToggleSplit => "Alt+P",
        LauncherAction::Menu => "Ctrl+K",
        LauncherAction::Settings => "Ctrl+, / >settings",
        LauncherAction::StartDaemon => ">daemon",
        LauncherAction::Stars => ">stars",
        LauncherAction::Theme => ">theme",
        LauncherAction::Ignore => ">ignore",
        LauncherAction::Vision => ">vision",
        LauncherAction::AdaptBackdrop => ">adapt",
    }
}

/// The sentence the in-process path says when a tab's preset could not be
/// applied.
///
/// The filters of a tab are the **engine's** own syntax, and the index in
/// this process is read by [`Alternatives`], which is not the engine's
/// parser: a preset cannot be handed to it. The answer is to the typed words
/// alone, and an answer that ignored the preset without saying so would be an
/// answer to another question. The words are the terminal's own, in the
/// language the launcher speaks.
fn tab_filters_not_applied(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "os filtros da aba precisam do daemon: este índice não os aplica",
        _ => "the tab's filters need the daemon: this index cannot apply them",
    }
}

/// The preview's worker: the read happens off the thread that draws.
///
/// One thread and one job at a time. The file may be on a share that is
/// not there, and the read blocks for the SMB timeout — so the read is the
/// machine's work, and a terminal that froze while it waited was a
/// terminal that looked broken.
enum PreviewJob {
    Preview { path: String, lang: Lang, line: u32 },
    CopyContent { path: String, lang: Lang },
    Meta { path: String, lang_key: String },
}

enum PreviewDone {
    Preview {
        path: String,
        line: u32,
        preview: rgy_launcher::Preview,
    },
    CopyContent {
        path: String,
        body: Option<String>,
        error: Option<String>,
    },
    Meta {
        path: String,
        lang_key: String,
        label: Option<String>,
    },
}

struct Previewer {
    /// The jobs, and where the answers come back.
    jobs: std::sync::mpsc::Sender<PreviewJob>,
    done: std::sync::mpsc::Receiver<PreviewDone>,
}

impl Previewer {
    /// The worker, and the thread that reads on it.
    fn new() -> Self {
        let (jobs, incoming) = std::sync::mpsc::channel::<PreviewJob>();
        let (done, answers) = std::sync::mpsc::channel::<PreviewDone>();
        std::thread::spawn(move || {
            let mut copy_queue: Vec<(String, Lang)> = Vec::new();
            while let Ok(first) = incoming.recv() {
                let mut latest_preview: Option<(String, Lang, u32)> = None;
                let mut latest_meta: Option<(String, String)> = None;
                let push_job =
                    |job: PreviewJob,
                     lp: &mut Option<(String, Lang, u32)>,
                     lm: &mut Option<(String, String)>,
                     cq: &mut Vec<(String, Lang)>| match job {
                        PreviewJob::Preview { path, lang, line } => *lp = Some((path, lang, line)),
                        PreviewJob::Meta { path, lang_key } => *lm = Some((path, lang_key)),
                        PreviewJob::CopyContent { path, lang } => cq.push((path, lang)),
                    };
                push_job(
                    first,
                    &mut latest_preview,
                    &mut latest_meta,
                    &mut copy_queue,
                );
                while let Ok(newer) = incoming.try_recv() {
                    push_job(
                        newer,
                        &mut latest_preview,
                        &mut latest_meta,
                        &mut copy_queue,
                    );
                }
                for (path, lang) in copy_queue.drain(..) {
                    let preview = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        preview::of(&path, lang, 0)
                    }));
                    let msg = match preview {
                        Ok(p) if p.start_line == 0 => PreviewDone::CopyContent {
                            path,
                            body: None,
                            error: Some(p.lines.join("\n")),
                        },
                        Ok(p) => PreviewDone::CopyContent {
                            path,
                            body: Some(p.lines.join("\n")),
                            error: None,
                        },
                        Err(_) => PreviewDone::CopyContent {
                            path,
                            body: None,
                            error: Some(
                                Text::for_lang(lang)
                                    .file_not_read
                                    .replace("{e}", "preview panicked"),
                            ),
                        },
                    };
                    if done.send(msg).is_err() {
                        return;
                    }
                }
                if let Some((path, lang, line)) = latest_preview {
                    let preview = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        preview::of(&path, lang, line)
                    }))
                    .unwrap_or_else(|_| rgy_launcher::Preview {
                        title: name_of(&path).to_string(),
                        lines: vec![
                            Text::for_lang(lang)
                                .file_not_read
                                .replace("{e}", "preview panicked"),
                        ],
                        ..rgy_launcher::Preview::default()
                    });
                    if done
                        .send(PreviewDone::Preview {
                            path,
                            line,
                            preview,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                if let Some((path, lang_key)) = latest_meta {
                    let meta = std::fs::metadata(&path).ok();
                    let size = meta.as_ref().filter(|m| m.is_file()).map(|m| m.len());
                    let age = meta
                        .as_ref()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.elapsed().ok())
                        .map(|d| d.as_secs());
                    let ext = std::path::Path::new(&path)
                        .extension()
                        .and_then(|e| e.to_str());
                    let lang_arg = (!lang_key.is_empty()).then_some(lang_key.as_str());
                    let formatted = rgy_launcher::App::format_item_meta(size, age, ext, lang_arg);
                    let label = (!formatted.is_empty()).then(|| term::safe_text(&formatted));
                    if done
                        .send(PreviewDone::Meta {
                            path,
                            lang_key,
                            label,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
        });
        Previewer {
            jobs,
            done: answers,
        }
    }

    /// Ask for the preview of a file.
    fn ask(&self, path: &str, lang: Lang, line: u32) {
        let _ = self.jobs.send(PreviewJob::Preview {
            path: path.to_string(),
            lang,
            line,
        });
    }

    /// Ask for a file's content to be read off-thread for clipboard copy.
    fn ask_copy_content(&self, path: &str, lang: Lang) {
        let _ = self.jobs.send(PreviewJob::CopyContent {
            path: path.to_string(),
            lang,
        });
    }

    /// Ask for file metadata off-thread for the footer label.
    fn ask_meta(&self, path: &str, lang_key: &str) {
        let _ = self.jobs.send(PreviewJob::Meta {
            path: path.to_string(),
            lang_key: lang_key.to_string(),
        });
    }

    /// The answer, if one is there.
    fn take(&self) -> Option<PreviewDone> {
        self.done.try_recv().ok()
    }
}

impl App {
    fn new(live: Live, root: String, indexed: usize) -> Self {
        // The tabs are the settings': the model holds the session's copy, so
        // a switch moves the active tab without rewriting the file.
        let settings = Settings::default();
        let tabs = settings.tabs.clone();
        let mut app = App {
            lang: Lang::English,
            system_lang: Lang::English,
            // The index is this process's own, so the header says the name
            // of the program that owns it.
            brand: Brand::Index,
            // The entry points that name no theme keep the palette this
            // interface was drawn in.
            palette: Palette::of(Theme::MIDNIGHT),
            live: Some(live),
            root,
            indexed: Some(indexed),
            input: String::new(),
            caret: 0,
            anchor: None,
            undo: Vec::new(),
            redo: Vec::new(),
            results: Vec::new(),
            matched: Vec::new(),
            clouds: Vec::new(),
            lines: Vec::new(),
            contexts: Vec::new(),
            total: 0,
            partial: false,
            layer: None,
            warnings: Vec::new(),
            backend: None,
            pack_store: false,
            filtered: false,
            selected: 0,
            top: 0,
            page: 1,
            list_row: 0,
            list_drawn: false,
            painted: Vec::new(),
            painted_width: 0,
            meter: LatencyMeter::new(),
            source: None,
            notice: None,
            previewer: Previewer::new(),
            previewing: None,
            daemon_said: String::new(),
            runner: Box::new(NoRunner),
            settings,
            tabs,
            views: std::collections::HashMap::new(),
            closed_tabs: Vec::new(),
            keep_selected: None,
            held: Overrides::default(),
            action_menu: None,
            menu_path: None,
            list_width: 0,
            suppress_root_palette: false,
            settings_panel: None,
            confirm_delete: false,
            confirm_defaults: false,
            confirm_import: false,
            help_scroll: None,
            theme_picker: None,
            tab_row: None,
            tab_spans: Vec::new(),
            last_click: None,
            commands: None,
            exit: None,
            escaped: None,
            new_tab: None,
            capturing: None,
            editing: None,
            queries: Queries::new(),
            rows_query: None,
            app: rgy_launcher::App::new(),
            stars: rgy_launcher::Stars::new(),
            split_preview: false,
            last_width: 0,
            split_data: None,
            previewing_split: None,
            preview_path: None,
            calc_result: None,
            marked: Vec::new(),
            meta_cache: std::cell::RefCell::new(None),
            previewing_line: 0,
            pending_editor: None,
            copying_content: None,
            meta_requested: None,
        };
        app.search();
        app
    }

    /// An app that asks a source instead of the index in this process.
    fn with_source(source: Box<dyn rgy_launcher::Source>, root: String) -> Self {
        // The count is the source's: the daemon says how many entries its
        // index holds, and a source that cannot say leaves the header
        // saying that the count is not known. It is asked here and asked
        // again after every search, because a daemon that was not there
        // when the launcher started can be there by the first keystroke.
        let indexed = source.indexed();
        // The tabs are the settings', as above.
        let settings = Settings::default();
        let tabs = settings.tabs.clone();
        let mut app = App {
            lang: Lang::English,
            system_lang: Lang::English,
            // The source is the daemon's, and this is the launcher's
            // terminal face: the header says the launcher's name, which
            // is the name the floating window's title carries too.
            brand: Brand::Launcher,
            // The palette is overwritten by the entry point that names a
            // theme; this one is the default the others keep.
            palette: Palette::of(Theme::MIDNIGHT),
            live: None,
            root,
            indexed,
            input: String::new(),
            caret: 0,
            anchor: None,
            undo: Vec::new(),
            redo: Vec::new(),
            results: Vec::new(),
            matched: Vec::new(),
            clouds: Vec::new(),
            lines: Vec::new(),
            contexts: Vec::new(),
            total: 0,
            partial: false,
            layer: None,
            warnings: Vec::new(),
            backend: None,
            pack_store: false,
            filtered: false,
            selected: 0,
            top: 0,
            page: 1,
            list_row: 0,
            list_drawn: false,
            painted: Vec::new(),
            painted_width: 0,
            meter: LatencyMeter::new(),
            source: Some(source),
            notice: None,
            previewer: Previewer::new(),
            previewing: None,
            daemon_said: String::new(),
            runner: Box::new(NoRunner),
            settings,
            tabs,
            views: std::collections::HashMap::new(),
            closed_tabs: Vec::new(),
            keep_selected: None,
            held: Overrides::default(),
            action_menu: None,
            menu_path: None,
            list_width: 0,
            suppress_root_palette: false,
            settings_panel: None,
            confirm_delete: false,
            confirm_defaults: false,
            confirm_import: false,
            help_scroll: None,
            theme_picker: None,
            tab_row: None,
            tab_spans: Vec::new(),
            last_click: None,
            commands: None,
            exit: None,
            escaped: None,
            new_tab: None,
            capturing: None,
            editing: None,
            queries: Queries::new(),
            rows_query: None,
            app: rgy_launcher::App::new(),
            stars: rgy_launcher::Stars::new(),
            split_preview: false,
            last_width: 0,
            split_data: None,
            previewing_split: None,
            preview_path: None,
            calc_result: None,
            marked: Vec::new(),
            meta_cache: std::cell::RefCell::new(None),
            previewing_line: 0,
            pending_editor: None,
            copying_content: None,
            meta_requested: None,
        };
        app.search();
        app
    }

    /// Whether there is a question at all.
    ///
    /// An empty field is not a question — the window's rule, and the
    /// product's — but a tab whose filters are set **is** one: the preset
    /// names files with no words typed. So the rule is the two together, the
    /// way the window asks it of its own composed question.
    fn asks_a_question(&self) -> bool {
        !self.input.trim().is_empty() || !self.tabs.filters().is_empty()
    }

    /// The question the source is asked: the active tab's filters and the
    /// field together, split once by the model.
    ///
    /// The preset is the **engine's** vocabulary and goes to the daemon as
    /// it was written; only the typed words are rewritten. A source must not
    /// split it again.
    fn composed(&self) -> rgy_launcher::tabs::Composed {
        let mut composed = compose(self.tabs.filters(), &self.input);
        if composed.content.is_none()
            && !self.input.trim().is_empty()
            && let Some(mode) = self.tabs.active_mode()
            && mode != SearchMode::Names
        {
            let rewritten = mode.apply_to_query(&composed.names);
            let split = rgy_launcher::layer::Split::of(&rewritten);
            composed.names = split.names.to_string();
            composed.content = split.content.map(str::to_string);
        }
        self.settings
            .symlinks
            .apply_to_names(&mut composed.names, composed.content.is_some());
        self.settings
            .cloud
            .apply_to_names(&mut composed.names, composed.content.is_some());
        composed
    }

    /// Whether the strip of tabs is drawn.
    ///
    /// One tab is not a choice: a terminal with a single tab looks exactly
    /// as it always did, and the strip appears when there are two.
    fn strip_visible(&self) -> bool {
        self.tabs.len() >= 2
    }

    fn persist_active_tab(&mut self) {
        self.settings.tabs.select(self.tabs.active());
        if self.runner.available() {
            let _ = self.runner.save_settings(&self.settings);
        }
    }

    /// The next tab, wrapping round: the strip is a ring.
    fn next_tab(&mut self) {
        self.marked.clear();
        self.stash_view();
        self.tabs.next();
        self.restore_view();
        self.persist_active_tab();
    }

    /// The previous tab, wrapping round.
    fn prev_tab(&mut self) {
        self.marked.clear();
        self.stash_view();
        self.tabs.prev();
        self.restore_view();
        self.persist_active_tab();
    }

    /// Make tab `index` the active one.
    fn select_tab(&mut self, index: usize) {
        self.marked.clear();
        self.stash_view();
        self.tabs.select(index);
        self.restore_view();
        self.persist_active_tab();
    }

    /// Remember what the tab being left is showing, under the tab's own id.
    ///
    /// The id is what the memory is keyed by: a tab's place moves when a tab
    /// is inserted, closed or dragged, and the rows belong to the tab.
    fn stash_view(&mut self) {
        let Some(id) = self.tabs.id_at(self.tabs.active()) else {
            return;
        };
        let view = TabView {
            results: std::mem::take(&mut self.results),
            matched: std::mem::take(&mut self.matched),
            clouds: std::mem::take(&mut self.clouds),
            lines: std::mem::take(&mut self.lines),
            contexts: std::mem::take(&mut self.contexts),
            total: self.total,
            partial: self.partial,
            selected: self.selected,
            top: self.top,
            layer: self.layer,
            warnings: std::mem::take(&mut self.warnings),
            backend: self.backend,
            pack_store: self.pack_store,
            filtered: self.filtered,
            rows_query: self.rows_query.take(),
            query: self.input.clone(),
            caret: self.caret,
        };
        self.views.insert(id, view);
    }

    /// Show what the tab being entered was showing.
    fn restore_view(&mut self) {
        let view = self
            .tabs
            .id_at(self.tabs.active())
            .and_then(|id| self.views.get(&id).cloned())
            .unwrap_or_default();
        self.keep_selected = view.results.get(view.selected).cloned();
        self.results = view.results;
        self.matched = view.matched;
        self.clouds = view.clouds;
        self.lines = view.lines;
        self.contexts = view.contexts;
        self.total = view.total;
        self.partial = view.partial;
        self.selected = view.selected;
        self.top = view.top;
        self.layer = view.layer;
        self.warnings = view.warnings;
        self.backend = view.backend;
        self.pack_store = view.pack_store;
        self.filtered = view.filtered;
        self.rows_query = view.rows_query;
        if self.settings.tab_keep_query {
            self.input = view.query;
            self.caret = view.caret.min(self.input.len());
            self.anchor = None;
            self.undo.clear();
            self.redo.clear();
        }
        self.sync_split_preview();
    }

    /// Drop the memory of the tabs that are no longer in the strip.
    ///
    /// A tab that is closed takes its rows with it: the id it was keyed by
    /// is in no tab any more, and what is left belongs to the tabs that are
    /// still there.
    fn prune_views(&mut self) {
        let ids: Vec<u64> = (0..self.tabs.len())
            .filter_map(|at| self.tabs.id_at(at))
            .collect();
        self.views.retain(|id, _| ids.contains(id));
    }

    /// Take the tabs the settings hold, keeping the tab that is active when
    /// it still exists.
    ///
    /// The file is the tabs' home and this is the session's copy: the panel
    /// edits the settings and the model follows them, so a tab the user has
    /// just named is the tab the strip shows and the tab the question is
    /// joined with.
    ///
    /// The memory follows the tabs' own ids: the tab that was left keeps the
    /// rows it was showing, the tab that is active now shows what it was
    /// left with, and an id that is no longer in the strip is dropped.
    fn take_tabs(&mut self) {
        let active = self.tabs.active();
        self.stash_view();
        self.tabs = self.settings.tabs.clone();
        self.tabs.select(active);
        self.prune_views();
        self.restore_view();
    }

    /// Open the dialog that creates a tab.
    ///
    /// Only where the strip of tabs is drawn: the window's `+` lives in the
    /// strip, so a terminal with one tab has no strip and no `+` — and a key
    /// that opened a dialog nothing on the screen leads to would be a key
    /// the user cannot find.
    fn open_new_tab(&mut self) {
        self.new_tab = Some(NewTab::new().with_roots(crate::configured_searchd_roots()));
    }

    fn open_edit_tab(&mut self, index: usize) {
        if let Some(tab) = self.settings.tabs.get(index) {
            self.new_tab =
                Some(NewTab::for_edit(index, tab).with_roots(crate::configured_searchd_roots()));
        }
    }

    fn record_closed_tab(&mut self, index: usize, tab: rgy_launcher::tabs::Tab) {
        const CAP: usize = 16;
        if self.closed_tabs.len() >= CAP {
            self.closed_tabs.remove(0);
        }
        self.closed_tabs.push((index, tab));
    }

    /// Create or update the tab the dialog describes, and say what happened.
    fn create_tab(&mut self) -> Action {
        let Some(dialog) = self.new_tab.take() else {
            return Action::None;
        };
        let text = Text::for_lang(self.lang);
        self.settings.tabs.select(self.tabs.active());
        if let Some(edit_idx) = dialog.editing_index() {
            let tab = dialog.tab(edit_idx + 1);
            let label = tab.label.clone();
            self.settings.tabs.update_at(edit_idx, tab);
            self.take_tabs();
            self.tabs.select(edit_idx);
            self.restore_view();
            let said = text.notice_tab_updated.replace("{name}", &label);
            self.save_settings(&said);
            return Action::Edited;
        }
        let number = self.settings.tabs.len() + 1;
        let tab = dialog.tab(number);
        let Some(at) = self.settings.tabs.insert_after_active(tab.clone()) else {
            self.notice = Some(Notice::outcome(
                text.settings_tabs,
                text.new_tab_full.replace("{count}", &Tabs::MAX.to_string()),
            ));
            return Action::None;
        };
        self.take_tabs();
        self.tabs.select(at);
        self.restore_view();
        let said = format!(
            "{}: {} · {}: {}",
            text.new_tab_name, tab.label, text.new_tab_filters, tab.filters
        );
        self.save_settings(&said);
        Action::Edited
    }

    /// Close the active tab, and say what happened.
    fn close_tab(&mut self) -> Action {
        self.close_tab_at(self.tabs.active())
    }

    fn close_tab_at(&mut self, index: usize) -> Action {
        let text = Text::for_lang(self.lang);
        self.settings.tabs.select(self.tabs.active());
        if self.settings.tabs.get(index).is_some_and(|t| t.pinned) {
            self.notice = Some(Notice::outcome(
                text.settings_tabs,
                text.notice_tab_pinned_no_close.to_string(),
            ));
            return Action::None;
        }
        let Some((at, removed)) = self.settings.tabs.close_at(index) else {
            return Action::None;
        };
        let closed = removed.label.clone();
        self.record_closed_tab(at, removed);
        self.take_tabs();
        self.tabs.select(self.settings.tabs.active());
        self.restore_view();
        let said = format!("{}: {}", text.settings_key_close_tab, closed);
        self.save_settings(&said);
        Action::Edited
    }

    fn duplicate_active_tab(&mut self) -> Action {
        let text = Text::for_lang(self.lang);
        if self.settings.tabs.len() >= Tabs::MAX {
            self.notice = Some(Notice::outcome(
                text.action_dup_tab,
                text.new_tab_full.replace("{count}", &Tabs::MAX.to_string()),
            ));
            return Action::None;
        }
        self.settings.tabs.select(self.tabs.active());
        let Some(at) = self.settings.tabs.duplicate_at(self.tabs.active()) else {
            return Action::None;
        };
        let name = self
            .settings
            .tabs
            .get(at)
            .map(|t| t.label.clone())
            .unwrap_or_default();
        self.take_tabs();
        self.tabs.select(at);
        self.restore_view();
        let said = text.notice_tab_duplicated.replace("{name}", &name);
        self.save_settings(&said);
        Action::Edited
    }

    fn reopen_closed_tab(&mut self) -> Action {
        let text = Text::for_lang(self.lang);
        if self.settings.tabs.len() >= Tabs::MAX {
            self.notice = Some(Notice::outcome(
                text.action_reopen_tab,
                text.new_tab_full.replace("{count}", &Tabs::MAX.to_string()),
            ));
            return Action::None;
        }
        let Some((at, tab)) = self.closed_tabs.pop() else {
            self.notice = Some(Notice::outcome(
                text.action_reopen_tab,
                text.notice_no_closed_tabs.to_string(),
            ));
            return Action::None;
        };
        self.settings.tabs.select(self.tabs.active());
        let name = tab.label.clone();
        let Some(inserted) = self.settings.tabs.reopen(at, tab) else {
            return Action::None;
        };
        self.take_tabs();
        self.tabs.select(inserted);
        self.restore_view();
        let said = text.notice_tab_reopened.replace("{name}", &name);
        self.save_settings(&said);
        Action::Edited
    }

    fn toggle_pin_active_tab(&mut self) -> Action {
        let text = Text::for_lang(self.lang);
        self.settings.tabs.select(self.tabs.active());
        let Some(at) = self.settings.tabs.toggle_pin(self.tabs.active()) else {
            return Action::None;
        };
        let pinned = self.settings.tabs.get(at).is_some_and(|t| t.pinned);
        let name = self
            .settings
            .tabs
            .get(at)
            .map(|t| t.label.clone())
            .unwrap_or_default();
        self.take_tabs();
        self.tabs.select(at);
        self.restore_view();
        let said = if pinned {
            text.notice_tab_pinned.replace("{name}", &name)
        } else {
            text.notice_tab_unpinned.replace("{name}", &name)
        };
        self.save_settings(&said);
        Action::Edited
    }

    fn close_other_tabs(&mut self) -> Action {
        let text = Text::for_lang(self.lang);
        self.settings.tabs.select(self.tabs.active());
        let closed = self.settings.tabs.close_others(self.tabs.active());
        if closed.is_empty() {
            return Action::None;
        }
        let count = closed.len();
        for (at, tab) in closed {
            self.record_closed_tab(at, tab);
        }
        self.take_tabs();
        self.tabs.select(self.settings.tabs.active());
        self.restore_view();
        let said = format!("{}: {count}", text.action_close_other_tabs);
        self.save_settings(&said);
        Action::Edited
    }

    fn move_active_tab(&mut self, dir: i32) -> Action {
        self.settings.tabs.select(self.tabs.active());
        let moved = if dir < 0 {
            self.settings.tabs.move_active_left()
        } else {
            self.settings.tabs.move_active_right()
        };
        if !moved {
            return Action::None;
        }
        self.take_tabs();
        self.tabs.select(self.settings.tabs.active());
        self.persist_active_tab();
        Action::Moved
    }

    /// Re-scan the whole index for the current query and time it.
    ///
    /// Matching goes through [`Searcher`] — the same fzf-v1 + one-typo
    /// matcher `searchctl` runs — so the UI and the CLI cannot drift apart.
    fn search(&mut self) {
        // The file a restored tab had selected. A tab that is entered shows
        // the rows it was left with and the question is asked again behind
        // them, so the answer replaces the rows — and it keeps the selection
        // on that file when it is still there. It is consumed here: it is
        // the memory of one answer, not of every answer after it.
        let keep = self.keep_selected.take();
        // A command line is not a search: the source would look for the
        // literal text of the line — ">folder" — and answer nothing,
        // while the line is a command. The terminal takes it before the
        // source sees it, the same rule the window follows.
        if self.is_command() {
            self.calc_result = None;
            self.filtered = false;
            return;
        }

        if let Some(calc) = rgy_launcher::calc::evaluate(&self.input) {
            self.calc_result = Some(calc);
            self.filtered = false;
            self.results.clear();
            self.matched.clear();
            self.clouds.clear();
            self.lines.clear();
            self.contexts.clear();
            self.total = 0;
            self.partial = false;
            self.warnings.clear();
            self.split_data = None;
            self.previewing_split = None;
            return;
        }
        self.calc_result = None;

        if self.try_browse_directory() {
            self.sync_split_preview();
            return;
        }

        if let Some(filter) = rgy_launcher::query::is_star_query(&self.input) {
            let needle = filter.to_ascii_lowercase();
            let limit = self.request_limit();
            self.filtered = true;
            self.rows_query = Some(self.input.clone());
            self.results = self
                .stars
                .paths()
                .iter()
                .filter(|path| needle.is_empty() || path.to_ascii_lowercase().contains(&needle))
                .take(limit)
                .cloned()
                .collect();
            self.matched = vec![Vec::new(); self.results.len()];
            self.clouds = vec![false; self.results.len()];
            self.lines = vec![0; self.results.len()];
            self.contexts = vec![String::new(); self.results.len()];
            self.total = self.results.len();
            self.layer = Some(Layer::Names);
            self.backend = None;
            self.pack_store = false;
            self.partial = false;
            self.warnings = if self.stars.is_empty() {
                vec![Text::for_lang(self.lang).no_starred_files.to_string()]
            } else {
                Vec::new()
            };
            self.selected = 0;
            self.top = 0;
            self.sync_split_preview();
            return;
        }

        let started = Instant::now();
        self.filtered = self.asks_a_question();
        // The question the rows on the screen answer. It is the field's text
        // now, and it stops being it the moment the field becomes a command
        // line: the rows stay, and they answer the query before it.
        self.rows_query = Some(self.input.clone());

        if !self.filtered && self.settings.empty_view != EmptyView::Hint {
            let paths = match self.settings.empty_view {
                EmptyView::Hint => Vec::new(),
                EmptyView::Recent => {
                    let mut items = self.runner.recents();
                    if items.is_empty() {
                        items = self.queries.entries().iter().rev().cloned().collect();
                    }
                    items
                }
                EmptyView::Stars => self.stars.paths().to_vec(),
            };
            self.results = paths;
            let len = self.results.len();
            self.matched = vec![Vec::new(); len];
            self.clouds = vec![false; len];
            self.lines = vec![0; len];
            self.contexts = vec![String::new(); len];
            self.total = len;
            self.partial = false;
            self.layer = None;
            self.backend = None;
            self.pack_store = false;
            self.warnings.clear();
            self.selected = 0;
            self.top = 0;
            if let Some(source) = self.source.as_ref() {
                self.indexed = source.indexed();
            }
            self.sync_split_preview();
            self.request_selected_meta();
            self.meter.record(started.elapsed().as_micros());
            return;
        }

        // A source answers the whole question: the paths, and the span
        // that earned each one. The question asks for the screens the
        // arrows can page through and not for the source's whole index:
        // the answer travels the wire and the terminal waits for it on the
        // thread that draws.
        let limit = self.request_limit();
        let question = self.composed();
        if let Some(source) = self.source.as_mut() {
            // The stars go down with the question: a source that reads a
            // starred file the engine's own question would not return has
            // to know which paths those are **before** it answers, and a
            // source that does not use them keeps quiet about it.
            source.set_stars(self.stars.paths());
            // And the answer comes back folded: the starred results first,
            // the starred ones keeping the engine's order among themselves,
            // and everything else keeping the order it had. A starred file
            // the question did not match is not added — a star that showed
            // a file nobody asked for would be a second question answering
            // itself.
            let answer = self.stars.reorder(source.search_composed(&question, limit));
            self.partial = answer.partial;
            self.results = answer.paths;
            self.matched = answer.spans;
            self.clouds = answer.clouds;
            self.lines = answer.lines;
            self.contexts = answer.contexts;
            // A first phase is not an answer yet, so it does not get to
            // claim a count: the number on screen would be replaced a moment
            // later, and a count the user reads in that moment is a count
            // that was never true. The final answer sets it.
            if !self.partial {
                self.total = self.results.len();
            }
            // Which layer answered: the source knows, and the terminal says
            // it in the footer, the way the window says it in its line.
            self.layer = source.layer();
            // And what the answer had to say about itself: the daemon's
            // own words, the window's line under the field says them too.
            self.warnings = source.warnings();
            // Which machine answered, and whether the daemon behind it
            // carries a pack store of its own: the window names both in
            // its line under the field, and the terminal's footer is that
            // line.
            self.backend = source.backend();
            self.pack_store = source.pack_store();
            // The count is the source's, and the source can learn it: the
            // daemon answers with the size of its index, and the header
            // has to say it as soon as the daemon has said it.
            self.indexed = source.indexed();
            self.select_kept(keep.as_deref());
            self.sync_split_preview();
            self.request_selected_meta();
            self.meter.record(started.elapsed().as_micros());
            return;
        }

        // The UI starts with an empty box and must show the world, not a
        // parse error. `Alternatives::parse("")` matches everything, but
        // listing every path through the index is cheaper than scoring.
        if !self.filtered {
            self.results.clear();
            self.matched.clear();
            self.clouds.clear();
            self.lines.clear();
            self.contexts.clear();
            let live = self
                .live
                .as_ref()
                .expect("the in-process path has an index");
            self.total = live.base.n.saturating_sub(1); // skip synthetic root
            // The browse view is the name layer: the index holds the
            // names, and nothing else has answered.
            self.layer = Some(Layer::Names);
            let mut out = Vec::new();
            // Entry 0 is the synthetic root; the cap is on the range rather
            // than a counter checked inside the loop.
            for i in 1..live.base.n.min(MAX_RESULTS + 1) {
                live.base.path(i, &mut out);
                self.results.push(rgy_engine::console::spell(&out));
                self.clouds
                    .push(live.base.kind()[i] & rgy_name_core::live::FLAG_CLOUD != 0);
            }
            self.select_kept(keep.as_deref());
            self.sync_split_preview();
            self.request_selected_meta();
            self.meter.record(started.elapsed().as_micros());
            return;
        }

        let home = std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_default();
        // The merge is `Searcher`'s: keying it on `Hit::idx` here silently
        // dropped live entries (every overlay entry shares the `u32::MAX`
        // sentinel), and finding each hit by scanning the ones kept so far was
        // quadratic -- with MAX_RESULTS that is hundreds of millions of
        // comparisons on every keystroke.
        let mut hits: Vec<Hit> = Vec::new();
        let mut tokens: Vec<rgy_name_core::name_query::Token> = Vec::new();
        let live = self
            .live
            .as_ref()
            .expect("the in-process path has an index");
        if let Ok(alts) = Alternatives::parse(&self.input, &home) {
            let searcher = Searcher { live };
            hits = searcher.search_alternatives(&alts.alts, MAX_RESULTS);
            if let [one] = alts.alts.as_slice() {
                tokens = one.tokens.clone();
            }
        }

        let mut out = Vec::new();
        self.clouds.clear();
        self.lines.clear();
        self.contexts.clear();
        self.results = hits
            .iter()
            .map(|h| {
                if let Some(p) = h.over.clone() {
                    let cloud = live
                        .over
                        .get(p.as_slice())
                        .is_some_and(|o| o.kind & rgy_name_core::live::FLAG_CLOUD != 0);
                    self.clouds.push(cloud);
                    return rgy_engine::console::spell(&p);
                }
                live.base.path(h.idx as usize, &mut out);
                self.clouds
                    .push(live.base.kind()[h.idx as usize] & rgy_name_core::live::FLAG_CLOUD != 0);
                rgy_engine::console::spell(&out)
            })
            .collect();
        // The characters each result matched, so the row can show the span.
        // With more than one alternative a hit does not say which one it
        // came from, so the span would be a guess and it is left out.
        self.matched = if tokens.is_empty() {
            vec![Vec::new(); self.results.len()]
        } else {
            self.results
                .iter()
                .map(|p| {
                    let name = name_of(p);
                    rgy_name_core::name_query::matched_chars(name.as_bytes(), &tokens)
                })
                .collect()
        };
        self.total = self.results.len();
        // The in-process index holds the names, and nothing else has
        // answered: the layer is the name layer, whether the field asked
        // for something or is browsing.
        self.layer = Some(Layer::Names);
        // And the index in this process has nothing to say about itself.
        self.warnings.clear();
        // Except when a tab's preset is set: the filters are the engine's
        // own syntax and `Alternatives` is not the engine's parser, so this
        // path answered the typed words alone. An answer that ignored the
        // preset in silence would be an answer to another question.
        if !self.tabs.filters().is_empty() {
            self.warnings
                .push(tab_filters_not_applied(self.lang).to_string());
        }
        self.select_kept(keep.as_deref());
        self.sync_split_preview();

        self.meter.record(started.elapsed().as_micros());
    }

    /// Put the selection on the file the restored tab had it on, when the
    /// answer still holds that file, and at the top of the list otherwise.
    ///
    /// The rows an answer brings are new rows: the place the list was
    /// scrolled to belonged to the rows it replaced, so the viewport starts
    /// at the top and [`App::clamp_selection`] scrolls it to the selection.
    fn select_kept(&mut self, keep: Option<&str>) {
        self.selected = keep
            .and_then(|path| self.results.iter().position(|row| row == path))
            .unwrap_or(0);
        self.top = 0;
    }

    /// The rows the settings panel shows, in the mode the session is in.
    ///
    /// The list is the model's ([`Settings::rows_with`]) and the mode is the
    /// model's ([`rgy_launcher::App::advanced`]): the window's panel and the
    /// terminal's are the same rows in the same order, and the advanced rows
    /// are there in both or in neither. [`Setting::Defaults`] is the last row
    /// whatever the mode is, because it is the way out.
    fn panel_setting_rows(&self) -> Vec<Setting> {
        let text = Text::for_lang(self.lang);
        self.settings.rows_for(
            self.app.settings_category(),
            self.app.advanced(),
            self.app.settings_filter(),
            text,
        )
    }

    fn reset_single_setting(&mut self, setting: Setting) {
        let text = Text::for_lang(self.lang);
        if let Some(key) = setting
            .keys(&self.settings.bindings)
            .iter()
            .find(|key| self.held.holds(key))
        {
            self.notice = Some(Notice::outcome(
                text.settings,
                text.settings_held.replace("{key}", key),
            ));
            return;
        }
        if self.settings.reset_setting(setting) {
            match setting {
                Setting::Language => {
                    self.lang = self.settings.effective_lang(self.system_lang);
                }
                Setting::Tui
                | Setting::VisionProfile
                | Setting::VisionSurface
                | Setting::VisionAccent
                | Setting::VisionMatch
                | Setting::VisionHighContrast
                | Setting::VisionCues => {
                    self.apply_tui_palette();
                }
                Setting::Tabs
                | Setting::Plus
                | Setting::TabKeepQuery
                | Setting::TabLabel(_)
                | Setting::TabFilters(_)
                | Setting::TabLangs(_)
                | Setting::TabSort(_) => {
                    self.take_tabs();
                }
                _ => {}
            }
            let resolved = Text::for_lang(self.lang);
            let label = setting.label_text(resolved);
            let msg = resolved.settings_reset_done.replace("{name}", &label);
            self.save_settings(&msg);
        }
    }

    /// The index's value row: what the index is, or the word for its absence.
    ///
    /// The blob is the machine's ([`Runner::index_blob`]) and the words are
    /// the model's ([`Settings::index_line`]), so the terminal draws the same
    /// sentence as the window. A machine that names no blob — and no machine
    /// at all — says there is no index: an empty value would be a row that
    /// measured nothing.
    fn index_line(&self) -> String {
        crate::runner::index_line(self.runner.index_blob().as_deref(), self.lang)
    }

    /// The panel's second advanced row: delete the index and force a rebuild.
    ///
    /// The deletion is the machine's ([`Runner::delete_index`]) and the
    /// sentence is built from what it says: how many files went, or that
    /// there was nothing. A failure carries the reason the filesystem gave.
    fn delete_index(&mut self) {
        let text = Text::for_lang(self.lang);
        let line = match self.runner.delete_index() {
            Ok(deleted) => deleted.sentence(text),
            Err(reason) => fill(text.index_delete_failed, &[&reason]),
        };
        self.notice = Some(Notice::outcome(text.settings_index_delete, line));
    }

    /// Write the bundle with this panel's settings and the stars this
    /// session holds, and say where it went.
    ///
    /// Two writes happen and the second is the one that matters: the settings
    /// are first put down in the stores they came from ([`Runner::save_settings`]),
    /// so the bundle carries what the panel is showing and not what the file
    /// said before the session — an export that lagged the last key pressed
    /// would be an export of a panel the user is not looking at — and the
    /// bundle itself is then written by the machine ([`Runner::export_bundle`]).
    /// The answer names the path, in the user's language.
    fn export_bundle(&mut self) {
        let text = Text::for_lang(self.lang);
        let stars = self.stars.len();
        // The panel's settings go down first, and a refusal there is the
        // whole answer: a bundle over a store that refused the write would
        // carry what the panel shows and not what the machine has.
        if let Err(reason) = self.runner.save_settings(&self.settings) {
            let said = fill(text.notice_settings_failed, &[&reason]);
            self.notice = Some(Notice::outcome(text.settings_export, said));
            return;
        }
        match self.runner.export_bundle(&self.settings, &self.stars) {
            Ok(path) => {
                let counted =
                    rgy_launcher::counted(stars as u64, self.lang, text.star_one, text.star_many);
                let said = text
                    .settings_exported
                    .replace("{path}", &path)
                    .replace("{}", &counted);
                self.notice = Some(Notice::outcome(text.settings_export, said));
            }
            Err(reason) => {
                let said = text.settings_import_refused.replace("{reason}", &reason);
                self.notice = Some(Notice::outcome(text.settings_export, said));
            }
        }
    }

    /// Read the bundle back and replace the settings and the stars with it.
    ///
    /// The machine reads the whole of it before it writes any of it: a bundle
    /// that does not parse is a refusal that changed nothing, and the two
    /// sentences are told apart by which call failed. What the machine
    /// applied is then worn by the panel and by the session's star set, so the
    /// row's answer and the screen cannot disagree about what was imported.
    fn import_bundle(&mut self) {
        let text = Text::for_lang(self.lang);
        match self.runner.import_bundle() {
            Ok(bundle) => {
                self.settings = bundle.settings.clone();
                self.held = self.runner.overrides();
                self.stars = bundle.stars.clone();
                // The terminal's own palette follows the imported terminal
                // theme, the way the defaults row's does: a theme the file
                // carries is a theme the user asked to look at.
                self.apply_tui_palette();
                self.split_preview = self.settings.preview_layout == PreviewLayout::Split;
                self.take_tabs();
                self.select_tab(self.settings.tabs.active());
                self.sync_split_preview();
                let counted = rgy_launcher::counted(
                    bundle.stars.len() as u64,
                    self.lang,
                    text.star_one,
                    text.star_many,
                );
                let said = text
                    .settings_imported
                    .replace("{path}", &bundle.path)
                    .replace("{}", &counted);
                self.notice = Some(Notice::outcome(text.settings_import, said));
            }
            Err(reason) => {
                let said = text.settings_import_refused.replace("{reason}", &reason);
                self.notice = Some(Notice::outcome(text.settings_import, said));
            }
        }
    }

    /// Hand the model the rows that are on the screen, and the selection in
    /// them.
    ///
    /// The terminal keeps its own rows, so the model's list is built here,
    /// from what the user is looking at, at the moment a star is asked for:
    /// the two cannot drift, and a mark computed on rows the user cannot see
    /// would be a mark on another list. Every row carries the star it has
    /// now ([`rgy_launcher::Row::with_starred`]), so the model's row and the
    /// set agree.
    fn sync_model(&mut self) {
        let rows: Vec<rgy_launcher::Row> = self
            .results
            .iter()
            .enumerate()
            .map(|(index, path)| {
                // The score is the engine's and this face does not keep it:
                // the star does not read it, and a number invented here
                // would be a number nobody measured.
                let mut row = rgy_launcher::Row::new(path.clone(), 0);
                row.span = self.matched.get(index).cloned().unwrap_or_default();
                row.is_cloud = self.clouds.get(index).copied().unwrap_or(false);
                row.with_starred(self.stars.contains(path))
            })
            .collect();
        self.app.set_results(rows);
        self.app.select_row(self.selected);
    }

    /// Star the selected row's file, or take the star away, and say which
    /// way it went.
    ///
    /// The decision is the model's ([`rgy_launcher::App::toggle_star`]): it
    /// owns the set's own rules — a second star changes nothing, a star
    /// taken away is gone — and it answers with the file and whether it is
    /// starred now. The write is the machine's ([`Runner::save_stars`]) and
    /// the sentence is the vocabulary's (`notice_starred` /
    /// `notice_unstarred`, with the path in it): a star that changed a thing
    /// the user cannot see in the field has to say what it did.
    ///
    /// The list does not move: a star is a mark on a row and not a new
    /// order, so nothing is asked again.
    fn toggle_star(&mut self) {
        self.sync_model();
        let Some((path, starred)) = self.app.toggle_star(&mut self.stars) else {
            // Nothing to star is something to say: a key that did nothing
            // and said nothing is a key the user presses again.
            self.notice = Some(Notice::nothing(self.lang));
            return;
        };
        self.say_star(path, starred);
    }

    /// Star the file of the row at `index`, or take the star away, and say
    /// which way it went.
    ///
    /// The pointer's answer to the same question the key asks: the decision
    /// is the model's ([`rgy_launcher::App::star_row`], which is
    /// [`rgy_launcher::App::toggle_star`] for a row the pointer named), the
    /// write is the machine's and the sentence is the vocabulary's — one
    /// path for both, so a click and a key cannot disagree about what a star
    /// did. The selection is **not** moved: the pointer named a row and the
    /// mark went on that row, and a star is a mark and not an order.
    fn star_row(&mut self, index: usize) {
        self.sync_model();
        let Some((path, starred)) = self.app.star_row(index, &mut self.stars) else {
            self.notice = Some(Notice::nothing(self.lang));
            return;
        };
        self.say_star(path, starred);
    }

    /// Write the set of stars through the machine and say what the star did.
    ///
    /// The tail both the key and the click share: the sentence is the
    /// vocabulary's own with the path in it, and a write that failed is
    /// said in the same line.
    fn say_star(&mut self, path: String, starred: bool) {
        let text = Text::for_lang(self.lang);
        let mut line = if starred {
            text.notice_starred
        } else {
            text.notice_unstarred
        }
        .replace("{path}", &path);
        // The set is kept for this session whatever the write did — a store
        // that cannot be written is not a launcher that stops working — and
        // the user is told all the same: a star that is silently not written
        // is a star they believe in and the machine does not have.
        if let Err(reason) = self.runner.save_stars(&self.stars) {
            line.push_str(&format!(
                " — {}",
                text.history_not_saved.replace("{reason}", &reason)
            ));
        }
        self.notice = Some(Notice::outcome(text.settings_key_star, line));
    }

    /// How many rows a wheel notch moves.
    ///
    /// Three steps, and the modifiers choose between them: a plain notch is
    /// one row, a notch with the control key held is the fast step the
    /// settings hold (`scroll_fast`, the file's own key), and a notch with
    /// the control key **and** alt is a whole page — the rows the list
    /// actually shows, which is what [`App::page`] is, and not a constant
    /// that would be wrong on a tall terminal.
    ///
    /// The alt is this face's alt on both halves of the terminal: the SGR
    /// sequence's meta bit and the console's alt key are the same modifier
    /// here, so the same chord means the same step everywhere.
    fn wheel_lines(&self, modifiers: term::KeyModifiers) -> usize {
        if modifiers.contains(term::KeyModifiers::CONTROL) {
            if modifiers.contains(term::KeyModifiers::ALT) {
                self.page
            } else {
                self.settings.scroll_fast as usize
            }
        } else {
            1
        }
    }

    /// Move the selection `lines` rows, down when `down` is true, and keep
    /// it on the screen.
    ///
    /// The wheel moves the selection and not the viewport: a wheel that
    /// scrolled the list under a selection left standing would take the
    /// mark off the row the user was reading. So this is the arrow keys'
    /// rule — the selection moves, and [`App::clamp_selection`] keeps it
    /// inside the list and brings the viewport to it — and it can never
    /// go past either end, and does nothing at all over an empty list.
    /// Scroll an open preview panel by `delta` lines.
    fn scroll_preview(&mut self, delta: i32) -> bool {
        let Some(notice) = self.notice.as_mut() else {
            return false;
        };
        let Some(preview) = notice.preview.as_mut() else {
            return false;
        };
        let max_scroll = preview.lines.len().saturating_sub(1);
        if delta < 0 {
            preview.scroll = preview.scroll.saturating_sub(delta.unsigned_abs() as usize);
        } else {
            preview.scroll = preview
                .scroll
                .saturating_add(delta as usize)
                .min(max_scroll);
        }
        true
    }

    /// Whether a file preview panel is currently open (ready or loading).
    fn has_preview_open(&self) -> bool {
        self.previewing.is_some() || self.notice.as_ref().is_some_and(|n| n.preview.is_some())
    }

    /// Refresh the open preview when the result selection moves.
    fn refresh_live_preview(&mut self) {
        self.request_selected_meta();
        if !self.has_preview_open() {
            return;
        }
        if let Some(path) = self.selected_path() {
            let line = self.selected_line();
            self.start_preview(&path, line);
        }
    }

    fn wheel(&mut self, down: bool, modifiers: term::KeyModifiers) {
        let lines = self.wheel_lines(modifiers);
        let delta = if down { lines as i32 } else { -(lines as i32) };
        if self.scroll_preview(delta) {
            return;
        }
        // T3: a wheel over an open panel scrolls that panel, not the hidden
        // list. The help scrolls its offset, the settings and the action
        // menu move their highlight, each clamped to its own rows.
        if let Some(scroll) = self.help_scroll {
            self.help_scroll = Some(if delta < 0 {
                scroll.saturating_sub(delta.unsigned_abs() as usize)
            } else {
                scroll.saturating_add(delta as usize)
            });
            return;
        }
        if let Some(selected) = self.settings_panel {
            let last = self.panel_setting_rows().len().saturating_sub(1);
            self.settings_panel = Some(if delta < 0 {
                selected.saturating_sub(delta.unsigned_abs() as usize)
            } else {
                (selected + delta as usize).min(last)
            });
            return;
        }
        if let Some(menu) = self.action_menu.as_mut() {
            let last = menu.actions.len().saturating_sub(1);
            menu.selected = if delta < 0 {
                menu.selected.saturating_sub(delta.unsigned_abs() as usize)
            } else {
                (menu.selected + delta as usize).min(last)
            };
            return;
        }
        if self.has_notice()
            || self.commands.is_some()
            || self.new_tab.is_some()
            || self.exit.is_some()
            || self.results.is_empty()
        {
            // Nothing to move to: a wheel over a modal or empty list is not
            // a wheel that moves the hidden list.
            return;
        }
        if down {
            self.selected = self.selected.saturating_add(lines);
        } else {
            self.selected = self.selected.saturating_sub(lines);
        }
        self.clamp_selection();
        self.refresh_live_preview();
        self.sync_split_preview();
    }

    /// The row whose star mark is at a cell of the screen, when one is.
    ///
    /// The mark is the glyph in [`STAR_CELL`] and not the space after it, so
    /// a press one cell beside the mark is a press beside it. Everything
    /// else is `None`: a cell above the list, a cell below the last row the
    /// list has, a frame with a panel drawn over the list, a frame with no
    /// rows at all — a press there is not a press on a star, and a face that
    /// guessed would star a row the user did not point at.
    fn star_at(&self, column: u16, row: u16) -> Option<usize> {
        if !self.list_drawn || column != STAR_CELL {
            return None;
        }
        self.row_at(row)
    }

    /// The result index rendered at screen `row`, if any.
    fn row_at(&self, row: u16) -> Option<usize> {
        if !self.list_drawn {
            return None;
        }
        let row = row as usize;
        if row < self.list_row {
            return None;
        }
        let offset = row - self.list_row;
        if offset >= self.page.max(1) {
            return None;
        }
        let index = self.top + offset;
        (index < self.results.len()).then_some(index)
    }

    /// Answer the mouse: wheel, star toggle, tab click, row select/double-click,
    /// and right-click context menu.
    fn handle_mouse(&mut self, event: term::MouseEvent) -> Option<Action> {
        match event.kind {
            term::MouseKind::ScrollUp => {
                self.wheel(false, event.modifiers);
                None
            }
            term::MouseKind::ScrollDown => {
                self.wheel(true, event.modifiers);
                None
            }
            term::MouseKind::Press(term::MouseButton::Left) => {
                if let Some(index) = self.star_at(event.column, event.row) {
                    self.star_row(index);
                    return None;
                }
                if !self.has_notice()
                    && self.exit.is_none()
                    && self.new_tab.is_none()
                    && self.commands.is_none()
                    && self.capturing.is_none()
                    && self.editing.is_none()
                    && self.tab_row == Some(event.row as usize)
                    && let Some(&(_, _, tab_index)) = self
                        .tab_spans
                        .iter()
                        .find(|&&(start, end, _)| event.column >= start && event.column < end)
                {
                    if tab_index != self.tabs.active() {
                        self.select_tab(tab_index);
                        return Some(Action::Edited);
                    }
                    return None;
                }
                let in_list = self.list_width == 0 || (event.column as usize) < self.list_width;
                if event.column > STAR_CELL
                    && in_list
                    && let Some(index) = self.row_at(event.row)
                {
                    self.selected = index;
                    self.clamp_selection();
                    let now = Instant::now();
                    let double = matches!(
                        self.last_click,
                        Some((prev, when))
                            if prev == index
                                && now.saturating_duration_since(when)
                                    <= std::time::Duration::from_millis(400)
                    );
                    if double {
                        self.last_click = None;
                        if self.runner.available() {
                            self.run_action(LauncherAction::Open);
                            return None;
                        }
                        return Some(Action::Choose);
                    }
                    self.last_click = Some((index, now));
                    self.refresh_live_preview();
                    self.sync_split_preview();
                }
                None
            }
            term::MouseKind::Press(term::MouseButton::Middle) => {
                if !self.has_notice()
                    && self.exit.is_none()
                    && self.new_tab.is_none()
                    && self.commands.is_none()
                    && self.capturing.is_none()
                    && self.editing.is_none()
                    && self.tab_row == Some(event.row as usize)
                    && let Some(&(_, _, tab_index)) = self
                        .tab_spans
                        .iter()
                        .find(|&&(start, end, _)| event.column >= start && event.column < end)
                    && self.close_tab_at(tab_index) == Action::Edited
                {
                    return Some(Action::Edited);
                }
                None
            }
            term::MouseKind::Press(term::MouseButton::Right) => {
                let in_list = self.list_width == 0 || (event.column as usize) < self.list_width;
                if in_list && let Some(index) = self.row_at(event.row) {
                    self.selected = index;
                    self.clamp_selection();
                    self.run_action(LauncherAction::Menu);
                }
                None
            }
            _ => None,
        }
    }

    /// The panel's advanced row: stop the daemon and close every searchd.
    ///
    /// The work is the machine's ([`Runner::stop_daemon`]) and the sentence
    /// is the tool's own: the notice carries what the tool said, and a
    /// refusal carries the command that would do it as administrator when
    /// the tool did not already name it — a service is the one thing the
    /// tool does not own, and a bare "access denied" leaves the user with
    /// nothing to run.
    fn stop_daemon(&mut self) {
        let text = Text::for_lang(self.lang);
        let line = match self.runner.stop_daemon() {
            Ok(said) => said,
            Err(reason) => refusal(&reason),
        };
        self.notice = Some(Notice::outcome(text.settings_stop_daemon, line));
    }

    /// How many results one question asks the source for.
    ///
    /// The terminal draws a page of rows and the arrows walk the answer it
    /// was given, so a question asks for the pages they can reach. It is a
    /// limit and not a page: `PgDn` walks the answer, and the next
    /// keystroke asks again.
    ///
    /// The bound is the screen's: before the first frame the page is one
    /// row, and the launcher's first question is the empty one — the
    /// first frame then says how tall the list is, and every question the
    /// user types after it is asked at that height.
    fn request_limit(&self) -> usize {
        self.page
            .max(1)
            .saturating_mul(PAGE_WINDOW)
            .min(MAX_RESULTS)
    }

    fn input_len(&self) -> usize {
        self.input.chars().count()
    }

    /// Byte offset of the `n`th character, or the end of the string.
    fn byte_of(&self, caret: usize) -> usize {
        self.input
            .char_indices()
            .nth(caret)
            .map(|(b, _)| b)
            .unwrap_or(self.input.len())
    }

    /// Type one character.
    ///
    /// The field is one line, and what a one-line field may hold is the
    /// model's own rule ([`rgy_launcher::query::field_char`]): a character
    /// that the terminal reads as something other than text is not put in
    /// the field, and the paste that carried it is still a paste.
    /// The selection, as a start and an end in order.
    fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let (start, end) = if anchor <= self.caret {
            (anchor, self.caret)
        } else {
            (self.caret, anchor)
        };
        (start < end).then_some((start, end))
    }

    /// The selected text.
    fn selected(&self) -> Option<String> {
        let (start, end) = self.selection()?;
        let from = self.byte_of(start);
        let to = self.byte_of(end);
        Some(self.input[from..to].to_string())
    }

    /// Begin a selection where the caret is.
    fn start_selection(&mut self) {
        if self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
    }

    /// Drop the selection and leave the caret where it is.
    fn clear_selection(&mut self) {
        self.anchor = None;
    }

    /// Save the current input field state for `Ctrl+Z` and clear redo.
    fn snapshot_field(&mut self) {
        if self.undo.len() >= FIELD_UNDO_CAP {
            self.undo.remove(0);
        }
        self.undo.push(FieldSnapshot {
            input: self.input.clone(),
            caret: self.caret,
            anchor: self.anchor,
        });
        self.redo.clear();
    }

    /// Undo the last input edit (`Ctrl+Z`), returning `true` when the field changed.
    fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        if self.redo.len() >= FIELD_UNDO_CAP {
            self.redo.remove(0);
        }
        self.redo.push(FieldSnapshot {
            input: std::mem::replace(&mut self.input, prev.input),
            caret: self.caret,
            anchor: self.anchor,
        });
        self.caret = prev.caret;
        self.anchor = prev.anchor;
        true
    }

    /// Redo the last undone input edit (`Ctrl+Y` / `Ctrl+Shift+Z`).
    fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        if self.undo.len() >= FIELD_UNDO_CAP {
            self.undo.remove(0);
        }
        self.undo.push(FieldSnapshot {
            input: std::mem::replace(&mut self.input, next.input),
            caret: self.caret,
            anchor: self.anchor,
        });
        self.caret = next.caret;
        self.anchor = next.anchor;
        true
    }

    /// Cut the selected text (`Ctrl+X`), returning it when non-empty.
    fn cut_selected(&mut self) -> Option<String> {
        let selected = self.selected()?;
        self.snapshot_field();
        self.cut_selection();
        Some(selected)
    }

    /// Remove what is selected, and put the caret at its start.
    fn cut_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection() else {
            return false;
        };
        let from = self.byte_of(start);
        let to = self.byte_of(end);
        self.input.replace_range(from..to, "");
        self.caret = start;
        self.anchor = None;
        true
    }

    /// Extend the selection one character to the left.
    fn extend_left(&mut self) {
        self.start_selection();
        self.caret = self.caret.saturating_sub(1);
    }

    /// Extend the selection one character to the right.
    fn extend_right(&mut self) {
        self.start_selection();
        self.caret = (self.caret + 1).min(self.input_len());
    }

    /// Extend the selection to the start of the field.
    fn extend_home(&mut self) {
        self.start_selection();
        self.caret = 0;
    }

    /// Extend the selection to its end.
    fn extend_end(&mut self) {
        self.start_selection();
        self.caret = self.input_len();
    }

    /// Select all text in the field, with the caret at the end.
    fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.input_len();
    }

    fn insert_newline(&mut self) {
        self.snapshot_field();
        self.cut_selection();
        let at = self.byte_of(self.caret);
        self.input.insert(at, '\n');
        self.caret += 1;
    }

    fn insert_raw(&mut self, c: char) -> bool {
        let at = self.byte_of(self.caret);
        let Some(c) = rgy_launcher::query::field_char(c, &self.input[..at]) else {
            return false;
        };
        self.input.insert(at, c);
        self.caret += 1;
        true
    }

    fn insert(&mut self, c: char) {
        let had_selection = self.anchor.is_some() && self.selection().is_some();
        let check_at = if had_selection {
            self.byte_of(self.selection().map(|(a, _)| a).unwrap_or(0))
        } else {
            self.byte_of(self.caret)
        };
        if !had_selection && rgy_launcher::query::field_char(c, &self.input[..check_at]).is_none() {
            return;
        }
        self.snapshot_field();
        // Typing over a selection replaces it.
        self.cut_selection();
        let _ = self.insert_raw(c);
    }

    /// Insert every character of a string at the caret.
    ///
    /// A clipboard paste arrives as text, not as keys: the field takes it
    /// character by character so the caret and the byte offsets stay the
    /// ones [`App::insert`] maintains.
    fn insert_str(&mut self, s: &str) {
        if s.is_empty() && self.selection().is_none() {
            return;
        }
        self.snapshot_field();
        self.cut_selection();
        for c in s.chars() {
            let _ = self.insert_raw(c);
        }
    }

    /// Delete the character before the caret.
    ///
    /// False when there was nothing to delete — the caret is at the start
    /// of the field — and a deletion that deletes nothing must not cost
    /// the round-trip to the daemon that a real edit costs.
    fn delete_before_caret(&mut self) -> bool {
        if self.selection().is_some() {
            self.snapshot_field();
            return self.cut_selection();
        }
        if self.caret == 0 {
            return false;
        }
        self.snapshot_field();
        let start = self.byte_of(self.caret - 1);
        let end = self.byte_of(self.caret);
        self.input.replace_range(start..end, "");
        self.caret -= 1;
        true
    }

    /// Delete the character at the caret.
    ///
    /// The forward deletion: the character under the caret goes, and the
    /// one before it stays. False when the caret is at the end of the
    /// field and there is nothing under it.
    fn delete_at_caret(&mut self) -> bool {
        if self.selection().is_some() {
            self.snapshot_field();
            return self.cut_selection();
        }
        let start = self.byte_of(self.caret);
        if start >= self.input.len() {
            return false;
        }
        self.snapshot_field();
        let end = self.byte_of(self.caret + 1);
        self.input.replace_range(start..end, "");
        true
    }

    /// The word deletion before the caret.
    ///
    /// The default `Ctrl+W` and `Ctrl+Backspace` reach it, and so does
    /// whatever shortcut the user bound to it.
    ///
    /// The word's own separator **stays** and the whitespace next to the
    /// caret goes with the word: the word before it and this one are two
    /// words, and a deletion that glues them together is a deletion that
    /// made one word where there were two. The caret lands where
    /// [`App::word_left`] would put it — the two keys agree about where
    /// a word begins, or the field answers two different questions about
    /// the same word. This is the rule the shared model follows too, and
    /// the same key must do the same thing in the terminal and in the
    /// window.
    ///
    /// False when the caret is at the start of the field: there is no word
    /// there to delete.
    fn delete_word(&mut self) -> bool {
        let caret_byte = self.byte_of(self.caret);
        let head = &self.input[..caret_byte];
        let trimmed = head.trim_end();
        // The word starts after its separator, and the separator stays.
        let cut = match trimmed.rfind([' ', '\n', '\\', '/']) {
            Some(i) => {
                let word = trimmed[..=i].trim_end_matches([' ', '\n', '\\', '/']);
                word.len() + (trimmed[..=i].len() - word.len())
            }
            None => 0,
        };
        if cut >= caret_byte {
            return false;
        }
        self.snapshot_field();
        let caret = self.input[..cut].chars().count();
        self.input.replace_range(cut..caret_byte, "");
        self.caret = caret;
        self.anchor = None;
        true
    }

    /// The word deletion after the caret.
    ///
    /// The default `Ctrl+Delete` reaches it, and so does whatever
    /// shortcut the user bound to it.
    ///
    /// The mirror of [`App::delete_word`], with the same convention: the
    /// whitespace next to the caret goes with the word (`trim_start` here,
    /// `trim_end` there) and the word is the run of characters up to the
    /// next separator — the same run [`App::word_right`] walks to. The
    /// caret stays where it is and the text in front of it does not move.
    ///
    /// False when there was nothing to delete: nothing after the caret, or
    /// a word already gone.
    fn delete_word_forward(&mut self) -> bool {
        let start = self.byte_of(self.caret);
        if start >= self.input.len() {
            return false;
        }
        self.snapshot_field();
        self.anchor = None;
        let tail = &self.input[start..];
        let body = tail.trim_start_matches([' ', '\n', '\\', '/']);
        if body.is_empty() {
            // Only separators (or nothing) after the caret: the backward
            // deletion takes that shape as a word-less head, but with
            // nothing to reach there is no word, so the whitespace is the
            // thing that goes.
            self.input.truncate(start);
            return true;
        }
        let lead = tail.len() - body.len();
        let end = start + lead + body.find([' ', '\n', '\\', '/']).unwrap_or(body.len());
        self.input.replace_range(start..end, "");
        true
    }

    fn word_left_caret(&self) -> usize {
        let head = &self.input[..self.byte_of(self.caret)];
        let start = head
            .trim_end()
            .rfind([' ', '\n', '\\', '/'])
            .map(|i| i + 1)
            .unwrap_or(0);
        self.input[..start].chars().count()
    }

    fn word_right_caret(&self) -> usize {
        let start = self.byte_of(self.caret);
        let tail = &self.input[start..];
        let body = tail.trim_start_matches([' ', '\n', '\\', '/']);
        if body.is_empty() {
            return self.input_len();
        }
        let lead = tail.len() - body.len();
        let end = start + lead + body.find([' ', '\n', '\\', '/']).unwrap_or(body.len());
        self.input[..end].chars().count()
    }

    /// The caret to the start of the word before it.
    ///
    /// The default `Ctrl+Left` reaches it, and so does whatever shortcut
    /// the user bound to it. A word is what [`App::delete_word`] cuts
    /// back to, so the two keys agree about where it begins.
    fn word_left(&mut self) {
        self.caret = self.word_left_caret();
    }

    /// The caret to the end of the word after it, the run of
    /// characters up to the next separator.
    ///
    /// The default `Ctrl+Right` reaches it, and so does whatever
    /// shortcut the user bound to it.
    fn word_right(&mut self) {
        self.caret = self.word_right_caret();
    }

    /// Extend the selection to the start of the word before the caret (`Ctrl+Shift+Left`).
    fn extend_word_left(&mut self) {
        self.start_selection();
        self.caret = self.word_left_caret();
    }

    /// Extend the selection to the end of the word after the caret (`Ctrl+Shift+Right`).
    fn extend_word_right(&mut self) {
        self.start_selection();
        self.caret = self.word_right_caret();
    }

    /// Tab: finish the word the caret ends — a command word on a `>`-line,
    /// a filter word in a search — by the launcher's own rule, which the
    /// window follows too. False when there was nothing to finish.
    fn complete_word(&mut self) -> bool {
        let caret_byte = self.byte_of(self.caret);
        // Only at the end of a word: the next character is a separator or
        // nothing, and a completion inside a word would be typed over what
        // the user is editing.
        let rest_of_line = &self.input[caret_byte..];
        if rest_of_line
            .chars()
            .next()
            .is_some_and(|c| !matches!(c, ' ' | '\\' | '/'))
        {
            return false;
        }
        let text = self.input.clone();
        let rest = match text
            .trim_start()
            .strip_prefix(rgy_launcher::commands::COMMAND_PREFIX)
        {
            Some(word) => {
                if word.chars().any(char::is_whitespace) {
                    return false;
                }
                rgy_launcher::commands::completion(word)
            }
            None => {
                let start = text[..caret_byte].rfind(' ').map(|i| i + 1).unwrap_or(0);
                rgy_launcher::query::filter_completion(&text[start..caret_byte])
            }
        };
        let Some(rest) = rest else {
            return false;
        };
        self.insert_str(rest);
        true
    }

    /// Empty the field.
    ///
    /// False when the field was already empty: a key that empties an
    /// empty field has changed nothing, and nothing changed is no
    /// question for the daemon.
    fn clear(&mut self) -> bool {
        if self.input.is_empty() {
            return false;
        }
        self.snapshot_field();
        self.input.clear();
        self.caret = 0;
        self.anchor = None;
        true
    }

    /// Keep the selection on a real entry and the viewport scrolled to it.
    fn clamp_selection(&mut self) {
        if self.results.is_empty() {
            self.selected = 0;
            self.top = 0;
            return;
        }
        self.selected = self.selected.min(self.results.len() - 1);
        let height = self.page.max(1);
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + height {
            self.top = self.selected + 1 - height;
        }
        self.request_selected_meta();
    }

    fn selected_path(&self) -> Option<String> {
        self.results.get(self.selected).cloned()
    }

    fn selected_line(&self) -> u32 {
        self.lines.get(self.selected).copied().unwrap_or(0)
    }

    /// Whether the query is a command line.
    ///
    /// A command line is not a search: the daemon would look for the
    /// literal text of the line — ">folder" — and answer nothing, while
    /// the line is a command.
    fn is_command(&self) -> bool {
        rgy_launcher::commands::is_command(&self.input)
    }

    /// The action the command line names, if it names one.
    fn command(&self) -> Option<LauncherAction> {
        rgy_launcher::commands::command_for(&self.input).map(|c| c.action)
    }

    /// The query before the one on the field, out of the history.
    ///
    /// The field is filled with it and the question is asked again, the
    /// way a query typed by hand is. False when there is none older: the
    /// field stays what it holds, and the daemon is not asked a question
    /// nobody asked.
    fn recall_older(&mut self) -> bool {
        self.recall(true)
    }

    /// The query after the one on the field.
    ///
    /// Past the newest the field is what the user was typing when the walk
    /// began: the half-typed query is not lost for having looked at the
    /// history. False when there is no walk.
    fn recall_newer(&mut self) -> bool {
        self.recall(false)
    }

    /// Put a recalled query on the field, and say whether the field changed.
    ///
    /// The two answers are not the same question: a recall can put on the
    /// field the very text that is already there — the user's draft was
    /// the newest query — and then the walk moved and nothing else did.
    /// The terminal asks nothing about a field that did not change, the
    /// way the window does.
    ///
    /// The caret goes to the end of the recalled text: the query is the
    /// whole text, and a caret in the middle of it is a caret in a word
    /// the user did not stop at.
    fn recall(&mut self, older: bool) -> bool {
        let before = self.input.clone();
        let recalled = if older {
            self.queries.older(&before)
        } else {
            self.queries.newer(&before)
        };
        let Some(text) = recalled else {
            return false;
        };
        if text == before {
            return false;
        }
        self.snapshot_field();
        self.input = text;
        self.caret = self.input_len();
        self.anchor = None;
        true
    }

    /// Remember the query the used result came from.
    ///
    /// A query is kept when its answer was **used** — a result of it was
    /// opened — and not when it was merely typed: a field that remembers
    /// every half word is a history nobody can walk.
    ///
    /// The question remembered is the one the rows answer and not the
    /// field's: a command line (`>open`) has its search in the rows, and
    /// the rows on the screen are the answer to the question the opened
    /// result came from.
    fn remember_query(&mut self) {
        let Some(question) = self.rows_query.clone() else {
            return;
        };
        if !self.queries.record(&question) {
            return;
        }
        let queries = self.queries.clone();
        // The write is the machine's, and it is the machine's thread too:
        // the store is behind a lock that can be held for seconds, and the
        // terminal cannot wait for it with the frame on the screen. A write
        // that cannot be made is said when the session is over.
        let _ = self.runner.save_queries(&queries);
    }

    /// Do one of the launcher's actions to the selected result.
    ///
    /// `true` when the session is over. Without a machine `Open` ends it,
    /// because the terminal has no window to open a file in and prints
    /// the path instead — which is what `Enter` does too. With a
    /// [`Runner`] every action carries itself out and says what it did in
    /// a notice, and the session stays: printing a path and leaving is
    /// the picker's `Action::Choose`, not an action from a menu.
    fn run_action(&mut self, action: LauncherAction) -> bool {
        // The settings are the launcher's own editable panel when a machine
        // is behind the terminal; without one they stay the honest notice
        // that says where the file is.
        if action == LauncherAction::Settings {
            if self.runner.available() {
                self.settings = self.runner.settings();
                self.held = self.runner.overrides();
                // The panel is the file's, so the tabs it shows are the
                // file's too: the model follows them.
                self.take_tabs();
                self.app.set_settings_category(SettingsCategory::All);
                self.app.set_settings_filtering(false);
                self.settings_panel = Some(0);
                self.notice = None;
                self.action_menu = None;
                // A capture belongs to the panel that was open: a panel
                // that is opened afresh is not waiting for a key.
                self.capturing = None;
                self.editing = None;
                return false;
            }
            let text = Text::for_lang(self.lang);
            let where_ = rgy_proto::endpoint::cache_dir()
                .map(|cache| {
                    let path = cache.join("rgy").join("settings.tsv");
                    path.to_string_lossy().into_owned()
                })
                .unwrap_or_else(|| "?".to_string());
            self.notice = Some(Notice {
                title: text.terminal_settings.to_string(),
                lines: vec![text.terminal_settings_file.replace("{}", &where_)],
                preview: None,
            });
            return false;
        }
        // The menu is not an action **on** a row: it is the list of the
        // actions and the keys that do them. With a machine and a selected
        // result it becomes an interactive menu; without one it stays the
        // launcher's only legend, which acts on no row and must never say
        // "nothing to act on" — the empty box is exactly where a user goes
        // to learn the keys.
        if action == LauncherAction::Menu {
            // A machine and a row make an interactive menu; either one
            // missing leaves the legend, which is the launcher's only
            // list of keys and needs no row to be shown.
            let row = if self.runner.available() {
                self.selected_path()
            } else {
                None
            };
            if let Some(path) = row {
                let actions = LauncherAction::for_kind(IconInfo::of(&path)).to_vec();
                self.action_menu = Some(ActionMenu {
                    path,
                    actions,
                    selected: 0,
                });
                self.notice = None;
                self.settings_panel = None;
                // The menu takes the keyboard, and a capture waiting for a
                // key would swallow the first one the menu is given.
                self.capturing = None;
                return false;
            }
            self.notice = Some(Notice::menu(
                self.lang,
                self.runner.available(),
                &self.settings.bindings,
            ));
            return false;
        }
        // The daemon is nobody's row, like the settings. With a machine
        // behind it the terminal starts the daemon the window starts — the
        // same tool, the same words — and says what it is doing; a
        // terminal with no machine keeps the honest sentence that names
        // the command to type.
        if action == LauncherAction::StartDaemon {
            self.action_menu = None;
            self.settings_panel = None;
            let title = rgy_launcher::Action::StartDaemon.label(self.lang);
            let line = if self.runner.available() {
                match self.runner.start_daemon() {
                    Ok(said) => {
                        self.daemon_said = said.clone();
                        said
                    }
                    Err(reason) => reason,
                }
            } else {
                Text::for_lang(self.lang).notice_daemon.to_string()
            };
            self.notice = Some(Notice::outcome(title, line));
            return false;
        }
        self.action_menu = None;
        self.settings_panel = None;
        if action == LauncherAction::Vision {
            self.cancel_theme_picker();
            self.action_menu = None;
            self.help_scroll = None;
            self.capturing = None;
            self.editing = None;
            if self.runner.available() {
                self.settings = self.runner.settings();
                self.held = self.runner.overrides();
                self.take_tabs();
                self.app.set_settings_category(SettingsCategory::Appearance);
                self.app.set_settings_filtering(true);
                for c in "vision".chars() {
                    self.app.push_settings_filter(c);
                }
                self.settings_panel = Some(0);
                self.notice = None;
            } else {
                let text = Text::for_lang(self.lang);
                self.notice = Some(Notice::outcome(
                    text.action_vision,
                    text.desc_vision_profile.to_string(),
                ));
            }
            return false;
        }
        if action == LauncherAction::AdaptBackdrop {
            let text = Text::for_lang(self.lang);
            self.notice = Some(Notice::outcome(
                text.action_adapt_backdrop,
                text.notice_adapt_terminal.to_string(),
            ));
            return false;
        }
        if action == LauncherAction::Stars {
            self.cancel_theme_picker();
            self.action_menu = None;
            self.settings_panel = None;
            self.snapshot_field();
            self.input = String::from("star:");
            self.caret = self.input_len();
            self.anchor = None;
            self.notice = None;
            self.search();
            return false;
        }
        if action == LauncherAction::Theme {
            self.cancel_theme_picker();
            self.action_menu = None;
            self.settings_panel = None;
            self.help_scroll = None;
            self.capturing = None;
            self.editing = None;
            let text = Text::for_lang(self.lang);
            let arg = self
                .input
                .trim()
                .strip_prefix(">theme")
                .or_else(|| self.input.trim().strip_prefix("/theme"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let all_names = self.all_theme_names();
            if let Some(arg) = arg {
                if all_names.iter().any(|n| n == &arg) {
                    if self.held.holds("tui.theme") {
                        self.notice = Some(Notice::outcome(
                            text.action_theme,
                            text.theme_held_by_json.to_string(),
                        ));
                    } else {
                        self.settings.tui.template = arg.clone();
                        self.apply_tui_palette();
                        let applied = text.theme_applied.replace("{name}", &arg);
                        if self.runner.available() {
                            self.save_settings(&applied);
                        } else {
                            self.notice = Some(Notice::outcome(text.action_theme, applied));
                        }
                    }
                } else {
                    let needle = arg.to_ascii_lowercase();
                    let mut matches: Vec<String> = all_names
                        .iter()
                        .filter(|n| n.to_ascii_lowercase().starts_with(&needle))
                        .cloned()
                        .collect();
                    for name in &all_names {
                        if !name.to_ascii_lowercase().starts_with(&needle)
                            && name.to_ascii_lowercase().contains(&needle)
                        {
                            matches.push(name.clone());
                        }
                    }
                    if matches.is_empty() {
                        self.notice = Some(Notice::outcome(
                            text.action_theme,
                            text.theme_unknown.replace("{name}", &arg),
                        ));
                    } else {
                        self.open_theme_picker(matches);
                    }
                }
            } else {
                self.open_theme_picker(all_names);
            }
            return false;
        }
        if action == LauncherAction::SaveTab {
            let text = Text::for_lang(self.lang);
            if self.settings.tabs.len() >= Tabs::MAX {
                self.notice = Some(Notice::outcome(
                    text.action_save_tab,
                    text.new_tab_full.replace("{count}", &Tabs::MAX.to_string()),
                ));
                return false;
            }
            let raw = self.input.trim().to_string();
            let is_cmd = raw.starts_with('>') || raw.starts_with('/');
            let label = if raw.is_empty() || is_cmd {
                format!("Tab {}", self.settings.tabs.len() + 1)
            } else {
                raw.chars().take(18).collect()
            };
            let filters = if is_cmd { String::new() } else { raw };
            self.settings
                .tabs
                .push(rgy_launcher::tabs::Tab::with(&label, &filters));
            self.take_tabs();
            let saved = text.tab_saved.replace("{name}", &label);
            if self.runner.available() {
                self.save_settings(&saved);
            } else {
                self.notice = Some(Notice::outcome(text.action_save_tab, saved));
            }
            return false;
        }
        if action == LauncherAction::NewTab {
            if self.is_command() {
                self.input.clear();
                self.caret = 0;
                self.anchor = None;
            }
            self.open_new_tab();
            return false;
        }
        if action == LauncherAction::EditTab {
            if self.is_command() {
                self.input.clear();
                self.caret = 0;
                self.anchor = None;
            }
            self.open_edit_tab(self.tabs.active());
            return false;
        }
        if action == LauncherAction::DuplicateTab {
            if self.is_command() {
                self.input.clear();
                self.caret = 0;
                self.anchor = None;
            }
            if self.duplicate_active_tab() == Action::Edited {
                self.search();
            }
            return false;
        }
        if action == LauncherAction::ReopenTab {
            if self.is_command() {
                self.input.clear();
                self.caret = 0;
                self.anchor = None;
            }
            if self.reopen_closed_tab() == Action::Edited {
                self.search();
            }
            return false;
        }
        if action == LauncherAction::PinTab {
            if self.is_command() {
                self.input.clear();
                self.caret = 0;
                self.anchor = None;
            }
            if self.toggle_pin_active_tab() == Action::Edited {
                self.search();
            }
            return false;
        }
        if action == LauncherAction::CloseOtherTabs {
            if self.is_command() {
                self.input.clear();
                self.caret = 0;
                self.anchor = None;
            }
            if self.close_other_tabs() == Action::Edited {
                self.search();
            }
            return false;
        }
        if action == LauncherAction::ToggleMode {
            let trimmed = self.input.trim_start();
            if trimmed.starts_with('>') || trimmed.starts_with('/') {
                return false;
            }
            let mode = SearchMode::of_query(&self.input).next();
            let next = mode.apply_to_query(&self.input);
            if next != self.input {
                self.snapshot_field();
                self.input = next;
                self.caret = self.input_len();
                self.anchor = None;
                self.search();
            }
            return false;
        }
        if action == LauncherAction::ToggleSplit {
            // The picture refuses the pane below 100 columns: a key that
            // flips the flag there does nothing visible and says nothing.
            // The refusal is the sentence, and the flag stays as it was.
            if !self.split_preview && self.last_width < 100 {
                self.notice = Some(Notice::outcome(
                    Text::for_lang(self.lang).notice_split_narrow,
                    String::new(),
                ));
                return false;
            }
            self.split_preview = !self.split_preview;
            if self.split_preview {
                self.sync_split_preview();
            }
            return false;
        }
        let Some(path) = self.menu_path.take().or_else(|| self.selected_path()) else {
            // Nothing to act on is something to say: a command that does
            // nothing and says nothing is a launcher the user cannot
            // tell from a frozen one.
            self.notice = Some(Notice::nothing(self.lang));
            return false;
        };

        // No machine: the old notices stay true, word for word. `Open`
        // ends the session and prints the path — the picker contract —
        // and the others say what the terminal can and cannot do. Every
        // existing test starts here.
        if !self.runner.available() {
            return match action {
                LauncherAction::Open => {
                    // The answer was used: the path is printed and the
                    // session ends, and the query that produced it is
                    // remembered.
                    self.remember_query();
                    true
                }
                LauncherAction::OpenFolder => {
                    self.notice = Some(Notice::folder(&path, self.lang));
                    false
                }
                LauncherAction::OpenTerminal => {
                    let folder = LauncherAction::folder_of(&path);
                    let line = Text::for_lang(self.lang)
                        .notice_no_terminal
                        .replace("{}", folder);
                    self.notice = Some(Notice::outcome(
                        Text::for_lang(self.lang).notice_terminal_title,
                        line,
                    ));
                    false
                }
                LauncherAction::CopyPath => {
                    self.notice = Some(Notice::copy(&path, self.lang));
                    false
                }
                LauncherAction::CopyName => {
                    self.notice =
                        Some(Notice::copy(LauncherAction::file_name_of(&path), self.lang));
                    false
                }
                LauncherAction::CopyFolder => {
                    self.notice = Some(Notice::copy(LauncherAction::folder_of(&path), self.lang));
                    false
                }
                LauncherAction::Preview => {
                    self.start_preview(&path, self.selected_line());
                    false
                }
                LauncherAction::OpenEditor => {
                    let text = Text::for_lang(self.lang);
                    self.notice = Some(Notice::outcome(
                        text.open_editor,
                        text.editor_failed.replace("{e}", "editor not configured"),
                    ));
                    false
                }
                LauncherAction::CopyContent => {
                    self.copy_file_content(&path);
                    false
                }
                LauncherAction::Ignore => {
                    self.ignore_in_rgyignore(&path);
                    false
                }
                // The menu, the settings and the daemon were taken above, before
                // a row was asked for; the arms keep the match exhaustive.
                LauncherAction::Menu
                | LauncherAction::Settings
                | LauncherAction::StartDaemon
                | LauncherAction::Stars
                | LauncherAction::Theme
                | LauncherAction::SaveTab
                | LauncherAction::NewTab
                | LauncherAction::EditTab
                | LauncherAction::DuplicateTab
                | LauncherAction::ReopenTab
                | LauncherAction::PinTab
                | LauncherAction::CloseOtherTabs
                | LauncherAction::ToggleMode
                | LauncherAction::ToggleSplit
                | LauncherAction::Vision
                | LauncherAction::AdaptBackdrop => false,
            };
        }

        // A machine: carry the action out, then say what happened. An
        // action result replaces the panel it came from, so no stale menu
        // or settings panel stays over the notice.
        let text = Text::for_lang(self.lang);
        self.action_menu = None;
        self.settings_panel = None;
        match action {
            LauncherAction::Open => {
                let opened = self.runner.open(&path);
                let line = match opened {
                    Ok(()) => {
                        // The answer was used: the file is open, and the
                        // query that produced it is remembered.
                        self.remember_query();
                        fill(text.notice_opened, &[&path])
                    }
                    Err(reason) => fill(text.notice_open_failed, &[&path, &reason]),
                };
                self.notice = Some(Notice::outcome(text.notice_open_title, line));
            }
            LauncherAction::OpenFolder => {
                let opened = self.runner.open_folder(&path);
                let line = match opened {
                    Ok(()) => {
                        // The folder of the result was opened: the answer
                        // was used, the same way opening the result uses
                        // it.
                        self.remember_query();
                        fill(text.notice_folder_opened, &[&path])
                    }
                    Err(reason) => fill(text.notice_folder_failed, &[&path, &reason]),
                };
                self.notice = Some(Notice::outcome(text.notice_folder_title, line));
            }
            LauncherAction::OpenTerminal => {
                let opened = self.runner.open_terminal(&path);
                let line = match opened {
                    Ok(()) => {
                        self.remember_query();
                        text.notice_terminal_opened.replace("{}", &path)
                    }
                    Err(reason) => fill(text.notice_terminal_failed, &[&path, &reason]),
                };
                self.notice = Some(Notice::outcome(text.notice_terminal_title, line));
            }
            LauncherAction::CopyPath => {
                let line = match self.runner.copy_path(&path) {
                    // The machine says what it did, in the vocabulary's
                    // words: a terminal that does not take OSC 52 did not
                    // get the path, and the sentence it asked for says
                    // what it wrote rather than what it hopes happened.
                    Ok(word) => fill(word, &[&path]),
                    Err(reason) => fill(text.notice_copy_failed, &[&path, &reason]),
                };
                self.notice = Some(Notice::outcome(text.notice_copy_title, line));
            }
            LauncherAction::CopyName => {
                let name = LauncherAction::file_name_of(&path);
                let line = match self.runner.copy_path(name) {
                    Ok(word) => fill(word, &[name]),
                    Err(reason) => fill(text.notice_copy_failed, &[name, &reason]),
                };
                self.notice = Some(Notice::outcome(text.notice_copy_title, line));
            }
            LauncherAction::CopyFolder => {
                let folder = LauncherAction::folder_of(&path);
                let line = match self.runner.copy_path(folder) {
                    Ok(word) => fill(word, &[folder]),
                    Err(reason) => fill(text.notice_copy_failed, &[folder, &reason]),
                };
                self.notice = Some(Notice::outcome(text.notice_copy_title, line));
            }
            LauncherAction::Preview => {
                // The layout setting is the user's word: with `split`
                // configured, the preview key opens the pane the setting
                // names, the same answer the window gives.
                if self.settings.preview_layout == PreviewLayout::Split {
                    self.split_preview = true;
                    self.sync_split_preview();
                } else {
                    self.start_preview(&path, self.selected_line());
                }
            }
            LauncherAction::OpenEditor => {
                if self.runner.editor_needs_terminal() {
                    self.pending_editor = Some(path);
                } else {
                    let text = Text::for_lang(self.lang);
                    let line = match self.runner.open_editor(&path) {
                        Ok(()) => {
                            self.remember_query();
                            fill(text.notice_opened, &[&path])
                        }
                        Err(reason) => text.editor_failed.replace("{e}", &reason),
                    };
                    self.notice = Some(Notice::outcome(text.open_editor, line));
                }
            }
            LauncherAction::CopyContent => {
                self.copy_file_content(&path);
            }
            LauncherAction::Ignore => {
                self.ignore_in_rgyignore(&path);
            }
            // The menu, the settings and the daemon are handled above; the
            // arms keep the match exhaustive over the whole action.
            LauncherAction::Menu
            | LauncherAction::Settings
            | LauncherAction::StartDaemon
            | LauncherAction::Stars
            | LauncherAction::Theme
            | LauncherAction::SaveTab
            | LauncherAction::NewTab
            | LauncherAction::EditTab
            | LauncherAction::DuplicateTab
            | LauncherAction::ReopenTab
            | LauncherAction::PinTab
            | LauncherAction::CloseOtherTabs
            | LauncherAction::ToggleMode
            | LauncherAction::ToggleSplit
            | LauncherAction::Vision
            | LauncherAction::AdaptBackdrop => {}
        }
        false
    }

    fn ignore_in_rgyignore(&mut self, path: &str) {
        let text = Text::for_lang(self.lang);
        let is_dir = std::path::Path::new(path).is_dir() || path.ends_with(['/', '\\']);
        let line = match crate::ignore_edit::append_to_rgyignore(path, is_dir) {
            Ok((_, pattern)) => {
                let mut keep_idx = Vec::with_capacity(self.results.len());
                for (i, candidate) in self.results.iter().enumerate() {
                    if !crate::ignore_edit::path_matches_ignored(candidate, path, is_dir) {
                        keep_idx.push(i);
                    }
                }
                if keep_idx.len() != self.results.len() {
                    let old_results = std::mem::take(&mut self.results);
                    let old_matched = std::mem::take(&mut self.matched);
                    let old_clouds = std::mem::take(&mut self.clouds);
                    let old_lines = std::mem::take(&mut self.lines);
                    let old_contexts = std::mem::take(&mut self.contexts);
                    for i in keep_idx {
                        if let Some(p) = old_results.get(i) {
                            self.results.push(p.clone());
                        }
                        self.matched
                            .push(old_matched.get(i).cloned().unwrap_or_default());
                        self.clouds
                            .push(old_clouds.get(i).copied().unwrap_or(false));
                        self.lines.push(old_lines.get(i).copied().unwrap_or(0));
                        self.contexts
                            .push(old_contexts.get(i).cloned().unwrap_or_default());
                    }
                    self.total = self.results.len();
                    if self.results.is_empty() {
                        self.selected = 0;
                        self.top = 0;
                    } else {
                        self.selected = self.selected.min(self.results.len() - 1);
                    }
                    self.sync_split_preview();
                }
                text.notice_ignored.replace("{pattern}", &pattern)
            }
            Err(e) => text.notice_ignore_failed.replace("{e}", &e),
        };
        self.notice = Some(Notice::outcome(text.action_ignore, line));
    }

    /// Ask for the preview of a path, and say that it is being read.
    ///
    /// The read is the machine's work: it happens on the previewer's
    /// thread, and the panel says "reading…" meanwhile. The answer comes
    /// when it is ready — the loop looks for it between the keys.
    fn start_preview(&mut self, path: &str, line: u32) {
        self.previewing = Some(path.to_string());
        self.previewing_line = line;
        self.preview_path = Some(path.to_string());
        self.notice = Some(Notice::preview_pending(path, self.lang));
        self.previewer.ask(path, self.lang, line);
    }

    fn all_theme_names(&self) -> Vec<String> {
        let mut names = vec![String::from(Theme::AUTO)];
        for &builtin in &Theme::names() {
            names.push(builtin.to_string());
        }
        for (custom, _) in self.runner.custom_themes() {
            if !names.iter().any(|n| n == &custom) {
                names.push(custom);
            }
        }
        names
    }

    fn resolve_named_theme_with(
        &self,
        custom: &[(String, Theme)],
        name: &str,
        default: Theme,
    ) -> Theme {
        let target = if Theme::is_auto(name) {
            if self.runner.system_is_light() {
                self.settings.theme_light.as_str()
            } else {
                self.settings.theme_dark.as_str()
            }
        } else {
            name
        };
        custom
            .iter()
            .find(|(n, _)| n == target)
            .map(|(_, t)| *t)
            .or_else(|| Theme::named(target))
            .unwrap_or(default)
    }

    fn resolve_named_theme(&self, name: &str, default: Theme) -> Theme {
        let custom = self.runner.custom_themes();
        self.resolve_named_theme_with(&custom, name, default)
    }

    fn resolve_tui_theme_with(&self, custom: &[(String, Theme)]) -> Theme {
        let base_name = if Theme::is_auto(&self.settings.tui.template) {
            if self.runner.system_is_light() {
                self.settings.theme_light.as_str()
            } else {
                self.settings.theme_dark.as_str()
            }
        } else {
            self.settings.tui.template.as_str()
        };
        let custom_refs: Vec<(&str, Theme)> =
            custom.iter().map(|(n, t)| (n.as_str(), *t)).collect();
        let mut temp = self.settings.tui.clone();
        temp.template = base_name.to_string();
        let base = temp.theme_with_custom(Theme::MIDNIGHT, &custom_refs);
        rgy_launcher::vision::apply_vision(base, &self.settings.vision)
    }

    fn resolve_tui_theme(&self) -> Theme {
        let custom = self.runner.custom_themes();
        self.resolve_tui_theme_with(&custom)
    }

    fn copy_file_content(&mut self, path: &str) {
        let text = Text::for_lang(self.lang);
        if let Some(reason) =
            rgy_launcher::Action::CopyContent.refusal(IconInfo::of(path), self.lang)
        {
            self.notice = Some(Notice::outcome(text.copy_content, reason));
            return;
        }
        self.copying_content = Some(path.to_string());
        self.notice = Some(Notice::preview_pending(path, self.lang));
        self.previewer.ask_copy_content(path, self.lang);
    }

    fn apply_tui_palette(&mut self) {
        self.palette = Palette::of(self.resolve_tui_theme());
        self.painted.clear();
    }

    fn sync_split_preview(&mut self) {
        if !self.split_preview {
            return;
        }
        let Some(path) = self.selected_path() else {
            self.split_data = None;
            self.previewing_split = None;
            return;
        };
        if self
            .split_data
            .as_ref()
            .is_some_and(|(cached, _)| cached == &path)
        {
            return;
        }
        if self.previewing_split.as_deref() != Some(path.as_str()) {
            self.previewing_split = Some(path.clone());
            self.previewer.ask(&path, self.lang, self.selected_line());
        }
    }

    fn try_browse_directory(&mut self) -> bool {
        let raw = self.input.trim();
        if raw.starts_with('/') && !raw[1..].contains('/') && raw != "/" {
            return false;
        }
        if !rgy_launcher::query::is_path_browse_query(raw) {
            return false;
        }
        let home = std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_default();
        let expanded =
            if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
                let sep = std::path::MAIN_SEPARATOR;
                if rest.is_empty() {
                    format!("{home}{sep}")
                } else {
                    format!("{home}{sep}{rest}")
                }
            } else {
                raw.to_string()
            };
        let (dir_str, prefix) = if expanded.ends_with(['/', '\\']) {
            (expanded.as_str(), "")
        } else {
            match expanded.rfind(['/', '\\']) {
                Some(0) => ("/", &expanded[1..]),
                Some(pos) if pos == 2 && expanded.as_bytes().get(1) == Some(&b':') => {
                    (&expanded[..=pos], &expanded[pos + 1..])
                }
                Some(pos) => (&expanded[..=pos], &expanded[pos + 1..]),
                None => return false,
            }
        };
        let Ok(read_dir) = std::fs::read_dir(dir_str) else {
            return false;
        };
        let needle = prefix.to_ascii_lowercase();
        let limit = self.request_limit();
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !needle.is_empty() && !name.to_ascii_lowercase().starts_with(&needle) {
                continue;
            }
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let mut full = entry.path().to_string_lossy().into_owned();
            if is_dir && !full.ends_with(['/', '\\']) {
                full.push(std::path::MAIN_SEPARATOR);
            }
            if is_dir {
                dirs.push(full);
            } else {
                files.push(full);
            }
        }
        dirs.sort_by_key(|a| a.to_ascii_lowercase());
        files.sort_by_key(|a| a.to_ascii_lowercase());
        dirs.extend(files);
        dirs.truncate(limit);
        self.results = dirs;
        self.matched = vec![Vec::new(); self.results.len()];
        self.clouds = vec![false; self.results.len()];
        self.lines = vec![0; self.results.len()];
        self.contexts = vec![String::new(); self.results.len()];
        self.total = self.results.len();
        self.layer = Some(Layer::Names);
        self.backend = None;
        self.pack_store = false;
        self.partial = false;
        self.filtered = true;
        self.warnings.clear();
        self.selected = 0;
        self.top = 0;
        true
    }

    fn copy_marked_paths(&mut self) -> bool {
        if self.marked.is_empty() {
            return false;
        }
        let text = Text::for_lang(self.lang);
        let joined = self.marked.join("\n");
        let count = self.marked.len().to_string();
        if self.runner.available() {
            let line = match self.runner.copy_path(&joined) {
                Ok(_) => {
                    self.marked.clear();
                    text.marked_copied.replace("{count}", &count)
                }
                Err(reason) => fill(text.notice_copy_failed, &[&joined, &reason]),
            };
            self.notice = Some(Notice::outcome(text.notice_copy_title, line));
        } else {
            self.marked.clear();
            self.notice = Some(Notice::copy(&joined, self.lang));
        }
        true
    }

    fn batch_star_marked(&mut self) -> bool {
        if self.marked.is_empty() {
            return false;
        }
        let paths: Vec<String> = self.marked.clone();
        let all_starred = paths.iter().all(|p| self.stars.contains(p));
        let mut last_starred = !all_starred;
        for path in &paths {
            let is_starred = self.stars.contains(path);
            if all_starred || !is_starred {
                last_starred = self.stars.toggle(path);
            }
        }
        if let Some(first) = paths.first().cloned() {
            self.say_star(first, last_starred);
        }
        true
    }

    fn request_selected_meta(&mut self) {
        let Some(path) = self.selected_path() else {
            return;
        };
        let lang_key = if !self.tabs.current().lang_order.is_auto() {
            self.tabs.current().lang_order.format_csv()
        } else {
            String::new()
        };
        if let Some((ref c_path, ref c_lang, c_at, _)) = *self.meta_cache.borrow()
            && c_path == &path
            && c_lang == &lang_key
            && c_at.elapsed() < std::time::Duration::from_secs(5)
        {
            return;
        }
        let key = (path.clone(), lang_key.clone());
        if self.meta_requested.as_ref() == Some(&key) {
            return;
        }
        self.meta_requested = Some(key);
        self.previewer.ask_meta(&path, &lang_key);
    }

    fn selected_meta_label(&self) -> Option<String> {
        let path = self.selected_path()?;
        let lang = (!self.tabs.current().lang_order.is_auto())
            .then(|| self.tabs.current().lang_order.format_csv());
        let lang_key = lang.as_deref().unwrap_or("");
        if let Some((ref c_path, ref c_lang, c_at, ref c_val)) = *self.meta_cache.borrow()
            && c_path == &path
            && c_lang == lang_key
            && c_at.elapsed() < std::time::Duration::from_secs(5)
        {
            return c_val.clone();
        }
        let ext = std::path::Path::new(&path)
            .extension()
            .and_then(|e| e.to_str());
        let formatted = rgy_launcher::App::format_item_meta(None, None, ext, lang.as_deref());
        (!formatted.is_empty()).then(|| term::safe_text(&formatted))
    }

    /// Take the news the machine has, if there is any.
    ///
    /// The answer lands only where the pending preview is: the user may
    /// have opened the menu or the settings panel in the meantime, and a
    /// panel that is on the screen is not replaced by an answer to a
    /// question that was asked earlier. The answer for another file is
    /// dropped: the panel is showing this one.
    fn take_news(&mut self) -> bool {
        let mut changed = false;
        while let Some(done) = self.previewer.take() {
            match done {
                PreviewDone::Preview {
                    path,
                    line,
                    preview,
                } => {
                    if self.previewing_split.as_deref() == Some(path.as_str()) {
                        self.split_data = Some((path.clone(), preview.clone()));
                        self.previewing_split = None;
                        changed = true;
                    }
                    if self.previewing.as_deref() != Some(path.as_str())
                        || self.previewing_line != line
                    {
                        continue;
                    }
                    let pending = Notice::preview_pending(&path, self.lang);
                    if self.notice.as_ref() == Some(&pending) {
                        self.notice = Some(Notice::preview_ready(preview, self.lang));
                        changed = true;
                    }
                    self.previewing = None;
                }
                PreviewDone::CopyContent { path, body, error } => {
                    if self.copying_content.as_deref() != Some(path.as_str()) {
                        continue;
                    }
                    self.copying_content = None;
                    let text = Text::for_lang(self.lang);
                    let notice = match error {
                        Some(err) => Notice::outcome(text.copy_content, err),
                        None => {
                            let body = body.unwrap_or_default();
                            if !self.runner.available() {
                                Notice::outcome(text.copy_content, body)
                            } else {
                                let line = match self.runner.copy_path(&body) {
                                    Ok(_) => text.content_copied.to_string(),
                                    Err(reason) => fill(text.notice_copy_failed, &[&path, &reason]),
                                };
                                Notice::outcome(text.copy_content, line)
                            }
                        }
                    };
                    self.notice = Some(notice);
                    changed = true;
                }
                PreviewDone::Meta {
                    path,
                    lang_key,
                    label,
                } => {
                    if self.meta_requested.as_ref() == Some(&(path.clone(), lang_key.clone())) {
                        self.meta_requested = None;
                    }
                    *self.meta_cache.borrow_mut() =
                        Some((path.clone(), lang_key, std::time::Instant::now(), label));
                    if self.selected_path().as_deref() == Some(path.as_str()) {
                        changed = true;
                    }
                }
            }
        }
        // And what the daemon's start had to say, when it has finished: the
        // program runs to the end on the machine's thread, and the panel
        // that said it was starting is where the answer belongs. A panel
        // the user opened in the meantime is not replaced.
        if let Some(said) = self.runner.daemon_news() {
            let title = rgy_launcher::Action::StartDaemon.label(self.lang);
            let pending = Notice::outcome(title, self.daemon_said.clone());
            if self.notice.as_ref() == Some(&pending) {
                self.notice = Some(Notice::outcome(title, said));
                self.daemon_said.clear();
                changed = true;
            }
        }
        changed
    }

    /// Say that the line names a command that does not exist.
    fn say_unknown(&mut self) {
        self.notice = Some(Notice::unknown(&self.input, self.lang));
    }

    /// Whether any panel is on screen: a notice, the actions menu or the
    /// settings panel.
    ///
    /// The three are one thing to the field's keys — a panel that holds
    /// the keyboard — so `Escape` asks about all of them at once.
    fn has_notice(&self) -> bool {
        self.notice.is_some()
            || self.action_menu.is_some()
            || self.settings_panel.is_some()
            || self.help_scroll.is_some()
            || self.theme_picker.is_some()
    }

    /// Open the interactive live-preview theme picker with the given list of templates.
    fn open_theme_picker(&mut self, names: Vec<String>) {
        if names.is_empty() {
            return;
        }
        let original = self.settings.tui.template.clone();
        let selected = names
            .iter()
            .position(|name| name.as_str() == original.as_str())
            .unwrap_or(0);
        self.theme_picker = Some(ThemePicker {
            original,
            selected,
            names,
        });
        self.preview_picker_selection();
    }

    /// Apply the currently highlighted theme live to `self.palette` without saving to disk.
    fn preview_picker_selection(&mut self) {
        let Some(chosen) = self
            .theme_picker
            .as_ref()
            .and_then(|p| p.names.get(p.selected).cloned())
        else {
            return;
        };
        self.settings.tui.template = chosen;
        self.apply_tui_palette();
    }

    /// Restore the theme template that was active before the picker opened.
    fn cancel_theme_picker(&mut self) {
        let Some(picker) = self.theme_picker.take() else {
            return;
        };
        self.settings.tui.template = picker.original;
        self.apply_tui_palette();
    }

    /// Commit the currently highlighted theme in the picker (unless held by `settings.json`).
    fn commit_theme_picker(&mut self) {
        let Some(picker) = self.theme_picker.take() else {
            return;
        };
        let text = Text::for_lang(self.lang);
        let Some(chosen) = picker.names.get(picker.selected).cloned() else {
            self.settings.tui.template = picker.original;
            self.apply_tui_palette();
            return;
        };
        if self.held.holds("tui.theme") {
            self.settings.tui.template = picker.original;
            self.apply_tui_palette();
            self.notice = Some(Notice::outcome(
                text.action_theme,
                text.theme_held_by_json.to_string(),
            ));
            return;
        }
        self.settings.tui.template = chosen.clone();
        self.apply_tui_palette();
        let applied = text.theme_applied.replace("{name}", &chosen);
        if self.runner.available() {
            self.save_settings(&applied);
        } else {
            self.notice = Some(Notice::outcome(text.action_theme, applied));
        }
    }

    /// Take every panel away, if one is open.
    ///
    /// `Escape` closes the panel before it closes the session — the
    /// order the window uses — and an edit closes it too: a panel about
    /// the last thing must not stay over the results of the next.
    fn close_notice(&mut self) {
        self.cancel_theme_picker();
        self.notice = None;
        self.previewing = None;
        self.previewing_line = 0;
        self.preview_path = None;
        self.copying_content = None;
        self.action_menu = None;
        self.menu_path = None;
        self.settings_panel = None;
        self.help_scroll = None;
        self.confirm_delete = false;
        self.confirm_defaults = false;
        self.confirm_import = false;
        // The capture belongs to the panel: a panel that is gone cannot
        // be waiting for a key, and a capture that outlived its panel
        // would swallow the next key the user pressed.
        self.capturing = None;
        // And so does the editing of a tab's row: a panel that is gone has
        // no row to type into, and the keys would go nowhere.
        self.editing = None;
    }

    /// Bring the palette in line with the field.
    ///
    /// The palette is open while the field starts with `/` and its caret
    /// is at the end of what is typed ([`CommandPalette::wanted`]), so
    /// one call after every key is the whole of its life: a `/` typed at
    /// the start opens it, a letter narrows it, emptying the field or
    /// taking the `/` away closes it, and nothing else has to remember to
    /// close it. The highlight is kept while the row under it is still
    /// there, and a filtered list the highlight fell off is clamped to
    /// its last row — the first row when nothing is typed past the `/`.
    ///
    /// A panel wins: a hold on the field is not the palette's to take, so
    /// a notice, a capture or the dialog that makes a tab leaves it
    /// closed.
    fn sync_palette(&mut self) {
        if self.has_notice()
            || self.new_tab.is_some()
            || self.capturing.is_some()
            || self.editing.is_some()
        {
            self.commands = None;
            return;
        }
        if self.input != "/" {
            self.suppress_root_palette = false;
        }
        let is_subpath = self.input.starts_with('/') && self.input[1..].contains('/');
        if is_subpath
            || (self.input == "/" && self.suppress_root_palette)
            || !CommandPalette::wanted(&self.input, self.caret)
        {
            self.commands = None;
            return;
        }
        let rows = self.palette_rows();
        let selected = self
            .commands
            .as_ref()
            .map(|palette| palette.selected)
            .unwrap_or(0)
            .min(rows.len().saturating_sub(1));
        self.commands = Some(CommandPalette { selected });
    }

    /// The rows of the palette, filtered by what is typed, in the words
    /// of the language the user reads.
    fn palette_rows(&self) -> Vec<PaletteEntry> {
        CommandPalette::filtered(
            &self.input,
            &palette_entries_for(self.lang, self.runner.available()),
        )
    }

    /// The row the highlight is on, when one is.
    fn palette_highlight(&self) -> Option<PaletteEntry> {
        let palette = self.commands.as_ref()?;
        self.palette_rows().get(palette.selected).copied()
    }

    /// `↑`/`↓` in the palette: the highlight walks the filtered list and
    /// stops at both ends, because the list is short and a wrap-round is
    /// a highlight the user cannot see moving.
    fn palette_step(&mut self, down: bool) -> Action {
        if self.commands.is_none() {
            return Action::None;
        }
        let last = self.palette_rows().len().saturating_sub(1);
        if let Some(palette) = self.commands.as_mut() {
            palette.selected = if down {
                (palette.selected + 1).min(last)
            } else {
                palette.selected.saturating_sub(1)
            };
        }
        Action::Moved
    }

    /// `Tab` in the palette: the highlighted name into the field, after
    /// the `/`, and the highlight back on the first row.
    ///
    /// False when no row is highlighted — an empty filtered list has
    /// nothing to complete, and a `Tab` that changed nothing is no
    /// question for the daemon.
    fn palette_complete(&mut self) -> bool {
        let Some(entry) = self.palette_highlight() else {
            return false;
        };
        self.snapshot_field();
        self.input = format!("{PALETTE_PREFIX}{}", entry.name);
        self.caret = self.input_len();
        self.anchor = None;
        self.commands = Some(CommandPalette { selected: 0 });
        true
    }

    /// `Enter` in the palette: run the highlighted command and close the
    /// list.
    ///
    /// False when there is nothing to run — the filtered list is empty, so
    /// `Enter` runs nothing — and the palette stays where it is.
    fn palette_take(&mut self) -> bool {
        let Some(entry) = self.palette_highlight() else {
            return false;
        };
        self.commands = None;
        self.exit = None;
        self.run_action(entry.action);
        true
    }

    /// Open the box that asks whether to leave, as `Ctrl+C` and a double
    /// `Esc` do. Whether it is the box of the double also stamps when.
    fn open_exit(&mut self, double: bool) {
        self.exit = Some(ExitDialog::new());
        self.commands = None;
        if double {
            self.escaped = Some(Instant::now());
        }
    }

    /// Whether two bare `Esc` presses are a double: the second is within
    /// [`ESCAPE_WINDOW`] of the first, and the first has not been used.
    fn escape_is_double(&self) -> bool {
        self.escaped
            .is_some_and(|then| then.elapsed() <= ESCAPE_WINDOW)
    }

    /// Take the answer the box is on: leave, or stay.
    ///
    /// Leaving is the same teardown the session always had — the loop
    /// reads [`Action::Quit`] and drops the [`TerminalGuard`], which gives
    /// the screen and the raw mode back. Staying closes the box and
    /// changes nothing else, and the field is left as it was.
    fn take_exit(&mut self) -> Action {
        self.take_exit_with(self.exit.map(|d| d.taken()).unwrap_or(ExitAnswer::Stay))
    }

    /// Take one answer by name — what `y`, `n` and `Esc` do — and close
    /// the box. `Leave` is the only answer that ends the session.
    fn take_exit_with(&mut self, answer: ExitAnswer) -> Action {
        self.exit = None;
        if answer == ExitAnswer::Leave {
            self.escaped = None;
            Action::Quit
        } else {
            Action::None
        }
    }

    /// The rows of whichever panel is open, wrapped to the width.
    ///
    /// Three panels share the place over the results — the editable
    /// settings, the interactive actions menu and a plain notice — in
    /// that order of priority. A panel is the app's own here, so it reads
    /// the palette itself instead of being handed one (see
    /// [`Notice::rows`], which is not). As there, a long line is wrapped
    /// before it is styled, so the wrap is measured in the cells a user
    /// sees and not in escape sequences.
    ///
    /// The height is the room the panel has over the results. The
    /// settings panel has more rows than a short terminal is tall, and a
    /// panel that cannot show the row it lit is a panel the user steers
    /// blind: the rows scroll, and the row the arrows are on is always
    /// one of them.
    fn panel_rows(&self, width: usize, height: usize) -> Option<Vec<String>> {
        let text = Text::for_lang(self.lang);
        // The dialog that creates a tab is drawn where the panels are, and
        // it holds the keyboard, so it comes before every other panel: a
        // panel underneath it would be a panel about something the user is
        // not doing.
        if let Some(scroll) = self.help_scroll {
            let legend = Notice::menu(self.lang, self.runner.available(), &self.settings.bindings);
            let mut out = vec![
                legend
                    .title
                    .as_str()
                    .with(self.palette.ink)
                    .bold()
                    .to_string(),
                text.notice_panel_help.with(self.palette.dim).to_string(),
            ];
            let body = legend.body(width, &self.palette);
            let room = height
                .saturating_sub(4 + usize::from(self.strip_visible()))
                .saturating_sub(out.len())
                .max(1);
            let max_scroll = body.len().saturating_sub(room);
            let top = scroll.min(max_scroll);
            out.extend(body.into_iter().skip(top).take(room));
            return Some(out);
        }
        if let Some(dialog) = &self.new_tab {
            let rows = dialog.rows(self.lang);
            let selected = dialog.selected_row();
            // The label column is as wide as the longest label, as it is in
            // the settings panel: the labels are the vocabulary's and a
            // value that ran into its own label would be a value nobody can
            // read.
            let label_width = rows
                .iter()
                .map(|(label, _)| label.chars().count())
                .max()
                .unwrap_or(0)
                .max(16)
                + 2;
            // The rows scroll the way the settings panel's rows do, so the
            // row the mark is on is always one of the rows on screen. The
            // strip of tabs takes a row of the frame when it is drawn, so
            // the panel has one row less to spend.
            let room = height
                .saturating_sub(4 + usize::from(self.strip_visible()))
                .max(1);
            let top = selected
                .min(rows.len().saturating_sub(1))
                .saturating_sub(room.saturating_sub(1))
                .min(rows.len().saturating_sub(room));
            let mut out = Vec::new();
            for (index, (label, value)) in rows.iter().enumerate().skip(top).take(room) {
                // The name and the filters are the user's own typing, and
                // the terminal reads an escape in them as an escape.
                let label = term::safe_text(label);
                let value = term::safe_text(value);
                let line = format!("{label:<label_width$}{value}");
                for piece in wrap(&line, width) {
                    let styled = piece.with(self.palette.ink);
                    let styled = if index == selected {
                        styled.reverse()
                    } else {
                        styled
                    };
                    out.push(styled.to_string());
                }
            }
            return Some(out);
        }
        if let Some(picker) = &self.theme_picker {
            let mut out = vec![
                text.theme_picker_title
                    .with(self.palette.ink)
                    .bold()
                    .to_string(),
                text.theme_picker_help.with(self.palette.dim).to_string(),
            ];
            let name_width = picker
                .names
                .iter()
                .map(|name| name.len())
                .max()
                .unwrap_or(16)
                .max(16)
                + 2;
            let room = height
                .saturating_sub(4 + usize::from(self.strip_visible()))
                .saturating_sub(out.len())
                .max(1);
            let last = picker.names.len().saturating_sub(1);
            let top = picker
                .selected
                .min(last)
                .saturating_sub(room.saturating_sub(1))
                .min(picker.names.len().saturating_sub(room));
            for (index, name) in picker.names.iter().enumerate().skip(top).take(room) {
                let theme = self.resolve_named_theme(name, Theme::MIDNIGHT);
                let badge = if Theme::is_auto(name) {
                    text.theme_auto
                } else if theme.is_light() {
                    text.theme_light
                } else {
                    text.theme_dark
                };
                let safe_name = term::safe_text(name);
                let base_line = format!("{safe_name:<name_width$}{badge}");
                let swatch = theme_swatches_for_theme(theme, true);
                let styled_base = base_line.as_str().with(self.palette.ink);
                let mut rendered = if index == picker.selected {
                    styled_base.reverse().to_string()
                } else {
                    styled_base.to_string()
                };
                if !swatch.is_empty() && display_width(&base_line) + 6 <= width {
                    rendered.push_str("  ");
                    rendered.push_str(&swatch);
                }
                out.push(truncate_visible(&rendered, width));
            }
            return Some(out);
        }
        if let Some(selected) = self.settings_panel {
            let mut out = vec![text.settings.with(self.palette.ink).bold().to_string()];
            let mut tabs_line = String::new();
            for (idx, cat) in SettingsCategory::TABS.iter().enumerate() {
                if idx > 0 {
                    tabs_line.push(' ');
                }
                if *cat == self.app.settings_category() {
                    tabs_line.push('[');
                    tabs_line.push_str(cat.label(text));
                    tabs_line.push(']');
                } else {
                    tabs_line.push_str(cat.label(text));
                }
            }
            if self.app.settings_filtering() || !self.app.settings_filter().is_empty() {
                tabs_line.push_str("  / ");
                tabs_line.push_str(&term::safe_text(self.app.settings_filter()));
                if self.app.settings_filtering() {
                    tabs_line.push('|');
                }
            }
            out.push(
                truncate_visible(&tabs_line, width)
                    .with(self.palette.accent)
                    .to_string(),
            );
            out.push(text.notice_settings_help.with(self.palette.dim).to_string());
            // What the panel has to say — the refusal of a key the
            // launcher does not know, the save of a setting — is under
            // the title: a panel that says nothing about the key the user
            // pressed is a panel the user presses the key again.
            if let Some(notice) = &self.notice {
                out.extend(notice.body(width, &self.palette));
            }
            let setting_rows = self.panel_setting_rows();
            if let Some(active_setting) = setting_rows.get(selected) {
                let desc = active_setting.description(text);
                if !desc.is_empty() {
                    out.push(
                        truncate_visible(desc, width)
                            .with(self.palette.dim)
                            .to_string(),
                    );
                }
            }
            let rows = self.settings_rows();
            // The label column is as wide as the longest label: the
            // labels are the vocabulary's and they are longer in one
            // language than in the other, and a value that runs into its
            // own label is a value nobody can read.
            let label_width = rows
                .iter()
                .map(|(label, _)| label.chars().count())
                .max()
                .unwrap_or(0)
                .max(16)
                + 2;
            // The rows that fit under the title, the help and the
            // notice: the rest of the panel is the rows' own room. The
            // strip of tabs takes a row of the frame when it is drawn, so
            // the panel has one row less to spend.
            let room = height
                .saturating_sub(4 + usize::from(self.strip_visible()))
                .saturating_sub(out.len())
                .max(1);
            let top = selected
                .min(rows.len().saturating_sub(1))
                .saturating_sub(room.saturating_sub(1))
                .min(rows.len().saturating_sub(room));
            let custom = self.runner.custom_themes();
            for (index, (label, value)) in rows.iter().enumerate().skip(top).take(room) {
                let line = format!("{label:<label_width$}{value}");
                let swatch = match setting_rows.get(index) {
                    Some(Setting::Theme) => theme_swatches_for_theme(
                        self.resolve_named_theme_with(
                            &custom,
                            &self.settings.overlay.palette.template,
                            Theme::WARM,
                        ),
                        false,
                    ),
                    Some(Setting::ThemeDark) => theme_swatches_for_theme(
                        self.resolve_named_theme_with(
                            &custom,
                            &self.settings.theme_dark,
                            Theme::WARM,
                        ),
                        false,
                    ),
                    Some(Setting::ThemeLight) => theme_swatches_for_theme(
                        self.resolve_named_theme_with(
                            &custom,
                            &self.settings.theme_light,
                            Theme::LIGHT,
                        ),
                        false,
                    ),
                    Some(Setting::Tui) => {
                        theme_swatches_for_theme(self.resolve_tui_theme_with(&custom), false)
                    }
                    Some(Setting::Fzf) => theme_swatches_for_theme(
                        self.resolve_named_theme_with(
                            &custom,
                            &self.settings.fzf.palette.template,
                            Theme::WARM,
                        ),
                        false,
                    ),
                    Some(Setting::VisionAccent) => {
                        let resolved = self.resolve_tui_theme_with(&custom);
                        let rgb = self.settings.vision.accent_color.unwrap_or(resolved.accent);
                        format!("[{}]", rgb.hex())
                    }
                    Some(Setting::VisionMatch) => {
                        let resolved = self.resolve_tui_theme_with(&custom);
                        let rgb = self.settings.vision.match_color.unwrap_or(resolved.matched);
                        format!("[{}]", rgb.hex())
                    }
                    _ => String::new(),
                };
                for (piece_idx, piece) in wrap(&line, width).into_iter().enumerate() {
                    let styled = piece.with(self.palette.ink);
                    let mut rendered = if index == selected {
                        styled.reverse().to_string()
                    } else {
                        styled.to_string()
                    };
                    if piece_idx == 0 && !swatch.is_empty() && display_width(&line) + 5 <= width {
                        rendered.push_str("  ");
                        rendered.push_str(&swatch);
                    }
                    out.push(rendered);
                }
            }
            return Some(out);
        }
        if let Some(menu) = &self.action_menu {
            let safe_name = term::safe_text(name_of(&menu.path));
            let title = fill(text.notice_action_menu_title, &[&safe_name]);
            let mut out = vec![title.with(self.palette.ink).bold().to_string()];
            out.push(text.notice_panel_help.with(self.palette.dim).to_string());
            for (index, action) in menu.actions.iter().enumerate() {
                let line = format!("{:<14}{}", action.label(self.lang), shortcut(*action, true));
                for piece in wrap(&line, width) {
                    let styled = piece.with(self.palette.ink);
                    let styled = if index == menu.selected {
                        styled.reverse()
                    } else {
                        styled
                    };
                    out.push(styled.to_string());
                }
            }
            return Some(out);
        }
        if let Some(palette) = &self.commands {
            // The list of the commands: the `/` word, the word that does
            // it, and the line that says which keys steer it. The column
            // is as wide as the longest word the language uses, so a
            // longer name in one language does not run into its own
            // description.
            let rows = self.palette_rows();
            let name_width = rows
                .iter()
                .map(|row| row.name.chars().count())
                .max()
                .unwrap_or(0)
                + 2;
            let mut out = vec![text.command_palette_help.with(self.palette.dim).to_string()];
            // The rows scroll the way the settings panel's do, so the row
            // the highlight is on is always one of the rows on screen.
            let room = height
                .saturating_sub(5 + usize::from(self.strip_visible()))
                .saturating_sub(out.len())
                .max(1);
            let last = rows.len().saturating_sub(1);
            let top = palette
                .selected
                .min(last)
                .saturating_sub(room.saturating_sub(1))
                .min(rows.len().saturating_sub(room));
            for (index, row) in rows.iter().enumerate().skip(top).take(room) {
                let line = format!("/{:<name_width$}{}", row.name, row.word);
                for piece in wrap(&line, width) {
                    let styled = piece.with(self.palette.ink);
                    let styled = if index == palette.selected {
                        styled.reverse()
                    } else {
                        styled
                    };
                    out.push(styled.to_string());
                }
            }
            return Some(out);
        }
        let ext = self
            .preview_path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).extension())
            .and_then(|e| e.to_str());
        let query = rgy_launcher::layer::Split::of(&self.input);
        let needle = if query.is_content() {
            query.pattern()
        } else {
            self.input.trim()
        };
        let needle_opt = (!needle.is_empty() && !needle.starts_with('>')).then_some(needle);
        self.notice
            .as_ref()
            .map(|n| n.rows_with(width, &self.palette, ext, needle_opt))
    }

    /// The settings panel's rows, spelled the way the GUI spells them.
    ///
    /// The labels are the vocabulary's and the values are the settings'
    /// own words — a template's name, a number, a hotkey's spell — so the
    /// panel says exactly what the file says and the file says exactly
    /// what the panel set. The rows themselves are the model's
    /// ([`Settings::rows_with`] with the session's mode, the fixed rows and
    /// then one pair per tab): the
    /// terminal's panel and the window's are the same rows in the same
    /// order, and a panel that listed them itself would show rows for tabs
    /// that are not there.
    fn settings_rows(&self) -> Vec<(String, String)> {
        let text = Text::for_lang(self.lang);
        let overlay = &self.settings.overlay;
        self.panel_setting_rows()
            .iter()
            .map(|setting| {
                let (label, value) = match setting {
                    Setting::Language => (
                        text.settings_language.to_string(),
                        match self.settings.language {
                            None => text.settings_language_auto.to_string(),
                            Some(lang) => format!("{} ({})", lang.native_name(), lang.code()),
                        },
                    ),
                    Setting::AdaptiveBackdrop => (
                        text.settings_adaptive_backdrop.to_string(),
                        match self.settings.adaptive_backdrop {
                            AdaptiveMode::Off => text.adaptive_off,
                            AdaptiveMode::Suggest => text.adaptive_suggest,
                            AdaptiveMode::Auto => text.adaptive_auto,
                        }
                        .to_string(),
                    ),
                    Setting::AdaptiveStrategy => (
                        text.settings_adaptive_strategy.to_string(),
                        match self.settings.adaptive_strategy {
                            AdaptiveStrategy::Harmony => text.adaptive_harmony,
                            AdaptiveStrategy::Contrast => text.adaptive_contrast,
                        }
                        .to_string(),
                    ),
                    Setting::VisionProfile => (
                        text.settings_vision_profile.to_string(),
                        match self.settings.vision.profile {
                            VisionProfile::Off => text.vision_profile_off,
                            VisionProfile::Protanopia => text.vision_profile_protanopia,
                            VisionProfile::Deuteranopia => text.vision_profile_deuteranopia,
                            VisionProfile::Tritanopia => text.vision_profile_tritanopia,
                            VisionProfile::Achromatopsia => text.vision_profile_achromatopsia,
                            VisionProfile::Custom => text.vision_profile_custom,
                        }
                        .to_string(),
                    ),
                    Setting::VisionSurface => (
                        text.settings_vision_surface.to_string(),
                        match self.settings.vision.surface {
                            VisionSurface::DeepDark => text.vision_surface_deep_dark,
                            VisionSurface::Slate => text.vision_surface_slate,
                            VisionSurface::SoftLight => text.vision_surface_soft_light,
                            VisionSurface::HighContrast => text.vision_surface_high_contrast,
                        }
                        .to_string(),
                    ),
                    Setting::VisionAccent => (
                        text.settings_vision_accent.to_string(),
                        match self.settings.vision.accent_color {
                            None => text.vision_color_auto.to_string(),
                            Some(rgb) => match rgy_launcher::vision::swatch_name(rgb) {
                                Some(name) => format!("{name} ({})", rgb.hex()),
                                None => rgb.hex(),
                            },
                        },
                    ),
                    Setting::VisionMatch => (
                        text.settings_vision_match.to_string(),
                        match self.settings.vision.match_color {
                            None => text.vision_color_auto.to_string(),
                            Some(rgb) => match rgy_launcher::vision::swatch_name(rgb) {
                                Some(name) => format!("{name} ({})", rgb.hex()),
                                None => rgb.hex(),
                            },
                        },
                    ),
                    Setting::VisionHighContrast => (
                        text.settings_vision_aaa.to_string(),
                        if self.settings.vision.high_contrast {
                            text.state_on.to_string()
                        } else {
                            text.state_off.to_string()
                        },
                    ),
                    Setting::VisionCues => (
                        text.settings_vision_cues.to_string(),
                        if self.settings.vision.non_color_cues {
                            text.state_on.to_string()
                        } else {
                            text.state_off.to_string()
                        },
                    ),
                    Setting::Theme => (
                        text.settings_theme.to_string(),
                        format_theme_value(&overlay.palette.template, text),
                    ),
                    Setting::Width => (text.settings_width.to_string(), overlay.width.to_string()),
                    Setting::Rows => (text.settings_rows.to_string(), overlay.rows.to_string()),
                    Setting::Across => (
                        text.settings_position.to_string(),
                        rgy_launcher::percent_of(overlay.x, self.lang),
                    ),
                    Setting::Down => (
                        text.settings_position.to_string(),
                        rgy_launcher::percent_of(overlay.y, self.lang),
                    ),
                    Setting::Alpha => (text.settings_alpha.to_string(), overlay.alpha.to_string()),
                    Setting::Zoom => (text.settings_zoom.to_string(), format!("{}%", overlay.zoom)),
                    Setting::Corners => (
                        text.settings_corners.to_string(),
                        match self.settings.corners {
                            CornerStyle::Rounded => text.corners_rounded,
                            CornerStyle::Sharp => text.corners_sharp,
                        }
                        .to_string(),
                    ),
                    Setting::HoverHighlight => (
                        text.settings_hover.to_string(),
                        if self.settings.hover_highlight {
                            text.state_on.to_string()
                        } else {
                            text.state_off.to_string()
                        },
                    ),
                    Setting::ResizeHud => (
                        text.settings_resize_hud.to_string(),
                        if self.settings.resize_hud {
                            text.state_on.to_string()
                        } else {
                            text.state_off.to_string()
                        },
                    ),
                    Setting::LatencyDisplay => (
                        text.settings_latency_display.to_string(),
                        match self.settings.latency_display {
                            LatencyDisplay::Full => text.latency_display_full,
                            LatencyDisplay::Average => text.latency_display_average,
                            LatencyDisplay::Last => text.latency_display_last,
                            LatencyDisplay::Stats => text.latency_display_stats,
                            LatencyDisplay::Off => text.latency_display_off,
                        }
                        .to_string(),
                    ),
                    Setting::SparkStyle => (
                        text.settings_spark_style.to_string(),
                        match self.settings.spark_style {
                            SparkStyle::Bars => text.spark_style_bars,
                            SparkStyle::Blocks => text.spark_style_blocks,
                        }
                        .to_string(),
                    ),
                    Setting::Hotkey => (text.settings_hotkey.to_string(), overlay.hotkey.spell()),
                    Setting::HotkeyWindow => (
                        text.settings_hotkey_window.to_string(),
                        match overlay.hotkey {
                            Hotkey::DoubleTap { window_ms, .. } => format!("{window_ms} ms"),
                            Hotkey::Combo { .. } => "—".to_string(),
                        },
                    ),
                    Setting::Tui => (
                        text.settings_tui.to_string(),
                        format_theme_value(&self.settings.tui.template, text),
                    ),
                    Setting::Fzf => (
                        text.settings_fzf.to_string(),
                        format_theme_value(&self.settings.fzf.palette.template, text),
                    ),
                    Setting::FzfArgs => (
                        text.settings_fzf_args.to_string(),
                        if self.settings.fzf.args.is_empty() {
                            "—".to_string()
                        } else {
                            self.settings.fzf.args.join(" ")
                        },
                    ),
                    Setting::Key(binding) => {
                        // The row says which shortcut does the thing now,
                        // and the capture says what it is waiting for.
                        let spelled = self
                            .settings
                            .bindings
                            .shortcuts_of(*binding)
                            .iter()
                            .map(|shortcut| shortcut.spelled())
                            .collect::<Vec<_>>()
                            .join(" ");
                        let value = if self.capturing == Some(*binding) {
                            text.settings_key_press.to_string()
                        } else if spelled.is_empty() {
                            "—".to_string()
                        } else {
                            spelled
                        };
                        (Setting::label(*binding, text).to_string(), value)
                    }
                    // The count of the tabs, and then one row per tab: what
                    // it is called and the filters it pre-configures. The
                    // label carries the tab's number because the vocabulary
                    // has one word for every tab's name and a panel that
                    // showed the same word twice could not say which tab a
                    // row is about.
                    Setting::Tabs => (
                        text.settings_tabs.to_string(),
                        self.settings.tabs.len().to_string(),
                    ),
                    // The side of the `+`. The terminal draws no `+`, so the
                    // row is the window's — the way the zoom's row is: it
                    // writes the file the window draws from, and says which
                    // side that is in the language the panel speaks.
                    Setting::Plus => {
                        let side = match self.settings.plus {
                            rgy_launcher::PlusSide::Left => text.plus_left,
                            rgy_launcher::PlusSide::Right => text.plus_right,
                        };
                        (text.settings_plus.to_string(), side.to_string())
                    }
                    Setting::TabKeepQuery => (
                        text.settings_tab_keep_query.to_string(),
                        if self.settings.tab_keep_query {
                            text.state_on.to_string()
                        } else {
                            text.state_off.to_string()
                        },
                    ),
                    Setting::TabLabel(index)
                    | Setting::TabFilters(index)
                    | Setting::TabLangs(index) => {
                        let word = match setting {
                            Setting::TabLabel(_) => text.settings_tab_label,
                            Setting::TabFilters(_) => text.settings_tab_filters,
                            _ => text.settings_tab_langs,
                        };
                        // The row being edited says what the keys have made
                        // of it; a value that is not there says so.
                        let value = match self
                            .editing
                            .as_ref()
                            .filter(|edit| edit.setting == *setting)
                        {
                            Some(edit) => edit.query.text().to_string(),
                            None => match self.tab_text(*setting) {
                                Some(held) if !held.is_empty() => held,
                                _ if matches!(setting, Setting::TabLangs(_)) => {
                                    text.lang_auto.to_string()
                                }
                                _ => "—".to_string(),
                            },
                        };
                        (format!("{word} {}", index + 1), value)
                    }
                    Setting::TabSort(index) => {
                        let value = self
                            .settings
                            .tabs
                            .get(*index)
                            .and_then(|tab| tab.sort)
                            .map(|s| Self::sort_label(s, text))
                            .unwrap_or(text.tab_sort_inherit)
                            .to_string();
                        (format!("{} {}", text.settings_tab_sort, index + 1), value)
                    }
                    // The advanced mode is a row of the panel and not a key
                    // of the file: it says which of the panel's two lists the
                    // user is looking at, and the value is the vocabulary's
                    // own word for on and off.
                    Setting::Advanced => (
                        text.settings_advanced.to_string(),
                        if self.app.advanced() {
                            text.state_on
                        } else {
                            text.state_off
                        }
                        .to_string(),
                    ),
                    // An action row, and it exists only while the mode is
                    // on: the row carries no value, the way the way back
                    // does not.
                    Setting::StopDaemon => (text.settings_stop_daemon.to_string(), String::new()),
                    // The index's two advanced rows: the value measures what
                    // the machine names, the action has a label and nothing
                    // to show — the way the stop above it does not.
                    Setting::IndexInfo => (text.settings_index_info.to_string(), self.index_line()),
                    Setting::IndexSync => (text.settings_index_sync.to_string(), String::new()),
                    Setting::IndexDelete => (
                        text.settings_index_delete.to_string(),
                        if self.confirm_delete {
                            text.settings_index_delete_confirm.to_string()
                        } else {
                            String::new()
                        },
                    ),
                    // The bundle's two rows: actions, like the stop above
                    // them, with a label and nothing to show — the path
                    // they work on is the machine's, and saying it in the
                    // row would be a value that is not a setting.
                    Setting::Export => (text.settings_export.to_string(), String::new()),
                    Setting::Import => (
                        text.settings_import.to_string(),
                        if self.confirm_import {
                            text.settings_import_confirm.to_string()
                        } else {
                            String::new()
                        },
                    ),
                    // The wheel's fast step: how many lines a notch with
                    // the control key held moves. The value is the settings'
                    // own number, the way the width's and the rows' are.
                    Setting::ScrollFast => (
                        text.settings_scroll_fast.to_string(),
                        self.settings.scroll_fast.to_string(),
                    ),
                    Setting::EscClear => (
                        text.settings_esc_clear.to_string(),
                        if self.settings.esc_clear {
                            text.state_on.to_string()
                        } else {
                            text.state_off.to_string()
                        },
                    ),
                    Setting::ThemeDark => (
                        text.settings_theme_dark.to_string(),
                        format_theme_value_with(
                            &self.settings.theme_dark,
                            self.resolve_named_theme(&self.settings.theme_dark, Theme::WARM),
                            text,
                        ),
                    ),
                    Setting::ThemeLight => (
                        text.settings_theme_light.to_string(),
                        format_theme_value_with(
                            &self.settings.theme_light,
                            self.resolve_named_theme(&self.settings.theme_light, Theme::LIGHT),
                            text,
                        ),
                    ),
                    Setting::EmptyView => (
                        text.settings_empty_view.to_string(),
                        match self.settings.empty_view {
                            EmptyView::Hint => text.empty_hint_label,
                            EmptyView::Recent => text.empty_recent_label,
                            EmptyView::Stars => text.empty_stars_label,
                        }
                        .to_string(),
                    ),
                    Setting::PreviewLayout => (
                        text.settings_preview_layout.to_string(),
                        match self.settings.preview_layout {
                            PreviewLayout::Overlay => text.preview_overlay_label,
                            PreviewLayout::Split => text.preview_split_label,
                        }
                        .to_string(),
                    ),
                    Setting::NewlineKey => (
                        text.settings_newline_key.to_string(),
                        match self.settings.newline_key {
                            NewlineKey::ShiftEnter => text.newline_shift_enter,
                            NewlineKey::CtrlEnter => text.newline_ctrl_enter,
                            NewlineKey::AltEnter => text.newline_alt_enter,
                            NewlineKey::Enter => text.newline_enter,
                        }
                        .to_string(),
                    ),
                    Setting::Symlinks => (
                        text.settings_symlinks.to_string(),
                        match self.settings.symlinks {
                            SymlinkFilter::Show => text.symlinks_show,
                            SymlinkFilter::Dedup => text.symlinks_dedup,
                            SymlinkFilter::Hide => text.symlinks_hide,
                        }
                        .to_string(),
                    ),
                    Setting::Cloud => (
                        text.settings_cloud.to_string(),
                        match self.settings.cloud {
                            CloudFilter::Show => text.cloud_show,
                            CloudFilter::Hide => text.cloud_hide,
                            CloudFilter::Only => text.cloud_only,
                        }
                        .to_string(),
                    ),
                    Setting::OpenSettingsJson => (
                        text.settings_open_json.to_string(),
                        text.settings_open_json_hint.to_string(),
                    ),
                    Setting::Defaults => (
                        text.settings_defaults.to_string(),
                        if self.confirm_defaults {
                            text.settings_defaults_confirm.to_string()
                        } else {
                            String::new()
                        },
                    ),
                };
                // A row the hand-edited file holds says so: it will not step.
                let value = match setting
                    .keys(&self.settings.bindings)
                    .iter()
                    .find(|key| self.held.holds(key))
                {
                    Some(_key) => format!("{value} [json]"),
                    None => value,
                };
                // The value comes from a file a person edited by hand, and
                // the terminal reads an escape in it as an escape.
                (label, term::safe_text(&value))
            })
            .collect()
    }

    fn sort_label(sort: rgy_launcher::Sort, text: &Text) -> &'static str {
        match sort {
            rgy_launcher::Sort::Score => text.context_order_score,
            rgy_launcher::Sort::Name => text.context_order_name,
            rgy_launcher::Sort::Modified => text.context_order_modified,
            rgy_launcher::Sort::Index => text.context_order_index,
        }
    }

    /// What one of a tab's rows holds, when the row is a tab's.
    ///
    /// `None` for every other row, and for a tab that is not there: the
    /// panel's rows come from the settings, so a row about a tab the settings
    /// no longer hold has no value to show.
    fn tab_text(&self, setting: Setting) -> Option<String> {
        let index = match setting {
            Setting::TabLabel(index) | Setting::TabFilters(index) | Setting::TabLangs(index) => {
                index
            }
            _ => return None,
        };
        let tab = self.settings.tabs.get(index)?;
        Some(match setting {
            Setting::TabLabel(_) => tab.label.clone(),
            Setting::TabFilters(_) => tab.filters.clone(),
            _ if tab.lang_order.is_auto() => String::new(),
            _ => tab.lang_order.format_csv(),
        })
    }

    /// Write what the keys made into the row the panel is editing.
    ///
    /// The key is the row's own ([`Setting::keys`]) and the write is the
    /// settings' (`Settings::set`), so the panel and the file cannot disagree
    /// about what a tab is called. The model's tabs follow the settings, and
    /// the store is written through the runner like every other change.
    fn commit_edit(&mut self) {
        let Some(edit) = self.editing.take() else {
            return;
        };
        let Some(key) = edit
            .setting
            .keys(&self.settings.bindings)
            .into_iter()
            .next()
        else {
            return;
        };
        self.settings.set(&key, edit.query.text().trim());
        self.take_tabs();
        let text = Text::for_lang(self.lang);
        self.save_settings(text.notice_settings_saved);
    }

    /// Adjust the selected setting one step in the direction the key said.
    ///
    /// The step lands at once on the settings the panel edits, and the
    /// whole store is written back through the runner. Unlike the GUI
    /// there is no window to resize and no hotkey to re-arm here: the
    /// terminal wears its own theme at once, and the hotkey is the
    /// window's business. A step on `Defaults` restores every face;
    /// `FzfArgs` is read from the file and has nothing to step.
    ///
    /// A step on a binding row is the **capture**: the panel waits for
    /// the key that will do the thing.
    fn adjust_setting(&mut self, dir: i32) {
        let rows = self.panel_setting_rows();
        let index = self
            .settings_panel
            .unwrap_or(0)
            .min(rows.len().saturating_sub(1));
        // A held key is the file's: nothing changes and nothing is saved.
        if let Some(key) = rows[index]
            .keys(&self.settings.bindings)
            .iter()
            .find(|key| self.held.holds(key))
        {
            let text = Text::for_lang(self.lang);
            self.notice = Some(Notice::outcome(
                text.settings,
                text.settings_held.replace("{key}", key),
            ));
            return;
        }
        if rows[index] != Setting::IndexDelete {
            self.confirm_delete = false;
        }
        if rows[index] != Setting::Defaults {
            self.confirm_defaults = false;
        }
        if rows[index] != Setting::Import {
            self.confirm_import = false;
        }
        if rows[index] != Setting::IndexDelete {
            self.confirm_delete = false;
        }
        let theme_choices = self.all_theme_names();
        let concrete_themes: Vec<String> = theme_choices
            .iter()
            .filter(|n| !Theme::is_auto(n))
            .cloned()
            .collect();
        match rows[index] {
            Setting::Language => {
                self.settings.step_language(dir);
                self.lang = self.settings.effective_lang(self.system_lang);
            }
            Setting::AdaptiveBackdrop => {
                self.settings.adaptive_backdrop =
                    cycle(AdaptiveMode::ALL, self.settings.adaptive_backdrop, dir);
            }
            Setting::AdaptiveStrategy => {
                self.settings.adaptive_strategy =
                    cycle(AdaptiveStrategy::ALL, self.settings.adaptive_strategy, dir);
            }
            Setting::VisionProfile => {
                self.settings.vision.profile =
                    cycle(VisionProfile::ALL, self.settings.vision.profile, dir);
                self.apply_tui_palette();
            }
            Setting::VisionSurface => {
                self.settings.vision.surface =
                    cycle(VisionSurface::ALL, self.settings.vision.surface, dir);
                if self.settings.vision.profile == VisionProfile::Off {
                    self.settings.vision.profile = VisionProfile::Custom;
                }
                self.apply_tui_palette();
            }
            Setting::VisionAccent => {
                self.settings.vision.accent_color =
                    rgy_launcher::vision::step_swatch(self.settings.vision.accent_color, dir);
                if self.settings.vision.accent_color.is_some()
                    && self.settings.vision.profile == VisionProfile::Off
                {
                    self.settings.vision.profile = VisionProfile::Custom;
                }
                self.apply_tui_palette();
            }
            Setting::VisionMatch => {
                self.settings.vision.match_color =
                    rgy_launcher::vision::step_swatch(self.settings.vision.match_color, dir);
                if self.settings.vision.match_color.is_some()
                    && self.settings.vision.profile == VisionProfile::Off
                {
                    self.settings.vision.profile = VisionProfile::Custom;
                }
                self.apply_tui_palette();
            }
            Setting::VisionHighContrast => {
                self.settings.vision.high_contrast = !self.settings.vision.high_contrast;
                self.apply_tui_palette();
            }
            Setting::VisionCues => {
                self.settings.vision.non_color_cues = !self.settings.vision.non_color_cues;
                self.painted.clear();
            }
            Setting::Theme => {
                step_template_choices(
                    &mut self.settings.overlay.palette.template,
                    &theme_choices,
                    dir,
                );
            }
            Setting::Width => {
                self.settings.overlay.width = step(self.settings.overlay.width, 20, 400, 1000, dir);
            }
            Setting::Rows => {
                self.settings.overlay.rows = step(self.settings.overlay.rows, 1, 1, 30, dir);
            }
            Setting::Across => {
                self.settings.overlay.x = step(self.settings.overlay.x, 25, 0, 1000, dir);
            }
            Setting::Down => {
                self.settings.overlay.y = step(self.settings.overlay.y, 25, 0, 1000, dir);
            }
            Setting::Alpha => {
                self.settings.overlay.alpha = step(self.settings.overlay.alpha, 10, 64, 255, dir);
            }
            Setting::Zoom => {
                // The zoom is the picture's size on the glass, and the
                // terminal has no picture: the row writes the window's
                // setting, and the window is the one that draws at it.
                // Nothing else is recomputed here — there is no window to
                // resize and no rows to fit again.
                self.settings.overlay.zoom = rgy_launcher::Zoom::new(self.settings.overlay.zoom)
                    .stepped(dir)
                    .percent();
            }
            Setting::Hotkey => {
                // Cycling the key takes the double-tap shape: a combo is a
                // sentence a free-text field would have to write, and the
                // file is where that sentence is written.
                let key = match self.settings.overlay.hotkey {
                    Hotkey::DoubleTap { key, .. } => key,
                    Hotkey::Combo { .. } => TapKey::Ctrl,
                };
                let next = cycle(TapKey::ALL, key, dir);
                self.settings.overlay.hotkey = Hotkey::DoubleTap {
                    key: next,
                    window_ms: 400,
                };
            }
            Setting::HotkeyWindow => {
                let (key, window_ms) = match self.settings.overlay.hotkey {
                    Hotkey::DoubleTap { key, window_ms } => (key, window_ms),
                    Hotkey::Combo { .. } => (TapKey::Ctrl, 400),
                };
                let window_ms = step(window_ms, 50, 100, 1500, dir);
                self.settings.overlay.hotkey = Hotkey::DoubleTap { key, window_ms };
            }
            Setting::Tui => {
                step_template_choices(&mut self.settings.tui.template, &theme_choices, dir);
                // The frame wears the new theme at once, not only at the
                // next start, preserving any user `tui.colour.*` overrides.
                self.apply_tui_palette();
            }
            Setting::Fzf => {
                step_template_choices(&mut self.settings.fzf.palette.template, &theme_choices, dir)
            }
            Setting::FzfArgs => {}
            Setting::Key(binding) => {
                // The step of a binding row is the **capture**: the panel
                // waits for the key that will do the thing, and the key it
                // is waiting for is the field's own. Nothing is written
                // yet — the capture has not changed anything, and a file
                // written before the user pressed a key is a file that
                // says the key they did not press.
                //
                // Every row of the map is a thing the terminal does: the
                // history is the launcher's walk through the queries used
                // before, and the terminal walks it too. A row that named
                // an action the terminal cannot do would be a row that
                // binds a key to nothing — and the map is the file's.
                self.capturing = Some(binding);
                self.notice = None;
                return;
            }
            Setting::Tabs => {
                // The count is the file's own key, so it is written the way
                // the file writes it: `set` clamps what a strip can show and
                // keeps the tabs that are still there. The model's tabs
                // follow the settings at once, so the strip and the question
                // are the ones the panel just made.
                let len = (self.settings.tabs.len() as i64 + dir as i64).clamp(1, Tabs::MAX as i64)
                    as usize;
                self.settings.set("tabs", &len.to_string());
                self.take_tabs();
            }
            Setting::Plus => {
                // Two ends and no number between them: a step is the other
                // end, written the way the file writes it. The terminal draws
                // no `+` — the row is the window's, the way the zoom's is —
                // and nothing else is recomputed here.
                let next = match self.settings.plus {
                    rgy_launcher::PlusSide::Right => rgy_launcher::PlusSide::Left,
                    rgy_launcher::PlusSide::Left => rgy_launcher::PlusSide::Right,
                };
                self.settings.set("tabs.plus", next.name());
            }
            Setting::TabKeepQuery => {
                self.settings.tab_keep_query = !self.settings.tab_keep_query;
                self.settings.set(
                    "tabs.keep_query",
                    if self.settings.tab_keep_query {
                        "on"
                    } else {
                        "off"
                    },
                );
            }
            Setting::TabLabel(_) | Setting::TabFilters(_) | Setting::TabLangs(_) => {
                // There is nothing to step: a tab's name, its filters and its
                // languages are text. The step of the row opens the value
                // for editing, and nothing is written until the user commits
                // it — a file written before they typed is a file that says
                // the words they did not write.
                let text = self.tab_text(rows[index]).unwrap_or_default();
                let mut query = rgy_launcher::Query::new();
                query.set_text(text);
                self.editing = Some(TabEdit {
                    setting: rows[index],
                    query,
                    fresh: true,
                });
                self.notice = None;
                return;
            }
            Setting::TabSort(tab_idx) => {
                const CHOICES: &[Option<rgy_launcher::Sort>] = &[
                    None,
                    Some(rgy_launcher::Sort::Score),
                    Some(rgy_launcher::Sort::Name),
                    Some(rgy_launcher::Sort::Modified),
                    Some(rgy_launcher::Sort::Index),
                ];
                let current = self.settings.tabs.get(tab_idx).and_then(|tab| tab.sort);
                let next = cycle(CHOICES, current, dir);
                let val = next.map(|s| s.name()).unwrap_or("inherit");
                self.settings.set(&format!("tab.{tab_idx}.sort"), val);
                self.take_tabs();
            }
            Setting::Advanced => {
                // The mode is the session's, like the active tab: a step
                // flips it, the panel's room follows and **nothing is
                // written** — it is not a key of the file, and a file that
                // carried it would carry a thing that is not a setting.
                self.app.set_advanced(!self.app.advanced());
                // The rows come and go with the mode, so a mark on a row
                // that is no longer there is brought back inside the list:
                // the way back stays the last row in both modes, and it
                // moves when the advanced row does.
                let last = self.panel_setting_rows().len().saturating_sub(1);
                if let Some(selected) = self.settings_panel {
                    self.settings_panel = Some(selected.min(last));
                }
                self.notice = None;
                return;
            }
            Setting::StopDaemon => {
                // An action row: it does a thing and says what happened. It
                // writes no setting, so nothing is saved here.
                self.stop_daemon();
                return;
            }
            Setting::IndexInfo => {
                // A value row: it is read when it is drawn, and there is
                // nothing to step. Nothing is written.
                return;
            }
            Setting::IndexSync => {
                // An action row the machine owns: the terminal has no index
                // it could rebuild, so the row says so rather than doing
                // nothing. The window's row is the one that walks the tree.
                let text = Text::for_lang(self.lang);
                self.notice = Some(Notice::outcome(
                    text.settings_index_sync,
                    text.index_sync_refused.to_string(),
                ));
                return;
            }
            Setting::IndexDelete => {
                if !self.confirm_delete {
                    self.confirm_delete = true;
                    return;
                }
                self.confirm_delete = false;
                let text = Text::for_lang(self.lang);
                self.notice = Some(Notice::outcome(
                    text.settings_index_delete,
                    text.settings_index_deleting.to_string(),
                ));
                // An action row: it deletes the machine's index and says
                // what went. It writes no setting.
                self.delete_index();
                return;
            }
            Setting::Export => {
                // An action row: it writes the bundle beside the stores and
                // says where. The settings it writes are the panel's, which
                // is the view the user is looking at.
                self.export_bundle();
                return;
            }
            Setting::Import => {
                if !self.confirm_import {
                    self.confirm_import = true;
                    let text = Text::for_lang(self.lang);
                    self.notice = Some(Notice::outcome(
                        text.settings_import,
                        text.settings_import_confirm.to_string(),
                    ));
                    return;
                }
                self.confirm_import = false;
                // An action row: it reads the bundle back and replaces both
                // parts. A bundle that does not parse changes nothing, and
                // the notice says so.
                self.import_bundle();
                return;
            }
            Setting::ScrollFast => {
                // The number of lines a `Ctrl`+wheel notch moves. It is
                // written the way the file writes it — through the model's
                // own `set`, which clamps what a notch can be — so the
                // panel cannot write a value the file would refuse to read
                // back.
                let lines = (self.settings.scroll_fast as i64 + dir as i64).max(1);
                self.settings.set("scroll.fast", &lines.to_string());
            }
            Setting::EscClear => self.settings.esc_clear = !self.settings.esc_clear,
            Setting::Corners => {
                self.settings.corners = cycle(CornerStyle::ALL, self.settings.corners, dir);
            }
            Setting::HoverHighlight => {
                self.settings.hover_highlight = !self.settings.hover_highlight;
            }
            Setting::ResizeHud => {
                self.settings.resize_hud = !self.settings.resize_hud;
            }
            Setting::LatencyDisplay => {
                self.settings.latency_display =
                    cycle(LatencyDisplay::ALL, self.settings.latency_display, dir);
            }
            Setting::SparkStyle => {
                self.settings.spark_style = cycle(SparkStyle::ALL, self.settings.spark_style, dir);
            }
            Setting::ThemeDark => {
                step_template_choices(&mut self.settings.theme_dark, &concrete_themes, dir);
                self.apply_tui_palette();
            }
            Setting::ThemeLight => {
                step_template_choices(&mut self.settings.theme_light, &concrete_themes, dir);
                self.apply_tui_palette();
            }
            Setting::EmptyView => {
                self.settings.empty_view = cycle(EmptyView::ALL, self.settings.empty_view, dir);
                self.search();
            }
            Setting::PreviewLayout => {
                self.settings.preview_layout =
                    cycle(PreviewLayout::ALL, self.settings.preview_layout, dir);
                self.split_preview = self.settings.preview_layout == PreviewLayout::Split;
                if self.split_preview {
                    self.sync_split_preview();
                }
            }
            Setting::NewlineKey => {
                self.settings.newline_key = cycle(NewlineKey::ALL, self.settings.newline_key, dir);
            }
            Setting::Symlinks => {
                self.settings.symlinks = cycle(SymlinkFilter::ALL, self.settings.symlinks, dir);
                self.search();
            }
            Setting::Cloud => {
                self.settings.cloud = cycle(CloudFilter::ALL, self.settings.cloud, dir);
                self.search();
            }
            Setting::OpenSettingsJson => {
                let text = Text::for_lang(self.lang);
                let line = match self.runner.open_settings_json() {
                    Ok(said) => said,
                    Err(reason) => reason,
                };
                self.notice = Some(Notice::outcome(text.settings_open_json, line));
                return;
            }
            Setting::Defaults => {
                if !self.confirm_defaults {
                    self.confirm_defaults = true;
                    let text = Text::for_lang(self.lang);
                    self.notice = Some(Notice::outcome(
                        text.settings_defaults,
                        text.settings_defaults_confirm.to_string(),
                    ));
                    return;
                }
                self.confirm_defaults = false;
                self.settings = Settings::default();
                self.held.apply(&mut self.settings);
                self.lang = self.settings.effective_lang(self.system_lang);
                self.apply_tui_palette();
                self.split_preview = self.settings.preview_layout == PreviewLayout::Split;
                self.take_tabs();
                self.select_tab(self.settings.tabs.active());
                self.sync_split_preview();
            }
        }
        let text = Text::for_lang(self.lang);
        let said = if rows[index] == Setting::Defaults && !self.held.is_empty() {
            text.settings_defaults_held
        } else {
            text.notice_settings_saved
        };
        self.save_settings(said);
    }

    /// Write the settings back and say what the write did.
    ///
    /// The store is the file the panel edits, and the outcome is a fact
    /// the user has to see: a panel that says "saved" about a file that
    /// was not saved is a panel that lies.
    fn save_settings(&mut self, said: &str) {
        let text = Text::for_lang(self.lang);
        match self.runner.save_settings(&self.settings) {
            Ok(()) => {
                // A success notice does not hide the panel: `panel_rows`
                // gives the settings panel priority over a plain notice.
                self.notice = Some(Notice::outcome(text.settings, said.to_string()));
            }
            Err(reason) => {
                self.notice = Some(Notice::outcome(
                    text.settings,
                    fill(text.notice_settings_failed, &[&reason]),
                ));
            }
        }
    }

    fn draw(&mut self, out: &mut impl Write, size: (u16, u16)) -> std::io::Result<()> {
        let width = size.0 as usize;
        let height = size.1 as usize;
        self.last_width = width;
        self.tab_row = None;
        self.tab_spans.clear();
        // The strip of tabs is a row of its own, above the prompt, and it is
        // only there when there are two tabs or more. Everything below is
        // laid out against the rows the frame really has, so a terminal with
        // one tab is laid out exactly as it always was.
        let strip = usize::from(self.strip_visible());
        let min_height = MIN_HEIGHT + strip;

        if width < MIN_WIDTH || height < min_height {
            // Nothing on screen is what the next full frame expects, and the
            // message is one line wide, so drop the buffer: the frame after
            // this must repaint rather than trust rows it never painted.
            self.painted.clear();
            self.painted_width = 0;
            // There is no list on this screen, so there is no row for the
            // pointer to press.
            self.list_drawn = false;
            let mut screen = term::Screen::new(&mut *out);
            screen.move_to(0, 0)?;
            screen.clear_all()?;
            screen.flush()?;
            return self.write_line(
                out,
                0,
                MIN_WIDTH,
                &format!("terminal {width}x{height} is too small — need {MIN_WIDTH}x{min_height}")
                    .with(self.palette.dim)
                    .to_string(),
            );
        }

        // The field is drawn before the list, because the list's room is
        // what the field did not take: a query too long for one row grows
        // the field by whole rows, and every row it takes is a row the
        // list does not get. A field that fits is one row and takes
        // nothing, which is the terminal it has always been.
        //
        // The per-keystroke latency is the headline number. No label: the
        // video puts a green "8.1 ms" flush right of the prompt, with no word
        // before it.
        let latency = if self.settings.latency_display.shows_header_last() {
            match self.meter.last() {
                Some(us) => duration(us).with(self.palette.good).to_string(),
                None => String::new(),
            }
        } else {
            String::new()
        };
        let field = self.field_rows(width, &latency, Self::field_box(height));
        let field_rows = field.len();

        // Header, the field's rows, rule and footer leave four rows for the
        // list when the field is one row, and the strip of tabs takes one
        // more when it is drawn. The field's own rows are subtracted from
        // what is left: the list loses exactly the rows the field took.
        let list_height = height.saturating_sub(4 + strip + field_rows.saturating_sub(1));
        self.page = list_height;
        self.clamp_selection();

        // The rows above the list: the header, the strip when it is drawn,
        // the field and the rule. A click is read against this row, so it
        // is measured where the frame is laid out and kept for the next
        // press rather than computed a second time somewhere else. The
        // frame starts at row zero: the header, the strip, then every row
        // of the field, then the rule — a field of one row leaves the
        // third row, which is the row it has always been.
        self.list_row = 2 + strip + field_rows;

        let mut rows: Vec<String> = Vec::with_capacity(height);

        // The layout: brand in bold white, two spaces, then a dim
        // subtitle that carries the volume and the entry count.
        //
        // The count is the source's own: the daemon says how many entries
        // its index holds, and a source that cannot say leaves the header
        // saying that the count is not known. The sentence is not there
        // for the looks — a header that says "0" about an index of a
        // thousand entries is a wrong fact, and a wrong fact is worse
        // than no fact.
        let text = Text::for_lang(self.lang);
        let count = match self.indexed {
            Some(n) => rgy_launcher::counted(
                n as u64,
                self.lang,
                text.terminal_file_and_folder,
                text.terminal_files_and_folders,
            ),
            None => text.terminal_count_unknown.to_string(),
        };
        let mut badges = String::new();
        let active_mode = SearchMode::of_query(&self.input);
        if active_mode != SearchMode::Names {
            badges.push_str(&format!(" [{}]", active_mode.badge()));
        }
        let lang_badge = self.tabs.current().lang_order.badge();
        if !lang_badge.is_empty() {
            badges.push_str(&format!(" {lang_badge}"));
        }
        if !self.marked.is_empty() {
            badges.push_str(&format!(" [●{}]", self.marked.len()));
        }
        let subtitle = format!(
            "{} · {}{}",
            // The root is the user's own path, and the terminal reads an
            // escape in it as an escape.
            term::safe_text(&self.root).with(self.palette.dim),
            count.as_str().with(self.palette.dim),
            badges.as_str().with(self.palette.accent),
        );
        rows.push(format!(
            "{}  {}",
            self.brand.word(text).with(self.palette.ink).bold(),
            subtitle
        ));

        // The strip of tabs, between the header and the prompt: the labels
        // in the order the settings hold them, and the active one marked.
        // It is a row of its own and it is only there when there are two
        // tabs or more, so a terminal with one tab is the terminal it was.
        if self.strip_visible() {
            self.tab_row = Some(rows.len());
            let strip_line = self.strip_line();
            rows.push(strip_line);
        }

        // The field, one row when it fits and one row per wrap when it does
        // not, and the rule under it. Nothing between them: the rule is the
        // list's edge, and it is directly below the field's last row.
        rows.extend(field);
        rows.push("─".repeat(width).with(self.palette.border).to_string());

        // The panel, when there is one, is drawn over the results: the
        // same place the window puts the preview and the menu. The
        // settings panel, the actions menu and a plain notice all take
        // that place, in that order of priority.
        let panel = self.panel_rows(width, height);

        let first = self.top.min(self.results.len());
        let last = (first + list_height).min(self.results.len());

        // The list is what the pointer can press only when it is the thing
        // on screen: a panel draws over it, and an empty list has no row to
        // press at all. Both are facts of this frame, so they are kept with
        // the rest of its geometry.
        self.list_drawn = panel.is_none() && !self.results.is_empty();

        // The name flows flush left, the parent path dimmed after a
        // two-space gap, with no column rule between them. Every row of the
        // list is present even when empty: a shrinking list would otherwise
        // leave the previous frame's entries on screen below the last match.
        //
        // What the empty list says depends on why it is empty. An empty box
        // is not a question — the window's rule, and the product's — so
        // "no matches" there is the answer to a question nobody asked; the
        // row says that there is nothing to type. A question that was asked
        // and found nothing says "no result". A tab whose filters are set is
        // a question even with an empty field, so it says "no result" too.
        let split_active = panel.is_none()
            && self.split_preview
            && width >= 100
            && self.calc_result.is_none()
            && !self.results.is_empty();
        let left_width = if split_active {
            (width * 52) / 100
        } else {
            width
        };
        self.list_width = if self.list_drawn { left_width } else { 0 };
        let split_lines: Vec<String> = if split_active {
            let right_width = width.saturating_sub(left_width + 3).max(1);
            let selected = self.selected_path();
            if let Some((cached_path, p)) = &self.split_data
                && selected.as_deref() == Some(cached_path.as_str())
            {
                let ext = std::path::Path::new(cached_path)
                    .extension()
                    .and_then(|e| e.to_str());
                let split_q = rgy_launcher::layer::Split::of(&self.input);
                let needle = if split_q.is_content() {
                    split_q.pattern()
                } else {
                    self.input.trim()
                };
                let needle_opt = (!needle.is_empty() && !needle.starts_with('>')).then_some(needle);
                let mut pane = vec![
                    term::safe_text(&p.title)
                        .with(self.palette.ink)
                        .bold()
                        .to_string(),
                ];
                let above_header =
                    p.start_line > 1 && p.lines.first().is_some_and(|l| l.starts_with('…'));
                let numbered_start = p.start_line > 0;
                for (i, l) in p.lines.iter().enumerate().skip(p.scroll) {
                    if pane.len() >= list_height {
                        break;
                    }
                    let safe = term::safe_text(l);
                    let clipped = elide_head(&safe, right_width);
                    let line_num = if numbered_start {
                        if i == 0 && above_header {
                            None
                        } else {
                            Some(p.start_line + (i - usize::from(above_header)) as u32)
                        }
                    } else {
                        Some(i as u32 + 1)
                    };
                    if line_num.is_some() && p.highlight_line == line_num {
                        pane.push(
                            clipped
                                .with(self.palette.accent)
                                .bold()
                                .reverse()
                                .to_string(),
                        );
                    } else if i == 0 && above_header {
                        pane.push(clipped.with(self.palette.dim).to_string());
                    } else {
                        pane.push(render_highlighted_preview(
                            &clipped,
                            ext,
                            needle_opt,
                            &self.palette,
                        ));
                    }
                }
                pane
            } else if let Some(path) = selected {
                vec![
                    term::safe_text(name_of(&path))
                        .with(self.palette.ink)
                        .bold()
                        .to_string(),
                    text.reading.with(self.palette.dim).to_string(),
                ]
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        let empty_rows: Vec<String> =
            if panel.is_none() && self.calc_result.is_none() && self.results.is_empty() {
                if self.partial {
                    vec![
                        format!("  {}", text.searching)
                            .with(self.palette.dim)
                            .to_string(),
                    ]
                } else if !self.asks_a_question() && !self.is_command() {
                    match self.settings.empty_view {
                        EmptyView::Hint => {
                            vec![
                                format!("  {}", text.terminal_type_to_search)
                                    .with(self.palette.dim)
                                    .to_string(),
                            ]
                        }
                        EmptyView::Recent => {
                            let mut items = self.runner.recents();
                            if items.is_empty() {
                                items = self.queries.entries().iter().rev().cloned().collect();
                            }
                            if items.is_empty() {
                                vec![
                                    format!("  {}", text.terminal_type_to_search)
                                        .with(self.palette.dim)
                                        .to_string(),
                                ]
                            } else {
                                items
                                    .into_iter()
                                    .take(list_height)
                                    .map(|item| {
                                        format!("  ↺ {}", term::safe_text(&item))
                                            .with(self.palette.dim)
                                            .to_string()
                                    })
                                    .collect()
                            }
                        }
                        EmptyView::Stars => {
                            let paths = self.stars.paths();
                            if paths.is_empty() {
                                vec![
                                    format!("  {}", text.no_starred_files)
                                        .with(self.palette.dim)
                                        .to_string(),
                                ]
                            } else {
                                paths
                                    .iter()
                                    .take(list_height)
                                    .map(|p| {
                                        format!("  * {}", term::safe_text(p))
                                            .with(self.palette.accent)
                                            .to_string()
                                    })
                                    .collect()
                            }
                        }
                    }
                } else {
                    vec![
                        format!("  {}", text.no_result)
                            .with(self.palette.dim)
                            .to_string(),
                    ]
                }
            } else {
                Vec::new()
            };

        for offset in 0..list_height {
            let row = first + offset;
            rows.push(match &panel {
                Some(lines) => lines.get(offset).cloned().unwrap_or_default(),
                None => {
                    if let Some(calc) = &self.calc_result {
                        if offset == 0 {
                            let hint = match self.lang {
                                Lang::Portuguese => "Enter copia",
                                _ => "Enter copies",
                            };
                            let mut val = term::safe_text(&calc.copy_value);
                            if !calc.detail.is_empty() {
                                val.push_str("  (");
                                val.push_str(&term::safe_text(&calc.detail));
                                val.push(')');
                            }
                            format!(
                                "  {} {}   {}",
                                "=".with(self.palette.accent).bold(),
                                val.with(self.palette.good).bold(),
                                hint.with(self.palette.dim)
                            )
                        } else {
                            String::new()
                        }
                    } else if self.results.is_empty() {
                        empty_rows.get(offset).cloned().unwrap_or_default()
                    } else if row < last {
                        let left_cell = self.result_cell(row, left_width);
                        if split_active {
                            let right_width = width.saturating_sub(left_width + 3);
                            let used = display_width(&left_cell);
                            let pad = left_width.saturating_sub(used);
                            let sep = " │ ".with(self.palette.border);
                            let right_cell =
                                split_lines.get(offset).map(String::as_str).unwrap_or("");
                            format!(
                                "{left_cell}{}{sep}{}",
                                " ".repeat(pad),
                                truncate_visible(right_cell, right_width)
                            )
                        } else {
                            left_cell
                        }
                    } else {
                        String::new()
                    }
                }
            });
        }

        rows.push(self.footer_line(width));
        let rows = match self.exit {
            // The box that asks whether to leave is drawn **over** the
            // frame, centred, so it is the same box at every size: the
            // row it lands on is rewritten and needs nothing from the
            // layout around it. The list was painted under it, so a click
            // lands on nothing: no row of it is on the screen.
            Some(dialog) => {
                self.list_drawn = false;
                self.list_width = 0;
                let box_ = self.exit_box(width, height, dialog);
                overlay(rows, height, box_.top, box_.lines)
            }
            None => rows,
        };
        self.paint(out, width, height, rows)
    }

    /// The box that asks whether to leave, ready to be drawn over the
    /// frame: its height and the lines it holds.
    fn exit_box(&self, width: usize, height: usize, dialog: ExitDialog) -> ExitBox {
        let text = Text::for_lang(self.lang);
        // The two answers side by side, the chosen one in reverse video —
        // the same mark the selected row carries.
        let answer = |word: &str, chosen: bool| {
            let cell = format!("  {word}  ");
            if chosen {
                cell.with(self.palette.ink).bold().reverse().to_string()
            } else {
                cell.with(self.palette.dim).to_string()
            }
        };
        // The content is built in cells: the box is as wide as the
        // widest line it holds, inside the terminal, and every line is
        // padded to that width so the box is a box and not a shape.
        let inner = width.saturating_sub(2).max(1);
        // The box has to fit the smallest terminal it can be asked on
        // ([`MIN_HEIGHT`]); so it carries no blank lines of its own — the
        // title, the two answers and the hint are the box.
        //
        // The answers are one row, and it is **not** wrapped: `wrap`
        // splits on the spaces between the two cells, so it would put
        // one answer on each line and a two-answer box would read as two
        // questions. A narrow terminal gets the row cut from the end,
        // which keeps "leave" whole — the answer a user came for.
        let answers = format!(
            "{}   {}",
            answer(text.quit_leave, dialog.taken() == ExitAnswer::Leave),
            answer(text.quit_stay, dialog.taken() == ExitAnswer::Stay),
        );
        let title_lines: Vec<String> = wrap(text.notice_quit_title, inner)
            .into_iter()
            .map(|piece| piece.with(self.palette.ink).bold().to_string())
            .collect();
        let hint_lines: Vec<String> = wrap(text.notice_quit_hint, inner)
            .into_iter()
            .map(|piece| piece.with(self.palette.dim).to_string())
            .collect();
        // The title, the answers on their own row, then the hint.
        let mut lines = title_lines;
        lines.push(answers);
        lines.extend(hint_lines);
        let width_of = lines
            .iter()
            .map(|line| display_width(line))
            .max()
            .unwrap_or(0)
            .min(inner);
        let edge = "│".with(self.palette.border).to_string();
        let mut out = vec![format!(
            "┌{}┐",
            "─".repeat(width_of).with(self.palette.border)
        )];
        for line in lines {
            // A row the terminal cannot hold is cut from its end, not
            // wrapped: the answers read as one question (above), and the
            // box's edge still lines up with the box's top.
            let line = if display_width(&line) > width_of {
                truncate_visible(&line, width_of)
            } else {
                line
            };
            let pad = width_of.saturating_sub(display_width(&line));
            out.push(format!("{edge}{line}{}{edge}", " ".repeat(pad)));
        }
        out.push(format!(
            "└{}┘",
            "─".repeat(width_of).with(self.palette.border)
        ));
        // Centred on the frame: a box that lands on the last row has its
        // last line cut, and the hint line is the one that must not be.
        let top = height.saturating_sub(out.len()) / 2;
        // And centred across it: the box is as wide as its widest line,
        // and the room left over is split either side of it.
        let box_width = width_of + 2;
        let left = width.saturating_sub(box_width) / 2;
        let pad = " ".repeat(left);
        let lines = out.into_iter().map(|line| format!("{pad}{line}")).collect();
        ExitBox { top, lines }
    }

    /// Paint `rows` over whatever is on screen, rewriting only what differs.
    ///
    /// The frame used to clear and redraw every row of the terminal, on every
    /// keystroke. That is a full screen of output per key and, on a real
    /// terminal, a visible flash between clearing a row and drawing it again.
    /// Holding the previous frame means the usual edit touches one row -- the
    /// prompt -- and everything else is left alone.
    ///
    /// A frame whose height or width differs from the last one has no rows in
    /// common with it, so it is painted whole.
    fn paint(
        &mut self,
        out: &mut impl Write,
        width: usize,
        height: usize,
        rows: Vec<String>,
    ) -> std::io::Result<()> {
        let stale = self.painted.len() != height || self.painted_width != width;
        // Truncate once, then compare and store the same string: truncating
        // per row on both passes doubles the work of the whole frame.
        let rendered: Vec<String> = rows.iter().map(|c| truncate_visible(c, width)).collect();
        let mut frame: Vec<u8> = Vec::with_capacity(height * 64);
        {
            let mut screen = term::Screen::new(&mut frame);
            for (row, cell) in rendered.iter().enumerate() {
                if stale || self.painted.get(row) != Some(cell) {
                    screen.move_to(0, row as u16)?;
                    screen.background(self.palette.bg)?;
                    screen.clear_line()?;
                    screen.print(cell)?;
                }
            }
        }
        if !frame.is_empty() {
            out.write_all(&frame)?;
        }
        self.painted = rendered;
        self.painted_width = width;
        out.flush()
    }

    /// The strip of tabs: every label in order, two spaces apart, and the
    /// active one in **reverse video**.
    ///
    /// Reverse video is the mark the terminal already uses for the selected
    /// row and for the row the settings panel lit, so the active tab reads
    /// the way every other "this one" reads in this face; the other labels
    /// are dim, the way the header's subtitle is. The labels come from the
    /// settings file, so they are made safe before they are painted: the
    /// terminal reads an escape in them as an escape.
    fn strip_line(&mut self) -> String {
        let mut line = String::new();
        let mut col = 0u16;
        self.tab_spans.clear();
        for (index, tab) in self.tabs.all().iter().enumerate() {
            if index > 0 {
                line.push_str("  ");
                col = col.saturating_add(2);
            }
            let count = if index == self.tabs.active() {
                self.asks_a_question().then_some(self.results.len())
            } else {
                self.tabs
                    .id_at(index)
                    .and_then(|id| self.views.get(&id))
                    .filter(|view| view.filtered || !tab.filters.trim().is_empty())
                    .and_then(|view| (!view.results.is_empty()).then_some(view.results.len()))
            };
            let safe = term::safe_text(&tab.display_label_with_count(count));
            let w = cells(&safe) as u16;
            self.tab_spans.push((col, col.saturating_add(w), index));
            col = col.saturating_add(w);
            let colour = tab
                .accent
                .map(|rgb| term::Color::Rgb {
                    r: rgb.r,
                    g: rgb.g,
                    b: rgb.b,
                })
                .unwrap_or(self.palette.dim);
            let styled = safe.with(colour);
            line.push_str(&if index == self.tabs.active() {
                styled.reverse().to_string()
            } else {
                styled.to_string()
            });
        }
        line
    }

    /// The box the field may grow to, in rows, for a frame of this height.
    ///
    /// The field grows by whole rows rather than scrolling its text
    /// sideways, and it takes those rows from the list
    /// ([`App::draw`] subtracts them). It stops at a quarter of the
    /// frame, never below the one row it has always had, and never far
    /// enough to take the last two rows the list keeps: a field that ate
    /// the list would be a terminal that answers a question nobody can
    /// then read the answer to.
    fn field_box(height: usize) -> usize {
        (height / 4).max(1).min(height.saturating_sub(2)).max(1)
    }

    /// The field's rows, the head of the query first, ready to be drawn.
    ///
    /// The query wraps on **cells** ([`wrap_cells`]) — a wide character
    /// takes two and a combining mark none, so a count in bytes or in
    /// characters is a row that is the wrong width. The wrap breaks at a
    /// word boundary when there is one before the row's end and inside a
    /// word only when a single word is longer than the row.
    ///
    /// The rows kept are the ones around the caret: a field that fits
    /// keeps its one row, byte for byte, and a field that does not scrolls
    /// **down** (dropping the leading rows) only when the caret's row would
    /// fall below the room the frame gives it. The caret is then on the row
    /// the wrap put it on, and adding a character at the end of a long
    /// query moves the frame by a row at most — it does not jump back to
    /// the head.
    fn field_rows(&self, width: usize, latency: &str, box_rows: usize) -> Vec<String> {
        // `latency` arrives styled, so measure what it occupies on screen
        // rather than counting its escape sequences.
        let latency_width = display_width(latency);
        // `❯ ` is two cells and the caret bar one more; the rest is query.
        let budget = width.saturating_sub(2 + 1 + latency_width + usize::from(!latency.is_empty()));

        let chars: Vec<char> = self.input.chars().collect();
        let caret = self.caret.min(chars.len());
        // The caret bar is a cell after the last character of a full row, so
        // the text wraps to one cell less than `budget` — the room the query
        // has, which already leaves out the prompt and the timing on every
        // row — a row that ended on the terminal's last column would push
        // its bar off the edge, and the terminal would wrap it itself and
        // draw the rest of the frame one row down.
        let wrapped = wrap_cells(&chars, budget.saturating_sub(1));
        let window = wrapped.len().min(box_rows.max(1));
        let caret_row = row_of(&wrapped, caret);
        let first = caret_row
            .saturating_add(1)
            .saturating_sub(window)
            .min(wrapped.len().saturating_sub(window));

        let selected = self.selection();
        let accent = self.palette.accent;
        let ink = self.palette.ink;
        let mut rows: Vec<String> = Vec::with_capacity(window);
        for (number, row) in wrapped.iter().enumerate().skip(first).take(window) {
            // The recording shows `❯` in blue on the first row, the query in
            // bold white, and the caret as a solid blue half-block — `▌`
            // fills the left half of a cell, the 9 px of a 16 px cell the
            // video shows. A bar cursor goes at the insertion point, so the
            // character under the caret stays readable rather than being
            // overwritten or inverted. The roles are the theme's: the accent
            // is the recording's blue, the ink its white.
            //
            // A row after the first has no prompt, and the room the prompt
            // took is blank, so the wrapped text lines up under the query it
            // continues — a row that started at column zero would read as a
            // line of its own and not as the next one.
            let mut line = if number == 0 {
                let mut line = "❯".with(accent).to_string();
                line.push(' ');
                line
            } else {
                " ".repeat(2)
            };
            // The row is a half-open range of character offsets, and its
            // last offset is the row after it's first: the caret sits on a
            // boundary and a selection is split at it. Every point is
            // clamped into the row — the caret is on one row and the slice
            // of this one must not run past it — or a row would draw the
            // text of every row below it too.
            let last = row.end();
            let at = caret.clamp(row.start, last);
            let mut points = vec![row.start, at, last];
            if let Some((from, to)) = selected {
                points.push(from.clamp(row.start, last));
                points.push(to.clamp(row.start, last));
            }
            points.sort_unstable();
            points.dedup();
            for pair in points.windows(2) {
                let (from, to) = (pair[0], pair[1]);
                if number == caret_row && from == at && at < last {
                    line.push_str(&"▌".with(accent).to_string());
                }
                if from >= to {
                    continue;
                }
                let raw: String = chars[from..to].iter().collect();
                let text = term::safe_text(&raw);
                let styled = text.with(ink).bold();
                let inside = matches!(selected, Some((a, b)) if from >= a && to <= b);
                line.push_str(&if inside {
                    styled.reverse().to_string()
                } else {
                    styled.to_string()
                });
            }
            // The caret at the very end of a row has no character after it
            // on this row, so the bar goes on that end.
            if number == caret_row && caret == last && at == last {
                line.push_str(&"▌".with(accent).to_string());
                if number == wrapped.len().saturating_sub(1)
                    && self.anchor.is_none()
                    && caret == chars.len()
                    && let Some(ghost) = rgy_launcher::query::ghost_suffix(&self.input, caret)
                {
                    let used = display_width(&line);
                    let avail = width
                        .saturating_sub(used + latency_width + usize::from(!latency.is_empty()));
                    if avail > 0 {
                        let clipped = elide_head(&term::safe_text(&ghost), avail);
                        if !clipped.is_empty() {
                            line.push_str(&clipped.with(self.palette.dim).to_string());
                        }
                    }
                }
            }
            rows.push(line);
        }
        if let (Some(last), false) = (rows.last_mut(), latency.is_empty()) {
            // The timing is flush right on the field's last row: it is one
            // number about the frame, and the bottom of the field is where
            // the eye already is.
            let used = display_width(last);
            last.push_str(&" ".repeat(width.saturating_sub(used + latency_width)));
            last.push_str(latency);
        }
        rows
    }

    /// Each row is laid out as: the star mark, white name, two spaces, dim
    /// parent. No column rule; the gap carries the layout, and the name's
    /// room and the parent's are measured in cells. The name is regular
    /// weight — only the brand and the query are bold in the recording.
    ///
    /// **Every** row carries a mark, and both marks take the same cells: the
    /// starred row's `*` in the accent role, the unstarred row's dim dot in
    /// the same two cells. That is what makes the mark clickable — a mark
    /// only the starred rows carry is a mark there is nothing to press — and
    /// it is why the room the mark takes is taken from the name's and the
    /// parent's on every row alike: a row that is not starred is laid out
    /// cell for cell exactly as a row that is, so putting a star on a row or
    /// taking it off moves nothing else in the row, and the rows after it
    /// are where they were.
    fn result_cell(&self, row: usize, width: usize) -> String {
        let path = &self.results[row];
        let name = name_of(path);
        let starred = self.stars.contains(path);
        // The name's room is measured in cells — a CJK ideograph is two
        // cells wide — and the name that does not fit is cut by the
        // model's own rule: in the middle, the way the window cuts it, so
        // the two faces show the same name.
        let lead = cells(STAR_MARK);
        let badge = if width >= 60 && row >= self.top && row - self.top < 9 {
            format!(" {}", row - self.top + 1)
        } else {
            String::new()
        };
        let is_cloud = self.clouds.get(row).copied().unwrap_or(false);
        let cloud_tag = if is_cloud && width >= 40 {
            format!(" {}", Text::for_lang(self.lang).cloud_tag)
        } else {
            String::new()
        };
        let badge_w = cells(&cloud_tag) + cells(&badge);
        let room = width.saturating_sub(2 + lead + badge_w);
        let (name_cell, name_cells) = self.styled_name(row, name, room);
        // The parent gets the rest of the row.
        let dir_width = width.saturating_sub(name_cells + 2 + lead + badge_w);
        // Content hits carry a matched line snippet; name hits show their parent folder.
        let secondary = match self.contexts.get(row).filter(|s| !s.is_empty()) {
            Some(ctx) => term::safe_text(ctx),
            None => term::safe_text(&shorten_home(parent_of(path))),
        };
        let is_marked = self.marked.contains(path);
        let mark = if is_marked {
            "● ".with(self.palette.good).to_string()
        } else if starred {
            STAR_MARK.with(self.palette.accent).to_string()
        } else {
            STAR_MARK_OFF.with(self.palette.dim).to_string()
        };
        let cell = format!(
            "{mark}{name}  {dir}{cloud}{badge}",
            name = name_cell,
            dir = elide_tail(&secondary, dir_width).with(self.palette.dim),
            cloud = cloud_tag.as_str().with(self.palette.dim),
            badge = badge.as_str().with(self.palette.dim),
        );
        if row == self.selected {
            cell.reverse().to_string()
        } else {
            cell
        }
    }

    /// The name of the row, in the colours the frame is drawn in, and the
    /// cells it takes.
    ///
    /// The cut is the model's own ([`rgy_launcher::elide`]): a name that
    /// does not fit is cut in the middle, the end of the name kept whole,
    /// and the characters the query matched are the model's runs. The two
    /// faces cut a name the same way and mark it the same way — a row
    /// that shows one end of a name when the query does not match and the
    /// other end when it does is a row that jumps about as the user types.
    ///
    /// The text is made safe before it is painted: the name comes from
    /// the disk, and the terminal reads an escape in it as an escape. The
    /// runs are computed on the raw name — the marks are on the
    /// characters the engine matched, and the escape does not move them.
    fn styled_name(&self, row: usize, name: &str, room: usize) -> (String, usize) {
        let matched = self.matched.get(row).map(|m| m.as_slice()).unwrap_or(&[]);
        let cut = rgy_launcher::elide::cut(name, room as i32, |text| cells(text) as i32);
        let runs = rgy_launcher::elide::runs(name, matched, cut);
        let mut out = String::new();
        let mut used = 0usize;
        for (run, is_matched) in runs {
            let safe = term::safe_text(&run);
            used += cells(&safe);
            let styled = style_run(&safe, is_matched, &self.palette);
            if is_matched && self.settings.vision.non_color_cues && !safe.is_empty() {
                out.push_str("\x1b[4m");
                out.push_str(&styled);
                out.push_str("\x1b[24m");
            } else {
                out.push_str(&styled);
            }
        }
        (out, used)
    }

    /// Footer: the answer, the chart, first/p50/p90.
    ///
    /// The video has no match count on the right edge — the count info is
    /// in the header — but the *answer* is the footer now: how many results
    /// the question had, and which layer answered it, in the words the
    /// window uses in the line under the field.
    ///
    /// As the terminal narrows the label and the chart compete for the
    /// room, and the count wins: it is the truth about the question, and
    /// the chart is the history of it. The browse view has no count to
    /// say — the header carries the size of the index — so its label is
    /// the prose, and the prose is the first thing to go. The percentile
    /// numbers stay. The cold first query is reported separately on
    /// purpose — it is the outlier the sparkline exists to show, and it
    /// must not sit inside p50/p90.
    fn footer_line(&self, width: usize) -> String {
        // The prose and the figures are the vocabulary's and the meter's,
        // and the terminal says them the way the window says them: one
        // table, one meter, two faces.
        let text = Text::for_lang(self.lang);
        // The dialog that creates a tab holds the keyboard, so the line
        // under the prompt says what its keys do — the same hint the window
        // shows beside its own dialog, in the language the launcher speaks.
        if let Some(dialog) = self.new_tab.as_ref() {
            let hint = if dialog.editing_index().is_some() {
                text.edit_tab_hint
            } else {
                text.new_tab_hint
            };
            let mut line = hint.with(self.palette.dim).to_string();
            let used = display_width(&line);
            if used < width {
                line.push_str(&" ".repeat(width - used));
            }
            return line;
        }
        // The exit box asks and is answered by its own keys, and the line
        // under it says which: a box that asks a question and says
        // nothing about the keys leaves the user pressing keys it does
        // not answer.
        if self.exit.is_some() {
            let mut line = text.notice_quit_hint.with(self.palette.dim).to_string();
            let used = display_width(&line);
            if used < width {
                line.push_str(&" ".repeat(width - used));
            }
            return line;
        }
        // The palette is steered by the keys the footer's own line names,
        // and the line is the one it shows in the panel: the same words
        // in the same place, so the list and its keys read together.
        if self.commands.is_some() {
            let mut line = text.command_palette_help.with(self.palette.dim).to_string();
            let used = display_width(&line);
            if used < width {
                line.push_str(&" ".repeat(width - used));
            }
            return line;
        }
        // A source that cannot say how big its index is has not answered
        // yet, and the first thing the footer has to say is that there is
        // no daemon answering: a screen that says "no result" over a daemon
        // that is not there is the one lie the launcher cannot afford,
        // because the sentence the window shows under the field is this
        // one.
        let daemon_gone = self.source.is_some() && self.indexed.is_none();
        // The label is the answer, when there was a question: how many
        // results it had, and which layer answered it. The browse view
        // asks for nothing and has no answer to say.
        let label = if self.partial {
            // The answer is still being refined, so there is no count to
            // say: the number on screen would be replaced a moment later.
            text.searching.to_string()
        } else if self.filtered {
            // The count sentence is the model's, the same the window's line
            // under the field says (X1): a miss names the question, a capped
            // answer says there is more, not "50 results" about a cut list.
            let question = self.rows_query.as_deref().unwrap_or("");
            let mut label = rgy_launcher::answer_count_sentence(
                self.total as u64,
                self.request_limit() as u64,
                false,
                question,
                self.lang,
            );
            match self.layer {
                Some(Layer::Content) => {
                    label.push_str(&format!(" · {}", text.layer_content));
                    // Which machine answered, and whether the daemon behind
                    // it carries a pack store of its own: the window says
                    // both in the line under the field, and the terminal's
                    // footer is that line. The word is the model's, said in
                    // the language the user reads.
                    if let Some(backend) = self.backend {
                        label.push_str(&format!(" · {}", backend.label(self.lang)));
                    }
                    if self.pack_store {
                        label.push_str(&format!(" · {}", text.pack_store_mark));
                    }
                }
                Some(Layer::Names) => label.push_str(&format!(" · {}", text.layer_names)),
                None => {}
            }
            // The daemon's absence is said **after** the count, the way the
            // window's line says it: the answers exist — the local index
            // answered them — and the user is told who is missing.
            if daemon_gone {
                label.push_str(&format!(" · {}", text.no_daemon));
            }
            // And what the answer had to say about itself: the daemon's own
            // words, joined the way the window's line joins its parts.
            for warning in &self.warnings {
                label.push_str(&format!(" · {}", term::safe_text(warning)));
            }
            if !self.partial && self.results.is_empty() {
                let tab = self.tabs.current();
                if !tab.filters.trim().is_empty() {
                    let safe_tab = term::safe_text(&tab.label);
                    let safe_filters = term::safe_text(tab.filters.trim());
                    label.push_str(&format!(
                        " · {}",
                        text.no_results_tab_hint
                            .replace("{tab}", &safe_tab)
                            .replace("{filters}", &safe_filters)
                    ));
                }
            }
            label
        } else if daemon_gone {
            text.no_daemon.to_string()
        } else {
            text.terminal_prose_search.to_string()
        };
        // The count is the truth about the question; the prose is a line
        // about the search. The truth survives the chart; the prose does
        // not.
        let truth = self.filtered;
        let latency_mode = self.settings.latency_display;
        let allow_spark = latency_mode.shows_graph();
        let stats = match latency_mode {
            LatencyDisplay::Full => self.meter.stats(text).unwrap_or_default(),
            LatencyDisplay::Average | LatencyDisplay::Last | LatencyDisplay::Stats => self
                .meter
                .view(0)
                .format_for(latency_mode, text)
                .unwrap_or_default(),
            LatencyDisplay::Off => String::new(),
        };

        let label_width = cells(&label);
        let stats_width = cells(&stats);

        let mut line = String::new();
        let mut spark_width = 0usize;
        // The statistics are the history of the question and the count is
        // the question itself: when the two do not fit, the history goes.
        let mut say_stats = !stats.is_empty();

        // Label + sparkline + stats. As the budget shrinks the label and
        // the history compete: the count keeps its place and the chart
        // goes, and in the browse view the prose goes first.
        if allow_spark && width >= label_width + stats_width + 4 {
            line.push_str(&label.with(self.palette.dim).to_string());
            spark_width = 24.min(width.saturating_sub(label_width + stats_width + 4));
        } else if !stats.is_empty() && width >= label_width + stats_width + 2 {
            // The label and the statistics fit, and the chart does not (or
            // is hidden): the chart is the history of it, and it goes first.
            line.push_str(&label.with(self.palette.dim).to_string());
        } else if stats.is_empty() && width >= label_width {
            line.push_str(&label.with(self.palette.dim).to_string());
        } else if truth && width >= label_width {
            // The statistics do not fit beside the count, and they are the
            // history of it too: the history goes and the count stays.
            //
            // The width of the statistics is the width of the times they
            // carry, so a count that survived on a fast machine was gone
            // on a slow one — and the count is the truth about the
            // question, not the speed of the machine that answered it.
            line.push_str(&label.with(self.palette.dim).to_string());
            say_stats = false;
        } else if allow_spark && width >= stats_width + 4 {
            spark_width = 24.min(width.saturating_sub(stats_width + 4));
        }

        if spark_width > 0 {
            if !line.is_empty() {
                line.push_str("  ");
            }
            line.push_str(
                &self
                    .meter
                    .sparkline(spark_width)
                    .with(self.palette.good)
                    .to_string(),
            );
        }
        if !stats.is_empty() && say_stats {
            if !line.is_empty() {
                line.push_str("  ");
            }
            line.push_str(&stats.with(self.palette.good).to_string());
        }
        if let Some(meta) = self.selected_meta_label() {
            let used_now = display_width(&line);
            let meta_w = cells(&meta) + 2;
            if used_now + meta_w <= width {
                line.push_str(&format!("  {}", meta.as_str().with(self.palette.dim)));
            }
        }

        // Pad to the right edge in case the budget is bigger than the content
        // we could lay down (rare, but happens at very wide widths).
        let used = display_width(&line);
        if used < width {
            line.push_str(&" ".repeat(width - used));
        }
        line
    }

    fn write_line(
        &self,
        out: &mut impl Write,
        row: u16,
        width: usize,
        cell: &str,
    ) -> std::io::Result<()> {
        // Re-assert the background before every clear: `Clear` paints with the
        // currently active background, and a styled span may have reset it.
        let mut screen = term::Screen::new(out);
        screen.move_to(0, row)?;
        screen.background(self.palette.bg)?;
        screen.clear_line()?;
        screen.print(&truncate_visible(cell, width))?;
        screen.flush()
    }
}

/// A number, one step in the direction the key said, inside the range
/// the settings hold.
fn step(value: u32, by: i32, min: u32, max: u32, dir: i32) -> u32 {
    let moved = value as i64 + by as i64 * dir as i64;
    moved.clamp(min as i64, max as i64) as u32
}

fn render_highlighted_preview(
    line: &str,
    ext: Option<&str>,
    query: Option<&str>,
    palette: &Palette,
) -> String {
    let mut out = String::new();
    for (seg, kind) in highlight_line(line, ext, query) {
        let styled = match kind {
            TokenKind::Plain => seg.as_str().with(palette.ink).to_string(),
            TokenKind::Keyword => seg.as_str().with(palette.accent).bold().to_string(),
            TokenKind::StringLit => seg.as_str().with(palette.good).to_string(),
            TokenKind::Comment => seg.as_str().with(palette.dim).to_string(),
            TokenKind::Number => seg.as_str().with(palette.matched).to_string(),
            TokenKind::Match => seg
                .as_str()
                .with(palette.matched)
                .bold()
                .reverse()
                .to_string(),
        };
        out.push_str(&styled);
    }
    out
}

fn step_template_choices(current: &mut String, choices: &[String], dir: i32) {
    if choices.is_empty() {
        return;
    }
    let at = choices
        .iter()
        .position(|name| name == current)
        .map(|at| at as i64)
        .unwrap_or(0);
    let next = (at + dir as i64).rem_euclid(choices.len() as i64) as usize;
    *current = choices[next].clone();
}

fn format_theme_value_with(name: &str, resolved: Theme, text: &Text) -> String {
    let badge = if Theme::is_auto(name) {
        text.theme_auto
    } else if resolved.is_light() {
        text.theme_light
    } else {
        text.theme_dark
    };
    format!("{name} ({badge})")
}

fn theme_badge(name: &str, text: &Text) -> &'static str {
    match Theme::named(name) {
        Some(theme) if theme.is_light() => text.theme_light,
        Some(_) => text.theme_dark,
        None => "",
    }
}

fn format_theme_value(name: &str, text: &Text) -> String {
    let badge = theme_badge(name, text);
    if badge.is_empty() {
        name.to_string()
    } else {
        format!("{name} ({badge})")
    }
}

fn theme_swatches_for_theme(theme: Theme, include_selected: bool) -> String {
    if !palette::truecolor() || palette::no_colour() {
        return String::new();
    }
    let chip = |rgb: Rgb| {
        "▪"
            .with(Color::Rgb {
                r: rgb.r,
                g: rgb.g,
                b: rgb.b,
            })
            .to_string()
    };
    let mut out = format!(
        "{}{}{}",
        chip(theme.accent),
        chip(theme.matched),
        chip(theme.good)
    );
    if include_selected {
        out.push_str(&chip(theme.selected));
    }
    out
}

/// One of a short list, one step in the direction the key said.
fn cycle<T: Copy + PartialEq>(all: &[T], current: T, dir: i32) -> T {
    let at = all
        .iter()
        .position(|one| *one == current)
        .map(|at| at as i64)
        .unwrap_or(0);
    all[(at + dir as i64).rem_euclid(all.len() as i64) as usize]
}

/// The sentence for a stop the machine refused.
///
/// The tool's own words first: they say what refused and why. And then the
/// command that would do it as administrator, when the tool did not already
/// name it — a refusal that says "access denied" and nothing else leaves the
/// user with nothing to run. The window's face says the same thing in the
/// same words (`rgxy`'s `refusal`), because a sentence about the same
/// refusal is one sentence in two faces.
fn refusal(said: &str) -> String {
    const SERVICE: &str = "rgy-searchd";
    let command = format!("sc stop {SERVICE}");
    if said.contains(&command) || said.contains("as administrator") {
        return said.to_string();
    }
    if said.is_empty() {
        return format!("the stop was refused; as administrator, run: {command}");
    }
    format!("{said}; as administrator, run: {command}")
}

/// A key, while one of the interactive panels is open.
///
/// The panel holds the keyboard only for the keys that adjust it — the
/// arrows that move, `Enter` that runs the highlighted action, `Escape`
/// that closes — and every other key is the field's, handed over with the
/// panel already closed, so there is one place where a letter means what
/// a letter means. `None` says "no panel owns this key", so `handle_key`
/// goes on as usual. The function never clamps the result selection:
/// that is `handle_key`'s job at the end of every key.
///
/// The capture comes first: the panel is waiting for the key that will be
/// the action's, and the key it is waiting for is the field's own.
///
/// And before every panel, the dialog that creates a tab: it holds the
/// keyboard for every key, so a letter there is a letter in the dialog's
/// field and never a letter in the query underneath it (see
/// [`new_tab_key`]).
fn panel_key(app: &mut App, key: KeyEvent) -> Option<Action> {
    if let Some(picker) = app.theme_picker.as_mut() {
        let last = picker.names.len().saturating_sub(1);
        return match key.code {
            KeyCode::Esc => {
                app.cancel_theme_picker();
                Some(Action::None)
            }
            KeyCode::Up => {
                picker.selected = picker.selected.saturating_sub(1);
                app.preview_picker_selection();
                Some(Action::None)
            }
            KeyCode::Down => {
                picker.selected = (picker.selected + 1).min(last);
                app.preview_picker_selection();
                Some(Action::None)
            }
            KeyCode::PageUp => {
                picker.selected = picker.selected.saturating_sub(8);
                app.preview_picker_selection();
                Some(Action::None)
            }
            KeyCode::PageDown => {
                picker.selected = (picker.selected + 8).min(last);
                app.preview_picker_selection();
                Some(Action::None)
            }
            KeyCode::Home => {
                picker.selected = 0;
                app.preview_picker_selection();
                Some(Action::None)
            }
            KeyCode::End => {
                picker.selected = last;
                app.preview_picker_selection();
                Some(Action::None)
            }
            KeyCode::Enter => {
                app.commit_theme_picker();
                Some(Action::None)
            }
            _ => {
                app.cancel_theme_picker();
                None
            }
        };
    }
    if let Some(scroll) = app.help_scroll {
        return match key.code {
            KeyCode::Esc => None,
            KeyCode::F(1) => {
                app.help_scroll = None;
                Some(Action::None)
            }
            KeyCode::Up => {
                app.help_scroll = Some(scroll.saturating_sub(1));
                Some(Action::None)
            }
            KeyCode::Down => {
                app.help_scroll = Some(scroll.saturating_add(1));
                Some(Action::None)
            }
            KeyCode::PageUp => {
                app.help_scroll = Some(scroll.saturating_sub(8));
                Some(Action::None)
            }
            KeyCode::PageDown => {
                app.help_scroll = Some(scroll.saturating_add(8));
                Some(Action::None)
            }
            _ => {
                app.help_scroll = None;
                None
            }
        };
    }
    // The dialog that creates a tab holds the keyboard for **every** key:
    // it is the field's opposite, and a keystroke that fell through to the
    // query would ask a question while the user was naming a tab.
    if app.new_tab.is_some() {
        return new_tab_key(app, key);
    }
    if app.capturing.is_some() {
        return capture(app, key);
    }
    // The row being edited holds the keyboard: a letter is a letter there
    // and never a key of the field underneath.
    if app.editing.is_some() {
        return edit_key(app, key);
    }
    if let Some(selected) = app.settings_panel {
        if app.app.settings_filtering() {
            return match key.code {
                KeyCode::Esc | KeyCode::Char('f')
                    if key.code == KeyCode::Esc
                        || key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    app.app.set_settings_filtering(false);
                    app.settings_panel = Some(0);
                    Some(Action::None)
                }
                KeyCode::Up => {
                    app.settings_panel = Some(selected.saturating_sub(1));
                    Some(Action::None)
                }
                KeyCode::Down => {
                    let last = app.panel_setting_rows().len().saturating_sub(1);
                    app.settings_panel = Some((selected + 1).min(last));
                    Some(Action::None)
                }
                KeyCode::PageUp => {
                    app.settings_panel = Some(selected.saturating_sub(8));
                    Some(Action::None)
                }
                KeyCode::PageDown => {
                    let last = app.panel_setting_rows().len().saturating_sub(1);
                    app.settings_panel = Some((selected + 8).min(last));
                    Some(Action::None)
                }
                KeyCode::Left => {
                    app.adjust_setting(-1);
                    Some(Action::None)
                }
                KeyCode::Right | KeyCode::Enter => {
                    app.adjust_setting(1);
                    Some(Action::None)
                }
                KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => {
                    app.app.step_settings_category(-1);
                    app.settings_panel = Some(0);
                    Some(Action::None)
                }
                KeyCode::Tab => {
                    app.app.step_settings_category(1);
                    app.settings_panel = Some(0);
                    Some(Action::None)
                }
                KeyCode::Backspace => {
                    app.app.pop_settings_filter();
                    app.settings_panel = Some(0);
                    Some(Action::None)
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    app.app.push_settings_filter(c);
                    app.settings_panel = Some(0);
                    Some(Action::None)
                }
                _ => Some(Action::None),
            };
        }
        return match key.code {
            // `Esc` is handed back without closing: the field's own `Esc`
            // branch asks `has_notice()` and closes every panel before it
            // would quit the session.
            KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.confirm_delete = false;
                app.confirm_defaults = false;
                app.confirm_import = false;
                let text = Text::for_lang(app.lang);
                let line = match app.runner.open_settings_json() {
                    Ok(said) => said,
                    Err(reason) => reason,
                };
                app.notice = Some(Notice::outcome(text.settings_open_json, line));
                Some(Action::None)
            }
            KeyCode::Char('/') => {
                app.app.set_settings_filtering(true);
                app.settings_panel = Some(0);
                Some(Action::None)
            }
            KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.app.set_settings_filtering(true);
                app.settings_panel = Some(0);
                Some(Action::None)
            }
            KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => {
                app.confirm_delete = false;
                app.confirm_defaults = false;
                app.confirm_import = false;
                app.app.step_settings_category(-1);
                app.settings_panel = Some(0);
                Some(Action::None)
            }
            KeyCode::Tab => {
                app.confirm_delete = false;
                app.confirm_defaults = false;
                app.confirm_import = false;
                app.app.step_settings_category(1);
                app.settings_panel = Some(0);
                Some(Action::None)
            }
            KeyCode::Backspace => {
                app.confirm_delete = false;
                app.confirm_defaults = false;
                app.confirm_import = false;
                let rows = app.panel_setting_rows();
                if let Some(setting) = rows
                    .get(selected.min(rows.len().saturating_sub(1)))
                    .copied()
                {
                    app.reset_single_setting(setting);
                }
                Some(Action::None)
            }
            KeyCode::Esc => {
                if !app.app.settings_filter().is_empty()
                    || app.app.settings_category() != SettingsCategory::All
                {
                    app.app.clear_settings_filter();
                    app.app.set_settings_category(SettingsCategory::All);
                    app.settings_panel = Some(0);
                    Some(Action::None)
                } else {
                    None
                }
            }
            KeyCode::Up => {
                app.confirm_delete = false;
                app.confirm_defaults = false;
                app.confirm_import = false;
                app.settings_panel = Some(selected.saturating_sub(1));
                Some(Action::None)
            }
            KeyCode::Down => {
                app.confirm_delete = false;
                app.confirm_defaults = false;
                app.confirm_import = false;
                // The rows are the settings' own: the tab rows come and go
                // with the tabs, and the advanced row with the mode, so the
                // last row is asked for and not kept.
                let last = app.panel_setting_rows().len().saturating_sub(1);
                app.settings_panel = Some((selected + 1).min(last));
                Some(Action::None)
            }
            KeyCode::Left => {
                app.adjust_setting(-1);
                Some(Action::None)
            }
            KeyCode::Right | KeyCode::Enter => {
                app.adjust_setting(1);
                Some(Action::None)
            }
            // The long list's own paging: a PageDown that fell through
            // closed the panel and paged the hidden result list — the
            // natural key for a long panel destroyed it.
            KeyCode::PageUp => {
                app.settings_panel = Some(selected.saturating_sub(8));
                Some(Action::None)
            }
            KeyCode::PageDown => {
                let last = app.panel_setting_rows().len().saturating_sub(1);
                app.settings_panel = Some((selected + 8).min(last));
                Some(Action::None)
            }
            KeyCode::Home => {
                app.settings_panel = Some(0);
                Some(Action::None)
            }
            KeyCode::End => {
                let last = app.panel_setting_rows().len().saturating_sub(1);
                app.settings_panel = Some(last);
                Some(Action::None)
            }
            _ => {
                app.close_notice();
                None
            }
        };
    }
    if app.action_menu.is_some() {
        let last = app
            .action_menu
            .as_ref()
            .map(|menu| menu.actions.len().saturating_sub(1))
            .unwrap_or(0);
        return match key.code {
            // As above: the field's `Esc` branch closes the panel.
            KeyCode::Esc => None,
            KeyCode::Up => {
                if let Some(menu) = app.action_menu.as_mut() {
                    menu.selected = menu.selected.saturating_sub(1);
                }
                Some(Action::None)
            }
            KeyCode::Down => {
                if let Some(menu) = app.action_menu.as_mut() {
                    menu.selected = (menu.selected + 1).min(last);
                }
                Some(Action::None)
            }
            KeyCode::Enter => {
                // The menu is open and its list is never empty, but a
                // guard keeps the production path free of an `unwrap`.
                let path = app.action_menu.as_ref().map(|menu| menu.path.clone());
                let action = app
                    .action_menu
                    .as_ref()
                    .and_then(|menu| menu.actions.get(menu.selected).copied())
                    .unwrap_or(LauncherAction::Open);
                app.close_notice();
                app.menu_path = path;
                Some(Action::Run(action))
            }
            KeyCode::PageUp => {
                if let Some(menu) = app.action_menu.as_mut() {
                    menu.selected = menu.selected.saturating_sub(8);
                }
                Some(Action::None)
            }
            KeyCode::PageDown => {
                if let Some(menu) = app.action_menu.as_mut() {
                    menu.selected = (menu.selected + 8).min(last);
                }
                Some(Action::None)
            }
            KeyCode::Home => {
                if let Some(menu) = app.action_menu.as_mut() {
                    menu.selected = 0;
                }
                Some(Action::None)
            }
            KeyCode::End => {
                if let Some(menu) = app.action_menu.as_mut() {
                    menu.selected = last;
                }
                Some(Action::None)
            }
            _ => {
                app.close_notice();
                None
            }
        };
    }
    None
}

/// A key, while the dialog that creates a tab is open.
///
/// The dialog is the model's ([`rgy_launcher::newtab::NewTab`]): this says
/// which key is which and the model says what the key did, so a filter is
/// suggested the same way in the window and in the terminal. A key the
/// dialog does not answer does **not** reach the field — a dialog that let
/// a keystroke through would ask a question while the user was naming a
/// tab — so every arm answers `Some`.
fn new_tab_key(app: &mut App, key: KeyEvent) -> Option<Action> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Esc => {
            // Nothing is created: the user changed their mind about the tab,
            // not about the strip.
            app.new_tab = None;
            Some(Action::None)
        }
        KeyCode::Enter => {
            // A marked suggestion is the key's business; with nothing
            // marked, `Enter` is the tab.
            let taken = app.new_tab.as_mut().is_some_and(|dialog| dialog.accept());
            if taken {
                Some(Action::None)
            } else {
                Some(app.create_tab())
            }
        }
        KeyCode::Backspace if ctrl => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.delete_word();
            }
            Some(Action::None)
        }
        KeyCode::Backspace => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.backspace();
            }
            Some(Action::None)
        }
        KeyCode::Delete => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.delete_forward();
            }
            Some(Action::None)
        }
        KeyCode::Left => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.move_left();
            }
            Some(Action::None)
        }
        KeyCode::Right => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.move_right();
            }
            Some(Action::None)
        }
        KeyCode::Home => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.move_home();
            }
            Some(Action::None)
        }
        KeyCode::End => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.move_end();
            }
            Some(Action::None)
        }
        KeyCode::Char('w' | 'W') if (ctrl || alt) => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.delete_word();
            }
            Some(Action::None)
        }
        KeyCode::Char('a' | 'A') if ctrl && !alt => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.select_all();
            }
            Some(Action::None)
        }
        KeyCode::Char('u' | 'U') if ctrl && !alt => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.clear_field();
            }
            Some(Action::None)
        }
        KeyCode::Char('v' | 'V') if ctrl && !alt => {
            if let Some(pasted) = app.runner.paste_text()
                && let Some(dialog) = app.new_tab.as_mut()
            {
                dialog.paste(&pasted);
            }
            Some(Action::None)
        }
        KeyCode::Char('z' | 'Z') if ctrl && shift && !alt => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.redo();
            }
            Some(Action::None)
        }
        KeyCode::Char('z' | 'Z') if ctrl && !alt => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.undo();
            }
            Some(Action::None)
        }
        KeyCode::Char('y' | 'Y') if ctrl && !alt => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.redo();
            }
            Some(Action::None)
        }
        KeyCode::Tab => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.switch_field();
            }
            Some(Action::None)
        }
        KeyCode::Up => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.mark_previous();
            }
            Some(Action::None)
        }
        KeyCode::Down => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.mark_next();
            }
            Some(Action::None)
        }
        KeyCode::Char(c) if !ctrl && !alt => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.type_char(c);
            }
            Some(Action::None)
        }
        _ => Some(Action::None),
    }
}

/// A key, while the panel is editing one of a tab's rows.
///
/// The row is a field of its own: the first character typed **replaces** the
/// value the row opened with and the ones after it join, `Backspace` takes
/// the last character back, `Enter` writes what they made through the
/// settings and `Escape` leaves the row as it was. The editor holds the
/// keyboard — a letter is a letter here, and the arrows do not walk the list
/// underneath.
fn edit_key(app: &mut App, key: KeyEvent) -> Option<Action> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Esc => {
            // The value is left as it was: the user changed their mind about
            // the words, not about the panel.
            app.editing = None;
            Some(Action::None)
        }
        KeyCode::Enter => {
            app.commit_edit();
            Some(Action::None)
        }
        KeyCode::Backspace if ctrl => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.delete_word();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Backspace => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.backspace();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Delete => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.delete_forward();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Left => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.left();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Right => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.right();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Home => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.home();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::End => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.end();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Char('w' | 'W') if ctrl || alt => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.delete_word();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Char('a' | 'A') if ctrl && !alt => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.select_all();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Char('u' | 'U') if ctrl && !alt => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.clear();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Char('v' | 'V') if ctrl && !alt => {
            if let Some(pasted) = app.runner.paste_text()
                && let Some(edit) = app.editing.as_mut()
            {
                if edit.fresh {
                    edit.query.clear();
                }
                edit.query.insert_str(&pasted);
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Char('z' | 'Z') if ctrl && shift && !alt => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.redo();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Char('z' | 'Z') if ctrl && !alt => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.undo();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Char('y' | 'Y') if ctrl && !alt => {
            if let Some(edit) = app.editing.as_mut() {
                edit.query.redo();
                edit.fresh = false;
            }
            Some(Action::None)
        }
        KeyCode::Char(c) if !ctrl && !alt => {
            if let Some(edit) = app.editing.as_mut() {
                if edit.fresh {
                    edit.query.clear();
                    edit.fresh = false;
                }
                edit.query.insert(c);
            }
            Some(Action::None)
        }
        _ => Some(Action::None),
    }
}

/// The key the user pressed, while the panel waits for one.
///
/// The key is the user's: a shortcut the launcher knows is bound to the
/// action, and a key it does not know is refused with a sentence and the
/// panel keeps waiting — the user pressed the wrong key, not the wrong
/// action. `Escape` gives the capture up and leaves the panel as it was.
///
/// The spelling of the key is the terminal's own ([`shortcut_of`]): one
/// place knows how the terminal says `Ctrl+Backspace`, and the capture
/// does not say it a second way.
fn capture(app: &mut App, key: KeyEvent) -> Option<Action> {
    let binding = app.capturing?;
    if key.code == KeyCode::Esc {
        // The capture is given up and the panel is left as it was: the
        // user changed their mind about the key, not about the settings.
        app.capturing = None;
        return Some(Action::None);
    }
    let Some(shortcut) = shortcut_of(key.code, key.modifiers) else {
        let text = Text::for_lang(app.lang);
        app.notice = Some(Notice::outcome(
            text.settings,
            text.settings_key_not_known.to_string(),
        ));
        return Some(Action::None);
    };
    app.capturing = None;
    app.settings.bindings.bind(shortcut, binding);
    let text = Text::for_lang(app.lang);
    app.save_settings(text.notice_settings_saved);
    Some(Action::None)
}

/// The shortcut a key press is, in the launcher's own vocabulary.
///
/// The terminal spells a shortcut in its own way and the window in
/// another: the window names a virtual-key code and the terminal names
/// a character, and both name the same shortcut. `Ctrl+Backspace` is
/// the one that has two spellings of its own — the Windows console
/// says `Backspace` with a Control held, and a terminal sends one byte
/// for it, `0x08`, which the decoder says as the Control of the `h`.
///
/// The letter is read in either case: a terminal that holds Shift with
/// Control sends the upper-case letter, and a user who meant `Ctrl+W`
/// did not mean `Ctrl+Shift+W`.
///
/// `None` for every key that is not one of the launcher's own
/// shortcuts. The plain keys — Backspace, Delete, Home, End, the
/// arrows, Tab — are the platform's, and the launcher's own verbs are
/// the launcher's: neither of them is the user's to move.
fn shortcut_of(code: KeyCode, modifiers: KeyModifiers) -> Option<Shortcut> {
    if !modifiers.contains(KeyModifiers::CONTROL) {
        return None;
    }
    let alt = modifiers.contains(KeyModifiers::ALT);
    match code {
        KeyCode::Char('w' | 'W') => Some(Shortcut::CtrlW),
        // The terminal's spelling of the word deletion.
        KeyCode::Char('h' | 'H') => Some(Shortcut::CtrlBackspace),
        // And the console's spelling of the same key.
        KeyCode::Backspace => Some(Shortcut::CtrlBackspace),
        // The close of the active tab is the Control **and** the Alt of the
        // Delete; the Control alone stays the word after the caret.
        KeyCode::Delete if alt => Some(Shortcut::CtrlAltDelete),
        KeyCode::Delete => Some(Shortcut::CtrlDelete),
        KeyCode::Char('u' | 'U') => Some(Shortcut::CtrlU),
        KeyCode::Char('a' | 'A') => Some(Shortcut::CtrlA),
        KeyCode::Char('e' | 'E') => Some(Shortcut::CtrlE),
        // The star. The window's table names `Ctrl+D` and this one did not,
        // so the same physical key did nothing here: the vocabulary's
        // shortcut answered on one face and not the other. Both encodings
        // arrive as the letter with the Control held — a terminal sends
        // `0x04`, which the decoder says as the Control of the `d`, and the
        // Windows console says the letter with the modifier — so the one
        // arm is the whole gap.
        KeyCode::Char('d' | 'D') => Some(Shortcut::CtrlD),
        // The dialog that creates a tab.
        KeyCode::Char('n' | 'N') => Some(Shortcut::CtrlN),
        // The words moved to the Alt of the arrows, now that the Control
        // alone walks the strip of tabs.
        KeyCode::Left if alt && !modifiers.contains(KeyModifiers::SHIFT) => {
            Some(Shortcut::CtrlAltLeft)
        }
        KeyCode::Left if !modifiers.contains(KeyModifiers::SHIFT) => Some(Shortcut::CtrlLeft),
        KeyCode::Right if alt && !modifiers.contains(KeyModifiers::SHIFT) => {
            Some(Shortcut::CtrlAltRight)
        }
        KeyCode::Right if !modifiers.contains(KeyModifiers::SHIFT) => Some(Shortcut::CtrlRight),
        KeyCode::Up => Some(Shortcut::CtrlUp),
        KeyCode::Down => Some(Shortcut::CtrlDown),
        // The strip of tabs. A terminal sends `CSI 5;5~` and `CSI 6;5~` for
        // these, which the decoder says as the page keys with Control held.
        KeyCode::PageUp => Some(Shortcut::CtrlPageUp),
        KeyCode::PageDown => Some(Shortcut::CtrlPageDown),
        // And the browser's own way of walking its tabs. The plain Tab is
        // not this shortcut: it finishes a word the launcher knows.
        KeyCode::Tab => Some(Shortcut::CtrlTab),
        _ => None,
    }
}

/// Do what the user bound this shortcut to.
///
/// The bindings are the user's: the file says which shortcut does what,
/// and the terminal does what the file says, the way the window does —
/// the same shortcut has to mean the same thing in both faces of the
/// launcher, or the same key means two things in the same product.
///
/// A shortcut with nothing bound to it does nothing: the key is the
/// user's, and a key that does nothing and says nothing is a key the
/// user presses again.
fn bound(app: &mut App, shortcut: Shortcut) -> Action {
    match app.settings.bindings.action_of(shortcut) {
        Some(Binding::DeleteWord) => edited(app.delete_word()),
        Some(Binding::DeleteWordForward) => edited(app.delete_word_forward()),
        Some(Binding::Clear) => edited(app.clear()),
        Some(Binding::SelectAll) => {
            app.select_all();
            Action::Moved
        }
        Some(Binding::CaretStart) => {
            app.clear_selection();
            app.caret = 0;
            Action::Moved
        }
        Some(Binding::CaretEnd) => {
            // The caret to the end of the field, the Emacs spelling of
            // End.
            app.clear_selection();
            app.caret = app.input_len();
            Action::Moved
        }
        Some(Binding::WordLeft) => {
            app.word_left();
            Action::Moved
        }
        Some(Binding::WordRight) => {
            app.word_right();
            Action::Moved
        }
        Some(Binding::HistoryOlder) => {
            // The walk through the queries used before is the launcher's,
            // and the terminal walks it the way the window does: the field
            // is filled with the query before this one and the question is
            // asked again. A walk with nothing older changes nothing and
            // asks nothing.
            edited(app.recall_older())
        }
        Some(Binding::HistoryNewer) => {
            // And the other way: the query after this one, and past the
            // newest the field is what the user was typing when the walk
            // began.
            edited(app.recall_newer())
        }
        Some(Binding::NextTab) => {
            if !app.strip_visible() && shortcut == Shortcut::CtrlRight {
                app.word_right();
                return Action::Moved;
            }
            // A tab is a **different question**: the field keeps what the
            // user typed and the preset joins it, so the answer on screen is
            // the answer to another question and the search is asked again.
            // The tab that is entered shows the rows it was left with until
            // that answer arrives.
            app.next_tab();
            Action::Edited
        }
        Some(Binding::PrevTab) => {
            if !app.strip_visible() && shortcut == Shortcut::CtrlLeft {
                app.word_left();
                return Action::Moved;
            }
            app.prev_tab();
            Action::Edited
        }
        Some(Binding::NewTab) => {
            // The dialog that creates a tab. It is the strip's own key: the
            // window's `+` lives in the strip, so a terminal that draws no
            // strip has no `+` and the key does nothing.
            app.open_new_tab();
            Action::None
        }
        Some(Binding::CloseTab) => {
            // The active tab goes, and the question is asked again with the
            // tab that takes its place. The last tab is never closed, and
            // then nothing is closed and nothing is asked.
            app.close_tab()
        }
        Some(Binding::Star) => {
            if !app.batch_star_marked() {
                app.toggle_star();
            }
            Action::None
        }
        // Nothing bound to it: nothing happens, and nothing is asked.
        None => Action::None,
    }
}

/// The action of an edit that changed the field, and of one that did
/// not.
///
/// Nothing to delete costs no round-trip: the daemon is not asked a
/// question nobody asked.
fn edited(changed: bool) -> Action {
    if changed {
        Action::Edited
    } else {
        Action::None
    }
}

/// Apply one key press, re-scanning only when the query text actually changed.
fn handle_key(app: &mut App, key: KeyEvent) -> Action {
    // The notice that was there before the key: a key that says something
    // of its own stays, and an edit takes the old one away (see the tail).
    let said_before = app.notice.clone();
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    // The palette follows the field **before** the key is read: the list
    // is the field's own state, and the keys below decide against what is
    // on the screen. A key that edits the field syncs it again at the
    // tail, so the two calls are the two moments its state can change.
    app.sync_palette();
    // The box that asks whether to leave comes before everything: it was
    // opened by a key pressed by habit, so it takes the keyboard and no
    // key reaches the field while it is up.
    //
    // `Enter` takes the lit answer; `Esc` is the answer that stays, so the
    // key that opened the box is also a way out of it; `←`/`→` move the
    // light; `y` and `n` take their answers by name; and **every other
    // key is swallowed**, `Ctrl+C` included — the key that opened the box
    // must not end the session through it.
    if let Some(dialog) = app.exit {
        let (next, action) = match key.code {
            // `Enter` takes the lit answer, and the letters and `Esc` take
            // theirs by name: each closes the box, so the three answers
            // that decide leave nothing behind.
            KeyCode::Enter => (dialog, app.take_exit()),
            KeyCode::Esc => (
                dialog.with(ExitAnswer::Stay),
                app.take_exit_with(ExitAnswer::Stay),
            ),
            KeyCode::Char(c) if !ctrl && !alt && matches!(c, 'y' | 'Y') => (
                dialog.with(ExitAnswer::Leave),
                app.take_exit_with(ExitAnswer::Leave),
            ),
            KeyCode::Char(c) if !ctrl && !alt && matches!(c, 'n' | 'N') => (
                dialog.with(ExitAnswer::Stay),
                app.take_exit_with(ExitAnswer::Stay),
            ),
            // The arrows only move the light: the box stays up until one
            // of the answers above is taken.
            KeyCode::Left => (dialog.with(ExitAnswer::Leave), Action::None),
            KeyCode::Right => (dialog.with(ExitAnswer::Stay), Action::None),
            _ => (dialog, Action::None),
        };
        // The box is written back only while it is still open: an answer
        // that leaves or stays has closed it.
        if app.exit.is_some() {
            app.exit = Some(next);
        }
        return action;
    }
    // The palette takes the keys it is about — the step of the highlight,
    // the completion, the run — and leaves the rest to the field: typing
    // a letter narrows the list through the field's own text. `Esc` is
    // the field's, so it closes the list without a second rule.
    if app.commands.is_some() && !key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Up => return app.palette_step(false),
            KeyCode::Down => return app.palette_step(true),
            KeyCode::Tab => {
                return if app.palette_complete() {
                    Action::Edited
                } else {
                    Action::None
                };
            }
            KeyCode::Enter => {
                app.palette_take();
                app.clamp_selection();
                return Action::None;
            }
            _ => {}
        }
    }
    // A panel takes the keys that adjust it. `Esc` is the one it hands
    // back: `panel_key` answers `None` without closing, so the field's own
    // `Esc` branch below can ask `has_notice()` and close every panel
    // before it would leave the session.
    if let Some(action) = panel_key(app, key) {
        return action;
    }
    // The user's own shortcut, when this key is one. What it does is in
    // the file, and the file is asked once per key.
    let shortcut = shortcut_of(key.code, key.modifiers);

    let action = match key.code {
        KeyCode::Esc => {
            // The panel goes first: the same order the window uses. Then
            // the palette, which the field's own text closes. Then optional
            // two-stage `esc.clear` clears the query. And with neither up,
            // `Esc` asks instead of leaving.
            if app.has_notice() {
                app.close_notice();
                Action::None
            } else if app.commands.is_some() {
                // The list closes and the field is left as it was — the
                // `Esc` is about the list, not about the text, so the
                // text keeps its `/` and the next keystroke is the
                // field's. The tail's sync would reopen the list from
                // that text; this is the one key it must not, so the key
                // says so and the tail leaves it alone.
                app.commands = None;
                return Action::None;
            } else if !app.marked.is_empty() {
                app.marked.clear();
                Action::None
            } else if app.settings.esc_clear && !app.input.is_empty() {
                app.escaped = None;
                app.clear();
                Action::Edited
            } else if app.escape_is_double() {
                app.open_exit(true);
                Action::None
            } else {
                app.escaped = Some(Instant::now());
                Action::None
            }
        }
        // The launcher's keys do the launcher's actions in the terminal
        // too: `Control+P` previews the file and `Control+K` opens the
        // actions. `Control+C` is the one that is not: in a terminal it
        // is how a user asks to leave, so it asks here — the box that
        // says whether to leave, and never a session ended by a key
        // pressed by habit.
        KeyCode::Char('c' | 'C') if ctrl && shift && !alt => {
            // If text in the query field is selected, copy that selection;
            // otherwise copy the selected result's containing folder.
            if let Some(text) = app.selected() {
                let line = match app.runner.copy_path(&text) {
                    Ok(said) => said.to_string(),
                    Err(reason) => reason,
                };
                let title = Text::for_lang(app.lang).text_copied.to_string();
                app.notice = Some(Notice::outcome(&title, line));
                app.clear_selection();
                Action::None
            } else {
                Action::Run(LauncherAction::CopyFolder)
            }
        }
        KeyCode::Char('c' | 'C') if ctrl && alt && !shift => Action::Run(LauncherAction::CopyName),
        KeyCode::Char('t' | 'T') if ctrl && shift && !alt => Action::Run(LauncherAction::ReopenTab),
        KeyCode::Char('t' | 'T') if ctrl && alt && !shift => {
            Action::Run(LauncherAction::OpenTerminal)
        }
        KeyCode::Char(d @ '1'..='9') if ctrl && !alt && !shift => {
            let target = (d as u8 - b'1') as usize;
            if target < app.tabs.len() {
                app.select_tab(target);
                Action::Edited
            } else {
                Action::None
            }
        }
        KeyCode::PageUp if ctrl && shift && !alt => app.move_active_tab(-1),
        KeyCode::PageDown if ctrl && shift && !alt => app.move_active_tab(1),
        KeyCode::Char(',') if ctrl && !alt => Action::Run(LauncherAction::Settings),
        KeyCode::F(1) if !ctrl && !alt => {
            if app.help_scroll.is_some() {
                app.help_scroll = None;
            } else {
                app.close_notice();
                app.help_scroll = Some(0);
            }
            Action::None
        }
        KeyCode::Char(d @ '1'..='9') if alt && !ctrl => {
            let slot = (d as u8 - b'1') as usize;
            let idx = app.top + slot;
            if idx < app.results.len() {
                app.selected = idx;
                app.clamp_selection();
                if app.runner.available() {
                    Action::Run(LauncherAction::Open)
                } else {
                    Action::Choose
                }
            } else {
                Action::None
            }
        }
        KeyCode::Char('x' | 'X') if ctrl && !alt => {
            let Some(text) = app.cut_selected() else {
                return Action::None;
            };
            let line = match app.runner.copy_path(&text) {
                Ok(said) => said.to_string(),
                Err(reason) => reason,
            };
            let title = Text::for_lang(app.lang).text_copied.to_string();
            app.notice = Some(Notice::outcome(&title, line));
            Action::Edited
        }
        KeyCode::Char('z' | 'Z') if ctrl && shift && !alt => {
            if app.redo() {
                Action::Edited
            } else {
                Action::None
            }
        }
        KeyCode::Char('z' | 'Z') if ctrl && !alt => {
            if app.undo() {
                Action::Edited
            } else {
                Action::None
            }
        }
        KeyCode::Char('y' | 'Y') if ctrl && !alt => {
            if app.redo() {
                Action::Edited
            } else {
                Action::None
            }
        }
        KeyCode::Char(' ') if ctrl && !alt => {
            if let Some(path) = app.selected_path() {
                if let Some(pos) = app.marked.iter().position(|p| p == &path) {
                    app.marked.remove(pos);
                } else {
                    app.marked.push(path);
                    if app.selected + 1 < app.results.len() {
                        app.selected += 1;
                        app.clamp_selection();
                        app.refresh_live_preview();
                        app.sync_split_preview();
                    }
                }
            }
            Action::Moved
        }
        KeyCode::Char('m' | 'M') if alt && !ctrl => Action::Run(LauncherAction::ToggleMode),
        KeyCode::Char('p' | 'P') if alt && !ctrl => Action::Run(LauncherAction::ToggleSplit),
        KeyCode::Char('e' | 'E')
            if ctrl
                && !alt
                && !shift
                && shortcut
                    .and_then(|s| app.settings.bindings.action_of(s))
                    .is_none() =>
        {
            Action::Run(LauncherAction::OpenEditor)
        }
        KeyCode::Char('c' | 'C') if ctrl => {
            if !app.marked.is_empty() {
                app.copy_marked_paths();
            } else {
                app.open_exit(false);
            }
            Action::None
        }
        KeyCode::Char('p' | 'P') if ctrl => {
            if app.has_preview_open() {
                app.close_notice();
                Action::None
            } else {
                Action::Run(LauncherAction::Preview)
            }
        }
        KeyCode::Char('k' | 'K') if ctrl => Action::Run(LauncherAction::Menu),
        // With a machine behind it the terminal opens a file for real;
        // `Ctrl+O` does that without ending the session, so `Enter` can
        // keep the picker's contract of printing the chosen path.
        KeyCode::Char('o' | 'O') if ctrl => Action::Run(LauncherAction::Open),
        // The settings are an editable panel when the machine carries the
        // store; without one the key still opens the honest notice.
        KeyCode::Char('s' | 'S') if ctrl => Action::Run(LauncherAction::Settings),
        // Paste from the machine's clipboard when it can read one. The
        // terminal's own bracketed paste still delivers its text as
        // characters through the field, and `Ctrl+C` stays the way out.
        KeyCode::Char('v' | 'V') if ctrl => {
            if let Some(pasted) = app.runner.paste_text() {
                app.insert_str(&pasted);
                Action::Edited
            } else {
                let text = Text::for_lang(app.lang);
                app.notice = Some(Notice::outcome(
                    text.notice_paste_title,
                    text.notice_paste_empty.to_string(),
                ));
                Action::None
            }
        }
        KeyCode::Enter => {
            let is_newline = match app.settings.newline_key {
                NewlineKey::ShiftEnter => shift && !ctrl && !alt,
                NewlineKey::CtrlEnter => ctrl && !shift && !alt,
                NewlineKey::AltEnter => alt && !ctrl && !shift,
                NewlineKey::Enter => !ctrl && !shift && !alt,
            };
            if is_newline {
                app.insert_newline();
                return Action::Edited;
            }
            // The folder's key, when the newline is another's — the same
            // rule the window follows: Shift+Enter opens the folder where
            // the terminal reports Shift on Enter, and `>folder` is the
            // path everywhere. A Shift+Enter that does nothing is the
            // manual's promise broken.
            if shift && !ctrl && !alt && app.settings.newline_key != NewlineKey::ShiftEnter {
                return Action::Run(LauncherAction::OpenFolder);
            }
            let is_submit = (!ctrl
                && !shift
                && !alt
                && app.settings.newline_key != NewlineKey::Enter)
                || (ctrl && !shift && !alt && app.settings.newline_key != NewlineKey::CtrlEnter);
            if !is_submit {
                return Action::None;
            }
            if let Some(calc) = &app.calc_result {
                let raw = calc.copy_value.clone();
                let line = match app.runner.copy_path(&raw) {
                    Ok(word) => fill(word, &[&raw]),
                    Err(reason) => fill(
                        Text::for_lang(app.lang).notice_copy_failed,
                        &[&raw, &reason],
                    ),
                };
                app.notice = Some(Notice::outcome("=", line));
                Action::None
            } else if app.is_command() {
                match app.command() {
                    Some(action) => Action::Run(action),
                    None => Action::Unknown,
                }
            } else {
                Action::Choose
            }
        }

        // The user's own shortcuts. What each one does is in the file
        // — the bindings the user wrote — and the terminal does what the
        // file says, so the window and the terminal do the same thing
        // for the same key.
        //
        // The key is asked first and the answer comes second: a
        // shortcut the user gave to nothing does nothing at all, and
        // the key is theirs — a key that does nothing and says nothing
        // is a key the user presses again.
        //
        // The order is the whole rule: the plain arms below would
        // otherwise take the Control ones, and a `Ctrl+Backspace` that
        // deletes a single character is a key that does not do what it
        // says.
        _ if shortcut.is_some() => bound(app, shortcut.expect("the arm matched")),

        // The plain keys are the platform's own and do not move:
        // Backspace and Delete take one character, Home and End put
        // the caret at the ends of the field, and the arrows step by
        // one character. The word deletions and the word movements are
        // the bound shortcuts above.
        KeyCode::Backspace => {
            if !ctrl
                && !alt
                && app.anchor.is_none()
                && app.caret == app.input_len()
                && app.input.ends_with(['/', '\\'])
                && app.commands.is_none()
                && let Some(parent) = rgy_launcher::query::pop_directory_query(&app.input)
            {
                app.snapshot_field();
                if parent == "/" || parent == "\\" {
                    app.suppress_root_palette = true;
                }
                app.input = parent;
                app.caret = app.input_len();
                Action::Edited
            } else if !app.delete_before_caret() {
                return Action::None;
            } else {
                Action::Edited
            }
        }
        KeyCode::Delete => {
            if !app.delete_at_caret() {
                return Action::None;
            }
            Action::Edited
        }
        KeyCode::Left => {
            // Ctrl+Shift+Left selects to the start of the previous word;
            // Shift extends by one character; a plain arrow drops it.
            if ctrl && shift {
                app.extend_word_left();
            } else if shift {
                app.extend_left();
            } else {
                app.caret = app.caret.saturating_sub(1);
                app.clear_selection();
            }
            Action::Moved
        }
        KeyCode::Right => {
            if ctrl && shift {
                app.extend_word_right();
            } else if shift {
                app.extend_right();
            } else {
                app.caret = (app.caret + 1).min(app.input_len());
                app.clear_selection();
            }
            Action::Moved
        }
        KeyCode::Home => {
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                // Ctrl+Home reaches the first row of the list (I11).
                app.selected = 0;
                app.clamp_selection();
                app.refresh_live_preview();
                app.sync_split_preview();
            } else if key.modifiers.contains(KeyModifiers::SHIFT) {
                app.extend_home();
            } else {
                app.caret = 0;
                app.clear_selection();
            }
            Action::Moved
        }
        KeyCode::End => {
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                // Ctrl+End reaches the last row of the list (I11).
                app.selected = app.results.len().saturating_sub(1);
                app.clamp_selection();
                app.refresh_live_preview();
                app.sync_split_preview();
            } else if key.modifiers.contains(KeyModifiers::SHIFT) {
                app.extend_end();
            } else {
                app.caret = app.input_len();
                app.clear_selection();
            }
            Action::Moved
        }
        // `Alt+W` is not in the bindings' vocabulary — the vocabulary is
        // the launcher's own set of shortcuts — so it stays the word
        // deletion it has always been. The user's `Ctrl+W` follows the
        // file.
        KeyCode::Char('w') if alt && !ctrl => {
            if !app.delete_word() {
                return Action::None;
            }
            Action::Edited
        }
        KeyCode::Up if shift && !ctrl && !alt => {
            if let Some(path) = app.selected_path()
                && !app.marked.contains(&path)
            {
                app.marked.push(path);
            }
            app.selected = app.selected.saturating_sub(1);
            app.clamp_selection();
            app.refresh_live_preview();
            app.sync_split_preview();
            Action::Moved
        }
        KeyCode::Down if shift && !ctrl && !alt => {
            if let Some(path) = app.selected_path()
                && !app.marked.contains(&path)
            {
                app.marked.push(path);
            }
            app.selected += 1;
            app.clamp_selection();
            app.refresh_live_preview();
            app.sync_split_preview();
            Action::Moved
        }
        KeyCode::Up => {
            app.selected = app.selected.saturating_sub(1);
            app.clamp_selection();
            app.refresh_live_preview();
            app.sync_split_preview();
            Action::Moved
        }
        KeyCode::Down => {
            app.selected += 1;
            app.clamp_selection();
            app.refresh_live_preview();
            app.sync_split_preview();
            Action::Moved
        }
        KeyCode::PageUp => {
            let step = -(app.page.max(1) as i32);
            if app.scroll_preview(step) {
                Action::None
            } else {
                app.selected = app.selected.saturating_sub(app.page);
                app.clamp_selection();
                app.refresh_live_preview();
                app.sync_split_preview();
                Action::Moved
            }
        }
        KeyCode::PageDown => {
            let step = app.page.max(1) as i32;
            if app.scroll_preview(step) {
                Action::None
            } else {
                app.selected += app.page;
                app.clamp_selection();
                app.refresh_live_preview();
                app.sync_split_preview();
                Action::Moved
            }
        }

        // Tab finishes a word the launcher knows — a command word on a
        // `>`-line, a filter word in a search — and is bound to nothing
        // else: with nothing to finish it changes nothing and asks nothing.
        KeyCode::Tab if !ctrl && !alt => {
            if !rgy_launcher::query::is_path_browse_query(&app.input) && app.complete_word() {
                Action::Edited
            } else if let Some(path) = app.selected_path()
                && (path.ends_with(['/', '\\']) || std::path::Path::new(&path).is_dir())
            {
                app.snapshot_field();
                app.input = rgy_launcher::query::enter_directory_query(&path);
                app.caret = app.input_len();
                app.anchor = None;
                Action::Edited
            } else {
                Action::None
            }
        }

        KeyCode::Char(c) if !ctrl && !alt => {
            app.insert(c);
            Action::Edited
        }
        _ => Action::None,
    };

    // No search here: this applies one key and says what it did. Whether to
    // re-run the search is the caller's to decide, because a burst of keys
    // wants exactly one search at the end of it (see [`run`]).
    app.clamp_selection();

    // An edit takes the notice away: the user is doing something else now,
    // and a panel that stays over the results is a panel about something
    // that is no longer true. It goes here and not after the burst, so that
    // a command typed and confirmed in one go keeps what it has to say.
    //
    // A notice the edit itself has just written is not stale: a tab made or
    // closed says so, and that sentence is the only place it is said. So
    // the notice that was there before the key is the one that goes, and
    // one the key wrote stays.
    if action == Action::Edited && app.notice == said_before {
        app.close_notice();
    }

    // And the palette follows the field the key left: a `/` typed at the
    // start opens it, a letter narrows it, and the field emptied or the
    // prefix taken away closes it.
    app.sync_palette();

    action
}

/// Whether the drain goes on after this event.
///
/// The drain reads the keys already queued behind the one it has, so that
/// a burst of typing costs one search and not one per letter. Windows
/// hands over a release for every press, and a drain that stopped at the
/// first release would stop at the first key — a drain that never fires,
/// and a burst of typing that is a burst of whole-index searches, each
/// one paid for in full and then thrown away.
///
/// A release carries no news for the query, so the drain goes on; a
/// resize does, because what is on screen no longer matches the terminal.
/// A mouse event carries no news for the query either — a notch moves the
/// selection and a press on a star mark marks a row, and neither is a
/// question for the daemon — so the drain goes on for those too.
fn drain_goes_on(event: &term::Event) -> bool {
    matches!(event, term::Event::Key(_) | term::Event::Mouse(_))
}

/// The outcome the runner records for an event that ended the drain.
///
/// A resize is a repaint: the frame on screen no longer matches the terminal,
/// so the outer loop draws it again at the new size. It is not a key, so it
/// does not choose a path and does not quit. Kept pure so a simulated size
/// change — no key and no terminal — can be held to it.
fn outcome_of(event: &term::Event) -> Outcome {
    match event {
        term::Event::Resize(..) => Outcome::Repaint,
        term::Event::Key(_) | term::Event::Mouse(_) => Outcome::None,
    }
}

/// Run the interactive search. Enter prints the selected path to stdout after
/// the screen is restored, so the result can be piped onward.
pub fn run(live: Live, root: String, indexed: usize) -> Result<(), String> {
    run_app(App::new(live, root, indexed))
}

/// Run the interactive search, in the language the launcher speaks.
///
/// The language is the caller's: the terminal is the launcher's other
/// face, and a launcher that speaks two languages at once is a launcher
/// the user has to read twice.
pub fn run_with_lang(live: Live, root: String, indexed: usize, lang: Lang) -> Result<(), String> {
    let mut app = App::new(live, root, indexed);
    app.lang = lang;
    app.system_lang = lang;
    run_app(app)
}

/// Run the interactive search over a source.
///
/// The source is the daemon, or anything else that answers a query: the
/// same terminal UI over either, and the caller is the one that chooses.
/// This is the launcher's fallback — the same interface, in a terminal,
/// on a machine with no desktop.
pub fn run_with_source(source: Box<dyn rgy_launcher::Source>, root: String) -> Result<(), String> {
    run_app(App::with_source(source, root))
}

/// Run the interactive search over a source, in the language the launcher
/// speaks.
pub fn run_with_source_and_lang(
    source: Box<dyn rgy_launcher::Source>,
    root: String,
    lang: Lang,
) -> Result<(), String> {
    let mut app = App::with_source(source, root);
    app.lang = lang;
    app.system_lang = lang;
    run_app(app)
}

/// Run the interactive search over a source, in the language the launcher
/// speaks and the colours the caller named.
///
/// The theme is the caller's the way the language is: the terminal is one
/// face of the launcher and the theme is an answer every face gives, so
/// the palette a user chose follows the search from the window to the
/// terminal. The roles the terminal has no use for (`selected`, `border`)
/// are the theme's business and not this face's — reverse video stands in
/// for the selected band, and the terminal draws no border.
pub fn run_with_source_lang_and_theme(
    source: Box<dyn rgy_launcher::Source>,
    root: String,
    lang: Lang,
    theme: Theme,
) -> Result<(), String> {
    let mut app = App::with_source(source, root);
    app.lang = lang;
    app.system_lang = lang;
    app.palette = Palette::of(theme);
    run_app(app)
}

/// Run the interactive search with a machine behind its actions.
///
/// The runner is what makes the terminal really open files, folders and
/// the clipboard, paste from it and carry the settings store — the same
/// platform actions the window uses. The five entry points above take no
/// runner and stay without one, so a caller that has no machine keeps
/// the old, honest notices.
///
/// The history is read here, before the alternate screen is up: the file
/// is the machine's, and a word about a file that could not be read
/// belongs on the terminal the user is looking at and not on the frame.
pub fn run_with_source_lang_theme_and_runner(
    source: Box<dyn rgy_launcher::Source>,
    root: String,
    lang: Lang,
    theme: Theme,
    runner: Box<dyn Runner>,
) -> Result<(), String> {
    let mut app = App::with_source(source, root);
    app.system_lang = lang;
    app.palette = Palette::of(theme);
    app.runner = runner;
    app.settings = app.runner.settings();
    app.held = app.runner.overrides();
    app.lang = app.settings.effective_lang(app.system_lang);
    app.split_preview = app.settings.preview_layout == PreviewLayout::Split;
    if Theme::is_auto(&app.settings.tui.template) {
        app.apply_tui_palette();
    }
    app.take_tabs();
    let saved_active = app.settings.tabs.active();
    if saved_active != app.tabs.active() {
        app.select_tab(saved_active);
    }
    // The stars are the machine's file, read here for the same reason the
    // settings are: the first question has to be asked with them, because
    // the answer is folded with the set — a starred result comes first, and
    // a source that reads a starred file is handed the paths before it
    // answers.
    app.stars = app.runner.stars();
    // The machine's tabs are the file's, and they are not the tabs the first
    // question was asked with: a tab's memory is keyed by the tab's own id,
    // so the rows of the default tab are not the rows of the file's. The
    // question is asked again with the tabs the file holds, so the first
    // frame answers the question this session will be asking.
    app.search();
    app.queries = app.runner.queries();
    run_app(app)
}

/// The runner, over an app that is already built.
fn run_app(mut app: App) -> Result<(), String> {
    // The console decides how the UTF-8 bytes are decoded, so it is put
    // into UTF-8 before the first frame is painted: a
    // name with an accent has to reach the screen as itself.
    rgy_engine::console::init();

    // Which view of an adapter-claimed file a search reads. rgy answers to
    // RGY_ADAPTER_VIEW and falls back to rgx's RGX_ADAPTER_VIEW, so a shell
    // configured for rgx is configured for rgy too.
    rgy_engine::adapter_view::apply();

    let mut out = rgy_engine::console::stdout();
    let mut guard = Some(TerminalGuard::enter(&mut out, app.palette.bg)?);

    let mut chosen = None;
    // The size the frame was drawn at: a terminal that changed size while
    // the loop waited is a frame that has to be drawn again. It is set at
    // the top of every pass, before the drain below can read it.
    let mut drawn;

    loop {
        if let Some(path) = app.pending_editor.take() {
            drop(guard.take());
            let text = Text::for_lang(app.lang);
            let line = match app.runner.open_editor_foreground(&path) {
                Ok(()) => {
                    app.remember_query();
                    fill(text.notice_opened, &[&path])
                }
                Err(reason) => text.editor_failed.replace("{e}", &reason),
            };
            guard = Some(TerminalGuard::enter(&mut out, app.palette.bg)?);
            app.painted.clear();
            app.notice = Some(Notice::outcome(text.open_editor, line));
        }
        let size = term::size().map_err(|e| format!("cannot read the terminal size: {e}"))?;
        app.draw(&mut out, size)
            .map_err(|e| format!("cannot draw: {e}"))?;
        drawn = size;

        // Read one key, then every key already queued behind it, and search
        // once for the lot. Without this a burst of typing is a burst of
        // whole-index searches -- one per letter -- even though only the state
        // after the last key is ever drawn. The terminal hands over keys far
        // faster than a large index can be searched, so the queue is where
        // that work piles up and then gets thrown away.
        let mut edited = false;
        let mut outcome = Outcome::None;
        let mut block = true;
        loop {
            // The first wait is bounded: the machine's news — a preview that
            // finished — is worth a frame even when nobody types, and a
            // resize while idle is worth a repaint. The drain after a key is
            // not bounded: a burst of typing is one search, not one search
            // per key.
            let ready = if block {
                term::poll(term::TICK)
            } else {
                term::poll(std::time::Duration::ZERO)
            }
            .map_err(|e| format!("cannot poll the keyboard: {e}"))?;
            if !ready {
                if block {
                    // Nothing came in the tick: the size may have changed
                    // and the machine may have news.
                    let now =
                        term::size().map_err(|e| format!("cannot read the terminal size: {e}"))?;
                    if let Some(event) = term::resize_event(drawn, now) {
                        outcome = outcome_of(&event);
                        break;
                    }
                    if app.take_news() {
                        // The frame is drawn again with the news on it.
                        break;
                    }
                    continue;
                }
                // The drain is over: the frame is drawn again with what the
                // keys said.
                break;
            }
            block = false;
            let event = term::read().map_err(|e| format!("cannot read the keyboard: {e}"))?;
            // A key coming up is not a reason to stop the drain: the
            // console hands over a release for every press, and a drain
            // that stops at the first release stops at the first key --
            // a burst of typing would then be a burst of whole-index
            // searches, one per letter, each one paid for in full and
            // then thrown away.
            if !drain_goes_on(&event) {
                // A resize (the only non-key event) is a reason to repaint,
                // not to break the session or choose a path: record the
                // outcome and let the outer loop draw the frame again at the
                // new size.
                outcome = outcome_of(&event);
                break;
            }
            match event {
                // Windows can report releases as well as presses; ignore
                // anything that is not a key going down.
                term::Event::Key(key) if key.kind == KeyEventKind::Press => {
                    match handle_key(&mut app, key) {
                        Action::Quit => {
                            outcome = Outcome::Quit;
                            break;
                        }
                        Action::Run(action) => {
                            // Without a runner, `Open` ends the session
                            // and prints the path; with one it opens the
                            // file and stays. `Action::Choose` is the
                            // picker's answer, and is handled below.
                            if app.run_action(action) {
                                outcome = Outcome::Chosen;
                                break;
                            }
                        }
                        Action::Choose => {
                            // The answer was used: the path is printed and
                            // the session ends, and the query that produced
                            // it is remembered.
                            app.remember_query();
                            outcome = Outcome::Chosen;
                            break;
                        }
                        Action::Unknown => app.say_unknown(),
                        Action::Edited => edited = true,
                        Action::None | Action::Moved => {}
                    }
                }
                // A key coming up carries no news for the query: the
                // console sends one for every press, and the drain goes
                // on.
                term::Event::Key(_) => {}
                // The mouse: wheel, star toggle, tab click, row click/double-click,
                // and right-click context menu.
                term::Event::Mouse(mouse) => {
                    if let Some(action) = app.handle_mouse(mouse) {
                        match action {
                            Action::Edited => edited = true,
                            Action::Choose => {
                                app.remember_query();
                                outcome = Outcome::Chosen;
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                // A resize was already handled above (`drain_goes_on` ends
                // the drain and records a repaint); this arm only keeps the
                // match exhaustive over `Event`.
                term::Event::Resize(..) => break,
            }
        }
        if edited {
            app.search();
        }
        app.clamp_selection();

        match outcome {
            Outcome::Quit => break,
            Outcome::Chosen => {
                chosen = app.selected_path();
                break;
            }
            // `None` and `Repaint` both send the outer loop back to its
            // `size()` and `draw()` at the top; a resize repaints with no
            // key and with no path chosen.
            Outcome::None | Outcome::Repaint => {}
        }
    }

    drop(guard);
    if let Some(path) = chosen {
        // The path goes to stdout so it can be piped onward: one path,
        // one line, and a path that carries a line break is not one line.
        if rgy_pick::carries_line(path.as_bytes()) {
            rgy_engine::outln!("{path}");
        } else {
            eprintln!("search-ui: {}", rgy_pick::uncarryable_paths(1));
        }
    }
    Ok(())
}

fn trim_trailing_seps(path: &str) -> &str {
    let mut end = path.len();
    while end > 1 && matches!(path.as_bytes()[end - 1], b'/' | b'\\') {
        if end == 3 && path.as_bytes().get(1) == Some(&b':') {
            break;
        }
        end -= 1;
    }
    &path[..end]
}

/// Everything before the final path separator, or the whole path when it has
/// none. Handles both `name_index` `/` paths and Windows `\\` ones.
fn parent_of(path: &str) -> &str {
    let trimmed = trim_trailing_seps(path);
    let i = trimmed.rfind(['\\', '/']);
    match i {
        Some(i) => &trimmed[..i],
        None => trimmed,
    }
}

/// Final path component.
fn name_of(path: &str) -> &str {
    let trimmed = trim_trailing_seps(path);
    match trimmed.rfind(['\\', '/']) {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    }
}

/// Shorten the user's home directory to `~`, the way the recording shows
/// `~/Developer/...` rather than `/Users/whoever/Developer/...`. A path
/// outside home is returned unchanged; a path that *is* home becomes `~`.
fn shorten_home(path: &str) -> String {
    match home_dir() {
        Some(home) => shorten_home_within(path, &home),
        None => path.to_string(),
    }
}

/// [`shorten_home`] against a known home prefix. Split out so the boundary
/// rules are testable without touching the environment.
fn shorten_home_within(path: &str, home: &str) -> String {
    // The home is a path on the platform the launcher runs on: a Windows
    // home ends in a backslash and a unix one in a slash. The terminal is
    // the unix face, and a shortening that only knows `\` shortens nothing
    // there -- the header then shows `/home/who` where the launcher's own
    // recording shows `~`.
    let home = home.trim_end_matches(['\\', '/']);
    if home.is_empty() {
        return path.to_string();
    }
    if path == home {
        return "~".to_string();
    }
    // Strip only at a separator boundary, so `C:\Users\me` never eats into
    // `C:\Users\meta` -- and `/home/me` never eats into `/home/meta`.
    match path.strip_prefix(home) {
        Some(rest) if rest.starts_with('\\') || rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// The profile directory as a path prefix (`C:\Users\me`), if one is known.
fn home_dir() -> Option<String> {
    fn resolve() -> Option<String> {
        // `USERPROFILE` is the Windows home; `HOME` covers anything that sets it
        // instead. Both are absolute paths without a trailing separator.
        for key in ["USERPROFILE", "HOME"] {
            if let Ok(value) = std::env::var(key) {
                let trimmed = value.trim_end_matches(['\\', '/']);
                if trimmed.len() > 2 {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }
    #[cfg(not(test))]
    {
        static HOME_CACHE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        HOME_CACHE.get_or_init(resolve).clone()
    }
    #[cfg(test)]
    {
        resolve()
    }
}

/// A run of characters of a name, in the matched colour when the query
/// matched them and in the ink when it did not. The palette comes in
/// because the run is not the app's: it is a piece of a row, and the
/// colours are the frame's.
fn style_run(run: &str, matched: bool, palette: &Palette) -> String {
    if matched {
        run.with(palette.matched).to_string()
    } else {
        run.with(palette.ink).to_string()
    }
}

/// How many cells a character takes on the screen.
///
/// The East Asian Wide and Fullwidth characters take two cells: a CJK
/// ideograph, a kana, a Hangul syllable, an emoji. The non-spacing marks
/// take none: a decomposed name is one character on the screen, not two.
/// Everything else takes one.
///
/// The Ambiguous characters are counted as one cell. The tree draws its rule
/// and its sparkline with them (`─`, `▁`..`█`), and a terminal that gave
/// them two would draw the rule twice as wide as the window it belongs to.
/// The Western width is the one the tree's own layout assumes.
fn cell_width(c: char) -> usize {
    let cp = c as u32;
    if is_combining(cp) {
        0
    } else if is_wide(cp) {
        2
    } else {
        1
    }
}

/// The cells a piece of text takes on the screen.
fn cells(s: &str) -> usize {
    s.chars().map(cell_width).sum()
}

/// Whether the character takes two cells: the East Asian Wide and Fullwidth
/// blocks.
fn is_wide(cp: u32) -> bool {
    matches!(
        cp,
        0x1100..=0x115F   // Hangul Jamo
        | 0x2E80..=0x303E // CJK radicals, Kangxi, CJK symbols
        | 0x3041..=0x33FF // kana, Hangul compatibility jamo, CJK compatibility
        | 0x3400..=0x4DBF // CJK unified ideographs extension A
        | 0x4E00..=0x9FFF // CJK unified ideographs
        | 0xA000..=0xA4CF // Yi
        | 0xAC00..=0xD7A3 // Hangul syllables
        | 0xF900..=0xFAFF // CJK compatibility ideographs
        | 0xFE10..=0xFE19 // vertical forms
        | 0xFE30..=0xFE6F // CJK compatibility forms, small form variants
        | 0xFF00..=0xFF60 // fullwidth forms
        | 0xFFE0..=0xFFE6 // fullwidth signs
        | 0x1F300..=0x1F64F // emoji
        | 0x1F900..=0x1F9FF // supplemental symbols and pictographs
        | 0x20000..=0x3FFFD // CJK unified ideographs extension B and beyond
    )
}

/// Whether the character is a non-spacing mark: it takes no cell of its own.
///
/// The marks of the scripts a file name is likely to carry. A mark of a
/// rarer script is counted as one cell, which makes the line one cell too
/// wide rather than one too narrow.
fn is_combining(cp: u32) -> bool {
    matches!(
        cp,
        0x0300..=0x036F // combining diacritical marks: the decomposed Latin a macOS name carries
        | 0x0483..=0x0489 // combining Cyrillic
        | 0x0591..=0x05BD // Hebrew points
        | 0x05BF
        | 0x05C1..=0x05C2
        | 0x05C4..=0x05C5
        | 0x05C7
        | 0x0610..=0x061A // Arabic signs
        | 0x064B..=0x065F // Arabic marks
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x0900..=0x0902 // Devanagari
        | 0x093A..=0x093C
        | 0x093E..=0x094F
        | 0x0951..=0x0957
        | 0x0962..=0x0963
        | 0x0E31 // Thai
        | 0x0E34..=0x0E3A
        | 0x0E47..=0x0E4E
        | 0x20D0..=0x20F0 // combining marks for symbols
        | 0x3099..=0x309A // combining katakana marks
        | 0xFE00..=0xFE0F // variation selectors
        | 0xFE20..=0xFE2F // combining half marks
    )
}

/// Break a line into pieces that fit the width.
///
/// A path is longer than a terminal often, and a path cut in half is a
/// path the user cannot use: a word that does not fit on a line of its
/// own is broken, and the rest of the line is broken on its spaces.
///
/// The width is in cells, so a wide word is broken sooner than a narrow
/// one, and the break is on a character boundary: half a character is not a
/// character.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut line_cells = 0usize;
    for word in text.split(' ') {
        let word_cells = cells(word);
        let fits = line_cells + 1 + word_cells <= width;
        if !line.is_empty() && fits {
            line.push(' ');
            line.push_str(word);
            line_cells += 1 + word_cells;
            continue;
        }
        if !line.is_empty() {
            out.push(std::mem::take(&mut line));
        }
        let mut rest = word;
        while cells(rest) > width {
            let cut = cut_at_cells(rest, width);
            out.push(rest[..cut].to_string());
            rest = &rest[cut..];
        }
        line = rest.to_string();
        line_cells = cells(rest);
    }
    if !line.is_empty() {
        out.push(line);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// One row of a wrapped field: where it starts in the field, and how many
/// characters it holds.
///
/// The range is half-open and counted in **characters**, the unit the
/// caret and the selection are counted in (`App::caret`, `App::input_len`),
/// so the frame can split a row at the caret and at either end of a
/// selection without converting a byte offset twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Band {
    /// The first character of the row.
    start: usize,
    /// How many characters the row holds.
    len: usize,
}

impl Band {
    /// The character one past the row's end.
    fn end(&self) -> usize {
        self.start + self.len
    }
}

/// Break the field into rows no wider than `width` cells.
///
/// A row ends at the last **word boundary** that fits — a space, and the
/// space stays with the row before it, so a word is never split where it
/// did not have to be — and a word longer than a row on its own is cut
/// where the row ends. The width is in cells: a wide character takes two
/// of them, so a row of ideographs breaks sooner than a row of letters,
/// and a combining mark takes none, so it stays with its base.
///
/// The ranges tile the field exactly: every character is on the row before
/// it only when a space was under the row's end, every character is on the
/// row after it otherwise, and no character is on two rows or on none.
///
/// `width` is the room the **caret bar** shares with the last row — the
/// caller gives the bar a cell, and this function wraps to what is left —
/// so the character under the caret and the bar after it both fit. A
/// character wider than a whole row, or a vertical terminal with no room
/// at all, still gets a row of its own and is cut when it is drawn: the
/// wrap always makes progress, and a field is never a field with no row.
fn wrap_cells(chars: &[char], width: usize) -> Vec<Band> {
    let width = width.max(1);
    let len = chars.len();
    // An empty field is one empty row: the caret is on a row even when
    // there is no text, and a field with no row would be a field the frame
    // cannot draw at all.
    if len == 0 {
        return vec![Band { start: 0, len: 0 }];
    }
    let mut rows = Vec::new();
    let mut start = 0;
    while start < len {
        let mut used = 0;
        let mut end = start;
        let mut hard_nl = false;
        while end < len {
            if chars[end] == '\n' {
                hard_nl = true;
                break;
            }
            let cells = cell_width(chars[end]);
            // A combining mark takes no cell of its own and belongs to the
            // character before it: the row that holds the base holds the
            // mark, or the terminal draws the base bare on one row and the
            // accent on the next. The row must already hold a character for
            // a mark to have a base there.
            if (cells == 0 && end > start) || used + cells <= width {
                used += cells;
                end += 1;
            } else {
                break;
            }
        }
        // A character too wide for a whole row is still taken, so the wrap
        // always makes progress — half a character is not a character.
        if !hard_nl && end == start {
            end = start + 1;
        }
        let tiled = end;
        if !hard_nl && end < len {
            // The last space the row holds is the word boundary before its
            // end: the row stops after it and the next row begins at the
            // word it did not take. A row that began with the space, though,
            // would be a row of one space that the wrap never leaves behind:
            // a long word is cut where the row ends instead.
            if let Some(space) = chars[start..end - 1].iter().rposition(|c| *c == ' ') {
                // The row never grows to reach the boundary: the room it
                // has is the room it took, and the boundary is inside it.
                end = (start + space + 1).min(end);
            }
        }
        // A row that is not the field's last is drawn with the caret bar
        // after its text — the row the caret is on carries it, and the
        // first row carries the prompt as well — so the last character the
        // row took goes to the next row rather than grow the terminal's own
        // wrap. The walk back keeps a mark with the base it marks: a row
        // never ends between the two.
        if !hard_nl && tiled < len {
            let mut held: usize = chars[start..end].iter().map(|c| cell_width(*c)).sum();
            while end > start + 1 && held > width.saturating_sub(1) {
                // The last character goes, and with it the marks that are
                // drawn over it — a row that kept them would draw them over
                // whatever the terminal put there instead.
                end -= 1;
                while end > start + 1 && cell_width(chars[end - 1]) == 0 {
                    end -= 1;
                }
                held = chars[start..end].iter().map(|c| cell_width(*c)).sum();
            }
        }
        rows.push(Band {
            start,
            len: end - start,
        });
        start = if hard_nl { end + 1 } else { end };
    }
    if chars.last() == Some(&'\n') {
        rows.push(Band { start: len, len: 0 });
    }
    rows
}

/// The row the caret at `caret` is drawn on.
///
/// The caret belongs to the row it falls **before**, and to the last row
/// when it is at the end of the field — the row after an empty row that
/// no row holds. An empty field has one row and its caret is on it.
fn row_of(rows: &[Band], caret: usize) -> usize {
    rows.iter()
        .enumerate()
        .position(|(idx, row)| {
            let hard_break_after = rows.get(idx + 1).is_some_and(|next| next.start > row.end());
            if hard_break_after {
                caret <= row.end()
            } else {
                caret < row.end()
            }
        })
        .unwrap_or(rows.len().saturating_sub(1))
}

/// A box drawn over the frame rather than in it.
///
/// A panel takes the place of the results and is laid out by the row;
/// this is a **box**, and it is drawn over the rows the frame already
/// made, on the row it starts at. It is what the exit dialog is: a small
/// thing that must be seen whole, wherever the frame around it is.
struct ExitBox {
    /// The first row the box's top edge is drawn on.
    top: usize,
    /// The box's lines, the top edge first.
    lines: Vec<String>,
}

/// Draw `box_` over `rows`, starting at `top`, and hand back a frame of
/// the same height.
///
/// A row the box reaches is the box's row; a row above or below it is the
/// frame's. The frame's rows and the box's share the screen height, so a
/// box that would run past the last row is cut there rather than growing
/// the frame and painting a row the terminal does not have.
fn overlay(mut rows: Vec<String>, height: usize, top: usize, box_: Vec<String>) -> Vec<String> {
    for (offset, line) in box_.into_iter().enumerate() {
        if let Some(row) = rows.get_mut(top + offset) {
            *row = line;
        }
    }
    rows.truncate(height);
    rows
}

/// Where `s` stops filling `width` cells, as a byte offset.
///
/// The cut is on a character boundary: a wide character that would need two
/// cells and has one left goes whole to the next piece, because half a
/// character is not a character.
fn cut_at_cells(s: &str, width: usize) -> usize {
    let mut used = 0usize;
    for (i, c) in s.char_indices() {
        let w = cell_width(c);
        if used + w > width {
            // A character too wide for the whole line is still taken, so
            // the cut always makes progress.
            return if i == 0 { c.len_utf8() } else { i };
        }
        used += w;
    }
    s.len()
}

/// The tail of `s` that fills at most `width` cells, cut on a character
/// boundary.
fn tail_at_cells(s: &str, width: usize) -> &str {
    let mut used = 0usize;
    let mut start = s.len();
    for (i, c) in s.char_indices().rev() {
        let w = cell_width(c);
        if used + w > width {
            break;
        }
        used += w;
        start = i;
    }
    &s[start..]
}

/// Shorten to `width` cells keeping the start (for source preview lines and
/// ghost completions where the left edge carries the syntax or prefix).
fn elide_head(s: &str, width: usize) -> String {
    if cells(s) <= width {
        return s.to_string();
    }
    if width == 0 {
        return String::new();
    }
    if width == 1 {
        return "…".to_string();
    }
    let mut used = 0usize;
    let mut end = 0usize;
    for (i, c) in s.char_indices() {
        let w = cell_width(c);
        if used + w > width - 1 {
            break;
        }
        used += w;
        end = i + c.len_utf8();
    }
    format!("{}…", &s[..end])
}

/// Shorten to `width` cells keeping the tail. Paths are read from the end, so
/// the directory that gave a file its meaning must survive the cut.
fn elide_tail(s: &str, width: usize) -> String {
    if cells(s) <= width {
        return s.to_string();
    }
    if width == 0 {
        return String::new();
    }
    if width == 1 {
        return "…".to_string();
    }
    // The ellipsis takes a cell of its own, and the tail is what is left.
    format!("…{}", tail_at_cells(s, width - 1))
}

/// Drop ANSI escape sequences, leaving the text a user actually sees.
#[allow(dead_code)]
fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Display width of a styled string, ignoring ANSI escape sequences.
///
/// The width is in cells, not characters: a CJK ideograph is two cells
/// wide, so a line measured in characters is a line twice as wide as the
/// terminal it was drawn for.
fn display_width(s: &str) -> usize {
    let mut visible = 0usize;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c == 'm' {
                    break;
                }
            }
            continue;
        }
        visible += cell_width(c);
    }
    visible
}

/// Clip a styled string to `width` visible cells, keeping its escape
/// sequences so styling survives the cut.
///
/// Width is counted on the text, not the escapes: measuring the raw character
/// count would make every coloured cell look far too long and clip the content
/// the caller had just laid out.
///
/// A wide character that would need two cells and has one left is dropped
/// whole: half a character is not a character, and a character drawn across
/// the edge of the terminal is a character the terminal cannot show.
fn truncate_visible(s: &str, width: usize) -> String {
    let mut out = String::new();
    let mut visible = 0usize;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            out.push(c);
            for c in chars.by_ref() {
                out.push(c);
                if c == 'm' {
                    break;
                }
            }
            continue;
        }
        let w = cell_width(c);
        if visible + w > width {
            out.push_str(term::RESET);
            return out;
        }
        out.push(c);
        visible += w;
    }
    out
}

#[cfg(test)]
mod bench {
    use super::*;

    /// Not a correctness test: reports what one whole-index scan costs per
    /// keystroke, which is the number the footer's sparkline is showing the
    /// user. The interactive path now goes through [`Searcher`]; for gated
    /// engine timings see `engine/examples/name_bench` and `benchmark/`.
    #[test]
    #[ignore = "reports timings and asserts nothing; run with --ignored --nocapture"]
    fn bench_scan() {
        let live = super::tests::sample_live();
        let entries = live.base.n.saturating_sub(1);
        let mut app = App::new(live, "C:\\".to_string(), entries);
        for query in ["m", "ma", "mai", "main", "wallp", "main ext:rs", ""] {
            app.input = query.to_string();
            app.caret = app.input_len();
            let start = Instant::now();
            app.search();
            let elapsed = start.elapsed();
            println!(
                "{query:<14} {:>8.2} ms  {:>5.0} ns/entry  {:>7} hits",
                elapsed.as_secs_f64() * 1000.0,
                elapsed.as_nanos() as f64 / entries.max(1) as f64,
                app.total
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgy_discovery::walk::{KIND_DIR, KIND_FILE, Listing, NONE, RawEnt};
    use rgy_launcher::SETTINGS;
    use rgy_launcher::tabs::Tab;

    /// The same four entries the old zen fixture had, as the two DFS
    /// [`Listing`]s `name_index::Index::build` wants.
    fn sample_listings() -> Vec<Listing> {
        let mut root_names = Vec::new();
        let mut root_ents = Vec::new();
        for (name, is_dir, size) in [("src", true, 0u64), ("wallpaper.jpg", false, 9_000)] {
            let off = root_names.len() as u32;
            root_names.extend_from_slice(name.as_bytes());
            root_ents.push(RawEnt {
                name_off: off,
                name_len: name.len() as u16,
                kind: if is_dir { KIND_DIR } else { KIND_FILE },
                size,
                mtime: 0,
                child: if is_dir { 1 } else { NONE },
            });
        }
        let mut src_names = Vec::new();
        let mut src_ents = Vec::new();
        for (name, size) in [("main.rs", 2_000u64), ("maintenance.rs", 3_000)] {
            let off = src_names.len() as u32;
            src_names.extend_from_slice(name.as_bytes());
            src_ents.push(RawEnt {
                name_off: off,
                name_len: name.len() as u16,
                kind: KIND_FILE,
                size,
                mtime: 0,
                child: NONE,
            });
        }
        vec![
            Listing {
                id: 0,
                names: root_names,
                ents: root_ents,
            },
            Listing {
                id: 1,
                names: src_names,
                ents: src_ents,
            },
        ]
    }

    pub(crate) fn sample_live() -> Live {
        let idx = rgy_name_core::name_index::Index::build(sample_listings(), 0, 0, b"");
        Live::new(idx)
    }

    /// Build an app the way [`run`] does.
    fn app_new() -> App {
        let live = sample_live();
        let indexed = live.base.n.saturating_sub(1);
        App::new(live, "C:\\".to_string(), indexed)
    }

    fn app_with(input: &str) -> App {
        let mut app = app_new();
        app.input = input.to_string();
        app.caret = app.input_len();
        app.search();
        app
    }

    /// A file of the test's own, with a line in it.
    ///
    /// The preview's answer is about this file and not about a fixture's
    /// content, so the test does not depend on what the fixture holds.
    fn a_file_to_preview(name: &str, text: &str) -> String {
        let path = std::env::temp_dir().join(format!(
            "rgy-search-ui-preview-{name}-{}",
            std::process::id()
        ));
        std::fs::write(&path, text).expect("the test's file is written");
        path.to_string_lossy().into_owned()
    }

    /// The preview arrives on the machine's thread, and the panel says so
    /// until it does.
    ///
    /// The read may be on a share that is not there, and the read blocks
    /// for the SMB timeout — so the read is not on the thread that draws.
    /// The panel says "reading…" meanwhile, and the answer lands when the
    /// machine has it.
    #[test]
    fn the_preview_arrives_after_the_panel_said_it_was_being_read() {
        let path = a_file_to_preview("arrives", "a line of the file\n");
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.start_preview(&path, 0);

        // The panel says it is being read.
        let notice = app.notice.clone().expect("the panel is there");
        assert!(
            notice.lines.iter().any(|line| line.contains("reading")),
            "the panel says it is reading: {notice:?}"
        );

        // And the answer arrives: the worker reads the file on its own
        // thread, so the test waits for it — with a deadline, because a
        // test that waits for ever is a test that hangs.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.previewing.is_some() {
            app.take_news();
            assert!(
                std::time::Instant::now() < deadline,
                "the preview never arrived"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let notice = app.notice.clone().expect("the panel is there");
        assert!(
            !notice.lines.iter().any(|line| line.contains("reading")),
            "the panel carries the file now: {notice:?}"
        );
        assert!(
            notice
                .lines
                .iter()
                .any(|line| line.contains("a line of the file")),
            "the answer is the file's own: {notice:?}"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// The answer does not land on a panel that is not the preview's.
    ///
    /// The user may open the menu or the settings while the preview is
    /// being read, and a panel that is on the screen is not replaced by an
    /// answer to a question that was asked earlier.
    #[test]
    fn the_preview_does_not_replace_a_panel_opened_meanwhile() {
        let path = a_file_to_preview("meanwhile", "another line\n");
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.start_preview(&path, 0);

        // Another panel takes the place while the read is on its way.
        let other = Notice::outcome("something else", "a line of its own".to_string());
        app.notice = Some(other.clone());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.previewing.is_some() {
            app.take_news();
            assert!(
                std::time::Instant::now() < deadline,
                "the preview never arrived"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            app.notice,
            Some(other),
            "the panel the user opened is still the panel"
        );
        let _ = std::fs::remove_file(&path);
    }

    fn paths(app: &App) -> Vec<String> {
        app.results.clone()
    }

    /// Terminal size for the drawing tests: wide enough for a full result
    /// row, tall enough that the list has rows to leave alone.
    const FRAME: (u16, u16) = (100, 20);

    /// A frame identical to the one before it writes nothing at all.
    ///
    /// This is what holding the previous frame buys, and it is not an
    /// optimisation detail: the old draw cleared and redrew every row of the
    /// terminal per keystroke, a screenful of output per key and a visible
    /// flash between clearing a row and drawing it again. If this ever writes
    /// bytes, the diff has stopped being a diff and the flash is back.
    #[test]
    fn a_frame_identical_to_the_last_writes_nothing() {
        let mut app = app_with("");
        let mut first = Vec::new();
        app.draw(&mut first, FRAME).expect("draws");
        assert!(!first.is_empty(), "the first frame has to paint the screen");

        let mut second = Vec::new();
        app.draw(&mut second, FRAME).expect("draws");
        assert!(
            second.is_empty(),
            "an unchanged frame repainted; wrote {} bytes",
            second.len()
        );
    }

    /// Moving the caret changes one row -- the prompt -- and the frame must
    /// say so by drawing one row. `MoveTo(0, row)` is `\x1b[{row + 1};1H`, so
    /// row 1 is the prompt and row 0 the header above it.
    #[test]
    fn moving_the_caret_repaints_only_the_prompt() {
        let mut app = app_with("hello");
        let mut first = Vec::new();
        app.draw(&mut first, FRAME).expect("draws");

        app.caret = 0;
        let mut second = Vec::new();
        app.draw(&mut second, FRAME).expect("draws");

        let painted = String::from_utf8_lossy(&second);
        assert!(
            painted.contains("\x1b[2;1H"),
            "the prompt row is the one that changed; got {painted:?}"
        );
        assert!(
            !painted.contains("\x1b[1;1H"),
            "the header row is unchanged and must be left alone; got {painted:?}"
        );
    }

    /// Applying a key edits the query; recomputing the matches is the
    /// caller's call. They have to be separate steps for a burst of typing to
    /// cost one search instead of one per letter, which is what `run` does.
    #[test]
    fn applying_a_key_does_not_research() {
        let mut app = app_new();
        let listed = app.results.len();
        assert!(listed > 1, "the fixture must start with something listed");

        let key = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "m", "the key must be applied");
        assert_eq!(
            app.results.len(),
            listed,
            "the results must not move until the caller searches; otherwise \
             every key in a burst pays for a whole search"
        );
    }

    /// A key coming up does not end the drain.
    ///
    /// The console hands over a release for every press, and the drain
    /// reads the queue until it is empty, so that a burst of typing costs
    /// one search. A drain that stopped at the first release would stop at
    /// the first key — so the burst would be a search per letter, each one
    /// paid for in full and then thrown away, which is the whole thing the
    /// drain is there to avoid.
    #[test]
    fn a_key_coming_up_does_not_end_the_drain() {
        let press = term::Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        let mut release = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert!(drain_goes_on(&press), "a press keeps the drain going");
        assert!(
            drain_goes_on(&term::Event::Key(release)),
            "and a release does too: the console sends one for every press"
        );
        assert!(
            !drain_goes_on(&term::Event::Resize(80, 24)),
            "a resize ends it: the frame on screen is the old one"
        );
    }

    /// A simulated size change produces a repaint, with no key, and does not
    /// end the session.
    ///
    /// `term::size_changed` and `term::resize_event` are the pure seam: two
    /// sizes stand in for the bounded tick noticing a resize while idle, with
    /// no terminal and no keyboard. The runner's answer to that event —
    /// `Outcome::Repaint` — neither chooses a path nor quits, and the outer
    /// loop draws the frame again at the top.
    #[test]
    fn a_resize_repaints_without_a_key() {
        assert!(
            term::size_changed((80, 24), (100, 30)),
            "a change of size is a resize"
        );
        assert!(
            !term::size_changed((80, 24), (80, 24)),
            "the same size is not a resize"
        );
        let event =
            term::resize_event((80, 24), (100, 30)).expect("a size change produces a resize event");
        assert_eq!(event, term::Event::Resize(100, 30));
        assert_eq!(term::resize_event((80, 24), (80, 24)), None);

        let outcome = outcome_of(&event);
        assert_eq!(outcome, Outcome::Repaint, "a resize asks for a new frame");
        assert_ne!(outcome, Outcome::Chosen, "a resize chooses no path");
        assert_ne!(outcome, Outcome::Quit, "a resize does not quit");
        // No key was involved: the drain ends, and the outer loop repaints.
        assert!(!drain_goes_on(&event), "a resize ends the drain of keys");
        // A plain key does not on its own become a repaint outcome.
        assert_eq!(
            outcome_of(&term::Event::Key(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::NONE
            ))),
            Outcome::None
        );
    }

    /// A paste of several lines does not end the session, and its line break
    /// is not in the field.
    ///
    /// A `\r` inside a bracketed paste used to be decoded as Enter, which
    /// chose a path and ended the session at the first newline. Decoded as
    /// text, "a\rb" reaches the query field as three characters and no key
    /// ends the session.
    ///
    /// The field is one line, though, and a line break in it is a line break
    /// in the frame: the character is the space between the two words, and
    /// the words stay two words.
    #[test]
    fn a_paste_leaves_the_field_with_literal_characters() {
        let mut app = app_new();
        let mut decoder = term::Decoder::new();
        let mut buffer = b"\x1b[200~a\rb\x1b[201~".to_vec();
        let mut ended = false;
        loop {
            if buffer.is_empty() {
                break;
            }
            let decoded = decoder.decode(buffer.as_slice(), false);
            match decoded {
                term::Decoded::Key(key, len) => {
                    let action = handle_key(&mut app, key);
                    if matches!(action, Action::Quit | Action::Run(_)) {
                        ended = true;
                    }
                    buffer.drain(..len);
                }
                term::Decoded::Unknown(len) => {
                    buffer.drain(..len);
                }
                term::Decoded::Incomplete => break,
            }
        }
        assert_eq!(
            app.input, "a b",
            "the pasted text is in the field, the line break is the space between the words"
        );
        assert!(!ended, "a paste must not choose a path or quit");
    }

    /// The width is in cells, and not in characters.
    ///
    /// A CJK ideograph takes two cells and a combining mark takes none, so
    /// a row measured in characters is a row twice as wide as the terminal
    /// it was drawn for: the terminal wraps it, and the frame that was one
    /// line becomes two. A name with an accent in it is the other way
    /// round — one cell for two characters — and a row measured in
    /// characters is then a row too narrow.
    #[test]
    fn the_width_is_in_cells_and_not_in_characters() {
        // Two ideographs: two characters, four cells.
        let wide = "\u{4e00}\u{4e00}";
        assert_eq!(wide.chars().count(), 2, "the fixture is two characters");
        assert_eq!(cells(wide), 4, "and four cells");

        // A decomposed name: two characters, one cell.
        let decomposed = "e\u{0301}";
        assert_eq!(
            decomposed.chars().count(),
            2,
            "the fixture is two characters"
        );
        assert_eq!(cells(decomposed), 1, "and one cell");

        // The row is the width, in cells: the cut is the model's own and
        // it is measured in cells.
        let shown = |name: &str, room: i32| {
            let cut = rgy_launcher::elide::cut(name, room, |text| cells(text) as i32);
            let runs = rgy_launcher::elide::runs(name, &[], cut);
            runs.into_iter().map(|(run, _)| run).collect::<String>()
        };
        assert_eq!(
            cells(&shown(wide, 4)),
            4,
            "a wide name fills the row in cells"
        );
        assert_eq!(
            cells(&shown(wide, 3)),
            3,
            "and a name that does not fit is cut to it"
        );
        assert_eq!(
            cells(&shown(decomposed, 3)),
            1,
            "a decomposed name takes its own cells and no more"
        );

        // The cut is on a character boundary: half a character is not a
        // character, and a character drawn across the edge of the
        // terminal is a character the terminal cannot show.
        let cut = shown(wide, 3);
        assert!(
            cut.chars().all(|c| c == '\u{4e00}' || c == '…'),
            "the cut is whole characters: {cut:?}"
        );
        assert_eq!(cells(&cut), 3, "and the row is still the width");
    }

    /// A resize shares no rows with the frame before it -- the columns of
    /// every line are different -- so it is painted whole, including the rows
    /// whose content did not change.
    #[test]
    fn a_resize_repaints_the_whole_frame() {
        let mut app = app_with("");
        let mut first = Vec::new();
        app.draw(&mut first, FRAME).expect("draws");

        let mut resized = Vec::new();
        app.draw(&mut resized, (FRAME.0 - 1, FRAME.1))
            .expect("draws");
        let painted = String::from_utf8_lossy(&resized);
        assert!(
            painted.contains("\x1b[1;1H"),
            "a resize must repaint rows the previous frame drew too; got {painted:?}"
        );
    }

    #[test]
    fn an_empty_query_lists_every_entry() {
        let app = app_with("");
        // Four children plus the synthetic root, which the scan skips.
        assert_eq!(app.results.len(), 4);
        assert!(!app.filtered);
    }

    #[test]
    fn a_scattered_name_match_is_found_and_ranked_first() {
        // `mr` scatters through both `.rs` names; the tighter span in the
        // shorter name is what decides the order.
        let app = app_with("mr");
        assert_eq!(paths(&app)[0], "/src/main.rs");
    }

    #[test]
    fn an_exact_name_ranks_above_a_prefix_of_a_longer_name() {
        let app = app_with("maintenance.rs");
        assert_eq!(paths(&app), vec!["/src/maintenance.rs"]);
    }

    #[test]
    fn filters_narrow_the_fuzzy_name_match() {
        let app = app_with("maintenance ext:rs");
        assert_eq!(paths(&app), vec!["/src/maintenance.rs"]);

        let app = app_with("maintenance ext:png");
        assert!(app.results.is_empty());
    }

    #[test]
    fn a_negated_term_removes_matches_by_path() {
        let app = app_with("main !maintenance");
        assert_eq!(paths(&app), vec!["/src/main.rs"]);
    }

    #[test]
    fn every_query_is_timed_and_recorded() {
        let mut app = app_new();
        // The initial empty scan is the cold `first`, not a window sample.
        assert!(app.meter.first().is_some());
        assert_eq!(app.meter.window_len(), 0);
        app.insert('m');
        app.search();
        assert_eq!(app.meter.window_len(), 1);
        assert!(app.meter.p50().is_some());
    }

    #[test]
    fn latency_history_is_capped() {
        let mut app = app_new();
        for _ in 0..LATENCY_SAMPLES + 10 {
            app.search();
        }
        assert_eq!(app.meter.window_len(), LATENCY_SAMPLES);
    }

    /// MIDNIGHT is the palette this interface was drawn in, and both of its
    /// spellings are pinned: the RGB values for a terminal that honours
    /// 24-bit colour, and the ANSI-16 fallbacks for one that cannot.
    ///
    /// The resolution is forced per branch because the environment decides
    /// which one the app runs in — once, before the first test — so a test
    /// that only read [`Palette::of`] would pin whichever branch this
    /// host's environment happens to give.
    #[test]
    fn midnight_is_the_palette_the_interface_was_drawn_in() {
        // The detection is read once and is stable across calls: the
        // environment does not change under a program.
        assert_eq!(palette::truecolor(), palette::truecolor());

        let truecolor = Palette::resolved(Theme::MIDNIGHT, true);
        assert_eq!(
            truecolor.bg,
            Color::Rgb {
                r: 19,
                g: 18,
                b: 21
            }
        );
        assert_eq!(
            truecolor.ink,
            Color::Rgb {
                r: 255,
                g: 255,
                b: 255
            }
        );
        // dim lifted to the contrast gate (2026-12-15): the dim words are
        // read on the selected band too.
        assert_eq!(
            truecolor.dim,
            Color::Rgb {
                r: 157,
                g: 156,
                b: 160
            }
        );
        assert_eq!(
            truecolor.accent,
            Color::Rgb {
                r: 114,
                g: 170,
                b: 255
            }
        );
        assert_eq!(
            truecolor.matched,
            Color::Rgb {
                r: 233,
                g: 184,
                b: 92
            }
        );
        assert_eq!(
            truecolor.good,
            Color::Rgb {
                r: 119,
                g: 217,
                b: 139
            }
        );

        // Without a truecolor advertisement the ANSI-16 fallback must be
        // used, otherwise the Windows console quantizes RGB to something
        // that just looks like the old colours on a black background. No
        // Rgb may leak through when the terminal cannot show it — and the
        // fallbacks are the hues of the theme at the 16-colour palette's
        // saturation.
        let ansi = Palette::resolved(Theme::MIDNIGHT, false);
        assert_eq!(ansi.bg, Color::Black);
        assert_eq!(ansi.ink, Color::White);
        assert_eq!(ansi.dim, Color::DarkGrey);
        assert_eq!(ansi.accent, Color::Blue);
        assert_eq!(ansi.matched, Color::Yellow);
        assert_eq!(ansi.good, Color::Green);
    }

    /// A different theme changes the bytes a frame writes.
    ///
    /// The palette is a value now: the colours come from the theme the
    /// caller named, and a frame drawn in LIGHT is not a frame drawn in
    /// MIDNIGHT. The truecolor resolution is forced on because the escape
    /// parameters are where the difference is visible — without 24-bit
    /// colour both themes fall back to the same ANSI-16 roles, which is the
    /// fallback doing its job and not a missing difference.
    #[test]
    fn a_different_theme_changes_the_bytes_a_frame_writes() {
        let mut midnight = app_with("maintenance");
        midnight.palette = Palette::resolved(Theme::MIDNIGHT, true);
        let mut midnight_frame = Vec::new();
        midnight.draw(&mut midnight_frame, FRAME).expect("draws");

        let mut light = app_with("maintenance");
        light.palette = Palette::resolved(Theme::LIGHT, true);
        let mut light_frame = Vec::new();
        light.draw(&mut light_frame, FRAME).expect("draws");

        assert_ne!(
            midnight_frame, light_frame,
            "the theme has to reach the bytes the terminal reads"
        );
        let said = String::from_utf8_lossy(&light_frame);
        // LIGHT's ink is a dark grey (40, 40, 42), and MIDNIGHT's white
        // (255, 255, 255) is not what a light frame says.
        assert!(said.contains("38;2;40;40;42"), "{said:?}");
        assert!(
            !said.contains("38;2;255;255;255"),
            "the default's ink is in the light frame: {said:?}"
        );
    }

    /// A terminal that was told not to paint gets no colour from the
    /// palette, and the attributes still apply.
    ///
    /// `NO_COLOR` is answered once, in the palette (`palette::no_colour`),
    /// and the emitter writes what it is given. An emitter that read the
    /// environment itself answered the question again for every span and
    /// made every test that pins a colour's bytes depend on the shell it
    /// ran in — measured on 2026-11-04, in a shell with `NO_COLOR=1`, where
    /// two colour tests were red and the tree was right.
    #[test]
    fn a_terminal_that_is_not_to_be_painted_gets_no_colour() {
        let palette = Palette::resolved(Theme::WARM, true).without_colour();
        assert_eq!(palette.bg, Color::Reset, "the screen keeps its colour");
        assert_eq!(palette.ink, Color::Reset, "the names keep their colour");
        assert_eq!(palette.dim, Color::Reset, "the dim words keep theirs");
        assert_eq!(palette.accent, Color::Reset, "the prompt keeps its own");
        assert_eq!(palette.matched, Color::Reset, "the matches keep theirs");
        assert_eq!(palette.good, Color::Reset, "the figures keep theirs");
    }

    /// A keystroke asks for the screens the arrows can page through, not
    /// for every path the source holds.
    ///
    /// The number is the launcher's half of the cost of a keystroke: the
    /// daemon pays for the answer on the wire, the terminal pays for it on
    /// the thread that draws, and both are measured on the page the user
    /// can see. Measured against the daemon on a 971,675-entry index on the
    /// CachyOS box: twenty thousand hits took 1,255 ms of one keystroke.
    #[test]
    fn a_keystroke_asks_for_the_screens_the_arrows_can_page() {
        let recorder = Recorder::default();
        let mut app = App::with_source(Box::new(recorder.clone()), "/tmp".to_string());
        // The first frame is drawn before the user types, and it is what
        // says how tall the list is.
        let _ = frame(&mut app, 100, 30);
        let page = app.page;
        assert!(page > 1, "the frame has a page of rows");
        for ch in "invoice".chars() {
            app.insert(ch);
        }
        app.search();

        let limits = recorder.limits();
        let asked = *limits.last().expect("the source was asked");
        assert_eq!(asked, page * PAGE_WINDOW, "the paging window");
        assert!(
            asked < MAX_RESULTS,
            "the answer is a window and not the world: {asked}"
        );
        // Before the first frame there is one row, so the launcher's own
        // first question — the empty one — asks for a window of eight.
        assert_eq!(limits[0], PAGE_WINDOW, "the first question: {limits:?}");
    }

    /// The rows on the screen are drawn from the answer it was given, and
    /// the answer is a window: the extra pages are still scrollable, which
    /// is what `PgDn` walks.
    #[test]
    fn the_answer_is_more_than_one_page_and_still_finite() {
        let mut app = app_new();
        let _ = frame(&mut app, 100, 30);
        assert_eq!(app.page, 26);
        assert_eq!(app.request_limit(), 26 * PAGE_WINDOW);
    }

    /// The footer figures are window percentiles, not a sum. The cold `first`
    /// is reported apart on purpose: it must never sit inside p50/p90.
    #[test]
    fn the_percentiles_exclude_the_cold_first_sample() {
        let mut app = app_new();
        // First search at construction is the cold one — a big outlier.
        for _ in 0..10 {
            app.meter.record(1_000);
        }
        app.meter.record(300_000);
        // p50 is a percentile of the window, so the 300 ms outlier is not
        // "the middle" and the cold sample is not in the window at all.
        assert_eq!(app.meter.p50(), Some(1_000));
        assert!(app.meter.first().is_some());
    }

    #[test]
    fn editing_the_query_at_the_caret_splices_the_right_characters() {
        let mut app = app_new();
        app.insert('a');
        app.insert('b');
        app.insert('c');
        assert_eq!(app.input, "abc");
        app.caret = 1;
        app.insert('X');
        assert_eq!(app.input, "aXbc");
        app.delete_before_caret();
        assert_eq!(app.input, "abc");

        // Delete forward: past the end is a no-op, at the start it removes the
        // character under the caret.
        app.caret = 3;
        app.delete_at_caret();
        assert_eq!(app.input, "abc", "delete past the end changes nothing");
        app.caret = 0;
        app.delete_at_caret();
        assert_eq!(app.input, "bc");
    }

    #[test]
    fn deleting_a_word_keeps_the_rest_of_the_query() {
        let mut app = app_new();
        for c in "size:>1gb type:video".chars() {
            app.insert(c);
        }
        app.delete_word();
        assert_eq!(
            app.input, "size:>1gb ",
            "the word is gone and the space stays"
        );
    }

    /// The word deletion does not glue two words into one.
    ///
    /// The caret right after a space is the case that found it: the
    /// deletion took the space with the word, and the two words around it
    /// became one word that the user never typed. The separator between
    /// two words belongs to neither of them.
    #[test]
    fn the_word_deletion_does_not_glue_two_words() {
        let mut app = app_new();
        for c in "one two three".chars() {
            app.insert(c);
        }
        app.caret = 8;
        app.delete_word();
        assert_eq!(app.input, "one three", "the two words are still two");
    }

    /// The deletion and the movement agree about where a word begins.
    ///
    /// `Ctrl+Left` puts the caret at the start of the word before it; the
    /// deletion leaves the caret there. Two keys that disagree about where
    /// a word begins are two answers to the same question.
    #[test]
    fn the_deletion_and_the_movement_agree_about_a_word() {
        let mut app = app_new();
        for c in "one two three".chars() {
            app.insert(c);
        }
        let mut moved = app_new();
        for c in "one two three".chars() {
            moved.insert(c);
        }
        moved.word_left();
        app.delete_word();
        assert_eq!(app.caret, moved.caret, "the same place");
        assert_eq!(app.input, "one two ", "and the same word is gone");
    }

    /// The Control of the Backspace and the Control of the Delete are the
    /// word deletions.
    ///
    /// The terminal has two spellings for the first one: the Windows
    /// console says `Backspace` with a Control held, and the byte a
    /// terminal sends is `0x08` — the Control of the `h`. Both are the
    /// same key, and the arm that did not know the terminal's spelling
    /// was an arm that never fired: the key the user pressed did
    /// nothing at all.
    #[test]
    fn the_control_deletions_take_words() {
        let mut app = app_new();
        for c in "one two three".chars() {
            app.insert(c);
        }
        // The console's spelling.
        let console = KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, console), Action::Edited);
        assert_eq!(app.input, "one two ", "the word before the caret is gone");

        // The terminal's spelling: the same key, one byte.
        let mut app = app_new();
        for c in "one two three".chars() {
            app.insert(c);
        }
        let terminal = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, terminal), Action::Edited);
        assert_eq!(app.input, "one two ", "the same word is gone");

        // And the forward one: the word after the caret.
        let mut app = app_new();
        for c in "one two three".chars() {
            app.insert(c);
        }
        app.caret = 0;
        let forward = KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, forward), Action::Edited);
        assert_eq!(app.input, " two three", "the word after the caret is gone");
        assert_eq!(app.caret, 0, "the caret stays where it is");

        // Nothing after the caret: nothing changes, and nothing is asked.
        let mut app = app_new();
        app.insert('a');
        let forward = KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, forward), Action::None);
        assert_eq!(app.input, "a", "nothing was deleted");
    }

    /// A deletion that deletes nothing costs no round-trip.
    ///
    /// The caret at the end of the field has nothing under it, and the
    /// daemon is not asked a question nobody asked.
    #[test]
    fn a_deletion_that_deletes_nothing_asks_nothing() {
        let mut app = app_new();
        let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, backspace), Action::None);
        let delete = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, delete), Action::None);
        let ctrl_backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, ctrl_backspace), Action::None);
        let ctrl_delete = KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, ctrl_delete), Action::None);
        let clear = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, clear), Action::None);
        assert_eq!(app.input, "", "the field is as empty as it was");
    }

    /// The default bindings are what the terminal has always done.
    ///
    /// The terminal reads the file now, and the file's defaults are the
    /// keys the terminal has always answered to: the word before the
    /// caret for `Ctrl+W` and `Ctrl+Backspace`, the word after it for
    /// `Ctrl+Delete`, the empty field for `Ctrl+U`, the ends of the
    /// field for `Ctrl+A` and `Ctrl+E`, and the word movements for
    /// `Ctrl+Alt+Left` and `Ctrl+Alt+Right` — the words moved to the Alt
    /// of the arrows when the Control alone became the strip of tabs.
    ///
    /// The plain keys take one character, because they are the
    /// platform's own and not the user's to move.
    #[test]
    fn the_default_bindings_are_what_the_terminal_has_always_done() {
        // `Ctrl+W` deletes the word before the caret.
        let mut app = app_with("one two three");
        let key = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the word before the caret is gone");

        // `Ctrl+Backspace` is the same key in the terminal's spelling:
        // one byte, the Control of the `h`.
        let mut app = app_with("one two three");
        let key = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the same word is gone");

        // And in the console's spelling of the same key.
        let mut app = app_with("one two three");
        let key = KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the same word is gone");

        // `Ctrl+Delete` takes the word after the caret.
        let mut app = app_with("one two three");
        app.caret = 0;
        let key = KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, " two three", "the word after the caret is gone");

        // `Ctrl+U` empties the field.
        let mut app = app_with("one two three");
        let key = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "", "the field is empty");

        // `Ctrl+A` selects all text and `Ctrl+E` moves to the end.
        let mut app = app_with("one two three");
        app.caret = 4;
        let key = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Moved);
        assert_eq!(
            app.selection(),
            Some((0, app.input_len())),
            "Ctrl+A selects the whole field"
        );
        assert_eq!(app.caret, app.input_len(), "the caret is at the end");
        let key = KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Moved);
        assert_eq!(app.caret, app.input_len(), "the caret is at the end");
        assert!(app.selection().is_none(), "Ctrl+E clears the selection");

        // Typing or Backspace after `Ctrl+A` replaces or clears the field.
        let mut app = app_with("one two three");
        let _ = handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
        );
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)
            ),
            Action::Edited
        );
        assert_eq!(app.input, "x");
        let _ = handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
        );
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)
            ),
            Action::Edited
        );
        assert_eq!(app.input, "");

        // `Ctrl+Alt+Left` and `Ctrl+Alt+Right` walk by words.
        let mut app = app_with("one two three");
        app.caret = 8;
        let key = KeyEvent::new(
            KeyCode::Left,
            KeyModifiers::CONTROL.union(KeyModifiers::ALT),
        );
        assert_eq!(handle_key(&mut app, key), Action::Moved);
        assert_eq!(app.caret, 4, "the caret is at the start of the word");
        let key = KeyEvent::new(
            KeyCode::Right,
            KeyModifiers::CONTROL.union(KeyModifiers::ALT),
        );
        assert_eq!(handle_key(&mut app, key), Action::Moved);
        assert_eq!(app.caret, 7, "the caret is at the end of the word");

        // The plain keys take one character: they are the platform's own.
        let mut app = app_with("abc");
        let key = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "ab", "one character is gone");
        let mut app = app_with("abc");
        app.caret = 0;
        let key = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "bc", "one character is gone");
    }

    #[test]
    fn tui_field_supports_cut_word_selection_and_undo_redo() {
        let mut app = app_with("alpha beta gamma");
        let ctrl_shift = KeyModifiers::CONTROL.union(KeyModifiers::SHIFT);
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Left, ctrl_shift)),
            Action::Moved
        );
        assert_eq!(app.selected().as_deref(), Some("gamma"));
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Left, ctrl_shift)),
            Action::Moved
        );
        assert_eq!(app.selected().as_deref(), Some("beta gamma"));
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Right, ctrl_shift)),
            Action::Moved
        );
        assert_eq!(app.selected().as_deref(), Some(" gamma"));

        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)
            ),
            Action::Edited
        );
        assert_eq!(app.input, "alpha beta");

        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL)
            ),
            Action::Edited
        );
        assert_eq!(app.input, "alpha beta gamma");
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)
            ),
            Action::Edited
        );
        assert_eq!(app.input, "alpha beta");
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL)
            ),
            Action::Edited
        );
        assert_eq!(app.input, "alpha beta gamma");
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Char('z'), ctrl_shift)),
            Action::Edited
        );
        assert_eq!(app.input, "alpha beta");
    }

    /// A shortcut the user gave to another action does that action.
    ///
    /// The file is the user's: `Ctrl+U` bound to the word deletion
    /// deletes the word and empties nothing, and the shortcut the user
    /// gave away does nothing at all.
    #[test]
    fn a_rebound_shortcut_does_what_the_file_says() {
        let mut app = app_with("one two three");
        app.settings
            .bindings
            .bind(Shortcut::CtrlU, Binding::DeleteWord);
        let key = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the word is gone, not the field");

        // And the shortcut the user gave away does nothing.
        let mut app = app_with("one two three");
        app.settings.bindings.unbind(Shortcut::CtrlW);
        let key = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::None);
        assert_eq!(app.input, "one two three", "the field is as it was");
    }

    /// The terminal's spelling of a shortcut is read in either case.
    ///
    /// A terminal that holds Shift with Control sends the upper-case
    /// letter, and a user who meant `Ctrl+W` did not mean
    /// `Ctrl+Shift+W`.
    #[test]
    fn the_terminals_spelling_of_a_shortcut_is_read_in_either_case() {
        assert_eq!(
            shortcut_of(KeyCode::Char('w'), KeyModifiers::CONTROL),
            Some(Shortcut::CtrlW)
        );
        assert_eq!(
            shortcut_of(KeyCode::Char('W'), KeyModifiers::CONTROL),
            Some(Shortcut::CtrlW)
        );
        // And the two spellings of the word deletion are one key.
        assert_eq!(
            shortcut_of(KeyCode::Char('h'), KeyModifiers::CONTROL),
            Some(Shortcut::CtrlBackspace)
        );
        assert_eq!(
            shortcut_of(KeyCode::Backspace, KeyModifiers::CONTROL),
            Some(Shortcut::CtrlBackspace)
        );
        // A key that is not one of the launcher's shortcuts names none.
        assert_eq!(shortcut_of(KeyCode::Char('c'), KeyModifiers::CONTROL), None);
        assert_eq!(shortcut_of(KeyCode::Char('w'), KeyModifiers::NONE), None);
    }

    /// The five shortcuts the tabs brought with them are named, and the
    /// spellings that were there before still name what they named.
    ///
    /// The Alt is what tells the words from the tabs: the Control alone on
    /// the arrows steps the strip and the Control with the Alt walks the
    /// caret by words, and the Control alone on the Delete takes the word
    /// after the caret while the Control with the Alt closes the tab. The
    /// plain keys are not shortcuts at all: a plain Tab finishes a word and
    /// a plain arrow is the platform's own.
    #[test]
    fn the_tabs_shortcuts_are_named_and_the_old_spellings_still_are() {
        let ctrl_alt = KeyModifiers::CONTROL.union(KeyModifiers::ALT);
        assert_eq!(
            shortcut_of(KeyCode::Tab, KeyModifiers::CONTROL),
            Some(Shortcut::CtrlTab)
        );
        assert_eq!(
            shortcut_of(KeyCode::Left, ctrl_alt),
            Some(Shortcut::CtrlAltLeft)
        );
        assert_eq!(
            shortcut_of(KeyCode::Right, ctrl_alt),
            Some(Shortcut::CtrlAltRight)
        );
        assert_eq!(
            shortcut_of(KeyCode::Char('n'), KeyModifiers::CONTROL),
            Some(Shortcut::CtrlN)
        );
        assert_eq!(
            shortcut_of(KeyCode::Char('N'), KeyModifiers::CONTROL),
            Some(Shortcut::CtrlN)
        );
        assert_eq!(
            shortcut_of(KeyCode::Delete, ctrl_alt),
            Some(Shortcut::CtrlAltDelete)
        );

        // And the spellings that were there before are untouched.
        assert_eq!(
            shortcut_of(KeyCode::Left, KeyModifiers::CONTROL),
            Some(Shortcut::CtrlLeft)
        );
        assert_eq!(
            shortcut_of(KeyCode::Right, KeyModifiers::CONTROL),
            Some(Shortcut::CtrlRight)
        );
        assert_eq!(
            shortcut_of(KeyCode::Delete, KeyModifiers::CONTROL),
            Some(Shortcut::CtrlDelete)
        );
        assert_eq!(shortcut_of(KeyCode::Tab, KeyModifiers::NONE), None);
        assert_eq!(shortcut_of(KeyCode::Left, KeyModifiers::ALT), None);
        assert_eq!(shortcut_of(KeyCode::Char('n'), KeyModifiers::NONE), None);
    }

    /// The terminal names every shortcut the window names, and the star's
    /// key was the one it did not.
    ///
    /// The two faces translate keys separately — the window a `Key` from
    /// its own decoder, the terminal a `KeyCode` and its modifiers — and
    /// the same physical key has to do the same thing on both. `Ctrl+D` was
    /// in the window's table and not in this one, so the star answered on
    /// the window and did nothing in the terminal.
    #[test]
    fn the_terminal_names_every_shortcut_the_window_names() {
        let ctrl = KeyModifiers::CONTROL;
        let both = KeyModifiers::CONTROL.union(KeyModifiers::ALT);
        // Each spelling the window's table has, and the terminal's key for
        // it: the console's records and the terminal's bytes both arrive as
        // these.
        let named = [
            (KeyCode::Char('w'), ctrl, Shortcut::CtrlW),
            (KeyCode::Backspace, ctrl, Shortcut::CtrlBackspace),
            (KeyCode::Char('h'), ctrl, Shortcut::CtrlBackspace),
            (KeyCode::Delete, ctrl, Shortcut::CtrlDelete),
            (KeyCode::Char('u'), ctrl, Shortcut::CtrlU),
            (KeyCode::Char('a'), ctrl, Shortcut::CtrlA),
            (KeyCode::Char('e'), ctrl, Shortcut::CtrlE),
            (KeyCode::Left, ctrl, Shortcut::CtrlLeft),
            (KeyCode::Right, ctrl, Shortcut::CtrlRight),
            (KeyCode::Left, both, Shortcut::CtrlAltLeft),
            (KeyCode::Right, both, Shortcut::CtrlAltRight),
            (KeyCode::Up, ctrl, Shortcut::CtrlUp),
            (KeyCode::Down, ctrl, Shortcut::CtrlDown),
            (KeyCode::PageUp, ctrl, Shortcut::CtrlPageUp),
            (KeyCode::PageDown, ctrl, Shortcut::CtrlPageDown),
            (KeyCode::Tab, ctrl, Shortcut::CtrlTab),
            (KeyCode::Char('n'), ctrl, Shortcut::CtrlN),
            (KeyCode::Delete, both, Shortcut::CtrlAltDelete),
            // The one that was missing: the star.
            (KeyCode::Char('d'), ctrl, Shortcut::CtrlD),
            (KeyCode::Char('D'), ctrl, Shortcut::CtrlD),
        ];
        let mut answered: Vec<Shortcut> = Vec::new();
        for (code, modifiers, shortcut) in named {
            assert_eq!(
                shortcut_of(code, modifiers),
                Some(shortcut),
                "{code:?} with {modifiers:?} is {shortcut:?}"
            );
            if !answered.contains(&shortcut) {
                answered.push(shortcut);
            }
        }
        // Every shortcut the vocabulary has is named by this face: one that
        // is not is a key the window answers and the terminal does not.
        let missing: Vec<Shortcut> = Shortcut::ALL
            .iter()
            .copied()
            .filter(|shortcut| !answered.contains(shortcut))
            .collect();
        assert!(
            missing.is_empty(),
            "the terminal names every one: {missing:?}"
        );
    }

    /// The key event the star's test uses is the one a terminal really
    /// sends: `0x04` through the decoder is the Control of the `d`.
    ///
    /// The shortcut's translation is only as good as the key it is handed,
    /// and a terminal has no `Ctrl+D` key — it has one byte, and the
    /// decoder says it. This pins the two together.
    #[test]
    fn the_star_key_is_the_byte_a_terminal_sends() {
        let decoded = term::decode(b"\x04", false);
        let term::Decoded::Key(key, 1) = decoded else {
            panic!("0x04 is one key: {decoded:?}");
        };
        assert_eq!(key.code, KeyCode::Char('d'));
        assert_eq!(key.modifiers, KeyModifiers::CONTROL);
        assert_eq!(shortcut_of(key.code, key.modifiers), Some(Shortcut::CtrlD));
        // And the console's spelling of the same key is the same answer.
        let held = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(
            handle_key(&mut app_with("maintenance"), held),
            Action::None,
            "the star neither edits nor asks the daemon again"
        );
    }

    /// The star's key actually stars the selected row through the terminal:
    /// the translation is worth nothing if what it names does not run.
    #[test]
    fn the_star_key_stars_in_the_terminal_too() {
        let mut app = app_with("maintenance");
        assert!(!app.results.is_empty(), "the fixture has a row to star");
        let starred = app.results[app.selected].clone();
        // The byte a terminal sends for `Ctrl+D`: the decoder says it as the
        // Control of the `d`, which is what this key event is.
        let key = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::None);
        assert!(
            app.stars.contains(&starred),
            "the row is starred: {starred}"
        );
        // The same key takes it away again.
        assert_eq!(handle_key(&mut app, key), Action::None);
        assert!(!app.stars.contains(&starred), "and the star is gone");
    }

    /// The words are on the Alt of the arrows and the tabs on the Control
    /// alone: the caret walks by words where it walked before, and the
    /// Control that walked it steps the strip now.
    #[test]
    fn ctrl_alt_walks_the_caret_by_words_and_ctrl_steps_the_tabs() {
        let mut app = app_with("one two three");
        app.settings.tab_keep_query = false;
        app.tabs = Tabs::of([Tab::of("all"), Tab::with("pdf", "ext:pdf")]);
        app.caret = 8;
        let words = KeyModifiers::CONTROL.union(KeyModifiers::ALT);
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Left, words)),
            Action::Moved
        );
        assert_eq!(app.caret, 4, "the caret is at the start of the word");
        assert_eq!(app.tabs.active(), 0, "and the strip did not move");

        // The Control alone steps the strip, and the caret stays where it is.
        let next = KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, next), Action::Edited);
        assert_eq!(app.tabs.active(), 1, "the next tab is the active one");
        assert_eq!(app.caret, 4, "and the caret did not move");
        let previous = KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, previous), Action::Edited);
        assert_eq!(app.tabs.active(), 0, "and back again");
        assert_eq!(app.caret, 4, "the caret is still where the word left it");

        // The walk goes on where it was.
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Right, words)),
            Action::Moved
        );
        assert_eq!(app.caret, 7, "the caret is at the end of the word");
    }

    /// `Alt+W` is the word deletion it has always been.
    ///
    /// The bindings' vocabulary is the launcher's own set of shortcuts
    /// and `Alt+W` is not in it, so this one does not follow the file:
    /// the user's `Ctrl+W` does.
    #[test]
    fn alt_w_is_the_word_deletion_it_has_always_been() {
        let mut app = app_with("one two three");
        let key = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::ALT);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the word before the caret is gone");

        // And the file cannot take it away: it cannot name it.
        let mut app = app_with("one two three");
        app.settings.bindings.unbind(Shortcut::CtrlW);
        let key = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::ALT);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the word is still gone");
    }

    /// A shortcut with nothing bound to it does nothing and asks the
    /// daemon nothing.
    ///
    /// The key is the user's, and a key that does nothing and says
    /// nothing is a key the user presses again: the daemon is not asked
    /// a question the key did not ask.
    #[test]
    fn a_shortcut_with_nothing_bound_to_it_asks_nothing() {
        let recorder = Recorder::default();
        let mut app = App::with_source(Box::new(recorder.clone()), "C:\\".to_string());
        app.insert('a');
        app.search();
        let asked = recorder.asked().len();

        app.settings.bindings.unbind(Shortcut::CtrlU);
        let key = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(press(&mut app, key), Action::None);
        assert_eq!(app.input, "a", "the field is as it was");
        assert_eq!(
            recorder.asked().len(),
            asked,
            "the daemon was asked nothing"
        );
    }

    /// One key, the way the session applies it.
    ///
    /// An edit asks the daemon again and anything else does not, which
    /// is the rule the session's own loop follows.
    fn press(app: &mut App, key: KeyEvent) -> Action {
        let action = handle_key(app, key);
        if action == Action::Edited {
            app.search();
        }
        action
    }

    #[test]
    fn caret_movement_is_clamped_to_the_query() {
        let mut app = app_new();
        for c in "rs".chars() {
            app.insert(c);
        }
        app.caret = 0;
        app.caret = app.caret.saturating_sub(1);
        assert_eq!(app.caret, 0);
        app.caret = (app.caret + 1).min(app.input_len());
        app.caret = (app.caret + 1).min(app.input_len());
        assert_eq!(app.caret, 2);
    }

    #[test]
    fn the_selection_stays_on_a_real_entry() {
        let mut app = app_with("main");
        app.selected = 99;
        app.page = 10;
        app.clamp_selection();
        assert_eq!(app.selected, app.results.len() - 1);
        assert!(app.top + app.page > app.selected);
    }

    #[test]
    fn the_viewport_follows_the_selection() {
        let mut app = app_with("main");
        app.page = 1;
        app.selected = 1;
        app.clamp_selection();
        assert_eq!(app.top, 1);
        app.selected = 0;
        app.clamp_selection();
        assert_eq!(app.top, 0);
    }

    #[test]
    fn parent_of_splits_on_the_last_separator() {
        assert_eq!(parent_of("C:\\Users\\dana\\notes.txt"), "C:\\Users\\dana");
        assert_eq!(parent_of("notes.txt"), "notes.txt");
        assert_eq!(parent_of("C:\\"), "C:");
    }

    #[test]
    fn home_collapses_to_a_tilde_at_a_path_boundary() {
        let home = "C:\\Users\\dana";
        assert_eq!(shorten_home_within(home, home), "~");
        assert_eq!(
            shorten_home_within("C:\\Users\\dana\\Documents", home),
            "~\\Documents"
        );
        assert_eq!(
            shorten_home_within("C:\\Users\\dana\\Developer\\Tools\\Search", home),
            "~\\Developer\\Tools\\Search"
        );
    }

    #[test]
    fn home_shortening_respects_the_separator_boundary() {
        let home = "C:\\Users\\dana";
        // A longer sibling directory is a different path, not a suffix of home.
        assert_eq!(
            shorten_home_within("C:\\Users\\dana2\\Notes", home),
            "C:\\Users\\dana2\\Notes"
        );
        assert_eq!(
            shorten_home_within("C:\\Windows\\System32", home),
            "C:\\Windows\\System32"
        );
    }

    /// The terminal is the unix face, and the home there ends in `/`: a
    /// shortening that only knew a backslash shortened nothing on the
    /// machine the terminal interface is for.
    #[test]
    fn home_collapses_to_a_tilde_on_unix_too() {
        let home = "/home/dana";
        assert_eq!(shorten_home_within(home, home), "~");
        assert_eq!(
            shorten_home_within("/home/dana/Documents/notes.txt", home),
            "~/Documents/notes.txt"
        );
        // The same boundary rule, on the separator the unix paths carry.
        assert_eq!(
            shorten_home_within("/home/dana2/Notes", home),
            "/home/dana2/Notes"
        );
        assert_eq!(
            shorten_home_within("/var/log/syslog", home),
            "/var/log/syslog"
        );
        // A home spelled with its trailing separator is the same home.
        assert_eq!(shorten_home_within("/home/dana/x", "/home/dana/"), "~/x");
    }

    #[test]
    fn elide_tail_keeps_the_end_of_a_long_path() {
        assert_eq!(elide_tail("C:\\short", 20), "C:\\short");
        assert_eq!(elide_tail("C:\\short", 6), "…short");
        assert_eq!(elide_tail("abcdefghij", 4), "…hij");
        assert_eq!(elide_tail("abc", 0), "");
        assert_eq!(elide_tail("abc", 1), "…");
    }

    #[test]
    fn display_width_ignores_colour_escapes() {
        assert_eq!(display_width("ab"), 2);
        assert_eq!(display_width("\x1b[32m12\x1b[0m ms"), 5);
    }

    #[test]
    fn the_sparkline_scales_a_slow_sample_against_the_fast_ones() {
        let mut app = app_new();
        // `app_new` already recorded the cold `first`; these are the window.
        app.meter.record(100);
        app.meter.record(100);
        app.meter.record(100_000);
        app.meter.record(100);
        // Fewer samples than width: the chart is right-aligned with spaces.
        let chart = app.meter.sparkline(8);
        let bars: String = chart.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(bars.chars().count(), 4);
        assert_eq!(bars.chars().nth(2), Some('█'), "the outlier fills the bar");
        assert_ne!(bars.chars().next(), Some('█'));
        assert_eq!(app.meter.sparkline(0), "");
    }

    #[test]
    fn the_prompt_keeps_the_query_and_the_timing_on_one_line() {
        let app = app_with("ext:rs");
        let rows = app.field_rows(60, &"3.5 ms".with(app.palette.good).to_string(), 3);
        assert_eq!(rows.len(), 1, "a query that fits keeps its one row");
        let line = &rows[0];
        assert_eq!(display_width(line), 60);
        let visible = strip_ansi(line);
        assert!(visible.contains("ext:rs"), "{visible:?}");
        // The timing is styled, so it arrives wrapped in escapes; what matters
        // is that it lands flush right once they are removed.
        assert!(visible.ends_with("3.5 ms"), "{visible:?}");
    }

    /// A query too long for one row wraps onto the next, and the first row
    /// keeps the **head** of the query.
    ///
    /// The field used to scroll its text sideways to keep the caret on the
    /// line, so a long query showed its tail and hid its start. It grows by
    /// whole rows now, and the start is what a reader looks for first.
    #[test]
    fn a_long_query_wraps_onto_a_second_row_and_keeps_its_head() {
        let mut app = app_new();
        for _ in 0..40 {
            app.insert('x');
        }
        let rows = app.field_rows(30, "", 4);
        // Twenty-seven cells of text a row (the prompt and the caret's own
        // cell are not text), and forty characters are two rows.
        assert_eq!(
            rows.len(),
            2,
            "thirty cells hold a query of forty in two rows"
        );
        for row in &rows {
            assert!(
                display_width(row) <= 30,
                "a row never exceeds the terminal width: {row:?}"
            );
        }
        let first = strip_ansi(&rows[0]);
        let second = strip_ansi(&rows[1]);
        assert!(
            first.starts_with("❯ "),
            "the prompt is on the first row: {first:?}"
        );
        // The first row is the head: the prompt, then the first cells of the
        // query — twenty-five, which is the twenty-seven the row has less
        // the character the caret's own cell would need. The caret is on the
        // second row, so the first row has no bar.
        assert_eq!(
            first.chars().filter(|c| *c == 'x').count(),
            25,
            "the first row is the head of the query: {first:?}"
        );
        assert!(
            second.starts_with("  "),
            "a wrapped row lines up under the query: {second:?}"
        );
        assert_eq!(
            second.chars().filter(|c| *c == 'x').count(),
            15,
            "and the rest of it is on the second row: {second:?}"
        );
        assert!(second.ends_with('▌'), "with the caret after it: {second:?}");
        assert_eq!(
            display_width(&rows[0]),
            2 + 25,
            "the first row is the prompt and its text"
        );
        assert_eq!(
            display_width(&rows[1]),
            2 + 15 + 1,
            "the second is its text and the caret"
        );
        for row in &rows {
            assert!(
                display_width(row) <= 30,
                "and no row is wider than the terminal: {row:?}"
            );
        }
    }

    /// The wrap is on cells, not on characters: a wide character takes two.
    #[test]
    fn the_wrap_counts_cells_and_not_characters() {
        let chars: Vec<char> = "漢字漢字漢字".chars().collect();
        let rows = wrap_cells(&chars, 5);
        assert_eq!(
            rows,
            vec![
                Band { start: 0, len: 2 },
                Band { start: 2, len: 2 },
                Band { start: 4, len: 2 }
            ]
        );
        // A five-cell row holds four cells of text and leaves the caret's
        // own cell: two ideographs, since a third would be six. A count in
        // characters would have put four on the row and drawn eight cells.
        for row in &rows {
            let text: usize = chars[row.start..row.end()]
                .iter()
                .map(|c| cell_width(*c))
                .sum();
            assert_eq!(text, 4, "a row of two ideographs is four cells");
        }
        // A combining mark takes none, so it stays with the letter it marks:
        // each `e` and the mark over it are two characters and one cell, and
        // a two-cell row holds one of them and the caret's cell.
        let chars: Vec<char> = "e\u{0301}e\u{0301}e\u{0301}".chars().collect();
        let rows = wrap_cells(&chars, 2);
        // One cell, and the row of two cells has a cell for it and then a
        // cell for the caret: two letters each are the three-cell row's cut.
        assert_eq!(
            rows,
            vec![Band { start: 0, len: 1 }, Band { start: 1, len: 5 }]
        );
        for row in &rows {
            let text: String = chars[row.start..row.end()].iter().collect();
            assert!(
                cells(&text) <= 2,
                "a row of letters and marks fits its row: {text:?}"
            );
        }
        assert!(
            "e\u{0301}".chars().count() == 2 && cells("e\u{0301}") == 1,
            "a letter and the mark over it are two characters and one cell"
        );
    }

    /// The wrap breaks at a word boundary when one is before the row's end,
    /// and inside a word only when the word is longer than a row.
    #[test]
    fn the_wrap_breaks_at_a_word_and_splits_only_a_word_that_is_too_long() {
        let chars: Vec<char> = "alpha beta gamma".chars().collect();
        let rows = wrap_cells(&chars, 9);
        // Nine cells take "alpha bet", and "bet" is inside a word: the row
        // stops after the space it holds, at "alpha ", and the next word is
        // whole. A break at the row's own end would have split "beta".
        assert_eq!(
            rows,
            vec![
                Band { start: 0, len: 6 },
                Band { start: 6, len: 5 },
                Band { start: 11, len: 5 },
            ]
        );
        // Each word is one row and no row carries half a word.
        assert_eq!(
            "alpha beta gamma"
                .chars()
                .take(rows[0].end())
                .collect::<String>(),
            "alpha "
        );
        assert_eq!(
            "alpha beta gamma"
                .chars()
                .skip(rows[0].end())
                .collect::<String>(),
            "beta gamma"
        );

        // A word longer than the row is cut where the row ends — there is no
        // boundary to find, and a five-cell row holds four characters and
        // leaves the caret's cell.
        let chars: Vec<char> = "abcdefghijkl".chars().collect();
        let rows = wrap_cells(&chars, 5);
        assert_eq!(
            rows,
            vec![
                Band { start: 0, len: 4 },
                Band { start: 4, len: 4 },
                Band { start: 8, len: 4 },
            ]
        );
    }

    /// The ranges tile the field exactly: no character on two rows, and
    /// none dropped between them.
    #[test]
    fn the_wrap_covers_every_character_once() {
        for text in [
            "",
            "a",
            "alpha beta gamma delta",
            "a  b   c",
            "donaudampfschifffahrtsgesellschaft",
        ] {
            let chars: Vec<char> = text.chars().collect();
            for width in 1..12 {
                let rows = wrap_cells(&chars, width);
                let rebuilt: String = rows
                    .iter()
                    .flat_map(|row| chars[row.start..row.end()].iter().copied())
                    .collect();
                assert_eq!(rebuilt, text, "width {width}: {}", rows.len());
                let mut at = 0;
                for row in &rows {
                    assert_eq!(row.start, at, "width {width}: the rows are contiguous");
                    assert!(
                        row.len > 0 || chars.is_empty(),
                        "width {width}: a non-empty field's row holds a character"
                    );
                    // No row of text is wider than the row it is drawn on:
                    // the caret's cell sits inside the room the text did not
                    // take, and the text never runs past the terminal.
                    let held: usize = chars[row.start..row.end()]
                        .iter()
                        .map(|c| cell_width(*c))
                        .sum();
                    assert!(
                        held <= width,
                        "width {width}: a row of {held} cells overflows its {width}"
                    );
                    at = row.end();
                }
                assert_eq!(at, chars.len(), "width {width}: the rows reach the end");
            }
        }
        // An empty field is one empty row, so its caret has a row to be on.
        assert_eq!(wrap_cells(&[], 10), vec![Band { start: 0, len: 0 }]);
    }

    /// The caret is on the row the wrap puts it on, and the field scrolls
    /// **down** — it drops leading rows — only when the caret's row would
    /// fall below the rows the frame gives it.
    #[test]
    fn the_caret_is_on_the_row_the_wrap_puts_it_on_and_the_field_scrolls_down() {
        let mut app = app_new();
        for _ in 0..60 {
            app.insert('x');
        }
        // Sixty characters, and a fifteen-cell row holds eleven of them
        // (twelve less the caret's cell): the text wraps onto six rows.
        let chars: Vec<char> = app.input.chars().collect();
        let wrapped = wrap_cells(&chars, 11);
        assert_eq!(wrapped.len(), 6, "sixty characters, eleven cells a row");
        let caret = app.caret;
        let row = row_of(&wrapped, caret);
        assert_eq!(
            row,
            wrapped.len() - 1,
            "the caret is at the end of the text"
        );

        // With four rows of room the frame keeps the last four and the
        // caret is on the last of them.
        let rows = app.field_rows(15, "", 4);
        assert_eq!(rows.len(), 4);
        let last = strip_ansi(rows.last().expect("a row"));
        assert!(
            last.ends_with('▌'),
            "the caret is drawn on the last row: {last:?}"
        );

        // Move the caret to the first row and the field scrolls back up:
        // the window is anchored to the caret and not to the end.
        app.caret = 0;
        let rows = app.field_rows(15, "", 4);
        let first = strip_ansi(&rows[0]);
        assert!(
            first.starts_with("❯ "),
            "the field is back at its head: {first:?}"
        );
        assert!(
            first.matches('▌').count() == 1,
            "and the caret is on the first row: {first:?}"
        );

        // With room for every row nothing is dropped at all, and the box is
        // then a ceiling rather than a target.
        let rows = app.field_rows(15, "", 60);
        assert_eq!(rows.len(), wrapped.len(), "every row is drawn when it fits");
        let rows = app.field_rows(15, "", 6);
        assert_eq!(
            rows.len(),
            wrapped.len().min(6),
            "and never more than the box"
        );
    }

    /// The list loses exactly the rows the field took: `page` shrinks by
    /// the number of extra rows, and the rule moves down with the field.
    #[test]
    fn the_list_loses_exactly_the_rows_the_field_took() {
        let mut app = app_with("maintenance");
        let rows = screen_at(&mut app, 60, 20);
        let page = app.page;
        assert_eq!(
            rows.iter().map(|(r, _)| *r).collect::<Vec<_>>(),
            (1..=20).collect::<Vec<_>>(),
            "a field of one row paints the whole terminal"
        );
        assert!(strip_ansi(&rows[1].1).starts_with('❯'), "{:?}", rows[1].1);
        assert_eq!(app.list_row, 3, "one row of field, and then the rule");
        assert_eq!(
            app.page,
            20 - 4,
            "four rows are header, field, rule, footer"
        );

        // A query that needs several rows at this width: the field takes
        // the extra ones, the list loses exactly them, and the rule is
        // below the field.
        // A row of sixty cells holds fifty-seven of these, so the query
        // the field is given here is longer than a row and draws on two:
        // the field grows and the list loses what it took.
        app.input = "a long query that will not fit on one row of sixty cells at all".into();
        app.caret = app.input_len();
        let mut screen = Screen::default();
        screen.apply(&rows);
        screen.apply(&frame(&mut app, 60, 20));
        let rows = screen.rows();
        assert_eq!(rows.len(), 20, "the frame still covers the terminal");
        let body: Vec<String> = rows.iter().map(|(_, t)| strip_ansi(t)).collect();
        let rule = body
            .iter()
            .position(|t| t.starts_with('─') && t.trim_matches('─').is_empty())
            .expect("the rule is drawn");
        assert!(
            rule > 2,
            "the rule is below a field of several rows: {rule}"
        );
        let field_rows = rule - 1;
        assert!(field_rows > 1, "the field grew: {field_rows} rows");
        assert_eq!(app.list_row, rule + 1, "the list starts under the rule");
        assert_eq!(
            app.page,
            page - (field_rows - 1),
            "the list lost exactly the extra rows the field took"
        );
        // Every row under the rule is one of the list's, and the last of
        // them is the footer: the room the list has is what the frame
        // leaves it.
        assert_eq!(
            body.len() - rule - 2,
            app.page,
            "and the rows between the rule and the footer are the list's room"
        );
        // Every row of the frame is inside the terminal.
        assert!(body.iter().all(|t| display_width(t) <= 60), "{body:?}");
    }

    /// A short query draws the same one row it always did.
    #[test]
    fn a_short_query_draws_the_same_one_row_as_before() {
        let app = app_with("ext:rs");
        let rows = app.field_rows(60, &"3.5 ms".with(app.palette.good).to_string(), 5);
        assert_eq!(rows.len(), 1, "one row, as before");
        let line = &rows[0];
        assert_eq!(display_width(line), 60, "the row is the terminal's width");
        let visible = strip_ansi(line);
        // The prompt, the query the user typed, the caret bar after it, the
        // padding that puts the timing flush right, and the timing: the
        // row is byte for byte the one the one-line field drew.
        let expected = format!("❯ ext:rs\u{258c}{}3.5 ms", " ".repeat(45));
        assert_eq!(
            visible,
            expected,
            "the prompt, the caret, the query and the timing flush right: {visible:?} width {}",
            display_width(&expected)
        );
        // Flush right: the timing's last cell is the row's last cell.
        assert_eq!(
            display_width(&visible[..visible.find("3.5 ms").expect("the timing is there")]) + 6,
            display_width(&visible),
            "the timing lands flush right: {visible:?}"
        );
        assert_eq!(
            display_width(&visible),
            60,
            "and the timing ends at the row's last cell"
        );
    }

    /// The smallest terminal still draws a frame, and a field of many rows
    /// on it degrades instead of overflowing.
    #[test]
    fn the_smallest_terminal_draws_a_field_of_a_many_row_query() {
        let mut app = app_new();
        for _ in 0..400 {
            app.insert('x');
        }
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, MIN_WIDTH as u16, MIN_HEIGHT as u16));
        let rows = screen.rows();
        assert_eq!(
            rows.iter().map(|(r, _)| *r).collect::<Vec<_>>(),
            (1..=MIN_HEIGHT as u16).collect::<Vec<_>>(),
            "every row of the smallest terminal is painted once"
        );
        for (_, text) in &rows {
            assert!(
                display_width(text) <= MIN_WIDTH,
                "no row is wider than the terminal: {text:?}"
            );
        }
        assert!(app.page >= 1, "the list keeps a row of its own");
        // The field never takes every row: the list and the footer keep
        // theirs, and the frame is not taller than the terminal.
        let body: Vec<String> = rows.iter().map(|(_, t)| strip_ansi(t)).collect();
        let rule = body
            .iter()
            .position(|t| t.starts_with('─') && t.trim_matches('─').is_empty())
            .expect("the rule is drawn");
        assert!(
            rule < MIN_HEIGHT - 1,
            "the field leaves rows below it: {rule}"
        );
    }

    /// The field's ceiling is a quarter of the frame, and never a row less
    /// than the one it has always had.
    #[test]
    fn the_field_grows_to_a_quarter_of_the_frame() {
        assert_eq!(App::field_box(MIN_HEIGHT), 2);
        assert_eq!(App::field_box(20), 5);
        assert_eq!(App::field_box(40), 10);
        // A terminal too short to quarter leaves the list two rows, and the
        // field still keeps its one.
        assert_eq!(App::field_box(3), 1);
        assert_eq!(App::field_box(1), 1);
    }

    /// The field selects with shift, replaces what is selected when the
    /// user types, and copies it on `Ctrl+Shift+C`.
    #[test]
    fn the_field_selects_and_replaces() {
        let mut app = app_new();
        for c in "invoice".chars() {
            app.insert(c);
        }
        app.extend_left();
        app.extend_left();
        assert_eq!(app.selected().as_deref(), Some("ce"));
        app.extend_home();
        assert_eq!(app.selected().as_deref(), Some("invoice"));

        // A plain move drops the selection; the shift one makes it.
        app.caret = 2;
        app.clear_selection();
        app.extend_right();
        assert_eq!(app.selected().as_deref(), Some("v"));

        // Typing over it replaces it.
        app.insert('x');
        assert_eq!(app.input, "inxoice");
        assert_eq!(app.selected(), None);
    }

    /// The text after the caret is drawn as far as the line holds it.
    ///
    /// This is the bug the arrows showed: with the caret twenty characters
    /// inside a forty-character query, the line used to end one character
    /// after the caret, and everything past it vanished as if deleted.
    #[test]
    fn the_text_after_the_caret_is_shown() {
        let mut app = app_new();
        for _ in 0..40 {
            app.insert('x');
        }
        app.caret = 5;
        let rows = app.field_rows(30, &"2.0 ms".with(app.palette.good).to_string(), 4);
        let visible = strip_ansi(&rows[0]);
        let shown = visible.chars().filter(|c| *c == 'x').count();
        assert!(
            shown >= 15,
            "the line holds the query around the caret, and a single character after it is not the query: {visible:?}"
        );
        // Every row the text is wrapped on leaves the caret's cell free
        // where it is drawn, so no row is wider than the terminal.
        assert!(
            rows.iter().all(|row| display_width(row) <= 30),
            "and never more than the width"
        );
        // The caret is on the row the wrap put it on, and the rows after it
        // carry the rest of the text.
        let total: usize = rows
            .iter()
            .flat_map(|row| strip_ansi(row).chars().collect::<Vec<_>>())
            .filter(|c| *c == 'x')
            .count();
        assert_eq!(total, 40, "every character of the query is drawn: {total}");
    }

    /// Walk a rendered frame and pair every painted row with the text a user sees.
    ///
    /// The terminal backend writes each row as a cursor move, a clear and the
    /// styled text, so the cursor moves are the row boundaries and everything
    /// else is either styling to strip or payload to keep.
    fn parse_frame(raw: &str) -> Vec<(u16, String)> {
        let mut rows: Vec<(u16, String)> = Vec::new();
        let mut chars = raw.chars();
        let mut text = String::new();
        let mut row: Option<u16> = None;

        while let Some(c) = chars.next() {
            if c != '\x1b' {
                text.push(c);
                continue;
            }
            // Every sequence emitted here is CSI: ESC '[' parameters final-byte.
            let _bracket = chars.next();
            let mut params = String::new();
            let mut final_byte = '\0';
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    final_byte = c;
                    break;
                }
                params.push(c);
            }
            if final_byte == 'H' {
                if let Some(previous) = row.replace(
                    params
                        .split(';')
                        .next()
                        .and_then(|r| r.parse().ok())
                        .unwrap_or(0),
                ) {
                    rows.push((previous, strip_ansi(&text)));
                }
                text.clear();
            }
        }
        if let Some(previous) = row {
            rows.push((previous, strip_ansi(&text)));
        }
        rows
    }

    /// The whole screen after one frame at a fixed size.
    ///
    /// A frame writes only its difference from the one before it, so a
    /// frame identical to the last writes nothing at all — a test that
    /// reads one frame to ask what is on the screen gets the delta. This
    /// is the accumulation: a fresh screen, then one frame's delta
    /// applied to it.
    fn screen_at(app: &mut App, width: u16, height: u16) -> Vec<(u16, String)> {
        let mut screen = Screen::default();
        screen.apply(&frame(app, width, height));
        screen.rows()
    }

    /// Render a frame at a fixed size and return its rows.
    fn frame(app: &mut App, width: u16, height: u16) -> Vec<(u16, String)> {
        let mut buf: Vec<u8> = Vec::new();
        app.draw(&mut buf, (width, height)).expect("draw");
        parse_frame(&String::from_utf8(buf).expect("utf-8"))
    }

    /// What a run of frames leaves on screen.
    ///
    /// [`frame`] returns what a frame *wrote*, which since the diff renderer
    /// is only its difference from the last one. The question worth asking
    /// about stale rows is what the user is left looking at, so a test that
    /// cares accumulates the deltas instead of reading one of them.
    #[derive(Default)]
    struct Screen(Vec<(u16, String)>);

    impl Screen {
        fn apply(&mut self, delta: &[(u16, String)]) {
            for (row, text) in delta {
                match self.0.binary_search_by_key(row, |(r, _)| *r) {
                    Ok(i) => self.0[i] = (*row, text.clone()),
                    Err(i) => self.0.insert(i, (*row, text.clone())),
                }
            }
        }

        fn rows(&self) -> Vec<(u16, String)> {
            self.0.clone()
        }
    }

    #[test]
    fn a_frame_paints_every_row_it_owns() {
        let mut app = app_with("maintenance");
        let rows = frame(&mut app, 100, 10);
        assert_eq!(
            rows.iter().map(|(r, _)| *r).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            "the list and footer must cover the whole terminal"
        );

        assert!(rows[0].1.contains("zen-rs"), "{}", rows[0].1);
        assert!(rows[0].1.contains("4 files and folders"), "{}", rows[0].1);
        assert!(rows[1].1.starts_with('❯'), "{}", rows[1].1);
        assert!(rows[1].1.contains("maintenance"), "{}", rows[1].1);
        assert_eq!(rows[2].1, "─".repeat(100), "the rule spans the width");
        assert!(rows[3].1.contains("maintenance.rs"), "{}", rows[3].1);
        assert!(rows[9].1.contains("p50"), "{}", rows[9].1);
    }

    /// The count survives a narrow terminal.
    ///
    /// The count is the truth about the question and the chart is the
    /// history of it: when the two do not fit, the history shrinks and
    /// the count stays. The percentiles are the history too, and they go
    /// when they do not fit beside the count — their width is the width
    /// of the times they carry, and a count that survived on a fast
    /// machine was gone on a slow one.
    #[test]
    fn the_footer_keeps_the_number_when_the_prose_no_longer_fits() {
        let mut app = app_with("maintenance");
        // The meter is the speed of the machine that ran the test, and the
        // width of the statistics is the width of the times it carries:
        // the test says what the layout does and not how fast the machine
        // that ran it was.
        app.meter = LatencyMeter::new();
        app.meter.record(5);
        app.meter.record(5);
        // Wide enough for the full layout: the count, the chart and the
        // percentiles.
        let wide = strip_ansi(&app.footer_line(120));
        assert!(wide.contains("result"), "{wide}");
        assert!(wide.contains("p50"), "{wide}");

        // The count is the truth about the question and the chart is the
        // history of it: when the two do not fit, the history shrinks and
        // the count stays.
        let narrow = strip_ansi(&app.footer_line(60));
        assert!(narrow.contains("result"), "{narrow}");
        assert!(narrow.contains("p50"), "{narrow}");

        // And when there is no room for the chart at all, the chart is
        // what goes.
        let tight = strip_ansi(&app.footer_line(50));
        assert!(tight.contains("result"), "{tight}");
        assert!(!tight.contains('▁'), "the chart is gone: {tight}");
    }

    /// The count survives statistics too wide to fit beside it.
    ///
    /// The statistics carry the times the machine took, and their width is
    /// the width of those times: on a fast machine they are narrow and fit
    /// beside the count, on a slow one they are wide and did not — and the
    /// count was the thing that went. The count is the truth about the
    /// question and the percentiles are the history of it, so the history
    /// goes first.
    #[test]
    fn the_count_survives_statistics_too_wide_to_fit() {
        let mut app = app_with("maintenance");
        app.meter = LatencyMeter::new();
        // A slow machine: the statistics are wide enough not to fit beside
        // the count at fifty columns.
        app.meter.record(999_999);
        app.meter.record(999_999);
        let footer = strip_ansi(&app.footer_line(50));
        assert!(footer.contains("result"), "{footer}");
    }

    /// A first phase that found nothing is not "no result".
    ///
    /// The second phase may still find the file, and a screen that says the
    /// file does not exist while it is being read is the one lie this face
    /// cannot afford. So an empty partial answer says the search is still
    /// going; only a whole answer with no rows says there is nothing.
    #[test]
    fn an_empty_first_phase_is_not_read_as_no_result() {
        let mut app = App::with_source(Box::new(Recorder::answering_partial(0)), "/".to_string());
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        assert!(app.partial, "the source said the answer is a first phase");
        let screen = screen_at(&mut app, 80, 12)
            .into_iter()
            .map(|(_, row)| strip_ansi(&row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            screen.contains("searching"),
            "an empty first phase says the search is going: {screen}"
        );
        assert!(
            !screen.contains("no result"),
            "and it does not say there is nothing: {screen}"
        );
    }

    /// A first phase does not claim a count either: the number would be
    /// replaced a moment later, and a count the user reads in that moment is
    /// a count that was never true.
    #[test]
    fn a_first_phase_does_not_claim_a_count() {
        let mut app = App::with_source(Box::new(Recorder::answering_partial(3)), "/".to_string());
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("searching"), "{footer}");
        assert!(
            !footer.contains("result"),
            "a count that is about to be replaced is not said: {footer}"
        );
    }

    /// And a whole answer is untouched: it says its count, and an empty one
    /// says there is nothing.
    #[test]
    fn a_whole_answer_still_says_its_count() {
        let mut app = App::with_source(Box::new(Recorder::answering_one()), "/".to_string());
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        assert!(!app.partial, "an answer that does not say so is whole");
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("result"), "{footer}");
    }

    /// The footer says what the answer was.
    ///
    /// The window says the count and the layer in the line under the
    /// field; the terminal's line is the footer, and it says the same
    /// words — the count in the model's spelling, and the layer the
    /// source answered in.
    #[test]
    fn the_footer_says_the_count_and_the_layer() {
        // The browse view answers in the name layer.
        let app = app_with("main");
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("result"), "{footer}");
        assert!(footer.contains("names"), "{footer}");

        // And a source that answers in the content says so.
        let mut app = App::with_source(Box::new(Recorder::answering_content()), "/".to_string());
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("content"), "{footer}");
    }

    /// The count is said in its own number.
    ///
    /// One result is "1 result": the vocabulary knows only the plural and
    /// says "1 results", which is a line that says one thing and means
    /// another — and the count is the one thing the user reads.
    #[test]
    fn the_footer_says_the_count_in_its_own_number() {
        // A source that answers with one result: the count is the answer's
        // and not the fixture's content.
        let mut app = App::with_source(Box::new(Recorder::answering_one()), "/".to_string());
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("1 result"), "{footer}");
        assert!(!footer.contains("1 results"), "{footer}");
    }

    /// A machine whose daemon start answers when the test says so.
    ///
    /// The daemon's start is a program that runs to the end, so the machine
    /// answers at once with the sentence that it is on its way and leaves
    /// the last word for the loop to take — this is that machine, with the
    /// last word the test's.
    struct DaemonStarter {
        news: std::cell::RefCell<Option<String>>,
        refused: Option<String>,
    }

    impl DaemonStarter {
        fn starting(words: &str) -> Self {
            DaemonStarter {
                news: std::cell::RefCell::new(Some(words.to_string())),
                refused: None,
            }
        }

        fn refusing(reason: &str) -> Self {
            DaemonStarter {
                news: std::cell::RefCell::new(None),
                refused: Some(reason.to_string()),
            }
        }
    }

    impl Runner for DaemonStarter {
        fn open(&self, _path: &str) -> Result<(), String> {
            Err(String::from("a test does not open files"))
        }

        fn open_folder(&self, _path: &str) -> Result<(), String> {
            Err(String::from("a test does not open folders"))
        }

        fn copy_path(&self, _path: &str) -> Result<&'static str, String> {
            Err(String::from("a test does not copy"))
        }

        fn paste_text(&self) -> Option<String> {
            None
        }

        fn settings(&self) -> Settings {
            Settings::default()
        }

        fn save_settings(&self, _settings: &Settings) -> Result<(), String> {
            Err(String::from("a test does not save"))
        }

        fn start_daemon(&self) -> Result<String, String> {
            match &self.refused {
                Some(reason) => Err(reason.clone()),
                None => Ok("the daemon is starting".to_string()),
            }
        }

        fn daemon_news(&self) -> Option<String> {
            self.news.borrow_mut().take()
        }
    }

    /// `>daemon` starts the daemon it starts in the window, and the last
    /// word lands on the panel that said it was starting.
    ///
    /// The tool runs to the end on the machine's thread, so the panel says
    /// "starting" at once and the answer arrives later — the loop takes it
    /// between the keys, the same way it takes a preview.
    #[test]
    fn the_daemon_is_started_by_the_terminal_and_its_word_lands() {
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.runner = Box::new(DaemonStarter::starting("the daemon is up"));

        assert!(!app.run_action(LauncherAction::StartDaemon));
        let notice = app.notice.clone().expect("the panel is there");
        assert_eq!(
            notice.title,
            rgy_launcher::Action::StartDaemon.label(Lang::English)
        );
        assert!(
            notice.lines.join("\n").contains("starting"),
            "the panel says it is starting: {notice:?}"
        );

        // And the last word arrives.
        assert!(app.take_news(), "the news is taken");
        let notice = app.notice.clone().expect("the panel is still there");
        assert!(
            notice.lines.join("\n").contains("the daemon is up"),
            "the panel carries the machine's word: {notice:?}"
        );
    }

    /// The answer does not land on a panel that is not the daemon's.
    #[test]
    fn the_daemons_word_does_not_replace_a_panel_opened_meanwhile() {
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.runner = Box::new(DaemonStarter::starting("the daemon is up"));
        assert!(!app.run_action(LauncherAction::StartDaemon));

        // The user opens the menu while the tool is still running.
        let other = Notice::outcome("the keys", "a line of its own".to_string());
        app.notice = Some(other.clone());

        assert!(!app.take_news(), "nothing is taken for a panel it is not");
        assert_eq!(app.notice, Some(other), "the panel the user opened stays");
    }

    /// A machine that cannot start the daemon says why, on the panel.
    #[test]
    fn a_daemon_that_could_not_be_started_is_the_reason_on_the_panel() {
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.runner = Box::new(DaemonStarter::refusing("the tool is not there"));
        assert!(!app.run_action(LauncherAction::StartDaemon));
        let notice = app.notice.clone().expect("the panel is there");
        assert!(
            notice.lines.join("\n").contains("the tool is not there"),
            "the refusal is the machine's: {notice:?}"
        );
    }

    /// With no machine the terminal keeps the sentence that names the
    /// command — the one a user at a terminal can type.
    #[test]
    fn with_no_machine_the_daemon_action_names_the_command() {
        let mut app = app_with("main");
        assert!(!app.run_action(LauncherAction::StartDaemon));
        let notice = app.notice.clone().expect("the panel is there");
        let said = notice.lines.join("\n");
        assert!(
            said.contains("rgy-autostart"),
            "the command is named: {said}"
        );
    }

    /// The browse view has no count to say.
    ///
    /// The header already carries the size of the index, and the footer
    /// says what the search is.
    #[test]
    fn the_browse_view_says_the_search_and_not_a_count() {
        let app = app_with("");
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("type to search"), "{footer}");
        // X2: the empty field teaches the command bar and the palette.
        assert!(footer.contains("> commands"), "{footer}");
        assert!(footer.contains("/ palette"), "{footer}");
        assert!(!footer.contains("result"), "{footer}");
    }

    /// The daemon's absence is said after the count.
    ///
    /// The local index answers when the daemon is gone, and the answers are
    /// what the user asked for; the daemon's absence is said beside them,
    /// the way the window's line says it — not instead of them.
    #[test]
    fn the_footer_says_the_daemon_is_gone_after_the_count() {
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("result"), "{footer}");
        assert!(footer.contains("no connection to the daemon"), "{footer}");
    }

    /// The footer carries what the answer had to say about itself.
    ///
    /// The daemon's own words — the answer stops at the limit, the content
    /// layer could not read a file — are the window's line under the field
    /// too, and the terminal's footer is that line.
    #[test]
    fn the_footer_carries_the_daemon_s_words() {
        let mut app = App::with_source(
            Box::new(Recorder::warning("the answer stops at the limit")),
            "/".to_string(),
        );
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        let footer = strip_ansi(&app.footer_line(120));
        assert!(footer.contains("the answer stops at the limit"), "{footer}");
    }

    /// The footer says which machine answered.
    ///
    /// The content layer has more than one machine behind it — the daemon,
    /// whose index is warm in another process, or the `rgx` binary the
    /// launcher runs when the daemon is not there — and the window names
    /// it in the line under the field. The terminal's footer is that line.
    #[test]
    fn the_footer_says_which_machine_answered() {
        let mut app = App::with_source(
            Box::new(Recorder::content_from(ContentBackend::Rgx)),
            "/".to_string(),
        );
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("rgx"), "{footer}");
    }

    /// The footer carries the daemon's pack store.
    ///
    /// The daemon says it has one (`--tv-dir`), and a daemon with a store
    /// answers the content layer from it. The window says the mark beside
    /// the backend, and the terminal's footer says it too.
    #[test]
    fn the_footer_says_the_daemon_carries_a_pack_store() {
        let mut app = App::with_source(Box::new(Recorder::with_pack_store()), "/".to_string());
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("TV"), "{footer}");
    }

    /// The name layer has no backend and no pack store.
    ///
    /// The backend and the mark are the content layer's facts: an answer
    /// from the names was not answered by a machine with a content store,
    /// and the footer that says it would be saying it about an answer that
    /// never had one.
    #[test]
    fn the_footer_of_a_name_answer_says_no_backend() {
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        let footer = strip_ansi(&app.footer_line(100));
        assert!(!footer.contains("TV"), "{footer}");
        assert!(!footer.contains("rgx"), "{footer}");
    }

    #[test]
    fn shrinking_the_result_list_erases_the_rows_it_freed() {
        // The failure this guards against: results shrink from many to one and
        // the old entries stay on screen below the new, shorter list.
        //
        // Asserted on the screen rather than on what the frame wrote: a frame
        // now writes only its difference, so a row that was already blank and
        // stays blank is not written again -- and does not need to be. What
        // must never happen is a row still holding the *old* list.
        let mut app = app_with("maintenance");
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 60, 10));
        assert_eq!(screen.rows().len(), 10);

        app.input = String::new();
        app.caret = 0;
        app.search();
        screen.apply(&frame(&mut app, 60, 10));

        let rows = screen.rows();
        assert_eq!(rows.len(), 10);
        // Every entry this index has, in the rows below the prompt.
        let listed = rows[3..9]
            .iter()
            .filter(|(_, text)| !text.is_empty())
            .count();
        assert_eq!(listed, app.results.len());
    }

    #[test]
    fn an_index_with_no_hits_says_so_instead_of_going_blank() {
        let mut app = app_with("zzzz");
        let rows = frame(&mut app, 60, 10);
        assert!(rows[3].1.contains("no result"), "{}", rows[3].1);
        // The footer carries the prose, the chart, and `p50 N ms` — no
        // count. The "0 matches" assertion was a holdover from the count
        // line that used to sit on the right.
    }

    /// An empty box is not a question, so the empty list is not "no
    /// matches": it says there is nothing typed yet. The words are the
    /// vocabulary's, and the two languages say them.
    #[test]
    fn an_empty_box_says_there_is_nothing_typed_yet() {
        for (lang, said) in [
            (Lang::English, "type to search"),
            (Lang::Portuguese, "escreva para procurar"),
        ] {
            // The launcher's face is the daemon's: a source whose index is
            // not in this process answers the empty query with nothing, and
            // the empty box says there is nothing typed yet. (The terminal
            // search UI with an index of its own lists what it already
            // holds, and the row is one of those entries.)
            let mut app = App::with_source(Box::new(Recorder::default()), "/tmp".to_string());
            app.lang = lang;
            let rows = frame(&mut app, 60, 10);
            assert!(
                rows[3].1.contains(said),
                "{lang:?}: the empty box says {:?}",
                rows[3].1
            );
            assert!(
                !rows[3].1.contains("no result"),
                "{lang:?}: an empty box is not an empty answer: {:?}",
                rows[3].1
            );
        }
    }

    /// The footer says the daemon is not answering, in the language of the
    /// launcher: the same sentence the window shows under the field.
    #[test]
    fn a_source_that_cannot_say_its_count_says_the_daemon_is_not_there() {
        for (lang, said) in [
            (Lang::English, "no connection to the daemon"),
            (Lang::Portuguese, "sem ligação ao daemon"),
        ] {
            let recorder = Recorder::default();
            let mut app = App::with_source(Box::new(recorder), "/tmp".to_string());
            app.lang = lang;
            let footer = strip_ansi(&app.footer_line(100));
            assert!(footer.contains(said), "{lang:?}: {footer}");

            // A source that says how big its index is has answered, and
            // the footer says the launcher's own sentence again.
            let recorder = Recorder::with_count(7);
            let mut app = App::with_source(Box::new(recorder), "/tmp".to_string());
            app.lang = lang;
            let footer = strip_ansi(&app.footer_line(100));
            assert!(!footer.contains(said), "{lang:?}: {footer}");
        }
    }

    #[test]
    fn a_terminal_below_the_minimum_says_what_it_needs() {
        let mut app = app_with("");
        let rows = frame(&mut app, 20, 4);
        let text: String = rows.iter().map(|(_, t)| t.as_str()).collect();
        assert!(text.contains("too small"), "{text}");
        assert!(text.contains("40x8"), "{text}");
    }

    #[test]
    fn the_result_row_shows_the_name_beside_its_directory() {
        let mut app = app_with("maintenance");
        app.page = 10;
        let cell = app.result_cell(0, 80);
        // The name is painted in two pieces when the query matched part of
        // it, so the row is read without the colours.
        let text = strip_ansi(&cell);
        assert!(text.contains("maintenance.rs"), "{text}");
        assert!(text.contains("/src"), "{text}");
    }

    /// The row knows which characters of the name the query matched, so it
    /// can paint the span that earned the score.
    #[test]
    fn the_result_row_knows_which_characters_matched() {
        let app = app_with("maintenance");
        assert!(!app.matched.is_empty(), "the positions are there");
        assert!(
            app.matched[0].contains(&0),
            "the first character matched: {:?}",
            app.matched[0]
        );
    }

    #[test]
    fn the_footer_is_the_prose_chart_and_stats_no_count() {
        let app = app_with("");
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("type to search"), "{footer}");
        assert!(footer.contains("p50"), "{footer}");
        assert!(!footer.contains("entries"), "{footer}");
        assert!(!footer.contains("matches"), "{footer}");
    }

    /// A source that remembers what it was asked.
    ///
    /// The terminal's contract with the daemon is that a command line
    /// never reaches it: the daemon would look for the literal text of
    /// the line and answer nothing, and a test that cannot see the
    /// questions cannot keep that honest.
    #[derive(Clone, Default)]
    struct Recorder {
        queries: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
        /// How many results each question asked for.
        ///
        /// The number is the launcher's half of the cost of a keystroke:
        /// the daemon pays for it on the wire and the terminal pays for it
        /// on the thread that draws.
        limits: std::rc::Rc<std::cell::RefCell<Vec<usize>>>,
        /// What the source says about the size of its index.
        ///
        /// `None` is the default: a source that cannot say does not have
        /// to, and the header that shows it has to cope with the not
        /// knowing. The cell is shared so a test can let the source learn
        /// the count later — a daemon that was not there when the
        /// launcher started can be there by the first keystroke.
        indexed: std::rc::Rc<std::cell::Cell<Option<usize>>>,
        /// Which layer the source answers in.
        layer: std::rc::Rc<std::cell::Cell<Option<Layer>>>,
        /// How many results the answer holds.
        ///
        /// Zero is the default: a source that answers nothing is a source
        /// that says nothing, and a test that wants a count says how many.
        hits: usize,
        /// Whether the answer says it is a **first phase**, still to be
        /// refined by a later answer for the same question.
        ///
        /// False is the default: an answer that does not say it is partial is
        /// a whole answer, and the face must not treat it as anything else.
        partial: bool,
        /// Which machine answers the content layer.
        ///
        /// `None` is the default: a source that cannot say does not have
        /// to, and the footer has to cope with the not knowing.
        backend: std::rc::Rc<std::cell::Cell<Option<ContentBackend>>>,
        /// Whether the daemon that answered has a pack store.
        pack_store: std::rc::Rc<std::cell::Cell<bool>>,
        /// What the last answer had to say about itself.
        warnings: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
        /// The starred paths each question was handed, in order.
        ///
        /// A source that reads a starred file has to know which paths those
        /// are before it answers, so the question and the stars go out
        /// together — and a test that cannot see the stars cannot keep that
        /// honest.
        stars: std::rc::Rc<std::cell::RefCell<Vec<Vec<String>>>>,
    }

    impl Recorder {
        fn asked(&self) -> Vec<String> {
            self.queries.borrow().clone()
        }

        /// The limit each question asked for, in order.
        fn limits(&self) -> Vec<usize> {
            self.limits.borrow().clone()
        }

        /// A source that says how many entries its index holds.
        fn with_count(count: usize) -> Self {
            Recorder {
                indexed: std::rc::Rc::new(std::cell::Cell::new(Some(count))),
                ..Recorder::default()
            }
        }

        /// A source that answers in the content layer.
        fn answering_content() -> Self {
            Recorder {
                layer: std::rc::Rc::new(std::cell::Cell::new(Some(Layer::Content))),
                ..Recorder::default()
            }
        }

        /// A source that answers with one result.
        ///
        /// The count is the answer's, and a test that says "one result"
        /// says it about an answer and not about a fixture's content.
        fn answering_one() -> Self {
            Recorder {
                hits: 1,
                ..Recorder::default()
            }
        }

        /// A source that answers in the content layer, from one machine.
        ///
        /// The content layer has more than one machine behind it — the
        /// daemon's warm index or the `rgx` binary the launcher runs when
        /// the daemon is not there — and the terminal says which one
        /// answered.
        fn content_from(backend: ContentBackend) -> Self {
            Recorder {
                layer: std::rc::Rc::new(std::cell::Cell::new(Some(Layer::Content))),
                backend: std::rc::Rc::new(std::cell::Cell::new(Some(backend))),
                ..Recorder::default()
            }
        }

        /// A source whose daemon carries a pack store.
        fn with_pack_store() -> Self {
            Recorder {
                layer: std::rc::Rc::new(std::cell::Cell::new(Some(Layer::Content))),
                backend: std::rc::Rc::new(std::cell::Cell::new(Some(ContentBackend::Daemon))),
                pack_store: std::rc::Rc::new(std::cell::Cell::new(true)),
                ..Recorder::default()
            }
        }

        /// A source whose last answer had something to say.
        fn warning(words: &str) -> Self {
            Recorder {
                warnings: std::rc::Rc::new(std::cell::RefCell::new(vec![words.to_string()])),
                ..Recorder::default()
            }
        }

        /// A source that answers a first phase, with `hits` rows in it.
        fn answering_partial(hits: usize) -> Self {
            Recorder {
                hits,
                partial: true,
                ..Recorder::default()
            }
        }
    }

    impl rgy_launcher::Source for Recorder {
        fn set_stars(&mut self, paths: &[String]) {
            self.stars.borrow_mut().push(paths.to_vec());
        }

        fn search_composed(
            &mut self,
            composed: &rgy_launcher::tabs::Composed,
            limit: usize,
        ) -> rgy_launcher::Answer {
            // The recorder keeps the question it was asked, so a test can
            // say what went to the source: the names in the engine's words,
            // and the content pattern when there is one.
            self.queries.borrow_mut().push(composed.as_text());
            self.limits.borrow_mut().push(limit);
            let mut answer = rgy_launcher::Answer::empty();
            for n in 0..self.hits.min(limit) {
                answer.paths.push(format!("/a/file{n}.txt"));
            }
            answer.partial = self.partial;
            answer
        }

        fn indexed(&self) -> Option<usize> {
            self.indexed.get()
        }

        fn layer(&self) -> Option<Layer> {
            self.layer.get()
        }

        fn backend(&self) -> Option<ContentBackend> {
            self.backend.get()
        }

        fn pack_store(&self) -> bool {
            self.pack_store.get()
        }

        fn warnings(&self) -> Vec<String> {
            self.warnings.borrow().clone()
        }
    }

    /// The header row off a screen.
    ///
    /// The header is the first row, and a frame is a difference — so the
    /// screen is what a run of frames leaves, and the row is read from it.
    fn header_row(screen: &Screen) -> String {
        screen
            .rows()
            .into_iter()
            .find(|(row, _)| *row == 1)
            .map(|(_, text)| text)
            .expect("the header is the first row")
    }

    /// The terminal face of the launcher says the launcher's name.
    ///
    /// The floating window's title says "rgxy", and the terminal stands in
    /// for that window where there is no desktop: two faces of the same
    /// launcher that carry two names are a launcher the user has to learn
    /// twice.
    ///
    /// The tool that keeps an index in its own process says its own name
    /// instead — it is a different program, and it is the one whose index
    /// the header counts.
    #[test]
    fn the_launchers_terminal_face_says_the_launchers_name() {
        let mut app = App::with_source(Box::new(Recorder::default()), "C:\\".to_string());
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 100, 10));
        let header = header_row(&screen);
        assert!(header.contains("rgxy"), "{header}");
        assert!(!header.contains("zen-rs"), "{header}");

        // And the tool that owns the index says its own.
        let mut app = app_new();
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 100, 10));
        let header = header_row(&screen);
        assert!(header.contains("zen-rs"), "{header}");
        assert!(!header.contains("rgxy"), "{header}");
    }

    /// The header says the count the source gives.
    ///
    /// The daemon knows how many entries its index holds, and the header
    /// is where the user reads it: a header that says "0" under an index
    /// of a thousand entries is a wrong fact, and nobody reads a number
    /// looking for a lie.
    #[test]
    fn the_header_says_the_count_the_source_gives() {
        let mut app = App::with_source(Box::new(Recorder::with_count(1226)), "C:\\".to_string());
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 100, 10));
        let header = header_row(&screen);
        assert!(header.contains("1,226 files and folders"), "{header}");

        // And the number is spelled the language's way.
        app.lang = Lang::Portuguese;
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 100, 10));
        let header = header_row(&screen);
        assert!(header.contains("1.226 ficheiros e pastas"), "{header}");
    }

    /// A source that cannot say how big its index is does not say zero.
    ///
    /// Zero is a fact — "there is nothing here" — and a source that does
    /// not know the size of its index must not be read as an empty one.
    /// The sentence that says the count is not known is better than a
    /// number that is not true.
    #[test]
    fn a_source_that_cannot_say_does_not_say_zero() {
        let mut app = App::with_source(Box::new(Recorder::default()), "C:\\".to_string());
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 100, 10));
        let header = header_row(&screen);
        assert!(header.contains("count not known"), "{header}");
        assert!(!header.contains("0 files and folders"), "{header}");
    }

    /// The header says the count as soon as the source knows it.
    ///
    /// A daemon that is not there when the launcher starts can be there by
    /// the first keystroke, and the header has to learn the count then: a
    /// header that keeps saying "not known" under a daemon that has
    /// answered is a header that is wrong the other way.
    #[test]
    fn the_header_follows_the_source_when_it_learns_the_count() {
        let source = Recorder::default();
        let mut app = App::with_source(Box::new(source.clone()), "C:\\".to_string());
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 100, 10));
        assert!(
            header_row(&screen).contains("count not known"),
            "{}",
            header_row(&screen)
        );

        // The daemon answered: it says how many entries its index holds.
        source.indexed.set(Some(1226));
        app.search();
        screen.apply(&frame(&mut app, 100, 10));
        assert!(
            header_row(&screen).contains("1,226 files and folders"),
            "{}",
            header_row(&screen)
        );
    }

    /// A command line is not a question for the daemon.
    ///
    /// The daemon would look for the literal text of the line — ">folder"
    /// — and answer nothing, while the line is a command. The terminal
    /// takes it before the daemon sees it.
    #[test]
    fn a_command_line_never_reaches_the_daemon() {
        let recorder = Recorder::default();
        let mut app = App::with_source(Box::new(recorder.clone()), "C:\\".to_string());
        for ch in ">folder".chars() {
            app.insert(ch);
        }
        app.search();

        let asked = recorder.asked();
        assert!(
            !asked.iter().any(|q| q.starts_with('>')),
            "the daemon was asked for the command line: {asked:?}"
        );
    }

    /// The query is still a query: the command line did not break the
    /// search that came before it.
    #[test]
    fn a_plain_query_is_still_asked_of_the_daemon() {
        let recorder = Recorder::default();
        let mut app = App::with_source(Box::new(recorder.clone()), "C:\\".to_string());
        for ch in "invoice".chars() {
            app.insert(ch);
        }
        app.search();

        let asked = recorder.asked();
        assert!(
            asked.iter().any(|q| q == "invoice"),
            "the daemon was not asked the question: {asked:?}"
        );
    }

    #[test]
    fn a_command_line_names_the_action_it_means() {
        let mut app = app_new();
        for ch in ">folder".chars() {
            app.insert(ch);
        }
        assert!(app.is_command());
        assert_eq!(app.command(), Some(LauncherAction::OpenFolder));

        // And a word without the prefix is a search, not a command.
        let mut app = app_new();
        for ch in "folder".chars() {
            app.insert(ch);
        }
        assert!(!app.is_command());
        assert_eq!(app.command(), None);
    }

    /// Ctrl with Alt on the arrows walks the caret by words, and Tab finishes
    /// a word the launcher knows: the window's keys, in the terminal too.
    /// The Control alone on the arrows is the strip of tabs now.
    #[test]
    fn the_caret_walks_by_words_and_tab_finishes_a_word() {
        let mut app = app_new();
        for ch in "one two".chars() {
            app.insert(ch);
        }
        let words = KeyModifiers::CONTROL.union(KeyModifiers::ALT);
        let left = KeyEvent::new(KeyCode::Left, words);
        let right = KeyEvent::new(KeyCode::Right, words);
        assert_eq!(handle_key(&mut app, left), Action::Moved);
        assert_eq!(&app.input[..app.byte_of(app.caret)], "one ");
        assert_eq!(handle_key(&mut app, right), Action::Moved);
        assert_eq!(app.caret, app.input_len(), "the end of `two`");
        app.caret = 0;
        assert_eq!(handle_key(&mut app, right), Action::Moved);
        assert_eq!(
            &app.input[..app.byte_of(app.caret)],
            "one",
            "the end of `one`"
        );

        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        let mut app = app_new();
        for ch in ">set".chars() {
            app.insert(ch);
        }
        assert_eq!(handle_key(&mut app, tab), Action::Edited);
        assert_eq!(app.input, ">settings");
        assert_eq!(
            handle_key(&mut app, tab),
            Action::None,
            "a whole command is finished"
        );
        let mut app = app_new();
        for ch in "invoice gr".chars() {
            app.insert(ch);
        }
        assert_eq!(handle_key(&mut app, tab), Action::Edited);
        assert_eq!(app.input, "invoice grep:");
        let mut app = app_new();
        for ch in "report".chars() {
            app.insert(ch);
        }
        assert_eq!(
            handle_key(&mut app, tab),
            Action::None,
            "not the start of a filter"
        );
        assert_eq!(app.input, "report");
    }

    /// The launcher's keys do the launcher's actions in the terminal too
    /// — the ones that are not the way out.
    #[test]
    fn the_launcher_keys_that_are_not_control_c_do_their_actions() {
        let mut app = app_new();
        let ctrl = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        assert_eq!(
            handle_key(&mut app, ctrl('p')),
            Action::Run(LauncherAction::Preview)
        );
        assert_eq!(
            handle_key(&mut app, ctrl('k')),
            Action::Run(LauncherAction::Menu)
        );
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
            Action::Edited
        );
        assert_eq!(app.input, "\n");
    }

    /// Plain Enter and Ctrl+Enter choose by default while Shift+Enter expands
    /// the multiline field; each alternative `NewlineKey` mode routes cleanly.
    #[test]
    fn enter_is_plain_shifted_and_inert_with_control_or_alt() {
        let mut app = app_new();
        let enter = |m| KeyEvent::new(KeyCode::Enter, m);
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::NONE)),
            Action::Choose
        );
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::CONTROL)),
            Action::Choose
        );
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::SHIFT)),
            Action::Edited
        );
        assert_eq!(app.input, "\n");
        let rows = app.field_rows(40, "", 6);
        assert_eq!(rows.len(), 2, "trailing newline expands field immediately");
        assert_eq!(
            app.field_rows(40, "", 6)
                .iter()
                .map(|r| r.matches('▌').count())
                .sum::<usize>(),
            1,
            "exactly one caret bar across expanded lines"
        );
        for held in [
            KeyModifiers::ALT,
            KeyModifiers::CONTROL.union(KeyModifiers::SHIFT),
            KeyModifiers::ALT.union(KeyModifiers::SHIFT),
            KeyModifiers::CONTROL.union(KeyModifiers::ALT),
        ] {
            assert_eq!(handle_key(&mut app, enter(held)), Action::None);
        }

        // Switching to NewlineKey::Enter: Enter expands, Ctrl+Enter chooses,
        // Shift+Enter opens the folder (the manual's promise, where the
        // terminal reports Shift).
        app.input.clear();
        app.caret = 0;
        app.settings.newline_key = NewlineKey::Enter;
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::NONE)),
            Action::Edited
        );
        assert_eq!(app.input, "\n");
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::CONTROL)),
            Action::Choose
        );
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::SHIFT)),
            Action::Run(LauncherAction::OpenFolder)
        );

        // NewlineKey::CtrlEnter and NewlineKey::AltEnter
        app.input.clear();
        app.caret = 0;
        app.settings.newline_key = NewlineKey::CtrlEnter;
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::CONTROL)),
            Action::Edited
        );
        assert_eq!(app.input, "\n");
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::NONE)),
            Action::Choose
        );
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::SHIFT)),
            Action::Run(LauncherAction::OpenFolder)
        );

        app.input.clear();
        app.caret = 0;
        app.settings.newline_key = NewlineKey::AltEnter;
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::ALT)),
            Action::Edited
        );
        assert_eq!(app.input, "\n");
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::CONTROL)),
            Action::Choose
        );
        assert_eq!(
            handle_key(&mut app, enter(KeyModifiers::SHIFT)),
            Action::Run(LauncherAction::OpenFolder)
        );
    }

    /// On a legacy POSIX terminal Shift+Enter is the same carriage return
    /// as Enter, and the decoder says so: plain Enter, no Shift.
    #[test]
    fn a_carriage_return_decodes_as_plain_enter() {
        match term::decode(b"\r", false) {
            term::Decoded::Key(key, 1) => {
                assert_eq!(key.code, KeyCode::Enter);
                assert_eq!(key.modifiers, KeyModifiers::NONE);
            }
            _ => panic!("a carriage return is a key"),
        }
    }

    /// `Control+C` asks before the terminal goes away.
    ///
    /// It is how a user asks to leave a terminal, and the terminal is a
    /// search that is not free to lose: so it opens the box that asks,
    /// and the box is where the leaving is decided — never on the key
    /// itself.
    #[test]
    fn control_c_asks_before_the_terminal_goes_away() {
        let mut app = app_new();
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, ctrl_c), Action::None);
        assert!(app.exit.is_some(), "the key asks, it does not leave");
        // And the key inside the box does not leave either.
        assert_eq!(handle_key(&mut app, ctrl_c), Action::None);
        assert!(app.exit.is_some(), "Ctrl+C inside the box is swallowed");
    }

    // --- the command palette ---------------------------------------------

    /// The `/` list is the `>` list: the same commands, one table.
    ///
    /// This is the test the brief asks for by name — the two sets are
    /// equal — because a palette with a list of its own is a second
    /// place for a command to go missing: it would be added to the `>`
    /// spelling and never show up here, or the reverse.
    #[test]
    fn the_palette_lists_the_same_commands_as_the_gt_spelling() {
        let names: std::collections::BTreeSet<&str> = rgy_launcher::COMMANDS
            .iter()
            .map(|command| command.name)
            .collect();
        let palette: std::collections::BTreeSet<&str> = palette_entries()
            .iter()
            .filter(|entry| {
                !PALETTE_ALIASES
                    .iter()
                    .any(|(alias, _)| *alias == entry.name)
            })
            .map(|entry| entry.name)
            .collect();
        assert_eq!(
            palette, names,
            "the palette and the > spelling name different commands"
        );
        // Every alias names an action the table already has, so an alias
        // is a second spelling and not a second command.
        for (alias, action) in PALETTE_ALIASES {
            assert!(
                rgy_launcher::COMMANDS.iter().any(|c| c.action == *action),
                "the alias /{alias} names an action no command has"
            );
        }
    }

    /// `/` at the start of the field opens the list, and every command is
    /// in it.
    #[test]
    fn a_slash_at_the_start_opens_the_palette_with_every_command() {
        let mut app = app_new();
        let slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, slash), Action::Edited);
        assert!(app.commands.is_some(), "the palette is open");
        let rows = app.palette_rows();
        let listed: Vec<&str> = rows.iter().map(|row| row.name).collect();
        for command in rgy_launcher::COMMANDS {
            assert!(
                listed.contains(&command.name),
                "/{} is not in the palette: {listed:?}",
                command.name
            );
        }
        // The first row is highlighted with nothing typed past the `/`.
        assert_eq!(app.commands.as_ref().map(|c| c.selected), Some(0));
        assert_eq!(app.palette_highlight().map(|row| row.name), Some("open"));
    }

    /// A letter past the `/` filters the list by the name.
    #[test]
    fn a_letter_past_the_slash_filters_the_palette() {
        let mut app = app_new();
        for ch in " /co".chars().skip(1) {
            let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
            handle_key(&mut app, key);
        }
        let rows = app.palette_rows();
        let listed: Vec<&str> = rows.iter().map(|row| row.name).collect();
        assert_eq!(
            listed,
            vec!["copy", "copy-name", "copy-folder", "copy-content", "config"],
            "the list is what matches"
        );
        assert!(app.commands.is_some(), "a filtered list is still open");
    }

    /// `↓` walks the list and `↑` walks it back, and neither leaves it.
    #[test]
    fn the_arrows_walk_the_palette() {
        let mut app = app_new();
        let slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
        handle_key(&mut app, slash);
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, down), Action::Moved);
        assert_eq!(app.palette_highlight().map(|row| row.name), Some("folder"));
        assert_eq!(handle_key(&mut app, down), Action::Moved);
        assert_eq!(app.palette_highlight().map(|row| row.name), Some("copy"));
        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, up), Action::Moved);
        assert_eq!(app.palette_highlight().map(|row| row.name), Some("folder"));
        // The list stops at its first row, the way the menu does.
        handle_key(&mut app, up);
        handle_key(&mut app, up);
        assert_eq!(app.palette_highlight().map(|row| row.name), Some("open"));
    }

    /// `Tab` completes the highlighted name into the field, after the `/`.
    #[test]
    fn tab_completes_the_highlighted_command_into_the_field() {
        let mut app = app_new();
        let slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
        handle_key(&mut app, slash);
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        handle_key(&mut app, down);
        handle_key(&mut app, down);
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, tab), Action::Edited);
        assert_eq!(app.input, "/copy", "the highlighted name is in the field");
        assert_eq!(app.caret, app.input_len(), "the caret is after it");
        // And the highlight is back on the first row of the new list.
        assert_eq!(app.commands.as_ref().map(|c| c.selected), Some(0));
    }

    /// `Enter` runs the highlighted command and closes the list.
    #[test]
    fn enter_runs_the_highlighted_command_and_closes_the_palette() {
        // The palette is opened on an empty field: a `/` at the start of
        // a line is the list, and a command that acts on a result still
        // has the row the search left selected.
        let mut app = app_with("main");
        app.input.clear();
        app.caret = 0;
        app.search();
        for ch in "/copy".chars() {
            let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
            handle_key(&mut app, key);
        }
        assert!(app.commands.is_some());
        assert_eq!(
            app.palette_highlight().map(|row| row.action),
            Some(LauncherAction::CopyPath)
        );
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, enter), Action::None);
        assert!(app.commands.is_none(), "running a command closes the list");
        let notice = app.notice.as_ref().expect("the copy says what it did");
        assert!(notice.lines.join("\n").contains("clipboard"), "{notice:?}");
    }

    /// `/settings` and `/config` are the same command: both open the
    /// settings panel the `Ctrl+S` key opens.
    #[test]
    fn config_and_settings_both_open_the_settings_panel() {
        for spelling in ["/settings", "/config"] {
            let mut app = app_new();
            for ch in spelling.chars() {
                let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
                handle_key(&mut app, key);
            }
            assert_eq!(
                app.palette_highlight().map(|row| row.action),
                Some(LauncherAction::Settings),
                "{spelling} is not the settings action"
            );
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            handle_key(&mut app, enter);
            assert!(app.commands.is_none());
            // Without a machine the settings are the honest notice that
            // says where the file is — the same answer `Ctrl+S` gives.
            let notice = app.notice.as_ref().expect("the settings answer");
            let title = Text::for_lang(app.lang).terminal_settings;
            assert!(notice.title.contains(title), "{notice:?}");
        }
    }

    /// `Esc` closes the palette and leaves the field as it was.
    #[test]
    fn escape_closes_the_palette_and_leaves_the_field() {
        let mut app = app_new();
        for ch in "/pre".chars() {
            let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
            handle_key(&mut app, key);
        }
        let before = app.input.clone();
        assert!(app.commands.is_some());
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, esc), Action::None);
        assert!(app.commands.is_none(), "the list is closed");
        assert_eq!(app.input, before, "the field is what it was");
        assert!(app.exit.is_none(), "Esc in the palette is not the box");
    }

    /// A `/` that is not the first character is an ordinary character: a
    /// path may contain one.
    #[test]
    fn a_slash_in_the_middle_of_the_field_is_not_the_palette() {
        let mut app = app_with("sr");
        let slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, slash), Action::Edited);
        assert_eq!(app.input, "sr/", "the slash went into the field");
        assert!(app.commands.is_none(), "it is not a command line");
    }

    /// I11: Ctrl+Home and Ctrl+End reach the ends of the list, where Home
    /// and End alone are the caret's.
    #[test]
    fn ctrl_home_and_ctrl_end_reach_the_ends_of_the_list() {
        let mut app = app_for_the_wheel(40, 10);
        app.selected = 5;
        let end = KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL);
        handle_key(&mut app, end);
        assert_eq!(app.selected, 39, "Ctrl+End reaches the last row");
        let home = KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL);
        handle_key(&mut app, home);
        assert_eq!(app.selected, 0, "Ctrl+Home reaches the first row");
    }

    /// A `/` typed at the front of a field whose caret walked behind it is
    /// not asking for the list: the user is editing the line.
    #[test]
    fn a_slash_is_the_palette_only_with_the_caret_at_the_end() {
        let mut app = app_new();
        for ch in "/open".chars() {
            let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
            handle_key(&mut app, key);
        }
        assert!(app.commands.is_some());
        let home = KeyEvent::new(KeyCode::Home, KeyModifiers::NONE);
        handle_key(&mut app, home);
        assert_eq!(app.caret, 0);
        assert!(app.commands.is_none(), "the caret left the word behind");
    }

    /// Emptying the field closes the palette with it, and a list that was
    /// open on one line is open on the next.
    #[test]
    fn clearing_the_field_closes_the_palette() {
        let mut app = app_new();
        let slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
        handle_key(&mut app, slash);
        assert!(app.commands.is_some());
        let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, backspace), Action::Edited);
        assert_eq!(app.input, "");
        assert!(app.commands.is_none(), "no / is no list");
    }

    /// The `>` spelling still works exactly as it did.
    #[test]
    fn the_gt_spelling_is_unchanged() {
        let mut app = app_new();
        for ch in ">copy".chars() {
            let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
            assert_eq!(handle_key(&mut app, key), Action::Edited);
        }
        assert!(app.commands.is_none(), "a > line is not the palette");
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            handle_key(&mut app, enter),
            Action::Run(LauncherAction::CopyPath)
        );
    }

    /// The palette is drawn where the results were, with the `/` word and
    /// the word that does it.
    #[test]
    fn the_palette_is_drawn_where_the_results_were() {
        let mut app = app_new();
        let slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
        handle_key(&mut app, slash);
        let rows = frame(&mut app, 60, 12);
        let text: String = rows.iter().map(|(_, t)| t.as_str()).collect();
        assert!(text.contains("/open"), "{text}");
        assert!(text.contains("/settings"), "{text}");
    }

    // --- the box that asks before the session ends ----------------------

    fn ctrl_c() -> KeyEvent {
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
    }

    fn esc() -> KeyEvent {
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
    }

    fn enter() -> KeyEvent {
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
    }

    /// `Ctrl+C` opens the box and does not end the session.
    #[test]
    fn control_c_opens_the_box_and_does_not_end_the_session() {
        let mut app = app_with("main");
        assert_eq!(handle_key(&mut app, ctrl_c()), Action::None);
        assert!(app.exit.is_some());
        // The field is what it was: the key reached nothing behind the box.
        assert_eq!(app.input, "main");
    }

    /// Two `Esc` in a row open the box; one does not end the session.
    #[test]
    fn a_double_escape_opens_the_box_and_a_single_one_does_not_leave() {
        let mut app = app_with("main");
        assert_eq!(handle_key(&mut app, esc()), Action::None);
        assert!(app.exit.is_none(), "one Esc does not open the box yet");
        assert_eq!(handle_key(&mut app, esc()), Action::None);
        assert!(app.exit.is_some(), "the second Esc asks");
        assert_eq!(app.input, "main", "the field was not touched");
    }

    /// `Esc` in the box keeps the session and closes the box.
    #[test]
    fn escape_in_the_box_keeps_the_session() {
        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        assert!(app.exit.is_some());
        assert_eq!(handle_key(&mut app, esc()), Action::None);
        assert!(app.exit.is_none(), "the box is closed");
        // And the session was not asked to leave: the next key is the
        // field's again.
        let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "mainx");
    }

    /// Nothing the box is given ends the session except its own "leave".
    #[test]
    fn only_the_leave_answer_ends_the_session() {
        // `Enter` alone takes the lit answer, and the lit answer is
        // "stay": a box lit on "leave" would let a habit end the session
        // the box was opened to spare.
        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        assert_eq!(handle_key(&mut app, enter()), Action::None);
        assert!(app.exit.is_none(), "Enter took the lit answer");
        assert_eq!(app.input, "main", "and the session is still here");

        // `n` is "stay" by name.
        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        let n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, n), Action::None);
        assert!(app.exit.is_none());

        // `→` then `Enter` is "stay" too: the right answer is the lit one.
        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, right), Action::None);
        assert_eq!(handle_key(&mut app, enter()), Action::None);
        assert!(app.exit.is_none());

        // `←` lights "leave", and `Enter` is the one thing that ends it.
        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        let left = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, left), Action::None);
        assert_eq!(handle_key(&mut app, enter()), Action::Quit);
        assert!(app.exit.is_none(), "the box is gone with the session");

        // `y` is "leave" by name.
        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        let y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, y), Action::Quit);
        assert!(app.exit.is_none());
    }

    /// The box fits a `MIN_WIDTH`x`MIN_HEIGHT` terminal, and a tiny one
    /// does not panic: the frame has a line of its own for "too small".
    #[test]
    fn the_box_fits_the_smallest_terminal_and_a_tiny_one_does_not_panic() {
        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        assert!(app.exit.is_some());
        // It is drawn whole at the minimum: every row of it is on the
        // screen and no row is wider than the terminal.
        let rows = frame(&mut app, MIN_WIDTH as u16, MIN_HEIGHT as u16);
        let text = rows.iter().map(|(_, t)| t.as_str()).collect::<String>();
        let hint = Text::for_lang(app.lang).notice_quit_hint;
        assert!(text.contains(hint), "the box is not whole: {text}");
        assert!(text.contains("┌"), "the box has a top edge: {text}");
        assert!(text.contains("leave"), "the answers are in it: {text}");
        // A terminal small enough to draw frames keeps every row of the
        // box inside its width.
        for (w, h) in [(MIN_WIDTH as u16, MIN_HEIGHT as u16), (50, 12), (200, 60)] {
            let rendered = frame(&mut app, w, h);
            for (_, line) in &rendered {
                assert!(
                    display_width(line) <= w as usize,
                    "a row of the box is wider than {w}: {line:?}"
                );
            }
        }
        // And a terminal below the minimum draws its own "too small" line
        // — that path is not the box's — and must not panic.
        for (w, h) in [(1u16, 1u16), (10, 3), (39, 7)] {
            let _ = frame(&mut app, w, h);
        }
        assert!(app.exit.is_some(), "every frame was a draw, not a decision");
    }

    /// The box is over the list and the list is not drawn under it: a
    /// click while it is up lands on nothing.
    #[test]
    fn the_box_is_drawn_over_the_list() {
        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        let _ = frame(&mut app, 80, 20);
        assert!(
            !app.list_drawn,
            "the list is not on the screen under the box"
        );
    }

    /// The copy is the `>copy` command in the terminal: it is how the
    /// path is copied now that `Control+C` quits.
    #[test]
    fn the_copy_is_the_command_in_the_terminal() {
        let mut app = app_new();
        for ch in ">copy".chars() {
            let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
            assert_eq!(handle_key(&mut app, key), Action::Edited);
        }
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            handle_key(&mut app, enter),
            Action::Run(LauncherAction::CopyPath)
        );
    }

    /// The terminal's menu does not offer the key that quits: a menu
    /// that sends the user to the wrong key is a menu that lies.
    #[test]
    fn the_terminal_menu_does_not_offer_the_key_that_quits() {
        let mut app = app_new();
        assert!(!app.run_action(LauncherAction::Menu));

        let notice = app.notice.as_ref().expect("the notice is there");
        let text = notice.lines.join("\n");
        assert!(text.contains(">copy"), "{text}");
        // The copy's own row does not claim the key that quits.
        let copy = text
            .lines()
            .find(|line| line.contains(">copy"))
            .expect("the copy is a row");
        assert!(!copy.contains("Ctrl+C"), "{copy}");
        // And the legend says which key is the way out: a key the user
        // cannot find is a key the user does not press.
        assert!(text.contains("Ctrl+C"), "{text}");
    }

    /// The list still moves with the keys it moved with: the arrows. And
    /// `Control+N` is the dialog's key now — it opens the dialog where the
    /// strip of tabs is drawn, the way the window's `+` does, and does
    /// nothing where the strip is not — so it no longer walks the list.
    #[test]
    fn the_list_still_moves_with_the_arrows_and_control_n_is_the_dialogs() {
        let mut app = app_with("main");
        let first = app.selected;
        let ctrl_n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, ctrl_n), Action::None);
        assert_eq!(app.selected, first, "Control+N no longer walks the list");
        assert!(
            app.new_tab.is_some(),
            "Control+N opens new-tab even with 1 tab"
        );
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, esc), Action::None);
        assert!(app.new_tab.is_none());

        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, down), Action::Moved);
        assert_eq!(app.selected, first + 1);

        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, up), Action::Moved);
        assert_eq!(app.selected, first);
    }

    /// The terminal owns no clipboard, so it says so instead of pretending
    /// that it copied anything.
    #[test]
    fn the_copy_command_prints_the_path_and_says_it_has_no_clipboard() {
        let mut app = app_with("main");
        let selected = app.selected_path().expect("a result is selected");
        assert!(!app.run_action(LauncherAction::CopyPath));

        let notice = app.notice.as_ref().expect("the notice is there");
        let text = notice.lines.join("\n");
        assert!(text.contains(&selected), "{text}");
        assert!(text.contains("clipboard"), "{text}");
    }

    /// The terminal's menu does not send the user to a key the terminal
    /// cannot send: in the raw mode a POSIX terminal is put in,
    /// Shift+Enter arrives as the same carriage return as Enter, so the
    /// folder is the `>folder` command there.
    #[test]
    fn the_terminal_menu_does_not_advertise_enter_modifiers() {
        let mut app = app_new();
        assert!(!app.run_action(LauncherAction::Menu));
        let notice = app.notice.as_ref().expect("the notice is there");
        let text = notice.lines.join("\n");
        assert!(!text.contains("Ctrl+Enter"), "{text}");
        assert!(!text.contains("Shift+Enter"), "{text}");
        assert!(text.contains(">folder"), "{text}");
    }

    /// A command with nothing to act on says so: it does not do nothing,
    /// and it does not search for the literal text of the line.
    #[test]
    fn a_command_with_nothing_to_act_on_says_so() {
        let mut app = app_with("zzzz");
        assert!(app.results.is_empty());
        assert!(!app.run_action(LauncherAction::CopyPath));

        let notice = app.notice.as_ref().expect("the notice is there");
        assert!(
            notice.lines.join("\n").contains("no result"),
            "{:?}",
            notice.lines
        );
    }

    /// The notices are the vocabulary's, like every other sentence: a
    /// Portuguese launcher says its panels in Portuguese.
    #[test]
    fn the_notices_speak_the_launchers_language() {
        let mut app = app_with("main");
        app.lang = Lang::Portuguese;

        assert!(!app.run_action(LauncherAction::CopyPath));
        let notice = app.notice.as_ref().expect("the notice is there");
        assert_eq!(notice.title, "copiar", "{}", notice.title);
        assert!(
            notice.lines.join("\n").contains("área de transferência"),
            "{:?}",
            notice.lines
        );

        assert!(!app.run_action(LauncherAction::OpenFolder));
        let notice = app.notice.as_ref().expect("the notice is there");
        assert_eq!(notice.title, "pasta", "{}", notice.title);
        assert!(
            notice.lines.join("\n").contains("não abre uma pasta"),
            "{:?}",
            notice.lines
        );

        assert!(!app.run_action(LauncherAction::Preview));
        let notice = app.notice.as_ref().expect("the notice is there");
        assert!(
            notice.title.starts_with("pré-visualização — "),
            "{}",
            notice.title
        );

        // And the rowless notice: the words are the table's.
        let mut app = app_with("zzzz");
        app.lang = Lang::Portuguese;
        assert!(!app.run_action(LauncherAction::CopyPath));
        let notice = app.notice.as_ref().expect("the notice is there");
        assert_eq!(notice.title, "nada sobre o que agir", "{}", notice.title);
        assert!(
            notice
                .lines
                .join("\n")
                .contains("nenhum resultado selecionado"),
            "{:?}",
            notice.lines
        );
    }

    #[test]
    fn the_menu_command_lists_the_actions_with_their_keys() {
        let mut app = app_new();
        assert!(!app.run_action(LauncherAction::Menu));

        let notice = app.notice.as_ref().expect("the notice is there");
        let text = notice.lines.join("\n");
        for command in rgy_launcher::COMMANDS {
            assert!(text.contains(&format!(">{}", command.name)), "{text}");
        }
        assert!(text.contains("Ctrl+P"), "{text}");
    }

    /// The menu's two columns are a table: the command, a space, the key,
    /// and then what it does.
    ///
    /// `>settings` is the longest command and it used to eat the space
    /// between the columns: the row read `>settings>settings`, a command
    /// nobody can type, beside the key that does not do it.
    #[test]
    fn the_menu_rows_have_a_space_between_the_command_and_its_key() {
        let mut app = app_new();
        assert!(!app.run_action(LauncherAction::Menu));

        let notice = app.notice.as_ref().expect("the notice is there");
        assert!(notice.lines.len() > rgy_launcher::COMMANDS.len());
        for (line, command) in notice
            .lines
            .iter()
            .take(rgy_launcher::COMMANDS.len())
            .zip(rgy_launcher::COMMANDS.iter())
        {
            let name = format!(">{}", command.name);
            assert!(line.starts_with(&name), "{line}");
            let rest = &line[name.len()..];
            assert!(
                rest.starts_with(' '),
                "the command and its key ran together: {line:?}"
            );
            let key = shortcut(command.action, false);
            assert!(
                rest.trim_start().starts_with(key),
                "the key column does not carry {key}: {line:?}"
            );
        }
    }

    /// The legend lists the keys the field answers to.
    ///
    /// A key the user cannot find is a key the user does not press, and the
    /// window's help panel lists the same map: the user's own shortcuts,
    /// with the words the model owns.
    #[test]
    fn the_legend_lists_the_field_s_keys() {
        let mut app = app_new();
        assert!(!app.run_action(LauncherAction::Menu));

        let notice = app.notice.as_ref().expect("the notice is there");
        let text = notice.lines.join("\n");
        // The platform's own keys.
        assert!(text.contains("← → Home End"), "{text}");
        assert!(text.contains("Tab"), "{text}");
        assert!(text.contains("Ctrl+C"), "{text}");
        // And the user's own: the word is the model's, and the key is the
        // one the file holds.
        assert!(text.contains("Ctrl+W"), "{text}");
        assert!(text.contains("deletes the word before the caret"), "{text}");
        assert!(text.contains("the query used before this one"), "{text}");
    }

    /// The in-process search answers in the name layer.
    ///
    /// The layer is the answer's and not the previous one's: a search over
    /// the index in this process is a search over the names, whatever the
    /// answer before it was.
    #[test]
    fn the_in_process_search_answers_in_the_name_layer() {
        let mut app = app_new();
        app.layer = Some(Layer::Content);
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        assert_eq!(app.layer, Some(Layer::Names), "the layer is this answer's");
    }

    /// The menu is the launcher's legend, and it opens where the legend is
    /// wanted: the empty box the launcher starts with, before there is any
    /// row to act on. It acts on no row, so "nothing to act on" is the one
    /// answer it cannot give.
    #[test]
    fn the_menu_opens_with_no_result_selected() {
        let mut app = app_with("zzzz");
        assert!(app.results.is_empty());
        assert!(!app.run_action(LauncherAction::Menu));
        let notice = app.notice.as_ref().expect("the menu is there");
        assert_eq!(notice.title, Text::for_lang(Lang::English).notice_keys);
        assert!(notice.lines.join("\n").contains(">copy"));

        // And the title is the language's, like every other word the two
        // faces say.
        let mut app = app_with("zzzz");
        app.lang = Lang::Portuguese;
        assert!(!app.run_action(LauncherAction::Menu));
        let notice = app.notice.as_ref().expect("the menu is there");
        assert_eq!(notice.title, Text::for_lang(Lang::Portuguese).notice_keys);
    }

    /// The preview shows the head of the file — when the machine has read
    /// it.
    ///
    /// The read is the machine's work and it happens on the previewer's
    /// thread, so the panel says it is being read and the answer lands
    /// when it is ready.
    #[test]
    fn the_preview_command_shows_the_head_of_the_file() {
        let path =
            std::env::temp_dir().join(format!("rgy-search-ui-notes-{}.txt", std::process::id()));
        std::fs::write(&path, "first line\nsecond line\n").expect("the file is written");
        let mut app = app_new();
        app.results = vec![path.to_string_lossy().into_owned()];
        assert!(!app.run_action(LauncherAction::Preview));

        // The panel says it is being read.
        let reading = app.notice.as_ref().expect("the notice is there");
        assert!(reading.lines.join("\n").contains("reading"), "{reading:?}");

        // And the answer lands.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.previewing.is_some() {
            app.take_news();
            assert!(
                std::time::Instant::now() < deadline,
                "the preview never arrived"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = std::fs::remove_file(&path);

        let notice = app.notice.as_ref().expect("the notice is there");
        let text = notice.lines.join("\n");
        assert!(text.contains("first line"), "{text}");
    }

    /// The notice is drawn where the results were: the panel is over the
    /// list, the way the window's preview is over the window's results.
    #[test]
    fn the_notice_is_drawn_where_the_results_were() {
        let mut app = app_with("main");
        app.run_action(LauncherAction::CopyPath);
        let rows = frame(&mut app, 60, 10);
        let text: String = rows.iter().map(|(_, t)| t.as_str()).collect();
        assert!(text.contains("clipboard"), "{text}");
    }

    /// `Escape` closes the panel before it asks about the session — the
    /// order the window uses.
    #[test]
    fn escape_closes_the_notice_before_the_session() {
        let mut app = app_with("main");
        app.run_action(LauncherAction::CopyPath);
        assert!(app.has_notice());

        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, esc), Action::None);
        assert!(!app.has_notice());
        // And `Esc` does not end the session any more: the first one with
        // no panel stamps the press, the second (within the window) asks
        // with the box — and nothing ends the session but the box's own
        // "leave".
        assert_eq!(handle_key(&mut app, esc), Action::None);
        assert!(app.exit.is_none(), "one bare Esc only stamps the press");
        assert_eq!(handle_key(&mut app, esc), Action::None);
        assert!(app.exit.is_some(), "the second bare Esc asks");
    }

    /// An edit takes the notice away: the user is doing something else
    /// now, and the panel was about the last thing.
    #[test]
    fn an_edit_takes_the_notice_away() {
        let mut app = app_with("main");
        app.run_action(LauncherAction::CopyPath);
        assert!(app.has_notice());

        let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert!(!app.has_notice());
    }

    #[test]
    fn the_footer_stays_within_the_terminal_width() {
        for width in [MIN_WIDTH, 60, 100, 200] {
            let app = app_with("ext:rs");
            assert_eq!(
                display_width(&app.footer_line(width)),
                width,
                "footer overflowed at width {width}"
            );
        }
    }

    // --- the machine behind the actions ---------------------------------

    use std::cell::RefCell;
    use std::rc::Rc;

    /// A machine that records what it was asked to do, for the tests below.
    struct MockRunner {
        /// Every call, in order, so a test can hold the actions to it.
        calls: Rc<RefCell<Vec<String>>>,
        /// The store the settings panel reads and writes.
        settings: Rc<RefCell<Settings>>,
        /// The queries the machine hands out.
        queries: Rc<RefCell<Queries>>,
        /// The stars the machine hands out and is given back.
        stars: Rc<RefCell<rgy_launcher::Stars>>,
        /// The bundle `import_bundle` answers with: `None` is a machine whose
        /// file does not parse, and the refusal is the whole of it.
        bundle: Option<crate::Bundle>,
    }

    impl Runner for MockRunner {
        fn available(&self) -> bool {
            true
        }

        fn open(&self, path: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("open:{path}"));
            Ok(())
        }

        fn open_folder(&self, path: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("folder:{path}"));
            Ok(())
        }

        fn copy_path(&self, path: &str) -> Result<&'static str, String> {
            self.calls.borrow_mut().push(format!("copy:{path}"));
            Ok(rgy_launcher::text::Text::for_lang(Lang::English).notice_copied)
        }

        fn paste_text(&self) -> Option<String> {
            Some("pasted text".to_string())
        }

        fn settings(&self) -> Settings {
            self.calls.borrow_mut().push("settings".to_string());
            self.settings.borrow().clone()
        }

        fn save_settings(&self, settings: &Settings) -> Result<(), String> {
            *self.settings.borrow_mut() = settings.clone();
            self.calls.borrow_mut().push("save".to_string());
            Ok(())
        }

        fn queries(&self) -> Queries {
            self.queries.borrow().clone()
        }

        fn save_queries(&self, queries: &Queries) -> Result<(), String> {
            self.calls
                .borrow_mut()
                .push(format!("save-queries:{}", queries.entries().join("|")));
            Ok(())
        }

        fn stars(&self) -> rgy_launcher::Stars {
            self.stars.borrow().clone()
        }

        fn save_stars(&self, stars: &rgy_launcher::Stars) -> Result<(), String> {
            *self.stars.borrow_mut() = stars.clone();
            self.calls
                .borrow_mut()
                .push(format!("save-stars:{}", stars.paths().join("|")));
            Ok(())
        }

        fn stop_daemon(&self) -> Result<String, String> {
            self.calls.borrow_mut().push("stop-daemon".to_string());
            Ok("the daemon was stopped and every searchd was closed".to_string())
        }

        fn delete_index(&self) -> Result<crate::Deleted, String> {
            self.calls.borrow_mut().push("delete-index".to_string());
            Ok(crate::Deleted::Files(3))
        }

        fn export_bundle(
            &self,
            settings: &Settings,
            stars: &rgy_launcher::Stars,
        ) -> Result<String, String> {
            self.calls.borrow_mut().push(format!(
                "export:{}:{}",
                settings.overlay.width,
                stars.paths().join("|")
            ));
            Ok(String::from("/cache/rgy/rgy-export.tsv"))
        }

        fn import_bundle(&self) -> Result<crate::Bundle, String> {
            self.calls.borrow_mut().push("import".to_string());
            match &self.bundle {
                Some(bundle) => Ok(bundle.clone()),
                None => Err(String::from("the bundle has a header and no section")),
            }
        }
    }

    /// Put a mock machine behind an app, sharing its call log and store.
    fn with_runner(
        app: App,
        calls: Rc<RefCell<Vec<String>>>,
        settings: Rc<RefCell<Settings>>,
    ) -> App {
        with_runner_and_stars(
            app,
            calls,
            settings,
            Rc::new(RefCell::new(rgy_launcher::Stars::new())),
        )
    }

    /// Put a mock machine behind an app, sharing its stars as well.
    fn with_runner_and_stars(
        mut app: App,
        calls: Rc<RefCell<Vec<String>>>,
        settings: Rc<RefCell<Settings>>,
        stars: Rc<RefCell<rgy_launcher::Stars>>,
    ) -> App {
        app.settings = settings.borrow().clone();
        app.runner = Box::new(MockRunner {
            calls,
            settings,
            queries: Rc::new(RefCell::new(Queries::new())),
            stars,
            bundle: None,
        });
        app
    }

    /// `>open` with a machine really opens the path and the session stays:
    /// ending it is the picker's `Enter`, not an action.
    #[test]
    fn open_with_a_runner_really_opens_and_stays() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        let path = app.selected_path().expect("a result is selected");
        assert!(!app.run_action(LauncherAction::Open), "the session stays");
        assert!(
            calls.borrow().iter().any(|c| c == &format!("open:{path}")),
            "the runner was asked to open the path: {:?}",
            calls.borrow()
        );
        let notice = app.notice.as_ref().expect("the outcome is there");
        assert!(
            notice.lines.join("\n").contains("opened"),
            "{:?}",
            notice.lines
        );
    }

    /// `>folder` and `>copy` reach the machine's calls, not a refusal.
    #[test]
    fn folder_and_copy_with_a_runner_really_run() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        let path = app.selected_path().expect("a result is selected");

        assert!(!app.run_action(LauncherAction::OpenFolder));
        assert!(!app.run_action(LauncherAction::CopyPath));
        assert!(
            calls
                .borrow()
                .iter()
                .any(|c| c == &format!("folder:{path}")),
            "{:?}",
            calls.borrow()
        );
        assert!(
            calls.borrow().iter().any(|c| c == &format!("copy:{path}")),
            "{:?}",
            calls.borrow()
        );
    }

    /// The two new control keys, and `Control+C` asks before it leaves.
    #[test]
    fn the_new_control_keys_do_their_actions_and_control_c_asks() {
        let mut app = app_new();
        let ctrl = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        assert_eq!(
            handle_key(&mut app, ctrl('o')),
            Action::Run(LauncherAction::Open)
        );
        assert_eq!(
            handle_key(&mut app, ctrl('s')),
            Action::Run(LauncherAction::Settings)
        );
        assert_eq!(handle_key(&mut app, ctrl('c')), Action::None);
        assert!(app.exit.is_some(), "Ctrl+C asks whether to leave");
    }

    /// A plain `Enter` on a result is the picker's answer, not an action.
    #[test]
    fn enter_on_a_result_chooses_it() {
        let mut app = app_with("main");
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, enter), Action::Choose);
    }

    /// `Ctrl+V` inserts the machine's text into the field.
    #[test]
    fn control_v_pastes_the_runners_text() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_new(), calls, store);
        let key = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "pasted text");
    }

    /// `Ctrl+K` with a selected result opens an interactive menu: the
    /// arrows move the highlight, `Enter` runs the highlighted action and
    /// closes the menu, and `Esc` closes it without quitting the session.
    #[test]
    fn control_k_opens_an_interactive_menu() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls, store);
        let ctrl_k = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert_eq!(
            handle_key(&mut app, ctrl_k),
            Action::Run(LauncherAction::Menu)
        );
        app.run_action(LauncherAction::Menu);

        assert!(
            app.action_menu.is_some(),
            "the menu is a panel, not a notice"
        );
        assert!(app.notice.is_none());
        let first = app.action_menu.as_ref().expect("the menu").actions[0];
        assert_eq!(first, LauncherAction::Open);
        assert_eq!(app.action_menu.as_ref().expect("the menu").selected, 0);

        assert_eq!(
            panel_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Some(Action::None)
        );
        assert_eq!(app.action_menu.as_ref().expect("the menu").selected, 1);
        assert_eq!(
            panel_key(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            Some(Action::None)
        );
        assert_eq!(app.action_menu.as_ref().expect("the menu").selected, 0);

        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(panel_key(&mut app, enter), Some(Action::Run(first)));
        assert!(app.action_menu.is_none(), "Enter closes the menu");

        // Reopen it: `Esc` through the normal `handle_key` closes a panel
        // without quitting, because `has_notice()` covers every panel.
        app.run_action(LauncherAction::Menu);
        assert!(app.has_notice());
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, esc), Action::None);
        assert!(!app.has_notice(), "Esc closed the menu");
        assert!(app.action_menu.is_none());
    }

    /// The settings are an editable panel: a step changes a value and
    /// writes the store, and `Esc` closes the panel.
    #[test]
    fn settings_opens_an_editable_panel_and_right_saves() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        assert_eq!(app.settings_panel, Some(0));
        assert!(app.notice.is_none());

        // Row 0 is the overlay theme: `Right` steps the template and saves.
        let before = app.settings.overlay.palette.template.clone();
        assert_eq!(
            panel_key(&mut app, KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)),
            Some(Action::None)
        );
        assert_ne!(
            app.settings.overlay.palette.template, before,
            "the value changed"
        );
        assert!(
            calls.borrow().iter().any(|c| c == "save"),
            "the store was written: {:?}",
            calls.borrow()
        );

        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, esc), Action::None);
        assert!(!app.has_notice());
    }

    /// A row the hand-edited file holds does not step and saves nothing,
    /// and the defaults leave its value where the file put it.
    #[test]
    fn a_held_row_does_not_step_and_survives_the_defaults() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        app.held.set("overlay.theme", "nord");
        app.held.apply(&mut app.settings);

        app.adjust_setting(1);
        assert_eq!(app.settings.overlay.palette.template, "nord");
        assert!(!calls.borrow().iter().any(|c| c == "save"));
        let notice = app.notice.as_ref().expect("the refusal is said");
        assert!(notice.lines.join("\n").contains("settings.json"));

        app.settings_panel = Some(SETTINGS.len() - 1);
        app.adjust_setting(1);
        assert_eq!(app.settings.overlay.palette.template, "nord");
        assert!(calls.borrow().iter().any(|c| c == "save"));
    }

    /// The regression for the fallback: without a machine `>copy` still
    /// says the terminal owns no clipboard, and never claims a copy.
    #[test]
    fn with_no_runner_copy_still_says_the_terminal_has_no_clipboard() {
        let mut app = app_with("main");
        assert!(!app.run_action(LauncherAction::CopyPath));
        let notice = app.notice.as_ref().expect("the notice is there");
        assert!(
            notice.lines.join("\n").contains("clipboard"),
            "{:?}",
            notice.lines
        );
    }

    /// The panel shows a row per action, with the shortcuts that do it
    /// now.
    ///
    /// The rows are the map: the user reads which key does what without
    /// opening the file, and the terminal's copy of the window's panel
    /// has to say the same thing — two panels that carry two maps are
    /// two products.
    #[test]
    fn the_panel_shows_a_row_per_action_with_the_shortcuts_that_do_it() {
        let app = app_new();
        let rows = app.settings_rows();
        // A row per action: the actions are the launcher's own, and the
        // panel carries one row for each of them.
        let key_rows = SETTINGS
            .iter()
            .filter(|setting| matches!(setting, Setting::Key(_)))
            .count();
        assert_eq!(key_rows, Binding::ALL.len(), "a row per action");
        // And every action's row says its own shortcuts, spelled as the
        // screen spells them.
        for binding in Binding::ALL {
            let label = Setting::label(*binding, Text::for_lang(Lang::English));
            let said = app
                .settings
                .bindings
                .shortcuts_of(*binding)
                .iter()
                .map(|shortcut| shortcut.spelled())
                .collect::<Vec<_>>()
                .join(" ");
            let expected = if said.is_empty() {
                "—".to_string()
            } else {
                said
            };
            let row = rows.iter().find(|(name, _)| *name == label);
            assert_eq!(
                row.map(|(_, value)| value.as_str()),
                Some(expected.as_str()),
                "{label} says the shortcuts that do it now"
            );
        }
        // The word deletion has two spellings, and the row carries both.
        let row = rows
            .iter()
            .find(|(label, _)| *label == "delete word")
            .expect("the word is a row");
        assert_eq!(row.1, "Ctrl+W Ctrl+Backspace", "the two spellings");
    }

    /// A step on a binding row starts the capture, and the key the user
    /// presses is bound to the action.
    ///
    /// The row says which shortcut does it now, the step of the row is
    /// the capture, and the key the user presses is the one that will:
    /// the shortcut it names is bound to the action, and the action
    /// keeps the other shortcuts it had.
    #[test]
    fn a_step_on_a_binding_row_captures_the_key_that_will_do_it() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        let row = SETTINGS
            .iter()
            .position(|setting| *setting == Setting::Key(Binding::Clear))
            .expect("the clear is a row");
        app.settings_panel = Some(row);
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(panel_key(&mut app, right), Some(Action::None));
        assert_eq!(
            app.capturing,
            Some(Binding::Clear),
            "the panel waits for the key"
        );
        // And the row says what it is waiting for.
        let rows = app.settings_rows();
        let value = rows
            .iter()
            .find(|(label, _)| *label == "clear")
            .map(|(_, value)| value.as_str());
        assert_eq!(value, Some("press a key…"), "the row says it");
        // The key the user presses is the one that will do it.
        let ctrl_w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(panel_key(&mut app, ctrl_w), Some(Action::None));
        assert_eq!(app.capturing, None, "the capture is over");
        assert_eq!(
            app.settings.bindings.action_of(Shortcut::CtrlW),
            Some(Binding::Clear),
            "the key does the thing the user gave it"
        );
        assert_eq!(
            app.settings.bindings.action_of(Shortcut::CtrlBackspace),
            Some(Binding::DeleteWord),
            "and the word keeps the shortcut it had"
        );
        assert!(
            calls.borrow().iter().any(|c| c == "save"),
            "the file was written: {:?}",
            calls.borrow()
        );
    }

    /// A key the launcher does not know is refused with a sentence, and
    /// the panel keeps waiting.
    ///
    /// The user pressed the wrong key, not the wrong action: the capture
    /// is still there, and a key that does nothing and says nothing is a
    /// key the user presses again. `Escape` gives the capture up and
    /// leaves the panel as it was.
    #[test]
    fn a_key_the_launcher_does_not_know_is_refused_and_the_panel_keeps_waiting() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        let row = SETTINGS
            .iter()
            .position(|setting| *setting == Setting::Key(Binding::Clear))
            .expect("the clear is a row");
        app.settings_panel = Some(row);
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(panel_key(&mut app, right), Some(Action::None));

        // A plain letter is not one of the launcher's own shortcuts.
        let letter = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE);
        assert_eq!(panel_key(&mut app, letter), Some(Action::None));
        assert_eq!(
            app.capturing,
            Some(Binding::Clear),
            "the panel keeps waiting"
        );
        let notice = app.notice.as_ref().expect("the refusal is said");
        assert!(
            notice.lines.join("\n").contains("not one"),
            "the panel says why: {:?}",
            notice.lines
        );
        // And it is on the screen: the refusal is under the title, where
        // the user is looking.
        let panel = app.panel_rows(80, 24).expect("the panel is there");
        assert!(
            panel
                .iter()
                .any(|line| strip_ansi(line).contains("not one")),
            "the panel says it: {panel:?}"
        );
        assert!(
            !calls.borrow().iter().any(|c| c == "save"),
            "and nothing was written: {:?}",
            calls.borrow()
        );

        // And Escape gives the capture up.
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(panel_key(&mut app, esc), Some(Action::None));
        assert_eq!(app.capturing, None, "the capture is over");
        assert!(app.settings_panel.is_some(), "the panel is still open");
    }

    /// A binding row the hand-edited file holds does not step.
    ///
    /// The file's keys are read-only to the panel: a panel that appeared
    /// to change one would show a value that is gone at the next start.
    /// A binding row is about the shortcuts of one action, and the file
    /// may hold any of them.
    #[test]
    fn a_binding_row_the_file_holds_does_not_step() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        app.held.set("shortcut.ctrl+u", "clear");
        app.held.apply(&mut app.settings);

        let row = SETTINGS
            .iter()
            .position(|setting| *setting == Setting::Key(Binding::Clear))
            .expect("the clear is a row");
        app.settings_panel = Some(row);
        // The row says the file holds it.
        let rows = app.settings_rows();
        let value = rows
            .iter()
            .find(|(label, _)| *label == "clear")
            .map(|(_, value)| value.as_str());
        assert_eq!(value, Some("Ctrl+U [json]"), "the file holds it");
        // And it does not step: the capture does not start and nothing is
        // written.
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(panel_key(&mut app, right), Some(Action::None));
        assert_eq!(app.capturing, None, "the capture did not start");
        assert!(
            !calls.borrow().iter().any(|c| c == "save"),
            "and nothing was written: {:?}",
            calls.borrow()
        );
    }

    /// The panel shows the row it lit, and scrolls to it.
    ///
    /// The settings panel has more rows than a short terminal is tall, and
    /// a panel that cannot show the row the arrows are on is a panel the
    /// user steers blind.
    #[test]
    fn the_panel_shows_the_row_it_lit() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls, store);
        app.run_action(LauncherAction::Settings);
        // The way back is an advanced-only row now, so the mode is turned on
        // to reach it: it is the row that undoes everything, and a panel in
        // normal mode does not offer it.
        app.app.set_advanced(true);
        // The last row is the defaults, and it is below the fold of a
        // short terminal. It is the last row of the panel's **own** list:
        // the fixed rows are followed by the tabs' rows and then the way
        // back, so its place is not `SETTINGS`' own last index.
        let last = app.panel_setting_rows().len() - 1;
        app.settings_panel = Some(last);
        let panel = app.panel_rows(80, 16).expect("the panel is there");
        let shown: Vec<String> = panel.iter().map(|line| strip_ansi(line)).collect();
        assert!(
            shown.iter().any(|line| line.contains("restore defaults")),
            "the row it lit is on the screen: {shown:?}"
        );
        // And the panel is no taller than the room it has.
        assert!(
            panel.len() <= 16 - 4,
            "the panel fits the room: {} lines",
            panel.len()
        );
    }

    /// The panel's map and the field's behaviour are one thing.
    ///
    /// The file is the user's and both faces read it: the row says which
    /// shortcut does the action now, and that shortcut does it. A panel
    /// that says one thing and a field that does another is a launcher
    /// the user cannot trust.
    #[test]
    fn the_panel_says_the_key_that_does_the_thing_and_the_key_does_it() {
        let mut app = app_with("one two three");
        // The panel's map: the word deletion is `Ctrl+W` and
        // `Ctrl+Backspace`.
        let rows = app.settings_rows();
        let value = rows
            .iter()
            .find(|(label, _)| *label == "delete word")
            .map(|(_, value)| value.as_str());
        assert_eq!(value, Some("Ctrl+W Ctrl+Backspace"), "the map");
        // And the key does it.
        let ctrl_w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, ctrl_w), Action::Edited);
        assert_eq!(app.input, "one two ", "the word before the caret is gone");

        // A shortcut the file gave to another action does that action,
        // and the panel says so.
        let mut app = app_with("one two three");
        app.settings
            .bindings
            .bind(Shortcut::CtrlU, Binding::DeleteWord);
        let rows = app.settings_rows();
        let value = rows
            .iter()
            .find(|(label, _)| *label == "delete word")
            .map(|(_, value)| value.as_str());
        assert_eq!(
            value,
            Some("Ctrl+W Ctrl+Backspace Ctrl+U"),
            "the map says the three"
        );
        let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, ctrl_u), Action::Edited);
        assert_eq!(app.input, "one two ", "the word is gone, not the field");
    }

    /// Feed a run of terminal bytes into the app, the way the read loop does.
    ///
    /// The bytes go through the terminal's own decoder, so the test proves
    /// what a terminal sends and not what a copy of the decoder says.
    fn paste(app: &mut App, bytes: &[u8]) {
        let mut pending = bytes.to_vec();
        let mut decoder = term::Decoder::new();
        while !pending.is_empty() {
            match decoder.decode(&pending, true) {
                term::Decoded::Key(key, used) => {
                    handle_key(app, key);
                    pending.drain(..used);
                }
                term::Decoded::Unknown(used) => {
                    pending.drain(..used);
                }
                term::Decoded::Incomplete => break,
            }
        }
    }

    /// The bytes a terminal writes around a bracketed paste.
    fn burst(text: &str) -> Vec<u8> {
        let mut bytes = b"\x1b[200~".to_vec();
        bytes.extend_from_slice(text.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    }

    /// A paste that carries a line break does not break the frame.
    ///
    /// The field is one line and the frame is painted one row at a time: a
    /// character that moves the cursor down puts the rest of the row on the
    /// row below, and the frame the user is looking at is not the frame the
    /// program drew. The bytes are what a terminal sends for a bracketed
    /// paste of two lines.
    #[test]
    fn a_paste_with_a_line_break_does_not_break_the_frame() {
        let mut app = app_new();
        paste(&mut app, &burst("one\ntwo"));
        assert_eq!(app.input, "one two", "the line break is a space");

        let mut buf: Vec<u8> = Vec::new();
        app.draw(&mut buf, FRAME).expect("draw");
        let raw = String::from_utf8(buf).expect("utf-8");
        assert!(
            !raw.contains('\n'),
            "the frame is painted one row at a time, and a line break in it \
             puts the rest of the row on the row below: {raw:?}"
        );
    }

    /// A paste that carries an escape does not drive the terminal.
    ///
    /// The bytes of a paste are text the user copied, and the terminal reads
    /// an escape in them as an escape: a paste of `\e[2J` would clear the
    /// screen the user is looking at, and a paste of `\e]52;…` would put
    /// something on the clipboard. The escape is not text, so it is not in
    /// the field; the text around it is.
    #[test]
    fn a_paste_carrying_an_escape_does_not_reach_the_terminal() {
        let mut app = app_new();
        paste(&mut app, &burst("\x1b[2Jinvoice"));
        assert_eq!(app.input, "[2Jinvoice", "the escape is not in the field");

        let mut buf: Vec<u8> = Vec::new();
        app.draw(&mut buf, FRAME).expect("draw");
        let raw = String::from_utf8(buf).expect("utf-8");
        assert!(
            !raw.contains("\x1b[2J"),
            "the paste's escape reached the terminal: {raw:?}"
        );
    }

    /// The history is walked with the keys the launcher's own file names.
    ///
    /// `Ctrl+Up` and `Ctrl+Down` are the window's keys for the queries used
    /// before, and the terminal's own panel lists them as rows of the same
    /// map: a key the panel shows and the terminal ignores is a key the
    /// user presses for nothing.
    #[test]
    fn the_terminal_walks_the_queries_the_user_used() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("invoice"), calls, store);
        app.queries = Queries::load(["one", "two", "three"]);

        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL);
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL);

        assert_eq!(handle_key(&mut app, up), Action::Edited, "the walk moved");
        assert_eq!(app.input, "three", "the newest query comes first");
        assert_eq!(app.caret, app.input_len(), "and the caret is at its end");

        assert_eq!(handle_key(&mut app, up), Action::Edited);
        assert_eq!(app.input, "two", "the walk goes on");

        assert_eq!(handle_key(&mut app, down), Action::Edited);
        assert_eq!(app.input, "three", "and comes back");
    }

    /// Past the newest the field is what the user was typing.
    ///
    /// The half-typed query is not lost for having looked at the history,
    /// and a walk with nothing to walk changes nothing and asks nothing.
    #[test]
    fn past_the_newest_the_field_is_what_the_user_was_typing() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("invoice"), calls, store);
        app.queries = Queries::load(["one", "two"]);

        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL);
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL);

        handle_key(&mut app, up);
        assert_eq!(app.input, "two", "the newest query");
        handle_key(&mut app, down);
        assert_eq!(app.input, "invoice", "and the draft is back");

        // And a history with nothing in it asks nothing.
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("invoice"), calls, store);
        assert_eq!(handle_key(&mut app, up), Action::None, "nothing to walk");
        assert_eq!(app.input, "invoice", "and the field is as it was");
    }

    /// The panel takes the history rows back.
    ///
    /// The capture is the panel's way of binding a key to an action, and a
    /// row that refuses to be captured is a row the user cannot rebind.
    #[test]
    fn the_panel_captures_the_history_rows() {
        for binding in [Binding::HistoryOlder, Binding::HistoryNewer] {
            let calls = Rc::new(RefCell::new(Vec::new()));
            let store = Rc::new(RefCell::new(Settings::default()));
            let mut app = with_runner(app_with("main"), calls, store);
            app.run_action(LauncherAction::Settings);
            let row = SETTINGS
                .iter()
                .position(|setting| *setting == Setting::Key(binding))
                .expect("the row is there");
            app.settings_panel = Some(row);
            app.adjust_setting(1);
            assert_eq!(
                app.capturing,
                Some(binding),
                "the panel waits for the key that does it"
            );
        }
    }

    /// The notice carries the word the machine asked for.
    ///
    /// A machine that says the path was written to the terminal's
    /// clipboard must not see the notice say that the clipboard has it:
    /// the sentence is the machine's, because only the machine knows what
    /// it did.
    #[test]
    fn the_notice_carries_the_machines_own_word() {
        /// A machine whose clipboard is the terminal's.
        struct TerminalWord;

        impl Runner for TerminalWord {
            fn available(&self) -> bool {
                true
            }

            fn open(&self, _path: &str) -> Result<(), String> {
                Ok(())
            }

            fn open_folder(&self, _path: &str) -> Result<(), String> {
                Ok(())
            }

            fn copy_path(&self, _path: &str) -> Result<&'static str, String> {
                Ok(rgy_launcher::text::Text::for_lang(Lang::English).notice_copied_terminal)
            }

            fn paste_text(&self) -> Option<String> {
                None
            }

            fn settings(&self) -> Settings {
                Settings::default()
            }

            fn save_settings(&self, _settings: &Settings) -> Result<(), String> {
                Ok(())
            }
        }

        let mut app = app_with("main");
        app.runner = Box::new(TerminalWord);
        let path = app.selected_path().expect("a result is selected");
        assert!(!app.run_action(LauncherAction::CopyPath));
        let notice = app.notice.as_ref().expect("the notice is there");
        let said = notice.lines.join("\n");
        assert!(said.contains("the terminal's clipboard"), "{said}");
        assert!(
            !said.contains("copied"),
            "the machine's word, not another: {said}"
        );
        assert!(said.contains(&path), "and the path is in it: {said}");
    }

    /// The panel carries the zoom, the window's picture and all.
    ///
    /// The panel is the map of one file both faces read, and the zoom is
    /// in that file: a row that is in the window's panel and not in the
    /// terminal's is a setting the user reaches from one face only.
    #[test]
    fn the_panel_carries_the_zoom() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);

        let rows = app.settings_rows();
        let zoom = rows
            .iter()
            .find(|(label, _)| *label == "zoom")
            .map(|(_, value)| value.clone());
        assert_eq!(zoom.as_deref(), Some("100%"), "the row is there");

        // And a step moves it, the way the window's step moves it.
        let row = SETTINGS
            .iter()
            .position(|setting| *setting == Setting::Zoom)
            .expect("the row is there");
        app.settings_panel = Some(row);
        app.adjust_setting(1);
        assert_eq!(app.settings.overlay.zoom, 110, "the zoom stepped");
    }

    /// The panel carries the side of the `+`, the window's mark and all.
    ///
    /// The terminal draws no `+`, so the row writes the file the window
    /// draws from — the way the zoom's row does — and says which side that
    /// is in the language the panel speaks. A row that is in the window's
    /// panel and not in the terminal's is a setting the user reaches from
    /// one face only.
    #[test]
    fn the_panel_carries_the_side_of_the_plus() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);

        let side_of = |app: &App| {
            app.settings_rows()
                .iter()
                .find(|(label, _)| *label == "the + of the tabs")
                .map(|(_, value)| value.clone())
        };
        assert_eq!(
            side_of(&app).as_deref(),
            Some("right"),
            "the row is there, and says the side it starts at"
        );

        let row = app
            .settings
            .rows()
            .iter()
            .position(|setting| *setting == Setting::Plus)
            .expect("the row is there");
        app.settings_panel = Some(row);
        app.adjust_setting(1);
        assert_eq!(
            app.settings.plus,
            rgy_launcher::PlusSide::Left,
            "a step is the other end"
        );
        assert_eq!(
            side_of(&app).as_deref(),
            Some("left"),
            "and the row says the side it is at now"
        );
        // A step back is the end it started at: two ends and nothing between.
        app.adjust_setting(-1);
        assert_eq!(app.settings.plus, rgy_launcher::PlusSide::Right);
    }

    /// A name with a character that takes two cells keeps its head.
    ///
    /// The room is measured in cells: a CJK ideograph is two cells wide,
    /// and a room counted in characters cuts the name before its head
    /// reaches the screen — the row said `…t` where the name was
    /// `一文.txt`.
    #[test]
    fn a_name_with_a_wide_character_keeps_its_head() {
        let mut app = app_new();
        app.results = vec!["C:\\docs\\一文.txt".to_string()];
        app.matched = vec![vec![]];
        let cell = strip_ansi(&app.result_cell(0, 40));
        // Every row carries a mark in front of its name, so the name is
        // what follows the mark and not what starts the row.
        let name = cell
            .strip_prefix(STAR_MARK_OFF)
            .expect("the row carries the mark in front of its name");
        assert!(
            name.starts_with("一文"),
            "the name keeps its head: {cell:?}"
        );
    }

    /// The name is cut the same way, matched or not.
    ///
    /// A row that shows one end of a name when the query does not match
    /// and the other end when it does is a row that jumps about as the
    /// user types: the cut is the model's own, in the middle, the way the
    /// window cuts it.
    #[test]
    fn a_long_name_is_cut_the_same_way_matched_or_not() {
        let mut app = app_new();
        app.results = vec!["C:\\docs\\a_very_long_file_name_that_does_not_fit.txt".to_string()];
        app.matched = vec![vec![]];
        let unmatched = strip_ansi(&app.result_cell(0, 30));
        app.matched = vec![vec![0, 1, 2]];
        let matched = strip_ansi(&app.result_cell(0, 30));
        assert_eq!(
            unmatched, matched,
            "the name is cut the same way: {unmatched:?} / {matched:?}"
        );
    }

    /// An escape in a name does not move the mark the query left.
    ///
    /// The marks are the characters the engine matched, counted on the
    /// name as the disk has it: an escape in the name does not shift them
    /// onto another character.
    #[test]
    fn an_escape_in_a_name_does_not_move_the_match() {
        let mut app = app_new();
        // The name is `ab` + an escape + `cd.txt`, and the engine matched
        // the `c` — the seventh character of the name as it is on the
        // disk, the escape and its three characters counted.
        app.results = vec!["C:\\docs\\ab\u{1b}[2Jcd.txt".to_string()];
        app.matched = vec![vec![6]];
        let cell = app.result_cell(0, 60);
        // The colour the matched characters are in.
        let marked = "x".with(app.palette.matched).to_string();
        let escape = marked.split('x').next().unwrap_or("").to_string();
        assert!(
            cell.contains(&format!("{escape}c")),
            "the character that matched is the one the engine said: {cell:?}"
        );
        assert!(
            !cell.contains(&format!("{escape}d")),
            "and not the one after it: {cell:?}"
        );
        assert!(
            !cell.contains("\u{1b}[2J"),
            "and the escape is not in the row: {cell:?}"
        );
    }

    /// A name with an escape in it does not reach the terminal.
    ///
    /// The names come from the disk, and a disk can hold a name with an
    /// escape in it. The terminal reads that escape as an escape: a row
    /// with `\e[2J` in its name cleared the screen the user was looking
    /// at.
    #[test]
    fn a_name_with_an_escape_does_not_reach_the_terminal() {
        let mut app = app_new();
        app.results = vec!["C:\\docs\\evil\u{1b}[2J.txt".to_string()];
        app.matched = vec![vec![]];
        let mut buf: Vec<u8> = Vec::new();
        app.draw(&mut buf, FRAME).expect("draw");
        let raw = String::from_utf8(buf).expect("utf-8");
        assert!(
            !raw.contains("\u{1b}[2J"),
            "the name's escape reached the terminal: {raw:?}"
        );
    }

    /// The preview's content does not reach the terminal either.
    ///
    /// The preview is the file's own bytes, and a file can hold an escape
    /// — a script with colours in it, a log of a terminal session. The
    /// preview shows what the file says; it does not run it.
    #[test]
    fn a_preview_with_an_escape_does_not_reach_the_terminal() {
        let path = std::env::temp_dir().join(format!("rgy-tui-preview-{}.txt", std::process::id()));
        std::fs::write(&path, b"before\x1b[2Jafter\n").expect("the file is written");
        let mut app = app_new();
        app.results = vec![path.to_string_lossy().into_owned()];
        app.matched = vec![vec![]];
        app.run_action(LauncherAction::Preview);
        let mut buf: Vec<u8> = Vec::new();
        app.draw(&mut buf, FRAME).expect("draw");
        let raw = String::from_utf8(buf).expect("utf-8");
        let _ = std::fs::remove_file(&path);
        assert!(
            !raw.contains("\u{1b}[2J"),
            "the preview's escape reached the terminal: {raw:?}"
        );
    }

    /// The query that is remembered is the one the rows answer.
    ///
    /// A command line (`>open`) has its search in the rows, and the rows on
    /// the screen are the answer to the question the opened result came
    /// from. The field's own text is not that question.
    ///
    /// The folder of the result is the answer used too: the window records
    /// the query whose result was opened **or whose folder was**, and the
    /// terminal does the same where the folder really opens. Without a
    /// machine nothing is opened — the terminal prints the folder and says
    /// it cannot open one — and nothing is recorded.
    #[test]
    fn the_query_remembered_is_the_one_the_rows_answer() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        // The field becomes a command line: the rows stay, and they answer
        // the query before it.
        app.input = ">open".to_string();
        app.caret = app.input_len();
        app.search();
        let path = app.selected_path().expect("a result is selected");
        assert!(!app.run_action(LauncherAction::Open), "the session stays");
        assert_eq!(
            app.queries.entries(),
            ["main"],
            "the query of the rows is the one remembered"
        );
        assert!(
            calls
                .borrow()
                .iter()
                .any(|call| call == "save-queries:main"),
            "and the machine was asked to write it: {:?}",
            calls.borrow()
        );
        assert!(
            calls.borrow().iter().any(|c| c == &format!("open:{path}")),
            "the path was opened: {:?}",
            calls.borrow()
        );

        // And the folder of the result is the answer used too.
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("maintenance"), calls.clone(), store);
        assert!(
            !app.run_action(LauncherAction::OpenFolder),
            "the session stays"
        );
        assert_eq!(
            app.queries.entries(),
            ["maintenance"],
            "the query whose folder was opened is remembered"
        );
        assert!(
            calls
                .borrow()
                .iter()
                .any(|call| call == "save-queries:maintenance"),
            "and the machine was asked to write it: {:?}",
            calls.borrow()
        );
    }

    // --- the tabs: presets of the engine's own filters -------------------

    /// The strip of tabs is a row above the prompt, and it is only drawn
    /// when there are two tabs or more.
    ///
    /// One tab is not a choice, so a terminal with a single tab has to look
    /// exactly as it always did: the header, the prompt, the rule, the list
    /// and the footer, in the rows they have always been in.
    #[test]
    fn the_strip_is_drawn_only_when_there_are_two_tabs() {
        let mut one = app_with("main");
        let rows = frame(&mut one, 60, 10);
        assert_eq!(rows.len(), 10, "the frame owns every row");
        assert!(
            rows[1].1.starts_with('❯'),
            "one tab: the prompt is right under the header: {:?}",
            rows[1].1
        );

        let mut two = app_with("main");
        two.tabs = Tabs::of([Tab::of("all"), Tab::with("pdf", "ext:pdf")]);
        let rows = frame(&mut two, 60, 10);
        assert_eq!(rows.len(), 10, "the frame still owns every row");
        assert!(
            rows[1].1.contains("all") && rows[1].1.contains("pdf"),
            "two tabs: the strip names them both: {:?}",
            rows[1].1
        );
        assert!(
            rows[2].1.starts_with('❯'),
            "and the prompt is one row lower: {:?}",
            rows[2].1
        );
        assert_eq!(
            rows[3].1,
            "─".repeat(60),
            "the rule is still under the prompt"
        );
    }

    /// A switch of tab is a different question, so the source is asked
    /// again — with the preset joined to what the user typed.
    #[test]
    fn a_tab_switch_asks_the_source_another_question() {
        let recorder = Recorder::default();
        let mut app = App::with_source(Box::new(recorder.clone()), "/".to_string());
        app.settings.tab_keep_query = false;
        app.tabs = Tabs::of([Tab::of("all"), Tab::with("pdf", "ext:pdf")]);
        app.input = "invoice".to_string();
        app.caret = app.input_len();
        app.search();
        assert_eq!(
            recorder.asked().last().map(String::as_str),
            Some("invoice"),
            "the first tab pre-configures nothing"
        );

        let next = KeyEvent::new(KeyCode::PageDown, KeyModifiers::CONTROL);
        assert_eq!(
            handle_key(&mut app, next),
            Action::Edited,
            "a tab is another question, so it is asked again"
        );
        app.search();
        assert_eq!(
            recorder.asked().last().map(String::as_str),
            Some("ext:pdf invoice"),
            "the preset joins the typed words"
        );

        let previous = KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, previous), Action::Edited);
        app.search();
        assert_eq!(
            recorder.asked().last().map(String::as_str),
            Some("invoice"),
            "and back again"
        );
    }

    /// An empty field is not a question — unless the tab's filters are set:
    /// a preset names files with no words typed.
    #[test]
    fn an_empty_field_with_a_preset_is_a_question() {
        let recorder = Recorder::default();
        let mut app = App::with_source(Box::new(recorder.clone()), "/".to_string());
        app.tabs = Tabs::of([Tab::of("all"), Tab::with("pdf", "ext:pdf")]);
        app.select_tab(1);
        app.search();
        assert!(
            app.filtered,
            "the preset asks a question with nothing typed"
        );
        assert_eq!(
            recorder.asked().last().map(String::as_str),
            Some("ext:pdf"),
            "and the question is the preset"
        );
    }

    /// The index in this process cannot apply a preset — `Alternatives` is
    /// not the engine's parser — and it says so instead of answering in
    /// silence.
    #[test]
    fn the_local_index_says_it_cannot_apply_the_tabs_filters() {
        let mut app = app_new();
        app.tabs = Tabs::of([Tab::of("all"), Tab::with("pdf", "ext:pdf")]);
        app.select_tab(1);
        app.search();
        assert!(app.filtered, "the preset asks a question");
        assert!(
            app.warnings
                .iter()
                .any(|said| said.contains("cannot apply")),
            "the local path says the preset was not applied: {:?}",
            app.warnings
        );
    }

    /// The panel carries the tabs' rows: the count steps, and a tab's name
    /// and filters are edited in place and written through the settings.
    #[test]
    fn the_panel_edits_a_tabs_name_and_filters_and_saves() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store.clone());
        app.run_action(LauncherAction::Settings);
        app.settings.tabs.set_len(2);
        app.take_tabs();
        let saved_active = app.settings.tabs.active();
        if saved_active != app.tabs.active() {
            app.select_tab(saved_active);
        }

        // The count row steps, and the model's tabs follow the settings.
        let row = app
            .settings
            .rows()
            .iter()
            .position(|setting| *setting == Setting::Tabs)
            .expect("the count of the tabs is a row");
        app.settings_panel = Some(row);
        app.adjust_setting(1);
        assert_eq!(app.settings.tabs.len(), 3, "the count stepped");
        assert_eq!(app.tabs.len(), 3, "and the model follows the settings");

        // A text row opens for editing, and nothing is written before Enter.
        // The log starts afresh here: the step on the count above wrote the
        // store, and what this asks is whether the edit writes it too soon.
        calls.borrow_mut().clear();
        let row = app
            .settings
            .rows()
            .iter()
            .position(|setting| *setting == Setting::TabLabel(1))
            .expect("the tab's name is a row");
        app.settings_panel = Some(row);
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(panel_key(&mut app, right), Some(Action::None));
        assert!(app.editing.is_some(), "the row is open for editing");
        assert!(
            !calls.borrow().iter().any(|call| call == "save"),
            "nothing is written before the user commits it: {:?}",
            calls.borrow()
        );

        // Typing replaces the value the row opened with, and Enter writes it.
        for c in "pdf".chars() {
            panel_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            );
        }
        panel_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.editing.is_none(), "the edit is over");
        assert_eq!(
            app.settings.tabs.get(1).map(|tab| tab.label.as_str()),
            Some("pdf"),
            "the name was written through the settings"
        );
        assert_eq!(
            app.tabs.get(1).map(|tab| tab.label.as_str()),
            Some("pdf"),
            "and the model's tabs are the settings'"
        );
        assert!(
            calls.borrow().iter().any(|call| call == "save"),
            "the store was written: {:?}",
            calls.borrow()
        );

        // The filters row is the same kind of row.
        let row = app
            .settings
            .rows()
            .iter()
            .position(|setting| *setting == Setting::TabFilters(1))
            .expect("the tab's filters are a row");
        app.settings_panel = Some(row);
        panel_key(&mut app, right);
        for c in "ext:pdf".chars() {
            panel_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            );
        }
        panel_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.settings.tabs.get(1).map(|tab| tab.filters.as_str()),
            Some("ext:pdf"),
            "the filters were written through the settings"
        );
        assert_eq!(
            store.borrow().tabs.get(1).map(|tab| tab.filters.as_str()),
            Some("ext:pdf"),
            "and the file the machine holds says the same"
        );

        // `Escape` leaves the row as it was.
        panel_key(&mut app, right);
        for c in "nope".chars() {
            panel_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            );
        }
        panel_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.editing.is_none(), "the edit is given up");
        assert_eq!(
            app.settings.tabs.get(1).map(|tab| tab.filters.as_str()),
            Some("ext:pdf"),
            "and the value is the one it was"
        );
    }

    // --- the dialog that creates a tab ------------------------------------

    /// A key press with no modifier held.
    fn press_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// What a test needs to see a tab the dialog made: the app, the machine's
    /// call log, and the file the machine holds.
    type WithMachine = (App, Rc<RefCell<Vec<String>>>, Rc<RefCell<Settings>>);

    /// An app whose strip of tabs is drawn, with a machine behind it — so a
    /// tab the dialog makes can be seen in the file the machine holds.
    fn app_with_two_tabs() -> WithMachine {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store.clone());
        app.settings.tabs.set_len(2);
        app.take_tabs();
        let saved_active = app.settings.tabs.active();
        if saved_active != app.tabs.active() {
            app.select_tab(saved_active);
        }
        assert!(app.strip_visible(), "two tabs draw the strip");
        (app, calls, store)
    }

    /// What the dialog holds, when it is open.
    fn dialog_of(app: &App) -> &NewTab {
        app.new_tab.as_ref().expect("the dialog is open")
    }

    /// `Ctrl+N` opens the dialog — and only where the strip of tabs is
    /// drawn: the window's `+` lives in the strip, so a terminal with one
    /// tab has no strip and no `+`, and the key does nothing.
    ///
    /// The key is a bound shortcut like every other one: what it does is in
    /// the file, and the terminal does what the file says.
    #[test]
    fn ctrl_n_opens_the_dialog_only_where_the_strip_is_drawn() {
        let mut one = app_with("main");
        assert_eq!(one.tabs.len(), 1);
        assert_eq!(
            handle_key(
                &mut one,
                KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL)
            ),
            Action::None,
        );
        assert!(
            one.new_tab.is_some(),
            "Control+N opens the dialog even with one tab"
        );

        let (mut two, _, _) = app_with_two_tabs();
        assert_eq!(
            handle_key(
                &mut two,
                KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL)
            ),
            Action::None
        );
        assert!(
            two.new_tab.is_some(),
            "two tabs: the strip is drawn and the key opens the dialog"
        );

        // And the file is the user's: a shortcut given away opens nothing.
        let (mut unbound, _, _) = app_with_two_tabs();
        unbound.settings.bindings.unbind(Shortcut::CtrlN);
        handle_key(
            &mut unbound,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );
        assert!(unbound.new_tab.is_none(), "the key does nothing now");
    }

    /// `Ctrl+Alt+Delete` closes the active tab: it is taken out of the
    /// settings, the store is written, and the question is asked again with
    /// the tab that takes its place. The last tab is never closed — there is
    /// always one — so with one tab nothing is closed, nothing is written
    /// and nothing is asked.
    #[test]
    fn ctrl_alt_delete_closes_the_active_tab_and_never_the_last_one() {
        let (mut app, calls, store) = app_with_two_tabs();
        let close = KeyEvent::new(
            KeyCode::Delete,
            KeyModifiers::CONTROL.union(KeyModifiers::ALT),
        );
        assert_eq!(
            handle_key(&mut app, close),
            Action::Edited,
            "the tab that takes its place is another question"
        );
        assert_eq!(app.settings.tabs.len(), 1, "the active tab is gone");
        assert_eq!(app.tabs.len(), 1, "and the model follows the settings");
        assert_eq!(app.tabs.active(), 0);
        assert!(
            calls.borrow().iter().any(|call| call == "save"),
            "the store was written: {:?}",
            calls.borrow()
        );
        assert_eq!(store.borrow().tabs.len(), 1, "the file says the same");

        // The last tab stays: nothing is closed, nothing is written, and
        // nothing is asked.
        calls.borrow_mut().clear();
        assert_eq!(handle_key(&mut app, close), Action::None);
        assert_eq!(app.settings.tabs.len(), 1, "there is always one tab");
        assert!(
            !calls.borrow().iter().any(|call| call == "save"),
            "and nothing was written: {:?}",
            calls.borrow()
        );
    }

    /// Each tab keeps the list it was showing: the rows, the row that was
    /// selected and the place the list was scrolled to come back when the
    /// tab is entered again — and a tab nobody has been on shows nothing.
    #[test]
    fn a_tab_keeps_the_list_the_selection_and_the_scroll_place() {
        let mut app = app_new();
        app.tabs = Tabs::of([Tab::of("all"), Tab::with("pdf", "ext:pdf")]);
        assert!(!app.results.is_empty(), "the first tab has an answer");
        // A list scrolled down, with the selection in the middle of it.
        app.page = 2;
        app.selected = 2;
        app.top = 1;
        let rows = app.results.clone();
        let matched = app.matched.clone();

        // The next tab is one nobody has been on.
        let next = KeyEvent::new(KeyCode::PageDown, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, next), Action::Edited);
        assert!(
            app.results.is_empty(),
            "a tab nobody has been on shows an empty list"
        );
        assert_eq!(app.selected, 0);
        assert_eq!(app.top, 0);

        // And back: the list is exactly as it was left.
        let previous = KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, previous), Action::Edited);
        assert_eq!(app.results, rows, "the rows it was showing");
        assert_eq!(app.matched, matched, "and the spans that earned them");
        assert_eq!(app.selected, 2, "the row that was selected");
        assert_eq!(app.top, 1, "and the place the list was scrolled to");
    }

    /// The answer that arrives for a tab that was entered keeps the
    /// selection on the file it was on, when that file is still there.
    #[test]
    fn the_answer_for_a_restored_tab_keeps_the_selection_on_the_same_file() {
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.tabs = Tabs::of([Tab::of("all"), Tab::with("pdf", "ext:pdf")]);
        // The source answers four files, and the third one is selected.
        app.source = Some(Box::new(Recorder {
            hits: 4,
            ..Recorder::default()
        }));
        app.search();
        app.selected = 2;
        let chosen = app.selected_path().expect("a file is selected");

        // Away and back: the tab shows the rows it was left with, and the
        // answer that then arrives replaces them.
        let next = KeyEvent::new(KeyCode::PageDown, KeyModifiers::CONTROL);
        let previous = KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, next), Action::Edited);
        assert_eq!(handle_key(&mut app, previous), Action::Edited);
        app.search();
        assert_eq!(
            app.selected_path().as_deref(),
            Some(chosen.as_str()),
            "the selection stayed on the same file"
        );

        // And an answer that no longer holds the file starts at the top.
        app.source = Some(Box::new(Recorder {
            hits: 1,
            ..Recorder::default()
        }));
        assert_eq!(handle_key(&mut app, next), Action::Edited);
        assert_eq!(handle_key(&mut app, previous), Action::Edited);
        app.search();
        assert_eq!(app.selected, 0, "the file is not in the answer");
    }

    /// The keys are the dialog's: a character types into the field that has
    /// the keyboard, `Backspace` takes the last one back, `Tab` moves to the
    /// other field, the arrows move the mark through the suggestions and
    /// `Escape` closes the dialog without creating anything. A key the
    /// dialog does not answer does not reach the query underneath it.
    #[test]
    fn the_dialog_answers_its_own_keys_and_no_key_reaches_the_field() {
        let (mut app, calls, _) = app_with_two_tabs();
        let typed = app.input.clone();
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );

        // A character is the field's, and the field is the name's.
        for c in "pdfs".chars() {
            handle_key(&mut app, press_key(KeyCode::Char(c)));
        }
        assert_eq!(dialog_of(&app).name(), "pdfs", "the name is what was typed");

        // Backspace takes the last character back.
        handle_key(&mut app, press_key(KeyCode::Backspace));
        assert_eq!(dialog_of(&app).name(), "pdf");

        // Tab moves the keyboard to the filters, and the suggestions are the
        // engine's own.
        handle_key(&mut app, press_key(KeyCode::Tab));
        handle_key(&mut app, press_key(KeyCode::Char('s')));
        assert_eq!(
            dialog_of(&app).filters(),
            "s",
            "the filters are what was typed"
        );
        assert_eq!(
            dialog_of(&app).suggestions(),
            vec!["size:", "sort:", "sym:", "symbol:", "sem:"],
            "the keys that begin with s"
        );

        // Down marks the first suggestion and Up goes back round to the last.
        handle_key(&mut app, press_key(KeyCode::Down));
        assert_eq!(dialog_of(&app).marked(), Some(0), "the first one is marked");
        handle_key(&mut app, press_key(KeyCode::Up));
        assert_eq!(
            dialog_of(&app).marked(),
            Some(4),
            "and back round to the last"
        );

        // A key the dialog does not answer is swallowed: it must not reach
        // the query, and it must not end the session either.
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
            ),
            Action::None,
            "the dialog holds the keyboard for every key"
        );
        assert_eq!(app.input, typed, "the query is untouched");
        assert!(app.new_tab.is_some(), "and the dialog is still open");

        // Escape closes the dialog and creates nothing.
        handle_key(&mut app, press_key(KeyCode::Esc));
        assert!(app.new_tab.is_none(), "the dialog is closed");
        assert_eq!(app.settings.tabs.len(), 2, "nothing was created");
        assert_eq!(app.input, typed, "and the query is still untouched");
        assert!(
            !calls.borrow().iter().any(|call| call == "save"),
            "nothing was written: {:?}",
            calls.borrow()
        );
    }

    /// `Enter` with a mark takes the suggestion: the word at the caret
    /// becomes it, the dialog stays open and no tab is made.
    #[test]
    fn enter_with_a_mark_takes_the_suggestion_and_creates_nothing() {
        let (mut app, calls, _) = app_with_two_tabs();
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );
        handle_key(&mut app, press_key(KeyCode::Tab));
        handle_key(&mut app, press_key(KeyCode::Char('s')));
        handle_key(&mut app, press_key(KeyCode::Down));
        assert_eq!(dialog_of(&app).marked(), Some(0));

        handle_key(&mut app, press_key(KeyCode::Enter));
        assert!(app.new_tab.is_some(), "the key was the suggestion's");
        assert_eq!(dialog_of(&app).filters(), "size:", "the word became it");
        assert_eq!(dialog_of(&app).marked(), None, "the mark is given up");
        assert_eq!(app.settings.tabs.len(), 2, "no tab was created");
        assert!(
            !calls.borrow().iter().any(|call| call == "save"),
            "and nothing was written: {:?}",
            calls.borrow()
        );
    }

    /// `Enter` with nothing marked creates the tab: it joins the strip right
    /// after the tab the user was looking at, with the name and the filters
    /// that were typed; it is the active one, and the file the machine holds
    /// says the same.
    #[test]
    fn enter_with_no_mark_creates_the_tab_and_saves_it() {
        let (mut app, calls, store) = app_with_two_tabs();
        assert_eq!(app.tabs.active(), 0, "the strip starts on its first tab");
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );
        for c in "big pdfs".chars() {
            handle_key(&mut app, press_key(KeyCode::Char(c)));
        }
        handle_key(&mut app, press_key(KeyCode::Tab));
        for c in "ext:pdf size:>10m".chars() {
            handle_key(&mut app, press_key(KeyCode::Char(c)));
        }
        assert_eq!(dialog_of(&app).marked(), None, "nothing is marked");

        assert_eq!(
            handle_key(&mut app, press_key(KeyCode::Enter)),
            Action::Edited,
            "a tab is another question, so it is asked again"
        );
        assert!(app.new_tab.is_none(), "the dialog is closed");

        let made = app.settings.tabs.get(1).expect("the tab is there");
        assert_eq!(made.label, "big pdfs", "the name that was typed");
        assert_eq!(made.filters, "ext:pdf size:>10m", "and the filters");
        assert_eq!(app.tabs.len(), 3, "the model's tabs follow the settings");
        assert_eq!(
            app.tabs.active(),
            1,
            "the tab just made is the one the user is looking at"
        );
        assert_eq!(app.tabs.current().label, "big pdfs");
        assert_eq!(
            app.tabs.get(2).map(|tab| tab.label.as_str()),
            Some("2"),
            "and the tab that was after the active one moved down one"
        );
        assert!(
            calls.borrow().iter().any(|call| call == "save"),
            "the store was written: {:?}",
            calls.borrow()
        );
        assert_eq!(
            store.borrow().tabs.get(1).map(|tab| tab.label.as_str()),
            Some("big pdfs"),
            "and the file the machine holds says the same"
        );
        let notice = app.notice.as_ref().expect("the outcome is said");
        assert!(
            notice.lines.join("\n").contains("big pdfs"),
            "the sentence says what happened: {:?}",
            notice.lines
        );
    }

    /// A tab made in the dialog lands right after the tab the user was
    /// looking at — wherever that tab is — and becomes the active one.
    #[test]
    fn a_tab_made_in_the_dialog_goes_in_after_the_active_one() {
        let (mut app, _, store) = app_with_two_tabs();
        app.settings.tabs.set_len(3);
        app.take_tabs();
        let saved_active = app.settings.tabs.active();
        if saved_active != app.tabs.active() {
            app.select_tab(saved_active);
        }
        // The user walks to the middle tab and makes one there.
        let next = KeyEvent::new(KeyCode::PageDown, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, next), Action::Edited);
        assert_eq!(app.tabs.active(), 1);

        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );
        for c in "pdfs".chars() {
            handle_key(&mut app, press_key(KeyCode::Char(c)));
        }
        handle_key(&mut app, press_key(KeyCode::Enter));

        let labels: Vec<&str> = app
            .tabs
            .all()
            .iter()
            .map(|tab| tab.label.as_str())
            .collect();
        assert_eq!(
            labels,
            vec!["", "2", "pdfs", "3"],
            "the tab sits beside the one the user was on: {labels:?}"
        );
        assert_eq!(
            app.tabs.active(),
            2,
            "and it is the tab they are looking at"
        );
        assert_eq!(
            store.borrow().tabs.get(2).map(|tab| tab.label.as_str()),
            Some("pdfs"),
            "the file says the same"
        );
    }

    /// A tab created with no name is named by its own number — the same
    /// rule the panel's count row follows.
    #[test]
    fn a_tab_created_with_no_name_is_named_by_its_number() {
        let (mut app, _, _) = app_with_two_tabs();
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );
        handle_key(&mut app, press_key(KeyCode::Tab));
        for c in "ext:pdf".chars() {
            handle_key(&mut app, press_key(KeyCode::Char(c)));
        }
        handle_key(&mut app, press_key(KeyCode::Enter));

        assert_eq!(
            app.settings.tabs.get(1).map(|tab| tab.label.as_str()),
            Some("3"),
            "nobody typed a name, so the tab is called by its number"
        );
        assert_eq!(
            app.settings.tabs.get(1).map(|tab| tab.filters.as_str()),
            Some("ext:pdf"),
            "and the filters are the ones that were typed"
        );
    }

    /// A strip that already holds every tab it can show refuses: nothing is
    /// created, nothing is written, and the sentence says why.
    #[test]
    fn a_full_strip_refuses_and_says_so() {
        let (mut app, calls, _) = app_with_two_tabs();
        app.settings.tabs.set_len(Tabs::MAX);
        app.take_tabs();
        let saved_active = app.settings.tabs.active();
        if saved_active != app.tabs.active() {
            app.select_tab(saved_active);
        }
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );
        for c in "one more".chars() {
            handle_key(&mut app, press_key(KeyCode::Char(c)));
        }
        handle_key(&mut app, press_key(KeyCode::Enter));

        assert!(
            app.new_tab.is_none(),
            "the dialog closes: a strip that cannot grow"
        );
        assert_eq!(app.settings.tabs.len(), Tabs::MAX, "nothing was created");
        assert_eq!(app.tabs.len(), Tabs::MAX);
        assert!(
            !calls.borrow().iter().any(|call| call == "save"),
            "and nothing was written: {:?}",
            calls.borrow()
        );
        let notice = app.notice.as_ref().expect("the refusal is said");
        let text = Text::for_lang(app.lang);
        assert_eq!(
            notice.lines.join("\n"),
            text.new_tab_full.replace("{count}", &Tabs::MAX.to_string()),
            "the sentence is the vocabulary's own, with the count in its hole"
        );
    }

    /// The rows drawn are the dialog's — the two fields and then the
    /// suggestions — and the row the dialog marks is the one drawn in
    /// reverse video, the way the settings panel lights its own row.
    #[test]
    fn the_rows_drawn_are_the_dialogs_and_the_mark_is_on_the_right_one() {
        let (mut app, _, _) = app_with_two_tabs();
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );
        handle_key(&mut app, press_key(KeyCode::Char('b')));
        handle_key(&mut app, press_key(KeyCode::Tab));
        handle_key(&mut app, press_key(KeyCode::Char('s')));

        let panel = app.panel_rows(80, 24).expect("the dialog is a panel");
        let shown: Vec<String> = panel.iter().map(|line| strip_ansi(line)).collect();
        assert_eq!(shown.len(), 3 + 5, "three fields and five suggestions");
        assert!(
            shown[0].contains("name") && shown[0].contains('b'),
            "the name row: {:?}",
            shown[0]
        );
        assert!(
            shown[1].contains("filters") && shown[1].contains('s'),
            "the filters row: {:?}",
            shown[1]
        );
        assert!(
            shown[2].contains("languages"),
            "the languages row: {:?}",
            shown[2]
        );
        assert!(
            shown[3].contains("size:") && shown[4].contains("sort:"),
            "and then the suggestions: {shown:?}"
        );

        // The keyboard is on the filters, so that is the row that is lit.
        assert_eq!(dialog_of(&app).selected_row(), 1);
        for (index, line) in panel.iter().enumerate() {
            assert_eq!(
                line.contains("\u{1b}[7m"),
                index == 1,
                "row {index} is lit only when it is the marked one: {line:?}"
            );
        }

        // And the mark moves with the arrow: the first suggestion is lit.
        handle_key(&mut app, press_key(KeyCode::Down));
        let panel = app.panel_rows(80, 24).expect("the dialog is a panel");
        assert_eq!(dialog_of(&app).selected_row(), 3);
        for (index, line) in panel.iter().enumerate() {
            assert_eq!(
                line.contains("\u{1b}[7m"),
                index == 3,
                "row {index} is lit only when it is the marked one: {line:?}"
            );
        }

        // The frame gives the rows room, and the line under the prompt says
        // what the dialog's keys do.
        let rows = frame(&mut app, 80, 24);
        let screen: Vec<String> = rows.iter().map(|(_, line)| line.clone()).collect();
        assert!(
            screen.iter().any(|line| line.contains("size:")),
            "the suggestions are on the screen: {screen:?}"
        );
        let text = Text::for_lang(app.lang);
        assert!(
            screen
                .last()
                .is_some_and(|line| line.contains(text.new_tab_hint)),
            "the footer is the dialog's hint: {:?}",
            screen.last()
        );
    }

    // --- the stars, and the panel's advanced rows -------------------------

    /// An app over a source that answers with `hits` results, with a machine
    /// behind it that shares its stars and its call log.
    ///
    /// The stars are read from the machine, the way
    /// [`run_with_source_lang_theme_and_runner`] reads them: the first
    /// question has to be asked with the set, because the answer is folded
    /// with it.
    fn app_over_a_source(
        source: Recorder,
        stars: Rc<RefCell<rgy_launcher::Stars>>,
        calls: Rc<RefCell<Vec<String>>>,
    ) -> App {
        let app = App::with_source(Box::new(source), "/".to_string());
        let mut app = with_runner_and_stars(
            app,
            calls,
            Rc::new(RefCell::new(Settings::default())),
            stars,
        );
        app.stars = app.runner.stars();
        app
    }

    /// Ask the source a question, the way a keystroke does.
    fn ask(app: &mut App, query: &str) {
        app.input = query.to_string();
        app.caret = app.input_len();
        app.search();
    }

    /// The panel carries the three rows the model added, and the action row
    /// only while the advanced mode is on.
    ///
    /// A panel that offered "stop the daemon" to a user who never asked for
    /// the mode would be a panel offering an action nobody looked for, and
    /// the two faces must offer the same rows: the list is the model's.
    #[test]
    fn the_panel_carries_the_star_row_and_the_advanced_row_and_the_stop_row_only_while_advanced() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls, store);
        app.run_action(LauncherAction::Settings);
        let text = Text::for_lang(app.lang);

        let labels = |app: &App| -> Vec<String> {
            app.settings_rows()
                .into_iter()
                .map(|(label, _)| label)
                .collect()
        };
        let plain = labels(&app);
        assert!(
            plain.iter().any(|label| label == text.settings_key_star),
            "the star's binding row is there: {plain:?}"
        );
        assert!(
            plain.iter().any(|label| label == text.settings_advanced),
            "and so is the row that turns the mode on: {plain:?}"
        );
        assert!(
            !plain.iter().any(|label| label == text.settings_stop_daemon),
            "the action row is not offered to a user who never asked for the mode: {plain:?}"
        );
        assert!(
            !plain.iter().any(|label| label == text.settings_defaults),
            "the way back undoes everything, so a panel in normal mode does \
             not offer it: {plain:?}"
        );
        // The last row of the normal panel is the last tab's order: the
        // tab rows come after the fixed ones, and the fast scroll's number
        // is the last of the fixed ones.
        assert!(
            plain
                .last()
                .is_some_and(|label| label.starts_with(text.settings_tab_sort)),
            "the last row of the normal panel is a tab's order: {plain:?}"
        );
        let fixed = plain
            .iter()
            .position(|label| label == text.settings_tabs)
            .expect("the count of the tabs is a row");
        assert_eq!(
            plain.get(fixed - 1).map(String::as_str),
            Some(text.settings_scroll_fast),
            "and the fast scroll's number is the last of the fixed rows: {plain:?}"
        );

        // The mode on, and the action row is there, with the way back after
        // it — the two rows the normal panel does not offer.
        app.app.set_advanced(true);
        let advanced = labels(&app);
        assert!(
            advanced
                .iter()
                .any(|label| label == text.settings_stop_daemon),
            "the stop row is there while the mode is on: {advanced:?}"
        );
        assert_eq!(
            advanced.last().map(String::as_str),
            Some(text.settings_defaults),
            "and the way back is the last row of the advanced one: {advanced:?}"
        );
        assert!(
            plain.iter().any(|label| label == text.settings_open_json),
            "Edit settings.json is present in the normal panel: {plain:?}"
        );
        assert_eq!(
            advanced.len(),
            plain.len() + 7,
            "the stop, the index's value, sync and action, the bundle's export and import, and the way back"
        );
        assert!(
            advanced
                .iter()
                .any(|label| label == text.settings_index_info),
            "the index's value row came with the mode: {advanced:?}"
        );
        assert!(
            advanced
                .iter()
                .any(|label| label == text.settings_index_sync),
            "and its rebuild too: {advanced:?}"
        );
        assert!(
            advanced
                .iter()
                .any(|label| label == text.settings_index_delete),
            "and its action too: {advanced:?}"
        );
        // The mode's own value is the vocabulary's word for on and off.
        let value = |app: &App| {
            app.settings_rows()
                .into_iter()
                .find(|(label, _)| *label == text.settings_advanced)
                .map(|(_, value)| value)
        };
        assert_eq!(value(&app).as_deref(), Some(text.state_on));
        app.app.set_advanced(false);
        assert_eq!(value(&app).as_deref(), Some(text.state_off));
    }

    /// A step on the advanced row flips the mode, and nothing is written:
    /// the mode is the session's, like the active tab, and it is not a key
    /// of the file.
    #[test]
    fn a_step_on_the_advanced_row_flips_the_mode_and_writes_nothing() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);

        let row = app
            .panel_setting_rows()
            .iter()
            .position(|setting| *setting == Setting::Advanced)
            .expect("the row is there");
        app.settings_panel = Some(row);
        app.adjust_setting(1);
        assert!(app.app.advanced(), "the mode is on");
        assert!(
            !calls.borrow().iter().any(|call| call == "save"),
            "the mode is not a setting, so nothing was written: {:?}",
            calls.borrow()
        );
        assert!(
            app.panel_setting_rows().contains(&Setting::StopDaemon),
            "and the action row came with it"
        );

        app.adjust_setting(-1);
        assert!(!app.app.advanced(), "a step back turns it off");
        assert!(
            !app.panel_setting_rows().contains(&Setting::StopDaemon),
            "and the action row is gone again"
        );
        assert!(
            !calls.borrow().iter().any(|call| call == "save"),
            "still nothing written: {:?}",
            calls.borrow()
        );
    }

    /// The star key marks the selected row, writes the set through the
    /// machine and says which way it went. The list does not move: a star
    /// is a mark and not an order.
    #[test]
    fn the_star_key_toggles_the_selected_row_saves_it_and_says_which_way_it_went() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let stars = Rc::new(RefCell::new(rgy_launcher::Stars::new()));
        let mut app = app_over_a_source(
            Recorder {
                hits: 3,
                ..Recorder::default()
            },
            stars.clone(),
            calls.clone(),
        );
        ask(&mut app, "file");
        let path = app.selected_path().expect("a result is selected");
        let before = app.results.clone();
        let key = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);

        assert_eq!(
            handle_key(&mut app, key),
            Action::None,
            "a star is a mark on a row, so nothing is asked again"
        );
        assert!(
            stars.borrow().contains(&path),
            "the file is starred: {:?}",
            stars.borrow().paths()
        );
        assert!(
            calls
                .borrow()
                .iter()
                .any(|call| call == &format!("save-stars:{path}")),
            "and the machine was asked to write the set: {:?}",
            calls.borrow()
        );
        let notice = app.notice.as_ref().expect("the key says what it did");
        assert_eq!(
            notice.lines.join("\n"),
            Text::for_lang(app.lang)
                .notice_starred
                .replace("{path}", &path),
            "the sentence is the vocabulary's, and says which way it went"
        );
        assert_eq!(app.results, before, "the list did not move");
        assert!(
            strip_ansi(&app.result_cell(0, 60)).starts_with(STAR_MARK),
            "and the row carries the mark: {:?}",
            strip_ansi(&app.result_cell(0, 60))
        );

        // The same key again takes the star away, and says so.
        assert_eq!(handle_key(&mut app, key), Action::None);
        assert!(
            !stars.borrow().contains(&path),
            "the star is gone: {:?}",
            stars.borrow().paths()
        );
        let notice = app.notice.as_ref().expect("the key says what it did");
        assert_eq!(
            notice.lines.join("\n"),
            Text::for_lang(app.lang)
                .notice_unstarred
                .replace("{path}", &path),
            "and the sentence says the other way"
        );
        assert!(
            strip_ansi(&app.result_cell(0, 60)).starts_with(STAR_MARK_OFF),
            "and the row carries the other mark now: {:?}",
            strip_ansi(&app.result_cell(0, 60))
        );
        assert_eq!(app.results, before, "the list still did not move");
    }

    /// The answer is folded with the stars: a starred result the source
    /// returned comes first, the rest keep the engine's order, and a starred
    /// file the question did not match is not in the answer at all.
    ///
    /// The source is handed the starred paths **before** it answers, because
    /// a source that reads a starred file has to know which paths those are.
    #[test]
    fn the_answer_is_folded_with_the_stars_and_a_star_that_did_not_match_is_not_shown() {
        let source = Recorder {
            hits: 3,
            ..Recorder::default()
        };
        let handed = source.stars.clone();
        let mut stars = rgy_launcher::Stars::new();
        stars.add("/a/file2.txt");
        stars.add("/a/never-asked.txt");
        let stars = Rc::new(RefCell::new(stars));
        let mut app = app_over_a_source(source, stars, Rc::new(RefCell::new(Vec::new())));

        ask(&mut app, "file");
        let shown: Vec<&str> = app.results.iter().map(String::as_str).collect();
        assert_eq!(
            shown,
            vec!["/a/file2.txt", "/a/file0.txt", "/a/file1.txt"],
            "the starred result comes first and the rest keep the engine's order: {shown:?}"
        );
        assert!(
            !app.results.iter().any(|path| path == "/a/never-asked.txt"),
            "a starred file the question did not match is not in the answer: a search is a search"
        );
        assert_eq!(
            handed.borrow().last().cloned(),
            Some(vec![
                "/a/file2.txt".to_string(),
                "/a/never-asked.txt".to_string()
            ]),
            "and the source was handed the starred paths before it answered: {:?}",
            handed.borrow()
        );
    }

    /// Every row carries a mark, and the mark takes the same cells on both
    /// kinds of row: a star on another file does not move this row at all,
    /// and a row that is not starred is accounted for exactly as a row that
    /// is — so the rows after it are where they were.
    #[test]
    fn a_row_that_is_not_starred_is_laid_out_exactly_as_it_was() {
        let mut app = app_new();
        let path = "C:\\docs\\notes.txt".to_string();
        app.results = vec![path.clone()];
        app.matched = vec![vec![]];

        let before = app.result_cell(0, 60);
        assert!(
            strip_ansi(&before).starts_with(STAR_MARK_OFF),
            "the row that is not starred carries the dim mark: {:?}",
            strip_ansi(&before)
        );
        // A star on another file: this row is not starred, and its layout
        // must not know about it.
        app.stars.add("C:\\docs\\other.txt");
        let after = app.result_cell(0, 60);
        assert_eq!(before, after, "the row is the row it was, byte for byte");
        assert_eq!(
            display_width(&before),
            display_width(&after),
            "and its width accounting did not move"
        );

        // The starred row carries the mark and stays inside the width: the
        // mark is taken from the name's and the parent's room.
        app.stars.add(&path);
        let marked = app.result_cell(0, 60);
        let visible = strip_ansi(&marked);
        assert!(
            visible.starts_with(STAR_MARK),
            "the mark is in front of the name: {visible:?}"
        );
        assert!(
            visible.contains("notes.txt"),
            "and the name is still there: {visible:?}"
        );
        assert!(
            display_width(&marked) <= 60,
            "the row never exceeds the terminal width: {}",
            display_width(&marked)
        );
        // The two marks take the same cells, so a star put on a row or
        // taken off it moves nothing else in the row.
        assert_eq!(
            cells(STAR_MARK_OFF),
            cells(STAR_MARK),
            "the dim mark takes exactly the cells the star takes"
        );
        assert_eq!(
            display_width(&before),
            display_width(&marked),
            "and the row's own accounting is the same starred or not"
        );
    }

    // --- the mouse --------------------------------------------------------

    /// An app with `rows` results and a list `page` rows tall, drawn once so
    /// the frame's own geometry is the one a click is read against.
    fn app_for_the_wheel(rows: usize, page: usize) -> App {
        let mut app = app_new();
        app.results = (0..rows)
            .map(|row| format!("C:\\docs\\file{row}.txt"))
            .collect();
        app.matched = vec![vec![]; rows];
        app.selected = 0;
        app.top = 0;
        app.page = page;
        app
    }

    /// A notch with no modifier, with the control key, and with the control
    /// key and alt: one row, the settings' fast step, and a whole page.
    #[test]
    fn the_wheel_moves_one_row_a_fast_step_and_a_page() {
        let mut app = app_for_the_wheel(40, 10);
        assert_eq!(
            app.settings.scroll_fast, 5,
            "the fast step is the settings' own, and the file says five"
        );

        let notch = |modifiers| term::MouseEvent {
            kind: term::MouseKind::ScrollDown,
            column: 4,
            row: 8,
            modifiers,
        };

        app.handle_mouse(notch(term::KeyModifiers::NONE));
        assert_eq!(app.selected, 1, "a plain notch is one row");

        app.handle_mouse(notch(term::KeyModifiers::CONTROL));
        assert_eq!(
            app.selected,
            1 + app.settings.scroll_fast as usize,
            "a notch with the control key is the fast step"
        );

        let before = app.selected;
        app.handle_mouse(notch(
            term::KeyModifiers::CONTROL.union(term::KeyModifiers::ALT),
        ));
        assert_eq!(
            app.selected,
            before + app.page,
            "a notch with the control key and alt is the rows the list shows"
        );

        // The other way is the same three steps upward.
        let up = |modifiers| term::MouseEvent {
            kind: term::MouseKind::ScrollUp,
            column: 4,
            row: 8,
            modifiers,
        };
        let before = app.selected;
        app.handle_mouse(up(term::KeyModifiers::NONE));
        assert_eq!(app.selected, before - 1, "one row up");
        app.handle_mouse(up(term::KeyModifiers::CONTROL));
        assert_eq!(
            app.selected,
            before - 1 - app.settings.scroll_fast as usize,
            "the fast step up"
        );
    }

    /// The wheel never goes past either end of the list, and it keeps the
    /// selection on the screen the way the arrow keys and `PgDn` do.
    #[test]
    fn the_wheel_clamps_at_both_ends_and_keeps_the_selection_on_screen() {
        let mut app = app_for_the_wheel(25, 10);
        let page = |modifiers| term::MouseEvent {
            kind: term::MouseKind::ScrollDown,
            column: 0,
            row: 5,
            modifiers,
        };
        let held = term::KeyModifiers::CONTROL.union(term::KeyModifiers::ALT);

        // Past the end: the last row, and not one past it.
        for _ in 0..10 {
            app.handle_mouse(page(held));
        }
        assert_eq!(app.selected, 24, "the wheel stops at the last row");
        assert_eq!(
            app.top, 15,
            "and the viewport followed it: the selection is on the screen"
        );

        // And the other way: the first row, and not one before it.
        let up = term::MouseEvent {
            kind: term::MouseKind::ScrollUp,
            column: 0,
            row: 5,
            modifiers: held,
        };
        for _ in 0..10 {
            app.handle_mouse(up);
        }
        assert_eq!(app.selected, 0, "the wheel stops at the first row");
        assert_eq!(app.top, 0, "and the viewport is back at the top");
    }

    /// A wheel over an empty list does nothing at all.
    #[test]
    fn a_wheel_over_an_empty_list_does_nothing() {
        let mut app = app_for_the_wheel(0, 10);
        app.handle_mouse(term::MouseEvent {
            kind: term::MouseKind::ScrollDown,
            column: 0,
            row: 5,
            modifiers: term::KeyModifiers::NONE,
        });
        assert_eq!(app.selected, 0, "there is no row to move to");
        assert_eq!(app.top, 0);
        assert!(
            app.notice.is_none(),
            "and a wheel that did nothing says nothing"
        );
    }

    /// T3: a wheel over the open settings panel moves the panel's highlight,
    /// not the hidden list.
    #[test]
    fn a_wheel_over_the_settings_panel_scrolls_the_panel_not_the_list() {
        let mut app = app_for_the_wheel(40, 10);
        app.settings_panel = Some(0);
        let before = app.selected;
        app.handle_mouse(term::MouseEvent {
            kind: term::MouseKind::ScrollDown,
            column: 0,
            row: 5,
            modifiers: term::KeyModifiers::NONE,
        });
        assert_eq!(app.settings_panel, Some(1), "the panel highlight moved");
        assert_eq!(app.selected, before, "the hidden list did not move");
    }

    /// A press on a row's star mark toggles that row's star, writes it
    /// through the machine and says which way it went — and a press one cell
    /// beside the mark does nothing at all.
    #[test]
    fn a_click_on_the_star_mark_toggles_that_row_and_a_click_beside_it_does_not() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let stars = Rc::new(RefCell::new(rgy_launcher::Stars::new()));
        let mut app = app_over_a_source(
            Recorder {
                hits: 3,
                ..Recorder::default()
            },
            stars.clone(),
            calls.clone(),
        );
        ask(&mut app, "file");
        // The frame is drawn, so the row a click lands on is the row the
        // frame measured and not one this test laid out by hand.
        let mut out = Vec::new();
        app.draw(&mut out, (60, 20))
            .expect("a vector cannot fail to be written");
        assert!(app.list_drawn, "the list is what is on screen");

        let path = app.results[0].clone();
        let before = app.results.clone();
        let selected = app.selected;
        let press = |column, row| term::MouseEvent {
            kind: term::MouseKind::Press(term::MouseButton::Left),
            column,
            row,
            modifiers: term::KeyModifiers::NONE,
        };

        // The mark is the glyph in the first cell of the row, and the row is
        // the list's first row on screen.
        app.handle_mouse(press(STAR_CELL, app.list_row as u16));
        assert!(
            stars.borrow().contains(&path),
            "the row's file is starred: {:?}",
            stars.borrow().paths()
        );
        assert!(
            calls
                .borrow()
                .iter()
                .any(|call| call == &format!("save-stars:{path}")),
            "and the machine was asked to write the set: {:?}",
            calls.borrow()
        );
        let notice = app.notice.as_ref().expect("the click says what it did");
        assert_eq!(
            notice.lines.join("\n"),
            Text::for_lang(app.lang)
                .notice_starred
                .replace("{path}", &path),
            "the sentence is the vocabulary's, exactly as the key's is"
        );
        assert_eq!(app.results, before, "the list did not move");
        assert_eq!(
            app.selected, selected,
            "and the click did not select the row it marked"
        );

        // One cell beside the mark — the space after the glyph — is not the
        // mark: nothing is starred, nothing is written, nothing is said.
        let calls_before = calls.borrow().len();
        app.handle_mouse(press(STAR_CELL + 1, app.list_row as u16));
        assert!(
            stars.borrow().contains(&path),
            "the star is still the one the click put there"
        );
        assert_eq!(
            calls.borrow().len(),
            calls_before,
            "and nothing was written: {:?}",
            calls.borrow()
        );

        // And the mark itself toggles back, the way the key does.
        app.handle_mouse(press(STAR_CELL, app.list_row as u16));
        assert!(
            !stars.borrow().contains(&path),
            "the same cell again takes the star away: {:?}",
            stars.borrow().paths()
        );
        let notice = app.notice.as_ref().expect("the click says what it did");
        assert_eq!(
            notice.lines.join("\n"),
            Text::for_lang(app.lang)
                .notice_unstarred
                .replace("{path}", &path),
            "and the sentence says the other way"
        );
        assert_eq!(app.results, before, "the list still did not move");
    }

    /// A press that is not on a row's star mark is what every press was
    /// before the mouse was answered: nothing.
    #[test]
    fn a_press_that_is_not_on_a_star_mark_does_nothing() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let stars = Rc::new(RefCell::new(rgy_launcher::Stars::new()));
        let mut app = app_over_a_source(
            Recorder {
                hits: 3,
                ..Recorder::default()
            },
            stars.clone(),
            calls.clone(),
        );
        ask(&mut app, "file");
        let mut out = Vec::new();
        app.draw(&mut out, (60, 20))
            .expect("a vector cannot fail to be written");
        let list_row = app.list_row as u16;
        let press = |column, row| term::MouseEvent {
            kind: term::MouseKind::Press(term::MouseButton::Left),
            column,
            row,
            modifiers: term::KeyModifiers::NONE,
        };

        // Above the list: the header, the prompt and the rule.
        app.handle_mouse(press(STAR_CELL, 0));
        // Below the last row the list has.
        app.handle_mouse(press(STAR_CELL, list_row + app.page as u16 + 1));
        // On a row, but on the name and not on the mark.
        app.handle_mouse(press(6, list_row));
        // A release, a drag and the other buttons are not a press.
        for kind in [
            term::MouseKind::Release(term::MouseButton::Left),
            term::MouseKind::Drag(term::MouseButton::Left),
            term::MouseKind::Press(term::MouseButton::Right),
            term::MouseKind::Moved,
        ] {
            app.handle_mouse(term::MouseEvent {
                kind,
                column: STAR_CELL,
                row: list_row,
                modifiers: term::KeyModifiers::NONE,
            });
        }

        assert!(
            stars.borrow().is_empty(),
            "no row was starred: {:?}",
            stars.borrow().paths()
        );
        assert!(
            calls.borrow().is_empty(),
            "and the machine was asked nothing: {:?}",
            calls.borrow()
        );
        assert!(app.notice.is_none(), "and nothing was said");
    }

    /// A panel drawn over the list leaves no row under the pointer: the
    /// click does not star the row that would have been there.
    #[test]
    fn a_panel_over_the_list_leaves_no_row_to_press() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let stars = Rc::new(RefCell::new(rgy_launcher::Stars::new()));
        let mut app = app_over_a_source(
            Recorder {
                hits: 3,
                ..Recorder::default()
            },
            stars.clone(),
            calls.clone(),
        );
        ask(&mut app, "file");
        let mut out = Vec::new();
        app.draw(&mut out, (60, 20))
            .expect("a vector cannot fail to be written");
        let list_row = app.list_row as u16;
        assert!(app.list_drawn, "the list is on screen before the panel");

        // The actions menu is a panel, and it is drawn over the results.
        app.run_action(LauncherAction::Menu);
        app.draw(&mut out, (60, 20))
            .expect("a vector cannot fail to be written");
        assert!(!app.list_drawn, "the panel is what is on screen now");

        app.handle_mouse(term::MouseEvent {
            kind: term::MouseKind::Press(term::MouseButton::Left),
            column: STAR_CELL,
            row: list_row,
            modifiers: term::KeyModifiers::NONE,
        });
        assert!(
            stars.borrow().is_empty(),
            "the row behind the panel was not starred: {:?}",
            stars.borrow().paths()
        );
        assert!(
            app.action_menu.is_some(),
            "and the click did not close the panel"
        );
    }

    /// A runner with no machine has no file of stars: it answers with an
    /// empty set, says nothing went wrong about a write it does not make,
    /// and refuses to stop a daemon it does not own.
    #[test]
    fn a_runner_with_no_machine_answers_an_empty_set_of_stars() {
        let runner = NoRunner;
        assert!(runner.stars().is_empty(), "no machine, no stars");
        assert_eq!(runner.stars().len(), 0);
        let mut stars = rgy_launcher::Stars::new();
        stars.add("C:\\a.txt");
        assert!(
            runner.save_stars(&stars).is_ok(),
            "the set the session holds is the set it uses, so the write says nothing went wrong"
        );
        assert!(
            runner.stop_daemon().is_err(),
            "a terminal with no machine cannot stop a daemon it does not own"
        );
    }

    /// The index's value row is read from the machine's blob and drawn in
    /// the model's words: a machine that names none says there is no index,
    /// and a blob of the test's own is measured into a line with the root,
    /// the entries, the size and the age in it.
    #[test]
    fn the_index_value_row_says_what_the_index_is_or_that_there_is_none() {
        let text = Text::for_lang(Lang::English);
        // The default runner names no blob at all. The panel is opened and
        // the mode is on, because the rows exist only then.
        let mut app = app_with("main");
        app.app.set_advanced(true);
        app.run_action(LauncherAction::Settings);
        let value = app
            .settings_rows()
            .into_iter()
            .find(|(label, _)| *label == text.settings_index_info)
            .map(|(_, value)| value);
        assert_eq!(
            value.as_deref(),
            Some(text.index_none),
            "a terminal with no machine measures no index"
        );

        // A blob of the test's own, in a scratch folder: the row names it.
        let dir = std::env::temp_dir().join(format!("rgy-ui-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the scratch folder");
        let blob = dir.join("0123456789abcdef.idx");
        let mut bytes = Vec::from(b"FSIDX015".as_slice());
        bytes.resize(8 + 4096, 0);
        std::fs::write(&blob, &bytes).expect("the blob");
        let mut meta = blob.as_os_str().to_os_string();
        meta.push(".meta");
        std::fs::write(
            std::path::PathBuf::from(meta),
            "rgy-index-meta 2\nroot-hex 2f686f6d652f6d65\nentries 5\nbuilt 1000\n",
        )
        .expect("the sidecar");
        let line = crate::runner::index_line(Some(&blob), Lang::English);
        assert!(line.contains("5 entries"), "{line}");
        assert!(line.contains("4 KiB"), "{line}");
        assert!(line.ends_with("/home/me"), "the folder is last: {line}");
        assert!(
            line.contains("KiB"),
            "the size is in a unit a person reads: {line}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The delete row asks the machine and says what went, in the model's
    /// words; a machine that cannot delete it says why.
    #[test]
    fn the_delete_row_asks_the_machine_and_says_what_went() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        app.app.set_advanced(true);
        let row = app
            .panel_setting_rows()
            .iter()
            .position(|setting| *setting == Setting::IndexDelete)
            .expect("the row is there while the mode is on");
        app.settings_panel = Some(row);
        // First press asks confirmation without calling delete-index.
        handle_key(&mut app, press_key(KeyCode::Enter));
        assert!(app.confirm_delete);
        assert!(
            !calls.borrow().iter().any(|call| call == "delete-index"),
            "first press must only arm confirmation: {:?}",
            calls.borrow()
        );
        // Moving down cancels confirmation.
        handle_key(&mut app, press_key(KeyCode::Down));
        assert!(!app.confirm_delete);
        handle_key(&mut app, press_key(KeyCode::Up));
        // Second press executes deletion.
        handle_key(&mut app, press_key(KeyCode::Enter));
        assert!(app.confirm_delete);
        handle_key(&mut app, press_key(KeyCode::Enter));
        assert!(!app.confirm_delete);
        assert!(
            calls.borrow().iter().any(|call| call == "delete-index"),
            "the machine was asked: {:?}",
            calls.borrow()
        );
        let said = app
            .notice
            .as_ref()
            .expect("the outcome is said")
            .lines
            .join("\n");
        assert_eq!(said, "deleted: 3 files", "the count is the model's words");

        // A machine that cannot delete it says so in its own words.
        let mut app = app_with("main");
        app.app.set_advanced(true);
        let row = app
            .panel_setting_rows()
            .iter()
            .position(|setting| *setting == Setting::IndexDelete)
            .expect("the row is there while the mode is on");
        app.settings_panel = Some(row);
        app.adjust_setting(1);
        app.adjust_setting(1);
        let said = app
            .notice
            .as_ref()
            .expect("the refusal is said")
            .lines
            .join("\n");
        assert!(
            said.contains("the terminal cannot delete the index here"),
            "the machine's own words: {said}"
        );
    }

    #[test]
    fn tui_open_terminal_copy_name_and_copy_folder_actions_work() {
        let mut app = app_with("report");
        app.results = vec!["/work/docs/report.txt".to_string()];
        app.selected = 0;

        assert!(!app.run_action(LauncherAction::CopyName));
        let notice = app.notice.as_ref().expect("notice shown");
        assert!(notice.lines.join("\n").contains("report.txt"));

        assert!(!app.run_action(LauncherAction::CopyFolder));
        let notice = app.notice.as_ref().expect("notice shown");
        assert!(notice.lines.join("\n").contains("/work/docs"));

        assert!(!app.run_action(LauncherAction::OpenTerminal));
        let notice = app.notice.as_ref().expect("notice shown");
        assert!(notice.lines.join("\n").contains("/work/docs"));
    }

    /// The sync row is the mode's too, and the terminal owns no index to
    /// rebuild: it says so instead of doing nothing.
    #[test]
    fn the_sync_row_refuses_in_the_terminal() {
        let mut app = app_with("main");
        app.run_action(LauncherAction::Settings);
        app.app.set_advanced(true);
        let row = app
            .panel_setting_rows()
            .iter()
            .position(|setting| *setting == Setting::IndexSync)
            .expect("the row is there while the mode is on");
        app.settings_panel = Some(row);
        handle_key(&mut app, press_key(KeyCode::Enter));
        let said = app
            .notice
            .as_ref()
            .expect("the refusal is said")
            .lines
            .join("\n");
        assert!(
            said.contains("cannot rebuild an index it does not own"),
            "the terminal's own words: {said}"
        );
    }

    /// The stop row asks the machine, and the notice carries the tool's own
    /// sentence. A refusal names the command that would do it as
    /// administrator, because a service is the one thing the tool does not
    /// own and a bare "access denied" leaves the user with nothing to run.
    #[test]
    fn the_stop_row_asks_the_machine_and_a_refusal_names_the_command() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        app.app.set_advanced(true);
        let row = app
            .panel_setting_rows()
            .iter()
            .position(|setting| *setting == Setting::StopDaemon)
            .expect("the row is there while the mode is on");
        app.settings_panel = Some(row);

        // `Enter` on the row runs it, the way a step does.
        handle_key(&mut app, press_key(KeyCode::Enter));
        assert!(
            calls.borrow().iter().any(|call| call == "stop-daemon"),
            "the machine was asked: {:?}",
            calls.borrow()
        );
        let notice = app.notice.as_ref().expect("the outcome is said");
        assert!(
            notice
                .lines
                .join("\n")
                .contains("the daemon was stopped and every searchd was closed"),
            "the notice carries the tool's own sentence: {:?}",
            notice.lines
        );

        // A machine that cannot stop it says so, and the command that would.
        let mut app = app_with("main");
        app.app.set_advanced(true);
        let row = app
            .panel_setting_rows()
            .iter()
            .position(|setting| *setting == Setting::StopDaemon)
            .expect("the row is there while the mode is on");
        app.settings_panel = Some(row);
        app.adjust_setting(1);
        let said = app
            .notice
            .as_ref()
            .expect("the refusal is said")
            .lines
            .join("\n");
        assert!(
            said.contains("the terminal cannot stop the daemon here"),
            "the machine's own words come first: {said}"
        );
        assert!(
            said.contains("sc stop rgy-searchd") && said.contains("as administrator"),
            "and the command that would do it as administrator is named: {said}"
        );
    }

    /// The bundle's two rows exist only while the advanced mode is on, and
    /// with it on they sit beside the other machine rows — after the index's
    /// delete and before the way back, which is still the last.
    #[test]
    fn the_bundle_rows_come_with_the_advanced_mode() {
        let mut app = app_with("main");
        app.run_action(LauncherAction::Settings);
        let plain = app.panel_setting_rows();
        assert!(
            !plain.contains(&Setting::Export) && !plain.contains(&Setting::Import),
            "the mode is off and neither row is offered"
        );
        app.app.set_advanced(true);
        let rows = app.panel_setting_rows();
        let at = |setting: Setting| rows.iter().position(|row| *row == setting);
        let delete = at(Setting::IndexDelete).expect("the index's delete");
        let export = at(Setting::Export).expect("the export row");
        let import = at(Setting::Import).expect("the import row");
        let defaults = at(Setting::Defaults).expect("the way back");
        assert!(delete < export && export < import && import < defaults);
        assert_eq!(rows.last(), Some(&Setting::Defaults));
    }

    /// The export row writes through the machine, names the file it wrote,
    /// and the settings it carries are the panel's — with the path and the
    /// count of stars in the sentence.
    #[test]
    fn the_export_row_writes_and_names_the_file() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        app.app.set_advanced(true);
        // What the panel is showing is what goes into the bundle: a key
        // stepped in the session and not yet read back from a store.
        app.settings.overlay.width = 780;
        app.stars.add("C:/a/notes.txt");
        app.stars.add("C:/b/report.pdf");
        let row = app
            .panel_setting_rows()
            .iter()
            .position(|setting| *setting == Setting::Export)
            .expect("the row is there while the mode is on");
        app.settings_panel = Some(row);
        handle_key(&mut app, press_key(KeyCode::Enter));

        let logged = calls.borrow().clone();
        assert!(
            logged.iter().any(|call| call == "save"),
            "the panel's settings go down first: {logged:?}"
        );
        assert!(
            logged
                .iter()
                .any(|call| call == "export:780:C:/a/notes.txt|C:/b/report.pdf"),
            "the bundle carries the panel's settings and the star set: {logged:?}"
        );
        let said = app
            .notice
            .as_ref()
            .expect("the outcome is said")
            .lines
            .join("\n");
        assert!(said.contains("/cache/rgy/rgy-export.tsv"), "{said}");
        assert!(said.contains("2 stars"), "the count has its noun: {said}");
    }

    /// The import row asks the machine to read the bundle, and the panel and
    /// the star set wear what it applied; the sentence says **replaced**. A
    /// bundle that does not parse is refused and changes nothing: the
    /// settings and the stars are the ones the session had.
    #[test]
    fn the_import_row_replaces_both_parts_and_a_bad_bundle_changes_nothing() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let stars = Rc::new(RefCell::new(rgy_launcher::Stars::new()));
        stars.borrow_mut().add("C:/old/star.txt");
        let mut app = with_runner_and_stars(app_with("main"), calls.clone(), store, stars);
        app.run_action(LauncherAction::Settings);
        app.app.set_advanced(true);

        // A machine whose bundle does not parse: the refusal is the whole of
        // it and the session is as it was.
        let row = app
            .panel_setting_rows()
            .iter()
            .position(|setting| *setting == Setting::Import)
            .expect("the row is there while the mode is on");
        app.settings_panel = Some(row);
        let before = app.settings.clone();
        let stars_before = app.stars.clone();
        // First press arms confirmation and does not import yet.
        handle_key(&mut app, press_key(KeyCode::Enter));
        assert!(app.confirm_import);
        assert!(calls.borrow().iter().all(|c| c != "import"));
        // Second press performs the import and refuses cleanly.
        handle_key(&mut app, press_key(KeyCode::Enter));
        assert!(!app.confirm_import);
        let said = app
            .notice
            .as_ref()
            .expect("the refusal is said")
            .lines
            .join("\n");
        assert!(said.contains("nothing was changed"), "{said}");
        assert_eq!(app.settings, before, "the settings are as they were");
        assert_eq!(app.stars, stars_before, "and the stars");

        // A machine whose bundle parses: what it applied is worn, and the
        // sentence says both parts were replaced.
        let mut imported = Settings::default();
        imported.overlay.width = 900;
        let mut imported_stars = rgy_launcher::Stars::new();
        imported_stars.add("C:/new/star.txt");
        app.runner = Box::new(MockRunner {
            calls: calls.clone(),
            settings: Rc::new(RefCell::new(Settings::default())),
            queries: Rc::new(RefCell::new(Queries::new())),
            stars: Rc::new(RefCell::new(rgy_launcher::Stars::new())),
            bundle: Some(crate::Bundle {
                settings: imported.clone(),
                stars: imported_stars,
                path: String::from("/cache/rgy/rgy-export.tsv"),
            }),
        });
        handle_key(&mut app, press_key(KeyCode::Enter));
        assert!(app.confirm_import);
        handle_key(&mut app, press_key(KeyCode::Enter));
        assert!(!app.confirm_import);
        assert_eq!(app.settings.overlay.width, 900, "the panel wears it");
        assert_eq!(app.stars.paths(), ["C:/new/star.txt"], "and the star set");
        let said = app
            .notice
            .as_ref()
            .expect("the outcome is said")
            .lines
            .join("\n");
        assert!(
            said.contains("replaced"),
            "the sentence says what it did: {said}"
        );
        assert!(said.contains("1 star"), "the count has its noun: {said}");
    }

    #[test]
    fn f1_help_toggle_and_scroll_work() {
        let mut app = app_with("main");
        assert_eq!(handle_key(&mut app, press_key(KeyCode::F(1))), Action::None);
        assert_eq!(app.help_scroll, Some(0));
        assert_eq!(handle_key(&mut app, press_key(KeyCode::Down)), Action::None);
        assert_eq!(app.help_scroll, Some(1));
        assert_eq!(
            handle_key(&mut app, press_key(KeyCode::PageDown)),
            Action::None
        );
        assert_eq!(app.help_scroll, Some(9));
        assert_eq!(handle_key(&mut app, press_key(KeyCode::F(1))), Action::None);
        assert_eq!(app.help_scroll, None);
    }

    #[test]
    fn friendliness_shortcuts_star_query_and_esc_clear_work() {
        // Ctrl+, opens settings.
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(','), KeyModifiers::CONTROL)
            ),
            Action::Run(LauncherAction::Settings)
        );
        assert!(!app.run_action(LauncherAction::Settings));
        app.close_notice();

        // Smart Ctrl+Left/Right falls back to word movement when tab strip is hidden.
        assert!(!app.strip_visible());
        app.input = String::from("alpha beta");
        app.caret = app.input_len();
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL)
            ),
            Action::Moved
        );
        assert!(app.caret < app.input_len());

        // Two-stage Esc clears query first when esc.clear is enabled.
        app.settings.esc_clear = true;
        assert_eq!(
            handle_key(&mut app, press_key(KeyCode::Esc)),
            Action::Edited
        );
        assert!(app.input.is_empty());
        assert_eq!(handle_key(&mut app, press_key(KeyCode::Esc)), Action::None);

        // `>stars` / `star:` lists starred items directly.
        app.stars.add("C:/notes/todo.md");
        app.stars.add("C:/work/plan.md");
        app.run_action(LauncherAction::Stars);
        assert_eq!(app.input, "star:");
        assert_eq!(app.results.len(), 2);
        app.input = String::from("star:todo");
        app.caret = app.input_len();
        app.search();
        assert_eq!(app.results, vec!["C:/notes/todo.md"]);

        // Alt+1 opens slot 1 with runner.
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('1'), KeyModifiers::ALT)
            ),
            Action::Run(LauncherAction::Open)
        );
    }

    #[test]
    fn tui_mouse_tabs_rows_context_and_live_scrollable_preview_work() {
        let dir = std::env::temp_dir().join(format!("rgy-tui-friendliness-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let f1 = dir.join("alpha.txt");
        let f2 = dir.join("beta.txt");
        let mut body1 = String::new();
        for i in 1..=40 {
            body1.push_str(&format!("alpha line {i}\n"));
        }
        std::fs::write(&f1, &body1).expect("write f1");
        std::fs::write(&f2, "beta line 1\n").expect("write f2");

        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_new(), calls.clone(), store);
        app.settings.tabs.set_len(2);
        app.take_tabs();
        let saved_active = app.settings.tabs.active();
        if saved_active != app.tabs.active() {
            app.select_tab(saved_active);
        }
        app.results = vec![
            f1.to_string_lossy().into_owned(),
            f2.to_string_lossy().into_owned(),
        ];
        app.matched = vec![vec![], vec![]];
        let mut out = Vec::new();
        app.draw(&mut out, (80, 20)).expect("draw frame");

        // Tab click switches active tab.
        let tab_row = app.tab_row.expect("strip row recorded") as u16;
        let tab2_col = app.tab_spans[1].0;
        assert_eq!(
            app.handle_mouse(term::MouseEvent {
                kind: term::MouseKind::Press(term::MouseButton::Left),
                column: tab2_col,
                row: tab_row,
                modifiers: term::KeyModifiers::NONE,
            }),
            Some(Action::Edited)
        );
        assert_eq!(app.tabs.active(), 1);

        // Restore results on the active tab, redraw at selected=0 with preview open,
        // then test PageDown scroll and live refresh on Down.
        app.results = vec![
            f1.to_string_lossy().into_owned(),
            f2.to_string_lossy().into_owned(),
        ];
        app.matched = vec![vec![], vec![]];
        app.draw(&mut out, (80, 20)).expect("draw frame");
        app.selected = 0;
        app.run_action(LauncherAction::Preview);
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while app.previewing.is_some() {
            app.take_news();
            assert!(Instant::now() < deadline, "preview timed out");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            handle_key(&mut app, press_key(KeyCode::PageDown)),
            Action::None
        );
        let scrolled = app
            .notice
            .as_ref()
            .and_then(|n| n.preview.as_ref())
            .map(|p| p.scroll);
        assert!(scrolled.unwrap_or(0) > 0, "PageDown scrolled preview");

        // Pressing Down updates preview live to second file.
        assert_eq!(
            handle_key(&mut app, press_key(KeyCode::Down)),
            Action::Moved
        );
        assert_eq!(
            app.previewing.as_deref(),
            Some(f2.to_string_lossy().as_ref()),
            "moving selection refreshes open preview live"
        );
        app.close_notice();
        app.draw(&mut out, (80, 20))
            .expect("draw frame without panel");

        // Right-click on row opens ActionMenu.
        let list_row = app.list_row as u16;
        app.handle_mouse(term::MouseEvent {
            kind: term::MouseKind::Press(term::MouseButton::Right),
            column: 5,
            row: list_row,
            modifiers: term::KeyModifiers::NONE,
        });
        assert!(app.action_menu.is_some(), "right-click opens ActionMenu");
        app.close_notice();

        // Double-click opens row with runner.
        app.last_click = None;
        let click = term::MouseEvent {
            kind: term::MouseKind::Press(term::MouseButton::Left),
            column: 5,
            row: list_row,
            modifiers: term::KeyModifiers::NONE,
        };
        app.handle_mouse(click);
        app.handle_mouse(click);
        assert!(
            calls.borrow().iter().any(|c| c.starts_with("open:")),
            "double-click opens the clicked row: {:?}",
            calls.borrow()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn light_theme_uses_dark_ink_on_light_bg_for_ansi16_and_border_role() {
        let ansi = Palette::resolved(Theme::LIGHT, false);
        assert_eq!(ansi.bg, Color::White);
        assert_eq!(ansi.ink, Color::Black);
        assert_eq!(ansi.border, Color::Grey);
        assert_eq!(ansi.selected, Color::Grey);
        assert_eq!(ansi.accent, Color::DarkBlue);
        assert_eq!(ansi.matched, Color::DarkYellow);
        assert_eq!(ansi.good, Color::DarkGreen);

        let midnight = Palette::resolved(Theme::MIDNIGHT, true);
        let mut app = app_with("main");
        app.palette = midnight;
        let mut raw = Vec::new();
        app.draw(&mut raw, (80, 20)).expect("draws");
        let out = String::from_utf8_lossy(&raw);
        let border_seq = format!(
            "\x1b[38;2;{};{};{}m",
            Theme::MIDNIGHT.border.r,
            Theme::MIDNIGHT.border.g,
            Theme::MIDNIGHT.border.b
        );
        assert!(
            out.contains(&border_seq),
            "frame rule uses border role: {border_seq:?}"
        );
    }

    #[test]
    fn theme_command_applies_previews_reverts_and_preserves_overrides() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let mut initial = Settings::default();
        initial
            .tui
            .set_by_name(
                "accent",
                Rgb {
                    r: 0x11,
                    g: 0x22,
                    b: 0x33,
                },
            )
            .expect("accent is a role");
        let store = Rc::new(RefCell::new(initial.clone()));
        let mut app = with_runner(app_with("main"), calls.clone(), store.clone());
        app.settings = initial;
        app.palette = Palette::of(app.settings.tui.theme(Theme::MIDNIGHT));

        // Direct `>theme dracula` persists and keeps tui.colour overrides.
        app.input = ">theme dracula".to_string();
        app.run_action(LauncherAction::Theme);
        assert_eq!(app.settings.tui.template, "dracula");
        assert!(calls.borrow().iter().any(|c| c == "save"));
        assert_eq!(
            app.settings.tui.theme(Theme::MIDNIGHT).accent,
            Rgb {
                r: 0x11,
                g: 0x22,
                b: 0x33,
            }
        );

        // `>theme` opens interactive picker; Down previews next theme; Esc reverts.
        calls.borrow_mut().clear();
        app.input = ">theme".to_string();
        app.run_action(LauncherAction::Theme);
        assert!(app.theme_picker.is_some());
        panel_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let previewed = app.settings.tui.template.clone();
        assert_ne!(previewed, "dracula");
        assert!(
            calls.borrow().is_empty(),
            "live preview must not write disk"
        );
        panel_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.theme_picker.is_none());
        assert_eq!(app.settings.tui.template, "dracula");

        // Re-open, move Down, and Enter commits the chosen theme.
        app.input = ">theme".to_string();
        app.run_action(LauncherAction::Theme);
        panel_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        panel_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.theme_picker.is_none());
        assert_eq!(app.settings.tui.template, previewed);
        assert!(calls.borrow().iter().any(|c| c == "save"));

        // Stepping Setting::Tui in settings panel also preserves overrides.
        app.run_action(LauncherAction::Settings);
        let tui_row = app
            .panel_setting_rows()
            .iter()
            .position(|s| *s == Setting::Tui)
            .expect("Setting::Tui row");
        app.settings_panel = Some(tui_row);
        app.adjust_setting(1);
        assert_eq!(
            app.settings.tui.theme(Theme::MIDNIGHT).accent,
            Rgb {
                r: 0x11,
                g: 0x22,
                b: 0x33,
            }
        );
    }

    #[test]
    fn calc_mode_split_multiselect_and_auto_theme_work_in_tui() {
        use std::cell::RefCell;
        use std::rc::Rc;

        struct QoLRunner {
            copied: Rc<RefCell<Vec<String>>>,
            light: bool,
        }
        impl Runner for QoLRunner {
            fn available(&self) -> bool {
                true
            }
            fn open(&self, _path: &str) -> Result<(), String> {
                Ok(())
            }
            fn open_folder(&self, _path: &str) -> Result<(), String> {
                Ok(())
            }
            fn copy_path(&self, text: &str) -> Result<&'static str, String> {
                self.copied.borrow_mut().push(text.to_string());
                Ok("copied")
            }
            fn paste_text(&self) -> Option<String> {
                None
            }
            fn settings(&self) -> Settings {
                Settings {
                    tui: rgy_launcher::Palette::on("auto"),
                    theme_dark: String::from("my-dark"),
                    theme_light: String::from("light"),
                    ..Settings::default()
                }
            }
            fn save_settings(&self, _settings: &Settings) -> Result<(), String> {
                Ok(())
            }
            fn queries(&self) -> Queries {
                Queries::new()
            }
            fn save_queries(&self, _queries: &Queries) -> Result<(), String> {
                Ok(())
            }
            fn start_daemon(&self) -> Result<String, String> {
                Ok(String::from("ok"))
            }
            fn custom_themes(&self) -> Vec<(String, Theme)> {
                vec![("my-dark".to_string(), Theme::DRACULA)]
            }
            fn system_is_light(&self) -> bool {
                self.light
            }
            fn recents(&self) -> Vec<String> {
                vec!["recent-a".to_string()]
            }
        }

        let copied = Rc::new(RefCell::new(Vec::new()));
        let mut app = app_with("");
        app.runner = Box::new(QoLRunner {
            copied: copied.clone(),
            light: false,
        });
        app.settings = app.runner.settings();
        app.apply_tui_palette();
        assert_eq!(app.resolve_tui_theme(), Theme::DRACULA);

        app.runner = Box::new(QoLRunner {
            copied: copied.clone(),
            light: true,
        });
        assert_eq!(app.resolve_tui_theme(), Theme::LIGHT);

        // Inline calc evaluation + Enter copies raw answer.
        app.input = "= 21 * 2".to_string();
        app.caret = app.input_len();
        app.search();
        assert_eq!(
            app.calc_result.as_ref().map(|c| c.copy_value.as_str()),
            Some("42")
        );
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(copied.borrow().last().map(String::as_str), Some("42"));
        app.close_notice();

        // Alt+M cycles search mode cleanly.
        app.input = "invoice".to_string();
        app.caret = app.input_len();
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT),
            ),
            Action::Run(LauncherAction::ToggleMode)
        );
        app.run_action(LauncherAction::ToggleMode);
        assert_eq!(app.input, "grep:invoice");

        // Multi-select + Ctrl+C copies newline-joined paths + Esc clears marks.
        app.results = vec!["/a/one.rs".to_string(), "/a/two.rs".to_string()];
        app.matched = vec![vec![], vec![]];
        app.selected = 0;
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL),
        );
        assert_eq!(app.marked, vec!["/a/one.rs".to_string()]);
        handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        assert!(app.marked.contains(&"/a/two.rs".to_string()));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        );
        assert_eq!(
            copied.borrow().last().map(String::as_str),
            Some("/a/one.rs\n/a/two.rs")
        );
        app.close_notice();
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.marked.is_empty());

        // Directory browse & Backspace pop + Alt+P split toggle + syntax highlight.
        app.results = vec!["/home/dana/docs/".to_string()];
        app.matched = vec![vec![]];
        app.selected = 0;
        app.clamp_selection();
        app.anchor = None;
        app.input = "docs".to_string();
        app.caret = app.input_len();
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            Action::Edited
        );
        assert_eq!(app.input, "/home/dana/docs/");
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            ),
            Action::Edited
        );
        assert_eq!(app.input, "/home/dana/");

        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT),
            ),
            Action::Run(LauncherAction::ToggleSplit)
        );
        // The split needs a wide frame: on a narrow one the key says so
        // and the flag stays as it was (the picture would refuse the pane).
        app.last_width = 80;
        app.run_action(LauncherAction::ToggleSplit);
        assert!(!app.split_preview);
        assert!(app.notice.is_some(), "the narrow refusal is said");
        app.last_width = 120;
        app.run_action(LauncherAction::ToggleSplit);
        assert!(app.split_preview);
        let rendered =
            render_highlighted_preview("fn main() { 42 }", Some("rs"), Some("main"), &app.palette);
        assert!(!rendered.is_empty());
    }

    #[test]
    fn tui_calc_elide_names_capslock_empty_and_menu_bugs_stay_fixed() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);

        // 1. Calc banner uses copy_value + detail, not calc.display ("= =").
        app.input = "= 21 * 2".to_string();
        app.search();
        app.draw(&mut Vec::new(), (80, 12)).unwrap();
        let frame = app.painted.join("\n");
        assert!(
            !frame.contains("= ="),
            "calc banner must not double '=': {frame}"
        );
        assert!(frame.contains("42"));

        // 2. elide_head preserves the start of code lines.
        assert_eq!(elide_head("fn very_long_identifier()", 10), "fn very_l…");
        assert_eq!(elide_head("漢字テスト", 5), "漢字…");

        // 3. 1-based highlight_line matches numbered lines cleanly.
        let notice = Notice {
            title: "preview".into(),
            lines: vec![],
            preview: Some(rgy_launcher::Preview {
                title: "t.rs".into(),
                lines: vec![
                    "… (lines 1..9)".into(),
                    "line nine".into(),
                    "line ten".into(),
                ],
                start_line: 9,
                highlight_line: Some(10),
                scroll: 0,
                ..rgy_launcher::Preview::default()
            }),
        };
        let rendered_rows = notice.rows_with(60, &app.palette, Some("rs"), None);
        assert!(
            rendered_rows[3].contains(";7") || rendered_rows[3].contains("\x1b[7"),
            "1-based line 10 must be highlighted: {:?}",
            rendered_rows
        );
        assert!(!rendered_rows[2].contains(";7") && !rendered_rows[2].contains("\x1b[7"));

        // 4. name_of / parent_of trim trailing separators on directory browse paths.
        assert_eq!(name_of("/home/dana/docs/"), "docs");
        assert_eq!(parent_of("/home/dana/docs/"), "/home/dana");

        // 5. CapsLock Ctrl shortcuts ('C', 'K', 'P') work cleanly.
        app.input.clear();
        app.search();
        app.results = vec!["/a/one.rs".into()];
        app.matched = vec![vec![]];
        app.marked = vec!["/a/one.rs".into()];
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('C'), KeyModifiers::CONTROL),
        );
        assert!(app.marked.is_empty());
        app.close_notice();
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('K'), KeyModifiers::CONTROL)
            ),
            Action::Run(LauncherAction::Menu)
        );
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('P'), KeyModifiers::CONTROL)
            ),
            Action::Run(LauncherAction::Preview)
        );

        // 6. ActionMenu targets menu.path even if selection changed before Run fires.
        app.results = vec!["/a/first.rs".into(), "/a/second.rs".into()];
        app.matched = vec![vec![], vec![]];
        app.selected = 0;
        app.action_menu = Some(ActionMenu {
            path: "/a/target.rs".into(),
            actions: vec![LauncherAction::CopyPath],
            selected: 0,
        });
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            panel_key(&mut app, enter),
            Some(Action::Run(LauncherAction::CopyPath))
        );
        app.selected = 1;
        app.run_action(LauncherAction::CopyPath);
        assert!(
            calls.borrow().iter().any(|c| c.contains("/a/target.rs")),
            "ActionMenu must act on menu.path: {:?}",
            calls.borrow()
        );

        // 7. EmptyView::Recent clears list on empty query so draw renders recent history.
        app.settings.empty_view = EmptyView::Recent;
        app.input.clear();
        app.search();
        assert!(app.results.is_empty());
        app.draw(&mut Vec::new(), (80, 12)).unwrap();

        // 8. Setting::NewlineKey cycles cleanly through NewlineKey::ALL in settings panel.
        let newline_idx = app
            .panel_setting_rows()
            .iter()
            .position(|s| *s == Setting::NewlineKey)
            .expect("Setting::NewlineKey in panel rows");
        app.settings_panel = Some(newline_idx);
        app.adjust_setting(1);
        assert_eq!(app.settings.newline_key, NewlineKey::CtrlEnter);
        app.adjust_setting(1);
        assert_eq!(app.settings.newline_key, NewlineKey::AltEnter);
        app.adjust_setting(1);
        assert_eq!(app.settings.newline_key, NewlineKey::Enter);

        // 9. Setting::Symlinks cycles through Show -> Dedup -> Hide and applies to composed query.
        let sym_idx = app
            .panel_setting_rows()
            .iter()
            .position(|s| *s == Setting::Symlinks)
            .expect("Setting::Symlinks in panel rows");
        app.settings_panel = Some(sym_idx);
        app.adjust_setting(1);
        assert_eq!(app.settings.symlinks, SymlinkFilter::Dedup);
        app.input.clear();
        assert!(app.composed().as_text().is_empty());
        app.input.push_str("report");
        assert_eq!(app.composed().names, "report links:dedup");
        app.adjust_setting(1);
        assert_eq!(app.settings.symlinks, SymlinkFilter::Hide);
        assert_eq!(app.composed().names, "report links:hide");
        app.adjust_setting(1);
        assert_eq!(app.settings.symlinks, SymlinkFilter::Show);
        assert_eq!(app.composed().names, "report");

        // 9b. Setting::Cloud cycles through Show -> Hide -> Only -> Show and applies to composed query.
        let cloud_idx = app
            .panel_setting_rows()
            .iter()
            .position(|s| *s == Setting::Cloud)
            .expect("Setting::Cloud in panel rows");
        app.settings_panel = Some(cloud_idx);
        app.adjust_setting(1);
        assert_eq!(app.settings.cloud, CloudFilter::Hide);
        assert_eq!(app.composed().names, "report cloud:hide");
        app.adjust_setting(1);
        assert_eq!(app.settings.cloud, CloudFilter::Only);
        assert_eq!(app.composed().names, "report cloud:only");
        app.adjust_setting(1);
        assert_eq!(app.settings.cloud, CloudFilter::Show);
        assert_eq!(app.composed().names, "report");

        // 10. Cloud results render a subtle [cloud] badge in result_cell.
        app.results = vec!["C:\\Nextcloud\\deck.pptx".to_string()];
        app.matched = vec![vec![]];
        app.clouds = vec![true];
        let cloud_cell = strip_ansi(&app.result_cell(0, 80));
        assert!(cloud_cell.contains("[cloud]"), "{cloud_cell:?}");

        // 11. Action::Ignore writes .rgyignore and removes the hit immediately from TUI results.
        let ig_dir = std::env::temp_dir().join(format!("rgy-tui-ignore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ig_dir);
        std::fs::create_dir_all(&ig_dir).unwrap();
        let noisy = ig_dir.join("ignore_me.txt");
        std::fs::write(&noisy, b"x").unwrap();
        app.results = vec![noisy.to_string_lossy().into_owned()];
        app.matched = vec![vec![]];
        app.clouds = vec![false];
        app.selected = 0;
        let _ = app.run_action(LauncherAction::Ignore);
        assert!(app.results.is_empty());
        assert_eq!(
            std::fs::read_to_string(ig_dir.join(".rgyignore")).unwrap(),
            "ignore_me.txt\n"
        );
        let _ = std::fs::remove_dir_all(&ig_dir);
    }

    #[test]
    fn tui_tab_edit_reopen_pin_dup_navigation_and_badges_work() {
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let initial = Settings {
            tabs: Tabs::of([
                Tab::with("Docs", "ext:pdf")
                    .with_mode(Some(SearchMode::Semantic))
                    .with_accent(Some(Rgb {
                        r: 0x3b,
                        g: 0x82,
                        b: 0xf6,
                    })),
                Tab::with("Code", "ext:rs"),
            ]),
            ..Settings::default()
        };
        let store = std::rc::Rc::new(std::cell::RefCell::new(initial));
        let mut app = with_runner(app_with("report"), calls, store);
        app.take_tabs();
        app.input = "report".to_string();
        app.caret = app.input_len();
        app.results = vec!["docs/report.pdf".to_string()];

        // Default mode + count badge + accent escape in strip_line.
        let comp = app.composed();
        assert_eq!(comp.names, "ext:pdf");
        assert_eq!(comp.content.as_deref(), Some("sem:report"));
        let strip = app.strip_line();
        let plain_strip = strip_ansi(&strip);
        assert!(plain_strip.contains("[sem]"), "{plain_strip:?}");
        assert!(plain_strip.contains("(1)"), "{plain_strip:?}");
        assert!(strip.contains("38;2;59;130;246"), "{strip:?}");

        // Ctrl+2 switches to tab 1 with independent empty query; Ctrl+1 restores "report".
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('2'), KeyModifiers::CONTROL)
            ),
            Action::Edited
        );
        assert_eq!(app.tabs.active(), 1);
        assert_eq!(app.input, "");
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('1'), KeyModifiers::CONTROL)
            ),
            Action::Edited
        );
        assert_eq!(app.tabs.active(), 0);
        assert_eq!(app.input, "report");

        // >edit-tab opens dialog in edit mode, footer uses edit_tab_hint, Enter updates in place.
        assert!(!app.run_action(LauncherAction::EditTab));
        assert_eq!(
            app.new_tab.as_ref().and_then(|d| d.editing_index()),
            Some(0)
        );
        let footer = strip_ansi(&app.footer_line(120));
        assert!(
            footer.contains(Text::for_lang(app.lang).edit_tab_hint),
            "{footer:?}"
        );
        let _ = handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE),
        );
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::Edited
        );
        assert_eq!(app.settings.tabs.all()[0].label, "Docs!");

        // Duplicate, close, and Ctrl+Shift+T reopen.
        let _ = app.run_action(LauncherAction::DuplicateTab);
        assert_eq!(app.tabs.len(), 3);
        let _ = app.close_tab();
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(
                    KeyCode::Char('t'),
                    KeyModifiers::CONTROL.union(KeyModifiers::SHIFT)
                )
            ),
            Action::Run(LauncherAction::ReopenTab)
        );
        let _ = app.run_action(LauncherAction::ReopenTab);
        assert_eq!(app.tabs.len(), 3);

        // Pin tab 0 -> close_tab_at(0) refuses.
        app.select_tab(0);
        let _ = app.run_action(LauncherAction::PinTab);
        assert!(app.settings.tabs.all()[0].pinned);
        assert_eq!(app.close_tab_at(0), Action::None);

        // Ctrl+Alt+T maps to OpenTerminal.
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(
                    KeyCode::Char('t'),
                    KeyModifiers::CONTROL.union(KeyModifiers::ALT)
                )
            ),
            Action::Run(LauncherAction::OpenTerminal)
        );

        // Setting::TabKeepQuery toggles cleanly in panel.
        let kq_idx = app
            .panel_setting_rows()
            .iter()
            .position(|s| *s == Setting::TabKeepQuery)
            .expect("Setting::TabKeepQuery in TUI rows");
        app.settings_panel = Some(kq_idx);
        app.adjust_setting(1);
        assert!(!app.settings.tab_keep_query);
    }

    #[test]
    fn tui_latency_display_modes_and_settings_ctrl_e_work() {
        let mut app = app_with("alpha");
        app.lang = Lang::English;
        app.meter = LatencyMeter::new();
        app.meter.record(10_000);
        app.meter.record(2_000);
        app.meter.record(4_000);

        // Average mode hides the Unicode sparkline blocks and shows last + avg.
        app.settings.latency_display = LatencyDisplay::Average;
        let avg_footer = strip_ansi(&app.footer_line(120));
        assert!(avg_footer.contains("4.0 ms"), "{avg_footer}");
        assert!(avg_footer.contains("avg 3.0 ms"), "{avg_footer}");
        assert!(
            !avg_footer
                .chars()
                .any(|c| ('\u{2581}'..='\u{2588}').contains(&c)),
            "Average mode must hide sparkline blocks: {avg_footer}"
        );

        // Off mode hides all timing text from footer.
        app.settings.latency_display = LatencyDisplay::Off;
        let off_footer = strip_ansi(&app.footer_line(120));
        assert!(!off_footer.contains("ms"), "{off_footer}");
        assert!(!off_footer.contains("avg"), "{off_footer}");

        // Ctrl+E in Settings panel opens settings.json without closing the panel.
        app.settings_panel = Some(0);
        let _ = handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
        );
        assert!(app.settings_panel.is_some());
        assert!(app.notice.is_some());
    }

    #[test]
    fn tui_settings_categories_filter_reset_and_vision_cues_work() {
        let mut app = app_with("maintenance");
        app.settings_panel = Some(0);

        // Tab steps category from All -> General.
        let _ = handle_key(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.app.settings_category(), SettingsCategory::General);
        assert!(app.panel_setting_rows().contains(&Setting::Language));

        // `/` live filters rows inside Settings.
        let _ = handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
        );
        assert!(app.app.settings_filtering());
        let _ = handle_key(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT));
        assert_eq!(app.app.settings_category(), SettingsCategory::All);
        for c in "vision".chars() {
            let _ = handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            );
        }
        assert!(app.panel_setting_rows().contains(&Setting::VisionProfile));
        assert!(!app.panel_setting_rows().contains(&Setting::Width));

        // Esc exits filtering while keeping Settings open.
        let _ = handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.app.settings_filtering());
        assert!(app.settings_panel.is_some());

        // `>adapt` honestly reports terminal limitation.
        app.run_action(LauncherAction::AdaptBackdrop);
        assert!(app.notice.is_some());

        // `non_color_cues` adds ANSI underline around matched query tokens.
        app.settings.vision.non_color_cues = true;
        let (styled, _) = app.styled_name(0, "maintenance.txt", 40);
        assert!(
            styled.contains("\x1b[4m"),
            "expected underline escape: {styled:?}"
        );
    }
}
