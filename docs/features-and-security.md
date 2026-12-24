# Features, Semantic Search, MCP, and Security

Detailed overview of the `rgxy` launcher, adaptive backdrop sensing, colorblind
accessibility, the opt-in semantic arm, the embedded `rgx` MCP server, and the
format-adapter threat model.

For specific deep dives see:
- [CAS, Themes, Syntax Palettes, and Custom Icons](cas-and-customization.md)
- [Terminal Interface (`rgxy --tui`)](tui.md)
- [X11 GUI (`rgxy` on Linux and FreeBSD)](x11-gui.md)
- [Multilingual Architecture & Offline Fine-Tuning](finetune-multilingual.md)
- [MCP Security 3-Lite](mcp-security.md) · [MCP Routing & Training](mcp-rgx-training.md)
- [Supported Format Adapters](../FORMATS.md) · [Full Reference Manual](../MANUAL.md)

## Launcher (`rgxy`) and Settings

**Global shortcut (`Alt+Space`):** the default global shortcut on Windows,
Linux, and FreeBSD is a single registered chord — a passive `XGrabKey` of
`Mod1Mask` + `XK_space` on Linux/FreeBSD, or `RegisterHotKey(MOD_ALT, VK_SPACE)`
on Windows. It works while hidden and replays grabbed keys so `Alt+Space` still
reaches the window manager. The tray icon also opens it; `rgxy --no-hook` runs
without the global shortcut. If your window manager already claims `Alt+Space`,
the grab is refused (`BadAccess`) and the launcher reports it so you can pick
another chord in `settings.tsv`.

**Settings panel (`Ctrl+,`, `>settings`, `/settings`, or the tray):**

- Organized into **9 category tabs**: `General`, `Appearance`, `Vision`, `CAS`,
  `Search`, `Tabs`, `Shortcuts`, `Advanced`, and `All` (cycled via
  `Tab`/`Shift+Tab` or clicks).
- Live filtering (`/` or `Ctrl+F`), per-row reset to default (`Backspace`),
  modified-row dots (`●`), a 1-line description footer, and visual
  toggle/slider/swatch controls.
- Searchable live-preview pickers for **Theme**, **CAS Theme**, **CAS Syntax
  Palette**, **Icon Style**, and **Language** (126 languages).
- Hotkey grammar supports combos and lone-modifier double taps (`combo
  alt+space`, `double ctrl 400`, etc.).
- Configures `esc.clear` (two-stage `Esc` that clears the query first),
  `empty.show` (`"hint"`, `"recent"`, or `"stars"`), and `preview.layout`
  (`"overlay"` or `"split"`).
- **39 built-in WCAG-AA themes** across dark and light palettes (including
  dedicated `opal` and `notebook` CAS themes), plus `"auto"` OS light/dark
  switching (`overlay.theme.dark` / `overlay.theme.light`,
  `RGY_THEME_MODE=light|dark`) and custom WCAG-AA JSON themes in
  `~/.config/rgy/themes/*.json` (`%APPDATA%\rgy\themes\*.json` on Windows, or
  `RGY_THEMES_DIR`).
- Shared across the floating window (`overlay.theme`), terminal (`tui.theme`),
  `fzf` picker (`fzf.theme`), and independent CAS pane (`cas.theme`,
  `cas.syntax`).
- **Customizable icons**: `icons.style`, `icons.color`, drop-in `.png`/`.ico`
  files, and custom icon packs in `icons/`.

See [cas-and-customization.md](cas-and-customization.md) for the full CAS,
syntax palette, theme, and custom icon guide.

### Inside the window or TUI

- **Search & modes**: `Alt+M` / `>mode` cycles `Names` → `grep:` → `sem:` →
  `hybrid:` (`[GREP]`, `[SEM]`, `[HYBRID]` pills). `Tab` enters a folder,
  `Backspace` at a trailing slash pops the parent, and `~/` expands `$HOME`.
  Typing math expressions or `= <expr>` opens the offline multi-line **CAS**
  (symbolic algebra, calculus, ODEs, linear algebra, 126-language natural units,
  plain-text `.txt` drafts via `/cas-load` & `/cas-save`, independent
  `/cas-theme`, 12 code-editor `/cas-syntax` palettes, and portable `.cas-theme`
  skin bundles via `/cas-skin` & `/cas-skin-export`). `/icons` switches built-in
  icon styles or custom icon packs.
- **Preview & highlight**: `Ctrl+P` toggles overlay preview and `Alt+P` /
  `>split` toggles side-by-side split preview, with syntax and search-term
  highlighting plus adapter-backed previews for `pdf`, `docx`, `xlsx`, `xlsm`,
  `pptx`, `odt`, `ods`, `odp`, `epub`, and `zip`.
- **Multi-select & actions**: `Ctrl+Space` or `Shift+Up`/`Shift+Down` marks rows
  for batch `Ctrl+C` (newline-joined paths) or `Ctrl+D` (star toggle); `Esc`
  clears marks first. `Ctrl+K` opens the actions menu, `>` or `/` opens the
  interactive command and filter palette, `>theme` / `/theme` opens the
  live-preview theme switcher (`rgxy --theme <name>` overrides per session),
  `>edit` (`Ctrl+E`, or `Alt+Enter` in GUI) launches `$VISUAL`/`$EDITOR`,
  `>copy-content` copies preview text, `>save-tab` persists the current query as
  a tab, `Shift+Enter` opens the folder when the newline is bound to another key
  (`input.newline`, default `shift+enter`; `>folder` always works), and
  `>settings` opens the settings panel.

### Adaptive backdrop sensing (`>adapt`)

Right before showing the desktop window, Windows
(`GetDC` + `CreateDIBSection` + `StretchBlt`) and X11 (`XGetImage` guarded by a
silent `XSetErrorHandler`) sample the desktop pixels behind the launcher bar. A
pure `#![no_std]` analyzer computes:

- median luminance (with `138`/`118` hysteresis to avoid flicker),
- dominant hue and saturation, and
- texture variance (raising opacity over busy wallpaper or video).

This powers `adaptive.backdrop` (`off`, `suggest` one-click banner, or `auto`
chameleon palette) and `adaptive.strategy` (`harmony` or `contrast`). In
terminal (`--tui`) sessions, `>adapt` reports that desktop pixel capture is
unavailable in terminal mode.

### Colorblind accessibility & personal colors (`>vision`)

Built-in `#![no_std]` Viénot/Brettel simulation presets (`protanopia`,
`deuteranopia`, `tritanopia`, `achromatopsia`, `custom`), four high-legibility
surfaces (`deep-dark`, `slate`, `soft-light`, `high-contrast`), and 12 curated
high-visibility swatches (`vision.accent`, `vision.match`) let users pick the
colors they see best. WCAG AA/AAA contrast enforcement (`vision.aaa` for `7:1`),
CVD separation checks, and non-color cues (`vision.cues`: 4px selection bar and
matched-character underlines in GUI; ANSI underline in TUI) keep elements
distinguishable without relying on color alone.

### Platform backends & per-user registration

Nothing is registered in the administrator's account by the one-line installer
or `rgy-autostart`: the entry goes into your own session (Task Scheduler or
`HKCU` on Windows; systemd user unit, OpenRC/SysV/runit/desktop entry on Linux;
launchd agent on macOS; `rc.d`/desktop on FreeBSD). Running the command *is*
the consent — no dialog, no elevation.

OS-specific discovery backends (Windows MFT walk, Linux change feed, macOS
FSEvents feed, FreeBSD `getdirentries` walk) are compiled in and selected by
`cfg` at build time.

## The semantic arm

`rgy` finds documents by their **words**. It can also find them by their
**meaning**: every chunk is turned into a vector, a query is turned into a
vector, and the ones pointing the same way are returned.

```console
$ searchctl --semantic --rerank "chromatin remodeling"
0.73 eval/real-corpus/documents/406733.md:1
    lexical 0.00 · semantic 0.96 · rerank 1.00
```

Semantic search is **opt-in**, based on measurement: on the SciFact corpus the
semantic arm finds documents that share no words with the question, but it
regressed keyword queries (`nDCG@10` −0.099 dense, −0.031 hybrid) and pays a
cold start to load the model on every invocation. Lexical search remains the
default.

The model lives **inside the index**: `searchctl model` lists what an index
holds, and `searchctl model install` installs one (including offline custom or
fine-tuned ONNX models; see
[finetune-multilingual.md](finetune-multilingual.md)).

Highlights of the multilingual semantic stack:

- **126 natural languages** (all living languages with at least 10M native
  speakers, preserving the 57 legacy numeric IDs) across 7 script families.
- SentencePiece Unigram tokenization with multilingual E5/mMARCO and
  `gte-multilingual-base` ONNX models.
- RaBitQ FWHT quantization with SIMD Hamming search.
- Sub-millisecond (`< 1 ms`) Stage-2 multilingual ONNX Learning-to-Rank reranker
  (`multilingual_ltr_v1.onnx`, 99.95% pairwise accuracy / NDCG@5 = 0.9991).
- Deterministic `#![no_std]` language detection, modular `#![no_std]` ONNX
  vocabulary pruning, `.rgy-lora` fusion, on-device RankNet calibration, and a
  126-language `#![no_std]` launcher UI (`locales.rgyi18n`).
- `bpath-simd`-powered `#![no_std]` HNSW graph queries
  (`semantic_neighborhood`, `semantic_voronoi`, `semantic_path`), reusable
  8 B/arc `CompactGraph` + bidirectional `ALT` `SemanticGraph`, and 4-ary SoA
  `Heap4` Top-K / ANN queues across `rgy-name-core` and `rgy-ann`.
- Tesla Valve primary exact routing (`searchctl tv`, `--tv-dir`) with Voronoi
  clustering and Monge DAG extent coalescing.

See [MANUAL.md](../MANUAL.md#opt-in-retrieval-arms-lexical-vs-semantic) for all
flags, model digests, coverage checks, and verdict details.

## Security 3-Lite MCP server

`searchctl --mcp` exposes a JSON-RPC 2.0 Model Context Protocol server over
stdio with embedded `rgx 0.7.0` tools (`rgx_grep`, `rgx_multi_search`,
`rgx_outline`, `rgx_inspect`, `rgx_formats`, `rgx_tv`, `rgx_facts`,
`rgx_extract`), fast name discovery (`rgy_files`), multilingual hybrid retrieval
(`rgy_retrieve`), and `--mcp-profile compact` progressive tool discovery.

Default-on protections include canonical workspace root confinement
(lexical-first checking before filesystem probes), strict unknown-argument
validation, lookaround regex fallback in `rgx_grep` / `rgx_multi_search`,
`rgy_files` filtering (`root`/`glob`/`pattern`/`ext`/`type`), JSON wildcard
(`[*]`) & auto-sliced `artifact_query` inspection, sensitive-file denylists,
output secret redaction, elastic memory limits, and bounded frames. See
[mcp-security.md](mcp-security.md) and
[mcp-rgx-training.md](mcp-rgx-training.md).

## Untrusted files and the format adapters

**Name search never opens a file.** `invoice ext:pdf` is answered from the index
alone. **Content search does:** `grep:`, `regex:`, and `sym:` read the file, and
any file claimed by an adapter (PDF, `.docx`, zip, mail, etc.) is decoded **in
the same process** as `searchctl` or `searchd`, from bytes you may not have
written. Rust rules out most memory bugs, but a decoder can still panic, loop,
or allocate excessively on hostile input.

Current bounds:

- 4 MiB read cap per file.
- Archive nesting capped at 4 levels with 4,096 members per level.
- `OutputCap` on compression decoders (decompression bombs stop as they emit).
- Wall-clock budget across the whole search.

What is **not** bounded:

- There is no process isolation, no privilege drop, and no timeout on a single
  parse — a stalled parser hangs the process.
- `rgx-core` contains `unsafe` code in its codecs and memory-mapping paths.

For a tree you do not trust, turn the parsers off:

```sh
RGY_ADAPTERS=off searchctl --root ~/Downloads --count 'grep:invoice'
```

With `RGY_ADAPTERS=off`, no adapter is invoked: content search reads only raw
file bytes (still capped at 4 MiB), name search is unchanged, and plain-text
content search still works. Set it for the **daemon** at startup too — `rgxy`
and `searchctl --daemon` inherit `searchd`'s environment, not their own. See
[MANUAL.md](../MANUAL.md#5-security-untrusted-files--format-adapters) and
[FORMATS.md](../FORMATS.md).

If the corpus is actively hostile, no in-process setting is enough: run the
search in a container, a VM, or a separate unprivileged account.
