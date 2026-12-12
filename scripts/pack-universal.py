#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Put the tuned builds inside the archive that ships.

**Why this exists.** The release builds the tree three ways for x86_64: the
portable build every CPU runs, the AVX-2 one and the Zen 4 one. The two
tuned archives do not start on a CPU without their instructions, and a
person cannot be asked which one theirs is. So the archive everybody
downloads -- the x86_64 one, the one the installers and the package
managers name -- carries all three: the portable build at its root, exactly
as before, and the two tuned ones under `avx2/` and `znver4/`. Whoever
installs asks the portable build which one this machine runs
(`searchctl --cpu`) and puts that one where the command is found.

**What it does not do.** It compiles nothing. The three archives are the
matrix rows' own -- built, checked and smoked on the runners that built
them -- and every member of the universal archive is a byte of one of them:
the script copies, and then proves that it copied by reading the archive it
wrote back, member by member, and comparing each with what it meant to
write. The documents are the portable archive's, and so is its sidecar.

**The layout.** The portable archive's members, at the root, untouched.
Then, for each tuned archive, its five binaries -- `searchctl`, `searchd`,
`rgy-autostart`, `rgxy` and `rgy` (a link on unix, the binary itself on
Windows) -- under a folder named as the build is. The tuned archives'
documents are left out: the root's are the same files.

Usage:
    python3 scripts/pack-universal.py --asset x86_64-windows.zip \\
        --portable <dir>/ingredient-x86_64-windows.zip \\
        --tuned avx2=<dir>/rgy-v<V>-avx2-windows.zip \\
        --tuned znver4=<dir>/rgy-v<V>-znver4-windows.zip \\
        --sidecar <dir>/documents/ingredient-x86_64-windows.zip.sha256 \\
        --out .dist
    python3 scripts/pack-universal.py --self-test

Writes `<out>/rgy-v<V>-<asset>` and `<out>/documents/<that>.sha256`, and
prints the archive's digest line. The asset names the archive the release
publishes -- `x86_64-windows.zip` becomes `rgy-v<V>-x86_64-windows.zip` --
and the version is read from the tuned archives' names, which carry it.

Exits 0 when the universal archive is written and proven, 1 when it is not,
2 for an option it does not know or a value it cannot read.
"""

from __future__ import annotations

import argparse
import contextlib
import gzip
import hashlib
import io
import os
import re
import sys
import tarfile
import tempfile
import zipfile

# The binaries an archive carries, by their unix names. Windows spells each
# with `.exe`, and the `rgy` that is a link on unix is the binary itself
# there.
BINARIES = ("searchctl", "searchd", "rgy-autostart", "rgxy", "rgy")

# The tuned builds, in the order their folders go into the archive.
TIERS = ("avx2", "znver4")

# The two archives that carry the builds, and how a tuned archive of the
# same platform is named. The release names the portable archive by its
# architecture too (`rgy-v<V>-x86_64-windows.zip`) and a tuned one by its
# build alone (`rgy-v<V>-avx2-windows.zip`): the build IS the architecture
# it asks for. Nothing else is packed -- an aarch64 archive has one build.
UNIVERSAL = {
    "x86_64-windows.zip": "windows.zip",
    "x86_64-linux.tar.gz": "linux.tar.gz",
}

# A tuned archive's name: the release, the build, the platform.
TUNED_NAME = re.compile(
    r"^rgy-v(?P<version>\d+(?:\.\d+)*?)-(?P<tier>[a-z0-9]+)-(?P<asset>.+)$"
)


def fail(message: str) -> None:
    sys.stderr.write(message + "\n")
    sys.exit(1)


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def is_zip(path: str) -> bool:
    return path.lower().endswith(".zip")


class Member:
    """One member of an archive, as it is copied: its name, its bytes and
    what the archive says about it."""

    def __init__(self, name, data, *, is_link=False, link_to="", mode=0o644,
                 mtime=0, date_time=(1980, 1, 1, 0, 0, 0), attrs=0):
        self.name = name
        self.data = data
        self.is_link = is_link
        self.link_to = link_to
        self.mode = mode
        self.mtime = mtime
        self.date_time = date_time
        self.attrs = attrs

    def as_(self, name):
        """The same member under another name: a tuned build's binary, in
        its folder."""
        return Member(name, self.data, is_link=self.is_link, link_to=self.link_to,
                      mode=self.mode, mtime=self.mtime, date_time=self.date_time,
                      attrs=self.attrs)

    def same_as(self, other) -> bool:
        return (self.data == other.data and self.is_link == other.is_link
                and self.link_to == other.link_to)


def read_zip(path: str) -> list:
    members = []
    with zipfile.ZipFile(path) as archive:
        for info in archive.infolist():
            if info.is_dir():
                continue
            members.append(Member(info.filename, archive.read(info),
                                  date_time=info.date_time, attrs=info.external_attr))
    return members


def read_tar(path: str) -> list:
    members = []
    with tarfile.open(path, "r:gz") as archive:
        for info in archive:
            if info.isdir():
                continue
            if info.issym():
                members.append(Member(info.name, b"", is_link=True, link_to=info.linkname,
                                      mode=info.mode, mtime=info.mtime))
            elif info.isfile():
                stream = archive.extractfile(info)
                members.append(Member(info.name, stream.read() if stream else b"",
                                      mode=info.mode, mtime=info.mtime))
            # Anything else (a device, a fifo) is not something a release
            # archive carries, and is not copied.
    return members


def read_archive(path: str) -> list:
    try:
        return read_zip(path) if is_zip(path) else read_tar(path)
    except (zipfile.BadZipFile, tarfile.TarError, EOFError, OSError) as error:
        # A file that is not an archive, or an archive cut short: said in a
        # sentence, and not in a traceback -- this runs in a release.
        fail(f"pack-universal: {os.path.basename(path)} is not an archive this "
             f"script can read: {error}")


def top(members: list, base: str, windows: bool):
    """The member at the root that is the binary `base`, by the platform's
    spelling of its name; `None` when the archive does not carry it."""
    wanted = f"{base}.exe" if windows else base
    for member in members:
        if member.name == wanted:
            return member
    return None


def write_zip(path: str, members: list) -> None:
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
        for member in members:
            info = zipfile.ZipInfo(member.name, date_time=member.date_time)
            info.external_attr = member.attrs
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, member.data)


def write_tar(path: str, members: list) -> None:
    with open(path, "wb") as raw:
        # mtime=0: the archive's digest is a function of its members and of
        # nothing else -- not of the moment the packing ran.
        with gzip.GzipFile(fileobj=raw, mode="wb", mtime=0) as zipped:
            with tarfile.open(fileobj=zipped, mode="w", format=tarfile.GNU_FORMAT) as archive:
                for member in members:
                    info = tarfile.TarInfo(member.name)
                    info.mode = member.mode
                    info.mtime = member.mtime
                    info.uid = 0
                    info.gid = 0
                    if member.is_link:
                        info.type = tarfile.SYMTYPE
                        info.linkname = member.link_to
                        archive.addfile(info)
                    else:
                        info.size = len(member.data)
                        archive.addfile(info, io.BytesIO(member.data))


def pack(asset: str, portable: str, tuned: dict, sidecar: str, out: str) -> tuple:
    """The universal archive of one platform, written under `out`.

    Returns the archive's name and its digest.
    """
    if asset not in UNIVERSAL:
        fail(f"pack-universal: {asset} is not one of the archives that carry "
             f"the builds: {', '.join(UNIVERSAL)}")
    windows = is_zip(asset)
    platform = UNIVERSAL[asset]
    for path in (portable, *tuned.values()):
        if not os.path.isfile(path):
            fail(f"pack-universal: no archive at {path}")

    # The tuned archives are for the asset asked for, each is the build it
    # says, and all are of one release.
    version = ""
    for tier in TIERS:
        if tier not in tuned:
            fail(f"pack-universal: no {tier} archive was given, and the archive "
                 f"that ships carries both tuned builds")
        name = os.path.basename(tuned[tier])
        match = TUNED_NAME.match(name)
        if not match:
            fail(f"pack-universal: {name} is not a tuned archive's name "
                 f"(rgy-v<version>-<build>-<asset>)")
        if match.group("tier") != tier or match.group("asset") != platform:
            fail(f"pack-universal: {name} is the {match.group('tier') or '?'} build for "
                 f"{match.group('asset') or '?'}; the {tier} build for {platform} "
                 f"({asset}) was asked for")
        if version and version != match.group("version"):
            fail(f"pack-universal: the tuned archives are of two releases, "
                 f"{version} and {match.group('version')}")
        version = match.group("version")

    root = read_archive(portable)
    if not root:
        fail(f"pack-universal: {os.path.basename(portable)} is empty")
    for base in BINARIES:
        if top(root, base, windows) is None:
            fail(f"pack-universal: {os.path.basename(portable)} does not carry {base} "
                 f"at its root: it is not the portable archive of a release")

    members = list(root)
    for tier in TIERS:
        build = read_archive(tuned[tier])
        if not build:
            fail(f"pack-universal: {os.path.basename(tuned[tier])} is empty")
        for base in BINARIES:
            binary = top(build, base, windows)
            if binary is None:
                fail(f"pack-universal: {os.path.basename(tuned[tier])} does not "
                     f"carry {base} at its root")
            members.append(binary.as_(f"{tier}/{binary.name}"))

    if not os.path.isfile(sidecar):
        fail(f"pack-universal: no sidecar at {sidecar}: the archive would be "
             f"published without the digests of its documents")

    os.makedirs(os.path.join(out, "documents"), exist_ok=True)
    name = f"rgy-v{version}-{asset}"
    path = os.path.join(out, name)
    if windows:
        write_zip(path, members)
    else:
        write_tar(path, members)

    # Prove it: the archive read back lists the members that were meant to
    # go in, each with the bytes it was copied for.
    written = read_archive(path)
    if len(written) != len(members):
        fail(f"pack-universal: {name} lists {len(written)} members where {len(members)} "
             f"were meant to go in")
    for got, meant in zip(written, members):
        if got.name != meant.name or not got.same_as(meant):
            fail(f"pack-universal: {meant.name} in {name} is not the byte the "
                 f"archive it came from holds")

    # The sidecar is the portable archive's: the documents are its documents.
    with open(sidecar, "rb") as source, \
            open(os.path.join(out, "documents", f"{name}.sha256"), "wb") as target:
        target.write(source.read())

    with open(path, "rb") as archive:
        digest = sha256(archive.read())
    return name, digest


# --- the self-test ------------------------------------------------------------

# A few bytes that are not a program: enough to tell one archive's binary
# from another's, and to prove a member was copied and not made up.
def fake_bytes(tag: str, base: str) -> bytes:
    return f"{tag}/{base}\n".encode()


def make_fake(path: str, tag: str, windows: bool) -> None:
    """A stand-in for a row's archive: the five binaries as short files and
    one document."""
    if windows:
        with zipfile.ZipFile(path, "w") as archive:
            for base in BINARIES:
                name = f"{base}.exe"
                archive.writestr(name, fake_bytes(tag, name))
            archive.writestr("README.md", "the same readme\n")
    else:
        with tarfile.open(path, "w:gz") as archive:
            for base in BINARIES:
                info = tarfile.TarInfo(base)
                if base == "rgy":
                    info.type = tarfile.SYMTYPE
                    info.linkname = "searchctl"
                    info.mode = 0o777
                    archive.addfile(info)
                else:
                    data = fake_bytes(tag, base)
                    info.size = len(data)
                    info.mode = 0o755
                    archive.addfile(info, io.BytesIO(data))
            data = b"the same readme\n"
            info = tarfile.TarInfo("README.md")
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))


def self_test() -> int:
    """Prove the packer on archives made here: three for a zip, three for a
    tar, and the checks that refuse."""
    failures = []

    def check(ok: bool, what: str) -> None:
        if not ok:
            failures.append(what)

    with tempfile.TemporaryDirectory() as work:
        for asset, windows in (("x86_64-windows.zip", True),
                               ("x86_64-linux.tar.gz", False)):
            portable = os.path.join(work, f"ingredient-{asset}")
            make_fake(portable, "portable", windows)
            tuned = {}
            for tier in TIERS:
                tuned[tier] = os.path.join(work, f"rgy-v0.1.10.5-{tier}-{UNIVERSAL[asset]}")
                make_fake(tuned[tier], tier, windows)
            sidecar = os.path.join(work, f"{asset}.sha256")
            with open(sidecar, "wb") as handle:
                handle.write(b"abc  README.md\n")
            out = os.path.join(work, f"out-{asset}")
            name, digest = pack(asset, portable, tuned, sidecar, out)
            check(name == f"rgy-v0.1.10.5-{asset}",
                  f"{asset}: the archive is named for the release")
            path = os.path.join(out, name)
            with open(path, "rb") as handle:
                check(sha256(handle.read()) == digest,
                      f"{asset}: the digest printed is the archive's")
            members = read_archive(path)
            by_name = {member.name: member for member in members}
            check(len(members) == 6 + 2 * len(BINARIES),
                  f"{asset}: the root's members and the two builds': {len(members)}")
            suffix = ".exe" if windows else ""
            check(by_name["searchctl" + suffix].data == fake_bytes("portable", "searchctl" + suffix),
                  f"{asset}: the root's searchctl is the portable archive's own")
            check(by_name["README.md"].data == b"the same readme\n",
                  f"{asset}: the root's document is the portable archive's")
            check("avx2/README.md" not in by_name and "znver4/README.md" not in by_name,
                  f"{asset}: the tuned archives' documents are left out")
            for tier in TIERS:
                for base in BINARIES:
                    if not windows and base == "rgy":
                        continue  # a link on unix, with no bytes of its own; checked below
                    spelling = base + suffix
                    member = by_name.get(f"{tier}/{spelling}")
                    check(member is not None and member.data == fake_bytes(tier, spelling),
                          f"{asset}: {tier}/{spelling} is the {tier} archive's own")
            if not windows:
                check(by_name["rgy"].is_link and by_name["rgy"].link_to == "searchctl",
                      f"{asset}: rgy at the root is a link to searchctl")
                for tier in TIERS:
                    link = by_name[f"{tier}/rgy"]
                    check(link.is_link and link.link_to == "searchctl",
                          f"{asset}: {tier}/rgy is a link to searchctl")
            with open(os.path.join(out, "documents", f"{name}.sha256"), "rb") as handle:
                check(handle.read() == b"abc  README.md\n",
                      f"{asset}: the sidecar is the portable archive's")

            # Packed twice, the same bytes: the digest of a release's archive
            # is a function of what went into it.
            _, again = pack(asset, portable, tuned, sidecar, os.path.join(work, f"again-{asset}"))
            check(again == digest, f"{asset}: two packings of the same archives are the same bytes")

    # What it refuses, on the zip trio.
    with tempfile.TemporaryDirectory() as work:
        windows_zip = "x86_64-windows.zip"
        portable = os.path.join(work, "ingredient-x86_64-windows.zip")
        make_fake(portable, "portable", True)
        tuned_zip = UNIVERSAL[windows_zip]
        avx2 = os.path.join(work, f"rgy-v0.1.10.5-avx2-{tuned_zip}")
        znver4 = os.path.join(work, f"rgy-v0.1.10.5-znver4-{tuned_zip}")
        make_fake(avx2, "avx2", True)
        make_fake(znver4, "znver4", True)
        sidecar = os.path.join(work, "s.sha256")
        with open(sidecar, "wb") as handle:
            handle.write(b"abc  README.md\n")
        out = os.path.join(work, "out")

        def refused(what: str, call) -> None:
            code = 0
            with contextlib.redirect_stderr(io.StringIO()):
                try:
                    call()
                except SystemExit as stop:
                    code = stop.code or 0
            check(code == 1, what)

        both = {"avx2": avx2, "znver4": znver4}
        refused("one tuned archive alone is refused",
                lambda: pack(windows_zip, portable, {"avx2": avx2}, sidecar, out))
        refused("an archive of another build under a build's name is refused",
                lambda: pack(windows_zip, portable, {"avx2": znver4, "znver4": znver4}, sidecar, out))
        other_release = os.path.join(work, f"rgy-v0.1.10.4-avx2-{tuned_zip}")
        make_fake(other_release, "avx2", True)
        refused("two releases are refused",
                lambda: pack(windows_zip, portable, {"avx2": other_release, "znver4": znver4}, sidecar, out))
        other_asset = os.path.join(work, "rgy-v0.1.10.5-avx2-linux.tar.gz")
        make_fake(other_asset, "avx2", False)
        refused("an archive of another platform is refused",
                lambda: pack(windows_zip, portable, {"avx2": other_asset, "znver4": znver4}, sidecar, out))
        # The name a self-test invented once, and the real pack then refused:
        # the build written in front of the portable archive's own name.
        invented = os.path.join(work, f"rgy-v0.1.10.5-avx2-{windows_zip}")
        make_fake(invented, "avx2", True)
        refused("a tuned archive named like the portable one is refused",
                lambda: pack(windows_zip, portable, {"avx2": invented, "znver4": znver4}, sidecar, out))
        refused("an archive that never carries the builds is refused",
                lambda: pack("aarch64-windows.zip", portable, both, sidecar, out))
        notes = os.path.join(work, "notes.zip")
        with zipfile.ZipFile(notes, "w") as archive:
            archive.writestr("README.md", "no binaries here\n")
        refused("an archive without the binaries is refused",
                lambda: pack(windows_zip, notes, both, sidecar, out))
        refused("a missing sidecar is refused",
                lambda: pack(windows_zip, portable, both, os.path.join(work, "nowhere.sha256"), out))
        refused("a missing archive is refused",
                lambda: pack(windows_zip, os.path.join(work, "nowhere.zip"), both, sidecar, out))
        corrupt = os.path.join(work, "corrupt.zip")
        with open(corrupt, "wb") as handle:
            handle.write(b"PK\x03\x04 and then nothing a zip reader can use")
        refused("a file that is not an archive is refused",
                lambda: pack(windows_zip, corrupt, both, sidecar, out))

    if failures:
        for what in failures:
            print(f"FAIL  {what}")
        print(f"pack-universal self-test: {len(failures)} failed")
        return 1
    print("pack-universal self-test: ok")
    return 0


def main(argv: list) -> int:
    parser = argparse.ArgumentParser(
        prog="pack-universal",
        description="Put the tuned builds inside the archive that ships.")
    parser.add_argument("--asset",
                        help="the archive the release publishes: x86_64-windows.zip or x86_64-linux.tar.gz")
    parser.add_argument("--portable",
                        help="the portable archive of the same release and platform")
    parser.add_argument("--tuned", action="append", default=[], metavar="BUILD=ARCHIVE",
                        help="a tuned archive, as avx2=<path>; given once per build")
    parser.add_argument("--sidecar",
                        help="the portable archive's document digests, the .sha256 kept beside it")
    parser.add_argument("--out",
                        help="where the universal archive and its sidecar are written (default: .dist)")
    parser.add_argument("--self-test", action="store_true",
                        help="prove the packer on archives made here, and exit")
    options = parser.parse_args(argv)
    if options.self_test:
        return self_test()

    missing = [flag for flag in ("asset", "portable", "sidecar") if not getattr(options, flag)]
    if not options.tuned:
        missing.append("tuned")
    if missing:
        parser.error("the following arguments are required: " + ", ".join("--" + flag for flag in missing))
    tuned = {}
    for item in options.tuned:
        build, separator, path = item.partition("=")
        if not separator or not build or not path:
            fail(f"pack-universal: --tuned takes BUILD=ARCHIVE, and {item!r} is not one")
        if build in tuned:
            fail(f"pack-universal: the {build} build was given twice")
        tuned[build] = path

    out = options.out or ".dist"
    name, digest = pack(options.asset, options.portable, tuned, options.sidecar, out)
    print(f"universal: {name} = the portable archive at the root, "
          f"and {', '.join(TIERS)} under their names")
    print(f"{digest}  {name}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
