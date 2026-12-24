#!/usr/bin/env bash
# publish-crates.sh -- publish workspace crates to crates.io in dependency
# order (twin of scripts/publish-crates.ps1).
#
# Order is computed by scripts/publish-plan.py. Publishing uses --publish
# (rate-limit/429 retry handling) and --wait (API + sparse index visibility)
# before advancing to dependents. Needs CARGO_REGISTRY_TOKEN unless --dry-run.
#
# Usage:
#   bash scripts/publish-crates.sh --dry-run
#   bash scripts/publish-crates.sh
set -uo pipefail

script_path=$0
case "$script_path" in
    /*|[A-Za-z]:[/\\]*) ;;
    *) script_path=$PWD/$script_path ;;
esac
script_path=$(printf '%s' "$script_path" | tr '\\' '/')
script_dir=${script_path%/*}
[ "$script_dir" = "$script_path" ] && script_dir=.
here=$(cd "$script_dir" && pwd)
repo_root=$(cd "$here/.." && pwd)
cd "$repo_root" || exit 1

# Match PowerShell Write-Host line endings (CRLF on Windows, LF on Unix).
if command -v cygpath >/dev/null 2>&1 || command -v wslpath >/dev/null 2>&1; then
    eol=$'\r\n'
else
    eol=$'\n'
fi

# say <text> -- print line with twin-matched EOL.
say() {
    printf '%s%s' "$1" "$eol"
}

dry_run=0

# usage -- print CLI help matching the PowerShell twin.
usage() {
    printf '%s\n' "publish-crates [--dry-run]"
    printf '\n'
    printf '%s\n' \
        "Publishes this repository's crates to crates.io in an order that keeps" \
        "every published crate installable: a crate goes out after every crate" \
        "it depends on, because crates.io resolves a dependency when a crate is" \
        "INSTALLED and not when it is published. The order is computed from the" \
        "manifests themselves (scripts/publish-plan.py), so it cannot be" \
        "forgotten." \
        "" \
        "A real run needs CARGO_REGISTRY_TOKEN in the environment. The vendored" \
        "rgx trees go out under this repository's own names, patches and all." \
        "" \
        "Exits 0 when every crate the plan names is published, 1 when the run" \
        "stops before that."
}

# Handle --help / -h before strict option parsing.
. "$here/lib/options.sh"
if rgy_help_requested "$@"; then
    usage
    exit 0
fi

# Reject unknown options via shared helper (exit 2).
rgy_read_options "dryrun=dry_run" "" "" "$@"

# Compute plan via shared helper so both twins emit the same order.
py=${RGY_PYTHON:-}
if [ -z "$py" ]; then
    for candidate in python3 python; do
        if command -v "$candidate" >/dev/null 2>&1; then
            py=$candidate
            break
        fi
    done
fi
[ -n "$py" ] || { echo "publish-crates: no python found; set RGY_PYTHON" >&2; exit 1; }

plan=$("$py" scripts/publish-plan.py)
plan_code=$?
say "crates.io publish plan for rgy"
if [ "$plan_code" -ne 0 ]; then
    # Plan failed; print diagnostics to stderr and abort.
    printf '%s\n' "$plan" >&2
    echo "publish-crates: the plan failed; nothing was published" >&2
    exit "$plan_code"
fi
printf '%s\n' "$plan" | while IFS= read -r line; do say "$line"; done

if [ "$dry_run" -eq 1 ]; then
    say "dry run: nothing was published"
    exit 0
fi

if [ -z "${CARGO_REGISTRY_TOKEN:-}" ]; then
    echo "publish-crates: CARGO_REGISTRY_TOKEN is not set; nothing was published" >&2
    exit 1
fi

published=0
# Use process substitution, not a pipe, so exit 1 terminates this script.
while IFS= read -r line; do
    case "$line" in
        "  publish "*) ;;
        *) continue ;;
    esac
    name=$(printf '%s' "$line" | awk '{print $2}')
    version=$(printf '%s' "$line" | awk '{print $3}')
    say "publishing $name $version"
    if ! "$py" scripts/publish-plan.py --publish "$name:$version"; then
        echo "publish-crates: $name $version was not published; nothing after it was" >&2
        exit 1
    fi
    # Wait for index visibility before publishing dependent crates.
    if ! "$py" scripts/publish-plan.py --wait "$name:$version"; then
        echo "publish-crates: $name $version did not reach the registry; stopped" >&2
        exit 1
    fi
    say "published $name $version"
    published=$((published + 1))
done < <(printf '%s\n' "$plan")

say "published $published crate(s)"
