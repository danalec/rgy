# rgy

Whole-filesystem name search and content search in one stack. It indexes the
names on your disks once, then answers **which file?** and **what is inside
it?** in a single query, with rgx's content engine underneath.

[![rgy -- a demo on YouTube](https://img.youtube.com/vi/bLDYOjMUQGs/hqdefault.jpg)](https://www.youtube.com/watch?v=bLDYOjMUQGs)

```sh
searchctl --root ~ "invoice ext:pdf"      # which file
searchctl --root ~ "invoice grep:tesla"   # and what is inside it
```

## See it work

Two faces, one daemon. Click either one to watch it move.

[![the rgxy window over the daemon: multi-tab strip with pinned All, Code [grep] (7), Docs [hyb] (4), and Cloud tabs, the content query "tv_runtime", latency sparkline, starred and [cloud] results, and the split syntax-highlighted preview on the right](docs/screenshots/gui-filters.png)](docs/videos/gui-filters.mp4)

[![the terminal interface on Linux talking to a live daemon: multi-tab strip with mode badges and accent colors, the content query "render", latency sparkline and timings, ranked results on the left, and the split syntax-highlighted preview on the right](docs/screenshots/rgxy.png)](docs/videos/term-tui.mp4)

## Install

The current release is **0.6.0**, and the crates are at **0.6.0**. The
[release page](docs/release-0.6.0.md) is the changelog.

**One line** installs the tool, the daemon and the launcher:

```sh
# Windows
irm https://raw.githubusercontent.com/danalec/rgy/main/install.ps1 | iex

# Linux, macOS and FreeBSD
curl -fsSL https://raw.githubusercontent.com/danalec/rgy/main/install.sh | bash
```

The installer picks the archive for your machine, verifies its SHA256 against
a digest pinned in the installer, unpacks the binaries into `~/.local/bin`
(or `%LOCALAPPDATA%\Programs\rgy` on Windows), adds that directory to your
PATH, and registers the daemon to start at login. Add `--uninstall` (or
`-Uninstall` on Windows) to take all of that back out. Nothing is elevated
and nothing asks: the entry goes into your own session.

**From a package manager:**

| platform | manager | command |
|---|---|---|
| Windows | [Scoop](https://scoop.sh/) | `scoop bucket add danalec_scoop-alts https://github.com/danalec/scoop-alts` · `scoop install danalec_scoop-alts/rgy` |
| Arch Linux | [AUR](https://aur.archlinux.org/packages/rgy-search-bin) | `yay -S rgy-search-bin` |
| macOS | [Homebrew](https://github.com/danalec/homebrew-rgy) | `brew tap danalec/rgy` · `brew install rgy-search` |
| any | crates.io | `cargo install rgy-search --version 0.4.2` |

The AUR has three binary packages — `rgy-search-bin` (installs the build your
computer runs from the universal archive), `rgy-search-avx2-bin` (pinned AVX2)
and `rgy-search-znver4-bin` (pinned AMD Zen 4). They conflict, because all
three install `/usr/bin/searchctl`: pick one.

One manifest lives in this repository and is not published as a package yet:
`.winget/` (submission
[#474460](https://github.com/microsoft/winget-pkgs/pull/474460) awaiting a
moderator; it installs the Windows installer, with the daemon as a service).
`winget install danalec.rgy-search` installs nothing until it merges. The
[manual](MANUAL.md#the-packages) says the state of each one plainly.

**From the installer (.exe or .msi)** — the Windows release carries both an
interactive setup bundle (`rgy-<version>-x86_64-setup.exe`,
`rgy-<version>-aarch64-setup.exe`) and standalone MSIs
(`rgy-<version>-x86_64.msi`, `rgy-<version>-aarch64.msi` for WinGet and
enterprise deploys): Program Files (or a folder of yours), the build your
computer runs where the command is found, and the daemon as a **Windows
service** that runs before you sign in and is not stopped by a sign-out. One
UAC prompt, at install — the only place rgy asks, because a service cannot be
installed any other way. The
[manual](MANUAL.md#windows-setup--msi-service) has it.

**From the release** — the archive carries the binaries, the `rgy` alias and
the documents, and needs neither Rust nor a compiler:

| platform | archive |
|---|---|
| Windows x86_64 | `rgy-v0.4.2-x86_64-windows.zip` |
| Linux x86_64 | `rgy-v0.4.2-x86_64-linux.tar.gz` |
| FreeBSD x86_64 | `rgy-v0.4.2-x86_64-freebsd.tar.gz` |

The two x86_64 archives carry **all three builds** of that platform: the
portable one at the root, which every x86_64 CPU runs, and the AVX2 and Zen 4
ones under `avx2/` and `znver4/`. Nobody has to know which one their CPU is:
`rgy --cpu` says which build the machine runs, and the installers put that
one where the command is found.

The release carries fourteen archives in all — portable, AVX2, Zen 4 and
generic AVX-512 builds for Windows and Linux x86_64, aarch64 Windows and
Linux, static musl, FreeBSD, and both macOS architectures — beside a
`SHA256SUMS`. Each is built and smoked on the runner that has that platform.
`install.sh` picks the FreeBSD channel from `uname -s` by itself; there is
no login item there yet.

## Your first five minutes

Point it at a folder and give it a query in quotes:

```sh
searchctl --root ~ "invoice"
```

The first run walks the tree and builds an index of the names; later runs
reuse it for **30 minutes** (`--max-age` moves that window). Progress goes to
stderr, so it never pollutes output you pipe. The index lives in the platform
cache folder; `RGY_INDEX_DIR` moves its base.

A query is a list of words and **every word narrows the answer**:

| you write | rgy looks for |
|---|---|
| `invoice` | anything close to "invoice" — a typo still hits |
| `'invoice`, `^invoice`, `invoice$`, `=invoice` | contains / starts / ends / whole word |
| `"invoice pdf"` | contains the phrase, space and all |
| `!invoice` | anything **not** close to "invoice" |

Filters narrow by a property: `ext:`, `type:`, `size:`, `dir:`, `in:`,
`mtime:`, `re:`, `limit:`, `sort:`. Three operators look **inside** the file
with `path:line:text` output: `grep:` (literal), `regex:`, `sym:`.
`report|invoice` means "or", and a term with `*` or `?` globs the whole path.

An unknown `type:` fails closed: a warning on stderr, zero matches, exit 1.
Exit codes: **0** found something, **1** nothing matched, **2** the run
failed.

```sh
searchctl --root ~ "invoice" --count        # how many hits
searchctl --root ~ "invoice" --json         # one JSON object per hit
searchctl --root ~ "invoice" --limit 100    # more than the 50 default
```

The [manual](MANUAL.md) has the whole query language, every flag, the daemon
protocol and the pack store; [FORMATS.md](FORMATS.md) has what it reads
inside a file.

## The binaries

| binary | what it does |
|---|---|
| `searchctl` | the command-line tool — the one you type |
| `searchd` | the daemon: keeps the index warm between queries |
| `rgxy` | the launcher: a floating window on Windows, Linux and FreeBSD, the terminal interface on macOS |
| `rgy-autostart` | puts the daemon in place at login, and takes it out again |
| `rgy` | another name for `searchctl` — the same binary |

`searchctl` alone is enough for hand-typed queries: it walks the tree each
time, so it sees files created while the machine was off. The daemon is for
scripts and repeated searches; `rgxy` is its client, so the window is there
in milliseconds — it is asking an index that is already built.

```sh
searchd --root ~                                        # JSON requests, one per line
rgy-autostart install      # the daemon beside the tool, indexing your home
rgy-autostart status       # what is registered
rgy-autostart doctor       # what is registered, whether it is up, and what to do
rgy-autostart uninstall    # take it out
rgxy --query invoice       # one search, printed, and out
rgxy --tui                 # the terminal interface
```

**The window opens with Alt+Space.** That is the default global shortcut on
Windows, Linux and FreeBSD: one registered chord, not a double tap of a lone
modifier. On Linux and FreeBSD it is a passive `XGrabKey` of `Mod1Mask` +
`XK_space`; on Windows it is `RegisterHotKey(MOD_ALT, VK_SPACE)`. It works
while the window is hidden, and grabbed keys are replayed so Alt+Space still
reaches the window manager. The tray icon also opens it. `rgxy --no-hook`
runs without the global shortcut. On desktops whose window manager already
takes Alt+Space for the window menu, the grab is refused (`BadAccess`) and
the launcher says so; set another shortcut in `settings.tsv` there.

The settings panel (`Ctrl+,`, `>settings`, `/settings`, or the tray) organizes
settings into category tabs (`All`, `General`, `Appearance`, `Search & Tabs`,
`Shortcuts`, `Advanced`, cycled via `Tab`/`Shift+Tab` or clicks), supports live
filtering (`/` or `Ctrl+F`), per-row reset to default (`Backspace`), modified-row
dots (`●`), a 1-line description footer, visual toggle/slider/swatch controls,
and searchable live-preview pickers for **Theme**, **CAS Theme**, **CAS Syntax Palette**, **Icon Style**, and **Language** (126
languages). It can change the shortcut to a double tap of Control/Alt/Shift or
to another combo; the file spells it as `combo alt+space`, `double ctrl 400`, and
so on. It also configures `esc.clear` (two-stage `Esc` that clears the query
first), `empty.show` (`"hint"`, `"recent"`, or `"stars"` when the bar is
empty), `preview.layout` (`"overlay"` or `"split"`), **39 built-in WCAG-AA
themes** across dark and light palettes (including dedicated `opal` and
`notebook` CAS themes)—plus `"auto"` OS light/dark switching
(`overlay.theme.dark` / `overlay.theme.light`, `RGY_THEME_MODE=light|dark`) and
custom WCAG-AA JSON themes in `~/.config/rgy/themes/*.json`
(`%APPDATA%\rgy\themes\*.json` on Windows, or `RGY_THEMES_DIR`)—shared across
the floating window (`overlay.theme`), terminal (`tui.theme`), `fzf` picker
(`fzf.theme`), and independent CAS pane (`cas.theme`, `cas.syntax`), plus
**customizable icons** (`icons.style`, `icons.color`, drop-in `.png`/`.ico`
files, and custom icon packs in `icons/`). See
[docs/cas-and-customization.md](docs/cas-and-customization.md) for the full
CAS, syntax palette, theme, and custom icon guide.

Inside the window or TUI:
- **Search & modes**: `Alt+M` / `>mode` cycles `Names` → `grep:` → `sem:` →
  `hybrid:` (`[GREP]`, `[SEM]`, `[HYBRID]` pills); `Tab` enters a folder,
  `Backspace` at a trailing slash pops the parent, and `~/` expands `$HOME`;
  typing math expressions or `= <expr>` opens the offline multi-line **CAS**
  (symbolic algebra, calculus, ODEs, linear algebra, 126-language natural units,
  plain-text `.txt` drafts via `/cas-load` & `/cas-save`, independent
  `/cas-theme`, 12 code-editor `/cas-syntax` palettes, and portable
  `.cas-theme` skin bundles via `/cas-skin` & `/cas-skin-export`), and `/icons`
  switches built-in icon styles or custom icon packs.
- **Preview & highlight**: `Ctrl+P` toggles overlay preview and `Alt+P` /
  `>split` toggles side-by-side split preview, with syntax & search-term
  highlighting and adapter-backed previews for `pdf`, `docx`, `xlsx`, `xlsm`,
  `pptx`, `odt`, `ods`, `odp`, `epub`, and `zip`.
- **Multi-select & actions**: `Ctrl+Space` or `Shift+Up`/`Shift+Down` marks rows
  for batch `Ctrl+C` (newline-joined paths) or `Ctrl+D` (star toggle), and
  `Esc` clears marks first. `Ctrl+K` opens the actions menu, `>` or `/` opens
  the interactive command and filter palette, `>theme` / `/theme` opens the
  live-preview theme switcher (`rgxy --theme <name>` overrides per session),
  `>edit` (`Ctrl+E`, or `Alt+Enter` in GUI) launches `$VISUAL`/`$EDITOR`,
  `>copy-content` copies preview text, `>save-tab` persists the current query as
  a tab, `Shift+Enter` opens the folder when the newline is another key's
  (`input.newline`, default `shift+enter`; `>folder` always works), and
  `>settings` opens the panel.
- **Adaptive backdrop sensing (`>adapt`)**: right before showing the desktop
  window, Windows (`GetDC` + `CreateDIBSection` + `StretchBlt`) and X11
  (`XGetImage` guarded by a silent `XSetErrorHandler`) sample the desktop pixels
  behind the launcher bar. A pure `#![no_std]` analyzer computes median
  luminance (with `138`/`118` hysteresis to avoid flicker), dominant hue and
  saturation, and texture variance (raising opacity over busy wallpaper or
  video), powering `adaptive.backdrop` (`off`, `suggest` one-click banner, or
  `auto` chameleon palette) and `adaptive.strategy` (`harmony` or `contrast`).
  In terminal (`--tui`) sessions, `>adapt` reports that desktop pixel capture is
  unavailable in terminal mode.
- **Colorblind accessibility & personal colors (`>vision`)**: built-in
  `#![no_std]` Viénot/Brettel simulation presets (`protanopia`, `deuteranopia`,
  `tritanopia`, `achromatopsia`, `custom`), four high-legibility surfaces
  (`deep-dark`, `slate`, `soft-light`, `high-contrast`), and 12 curated
  high-visibility swatches (`vision.accent`, `vision.match`) let users pick the
  colors they see best. WCAG AA/AAA contrast enforcement (`vision.aaa` for
  `7:1`), CVD separation checks, and non-color cues (`vision.cues`: 4px
  selection bar and matched-character underlines in GUI; ANSI underline in TUI)
  keep every element distinguishable without relying on color alone.

Nothing is registered in the administrator's account: the entry goes into
your own session — a Task Scheduler task or `HKCU` run value on Windows, the
form this machine's service manager reads on Linux (a systemd user unit, an
OpenRC or SysV script, a runit service, or the desktop session's entry), a
launchd agent on macOS. Running the command
*is* the consent; no dialog, no elevation.

Nothing else: no runtime, no service, nothing to configure. The parts that
differ per operating system (the Windows MFT walk, the Linux change feed, the
macOS FSEvents feed, the FreeBSD `getdirentries` walk) are compiled in and
chosen by `cfg` at build time.

## The index, and how it stays fresh

**`searchctl` is not a systemd service, has nothing to do with systemd, and
does not require systemd.** Despite the name, it is an ordinary command-line
program: you run it, it walks the tree you name with `--root`, and it exits.
The `searchd` daemon is a *separate, optional* binary. `rgy-autostart` writes
the login entry of the machine it is run on — which on Linux is the form that
machine's manager reads, and systemd is only one of them — as one convenient
way to start that daemon at login; on Windows it uses Task Scheduler or the `HKCU` run value,
on macOS launchd, and on FreeBSD an rc.d service in `/usr/local/etc/rc.d`
(the desktop session's entry where the tool is not root). Nothing in rgy is
installed into, or depends on, the system init — you can use rgy on a
machine with no systemd, with systemd disabled, or with no init at all.

`searchctl` reads a name index it keeps in the platform cache folder, keyed by
the tree you point `--root` at. There are **two ways to keep that index
fresh** — pick one, because both write the same file:

| | daemon | one-shot + schedule |
|---|---|---|
| Process | resident `searchd`, started at login | none; one `searchctl` run at a time |
| Freshness | a live change feed (inotify / USN journal / FSEvents): changes land as they happen | a snapshot, rebuilt whenever you run the command |
| Queries | always warm | reuse the snapshot for 30 minutes (`--max-age`), then rebuild on demand |
| Setup | `rgy-autostart install`; after the fact, `install.sh --activate` / `install.ps1 -Activate` | `searchctl --root ~ --reindex --count '*'`, then schedule it |

**Recreate the index and pick up new, changed and deleted files in one
command** — rgy's equivalent of `updatedb`:

```sh
searchctl --root ~ --reindex --count '*'
```

`--reindex` forces a full walk even when a usable snapshot exists, `'*'` is a
whole-path glob matching every entry (a query is required), and `--count`
prints one number instead of every hit. A later plain query reuses that
snapshot for 30 minutes; `--max-age 0` means *never reuse*, so every query
rebuilds it. The one-line installer activates the daemon for you; a package
manager (Scoop, AUR, an extracted archive, crates.io) does **not**, and its
post-install message offers these same two commands.

**If you did nothing after a package-manager install, be precise about what
needs what:**

- **`searchctl` needs an index, not a daemon.** It builds one on the first
  query (or on the one-shot command above) and answers without any service.
  Rebuilding it at least once is what makes searches fast; the result can be
  up to 30 minutes stale until the next rebuild.
- **`rgxy` needs a *running* `searchd`, not an index.** It is a client of the
  daemon over a socket or named pipe. Merely indexing once does **not** make
  `rgxy` work — with no daemon it says `no connection to the daemon`.

To install and configure the daemon, run `rgy-autostart install` (or
`install.sh --activate` / `install.ps1 -Activate` after the fact);
`rgy-autostart doctor` reports what is registered and whether it is up.

**One platform detail:** `rgy-autostart install` starts the daemon
immediately on Linux (`systemctl --user enable --now`) and macOS
(`launchctl bootstrap`), but on Windows it only registers a **logon** task —
the daemon starts at your *next* login, not in the current session. The
Windows installer (`install.ps1 -Activate`, and the end of a normal
`install.ps1` install) runs `schtasks /Run /TN rgy-searchd` right after
registering, so the daemon is up now too. If you register by hand on
Windows, `rgy-autostart doctor` prints that same `fix:` command.

**Wondering what the daemon has indexed?** It prints `walking the tree`,
`scanning… <dirs> dirs, <entries> entries` every 500 ms and then
`indexed N entries → <path>` to stderr while it starts. Once it is up,
`rgy-autostart doctor` tells you whether it is running, and sending
`{"op":"status"}` to its socket returns
`{"op":"status","docs":N,"event_id":…,"catch_up":"relisted","tv":false,"feed":"live"}` —
`docs` is the live entry count, `catch_up` says whether it replayed a change
journal or walked the tree again, and `feed` says whether the tree is still
being followed (`live` / `gone` / `none`). [The manual](MANUAL.md#watching-the-index-being-built-and-asking-its-state)
has the exact commands and every field.

**To try `rgxy` without installing anything**, start a daemon in the
foreground — no systemd, no login entry, nothing registered — and point the
launcher at it. Stop it with Ctrl-C when you are done:

```sh
# Linux, macOS, FreeBSD
searchd --root ~ --listen uds:/tmp/rgy-try.sock &
rgxy --endpoint uds:/tmp/rgy-try.sock --query invoice
```

```powershell
# Windows
Start-Process searchd.exe -ArgumentList '--root', $env:USERPROFILE, '--listen', 'pipe:rgy-try'
rgxy.exe --endpoint pipe:rgy-try --query invoice
```

Or, for a single question with no daemon at all, use `searchctl` directly:
`searchctl --root ~ "invoice"`. The [manual](MANUAL.md) has the full picture.

### Compared with `locate` / `updatedb`

`locate` answers from a static database that `updatedb` rebuilds on a
schedule (traditionally a daily cron job); a file created after the last
`updatedb` is invisible until the next run. rgy's one-shot mode is exactly
that model: `searchctl --reindex` is `updatedb`, a daily timer is the cron
job, and `searchctl <query>` is `locate`. rgy's daemon mode is the other
answer — a resident `updatedb` that never sleeps, applying changes
continuously, so no schedule is needed.

| | `locate` / `updatedb` | rgy |
|---|---|---|
| Match | path substring / glob | typo-tolerant fuzzy, plus exact (`'x`, `^x`, `x$`, `=x`), phrase, negation (`!x`), OR (alternatives with a pipe) and whole-path globs |
| Filters | none | `ext:` `type:` `size:` `dir:` `in:` `mtime:` `re:` `limit:` `sort:` |
| Inside the file | never | `grep:` `regex:` `sym:` with `path:line:text` output |
| Ranking | none | ranked results |
| Privileges | `updatedb` usually needs root to walk the whole disk | per-user, no root: you choose the tree with `--root`; the daemon is a login entry, which on systemd is a user unit |
| Freshness | next scheduled `updatedb` | live (daemon) or on demand (one-shot) |

`locate` is a fine, tiny tool for "find a path by substring". rgy is for when
you also want typo tolerance, filters, content search and ranked results over
a tree you chose.

### Once a day with systemd, without the daemon

On a systemd machine, `rgy-autostart install` is itself the systemd
integration **for the daemon**: it writes a **user** unit `rgy-searchd.service`
and arms it with `enable --now`. On a machine whose manager is OpenRC, runit or
SysV init it writes that manager's form instead. If you prefer the snapshot model instead, write a oneshot
service and a timer in the same user-unit directory:

```ini
# ~/.config/systemd/user/rgy-index.service
[Unit]
Description=Rebuild the rgy name index once
[Service]
Type=oneshot
ExecStart=%h/.local/bin/searchctl --root %h --reindex --count '*'
```

```ini
# ~/.config/systemd/user/rgy-index.timer
[Unit]
Description=Daily rgy index refresh
[Timer]
OnCalendar=daily
Persistent=true
[Install]
WantedBy=timers.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now rgy-index.timer
```

`Persistent=true` runs a missed rebuild at the next boot. Use `/usr/bin/searchctl`
in `ExecStart` when a package manager put the binary there. **Do not run this
timer and the daemon on the same tree**: both write one index file, and a
scheduled `--reindex` would overwrite the daemon's live state. A timer that
runs `searchd --root ~ --index-once` instead may share the tree: it rebuilds
only when no daemon answers. [The
manual](MANUAL.md#without-the-daemon-a-daily-index-refresh) has the full
recipe, a cron and Task Scheduler equivalent, and the unit that
`rgy-autostart` writes.

### The daemon runs in the background, and says where it writes

The search daemon starts at login and answers on a socket. On Windows it
**gives the console back**: the task scheduler starts it in your own
session, where the console it is handed is a window that would stay there
for as long as the daemon runs, and you did not ask for a terminal. On
Linux and macOS the platform's own tools keep the log.

| platform | where the diagnostics go |
|---|---|
| Windows | a file — `--log <file>`, or `<cache>/searchd.log` and `<cache>/searchctl-serve.log` |
| Linux | the journal — `journalctl --user -u rgy-searchd.service -f` |
| macOS | launchd's own log — `launchctl print gui/$(id -u)/com.rgy.searchd` |

The log is **appended**, never truncated, and flushed as it is written —
so the log of the last login is still there when you go looking for it.
[The manual](MANUAL.md#where-the-daemons-output-goes) has the whole
answer.

### The semantic arm

rgy finds documents by their **words**. It can also find them by their
**meaning**: every chunk is turned into a vector, a query is turned into a
vector, and the ones that point the same way are the answers.

```console
$ searchctl --semantic --rerank "chromatin remodeling"
0.73 eval/real-corpus/documents/406733.md:1
    lexical 0.00 · semantic 0.96 · rerank 1.00
```

It is **opt-in**, and the reason is a measurement, not a preference. On the
SciFact corpus the semantic arm finds documents that share no words with
the question — the thing BM25 cannot do — but it makes the keyword queries
**worse** (nDCG@10 −0.099 for the dense arm, −0.031 for the hybrid) and it
pays a cold start that loads a model on every invocation. The house's
decision rule asks for a quality gain that does not cost latency, and the
arm did not clear it. The default is still the words.

The arm needs a model, and the model lives **inside the index** —
`searchctl model` lists what an index holds, `searchctl model install` puts
one there (including offline custom or fine-tuned ONNX models; see
`docs/finetune-multilingual.md`). The semantic and UI stacks support
**126 natural languages** (all living languages with at least 10M native
speakers, preserving the 57 legacy numeric IDs) across 7 script families
with SentencePiece Unigram tokenization, multilingual E5/mMARCO and
`gte-multilingual-base` ONNX models, RaBitQ FWHT quantization with SIMD Hamming
search, a sub-millisecond (`< 1 ms`) Stage-2 multilingual ONNX Learning-to-Rank
reranker (`multilingual_ltr_v1.onnx`, 99.95% pairwise accuracy / NDCG@5 =
0.9991), deterministic `#![no_std]` language detection, modular `#![no_std]`
ONNX vocabulary pruning / `.rgy-lora` fusion / on-device RankNet calibration,
and a 126-language `#![no_std]` launcher UI (`locales.rgyi18n`) alongside
`bpath-simd`-powered `#![no_std]` HNSW graph queries (`semantic_neighborhood`,
`semantic_voronoi`, `semantic_path`, and reusable 8 B/arc `CompactGraph` +
bidirectional `ALT` `SemanticGraph`), 4-ary SoA `Heap4` Top-K / ANN queues across
`rgy-name-core` and `rgy-ann`, and Tesla Valve primary exact routing (`searchctl tv`,
`--tv-dir`) with Voronoi clustering and Monge DAG extent coalescing.
[The manual](MANUAL.md#the-semantic-arm-the-meaning-not-the-words)
has the flags, the model's digest, the coverage the status reports, and the
full verdict.

### Security 3-Lite MCP server

`searchctl --mcp` exposes a JSON-RPC 2.0 Model Context Protocol server over
stdio with embedded `rgx 0.6.0` tools (`rgx_grep`, `rgx_multi_search`,
`rgx_outline`, `rgx_inspect`, `rgx_formats`, `rgx_tv`, `rgx_facts`,
`rgx_extract`), fast name discovery (`rgy_files`), multilingual hybrid retrieval
(`rgy_retrieve`), and `--mcp-profile compact` progressive tool discovery.
Canonical workspace root confinement (lexical-first checking before filesystem
probes), strict unknown-argument validation, lookaround regex fallback in
`rgx_grep` / `rgx_multi_search`, `rgy_files` filtering (`root`/`glob`/`pattern`/`ext`/`type`),
JSON wildcard (`[*]`) & auto-sliced `artifact_query` inspection, sensitive-file
denylists, output secret redaction, elastic memory limits, and bounded frames are
enabled by default; see `docs/mcp-security.md` and
`docs/mcp-rgx-training.md`.

## rgy or rgx?

[rgx](https://github.com/danalec/rgx) is the content-search specialist: an
`rg` replacement that reads *inside* files — PDFs, Office documents,
archives, mail, media metadata, 3D models, LLM checkpoints — with `rg`'s
flags, output and exit codes. The `rgx-*` crates in this workspace are its
engine and adapters, transported verbatim.

| | rgy | rgx |
|---|---|---|
| Which file, anywhere on the disk | ✅ name index, ranked, typo-tolerant, live overlay | walk + path globs |
| What is inside it | ✅ `grep:` / `regex:` / `sym:` | ✅ rg patterns |
| Name and content in one query | ✅ `report ext:pdf grep:tesla` | pattern + globs |
| Drop-in `rg` (flags, output, exit codes) | exit codes only | ✅ |
| Persistent index across runs | ✅ `--index`, `--max-age` | walk per run (pack store opt-in) |

**Take rgx** if you think in `rg` flags and regexes, script against `--json`
submatches, or triage binaries. **Take rgy** if you want both everyday
questions over the whole filesystem in one plain query language, with one
daemon underneath and nothing to configure.

## Build from source

Rust **1.94** or newer, and a C compiler for the allocator. The entire
workspace — including the vendored `rgx-*` crates — uses Rust edition **2024**.

```sh
cargo build --release
cargo run --release -p rgy-search -- --root crates "walk ext:rs grep:Listing"
cargo test --workspace --no-fail-fast
```

Build before you test: the e2e harness resolves the binaries by path. The
perf gate fails a PR on a >20% regression against
[`benchmark/baseline-names.md`](benchmark/baseline-names.md); the write-ups
carry the host and date on every number.

## Untrusted files and the format adapters

**Name search never opens a file.** `invoice ext:pdf` is answered from the
index alone. **Content search does**: `grep:`, `regex:` and `sym:` read the
file, and a file an adapter claims — a PDF, a `.docx`, a zip, a mail file —
is decoded **in the same process** as `searchctl` or `searchd`, from bytes
you may not have written. Rust rules out most memory bugs, but a decoder can
still panic, loop or allocate without bound on hostile input, and archive
and PDF parsers are a classic source of those bugs. A content search over a
Downloads folder full of strangers' PDFs is a different risk from one over
your own notes.

What bounds that today: a 4 MiB read cap per file, archive nesting capped at
four levels with 4096 members per level, an `OutputCap` on the compression
decoders (a decompression bomb is stopped as it emits), and a wall-clock
budget on the whole search. What does **not** bound it: there is no process
isolation, no privilege drop, and no timeout on a single parse — a parser
that hangs hangs the process. `rgx-core` also contains `unsafe` code in its
codecs and memory-mapping paths.

For a tree you do not trust, turn the parsers off:

```sh
RGY_ADAPTERS=off searchctl --root ~/Downloads --count 'grep:invoice'
```

With the switch set, no adapter is invoked at all: the content path reads
only the file's own bytes (still capped at 4 MiB), name search is unchanged,
and plain-text content search still works. Set it for the **daemon** at
startup too — `rgxy` and `searchctl --daemon` inherit `searchd`'s
environment, not their own. See [MANUAL.md](MANUAL.md) for the full list of
limits and what the switch does not cover, and [FORMATS.md](FORMATS.md) for
which formats are parsed.

If the corpus is actively hostile, no in-process setting is enough: run the
search in a container, a VM or a separate unprivileged account.

## License

The repository as a whole is **Apache-2.0**
(`SPDX-License-Identifier: Apache-2.0`); the canonical text is
[`LICENSE`](LICENSE) at the root, the file GitHub's licence detector reads.
[`COPYING`](COPYING) is the detailed map: the product and the end-to-end
harness are Apache-2.0, while the tooling (`scripts/`, `tools/`,
`benchmark/`, `install.sh`, `install.ps1`) is `MIT OR Apache-2.0`. Apache-2.0
is therefore available for every file here — the MIT option is an extra
permission on the tooling, not a second answer about the binaries. Full texts
are in `LICENSE-APACHE` and `LICENSE-MIT`, third-party notices in `NOTICE`.
Every source file carries its own `SPDX-License-Identifier:` header, audited
by `tests/license.rs`.

## Related projects

| Project | Repo | What it provides |
|---|---|---|
| `rgx` | [github.com/danalec/rgx](https://github.com/danalec/rgx) | content search engine (`rgx 0.6.0`, 167 adapters), multi-tier SIMD, Tesla Valve packs |
| `bpath-rs` | [github.com/danalec/bpath-rs](https://github.com/danalec/bpath-rs) | `#![no_std]` runtime-SIMD bounded shortest-path, 8 B/arc `CompactGraph`, bidirectional `ALT`, & Voronoi engine (`bpath-simd 0.2.1`) powering `rgy-ann` HNSW graph queries and 4-ary `Heap4` hot paths |
| `tanukijson` | [github.com/danalec/tanukijson](https://github.com/danalec/tanukijson) | zero-dependency SIMD JSON/JSONC engine (`v0.6.0`) powering MCP, JSON/JSONC adapters, `rgxy` settings/themes, and `searchd` streaming |

## Star history

<a href="https://star-history.com/#danalec/rgy&Date">

<picture>
<source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=danalec/rgy&type=Date&theme=dark">
<source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=danalec/rgy&type=Date">
<img alt="Star History Chart" src="https://api.star-history.com/svg?repos=danalec/rgy&type=Date">
</picture>
</a>
