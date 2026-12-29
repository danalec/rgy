# crates/platform/src

## Overview

The library source of `rgy-platform`: the crate root, the adapters and
the index-directory resolver.

The crate root is `#![cfg_attr(not(feature = "std"), no_std)]` with
`extern crate alloc`, and `extern crate std` under the `std` feature.
Without the feature the crate is `core` plus `alloc`: the adapters that
need a standard library answer with a refusal, and the ones the platform
offers directly keep working.

The `cache` module exists only in a build with `std`: it reads the
environment, and there is no environment without a standard library.

## Subdirectories & Boundaries

- [adapters](./adapters/EGM.md) — the adapters: the filesystem, the change
  sources, the clock, the identifiers and the error type they share.

## Interface

- `[lib.rs:pub mod adapters]` — the adapters.
- `[lib.rs:pub mod cache]` — the index-directory resolver.
- `[lib.rs:extern crate alloc]` — the allocation the crate needs.
- `[cache.rs:index_dir]` — the directory the index files live in.
- `[cache.rs:index_base_dir]` — the directory it sits in.
- `[cache.rs:index_base_dir_from]` — the same, given the environment.
- `[cache.rs:cache_dir]` — the platform's cache directory.
- `[cache.rs:cache_dir_from]` — the same, given the environment.
- `[cache.rs:INDEX_DIR_ENV]`, `[cache.rs:INDEX_SUBDIR]` — the override's
  name (`RGY_INDEX_DIR`) and the folder under the base directory (`rgy`).

## Invariants

- `[lib.rs:#![cfg_attr(not(feature = "std"), no_std)]]` — the crate
  compiles with `--no-default-features` as well as with it on; the two
  builds answer the same questions, and the ones they cannot answer are
  refused rather than faked.
- `[cache.rs:index_base_dir_from]` — the rules are tried in one order:
  the override, the platform's cache directory, the temporary directory.
  The temporary directory is the **last** resort: it is shared by every
  user on the host, and a file there is a file somebody else can replace.
- `[cache.rs:cache_dir_from]` — an **empty** environment variable is not a
  directory. `XDG_CACHE_HOME=` in a shell profile is a way of saying
  "unset", not a way of pointing the cache at the current folder.
- `[cache.rs:non_empty]` — neither is one that is not absolute, and for the
  override too: a relative folder resolves against whatever folder the
  process was started in, and the XDG base directory specification says
  such a value is invalid and is to be ignored. Measured on Linux on
  2026-12-26 in `searchctl`, which had a fourth copy of the rule: with an
  empty `XDG_CACHE_HOME` it created `a/rgy/seg` and `a/rgy/gen`, and
  `key init` wrote the index key's salt to `c/rgy/key.salt` — the key the
  index opens with depended on the folder the command ran from. The rule
  is the same closure in `rgy-proto`'s `endpoint.rs` and `rgy-name-core`'s
  `persist.rs`.
- `[cache.rs:index_dir]` — the index files live in `rgy` under the base
  directory, which is where `crates/name-core/src/persist.rs` puts them.
  The two resolvers must agree, or the next generation's manifest lands
  beside the old index instead of with it.

## Side Effects

- `[cache.rs:index_base_dir]` — the environment is read; nothing is
  written and no directory is created. Creating it is the caller's.
- `[adapters/listener.rs:bind_socket]`, `[adapters/listener.rs:accept_pipe]`,
  `[adapters/listener.rs:pipe_instance]`, `[adapters/listener.rs:pipe_connect]`
  — the listener a local daemon answers on, and the ONLY place in the
  tree that writes the platform's socket calls: the name daemon and the
  retrieval daemon share them instead of each carrying a copy of the same
  FFI, which is the house's rule that a platform call is written by hand,
  in the seam, once. The socket's mode is set AFTER the bind, where the
  socket exists to be set (a socket another local user can connect to is
  a daemon that answers somebody else's questions), and a mode that could
  not be set is said out loud and is not fatal. The pipe takes the pipe's
  NAME: the `\\.\pipe\` prefix is the platform's, and a caller that
  passed the whole path would have it prefixed twice.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
