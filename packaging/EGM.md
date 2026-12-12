# packaging

## Overview

Directory grouping the packages this repository builds beside its release
archives: the Windows Installer packages, in `msi/` — one per platform,
x86_64 and arm64 — and, inside them, the custom action that decides which
build the x86_64 one installs, in `msi/cputier/`. The directory has no
source file of its own — a listing of `packaging/*` returns this contract
and the one subdirectory below, whose contracts say what the packages do
and why they are per-machine.

It owes this contract only since 2026-11-28. The checker counted a directory
as source-bearing by the extensions in `.egmrc`'s `source_extensions`, and
`.ps1` and `.wxs` were not among them; so `msi/`, whose only code was three
PowerShell scripts and one WiX source, owed nothing, and the contract it had
been given by hand was read by no check.

## Subdirectories & Boundaries
- [msi](./msi/EGM.md) — the per-machine Windows Installer packages that carry the search service, the scripts that build them and prove the build they installed, and `cputier/`, the DLL of their custom actions.

## Interface
- Rolled up from [msi](./msi/EGM.md): [msi/build-msi.ps1] (`-Version`, `-Archive`, `-Platform x64|arm64`, `-Out`, `-SkipToolInstall`), [msi/check-the-build.ps1] (`-Dir`), [msi/msi-version.ps1], [msi/msi-product-code.ps1] (`-Version`, `-Arch`), [msi/Product.wxs] and [msi/cputier/EGM.md].

## Invariants
- Rolled up from [msi](./msi/EGM.md): [msi/Product.wxs:UpgradeCode] of the x86_64 line is `B6F1A2C4-7D3E-4A19-9C58-2E0B6D4F8A31`, fixed forever, and the arm64 line has its own; [msi/Product.wxs:Scope] is `perMachine`; the package elevates in Windows Installer's own tables and in no custom action of rgy's; the x86_64 package carries all three builds, installs the one the machine runs, and asks the machine by the product's own rule; a silent install of either installs the whole of it.

## Side Effects
- Rolled up from [msi](./msi/EGM.md): [msi/build-msi.ps1] installs the WiX 7 `dotnet tool`, accepts the OSMF EULA, adds two extensions to the tree's `.wix/`, builds the custom action's DLL into `target/` and writes the `.msi`; [msi/Product.wxs] is what the package writes, copies, registers and starts once it is installed.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
- The custom action's crate is outside the workspace and its tests are not in that suite: `cargo test --locked --target-dir <tree>/target --manifest-path packaging/msi/cputier/Cargo.toml --target x86_64-pc-windows-msvc`.
