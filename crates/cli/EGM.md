# crates/cli

## Overview

`rgy-cli` — the command line. Package `rgy-cli`, edition 2024, lib target
`rgy_cli`. Its manifest declares `default = []` and two dependencies:
`rgy-core` and `rgy-proto`, both with `default-features = false`.

The parsing and the rendering live here, and the binary owns the machine.
That split is what makes the command surface **testable**: a parser that is a
pure function of its arguments can be checked against every ambiguity the
surface has, without a filesystem and without a process.

The crate is `no_std` + `alloc`: parsing and rendering are pure, and the
process, the files and the sockets belong to `searchctl`.

## Subdirectories & Boundaries

- [src](./src/EGM.md) — the two library modules: the parser and the renderer.

## Interface

- `[Cargo.toml:package.name]` — `rgy-cli`.
- `[src/args.rs:parse]` — the parser: the whole command line in, a
  `Command` out (from `src`).
- `[src/args.rs:Command]` — what the command line asked for (from `src`).
- `[src/args.rs:Mode]` — the retrieval mode the user asked for (from `src`).
- `[src/args.rs:Opts]` — the shared flags (from `src`).
- `[src/args.rs:usage]` — the help text (from `src`).
- `[src/args.rs:parse_age]` — `30m` / `2h` / `7d` into seconds (from `src`).
- `[src/render.rs:render_result]`, `[src/render.rs:render_status]` — the human
  forms (from `src`).
- `[src/render.rs:render_result_json]`, `[src/render.rs:render_status_json]` —
  the `rgy.result.v1` and `rgy.status.v1` forms (from `src`).
- `[src/render.rs:to_json_string]` — the JSON writer (from `src`).

## Invariants

- `[src/args.rs:parse]` — a subcommand is recognised **only as the first
  argument**. The query language is made of bare words, and a rule that made
  every word a command would take the language away; so `rgy status` is the
  status command and `rgy --root . status` is a search for the word
  "status" (from `src`).
- `[src/args.rs:clamp_limit]` — the limit is clamped to the protocol's cap, so
  the local route and the daemon route cannot answer the same question
  differently (from `src`).
- `[src/args.rs:parse]` — two retrieval modes at once are refused rather than
  one of them being picked silently (from `src`).
- `[src/render.rs:to_json_string]` — the **escaping rule is the protocol's**
  (`rgy_proto::escape_json_string`), so a path reaches a script the same way
  whichever side wrote it (from `src`).
- `[src/render.rs:render_result]` — a hit whose semantic arm was stale says
  so on its own line: a result whose semantic contribution was dropped must
  not look like one that was not (from `src`).

## Side Effects

- None. The crate opens no file, starts no process and reads no environment.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
