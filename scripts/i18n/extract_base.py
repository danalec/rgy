#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Extract canonical English & Portuguese UI strings from crates/launcher/src/text.rs.

Usage:
    python3 scripts/i18n/extract_base.py          # rewrite the base tables
    python3 scripts/i18n/extract_base.py --check  # verify they match text.rs
"""

from __future__ import annotations

import json
import pathlib
import re
import sys

# The line endings and the `--check` come from `build_locales.py`, for every
# file this pipeline generates: one rule, written once.
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from build_locales import emit  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parents[2]
TEXT_RS = ROOT / "crates" / "launcher" / "src" / "text.rs"
OUT_JSON = ROOT / "scripts" / "i18n" / "base_strings.json"
OUT_TSV = ROOT / "scripts" / "i18n" / "en_compact.tsv"
TRANS_DIR = ROOT / "scripts" / "i18n" / "translations"

PLACEHOLDER_RE = re.compile(r"\{[a-zA-Z0-9_]*\}")

# Brand / literal strings that must remain identical in every language.
INVARIANT_FIELDS = {
    "rgx",
    "brand_launcher",
    "brand_index",
}

EXTRA_FIELDS: list[tuple[str, str, str]] = []


def unescape_rust_str(raw: str) -> str:
    """Decode a Rust double-quoted string literal."""
    out: list[str] = []
    i = 0
    n = len(raw)
    while i < n:
        ch = raw[i]
        if ch == "\\" and i + 1 < n:
            nxt = raw[i + 1]
            if nxt == "n":
                out.append("\n")
                i += 2
            elif nxt == "r":
                out.append("\r")
                i += 2
            elif nxt == "t":
                out.append("\t")
                i += 2
            elif nxt == '"':
                out.append('"')
                i += 2
            elif nxt == "\\":
                out.append("\\")
                i += 2
            elif nxt == "u" and i + 2 < n and raw[i + 2] == "{":
                end = raw.index("}", i + 3)
                out.append(chr(int(raw[i + 3 : end], 16)))
                i = end + 1
            else:
                out.append(nxt)
                i += 2
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def parse_vocabulary(src: str) -> list[tuple[str, str, str]]:
    m = re.search(r"vocabulary!\s*\{(.*?)\n\}", src, re.S)
    if not m:
        raise RuntimeError("Could not find vocabulary! macro in text.rs")
    body = m.group(1)

    # Strip line comments while preserving string contents
    cleaned_lines = []
    for line in body.splitlines():
        in_str = False
        esc = False
        cut = len(line)
        for idx, c in enumerate(line):
            if esc:
                esc = False
                continue
            if c == "\\" and in_str:
                esc = True
            elif c == '"':
                in_str = not in_str
            elif not in_str and c == "/" and idx + 1 < len(line) and line[idx + 1] == "/":
                cut = idx
                break
        cleaned_lines.append(line[:cut])
    cleaned = "\n".join(cleaned_lines)

    entry_re = re.compile(
        r'([a-z][a-z0-9_]*)\s*=>\s*"((?:[^"\\]|\\.)*)"\s*,\s*"((?:[^"\\]|\\.)*)"\s*;',
        re.S,
    )
    entries = []
    for match in entry_re.finditer(cleaned):
        field = match.group(1)
        en = unescape_rust_str(match.group(2))
        pt = unescape_rust_str(match.group(3))
        entries.append((field, en, pt))
    return entries


def main() -> int:
    src = TEXT_RS.read_text(encoding="utf-8")
    entries = parse_vocabulary(src)
    existing_names = {f for f, _, _ in entries}
    for f, en, pt in EXTRA_FIELDS:
        if f not in existing_names:
            entries.append((f, en, pt))

    records = []
    compact_lines = []
    en_lines = []
    pt_lines = []

    for idx, (field, en, pt) in enumerate(entries):
        placeholders = PLACEHOLDER_RE.findall(en)
        invariant = field in INVARIANT_FIELDS or (en == pt and en.isascii() and len(en) <= 10 and not any(c.isspace() for c in en))
        records.append(
            {
                "idx": idx,
                "field": field,
                "en": en,
                "pt": pt,
                "placeholders": placeholders,
                "invariant": invariant,
            }
        )
        en_esc = en.replace("\t", " ").replace("\n", "\\n")
        pt_esc = pt.replace("\t", " ").replace("\n", "\\n")
        en_lines.append(f"{idx}\t{en_esc}")
        pt_lines.append(f"{idx}\t{pt_esc}")
        if not invariant:
            compact_lines.append(f"{idx}\t{en_esc}")

    outputs = {
        OUT_JSON: json.dumps(records, ensure_ascii=False, indent=2) + "\n",
        OUT_TSV: "\n".join(compact_lines) + "\n",
        TRANS_DIR / "en.tsv": "\n".join(en_lines) + "\n",
        TRANS_DIR / "pt.tsv": "\n".join(pt_lines) + "\n",
    }
    check = "--check" in sys.argv[1:]
    if emit(outputs, check) != 0:
        return 1
    if check:
        print(f"OK: the base tables are what {TEXT_RS.name} extracts to ({len(records)} fields)")
        return 0

    print(
        f"Extracted {len(records)} fields ({len(compact_lines)} translatable, "
        f"{len(records) - len(compact_lines)} invariant) to {OUT_JSON}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
