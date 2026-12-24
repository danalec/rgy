# packaging/linux/completions

## Overview

Shell tab-completion definitions for `rgy`, `searchctl`, `rgxy`, and
`rgy-autostart` across bash, zsh, and fish.

## Interface
- `rgy.bash` — bash completion functions (`_rgy_complete`, `_rgxy_complete`, `_rgy_autostart_complete`).
- `_rgy` — zsh `#compdef` completion.
- `rgy.fish` — fish completion rules.

## Invariants
- Completion flags stay aligned with the CLI flags documented in `packaging/linux/man/*.1`.

## Side Effects
- None; read-only completion definitions sourced by the user's shell.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
- Syntax check: `bash -n packaging/linux/completions/rgy.bash`.
