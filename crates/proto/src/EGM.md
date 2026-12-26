# crates/proto/src

## Overview
The library sources of `rgy-proto`: hand-rolled JSON-lines protocol types
shared by `searchd`, stdio and `searchctl`. One request per line in, one
response per line out; identical over named pipe (Windows), UDS (unix) and
stdio. The crate root declares `#![no_std]` with `extern crate alloc`; the
`client` module (the only part that touches a socket) is
`#[cfg(feature = "std")]`, and `endpoint` holds the platform's daemon-location
rules.

## Interface
- `[lib.rs:no_std]` — crate root `#![no_std]` and `extern crate alloc`.
- `[lib.rs:Request]`, `[lib.rs:Response]`, `[lib.rs:CatchUp]`, `[lib.rs:Feed]`,
  `[lib.rs:Hit]`, `[lib.rs:GrepFile]`, `[lib.rs:Skip]`, `[lib.rs:LineError]`
  — the wire types (`Request::Grep` and `Request::Content` carry additive `multiline` and `dot_all` booleans, emitted only when true).
- `[lib.rs:MAX_LIMIT]`, `[lib.rs:WIRE_LIMIT]`, `[lib.rs:MAX_LINE_BYTES]`,
  `[lib.rs:name_answer_is_complete]`, `[lib.rs:escape_json_string]`,
  `[lib.rs:read_json]`, `[lib.rs:Json]` — limits and the JSON codec.
- `[lib.rs:Response::to_json_within]`, `[lib.rs:Response::cut_to_fit]`,
  `[lib.rs:Response::kept_within]` — an answer cut to the line the client
  reads, by one rule.
- `[lib.rs:pub mod endpoint]`, `[lib.rs:pub mod client]`,
  `[lib.rs:pub use client::{Client, DaemonStatus, GrepOutcome, Resolved, SearchOutcome}]`,
  `[lib.rs:pub use endpoint::Endpoint]`.
- `[endpoint.rs:SOCKET_NAME]`, `[endpoint.rs:SUN_PATH_MAX]`,
  `[endpoint.rs:Endpoint]`, `[endpoint.rs:SocketPathError]`,
  `[endpoint.rs:pipe_name_for]`, `[endpoint.rs:pipe_name]`,
  `[endpoint.rs:cache_dir_from]`, `[endpoint.rs:cache_dir]`,
  `[endpoint.rs:private_cache_dir_from]`,
  `[endpoint.rs:socket_path_in]`, `[endpoint.rs:socket_path]` — where a daemon
  listens.
- `[client.rs:Client]`, `[client.rs:ANSWER_STOPS_AT_THE_LIMIT]`,
  `[client.rs:SearchOutcome]`, `[client.rs:Resolved]`,
  `[client.rs:GrepOutcome]`, `[client.rs:DaemonStatus]`,
  `[client.rs:READ_TIMEOUT]`, `[client.rs:MAX_LINE]` — the std client.
- `[client.rs:PipeTransport]`, `[client.rs:PipeWriter]` — the two halves of the
  Windows named pipe.
- `[client.rs:PipeIo]` — one overlapped pipe handle, one event and the one
  operation in flight on them; `[client.rs:Overlapped]` — the platform's own
  struct, declared by hand.

## Invariants
- `[lib.rs:no_std]` — `no_std` + `alloc`; `extern crate std` is declared only
  behind `#[cfg(any(test, feature = "std"))]`.
- `[lib.rs:pub mod client]` — `client` is `#[cfg(feature = "std")]`; the wire
  types stay linkable into an embedded search box without it.
- `[lib.rs:MAX_LIMIT]` — `pub const MAX_LIMIT: usize = 100_000`, the most hits
  one request may ask for.
- `[lib.rs:WIRE_LIMIT]` — `pub const WIRE_LIMIT: u64 = 1 << 53`, the last
  integer the wire can carry exactly; session ids live under it.
- `[endpoint.rs:Endpoint::registered_retrieval]` — the retrieval
  daemon's endpoint is its OWN: the name daemon's socket is the name
  daemon's, and a status that asked the wrong daemon would report a
  daemon that is not the one whose index it is talking about. The
  endpoint moves with `RGY_INDEX_DIR`, because the endpoint and the
  index it serves belong together, and an endpoint that ignores where
  the index is answers about a different index than the one the caller
  asked about.
- `[endpoint.rs:Endpoint::parse]` — the endpoint's spelling, `uds:<path>`
  and `pipe:<name>`, is the daemon's own (`searchd --listen`), and there
  is ONE reader of it: the server and the client read the same spelling,
  and two parsers for one spelling are two answers. A spelling that is
  neither is refused, and `Endpoint::Stdio` is the answer when no
  endpoint was named.
- `[client.rs:Client::retrieve]` — the retrieval's answer is the
  `rgy.result.v1` document as raw text, because it is a RESULT SET and
  not one of this protocol's frames: the frames carry the name engine's
  answers. A refusal comes back as the protocol's error frame and the
  message is the caller's — "this server answers in lexical mode" is a
  fact the caller can act on, and "the request failed" is not.
- `[lib.rs:Request]` — `from_json` refuses a non-whole `limit`
  (`whole_number`), floors a negative one to 0, and refuses a `content`
  request with no `paths` rather than widening it into a whole-tree search.
- `[lib.rs:Response::Status]` — the daemon's pid and uptime are ADDITIVE:
  a daemon that does not send them is a daemon from before they existed,
  and a reader that does not know them reads "not known", which is the
  truth about them. The status line a reader sees says "daemon: running
  (pid 8142, uptime 6d 04h)", and the pid is what lets a reader point
  at the daemon it is talking about and tell it from another daemon that
  took the socket while this one was down.
- `[lib.rs:Request::Retrieve]` — the retrieval request names its mode, and
  a request that names none is REFUSED rather than answered with a mode
  the caller did not ask for. The mode is part of the question: "which
  text says X" has three answers -- the words, the meaning, both fused --
  and a request that loses the mode is a request for a different
  question.
- `[result.rs:RESULT_SCHEMA]` — the retrieval's answer is the
  `rgy.result.v1` document, and the parser here is the one that says what
  it means: the CLI writes that document with its own renderer, so the two
  can drift, and a consumer that parses the daemon's answer with this
  parser must also be able to parse the CLI's.
- `[endpoint.rs:SUN_PATH_MAX]` — a unix socket path must be shorter than the
  platform's `sun_path` (108 on Linux, 104 otherwise).
- `[client.rs:Overlapped]` — the size is the platform's: 32 bytes where a
  pointer is 8, 20 where it is 4, asserted at compile time. The platform
  writes into the struct through the pointer it was handed, so a struct that
  is short is a write past its end.
- `[client.rs:PipeIo]` — nothing is pending on the pipe between two calls:
  `until` issues the operation, waits for it, and cancels it AND waits for the
  cancellation before it returns when the window runs out. A file closed over
  a pending operation leaves the platform writing into memory that is gone.

- `[endpoint.rs:STORE_POINTER_FILE]` — the file the retrieval store names its current generation by: one name, in one place, for the store that writes it and for `rgy-autostart`, which arms no daemon for a store without it. Measured 2026-12-26: a unit armed for a store that was never built was restarted every five seconds for two and a half days.
- `[lib.rs:MAX_LINE_BYTES]` — one number for both ends of a line: the
  client reads until it and then refuses the line, and the daemon never
  writes a longer one. Two numbers are two answers: measured on Linux on
  2026-12-26 over 30,000 files with 255-byte names, `--limit 25000`
  answered and `--limit 30000` answered nothing — exit 2, "the daemon sent
  a line longer than 8388608 bytes".
- `[lib.rs:Response::cut_to_fit]` — an answer longer than the line is cut
  to WHOLE items, from the first, and says `"complete":false`; a line that
  fits is byte for byte what `to_json` wrote, because `to_json` is the
  same writer (`[lib.rs:Response::to_json_within]` with no cap). How many
  items keep is `[lib.rs:Response::kept_within]`, the one rule both the
  cut and the line go by: two computations that must agree are one
  computation. A cap too small for even the empty answer still gets the
  empty answer, and never a broken line. The caller that counts — the
  daemon's terminator — counts what was sent (`bins/searchd`).
- `[endpoint.rs:cache_dir_from]` — a value that is empty or not absolute
  is ignored, as the XDG base directory specification says, for the
  cache, for the home and for `%LOCALAPPDATA%` alike: a relative folder
  puts the index and the socket under whatever folder the program was
  started in. Measured on Linux on 2026-12-26 with `XDG_CACHE_HOME=relcache`:
  the index landed in `a/relcache/rgy/` from folder `a`, and a second one
  under `b/` from folder `b`. The rule is one rule everywhere the tree
  reads the cache folder: `[endpoint.rs:cache_dir]` is what `searchctl`
  asks (`crates/name-core`, `crates/platform` carry the same closure).
- `[endpoint.rs:private_cache_dir_from]` — the home it joins onto is
  filtered the same way: a relative home would put the short socket under
  the folder the process was started in.
## Side Effects
- `[client.rs:Client]` — opens a transport to the daemon: stdio, a unix domain
  socket, or a Windows named pipe opened with the ordinary file API.
- `[client.rs:socket_transport]`, `[client.rs:pipe_transport_within]`,
  `[client.rs:StdioTransport]` — the three transport implementations.
- `[client.rs:PipeIo]` — the Windows named pipe is opened
  `FILE_FLAG_OVERLAPPED`, and every read and every write on it is issued and
  then waited for with the caller's window: the daemon's bytes end the wait,
  and nothing polls. The pipe has no thread, and it must not have a blocking
  one: a synchronous pipe handle takes one operation at a time across every
  handle that duplicates it, so a thread blocked in the read holds the write
  behind it. `[client.rs:ThreadWriter]` is the writer of a stream the
  platform gives no clock for, which is the standard output and not the pipe.
- `[endpoint.rs:pipe_name]` — reads `USERNAME` from the environment.
- `[endpoint.rs:cache_dir]` — reads `XDG_CACHE_HOME`, `HOME`/`USERPROFILE` and
  `LOCALAPPDATA` from the environment.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
