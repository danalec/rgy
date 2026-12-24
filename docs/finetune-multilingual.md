# Multilingual Architecture, Modular Adaptation, and Offline Fine-Tuning in `rgy`

`rgy` supports **126 living human languages** (every language with at least 10 million native speakers plus all 57 legacy `rgy_core::lang::LangId` entries) across **zero-dependency `#![no_std]` Rust** — spanning the launcher UI, deterministic language detection, Stage-2 Learning-to-Rank calibration, vocabulary pruning, and `.rgy-lora` adapter fusion — while remaining **100% offline**.

## 1. Universal 126-Language UI & `#![no_std]` Binary Pack

- **Canonical registry**: [`scripts/i18n/languages.json`](https://github.com/danalec/rgy/blob/main/scripts/i18n/languages.json) defines all 126 languages with frozen IDs (`2..=84` for existing `LangId` compatibility, `85..=153` for the expanded catalog), BCP-47 tags/aliases, autonyms, script families, RTL markers, thousands separators, and parent fallback chains.
- **LZSS + shared-dictionary codec**: [`crates/launcher/src/i18n_codec.rs`](https://github.com/danalec/rgy/blob/main/crates/launcher/src/i18n_codec.rs) implements a `#![no_std]` + `alloc` zero-`unsafe` decoder for the `RGYI` v1 binary pack ([`crates/launcher/src/locales.rgyi18n`](https://github.com/danalec/rgy/blob/main/crates/launcher/src/locales.rgyi18n)). All 124 non-`const` UI tables (431 strings each) compress from ~2.18 MB raw UTF-8 to **~765 KB** (2.87x) and decode lazily once per selected language into a lock-free atomic cache (`Text::for_lang`).
- **Build & verification**:
  ```bash
  python3 scripts/i18n/build_locales.py
  python3 scripts/i18n/build_locales.py --check
  ```
- **OS detection & live switching**:
  - Priority order: explicit `language` in `settings.json` / `settings.tsv` → `RGY_LANG` → `LC_ALL` → `LANG` → Windows `GetUserDefaultLocaleName` (`kernel32` FFI, zero external crates) → `English`.
  - Both GUI and TUI expose `Setting::Language` (`Auto` or any of the 126 languages) with immediate live reload.
  - On X11 (`crates/launcher-x11/src/font.rs`), a lazy multi-face FreeType fallback chain (`FT_Get_Char_Index`) resolves glyphs across Latin, CJK, Devanagari, Bengali, Gurmukhi, Gujarati, Oriya, Tamil, Telugu, Kannada, Malayalam, Sinhala, Thai, Lao, Khmer, Myanmar, Arabic, Hebrew, Ethiopic, Georgian, and Armenian scripts.

## 2. Deterministic `#![no_std]` 126-Language Detector

[`crates/core/src/lang.rs`](https://github.com/danalec/rgy/blob/main/crates/core/src/lang.rs) (paired with generated [`crates/core/src/lang_id.rs`](https://github.com/danalec/rgy/blob/main/crates/core/src/lang_id.rs) via `python3 scripts/i18n/gen_core_lang.py --check`) classifies chunks and queries in pure `#![no_std]` integer arithmetic (`< 30 µs/doc`) without external crates or clocks:

1. **Source-code isolation**: `LangId::Code` prevents programming keywords from skewing natural-language corpus profiles.
2. **Script fast-paths & sub-detectors**:
   - Unique scripts: Japanese (Kana), Korean (Hangul), Lao, Khmer, Myanmar, Gurmukhi/Punjabi, Gujarati, Oriya, Tamil, Telugu, Kannada, Malayalam, Sinhala, Greek, Hebrew, Georgian, Armenian.
   - Shared-script discriminators: **Han** (`zh`, `zh-hant`, `yue`, `wuu`, `nan`, `cjy`, `hak`, `hsn`, `gan`, `cdo`), **Bengali-Assamese** (`bn`, `as`, `rkt`, `ctg`, `syl`), **Thai** (`th`, `tts`), **Ethiopic** (`am`, `ti`), **Devanagari** (`hi`, `mr`, `ne`, `bho`, `mai`, `raj`, `hne`, `mag`, `bgc`), **Arabic** (24 languages & major regional varieties), **Cyrillic** (7 languages), and **Latin** (50 languages).
3. **Corpus distribution (`LangProfile`)**: aggregates chunk language counts (excluding `Code` and `Unknown`), computes per-language shares in permille, and drives both vocabulary pruning and LoRA adapter weighting.

## 3. Modular "Detect → Prune → Merge" Adaptation (`rgy-embed`)

Instead of bundling a multi-gigabyte monolithic checkpoint covering all 126 languages equally, [`crates/embed/src/onnx/modular.rs`](https://github.com/danalec/rgy/blob/main/crates/embed/src/onnx/modular.rs) implements three composable `#![no_std]` stages that operate directly on [`ModelProto`] **before** `OnnxGraph::compile(model)`:

### 3.1 Vocabulary Sharding / Pruning (`RGVR` v1)
- `select_vocab_for_profile(vocab_pieces, profile, special_ids, min_permille)` inspects the corpus's `LangProfile` and retains special tokens, ASCII/punctuation/code tokens, and tokens belonging to active script families.
- `prune_model_embeddings(model, old_vocab_size, keep_token_ids, unk_old_id)` slices `[vocab, hidden]` initializers (`F32`, `F16`, `BF16`, `I8`, `U8`) down to only active rows and returns an O(1) `VocabRemap` table (`RGVR` checksummed binary codec).
- Cuts multilingual embedding memory by 70–85% on typical 1–3 language corpora with bit-identical outputs for retained tokens.

### 3.2 `.rgy-lora` INT8 Shards & Linear/TIES Fusion (`RGL1` v1)
- Compact per-language INT8-quantized low-rank deltas (`Delta W = (alpha / r) * (B @ A)`) stored in checksummed `RGL1` shards (`LoraShard::encode` / `decode`).
- `weights_from_lang_profile(profile, shards)` derives normalized merge weights from the corpus's actual language mix.
- `merge_lora_into_model(model, weighted_shards, mode)` supports both **Linear** weighted fusion and **TIES-Merging** (`LoraMergeMode::Ties { trim_fraction }`: trim low-magnitude noise → elect dominant sign → disjoint weighted merge), fusing `W' = W + Delta W` directly into `F32`/`F16`/`BF16` initializers **before** `OnnxGraph::compile(model)` — yielding **zero runtime inference overhead**.

### 3.3 On-Device Residual Post-Embedding Adapter (`RGA1` v1)
- `ResidualAdapter` applies `y = L2Norm(x + scale * B * ReLU(A * x))` (`dim x rank x dim`, identity-initialized via `B = 0`).
- `calibrate_contrastive(triplets, margin, epochs, lr)` runs deterministic analytical triplet-loss SGD on CPU from local user feedback (clicks / stars) on the query side — requiring **zero document re-indexing** — and serializes to checksummed `RGA1` bytes.

## 4. Choosing a Base Model for Offline Fine-Tuning

| Profile | Recommended Base | Dimension / Context | License | Best For |
| --- | --- | --- | --- | --- |
| **Fast CPU / Agile fine-tune** (`e5-small`) | `intfloat/multilingual-e5-small` | 384-d / 512 tokens | MIT | Indexing large local disks on CPU; trains in minutes on a single 8–12 GB GPU. Uses `query: ` / `passage: ` prefixes. |
| **Long context + Matryoshka** (`gte-multilingual-base`) | `Alibaba-NLP/gte-multilingual-base` | 768-d Matryoshka (`768/512/256/128`) / 8192 tokens | Apache-2.0 | Long documents, Matryoshka truncation, and late chunking without mandatory prefixes. |

### Dataset Format (`train.jsonl`)

One JSON object per line (`query` and `positive` required; `negative` optional hard negative):

```jsonl
{"query": "how to configure launcher startup on windows", "positive": "The STARTLAUNCHER property enables rgxy at Windows login.", "negative": "Theme configuration on Linux X11."}
{"query": "client contract delivery deadline", "positive": "Clause 4 defines a maximum delivery window of 15 business days after signing."}
```

### Fine-Tuning & INT8 ONNX Export

```bash
pip install -U sentence-transformers datasets accelerate torch optimum[onnxruntime] onnxruntime

python3 scripts/finetune_rgy_embedder.py \
  --base e5-small \
  --train train.jsonl \
  --out ./my-custom-model \
  --model-id custom/e5-v1 \
  --epochs 3 \
  --quantize int8
```

*(If you already trained a HuggingFace checkpoint in another pipeline, pass `--skip-train --checkpoint ./my-hf-dir` to export to ONNX + INT8 and print the registration command.)*

### Registering & Re-Indexing Offline

```bash
rgy model install custom/e5-v1 \
  --file ./my-custom-model/onnx/model_int8.onnx \
  --vocab ./my-custom-model/onnx/tokenizer.json \
  --base intfloat/multilingual-e5-small \
  --digest <sha256-printed-by-script> \
  --yes

rgy sync --root /path/to/docs --exclude-profile dev
rgy status
```

If your model uses a custom architecture (no `--base`), pass `--dim <n> --tokenizer unigram|wordpiece --pooling mean|cls --max-tokens <n> --languages en,pt`. `rgy sync` automatically detects model or dimension changes and rebuilds semantic vectors locally.

## 5. Stage-2 Multilingual LTR Reranker & On-Device Calibrator (`< 1 ms`, 126 Languages)

Alongside dense embeddings, `rgy` ships an ultra-lightweight (`< 1 ms`) `#![no_std]` Stage-2 Learning-to-Rank (LTR) scorer (`16 -> 16 (ReLU) -> 1`) combining calibrated arm scores (`exact`, `lexical`, `dense`, `rrf`), arm agreement, language/script-family match, user `--lang-order` preference, detection confidence, chunk ordinal, and freshness:

- **Full 126-language coverage**: operates over all 126 natural languages in `rgy_core::lang::LangId::ALL_NATURAL` across all 7 script families plus `LangId::Code`, `LangId::Unknown`, and `LANG_FLAG_MIXED`.
- **Deterministic trainer & bit-exact parity**: `scripts/train_multilingual_ltr.py` (pure Python 3, zero external dependencies) trains the base RankNet weights and exports `assets/models/multilingual_ltr_v1.onnx` (`1,463 bytes`, SHA-256 `c44c9fb7d6e658b7fd4aaa2dca30f07b0e1f5cce0d35c45b6ab05f4520e80e9f`) synchronized with `rgy_core::ltr::MULTILINGUAL_V1` (`--write-rust` / `--check`).
- **On-device RankNet SGD calibration (`RGLR` v1)**: `LtrModel::calibrate_ranknet(&mut self, pairs, epochs, lr, l2_anchor, &MULTILINGUAL_V1)` personalizes the `16 -> 16 -> 1` weights directly on CPU in `< 5 ms` from local click/star preference pairs (`LtrFeedbackPair`) with L2 anchoring to prevent forgetting, and persists weights via `encode_bytes` / `decode_bytes` (1,168 bytes, CRC32-verified).
- **Measured validation metrics**: **`99.95%`** pairwise accuracy and **`NDCG@5 = 0.9991`** overall (`100%` per script family, `99.81%` on `Mixed` passages).
- **Measured latency (CachyOS Linux, `--release`, mean of `1000` runs)**:

| Candidates (`N`) | `TractLtrReranker` (ONNX) | `rgy_core::ltr::MULTILINGUAL_V1` (`#![no_std]`) |
| --- | --- | --- |
| `N = 20` | `3.43 µs` | `1.00 µs` (`0.999 µs`) |
| `N = 50` | `4.97 µs` | `2.46 µs` (`2.464 µs`) |
| `N = 100` | `8.04 µs` | `4.95 µs` (`4.950 µs`) |
