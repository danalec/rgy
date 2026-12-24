#!/usr/bin/env bash
# smoke-serve.sh -- query `rgx --serve` plainly and with `-c` for parity
# (twin of scripts/smoke-serve.ps1).
#
# Usage:
#   bash scripts/smoke-serve.sh [--bin <path>] <dir>
#
# Binary lookup: --bin, RGX_BIN, sibling rgx checkout, or local target/release.
# Exits with --serve's exit code, or 1 if no rgx binary is found.

set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo_root="$(cd "$here/.." && pwd)"

# Parse [--bin <path>] <dir>; reject unknown options and extra positionals.
. "$here/lib/options.sh"
bin=""
rgy_read_options "" "bin=bin" "dir=dir" "$@"

# Resolve rgx binary: --bin / RGX_BIN, sibling checkout, then local build.
if [ -z "$bin" ] && [ -n "${RGX_BIN:-}" ]; then
    bin="$RGX_BIN"
fi
if [ -n "$bin" ]; then
    if [ ! -x "$bin" ]; then
        echo "no rgx binary at $bin; build it first: cargo build --release" >&2
        exit 1
    fi
else
    bin=""
    for candidate in \
        "$(dirname "$repo_root")/rgx/target/release/rgx" \
        "$(dirname "$repo_root")/rgx/target/release/rgx.exe" \
        "$repo_root/target/release/rgx" \
        "$repo_root/target/release/rgx.exe"; do
        if [ -x "$candidate" ]; then
            bin="$candidate"
            break
        fi
    done
    if [ -z "$bin" ]; then
        echo "no rgx binary: build it first: cargo build --release" >&2
        exit 1
    fi
fi

# Escape backslashes and double quotes for JSON string values.
json_str() {
    printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
}

# Emit JSON null when no directory argument was provided (matches .ps1 twin).
if [ "${dir+set}" = "set" ]; then
    dir_json="\"$(json_str "$dir")\""
else
    dir_json='null'
fi

# Send two LF-terminated JSONL requests matching the .ps1 twin.
{
    printf '["needle",%s]\n' "$dir_json"
    printf '["-c","needle",%s]\n' "$dir_json"
} | "$bin" --serve
