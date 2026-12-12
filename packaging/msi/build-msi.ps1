# build-msi.ps1 -- build the rgy MSI from a release archive.
#
#   pwsh -File packaging/msi/build-msi.ps1 -Version 0.1.10.5 -Archive .dist/rgy-v0.1.10.5-x86_64-windows.zip
#   pwsh -File packaging/msi/build-msi.ps1 -Version 0.1.10.5 -Platform arm64 -Archive .dist/rgy-v0.1.10.5-aarch64-windows.zip
#
# The archive is the published Windows release. Its contents are extracted
# into a stage directory; the MSI takes the binaries and the seven documents
# from there, so the MSI and the zip install the same bytes.
#
# The x86_64 archive carries all three builds -- the portable one at its
# root, the AVX2 and Zen 4 ones under avx2/ and znver4/ -- and the package
# is built from all of them when they are there: one is installed, the one
# the machine runs (cputier/src/lib.rs says which, inside the installer).
# An x86_64 archive with one build, and the arm64 one, build a package of
# one build, with nothing in it to choose.
#
# The package is per-machine and carries the search service (see
# README.md in this directory). Building it needs no administrator: the
# service exists only once the MSI is installed.
#
# WiX 7 is a dotnet tool, installed here (idempotently) so the CI runner
# needs no preinstalled SDK. WiX 7 requires the OSMF EULA to be accepted
# once per machine -- wix eula accept wix7 -- which the owner explicitly
# authorised. The two extensions (the dialogs, and the service's recovery
# actions) are added to the tool's cache the same way.
[cmdletbinding()]
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$Archive,
    # The platform of the package. `x64` is the one the x86_64 archive
    # builds; `arm64` the one for Windows on arm64, from the aarch64
    # archive. The two are different products: another UpgradeCode, another
    # ProductCode, another file name.
    [ValidateSet('x64', 'arm64')][string]$Platform = 'x64',
    [string]$Out = "",
    [switch]$SkipToolInstall,
    # Overwrite an MSI this version already has. It is refused by default
    # because a rebuilt MSI of the same version cannot replace an installed
    # one (see the check below), and a package the user cannot install over
    # their copy is a package that looks like an update and is not one.
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$root = (Resolve-Path (Join-Path $here '..\..')).Path
$archName = if ($Platform -eq 'arm64') { 'aarch64' } else { 'x86_64' }
if (-not $Out) { $Out = Join-Path $root ".dist\rgy-$Version-$archName.msi" }

# --- 1. the version --------------------------------------------------------
$msiVersion = (& (Join-Path $here 'msi-version.ps1') -Version $Version | Select-Object -Last 1)
if (-not $msiVersion -or $msiVersion -notmatch '^\d+\.\d+\.\d+$') { throw "the version mapping failed for $Version" }
$productCode = (& (Join-Path $here 'msi-product-code.ps1') -Version $Version -Arch $archName | Select-Object -Last 1)
if (-not $productCode -or $productCode -notmatch '^\{?[0-9A-F-]{36}\}?$') { throw "the ProductCode could not be derived for $Version" }
# Stable for the life of each line: MajorUpgrade finds the previous package
# of the line by it, so it must never change. The arm64 line has its own,
# so a package of one platform never "upgrades" the other's.
$upgradeCode = if ($Platform -eq 'arm64') { '1D5CC88E-33BE-40A3-B5C1-92144B7EE0A6' } else { 'B6F1A2C4-7D3E-4A19-9C58-2E0B6D4F8A31' }
Write-Host ">> release $Version ($Platform) -> ProductVersion $msiVersion, ProductCode $productCode"

# --- 2. WiX ----------------------------------------------------------------
if (-not $SkipToolInstall) {
    $wix = Get-Command wix -ErrorAction SilentlyContinue
    if (-not $wix) {
        Write-Host '>> installing the WiX 7 dotnet tool'
        dotnet tool install --global wix --version 7.0.1
        if ($LASTEXITCODE -ne 0) { throw 'the WiX tool could not be installed' }
        $env:PATH = "$env:USERPROFILE\.dotnet\tools;$env:PATH"
    }
}
# Accept the OSMF EULA (a no-op when already accepted) and make sure the
# two extensions are in the cache. All machine-local and idempotent.
wix eula accept wix7 2>$null | Out-Null
wix extension add WixToolset.UI.wixext/7.0.1 2>$null | Out-Null
wix extension add WixToolset.Util.wixext/7.0.1 2>$null | Out-Null

# --- 3. the stage ----------------------------------------------------------
# A package of this very version already built is a package that cannot
# replace an installed one: the ProductCode derives from the version
# (`msi-product-code.ps1`) and `MajorUpgrade` carries no
# `AllowSameVersionUpgrades`, so Windows Installer refuses a same-version
# upgrade. Rebuilding it silently ships a package the user has to uninstall
# first — measured: the second 0.1.11 MSI could not go over the first.
$previous = Join-Path $root ".dist\rgy-$Version-$archName.msi"
if ((Test-Path -LiteralPath $previous -PathType Leaf) -and -not $Force) {
    $digest = (Get-FileHash -Algorithm SHA256 -LiteralPath $previous).Hash.ToLower()
    throw ("an MSI for $Version is already built (sha256 $digest) and a rebuilt MSI of the same version " +
           "cannot replace an installed one: the ProductCode derives from the version and MajorUpgrade " +
           "allows no same-version upgrade. Bump the version, or pass -Force to overwrite it.")
}
if (-not (Test-Path -LiteralPath $Archive -PathType Leaf)) {
    throw "the release archive does not exist: $Archive"
}
$stage = Join-Path $root ".dist\stage-msi-$Version-$archName"
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Write-Host ">> extracting $Archive"
Expand-Archive -LiteralPath $Archive -DestinationPath $stage -Force

$binaries = @('searchctl.exe','searchd.exe','rgy-autostart.exe','rgxy.exe','rgy.exe')
$needed = $binaries + @(
    'rgy-launch.exe',
    'README.md','MANUAL.md','FORMATS.md','COPYING','NOTICE','LICENSE-APACHE','LICENSE-MIT'
)
foreach ($name in $needed) {
    if (-not (Test-Path -LiteralPath (Join-Path $stage $name) -PathType Leaf)) {
        throw "the archive is missing $name; the MSI would install a broken product"
    }
}

# Does the archive carry the builds? Only the x86_64 one does, and both
# tuned folders have to be whole: a package that offered a build it could
# not install would fail in the middle of an install, elevated.
$tiers = 0
$carries = ($Platform -eq 'x64') -and (Test-Path -LiteralPath (Join-Path $stage 'avx2') -PathType Container)
if ($carries) {
    foreach ($tier in @('avx2','znver4')) {
        foreach ($name in $binaries) {
            $path = Join-Path $stage "$tier\$name"
            if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
                throw "the archive carries a tuned build that is not whole: $tier\$name is missing"
            }
        }
    }
    $tiers = 1
    # The custom action, built from the tree. It is a file of the stage
    # only: the package embeds it in its Binary table and never installs
    # it. The x64 build is the only one that has a package to choose for.
    Write-Host '>> building the custom action that names the build (cputier.dll)'
    # Built into the tree's own target directory: the crate is its own
    # workspace root, and left alone it would write a second target tree
    # beside itself that no rule of the tree ignores.
    $targetDir = Join-Path $root 'target'
    $dllDir = Join-Path $targetDir 'x86_64-pc-windows-msvc\release'
    # Link the MSVC CRT statically so the custom action DLL loads on clean
    # Windows machines that have no Visual C++ Redistributable (without this,
    # MSI Error 1723 / Win32 1157 ERROR_DLL_NOT_FOUND fires on VCRUNTIME140.dll).
    $prevRustflags = [Environment]::GetEnvironmentVariable('CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS', 'Process')
    [Environment]::SetEnvironmentVariable('CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS', '-C target-feature=+crt-static', 'Process')
    try {
        cargo build --release --locked --target-dir $targetDir --manifest-path (Join-Path $here 'cputier\Cargo.toml') --target x86_64-pc-windows-msvc
        $cputierExit = $LASTEXITCODE
    } finally {
        [Environment]::SetEnvironmentVariable('CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS', $prevRustflags, 'Process')
    }
    if ($cputierExit -ne 0) { throw 'the custom action could not be built' }
    Copy-Item -LiteralPath (Join-Path $dllDir 'cputier.dll') -Destination (Join-Path $stage 'cputier.dll') -Force
}
$what = if ($tiers) { 'carries the three builds and installs one' } else { 'carries one build' }
Write-Host ">> the package $what"

# --- 4. wix build ----------------------------------------------------------
New-Item -ItemType Directory -Force -Path (Split-Path $Out -Parent) | Out-Null
$wxs = Join-Path $here 'Product.wxs'
Write-Host ">> wix build ($Platform)"
wix build $wxs `
    -arch $Platform `
    -d "MsiVersion=$msiVersion" `
    -d "Version=$Version" `
    -d "ProductCode=$productCode" `
    -d "UpgradeCode=$upgradeCode" `
    -d "Tiers=$tiers" `
    -d "Stage=$stage" `
    -d "LicenseRtf=$(Join-Path $here 'license.rtf')" `
    -d "Resources=$(Join-Path $root 'resources')" `
    -ext WixToolset.UI.wixext `
    -ext WixToolset.Util.wixext `
    -out $Out
if ($LASTEXITCODE -ne 0) { throw "wix build failed ($LASTEXITCODE)" }

if (-not (Test-Path -LiteralPath $Out -PathType Leaf)) { throw "wix build produced no MSI at $Out" }
Write-Host ">> built $Out ($((Get-Item $Out).Length) bytes)"

# --- 5. validate -----------------------------------------------------------
Write-Host '>> wix msi validate'
wix msi validate $Out
if ($LASTEXITCODE -ne 0) { throw "the MSI failed validation ($LASTEXITCODE)" }

Write-Host ">> rgy $Version MSI ($Platform) is ready: $Out"
