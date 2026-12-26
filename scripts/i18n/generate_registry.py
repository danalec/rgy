#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Generate the canonical registry of living human languages with >= 10M native speakers.

Preserves all 57 legacy `rgy_core::lang::LangId` numeric IDs (2..=84) verbatim
so existing on-disk indexes remain binary compatible, and assigns deterministic
IDs >= 85 to every additional living human language with at least 10 million
native speakers (L1, Ethnologue / ISO 639-1 / ISO 639-3 / CLDR).

Usage:
    python3 scripts/i18n/generate_registry.py          # rewrite languages.json
    python3 scripts/i18n/generate_registry.py --check  # verify it matches the list below

All code, identifiers, and documentation are strictly in English; native
autonyms are stored in `native` for user-facing language pickers.
"""

from __future__ import annotations

import json
import pathlib
import sys

# The line endings and the `--check` come from `build_locales.py`, for every
# file this pipeline generates: one rule, written once.
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from build_locales import emit  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT_JSON = ROOT / "scripts" / "i18n" / "languages.json"

# Tuple format:
# (id_or_None, enum_name, code, aliases, native_name, english_name,
#  script, family, rtl, thousands_sep, parent_code_or_None, native_speakers_m)

LANGUAGES = [
    # --- Legacy rgy_core::lang::LangId (IDs 2..=84 preserved verbatim) ---
    (2, "English", "en", ["eng", "en-us", "en-gb", "en-au", "en-ca"], "English", "English", "Latin", "Latin", False, ",", None, 380),
    (3, "Portuguese", "pt", ["por", "pt-br", "pt-pt"], "Português", "Portuguese", "Latin", "Latin", False, ".", None, 236),
    (4, "Spanish", "es", ["spa", "es-es", "es-mx", "es-419"], "Español", "Spanish", "Latin", "Latin", False, ".", None, 486),
    (5, "French", "fr", ["fra", "fre", "fr-fr", "fr-ca"], "Français", "French", "Latin", "Latin", False, " ", None, 74),
    (6, "German", "de", ["deu", "ger", "de-de", "de-at", "de-ch"], "Deutsch", "German", "Latin", "Latin", False, ".", None, 76),
    (7, "Italian", "it", ["ita", "it-it"], "Italiano", "Italian", "Latin", "Latin", False, ".", None, 64),
    (8, "Indonesian", "id", ["ind", "in"], "Bahasa Indonesia", "Indonesian", "Latin", "Latin", False, ".", None, 74),
    (9, "Vietnamese", "vi", ["vie"], "Tiếng Việt", "Vietnamese", "Latin", "Latin", False, ".", None, 85),
    (10, "Turkish", "tr", ["tur"], "Türkçe", "Turkish", "Latin", "Latin", False, ".", None, 84),
    (11, "Polish", "pl", ["pol"], "Polski", "Polish", "Latin", "Latin", False, " ", None, 40),
    (12, "Dutch", "nl", ["nld", "dut", "nl-nl", "nl-be"], "Nederlands", "Dutch", "Latin", "Latin", False, ".", None, 25),
    (13, "Romanian", "ro", ["ron", "rum", "mo"], "Română", "Romanian", "Latin", "Latin", False, ".", None, 24),
    (14, "Czech", "cs", ["ces", "cze"], "Čeština", "Czech", "Latin", "Latin", False, " ", None, 10),
    (15, "Swedish", "sv", ["swe"], "Svenska", "Swedish", "Latin", "Latin", False, " ", None, 10),
    (16, "Hungarian", "hu", ["hun"], "Magyar", "Hungarian", "Latin", "Latin", False, " ", None, 13),
    (17, "Finnish", "fi", ["fin"], "Suomi", "Finnish", "Latin", "Latin", False, " ", None, 6),
    (18, "Swahili", "sw", ["swa", "swh"], "Kiswahili", "Swahili", "Latin", "Latin", False, ",", None, 16),
    (19, "Tagalog", "tl", ["tgl", "fil"], "Filipino / Tagalog", "Tagalog / Filipino", "Latin", "Latin", False, ",", None, 33),
    (20, "Hausa", "ha", ["hau"], "Hausa", "Hausa", "Latin", "Latin", False, ",", None, 54),
    (21, "Yoruba", "yo", ["yor"], "Yorùbá", "Yoruba", "Latin", "Latin", False, ",", None, 46),
    (22, "Uzbek", "uz", ["uzb", "uzn"], "Oʻzbekcha", "Uzbek", "Latin", "Latin", False, " ", None, 34),
    (23, "Azerbaijani", "az", ["aze", "azj"], "Azərbaycanca", "Azerbaijani", "Latin", "Latin", False, ".", None, 24),

    (30, "Chinese", "zh", ["zho", "chi", "cmn", "zh-cn", "zh-hans", "zh-sg"], "中文 (简体)", "Mandarin Chinese", "Han", "EastAsian", False, ",", None, 941),
    (31, "Japanese", "ja", ["jpn"], "日本語", "Japanese", "Kana", "EastAsian", False, ",", None, 123),
    (32, "Korean", "ko", ["kor"], "한국어", "Korean", "Hangul", "EastAsian", False, ",", None, 81),
    (33, "Thai", "th", ["tha"], "ไทย", "Thai", "Thai", "SoutheastAsian", False, ",", None, 21),
    (34, "Lao", "lo", ["lao"], "ລາວ", "Lao", "Lao", "SoutheastAsian", False, ",", None, 4),
    (35, "Khmer", "km", ["khm"], "ខ្មែរ", "Khmer", "Khmer", "SoutheastAsian", False, ".", None, 16),
    (36, "Burmese", "my", ["mya", "bur"], "မြန်မာ", "Burmese", "Myanmar", "SoutheastAsian", False, ",", None, 33),

    (40, "Hindi", "hi", ["hin"], "हिन्दी", "Hindi", "Devanagari", "Indic", False, ",", None, 345),
    (41, "Marathi", "mr", ["mar"], "मराठी", "Marathi", "Devanagari", "Indic", False, ",", None, 83),
    (42, "Nepali", "ne", ["nep", "npi"], "नेपाली", "Nepali", "Devanagari", "Indic", False, ",", None, 16),
    (43, "Bengali", "bn", ["ben"], "বাংলা", "Bengali", "Bengali", "Indic", False, ",", None, 237),
    (44, "Punjabi", "pa", ["pan", "pa-guru"], "ਪੰਜਾਬੀ", "Punjabi (Gurmukhi)", "Gurmukhi", "Indic", False, ",", None, 36),
    (45, "Tamil", "ta", ["tam"], "தமிழ்", "Tamil", "Tamil", "Indic", False, ",", None, 79),
    (46, "Telugu", "te", ["tel"], "తెలుగు", "Telugu", "Telugu", "Indic", False, ",", None, 83),
    (47, "Gujarati", "gu", ["guj"], "ગુજરાતી", "Gujarati", "Gujarati", "Indic", False, ",", None, 58),
    (48, "Kannada", "kn", ["kan"], "ಕನ್ನಡ", "Kannada", "Kannada", "Indic", False, ",", None, 44),
    (49, "Malayalam", "ml", ["mal"], "മലയാളം", "Malayalam", "Malayalam", "Indic", False, ",", None, 37),
    (50, "Odia", "or", ["ori", "ory"], "ଓଡ଼ିଆ", "Odia", "Oriya", "Indic", False, ",", None, 35),
    (51, "Sinhala", "si", ["sin"], "සිංහල", "Sinhala", "Sinhala", "Indic", False, ",", None, 16),

    (60, "Arabic", "ar", ["ara", "arb"], "العربية", "Arabic", "Arabic", "Arabic", True, ",", None, 330),
    (61, "Persian", "fa", ["fas", "per", "pes"], "فارسی", "Persian", "Arabic", "Arabic", True, ",", None, 62),
    (62, "Urdu", "ur", ["urd"], "اردو", "Urdu", "Arabic", "Arabic", True, ",", None, 70),
    (63, "Pashto", "ps", ["pus", "pbu", "pbt"], "پښتو", "Pashto", "Arabic", "Arabic", True, ",", None, 50),

    (70, "Russian", "ru", ["rus"], "Русский", "Russian", "Cyrillic", "Cyrillic", False, " ", None, 145),
    (71, "Ukrainian", "uk", ["ukr"], "Українська", "Ukrainian", "Cyrillic", "Cyrillic", False, " ", None, 32),
    (72, "Belarusian", "be", ["bel"], "Беларуская", "Belarusian", "Cyrillic", "Cyrillic", False, " ", None, 5),
    (73, "Bulgarian", "bg", ["bul"], "Български", "Bulgarian", "Cyrillic", "Cyrillic", False, " ", None, 8),
    (74, "Serbian", "sr", ["srp", "sr-cyrl", "sr-latn"], "Српски", "Serbian", "Cyrillic", "Cyrillic", False, ".", None, 12),
    (75, "Kazakh", "kk", ["kaz"], "Қазақша", "Kazakh", "Cyrillic", "Cyrillic", False, " ", None, 16),
    (76, "Mongolian", "mn", ["mon", "khk"], "Монгол", "Mongolian", "Cyrillic", "Cyrillic", False, " ", None, 6),

    (80, "Greek", "el", ["ell", "gre"], "Ελληνικά", "Greek", "Greek", "Other", False, ".", None, 13),
    (81, "Hebrew", "he", ["heb", "iw"], "עברית", "Hebrew", "Hebrew", "Other", True, ",", None, 6),
    (82, "Amharic", "am", ["amh"], "አማርኛ", "Amharic", "Ethiopic", "Other", False, ",", None, 35),
    (83, "Georgian", "ka", ["kat", "geo"], "ქართული", "Georgian", "Georgian", "Other", False, " ", None, 4),
    (84, "Armenian", "hy", ["hye", "arm"], "Հայերեն", "Armenian", "Armenian", "Other", False, " ", None, 6),

    # --- Additional living languages with >= 10M native speakers (IDs >= 85) ---
    # Sinitic & East Asian
    (None, "ChineseTraditional", "zh-hant", ["zh-tw", "zh-hk", "zh-mo"], "中文 (繁體)", "Traditional Chinese", "Han", "EastAsian", False, ",", "zh", 25),
    (None, "Cantonese", "yue", ["zh-yue"], "粵語", "Cantonese", "Han", "EastAsian", False, ",", "zh-hant", 86),
    (None, "WuChinese", "wuu", [], "吴语", "Wu Chinese", "Han", "EastAsian", False, ",", "zh", 83),
    (None, "MinNan", "nan", ["nan-tw"], "閩南語", "Min Nan Chinese", "Han", "EastAsian", False, ",", "zh-hant", 49),
    (None, "JinChinese", "cjy", [], "晋语", "Jin Chinese", "Han", "EastAsian", False, ",", "zh", 47),
    (None, "Hakka", "hak", [], "客家話", "Hakka Chinese", "Han", "EastAsian", False, ",", "zh", 44),
    (None, "XiangChinese", "hsn", [], "湘语", "Xiang Chinese", "Han", "EastAsian", False, ",", "zh", 38),
    (None, "GanChinese", "gan", [], "赣语", "Gan Chinese", "Han", "EastAsian", False, ",", "zh", 23),
    (None, "MinDong", "cdo", [], "閩東語", "Min Dong Chinese", "Han", "EastAsian", False, ",", "zh", 10),

    # South Asian (>= 10M L1)
    (None, "WesternPunjabi", "pnb", ["pa-arab"], "پنجابی (شاہ مکھی)", "Western Punjabi (Lahnda)", "Arabic", "Arabic", True, ",", "pa", 109),
    (None, "Bhojpuri", "bho", [], "भोजपुरी", "Bhojpuri", "Devanagari", "Indic", False, ",", "hi", 53),
    (None, "Maithili", "mai", [], "मैथिली", "Maithili", "Devanagari", "Indic", False, ",", "hi", 35),
    (None, "Sindhi", "sd", ["snd"], "سنڌي", "Sindhi", "Arabic", "Arabic", True, ",", None, 34),
    (None, "Saraiki", "skr", [], "سرائیکی", "Saraiki", "Arabic", "Arabic", True, ",", "pnb", 29),
    (None, "Rajasthani", "raj", ["dhd"], "राजस्थानी", "Rajasthani", "Devanagari", "Indic", False, ",", "hi", 26),
    (None, "Chhattisgarhi", "hne", [], "छत्तीसगढ़ी", "Chhattisgarhi", "Devanagari", "Indic", False, ",", "hi", 16),
    (None, "Assamese", "as", ["asm"], "অসমীয়া", "Assamese", "Bengali", "Indic", False, ",", "bn", 15),
    (None, "Rangpuri", "rkt", [], "রংপুরী", "Rangpuri / Kamtapuri", "Bengali", "Indic", False, ",", "bn", 15),
    (None, "Chittagonian", "ctg", [], "চাঁটগাঁইয়া", "Chittagonian", "Bengali", "Indic", False, ",", "bn", 13),
    (None, "Magahi", "mag", [], "मगही", "Magahi", "Devanagari", "Indic", False, ",", "hi", 13),
    (None, "Deccan", "dcc", [], "دکنی", "Deccani", "Arabic", "Arabic", True, ",", "ur", 13),
    (None, "Sylheti", "syl", [], "সিলেটি", "Sylheti", "Bengali", "Indic", False, ",", "bn", 11),
    (None, "Haryanvi", "bgc", [], "हरियाणवी", "Haryanvi", "Devanagari", "Indic", False, ",", "hi", 10),

    # Southeast Asian & Austronesian (>= 10M L1)
    (None, "Javanese", "jv", ["jav"], "Basa Jawa", "Javanese", "Latin", "Latin", False, ".", "id", 68),
    (None, "Malay", "ms", ["msa", "may", "zsm"], "Bahasa Melayu", "Malay", "Latin", "Latin", False, ",", "id", 33),
    (None, "Sundanese", "su", ["sun"], "Basa Sunda", "Sundanese", "Latin", "Latin", False, ".", "id", 32),
    (None, "Cebuano", "ceb", [], "Sinugboanon", "Cebuano", "Latin", "Latin", False, ",", "tl", 20),
    (None, "Zhuang", "za", ["zha", "zyb"], "Vahcuengh", "Zhuang", "Latin", "Latin", False, ",", "zh", 16),
    (None, "Isan", "tts", [], "ภาษาอีสาน", "Isan / Northeastern Thai", "Thai", "SoutheastAsian", False, ",", "th", 15),

    # Turkic & Iranian & Middle Eastern (>= 10M L1)
    (None, "KurdishKurmanji", "ku", ["kur", "kmr"], "Kurdî (Kurmancî)", "Northern Kurdish (Kurmanji)", "Latin", "Latin", False, ".", None, 16),
    (None, "SouthAzerbaijani", "azb", [], "تۆرکجه", "South Azerbaijani", "Arabic", "Arabic", True, ",", "az", 14),
    (None, "Dari", "prs", [], "دری", "Dari", "Arabic", "Arabic", True, ",", "fa", 13),
    (None, "Uyghur", "ug", ["uig"], "ئۇيغۇرچە", "Uyghur", "Arabic", "Arabic", True, ",", None, 11),
    (None, "KurdishSorani", "ckb", [], "کوردی (سۆرانی)", "Central Kurdish (Sorani)", "Arabic", "Arabic", True, ",", "ku", 10),

    # Major Spoken Arabic Varieties (>= 10M L1)
    (None, "EgyptianArabic", "arz", [], "مصري", "Egyptian Arabic", "Arabic", "Arabic", True, ",", "ar", 78),
    (None, "AlgerianArabic", "arq", [], "الدارجة الجزائرية", "Algerian Arabic", "Arabic", "Arabic", True, ",", "ar", 35),
    (None, "SudaneseArabic", "apd", [], "عربي سوداني", "Sudanese Arabic", "Arabic", "Arabic", True, ",", "ar", 34),
    (None, "MoroccanArabic", "ary", [], "الدارجة المغربية", "Moroccan Arabic", "Arabic", "Arabic", True, ",", "ar", 32),
    (None, "LevantineArabic", "apc", ["ajp"], "عربي شامي", "Levantine Arabic", "Arabic", "Arabic", True, ",", "ar", 32),
    (None, "SaidiArabic", "aec", [], "صعيدي", "Sa'idi Arabic", "Arabic", "Arabic", True, ",", "arz", 24),
    (None, "MesopotamianArabic", "acm", [], "عربي عراقي", "Mesopotamian Arabic", "Arabic", "Arabic", True, ",", "ar", 16),
    (None, "NajdiArabic", "ars", [], "عربي نجدي", "Najdi Arabic", "Arabic", "Arabic", True, ",", "ar", 14),
    (None, "TunisianArabic", "aeb", [], "تونسي", "Tunisian Arabic", "Arabic", "Arabic", True, ",", "ar", 12),
    (None, "SanaaniArabic", "ayn", [], "عربي صنعاني", "Sanaani Yemeni Arabic", "Arabic", "Arabic", True, ",", "ar", 11),
    (None, "TaizziAdeniArabic", "acq", [], "عربي تعزي عدني", "Ta'izzi-Adeni Arabic", "Arabic", "Arabic", True, ",", "ar", 11),
    (None, "HijaziArabic", "acw", [], "عربي حجازي", "Hijazi Arabic", "Arabic", "Arabic", True, ",", "ar", 11),

    # Sub-Saharan Africa & Madagascar (>= 10M L1)
    (None, "Oromo", "om", ["orm", "gaz", "hae"], "Afaan Oromoo", "Oromo", "Latin", "Latin", False, ",", None, 37),
    (None, "Fulfulde", "ff", ["ful", "fuv", "fub", "fuc"], "Fulfulde / Pulaar", "Fula / Fulfulde", "Latin", "Latin", False, ",", None, 32),
    (None, "Igbo", "ig", ["ibo"], "Igbo", "Igbo", "Latin", "Latin", False, ",", None, 31),
    (None, "Malagasy", "mg", ["mlg", "plt"], "Malagasy", "Malagasy", "Latin", "Latin", False, ",", None, 26),
    (None, "Somali", "so", ["som"], "Soomaali", "Somali", "Latin", "Latin", False, ",", None, 22),
    (None, "Kinyarwanda", "rw", ["kin"], "Ikinyarwanda", "Kinyarwanda", "Latin", "Latin", False, ".", None, 15),
    (None, "Zulu", "zu", ["zul"], "isiZulu", "Zulu", "Latin", "Latin", False, " ", None, 14),
    (None, "Shona", "sn", ["sna"], "chiShona", "Shona", "Latin", "Latin", False, ",", None, 12),
    (None, "Nyanja", "ny", ["nya"], "Chichewa / Nyanja", "Chichewa / Nyanja", "Latin", "Latin", False, ",", None, 12),
    (None, "Kirundi", "rn", ["run"], "Ikirundi", "Kirundi", "Latin", "Latin", False, ".", "rw", 11),
    (None, "Akan", "ak", ["aka", "tw", "twi", "fat"], "Akan / Twi", "Akan / Twi", "Latin", "Latin", False, ",", None, 11),
    (None, "Moores", "mos", [], "Mooré", "Mooré / Mossi", "Latin", "Latin", False, " ", None, 11),
    (None, "Xhosa", "xh", ["xho"], "isiXhosa", "Xhosa", "Latin", "Latin", False, " ", "zu", 10),
    (None, "Lingala", "ln", ["lin"], "Lingála", "Lingala", "Latin", "Latin", False, ".", None, 10),
    (None, "Ganda", "lg", ["lug"], "Luganda", "Ganda / Luganda", "Latin", "Latin", False, ",", None, 10),
    (None, "Tigrinya", "ti", ["tir"], "ትግርኛ", "Tigrinya", "Ethiopic", "Other", False, ",", "am", 10),
    (None, "NigerianPidgin", "pcm", [], "Naijá", "Nigerian Pidgin", "Latin", "Latin", False, ",", "en", 10),
    (None, "Sukuma", "suk", [], "Kisukuma", "Sukuma", "Latin", "Latin", False, ",", "sw", 10),

    # Americas & Europe (>= 10M L1)
    (None, "Bavarian", "bar", [], "Boarisch", "Bavarian", "Latin", "Latin", False, ".", "de", 14),
    (None, "HaitianCreole", "ht", ["hat"], "Kreyòl Ayisyen", "Haitian Creole", "Latin", "Latin", False, " ", "fr", 12),
    (None, "Alemannic", "gsw", [], "Alemannisch", "Alemannic / Swiss German", "Latin", "Latin", False, "'", "de", 10),
    (None, "Catalan", "ca", ["cat"], "Català", "Catalan", "Latin", "Latin", False, ".", "es", 10),
    (None, "Quechua", "qu", ["que", "quz", "quy", "qvi"], "Runasimi", "Quechua", "Latin", "Latin", False, ",", None, 10),
]


def main() -> int:
    seen_ids: set[int] = set()
    seen_enums: set[str] = set()
    seen_codes: set[str] = set()
    next_id = 85

    records = []
    for row in LANGUAGES:
        (
            fixed_id,
            enum_name,
            code,
            aliases,
            native,
            english,
            script,
            family,
            rtl,
            thousands,
            parent,
            speakers_m,
        ) = row

        if fixed_id is not None:
            lang_id = fixed_id
        else:
            while next_id in seen_ids:
                next_id += 1
            lang_id = next_id
            next_id += 1

        assert lang_id not in seen_ids, f"duplicate id {lang_id} for {code}"
        assert enum_name not in seen_enums, f"duplicate enum {enum_name}"
        assert code not in seen_codes, f"duplicate code {code}"
        seen_ids.add(lang_id)
        seen_enums.add(enum_name)
        seen_codes.add(code)

        records.append(
            {
                "id": lang_id,
                "enum": enum_name,
                "code": code,
                "aliases": aliases,
                "native": native,
                "english": english,
                "script": script,
                "family": family,
                "rtl": rtl,
                "thousands": thousands,
                "parent": parent,
                "speakers_m": speakers_m,
            }
        )

    by_code = {r["code"]: r for r in records}
    for r in records:
        p = r["parent"]
        visited = {r["code"]}
        while p is not None:
            assert p in by_code, f"missing parent {p} for {r['code']}"
            assert p not in visited, f"parent cycle at {p}"
            visited.add(p)
            p = by_code[p]["parent"]

    alias_owner: dict[str, str] = {}
    for r in records:
        for a in r["aliases"]:
            assert a not in by_code, f"alias {a} on {r['code']} collides with primary code"
            assert a not in alias_owner, f"duplicate alias {a} on {r['code']} and {alias_owner[a]}"
            alias_owner[a] = r["code"]

    check = "--check" in sys.argv[1:]
    if emit({OUT_JSON: json.dumps(records, ensure_ascii=False, indent=2) + "\n"}, check) != 0:
        return 1
    if check:
        print(f"OK: {OUT_JSON} is what the registry generates ({len(records)} languages)")
    else:
        print(f"Wrote {len(records)} languages to {OUT_JSON} (max id={max(seen_ids)})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
