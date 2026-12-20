#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Compile, audit (anti-collision), and pack multilingual RGXY Calculator vocabularies
into `crates/launcher/src/calc_vocab.rgyi18n` using the `#![no_std]` RGYI v1 LZSS format.

100% offline — reads committed `scripts/i18n/calc_vocab/cldr_units.json` and
`scripts/i18n/calc_vocab/operators.tsv`.

Usage:
    python3 scripts/i18n/build_calc_vocab.py          # build calc_vocab.rgyi18n
    python3 scripts/i18n/build_calc_vocab.py --check  # verify bit-for-bit match + audit
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import struct
import sys

# Reuse LZSS + varint encoder from `build_locales.py` and normalizer from `import_cldr_units.py`.
THIS_DIR = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(THIS_DIR))
from build_locales import (  # noqa: E402
    ENTRY_LEN,
    HEADER_LEN,
    PACK_MAGIC,
    PACK_VERSION,
    encode_varint,
    lzss_compress,
)
from import_cldr_units import (  # noqa: E402
    FORBIDDEN_LATIN_UNITS,
    fold_ident,
    is_all_latin_or_space,
)

ROOT = THIS_DIR.parents[1]
LANGS_JSON = THIS_DIR / "languages.json"
CLDR_JSON = THIS_DIR / "calc_vocab" / "cldr_units.json"
OPS_TSV = THIS_DIR / "calc_vocab" / "operators.tsv"
CAS_OPS_TSV = THIS_DIR / "calc_vocab" / "cas_ops.tsv"
OUT_PACK = ROOT / "crates" / "launcher" / "src" / "calc_vocab.rgyi18n"

# Exact `#[repr(u8)]` discriminants matching `enum Unit` in `crates/launcher/src/calc.rs`.
UNIT_ID: dict[str, int] = {
    "Bit": 0, "Kbit": 1, "Mbit": 2, "Gbit": 3, "Tbit": 4,
    "Bytes": 5, "KiB": 6, "MiB": 7, "GiB": 8, "TiB": 9, "PiB": 10,
    "KB": 11, "MB": 12, "GB": 13, "TB": 14, "PB": 15,
    "Nm": 16, "Um": 17, "Mm": 18, "Cm": 19, "M": 20, "Km": 21,
    "In": 22, "Ft": 23, "Yd": 24, "Mi": 25, "Nmi": 26, "Au": 27, "Ly": 28,
    "Mm2": 29, "Cm2": 30, "M2": 31, "Km2": 32, "Ft2": 33, "Acre": 34, "Ha": 35,
    "Ml": 36, "L": 37, "M3": 38, "Tsp": 39, "Tbsp": 40, "FlOz": 41,
    "Cup": 42, "Pt": 43, "Qt": 44, "Gal": 45,
    "Ug": 46, "Mg": 47, "G": 48, "Kg": 49, "Tonne": 50, "Oz": 51, "Lb": 52, "Stone": 53,
    "C": 54, "F": 55, "K": 56,
    "Ns": 57, "Us": 58, "Ms": 59, "S": 60, "Min": 61, "H": 62, "D": 63,
    "Wk": 64, "Month": 65, "Year": 66,
    "Mps": 67, "Kph": 68, "Mph": 69, "Kn": 70,
    "J": 71, "Kj": 72, "Cal": 73, "Kcal": 74, "Wh": 75, "Kwh": 76,
    "W": 77, "Kw": 78, "Mw": 79, "Hp": 80,
    "Pa": 81, "Kpa": 82, "Bar": 83, "Psi": 84, "Atm": 85,
    "N": 86, "Lbf": 87,
    "Rad": 88, "Deg": 89, "Grad": 90, "Turn": 91,
    "Hz": 92, "KHz": 93, "MHz": 94, "GHz": 95, "Rpm": 96,
    "Bps": 97, "Kbps": 98, "Mbps": 99, "Gbps": 100, "KBps": 101, "MBps": 102, "GBps": 103,
    "NewtonMeter": 104, "FtLb": 105,
}

# Grammatical / operator / function tags matching `enum CalcKw` (`128..=150`) in `calc_vocab.rs`.
# Order gives SOV particles (`conv_obj`, `conv_post`) priority when a language lists the same
# particle in both columns.
KW_COLS: list[tuple[str, int]] = [
    ("conv_obj", 129),
    ("conv_post", 130),
    ("conv_infix", 128),
    ("plus", 131),
    ("minus", 132),
    ("mul", 133),
    ("div", 134),
    ("pow", 135),
    ("mod", 136),
    ("pct", 137),
    ("of", 138),
    ("if", 139),
    ("then", 140),
    ("else", 141),
    ("return", 142),
    ("sqrt", 143),
    ("cbrt", 144),
    ("fact", 145),
    ("sum", 146),
    ("avg", 147),
    ("median", 148),
    ("today", 149),
    ("now", 150),
]

# CAS command tags (`151..=203`) matching `enum CalcKw` in `calc_vocab.rs`.
CAS_KW_COLS: list[tuple[str, int]] = [
    ("simplify", 151),
    ("expand", 152),
    ("factor", 153),
    ("collect", 154),
    ("together", 155),
    ("apart", 156),
    ("subs", 157),
    ("rat", 158),
    ("solve", 159),
    ("dsolve", 160),
    ("diff", 161),
    ("grad", 162),
    ("jacobian", 163),
    ("hessian", 164),
    ("integrate", 165),
    ("limit", 166),
    ("taylor", 167),
    ("sigma", 168),
    ("prodseq", 169),
    ("det", 170),
    ("inv", 171),
    ("transpose", 172),
    ("trace", 173),
    ("rank", 174),
    ("nullspace", 175),
    ("eigenvals", 176),
    ("eigenvecs", 177),
    ("primefactors", 178),
    ("divisors", 179),
    ("inf", 180),
    ("ratsimp", 181),
    ("radsimp", 182),
    ("trigexpand", 183),
    ("trigreduce", 184),
    ("logexpand", 185),
    ("logcombine", 186),
    ("equiv", 187),
    ("discriminant", 188),
    ("resultant", 189),
    ("laplace", 190),
    ("ilaplace", 191),
    ("divergence", 192),
    ("curl", 193),
    ("laplacian", 194),
    ("adjugate", 195),
    ("pinv", 196),
    ("tangent", 197),
    ("extrema", 198),
    ("arclength", 199),
    ("minimize", 200),
    ("maximize", 201),
    ("pade", 202),
    ("cfrac", 203),
]

# RGY search filter keys that must NEVER be registered as unit or operator aliases.
RGY_FILTER_KEYS: set[str] = {
    "ext", "type", "size", "path", "star", "file", "folder", "doc", "pic", "video",
    "audio", "grep", "regex", "re", "sym", "symbol", "fuzzy", "fz", "jpath", "json",
    "fact", "sem", "hybrid", "lex", "links", "symlinks", "cloud", "ml", "multiline",
}


def load_tsv_rows(path: pathlib.Path) -> dict[str, dict[str, str]]:
    lines = path.read_text(encoding="utf-8").splitlines()
    if not lines:
        raise ValueError(f"empty {path}")
    header = lines[0].split("\t")
    rows: dict[str, dict[str, str]] = {}
    for lineno, raw in enumerate(lines[1:], start=2):
        if not raw.strip():
            continue
        parts = raw.split("\t")
        if len(parts) < len(header):
            parts.extend([""] * (len(header) - len(parts)))
        if len(parts) != len(header):
            raise ValueError(f"{path}:{lineno}: expected {len(header)} cols, got {len(parts)}")
        row = dict(zip(header, parts))
        rows[row["code"].strip()] = row
    return rows


def build_pack_bytes() -> tuple[bytes, dict[str, int]]:
    langs = json.loads(LANGS_JSON.read_text(encoding="utf-8"))
    cldr_units: dict[str, dict[str, list[str]]] = json.loads(CLDR_JSON.read_text(encoding="utf-8"))
    ops_rows = load_tsv_rows(OPS_TSV)
    cas_rows = load_tsv_rows(CAS_OPS_TSV) if CAS_OPS_TSV.exists() else {}

    entries_by_id: dict[int, tuple[str, str]] = {}
    audit_warnings = 0
    total_phrases = 0
    covered_langs = 0

    for lang in langs:
        code = lang["code"]
        lang_id = int(lang["id"])
        cldr_map = cldr_units.get(code)
        op_row = ops_rows.get(code)
        cas_row = cas_rows.get(code)

        # If this language inherits units, operators, and CAS commands from parent, omit it from
        # the pack (runtime `CalcVocab::for_lang` walks `lang.parent()` automatically).
        if not cldr_map and not op_row and not cas_row:
            continue

        covered_langs += 1
        phrase_map: dict[str, int] = {}

        # 1. Load operators/keywords first so conversion/operator roles have priority over rare unit aliases.
        if op_row:
            for col_name, tag in KW_COLS:
                cell = op_row.get(col_name, "").strip()
                if not cell:
                    continue
                for raw_alias in cell.split("|"):
                    norm = fold_ident(raw_alias)
                    if not norm:
                        continue
                    if norm in RGY_FILTER_KEYS:
                        audit_warnings += 1
                        continue
                    # For non-conversion keywords, reject 1-char Latin letters (e.g. `a`, `e`, `i`, `z`)
                    # except inside `conv_infix` / `conv_post` / `of` where contextual parsing guards them.
                    if (
                        tag not in (128, 129, 130, 138)
                        and is_all_latin_or_space(norm)
                        and len(norm) == 1
                    ):
                        continue
                    phrase_map.setdefault(norm, tag)

            # Colloquial / extra units from `extra_units` column
            extra = op_row.get("extra_units", "").strip()
            if extra:
                for chunk in extra.split(";"):
                    chunk = chunk.strip()
                    if "=" not in chunk:
                        continue
                    uname, aliases = chunk.split("=", 1)
                    uid = UNIT_ID.get(uname.strip())
                    if uid is None:
                        raise ValueError(f"unknown unit {uname!r} in operators.tsv for {code}")
                    for raw_alias in aliases.split("|"):
                        norm = fold_ident(raw_alias)
                        if not norm:
                            continue
                        if is_all_latin_or_space(norm) and (
                            len(norm) <= 2 or norm in FORBIDDEN_LATIN_UNITS
                        ):
                            continue
                        if norm in RGY_FILTER_KEYS:
                            continue
                        phrase_map.setdefault(norm, uid)

        # 1b. Load localized CAS command aliases from `cas_ops.tsv`.
        if cas_row:
            for col_name, tag in CAS_KW_COLS:
                cell = cas_row.get(col_name, "").strip()
                if not cell:
                    continue
                for raw_alias in cell.split("|"):
                    norm = fold_ident(raw_alias)
                    if not norm:
                        continue
                    if norm in RGY_FILTER_KEYS:
                        audit_warnings += 1
                        continue
                    if is_all_latin_or_space(norm) and len(norm) == 1:
                        continue
                    phrase_map.setdefault(norm, tag)

        # 2. Load official CLDR units for this language.
        if cldr_map:
            for uname, aliases in cldr_map.items():
                uid = UNIT_ID.get(uname)
                if uid is None:
                    raise ValueError(f"unknown CLDR unit {uname!r} for {code}")
                for alias in aliases:
                    norm = fold_ident(alias)
                    if not norm:
                        continue
                    if norm in RGY_FILTER_KEYS:
                        continue
                    if is_all_latin_or_space(norm) and (
                        len(norm) <= 2 or norm in FORBIDDEN_LATIN_UNITS
                    ):
                        continue
                    phrase_map.setdefault(norm, uid)

        # Sort lexicographically by UTF-8 bytes so `#![no_std]` runtime can binary-search directly.
        sorted_items = sorted(phrase_map.items(), key=lambda kv: kv[0].encode("utf-8"))
        total_phrases += len(sorted_items)
        field0 = "\n".join(f"{k}\t{v}" for k, v in sorted_items)

        # Field 1: 4 localized diagnostics `div0|unit|unclosed|unknown`
        if op_row:
            diags = [
                op_row.get("diag_div0", "").strip() or "div/0",
                op_row.get("diag_unit", "").strip() or "unit mismatch",
                op_row.get("diag_unclosed", "").strip() or "unclosed (",
                op_row.get("diag_unknown", "").strip() or "unknown",
            ]
            field1 = "|".join(d.replace("|", "/") for d in diags)
        else:
            field1 = ""

        entries_by_id[lang_id] = (field0, field1)

    # Build a compact shared LZSS dictionary from the most common English/Latin unit & tag substrings.
    dict_seed = bytearray()
    for lid in (2, 3, 4, 5, 6, 42):  # en, pt, es, fr, de, ru
        if lid in entries_by_id:
            dict_seed.extend(entries_by_id[lid][0].encode("utf-8")[:1200])
    shared_dict = bytes(dict_seed[:8192])

    sorted_ids = sorted(entries_by_id.keys())
    field_count = 2
    compressed_blobs: list[tuple[int, bytes, int]] = []
    for lid in sorted_ids:
        f0, f1 = entries_by_id[lid]
        raw = bytearray()
        for field in (f0, f1):
            fb = field.encode("utf-8")
            raw.extend(encode_varint(len(fb)))
            raw.extend(fb)
        raw_bytes = bytes(raw)
        comp = lzss_compress(shared_dict, raw_bytes)
        compressed_blobs.append((lid, comp, len(raw_bytes)))

    dict_offset = HEADER_LEN + len(sorted_ids) * ENTRY_LEN
    data_offset = dict_offset + len(shared_dict)

    header = struct.pack(
        "<4sHHHII",
        PACK_MAGIC,
        PACK_VERSION,
        len(sorted_ids),
        field_count,
        dict_offset,
        len(shared_dict),
    )
    directory = bytearray()
    payload = bytearray()
    cur_off = data_offset
    for lid, comp, raw_len in compressed_blobs:
        directory.extend(struct.pack("<HIII", lid, cur_off, len(comp), raw_len))
        payload.extend(comp)
        cur_off += len(comp)

    pack = header + bytes(directory) + shared_dict + bytes(payload)
    stats = {
        "langs_packed": len(sorted_ids),
        "total_phrases": total_phrases,
        "pack_bytes": len(pack),
        "raw_bytes": sum(r for _, _, r in compressed_blobs),
        "audit_filtered": audit_warnings,
    }
    return pack, stats


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--check", action="store_true", help="Verify committed pack matches bit-for-bit")
    args = ap.parse_args()

    pack, stats = build_pack_bytes()
    sha = hashlib.sha256(pack).hexdigest()[:16]

    if args.check:
        if not OUT_PACK.exists():
            print(f"MISSING: {OUT_PACK}", file=sys.stderr)
            return 1
        actual = OUT_PACK.read_bytes()
        if actual != pack:
            print(
                f"MISMATCH: {OUT_PACK} differs from generated pack (expected sha {sha})",
                file=sys.stderr,
            )
            return 1
        print(
            f"CALC VOCAB OK: {stats['langs_packed']} langs, {stats['total_phrases']} phrases, "
            f"{stats['pack_bytes']} bytes (raw {stats['raw_bytes']}), sha256={sha}"
        )
        return 0

    OUT_PACK.write_bytes(pack)
    ratio = (stats["pack_bytes"] / max(1, stats["raw_bytes"])) * 100.0
    print(
        f"BUILT {OUT_PACK}: {stats['langs_packed']} langs, {stats['total_phrases']} phrases, "
        f"{stats['pack_bytes']} bytes ({ratio:.1f}% of {stats['raw_bytes']} raw bytes), sha256={sha}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
