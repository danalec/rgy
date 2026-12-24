#!/usr/bin/env bash
# apply-vendored-edits.sh -- apply scripts/rgx-local-patches/*.patch on top
# of upstream rgx HEAD blobs (twin of scripts/apply-vendored-edits.ps1).
#
# Usage:
#   scripts/apply-vendored-edits.sh [--upstream <path>] [--dry-run]
#
# Idempotent: applies only local patches (no source rewrites).
# Exit codes: 0 all patches applied, 1 at least one failed.

set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)

upstream=""
dry_run=0

# usage -- print CLI help matching the PowerShell twin.
usage() {
    printf '%s\n' "apply-vendored-edits [--upstream <path>] [--dry-run]"
    printf '\n'
    printf '%s\n' \
        "Applies rgy's own divergences to the vendored rgx trees: every patch" \
        "under scripts/rgx-local-patches/ goes on top of the copy of upstream's" \
        "file, so the vendored tree carries rgy's fixes and nothing else." \
        "The copy is a copy — the script does not rewrite it." \
        "" \
        "Exits 0 when every patch applies, 1 when one does not."
}

# Handle --help / -h before strict option parsing.
. "$here/lib/options.sh"
if rgy_help_requested "$@"; then
    usage
    exit 0
fi

# Reject unknown options via shared helper (exit 2).
rgy_read_options "dryrun=dry_run" "upstream=upstream" "" "$@"

if [ -z "$upstream" ]; then
    # Relative to repo root; printed verbatim to match the PowerShell twin.
    upstream="../rgx"
fi
if [ ! -d "$upstream/.git" ]; then
    echo "no upstream checkout at $upstream" >&2
    echo "  pass --upstream <path to an rgx checkout>" >&2
    exit 1
fi
upstream_abs="$(cd "$upstream" && pwd)"

patch_dir="$here/rgx-local-patches"
if [ ! -d "$patch_dir" ]; then
    echo "no patch directory at $patch_dir" >&2
    exit 1
fi

applied=0; failed=0; unchanged=0

echo "applying rgy's local divergences to the vendored rgx crates"
echo "  upstream: $upstream"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

while IFS= read -r patch_file; do
    [ -n "$patch_file" ] || continue
    rel="${patch_file#"$patch_dir"/}"
    rel="${rel%.patch}"
    upstream_file="$upstream_abs/$rel"
    vendored_file="$repo/$rel"

    if ! git -C "$upstream_abs" cat-file -e "HEAD:$rel" 2>/dev/null; then
        printf '  %-58s FAILED: upstream no longer has this file\n' "$rel"
        failed=$((failed + 1))
        continue
    fi

    # Patch upstream HEAD blob (not working tree) in scratch dir to avoid autocrlf mismatches.
    rm -rf "$work/tree"
    mkdir -p "$work/tree/$(dirname "$rel")"
    git -C "$upstream_abs" cat-file blob "HEAD:$rel" > "$work/tree/$rel"

    # Disable autocrlf in the external scratch dir so git apply keeps LF.
    if ! (cd "$work/tree" && git -c core.autocrlf=false apply --check --recount --whitespace=nowarn "$patch_file" >/dev/null 2>&1); then
        printf '  %-58s FAILED: the patch does not apply to upstream'"'"'s current file\n' "$rel"
        failed=$((failed + 1))
        continue
    fi
    if ! (cd "$work/tree" && git -c core.autocrlf=false apply --recount --whitespace=nowarn "$patch_file" >/dev/null 2>&1); then
        printf '  %-58s FAILED: the patch applied to the check but not to the file\n' "$rel"
        failed=$((failed + 1))
        continue
    fi

    if [ -f "$vendored_file" ] && cmp -s "$work/tree/$rel" "$vendored_file"; then
        printf '  %-58s unchanged\n' "$rel"
        unchanged=$((unchanged + 1))
        continue
    fi

    if [ "$dry_run" = 1 ]; then
        printf '  %-58s would update\n' "$rel"
    else
        mkdir -p "$(dirname "$vendored_file")"
        cp "$work/tree/$rel" "$vendored_file" || { failed=$((failed + 1)); continue; }
        printf '  %-58s updated\n' "$rel"
    fi
    applied=$((applied + 1))
done < <(find "$patch_dir" -name '*.patch' -type f | sort)

echo ""
if [ "$failed" -gt 0 ]; then
    echo "$applied applied, $unchanged unchanged, $failed failed"
    exit 1
fi
echo "$applied applied, $unchanged unchanged, 0 failed"
exit 0
