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

## What is new in 0.9.1

This patch release eliminates the silent content-search ceilings and line
truncations, adds exact zero-allocation omission reporting and streaming
`--max-count` / `--max-filesize` / `--max-columns` controls, refreshes saved
indexes incrementally by folder modification time without full walks, and
closes the 2026-12-26 Linux desktop/installer hardening pass:

- **Uncapped content search & exact zero-allocation omission notices.** Removes
  the silent 800-file (`limit × 16`) and 200,000-candidate ceilings via
  `scan_all_paths` / `scan_all_paths_ex` so listings, `--count`, `--pick`, and
  `searchd` read every candidate needed. Adds `CollectMode` (`CountOnly`,
  `LineNumbersOnly`, `Full`) and `count_omitted`: `--count` allocates zero
  strings, while listings bound peak memory to `max_per_file` strings per file
  in adaptive streaming batches (`16..64 → 256 → 512`) and still report exact
  omitted match counts on `stderr`.
- **`--max-count`, `--max-filesize`, `--max-columns` & long-line snippets.**
  Adds `#![no_std]` `parse_size` and three content-cap flags: `--max-count`
  (default `5`, `0` = unlimited, enforced per file across `|` alternatives),
  `--max-filesize` (default `1m`, `0` = unlimited; explicit `size:` upper bounds
  above `1 MiB` also raise it, enforced across plain files and format adapters
  via `AdapterOutcome::TooLarge` without silent truncation), and `--max-columns`
  (default `400`, `0` = full line, extracting UTF-8-safe match-centered
  `[col N]` snippets for every match stretch on minified/long lines).
- **Adjacent routes: `--pick`, `--daemon`, `--tv-dir` & `searchd`.** Drops the
  250 ms timeout in `searchctl --pick` content queries, stopping at the first
  matching byte per file and streaming deduplicated paths to `fzf` with
  deferred `stderr` omission notices; applies `--max-count` and UTF-8-safe
  `--max-columns` on `--daemon` responses; fixes smart-case and adds direct-mode
  fallback (`-U`, `fuzzy:`, `jpath:`, `fact:`) on `--tv-dir`; and adaptive
  parallel round sizing in `verify_parallel_at`.
- **Fast saved-index refresh & canonical filtered-cache isolation.** Before
  reusing a saved index, `searchctl` relists only the folders whose modification
  time changed (keeping the last full walk's age), uses single-pass atomic
  short-circuit change detection on filtered walks (`--gitignore`,
  `--rgyignore`, following symlinked roots and ignore files), supports full
  Ctrl-C cancellation across every phase (preserving `interrupt::restore()`),
  and partitions filtered caches canonically via `persist::index_path_with` in
  both `searchctl` and `searchd`.
- **MCP exact `count_only`, `max_per_file` truncation & line-by-line `fuzzy`.**
  `rgx_grep`, `rgx_multi_search`, and `rgx_tv` (`action: "search"` / `tv_store`)
  now count every matching line under `count_only: true` with zero `LineHit`
  allocations (capping listed files at `max_matches` with `truncated: true`, and
  honoring `files_only` precedence), mark listings `truncated: true` whenever
  `max_per_file` drops matches, snap truncated snippets to UTF-8 codepoint
  boundaries, and evaluate `mode: "fuzzy"` strictly line-by-line without
  cross-newline bleed or full-file lowercase buffers.
- **Linux autostart, installer & terminal hardening.** Scopes user-service
  management strictly to entries `rgy-autostart` can observe, records installed
  documentation in `.rgy-installed-docs` with retry-hardened downloads in
  `install.sh` / `install.ps1`, restores cooked terminal mode on `SIGTERM` and
  decodes `Shift+Tab` in Unix TUI sessions, trims daemon frames exceeding the
  8 MiB client line cap to whole items, and unifies XDG cache resolution across
  all crates (ignoring relative `XDG_CACHE_HOME`).

## The archives

- `rgy-v0.9.1-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.9.1-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.9.1-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.9.1-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.9.1-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.9.1-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.9.1-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.9.1-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.9.1-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.9.1-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.9.1-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.9.1-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.9.1-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.9.1-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers (`rgy-0.9.1-x86_64-setup.exe`,
`rgy-0.9.1-aarch64-setup.exe`, `rgy-0.9.1-x86_64.msi`, and
`rgy-0.9.1-aarch64.msi`) from the Windows archives.

AGPL-3.0-only or Commercial — the canonical text is `LICENSE` at the root, with
commercial terms in `LICENSE-COMMERCIAL`, the detailed map in `COPYING`, and
third-party notices in `NOTICE`.

<!-- assets: rgy-v0.9.1-x86_64-windows.zip rgy-v0.9.1-avx2-windows.zip rgy-v0.9.1-znver4-windows.zip rgy-v0.9.1-avx512-windows.zip rgy-v0.9.1-aarch64-windows.zip rgy-v0.9.1-x86_64-linux.tar.gz rgy-v0.9.1-avx2-linux.tar.gz rgy-v0.9.1-znver4-linux.tar.gz rgy-v0.9.1-avx512-linux.tar.gz rgy-v0.9.1-x86_64-linux-musl.tar.gz rgy-v0.9.1-aarch64-linux.tar.gz rgy-v0.9.1-x86_64-freebsd.tar.gz rgy-v0.9.1-aarch64-apple-darwin.tar.gz rgy-v0.9.1-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
