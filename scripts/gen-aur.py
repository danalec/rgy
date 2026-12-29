#!/usr/bin/env python3
"""Generate AUR packaging files (PKGBUILD, .SRCINFO, .install) for all rgy-search-* packages.

Usage:
    python3 scripts/gen-aur.py --version 0.6.0 --sums SHA256SUMS --out-dir packaging/aur
    python3 scripts/gen-aur.py --self-test

Packages generated:
    rgy-search-bin        Portable prebuilt binary (x86_64 + aarch64; never picks host SIMD in package())
    rgy-search-avx2-bin   AVX2 (x86-64-v3) prebuilt binary (x86_64)
    rgy-search-znver4-bin AMD Zen 4/5 prebuilt binary (x86_64)
    rgy-search-git        Source build from GitHub mirror with local CPU SIMD detection
"""

from __future__ import annotations

import argparse
import re
import sys
import tempfile
from pathlib import Path

REPO_URL = "https://github.com/danalec/rgy"
MAINTAINER = "danalec"
HEX64 = re.compile(r"^[0-9a-fA-F]{64}$")

OPTDEPENDS = [
    "freetype2: crisp FreeType font rendering in rgxy (otherwise 8x8 bitmap fallback)",
    "libxkbcommon: native Wayland keyboard layout and modifier support in rgxy",
    "wl-clipboard: clipboard copy/paste support in rgxy on Wayland",
    "libx11: X11 / XWayland fallback backend for rgxy",
    "zenity: native Save/Open file dialogs in the CAS pane",
    "kdialog: alternative Save/Open file dialogs on KDE",
    "xdg-utils: open and reveal files with xdg-open",
    "fontconfig: system font discovery for the CAS font picker",
    "libglvnd: optional hardware-accelerated 2D/3D plots (calc.plot_gpu = true)",
    "mesa: OpenGL/EGL drivers for optional GPU plots (calc.plot_gpu = true)",
    "xdg-desktop-portal: Wayland GlobalShortcuts portal backend (KDE, GNOME, Hyprland)",
]

INSTALL_SCRIPT = r"""post_install() {
    cat <<'EOF'
rgy is ready to use immediately — NO daemon, NO systemd, and NO root required:
  rgy --root ~ "invoice ext:pdf"          # instant CLI search (builds/reuses local snapshot)
  rgxy                                    # graphical launcher & offline CAS

What is `searchd`? (100% OPTIONAL)
  `searchd` is NOT part of systemd. It is an optional, offline, user-only
  filename cache (~20-30 MB RAM, no root, RestrictAddressFamilies=AF_UNIX,
  Nice=15, IO idle, pruned inotify capped at 25%) that makes `rgxy` answer
  in < 2 ms with live updates instead of re-walking disk.

Optional user-session setup (run as your regular user, NOT root):

  1. Choose your cache mode (or skip for zero background processes):
       # On-demand (0 MB RAM at boot; wakes on first query, hibernates after 15m):
       systemctl --user enable --now rgy-searchd.socket
       # OR always-warm at login (< 2 ms immediately):
       systemctl --user enable --now rgy-searchd.service
       # OR any init system (dinit, OpenRC, runit, SysV, XDG):
       rgy-autostart install --on-demand   # (or: rgy-autostart install)

  2. Global shortcut (toggle rgxy from anywhere):
       Run `rgxy --doctor` to see the exact snippet for your detected DE/WM
       (28 DEs/WMs: COSMIC, Hyprland, Sway, Niri, River, Labwc, Wayfire, dwl,
        MangoWC, gamescope, KDE, GNOME, XFCE, Cinnamon, MATE, LXQt, Budgie,
        Pantheon, Deepin, Enlightenment, i3, bspwm/sxhkd, Awesome, Openbox,
        Qtile, Fluxbox, XMonad, dwm).
       - COSMIC / KDE Plasma:     rgxy --register-shortcut alt+space
       - KDE / GNOME / Hyprland:  xdg-desktop-portal (+ DE backend) for native D-Bus GlobalShortcuts
       - Sway / Niri / Labwc / gamescope: bind `rgxy --toggle` in your compositor config

  3. Inspect stores, shortcut, Wayland, and inotify limits anytime:
       rgxy --doctor   |   man searchd

Manual snapshot without any daemon:
  rgy --root ~ --reindex --count '*'
EOF
}

post_upgrade() {
    cat <<'EOF'
rgy upgraded. Reload running background processes to pick up the new binaries:
  systemctl --user try-restart rgy-searchd.service 2>/dev/null || true
  pkill -x rgxy 2>/dev/null || true
Run `rgxy --doctor` to verify stores, shortcut, and Wayland/clipboard status.
EOF
}
"""

COMMON_ASSETS_INSTALL = """    install -Dm644 README.md "${pkgdir}/usr/share/doc/${pkgname}/README.md"
    install -Dm644 MANUAL.md "${pkgdir}/usr/share/doc/${pkgname}/MANUAL.md"
    install -Dm644 FORMATS.md "${pkgdir}/usr/share/doc/${pkgname}/FORMATS.md"
    if [[ -f PRIVACY.md ]]; then
        install -Dm644 PRIVACY.md "${pkgdir}/usr/share/doc/${pkgname}/PRIVACY.md"
    fi
    if [[ -d docs ]]; then
        install -d "${pkgdir}/usr/share/doc/${pkgname}/docs"
        cp -a docs/. "${pkgdir}/usr/share/doc/${pkgname}/docs/"
    fi
    install -Dm644 LICENSE "${pkgdir}/usr/share/licenses/${pkgname}/LICENSE"
    install -Dm644 LICENSE-COMMERCIAL "${pkgdir}/usr/share/licenses/${pkgname}/LICENSE-COMMERCIAL"
    install -Dm644 COPYING "${pkgdir}/usr/share/licenses/${pkgname}/COPYING"
    install -Dm644 NOTICE "${pkgdir}/usr/share/licenses/${pkgname}/NOTICE"
    install -Dm644 packaging/linux/rgxy.desktop "${pkgdir}/usr/share/applications/rgxy.desktop"
    install -Dm644 packaging/linux/rgxy.png "${pkgdir}/usr/share/icons/hicolor/256x256/apps/rgxy.png"
    install -Dm644 packaging/linux/rgy-tabfilter.xml "${pkgdir}/usr/share/mime/packages/rgy-tabfilter.xml"
    install -Dm644 packaging/linux/rgy-tabfilter.svg "${pkgdir}/usr/share/icons/hicolor/scalable/mimetypes/application-x-rgy-tabfilter.svg"
    install -Dm644 packaging/linux/rgy-searchd.service "${pkgdir}/usr/lib/systemd/user/rgy-searchd.service"
    install -Dm644 packaging/linux/rgy-searchd.socket "${pkgdir}/usr/lib/systemd/user/rgy-searchd.socket"
    install -Dm644 packaging/linux/man/rgy.1 "${pkgdir}/usr/share/man/man1/rgy.1"
    install -Dm644 packaging/linux/man/searchd.1 "${pkgdir}/usr/share/man/man1/searchd.1"
    install -Dm644 packaging/linux/man/rgxy.1 "${pkgdir}/usr/share/man/man1/rgxy.1"
    install -Dm644 packaging/linux/man/rgy-autostart.1 "${pkgdir}/usr/share/man/man1/rgy-autostart.1"
    install -Dm644 packaging/linux/completions/rgy.bash "${pkgdir}/usr/share/bash-completion/completions/rgy"
    install -Dm644 packaging/linux/completions/_rgy "${pkgdir}/usr/share/zsh/site-functions/_rgy"
    install -Dm644 packaging/linux/completions/rgy.fish "${pkgdir}/usr/share/fish/vendor_completions.d/rgy.fish\""""

FALLBACK_ASSETS_INSTALL = """    if [[ -f packaging/linux/rgxy.desktop ]]; then
        install -Dm644 packaging/linux/rgxy.desktop "${pkgdir}/usr/share/applications/rgxy.desktop"
        install -Dm644 packaging/linux/rgxy.png "${pkgdir}/usr/share/icons/hicolor/256x256/apps/rgxy.png"
        install -Dm644 packaging/linux/rgy-tabfilter.xml "${pkgdir}/usr/share/mime/packages/rgy-tabfilter.xml"
        install -Dm644 packaging/linux/rgy-tabfilter.svg "${pkgdir}/usr/share/icons/hicolor/scalable/mimetypes/application-x-rgy-tabfilter.svg"
        install -Dm644 packaging/linux/rgy-searchd.service "${pkgdir}/usr/lib/systemd/user/rgy-searchd.service"
    fi
    if [[ -f packaging/linux/rgy-searchd.socket ]]; then
        install -Dm644 packaging/linux/rgy-searchd.socket "${pkgdir}/usr/lib/systemd/user/rgy-searchd.socket"
    fi
    if [[ -d packaging/linux/man ]]; then
        install -Dm644 packaging/linux/man/rgy.1 "${pkgdir}/usr/share/man/man1/rgy.1"
        install -Dm644 packaging/linux/man/searchd.1 "${pkgdir}/usr/share/man/man1/searchd.1"
        install -Dm644 packaging/linux/man/rgxy.1 "${pkgdir}/usr/share/man/man1/rgxy.1"
        install -Dm644 packaging/linux/man/rgy-autostart.1 "${pkgdir}/usr/share/man/man1/rgy-autostart.1"
    fi
    if [[ -d packaging/linux/completions ]]; then
        install -Dm644 packaging/linux/completions/rgy.bash "${pkgdir}/usr/share/bash-completion/completions/rgy"
        install -Dm644 packaging/linux/completions/_rgy "${pkgdir}/usr/share/zsh/site-functions/_rgy"
        install -Dm644 packaging/linux/completions/rgy.fish "${pkgdir}/usr/share/fish/vendor_completions.d/rgy.fish"
    fi"""


def parse_sums(text: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            continue
        parts = line.split()
        if len(parts) < 2:
            continue
        digest, name = parts[0].lower(), parts[-1].lstrip("*")
        if not HEX64.match(digest):
            raise ValueError(f"invalid sha256 digest in sums: {raw}")
        out[name] = digest
    return out


def format_bash_array(items: list[str]) -> str:
    return "\n".join(f"    '{item}'" for item in items)


def format_srcinfo_lines(key: str, items: list[str]) -> str:
    return "\n".join(f"\t{key} = {item}" for item in items)


def render_bin_pkg(
    pkgname: str,
    pkgver: str,
    pkgrel: int,
    pkgdesc: str,
    arches: list[str],
    provides: list[str],
    conflicts: list[str],
    sources_by_arch: dict[str, tuple[str, str]],
    use_fallback_assets: bool,
) -> tuple[str, str]:
    arch_bash = " ".join(f"'{a}'" for a in arches)
    prov_bash = " ".join(f"'{p}'" for p in provides)
    conf_bash = " ".join(f"'{c}'" for c in conflicts)
    opt_bash = format_bash_array(OPTDEPENDS)

    source_blocks = []
    srcinfo_source_blocks = []
    for arch in arches:
        url, sha = sources_by_arch[arch]
        asset = url.rsplit("/", 1)[-1]
        if len(arches) == 1:
            source_blocks.append(f"source=('{asset}::{url}')\nsha256sums=('{sha}')")
            srcinfo_source_blocks.append(f"\tsource = {asset}::{url}\n\tsha256sums = {sha}")
        else:
            source_blocks.append(
                f"source_{arch}=('{asset}::{url}')\nsha256sums_{arch}=('{sha}')"
            )
            srcinfo_source_blocks.append(
                f"\tsource_{arch} = {asset}::{url}\n\tsha256sums_{arch} = {sha}"
            )

    assets_block = FALLBACK_ASSETS_INSTALL if use_fallback_assets else COMMON_ASSETS_INSTALL

    pkgbuild = f"""# Maintainer: {MAINTAINER}
# Portable builds only in rgy-search-bin; never detect builder CPU in package().
pkgname={pkgname}
install='{pkgname}.install'
pkgver={pkgver}
pkgrel={pkgrel}
pkgdesc="{pkgdesc}"
arch=({arch_bash})
url="{REPO_URL}"
license=('AGPL-3.0-only')
depends=('glibc' 'gcc-libs')
optdepends=(
{opt_bash}
)
provides=({prov_bash})
conflicts=({conf_bash})
options=('!strip' '!debug')
{chr(10).join(source_blocks)}

package() {{
    cd "${{srcdir}}"
    install -Dm755 searchctl "${{pkgdir}}/usr/bin/searchctl"
    install -Dm755 searchd "${{pkgdir}}/usr/bin/searchd"
    install -Dm755 rgy-autostart "${{pkgdir}}/usr/bin/rgy-autostart"
    install -Dm755 rgxy "${{pkgdir}}/usr/bin/rgxy"
    ln -s searchctl "${{pkgdir}}/usr/bin/rgy"
    install -Dm644 README.md "${{pkgdir}}/usr/share/doc/${{pkgname}}/README.md"
    install -Dm644 MANUAL.md "${{pkgdir}}/usr/share/doc/${{pkgname}}/MANUAL.md"
    install -Dm644 FORMATS.md "${{pkgdir}}/usr/share/doc/${{pkgname}}/FORMATS.md"
    if [[ -f PRIVACY.md ]]; then
        install -Dm644 PRIVACY.md "${{pkgdir}}/usr/share/doc/${{pkgname}}/PRIVACY.md"
    fi
    if [[ -d docs ]]; then
        install -d "${{pkgdir}}/usr/share/doc/${{pkgname}}/docs"
        cp -a docs/. "${{pkgdir}}/usr/share/doc/${{pkgname}}/docs/"
    fi
    install -Dm644 LICENSE "${{pkgdir}}/usr/share/licenses/${{pkgname}}/LICENSE"
    install -Dm644 LICENSE-COMMERCIAL "${{pkgdir}}/usr/share/licenses/${{pkgname}}/LICENSE-COMMERCIAL"
    install -Dm644 COPYING "${{pkgdir}}/usr/share/licenses/${{pkgname}}/COPYING"
    install -Dm644 NOTICE "${{pkgdir}}/usr/share/licenses/${{pkgname}}/NOTICE"
{assets_block if use_fallback_assets else chr(10).join(COMMON_ASSETS_INSTALL.splitlines()[-13:])}
}}
"""

    srcinfo = "\n".join(
        [
            f"pkgbase = {pkgname}",
            f"\tpkgdesc = {pkgdesc}",
            f"\tpkgver = {pkgver}",
            f"\tpkgrel = {pkgrel}",
            f"\turl = {REPO_URL}",
            f"\tinstall = {pkgname}.install",
            format_srcinfo_lines("arch", arches),
            "\tlicense = AGPL-3.0-only",
            "\tdepends = glibc",
            "\tdepends = gcc-libs",
            format_srcinfo_lines("optdepends", OPTDEPENDS),
            format_srcinfo_lines("provides", provides),
            format_srcinfo_lines("conflicts", conflicts),
            "\toptions = !strip",
            "\toptions = !debug",
            "\n".join(srcinfo_source_blocks),
            "",
            f"pkgname = {pkgname}",
            "",
        ]
    )
    return pkgbuild, srcinfo


def render_git_pkg(pkgver: str, pkgrel: int) -> tuple[str, str]:
    pkgname = "rgy-search-git"
    pkgdesc = "Whole-filesystem name search and content search in one stack (built from source, local SIMD)"
    provides = ["rgy-search", "rgy-search-bin"]
    conflicts = ["rgy-search", "rgy-search-bin", "rgy-search-avx2-bin", "rgy-search-znver4-bin"]
    opt_bash = format_bash_array(OPTDEPENDS)

    pkgbuild = f"""# Maintainer: {MAINTAINER}
pkgname={pkgname}
install='{pkgname}.install'
pkgver={pkgver}
pkgrel={pkgrel}
pkgdesc="{pkgdesc}"
arch=('x86_64' 'aarch64')
url="{REPO_URL}"
license=('AGPL-3.0-only')
depends=('glibc' 'gcc-libs')
makedepends=('cargo' 'rust' 'git')
optdepends=(
{opt_bash}
)
provides=('rgy-search' 'rgy-search-bin')
conflicts=('rgy-search' 'rgy-search-bin' 'rgy-search-avx2-bin' 'rgy-search-znver4-bin')
source=('rgy::git+{REPO_URL}.git')
sha256sums=('SKIP')
options=('!strip' '!debug')

pkgver() {{
    cd "${{srcdir}}/rgy"
    printf '%s.r%s\\n' \\
        "$(git log -1 --format=%cd --date=format:%Y%m%d)" \\
        "$(git rev-parse --short HEAD)"
}}

_rgy_target_cpu() {{
    local vendor flags
    vendor=$(grep -m1 '^vendor_id' /proc/cpuinfo 2>/dev/null | cut -d: -f2 | tr -d '[:space:]' || true)
    flags=$(grep -m1 '^flags' /proc/cpuinfo 2>/dev/null || true)
    if [[ "$CARCH" == "aarch64" ]]; then
        echo native
    elif [[ "$vendor" == "AuthenticAMD" ]] && grep -qw avx512f <<<"$flags"; then
        echo znver4
    elif grep -qw avx2 <<<"$flags"; then
        echo x86-64-v3
    else
        echo x86-64
    fi
}}

build() {{
    cd "${{srcdir}}/rgy"
    local target triple rustflags_var
    target=$(_rgy_target_cpu)
    triple="${{CARCH}}-unknown-linux-gnu"
    rustflags_var="CARGO_TARGET_${{triple^^}}_RUSTFLAGS"
    rustflags_var="${{rustflags_var//-/_}}"
    # Replace Arch's -flto=auto so mimalloc's C objects link cleanly under rust-lld.
    env "${{rustflags_var}}=-C target-cpu=${{target}}" \\
        CARGO_BUILD_JOBS="$(nproc)" \\
        MAKEFLAGS="" \\
        CFLAGS="-O3 -march=${{target}} -pipe -fno-plt" \\
        CXXFLAGS="-O3 -march=${{target}} -pipe -fno-plt" \\
        cargo build --release --locked --workspace --target "${{triple}}"
}}

package() {{
    cd "${{srcdir}}/rgy"
    local out="target/${{CARCH}}-unknown-linux-gnu/release"
    install -Dm755 "${{out}}/searchctl" "${{pkgdir}}/usr/bin/searchctl"
    install -Dm755 "${{out}}/searchd" "${{pkgdir}}/usr/bin/searchd"
    install -Dm755 "${{out}}/rgy-autostart" "${{pkgdir}}/usr/bin/rgy-autostart"
    install -Dm755 "${{out}}/rgxy" "${{pkgdir}}/usr/bin/rgxy"
    ln -s searchctl "${{pkgdir}}/usr/bin/rgy"
{COMMON_ASSETS_INSTALL}
}}
"""

    srcinfo = "\n".join(
        [
            f"pkgbase = {pkgname}",
            f"\tpkgdesc = {pkgdesc}",
            f"\tpkgver = {pkgver}",
            f"\tpkgrel = {pkgrel}",
            f"\turl = {REPO_URL}",
            f"\tinstall = {pkgname}.install",
            "\tarch = x86_64",
            "\tarch = aarch64",
            "\tlicense = AGPL-3.0-only",
            "\tmakedepends = cargo",
            "\tmakedepends = rust",
            "\tmakedepends = git",
            "\tdepends = glibc",
            "\tdepends = gcc-libs",
            format_srcinfo_lines("optdepends", OPTDEPENDS),
            format_srcinfo_lines("provides", provides),
            format_srcinfo_lines("conflicts", conflicts),
            "\toptions = !strip",
            "\toptions = !debug",
            f"\tsource = rgy::git+{REPO_URL}.git",
            "\tsha256sums = SKIP",
            "",
            f"pkgname = {pkgname}",
            "",
        ]
    )
    return pkgbuild, srcinfo


def generate_all(version: str, sums: dict[str, str], out_dir: Path, pkgrel: int = 1, git_pkgver: str | None = None, legacy_060: bool = False) -> list[Path]:
    tag = f"rgy-v{version}"
    base = f"{REPO_URL}/releases/download/{tag}"

    def need(name: str) -> tuple[str, str]:
        if name not in sums:
            raise KeyError(f"missing checksum for {name}")
        return (f"{base}/{name}", sums[name])

    specs = [
        (
            "rgy-search-bin",
            *render_bin_pkg(
                "rgy-search-bin",
                version,
                pkgrel,
                "Whole-filesystem name search and content search in one stack (portable binary release)",
                ["x86_64", "aarch64"],
                ["rgy-search"],
                ["rgy-search", "rgy-search-avx2-bin", "rgy-search-znver4-bin", "rgy-search-git"],
                {
                    "x86_64": need(f"{tag}-x86_64-linux.tar.gz"),
                    "aarch64": need(f"{tag}-aarch64-linux.tar.gz"),
                },
                legacy_060,
            ),
        ),
        (
            "rgy-search-avx2-bin",
            *render_bin_pkg(
                "rgy-search-avx2-bin",
                version,
                pkgrel,
                "Whole-filesystem name search and content search in one stack (AVX2 x86-64-v3 binary release)",
                ["x86_64"],
                ["rgy-search", "rgy-search-bin"],
                ["rgy-search", "rgy-search-bin", "rgy-search-znver4-bin", "rgy-search-git"],
                {"x86_64": need(f"{tag}-avx2-linux.tar.gz")},
                legacy_060,
            ),
        ),
        (
            "rgy-search-znver4-bin",
            *render_bin_pkg(
                "rgy-search-znver4-bin",
                version,
                pkgrel,
                "Whole-filesystem name search and content search in one stack (AMD Zen 4/5 binary release)",
                ["x86_64"],
                ["rgy-search", "rgy-search-bin"],
                ["rgy-search", "rgy-search-bin", "rgy-search-avx2-bin", "rgy-search-git"],
                {"x86_64": need(f"{tag}-znver4-linux.tar.gz")},
                legacy_060,
            ),
        ),
        (
            "rgy-search-git",
            *render_git_pkg(git_pkgver or f"{version}.r0", pkgrel),
        ),
    ]

    written: list[Path] = []
    for pkgname, pkgbuild, srcinfo in specs:
        pdir = out_dir / pkgname
        pdir.mkdir(parents=True, exist_ok=True)
        for fname, content in [
            ("PKGBUILD", pkgbuild),
            (".SRCINFO", srcinfo),
            (f"{pkgname}.install", INSTALL_SCRIPT),
        ]:
            target = pdir / fname
            target.write_text(content, encoding="utf-8", newline="\n")
            written.append(target)
    return written


def self_test() -> None:
    sample = "\n".join(
        [
            "a" * 64 + "  rgy-v9.9.9-x86_64-linux.tar.gz",
            "b" * 64 + "  rgy-v9.9.9-aarch64-linux.tar.gz",
            "c" * 64 + "  rgy-v9.9.9-avx2-linux.tar.gz",
            "d" * 64 + "  rgy-v9.9.9-znver4-linux.tar.gz",
        ]
    )
    sums = parse_sums(sample)
    assert len(sums) == 4
    with tempfile.TemporaryDirectory() as tmp:
        out = Path(tmp)
        written = generate_all("9.9.9", sums, out, pkgrel=2)
        assert len(written) == 12
        pk = (out / "rgy-search-bin" / "PKGBUILD").read_text(encoding="utf-8")
        assert "searchctl --cpu" not in pk, "rgy-search-bin must not pick host SIMD in package()"
        assert "arch=('x86_64' 'aarch64')" in pk
        assert "options=('!strip' '!debug')" in pk
        assert "rgy-searchd.service" in pk
        assert "rgxy.desktop" in pk
        assert "optdepends=(" in pk
        assert "source_x86_64=" in pk and "source_aarch64=" in pk
        si = (out / "rgy-search-bin" / ".SRCINFO").read_text(encoding="utf-8")
        assert "sha256sums_x86_64 = " + "a" * 64 in si
        assert "sha256sums_aarch64 = " + "b" * 64 in si
        assert "pkgrel = 2" in si
        inst = (out / "rgy-search-bin" / "rgy-search-bin.install").read_text(encoding="utf-8")
        assert "rgy-searchd.service" in inst
        assert "rgxy --register-shortcut" in inst
        assert "GlobalShortcuts" in inst
        assert "glib2:" not in pk
        assert "xdg-desktop-portal:" in pk
        assert "rgxy --doctor" in inst
        assert "post_upgrade()" in inst
        avx2 = (out / "rgy-search-avx2-bin" / "PKGBUILD").read_text(encoding="utf-8")
        assert "c" * 64 in avx2
        git_pk = (out / "rgy-search-git" / "PKGBUILD").read_text(encoding="utf-8")
        assert "mimalloc" in git_pk
    print("gen-aur self-test ok")


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate rgy-search-* AUR packaging files.")
    parser.add_argument("--version", help="Release version without rgy-v prefix (e.g. 0.6.0)")
    parser.add_argument("--sums", type=Path, help="Path to SHA256SUMS file")
    parser.add_argument("--out-dir", type=Path, default=Path("packaging/aur"))
    parser.add_argument("--pkgrel", type=int, default=1)
    parser.add_argument("--git-pkgver", help="Initial pkgver for rgy-search-git")
    parser.add_argument(
        "--guard-missing-desktop-assets",
        action="store_true",
        help="Guard packaging/linux/* install lines for legacy tarballs packed before desktop assets were bundled",
    )
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()

    if args.self_test:
        self_test()
        return 0
    if not args.version or not args.sums:
        parser.error("--version and --sums are required unless --self-test is given")

    sums = parse_sums(args.sums.read_text(encoding="utf-8"))
    written = generate_all(
        args.version.removeprefix("rgy-v"),
        sums,
        args.out_dir,
        pkgrel=args.pkgrel,
        git_pkgver=args.git_pkgver,
        legacy_060=args.guard_missing_desktop_assets,
    )
    print(f"wrote {len(written)} AUR files under {args.out_dir}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
