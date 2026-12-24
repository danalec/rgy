#!/usr/bin/env bash
# gate.sh -- run repository checks with build before tests.
# Runs every step even after a failure; exits 0 only if all pass.
# Takes no options (matches scripts/gate.ps1).
set -u

if [ "$#" -gt 0 ]; then
  printf 'gate takes no options: %s\n' "$*" >&2
  exit 2
fi

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(dirname -- "$here")
logs="$root/target/gate"
mkdir -p "$logs"
cd "$root" || exit 1

# Prefer python3, falling back to python (matches gate.ps1).
python=""
for candidate in python3 python; do
  if command -v "$candidate" >/dev/null 2>&1; then
    python=$candidate
    break
  fi
done
if [ -z "$python" ]; then
  printf 'no python on the PATH: the contracts check needs one\n' >&2
  exit 2
fi

# Steps ordered cheapest-first. Use PIPESTATUS[0] so tee cannot mask failures.
gate=0
step() {
  name=$1
  shift
  printf '=== %s ===\n' "$name"
  "$@" 2>&1 | tee "$logs/$name.log"
  code=${PIPESTATUS[0]}
  if [ "$code" -ne 0 ]; then
    gate=1
  fi
  printf '%s=%s\n' "$name" "$code"
}

step fmt cargo fmt --all -- --check
# Contract check relies on `git ls-files`; skip explicitly when no .git exists.
if [ -d "$root/.git" ]; then
  step contracts "$python" scripts/check-egm-contracts.py
else
  printf '=== contracts ===\n'
  printf 'skipped: this tree has no .git, and the contract check is the repository%s\n' "'s"
  printf 'contracts=0\n'
fi
step clippy cargo clippy --release --workspace --all-targets -- -D warnings
step build cargo build --release --workspace
# The suite runs to the end: cargo stops at the first test binary that fails unless it is
# told not to, and the COUNT below would then be a count of the suites it happened to reach.
step test cargo test --release --locked --workspace --no-fail-fast
# Run name-search budget after build and before perf measurement.
step names "$python" scripts/check-names.py
# Run startup budget last on an otherwise idle machine.
step perf "$python" scripts/check-perf.py

# Sum cargo test summary lines in the format shared with gate.ps1.
awk '/^test result: (ok|FAILED)\./ {
       suites++
       for (i = 1; i <= NF; i++) {
         if ($(i + 1) ~ /^passed;/)  passed  += $i
         if ($(i + 1) ~ /^failed;/)  failed  += $i
         if ($(i + 1) ~ /^ignored;/) ignored += $i
       }
     }
     END {
       printf "COUNT: passed=%d failed=%d ignored=%d suites=%d\n",
              passed, failed, ignored, suites
     }' "$logs/test.log"

printf 'gate=%s\n' "$gate"
exit "$gate"
