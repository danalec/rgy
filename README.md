# rgy

Whole-filesystem name search and content search in one stack. It indexes the
names on your disks once, then answers **which file?** and **what is inside
it?** in a single query, with `rgx`'s content engine underneath.

[![rgy -- a demo on YouTube](https://img.youtube.com/vi/bLDYOjMUQGs/hqdefault.jpg)](https://www.youtube.com/watch?v=bLDYOjMUQGs)

```sh
rgy --root ~ "invoice ext:pdf"      # which file (no daemon or systemd required)
rgy --root ~ "invoice grep:tesla"   # and what is inside it
```

## See it work

Two faces, one daemon — plus the built-in offline CAS. Click either top preview to play, or the CAS preview for the full guide.

[![the rgxy window over the daemon: multi-tab strip with pinned All, Code [grep] (7), Docs [hyb] (4), and Cloud tabs, the content query "tv_runtime", latency sparkline, starred and [cloud] results, and the split syntax-highlighted preview on the right](docs/screenshots/gui-filters.png)](docs/videos/gui-filters.mp4)

[![the terminal interface on Linux talking to a live daemon: multi-tab strip with mode badges and accent colors, the content query "render", latency sparkline and timings, ranked results on the left, and the split syntax-highlighted preview on the right](docs/screenshots/rgxy.png)](docs/videos/term-tui.mp4)

[![the built-in offline CAS pane inside rgxy using the evangelion NERV/MAGI theme: user functions, symbolic derivative and integral, unit conversion, bracket highlighting, square Load/Save icons, and an inline phosphor-amber/cel-mint dual-curve sin/cos plot](docs/screenshots/cas.png)](docs/cas-and-customization.md)

## Install

Current release: **0.9.3** ([release notes](docs/release-0.9.3.md) · [privacy policy](PRIVACY.md)).

```sh
# Windows
irm https://raw.githubusercontent.com/danalec/rgy/main/install.ps1 | iex

# Linux, macOS and FreeBSD (add `-- --mode cli` for zero background daemon,
# `-- --mode on-demand` for 0 MB RAM at boot, or `-- --dry-run` to preview)
curl -fsSL https://raw.githubusercontent.com/danalec/rgy/main/install.sh | bash
```

Both installers verify pinned SHA-256 digests and add `rgy` to `PATH`. **`rgy`
works without any daemon or systemd**; the optional `searchd` user cache
(~20–30 MB RAM, no root, offline `AF_UNIX` socket, pruned `inotify`) is only
for sub-2 ms interactive lookups in `rgxy`. Add `--uninstall` / `-Uninstall`
to remove everything cleanly.

| platform | manager | command |
|---|---|---|
| Windows | [Scoop](https://scoop.sh/) | `scoop bucket add danalec_scoop-alts https://github.com/danalec/scoop-alts` · `scoop install danalec_scoop-alts/rgy` |
| Arch Linux | [AUR](https://aur.archlinux.org/packages/rgy-search-bin) | `yay -S rgy-search-bin` |
| macOS | [Homebrew](https://github.com/danalec/homebrew-rgy) | `brew tap danalec/rgy` · `brew install rgy-search` |
| any | crates.io | `cargo install rgy-search --version 0.9.3` |

<details>
<summary>Windows installers (.exe / .msi), package-manager notes, and standalone archives</summary>

- **Windows setup & MSI service**: the release provides interactive bundles
  (`rgy-<version>-x86_64-setup.exe`, `rgy-<version>-aarch64-setup.exe`) and
  standalone MSIs (`rgy-<version>-x86_64.msi`, `rgy-<version>-aarch64.msi`).
  Both install into Program Files and register `searchd` as a **Windows
  service** (one UAC prompt at install). See
  [MANUAL.md](MANUAL.md#windows-setup--msi-service).
- **WinGet**: manifests live in `.winget/` (submission
  [#512196](https://github.com/microsoft/winget-pkgs/pull/512196) awaiting
  validation/moderator review). `winget install danalec.rgy-search` is not
  available until it merges. See [MANUAL.md](MANUAL.md#package-managers).
- **AUR variants**: `rgy-search-bin` (auto-selects CPU build),
  `rgy-search-avx2-bin` (pinned AVX2), and `rgy-search-znver4-bin` (pinned Zen
  4). All three conflict — pick one.
- **After a package-manager install**: run `rgy-autostart install` (or
  `install.sh --activate` / `install.ps1 -Activate`) to arm the daemon. See
  [docs/indexing-and-daemon.md](docs/indexing-and-daemon.md).
- **Standalone release archives** (with `SHA256SUMS`, no compiler needed):

| platform | archive |
|---|---|
| Windows x86_64 | `rgy-v0.9.3-x86_64-windows.zip` |
| Linux x86_64 | `rgy-v0.9.3-x86_64-linux.tar.gz` |
| FreeBSD x86_64 | `rgy-v0.9.3-x86_64-freebsd.tar.gz` |

The x86_64 Windows and Linux archives bundle all three CPU builds (portable,
`avx2/`, `znver4/`); `rgy --cpu` reports which tier your machine runs. Fourteen
archives ship in total (portable, AVX2, Zen 4, generic AVX-512, arm64, static
musl, FreeBSD, and both macOS architectures). `install.sh` picks FreeBSD
automatically from `uname -s`.

</details>

## Quick start

```sh
searchctl --root ~ "invoice"                 # first run builds the index (reused 30m)
searchctl --root ~ "invoice" --count         # match count
searchctl --root ~ "invoice" --json          # JSON lines
searchctl --root ~ "invoice" --limit 100     # override default 50-hit cap
```

| you write | `rgy` looks for |
|---|---|
| `invoice` | fuzzy match (typo-tolerant) |
| `'invoice`, `^invoice`, `invoice$`, `=invoice` | contains / starts / ends / whole word |
| `"invoice pdf"` | exact phrase |
| `!invoice` | exclude match |

Filters: `ext:`, `type:`, `size:`, `dir:`, `in:`, `mtime:`, `re:`, `limit:`,
`sort:`. Content operators (`path:line:text`): `grep:`, `regex:`, `sym:`. Use
`|` for OR and `*` / `?` for whole-path globs. Exit codes: **0** matched,
**1** no match (unknown `type:` fails closed), **2** error.

<details>
<summary>Binaries, launcher highlights, and daemon commands</summary>

| binary | role |
|---|---|
| `searchctl` (`rgy`) | CLI search, index management, `tv` pack store, and `--mcp` server |
| `searchd` | background daemon keeping the index warm via OS change feeds |
| `rgxy` | floating window (Windows, Linux/FreeBSD Wayland & X11) or terminal UI (`--tui`) |
| `rgy-autostart` | per-user login registration and `doctor` diagnostics |

```sh
rgy-autostart install        # register daemon at login
rgy-autostart doctor         # check registration and daemon status
rgxy --tui                   # launch terminal UI
searchd --root ~ --listen uds:/tmp/rgy-try.sock   # foreground try-it (Unix)
```

- **Global hotkey**: `Alt+Space` opens the window (`Ctrl+,`, `>settings`, or
  `/settings` opens the 9-tab Settings panel; `rgxy --no-hook` disables the
  global chord).
- **Modes & views**: `Alt+M` cycles `Names` → `grep:` → `sem:` → `hybrid:`;
  `Ctrl+P` / `Alt+P` toggles overlay or split preview; `Ctrl+K` opens actions.
- **CAS & customization**: offline multi-line CAS, 2D/3D plots with pan, zoom
  and SVG/PNG export, 39 built-in WCAG-AA themes, 12 syntax palettes,
  `.cas-theme` skins, custom icons, 126 UI languages, `>adapt` backdrop
  sensing, and `>vision` colorblind accessibility.

See [docs/features-and-security.md](docs/features-and-security.md) and
[docs/indexing-and-daemon.md](docs/indexing-and-daemon.md).

</details>

## `rgy` or `rgx`?

[rgx](https://github.com/danalec/rgx) is the content-search specialist (drop-in
`rg` with embedded format adapters). `rgy` embeds `rgx-*` verbatim and adds a
persistent, ranked filesystem name index and launcher.

| | `rgy` | `rgx` |
|---|---|---|
| Which file, across the disk | ✅ indexed, ranked, typo-tolerant, live | walk + path globs |
| Inside files | ✅ `grep:` / `regex:` / `sym:` | ✅ `rg` patterns |
| Name + content in one query | ✅ `report ext:pdf grep:tesla` | pattern + globs |
| Drop-in `rg` CLI flags | exit codes only | ✅ |
| Persistent index | ✅ `--index`, `--max-age` | walk per run (TV packs opt-in) |

## Documentation

| Document | Contents |
|---|---|
| [MANUAL.md](MANUAL.md) | full CLI, query language, daemon wire protocol, `rgxy` keybindings, `rgy tv` |
| [FORMATS.md](FORMATS.md) | supported document, archive, media, database, and binary adapters |
| [PRIVACY.md](PRIVACY.md) | local-first privacy policy (no telemetry; optional model download) |
| [docs/indexing-and-daemon.md](docs/indexing-and-daemon.md) | daemon vs. one-shot, `--reindex`, `locate` comparison, systemd timer, logs |
| [docs/features-and-security.md](docs/features-and-security.md) | launcher/Settings details, `>adapt`, `>vision`, semantic arm, MCP, threat model |
| [docs/cas-and-customization.md](docs/cas-and-customization.md) | CAS engine, drafts, themes, syntax palettes, `.cas-theme` skins, icons |
| [docs/tui.md](docs/tui.md) · [docs/x11-gui.md](docs/x11-gui.md) | terminal UI and Linux/FreeBSD X11 GUI guides |
| [docs/mcp-security.md](docs/mcp-security.md) · [docs/mcp-rgx-training.md](docs/mcp-rgx-training.md) | Security 3-Lite MCP server controls and agent routing guide |
| [docs/finetune-multilingual.md](docs/finetune-multilingual.md) | 126-language architecture, ONNX models, LoRA fusion, RankNet calibration |

<details>
<summary>Semantic search, MCP server, and untrusted-file security</summary>

- **Semantic search (opt-in)**: `searchctl --semantic --rerank "query"` uses
  local ONNX models across 126 languages; lexical remains default because dense
  search regressed keyword `nDCG@10` on SciFact.
- **MCP server**: `searchctl --mcp` exposes embedded `rgx 0.10.0` tools,
  `rgy_files`, and `rgy_retrieve` under Security 3-Lite confinement and secret
  redaction (`--mcp-profile compact` supported).
- **Untrusted files**: name search never opens files; content search parses
  files in-process with bounded read/nesting/output caps (no OS sandbox or
  per-parse timeout). For untrusted trees, run
  `RGY_ADAPTERS=off searchctl --root ~/Downloads --count 'grep:invoice'` (set it
  for `searchd` at startup too). Full details in
  [docs/features-and-security.md](docs/features-and-security.md#untrusted-files-and-the-format-adapters).

</details>

## Build from source

Requires Rust **1.94+** and a C compiler (edition **2024** across the workspace).

```sh
cargo build --release
cargo run --release -p rgy-search -- --root crates "walk ext:rs grep:Listing"
cargo test --workspace --no-fail-fast
```

Perf regressions >20% against
[`benchmark/baseline-names.md`](benchmark/baseline-names.md) fail CI.

## License

**AGPL-3.0-only OR Commercial** (`SPDX-License-Identifier: AGPL-3.0-only OR Commercial`); canonical text in
[`LICENSE`](LICENSE) (`AGPL-3.0-only`) or Commercial ([`LICENSE-COMMERCIAL`](LICENSE-COMMERCIAL), `danalec@gmail.com`); map in [`COPYING`](COPYING), notices in [`NOTICE`](NOTICE), audited by `tests/license.rs`.

<details>
<summary>Related projects</summary>

| Project | Repo | What it provides |
|---|---|---|
| `rgx` | [github.com/danalec/rgx](https://github.com/danalec/rgx) | content search engine (`rgx 0.7.0`, 167 adapters), multi-tier SIMD, Tesla Valve packs |
| `bpath-rs` | [github.com/danalec/bpath-rs](https://github.com/danalec/bpath-rs) | `#![no_std]` runtime-SIMD bounded shortest-path, 8 B/arc `CompactGraph`, bidirectional `ALT`, & Voronoi engine (`bpath-simd 0.2.1`) |
| `tanukijson` | [github.com/danalec/tanukijson](https://github.com/danalec/tanukijson) | zero-dependency SIMD JSON/JSONC engine (`v0.8.0`) powering MCP, adapters, `rgxy` settings/themes, and `searchd` streaming |

</details>

## Star history

<a href="https://star-history.com/#danalec/rgy&Date">

<picture>
<source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=danalec/rgy&type=Date&theme=dark">
<source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=danalec/rgy&type=Date">
<img alt="Star History Chart" src="https://api.star-history.com/svg?repos=danalec/rgy&type=Date">
</picture>
</a>
