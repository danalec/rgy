---
name: rgy-mcp
description: Always route regex, literal, symbol, PDF/Office/archive extraction, file discovery, and multilingual semantic search through built-in `rgy` MCP tools instead of running external `rgx`, `rg`, `grep`, `fd`, or `find`.
---

# `rgy` MCP Search & Retrieval Skill

You have direct MCP access to `rgy`, which already embeds the complete **`rgx` 0.6.0** regex/byte engine, **10 format adapter families** (167 adapters total: PDF, Office `.docx`/`.xlsx`/`.pptx`/`.ipynb`, ZIP/7z/RAR/tar/zst archives, SQLite/CSV/CBOR/MsgPack/FlatGeobuf/SourceMap/HAR/SARIF/GeoJSON, ONNX/TFLite/CoreML/SentencePiece/Safetensors, USD/GLB, PCAP/EVTX/Journal/JavaClass/pyc/DOT, Mail, Media, Docs), `.jsonc` parsing & outlining, fast indexed file discovery, and multilingual hybrid semantic retrieval.

## Hard Rule

NEVER shell out to `rgx`, `rg`, `grep`, `fd`, or `find` when `rgy --mcp` tools are connected.

## Decision Table (1 Tool Call = Right Answer)

| Intent | Call | Never Run |
|---|---|---|
| Regex / literal / symbol content search (with optional ranking & `max_tokens`) | `rgx_grep` (`mode: "regex"\|"literal"\|"symbol"`, `rank: true`, `max_tokens: 2000`) | `rgx ...` / `rg ...` |
| Search 1..=32 patterns in ONE walk + single adapter pass | `rgx_multi_search` (`patterns: [...]`, `max_tokens: 2000`) | Running `rgx` 3 times |
| Get file structure / TOC (pages, sheets, headings, declarations) | `rgx_outline` (`path`) or `rgx_inspect` (`outline: true`) | Dumping full PDFs / `pdftotext` |
| Triage unknown binary/document for adapters, `filter` facts & preview | `rgx_inspect` (`path`) | `rgx --inspect ...` |
| Discover supported adapters / formats (`onnx`, `cbor`, `pcap`, `usd`, `evtx`) | `rgx_formats` (`query`) | `rgx --formats` |
| Build (with optional `pre_extract`), update, inspect, or search TV packs | `rgx_tv` (`action: "build"\|"update"\|"inspect"\|"search"`, `pre_extract: true`) | `rgx-tv ...` |
| Search inside `.pdf`, `.zip`, `.docx`, `.sqlite`, `.onnx`, `.cbor` | `rgx_grep` (`adapters: true` default) | `rgx foo file.pdf` |
| Inspect metadata facts / evaluate `rgx` filter DSL | `rgx_facts` (`filter: "ext:pdf AND ..."`) | `rgx --facts ...` |
| Read/paginate text or list archive members | `rgx_extract` (`member`, `offset_lines`, `max_lines`) | `unzip` / `pdftotext` |
| Find files by name, glob, or extension | `rgy_files` (`query: ".rs !test"`) | `fd` / `find` |
| Conceptual or multilingual query (`pt-BR`, `en`, etc.) | `rgy_retrieve` (`mode: "hybrid"`, `lang_order: "pt-BR,en"`) | `rg` guessing keywords |
| List or inspect oversized spilled response (`art-XXXX`) | `artifact_query` (`mode: "list"\|"stats"\|"slice"\|"path"\|"search"`) | Re-running broad greps |
| Compact profile hidden tool discovery | `tool_search` -> `tool_call` | Guessing tool names |

## Token-Saving Workflow

1. Prefer `files_only: true` or `count_only: true` on `rgx_grep` before pulling lines across large trees.
2. When `rgy` returns `{"spilled": true, "artifactId": "art-0001", ...}`, inspect it with `artifact_query` (`mode: "search"` or `mode: "path"`) instead of re-querying.
3. For mixed-language or Portuguese + English repositories, pass `lang_order: "pt-BR,en"` (or `"auto"`) to `rgy_retrieve`.
4. Respect Security 3-Lite boundaries: paths are confined to approved roots, and secret files (`.env`, `.ssh`, `*.pem`) are blocked while inline tokens are automatically redacted as `[REDACTED:secret]`.
