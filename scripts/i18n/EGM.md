# scripts/i18n

## Overview

Single-source-of-truth internationalization build and codegen pipeline for `rgy`:
six Python scripts and the canonical registry, extract and translation data covering all
126 living human languages with >= 10 million native speakers (L1), preserving
the 57 legacy `rgy_core::lang::LangId` numeric IDs (`2..=84`) verbatim and adding
69 new languages (`85..=153`).

The pipeline generates:
- `crates/launcher/src/lang_table.rs` (`Lang` enum, metadata table, BCP-47 parser,
  and `Text::for_lang` resolver)
- `crates/launcher/src/locales.rgyi18n` (LZSS + shared-dictionary
  binary locale pack decoded by `rgy_launcher::i18n_codec`)
- `crates/launcher/src/calc_vocab.rgyi18n` (offline LZSS + shared-dictionary
  multilingual RGXY Calculator vocabulary pack combining Unicode CLDR 49.0.0 unit
  plurals/cases and curated SVO/SOV operators & diagnostics across all 126 languages)
- `crates/core/src/lang_id.rs` (`LangId` enum, `ScriptFamily` mapping,
  `ALL_NATURAL` slice, and ISO-639 / BCP-47 helpers)
- the files its generators read from one another: `languages.json`, `base_strings.json`,
  `en_compact.tsv`, `translations/en.tsv`, `translations/pt.tsv` and
  `calc_vocab/cldr_units.json`.

## Subdirectories & Boundaries
- No child source directories. `translations/` holds the 126 static tab-separated UI translation catalogs (`<code>.tsv`), each mapping 0-based string indices from `en_compact.tsv` to localized UTF-8 strings consumed by `build_locales.py` (stray or unknown files are rejected, and placeholder mismatches fall back to English). `calc_vocab/` holds the offline CLDR 49.0.0 unit extract (`cldr_units.json`) and curated 76-base-language operators/SOV/diagnostics table (`operators.tsv`) consumed by `build_calc_vocab.py`.

## Interface
- `[generate_registry.py:main()]`, `[generate_registry.py:--check]` — writes `languages.json` with deterministic IDs (`2..=153`), ISO-639 codes, autonyms, English names, script families, RTL flags, and number separators.
- `[extract_base.py:main()]`, `[extract_base.py:--check]` — extracts every `Text` field the `vocabulary!` macro of `crates/launcher/src/text.rs` declares, in the macro's order, into `base_strings.json`, `en_compact.tsv`, `translations/en.tsv`, and `translations/pt.tsv`.
- `[build_locales.py:main()]`, `[build_locales.py:--check]` — validates placeholders (`{}`, `{n}`, `{name}`, `{path}`, `{reason}`, `{value}`), compresses all 126 TSV catalogs into `crates/launcher/src/locales.rgyi18n` (`RGYI` v1), and generates `crates/launcher/src/lang_table.rs`.
- `[gen_core_lang.py:main()]`, `[gen_core_lang.py:--check]` — generates `crates/core/src/lang_id.rs` directly from `languages.json` so `rgy-core` and `rgy-launcher` maintain 1-to-1 numeric ID parity.
- `[import_cldr_units.py:main()]`, `[import_cldr_units.py:--check]` — extracts normalized official Unicode CLDR unit forms (`long` + safe `short`, all plurals and grammatical cases, anti-collision filtered) into `calc_vocab/cldr_units.json`.
- `[build_calc_vocab.py:main()]`, `[build_calc_vocab.py:--check]` — audits collisions against `rgy` filter keys and packs all 126 languages' calculator vocabularies into `crates/launcher/src/calc_vocab.rgyi18n` (`RGYI` v1).

## Invariants
- `[generate_registry.py:LANGUAGES]` — numeric IDs `2..=84` are frozen for on-disk `ChunkRecord128` backwards compatibility; new languages occupy `85..=153`.
- `[build_locales.py:build_pack()]` — any translated string whose placeholder set disagrees with the English source falls back to English so runtime `.replace(...)` calls never drop or corrupt format tokens.
- **A field of the `vocabulary!` macro is appended after the last one, never inserted.** Every translation catalog is keyed by the field's index in the macro, so a field inserted in the middle moves every later index and shows each language the wrong sentence.
- `[build_locales.py:crate_licence()]` — the `SPDX-License-Identifier` header of a generated Rust file is the `license` of its crate's manifest, read when the file is generated; no generator spells a licence out. Measured on 2026-12-26: both generators wrote `Apache-2.0` into files whose crates had moved to `AGPL-3.0-only`, so each `--check` was red and a generator run as its docstring said re-licensed the file it wrote.
- `[build_locales.py:write_lf()]` — a generated text file is written with LF on every host (`Path.write_text` translates the newline on Windows; one run there gave `lang_table.rs` 2,334 lines that differed from the tree's).
- `[build_locales.py:emit()]` — a generator's `--check` compares byte for byte what it would write with what is on the disk, and writes nothing.
- The five offline `--check`s are the job `generated-files` of `.github/workflows/ci.yml`. Until 2026-12-26 two of them were red and nothing ran them.

## Side Effects
- `generate_registry.py` rewrites `scripts/i18n/languages.json`.
- `extract_base.py` rewrites `scripts/i18n/base_strings.json`, `scripts/i18n/en_compact.tsv`, `scripts/i18n/translations/en.tsv`, and `scripts/i18n/translations/pt.tsv`.
- `build_locales.py` rewrites `crates/launcher/src/locales.rgyi18n` and `crates/launcher/src/lang_table.rs` (unless `--check`).
- `gen_core_lang.py` rewrites `crates/core/src/lang_id.rs` (unless `--check`).
- `import_cldr_units.py` rewrites `scripts/i18n/calc_vocab/cldr_units.json` (unless `--check`).
- None of them writes anywhere else. A `--check` reads nothing outside the tree, except `import_cldr_units.py`, which reads the CLDR tree its import reads.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
- Every generated file is what its generator writes: the five commands below exit 0, on Windows and on Linux, with no file changed.
- `python3 scripts/i18n/generate_registry.py --check`
- `python3 scripts/i18n/extract_base.py --check`
- `python3 scripts/i18n/build_locales.py --check`
- `python3 scripts/i18n/gen_core_lang.py --check`
- `python3 scripts/i18n/build_calc_vocab.py --check`
