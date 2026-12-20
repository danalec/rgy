I'll start by mapping the repository structure and the key files, then read the model and host loop in depth.

Bash is unavailable in this session. I'll use the filesystem tools instead.

Bash is unavailable, so I'll parallelize deep reading across specialized child agents while I read the core model myself.

All eight agents are back and I verified the load-bearing citations myself. Writing the report.

# rgy 0.4.0 — recursive QoL audit (second tranche)

Read-only. No file was created or modified; no build or test was run. Every finding cites the code I read. Excluded by instruction: today's tray/logon-race work, the menu title, "Edit settings.json", the perf-probe kill, the Wayland portal-note/doctor row, the startup service-fact move, `ensure()`'s registry read, and the five areas cleared in tranche 1.

---

## 1. GUI visual polish

**V1 — `dim` is text but is gated at the non-text floor; 12+ palettes miss WCAG AA.** `crates/launcher/src/theme.rs:1944` `&& Self::meets_contrast_tenths(self.dim, self.background, 30)` against the role's own job, `theme.rs:83` `/// Folders, the status line, the words around the answer.` Computed ratios: dracula **3.03**, solarized 3.37, everforest 3.84, midnight 3.91 (the TUI's default), light 4.08, catppuccin-frappe 3.65, macchiato 4.14. User: folder names and the footer are the faintest thing on screen, on exactly the themes people pick for looks. Change: gate `dim` and `matched` at 45 tenths, keep 30 for `accent`-as-bar only, lift the offending constants. **High / S / no risk** (pure data + one predicate).

**V2 — Nothing but `text` is checked on the selected band, and the band is where every other role is read.** `theme.rs:1942` is the whole selected-row guarantee: `&& Self::meets_contrast_tenths(self.text, self.selected, 45)`. Measured against `selected`: dracula `dim` **1.94**, one-dark 2.60, everforest 2.90, solarized 2.92, midnight 3.19; tokyo-night-day `matched` **3.02**, latte 3.20, gruvbox-light 2.75. User: with a light theme, the row they are about to press Enter on has an almost invisible path and match highlight. Change: add the four roles at 45 tenths against `selected` in both `wcag_legible` (`theme.rs:1940`) and the test (`theme.rs:2075`). **High / S / medium** — it will redden the suite on ~10 palettes, which is the point.

**V3 — The selection band is a 1.1–1.3:1 surface, and there is no hover role at all.** The only surface guard is `&& self.selected != self.background` (`theme.rs:1948`) / `assert_ne!(t.selected, t.background,` (`theme.rs:2096`). Measured `selected` vs `background`: dark-cool **1.11**, evangelion 1.11, solarized 1.15, warm 1.24, max 2.03 (high-contrast). Neither paint path has a hover state — `render.rs:1303` `let selected = i == view.selected;`, `paint.rs:1235` `fill(hdc, 0, top, band_w, row_h, colours.selected);`. User: rows, stars, tabs and actions are all clickable and none of them says so under the pointer; the selected band is told apart mainly by the accent bar. Change: require ≥1.35:1 (or a 1px 3:1 ring) and add a `hover` role to `Theme` + `Palette` overrides. **High / M / medium** — touches all 37 constants.

**V4 — The X11 preview draws at 13 units where the model reserved 18.** Model: `Layout::preview_height` reserves `preview_line_height: 18`; Windows obeys it (`paint.rs:1432` `let line_height = layout.preview_line_height as i32;`). X11 derives its own pitch: `render.rs:1761` `let line_step = small + 2;` (11+2). User: every X11 preview under-fills its box by ~28 %, the first line hugs the header and a dead band sits at the bottom; the pane's height depends on which font was found. Change: `let line_step = l.preview_line_height as i32;`. **High / S / none.**

**V5 — Windows cuts preview, context and settings text by character count, before measuring.** `paint.rs:1439` `let text = shorten(detail, 90);`, `paint.rs:1476` `let clipped = shorten_head(line, 120);`, `paint.rs:1553` `let value = shorten_head(value, 24);`, `paint.rs:1720` `shorten(context, 90)`. X11 measures (`render.rs:491`). User: matches past column 120 vanish with no ellipsis, and a settings value dies at 24 characters even in a wide window. Change: delete the caps and pass the measured room (the drawer already ellipsises). **High / S / low.**

**V6 — X11 has no font fallback, so non-Latin names are blank gaps.** `font.rs:71` `pub fn candidate_paths()` offers only DejaVu/Liberation/Noto Sans (Latin), one face is loaded, and a missing glyph is silently stepped over — `render.rs:428` `pen += half;`. Windows gets font-linking from GDI for free (`paint.rs:194` `row: font(font_height(15, scale), FW_NORMAL, face)`). User: a CJK or emoji filename is unreadable on Linux/FreeBSD and fine on Windows. Change: per-codepoint fallback chain (DejaVu → Noto Sans CJK → Noto Symbols), and a box glyph when nothing answers. **High / L / medium.**

**V7 — Windows shows no scrollbar; X11 does.** X11 draws one: `render.rs:1432` `// The scrollbar: the list is a window on a longer answer…`, `render.rs:1437` `let track_x = list_w - 5;`. Windows has no equivalent (no scrollbar in `paint.rs`). User: on Windows a long answer gives no cue that more rows exist. Change: lift the thumb geometry into `Layout` and draw it on both. **Med-high / M / low.**

**V8 — The selected row is a different shape on each platform.** Windows paints a full-bleed square band from x=0 (`paint.rs:1235`); X11 paints an inset rounded pill (`render.rs:1303`–`1307`, `fill_round_rect(4, y, list_w - 8, row_h - 2, 8, …)`). Two products. Change: inset and radius belong in `Layout`/`Theme`. **Med / M / medium** (GDI needs `RoundRect` + brush).

**V9 — OS light/dark detection has three concrete holes.** `os_theme.rs:93` `} else { / None` leaves GTK's `default` unparsed and `Adwaita` carries no `:dark`/`:light`, so the path ends at `os_theme.rs:264` `false`: a stock light GNOME gets the dark theme under `auto`. `os_theme.rs:69` `trigger_background_refresh(); / false` returns dark on a cold cache, so the first paint is dark, and `prime_system_is_light` is `#[allow(dead_code)]` (`os_theme.rs:36`). `os_theme.rs:223` `!out.status.success() || !text.trim().eq_ignore_ascii_case("dark")` turns a refused `defaults` call into "light". Change: `default`/suffix-less = light; resolve through `prime_system_is_light` on first call; return `Option<bool>` from macOS. **High / S / low.**

**V10 — A theme that fails the gate disappears without a word; overrides are never checked at all.** `custom_themes.rs:51` `theme.wcag_legible().then_some(theme)` drops the file silently (`custom_themes.rs:74`), while `theme.rs:2017`–`2020` applies `"text" => theme.text = colour,` raw. User: a hand-made theme is simply absent from the picker, and an override can make the query invisible with no diagnosis anywhere. Change: return the rejection reason (pair + ratio) into the existing `problems` path and `--doctor`. **Med / M / low.**

**V11 — One colour, two roles.** dracula `dim` `#6272A4` (`theme.rs:391`) and `border` (`theme.rs:416`) are the same triple; `high-contrast-light` repeats it. Hairs then weigh the same as secondary text. Change: `assert_ne!(t.dim, t.border)` and one step of separation. **Low / S / none.**

---

## 2. GUI interaction

**I1 — `Shift+Enter` does nothing at all, and no key reaches "open folder".** `gui.rs:2918` opens the arm `Key::Enter | Key::ShiftEnter | Key::CtrlEnter | Key::AltEnter => {`, and after the newline test the dispatch is `Key::Enter`→submit, `Key::CtrlEnter`→submit, `Key::AltEnter`→`Action::OpenEditor` (`gui.rs:2937`), then `gui.rs:2940` `_ => return Control::None,`. The only `Action::OpenFolder` dispatcher is `gui.rs:6140`, reached from the menu and `>folder` only; `actions.rs:138` gives it `Action::OpenFolder => "",`. The release note's "Shift+Enter opens the folder" is false in both faces. Change: give `Shift+Enter` the folder (and `Ctrl+Enter`/`Alt+Enter` nothing, as the note says), or delete the claim and name `>folder` in the help. **High / S / low.**

**I2 — The tab menu teaches a key that deletes a word.** `gui.rs:5231` `(text.action_close_tab.to_string(), "Ctrl+W".to_string()),` while `bindings.rs:284` binds `(Shortcut::CtrlW, Binding::DeleteWord)` and `bindings.rs:300` binds `(Shortcut::CtrlAltDelete, Binding::CloseTab)`. The honest-unknown precedent is two lines up: `gui.rs:5212` `let reopen_hint = if state.app.has_closed_tabs() {` … `"—"`. User: reads the hint, presses Ctrl+W, loses the word in the query and keeps the tab. Change: build the hint from `settings.bindings.shortcuts_of(Binding::CloseTab)`, exactly as `help_rows` does (`gui.rs:4525`). **High / S / none.**

**I3 — Five answered keys are missing from the help, including the whole multi-select feature.** The panel's own rule is `gui.rs:4370` `a key the window answers and the help does not name is a key the user cannot find.` The dispatch answers `gui.rs:2943` `Key::CtrlSpace | Key::ShiftDown => {` (and `Key::ShiftUp`), `gui.rs:3016` `Key::CtrlDigit(d) => {`, `gui.rs:3023` `Key::CtrlShiftPageUp`, and plain `Delete` (`gui.rs:3081`); none is in `ROWS` (`gui.rs:4388`–`4441`). User: `[●3]` marks accumulate and nothing on screen says how they were made. Change: five rows, `Ctrl+1–9` as one. **High / M / low** (rows are data).

**I4 — The panel that exists to teach keys never says F1 opens it.** `gui.rs:4440` `HelpRow::Fixed("F1", Help::Close),` and `text.rs:333` `help_close => "closes this help", "fecha esta ajuda";`. User: after one Escape there is no route back to the map. Change: `"F1", Help::OpenCloseKeys` → "opens and closes this help". **Med / S / none.**

**I5 — The mouse cannot multi-select though the field can drag-select.** `gui.rs:3441` `(Mouse::Click { .. }, Hit::Row(index)) => {` → `state.app.select_row(index);`, while the field already carries `Mouse::Field { extend }` (`gui.rs:3336`). Change: Ctrl-click toggles the mark, Shift-click marks the range. **Med / M / medium.**

**I6 — Esc hides the window instead of closing a split preview.** `gui.rs:3062` `if state.settings.preview_layout == PreviewLayout::Overlay && close_preview_clean(state)`, while split preview opens itself at `gui.rs:4062`. `text.rs:298` promises Esc "closes … the preview". Change: gate on `state.app.preview().is_some()`. **Med / S / low.**

**I7 — Keys that do nothing and say nothing, four of them.** `gui.rs:3016`–`3021` (Ctrl+9 with two tabs → `return Control::None;`), `gui.rs:3039` (Alt+7 with three rows), `gui.rs:5095` `let Some((at, removed)) = state.settings.tabs.close_at(index) else {` → silent repaint, while the pinned case does talk (`gui.rs:5092` `text.notice_tab_pinned_no_close`). Change: four sentences from the vocabulary. **Med-high / S / none.**

**I8 — A focus loss throws the multi-selection away in silence.** `app.rs:541` `self.clear_marks();` inside `hide()`, reached from `hide_window` (`gui.rs:2226`), and focus loss arrives as that same event (`gui.rs:3279`). Marks are keyed by path and survive re-application (`app.rs:1103`), so nothing forces the loss. Change: keep marks across hide, or say "3 marked rows cleared" on return. **Med / S / low.**

**I9 — The settings panel scrolls one row per keypress.** `gui.rs:4875` / `4881` `Key::Up => {` / `Key::Down => {` are the only navigation, while the help panel already pages at `gui.rs:4556` `Key::PageUp => state.app.help_scroll_by(-8),`. With the tab rows included (`gui.rs:4588`) the list runs to ~30 rows. Change: ±8 on PageUp/PageDown, and a `/` filter over labels. **Med / M / low.**

**I10 — A dragged position survives only on Windows.** `gui.rs:1620` `#[cfg(windows)]` / `let placement_path = crate::placement_store::store_path();` (writer at `gui.rs:1749`, same cfg). X11 keeps only `overlay.x/y` percent. **Low-med / M / medium.**

**I11 — No key reaches the ends of the list.** `gui.rs:2856` `Key::Home => {` → `state.app.move_home();` (caret only; `End` likewise). Up/Down/Page only. Change: Ctrl+Home/Ctrl+End (Ctrl+A is taken). **Low-med / S / none.**

**I12 — Two help rows overstate.** `text.rs:336` `help_wheel => "moves the selection three rows a notch"` while `app.rs:1477` `if self.preview.is_some() && !preview_split {` scrolls the preview first; `text.rs:334` `help_click => "selects the row under the pointer"` while `gui.rs:3448` runs the action over the actions column. Change: name the exception. **Low / S / none.**

---

## 3. TUI

**T1 — PageDown in the settings panel closes the panel and pages the result list behind it.** The settings arm ends at `ui.rs:6950` `_ => {` / `ui.rs:6951` `app.close_notice();`, returning `None`, and the same key is then answered globally at `ui.rs:7969` `KeyCode::PageDown => {` → `app.selected += app.page;` (`ui.rs:7973`). The panel has ~40 rows and only ↑/↓ (`ui.rs:6931`). User: the natural key for a long list destroys the panel and moves a selection they cannot see. Change: answer PageUp/PageDown/Home/End inside the arm, and the same at `ui.rs:6990` for the action menu. **High / S / low.**

**T2 — The split preview pane can never scroll, and the wheel over it scrolls the list.** `ui.rs:2718` `let max_scroll = preview.lines.len().saturating_sub(1);` is written only for the overlay notice, while the pane reads `p.scroll` at `ui.rs:5861`, so it is frozen on its first screenful. `ui.rs:2747` `fn wheel(&mut self, down: bool, …)` tries the overlay, then falls through to the selection. Change: a `split_scroll` routed by pointer side. **High / M / low.**

**T3 — The wheel is dead over every panel.** `ui.rs:2757` `if self.has_notice()` … `ui.rs:2760` `// a wheel that moves the hidden list.` → `return;`, and `has_notice()` covers help, settings, the action menu and the theme picker. Change: route notches to the open panel. **Med / S / low.**

**T4 — Preview text cannot be selected or copied.** `term.rs:1081` `// Motion is deliberately not asked for (modes 1002 and 1003): every`; `ui.rs:2907` `_ => None,` in `handle_mouse`; on Windows Quick Edit is cleared (`term.rs:2679` `| ENABLE_QUICK_EDIT_MODE))`). Only whole-file `>copy-content` exists. Change: enable 1002 while a preview is up, or a line-range copy. **High / M / low.**

**T5 — `Ctrl+V` is advertised where it cannot work.** `ui.rs:1241` `("Ctrl+V".to_string(), text.help_paste),` against `tui_actions.rs:579` `fn paste_text() -> Option<String> {` … `None` on unix. User: the documented key answers "nothing to paste" while Shift+Ctrl+V works. Change: drop or reword the row per platform. **Med / S / none.**

**T6 — The legend omits multi-select.** `ui.rs:1232` `fn field_keys(...)` lists twelve fixed rows plus `Binding::ALL`; `Ctrl+Space`, `Shift+↑/↓` and `Ctrl+Shift+C` are not `Binding`s, so the `[●3]` badge (`ui.rs:5786`) appears with no explanation. **Med / S / none.**

**T7 — `Alt+P` does nothing on a terminal under 100 columns, silently.** `ui.rs:3757` `if action == LauncherAction::ToggleSplit {` flips the flag with no width test, while `draw` refuses the pane at `ui.rs:5871` `&& width >= 100`. **Med / S / none.**

**T8 — `Ctrl+P` ignores `preview_layout = Split`.** `ui.rs:3924` `LauncherAction::Preview => {` → `start_preview(...)` unconditionally, though the panel sets the setting (`ui.rs:5593`). **Med / S / low.**

**T9 — Preview lines are cut, never wrapped, with no horizontal scroll.** `ui.rs:1195` `let clipped = elide_head(&safe, body_room);` → `ui.rs:8809` `format!("{}…", &s[..end])`. **Med / S / low.**

**T10 — Path browsing reads the directory on the thread that draws.** `ui.rs:4138` `let Ok(read_dir) = std::fs::read_dir(dir_str) else {`, reached from `ui.rs:2205` `if self.try_browse_directory() {` inside `search()`. A large directory or a dead UNC mapping freezes the frame and the keyboard. Change: ask a worker (the previewer already does). **Med-high on network roots / M / medium.**

**T11 — `>ignore` writes a raw basename as a glob.** `ignore_edit.rs:64` `file_name.to_string()` — a `report[1].txt` writes a character class that matches `report1.txt`. **Low / S / low.** SPECULATIVE: whether the daemon re-reads per-directory `.rgyignore` (not verified here).

---

## 4. CLI / commands

**C1 — `rgy facts` is documented, parseable and unreachable.** `crates/cli/src/args.rs:869` `const SUBCOMMANDS: &[&str] = &[` does not contain `"facts"`, though the arm exists at `args.rs:946` `"facts" => Subcommand::Facts,` and the help advertises it at `args.rs:1670`. The word is appended to the query (`args.rs:1605` `query.push_str(other);`). User: the documented command searches for a file named "facts". Change: add the entry. **High / S / low.**

**C2 — The typo hint recommends the flag it just rejected.** `args.rs:603` `&& let Some(tip) = suggest_closest(long, KNOWN_LONG_FLAGS.iter().copied())` over a table that contains `args.rs:533` `"facts",` and `"formats"`, so `--facts` suggests `--facts` (distance 0); `--cpu` exists at `main.rs:157` and is absent from the table. **Med / S / none.**

**C3 — Exit codes are documented in a comment only, and 3 is undocumented.** `bins/searchctl/src/main.rs:22` `//! rg-compatible exit codes: 0 = matches, 1 = no matches, 2 = error.` versus `main.rs:426` `std::process::exit(3);`, and `rgxy/src/main.rs:281` `ExitCode::from(1)` collapses usage errors and "no match". Change: an exit-code block in `usage()`, 2 for rgxy's argument errors. **High / S / none.**

**C4 — `--version` answers a different program name than `--doctor`.** `main.rs:169` `rgy_engine::outln!("searchctl {}", env!("CARGO_PKG_VERSION"));` versus `rgx_cmd.rs:898` `rgy_engine::outln!("rgy {}", …)`; the usage's own first line is `args.rs:1653` `"searchctl [options] <query>`. **Med / S / none.**

**C5 — A large accepted surface is undocumented.** Missing from `usage()`: the model flags (`args.rs:571` onward — `--digest --dim --vocab --kind --tokenizer --pooling …`), the consent family (`--yes --allow-network --allow-share --address --peer --no-rerank`) and six MCP-hardening flags (`args.rs:767` `"--mcp-max-inline-bytes" => {` …), plus four of seven `tv` verbs (`args.rs:983` `"compact" => TvAction::Compact,`). **High / M / low** (text only).

**C6 — `--pick` hands fzf a bare list of paths.** The only injected flags are `crates/pick/src/lib.rs:128` `Separator::Nul => &["--read0", "--print0"],` and `lib.rs:728` `fn order_args(...)` → `&["--no-sort"]`; everything else is the user's `--fzf-arg` (`main.rs:744`). User: picking between same-named files means opening them. Change: default `--preview`/`--preview-window` when the binary is fzf and no `--preview` was given, with an explicit opt-out. **High / M / low.**

**C7 — `rgxy --doctor` is first-argument-only and cannot see what breaks a start.** `rgxy/src/main.rs:313` `Some("--doctor") => Ok(Request::Doctor),` so `rgxy --tui --doctor` errors; the report is stores only (`doctor.rs:231` `Some(endpoint) => Verdict::Note(format!("{endpoint:?}")),`). It never says whether `searchctl`/`rgx`/`fzf` are on PATH or which version, nor whether the daemon answers. Change: hoist it into `parse()` and add four rows. **High / M / low.**

**C8 — JSON output is unversioned where it is not the protocol's.** `rgx_cmd.rs:154` `rgy_engine::outln!("{{\"count\":{},\"adapters\":{}}}", …)` and `rgx_cmd.rs:884` (doctor's anonymous 15-field object), against the versioned `rgy_proto::RESULT_SCHEMA`. `--json` is parsed and unimplemented for `status`/`history`/`saved`. **Med / S-M / additive.**

**C9 — Three cheap commands the machinery already supports.** `rgy stars list|add|rm` (`bins/searchctl/src/commands.rs:180` `fn ensure_starred_indexed(…)` already reads the window's star set); `history --json` (`main.rs:353`) and `saved --json` (`main.rs:226`) exist as text only. **Med / S / none.**

---

## 5. Settings, stores, onboarding

**S1 — `settings.json` refuses eight keys `settings.tsv` writes.** The TSV renders `crates/launcher/src/settings.rs:878` `"scroll.fast"`, `:900` `"list.sort"`, `:905` `"tabs.plus"`, `:912` `"tabs"`, `:917` `"tab.{index}.label"`, `:920` `"tab.{index}.filters"`; `settings_json.rs:323` `return Err("is not a key this launcher knows".to_string());`. User: copying a documented line from the TSV into the hand-edited layer is refused, and tab count/names/filters can never be set from JSON. Change: the six missing arms with the validators `Settings::set` already has, plus `template()` entries. **High / S / low.**

**S2 — A broken `settings.json` is invisible everywhere and green in `--doctor`.** `settings_json.rs:51` `problems: vec![format!("settings.json was ignored: {reason}")]` — dropped by `tui_actions.rs:202`–`204` (only `held` and `settings` are taken), and `doctor.rs:160` reads only the TSV. User: one stray `{` disables every override, silently, and the diagnostic tool says "reads". Change: one vocabulary word, one start-up line, one window notice, one doctor finding. **High / M / low.**

**S3 — An import can write settings and then report that nothing was written.** `settings_store.rs:234` `save(path, &out)?;` followed by `:238` `Err(std::io::Error::other(format!(` — `settings.json now sets {}: that change was not saved` — reached from `export.rs:317` `.map_err(|err| format!("the settings were not written: {err}"))?;`. The panel then says "nothing was imported" while `settings.tsv` was replaced. Change: check `refused` first, or return `(written, refused)`. **High / S / low.**

**S4 — A hand-edited `settings.tsv` gets no diagnostics at all.** `settings.rs:964` `settings.set(key, value.trim());` discards the documented `bool`, and unreadable values keep the default silently. `overlay.widht` and `overlay.width<TAB>5000` both do nothing with no word, while the same mistake in JSON is reported. **Med / S / low.**

**S5 — An empty `settings.tsv` is blamed on a future version and then quarantined.** `settings_store.rs:78` `Settings::parse(&text).ok_or_else(|| {` / `:79` `"the settings file carries a version this launcher does not know"`, while `settings.rs:953` tests only `!text.starts_with(HEADER)`. A truncated file reports the wrong cause and the next save moves it to `.broken`. Change: `Ok(Settings::default())` for empty/comment-only text. **Med / S / low.**

**S6 — The bundle carries two of the launcher's six stores.** `export.rs:5` `//! The bundle: the settings and the stars in one file`, `:318` region. Missing: `usage.tsv` (frecency), `queries.tsv`, placement `state.json`, `.rgyignore` files, custom theme JSONs, and `settings.json` itself — so on the target machine the JSON still wins and S3's sentence is wrong for those keys. Change: bundle v2 with `@@rgx usage|queries|state|themes`; the parser already refuses unknown sections (`export.rs:213`). **Med / M / low.**

---

## 6. Wayland and the Linux platform

**W1 — The portal can never find its session, so every Wayland user is told "your compositor has no portal".** `wayland.rs:134` `"org.freedesktop.portal.GlobalShortcuts.CreateSession",` returns a **request** handle, and `wayland.rs:148` `let Some(session_path) = extract_portal_session_path(&token, &out.stdout) else {` / `:149` `say(PortalFailure::NoPortal);` demands a session path on line `:217` `if part.starts_with("/org/freedesktop/portal/desktop/session/") && part.contains(token)`. The session handle only arrives later, in `…GlobalShortcuts.Response`. User: the hotkey is dead and the note names the wrong cause, sending them to fix a compositor that is fine. Change: watch `…/request/<sender>` for `Response` and read the session from it. **High / M / medium.**

**W2 — The monitor filters on a path the signal is not emitted from.** `wayland.rs:181` `"--object-path",` / `:182` `"/org/freedesktop/portal/desktop",` while the file's own test spells the signal's origin: `wayland.rs:271` `"(objectpath '/org/freedesktop/portal/desktop/session/1/rgy', 'toggle', uint64 123, @a{{sv}} {{}})"`. A D-Bus match rule is exact on `path=`. User: even a successful bind yields a hotkey that never fires. Change: drop `--object-path` or filter the session path. **High / S / low.**

**W3 — The failure note is produced after the decision that could show it.** `gui.rs:1600` `let mut open_at_startup = options.show || options.smoke;` — only the X11 refusal forces a show (`gui.rs:1602`–`1603`); the portal runs at `gui.rs:1684` and its note is merely stored (`gui.rs:2432` `while let Ok(message) = state.notes.try_recv() {`). A shortcut-launched process on GNOME has no console, so nobody reads the stderr either. Change: `open_at_startup |= is_wayland_session() && options.hook`, or raise once on the first portal note. **High / S / low.**

**W4 — Two silent deaths around the same feature.** `wayland.rs:193` `let Ok(mut child) = cmd.spawn() else {` / `:194` `return;` breaks the module's own "said, not swallowed" contract; and when the portal is restarted the reader loop ends at `:199` and the command is reaped at `:208` `let _ = child.kill();`, leaving the hotkey dead for the rest of the session with no note and no retry. **Med / S-M / low.**

**W5 — The portal session is never closed.** `wayland.rs:39` `let pid = PORTAL_CHILD_PID.swap(0, Ordering::AcqRel);` … `kill(pid, SIGTERM)` kills the monitor but no `Close` is called, so a stale `rgxy` binding can linger in the desktop's shortcut list after quitting. **Med / S-M / low.**

**W6 — `--doctor` vouches for a mechanism it never exercised.** `doctor.rs:262` `(true, true) => "yes; hotkey via the GlobalShortcuts portal (gdbus present)".to_string(),` — `gdbus_on_path()` is the only evidence, and the W1 defect means the portal path never runs. Change: record the last arm and the portal outcome, and word the row as what was observed. **Med / S / low.**

**W7 — Under XWayland the X11 grab "succeeds" and hides the truth.** `gui.rs:1533` `match Arm::of(window.hwnd(), &settings.overlay.hotkey) {` runs unconditionally; `crates/launcher-x11/src/hotkey.rs:259` `if status != x::Success && status != 1 {` raises no note, yet native clients' keys never reach it; where the portal does bind, both mechanisms fire (`gui.rs:1688` plus the pump's `Event::Toggle`) and the window toggles twice. Change: skip the X11 arm on a Wayland session. **Med / M / medium.**

**W8 — The single-instance claim is keyed on `DISPLAY` first.** `crates/launcher-x11/src/sole.rs:167` `if let Some(d) = x_display.filter(|s| !s.is_empty()) {` — a launcher started without `DISPLAY` (compositor binding, systemd unit, XWayland off) forms a different name and becomes a second resident launcher with a second binding. **Low-med / S / low.**

---

## 7. Cross-face consistency defects

Both sides cited. The house treats these as defects.

**X1 — The terminal claims an answer is whole when it was cut, and cannot name the question it found nothing for.** Window: `bins/rgxy/src/gui.rs:6989` `// The answer stopped at the limit: the number is what the list` … `:6996` `words.shown_more_one,` guarded by `gui.rs:6981` `} else if rgy_proto::name_answer_is_complete(status.matches, LIMIT) {`; and `gui.rs:6979` `words.no_results_for.replace("{}", question)`. Terminal: `bins/search-ui/src/ui.rs:6539` `rgy_launcher::counted(self.total as u64, self.lang, text.result, text.results);` is the only count path. Same capped answer: "50 shown · there are more" vs "50 resultados"; a miss: "no results for “zebra”" vs "0 results". Fix: one helper in `rgy_launcher` that takes `(matches, limit)` and returns the sentence. **High / S / low.**

**X2 — The two faces teach different things on an empty field.** Window: `gui.rs:7065` `parts.push(words.empty_hint.to_string());` under `gui.rs:7063` (`> for commands · F1 for the keys`). Terminal: `ui.rs:6586` `text.terminal_prose_search.to_string()` ("every keystroke is a whole-disk search"). A terminal user is never told `>` or `/` exist. **High / S / none.**

**X3 — F1 is the key map in one face and the command table in the other.** Window: `gui.rs:4388` `const ROWS: &[HelpRow] = &[` with `HelpRow::Fixed("↑ ↓", Help::Move)` … and the mouse rows; Terminal: `ui.rs:4668` `let legend = Notice::menu(self.lang, self.runner.available(), &self.settings.bindings);` / `ui.rs:1083` `fn menu(lang: Lang, available: bool, bindings: &Bindings) -> Notice {`. Seventeen `help_*` words (`help_move`, `help_escape`, `help_newline`, `help_tab`, `help_click`, `help_wheel`, …) exist in both languages and are drawn in one face only, though the terminal answers those keys. Fix: move `ROWS`/`Help` into the model and render the terminal's panel from it, with the command list appended. **High / M / medium.**

**X4 — Two painted literals outside the vocabulary.** `crates/launcher-x11/src/render.rs:1367` `let cw = self.text_width("[cloud]", Face::Small);` and `bins/search-ui/src/ui.rs:6399` `" [cloud]"`; `gui.rs:7036` `parts.push("TV".to_string());` and `ui.rs:6551` `label.push_str(" · TV")`. Portuguese users read unexplained English on all faces. **Med / S / none.**

**X5 — The terminal's tab strip has no `+`.** Window: `crates/launcher-windows/src/paint.rs:2048` `/// The rectangle of the `+` that opens the dialog that creates a tab` (drawn and hit-tested); terminal: `ui.rs:5791` `let strip_line = self.strip_line();` — labels only, although the model already names the row (`text.rs:797` `settings_plus => "the + of the tabs"`). **Med / M / low.**

**X6 — The settings panel is not the same panel.** Window cuts values to 24 characters (`paint.rs:1553`), the terminal wraps them (`ui.rs:4744` `for piece in wrap(&line, width) {`); the terminal lists window-only rows `Setting::Width`/`Rows`/`Across`/`Down`/`Alpha`/`Zoom`/`Hotkey`/`Plus` (`ui.rs:4971`–`5022`) that change nothing it can show, and the window lists terminal-only rows. **Med / S / low.**

**X7 — The preview's details line exists on the glass only.** Window: `paint.rs:1435` `for detail in &preview.details {`; terminal: `ui.rs:5846` draws `p.title` then `p.lines`, and `bins/search-ui/src/preview.rs` builds every `Preview` with `..Preview::default()`. **Med / S / low.**

**X8 — A stale doc pointer.** `bins/search-ui/src/preview.rs:12` `//! The window has its own preview (`bins/rgxy/src/preview.rs`); this is the` — no such file; the window's preview is built in `gui.rs`. **Low / S / none.**

---

## 8. Additions worth making

Each reuses machinery that exists; each is one model function call away.

- **A1 — `rgy stars list|add|rm`** reuses `bins/searchctl/src/commands.rs:180` `fn ensure_starred_indexed` and `rgy_launcher::Stars` — the CLI already reads the window's star set and can neither list nor edit it. **High / S.**
- **A2 — `--json` for `status`, `history`, `saved`** reuses the doctor object (`rgx_cmd.rs:819`) and the existing `run_history` (`main.rs:353`) / `run_saved` (`main.rs:226`). **Med / S.**
- **A3 — fzf preview by default in `--pick`** reuses `crates/pick`'s `Separator`/`Order` args table (`pick/src/lib.rs:128`, `:728`) and the `Fzf` settings the launcher's picker already merges (`rgxy/src/main.rs:1008`). **High / M.**
- **A4 — `>status` / `>rgy <args>` in the command bar** reuses `crates/launcher/src/commands.rs:44` `COMMANDS` and the test that every command is an `Action` (`commands.rs:330`). **Med / M.**
- **A5 — Marks survive a hide** reuses `app.rs:1103` (marks are keyed by path) and `app.rs:541`. **Med / S.**
- **A6 — One completeness sentence for both faces** reuses `rgy_proto::name_answer_is_complete` and the `shown_more*` words the window already draws (`gui.rs:6981`). **High / S.**
- **A7 — One help table, two panels** reuses `gui.rs:4388` `ROWS` and the seventeen `help_*` strings. **High / M.**
- **A8 — A `hover` role** reuses `Theme`/`Palette`/`set_by_name` (`theme.rs:2019`) and the settings panel's colour rows. **Med / M.**

Rejected, and why: **animations** (a fade would need a timer on the window's thread — the tree already fought a frozen message loop over a blocked write, and the TUI cannot play them at all, so the faces would diverge by construction); **a tab-drag on Windows only** (same divergence, and `Ctrl+Shift+PageUp` already reorders); **a settings editor for every key in the GUI** (the panel's row list is already the source of truth and the file is the escape hatch — a second editor is a second place to be wrong); **a plugin/script hook for commands** (no external crates, and a command surface that can run arbitrary code is a different product).

---

## Top 10 by QoL/effort

1. **I1** — `Shift+Enter` and "open folder" have no key at all (`gui.rs:2937`–`2940`); one arm or one honest line.
2. **I2** — the tab menu teaches `Ctrl+W`, which deletes a word (`gui.rs:5231` vs `bindings.rs:284`); read the binding instead of the literal.
3. **T1** — PageDown in the TUI settings panel destroys the panel and pages the list (`ui.rs:6950` → `:7969`); answer the key in the arm.
4. **V1** — `dim` is text gated at the non-text floor (`theme.rs:1944`); one predicate, 12 palettes to lift.
5. **W1+W2** — the Wayland portal can never find its session and its monitor listens on the wrong path (`wayland.rs:217`, `:182`): the entire GlobalShortcuts path is dead code with a misleading note.
6. **X1** — the terminal never says an answer was cut or which question it answered (`ui.rs:6539` vs `gui.rs:6981`); a two-line helper.
7. **S2** — a broken `settings.json` is silent in both faces and green in `--doctor` (`settings_json.rs:51`, `doctor.rs:160`).
8. **C1** — `rgy facts` is documented, parsed and unreachable (`args.rs:869` vs `:946`); one array entry.
9. **V4** — the X11 preview draws at 13 units where the model reserved 18 (`render.rs:1761`); one constant.
10. **I3** — five answered keys missing from the help, multi-select among them (`gui.rs:2943`, `:3016`, `:3023`); five data rows.

**Themes I would fix as campaigns, not one-offs:** the contrast gate (V1–V3, V11 — one predicate, then palette data), the X11 paint parity set (V4–V8 — the model already owns every number X11 recomputes), and the "a key that does nothing says nothing" sweep (I1, I7, T7, W4 — four faces, one rule, four small patches).