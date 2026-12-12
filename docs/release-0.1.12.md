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
- **crates.io** carries all forty-one crates at **0.1.12**.
- The **FreeBSD** archive is picked by `install.sh` from `uname -s` by
  itself; there is no login item there yet.

## What changed in 0.1.12

The crates are at **0.1.12** and the release is **0.1.12**. This release updates
the vendored **rgx** content engine and format adapters to **0.1.15**, fixes
`searchctl --limit` for multi-line content queries, and closes a codebase-wide
reliability, security and FFI audit:

- **Vendored rgx updated to 0.1.15.** Brings upstream hardening across `memmap2`
  (range checks, zero-length guards, dangling pointer for zero-length Windows
  mappings), SIMD/VM (`INLINE_LIST_CAP` growth avoiding short-pattern panics),
  regex parser bounds (rejecting unbounded repetition/nesting/AST cost cleanly),
  adapter parsers/timeouts (PDF multi-subsection xref, XLSX, CPIO, Rock Ridge,
  7z/RAR/CFB/zstd/bzip2/blosc, and polling `docs` subprocess cleanup without
  blocking on grandchild pipe handles), and TV store bounds/compact handle
  handling.
- **Content `--limit` caps matching lines.** `searchctl --limit N` on content
  and PDF queries now caps the total matching lines printed (both via daemon and
  local fallback) rather than capping only files.
- **Security, cryptography and binary decoders.**
  - Sealed segments mix `SegmentKind` into the XChaCha20-Poly1305 nonce via a
    new `FLAG_NONCE_KIND` header flag, while still opening legacy segments sealed
    by earlier releases (rewritten automatically on the next sync).
  - Exchange bundles move to `VERSION = 2` with per-kind nonces and still accept
    v1 bundles; `searchctl sync --serve` generates a fresh random salt per
    served bundle.
  - Added checked length and remaining-byte bounds before allocations across
    bundle, lexical, format and IVF decoders, plus `u8::MAX` prefix clamping in
    the lexical dictionary encoder.
- **FFI, ABI and platform launchers.**
  - X11: fixed `XGetWindowProperty` argument order (`actual_type`/`actual_format`),
    `_NET_WORKAREA` box coordinates, `Window::drop` cleanup order, scrollbar thumb
    clamp on short windows, and `GrabModeSync` double-tap hotkey replay (preventing
    self-double-counting and frozen grabs in modal/clipboard wait loops).
  - Windows & macOS: aligned Win32 `KeyEventRecord`/`InputRecord` layouts,
    `OBJ_FONT = 6`, `GetTextFaceW` parameter order, `GetSystemTimeAsFileTime`
    return type, and `ReadDirectoryChangesW` slack/overflow rescan handling;
    restricted macOS `$INODE64` link names strictly to `x86_64` macOS and used
    `CStr` literals for `sysctlbyname`.
- **Search, indexing, watchers and daemon reliability.**
  - Fixed `cap_per_file` for caps > 1, HNSW compaction entry point and level
    descent, ONNX preview UTF-8 boundaries, and 3-byte UTF-8 case folding in the
    tokenizer (existing lexical indexes adopt the updated folding on their next
    sync).
  - Fixed name-query axis/filter parsing, `NameKey::narrows` soundness, fuzzy
    1-miss bitmap DP, incremental `Session::rerank` preservation of overlay
    entries, `Saved::remember` oldest-first eviction, `searchctl` limit saturation
    and vector-unusable kept-state handling.
  - Fixed `inotify` buffer draining, `add_watch` ordering, `Drop` descriptor
    closing, move-cookie pairing and `IN_CLOSE_WRITE` handling; fixed `searchd`
    root path joining, `--serve --tv-dir` directory scope/flag handling,
    per-connection socket resilience, Windows pipe acceptor exponential backoff,
    and PowerShell elevated `-ArgumentList @(...)` whitespace quoting.
  - Bound `Ctrl+A` to `select-all` by default in `rgxy` (both the floating
    window and terminal interface), alongside full query editing shortcuts:
    `Ctrl+X` (cut selection), `Ctrl+Shift+Left`/`Ctrl+Shift+Right`
    (word selection), `Ctrl+Z` / `Ctrl+Y` / `Ctrl+Shift+Z` (undo/redo stack),
    and double-click word / triple-click select-all in the search field.
  - Added quick actions `OpenTerminal` (`>terminal`), `CopyName`
    (`>copy-name`), and `CopyFolder` (`>copy-folder`) to the launcher
    command/action menu (`Ctrl+K` legend dynamically padded), plus a
    two-step confirmation and in-progress indicator for deleting the index
    in `rgxy` settings.
  - Added `#![no_std]` `.gitignore` matching and `ExclusionProfile` presets
    (`--gitignore`, `--exclude-profile <none|dev>`) in `rgy-discovery`,
    `searchctl`, and `searchd`.
  - Fixed four `kept.tsv` bugs (keeping live in-root files indexed when
    unstarred, refreshing modified held starred files outside `--root`,
    excluding failed starred extractions from `kept.tsv`, and consistent
    case folding) and added quiet on-demand indexing of starred (`Ctrl+D`)
    files before content retrieval queries.
  - Added the automated two-stage GitHub release workflow
    (`.github/workflows/release.yml`).

## The archives

- `rgy-v0.1.12-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.1.12-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.1.12-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.1.12-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.1.12-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.1.12-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.1.12-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.1.12-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.1.12-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.1.12-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.1.12-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.1.12-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.1.12-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.1.12-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers, `rgy-0.1.12-x86_64.msi` (universal) and
`rgy-0.1.12-aarch64.msi`, from the Windows archives.

Apache-2.0 — the canonical text is `LICENSE` at the root, with the
detailed map in `COPYING` and third-party notices in `NOTICE`.

<!-- assets: rgy-v0.1.12-x86_64-windows.zip rgy-v0.1.12-avx2-windows.zip rgy-v0.1.12-znver4-windows.zip rgy-v0.1.12-avx512-windows.zip rgy-v0.1.12-aarch64-windows.zip rgy-v0.1.12-x86_64-linux.tar.gz rgy-v0.1.12-avx2-linux.tar.gz rgy-v0.1.12-znver4-linux.tar.gz rgy-v0.1.12-avx512-linux.tar.gz rgy-v0.1.12-x86_64-linux-musl.tar.gz rgy-v0.1.12-aarch64-linux.tar.gz rgy-v0.1.12-x86_64-freebsd.tar.gz rgy-v0.1.12-aarch64-apple-darwin.tar.gz rgy-v0.1.12-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
