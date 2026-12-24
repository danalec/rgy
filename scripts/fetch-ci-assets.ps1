# fetch-ci-assets.ps1 -- collect CI run artifacts into .dist/ and write
# SHA256SUMS (twin of scripts/fetch-ci-assets.sh).
#
# Usage:
#   ./scripts/fetch-ci-assets.ps1 <run-id>
#   ./scripts/fetch-ci-assets.ps1 --dir <directory-with-downloaded-artifacts>
#
# Requires a green run when fetching by id. Replaces existing .dist/ archives
# for the current version instead of merging them.
$ErrorActionPreference = "Stop"
# Check native exit codes explicitly; gh writes non-fatal messages to stderr.
if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

. (Join-Path $PSScriptRoot "lib/options.ps1")
. (Join-Path $PSScriptRoot "lib/digest.ps1")

$Run = ""
$Dir = ""
$Repo = "danalec/rgy"

# Reject unknown options via shared helper (exit 2).
Read-RgyOptions -Switches @{} -Values @{ "dir" = "Dir"; "repo" = "Repo" } -Positionals @{ "run" = "Run" } -Arguments $args

if (-not $Run -and -not $Dir) {
    [Console]::Error.Write("usage: fetch-ci-assets.sh <run-id> | --dir <directory>`n")
    exit 1
}
if ($Run -and $Dir) {
    [Console]::Error.Write("--dir and a run id are two different sources: name one of them`n")
    exit 1
}

# Read release version from workspace helper.
$Version = & (Join-Path $PSScriptRoot "lib/version.ps1")
if (-not $Version) { exit 1 }

$Work = ""
if ($Dir) {
    if (-not (Test-Path $Dir -PathType Container)) {
        [Console]::Error.Write("no such directory: $Dir`n")
        exit 1
    }
    $Work = (Resolve-Path $Dir).Path
    [Console]::Out.Write(">> rgy-v${Version}: the artifacts in ${Dir}`n")
} else {
    if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
        [Console]::Error.Write("gh not found: it is what reads a run's artifacts`n")
        exit 1
    }
    $status = & gh run view $Run --repo $Repo --json status,conclusion 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $status) {
        [Console]::Error.Write("no run ${Run} in ${Repo}`n")
        exit 1
    }
    $parsed = $status | ConvertFrom-Json
    [Console]::Out.Write(">> rgy-v${Version}: the artifacts of run ${Run} ($($parsed.status)/$($parsed.conclusion))`n")
    if ($parsed.status -ne "completed" -or $parsed.conclusion -ne "success") {
        [Console]::Error.Write("the run did not finish green: a release is assembled from a run that did`n")
        exit 1
    }
    $Work = Join-Path ([IO.Path]::GetTempPath()) ("rgy-ci-assets-" + [guid]::NewGuid().ToString("N"))
    & gh run download $Run --repo $Repo --dir $Work
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.Write("the artifacts of run ${Run} could not be downloaded`n")
        exit 1
    }
}

$dist = Join-Path $root ".dist"
$docs = Join-Path $dist "documents"
New-Item -ItemType Directory -Force -Path $docs | Out-Null
# Replace any prior artifacts for this version.
[Console]::Out.Write(">> clearing .dist/ of the rgy-v${Version} archives`n")
Remove-Item (Join-Path $dist "rgy-v$Version-*") -Force -ErrorAction SilentlyContinue
Remove-Item (Join-Path $docs "rgy-v$Version-*") -Force -ErrorAction SilentlyContinue

# Each artifact dir holds archives at root and sidecars in documents/.
foreach ($art in (Get-ChildItem $Work -Directory)) {
    foreach ($file in (Get-ChildItem $art.FullName -File)) {
        if ($file.Name -like "rgy-v$Version-*" -and ($file.Name -like "*.zip" -or $file.Name -like "*.tar.gz")) {
            Move-Item -Force $file.FullName $dist
        }
    }
    $artDocs = Join-Path $art.FullName "documents"
    if (Test-Path $artDocs -PathType Container) {
        foreach ($sidecar in (Get-ChildItem $artDocs -File)) {
            if ($sidecar.Name -like "rgy-v$Version-*.sha256") {
                Move-Item -Force $sidecar.FullName $docs
            }
        }
    }
}

$names = New-Object System.Collections.Generic.List[string]
foreach ($archive in (Get-ChildItem $dist -File)) {
    if ($archive.Name -notlike "rgy-v$Version-*") { continue }
    $names.Add($archive.Name)
}
if ($names.Count -eq 0) {
    [Console]::Error.Write("no rgy-v${Version} archives were found: the run built another version, or none`n")
    exit 1
}
# Sort ordinally to match the bash twin regardless of filesystem order.
$sorted = $names.ToArray()
[System.Array]::Sort($sorted, [System.StringComparer]::Ordinal)
foreach ($name in $sorted) {
    $sidecar = Join-Path $docs "$name.sha256"
    if (-not (Test-Path $sidecar -PathType Leaf)) {
        [Console]::Error.Write("$name has no document digests: the run that built it did not keep them`n")
        exit 1
    }
    [Console]::Out.Write("   $name`n")
}

# Write SHA256SUMS in ordinal order (LF) for sha256sum -c and twin parity.
$lines = foreach ($name in $sorted) {
    "$(Get-RgySha256 (Join-Path $dist $name))  $name"
}
[IO.File]::WriteAllText((Join-Path $dist "SHA256SUMS"), (($lines -join "`n") + "`n"), (New-Object Text.UTF8Encoding $false))

[Console]::Out.Write(">> .dist/ holds $($names.Count) archives of rgy-v${Version} and the SHA256SUMS over them`n")
