#!/usr/bin/env bash
# check-vendoring.sh -- guards the vendoring rules (bash twin of check-vendoring.ps1).
#
# Six checks (same messages, order, and exit code as check-vendoring.ps1):
#   1. No upstream reference in Cargo manifests, Cargo.lock, or .cargo/config.toml.
#   2. No [patch] section in .cargo/config.toml.
#   3. Every vendored tree root (mod.rs or lib.rs) carries a provenance header.
#   4. No unexpected external crates (known ones split into linked vs. dev-only oracles).
#   5. Every vendored crate dependency uses path =, and no lock file pulls one from a registry.
#   6. scripts/vendored-sources.tsv matches trees, patches, header pin, and excludes.
#
# Usage: bash scripts/check-vendoring.sh (exits 0 on pass, 1 on any violation).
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

# Reject unknown options identically to the .ps1 twin.
. "$here/lib/options.sh"
rgy_read_options "" "" "" "$@"

cd "$repo_root" || exit 1

# Match .ps1 native root and '.\' / './' relative path formatting (including dotfiles).
if command -v cygpath >/dev/null 2>&1; then
    native_root() { cygpath -w "$repo_root"; }
    rel_prefix='.\'
    rel_sep='\'
elif command -v wslpath >/dev/null 2>&1; then
    case "$repo_root" in
        /mnt/[a-z]/*)
            native_root() { wslpath -w "$repo_root"; }
            rel_prefix='.\'
            rel_sep='\'
            ;;
        *)
            native_root() { printf '%s\n' "$repo_root"; }
            rel_prefix='./'
            rel_sep='/'
            ;;
    esac
else
    native_root() { printf '%s\n' "$repo_root"; }
    rel_prefix='./'
    rel_sep='/'
fi

# rel_path <repo-relative path> — the .ps1's Get-RgyRelativePath form.
rel_path() {
    local p=${1//\//$rel_sep}
    printf '%s%s' "$rel_prefix" "$p"
}

# Match PowerShell Write-Host line endings (CRLF on Windows, LF on Unix).
if [ "$rel_sep" = '\' ]; then
    eol=$'\r\n'
else
    eol=$'\n'
fi

# say <text> -- one line, the way the .ps1 writes one.
say() {
    printf '%s%s' "$1" "$eol"
}

# Leading bare LF matches .ps1 "`n[...]" section headers even on Windows.
say_head() {
    printf '\n%s%s' "$1" "$eol"
}

# Vendored upstream crates only; rgy's own crates are excluded.
scope_re='(^|/)crates/(rar-codec|rgx-core|rgx-adapters-[^/]+)(/|$)'
# A .cargo/config.toml anywhere in the tree.
cargo_re='(^|/)\.cargo/'

# Sort in directory-walk order (files before subdirectories), matching .ps1.
walk_sort() {
    tr '/' '\001' | LC_ALL=C sort | tr '\001' '/'
}

# Find files by name outside target/, target-win/, .git/, and nested checkouts/worktrees.
# Collected once at top level because find_files runs in process-substitution subshells.
nested_checkouts="$(find . -mindepth 2 -type d \( -name target -o -name target-win \) -prune -o -name .git -print -prune 2>/dev/null \
    | sed 's|^\./||; s|/\.git$||' | LC_ALL=C sort)"

find_files() {
    find . -type d \( -name target -o -name target-win -o -name .git \) -prune -o -type f -name "$1" -print \
        | sed 's|^\./||' \
        | awk -v nested="$nested_checkouts" '
            BEGIN { n = split(nested, a, "\n"); m = 0
                    for (i = 1; i <= n; i++) if (a[i] != "") pre[++m] = a[i] "/" }
            { for (i = 1; i <= m; i++) if (index($0, pre[i]) == 1) next; print }
        '
}

manifests=()
while IFS= read -r f; do
    manifests+=("$f")
done < <(find_files Cargo.toml | grep -E "$scope_re" | walk_sort)
while IFS= read -r f; do
    manifests+=("$f")
done < <(find_files Cargo.lock | grep -E "$scope_re" | walk_sort)
while IFS= read -r f; do
    manifests+=("$f")
done < <(find_files config.toml | grep -E "$cargo_re" | walk_sort)

failures=0
fail() {
    say "  FAIL: $1"
    failures=$((failures + 1))
}

say "checking vendoring rules in $(native_root)"

# Fail if required tools are missing rather than silently passing.
for tool in find awk grep sed sort tr wc; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "check-vendoring: required tool not found: $tool" >&2
        exit 1
    fi
done

# --- 1. no upstream reference in any manifest ---------------------------------
# Only inspect non-comment lines; provenance comments are allowed.
say_head "[1/6] no upstream in manifests"
for f in ${manifests[@]+"${manifests[@]}"}; do
    rel=$(rel_path "$f")
    while IFS=$'\t' read -r line_no text; do
        [ -n "$line_no" ] || continue
        fail "$rel:$line_no references upstream source in manifest code: $text"
    done < <(awk '
        {
            line = $0
            sub(/\r$/, "", line)
            # drop comments: a full-line hash and any trailing hash
            code = line
            sub(/#.*/, "", code)
            if (tolower(code) !~ /vendored from/) next
            text = line
            gsub(/^[[:space:]]+/, "", text)
            gsub(/[[:space:]]+$/, "", text)
            printf "%d\t%s\n", NR, text
        }
    ' "$f")
done
if [ "$failures" -eq 0 ]; then
    say "  ok: ${#manifests[@]} manifests clean"
fi

# --- 2. no [patch] in .cargo/config.toml ----------------------------------
say_head "[2/6] no [patch] redirects"
cfg="$repo_root/.cargo/config.toml"
if [ -f "$cfg" ]; then
    if grep -Eqi '^[[:space:]]*\[patch' "$cfg"; then
        fail ".cargo/config.toml has a [patch] section; it could redirect a dependency to a local checkout"
    else
        say "  ok: no [patch] section"
    fi
else
    say "  ok: no .cargo/config.toml"
fi

# --- 3. vendored trees declare provenance ---------------------------------
# Each vendored tree's root module (mod.rs or lib.rs) carries a tree-level provenance header.
say_head "[3/6] vendored trees declare provenance"
# Backslash spelling matches .ps1 failure messages.
vendored_roots=(
    'crates\rgx-adapters-archive\src\sevenz'
    'crates\rgx-core\src\compress'
    'crates\rar-codec\src'
    'crates\rgx-core\src\memmap2'
)
checked=0
for vroot in "${vendored_roots[@]}"; do
    dir="$repo_root/${vroot//\\//}"
    if [ ! -d "$dir" ]; then continue; fi
    root_name=""
    for candidate in mod.rs lib.rs; do
        if [ -f "$dir/$candidate" ]; then
            root_name=$candidate
            break
        fi
    done
    if [ -z "$root_name" ]; then
        fail "$vroot has no mod.rs or lib.rs to carry tree-level provenance"
        continue
    fi
    checked=$((checked + 1))
    # Check first 25 lines with awk (avoids SIGPIPE under pipefail from head | grep).
    if awk 'NR <= 25 { if (tolower($0) ~ /(vendored from|independent reimplementation|in-house)/) found = 1 } END { exit(found ? 0 : 1) }' "$dir/$root_name"; then
        n=$(find "$dir" -maxdepth 1 -type f -name '*.rs' | wc -l | tr -d ' ')
        say "  ok: $vroot\\$root_name declares provenance for $n files"
    else
        fail "$vroot\\$root_name does not name its upstream source; add a tree-level provenance header (vendored from / independent reimplementation / in-house)"
    fi
done
if [ "$checked" -eq 0 ]; then
    say "  ok: no vendored trees configured yet"
fi

# --- 4. no external crates ------------------------------------------------
# Known remaining dependencies (tab-separated: name, replacement note).
known_external=$(printf '%s\t%s\n' \
    'bpath-simd' 'the zero-dependency #![no_std] runtime-SIMD bounded shortest-path and Voronoi graph engine powering HNSW semantic neighborhood, Voronoi clustering, and bridge-path queries in crates/ann' \
    'crossterm' 'the terminal UI of bins/search-ui speaks the terminal itself now: the escape sequences, the keys and the mode are declared by hand in bins/search-ui/src/term.rs, the way the clock and the filesystem are. The crate is a dev-dependency only -- the oracle the escape sequences and the key corpus are measured against' \
    'hashbrown' 'the maps of crates/name-core and crates/discovery-windows are the tree'"'"'s own now (crates/name-core/src/hmap.rs, crates/discovery-windows/src/hmap.rs): open addressing over the crate'"'"'s Fx hasher, and the maps that were never maps -- a merge, a count, a grouping -- are the shape their data has. The crate is a dev-dependency only -- the oracle the in-house maps are measured against' \
    'ignore' 'the pack-store builder of rgx-core walks the tree with a walker of its own (crates/rgx-core/src/tv_runtime/walk.rs), behind the tv-runtime feature -- and the default build turns that feature on, through rgy-engine'"'"'s own std feature, so the code that uses it is compiled and linted by every gate. In rgx-core the crate is a dev-dependency only -- the oracle the walker, the globs and the ignore files are measured against; the portable walk of the seam (crates/discovery) has no gitignore semantics yet' \
    'mimalloc' 'the allocator of the three binaries; it measured 5-12% on the parallel walk on Windows' \
    'regex' 'rgx ships its own engine (syntax + Thompson NFA + Pike VM) and that engine is the confirm in crates/name-core/src/content.rs. The product does not link the crate: a pattern the byte engine refuses is a refusal the search says. In rgx-core it is a dev-dependency only -- the oracle the capture groups are measured against (54/54 on the permanent corpus)' \
    'rusqlite' 'the SQLite adapter of rgx-adapters-tabular reads the file format itself; the crate is a dev-dependency only -- the oracle the in-house reader is measured against, over a corpus of real databases' \
    'tanukijson' 'the zero-dependency SIMD JSON engine (renamed from jtanukison in upstream rgx 0.3.0 and std-gated + re-exported as rgx_core::tanukijson)' \
    'ureq' 'the ONLY socket in the tree, and it is the model DOWNLOADER: the reader asks for a model by name and the bytes are fetched with their digest checked. It is behind the download feature of rgy-cli, so a build without that feature cannot open a connection at all -- and the absence is a compile error rather than a promise')

say_head "[4/6] no unexpected external crates"

# Case-insensitive lookup matching PowerShell hashtable behavior.
known_desc() {
    local want=$1 name desc
    want=$(printf '%s' "$want" | tr '[:upper:]' '[:lower:]')
    while IFS=$'\t' read -r name desc; do
        [ -n "$name" ] || continue
        if [ "$(printf '%s' "$name" | tr '[:upper:]' '[:lower:]')" = "$want" ]; then
            printf '%s' "$desc"
            return 0
        fi
    done <<< "$known_external"
    return 1
}

# Scan [..dependencies] tables; avoid passing Windows paths via awk -v.
external=""
# Scan the whole workspace (not just vendored crates).
all_manifests=()
while IFS= read -r f; do
    all_manifests+=("$f")
done < <(find_files Cargo.toml | walk_sort)

for f in ${all_manifests[@]+"${all_manifests[@]}"}; do
    [ "${f##*/}" = "Cargo.toml" ] || continue
    rel=$(rel_path "$f")
    while IFS=$'\t' read -r line_no name kind; do
        [ -n "$name" ] || continue
        external="$external$rel:$line_no	$name	$kind
"
    done < <(awk '
        BEGIN { kind = "linked" }
        {
            line = $0
            sub(/\r$/, "", line)
            trimmed = line
            gsub(/^[[:space:]]+/, "", trimmed)
            gsub(/[[:space:]]+$/, "", trimmed)
            if (match(trimmed, /^\[+[[:space:]]*[^]]+[[:space:]]*\]+$/)) {
                s = trimmed
                sub(/^\[+/, "", s)
                sub(/\]+[[:space:]]*$/, "", s)
                gsub(/^[[:space:]]+/, "", s)
                gsub(/[[:space:]]+$/, "", s)
                section = tolower(s)
                dep = (section ~ /(^|\.)(dev-|build-)?dependencies$/)
                # dev-dependencies are test oracles, not linked into shipped artifacts.
                kind = (section ~ /(^|\.)dev-dependencies$/) ? "oracle" : "linked"
                next
            }
            if (!dep) next
            code = trimmed
            sub(/#.*/, "", code)
            gsub(/^[[:space:]]+/, "", code)
            gsub(/[[:space:]]+$/, "", code)
            if (code !~ /^[A-Za-z0-9_-]+[[:space:]]*=/) next
            name = code
            sub(/[[:space:]]*=.*$/, "", name)
            # path = ... is an in-tree crate; workspace = true inherits one.
            if (code ~ /(^|[^A-Za-z0-9_])path[[:space:]]*=/) next
            if (code ~ /(^|[^A-Za-z0-9_])workspace[[:space:]]*=/) next
            printf "%d\t%s\t%s\n", NR, name, kind
        }
    ' "$f")
done

# Count unique crate names across manifests.
seen_names=""
unexpected=""
while IFS=$'\t' read -r where name kind; do
    [ -n "$name" ] || continue
    case "
$seen_names
" in
        *"
$name
"*) continue ;;
    esac
    seen_names="$seen_names$name
"
    if ! known_desc "$name" >/dev/null; then
        unexpected="$unexpected$where	$name
"
    fi
done <<< "$external"

if [ -n "$unexpected" ]; then
    while IFS=$'\t' read -r where name; do
        [ -n "$name" ] || continue
        fail "$where: external dependency '$name' is not in the known-remaining list; either it is in-tree (use path =) or add it with what replaces it"
    done <<< "$unexpected"
else
    say "  ok: no unlisted external crates"
fi

# Split crates into linked dependencies vs. dev-dependency-only oracles.
linked_names=""
while IFS=$'\t' read -r where name kind; do
    [ -n "$name" ] || continue
    [ "$kind" = "linked" ] || continue
    case "
$linked_names
" in
    *"
$name
"*) continue ;;
    esac
    linked_names="$linked_names$name
"
done <<< "$external"

# Report what is still outstanding, and what is only held back.
remaining_linked=""
remaining_oracle=""
while IFS= read -r name; do
    [ -n "$name" ] || continue
    known_desc "$name" >/dev/null || continue
    case "
$linked_names
" in
    *"
$name
"*) remaining_linked="$remaining_linked$name
" ;;
    *) remaining_oracle="$remaining_oracle$name
" ;;
    esac
done <<< "$seen_names"
if [ -n "$remaining_linked" ]; then
    remaining=$(printf '%s' "$remaining_linked" | grep -c .)
    say "  $remaining linked external dependenc(ies) still to remove:"
    while IFS= read -r name; do
        [ -n "$name" ] || continue
        say "    - $name ($(known_desc "$name"))"
    done <<< "$(printf '%s' "$remaining_linked" | LC_ALL=C sort)"
else
    say "  zero linked external dependencies: the invariant holds"
fi
if [ -n "$remaining_oracle" ]; then
    oracles=$(printf '%s' "$remaining_oracle" | grep -c .)
    say "  $oracles oracle(s): a dev-dependency only -- the crate an in-house implementation is held to:"
    while IFS= read -r name; do
        [ -n "$name" ] || continue
        say "    - $name ($(known_desc "$name"))"
    done <<< "$(printf '%s' "$remaining_oracle" | LC_ALL=C sort)"
fi

# --- 5. the vendored crates come from the tree --------------------------------
# Match local keys (rgx-*, rar-codec) and published names (rgy-vendored-*); all
# must specify path = and must not resolve from a registry in any Cargo.lock.
say_head "[5/6] the vendored crates come from the tree"

# Every manifest in the tree, and every lock file.
all_manifests=()
while IFS= read -r f; do
    all_manifests+=("$f")
done < <(find_files Cargo.toml | walk_sort)
all_locks=()
while IFS= read -r f; do
    all_locks+=("$f")
done < <(find_files Cargo.lock | walk_sort)

vendored_count=0
vendored_failures=""

# Match inline deps and [dependencies.<name>] tables (same rules as .ps1).
for f in ${all_manifests[@]+"${all_manifests[@]}"}; do
    rel=$(rel_path "$f")
    while IFS=$'\t' read -r line_no name has_path; do
        [ -n "$name" ] || continue
        vendored_count=$((vendored_count + 1))
        if [ "$has_path" != "yes" ]; then
            vendored_failures="$vendored_failures$rel:$line_no '$name' is declared without a path; a version-only dependency resolves to crates.io, not to the tree
"
        fi
    done < <(awk '
        function flush_named() {
            # Report all named declarations so counts match .ps1.
            if (named != "") {
                printf "%d\t%s\t%s\n", named_line, named, (named_has_path ? "yes" : "no")
            }
            named = ""
            named_has_path = 0
        }
        {
            line = $0
            sub(/\r$/, "", line)
            trimmed = line
            gsub(/^[[:space:]]+/, "", trimmed)
            gsub(/[[:space:]]+$/, "", trimmed)
            if (match(trimmed, /^\[+[[:space:]]*[^]]+[[:space:]]*\]+$/)) {
                flush_named()
                s = trimmed
                sub(/^\[+/, "", s)
                sub(/\]+[[:space:]]*$/, "", s)
                gsub(/^[[:space:]]+/, "", s)
                gsub(/[[:space:]]+$/, "", s)
                section = s
                dep = (section ~ /(^|\.)(dev-|build-)?dependencies$/)
                # A named dependency table: [dependencies.rgx-core].
                if (section ~ /(^|\.)(dev-|build-)?dependencies\./) {
                    n = section
                    sub(/^.*dependencies\./, "", n)
                    if (n ~ /^(rgx-core|rgx-adapters-[a-z0-9-]+|rar-codec|rgy-vendored-[a-z0-9-]+)$/) {
                        named = n
                        named_line = NR
                        named_has_path = 0
                    }
                }
                next
            }
            if (named != "") {
                if (trimmed ~ /(^|[^A-Za-z0-9_])path[[:space:]]*=/) named_has_path = 1
                next
            }
            if (!dep) next
            code = trimmed
            sub(/#.*/, "", code)
            gsub(/^[[:space:]]+/, "", code)
            gsub(/[[:space:]]+$/, "", code)
            if (code !~ /^[A-Za-z0-9_-]+[[:space:]]*=/) next
            name = code
            sub(/[[:space:]]*=.*$/, "", name)
            if (name !~ /^(rgx-core|rgx-adapters-[a-z0-9-]+|rar-codec|rgy-vendored-[a-z0-9-]+)$/) next
            has_path = (code ~ /(^|[^A-Za-z0-9_])path[[:space:]]*=/) ? "yes" : "no"
            printf "%d\t%s\t%s\n", NR, name, has_path
        }
        END { flush_named() }
    ' "$f")
done

# A lock-file source = line means registry resolution rather than a path dep.
for f in ${all_locks[@]+"${all_locks[@]}"}; do
    rel=$(rel_path "$f")
    while IFS=$'\t' read -r name src; do
        [ -n "$name" ] || continue
        vendored_failures="$vendored_failures$rel '$name' is resolved from $src, not from the tree
"
    done < <(awk '
        function flush_package() {
            if (inpkg && pkg_name ~ /^(rgx-core|rgx-adapters-[a-z0-9-]+|rar-codec|rgy-vendored-[a-z0-9-]+)$/ && pkg_src != "") {
                printf "%s\t%s\n", pkg_name, pkg_src
            }
            inpkg = 0
            pkg_name = ""
            pkg_src = ""
        }
        /^\[\[package\]\]$/ { flush_package(); inpkg = 1; next }
        inpkg && /^[[:space:]]*name[[:space:]]*=/ {
            t = $0
            sub(/^[^"]*"/, "", t)
            sub(/"[[:space:]]*$/, "", t)
            pkg_name = t
            next
        }
        inpkg && /^[[:space:]]*source[[:space:]]*=/ {
            t = $0
            sub(/^[^"]*"/, "", t)
            sub(/"[[:space:]]*$/, "", t)
            pkg_src = t
            next
        }
        END { flush_package() }
    ' "$f")
done

# Sort failures for deterministic output across twins.
while IFS= read -r msg; do
    [ -n "$msg" ] || continue
    fail "$msg"
done <<< "$(printf '%s' "$vendored_failures" | LC_ALL=C sort)"

if [ -z "$vendored_failures" ]; then
    say "  ok: $vendored_count vendored dependency declarations, all by path"
    say "  ok: no lock file resolves a vendored crate from a registry"
fi

# --- 6. the vendored manifest matches the tree --------------------------------
# Verify scripts/vendored-sources.tsv matches trees, patches, 40-hex header pin,
# and excluded paths (paths checked here without needing an upstream checkout).
say_head "[6/6] the vendored manifest matches the tree"

manifest_failures=""
manifest_fault() {
    manifest_failures="$manifest_failures$1
"
}

manifest="scripts/vendored-sources.tsv"
manifest_trees=""
manifest_patches=""
manifest_tree_count=0
manifest_patch_count=0
header_pin=""

if [ ! -f "$manifest" ]; then
    manifest_fault "scripts/vendored-sources.tsv is missing; the sync writes it"
else
    # Read header before rows and compare inline (avoids bash 3.2 IFS=\001 read bug on macOS).
    header_first=$(awk 'NR == 1 { sub(/\r$/, ""); print; exit }' "$manifest")
    header_pin=$(awk '/^# The upstream commit the copy was taken from: / { sub(/\r$/, ""); print $NF; exit }' "$manifest")
    if [ "$header_first" != '# Vendored-source manifest. Read by scripts/check-drift.*, which asks' ]; then
        manifest_fault "scripts/vendored-sources.tsv does not start with the header the sync writes"
    fi
    if [ -z "$header_pin" ]; then
        manifest_fault "scripts/vendored-sources.tsv does not name the commit the copy was taken from"
    elif ! printf '%s' "$header_pin" | grep -Eq '^[0-9a-f]{40}$'; then
        manifest_fault "scripts/vendored-sources.tsv names a commit that is not a commit id: $header_pin"
    fi

    # Tab-separated rows (5 columns); skip comments and blanks.
    while IFS=$'\t' read -r rgx up pin kind note; do
        [ -n "$rgx" ] || continue
        # Reject rows with fewer than four columns.
        if [ -z "$kind" ]; then
            manifest_fault "scripts/vendored-sources.tsv has a row with fewer than four columns"
            continue
        fi
        case "$kind" in
            tree)
                manifest_trees="$manifest_trees$rgx
"
                manifest_tree_count=$((manifest_tree_count + 1))
                ;;
            patch)
                manifest_patches="$manifest_patches$rgx
"
                manifest_patch_count=$((manifest_patch_count + 1))
                ;;
            *)
                manifest_fault "scripts/vendored-sources.tsv has a row of an unknown kind: $kind"
                ;;
        esac
        # Every row must match the header commit pin.
        if [ -n "$header_pin" ] && [ "$pin" != "$header_pin" ]; then
            manifest_fault "scripts/vendored-sources.tsv pins $rgx to $pin, and the header names $header_pin"
        fi
    done < <(awk -F'\t' '
        {
            sub(/\r$/, "")
            if ($0 ~ /^#/ || $0 ~ /^[[:space:]]*$/) next
            print
        }
    ' "$manifest")

    # Every tree the manifest names is in the tree.
    while IFS= read -r rgx; do
        [ -n "$rgx" ] || continue
        if [ ! -d "$repo_root/$rgx" ]; then
            manifest_fault "scripts/vendored-sources.tsv names a tree that is not in the tree: $rgx"
        fi
    done <<< "$manifest_trees"

    # Every vendored crate (rgx-*, rar-codec) needs a manifest row.
    for d in "$repo_root"/crates/*/; do
        [ -d "$d" ] || continue
        base=${d%/}
        base=${base##*/}
        case "$base" in
            rgx-*|rar-codec) ;;
            *) continue ;;
        esac
        rel="crates/$base"
        case "
$manifest_trees
" in
            *"
$rel
"*) ;;
            *) manifest_fault "$rel is a vendored tree and the manifest does not name it" ;;
        esac
    done

    # Every patch the manifest names is in the tree.
    while IFS= read -r rgx; do
        [ -n "$rgx" ] || continue
        if [ ! -f "$repo_root/$rgx" ]; then
            manifest_fault "scripts/vendored-sources.tsv names a patch that is not in the tree: $rgx"
        fi
    done <<< "$manifest_patches"

    # Every local patch file needs a manifest row.
    while IFS= read -r p; do
        [ -n "$p" ] || continue
        rel=${p#"$repo_root"/}
        case "
$manifest_patches
" in
            *"
$rel
"*) ;;
            *) manifest_fault "$rel is a patch and the manifest does not name it" ;;
        esac
    done < <(find "$repo_root/scripts/rgx-local-patches" -type f -name '*.patch' 2>/dev/null | LC_ALL=C sort)

    # Excluded entries with '/' are repo-relative paths; bare names apply to vendored trees only.
    while IFS= read -r ex; do
        [ -n "$ex" ] || continue
        case "$ex" in
            */*)
                if [ -e "$repo_root/$ex" ]; then
                    manifest_fault "scripts/vendored-sources.tsv excludes $ex, and the tree has it"
                fi
                ;;
            *)
                while IFS= read -r vt; do
                    [ -n "$vt" ] || continue
                    [ -d "$repo_root/$vt" ] || continue
                    if [ -n "$(find "$repo_root/$vt" -type f -name "$ex" 2>/dev/null)" ]; then
                        manifest_fault "scripts/vendored-sources.tsv excludes $ex, and the tree has it"
                        break
                    fi
                done <<< "$manifest_trees"
                ;;
        esac
    done < <(awk '/^# exclude: / { sub(/\r$/, ""); print substr($0, 12) }' "$manifest")
fi

# Sort failures for deterministic output across twins.
while IFS= read -r msg; do
    [ -n "$msg" ] || continue
    fail "$msg"
done <<< "$(printf '%s' "$manifest_failures" | LC_ALL=C sort)"

if [ -z "$manifest_failures" ]; then
    say "  ok: $manifest_tree_count vendored trees and $manifest_patch_count patches, all pinned to $header_pin"
fi

# --- result ----------------------------------------------------------------
say ""
if [ "$failures" -gt 0 ]; then
    say "vendoring check FAILED: $failures violation(s)"
    exit 1
fi
say "vendoring check passed"
exit 0
