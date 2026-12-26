# crates/platform/src/adapters

## Overview

The adapters that turn the operating system into the traits `rgy-core`
declares — one module per seam:

* `fs` — the filesystem, over `FileSystem` and `ChunkReader`, and the
  mapped region;
* `watch` — the change sources, over `ChangeSource`;
* `clock` — the clock, over `Clock`;
* `ids` — the identifiers, over `IdGenerator`;
* `text` — the plain-text reader, over `Extractor`;
* `error` — the one error type they all report.

Every platform call is **declared by hand** — `extern "C"` blocks with the
platform's own types — and the error code is read where the call is. The
crate links no external crate, and the path spelling belongs to
`rgy-discovery`, which already owns it.

## Interface

- `[error.rs:PlatformError]` — the one error: a message, `Display`, and
  `std::error::Error` when the build has `std`. The adapters' signatures
  are the same in every build.
- `[error.rs:PlatformError::unsupported]` — the refusal of a call this
  build cannot make.
- `[fs.rs:SystemFs]` — the filesystem; `impl FileSystem for SystemFs` and
  `impl ChunkReader for SystemFs`.
- `[fs.rs:stat_of]` — what the platform knows about a path, with the
  identity fields.
- `[fs.rs:to_path]` — the bytes of a path, as the operating system spells
  it.
- `[fs.rs:MappedRegion]` — a region of a file handed out as bytes:
  `from_bytes`, `map`, `as_slice`, `len`, `is_empty`, `with_sink`.
- `[watch.rs:PollingSource]` — the correctness floor: `new`, `root`,
  `with_walk_options`, `with_skip_os_dirs`, `with_skip_binary_exts`,
  `with_max_file_bytes`, `with_excluded_path`, `walk_paths_batched`, `prime`,
  `needs_rescan`, `checkpoint`, `restore`.
- `[watch.rs:is_os_dir]`, `[watch.rs:is_os_swap_file]`,
  `[watch.rs:is_unindexable_binary_ext]` — OS/system/toolchain/dot-directory,
  swap-file, non-regular entry (`KIND_FILE` check), empty/oversized-file,
  and unindexable binary/media/model/archive extension skips enabled on
  drive/filesystem root syncs.
- `[watch.rs:InotifySource]` — the Linux event source: `new`, `root`,
  `needs_rescan`.
- `[watch.rs:FseventsSource]` — the macOS stub: `new`, `root`,
  `needs_rescan`.
- `[watch.rs:UsnSource]` — the Windows stub: `new`, `root`,
  `needs_rescan`.
- `[watch.rs:event_from_usn]`, `[watch.rs:event_from_usn_at]`,
  `[watch.rs:event_from_usn_in]` — the conversion from a
  `rgy_discovery::UsnRecord` to a `rgy_core::traits::ChangeEvent`.
- `[watch.rs:signature_of]` — the metadata signature of a file.
- `[clock.rs:SystemClock]` — the clock: `new`, `monotonic_ns`, `wall_ns`.
- `[ids.rs:DeterministicIds]` — the id generator: `file_id`,
  `next_nonce`.
- `[ids.rs:file_id_of]` — the deterministic id of a file.
- `[keys.rs:KeyStore]`, `[keys.rs:KeyStore::create_with_a_keyring]`,
  `[keys.rs:KeyStore::create_with_a_passphrase]`,
  `[keys.rs:KeyStore::key]`, `[keys.rs:KeyStore::strategy]`,
  `[keys.rs:Strategy]` — the index's key material: the operating system's
  protected key, or the salt and the iteration count the key is derived
  from.
- `[keyring.rs:protect]`, `[keyring.rs:unprotect]`,
  `[keyring.rs:has_a_keyring]` — the operating system's own keyring.
- `[socket.rs:serve_bundles]`, `[socket.rs:fetch_bundle]`,
  `[socket.rs:default_address]`, `[socket.rs:MAX_BUNDLE]` — the socket the
  peers talk over.
- `[ids.rs:random_bytes]` — bytes from the operating system's entropy
  source.
- `[text.rs:TextExtractor]` — the plain-text reader: `looks_like_text`,
  `supports`, `extract`.

## Invariants

- `[keyring.rs:protect]` — the key is protected by the OPERATING SYSTEM,
  under the user's own credentials, and the file on disk is a blob that is
  useless to anybody else. The route never prompts
  (`CRYPTPROTECT_UI_FORBIDDEN`): the design's promise is "never elevated,
  never asks", and a keyring that opened a dialog would break it in the
  middle of a login.
- `[keyring.rs:protect]` (Linux) — the secret goes into the KERNEL's
  keyring, under the user's own keyring, and what is written to disk is
  the key's id: four bytes that mean nothing outside the kernel. The
  syscall's numbers are the architecture's and they were MEASURED (the
  `libc` crate's table on the CachyOS box, 2026-11-11: `keyctl` 250 and
  `add_key` 248 on x86_64, 219 and 217 on the generic ones), and the
  keyctl's operation numbers are the kernel's own (`linux/keyctl.h`).
- `[keyring.rs:linux::store]` (Linux) — the key's permissions are set
  AFTER the key exists, because the kernel's default is not enough for a
  key another process has to open: MEASURED on the CachyOS box on
  2026-11-11, a key added with the default came back with the permission
  word `3f010000` — the possessor's bits and the user's view only — so
  the creating process could read it and no other process could. The
  daemon is another process, so the key is given the user's own bits and
  the group's and the others' bits are left empty (`3f3f0000` after the
  set, MEASURED).
- `[keyring.rs:linux::store]` (Linux) — the key is BORN in the session's
  keyring and LINKED into the user's keyring, which is its home; it stays
  linked in both. Only a process that POSSESSES a key may set the key's
  permissions, and a process possesses the keys its thread, process and
  session keyrings reach: MEASURED on the hosted Ubuntu runners on
  2026-12-07 (x86_64 and arm64 alike), a job's session keyring does not
  reach the user's keyring, so a key added straight into the user's
  keyring came back with `3f010000` and the setperm was refused with
  EACCES. In the session's keyring the key is possessed by the very
  processes that made it, and the user's keyring is what outlives the
  session.
- `[keyring.rs:linux::store]` (Linux) — a key the user's keyring already
  holds under the product's description is replaced where it is when it
  carries the product's word, because its id is what every other process
  holds; a key under that description with any other word is not the
  product's, and the product's key is made over it. Two processes of one
  session converge on one id, because `add_key` into the session's
  keyring replaces the key it already holds: MEASURED on the hosted
  runners on 2026-12-07, two keys linked into the user's keyring under
  one description do not converge — the second displaces the first,
  which is gone.
- `[keyring.rs:linux::take]` (Linux) — a key the group or the others may
  read is refused, and a process that does not possess the key reads it
  by its id through the key's user bits.
- `[keyring.rs:unprotect]` — a blob that was changed does not open, and
  bytes that are not a blob do not open.
- `[keys.rs:KeyStore::key]` — the passphrase is asked for ONLY on the
  passphrase route. The keyring route needs the login, not a secret, and
  asking for a passphrase the reader does not have would be asking for
  the wrong thing.
- `[keys.rs:KeyStore::key]` — the passphrase is never written down, and
  neither is the key: the file holds the platform's blob or the salt.
- `[socket.rs:serve_bundles]` — the module is DUMB on purpose: it moves
  bytes and it does not decide whether they may be moved. The consent
  belongs to the command that calls it, and the SECRET belongs to the
  bundle, which is sealed before it is sent and opened after it arrives.
  A peer without the secret gets a blob it cannot open, and the plaintext
  never leaves the machine that has it.
- `[socket.rs:serve_bundles]` — the bundle is built AGAIN for each peer, so
  a peer that arrives after the index has moved on gets the index as it is
  now. A snapshot that goes stale quietly is worse than no service.
- `[socket.rs:read_bundle]` — the length is CAPED, so a peer that claims a
  size the reader cannot hold is refused before anything is allocated for
  it.
- `[socket.rs:default_address]` — the loopback address. A peer that
  answers on every interface answers to the whole network, and the
  consent says "LAN" without saying "the internet".
## Invariants

- `[fs.rs:stat_of]` — the identity is filled: the volume serial number
  and the MFT file reference number on Windows, `st_dev` and `st_ino` on
  POSIX. On Windows the reading is one handle
  (`CreateFileW` + `GetFileInformationByHandle`), because the standard
  library's `volume_serial_number` and `file_index` are still behind an
  unstable feature.
- `[fs.rs:read_at]` — the bytes go into a caller-owned buffer; a short
  read is allowed and `0` is the end of the file.
- `[fs.rs:stream_range_of]` — the range is streamed in chunks and the
  sink's refusal stops the read.
- `[fs.rs:MappedRegion]` — a platform type; it appears in no core
  signature. The mapping itself is the caller's: the crate links no
  external crate, so the region is a buffer the caller may have mapped
  itself.
- `[watch.rs:PollingSource::poll]` — each change is reported **once**.
  The state moves with the event, so the next poll says nothing about it.
- `[watch.rs:PollingSource::vanished]` — the files that are GONE, given
  the paths the index holds. The source's history is a process's memory:
  it starts empty on every run, so between two runs it cannot notice
  that a file vanished. The index knows -- it holds the path of every
  file it indexed -- so the caller hands those paths over and the source
  answers with the ones the tree no longer holds. The answer carries
  the file's IDENTITY, because the index drops a file by identity: a
  deletion that named a path alone would drop a file nobody named and
  keep the one that is gone. The walk is never partial, so the answer is
  a difference between two complete readings of the tree.
- `[watch.rs:PollingSource::walk]` — the listing is the discovery seam's
  directory reader and the metadata is the platform's own reading: the
  tree has one answer to "what is in this folder", and the signature
  needs the identity and the nanosecond times the seam's listing does not
  carry.
- `[watch.rs:PollingSource::checkpoint]` — the resume token is a
  **witness** (24 bytes: a magic, the number of files and a digest of the
  state), not a carrier: the state itself is one entry per file and does
  not fit in 64 bytes. Restoring one says the state is gone, and the next
  poll is a full sweep.
- `[watch.rs:InotifySource::poll]` — `IN_Q_OVERFLOW` means the kernel
  dropped events: the history is gone and the tree has to be swept.
  `needs_rescan` says so.
- `[watch.rs:InotifySource::checkpoint]` — there is none. inotify keeps
  no position to resume from, which is what the discovery seam says about
  it too.
- `[watch.rs:event_from_usn]` — the reason bits are the record's own
  `u32` field and the USN is a `u64`; the flags are never read out of the
  USN. The sequence is the USN: ordering comes from the platform and
  never from the clock.
- `[clock.rs:SystemClock::monotonic_ns]` — a duration from the base
  instant, and it never goes backwards. Two processes' readings are not
  comparable.
- `[ids.rs:file_id_of]` — a deterministic hash of `(volume_id,
  file_number, path bytes)`; the same file carries the same id across runs.
  The file's **size is not part of the identity**: a file whose contents
  changed is still the same file, and giving it a new identity would make
  the index hold the old file's chunks forever beside the new ones. The size
  belongs in the metadata signature, which is what decides whether the file
  must be re-read.
- `[ids.rs:next_nonce]` — the bytes come from the operating system's
  entropy source and never from a counter.
- `[text.rs:TextExtractor::looks_like_text]` — a NUL byte in the head means
  binary, and so does more than a tenth control bytes. Indexing a binary
  file's bytes as text would put fragments of it into the lexical index,
  where they would answer queries nobody asked.
- `[text.rs:TextExtractor::extract]` — a binary file yields no text and no
  error: the caller counts it as unextracted rather than as empty, so the
  two are not confused.

- `[keyring.rs:linux::store]` (Linux) — **the user has ONE key.** The description is the product's and not the index's, so the key store names the key the kernel already holds (`[keyring.rs:linux::held]`) and mints a secret only where there is none to name. Measured on the CachyOS box on 2026-12-25: a second `key init` took the key from under the first index.
- `[keyring.rs:linux::store]` (Linux) — **the cradle can be taken away.** A revoked or expired session keyring is not a refusal: the calling thread joins a session keyring of its own and the key is born there. Measured 2026-12-25: `add_key` answered `EKEYREVOKED` (128) in a process a closed ssh login had left behind.
- `[keyring.rs:linux::take]` (Linux) — **the key is memory.** After a reboot the id names a key that is gone (`[keyring.rs:linux::gone]`), and the reader is told what became of its key and the way back (`rgy key init`, `rgy sync`), not `Required key not available`.
## Side Effects

- `[fs.rs:stat_of]` — `CreateFileW`, `GetFileInformationByHandle` and
  `CloseHandle` (Windows); one `stat` (POSIX).
- `[fs.rs:read_at]`, `[fs.rs:stream_range_of]` — the file is opened,
  seeked and read; the range is handed to the sink in 64 KiB chunks.
- `[fs.rs:MappedRegion::map]` — the whole file is read into memory, through
  the discovery seam's file layer.
- `[ids.rs:entropy]` — `/dev/urandom` is opened and read (unix);
  `BCryptGenRandom` is called (Windows).
- `[clock.rs:imp]` — `clock_gettime(2)` (unix), `QueryPerformanceCounter`
  and `GetSystemTimeAsFileTime` (Windows).
- `[watch.rs:inotify_sys]` — `inotify_init1`, `inotify_add_watch` and
  `read` (Linux).
- `[watch.rs:PollingSource::walk]` — the tree is walked through the
  discovery seam's directory reader and every file under it is stat-ed on
  every poll.
- `[watch.rs:FseventsSource]`, `[watch.rs:UsnSource]` — nothing: both are
  stubs, and their contracts are written down in their own documentation
  rather than in a binding nobody could test.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`
