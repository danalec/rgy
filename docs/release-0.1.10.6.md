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
macOS (FreeBSD has no login item yet). On Windows the installer also starts
the registered daemon immediately via `rgy-autostart start`, so the daemon is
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

- **AUR** (Arch Linux and derivatives) carries three binary packages at
  **0.1.10.6-1**: `rgy-search-bin` (installs the build your computer runs from
  the universal `x86_64-linux` archive, asking `./searchctl --cpu` during
  packaging), `rgy-search-avx2-bin` (pinned AVX2) and `rgy-search-znver4-bin`
  (pinned AMD Zen 4). The AUR carries **`rgy-search-git`** as well.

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
  yet.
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

## What changed in 0.1.10.6

The crates stay at **0.1.10** — the registry takes three numbers, the fourth
is the fix count on that line. 0.1.10.6 closes the Windows installation,
autostart, diagnostics and initial-indexing bugs found in end-to-end testing:

- **Non-elevated Windows Task Scheduler logon task (`rgy-autostart`).**
  `schtasks /Create /SC ONLOGON` without XML registers a machine-wide logon
  trigger that Windows refuses with `Access is denied` for every standard user,
  and imposes a 72-hour execution limit and battery cutoffs. `rgy-autostart
  install` now registers a per-user Task Scheduler 1.2 XML task scoped to the
  current user's `<UserId>` (succeeds without administrator rights, unlimited
  runtime, battery-safe, restart-on-failure) and cleans up any stale
  `HKCU\...\Run` entry under the same name.
- **Reliable immediate start (`rgy-autostart start`).** Added `rgy-autostart
  start` and `rgy_autostart::windows::start_registered`, which starts either
  the Task Scheduler task or the `HKCU\...\Run` fallback detached without a
  console window. Wired into `install.ps1`, Scoop's `[2]` post-install choice
  and `rgxy`'s `>daemon` action so immediate start works even on machines where
  only the registry fallback is available.
- **Honest `rgy-autostart doctor` and `status`.** Fixed `daemon_is_up()` so
  supervisor state is no longer shadowed while the initial index is building
  (reports `running: starting (indexing)` with the log file path), added
  Windows service (`rgy-searchd`) detection via `sc query`/`sc qc`, added
  missing-binary detection for stale registrations, and fixed `fix:` to name
  the real mechanism (`rgy-autostart start` for `HKCU\...\Run`, `schtasks /Run`
  for a task, `Start-Service` for the service).
- **Clean Windows background `searchd` startup and faster relisting.**
  Non-service `--listen pipe:...` launches with their own auto-created console
  now log to `%LOCALAPPDATA%\rgy\searchd.log` and call `FreeConsole()` (no
  popup console window); bare interactive `searchd` with zero arguments on a
  terminal now exits 2 with a clear hint instead of silently indexing
  `C:\Windows\System32` or `.` and blocking on stdin; and `list_all` on
  journal-less restarts now runs in parallel across the worker pool.

## The archives

- `rgy-v0.1.10.6-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.1.10.6-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.1.10.6-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.1.10.6-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.1.10.6-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.1.10.6-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.1.10.6-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.1.10.6-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.1.10.6-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.1.10.6-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.1.10.6-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.1.10.6-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.1.10.6-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.1.10.6-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers, `rgy-0.1.10.6-x86_64.msi` (universal) and
`rgy-0.1.10.6-aarch64.msi`, from the Windows archives.

Apache-2.0 — the canonical text is `LICENSE` at the root, with the
detailed map in `COPYING` and third-party notices in `NOTICE`.

<!-- assets: rgy-v0.1.10.6-x86_64-windows.zip rgy-v0.1.10.6-avx2-windows.zip rgy-v0.1.10.6-znver4-windows.zip rgy-v0.1.10.6-avx512-windows.zip rgy-v0.1.10.6-aarch64-windows.zip rgy-v0.1.10.6-x86_64-linux.tar.gz rgy-v0.1.10.6-avx2-linux.tar.gz rgy-v0.1.10.6-znver4-linux.tar.gz rgy-v0.1.10.6-avx512-linux.tar.gz rgy-v0.1.10.6-x86_64-linux-musl.tar.gz rgy-v0.1.10.6-aarch64-linux.tar.gz rgy-v0.1.10.6-x86_64-freebsd.tar.gz rgy-v0.1.10.6-aarch64-apple-darwin.tar.gz rgy-v0.1.10.6-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
