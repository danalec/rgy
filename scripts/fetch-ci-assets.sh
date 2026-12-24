#!/usr/bin/env bash
# fetch-ci-assets.sh -- collect CI run artifacts into .dist/ and write
# SHA256SUMS (twin of scripts/fetch-ci-assets.ps1).
#
# Usage:
#   ./scripts/fetch-ci-assets.sh <run-id>
#   ./scripts/fetch-ci-assets.sh --dir <directory-with-downloaded-artifacts>
#
# Requires a green run when fetching by id. Replaces existing .dist/ archives
# for the current version instead of merging them.
set -u

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

RUN=""
DIR=""
REPO="danalec/rgy"

# Reject unknown options via shared helper (exit 2).
. "$ROOT/scripts/lib/options.sh"
. "$ROOT/scripts/lib/digest.sh"
rgy_read_options "" "dir=DIR repo=REPO" "run=RUN" "$@"

if [ -z "$RUN" ] && [ -z "$DIR" ]; then
    echo "usage: fetch-ci-assets.sh <run-id> | --dir <directory>" >&2
    exit 1
fi
if [ -n "$RUN" ] && [ -n "$DIR" ]; then
    echo "--dir and a run id are two different sources: name one of them" >&2
    exit 1
fi

# Read release version from workspace helper.
VERSION=$(bash "$ROOT/scripts/lib/version.sh") || exit 1
[ -n "$VERSION" ] || exit 1

WORK=""
if [ -n "$DIR" ]; then
    [ -d "$DIR" ] || { echo "no such directory: $DIR" >&2; exit 1; }
    WORK="$DIR"
    echo ">> rgy-v$VERSION: the artifacts in $DIR"
else
    command -v gh > /dev/null 2>&1 || { echo "gh not found: it is what reads a run's artifacts" >&2; exit 1; }
    status=$(gh run view "$RUN" --repo "$REPO" --json status,conclusion 2>/dev/null) || {
        echo "no run $RUN in $REPO" >&2
        exit 1
    }
    state=$(printf '%s' "$status" | sed -n 's/.*"status":"\([^"]*\)".*/\1/p')
    verdict=$(printf '%s' "$status" | sed -n 's/.*"conclusion":"\([^"]*\)".*/\1/p')
    echo ">> rgy-v$VERSION: the artifacts of run $RUN ($state/$verdict)"
    if [ "$state" != "completed" ] || [ "$verdict" != "success" ]; then
        echo "the run did not finish green: a release is assembled from a run that did" >&2
        exit 1
    fi
    WORK=$(mktemp -d)
    trap 'rm -rf "$WORK"' EXIT
    gh run download "$RUN" --repo "$REPO" --dir "$WORK" || {
        echo "the artifacts of run $RUN could not be downloaded" >&2
        exit 1
    }
fi

mkdir -p .dist/documents
# Replace any prior artifacts for this version.
echo ">> clearing .dist/ of the rgy-v$VERSION archives"
rm -f .dist/rgy-v"$VERSION"-*
rm -f .dist/documents/rgy-v"$VERSION"-*

# Each artifact dir holds archives at root and sidecars in documents/.
for art in "$WORK"/*/; do
    [ -d "$art" ] || continue
    for file in "$art"*.zip "$art"*.tar.gz; do
        [ -f "$file" ] || continue
        case "$(basename "$file")" in
            "rgy-v$VERSION-"*) mv -f "$file" .dist/ ;;
        esac
    done
    for sidecar in "$art"documents/*.sha256; do
        [ -f "$sidecar" ] || continue
        case "$(basename "$sidecar")" in
            "rgy-v$VERSION-"*) mv -f "$sidecar" .dist/documents/ ;;
        esac
    done
done

count=0
names=$(mktemp)
for archive in .dist/rgy-v"$VERSION"-*; do
    [ -f "$archive" ] || continue
    basename "$archive" >> "$names"
done
# Sort ordinally to match the PowerShell twin regardless of filesystem order.
LC_ALL=C sort -o "$names" "$names"
while IFS= read -r name; do
    [ -n "$name" ] || continue
    if [ ! -f ".dist/documents/$name.sha256" ]; then
        echo "$name has no document digests: the run that built it did not keep them" >&2
        exit 1
    fi
    echo "   $name"
    count=$((count + 1))
done < "$names"
rm -f "$names"
if [ "$count" -eq 0 ]; then
    echo "no rgy-v$VERSION archives were found: the run built another version, or none" >&2
    exit 1
fi

# Compute SHA-256 checksums for every archive of this version.
sums=$(mktemp)
for archive in .dist/rgy-v"$VERSION"-*; do
    [ -f "$archive" ] || continue
    printf '%s  %s\n' "$(rgy_sha256 "$archive")" "$(basename "$archive")" >> "$sums"
done
# Sort ordinally (LC_ALL=C) for sha256sum -c and twin parity.
LC_ALL=C sort -k2 "$sums" > .dist/SHA256SUMS
rm -f "$sums"

echo ">> .dist/ holds $count archives of rgy-v$VERSION and the SHA256SUMS over them"
