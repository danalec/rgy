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
- **crates.io** carries all forty-one crates at **0.4.0**.
- The **FreeBSD** archive is picked by `install.sh` from `uname -s` by
  itself; there is no login item there yet.

## What is new in 0.4.0

The crates are at **0.4.0** and the release is **0.4.0**. This release syncs
all twelve vendored `rgx` engine and adapter crates to upstream `v0.4.0`
(`a886a6d`), upgrades `tanukijson` to `0.4.0`, brings Tesla-Venturi Wave 1–3
optimizations and streaming early-exit adapters, removes 17 superseded local
patches, and wires the new capabilities into `rgy tv` and `--mcp`:

- **Vendored `rgx` `v0.4.0` (`a886a6d`) + `tanukijson` `0.4.0`.**
  - Integrates upstream `tanukijson` `0.4.0` SIMD JSON upgrades across Zen 4 /
    AVX-512 / AVX2 / NEON, along with post-tag `rgx-v0.4.0` fixes for Unix
    `MADV_*` constants, `aarch64` clippy lints, and pure `#![no_std]` floating
    point math in `rgx-adapters-inspect` and `rgx-adapters-media`.
- **Tesla-Venturi Wave 1–3 upgrades (`json_venturi`, `tv`, `tv_runtime`, `facts_index`).**
  - Brings `json_venturi` SIMD NDJSON diodic prefiltering and laminar vertical
    projection (`NdjsonPrefilter`, `project_ndjson_batch`, `JsonProjection`),
    `ManifestSoA` + `prune_by_ngram_any_soa`, parallel `BatchPool` pack building,
    `append_hot_tail` / `seal_hot_tail` / `compact_store`, `verify_crc`, and
    `facts_index` optimizations.
- **Streaming early-exit adapters & LZ4 deduplication.**
  - Brings `Adapter::extract_stream` and `rgx_core::process_each`, incremental
    streaming `.tar.gz`/`.tgz` decoding, binary charset/casefold tables, LZ4
    deduplication into `rgx_core::compress::lz4`, and test-only `encoders`
    feature gating.
- **Zero-dependency `rgx-core` cleanup.**
  - Upstream removed runtime `libc` (`memmap2/platform/unix_ffi.rs`) and `ignore`
    (`rgx_core::walk`), retiring 17 superseded local patches in `rgy` (36 down
    to 19 patches) and removing `ignore` completely from `Cargo.lock`.
- **CLI & MCP integration (`bins/searchctl`).**
  - Added `--no-verify-crc` to `rgy tv search`, `rgy facts` inspection, and `--json-path` query extraction.
  - Added `compact`, `seal`, and `verify_crc` support to the `rgx_tv` MCP tool.
  - Wired Tesla-Venturi SIMD NDJSON prefiltering (`NdjsonPrefilter`) and
    streaming early-exit (`rgx_core::process_each`) into `rgx_grep` over MCP,
    alongside `RuleBank` fact filtering, `FuzzyMatcher` fallback, incremental
    `facts_index` updates, and warm TV store caching in `searchd`.
- **Clean-room `#![no_std]` ONNX Runtime (`rgy-embed`, zero external deps).**
  - Replaced `tract-core`, `tract-linalg`, and `tract-onnx` with a clean-room
    `#![no_std]` + `alloc` ONNX Protobuf decoder, constant-folding graph
    compiler, pre-transposed weight packer, `AVX-512` / `AVX2` / `NEON` GEMM
    and `MatMulInteger` SIMD kernels parallelized on `rgy-par`, eliminating
    ~60 transitive crates (`serde`, `rayon`, `ndarray`, `prost`, `minijinja`).
- **Correctness, performance, UI & platform polish (Waves A–F).**
  - Fixed NTFS/USN journal recovery, sync/store GC races, MCP symlink/redaction confinement, and daemon TV routing bugs.
  - Eliminated thread-pool thundering herds, unlocked `Searcher`/`VPOPCNTDQ` SIMD paths, and sped up sharded multi-shard ANN retrieval.
  - Fixed GUI/TUI P0 hotkey, icon, clipboard, and rendering bugs, offloaded UI I/O, and closed TUI/GUI parity gaps.
  - Added **Haiku/Renku** discovery support, scoped macOS FSEvents watching to the indexed root, and removed per-entry allocations in FreeBSD and `.gitignore` directory walks.
  - Fixed Homebrew `rgy -> searchctl` symlink direction, multi-URL verification + token auth, and streamlined release/CI workflows.

### Re-released 2026-12-15

Same version, rebuilt from the fixed tree; every digest below is the new
build's. What changed since the first 0.4.0 publish:

- **The tray icon survives the logon race (Windows).** A launcher that
  starts before the taskbar exists had its icon refused with no way back;
  `TaskbarCreated` is now registered unconditionally and the refused
  creation is retried when the shell comes up. The restore handler also
  moved to where the sent broadcast actually arrives — it had been dead
  code in the pump's dispatch.
- **The tray menu carries its title.** First entry **rgy** (dimmed, not a
  command) on Windows and X11; "Open settings.json" is now
  **Edit settings.json** in both language columns.
- **The Wayland hotkey no longer dies silently.** A missing portal,
  `gdbus` or refused bind is said on the line under the field, with the
  way out: bind `rgxy --toggle` in the compositor. `rgxy --doctor`
  reports the session's facts.
- **Startup never waits for the registry.** The service fact moved off
  the window-up path (a held `reg.exe` could hang the start-up for
  minutes), and the login-entry check ends at the first answer when the
  entry already exists. Measured: p50 35 ms, p99 46 ms over 20 cold
  starts (budget 250 ms).
- **The release probe is bounded.** Its timeout kills the whole process
  tree, so a stuck platform tool can no longer hang the gate.

## The archives

- `rgy-v0.4.0-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.4.0-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.4.0-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.4.0-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.4.0-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.4.0-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.4.0-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.4.0-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.4.0-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.4.0-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.4.0-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.4.0-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.4.0-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.4.0-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers (`rgy-0.4.0-x86_64-setup.exe`,
`rgy-0.4.0-aarch64-setup.exe`, `rgy-0.4.0-x86_64.msi`, and
`rgy-0.4.0-aarch64.msi`) from the Windows archives.

Apache-2.0 — the canonical text is `LICENSE` at the root, with the
detailed map in `COPYING` and third-party notices in `NOTICE`.

<!-- assets: rgy-v0.4.0-x86_64-windows.zip rgy-v0.4.0-avx2-windows.zip rgy-v0.4.0-znver4-windows.zip rgy-v0.4.0-avx512-windows.zip rgy-v0.4.0-aarch64-windows.zip rgy-v0.4.0-x86_64-linux.tar.gz rgy-v0.4.0-avx2-linux.tar.gz rgy-v0.4.0-znver4-linux.tar.gz rgy-v0.4.0-avx512-linux.tar.gz rgy-v0.4.0-x86_64-linux-musl.tar.gz rgy-v0.4.0-aarch64-linux.tar.gz rgy-v0.4.0-x86_64-freebsd.tar.gz rgy-v0.4.0-aarch64-apple-darwin.tar.gz rgy-v0.4.0-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
