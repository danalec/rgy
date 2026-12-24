<!-- The release page, in the repository.

     `<!-- assets: ... -->` names the files the release carries.
     `<!-- platform -->` is where each publisher puts its platform history note. -->

Whole-filesystem name search and content search in one stack — a daemon, a CLI
and a launcher, native underneath and no_std above it.

**Which file?** — asked over the whole filesystem, then **what is inside it?**
in the same query:

```sh
searchctl --root ~ "invoice ext:pdf"
searchctl --root ~ "invoice grep:tesla"
```

The release carries four binaries: `searchctl` (the command-line tool),
`searchd` (the daemon: JSON lines over stdio, a pipe or a unix socket),
`rgy-autostart` (put the daemon in place at login) and `rgxy` (the launcher
over the daemon: a floating window where there is a desktop, the terminal where
there is not).

## Install

One line, and it installs the tool, the daemon and the launcher:

```sh
# Windows
irm https://raw.githubusercontent.com/danalec/rgy/main/install.ps1 | iex

# Linux, macOS and FreeBSD
curl -fsSL https://raw.githubusercontent.com/danalec/rgy/main/install.sh | bash
```

The installer verifies each archive's SHA-256 digest before unpacking, installs
into `~/.local/bin` (Linux and FreeBSD) or `%LOCALAPPDATA%\Programs\rgy`
(Windows), adds it to `PATH`, and registers the daemon and launcher at login
on Windows, Linux, and macOS (and starts the Windows daemon immediately via
`rgy-autostart start`).

After Scoop, AUR, extracted-archive, or `crates.io` installs, run
`install.sh --activate` or `install.ps1 -Activate` to register the daemon
without downloading archives. `rgy-autostart doctor` reports registration and
daemon status.

### Package managers

- **Scoop** (Windows):
  ```sh
  scoop bucket add danalec_scoop-alts https://github.com/danalec/scoop-alts
  scoop install danalec_scoop-alts/rgy
  ```
- **AUR** (Arch Linux and derivatives):
  ```sh
  yay -S rgy-search-bin             # or paru -S rgy-search-bin
  # yay -S rgy-search-avx2-bin     # pinned AVX2 build
  # yay -S rgy-search-znver4-bin   # pinned AMD Zen 4 build
  ```
- **winget** (Windows): manifests live in `.winget/` (x64 and arm64 MSIs with
  the Windows search service).
- **Homebrew** (macOS): [danalec/homebrew-rgy](https://github.com/danalec/homebrew-rgy)
  (`Formula/rgy-search.rb`).
- **Nix**: `flake.nix` installs release archives (`nix build .#rgy-search`).
- **crates.io**: carries the workspace crates at **0.6.0**.
- **FreeBSD**: `install.sh` selects the FreeBSD archive automatically via
  `uname -s`.

## What is new in 0.6.0

The crates are at **0.6.0** and the release is **0.6.0**. This release adds
portable `.tabfilter`/`.tabpack` tab sharing with OS file associations, a full
CAS engine with plots, drafts, custom icons, and `.cas-theme` skins, keeps-open
pinning and adjustable `wheel.delta` scrolling, upgrades the embedded base to
`rgx 0.7.0` (`tanukijson 0.8.0`, `bpath-simd 0.2.1`, in-house SIMD `memchr`),
and completes Rounds 1–4 security/reliability hardening alongside a ~19.8k-line
comment cleanup:

- **Portable `.tabfilter` / `.tabpack` tabs & OS file associations.** Adds the
  `#![no_std]` `.tabfilter` preset format and `.tabpack` profiles with
  duplicate detection (exact, same filters, same label) and interactive
  conflict alerts. Supports `/export-tab`, `/import-tab`, tab context menu
  actions, drag-and-drop, single-instance IPC handoff (`WM_COPYDATA` on
  Windows, Unix socket `'F'` frames), CLI flags (`--import-tab`, `--export-tab`,
  `--allow-duplicate`, `--replace-duplicate`, `--register-file-assoc`), Windows
  MSI associations via `rgy-launch.exe`, and Freedesktop MIME + `.desktop`
  entries.
- **CAS engine, plots, drafts, custom icons & `.cas-theme` skins.** Expands the
  built-in CAS pane with symbolic/numeric evaluation, plots (axis bounds,
  series legend, horizontal hover repaint), step-by-step output, units (`mW`),
  currency fallback, bracket highlighting, LaTeX export, multiline plain-text
  drafts (`/cas-load last`), customizable icon packs, and portable `.cas-theme`
  skin containers with persisted visual state (`.active-visual.json`).
- **Interactive CAS scrollbars, keep-open pin & `wheel.delta`.** Adds clickable
  and draggable CAS scrollbars (`Mouse::CalcScroll`) on Windows and X11,
  `overlay.keep_open` (`Ctrl+Shift+P`, `/keep-open`, `PIN` badge), square CAS
  Load/Save icons, `CREATE_NO_WINDOW` on Windows `reg` calls, and a new
  `wheel.delta` setting (`1..=100`, **default `1` line per notch**; aliases
  `scroll.step`, `scroll.delta`, `wheel.rows`) shared across GUI, `settings.json`,
  and TUI.
- **Embedded `rgx 0.7.0`, `tanukijson 0.8.0` & `bpath-simd 0.2.1`.** Syncs the
  vendored `crates/rgx-*` base to `rgx v0.7.0` (`0cae663`), upgrading
  `tanukijson` to `0.8.0`, `bpath`/`bpath-simd` to `0.2.1`, and adopting
  in-house SIMD `memchr`.
- **Hardening, TUI/GUI parity & code clarity.** Completes Rounds 1–4 hardening
  (capped DEFLATE inflation, PNG/ICO/skin validation, `pack.json` path
  confinement, `u64` file-size checks before reads, `zenity` Cancel handling,
  dotted `.tabfilter` names, CAS precedence/associativity/`atan2`/chained
  comparisons/`brace_depth`, `/config` and consistent `/` hints, TUI
  `ToggleKeepOpen` and skin import/export parity, fixed-point `cvd_distance_sq`),
  and trims ~19.8k lines of duplicate/tautological comments (17.2% → 12.2%)
  with zero behavioral changes.

## The archives

- `rgy-v0.6.0-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.6.0-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.6.0-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.6.0-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.6.0-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.6.0-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.6.0-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.6.0-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.6.0-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.6.0-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.6.0-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.6.0-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.6.0-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.6.0-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers (`rgy-0.6.0-x86_64-setup.exe`,
`rgy-0.6.0-aarch64-setup.exe`, `rgy-0.6.0-x86_64.msi`, and
`rgy-0.6.0-aarch64.msi`) from the Windows archives.

Apache-2.0 — the canonical text is `LICENSE` at the root, with the
detailed map in `COPYING` and third-party notices in `NOTICE`.

<!-- assets: rgy-v0.6.0-x86_64-windows.zip rgy-v0.6.0-avx2-windows.zip rgy-v0.6.0-znver4-windows.zip rgy-v0.6.0-avx512-windows.zip rgy-v0.6.0-aarch64-windows.zip rgy-v0.6.0-x86_64-linux.tar.gz rgy-v0.6.0-avx2-linux.tar.gz rgy-v0.6.0-znver4-linux.tar.gz rgy-v0.6.0-avx512-linux.tar.gz rgy-v0.6.0-x86_64-linux-musl.tar.gz rgy-v0.6.0-aarch64-linux.tar.gz rgy-v0.6.0-x86_64-freebsd.tar.gz rgy-v0.6.0-aarch64-apple-darwin.tar.gz rgy-v0.6.0-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
