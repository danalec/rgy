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
- **crates.io** carries all thirty-three crates at **0.1.11**.
- The **FreeBSD** archive is picked by `install.sh` from `uname -s` by
  itself; there is no login item there yet.

## What changed in 0.1.11

The crates are at **0.1.11** and the release is **0.1.11**: the line turns, and
the number says so. This release finishes the launcher's filter tabs and gives
the window a handle for its width.

- **Making a tab.** The `+` at the end of the strip opens a dialog with two
  fields — the tab's name and its filters — and the filters field suggests the
  **engine's** filters as you type: a word with no colon offers the filter
  words that begin with it, and a word with a colon offers that filter's own
  values where they are a fixed set (`type:`, `kind:`, `sort:`). `↑`/`↓` mark
  a suggestion, `Enter` takes it — or, with nothing marked, makes the tab —
  `Tab` moves between the fields and `Esc` cancels. A tab made in the dialog
  goes in right after the tab you were looking at and becomes the active one;
  a strip that is full refuses with a sentence. In the terminal, which has no
  mouse, `Ctrl+N` is the way in.
- **The tab keys.** `Ctrl+PageDown` / `Ctrl+PageUp` and `Ctrl+Tab` step the
  tabs, `Ctrl+N` opens the dialog, `Ctrl+Alt+Delete` closes the active tab
  (the last tab is never closed), and the caret's words moved to
  `Ctrl+Alt+←` / `Ctrl+Alt+→`. Every one of them is a row of `>settings`.
- **Reordering.** Hold `Ctrl+Alt` and drag a tab's title onto another tab: it
  lands where you put it, the tab you were on stays the tab you are on, the
  file is written and nothing is asked again.
- **Each tab keeps its list.** The rows, the selected row and the place the
  list was scrolled to come back when you return to a tab; the question is
  asked again behind them.
- **The order of the list.** A right-click on the field opens a menu with
  *list order*: **best match** (the default, which leaves a tab's own `sort:`
  alone), **name (A–Z)**, **modified (newest first)** and **index order**. The
  choice is the file's (`list.sort`) and joins the question last.
- **The `+` can sit at the left.** `tabs.plus` — a row of `>settings` — puts
  it before the first tab instead of after the last one; the tabs start after
  it. The default is the right end, where it has always been.
- **Resizing the width.** Hold `Ctrl+Alt` and the pointer over the window's
  left or right edge becomes a resize cursor: drag that edge and the window
  gets wider or narrower, the opposite edge staying where it is. It is the
  same `overlay.width` the settings panel steps, and the file is written when
  the button comes up. On Windows `Ctrl+Alt` is also the Magnifier's own
  combination, so with the Magnifier running the system can take the gesture
  before the launcher sees it.
- **Fixed:** the `+`'s hit box was measured in model units on a scaled screen,
  so on a 150% screen a press on the right half of the glyph opened nothing.
  The box now scales with the picture.
- **A star on a file.** `Ctrl+D` — or a click on the mark at the right of a row
  — stars the file. A starred result the search returned comes **first**, and a
  starred file the question did not match is not shown at all: a search is a
  search. The stars live in the launcher's own file beside the index, and a
  starred file's **content** is always searched by the content layer, wherever
  it lives — no reindex, no root to add it to.
- **Stopping the daemon from the panel.** `>settings` has an **advanced** row;
  with it on, a second row stops the service and closes every `searchd` of this
  installation — the tuned builds in `avx2\` and `znver4\` included — so the
  binaries can be overwritten by an update without uninstalling first. A
  service that refuses is not owned by the launcher, and the panel says which
  command to run as administrator. Another user's daemon is never touched: only
  images under this installation's own folder are ended.

## The archives

- `rgy-v0.1.11-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.1.11-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.1.11-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.1.11-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.1.11-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.1.11-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.1.11-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.1.11-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.1.11-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.1.11-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.1.11-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.1.11-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.1.11-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.1.11-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers, `rgy-0.1.11-x86_64.msi` (universal) and
`rgy-0.1.11-aarch64.msi`, from the Windows archives.

Apache-2.0 — the canonical text is `LICENSE` at the root, with the
detailed map in `COPYING` and third-party notices in `NOTICE`.

<!-- assets: rgy-v0.1.11-x86_64-windows.zip rgy-v0.1.11-avx2-windows.zip rgy-v0.1.11-znver4-windows.zip rgy-v0.1.11-avx512-windows.zip rgy-v0.1.11-aarch64-windows.zip rgy-v0.1.11-x86_64-linux.tar.gz rgy-v0.1.11-avx2-linux.tar.gz rgy-v0.1.11-znver4-linux.tar.gz rgy-v0.1.11-avx512-linux.tar.gz rgy-v0.1.11-x86_64-linux-musl.tar.gz rgy-v0.1.11-aarch64-linux.tar.gz rgy-v0.1.11-x86_64-freebsd.tar.gz rgy-v0.1.11-aarch64-apple-darwin.tar.gz rgy-v0.1.11-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
