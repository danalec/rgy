# packaging

## Overview

Directory grouping the packages this repository builds beside its release
archives: the Windows Installer packages, in `msi/` — one per platform,
x86_64 and arm64 — with the custom action that decides which build the x86_64
one installs in `msi/cputier/`, and the Burn setup bundles (`.exe`), in
`setup/`, which wrap each MSI in a compact `moonlight-qt`-inspired installer
UI. The directory has no source file of its own — a listing of `packaging/*`
returns this contract and the two subdirectories below, whose contracts say
what the packages do and why they are per-machine.

It owes this contract only since 2026-11-28. The checker counted a directory
as source-bearing by the extensions in `.egmrc`'s `source_extensions`, and
`.ps1` and `.wxs` were not among them; so `msi/`, whose only code was three
PowerShell scripts and one WiX source, owed nothing, and the contract it had
been given by hand was read by no check.

## Subdirectories & Boundaries
- [msi](./msi/EGM.md) — the per-machine Windows Installer packages that carry the search service, the scripts that build them and prove the build they installed, and `cputier/`, the DLL of their custom actions.
- [setup](./setup/EGM.md) — the compact WiX Burn `.exe` setup bundles inspired by `moonlight-qt`, wrapping each platform MSI with an interactive single-window UI.
- [linux](./linux/EGM.md) — freedesktop desktop entry (`rgxy.desktop`), 256×256 icon (`rgxy.png`), MIME XML/SVG (`rgy-tabfilter.xml`, `rgy-tabfilter.svg`), systemd user service and on-demand socket (`rgy-searchd.service`, `rgy-searchd.socket`), manpages (`man/*.1`), and shell completions (`completions/`).
- `aur/` — generated AUR packaging trees (`rgy-search-bin`, `rgy-search-avx2-bin`, `rgy-search-znver4-bin`, `rgy-search-git`) produced by `scripts/gen-aur.py` from `SHA256SUMS`.

## Interface
- Rolled up from [msi](./msi/EGM.md): [msi/build-msi.ps1] (`-Version`, `-Archive`, `-Platform x64|arm64`, `-Out`, `-SkipToolInstall`), [msi/check-the-build.ps1] (`-Dir`), [msi/msi-version.ps1], [msi/msi-product-code.ps1] (`-Version`, `-Arch`), [msi/Product.wxs] and [msi/cputier/EGM.md].
- Rolled up from [setup](./setup/EGM.md): [setup/build-setup.ps1] (`-Version`, `-Msi`, `-Platform x64|arm64`, `-Out`, `-SkipToolInstall`, `-Force`), [setup/Bundle.wxs], and [setup/DarkTheme.xml].

## Invariants
- Rolled up from [msi](./msi/EGM.md): [msi/Product.wxs:UpgradeCode] of the x86_64 line is `B6F1A2C4-7D3E-4A19-9C58-2E0B6D4F8A31`, fixed forever, and the arm64 line has its own; [msi/Product.wxs:Scope] is `perMachine`; the package elevates in Windows Installer's own tables and in no custom action of rgy's; the x86_64 package carries all three builds, installs the one the machine runs, and asks the machine by the product's own rule; a silent install of either installs the whole of it.
- Rolled up from [setup](./setup/EGM.md): [setup/Bundle.wxs:UpgradeCode] is fixed per platform (`A7C4E912-3B8F-4D62-9E15-6F2A8C4B0D73` for `x64`, `E3B9D471-8C2A-4F18-B640-9A1D7E5C2F84` for `arm64`) and distinct from the MSI UpgradeCodes; the embedded MSI is compressed and hidden (`Visible="no"`) so ARP lists one entry; Burn variables forward `InstallFolder`, `StartDaemonCheckbox`, `StartLauncherCheckbox`, and `RgyUser` to the MSI.

## Side Effects
- Rolled up from [msi](./msi/EGM.md): [msi/build-msi.ps1] installs the WiX 7 `dotnet tool`, accepts the OSMF EULA, adds two extensions to the tree's `.wix/`, builds the custom action's DLL into `target/` and writes the `.msi`; [msi/Product.wxs] is what the package writes, copies, registers and starts once it is installed.
- Rolled up from [setup](./setup/EGM.md): [setup/build-setup.ps1] ensures `WixToolset.BootstrapperApplications.wixext` and `WixToolset.Util.wixext` and builds `.dist\rgy-<version>-<arch>-setup.exe` wrapping the platform `.msi`.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
- The custom action's crate is outside the workspace and its tests are not in that suite: `cargo test --locked --target-dir <tree>/target --manifest-path packaging/msi/cputier/Cargo.toml --target x86_64-pc-windows-msvc`.
