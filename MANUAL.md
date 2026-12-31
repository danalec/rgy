# rgy — manual

Concise reference for `rgy`: installation, daemon management, queries, security, and the `searchctl`, `searchd`, `rgxy`, and `rgx-tv` interfaces.
See [README.md](README.md) for project overview and [FORMATS.md](FORMATS.md) for supported document and archive formats.

## Contents

1. [Overview & Binaries](#1-overview--binaries)
2. [Install & Build](#2-install--build)
3. [Daemon vs. Scheduled Refresh](#3-daemon-vs-scheduled-refresh)
4. [Query Language](#4-query-language)
5. [Security: Untrusted Files & Format Adapters](#5-security-untrusted-files--format-adapters)
6. [`searchctl` Reference & MCP Server](#6-searchctl-reference--mcp-server)
7. [`searchd` Daemon & Wire Protocol](#7-searchd-daemon--wire-protocol)
8. [`rgxy` Launcher (Window & TUI)](#8-rgxy-launcher-window--tui)
9. [High-Throughput Pack Store (`rgy tv` / `rgx-tv`)](#9-high-throughput-pack-store-rgy-tv--rgx-tv)
10. [Troubleshooting & See Also](#10-troubleshooting--see-also)

---

## 1. Overview & Binaries

`rgy` searches in two layers: a persistent, fuzzily ranked **name index** for sub-millisecond file/folder lookups, and an **in-process content engine** (via `rgx` and format adapters) for searching inside matching files.

```sh
searchctl --root ~ "invoice ext:pdf grep:tesla"
```

| Binary | Role |
|---|---|
| `searchctl` (`rgy`) | Command-line search, index management, saved searches, semantic/model commands, built-in `tv` pack-store mode, and hardened `--mcp` server. (`rgy` is a symlink on Unix, copy on Windows, shipped in release archives/installers.) |
| `searchd` | Background daemon holding the warm index, following OS change feeds, and answering JSON lines over stdio, Unix sockets, or Windows named pipes. |
| `rgxy` | Instant launcher client: floating window on Windows (Win32) and Linux/FreeBSD (Wayland & X11), terminal UI (`--tui`) on macOS, headless sessions, or by choice. |
| `rgy-autostart` | Registers, inspects, starts, stops, and removes per-user login entries for `searchd` and (on Windows) `rgxy`. |
| `rgx-tv` | Standalone upstream pack-store CLI (`build`, `search`, `update`, `inspect`) built by `cargo build --release` (the same TV capability is built directly into `rgy tv`, `searchctl --tv-dir`, and `--mcp`). |

---

## 2. Install & Build

### One-line installers

```sh
# Windows (installs to %LOCALAPPDATA%\Programs\rgy, adds PATH, registers login daemon + launcher)
irm https://raw.githubusercontent.com/danalec/rgy/main/install.ps1 | iex

# Linux, macOS, FreeBSD (installs to ~/.local/bin, adds PATH, registers login daemon)
curl -fsSL https://raw.githubusercontent.com/danalec/rgy/main/install.sh | bash
```

Both installers verify pinned SHA-256 digests. On `x86_64`, the archive bundles `portable`, `avx2/`, and `znver4/` builds and selects the best tier via `searchctl --cpu` (`auto` by default; override with `-Build portable|avx2|znver4` or `--build ...`). Post-install switches `--activate` / `-Activate` and `--uninstall` / `-Uninstall` manage login registration without re-downloading.

### Windows Setup & MSI Service

The Windows release provides both an interactive setup bundle (`rgy-<version>-x86_64-setup.exe`, `rgy-<version>-aarch64-setup.exe`) and standalone MSIs (`rgy-<version>-x86_64.msi`, `rgy-<version>-aarch64.msi`). Both install binaries to `C:\Program Files\rgy` (all three `x86_64` CPU tiers included), add Start Menu/PATH entries, and register `searchd` as a **Windows service** (LocalSystem, enabling direct MFT walks and USN journal catch-up for one account's profile). Its index and `searchd.log` live under `%ProgramData%\rgy`.

```powershell
rgy-<version>-x86_64-setup.exe /install /quiet /norestart                         # silent setup EXE
rgy-<version>-x86_64-setup.exe /install /quiet /norestart StartDaemonCheckbox=0   # files, PATH, and shortcut only
msiexec /i rgy-<version>-x86_64.msi /qn /norestart                                # silent MSI, service enabled
msiexec /i rgy-<version>-x86_64.msi STARTDAEMON=0 /qn /norestart                  # MSI: files, PATH, and shortcut only
msiexec /i rgy-<version>-x86_64.msi RGY_USER=alice INSTALLFOLDER="D:\Tools\rgy" /passive
```

The installer remembers `STARTDAEMON` and `RGY_USER` across upgrades and leaves `%ProgramData%\rgy` intact on uninstall.

### Package Managers

| Platform | Command / Source | Notes |
|---|---|---|
| Windows (Scoop) | `scoop bucket add danalec_scoop-alts https://github.com/danalec/scoop-alts && scoop install danalec_scoop-alts/rgy` | Selects CPU build via `searchctl --cpu`; `rgy-git` builds from source. |
| Windows (winget) | `winget install danalec.rgy-search` | Installs the machine MSI (supports `--custom "STARTDAEMON=0"`, `RGY_USER=...`). |
| Arch Linux (AUR) | `yay -S rgy-search-bin` | Also `rgy-search-avx2-bin`, `rgy-search-znver4-bin`, `rgy-search-git` (from source). |
| macOS (Homebrew) | `brew tap danalec/rgy && brew install rgy-search` | Tap at `danalec/homebrew-rgy`. |
| Any (crates.io) | `cargo install rgy-search rgy-searchd rgy-autostart rgxy` | `rgy-zen` provides the `zen-rs` CLI on Windows. |

Package-manager installs do not arm a login daemon automatically; run `rgy-autostart install` (or `install.sh --activate` / `install.ps1 -Activate`).

### Building from source

Requires **Rust 1.94+** and a C compiler (allocator + X11 development libraries on Linux for `rgxy`):

```sh
cargo build --release --workspace --locked
cargo build --release -p rgy-search -p rgy-searchd -p rgxy -p rgy-autostart
cargo build --release -p rgy-vendored-core --bin rgx-tv --features tv-runtime
```

Core library crates (`no_std + alloc` unless noted): `rgy-core`, `rgy-ann` (`HNSW` + `bpath-simd` graph queries, `IVF-PQ`, `BinaryIndex`, `RaBitQ`, `MultiVecIndex`), `rgy-query`, `rgy-store`, `rgy-name-core` (index, filters, ranking, 4-ary `TopK`), `rgy-discovery` + `rgy-discovery-{windows,linux,macos,freebsd,dispatch}` (walks & feeds), `rgy-engine`, `rgy-proto`, `rgy-launcher`, `rgy-launcher-windows`, `rgy-launcher-x11`, `rgy-pick`, `rgy-par`, `rgy-adapters` (`std`), and `rgy-search-ui` (`std`).

---

## 3. Daemon vs. Scheduled Refresh

- **`searchctl`** needs only an on-disk index. Each search first refreshes only the folders whose modification time changed since the index was saved, so new, deleted, and renamed files are seen immediately without a full walk. The whole tree is walked again when the index is older than `--max-age` (default `30m`), or when the query filters or sorts by file size or modification time (`size:`, `mtime:`, `sort:mtime`) and `--max-age` is not given. Each set of walk options (`--gitignore`, `--rgyignore`, `--exclude`, ...) is partitioned into its own canonical index file.
- **`searchd`** keeps the index live in memory via OS change feeds and serves `rgxy` and `searchctl --daemon`.
- **`rgxy`** connects to `searchd` by default, or falls back to a local cached index of `$HOME` / `%USERPROFILE%` when no daemon is present (unless `--endpoint` is passed). Content queries (`grep:`) require `searchd`.

### Login service (`rgy-autostart`)

```sh
rgy-autostart install [--args "--root /data"] [--launcher | --launcher-only]
rgy-autostart start | stop [--all] | restart | status | doctor | uninstall
```

`rgy-autostart` installs strictly per-user (no elevation): systemd user units, OpenRC/runit/SysV/desktop entries on Linux, launchd agents on macOS, Task Scheduler (`ONLOGON`) or `HKCU` Run on Windows, or rc.d/desktop on FreeBSD. `doctor` reports registration, running state, root, endpoint, PATH, and actionable `fix:` commands. On Windows, `stop --all` stops every `searchd` running out of the same installation tree (including `avx2\` and `znver4\`) so upgrades can replace binaries cleanly.

### Try without installing

```sh
# Unix
searchd --root ~ --listen uds:/tmp/rgy-try.sock &
rgxy --endpoint uds:/tmp/rgy-try.sock --tui
```

```powershell
# Windows
Start-Process searchd.exe -ArgumentList '--root', $env:USERPROFILE, '--listen', 'pipe:rgy-try'
rgxy.exe --endpoint pipe:rgy-try --query invoice
```

### Scheduled rebuild (no resident daemon)

Do not combine scheduled `searchctl --reindex` with a running `searchd` — they share the same cache file. For a safe shared-timer command that skips rebuilding when `searchd` is already listening, run:

```sh
searchd --root ~ --index-once      # exits 0 on success/daemon-active, 2 if index could not save
```

Standalone snapshot rebuild (`updatedb` equivalent):

```sh
searchctl --root ~ --reindex --count '*'
```

### Diagnostics & logs

- **Windows**: `searchd` detaches its hidden console (`the console was given back`) and appends flushed logs to `--log <file>` (default `%LOCALAPPDATA%\rgy\searchd.log`, or `%ProgramData%\rgy\searchd.log` for the service). `searchctl serve` defaults to `searchctl-serve.log`.
- **Linux / macOS**: Inspect via `journalctl --user -u rgy-searchd.service -f` or `launchctl print gui/$(id -u)/com.rgy.searchd`.
- **Status**: `searchctl status` prints PID and uptime; `{"op":"status"}` on the daemon socket reports indexed `docs`, `catch_up`, `feed`, and `tv`.

---

## 4. Query Language

Every space-separated token narrows the result (logical AND).

### Name matching

| Syntax | Meaning |
|---|---|
| `invoice` | Fuzzy match against filename (`invoce`, `invoicing`) |
| `'invoice` | Exact substring |
| `^invoice` / `invoice$` | Prefix / suffix match |
| `=invoice` | Whole-word match (`=port` matches `report_port.txt`, not `report`) |
| `"invoice pdf"` | Exact phrase including spaces |
| `!invoice` | Negation (exclude fuzzy match) |
| `*.pdf`, `*scan?` | Whole-path glob (matches from leading `/`; use `*` before name patterns) |
| `report\|invoice` | Logical OR alternation |

### Name filters & path axes

| Filter | Meaning & Examples |
|---|---|
| `ext:<list>` | Extension without leading dot (`ext:pdf`, `ext:rs,toml`). Use matcher markers (`ext:^pdf`) for pattern matching on extension. |
| `type:<kind>` | Built-in categories: `file`, `dir` (`directory`), `link`, `app`, `image`, `video`, `audio`, `archive`, `doc`, `code`. **Unknown `type:` fails closed** (warning on stderr, empty hits, exit `1`). |
| `kind:<k>` | Entry kind (`file`/`f`, `dir`/`folder`/`d`, `link`/`symlink`/`l`). |
| `size:<range>` | Size bounds (`size:+10m`, `size:-1k`, `size:1m..10m`). |
| `mtime:<when>` | Modified time (`mtime:-7d`, `mtime:today`, `week`, `month`, `year`, `older`, `mtime:2024-01-01`, `<2024-01-01`, `>2024-01-01`, `2024-01-01..2024-02-01`). Invalid dates fail closed. |
| `in:<dir>` / `dir:<dir>` | Scope search inside directory (`~` expanded). |
| `re:<pattern>` / `path:<pattern>` | Case-insensitive regex over full path (`re:\.rs$`). Invalid regex fails closed. |
| `limit:<n>` | Override result count in query. |
| `sort:<order>` | `score` (default), `name` (A–Z), `modified` / `mtime` (newest first), `index` / `none`. |
| `name:` / `folder:` / `attr:` | Restrict word to filename (`name:`), parent path component (`folder:documents`), or attributes (`attr:dir`, `file`, `link`, `hidden`, `mount`). |

### Priority rules (`<digest>.rules`)

Place a `.rules` file alongside `<digest>.idx` (same stem) to boost or demote paths at index build time (requires `--reindex` after edits):

```text
# <ignored|low|normal|internal|high|highfile> <regex> [f|d|fd]
low   ^node_modules$  fd
high  ^Documents$     fd
```

Defaults already demote `node_modules`, `target`, `Caches`, dot-directories, and macOS bundles, and boost `Applications`. Malformed lines warn with line numbers and are skipped.

### Content operators

Content operators output `path:line:text` on CLI and split the query in `rgxy` (name scope before the operator, content pattern after it):

| Operator | Meaning & Example |
|---|---|
| `grep:<text>` | Literal text search through format adapters (`searchctl --root ~ 'grep:"quarterly revenue"'`). Quote multi-word CLI patterns; `rgxy` auto-quotes everything after the prefix. |
| `regex:<pat>` | Byte-level regex supporting classes, `*`/`+`/`?`/`{m,n}`, anchors (`^`, `$`, `\A`, `\z`, `\b`, `\B`), `(?i)`, `(?m)`. Rejects lookaround and `\p{...}` with `warning:` and exit `1`. |
| `sym:<name>` | Symbol search in source files. |

---

## 5. Security: Untrusted Files & Format Adapters

Name queries never open files. Content queries decode matching files **in-process** through linked adapter crates (PDF, Office, archives, mail, media, 3D, etc.) running with your user privileges.

| Enforced Limit | Value | Protects Against |
|---|---|---|
| Read cap per file | `1 MiB` (`MAX_FILE`, override with `--max-filesize`) | Loading huge files into RAM (oversized files are reported on stderr, never truncated) |
| Archive nesting depth | `4` levels | Recursive archive bombs |
| Archive members per level | `4,096` entries | Directory-entry floods |
| Decoder byte budget | `OutputCap` | Decompression bombs |
| Whole-search budget | Wall-clock check between files | Unbounded scans |

**Explicit non-goals:** There is **no OS sandbox** (no seccomp/Landlock/subprocess), **no per-parse timeout** inside a stalled `adapter.extract` call, and **no renderer memory ceiling** outside compression `OutputCap`. `rgx-core` uses `unsafe` in codecs/mmap; adapter crates contain none.

To disable all format adapters (searching only raw file bytes up to `--max-filesize`, default `1 MiB`), set `RGY_ADAPTERS` to `off` (also `0`, `false`, `no`, `disabled`, `none`):

```sh
RGY_ADAPTERS=off searchctl --root ~/Downloads --count 'grep:invoice'
```

Setting `RGY_ADAPTERS=off` only in `rgxy`'s shell does **not** affect an already-running `searchd` — set it in `searchd`'s own environment. For hostile corpora, run inside a VM, container, or isolated account.

---

## 6. `searchctl` Reference & MCP Server

### Flags & subcommands

| Option / Command | Behavior |
|---|---|
| `sync` / `status` / `open <id>` / `key [init]` | Build/refresh index, inspect index/daemon status, open result ID, inspect/create index key. |
| `save <name> <q>` / `saved [run\|rm] <name>` / `history [--clear]` | Manage saved queries and opt-in query history (`--history`). |
| `model [install\|rm] [<name>]` | List, install, or remove embedding/rerank models inside `<index>/models/`. |
| `tv <build\|search\|update\|inspect>` | Build, update, inspect CRC32 checksums, or run high-throughput search over prepared `.tvp` packs. |
| `mcp` / `--mcp` | Run Security 3-Lite MCP JSON-RPC 2.0 server over stdio with embedded `rgx` engine, TV packs, and format adapters. |
| `--root <dir>` | Root directory to search (`~` expanded on all OSes; default `.`). |
| `--limit <n>` | Max hits (default `50`, clamped at `100 000`). Omitted candidates or matches are reported on stderr. |
| `--max-count <n>` / `--max-filesize <size>` / `--max-columns <n>` | Content search caps: matches per file (default `5`, `0` = unlimited, enforced per file across `\|` alternatives), max file size read by plain & adapter search (default `1m`, e.g. `50m` or `0` = unlimited; explicit `size:` upper bounds > `1m` also raise it), and line display width (default `400`, `0` = full line; lines over the limit print centered `[col N]` snippets for every match stretch). Exact omitted match counts and skipped files are reported on stderr (`--explain` also prints the content plan). |
| `--count` / `--json` / `--explain` | Print match count, JSON lines (`path`, `score`, optional `match`, `folder`), or query plan on stderr. |
| `--index <file>` / `--reindex` / `--max-age <dur>` | Index path, force full walk, cache TTL (default `30m`, `0` disables reuse). |
| `--tv-dir <dir>` | Answer `grep:`/`regex:`/`sym:` queries directly from a prepared TV pack store (and default store in `--mcp`). |
| `--threads <n>` | Worker threads for walk (default `4`), query (default CPU cores) and file reads in content search (default CPU threads, up to `12`); `RGY_NUM_THREADS` sets all. |
| `--gitignore` / `--exclude-profile <none\|dev>` | Honor `.gitignore` or exclusion presets during tree walks. |
| `--pick` / `--fzf-binary <p>` / `--fzf-arg <arg>` | Pipe hits (`NUL`-delimited for `fzf`/`sk`, newline-delimited for `peco`/`fz`) and print selection. |
| `--daemon` / `--listen <ep>` / `--log <file>` | Query running `searchd` (never falls back; incompatible with `--count`), or run resident server. |
| `--cpu` | Print optimal build tier (`portable`, `avx2`, or `znver4`) and exit `0`. |

### Embedded `rgx` MCP Server (`searchctl --mcp`)

Start a confined stdio MCP server exposing both `rgy` discovery/retrieval and embedded `rgx 0.7.0` content/TV tools (`167` format adapters, `.jsonc` support, and zero-DOM JSON/JSONC/NDJSON outline/facts via `tanukijson 0.6.0`: `rgy_files`, `rgy_retrieve`, `rgx_grep` with optional `tv_store`/`read_mode`, `rgx_tv`, `rgx_facts`, `rgx_extract`, `artifact_query`, `tool_search`, `tool_call`, `rgy_status`, `rgy_policy`). Security flags: `--mcp-allow-root <dir>`, `--mcp-profile <full|compact>`, `--mcp-lock-config`, `--mcp-no-adapters`, `--mcp-allow-sensitive-files`, `--mcp-no-redact-secrets`, `--mcp-mem-limit <auto|N%|N[M|G]|unlimited>`, `--mcp-timeout-ms <ms>`, `--mcp-max-frame-bytes <N>`, `--mcp-max-inline-bytes <N>`, `--mcp-audit-log <file>`.

**Index location:** `%LOCALAPPDATA%\rgy\<digest>.idx` (Windows), `$XDG_CACHE_HOME/rgy/` or `~/.cache/rgy/` (Linux/FreeBSD), `~/Library/Caches/rgy/` (macOS). Set `RGY_INDEX_DIR` to override the base directory (`$RGY_INDEX_DIR/rgy/<digest>.idx`).

### Exit codes

| Code | `searchctl` | `rgxy` (`--query` / `--pick`) |
|---|---|---|
| `0` | Matches found | Paths printed / picked |
| `1` | No matches, daemon error, picker failed, invalid filter/regex | Empty results or invalid CLI usage |
| `2` | Bad flags, `--daemon` unreachable, `--count --daemon` | Picker failed or stdout write error (e.g. broken pipe) |

### Opt-in retrieval arms (lexical vs. semantic)

`--exact`, `--lexical` (**default**, BM25), `--semantic` (dense vectors), `--hybrid` (fused), `--structured` (code defines/references/imports), `--rerank`, and `--rerank-top <n>` (default `50`, range `20–100`) select retrieval modes. Semantic/hybrid require an installed model under `<index>/models/` (falling back otherwise to built-in `rgy-hash-v1`) and refuse stale indexes below 95% coverage. Lexical remains default because benchmarks showed semantic/hybrid regressed keyword precision and cold latency (see `eval/2026-11-11_CROSS_HOST_REPORT.md`).

---

## 7. `searchd` Daemon & Wire Protocol

```sh
searchd [--root <dir>] [--index <file>] [--reindex] [--max-age <dur>] [--threads <n>]
        [--gitignore] [--exclude-profile <none|dev>] [--tv-dir <store>]
        [--listen stdio|uds:<path>|pipe:<name>] [--serve] [--index-once] [--log <file>]
        [--service --user <account>]   # Windows service mode
```

**Live feeds:** Windows uses the **USN journal** + MFT when elevated (`LocalSystem` service) or falls back to directory change notifications; Linux uses **inotify**; macOS uses **FSEvents**; FreeBSD walks via `getdirentries` with no live feed (`feed: "none"`). Unix sockets are created `0600` (prefer `$XDG_CACHE_HOME/rgy/searchd.sock` over `/tmp`). Only one `searchd` may own an endpoint (`exit 3` if already active). `--serve` exposes an `rgx`-compatible line protocol (JSON argv array in, `{"rgx":"begin"}` / `rg --json` lines / `{"rgx":"end"}` out).

### Wire requests & responses (JSON lines)

```json
{"op":"search","q":"invoice ext:pdf","limit":50,"session":123}
{"op":"grep","q":"regex:fn\\s+list"}
{"op":"grep-scoped","q":"tesla","paths":["/home/you/Documents/invoice.pdf"]}
{"op":"resolve","path":"/home/you/Documents/invoice.pdf"}
{"op":"status"}
```

- `grep-scoped` (alias `content`) requires both `q` and non-empty `paths` and never widens to the full tree.
- **`search` replies** with `{"op":"hits","hits":[...],"took_us":...,"complete":true|false,"session":...}` followed by `{"op":"done","count":N}`. Each hit has `path`, `score`, and optional `span` (matched name offsets) and `folder: true`. Daemon session IDs are unguessable tokens in `[2^52, 2^53)`; client IDs must stay below `2^52` (integers above `2^53` or non-integers reset the session).
- **`grep` / `grep-scoped` replies** carry `{"op":"grep-files","files":[...],"took_us":...,"complete":...,"skipped":N,"skips":[...]}` where `skips` explains unread files (e.g. cloud placeholder vs budget exhaustion).
- **`status` replies** with `{"op":"status","docs":N,"event_id":N,"catch_up":"replayed"|"relisted","tv":true|false,"feed":"live"|"gone"|"none"}`.
- **Fail-closed warnings** arrive before results as `{"op":"warning","message":"..."}` without terminating the daemon.

---

## 8. `rgxy` Launcher (Window & TUI)

```sh
rgxy [--tui] [--query <text>] [--limit <n>] [--endpoint <e>] [--no-hook] [--show]
     [--smoke] [--json] [--pick] [--fzf-binary <p>] [--fzf-arg <arg>] [--doctor]
```

- **Two faces:** Resident floating window on **Windows (Win32)** and **Linux/FreeBSD (X11 via `rgy-launcher-x11`, see `docs/x11-gui.md`)** opened by `Alt+Space` by default; **TUI (`--tui`)** on macOS, headless sessions, or when requested explicitly.
- **No-daemon fallback:** When no daemon endpoint answers (and `--endpoint` was not passed), `rgxy` searches a local cached index of `$HOME` / `%USERPROFILE%`. Content queries (`grep:`) always require `searchd`.
- **Language:** Evaluated once at startup from `RGY_LANG`, then `LC_ALL`, then `LANG` (`pt*` → Portuguese, otherwise English).
- **Paths with newlines:** Omitted from `--query`, `--pick`, and TUI stdout selection output (count reported on stderr) so scripts always receive one path per line.
- **CAS & plots:** A query that is a mathematical expression opens the built-in offline CAS in a split pane (a leading `=` forces it), and `plot`, `polar`, `param` and `plot3d` draw interactive 2D and 3D plots in the window. Commands, plots, themes, drafts and icons are documented in [docs/cas-and-customization.md](docs/cas-and-customization.md).

### Short filters, commands, tabs & stars

- **Short filters:** `file:`, `folder:`, `doc:`, `pic:`, `video:`, `audio:` rewrite to `type:*` filters; `star:<substr>` filters starred paths directly without querying the daemon.
- **Commands (`>` prefix or `/` palette):** `>open`, `>folder`, `>terminal`, `>copy`, `>copy-name`, `>copy-folder`, `>preview`, `>menu`, `>settings`, `>theme`, `>vision`, `>adapt`, `>stars`, `>daemon`. Only the first word is read as the command so you can prepend e.g. `>copy ` before an existing query without losing results. **`>vision`** opens the colorblind profile & personal swatch picker, **`>adapt`** applies the sampled backdrop theme (desktop GUI; reports terminal limitation in `--tui`), and **`>daemon`** runs `rgy-autostart install` in both the window and the TUI.
- **Tab completions:** `Tab` completes `>` commands, filter names, and closed-set values (`type:`, `kind:`, `sort:`); dimmed ghost text previews inline completions.
- **Usage nudge & history:** Opening a result records usage (`usage.tsv`, 30-day decay, nudging up to 3 positions without overriding relevance) and appends the query to `queries.tsv` (up to 200 entries). Starred files (`Ctrl+D`) rank first when matched and are included in `grep:` scopes.

### Keyboard & mouse controls

| Input | Window (Win32 / X11) | Terminal (`--tui`) |
|---|---|---|
| Global hotkey | `Alt+Space` (`hotkey` setting) | Run `rgxy --tui` |
| `↑` / `↓` | Move selection | Move selection |
| `Enter` / `Shift+Enter` | Open item / newline (`input.newline`, default `shift+enter`); opens the parent folder when the newline is another key's — `>folder` always works | Print chosen path (`Ctrl+O` opens) / open folder if the terminal reports Shift and the newline is another key's |
| `Ctrl+O` | — (use `Enter`) | Open selected result directly |
| `Alt+1` .. `Alt+9` | Quick-open visible slots 1–9 | Quick-open visible slots 1–9 |
| `Ctrl+D` | Star / unstar selected result | Star / unstar selected result |
| `Ctrl+P`, `PgUp`/`PgDn` | Toggle live-tracking preview / scroll | Toggle live-tracking preview / scroll |
| `Ctrl+K` / `Ctrl+Shift+T` | Toggle actions sidebar / open terminal | Open actions menu (or key legend) / open terminal |
| `Ctrl+C` / `Ctrl+Alt+C` / `Ctrl+Shift+C` | Copy path / name / parent folder | `Ctrl+C` asks whether to leave (the box answers *stay* unless `y` or `←` and `Enter` say otherwise; with marked rows it copies their paths); `Ctrl+Alt+C` / `Ctrl+Shift+C` copy name/folder (`>copy` copies path via OSC 52 / Win32) |
| `Ctrl+,` / `Ctrl+S` | `Ctrl+,` opens settings | `Ctrl+,` or `Ctrl+S` opens settings |
| Settings panel | `Tab`/`Shift+Tab` (or click) switches categories (`All`, `General`, `Appearance`, `Vision`, `CAS`, `Search`, `Tabs`, `Shortcuts`, `Advanced`), `/` or `Ctrl+F` filters rows live, `Backspace` resets row to default, `Enter` opens pickers (Theme / Language / Vision swatches), `Esc` clears filter or closes panel | Same category tabs, live filter, `Backspace` reset, and picker/cycling controls |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Zoom in (`Ctrl++` / `Ctrl+=`), zoom out (`Ctrl+-`), reset zoom to 100% (`Ctrl+0`) | — |
| `Ctrl+↑` / `Ctrl+↓` | Query history older / newer | Query history older / newer |
| `Ctrl+Tab`, `Ctrl+PgUp/PgDn`, `Ctrl+←/→` | Step tabs (`Ctrl+←/→` moves by word if 1 tab) | Step tabs (`Ctrl+←/→` moves by word if 1 tab) |
| `Ctrl+N` / `Ctrl+Alt+Del` | New tab dialog / close active tab | New tab dialog / close active tab |
| `Tab` / `F1` / `Esc` | Complete word / help overlay / close modal or hide (`esc.clear` clears first) | Complete word / help overlay / close modal or exit (`esc.clear` clears first) |
| Query editing | `Ctrl+A/E/U/W/X/V/Z/Y`, `Ctrl+Shift+Z`, `Ctrl+Backspace/Delete`, `Home/End` | Same inline editing + bracketed-paste sanitization |
| Mouse | Field click/drag/double/triple-click, right-click field (`list.sort`) or row (`Ctrl+K`), row click/double-click, wheel scroll & `Ctrl`+wheel zoom (`overlay.zoom`), tab/star/modal clicks, drag-and-drop into bar, `Ctrl+Alt` drag tab/edges | SGR mouse: wheel & `Ctrl`+wheel (`scroll.fast`) list/preview scroll, click tab/star/row, double-click row to choose, right-click row for actions menu |

On Windows, dragging the top bar saves per-monitor coordinates in `state.json` (double-click bar resets to configured `overlay.x`/`overlay.y`), and the tray icon menu offers **rgy** (the menu's title — dimmed, not a command), **Search**, **Settings**, **Edit settings.json**, and **Quit**. If the launcher starts before the taskbar exists (a logon race), the icon is refused at first and added automatically when the shell broadcasts `TaskbarCreated`.

On a **Wayland** session the Linux window runs through XWayland, and the global hotkey goes through the `GlobalShortcuts` portal (it needs `gdbus` and a compositor that implements the portal). When the portal is unavailable, the launcher says why on the line under the field and names the way out: bind a key to `rgxy --toggle` in your compositor's keyboard settings. The tray icon is XEmbed and may be absent on native Wayland compositors — the hotkey remains the way in. `rgxy --doctor` reports the session's facts (`wayland` row). See `docs/x11-gui.md`.

### Settings (`settings.tsv` & `settings.json`)

Located alongside the index (`%LOCALAPPDATA%\rgy\` or `~/.cache/rgy/`). Precedence: **built-in defaults < `settings.tsv` < `settings.json`** (`version: 1`; JSONC comments and trailing commas allowed via `tanukijson 0.6.0` for both `settings.json` and custom `themes/*.json` files). Keys set in `settings.json` override the panel, appear as `[json]`, and require restarting `rgxy`.

| Key | Range / Values & Default |
|---|---|
| `overlay.theme`, `tui.theme`, `fzf.theme` | 37 built-in WCAG-AA themes (e.g., `warm`, `midnight`, `dark-cool`, `light`, `high-contrast`, `nord`, `dracula`, `gruvbox`, `solarized`, `tokyo-night`, `everforest`, `catppuccin`, `solarized-light`, …), `"auto"` (OS dark/light via `overlay.theme.dark` / `overlay.theme.light`), or custom JSON themes |
| `adaptive.backdrop` | `"off"` (default), `"suggest"` (sample behind bar and offer one-click banner), or `"auto"` (switch palette automatically on open; GUI only) |
| `adaptive.strategy` | `"harmony"` (default: match backdrop polarity & harmonize accent) or `"contrast"` (opposite polarity for crisp legibility) |
| `vision.profile` | `"off"` (default), `"protanopia"`, `"deuteranopia"`, `"tritanopia"`, `"achromatopsia"`, or `"custom"` |
| `vision.surface` | `"deep-dark"` (default), `"slate"`, `"soft-light"`, or `"high-contrast"` |
| `vision.accent`, `vision.match` | `"auto"` (default) or `#rrggbb` hex (pickable from 12 curated high-visibility swatches via `>vision` or settings panel) |
| `vision.aaa`, `vision.cues` | `true` / `false` (`on` / `off`, default `false`): enforce WCAG AAA (`7:1`) contrast; add non-color cues (`4px` selection bar + matched-character underlines in GUI; ANSI underline in TUI) |
| `<face>.colour.<role>` | Hex `#rrggbb` override for `background`, `text`, `dim`, `accent`, `matched`, `good`, `selected`, `border` |
| `overlay.width`, `overlay.rows` | Width `400–1000` (default `600`); rows `1–30` (default `12`) |
| `overlay.x`, `overlay.y`, `overlay.alpha`, `overlay.zoom` | Position in permille (defaults `500`, `180`); opacity `64–255` (`230`); scale `%` `50–200` (`100`) |
| `overlay.corners`, `overlay.hover`, `overlay.resize_hud` | Corner style (`rounded` / `sharp`); hover highlight (`on` / `off`); edge-resize HUD (`on` / `off`) |
| `latency.display`, `latency.graph_style` | Readout mode (`full` / `average` / `last` / `stats` / `off`); chart style (`bars` / `blocks`) |
| `language` | `auto` or any of the 126 supported ISO 639 / BCP-47 language codes (live reload in panel) |
| `hotkey` | `combo <mods>+<key>` (default `combo alt+space`) or `double ctrl\|alt\|shift [100–1500]` (default window `400` ms) |
| `scroll.fast` | `Ctrl`+wheel lines per notch (`1–1000`, default `5`) |
| `esc.clear` | `on` / `off` (`true` / `false`): first `Esc` clears non-empty query |
| `shortcut.<key>` | Bind `ctrl+w`, `ctrl+backspace`, `ctrl+delete`, `ctrl+u`, `ctrl+a`, `ctrl+e`, `ctrl+left`, `ctrl+right`, `ctrl+alt+left`, `ctrl+alt+right`, `ctrl+up`, `ctrl+down`, `ctrl+pageup`, `ctrl+pagedown`, `ctrl+tab`, `ctrl+n`, `ctrl+alt+delete`, `ctrl+d` to `delete-word`, `delete-word-forward`, `clear`, `select-all`, `caret-start`, `caret-end`, `word-left`, `word-right`, `history-older`, `history-newer`, `next-tab`, `prev-tab`, `new-tab`, `close-tab`, `star` |
| `fzf-arg`, `list.sort`, `lang.default` | Repeatable picker arg (array in `settings.json`); `score` / `name` / `modified` / `index`; default language list |
| `tabs`, `tabs.plus`, `tab.<n>.*` | Tab count, `+` position (`right`/`left`), `tab.<n>.label`, `tab.<n>.filters`, `tab.<n>.langs`, `tab.<n>.sort` |

---

## 9. High-Throughput Pack Store (`rgy tv` / `rgx-tv`)

For corpora that change infrequently, ingest files once into checksummed `.tvp` packs (with Voronoi 512-bit signature clustering and `ReadMode`-calibrated Monge DAG extent coalescing from `rgx 0.6.0`'s `bpath_prim`) and answer content queries directly out of the packed bytes with `rgy tv` (built into `searchctl` / `rgy`), `searchctl --tv-dir <store>`, `searchd --tv-dir <store>`, or MCP `rgx_tv` / `rgx_grep`:

```sh
rgy tv build . --store ~/tv-store
rgy tv search tesla --store ~/tv-store [--mmap]
rgy tv update . --store ~/tv-store [--compact]
rgy tv inspect --store ~/tv-store [--json]
searchctl --tv-dir ~/tv-store "grep:tesla"
```

The standalone upstream `rgx-tv` binary is also built by `cargo build --release` with `--pool` / `--leak-mmap` support.

| Flag | Scope & Meaning |
|---|---|
| `--store <dir>` | Required on all subcommands (`--tv-dir` accepted as alias on `rgy tv`). |
| `--pack-size-mb <N>` | `build`: target pack size in MiB (default `16`). |
| `--max-depth <N>`, `-g/--glob <PAT>`, `--hidden`, `-L/--follow`, `--no-ignore` | Traversal filters during ingestion (and `rgx-tv search`). |
| `--compact` | `update`: reclaim superseded payload space. |
| `--engine <auto\|rgx>`, `-j/--threads <N>`, `-c/--count`, `-n`, `-A/-B/-C <n>`, `-a/--text`, `-M/--max-filesize <N>`, `--limit <N>`, `--json` | `search` filtering and formatting options. |
| `--mmap` / `--no-mmap` (default) / `--serial-buffered` / `--read-mode <m>`, `--packs-per-thread <N>`, `--leak-mmap`, `--validate`, `--stats` | `search` I/O strategy, validation, and timing stats (`--pool` / `--no-pool` in `rgx-tv`). |

---

## 10. Troubleshooting & See Also

| Symptom | Cause & Fix |
|---|---|
| Empty results + warning on stderr | Unknown `type:` or invalid `re:`/`mtime:` failed closed; read stderr warning. |
| Empty results, no warning | Token too far from filename (`'x` for exact substring) or active tab filter narrows results. |
| Query misses newly added files | Snapshot age (`--max-age`, `--reindex`), or daemon `feed: "gone"`/`"none"` (`{"op":"status"}`). |
| Answer says partial / stops at limit | `complete: false` from limit cap (`100 000` / `--limit`) or unread files (reported on stderr / `skips`: `--max-filesize`, `--max-count`, cloud placeholder, or budget). |
| Daemon unreachable on socket/pipe | Run `rgy-autostart doctor`; wait if Windows service is still building initial index (`searchd.log`). |
| Wrong content results on PDF/Office | `RGY_ADAPTERS=off` disables decoders, or document structure isn't extracted (see [FORMATS.md](FORMATS.md)). |

- [README.md](README.md) — Architecture, benchmarks, and `rgx` comparison
- [FORMATS.md](FORMATS.md) — Supported document, media, and archive adapters
- [docs/release-0.9.4.md](docs/release-0.9.4.md) — 0.9.4 release notes and checksums ([GitHub Releases](https://github.com/danalec/rgy/releases/tag/rgy-v0.9.4), [crates.io](https://crates.io/crates/rgy-search), [docs.rs](https://docs.rs/rgy-name-core))
