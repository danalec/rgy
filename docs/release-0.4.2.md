<!-- The release page, in the repository.

     This file IS the body of the release: the Forgejo publish script and the
     GitHub mirror both read it, so the two pages say the same thing, and the
     promise the README makes -- "the release page is the changelog" -- is
     kept by the tree and not by a memory.

     Two markers below are for the scripts, and the rendered page does not
     show them. `<!-- assets: ... -->` names the files the release carries,
     and the publish step compares that list with the files it is about to
     upload: a page that names an archive the release does not carry cannot
     be published. `<!-- platform -->` is where each publisher puts its own
     sentence about where the history lives.

     The text below is the page. It is written for the person who lands on
     the release with nothing else in hand. -->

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

The installer checks the archive's SHA256 before it unpacks anything, puts the
binaries in `~/.local/bin` (Linux and FreeBSD) or
`%LOCALAPPDATA%\Programs\rgy` (Windows), adds that directory to the PATH, and
registers the daemon and the launcher to start at login on Windows, Linux and
macOS (FreeBSD has no login item yet). On Windows the installer also starts the
registered daemon immediately via `rgy-autostart start`, so the daemon is
up in the current session instead of only after the next logon. The digest is
pinned inside the installer, so a substituted download is refused before
anything is unpacked.

**Already installed and the daemon is not running?** The installers carry a
post-install switch that registers (and, on Windows, starts) the daemon with no
download: `install.sh --activate` / `install.ps1 -Activate`. The same switch
works after a Scoop, AUR, extracted-archive or crates.io install, which never
run the one-line installer. `rgy-autostart doctor` reports what is registered,
whether the daemon is up (or still building its initial index), and the exact
command that fixes it.

### Package managers

- **Scoop** (Windows) installs this release from the owner's bucket, and the
  same bucket carries `rgx`, the upstream engine this repository is built on.
  Its `pre_install` puts in place the build your computer runs — the
  archive carries all three, and nobody is asked which CPU they have — and
  its `post_install` asks how you want the daemon enabled: register it for
  the next logon, register it and start it now, install the Windows service
  MSI, or do nothing. The bucket also carries **`rgy-git`**: the same tree
  built from source on your own machine, with the SIMD your CPU carries.

  ```sh
  scoop bucket add danalec_scoop-alts https://github.com/danalec/scoop-alts
  scoop install danalec_scoop-alts/rgy
  ```

- **AUR** (Arch Linux and derivatives) carries three binary packages:
  `rgy-search-bin` (installs the build your computer runs from the universal
  `x86_64-linux` archive, asking `./searchctl --cpu` during packaging),
  `rgy-search-avx2-bin` (pinned AVX2) and `rgy-search-znver4-bin` (pinned AMD
  Zen 4). The AUR carries **`rgy-search-git`** as well.

  ```sh
  yay -S rgy-search-bin             # or paru -S rgy-search-bin
  # yay -S rgy-search-avx2-bin     # pinned AVX2 build
  # yay -S rgy-search-znver4-bin   # pinned AMD Zen 4 build
  ```

  The PKGBUILDs live in their own AUR repositories, not in this tree.
- **winget** (Windows) carries its manifests in this repository's
  `.winget/`, rewritten from the release's Windows installers on publish day
  (both `x64` universal and `arm64` MSI entries, with the daemon as a Windows
  service).
- **Homebrew** (macOS) is published in the project's own tap,
  [danalec/homebrew-rgy](https://github.com/danalec/homebrew-rgy).

  ```sh
  brew tap danalec/rgy
  brew install rgy-search
  ```

  The canonical formula lives in this repository at `Formula/rgy-search.rb`.
- **Nix** — `flake.nix` installs the release archives with `nix build
  .#rgy-search` (and the AVX2 / Zen 4 outputs); `nix flake check` verifies the
  pinned SRI hashes against the real downloads.
- **crates.io** carries the crates at **0.4.2**.
- The **FreeBSD** archive is picked by `install.sh` from `uname -s` by
  itself; there is no login item there yet.

## What is new in 0.4.2

The crates are at **0.4.2** and the release is **0.4.2**. This release expands
the multilingual stack to **126 living human languages**, adds `#![no_std]`
modular ONNX / on-device learning-to-rank calibration, polishes GUI zoom and
visual feedback across Windows and X11, and hardens the `rgy --mcp` Security
3-Lite tool suite:

- **126-language `#![no_std]` UI & language detection.** Expanded language
  coverage to all 126 living human languages with at least 10M native speakers
  while preserving the 57 legacy `rgy_core::lang::LangId` numeric IDs (`2..=84`
  and new IDs `85..=153`). Ships a clean-room `#![no_std]` LZSS locale pack
  (`locales.rgyi18n`, 418 canonical UI entries across 126 languages), live
  `Setting::Language` switching in GUI, TUI, and `settings.json`, Windows
  `GetUserDefaultLocaleName` FFI locale resolution, X11 multi-script FreeType
  fallback (`FT_Get_Char_Index`), and deterministic 126-language detection in
  `rgy-core`.
- **Modular `#![no_std]` ONNX & on-device LTR.** Added clean-room `#![no_std]`
  ONNX vocabulary pruning (`RGVR`), `.rgy-lora` INT8 TIES/Linear adapter fusion
  (`RGL1`), on-device Residual Adapter (`RGA1`), and an on-device RankNet SGD
  calibrator (`RGLR`) in `rgy-core` and `rgy-embed`.
- **GUI zoom shortcuts & visual polish.** Added `Ctrl++` / `Ctrl+=` / `Ctrl+-` /
  `Ctrl+0` and `Ctrl`+wheel zoom across Windows and X11 (updating `rows_fit`
  live while respecting `overlay.zoom` locks in `settings.json`), `latency.display`
  and `latency.graph_style`, `overlay.corners`, `overlay.hover`,
  `overlay.resize_hud`, a 10-unit vertical `RESIZE_EDGE` grab band, and rounded
  `model_pixels` coordinate conversion.
- **Security 3-Lite MCP hardening.** Audited against real agent traffic and
  hardened `searchctl --mcp`: lexical-first confinement checks before disk
  probes (eliminating out-of-root existence oracles), distinct in-root
  missing-path errors, unique-hit relative path fallback across secondary
  `--mcp-allow-root` directories, strict unknown-argument rejection across
  search/file/artifact tools, lookaround regex fallback in `rgx_grep` and
  `rgx_multi_search`, full `rgy_files` filtering (`root`/`glob`/`pattern`/`ext`/`type`)
  with an mtime-keyed cache, timeout budgeting with single-open reads and
  8-thread batch prefetch, plus `artifact_query` `[*]` wildcard projection and
  primary-array auto-slicing on single-line JSON outputs.

## The archives

- `rgy-v0.4.2-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.4.2-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.4.2-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.4.2-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.4.2-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.4.2-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.4.2-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.4.2-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.4.2-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.4.2-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.4.2-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.4.2-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.4.2-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.4.2-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers (`rgy-0.4.2-x86_64-setup.exe`,
`rgy-0.4.2-aarch64-setup.exe`, `rgy-0.4.2-x86_64.msi`, and
`rgy-0.4.2-aarch64.msi`) from the Windows archives.

Apache-2.0 — the canonical text is `LICENSE` at the root, with the
detailed map in `COPYING` and third-party notices in `NOTICE`.

<!-- assets: rgy-v0.4.2-x86_64-windows.zip rgy-v0.4.2-avx2-windows.zip rgy-v0.4.2-znver4-windows.zip rgy-v0.4.2-avx512-windows.zip rgy-v0.4.2-aarch64-windows.zip rgy-v0.4.2-x86_64-linux.tar.gz rgy-v0.4.2-avx2-linux.tar.gz rgy-v0.4.2-znver4-linux.tar.gz rgy-v0.4.2-avx512-linux.tar.gz rgy-v0.4.2-x86_64-linux-musl.tar.gz rgy-v0.4.2-aarch64-linux.tar.gz rgy-v0.4.2-x86_64-freebsd.tar.gz rgy-v0.4.2-aarch64-apple-darwin.tar.gz rgy-v0.4.2-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
