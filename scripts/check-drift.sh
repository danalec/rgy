#!/usr/bin/env bash
# check-drift.sh -- report vendored code that has drifted from upstream.
# Bash twin of scripts/check-drift.ps1 (same output bytes and exit codes).
# Checks each row in scripts/vendored-sources.tsv against a read-only upstream
# git checkout (tree blob hashes + upstream log; patch apply + byte match).
# Usage: bash scripts/check-drift.sh --upstream <path>
# Exits 1 on any drift or unpinned row, 0 otherwise.
set -uo pipefail

script_path=$0
case "$script_path" in
    /*|[A-Za-z]:[/\\]*) ;;
    *) script_path=$PWD/$script_path ;;
esac
# Normalize backslashes from Windows paths so directory cutting stays inside the repo.
script_path=$(printf '%s' "$script_path" | tr '\\' '/')
script_dir=${script_path%/*}
[ "$script_dir" = "$script_path" ] && script_dir=.
here=$(cd "$script_dir" && pwd)
repo_root=$(cd "$here/.." && pwd)
cd "$repo_root" || exit 1

ESC=$'\033'
C_RED="$ESC[31m"
C_GREEN="$ESC[32m"
C_YELLOW="$ESC[33m"
C_CYAN="$ESC[36m"
C_NONE="$ESC[0m"

# report <colour> <text> -- the report, on stdout.
report() {
    local color="$1"
    shift
    case "$color" in
        red)    printf '%s%s%s\n' "$C_RED" "$*" "$C_NONE" ;;
        green)  printf '%s%s%s\n' "$C_GREEN" "$*" "$C_NONE" ;;
        yellow) printf '%s%s%s\n' "$C_YELLOW" "$*" "$C_NONE" ;;
        cyan)   printf '%s%s%s\n' "$C_CYAN" "$*" "$C_NONE" ;;
        *)      printf '%s\n' "$*" ;;
    esac
}

# complaint <text> -- the complaints, on stderr.
complaint() {
    printf '%s%s%s\n' "$C_RED" "$*" "$C_NONE" >&2
}

# usage -- what the two scripts are for, in the same words in both.
usage() {
    report "" "check-drift --upstream <path to an upstream checkout>"
    report "" ""
    report "" "Reports vendored code that has fallen behind its upstream source:"
    report "" "for each row in scripts/vendored-sources.tsv, has the upstream moved"
    report "" "past the commit that row was taken from? Exits 1 on any drift or any"
    report "" "unpinned row, 0 otherwise."
}

# Print native Windows paths under Git Bash/WSL to match .ps1 output.
native_path() {
    local p="$1"
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -w "$p"
    elif command -v wslpath >/dev/null 2>&1; then
        case "$p" in
            /mnt/[a-z]/*) wslpath -w "$p" ;;
            *) printf '%s\n' "$p" ;;
        esac
    else
        printf '%s\n' "$p"
    fi
}

# Handle --help before option parsing.
. "$here/lib/options.sh"
if rgy_help_requested "$@"; then
    usage
    exit 0
fi

# Parse shared options; reject unknown flags identically to .ps1.
upstream=""
pin=0
for_value=""
rgy_read_options "pin=pin" "upstream=upstream for=for_value" "" "$@"

if [ "$pin" -eq 1 ] || [ -n "$for_value" ]; then
    complaint "--pin is gone: the pin column is written by scripts/sync-rgx-upstream.sh,"
    complaint "which pins every row to the commit the whole sync was taken from."
    complaint "Re-pin by running the sync."
    exit 1
fi

manifest="$here/vendored-sources.tsv"
if [ ! -f "$manifest" ]; then
    complaint "no manifest at $(native_path "$manifest")"
    exit 1
fi

if [ -z "$upstream" ]; then
    complaint "no -Upstream path given; this check needs a local upstream checkout to ask"
    complaint "  example: scripts/check-drift.ps1 --upstream ../rgx"
    complaint "          scripts/check-drift.sh --upstream ../rgx"
    exit 1
fi

# Fail if required tools are missing rather than silently passing.
for tool in git awk sed tr mktemp; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        complaint "check-drift: required tool not found: $tool"
        exit 1
    fi
done

upstream_dir=$(cd "$upstream" 2>/dev/null && pwd) || {
    complaint "no such directory: $upstream"
    exit 1
}
if [ ! -d "$upstream_dir/.git" ]; then
    complaint "$(native_path "$upstream_dir") is not a git checkout"
    exit 1
fi

# git helpers; callers inspect exit status where "not found" is expected.
upstream_is_commit() {
    git -C "$upstream_dir" rev-parse --verify -q "$1^{commit}" >/dev/null 2>&1
}

# The commits upstream made under a path since the pin.
upstream_log() {
    git -C "$upstream_dir" log --oneline --no-color "$1..HEAD" -- "$2" 2>/dev/null
}

# Files touched since the pin.
upstream_changed_files() {
    git -C "$upstream_dir" diff --name-only --no-color "$1..HEAD" -- "$2" 2>/dev/null
}

# Read the upstream blob from the pinned commit (ignores dirty working tree).
upstream_blob() {
    git -C "$upstream_dir" cat-file blob "$1:$2"
}

# Read this repo's blob from the index (ignores working-tree autocrlf).
repo_blob() {
    git -C "$repo_root" cat-file blob ":$1"
}

# Blob hash of an index entry.
repo_index_hash() {
    git -C "$repo_root" rev-parse --verify ":$1"
}

# True if the patch creates a new file rather than modifying an existing one.
patch_creates_file() {
    grep -q -E '^(--- /dev/null|new file mode)' "$1"
}

# Prints: ok | no-upstream-file | no-copy | not-in-index | does-not-apply | mismatch (byte-exact).
patch_verdict() {
    local patch_rel="$1" rel="$2" pin="$3"
    local work target creates=0 mine_hash patched_hash
    work=$(mktemp -d) || { printf 'mismatch'; return 0; }
    # Read the patch from the index; unstaged patches report not-in-index.
    if ! repo_blob "$patch_rel" > "$work/rgy.patch" 2>/dev/null; then
        rm -rf "$work"
        printf 'not-in-index'
        return 0
    fi
    if patch_creates_file "$work/rgy.patch"; then
        creates=1
    fi
    target="$work/$rel"
    mkdir -p "$(dirname "$target")" || { rm -rf "$work"; printf 'mismatch'; return 0; }
    # Fetch upstream blob unless the patch creates the file.
    if ! upstream_blob "$pin" "$rel" > "$target" 2>/dev/null; then
        rm -f "$target"
        if [ "$creates" -eq 0 ]; then
            rm -rf "$work"
            printf 'no-upstream-file'
            return 0
        fi
    fi
    # The copy in this repository, from the index.
    mine_hash=$(repo_index_hash "$rel" 2>/dev/null) || mine_hash=""
    if [ -z "$mine_hash" ]; then
        rm -rf "$work"
        printf 'no-copy'
        return 0
    fi
    # Apply in temp dir with core.autocrlf=false to preserve exact bytes.
    if ! ( cd "$work" && git -c core.autocrlf=false apply --recount --whitespace=nowarn rgy.patch ) >/dev/null 2>&1; then
        rm -rf "$work"
        printf 'does-not-apply'
        return 0
    fi
    # The copy and the patch have to agree about what the divergence is.
    patched_hash=$(git hash-object --no-filters -- "$target" 2>/dev/null) || patched_hash=""
    rm -rf "$work"
    # Reject empty hashes from git failures.
    if [ -n "$patched_hash" ] && [ -n "$mine_hash" ] && [ "$patched_hash" = "$mine_hash" ]; then
        printf 'ok'
    else
        printf 'mismatch'
    fi
}

# Compare upstream pinned commit vs. repo index by blob hash, skipping patched
# and excluded paths. Prints: missing|differs|fork|excluded: <path>.
tree_problems() {
    local up="$1" our="$2" pin="$3"
    local up_pairs our_pairs problems
    up_pairs=$(mktemp) || { printf 'error: the trees could not be compared\n'; return 1; }
    our_pairs=$(mktemp) || { rm -f "$up_pairs"; printf 'error: the trees could not be compared\n'; return 1; }
    # Normalize ls-tree (field 3) and ls-files (field 2) to "<hash>\t<path>".
    git -C "$upstream_dir" ls-tree -r "$pin" -- "$up" \
        | awk -F'\t' '{ split($1, f, " "); print f[3] "\t" $2 }' > "$up_pairs"
    git -C "$repo_root" ls-files -s -- "$our" \
        | awk -F'\t' '{ split($1, f, " "); print f[2] "\t" $2 }' > "$our_pairs"
    # Load exclusions and patch paths before comparing trees.
    problems="$(awk -F'\t' \
        -v exclfile="$excludes" -v patfile="$patch_paths" \
        -v upfile="$up_pairs" -v ourfile="$our_pairs" '
        function is_excluded(path,   i, n, parts) {
            for (i = 1; i <= ne; i++) {
                if (index(excl[i], "/") == 0) {
                    n = split(path, parts, "/")
                    if (parts[n] == excl[i]) { return 1 }
                } else if (index(path, excl[i]) == 1) { return 1 }
            }
            return 0
        }
        FILENAME == exclfile { excl[++ne] = $0; next }
        FILENAME == patfile { patched[$0] = 1; next }
        FILENAME == upfile {
            path = $2
            if (is_excluded(path) || (path in patched)) { next }
            up[path] = $1; uporder[++nup] = path; next
        }
        FILENAME == ourfile {
            path = $2
            if (is_excluded(path)) { exorder[++nex] = path; next }
            if (path in patched) { next }
            ours[path] = $1; ourorder[++nout] = path; next
        }
        END {
            for (i = 1; i <= nup; i++) {
                p = uporder[i]
                if (!(p in ours)) { print "missing: " p }
            }
            for (i = 1; i <= nup; i++) {
                p = uporder[i]
                if ((p in ours) && up[p] != ours[p]) { print "differs: " p }
            }
            for (i = 1; i <= nout; i++) {
                p = ourorder[i]
                if (!(p in up)) { print "fork: " p }
            }
            for (i = 1; i <= nex; i++) { print "excluded: " exorder[i] }
        }
    ' "$excludes" "$patch_paths" "$up_pairs" "$our_pairs")" \
        || { rm -f "$up_pairs" "$our_pairs"; printf 'error: the trees could not be compared\n'; return 1; }
    rm -f "$up_pairs" "$our_pairs"
    printf '%s\n' "$problems"
}

# --- the manifest ------------------------------------------------------------
# 5 TSV columns (rgx_path, upstream, pin, kind, note) plus "# exclude: <path>".
# \001 preserves empty fields for shell read (tabs collapse under IFS).
rows=$(mktemp) || exit 1
excludes=$(mktemp) || exit 1
patch_paths=$(mktemp) || exit 1
trap 'rm -f "$rows" "$excludes" "$patch_paths"' EXIT
awk -v exclfile="$excludes" '
    BEGIN { FS = "\t" }
    /^# exclude: / { print substr($0, 12) > exclfile; next }
    /^#/ { next }
    /^[[:space:]]*$/ { next }
    NF < 4 { next }
    {
        f1 = $1; f2 = $2; f3 = $3; f4 = $4; f5 = $5
        gsub(/^[[:space:]]+/, "", f1); gsub(/[[:space:]]+$/, "", f1)
        gsub(/^[[:space:]]+/, "", f2); gsub(/[[:space:]]+$/, "", f2)
        gsub(/^[[:space:]]+/, "", f3); gsub(/[[:space:]]+$/, "", f3)
        gsub(/^[[:space:]]+/, "", f4); gsub(/[[:space:]]+$/, "", f4)
        gsub(/^[[:space:]]+/, "", f5); gsub(/[[:space:]]+$/, "", f5)
        printf "%s\001%s\001%s\001%s\001%s\n", f1, f2, f3, f4, f5
    }
' "$manifest" > "$rows"

# Patched paths are excluded from tree diffing (checked by patch rows instead).
while IFS=$'\001' read -r rgx up pin kind note; do
    if [ "$kind" = "patch" ]; then
        printf '%s\n' "$up"
    fi
done < "$rows" > "$patch_paths"

total=$(grep -c . "$rows" || true)

report cyan "checking vendored drift against upstream at $(native_path "$upstream_dir")"

# --- the check ---------------------------------------------------------------
checked=0
drifted=0
unpinned=0
unpinned_rows=""

report "" ""
report cyan "[1/1] vendored trees and patches against their upstream source"

while IFS=$'\001' read -r rgx up pin kind note; do
    [ -n "$rgx" ] || continue
    if [ ! -e "$repo_root/$rgx" ]; then
        report red "  FAIL: $rgx: listed in the manifest but not in the tree"
        drifted=$((drifted + 1))
        continue
    fi
    if [ -z "$pin" ] || [ "$pin" = "-" ]; then
        report yellow "  UNPINNED: $rgx: no sync point recorded (the pin is \"$pin\")"
        unpinned=$((unpinned + 1))
        unpinned_rows="$unpinned_rows$rgx
"
        continue
    fi
    if ! upstream_is_commit "$pin"; then
        report yellow "  UNPINNED: $rgx: pin $pin is not a commit in the upstream checkout"
        unpinned=$((unpinned + 1))
        unpinned_rows="$unpinned_rows$rgx
"
        continue
    fi

    checked=$((checked + 1))
    if [ "$kind" = "tree" ]; then
        # Count both checks as a single drift per row.
        row_drifted=0
        commits="$(upstream_log "$pin" "$up")"
        n=$(printf '%s' "$commits" | grep -c . || true)
        if [ "$n" -gt 0 ]; then
            row_drifted=1
            report red "  FAIL: $rgx: upstream has moved since $pin ($n commit(s)):"
            printf '%s\n' "$commits" | while IFS= read -r line; do report red "    $line"; done
            files="$(upstream_changed_files "$pin" "$up")"
            if [ -n "$files" ]; then
                report red "    changed files:"
                printf '%s\n' "$files" | while IFS= read -r line; do report red "      $line"; done
            fi
        fi
        # Verify local copy matches upstream at the pin byte for byte.
        problems="$(tree_problems "$up" "$rgx" "$pin")"
        if [ -n "$problems" ]; then
            row_drifted=1
            report red "  FAIL: $rgx: the copy does not match upstream's tree at $pin:"
            printf '%s\n' "$problems" | while IFS= read -r line; do report red "    $line"; done
        fi
        drifted=$((drifted + row_drifted))
    elif [ "$kind" = "patch" ]; then
        verdict="$(patch_verdict "$rgx" "$up" "$pin")"
        case "$verdict" in
            ok) ;;
            no-upstream-file)
                report red "  FAIL: $rgx: upstream has no $up"
                drifted=$((drifted + 1))
                ;;
            no-copy)
                report red "  FAIL: $rgx: the patched file $up is not in the index (the gate reads the index, not the working tree)"
                drifted=$((drifted + 1))
                ;;
            not-in-index)
                report red "  FAIL: $rgx: the patch is not in the index (the gate reads the index, not the working tree)"
                drifted=$((drifted + 1))
                ;;
            does-not-apply)
                report red "  FAIL: $rgx: the patch no longer applies to upstream's current content of $up"
                drifted=$((drifted + 1))
                ;;
            mismatch)
                report red "  FAIL: $rgx: the copy does not match upstream's current content plus the patch"
                drifted=$((drifted + 1))
                ;;
        esac
    else
        report red "  FAIL: $rgx: unknown kind \"$kind\""
        drifted=$((drifted + 1))
    fi
done < "$rows"

if [ -n "$unpinned_rows" ]; then
    report yellow "  $unpinned row(s) have no recorded sync point:"
    printf '%s' "$unpinned_rows" | while IFS= read -r line; do report yellow "    - $line"; done
    report yellow "    pin one with: scripts/sync-rgx-upstream.sh --upstream <path>"
fi

report "" ""
if [ "$unpinned" -gt 0 ] || [ "$drifted" -gt 0 ]; then
    n=$((drifted + unpinned))
    report red "vendored drift: $n outstanding ($drifted drifted, $unpinned unpinned); $checked of $total row(s) checked"
    exit 1
fi
report green "ok: $total row(s) checked, no drift"
exit 0
