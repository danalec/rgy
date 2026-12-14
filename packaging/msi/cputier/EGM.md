# packaging/msi/cputier

## Overview

The custom action of the x86_64 Windows Installer package: a DLL Windows
Installer loads into its own process, with two exported entry points.
`CpuTier` sets the property `RGY_CPU` to the build this machine runs —
`portable`, `avx2` or `znver4` — by the product's own probe and rule
(`rgy_discovery::cpu`, the one `searchctl --cpu` prints), and `PutTheBuild`
copies that build's five binaries over the portable ones at the root of
the install. Between them the x86_64 package carries all three builds and
installs one, and nobody is asked which CPU they have.

The crate is **its own workspace root**, on purpose. The workspace is the
product and the crates the registry publishes, counted and published in a
dependency order; this is a DLL that exists only inside the x86_64 MSI,
is never installed as a file, and is published as nothing. Its `Cargo.lock`
is tracked, because `build-msi.ps1` builds it `--locked`: a lockfile that
drifts between the machine that built the release and the one that
rebuilt it is a custom action that is not the same bytes.

It is `std`, like the binaries, and unlike the library tree: the rule
comes from `rgy-discovery` with its `std` feature off, but something in
its graph allocates, an allocator has to come from somewhere, and the
copy reads files. The product's rule is that the **library tree** is
`no_std`; this is an executable's half.

## Subdirectories & Boundaries

- [src](./src/EGM.md) — the DLL: the two entry points, the property
  reader, the copy, and three unit tests.

## Interface

- Rolled up from [src](./src/EGM.md): [src/lib.rs:CpuTier] sets `RGY_CPU`
  to the build the machine runs; [src/lib.rs:PutTheBuild] copies that
  build over the root's binaries.
- `build-msi.ps1` builds it with `cargo build --release --locked
  --manifest-path packaging/msi/cputier/Cargo.toml --target
  x86_64-pc-windows-msvc --target-dir <tree>/target`, and embeds
  `cputier.dll` in the package's `Binary` table. It is not in the arm64
  package, which has one build and nothing to choose.
- Its tests are its own: the workspace suite does not know this crate.
  `cargo test --locked --target-dir <tree>/target --manifest-path
  packaging/msi/cputier/Cargo.toml --target x86_64-pc-windows-msvc`.

## Invariants

- Rolled up from [src](./src/EGM.md): there is one rule for which build a
  machine runs and this DLL does not hold a second copy of it — it calls
  `rgy_discovery::cpu::tier()`; and the copy leaves alone a root file that
  is already the tuned build's, and does nothing, successfully, when the
  build's folder is not there.

## Side Effects

- Rolled up from [src](./src/EGM.md): inside the installer's process it
  sets one property, and in the elevated half of a per-machine install it
  overwrites five files under the package's own install directory. It
  starts no process, writes no other file, and asks for nothing.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
- That suite is the workspace's and does not know this crate, whose
  workspace it is not. Its own tests are run by hand and by the `msi` job:
  `cargo test --locked --target-dir <tree>/target --manifest-path
  packaging/msi/cputier/Cargo.toml --target x86_64-pc-windows-msvc` —
  three tests: the copy, the data's split, and the wide word — see
  [src](./src/EGM.md).
- `cargo clippy --locked --target-dir <tree>/target --manifest-path
  packaging/msi/cputier/Cargo.toml --target x86_64-pc-windows-msvc
  --all-targets -- -D warnings`, and `cargo fmt --manifest-path
  packaging/msi/cputier/Cargo.toml -- --check`.
- The two entry points were run by Windows Installer itself, measured
  2026-11-28, in the verbose log of an install: `Adding RGY_CPU property.
  Its value is 'znver4'`, and the copy scheduled with
  `CustomActionData=C:\…\rgy\|znver4` and ended `Return value 1`.
