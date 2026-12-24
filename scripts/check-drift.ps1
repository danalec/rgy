<#
.SYNOPSIS
    Report vendored code that has fallen behind its upstream source.

.DESCRIPTION
    scripts/check-vendoring.ps1 enforces the *shape* of the vendoring rule:
    no [patch] redirect, a provenance header on each vendored tree. None
    of that can notice that a file was copied on Monday and that the
    upstream changed it on Tuesday.

    This asks the other half: for each row in scripts/vendored-sources.tsv,
    has the upstream moved past the commit that row was taken from?

    The manifest has two kinds of row, and they drift in different ways.

      tree -- a vendored crate, copied whole from upstream. Two questions
              are asked of it, and they are different questions. The first
              is whether upstream has touched that tree since the pin. Two
              answers are needed for that, not one: which commits upstream
              made, and which files those commits touched. The second is
              the actionable one -- it names the files to look at. A tree
              that upstream has not moved is fine, and says so by saying
              nothing.

              The second question is whether the copy here is the tree
              upstream holds at the pin, byte for byte. That is the half
              the rule is about: these trees are upstream's, and a local
              edit in one of them is a fork nobody asked for. It is
              answered by comparing blob hashes, because two equal hashes
              are two equal files: the upstream side from the pinned
              commit, and our side from the index, which is what a clone
              holds. The files that have a patch row of their own are left
              out -- the patch row checks them -- and so are the excluded
              paths, which upstream has and this repository does not carry.
              A file of ours that upstream does not have is a fork, and is
              reported as one.

      patch -- a divergence from upstream, kept as a patch under
              scripts/rgx-local-patches/. Two things can be wrong with it,
              and both are drift:

                * the patch no longer applies to upstream's current content
                  of the file. Upstream moved and the patch did not, so the
                  next sync would copy upstream's file and silently drop
                  the fix. That is reported loudly, because a patch that
                  stops applying is a fix that stops existing.

                * the file in this tree is not what upstream's file plus
                  the patch produces. The copy and the patch disagree about
                  what the divergence is, so one of the two is wrong.

    A row whose pin is not a commit in the upstream checkout is UNPINNED
    and counts as a failure. A manifest that quietly leaves a row out, or
    pins it to a guess, is worse than one that admits it has not looked:
    the first one reads as "nothing to do here".

    For a patch row the question is exact: is the file this repository
    holds the upstream blob at the pinned commit with the local patch
    applied on top? The three sides of that question are read from three
    places, and each is the place that answers it:

      upstream  the blob AT THE COMMIT, because the sync copies the
                commit and not the working tree upstream happens to have
      patched   that blob with the patch applied, in a scratch directory
                outside the repository
      mine      the repository's own bytes, from the index, because the
                index is what a fresh clone gets

    Nothing is normalised. A checkout is not a change, but the repository
    is not a checkout: the index holds the bytes upstream's blob holds,
    and two files that differ only in their line endings are two files.
    The gate that folded that difference away is the gate that let four
    testdata READMEs hide from it.

    The upstream checkout is a read-only input. Nothing in this repository
    is written, and nothing in the upstream is written either.

    The old -Pin mode is gone. The manifest used to be written by hand, one
    hash per file, and a hand-written hash is a check that passes over
    drift; -Pin picked the hash mechanically instead. The manifest is
    generated now (scripts/sync-rgx-upstream.sh writes the pin for every
    row when it copies the trees), so the pin column is the generator's to
    write: the sync takes the whole vendoring from one commit, and a
    per-row pin would say something the generator does not. Re-pin by
    running the sync.

    This script and scripts/check-drift.sh are twins: the same questions,
    the same words, the same bytes. Write-Host is not used for the report
    because it ends a line with CRLF and lets the host decide the colour,
    and the bash twin has no host to ask -- so the escapes and the newline
    are written here, and both scripts write the same ones.

.PARAMETER Upstream
    Path to a git checkout of the upstream source. Required. It is a
    local, read-only input -- passing it does not make rgy depend on
    the upstream, and nothing in any manifest changes.

.EXAMPLE
    powershell -File scripts/check-drift.ps1 -Upstream ../rgx
    Lists, per vendored row, what upstream has moved that the copy has
    not seen.

    Run from anywhere; the script re-roots itself from $PSScriptRoot.
    Exits 1 on any drift or any unpinned row, 0 otherwise.
#>

$ErrorActionPreference = 'Stop'
# Allow non-zero git exit codes without throwing (PowerShell 7.4+ default).
if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

# --- the report --------------------------------------------------------------
# Write ANSI escapes and LF endings to match check-drift.sh byte for byte.
$script:Esc = [string][char]27
$script:Colors = @{
    Red    = "$($script:Esc)[31m"
    Green  = "$($script:Esc)[32m"
    Yellow = "$($script:Esc)[33m"
    Cyan   = "$($script:Esc)[36m"
}
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false) } catch { }

function Write-Report([string]$text = '', [string]$color = '') {
    if ($color -and $script:Colors.ContainsKey($color)) {
        [Console]::Out.Write($script:Colors[$color] + $text + "$($script:Esc)[0m`n")
    } else {
        [Console]::Out.Write($text + "`n")
    }
}

function Write-Complaint([string]$text = '') {
    [Console]::Error.Write($script:Colors['Red'] + $text + "$($script:Esc)[0m`n")
}

# usage -- what the two scripts are for, in the same words in both.
function Write-Usage {
    Write-Report "check-drift --upstream <path to an upstream checkout>"
    Write-Report ""
    Write-Report "Reports vendored code that has fallen behind its upstream source:"
    Write-Report "for each row in scripts/vendored-sources.tsv, has the upstream moved"
    Write-Report "past the commit that row was taken from? Exits 1 on any drift or any"
    Write-Report "unpinned row, 0 otherwise."
}

# Handle --help before option parsing.
. (Join-Path $PSScriptRoot "lib/options.ps1")
if (Test-RgyHelp -Arguments $args) {
    Write-Usage
    exit 0
}

# Parse shared options; reject unknown flags identically to .sh.
$Upstream = ""
$Pin = $false
$For = ""
Read-RgyOptions -Switches @{ "pin" = "Pin" } `
                 -Values   @{ "upstream" = "Upstream"; "for" = "For" } `
                 -Positionals @{} `
                 -Arguments $args

if ($Pin -or $For) {
    Write-Complaint "--pin is gone: the pin column is written by scripts/sync-rgx-upstream.sh,"
    Write-Complaint "which pins every row to the commit the whole sync was taken from."
    Write-Complaint "Re-pin by running the sync."
    exit 1
}

$manifestPath = Join-Path $PSScriptRoot 'vendored-sources.tsv'
if (-not (Test-Path $manifestPath)) {
    Write-Complaint "no manifest at $manifestPath"
    exit 1
}

if (-not $Upstream) {
    Write-Complaint "no -Upstream path given; this check needs a local upstream checkout to ask"
    Write-Complaint "  example: scripts/check-drift.ps1 --upstream ../rgx"
    Write-Complaint "          scripts/check-drift.sh --upstream ../rgx"
    exit 1
}
if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
    Write-Complaint "git not found; this check asks git about the upstream"
    exit 1
}
# Resolve path without throwing a stack trace; match .sh error wording.
$upstreamDir = ""
try {
    $upstreamDir = (Resolve-Path -LiteralPath $Upstream -ErrorAction Stop).Path
} catch {
    Write-Complaint "no such directory: $Upstream"
    exit 1
}
if (-not (Test-Path (Join-Path $upstreamDir '.git'))) {
    Write-Complaint "$upstreamDir is not a git checkout"
    exit 1
}

# --- git, asked a question ---------------------------------------------------
# Run git and record $script:GitExit for callers to check.
function Invoke-Git {
    param([string[]]$GitArgs)
    $out = & git @GitArgs 2>$null
    $script:GitExit = $LASTEXITCODE
    $lines = @()
    foreach ($l in @($out)) {
        if ($null -eq $l) { continue }
        $t = [string]$l
        if ($t -eq '') { continue }
        $lines += $t
    }
    return $lines
}

# Verify the pin resolves so failed git log calls cannot look clean.
function Test-UpstreamCommit([string]$commit) {
    $out = Invoke-Git @('-C', $upstreamDir, 'rev-parse', '--verify', '-q', "$commit^{commit}")
    return ($script:GitExit -eq 0 -and $out.Count -gt 0)
}

# The commits upstream made under a path since the pin.
function Get-UpstreamLog([string]$commit, [string]$path) {
    return Invoke-Git @('-C', $upstreamDir, 'log', '--oneline', '--no-color', "$commit..HEAD", '--', $path)
}

# Files touched since the pin.
function Get-UpstreamChangedFiles([string]$commit, [string]$path) {
    return Invoke-Git @('-C', $upstreamDir, 'diff', '--name-only', '--no-color', "$commit..HEAD", '--', $path)
}

# Quote one argument for ProcessStartInfo.Arguments.
function ConvertTo-GitArg([string]$arg) {
    if ($arg -notmatch '[\s"]') { return $arg }
    $escaped = $arg -replace '(\\*)"', '$1$1\"'
    $escaped = $escaped -replace '(\\+)$', '$1$1'
    return '"' + $escaped + '"'
}

# Run git capturing raw stdout bytes while draining stderr to avoid deadlocks and ErrorRecords.
function Invoke-GitProcess {
    param([string[]]$GitArgs)
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = 'git'
    $psi.Arguments = (($GitArgs | ForEach-Object { ConvertTo-GitArg $_ }) -join ' ')
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $proc = New-Object System.Diagnostics.Process
    $proc.StartInfo = $psi
    [void]$proc.Start()
    $errTask = $proc.StandardError.ReadToEndAsync()
    $ms = New-Object System.IO.MemoryStream
    $proc.StandardOutput.BaseStream.CopyTo($ms)
    try { [void]$errTask.Result } catch { }
    $proc.WaitForExit()
    $script:GitExit = $proc.ExitCode
    return [pscustomobject]@{ ExitCode = $proc.ExitCode; Bytes = $ms.ToArray() }
}

# git, asked for bytes, into a file.
function Invoke-GitToFile {
    param([string[]]$GitArgs, [string]$OutFile)
    $r = Invoke-GitProcess $GitArgs
    if ($r.ExitCode -ne 0) { return $false }
    [System.IO.File]::WriteAllBytes($OutFile, $r.Bytes)
    return $true
}

# Return first stdout line trimmed (avoids $out[0] indexing a single string's first char).
function Get-GitLine([string[]]$GitArgs) {
    $r = Invoke-GitProcess $GitArgs
    if ($r.ExitCode -ne 0 -or $r.Bytes.Length -eq 0) { return '' }
    $text = [System.Text.Encoding]::UTF8.GetString($r.Bytes)
    $line = ($text -split "`r?`n")[0]
    return $line.Trim()
}

# Read the upstream blob from the pinned commit (ignores dirty working tree).
function Get-UpstreamBlob {
    param([string]$commit, [string]$path, [string]$outFile)
    $gitArgs = @('-C', $upstreamDir, 'cat-file', 'blob', "${commit}:$path")
    return (Invoke-GitToFile $gitArgs $outFile)
}

# Read this repo's blob from the index (ignores working-tree autocrlf).
function Get-RepoBlob {
    param([string]$path, [string]$outFile)
    $gitArgs = @('-C', $repoRoot, 'cat-file', 'blob', ":$path")
    return (Invoke-GitToFile $gitArgs $outFile)
}

# Blob hash of an index entry.
function Get-RepoIndexHash([string]$path) {
    return (Get-GitLine @('-C', $repoRoot, 'rev-parse', '--verify', ":$path"))
}

# True if the patch creates a new file rather than modifying an existing one.
function Test-PatchCreatesFile([string]$patchFile) {
    if (-not (Test-Path -LiteralPath $patchFile)) { return $false }
    foreach ($line in [System.IO.File]::ReadAllLines($patchFile)) {
        if ($line -match '^(--- /dev/null|new file mode)') { return $true }
    }
    return $false
}

# Returns ok | no-upstream-file | no-copy | not-in-index | does-not-apply | mismatch (byte-exact).
function Test-PatchRow([string]$patchRel, [string]$upstreamRel, [string]$pin) {
    $work = Join-Path ([System.IO.Path]::GetTempPath()) ("rgy-drift-" + [guid]::NewGuid().ToString("N"))
    [void](New-Item -ItemType Directory -Path $work)
    try {
        # Read the patch from the index; unstaged patches report not-in-index.
        $patchCopy = Join-Path $work 'rgy.patch'
        if (-not (Get-RepoBlob $patchRel $patchCopy)) { return 'not-in-index' }
        $creates = Test-PatchCreatesFile $patchCopy
        $target = Join-Path $work $upstreamRel
        [void](New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force)
        # Fetch upstream blob unless the patch creates the file.
        if (-not (Get-UpstreamBlob $pin $upstreamRel $target) -and -not $creates) { return 'no-upstream-file' }
        # The copy in this repository, from the index.
        $mineHash = Get-RepoIndexHash $upstreamRel
        if ($mineHash -eq '') { return 'no-copy' }
        # Apply in temp dir with core.autocrlf=false to preserve exact bytes.
        $gitArgs = @('-C', $work, '-c', 'core.autocrlf=false', 'apply', '--recount', '--whitespace=nowarn', 'rgy.patch')
        $applied = Invoke-GitProcess $gitArgs
        if ($applied.ExitCode -ne 0) { return 'does-not-apply' }

        # Compare resulting blob hash byte-for-byte with repo index.
        $patchedHash = Get-GitLine @('hash-object', '--no-filters', '--', $target)
        if ($patchedHash -eq '' -or $patchedHash -ne $mineHash) { return 'mismatch' }
        return 'ok'
    }
    finally {
        [System.IO.Directory]::Delete($work, $true)
    }
}

# Run git and return non-empty stdout lines (empty on non-zero exit).
function Get-GitLines([string[]]$GitArgs) {
    $r = Invoke-GitProcess $GitArgs
    if ($r.ExitCode -ne 0) { return @() }
    $text = [System.Text.Encoding]::UTF8.GetString($r.Bytes)
    $out = @()
    foreach ($l in ($text -split "`r?`n")) {
        if ($l -ne '') { $out += $l }
    }
    return $out
}

# Match prefix (contains '/') or basename (no '/') against exclusion rules.
function Test-Excluded([string]$path, [string[]]$excluded) {
    foreach ($e in $excluded) {
        if (-not $e) { continue }
        if ($e.Contains('/')) {
            if ($path.StartsWith($e)) { return $true }
        } else {
            $slash = $path.LastIndexOf('/')
            $leaf = if ($slash -lt 0) { $path } else { $path.Substring($slash + 1) }
            if ($leaf -eq $e) { return $true }
        }
    }
    return $false
}

# Compare upstream pinned commit vs. repo index by blob hash, skipping patched
# and excluded paths. Returns: missing|differs|fork|excluded: <path>.
function Get-TreeProblems {
    param([string]$upstreamPath, [string]$repoPath, [string]$pin, [string[]]$excluded, [string[]]$patchPaths)
    $up = [ordered]@{}
    $upOrder = @()
    $ours = [ordered]@{}
    $ourOrder = @()
    $excludedFound = @()
    # Normalize ls-tree (field 3) and ls-files (field 2).
    foreach ($line in (Get-GitLines @('-C', $upstreamDir, 'ls-tree', '-r', $pin, '--', $upstreamPath))) {
        $tab = $line.IndexOf("`t")
        if ($tab -lt 0) { continue }
        $meta = $line.Substring(0, $tab).Split(' ')
        $path = $line.Substring($tab + 1)
        if (Test-Excluded $path $excluded) { continue }
        if ($patchPaths -contains $path) { continue }
        $up[$path] = $meta[2]
        $upOrder += $path
    }
    foreach ($line in (Get-GitLines @('-C', $repoRoot, 'ls-files', '-s', '--', $repoPath))) {
        $tab = $line.IndexOf("`t")
        if ($tab -lt 0) { continue }
        $meta = $line.Substring(0, $tab).Split(' ')
        $path = $line.Substring($tab + 1)
        if (Test-Excluded $path $excluded) { $excludedFound += $path; continue }
        if ($patchPaths -contains $path) { continue }
        $ours[$path] = $meta[1]
        $ourOrder += $path
    }
    $problems = @()
    foreach ($p in $upOrder) {
        if (-not $ours.Contains($p)) { $problems += "missing: $p" }
    }
    foreach ($p in $upOrder) {
        if ($ours.Contains($p) -and $ours[$p] -ne $up[$p]) { $problems += "differs: $p" }
    }
    foreach ($p in $ourOrder) {
        if (-not $up.Contains($p)) { $problems += "fork: $p" }
    }
    foreach ($p in $excludedFound) { $problems += "excluded: $p" }
    return $problems
}

# --- the manifest ------------------------------------------------------------
# 5 TSV columns (rgx_path, upstream, pin, kind, note) plus "# exclude: <path>".
$rows = @()
$excluded = @()
foreach ($line in Get-Content -LiteralPath $manifestPath -Encoding UTF8) {
    if ($line -match '^# exclude: (.+)$') { $excluded += $Matches[1].Trim(); continue }
    if ($line.Trim() -eq '' -or $line.StartsWith('#')) { continue }
    $f = $line -split "`t"
    if ($f.Count -lt 4) { continue }
    $rows += [pscustomobject]@{
        Rgx      = $f[0].Trim()
        Upstream = $f[1].Trim()
        Pin      = $f[2].Trim()
        Kind     = $f[3].Trim()
        Note     = $(if ($f.Count -ge 5) { $f[4].Trim() } else { '' })
    }
}

# Patched paths are excluded from tree diffing (checked by patch rows instead).
$patchPaths = @($rows | Where-Object { $_.Kind -eq 'patch' } | ForEach-Object { $_.Upstream })

Write-Report "checking vendored drift against upstream at $upstreamDir" 'Cyan'

# --- the check ---------------------------------------------------------------
$total = $rows.Count
$checked = 0
$drifted = 0
$unpinned = 0
$unpinnedRows = @()

Write-Report "" ''
Write-Report "[1/1] vendored trees and patches against their upstream source" 'Cyan'

foreach ($r in $rows) {
    if (-not (Test-Path -LiteralPath (Join-Path $repoRoot $r.Rgx))) {
        Write-Report "  FAIL: $($r.Rgx): listed in the manifest but not in the tree" 'Red'
        $drifted++
        continue
    }
    if ($r.Pin -eq '' -or $r.Pin -eq '-') {
        Write-Report "  UNPINNED: $($r.Rgx): no sync point recorded (the pin is `"$($r.Pin)`")" 'Yellow'
        $unpinned++
        $unpinnedRows += $r.Rgx
        continue
    }
    if (-not (Test-UpstreamCommit $r.Pin)) {
        Write-Report "  UNPINNED: $($r.Rgx): pin $($r.Pin) is not a commit in the upstream checkout" 'Yellow'
        $unpinned++
        $unpinnedRows += $r.Rgx
        continue
    }

    $checked++
    switch ($r.Kind) {
        'tree' {
            # Count both checks as a single drift per row.
            $rowDrifted = $false
            $commits = Get-UpstreamLog $r.Pin $r.Upstream
            if ($commits.Count -gt 0) {
                $rowDrifted = $true
                Write-Report "  FAIL: $($r.Rgx): upstream has moved since $($r.Pin) ($($commits.Count) commit(s)):" 'Red'
                foreach ($c in $commits) { Write-Report "    $c" 'Red' }
                $files = Get-UpstreamChangedFiles $r.Pin $r.Upstream
                if ($files.Count -gt 0) {
                    Write-Report "    changed files:" 'Red'
                    foreach ($f in $files) { Write-Report "      $f" 'Red' }
                }
            }
            # Verify local copy matches upstream at the pin byte for byte.
            $problems = Get-TreeProblems $r.Upstream $r.Rgx $r.Pin $excluded $patchPaths
            if ($problems) {
                $rowDrifted = $true
                Write-Report "  FAIL: $($r.Rgx): the copy does not match upstream's tree at $($r.Pin):" 'Red'
                foreach ($p in $problems) { Write-Report "    $p" 'Red' }
            }
            if ($rowDrifted) { $drifted++ }
        }
        'patch' {
            $verdict = Test-PatchRow $r.Rgx $r.Upstream $r.Pin
            if ($verdict -ne 'ok') {
                $drifted++
                switch ($verdict) {
                    'no-upstream-file' { Write-Report "  FAIL: $($r.Rgx): upstream has no $($r.Upstream)" 'Red' }
                    'no-copy'         { Write-Report "  FAIL: $($r.Rgx): the patched file $($r.Upstream) is not in the index (the gate reads the index, not the working tree)" 'Red' }
                    'not-in-index'    { Write-Report "  FAIL: $($r.Rgx): the patch is not in the index (the gate reads the index, not the working tree)" 'Red' }
                    'does-not-apply'  { Write-Report "  FAIL: $($r.Rgx): the patch no longer applies to upstream's current content of $($r.Upstream)" 'Red' }
                    'mismatch'        { Write-Report "  FAIL: $($r.Rgx): the copy does not match upstream's current content plus the patch" 'Red' }
                }
            }
        }
        default {
            $drifted++
            Write-Report "  FAIL: $($r.Rgx): unknown kind `"$($r.Kind)`"" 'Red'
        }
    }
}

if ($unpinnedRows.Count -gt 0) {
    Write-Report "  $($unpinnedRows.Count) row(s) have no recorded sync point:" 'Yellow'
    foreach ($u in $unpinnedRows) { Write-Report "    - $u" 'Yellow' }
    Write-Report "    pin one with: scripts/sync-rgx-upstream.sh --upstream <path>" 'Yellow'
}

Write-Report "" ''
if ($unpinned -gt 0 -or $drifted -gt 0) {
    $n = $drifted + $unpinned
    Write-Report "vendored drift: $n outstanding ($drifted drifted, $unpinned unpinned); $checked of $total row(s) checked" 'Red'
    exit 1
}
Write-Report "ok: $total row(s) checked, no drift" 'Green'
exit 0
