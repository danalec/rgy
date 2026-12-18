# `rgy --mcp` Security 3-Lite Architecture

`rgy --mcp` adapts `ahk-mcp`'s **Security 3-Lite** defense-in-depth model for filesystem, archive, and semantic retrieval agents.

## Summary of Controls

| Control | Flag / Env Var | Default | Behavior |
|---|---|---|---|
| Confined Workspace Roots | `--root <dir>`, `--mcp-allow-root <dir>`, `RGY_MCP_ROOT` | Canonicalized `cwd` (`.`) | Every `path` is checked lexically against `allowed_roots` before probing the filesystem (preventing out-of-root existence oracles), canonicalized on hit, reports distinct missing-path errors inside root, and falls back uniquely across secondary `--mcp-allow-root` directories for relative paths. Rejects `..`, escaping symlinks, NUL bytes, `\\.\` device paths, and Windows reserved names (`CON`, `NUL`, `COM1`, ...). |
| Sensitive File Denylist | `--mcp-allow-sensitive-files`, `RGY_MCP_ALLOW_SENSITIVE_FILES=1` | Blocked (`false`) | Blocks `.env` (except `.env.example`/`.sample`/`.template`/`.dist`), `.ssh/`, `.gnupg/`, `.aws/`, `.kube/`, `id_rsa`, `credentials.json`, `*.pem`, `*.key`, `*.p12`, etc. |
| Output Secret Redaction | `--mcp-redact-secrets` / `--mcp-no-redact-secrets`, `RGY_MCP_REDACT_SECRETS` | Enabled (`true`) | Automatically masks private keys (`-----BEGIN ... PRIVATE KEY-----`), API keys/tokens (`sk-*`, `ghp_*`, `AKIA*`, `AIza*`, `Bearer ...`), and credential assignments (`*_TOKEN=...`, `*_SECRET=...`, `*_PASSWORD=...`) with `[REDACTED:secret]`. |
| Elastic Memory Limit | `--mcp-mem-limit <spec>`, `RGY_MCP_MEM_LIMIT` | `"auto"` | Host-aware budget from `/proc/meminfo` (`70%` avail, reserving `4 GiB` headroom on `>= 8 GiB` hosts, clamped to `[min(2 GiB, total/2), 80% total]`). Also accepts `<N>%`, `<N>[M\|G]`, or `unlimited`. Sizes the LRU `ArtifactStore`. |
| Runtime Config Lock | `--mcp-lock-config`, `RGY_MCP_LOCK_CONFIG=1` | Unlocked (`false`) | Permits `rgy_policy` `"get"` and blocks `"set"` runtime policy changes. Even unlocked, confinement roots and secret protections cannot be weakened at runtime. |
| Adapter Kill Switch | `--mcp-no-adapters`, `RGY_MCP_NO_ADAPTERS=1`, `RGY_ADAPTERS=off` | Enabled (`true`) | Disables in-process PDF/Office/archive/SQLite parsers when inspecting untrusted binary trees. |
| Environment Sanitization | `RGY_MCP_SANITIZE_ENV=0` | Enabled (`true`) | Classifies and strips sensitive env vars (`OPENAI_*`, `ANTHROPIC_*`, `GEMINI_*`, `AWS_*`, `GITHUB_TOKEN`, `*_SECRET`, `*_TOKEN`, `*_API_KEY`, `*_PASSWORD`). |
| Bounded JSON-RPC Frames | `--mcp-max-frame-bytes <N>`, `RGY_MCP_MAX_FRAME_BYTES` | `16 MiB` (`64 KiB..64 MiB`) | `read_line_bounded` caps incoming stdin frames, rejects oversized frames with JSON-RPC `-32600`, drains cleanly, and preserves session stability without OOM. |
| Execution Timeout & Caps | `--mcp-timeout-ms <N>`, `RGY_MCP_TIMEOUT_MS` | `5000 ms` (`100..60000 ms`) | Caps wall-clock search duration, per-file read (`4 MiB`), and max scanned files (`25,000`). |
| Append-Only Audit Log | `--mcp-audit-log <file>`, `RGY_MCP_AUDIT_LOG` | Disabled | Records structured JSONL entries (`ts_ms`, `method`, `tool`, `ok`, `denied`, `elapsed_ms`, `bytes_out`, `redacted`) without logging raw secret values. |

## Example Hardened MCP Client Configuration (`compact` + `Security 3-Lite`)

```json
{
  "mcpServers": {
    "rgy": {
      "command": "searchctl",
      "args": [
        "--mcp",
        "--root", "/workspace/my-repo",
        "--mcp-profile", "compact",
        "--mcp-lock-config",
        "--mcp-mem-limit", "auto",
        "--mcp-max-frame-bytes", "16777216",
        "--mcp-max-inline-bytes", "12288",
        "--mcp-timeout-ms", "5000",
        "--mcp-audit-log", "/workspace/my-repo/.rgy-mcp-audit.jsonl"
      ]
    }
  }
}
```
