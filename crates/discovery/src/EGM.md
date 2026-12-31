# rgy-discovery src — the portable discovery seam

## Overview
The library source of the portable discovery seam: the `[lib.rs:Source]` and
`[lib.rs:Watch]` traits, the shared USN change vocabulary, the DFS
`[walk.rs:Listing]` block type, the portable `[walk.rs:scan]` walk, and the
platform calls for directories, files, paths and Ctrl-C declared by hand.
The CPU is asked here too, by the same hand: which build of rgy it runs.
`[lib.rs:#![no_std]]` makes the crate `no_std` + `alloc`;
`[lib.rs:extern crate std]` is gated behind `#[cfg(feature = "std")]`, and the
walk asks the operating system directly through `[lib.rs:pub mod dir]`, so the
block stream is identical with the feature on or off — the feature only buys
the thread fan-out.

## Interface
- `[lib.rs:Source]` — `fn enumerate(&self) -> Result<Vec<walk::Listing>, String>`; `[lib.rs:Watch]` — `next_batch`, `position`, and `incomplete` (a feed that cannot see the whole tree says so, and comes back from its waits).
- `[lib.rs:ChangeBatch]` — `Events(Vec<UsnRecord>)` / `Rescan`; `[lib.rs:UsnRecord]` — the USN journal tail fields.
- `[lib.rs:USN_REASON_FILE_CREATE]`, `[lib.rs:USN_REASON_PATH_RELEVANT]`, `[lib.rs:FILE_ATTRIBUTE_REPARSE_POINT]`, `[lib.rs:FILE_ATTRIBUTE_DIRECTORY]` — shared constants.
- `[lib.rs:PortableSource]` — `root`, `threads`, `options`, `DEFAULT_THREADS`, `new`, `with_options`, `enumerate_cancellable`; `[lib.rs:impl Source for PortableSource]`.
- `[lib.rs:pub mod dir]`, `[lib.rs:pub mod file]`, `[lib.rs:pub mod ignore]`, `[lib.rs:pub mod interrupt]`, `[lib.rs:pub mod path]`, `[lib.rs:pub mod cpu]`, `[lib.rs:pub mod walk]`.
- `[ignore.rs:ExclusionProfile]`, `[ignore.rs:WalkOptions]`, `[ignore.rs:GitignoreMatcher]`, `[ignore.rs:IgnoreScope]` — `#![no_std]` directory-profile and hierarchical `.gitignore` filters.
- `[cpu.rs:pub enum Tier]` — `Portable`, `Avx2`, `Znver4`, with `name` (the word `searchctl --cpu` prints and the folder the tuned binaries live in), `parse` and `ALL`; `[cpu.rs:pub struct Cpu]` — what the CPU said about itself: `authentic_amd`, `family`, `v3`, `zen_avx512`; `[cpu.rs:pub fn decide]` — the rule on that; `[cpu.rs:pub fn tier]` — the probe and the rule together, the build this machine runs.
- `[walk.rs:Listing]`, `[walk.rs:RawEnt]`, `[walk.rs:NONE]`, `[walk.rs:KIND_FILE]`, `[walk.rs:KIND_DIR]`, `[walk.rs:KIND_LINK]`, `[walk.rs:FLAG_HIDDEN]`, `[walk.rs:FLAG_MOUNT]` — the DFS block vocabulary.
- `[walk.rs:scan]`, `[walk.rs:scan_with]`, `[walk.rs:scan_with_options]`, `[walk.rs:scan_sequential]`, `[walk.rs:scan_sequential_with]`, `[walk.rs:list_one]` — walk entry points.
- `[walk.rs:Cancel]`, `[walk.rs:Cancelled]`, `[walk.rs:Progress]`, `[walk.rs:SKIP]`, `[walk.rs:blocked]`, `[walk.rs:is_slow_or_remote_fstype]`, `[walk.rs:parse_linux_mount_fstype]`, `[walk.rs:detect_slow_fs]` — cancellation, progress, skip filter, and slow/remote mount detection (`9p`/`drvfs`/`virtiofs`/NFS/CIFS/FUSE).
- `[dir.rs:DirList]`, `[dir.rs:Stat]`, `[dir.rs:list_dir]`, `[dir.rs:list_dir_cancellable]`, `[dir.rs:stat]` — the directory reader (with cooperative mid-directory cancellation).
- `[file.rs:read_file]`, `[file.rs:write_file]`, `[file.rs:canonicalize]` — the file layer.
- `[path.rs:join]`, `[path.rs:cstring]`, `[path.rs:as_c_ptr]` — byte-path helpers; `[path.rs:win_text]`, `[path.rs:win_wide]`, `[path.rs:win_verbatim]` — Windows spelling helpers behind `#[cfg(windows)]` / `#[cfg(any(windows, test))]`.
- `[interrupt.rs:cancel_on_interrupt]`, `[interrupt.rs:line]`, `[interrupt.rs:TRIPPED]`, `[interrupt.rs:restore]`, `[interrupt.rs:armed]` — cooperative Ctrl-C stop, and the handler given back when the scan is over.

## Invariants
- `[lib.rs:#![no_std]]` — `no_std` + `alloc`; `[lib.rs:extern crate std]` appears only under `#[cfg(feature = "std")]`.
- `[lib.rs:UsnRecord]` — the USN change vocabulary lives in the seam, not in a platform backend, so `name-core` can apply live updates without depending on a backend.
- `[dir.rs:Win32FindDataW]` — `[dir.rs:const _]` asserts `core::mem::size_of::<Win32FindDataW>() == 592`, including `[dir.rs:c_alternate_file_name]` (`[u16; 14]`); a struct the platform writes must be declared whole, and `[dir.rs:const _]` also asserts the unix `PlatformStat`/`PlatformDirent` sizes and offsets.
- `[dir.rs:list_dir]` — reader promises: `.` and `..` never listed, a link's metadata is read without following it, a refused read is `None` (not an empty listing), and the order is the platform's.
- `[walk.rs:NONE]` — `u32::MAX` is the "no child listing" sentinel; `[walk.rs:scan_sequential]` is the correctness oracle every backend is compared against.
- `[path.rs:join]` — `/` is the only separator and a path is bytes; `[interrupt.rs:cancel_on_interrupt]` — a cut-short scan returns `[walk.rs:Cancelled]` and the caller writes no index.
- `[walk.rs:SKIP]` — a global `OnceCell` skip set consulted by `[walk.rs:blocked]`.
- `[cpu.rs:pub fn decide]` — the rule the source builds already use (`rgy-search-git` on the AUR, `rgy-git` on Scoop): an AMD CPU of family 0x19 or later with the AVX-512 set Zen 4 carries runs `Znver4`; any CPU with the x86-64-v3 set runs `Avx2`; everything else runs `Portable`. All three facts or none: an Intel CPU with AVX-512 runs `Avx2`, and so does an AMD of the family without the whole set. The generic AVX-512 build is never chosen (measured 2026-11-28: no more over the AVX-2 build than the noise of the measurement).
- `[cpu.rs:probe]` — CPUID for the feature bits and XGETBV for the register state the OS saves, written by hand because `std::arch::is_x86_feature_detected!` lives in `std` and the crate is `no_std`. A feature bit alone is not a permission: `v3` requires `XCR0[2:1]`, `zen_avx512` requires `XCR0[7:5]` on top of it. The probe and the rule are apart, so the rule is tested on CPUs that are not on this desk and the probe against the standard library's, on the machine the test runs on (`[cpu.rs:std_tests]`, which stands down without the `std` feature).

- `[lib.rs:incomplete]` — `false` unless a feed says otherwise; a feed that answers `true` must come back from `next_batch` on its own, because the caller re-lists the tree on a clock between its answers.
- `[interrupt.rs:restore]` — the Ctrl-C handler is the scan's and not the process's. Measured 2026-12-26: a `searchd` that kept it stayed up under Ctrl-C once it served (its caught-signal mask carried `0x2`); `[interrupt.rs:armed]` says whether it is in place, and `[interrupt.rs:install]` arms it again for the next scan that asks.
## Side Effects
- `[dir.rs:openat]`, `[dir.rs:fdopendir]`, `[dir.rs:readdir]`, `[dir.rs:closedir]`, `[dir.rs:close]`, `[dir.rs:fstatat]` — unix directory/stat calls; `[dir.rs:FindFirstFileW]`, `[dir.rs:FindNextFileW]`, `[dir.rs:FindClose]`, `[dir.rs:CreateFileW]` — Windows calls; all declared by hand in `[dir.rs:unsafe extern "C"]` / `[dir.rs:unsafe extern "system"]`.
- `[file.rs:open]`, `[file.rs:read]`, `[file.rs:write]`, `[file.rs:close]`, `[file.rs:realpath]`, `[file.rs:CreateFileW]` — file read/write/path-resolution calls declared by hand; `[file.rs:write_file]` performs a disk write.
- `[interrupt.rs:signal]` (unix) / `[interrupt.rs:SetConsoleCtrlHandler]` (windows) — installs a process-global Ctrl-C handler via `[interrupt.rs:install]`.
- `[walk.rs:scan]` — reads the filesystem through `[walk.rs:crate::dir]`; with `std`, `[walk.rs:walk_parallel]` fans directory reads across `rgy-par` threads, checks `[walk.rs:Cancel]` mid-level, and flushes monotonic intra-level `[walk.rs:Progress]` via `[walk.rs:WorkerProgress]` (`PROGRESS_BATCH_DIRS`, `PROGRESS_BATCH_ENTRIES`, and `PROGRESS_TICK` under `std`).
- `[cpu.rs:probe]` — reads the CPU's own registers (CPUID, XGETBV) and nothing else: no memory, no file, no call into the OS.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
