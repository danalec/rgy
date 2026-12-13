# crates/engine/src

## Overview
The library sources of `rgy-engine`: orchestration glue — the keep-warm
window, console output encoding, adapter-view policy resolution, `~` path
expansion, and the TV pack-store grep. The crate root declares `#![no_std]`
with `extern crate alloc`; `tv` is `#[cfg(feature = "std")]`, and the `std`
feature turns on `rgx-core/std` and `rgx-core/tv-runtime`.

## Interface
- `[lib.rs:no_std]` — crate root `#![no_std]` and `extern crate alloc`.
- `[lib.rs:pub mod warm]`, `[lib.rs:pub mod console]`,
  `[lib.rs:pub mod adapter_view]`, `[lib.rs:pub mod paths]`,
  `[lib.rs:pub mod tv]`, `[lib.rs:pub use warm::{keep_warm, warm_stop}]`,
  `[lib.rs:pub fn counted]`.
- `[warm.rs:Window]`, `[warm.rs:State]`, `[warm.rs:keep_warm]`,
  `[warm.rs:warm_stop]` — the warm window and its spinner.
- `[console.rs:Mode]`, `[console.rs:mode_for]`, `[console.rs:init]`,
  `[console.rs:init_with_input]`, `[console.rs:Console]`,
  `[console.rs:stdout]`, `[console.rs:stderr]`, `[console.rs:spell]` — console
  encoding and UTF-8/UTF-16 output.
- `[adapter_view.rs:VIEW_ENV]`, `[adapter_view.rs:UPSTREAM_VIEW_ENV]`,
  `[adapter_view.rs:policy_from]`, `[adapter_view.rs:resolve]`,
  `[adapter_view.rs:apply]`, `[adapter_view.rs:apply_from]` — adapter-view
  policy resolution.
- `[paths.rs:home_dir]`, `[paths.rs:expand_home]`,
  `[paths.rs:expand_home_with]` — `~` expansion.
- `[tv.rs:TvFile]`, `[tv.rs:grep_tv]` — the TV pack-store grep (std).

## Invariants
- `[lib.rs:no_std]` — `no_std` + `alloc`; `extern crate std` is declared only
  behind `#[cfg(feature = "std")]`.
- `[lib.rs:pub fn counted]` — a counted thing in the number's own number: one
  is "1 entry" and more are "3 entries". The words are the caller's (the
  programs that write to a terminal own their prose) and the rule is here,
  so the CLI and the daemon say it the same way. The number is written
  **raw** here, because the CLI's numbers are ripgrep's (rg writes them
  ungrouped, and the command is rg-compatible); the launcher's own counts
  are grouped, and that rule is in the launcher's model
  (`rgy_launcher::counted`), because the model is `no_std` and has no
  dependencies on purpose and this crate is not in its graph.
- `[lib.rs:pub mod tv]` — `tv` is `#[cfg(feature = "std")]`; the keep-warm
  window's arithmetic stays `no_std` while its spinner thread does not.
- `[warm.rs:Window]` — a closed window is `until == 0`, so a search closes it
  with one store.
- `[adapter_view.rs:policy_from]` — rgy's own `RGY_ADAPTER_VIEW` wins over
  rgx's `RGX_ADAPTER_VIEW`; an unknown own value resolves to `Source`, and the
  fallback is not consulted.
- `[console.rs:Mode]` — a redirected stream keeps raw UTF-8 bytes; only a real
  console is switched to UTF-8 / `WriteConsoleW`.
- `[paths.rs:expand_home]` — a leading `~` expands to the home directory on
  every platform and in every shell.

## Side Effects
- `[warm.rs:keep_warm]` — the keep-warm spinner is a `std` thread that waits on
  the window; `[warm.rs:warm_stop]` cancels it.
- `[console.rs:set_diagnostics_file]` — a program with no console has no
  standard error to write to, and a diagnostic written to a handle that is
  not there is a diagnostic that is LOST. The file is APPENDED to and
  shared, not reopened per line, and a failed write is SWALLOWED: a
  daemon whose log went away should keep running, not die on its next
  mistake.
- `[console.rs:put_the_console_away]` — the console is given back only
  when it is the program's OWN: the console host's list of processes says
  whose it is, and a console somebody else is typing in is not this
  program's to take away. The streams are pointed at the null device
  FIRST, so the news the program says once still has somewhere to go.
- `[console.rs:stderr_has_a_reader]` — a console is a reader, a PIPE is a
  reader (something on the other end is collecting it) and a FILE ON A
  DISK is a reader too: nobody is handed a file by accident, so the
  standard error was pointed at it on purpose. An invalid handle and the
  null device are nobody. That is the difference between a daemon started
  by the task scheduler and a daemon whose output is being read. The file
  is what a Windows service's standard error is, and the question left it
  out once: the service was told nobody was reading, its diagnostics were
  moved to a second file, and its own log stayed empty while it ran.
- `[console.rs:init]` — switches the Windows console output code page to
  UTF-8; `[console.rs:Console]` falls back to `WriteConsoleW` with UTF-16.
- `[adapter_view.rs:resolve]`, `[adapter_view.rs:apply]` — read the
  `RGY_ADAPTER_VIEW` / `RGX_ADAPTER_VIEW` environment variables and call
  `rgx_core::set_policy`.
- `[paths.rs:home_dir]` — reads the platform's home directory.
- `[tv.rs:grep_tv]` — searches a TV pack store on disk through
  `rgx_core::tv_runtime::searcher::search_store` and loads the store manifest.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
