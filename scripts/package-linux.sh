#!/usr/bin/env bash
# package-linux.sh -- turn already-built Linux rgy directories into distro
# packages (.deb, .rpm, .apk, .pkg.tar.zst, .xbps, .AppImage) and verify them
# inside clean containers for each distribution family. Requires docker.
#
#   ./scripts/package-linux.sh <repo-dir> <gnu-dir> <musl-dir> <version> <out-dir>
#
# Optional env vars:
#   RGY_ARM64_GNU_DIR=<dir>    arm64 glibc directory for .deb/.rpm/.pkg.tar.zst/.xbps
#   RGY_ARM64_MUSL_DIR=<dir>   arm64 musl directory for .apk/.AppImage
#   RGY_DOCKER_NET=host        use host networking (for hosts without veth)
#   RGY_SKIP_VERIFY=1          skip container install smoke tests
set -euo pipefail

REPO_DIR="$(cd "${1:?usage: package-linux.sh <repo-dir> <gnu-dir> <musl-dir> <version> <out-dir>}" && pwd)"
GNU_DIR="$(cd "${2:?missing gnu binaries dir}" && pwd)"
MUSL_DIR="$(cd "${3:?missing musl binaries dir}" && pwd)"
VERSION="${4:?missing version}"
OUT_DIR="${5:?missing out-dir}"
ARM64_GNU_DIR="${RGY_ARM64_GNU_DIR:-}"
ARM64_MUSL_DIR="${RGY_ARM64_MUSL_DIR:-}"
SKIP_VERIFY="${RGY_SKIP_VERIFY:-0}"
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

GEM_IMG="ruby:3.3-slim"
VOID_IMG="ghcr.io/void-linux/void-glibc-full:latest"
RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-x86_64"
RUNTIME_ARM64_URL="https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-aarch64"
WORK="$(mktemp -d /tmp/rgy-pkg.XXXXXX)"
trap 'rm -rf "$WORK"' EXIT
PKG="$WORK/pkgs"
mkdir -p "$PKG"

DOCKER_NET_ARGS=(--dns 8.8.8.8)
if [ -n "${RGY_DOCKER_NET:-}" ]; then
  DOCKER_NET_ARGS=(--network "$RGY_DOCKER_NET")
fi

for d in "$GNU_DIR" "$MUSL_DIR"; do
  for exe in searchctl searchd rgy-autostart rgxy; do
    [ -x "$d/$exe" ] || { echo "missing or not executable: $d/$exe" >&2; exit 1; }
  done
done
for d in "$ARM64_GNU_DIR" "$ARM64_MUSL_DIR"; do
  if [ -n "$d" ]; then
    for exe in searchctl searchd rgy-autostart rgxy; do
      [ -x "$d/$exe" ] || { echo "missing or not executable: $d/$exe" >&2; exit 1; }
    done
  fi
done

DESC="Whole-filesystem name search and content search in one stack (searchctl/rgy, searchd, rgxy, rgy-autostart)"
URL="https://github.com/danalec/rgy"

POST_INSTALL="$WORK/post-install.sh"
cat >"$POST_INSTALL" <<'EOF'
cat <<'MSG'
rgy installed! Works right away with NO daemon, NO systemd, and NO root:
  rgy --root ~ "invoice"                              # CLI search (zero background process)
  rgxy                                                # graphical launcher & offline CAS

Optional user-only offline cache (`searchd` — NOT systemd, no network, ~20-30 MB):
  systemctl --user enable --now rgy-searchd.socket    # on-demand (0 MB RAM at boot)
  systemctl --user enable --now rgy-searchd.service   # always-warm (< 2 ms)
  rgy-autostart install --on-demand                   # or any init: dinit/OpenRC/runit/XDG

Global shortcut & health check (28 DEs/WMs):
  rgxy --register-shortcut alt+space                  # native shortcut setup on KDE Plasma & COSMIC
  rgxy --doctor                                       # prints DE/WM shortcut snippet & Wayland/inotify status
  man searchd                                         # explains the optional cache & sandbox
MSG
EOF
chmod 0755 "$POST_INSTALL"

make_stage() {
  local src="$1" dst="$2"
  mkdir -p "$dst/usr/bin" \
           "$dst/usr/share/doc/rgy-search" \
           "$dst/usr/share/licenses/rgy-search" \
           "$dst/usr/share/applications" \
           "$dst/usr/share/icons/hicolor/256x256/apps" \
           "$dst/usr/share/icons/hicolor/scalable/mimetypes" \
           "$dst/usr/share/mime/packages" \
           "$dst/usr/share/man/man1" \
           "$dst/usr/share/bash-completion/completions" \
           "$dst/usr/share/zsh/site-functions" \
           "$dst/usr/share/fish/vendor_completions.d" \
           "$dst/usr/lib/systemd/user"
  for exe in searchctl searchd rgy-autostart rgxy; do
    install -m 0755 "$src/$exe" "$dst/usr/bin/$exe"
  done
  ln -sf searchctl "$dst/usr/bin/rgy"
  for doc in README.md MANUAL.md FORMATS.md PRIVACY.md; do
    [ -f "$REPO_DIR/$doc" ] && install -m 0644 "$REPO_DIR/$doc" "$dst/usr/share/doc/rgy-search/$doc"
  done
  for lic in LICENSE LICENSE-COMMERCIAL COPYING NOTICE; do
    [ -f "$REPO_DIR/$lic" ] && install -m 0644 "$REPO_DIR/$lic" "$dst/usr/share/licenses/rgy-search/$lic"
  done
  install -m 0644 "$REPO_DIR/packaging/linux/rgxy.desktop" "$dst/usr/share/applications/rgxy.desktop"
  install -m 0644 "$REPO_DIR/packaging/linux/rgxy.png" "$dst/usr/share/icons/hicolor/256x256/apps/rgxy.png"
  install -m 0644 "$REPO_DIR/packaging/linux/rgy-tabfilter.xml" "$dst/usr/share/mime/packages/rgy-tabfilter.xml"
  install -m 0644 "$REPO_DIR/packaging/linux/rgy-tabfilter.svg" "$dst/usr/share/icons/hicolor/scalable/mimetypes/application-x-rgy-tabfilter.svg"
  install -m 0644 "$REPO_DIR/packaging/linux/rgy-searchd.service" "$dst/usr/lib/systemd/user/rgy-searchd.service"
  install -m 0644 "$REPO_DIR/packaging/linux/rgy-searchd.socket" "$dst/usr/lib/systemd/user/rgy-searchd.socket"
  install -m 0644 "$REPO_DIR/packaging/linux/man/rgy.1" "$dst/usr/share/man/man1/rgy.1"
  install -m 0644 "$REPO_DIR/packaging/linux/man/searchd.1" "$dst/usr/share/man/man1/searchd.1"
  install -m 0644 "$REPO_DIR/packaging/linux/man/rgxy.1" "$dst/usr/share/man/man1/rgxy.1"
  install -m 0644 "$REPO_DIR/packaging/linux/man/rgy-autostart.1" "$dst/usr/share/man/man1/rgy-autostart.1"
  install -m 0644 "$REPO_DIR/packaging/linux/completions/rgy.bash" "$dst/usr/share/bash-completion/completions/rgy"
  install -m 0644 "$REPO_DIR/packaging/linux/completions/_rgy" "$dst/usr/share/zsh/site-functions/_rgy"
  install -m 0644 "$REPO_DIR/packaging/linux/completions/rgy.fish" "$dst/usr/share/fish/vendor_completions.d/rgy.fish"
}

S_GNU="$WORK/stage-gnu"; make_stage "$GNU_DIR" "$S_GNU"
S_MUSL="$WORK/stage-musl"; make_stage "$MUSL_DIR" "$S_MUSL"
FPM_MOUNTS=(-v "$S_GNU":/stage-gnu:ro -v "$S_MUSL":/stage-musl:ro -v "$POST_INSTALL":/post-install.sh:ro -v "$PKG":/out)

if [ -n "$ARM64_GNU_DIR" ]; then
  S_ARM64="$WORK/stage-arm64"; make_stage "$ARM64_GNU_DIR" "$S_ARM64"
  FPM_MOUNTS+=(-v "$S_ARM64":/stage-arm64:ro)
fi
if [ -n "$ARM64_MUSL_DIR" ]; then
  S_ARM64_MUSL="$WORK/stage-arm64-musl"; make_stage "$ARM64_MUSL_DIR" "$S_ARM64_MUSL"
  FPM_MOUNTS+=(-v "$S_ARM64_MUSL":/stage-arm64-musl:ro)
fi

echo ">> fpm deb/rpm/pacman/apk + AppImage"
docker pull "$GEM_IMG" >/dev/null 2>&1 || true
docker run --rm "${DOCKER_NET_ARGS[@]}" "${FPM_MOUNTS[@]}" "$GEM_IMG" bash -c "
  set -euo pipefail
  export DEBIAN_FRONTEND=noninteractive
  if ! command -v fpm >/dev/null || ! command -v mksquashfs >/dev/null; then
    apt-get update -qq >/dev/null
    apt-get install -y -qq rpm zstd binutils libarchive-tools squashfs-tools curl ca-certificates >/dev/null 2>&1
    if ! command -v fpm >/dev/null; then
      for i in 1 2 3 4 5; do
        gem install fpm --no-document >/dev/null 2>&1 && break
        sleep 5
        [ \$i = 5 ] && { echo 'gem install fpm failed'; exit 1; }
      done
    fi
  fi
  cd /out

  fpm -t deb -s dir -n rgy-search -v '$VERSION' \
      --license 'AGPL-3.0-only' --vendor danalec --maintainer danalec \
      --architecture x86_64 --description \"$DESC\" --url '$URL' \
      --deb-recommends libfreetype6 --deb-recommends libxkbcommon0 --deb-recommends xdg-utils \
      --deb-suggests wl-clipboard --deb-suggests zenity --deb-suggests xdg-desktop-portal \
      --after-install /post-install.sh \
      -C /stage-gnu usr 2>&1 | tail -1
  for fmt in rpm pacman; do
    fpm -t \"\$fmt\" -s dir -n rgy-search -v '$VERSION' \
        --license 'AGPL-3.0-only' --vendor danalec --maintainer danalec \
        --architecture x86_64 --description \"$DESC\" --url '$URL' \
        --after-install /post-install.sh \
        -C /stage-gnu usr 2>&1 | tail -1
  done
  fpm -t apk -s dir -n rgy-search -v '$VERSION' \
      --license 'AGPL-3.0-only' --vendor danalec --maintainer danalec \
      --architecture x86_64 --description \"$DESC\" --url '$URL' \
      -C /stage-musl usr 2>&1 | tail -1

  if [ -d /stage-arm64 ]; then
    fpm -t deb -s dir -n rgy-search -v '$VERSION' \
        --license 'AGPL-3.0-only' --vendor danalec --maintainer danalec \
        --architecture arm64 --description \"$DESC\" --url '$URL' \
        --deb-recommends libfreetype6 --deb-recommends libxkbcommon0 --deb-recommends xdg-utils \
        --deb-suggests wl-clipboard --deb-suggests zenity --deb-suggests libglib2.0-bin --deb-suggests xdg-desktop-portal \
        --after-install /post-install.sh \
        -C /stage-arm64 usr 2>&1 | tail -1
    fpm -t rpm -s dir -n rgy-search -v '$VERSION' \
        --license 'AGPL-3.0-only' --vendor danalec --maintainer danalec \
        --architecture aarch64 --description \"$DESC\" --url '$URL' \
        --after-install /post-install.sh \
        -C /stage-arm64 usr 2>&1 | tail -1
    fpm -t pacman -s dir -n rgy-search -v '$VERSION' \
        --license 'AGPL-3.0-only' --vendor danalec --maintainer danalec \
        --architecture aarch64 --description \"$DESC\" --url '$URL' \
        --after-install /post-install.sh \
        -C /stage-arm64 usr 2>&1 | tail -1
  fi

  build_appimage() {
    local arch=\"\$1\" stage=\"\$2\" url=\"\$3\" out=\"\$4\"
    local appdir=\"/tmp/AppDir-\$arch\" sqfs=\"/tmp/rgy-\$arch.squashfs\" rt=\"/tmp/runtime-\$arch\"
    rm -rf \"\$appdir\" \"\$sqfs\" \"\$rt\"
    mkdir -p \"\$appdir/usr/bin\" \"\$appdir/usr/share/doc/rgy-search\" \"\$appdir/usr/share/icons/hicolor/256x256/apps\"
    cp -a \"\$stage/usr/bin/\"* \"\$appdir/usr/bin/\"
    cp -a \"\$stage/usr/share/doc/rgy-search/\"* \"\$appdir/usr/share/doc/rgy-search/\"
    cp \"\$stage/usr/share/applications/rgxy.desktop\" \"\$appdir/rgxy.desktop\"
    cp \"\$stage/usr/share/icons/hicolor/256x256/apps/rgxy.png\" \"\$appdir/rgxy.png\"
    cp \"\$stage/usr/share/icons/hicolor/256x256/apps/rgxy.png\" \"\$appdir/usr/share/icons/hicolor/256x256/apps/rgxy.png\"
    ln -sf usr/bin/rgxy \"\$appdir/AppRun\"
    mksquashfs \"\$appdir\" \"\$sqfs\" -root-owned -noappend -comp gzip >/dev/null
    curl -fsSL --retry 5 --retry-delay 2 \"\$url\" -o \"\$rt\"
    local magic
    magic=\$(head -c 4 \"\$rt\" | od -An -tx1 | tr -d ' \n')
    [ \"\$magic\" = '7f454c46' ] || { echo \"invalid AppImage runtime header: \$magic\"; exit 1; }
    cat \"\$rt\" \"\$sqfs\" > \"\$out\"
    chmod 0755 \"\$out\"
  }

  build_appimage x86_64 /stage-musl '$RUNTIME_URL' \"/out/rgy-search-${VERSION}-x86_64.AppImage\"
  if [ -d /stage-arm64-musl ]; then
    fpm -t apk -s dir -n rgy-search -v '$VERSION' \
        --license 'AGPL-3.0-only' --vendor danalec --maintainer danalec \
        --architecture aarch64 --description \"$DESC\" --url '$URL' \
        -C /stage-arm64-musl usr 2>&1 | tail -1
    build_appimage aarch64 /stage-arm64-musl '$RUNTIME_ARM64_URL' \"/out/rgy-search-${VERSION}-aarch64.AppImage\"
  fi
"

echo ">> xbps (Void Linux)"
docker pull "$VOID_IMG" >/dev/null 2>&1 || true
VOID_MOUNTS=(-v "$S_GNU":/stage-gnu:ro -v "$PKG":/out)
[ -n "$ARM64_GNU_DIR" ] && VOID_MOUNTS+=(-v "$S_ARM64":/stage-arm64:ro)
docker run --rm "${DOCKER_NET_ARGS[@]}" "${VOID_MOUNTS[@]}" "$VOID_IMG" sh -c "
  set -eu
  cd /out
  xbps-create -A x86_64 -n 'rgy-search-${VERSION}_1' \
    -s \"$DESC\" -l 'AGPL-3.0-only' -H '$URL' -m 'danalec' /stage-gnu
  [ -f '/out/rgy-search-${VERSION}_1.x86_64.xbps' ]
  if [ -d /stage-arm64 ]; then
    xbps-create -A aarch64 -n 'rgy-search-${VERSION}_1' \
      -s \"$DESC\" -l 'AGPL-3.0-only' -H '$URL' -m 'danalec' /stage-arm64
    [ -f '/out/rgy-search-${VERSION}_1.aarch64.xbps' ]
  fi
"

if [ "$SKIP_VERIFY" -eq 0 ]; then
  verify() {
    local img="$1" cmd="$2"
    echo ">> verify $img"
    docker pull "$img" >/dev/null 2>&1 || true
    docker run --rm "${DOCKER_NET_ARGS[@]}" -v "$PKG":/p "$img" sh -c "
      set -e
      $cmd >/dev/null 2>&1
      searchctl --version
      rgy --version
      test -f /usr/share/applications/rgxy.desktop
      test -f /usr/share/icons/hicolor/256x256/apps/rgxy.png
      test -f /usr/share/mime/packages/rgy-tabfilter.xml
      test -f /usr/lib/systemd/user/rgy-searchd.service" \
      || { echo "VERIFY FAILED: $img" >&2; exit 1; }
  }
  verify debian:bookworm-slim "dpkg -i /p/rgy-search_${VERSION}_amd64.deb"
  verify ubuntu:24.04 "dpkg -i /p/rgy-search_${VERSION}_amd64.deb"
  verify fedora:41 "rpm -i /p/rgy-search-${VERSION}-1.x86_64.rpm"
  verify rockylinux:9 "rpm -i /p/rgy-search-${VERSION}-1.x86_64.rpm"
  verify opensuse/leap:15.6 "rpm -i /p/rgy-search-${VERSION}-1.x86_64.rpm"
  verify archlinux:base "pacman -U --noconfirm /p/rgy-search-${VERSION}-1-x86_64.pkg.tar.zst"
  verify alpine:3.20 "apk add --allow-untrusted --no-network /p/rgy-search_${VERSION}_x86_64.apk"
  echo ">> verify $VOID_IMG"
  docker run --rm "${DOCKER_NET_ARGS[@]}" -v "$PKG":/p "$VOID_IMG" sh -c "
    set -eu
    mkdir -p /tmp/repo
    cp /p/rgy-search-${VERSION}_1.x86_64.xbps /tmp/repo/
    xbps-rindex -a /tmp/repo/rgy-search-${VERSION}_1.x86_64.xbps >/dev/null
    xbps-install -y -i -R /tmp/repo rgy-search >/dev/null
    searchctl --version && rgy --version
    test -f /usr/share/applications/rgxy.desktop
    test -f /usr/lib/systemd/user/rgy-searchd.service" \
    || { echo "VERIFY FAILED: void" >&2; exit 1; }
  echo ">> verify AppImage"
  docker run --rm "${DOCKER_NET_ARGS[@]}" -v "$PKG":/p debian:bookworm-slim bash -c "
    set -e
    APPIMAGE_EXTRACT_AND_RUN=1 /p/rgy-search-${VERSION}-x86_64.AppImage --version" \
    || { echo "VERIFY FAILED: AppImage" >&2; exit 1; }
fi

cp "$PKG"/*.deb "$PKG"/*.rpm "$PKG"/*.apk "$PKG"/*.pkg.tar.zst "$PKG"/*.xbps "$PKG"/*.AppImage "$OUT_DIR/"
ls -lh "$OUT_DIR"
