# packaging/linux

## Overview

Freedesktop desktop integration, manpages, shell completions, and optional
systemd user service/socket units shipped in Linux/FreeBSD release tarballs,
AUR packages, Nix flakes, and distro packages (`.deb`, `.rpm`, `.apk`, `.xbps`,
`.pkg.tar.zst`, `.AppImage`).

## Subdirectories & Boundaries
- [completions](./completions/EGM.md) — bash, zsh, and fish tab-completion scripts for `rgy`, `searchctl`, `rgxy`, and `rgy-autostart`.
- `man/` — manpages `rgy.1`, `searchd.1`, `rgxy.1`, and `rgy-autostart.1`.

## Interface
- `rgxy.desktop`, `rgxy.png`, `rgy-tabfilter.xml`, `rgy-tabfilter.svg` — desktop entry, application icon, and MIME association for `.tabfilter`, `.tabpack`, and `rgxy://` (mirrored in `bins/rgxy/assets/` and checked for drift by `tabfilter_store` tests).
- `rgy-searchd.service` and `rgy-searchd.socket` — optional per-user systemd unit (hardened with `Nice=15`, `IOSchedulingClass=idle`, `NoNewPrivileges=yes`, `RestrictAddressFamilies=AF_UNIX`, `UMask=0077`) and on-demand socket unit (`0 MB` at boot).

## Invariants
- `rgxy.desktop` and `rgy-tabfilter.xml` stay byte-identical to their mirrors in `bins/rgxy/assets/`.
- Neither `rgy-searchd.service` nor `rgy-searchd.socket` requires root privileges or network access.

## Side Effects
- None at rest; files are copied into XDG/system locations by `install.sh`, `scripts/package-linux.sh`, `scripts/gen-aur.py`, and `flake.nix`.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
- Additional targeted checks: `cargo test --locked -p rgxy --bin rgxy -- tabfilter_store` and `python3 scripts/gen-aur.py --self-test`.
