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
macOS (FreeBSD has no login item yet). On Windows the installer also runs the
logon task immediately with `schtasks /Run`, so the daemon is up in the current
session instead of only after the next logon. The digest is pinned inside the
installer, so a substituted download is refused before anything is unpacked.

**Already installed and the daemon is not running?** The installers gained a
post-install switch that registers (and, on Windows, starts) the daemon with no
download: `install.sh --activate` / `install.ps1 -Activate`. The same switch
works after a Scoop, AUR, extracted-archive or crates.io install, which never
run the one-line installer. `rgy-autostart doctor` reports what is registered,
whether the daemon is up, and the command that fixes it.

### Package managers

- **Scoop** (Windows) installs this release from the owner's bucket, and the
  same bucket carries `rgx`, the upstream engine this repository is built on.
  Its `pre_install` puts in place the build your computer runs — the
  archive carries all three, and nobody is asked which CPU they have — and
  its `post_install` asks how you want the daemon enabled: register it for
  the next logon, register it and start it now, or do nothing. The bucket
  also carries **`rgy-git`**: the same tree built from source on your own machine,
  with the SIMD your CPU carries. It needs Rust and the MSVC build tools, the
  install compiles the tree, and the build directory goes away with it.

  ```sh
  scoop bucket add danalec_scoop-alts https://github.com/danalec/scoop-alts
  scoop install danalec_scoop-alts/rgy
  ```

- **AUR** (Arch Linux and derivatives) carries three binary packages at
  **0.1.10.5-1**: `rgy-search-bin` (installs the build your computer runs from
  the universal `x86_64-linux` archive, asking `./searchctl --cpu` during
  packaging), `rgy-search-avx2-bin` (pinned AVX2) and `rgy-search-znver4-bin`
  (pinned AMD Zen 4). They install the prebuilt Linux archives, so no Rust
  toolchain is needed, and they conflict with one another because all three
  install `/usr/bin/searchctl`. Their `.install` scriptlet asks the same
  post-install question and explains that a root package install cannot
  register a daemon in your user session. The AUR carries
  **`rgy-search-git`** as well: the same tree built from source on your own
  machine, with the instruction set detected rather than asked about. It is
  the counterpart of the Scoop bucket's `rgy-git`.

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
  ([#474460](https://github.com/microsoft/winget-pkgs/pull/474460)) is still
  open awaiting a moderator, so `winget install` does not find this release
  yet. The MANUAL.md that travels in the archive states it plainly in its
  "The packages" section.
- **Homebrew** (macOS) is published in the project's own tap,
  [danalec/homebrew-rgy](https://github.com/danalec/homebrew-rgy), not in
  `Homebrew/homebrew-core`: the latter is Homebrew's own source repository,
  and the rgy formula belongs to a tap the project owns.
  `scripts/publish-homebrew.ps1` (and its `.sh` twin) push the formula
  straight to that tap's `main` on release day.

  ```sh
  brew tap danalec/rgy
  brew install rgy-search
  ```

  The canonical formula lives in this repository at
  `Formula/rgy-search.rb`; the tap is a distribution point. Both Apple
  silicon and Intel Macs are pinned to the SHA256 of their release archives.
- **Nix** — `flake.nix` installs the release archives with `nix build
  .#rgy-search` (and the AVX2 / Zen 4 outputs); `nix flake check` verifies the
  pinned SRI hashes against the real downloads.
- **crates.io** carries all thirty-three crates at **0.1.10** — the registry
  takes three numbers, while the release tag carries a fourth. The publish
  order is computed from the manifests and the index is waited on before
  each crate goes up (`scripts/publish-crates.sh` / `.ps1`).
- The **FreeBSD** archive is picked by `install.sh` from `uname -s` by
  itself; there is no login item there yet.

## What changed in 0.1.10.5

The crates are published at **0.1.10** — the registry takes three numbers, the
fourth is the release count on that line. 0.1.10.5 brings the universal x86_64
packaging, the Windows service MSI, the launcher quality-of-life pass and the
performance work:

- **The x86_64 archives carry the builds (`rgy --cpu`).** Nobody has to know
  which CPU they have to get the right one: `searchctl --cpu` (`rgy --cpu`)
  reports `portable`, `avx2` or `znver4` from CPUID and XGETBV, both x86_64
  archives carry all three builds, and `install.ps1` / `install.sh`
  (`-Build` / `--build`), Scoop's `rgy` manifest, AUR's `rgy-search-bin` and
  the x64 MSI all install the build the computer runs. See "The archives".
- **Windows service and installers (x64 universal and ARM64).**
  `searchd --service` runs under the Service Control Manager (`LocalSystem`,
  indexing `--user`), reports running before the first full index finishes and
  takes a stop in any state; a single daemon owns a pipe or socket name (with
  `searchd --index-once` for scheduled rebuilds beside a daemon);
  `rgy-autostart install --launcher-only` registers only the launcher; the
  per-machine MSI (`rgy-0.1.10.5-x86_64.msi` universal and
  `rgy-0.1.10.5-aarch64.msi`) installs the service, remembers upgrade choices
  and installs cleanly silently.
- **Launcher (`rgxy`) quality of life and visual polish.** JSONC settings and
  per-monitor placement (query text stays left-aligned by default); caret over
  an empty field; Tab completion for commands and filters (`ext:`, `type:`,
  `file:`, `folder:`, `grep:`); path-stable selection across answers; empty
  result and hint lines; actions column taking width only while focused; up to
  30 rows on tall displays; word navigation (`Ctrl+A`/`E`,
  `Ctrl+Left`/`Right`); X11 caret and scroll highlight fixes; query history
  (`Ctrl+Up`/`Down`); middle truncation keeping the extension on Windows and
  X11; mouse click, double-click, wheel and action clicks on Windows and X11;
  an `F1` keybinding help panel; and `>daemon` to register and start the
  daemon from the launcher without elevation.
- **Performance and the cold perf gate.** Overlapped named-pipe reads on
  Windows; name queries sent on the keystroke (debounce kept only for content
  queries); extension-only globs answered from names and cached; cold name
  scans cut to a third; and `bench-names.py --cold` adding gated cold baseline
  rows for both hosts.
- **Packages and pins.** All thirty-three crates go to crates.io at **0.1.10**;
  the installers, Homebrew tap (`danalec/homebrew-rgy`), Scoop bucket, AUR
  packages, `flake.nix` SRI hashes and winget manifests (x64 + arm64 MSI) move
  to 0.1.10.5 with real digests. `winget` still awaits a moderator on
  PR #474460; the FreeBSD archive is still picked by `install.sh` from
  `uname -s`; the two AVX-512 archives do not have an AUR package yet.

## The archives

- `rgy-v0.1.10.5-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.1.10.5-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.1.10.5-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.1.10.5-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.1.10.5-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.1.10.5-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.1.10.5-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.1.10.5-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.1.10.5-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.1.10.5-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.1.10.5-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.1.10.5-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.1.10.5-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.1.10.5-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

**Nobody has to pick a build.** The two x86_64 archives carry all three: the
portable build at the root, exactly as before, and the AVX2 and Zen 4 builds
under `avx2/` and `znver4/`. `rgy --cpu` is one word — `portable`, `avx2` or
`znver4` — and it is the build this machine runs. The one-line installers
ask it and put that build where the command is found, and say which one
they put; `-Build` / `--build` chooses one by hand. A machine that runs
neither of the tuned builds gets the portable one, and an archive that was
unpacked by hand runs from its root exactly as it always did. The ARM and
the macOS archives have one build each: each is already the one for its CPU.

The AVX2, Zen 4 and generic AVX-512 builds are for the CPUs that can run
them and nobody else: the Zen 4 one starts with an illegal instruction on a
baseline x86_64 CPU, and the AVX2 one on a CPU older than Haswell. The
generic AVX-512 one is the portable member of that family — `x86-64-v4`
is the level both Zen 4 and Intel's AVX-512 CPUs share. The portable builds
run anywhere, and they pick their kernels at run time. The SIMD variants
are `-C target-cpu=x86-64-v3` (AVX2), `-C target-cpu=znver4` (Zen 4) and
`-C target-cpu=x86-64-v4` (generic AVX-512), applied only to the target's
own artifacts so the build scripts still run on the building machine.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. The two
x86_64 archives are then assembled by a job of their own from the three
builds of their platform, and it asks the result which build it is before it
is kept. The
installers, the winget manifest and the Homebrew formula pin the real
digests of the archives they install. The CI release matrix that produces
them is the same matrix that gates the tree; the Windows and Linux x86_64
variants are also built and checked locally before the run. A separate CI
job builds the Windows installers, `rgy-<version>-x86_64.msi` and
`rgy-<version>-aarch64.msi`, from the Windows archives and keeps them as
the `rgy-msi` and `rgy-msi-aarch64` artifacts; they are not among these
fourteen archives, and the `SHA256SUMS` does not name them. The x86_64
installer carries the three builds too and installs the one the computer
runs.

Apache-2.0 — the canonical text is `LICENSE` at the root, with the
detailed map in `COPYING` and third-party notices in `NOTICE`.

<!-- assets: rgy-v0.1.10.5-x86_64-windows.zip rgy-v0.1.10.5-avx2-windows.zip rgy-v0.1.10.5-znver4-windows.zip rgy-v0.1.10.5-avx512-windows.zip rgy-v0.1.10.5-aarch64-windows.zip rgy-v0.1.10.5-x86_64-linux.tar.gz rgy-v0.1.10.5-avx2-linux.tar.gz rgy-v0.1.10.5-znver4-linux.tar.gz rgy-v0.1.10.5-avx512-linux.tar.gz rgy-v0.1.10.5-x86_64-linux-musl.tar.gz rgy-v0.1.10.5-aarch64-linux.tar.gz rgy-v0.1.10.5-x86_64-freebsd.tar.gz rgy-v0.1.10.5-aarch64-apple-darwin.tar.gz rgy-v0.1.10.5-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
