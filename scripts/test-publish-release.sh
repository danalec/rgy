#!/usr/bin/env bash
# test-publish-release.sh -- tests json_escape and release_assets_refusal
# extracted directly from scripts/publish-release.sh (counterpart to .ps1).
# Usage: bash scripts/test-publish-release.sh
# Exit: 0 if all checks pass, 1 otherwise.
set -u

here=$(cd "$(dirname "$0")" && pwd)
publish="$here/publish-release.sh"

# Takes no options; reject any argument identically to the .ps1 twin.
. "$here/lib/options.sh"
rgy_read_options "" "" "" "$@"

fail() {
    echo "test-publish-release: FAILED: $1" >&2
    exit 1
}

work=$(mktemp -d) || fail "there is no temporary directory to work in"
trap 'rm -rf "$work"' EXIT

echo "test-publish-release: the escaping of the release body"

command -v python3 > /dev/null 2>&1 ||
    fail "the JSON parser the check needs is not on this machine"

# Sample release body containing quotes, backslashes, and newlines.
body=$(cat <<'RGY_BODY'
Whole-filesystem name search and content search in one stack.

**Which file?** -- asked over the whole filesystem, then **what is inside it?** in the same query.

    searchctl --root ~ "invoice ext:pdf"
    searchctl --root ~ "invoice grep:tesla"

The release carries four binaries: ``searchctl`` (the command-line tool),
``searchd`` (the daemon: JSON lines over stdio, a pipe or a unix socket),
``rgy-autostart`` (put the daemon in place at login) and ``rgxy`` (the
launcher over the daemon: a floating window where there is a desktop, the
terminal where there is not).

A Windows path is a backslash too: C:\Users\rgy\searchctl.exe

**Assets**
- ``rgy-v0.1.2-x86_64-linux.tar.gz``
- ``SHA256SUMS``

Apache-2.0.
RGY_BODY
)

# Extract helpers directly from publish-release.sh.
sed -n '/^json_escape() {$/,/^}$/p' "$publish" > "$work/json_escape.sh"
sed -n '/^json_escape_is_valid() {$/,/^}$/p' "$publish" > "$work/json_escape_is_valid.sh"
[ -s "$work/json_escape.sh" ] ||
    fail "the escaping helper was not found in scripts/publish-release.sh"
[ -s "$work/json_escape_is_valid.sh" ] ||
    fail "the check the publish script uses was not found in scripts/publish-release.sh"
# shellcheck source=/dev/null
. "$work/json_escape.sh"
# shellcheck source=/dev/null
. "$work/json_escape_is_valid.sh"
# shellcheck source=/dev/null
. "$here/lib/digest.sh"

escaped=$(json_escape "$body")

# 1. escaped body is valid JSON.
printf '"%s"' "$escaped" |
    python3 -c "import json,sys; json.loads(sys.stdin.read())" > /dev/null 2>&1 ||
    fail "the escaped body is not valid JSON"
json_escape_is_valid "$escaped" ||
    fail "the escaped body is not valid JSON"
echo "ok: the escaped body is valid JSON"

# 2. parsed body round-trips cleanly (use stdout.buffer to avoid CRLF translation).
parsed=$(printf '"%s"' "$escaped" |
    python3 -c "import json,sys; sys.stdout.buffer.write(json.loads(sys.stdin.read()).encode())") ||
    fail "the parsed body is not the body that went in"
[ "$parsed" = "$body" ] ||
    fail "the parsed body is not the body that went in"
echo "ok: the parsed body is the body that went in"

# 3. digest matches the .ps1 twin's reference JSON output.
printf '%s' "$escaped" > "$work/escaped.json"
digest=$(rgy_sha256 "$work/escaped.json")
[ "$digest" = "ca28e40ba5921cc6f7d59454651c69f88bf50ea55ae5894c3a05e7c1165e948f" ] ||
    fail "the escaped body is not the bytes the twin produces"
echo "ok: the escaped body is the bytes the twin produces"

# 4. first-line-only escaping regression is rejected.
old_first=$(printf '%s\n' "$body" | head -1 | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g')
old_rest=$(printf '%s\n' "$body" | tail -n +2)
old="$old_first
$old_rest"
if json_escape_is_valid "$old"; then
    fail "the old escaping was not refused by the check"
fi
if printf '"%s"' "$old" |
    python3 -c "import json,sys; json.loads(sys.stdin.read())" > /dev/null 2>&1; then
    fail "the old escaping was not refused by the check"
fi
echo "ok: the old escaping is refused by the check"

# 5. publish mode checks release page and asset set in both directions.
sed -n '/^names_in_a_line() {$/,/^}$/p' "$publish" > "$work/names_in_a_line.sh"
sed -n '/^release_assets_refusal() {$/,/^}$/p' "$publish" > "$work/release_assets_refusal.sh"
[ -s "$work/names_in_a_line.sh" ] ||
    fail "the helper the assets check uses was not found in scripts/publish-release.sh"
[ -s "$work/release_assets_refusal.sh" ] ||
    fail "the assets check was not found in scripts/publish-release.sh"
# shellcheck source=/dev/null
. "$work/names_in_a_line.sh"
# shellcheck source=/dev/null
. "$work/release_assets_refusal.sh"

publish_refusal=$(release_assets_refusal publish docs/release-0.1.2.md "rgy-v0.1.2-x86_64-linux.tar.gz" "rgy-v0.1.2-avx2-windows.zip")
publish_expected="the release page does not match the assets of this release: the page names [rgy-v0.1.2-x86_64-linux.tar.gz] the release does not carry, and the release carries [rgy-v0.1.2-avx2-windows.zip] the page does not name"
[ "$publish_refusal" = "$publish_expected" ] ||
    fail "the publish mode did not refuse a page that does not match the release"
[ -z "$(release_assets_refusal publish docs/release-0.1.2.md "" "")" ] ||
    fail "the publish mode refused a page that matches the release"
echo "ok: the publish mode refuses a page that does not match the release"

# 6. manifests-only mode allows extra page assets, rejects unlisted run assets.
row_refusal=$(release_assets_refusal manifests-only docs/release-0.1.2.md "" "rgy-v0.1.2-avx2-windows.zip")
row_expected=$(printf '%s\n%s\n%s' \
    "the release page does not name the assets of this run: this run carries [rgy-v0.1.2-avx2-windows.zip] the page does not name" \
    "  the assets marker in docs/release-0.1.2.md names the whole release, and every archive this run carries has to be in it" \
    "  add the name to the marker and run this again")
[ "$row_refusal" = "$row_expected" ] ||
    fail "the manifests-only mode did not refuse an asset the page does not name"
[ -z "$(release_assets_refusal manifests-only docs/release-0.1.2.md "rgy-v0.1.2-x86_64-windows.zip" "")" ] ||
    fail "the manifests-only mode refused a page that names the other rows' assets"
echo "ok: the manifests-only mode refuses an asset the page does not name"

echo "escaped body sha256: $digest"
echo "test-publish-release: ok"
exit 0
