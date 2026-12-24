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

## What is new in 0.9.0

This release relicenses the entire workspace to **AGPL-3.0-only or Commercial**
(`LICENSE`, `LICENSE-COMMERCIAL`, `COPYING`, `NOTICE`), aligns dependencies to
`tanukijson 0.9.0` and `bpath-simd 0.3.0`, overhauls the Wayland backend and
Linux installers across 28+ desktops/WMs, and rolls up all CAS, interactive
plot, settings, Windows service, and hardening improvements since `0.6.0`:

- **Dual license (`AGPL-3.0-only` + Commercial) & `0.9.0` alignment.** Moves all
  41 published crates and the workspace root to GNU AGPL-3.0 (`LICENSE`) with a
  commercial option (`LICENSE-COMMERCIAL`), preserving third-party attributions
  in `NOTICE`. Updates vendored `rgy-vendored-core` and `rgy-ann` to
  `tanukijson 0.9.0` and `bpath-simd 0.3.0`.
- **Wayland protocol polish & multi-DE / `gamescope` support.** Upgrades
  `wl_seat` to `v9` (`axis_value120` with `axis_discrete` and `< v5` fallbacks),
  adds native `wl_data_offer::RECEIVE` paste caching, `ShmBuf` buffer pooling
  (up to 4 buffers), `wl_display::EV_ERROR` reporting, protocol version-gating
  (`DAMAGE_BUFFER`, `SET_BUFFER_SCALE`, `wl_data_offer`), `xdg_toplevel` move /
  min-max size / close handling, DPI updates on `wl_surface::EV_ENTER`,
  `Clipboard::NotText` short-circuits, `xkb_compose` reset on blur and
  modifier chords, hover resize/pointer cursors, `Desktop::Gamescope` detection
  and unlisted-DE guarding, and scoping of COSMIC shortcut checks and
  `GlobalShortcuts` portal calls to supported desktops. Verified across COSMIC,
  Mutter / GNOME Shell, `gamescope`, Sway/Hyprland/KDE diagnostics, and Xvfb.
- **Linux installer & AUR revamp.** Expands `install.sh`, `scripts/gen-aur.py`,
  and all AUR `.install` hooks to detect 28 DEs/WMs (including `gamescope`),
  surface desktop-specific global shortcut setup, and clarify the role of
  `searchd`.
- **Interactive plots: 2D and 3D, anti-aliased, resize & clipboard copy.**
  `plot`, `polar`, `param`, and `plot3d` draw in the pane on Windows (GDI) and
  X11/Wayland with hover `(x, y)` readout, pan, pointer-centered zoom,
  double-click reset, draggable height (`64` to `480` px), expand (`Alt+G`),
  `/cas-plot-export` (SVG/PNG), `/cas-plot-copy` and direct `Ctrl+C` clipboard
  copy, and optional OpenGL acceleration (`calc.plot_gpu`, off by default).
- **9-category Settings panel, CAS fonts & keep-open controls.** Splits
  Settings into `General`, `Appearance`, `Vision`, `CAS`, `Search`, `Tabs`,
  `Shortcuts`, `Advanced`, and `All`, adds `Ctrl+Alt+=` keep-open toggle,
  per-tab and CAS keep-open, searchable system CAS font picker (`cas.font`,
  `cas.font_size`), restyled Load/Save icons, and a CAS header pill with last
  calculation time.
- **Windows service index detection, `CleanCache` & TUI parity.** Picks the
  fresher valid index between local cache and `%ProgramData%\rgy\<digest>.idx`,
  keeps live `Daemon`/`Index` diagnostics visible in `Advanced`, adds
  `rgxy --clean-cache` (`--dry-run` and `Advanced` row, stopping readers first),
  adds `F5`/`r` live daemon status re-probing, and brings TUI `IndexInfo`,
  `delete_index`, and `index_is_service` to parity.
- **Reliability, privacy & tree hygiene.** Adds `PRIVACY.md` and WinGet
  `ProductCode` entries, routes `.cas`/`.cas-theme` CLI arguments into CAS,
  fixes `rat(1e-10)` and wide plot ranges (`1e-10` to `1e308`), moves plot/draft
  file & clipboard writes off the window thread, bounds platform login-item tool
  calls with deadlines, saves CAS drafts atomically, removes unused/misplaced
  dependencies, trims verbose comments, and pins the vendored `crates/rgx-*`
  base to `rgx` commit `c0aae0b`.

## The archives

- `rgy-v0.9.0-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.9.0-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.9.0-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.9.0-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.9.0-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.9.0-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.9.0-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.9.0-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.9.0-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.9.0-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.9.0-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.9.0-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.9.0-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.9.0-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers (`rgy-0.9.0-x86_64-setup.exe`,
`rgy-0.9.0-aarch64-setup.exe`, `rgy-0.9.0-x86_64.msi`, and
`rgy-0.9.0-aarch64.msi`) from the Windows archives.

AGPL-3.0-only or Commercial — the canonical text is `LICENSE` at the root, with
commercial terms in `LICENSE-COMMERCIAL`, the detailed map in `COPYING`, and
third-party notices in `NOTICE`.

<!-- assets: rgy-v0.9.0-x86_64-windows.zip rgy-v0.9.0-avx2-windows.zip rgy-v0.9.0-znver4-windows.zip rgy-v0.9.0-avx512-windows.zip rgy-v0.9.0-aarch64-windows.zip rgy-v0.9.0-x86_64-linux.tar.gz rgy-v0.9.0-avx2-linux.tar.gz rgy-v0.9.0-znver4-linux.tar.gz rgy-v0.9.0-avx512-linux.tar.gz rgy-v0.9.0-x86_64-linux-musl.tar.gz rgy-v0.9.0-aarch64-linux.tar.gz rgy-v0.9.0-x86_64-freebsd.tar.gz rgy-v0.9.0-aarch64-apple-darwin.tar.gz rgy-v0.9.0-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
