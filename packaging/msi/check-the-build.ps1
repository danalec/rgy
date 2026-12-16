# check-the-build.ps1 -- prove that an installed rgy holds the build its
# machine runs.
#
#   pwsh -File packaging/msi/check-the-build.ps1 -Dir "C:\Program Files\rgy"
#
# The x86_64 MSI carries all three builds and installs one; which one is
# decided inside the installer, on the machine it runs on. So the check
# asks the installed searchctl.exe, which knows the rule, and holds the
# files to its answer: on a machine that runs a tuned build, the build's
# folder is installed beside the root's binaries and each root binary is
# byte for byte that build's; on a machine that runs the portable build,
# no tuned folder is there at all.
param([Parameter(Mandatory = $true)][string]$Dir)

$ErrorActionPreference = 'Stop'
$binaries = @('searchctl.exe', 'searchd.exe', 'rgy-autostart.exe', 'rgxy.exe', 'rgy.exe')

$tier = (& (Join-Path $Dir 'searchctl.exe') --cpu | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or $tier -notin @('portable', 'avx2', 'znver4')) {
    throw "the installed searchctl.exe did not name a build: '$tier'"
}

if ($tier -eq 'portable') {
    foreach ($other in @('avx2', 'znver4')) {
        if (Test-Path -LiteralPath (Join-Path $Dir $other)) {
            throw "the machine runs the portable build and the package installed a $other folder"
        }
    }
    Write-Host 'the machine runs the portable build; the package installed it, and no tuned folder'
    return
}

foreach ($binary in $binaries) {
    $from = Join-Path $Dir "$tier\$binary"
    $to = Join-Path $Dir $binary
    if (-not (Test-Path -LiteralPath $from -PathType Leaf)) {
        throw "the machine runs the $tier build and the package installed no $tier\$binary"
    }
    if ((Get-FileHash -LiteralPath $from -Algorithm SHA256).Hash -ne (Get-FileHash -LiteralPath $to -Algorithm SHA256).Hash) {
        throw "the installed $binary is not the $tier build's byte"
    }
}
Write-Host "the machine runs the $tier build; the package installed it at the root, all five binaries"
