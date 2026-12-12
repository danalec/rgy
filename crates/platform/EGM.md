# crates/platform

## Overview

`rgy-platform` — the adapters that turn the operating system into the
traits `rgy-core` declares. The crate owns every call that touches the
machine — the filesystem, the change sources, the clock, the identifiers
and the mapped region — and owns no algorithm and no byte layout.

The core owns the algorithms; this crate owns the machine. The seam is
narrow on purpose: a filesystem, a change source, a clock, an id
generator and a mapped region, and nothing else.

The `std` feature is **on** by default and off with `--no-default-features`.
With it on, the adapters answer with the real operating system. With it
off, the crate is `core` plus `alloc`: the calls the platform itself
offers are declared by hand and still work (`clock_gettime`,
`QueryPerformanceCounter`, `/dev/urandom`, `BCryptGenRandom`), and the
calls that need a standard library are refused with a message that says
the refusal is the *build's* and not the platform's.

## Subdirectories & Boundaries

- [src](./src/EGM.md) — the library source: the crate root, the adapters
  and the index-directory resolver.

## Interface

- `[Cargo.toml:package.name]` — `rgy-platform`, edition 2024, `std` on by
  default.
- `[Cargo.toml:dependencies]` — `rgy-core` and `rgy-discovery`, both path
  dependencies with `default-features = false`. **No external crate is
  linked**: every platform call is declared by hand.
- `[src/lib.rs:pub mod adapters]` — the adapters, one module per seam.
- `[src/lib.rs:pub mod cache]` — the index-directory resolver; it needs
  the environment, so it exists only in a build with `std`.
- `[src/lib.rs:#![cfg_attr(not(feature = "std"), no_std)]]` — the crate is
  `no_std` without the feature.

## Invariants

- `[Cargo.toml:dependencies]` — the library tree links no external crate.
  A platform call is *declared* (`extern "C"` blocks with the platform's
  own types), never brought in from a crate.
- `[src/adapters/fs.rs:stat_of]` — a stat carries the **identity**: the
  volume serial number and the MFT file reference number on Windows, the
  device and the inode on POSIX. A file that cannot be described by its
  identity cannot be recognised as the same file after a restart.
- `[src/adapters/fs.rs:read_at]` — the bytes go into a **caller-owned**
  buffer, a short read is allowed, and `0` is the end of the file.
- `[src/adapters/fs.rs:MappedRegion]` — a platform type. It appears in no
  core signature: the core's zero-copy fast path is the closure
  `rgy_core::traits::with_bytes`, and a core signature that named a
  mapping would name an operating system's memory model.
- `[src/adapters/fs.rs:to_path]` — the spelling of a path is the
  discovery seam's (`rgy-discovery`), not a second one: a path that means
  one thing in the walk and another in the reader is an index that
  answers for files that are not there.
- `[src/adapters/watch.rs:PollingSource]` — the **correctness floor**.
  Every other source is an optimisation over it, and each change is
  reported **once**: the state moves with the event.
- `[src/adapters/watch.rs:signature_of]` — the decision key is the
  metadata signature of the design (§6.3): the size, the times, the mode
  and the identity.
- `[src/adapters/watch.rs:event_from_usn]` — the reason bits are the
  record's own `u32` field and the USN is a `u64`; reading the flags out
  of the USN reads as "every record is a modification".
- `[src/adapters/ids.rs:file_id_of]` — the file id is a deterministic hash
  of the file's identity, so the same file carries the same id across
  runs. A counter would not do.
- `[src/adapters/ids.rs:random_bytes]` — the nonce comes from the
  operating system's entropy source and **never** from a counter.
- `[src/adapters/clock.rs:SystemClock]` — the monotonic reading is a
  *duration* from the base instant and never goes backwards; the wall
  reading is for display only and never decides what is fresh.
- `[src/cache.rs:index_base_dir_from]` — the index directory speaks the
  same vocabulary as `crates/name-core/src/persist.rs`: `RGY_INDEX_DIR`,
  then the platform's cache directory, then the temporary directory. The
  two must agree, or the next generation's manifest lands beside the old
  index instead of with it.

## Side Effects

- `[src/adapters/fs.rs:stat_of]` — on Windows, `CreateFileW` and
  `GetFileInformationByHandle` are called to read a file's identity (the
  standard library's `volume_serial_number` and `file_index` are still
  behind an unstable feature); on POSIX, one `stat`.
- `[src/adapters/fs.rs:read_at]`, `[src/adapters/fs.rs:stream_range_of]` —
  the file is opened, seeked and read. A range is read in 64 KiB chunks
  and handed to the sink; the sink refuses, the read stops.
- `[src/adapters/fs.rs:MappedRegion::map]` — the whole file is read into
  memory, through the discovery seam's file layer. The mapping itself is
  the caller's: the crate links no external crate, and the tree's own
  `memmap2` lives in a crate this one does not depend on.
- `[src/adapters/ids.rs:entropy]` — `/dev/urandom` is opened and read
  (unix); `BCryptGenRandom` is called (Windows).
- `[src/adapters/clock.rs:imp]` — `clock_gettime(2)` (unix),
  `QueryPerformanceCounter` and `GetSystemTimeAsFileTime` (Windows).
- `[src/adapters/watch.rs:inotify_sys]` — `inotify_init1`,
  `inotify_add_watch` and `read` (Linux).
- `[src/adapters/watch.rs:PollingSource::walk]` — the tree is walked
  through the discovery seam's directory reader and every file under it
  is stat-ed on every poll. On Windows that is one handle per file, which
  is the price of the identity.
- `[src/cache.rs:index_base_dir]` — the environment is read
  (`RGY_INDEX_DIR`, `XDG_CACHE_HOME`, `HOME`, `USERPROFILE`,
  `LOCALAPPDATA`). Nothing is written.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
