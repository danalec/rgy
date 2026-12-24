# Privacy Policy — `rgy` (`danalec.rgy-search`)

Effective date: 2026-12-20

`rgy` (`rgy`, `searchctl`, `searchd`, `rgxy`, `rgy-autostart`) is designed as a local-first search tool.

## 1. No Telemetry or Tracking

`rgy` does **not** collect telemetry, analytics, crash reports, usage metrics, or advertising identifiers, and does **not** phone home to any developer-controlled server.

## 2. Local Data Stored on Your Device

To provide fast name search, content search, and launcher ergonomics, `rgy` stores the following files **locally on your machine only**:

- **Name index and service log (`searchd`)**:
  - Windows service (`--service`): `%ProgramData%\rgy\` (`*.idx`, `*.idx.meta`, `searchd.log`).
  - Per-user daemon / fallback: `%LOCALAPPDATA%\rgy\` (Windows), `$XDG_CACHE_HOME/rgy/` or `~/.cache/rgy/` (Linux/FreeBSD), `~/Library/Caches/rgy/` (macOS).
- **Launcher preferences and history (`rgxy`)**:
  - `settings.tsv`, `settings.json`, `usage.tsv`, `queries.tsv`, `stars.tsv`, `state.json` (Windows window placement), and optional `cas-drafts/` under the same per-user data directory (plus optional custom themes/skins under the user config directory).
- **Local IPC only**:
  - Clients (`searchctl`, `rgxy`) communicate with `searchd` strictly over a local OS endpoint (a per-user named pipe on Windows restricted to your user account, `SYSTEM`, and Administrators; or a Unix domain socket on Unix/macOS).

Indexed filenames, file contents, search queries, and history never leave your device.

## 3. Optional Model Downloads

Normal indexing, name search, content search, and launcher usage make **no** outbound network requests.

If you explicitly opt in to download an optional local embedding or reranker model for semantic search, `searchctl` downloads the selected model and tokenizer files from `huggingface.co` so inference runs locally offline afterward.

## 4. Deleting Local Data

You can remove all locally stored data at any time:

- **Windows**: Uninstall `rgy-search` (or stop `rgy-searchd`) and delete `%ProgramData%\rgy\` and `%LOCALAPPDATA%\rgy\`.
- **Linux / FreeBSD**: Delete `$XDG_CACHE_HOME/rgy/` (or `~/.cache/rgy/`) and `~/.config/rgy/`.
- **macOS**: Delete `~/Library/Caches/rgy/` and `~/.config/rgy/`.

## 5. Contact

Questions or privacy concerns can be reported at [https://github.com/danalec/rgy/issues](https://github.com/danalec/rgy/issues).
