# test-publish-release.ps1 -- regression checks for publish-release.ps1 body
# escaping and release-page asset matching (Windows twin of test-publish-release.sh).
#
# Usage:
#   pwsh -File scripts/test-publish-release.ps1
#
# Extracts helpers directly from scripts/publish-release.ps1 so copies cannot
# drift. Exits 0 if all 6 checks pass, 1 otherwise.
$ErrorActionPreference = "Stop"
if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$here = $PSScriptRoot
$publish = Join-Path $here "publish-release.ps1"

# Reject unknown arguments with the shared options helper (exit 2).
. (Join-Path $here "lib/options.ps1")
Read-RgyOptions -Switches @{} -Values @{} -Positionals @{} -Arguments $args

function Stop-WithFailure([string]$message) {
    # Match the shell twin's message and stderr stream byte-for-byte.
    [Console]::Error.Write("test-publish-release: FAILED: $message`n")
    exit 1
}

$work = Join-Path ([IO.Path]::GetTempPath()) ("rgy-test-publish-release-" + [guid]::NewGuid().ToString("N"))

try {
    New-Item -ItemType Directory -Force -Path $work | Out-Null

    [Console]::Out.Write("test-publish-release: the escaping of the release body`n")

    # Sample release body containing quotes, backslashes, and newlines.
    $body = @'
Whole-filesystem name search and content search in one stack.

**Which file?** -- asked over the whole filesystem, then **what is inside it?** in the same query.

    searchctl --root ~ "invoice ext:pdf"
    searchctl --root ~ "invoice grep:tesla"

The release carries four binaries: ``searchctl`` (the command-line tool),
``searchd`` (the daemon: JSON lines over stdio, a pipe or a unix socket),
``rgy-autostart`` (put the daemon in place at login) and ``rgxy`` (the
launcher over the daemon: a floating window where there is a desktop, the
terminal where there is not).

A Windows path is a backslash too: C:\Users\rgy\searchctl.exe

**Assets**
- ``rgy-v0.1.2-x86_64-linux.tar.gz``
- ``SHA256SUMS``

Apache-2.0.
'@
    # Normalize CRLF checkouts to LF so the body matches the shell twin.
    $body = $body -replace "`r`n", "`n"

    # Extract helpers directly from publish-release.ps1 via the PowerShell AST.
    $tokens = $null
    $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($publish, [ref]$tokens, [ref]$parseErrors)
    if ($parseErrors.Count -gt 0) {
        Stop-WithFailure "scripts/publish-release.ps1 does not parse"
    }
    $escapeHelper = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
            $node.Name -eq "ConvertTo-JsonString"
    }, $true)
    if (-not $escapeHelper) {
        Stop-WithFailure "the escaping helper was not found in scripts/publish-release.ps1"
    }
    $checkHelper = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
            $node.Name -eq "Test-JsonText"
    }, $true)
    if (-not $checkHelper) {
        Stop-WithFailure "the check the publish script uses was not found in scripts/publish-release.ps1"
    }
    Invoke-Expression $escapeHelper.Extent.Text
    Invoke-Expression $checkHelper.Extent.Text
    . (Join-Path $here "lib/digest.ps1")

    $escaped = ConvertTo-JsonString $body

    # 1. Escaped body parses as valid JSON under both ConvertFrom-Json and Test-JsonText.
    $json = '"' + $escaped + '"'
    try {
        $null = $json | ConvertFrom-Json
    } catch {
        Stop-WithFailure "the escaped body is not valid JSON"
    }
    if (-not (Test-JsonText $json)) {
        Stop-WithFailure "the escaped body is not valid JSON"
    }
    [Console]::Out.Write("ok: the escaped body is valid JSON`n")

    # 2. the parsed body is the body that went in.
    $parsed = $json | ConvertFrom-Json
    if ($parsed -cne $body) {
        Stop-WithFailure "the parsed body is not the body that went in"
    }
    [Console]::Out.Write("ok: the parsed body is the body that went in`n")

    # 3. Output bytes match the reference SHA-256 shared with the bash twin.
    $escapedPath = Join-Path $work "escaped.json"
    [IO.File]::WriteAllText($escapedPath, $escaped, (New-Object Text.UTF8Encoding $false))
    $digest = Get-RgySha256 $escapedPath
    if ($digest -cne "ca28e40ba5921cc6f7d59454651c69f88bf50ea55ae5894c3a05e7c1165e948f") {
        Stop-WithFailure "the escaped body is not the bytes the twin produces"
    }
    [Console]::Out.Write("ok: the escaped body is the bytes the twin produces`n")

    # 4. Regression check: first-line-only escaping must be rejected.
    $lines = $body -split "`n"
    $old = (ConvertTo-JsonString $lines[0]) + "`n" + ($lines[1..($lines.Count - 1)] -join "`n")
    if (Test-JsonText ('"' + $old + '"')) {
        Stop-WithFailure "the old escaping was not refused by the check"
    }
    $accepted = $false
    try {
        $null = ('"' + $old + '"') | ConvertFrom-Json
        $accepted = $true
    } catch {
        $accepted = $false
    }
    if ($accepted) {
        Stop-WithFailure "the old escaping was not refused by the check"
    }
    [Console]::Out.Write("ok: the old escaping is refused by the check`n")

    # 5. Publish mode requires exact equality between page and release assets.
    #    Helpers are extracted from publish-release.ps1 via AST.
    $namesHelper = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
            $node.Name -eq "Join-Names"
    }, $true)
    if (-not $namesHelper) {
        Stop-WithFailure "the helper the assets check uses was not found in scripts/publish-release.ps1"
    }
    $assetsHelper = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
            $node.Name -eq "Get-ReleaseAssetsRefusal"
    }, $true)
    if (-not $assetsHelper) {
        Stop-WithFailure "the assets check was not found in scripts/publish-release.ps1"
    }
    Invoke-Expression $namesHelper.Extent.Text
    Invoke-Expression $assetsHelper.Extent.Text

    $publishRefusal = Get-ReleaseAssetsRefusal "publish" "docs/release-0.1.2.md" "rgy-v0.1.2-x86_64-linux.tar.gz" "rgy-v0.1.2-avx2-windows.zip"
    $publishExpected = "the release page does not match the assets of this release: the page names [rgy-v0.1.2-x86_64-linux.tar.gz] the release does not carry, and the release carries [rgy-v0.1.2-avx2-windows.zip] the page does not name"
    if ($publishRefusal -cne $publishExpected) {
        Stop-WithFailure "the publish mode did not refuse a page that does not match the release"
    }
    if (Get-ReleaseAssetsRefusal "publish" "docs/release-0.1.2.md" "" "") {
        Stop-WithFailure "the publish mode refused a page that matches the release"
    }
    [Console]::Out.Write("ok: the publish mode refuses a page that does not match the release`n")

    # 6. Manifests-only mode allows extra page entries, but refuses unlisted run assets.
    $rowRefusal = Get-ReleaseAssetsRefusal "manifests-only" "docs/release-0.1.2.md" "" "rgy-v0.1.2-avx2-windows.zip"
    $rowExpected = "the release page does not name the assets of this run: this run carries [rgy-v0.1.2-avx2-windows.zip] the page does not name" + "`n" +
                   "  the assets marker in docs/release-0.1.2.md names the whole release, and every archive this run carries has to be in it" + "`n" +
                   "  add the name to the marker and run this again"
    if ($rowRefusal -cne $rowExpected) {
        Stop-WithFailure "the manifests-only mode did not refuse an asset the page does not name"
    }
    if (Get-ReleaseAssetsRefusal "manifests-only" "docs/release-0.1.2.md" "rgy-v0.1.2-x86_64-windows.zip" "") {
        Stop-WithFailure "the manifests-only mode refused a page that names the other rows' assets"
    }
    [Console]::Out.Write("ok: the manifests-only mode refuses an asset the page does not name`n")

    [Console]::Out.Write("escaped body sha256: $digest`n")
    [Console]::Out.Write("test-publish-release: ok`n")
    exit 0
} finally {
    # Remove temp work directory.
    if (Test-Path $work) { Remove-Item -LiteralPath $work -Recurse -Force }
}
