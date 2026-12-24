#!/usr/bin/env bash
# release-linux.sh -- build the Linux release artifact on a Linux host and
# copy it plus digests into .dist/.
#
#   ./scripts/release-linux.sh [ref] [--host user@host]
#
# Flow: push ref to forgejo -> build via scripts/build-release.sh on host ->
# scp artifacts and SHA256SUMS back to .dist/. Requires git, ssh, and scp.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

REF="main"
# Both addresses must be supplied via env or flags; never hardcoded.
HOST="${RGY_RELEASE_HOST:-}"
FORGEJO_URL="${RGY_FORGEJO_URL:-}"

# Shared option parser; unknown options are rejected, ref is positional.
. "$ROOT/scripts/lib/options.sh"
rgy_read_options "" "host=HOST" "ref=REF" "$@"

if [ -z "$HOST" ]; then
    echo "RGY_RELEASE_HOST is not set: the Linux artifact is built on a Linux host" >&2
    echo "set it, or pass --host user@host" >&2
    exit 1
fi
if [ -z "$FORGEJO_URL" ]; then
    echo "RGY_FORGEJO_URL is not set: the forgejo that hosts the release is not in this repository" >&2
    echo "set it to the forgejo's base URL, e.g. RGY_FORGEJO_URL=http://host:3000" >&2
    exit 1
fi
FORGEJO="${FORGEJO_URL%/}/danalec/rgy.git"
REMOTE="/tmp/rgy-release"

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' bins/searchctl/Cargo.toml | head -1)"
[ -n "$VERSION" ] || { echo "no version in bins/searchctl/Cargo.toml" >&2; exit 1; }
TAG="rgy-v$VERSION"

echo ">> rgy $VERSION ($TAG) on $HOST"

echo ">> pushing $REF to forgejo"
# Ensure the push succeeds so the host does not build a stale ref.
git push forgejo "$REF" 2>&1 | tail -1

echo ">> syncing the source on $HOST"
# Try git clone first; fall back to `git archive` + scp when the private
# forgejo rejects unauthenticated clones from the build host.
if ssh "$HOST" "rm -rf '$REMOTE' && mkdir -p '$REMOTE' && git clone --depth 1 --branch '$REF' '$FORGEJO' '$REMOTE/src'" 2>/dev/null; then
    echo "   the clone worked: the host read the forgejo itself"
else
    echo "   the clone did not work (a private repository and no credential on the host)"
    echo "   falling back to the bytes of the commit: git archive + scp"
    # Prefix src/ unpacks to $REMOTE/src, matching the clone layout.
    local_tar="$(mktemp)"
    git archive --prefix=src/ --format=tar "$REF" > "$local_tar"
    scp -q "$local_tar" "$HOST:/tmp/rgy-release-src.tar"
    rm -f "$local_tar"
    # Wipe any partial tree left by the failed clone before unpacking.
    ssh "$HOST" "rm -rf '$REMOTE/src' && mkdir -p '$REMOTE' && tar -xf /tmp/rgy-release-src.tar -C '$REMOTE' && rm -f /tmp/rgy-release-src.tar"
fi

echo ">> building on $HOST (this takes a few minutes)"
# Build and run the release gate on the remote host.
ssh "$HOST" "bash '$REMOTE/src/scripts/build-release.sh' --version '$VERSION'"

echo ">> fetching the artifacts to .dist/"
mkdir -p .dist
# Merge host digests into existing local SHA256SUMS (e.g. Windows entries).
if [ -f .dist/SHA256SUMS ]; then
    cp .dist/SHA256SUMS .dist/SHA256SUMS.local
fi
scp -q "$HOST:$REMOTE/src/.dist/rgy-v$VERSION-*.tar.gz" .dist/
scp -q "$HOST:$REMOTE/src/.dist/SHA256SUMS" .dist/SHA256SUMS.host
if [ -f .dist/SHA256SUMS.local ]; then
    cat .dist/SHA256SUMS.local .dist/SHA256SUMS.host | LC_ALL=C sort -k2 -u > .dist/SHA256SUMS
    rm -f .dist/SHA256SUMS.local .dist/SHA256SUMS.host
else
    mv .dist/SHA256SUMS.host .dist/SHA256SUMS
fi
# Fetch document SHA-256 sidecars required by the publish step.
mkdir -p .dist/documents
scp -q "$HOST:$REMOTE/src/.dist/documents/rgy-v$VERSION-*.sha256" .dist/documents/
ssh "$HOST" "rm -rf '$REMOTE'"

echo ">> .dist/ now holds:"
ls -l .dist/
echo ">> next: publish-release.ps1 -Version $VERSION (bumps the winget digest and the installer pins)"
