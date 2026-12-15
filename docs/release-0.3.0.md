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
- **crates.io** carries all forty-one crates at **0.3.0**.
- The **FreeBSD** archive is picked by `install.sh` from `uname -s` by
  itself; there is no login item there yet.

## What is new in 0.3.0

The crates are at **0.3.0** and the release is **0.3.0**. This release syncs
the embedded engine with `rgx 0.3.0` and `tanukijson 0.3.0`, adds Evangelion
themes and full multiline search across GUI and TUI, and lands six workspace-wide
performance optimization phases:

- **Embedded `rgx 0.3.0` + `tanukijson 0.3.0` sync.**
  - Updated all vendored `rgx-*` and `rar-codec` crates to upstream `rgx 0.3.0`
    (pin `5ef2804de73bd6f7e37b07c118ea81f91810f241`) and migrated callers from
    `jtanukison` to `tanukijson 0.3.0`.
- **Evangelion UI themes (GUI & TUI).**
  - Added `evangelion`, `evangelion-modern`, and `evangelion-mono` WCAG-AA
    palettes to both the GUI launcher and the terminal UI with live preview in
    the `>theme` / `/theme` picker.
- **Full multiline search and expandable input box.**
  - Propagates `\n` queries end-to-end (`multiline`/`dot_all` regex matching
    across GUI, TUI, daemon, `searchctl`, and `rgx`), dynamically expands the
    input box up to 6 lines across Windows, X11, and TUI, adds configurable
    `input.newline` bindings (`Shift+Enter` default), `Ctrl+Enter` direct open,
    and right-hand multiline action options.
- **End-to-end performance optimizations across Phases 1–6.**
  - **Name search, content grep, & daemon:** Restored `TopK` capping in
    `Session::search`, allocation-free `Searcher::count_base`, single
    timestamp sampling, bitset `ExtSlotFilter`, incremental line collection,
    `PooledBuf` buffer reuse, fixed `warm_stop()`/`keep_warm` lifecycle,
    unlocked watch event collection, buffered UDS/pipe writers, and $O(M)$ TV
    file grouping.
  - **Lexical, ANN, & query execution:** Added `LexicalLookup` (`O(log T)`
    term lookup + `O(1)` posting seek + `select_nth_unstable_by` cap), $O(T + P)$
    2-way streaming segment merge, `BTreeMap` fusion/dedup lookups in
    `rgy-query`, `POPCNT` + dual-accumulator AVX2/binary LUT/bounded-heap
    rescoring in `BinaryIndex`, and restored `Scratch` reuse in `Hnsw`.
  - **Store, embedders, sessions, & sync:** In-place payload extraction in
    `Store`, zero-alloc hashing/WordPiece/Unigram scratch paths, pre-tokenized
    cross-encoder query reuse + micro-batching, lazy `OnceLock` TV path maps,
    LRU shard cache (cap 4) with `Sync` ANN wrappers, 16-byte header dim reads,
    and cross-file pooled ONNX batching in `sync`.
  - **Wire protocol & MCP:** Direct-write zero-intermediate `Response::to_json`,
    zero-`Vec<char>` `&[u8]` JSON parser, incremental `scanned` cursor in
    `Client::read_line`, pre-folded MCP root checks, cached parent-dir
    confinement, $O(N)$ multiline match counting, and borrow-only
    `ArtifactStore::query`.
  - **UI & discovery frontends:** Single-normalized syntax highlighting,
    zero-`Vec` elision, gated `Mode::Settings` rows, buffered single-flush TUI
    paint, cached metadata & `home_dir()`, `#![no_std]` FreeType glyph/advance
    cache and span-split rounded-rect rasterizer on X11, `DC_BRUSH`/stack-UTF16/
    binary-search `index_at` on Windows, reused 64 KiB `getdents64` +
    `fstatat(dirfd)` + `DT_DIR` watch filtering on Linux, and single-pass MFT
    scanning + `FindFirstFileExW` on Windows.

## The archives

- `rgy-v0.3.0-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.3.0-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.3.0-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.3.0-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.3.0-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.3.0-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.3.0-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.3.0-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.3.0-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.3.0-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.3.0-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.3.0-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.3.0-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.3.0-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers, `rgy-0.3.0-x86_64.msi` (universal) and
`rgy-0.3.0-aarch64.msi`, from the Windows archives.

Apache-2.0 — the canonical text is `LICENSE` at the root, with the
detailed map in `COPYING` and third-party notices in `NOTICE`.

<!-- assets: rgy-v0.3.0-x86_64-windows.zip rgy-v0.3.0-avx2-windows.zip rgy-v0.3.0-znver4-windows.zip rgy-v0.3.0-avx512-windows.zip rgy-v0.3.0-aarch64-windows.zip rgy-v0.3.0-x86_64-linux.tar.gz rgy-v0.3.0-avx2-linux.tar.gz rgy-v0.3.0-znver4-linux.tar.gz rgy-v0.3.0-avx512-linux.tar.gz rgy-v0.3.0-x86_64-linux-musl.tar.gz rgy-v0.3.0-aarch64-linux.tar.gz rgy-v0.3.0-x86_64-freebsd.tar.gz rgy-v0.3.0-aarch64-apple-darwin.tar.gz rgy-v0.3.0-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
