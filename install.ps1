#Requires -Version 5.1
<#
.SYNOPSIS
    Install rgy on Windows.

.DESCRIPTION
    Downloads the rgy release zip, verifies its SHA256, unpacks the four
    binaries into the install directory, prepends it to the user PATH and
    registers the daemon -- and the launcher -- to start at login.

    -Activate is the post-install option: it registers the daemon AND
    starts it now on Windows, and downloads nothing. A package manager
    (Scoop, an extracted archive, crates.io) puts the binaries on the PATH
    but never runs this installer, so the daemon is neither registered nor
    running after those installs -- this switch is the one command that
    turns it on. It is the same action the end of a normal install takes,
    so an install made with -NoAutostart, or an `rgy-autostart uninstall`,
    is put back with the same words and the same result. It is re-runnable:
    the registration is idempotent.

    -Uninstall takes out exactly what install put in: the login entries,
    the copied files, the alias and the user PATH entry. It removes no
    directory it did not create, and no file install did not put there.

    -Build picks the build that is put in place -- auto (the default),
    portable, avx2 or znver4. The x86_64 archive carries all three: the
    portable build at its root, which every x86_64 CPU runs, and the two
    tuned ones under avx2\ and znver4\, which do not start on a CPU without
    their instructions. Nobody can be asked which one theirs is, so auto
    asks the portable binary -- `searchctl --cpu` is one word, and it is the
    build this machine runs -- and installs that one. A machine that runs
    neither of the tuned builds, an archive that does not carry them (every
    archive but the x86_64 one), or a binary that does not answer the
    question gets the portable build, and the install says which build it
    put in place and why.

.EXAMPLE
    irm https://raw.githubusercontent.com/danalec/rgy/main/install.ps1 | iex

.EXAMPLE
    .\install.ps1 -InstallDir C:\tools\rgy

.EXAMPLE
    .\install.ps1 -NoAutostart

.EXAMPLE
    .\install.ps1 -NoPath

.EXAMPLE
    .\install.ps1 -Activate

.EXAMPLE
    .\install.ps1 -Build avx2

.EXAMPLE
    .\install.ps1 -Uninstall
#>

# The options, the digest and the refusal are the tree's own
# (scripts/lib/options.ps1 and scripts/lib/digest.ps1), so that this
# script and its .sh twin answer the same question the same way. The
# helpers live in the tree, and this script is also run from a URL -- piped
# straight into the shell, where there is no tree to read them from -- so
# they are used when they are there, and the same behaviour is spelled out
# here when they are not.
#
# The options are read from $args and not from a `param` block. A param
# block hands an argument the script does not know to PowerShell's own
# binder, which prints the whole parameter declaration and exits 1; the
# tree's refusal is one sentence and exit 2, and it is the sentence the
# .sh twin prints.
#
# The refusals -- the sentences on stderr -- are written with the newline
# the shell writes and not with the one the host would, the way
# scripts/lib/options.ps1 writes its own: the two scripts are compared
# byte for byte, and a CRLF here is a byte the bash twin does not write.

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# The tree this installer was run from, when it was run from a checkout.
# The path is only a hint: piped into the shell there is no checkout.
$here = $PSScriptRoot

if ($here -and (Test-Path -LiteralPath (Join-Path $here 'scripts/lib/options.ps1'))) {
    . (Join-Path $here 'scripts/lib/options.ps1')
} else {
    # The helper's own loop with the table lookup spelled out, for the run
    # that has no tree to read the helper from. The refusal is the same
    # sentence and the same exit code.
    function Read-RgyOptions {
        param(
            [hashtable]$Switches = @{},
            [hashtable]$Values = @{},
            [System.Collections.IDictionary]$Positionals = @{},
            [object[]]$Arguments = @()
        )

        # The refusal is written with the newline the shell writes, and not
        # with the one the host would: the two scripts are compared byte
        # for byte, and a CRLF here is a byte the bash twin does not write.
        function Write-RgyRefusal([string]$text) {
            [Console]::Error.Write("$text`n")
        }

        $at = 0
        while ($at -lt $Arguments.Count) {
            $written = [string]$Arguments[$at]
            $name = $written
            $value = ""
            $haveValue = $false
            # -Name:value carries the value with it.
            if ($written -match '^(?<head>[^:]+):(?<tail>.*)$') {
                $name = $Matches["head"]
                $value = $Matches["tail"]
                $haveValue = $true
            }
            # The name with the dashes and the case off.
            $key = ($name -replace '^-{1,2}', '' -replace '[-_]', '').ToLowerInvariant()
            if ($Switches.ContainsKey($key)) {
                if ($haveValue) {
                    Write-RgyRefusal "unknown option: $written"
                    exit 2
                }
                Set-Variable -Name $Switches[$key] -Value $true -Scope 1
                $at++
            } elseif ($Values.ContainsKey($key)) {
                if (-not $haveValue) {
                    if ($at + 1 -ge $Arguments.Count) {
                        Write-RgyRefusal "option $written needs a value"
                        exit 2
                    }
                    $value = [string]$Arguments[$at + 1]
                    $at++
                }
                Set-Variable -Name $Values[$key] -Value $value -Scope 1
                $at++
            } else {
                # Not an option, and not a name this script knows. The
                # installers take no positional argument, so every one of
                # them is a name the script does not know.
                Write-RgyRefusal "unknown option: $written"
                exit 2
            }
        }
    }
}

if ($here -and (Test-Path -LiteralPath (Join-Path $here 'scripts/lib/digest.ps1'))) {
    . (Join-Path $here 'scripts/lib/digest.ps1')
} else {
    # The same answer the helper gives, for the run that has no tree to
    # read the helper from: the lowercase hex of the digest.
    function Get-RgySha256([string]$path) {
        (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLower()
    }
}

# The options, and their defaults. The names are the tree's: the long
# spelling and the PowerShell one are the same option, and an option
# neither of them knows is refused with the tree's words and the tree's
# exit code.
$InstallDir = "$env:LOCALAPPDATA\Programs\rgy"
$BaseUrl = 'https://github.com/danalec/rgy/releases/download'
# The tag of the release that ships the binary archives: the crates carry
# three numbers (0.1.10) and the release carries a fourth (0.1.10.5), which
# is the fix count of the line. An installer that names another tag downloads
# another release's archives and refuses them on the digest pinned below.
$Version = 'rgy-v0.9.0'
$SkipChecksum = $false
$NoAutostart = $false
$NoLauncher = $false
$NoPath = $false
# The document rule's state, assigned where the rule is used: the record
# file, and whether the folder already holds rgy's programs (an
# installation). Initialized here because StrictMode refuses an unset one.
$docRecord = ''
$docInstallation = $false
$Activate = $false
$Uninstall = $false
$DryRun = $false
$Yes = $false
$Mode = ''
# The build that is put in place: the one this machine runs (auto), or one
# named by the caller.
$Build = 'auto'

Read-RgyOptions -Switches @{ "skipchecksum" = "SkipChecksum"; "noautostart" = "NoAutostart"; "nolauncher" = "NoLauncher"; "nopath" = "NoPath"; "activate" = "Activate"; "uninstall" = "Uninstall"; "dryrun" = "DryRun"; "yes" = "Yes" } `
                -Values   @{ "installdir" = "InstallDir"; "baseurl" = "BaseUrl"; "version" = "Version"; "build" = "Build"; "mode" = "Mode" } `
                -Positionals @{ } `
                -Arguments $args

# Refused before anything is touched: every path below starts from the
# install directory, and an empty one names no folder at all.
if ([string]::IsNullOrEmpty([string]$InstallDir)) {
    [Console]::Error.Write("-InstallDir is empty: name the folder rgy goes into, or comes out of`n")
    exit 2
}

# A build that does not exist is refused before anything else, with the
# parser's exit code: it is an option value the script does not know. The
# value is folded to lower case first, the way the .sh twin folds it, so
# that `-Build AVX2` is the same build as `-Build avx2` on both.
$Build = ([string]$Build).ToLowerInvariant()
switch ($Build) {
    'auto' { }
    'portable' { }
    'avx2' { }
    'znver4' { }
    default {
        [Console]::Error.Write("unknown build: $Build (auto, portable, avx2 or znver4)`n")
        exit 2
    }
}

$Mode = ([string]$Mode).ToLowerInvariant()
switch ($Mode) {
    '' { }
    'live' { }
    'on-demand' { }
    'cli' { $NoAutostart = $true }
    default {
        [Console]::Error.Write("unknown mode: $Mode (live, on-demand or cli)`n")
        exit 2
    }
}

# Whether the document at <rel> -- a path relative to the install
# directory, `README.md` or `docs/<rel>` -- is rgy's. It is rgy's when the
# previous record names it, or when there is no record and the folder was
# already an installation: a folder that holds rgy's programs got its
# documents from an install older than the record, and those must upgrade
# silently. Measured on 2026-12-26, on both hosts: an install into a
# folder that held the user's own README.md, LICENSE and COPYING
# overwrote all three without a word. The state is $script:docRecord and
# $script:docInstallation, assigned before anything is copied or taken
# out; install and uninstall share this one rule.
function Test-RgyDocIsOurs([string]$rel) {
    if (Test-Path -LiteralPath $script:docRecord -PathType Leaf) {
        foreach ($line in @(Get-Content -LiteralPath $script:docRecord)) {
            if ($line -ceq $rel) { return $true }
        }
        return $false
    }
    return $script:docInstallation
}

# Take out the file a record line names, when it is there as a file, and
# answer 1; answer 0 when it is not there, or when the line is not the
# install's: a path that is absolute or climbs with `..` is never
# followed, because the record is a file the user can edit. Used by the
# uninstall and by the install's upgrade step, so the rule is written
# once.
function Remove-RgyDocFile([string]$Dir, [string]$rel) {
    if ([string]::IsNullOrWhiteSpace($rel)) { return 0 }
    if ([IO.Path]::IsPathRooted($rel)) { return 0 }
    [char[]]$seps = [IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar
    foreach ($seg in $rel.Split($seps)) {
        if ($seg -eq '..') { return 0 }
    }
    $path = Join-Path $Dir $rel
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        Remove-Item -LiteralPath $path -Force
        return 1
    }
    return 0
}

# Try the folders a set of record lines sat in, deepest first, each only
# once it is empty, and `docs` itself last. Only the folders under `docs`
# are tried -- a root document sat in the install directory, which is
# never removed -- and a line that is absolute or climbs with `..` is
# skipped, as in Remove-RgyDocFile. Used by the uninstall and by the
# install's upgrade step, so the rule is written once.
function Remove-RgyDocFolders([string]$Dir, [string[]]$lines) {
    $docs = Join-Path $Dir 'docs'
    $parents = @{}
    foreach ($rel in $lines) {
        if ([string]::IsNullOrWhiteSpace($rel)) { continue }
        if ([IO.Path]::IsPathRooted($rel)) { continue }
        [char[]]$seps = [IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar
        $climbs = $false
        foreach ($seg in $rel.Split($seps)) {
            if ($seg -eq '..') { $climbs = $true }
        }
        if ($climbs) { continue }
        $norm = $rel.Replace([IO.Path]::DirectorySeparatorChar, '/')
        if (-not $norm.StartsWith('docs/')) { continue }
        $folder = Split-Path -Parent (Join-Path $Dir $norm)
        while ($folder -and $folder.StartsWith($docs) -and $folder -ne $docs) {
            $parents[$folder] = $true
            $folder = Split-Path -Parent $folder
        }
    }
    # Deepest first, docs itself last, each removed only when nothing is
    # left in it.
    foreach ($folder in ($parents.Keys | Sort-Object { $_.Length } -Descending)) {
        if (-not (Test-Path -LiteralPath $folder -PathType Container)) { continue }
        if (@(Get-ChildItem -LiteralPath $folder -Force).Count -eq 0) {
            Remove-Item -LiteralPath $folder -Force
        }
    }
    if ((Test-Path -LiteralPath $docs -PathType Container) -and
        (@(Get-ChildItem -LiteralPath $docs -Force).Count -eq 0)) {
        Remove-Item -LiteralPath $docs -Force
    }
}

# -Uninstall takes out exactly what install put in.
#
# The install is four things: the login entries, the binaries and documents
# copied into the install directory, the alias, and the user PATH entry. The
# uninstall reverses those four and nothing else: it never removes the
# install directory itself, because that directory belongs to the user.
#
# The autostart tool removes both entries in one call -- the daemon's and
# the launcher's -- and says so in its own words. A missing tool is not an
# error: an install with -NoAutostart wrote no entries to remove.
#
# A folder that holds none of rgy's programs is not an installation, and
# nothing in it is the installer's: its `docs` folder is not the installer's
# to take. The unix twin measured it on 2026-12-26 -- a folder that never
# held rgy lost its `docs` whole and the uninstall still said "Uninstalled
# rgy". The profile folder is an installation like any other when it holds
# the programs, and its own files stay because of the record -- which names
# the root documents too, not only the docs tree; an empty -InstallDir is
# refused before anything is touched. An install older than the record has
# no record: its root documents go by the names the old installers copied,
# and its docs folder is left alone and said so.
function Remove-RgyInstallation {
    param([string]$Dir)

    $script:docRecord = Join-Path $Dir '.rgy-installed-docs'

    # The same installation note the install takes, through the same rule:
    # a folder that holds none of rgy's programs is not an installation.
    $script:docInstallation = $false
    foreach ($f in @('searchctl.exe', 'searchd.exe', 'rgy-autostart.exe', 'rgy-launch.exe', 'rgxy.exe', 'rgy.exe')) {
        if (Test-Path -LiteralPath (Join-Path $Dir $f)) { $script:docInstallation = $true }
    }
    if (-not $script:docInstallation) {
        [Console]::Error.Write("No rgy in $Dir, so nothing was removed.`n")
        $script:UninstallRefused = $true
        return
    }

    $tool = Join-Path $Dir 'rgy-autostart.exe'
    if (Test-Path -LiteralPath $tool -PathType Leaf) {
        $before = $ErrorActionPreference
        $ErrorActionPreference = 'SilentlyContinue'
        try {
            & $tool uninstall
            $code = $LASTEXITCODE
        } catch {
            $code = 1
        } finally {
            $ErrorActionPreference = $before
        }
        if ($code -eq 0) {
            Write-Host "The login entries were removed."
        } else {
            [Console]::Error.Write("The login entries could not be removed (see above).`n")
        }
    } else {
        Write-Host "No rgy-autostart in $Dir; no login entries to remove."
    }

    $removed = 0
    foreach ($f in @('searchctl.exe', 'searchd.exe', 'rgy-autostart.exe', 'rgy-launch.exe',
                     'rgxy.exe', 'rgy.exe')) {
        $p = Join-Path $Dir $f
        if (Test-Path -LiteralPath $p) {
            Remove-Item -LiteralPath $p -Force
            $removed++
        }
    }

    if (Test-Path -LiteralPath $script:docRecord -PathType Leaf) {
        # The documents go by the record: each line that is a file comes
        # out, then the folders of the `docs/...` lines, deepest first and
        # only when empty, then `docs` itself, then the record file.
        $ndocs = 0
        $lines = @(Get-Content -LiteralPath $script:docRecord)
        foreach ($rel in $lines) {
            $ndocs += Remove-RgyDocFile -Dir $Dir -rel $rel
        }
        Remove-RgyDocFolders -Dir $Dir -lines $lines
        Remove-Item -LiteralPath $script:docRecord -Force
        Write-Host "Removed $ndocs documents from $Dir."
        # What the record does not name stays, and is said: measured on
        # 2026-12-26, on both hosts -- after an upgrade from an
        # installation older than the record, the uninstall left
        # docs/release-0.9.0.md and docs/tui.md behind and said only how
        # many documents it removed. The no-record case below keeps its
        # own sentence on stderr. The noun follows the count -- measured
        # on 2026-12-26: with one user file under docs both twins printed
        # "1 files".
        $docs = Join-Path $Dir 'docs'
        if (Test-Path -LiteralPath $docs -PathType Container) {
            $left = @(Get-ChildItem -LiteralPath $docs -Recurse -File -Force).Count
            $word = if ($left -eq 1) { 'file' } else { 'files' }
            Write-Host ("The folder $docs still holds $left $word this install has no " +
                "record of; they were left alone.")
        }
    } else {
        # No record: an install older than the record. The root documents
        # go by name -- only the names installers before the record
        # copied, never PRIVACY.md -- each taken only when the shared rule
        # says it is rgy's (no record, and the folder is an installation,
        # or the uninstall would have refused above), and the docs folder
        # is left alone and said so.
        foreach ($f in @('README.md', 'MANUAL.md', 'FORMATS.md', 'COPYING', 'NOTICE',
                         'LICENSE', 'LICENSE-COMMERCIAL')) {
            if (Test-RgyDocIsOurs $f) {
                $p = Join-Path $Dir $f
                if (Test-Path -LiteralPath $p) {
                    Remove-Item -LiteralPath $p -Force
                    $removed++
                }
            }
        }
        $docs = Join-Path $Dir 'docs'
        if (Test-Path -LiteralPath $docs -PathType Container) {
            [Console]::Error.Write("The folder $docs was left alone: this install has no record " +
                "of what was put in it.`n")
        }
    }
    Write-Host "Removed $removed rgy files from $Dir."

    # The exact entry install prepended, and only that one. The user PATH
    # is split on ';' and compared entry by entry, because a substring
    # check would also match a directory whose name merely starts with it.
    if ($NoPath) {
        Write-Host "The PATH was left alone (-NoPath)."
    } else {
        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        if ($userPath -and (($userPath -split ';') -contains $Dir)) {
            $entries = @($userPath -split ';' | Where-Object { $_ -and $_ -ne $Dir })
            [Environment]::SetEnvironmentVariable('Path', ($entries -join ';'), 'User')
            Write-Host "Removed $Dir from the user PATH (open a new terminal to pick it up)."
        } else {
            Write-Host "$Dir is not on the user PATH."
        }
    }
    Write-Host "Uninstalled rgy from $Dir."
}

# Register and start the daemon on an install that is already in place.
#
# This is the post-install activation and the last step of a normal install,
# and it is ONE function so the two answer the same question the same way:
# no download, no PATH edit, no copy -- just `rgy-autostart install`. The
# tool is looked for next to where the install put it first, and on the PATH
# second, because a package manager put the binaries on the PATH and not in
# $InstallDir, and that install still has a daemon to activate.
#
# `rgy-autostart install` writes the login entry. What it does NOT do on
# Windows is start the daemon in THIS session: a Task Scheduler task with an
# ONLOGON trigger, or an HKCU Run value, only runs at the next logon. Linux
# (`systemctl --user enable --now`) and macOS (`launchctl bootstrap`) do
# start it at once. So after a successful install this function runs the
# task with `schtasks /Run` on Windows -- the same command `rgy-autostart
# doctor` prints as its `fix:` -- so the daemon is up now too. The start is
# best-effort: a machine with no Task Scheduler task (the RegistryRun
# fallback) simply starts at the next logon, and the install still succeeds.
# Running this command IS the consent -- no prompt, no elevation.
#
# The function returns the tool's exit code; a normal install ignores it and
# -Activate propagates it, because activation is the whole of that action.
function Invoke-RgyRegisterDaemon {
    $exe = Join-Path $InstallDir 'rgy-autostart.exe'
    $tool = $null
    if (Test-Path -LiteralPath $exe -PathType Leaf) {
        $tool = $exe
    } else {
        $found = Get-Command 'rgy-autostart.exe' -ErrorAction SilentlyContinue
        if ($found) { $tool = $found.Source }
    }
    if (-not $tool) {
        [Console]::Error.Write("rgy-autostart was not found: install rgy first, then -Activate it.`n")
        return 1
    }

    # The launcher is asked for only when it is actually on the machine: an
    # entry that points at a binary that is not there is an entry that fails
    # at every login. The autostart tool decides whether the platform has
    # that entry (Windows only) and says why when it does not.
    $launcher = Join-Path $InstallDir 'rgxy.exe'
    $haveLauncher = Test-Path -LiteralPath $launcher -PathType Leaf
    if (-not $haveLauncher) {
        $foundLauncher = Get-Command 'rgxy.exe' -ErrorAction SilentlyContinue
        if ($foundLauncher) { $haveLauncher = $true }
    }
    $autostartArgs = @('install')
    if ((-not $NoLauncher) -and $haveLauncher) { $autostartArgs += '--launcher' }

    # The call is made with the error preference that does not turn a
    # failing native command into a terminating error, and the answer is
    # read from $LASTEXITCODE -- the way the .sh twin reads it. Out-Host
    # shows the tool's own sentences without letting them become the
    # function's return value; only the integer code comes back.
    $code = 1
    $before = $ErrorActionPreference
    $ErrorActionPreference = 'SilentlyContinue'
    try {
        & $tool @autostartArgs | Out-Host
        $code = $LASTEXITCODE
    } catch {
        # The tool is not there, or the platform refused to start it.
        $code = 1
    } finally {
        $ErrorActionPreference = $before
    }

    if ($code -eq 0) {
        Write-Host "The daemon starts at login. To take it out: rgy-autostart uninstall"
        if ($autostartArgs -contains '--launcher') {
            Write-Host "The launcher starts at login too: Alt+Space opens the window."
        }
        # Windows: `install` registered a logon entry (Task Scheduler task or
        # HKCU Run fallback) but did not start it in this session. Start it
        # now via `rgy-autostart start` (falling back to `schtasks /Run` for
        # older binaries) so rgxy works immediately instead of after the next
        # logon.
        $started = $false
        $beforeStart = $ErrorActionPreference
        $ErrorActionPreference = 'SilentlyContinue'
        try {
            & $tool start 2>&1 | Out-Null
            if ($LASTEXITCODE -eq 0) { $started = $true }
        } catch {
            $started = $false
        } finally {
            $ErrorActionPreference = $beforeStart
        }
        if (-not $started) {
            $run = Start-Process -FilePath 'schtasks.exe' -ArgumentList '/Run','/TN','rgy-searchd' -Wait -PassThru -WindowStyle Hidden -ErrorAction SilentlyContinue
            if ($run -and $run.ExitCode -eq 0) { $started = $true }
        }
        if ($started) {
            Write-Host "The daemon was started now too; it is indexing before it opens its pipe."
        } else {
            Write-Host "Could not start the daemon in this session (it starts at your next logon). Check: rgy-autostart doctor"
        }
    } elseif ($code -eq 2) {
        [Console]::Error.Write("The entries were written but the platform could not arm them (see above).`n")
    } else {
        [Console]::Error.Write("The daemon was not registered. To register it: rgy-autostart install`n")
    }
    return $code
}

if ($Uninstall) {
    # The function's own output is the tool's output and stays on the
    # console, so the refusal is a flag and not a return value: the exit is
    # 1 when the folder was refused, as it is for the unix twin.
    $script:UninstallRefused = $false
    Remove-RgyInstallation -Dir $InstallDir
    if ($script:UninstallRefused) { exit 1 }
    exit 0
}

if ($DryRun) {
    $effectiveMode = if ($NoAutostart) { 'cli (no background service)' } elseif ($Mode) { $Mode } else { 'live' }
    Write-Host "rgy install -DryRun (nothing downloaded or modified):"
    Write-Host "  install dir: $InstallDir"
    Write-Host "  version:     $Version"
    Write-Host "  build tier:  $Build"
    Write-Host "  daemon mode: $effectiveMode"
    Write-Host "  uninstall:   install.ps1 -Uninstall -InstallDir `"$InstallDir`""
    exit 0
}

# -Activate is a post-install action, so it never reaches the download. It
# works on an install made by a package manager, by an extracted archive, by
# crates.io, or by this installer with -NoAutostart: the binaries are on the
# PATH already, and the only thing left to do is turn the daemon on.
if ($Activate) {
    Write-Host "Activating the rgy daemon on the install that is already here ..."
    $code = Invoke-RgyRegisterDaemon
    exit $code
}

# The digests of the archives this installer is allowed to install.
#
# The digest is uppercase hex, and it is rewritten in place by
# scripts/publish-release.ps1 from the real SHA256SUMS on the day the
# release is cut -- so the shape of these lines is part of the contract,
# not a formatting choice. Both are real: each Windows archive was built
# and smoked on the runner that has its architecture. The installer still
# refuses a zero placeholder by name before it downloads anything, so a
# future release whose archives are not built yet cannot hand out
# something it cannot vouch for. A digest left over from an earlier tag
# would refuse every download of the new one.
#
# There is one digest per architecture, because the architecture decides
# the archive: an aarch64 machine does not run the x86_64 binary without
# an emulator, and an installer that hands it one installs something that
# will not start.
$expected = @{
    'x86_64-windows.zip' = 'D1FA353237BDA7D1ADD531BDEFE0670AB15D2D4BD0DBC3E46F199E8EE58AECFA'
    'aarch64-windows.zip' = 'BC822685F22421A81F58B5EC6B24912FC0C25A94B81E97C79AF9D97FF72577B3'
}

# The digest of an archive nobody has published yet.
$placeholder = '0000000000000000000000000000000000000000000000000000000000000000'

# The architecture decides the archive. The x86_64 archive carries all
# three builds -- the portable one at its root, the AVX2 and the Zen 4 ones
# under avx2\ and znver4\ -- and which of them is put in place is decided
# once the archive is unpacked, below. The other archive carries one build,
# the portable one.
#
# PROCESSOR_ARCHITEW6432 is the 64-bit architecture seen from a 32-bit
# PowerShell, and it is the one that answers when the host is 64-bit.
#
# The name the machine gives is not the name the release gives: Windows
# says AMD64 and the release says x86_64. The message says the release's
# name, because install.sh -- the unix twin of this script -- prints that
# one, and a pair of scripts that answer the same question in two
# different words is a pair nobody can compare.
$arch = [Environment]::GetEnvironmentVariable('PROCESSOR_ARCHITEW6432')
if (-not $arch) { $arch = [Environment]::GetEnvironmentVariable('PROCESSOR_ARCHITECTURE') }
switch ($arch) {
    'AMD64' { $assetName = 'x86_64-windows.zip'; $archName = 'x86_64' }
    'ARM64' { $assetName = 'aarch64-windows.zip'; $archName = 'aarch64' }
    default {
        [Console]::Error.Write("there is no rgy release for this architecture: $arch`n")
        exit 1
    }
}
$asset = "$Version-$assetName"
$digest = $expected[$assetName]

# The pin is the digest of the archive this release carries, and the check
# below refuses a download that does not match it: an installer that hands
# out an archive it cannot vouch for is worse than one that says there is
# none.
#
# A platform whose archive this release does not carry would hold the
# placeholder digest, and that is refused by name, before anything is
# downloaded. The sentence names the platform and the architecture, the way the unix twin
# does: the architecture alone is a lie on some of them -- there is no
# published rgy release for x86_64 macOS, and there is a published one for
# x86_64 Linux, and a sentence that said only "x86_64" would be wrong on
# one of the two.
#
# A caller that asked for no digest check is asking for exactly that, and
# the flag is theirs to use.
if (-not $SkipChecksum -and $digest -eq $placeholder) {
    [Console]::Error.Write("there is no published rgy release for Windows $archName yet`n")
    [Console]::Error.Write(" expected $asset`n")
    exit 1
}

$url = "$BaseUrl/$Version/$asset"
$tmp = Join-Path $env:TEMP "rgy-install-$asset"

Write-Host "Downloading $url ..." -ForegroundColor Cyan
# The same sentences the .sh twin prints, and the URL is on the line
# above. A transfer that is cut off is tried again, up to 4 attempts in
# all -- measured on 2026-12-26 against a local server that resets large
# transfers at random: 2 of 6 downloads of the 74 MB archive were cut off
# (Invoke-WebRequest: "Unable to read data from the transport connection:
# An existing connection was forcibly closed by the remote host"), and
# the installer failed at once. An answer from the server that the
# archive is not there -- the caught error carries an HTTP response with
# a 4xx/5xx status -- is NOT retried: retrying a 404 would only delay the
# same refusal.
$attempt = 1
while ($true) {
    try {
        Invoke-WebRequest -Uri $url -OutFile $tmp -UseBasicParsing
        break
    } catch {
        # A property that may be absent is read through PSObject, never
        # directly: under Set-StrictMode -Version Latest a direct read of
        # a missing property throws inside the catch -- measured on
        # 2026-12-26 on the Windows host, against the server that resets
        # at random: 2 installs of 8 died with "The property 'Response'
        # cannot be found on this object" and none was retried. The 404
        # path is right: that exception carries .Response.
        $response = $_.Exception.PSObject.Properties['Response']
        if ($null -ne $response -and $null -ne $response.Value) {
            # An HTTP answer: the archive is not there, and nothing was
            # installed -- the same line and exit code as the .sh twin.
            Remove-Item $tmp -Force -ErrorAction SilentlyContinue
            [Console]::Error.Write("the download failed`n")
            exit 1
        }
        if ($attempt -ge 4) {
            Remove-Item $tmp -Force -ErrorAction SilentlyContinue
            [Console]::Error.Write("the download failed`n")
            exit 1
        }
        Remove-Item $tmp -Force -ErrorAction SilentlyContinue
        $attempt++
        [Console]::Error.Write("The download was cut off; trying again ($attempt of 4).`n")
        Start-Sleep -Seconds 1
    }
}

if (-not $SkipChecksum) {
    # The digest is asked of the tree's helper, the way the unix twin asks
    # it: the machine that runs the installer is not the machine the
    # release was built on, and the helper answers with the tool the
    # machine has. The pin is uppercase hex and the helper answers in
    # lowercase.
    $actual = (Get-RgySha256 $tmp).ToUpperInvariant()
    if ($actual -ne $digest) {
        Remove-Item $tmp -Force
        [Console]::Error.Write("SHA256 mismatch for $asset`n")
        [Console]::Error.Write(" expected $digest`n")
        [Console]::Error.Write(" got      $actual`n")
        exit 1
    }
    Write-Host "SHA256 verified." -ForegroundColor Green
} else {
    Write-Host "SHA256 verification skipped."
}

$staging = Join-Path $env:TEMP "rgy-staging-$(Get-Random)"
Expand-Archive -Path $tmp -DestinationPath $staging -Force

# The file the archive carries, found where the archive keeps it.
#
# The release is flat, but a build that put the binaries in a subdirectory
# would otherwise install nothing and say nothing. The search is bounded to
# the staging directory on purpose: a path that is not there must not turn
# into a walk of the temp folder -- the staging directory lives inside it,
# and the temp folder holds thousands of files that are not ours.
function Find-InStaging([string]$name) {
    if (-not (Test-Path $staging)) { return $null }
    Get-ChildItem -LiteralPath $staging -Recurse -Filter $name -File -ErrorAction SilentlyContinue |
        Select-Object -First 1
}

# The root of the archive: the folder in staging that holds the binaries at
# its top. The release is flat, so for the release's own archive it is the
# staging directory itself; a build that put the binaries in a subdirectory
# would otherwise install nothing and say nothing, and there the root is the
# folder searchctl.exe was found in.
$root = $staging
if (-not (Test-Path -LiteralPath (Join-Path $root 'searchctl.exe') -PathType Leaf)) {
    $found = Find-InStaging 'searchctl.exe'
    if (-not $found) {
        # The same line and the same exit code the .sh twin prints: an
        # archive that does not carry a binary is a failed install, and
        # a pair of twins that answer that in two different words is a
        # pair nobody can compare.
        [Console]::Error.Write("no searchctl.exe in $asset`n")
        exit 1
    }
    $root = $found.DirectoryName
}

# The build that is put in place.
#
# The archive's root holds the portable build, which every CPU of its
# architecture runs, and an x86_64 archive holds the two tuned ones under
# their names as well. Nobody can be asked which one their CPU is, so the
# portable binary is asked: `searchctl --cpu` prints one word, and it is the
# build this machine runs. The word is followed only when the archive carries
# the build it names; otherwise -- a machine that runs the portable build, an
# archive with one build, a binary that does not answer -- the portable build
# goes in, and the line printed says which build that is and why.
#
# The .sh twin decides the same way and prints the same line: the portable
# binary it asks is the same one, built for the same platform, and the rule
# is the binary's and not the script's.
$tier = 'portable'
$why = ''
if ($Build -eq 'auto') {
    # Only the binary's stdout is kept. A binary that does not know the
    # question says so on stderr and exits with an error, and a word nobody
    # knows is the portable build -- never a tuned one guessed at.
    $answer = $null
    $before = $ErrorActionPreference
    $ErrorActionPreference = 'SilentlyContinue'
    try {
        $answer = & (Join-Path $root 'searchctl.exe') --cpu 2>$null
        $code = $LASTEXITCODE
    } catch {
        # The binary is not there, or the platform refused to start it.
        $code = 1
    } finally {
        $ErrorActionPreference = $before
    }
    $word = ''
    if ($code -eq 0) {
        $word = ([string]($answer -join '')).Trim().ToLowerInvariant()
    }
    if ($word -eq 'avx2' -or $word -eq 'znver4') {
        if (Test-Path -LiteralPath (Join-Path $root "$word\searchctl.exe") -PathType Leaf) {
            $tier = $word
            $why = 'this machine runs it (searchctl --cpu says so).'
        } else {
            $why = 'the archive carries only the portable build.'
        }
    } elseif ($word -eq 'portable') {
        $why = 'this machine runs it (searchctl --cpu says so).'
    } else {
        $why = 'searchctl --cpu did not answer.'
    }
} else {
    $tier = $Build
    if ($tier -ne 'portable' -and -not (Test-Path -LiteralPath (Join-Path $root "$tier\searchctl.exe") -PathType Leaf)) {
        [Console]::Error.Write("the archive carries no $tier build`n")
        exit 1
    }
    $why = 'as asked.'
}
if ($tier -eq 'portable') { $bins = $root } else { $bins = Join-Path $root $tier }
Write-Host "The $tier build is installed: $why"

# The document rule's state, noted before anything is copied into the
# folder -- before the binaries too: a folder that already holds rgy's
# programs is an installation, and its documents came from an install
# older than the record, so they must upgrade silently. Noted after the
# binaries, every first install would look like an upgrade and a user's
# own document would be overwritten as if it were rgy's.
$script:docRecord = Join-Path $InstallDir '.rgy-installed-docs'
$script:docInstallation = $false
foreach ($f in @('searchctl.exe', 'searchd.exe', 'rgy-autostart.exe', 'rgy-launch.exe',
                 'rgxy.exe', 'rgy.exe')) {
    if (Test-Path -LiteralPath (Join-Path $InstallDir $f)) { $script:docInstallation = $true }
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
foreach ($exe in @('searchctl.exe', 'searchd.exe', 'rgy-autostart.exe', 'rgxy.exe')) {
    $src = Join-Path $bins $exe
    if (-not (Test-Path -LiteralPath $src -PathType Leaf)) {
        # The same line and the same exit code the .sh twin prints: an
        # archive that does not carry a binary is a failed install, and
        # a pair of twins that answer that in two different words is a
        # pair nobody can compare.
        [Console]::Error.Write("no $exe in $asset`n")
        exit 1
    }
    Copy-Item -LiteralPath $src -Destination $InstallDir -Force
}
# Windows GUI-subsystem trampoline lives at the archive root (no SIMD tiers).
$launchHelper = Join-Path $root 'rgy-launch.exe'
if (Test-Path -LiteralPath $launchHelper -PathType Leaf) {
    Copy-Item -LiteralPath $launchHelper -Destination $InstallDir -Force
}
# The documents are the archive's own, and they are at its root: a tuned
# build's folder holds binaries and nothing else. They are looked for there
# first, and in the tree when the release packed them in a subdirectory.
#
# What becomes of each one: a target that is already there and is not
# rgy's is left alone and said -- measured on 2026-12-26, on both hosts: an
# install into a folder that held the user's own README.md, LICENSE and
# COPYING overwrote all three without a word. Everything copied goes on
# the new record, which names the root documents as `README.md` and the
# docs tree as `docs/<rel>`, both relative to the install directory, with
# `/` separators.
$newRecord = @()
$leftAlone = @()
foreach ($doc in @('README.md', 'MANUAL.md', 'FORMATS.md', 'COPYING', 'NOTICE',
                   'LICENSE', 'LICENSE-COMMERCIAL', 'PRIVACY.md')) {
    $src = Join-Path $root $doc
    if (-not (Test-Path -LiteralPath $src -PathType Leaf)) {
        $found = Find-InStaging $doc
        if ($found) { $src = $found.FullName }
    }
    if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { continue }
    $target = Join-Path $InstallDir $doc
    if (Test-Path -LiteralPath $target) {
        if (Test-RgyDocIsOurs $doc) {
            Copy-Item -LiteralPath $src -Destination $target -Force
            $newRecord += $doc
        } else {
            $leftAlone += $doc
        }
        continue
    }
    Copy-Item -LiteralPath $src -Destination $target -Force
    $newRecord += $doc
}

# The picture the README shows travels with it.
#
# The README points at it by a relative path, so an install that leaves it
# behind has a README with a hole in it -- and a README that shows nothing
# is a README that says less than the window does. The path inside the
# install is the one the README uses, so the link works where the README
# is. The tree is copied file by file, so a target that is not rgy's can
# be left alone, and the parent folder is made as needed.
$docs = Join-Path $root 'docs'
if (Test-Path $docs) {
    foreach ($file in @(Get-ChildItem -LiteralPath $docs -Recurse -File)) {
        $rel = [IO.Path]::GetRelativePath($docs, $file.FullName)
        $rel = $rel.Replace([IO.Path]::DirectorySeparatorChar, '/')
        $target = Join-Path (Join-Path $InstallDir 'docs') $rel
        if (Test-Path -LiteralPath $target) {
            if (Test-RgyDocIsOurs "docs/$rel") {
                New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
                Copy-Item -LiteralPath $file.FullName -Destination $target -Force
                $newRecord += "docs/$rel"
            } else {
                $leftAlone += "docs/$rel"
            }
            continue
        }
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
        Copy-Item -LiteralPath $file.FullName -Destination $target -Force
        $newRecord += "docs/$rel"
    }
}

# What the previous install put in and this release does not carry is
# taken out, with the folders of the dropped `docs/...` paths -- measured
# on 2026-12-26, on both hosts: an upgrade to a release that carried two
# documents fewer left the two old documents installed, and the uninstall
# then left them behind with the docs folder, so a folder that started
# empty did not return to empty.
$tookOut = 0
$dropped = @()
if (Test-Path -LiteralPath $script:docRecord -PathType Leaf) {
    foreach ($rel in @(Get-Content -LiteralPath $script:docRecord)) {
        if ([string]::IsNullOrWhiteSpace($rel)) { continue }
        if ($newRecord -ccontains $rel) { continue }
        $dropped += $rel
        $tookOut += Remove-RgyDocFile -Dir $InstallDir -rel $rel
    }
}
if ($dropped.Count -gt 0) {
    Remove-RgyDocFolders -Dir $InstallDir -lines $dropped
}
if ($tookOut -ne 0) {
    # The noun follows the count, as in the uninstall's still-holds
    # sentence -- measured on 2026-12-26 with the round-trip driver's fake
    # release: one dropped document printed "Took out 1 documents" on both
    # hosts.
    $word = if ($tookOut -eq 1) { 'document' } else { 'documents' }
    Write-Host ("Took out $tookOut $word the previous install put in " +
        "and this release does not carry.")
}

# The record is written by every install -- one path per line, relative to
# the install directory, in ordinal order with LF line endings and no BOM
# -- and removed when this one put in no document at all. WriteAllText
# with a BOM-less UTF8 encoding and `n is the LF the .sh twin's sort
# writes; Set-Content would write CRLF, a byte the twin does not write,
# and Sort-Object would sort in the culture's order and not the ordinal
# one the twin's LC_ALL=C sort writes.
if ($newRecord.Count -gt 0) {
    $sorted = [string[]]$newRecord
    [Array]::Sort($sorted, [StringComparer]::Ordinal)
    $text = ($sorted -join "`n") + "`n"
    [IO.File]::WriteAllText($script:docRecord, $text, [Text.UTF8Encoding]::new($false))
} else {
    Remove-Item -LiteralPath $script:docRecord -Force -ErrorAction SilentlyContinue
}

if ($leftAlone.Count -gt 0) {
    $sortedAlone = [string[]]$leftAlone
    [Array]::Sort($sortedAlone, [StringComparer]::Ordinal)
    $names = $sortedAlone -join ', '
    Write-Host ("Left alone, because they were there before rgy and are not rgy's: $names. " +
        "rgy's documents of those names are not installed.")
}

# user PATH (idempotent prepend)
#
# The entry goes into the PATH of the user, and not into the PATH of the
# machine: the shell the user opens reads the first one. The message says
# which of the two it wrote, the way the .sh twin names the profile file
# it wrote -- a pair of twins that answer the same question in two
# different words is a pair nobody can compare.
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if ($NoPath) {
    Write-Host "The PATH was left alone (-NoPath)."
} elseif (($userPath -split ';') -notcontains $InstallDir) {
    [Environment]::SetEnvironmentVariable('Path', "$InstallDir;$userPath", 'User')
    Write-Host "Added $InstallDir to the user PATH (open a new terminal to pick it up)." -ForegroundColor Yellow
} else {
    Write-Host "$InstallDir is already on the PATH."
}

# The command the project is named after.
#
# The alias travels with the release: it is the same binary under another
# name, and it is copied as the file the archive carries. On Windows a link
# is something only an administrator can make, so the archive carries the
# binary itself.
#
# The alias is optional. The four binaries above are the product, and an
# archive that does not carry the alias still installs them: an installer
# that aborts over a second name leaves a half-installed tree behind, and
# the .sh twin does not abort. It says the same thing this one says, and
# the install goes on.
# The alias is looked for where the archive keeps it: beside the binaries
# that were just installed first, then at the root, then anywhere in the
# tree when the release packed it in a subdirectory -- the way the .sh twin
# looks.
$aliasSrc = Join-Path $bins 'rgy.exe'
if (-not (Test-Path -LiteralPath $aliasSrc -PathType Leaf)) { $aliasSrc = Join-Path $root 'rgy.exe' }
if (-not (Test-Path -LiteralPath $aliasSrc -PathType Leaf)) {
    $found = Find-InStaging 'rgy.exe'
    $aliasSrc = if ($found) { $found.FullName } else { $null }
}
if ($aliasSrc) {
    Copy-Item -LiteralPath $aliasSrc -Destination $InstallDir -Force
    Write-Host "Added the rgy command: it runs searchctl."
} else {
    [Console]::Error.Write("the archive carries no rgy command: the install continues without it.`n")
}

# The staging directory goes last: the alias above is still in it.
Remove-Item $tmp -Force
Remove-Item $staging -Recurse -Force

# The daemon at login.
#
# The same action -Activate takes, through the same function: the autostart
# tool finds the daemon next to itself -- the two were just copied into the
# same directory -- and registers it with the tree it indexes. The entry
# goes into the user's own session: no administrator, no prompt, no dialog.
#
# This step is a convenience, and a failure here is not a reason to tell
# the user the install failed: by the time it runs, the daemon, the
# launcher, the alias and the PATH entry are all in place. So the step
# warns and the install finishes -- the .sh twin does the same, and an
# installer that aborted here would leave a half-installed tool behind
# and a non-zero exit on top of it.
if (-not $NoAutostart) {
    # A normal install ignores the code: the function has already said what
    # happened, and the install is complete with or without the daemon.
    $null = Invoke-RgyRegisterDaemon
}

Write-Host "Installed: searchctl, searchd, rgy-autostart and rgxy in $InstallDir" -ForegroundColor Green
