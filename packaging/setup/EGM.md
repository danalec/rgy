# packaging/setup

## Overview

The WiX 7 Burn setup bundle (`.exe`) for Windows, inspired by `moonlight-qt`'s
compact bootstrapper layout (`DarkTheme.xml` + `WixStandardBootstrapperApplication`).
There are two bundles, one per platform (`rgy-<version>-x86_64-setup.exe` and
`rgy-<version>-aarch64-setup.exe`), each embedding the corresponding per-machine
MSI built by `../msi/build-msi.ps1` (`../msi/EGM.md`).

The bundle adds the modern single-window UX (license + `Options` + `Install`,
one-screen `Progress`, `Launch` on `Success`, and `Repair`/`Uninstall` on
`Modify`) while leaving the standalone `.msi` intact for WinGet, enterprise
GPO/Intune installs, and `msiexec` automation.

## Subdirectories & Boundaries

- `assets/` — generated dark-mode PNG button sprites, divider, and summary card
  images (`btn-primary*.png`, `btn-secondary*.png`, `divider.png`, `card-bg.png`);
  contains no source files, so it owes no separate contract.
- The rest of this directory holds the Burn source (`Bundle.wxs`), the dark
  theme (`DarkTheme.xml`), the build script (`build-setup.ps1`), `README.md`,
  and this contract. It reads the icon and logo (`../../resources/`), and the
  built `.msi` from `.dist/`.

## Interface

- `[build-setup.ps1]` — `-Version`, `-Msi` (defaults to
  `.dist\rgy-$Version-$archName.msi`), `-Platform x64|arm64` (default `x64`),
  `-Out` (defaults to `.dist\rgy-$Version-$archName-setup.exe`),
  `-SkipToolInstall`, `-Force`; validates inputs, ensures `wix` 7.0.1 and
  `WixToolset.BootstrapperApplications.wixext`/`WixToolset.Util.wixext`, and writes the `.exe` bundle.
- `[Bundle.wxs]` — WiX 7 `<Bundle>` wrapping the platform MSI (`RgyMsi`,
  `Visible="no"`), forwarding `InstallFolder`, `StartDaemonCheckbox`,
  `StartLauncherCheckbox`, and `RgyUser` to `INSTALLFOLDER`, `STARTDAEMON`,
  `STARTLAUNCHER`, and `RGY_USER`.
- `[DarkTheme.xml]` — custom dark-mode `thmutil` theme (`500×336`, `#13161B`
  background, Segoe UI) with `Install`, `Options`, `Progress`, `Modify`,
  `Success` (`Launch`), `Failure`, and `Help` pages using `hyperlinkLicense`
  and owner-drawn button sprites in `assets/`.
- `[README.md]` — layout summary, build usage, and Burn CLI switches.

## Invariants

- `[Bundle.wxs:UpgradeCode]` — fixed per platform and distinct from the MSI
  UpgradeCodes: `A7C4E912-3B8F-4D62-9E15-6F2A8C4B0D73` for `x64` and
  `E3B9D471-8C2A-4F18-B640-9A1D7E5C2F84` for `arm64`.
- `[Bundle.wxs:Variables]` — `InstallFolder`, `StartDaemonCheckbox`,
  `StartLauncherCheckbox`, and `RgyUser` carry `bal:Overridable="yes"` so both
  the `Options` UI and silent CLI overrides (`/quiet StartDaemonCheckbox=0`)
  propagate into the embedded MSI's `MsiProperty` elements.
- `[Bundle.wxs:RegistrySearch]` — reads `HKLM\Software\danalec\rgy`
  (`Bitness="always64"`) for `StartDaemon`, `StartLauncher`, and `User` so
  upgrades reflect prior MSI choices in the `Options` screen.
- `[Bundle.wxs:LaunchTarget]` — runs `[InstallFolder]\rgy-launch.exe --detach rgxy.exe`
  on the `Success` screen's `Launch` button so launching the GUI never flashes
  a console window.
- `[Bundle.wxs:MsiPackage]` — `Compressed="yes"`, `Vital="yes"`, `Visible="no"`,
  so the bundle is a single self-contained `.exe` and Programs and Features
  shows one `rgy` entry rather than duplicate bundle + MSI entries.

## Side Effects

- `[build-setup.ps1]` — optionally installs WiX 7 `dotnet tool`, accepts
  `wix7` EULA, adds `WixToolset.BootstrapperApplications.wixext/7.0.1` and
  `WixToolset.Util.wixext/7.0.1`, and writes `.dist\rgy-<version>-<arch>-setup.exe`
  plus a `.wixpdb` beside it.
- Installing the resulting `.exe` delegates package installation, service
  registration (`rgy-searchd`), PATH, shortcuts, and `rgy-autostart` to the
  embedded per-machine MSI (`../msi/EGM.md`).

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
- Build and inspect locally on Windows:
  `pwsh -File packaging/setup/build-setup.ps1 -Version <version> -Platform x64 -Msi <msi>`
  (and `-Platform arm64`), then verify payload extraction with `wix burn extract`.
