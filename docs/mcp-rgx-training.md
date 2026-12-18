# Model Training & Routing Guide: Embedded `rgx` Inside `rgy --mcp`

## Why Eliminate External `rgx` Shell Calls?

When LLM coding agents invoke external `rgx`, `rg`, `grep`, or `find` via shell:
1. They bypass workspace root confinement, `.env`/key denylists, and secret redaction.
2. They dump unbounded stdout into the prompt window instead of spilling cleanly into LRU artifacts.
3. They duplicate binaries even though **`rgy` already embeds `rgx-core` and all 10 `rgx` adapter families** (`archive`, `office`, `pdf`, `tabular`, `mail`, `media`, `threed`, `llm`, `docs`, `inspect`) in-process, alongside fast name indexing and multilingual hybrid semantic retrieval.

---

## 3-Layer Efficient Model Training Architecture

### Layer 1: Zero-Shot Protocol Conditioning (Built Into `rgy --mcp`)
- **`initialize.instructions`**: Injects a deterministic decision rule telling any MCP client model never to shell out to external `rgx`/`rg`/`grep`/`fd` and mapping every capability directly to `rgx_grep` (with `rank`/`max_tokens`/`section` tags), `rgx_multi_search`, `rgx_outline`, `rgx_inspect`, `rgx_formats`, `rgx_tv` (incl. `pre_extract`), `rgx_facts`, `rgx_extract`, `rgy_files`, `rgy_retrieve`, `artifact_query` (incl. `mode="list"`), and `tool_search`.
- **`resources/list` + `resources/read`**:
  - `rgy://guide/routing` — full CLI-to-MCP replacement matrix.
  - `rgy://guide/adapters` — live capabilities of all 10 embedded `rgx 0.6.0` adapter families (167 adapters, incl. `onnx`, `tflite`, `coreml`, `sentencepiece`, `cbor`, `msgpack`, `flatgeobuf`, `sourcemap`, `har`, `sarif`, `geojson`, `dot`, `.jsonc`, `usdc`/`usdz`, `pcap`, `evtx`, `journal`, `class`, `pyc`).
  - `rgy://guide/security` — active Security 3-Lite root confinement, redaction, and memory limits.
- **`prompts/list` + `prompts/get`**:
  - `rgy_search_router` — drop-in system/developer prompt block.
  - `rgx_migration_examples` — concise few-shot transformations.
  - `triage-file` — ordered inspect → outline → targeted extract workflow for unknown files.
  - `build-filter` — guided metadata filter DSL builder (`rgx_facts` + `filter`).

### Layer 2: Progressive Discovery & Token Containment (`--mcp-profile compact`)
- Under `--mcp-profile compact`, `tools/list` exposes high-frequency direct tools (`rgx_grep`, `rgx_multi_search`, `rgx_outline`, `rgx_inspect`, `rgx_tv`, `rgx_facts`, `rgy_files`, `rgy_retrieve`, `tool_search`, `artifact_query`), keeping deferred utilities (`rgx_extract`, `rgx_formats`, `rgy_status`, `rgy_policy`, `tool_call`) discoverable on demand via `tool_search`.
- Large outputs (`> max_inline_bytes`, default `12 KiB` in `compact`, `64 KiB` in `full`) automatically spill to `ArtifactStore` (`art-XXXX`), so models list (`mode="list"`), paginate, or regex-search (`case_insensitive=true`) large matches with `artifact_query` instead of overflowing context.

### Layer 3: Fine-Tuning / Few-Shot Preference Corpus (`docs/rgy-mcp-training-examples.jsonl`)
- 28 curated bilingual (`pt-BR` + `en`) JSONL preference records (`chosen` = built-in `rgy` MCP call; `rejected` = external `rgx`/`rg`/`fd`/`unzip` shell call).
- Covers every workflow:
  1. Regex, literal, case-insensitive, symbol definition (`fn`/`class`), ranked (`max_tokens`/`rank`), and context-line search (`rgx_grep`).
  2. Single-pass multi-pattern search (`rgx_multi_search`).
  3. Structural TOC & safe file triage (`rgx_outline`, `rgx_inspect`, `rgx_formats`).
  4. Searching inside `.pdf`, `.zip`, `.docx`, `.sqlite`, `.onnx`, `.cbor`, `.pcap`, `.usdc`, `.evtx` via embedded `rgx` adapters (`rgx_grep`, `rgx_extract`, `rgx_tv` with `pre_extract`).
  5. Metadata inspection & `rgx` filter DSL predicates (`rgx_facts`).
  6. Fast name/glob/extension discovery (`rgy_files`).
  7. Multilingual hybrid/semantic retrieval (`rgy_retrieve` with `lang_order`).
  8. Compact profile discovery (`tool_search` + `tool_call`) and Session RAG (`artifact_query`).
  9. Respecting Security 3-Lite boundaries (`.env` / path confinement refusals).

---

## Capability Equivalence Matrix

| Feature | External `rgx` CLI | Built-in `rgy --mcp` Equivalent | Extra Advantage Inside `rgy` |
|---|---|---|---|
| Regex search | `rgx "pat" dir/` | `rgx_grep(pattern, path, mode="regex", rank, max_tokens)` | Relevance ranking, section tags, root jail, redaction |
| Multi-pattern batch | Separate `rgx` runs | `rgx_multi_search(patterns, path, max_tokens)` | Single directory walk + single adapter pass (up to 32 patterns) |
| Structural TOC | `rgx --outline file` | `rgx_outline(path, format)` | Compact pages/sheets/headings/declarations outline |
| Triage / adapters list | `rgx --inspect` / `--formats` | `rgx_inspect(path)` / `rgx_formats(query)` | Claims, filter facts, preview, 0.6.0 format readiness (167 adapters) |
| TV pack store | `rgx-tv build --pre-extract` | `rgx_tv(action, store, pre_extract=true)` | Pre-extracted containers/docs + confined CRC32 packs |
| Literal / exact text | `rgx -F "str"` | `rgx_grep(mode="literal")` | Smart-case + `.gitignore` respect |
| Symbol definitions | Custom regex | `rgx_grep(mode="symbol")` | Language-agnostic definition regex |
| PDF / Office / ZIP / SQLite | `rgx` adapters | `rgx_grep` + `rgx_extract` (`adapters=true`) | Pagination (`offset_lines`/`max_lines`) + `member` filter |
| Facts & `--filter` DSL | `rgx --facts --filter` | `rgx_facts(path, filter)` | Safe canonical confinement + JSON output |
| Filename discovery | `fd` / `rg --files` | `rgy_files(query, path)` | In-memory name index + boolean filters |
| Semantic / multilingual | Not available in `rgx` | `rgy_retrieve(query, mode, lang_order)` | BM25 + ANN + cross-encoder + `pt-BR,en` preference |

---

## Using the Training Package

1. **Prompt / Skill Injection (No Fine-Tuning Required)**:
   - Install or reference `docs/rgy-mcp-skill/SKILL.md` in agent configurations.
   - Use `--mcp-profile compact` for multi-turn coding agents to maximize token budget.
2. **SFT / DPO Fine-Tuning**:
   - Feed `docs/rgy-mcp-training-examples.jsonl` directly into LoRA/SFT or DPO training pipelines (`chosen` vs `rejected`), optionally augmenting with live `rgy --mcp` `tools/list` schemas.
   - Verify no schema drift by running `cargo test -p rgy-search --test mcp_security_and_rgx_e2e` (which parses every JSONL line and validates every `chosen.tool` against the server's registered tools).
