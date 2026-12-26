# publish-release.ps1 -- publish an rgy release end to end (Windows twin of publish-release.sh).
#
#   pwsh -File scripts/publish-release.ps1              # full pipeline
#   pwsh -File scripts/publish-release.ps1 -SkipTests   # trust the build
#   pwsh -File scripts/publish-release.ps1 -SkipBuild   # reuse existing .dist/
#   pwsh -File scripts/publish-release.ps1 -DryRun      # show, don't touch
#   pwsh -File scripts/publish-release.ps1 -Private     # keep the GitHub mirror private
#   pwsh -File scripts/publish-release.ps1 -Commit      # commit the release data
#   pwsh -File scripts/publish-release.ps1 -WithGithub  # also publish flat mirror to GitHub
#   pwsh -File scripts/publish-release.ps1 -Variant avx2
#
# Accepts both --kebab-case and -PascalCase flags; unknown options exit non-zero.
# Requires PowerShell 7 (pwsh). Uses `git credential fill` for Forgejo and `gh` for GitHub.
# Pipeline: build -> tag + push -> Forgejo release/assets from .dist/ -> optional GitHub
# flat mirror (-WithGithub) -> winget manifests/validate -> optional -Commit.
$ErrorActionPreference = "Stop"
# Keep stderr output from native commands (git, gh) from terminating the script.
if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}
# PowerShell 5.1 mangles the stdin bytes passed to git credential fill.
if ($PSVersionTable.PSVersion.Major -lt 7) {
    Write-Error "this script needs PowerShell 7: run it with 'pwsh -File $PSCommandPath'"
    exit 1
}

# Shared option parser; unknown options fail instead of running a release.
. (Join-Path $PSScriptRoot "lib/options.ps1")
. (Join-Path $PSScriptRoot "lib/digest.ps1")
. (Join-Path $PSScriptRoot "lib/version.ps1")
$Version = ""
$SkipTests = $false
$Commit = $false
$Private = $false
$ManifestsOnly = $false
$DryRun = $false
$WithGithub = $false
# Publish existing .dist/ artifacts without rebuilding.
$SkipBuild = $false
# Empty means host triple; pass explicitly in matrix builds.
$Target = ""
# Build flavor: portable, avx2, znver4, avx512.
$Variant = "portable"
Read-RgyOptions -Switches @{ "skiptests" = "SkipTests"; "dryrun" = "DryRun";
                             "private" = "Private"; "manifestsonly" = "ManifestsOnly";
                             "commit" = "Commit"; "withgithub" = "WithGithub";
                             "skipbuild" = "SkipBuild" } `
                 -Values   @{ "version" = "Version"; "target" = "Target";
                             "variant" = "Variant" } `
                 -Positionals @{} `
                 -Arguments $args

# Case-sensitive check to match publish-release.sh.
if ($Variant -cne "portable" -and $Variant -cne "avx2" -and $Variant -cne "znver4" -and $Variant -cne "avx512") {
    # Emit LF to match the bash twin.
    [Console]::Error.Write("unknown variant: $Variant (portable, avx2, znver4, avx512)`n")
    exit 2
}

$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

function Get-ManifestVersion([string]$path) {
    $m = Select-String -Path $path -Pattern '^version = "([^"]+)"' | Select-Object -First 1
    if ($m) { return $m.Matches.Groups[1].Value }
    return ""
}

if (-not $Version) { $Version = Get-ManifestVersion "bins/searchctl/Cargo.toml" }
if (-not $Version) {
    # Write plain stderr instead of throw to match the bash twin.
    [Console]::Error.WriteLine("no version in bins/searchctl/Cargo.toml")
    exit 1
}

# Resolve optional 4th release segment from docs/release-<ver>.md.
$Version = Get-RgyReleaseVersion $root $Version
if (-not $Version) { exit 1 }
$tag = "rgy-v$Version"

# Forgejo base URL is provided via RGY_FORGEJO_URL (not hardcoded in repo).
$forgejoUrl = $env:RGY_FORGEJO_URL
if (-not $forgejoUrl) {
    [Console]::Error.WriteLine("RGY_FORGEJO_URL is not set: the forgejo that hosts the release is not in this repository")
    [Console]::Error.WriteLine("set it to the forgejo's base URL, e.g. RGY_FORGEJO_URL=http://host:3000")
    exit 1
}
$forgejoUrl = $forgejoUrl.TrimEnd("/")
$repoApi = "$forgejoUrl/api/v1/repos/danalec/rgy"
$forgejo = "$forgejoUrl/danalec/rgy"
# git credential fill expects host[:port] without scheme or path.
if ($forgejoUrl -match '^([a-zA-Z][a-zA-Z0-9+.-]*)://') { $forgejoProto = $Matches[1] } else { $forgejoProto = "http" }
$forgejoHost = ($forgejoUrl -replace '^[a-zA-Z][a-zA-Z0-9+.-]*://', '') -replace '/.*$', ''
$ghRepo = "danalec/rgy"
$gh = "https://github.com/$ghRepo"

# --- 1. build ---------------------------------------------------------------
# Pass plain args (not hashtable splatting): options.ps1 misparses `-Name:value`.
$buildArgs = @("-Version", $Version, "-Variant", $Variant)
if ($Target) { $buildArgs += @("-Target", $Target) }
if ($SkipTests) { $buildArgs += "-SkipTests" }
# Never rebuild on -DryRun or -SkipBuild; publish existing .dist/ bytes.
if ($DryRun) {
    Write-Host '[dry-run] the build was not run: the .dist is what it is'
}
elseif ($SkipBuild) {
    Write-Host 'the build was not run: the .dist is what it is'
}
else {
    # Reset $LASTEXITCODE before invoking a script: normal script exit does not
    # overwrite a stale non-zero code from a prior native command.
    $global:LASTEXITCODE = 0
    & (Join-Path $PSScriptRoot "build-release.ps1") @buildArgs
    $buildSucceeded = $?
    if ($LASTEXITCODE -ne 0 -or -not $buildSucceeded) {
        [Console]::Error.Write("the build failed`n")
        exit 1
    }
}

# Explicit asset list: SHA256SUMS first, then ordinal-sorted rgy-v$Version-*.
function Sort-ByNameOrdinal($items) {
    $list = [System.Collections.Generic.List[object]]::new()
    foreach ($item in $items) {
        $at = 0
        while ($at -lt $list.Count -and
               [System.StringComparer]::Ordinal.Compare($list[$at].Name, $item.Name) -le 0) {
            $at++
        }
        $list.Insert($at, $item)
    }
    return $list
}

# Ordinal sort matching LC_ALL=C in publish-release.sh.
function Sort-NameOrdinal([string[]]$names) {
    $list = [System.Collections.Generic.List[string]]::new()
    foreach ($name in $names) {
        $at = 0
        while ($at -lt $list.Count -and
               [System.StringComparer]::Ordinal.Compare($list[$at], $name) -le 0) {
            $at++
        }
        $list.Insert($at, $name)
    }
    return $list
}

# Join names with ", " or return "none" when empty.
function Join-Names([string[]]$names) {
    if (-not $names -or $names.Count -eq 0) { return "none" }
    return ($names -join ", ")
}
$assets = @()
$sums = Get-Item ".dist\SHA256SUMS" -ErrorAction SilentlyContinue
if ($sums) { $assets += $sums }
$assets += @(Sort-ByNameOrdinal (Get-ChildItem ".dist" -File -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -like "rgy-v$Version-*" }))
if (-not $assets) {
    [Console]::Error.WriteLine("no assets to publish: .dist/ holds nothing for $tag")
    [Console]::Error.WriteLine("run scripts/build-release.sh first")
    exit 1
}

# --- 2. the assets are what the build digested ------------------------------
# Verify every asset against .dist/SHA256SUMS before publishing.
$sumsPath = ".dist\SHA256SUMS"
if (Test-Path $sumsPath) {
    $digests = @{}
    $digestsTimes = @{}
    foreach ($line in (Get-Content $sumsPath)) {
        if ($line -match '^([0-9a-fA-F]{64})\s+(.+)$') {
            $name = $Matches[2]
            if ($digests.ContainsKey($name)) {
                $digestsTimes[$name] = $digestsTimes[$name] + 1
            } else {
                $digests[$name] = $Matches[1].ToLower()
                $digestsTimes[$name] = 1
            }
        }
    }
    foreach ($asset in $assets) {
        if ($asset.Name -eq "SHA256SUMS") { continue }
        if ($digests.ContainsKey($asset.Name) -and $digestsTimes[$asset.Name] -gt 1) {
            [Console]::Error.WriteLine("$($asset.Name) is named $($digestsTimes[$asset.Name]) times in .dist/SHA256SUMS: a digests file that names the same archive twice is a file nobody can read")
            exit 1
        }
        if (-not $digests.ContainsKey($asset.Name)) {
            [Console]::Error.WriteLine("$($asset.Name) has no digest: the build did not digest it")
            exit 1
        }
        $got = (Get-RgySha256 $asset.FullName)
        if ($digests[$asset.Name] -ne $got) {
            [Console]::Error.WriteLine("$($asset.Name) does not match the digest the build wrote")
            [Console]::Error.WriteLine("  expected $($digests[$asset.Name])")
            [Console]::Error.WriteLine("  got      $got")
            exit 1
        }
    }
}

# --- 2b. the archives carry the documents the tree has ---------------------
# Verify packed document digests in .dist/documents/<asset>.sha256 match the tree.
$docsRoot = ".dist\documents"
foreach ($asset in $assets) {
    if ($asset.Name -eq "SHA256SUMS") { continue }
    $sidecar = Join-Path $docsRoot "$($asset.Name).sha256"
    if (-not (Test-Path $sidecar)) {
        [Console]::Error.WriteLine("$($asset.Name) has no document digests: it was built by a build that did not write them")
        [Console]::Error.WriteLine("  rebuild it with scripts/build-release.ps1, and copy .dist\documents\ with it")
        exit 1
    }
    $docsCount = 0
    foreach ($row in (Get-Content $sidecar)) {
        if (-not $row) { continue }
        $parts = $row -split '\s+', 2
        $want = $parts[0].ToLower()
        $doc = $parts[1]
        $docsCount++
        $docPath = Join-Path $root $doc
        if (-not (Test-Path $docPath)) {
            [Console]::Error.WriteLine("$($asset.Name) carries a $doc that the tree does not have")
            exit 1
        }
        $got = (Get-RgySha256 $docPath)
        if ($want -ne $got) {
            [Console]::Error.WriteLine("$($asset.Name) carries a $doc that is not the tree's: the archive has $want, the tree has $got")
            exit 1
        }
    }
    # Write to stdout directly so redirection captures output matching bash.
    [Console]::Out.Write("documents: $($asset.Name) carries the tree's documents ($docsCount files)`n")
}

# Sanity-check Formula/rgy-search.rb before tagging or publishing.
$formula = "Formula\rgy-search.rb"
$macArches = @("aarch64-apple-darwin", "x86_64-apple-darwin")
if (Test-Path $formula) {
    $formulaLines = Get-Content $formula
    $urlLines = @($formulaLines | Where-Object { $_ -match '^\s*url "' })
    $shaLines = @($formulaLines | Where-Object { $_ -match '^\s*sha256 "' })
    if ($urlLines.Count -ne $shaLines.Count) {
        [Console]::Error.WriteLine("the formula carries $($urlLines.Count) url lines and $($shaLines.Count) sha256 lines: they do not pair up")
        exit 1
    }
    foreach ($arch in $macArches) {
        if (-not (Test-Path ".dist\rgy-v$Version-$arch.tar.gz")) { continue }
        $named = @($urlLines | Where-Object { $_ -match "-$([regex]::Escape($arch))\.tar\.gz" })
        if ($named.Count -eq 0) {
            [Console]::Error.WriteLine("the formula does not name ${arch}: this release publishes it and the formula would not install it")
            exit 1
        }
        if ($named.Count -gt 1) {
            [Console]::Error.WriteLine("the formula names $arch $($named.Count) times: a formula that names the same archive twice is a formula nobody can read")
            exit 1
        }
    }
}

# Ensure refs/heads/main contains HEAD (installers and docs link to main).
$mainBranch = git rev-parse --verify --quiet refs/heads/main
if (-not $ManifestsOnly -and $LASTEXITCODE -eq 0 -and $mainBranch) {
    git merge-base --is-ancestor HEAD main
    if ($LASTEXITCODE -ne 0) {
        $behind = (git rev-list --count main..HEAD).Trim()
        [Console]::Error.WriteLine("main does not carry the release commit: main is $behind commits behind HEAD")
        [Console]::Error.WriteLine("  the README, the installers and the winget manifests point at main, and they would answer with the older tree")
        [Console]::Error.WriteLine("  merge the branch into main (git merge --ff-only <branch>) and run this again")
        exit 1
    }
}

# --- 2c. the release body ----------------------------------------------------
# Read docs/release-<version>.md as LF-normalized UTF-8 without trailing newline.
# Required markers: `<!-- platform -->` and `<!-- assets: ... -->`.
$pageRelative = "docs/release-$Version.md"
$pagePath = Join-Path $root $pageRelative
if (-not (Test-Path $pagePath)) {
    [Console]::Error.WriteLine("the release page is not there: $pageRelative")
    exit 1
}
$body = [IO.File]::ReadAllText($pagePath, [Text.Encoding]::UTF8)
$body = $body -replace "`r", ""
$body = $body.TrimEnd("`n")

$platformMarkers = [regex]::Matches($body, '(?m)^<!-- platform -->$')
if ($platformMarkers.Count -ne 1) {
    [Console]::Error.WriteLine("the release page does not carry exactly one platform marker: $pageRelative")
    exit 1
}
# Kept byte-for-byte identical to publish-release.sh.
$platformSentence = "The history of this project lives here, on the Forgejo; the GitHub repository is a flat mirror of this release — one commit, no parents."
$body = $body -replace '(?m)^<!-- platform -->$', $platformSentence

$assetsMarkers = [regex]::Matches($body, '(?m)^<!-- assets: (.*) -->$')
if ($assetsMarkers.Count -ne 1) {
    [Console]::Error.WriteLine("the release page does not carry exactly one assets marker: $pageRelative")
    exit 1
}
# Compare page vs release assets; manifests-only checks only missing release entries.
# Twin of publish-release.sh:release_assets_refusal().
function Get-ReleaseAssetsRefusal([string]$mode, [string]$page, [string]$onlyPage, [string]$onlyRelease) {
    $pageNames = @()
    foreach ($name in ($onlyPage -split '\s+')) { if ($name) { $pageNames += $name } }
    $releaseNames = @()
    foreach ($name in ($onlyRelease -split '\s+')) { if ($name) { $releaseNames += $name } }
    if ($mode -eq "manifests-only") {
        if ($releaseNames.Count -eq 0) { return "" }
        return @(
            "the release page does not name the assets of this run: this run carries [$(Join-Names $releaseNames)] the page does not name",
            "  the assets marker in $page names the whole release, and every archive this run carries has to be in it",
            "  add the name to the marker and run this again"
        ) -join "`n"
    }
    if ($pageNames.Count -eq 0 -and $releaseNames.Count -eq 0) { return "" }
    return "the release page does not match the assets of this release: the page names [$(Join-Names $pageNames)] the release does not carry, and the release carries [$(Join-Names $releaseNames)] the page does not name"
}

$pageAssetText = $assetsMarkers[0].Groups[1].Value
$pageAssetNames = @(Sort-NameOrdinal @($pageAssetText -split '\s+' | Where-Object { $_ }))
$releaseAssetNames = @(Sort-NameOrdinal @($assets | ForEach-Object { $_.Name }))
$onlyPage = @($pageAssetNames | Where-Object { $releaseAssetNames -cnotcontains $_ })
$onlyRelease = @($releaseAssetNames | Where-Object { $pageAssetNames -cnotcontains $_ })
$assetsMode = "publish"
if ($ManifestsOnly) { $assetsMode = "manifests-only" }
$assetsRefusal = Get-ReleaseAssetsRefusal $assetsMode $pageRelative ($onlyPage -join " ") ($onlyRelease -join " ")
if ($assetsRefusal) {
    [Console]::Error.Write("$assetsRefusal`n")
    exit 1
}

# Manual JSON escaping and hand-built payloads keep key order/bytes identical
# to publish-release.sh:json_escape() (ConvertTo-Json reorders hashtable keys).
function ConvertTo-JsonString([string]$text) {
    $builder = New-Object Text.StringBuilder
    foreach ($ch in $text.ToCharArray()) {
        if ($ch -eq '\') { [void]$builder.Append('\\') }
        elseif ($ch -eq '"') { [void]$builder.Append('\"') }
        elseif ($ch -eq "`n") { [void]$builder.Append('\n') }
        else { [void]$builder.Append($ch) }
    }
    return $builder.ToString()
}

# Validate JSON syntax; twin of publish-release.sh:json_escape_is_valid().
function Test-JsonText([string]$json) {
    # Reject raw control chars: ConvertFrom-Json accepts them in strings, Forgejo rejects them.
    if ($json -match '[\x00-\x08\x0A-\x1F]') { return $false }
    try {
        $null = $json | ConvertFrom-Json
        return $true
    } catch {
        return $false
    }
}

# Escape and validate body before creating the tag.
$escapedBody = ConvertTo-JsonString $body
if (-not (Test-JsonText ('"' + $escapedBody + '"'))) {
    [Console]::Error.Write("the release body is not valid JSON: the escaping is broken`n")
    exit 1
}

# Print raw body SHA-256 on dry run for cross-twin comparison.
if ($DryRun) {
    $bodyFile = Join-Path ([IO.Path]::GetTempPath()) ("rgy-release-body-" + [guid]::NewGuid().ToString("N"))
    [IO.File]::WriteAllText($bodyFile, $body, (New-Object Text.UTF8Encoding $false))
    $bodyDigest = Get-RgySha256 $bodyFile
    Remove-Item -LiteralPath $bodyFile -Force
    [Console]::Out.Write("the release body: $bodyDigest`n")
}

# --- 2d. winget validate ----------------------------------------------------
# Validate .winget/ manifests before tagging (Windows-only step).
$wingetDir = Join-Path $root ".winget"
$winget = Join-Path $env:LOCALAPPDATA "Microsoft\WindowsApps\winget.exe"
if (Test-Path $winget) {
    if ($DryRun) { Write-Host "[dry-run] winget validate --manifest $wingetDir" }
    else {
        & $winget validate --manifest $wingetDir
        if ($LASTEXITCODE -ne 0) {
            [Console]::Error.WriteLine("winget validate failed")
            exit 1
        }
        Write-Host "winget validate: ok"
    }
} else {
    Write-Host "winget.exe not found, skipping validation"
}

# --- 3. tag + push ---------------------------------------------------------
$existingTag = git tag -l $tag
if ($ManifestsOnly) {
    Write-Host "[manifests-only] the tag is not created"
} elseif (-not $existingTag) {
    if ($DryRun) { Write-Host "[dry-run] git tag $tag; git push forgejo $tag" }
    else {
        git tag $tag
        git push forgejo $tag
    }
} else {
    Write-Host "tag $tag already exists"
}

# --- 4. forgejo release + assets -------------------------------------------
# Write LF bytes directly: PowerShell pipes rewrite newlines to CRLF, breaking git credential fill.
function Get-GitCredential([string]$protocol, [string]$gitHost) {
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = "git"
    $psi.Arguments = "credential fill"
    # Set WorkingDirectory explicitly: Set-Location does not update [Environment]::CurrentDirectory.
    $psi.WorkingDirectory = $root
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.UseShellExecute = $false
    $proc = [Diagnostics.Process]::Start($psi)
    $bytes = [Text.Encoding]::UTF8.GetBytes("protocol=$protocol`nhost=$gitHost`n`n")
    $proc.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
    $proc.StandardInput.Close()
    $out = $proc.StandardOutput.ReadToEnd()
    $err = $proc.StandardError.ReadToEnd()
    $proc.WaitForExit()
    if ($proc.ExitCode -ne 0) {
        Write-Error "git credential fill failed: exit=$($proc.ExitCode) $err"
        exit 1
    }
    $creds = @{}
    foreach ($line in ($out -split "`n")) {
        if ($line -match '^([^=]+)=(.*)$') { $creds[$Matches[1]] = $Matches[2] }
    }
    return $creds
}

# Fetch credentials only when calling the Forgejo API.
$auth = $null
$release = $null
if ($ManifestsOnly) {
    Write-Host "[manifests-only] the forgejo release is not touched"
} elseif ($DryRun) {
    Write-Host "[dry-run] create/patch the forgejo release $tag and upload:"
    $assets | ForEach-Object { Write-Host "    $($_.Name)" }
} else {
    $cred = Get-GitCredential $forgejoProto $forgejoHost
    $user = $cred["username"]
    $pass = $cred["password"]
    if (-not $user -or -not $pass) {
        [Console]::Error.WriteLine("no git credentials for the forgejo")
        exit 1
    }
    $auth = @{ Authorization = "Basic " + [Convert]::ToBase64String(
        [Text.Encoding]::ASCII.GetBytes("${user}:${pass}")) }
    try {
        $release = Invoke-RestMethod -Headers $auth "$repoApi/releases/tags/$tag"
        Write-Host "release exists: $forgejo/releases/tag/$tag"
    } catch {
        Write-Host "release $tag does not exist yet"
    }
}

if (-not $ManifestsOnly -and -not $DryRun) {
    if (-not $release) {
        $json = '{"tag_name":"' + $tag + '","name":"rgy v' + $Version + '","body":"' + $escapedBody + '"}'
        if (-not (Test-JsonText $json)) {
            [Console]::Error.Write("the release request is not valid JSON: the escaping is broken`n")
            exit 1
        }
        $release = Invoke-RestMethod -Headers $auth -Method Post "$repoApi/releases" `
            -ContentType "application/json" -Body ([Text.Encoding]::UTF8.GetBytes($json))
        Write-Host "release created: $forgejo/releases/tag/$tag"
    } elseif ($release.body -ne $body) {
        $json = '{"name":"rgy v' + $Version + '","body":"' + $escapedBody + '"}'
        if (-not (Test-JsonText $json)) {
            [Console]::Error.Write("the release request is not valid JSON: the escaping is broken`n")
            exit 1
        }
        $release = Invoke-RestMethod -Headers $auth -Method Patch "$repoApi/releases/$($release.id)" `
            -ContentType "application/json" -Body ([Text.Encoding]::UTF8.GetBytes($json))
        Write-Host "release updated"
    }

    foreach ($asset in $assets) {
        $stale = $release.assets | Where-Object { $_.name -eq $asset.Name }
        if ($stale) {
            Invoke-RestMethod -Headers $auth -Method Delete "$repoApi/releases/$($release.id)/assets/$($stale.id)" | Out-Null
            Write-Host "replaced asset: $($asset.Name)"
        }
        # Build upload URL from release id; Forgejo's upload_url is a URI template.
        Invoke-RestMethod -Headers $auth -Method Post "$repoApi/releases/$($release.id)/assets?name=$($asset.Name)" `
            -ContentType "application/octet-stream" -Body ([IO.File]::ReadAllBytes($asset.FullName)) | Out-Null
        # Two-decimal MB with dot separator, matching publish-release.sh.
        $size = [math]::Round($asset.Length / 1MB, 2).ToString("0.00", [Globalization.CultureInfo]::InvariantCulture)
        Write-Host "uploaded: $($asset.Name) ($size MB)"
    }
}

# --- 5. GitHub release ------------------------------------------------------
# GitHub holds a single-commit flat mirror (HEAD^{tree}, no parents) on main + $tag.
# Left untouched unless -WithGithub is passed.
if (-not $WithGithub) {
    Write-Host "the GitHub mirror is left alone: it is a flat mirror, and a push of the branches and the tag would replace it with the full history"
} elseif ($ManifestsOnly) {
    Write-Host "[manifests-only] the GitHub release is not touched"
} elseif ($DryRun) {
    Write-Host "[dry-run] write the flat commit (HEAD's tree, no parent) and push it as main to $ghRepo, with $tag on the same commit"
    Write-Host "[dry-run] create the GitHub release $tag in $ghRepo"
} else {
    gh auth status *> $null
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("gh is not authenticated")
        exit 1
    }

    gh repo view $ghRepo *> $null
    if ($LASTEXITCODE -ne 0) {
        if ($Private) { gh repo create $ghRepo --private --source . --remote github }
        else { gh repo create $ghRepo --public --source . --remote github }
        if ($LASTEXITCODE -ne 0) {
            [Console]::Error.WriteLine("the GitHub mirror could not be created")
            exit 1
        }
    }
    git remote get-url github *> $null
    if ($LASTEXITCODE -ne 0) {
        git remote add github "$gh.git"
        if ($LASTEXITCODE -ne 0) {
            [Console]::Error.WriteLine("the github remote could not be added")
            exit 1
        }
    }
    # Force-push root commit directly to $gh.git (the `github` remote push URL is
    # disabled locally to avoid accidentally pushing full history).
    $tree = (git rev-parse --verify "HEAD^{tree}").Trim()
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("the release tree could not be read")
        exit 1
    }
    $flat = (git commit-tree $tree `
            -m "rgy ${version}: the flat mirror of the release $tag" `
            -m "The history lives on the Forgejo; this commit carries the tree of $tag.").Trim()
    if ($LASTEXITCODE -ne 0 -or -not $flat) {
        [Console]::Error.WriteLine("the flat commit could not be written")
        exit 1
    }
    git push -f "$gh.git" "${flat}:refs/heads/main"
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("the flat commit could not be pushed to the GitHub mirror")
        exit 1
    }
    git push -f "$gh.git" "${flat}:refs/tags/$tag"
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("the tag could not be pushed to the GitHub mirror")
        exit 1
    }
    gh repo edit $ghRepo --default-branch main
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("the default branch of the mirror could not be set to main")
        exit 1
    }

    gh release view $tag --repo $ghRepo *> $null
    if ($LASTEXITCODE -eq 0) {
        gh release delete $tag --repo $ghRepo --yes
        if ($LASTEXITCODE -ne 0) {
            [Console]::Error.WriteLine("the previous GitHub release could not be deleted")
            exit 1
        }
    }

    $files = $assets | ForEach-Object { $_.FullName }
    gh release create $tag @files --repo $ghRepo --title "rgy v$Version" --notes $body
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("the GitHub release could not be created")
        exit 1
    }
    Write-Host "github release: $gh/releases/tag/$tag"
}

# --- 6. the winget manifests ----------------------------------------------------
# Rewrite both x64 and arm64 manifests together when both MSIs are in .dist/.
# MSI names omit `v` so archive digest/sidecar checks ignore them.
$msiNames = [ordered]@{ x64 = "rgy-$Version-x86_64.msi"; arm64 = "rgy-$Version-aarch64.msi" }
$msis = [ordered]@{}
foreach ($arch in $msiNames.Keys) {
    $path = Join-Path ".dist" $msiNames[$arch]
    if (Test-Path -LiteralPath $path -PathType Leaf) { $msis[$arch] = Get-Item -LiteralPath $path }
}

function Set-Yaml([string]$file, [hashtable]$repl) {
    $text = Get-Content $file -Raw
    foreach ($k in $repl.Keys) {
        $text = $text -replace $k, $repl[$k]
    }
    Set-Content $file $text -NoNewline
}

# Rewrite installer YAML line-by-line, scoped to the preceding Architecture: entry.
function Set-InstallerYaml([string]$file, [string]$today) {
    $raw = Get-Content $file -Raw
    $newline = if ($raw.Contains("`r`n")) { "`r`n" } else { "`n" }
    $arch = ""
    $lines = foreach ($line in ($raw -split "\r?\n")) {
        if ($line -match '^\s*- Architecture:\s*(\S+)') { $arch = $Matches[1] }
        if ($line -match '^(\s*InstallerUrl:\s*)\S') { "$($Matches[1])$gh/releases/download/$tag/$($msiNames[$arch])" }
        elseif ($line -match '^(\s*InstallerSha256:\s*)\S') { "$($Matches[1])$((Get-RgySha256 $msis[$arch]).ToUpper())" }
        elseif ($line -match '^(\s*PackageVersion:\s*)\S') { "$($Matches[1])$Version" }
        elseif ($line -match '^(\s*ReleaseDate:\s*)\S') { "$($Matches[1])$today" }
        else { $line }
    }
    Set-Content $file ($lines -join $newline) -NoNewline
}

if ($msis.Count -ne $msiNames.Count) {
    $missing = @($msiNames.Keys | Where-Object { -not $msis.Contains($_) } | ForEach-Object { $msiNames[$_] })
    Write-Host "winget manifests: not touched (.dist/ does not hold $($missing -join ' or '), the installer the manifest installs)"
} elseif ($DryRun) {
    Write-Host "[dry-run] winget manifests -> version $Version, date $(Get-Date -Format 'yyyy-MM-dd')"
} else {
    $today = Get-Date -Format "yyyy-MM-dd"
    Set-InstallerYaml (Join-Path $wingetDir "danalec.rgy-search.installer.yaml") $today
    Set-Yaml (Join-Path $wingetDir "danalec.rgy-search.yaml") @{
        "PackageVersion: .*"    = "PackageVersion: $Version"
    }
    Set-Yaml (Join-Path $wingetDir "danalec.rgy-search.locale.en-US.yaml") @{
        "PackageVersion: .*"    = "PackageVersion: $Version"
        "ReleaseNotesUrl: .*"   = "ReleaseNotesUrl: $gh/releases/tag/$tag"
    }
    $digests = @($msiNames.Keys | ForEach-Object { "$($msiNames[$_]) $((Get-RgySha256 $msis[$_]).ToUpper())" })
    Write-Host "manifests updated: version $Version, date $today, sha256 $($digests -join '; ')"
}

# --- 7. the brew formula ----------------------------------------------------
# Rewrite Formula/rgy-search.rb per architecture for macOS archives present in .dist/;
# absent architectures keep their placeholders.
$macAssets = @()
foreach ($arch in $macArches) {
    $f = Get-Item ".dist\rgy-v$Version-$arch.tar.gz" -ErrorAction SilentlyContinue
    if ($f) { $macAssets += $f }
}

if ($macAssets.Count -eq 0) {
    Write-Host "brew formula: not touched (no macOS archive in .dist/)"
} elseif ($DryRun) {
    Write-Host "[dry-run] brew formula -> version $Version"
    $macAssets | ForEach-Object { Write-Host "    $($_.Name)" }
} else {
    $digests = @{}
    foreach ($a in $macAssets) {
        $arch = $a.Name -replace "^rgy-v$([regex]::Escape($Version))-", ""
        $arch = $arch -replace "\.tar\.gz$", ""
        $digests[$arch] = (Get-RgySha256 $a.FullName)
    }
    $lines = Get-Content $formula
    $pending = ""
    $vi = 0
    $rewritten = foreach ($line in $lines) {
        if ($line -match '^(\s*)url "') {
            $indent = $Matches[1]
            $file = ($line -replace '^[^"]*"', "") -replace '".*$', ""
            $name = ($file -split "/")[-1]
            $arch = ""
            foreach ($key in $digests.Keys) {
                if ($name -match "-$([regex]::Escape($key))\.tar\.gz$") { $arch = $key }
            }
            if ($arch) {
                $pending = $arch
                $indent + 'url "' + "$gh/releases/download/$tag/rgy-v$Version-$arch.tar.gz" + '"'
            } else {
                $pending = ""
                $line
            }
        } elseif ($line -match '^(\s*)sha256 "') {
            $indent = $Matches[1]
            if ($pending) {
                $digest = $digests[$pending]
                $pending = ""
                $indent + 'sha256 "' + $digest + '"'
            } else {
                $line
            }
        } elseif ($line -match '^(\s*)version "' -and $vi -eq 0) {
            $vi++
            "$($Matches[1])version `"$Version`""
        } else {
            $line
        }
    }
    # Write LF without BOM to match publish-release.sh.
    [IO.File]::WriteAllText($formula, (($rewritten -join "`n") + "`n"), (New-Object Text.UTF8Encoding $false))
    foreach ($arch in $macArches) {
        if ($digests.ContainsKey($arch)) { continue }
        Write-Host "brew formula: $arch keeps its placeholder: this release carries no $arch archive"
    }
    Write-Host "brew formula updated: version $Version"
    foreach ($a in $macAssets) {
        $digest = (Get-RgySha256 $a.FullName)
        Write-Host "    $digest  $($a.Name)"
    }
}

# --- 8. the installer pins ----------------------------------------------------
# Rewrite install.{sh,ps1} digests from .dist/; absent assets stay placeholders.
function Set-InstallerPin([string]$file, [string]$version, [string]$sha, [string]$pattern) {
    $name = Split-Path $file -Leaf
    if (-not (Test-Path $file)) {
        Write-Host "installer pin: $name not found, skipped"
        return
    }
    $text = Get-Content $file -Raw
    # `${1}` avoids backreference ambiguity when $sha starts with a digit.
    $text = [regex]::Replace($text, $pattern, '${1}' + $sha + '${2}')
    # Match both 3- and 4-segment tags (rgy-vX.Y.Z[.W]) so re-runs stay idempotent.
    $text = [regex]::Replace($text, 'rgy-v[0-9]+(?:\.[0-9]+){2,3}', $version)
    Set-Content $file $text -NoNewline
    $check = Get-Content $file -Raw
    if ($check -notmatch [regex]::Escape($sha)) {
        [Console]::Error.WriteLine("the pin in $name does not carry the digest of the release ($sha)")
        exit 1
    }
    if ($check -notmatch 'expected') {
        [Console]::Error.WriteLine("the pin in $name lost its name: the rewrite ate more than the digest")
        exit 1
    }
    Write-Host "pin updated: $name -> $version $sha"
}

# Hash archive in .dist/, falling back to .dist/SHA256SUMS.
function Get-AssetDigest([string]$name) {
    $path = Join-Path ".dist" $name
    if (Test-Path $path) {
        return (Get-RgySha256 $path).ToUpper()
    }
    $sumsFile = ".dist\SHA256SUMS"
    if (Test-Path $sumsFile) {
        foreach ($line in (Get-Content $sumsFile)) {
            if ($line -match '^([0-9a-fA-F]{64})\s+(.+)$' -and $Matches[2] -eq $name) {
                return $Matches[1].ToUpper()
            }
        }
    }
    return $null
}

$placeholder = '0' * 64
$pins = @(
    @{ File = "install.ps1"; Asset = "rgy-v$Version-x86_64-windows.zip"; Pattern = "('x86_64-windows\.zip'\s*=\s*')[0-9A-Fa-f]{64}(')"; Line = "^\s*'x86_64-windows\.zip'" }
    @{ File = "install.ps1"; Asset = "rgy-v$Version-aarch64-windows.zip"; Pattern = "('aarch64-windows\.zip'\s*=\s*')[0-9A-Fa-f]{64}(')"; Line = "^\s*'aarch64-windows\.zip'" }
    @{ File = "install.sh"; Asset = "rgy-v$Version-x86_64-linux.tar.gz"; Pattern = '(?m)^(expected_linux_x86_64=")[0-9A-Fa-f]{64}(")$'; Line = '^expected_linux_x86_64=' }
    @{ File = "install.sh"; Asset = "rgy-v$Version-x86_64-linux-musl.tar.gz"; Pattern = '(?m)^(expected_linux_x86_64_musl=")[0-9A-Fa-f]{64}(")$'; Line = '^expected_linux_x86_64_musl=' }
    @{ File = "install.sh"; Asset = "rgy-v$Version-aarch64-linux.tar.gz"; Pattern = '(?m)^(expected_linux_aarch64=")[0-9A-Fa-f]{64}(")$'; Line = '^expected_linux_aarch64=' }
    @{ File = "install.sh"; Asset = "rgy-v$Version-x86_64-apple-darwin.tar.gz"; Pattern = '(?m)^(expected_macos_x86_64=")[0-9A-Fa-f]{64}(")$'; Line = '^expected_macos_x86_64=' }
    @{ File = "install.sh"; Asset = "rgy-v$Version-aarch64-apple-darwin.tar.gz"; Pattern = '(?m)^(expected_macos_aarch64=")[0-9A-Fa-f]{64}(")$'; Line = '^expected_macos_aarch64=' }
    @{ File = "install.sh"; Asset = "rgy-v$Version-x86_64-freebsd.tar.gz"; Pattern = '(?m)^(expected_freebsd_x86_64=")[0-9A-Fa-f]{64}(")$'; Line = '^expected_freebsd_x86_64=' }
)

function Test-PinIsPlaceholder([string]$file, [string]$line) {
    $text = Get-Content $file -Raw
    foreach ($l in ($text -split "`r?`n")) {
        if ($l -match $line) {
            return $l.Contains($placeholder)
        }
    }
    return $false
}

if ($DryRun) {
    Write-Host "[dry-run] installer pins -> version $tag"
} else {
    # Update each installer file atomically: skip if a non-placeholder pin is missing.
    foreach ($group in @(@{ File = "install.ps1" }, @{ File = "install.sh" })) {
        $file = $group.File
        $path = Join-Path $root $file
        $blocked = $false
        foreach ($pin in $pins) {
            if ($pin.File -ne $file) { continue }
            if (-not (Get-AssetDigest $pin.Asset)) {
                if (-not (Test-PinIsPlaceholder $path $pin.Line)) {
                    $blocked = $true
                    break
                }
            }
        }
        if ($blocked) {
            Write-Host "installer pins: $file is left alone: it pins a release this run does not carry"
            continue
        }
        foreach ($pin in $pins) {
            if ($pin.File -ne $file) { continue }
            $digest = Get-AssetDigest $pin.Asset
            if (-not $digest) {
                Write-Host "installer pin: $($pin.Asset) is not in this release; the pin stays a placeholder"
                $digest = $placeholder
            }
            Set-InstallerPin $path $tag $digest $pin.Pattern
        }
    }
}

if ($ManifestsOnly) {
    Write-Host ""
    Write-Host "manifests rewritten; nothing was published"
    exit 0
}

# --- 10. the release data ----------------------------------------------------
# Commit and push updated release metadata only when -Commit is passed.
if ($Commit -and -not $DryRun) {
    $staged = @()
    foreach ($p in @(".winget", "install.sh", "install.ps1", "Formula")) {
        if (Test-Path $p) { $staged += $p }
    }
    git add @staged
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("the release data could not be staged")
        exit 1
    }
    git diff --cached --quiet
    if ($LASTEXITCODE -eq 0) {
        Write-Host "release data: nothing to commit"
    } else {
        git commit -m "release: $tag release data"
        if ($LASTEXITCODE -ne 0) {
            [Console]::Error.WriteLine("the release data could not be committed")
            exit 1
        }
        Write-Host "release data committed"
    }
    $branch = git rev-parse --abbrev-ref HEAD
    git push forgejo $branch
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("the release data could not be pushed to the forgejo")
        exit 1
    }
    Write-Host "release data pushed to the forgejo"
}

Write-Host ""
if ($DryRun) {
    Write-Host "[dry-run] the release would be $tag :"
    Write-Host "[dry-run]   $forgejo/releases/tag/$tag"
    if ($WithGithub) {
        Write-Host "[dry-run]   $gh/releases/tag/$tag"
    } else {
        Write-Host "[dry-run] the GitHub mirror would be left alone: the flat commit is made by --with-github and not before"
    }
    exit 0
}
Write-Host "published $tag : $forgejo/releases/tag/$tag"
if ($WithGithub) {
    Write-Host "published $tag : $gh/releases/tag/$tag"
} else {
    Write-Host "the GitHub mirror was left alone: the flat commit is made by --with-github and not before"
}
