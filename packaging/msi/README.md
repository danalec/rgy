# The rgy Windows MSI

A per-machine Windows Installer package for rgy that carries the search
**service**. It is the product's proper installer: Windows Installer
accounts for it — in Programs and Features, in `winget`, in repair and in
upgrade — and it is the one way `searchd` runs before anybody signs in.

## What it does

1. Installs the five binaries (`searchctl`, `searchd`, `rgy-autostart`,
   `rgxy`, `rgy`) and the seven documents into `C:\Program Files\rgy` — on
   x86_64, the build this machine runs (next section). The Advanced screen
   and `INSTALLFOLDER=<dir>` choose another folder.
2. Appends that directory to the machine's PATH.
3. Puts an advertised shortcut to the launcher in every account's Start
   Menu.
4. Unless the Advanced box is unticked (`STARTDAEMON=0`), installs `searchd`
   as the service `rgy-searchd`: own process, automatic start, LocalSystem,
   `--service --user "<RGY_USER>"`, and waits for it to start. A daemon that
   dies is started again a minute later. Its **first index is built after
   the install returns** (next section), and `rgxy` answers once it is
   built.
5. When `STARTLAUNCHER=1` (the default whenever the service is installed,
   or opted in via the setup checkbox / CLI), registers the launcher's
   Windows startup entry for the installing account through
   `rgy-autostart install --launcher-only`. When the service is installed,
   also takes out a login daemon an older install may have left.
6. On uninstall: stops and removes the service, takes the launcher's entry
   out, and removes the files, the PATH entry, the shortcut and its own
   entry. The index and the log under `%ProgramData%\rgy` stay — they are
   the service's files, and a reinstall uses them.

## Why per-machine, and why that asks

A Windows service is the machine's; a per-user package cannot install one.
So this one asks for the administrator's consent once, at install — the one
place rgy asks. The rule *nothing is elevated, nothing asks* holds
everywhere else (`install.ps1`, `rgy-autostart`, Scoop), and the launcher
stays a per-user login entry: a window that ran from a service would land
in session 0, where nobody sees it. What the service's privileges buy is
what a login daemon is refused — the change journal and the MFT — so a
start catches up from the journal instead of listing the tree again.
(Per-machine with a LocalSystem service: the owner's decision, 2026-11-27.)

This package replaces the **per-user** MSI of 0.1.10.3 and 0.1.10.4, which
registered and started a login daemon from a custom action. An install of
this one removes a per-user MSI of the same Windows account (same
`UpgradeCode`); one that belongs to another account is not visible to it and
coexists — that account removes it from Programs and Features.

## Which build it installs

There are two packages, one per platform, and neither is a second
installer: `build-msi.ps1 -Platform x64` (the default) builds
`rgy-<version>-x86_64.msi` from the x86_64 archive, and `-Platform arm64`
builds `rgy-<version>-aarch64.msi` from the aarch64 one. They have two
UpgradeCodes and two ProductCodes, so neither "upgrades" the other.

**The x86_64 package carries all three builds and installs one.** The
archive it is built from holds the portable build at its root and the AVX2
and Zen 4 builds under `avx2/` and `znver4/`, and nobody can be asked which
one their CPU is. So the package asks the machine, the way the one-line
installers do — by the product's own rule, the one `searchctl --cpu`
prints:

1. Before anything is costed, a custom action in a small DLL asks the CPU
   (`cputier/src/lib.rs`: `rgy_discovery::cpu`, the product's probe, linked
   into the installer's own process) and sets the property `RGY_CPU` to
   `portable`, `avx2` or `znver4`. The dialog shows the word: *Build for
   this computer*.
2. Each tuned build is its own feature, at level 1 in the table and
   **lowered to 0** by its condition when the machine does not run it
   (`RGY_CPU<>"avx2"`, `RGY_CPU<>"znver4"`), and each installs under its
   own folder. So the machine's build is installed under `rgy\avx2\` or
   `rgy\znver4\`, and the other is not installed at all — even by
   `ADDLOCAL=ALL`.
3. After the files are in and before the service starts, a second action in
   the same DLL copies that build's five binaries over the portable ones
   at the root: the root is where the PATH, the shortcut and the service
   name them.

The portable build is installed at the root **always**, and the tuned one
is copied over it, because that is the only shape Windows Installer can
account for. Three components writing the same five paths is refused by the
validator (ICE30, *"breaks component reference counting"*). With two
folders there is one component per path; the copy leaves a root file that
is already the tuned one alone (a repair finds nothing to change, and a
running binary is not written over), and when the build's folder is not
there — an uninstall, whose files are gone before the action runs — it has
nothing to do.

**The arm64 package has one build**, the one its archive carries, and
nothing in it to choose: `wix build -d Tiers=0` leaves the DLL and the build
features out of it.

**A silent install asks for every feature itself.** Measured 2026-11-28:
`msiexec /i rgy.msi /qn` ended with exit 0 and not one file, every feature
*"Request: Null; Action: Null"*. The installer leaves the choice to a
property nobody sets — the Install button publishes `ADDLOCAL=ALL`, and
silently there is no button. The per-machine package of this tree did the
same before the action below; it was never published, and it is not
published now without a silent install of it that installs. (The MSI
published with 0.1.10.4 is the earlier **per-user** package, whose source
has the same shape — one feature at level 1 under the same UI, and no
`ADDLOCAL` anywhere; it was not measured, because measuring it means
installing it, and its custom action registers a login daemon.)
The package now publishes `ADDLOCAL=ALL` itself on a fresh install that was
told nothing (`RgyAskForEveryFeature`, before anything is costed). Nothing
grows out of it that should not: a build the machine does not run stays out
by its level, the service's opt-out still wins because `REMOVE` beats
`ADDLOCAL`, and a repair keeps the states the product was installed with.

**An administrative image carries every build.** `msiexec /a` makes an
image, and an image is made on one machine and installed from many with
other CPUs. It reads no property and no condition — measured 2026-11-28:
`ADDLOCAL=ALL`, the features named one by one, and a true condition all
left a level-0 feature out — so it selects by the table's level alone,
which is why the two tuned features *sit* at level 1 and are lowered by
their condition instead of sitting at 0 and being raised. The image holds
all three builds, and a package installed from it chooses again, for the
machine it runs on.

## What the installer waits for

The install waits for the service to **start**, and that wait is Windows
Installer's own and capped: *"a maximum of 30 seconds for the service to
complete before proceeding"* (the `ServiceControl` table's `Wait` column in
the platform's documentation). It cannot be made longer from a package.

It does not wait for the service's **first index**, and it must not. The
first index of a profile is as long as the profile is — measured
2026-11-27 on the owner's own machine, with the packaged `searchd
--index-once`: **226 s** cold and **68 s** warm for 24.1 million entries in
940 000 folders, a peak of **6.35 GB** of private memory, and a 1.5 GB
index file. A service that said "running" only once its index was built
failed that install seven times over.

So the service says it is running once it has read everything a start can
be refused for — the flags, the account, the pipe — and before the index.
What the thirty seconds still catch is a start that **cannot work**: an
account that is nobody's is refused in its first second, while the
installer is still waiting, and the install fails and rolls back. From
there to the end of the first index the service shows *Running*, its log
(`%ProgramData%\rgy\searchd.log`) says `scanning…` with a running count,
and a client that asks is told there is no daemon — which is true until
the pipe exists. A login daemon started before the install keeps answering
in the meantime; the service takes its name when its own index is ready.

A stop is accepted in every state, so an uninstall or an upgrade inside
the first index stops the service instead of failing, and the index is
saved whole or not at all. Later starts are meant to be short — the index
is on disk, and a service's rights let the daemon read the change journal
and catch up instead of listing the tree again — but that has not been
measured: the service has not yet been installed on a real machine.

## The account the service serves

`RGY_USER` names the account whose files the service indexes: the
installing one by default, another from the Advanced screen or from the
command line (`msiexec /i rgy.msi RGY_USER=alice`). The daemon resolves the
account's profile and its pipe itself, and the pipe admits that account and
nobody below SYSTEM and the administrators. `rgxy`, `rgy` and `searchctl`
find the service with no option: they already ask for the registered pipe.

With the service installed there is no daemon to register for login. A
login daemon registered all the same (`rgy-autostart install`, an older
installer) finds the service on the pipe and leaves with exit 3 at every
logon.

**The three choices are remembered.** Whether there is a service at all
(`STARTDAEMON`), whether `rgy launcher (rgxy)` starts automatically at
Windows logon (`STARTLAUNCHER`), and whose files the service indexes
(`RGY_USER`), are written under `HKLM\Software\danalec\rgy` with the
package, and read back before anything is costed on the next install. An
upgrade names none: not `winget upgrade`, not `msiexec /i` of a newer
MSI, not the dialog's own. Without the remembered values, an upgrade put
the service or launcher startup back on a machine that had declined it,
and served the account that ran the upgrade instead of the one the last
version did. What the command line or the Advanced screen says still
wins over what was remembered.

One limit of the default, said plainly: `RGY_USER` falls back to
`LogonUser`, the account **the installer runs as** (falling back to
`USERNAME` only if `LogonUser` is absent). A standard account
that installs with another account's administrator credentials runs the
installer as that administrator — so type your own account in the
Advanced field, and from then on it is the one remembered.

## The opt-out, and a silent install

```powershell
msiexec /i rgy-0.1.10.5-x86_64.msi /qn /norestart                                  # service + launcher at Windows startup (default)
msiexec /i rgy-0.1.10.5-x86_64.msi STARTLAUNCHER=0 /qn /norestart                  # service only; no launcher startup entry
msiexec /i rgy-0.1.10.5-x86_64.msi STARTDAEMON=0 /qn /norestart                    # files, PATH and shortcut only (no service or startup)
msiexec /i rgy-0.1.10.5-x86_64.msi STARTDAEMON=0 STARTLAUNCHER=1 /qn /norestart    # files only, but load rgy launcher at Windows startup
msiexec /i rgy-0.1.10.5-x86_64.msi RGY_USER=alice INSTALLFOLDER="D:\Tools\rgy" /passive
```

With `STARTDAEMON=0` the service's feature is removed before anything is
costed: the service is neither registered, started nor removed by the
package, and `STARTLAUNCHER` defaults to `0` unless `STARTLAUNCHER=1` was
passed explicitly (or chosen in the dialog checkbox). With
`STARTLAUNCHER=0`, no Windows startup entry is registered for `rgxy` (and
an upgrade from a previous `StartLauncher=1` removes the old launcher
entry via `rgy-autostart uninstall --launcher`). All three choices are
remembered across upgrades; to change either later, install again with the
corresponding checkbox ticked/unticked or pass `STARTDAEMON=1`/`STARTLAUNCHER=1`.

A silent install needs no `ADDLOCAL`: the package publishes `ADDLOCAL=ALL`
itself on a fresh install that was told nothing (*Which build it
installs*, above), and the service's opt-out still wins. The arm64
package, `rgy-<version>-aarch64.msi`, takes the same options and has one
build.

## winget

The manifest in `.winget/` installs these MSIs — one entry per
architecture, `x64` and `arm64`, each the MSI of its platform:
`InstallerType: wix`, `Scope: machine`,
`ElevationRequirement: elevationRequired`, `UpgradeBehavior: install`.
What winget relies on is in the package:

- **The version winget reads** is `ARPDISPLAYVERSION`, the four numbers of
  the release, equal to the manifest's `PackageVersion`.
- **Upgrades are the package's own**: every release has the `UpgradeCode`
  below (the arm64 line has its own), and `MajorUpgrade` removes the
  previous one.
- **Silent is the installer's own**: winget's switch for a WiX package is
  `/quiet`, which every MSI takes — and a silent install of this package
  installs the whole of it (above).
- **The options are MSI properties**, which winget passes through:
  `winget install danalec.rgy-search --custom "STARTDAEMON=0"`,
  `--custom "STARTLAUNCHER=0"`, or `--custom "RGY_USER=alice"`.

`scripts/publish-release.ps1` rewrites the manifests' version and date and,
in the installer manifest, each entry's URL and digest from that
platform's MSI in `.dist/` — the two together or not at all.

## ProductVersion and the fourth number

Windows Installer **ignores the fourth field** of `ProductVersion`:
`0.1.10.0` and `0.1.10.1` are the same version to MSI, so an upgrade would
silently do nothing. The MSI therefore maps the release's fix count into
the third field:

```
release  0.1.10.3   ->   ProductVersion 0.1.103
release  0.1.10.1   ->   ProductVersion 0.1.101
release  0.1.10.0   ->   ProductVersion 0.1.100
```

`msi-version.ps1` computes it, and both the build script and the CI job
call it. A new fix release is a new, higher ProductVersion, so
`MajorUpgrade` removes the old package before installing the new one.

## The WiX version

WiX Toolset **7**, installed as a `dotnet tool` (`wix`), so the CI needs no
admin and no preinstalled SDK. WiX 7 requires the OSMF EULA to be accepted
once per machine (`wix eula accept wix7`); the build script does that on
every run, which is harmless on a fresh runner and a no-op elsewhere.
The owner explicitly authorised accepting it. Two extensions are added to
the tool's cache the same way: `WixToolset.UI.wixext` (the dialogs) and
`WixToolset.Util.wixext` (the service's recovery actions — Windows
Installer has no table of its own for those, so the extension writes them
through its own custom action).

There is deliberately **no separate EXE installer**: a Burn wrapper would
double the release matrix, the sidecars, the EGM contracts, the twin pairs
and the signing surface for no additional capability.

## Files

| file | job |
|---|---|
| `Product.wxs` | the package: directories, files, PATH, shortcut, the service, upgrade, the per-user custom actions, the build features |
| `build-msi.ps1` | harvest the release archive, build the custom action when the archive carries the builds, compute the version, run `wix build` for one platform, run `wix msi validate` |
| `cputier/` | the custom action's DLL: its own crate, outside the workspace, with three unit tests |
| `check-the-build.ps1` | hold an installed rgy to its machine's build: the folder of that build is installed beside the root's binaries and each root binary is that build's byte |
| `msi-version.ps1` | the release-version -> ProductVersion mapping |
| `msi-product-code.ps1` | a stable ProductCode per release and platform, from the line's UpgradeCode namespace |
| `license.rtf` | the text of the license dialog: the GNU AGPL-3.0-only text of the root's `LICENSE`, verbatim, behind a statement of what the product is licensed under and where the full texts are installed |
| `EGM.md` | the contract of this subtree |

## The license dialog

The installer's license screen shows the GNU AGPL-3.0-only text, and it has to be
said which text, because the default is nobody's: WiX's UI extension ships
a Lorem ipsum placeholder in `LicenseAgreementDlg`, and a package that says
nothing shows it. Measured 2026-12-04, `0.1.10.7` carried it — the published
package and the one built from the merged tree alike.

`license.rtf` is that screen: the four lines that name the license, the
copyright and the files the package installs it as, and then the text of
`LICENSE`, verbatim. AGPL-3.0-only (with the Commercial option in `LICENSE-COMMERCIAL`) is the right claim because it
is the license of every binary the package installs (`COPYING`); the MIT
option of the repository's tooling is not a second license for the shipped
product.

The file is passed to `wix build` as `-d LicenseRtf=<absolute path>`, since
WiX resolves this value against the working directory and not against
`Product.wxs` (measured: a relative `license.rtf` fails the build, WIX0103).


## CI

The `msi` job in `.github/workflows/ci.yml` is a matrix of the two
platforms — `windows-2022` for x64, `windows-11-arm` for arm64, where an
arm64 binary can be started — and runs **independently of the release
matrix**: a 504 downloading a FreeBSD VM helper must not stop a Windows
installer from being built. On x64 it builds the three flavours with
`scripts/build-release.ps1`, packs them into the archive that ships with
`scripts/pack-universal.py`, and hands that to `build-msi.ps1`; on arm64
it builds the one archive. It keeps each `.msi` plus its `.sha256` as the
`rgy-msi` and `rgy-msi-aarch64` artifacts. The MSIs are extra release
assets, not a second installer implementation: they add no sidecar to the
fourteen archives, no twin pair and no new EGM contract for them.

The Windows runner is an administrator, so the job proves the package the
way a user meets it: installed with `STARTDAEMON=0` and removed (the files
without the service), then installed **with** the service, the service
asked through `searchctl --daemon`, and removed until the service is gone.
On x86_64 both installs also run `check-the-build.ps1`: the build the
machine runs is the one at the root.

## Build

```powershell
pwsh -File packaging/msi/build-msi.ps1 -Version 0.1.10.5 -Archive .dist/rgy-v0.1.10.5-x86_64-windows.zip
pwsh -File packaging/msi/build-msi.ps1 -Version 0.1.10.5 -Platform arm64 -Archive .dist/rgy-v0.1.10.5-aarch64-windows.zip
```

The script extracts the archive into its own stage directory, checks that
the twelve members are there and that any tuned build in it is whole,
builds the custom action when the archive carries the builds (an x86_64
archive without them, and the arm64 one, make a package of one build),
builds the MSI into `.dist/` and validates it. The extensions live in the
tree's own `.wix/` directory (gitignored), so it is built from there.

## Verify

Needs no elevation:

- `wix msi validate .dist\rgy-<version>-x86_64.msi` — no ICE error.
- The tables, read through the Windows Installer COM API (`ServiceInstall`,
  `ServiceControl`, `Property`, `Upgrade`, `Feature`, `Condition`,
  `CustomAction`): they say what this page says.
- `msiexec /a <msi> /qn TARGETDIR=<folder>` — an administrative install
  extracts the package's files without touching the system, and each is
  byte-identical to the archive's, folder by folder: twelve members and the
  two tuned folders' five on x86_64, the five on arm64.
- A **per-user copy of the package**, built from `Product.wxs` with
  `Scope="perUser"` and `Root="HKCU"`, installs silently with no
  elevation when its folder is redirected (`INSTALLFOLDER=<temp>`), and is
  what proves the sequence on a machine that is not elevated. Measured
  2026-11-28, on the owner's machine (a Zen 4 CPU): 20 checks — a silent
  install asked for nothing and installed `Main` and `BuildZnver4`, the
  service and `BuildAvx2` stayed out, `RGY_CPU` was `znver4`, each of the
  five root binaries was the `znver4` folder's byte,
  `check-the-build.ps1` agreed, the installed `rgy --cpu` said `znver4`,
  and the uninstall, a reinstall over the first install and its uninstall
  left nothing behind. What the copy cannot prove is the per-machine half:
  the PATH of the machine and `HKLM` are refused without elevation, and the
  service with them.

The install itself — the service registered, started and answering; the
upgrade; the uninstall — is proven by the `msi` job of the CI on a Windows
runner, which is an administrator, and by the one real install on the
owner's machine that the release checklist asks for. On a machine that is
not elevated it asks once, as every per-machine package does.
