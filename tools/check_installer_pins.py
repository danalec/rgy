#!/usr/bin/env python3
"""Every pin the installers carry is a pin the publishers write.

Reads the four files as text -- install.sh, install.ps1 and the two
publish-release scripts -- and compares the pin tables, so the rule holds
without publishing a release and without executing any of the four.
Measured on 2026-12-26: the installers pinned eight archives and both
publishers rewrote seven (the musl row was in neither list), and both
publishers answered 0. A pin nobody rewrites goes stale silently, and a
publisher that answers 0 says nothing about it; this gate says it.

Exit 0 when every pin is written (one line with the counts), 1 on a
mismatch (each missing name printed once), 2 when a table cannot be
found -- a table that is not there is a failure with the file and what
was looked for, never a silent pass. Every install.ps1 key must have a
row in EACH publisher: a publisher that carries no install.ps1 row at
all fails with a line that says so, because both publishers carry those
rows today (measured on 2026-12-26: 8 rows in each) and one that stopped
writing them is exactly the failure this gate is for. Stdlib only,
Python 3.9+. The tree is found from __file__, so any cwd works.
"""

import re
import sys
from pathlib import Path

HEX64 = r"[0-9A-Fa-f]{64}"
EXPECTED_NAME = re.compile(r"expected_[A-Za-z0-9_]+")


class TableNotFound(Exception):
    """A pin table the tool looked for is not in the file."""


def read(path):
    try:
        return path.read_text(encoding="utf-8")
    except OSError as e:
        raise TableNotFound(f"{path.name}: cannot be read: {e}")


def install_sh_names(text):
    """The expected_<name> variables of install.sh's pin table."""
    names = set()
    for m in re.finditer(r'(?m)^\s*expected_([A-Za-z0-9_]+)\s*=\s*"(' + HEX64 + r')"', text):
        names.add("expected_" + m.group(1))
    if not names:
        raise TableNotFound(
            'install.sh: no pin table found (looked for expected_<name>="<64 hex>")'
        )
    return names


def install_ps1_keys(text):
    """The asset keys of install.ps1's $expected hashtable."""
    m = re.search(r"(?m)^\s*\$expected\s*=\s*@\{(.*?)^\s*\}", text, re.S)
    if not m:
        raise TableNotFound(
            "install.ps1: no pin table found (looked for $expected = @{ ... })"
        )
    keys = set()
    for row in re.finditer(r"(?m)^\s*'([^']+)'\s*=\s*'(" + HEX64 + r")'", m.group(1)):
        keys.add(row.group(1))
    if not keys:
        raise TableNotFound(
            "install.ps1: the $expected table has no '<key>' = '<64 hex>' rows"
        )
    return keys


def sh_publisher_rows(text):
    """The pins=( ... ) rows of publish-release.sh: (file, asset, names)."""
    m = re.search(r"(?m)^\s*pins=\(\s*$(.*?)^\s*\)", text, re.S)
    if not m:
        raise TableNotFound(
            "publish-release.sh: no pin list found (looked for pins=( ... ))"
        )
    rows = []
    for row in re.finditer(r'(?m)^\s*"((?:\\.|[^"\\])*)"', m.group(1)):
        parts = row.group(1).split("|")
        if len(parts) < 2:
            continue
        rows.append((parts[0], parts[1], set(EXPECTED_NAME.findall(row.group(1)))))
    if not rows:
        raise TableNotFound(
            'publish-release.sh: the pins=( ) list has no "file|asset|..." rows'
        )
    return rows


def ps1_publisher_rows(text):
    """The $pins rows of publish-release.ps1: (file, asset, names)."""
    m = re.search(r"(?m)^\s*\$pins\s*=\s*@\(\s*$(.*?)^\s*\)", text, re.S)
    if not m:
        raise TableNotFound(
            "publish-release.ps1: no pin list found (looked for $pins = @( ... ))"
        )
    rows = []
    for row in re.finditer(r"@\{(.*?)\}", m.group(1), re.S):
        body = row.group(1)
        f = re.search(r'File\s*=\s*"([^"]+)"', body)
        a = re.search(r'Asset\s*=\s*"([^"]+)"', body)
        if not f or not a:
            continue
        rows.append((f.group(1), a.group(1), set(EXPECTED_NAME.findall(body))))
    if not rows:
        raise TableNotFound(
            "publish-release.ps1: the $pins list has no @{ File = ...; Asset = ... } rows"
        )
    return rows


def main() -> int:
    tree = Path(__file__).resolve().parent.parent
    try:
        sh_names = install_sh_names(read(tree / "install.sh"))
        ps1_keys = install_ps1_keys(read(tree / "install.ps1"))
        sh_rows = sh_publisher_rows(read(tree / "scripts" / "publish-release.sh"))
        ps1_rows = ps1_publisher_rows(read(tree / "scripts" / "publish-release.ps1"))
    except TableNotFound as e:
        print(f"FAIL {e}")
        return 2

    sh_pub_sh = set()
    sh_pub_ps1_assets = []
    for f, asset, names in sh_rows:
        if f == "install.sh":
            sh_pub_sh |= names
        elif f == "install.ps1":
            sh_pub_ps1_assets.append(asset)
    ps1_pub_sh = set()
    ps1_pub_ps1_assets = []
    for f, asset, names in ps1_rows:
        if f == "install.sh":
            ps1_pub_sh |= names
        elif f == "install.ps1":
            ps1_pub_ps1_assets.append(asset)

    problems = []
    for name in sorted(sh_names - sh_pub_sh):
        problems.append(f"missing from publish-release.sh: {name}")
    for name in sorted(sh_pub_sh - sh_names):
        problems.append(f"publish-release.sh writes {name}, install.sh does not pin it")
    for name in sorted(sh_names - ps1_pub_sh):
        problems.append(f"missing from publish-release.ps1: {name}")
    for name in sorted(ps1_pub_sh - sh_names):
        problems.append(f"publish-release.ps1 writes {name}, install.sh does not pin it")
    for label, assets in (
        ("publish-release.sh", sh_pub_ps1_assets),
        ("publish-release.ps1", ps1_pub_ps1_assets),
    ):
        if not assets:
            problems.append(
                f"missing from {label}: every install.ps1 key"
                f" ({label} carries no install.ps1 row at all)"
            )
            continue
        for key in sorted(ps1_keys):
            if not any(a.endswith(key) for a in assets):
                problems.append(
                    f"missing from {label}: {key} (no install.ps1 row whose asset ends with it)"
                )

    if problems:
        for p in problems:
            print(p)
        return 1
    print(
        "ok: install.sh pins %d, install.ps1 pins %d, publish-release.sh rows %d, "
        "publish-release.ps1 rows %d -- every pin is written by the publishers"
        % (len(sh_names), len(ps1_keys), len(sh_rows), len(ps1_rows))
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
