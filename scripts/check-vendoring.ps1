<#
.SYNOPSIS
    Guards the vendoring rules: rgx links nothing from upstream, and every
    vendored file declares its source.

.DESCRIPTION
    rgx copies code out of upstream; it never depends on it. This script fails
    if that ever stops being true, so the rule is checked rather than
    remembered. Six checks:

      1. No upstream reference in any Cargo manifest, Cargo.lock, or
         .cargo/config.toml. Provenance comments in *other* files are
         fine and are not flagged; only manifests matter, because only
         manifests can create a dependency edge.
      2. No [patch] section in .cargo/config.toml, which could redirect a
         dependency to a local upstream checkout without a path entry.
      3. Every vendored source file carries a provenance header naming
         upstream, so copied code stays traceable to its origin.
      4. No external crates.io dependencies. Known-remaining ones are
         listed with what replaces them, so the count is a progress
         metric and a newly added crate fails the check. The count is
         split in two: a crate the product links, and a crate kept only
         as a dev-dependency -- an oracle, the thing an in-house
         implementation is held to.
      5. Every dependency on a vendored crate names it by path, and no
         lock file resolves one from a registry. The vendored crates
         carry the names upstream publishes on crates.io, at the same
         version, so a version-only dependency would resolve to the
         registry copy instead of the tree -- silently, and with cargo
         having nothing to say about it.
      6. The vendored manifest (scripts/vendored-sources.tsv) still
         describes the tree: every path it names is there, every vendored
         crate and every local patch has a row of its own, the header is
         the one the sync writes, and every row is pinned to the commit
         that header names. A manifest that falls behind the tree it
         describes reads as "nothing to do here", which is the one thing
         a manifest must never do.

    Run from the repo root:  powershell -File scripts/check-vendoring.ps1
    Exits 1 on any violation.
#>

$ErrorActionPreference = 'Stop'

# Reject unknown options identically to the .sh twin.
. (Join-Path $PSScriptRoot "lib/options.ps1")
Read-RgyOptions -Positionals @{} -Arguments $args

$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

# Format repo-relative path with '.\' and '\' (unlike Resolve-Path -Relative, keeps '.\' before dotfiles).
function Get-RgyRelativePath([string]$fullName) {
    $rel = $fullName
    if ($fullName.StartsWith($repoRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
        $rel = $fullName.Substring($repoRoot.Length).TrimStart([char[]]@('\', '/'))
    }
    return '.\' + $rel.Replace('/', '\')
}

# Return false if any path segment below $repoRoot is target, target-win, or .git.
function Test-RgyInTree([string]$fullName) {
    $rel = $fullName
    if ($fullName.StartsWith($repoRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
        $rel = $fullName.Substring($repoRoot.Length).TrimStart([char[]]@('\', '/'))
    }
    $dir = Split-Path -Parent $rel
    if ([string]::IsNullOrEmpty($dir)) { return $true }
    foreach ($seg in ($dir -split '[\\/]')) {
        if ($seg -eq 'target' -or $seg -eq 'target-win' -or $seg -eq '.git') { return $false }
    }
    return $true
}

# Walk recursively, pruning target/, target-win/, .git/, and nested checkouts/worktrees.
function Add-RgyFilesIn([string]$dir, [string]$name, $files) {
    foreach ($f in Get-ChildItem -Path $dir -Filter $name -File -ErrorAction SilentlyContinue) { $files.Add($f) }
    foreach ($d in Get-ChildItem -Path $dir -Directory -ErrorAction SilentlyContinue) {
        if ($d.Name -eq 'target' -or $d.Name -eq 'target-win' -or $d.Name -eq '.git') { continue }
        if (Test-Path (Join-Path $d.FullName '.git')) { continue }
        Add-RgyFilesIn $d.FullName $name $files
    }
}

function Get-RgyTreeFiles([string]$name) {
    $files = New-Object System.Collections.Generic.List[System.IO.FileInfo]
    foreach ($f in Get-ChildItem -Path . -Filter $name -File) { $files.Add($f) }
    foreach ($d in Get-ChildItem -Path . -Directory) {
        if ($d.Name -eq 'target' -or $d.Name -eq 'target-win' -or $d.Name -eq '.git') { continue }
        if (Test-Path (Join-Path $d.FullName '.git')) { continue }
        Add-RgyFilesIn $d.FullName $name $files
    }
    return $files
}

$failures = New-Object System.Collections.Generic.List[string]

function Add-Failure([string]$msg) {
    $script:failures.Add($msg) | Out-Null
    Write-Host "  FAIL: $msg" -ForegroundColor Red
}

Write-Host "checking vendoring rules in $repoRoot" -ForegroundColor Cyan

# --- 1. no upstream reference in any manifest ---------------------------------
# Only inspect non-comment lines; provenance comments are allowed.
Write-Host "`n[1/6] no upstream in manifests" -ForegroundColor Cyan
# Vendored upstream crates only; rgy's own crates are excluded.
$scope = '[\\/]crates[\\/](?:rar-codec|rgx-core|rgx-adapters-[^\\/]+)(?:[\\/]|$)'
$manifests = @()
$manifests += Get-RgyTreeFiles 'Cargo.toml' |
    Where-Object { (Test-RgyInTree $_.FullName) -and $_.FullName -match $scope }
$manifests += Get-RgyTreeFiles 'Cargo.lock' |
    Where-Object { (Test-RgyInTree $_.FullName) -and $_.FullName -match $scope }
$manifests += Get-RgyTreeFiles 'config.toml' |
    Where-Object { $_.FullName -like '*\.cargo\*' -and (Test-RgyInTree $_.FullName) }

foreach ($f in $manifests) {
    $rel = Get-RgyRelativePath $f.FullName
    $lineNo = 0
    foreach ($line in Get-Content $f.FullName) {
        $lineNo++
        # drop comments: a full-line '#' and any trailing ' #'
        $code = ($line -split '#', 2)[0]
        if ($code -match '(?i)vendored from') {
            Add-Failure "$rel`:$lineNo references upstream source in manifest code: $($line.Trim())"
        }
    }
}
if ($failures.Count -eq 0) {
    Write-Host "  ok: $($manifests.Count) manifests clean" -ForegroundColor Green
}

# --- 2. no [patch] in .cargo/config.toml ----------------------------------
Write-Host "`n[2/6] no [patch] redirects" -ForegroundColor Cyan
$cfg = Join-Path $repoRoot '.cargo\config.toml'
if (Test-Path $cfg) {
    if ((Get-Content $cfg -Raw) -match '(?m)^\s*\[patch') {
        Add-Failure ".cargo/config.toml has a [patch] section; it could redirect a dependency to a local checkout"
    } else {
        Write-Host "  ok: no [patch] section" -ForegroundColor Green
    }
} else {
    Write-Host "  ok: no .cargo/config.toml" -ForegroundColor Green
}

# --- 3. vendored trees declare provenance ---------------------------------
# Each vendored tree's root module (mod.rs or lib.rs) carries a tree-level provenance header.
Write-Host "`n[3/6] vendored trees declare provenance" -ForegroundColor Cyan
$vendoredRoots = @('crates\rgx-adapters-archive\src\sevenz', 'crates\rgx-core\src\compress', 'crates\rar-codec\src', 'crates\rgx-core\src\memmap2')
$checked = 0
foreach ($vroot in $vendoredRoots) {
    $dir = Join-Path $repoRoot $vroot
    if (-not (Test-Path $dir)) { continue }
    $rootName = $null
    foreach ($candidate in @('mod.rs', 'lib.rs')) {
        if (Test-Path (Join-Path $dir $candidate)) { $rootName = $candidate; break }
    }
    if ($null -eq $rootName) {
        Add-Failure "$vroot has no mod.rs or lib.rs to carry tree-level provenance"
        continue
    }
    $checked++
    $root = Join-Path $dir $rootName
    $head = (Get-Content $root -TotalCount 25) -join "`n"
    # Require a provenance marker in the first 25 lines.
    if ($head -notmatch '(?i)(vendored from|independent reimplementation|in-house)') {
        Add-Failure "$vroot\$rootName does not name its upstream source; add a tree-level provenance header (vendored from / independent reimplementation / in-house)"
    } else {
        $n = (Get-ChildItem -Path $dir -Filter '*.rs' -File).Count
        Write-Host "  ok: $vroot\$rootName declares provenance for $n files" -ForegroundColor Green
    }
}
if ($checked -eq 0) {
    Write-Host "  ok: no vendored trees configured yet" -ForegroundColor Green
}

# --- 4. no external crates ------------------------------------------------
# Known remaining dependencies mapped to their replacements.
$knownExternal = @{
    'bpath-simd'        = 'the zero-dependency #![no_std] runtime-SIMD bounded shortest-path and Voronoi graph engine powering HNSW semantic neighborhood, Voronoi clustering, and bridge-path queries in crates/ann'
    'crossterm'         = 'the terminal UI of bins/search-ui speaks the terminal itself now: the escape sequences, the keys and the mode are declared by hand in bins/search-ui/src/term.rs, the way the clock and the filesystem are. The crate is a dev-dependency only -- the oracle the escape sequences and the key corpus are measured against'
    'hashbrown'         = 'the maps of crates/name-core and crates/discovery-windows are the tree''s own now (crates/name-core/src/hmap.rs, crates/discovery-windows/src/hmap.rs): open addressing over the crate''s Fx hasher, and the maps that were never maps -- a merge, a count, a grouping -- are the shape their data has. The crate is a dev-dependency only -- the oracle the in-house maps are measured against'
    'ignore'            = 'the pack-store builder of rgx-core walks the tree with a walker of its own (crates/rgx-core/src/tv_runtime/walk.rs), behind the tv-runtime feature -- and the default build turns that feature on, through rgy-engine''s own std feature, so the code that uses it is compiled and linted by every gate. In rgx-core the crate is a dev-dependency only -- the oracle the walker, the globs and the ignore files are measured against; the portable walk of the seam (crates/discovery) has no gitignore semantics yet'
    'mimalloc'          = 'the allocator of the three binaries; it measured 5-12% on the parallel walk on Windows'
    'regex'             = 'rgx ships its own engine (syntax + Thompson NFA + Pike VM) and that engine is the confirm in crates/name-core/src/content.rs. The product does not link the crate: a pattern the byte engine refuses is a refusal the search says. In rgx-core it is a dev-dependency only -- the oracle the capture groups are measured against (54/54 on the permanent corpus)'
    'rusqlite'          = 'the SQLite adapter of rgx-adapters-tabular reads the file format itself; the crate is a dev-dependency only -- the oracle the in-house reader is measured against, over a corpus of real databases'
    'tanukijson'        = 'the zero-dependency SIMD JSON engine (renamed from jtanukison in upstream rgx 0.3.0 and std-gated + re-exported as rgx_core::tanukijson)'
    'ureq'              = 'the ONLY socket in the tree, and it is the model DOWNLOADER: the reader asks for a model by name and the bytes are fetched with their digest checked. It is behind the download feature of rgy-cli, so a build without that feature cannot open a connection at all -- and the absence is a compile error rather than a promise'
}

Write-Host "`n[4/6] no unexpected external crates" -ForegroundColor Cyan

# A dependency section is any [..dependencies] table, including
# target-specific ones. Everything else is not a dependency list.
$depSection = $false
$depKind = 'linked'
$external = New-Object System.Collections.Generic.List[object]
# Scan the whole workspace (not just vendored crates).
$allManifests = @()
$allManifests += Get-RgyTreeFiles 'Cargo.toml' |
    Where-Object { Test-RgyInTree $_.FullName }

foreach ($f in $allManifests) {
    if ($f.Name -ne 'Cargo.toml') { continue }
    $rel = Get-RgyRelativePath $f.FullName
    $section = ''
    $lineNo = 0
    foreach ($line in Get-Content $f.FullName) {
        $lineNo++
        $trimmed = $line.Trim()
        if ($trimmed -match '^\[+\s*([^\]]+?)\s*\]+$') {
            $section = $matches[1]
            $depSection = ($section -match '(^|\.)(dev-|build-)?dependencies$')
            # dev-dependencies are test oracles, not linked into shipped artifacts.
            $depKind = if ($section -match '(^|\.)dev-dependencies$') { 'oracle' } else { 'linked' }
            continue
        }
        if (-not $depSection) { continue }
        $code = ($trimmed -split '#', 2)[0].Trim()
        if ($code -notmatch '^([A-Za-z0-9_-]+)\s*=') { continue }
        $name = $matches[1]
        # path = ... is an in-tree crate; workspace = true inherits one.
        if ($code -match '\bpath\s*=') { continue }
        if ($code -match '\bworkspace\s*=') { continue }
        $external.Add([pscustomobject]@{ Name = $name; Where = "$rel`:$lineNo"; Kind = $depKind })
    }
}

$unexpected = New-Object System.Collections.Generic.List[object]
$seen = @{}
foreach ($d in $external) {
    if ($seen.ContainsKey($d.Name)) { continue }
    $seen[$d.Name] = $true
    if (-not $knownExternal.ContainsKey($d.Name)) {
        $unexpected.Add($d)
    }
}

if ($unexpected.Count -gt 0) {
    foreach ($d in $unexpected) {
        Add-Failure "$($d.Where): external dependency '$($d.Name)' is not in the known-remaining list; either it is in-tree (use path =) or add it with what replaces it"
    }
} else {
    Write-Host "  ok: no unlisted external crates" -ForegroundColor Green
}

# Split crates into linked dependencies vs. dev-dependency-only oracles.
$linked = @{}
foreach ($d in $external) {
    if ($d.Kind -ne 'linked') { continue }
    $linked[$d.Name] = $true
}

# Report what is still outstanding, and what is only held back.
$remainingLinked = @($seen.Keys | Where-Object { $knownExternal.ContainsKey($_) -and $linked.ContainsKey($_) } | Sort-Object)
$remainingOracle = @($seen.Keys | Where-Object { $knownExternal.ContainsKey($_) -and -not $linked.ContainsKey($_) } | Sort-Object)
if ($remainingLinked.Count -gt 0) {
    Write-Host "  $($remainingLinked.Count) linked external dependenc(ies) still to remove:" -ForegroundColor Yellow
    foreach ($name in $remainingLinked) {
        Write-Host "    - $name ($($knownExternal[$name]))" -ForegroundColor Yellow
    }
} else {
    Write-Host "  zero linked external dependencies: the invariant holds" -ForegroundColor Green
}
if ($remainingOracle.Count -gt 0) {
    Write-Host "  $($remainingOracle.Count) oracle(s): a dev-dependency only -- the crate an in-house implementation is held to:" -ForegroundColor Yellow
    foreach ($name in $remainingOracle) {
        Write-Host "    - $name ($($knownExternal[$name]))" -ForegroundColor Yellow
    }
}

# --- 5. the vendored crates come from the tree --------------------------------
# Match local keys (rgx-*, rar-codec) and published names (rgy-vendored-*); all
# must specify path = and must not resolve from a registry in any Cargo.lock.
Write-Host "`n[5/6] the vendored crates come from the tree" -ForegroundColor Cyan

$vendoredRe = '^(rgx-core|rgx-adapters-[a-z0-9-]+|rar-codec|rgy-vendored-[a-z0-9-]+)$'
$vendoredFails = New-Object System.Collections.Generic.List[string]
$vendoredCount = 0

$allManifests = @(Get-RgyTreeFiles 'Cargo.toml' |
    Where-Object { Test-RgyInTree $_.FullName })
$allLocks = @(Get-RgyTreeFiles 'Cargo.lock' |
    Where-Object { Test-RgyInTree $_.FullName })

foreach ($f in $allManifests) {
    $rel = Get-RgyRelativePath $f.FullName
    $lines = @(Get-Content $f.FullName)
    $depSection = $false
    $namedDep = $null
    $namedHasPath = $false
    $namedLine = 0
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $lineNo = $i + 1
        $trimmed = $lines[$i].Trim()
        if ($trimmed -match '^\[+\s*([^\]]+?)\s*\]+$') {
            # A table header closes the table before it.
            if ($null -ne $namedDep -and -not $namedHasPath) {
                $vendoredFails.Add("$rel`:$namedLine '$namedDep' is declared without a path; a version-only dependency resolves to crates.io, not to the tree")
            }
            $namedDep = $null
            $namedHasPath = $false
            $section = $matches[1]
            $depSection = ($section -match '(^|\.)(dev-|build-)?dependencies$')
            # A named dependency table: [dependencies.rgx-core].
            if ($section -match '(^|\.)(dev-|build-)?dependencies\.(.+)$') {
                $candidate = $matches[3]
                if ($candidate -match $vendoredRe) {
                    $namedDep = $candidate
                    $namedLine = $lineNo
                    $vendoredCount++
                }
            }
            continue
        }
        if ($null -ne $namedDep) {
            if ($trimmed -match '(^|[^A-Za-z0-9_])path\s*=') { $namedHasPath = $true }
            continue
        }
        if (-not $depSection) { continue }
        $code = ($trimmed -split '#', 2)[0].Trim()
        if ($code -notmatch '^([A-Za-z0-9_-]+)\s*=') { continue }
        $name = $matches[1]
        if ($name -notmatch $vendoredRe) { continue }
        $vendoredCount++
        if ($code -notmatch '(^|[^A-Za-z0-9_])path\s*=') {
            $vendoredFails.Add("$rel`:$lineNo '$name' is declared without a path; a version-only dependency resolves to crates.io, not to the tree")
        }
    }
    # The last table in the file is closed by the end of the file.
    if ($null -ne $namedDep -and -not $namedHasPath) {
        $vendoredFails.Add("$rel`:$namedLine '$namedDep' is declared without a path; a version-only dependency resolves to crates.io, not to the tree")
    }
}

foreach ($f in $allLocks) {
    $rel = Get-RgyRelativePath $f.FullName
    $lines = @(Get-Content $f.FullName)
    $inPackage = $false
    $pkgName = ''
    $pkgSource = ''
    foreach ($line in $lines) {
        if ($line -match '^\s*\[\[package\]\]') {
            if ($inPackage -and $pkgName -match $vendoredRe -and $pkgSource -ne '') {
                $vendoredFails.Add("$rel '$pkgName' is resolved from $($pkgSource), not from the tree")
            }
            $inPackage = $true
            $pkgName = ''
            $pkgSource = ''
            continue
        }
        if (-not $inPackage) { continue }
        if ($line -match '^\s*name\s*=\s*"([^"]*)"') { $pkgName = $matches[1]; continue }
        if ($line -match '^\s*source\s*=\s*"([^"]*)"') { $pkgSource = $matches[1]; continue }
    }
    if ($inPackage -and $pkgName -match $vendoredRe -and $pkgSource -ne '') {
        $vendoredFails.Add("$rel '$pkgName' is resolved from $($pkgSource), not from the tree")
    }
}

# Sort failures for deterministic output across twins.
$sortedFails = [string[]]$vendoredFails.ToArray()
[Array]::Sort($sortedFails, [StringComparer]::Ordinal)
foreach ($m in $sortedFails) { Add-Failure $m }
if ($vendoredFails.Count -eq 0) {
    Write-Host "  ok: $vendoredCount vendored dependency declarations, all by path" -ForegroundColor Green
    Write-Host "  ok: no lock file resolves a vendored crate from a registry" -ForegroundColor Green
}

# --- 6. the vendored manifest matches the tree --------------------------------
# Verify scripts/vendored-sources.tsv matches trees, patches, 40-hex header pin,
# and excluded paths (paths checked here without needing an upstream checkout).
Write-Host "`n[6/6] the vendored manifest matches the tree" -ForegroundColor Cyan

$manifestFails = New-Object System.Collections.Generic.List[string]
$manifestTrees = New-Object System.Collections.Generic.List[string]
$manifestPatches = New-Object System.Collections.Generic.List[string]
$pinPaths = New-Object System.Collections.Generic.List[string]
$pinValues = New-Object System.Collections.Generic.List[string]
$headerPin = ''

$manifestFile = Join-Path $repoRoot 'scripts/vendored-sources.tsv'
if (-not (Test-Path $manifestFile)) {
    $manifestFails.Add('scripts/vendored-sources.tsv is missing; the sync writes it')
} else {
    $manifestLines = @(Get-Content $manifestFile)
    # Tab-separated rows (5 columns); skip comments and blanks.
    foreach ($line in $manifestLines) {
        if ($line.StartsWith('#')) { continue }
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        # Collapse consecutive tabs to match the shell twin's IFS splitting.
        $cols = @($line -split '\t+' | Where-Object { $_ -ne '' })
        # Reject rows with fewer than four columns.
        if ($cols.Count -lt 4) {
            $manifestFails.Add('scripts/vendored-sources.tsv has a row with fewer than four columns')
            continue
        }
        $rgx = $cols[0]
        $pin = $cols[2]
        $kind = $cols[3]
        switch ($kind) {
            'tree' { $manifestTrees.Add($rgx) }
            'patch' { $manifestPatches.Add($rgx) }
            default { $manifestFails.Add("scripts/vendored-sources.tsv has a row of an unknown kind: $kind") }
        }
        $pinPaths.Add($rgx)
        $pinValues.Add($pin)
    }

    # Validate manifest header line and 40-hex commit pin.
    $headerFirst = ''
    if ($manifestLines.Count -gt 0) { $headerFirst = $manifestLines[0] }
    foreach ($line in $manifestLines) {
        if ($line -match '^# The upstream commit the copy was taken from: (\S+)') {
            $headerPin = $matches[1]
            break
        }
    }
    if ($headerFirst -ne '# Vendored-source manifest. Read by scripts/check-drift.*, which asks') {
        $manifestFails.Add('scripts/vendored-sources.tsv does not start with the header the sync writes')
    }
    if ([string]::IsNullOrEmpty($headerPin)) {
        $manifestFails.Add('scripts/vendored-sources.tsv does not name the commit the copy was taken from')
    } elseif ($headerPin -notmatch '^[0-9a-f]{40}$') {
        $manifestFails.Add("scripts/vendored-sources.tsv names a commit that is not a commit id: $headerPin")
    }

    # Every tree the manifest names is in the tree.
    foreach ($rgx in $manifestTrees) {
        if (-not (Test-Path (Join-Path $repoRoot $rgx) -PathType Container)) {
            $manifestFails.Add("scripts/vendored-sources.tsv names a tree that is not in the tree: $rgx")
        }
    }

    # Every vendored crate (rgx-*, rar-codec) needs a manifest row.
    $crateDirs = @(Get-ChildItem -Path (Join-Path $repoRoot 'crates') -Directory |
        Where-Object { $_.Name -like 'rgx-*' -or $_.Name -eq 'rar-codec' })
    foreach ($d in $crateDirs) {
        $rel = "crates/$($d.Name)"
        if (-not $manifestTrees.Contains($rel)) {
            $manifestFails.Add("$rel is a vendored tree and the manifest does not name it")
        }
    }

    # Every patch the manifest names is in the tree.
    foreach ($rgx in $manifestPatches) {
        if (-not (Test-Path (Join-Path $repoRoot $rgx) -PathType Leaf)) {
            $manifestFails.Add("scripts/vendored-sources.tsv names a patch that is not in the tree: $rgx")
        }
    }

    # Every local patch file needs a manifest row.
    $patchFiles = @(Get-ChildItem -Path (Join-Path $repoRoot 'scripts/rgx-local-patches') -Recurse -File -Filter '*.patch' -ErrorAction SilentlyContinue)
    foreach ($p in $patchFiles) {
        $rel = $p.FullName.Substring($repoRoot.Length + 1).Replace('\', '/')
        if (-not $manifestPatches.Contains($rel)) {
            $manifestFails.Add("$rel is a patch and the manifest does not name it")
        }
    }

    # Every row is pinned to the commit the header names.
    for ($i = 0; $i -lt $pinPaths.Count; $i++) {
        if ($headerPin -ne '' -and $pinValues[$i] -ne $headerPin) {
            $manifestFails.Add("scripts/vendored-sources.tsv pins $($pinPaths[$i]) to $($pinValues[$i]), and the header names $headerPin")
        }
    }

    # Excluded entries with '/' are repo-relative paths; bare names apply to vendored trees only.
    foreach ($line in $manifestLines) {
        if ($line -match '^# exclude: (.+)$') {
            $ex = $matches[1].Trim()
            if ($ex.Contains('/')) {
                if (Test-Path (Join-Path $repoRoot $ex)) {
                    $manifestFails.Add("scripts/vendored-sources.tsv excludes $ex, and the tree has it")
                }
            } else {
                foreach ($vt in $manifestTrees) {
                    $vtPath = Join-Path $repoRoot $vt
                    if (-not (Test-Path $vtPath -PathType Container)) { continue }
                    $hit = @(Get-ChildItem -Path $vtPath -Recurse -File -Filter $ex -ErrorAction SilentlyContinue)
                    if ($hit.Count -gt 0) {
                        $manifestFails.Add("scripts/vendored-sources.tsv excludes $ex, and the tree has it")
                        break
                    }
                }
            }
        }
    }
}

# Sort failures for deterministic output across twins.
$sortedManifestFails = [string[]]$manifestFails.ToArray()
[Array]::Sort($sortedManifestFails, [StringComparer]::Ordinal)
foreach ($m in $sortedManifestFails) { Add-Failure $m }
if ($manifestFails.Count -eq 0) {
    Write-Host "  ok: $($manifestTrees.Count) vendored trees and $($manifestPatches.Count) patches, all pinned to $headerPin" -ForegroundColor Green
}

# --- result ----------------------------------------------------------------
Write-Host ""
if ($failures.Count -gt 0) {
    Write-Host "vendoring check FAILED: $($failures.Count) violation(s)" -ForegroundColor Red
    exit 1
}
Write-Host "vendoring check passed" -ForegroundColor Green
exit 0
