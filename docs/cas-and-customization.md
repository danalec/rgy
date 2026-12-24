# CAS, Themes, Syntax Palettes, and Custom Icons

`rgxy` includes an offline, zero-dependency **CAS (Computer Algebra System)** inside the search bar across Windows (GDI), Linux & FreeBSD (X11), and the terminal interface (`rgxy --tui`), alongside independent CAS theming, 12 code-editor-inspired syntax color palettes, plain-text draft Save/Load, and customizable icons.

---

## 1. CAS (Computer Algebra System)

### Activation & Anti-Hijack Guardrails

CAS activates automatically when your query is clearly a mathematical expression, unit conversion, equation, or multi-line calculation (for example `2 + 2 * 10`, `diff(sin(x^2), x)`, `100 km to mi`, or a multi-line sheet using `Shift+Enter`).

- Prefixing with `=` forces CAS evaluation even for ambiguous expressions (e.g. `=25+37`).
- If a matching file or folder exists in the search index (such as a folder named `25+37`), RGXY shows the search results on the left and keeps CAS in a non-blocking split pane rather than hijacking file search.
- Toggle CAS on or off as the first option in **Settings → CAS** (`calc.enabled` / `cas.enabled`).
- **Auto keep-open in CAS (`cas.keep_open`)**: enabled by default so clicking outside does not hide the bar while CAS is active; toggle it off inside **Settings → CAS** to restore normal auto-hide.
- **Custom CAS font (`cas.font` / `cas.font_size`)**: pick any installed font family via the searchable picker on **Enter** in **Settings → CAS → CAS font** (`EnumFontFamiliesExW` on Windows, `fc-list` on Unix with built-in preset fallback), featuring monospace (`mono`) badges, custom family input, live preview on navigation (`Esc` reverts), and a `(fallback)` tag if a configured or `.cas-theme` font is not installed. Explicit sizes (`10..=28` px or `auto`) integrate cleanly with `.cas-theme` skins.

### Multi-Line Scratchpad, Variables & User Functions

Press `Shift+Enter` (configurable via `input.newline`) to add lines. Every line re-evaluates reactively in top-to-bottom order and displays aligned results in the selectable right column:

```text
taxa = 0,15
desc(x) = x * 0,9
preco_final(v) = desc(v) * (1 + taxa)
preco_final(200)
```

- **Line references**: `ans` refers to the previous non-empty result; `line1`, `line2`, … reference specific lines.
- **Persistent personal prelude**: place reusable constants and functions in `calc.rgy` beside `settings.tsv`; they load automatically in every CAS session.
- **Decimal separator (`calc.decimal` / `cas.decimal`)**:
  - `"auto"` (default): follows the active tab's language preference (`tab.<n>.langs`) or UI language (comma for Portuguese/German/French/Spanish/etc., dot for English/CJK/etc.).
  - `"dot"`: always `.` as decimal separator.
  - `"comma"`: always `,` as decimal separator.
- **Copy & export**:
  - `Enter` / `Ctrl+Enter`: copies the last result (or the active selection in the right results box).
  - `/cas-copy` (or `/calc-copy`): copies all evaluated rows formatted as `expr = result`.

### Symbolic & Numerical Commands (SOTA CAS)

CAS runs completely offline inside `#![no_std]` `rgy-launcher`:

| Category | Commands |
|---|---|
| **Algebra & Simplification** | `simplify`, `expand`, `factor` (incl. quartic integer factorization), `ratsimp`, `radsimp`, `apart`, `together`, `collect`, `subst`, `equiv` / `verify`, `polyegcd`, `resultant`, `discriminant` |
| **Trig & Logarithms** | `trigexpand`, `trigreduce`, `logexpand`, `logcombine`, `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `sinh`, `cosh`, `tanh`, `ln`, `log`, `log2`, `log10`, `exp`, `sqrt`, `cbrt` |
| **Equations & Systems** | `solve` (linear, quadratic, cubic, quartic, symbolic, and 2-variable nonlinear systems), `nsolve`, `roots` |
| **Calculus & ODEs** | `diff` (incl. exact `d/dx ln(|u|) = u'/u`), `integrate` (indefinite, definite, improper & Gaussian), `limit` (directional & `±inf`), `taylor` / `series`, `pade`, `sum`, `prod`, `ode` (1st-order & non-homogeneous 2nd-order via Variation of Parameters), `laplace`, `ilaplace`, `tangent`, `extrema`, `arclength` |
| **Vector Calculus** | `grad`, `divergence`, `curl`, `laplacian`, `jacobian`, `hessian`, `wronskian` |
| **Optimization** | `minimize`, `maximize` |
| **Linear Algebra** | `det`, `inv`, `pinv`, `adjugate`, `trace`, `transpose`, `rank`, `rref`, `eigenvalues`, `eigenvectors`, `singularvals`, `lu`, `qr`, `cholesky`, `gramschmidt` / `orthonormal`, `nullspace`, `colspace`, `rowspace`, `kron`, `dot`, `cross`, `norm` |
| **Number Theory & Combinatorics** | `gcd`, `lcm`, `isprime`, `nextprime`, `prevprime`, `nthprime`, `primefactors`, `totient`, `modpow`, `modinv`, `crt`, `mobius`, `sigmadiv`, `jacobi`, `cfrac`, `bernoulli`, `stirling2`, `bell`, `nCr`, `nPr`, `fib`, `fact` |
| **Statistics & Bases** | `mean`, `median`, `stdev`, `variance`, `min`, `max`, `to bin`, `to hex`, `to oct`, `to dec` |
| **Plotting & Derivations** | `plot`, `polar`, `param`, `plot3d` (interactive anti-aliased 2D and 3D plots with pan, zoom, SVG/PNG export and clipboard copy — see [Plots](#plots)), `steps(diff\|integrate\|solve\|factor\|rref ...)` (step-by-step derivation) |
| **Units, Constants & Currency** | `dim(expr with SI units)` (dimensional SI unit algebra), `constants()` + 18 SI physical constants (`c_light`, `g_grav`, `h_planck`, `hbar`, `k_b`, `n_a`, `r_gas`, `e_charge`, `eps0`, `mu0`, `sigma_sb`, `g0`, `m_e`, `m_p`, `m_n`, `atm_pa`, `au_dist`, `ev_j`), offline cached currency conversions (`100 USD to BRL` via `currencies.json`) |
| **126-Language Natural Math & Units** | Built-in offline binary dictionary (`calc_vocab.rgyi18n`, 17,326 phrases across 94+ locales / 126 UI languages) supporting native digits (Devanagari, Arabic-Indic, etc.), CLDR units, SOV/RTL word order, and localized CAS commands (`derivar`, `integrar`, `fatorar`, `resolver`, `simplificar`, …) |

### Plots

CAS draws curves and surfaces inline, without leaving the search bar:

- `plot(f(x)[, g(x), ...][, x_min, x_max])` — Cartesian curves in `x`; without a range, `x` runs from `-10` to `10`.
- `polar(r(t)[, s(t), ...][, t_min, t_max])` — polar curves `r = f(t)`, drawn as `(r cos t, r sin t)`; the default `t` runs from `0` to `2π`.
- `param(x(t), y(t)[, x2(t), y2(t), ...][, t_min, t_max])` — parametric curves taken in pairs; the default `t` runs from `0` to `2π`.
- `plot3d(f(x, y))`, `plot3d(f, lo, hi)` (the same range on both axes) or `plot3d(f, x_min, x_max, y_min, y_max)` — the surface `z = f(x, y)`; both axes default to `-3..3`.

A call that cannot be drawn is refused on its own line, with one of five reasons: the arguments do not fit the plot's signature; the range's end must come after its start; the range is too narrow to be sampled at that size; the range is wider than the numbers the plot computes with; the curve has no value the plot can draw in that range. Ranges as narrow as `1e-10` and as wide as `1e308` do plot.

On Windows (GDI) and Linux/FreeBSD (X11) the picture is anti-aliased, in 2D and in 3D:

- **Hover**: shows an `(x, y)` readout.
- **Drag inside the plot**: pans a 2D plot and rotates a 3D surface.
- **Wheel over the plot**: zooms a 2D plot about the point under the pointer (`0.05x` to `50x`), and moves the camera of a 3D surface.
- **Double-click the plot**: resets the view; switching between plot kinds (for example, `plot` to `plot3d` or `polar`) also resets it.
- **Drag the plot's bottom edge**: sets its height (`64` to `480` px); double-clicking that divider, pressing `Alt+G`, or clicking the expand button at the plot's corner toggles the expanded plot.

**Export and clipboard** (Windows and X11 only):

- `/cas-plot-export [path]` (alias `/plot-export`) writes the plot as it is seen, at `960x540`. A path ending in `.png` is an image, anything else is SVG; with no path the native Save dialog opens with `cas-plot.svg` (or `cas-plot3d.svg`) in the drafts directory.
- `/cas-plot-copy` (alias `/plot-copy`) puts the PNG image on the clipboard, and `/cas-plot-copy-svg` (or `/cas-plot-copy svg`) puts the SVG. When a plot is visible, the copy button in the CAS header does the same (click for PNG, `Shift`+click for SVG). Both commands are in the `Ctrl+K` menu as **Export CAS plot** and **Copy CAS plot**.

**GPU acceleration for plots** (`calc.plot_gpu`, off by default) is the row of that name in **Settings → CAS**: it draws through OpenGL, with a library loaded only when the setting is on (`EGL` on Linux/FreeBSD, `WGL` on Windows), and falls back to the built-in CPU rasterizer whenever no GPU context is available.

In the terminal interface (`rgxy --tui`) 2D plots are drawn with Braille characters and a 3D surface as ASCII shading; there is no pan, zoom, export or clipboard copy there.

### CAS UX & Shortcuts

- **Draft dirty indicator**: header displays `CAS · <filename> •` whenever a loaded/saved draft has unsaved changes.
- **Quick save / load / LaTeX** (when CAS is active in Windows & X11):
  - `Ctrl+S`: overwrites the active draft directly (or opens the Save dialog when unnamed).
  - `Ctrl+O`: opens the draft picker / Open file dialog.
  - `Ctrl+Shift+L` or `/cas-latex`: copies the full evaluated sheet formatted as LaTeX.
- **Inline autocomplete, bracket matching & signature hints**: press `Tab` after a 2+ character identifier prefix (`diff`, `integ`, `c_l`, user-defined functions) to complete it; when no identifier completion matches (or when results are focused), `Tab` toggles focus between the expression input and the selectable results box. On Windows (GDI) and Linux/FreeBSD (X11), the matching parenthesis/bracket pair around the caret is highlighted inline in the CAS expression column. The footer shows live function signatures while typing inside `(...)` and active-line error diagnostics (`⚠ ...`).
- **Autosave**: when hiding the window with a non-empty CAS sheet, RGXY writes `<drafts_dir>/.last-session.txt` so it appears at the top of the recent drafts picker.
- **Drag-and-drop & CLI opening**: drop a `.cas-theme` file onto the bar (or pass it as a CLI argument) to import a skin; drop a `.cas` file (or `.txt` while CAS is open) to load a draft.

### Offline Currency Rates (`currencies.json`)

CAS performs zero network I/O on the launcher thread. Place a JSON cache file updated by your own script or server at `%APPDATA%\rgy\currencies.json` (Windows), `$XDG_CONFIG_HOME/rgy/currencies.json` or `~/.config/rgy/currencies.json` (Linux, macOS, FreeBSD, Haiku/Renku), or override with `RGY_CURRENCIES_FILE`:

```json
{ "base": "USD", "updated_unix": 1730000000, "rates": { "BRL": 5.80, "EUR": 0.92 } }
```

Use `RGY_CURRENCIES_TTL_SECS` to tune the freshness threshold (default `86400` seconds). Stale rates remain usable offline.

### Plain-Text Drafts (Load / Save)

Save and reopen multi-line calculations as clean UTF-8 plain text (`.txt` or `.cas`, up to 256 KiB, BOM-stripped, LF-normalized, binary NUL-rejected):

- **Header icon buttons** (Windows & X11): click the top-right **Load** or **Save** icon button in the CAS header (hover tooltips show the action; the active draft name appears as `CAS · <filename>`).
- **Slash commands** (Windows, X11, and TUI):
  - `/cas-save` — opens the native Save file dialog (Windows `GetSaveFileNameW`, Unix `zenity`/`kdialog`, or default drafts directory in TUI).
  - `/cas-save <name>` — saves directly to `<drafts_dir>/<name>.txt`.
  - `/cas-load` or `/cas-open` — opens a quick picker of saved drafts (with an option to browse any `.txt`/`.cas` file via the native Open dialog).
  - `/cas-load <path-or-name>` — loads a specific draft or path directly.
- **Default drafts directory**:
  - Windows: `%APPDATA%\rgy\cas-drafts\`
  - Linux / macOS / FreeBSD / Haiku/Renku: `$XDG_CONFIG_HOME/rgy/cas-drafts/` or `~/.config/rgy/cas-drafts/`
  - Override via `RGY_CAS_DRAFTS_DIR`.

---

## 2. Independent CAS Themes (`cas.theme`)

CAS can either inherit RGXY's theme or wear its own completely independent theme from all **39 built-in WCAG-AA themes** (including two dedicated CAS themes: `opal` — dark slate inspired by OpalCalc — and `notebook` — warm light paper) or any custom JSON theme in `themes/`:

- **Settings**: `Settings → Appearance → CAS theme` (`cas.theme`).
- **Slash command**: `/cas-theme [name]` (live preview with `↑`/`↓`, `Enter` saves, `Esc` reverts).
- **Special values**:
  - `"inherit"` (default): follows RGXY's active resolved theme.
  - `"auto"`: follows OS light/dark polarity using `overlay.theme.dark` / `overlay.theme.light`.
  - Any built-in or custom theme name (e.g. `"opal"`, `"notebook"`, `"tokyo-night"`, `"dracula"`).
- **Per-role colour overrides**: customize individual CAS colour roles in `settings.tsv` or `settings.json` with `cas.colour.background`, `cas.colour.text`, `cas.colour.dim`, `cas.colour.accent`, `cas.colour.matched`, `cas.colour.good`, `cas.colour.selected`, and `cas.colour.border`.

---

## 3. Code-Editor CAS Syntax Palettes (`cas.syntax`)

CAS syntax-highlights **both** the left expression pane and the right results column (numbers, hex/bin/oct literals, scientific notation, commands & functions, operators, variables & constants, units, and comments) using **12 code-editor-inspired syntax palettes**.

Every palette includes tailored color tables for **both dark and light CAS backgrounds** — switching between a dark CAS theme (`opal`, `dracula`) and a light CAS theme (`notebook`, `light`) automatically selects the matching high-contrast variant:

| Palette (`cas.syntax`) | Aliases | Inspiration |
|---|---|---|
| `one-dark` *(default)* | `onedark`, `atom` | Atom / VS Code One Dark & One Light |
| `tokyo-night` | `tokyonight`, `tokyo` | Tokyo Night & Tokyo Day |
| `dracula` | — | Dracula (dark & light) |
| `catppuccin` | `mocha`, `latte` | Catppuccin Mocha (dark) & Latte (light) |
| `monokai` | `sublime` | Monokai Pro / Sublime Text |
| `gruvbox` | — | Gruvbox Dark & Gruvbox Light |
| `nord` | — | Nord Frost & Aurora |
| `solarized` | — | Solarized Dark & Light |
| `github` | `gh` | GitHub Dark & GitHub Light |
| `rose-pine` | `rosepine`, `rose` | Rosé Pine & Rosé Pine Dawn |
| `kanagawa` | `wave` | Kanagawa Wave & Lotus |
| `theme` | `inherit`, `auto` | Derives syntax roles directly from the active CAS theme |

- **Settings**: `Settings → Appearance → CAS syntax palette` (`cas.syntax`) — shows a live colour swatch and cycles or opens the live-preview picker on `Enter`.
- **Slash commands**: `/cas-syntax [name]` or `/cas-palette [name]` (live preview with hex swatch summary `123 #hex · fn #hex · +- #hex · x #hex`), and `/cas-tokens` (`/cas-syntax-tokens`) for the interactive two-step per-token color picker (`number`, `command`, `operator`, `variable`, `unit`, `comment`, with live preview and swatch reset).
- **TUI (`rgxy --tui`)**: uses 24-bit truecolor spans when the terminal supports RGB, gracefully degrading to ANSI-16 or `NO_COLOR`.

---

## 4. Customizable Icons (`icons.*`)

You can customize icons across **search result rows** (folders, documents, images, videos, audio, applications, generic files, and specific file extensions) AND the **CAS header buttons** (Load / Save) in three layered ways:

### A. Built-in Icon Styles (`icons.style`)

Switch instantly from **Settings → Appearance → Icon style** (`icons.style`) or via `/icons [name]` (`/icon-style`, `/cas-icons`) with live preview:

| Style | Result Row Icons | CAS Load / Save Buttons |
|---|---|---|
| `system` *(default)* | Native OS icons (Windows Shell / X11 freedesktop PNGs) | Classic Open Folder & Floppy Disk |
| `minimal` | Clean geometric outline line-art | Minimalist up/down tray arrows |
| `classic` | Filled pixel-aligned retro vector icons | Classic Open Folder & Floppy Disk |
| `rounded` | Soft rounded theme-tinted icons | Rounded Open Folder & Floppy Disk |
| `mono` | Monochrome outline icons tinted to text/accent ink | Monochrome tray arrows |
| `text` | Compact typographic pills (`DIR`, `DOC`, `IMG`, `VID`, `AUD`, `APP`, `FIL`) | Localized text buttons (`Open`/`Save` or `Abrir`/`Salvar`) |
| `hidden` | No row icons (filenames sit flush left) | Localized text buttons (`Open`/`Save` or `Abrir`/`Salvar`) |

### B. Drop-in Custom `.png` / `.ico` Files

Drop any 8-bit non-interlaced `.png` or `.ico` file (up to 512 KiB; decoded purely in `#![no_std]` Rust with automatic alpha-weighted scaling for HiDPI) into your icons directory:

- **Windows**: `%APPDATA%\rgy\icons\`
- **Linux / macOS / FreeBSD / Haiku/Renku**: `$XDG_CONFIG_HOME/rgy/icons/` or `~/.config/rgy/icons/`
- **Environment override**: `RGY_ICONS_DIR=/path/to/icons`

Recognized automatic filenames:

| Filename | Target |
|---|---|
| `cas-load.png` / `cas-load.ico` | CAS header Load / Open draft button |
| `cas-save.png` / `cas-save.ico` | CAS header Save draft button |
| `folder.png` / `folder.ico` | Directory rows |
| `document.png` / `document.ico` | Document rows |
| `image.png` / `image.ico` | Image rows |
| `video.png` / `video.ico` | Video rows |
| `audio.png` / `audio.ico` | Audio rows |
| `application.png` / `application.ico` | Executable / application rows |
| `file.png` / `file.ico` | Generic file rows |
| `ext-<ext>.png` / `ext-<ext>.ico` | Specific file extension (e.g. `ext-rs.png`, `ext-pdf.png`, `ext-py.ico`) |

### C. Named Custom Icon Packs (`icons/<pack>/`)

Create a subfolder under your icons directory — e.g. `~/.config/rgy/icons/my-pack/` — with drop-in `.png`/`.ico` files and an optional `pack.json` (JSONC comments supported):

```jsonc
{
  // Fallback built-in style for any slot not overridden below
  "base": "minimal",
  // Optional tint color for vector/monochrome icons
  "color": "#7aa2f7",
  // Per-slot overrides: PNG/ICO path relative to this pack folder, or a short glyph/label
  "slots": {
    "cas-load": "open.png",
    "cas-save": "save.png",
    "folder": "folder.png"
  },
  // Per-extension overrides (with or without leading dot)
  "extensions": {
    ".rs": "rust.png",
    ".pdf": "pdf.png",
    ".md": "MD"
  }
}
```

Any valid pack folder is automatically discovered and listed inside **Settings → Icon style** and `/icons`!

### D. Direct Overrides in `settings.json` / `settings.tsv`

You can also override icon style, tint color, or any individual slot directly in `settings.json` (or `settings.tsv`):

```jsonc
{
  // Independent CAS theme & code-editor syntax palette
  "cas.theme": "opal",
  "cas.syntax": "tokyo-night",

  // Icon style (built-in name or custom pack folder name)
  "icons.style": "minimal",

  // Optional RGB tint for vector/monochrome/glyph icons ("auto" resets to theme)
  "icons.color": "#7aa2f7",

  // Per-slot overrides: either a .png/.ico path (absolute or relative to icons dir)
  // or a short Unicode glyph / text label (up to 8 characters)
  "icons.cas_load": "↗",
  "icons.cas_save": "↓",
  "icons.folder": "custom-folder.png",
  "icons.document": "DOC"
}
```

Supported slot keys:
- `icons.folder`
- `icons.document`
- `icons.image`
- `icons.video`
- `icons.audio`
- `icons.application`
- `icons.file`
- `icons.cas_load` (alias: `cas.icon.load`)
- `icons.cas_save` (alias: `cas.icon.save`)

**Precedence order** (highest wins):
1. Explicit per-slot / color overrides in `settings.json` / `settings.tsv`
2. Active named pack `icons/<pack>/pack.json` and files in `icons/<pack>/`
3. Root drop-in files in `icons/` (`<slot>.png`, `ext-<ext>.png`)
4. Built-in `icons.style` (`system`, `minimal`, `classic`, `rounded`, `mono`, `text`, `hidden`)

---

## 5. Portable `.cas-theme` Skin Containers (Export / Import)

Package your entire CAS visual setup — **theme colors**, **code-editor syntax palette** (including per-token `cas.syntax.*` overrides), **icon style & tint**, **custom icon glyphs**, and **embedded `.png`/`.ico` icon assets** — into a single portable **`.cas-theme`** file that you can back up or share with other users.

### Commands

| Command | Aliases | Action |
|---|---|---|
| `/cas-skin` | `/cas-skin-import`, `/cas-import`, `/import-cas-theme` | Opens the skin switcher with **3 built-in starter skins** (`Opal Classic`, `Notebook Ink`, `Tokyo Neon`), installed `.cas-theme` files (live in-memory preview on `↑`/`↓`, `Esc` reverts, `Enter` installs), plus Browse and Export rows. Passing a name or path imports and applies it directly. |
| `/cas-skin-export` | `/cas-export`, `/export-cas-theme` | Exports the current CAS theme, syntax palette + overrides, and active icon assets into a `.cas-theme` container compressed with pure `#![no_std]` RFC 1951 `DEFLATE` (falling back to `STORE` when smaller) via the native Save dialog (or directly to `<skins_dir>/<name>.cas-theme`). |
| `/cas-skin-remove` | — | Opens a picker to uninstall a `.cas-theme` archive and its unpacked `themes/cas-skin-<slug>.json` and `icons/cas-skin-<slug>/` files (or pass a name/slug directly). |
| `/cas-tokens` | `/cas-syntax-tokens` | Interactive picker to override or reset individual syntax roles (`number`, `command`, `operator`, `variable`, `unit`, `comment`). |
| `/icon-slots` | `/cas-icon-slots` | Interactive picker to override any icon slot with a Unicode glyph or reset to default (or pass `<slot> <value>`). |
| `/cas-latex` | — | Copies the active evaluated CAS sheet formatted as LaTeX (`Ctrl+Shift+L` in CAS mode). |

### Default Skins Directory

- **Windows**: `%APPDATA%\rgy\cas-skins\`
- **Linux / macOS / FreeBSD / Haiku/Renku**: `$XDG_CONFIG_HOME/rgy/cas-skins/` or `~/.config/rgy/cas-skins/`
- **Environment override**: `RGY_CAS_SKINS_DIR=/path/to/cas-skins`

### Container Structure (`.cas-theme`)

A `.cas-theme` file is a standard ZIP archive supporting both uncompressed `STORE` (method 0) and RFC 1951 `DEFLATE` (method 8) on both read and export (with pure `#![no_std]` `deflate_raw` / `inflate_raw`). Overwriting an existing installed skin or unpacked file creates a `.bak` backup automatically.

```text
my-neon.cas-theme (ZIP)
├── skin.json
└── assets/
    ├── cas-load.png
    ├── cas-save.png
    ├── folder.png
    └── ext-rs.png
```

Example `skin.json`:

```json
{
  "format": "rgy-cas-theme-v1",
  "name": "Opal Neon",
  "author": "your-name",
  "description": "Dark slate CAS skin with Tokyo Night syntax and custom icons",
  "theme": {
    "template": "opal",
    "colors": {
      "background": "#232537",
      "text": "#EAEEF7",
      "dim": "#9BA3BC",
      "accent": "#6CC9F5",
      "matched": "#F5C26B",
      "good": "#7CE0A3",
      "selected": "#393D5A",
      "border": "#4A5073"
    }
  },
  "syntax": {
    "preset": "tokyo-night",
    "overrides": {
      "number": "#FF9E64",
      "command": "#7AA2F7",
      "operator": "#89DDFF",
      "variable": "#BB9AF7",
      "unit": "#9ECE6A",
      "comment": "#787C99"
    }
  },
  "icons": {
    "style": "minimal",
    "color": "#7AA2F7",
    "tint_mono_png": true,
    "slots": {
      "cas-load": "assets/cas-load.png",
      "cas-save": "assets/cas-save.png",
      "folder": "assets/folder.png"
    },
    "extensions": {
      "rs": "assets/ext-rs.png"
    }
  },
  "style": {
    "font_family": "Cascadia Mono",
    "font_size": 14,
    "border_radius": 12,
    "opacity": 245,
    "background_pattern": "grid"
  }
}
```

Supported `style` fields (all optional): `font_family`, `font_size` (`8..=36`), `border_radius` (`0..=24` px), `opacity` (`80..=255`), and `background_pattern` (`"none"`, `"grid"`, `"dots"`, `"ruled"`). Monochrome `.png`/`.ico` icon assets are automatically tinted when `tint_mono_png` is `true` (default) and cached at scaled target sizes in both Windows GDI and X11.

### Per-Token Syntax Overrides (`cas.syntax.*`)

Both `.cas-theme` skins and `settings.json` / `settings.tsv` support optional per-token colour overrides layered on top of the active `cas.syntax` preset:

- `cas.syntax.number`
- `cas.syntax.command`
- `cas.syntax.operator`
- `cas.syntax.variable`
- `cas.syntax.unit`
- `cas.syntax.comment`

Set any role to a hex colour (e.g. `"#ff9e64"`) or `"auto"` to revert that token to the preset default.

### Security & Validation on Import

Every `.cas-theme` container is validated in `#![no_std]` Rust before any file is written to disk:
- Entry count capped at `64`; per-asset size capped at `512 KiB`; total unpacked size capped at `4 MiB` (`128 KiB` for `skin.json`).
- Strict relative path checks reject `..`, leading `/`, backslashes `\`, NUL bytes, and control characters.
- CRC-32 checksums are verified on every entry.
- Custom 8-role themes must pass WCAG-AA legibility checks.
- Embedded assets must be valid 8-bit PNG or ICO images under `assets/`.

When imported, custom theme colours are unpacked to `themes/cas-skin-<slug>.json`, embedded icon assets are unpacked to `icons/cas-skin-<slug>/` with an auto-generated `pack.json`, the `.cas-theme` archive is copied into `cas-skins/`, and the skin activates immediately.

