# packaging/msi

## Overview

The per-machine Windows Installer packages for rgy, the ones that carry the
search **service**. There are two, one per platform, built by the `msi` job
in `.github/workflows/ci.yml` from Windows archives that the job builds
itself with `scripts/build-release.ps1`: `rgy-<version>-x86_64.msi` and
`rgy-<version>-aarch64.msi`. They are two packages of two platforms, with
two UpgradeCodes, so neither upgrades the other. The job is deliberately
independent of the release matrix: a failure downloading a FreeBSD VM
helper must not stop a Windows installer from being built. The `.msi`
packages remain the canonical packages for WinGet, `msiexec` automation,
and silent/enterprise installs; for interactive users, [../setup/EGM.md](../setup/EGM.md)
wraps each platform `.msi` inside a compact WiX Burn `.exe` setup bundle
inspired by `moonlight-qt`.

The x86_64 package **carries all three builds and installs one**: the
portable build is installed at the root, a tuned build is installed under
its own folder when the machine runs it, and a custom action copies that
build's binaries over the root's. Which one the machine runs is decided
inside the installer by the product's own rule — `cputier/`, the DLL of
the two custom actions — and nobody is asked which CPU they have. The
arm64 package has one build and nothing to choose.

What the x86_64 package replaces is the **per-user** MSI of 0.1.10.3 and
0.1.10.4. That one registered and started a login daemon from a PowerShell
custom action that broke three of the rules `docs/post-install-choice.md`
states for Scoop (a second `reg add`, a hand-built pipe name, a
`Start-Process searchd`). This one does not start a daemon at all: it
installs `searchd` as a Windows service through Windows Installer's own
`ServiceInstall` and `ServiceControl` tables, and the service is the daemon.

It is the one place rgy elevates. A Windows service is the machine's and a
per-user package cannot install one, so the package asks for the
administrator's consent once, at install — the owner's decision of
2026-11-27. `install.ps1`, `rgy-autostart` and Scoop keep the rule that
nothing is elevated.

## Subdirectories & Boundaries

- [cputier](./cputier/EGM.md) — the custom action's DLL: its own crate and
  its own workspace root, outside the workspace, because it is never
  installed as a file and published as nothing.
- The rest is this directory: four scripts and sources plus this contract.
  The parent is the repository root; the version helpers live beside the
  build script in this directory, not in `scripts/`: a `.ps1` in
  `scripts/` with no `.sh` twin makes the twins gate fail, and these are
  MSI-only tools, not general repository scripts.

## Interface

- `[build-msi.ps1]` — `-Version`, `-Archive`, `-Platform x64|arm64`
  (default `x64`), `-Out`, `-SkipToolInstall`; extracts the archive,
  checks that the twelve members are there and that any tuned build in it
  is whole, builds `cputier.dll` when the archive carries the builds,
  computes the ProductVersion and ProductCode, runs `wix build -arch
  x64|arm64` with the UI and Util extensions, `-d Tiers=1|0` and
  `-d LicenseRtf=<this directory's license.rtf>`, then `wix msi validate`.
  Writes `.dist\rgy-$Version-x86_64.msi` or
  `.dist\rgy-$Version-aarch64.msi`.
- `[check-the-build.ps1]` — `-Dir <installed rgy folder>`: asks the
  installed `searchctl.exe` which build the machine runs and holds the
  files to the answer. Exit 0 when they agree.
- `[msi-version.ps1]` — `0.1.10.3` -> `0.1.103`.
- `[msi-product-code.ps1]` — `-Version`, `-Arch x86_64|aarch64`: a stable
  UUIDv5 ProductCode per release and platform, over the name
  `rgy-machine/<version>` (or `rgy-machine-aarch64/<version>`) in the
  platform line's UpgradeCode namespace. The x86_64 one is derived exactly
  as it always was.
- `[Product.wxs]` — the package, for both platforms: `-d Tiers=1` is the
  x86_64 package with the builds, `-d Tiers=0` a package of one build,
  and `-d LicenseRtf` is the path of the file the license dialog shows.
- `[license.rtf]` — the text of the license dialog: the Apache-2.0 text of
  the root's `LICENSE-APACHE`, verbatim, behind four lines that name the
  license, the copyright and the files the package installs it as.
- `[README.md]` — the why, the build and the verify commands.

## Invariants

- `[Product.wxs:Scope]` — `perMachine` (`ALLUSERS=1`), 64-bit, into
  `[ProgramFiles64Folder]rgy`. No elevated custom action of rgy's own
  starts anything: the service is installed by Windows Installer itself,
  and the one deferred action of rgy's, `RgyPutTheBuild`, copies files.
- `[Product.wxs:UpgradeCode]` — the x86_64 line's is
  `B6F1A2C4-7D3E-4A19-9C58-2E0B6D4F8A31`, fixed forever; the arm64
  line's is `1D5CC88E-33BE-40A3-B5C1-92144B7EE0A6`, and must never be
  the x86_64 one's. `MajorUpgrade` uses it to remove the previous package
  of the line — the per-user ones of 0.1.10.3 and 0.1.10.4 included, for
  the account that installed them; one that belongs to another account is
  not visible to the elevated install and coexists.
- `[Product.wxs:Version]` — the ProductVersion is **three** fields. Windows
  Installer ignores the fourth, so `0.1.10.0` and `0.1.10.1` would be the
  same version and upgrades would silently do nothing. The fix count is
  folded into the third field by `msi-version.ps1`.
- `[Product.wxs:ARPDISPLAYVERSION]` is the release's four numbers, equal to
  the `PackageVersion` of the winget manifest: it is what Programs and
  Features shows and what winget compares.
- `[Product.wxs:ProductCode]` — derived, not `*`, and per platform. A
  wildcard generates a new GUID per build; two builds of one version then
  share component GUIDs and Windows Installer refuses to remove either
  ("another client exists"). The name it is derived from says which line
  of package it is: this one must not share a ProductCode with the
  per-user package of the same version, which is a reinstall of a product
  Windows Installer cannot see, and the arm64 one must not share the
  x86_64 one's.
- `[Product.wxs:STARTDAEMON]` — absent until one of the two Type 51
  custom actions says it: `1` unless the command line, the Advanced
  checkbox or the last install says `0`. The checkbox on `RgyDaemonDlg`
  takes the property away; `RgyNoService` then sets `REMOVE=SearchService`
  before anything is costed, and the mutually exclusive component
  conditions (`SearchService` under `STARTDAEMON = "1"`,
  `SearchdStandalone` under `STARTDAEMON <> "1"`) keep `searchd.exe` at
  the root in both modes while giving `SearchService` the File KeyPath
  (`searchd.exe`) that Windows Installer's `InstallServices` requires.
  `StartDaemon` is stored as `REG_SZ` (`Type="string"`) so `RegistrySearch`
  `Type="raw"` reads back `"1"`/`"0"` without a `#` DWORD prefix on
  upgrades. The two per-user custom actions are conditioned on the same
  property.
- `[Product.wxs:RGY_LAST_USER]`, `RGY_LAST_STARTDAEMON` and `RGY_LAST_STARTLAUNCHER` — the three
  choices are the package's to remember. None of `STARTDAEMON`, `STARTLAUNCHER`
  or `RGY_USER` has a value in the Property table: each is filled before
  `CostFinalize` from the command line or the dialog, else from the last
  install's — `AppSearch` on `HKLM\Software\danalec\rgy`, values
  `StartDaemon`, `StartLauncher` and `User`, 64-bit view — else from the
  defaults (`STARTDAEMON=1`, `STARTLAUNCHER` matching `STARTDAEMON` unless
  explicitly set, and the installing account). On `RgyDaemonDlg`, checkboxes
  bind to `STARTDAEMON_UI` and `STARTLAUNCHER_UI` so the `Next` button
  explicitly publishes `"1"` or `"0"` back to `STARTDAEMON`/`STARTLAUNCHER`.
  The `Choices` component writes them as `REG_SZ` and is installed whenever
  the package is.
- `[Product.wxs:STARTLAUNCHER]` — absent until initialized from
  `RGY_LAST_STARTLAUNCHER` or default (`1` when `STARTDAEMON="1"`, `0`
  otherwise). Controls whether `[Product.wxs:RgyRegisterLauncher]` runs at
  install (`NOT Installed AND STARTLAUNCHER = "1"`), independent of whether
  the service feature is installed. On upgrade from `StartLauncher="1"` to
  `STARTLAUNCHER="0"`, `[Product.wxs:RgyUnregisterLauncherOnOptOut]` cleans up
  any previously registered logon entry.
- `[Product.wxs:RgyAskForEveryFeature]` — a fresh install that was told
  nothing is told everything: a Type 51 action sets `ADDLOCAL=ALL` before
  anything is costed, in both sequences, under `NOT ADDLOCAL AND NOT
  Installed AND NOT REMOVE`. Measured 2026-11-28: without it `msiexec /i
  rgy.msi /qn` ended with exit 0 and not one file, every feature *"Request:
  Null; Action: Null"* — the installer leaves the choice to a property
  nobody sets, because the Install button, which publishes `ADDLOCAL=ALL`,
  never runs silently — and the per-machine package of this tree, before
  this action, did the same; it was never published. Nothing grows out of
  it that should not: a build the machine
  does not run stays out by its level, `REMOVE` beats `ADDLOCAL` so an
  unticked service stays out, and a repair (`Installed`) keeps the states
  the product was installed with.
- `[Product.wxs:RgyCpuTier]` — the immediate custom action of the x86_64
  package, before anything is costed (994 in both sequences): it sets
  `RGY_CPU` to `portable`, `avx2` or `znver4`, by the product's own probe
  — there is no second copy of the rule in the package. The arm64 package
  (`-d Tiers=0`) has neither it nor the DLL.
- `[Product.wxs:BuildAvx2]` and `[Product.wxs:BuildZnver4]` — the two
  tuned builds, each its own component in its own folder (`avx2\`,
  `znver4\`), each a feature at **level 1 in the table, lowered to 0** by
  its condition when the machine does not run its build. So exactly the
  machine's build is installed beside the root's, and never the other,
  even under `ADDLOCAL=ALL`. The direction is deliberate: an
  administrative install (`msiexec /a`) reads no property and no
  condition — measured 2026-11-28, with `ADDLOCAL=ALL`, with the features
  named one by one, and with the condition true, all three left a level-0
  feature out — so an image, which is made on one machine and installed
  from many with other CPUs, gets every build by the table's level.
- `[Product.wxs:Binaries]` — the portable build's binaries are installed
  at the root **always** (`Binaries` carries `searchctl`, `rgy-autostart`,
  `rgy` and `rgxy`, while `searchd.exe` is carried by `SearchService` or
  `SearchdStandalone` under mutually exclusive `STARTDAEMON` conditions so
  `ServiceInstall` has a File KeyPath). Three unconditioned components
  writing the same five paths is a package the validator refuses (ICE30:
  *"breaks component reference counting"*), so the tuned build reaches the
  root by a copy and not by a component.
- `[Product.wxs:RgyPutTheBuild]` — the deferred action of the x86_64
  package, after `InstallFiles` and before the service starts: it copies
  the machine's build's five binaries over the root's, so the PATH, the
  shortcut and the service name the build the machine runs. A deferred
  action sees no property but its data, so `RgyBuildFolder` (a Type 51
  action) hands it `[INSTALLFOLDER]|[RGY_CPU]` just before. With no
  folder to copy from — an uninstall, whose files are gone before it runs
  — it does nothing and succeeds.
- `[Product.wxs:ServiceInstall]` — `rgy-searchd`, own process, automatic
  start, LocalSystem, `--service --user "[RGY_USER]"`. The daemon resolves
  the account's profile and pipe itself; nothing here builds a path or a
  pipe name. `ServiceControl` starts it on install and **waits**, stops it
  on install and on uninstall, and removes it on uninstall — the event
  mask is 163, and it has no "start on uninstall" bit. The wait is the
  platform's and is capped at thirty seconds (`ServiceControl`'s `Wait`
  column: "a maximum of 30 seconds for the service to complete before
  proceeding"), so it is a wait for the **start** and not for the first
  index: `searchd` says it is running once it has read the account and
  before the index, which is minutes on a large profile. What the cap
  still catches is a start that cannot work — the install fails and rolls
  back — and an installer that returns has a service that is up, not yet
  one that answers.
- `[Product.wxs:ServiceConfig]` — a daemon that dies is restarted after
  60 s, and the failure count is reset after a day. Written by the Util
  extension's own custom action: Windows Installer has no table for failure
  actions.
- `[Product.wxs:RGY_USER]` — the account the service serves, secure so it
  crosses from the dialog to the elevated install. `RgyDefaultUser` (a Type
  51 custom action, in both sequences) sets it to the installing account
  when nobody named another.
- `[Product.wxs:Shortcut]` — the Start Menu shortcut is **advertised** on
  the `LaunchHelper` component (`rgy-launch.exe` keypath) with
  `Arguments="--detach rgxy.exe"` and `Icon="RgyLauncher.exe"` (ICE50
  requires matching `.exe` extension), so clicking the Start Menu shortcut
  never opens a console or Windows Terminal window. A plain shortcut is
  one account's; the validators say so (ICE38, ICE43, ICE57) and the
  advertised one is placed for every account.
- `[Product.wxs:WixUILicenseRtf]` — the text of the license dialog is
  `license.rtf` beside the package's source, and it is named here because
  the UI extension's own default is a Lorem ipsum placeholder: measured
  2026-12-04 in `0.1.10.7`, in the package built from the merged tree and
  in the published one alike, the `LicenseText` control of
  `LicenseAgreementDlg` carried it. The path arrives as a define and not as
  a literal because WiX resolves the value against the build's working
  directory rather than against the source file: measured, a relative
  `license.rtf` fails the build with WIX0103. The dialog states Apache-2.0
  alone, which is the license of every binary the package installs
  (`COPYING`), and the full texts travel with the product as
  `LICENSE-APACHE`, `LICENSE-MIT` and `NOTICE`.
- The component GUIDs are this package's own: none is shared with the
  per-user package, whose components live under other keypaths.
- `[Product.wxs:RgyRegisterLauncher]` — the launcher's login entry is the
  installing account's, written by `rgy-autostart install --launcher-only`
  from a deferred, impersonated custom action (no elevation, as the tool
  wants) whenever `STARTLAUNCHER = "1"`. Before it,
  `RgyTakeOutTheOldDaemon` takes out a login daemon an older install may
  have registered when `STARTDAEMON = "1"`. `[Product.wxs:RgyUnregisterLauncherOnOptOut]`
  runs `rgy-autostart uninstall --launcher` when `STARTLAUNCHER <> "1"` and
  `RGY_LAST_STARTLAUNCHER = "1"`. None of them fails the install.
  `RgyUnregisterLauncher` takes the launcher's entry out on an uninstall,
  and not on an upgrade — the new package keeps or updates the choice a
  moment later.

## Side Effects

- `[Product.wxs]` — writes the five product binaries, `rgy-launch.exe`, and
  seven documents to `[ProgramFiles64Folder]rgy` (on x86_64, the machine's
  tuned build under `avx2\` or `znver4\` too, and then over the root's five),
  appends that directory to the **machine** PATH, writes its keypaths, the
  three remembered choices (`User`, `StartDaemon`, `StartLauncher`) and the ARP entry under
  `HKLM\Software\danalec\rgy`, and puts a Start Menu shortcut in every
  account's menu.
- `[Product.wxs]` — registers, starts, stops and deletes the service
  `rgy-searchd`, and its recovery actions. The service's own side effects
  are the daemon's: the index and the log under `%ProgramData%\rgy`, which
  the uninstall leaves.
- `[Product.wxs]` — runs `rgy-autostart.exe uninstall`, `install
  --launcher-only` and `uninstall --launcher` as the installing account.
- `[build-msi.ps1]` — installs the WiX 7 `dotnet tool`, accepts the OSMF
  EULA (`wix eula accept wix7`, explicitly authorised by the owner), adds
  `WixToolset.UI.wixext` and `WixToolset.Util.wixext` to the `.wix/` of
  the directory it runs from (gitignored), builds `cputier.dll` into the
  tree's `target/` when the archive carries the builds, extracts the
  archive under `.dist\stage-msi-<version>-<arch>`, and writes the `.msi`
  and a `.wixpdb` beside it.
- `[check-the-build.ps1]` — starts the installed `searchctl.exe` once
  (`--cpu`) and reads files; writes nothing.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
- `pwsh -File packaging/msi/build-msi.ps1 -Version <version> -Archive
  <windows-archive.zip>` builds and validates the x86_64 package;
  `-Platform arm64` the arm64 one. `wix msi validate` reports no ICE
  error on either.
- Measured 2026-11-28, without elevation: the tables read through the
  Windows Installer COM API say the invariants above — the `CustomAction`
  rows (`RgyCpuTier` type 1, `RgyPutTheBuild` type 3073, the Type 51
  actions), the `Feature` levels (the tuned builds at 1) with their two
  `Condition` rows, `ServiceInstall`, `ServiceControl`'s 163, the
  platform of each package in its summary (`x64;1033`, `Arm64;1033`) and
  the two UpgradeCodes; `msiexec /a` extracts each package's files, each
  byte-identical to its archive's folder by folder — 15 executables on
  x86_64 (the root's five and the two tuned folders'), 5 on arm64.
- Measured 2026-11-28, the sequence, on a per-user copy of the package
  (built from `Product.wxs` with `Scope="perUser"` and `Root="HKCU"`,
  installed silently with `INSTALLFOLDER` redirected): 20 checks. A
  silent install asked for nothing and installed `Main` and
  `BuildZnver4` on the owner's Zen 4 machine, with the service and
  `BuildAvx2` out; `RGY_CPU` was `znver4`; each of the five root binaries
  was the `znver4` folder's byte and `check-the-build.ps1` agreed; the
  uninstall, a reinstall over the first install and its uninstall left
  nothing behind. The copy cannot prove the per-machine half: the
  machine's PATH and `HKLM` are refused without elevation, and the service
  with them.
- The crate's own: see [cputier](./cputier/EGM.md).
- Measured 2026-11-27, and the reason the service is "running" before its
  first index: that index of the owner's profile, with the packaged
  `searchd --index-once`, took 226 s cold and 68 s warm for 24.1 million
  entries, with a peak of 6.35 GB of private memory — against Windows
  Installer's thirty-second wait. A service that reported running only
  when its pipe answered failed that install.
- CI: the `msi` job, a matrix of `windows-2022` and `windows-11-arm`,
  builds its own archives, installs the package with `STARTDAEMON=0` and
  removes it, installs it with the service, waits for the service's pipe
  (the runner's profile is small; the index is seconds there), asks the
  service through `searchctl --daemon`, and removes it until the service
  is gone — on runners that are administrators; on x86_64 both installs
  also run `check-the-build.ps1`. It has not run on the branch that wrote
  this.
- A real install on a real machine — the service registered, started and
  answering before a person, the upgrade, the uninstall during a first
  index — is the one the release checklist asks the owner for. It has not
  happened yet.
