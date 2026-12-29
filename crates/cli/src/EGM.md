# crates/cli/src

## Overview

The two library modules of `rgy-cli`. The crate root declares `#![no_std]`
and `extern crate alloc`.

No module opens a file, reads a clock, spawns a thread, or reads the
environment. The parser is a pure function of its arguments, and the
renderer is a pure function of its data.

## Interface

- `[args.rs:parse]` — the command line in, a `Command` out.
- `[args.rs:Command]` — `Search`, `Sync`, `Status`, `Open`, `Key`, `Save`,
  `Saved`, `History`, `Model`, `Serve`, `Mcp`, `Tv`, `Facts`, `Formats`,
  `Inspect`, `Outline`, `Extract`, `Doctor` or `McpConfig`. `facts` is in
  `SUBCOMMANDS` itself — a match arm behind a list that does not name the
  word is a documented command that searches for a file called "facts".
- `[args.rs:suggest_closest]` — `#![no_std]` Levenshtein tip shown by `CliError::UnknownOption` on long-flag or `--mcp-config` typos. A subcommand typed as a flag (`--facts`) is named as the subcommand, never recommended as the very spelling just rejected; the hint table holds flags the program accepts (`cpu` included), not subcommand-only words. Exit codes are the usage's own block: 0 matches, 1 no matches, 2 error, 3 a structured/retrieval mode failed.
- `[args.rs:SavedAction]`, `[args.rs:ModelAction]`,
  `[args.rs:SyncAction]`, `[args.rs:TvAction]` — what `rgy saved`, `rgy model`,
  `rgy sync` and `rgy tv` were asked to do.
- `[args.rs:Mode]` — `Auto`, `Exact`, `Lexical`, `Semantic`, `Hybrid` or
  `Structured`.
- `[args.rs:Mode::wire_name]` — the mode's name ON THE WIRE: `lexical`,
  `semantic`, `hybrid` or `exact`.
- `[saved.rs:Saved]`, `[saved.rs:Entry]`, `[saved.rs:name_is_usable]` — the
  saved searches and the local history.
- `[models.rs:Models]`, `[models.rs:Installed]`, `[models.rs:Scope]` — the
  installed models, and the consent to install one.
- `[args.rs:Opts]` — the shared flags (including `--lang-order`, `--model`,
  `--tv-dir`, `-U` / `--multiline`, `--multiline-dotall`, `--max-count`, `--max-filesize`, `--max-columns`, `--outline`, `--member` and `--mcp*` security/profile knobs).
- `[args.rs:CliError]` — why the command line was refused.
- `[args.rs:usage]` — the help text, naming the whole accepted surface (C5):
  the model-install flags (`--digest --dim --kind --tokenizer --pooling
  --pad-id --max-tokens --query-prefix --passage-prefix --languages`), the
  consent family (`--yes --allow-network --allow-share --address --peer
  --no-rerank`), the six MCP-hardening flags (`--mcp-max-frame-bytes
  --mcp-max-inline-bytes --mcp-no-adapters --mcp-redact-secrets
  --mcp-no-redact-secrets --mcp-allow-sensitive-files`) and all seven `tv`
  verbs (`build search update inspect compact seal hot-tail`). A test holds
  the surface named; a help that lies about a flag is worse than no help.
- `[args.rs:parse_age]` — `30m` / `2h` / `7d` / `90s` / `1w` into seconds.
- `[args.rs:parse_size]` — `0` / `512K` / `10M` / `1.5M` / `2GB` into bytes (`#![no_std]` integer arithmetic).
- `[args.rs:clamp_limit]` — the protocol's cap on the limit.
- `[render.rs:RenderedHit]` — one result, as the renderer sees it (with `exact_q16`, `lang` and `lang_boost_q16`).
- `[render.rs:StatusReport]` — the index's state, as the renderer sees it (with `languages`, `majority_lang` and `model_warning`).
- `[render.rs:render_result]`, `[render.rs:render_status]` — the human forms.
- `[render.rs:render_result_json]`, `[render.rs:render_status_json]` — the
  JSON forms.
- `[render.rs:to_json_string]` — the JSON writer.

## Invariants

- `[args.rs:parse]` — a subcommand is recognised **only as the first
  argument**: `rgy status` is the status command, and `rgy --root . status`
  is a search for the word "status".
- `[args.rs:clamp_limit]` — the limit is clamped to the protocol's cap, so the
  local route and the daemon route cannot drift apart.
- `[args.rs:parse]` — two retrieval modes at once are refused; a silently
  picked mode is an unexplainable result.
- `[args.rs:parse]` — the subcommand list is one constant, so a name is
  added in one place.
- `[saved.rs:Saved::to_text]` — the record is the NAME, a tab, the query, a
  tab, and the time LAST. The query is the rest of the line, so a query
  may hold a tab without being split by one, and a name that would be
  split is refused rather than silently cut.
- `[saved.rs:Saved::remember]` — the history is BOUNDED, and remembering
  the same query twice keeps one entry: a reader who wants a year of
  queries should be asked to keep them somewhere on purpose.
- `[saved.rs:Saved::clear_history]` — clearing the history keeps the saved
  searches: they are things the reader NAMED, and a name is not a record
  of what was searched for.
- `[models.rs:Scope::describe]` — the consent NAMES the model, the digest,
  the size and where the bytes come from. A consent for one digest is not
  a consent for another.
- `[args.rs:Opts::vocab]`, `[args.rs:Opts::base_model]`,
  `[args.rs:try_parse_model_flag]` — local/custom ONNX model installation
  flags (`--file`, `--vocab`, `--base`, `--digest`, `--dim`, `--kind`,
  `--tokenizer`, `--pooling`, `--pad-id`, `--max-tokens`, `--query-prefix`,
  `--passage-prefix`, `--languages`).
- `[args.rs:Opts::rerank]`, `[args.rs:Opts::rerank_top]` — the rerank tier:
  the design's `--rerank` flag and how many of the top candidates it may
  judge. The tier is off by default because it is the largest quality
  win in the design and the easiest way to blow the latency budget.
- `[args.rs:Opts::log]` — where the resident server's diagnostics go. A
  daemon that answers on a socket has no terminal to write to: a
  diagnostic written to a handle that is not there is a diagnostic that
  is lost, and a lost diagnostic is how a daemon dies quietly. The name
  is the reader's own instruction.
- `[args.rs:Opts::allow_network]` — the consent to reach the network. The
  design's rule: "any external call -- model download, optional
  multi-machine sync, agent integration -- requires an interactive
  `rgy --allow-network ...` / config flag with a printed scope;
  deny-by-default, never implied by a search query."
- `[args.rs:parse]` — the modes travel with the subcommands that answer a
  query: `rgy saved run <name>` runs a search, and a search may be
  lexical, semantic, hybrid or structured.
- `[render.rs:to_json_string]` — the escaping rule is the protocol's, and an
  integral number is written as an integer.
- `[render.rs:render_result]` — a stale hit says so on its own line.
- `[render.rs:render_status]` — the coverage is shown to a tenth of a
  percent, and a stale semantic index says so.
- `[render.rs:render_status]` — the scan's time is SPELLED
  (`2026-11-01 03:14 UTC`), not printed as a raw epoch, and the zero says
  "not recorded" rather than "never": an index that holds a zero is an
  index whose scan did not write the time down, and "never" would be a
  claim about the past that the index cannot make.
- `[render.rs:render_status]`, `[render.rs:DaemonState]` — the daemon's
  line is there whether or not a daemon answered ("daemon: running (pid
  8142, uptime 6d 04h)" / "daemon: not running"). A reader who is not
  told cannot tell "not running" from "not asked", and the uptime is
  spelled in days, hours and minutes -- the exact seconds are noise to a
  reader asking how old the daemon is. A daemon that did not say its
  uptime reads "uptime not known", which is the truth about it.
- `[render.rs:render_status]` — the FILES the index holds and the CHUNKS
  it holds are shown apart. A file can be several chunks, so the two are
  different numbers, and a reader who sees only the chunk count cannot
  tell an index that holds the corpus once from one that holds it three
  times -- and the lexical statistics are computed over the file records,
  so the difference shows in the ranking, not only in the count.
- `[render.rs:render_status_json]` — the JSON form carries the same two
  numbers (`files` and `chunks`), so a tool can check the index's shape
  without parsing the text.

## Side Effects

- None.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
- `[download.rs:fetch]`, `[download.rs:MAX_DOWNLOAD]` — the downloader: the
  only place in this repository that opens a socket.
- `[args.rs:Opts::listen]` — the endpoint the resident server answers on,
  in the daemon's own spelling (`uds:<path>` / `pipe:<name>`). Without it
  the server answers on the standard streams, which is the shape a caller
  that started the process wants.