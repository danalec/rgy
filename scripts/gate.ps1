# gate.ps1 -- run repository checks with build before tests.
# Runs every step even after a failure; exits 0 only if all pass.
# Takes no options (matches scripts/gate.sh).

if ($args.Count -gt 0) {
    [Console]::Error.Write("gate takes no options: $($args -join ' ')`n")
    exit 2
}

$here = $PSScriptRoot
$root = Split-Path -Parent $here
$logs = Join-Path $root 'target/gate'
New-Item -ItemType Directory -Force -Path $logs | Out-Null
Push-Location -LiteralPath $root

# Prefer python3, falling back to python (matches gate.sh).
$python = $null
foreach ($candidate in @('python3', 'python')) {
    if (Get-Command $candidate -ErrorAction SilentlyContinue) {
        $python = $candidate
        break
    }
}
if (-not $python) {
    [Console]::Error.Write("no python on the PATH: the contracts check needs one`n")
    Pop-Location
    exit 2
}

# Steps ordered cheapest-first, with startup perf last on an idle machine.
# The suite runs to the end: cargo stops at the first test binary that fails unless it is
# told not to, and the COUNT below would then be a count of the suites it happened to reach.
$codes = [ordered]@{}
$names = @('fmt', 'contracts', 'clippy', 'build', 'test', 'names', 'perf')
$bodies = @(
    { cargo fmt --all -- --check },
    { },
    { cargo clippy --release --workspace --all-targets -- -D warnings },
    { cargo build --release --workspace },
    { cargo test --release --locked --workspace --no-fail-fast },
    { & $python 'scripts/check-names.py' },
    { & $python 'scripts/check-perf.py' }
)

for ($i = 0; $i -lt $names.Count; $i++) {
    $name = $names[$i]
    Write-Output "=== $name ==="
    if ($name -eq 'contracts') {
        # Contract check relies on `git ls-files`; skip explicitly when no .git exists.
        if (Test-Path -LiteralPath (Join-Path $root '.git')) {
            & $python 'scripts/check-egm-contracts.py' 2>&1 |
                Tee-Object -FilePath (Join-Path $logs 'contracts.log') | Out-Host
            $codes[$name] = $LASTEXITCODE
        } else {
            Write-Output "skipped: this tree has no .git, and the contract check is the repository's"
            $codes[$name] = 0
        }
        Write-Output "$name=$($codes[$name])"
        continue
    }
    $log = Join-Path $logs "$name.log"
    # Stream output and save log (test.log feeds the summary count below).
    & $bodies[$i] 2>&1 | Tee-Object -FilePath $log | Out-Host
    $code = $LASTEXITCODE
    $codes[$name] = $code
    Write-Output "$name=$code"
}

# Sum cargo test summary lines in the format shared with gate.sh.
$passed = 0
$failed = 0
$ignored = 0
$suites = 0
$test_log = Join-Path $logs 'test.log'
if (Test-Path -LiteralPath $test_log) {
    foreach ($line in Get-Content -LiteralPath $test_log) {
        if ($line -match '^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored') {
            $suites++
            $passed += [int]$Matches[2]
            $failed += [int]$Matches[3]
            $ignored += [int]$Matches[4]
        }
    }
}
Write-Output "COUNT: passed=$passed failed=$failed ignored=$ignored suites=$suites"

$red = @($codes.Values | Where-Object { $_ -ne 0 }).Count
$gate = if ($red -eq 0) { 0 } else { 1 }
Write-Output "gate=$gate"
Pop-Location
exit $gate
