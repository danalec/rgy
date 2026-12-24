# The rgy Windows Setup Bundle (`.exe`)

A compact WiX 7 Burn bootstrapper (`rgy-<version>-x86_64-setup.exe` and
`rgy-<version>-aarch64-setup.exe`) inspired by the `moonlight-qt` Windows
installer.

## Layout & User Experience

Built with `WixToolset.BootstrapperApplications.wixext` (`WixStandardBootstrapperApplication` +
[DarkTheme.xml](./DarkTheme.xml)), the setup presents one compact `500×336`
dark-themed window (`#13161B` slate-charcoal background with `#58C7F3` cyan
accent and custom rounded buttons in `assets/`) with:

1. **Header**: `rgy` 64×64 icon (`resources/logo.png`), product title, and
   release version.
2. **Install**: dark summary card, AGPL-3.0-only license hyperlink (`hyperlinkLicense`),
   acceptance checkbox, and three direct buttons — **Options**, **Install**,
   and **Cancel**.
3. **Options** (optional):
   - Install folder (`InstallFolder`, default `C:\Program Files\rgy`) + **Browse**
   - Install search daemon (`rgy-searchd`) as a Windows service (`StartDaemonCheckbox`, on by default)
   - Start rgy launcher (`rgxy`) automatically at Windows startup (`StartLauncherCheckbox`, on by default)
   - Account whose files are indexed (`RgyUser`, default `[LogonUser]` or prior install value from `HKLM\Software\danalec\rgy`)
4. **Progress**: single-screen progress bar.
5. **Success**: **Launch** button (`rgy-launch.exe --detach rgxy.exe`) and **Close**.
6. **Modify** (when already installed): **Repair**, **Uninstall**, and **Cancel**.

## Relationship to the `.msi`

The bundle embeds the per-machine MSI (`packaging/msi/Product.wxs`) as its
sole chain package (`Visible="no"` so Programs and Features lists one `rgy`
entry from the bundle rather than duplicate rows) and forwards the four Burn
variables into `INSTALLFOLDER`, `STARTDAEMON`, `STARTLAUNCHER`, and `RGY_USER`.
The standalone `.msi` continues to be built and published for WinGet,
`msiexec` scripting, and enterprise deployment.

## Building Locally

Build the `.msi` first, then wrap it into the `.exe` setup bundle:

```powershell
pwsh -File packaging/msi/build-msi.ps1 -Version 0.3.0 -Archive .dist/rgy-v0.3.0-x86_64-windows.zip
pwsh -File packaging/setup/build-setup.ps1 -Version 0.3.0 -Platform x64
```

For Windows on ARM64:

```powershell
pwsh -File packaging/msi/build-msi.ps1 -Version 0.3.0 -Platform arm64 -Archive .dist/rgy-v0.3.0-aarch64-windows.zip
pwsh -File packaging/setup/build-setup.ps1 -Version 0.3.0 -Platform arm64
```

## Command-Line Usage

```powershell
rgy-0.3.0-x86_64-setup.exe /install /quiet /norestart
rgy-0.3.0-x86_64-setup.exe /install /quiet /norestart StartDaemonCheckbox=0
rgy-0.3.0-x86_64-setup.exe /install /passive InstallFolder="D:\Tools\rgy" RgyUser=alice
rgy-0.3.0-x86_64-setup.exe /uninstall /quiet /norestart
```
