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

## What is new in 0.6.1

This patch release focuses on settings ergonomics, Windows service index
detection, CAS font customization, TUI parity, privacy documentation, and cache
maintenance:

- **9-category Settings panel & keep-open controls.** Splits Settings into
  `General`, `Appearance`, `Vision`, `CAS`, `Search`, `Tabs`, `Shortcuts`,
  `Advanced`, and `All` (GUI opens on `General` with `Keep bar open on blur`
  visible immediately and auto-keeps open while Settings is open). Adds a
  local-only `Ctrl+Alt+=` shortcut to toggle `overlay.keep_open`, per-tab
  `tab.<n>.keep_open`, and a dedicated `CAS` tab starting with the `calc.enabled`
  switch plus `cas.keep_open` (auto keep-open while CAS is active). Also fixes
  `/settings` command palette restoration when reopening after blur.
- **CAS font customization & searchable system font picker.** Adds `cas.font`
  and `cas.font_size` (`auto` or `10..=28` px) across `settings.tsv`,
  `settings.json`, `.cas-theme` skins, Windows GDI (with inline `FaceBuf`
  hit-test alignment), X11/FreeType, and TUI. Pressing `Enter` on `CAS font`
  opens a searchable picker (`EnumFontFamiliesExW` on Windows, `fc-list` on
  Unix with preset fallback) with `mono` badges, custom family input, live
  preview (`Esc` reverts), and `(fallback)` indicator when a font is absent.
- **Windows service index detection & live `Daemon` diagnostics.** Fixes
  `Setting::IndexInfo`, status-bar index age, `--doctor`, and `--tui` missing
  the Windows service index under `%ProgramData%\rgy\<digest>.idx` (picking the
  fresher valid index between local cache and service). Shows `service`/`local`
  origin, groups entry counts with thousands separators, keeps read-only
  `Daemon` (live `PID`, uptime, entry count, feed, catch-up, `TV`) and `Index`
  rows always visible in `Advanced`, copies the `.idx` path on `Enter`, warns
  when `IndexSync`/`IndexDelete` targets the local cache while the service index
  is displayed, and reports orphan `.idx` caches in `--doctor`.
- **Orphan cache cleanup (`rgxy --clean-cache`).** Removes stale `.idx` caches
  and their `.meta`/`.rules` sidecars inside the per-user cache directory only
  (never touching the active root's blob or `%ProgramData%\rgy\`), with
  `--dry-run` preview support.
- **TUI parity & refresh shortcuts.** Implements `Runner::delete_index` (scoped
  strictly to the writable local cache) and `Runner::index_is_service` in
  `TuiActions`, adds `service`/`local` origin and path copy on `Enter` in TUI
  `IndexInfo`, and adds a manual status refresh: `F5` in the window and `r` in
  the terminal, both of which refresh by asking the daemon again instead of
  re-reading the status they already had.
- **Privacy policy, WinGet & manifest cleanup.** Adds `PRIVACY.md` (linked via
  `PrivacyUrl` in `.winget/danalec.rgy-search.locale.en-US.yaml`), adds verified
  MSI `ProductCode` entries to `.winget/danalec.rgy-search.installer.yaml`,
  fixes Windows MSVC build issues in `crates/launcher-windows/src/paint.rs`,
  and removes unused `[workspace.package]` fields and redundant
  `package.homepage` warnings across 29 native manifests.
- **`CleanCache` in `Advanced`, and the readers stopped first.** The cleanup
  `rgxy --clean-cache` performs is a settings row now, and the readers of an
  index are stopped before that index is deleted.
- **README slimmed, with the detail in `docs/`.** The long sections collapse
  behind `<details>`, what they carried lives in its own document under
  `docs/`, and the CAS preview is a live screenshot of the pane.
- **Interactive plots: 2D and 3D, anti-aliased, with export.** `plot`,
  `polar`, `param` and `plot3d` draw in the pane on Windows (GDI) and X11,
  with a hover `(x, y)` readout, pan, zoom about the point under the pointer,
  double-click reset, and a plot height that drags (`64` to `480` px) and
  expands (`Alt+G`). `/cas-plot-export` writes the plot as SVG or PNG and
  `/cas-plot-copy` puts it on the clipboard; `calc.plot_gpu` (off by default)
  draws through OpenGL and falls back to the built-in rasterizer.
- **CAS header: the pill and the calculation time.** The header shows a `CAS`
  pill and how long the last calculation took, and the Load and Save icons
  are restyled.
- **Fix: `.cas` and `.cas-theme` files given on the command line open in
  CAS.** They were accepted by the parser and never routed to the draft
  loader or the skin importer.
- **Review fixes in this pass: what the window and the terminal do.** A plot
  range is drawn from `1e-10` wide up to `1e308` wide, and a range that
  cannot be drawn says why on its own line; `rat(1e-10)` is `1e-10` and no
  longer `0`; the file and clipboard writes for drafts and plots moved off
  the window thread; the platform tools the login item runs (`schtasks`,
  `reg`, …) are stopped at a deadline of 10 s for a query and 30 s for an
  action, so a hung tool no longer hangs the launcher; the four panel
  confirmations (keys, filter, click) disarm together; `F5` in the window and
  the terminal re-probes the daemon instead of re-reading old status; and CAS
  drafts save atomically, with a draft bounded before it is loaded.
- **Review fixes in this pass: the tree.** Unused dependencies removed, and
  the dependencies only one platform reaches moved to that platform's target
  table; verbose comments trimmed across the native crates; a race in the
  vendored archive adapter's suite (three failed runs in thirty) fixed by a
  local patch; and the vendored trees synced to rgx commit `c0aae0b` (source
  only, no code change).

## The archives

- `rgy-v0.6.1-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.6.1-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.6.1-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.6.1-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.6.1-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.6.1-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.6.1-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.6.1-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.6.1-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.6.1-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.6.1-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.6.1-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.6.1-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.6.1-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers (`rgy-0.6.1-x86_64-setup.exe`,
`rgy-0.6.1-aarch64-setup.exe`, `rgy-0.6.1-x86_64.msi`, and
`rgy-0.6.1-aarch64.msi`) from the Windows archives.

Apache-2.0 — the canonical text is `LICENSE` at the root, with the
detailed map in `COPYING` and third-party notices in `NOTICE`.

<!-- assets: rgy-v0.6.1-x86_64-windows.zip rgy-v0.6.1-avx2-windows.zip rgy-v0.6.1-znver4-windows.zip rgy-v0.6.1-avx512-windows.zip rgy-v0.6.1-aarch64-windows.zip rgy-v0.6.1-x86_64-linux.tar.gz rgy-v0.6.1-avx2-linux.tar.gz rgy-v0.6.1-znver4-linux.tar.gz rgy-v0.6.1-avx512-linux.tar.gz rgy-v0.6.1-x86_64-linux-musl.tar.gz rgy-v0.6.1-aarch64-linux.tar.gz rgy-v0.6.1-x86_64-freebsd.tar.gz rgy-v0.6.1-aarch64-apple-darwin.tar.gz rgy-v0.6.1-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
