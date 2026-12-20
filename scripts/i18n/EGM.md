# scripts/i18n

## Overview

Single-source-of-truth internationalization build and codegen pipeline for `rgy`:
four Python scripts and three canonical registry/extract data files covering all
126 living human languages with >= 10 million native speakers (L1), preserving
the 57 legacy `rgy_core::lang::LangId` numeric IDs (`2..=84`) verbatim and adding
69 new languages (`85..=153`).

The pipeline generates:
- `crates/launcher/src/lang_table.rs` (`Lang` enum, metadata table, BCP-47 parser,
  and `Text::for_lang` resolver)
- `crates/launcher/src/locales.rgyi18n` (clean-room LZSS + shared-dictionary
  binary locale pack decoded by `rgy_launcher::i18n_codec`)
- `crates/launcher/src/calc_vocab.rgyi18n` (offline LZSS + shared-dictionary
  multilingual RGXY Calculator vocabulary pack combining Unicode CLDR 49.0.0 unit
  plurals/cases and curated SVO/SOV operators & diagnostics across all 126 languages)
- `crates/core/src/lang_id.rs` (`LangId` enum, `ScriptFamily` mapping,
  `ALL_NATURAL` slice, and ISO-639 / BCP-47 helpers)

## Subdirectories & Boundaries
- No child source directories. `translations/` holds the 126 static tab-separated UI translation catalogs (`<code>.tsv`), each mapping 0-based string indices from `en_compact.tsv` to localized UTF-8 strings consumed by `build_locales.py` (stray or unknown files are rejected, and placeholder mismatches fall back to English). `calc_vocab/` holds the offline CLDR 49.0.0 unit extract (`cldr_units.json`) and curated 76-base-language operators/SOV/diagnostics table (`operators.tsv`) consumed by `build_calc_vocab.py`.

## Interface
- `[generate_registry.py:main()]` — writes `languages.json` with deterministic IDs (`2..=153`), ISO-639 codes, autonyms, English names, script families, RTL flags, and number separators.
- `[extract_base.py:main()]` — extracts the 431 canonical `Text` fields from `crates/launcher/src/text.rs` into `base_strings.json`, `en_compact.tsv`, `translations/en.tsv`, and `translations/pt.tsv`.
- `[build_locales.py:main()]`, `[build_locales.py:--check]` — validates placeholders (`{}`, `{n}`, `{name}`, `{path}`, `{reason}`, `{value}`), compresses all 126 TSV catalogs into `crates/launcher/src/locales.rgyi18n` (`RGYI` v1), and generates `crates/launcher/src/lang_table.rs`.
- `[gen_core_lang.py:main()]`, `[gen_core_lang.py:--check]` — generates `crates/core/src/lang_id.rs` directly from `languages.json` so `rgy-core` and `rgy-launcher` maintain 1-to-1 numeric ID parity.
- `[import_cldr_units.py:main()]` — extracts normalized official Unicode CLDR unit forms (`long` + safe `short`, all plurals and grammatical cases, anti-collision filtered) into `calc_vocab/cldr_units.json`.
- `[build_calc_vocab.py:main()]`, `[build_calc_vocab.py:--check]` — audits collisions against `rgy` filter keys and packs all 126 languages' calculator vocabularies into `crates/launcher/src/calc_vocab.rgyi18n` (`RGYI` v1).

## Invariants
- `[generate_registry.py:LANGUAGES]` — numeric IDs `2..=84` are frozen for on-disk `ChunkRecord128` backwards compatibility; new languages occupy `85..=153`.
- `[build_locales.py:validate_placeholders()]` — any translated string whose placeholder set disagrees with the English source falls back to English so runtime `.replace(...)` calls never drop or corrupt format tokens.
- `[build_locales.py:--check]` and `[gen_core_lang.py:--check]` — CI reproducibility gates; exit non-zero if generated Rust files or the binary locale pack drift from `languages.json` and `translations/*.tsv`.

## Side Effects
- `generate_registry.py` rewrites `scripts/i18n/languages.json`.
- `extract_base.py` rewrites `scripts/i18n/base_strings.json`, `scripts/i18n/en_compact.tsv`, `scripts/i18n/translations/en.tsv`, and `scripts/i18n/translations/pt.tsv`.
- `build_locales.py` rewrites `crates/launcher/src/locales.rgyi18n` and `crates/launcher/src/lang_table.rs` (unless `--check`).
- `gen_core_lang.py` rewrites `crates/core/src/lang_id.rs` (unless `--check`).

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
- Locale pack reproducibility: `python3 scripts/i18n/build_locales.py --check` exits 0.
- Core `LangId` parity: `python3 scripts/i18n/gen_core_lang.py --check` exits 0.
- Calc vocabulary pack reproducibility: `python3 scripts/i18n/build_calc_vocab.py --check` exits 0.
