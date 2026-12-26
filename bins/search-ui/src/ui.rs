// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive full-screen TUI search over an in-memory index or [`rgy_launcher::Source`].

use crate::preview;
use crate::runner::{NoRunner, Runner};
use crate::term::{self, Color, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, Paint};
use rgy_launcher::Action as LauncherAction;
use rgy_launcher::ContentBackend;
use rgy_launcher::Layer;
use rgy_launcher::Overrides;
use rgy_launcher::Settings;
use rgy_launcher::latency::{LatencyDisplay, LatencyMeter, duration};
use rgy_launcher::newtab::NewTab;
use rgy_launcher::results::IconInfo;
use rgy_launcher::settings::{
    CloudFilter, CornerStyle, EmptyView, Hotkey, NewlineKey, PreviewLayout, SparkStyle,
    SymlinkFilter,
};
use rgy_launcher::tabs::{Tabs, compose};
use rgy_launcher::text::{Brand, Lang, Text, fill};
use rgy_launcher::theme::{CasSyntax, CasSyntaxColors, Rgb, Theme};
use rgy_launcher::{
    AdaptiveMode, AdaptiveStrategy, Binding, Bindings, CalcResult, CalcSpanKind, Queries,
    SearchMode, Setting, SettingsCategory, Shortcut, TokenKind, VisionProfile, VisionSurface,
    highlight_calc_result, highlight_line,
};
use rgy_name_core::live::Live;
use rgy_name_core::name_query::{Alternatives, Hit, Searcher};
use std::io::Write;
use std::time::Instant;

/// Whether the host advertises 24-bit colour (`COLORTERM`, `WT_SESSION`, or `TERM_PROGRAM`).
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

    /// Cached `NO_COLOR` check. Evaluated once and stored in [`Palette`] so emitters stay environment-independent (and byte-pinning tests do not depend on the
    pub fn no_colour() -> bool {
        use std::sync::OnceLock;
        static DISABLED: OnceLock<bool> = OnceLock::new();
        *DISABLED.get_or_init(|| !std::env::var("NO_COLOR").unwrap_or_default().is_empty())
    }
}

/// Resolved colour roles for one frame (8-role parity with `rgy_launcher::Theme`).
struct Palette {
    bg: Color,
    ink: Color,
    dim: Color,
    accent: Color,
    matched: Color,
    good: Color,
    #[allow(dead_code)]
    selected: Color,
    border: Color,
}

impl Palette {
    fn of(theme: Theme) -> Palette {
        let palette = Palette::resolved(theme, palette::truecolor());
        if palette::no_colour() {
            return palette.without_colour();
        }
        palette
    }

    /// Clears all colour roles while keeping non-colour attributes (bold, reverse) for `NO_COLOR`.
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

    /// Split out from [`Palette::of`] so tests can pin both truecolor and ANSI-16 branches.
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

/// Matches kept for ranking. Beyond this the list is already far longer than a screen, and the true total is reported separately.
const MAX_RESULTS: usize = 20_000;
/// Screens fetched per query. Measured on a 971,675-entry index (CachyOS): requesting 20,000 hits cost 1,255 ms per keystroke; a small window costs milliseconds.
const PAGE_WINDOW: usize = 8;
/// Keystrokes remembered for the footer sparkline and percentiles.
#[cfg_attr(not(test), allow(dead_code))]
const LATENCY_SAMPLES: usize = 64;
const MIN_WIDTH: usize = 40;
const MIN_HEIGHT: usize = 8;

/// Window within which a second bare `Esc` opens the exit confirmation dialog.
const ESCAPE_WINDOW: std::time::Duration = std::time::Duration::from_millis(600);

/// ASCII star prefix: always 1 cell wide (unlike `★`/`✦`, whose width varies by terminal and which may be missing from legacy Windows code pages).
const STAR_MARK: &str = "* ";

/// Extra palette aliases beyond [`rgy_launcher::COMMANDS`] (currently none).
const PALETTE_ALIASES: &[(&str, LauncherAction)] = &[];

const PALETTE_PREFIX: char = '/';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PaletteEntry {
    name: &'static str,
    word: &'static str,
    action: LauncherAction,
}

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

/// Palette entries localised for `lang`, reflecting runner availability via [`describe`].
fn palette_entries_for(lang: Lang, available: bool) -> Vec<PaletteEntry> {
    palette_entries()
        .into_iter()
        .map(|entry| PaletteEntry {
            word: describe(entry.action, lang, available),
            ..entry
        })
        .collect()
}

/// Leading-`/` command palette backed by [`rgy_launcher::COMMANDS`]; mid-line `/` is literal.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CommandPalette {
    selected: usize,
}

impl CommandPalette {
    /// True when the input starts with `/` and the caret is at the end (not editing mid-line).
    fn wanted(input: &str, caret: usize) -> bool {
        input.starts_with(PALETTE_PREFIX) && caret == input.chars().count()
    }

    /// First word after `/`, matching [`rgy_launcher::commands::command_for`].
    fn typed(input: &str) -> &str {
        input
            .strip_prefix(PALETTE_PREFIX)
            .unwrap_or(input)
            .split_whitespace()
            .next()
            .unwrap_or("")
    }

    /// Entries matching the typed prefix in table order; empty word lists all commands.
    fn filtered(input: &str, entries: &[PaletteEntry]) -> Vec<PaletteEntry> {
        let word = CommandPalette::typed(input);
        entries
            .iter()
            .filter(|entry| word.is_empty() || entry.name.starts_with(word) || entry.name == word)
            .copied()
            .collect()
    }
}

/// Confirmation choices for `Ctrl+C` / double-`Esc` so habitual presses never drop a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitAnswer {
    Leave,
    Stay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExitDialog {
    answer: ExitAnswer,
}

impl ExitDialog {
    /// Defaults to [`ExitAnswer::Stay`] so a habitual `Enter` never exits.
    fn new() -> ExitDialog {
        ExitDialog {
            answer: ExitAnswer::Stay,
        }
    }

    fn with(self, answer: ExitAnswer) -> ExitDialog {
        ExitDialog { answer }
    }

    fn taken(&self) -> ExitAnswer {
        self.answer
    }
}

/// Unstarred prefix matching [`STAR_MARK`]'s exact cell width (1 glyph + space) so every row keeps a clickable column-0 target and columns never shift when
const STAR_MARK_OFF: &str = "· ";

/// Column of the star glyph itself; column 1 is the trailing space (not a hit target).
const STAR_CELL: u16 = 0;

/// Sentinel tab index in `App::tab_spans` for the `+` that opens the new-tab dialog (X5).
const NEW_TAB_SPAN: usize = usize::MAX;

/// Restores raw mode and alternate screen on drop (including panics and early errors).
struct TerminalGuard;

impl TerminalGuard {
    fn enter(out: &mut impl Write, bg: Color) -> Result<Self, String> {
        term::enable_raw_mode().map_err(|e| format!("cannot enter raw mode: {e}"))?;
        // Create guard before fallible writes so an early `?` still restores the terminal.
        let guard = TerminalGuard;
        // A signal from outside is the one way out that runs no destructor:
        // on unix the terminal is given back before the process goes.
        term::arm_the_rescue();
        let mut screen = term::Screen::new(&mut *out);
        screen
            .enter_alternate_screen()
            .and_then(|()| screen.enable_bracketed_paste())
            // Request mouse reporting or the terminal scrolls its own buffer under the wheel.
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
        // First, so the rescue cannot give the terminal back under this.
        term::disarm_the_rescue();
        let mut out = rgy_engine::console::stdout();
        let mut screen = term::Screen::new(&mut out);
        // The colour, the paste, the mouse (so the shell does not receive
        // raw escape sequences), the cursor, the alternate screen: one list,
        // the same one a signal writes.
        let _ = screen.give_back();
        let _ = screen.flush();
        let _ = term::disable_raw_mode();
    }
}

/// Session-only cached view restored when switching back to a tab before re-querying.
#[derive(Clone, Default)]
struct TabView {
    results: Vec<String>,
    matched: Vec<Vec<u32>>,
    clouds: Vec<bool>,
    total: usize,
    partial: bool,
    selected: usize,
    top: usize,
    layer: Option<Layer>,
    warnings: Vec<String>,
    backend: Option<ContentBackend>,
    pack_store: bool,
    filtered: bool,
    rows_query: Option<String>,
    query: String,
    caret: usize,
    /// Matched line numbers from content search (`0` when name-only).
    lines: Vec<u32>,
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
    lang: Lang,
    /// The OS/environment fallback language used when `settings.language` is `None` (Auto).
    system_lang: Lang,
    brand: Brand,
    palette: Palette,
    root: String,
    /// Index entry count if known (`None` renders as unknown, never `0`).
    indexed: Option<usize>,
    input: String,
    /// Selection anchor in `char`s (paired with `caret`; either order).
    anchor: Option<usize>,
    caret: usize,
    undo: Vec<FieldSnapshot>,
    redo: Vec<FieldSnapshot>,
    results: Vec<String>,
    matched: Vec<Vec<u32>>,
    clouds: Vec<bool>,
    /// Content-match line numbers parallel to `results` (`0` for name-only hits).
    lines: Vec<u32>,
    contexts: Vec<String>,
    total: usize,
    partial: bool,
    layer: Option<Layer>,
    warnings: Vec<String>,
    /// Content-layer backend (`None` for name-only answers or before any answer).
    backend: Option<ContentBackend>,
    pack_store: bool,
    filtered: bool,
    selected: usize,
    top: usize,
    page: usize,
    /// Screen row where the list started in the last draw (hit-testing avoids duplicating layout).
    list_row: usize,
    list_drawn: bool,
    painted: Vec<String>,
    painted_width: usize,
    /// Per-keystroke search latency: cold `first` kept out of the window, which reports nearest-rank p50/p90 and the sparkline.
    meter: LatencyMeter,
    source: Option<Box<dyn rgy_launcher::Source>>,
    live: Option<Live>,
    notice: Option<Notice>,
    /// Single-thread worker so stalled reads (e.g. SMB timeouts) never block the draw thread.
    previewer: Previewer,
    browser: Browser,
    browse_seq: u64,
    previewing: Option<String>,
    daemon_said: String,
    /// Platform action backend ([`NoRunner`] emits honest notices without desktop integration).
    runner: Box<dyn Runner>,
    settings: Settings,
    tabs: Tabs,
    views: std::collections::HashMap<u64, TabView>,
    closed_tabs: Vec<(usize, rgy_launcher::tabs::Tab)>,
    keep_selected: Option<String>,
    /// Keys held by hand-edited `settings.json` (read-only in the panel).
    held: Overrides,
    action_menu: Option<ActionMenu>,
    menu_path: Option<String>,
    list_width: usize,
    suppress_root_palette: bool,
    settings_panel: Option<usize>,
    confirm_delete: bool,
    confirm_clean_cache: bool,
    confirm_defaults: bool,
    confirm_import: bool,
    help_scroll: Option<usize>,
    theme_picker: Option<ThemePicker>,
    tab_row: Option<usize>,
    tab_spans: Vec<(u16, u16, usize)>,
    last_click: Option<(usize, Instant)>,
    commands: Option<CommandPalette>,
    exit: Option<ExitDialog>,
    escaped: Option<Instant>,
    /// Open new-tab dialog (`Ctrl+N`, only when the tab strip is visible).
    new_tab: Option<NewTab>,
    capturing: Option<Binding>,
    editing: Option<TabEdit>,
    queries: Queries,
    rows_query: Option<String>,
    app: rgy_launcher::App,
    /// Starred paths (matching starred hits sort first; unmatched stars are never injected).
    stars: rgy_launcher::Stars,
    split_preview: bool,
    last_width: usize,
    split_data: Option<(String, rgy_launcher::Preview)>,
    previewing_split: Option<String>,
    preview_path: Option<String>,
    calc_result: Option<CalcResult>,
    calc_sheet: Option<rgy_launcher::CalcSheet>,
    cas_last_sheet_text: String,
    cas_draft_name: Option<String>,
    pending_tabfilter_dup: Option<String>,
    last_new_tab_preview_filters: String,
    marked: Vec<String>,
    meta_cache: std::cell::RefCell<Option<MetaCacheEntry>>,
    previewing_line: u32,
    pending_editor: Option<String>,
    copying_content: Option<String>,
    meta_requested: Option<(String, String)>,
}

type MetaCacheEntry = (String, String, std::time::Instant, Option<String>);

#[derive(PartialEq, Debug)]
enum Action {
    None,
    Moved,
    Edited,
    Quit,
    Run(LauncherAction),
    Choose,
    Unknown,
}

#[derive(PartialEq, Debug)]
enum Outcome {
    None,
    Quit,
    Chosen,
    Repaint,
}

/// Overlay panel message shown over results until dismissed with `Esc`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Notice {
    title: String,
    lines: Vec<String>,
    preview: Option<rgy_launcher::Preview>,
}

/// Interactive per-result action menu when a runner is available.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActionMenu {
    path: String,
    actions: Vec<LauncherAction>,
    selected: usize,
}

/// Inline editor state for a tab's text rows in the settings panel.
#[derive(Debug, Clone)]
struct TabEdit {
    setting: Setting,
    query: rgy_launcher::Query,
    fresh: bool,
}

impl Notice {
    fn nothing(lang: Lang) -> Notice {
        let text = Text::for_lang(lang);
        Notice {
            title: text.notice_nothing.to_string(),
            lines: vec![text.no_result_selected.to_string()],
            preview: None,
        }
    }

    fn folder(path: &str, lang: Lang) -> Notice {
        let text = Text::for_lang(lang);
        Notice {
            title: text.notice_folder_title.to_string(),
            lines: vec![text.notice_folder.to_string(), parent_of(path).to_string()],
            preview: None,
        }
    }

    fn copy(path: &str, lang: Lang) -> Notice {
        let text = Text::for_lang(lang);
        Notice {
            title: text.notice_copy_title.to_string(),
            lines: vec![text.notice_copy.to_string(), path.to_string()],
            preview: None,
        }
    }

    fn preview_pending(path: &str, lang: Lang) -> Notice {
        let preview = preview::pending(path, lang);
        let title = preview.title;
        Notice {
            title: rgy_launcher::text::fill(Text::for_lang(lang).notice_preview_title, &[&title]),
            lines: preview.lines,
            preview: None,
        }
    }

    fn preview_ready(preview: rgy_launcher::Preview, lang: Lang) -> Notice {
        let title = preview.title.clone();
        Notice {
            title: rgy_launcher::text::fill(Text::for_lang(lang).notice_preview_title, &[&title]),
            lines: preview.lines.clone(),
            preview: Some(preview),
        }
    }

    fn outcome(title: &str, line: String) -> Notice {
        Notice {
            title: title.to_string(),
            lines: if line.is_empty() { vec![] } else { vec![line] },
            preview: None,
        }
    }

    /// The model's key map, then the command list the window appends (X3).
    fn menu(lang: Lang, available: bool, bindings: &Bindings, hotkey: &str) -> Notice {
        let text = Text::for_lang(lang);
        // Ctrl+C in the terminal opens the leave box (or copies the marked paths), so the window's `copy path` row is not this face's.
        use rgy_launcher::help::{Help, HelpRow};
        let not_here = [
            HelpRow::Fixed("Ctrl+C", Help::Action(LauncherAction::CopyPath)),
            HelpRow::Fixed("Ctrl+Enter", Help::Action(LauncherAction::Open)),
            HelpRow::Fixed("Shift+Enter", Help::Newline),
        ];
        let mut rows: Vec<(String, String)> = rgy_launcher::help::ROWS
            .iter()
            .filter(|row| !not_here.contains(row))
            .filter_map(|row| rgy_launcher::help::format_row(lang, bindings, hotkey, row))
            .collect();
        rows.push(("Ctrl+C".to_string(), text.notice_quit.to_string()));
        let key_width = rows.iter().map(|(keys, _)| cells(keys)).max().unwrap_or(14) + 2;
        let name_width = rgy_launcher::COMMANDS
            .iter()
            .map(|c| c.name.len() + 1)
            .max()
            .unwrap_or(10)
            + 1;
        let mut lines: Vec<String> = rows
            .into_iter()
            .map(|(keys, word)| format!("{keys:key_width$}{word}"))
            .collect();
        lines.push(String::new());
        for command in rgy_launcher::COMMANDS {
            let name = format!("/{}", command.name);
            let key = shortcut(command.action, available);
            lines.push(format!(
                "{name:<name_width$}{key:<key_width$}{}",
                describe(command.action, lang, available)
            ));
        }
        Notice {
            title: text.notice_keys.to_string(),
            lines,
            preview: None,
        }
    }

    fn unknown(text: &str, lang: Lang) -> Notice {
        Notice {
            title: Text::for_lang(lang).notice_unknown_command.to_string(),
            lines: vec![rgy_launcher::commands::unknown(text, lang)],
            preview: None,
        }
    }

    /// Wrap lines to `width`, sanitising untrusted disk/preview text with `term::safe_text`.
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
            if p.find_active || !p.find_query.is_empty() {
                let badge = if p.find_hits.is_empty() {
                    String::from("0/0")
                } else {
                    format!("{}/{}", p.find_index + 1, p.find_hits.len())
                };
                let bar = format!("find: {}  [{badge}]", term::safe_text(&p.find_query));
                out.push(bar.with(palette.accent).bold().to_string());
            }
            // The details line under the title (X7), before the content.
            for detail in &p.details {
                for piece in wrap(&term::safe_text(detail), width) {
                    out.push(piece.with(palette.dim).to_string());
                }
            }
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

    /// Wrapped body lines without the title.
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

/// Live-preview theme switcher panel opened by `>theme` / `/theme`.
#[derive(Debug, Clone)]
struct ThemePicker {
    original: String,
    selected: usize,
    names: Vec<String>,
}

/// Action label shared with the GUI when a runner exists; honest terminal fallback otherwise.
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
        LauncherAction::CopyChunk => rgy_launcher::text::action_copy_chunk_label(lang),
        LauncherAction::Doctor => rgy_launcher::text::action_doctor_label(lang),
        LauncherAction::Adapters => rgy_launcher::text::action_adapters_label(lang),
        LauncherAction::Status => rgy_launcher::text::action_status_label(lang),
        LauncherAction::Rgy => rgy_launcher::text::action_rgy_label(lang),
        LauncherAction::CalcCopy => rgy_launcher::text::action_calc_copy_label(lang),
        LauncherAction::CasLatex => rgy_launcher::text::action_cas_latex_label(lang),
        LauncherAction::CasTheme => rgy_launcher::text::action_cas_theme_label(lang),
        LauncherAction::CasSyntax => rgy_launcher::text::action_cas_syntax_label(lang),
        LauncherAction::CasSyntaxTokens => rgy_launcher::text::action_cas_tokens_label(lang),
        LauncherAction::Icons => rgy_launcher::text::action_icons_label(lang),
        LauncherAction::CasIconSlots => rgy_launcher::text::action_icon_slots_label(lang),
        LauncherAction::CasSkinExport => rgy_launcher::text::action_cas_skin_export_label(lang),
        LauncherAction::CasSkinImport => rgy_launcher::text::action_cas_skin_import_label(lang),
        LauncherAction::CasSkinRemove => rgy_launcher::text::action_cas_skin_remove_label(lang),
        LauncherAction::CasSave => rgy_launcher::text::action_cas_save_label(lang),
        LauncherAction::CasPlotExport => rgy_launcher::text::action_cas_plot_export_label(lang),
        LauncherAction::CasPlotCopy => rgy_launcher::text::action_cas_plot_copy_label(lang),
        LauncherAction::CasLoad => rgy_launcher::text::action_cas_load_label(lang),
        LauncherAction::ExtractMember => rgy_launcher::text::action_extract_member_label(lang),
        LauncherAction::Preview => text.terminal_preview,
        LauncherAction::SaveTab => text.action_save_tab,
        LauncherAction::ExportTab => rgy_launcher::text::action_export_tab_label(lang),
        LauncherAction::ImportTab => rgy_launcher::text::action_import_tab_label(lang),
        LauncherAction::ExportAllTabs => rgy_launcher::text::action_export_all_tabs_label(lang),
        LauncherAction::TabProfile => rgy_launcher::text::action_tab_profile_label(lang),
        LauncherAction::ProjectTabs => rgy_launcher::text::action_project_tabs_label(lang),
        LauncherAction::CopyTab => rgy_launcher::text::action_copy_tab_label(lang),
        LauncherAction::PasteTab => rgy_launcher::text::action_paste_tab_label(lang),
        LauncherAction::NewTab => text.action_new_tab,
        LauncherAction::EditTab => text.action_edit_tab,
        LauncherAction::DuplicateTab => text.action_dup_tab,
        LauncherAction::ReopenTab => text.action_reopen_tab,
        LauncherAction::PinTab => text.action_pin_tab,
        LauncherAction::CloseOtherTabs => text.action_close_other_tabs,
        LauncherAction::ToggleMode => text.action_toggle_mode,
        LauncherAction::ToggleSplit => text.action_toggle_split,
        LauncherAction::ToggleKeepOpen => rgy_launcher::text::action_keep_open_label(lang),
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

/// Terminal shortcut or `/`-command label for `action`.
fn shortcut(action: LauncherAction, available: bool) -> &'static str {
    if available {
        return match action {
            LauncherAction::Open => "Ctrl+O",
            LauncherAction::OpenFolder => "/folder",
            LauncherAction::OpenTerminal => "Ctrl+Alt+T",
            LauncherAction::OpenEditor => "Ctrl+E / /edit",
            LauncherAction::CopyPath => "/copy",
            LauncherAction::CopyName => "Ctrl+Alt+C",
            LauncherAction::CopyFolder => "Ctrl+Shift+C",
            LauncherAction::CopyContent => "/copy-content",
            LauncherAction::CopyChunk => "/copy-chunk",
            LauncherAction::Doctor => "/doctor",
            LauncherAction::Adapters => "/adapters",
            LauncherAction::Status => "/status",
            LauncherAction::Rgy => "/rgy",
            LauncherAction::CalcCopy => "/cas-copy",
            LauncherAction::CasLatex => "/cas-latex",
            LauncherAction::CasTheme => "/cas-theme",
            LauncherAction::CasSyntax => "/cas-syntax",
            LauncherAction::CasSyntaxTokens => "/cas-tokens",
            LauncherAction::Icons => "/icons",
            LauncherAction::CasIconSlots => "/icon-slots",
            LauncherAction::CasSkinExport => "/cas-skin-export",
            LauncherAction::CasSkinImport => "/cas-skin",
            LauncherAction::CasSkinRemove => "/cas-skin-remove",
            LauncherAction::CasSave => "/cas-save",
            LauncherAction::CasPlotExport => "/cas-plot-export",
            LauncherAction::CasPlotCopy => "/cas-plot-copy",
            LauncherAction::CasLoad => "/cas-load",
            LauncherAction::ExtractMember => "/extract",
            LauncherAction::Preview => "Ctrl+P",
            LauncherAction::SaveTab => "/save-tab",
            LauncherAction::ExportTab => "/export-tab",
            LauncherAction::ImportTab => "/import-tab",
            LauncherAction::ExportAllTabs => "/export-all-tabs",
            LauncherAction::TabProfile => "/tab-profile",
            LauncherAction::ProjectTabs => "/project-tabs",
            LauncherAction::CopyTab => "/copy-tab",
            LauncherAction::PasteTab => "/paste-tab",
            LauncherAction::NewTab => "Ctrl+N",
            LauncherAction::EditTab => "/edit-tab",
            LauncherAction::DuplicateTab => "/dup-tab",
            LauncherAction::ReopenTab => "Ctrl+Shift+T",
            LauncherAction::PinTab => "/pin-tab",
            LauncherAction::CloseOtherTabs => "/close-other-tabs",
            LauncherAction::ToggleMode => "Alt+M",
            LauncherAction::ToggleSplit => "Alt+P",
            LauncherAction::ToggleKeepOpen => "/keep-open",
            LauncherAction::Menu => "Ctrl+K",
            LauncherAction::Settings => "Ctrl+, / Ctrl+S",
            LauncherAction::StartDaemon => "/daemon",
            LauncherAction::Stars => "/stars",
            LauncherAction::Theme => "/theme",
            LauncherAction::Ignore => "/ignore",
            LauncherAction::Vision => "/vision",
            LauncherAction::AdaptBackdrop => "/adapt",
        };
    }
    match action {
        LauncherAction::Open => "Enter",
        LauncherAction::OpenFolder => "/folder",
        LauncherAction::OpenEditor => "/edit",
        LauncherAction::OpenTerminal => "/terminal",
        LauncherAction::CopyPath => "/copy",
        LauncherAction::CopyName => "/copy-name",
        LauncherAction::CopyFolder => "/copy-folder",
        LauncherAction::CopyContent => "/copy-content",
        LauncherAction::CopyChunk => "/copy-chunk",
        LauncherAction::Doctor => "/doctor",
        LauncherAction::Adapters => "/adapters",
        LauncherAction::Status => "/status",
        LauncherAction::Rgy => "/rgy",
        LauncherAction::CalcCopy => "/cas-copy",
        LauncherAction::CasLatex => "/cas-latex",
        LauncherAction::CasTheme => "/cas-theme",
        LauncherAction::CasSyntax => "/cas-syntax",
        LauncherAction::CasSyntaxTokens => "/cas-tokens",
        LauncherAction::Icons => "/icons",
        LauncherAction::CasIconSlots => "/icon-slots",
        LauncherAction::CasSkinExport => "/cas-skin-export",
        LauncherAction::CasSkinImport => "/cas-skin",
        LauncherAction::CasSkinRemove => "/cas-skin-remove",
        LauncherAction::CasSave => "/cas-save",
        LauncherAction::CasPlotExport => "/cas-plot-export",
        LauncherAction::CasPlotCopy => "/cas-plot-copy",
        LauncherAction::CasLoad => "/cas-load",
        LauncherAction::ExtractMember => "/extract",
        LauncherAction::Preview => "Ctrl+P",
        LauncherAction::SaveTab => "/save-tab",
        LauncherAction::ExportTab => "/export-tab",
        LauncherAction::ImportTab => "/import-tab",
        LauncherAction::ExportAllTabs => "/export-all-tabs",
        LauncherAction::TabProfile => "/tab-profile",
        LauncherAction::ProjectTabs => "/project-tabs",
        LauncherAction::CopyTab => "/copy-tab",
        LauncherAction::PasteTab => "/paste-tab",
        LauncherAction::NewTab => "Ctrl+N",
        LauncherAction::EditTab => "/edit-tab",
        LauncherAction::DuplicateTab => "/dup-tab",
        LauncherAction::ReopenTab => "Ctrl+Shift+T",
        LauncherAction::PinTab => "/pin-tab",
        LauncherAction::CloseOtherTabs => "/close-other-tabs",
        LauncherAction::ToggleMode => "Alt+M",
        LauncherAction::ToggleSplit => "Alt+P",
        LauncherAction::ToggleKeepOpen => "/keep-open",
        LauncherAction::Menu => "Ctrl+K",
        LauncherAction::Settings => "Ctrl+, · /settings",
        LauncherAction::StartDaemon => "/daemon",
        LauncherAction::Stars => "/stars",
        LauncherAction::Theme => "/theme",
        LauncherAction::Ignore => "/ignore",
        LauncherAction::Vision => "/vision",
        LauncherAction::AdaptBackdrop => "/adapt",
    }
}

/// Resolve a plain-text CAS draft target for `/cas-save` and `/cas-load` in the TUI.
fn tui_cas_draft_path(raw: &str, for_save: bool) -> std::path::PathBuf {
    let trimmed = raw.trim().trim_matches('"');
    let has_sep = trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains(':');
    let mut path = if has_sep {
        std::path::PathBuf::from(trimmed)
    } else {
        let base = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache"))
            })
            .unwrap_or_else(std::env::temp_dir)
            .join("rgy")
            .join("cas-drafts");
        let mut safe = String::with_capacity(trimmed.len());
        for ch in trimmed.chars() {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.' | ' ') {
                safe.push(ch);
            } else {
                safe.push('_');
            }
        }
        let clean = safe.trim_matches([' ', '.']);
        base.join(if clean.is_empty() { "draft" } else { clean })
    };
    if for_save && path.extension().is_none() {
        path.set_extension("txt");
    } else if !for_save && !path.exists() && path.extension().is_none() {
        let with_txt = path.with_extension("txt");
        if with_txt.exists() {
            path = with_txt;
        }
    }
    path
}

fn tui_tabfilters_root() -> std::path::PathBuf {
    std::env::var_os("RGY_TABFILTERS_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache"))
                })
                .unwrap_or_else(std::env::temp_dir)
                .join("rgy")
                .join("tabfilters")
        })
}

fn tui_profiles_root() -> std::path::PathBuf {
    tui_tabfilters_root().join("profiles")
}

fn tui_known_dirs() -> rgy_launcher::KnownDirs {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_dir = |var: &str, fallback_sub: &str| -> Option<String> {
        if let Ok(v) = std::env::var(var)
            && !v.trim().is_empty()
        {
            return Some(v);
        }
        home.as_ref().map(|h| {
            std::path::PathBuf::from(h)
                .join(fallback_sub)
                .to_string_lossy()
                .into_owned()
        })
    };
    rgy_launcher::KnownDirs {
        documents: env_dir("XDG_DOCUMENTS_DIR", "Documents"),
        downloads: env_dir("XDG_DOWNLOAD_DIR", "Downloads"),
        desktop: env_dir("XDG_DESKTOP_DIR", "Desktop"),
        home,
    }
}

fn tui_make_tab_portable(tab: &rgy_launcher::tabs::Tab) -> rgy_launcher::tabs::Tab {
    let mut out = tab.clone();
    out.filters = rgy_launcher::make_filters_portable(&tab.filters, &tui_known_dirs());
    out
}

fn tui_archive_tab_entry_in(
    root: &std::path::Path,
    tab: &rgy_launcher::tabs::Tab,
    meta: &rgy_launcher::TabMeta,
) -> bool {
    let _ = std::fs::create_dir_all(root);
    let dest = root.join(format!(
        "{}.{}",
        rgy_launcher::slugify_tab_name(&tab.label),
        rgy_launcher::TABFILTER_EXT
    ));
    std::fs::write(
        &dest,
        rgy_launcher::render_tabfilter_with_meta(&tui_make_tab_portable(tab), meta),
    )
    .is_ok()
}

fn tui_archive_tab_entry(tab: &rgy_launcher::tabs::Tab, meta: &rgy_launcher::TabMeta) -> bool {
    tui_archive_tab_entry_in(&tui_tabfilters_root(), tab, meta)
}

fn tui_read_bounded_tab_file(path: &std::path::Path) -> Result<String, String> {
    match std::fs::metadata(path) {
        Ok(meta)
            if meta.is_file() && meta.len() <= rgy_launcher::tabfilter::MAX_FILE_BYTES as u64 =>
        {
            std::fs::read_to_string(path).map_err(|e| e.to_string())
        }
        Ok(meta) if !meta.is_file() => Err(String::from("target path is not a regular file")),
        Ok(_) => Err(format!(
            "file exceeds {} KiB limit",
            rgy_launcher::tabfilter::MAX_FILE_BYTES / 1024
        )),
        Err(e) => Err(e.to_string()),
    }
}

fn tui_prepare_tab_entry(entry: &mut rgy_launcher::ParsedTabEntry, lang: Lang) {
    let expanded = rgy_launcher::expand_portable_filters(&entry.tab.filters, &tui_known_dirs());
    entry.tab.filters = expanded.filters;
    for var in expanded.unresolved_vars {
        entry
            .warnings
            .push(rgy_launcher::text::tabfilter_missing_dir_warning(
                lang, &var,
            ));
    }
    for dir in expanded.dirs {
        if !std::path::Path::new(&dir).exists() {
            entry
                .warnings
                .push(rgy_launcher::text::tabfilter_missing_dir_warning(
                    lang, &dir,
                ));
        }
    }
    if let Some(w) = rgy_launcher::filter_warning_text(&entry.tab.filters, lang)
        && !entry.warnings.iter().any(|x| x == &w)
    {
        entry.warnings.push(w);
    }
}

fn tui_saved_presets_for_newtab() -> Vec<rgy_launcher::SavedPreset> {
    let root = tui_tabfilters_root();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || !rgy_launcher::has_tabfilter_ext(&path.to_string_lossy()) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() > rgy_launcher::tabfilter::MAX_FILE_BYTES as u64 {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Tab");
        if let Ok(parsed) = rgy_launcher::parse_tabfilter_with_fallback_label(&text, stem) {
            let mut e = rgy_launcher::ParsedTabEntry {
                tab: parsed.tab,
                meta: parsed.meta,
                warnings: parsed.warnings,
            };
            tui_prepare_tab_entry(&mut e, Lang::English);
            out.push(rgy_launcher::SavedPreset {
                tab: e.tab,
                description: e.meta.description,
            });
        }
    }
    out.sort_by_key(|p| p.tab.label.to_lowercase());
    out
}

/// Resolve a `.tabfilter` or `.tabpack` preset path for TUI commands.
fn tui_tabfilter_path_with_ext(
    raw: &str,
    for_export: bool,
    default_ext: &str,
) -> std::path::PathBuf {
    let trimmed = raw.trim().trim_matches('"');
    let has_sep = trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains(':');
    let mut path = if has_sep {
        std::path::PathBuf::from(trimmed)
    } else {
        let base = tui_tabfilters_root();
        let candidate = std::path::PathBuf::from(trimmed);
        if candidate.extension().is_some() {
            base.join(candidate)
        } else {
            base.join(format!(
                "{}.{}",
                rgy_launcher::slugify_tab_name(trimmed),
                default_ext
            ))
        }
    };
    if for_export && path.extension().is_none() {
        path.set_extension(default_ext);
    } else if !for_export && !path.exists() && path.extension().is_none() {
        for ext in [
            default_ext,
            rgy_launcher::TABFILTER_EXT,
            rgy_launcher::TABPACK_EXT,
        ] {
            let with_ext = path.with_extension(ext);
            if with_ext.exists() {
                path = with_ext;
                break;
            }
        }
    }
    path
}

fn tui_tabfilter_path(raw: &str, for_export: bool) -> std::path::PathBuf {
    tui_tabfilter_path_with_ext(raw, for_export, rgy_launcher::TABFILTER_EXT)
}

fn trimmed_prefix_strip<'a>(raw: &'a str, cmd: &str) -> Option<&'a str> {
    let rest = raw.trim().strip_prefix(cmd)?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest)
    } else {
        None
    }
}

/// Resolve a `.cas-theme` skin container target for `/cas-skin-export` and `/cas-skin` in the TUI.
fn tui_cas_skin_path(raw: &str, for_export: bool) -> std::path::PathBuf {
    let trimmed = raw.trim().trim_matches('"');
    let has_sep = trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains(':');
    let mut path = if has_sep {
        std::path::PathBuf::from(trimmed)
    } else {
        let base = std::env::var_os("RGY_CAS_SKINS_DIR")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                #[cfg(windows)]
                {
                    std::env::var_os("APPDATA")
                        .map(|d| std::path::PathBuf::from(d).join("rgy").join("cas-skins"))
                }
                #[cfg(not(windows))]
                {
                    std::env::var_os("XDG_CONFIG_HOME")
                        .map(|d| std::path::PathBuf::from(d).join("rgy").join("cas-skins"))
                        .or_else(|| {
                            std::env::var_os("HOME").map(|h| {
                                std::path::PathBuf::from(h)
                                    .join(".config")
                                    .join("rgy")
                                    .join("cas-skins")
                            })
                        })
                }
            })
            .unwrap_or_else(|| std::env::temp_dir().join("rgy").join("cas-skins"));
        if std::path::Path::new(trimmed).extension().is_some() {
            base.join(trimmed)
        } else {
            base.join(format!(
                "{}.{}",
                rgy_launcher::slugify_skin_name(trimmed),
                rgy_launcher::CAS_SKIN_EXT
            ))
        }
    };
    if for_export && path.extension().is_none() {
        path.set_extension(rgy_launcher::CAS_SKIN_EXT);
    } else if !for_export && !path.exists() && path.extension().is_none() {
        let with_ext = path.with_extension(rgy_launcher::CAS_SKIN_EXT);
        if with_ext.exists() {
            path = with_ext;
        }
    }
    path
}

/// Notice shown when the in-process `Alternatives` index cannot evaluate engine tab filters.
fn tab_filters_not_applied(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "os filtros da aba precisam do daemon: este índice não os aplica",
        _ => "the tab's filters need the daemon: this index cannot apply them",
    }
}

/// Single-threaded worker so stalled reads (e.g. SMB timeouts) never block the draw thread.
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
    jobs: std::sync::mpsc::Sender<PreviewJob>,
    done: std::sync::mpsc::Receiver<PreviewDone>,
}

impl Previewer {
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
                    let mut preview =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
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
                    // The details line the window prints under the title (X7).
                    preview.details = preview::details_of(&path, lang);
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

    fn take(&self) -> Option<PreviewDone> {
        self.done.try_recv().ok()
    }
}

/// One directory listing, computed off the drawing thread (T10).
struct BrowseDone {
    seq: u64,
    dirs: Vec<String>,
}

struct BrowseJob {
    seq: u64,
    dir: String,
    needle: String,
    limit: usize,
}

/// Reads a folder on a thread of its own so a dead share cannot freeze the frame.
struct Browser {
    jobs: std::sync::mpsc::Sender<BrowseJob>,
    done: std::sync::mpsc::Receiver<BrowseDone>,
}

impl Browser {
    fn new() -> Self {
        let (jobs, incoming) = std::sync::mpsc::channel::<BrowseJob>();
        let (done, answers) = std::sync::mpsc::channel::<BrowseDone>();
        std::thread::spawn(move || {
            while let Ok(mut job) = incoming.recv() {
                // The user has already moved past an older prefix: keep the newest only.
                while let Ok(newer) = incoming.try_recv() {
                    job = newer;
                }
                if done.send(list_directory(&job)).is_err() {
                    return;
                }
            }
        });
        Browser {
            jobs,
            done: answers,
        }
    }

    fn ask(&self, job: BrowseJob) {
        let _ = self.jobs.send(job);
    }

    fn take(&self) -> Option<BrowseDone> {
        self.done.try_recv().ok()
    }
}

/// The listing of one folder: directories first, then files, both by folded name.
fn list_directory(job: &BrowseJob) -> BrowseDone {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    if let Ok(read_dir) = std::fs::read_dir(&job.dir) {
        let needle = job.needle.as_str();
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !needle.is_empty() && !name.to_ascii_lowercase().starts_with(needle) {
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
    }
    dirs.sort_by_key(|a| a.to_ascii_lowercase());
    files.sort_by_key(|a| a.to_ascii_lowercase());
    dirs.extend(files);
    dirs.truncate(job.limit);
    BrowseDone { seq: job.seq, dirs }
}

impl App {
    fn new(live: Live, root: String, indexed: usize) -> Self {
        let settings = Settings::default();
        let tabs = settings.tabs.clone();
        let mut app = App {
            lang: Lang::English,
            system_lang: Lang::English,
            brand: Brand::Index,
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
            browser: Browser::new(),
            browse_seq: 0,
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
            confirm_clean_cache: false,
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
            calc_sheet: None,
            cas_last_sheet_text: String::new(),
            cas_draft_name: None,
            pending_tabfilter_dup: None,
            last_new_tab_preview_filters: String::new(),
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

    fn with_source(source: Box<dyn rgy_launcher::Source>, root: String) -> Self {
        // Re-queried after each search in case the daemon starts after launch.
        let indexed = source.indexed();
        let settings = Settings::default();
        let tabs = settings.tabs.clone();
        let mut app = App {
            lang: Lang::English,
            system_lang: Lang::English,
            brand: Brand::Launcher,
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
            browser: Browser::new(),
            browse_seq: 0,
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
            confirm_clean_cache: false,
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
            calc_sheet: None,
            cas_last_sheet_text: String::new(),
            cas_draft_name: None,
            pending_tabfilter_dup: None,
            last_new_tab_preview_filters: String::new(),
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

    /// True when the field is non-empty or the active tab has filter presets.
    fn asks_a_question(&self) -> bool {
        !self.input.trim().is_empty() || !self.tabs.filters().is_empty()
    }

    /// Composed query split once by the model; tab presets stay raw engine syntax and must not be re-split by the source.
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

    /// Tab strip is shown only when there are at least two tabs.
    fn strip_visible(&self) -> bool {
        self.tabs.len() >= 2
    }

    fn persist_active_tab(&mut self) {
        self.settings.tabs.select(self.tabs.active());
        if self.runner.available() {
            let _ = self.runner.save_settings(&self.settings);
        }
    }

    fn next_tab(&mut self) {
        self.marked.clear();
        self.stash_view();
        self.tabs.next();
        self.restore_view();
        self.persist_active_tab();
    }

    fn prev_tab(&mut self) {
        self.marked.clear();
        self.stash_view();
        self.tabs.prev();
        self.restore_view();
        self.persist_active_tab();
    }

    fn select_tab(&mut self, index: usize) {
        self.marked.clear();
        self.stash_view();
        self.tabs.select(index);
        self.restore_view();
        self.persist_active_tab();
    }

    /// Saves the active tab's view keyed by stable ID (indices shift on insert/close).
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

    fn prune_views(&mut self) {
        let ids: Vec<u64> = (0..self.tabs.len())
            .filter_map(|at| self.tabs.id_at(at))
            .collect();
        self.views.retain(|id, _| ids.contains(id));
    }

    /// Refreshes session tabs from `self.settings`, preserving the active tab by ID when present.
    fn take_tabs(&mut self) {
        let active = self.tabs.active();
        self.stash_view();
        self.tabs = self.settings.tabs.clone();
        self.tabs.select(active);
        self.prune_views();
        self.restore_view();
    }

    /// Opens the new-tab dialog only when the tab strip is visible (matches GUI `+`).
    fn open_new_tab(&mut self) {
        self.last_new_tab_preview_filters.clear();
        self.new_tab = Some(
            NewTab::new()
                .with_roots(crate::configured_searchd_roots())
                .with_saved_presets(tui_saved_presets_for_newtab()),
        );
    }

    fn tui_import_tab_entries(
        &mut self,
        title: &'static str,
        confirm_key: &str,
        entries: &mut Vec<rgy_launcher::ParsedTabEntry>,
    ) -> bool {
        if entries.is_empty() {
            return false;
        }
        let mut extra_warnings: Vec<String> = Vec::new();
        if self
            .held
            .keys()
            .any(|k| k.starts_with("tab.") || k == "tabs")
        {
            extra_warnings.push(
                rgy_launcher::text::tabfilter_settings_json_override_warning(self.lang).to_string(),
            );
        }

        if entries.len() == 1 {
            let entry = entries.remove(0);
            for w in &entry.warnings {
                if !extra_warnings.contains(w) {
                    extra_warnings.push(w.clone());
                }
            }
            let mut incoming = entry.tab;
            if let Some(dup) = rgy_launcher::find_duplicate(&self.settings.tabs, &incoming) {
                let confirmed = self
                    .pending_tabfilter_dup
                    .as_deref()
                    .is_some_and(|k| k == confirm_key);
                if !confirmed {
                    self.pending_tabfilter_dup = Some(confirm_key.to_string());
                    let alert = rgy_launcher::text::tabfilter_duplicate_alert(
                        self.lang,
                        &incoming.label,
                        &dup,
                    );
                    let diff = rgy_launcher::describe_conflict_diff(
                        &self.settings.tabs.all()[dup.index],
                        &incoming,
                        self.lang,
                    );
                    let suffix = if self.lang == Lang::Portuguese {
                        " · pressione Enter novamente para adicionar duplicada"
                    } else {
                        " · press Enter again to add as duplicate"
                    };
                    let warn_tail = if extra_warnings.is_empty() {
                        String::new()
                    } else {
                        format!(" · ⚠ {}", extra_warnings.join("; "))
                    };
                    self.notice = Some(Notice::outcome(
                        title,
                        format!("{alert} [{diff}]{warn_tail}{suffix}"),
                    ));
                    return false;
                }
                self.pending_tabfilter_dup = None;
                incoming.label =
                    rgy_launcher::unique_duplicate_label(&self.settings.tabs, &incoming.label);
                incoming.pinned = false;
            } else {
                self.pending_tabfilter_dup = None;
            }

            if self.settings.tabs.len() >= Tabs::MAX {
                self.notice = Some(Notice::outcome(
                    title,
                    rgy_launcher::text::tabfilter_limit_alert(
                        self.lang,
                        &incoming.label,
                        Tabs::MAX,
                    ),
                ));
                return false;
            }
            let _ = tui_archive_tab_entry(&incoming, &entry.meta);
            let label = incoming.label.clone();
            if let Some(at) = self.settings.tabs.insert_after_active(incoming) {
                self.take_tabs();
                self.tabs.select(at);
                self.restore_view();
                if self.is_command() {
                    self.input.clear();
                    self.caret = 0;
                    self.anchor = None;
                }
                self.search();
                let mut said = rgy_launcher::text::tabfilter_imported_notice(self.lang, &label);
                if !extra_warnings.is_empty() {
                    said.push_str(&format!(" · ⚠ {}", extra_warnings.join("; ")));
                }
                if self.runner.available() {
                    self.save_settings(&said);
                } else {
                    self.notice = Some(Notice::outcome(title, said));
                }
            }
            return false;
        }

        self.pending_tabfilter_dup = None;
        let mut added = 0usize;
        let mut archived = 0usize;
        let mut capped = 0usize;
        let mut last_at = None;
        for entry in entries.drain(..) {
            for w in &entry.warnings {
                if extra_warnings.len() < 3 && !extra_warnings.contains(w) {
                    extra_warnings.push(w.clone());
                }
            }
            if tui_archive_tab_entry(&entry.tab, &entry.meta) {
                archived += 1;
            }
            if rgy_launcher::find_duplicate(&self.settings.tabs, &entry.tab).is_some() {
                continue;
            }
            if self.settings.tabs.len() >= Tabs::MAX {
                capped += 1;
                continue;
            }
            if let Some(at) = self.settings.tabs.insert_after_active(entry.tab) {
                added += 1;
                last_at = Some(at);
            } else {
                capped += 1;
            }
        }
        if added > 0 {
            self.take_tabs();
            if let Some(at) = last_at {
                self.tabs.select(at);
            }
            self.restore_view();
            if self.is_command() {
                self.input.clear();
                self.caret = 0;
                self.anchor = None;
            }
            self.search();
        }
        let mut summary =
            rgy_launcher::text::tabpack_batch_done_notice(self.lang, added, 0, archived, capped);
        if !extra_warnings.is_empty() {
            summary.push_str(&format!(" · ⚠ {}", extra_warnings.join("; ")));
        }
        if self.runner.available() && added > 0 {
            self.save_settings(&summary);
        } else {
            self.notice = Some(Notice::outcome(title, summary));
        }
        false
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

    /// Re-scan using [`Searcher`] (shared with `searchctl`).
    fn search(&mut self) {
        // A listing that lands after the field moved on answers an older question (T10).
        self.browse_seq = self.browse_seq.wrapping_add(1);
        // Consumed once so the next answer restores the tab's selection if still present.
        let keep = self.keep_selected.take();
        // Skip querying the source for command lines.
        if self.is_command() {
            self.calc_result = None;
            self.calc_sheet = None;
            self.filtered = false;
            return;
        }

        if self.settings.calc_enabled && {
            let tab_langs = self.tabs.active_lang_order();
            let decimal =
                rgy_launcher::DecimalSep::resolve(self.settings.calc_decimal, tab_langs, self.lang);
            if let Some(sheet) = rgy_launcher::evaluate_calc_sheet_with_context(
                "",
                &self.input,
                0,
                decimal,
                tab_langs,
                self.lang,
            ) {
                self.calc_result = (!sheet.last_value.is_empty()).then(|| CalcResult {
                    display: self.input.clone(),
                    copy_value: sheet.last_value.clone(),
                    detail: sheet.summary.clone(),
                });
                self.calc_sheet = Some(sheet);
                self.cas_last_sheet_text = self.input.clone();
                true
            } else {
                false
            }
        } {
            let exclusive = self.input.trim_start().starts_with('=') || self.input.contains('\n');
            if exclusive {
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
        } else {
            self.calc_result = None;
            self.calc_sheet = None;
        }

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
        // Track the query these rows answer (command lines keep the previous rows).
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

        let limit = self.request_limit();
        let question = self.composed();
        if let Some(source) = self.source.as_mut() {
            // Send stars before searching so sources inspecting starred files see them.
            source.set_stars(self.stars.paths());
            // Sort matched starred hits first without injecting unmatched files.
            let answer = self.stars.reorder(source.search_composed(&question, limit));
            self.partial = answer.partial;
            self.results = answer.paths;
            self.matched = answer.spans;
            self.clouds = answer.clouds;
            self.lines = answer.lines;
            self.contexts = answer.contexts;
            // Defer count/metadata until the final phase so partial results show no transient total.
            if !self.partial {
                self.total = self.results.len();
            }
            self.layer = source.layer();
            self.warnings = source.warnings();
            self.backend = source.backend();
            self.pack_store = source.pack_store();
            self.indexed = source.indexed();
            self.select_kept(keep.as_deref());
            self.sync_split_preview();
            self.request_selected_meta();
            self.meter.record(started.elapsed().as_micros());
            return;
        }

        // Browse index directly on empty query instead of scoring through Alternatives.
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
            self.layer = Some(Layer::Names);
            let mut out = Vec::new();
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
        // Merge via Searcher: keying on Hit::idx drops overlay hits (all share u32::MAX), and linear dedup is O(n^2) at MAX_RESULTS.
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
        // Multi-branch alternatives do not record which branch matched, so omit spans.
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
        self.layer = Some(Layer::Names);
        self.warnings.clear();
        // Warn rather than silently ignoring tab filter presets unsupported by Alternatives.
        if !self.tabs.filters().is_empty() {
            self.warnings
                .push(tab_filters_not_applied(self.lang).to_string());
        }
        self.select_kept(keep.as_deref());
        self.sync_split_preview();

        self.meter.record(started.elapsed().as_micros());
    }

    fn select_kept(&mut self, keep: Option<&str>) {
        self.selected = keep
            .and_then(|path| self.results.iter().position(|row| row == path))
            .unwrap_or(0);
        self.top = 0;
    }

    /// Shares [`Settings::rows_with`] and [`rgy_launcher::App::advanced`] with the GUI.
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
                | Setting::TabSort(_)
                | Setting::TabKeepOpen(_) => {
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

    /// Index summary row shared with the GUI via [`Settings::index_line`].
    fn index_line(&self) -> String {
        let line = crate::runner::index_line(self.runner.index_blob().as_deref(), self.lang);
        let text = Text::for_lang(self.lang);
        if line == text.index_none {
            return line;
        }
        let origin = if self.runner.index_is_service() {
            rgy_launcher::text::index_origin_service(self.lang)
        } else {
            rgy_launcher::text::index_origin_local(self.lang)
        };
        format!("{origin} · {line}")
    }

    fn delete_index(&mut self) {
        let text = Text::for_lang(self.lang);
        let line = match self.runner.delete_index() {
            Ok(deleted) => deleted.sentence(text),
            Err(reason) => fill(text.index_delete_failed, &[&reason]),
        };
        self.notice = Some(Notice::outcome(text.settings_index_delete, line));
    }

    /// Saves current panel settings before exporting so the bundle matches what is shown.
    fn export_bundle(&mut self) {
        let text = Text::for_lang(self.lang);
        let stars = self.stars.len();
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

    /// Replaces settings and stars only after the runner parses the entire bundle.
    fn import_bundle(&mut self) {
        let text = Text::for_lang(self.lang);
        match self.runner.import_bundle() {
            Ok(bundle) => {
                self.settings = bundle.settings.clone();
                self.held = self.runner.overrides();
                self.stars = bundle.stars.clone();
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

    /// Syncs visible rows into `self.app` so star toggles match what is on screen.
    fn sync_model(&mut self) {
        let rows: Vec<rgy_launcher::Row> = self
            .results
            .iter()
            .enumerate()
            .map(|(index, path)| {
                // Score is unused by starring; pass 0 rather than inventing one.
                let mut row = rgy_launcher::Row::new(path.clone(), 0);
                row.span = self.matched.get(index).cloned().unwrap_or_default();
                row.is_cloud = self.clouds.get(index).copied().unwrap_or(false);
                row.with_starred(self.stars.contains(path))
            })
            .collect();
        self.app.set_results(rows);
        self.app.select_row(self.selected);
    }

    /// Toggle star on the selected row via [`rgy_launcher::App::toggle_star`] and persist.
    fn toggle_star(&mut self) {
        self.sync_model();
        let Some((path, starred)) = self.app.toggle_star(&mut self.stars) else {
            self.notice = Some(Notice::nothing(self.lang));
            return;
        };
        self.say_star(path, starred);
    }

    /// Toggle star on `index` without moving selection (shared model path with keyboard).
    fn star_row(&mut self, index: usize) {
        self.sync_model();
        let Some((path, starred)) = self.app.star_row(index, &mut self.stars) else {
            self.notice = Some(Notice::nothing(self.lang));
            return;
        };
        self.say_star(path, starred);
    }

    fn say_star(&mut self, path: String, starred: bool) {
        let text = Text::for_lang(self.lang);
        let mut line = if starred {
            text.notice_starred
        } else {
            text.notice_unstarred
        }
        .replace("{path}", &path);
        // Keep the in-session star on write failure, while reporting the error.
        if let Err(reason) = self.runner.save_stars(&self.stars) {
            line.push_str(&format!(
                " — {}",
                text.history_not_saved.replace("{reason}", &reason)
            ));
        }
        self.notice = Some(Notice::outcome(text.settings_key_star, line));
    }

    /// Rows per wheel notch: `wheel.delta` (plain), `scroll_fast` (Ctrl), or `self.page` (Ctrl+Alt).
    fn wheel_lines(&self, modifiers: term::KeyModifiers) -> usize {
        if modifiers.contains(term::KeyModifiers::CONTROL) {
            if modifiers.contains(term::KeyModifiers::ALT) {
                self.page
            } else {
                self.settings.scroll_fast as usize
            }
        } else {
            self.settings.wheel_delta.max(1) as usize
        }
    }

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

    /// Active mutable preview (overlay notice preview or split-pane preview) for in-preview find.
    fn active_preview_mut(&mut self) -> Option<&mut rgy_launcher::Preview> {
        if let Some(p) = self.notice.as_mut().and_then(|n| n.preview.as_mut()) {
            return Some(p);
        }
        if self.split_preview {
            return self.split_data.as_mut().map(|(_, p)| p);
        }
        None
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
        // Wheel scrolls the open modal panel instead of the hidden result list.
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

    /// Returns the result index if `(column, row)` hits the column-0 star glyph itself.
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

    /// Answer the mouse: wheel, star toggle, tab click, row select/double-click, and right-click context menu.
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
                    if tab_index == NEW_TAB_SPAN {
                        self.open_new_tab();
                        return None;
                    }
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
                    && let Some(&(_, _, tab_index)) =
                        self.tab_spans.iter().find(|&&(start, end, index)| {
                            index != NEW_TAB_SPAN && event.column >= start && event.column < end
                        })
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

    /// Stop the daemon; a refusal is what the machine said, whole.
    ///
    /// Nothing is appended to it. The words for a tool that said nothing are
    /// the stop's own (`rgxy`'s `escalate::refused`), and the Windows service
    /// command is named only where an elevation was refused — never as the
    /// answer of a host that has no administrator and no `sc`.
    fn stop_daemon(&mut self) {
        let text = Text::for_lang(self.lang);
        let line = match self.runner.stop_daemon() {
            Ok(said) => said,
            Err(reason) => reason,
        };
        self.notice = Some(Notice::outcome(text.settings_stop_daemon, line));
    }

    /// Request `PAGE_WINDOW` screens (1 row before the first draw sets `self.page`).
    fn request_limit(&self) -> usize {
        if self.settings.max_results != rgy_launcher::DEFAULT_RESULTS_LIMIT {
            return (self.settings.max_results as usize).clamp(
                rgy_launcher::MIN_RESULTS_LIMIT as usize,
                rgy_launcher::MAX_RESULTS_LIMIT as usize,
            );
        }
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

    /// Selected char range in ascending order.
    fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let (start, end) = if anchor <= self.caret {
            (anchor, self.caret)
        } else {
            (self.caret, anchor)
        };
        (start < end).then_some((start, end))
    }

    fn selected(&self) -> Option<String> {
        let (start, end) = self.selection()?;
        let from = self.byte_of(start);
        let to = self.byte_of(end);
        Some(self.input[from..to].to_string())
    }

    fn start_selection(&mut self) {
        if self.anchor.is_none() {
            self.anchor = Some(self.caret);
        }
    }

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

    fn extend_left(&mut self) {
        self.start_selection();
        self.caret = self.caret.saturating_sub(1);
    }

    fn extend_right(&mut self) {
        self.start_selection();
        self.caret = (self.caret + 1).min(self.input_len());
    }

    fn extend_home(&mut self) {
        self.start_selection();
        self.caret = 0;
    }

    fn extend_end(&mut self) {
        self.start_selection();
        self.caret = self.input_len();
    }

    fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.input_len();
    }

    fn insert_newline(&mut self) {
        self.snapshot_field();
        self.cut_selection();
        let at = self.byte_of(self.caret);
        let indent = if self.settings.calc_enabled
            && (self.calc_sheet.is_some() || self.input.trim_start().starts_with('='))
        {
            rgy_launcher::calc_next_line_indent(&self.input, at)
        } else {
            ""
        };
        self.input.insert(at, '\n');
        self.caret += 1;
        if !indent.is_empty() {
            let next_at = self.byte_of(self.caret);
            self.input.insert_str(next_at, indent);
            self.caret += indent.chars().count();
        }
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
        self.cut_selection();
        let _ = self.insert_raw(c);
    }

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

    /// Returns `false` at start of field so no-op deletes skip re-querying.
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

    /// Delete the word before the caret, keeping its leading separator (matches `word_left`).
    fn delete_word(&mut self) -> bool {
        let caret_byte = self.byte_of(self.caret);
        let head = &self.input[..caret_byte];
        let trimmed = head.trim_end();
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

    /// Delete the word after the caret (mirror of `delete_word`; matches `word_right`).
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
            // Only separators remain after the caret; delete them directly.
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

    /// Move caret to the start of the previous word (matches [`App::delete_word`]).
    fn word_left(&mut self) {
        self.caret = self.word_left_caret();
    }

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

    /// Tab-complete a command word or filter word using the launcher's shared rule.
    fn complete_word(&mut self) -> bool {
        let caret_byte = self.byte_of(self.caret);
        // Only complete at the end of a word.
        let rest_of_line = &self.input[caret_byte..];
        if rest_of_line
            .chars()
            .next()
            .is_some_and(|c| !matches!(c, ' ' | '\\' | '/'))
        {
            return false;
        }
        let text = self.input.clone();
        let rest = match rgy_launcher::commands::strip_prefix(&text) {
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

    /// True when the input is a command line (skipped by the searcher).
    fn is_command(&self) -> bool {
        if self.suppress_root_palette && self.input.trim() == "/" {
            return false;
        }
        rgy_launcher::commands::is_command(&self.input)
    }

    fn command(&self) -> Option<LauncherAction> {
        rgy_launcher::commands::command_for(&self.input).map(|c| c.action)
    }

    fn recall_older(&mut self) -> bool {
        self.recall(true)
    }

    fn recall_newer(&mut self) -> bool {
        self.recall(false)
    }

    /// Loads a recalled query with caret at end; returns false if text is unchanged.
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

    /// Records `rows_query` (not a command line) only when a result is actually used.
    fn remember_query(&mut self) {
        let Some(question) = self.rows_query.clone() else {
            return;
        };
        if !self.queries.record(&question) {
            return;
        }
        let queries = self.queries.clone();
        // Persists on the runner's thread because the store lock may block for seconds.
        let _ = self.runner.save_queries(&queries);
    }

    /// Run `action` on the selected result. Returns `true` only when exiting (without a runner, `Open` prints the path and quits; with one, it stays).
    fn run_action(&mut self, action: LauncherAction) -> bool {
        if action == LauncherAction::Settings {
            if self.runner.available() {
                self.settings = self.runner.settings();
                self.held = self.runner.overrides();
                self.take_tabs();
                self.app.set_settings_category(SettingsCategory::All);
                self.app.set_settings_filtering(false);
                self.settings_panel = Some(0);
                self.notice = None;
                self.action_menu = None;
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
        // Without a runner or selected row, Menu shows the static key legend instead of "nothing".
        if action == LauncherAction::Menu {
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
                self.capturing = None;
                return false;
            }
            let hotkey = self.settings.overlay.hotkey.spell();
            self.notice = Some(Notice::menu(
                self.lang,
                self.runner.available(),
                &self.settings.bindings,
                &hotkey,
            ));
            return false;
        }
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
                self.app.set_settings_category(SettingsCategory::Vision);
                self.app.set_settings_filtering(false);
                self.app.clear_settings_filter();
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
        if action == LauncherAction::Adapters {
            let p = crate::preview::adapters_report(self.lang);
            self.notice = Some(Notice::preview_ready(p, self.lang));
            return false;
        }
        if action == LauncherAction::CalcCopy {
            let title = rgy_launcher::text::action_calc_copy_label(self.lang);
            if let Some(sheet) = &self.calc_sheet {
                let pairs = sheet.formatted_pairs();
                let msg = if self.runner.available() {
                    match self.runner.copy_path(&pairs) {
                        Ok(s) => s.to_string(),
                        Err(e) => e,
                    }
                } else {
                    pairs
                };
                self.notice = Some(Notice::outcome(title, msg));
            } else {
                self.notice = Some(Notice::nothing(self.lang));
            }
            return false;
        }
        if action == LauncherAction::Doctor {
            self.notice = Some(Notice::outcome(
                rgy_launcher::text::action_doctor_label(self.lang),
                format!(
                    "adapter policy: {} · run `rgxy --doctor` for full store table",
                    rgy_adapters::policy_name()
                ),
            ));
            return false;
        }
        if action == LauncherAction::Status {
            self.notice = Some(self.status_notice());
            return false;
        }
        if action == LauncherAction::Rgy {
            self.run_rgy_action();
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
        if action == LauncherAction::CasSave {
            self.cancel_theme_picker();
            self.action_menu = None;
            self.settings_panel = None;
            self.help_scroll = None;
            self.capturing = None;
            self.editing = None;
            let title = rgy_launcher::text::action_cas_save_label(self.lang);
            let raw = self.input.trim().to_string();
            let arg = raw
                .strip_prefix(">cas-save")
                .or_else(|| raw.strip_prefix("/cas-save"))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let body = if !raw.starts_with('/') && !raw.starts_with('>') && !raw.is_empty() {
                self.input.clone()
            } else {
                self.cas_last_sheet_text.clone()
            };
            if body.trim().is_empty() {
                self.notice = Some(Notice::outcome(
                    title,
                    rgy_launcher::text::cas_empty_draft_notice(self.lang).to_string(),
                ));
            } else {
                let target = tui_cas_draft_path(arg.unwrap_or("draft.txt"), true);
                if let Some(parent) = target.parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = std::fs::create_dir_all(parent);
                }
                let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
                match std::fs::write(&target, normalized.as_bytes()) {
                    Ok(()) => {
                        let name = target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("draft.txt")
                            .to_string();
                        self.cas_draft_name = Some(name.clone());
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::cas_saved_notice(self.lang, &name),
                        ));
                    }
                    Err(e) => {
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::cas_io_error_notice(self.lang, &e.to_string()),
                        ));
                    }
                }
            }
            if !self.cas_last_sheet_text.is_empty() {
                self.input = self.cas_last_sheet_text.clone();
                self.caret = self.input_len();
                self.anchor = None;
                self.search();
            }
            return false;
        }
        if action == LauncherAction::ToggleKeepOpen {
            let title = rgy_launcher::text::action_keep_open_label(self.lang);
            if self.held.holds("overlay.keep_open") {
                self.notice = Some(Notice::outcome(
                    title,
                    "overlay.keep_open is held by settings.json".to_string(),
                ));
                return false;
            }
            let next = !self.settings.keep_open;
            self.settings.keep_open = next;
            let msg = if next {
                rgy_launcher::text::keep_open_enabled_notice(self.lang)
            } else {
                rgy_launcher::text::keep_open_disabled_notice(self.lang)
            };
            if self.runner.available() {
                self.save_settings(msg);
            } else {
                self.notice = Some(Notice::outcome(title, msg.to_string()));
            }
            return false;
        }
        if action == LauncherAction::CasLoad {
            self.cancel_theme_picker();
            self.action_menu = None;
            self.settings_panel = None;
            self.help_scroll = None;
            self.capturing = None;
            self.editing = None;
            let title = rgy_launcher::text::action_cas_load_label(self.lang);
            let raw = self.input.trim().to_string();
            let arg = raw
                .strip_prefix(">cas-load")
                .or_else(|| raw.strip_prefix("/cas-load"))
                .or_else(|| raw.strip_prefix(">cas-open"))
                .or_else(|| raw.strip_prefix("/cas-open"))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let target = tui_cas_draft_path(arg.unwrap_or("draft.txt"), false);
            let read_res = std::fs::metadata(&target)
                .map_err(|e| e.to_string())
                .and_then(|meta| {
                    if !meta.is_file() || meta.len() > 256 * 1024 {
                        return Err("file is missing or exceeds 256 KiB limit".to_string());
                    }
                    std::fs::read(&target).map_err(|e| e.to_string())
                });
            match read_res {
                Ok(bytes) if !bytes.contains(&0) => match String::from_utf8(bytes) {
                    Ok(txt) => {
                        let clean = txt
                            .strip_prefix('\u{feff}')
                            .unwrap_or(&txt)
                            .replace("\r\n", "\n")
                            .replace('\r', "\n")
                            .trim_end_matches('\n')
                            .to_string();
                        let name = target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("draft.txt")
                            .to_string();
                        self.cas_draft_name = Some(name.clone());
                        self.input = clean;
                        self.caret = self.input_len();
                        self.anchor = None;
                        self.search();
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::cas_loaded_notice(self.lang, &name),
                        ));
                    }
                    Err(_) => {
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::cas_io_error_notice(
                                self.lang,
                                "file is not valid UTF-8 text",
                            ),
                        ));
                    }
                },
                Ok(_) => {
                    self.notice = Some(Notice::outcome(
                        title,
                        rgy_launcher::text::cas_io_error_notice(
                            self.lang,
                            "binary or oversized file",
                        ),
                    ));
                }
                Err(e) => {
                    self.notice = Some(Notice::outcome(
                        title,
                        rgy_launcher::text::cas_io_error_notice(self.lang, &e.to_string()),
                    ));
                }
            }
            return false;
        }
        if action == LauncherAction::CasTheme {
            self.cancel_theme_picker();
            self.action_menu = None;
            self.settings_panel = None;
            self.help_scroll = None;
            self.capturing = None;
            self.editing = None;
            let text = Text::for_lang(self.lang);
            let title = rgy_launcher::text::action_cas_theme_label(self.lang);
            let arg = self
                .input
                .trim()
                .strip_prefix(">cas-theme")
                .or_else(|| self.input.trim().strip_prefix("/cas-theme"))
                .or_else(|| self.input.trim().strip_prefix(">calc-theme"))
                .or_else(|| self.input.trim().strip_prefix("/calc-theme"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let mut all_names = vec![Theme::INHERIT.to_string()];
            all_names.extend(self.all_theme_names());
            if let Some(arg) = arg {
                if Theme::is_inherit(&arg) || all_names.iter().any(|n| n == &arg) {
                    if self.held.holds("cas.theme") || self.held.holds("calc.theme") {
                        self.notice = Some(Notice::outcome(
                            title,
                            text.settings_held.replace("{key}", "cas.theme"),
                        ));
                    } else {
                        let canonical = if Theme::is_inherit(&arg) {
                            Theme::INHERIT.to_string()
                        } else {
                            arg
                        };
                        self.settings.cas_palette.template = canonical.clone();
                        self.painted.clear();
                        let display = if Theme::is_inherit(&canonical) {
                            rgy_launcher::text::cas_theme_inherit(self.lang)
                        } else {
                            canonical.as_str()
                        };
                        let applied = rgy_launcher::text::cas_theme_applied(self.lang, display);
                        if self.runner.available() {
                            self.save_settings(&applied);
                        } else {
                            self.notice = Some(Notice::outcome(title, applied));
                        }
                    }
                } else {
                    self.notice = Some(Notice::outcome(
                        title,
                        text.theme_unknown.replace("{name}", &arg),
                    ));
                }
            } else {
                let current = if Theme::is_inherit(&self.settings.cas_palette.template) {
                    rgy_launcher::text::cas_theme_inherit(self.lang).to_string()
                } else {
                    self.settings.cas_palette.template.clone()
                };
                self.notice = Some(Notice::outcome(
                    title,
                    format!(
                        "{current} · /cas-theme <name> (inherit, opal, notebook, dracula, ...)"
                    ),
                ));
            }
            self.input.clear();
            self.caret = 0;
            self.anchor = None;
            return false;
        }
        if action == LauncherAction::CasSyntax {
            self.cancel_theme_picker();
            self.action_menu = None;
            self.settings_panel = None;
            self.help_scroll = None;
            self.capturing = None;
            self.editing = None;
            let text = Text::for_lang(self.lang);
            let title = rgy_launcher::text::action_cas_syntax_label(self.lang);
            let trimmed = self.input.trim();
            let arg = trimmed
                .strip_prefix(">cas-syntax")
                .or_else(|| trimmed.strip_prefix("/cas-syntax"))
                .or_else(|| trimmed.strip_prefix(">cas-palette"))
                .or_else(|| trimmed.strip_prefix("/cas-palette"))
                .or_else(|| trimmed.strip_prefix(">calc-syntax"))
                .or_else(|| trimmed.strip_prefix("/calc-syntax"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(arg) = arg {
                if let Some(syntax) = CasSyntax::named(&arg) {
                    if self.held.holds("cas.syntax") || self.held.holds("calc.syntax") {
                        self.notice = Some(Notice::outcome(
                            title,
                            text.settings_held.replace("{key}", "cas.syntax"),
                        ));
                    } else {
                        self.settings.cas_syntax = syntax;
                        self.painted.clear();
                        let applied =
                            rgy_launcher::text::cas_syntax_applied(self.lang, syntax.name());
                        if self.runner.available() {
                            self.save_settings(&applied);
                        } else {
                            self.notice = Some(Notice::outcome(title, applied));
                        }
                    }
                } else {
                    self.notice = Some(Notice::outcome(
                        title,
                        text.theme_unknown.replace("{name}", &arg),
                    ));
                }
            } else {
                let current = self.settings.cas_syntax.name();
                let choices = CasSyntax::ALL
                    .iter()
                    .map(|p| p.name())
                    .collect::<Vec<_>>()
                    .join(", ");
                self.notice = Some(Notice::outcome(
                    title,
                    format!("{current} · /cas-syntax <name> ({choices})"),
                ));
            }
            self.input.clear();
            self.caret = 0;
            self.anchor = None;
            return false;
        }
        if action == LauncherAction::Icons {
            self.cancel_theme_picker();
            self.action_menu = None;
            self.settings_panel = None;
            self.help_scroll = None;
            self.capturing = None;
            self.editing = None;
            let text = Text::for_lang(self.lang);
            let title = rgy_launcher::text::action_icons_label(self.lang);
            let trimmed = self.input.trim();
            let arg = trimmed
                .strip_prefix(">icons")
                .or_else(|| trimmed.strip_prefix("/icons"))
                .or_else(|| trimmed.strip_prefix(">icon-style"))
                .or_else(|| trimmed.strip_prefix("/icon-style"))
                .or_else(|| trimmed.strip_prefix(">cas-icons"))
                .or_else(|| trimmed.strip_prefix("/cas-icons"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(arg) = arg {
                if self.held.holds("icons.style")
                    || self.held.holds("icon.style")
                    || self.held.holds("cas.icons")
                {
                    self.notice = Some(Notice::outcome(
                        title,
                        text.settings_held.replace("{key}", "icons.style"),
                    ));
                } else if arg.contains('/') || arg.contains('\\') || arg.contains("..") {
                    self.notice = Some(Notice::outcome(
                        title,
                        text.theme_unknown.replace("{name}", &arg),
                    ));
                } else {
                    let canonical = rgy_launcher::IconStyle::named(&arg)
                        .map(|s| s.name().to_string())
                        .unwrap_or(arg);
                    self.settings.icons.style = canonical.clone();
                    self.painted.clear();
                    let applied = rgy_launcher::text::icon_style_applied(self.lang, &canonical);
                    if self.runner.available() {
                        self.save_settings(&applied);
                    } else {
                        self.notice = Some(Notice::outcome(title, applied));
                    }
                }
            } else {
                let current = &self.settings.icons.style;
                let choices = rgy_launcher::IconStyle::ALL
                    .iter()
                    .map(|s| s.name())
                    .collect::<Vec<_>>()
                    .join(", ");
                self.notice = Some(Notice::outcome(
                    title,
                    format!("{current} · /icons <style|pack> ({choices})"),
                ));
            }
            self.input.clear();
            self.caret = 0;
            self.anchor = None;
            return false;
        }
        if action == LauncherAction::CasSkinExport {
            self.cancel_theme_picker();
            self.action_menu = None;
            self.settings_panel = None;
            self.help_scroll = None;
            self.capturing = None;
            self.editing = None;
            let title = rgy_launcher::text::action_cas_skin_export_label(self.lang);
            let trimmed = self.input.trim();
            let arg = trimmed
                .strip_prefix(">cas-skin-export")
                .or_else(|| trimmed.strip_prefix("/cas-skin-export"))
                .or_else(|| trimmed.strip_prefix(">cas-export"))
                .or_else(|| trimmed.strip_prefix("/cas-export"))
                .or_else(|| trimmed.strip_prefix(">export-cas-theme"))
                .or_else(|| trimmed.strip_prefix("/export-cas-theme"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("my-cas-skin");
            let cas_theme = self.resolve_cas_theme();
            let mut assets = std::collections::BTreeMap::new();
            let mut icon_slots = self.settings.icons.overrides.clone();
            let mut icon_extensions = std::collections::BTreeMap::new();
            if let Some(idir) = std::env::var_os("RGY_ICONS_DIR")
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    #[cfg(windows)]
                    return std::env::var_os("APPDATA")
                        .map(|d| std::path::PathBuf::from(d).join("rgy").join("icons"));
                    #[cfg(not(windows))]
                    std::env::var_os("XDG_CONFIG_HOME")
                        .map(|d| std::path::PathBuf::from(d).join("rgy").join("icons"))
                })
                .or_else(|| {
                    std::env::var_os("XDG_CONFIG_HOME")
                        .map(|d| std::path::PathBuf::from(d).join("rgy").join("icons"))
                })
                .or_else(|| {
                    std::env::var_os("HOME").map(|h| {
                        std::path::PathBuf::from(h)
                            .join(".config")
                            .join("rgy")
                            .join("icons")
                    })
                })
                && idir.is_dir()
            {
                for &slot in rgy_launcher::IconSlot::ALL {
                    for ext in ["png", "ico"] {
                        let p = idir.join(format!("{}.{ext}", slot.name()));
                        if std::fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() <= 512 * 1024)
                            && let Ok(bytes) = std::fs::read(&p)
                            && rgy_launcher::decode_icon_image(&bytes, 48).is_some()
                        {
                            let key = format!("assets/{}.{ext}", slot.name());
                            icon_slots.insert(slot, key.clone());
                            assets.insert(key, bytes);
                            break;
                        }
                    }
                }
                if let Ok(rd) = std::fs::read_dir(&idir) {
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if !p.is_file() {
                            continue;
                        }
                        if let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                            && let Some(target_ext) = stem
                                .strip_prefix("ext-")
                                .or_else(|| stem.strip_prefix("ext_"))
                                .map(str::to_ascii_lowercase)
                            && let Some(ext) = p.extension().and_then(|e| e.to_str())
                            && (ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("ico"))
                            && std::fs::metadata(&p)
                                .is_ok_and(|m| m.is_file() && m.len() <= 512 * 1024)
                            && let Ok(bytes) = std::fs::read(&p)
                            && rgy_launcher::decode_icon_image(&bytes, 48).is_some()
                        {
                            let key =
                                format!("assets/ext-{target_ext}.{}", ext.to_ascii_lowercase());
                            icon_extensions.insert(target_ext, key.clone());
                            assets.insert(key, bytes);
                        }
                    }
                }
            }
            let asset_count = assets.len();
            let bundle = rgy_launcher::CasSkinBundle {
                manifest: rgy_launcher::CasSkinManifest {
                    name: arg.to_string(),
                    author: String::new(),
                    description: String::new(),
                    theme_template: self.settings.cas_palette.template.clone(),
                    theme_colors: Some(cas_theme),
                    syntax: self.settings.cas_syntax,
                    syntax_overrides: self.settings.cas_syntax_overrides,
                    icon_style: self.settings.icons.style.clone(),
                    icon_color: self.settings.icons.color,
                    icon_slots,
                    icon_extensions,
                    ..rgy_launcher::CasSkinManifest::default()
                },
                assets,
            };
            let target = tui_cas_skin_path(arg, true);
            if let Some(parent) = target.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            match rgy_launcher::encode_cas_theme_zip_compressed(&bundle, true)
                .and_then(|bytes| std::fs::write(&target, bytes).map_err(|e| e.to_string()))
            {
                Ok(()) => {
                    let name = target
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("skin.cas-theme");
                    self.notice = Some(Notice::outcome(
                        title,
                        rgy_launcher::text::cas_skin_exported_notice(self.lang, name, asset_count),
                    ));
                }
                Err(e) => {
                    self.notice = Some(Notice::outcome(
                        title,
                        rgy_launcher::text::cas_skin_error_notice(self.lang, &e),
                    ));
                }
            }
            self.input.clear();
            self.caret = 0;
            self.anchor = None;
            return false;
        }
        if action == LauncherAction::CasSkinImport {
            self.cancel_theme_picker();
            self.action_menu = None;
            self.settings_panel = None;
            self.help_scroll = None;
            self.capturing = None;
            self.editing = None;
            let title = rgy_launcher::text::action_cas_skin_import_label(self.lang);
            let trimmed = self.input.trim();
            let arg = trimmed
                .strip_prefix(">cas-skin-import")
                .or_else(|| trimmed.strip_prefix("/cas-skin-import"))
                .or_else(|| trimmed.strip_prefix(">cas-import"))
                .or_else(|| trimmed.strip_prefix("/cas-import"))
                .or_else(|| trimmed.strip_prefix(">import-cas-theme"))
                .or_else(|| trimmed.strip_prefix("/import-cas-theme"))
                .or_else(|| trimmed.strip_prefix(">cas-skin"))
                .or_else(|| trimmed.strip_prefix("/cas-skin"))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(arg) = arg {
                let builtin = rgy_launcher::builtin_skins().into_iter().find(|b| {
                    rgy_launcher::slugify_skin_name(&b.manifest.name)
                        == rgy_launcher::slugify_skin_name(arg)
                });
                let decoded = match builtin {
                    Some(b) => Ok(b),
                    None => {
                        let target = tui_cas_skin_path(arg, false);
                        std::fs::metadata(&target)
                            .map_err(|e| e.to_string())
                            .and_then(|meta| {
                                if !meta.is_file()
                                    || meta.len()
                                        > rgy_launcher::cas_skin::MAX_CONTAINER_BYTES as u64
                                {
                                    return Err(
                                        "skin file is missing or exceeds 6 MiB limit".to_string()
                                    );
                                }
                                std::fs::read(&target).map_err(|e| e.to_string())
                            })
                            .and_then(|bytes| rgy_launcher::decode_cas_theme_zip(&bytes))
                    }
                };
                match decoded {
                    Ok(bundle) => {
                        let style = bundle.manifest.icon_style.trim();
                        if style.is_empty()
                            || style == "."
                            || style.contains('/')
                            || style.contains('\\')
                            || style.contains("..")
                        {
                            self.notice = Some(Notice::outcome(
                                title,
                                format!("invalid icon_style in skin: '{style}'"),
                            ));
                            return false;
                        }
                        if !self.held.holds("cas.theme") {
                            self.settings.cas_palette.template =
                                bundle.manifest.theme_template.clone();
                            self.settings.cas_palette.overrides.clear();
                            if let Some(c) = bundle.manifest.theme_colors
                                && Theme::named(&bundle.manifest.theme_template)
                                    .is_none_or(|t| t != c)
                            {
                                self.settings.cas_palette.overrides = vec![
                                    ("background", c.background),
                                    ("text", c.text),
                                    ("dim", c.dim),
                                    ("accent", c.accent),
                                    ("matched", c.matched),
                                    ("good", c.good),
                                    ("selected", c.selected),
                                    ("border", c.border),
                                ];
                            }
                        }
                        if !self.held.holds("cas.syntax") {
                            self.settings.cas_syntax = bundle.manifest.syntax;
                            self.settings.cas_syntax_overrides = bundle.manifest.syntax_overrides;
                        }
                        if !self.held.holds("icons.style") {
                            self.settings.icons.style = style.to_string();
                        }
                        if !self.held.holds("icons.color") {
                            self.settings.icons.color = bundle.manifest.icon_color;
                        }
                        self.painted.clear();
                        let msg = if bundle.assets.is_empty() {
                            rgy_launcher::text::cas_skin_imported_notice(
                                self.lang,
                                &bundle.manifest.name,
                                0,
                            )
                        } else {
                            format!(
                                "{} (icon assets apply in rgxy desktop)",
                                rgy_launcher::text::cas_skin_imported_notice(
                                    self.lang,
                                    &bundle.manifest.name,
                                    0,
                                )
                            )
                        };
                        if self.runner.available() {
                            self.save_settings(&msg);
                        } else {
                            self.notice = Some(Notice::outcome(title, msg));
                        }
                    }
                    Err(e) => {
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::cas_skin_error_notice(self.lang, &e),
                        ));
                    }
                }
            } else {
                self.notice = Some(Notice::outcome(
                    title,
                    String::from(
                        "/cas-skin <opal-classic|notebook-ink|tokyo-neon|path.cas-theme> · /cas-skin-export <name>",
                    ),
                ));
            }
            self.input.clear();
            self.caret = 0;
            self.anchor = None;
            return false;
        }
        if action == LauncherAction::CasLatex {
            let title = rgy_launcher::text::action_cas_latex_label(self.lang);
            let source = if !self.cas_last_sheet_text.is_empty() {
                self.cas_last_sheet_text.as_str()
            } else {
                self.input.as_str()
            };
            let msg = if let Some(sheet) = rgy_launcher::evaluate_calc_sheet(source) {
                let tex = rgy_launcher::sheet_to_latex(&sheet);
                match self.runner.copy_path(&tex) {
                    Ok(_) => rgy_launcher::text::cas_latex_copied_notice(self.lang).to_string(),
                    Err(e) => e,
                }
            } else {
                rgy_launcher::text::cas_empty_draft_notice(self.lang).to_string()
            };
            self.notice = Some(Notice::outcome(title, msg));
            return false;
        }
        if action == LauncherAction::CasSkinRemove {
            let title = rgy_launcher::text::action_cas_skin_remove_label(self.lang);
            let trimmed = self.input.trim();
            let arg = trimmed
                .strip_prefix(">cas-skin-remove")
                .or_else(|| trimmed.strip_prefix("/cas-skin-remove"))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(arg) = arg {
                let p = tui_cas_skin_path(arg, false);
                match std::fs::remove_file(&p) {
                    Ok(()) => {
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::cas_skin_removed_notice(self.lang, arg),
                        ));
                    }
                    Err(e) => {
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::cas_skin_error_notice(self.lang, &e.to_string()),
                        ));
                    }
                }
            } else {
                self.notice = Some(Notice::outcome(
                    title,
                    String::from("/cas-skin-remove <name>"),
                ));
            }
            self.input.clear();
            self.caret = 0;
            self.anchor = None;
            return false;
        }
        if action == LauncherAction::CasSyntaxTokens {
            let title = rgy_launcher::text::action_cas_tokens_label(self.lang);
            let trimmed = self.input.trim();
            let rest = trimmed
                .strip_prefix(">cas-tokens")
                .or_else(|| trimmed.strip_prefix("/cas-tokens"))
                .or_else(|| trimmed.strip_prefix(">cas-syntax-tokens"))
                .or_else(|| trimmed.strip_prefix("/cas-syntax-tokens"))
                .map(str::trim)
                .unwrap_or("");
            let mut parts = rest.split_whitespace();
            if let (Some(role), Some(val)) = (parts.next(), parts.next()) {
                let color =
                    if val.eq_ignore_ascii_case("auto") || val.eq_ignore_ascii_case("default") {
                        Some(None)
                    } else {
                        Rgb::parse(val).map(Some)
                    };
                if let Some(c) = color
                    && self.settings.cas_syntax_overrides.set_role(role, c)
                {
                    let msg = format!("cas.syntax.{role} = {val}");
                    if self.runner.available() {
                        self.save_settings(&msg);
                    } else {
                        self.notice = Some(Notice::outcome(title, msg));
                    }
                } else {
                    self.notice = Some(Notice::outcome(
                        title,
                        String::from(
                            "/cas-tokens <number|command|operator|variable|unit|comment> <#hex|auto>",
                        ),
                    ));
                }
            } else {
                self.notice = Some(Notice::outcome(
                    title,
                    String::from(
                        "/cas-tokens <number|command|operator|variable|unit|comment> <#hex|auto>",
                    ),
                ));
            }
            self.input.clear();
            self.caret = 0;
            self.anchor = None;
            return false;
        }
        if action == LauncherAction::CasIconSlots {
            let title = rgy_launcher::text::action_icon_slots_label(self.lang);
            let trimmed = self.input.trim();
            let rest = trimmed
                .strip_prefix(">icon-slots")
                .or_else(|| trimmed.strip_prefix("/icon-slots"))
                .or_else(|| trimmed.strip_prefix(">cas-icon-slots"))
                .or_else(|| trimmed.strip_prefix("/cas-icon-slots"))
                .map(str::trim)
                .unwrap_or("");
            if let Some((slot_str, val)) = rest.split_once(char::is_whitespace)
                && let Some(slot) = rgy_launcher::IconSlot::named(slot_str)
            {
                let v = val.trim();
                if v.eq_ignore_ascii_case("default") || v.is_empty() {
                    self.settings.icons.overrides.remove(&slot);
                } else {
                    self.settings.icons.overrides.insert(slot, v.to_string());
                }
                let msg = format!("{} = {v}", slot.setting_key());
                if self.runner.available() {
                    self.save_settings(&msg);
                } else {
                    self.notice = Some(Notice::outcome(title, msg));
                }
            } else {
                self.notice = Some(Notice::outcome(
                    title,
                    String::from(
                        "/icon-slots <folder|document|image|video|audio|application|file|cas-load|cas-save> <glyph|path|default>",
                    ),
                ));
            }
            self.input.clear();
            self.caret = 0;
            self.anchor = None;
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
            let is_cmd = rgy_launcher::commands::is_command(&raw);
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
        if action == LauncherAction::ExportTab {
            let title = rgy_launcher::text::action_export_tab_label(self.lang);
            let raw = self.input.trim().to_string();
            let arg = trimmed_prefix_strip(&raw, ">export-tab")
                .or_else(|| trimmed_prefix_strip(&raw, "/export-tab"))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let active_idx = self.tabs.active();
            let tab = self
                .settings
                .tabs
                .get(active_idx)
                .cloned()
                .unwrap_or_else(|| self.tabs.current().clone());
            let default_name = rgy_launcher::slugify_tab_name(&tab.label);
            let target = tui_tabfilter_path(arg.unwrap_or(&default_name), true);
            if let Some(parent) = target.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            let rendered = rgy_launcher::render_tabfilter(&tui_make_tab_portable(&tab));
            match std::fs::write(&target, rendered.as_bytes()) {
                Ok(()) => {
                    if self.is_command() {
                        self.input.clear();
                        self.caret = 0;
                        self.anchor = None;
                    }
                    self.notice = Some(Notice::outcome(
                        title,
                        rgy_launcher::text::tabfilter_exported_notice(
                            self.lang,
                            &target.display().to_string(),
                        ),
                    ));
                }
                Err(e) => {
                    self.notice = Some(Notice::outcome(
                        title,
                        rgy_launcher::text::tabfilter_error_notice(self.lang, &e.to_string()),
                    ));
                }
            }
            return false;
        }
        if action == LauncherAction::ImportTab {
            let title = rgy_launcher::text::action_import_tab_label(self.lang);
            let raw = self.input.trim().to_string();
            let arg = trimmed_prefix_strip(&raw, ">import-tab")
                .or_else(|| trimmed_prefix_strip(&raw, "/import-tab"))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(arg) = arg else {
                let mut hint = if self.lang == Lang::Portuguese {
                    String::from("Informe arquivo/rgxy:// ou use: /import-tab <nome>")
                } else {
                    String::from("Provide path/rgxy:// or preset name: /import-tab <name>")
                };
                let saved = tui_saved_presets_for_newtab();
                if !saved.is_empty() {
                    let names: Vec<&str> =
                        saved.iter().take(6).map(|p| p.tab.label.as_str()).collect();
                    hint.push_str(&format!(" ({})", names.join(", ")));
                }
                self.notice = Some(Notice::outcome(title, hint));
                return false;
            };
            let mut entries = if rgy_launcher::is_rgxy_uri(arg) {
                match rgy_launcher::decode_uri(arg) {
                    Ok(mut e) => {
                        tui_prepare_tab_entry(&mut e, self.lang);
                        vec![e]
                    }
                    Err(reason) => {
                        self.pending_tabfilter_dup = None;
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::tabfilter_error_notice(self.lang, &reason),
                        ));
                        return false;
                    }
                }
            } else {
                let target = tui_tabfilter_path(arg, false);
                let raw_text = tui_read_bounded_tab_file(&target);
                let stem = target.file_stem().and_then(|s| s.to_str()).unwrap_or("Tab");
                match raw_text
                    .and_then(|t| rgy_launcher::parse_tabfilter_pack_with_fallback_label(&t, stem))
                {
                    Ok(mut p) => {
                        for e in &mut p.tabs {
                            tui_prepare_tab_entry(e, self.lang);
                        }
                        p.tabs
                    }
                    Err(reason) => {
                        self.pending_tabfilter_dup = None;
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::tabfilter_error_notice(self.lang, &reason),
                        ));
                        return false;
                    }
                }
            };
            return self.tui_import_tab_entries(title, arg, &mut entries);
        }
        if action == LauncherAction::ExportAllTabs {
            let title = rgy_launcher::text::action_export_all_tabs_label(self.lang);
            let raw = self.input.trim().to_string();
            let arg = trimmed_prefix_strip(&raw, ">export-all-tabs")
                .or_else(|| trimmed_prefix_strip(&raw, "/export-all-tabs"))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let target = tui_tabfilter_path_with_ext(
                arg.unwrap_or("all-tabs"),
                true,
                rgy_launcher::TABPACK_EXT,
            );
            if let Some(parent) = target.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            let portable: Vec<rgy_launcher::tabs::Tab> = self
                .settings
                .tabs
                .all()
                .iter()
                .map(tui_make_tab_portable)
                .collect();
            let rendered = rgy_launcher::render_tabs_tabpack(&portable, None);
            match std::fs::write(&target, rendered.as_bytes()) {
                Ok(()) => {
                    if self.is_command() {
                        self.input.clear();
                        self.caret = 0;
                        self.anchor = None;
                    }
                    self.notice = Some(Notice::outcome(
                        title,
                        rgy_launcher::text::tabpack_exported_notice(
                            self.lang,
                            portable.len(),
                            &target.display().to_string(),
                        ),
                    ));
                }
                Err(e) => {
                    self.notice = Some(Notice::outcome(
                        title,
                        rgy_launcher::text::tabfilter_error_notice(self.lang, &e.to_string()),
                    ));
                }
            }
            return false;
        }
        if action == LauncherAction::TabProfile {
            let title = rgy_launcher::text::action_tab_profile_label(self.lang);
            let raw = self.input.trim().to_string();
            let arg = trimmed_prefix_strip(&raw, ">tab-profiles")
                .or_else(|| trimmed_prefix_strip(&raw, "/tab-profiles"))
                .or_else(|| trimmed_prefix_strip(&raw, ">tab-profile"))
                .or_else(|| trimmed_prefix_strip(&raw, "/tab-profile"))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let dir = tui_profiles_root();
            if let Some(save_name) = arg
                .and_then(|s| s.strip_prefix("save "))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = std::fs::create_dir_all(&dir);
                let dest = dir.join(format!(
                    "{}.{}",
                    rgy_launcher::slugify_tab_name(save_name),
                    rgy_launcher::TABPACK_EXT
                ));
                let portable: Vec<rgy_launcher::tabs::Tab> = self
                    .settings
                    .tabs
                    .all()
                    .iter()
                    .map(tui_make_tab_portable)
                    .collect();
                let rendered = rgy_launcher::render_tabs_tabpack(&portable, Some(save_name));
                match std::fs::write(&dest, rendered.as_bytes()) {
                    Ok(()) => {
                        if self.is_command() {
                            self.input.clear();
                            self.caret = 0;
                            self.anchor = None;
                        }
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::tabprofile_saved_notice(
                                self.lang,
                                save_name,
                                portable.len(),
                            ),
                        ));
                    }
                    Err(e) => {
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::tabfilter_error_notice(self.lang, &e.to_string()),
                        ));
                    }
                }
                return false;
            }
            if let Some(profile_arg) = arg {
                let candidate = dir.join(format!(
                    "{}.{}",
                    rgy_launcher::slugify_tab_name(profile_arg),
                    rgy_launcher::TABPACK_EXT
                ));
                let path = if candidate.is_file() {
                    candidate
                } else {
                    std::path::PathBuf::from(profile_arg)
                };
                match tui_read_bounded_tab_file(&path).and_then(|t| {
                    rgy_launcher::parse_tabfilter_pack_with_fallback_label(&t, profile_arg)
                }) {
                    Ok(pack) => {
                        let new_tabs: Vec<rgy_launcher::tabs::Tab> = pack
                            .tabs
                            .into_iter()
                            .take(Tabs::MAX)
                            .map(|mut e| {
                                tui_prepare_tab_entry(&mut e, self.lang);
                                e.tab
                            })
                            .collect();
                        if !new_tabs.is_empty() {
                            let count = new_tabs.len();
                            self.settings.tabs = Tabs::of(new_tabs);
                            self.take_tabs();
                            self.tabs.select(0);
                            self.restore_view();
                            if self.is_command() {
                                self.input.clear();
                                self.caret = 0;
                                self.anchor = None;
                            }
                            self.search();
                            let mut said = rgy_launcher::text::tabprofile_loaded_notice(
                                self.lang,
                                profile_arg,
                                count,
                            );
                            if self
                                .held
                                .keys()
                                .any(|k| k.starts_with("tab.") || k == "tabs")
                            {
                                said.push_str(&format!(
                                    " · ⚠ {}",
                                    rgy_launcher::text::tabfilter_settings_json_override_warning(
                                        self.lang
                                    )
                                ));
                            }
                            if self.runner.available() {
                                self.save_settings(&said);
                            } else {
                                self.notice = Some(Notice::outcome(title, said));
                            }
                        }
                    }
                    Err(reason) => {
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::tabfilter_error_notice(self.lang, &reason),
                        ));
                    }
                }
                return false;
            }
            let mut list = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file()
                        && rgy_launcher::has_tabfilter_or_pack_ext(&p.to_string_lossy())
                        && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                    {
                        list.push(stem.to_string());
                    }
                }
            }
            list.sort();
            let msg = if list.is_empty() {
                String::from("/tab-profile save <name>")
            } else {
                format!(
                    "{} · /tab-profile <name> | /tab-profile save <name>",
                    list.join(", ")
                )
            };
            self.notice = Some(Notice::outcome(title, msg));
            return false;
        }
        if action == LauncherAction::ProjectTabs {
            let title = rgy_launcher::text::action_project_tabs_label(self.lang);
            let raw = self.input.trim().to_string();
            let arg = trimmed_prefix_strip(&raw, ">project-tabs")
                .or_else(|| trimmed_prefix_strip(&raw, "/project-tabs"))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if arg.is_some_and(|a| a.eq_ignore_ascii_case("save")) {
                let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
                let active_idx = self.tabs.active();
                let tab = self
                    .settings
                    .tabs
                    .get(active_idx)
                    .cloned()
                    .unwrap_or_else(|| self.tabs.current().clone());
                let dest = cwd.join(".rgy").join("tabs").join(format!(
                    "{}.{}",
                    rgy_launcher::slugify_tab_name(&tab.label),
                    rgy_launcher::TABFILTER_EXT
                ));
                if let Some(parent) = dest.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let rendered = rgy_launcher::render_tabfilter(&tui_make_tab_portable(&tab));
                match std::fs::write(&dest, rendered.as_bytes()) {
                    Ok(()) => {
                        if self.is_command() {
                            self.input.clear();
                            self.caret = 0;
                            self.anchor = None;
                        }
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::tabfilter_exported_notice(
                                self.lang,
                                &dest.display().to_string(),
                            ),
                        ));
                    }
                    Err(e) => {
                        self.notice = Some(Notice::outcome(
                            title,
                            rgy_launcher::text::tabfilter_error_notice(self.lang, &e.to_string()),
                        ));
                    }
                }
                return false;
            }
            let mut seeds = Vec::new();
            if let Ok(cwd) = std::env::current_dir() {
                seeds.push(cwd);
            }
            for root in crate::configured_searchd_roots() {
                seeds.push(std::path::PathBuf::from(root));
            }
            let mut visited = std::collections::BTreeSet::new();
            let mut entries = Vec::new();
            for seed in seeds {
                for ancestor in seed.ancestors().take(8) {
                    let tabs_dir = ancestor.join(".rgy").join("tabs");
                    if !tabs_dir.is_dir() {
                        continue;
                    }
                    let key = std::fs::canonicalize(&tabs_dir).unwrap_or(tabs_dir.clone());
                    if !visited.insert(key) {
                        continue;
                    }
                    if let Ok(rd) = std::fs::read_dir(&tabs_dir) {
                        for item in rd.flatten() {
                            let p = item.path();
                            if p.is_file()
                                && rgy_launcher::has_tabfilter_or_pack_ext(&p.to_string_lossy())
                                && let Ok(text) = tui_read_bounded_tab_file(&p)
                            {
                                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("Tab");
                                if let Ok(mut pack) =
                                    rgy_launcher::parse_tabfilter_pack_with_fallback_label(
                                        &text, stem,
                                    )
                                {
                                    for e in &mut pack.tabs {
                                        tui_prepare_tab_entry(e, self.lang);
                                    }
                                    entries.extend(pack.tabs);
                                }
                            }
                        }
                    }
                }
            }
            if entries.is_empty() {
                self.notice = Some(Notice::outcome(
                    title,
                    rgy_launcher::text::project_tabs_empty_notice(self.lang).to_string(),
                ));
                return false;
            }
            return self.tui_import_tab_entries(title, "project-tabs", &mut entries);
        }
        if action == LauncherAction::CopyTab {
            let title = rgy_launcher::text::action_copy_tab_label(self.lang);
            let raw = self.input.trim().to_ascii_lowercase();
            let as_tsv = raw.ends_with(" tsv") || raw.ends_with("--tsv");
            let active_idx = self.tabs.active();
            let tab = self
                .settings
                .tabs
                .get(active_idx)
                .cloned()
                .unwrap_or_else(|| self.tabs.current().clone());
            let portable = tui_make_tab_portable(&tab);
            let (payload, kind) = if as_tsv {
                (rgy_launcher::render_tabfilter(&portable), ".tabfilter")
            } else {
                (
                    rgy_launcher::encode_uri(&portable, &rgy_launcher::TabMeta::default()),
                    "rgxy://",
                )
            };
            match self.runner.copy_path(&payload) {
                Ok(_) => {
                    if self.is_command() {
                        self.input.clear();
                        self.caret = 0;
                        self.anchor = None;
                    }
                    self.notice = Some(Notice::outcome(
                        title,
                        rgy_launcher::text::tabfilter_copied_notice(self.lang, kind),
                    ));
                }
                Err(reason) => {
                    self.notice = Some(Notice::outcome(title, reason));
                }
            }
            return false;
        }
        if action == LauncherAction::PasteTab {
            let title = rgy_launcher::text::action_paste_tab_label(self.lang);
            let Some(clip) = self.runner.paste_text() else {
                self.notice = Some(Notice::outcome(
                    title,
                    Text::for_lang(self.lang).clipboard_is_empty.to_string(),
                ));
                return false;
            };
            let mut entries = match rgy_launcher::parse_clipboard_payload(&clip) {
                Ok(rgy_launcher::ClipboardTabPayload::Uri(mut e)) => {
                    tui_prepare_tab_entry(&mut e, self.lang);
                    vec![e]
                }
                Ok(rgy_launcher::ClipboardTabPayload::Pack(mut pack)) => {
                    for e in &mut pack.tabs {
                        tui_prepare_tab_entry(e, self.lang);
                    }
                    pack.tabs
                }
                Err(reason) => {
                    self.notice = Some(Notice::outcome(
                        title,
                        rgy_launcher::text::tabfilter_error_notice(self.lang, &reason),
                    ));
                    return false;
                }
            };
            return self.tui_import_tab_entries(title, &clip, &mut entries);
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
            if rgy_launcher::commands::is_command(trimmed) {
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
            // Refuse split preview below 100 columns instead of toggling an invisible flag.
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
            self.notice = Some(Notice::nothing(self.lang));
            return false;
        };

        // No-runner fallback notices; `Open` exits and prints the path.
        if !self.runner.available() {
            return match action {
                LauncherAction::Open => {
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
                    if self.settings.preview_layout == PreviewLayout::Split {
                        self.split_preview = true;
                        self.sync_split_preview();
                    } else {
                        self.start_preview(&path, self.selected_line());
                    }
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
                LauncherAction::CopyChunk => {
                    if let Ok(chunk) = crate::preview::chunk_for_clipboard(&path, 1) {
                        self.notice = Some(Notice::outcome(
                            rgy_launcher::text::action_copy_chunk_label(self.lang),
                            chunk,
                        ));
                    }
                    false
                }
                LauncherAction::Ignore => {
                    self.ignore_in_rgyignore(&path);
                    false
                }
                LauncherAction::ExtractMember => {
                    let title = rgy_launcher::text::action_extract_member_label(self.lang);
                    let msg = match crate::preview::extract_archive_member(&path, None) {
                        Ok(dest) => format!("extracted -> {}", dest.display()),
                        Err(e) => e,
                    };
                    self.notice = Some(Notice::outcome(title, msg));
                    false
                }
                LauncherAction::Menu
                | LauncherAction::Settings
                | LauncherAction::StartDaemon
                | LauncherAction::Stars
                | LauncherAction::Theme
                | LauncherAction::SaveTab
                | LauncherAction::ExportTab
                | LauncherAction::ImportTab
                | LauncherAction::ExportAllTabs
                | LauncherAction::TabProfile
                | LauncherAction::ProjectTabs
                | LauncherAction::CopyTab
                | LauncherAction::PasteTab
                | LauncherAction::NewTab
                | LauncherAction::EditTab
                | LauncherAction::DuplicateTab
                | LauncherAction::ReopenTab
                | LauncherAction::PinTab
                | LauncherAction::CloseOtherTabs
                | LauncherAction::ToggleMode
                | LauncherAction::ToggleSplit
                | LauncherAction::ToggleKeepOpen
                | LauncherAction::Vision
                | LauncherAction::Doctor
                | LauncherAction::Adapters
                | LauncherAction::CalcCopy
                | LauncherAction::CasLatex
                | LauncherAction::CasTheme
                | LauncherAction::CasSyntax
                | LauncherAction::CasSyntaxTokens
                | LauncherAction::Icons
                | LauncherAction::CasIconSlots
                | LauncherAction::CasSkinExport
                | LauncherAction::CasSkinImport
                | LauncherAction::CasSkinRemove
                | LauncherAction::CasSave
                | LauncherAction::CasLoad
                | LauncherAction::CasPlotExport
                | LauncherAction::CasPlotCopy
                | LauncherAction::Status
                | LauncherAction::Rgy
                | LauncherAction::AdaptBackdrop => false,
            };
        }

        // Replace the originating panel with the action notice.
        let text = Text::for_lang(self.lang);
        self.action_menu = None;
        self.settings_panel = None;
        match action {
            LauncherAction::Open => {
                let opened = self.runner.open(&path);
                let line = match opened {
                    Ok(()) => {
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
                    // Use the runner's wording so OSC 52 writes never claim guaranteed clipboard receipt.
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
            LauncherAction::CopyChunk => {
                let title = rgy_launcher::text::action_copy_chunk_label(self.lang);
                match crate::preview::chunk_for_clipboard(&path, 1) {
                    Ok(chunk) => {
                        let msg = match self.runner.copy_path(&chunk) {
                            Ok(s) => s.to_string(),
                            Err(e) => e,
                        };
                        self.notice = Some(Notice::outcome(title, msg));
                    }
                    Err(e) => {
                        self.notice = Some(Notice::outcome(title, e));
                    }
                }
            }
            LauncherAction::Ignore => {
                self.ignore_in_rgyignore(&path);
            }
            LauncherAction::ExtractMember => {
                let title = rgy_launcher::text::action_extract_member_label(self.lang);
                let msg = match crate::preview::extract_archive_member(&path, None) {
                    Ok(dest) => format!("extracted -> {}", dest.display()),
                    Err(e) => e,
                };
                self.notice = Some(Notice::outcome(title, msg));
            }
            LauncherAction::Menu
            | LauncherAction::Settings
            | LauncherAction::StartDaemon
            | LauncherAction::Stars
            | LauncherAction::Theme
            | LauncherAction::SaveTab
            | LauncherAction::ExportTab
            | LauncherAction::ImportTab
            | LauncherAction::ExportAllTabs
            | LauncherAction::TabProfile
            | LauncherAction::ProjectTabs
            | LauncherAction::CopyTab
            | LauncherAction::PasteTab
            | LauncherAction::NewTab
            | LauncherAction::EditTab
            | LauncherAction::DuplicateTab
            | LauncherAction::ReopenTab
            | LauncherAction::PinTab
            | LauncherAction::CloseOtherTabs
            | LauncherAction::ToggleMode
            | LauncherAction::ToggleSplit
            | LauncherAction::ToggleKeepOpen
            | LauncherAction::Vision
            | LauncherAction::Doctor
            | LauncherAction::Adapters
            | LauncherAction::CalcCopy
            | LauncherAction::CasLatex
            | LauncherAction::CasTheme
            | LauncherAction::CasSyntax
            | LauncherAction::CasSyntaxTokens
            | LauncherAction::Icons
            | LauncherAction::CasIconSlots
            | LauncherAction::CasSkinExport
            | LauncherAction::CasSkinImport
            | LauncherAction::CasSkinRemove
            | LauncherAction::CasSave
            | LauncherAction::CasLoad
            | LauncherAction::CasPlotExport
            | LauncherAction::CasPlotCopy
            | LauncherAction::Status
            | LauncherAction::Rgy
            | LauncherAction::AdaptBackdrop => {}
        }
        false
    }

    /// The status report (`/status`, A4): index, daemon, layer, backend, warnings.
    fn status_notice(&self) -> Notice {
        let text = Text::for_lang(self.lang);
        let mut lines: Vec<String> = Vec::new();
        let index = crate::runner::index_line(self.runner.index_blob().as_deref(), self.lang);
        lines.push(rgy_launcher::text::fill(text.status_index, &[&index]));
        let gone = self.source.is_some() && self.indexed.is_none();
        lines.push(
            if gone {
                text.status_daemon_off
            } else {
                text.status_daemon_on
            }
            .to_string(),
        );
        if let Some(layer) = self.layer {
            let word = match layer {
                Layer::Names => text.layer_names,
                Layer::Content => text.layer_content,
            };
            lines.push(rgy_launcher::text::fill(text.status_layer, &[word]));
        }
        if let Some(backend) = self.backend {
            lines.push(rgy_launcher::text::fill(
                text.status_backend,
                &[backend.label(self.lang)],
            ));
        }
        if self.pack_store {
            lines.push(rgy_launcher::text::fill(
                text.status_pack_store,
                &[text.status_yes],
            ));
        }
        for warning in &self.warnings {
            lines.push(warning.clone());
        }
        Notice {
            title: rgy_launcher::text::action_status_label(self.lang).to_string(),
            lines,
            preview: None,
        }
    }

    /// Run the `rgy` command line with the arguments typed after `/rgy` (A4).
    fn run_rgy_action(&mut self) {
        let text = Text::for_lang(self.lang);
        let label = rgy_launcher::text::action_rgy_label(self.lang);
        let raw = self.input.trim().to_string();
        let arg = raw
            .strip_prefix(">rgy")
            .or_else(|| raw.strip_prefix("/rgy"))
            .map(str::trim)
            .unwrap_or("");
        if arg.is_empty() {
            self.notice = Some(Notice::outcome(label, text.rgy_needs_arguments.to_string()));
            return;
        }
        let args: Vec<String> = arg.split_whitespace().map(String::from).collect();
        self.notice = Some(match self.runner.run_rgy(&args) {
            Ok(output) => {
                let lines: Vec<String> = output.lines().map(String::from).collect();
                Notice {
                    title: label.to_string(),
                    lines: if lines.is_empty() {
                        vec![text.status_none.to_string()]
                    } else {
                        lines
                    },
                    preview: None,
                }
            }
            Err(reason) => Notice::outcome(label, reason),
        });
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

    /// Queue a background preview for `path` and show a loading notice.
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

    fn resolve_cas_theme_with(&self, custom: &[(String, Theme)]) -> Theme {
        let base = self.resolve_tui_theme_with(custom);
        let custom_refs: Vec<(&str, Theme)> =
            custom.iter().map(|(n, t)| (n.as_str(), *t)).collect();
        self.settings
            .resolve_cas_theme(base, !self.runner.system_is_light(), &custom_refs)
    }

    fn resolve_cas_theme(&self) -> Theme {
        let custom = self.runner.custom_themes();
        self.resolve_cas_theme_with(&custom)
    }

    fn copy_file_content(&mut self, path: &str) {
        let text = Text::for_lang(self.lang);
        if rgy_launcher::query::split_archive_query(path).is_some_and(|(_, m)| !m.is_empty()) {
            let msg = match crate::preview::read_archive_member_text(path) {
                Ok(body) => match self.runner.copy_path(&body) {
                    Ok(said) => said.to_string(),
                    Err(e) => e,
                },
                Err(e) => e,
            };
            self.notice = Some(Notice::outcome(text.copy_content, msg));
            return;
        }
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
        let needle = prefix.to_ascii_lowercase();
        let limit = self.request_limit();
        // The read happens on the browser thread; the rows land in `take_news` (T10).
        self.browser.ask(BrowseJob {
            seq: self.browse_seq,
            dir: dir_str.to_string(),
            needle,
            limit,
        });
        true
    }

    /// Adopt the rows a folder listing produced.
    fn apply_browse(&mut self, dirs: Vec<String>) {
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

    /// Apply completed preview/daemon jobs; ignores stale replies or overwritten panels.
    fn take_news(&mut self) -> bool {
        let mut changed = false;
        while let Some(listing) = self.browser.take() {
            if listing.seq != self.browse_seq {
                continue;
            }
            self.apply_browse(listing.dirs);
            self.sync_split_preview();
            changed = true;
        }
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

    fn say_unknown(&mut self) {
        self.notice = Some(Notice::unknown(&self.input, self.lang));
    }

    /// True when any overlay panel (notice, action menu, settings, etc.) holds focus.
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

    /// Dismiss open panels and reset transient capture/edit state.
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
        disarm_confirms(self);
        self.capturing = None;
        self.editing = None;
    }

    /// Sync palette visibility with the input; panels take precedence and clamp selection.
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

    fn palette_rows(&self) -> Vec<PaletteEntry> {
        CommandPalette::filtered(
            &self.input,
            &palette_entries_for(self.lang, self.runner.available()),
        )
    }

    fn palette_highlight(&self) -> Option<PaletteEntry> {
        let palette = self.commands.as_ref()?;
        self.palette_rows().get(palette.selected).copied()
    }

    /// Move palette highlight, clamping at both ends without wrapping.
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

    fn palette_take(&mut self) -> bool {
        let Some(entry) = self.palette_highlight() else {
            return false;
        };
        self.commands = None;
        self.exit = None;
        self.run_action(entry.action);
        true
    }

    fn open_exit(&mut self, double: bool) {
        self.exit = Some(ExitDialog::new());
        self.commands = None;
        if double {
            self.escaped = Some(Instant::now());
        }
    }

    fn escape_is_double(&self) -> bool {
        self.escaped
            .is_some_and(|then| then.elapsed() <= ESCAPE_WINDOW)
    }

    fn take_exit(&mut self) -> Action {
        self.take_exit_with(self.exit.map(|d| d.taken()).unwrap_or(ExitAnswer::Stay))
    }

    fn take_exit_with(&mut self, answer: ExitAnswer) -> Action {
        self.exit = None;
        if answer == ExitAnswer::Leave {
            self.escaped = None;
            Action::Quit
        } else {
            Action::None
        }
    }

    /// Render the active overlay panel, wrapping plain text before styling to count visible cells.
    fn panel_rows(&self, width: usize, height: usize) -> Option<Vec<String>> {
        let text = Text::for_lang(self.lang);
        if let Some(scroll) = self.help_scroll {
            let hotkey = self.settings.overlay.hotkey.spell();
            let legend = Notice::menu(
                self.lang,
                self.runner.available(),
                &self.settings.bindings,
                &hotkey,
            );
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
            let label_width = rows
                .iter()
                .map(|(label, _)| label.chars().count())
                .max()
                .unwrap_or(0)
                .max(16)
                + 2;
            let room = height
                .saturating_sub(4 + usize::from(self.strip_visible()))
                .max(1);
            let top = selected
                .min(rows.len().saturating_sub(1))
                .saturating_sub(room.saturating_sub(1))
                .min(rows.len().saturating_sub(room));
            let mut out = Vec::new();
            for (index, (label, value)) in rows.iter().enumerate().skip(top).take(room) {
                // Sanitise user-entered text against terminal escape sequences.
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
            // Show action feedback/errors under the title while keeping the panel open.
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
            let label_width = rows
                .iter()
                .map(|(label, _)| label.chars().count())
                .max()
                .unwrap_or(0)
                .max(16)
                + 2;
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
                    Some(Setting::CasTheme) => {
                        theme_swatches_for_theme(self.resolve_cas_theme_with(&custom), false)
                    }
                    Some(Setting::CasSyntax) => cas_syntax_swatches(
                        self.settings
                            .resolve_cas_syntax_colors(self.resolve_cas_theme_with(&custom)),
                    ),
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
            let rows = self.palette_rows();
            let name_width = rows
                .iter()
                .map(|row| row.name.chars().count())
                .max()
                .unwrap_or(0)
                + 2;
            let mut out = vec![text.command_palette_help.with(self.palette.dim).to_string()];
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
        let needle_opt =
            (!needle.is_empty() && !rgy_launcher::commands::is_command(needle)).then_some(needle);
        self.notice
            .as_ref()
            .map(|n| n.rows_with(width, &self.palette, ext, needle_opt))
    }

    /// Settings rows matching the GUI via [`Settings::rows_with`].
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
                    Setting::Tabs => (
                        text.settings_tabs.to_string(),
                        self.settings.tabs.len().to_string(),
                    ),
                    // GUI-only setting; still editable here because both faces share settings.json.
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
                    Setting::TabKeepOpen(index) => {
                        let enabled = self
                            .settings
                            .tabs
                            .get(*index)
                            .is_some_and(|tab| tab.keep_open);
                        (
                            format!(
                                "{} {}",
                                rgy_launcher::text::tab_keep_open_label(self.lang),
                                index + 1
                            ),
                            if enabled {
                                text.state_on
                            } else {
                                text.state_off
                            }
                            .to_string(),
                        )
                    }
                    // Session-only toggle (not persisted in settings.json).
                    Setting::Advanced => (
                        text.settings_advanced.to_string(),
                        if self.app.advanced() {
                            text.state_on
                        } else {
                            text.state_off
                        }
                        .to_string(),
                    ),
                    Setting::StopDaemon => (text.settings_stop_daemon.to_string(), String::new()),
                    Setting::DaemonInfo => {
                        let indexed = self.source.as_deref().and_then(|s| s.indexed());
                        let tv = self.source.as_deref().is_some_and(|s| s.pack_store());
                        (
                            rgy_launcher::text::daemon_info_label(self.lang).to_string(),
                            rgy_launcher::settings::Settings::daemon_line(
                                indexed.is_some(),
                                indexed,
                                None,
                                None,
                                None,
                                None,
                                tv,
                                self.lang,
                            ),
                        )
                    }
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
                    Setting::CleanCache => (
                        rgy_launcher::text::clean_cache_label(self.lang).to_string(),
                        if self.confirm_clean_cache {
                            rgy_launcher::text::clean_cache_confirm(self.lang).to_string()
                        } else if let Some((count, size)) = self.runner.orphan_cache_summary() {
                            if count > 0 {
                                format!("{count} · {size}")
                            } else {
                                String::from("0")
                            }
                        } else {
                            String::new()
                        },
                    ),
                    Setting::Export => (text.settings_export.to_string(), String::new()),
                    Setting::Import => (
                        text.settings_import.to_string(),
                        if self.confirm_import {
                            text.settings_import_confirm.to_string()
                        } else {
                            String::new()
                        },
                    ),
                    Setting::WheelDelta => (
                        rgy_launcher::text::wheel_delta_label(self.lang).to_string(),
                        self.settings.wheel_delta.to_string(),
                    ),
                    Setting::ScrollFast => (
                        text.settings_scroll_fast.to_string(),
                        self.settings.scroll_fast.to_string(),
                    ),
                    Setting::MaxResults => (
                        rgy_launcher::text::max_results_label(self.lang).to_string(),
                        rgy_launcher::text::thousands(
                            self.settings.max_results as usize,
                            self.lang,
                        ),
                    ),
                    Setting::AdapterPolicy => (
                        rgy_launcher::text::adapter_policy_label(self.lang).to_string(),
                        self.settings.adapter_policy.name().to_string(),
                    ),
                    Setting::EscClear => (
                        text.settings_esc_clear.to_string(),
                        if self.settings.esc_clear {
                            text.state_on.to_string()
                        } else {
                            text.state_off.to_string()
                        },
                    ),
                    Setting::KeepOpen => (
                        rgy_launcher::text::keep_open_label(self.lang).to_string(),
                        if self.settings.keep_open {
                            text.state_on.to_string()
                        } else {
                            text.state_off.to_string()
                        },
                    ),
                    Setting::Calculator => (
                        rgy_launcher::text::calculator_label(self.lang).to_string(),
                        if self.settings.calc_enabled {
                            text.state_on.to_string()
                        } else {
                            text.state_off.to_string()
                        },
                    ),
                    Setting::CalcDecimal => (
                        rgy_launcher::text::calc_decimal_label(self.lang).to_string(),
                        rgy_launcher::text::calc_decimal_value(
                            self.lang,
                            self.settings.calc_decimal,
                        )
                        .to_string(),
                    ),
                    Setting::CasTheme => (
                        rgy_launcher::text::cas_theme_label(self.lang).to_string(),
                        if Theme::is_inherit(&self.settings.cas_palette.template) {
                            rgy_launcher::text::cas_theme_inherit(self.lang).to_string()
                        } else {
                            format_theme_value_with(
                                &self.settings.cas_palette.template,
                                self.resolve_cas_theme(),
                                text,
                            )
                        },
                    ),
                    Setting::CasSyntax => (
                        rgy_launcher::text::cas_syntax_label(self.lang).to_string(),
                        self.settings.cas_syntax.name().to_string(),
                    ),
                    Setting::CasKeepOpen => (
                        rgy_launcher::text::cas_keep_open_label(self.lang).to_string(),
                        if self.settings.cas_keep_open {
                            text.state_on
                        } else {
                            text.state_off
                        }
                        .to_string(),
                    ),
                    Setting::CasPlotGpu => (
                        rgy_launcher::text::cas_plot_gpu_label(self.lang).to_string(),
                        if self.settings.calc_plot_gpu {
                            text.state_on
                        } else {
                            text.state_off
                        }
                        .to_string(),
                    ),
                    Setting::CasFont => (
                        rgy_launcher::text::cas_font_label(self.lang).to_string(),
                        self.settings.cas_font.clone(),
                    ),
                    Setting::CasFontSize => (
                        rgy_launcher::text::cas_font_size_label(self.lang).to_string(),
                        if self.settings.cas_font_size == 0 {
                            String::from("auto")
                        } else {
                            format!("{} px", self.settings.cas_font_size)
                        },
                    ),
                    Setting::IconStyle => (
                        rgy_launcher::text::icon_style_label(self.lang).to_string(),
                        self.settings.icons.style.clone(),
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
                let value = match setting
                    .keys(&self.settings.bindings)
                    .iter()
                    .find(|key| self.held.holds(key))
                {
                    Some(_key) => format!("{value} [json]"),
                    None => value,
                };
                // Sanitise hand-edited config values against embedded terminal escapes.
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

    /// Commit the inline tab edit through `Settings::set`, refresh tabs, and save.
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

    /// Step the selected setting (or enter key capture for binding rows) and persist.
    fn adjust_setting(&mut self, dir: i32) {
        let rows = self.panel_setting_rows();
        let index = self
            .settings_panel
            .unwrap_or(0)
            .min(rows.len().saturating_sub(1));
        // Held keys from settings.json are read-only.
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
        if rows[index] != Setting::CleanCache {
            self.confirm_clean_cache = false;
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
        if rows[index] != Setting::CleanCache {
            self.confirm_clean_cache = false;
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
                // GUI-only zoom setting; persists to shared settings.json.
                self.settings.overlay.zoom = rgy_launcher::Zoom::new(self.settings.overlay.zoom)
                    .stepped(dir)
                    .percent();
            }
            Setting::Hotkey => {
                self.settings.overlay.hotkey = self.settings.overlay.hotkey.step(dir);
            }
            Setting::HotkeyWindow => {
                if let Hotkey::DoubleTap { key, window_ms } = self.settings.overlay.hotkey {
                    let window_ms = step(window_ms, 50, 100, 1500, dir);
                    self.settings.overlay.hotkey = Hotkey::DoubleTap { key, window_ms };
                }
            }
            Setting::Tui => {
                step_template_choices(&mut self.settings.tui.template, &theme_choices, dir);
                // Apply theme live while preserving user `tui.colour.*` overrides.
                self.apply_tui_palette();
            }
            Setting::Fzf => {
                step_template_choices(&mut self.settings.fzf.palette.template, &theme_choices, dir)
            }
            Setting::FzfArgs => {}
            Setting::Key(binding) => {
                // Defer saving until a recognised shortcut key is captured.
                self.capturing = Some(binding);
                self.notice = None;
                return;
            }
            Setting::Tabs => {
                let len = (self.settings.tabs.len() as i64 + dir as i64).clamp(1, Tabs::MAX as i64)
                    as usize;
                self.settings.set("tabs", &len.to_string());
                self.take_tabs();
            }
            Setting::Plus => {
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
                // Tab text rows edit inline and save only on Enter.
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
            Setting::TabKeepOpen(tab_idx) => {
                let current = self
                    .settings
                    .tabs
                    .get(tab_idx)
                    .is_some_and(|tab| tab.keep_open);
                self.settings.set(
                    &format!("tab.{tab_idx}.keep_open"),
                    if current { "off" } else { "on" },
                );
                self.take_tabs();
            }
            Setting::Advanced => {
                // Session-only toggle; not written to settings.json.
                self.app.set_advanced(!self.app.advanced());
                let last = self.panel_setting_rows().len().saturating_sub(1);
                if let Some(selected) = self.settings_panel {
                    self.settings_panel = Some(selected.min(last));
                }
                self.notice = None;
                return;
            }
            Setting::StopDaemon => {
                self.stop_daemon();
                return;
            }
            Setting::DaemonInfo => {
                self.notice = Some(Notice::outcome(
                    rgy_launcher::text::daemon_info_label(self.lang),
                    rgy_launcher::text::settings_refreshed(self.lang).to_string(),
                ));
                return;
            }
            Setting::IndexInfo => {
                let text = Text::for_lang(self.lang);
                if let Some(blob) = self.runner.index_blob() {
                    let path_str = blob.to_string_lossy().into_owned();
                    let msg = match self.runner.copy_path(&path_str) {
                        Ok(_) => rgy_launcher::text::index_path_copied(self.lang, &path_str),
                        Err(reason) => reason,
                    };
                    self.notice = Some(Notice::outcome(text.settings_index_info, msg));
                }
                return;
            }
            Setting::IndexSync => {
                // TUI owns no index to rebuild; report that instead of no-oping.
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
                    if self.runner.index_is_service() {
                        let text = Text::for_lang(self.lang);
                        self.notice = Some(Notice::outcome(
                            text.settings_index_delete,
                            format!(
                                "{} {}",
                                rgy_launcher::text::index_service_readonly_note(self.lang),
                                text.settings_index_delete_confirm
                            ),
                        ));
                    }
                    return;
                }
                self.confirm_delete = false;
                let text = Text::for_lang(self.lang);
                self.notice = Some(Notice::outcome(
                    text.settings_index_delete,
                    text.settings_index_deleting.to_string(),
                ));
                self.delete_index();
                return;
            }
            Setting::CleanCache => {
                if !self.confirm_clean_cache {
                    self.confirm_clean_cache = true;
                    return;
                }
                self.confirm_clean_cache = false;
                let msg = match self.runner.clean_cache() {
                    Ok((0, _, _)) => rgy_launcher::text::clean_cache_none(self.lang).to_string(),
                    Ok((indexes, files, bytes)) => rgy_launcher::text::clean_cache_done(
                        self.lang,
                        indexes,
                        files,
                        &rgy_launcher::settings::size_text(bytes),
                    ),
                    Err(reason) => rgy_launcher::text::clean_cache_failed(self.lang, &reason),
                };
                self.notice = Some(Notice::outcome(
                    rgy_launcher::text::clean_cache_label(self.lang),
                    msg,
                ));
                return;
            }
            Setting::Export => {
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
                self.import_bundle();
                return;
            }
            Setting::WheelDelta => {
                let lines = (self.settings.wheel_delta as i64 + dir as i64).max(1);
                self.settings.set("wheel.delta", &lines.to_string());
            }
            Setting::ScrollFast => {
                let lines = (self.settings.scroll_fast as i64 + dir as i64).max(1);
                self.settings.set("scroll.fast", &lines.to_string());
            }
            Setting::MaxResults => {
                self.settings.max_results =
                    rgy_launcher::step_results_limit(self.settings.max_results, dir);
                self.search();
            }
            Setting::AdapterPolicy => {
                self.settings.adapter_policy = cycle(
                    rgy_launcher::AdapterPolicy::ALL,
                    self.settings.adapter_policy,
                    dir,
                );
                crate::preview::apply_adapter_policy(self.settings.adapter_policy.name());
            }
            Setting::EscClear => self.settings.esc_clear = !self.settings.esc_clear,
            Setting::KeepOpen => {
                self.settings.keep_open = !self.settings.keep_open;
                let msg = if self.settings.keep_open {
                    rgy_launcher::text::keep_open_enabled_notice(self.lang)
                } else {
                    rgy_launcher::text::keep_open_disabled_notice(self.lang)
                };
                self.notice = Some(Notice::outcome(
                    rgy_launcher::text::action_keep_open_label(self.lang),
                    msg.to_string(),
                ));
            }
            Setting::Calculator => {
                self.settings.calc_enabled = !self.settings.calc_enabled;
                self.search();
            }
            Setting::CalcDecimal => {
                self.settings.calc_decimal = cycle(
                    rgy_launcher::DecimalPoint::ALL,
                    self.settings.calc_decimal,
                    dir,
                );
                self.search();
            }
            Setting::CasTheme => {
                let mut cas_choices = vec![Theme::INHERIT.to_string()];
                cas_choices.extend(self.all_theme_names());
                step_template_choices(&mut self.settings.cas_palette.template, &cas_choices, dir);
                self.painted.clear();
            }
            Setting::CasSyntax => {
                self.settings.cas_syntax = cycle(CasSyntax::ALL, self.settings.cas_syntax, dir);
                self.painted.clear();
            }
            Setting::CasKeepOpen => {
                self.settings.cas_keep_open = !self.settings.cas_keep_open;
            }
            Setting::CasPlotGpu => {
                self.settings.calc_plot_gpu = !self.settings.calc_plot_gpu;
            }
            Setting::CasFont => {
                let choices: Vec<String> = rgy_launcher::settings::CAS_FONT_PRESETS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect();
                step_template_choices(&mut self.settings.cas_font, &choices, dir);
            }
            Setting::CasFontSize => {
                let cur = self.settings.cas_font_size;
                let min = rgy_launcher::settings::MIN_CAS_FONT_SIZE;
                let max = rgy_launcher::settings::MAX_CAS_FONT_SIZE;
                self.settings.cas_font_size = if dir > 0 {
                    if cur == 0 {
                        min
                    } else if cur >= max {
                        0
                    } else {
                        cur + 1
                    }
                } else if cur == 0 {
                    max
                } else if cur <= min {
                    0
                } else {
                    cur - 1
                };
            }
            Setting::IconStyle => {
                let styles: Vec<String> = rgy_launcher::IconStyle::ALL
                    .iter()
                    .map(|s| s.name().to_string())
                    .collect();
                step_template_choices(&mut self.settings.icons.style, &styles, dir);
                self.painted.clear();
            }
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

    fn save_settings(&mut self, said: &str) {
        let text = Text::for_lang(self.lang);
        match self.runner.save_settings(&self.settings) {
            Ok(()) => {
                // Settings panel stays visible over plain notices (`panel_rows` priority).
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
        let strip = usize::from(self.strip_visible());
        let min_height = MIN_HEIGHT + strip;

        if width < MIN_WIDTH || height < min_height {
            // Clear diff buffer so the next full frame repaints every row.
            self.painted.clear();
            self.painted_width = 0;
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

        // Build field before list because wrapped rows reduce list height.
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

        let list_height = height.saturating_sub(4 + strip + field_rows.saturating_sub(1));
        self.page = list_height;
        self.clamp_selection();

        // Recorded during draw so mouse hit-testing matches the rendered layout.
        self.list_row = 2 + strip + field_rows;

        let mut rows: Vec<String> = Vec::with_capacity(height);

        // Show unknown count rather than `0` when the source cannot report index size.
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
            // Sanitise root path against embedded escapes.
            term::safe_text(&self.root).with(self.palette.dim),
            count.as_str().with(self.palette.dim),
            badges.as_str().with(self.palette.accent),
        );
        rows.push(format!(
            "{}  {}",
            self.brand.word(text).with(self.palette.ink).bold(),
            subtitle
        ));

        if self.strip_visible() {
            self.tab_row = Some(rows.len());
            let strip_line = self.strip_line();
            rows.push(strip_line);
        }

        rows.extend(field);
        rows.push("─".repeat(width).with(self.palette.border).to_string());

        let panel = self.panel_rows(width, height);

        let first = self.top.min(self.results.len());
        let last = (first + list_height).min(self.results.len());

        self.list_drawn = panel.is_none() && !self.results.is_empty();

        // Emit blank rows when results shrink to clear stale lines; distinguish empty-query prompt/browse from a zero-hit search.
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
                let needle_opt = (!needle.is_empty()
                    && !rgy_launcher::commands::is_command(needle))
                .then_some(needle);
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

        let cas_theme_and_palette = if self.calc_sheet.is_some() && self.results.is_empty() {
            let cas_theme = self.resolve_cas_theme();
            Some((
                Palette::of(cas_theme),
                self.settings.resolve_cas_syntax_colors(cas_theme),
            ))
        } else {
            None
        };
        for offset in 0..list_height {
            let row = first + offset;
            rows.push(match &panel {
                Some(lines) => lines.get(offset).cloned().unwrap_or_default(),
                None => {
                    if let Some(sheet) = &self.calc_sheet
                        && self.results.is_empty()
                    {
                        let (cpal, syn_colors) = match &cas_theme_and_palette {
                            Some((p, c)) => (p, *c),
                            None => (
                                &self.palette,
                                self.settings
                                    .resolve_cas_syntax_colors(self.resolve_cas_theme()),
                            ),
                        };
                        let sep = " │ ".with(cpal.border);
                        let calc_left = (width * 56) / 100;
                        let calc_right = width.saturating_sub(calc_left + 3);
                        if let Some(line) = sheet.lines.get(offset) {
                            let expr_rendered = if line.spans.is_empty() {
                                let safe_expr = term::safe_text(&line.expr);
                                let expr_w = display_width(&safe_expr);
                                let expr_cell = if expr_w < calc_left {
                                    format!("{}{safe_expr}", " ".repeat(calc_left - expr_w))
                                } else {
                                    truncate_visible(&safe_expr, calc_left)
                                };
                                expr_cell.with(cpal.ink).to_string()
                            } else {
                                style_cas_spans(
                                    &line.spans,
                                    syn_colors,
                                    cpal.ink,
                                    cpal,
                                    calc_left,
                                    true,
                                    false,
                                )
                            };
                            let res_spans = highlight_calc_result(&line.result);
                            let res_rendered = style_cas_spans(
                                &res_spans, syn_colors, cpal.good, cpal, calc_right, false, true,
                            );
                            format!("{expr_rendered}{sep}{res_rendered}")
                        } else if offset == sheet.lines.len() {
                            let mut foot = String::from("  CAS");
                            if let Some(name) = self.cas_draft_name.as_deref() {
                                foot.push_str(" · ");
                                foot.push_str(&term::safe_text(name));
                            }
                            if let Some(sig) =
                                rgy_launcher::cas_signature_hint(&self.input, self.caret)
                            {
                                foot.push_str(" · ");
                                foot.push_str(sig);
                            } else if !sheet.summary.is_empty() {
                                foot.push_str(" · ");
                                foot.push_str(&term::safe_text(&sheet.summary));
                            }
                            let hint = rgy_launcher::text::calc_header_hint(self.lang, false);
                            foot.push_str(" · ");
                            foot.push_str(hint);
                            foot.push_str(" · /cas-load · /cas-save · /cas-latex");
                            truncate_visible(&foot, width).with(cpal.dim).to_string()
                        } else if let Some(plot) = &sheet.plot {
                            let plot_start = sheet.lines.len() + 1;
                            let avail_rows = list_height.saturating_sub(plot_start).clamp(4, 10);
                            let braille = rgy_launcher::render_plot_braille(
                                plot,
                                width.saturating_sub(4),
                                avail_rows,
                            );
                            braille
                                .get(offset.saturating_sub(plot_start))
                                .map(|row_s| format!("  {row_s}").with(cpal.accent).to_string())
                                .unwrap_or_default()
                        } else {
                            String::new()
                        }
                    } else if let Some(calc) = &self.calc_result {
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
            // Overlay centered exit dialog; list underneath is not clickable.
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

    fn exit_box(&self, width: usize, height: usize, dialog: ExitDialog) -> ExitBox {
        let text = Text::for_lang(self.lang);
        let answer = |word: &str, chosen: bool| {
            let cell = format!("  {word}  ");
            if chosen {
                cell.with(self.palette.ink).bold().reverse().to_string()
            } else {
                cell.with(self.palette.dim).to_string()
            }
        };
        let inner = width.saturating_sub(2).max(1);
        // Keep both choices on one unwrapped row so narrow terminals truncate instead of splitting.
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
        let top = height.saturating_sub(out.len()) / 2;
        let box_width = width_of + 2;
        let left = width.saturating_sub(box_width) / 2;
        let pad = " ".repeat(left);
        let lines = out.into_iter().map(|line| format!("{pad}{line}")).collect();
        ExitBox { top, lines }
    }

    /// Diff-paint `rows` against the last frame to avoid full-screen flashes;
    fn paint(
        &mut self,
        out: &mut impl Write,
        width: usize,
        height: usize,
        rows: Vec<String>,
    ) -> std::io::Result<()> {
        let stale = self.painted.len() != height || self.painted_width != width;
        // Truncate once so diff comparison and storage reuse the same string.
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

    /// Tab strip with active tab in reverse video; labels are sanitised via `term::safe_text`.
    fn strip_line(&mut self) -> String {
        let mut line = String::new();
        let mut col = 0u16;
        self.tab_spans.clear();
        // The `+` that opens the new-tab dialog, on the side the setting names (X5).
        let plus_left = self.settings.plus == rgy_launcher::PlusSide::Left;
        if plus_left {
            let w = cells("+") as u16;
            self.tab_spans
                .push((col, col.saturating_add(w), NEW_TAB_SPAN));
            line.push_str(&"+".with(self.palette.dim).to_string());
            col = col.saturating_add(w);
            line.push_str("  ");
            col = col.saturating_add(2);
        }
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
        if !plus_left {
            line.push_str("  ");
            col = col.saturating_add(2);
            let w = cells("+") as u16;
            self.tab_spans
                .push((col, col.saturating_add(w), NEW_TAB_SPAN));
            line.push_str(&"+".with(self.palette.dim).to_string());
        }
        line
    }

    /// Caps wrapped field height at a quarter of the frame while keeping >= 2 list rows.
    fn field_box(height: usize) -> usize {
        (height / 4).max(1).min(height.saturating_sub(2)).max(1)
    }

    /// Cell-wrapped input rows scrolled to keep the caret visible.
    fn field_rows(&self, width: usize, latency: &str, box_rows: usize) -> Vec<String> {
        // Measure visible cells because `latency` carries ANSI escapes.
        let latency_width = display_width(latency);
        // `❯ ` is two cells and the caret bar one more; the rest is query.
        let budget = width.saturating_sub(2 + 1 + latency_width + usize::from(!latency.is_empty()));

        let chars: Vec<char> = self.input.chars().collect();
        let caret = self.caret.min(chars.len());
        // Reserve 1 cell for a trailing caret bar so the terminal never auto-wraps the row.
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
            // `▌` half-block bar keeps the char under the caret readable; continuations indent past `❯ `.
            let mut line = if number == 0 {
                let mut line = "❯".with(accent).to_string();
                line.push(' ');
                line
            } else {
                " ".repeat(2)
            };
            // Clamp caret/selection offsets to this row's half-open char band.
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
            let used = display_width(last);
            last.push_str(&" ".repeat(width.saturating_sub(used + latency_width)));
            last.push_str(latency);
        }
        rows
    }

    /// Result row: fixed-width mark (clickable col 0, no shift on toggle), name, 2-space gap, secondary.
    fn result_cell(&self, row: usize, width: usize) -> String {
        let path = &self.results[row];
        let name = name_of(path);
        let starred = self.stars.contains(path);
        // Measure name budget in display cells (CJK = 2) and middle-elide like the GUI.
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
        let icon_style = rgy_launcher::IconStyle::named(&self.settings.icons.style)
            .unwrap_or(rgy_launcher::IconStyle::System);
        let icon_kind = rgy_launcher::results::IconInfo::of(path).kind;
        let icon_slot = rgy_launcher::IconSlot::from_kind(icon_kind);
        let icon_prefix = if let Some(ov) = self.settings.icons.overrides.get(&icon_slot)
            && !rgy_launcher::looks_like_icon_path(ov)
            && !ov.trim().is_empty()
        {
            format!("{} ", term::safe_text(ov.trim()))
        } else if icon_style == rgy_launcher::IconStyle::Text {
            format!("{} ", icon_slot.text_badge())
        } else {
            String::new()
        };
        let icon_w = cells(&icon_prefix);
        let badge_w = cells(&cloud_tag) + cells(&badge) + icon_w;
        let room = width.saturating_sub(2 + lead + badge_w);
        let (name_cell, name_cells) = self.styled_name(row, name, room);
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
        let icon_colored = if icon_prefix.is_empty() {
            String::new()
        } else if let Some(c) = self.settings.icons.color
            && palette::truecolor()
            && !palette::no_colour()
        {
            icon_prefix
                .with(Color::Rgb {
                    r: c.r,
                    g: c.g,
                    b: c.b,
                })
                .to_string()
        } else {
            icon_prefix.with(self.palette.accent).to_string()
        };
        let cell = format!(
            "{mark}{icon_colored}{name}  {dir}{cloud}{badge}",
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

    /// Style and middle-elide `name`; match indices are computed on raw text before `safe_text` strips escapes so highlight positions never shift.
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

    /// Footer: result count/layer, optional sparkline, and first/p50/p90.
    fn footer_line(&self, width: usize) -> String {
        let text = Text::for_lang(self.lang);
        if let Some(dialog) = self.new_tab.as_ref() {
            let hint = if dialog.editing_index().is_some() {
                text.edit_tab_hint
            } else {
                text.new_tab_hint
            };
            let mut parts: Vec<String> = Vec::new();
            if let Some(warn) = dialog.filter_warning(self.lang) {
                parts.push(format!("⚠ {warn}"));
            }
            parts.push(hint.to_string());
            if let Some(count) = dialog.preview_count() {
                parts.push(rgy_launcher::text::tabfilter_live_preview_count(
                    self.lang, count,
                ));
            }
            let badges = dialog.meta_badges();
            if !badges.is_empty() {
                parts.push(badges);
            }
            let joined = parts.join(" · ");
            let mut line = joined.as_str().with(self.palette.dim).to_string();
            let used = display_width(&line);
            if used < width {
                line.push_str(&" ".repeat(width - used));
            }
            return line;
        }
        if self.exit.is_some() {
            let mut line = text.notice_quit_hint.with(self.palette.dim).to_string();
            let used = display_width(&line);
            if used < width {
                line.push_str(&" ".repeat(width - used));
            }
            return line;
        }
        if self.commands.is_some() {
            let mut line = text.command_palette_help.with(self.palette.dim).to_string();
            let used = display_width(&line);
            if used < width {
                line.push_str(&" ".repeat(width - used));
            }
            return line;
        }
        // Surface daemon absence so fallback results are never mistaken for a live daemon.
        let daemon_gone = self.source.is_some() && self.indexed.is_none();
        let label = if self.partial {
            text.searching.to_string()
        } else if self.filtered {
            // Shared count wording with the GUI (names misses, notes capped lists).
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
            if daemon_gone {
                label.push_str(&format!(" · {}", text.no_daemon));
            }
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
        let mut say_stats = !stats.is_empty();

        // Drop sparkline first, then stats, so the match count survives narrow terminals.
        if allow_spark && width >= label_width + stats_width + 4 {
            line.push_str(&label.with(self.palette.dim).to_string());
            spark_width = 24.min(width.saturating_sub(label_width + stats_width + 4));
        } else if (!stats.is_empty() && width >= label_width + stats_width + 2)
            || (stats.is_empty() && width >= label_width)
        {
            line.push_str(&label.with(self.palette.dim).to_string());
        } else if truth && width >= label_width {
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
        // Re-assert bg before clearing; `Clear` paints with the active background.
        let mut screen = term::Screen::new(out);
        screen.move_to(0, row)?;
        screen.background(self.palette.bg)?;
        screen.clear_line()?;
        screen.print(&truncate_visible(cell, width))?;
        screen.flush()
    }
}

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

fn cas_syntax_swatches(colors: CasSyntaxColors) -> String {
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
    format!(
        "{}{}{}{}",
        chip(colors.number),
        chip(colors.command),
        chip(colors.operator),
        chip(colors.variable),
    )
}

fn cas_span_color(
    kind: CalcSpanKind,
    colors: CasSyntaxColors,
    fallback_plain: Color,
    cpal: &Palette,
) -> Color {
    if palette::no_colour() {
        return Color::Reset;
    }
    if palette::truecolor() {
        if kind == CalcSpanKind::Plain {
            return fallback_plain;
        }
        let rgb = colors.color_for(kind, Rgb { r: 0, g: 0, b: 0 });
        return Color::Rgb {
            r: rgb.r,
            g: rgb.g,
            b: rgb.b,
        };
    }
    match kind {
        CalcSpanKind::Plain => fallback_plain,
        CalcSpanKind::Number => cpal.matched,
        CalcSpanKind::Function | CalcSpanKind::Unit => cpal.accent,
        CalcSpanKind::Operator | CalcSpanKind::Comment => cpal.dim,
        CalcSpanKind::Variable => cpal.good,
    }
}

fn style_cas_spans(
    spans: &[(String, CalcSpanKind)],
    colors: CasSyntaxColors,
    fallback_plain: Color,
    cpal: &Palette,
    max_width: usize,
    right_align: bool,
    bold: bool,
) -> String {
    let safe_spans: Vec<(String, CalcSpanKind)> = spans
        .iter()
        .map(|(text, kind)| (term::safe_text(text), *kind))
        .collect();
    let total_w: usize = safe_spans.iter().map(|(t, _)| display_width(t)).sum();
    let mut out = String::new();
    if right_align && total_w < max_width {
        out.push_str(&" ".repeat(max_width - total_w));
    }
    let mut used = 0usize;
    for (text, kind) in safe_spans {
        if used >= max_width {
            break;
        }
        let remaining = max_width - used;
        let w = display_width(&text);
        let piece = if w <= remaining {
            used += w;
            text
        } else {
            used = max_width;
            truncate_visible(&text, remaining)
        };
        if piece.is_empty() {
            continue;
        }
        let color = cas_span_color(kind, colors, fallback_plain, cpal);
        let styled = piece.with(color);
        if bold {
            out.push_str(&styled.bold().to_string());
        } else {
            out.push_str(&styled.to_string());
        }
    }
    out
}

fn cycle<T: Copy + PartialEq>(all: &[T], current: T, dir: i32) -> T {
    let at = all
        .iter()
        .position(|one| *one == current)
        .map(|at| at as i64)
        .unwrap_or(0);
    all[(at + dir as i64).rem_euclid(all.len() as i64) as usize]
}

/// Handle keys for open dialogs/panels (NewTab > capture/edit > panels).
fn disarm_confirms(app: &mut App) {
    app.confirm_delete = false;
    app.confirm_clean_cache = false;
    app.confirm_defaults = false;
    app.confirm_import = false;
}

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
    if app.new_tab.is_some() {
        return new_tab_key(app, key);
    }
    if app.capturing.is_some() {
        return capture(app, key);
    }
    if app.editing.is_some() {
        return edit_key(app, key);
    }
    if let Some(selected) = app.settings_panel {
        // A key that is not the one that steps the row is the user doing something else, and every confirmation the panel waits for stands down -- in the
        if !matches!(key.code, KeyCode::Left | KeyCode::Right | KeyCode::Enter) {
            disarm_confirms(app);
        }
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
            // Hand `Esc` back without closing so `handle_key` handles panel dismissal uniformly.
            KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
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
                app.settings_panel = Some(selected.saturating_sub(1));
                Some(Action::None)
            }
            KeyCode::Down => {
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
            KeyCode::F(5) | KeyCode::Char('r') | KeyCode::Char('R') => {
                // The rows re-read their live inputs at draw, but what the source says about the machine is what the machine said the last time it was
                if let Some(source) = app.source.as_mut() {
                    source.refresh();
                    app.indexed = source.indexed();
                }
                let text = Text::for_lang(app.lang);
                app.notice = Some(Notice::outcome(
                    text.settings,
                    rgy_launcher::text::settings_refreshed(app.lang).to_string(),
                ));
                Some(Action::None)
            }
            // Consume paging keys so they do not scroll the hidden result list.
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

/// Key handler for `NewTab`; swallows all keys and refreshes live filter preview count.
fn new_tab_key(app: &mut App, key: KeyEvent) -> Option<Action> {
    let outcome = new_tab_key_inner(app, key);
    tui_refresh_new_tab_preview_count(app);
    outcome
}

fn tui_refresh_new_tab_preview_count(app: &mut App) {
    let Some(dialog) = app.new_tab.as_ref() else {
        app.last_new_tab_preview_filters.clear();
        return;
    };
    let filters = dialog.filters().trim().to_string();
    if filters == app.last_new_tab_preview_filters {
        return;
    }
    app.last_new_tab_preview_filters = filters.clone();
    if filters.is_empty() {
        if let Some(d) = app.new_tab.as_mut() {
            d.set_preview_count(None);
        }
        return;
    }
    let composed = compose(&filters, "");
    let count = if let Some(source) = app.source.as_mut() {
        Some(source.search_composed(&composed, 100).paths.len())
    } else {
        app.live.as_ref().and_then(|live| {
            let home = std::env::var("USERPROFILE")
                .or_else(|_| std::env::var("HOME"))
                .unwrap_or_default();
            Alternatives::parse(&composed.names, &home)
                .ok()
                .map(|alts| {
                    let searcher = Searcher { live };
                    searcher.search_alternatives(&alts.alts, 100).len()
                })
        })
    };
    if let Some(d) = app.new_tab.as_mut() {
        d.set_preview_count(count);
    }
}

fn new_tab_key_inner(app: &mut App, key: KeyEvent) -> Option<Action> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Esc => {
            app.new_tab = None;
            Some(Action::None)
        }
        KeyCode::Enter => {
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
        KeyCode::Tab if shift => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.switch_field_prev();
            }
            Some(Action::None)
        }
        KeyCode::Tab => {
            if let Some(dialog) = app.new_tab.as_mut()
                && !dialog.accept()
            {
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
        KeyCode::Char('m' | 'M') if alt && !ctrl => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.cycle_mode();
            }
            Some(Action::None)
        }
        KeyCode::Char('p' | 'P') if alt && !ctrl => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.toggle_pinned();
            }
            Some(Action::None)
        }
        KeyCode::Char('d' | 'D') if ctrl && !alt => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.cycle_accent();
            }
            Some(Action::None)
        }
        KeyCode::Char(' ') if ctrl && !alt => {
            if let Some(dialog) = app.new_tab.as_mut() {
                dialog.cycle_sort();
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

/// Key handler for inline tab text editing (`fresh` replaces on first typed char).
fn edit_key(app: &mut App, key: KeyEvent) -> Option<Action> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Esc => {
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

/// Capture the next shortcut key for binding; `Esc` cancels, unknown keys keep waiting.
fn capture(app: &mut App, key: KeyEvent) -> Option<Action> {
    let binding = app.capturing?;
    if key.code == KeyCode::Esc {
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

/// Map a terminal key event to a launcher [`Shortcut`] (case-insensitive because Shift+Ctrl sends uppercase; `Ctrl+Backspace` arrives as `0x08`/`Ctrl+h` on POSIX).
fn shortcut_of(code: KeyCode, modifiers: KeyModifiers) -> Option<Shortcut> {
    if !modifiers.contains(KeyModifiers::CONTROL) {
        return None;
    }
    let alt = modifiers.contains(KeyModifiers::ALT);
    match code {
        KeyCode::Char('w' | 'W') => Some(Shortcut::CtrlW),
        // POSIX `0x08`.
        KeyCode::Char('h' | 'H') => Some(Shortcut::CtrlBackspace),
        // Windows console.
        KeyCode::Backspace => Some(Shortcut::CtrlBackspace),
        // `Ctrl+Alt+Delete` closes tab; `Ctrl+Delete` deletes word forward.
        KeyCode::Delete if alt => Some(Shortcut::CtrlAltDelete),
        KeyCode::Delete => Some(Shortcut::CtrlDelete),
        KeyCode::Char('u' | 'U') => Some(Shortcut::CtrlU),
        KeyCode::Char('a' | 'A') => Some(Shortcut::CtrlA),
        KeyCode::Char('e' | 'E') => Some(Shortcut::CtrlE),
        // Star toggle (`0x04` on POSIX, letter+Ctrl on Windows).
        KeyCode::Char('d' | 'D') => Some(Shortcut::CtrlD),
        KeyCode::Char('n' | 'N') => Some(Shortcut::CtrlN),
        // Word movement uses Ctrl+Alt so Ctrl+Left/Right can step tabs.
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
        // `CSI 5;5~` / `CSI 6;5~`.
        KeyCode::PageUp => Some(Shortcut::CtrlPageUp),
        KeyCode::PageDown => Some(Shortcut::CtrlPageDown),
        // Plain Tab completes words instead of stepping tabs.
        KeyCode::Tab => Some(Shortcut::CtrlTab),
        _ => None,
    }
}

/// Execute the action bound to `shortcut` in the user's bindings.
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
        Some(Binding::HistoryOlder) => edited(app.recall_older()),
        Some(Binding::HistoryNewer) => edited(app.recall_newer()),
        Some(Binding::NextTab) => {
            if !app.strip_visible() && shortcut == Shortcut::CtrlRight {
                app.word_right();
                return Action::Moved;
            }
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
            app.open_new_tab();
            Action::None
        }
        Some(Binding::CloseTab) => app.close_tab(),
        Some(Binding::Star) => {
            if !app.batch_star_marked() {
                app.toggle_star();
            }
            Action::None
        }
        None => Action::None,
    }
}

fn edited(changed: bool) -> Action {
    if changed {
        Action::Edited
    } else {
        Action::None
    }
}

/// Apply one key press, re-scanning only when the query text actually changed.
fn handle_key(app: &mut App, key: KeyEvent) -> Action {
    // Snapshot notice so only pre-existing notices are cleared on edit.
    let said_before = app.notice.clone();
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    // Sync before dispatch and again at the tail so palette state matches the field.
    app.sync_palette();
    // Exit dialog owns all keys (including `Ctrl+C`) so habitual presses cannot quit.
    if let Some(dialog) = app.exit {
        let (next, action) = match key.code {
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
            KeyCode::Left => (dialog.with(ExitAnswer::Leave), Action::None),
            KeyCode::Right => (dialog.with(ExitAnswer::Stay), Action::None),
            _ => (dialog, Action::None),
        };
        if app.exit.is_some() {
            app.exit = Some(next);
        }
        return action;
    }
    // Palette consumes nav/Tab/Enter; typing and `Esc` fall through to the field.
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
    if let Some(action) = panel_key(app, key) {
        return action;
    }
    // Active in-preview find bar (`Ctrl+F` while a preview is open) owns typing keys.
    if let Some(preview) = app.active_preview_mut()
        && preview.find_active
    {
        return match key.code {
            KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                preview.find_query.push(c);
                preview.recompute_find();
                Action::None
            }
            KeyCode::Backspace => {
                preview.find_query.pop();
                preview.recompute_find();
                Action::None
            }
            KeyCode::Char('u' | 'U' | 'w' | 'W') if ctrl && !alt => {
                preview.find_query.clear();
                preview.recompute_find();
                Action::None
            }
            KeyCode::Enter if shift => {
                preview.next_find(-1);
                Action::None
            }
            KeyCode::Enter | KeyCode::Down => {
                preview.next_find(1);
                Action::None
            }
            KeyCode::Up => {
                preview.next_find(-1);
                Action::None
            }
            KeyCode::Esc => {
                preview.find_active = false;
                Action::None
            }
            _ => Action::None,
        };
    }
    let shortcut = shortcut_of(key.code, key.modifiers);

    let action = match key.code {
        KeyCode::Esc => {
            // `Esc` order: panel -> palette -> optional `esc.clear` -> exit dialog.
            if app.has_notice() {
                app.close_notice();
                Action::None
            } else if app.commands.is_some() {
                // Close palette without removing `/`; suppress reopening on the tail sync.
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
        // `Ctrl+C` confirms exit in the TUI; `Ctrl+Shift+C` copies selection or folder.
        KeyCode::Char('c' | 'C') if ctrl && shift && !alt => {
            // If text in the query field is selected, copy that selection;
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
        KeyCode::Char('f' | 'F') if ctrl && !alt && app.active_preview_mut().is_some() => {
            if let Some(preview) = app.active_preview_mut() {
                preview.find_active = true;
                preview.recompute_find();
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
        // `Ctrl+O` opens in-session; `Enter` keeps the picker print-and-exit contract.
        KeyCode::Char('o' | 'O') if ctrl => Action::Run(LauncherAction::Open),
        KeyCode::Char('s' | 'S') if ctrl => Action::Run(LauncherAction::Settings),
        KeyCode::Char('v' | 'V') if ctrl => {
            if let Some(pasted) = app.runner.paste_text() {
                if app.settings.calc_enabled && pasted.contains('\n') {
                    let sanitized: Vec<String> = pasted
                        .split('\n')
                        .map(|line| {
                            let line = line.trim_end_matches('\r');
                            let lead_tabs = line.bytes().take_while(|&b| b == b'\t').count();
                            let mut expanded = "  ".repeat(lead_tabs);
                            expanded.push_str(&line[lead_tabs..]);
                            rgy_launcher::query::one_line("", &expanded)
                        })
                        .collect();
                    let joined = sanitized.join("\n");
                    let tab_langs = app.tabs.active_lang_order();
                    let decimal = rgy_launcher::DecimalSep::resolve(
                        app.settings.calc_decimal,
                        tab_langs,
                        app.lang,
                    );
                    let replaces_all =
                        app.input.is_empty() || app.selection() == Some((0, app.input_len()));
                    let keep_multiline = app.calc_sheet.is_some()
                        || (replaces_all
                            && rgy_launcher::evaluate_calc_sheet_with_context(
                                "", &joined, 0, decimal, tab_langs, app.lang,
                            )
                            .is_some());
                    if keep_multiline {
                        app.snapshot_field();
                        app.cut_selection();
                        for (i, line) in sanitized.iter().enumerate() {
                            if i > 0 {
                                let at = app.byte_of(app.caret);
                                app.input.insert(at, '\n');
                                app.caret += 1;
                            }
                            if !line.is_empty() {
                                let at = app.byte_of(app.caret);
                                app.input.insert_str(at, line);
                                app.caret += line.chars().count();
                            }
                        }
                        return Action::Edited;
                    }
                }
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
            if is_newline || (app.calc_sheet.is_some() && shift && !ctrl && !alt) {
                app.insert_newline();
                return Action::Edited;
            }
            // `Shift+Enter` opens folder when the terminal reports Shift (otherwise use `/folder`).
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
            if let Some(calc) = &app.calc_result
                && (app.results.is_empty()
                    || app.input.trim_start().starts_with('=')
                    || app.input.contains('\n'))
            {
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

        // Match user bindings before plain-key arms so `Ctrl+Backspace` etc. are not eaten.
        _ if shortcut.is_some() => bound(app, shortcut.expect("the arm matched")),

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
        // `Alt+W` is not in the launcher binding set and stays hardcoded to word deletion.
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

    // Caller re-searches once after draining queued keys.
    app.clamp_selection();

    // Clear stale notices on edit, preserving any notice written by this key itself.
    if action == Action::Edited && app.notice == said_before {
        app.close_notice();
    }

    app.sync_palette();

    action
}

/// Keep draining queued events so bursts coalesce into one search.
fn drain_goes_on(event: &term::Event) -> bool {
    matches!(event, term::Event::Key(_) | term::Event::Mouse(_))
}

/// Map a drain-ending event to its outer-loop outcome (resize -> `Repaint`).
fn outcome_of(event: &term::Event) -> Outcome {
    match event {
        term::Event::Resize(..) => Outcome::Repaint,
        term::Event::Key(_) | term::Event::Mouse(_) => Outcome::None,
    }
}

/// Run the interactive search. Enter prints the selected path to stdout after the screen is restored, so the result can be piped onward.
pub fn run(live: Live, root: String, indexed: usize) -> Result<(), String> {
    run_app(App::new(live, root, indexed))
}

/// Run the interactive search in `lang`.
pub fn run_with_lang(live: Live, root: String, indexed: usize, lang: Lang) -> Result<(), String> {
    let mut app = App::new(live, root, indexed);
    app.lang = lang;
    app.system_lang = lang;
    run_app(app)
}

/// Run the interactive search over a [`rgy_launcher::Source`].
pub fn run_with_source(source: Box<dyn rgy_launcher::Source>, root: String) -> Result<(), String> {
    run_app(App::with_source(source, root))
}

/// Run the interactive search over a source, in the language the launcher speaks.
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

/// Run over a source with `lang` and `theme` (`selected`/`border` are unused in TUI).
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

/// Run with a platform [`Runner`]; history is loaded before entering the alt screen so read errors print to the normal terminal.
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
    // Load stars before the first query so initial results are sorted with them.
    app.stars = app.runner.stars();
    // Re-query with persisted tabs from settings.json.
    app.search();
    app.queries = app.runner.queries();
    run_app(app)
}

fn run_app(mut app: App) -> Result<(), String> {
    // Enable UTF-8 console decoding before painting non-ASCII filenames.
    rgy_engine::console::init();

    // Reads `RGY_ADAPTER_VIEW` with fallback to `RGX_ADAPTER_VIEW`.
    rgy_engine::adapter_view::apply();

    let mut out = rgy_engine::console::stdout();
    let mut guard = Some(TerminalGuard::enter(&mut out, app.palette.bg)?);

    let mut chosen = None;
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

        // Drain queued keys into a single search so fast typing never piles up full scans.
        let mut edited = false;
        let mut outcome = Outcome::None;
        let mut block = true;
        loop {
            // Wait with a timeout when idle so background previews and resizes still repaint.
            let ready = if block {
                term::poll(term::TICK)
            } else {
                term::poll(std::time::Duration::ZERO)
            }
            .map_err(|e| format!("cannot poll the keyboard: {e}"))?;
            if !ready {
                if block {
                    let now =
                        term::size().map_err(|e| format!("cannot read the terminal size: {e}"))?;
                    if let Some(event) = term::resize_event(drawn, now) {
                        outcome = outcome_of(&event);
                        break;
                    }
                    if app.take_news() {
                        break;
                    }
                    continue;
                }
                break;
            }
            block = false;
            let event = term::read().map_err(|e| format!("cannot read the keyboard: {e}"))?;
            if !drain_goes_on(&event) {
                outcome = outcome_of(&event);
                break;
            }
            match event {
                // Ignore key-release events reported on Windows.
                term::Event::Key(key) if key.kind == KeyEventKind::Press => {
                    match handle_key(&mut app, key) {
                        Action::Quit => {
                            outcome = Outcome::Quit;
                            break;
                        }
                        Action::Run(action) => {
                            if app.run_action(action) {
                                outcome = Outcome::Chosen;
                                break;
                            }
                        }
                        Action::Choose => {
                            app.remember_query();
                            outcome = Outcome::Chosen;
                            break;
                        }
                        Action::Unknown => app.say_unknown(),
                        Action::Edited => edited = true,
                        Action::None | Action::Moved => {}
                    }
                }
                term::Event::Key(_) => {}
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
            Outcome::None | Outcome::Repaint => {}
        }
    }

    drop(guard);
    if let Some(path) = chosen {
        // Picker prints one path per line; skip paths containing line breaks.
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

/// Everything before the final path separator, or the whole path when it has none.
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

/// Shorten the user's home directory to `~`.
fn shorten_home(path: &str) -> String {
    match home_dir() {
        Some(home) => shorten_home_within(path, &home),
        None => path.to_string(),
    }
}

/// [`shorten_home`] against a known home prefix.
fn shorten_home_within(path: &str, home: &str) -> String {
    // Trim both separators so Unix `/` and Windows `\` homes shorten alike.
    let home = home.trim_end_matches(['\\', '/']);
    if home.is_empty() {
        return path.to_string();
    }
    if path == home {
        return "~".to_string();
    }
    // Strip only at a separator boundary, so `C:\Users\me` never eats into `C:\Users\meta` -- and `/home/me` never eats into `/home/meta`.
    match path.strip_prefix(home) {
        Some(rest) if rest.starts_with('\\') || rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// The profile directory as a path prefix (`C:\Users\me`), if one is known.
fn home_dir() -> Option<String> {
    fn resolve() -> Option<String> {
        // `USERPROFILE` is the Windows home; `HOME` covers anything that sets it instead.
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

fn style_run(run: &str, matched: bool, palette: &Palette) -> String {
    if matched {
        run.with(palette.matched).to_string()
    } else {
        run.with(palette.ink).to_string()
    }
}

/// Display cell width: East Asian Wide/Fullwidth = 2, combining = 0, Ambiguous = 1 (rules and sparklines use `─` and `▁`..`█`, which layout treats as 1 cell).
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

fn cells(s: &str) -> usize {
    s.chars().map(cell_width).sum()
}

/// East Asian Wide / Fullwidth ranges (2 display cells).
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

/// Non-spacing combining marks (0 cells); unlisted scripts count as 1 cell.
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

/// Cell-aware word wrap; splits individual words longer than `width` on char boundaries.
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

/// Half-open char-offset range for one wrapped input row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Band {
    start: usize,
    len: usize,
}

impl Band {
    fn end(&self) -> usize {
        self.start + self.len
    }
}

/// Word-wrap `chars` into bands of at most `width` display cells (CJK = 2, combining = 0).
fn wrap_cells(chars: &[char], width: usize) -> Vec<Band> {
    let width = width.max(1);
    let len = chars.len();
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
            // Keep zero-width combining marks attached to their base character on the same row.
            if (cells == 0 && end > start) || used + cells <= width {
                used += cells;
                end += 1;
            } else {
                break;
            }
        }
        // Always take at least one char so wrapping makes forward progress.
        if !hard_nl && end == start {
            end = start + 1;
        }
        let tiled = end;
        if !hard_nl && end < len {
            // Prefer breaking after the last space inside the row (unless only a leading space fits).
            if let Some(space) = chars[start..end - 1].iter().rposition(|c| *c == ' ') {
                end = (start + space + 1).min(end);
            }
        }
        // Hold back the last char (and its combining marks) on non-final rows for the caret bar.
        if !hard_nl && tiled < len {
            let mut held: usize = chars[start..end].iter().map(|c| cell_width(*c)).sum();
            while end > start + 1 && held > width.saturating_sub(1) {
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

/// Wrapped row index containing `caret`.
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

/// Centered dialog painted over existing frame rows.
struct ExitBox {
    top: usize,
    lines: Vec<String>,
}

/// Paint `box_` over `rows` starting at `top`, clipping to `height`.
fn overlay(mut rows: Vec<String>, height: usize, top: usize, box_: Vec<String>) -> Vec<String> {
    for (offset, line) in box_.into_iter().enumerate() {
        if let Some(row) = rows.get_mut(top + offset) {
            *row = line;
        }
    }
    rows.truncate(height);
    rows
}

/// Byte offset where `s` stops fitting in `width` cells (char boundary).
fn cut_at_cells(s: &str, width: usize) -> usize {
    let mut used = 0usize;
    for (i, c) in s.char_indices() {
        let w = cell_width(c);
        if used + w > width {
            return if i == 0 { c.len_utf8() } else { i };
        }
        used += w;
    }
    s.len()
}

/// The tail of `s` that fills at most `width` cells, cut on a character boundary.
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

/// Elide to `width` cells keeping the start (source lines, prefixes).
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

/// Elide to `width` cells keeping the tail (paths).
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

/// Visible display-cell width ignoring ANSI escape sequences.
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

/// Clip a styled string to `width` visible cells while keeping ANSI escapes;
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

    /// Manual timing check; gated benchmarks live in `engine/examples/name_bench` and `benchmark/`.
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

    /// The same four entries the old zen fixture had, as the two DFS [`Listing`]s `name_index::Index::build` wants.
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
        let mut app = App::new(live, "C:\\".to_string(), indexed);
        app.app.set_settings_category(SettingsCategory::All);
        app
    }

    fn app_with(input: &str) -> App {
        let mut app = app_new();
        app.input = input.to_string();
        app.caret = app.input_len();
        app.search();
        app
    }

    fn a_file_to_preview(name: &str, text: &str) -> String {
        let path = std::env::temp_dir().join(format!(
            "rgy-search-ui-preview-{name}-{}",
            std::process::id()
        ));
        std::fs::write(&path, text).expect("the test's file is written");
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn the_preview_arrives_after_the_panel_said_it_was_being_read() {
        let path = a_file_to_preview("arrives", "a line of the file\n");
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.start_preview(&path, 0);

        let notice = app.notice.clone().expect("the panel is there");
        assert!(
            notice.lines.iter().any(|line| line.contains("reading")),
            "the panel says it is reading: {notice:?}"
        );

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

    #[test]
    fn the_preview_does_not_replace_a_panel_opened_meanwhile() {
        let path = a_file_to_preview("meanwhile", "another line\n");
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.start_preview(&path, 0);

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

    /// Terminal size for the drawing tests: wide enough for a full result row, tall enough that the list has rows to leave alone.
    const FRAME: (u16, u16) = (100, 20);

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

    /// `MoveTo(0, 1)` is `\x1b[2;1H` (prompt row below header row 0).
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

    /// Windows emits key releases; stopping the drain on release breaks burst coalescing.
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
        assert!(!drain_goes_on(&event), "a resize ends the drain of keys");
        assert_eq!(
            outcome_of(&term::Event::Key(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::NONE
            ))),
            Outcome::None
        );
    }

    /// Regression: bracketed paste `\r` must arrive as text (normalised to space), not Enter.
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

        let cut = shown(wide, 3);
        assert!(
            cut.chars().all(|c| c == '\u{4e00}' || c == '…'),
            "the cut is whole characters: {cut:?}"
        );
        assert_eq!(cells(&cut), 3, "and the row is still the width");
    }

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
        // `mr` scatters through both `.rs` names; the tighter span in the shorter name is what decides the order.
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

    /// Calls `Palette::resolved` directly so both branches are pinned regardless of host env.
    #[test]
    fn midnight_is_the_palette_the_interface_was_drawn_in() {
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
        // `dim` lifted to meet contrast gate (2026-12-15).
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

        // Non-truecolor terminals must fall back to ANSI-16 with no RGB leaks.
        let ansi = Palette::resolved(Theme::MIDNIGHT, false);
        assert_eq!(ansi.bg, Color::Black);
        assert_eq!(ansi.ink, Color::White);
        assert_eq!(ansi.dim, Color::DarkGrey);
        assert_eq!(ansi.accent, Color::Blue);
        assert_eq!(ansi.matched, Color::Yellow);
        assert_eq!(ansi.good, Color::Green);
    }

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
        assert!(said.contains("38;2;40;40;42"), "{said:?}");
        assert!(
            !said.contains("38;2;255;255;255"),
            "the default's ink is in the light frame: {said:?}"
        );
    }

    /// Regression (2026-11-04): `NO_COLOR=1` broke colour tests when read at emit time.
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

    /// CachyOS 971,675-entry measurement: 20,000 hits cost 1,255 ms per keystroke.
    #[test]
    fn a_keystroke_asks_for_the_screens_the_arrows_can_page() {
        let recorder = Recorder::default();
        let mut app = App::with_source(Box::new(recorder.clone()), "/tmp".to_string());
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
        assert_eq!(limits[0], PAGE_WINDOW, "the first question: {limits:?}");
    }

    #[test]
    fn the_answer_is_more_than_one_page_and_still_finite() {
        let mut app = app_new();
        let _ = frame(&mut app, 100, 30);
        assert_eq!(app.page, 26);
        assert_eq!(app.request_limit(), 26 * PAGE_WINDOW);
    }

    /// The footer figures are window percentiles, not a sum.
    #[test]
    fn the_percentiles_exclude_the_cold_first_sample() {
        let mut app = app_new();
        for _ in 0..10 {
            app.meter.record(1_000);
        }
        app.meter.record(300_000);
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

        // Delete forward: past the end is a no-op, at the start it removes the character under the caret.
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

    /// Covers both `Ctrl+Backspace` encodings: Windows console and POSIX `0x08` (`Ctrl+h`).
    #[test]
    fn the_control_deletions_take_words() {
        let mut app = app_new();
        for c in "one two three".chars() {
            app.insert(c);
        }
        let console = KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, console), Action::Edited);
        assert_eq!(app.input, "one two ", "the word before the caret is gone");

        let mut app = app_new();
        for c in "one two three".chars() {
            app.insert(c);
        }
        let terminal = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, terminal), Action::Edited);
        assert_eq!(app.input, "one two ", "the same word is gone");

        let mut app = app_new();
        for c in "one two three".chars() {
            app.insert(c);
        }
        app.caret = 0;
        let forward = KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, forward), Action::Edited);
        assert_eq!(app.input, " two three", "the word after the caret is gone");
        assert_eq!(app.caret, 0, "the caret stays where it is");

        let mut app = app_new();
        app.insert('a');
        let forward = KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, forward), Action::None);
        assert_eq!(app.input, "a", "nothing was deleted");
    }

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

    #[test]
    fn the_default_bindings_are_what_the_terminal_has_always_done() {
        let mut app = app_with("one two three");
        let key = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the word before the caret is gone");

        let mut app = app_with("one two three");
        let key = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the same word is gone");

        let mut app = app_with("one two three");
        let key = KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the same word is gone");

        let mut app = app_with("one two three");
        app.caret = 0;
        let key = KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, " two three", "the word after the caret is gone");

        let mut app = app_with("one two three");
        let key = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "", "the field is empty");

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

    #[test]
    fn a_rebound_shortcut_does_what_the_file_says() {
        let mut app = app_with("one two three");
        app.settings
            .bindings
            .bind(Shortcut::CtrlU, Binding::DeleteWord);
        let key = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the word is gone, not the field");

        let mut app = app_with("one two three");
        app.settings.bindings.unbind(Shortcut::CtrlW);
        let key = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::None);
        assert_eq!(app.input, "one two three", "the field is as it was");
    }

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
        assert_eq!(
            shortcut_of(KeyCode::Char('h'), KeyModifiers::CONTROL),
            Some(Shortcut::CtrlBackspace)
        );
        assert_eq!(
            shortcut_of(KeyCode::Backspace, KeyModifiers::CONTROL),
            Some(Shortcut::CtrlBackspace)
        );
        assert_eq!(shortcut_of(KeyCode::Char('c'), KeyModifiers::CONTROL), None);
        assert_eq!(shortcut_of(KeyCode::Char('w'), KeyModifiers::NONE), None);
    }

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

    /// Ensures parity with GUI shortcuts (previously `Ctrl+D` was missing in TUI).
    #[test]
    fn the_terminal_names_every_shortcut_the_window_names() {
        let ctrl = KeyModifiers::CONTROL;
        let both = KeyModifiers::CONTROL.union(KeyModifiers::ALT);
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

    /// Verifies raw POSIX `0x04` decodes as `Ctrl+D`.
    #[test]
    fn the_star_key_is_the_byte_a_terminal_sends() {
        let decoded = term::decode(b"\x04", false);
        let term::Decoded::Key(key, 1) = decoded else {
            panic!("0x04 is one key: {decoded:?}");
        };
        assert_eq!(key.code, KeyCode::Char('d'));
        assert_eq!(key.modifiers, KeyModifiers::CONTROL);
        assert_eq!(shortcut_of(key.code, key.modifiers), Some(Shortcut::CtrlD));
        let held = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(
            handle_key(&mut app_with("maintenance"), held),
            Action::None,
            "the star neither edits nor asks the daemon again"
        );
    }

    #[test]
    fn the_star_key_stars_in_the_terminal_too() {
        let mut app = app_with("maintenance");
        assert!(!app.results.is_empty(), "the fixture has a row to star");
        let starred = app.results[app.selected].clone();
        let key = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::None);
        assert!(
            app.stars.contains(&starred),
            "the row is starred: {starred}"
        );
        assert_eq!(handle_key(&mut app, key), Action::None);
        assert!(!app.stars.contains(&starred), "and the star is gone");
    }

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

        let next = KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, next), Action::Edited);
        assert_eq!(app.tabs.active(), 1, "the next tab is the active one");
        assert_eq!(app.caret, 4, "and the caret did not move");
        let previous = KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, previous), Action::Edited);
        assert_eq!(app.tabs.active(), 0, "and back again");
        assert_eq!(app.caret, 4, "the caret is still where the word left it");

        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Right, words)),
            Action::Moved
        );
        assert_eq!(app.caret, 7, "the caret is at the end of the word");
    }

    #[test]
    fn alt_w_is_the_word_deletion_it_has_always_been() {
        let mut app = app_with("one two three");
        let key = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::ALT);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the word before the caret is gone");

        let mut app = app_with("one two three");
        app.settings.bindings.unbind(Shortcut::CtrlW);
        let key = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::ALT);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "one two ", "the word is still gone");
    }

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

    #[test]
    fn home_collapses_to_a_tilde_on_unix_too() {
        let home = "/home/dana";
        assert_eq!(shorten_home_within(home, home), "~");
        assert_eq!(
            shorten_home_within("/home/dana/Documents/notes.txt", home),
            "~/Documents/notes.txt"
        );
        assert_eq!(
            shorten_home_within("/home/dana2/Notes", home),
            "/home/dana2/Notes"
        );
        assert_eq!(
            shorten_home_within("/var/log/syslog", home),
            "/var/log/syslog"
        );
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
        assert!(visible.ends_with("3.5 ms"), "{visible:?}");
    }

    #[test]
    fn a_long_query_wraps_onto_a_second_row_and_keeps_its_head() {
        let mut app = app_new();
        for _ in 0..40 {
            app.insert('x');
        }
        let rows = app.field_rows(30, "", 4);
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
        for row in &rows {
            let text: usize = chars[row.start..row.end()]
                .iter()
                .map(|c| cell_width(*c))
                .sum();
            assert_eq!(text, 4, "a row of two ideographs is four cells");
        }
        let chars: Vec<char> = "e\u{0301}e\u{0301}e\u{0301}".chars().collect();
        let rows = wrap_cells(&chars, 2);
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

    #[test]
    fn the_wrap_breaks_at_a_word_and_splits_only_a_word_that_is_too_long() {
        let chars: Vec<char> = "alpha beta gamma".chars().collect();
        let rows = wrap_cells(&chars, 9);
        assert_eq!(
            rows,
            vec![
                Band { start: 0, len: 6 },
                Band { start: 6, len: 5 },
                Band { start: 11, len: 5 },
            ]
        );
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
        assert_eq!(wrap_cells(&[], 10), vec![Band { start: 0, len: 0 }]);
    }

    #[test]
    fn the_caret_is_on_the_row_the_wrap_puts_it_on_and_the_field_scrolls_down() {
        let mut app = app_new();
        for _ in 0..60 {
            app.insert('x');
        }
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

        let rows = app.field_rows(15, "", 4);
        assert_eq!(rows.len(), 4);
        let last = strip_ansi(rows.last().expect("a row"));
        assert!(
            last.ends_with('▌'),
            "the caret is drawn on the last row: {last:?}"
        );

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

        let rows = app.field_rows(15, "", 60);
        assert_eq!(rows.len(), wrapped.len(), "every row is drawn when it fits");
        let rows = app.field_rows(15, "", 6);
        assert_eq!(
            rows.len(),
            wrapped.len().min(6),
            "and never more than the box"
        );
    }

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

        // At width 60 (57 text cells), this wraps onto two rows.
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
        assert_eq!(
            body.len() - rule - 2,
            app.page,
            "and the rows between the rule and the footer are the list's room"
        );
        assert!(body.iter().all(|t| display_width(t) <= 60), "{body:?}");
    }

    #[test]
    fn a_short_query_draws_the_same_one_row_as_before() {
        let app = app_with("ext:rs");
        let rows = app.field_rows(60, &"3.5 ms".with(app.palette.good).to_string(), 5);
        assert_eq!(rows.len(), 1, "one row, as before");
        let line = &rows[0];
        assert_eq!(display_width(line), 60, "the row is the terminal's width");
        let visible = strip_ansi(line);
        let expected = format!("❯ ext:rs\u{258c}{}3.5 ms", " ".repeat(45));
        assert_eq!(
            visible,
            expected,
            "the prompt, the caret, the query and the timing flush right: {visible:?} width {}",
            display_width(&expected)
        );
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

    #[test]
    fn the_field_grows_to_a_quarter_of_the_frame() {
        assert_eq!(App::field_box(MIN_HEIGHT), 2);
        assert_eq!(App::field_box(20), 5);
        assert_eq!(App::field_box(40), 10);
        assert_eq!(App::field_box(3), 1);
        assert_eq!(App::field_box(1), 1);
    }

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

        app.caret = 2;
        app.clear_selection();
        app.extend_right();
        assert_eq!(app.selected().as_deref(), Some("v"));

        app.insert('x');
        assert_eq!(app.input, "inxoice");
        assert_eq!(app.selected(), None);
    }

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
        assert!(
            rows.iter().all(|row| display_width(row) <= 30),
            "and never more than the width"
        );
        let total: usize = rows
            .iter()
            .flat_map(|row| strip_ansi(row).chars().collect::<Vec<_>>())
            .filter(|c| *c == 'x')
            .count();
        assert_eq!(total, 40, "every character of the query is drawn: {total}");
    }

    /// Parse rendered CSI frames into `(row, visible_text)` pairs.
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

    /// Fresh single-frame screen snapshot (unlike [`frame`], which returns only the diff).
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

    /// Accumulates diff frames to inspect what stays on screen.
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

    #[test]
    fn the_footer_keeps_the_number_when_the_prose_no_longer_fits() {
        let mut app = app_with("maintenance");
        // Reset meter so timings width does not depend on host speed.
        app.meter = LatencyMeter::new();
        app.meter.record(5);
        app.meter.record(5);
        let wide = strip_ansi(&app.footer_line(120));
        assert!(wide.contains("result"), "{wide}");
        assert!(wide.contains("p50"), "{wide}");

        let narrow = strip_ansi(&app.footer_line(60));
        assert!(narrow.contains("result"), "{narrow}");
        assert!(narrow.contains("p50"), "{narrow}");

        let tight = strip_ansi(&app.footer_line(50));
        assert!(tight.contains("result"), "{tight}");
        assert!(!tight.contains('▁'), "the chart is gone: {tight}");
    }

    #[test]
    fn the_count_survives_statistics_too_wide_to_fit() {
        let mut app = app_with("maintenance");
        app.meter = LatencyMeter::new();
        app.meter.record(999_999);
        app.meter.record(999_999);
        let footer = strip_ansi(&app.footer_line(50));
        assert!(footer.contains("result"), "{footer}");
    }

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

    #[test]
    fn the_footer_says_the_count_and_the_layer() {
        let app = app_with("main");
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("result"), "{footer}");
        assert!(footer.contains("names"), "{footer}");

        let mut app = App::with_source(Box::new(Recorder::answering_content()), "/".to_string());
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("content"), "{footer}");
    }

    #[test]
    fn the_footer_says_the_count_in_its_own_number() {
        let mut app = App::with_source(Box::new(Recorder::answering_one()), "/".to_string());
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("1 result"), "{footer}");
        assert!(!footer.contains("1 results"), "{footer}");
    }

    /// Mock runner whose daemon start completes on demand via a channel.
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

        assert!(app.take_news(), "the news is taken");
        let notice = app.notice.clone().expect("the panel is still there");
        assert!(
            notice.lines.join("\n").contains("the daemon is up"),
            "the panel carries the machine's word: {notice:?}"
        );
    }

    #[test]
    fn the_daemons_word_does_not_replace_a_panel_opened_meanwhile() {
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.runner = Box::new(DaemonStarter::starting("the daemon is up"));
        assert!(!app.run_action(LauncherAction::StartDaemon));

        let other = Notice::outcome("the keys", "a line of its own".to_string());
        app.notice = Some(other.clone());

        assert!(!app.take_news(), "nothing is taken for a panel it is not");
        assert_eq!(app.notice, Some(other), "the panel the user opened stays");
    }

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

    #[test]
    fn the_browse_view_says_the_search_and_not_a_count() {
        let app = app_with("");
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("type to search"), "{footer}");
        // X2: the empty field teaches the command bar and the palette.
        assert!(footer.contains("/ commands"), "{footer}");
        assert!(footer.contains("F1 keys"), "{footer}");
        assert!(!footer.contains("result"), "{footer}");
    }

    #[test]
    fn a_directory_listing_is_read_off_the_drawing_thread() {
        let dir = std::env::temp_dir().join(format!("rgy-tui-browse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("alpha-dir")).expect("dir");
        std::fs::write(dir.join("alpha.txt"), "x").expect("file");
        std::fs::write(dir.join("beta.txt"), "y").expect("file");
        let dir = crate::Temp(dir);
        let mut app = app_with("");
        let mut input = dir.to_string_lossy().into_owned();
        if !input.ends_with(['/', '\\']) {
            input.push(std::path::MAIN_SEPARATOR);
        }
        input.push_str("alpha");
        app.input = input;
        app.caret = app.input_len();
        app.search();
        // `search` returned without blocking; the rows arrive through `take_news`.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.results.len() != 2 {
            app.take_news();
            assert!(
                std::time::Instant::now() < deadline,
                "the listing never landed: {:?}",
                app.results
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let names: Vec<&str> = app.results.iter().map(|s| name_of(s)).collect();
        assert_eq!(names, ["alpha-dir", "alpha.txt"]);

        // A listing that answers a question the user left is dropped.
        app.browse_seq = app.browse_seq.wrapping_add(1);
        app.input = "main".to_string();
        app.search();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let before = app.results.clone();
        app.take_news();
        assert_eq!(
            app.results, before,
            "a stale listing does not overwrite the rows"
        );
    }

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

    #[test]
    fn the_footer_says_the_daemon_carries_a_pack_store() {
        let mut app = App::with_source(Box::new(Recorder::with_pack_store()), "/".to_string());
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        let footer = strip_ansi(&app.footer_line(100));
        assert!(footer.contains("TV"), "{footer}");
    }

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
        // Asserted on accumulated `Screen` (not diff output) to catch stale leftover rows.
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
    }

    #[test]
    fn an_empty_box_says_there_is_nothing_typed_yet() {
        for (lang, said) in [
            (Lang::English, "type to search"),
            (Lang::Portuguese, "escreva para procurar"),
        ] {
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
        let text = strip_ansi(&cell);
        assert!(text.contains("maintenance.rs"), "{text}");
        assert!(text.contains("/src"), "{text}");
    }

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

    /// Test `Source` capturing queries, limits, and stars sent by `App`.
    #[derive(Clone, Default)]
    struct Recorder {
        queries: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
        limits: std::rc::Rc<std::cell::RefCell<Vec<usize>>>,
        indexed: std::rc::Rc<std::cell::Cell<Option<usize>>>,
        layer: std::rc::Rc<std::cell::Cell<Option<Layer>>>,
        hits: usize,
        partial: bool,
        backend: std::rc::Rc<std::cell::Cell<Option<ContentBackend>>>,
        pack_store: std::rc::Rc<std::cell::Cell<bool>>,
        warnings: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
        stars: std::rc::Rc<std::cell::RefCell<Vec<Vec<String>>>>,
        refreshes: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl Recorder {
        fn asked(&self) -> Vec<String> {
            self.queries.borrow().clone()
        }

        fn limits(&self) -> Vec<usize> {
            self.limits.borrow().clone()
        }

        fn with_count(count: usize) -> Self {
            Recorder {
                indexed: std::rc::Rc::new(std::cell::Cell::new(Some(count))),
                ..Recorder::default()
            }
        }

        fn answering_content() -> Self {
            Recorder {
                layer: std::rc::Rc::new(std::cell::Cell::new(Some(Layer::Content))),
                ..Recorder::default()
            }
        }

        fn answering_one() -> Self {
            Recorder {
                hits: 1,
                ..Recorder::default()
            }
        }

        fn content_from(backend: ContentBackend) -> Self {
            Recorder {
                layer: std::rc::Rc::new(std::cell::Cell::new(Some(Layer::Content))),
                backend: std::rc::Rc::new(std::cell::Cell::new(Some(backend))),
                ..Recorder::default()
            }
        }

        fn with_pack_store() -> Self {
            Recorder {
                layer: std::rc::Rc::new(std::cell::Cell::new(Some(Layer::Content))),
                backend: std::rc::Rc::new(std::cell::Cell::new(Some(ContentBackend::Daemon))),
                pack_store: std::rc::Rc::new(std::cell::Cell::new(true)),
                ..Recorder::default()
            }
        }

        fn warning(words: &str) -> Self {
            Recorder {
                warnings: std::rc::Rc::new(std::cell::RefCell::new(vec![words.to_string()])),
                ..Recorder::default()
            }
        }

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

        fn refresh(&mut self) {
            self.refreshes.set(self.refreshes.get() + 1);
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

    fn header_row(screen: &Screen) -> String {
        screen
            .rows()
            .into_iter()
            .find(|(row, _)| *row == 1)
            .map(|(_, text)| text)
            .expect("the header is the first row")
    }

    #[test]
    fn the_launchers_terminal_face_says_the_launchers_name() {
        let mut app = App::with_source(Box::new(Recorder::default()), "C:\\".to_string());
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 100, 10));
        let header = header_row(&screen);
        assert!(header.contains("rgxy"), "{header}");
        assert!(!header.contains("zen-rs"), "{header}");

        let mut app = app_new();
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 100, 10));
        let header = header_row(&screen);
        assert!(header.contains("zen-rs"), "{header}");
        assert!(!header.contains("rgxy"), "{header}");
    }

    #[test]
    fn the_header_says_the_count_the_source_gives() {
        let mut app = App::with_source(Box::new(Recorder::with_count(1226)), "C:\\".to_string());
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 100, 10));
        let header = header_row(&screen);
        assert!(header.contains("1,226 files and folders"), "{header}");

        app.lang = Lang::Portuguese;
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 100, 10));
        let header = header_row(&screen);
        assert!(header.contains("1.226 ficheiros e pastas"), "{header}");
    }

    #[test]
    fn a_source_that_cannot_say_does_not_say_zero() {
        let mut app = App::with_source(Box::new(Recorder::default()), "C:\\".to_string());
        let mut screen = Screen::default();
        screen.apply(&frame(&mut app, 100, 10));
        let header = header_row(&screen);
        assert!(header.contains("count not known"), "{header}");
        assert!(!header.contains("0 files and folders"), "{header}");
    }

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

        source.indexed.set(Some(1226));
        app.search();
        screen.apply(&frame(&mut app, 100, 10));
        assert!(
            header_row(&screen).contains("1,226 files and folders"),
            "{}",
            header_row(&screen)
        );
    }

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

        let mut app = app_new();
        for ch in "folder".chars() {
            app.insert(ch);
        }
        assert!(!app.is_command());
        assert_eq!(app.command(), None);
    }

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

    /// Plain Enter and Ctrl+Enter choose by default while Shift+Enter expands the multiline field; each alternative `NewlineKey` mode routes cleanly.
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

        // NewlineKey::Enter: Enter inserts newline, Ctrl+Enter chooses, Shift+Enter opens folder.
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

    /// On a legacy POSIX terminal Shift+Enter is the same carriage return as Enter, and the decoder says so: plain Enter, no Shift.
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

    #[test]
    fn control_c_asks_before_the_terminal_goes_away() {
        let mut app = app_new();
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, ctrl_c), Action::None);
        assert!(app.exit.is_some(), "the key asks, it does not leave");
        assert_eq!(handle_key(&mut app, ctrl_c), Action::None);
        assert!(app.exit.is_some(), "Ctrl+C inside the box is swallowed");
    }

    // --- the command palette ---------------------------------------------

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
        for (alias, action) in PALETTE_ALIASES {
            assert!(
                rgy_launcher::COMMANDS.iter().any(|c| c.action == *action),
                "the alias /{alias} names an action no command has"
            );
        }
    }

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
        assert_eq!(app.commands.as_ref().map(|c| c.selected), Some(0));
        assert_eq!(app.palette_highlight().map(|row| row.name), Some("open"));
    }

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
            vec![
                "copy",
                "config",
                "copy-name",
                "copy-folder",
                "copy-content",
                "copy-tab",
                "copy-chunk"
            ],
            "the list is what matches"
        );
        assert!(app.commands.is_some(), "a filtered list is still open");
    }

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
        handle_key(&mut app, up);
        handle_key(&mut app, up);
        assert_eq!(app.palette_highlight().map(|row| row.name), Some("open"));
    }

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
        assert_eq!(app.commands.as_ref().map(|c| c.selected), Some(0));
    }

    #[test]
    fn enter_runs_the_highlighted_command_and_closes_the_palette() {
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
            let notice = app.notice.as_ref().expect("the settings answer");
            let title = Text::for_lang(app.lang).terminal_settings;
            assert!(notice.title.contains(title), "{notice:?}");
        }
    }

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

    #[test]
    fn a_slash_in_the_middle_of_the_field_is_not_the_palette() {
        let mut app = app_with("sr");
        let slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, slash), Action::Edited);
        assert_eq!(app.input, "sr/", "the slash went into the field");
        assert!(app.commands.is_none(), "it is not a command line");
    }

    /// I11: Ctrl+Home and Ctrl+End reach the ends of the list, where Home and End alone are the caret's.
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

    #[test]
    fn control_c_opens_the_box_and_does_not_end_the_session() {
        let mut app = app_with("main");
        assert_eq!(handle_key(&mut app, ctrl_c()), Action::None);
        assert!(app.exit.is_some());
        assert_eq!(app.input, "main");
    }

    #[test]
    fn a_double_escape_opens_the_box_and_a_single_one_does_not_leave() {
        let mut app = app_with("main");
        assert_eq!(handle_key(&mut app, esc()), Action::None);
        assert!(app.exit.is_none(), "one Esc does not open the box yet");
        assert_eq!(handle_key(&mut app, esc()), Action::None);
        assert!(app.exit.is_some(), "the second Esc asks");
        assert_eq!(app.input, "main", "the field was not touched");
    }

    #[test]
    fn escape_in_the_box_keeps_the_session() {
        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        assert!(app.exit.is_some());
        assert_eq!(handle_key(&mut app, esc()), Action::None);
        assert!(app.exit.is_none(), "the box is closed");
        let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "mainx");
    }

    #[test]
    fn only_the_leave_answer_ends_the_session() {
        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        assert_eq!(handle_key(&mut app, enter()), Action::None);
        assert!(app.exit.is_none(), "Enter took the lit answer");
        assert_eq!(app.input, "main", "and the session is still here");

        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        let n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, n), Action::None);
        assert!(app.exit.is_none());

        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, right), Action::None);
        assert_eq!(handle_key(&mut app, enter()), Action::None);
        assert!(app.exit.is_none());

        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        let left = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, left), Action::None);
        assert_eq!(handle_key(&mut app, enter()), Action::Quit);
        assert!(app.exit.is_none(), "the box is gone with the session");

        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        let y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, y), Action::Quit);
        assert!(app.exit.is_none());
    }

    #[test]
    fn the_box_fits_the_smallest_terminal_and_a_tiny_one_does_not_panic() {
        let mut app = app_with("main");
        handle_key(&mut app, ctrl_c());
        assert!(app.exit.is_some());
        let rows = frame(&mut app, MIN_WIDTH as u16, MIN_HEIGHT as u16);
        let text = rows.iter().map(|(_, t)| t.as_str()).collect::<String>();
        let hint = Text::for_lang(app.lang).notice_quit_hint;
        assert!(text.contains(hint), "the box is not whole: {text}");
        assert!(text.contains("┌"), "the box has a top edge: {text}");
        assert!(text.contains("leave"), "the answers are in it: {text}");
        for (w, h) in [(MIN_WIDTH as u16, MIN_HEIGHT as u16), (50, 12), (200, 60)] {
            let rendered = frame(&mut app, w, h);
            for (_, line) in &rendered {
                assert!(
                    display_width(line) <= w as usize,
                    "a row of the box is wider than {w}: {line:?}"
                );
            }
        }
        for (w, h) in [(1u16, 1u16), (10, 3), (39, 7)] {
            let _ = frame(&mut app, w, h);
        }
        assert!(app.exit.is_some(), "every frame was a draw, not a decision");
    }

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

    #[test]
    fn the_terminal_menu_does_not_offer_the_key_that_quits() {
        let mut app = app_new();
        assert!(!app.run_action(LauncherAction::Menu));

        let notice = app.notice.as_ref().expect("the notice is there");
        let text = notice.lines.join("\n");
        assert!(text.contains("/copy"), "{text}");
        let copy = text
            .lines()
            .find(|line| line.contains("/copy"))
            .expect("the copy is a row");
        assert!(!copy.contains("Ctrl+C"), "{copy}");
        assert!(text.contains("Ctrl+C"), "{text}");
    }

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

    /// In POSIX raw mode Shift+Enter is indistinguishable from Enter, so menu lists `/folder`.
    #[test]
    fn the_terminal_menu_does_not_advertise_enter_modifiers() {
        let mut app = app_new();
        assert!(!app.run_action(LauncherAction::Menu));
        let notice = app.notice.as_ref().expect("the notice is there");
        let text = notice.lines.join("\n");
        assert!(!text.contains("Ctrl+Enter"), "{text}");
        assert!(!text.contains("Shift+Enter"), "{text}");
        assert!(text.contains("/folder"), "{text}");
    }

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
            assert!(text.contains(&format!("/{}", command.name)), "{text}");
        }
        assert!(text.contains("Ctrl+P"), "{text}");
    }

    /// Regression: longest command name previously collided with the shortcut column.
    #[test]
    fn the_menu_rows_have_a_space_between_the_command_and_its_key() {
        let mut app = app_new();
        assert!(!app.run_action(LauncherAction::Menu));

        let notice = app.notice.as_ref().expect("the notice is there");
        assert!(notice.lines.len() > rgy_launcher::COMMANDS.len());
        let commands = notice
            .lines
            .iter()
            .skip_while(|line| !line.starts_with('/'));
        for (line, command) in commands
            .take(rgy_launcher::COMMANDS.len())
            .zip(rgy_launcher::COMMANDS.iter())
        {
            let name = format!("/{}", command.name);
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

    #[test]
    fn the_legend_lists_the_field_s_keys() {
        let mut app = app_new();
        assert!(!app.run_action(LauncherAction::Menu));

        let notice = app.notice.as_ref().expect("the notice is there");
        let text = notice.lines.join("\n");
        assert!(text.contains("← → Home End"), "{text}");
        assert!(text.contains("Tab"), "{text}");
        assert!(text.contains("Ctrl+C"), "{text}");
        assert!(text.contains("Ctrl+W"), "{text}");
        assert!(text.contains("deletes the word before the caret"), "{text}");
        assert!(text.contains("the query used before this one"), "{text}");
        // The model's key map is the legend's (X3): keys that were the window's alone are named here too.
        assert!(text.contains("Ctrl+Space / Shift+↑ ↓"), "{text}");
        assert!(text.contains("Ctrl+X"), "{text}");
        assert!(text.contains("Ctrl++ / - / 0"), "{text}");
        assert!(text.contains("asks whether to leave the session"), "{text}");
    }

    #[test]
    fn the_in_process_search_answers_in_the_name_layer() {
        let mut app = app_new();
        app.layer = Some(Layer::Content);
        app.input = "main".to_string();
        app.caret = app.input_len();
        app.search();
        assert_eq!(app.layer, Some(Layer::Names), "the layer is this answer's");
    }

    #[test]
    fn the_menu_opens_with_no_result_selected() {
        let mut app = app_with("zzzz");
        assert!(app.results.is_empty());
        assert!(!app.run_action(LauncherAction::Menu));
        let notice = app.notice.as_ref().expect("the menu is there");
        assert_eq!(notice.title, Text::for_lang(Lang::English).notice_keys);
        assert!(notice.lines.join("\n").contains("/copy"));

        let mut app = app_with("zzzz");
        app.lang = Lang::Portuguese;
        assert!(!app.run_action(LauncherAction::Menu));
        let notice = app.notice.as_ref().expect("the menu is there");
        assert_eq!(notice.title, Text::for_lang(Lang::Portuguese).notice_keys);
    }

    #[test]
    fn the_preview_command_shows_the_head_of_the_file() {
        let path =
            std::env::temp_dir().join(format!("rgy-search-ui-notes-{}.txt", std::process::id()));
        std::fs::write(&path, "first line\nsecond line\n").expect("the file is written");
        let mut app = app_new();
        app.results = vec![path.to_string_lossy().into_owned()];
        assert!(!app.run_action(LauncherAction::Preview));

        let reading = app.notice.as_ref().expect("the notice is there");
        assert!(reading.lines.join("\n").contains("reading"), "{reading:?}");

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

    #[test]
    fn the_terminal_preview_carries_the_details_line() {
        let path =
            std::env::temp_dir().join(format!("rgy-search-ui-details-{}.txt", std::process::id()));
        std::fs::write(&path, "six b\n").expect("the file is written");
        let mut app = app_new();
        app.results = vec![path.to_string_lossy().into_owned()];
        assert!(!app.run_action(LauncherAction::Preview));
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
        let preview = notice.preview.as_ref().expect("the preview is there");
        let details = preview.details.join(" ");
        assert!(
            details.contains("UTC"),
            "the details carry the time: {details}"
        );
        assert!(
            details.contains("document"),
            "the details carry the kind: {details}"
        );
        let body = notice
            .rows_with(80, &app.palette, Some("txt"), None)
            .join("\n");
        assert!(
            strip_ansi(&body).contains("UTC"),
            "the panel draws the details: {body}"
        );
    }

    #[test]
    fn the_notice_is_drawn_where_the_results_were() {
        let mut app = app_with("main");
        app.run_action(LauncherAction::CopyPath);
        let rows = frame(&mut app, 60, 10);
        let text: String = rows.iter().map(|(_, t)| t.as_str()).collect();
        assert!(text.contains("clipboard"), "{text}");
    }

    #[test]
    fn escape_closes_the_notice_before_the_session() {
        let mut app = app_with("main");
        app.run_action(LauncherAction::CopyPath);
        assert!(app.has_notice());

        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, esc), Action::None);
        assert!(!app.has_notice());
        assert_eq!(handle_key(&mut app, esc), Action::None);
        assert!(app.exit.is_none(), "one bare Esc only stamps the press");
        assert_eq!(handle_key(&mut app, esc), Action::None);
        assert!(app.exit.is_some(), "the second bare Esc asks");
    }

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

    struct MockRunner {
        calls: Rc<RefCell<Vec<String>>>,
        settings: Rc<RefCell<Settings>>,
        queries: Rc<RefCell<Queries>>,
        stars: Rc<RefCell<rgy_launcher::Stars>>,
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

        fn clean_cache(&self) -> Result<(usize, usize, u64), String> {
            self.calls.borrow_mut().push("clean-cache".to_string());
            Ok((2, 3, 4096))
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

    #[test]
    fn enter_on_a_result_chooses_it() {
        let mut app = app_with("main");
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, enter), Action::Choose);
    }

    #[test]
    fn control_v_pastes_the_runners_text() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_new(), calls, store);
        let key = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, key), Action::Edited);
        assert_eq!(app.input, "pasted text");
    }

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

        app.run_action(LauncherAction::Menu);
        assert!(app.has_notice());
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(handle_key(&mut app, esc), Action::None);
        assert!(!app.has_notice(), "Esc closed the menu");
        assert!(app.action_menu.is_none());
    }

    #[test]
    fn settings_opens_an_editable_panel_and_right_saves() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        assert_eq!(app.settings_panel, Some(0));
        assert!(app.notice.is_none());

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

    #[test]
    fn the_panel_shows_a_row_per_action_with_the_shortcuts_that_do_it() {
        let app = app_new();
        let rows = app.settings_rows();
        let key_rows = SETTINGS
            .iter()
            .filter(|setting| matches!(setting, Setting::Key(_)))
            .count();
        assert_eq!(key_rows, Binding::ALL.len(), "a row per action");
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
        let row = rows
            .iter()
            .find(|(label, _)| *label == "delete word")
            .expect("the word is a row");
        assert_eq!(row.1, "Ctrl+W Ctrl+Backspace", "the two spellings");
    }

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
        let rows = app.settings_rows();
        let value = rows
            .iter()
            .find(|(label, _)| *label == "clear")
            .map(|(_, value)| value.as_str());
        assert_eq!(value, Some("press a key…"), "the row says it");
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

        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(panel_key(&mut app, esc), Some(Action::None));
        assert_eq!(app.capturing, None, "the capture is over");
        assert!(app.settings_panel.is_some(), "the panel is still open");
    }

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
        let rows = app.settings_rows();
        let value = rows
            .iter()
            .find(|(label, _)| *label == "clear")
            .map(|(_, value)| value.as_str());
        assert_eq!(value, Some("Ctrl+U [json]"), "the file holds it");
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(panel_key(&mut app, right), Some(Action::None));
        assert_eq!(app.capturing, None, "the capture did not start");
        assert!(
            !calls.borrow().iter().any(|c| c == "save"),
            "and nothing was written: {:?}",
            calls.borrow()
        );
    }

    #[test]
    fn the_panel_shows_the_row_it_lit() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls, store);
        app.run_action(LauncherAction::Settings);
        // `Defaults` is an advanced-only row now.
        app.app.set_advanced(true);
        let last = app.panel_setting_rows().len() - 1;
        app.settings_panel = Some(last);
        let panel = app.panel_rows(80, 16).expect("the panel is there");
        let shown: Vec<String> = panel.iter().map(|line| strip_ansi(line)).collect();
        assert!(
            shown.iter().any(|line| line.contains("restore defaults")),
            "the row it lit is on the screen: {shown:?}"
        );
        assert!(
            panel.len() <= 16 - 4,
            "the panel fits the room: {} lines",
            panel.len()
        );
    }

    #[test]
    fn the_panel_says_the_key_that_does_the_thing_and_the_key_does_it() {
        let mut app = app_with("one two three");
        let rows = app.settings_rows();
        let value = rows
            .iter()
            .find(|(label, _)| *label == "delete word")
            .map(|(_, value)| value.as_str());
        assert_eq!(value, Some("Ctrl+W Ctrl+Backspace"), "the map");
        let ctrl_w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, ctrl_w), Action::Edited);
        assert_eq!(app.input, "one two ", "the word before the caret is gone");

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

    fn burst(text: &str) -> Vec<u8> {
        let mut bytes = b"\x1b[200~".to_vec();
        bytes.extend_from_slice(text.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    }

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

    /// Ensures pasted `\e[2J` / `\e]52;...` escapes are stripped before reaching the terminal.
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

        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("invoice"), calls, store);
        assert_eq!(handle_key(&mut app, up), Action::None, "nothing to walk");
        assert_eq!(app.input, "invoice", "and the field is as it was");
    }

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

    #[test]
    fn the_notice_carries_the_machines_own_word() {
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

        let row = SETTINGS
            .iter()
            .position(|setting| *setting == Setting::Zoom)
            .expect("the row is there");
        app.settings_panel = Some(row);
        app.adjust_setting(1);
        assert_eq!(app.settings.overlay.zoom, 110, "the zoom stepped");
    }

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
        app.adjust_setting(-1);
        assert_eq!(app.settings.plus, rgy_launcher::PlusSide::Right);
    }

    /// Regression: measuring `一文.txt` in chars instead of cells cut off its head.
    #[test]
    fn a_name_with_a_wide_character_keeps_its_head() {
        let mut app = app_new();
        app.results = vec!["C:\\docs\\一文.txt".to_string()];
        app.matched = vec![vec![]];
        let cell = strip_ansi(&app.result_cell(0, 40));
        let name = cell
            .strip_prefix(STAR_MARK_OFF)
            .expect("the row carries the mark in front of its name");
        assert!(
            name.starts_with("一文"),
            "the name keeps its head: {cell:?}"
        );
    }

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

    #[test]
    fn an_escape_in_a_name_does_not_move_the_match() {
        let mut app = app_new();
        app.results = vec!["C:\\docs\\ab\u{1b}[2Jcd.txt".to_string()];
        app.matched = vec![vec![6]];
        let cell = app.result_cell(0, 60);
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

    #[test]
    fn a_preview_with_an_escape_does_not_reach_the_terminal() {
        let path = std::env::temp_dir().join(format!("rgy-tui-preview-{}.txt", std::process::id()));
        std::fs::write(&path, b"before\x1b[2Jafter\n").expect("the file is written");
        let path = crate::Temp(path);
        let mut app = app_new();
        app.results = vec![path.to_string_lossy().into_owned()];
        app.matched = vec![vec![]];
        app.run_action(LauncherAction::Preview);
        let mut buf: Vec<u8> = Vec::new();
        app.draw(&mut buf, FRAME).expect("draw");
        let raw = String::from_utf8(buf).expect("utf-8");
        assert!(
            !raw.contains("\u{1b}[2J"),
            "the preview's escape reached the terminal: {raw:?}"
        );
    }

    #[test]
    fn the_query_remembered_is_the_one_the_rows_answer() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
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

    fn press_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    type WithMachine = (App, Rc<RefCell<Vec<String>>>, Rc<RefCell<Settings>>);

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

    fn dialog_of(app: &App) -> &NewTab {
        app.new_tab.as_ref().expect("the dialog is open")
    }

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

        let (mut unbound, _, _) = app_with_two_tabs();
        unbound.settings.bindings.unbind(Shortcut::CtrlN);
        handle_key(
            &mut unbound,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );
        assert!(unbound.new_tab.is_none(), "the key does nothing now");
    }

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

        calls.borrow_mut().clear();
        assert_eq!(handle_key(&mut app, close), Action::None);
        assert_eq!(app.settings.tabs.len(), 1, "there is always one tab");
        assert!(
            !calls.borrow().iter().any(|call| call == "save"),
            "and nothing was written: {:?}",
            calls.borrow()
        );
    }

    #[test]
    fn a_tab_keeps_the_list_the_selection_and_the_scroll_place() {
        let mut app = app_new();
        app.tabs = Tabs::of([Tab::of("all"), Tab::with("pdf", "ext:pdf")]);
        assert!(!app.results.is_empty(), "the first tab has an answer");
        app.page = 2;
        app.selected = 2;
        app.top = 1;
        let rows = app.results.clone();
        let matched = app.matched.clone();

        let next = KeyEvent::new(KeyCode::PageDown, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, next), Action::Edited);
        assert!(
            app.results.is_empty(),
            "a tab nobody has been on shows an empty list"
        );
        assert_eq!(app.selected, 0);
        assert_eq!(app.top, 0);

        let previous = KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, previous), Action::Edited);
        assert_eq!(app.results, rows, "the rows it was showing");
        assert_eq!(app.matched, matched, "and the spans that earned them");
        assert_eq!(app.selected, 2, "the row that was selected");
        assert_eq!(app.top, 1, "and the place the list was scrolled to");
    }

    #[test]
    fn the_answer_for_a_restored_tab_keeps_the_selection_on_the_same_file() {
        let mut app = App::with_source(Box::new(Recorder::default()), "/".to_string());
        app.tabs = Tabs::of([Tab::of("all"), Tab::with("pdf", "ext:pdf")]);
        app.source = Some(Box::new(Recorder {
            hits: 4,
            ..Recorder::default()
        }));
        app.search();
        app.selected = 2;
        let chosen = app.selected_path().expect("a file is selected");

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

        app.source = Some(Box::new(Recorder {
            hits: 1,
            ..Recorder::default()
        }));
        assert_eq!(handle_key(&mut app, next), Action::Edited);
        assert_eq!(handle_key(&mut app, previous), Action::Edited);
        app.search();
        assert_eq!(app.selected, 0, "the file is not in the answer");
    }

    #[test]
    fn the_dialog_answers_its_own_keys_and_no_key_reaches_the_field() {
        let (mut app, calls, _) = app_with_two_tabs();
        let typed = app.input.clone();
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );

        for c in "pdfs".chars() {
            handle_key(&mut app, press_key(KeyCode::Char(c)));
        }
        assert_eq!(dialog_of(&app).name(), "pdfs", "the name is what was typed");

        handle_key(&mut app, press_key(KeyCode::Backspace));
        assert_eq!(dialog_of(&app).name(), "pdf");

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

        handle_key(&mut app, press_key(KeyCode::Down));
        assert_eq!(dialog_of(&app).marked(), Some(0), "the first one is marked");
        handle_key(&mut app, press_key(KeyCode::Up));
        assert_eq!(
            dialog_of(&app).marked(),
            Some(4),
            "and back round to the last"
        );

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

    #[test]
    fn tab_accepts_highlighted_ext_filter_and_allows_typing_param() {
        let (mut app, _calls, _) = app_with_two_tabs();
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );
        handle_key(&mut app, press_key(KeyCode::Tab));
        handle_key(&mut app, press_key(KeyCode::Down));
        assert_eq!(dialog_of(&app).marked(), Some(0));
        handle_key(&mut app, press_key(KeyCode::Tab));
        assert_eq!(dialog_of(&app).filters(), "ext:");
        assert_eq!(dialog_of(&app).marked(), None);
        for c in "pdf".chars() {
            handle_key(&mut app, press_key(KeyCode::Char(c)));
        }
        assert_eq!(dialog_of(&app).filters(), "ext:pdf");
        handle_key(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT));
        assert_eq!(dialog_of(&app).field(), rgy_launcher::Field::Name);
    }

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

    #[test]
    fn a_tab_made_in_the_dialog_goes_in_after_the_active_one() {
        let (mut app, _, store) = app_with_two_tabs();
        app.settings.tabs.set_len(3);
        app.take_tabs();
        let saved_active = app.settings.tabs.active();
        if saved_active != app.tabs.active() {
            app.select_tab(saved_active);
        }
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

        assert_eq!(dialog_of(&app).selected_row(), 1);
        for (index, line) in panel.iter().enumerate() {
            assert_eq!(
                line.contains("\u{1b}[7m"),
                index == 1,
                "row {index} is lit only when it is the marked one: {line:?}"
            );
        }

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

    fn ask(app: &mut App, query: &str) {
        app.input = query.to_string();
        app.caret = app.input_len();
        app.search();
    }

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
        assert!(
            plain
                .last()
                .is_some_and(|label| label == text.settings_index_info),
            "the read-only index summary is the last row of the normal panel: {plain:?}"
        );
        assert!(
            plain
                .get(plain.len().saturating_sub(2))
                .is_some_and(|label| label == rgy_launcher::text::daemon_info_label(app.lang)),
            "and the read-only daemon summary sits just above it: {plain:?}"
        );
        assert!(
            plain.get(plain.len().saturating_sub(3)).is_some_and(
                |label| label.starts_with(rgy_launcher::text::tab_keep_open_label(app.lang))
            ),
            "and the tab's keep-open switch is the last row before the machine's rows: {plain:?}"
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

    #[test]
    fn f5_in_settings_rereads_the_index_status_from_the_source() {
        let source = Recorder::default();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(
            App::with_source(Box::new(source.clone()), "/".to_string()),
            calls,
            store,
        );
        app.run_action(LauncherAction::Settings);
        assert_eq!(
            app.indexed, None,
            "the panel opens with the count the start had"
        );

        source.indexed.set(Some(1226));
        assert_eq!(
            source.refreshes.get(),
            0,
            "nothing asked the source to ask its machine again yet"
        );
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)),
            Action::None,
            "a refresh redraws the facts, it does not navigate"
        );
        assert_eq!(
            source.refreshes.get(),
            1,
            "F5 asked the source to ask its machine again, not only to repeat itself"
        );
        assert_eq!(
            app.indexed,
            Some(1226),
            "F5 re-asked the source instead of repeating the start's count"
        );
        let notice = app.notice.as_ref().expect("the outcome is there");
        assert!(
            notice
                .lines
                .iter()
                .any(|line| line.contains(rgy_launcher::text::settings_refreshed(app.lang))),
            "the panel says the status was refreshed: {:?}",
            notice.lines
        );
    }

    #[test]
    fn f5_disarms_an_armed_clean_cache_so_the_next_enter_does_not_run_it() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        app.app.set_advanced(true);
        let row = app
            .panel_setting_rows()
            .iter()
            .position(|setting| *setting == Setting::CleanCache)
            .expect("the cache row is there while the mode is on");
        app.settings_panel = Some(row);
        app.adjust_setting(1);
        assert!(app.confirm_clean_cache, "the first Enter arms the cleaner");

        handle_key(&mut app, KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE));
        assert!(!app.confirm_clean_cache, "F5 disarms the armed cleaner");

        app.adjust_setting(1);
        assert!(
            !calls.borrow().iter().any(|call| call == "clean-cache"),
            "the following Enter armed the row again instead of running it: {:?}",
            calls.borrow()
        );
        assert!(
            app.confirm_clean_cache,
            "and the cleaner waits for its own second Enter"
        );
    }

    /// The panel's other keys disarmed three of its four confirmations and left the cleaner's standing, so an arrow away and an arrow back made the next `Enter`
    #[test]
    fn a_key_that_does_not_step_the_row_disarms_every_confirmation() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        app.app.set_advanced(true);
        let row = app
            .panel_setting_rows()
            .iter()
            .position(|setting| *setting == Setting::CleanCache)
            .expect("the cache row is there while the mode is on");

        // Arrows, a change of category, a reset, the filter: each one disarms.
        for key in [
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
        ] {
            app.app.set_settings_category(SettingsCategory::All);
            app.app.set_settings_filtering(false);
            app.settings_panel = Some(row);
            app.adjust_setting(1);
            assert!(app.confirm_clean_cache, "{key:?}: the first step arms it");
            let _ = handle_key(&mut app, key);
            assert!(!app.confirm_clean_cache, "{key:?}: the key disarms it");
        }

        // The three older ones stand down with it.
        app.app.set_settings_category(SettingsCategory::All);
        app.app.set_settings_filtering(false);
        app.settings_panel = Some(row);
        app.confirm_delete = true;
        app.confirm_defaults = true;
        app.confirm_import = true;
        app.confirm_clean_cache = true;
        disarm_confirms(&mut app);
        assert!(
            !app.confirm_delete
                && !app.confirm_defaults
                && !app.confirm_import
                && !app.confirm_clean_cache
        );

        // And from the disarmed row `Enter` is a first one: it arms again, and nothing is cleaned on the strength of the arming that stood before.
        app.notice = None;
        app.app.set_settings_category(SettingsCategory::All);
        app.settings_panel = Some(row);
        let _ = handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            app.confirm_clean_cache,
            "the enter after a disarming key is a first one"
        );
        assert!(
            !calls.borrow().iter().any(|call| call == "clean-cache"),
            "nothing cleaned the cache: {:?}",
            calls.borrow()
        );
    }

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
        app.stars.add("C:\\docs\\other.txt");
        let after = app.result_cell(0, 60);
        assert_eq!(before, after, "the row is the row it was, byte for byte");
        assert_eq!(
            display_width(&before),
            display_width(&after),
            "and its width accounting did not move"
        );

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

    #[test]
    fn the_wheel_moves_one_row_a_fast_step_and_a_page() {
        let mut app = app_for_the_wheel(40, 10);
        assert_eq!(
            app.settings.wheel_delta, 1,
            "a plain notch defaults to one row"
        );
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

        let before = app.selected;
        app.settings.wheel_delta = 3;
        app.handle_mouse(notch(term::KeyModifiers::NONE));
        assert_eq!(app.selected, before + 3, "plain notch honors wheel.delta");
    }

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

        for _ in 0..10 {
            app.handle_mouse(page(held));
        }
        assert_eq!(app.selected, 24, "the wheel stops at the last row");
        assert_eq!(
            app.top, 15,
            "and the viewport followed it: the selection is on the screen"
        );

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

    /// T3: a wheel over the open settings panel moves the panel's highlight, not the hidden list.
    #[test]
    fn a_wheel_over_the_settings_panel_scrolls_the_panel_not_the_list() {
        let mut app = app_for_the_wheel(40, 10);
        app.settings_panel = Some(0);
        app.app.set_settings_category(SettingsCategory::All);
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

        app.handle_mouse(press(STAR_CELL, 0));
        app.handle_mouse(press(STAR_CELL, list_row + app.page as u16 + 1));
        app.handle_mouse(press(6, list_row));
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

    #[test]
    fn the_index_value_row_says_what_the_index_is_or_that_there_is_none() {
        let text = Text::for_lang(Lang::English);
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

    #[test]
    fn the_stop_row_asks_the_machine_and_a_refusal_is_what_the_machine_said() {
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
            "the machine's own words: {said}"
        );
        // It used to end in "; as administrator, run: sc stop rgy-searchd" on
        // every host: a Windows program, named to a machine that has none.
        assert!(!said.contains("sc stop"), "{said}");
        assert!(!said.contains("administrator"), "{said}");
    }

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

    #[test]
    fn the_export_row_writes_and_names_the_file() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_with("main"), calls.clone(), store);
        app.run_action(LauncherAction::Settings);
        app.app.set_advanced(true);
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

    #[test]
    fn the_import_row_replaces_both_parts_and_a_bad_bundle_changes_nothing() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let stars = Rc::new(RefCell::new(rgy_launcher::Stars::new()));
        stars.borrow_mut().add("C:/old/star.txt");
        let mut app = with_runner_and_stars(app_with("main"), calls.clone(), store, stars);
        app.run_action(LauncherAction::Settings);
        app.app.set_advanced(true);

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

        // `/stars` / `star:` lists starred items directly.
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
    fn the_tab_strip_draws_a_plus_that_opens_the_new_tab_dialog() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let store = Rc::new(RefCell::new(Settings::default()));
        let mut app = with_runner(app_new(), calls, store);
        app.settings.tabs.set_len(2);
        app.take_tabs();
        app.results = vec!["C:/a.txt".to_string(), "C:/b.txt".to_string()];
        app.matched = vec![vec![], vec![]];
        let mut out = Vec::new();
        app.draw(&mut out, (80, 20)).expect("draw frame");
        let plus = app
            .tab_spans
            .iter()
            .find(|&&(_, _, index)| index == NEW_TAB_SPAN)
            .copied()
            .expect("the strip draws a + with a hit span");
        let tab_row = app.tab_row.expect("strip row recorded") as u16;
        assert!(
            app.handle_mouse(term::MouseEvent {
                kind: term::MouseKind::Press(term::MouseButton::Left),
                column: plus.0,
                row: tab_row,
                modifiers: term::KeyModifiers::NONE,
            })
            .is_none(),
            "the + opens a dialog, not a search"
        );
        assert!(app.new_tab.is_some(), "the + opened the new-tab dialog");

        // The side setting moves the + to the left end of the strip.
        app.new_tab = None;
        app.settings.plus = rgy_launcher::PlusSide::Left;
        let mut out = Vec::new();
        app.draw(&mut out, (80, 20)).expect("draw frame");
        assert_eq!(app.tab_spans[0].2, NEW_TAB_SPAN);
        assert_eq!(app.tab_spans[0].0, 0, "the + sits at the left end");
    }

    #[test]
    fn tui_mouse_tabs_rows_context_and_live_scrollable_preview_work() {
        let dir = std::env::temp_dir().join(format!("rgy-tui-friendliness-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let dir = crate::Temp(dir);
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

        // Restore results on the active tab, redraw at selected=0 with preview open, then test PageDown scroll and live refresh on Down.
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
        // Split preview requires >= 100 columns; narrow frame keeps flag false.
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
        let ig_dir = crate::Temp(ig_dir);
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

        // `/edit-tab` opens dialog in edit mode, footer uses edit_tab_hint, Enter updates in place.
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
        app.app.set_settings_category(SettingsCategory::All);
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
        app.app.set_settings_category(SettingsCategory::All);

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

        // `/adapt` honestly reports terminal limitation.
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

    #[test]
    fn tui_hotkey_cycles_all_presets_and_window_preserves_combo() {
        let mut app = app_with("maintenance");
        app.settings.overlay.hotkey = Hotkey::default();
        app.settings_panel = Some(0);
        app.app.set_settings_category(SettingsCategory::All);
        let rows = app.panel_setting_rows();
        let hk_idx = rows.iter().position(|s| *s == Setting::Hotkey).unwrap();
        let win_idx = rows
            .iter()
            .position(|s| *s == Setting::HotkeyWindow)
            .unwrap();

        // Stepping HotkeyWindow while a Combo is active must not clobber it.
        app.settings_panel = Some(win_idx);
        app.adjust_setting(1);
        assert_eq!(app.settings.overlay.hotkey, Hotkey::default());

        // Stepping Hotkey forward visits every preset and returns to Alt+Space.
        app.settings_panel = Some(hk_idx);
        for preset in &rgy_launcher::HOTKEY_PRESETS[1..] {
            app.adjust_setting(1);
            assert_eq!(app.settings.overlay.hotkey, preset.hotkey);
        }
        app.adjust_setting(1);
        assert_eq!(app.settings.overlay.hotkey, Hotkey::default());
    }

    #[test]
    fn tui_max_results_setting_overrides_request_limit() {
        let mut app = app_with("maintenance");
        app.page = 10;
        assert_eq!(
            app.settings.max_results,
            rgy_launcher::DEFAULT_RESULTS_LIMIT
        );
        assert_eq!(app.request_limit(), 10 * PAGE_WINDOW);

        let rows = app.panel_setting_rows();
        let idx = rows
            .iter()
            .position(|s| *s == Setting::MaxResults)
            .expect("Setting::MaxResults in panel rows");
        app.settings_panel = Some(idx);
        app.adjust_setting(1);
        assert_eq!(app.settings.max_results, 500);
        assert_eq!(app.request_limit(), 500);
    }

    #[test]
    fn tui_multiline_calc_paste_auto_indent_and_preview_find() {
        let mut app = app_with("maintenance");
        app.settings.calc_decimal = rgy_launcher::DecimalPoint::Comma;

        // 1. Auto-indent on newline inside calc function.
        app.input = String::from("=f(x) = {");
        app.caret = app.input_len();
        app.insert_newline();
        assert_eq!(app.input, "=f(x) = {\n  ");

        // 2. Multi-line Ctrl+V paste with comma decimals and tab indentation preserves lines.
        struct PasteRunner(String);
        impl Runner for PasteRunner {
            fn available(&self) -> bool {
                true
            }
            fn open(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn open_folder(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn copy_path(&self, _: &str) -> Result<&'static str, String> {
                Ok("copied")
            }
            fn paste_text(&self) -> Option<String> {
                Some(self.0.clone())
            }
            fn settings(&self) -> Settings {
                Settings::default()
            }
            fn save_settings(&self, _: &Settings) -> Result<(), String> {
                Ok(())
            }
            fn queries(&self) -> Queries {
                Queries::new()
            }
            fn save_queries(&self, _: &Queries) -> Result<(), String> {
                Ok(())
            }
            fn start_daemon(&self) -> Result<String, String> {
                Ok(String::new())
            }
        }
        app.clear();
        app.runner = Box::new(PasteRunner(String::from("taxa = 0,15\ntaxa * 200")));
        let act = handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL),
        );
        assert_eq!(act, Action::Edited);
        assert_eq!(app.input, "taxa = 0,15\ntaxa * 200");
        app.search();
        assert_eq!(
            app.calc_sheet.as_ref().map(|s| s.last_value.as_str()),
            Some("30")
        );

        // 3. In-preview Ctrl+F find activates, matches, cycles, and exits cleanly on Esc.
        app.clear();
        app.notice = Some(Notice::preview_ready(
            rgy_launcher::Preview {
                title: String::from("notes.txt"),
                lines: vec![
                    String::from("alpha beta"),
                    String::from("gamma delta"),
                    String::from("alpha again"),
                ],
                start_line: 1,
                ..rgy_launcher::Preview::default()
            },
            Lang::English,
        ));
        let _ = handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
        );
        assert!(
            app.notice
                .as_ref()
                .unwrap()
                .preview
                .as_ref()
                .unwrap()
                .find_active
        );
        for c in "alpha".chars() {
            let _ = handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            );
        }
        let p = app.notice.as_ref().unwrap().preview.as_ref().unwrap();
        assert_eq!(p.find_hits, vec![0, 2]);
        assert_eq!(p.find_index, 0);
        let _ = handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.notice
                .as_ref()
                .unwrap()
                .preview
                .as_ref()
                .unwrap()
                .find_index,
            1
        );
        let _ = handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(
            !app.notice
                .as_ref()
                .unwrap()
                .preview
                .as_ref()
                .unwrap()
                .find_active
        );
        assert!(app.notice.is_some());

        // 4. Tab copy, paste, pack export, profile save/load, and portable validation in TUI.
        let clip_cell = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        struct ClipRunner(std::rc::Rc<std::cell::RefCell<String>>);
        impl Runner for ClipRunner {
            fn open(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn open_folder(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn copy_path(&self, text: &str) -> Result<&'static str, String> {
                *self.0.borrow_mut() = text.to_string();
                Ok("copied")
            }
            fn paste_text(&self) -> Option<String> {
                let s = self.0.borrow().clone();
                if s.is_empty() { None } else { Some(s) }
            }
            fn settings(&self) -> Settings {
                Settings::default()
            }
            fn save_settings(&self, _: &Settings) -> Result<(), String> {
                Ok(())
            }
            fn stars(&self) -> rgy_launcher::Stars {
                rgy_launcher::Stars::new()
            }
            fn save_stars(&self, _: &rgy_launcher::Stars) -> Result<(), String> {
                Ok(())
            }
            fn open_settings_json(&self) -> Result<String, String> {
                Ok(String::new())
            }
            fn queries(&self) -> Queries {
                Queries::new()
            }
            fn save_queries(&self, _: &Queries) -> Result<(), String> {
                Ok(())
            }
            fn start_daemon(&self) -> Result<String, String> {
                Ok(String::new())
            }
        }
        app.runner = Box::new(ClipRunner(std::rc::Rc::clone(&clip_cell)));
        app.settings
            .tabs
            .push(rgy_launcher::tabs::Tab::with("Rust", "ext:rs,toml"));
        app.take_tabs();
        app.tabs.select(1);
        app.input = String::from("/copy-tab");
        let _ = app.run_action(LauncherAction::CopyTab);
        assert!(clip_cell.borrow().starts_with("rgxy://tabfilter?"));

        // Pasting the copied tab detects collision first, then second /paste-tab adds duplicate.
        app.input = String::from("/paste-tab");
        let _ = app.run_action(LauncherAction::PasteTab);
        assert!(app.pending_tabfilter_dup.is_some());
        let before_tabs = app.settings.tabs.len();
        app.input = String::from("/paste-tab");
        let _ = app.run_action(LauncherAction::PasteTab);
        assert_eq!(app.settings.tabs.len(), before_tabs + 1);

        // Archiving an imported tab whose label contains path separators/colons stays slugified inside root.
        let tricky = rgy_launcher::tabs::Tab::with("Work: ../Ops", "ext:rs");
        assert_eq!(rgy_launcher::slugify_tab_name(&tricky.label), "work-ops");
        assert!(
            tui_tabfilter_path(&tricky.label, true)
                != tui_tabfilters_root().join("work-ops.tabfilter")
        );
        let tmp_tf_dir = std::env::temp_dir().join(format!("rgy-ui-tf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_tf_dir);
        assert!(tui_archive_tab_entry_in(
            &tmp_tf_dir,
            &tricky,
            &rgy_launcher::TabMeta::default()
        ));
        assert!(tmp_tf_dir.join("work-ops.tabfilter").is_file());
        let _ = std::fs::remove_dir_all(&tmp_tf_dir);
    }

    #[test]
    fn the_status_and_rgy_commands_answer() {
        let mut app = app_new();
        assert!(!app.run_action(LauncherAction::Status));
        let notice = app.notice.as_ref().expect("the status panel is there");
        assert_eq!(
            notice.title,
            rgy_launcher::text::action_status_label(Lang::English)
        );
        let text = notice.lines.join("\n");
        assert!(text.contains("index:"), "{text}");
        assert!(text.contains("daemon:"), "{text}");

        app.input = "/rgy".to_string();
        app.caret = app.input_len();
        assert!(!app.run_action(LauncherAction::Rgy));
        let notice = app.notice.as_ref().expect("the notice is there");
        assert!(notice.lines.join("\n").contains("arguments"), "{notice:?}");
    }
}
