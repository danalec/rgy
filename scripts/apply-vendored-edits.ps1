# apply-vendored-edits.ps1 -- apply scripts/rgx-local-patches/*.patch on top
# of upstream rgx HEAD blobs (twin of scripts/apply-vendored-edits.sh).
#
# Usage:
#   pwsh -File scripts/apply-vendored-edits.ps1 [-Upstream <path>] [-DryRun]
#
# Idempotent: applies only local patches (no source rewrites).
# Exit codes: 0 all patches applied, 1 at least one failed.

[CmdletBinding()]
$ErrorActionPreference = 'Stop'

# usage -- print CLI help matching the bash twin.
function Write-Usage {
    $lines = @(
        "apply-vendored-edits [--upstream <path>] [--dry-run]"
        ""
        "Applies rgy's own divergences to the vendored rgx trees: every patch"
        "under scripts/rgx-local-patches/ goes on top of the copy of upstream's"
        "file, so the vendored tree carries rgy's fixes and nothing else."
        "The copy is a copy — the script does not rewrite it."
        ""
        "Exits 0 when every patch applies, 1 when one does not."
    )
    foreach ($line in $lines) { [Console]::Out.Write($line + "`n") }
}

# Handle --help / -h before strict option parsing.
. (Join-Path $PSScriptRoot "lib/options.ps1")
if (Test-RgyHelp -Arguments $args) {
    Write-Usage
    exit 0
}
# Reject unknown options via shared helper (exit 2).
$Upstream = ""
$DryRun = $false
Read-RgyOptions -Switches @{ "dryrun" = "DryRun" } `
                 -Values   @{ "upstream" = "Upstream" } `
                 -Positionals @{} `
                 -Arguments $args

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = Split-Path -Parent $here
Push-Location $repo
try {
    if ([string]::IsNullOrWhiteSpace($Upstream)) {
        # Relative to repo root; printed verbatim to match the bash twin.
        $Upstream = "../rgx"
    }
    if (-not (Test-Path -LiteralPath (Join-Path $Upstream ".git"))) {
        Write-Host "no upstream checkout at $Upstream"
        Write-Host "  pass -Upstream <path to an rgx checkout>"
        exit 1
    }
    $upstreamAbs = (Resolve-Path -LiteralPath $Upstream).Path

    $patchDir = Join-Path $here "rgx-local-patches"
    if (-not (Test-Path -LiteralPath $patchDir)) {
        Write-Host "no patch directory at $patchDir"
        exit 1
    }

    Write-Host "applying rgy's local divergences to the vendored rgx crates"
    Write-Host "  upstream: $Upstream"

    $applied = 0
    $unchanged = 0
    $failed = 0

    $work = Join-Path ([IO.Path]::GetTempPath()) ("rgy-apply-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $work -Force | Out-Null
    try {
        $patches = @(Get-ChildItem -LiteralPath $patchDir -Filter "*.patch" -File -Recurse |
            Sort-Object FullName)

        foreach ($patch in $patches) {
            $rel = $patch.FullName.Substring($patchDir.Length).TrimStart('\', '/')
            $rel = $rel.Substring(0, $rel.Length - ".patch".Length)
            $rel = $rel -replace '\\', '/'
            $upstreamFile = Join-Path $upstreamAbs ($rel -replace '/', '\')
            $vendoredFile = Join-Path $repo ($rel -replace '/', '\')

            if (-not (Test-Path -LiteralPath $upstreamFile)) {
                Write-Host ("  {0,-58} FAILED: upstream no longer has this file" -f $rel)
                $failed++
                continue
            }

            # Patch upstream HEAD blob (not working tree) in scratch dir to avoid autocrlf mismatches.
            $tree = Join-Path $work "tree"
            if (Test-Path -LiteralPath $tree) { Remove-Item -LiteralPath $tree -Recurse -Force }
            $target = Join-Path $tree ($rel -replace '/', '\')
            New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
            # Stream raw bytes so LF patch context is preserved.
            $start = New-Object System.Diagnostics.ProcessStartInfo
            $start.FileName = "git"
            $start.Arguments = "-C `"$upstreamAbs`" cat-file blob `"HEAD:$rel`""
            $start.RedirectStandardOutput = $true
            $start.UseShellExecute = $false
            $proc = [System.Diagnostics.Process]::Start($start)
            $out = [System.IO.File]::Create($target)
            $proc.StandardOutput.BaseStream.CopyTo($out)
            $out.Close()
            $proc.WaitForExit()
            if ($proc.ExitCode -ne 0) {
                Write-Host ("  {0,-58} FAILED: upstream no longer has this file" -f $rel)
                $failed++
                continue
            }

            Push-Location $tree
            try {
                # Disable autocrlf in the external scratch dir so git apply keeps LF.
                & git -c core.autocrlf=false apply --check --recount --whitespace=nowarn $patch.FullName 2>&1 | Out-Null
                if ($LASTEXITCODE -ne 0) {
                    Write-Host ("  {0,-58} FAILED: the patch does not apply to upstream's current file" -f $rel)
                    $failed++
                    continue
                }
                & git -c core.autocrlf=false apply --recount --whitespace=nowarn $patch.FullName 2>&1 | Out-Null
                if ($LASTEXITCODE -ne 0) {
                    Write-Host ("  {0,-58} FAILED: the patch applied to the check but not to the file" -f $rel)
                    $failed++
                    continue
                }
            }
            finally {
                Pop-Location
            }

            if ((Test-Path -LiteralPath $vendoredFile) -and
                ((Get-FileHash -LiteralPath $vendoredFile -Algorithm SHA256).Hash -eq
                 (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash)) {
                Write-Host ("  {0,-58} unchanged" -f $rel)
                $unchanged++
                continue
            }

            if ($DryRun) {
                Write-Host ("  {0,-58} would update" -f $rel)
            }
            else {
                New-Item -ItemType Directory -Path (Split-Path -Parent $vendoredFile) -Force | Out-Null
                Copy-Item -LiteralPath $target -Destination $vendoredFile -Force
                Write-Host ("  {0,-58} updated" -f $rel)
            }
            $applied++
        }
    }
    finally {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }

    Write-Host ""
    if ($failed -gt 0) {
        Write-Host "$applied applied, $unchanged unchanged, $failed failed"
        exit 1
    }
    Write-Host "$applied applied, $unchanged unchanged, 0 failed"
    exit 0
}
finally {
    Pop-Location
}
