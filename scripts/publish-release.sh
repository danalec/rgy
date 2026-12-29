#!/usr/bin/env bash
# publish-release.sh -- publish an rgy release end to end (Linux/macOS twin of publish-release.ps1).
#
#   bash scripts/publish-release.sh                 # full pipeline
#   bash scripts/publish-release.sh --skip-tests    # trust the build
#   bash scripts/publish-release.sh --skip-build    # reuse existing .dist/
#   bash scripts/publish-release.sh --dry-run       # show, don't touch
#   bash scripts/publish-release.sh --private       # keep the GitHub mirror private
#   bash scripts/publish-release.sh --commit        # commit the release data
#   bash scripts/publish-release.sh --with-github   # also publish flat mirror to GitHub
#   bash scripts/publish-release.sh --variant avx2
#
# Uses `git credential fill` for Forgejo and `gh` for GitHub.
# Pipeline: build -> tag + push -> Forgejo release/assets from .dist/ -> optional GitHub
# flat mirror (--with-github) -> brew formula -> installer pins -> optional --commit.
# Winget manifests are owned by publish-release.ps1.
set -u

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
cd "$repo"

version=""
skip_tests=0
dry_run=0
private=0
manifests_only=0
commit=0
with_github=0
# Publish existing .dist/ artifacts without rebuilding.
skip_build=0
# Empty means host triple; pass explicitly in matrix builds.
target=""
# Build flavor: portable, avx2, znver4, avx512.
variant="portable"

# Shared option parser; unknown options fail instead of running a release.
. "$here/lib/options.sh"
. "$here/lib/digest.sh"
. "$here/lib/version.sh"
rgy_read_options "skiptests=skip_tests dryrun=dry_run private=private manifestsonly=manifests_only commit=commit withgithub=with_github skipbuild=skip_build" \
                 "version=version target=target variant=variant" "" "$@"

case "$variant" in
    portable|avx2|znver4|avx512) ;;
    *) echo "unknown variant: $variant (portable, avx2, znver4, avx512)" >&2; exit 2 ;;
esac

[ -n "$version" ] || version=$(sed -n 's/^version = "\(.*\)"/\1/p' bins/searchctl/Cargo.toml | head -1)
[ -n "$version" ] || { echo "no version in bins/searchctl/Cargo.toml" >&2; exit 1; }

# Resolve optional 4th release segment from docs/release-<ver>.md.
version=$(rgy_release_version "$repo" "$version") || exit 1

tag="rgy-v$version"
# Forgejo base URL is provided via RGY_FORGEJO_URL (not hardcoded in repo).
forgejo_url="${RGY_FORGEJO_URL:-}"
if [ -z "$forgejo_url" ]; then
    echo "RGY_FORGEJO_URL is not set: the forgejo that hosts the release is not in this repository" >&2
    echo "set it to the forgejo's base URL, e.g. RGY_FORGEJO_URL=http://host:3000" >&2
    exit 1
fi
forgejo_url="${forgejo_url%/}"
repo_api="$forgejo_url/api/v1/repos/danalec/rgy"
forgejo="$forgejo_url/danalec/rgy"
# git credential fill expects host[:port] without scheme or path.
forgejo_proto=$(printf '%s' "$forgejo_url" | sed -n 's|^\([a-zA-Z][a-zA-Z0-9+.-]*\)://.*|\1|p')
[ -n "$forgejo_proto" ] || forgejo_proto="http"
forgejo_host=$(printf '%s' "$forgejo_url" | sed -e 's|^[a-zA-Z][a-zA-Z0-9+.-]*://||' -e 's|/.*$||')
gh_repo="danalec/rgy"
gh="https://github.com/$gh_repo"

# --- 1. build ---------------------------------------------------------------
build_args="--version $version --variant $variant"
[ -n "$target" ] && build_args="$build_args --target $target"
[ "$skip_tests" -eq 1 ] && build_args="$build_args --skip-tests"

# Never rebuild on --dry-run or --skip-build; publish existing .dist/ bytes.
if [ "$dry_run" -eq 1 ]; then
    echo "[dry-run] the build was not run: the .dist is what it is"
elif [ "$skip_build" -eq 1 ]; then
    echo "the build was not run: the .dist is what it is"
else
    # shellcheck disable=SC2086
    bash "$here/build-release.sh" $build_args || { echo "the build failed" >&2; exit 1; }
fi

# Explicit asset list: SHA256SUMS first, then LC_ALL=C sorted rgy-v$version-*.
assets=""
[ -f .dist/SHA256SUMS ] && assets="$assets .dist/SHA256SUMS"
for f in $(ls -1 .dist/rgy-v"$version"-* 2>/dev/null | LC_ALL=C sort); do
    [ -f "$f" ] && assets="$assets $f"
done
if [ -z "$assets" ]; then
    echo "no assets to publish: .dist/ holds nothing for $tag" >&2
    echo "run scripts/build-release.sh first" >&2
    exit 1
fi

# --- 2. the assets are what the build digested ------------------------------
# Verify every asset against .dist/SHA256SUMS before publishing.
sums=".dist/SHA256SUMS"
if [ -f "$sums" ]; then
    for asset in $assets; do
        name=$(basename "$asset")
        [ "$name" = "SHA256SUMS" ] && continue
        # Strip trailing CR (shared with Windows) and normalize digest case to lowercase.
        want=$(awk -v n="$name" '{ sub(/\r$/, "", $2) } $2 == n { print tolower($1); exit }' "$sums")
        count=$(awk -v n="$name" '{ sub(/\r$/, "", $2) } $2 == n { c++ } END { print c + 0 }' "$sums")
        if [ "$count" -gt 1 ]; then
            echo "$name is named $count times in $sums: a digests file that names the same archive twice is a file nobody can read" >&2
            exit 1
        fi
        if [ -z "$want" ]; then
            echo "$name has no digest: the build did not digest it" >&2
            exit 1
        fi
        got=$(rgy_sha256 "$asset")
        if [ "$want" != "$got" ]; then
            echo "$name does not match the digest the build wrote" >&2
            echo "  expected $want" >&2
            echo "  got      $got" >&2
            exit 1
        fi
    done
fi

# --- 2b. the archives carry the documents the tree has ----------------------
# Verify packed document digests in .dist/documents/<asset>.sha256 match the tree.
docs_root="$repo/.dist/documents"
for asset in $assets; do
    name=$(basename "$asset")
    [ "$name" = "SHA256SUMS" ] && continue
    sidecar="$docs_root/$name.sha256"
    if [ ! -f "$sidecar" ]; then
        echo "$name has no document digests: it was built by a build that did not write them" >&2
        echo "  rebuild it with scripts/build-release.sh, and copy .dist/documents/ with it" >&2
        exit 1
    fi
    docs_count=0
    while IFS= read -r row; do
        [ -n "$row" ] || continue
        want=$(printf '%s' "$row" | awk '{ print $1 }')
        doc=$(printf '%s' "$row" | sed 's/^[0-9a-fA-F]*  //')
        docs_count=$((docs_count + 1))
        if [ ! -f "$repo/$doc" ]; then
            echo "$name carries a $doc that the tree does not have" >&2
            exit 1
        fi
        got=$(rgy_sha256 "$repo/$doc")
        if [ "$want" != "$got" ]; then
            echo "$name carries a $doc that is not the tree's: the archive has $want, the tree has $got" >&2
            exit 1
        fi
    done < "$sidecar"
    echo "documents: $name carries the tree's documents ($docs_count files)"
done

# Sanity-check Formula/rgy-search.rb before tagging or publishing.
formula="Formula/rgy-search.rb"
mac_arches="aarch64-apple-darwin x86_64-apple-darwin"
if [ -f "$formula" ]; then
    url_lines=$(grep -c '^[[:space:]]*url "' "$formula" || true)
    sha_lines=$(grep -c '^[[:space:]]*sha256 "' "$formula" || true)
    if [ "$url_lines" != "$sha_lines" ]; then
        echo "the formula carries $url_lines url lines and $sha_lines sha256 lines: they do not pair up" >&2
        exit 1
    fi
    for arch in $mac_arches; do
        [ -f ".dist/rgy-v$version-$arch.tar.gz" ] || continue
        named=$(grep -c -- "-$arch\.tar\.gz" "$formula" || true)
        if [ "$named" -eq 0 ]; then
            echo "the formula does not name $arch: this release publishes it and the formula would not install it" >&2
            exit 1
        fi
        if [ "$named" -gt 1 ]; then
            echo "the formula names $arch $named times: a formula that names the same archive twice is a formula nobody can read" >&2
            exit 1
        fi
    done
fi

# Ensure refs/heads/main contains HEAD (installers and docs link to main).
if [ "$manifests_only" -eq 0 ] && git rev-parse --verify --quiet refs/heads/main > /dev/null; then
    if ! git merge-base --is-ancestor HEAD main; then
        behind=$(git rev-list --count main..HEAD)
        echo "main does not carry the release commit: main is $behind commits behind HEAD" >&2
        echo "  the README, the installers and the winget manifests point at main, and they would answer with the older tree" >&2
        echo "  merge the branch into main (git merge --ff-only <branch>) and run this again" >&2
        exit 1
    fi
fi

# --- 2c. the release body ----------------------------------------------------
# Read docs/release-<version>.md as LF-normalized UTF-8 without trailing newline.
# Required markers: `<!-- platform -->` and `<!-- assets: ... -->`.
page="docs/release-$version.md"
if [ ! -f "$page" ]; then
    echo "the release page is not there: $page" >&2
    exit 1
fi
body=$(tr -d '\r' < "$page")

platform_markers=$(printf '%s\n' "$body" | grep -c '^<!-- platform -->$')
if [ "$platform_markers" -ne 1 ]; then
    echo "the release page does not carry exactly one platform marker: $page" >&2
    exit 1
fi
# Kept byte-for-byte identical to publish-release.ps1.
platform_sentence="The history of this project lives here, on the Forgejo; the GitHub repository is a flat mirror of this release — one commit, no parents."
body=$(printf '%s\n' "$body" | sed -e "s|^<!-- platform -->\$|$platform_sentence|")

assets_markers=$(printf '%s\n' "$body" | grep -c '^<!-- assets: ')
if [ "$assets_markers" -ne 1 ]; then
    echo "the release page does not carry exactly one assets marker: $page" >&2
    exit 1
fi
page_assets=$(printf '%s\n' "$body" | sed -n 's|^<!-- assets: \(.*\) -->$|\1|p')
page_asset_list=$(printf '%s\n' "$page_assets" | tr -s ' \t' '\n' | grep -v '^$' | LC_ALL=C sort -u)
release_asset_list=$(for a in $assets; do basename "$a"; done | LC_ALL=C sort -u)

list_difference() {
    local first="$1" second="$2" name out=""
    for name in $first; do
        if ! printf '%s\n' "$second" | grep -qxF -- "$name"; then
            out="$out $name"
        fi
    done
    printf '%s' "$out"
}

# Join names with ", " or print "none" when empty.
names_in_a_line() {
    local out="" first=1 name
    for name in $1; do
        if [ $first -eq 1 ]; then out="$name"; first=0; else out="$out, $name"; fi
    done
    if [ -z "$out" ]; then out="none"; fi
    printf '%s' "$out"
}

# Compare page vs release assets; manifests-only checks only missing release entries.
release_assets_refusal() {
    local mode="$1" page="$2" only_page="$3" only_release="$4"
    if [ "$mode" = "manifests-only" ]; then
        [ -n "$only_release" ] || return 0
        printf '%s\n' "the release page does not name the assets of this run: this run carries [$(names_in_a_line "$only_release")] the page does not name"
        printf '%s\n' "  the assets marker in $page names the whole release, and every archive this run carries has to be in it"
        printf '%s\n' "  add the name to the marker and run this again"
        return 0
    fi
    if [ -n "$only_page" ] || [ -n "$only_release" ]; then
        printf '%s\n' "the release page does not match the assets of this release: the page names [$(names_in_a_line "$only_page")] the release does not carry, and the release carries [$(names_in_a_line "$only_release")] the page does not name"
        return 0
    fi
    return 0
}

only_page=$(list_difference "$page_asset_list" "$release_asset_list")
only_release=$(list_difference "$release_asset_list" "$page_asset_list")
assets_mode="publish"
if [ "$manifests_only" -eq 1 ]; then
    assets_mode="manifests-only"
fi
refusal=$(release_assets_refusal "$assets_mode" "$page" "$only_page" "$only_release")
if [ -n "$refusal" ]; then
    printf '%s\n' "$refusal" >&2
    exit 1
fi

# Escape backslash, quote, and newline across every line (joined with literal `\n`).
json_escape() {
    printf '%s\n' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' |
        awk 'NR > 1 { printf "%s", "\\n" } { printf "%s", $0 }'
}

# Reject raw newlines, unescaped quotes, and CR/TAB in an escaped JSON string.
json_escape_is_valid() {
    printf '%s' "$1" | awk '
        # A second record is a raw newline: the escaped body is one
        # line, and a newline in it is a newline the forgejo reads.
        NR > 1 { bad = 1 }
        {
            n = length($0)
            for (i = 1; i <= n; i++) {
                c = substr($0, i, 1)
                # A backslash takes the next character with it: what
                # follows an escaped quote is a quote that does not
                # end the string.
                if (c == "\\") { i++; continue }
                if (c == "\"" || c == "\r" || c == "\t") { bad = 1 }
            }
        }
        END { exit (bad ? 1 : 0) }'
}

# Escape and validate body before creating the tag.
escaped_body=$(json_escape "$body")
if ! json_escape_is_valid "$escaped_body"; then
    echo "the release body is not valid JSON: the escaping is broken" >&2
    exit 1
fi

# Print raw body SHA-256 on dry run for cross-twin comparison.
if [ "$dry_run" -eq 1 ]; then
    body_file=$(mktemp) || { echo "there is no temporary file to write the body into" >&2; exit 1; }
    printf '%s' "$body" > "$body_file"
    body_digest=$(rgy_sha256 "$body_file")
    rm -f "$body_file"
    echo "the release body: $body_digest"
fi

# --- 3. tag + push ---------------------------------------------------------
if [ "$manifests_only" -eq 1 ]; then
    echo "[manifests-only] the tag is not created"
elif git tag -l "$tag" | grep -q .; then
    echo "tag $tag already exists"
elif [ "$dry_run" -eq 1 ]; then
    echo "[dry-run] git tag $tag; git push forgejo $tag"
else
    git tag "$tag"
    git push forgejo "$tag"
fi

# --- 4. forgejo release + assets -------------------------------------------
# Fetch credentials via `git credential fill` only when calling the Forgejo API.
fetch_credentials() {
    cred=$(printf 'protocol=%s\nhost=%s\n\n' "$forgejo_proto" "$forgejo_host" | git credential fill 2>/dev/null)
    user=$(printf '%s\n' "$cred" | sed -n 's/^username=//p')
    pass=$(printf '%s\n' "$cred" | sed -n 's/^password=//p')
    if [ -z "$user" ] || [ -z "$pass" ]; then
        echo "no git credentials for the forgejo" >&2
        exit 1
    fi
    auth=$(printf '%s:%s' "$user" "$pass" | base64 | tr -d '\n')
}

# Read the first "id" field (the release id, before asset ids).
release_id_of() {
    id=$(printf '%s' "$1" | sed -n 's/^[[:space:]]*{[[:space:]]*"id"[[:space:]]*:[[:space:]]*\([0-9]\+\).*/\1/p' | head -1)
    if [ -z "$id" ]; then
        id=$(printf '%s' "$1" | grep -o '"id"[[:space:]]*:[[:space:]]*[0-9]\+' | head -1 | grep -o '[0-9]\+')
    fi
    printf '%s' "$id"
}

# Extract escaped JSON "body" string, stopping at the first unescaped quote.
release_body_of() {
    printf '%s' "$1" | awk '
        {
            i = index($0, "\"body\":\"")
            if (i == 0) next
            rest = substr($0, i + 8)
            j = 1
            while (j <= length(rest)) {
                c = substr(rest, j, 1)
                if (c == "\\") { j += 2; continue }
                if (c == "\"") break
                j++
            }
            print substr(rest, 1, j - 1)
            exit
        }'
}

release=""
if [ "$manifests_only" -eq 1 ]; then
    echo "[manifests-only] the forgejo release is not touched"
elif [ "$dry_run" -eq 1 ]; then
    echo "[dry-run] create/patch the forgejo release $tag and upload:"
    for a in $assets; do printf '    %s\n' "$(basename "$a")"; done
else
    fetch_credentials
    release=$(curl -fsSL -H "Authorization: Basic $auth" "$repo_api/releases/tags/$tag" 2>/dev/null || true)
    if [ -n "$release" ]; then
        echo "release exists: $forgejo/releases/tag/$tag"
    else
        echo "release $tag does not exist yet"
    fi
    release_id=""
    if [ -n "$release" ]; then
        release_id=$(release_id_of "$release")
        current_body=$(release_body_of "$release")
        if [ "$current_body" != "$escaped_body" ]; then
            curl -fsSL -X PATCH -H "Authorization: Basic $auth" \
                -H "Content-Type: application/json" \
                -d "{\"name\":\"rgy v$version\",\"body\":\"$escaped_body\"}" \
                "$repo_api/releases/$release_id" > /dev/null \
                || { echo "the release could not be updated" >&2; exit 1; }
            echo "release updated"
        fi
    else
        created=$(curl -fsSL -X POST -H "Authorization: Basic $auth" \
            -H "Content-Type: application/json" \
            -d "{\"tag_name\":\"$tag\",\"name\":\"rgy v$version\",\"body\":\"$escaped_body\"}" \
            "$repo_api/releases") || { echo "the release could not be created" >&2; exit 1; }
        release_id=$(release_id_of "$created")
        echo "release created: $forgejo/releases/tag/$tag"
    fi
    if [ -z "$release_id" ]; then
        echo "the release id could not be read: the forgejo answered with something this script does not understand" >&2
        exit 1
    fi

    for asset in $assets; do
        name=$(basename "$asset")
        # Delete existing asset of the same name first (Forgejo rejects duplicate names).
        stale=$(printf '%s' "$release" | grep -o "\"id\":[0-9]*,\"name\":\"$name\"" | head -1 | grep -o '[0-9]\+' | head -1)
        if [ -n "$stale" ]; then
            curl -fsSL -X DELETE -H "Authorization: Basic $auth" \
                "$repo_api/releases/$release_id/assets/$stale" > /dev/null
            echo "replaced asset: $name"
        fi
        curl -fsSL -X POST -H "Authorization: Basic $auth" \
            -H "Content-Type: application/octet-stream" \
            --data-binary "@$asset" \
            "$repo_api/releases/$release_id/assets?name=$name" > /dev/null \
            || { echo "the upload of $name failed" >&2; exit 1; }
        # Two-decimal MB with dot separator (LC_ALL=C), matching publish-release.ps1.
        bytes=$(wc -c < "$asset" | tr -d ' ')
        size=$(LC_ALL=C awk -v b="$bytes" 'BEGIN { printf "%.2f", b / 1048576 }')
        echo "uploaded: $name ($size MB)"
    done
fi

# --- 5. GitHub release -----------------------------------------------------
# GitHub holds a single-commit flat mirror (HEAD^{tree}, no parents) on main + $tag.
# Left untouched unless --with-github is passed.
if [ "$with_github" -eq 0 ]; then
    echo "the GitHub mirror is left alone: it is a flat mirror, and a push of the branches and the tag would replace it with the full history"
elif [ "$manifests_only" -eq 1 ]; then
    echo "[manifests-only] the GitHub release is not touched"
elif [ "$dry_run" -eq 1 ]; then
    echo "[dry-run] write the flat commit (HEAD's tree, no parent) and push it as main to $gh_repo, with $tag on the same commit"
    echo "[dry-run] create the GitHub release $tag in $gh_repo"
else
    if ! gh auth status > /dev/null 2>&1; then
        echo "gh is not authenticated" >&2
        exit 1
    fi
    if ! gh repo view "$gh_repo" > /dev/null 2>&1; then
        if [ "$private" -eq 1 ]; then
            gh repo create "$gh_repo" --private --source . --remote github \
                || { echo "the GitHub mirror could not be created" >&2; exit 1; }
        else
            gh repo create "$gh_repo" --public --source . --remote github \
                || { echo "the GitHub mirror could not be created" >&2; exit 1; }
        fi
    fi
    if ! git remote get-url github > /dev/null 2>&1; then
        git remote add github "$gh.git" || { echo "the github remote could not be added" >&2; exit 1; }
    fi
    # Force-push root commit directly to $gh.git (the `github` remote push URL is
    # disabled locally to avoid accidentally pushing full history).
    flat=$(git commit-tree "$(git rev-parse --verify 'HEAD^{tree}')" \
        -m "rgy $version: the flat mirror of the release $tag" \
        -m "The history lives on the Forgejo; this commit carries the tree of $tag.") \
        || { echo "the flat commit could not be written" >&2; exit 1; }
    git push -f "$gh.git" "$flat:refs/heads/main" \
        || { echo "the flat commit could not be pushed to the GitHub mirror" >&2; exit 1; }
    git push -f "$gh.git" "$flat:refs/tags/$tag" \
        || { echo "the tag could not be pushed to the GitHub mirror" >&2; exit 1; }
    gh repo edit "$gh_repo" --default-branch main || { echo "the default branch of the mirror could not be set to main" >&2; exit 1; }

    if gh release view "$tag" --repo "$gh_repo" > /dev/null 2>&1; then
        gh release delete "$tag" --repo "$gh_repo" --yes \
            || { echo "the previous GitHub release could not be deleted" >&2; exit 1; }
    fi
    files=""
    for a in $assets; do files="$files $a"; done
    # shellcheck disable=SC2086
    gh release create "$tag" $files --repo "$gh_repo" --title "rgy v$version" --notes "$body" \
        || { echo "the GitHub release could not be created" >&2; exit 1; }
    echo "github release: $gh/releases/tag/$tag"
fi

# --- 6. the brew formula ----------------------------------------------------
# Rewrite Formula/rgy-search.rb per architecture for macOS archives present in .dist/;
# absent architectures keep their placeholders.
mac_assets=""
for arch in $mac_arches; do
    f=".dist/rgy-v$version-$arch.tar.gz"
    [ -f "$f" ] && mac_assets="$mac_assets $f"
done

if [ -z "$mac_assets" ]; then
    echo "brew formula: not touched (no macOS archive in .dist/)"
elif [ "$dry_run" -eq 1 ]; then
    echo "[dry-run] brew formula -> version $version"
    for f in $mac_assets; do echo "    $(basename "$f")"; done
else
    digests=""
    for f in $mac_assets; do
        arch=$(basename "$f")
        arch=${arch#"rgy-v$version-"}
        arch=${arch%.tar.gz}
        digests="$digests $arch=$(rgy_sha256 "$f")"
    done
    awk -v digests="$digests" -v base="$gh/releases/download/$tag" -v ver="$version" '
        BEGIN {
            n = split(digests, D, " ")
            for (i = 1; i <= n; i++) {
                split(D[i], kv, "=")
                digest[kv[1]] = kv[2]
            }
            pending = ""
            vi = 0
        }
        $0 ~ /^[[:space:]]*url "/ {
            line = $0
            sub(/^[^"]*"/, "", line)
            sub(/".*$/, "", line)
            count = split(line, parts, "/")
            file = parts[count]
            arch = ""
            for (a in digest) {
                if (file ~ ("-" a "[.]tar[.]gz$")) arch = a
            }
            if (arch != "") {
                match($0, /^[[:space:]]*/)
                printf "%surl \"%s/rgy-v%s-%s.tar.gz\"\n", substr($0, 1, RLENGTH), base, ver, arch
                pending = arch
                next
            }
            pending = ""
            print
            next
        }
        $0 ~ /^[[:space:]]*sha256 "/ {
            if (pending != "") {
                match($0, /^[[:space:]]*/)
                printf "%ssha256 \"%s\"\n", substr($0, 1, RLENGTH), digest[pending]
                pending = ""
                next
            }
            print
            next
        }
        $0 ~ /^[[:space:]]*version "/ && vi++ == 0 {
            match($0, /^[[:space:]]*/)
            printf "%sversion \"%s\"\n", substr($0, 1, RLENGTH), ver; next
        }
        { print }
    ' "$formula" > "$formula.tmp" && mv "$formula.tmp" "$formula"
    for arch in $mac_arches; do
        [ -f ".dist/rgy-v$version-$arch.tar.gz" ] && continue
        echo "brew formula: $arch keeps its placeholder: this release carries no $arch archive"
    done
    echo "brew formula updated: version $version"
    for f in $mac_assets; do
        echo "    $(rgy_sha256 "$f")  $(basename "$f")"
    done
fi

# --- 7. the installer pins ----------------------------------------------------
# Rewrite install.{sh,ps1} digests from .dist/; absent assets stay placeholders.
set_pin() {
    file="$1"; sha="$2"; pattern="$3"
    if [ ! -f "$file" ]; then
        echo "installer pin: $file not found, skipped"
        return 0
    fi
    # Use -i.bak for GNU/BSD sed portability; pattern preserves groups 1 and 2 around the digest.
    sed -i.bak -E "s#$pattern#\1$sha\2#" "$file" || { echo "the pin in $file could not be rewritten" >&2; exit 1; }
    # Match both 3- and 4-segment tags (rgy-vX.Y.Z[.W]) so re-runs stay idempotent.
    sed -i.bak -E "s#rgy-v[0-9]+(\.[0-9]+){2,3}#$tag#g" "$file" || exit 1
    rm -f "$file.bak"
    if ! grep -q "$sha" "$file"; then
        echo "the pin in $file does not carry the digest of the release ($sha)" >&2
        exit 1
    fi
    if ! grep -q "expected" "$file"; then
        echo "the pin in $file lost its name: the rewrite ate more than the digest" >&2
        exit 1
    fi
    echo "pin updated: $file -> $tag $sha"
}

# Hash archive in .dist/, falling back to .dist/SHA256SUMS (stripping CR from Windows rows).
digest_of() {
    if [ -f ".dist/$1" ]; then
        rgy_sha256 ".dist/$1" | tr 'a-f' 'A-F'
        return 0
    fi
    [ -f .dist/SHA256SUMS ] || return 1
    awk -v n="$1" '{ sub(/\r$/, "", $2) } $2 == n { print toupper($1); exit }' .dist/SHA256SUMS
}

if [ "$dry_run" -eq 1 ]; then
    echo "[dry-run] installer pins -> version $tag"
else
    placeholder="0000000000000000000000000000000000000000000000000000000000000000"
    # Format: file|portable-asset|digest-replace-regex|line-match-regex
    pins=(
        "install.ps1|x86_64-windows.zip|^([[:space:]]*'x86_64-windows\.zip'[[:space:]]*=[[:space:]]*')[0-9A-Fa-f]{64}(')$|^[[:space:]]*'x86_64-windows\.zip'[[:space:]]*="
        "install.ps1|aarch64-windows.zip|^([[:space:]]*'aarch64-windows\.zip'[[:space:]]*=[[:space:]]*')[0-9A-Fa-f]{64}(')$|^[[:space:]]*'aarch64-windows\.zip'[[:space:]]*="
        "install.sh|x86_64-linux.tar.gz|^(expected_linux_x86_64=\")[0-9A-Fa-f]{64}(\")$|^expected_linux_x86_64="
        "install.sh|x86_64-linux-musl.tar.gz|^(expected_linux_x86_64_musl=\")[0-9A-Fa-f]{64}(\")$|^expected_linux_x86_64_musl="
        "install.sh|aarch64-linux.tar.gz|^(expected_linux_aarch64=\")[0-9A-Fa-f]{64}(\")$|^expected_linux_aarch64="
        "install.sh|x86_64-apple-darwin.tar.gz|^(expected_macos_x86_64=\")[0-9A-Fa-f]{64}(\")$|^expected_macos_x86_64="
        "install.sh|aarch64-apple-darwin.tar.gz|^(expected_macos_aarch64=\")[0-9A-Fa-f]{64}(\")$|^expected_macos_aarch64="
        "install.sh|x86_64-freebsd.tar.gz|^(expected_freebsd_x86_64=\")[0-9A-Fa-f]{64}(\")$|^expected_freebsd_x86_64="
    )
    pin_is_placeholder() {
        line=$(grep -E "$2" "$1" 2>/dev/null | head -n 1)
        case "$line" in
            *"$placeholder"*) return 0 ;;
            *) return 1 ;;
        esac
    }
    # Update each installer file atomically: skip if a non-placeholder pin is missing.
    for file in install.ps1 install.sh; do
        blocked=0
        for pin in "${pins[@]}"; do
            [ "${pin%%|*}" = "$file" ] || continue
            rest="${pin#*|}"
            asset="${rest%%|*}"
            rest="${rest#*|}"
            line_pattern="${rest#*|}"
            if [ -z "$(digest_of "rgy-v$version-$asset")" ] && ! pin_is_placeholder "$file" "$line_pattern"; then
                blocked=1
                break
            fi
        done
        if [ "$blocked" -eq 1 ]; then
            echo "installer pins: $file is left alone: it pins a release this run does not carry"
            continue
        fi
        for pin in "${pins[@]}"; do
            [ "${pin%%|*}" = "$file" ] || continue
            rest="${pin#*|}"
            asset="${rest%%|*}"
            rest="${rest#*|}"
            pattern="${rest%%|*}"
            digest=$(digest_of "rgy-v$version-$asset")
            if [ -z "$digest" ]; then
                echo "installer pin: rgy-v$version-$asset is not in this release; the pin stays a placeholder"
                digest="$placeholder"
            fi
            set_pin "$file" "$digest" "$pattern"
        done
    done
fi

# --- 8. winget -------------------------------------------------------------
echo "winget manifests: not touched (winget is a Windows package manager; scripts/publish-release.ps1 owns that step)"

# --- 9. the release data ----------------------------------------------------
# Commit and push updated release metadata only when --commit is passed.
if [ "$commit" -eq 1 ] && [ "$dry_run" -eq 0 ] && [ "$manifests_only" -eq 0 ]; then
    staged=""
    for p in .winget install.sh install.ps1 Formula; do
        [ -e "$p" ] && staged="$staged $p"
    done
    # shellcheck disable=SC2086
    git add $staged || { echo "the release data could not be staged" >&2; exit 1; }
    if git diff --cached --quiet; then
        echo "release data: nothing to commit"
    else
        git commit -m "release: $tag release data" || { echo "the release data could not be committed" >&2; exit 1; }
        echo "release data committed"
    fi
    branch=$(git rev-parse --abbrev-ref HEAD)
    git push forgejo "$branch" || { echo "the release data could not be pushed to the forgejo" >&2; exit 1; }
    echo "release data pushed to the forgejo"
fi

# --- 10. done ---------------------------------------------------------------
if [ "$manifests_only" -eq 1 ]; then
    echo ""
    echo "manifests rewritten; nothing was published"
    exit 0
fi

echo ""
if [ "$dry_run" -eq 1 ]; then
    echo "[dry-run] the release would be $tag :"
    echo "[dry-run]   $forgejo/releases/tag/$tag"
    if [ "$with_github" -eq 1 ]; then
        echo "[dry-run]   $gh/releases/tag/$tag"
    else
        echo "[dry-run] the GitHub mirror would be left alone: the flat commit is made by --with-github and not before"
    fi
    exit 0
fi
echo "published $tag : $forgejo/releases/tag/$tag"
if [ "$with_github" -eq 1 ]; then
    echo "published $tag : $gh/releases/tag/$tag"
else
    echo "the GitHub mirror was left alone: the flat commit is made by --with-github and not before"
fi
