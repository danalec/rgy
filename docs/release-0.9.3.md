<!-- The release page, in the repository.

     `<!-- assets: ... -->` names the files the release carries.
     `<!-- platform -->` is where each publisher puts its platform history note. -->

Whole-filesystem name search and content search in one stack — a daemon, a CLI
and a launcher, native underneath and no_std above it.

**Which file?** — asked over the whole filesystem, then **what is inside it?**
in the same query:

```sh
searchctl --root ~ "invoice ext:pdf"
searchctl --root ~ "invoice grep:tesla"
```

## What is new in 0.9.3

This release eliminates the Windows `searchd` CPU spikes caused by
`ReadDirectoryChangesW` buffer-overflow rescan storms, cuts rescan overhead
across all platforms, and adds full observability for live-feed fallbacks and
rescan triggers:

- **Pre-armed double-buffered `OVERLAPPED` `ReadDirectoryChangesW` (1 MiB) with
  SMB fallback.** Replaces the synchronous 64 KiB receive buffer in
  `rgy-discovery-windows` with two pre-armed `OVERLAPPED` `1 MiB` slots so the
  kernel buffer stays drained while events are processed. Shares that reject
  buffers over 64 KiB (`ERROR_INVALID_PARAMETER`, error 87) transparently fall
  back once to 64 KiB and emit a diagnostic notice instead of triggering a
  `Rescan` loop. Pending I/O is cancelled safely with `CancelIoEx` and
  `GetOverlappedResult(..., true)` on drop.
- **Decoupled watch reader & coalesced rescan scheduling in `searchd`.**
  Splits `searchd-watch-reader` (opening and draining the feed on its own
  thread) from the `searchd-watch` applier thread, coalesces consecutive
  overflows (`RESCAN_DEBOUNCE = 2s`, `RESCAN_MAX_DELAY = 5s`,
  `RESCAN_COOLDOWN = 5s`), caps queued incremental events at `16,384` before
  upgrading to a coalesced rescan, discards stale incremental events while a
  rescan is pending, and logs the rescan reason, coalesced overflow count,
  folders listed/skipped, and elapsed milliseconds.
- **Reduced notification noise & `WalkOptions` propagation into `Live`.**
  Narrows `NOTIFY_FILTER` to `FILE_NOTIFY_CHANGE_FILE_NAME |
  FILE_NOTIFY_CHANGE_DIR_NAME` (avoiding write-storm floods from browser caches,
  logs, and SQLite), maps `FILE_ACTION_*` codes to `USN_REASON_*`, and wires
  `WalkOptions` (`is_excluded_rel`, `list_one_with_scope`,
  `scan_subtree_with_options`, and `add_new` fallback) into `Live` so excluded
  events are dropped before disk I/O and rescans never re-add ignored folders.
- **Lower rescan cost & background worker priority on Windows.** Skips dead
  base entries and excluded folders in `folders_of`, replaces the per-folder
  `HashMap` in `Live::fetch` with an `O(log N)` binary search (`child_is_dir`),
  skips `over.range` when the overlay is empty, and wraps Windows `list_all()`
  workers in RAII `BackgroundGuard` (`THREAD_MODE_BACKGROUND_BEGIN` /
  `THREAD_MODE_BACKGROUND_END`) via `rgy_par::each_owned`.
- **Feed fallback & rescan diagnostics.** Adds `Watch::take_rescan_reason` and
  `Watch::take_notice`; `UsnWatch` reports journal wrap/recreation and
  `open_watch` logs the exact Win32/UTF-8 reason when falling back from USN to
  `ReadDirectoryChangesW` or when opening the directory watch fails.

## The archives

- `rgy-v0.9.3-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.9.3-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.9.3-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.9.3-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.9.3-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.9.3-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.9.3-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.9.3-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.9.3-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.9.3-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.9.3-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.9.3-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.9.3-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.9.3-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers (`rgy-0.9.3-x86_64-setup.exe`,
`rgy-0.9.3-aarch64-setup.exe`, `rgy-0.9.3-x86_64.msi`, and
`rgy-0.9.3-aarch64.msi`) from the Windows archives.

AGPL-3.0-only or Commercial — the canonical text is `LICENSE` at the root, with
commercial terms in `LICENSE-COMMERCIAL`, the detailed map in `COPYING`, and
third-party notices in `NOTICE`.

<!-- assets: rgy-v0.9.3-x86_64-windows.zip rgy-v0.9.3-avx2-windows.zip rgy-v0.9.3-znver4-windows.zip rgy-v0.9.3-avx512-windows.zip rgy-v0.9.3-aarch64-windows.zip rgy-v0.9.3-x86_64-linux.tar.gz rgy-v0.9.3-avx2-linux.tar.gz rgy-v0.9.3-znver4-linux.tar.gz rgy-v0.9.3-avx512-linux.tar.gz rgy-v0.9.3-x86_64-linux-musl.tar.gz rgy-v0.9.3-aarch64-linux.tar.gz rgy-v0.9.3-x86_64-freebsd.tar.gz rgy-v0.9.3-aarch64-apple-darwin.tar.gz rgy-v0.9.3-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
