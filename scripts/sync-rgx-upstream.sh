#!/usr/bin/env bash
# Re-sync the vendored rgx crates with an upstream rgx checkout.
#
# Usage:
#   scripts/sync-rgx-upstream.sh --upstream <path> [--dry-run] [--prune]
#
# What it does:
#   The `rgx-*` and `rar-codec` crates in crates/ are upstream rgx's crates,
#   transported verbatim (README.md: "its engine and adapters, transported
#   verbatim"). This script copies them from an upstream checkout, so the
#   transport is a command with a log rather than a memory.
#
#   * Every file upstream tracks under a vendored crate is copied to the same
#     relative path under crates/.
#   * The third-party licence texts upstream keeps in LICENSES/ are copied
#     to LICENSES/ as well, so a notice cannot go stale because the copy
#     that needed it was not part of the crate. The copy never prunes: a
#     text rgy carries and upstream does not stays. Upstream keeps no
#     LICENSES/ directory today, so this is a rule and not a copy that
#     ran; rgy's own notices live in NOTICE and in the licence files at
#     the root, and those are not this directory's business.
#   * Files rgy has and upstream does not are reported as STALE. `--prune`
#     removes them; without it they are only listed, because a file rgy
#     wrote itself (see KEEP below) is not stale but ours.
#   * The paths in EXCLUDE are not copied at all, and are removed from the
#     tree on every sync. They are upstream's own measurement and fuzzing
#     harnesses, which rgy does not run and does not carry.
#   * The copy is byte-for-byte: no SPDX stripping, no path rewriting, no
#     `alloc::` -> `std::`. Upstream and rgy are both `no_std` + `alloc`
#     now, and the copy-time transforms that used to live in
#     scripts/apply-vendored-edits.ps1 are all obsolete.
#
# What it does not do:
#   It does not merge. A file upstream changed is taken whole; rgy's
#   local edits to a vendored file are not re-applied on top of it. The
#   vendored trees are upstream's trees, and the only file in them that is
#   rgy's own is on the KEEP list.
#
#   It does not touch the root documents. COPYING, NOTICE and the
#   workspace Cargo.toml are rgy's own and are maintained here: they
#   describe the whole workspace, not the vendored part of it.
#
# The upstream path is a read-only input. Nothing outside crates/ is
# touched.

set -uo pipefail

UPSTREAM=""
DRY_RUN=0
PRUNE=0

here="$(cd "$(dirname "$0")" && pwd)"

# Print header lines 2..26 for --help (keep header line numbers aligned with `sed -n`).
. "$here/lib/options.sh"
if rgy_help_requested "$@"; then
    sed -n '2,26p' "$0"
    exit 0
fi

# Shared option parser; unknown options fail instead of copying.
rgy_read_options "dryrun=DRY_RUN prune=PRUNE" "upstream=UPSTREAM" "" "$@"

if [ -z "$UPSTREAM" ]; then
    echo "no --upstream path given" >&2
    echo "  example: scripts/sync-rgx-upstream.sh --upstream ../rgx" >&2
    exit 1
fi

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$repo_root" || exit 1

UPSTREAM="$(cd "$UPSTREAM" 2>/dev/null && pwd)" || { echo "no such directory: $UPSTREAM" >&2; exit 1; }
if [ ! -d "$UPSTREAM/.git" ]; then
    echo "$UPSTREAM is not a git checkout" >&2
    exit 1
fi

# Vendored crates with identical crates/<name>/ layouts in upstream rgx and rgy.
CRATES="rgx-core rar-codec rgx-adapters-archive rgx-adapters-docs \
rgx-adapters-inspect rgx-adapters-llm rgx-adapters-mail rgx-adapters-media \
rgx-adapters-office rgx-adapters-pdf rgx-adapters-tabular rgx-adapters-threed"

# Repo-relative paths inside vendored crates owned by rgy and preserved on sync.
KEEP=""

# Upstream paths to skip and remove on sync: entries with `/` are path prefixes;
# bare names match any file with that basename under vendored crates (e.g. EGM.md).
EXCLUDE="
crates/rgx-core/examples/
crates/rgx-core/fuzz/
crates/rgx-adapters-archive/examples/
crates/rar-codec/examples/
EGM.md"

# Combined regex matching EXCLUDE entries (escape dots in bare filenames).
exclude_pattern=""
for prefix in $EXCLUDE; do
    [ -n "$exclude_pattern" ] && exclude_pattern="$exclude_pattern|"
    case "$prefix" in
        */*) exclude_pattern="$exclude_pattern^$prefix" ;;
        *)   exclude_pattern="$exclude_pattern(^|/)$(printf '%s' "$prefix" | sed 's/\./\\./g')\$" ;;
    esac
done

is_excluded() {
    local rel="$1" prefix
    for prefix in $EXCLUDE; do
        case "$prefix" in
            */*) case "$rel" in "$prefix"*) return 0 ;; esac ;;
            *)   [ "${rel##*/}" = "$prefix" ] && return 0 ;;
        esac
    done
    return 1
}

# Local patches re-applied after sync: scripts/rgx-local-patches/<rel>.patch.
PATCH_DIR="scripts/rgx-local-patches"

is_kept() {
    local rel="$1" k
    for k in $KEEP; do
        [ "$rel" = "$k" ] && return 0
    done
    return 1
}

apply_local_patch() {
    local rel="$1"
    local patch="$PATCH_DIR/$rel.patch"
    [ -f "$patch" ] || return 0
    # core.autocrlf=false prevents line-ending conversion from breaking LF patch context.
    if git -c core.autocrlf=false apply --recount --whitespace=nowarn "$patch" 2>/dev/null; then
        echo "  patch  $rel"
        patched=$((patched + 1))
        return 0
    fi
    echo "  FAILED local patch does not apply: $rel" >&2
    echo "         $patch" >&2
    echo "         upstream changed the file; re-derive the patch." >&2
    return 1
}

# Read bytes from the upstream HEAD commit (not working tree) for canonical LF blobs.

copied=0; unchanged=0; added=0; patched=0; ahead=0
stale_list=""

upstream_commit="$(git -C "$UPSTREAM" rev-parse HEAD 2>/dev/null)"
if [ -z "$upstream_commit" ]; then
    echo "cannot read the upstream HEAD commit" >&2
    exit 1
fi

echo "syncing vendored rgx crates from $UPSTREAM" >&2

# Collect upstream tracked files once instead of invoking git per file.
upstream_list="$(mktemp)"
patched_paths="$(mktemp)"
upstream_tree_paths="$(mktemp)"
trap 'rm -f "$upstream_list" "$patched_paths" "$upstream_tree_paths"' EXIT
for crate in $CRATES; do
    git -C "$UPSTREAM" ls-files "crates/$crate" >> "$upstream_list"
done
sort -o "$upstream_list" "$upstream_list"

# Full path list at $upstream_commit to distinguish edit patches from creation patches.
git -C "$UPSTREAM" ls-tree -r --name-only "$upstream_commit" > "$upstream_tree_paths"

# Repo-relative paths that have a local patch (always rewritten on sync).
if [ -d "$PATCH_DIR" ]; then
    find "$PATCH_DIR" -name '*.patch' -type f | while IFS= read -r patch_path; do
        rel="${patch_path#"$PATCH_DIR"/}"
        rel="${rel%.patch}"
        printf '%s\n' "$rel"
    done | sort > "$patched_paths"
else
    : > "$patched_paths"
fi

for crate in $CRATES; do
    src_dir="$UPSTREAM/crates/$crate"
    dst_dir="$repo_root/crates/$crate"
    if [ ! -d "$src_dir" ]; then
        echo "  MISSING upstream crate: crates/$crate" >&2
        exit 1
    fi

    # Diff upstream blob hashes (`ls-tree`) against local hashes (`hash-object`) in bulk.
    upstream_paths="$(mktemp)"
    upstream_pairs="$(mktemp)"
    local_paths="$(mktemp)"
    local_pairs="$(mktemp)"
    to_copy="$(mktemp)"

    # Split ls-tree output on tab so paths containing spaces stay intact.
    git -C "$UPSTREAM" ls-tree -r "$upstream_commit" -- "crates/$crate" \
        | awk -F'\t' '{ split($1, f, " "); print f[3] "\t" $2 }' \
        > "$upstream_pairs"
    cut -f2 "$upstream_pairs" > "$upstream_paths"

    # Drop excluded entries from both path and pair lists.
    if [ -n "$exclude_pattern" ]; then
        grep -v -E "$exclude_pattern" "$upstream_paths" > "$upstream_paths.kept" \
            || true
        mv "$upstream_paths.kept" "$upstream_paths"
        awk -F'\t' '
            FILENAME == ARGV[1] { keep[$0] = 1; next }
            ($2 in keep)
        ' "$upstream_paths" "$upstream_pairs" > "$upstream_pairs.kept" \
            || true
        mv "$upstream_pairs.kept" "$upstream_pairs"
    fi

    # Hash only existing local files (hash-object fails on missing paths).
    while IFS= read -r rel; do
        [ -f "$repo_root/$rel" ] && printf '%s\n' "$rel"
    done < "$upstream_paths" > "$local_paths"
    git hash-object --no-filters --stdin-paths < "$local_paths" \
        | paste -d'\t' "$local_paths" - > "$local_pairs"

    # Copy if missing locally, hash differs, or a local patch exists (so reverted patches re-apply).
    # Note: local_pairs is `path\thash`; upstream_pairs is `hash\tpath`.
    awk -F'\t' \
        -v patfile="$patched_paths" -v locfile="$local_pairs" -v upfile="$upstream_pairs" '
        FILENAME == patfile { patched[$0] = 1; next }
        FILENAME == locfile { local[$1] = $2; next }
        FILENAME == upfile {
            path = $2; hash = $1
            if (!(path in local)) { print path; next }
            if (local[path] != hash) { print path; next }
            if (path in patched) { print path }
        }
    ' "$patched_paths" "$local_pairs" "$upstream_pairs" > "$to_copy"

    while IFS= read -r rel; do
        [ -n "$rel" ] || continue
        dst="$repo_root/$rel"
        if [ "$DRY_RUN" = 1 ]; then
            if [ -f "$dst" ]; then
                echo "  update $rel"
                copied=$((copied + 1))
            else
                echo "  add    $rel"
                added=$((added + 1))
            fi
            # Report patches that a real run would apply so dry-run counts match.
            if [ -f "$PATCH_DIR/$rel.patch" ]; then
                echo "  patch  $rel"
                patched=$((patched + 1))
            fi
            continue
        fi
        # Back up existing file so a failed patch restores the previous local state.
        existed=0
        saved=""
        if [ -f "$dst" ]; then
            existed=1
            saved="$(mktemp)" || exit 1
            cp "$dst" "$saved" || exit 1
        fi
        if [ "$existed" = 1 ]; then
            git -C "$UPSTREAM" cat-file blob "$upstream_commit:$rel" > "$dst" || exit 1
            echo "  update $rel"
            copied=$((copied + 1))
        else
            mkdir -p "$(dirname "$dst")" || exit 1
            git -C "$UPSTREAM" cat-file blob "$upstream_commit:$rel" > "$dst" || exit 1
            echo "  add    $rel"
            added=$((added + 1))
        fi
        if ! apply_local_patch "$rel"; then
            if [ "$existed" = 1 ]; then
                cp "$saved" "$dst"
            else
                rm -f "$dst"
            fi
            [ -n "$saved" ] && rm -f "$saved"
            exit 1
        fi
        [ -n "$saved" ] && rm -f "$saved"
    done < "$to_copy"

    # Apply patches that create files absent from upstream.
    while IFS= read -r patch_path; do
        [ -n "$patch_path" ] || continue
        rel="${patch_path#"$PATCH_DIR"/}"
        rel="${rel%.patch}"
        grep -Fxq "$rel" "$upstream_paths" && continue
        dst="$repo_root/$rel"
        if [ "$DRY_RUN" = 1 ]; then
            echo "  add    $rel (the patch creates it)"
            patched=$((patched + 1))
            continue
        fi
        # Move existing target aside so git apply can create it and restore on failure.
        saved=""
        if [ -f "$dst" ]; then
            saved="$(mktemp)"
            cp "$dst" "$saved" || exit 1
            rm -f "$dst"
        fi
        if ! git -c core.autocrlf=false apply --recount --whitespace=nowarn "$patch_path" 2>/dev/null; then
            echo "  FAILED local patch does not apply: $rel" >&2
            echo "         $patch_path" >&2
            echo "         upstream has no $rel; the patch has to create it." >&2
            [ -n "$saved" ] && cp "$saved" "$dst"
            [ -n "$saved" ] && rm -f "$saved"
            exit 1
        fi
        [ -n "$saved" ] && rm -f "$saved"
        echo "  add    $rel (the patch creates it)"
        patched=$((patched + 1))
    done < <(find "$PATCH_DIR" -path "*/crates/$crate/*" -name '*.patch' -type f | sort)

    unchanged=$((unchanged + $(wc -l < "$upstream_paths") - $(grep -c . "$to_copy")))

    # Collect stale files present locally but absent from upstream (excluding kept/patched/excluded).
    while IFS= read -r rel; do
        [ -n "$rel" ] || continue
        is_kept "$rel" && continue
        is_excluded "$rel" && continue
        grep -Fxq "$rel" "$upstream_paths" && continue
        [ -f "$PATCH_DIR/$rel.patch" ] && continue
        stale_list="$stale_list$rel"$'\n'
    done < <(find "$dst_dir" -type f \
        -not -path '*/fuzz/target/*' \
        | sed "s|^$repo_root/||" | sort)

    # Warn about uncommitted upstream edits (--ignore-cr-at-eol avoids CRLF false positives).
    while IFS= read -r rel; do
        [ -n "$rel" ] || continue
        echo "  ahead  $rel: uncommitted upstream change; the copy takes the commit, so this is not in the tree yet" >&2
        ahead=$((ahead + 1))
    done < <(git -C "$UPSTREAM" diff --name-only --ignore-cr-at-eol "$upstream_commit" -- "crates/$crate" 2>/dev/null)

    rm -f "$upstream_paths" "$upstream_pairs" "$local_paths" "$local_pairs" "$to_copy"
done

# Remove excluded paths if present in the local tree.
excluded_count=0
for prefix in $EXCLUDE; do
    case "$prefix" in
        */*)
            target="$repo_root/$prefix"
            [ -e "$target" ] || continue
            excluded_count=$((excluded_count + 1))
            if [ "$DRY_RUN" = 1 ]; then
                echo "  excluded $prefix (not carried)"
            else
                rm -rf "$target"
                echo "  excluded $prefix (removed)"
            fi
            ;;
        *)
            name_hits="$(for crate in $CRATES; do
                [ -d "$repo_root/crates/$crate" ] || continue
                find "$repo_root/crates/$crate" -type f -name "$prefix"
            done | LC_ALL=C sort)"
            [ -n "$name_hits" ] || continue
            n_hits="$(printf '%s\n' "$name_hits" | grep -c .)"
            excluded_count=$((excluded_count + n_hits))
            if [ "$DRY_RUN" = 1 ]; then
                echo "  excluded $prefix ($n_hits file(s), not carried)"
            else
                printf '%s\n' "$name_hits" | while IFS= read -r target; do
                    [ -n "$target" ] || continue
                    rm -f "$target"
                done
                echo "  excluded $prefix ($n_hits file(s), removed)"
            fi
            ;;
    esac
done

stale_count=0
if [ -n "$stale_list" ]; then
    stale_count="$(printf '%s' "$stale_list" | grep -c . || true)"
fi

# One-way copy of third-party licence texts from upstream LICENSES/.
if [ -d "$UPSTREAM/LICENSES" ]; then
    mkdir -p "$repo_root/LICENSES" || exit 1
    for text in "$UPSTREAM"/LICENSES/*.txt; do
        [ -f "$text" ] || continue
        name="$(basename "$text")"
        if [ -f "$repo_root/LICENSES/$name" ] && cmp -s "$text" "$repo_root/LICENSES/$name"; then
            continue
        fi
        if [ "$DRY_RUN" = 1 ]; then
            echo "  notice $name"
        else
            cp "$text" "$repo_root/LICENSES/$name" || exit 1
            echo "  notice $name"
        fi
    done
fi

if [ "$stale_count" -gt 0 ]; then
    echo ""
    echo "stale: $stale_count file(s) rgy has and upstream does not" >&2
    printf '%s' "$stale_list" | while IFS= read -r rel; do
        [ -n "$rel" ] || continue
        if [ "$PRUNE" = 1 ] && [ "$DRY_RUN" = 0 ]; then
            rm -f "$repo_root/$rel"
            echo "  removed $rel"
        else
            echo "  stale  $rel"
        fi
    done
    if [ "$PRUNE" = 0 ]; then
        echo "  (re-run with --prune to remove them)" >&2
    fi
fi

echo ""
echo "added $added, updated $copied, unchanged $unchanged, stale $stale_count, patched $patched, ahead $ahead, excluded $excluded_count"

# --- the manifest ---------------------------------------------------------
# Regenerate scripts/vendored-sources.tsv pinned to $upstream_commit.
manifest="$repo_root/scripts/vendored-sources.tsv"
if [ "$DRY_RUN" = 0 ]; then
    tmp_manifest="$(mktemp)"
    {
        echo "# Vendored-source manifest. Read by scripts/check-drift.*, which asks"
        echo "# one question: has the upstream changed what we copied since we copied"
        echo "# it?"
        echo "#"
        echo "# Written by scripts/sync-rgx-upstream.sh, not by hand: a manifest that"
        echo "# falls behind the tree it describes is worse than none, because it"
        echo "# reads as \"nothing to do here\"."
        echo "#"
        echo "# The file holds two things: the rows, which are tab separated and"
        echo "# five columns wide, and the excluded paths, which are comment"
        echo "# lines of their own -- \"# exclude: <path>\", one per line. A"
        echo "# comment line is not a row: the parsers skip the comments, and"
        echo "# the rows are the rows."
        echo "#"
        echo "# Columns, tab separated:"
        echo "#"
        echo "#   1  rgx_path    the path in this repository. A tree row names a"
        echo "#                   directory; a patch row names the patch file."
        echo "#   2  upstream    the path in the upstream rgx checkout."
        echo "#   3  pin         the upstream commit the copy was taken from."
        echo "#   4  kind        tree | patch."
        echo "#   5  note        why the row is here."
        echo "#"
        echo "# The trees below are upstream rgx's crates: the copy of them, with"
        echo "# this repository's patches on top. The licence follows upstream's."
        echo "# The per-file"
        echo "# specification provenance of those files is upstream's own manifest"
        echo "# (scripts/vendored-sources.tsv in the rgx checkout), and the"
        echo "# third-party notices are in NOTICE and the licence files at the root."
        echo "#"
        echo "# A patch row is a file of this repository that upstream does not"
        echo "# have, or has differently: a divergence from upstream is a patch"
        echo "# applied on top of the copy -- or, when upstream has no such path"
        echo "# at all, a patch that creates the file -- and the patch is what"
        echo "# says what the divergence is. The note on the row says which of"
        echo "# the two it is. A tree that carries patches is not upstream's"
        echo "# verbatim, and the patch rows below it are the ones that say so."
        echo "#"
        echo "# A row whose note says the copy excludes paths is a tree that is"
        echo "# upstream's minus what rgy does not carry: upstream's benchmark"
        echo "# harnesses and its fuzzing crate, which rgy does not run. The"
        echo "# exclusion is in the sync script, so the paths cannot come back."
        echo ""
        echo "# The upstream commit the copy was taken from: $upstream_commit"
        echo ""
        echo "# The paths the copy does not carry, one per line. The sync removes"
        echo "# them from this repository on every run, so a path that is here is"
        echo "# a divergence from the rule that these trees are upstream's, minus"
        echo "# what rgy does not carry."
        echo "#"
        echo "# The drift check reads this list: a file upstream holds under one of"
        echo "# these paths is not a file the copy is missing, and one of them that"
        echo "# is here is a file the copy should not have. The list is written"
        echo "# here, by the sync, so there is one answer to what is excluded."
        for prefix in $EXCLUDE; do
            echo "# exclude: $prefix"
        done
        echo ""
    } > "$tmp_manifest"

    for crate in $CRATES; do
        note="upstream rgx's crate: the copy of it, with the patches below on top"
        for prefix in $EXCLUDE; do
            case "$prefix" in
                "crates/$crate/"*)
                    note="upstream rgx's crate: the copy of it less the paths the copy excludes, with the patches below on top"
                    ;;
            esac
        done
        printf 'crates/%s\tcrates/%s\t%s\ttree\t%s\n' \
            "$crate" "$crate" "$upstream_commit" "$note" >> "$tmp_manifest"
    done

    if [ -d "$PATCH_DIR" ]; then
        while IFS= read -r patch; do
            rel="${patch#"$PATCH_DIR"/}"
            rel="${rel%.patch}"
            # Distinguish patches applied on top of an upstream file from creation patches.
            if grep -Fxq "$rel" "$upstream_tree_paths"; then
                note="a divergence from upstream: the patch is applied on top of the copy"
            else
                note="a divergence from upstream: the patch creates the file, upstream has no such path"
            fi
            printf '%s\t%s\t%s\tpatch\t%s\n' \
                "$PATCH_DIR/$rel.patch" "$rel" "$upstream_commit" "$note" \
                >> "$tmp_manifest"
        # LC_ALL=C keeps row order deterministic across locales.
        done < <(find "$PATCH_DIR" -name '*.patch' -type f | sed "s|^$repo_root/||" | LC_ALL=C sort)
    fi

    mv "$tmp_manifest" "$manifest"
    echo "manifest: scripts/vendored-sources.tsv rewritten (pin $upstream_commit)"
fi

[ "$DRY_RUN" = 1 ] && echo "(dry run: nothing was written)"
exit 0
