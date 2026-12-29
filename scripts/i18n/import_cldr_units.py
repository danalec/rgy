#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Extract official Unicode CLDR unit names (long + safe short forms, all plurals and
grammatical cases) for all 126 languages in `scripts/i18n/languages.json`.

Run whenever upgrading CLDR:
    python3 scripts/i18n/import_cldr_units.py --cldr-main /path/to/cldr-units-full/package/main
    python3 scripts/i18n/import_cldr_units.py --cldr-main ... --check   # verify, write nothing

Writes `scripts/i18n/calc_vocab/cldr_units.json` so subsequent builds are 100% offline.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys
import unicodedata

# The line endings and the `--check` come from `build_locales.py`, for every
# file this pipeline generates: one rule, written once.
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from build_locales import emit  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parents[2]
LANGS_JSON = ROOT / "scripts" / "i18n" / "languages.json"
OUT_JSON = ROOT / "scripts" / "i18n" / "calc_vocab" / "cldr_units.json"

# Canonical mapping from CLDR 49 unit keys -> `rgy_launcher::calc::Unit` variant name.
CLDR_TO_UNIT: dict[str, str] = {
    # Data
    "digital-bit": "Bit",
    "digital-kilobit": "Kbit",
    "digital-megabit": "Mbit",
    "digital-gigabit": "Gbit",
    "digital-terabit": "Tbit",
    "digital-byte": "Bytes",
    "digital-kilobyte": "KB",
    "digital-megabyte": "MB",
    "digital-gigabyte": "GB",
    "digital-terabyte": "TB",
    "digital-petabyte": "PB",
    # Length
    "length-nanometer": "Nm",
    "length-micrometer": "Um",
    "length-millimeter": "Mm",
    "length-centimeter": "Cm",
    "length-meter": "M",
    "length-kilometer": "Km",
    "length-inch": "In",
    "length-foot": "Ft",
    "length-yard": "Yd",
    "length-mile": "Mi",
    "length-nautical-mile": "Nmi",
    "length-astronomical-unit": "Au",
    "length-light-year": "Ly",
    # Area
    "area-square-centimeter": "Cm2",
    "area-square-meter": "M2",
    "area-square-kilometer": "Km2",
    "area-square-foot": "Ft2",
    "area-acre": "Acre",
    "area-hectare": "Ha",
    # Volume
    "volume-milliliter": "Ml",
    "volume-liter": "L",
    "volume-cubic-meter": "M3",
    "volume-teaspoon": "Tsp",
    "volume-tablespoon": "Tbsp",
    "volume-fluid-ounce": "FlOz",
    "volume-cup": "Cup",
    "volume-pint": "Pt",
    "volume-quart": "Qt",
    "volume-gallon": "Gal",
    # Mass
    "mass-microgram": "Ug",
    "mass-milligram": "Mg",
    "mass-gram": "G",
    "mass-kilogram": "Kg",
    "mass-tonne": "Tonne",
    "mass-ounce": "Oz",
    "mass-pound": "Lb",
    "mass-stone": "Stone",
    # Temperature
    "temperature-celsius": "C",
    "temperature-fahrenheit": "F",
    "temperature-kelvin": "K",
    # Duration
    "duration-nanosecond": "Ns",
    "duration-microsecond": "Us",
    "duration-millisecond": "Ms",
    "duration-second": "S",
    "duration-minute": "Min",
    "duration-hour": "H",
    "duration-day": "D",
    "duration-week": "Wk",
    "duration-month": "Month",
    "duration-year": "Year",
    # Speed
    "speed-meter-per-second": "Mps",
    "speed-kilometer-per-hour": "Kph",
    "speed-mile-per-hour": "Mph",
    "speed-knot": "Kn",
    # Energy
    "energy-joule": "J",
    "energy-kilojoule": "Kj",
    "energy-calorie": "Cal",
    "energy-kilocalorie": "Kcal",
    "energy-kilowatt-hour": "Kwh",
    # Power
    "power-watt": "W",
    "power-kilowatt": "Kw",
    "power-megawatt": "Mw",
    "power-horsepower": "Hp",
    # Pressure
    "pressure-pascal": "Pa",
    "pressure-kilopascal": "Kpa",
    "pressure-bar": "Bar",
    "pressure-pound-force-per-square-inch": "Psi",
    "pressure-atmosphere": "Atm",
    # Force
    "force-newton": "N",
    "force-pound-force": "Lbf",
    # Angle
    "angle-radian": "Rad",
    "angle-degree": "Deg",
    "angle-revolution": "Turn",
    # Frequency
    "frequency-hertz": "Hz",
    "frequency-kilohertz": "KHz",
    "frequency-megahertz": "MHz",
    "frequency-gigahertz": "GHz",
    # Torque
    "torque-newton-meter": "NewtonMeter",
    "torque-pound-force-foot": "FtLb",
}

# Short/ambiguous Latin words that must never be registered as bare unit aliases.
FORBIDDEN_LATIN_UNITS: set[str] = {
    "a", "an", "as", "at", "be", "by", "da", "de", "do", "el", "em", "en", "es", "et",
    "he", "if", "in", "is", "it", "la", "le", "me", "my", "no", "of", "on", "or", "ou",
    "se", "si", "so", "to", "un", "up", "us", "we", "du", "au", "na", "ni", "ne", "ou",
    "ext", "type", "size", "path", "star", "file", "dir", "doc", "pic", "set", "get",
    "var", "fn", "def", "sum", "avg", "min", "max", "sin", "cos", "tan", "log", "exp",
    "abs", "pow", "mod", "rem", "div", "not", "and", "xor", "nor", "hex", "bin", "oct",
    "dec", "now", "true", "false", "ans", "prev", "for", "per", "the", "are", "was",
    "has", "had", "can", "may", "all", "any", "one", "two", "six", "ten",
}

PLACEHOLDER_RE = re.compile(r"\{[0-9]+\}")
BRACKET_TAG_RE = re.compile(r"\[[^\]]*\]")
WS_RE = re.compile(r"\s+")

# Matches combining marks / Arabic tashkeel / Hebrew niqqud stripped during normalization.
ARABIC_STRIP = set(range(0x064B, 0x0660)) | {0x0670, 0x0640}
HEBREW_STRIP = set(range(0x0591, 0x05C8))


def fold_ident(s: str) -> str:
    """Canonical normalization mirroring `crates/launcher/src/calc_vocab.rs`."""
    s = unicodedata.normalize("NFKC", s).strip().lower()
    out: list[str] = []
    for ch in s:
        cp = ord(ch)
        if cp in ARABIC_STRIP or cp in HEBREW_STRIP:
            continue
        if ch in ("أ", "إ", "آ", "ٱ"):
            out.append("ا")
            continue
        if ch == "ة":
            out.append("ه")
            continue
        if ch == "ى":
            out.append("ي")
            continue
        if ch == "ё":
            out.append("е")
            continue
        if ch == "ß":
            out.append("ss")
            continue
        if ch == "ı":
            out.append("i")
            continue
        if ch == "ς":
            out.append("σ")
            continue
        # Strip combining marks from Latin and Greek via NFD decomposition.
        if cp < 0x0500:
            decomp = unicodedata.normalize("NFD", ch)
            for dc in decomp:
                if unicodedata.category(dc) != "Mn":
                    out.append(dc)
        else:
            out.append(ch)
    cleaned = "".join(out)
    cleaned = WS_RE.sub(" ", cleaned).strip()
    return cleaned


def is_all_latin_or_space(s: str) -> bool:
    return all((ord(c) < 0x0250 or c == " ") for c in s)


def clean_cldr_pattern(raw: str) -> str | None:
    if not raw or "{0}" not in raw:
        return None
    # Skip circumfix patterns like "時速{0}キロメートル" where letters wrap {0} on both sides.
    pre, _, post = raw.partition("{0}")
    if any(c.isalpha() for c in pre) and any(c.isalpha() for c in post):
        return None
    s = PLACEHOLDER_RE.sub(" ", raw)
    s = BRACKET_TAG_RE.sub(" ", s)
    # Strip leading/trailing punctuation, symbols, and zero-width marks.
    s = s.replace("\u200f", "").replace("\u200e", "").replace("\u00a0", " ").replace("\u202f", " ")
    s = s.strip(" .·•/\\-–—,:;!?()[]{}\"'°′″²³")
    s = WS_RE.sub(" ", s).strip()
    if not s:
        return None
    # Skip patterns containing digits, slashes, or mathematical symbols (keep alphabetic phrases & hyphens)
    if any(c.isdigit() or c in "/\\=+*%^<>|&~@#$;:?!()[]{}" for c in s):
        return None
    # Replace internal hyphens with spaces if both sides are letters? Actually keep clean form
    # and also allow hyphen-as-space variant later.
    if not any(c.isalpha() for c in s):
        return None
    norm = fold_ident(s)
    if not norm:
        return None
    # Reject 1-2 char Latin/ASCII strings (covered by universal case-sensitive SI symbols).
    if is_all_latin_or_space(norm):
        if len(norm) <= 2:
            return None
        if norm in FORBIDDEN_LATIN_UNITS:
            return None
    # Reject overly long multi-word descriptions (> 4 words or > 48 chars)
    if len(norm.split(" ")) > 4 or len(norm) > 48:
        return None
    return norm


def find_cldr_locale(lang: dict, avail: dict[str, str]) -> str | None:
    cands = [lang["code"].lower()] + [a.lower() for a in lang.get("aliases", [])]
    for c in cands:
        key = c.replace("_", "-")
        if key in avail:
            return avail[key]
    return None


def extract_locale_units(units_json: pathlib.Path, locale_key: str) -> dict[str, list[str]]:
    data = json.loads(units_json.read_text(encoding="utf-8"))
    root = data["main"][locale_key]["units"]
    out: dict[str, set[str]] = {}
    for width in ("long", "short"):
        section = root.get(width, {})
        for cldr_key, unit_name in CLDR_TO_UNIT.items():
            entry = section.get(cldr_key)
            if not isinstance(entry, dict):
                continue
            bucket = out.setdefault(unit_name, set())
            for k, val in entry.items():
                if not isinstance(val, str):
                    continue
                if k.startswith("unitPattern-"):
                    cleaned = clean_cldr_pattern(val)
                    if cleaned:
                        # For `short`, skip pure ASCII <= 4 chars that might duplicate SI
                        if width == "short" and is_all_latin_or_space(cleaned) and len(cleaned) <= 4:
                            continue
                        bucket.add(cleaned)
                        if "-" in cleaned:
                            no_hyph = WS_RE.sub(" ", cleaned.replace("-", " ")).strip()
                            if no_hyph and no_hyph not in FORBIDDEN_LATIN_UNITS:
                                bucket.add(no_hyph)
                elif k == "displayName" and width == "long":
                    cleaned = clean_cldr_pattern("{0} " + val)
                    if cleaned:
                        bucket.add(cleaned)
    return {u: sorted(vals) for u, vals in sorted(out.items()) if vals}


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--cldr-main", required=True, help="Path to cldr-units-full/package/main")
    ap.add_argument("--check", action="store_true", help="Verify cldr_units.json matches; write nothing")
    args = ap.parse_args()

    cldr_main = pathlib.Path(args.cldr_main)
    if not cldr_main.is_dir():
        print(f"error: not a directory: {cldr_main}", file=sys.stderr)
        return 1

    avail = {p.name.lower(): p.name for p in cldr_main.iterdir() if p.is_dir()}
    langs = json.loads(LANGS_JSON.read_text(encoding="utf-8"))

    # First extract English baseline so we can avoid storing identical English fallbacks in other langs.
    en_units = extract_locale_units(cldr_main / "en" / "units.json", "en")
    en_alias_set = {a for vals in en_units.values() for a in vals}

    result: dict[str, dict[str, list[str]]] = {}
    direct_count = 0
    parent_inherited = 0
    missing: list[str] = []

    by_code = {l["code"]: l for l in langs}

    for lang in langs:
        code = lang["code"]
        loc = find_cldr_locale(lang, avail)
        if loc:
            raw_units = extract_locale_units(cldr_main / loc / "units.json", loc)
            if code != "en":
                # Drop pure English duplicates (English is always in fallback chain).
                pruned: dict[str, list[str]] = {}
                for u, aliases in raw_units.items():
                    keep = [a for a in aliases if a not in en_alias_set]
                    if keep:
                        pruned[u] = keep
                result[code] = pruned
            else:
                result[code] = raw_units
            direct_count += 1
        else:
            # Check if parent has a direct CLDR locale (if so, runtime parent inheritance covers it!).
            parent_code = lang.get("parent")
            if parent_code and parent_code in by_code and find_cldr_locale(by_code[parent_code], avail):
                parent_inherited += 1
            else:
                missing.append(f"{code} ({lang['english']})")

    # Resolve any intra-language alias conflicts (longest/first canonical unit wins; never ambiguous).
    conflict_count = 0
    for code, unit_map in result.items():
        seen: dict[str, str] = {}
        for u in list(unit_map.keys()):
            keep = []
            for alias in unit_map[u]:
                if alias in seen and seen[alias] != u:
                    conflict_count += 1
                    continue
                seen[alias] = u
                keep.append(alias)
            if keep:
                unit_map[u] = keep
            else:
                del unit_map[u]

    if emit({OUT_JSON: json.dumps(result, ensure_ascii=False, indent=2, sort_keys=True) + "\n"}, args.check) != 0:
        return 1
    total_aliases = sum(len(v) for m in result.values() for v in m.values())
    print(
        f"CLDR import {'matches' if args.check else 'done'}: {direct_count} direct locales, {parent_inherited} via parent inheritance, "
        f"{len(missing)} missing ({missing}), {total_aliases} total normalized aliases "
        f"({conflict_count} intra-locale conflicts resolved) -> {OUT_JSON}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
