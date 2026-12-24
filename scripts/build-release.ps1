# build-release.ps1 -- build the shippable rgy binaries and pack them (Windows twin of build-release.sh).
#
#   pwsh -File scripts/build-release.ps1                # clippy gate + tests + archive
#   pwsh -File scripts/build-release.ps1 -SkipTests     # iterate faster
#   pwsh -File scripts/build-release.ps1 -Version 0.1.0
#   pwsh -File scripts/build-release.ps1 -Target aarch64-pc-windows-msvc
#   pwsh -File scripts/build-release.ps1 -Variant znver4
#
# Accepts both --kebab-case and -PascalCase flags; unknown options exit non-zero.
# Uses `--locked` on all cargo calls. Unless -SkipTests, runs clippy (-D warnings) and tests.
# Windows outputs .dist/rgy-v<version>-<asset>.zip (for winget) and .dist/SHA256SUMS.
#
#   target                          asset                       flavour
#   x86_64-pc-windows-msvc          x86_64-windows.zip          portable
#   x86_64-pc-windows-msvc          avx2-windows.zip            AVX2
#   x86_64-pc-windows-msvc          znver4-windows.zip          AVX-512, Zen 4
#   aarch64-pc-windows-msvc         aarch64-windows.zip         portable
#   x86_64-unknown-linux-gnu        x86_64-linux.tar.gz         portable
#   x86_64-unknown-linux-gnu        avx2-linux.tar.gz           AVX2
#   x86_64-unknown-linux-gnu        znver4-linux.tar.gz         AVX-512, Zen 4
#   x86_64-unknown-linux-musl       x86_64-linux-musl.tar.gz    portable
#   aarch64-unknown-linux-gnu       aarch64-linux.tar.gz        portable
#   aarch64-apple-darwin            aarch64-apple-darwin.tar.gz portable
#   x86_64-apple-darwin             x86_64-apple-darwin.tar.gz  portable
#   x86_64-unknown-freebsd          x86_64-freebsd.tar.gz       portable
$ErrorActionPreference = "Stop"
# Keep stderr output from native commands (e.g. searchctl) from terminating the script.
if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}
# Shared option parser; unknown options fail instead of building a release.
. (Join-Path $PSScriptRoot "lib/options.ps1")
. (Join-Path $PSScriptRoot "lib/digest.ps1")
. (Join-Path $PSScriptRoot "lib/version.ps1")
$Version = ""
$SkipTests = $false
$Target = ""
$Variant = "portable"
Read-RgyOptions -Switches @{ "skiptests" = "SkipTests" } `
                 -Values   @{ "version" = "Version"; "target" = "Target"; "variant" = "Variant" } `
                 -Positionals @{} `
                 -Arguments $args

$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

function Get-ManifestVersion([string]$path) {
    $m = Select-String -Path $path -Pattern '^version[ \t]*=[ \t]*"([^"]*)"' -CaseSensitive | Select-Object -First 1
    if ($m) { return $m.Matches.Groups[1].Value }
    return ""
}

function Get-ManifestVersionLine([string]$path) {
    $m = Select-String -Path $path -Pattern '^version[ \t]*=[ \t]*"[^"]*"' -CaseSensitive | Select-Object -First 1
    if ($m) { return $m.LineNumber }
    return 0
}

function Get-Requirement([string]$line) {
    if ($line -cmatch 'version[ \t]*=[ \t]*"([^"]*)"') { return $matches[1] }
    return ""
}

# Read `package = "..."` so renamed vendored deps (e.g. key `rgx-core`) match our package name.
function Get-PackageName([string]$line) {
    if ($line -cmatch 'package[ \t]*=[ \t]*"([^"]*)"') { return $matches[1] }
    return ""
}

# --- 1. the version ---------------------------------------------------------
# Verify every workspace crate and bin manifest (including vendored crates) matches
# the first three release version segments (same rule as scripts/bump-version.py).
$manifests = @(
    Get-ChildItem -Path "crates/*/Cargo.toml", "bins/*/Cargo.toml" |
        ForEach-Object { $_.FullName.Substring((Get-Location).Path.Length + 1).Replace('\', '/') } |
        Sort-Object
)
if (-not $Version) { $Version = Get-ManifestVersion "bins/searchctl/Cargo.toml" }
if (-not $Version) {
    [Console]::Error.Write("no version in bins/searchctl/Cargo.toml`n")
    exit 1
}

# Resolve optional 4th release segment from docs/release-<ver>.md.
$Version = Get-RgyReleaseVersion $root $Version
if (-not $Version) { exit 1 }

# Crates carry 3-segment semver; tags/archives may add a 4th fix-count segment.
$CrateVersion = (($Version -split '\.')[0..2]) -join '.'

foreach ($m in $manifests) {
    $v = Get-ManifestVersion $m
    if ($v -ne $CrateVersion) {
        # Plain stderr instead of Write-Error to match the bash twin.
        $line = Get-ManifestVersionLine $m
        [Console]::Error.Write("$($m):$line says version $v, but the release is $Version`n")
        [Console]::Error.Write("the crates must agree about their version`n")
        exit 1
    }
}

# Verify internal dep requirements (`rgy-*` keys or `package = "rgy-vendored-*"`), including multi-line tables.
foreach ($m in $manifests) {
    $dep = ""
    $at = 0
    foreach ($line in Get-Content $m) {
        $at++
        if (-not $dep) {
            if ($line -cmatch '^[ \t]*([A-Za-z0-9_-]+)[ \t]*=') {
                $key = $matches[1]
                $pkg = Get-PackageName $line
                if (-not ($key.StartsWith('rgy-') -or $pkg.StartsWith('rgy-vendored-'))) {
                    continue
                }
                $dep = $key
                if ($pkg) { $dep = $pkg }
                $req = Get-Requirement $line
                if ($req -ne "") {
                    if ($req -ne $CrateVersion -and $req -ne "^$CrateVersion") {
                        [Console]::Error.Write("$($m):$at asks for $dep $req where the release is $Version`n")
                        [Console]::Error.Write("the dependency lines have to be bumped with the manifests`n")
                        exit 1
                    }
                    $dep = ""
                } elseif ($line.Contains("{") -and -not $line.Contains("}")) {
                    # The entry spans lines: the requirement is on one of them.
                } else {
                    $dep = ""
                }
            }
            continue
        }
        $req = Get-Requirement $line
        if ($req -ne "") {
            if ($req -ne $CrateVersion -and $req -ne "^$CrateVersion") {
                [Console]::Error.Write("$($m):$at asks for $dep $req where the release is $Version`n")
                [Console]::Error.Write("the dependency lines have to be bumped with the manifests`n")
                exit 1
            }
            $dep = ""
        } elseif ($line.Contains("}")) {
            $dep = ""
        }
    }
}

# --- 2. the target and the flavour -----------------------------------------
$hostLine = (rustc -vV | Select-String '^host: ')
if (-not $hostLine) { throw "rustc did not report a host triple" }
$hostTriple = ($hostLine.ToString() -replace '^host: ', '').Trim()
if (-not $Target) { $Target = $hostTriple }

$rustflags = ""
switch ($Variant) {
    "portable" { $rustflags = "" }
    "avx2"     { $rustflags = "-C target-cpu=x86-64-v3" }
    "znver4"   { $rustflags = "-C target-cpu=znver4" }
    "avx512"   { $rustflags = "-C target-cpu=x86-64-v4" }
    default    {
        [Console]::Error.Write("unknown variant: $Variant (portable, avx2, znver4, avx512)`n")
        exit 2
    }
}
# Link MSVC CRT statically so Windows binaries don't require the VC++ Redistributable.
if ($Target.EndsWith("-pc-windows-msvc")) {
    if ($rustflags) { $rustflags = "$rustflags -C target-feature=+crt-static" } else { $rustflags = "-C target-feature=+crt-static" }
}

function Get-AssetName([string]$target) {
    switch ($target) {
        "x86_64-pc-windows-msvc"   { return "x86_64-windows" }
        "aarch64-pc-windows-msvc"   { return "aarch64-windows" }
        "x86_64-unknown-linux-gnu"  { return "x86_64-linux" }
        "x86_64-unknown-linux-musl" { return "x86_64-linux-musl" }
        "aarch64-unknown-linux-gnu" { return "aarch64-linux" }
        "aarch64-apple-darwin"      { return "aarch64-apple-darwin" }
        "x86_64-apple-darwin"       { return "x86_64-apple-darwin" }
        "x86_64-unknown-freebsd"    { return "x86_64-freebsd" }
        default {
            [Console]::Error.Write("unknown target: $target`n")
            exit 2
        }
    }
}

$asset = Get-AssetName $Target

# Tuned builds replace the `x86_64-` prefix with the variant name (x86_64 targets only).
if ($Variant -ne "portable") {
    if (-not $asset.StartsWith("x86_64-")) {
        [Console]::Error.Write("the $Variant build needs an x86_64 target, and $Target is not one`n")
        exit 2
    }
    $asset = "$Variant-" + $asset.Substring("x86_64-".Length)
}

[Console]::Out.Write("rgy release build: $Version ($asset)`n")
[Console]::Out.Write("target: $Target`n")
[Console]::Out.Write("variant: $Variant`n")

# --- 3. the build -----------------------------------------------------------
# Build before tests so e2e tests see fresh binaries in target/release.
# Pass --target on tuned builds so cargo keeps build scripts on the host CPU flags.
if (($Target -eq $hostTriple) -and (-not $rustflags)) {
    $buildArgs = @("build", "--release", "--locked", "--workspace")
    $exeDir = Join-Path $root "target\release"
} else {
    $buildArgs = @("build", "--release", "--locked", "--workspace", "--target", $Target)
    $exeDir = Join-Path $root "target\$Target\release"
}
[Console]::Out.Write("build: cargo $($buildArgs -join ' ')`n")
if ($rustflags) {
    # Use per-target RUSTFLAGS env var so host build scripts stay untouched.
    $rustflagsVar = "CARGO_TARGET_" + ($Target.ToUpperInvariant() -replace '-', '_') + "_RUSTFLAGS"
    [Console]::Out.Write("flags: $rustflagsVar=$rustflags`n")
    [Environment]::SetEnvironmentVariable($rustflagsVar, $rustflags, "Process")
}
cargo @buildArgs
$buildExit = $LASTEXITCODE
if ($rustflags) { [Environment]::SetEnvironmentVariable($rustflagsVar, $null, "Process") }
if ($buildExit -ne 0) { [Console]::Error.Write("the build failed`n"); exit 1 }

# --- 4. the gate ------------------------------------------------------------
if (-not $SkipTests) {
    [Console]::Out.Write("gate: clippy, then the test suite`n")
    cargo clippy --release --locked --workspace --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.Write("clippy warnings found; the workspace must stay warning-free`n")
        exit 1
    }
    cargo test --release --locked --workspace --no-fail-fast
    if ($LASTEXITCODE -ne 0) { [Console]::Error.Write("tests failed`n"); exit 1 }
} else {
    [Console]::Out.Write("gate: skipped (--skip-tests)`n")
}

# --- 5. the smoke -----------------------------------------------------------
# Run name and content smoke queries against crates/ using an index under target\.
$smokeIndexDir = Join-Path $root "target\release-smoke"
New-Item -ItemType Directory -Force -Path $smokeIndexDir | Out-Null
$smokeIndex = Join-Path $smokeIndexDir "rgy.idx"

function Invoke-Smoke([string]$label, [string]$query) {
    # Capture stderr separately and dump it only if the command fails.
    $errFile = Join-Path $smokeIndexDir "stderr.txt"
    $saved = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $out = & (Join-Path $exeDir "searchctl.exe") --root (Join-Path $root "crates") `
        --index $smokeIndex --count $query 2> $errFile
    $code = $LASTEXITCODE
    $ErrorActionPreference = $saved
    if ($code -ne 0) {
        [Console]::Error.Write("smoke: $label failed (exit $code)`n")
        if (Test-Path $errFile) {
            $err = [IO.File]::ReadAllText($errFile)
            if ($err) { [Console]::Error.Write($err) }
        }
        exit 1
    }
    $text = ($out -join "`n")
    # Match ASCII `[0-9]+` (not `\d`) to match build-release.sh.
    $m = [regex]::Match($text, '[0-9]+')
    if (-not $m.Success -or [int]$m.Value -eq 0) {
        [Console]::Error.Write("smoke: $label answered with no hits`n")
        exit 1
    }
    [Console]::Out.Write("smoke: $label -> $($m.Value) hits`n")
}

# Skip tuned-binary smoke tests when the host CPU lacks AVX2/AVX-512.
function Test-CpuHasAvx2 {
    try {
        return [System.Runtime.Intrinsics.X86.Avx2]::IsSupported
    } catch {
        return $false
    }
}

function Test-CpuHasAvx512 {
    try {
        return [System.Runtime.Intrinsics.X86.Avx512F]::IsSupported
    } catch {
        return $false
    }
}

if ($Target -eq $hostTriple) {
    if (($Variant -eq "znver4" -or $Variant -eq "avx512") -and -not (Test-CpuHasAvx512)) {
        [Console]::Out.Write("smoke: skipped (this machine has no AVX-512, and the $Variant build asks for it)`n")
    } elseif ($Variant -eq "avx2" -and -not (Test-CpuHasAvx2)) {
        [Console]::Out.Write("smoke: skipped (this machine has no AVX2, and the AVX2 build asks for it)`n")
    } else {
        Invoke-Smoke "name query over crates/" "walk ext:rs"
        Invoke-Smoke "content query over crates/" "grep:Listing"
    }
} else {
    [Console]::Out.Write("smoke: skipped (a binary for $Target does not run here)`n")
}

# --- 6. the archive ---------------------------------------------------------
# Flat layout: binaries and documents at the archive root.
$out = Join-Path $root ".dist"
New-Item -ItemType Directory -Force -Path $out | Out-Null
$stage = Join-Path $root "target\release-stage"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

Copy-Item (Join-Path $exeDir "searchctl.exe") $stage
Copy-Item (Join-Path $exeDir "searchd.exe") $stage
Copy-Item (Join-Path $exeDir "rgy-autostart.exe") $stage
# GUI-subsystem trampoline launching CLI/UI binaries with CREATE_NO_WINDOW.
Copy-Item (Join-Path $exeDir "rgy-launch.exe") $stage
Copy-Item (Join-Path $exeDir "rgxy.exe") $stage
# Windows copy (not symlink) of searchctl.exe so winget/zip expose `rgy.exe` without admin rights.
Copy-Item (Join-Path $exeDir "searchctl.exe") (Join-Path $stage "rgy.exe")
# Single source of truth for copied docs, member check, and digest sidecar.
$documents = @("README.md", "MANUAL.md", "FORMATS.md", "PRIVACY.md", "COPYING", "NOTICE",
    "LICENSE", "LICENSE-COMMERCIAL")
foreach ($doc in $documents) {
    if (Test-Path (Join-Path $root $doc)) { Copy-Item (Join-Path $root $doc) $stage }
}

foreach ($doc in $documents) {
    if (-not (Test-Path (Join-Path $stage $doc))) {
        [Console]::Error.WriteLine("the release carries $doc and this tree does not have it: the archive would not")
        [Console]::Error.WriteLine("  copy the document into the tree, or take it out of the release")
        exit 1
    }
}

# Media/docs linked from README.md (forward slashes to match build-release.sh).
$media = @(
    "docs/cas-and-customization.md",
    "docs/features-and-security.md",
    "docs/finetune-multilingual.md",
    "docs/indexing-and-daemon.md",
    "docs/mcp-rgx-training.md",
    "docs/mcp-security.md",
    "docs/tui.md",
    "docs/x11-gui.md",
    "docs/screenshots/cas.png",
    "docs/screenshots/rgxy.png",
    "docs/screenshots/gui-filters.png",
    "docs/videos/gui-filters.mp4",
    "docs/videos/term-tui.mp4"
)
foreach ($mediaFile in $media) {
    $mediaPath = Join-Path $root $mediaFile
    if (-not (Test-Path $mediaPath)) {
        [Console]::Error.WriteLine("the release carries $mediaFile and this tree does not have it: the archive would not")
        [Console]::Error.WriteLine("  the README points at it, and an archive without it is a README with a hole in it")
        exit 1
    }
    $inStage = Join-Path $stage $mediaFile
    New-Item -ItemType Directory -Force -Path (Split-Path $inStage -Parent) | Out-Null
    Copy-Item $mediaPath $inStage
}

# Release notes page linked from README.md.
$releasePage = "docs/release-$Version.md"
$releasePagePath = Join-Path $root $releasePage
if (-not (Test-Path $releasePagePath -PathType Leaf)) {
    [Console]::Error.WriteLine("the release carries $releasePage and this tree does not have it: the archive would not")
    [Console]::Error.WriteLine("  the README points at it, and an archive without it is a README with a hole in it")
    exit 1
}
$releasePageInStage = Join-Path $stage $releasePage
New-Item -ItemType Directory -Force -Path (Split-Path $releasePageInStage -Parent) | Out-Null
Copy-Item $releasePagePath $releasePageInStage

# Benchmark folder linked from README.md.
$benchmarkDir = "benchmark"
$benchmarkPath = Join-Path $root $benchmarkDir
if (-not (Test-Path $benchmarkPath -PathType Container)) {
    [Console]::Error.WriteLine("the release carries $benchmarkDir/ and this tree does not have it: the archive would not")
    [Console]::Error.WriteLine("  the README points at it, and an archive without it is a README with a hole in it")
    exit 1
}
$benchmarkInStage = Join-Path $stage $benchmarkDir
New-Item -ItemType Directory -Force -Path $benchmarkInStage | Out-Null
Copy-Item -Path (Join-Path $benchmarkPath "*") -Destination $benchmarkInStage -Recurse -Force

# Verify all relative markdown links resolve inside the stage (ordinal order).
$mdFiles = [System.Collections.Generic.List[string]]::new()
foreach ($mdFile in (Get-ChildItem -Path $stage -Recurse -File -Filter '*.md')) {
    $mdRelative = $mdFile.FullName.Substring($stage.Length + 1) -replace '\\', '/'
    $at = 0
    while ($at -lt $mdFiles.Count -and
           [System.StringComparer]::Ordinal.Compare($mdFiles[$at], $mdRelative) -le 0) {
        $at++
    }
    $mdFiles.Insert($at, $mdRelative)
}
foreach ($docPath in $mdFiles) {
    $docDir = $docPath.Substring(0, [Math]::Max(0, $docPath.LastIndexOf('/')))
    $docFull = Join-Path $stage ($docPath -replace '/', '\')
    foreach ($line in [System.IO.File]::ReadAllLines($docFull)) {
        foreach ($hit in [regex]::Matches($line, '\]\(([^)]*)\)')) {
            $link = $hit.Groups[1].Value
            if (-not $link) { continue }
            if ($link.StartsWith("#")) { continue }
            if ($link.StartsWith("//")) { continue }
            # Skip URL schemes (http:, https:, mailto:, etc.).
            if ($link -cmatch '^[A-Za-z][A-Za-z0-9+.-]*:') { continue }
            # Strip anchor and optional title.
            $path = $link
            $at = $path.IndexOf("#")
            if ($at -ge 0) { $path = $path.Substring(0, $at) }
            if ($path.StartsWith("<")) {
                $path = $path.Substring(1)
                $at = $path.IndexOf(">")
                if ($at -ge 0) { $path = $path.Substring(0, $at) }
            } else {
                $at = $path.IndexOf(" ")
                if ($at -ge 0) { $path = $path.Substring(0, $at) }
            }
            $check = $path -replace '/+$', ''
            if (-not $check) { continue }
            if ($docDir) { $target = "$docDir/$check" } else { $target = $check }
            $inStage = Join-Path $stage ($target -replace '/', '\')
            if (-not (Test-Path $inStage)) {
                [Console]::Error.WriteLine("the $docPath points at $link and the archive does not carry it: the link is broken exactly where the reader is offline")
                exit 1
            }
        }
    }
}

$archiveName = "rgy-v$Version-$asset.zip"
$archive = Join-Path $out $archiveName

# Verify every expected member exists in the stage before zipping (mirrors build-release.sh).
$files = @("searchctl.exe", "searchd.exe", "rgy-autostart.exe", "rgy-launch.exe", "rgxy.exe", "rgy.exe")
$files += $documents
$files += $media
foreach ($doc in $documents) {
    if ($files -notcontains $doc) {
        [Console]::Error.WriteLine("the document $doc is not in the archive's member list: the sidecar would name a file the archive does not carry")
        exit 1
    }
}

$files += @("benchmark", $releasePage)
foreach ($member in $files) {
    $inStage = Join-Path $stage ($member -replace '/', '\')
    if (-not (Test-Path $inStage)) {
        [Console]::Error.WriteLine("the archive carries $member and the stage does not have it: the archive would not")
        [Console]::Error.WriteLine("  carry what this build promised")
        exit 1
    }
}

try {
    Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $archive -Force -ErrorAction Stop
} catch {
    [Console]::Error.WriteLine("the archive was not packed: $($_.Exception.Message)")
    [Console]::Error.WriteLine("  a release without its archive is no release")
    exit 1
}
[Console]::Out.Write("packed: .dist/$archiveName`n")

# Write .dist/documents/<archive>.sha256 so publish-release verifies packed docs match the tree.
$docsDir = Join-Path $out "documents"
New-Item -ItemType Directory -Force -Path $docsDir | Out-Null
$docsFile = Join-Path $docsDir "$archiveName.sha256"
$docsRows = @()
foreach ($doc in $documents) {
    $docPath = Join-Path $root $doc
    if (Test-Path $docPath) { $docsRows += "$(Get-RgySha256 $docPath)  $doc" }
}
foreach ($mediaFile in $media) {
    $mediaPath = Join-Path $root $mediaFile
    $docsRows += "$(Get-RgySha256 $mediaPath)  $mediaFile"
}
$docsRows += "$(Get-RgySha256 $releasePagePath)  $releasePage"
foreach ($benchFile in (Get-ChildItem -Path $benchmarkPath -Recurse -File)) {
    $benchRelative = $benchFile.FullName.Substring($root.Length + 1) -replace '\\', '/'
    $docsRows += "$(Get-RgySha256 $benchFile.FullName)  $benchRelative"
}
# Ordinal sort to match LC_ALL=C in build-release.sh.
$docsOrdered = [System.Collections.Generic.List[string]]::new()
foreach ($row in $docsRows) {
    $rowName = ($row -split '\s+', 2)[1]
    $at = 0
    while ($at -lt $docsOrdered.Count -and
           [System.StringComparer]::Ordinal.Compare((($docsOrdered[$at] -split '\s+', 2)[1]), $rowName) -le 0) {
        $at++
    }
    $docsOrdered.Insert($at, $row)
}
$docsText = (($docsOrdered) -join "`n") + "`n"
[System.IO.File]::WriteAllText($docsFile, $docsText, [System.Text.UTF8Encoding]::new($false))
[Console]::Out.Write("documents: .dist/documents/$archiveName.sha256 ($($docsOrdered.Count) files)`n")

# --- 7. the digest ----------------------------------------------------------
# Update .dist/SHA256SUMS for this release (keep other platforms' rows, drop stale versions).
$sums = Join-Path $out "SHA256SUMS"
# Keep $lines as an array so single-element += does not concatenate strings.
$lines = @()
if (Test-Path $sums) { $lines = @(Get-Content $sums | ForEach-Object { $_.TrimEnd("`r") }) }
$lines = @($lines | Where-Object { $_ -match "  rgy-v$([regex]::Escape($Version))-" })
$lines = @($lines | Where-Object { $_ -notmatch "  $([regex]::Escape($archiveName))$" })
$sha = (Get-RgySha256 $archive)
$lines += "$sha  $archiveName"
$seen = @{}
$deduped = $lines | Where-Object {
    $key = ($_ -split '\s+', 2)[1]
    if ($seen.ContainsKey($key)) { $false } else { $seen[$key] = $true; $true }
}
# Write LF without BOM and ordinal order to match build-release.sh / sha256sum -c.
$ordered = [System.Collections.Generic.List[string]]::new()
foreach ($row in $deduped) {
    $rowName = ($row -split '\s+', 2)[1]
    $at = 0
    while ($at -lt $ordered.Count -and
           [System.StringComparer]::Ordinal.Compare((($ordered[$at] -split '\s+', 2)[1]), $rowName) -le 0) {
        $at++
    }
    $ordered.Insert($at, $row)
}
$text = (($ordered) -join "`n") + "`n"
[System.IO.File]::WriteAllText($sums, $text, [System.Text.UTF8Encoding]::new($false))
[Console]::Out.Write("checksum: .dist/SHA256SUMS ($sha  $archiveName)`n")

[Console]::Out.Write("`n")
[Console]::Out.Write("built $archiveName`n")

# Explicitly clear $LASTEXITCODE so callers invoking via `&` read 0.
exit 0
