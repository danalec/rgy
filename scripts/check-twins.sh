#!/usr/bin/env bash
# check-twins.sh -- verify every .ps1 has a .sh twin and both reject an
# unknown option with identical output and exit code. Unix-only (needs pwsh);
# excludes scripts/lib/.

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# The option neither script knows.
PROBE="--rgy-nonsense"

# Where pwsh lives. The GitHub runners ship it, and the box has it.
PWSH="${PWSH:-pwsh}"

if ! command -v "$PWSH" >/dev/null 2>&1; then
    echo "pwsh is not on the PATH: the twins cannot be compared without it" >&2
    exit 1
fi

echo "the repo:   $ROOT"
echo "the probe:  $PROBE (an option no script knows)"
echo "the twins:  bash and $($PWSH -NoProfile -Command '$PSVersionTable.PSVersion.ToString()')"
echo

# Strip ANSI escapes, repo path, and trailing whitespace before diffing.
normalize() {
    sed -e 's/\x1b\[[0-9;]*[A-Za-z]//g' \
        -e "s#$ROOT#<repo>#g" \
        -e 's/[[:space:]]*$//'
}

pairs=()
lone_ps1=()

for sh in scripts/*.sh install.sh; do
    [ -f "$sh" ] || continue
    base="${sh%.sh}"
    if [ -f "${base}.ps1" ]; then
        pairs+=("$base")
    fi
done

for ps1 in scripts/*.ps1 install.ps1; do
    [ -f "$ps1" ] || continue
    base="${ps1%.ps1}"
    if [ ! -f "${base}.sh" ]; then
        lone_ps1+=("$base")
    fi
done

fail=0
rows=""

for base in "${pairs[@]}"; do
    sh_out="$(bash "${base}.sh" "$PROBE" 2>&1)"
    sh_rc=$?
    ps_out="$("$PWSH" -NoProfile -File "${base}.ps1" "$PROBE" 2>&1)"
    ps_rc=$?

    a="$(printf '%s' "$sh_out" | normalize)"
    b="$(printf '%s' "$ps_out" | normalize)"

    if [ "$a" = "$b" ] && [ "$sh_rc" = "$ps_rc" ]; then
        verdict="ok"
    else
        verdict="DIVERGE"
        fail=1
    fi

    printf -v row '  %-34s rc %s/%s  %s\n' "${base#scripts/}" "$sh_rc" "$ps_rc" "$verdict"
    rows="${rows}${row}"

    if [ "$verdict" = "DIVERGE" ]; then
        echo "=== ${base}: the twins do not agree"
        echo "--- the .sh says (exit $sh_rc):"
        printf '%s\n' "$a"
        echo "--- the .ps1 says (exit $ps_rc):"
        printf '%s\n' "$b"
        echo
    fi
done

echo "the pairs:"
printf '%s' "$rows"

if [ "${#lone_ps1[@]}" -gt 0 ]; then
    echo
    echo "a .ps1 with no .sh beside it:"
    for base in "${lone_ps1[@]}"; do
        echo "  ${base#scripts/}"
    done
    fail=1
fi

echo
if [ "$fail" -eq 0 ]; then
    echo "the twins agree: ${#pairs[@]} pairs, the same text and the same exit code"
else
    echo "the twins do not agree" >&2
fi

exit "$fail"
