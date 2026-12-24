# publish-homebrew.ps1 -- publish the formula to danalec/homebrew-rgy (not
# Homebrew/homebrew-core). Verifies release URLs exist, copies Formula/*.rb
# into a shallow tap clone, commits, and pushes to main.
#
#   pwsh -File scripts/publish-homebrew.ps1 [-Version 0.1.0] [-DryRun]
$ErrorActionPreference = "Stop"

# Shared option parser; unknown options fail cleanly on both platforms.
. (Join-Path $PSScriptRoot "lib/options.ps1")
$Version = ""
$Formula = "rgy-search"
$DryRun = $false
Read-RgyOptions -Switches @{ "dryrun" = "DryRun" } `
                 -Values   @{ "version" = "Version"; "formula" = "Formula" } `
                 -Positionals @{} `
                 -Arguments $args

$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

$tapRepo = "danalec/homebrew-rgy"

$formulaFile = "Formula/$Formula.rb"
if (-not (Test-Path $formulaFile)) {
    Write-Error "no formula at $formulaFile"
    exit 1
}

# Default version, URLs, and SHA-256 digests come from the formula file.
if (-not $Version) {
    $m = Select-String -Path $formulaFile -Pattern '^\s*version "([^"]+)"' | Select-Object -First 1
    if ($m) { $Version = $m.Matches.Groups[1].Value }
}
if (-not $Version) { Write-Error "no version in $formulaFile"; exit 1 }

$body = Get-Content -Path $formulaFile -Raw -Encoding UTF8
$urls = @([regex]::Matches($body, '^\s*url "([^"]+)"', 'Multiline') | ForEach-Object { $_.Groups[1].Value })
$shas = @([regex]::Matches($body, '^\s*sha256 "([^"]+)"', 'Multiline') | ForEach-Object { $_.Groups[1].Value })
if ($urls.Count -eq 0) { Write-Error "no url in $formulaFile"; exit 1 }
if ($shas.Count -eq 0) { Write-Error "no sha256 in $formulaFile"; exit 1 }

Write-Host ">> rgy-search $Version ($Formula)"
Write-Host ">> url   $($urls[0])"
Write-Host ">> sha256 $($shas[0])"

# --- 1. verify release artifacts exist ---------------------------------------
foreach ($u in $urls) {
    Write-Host ">> checking the release: $u"
    try {
        $head = Invoke-WebRequest -Uri $u -Method Head -UseBasicParsing
        if ($head.StatusCode -ne 200) { throw "status $($head.StatusCode)" }
    } catch {
        Write-Error "the release artifact is not there yet: $u"
        Write-Error "publish the release first (scripts/publish-release.ps1), then run this"
        exit 1
    }
}

# --- 2. the tap -------------------------------------------------------------
$work = Join-Path ([IO.Path]::GetTempPath()) "rgy-brew-$([Guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Force -Path $work | Out-Null
Write-Host ">> cloning $tapRepo"
git clone --quiet --depth 1 "https://github.com/$tapRepo.git" "$work/tap"
if ($LASTEXITCODE -ne 0) { throw "the clone failed" }
Copy-Item $formulaFile "$work/tap/$formulaFile" -Force

# --- 3. the commit ----------------------------------------------------------
git -C "$work/tap" add $formulaFile
# Skip empty commit if the tap already has the exact formula.
git -C "$work/tap" -c user.name="danalec" -c user.email="danalec@gmail.com" commit --quiet -m "$Formula $Version"
if ($LASTEXITCODE -ne 0) {
    Write-Host ">> the tap already carries this formula; nothing to publish"
    exit 0
}

if ($DryRun) {
    Write-Host "[dry-run] would push $Formula $Version to $tapRepo main"
    git -C "$work/tap" show --stat --oneline HEAD
    exit 0
}

Write-Host ">> pushing $Formula $Version to $tapRepo main"
if (-not [string]::IsNullOrEmpty($env:GH_TOKEN)) {
    $b64 = [Convert]::ToBase64String([Text.Encoding]::ASCII.GetBytes("x-access-token:$($env:GH_TOKEN)"))
    git -C "$work/tap" -c "http.extraheader=AUTHORIZATION: basic $b64" push --quiet "https://github.com/$tapRepo.git" HEAD:main
} else {
    git -C "$work/tap" push --quiet "https://github.com/$tapRepo.git" HEAD:main
}
if ($LASTEXITCODE -ne 0) { throw "the push failed" }

Write-Host ""
Write-Host ">> published to https://github.com/$tapRepo"
Write-Host ">> install: brew tap danalec/rgy && brew install $Formula"
