# rgxy in a terminal

`rgxy --tui` is the launcher's other face. On Windows, Linux and FreeBSD a
bare `rgxy` opens the floating window (the last two share the X11 backend);
`--tui` is an alternative there and the launcher itself on macOS (and the
fallback on any machine with no X display). Both faces use the same model,
the same daemon client and — since the `Runner` seam — the same actions.

## The actions, carried out

The terminal used to *describe* what it could not do: `>copy` printed the
path and said it owns no clipboard, `>folder` printed the folder and said it
cannot open one, `>settings` printed where the file is. It now carries the
actions out through `rgy_search_ui::Runner`, which `bins/rgxy/src/tui_actions.rs`
implements from the platform backend the window uses:

| action | key | what it does |
|---|---|---|
| open | `Ctrl+O`, `>open` | opens the selected path with the platform's default program; the session stays |
| edit | `Ctrl+E`, `>edit` | launches `$VISUAL`/`$EDITOR` detached on the selected file (`Ctrl+E` triggers when unbound in `settings.tsv`) |
| open folder | `Shift+Enter`, `>folder` | opens the folder that holds it (Explorer selects the file on Windows). `Shift+Enter` works only where the terminal reports Shift on Enter (the Windows console does) **and** `input.newline` names another key (the default `shift+enter` inserts a line break instead); most POSIX terminals send the same byte as plain `Enter`, so use `>folder` there. `Ctrl+Enter` and `Alt+Enter` do nothing in the terminal |
| copy path | `>copy` | puts the path (or newline-joined marked paths via `Ctrl+C` when rows are marked) on the clipboard — Win32 clipboard on Windows, OSC 52 to `/dev/tty` on unix |
| copy content | `>copy-content` | copies the bounded file or adapter preview text of the selected result to the clipboard |
| preview | `Ctrl+P`, `>preview` | shows the head of the file over the results (with syntax/search-term highlighting via `rgy_launcher::highlight::highlight_line` and adapter previews for `pdf`, `docx`, `xlsx`, `xlsm`, `pptx`, `odt`, `ods`, `odp`, `epub`, `zip`). Read on the machine's thread (`reading…`) so the frame never stalls |
| split preview | `Alt+P`, `>split` | toggles side-by-side split-pane live preview (`preview.layout`: `"overlay"` vs `"split"`) tracking the active selection |
| search mode | `Alt+M`, `>mode` | cycles search mode (`Names` → `grep:` → `sem:` → `hybrid:` → `Names`) and displays `[GREP]`, `[SEM]`, `[HYBRID]` header pills |
| save tab | `>save-tab` | saves the active query and filters as a persistent tab in `settings.tsv` |
| actions menu | `Ctrl+K`, `>menu` | an interactive menu of the actions the selected result offers |
| settings | `Ctrl+S`, `>settings` | an editable settings panel, written back to `settings.tsv` |
| theme | `>theme`, `/theme` | opens the interactive live-preview theme switcher (accepts an optional filter, e.g. `/theme dracula` or `/theme catppuccin`) |
| CAS theme | `/cas-theme` | sets an independent CAS theme (`inherit`, `opal`, `notebook`, or any of the 39 built-in / custom WCAG-AA themes) |
| CAS syntax palette | `/cas-syntax`, `/cas-palette` | selects one of the 12 code-editor syntax palettes (`one-dark`, `tokyo-night`, `dracula`, `catppuccin`, `monokai`, `gruvbox`, `nord`, `solarized`, `github`, `rose-pine`, `kanagawa`, `theme`) for CAS expressions and results |
| CAS drafts | `/cas-save`, `/cas-load`, `/cas-open` | saves or opens plain-text `.txt` / `.cas` calculation drafts |
| icons | `/icons`, `/icon-style`, `/cas-icons` | selects built-in icon style (`system`, `minimal`, `classic`, `rounded`, `mono`, `text`, `hidden`) or a custom pack in `icons/` |
| CAS skins | `/cas-skin`, `/cas-skin-export` | imports or exports portable `.cas-theme` ZIP skin containers (theme colors, syntax palette + overrides, and icon assets) |
| vision | `>vision` | opens settings focused on colorblind accessibility profiles, surfaces, and personal high-visibility colour swatches |
| adapt | `>adapt` | in GUI sessions adapts to sampled desktop colours; in `--tui` honestly notes that terminal sessions cannot capture desktop pixels behind the window |
| daemon | `>daemon` | registers the daemon at login and starts it now, with the same tool the window uses. The panel says it is starting and the tool's last word lands on it; on a host with no tool for it the panel names the command to type |
| paste | `Ctrl+V` | inserts the clipboard's text into the field; bracketed paste from the terminal works too |
| choose | `Enter` | prints the selected path to stdout and leaves (or copies the clean answer when evaluating `= <expr>`), so `rgxy --tui` can still be piped onward |

`Ctrl+C` asks whether to leave — in a terminal that is what the key means,
and the box answers **stay** unless `y` (or `←` and `Enter`) says otherwise,
so a habitual press never loses the session. With rows marked, `Ctrl+C`
copies their paths instead. On a
terminal that started without a `Runner` (the older library entry points),
every action keeps its old, honest notice: the words say what the face
really did rather than claiming a machine it does not have.

A process that is ended from outside (`kill`, a closing terminal) runs no
cleanup of its own, so on unix the interface gives the terminal back when a
`SIGTERM`, `SIGHUP` or `SIGINT` arrives and then dies as the signal said:
the shell is left cooked, on its own screen, with the mouse and the paste
off. On Windows a process that is ended runs no handler at all.

The actions menu lists what `rgy_launcher::Action::for_kind` offers for the
selected row: an image or a folder does not get the preview, exactly as in
the window. With no result selected, `Ctrl+K` shows the **legend** instead:
the commands with the key that does each one, and the keys the field
answers to — the ones you bound (with the words the model owns, the same
words the window's help panel uses) and the platform's own. A key the user
cannot find is a key the user does not press.

The settings panel shares `rgy_launcher::SETTINGS` with the window, grouped
into 9 category tabs (`General`, `Appearance`, `Vision`, `CAS`, `Search`, `Tabs`,
`Shortcuts`, `Advanced`, `All` via `Tab`/`Shift+Tab`), with live row filtering
(`/` or `Ctrl+F`), per-row reset (`Backspace`), modified markers, manual refresh
(`F5` or `r`), and a description footer. In `Advanced`, read-only `Daemon` and
`Index` summary rows stay always visible (without turning on the `Advanced`
toggle), show `service`/`local` origin for Windows service indexes under
`%ProgramData%\rgy\`, and copy the `.idx` path on `Enter`; `IndexDelete` is
wired in `TuiActions` strictly to the writable per-user cache (never touching
the read-only Windows service index). Rows
cover theme (including `"auto"`, `overlay.theme.dark`, and `overlay.theme.light`),
language (`126` languages), width, rows, position, translucency, zoom, hotkey,
double-tap window, adaptive backdrop (`adaptive.backdrop`, `adaptive.strategy`),
colorblind accessibility (`vision.profile`, `vision.surface`, `vision.accent`,
`vision.match`, `vision.aaa`, `vision.cues`), terminal theme, picker theme,
picker arguments, `empty.show` (`"hint"`, `"recent"`, or `"stars"`),
`preview.layout` (`"overlay"` or `"split"`), `esc.clear`, `scroll.fast`,
restore defaults, and all customizable keybindings (delete word, delete word
forward, clear, select all, caret start/end, word left/right, query history, tab
navigation, and star toggle). `↑`/`↓` move, `←`/`→` and `Enter` step a value,
`Esc` exits filtering or closes, and every step writes the file. Theme rows show
dark/light badges and colour swatches (including the theme's accent swatch);
change the terminal theme or vision settings and the frame wears them
immediately.

The rows are one list, in the model (`rgy_launcher::SETTINGS`), and both
faces draw it: the window's picture and the terminal's rows are the same
rows in the same order, and a row that is in one of them and not in the
other is a setting the user reaches from one face only. The zoom is the
window's picture — the terminal has no picture, and the row writes the
setting the window draws at.

A key row is a **capture**: the panel waits for the key that will do the
thing, and a key the launcher does not know is refused with a sentence —
the user pressed the wrong key, not the wrong action. `Esc` gives the
capture up and leaves the panel as it was.

## The queries you used before

`Ctrl+↑` and `Ctrl+↓` walk the queries the user used before, in the
terminal as in the window. A query is kept when a result of it was
opened — not when it was only typed — `Ctrl+↑` brings the last one back
and `Ctrl+↓` the next, and past the newest the field goes back to what
the user was typing. The list and the walk are the model's
(`rgy_launcher::Queries`) and the file is the binary's (`queries.tsv`,
beside the usage history): the terminal reads it before the screen comes
up and writes it on a thread of its own, so a store whose lock is held
for seconds never holds the frame, and the word about a write that failed
is said when the session ends.

## What the field takes

The field is one line and the frame is painted one row at a time, so a
character that the terminal reads as something other than text cannot be
in it: a pasted line break would put the rest of the row on the row
below, and a pasted escape would be the terminal's own — `\e[2J` would
clear the screen the user is looking at. Such a character is the
separator between two words: it becomes a space, and the words stay two
words. The same characters are not a query either — the shared history
refuses a query that carries one.

## The rows

A row is the name and the folder that holds it, and the name is cut by
the model's own rule — in the middle, the end of the name kept whole,
the way the window cuts it — so the two faces show the same name. The
room is measured in cells: a CJK ideograph is two cells wide, and a
name that does not fit keeps its head (`一文.txt`, not `…t`). The
characters the query matched are picked out in the matched colour, and
they are picked out the same way in both faces.

What the frame shows is what the terminal may be shown: a name, a
folder, a preview's line and a setting's value come from the disk or
from a file you edited by hand, and the terminal reads an escape in
them as an escape. A character that is not text is a space, and a whole
escape sequence goes — a row with `ESC[2J` in its name would otherwise
clear the screen you are looking at, and a preview of a file with
colours in it would run them. A sequence that a piece boundary breaks in
two loses only the half in each piece: the rest is shown, never run.

The path the terminal prints when you choose a result is **data**, not a
picture: it goes to the next program in the pipe, exactly as it is.

## Clipboard on unix

The X11 clipboard belongs to the window's display connection, which a
terminal session does not have. The terminal writes OSC 52 — the escape
sequence a terminal understands — straight to `/dev/tty`, with base 64 done
in the tree. No `xclip`, no `wl-copy`, no X connection and no helper that
can hang the interface. A terminal that does not implement OSC 52 ignores
the bytes, so the notice says what the terminal did — it wrote the path to
the terminal's clipboard — and not that the clipboard has it. Reading the
clipboard back is the terminal's own bracketed-paste job; `paste_text`
answers `None` on unix rather than pretending, and `Ctrl+V` says so.

On Windows the runner asks the Win32 clipboard directly, which needs no
window to be open, so copy and paste both work there — and the clipboard
really has the path, so the notice says so.

The word is the machine's: the runner asks the interface for the sentence
that describes what it did, and the interface shows it. A face that cannot
carry an action out must not claim it did.

## Productivity, preview, and navigation

- **Offline CAS, syntax palettes & drafts**: typing math expressions or
  `= <expr>` evaluates symbolic algebra, calculus, ODEs, linear algebra,
  number bases, and 126-language units locally with two-column output,
  truecolor code-editor syntax highlighting (`cas.syntax`), independent CAS
  theming (`cas.theme`), and plain-text `.txt` draft persistence (`/cas-save`,
  `/cas-load`); `Enter` copies the clean value. See
  [cas-and-customization.md](cas-and-customization.md).
- **Split-pane, highlighted & adapter previews**: `Alt+P` / `>split` (or
  `preview.layout` `"split"` vs `"overlay"`) opens a side-by-side live preview
  tracking the active row. Lines are highlighted with
  `rgy_launcher::highlight::highlight_line` for language syntax and query
  matches, and `rgy_adapters` renders document/archive previews for `pdf`,
  `docx`, `xlsx`, `xlsm`, `pptx`, `odt`, `ods`, `odp`, `epub`, and `zip`.
- **Search mode cycling**: `Alt+M` / `>mode` cycles `Names` → `grep:` →
  `sem:` → `hybrid:` → `Names`, showing `[GREP]`, `[SEM]`, or `[HYBRID]`
  badges in the header.
- **Multi-select & batch actions**: `Ctrl+Space` or `Shift+Up`/`Shift+Down`
  toggles row marks (`[●N]` badge); `Ctrl+C` copies newline-joined marked paths
  when marks exist (otherwise opening the exit dialog), `Ctrl+D` batch-toggles
  stars on marked paths, and `Esc` clears marks before closing or exiting.
- **Quick directory browsing**: `Tab` on a folder enters its path (`dir/`),
  `Backspace` at a trailing slash pops to the parent directory, and `~/...`
  expands `$HOME`.
- **Empty bar mode (`empty.show`)**: configures what an empty query bar
  displays before typing — `"hint"` (default), `"recent"` (recent items), or
  `"stars"` (starred paths).

## Themes

In `0.2.0`, the launcher ships **37 built-in WCAG-AA themes** across dark and
light palettes: `warm`, `midnight`, `dark-cool`, `light`, `high-contrast`,
`nord`, `dracula`, `gruvbox`, `solarized`, `tokyo-night`, `everforest`,
`catppuccin`, `solarized-light`, `catppuccin-macchiato`, `catppuccin-frappe`,
`catppuccin-latte`, `tokyo-night-storm`, `tokyo-night-day`, `gruvbox-light`,
`everforest-light`, `rose-pine`, `rose-pine-moon`, `rose-pine-dawn`, `kanagawa`,
`one-dark`, `one-light`, `monokai`, `github-dark`, `github-light`, `ayu-dark`,
`ayu-mirage`, `synthwave`, `oled`, `high-contrast-light`, `evangelion`,
`evangelion-modern` and `evangelion-mono`.

Three ways select or extend themes without stepping through every row in
settings:

- **`>theme` / `/theme`** opens an interactive live-preview theme switcher
  inside the terminal (with an optional filter argument, such as `>theme dracula`
  or `>theme catppuccin`), displaying dark/light badges and accent colour
  swatches. `↑`/`↓` previews each candidate live on the frame, `Enter` saves
  the choice to `settings.tsv`, and `Esc` reverts to the palette it started with.
- **`rgxy --theme <name> --tui`** (or `--theme <name>` on any `rgxy` launch)
  applies `"auto"`, a built-in theme, or a custom JSON theme for the current
  session only, without altering `settings.tsv`.
- **Adaptive `"auto"` & custom JSON themes**: setting `tui.theme`,
  `overlay.theme`, or `fzf.theme` to `"auto"` (or `--theme auto`) tracks OS
  light/dark mode using `overlay.theme.dark` and `overlay.theme.light` (or
  `RGY_THEME_MODE=light|dark`). Custom user themes placed in
  `~/.config/rgy/themes/*.json` (`%APPDATA%\rgy\themes\*.json` on Windows,
  overridable via `RGY_THEMES_DIR`) are validated against WCAG-AA legibility
  and appear alongside the built-in templates.

In the terminal, `Palette` maps all **8 theme roles** — `background`, `text`,
`dim`, `accent`, `matched`, `good`, `selected` (for the highlighted row) and
`border` (for rules and boxes). On terminals without 24-bit colour, the ANSI-16
fallback respects palette polarity: light themes resolve to `Color::White` for
the background and `Color::Black` for `ink`, instead of forcing dark-on-dark or
light-on-light combinations.

## Accessibility & non-color cues

The same `vision.*` preferences apply directly to the terminal's active
`Palette` via `rgy_launcher::vision::apply_vision`, supporting preset profiles
(`protanopia`, `deuteranopia`, `tritanopia`, `achromatopsia`), `custom` surface +
personal accent/match swatch choices, and WCAG AAA (`7:1`) contrast enforcement
(`vision.aaa`). When `vision.cues` is enabled, matched filename segments are
wrapped with ANSI underline (`\x1b[4m...\x1b[24m`) so hits remain immediately
distinct even when colour contrast is limited or disabled (`NO_COLOR`).

## Verification

```sh
cargo test -p rgy-search-ui --lib
cargo test -p rgxy
cargo clippy --workspace --all-targets --locked -- -D warnings
```

`bins/search-ui/src/runner.rs` defines the seam and `NoRunner`;
`bins/rgxy/src/tui_actions.rs` implements it. The interactive menu, the
settings panel and the action outcomes are held by unit tests with a
recording `MockRunner`, so the parity is proven without opening a file or
writing the user's settings.
