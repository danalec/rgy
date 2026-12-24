#!/usr/bin/env bash
# publish-homebrew.sh -- publish the formula to danalec/homebrew-rgy (not
# Homebrew/homebrew-core). Verifies release URLs exist, copies Formula/*.rb
# into a shallow tap clone, commits, and pushes to main.
#
#   ./scripts/publish-homebrew.sh [--version 0.1.0] [--dry-run]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

VERSION=""
FORMULA="rgy-search"
DRY_RUN=0
TAP_REPO="danalec/homebrew-rgy"

# Shared option parser; unknown options fail cleanly on both platforms.
. "$ROOT/scripts/lib/options.sh"
rgy_read_options "dryrun=DRY_RUN" "version=VERSION formula=FORMULA" "" "$@"

formula_file="Formula/$FORMULA.rb"
if [ ! -f "$formula_file" ]; then
    echo "no formula at $formula_file" >&2
    exit 1
fi

# Default version, URLs, and SHA-256 digests come from the formula file.
if [ -z "$VERSION" ]; then
    VERSION=$(sed -n 's/^ *version "\(.*\)"/\1/p' "$formula_file" | head -1)
fi
[ -n "$VERSION" ] || { echo "no version in $formula_file" >&2; exit 1; }

urls=$(sed -n 's/^ *url "\(.*\)"/\1/p' "$formula_file")
shas=$(sed -n 's/^ *sha256 "\(.*\)"/\1/p' "$formula_file")
[ -n "$urls" ] || { echo "no url in $formula_file" >&2; exit 1; }
[ -n "$shas" ] || { echo "no sha256 in $formula_file" >&2; exit 1; }

echo ">> rgy-search $VERSION ($FORMULA)"
echo ">> url   $(printf '%s\n' "$urls" | head -1)"
echo ">> sha256 $(printf '%s\n' "$shas" | head -1)"

# --- 1. verify release artifacts exist ---------------------------------------
for u in $urls; do
    echo ">> checking the release: $u"
    if ! curl -fsSLI "$u" > /dev/null 2>&1; then
        echo "the release artifact is not there yet: $u" >&2
        echo "publish the release first (scripts/publish-release.ps1), then run this" >&2
        exit 1
    fi
done

# --- 2. the tap -------------------------------------------------------------
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
echo ">> cloning $TAP_REPO"
git clone --quiet --depth 1 "https://github.com/$TAP_REPO.git" "$work/tap"
cp "$formula_file" "$work/tap/$formula_file"

# --- 3. the commit ----------------------------------------------------------
git -C "$work/tap" add "$formula_file"
# Skip empty commit if the tap already has the exact formula.
if ! git -C "$work/tap" -c user.name="danalec" -c user.email="danalec@gmail.com" \
    commit --quiet -m "$FORMULA $VERSION"; then
    echo ">> the tap already carries this formula; nothing to publish"
    exit 0
fi

if [ "$DRY_RUN" -eq 1 ]; then
    echo "[dry-run] would push $FORMULA $VERSION to $TAP_REPO main"
    git -C "$work/tap" show --stat --oneline HEAD
    exit 0
fi

echo ">> pushing $FORMULA $VERSION to $TAP_REPO main"
if [ -n "${GH_TOKEN:-}" ]; then
    b64=$(printf 'x-access-token:%s' "$GH_TOKEN" | base64 | tr -d '\n')
    git -C "$work/tap" -c "http.extraheader=AUTHORIZATION: basic $b64" push --quiet "https://github.com/$TAP_REPO.git" HEAD:main
else
    git -C "$work/tap" push --quiet "https://github.com/$TAP_REPO.git" HEAD:main
fi

echo ""
echo ">> published to https://github.com/$TAP_REPO"
echo ">> install: brew tap danalec/rgy && brew install $FORMULA"
