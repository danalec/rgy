#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Compile, validate, and pack all UI translations into `crates/launcher/src/locales.rgyi18n`
and generate `crates/launcher/src/lang_table.rs`.

Usage:
    python3 scripts/i18n/build_locales.py          # build pack + generated Rust table
    python3 scripts/i18n/build_locales.py --check  # verify files match bit-for-bit
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import re
import struct
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
LANGS_JSON = ROOT / "scripts" / "i18n" / "languages.json"
BASE_JSON = ROOT / "scripts" / "i18n" / "base_strings.json"
TRANS_DIR = ROOT / "scripts" / "i18n" / "translations"
OUT_PACK = ROOT / "crates" / "launcher" / "src" / "locales.rgyi18n"
OUT_TABLE = ROOT / "crates" / "launcher" / "src" / "lang_table.rs"
# The manifest of the crate the generated table is compiled into. Its
# `license` is the header the table carries.
TABLE_MANIFEST = ROOT / "crates" / "launcher" / "Cargo.toml"

PACK_MAGIC = b"RGYI"
PACK_VERSION = 1
HEADER_LEN = 18
ENTRY_LEN = 14
MAX_WINDOW = 8192

PLACEHOLDER_RE = re.compile(r"\{[a-zA-Z0-9_]*\}")


def encode_varint(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            break
    return bytes(out)


def lzss_compress(dict_bytes: bytes, raw: bytes) -> bytes:
    """Fast hash-chained LZSS compressor matching `crates/launcher/src/i18n_codec.rs`."""
    combined = dict_bytes + raw
    base = len(dict_bytes)
    n = len(raw)
    out = bytearray()

    # Hash table mapping 3-byte prefix -> list of recent positions in `combined`
    heads: dict[bytes, list[int]] = {}
    for p in range(max(0, base - MAX_WINDOW), max(0, base - 2)):
        key = combined[p : p + 3]
        lst = heads.get(key)
        if lst is None:
            heads[key] = [p]
        else:
            lst.append(p)
            if len(lst) > 24:
                del lst[:-24]

    i = 0
    while i < n:
        flag_idx = len(out)
        out.append(0)
        flags = 0
        for bit in range(8):
            if i >= n:
                break
            cur = base + i
            max_len = min(n - i, 265)
            best_len = 0
            best_dist = 0
            if max_len >= 3:
                key = combined[cur : cur + 3]
                cands = heads.get(key)
                if cands:
                    win_start = max(0, cur - MAX_WINDOW)
                    for cand in reversed(cands):
                        if cand < win_start:
                            break
                        if combined[cand + best_len] != combined[cur + best_len]:
                            continue
                        length = 3
                        while length < max_len and combined[cand + length] == combined[cur + length]:
                            length += 1
                        if length > best_len:
                            best_len = length
                            best_dist = cur - cand
                            if best_len == max_len:
                                break

            if best_len >= 3:
                flags |= 1 << bit
                dist_code = best_dist - 1
                if best_len < 10:
                    pair = (dist_code << 3) | (best_len - 3)
                    out.extend(struct.pack("<H", pair))
                else:
                    pair = (dist_code << 3) | 7
                    out.extend(struct.pack("<HB", pair, best_len - 10))
                for step in range(best_len):
                    p = cur + step
                    if p + 3 <= len(combined):
                        k = combined[p : p + 3]
                        lst = heads.get(k)
                        if lst is None:
                            heads[k] = [p]
                        else:
                            lst.append(p)
                            if len(lst) > 24:
                                del lst[:-24]
                i += best_len
            else:
                out.append(raw[i])
                if cur + 3 <= len(combined):
                    k = combined[cur : cur + 3]
                    lst = heads.get(k)
                    if lst is None:
                        heads[k] = [cur]
                    else:
                        lst.append(cur)
                        if len(lst) > 24:
                            del lst[:-24]
                i += 1
        out[flag_idx] = flags
    return bytes(out)


def load_tsv(path: pathlib.Path, field_count: int) -> dict[int, str]:
    out: dict[int, str] = {}
    if not path.exists():
        return out
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line or "\t" not in line:
            continue
        idx_s, val = line.split("\t", 1)
        idx_s = idx_s.strip()
        if not idx_s.isdigit():
            continue
        idx = int(idx_s)
        if 0 <= idx < field_count:
            out[idx] = val.replace("\\n", "\n").strip()
    return out


def rust_escape(s: str) -> str:
    return (
        s.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\t", "\\t")
    )


def crate_licence(manifest: pathlib.Path) -> str:
    """The `license` of the crate a generated file belongs to, as its manifest says it.

    A generated file's header is read from the manifest and is never written
    in a generator. A licence spelled out here is a second home for it, and
    it is the one nobody moves: measured on 2026-12-26, this script wrote
    `Apache-2.0` into `lang_table.rs` and `gen_core_lang.py` did the same to
    `lang_id.rs`, after both crates had moved to `AGPL-3.0-only` -- so each
    `--check` was red, and running a generator as its docstring says would
    have re-licensed the file it wrote.
    """
    text = manifest.read_text(encoding="utf-8")
    found = re.search(r'^license\s*=\s*"([^"]+)"', text, flags=re.MULTILINE)
    if not found:
        raise SystemExit(f"{manifest}: the manifest names no `license`, so a generated file has no header to carry")
    return found.group(1)


def write_lf(path: pathlib.Path, text: str) -> None:
    """Write text with LF on every host.

    `Path.write_text` translates the newline on Windows, and a generated
    file that comes back with CRLF differs from the tree's on every line
    (measured: 2,334 lines of `lang_table.rs` after one run there).
    """
    path.write_bytes(text.encode("utf-8"))


def emit(outputs: dict[pathlib.Path, str], check: bool) -> int:
    """Write every generated file with [`write_lf`], or say whether each is already what it would be.

    `check` is a generator's `--check`: the exit is 0 when every file on the
    disk is byte for byte the one the generator writes, and 1 naming the
    first that is not.
    """
    if check:
        ok = True
        for path, text in outputs.items():
            if not path.exists() or path.read_bytes() != text.encode("utf-8"):
                print(f"DRIFT: {path} is out of date; run python3 {pathlib.Path(sys.argv[0]).name}", file=sys.stderr)
                ok = False
        return 0 if ok else 1
    for path, text in outputs.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        write_lf(path, text)
    return 0


def generate_lang_table_rs(langs: list[dict]) -> str:
    by_code = {r["code"]: r for r in langs}
    lines = [
        f"// SPDX-License-Identifier: {crate_licence(TABLE_MANIFEST)}",
        "",
        "//! Generated canonical registry of all supported launcher languages (>= 10M native speakers).",
        "//!",
        "//! Regenerate with `python3 scripts/i18n/build_locales.py`.",
        "",
        "/// Metadata for one shipped launcher language.",
        "#[derive(Debug, Clone, Copy, PartialEq, Eq)]",
        "pub struct LangMeta {",
        "    /// Stable numeric ID matching `rgy_core::lang::LangId`.",
        "    pub id: u16,",
        "    /// Canonical BCP-47 / ISO 639 lowercase tag.",
        "    pub code: &'static str,",
        "    /// Recognized aliases (ISO 639-2/3 and regional subtags).",
        "    pub aliases: &'static [&'static str],",
        "    /// Native autonym shown in language pickers.",
        "    pub native: &'static str,",
        "    /// English name.",
        "    pub english: &'static str,",
        "    /// Primary Unicode script name.",
        "    pub script: &'static str,",
        "    /// Whether the script is written right-to-left.",
        "    pub rtl: bool,",
        "    /// Thousands grouping separator.",
        "    pub thousands: char,",
        "    /// Optional parent language ID for graceful fallback.",
        "    pub parent_id: Option<u16>,",
        "    /// Estimated native speakers in millions.",
        "    pub speakers_m: u16,",
        "}",
        "",
        "/// The languages the launcher ships (all living human languages with >= 10M native speakers,",
        "/// plus every legacy `rgy_core::lang::LangId` preserved for index compatibility).",
        "#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]",
        "#[repr(u16)]",
        "pub enum Lang {",
    ]
    for r in langs:
        lines.append(f"    /// {r['english']} ({r['code']}, ~{r['speakers_m']}M native speakers).")
        lines.append(f"    {r['enum']} = {r['id']},")
    lines.append("}")
    lines.append("")
    lines.append(f"/// Total number of languages shipped in [`Lang::ALL`].")
    lines.append(f"pub const LANG_COUNT: usize = {len(langs)};")
    lines.append("")
    lines.append("/// All shipped languages in canonical order.")
    lines.append("pub const ALL_LANGS: &[Lang] = &[")
    for r in langs:
        lines.append(f"    Lang::{r['enum']},")
    lines.append("];")
    lines.append("")
    lines.append("/// Metadata table aligned with [`ALL_LANGS`].")
    lines.append("pub const LANG_META: &[LangMeta] = &[")
    for r in langs:
        aliases_rs = ", ".join(f'"{rust_escape(a)}"' for a in r["aliases"])
        parent_rs = (
            f"Some({by_code[r['parent']]['id']})" if r["parent"] is not None else "None"
        )
        rtl_rs = "true" if r["rtl"] else "false"
        th = r["thousands"]
        th_rs = "'\\''" if th == "'" else f"'{th}'"
        lines.append("    LangMeta {")
        lines.append(f"        id: {r['id']},")
        lines.append(f'        code: "{rust_escape(r["code"])}",')
        lines.append(f"        aliases: &[{aliases_rs}],")
        lines.append(f'        native: "{rust_escape(r["native"])}",')
        lines.append(f'        english: "{rust_escape(r["english"])}",')
        lines.append(f'        script: "{rust_escape(r["script"])}",')
        lines.append(f"        rtl: {rtl_rs},")
        lines.append(f"        thousands: {th_rs},")
        lines.append(f"        parent_id: {parent_rs},")
        lines.append(f"        speakers_m: {r['speakers_m']},")
        lines.append("    },")
    lines.append("];")
    lines.append("")
    lines.append("/// Dense index `0..LANG_COUNT` for a [`Lang`] variant.")
    lines.append("pub const fn lang_slot(lang: Lang) -> usize {")
    lines.append("    match lang {")
    for slot, r in enumerate(langs):
        lines.append(f"        Lang::{r['enum']} => {slot},")
    lines.append("    }")
    lines.append("}")
    lines.append("")
    lines.append("/// Look up a [`Lang`] from its numeric `rgy_core` ID.")
    lines.append("pub const fn lang_from_id(id: u16) -> Option<Lang> {")
    lines.append("    match id {")
    for r in langs:
        lines.append(f"        {r['id']} => Some(Lang::{r['enum']}),")
    lines.append("        _ => None,")
    lines.append("    }")
    lines.append("}")
    lines.append("")
    lines.append("/// Language catalog `(code, display_label)` for `LangOrder::CATALOG` autocomplete.")
    lines.append("pub const LANG_CATALOG: &[(&str, &str)] = &[")
    lines.append('    ("auto", "Automatic (query + corpus majority)"),')
    for r in langs:
        label = (
            r["native"]
            if r["native"] == r["english"]
            else f"{r['native']} ({r['english']})"
        )
        lines.append(f'    ("{rust_escape(r["code"])}", "{rust_escape(label)}"),')
    lines.append("];")
    lines.append("")
    return "\n".join(lines)


def build_pack(langs: list[dict], base_strings: list[dict]) -> tuple[bytes, dict]:
    field_count = len(base_strings)
    en_values = [row["en"] for row in base_strings]
    en_placeholders = [sorted(row["placeholders"]) for row in base_strings]

    # Shared prefix dictionary: compact subset of common UI strings (<= 4096 bytes)
    dict_buf = bytearray()
    for s in en_values:
        b = s.encode("utf-8") + b"\x00"
        if len(dict_buf) + len(b) > 4096:
            break
        dict_buf.extend(b)
    dict_bytes = bytes(dict_buf)

    # Sort languages by numeric id for binary search in `i18n_codec::decode_language`
    sorted_langs = sorted(langs, key=lambda r: r["id"])

    entries_payload: list[tuple[int, bytes, int]] = []
    stats = {
        "langs_total": len(sorted_langs),
        "langs_with_tsv": 0,
        "translated_strings": 0,
        "inherited_strings": 0,
        "placeholder_fixes": 0,
        "raw_bytes": 0,
        "comp_bytes": 0,
    }

    for r in sorted_langs:
        code = r["code"]
        lang_id = r["id"]
        # English and Portuguese are compiled as `const` tables in text.rs,
        # so skip storing them redundantly in the compressed pack.
        if code in ("en", "pt"):
            continue
        tsv_path = TRANS_DIR / f"{code}.tsv"
        loaded = load_tsv(tsv_path, field_count)
        if loaded:
            stats["langs_with_tsv"] += 1

        raw = bytearray()
        for idx in range(field_count):
            row = base_strings[idx]
            val = loaded.get(idx, "")
            if row["invariant"] or not val or val == en_values[idx]:
                raw.extend(encode_varint(0))
                stats["inherited_strings"] += 1
                continue
            # Validate placeholders and CLI command tokens match the English template.
            got_ph = sorted(PLACEHOLDER_RE.findall(val))
            missing_cli = "rgxy --toggle" in en_values[idx] and "rgxy --toggle" not in val
            if got_ph != en_placeholders[idx] or missing_cli:
                stats["placeholder_fixes"] += 1
                raw.extend(encode_varint(0))
                stats["inherited_strings"] += 1
                continue
            encoded = val.encode("utf-8")
            raw.extend(encode_varint(len(encoded)))
            raw.extend(encoded)
            stats["translated_strings"] += 1

        raw_bytes = bytes(raw)
        comp = lzss_compress(dict_bytes, raw_bytes)
        stats["raw_bytes"] += len(raw_bytes)
        stats["comp_bytes"] += len(comp)
        entries_payload.append((lang_id, comp, len(raw_bytes)))

    lang_count = len(entries_payload)
    dict_off = HEADER_LEN + lang_count * ENTRY_LEN
    payload_cursor = dict_off + len(dict_bytes)

    out = bytearray()
    out.extend(PACK_MAGIC)
    out.extend(struct.pack("<HHHII", PACK_VERSION, lang_count, field_count, dict_off, len(dict_bytes)))

    for lang_id, comp, raw_len in entries_payload:
        out.extend(struct.pack("<HIII", lang_id, payload_cursor, len(comp), raw_len))
        payload_cursor += len(comp)

    out.extend(dict_bytes)
    for _, comp, _ in entries_payload:
        out.extend(comp)

    return bytes(out), stats


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true", help="Verify generated artifacts match disk")
    args = parser.parse_args()

    langs = json.loads(LANGS_JSON.read_text(encoding="utf-8"))
    base_strings = json.loads(BASE_JSON.read_text(encoding="utf-8"))

    table_rs = generate_lang_table_rs(langs)
    pack_bytes, stats = build_pack(langs, base_strings)

    if args.check:
        ok = True
        if not OUT_TABLE.exists() or OUT_TABLE.read_text(encoding="utf-8") != table_rs:
            print(f"DRIFT: {OUT_TABLE} is out of date", file=sys.stderr)
            ok = False
        if not OUT_PACK.exists() or OUT_PACK.read_bytes() != pack_bytes:
            print(f"DRIFT: {OUT_PACK} is out of date", file=sys.stderr)
            ok = False
        if not ok:
            return 1
        print(f"OK: {len(langs)} langs, pack={len(pack_bytes)} bytes, sha256={hashlib.sha256(pack_bytes).hexdigest()[:16]}")
        return 0

    write_lf(OUT_TABLE, table_rs)
    OUT_PACK.write_bytes(pack_bytes)
    ratio = (stats["raw_bytes"] / max(1, stats["comp_bytes"])) if stats["raw_bytes"] else 1.0
    print(
        f"Built {OUT_PACK.name}: {len(pack_bytes)} bytes "
        f"(raw={stats['raw_bytes']}, comp={stats['comp_bytes']}, ratio={ratio:.2f}x, "
        f"langs_with_tsv={stats['langs_with_tsv']}/{stats['langs_total'] - 2}, "
        f"translated={stats['translated_strings']}, placeholder_fallbacks={stats['placeholder_fixes']})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
