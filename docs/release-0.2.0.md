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
- **crates.io** carries all forty-one crates at **0.2.0**.
- The **FreeBSD** archive is picked by `install.sh` from `uname -s` by
  itself; there is no login item there yet.

## What changed in 0.2.0

The crates are at **0.2.0** and the release is **0.2.0**. This release upgrades
the entire workspace to Rust 2024, ships the 57-language multilingual semantic
engine with a sub-millisecond Stage-2 ONNX LTR reranker, integrates `rgx 0.2.0`
and Tesla Valve routing, adds the Security 3-Lite `--mcp` server, bounds
multi-shard sync memory, and expands the launcher and Windows MSI:

- **Rust 2024 edition across the workspace.** Upgraded all workspace crates —
  including the vendored `rgx-*` and `rar-codec` crates — from Rust 2021 to
  Rust 2024 (`edition = "2024"`, `resolver = "3"`).
- **57-language multilingual semantic engine.**
  - Deterministic `#![no_std]` language detection (`LangId::ALL_NATURAL` across
    7 script families — `Latin`, `EastAsian`, `SoutheastAsian`, `Indic`,
    `Arabic`, `Cyrillic`, and `Other` — plus `LangId::Code` isolation,
    `LangProfile`, and `LANG_FLAG_MIXED` / `LANG_FLAG_PT_BR`).
  - SentencePiece Unigram tokenizer (`crates/embed/src/tokenizer/unigram.rs`),
    multilingual E5/mMARCO and `gte-multilingual-base` ONNX support in the
    model registry, late chunking, zero-copy pooling, single-pass tokenization,
    and an LRU query cache.
  - Model-aligned parent-child chunking (`ChunkerConfig::for_model`,
    `split_for_embedding`), PT-BR/ES/EN stemming and bidirectional PT-BR ↔ EN
    technical synonym expansion (`crates/core/src/stem.rs`), adaptive hybrid
    weights, and deterministic Q16.16 Relative Score Fusion.
  - Per-tab ordered language and sort preferences (`--lang-order`), CJK-in-BM25
    vector encoding, RaBitQ FWHT quantization with L1 LUT, AVX2/AVX-512 SIMD
    Hamming distance, streaming `BinaryIndex`, and a compressed Tier-3 MultiVec
    MaxSim index.
  - Offline custom and fine-tuned ONNX model installation (`rgy model install`
    with `tract-onnx` verification) alongside the fine-tuning kit
    (`scripts/finetune_rgy_embedder.py`, `docs/finetune-multilingual.md`).
- **Sub-millisecond `< 1 ms` Stage-2 Multilingual LTR ONNX reranker.** Added a
  16-feature `[16 -> 16 (ReLU) -> 1]` RankNet MLP reranker
  (`assets/models/multilingual_ltr_v1.onnx`), compiled `#![no_std]` counterpart
  `rgy_core::ltr::MULTILINGUAL_V1`, and `TractLtrReranker` (`--features onnx`)
  with bit-for-bit IEEE-754 `f32` parity across all 57 natural languages,
  `Code`, `Unknown`, and mixed-language chunks. Verified at **99.95% pairwise
  accuracy** and **NDCG@5 = 0.9991** (100% across all 7 script families,
  99.81% on mixed-language chunks), running in `8.04 µs` (ONNX) / `4.95 µs`
  (`#![no_std]`) for 100 candidates on CachyOS Linux (`--release`), plus the
  reproducible training and verification script `scripts/train_multilingual_ltr.py`.
- **Tesla Valve primary exact routing.** Wired Tesla Valve exact-arm and
  query-class routing into `RetrievalSession` (`bins/searchctl/src/session.rs`),
  added `searchctl tv <build|search|update|inspect>` (with `--pre-extract`),
  and added `--tv-dir` content queries.
- **Embedded `rgx 0.2.0` + `jtanukison 0.2.0` optimizations.**
  - Updated vendored `rgx-*` crates to upstream `0.2.0` (pinned `1b62be0` with
    `jtanukison 0.2.0`): `#![no_std]` slice-by-8 IEEE 802.3 CRC32
    (`crates/core/src/format.rs`), end-to-end OR n-gram pruning in TV query
    planning and search, configurable parallel `update_store`, and all 10
    embedded adapter families (`archive`, `office`, `pdf`, `tabular`, `mail`,
    `media`, `threed`, `llm`, `docs`, `inspect`).
  - Added `searchctl` inspection and diagnostic commands (`formats`, `inspect`,
    `outline`, `extract`, `doctor`, `--mcp-config`) and Levenshtein typo hints
    for unknown CLI options.
- **Security 3-Lite `--mcp` server with embedded `rgx` tools.**
  - Added `searchctl --mcp` (JSON-RPC 2.0 over stdio) exposing embedded `rgx`
    tools (`rgx_grep`, `rgx_multi_search`, `rgx_outline`, `rgx_inspect`,
    `rgx_formats`, `rgx_tv`, `rgx_facts`, `rgx_extract`), `rgy_files`,
    multilingual `rgy_retrieve`, `rgy_status`, `rgy_policy`,
    `tool_search`/`tool_call` (`--mcp-profile compact`), `artifact_query` LRU
    spilling, `resources/*`, and `prompts/*`.
  - Enforces canonical workspace root confinement, sensitive-file denylist,
    output secret redaction, elastic memory limits, runtime config lock, adapter
    kill switch, env sanitization, bounded JSON-RPC frames, execution timeouts,
    and append-only audit logging (`docs/mcp-security.md`,
    `docs/mcp-rgx-training.md`, `docs/rgy-mcp-skill/SKILL.md`).
- **Bounded-RAM sync and sharded retrieval.** Added bounded-RAM multi-shard
  `sync` flushing (`RGY_SHARD_FILES`, `RGY_SHARD_CHUNKS`, `RGY_SHARD_TEXT_BYTES`),
  zero-copy segment writes (`Store::write_segment_owned`), single-stat
  `prepare_file`, parallel `sync` workers, `u64` segment/text offsets, drive-root
  dotdir/binary/oversized pruning in `PollingSource` (including `C:\`-safe full
  sync), and parallel sharded retrieval (`ShardedIndex`).
- **Windows MSI `STARTLAUNCHER` option.** Added `STARTLAUNCHER` (defaulting to
  `1` when the Windows service is installed, or toggled via the Advanced dialog
  or CLI) to register `rgxy` startup for the installing account, persisted in
  `HKLM\Software\danalec\rgy` across upgrades alongside `STARTDAEMON` and
  `RGY_USER` (`packaging/msi/Product.wxs`, `packaging/msi/README.md`).
- **Launcher & UI improvements.**
  - Added an **inline calculator & unit/base converter** (`= <expr>`, e.g.
    `= 2 + 2 * 10`, `= 0xff to dec`, `= 4 gib to mib`; `Enter` copies the
    clean value in TUI and GUI without querying the daemon).
  - Added **split-pane live preview** (`Alt+P` / `>split` /
    `preview.layout`: `"overlay"` vs `"split"`), `#![no_std]` syntax and
    search-term highlighting (`rgy_launcher::highlight::highlight_line`), and
    adapter-backed document/archive previews (`pdf`, `docx`, `xlsx`, `xlsm`,
    `pptx`, `odt`, `ods`, `odp`, `epub`, `zip`).
  - Added **search mode cycling** (`Alt+M` / `>mode`: `Names` → `grep:` →
    `sem:` → `hybrid:` → `Names`) with compact header/status pills (`[GREP]`,
    `[SEM]`, `[HYBRID]`), **multi-select & batch actions** (`Ctrl+Space` or
    `Shift+Up`/`Shift+Down` toggles marks, `Ctrl+C` copies newline-joined
    marked paths, `Ctrl+D` batch-toggles stars, `Esc` clears marks first), and
    **quick directory browsing** (`Tab` enters a folder, `Backspace` at a
    trailing slash pops the parent, `~/...` home expansion).
  - Added commands & actions `>edit` (`Ctrl+E` when unbound, or `Alt+Enter` in
    GUI; launches `$VISUAL`/`$EDITOR` detached), `>copy-content`, `>save-tab`,
    `>mode`, and `>split`, plus **empty bar mode** (`empty.show`: `"hint"`,
    `"recent"`, or `"stars"`), interactive `>` / `/` command and filter palette
    completion, `esc.clear` two-stage `Esc`, and `Query`-based tab dialog
    editing.
  - Expanded **37 built-in WCAG-AA themes** across dark and light palettes in
    TUI and GUI with a live-preview `>theme` / `/theme` picker (`↑`/`↓`
    preview, `Enter` saves, `Esc` reverts), `--theme <name>` per-session
    override, **adaptive OS light/dark `"auto"` theme** (`overlay.theme`,
    `tui.theme`, `fzf.theme` = `"auto"`, `overlay.theme.dark` /
    `overlay.theme.light`, `RGY_THEME_MODE=light|dark`), **custom WCAG-AA JSON
    themes** (`~/.config/rgy/themes/*.json`, Windows `%APPDATA%\rgy\themes\*.json`,
    override `RGY_THEMES_DIR`), and accent colour swatches in theme palettes
    and settings panels.

## The archives

- `rgy-v0.2.0-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.2.0-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.2.0-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.2.0-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.2.0-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.2.0-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.2.0-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.2.0-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.2.0-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.2.0-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.2.0-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.2.0-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.2.0-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.2.0-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers, `rgy-0.2.0-x86_64.msi` (universal) and
`rgy-0.2.0-aarch64.msi`, from the Windows archives.

Apache-2.0 — the canonical text is `LICENSE` at the root, with the
detailed map in `COPYING` and third-party notices in `NOTICE`.

<!-- assets: rgy-v0.2.0-x86_64-windows.zip rgy-v0.2.0-avx2-windows.zip rgy-v0.2.0-znver4-windows.zip rgy-v0.2.0-avx512-windows.zip rgy-v0.2.0-aarch64-windows.zip rgy-v0.2.0-x86_64-linux.tar.gz rgy-v0.2.0-avx2-linux.tar.gz rgy-v0.2.0-znver4-linux.tar.gz rgy-v0.2.0-avx512-linux.tar.gz rgy-v0.2.0-x86_64-linux-musl.tar.gz rgy-v0.2.0-aarch64-linux.tar.gz rgy-v0.2.0-x86_64-freebsd.tar.gz rgy-v0.2.0-aarch64-apple-darwin.tar.gz rgy-v0.2.0-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
