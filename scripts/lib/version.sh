# Resolve the release version from docs/release-<base>[.<fix>].md.
# Manifests hold 3 components; an optional 4th fix number lives only in the
# release page filename. Returns <base> if present, else the highest <base>.<n>.
#
#     version=$(rgy_release_version "$repo" "$base")
#
# PowerShell twin: version.ps1. Running directly prints the repo version.

rgy_release_version() {
    root=$1
    base=$2
    if [ -f "$root/docs/release-$base.md" ]; then
        printf '%s\n' "$base"
        return 0
    fi
    best=""
    for page in "$root/docs/release-$base".*.md; do
        [ -f "$page" ] || continue
        fix=${page##*/release-$base.}
        fix=${fix%.md}
        [ -n "$fix" ] || continue
        case "$fix" in
            *[!0-9]*) continue ;;
        esac
        if [ -z "$best" ] || [ "$fix" -gt "$best" ]; then
            best=$fix
        fi
    done
    if [ -n "$best" ]; then
        printf '%s.%s\n' "$base" "$best"
        return 0
    fi
    echo "the tree carries no page for $base: neither docs/release-$base.md nor docs/release-$base.<n>.md" >&2
    return 1
}

# When invoked directly (not sourced), print this repo's release version.
if [ "${BASH_SOURCE[0]}" = "$0" ]; then
    here=$(cd "$(dirname "$0")" && pwd)
    root=$(cd "$here/../.." && pwd)
    base=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/bins/searchctl/Cargo.toml" | head -1)
    [ -n "$base" ] || { echo "no version in bins/searchctl/Cargo.toml" >&2; exit 1; }
    rgy_release_version "$root" "$base" || exit 1
fi
