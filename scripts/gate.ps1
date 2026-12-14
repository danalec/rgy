# The gate: the checks this repository is held to, in one command, with the
# build in front of the tests.
#
# It exists because the order matters. The e2e suite runs the binaries, and
# it refuses a binary older than the source it was built from -- so
# `cargo test --workspace` alone fails with a message about a stale binary
# that says nothing about whether the change is wrong. The gate builds
# first, and the failure it reports is the one the change made.
#
# Every step runs even when one of them fails: a gate that stopped at the
# first red would report one thing per run, and the reason to have one
# command is to learn everything it can tell in a single pass. The exit
# code is the answer -- 0 only when every step was 0 -- and the last line
# says the same thing in the log.
#
# It takes no options. A gate with a switch that skips a step is a gate
# that passes without having gated, so an argument it does not know is
# refused, with the same words and the same exit code as the twin in
# scripts/gate.sh.

if ($args.Count -gt 0) {
    [Console]::Error.Write("gate takes no options: $($args -join ' ')`n")
    exit 2
}

$here = $PSScriptRoot
$root = Split-Path -Parent $here
$logs = Join-Path $root 'target/gate'
New-Item -ItemType Directory -Force -Path $logs | Out-Null
Push-Location -LiteralPath $root

# The contracts check is a python program, and the two platforms spell
# their interpreter differently: the twin asks for `python3` first and so
# does this, so the same machine answers both the same way.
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

# The steps, in the order the answer to a red one is cheapest to act on:
# a file that is not formatted is a second, a contract that does not
# resolve is a link, a lint is a line, a build that does not compile is
# the change, a test that fails is the change's behaviour, and a window
# that has become slow to open is the last thing to look at -- which is
# why the startup budget is measured last, on a machine that has finished
# building and testing.
$codes = [ordered]@{}
$names = @('fmt', 'contracts', 'clippy', 'build', 'test', 'names', 'perf')
$bodies = @(
    { cargo fmt --all -- --check },
    { },
    { cargo clippy --release --workspace --all-targets -- -D warnings },
    { cargo build --release --workspace },
    { cargo test --release --locked --workspace },
    { & $python 'scripts/check-names.py' },
    { & $python 'scripts/check-perf.py' }
)

for ($i = 0; $i -lt $names.Count; $i++) {
    $name = $names[$i]
    Write-Output "=== $name ==="
    if ($name -eq 'contracts') {
        # The contract check is about the **repository**: it derives the
        # pair table and the set of contracts from `git ls-files`, and a
        # tree that is a copy — a tarball unpacked on another machine, with
        # no `.git` — is not the repository. It is run where it can be
        # judged, and said out loud where it cannot: a step that passed in
        # silence would be a gate that did not gate.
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
    # Streamed as it happens, and kept: the `test=` step's own log is what
    # the count line below is read out of.
    & $bodies[$i] 2>&1 | Tee-Object -FilePath $log | Out-Host
    $code = $LASTEXITCODE
    $codes[$name] = $code
    Write-Output "$name=$code"
}

# The count, in the one format both twins print: a suite's summary is
# `test result: ok. N passed; M failed; K ignored; ...`, so the numbers
# are the token before each of those words, summed over the suites.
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
