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

## What is new in 0.9.4

This release fixes MCP hangs on large or slow filesystems (including WSL2 `9p`
mounts under `/mnt/*`), adds end-to-end cancellation and concurrent stdio
dispatch, and introduces early directory-pruning exclusions and shared cache
reuse:

- **Cooperative `Cancel` propagation through directory walks.** Adds
  `list_dir_cancellable` in `rgy-discovery` (polling `Cancel` before open and
  every 64 entries in `readdir` / `FindNextFileW`), `scan_with` and
  `LinuxSource::enumerate_cancellable` in `rgy-discovery-linux`, and
  `AnySource::enumerate_with_cancel` in `rgy-discovery-dispatch`.
- **Walk watchdog with immediate partial timeout results.** Runs MCP directory
  walks inside a bounded worker thread pool (`MAX_ACTIVE_WALK_WORKERS = 16`)
  using a `Condvar` watchdog that wakes immediately on completion, deadline, or
  `notifications/cancelled` — even when a syscall is stalled in kernel D-state
  (e.g. WSL2 `p9_client_rpc`). Timeouts return `"timedOut": true`,
  `"partial": true`, `"lastDir"`, and any files already discovered.
- **Slow/remote filesystem (`9p` / `drvfs` / `virtiofs` / NFS / CIFS / FUSE)
  throttling & diagnostics.** Adds `is_slow_or_remote_fstype`,
  `parse_linux_mount_fstype`, and `detect_slow_fs` over `/proc/self/mountinfo`.
  On slow mounts, MCP throttles walk and prefetch fan-out to 1 thread, enforces
  a tighter per-directory fan-out guard (`5,000` entries), and emits an explicit
  `"slowFs"` warning suggesting narrower paths, `exclude`, or `tv_store`.
- **Decoupled stdio reader & concurrent MCP worker pool.** Moves `stdin` frame
  reading to a dedicated thread so `initialize`, `ping`, `rgy_policy`, and
  `notifications/cancelled` are handled immediately without blocking behind
  in-flight tool calls. Tool/resource/prompt requests run on a 4-worker pool
  with serialized `stdout` and a dedicated `RetrievalActor` thread for
  non-`Send` retrieval sessions.
- **Shared `files_cache` with ancestor subtree reuse & early filtering.**
  Shares `FilesLruCache` across `rgy_files`, `rgx_grep`, and `rgx_multi_search`
  with subtree reuse and tracked directory-`mtime` invalidation. Adds
  `walk_confined_files_direct` and `walk_listings_fast` (`d_type`-first) to
  push `exclude`, `.gitignore`, `profile`, `ext`, `glob`, and `cap` directly
  into the walk.
- **`exclude` / `exclude_globs` & huge-directory fan-out guard.** Exposes
  `exclude` and `exclude_globs` on `rgx_grep`, `rgx_multi_search`, and
  `rgy_files` (normalizing `dir/**` to `dir/` for pre-open directory pruning)
  and skips the remainder of oversized shard directories (`50,000` entries on
  fast filesystems, `5,000` on slow mounts) with a warning.

## The archives

- `rgy-v0.9.4-x86_64-windows.zip` — x86_64 Windows: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.9.4-avx2-windows.zip` — for a CPU with AVX2, on its own.
- `rgy-v0.9.4-znver4-windows.zip` — for a Zen 4 CPU (AVX-512), on its own.
- `rgy-v0.9.4-avx512-windows.zip` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.9.4-aarch64-windows.zip` — Windows on arm64.
- `rgy-v0.9.4-x86_64-linux.tar.gz` — glibc 2.31 or newer: the portable build at the root, and the AVX2 and Zen 4 builds beside it.
- `rgy-v0.9.4-avx2-linux.tar.gz` — for a CPU with AVX2, on its own.
- `rgy-v0.9.4-znver4-linux.tar.gz` — for a Zen 4 CPU (AVX-512).
- `rgy-v0.9.4-avx512-linux.tar.gz` — generic AVX-512 (x86-64-v4), for any AVX-512 CPU.
- `rgy-v0.9.4-x86_64-linux-musl.tar.gz` — statically linked.
- `rgy-v0.9.4-aarch64-linux.tar.gz` — Linux on arm64.
- `rgy-v0.9.4-x86_64-freebsd.tar.gz` — FreeBSD 15.
- `rgy-v0.9.4-aarch64-apple-darwin.tar.gz` — macOS on Apple silicon.
- `rgy-v0.9.4-x86_64-apple-darwin.tar.gz` — macOS on Intel.
- `SHA256SUMS` — the digest of each archive.

All fourteen archives are built and smoked on the runner that has their
platform, and one combined `SHA256SUMS` names every one of them. A separate CI
job builds the Windows installers (`rgy-0.9.4-x86_64-setup.exe`,
`rgy-0.9.4-aarch64-setup.exe`, `rgy-0.9.4-x86_64.msi`, and
`rgy-0.9.4-aarch64.msi`) from the Windows archives.

AGPL-3.0-only or Commercial — the canonical text is `LICENSE` at the root, with
commercial terms in `LICENSE-COMMERCIAL`, the detailed map in `COPYING`, and
third-party notices in `NOTICE`.

<!-- assets: rgy-v0.9.4-x86_64-windows.zip rgy-v0.9.4-avx2-windows.zip rgy-v0.9.4-znver4-windows.zip rgy-v0.9.4-avx512-windows.zip rgy-v0.9.4-aarch64-windows.zip rgy-v0.9.4-x86_64-linux.tar.gz rgy-v0.9.4-avx2-linux.tar.gz rgy-v0.9.4-znver4-linux.tar.gz rgy-v0.9.4-avx512-linux.tar.gz rgy-v0.9.4-x86_64-linux-musl.tar.gz rgy-v0.9.4-aarch64-linux.tar.gz rgy-v0.9.4-x86_64-freebsd.tar.gz rgy-v0.9.4-aarch64-apple-darwin.tar.gz rgy-v0.9.4-x86_64-apple-darwin.tar.gz SHA256SUMS -->
<!-- platform -->
