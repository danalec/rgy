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

## What is new in 0.9.2

This release upgrades the embedded `rgx` engine to **0.10.0** (`tanukijson 0.10.0`,
3-valued Kleene dual-rail ZoneMap pruning, `XOR`/`ITE` filter DSL,
`CompiledFilterTape` with zero-I/O `UNSAT` short-circuiting, and `#![no_std]`
Fredkin `AstBitmaskTape` evaluation in `rgy-core`), delivers full native
**KDE Plasma** global-shortcut and `StatusNotifierItem` systray support across
Wayland and X11 with zero `glib2`/`gdbus` dependency, refines the CAS plot
resize bar, and fixes Linux installer and `rgy-autostart` edge cases:

- **Embedded `rgx 0.10.0` + `tanukijson 0.10.0` & Fredkin bitmask tapes.**
  Syncs all twelve vendored `rgx` crates to `rgx-v0.10.0`, bringing
  `tanukijson 0.10.0`, 3-valued Kleene dual-rail ZoneMap pruning, `XOR` /
  `IF..THEN..ELSE` (`ITE`) filter expressions, fused JSON escape prefiltering,
  and `CompiledFilterTape` / `FactBitmaskTape` with zero-I/O `UNSAT`
  short-circuiting across `fact:`, `rgy rgx facts`, and MCP `rgx_facts`,
  alongside an iterative `#![no_std]` Fredkin `AstBitmaskTape` compiler for
  `QueryAst` in `rgy-core`.
- **Native persistent D-Bus `GlobalShortcuts` portal & KDE Plasma `KGlobalAccel`
  shortcuts.** Replaces ephemeral `gdbus` subprocesses with a single persistent
  `#![no_std]` D-Bus session client (`rgy_launcher_x11::portal`) that keeps the
  portal session owner alive across `CreateSession`, `BindShortcuts` (with
  exact XDG `preferred_trigger` strings such as `ALT+space` and stable
  `rgxy_shortcuts` tokens), `Request.Response`, and unicast `Activated` signals
  (forwarding `activation_token` into `xdg_activation_v1::activate`). Adds
  native KDE Plasma `rgxy --register-shortcut` / `--unregister-shortcut`
  (`kde_shortcut.rs` + `install.sh`), writing `rgxy-toggle.desktop`
  (`X-KDE-GlobalAccel-CommandShortcut=true`), cleanly unbinding conflicting
  `Alt+Space` from `org.kde.krunner.desktop` while preserving `Alt+F2`, and
  applying changes live via `org.kde.KGlobalAccel.setForeignShortcutKeys` and
  inside `rgxy` Settings (`Ctrl+,`).
- **KDE Plasma `StatusNotifierItem` systray (Wayland & X11).** Prefers
  `StatusNotifierItem` over D-Bus on both Wayland and X11 (preventing KDE X11's
  `xembedsniproxy` from swallowing `XEmbed` icons), claims well-known
  `org.kde.StatusNotifierItem-<pid>-<seq>` bus names, serves all five
  `KIconLoader` sizes (`16, 22, 24, 32, 48`), handles re-entrant D-Bus calls
  during registration, and automatically re-registers across `plasmashell`
  restarts via `NameOwnerChanged`.
- **Intuitive bottom CAS plot resize bar.** Replaces the top 1px plot divider
  with a tactile 10px double-grip resize bar directly **below** the plot canvas
  on Wayland, X11, and Windows, with vertical resize cursors and natural drag
  direction while keeping the CAS sheet above stationary.
- **Linux installer & `rgy-autostart` hardening.** Fixes `rgy_is_musl` on
  non-FHS `glibc` distributions (NixOS, GNU Guix), fixes `rgy_register_desktop`
  / `rgy_unregister_desktop` in `install.sh` so man pages and `bash`/`zsh`/`fish`
  completions are always installed and uninstalled alongside `rgxy.desktop`,
  enforces absolute XDG base-directory paths, removes stale `.socket` units when
  switching `rgy-autostart` from `--on-demand` back to resident mode, scopes
  upgrade process checks to the current UID, and drops the obsolete `glib2`
  optional dependency from AUR and `.deb` packages.

## The archives

- `rgy-v0.9.2-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.9.2-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.9.2-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.9.2-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.9.2-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.9.2-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.9.2-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.9.2-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.9.2-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.9.2-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.9.2-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.9.2-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.9.2-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.9.2-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers (`rgy-0.9.2-x86_64-setup.exe`,
`rgy-0.9.2-aarch64-setup.exe`, `rgy-0.9.2-x86_64.msi`, and
`rgy-0.9.2-aarch64.msi`) from the Windows archives.

AGPL-3.0-only or Commercial — the canonical text is `LICENSE` at the root, with
commercial terms in `LICENSE-COMMERCIAL`, the detailed map in `COPYING`, and
third-party notices in `NOTICE`.

<!-- assets: rgy-v0.9.2-x86_64-windows.zip rgy-v0.9.2-avx2-windows.zip rgy-v0.9.2-znver4-windows.zip rgy-v0.9.2-avx512-windows.zip rgy-v0.9.2-aarch64-windows.zip rgy-v0.9.2-x86_64-linux.tar.gz rgy-v0.9.2-avx2-linux.tar.gz rgy-v0.9.2-znver4-linux.tar.gz rgy-v0.9.2-avx512-linux.tar.gz rgy-v0.9.2-x86_64-linux-musl.tar.gz rgy-v0.9.2-aarch64-linux.tar.gz rgy-v0.9.2-x86_64-freebsd.tar.gz rgy-v0.9.2-aarch64-apple-darwin.tar.gz rgy-v0.9.2-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
