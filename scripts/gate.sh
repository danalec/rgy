#!/usr/bin/env bash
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
# scripts/gate.ps1.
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

# The contracts check is a python program, and the two platforms spell
# their interpreter differently: the twin asks for `python3` first and so
# does this, so the same machine answers both the same way.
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

# The steps, in the order the answer to a red one is cheapest to act on:
# a file that is not formatted is a second, a contract that does not
# resolve is a link, a lint is a line, a build that does not compile is
# the change, and a test that fails is the change's behaviour.
#
# `PIPESTATUS[0]` and not `$?`: the pipe is `tee`'s, and `tee` succeeds at
# having copied a failure.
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
# The contract check is about the **repository**: it derives the pair table
# and the set of contracts from `git ls-files`, and a tree that is a copy —
# a tarball unpacked on another machine, with no `.git` — is not the
# repository. It is run where it can be judged, and said out loud where it
# cannot: a step that passed in silence would be a gate that did not gate.
if [ -d "$root/.git" ]; then
  step contracts "$python" scripts/check-egm-contracts.py
else
  printf '=== contracts ===\n'
  printf 'skipped: this tree has no .git, and the contract check is the repository%s\n' "'s"
  printf 'contracts=0\n'
fi
step clippy cargo clippy --release --workspace --all-targets -- -D warnings
step build cargo build --release --workspace
step test cargo test --release --locked --workspace
# The name-search budget: the p90 of a query over ten thousand names, taken
# cold. It builds the engine's own example, so it comes after the build and
# before the startup measurement, which wants the machine to itself.
step names "$python" scripts/check-names.py
# The startup budget, last: a window that has become slow to open is the
# last thing to look at, and the measurement wants a machine that has
# finished building and testing. One implementation of the arithmetic
# (scripts/check-perf.py), called the way the contracts step is.
step perf "$python" scripts/check-perf.py

# The count, in the one format both twins print: a suite's summary is
# `test result: ok. N passed; M failed; K ignored; ...`, so the numbers
# are the token before each of those words, summed over the suites.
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
