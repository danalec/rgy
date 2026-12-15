# packaging/msi/cputier/src

## Overview

The custom action's DLL, in one file: two entry points Windows Installer
calls, the property reader they share, the copy, and the tests of the
parts that do not need an installer.

**Why a DLL and nothing else.** The installer cannot run `searchctl
--cpu` and read its answer — an executable custom action has no way to
hand stdout to a property — and it cannot ask the CPU itself: Windows
PowerShell 5.1 has no type that knows AVX2 (measured on the Windows
host), and a VBScript action leans on an engine Microsoft has deprecated.
A DLL loaded into the installer's own process can call the product's own
probe, and can set a property.

## Interface

- `[lib.rs:CpuTier]` — `extern "system" fn(*mut c_void) -> u32`, the
  entry point of the immediate custom action `RgyCpuTier`: it reads the
  CPU with `rgy_discovery::cpu::tier()` and sets `RGY_CPU` to that
  `Tier`'s `name()`. Returns `ERROR_SUCCESS` (0) or
  `ERROR_INSTALL_FAILURE` (1603).
- `[lib.rs:PutTheBuild]` — the deferred custom action `RgyPutTheBuild`:
  it reads `CustomActionData`, which the package hands it as
  `<INSTALLFOLDER>|<build>` (the directory with its trailing separator, a
  `|`, and the build's name), and copies the five binaries of
  `<directory><build>\` over the root's. For the portable build there is
  nothing to copy.
- `[lib.rs:property]` — reads one property of the install through
  `MsiGetPropertyW`, whose no-buffer call answers `ERROR_SUCCESS` and the
  length, terminator not included.
- `[lib.rs:put_the_build]` — the copy itself, on plain paths, which is
  why it can be tested without an installer.
- `[lib.rs:MsiSetPropertyW]` and `[lib.rs:MsiGetPropertyW]` — declared by
  hand with `#[link(name = "msi", kind = "raw-dylib")]`: the build needs
  no Windows SDK and no import library. The house pattern is to declare a
  platform call rather than bring a crate in.
- `[lib.rs:BINARIES]` — the five files an archive carries, by their
  Windows names; `[lib.rs:wide]` — a short ASCII word as a terminated
  wide string.

## Invariants

- There is **one rule** for which build a machine runs. This file holds no
  second copy of it: it calls `rgy_discovery::cpu::tier()`, the function
  `searchctl --cpu` prints, so the installer, the one-line installers and
  the binary cannot disagree about a machine — `[lib.rs:CpuTier]`.
- A deferred action is handed **no property of the session**, only its
  `CustomActionData`. `RGY_CPU`, set by `CpuTier` moments before in the
  same sequence, is not readable from `PutTheBuild`; the build's name
  travels in the data, after the last `|`, which a Windows path cannot
  carry — `[lib.rs:PutTheBuild]`.
- The copy leaves alone a root file that is **already** the tuned build's:
  a running binary cannot be written over, and on a repair there is
  nothing to change. A root file that is missing is put there —
  `[lib.rs:put_the_build]`.
- When the build's folder is not there, `PutTheBuild` returns
  **success**: that is an uninstall, whose files are gone before the
  action runs, and failing there would fail every uninstall of a tuned
  machine — `[lib.rs:PutTheBuild]`.
- The sizing call of `MsiGetPropertyW` with no buffer returns
  `ERROR_SUCCESS`, not `ERROR_MORE_DATA`, and its length excludes the
  terminator; a reader that insists on the other code, or reserves exactly
  the length, reads nothing, always. Measured 2026-11-28 against the
  installer's own log, which showed the data handed to the action while
  the action read none of it — `[lib.rs:property]`.
- Neither entry point starts a process, writes a file it was not asked
  to write, or asks for anything: CPUID and XGETBV are unprivileged, and
  the only calls made are the installer's own.

## Side Effects

- `[lib.rs:CpuTier]` — sets the property `RGY_CPU` of the install session
  it is called on, and nothing else.
- `[lib.rs:PutTheBuild]` — in the elevated half of a per-machine install,
  overwrites up to five files (`searchctl.exe`, `searchd.exe`,
  `rgy-autostart.exe`, `rgxy.exe`, `rgy.exe`) under the package's own
  install directory with the files of its `<build>\` subfolder.
- The DLL is never a file of the package: it lives in the `Binary` table
  and goes away with the installer's process.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
- That suite is the workspace's and does not know this crate, whose
  workspace it is not. Its own command — run by hand and by the `msi`
  job, because the DLL is a Windows one and the ubuntu clippy gate cannot
  compile it — is `cargo test --locked --target-dir <tree>/target
  --manifest-path packaging/msi/cputier/Cargo.toml --target
  x86_64-pc-windows-msvc`: `[lib.rs:tests]`, three tests that need no
  installer. The root takes the tuned build and keeps what is already it
  (`the_root_takes_the_tuned_build_and_keeps_what_is_already_it`), the
  data splits at its last `|`
  (`the_data_splits_into_the_directory_and_the_build`), and a word becomes
  a terminated wide string (`a_word_becomes_a_terminated_wide_string`).
- `cargo clippy --locked --target-dir <tree>/target --manifest-path
  packaging/msi/cputier/Cargo.toml --target x86_64-pc-windows-msvc
  --all-targets -- -D warnings`, and `cargo fmt --manifest-path
  packaging/msi/cputier/Cargo.toml -- --check`.
- The entry points cannot be called from a test; they were run by
  Windows Installer itself, measured 2026-11-28, in the verbose log of a
  silent install on the owner's machine: `PROPERTY CHANGE: Adding
  RGY_CPU property. Its value is 'znver4'`, and `CustomActionSchedule(…
  CustomActionData=C:\…\rgy\|znver4)` followed by no error; the five root
  binaries were afterwards byte-identical to the `znver4` folder's, and
  the uninstall — the folder gone before the action ran — ended clean.
