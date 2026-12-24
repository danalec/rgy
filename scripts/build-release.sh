#!/usr/bin/env bash
# build-release.sh -- build the shippable rgy binaries and pack them (Linux/macOS twin of build-release.ps1).
#
#   bash scripts/build-release.sh                      # host archive
#   bash scripts/build-release.sh --skip-tests         # iterate faster
#   bash scripts/build-release.sh --version 0.1.0
#   bash scripts/build-release.sh --target aarch64-unknown-linux-gnu
#   bash scripts/build-release.sh --variant znver4
#
# Uses `--locked` on all cargo calls. Unless --skip-tests, runs clippy (-D warnings) and tests.
# Linux/macOS outputs .dist/rgy-v<version>-<asset>.tar.gz (Windows outputs .zip) and .dist/SHA256SUMS.
#
#   target                          asset                       flavour
#   x86_64-pc-windows-msvc          x86_64-windows.zip          portable
#   x86_64-pc-windows-msvc          avx2-windows.zip            AVX2
#   x86_64-pc-windows-msvc          znver4-windows.zip          AVX-512, Zen 4
#   aarch64-pc-windows-msvc         aarch64-windows.zip         portable
#   x86_64-unknown-linux-gnu        x86_64-linux.tar.gz         portable
#   x86_64-unknown-linux-gnu        avx2-linux.tar.gz           AVX2
#   x86_64-unknown-linux-gnu        znver4-linux.tar.gz         AVX-512, Zen 4
#   x86_64-unknown-linux-musl       x86_64-linux-musl.tar.gz    portable
#   aarch64-unknown-linux-gnu       aarch64-linux.tar.gz        portable
#   aarch64-apple-darwin            aarch64-apple-darwin.tar.gz portable
#   x86_64-apple-darwin             x86_64-apple-darwin.tar.gz  portable
#   x86_64-unknown-freebsd          x86_64-freebsd.tar.gz       portable
set -u

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
cd "$repo"

skip_tests=0
version=""
target=""
variant="portable"

# Shared option parser; unknown options fail instead of building a release.
. "$here/lib/options.sh"
. "$here/lib/digest.sh"
. "$here/lib/version.sh"
rgy_read_options "skiptests=skip_tests" \
                 "version=version target=target variant=variant" "" "$@"

command -v cargo > /dev/null 2>&1 || {
    echo "cargo not found; install Rust: https://rustup.rs" >&2
    exit 1
}

# --- 1. the version ---------------------------------------------------------
# Verify every workspace crate and bin manifest (including vendored crates) matches
# the first three release version segments (same rule as scripts/bump-version.py).
read_manifest_version() {
    awk 'match($0, /^version[ \t]*=[ \t]*"[^"]*"/) {
             v = substr($0, RSTART, RLENGTH)
             sub(/^[^"]*"/, "", v)
             sub(/"$/, "", v)
             print v
             exit
         }' "$1"
}

manifest_version_line() {
    awk '/^version[ \t]*=[ \t]*"[^"]*"/ { print NR; exit }' "$1"
}

manifests=$(ls -1 crates/*/Cargo.toml bins/*/Cargo.toml 2>/dev/null \
    | LC_ALL=C sort)
if [ -z "$version" ]; then
    version=$(read_manifest_version bins/searchctl/Cargo.toml)
fi
[ -n "$version" ] || { echo "no version in bins/searchctl/Cargo.toml" >&2; exit 1; }

# Resolve optional 4th release segment from docs/release-<ver>.md.
version=$(rgy_release_version "$repo" "$version") || exit 1

# Crates carry 3-segment semver; tags/archives may add a 4th fix-count segment.
crate_version=$(printf '%s\n' "$version" | cut -d. -f1-3)

for m in $manifests; do
    v=$(read_manifest_version "$m")
    if [ "$v" != "$crate_version" ]; then
        echo "$m:$(manifest_version_line "$m") says version $v, but the release is $version" >&2
        echo "the crates must agree about their version" >&2
        exit 1
    fi
done

# Verify internal dep requirements (`rgy-*` keys or `package = "rgy-vendored-*"`), including multi-line tables.
for m in $manifests; do
    for finding in $(awk -v release="$crate_version" '
        function req_of(line,   rest, v) {
            if (!match(line, /version[ \t]*=[ \t]*/)) return ""
            rest = substr(line, RSTART + RLENGTH)
            if (!match(rest, /^"[^"]*"/)) return ""
            v = substr(rest, 2, RLENGTH - 2)
            return v
        }
        function pkg_of(line,   rest, v) {
            if (!match(line, /package[ \t]*=[ \t]*/)) return ""
            rest = substr(line, RSTART + RLENGTH)
            if (!match(rest, /^"[^"]*"/)) return ""
            v = substr(rest, 2, RLENGTH - 2)
            return v
        }
        { lines[NR] = $0 }
        END {
            dep = ""
            for (n = 1; n <= NR; n++) {
                line = lines[n]
                if (dep == "") {
                    if (!match(line, /^[ \t]*[A-Za-z0-9_-]+[ \t]*=/)) continue
                    key = substr(line, RSTART, RLENGTH)
                    sub(/[ \t]*=$/, "", key)
                    sub(/^[ \t]*/, "", key)
                    pkg = pkg_of(line)
                    if (key !~ /^rgy-/ && pkg !~ /^rgy-vendored-/) continue
                    dep = (pkg != "") ? pkg : key
                    req = req_of(line)
                    if (req != "") {
                        if (req != release && req != "^" release) print n ":" dep ":" req
                        dep = ""
                    } else if (index(line, "{") > 0 && index(line, "}") == 0) {
                        # The entry spans lines: the requirement is on one of them.
                    } else {
                        dep = ""
                    }
                    continue
                }
                req = req_of(line)
                if (req != "") {
                    if (req != release && req != "^" release) print n ":" dep ":" req
                    dep = ""
                } else if (index(line, "}") > 0) {
                    dep = ""
                }
            }
        }
    ' "$m"); do
        line=${finding%%:*}
        rest=${finding#*:}
        dep=${rest%%:*}
        req=${rest#*:}
        echo "$m:$line asks for $dep $req where the release is $version" >&2
        echo "the dependency lines have to be bumped with the manifests" >&2
        exit 1
    done
done

# --- 2. the target and the flavour -----------------------------------------
host=$(rustc -vV | sed -n 's/^host: //p')
[ -n "$target" ] || target="$host"

case "$variant" in
    portable) rustflags="" ;;
    avx2) rustflags="-C target-cpu=x86-64-v3" ;;
    znver4) rustflags="-C target-cpu=znver4" ;;
    avx512) rustflags="-C target-cpu=x86-64-v4" ;;
    *) echo "unknown variant: $variant (portable, avx2, znver4, avx512)" >&2; exit 2 ;;
esac
# Link MSVC CRT statically so Windows binaries don't require the VC++ Redistributable.
case "$target" in
    *-pc-windows-msvc)
        if [ -n "$rustflags" ]; then
            rustflags="$rustflags -C target-feature=+crt-static"
        else
            rustflags="-C target-feature=+crt-static"
        fi
        ;;
esac

asset_of() {
    case "$1" in
        x86_64-pc-windows-msvc) echo "x86_64-windows" ;;
        aarch64-pc-windows-msvc) echo "aarch64-windows" ;;
        x86_64-unknown-linux-gnu) echo "x86_64-linux" ;;
        x86_64-unknown-linux-musl) echo "x86_64-linux-musl" ;;
        aarch64-unknown-linux-gnu) echo "aarch64-linux" ;;
        aarch64-apple-darwin) echo "aarch64-apple-darwin" ;;
        x86_64-apple-darwin) echo "x86_64-apple-darwin" ;;
        x86_64-unknown-freebsd) echo "x86_64-freebsd" ;;
        *) echo "unknown target: $1" >&2; return 1 ;;
    esac
}

asset=$(asset_of "$target") || exit 2

# Tuned builds replace the `x86_64-` prefix with the variant name (x86_64 targets only).
if [ "$variant" != "portable" ]; then
    case "$asset" in
        x86_64-*)
            asset="$variant-${asset#x86_64-}" ;;
        *)
            echo "the $variant build needs an x86_64 target, and $target is not one" >&2
            exit 2 ;;
    esac
fi

echo "rgy release build: $version ($asset)"
echo "target: $target"
echo "variant: $variant"

# --- 3. the build -----------------------------------------------------------
# Build before tests so e2e tests see fresh binaries in target/release.
# Pass --target on tuned builds so cargo keeps build scripts on the host CPU flags.
if [ "$target" = "$host" ] && [ -z "$rustflags" ]; then
    build_cmd="cargo build --release --locked --workspace"
    exe_dir="$repo/target/release"
else
    build_cmd="cargo build --release --locked --workspace --target $target"
    exe_dir="$repo/target/$target/release"
fi
echo "build: $build_cmd"
if [ -n "$rustflags" ]; then
    # Use per-target RUSTFLAGS env var so host build scripts stay untouched.
    rustflags_var="CARGO_TARGET_$(printf '%s' "$target" | tr 'a-z-' 'A-Z_')_RUSTFLAGS"
    echo "flags: $rustflags_var=$rustflags"
    env "$rustflags_var=$rustflags" $build_cmd || { echo "the build failed" >&2; exit 1; }
else
    $build_cmd || { echo "the build failed" >&2; exit 1; }
fi

# --- 4. the gate ------------------------------------------------------------
if [ "$skip_tests" -eq 0 ]; then
    echo "gate: clippy, then the test suite"
    cargo clippy --release --locked --workspace --all-targets -- -D warnings || {
        echo "clippy warnings found; the workspace must stay warning-free" >&2
        exit 1
    }
    cargo test --release --locked --workspace --no-fail-fast || { echo "tests failed" >&2; exit 1; }
else
    echo "gate: skipped (--skip-tests)"
fi

# --- 5. the smoke -----------------------------------------------------------
# Run name and content smoke queries against crates/ using an index under target/.
smoke_index_dir="$repo/target/release-smoke"
mkdir -p "$smoke_index_dir"

smoke() {
    local label="$1" query="$2" out count err
    # Capture stderr separately and dump it only if the command fails.
    err="$smoke_index_dir/stderr.txt"
    out=$("$exe_dir/searchctl" --root "$repo/crates" --index "$smoke_index_dir/rgy.idx" --count "$query" 2> "$err") || {
        echo "smoke: $label failed (exit $?)" >&2
        cat "$err" >&2
        return 1
    }
    # Match first integer only (same rule as build-release.ps1).
    count=$(printf '%s' "$out" | awk '{ if (match($0, /[0-9]+/)) { print substr($0, RSTART, RLENGTH); exit } }')
    if [ -z "$count" ] || [ "$count" -eq 0 ]; then
        echo "smoke: $label answered with no hits" >&2
        return 1
    fi
    echo "smoke: $label -> $count hits"
    return 0
}

# Skip tuned-binary smoke tests when the host CPU lacks AVX2/AVX-512.
cpu_has_avx2() {
    if [ -r /proc/cpuinfo ]; then
        grep -q 'avx2' /proc/cpuinfo 2> /dev/null
    else
        sysctl -n machdep.cpu.leaf7_features 2> /dev/null | grep -q 'AVX2'
    fi
}

cpu_has_avx512() {
    if [ -r /proc/cpuinfo ]; then
        grep -q 'avx512' /proc/cpuinfo 2> /dev/null
    else
        sysctl -n machdep.cpu.leaf7_features 2> /dev/null | grep -q 'AVX512'
    fi
}

if [ "$target" = "$host" ]; then
    if { [ "$variant" = "znver4" ] || [ "$variant" = "avx512" ]; } && ! cpu_has_avx512; then
        echo "smoke: skipped (this machine has no AVX-512, and the $variant build asks for it)"
    elif [ "$variant" = "avx2" ] && ! cpu_has_avx2; then
        echo "smoke: skipped (this machine has no AVX2, and the AVX2 build asks for it)"
    else
        smoke "name query over crates/" "walk ext:rs" || exit 1
        smoke "content query over crates/" "grep:Listing" || exit 1
    fi
else
    echo "smoke: skipped (a binary for $target does not run here)"
fi

# --- 6. the archive ---------------------------------------------------------
# Flat layout: binaries and documents at the archive root.
out="$repo/.dist"
mkdir -p "$out"
stage="$repo/target/release-stage"
rm -rf "$stage"
mkdir -p "$stage"

cp "$exe_dir/searchctl" "$stage/"
cp "$exe_dir/searchd" "$stage/"
cp "$exe_dir/rgy-autostart" "$stage/"
cp "$exe_dir/rgxy" "$stage/"
ln -sf searchctl "$stage/rgy"
# Single source of truth for copied docs, archive members, and digest sidecar.
documents="README.md MANUAL.md FORMATS.md PRIVACY.md COPYING NOTICE LICENSE LICENSE-COMMERCIAL"
for doc in $documents; do
    [ -f "$repo/$doc" ] && cp "$repo/$doc" "$stage/"
done

for doc in $documents; do
    if [ ! -f "$stage/$doc" ]; then
        echo "the release carries $doc and this tree does not have it: the archive would not" >&2
        echo "  copy the document into the tree, or take it out of the release" >&2
        exit 1
    fi
done

# Media/docs linked from README.md (copied, archived, and sidecar-digested from one list).
media="docs/cas-and-customization.md docs/features-and-security.md docs/finetune-multilingual.md docs/indexing-and-daemon.md docs/mcp-rgx-training.md docs/mcp-security.md docs/tui.md docs/x11-gui.md docs/screenshots/cas.png docs/screenshots/rgxy.png docs/screenshots/gui-filters.png docs/videos/gui-filters.mp4 docs/videos/term-tui.mp4"
for media_file in $media; do
    if [ ! -f "$repo/$media_file" ]; then
        echo "the release carries $media_file and this tree does not have it: the archive would not" >&2
        echo "  the README points at it, and an archive without it is a README with a hole in it" >&2
        exit 1
    fi
    mkdir -p "$stage/$(dirname "$media_file")"
    cp "$repo/$media_file" "$stage/$media_file"
done

# Release notes page linked from README.md.
release_page="docs/release-$version.md"
if [ ! -f "$repo/$release_page" ]; then
    echo "the release carries $release_page and this tree does not have it: the archive would not" >&2
    echo "  the README points at it, and an archive without it is a README with a hole in it" >&2
    exit 1
fi
mkdir -p "$stage/docs"
cp "$repo/$release_page" "$stage/$release_page"

# Benchmark folder linked from README.md.
benchmark_dir="benchmark"
if [ ! -d "$repo/$benchmark_dir" ]; then
    echo "the release carries $benchmark_dir/ and this tree does not have it: the archive would not" >&2
    echo "  the README points at it, and an archive without it is a README with a hole in it" >&2
    exit 1
fi
cp -R "$repo/$benchmark_dir" "$stage/"

# Desktop, MIME, icon, and systemd user unit assets for Unix packages and install.sh.
unix_desktop=""
case "$target" in
    *-linux-*|*-freebsd)
        unix_desktop="packaging/linux/rgxy.desktop packaging/linux/rgxy.png packaging/linux/rgy-tabfilter.xml packaging/linux/rgy-tabfilter.svg packaging/linux/rgy-searchd.service packaging/linux/rgy-searchd.socket packaging/linux/man/rgy.1 packaging/linux/man/searchd.1 packaging/linux/man/rgxy.1 packaging/linux/man/rgy-autostart.1 packaging/linux/completions/rgy.bash packaging/linux/completions/_rgy packaging/linux/completions/rgy.fish"
        for asset_file in $unix_desktop; do
            if [ ! -f "$repo/$asset_file" ]; then
                echo "the release carries $asset_file and this tree does not have it" >&2
                exit 1
            fi
            mkdir -p "$stage/$(dirname "$asset_file")"
            cp "$repo/$asset_file" "$stage/$asset_file"
        done
        ;;
esac

# Verify all relative markdown links resolve inside the stage (LC_ALL=C order).
for doc_path in $(cd "$stage" && find . -type f -name '*.md' | sed 's|^\./||' | LC_ALL=C sort); do
    doc_dir=$(dirname "$doc_path")
    [ "$doc_dir" = "." ] && doc_dir=""
    links=$(grep -o ']([^)]*)' "$stage/$doc_path" | sed -e 's/^](//' -e 's/)$//')
    while IFS= read -r link; do
        [ -n "$link" ] || continue
        case "$link" in
            \#*) continue ;;
            //*) continue ;;
        esac
        # Skip URL schemes (http:, https:, mailto:, etc.).
        if printf '%s' "$link" | grep -q '^[A-Za-z][A-Za-z0-9+.-]*:'; then
            continue
        fi
        # Strip anchor and optional title.
        path=${link%%#*}
        if [ "${path#<}" != "$path" ]; then
            path=${path#<}
            path=${path%%>*}
        else
            path=${path%% *}
        fi
        check=$(printf '%s' "$path" | sed 's:/*$::')
        [ -n "$check" ] || continue
        if [ -n "$doc_dir" ]; then
            target="$doc_dir/$check"
        else
            target="$check"
        fi
        if [ ! -e "$stage/$target" ]; then
            echo "the $doc_path points at $link and the archive does not carry it: the link is broken exactly where the reader is offline" >&2
            exit 1
        fi
    done <<< "$links"
done

archive_name="rgy-v$version-$asset.tar.gz"
archive="$out/$archive_name"
# Derive member list from $documents/$media so copy, archive, and sidecar stay in sync.
files="searchctl searchd rgy-autostart rgxy rgy"
files="$files $documents"
files="$files $media"
files="$files benchmark $release_page"
if [ -n "$unix_desktop" ]; then
    files="$files $unix_desktop"
fi

for doc in $documents; do
    found=no
    for member in $files; do
        if [ "$member" = "$doc" ]; then found=yes; break; fi
    done
    if [ "$found" != "yes" ]; then
        echo "the document $doc is not in the archive's member list: the sidecar would name a file the archive does not carry" >&2
        exit 1
    fi
done

for member in $files; do
    if [ ! -e "$stage/$member" ]; then
        echo "the archive carries $member and the stage does not have it: the archive would not" >&2
        echo "  carry what this build promised" >&2
        exit 1
    fi
done

if ! tar -czf "$archive" -C "$stage" $files; then
    echo "the archive was not packed: tar failed, and a release without its archive is no release" >&2
    exit 1
fi
echo "packed: .dist/$archive_name"

# Write .dist/documents/<archive>.sha256 so publish-release verifies packed docs match the tree.
docs_dir="$out/documents"
mkdir -p "$docs_dir"
docs_file="$docs_dir/$archive_name.sha256"
docs_tmp="$docs_file.tmp"
: > "$docs_tmp"
for doc in $documents; do
    [ -f "$repo/$doc" ] || continue
    printf '%s  %s\n' "$(rgy_sha256 "$repo/$doc")" "$doc" >> "$docs_tmp"
done
for media_file in $media; do
    printf '%s  %s\n' "$(rgy_sha256 "$repo/$media_file")" "$media_file" >> "$docs_tmp"
done
printf '%s  %s\n' "$(rgy_sha256 "$repo/$release_page")" "$release_page" >> "$docs_tmp"
for bench_file in $(cd "$repo/$benchmark_dir" && find . -type f | sed 's|^\./||'); do
    printf '%s  %s\n' "$(rgy_sha256 "$repo/$benchmark_dir/$bench_file")" "$benchmark_dir/$bench_file" >> "$docs_tmp"
done
# Ordinal sort to match build-release.ps1.
LC_ALL=C sort -k2 "$docs_tmp" > "$docs_file"
rm -f "$docs_tmp"
docs_count=$(wc -l < "$docs_file" | tr -d '[:space:]')
echo "documents: .dist/documents/$archive_name.sha256 ($docs_count files)"

# --- 7. the digest ----------------------------------------------------------
# Update .dist/SHA256SUMS for this release (keep other platforms' rows, drop stale versions).
sums="$out/SHA256SUMS"
tmp="$sums.tmp"
: > "$tmp"
if [ -f "$sums" ]; then
    # Strip trailing CR from Windows-generated rows and keep only this release.
    version_re=$(printf '%s' "$version" | sed 's/[.[\*^$\\]/\\&/g')
    grep "  rgy-v$version_re-" "$sums" | tr -d '\r' | grep -v "  $archive_name[[:space:]]*\$" >> "$tmp" || true
fi
sha=$(rgy_sha256 "$archive")
printf '%s  %s\n' "$sha" "$archive_name" >> "$tmp"
# Deduplicate by filename and sort in LC_ALL=C byte order.
awk '{ sub(/\r$/, "", $2) } !seen[$2]++' "$tmp" | LC_ALL=C sort -k2 > "$sums"
rm -f "$tmp"
echo "checksum: .dist/SHA256SUMS ($sha  $archive_name)"

echo ""
echo "built $archive_name"
