# Resolve the release version from docs/release-<base>[.<fix>].md.
# Manifests hold 3 components; an optional 4th fix number lives only in the
# release page filename. Returns <base> if present, else the highest <base>.<n>.
#
#     Get-RgyReleaseVersion $root $base
#
# Shell twin: version.sh. Running directly prints the repo version.

function Get-RgyReleaseVersion([string]$root, [string]$base) {
    $three = Join-Path (Join-Path $root "docs") "release-$base.md"
    if (Test-Path $three -PathType Leaf) {
        return $base
    }
    $best = $null
    $docs = Join-Path $root "docs"
    if (Test-Path $docs -PathType Container) {
        foreach ($page in (Get-ChildItem $docs -File -Filter "release-$base.*.md")) {
            $fix = $page.Name.Substring("release-$base.".Length)
            $fix = $fix.Substring(0, $fix.Length - 3)
            if ($fix -notmatch '^[0-9]+$') { continue }
            if ($null -eq $best -or [int]$fix -gt [int]$best) { $best = $fix }
        }
    }
    if ($null -ne $best) {
        return "$base.$best"
    }
    [Console]::Error.WriteLine("the tree carries no page for ${base}: neither docs/release-${base}.md nor docs/release-${base}.<n>.md")
    return $null
}

# When invoked directly (not dot-sourced), print this repo's release version.
if ($MyInvocation.InvocationName -ne ".") {
    $here = $PSScriptRoot
    $root = Split-Path (Split-Path $here -Parent) -Parent
    $manifest = Join-Path $root "bins/searchctl/Cargo.toml"
    $base = ""
    if (Test-Path $manifest -PathType Leaf) {
        $m = Select-String -Path $manifest -Pattern '^version = "([^"]+)"' | Select-Object -First 1
        if ($m) { $base = $m.Matches.Groups[1].Value }
    }
    if (-not $base) {
        [Console]::Error.WriteLine("no version in bins/searchctl/Cargo.toml")
        exit 1
    }
    $version = Get-RgyReleaseVersion $root $base
    if (-not $version) { exit 1 }
    # Write to the pipeline so callers using `&` capture the output.
    Write-Output $version
}
