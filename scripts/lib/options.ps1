# Shared option parser for scripts/*.ps1 (twin of scripts/lib/options.sh).
# Rejects unknown options (exit 2) so typos like --dry-run cannot run for real.
#
#   --dry-run / -DryRun       switch (case/dash-insensitive)
#   --version X / -Version:X  value (next arg or after ':')
#   --queries X               repeatable when target variable ends with []
#
# Sets matched variables in the caller's scope (Scope 1):
#   Read-RgyOptions -Switches @{ "dryrun" = "DryRun" } `
#                   -Values   @{ "version" = "Version" } `
#                   -Positionals @{} -Arguments $args

function Test-RgyHelp {
    param(
        [object[]]$Arguments = @()
    )

    # Match -h, --help, and -Help anywhere on the command line.
    foreach ($argument in $Arguments) {
        $key = (([string]$argument) -replace '^-{1,2}', '' -replace '[-_]', '').ToLowerInvariant()
        if ($key -eq 'h' -or $key -eq 'help') { return $true }
    }
    return $false
}

function Get-RgyPositional {
    param(
        [System.Collections.IDictionary]$Table = @{},
        [int]$Index = 0
    )

    # Iterated in key order; pass an [ordered]@{} for multiple positionals.
    $at = 0
    foreach ($key in $Table.Keys) {
        if ($at -eq $Index) { return [string]$Table[$key] }
        $at++
    }
    return ""
}

function Read-RgyOptions {
    param(
        [hashtable]$Switches = @{},
        [hashtable]$Values = @{},
        # Ordered slot map; empty means any non-option arg is an error.
        [System.Collections.IDictionary]$Positionals = @{},
        # Accept object[] because -Command splits comma-joined args into arrays.
        [object[]]$Arguments = @()
    )

    # Emit LF (not CRLF) to match the bash twin byte-for-byte.
    function Write-RgyRefusal([string]$text) {
        [Console]::Error.Write("$text`n")
    }

    $lists = @{}
    $slot = 0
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
        # Strip leading dashes, internal -/_, and lowercase.
        $key = ($name -replace '^-{1,2}', '' -replace '[-_]', '').ToLowerInvariant()
        if ($Switches.ContainsKey($key)) {
            if ($haveValue) {
                # Switches reject inline values (e.g. -DryRun:$false).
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
                $raw = $Arguments[$at + 1]
                $value = if ($raw -is [string]) { $raw } else { (@($raw) | ForEach-Object { [string]$_ }) -join "," }
                $at++
            }
            $target = [string]$Values[$key]
            if ($target.EndsWith("[]")) {
                # Collect repeated occurrences when target ends with [].
                $base = $target.Substring(0, $target.Length - 2)
                if (-not $lists.ContainsKey($base)) { $lists[$base] = @() }
                $lists[$base] = @($lists[$base]) + @($value)
            } else {
                Set-Variable -Name $target -Value $value -Scope 1
            }
            $at++
        } else {
            # Keep raw token for positionals so Windows paths with ':' stay intact.
            $target = ""
            if (-not $written.StartsWith('-')) {
                $target = Get-RgyPositional $Positionals $slot
                if (-not [string]::IsNullOrEmpty($target)) { $slot++ }
            }
            if ([string]::IsNullOrEmpty($target)) {
                Write-RgyRefusal "unknown option: $written"
                exit 2
            }
            Set-Variable -Name $target -Value $written -Scope 1
            $at++
        }
    }

    foreach ($name in $lists.Keys) {
        Set-Variable -Name $name -Value $lists[$name] -Scope 1
    }
}
