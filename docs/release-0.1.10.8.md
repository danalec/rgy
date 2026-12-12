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
  service). The submission
  ([#474460](https://github.com/microsoft/winget-pkgs/pull/474460)) is tracked
  in `microsoft/winget-pkgs`.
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
- **crates.io** carries all thirty-three crates at **0.1.10** — the registry
  takes three numbers, while the release tag carries a fourth.
- The **FreeBSD** archive is picked by `install.sh` from `uname -s` by
  itself; there is no login item there yet.

## What changed in 0.1.10.8

The crates stay at **0.1.10** — the registry takes three numbers, the fourth
is the fix count on that line. 0.1.10.8 gives the launcher **filter tabs**:
presets of the engine's own filters that join what you type, on every face.

- **A tab is a preset, and it joins the query.** Each tab has a name and a
  filter text written in the engine's own syntax (`ext:pdf size:>10m`), and the
  active tab's filters join what you type. The preset is **not** rewritten: the
  launcher's short words (`file:`, `folder:`, `doc:`, `pic:`, `video:`,
  `audio:`) are rewritten into the engine's before the engine sees the query,
  and a preset is already the engine's — rewriting it would change what it
  means. Only the words you type go through the rewrite.
- **A strip above the field**, on the window and in the terminal, listing the
  tabs and marking the active one. It is drawn only when there are two or more
  tabs, so a launcher with a single tab looks exactly as it always did. The two
  window backends hit-test the same geometry, so a press that lands on a tab
  selects that tab; the terminal has no mouse, so it has the keys only.
- **`Ctrl+PageDown` and `Ctrl+PageUp`** step the tabs, through the same key
  table every other shortcut comes from: a key you gave to another action does
  not step the tabs.
- **The presets are edited in the settings panel**, where the other settings
  are: a row for how many tabs there are, and a name/filters pair for each. The
  settings file carries them — `tabs`, then `tab.<n>.label` and
  `tab.<n>.filters` — and a count nobody can read keeps the tabs instead of
  throwing every preset away.
- **A tab is a different question.** Switching tabs asks again, so the rows on
  the screen always answer the question you are asking; an empty field is still
  a question when the active tab has filters.
- **Fixed:** the panel's defaults row restored the settings without giving the
  tabs back to the model, so the strip and the preset survived a "restore
  defaults". It now takes the tabs back with everything else.
- **Seven more colour themes.** `dracula`, `gruvbox`, `solarized`,
  `tokyo-night`, `everforest`, `catppuccin` and `solarized-light` join `warm`,
  `midnight`, `dark-cool`, `light`, `high-contrast` and `nord` — and every
  face reads the same table: the window, the terminal and the picker. A test
  holds every template to a legibility rule: the words on the background and
  on the selected band at 4.5:1, every mark at 3:1, and the marks told apart
  from the words.

## The archives

- `rgy-v0.1.10.8-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.1.10.8-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.1.10.8-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.1.10.8-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.1.10.8-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.1.10.8-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.1.10.8-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.1.10.8-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.1.10.8-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.1.10.8-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.1.10.8-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.1.10.8-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.1.10.8-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.1.10.8-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers, `rgy-0.1.10.8-x86_64.msi` (universal) and
`rgy-0.1.10.8-aarch64.msi`, from the Windows archives.

Apache-2.0 — the canonical text is `LICENSE` at the root, with the
detailed map in `COPYING` and third-party notices in `NOTICE`.

<!-- assets: rgy-v0.1.10.8-x86_64-windows.zip rgy-v0.1.10.8-avx2-windows.zip rgy-v0.1.10.8-znver4-windows.zip rgy-v0.1.10.8-avx512-windows.zip rgy-v0.1.10.8-aarch64-windows.zip rgy-v0.1.10.8-x86_64-linux.tar.gz rgy-v0.1.10.8-avx2-linux.tar.gz rgy-v0.1.10.8-znver4-linux.tar.gz rgy-v0.1.10.8-avx512-linux.tar.gz rgy-v0.1.10.8-x86_64-linux-musl.tar.gz rgy-v0.1.10.8-aarch64-linux.tar.gz rgy-v0.1.10.8-x86_64-freebsd.tar.gz rgy-v0.1.10.8-aarch64-apple-darwin.tar.gz rgy-v0.1.10.8-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
