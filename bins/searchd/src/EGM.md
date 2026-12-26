# bins/searchd/src

## Overview

Source of the `searchd` binary, the merged search daemon ([main.rs:fn main]).
It indexes `--root` once at startup and answers JSON-lines requests over three
transports (stdio by default, `--listen uds:` with a path on Unix, `--listen
pipe:` with a name on Windows) and two framings (the proto lines shared with
`searchctl`, and `--serve`, the rgx compatibility front) ([main.rs:fn run_stream],
[main.rs:fn serve_stream], [main.rs:use rgy_proto::{CatchUp, GrepFile, Hit as WireHit, Request, Response}]).
The index stays warm in memory through `rgy_engine::keep_warm`
([main.rs:use rgy_engine::{keep_warm, warm_stop}]); content `grep:` runs the
engine's content layer ([main.rs:use rgy_name_core::content::{self, Grep}]) or
the TV pack store when `--tv-dir` is given. A change feed keeps the live index
fresh ([main.rs:fn spawn_watch], [main.rs:fn open_watch]), and a restart resumes
a Windows journal where it left off ([main.rs:struct Journal],
[main.rs:fn startup_plan]). The daemon installs mimalloc as its global
allocator ([main.rs:static GLOBAL]). One daemon owns a name: a second daemon
on the same pipe or socket leaves with exit 3 — before it indexes anything
when the first was already answering, and refused the name by the platform
when both started in the same instant. `--index-once` is the startup without
the daemon — the rebuild a timer can run where a login runs the daemon. On
Windows `--service` makes the same daemon a service of the machine
([service.rs:fn dispatch]): started by the Service Control Manager as
LocalSystem, before anybody signs in, and serving the account `--user` names.

## Interface
- [main.rs:fn main] — hands a `--service` process to the Service Control Manager's dispatcher, and every other process to [main.rs:fn run].
- [main.rs:fn run] — the daemon: parses `--root`, `--index`, `--reindex`, `--max-age`, `--tv-dir`, `--listen`, `--serve`, `--threads`, `--index-once`, `--service`, `--user`, `--log`, `-h`, `-V` and dispatches to [main.rs:fn run_stream], [main.rs:fn serve_uds] or [main.rs:fn serve_pipe].
- [service.rs:SERVICE_NAME] is `rgy-searchd`; [service.rs:fn dispatch] hands the process over and [service.rs:fn service_main] is what the manager calls; [service.rs:fn control_handler] takes a stop; [service.rs:fn still_starting] and [service.rs:fn running] say what the service is doing, and [service.rs:fn status_for] is what each of them tells the manager.
- [service.rs:fn Account] — the account a service serves: `of` finds it by name, `profile` is its root, `pipe` is the protocol's name for its endpoint and `security` the descriptor of that pipe. [service.rs:fn sid_of], [service.rs:fn sid_text_of] and [service.rs:fn profile_of_sid] are the platform calls behind it.
- [service.rs:fn pipe_security], [service.rs:fn keep_pipe_security] and [service.rs:fn pipe_attributes] — the descriptor every instance of the service's pipe is created with.
- [service.rs:fn take_over], [service.rs:fn is_a_daemon] and [service.rs:fn pipe_server] — ending the daemon that holds the service's name.
- [service.rs:fn log_before_anything], [service.rs:fn log_to], [service.rs:fn shared_dir], [service.rs:fn data_dir], [service.rs:fn user_log_path], [service.rs:fn wants_background_detach] and [service.rs:fn detach_for_background] — where a service's or detached background pipe daemon's words and index go, and giving back an auto-created popup console window on Windows.
- [main.rs:fn bare_interactive_invocation] — refuses a zero-argument interactive terminal launch (exit 2) so accidentally running `searchd` directly does not silently index `C:\Windows\System32` or `.` and hang on stdin.
- [main.rs:fn daemon_endpoint], [main.rs:fn a_daemon_answers], [main.rs:fn spelled] and [main.rs:fn leave_to_the_daemon_that_is_there] — one daemon per name: the endpoint whose answering daemon would own this daemon's index, the question (a connection, dropped at once), the command-line spelling of an endpoint, and the sentence and the exit code of a daemon that found another.
- [main.rs:struct Ctx] and [main.rs:impl Ctx] — the shared daemon state (root, an `RwLock` around `Live`, catch-up/feed atomics, sessions, content index).
- [main.rs:fn handle] — dispatches a `rgy_proto::Request` to a vector of [main.rs:enum Answer] values, shaped by [main.rs:fn status_frame].
- [main.rs:fn status_frame] — the frame says WHO the daemon is: its process id and how long it has been up. A reader told a daemon is running wants to be able to point at it, and to tell it from another daemon that took the socket while this one was down. The age is a PROCESS fact, so it lives in a static and not in the context twenty tests rebuild.
- [main.rs:fn serve_pipe] — the named pipe's binding is the platform's and it lives in the seam (`rgy_platform::adapters::listener`), so the name daemon and the retrieval daemon share one implementation instead of each carrying a copy of the same FFI. The seam takes the pipe's NAME: the `\\.\pipe\` prefix is the platform's, and a caller that passed the whole path would have it prefixed twice — a bug the end-to-end suite caught on the day the seam was written.
- [main.rs:fn run_stream] and [main.rs:fn serve_stream] — the proto and `--serve` front loops; [main.rs:fn serve_pattern], [main.rs:fn serve_file], [main.rs:fn serve_end] serve rgx `--json` messages.
- [main.rs:fn write_answers] — the one place an answer is written: a frame longer than the client reads is cut to whole items, and the terminator counts what was sent.
- [main.rs:fn open_index], [main.rs:fn startup_plan], [main.rs:enum Startup], [main.rs:struct Ready], [main.rs:struct Journal], [main.rs:fn volume_error_code] — startup index and journal handling.
- [main.rs:fn scoped_content], [main.rs:fn scoped_content_with_options], [main.rs:fn grep], [main.rs:fn grep_with_options], [main.rs:fn content_answer_is_complete], [main.rs:fn unread_files], [main.rs:fn resolve] — content search (bypassing `tv_dir` when multiline, `Fuzzy`, `JsonPath`, or `Fact` is requested) and path resolution.
- [main.rs:struct Feed] and [main.rs:fn open_watch] (per-platform), [main.rs:fn usn_watch] — live-change feeds; [main.rs:fn spawn_watch], [main.rs:fn spawn_trim], [main.rs:fn spawn_content] — the daemon's threads; [main.rs:fn batch_is_a_change], [main.rs:fn turn_of] and [main.rs:const EMPTY_BATCH_WAIT] — what a feed's answer means and what the loop does with it.
- [main.rs:fn bind_private_socket], [main.rs:fn serve_uds], [main.rs:fn serve_pipe], [main.rs:fn create_pipe_instance], [main.rs:fn connect_pipe], [main.rs:fn serve_instance], [main.rs:fn spawn_pipe_acceptor], [main.rs:fn open_pipe_server] — the transport servers.
- [main.rs:fn list_all], [main.rs:fn apply_all], [main.rs:fn folders_of], [main.rs:fn on_disk], [main.rs:fn platform_path], [main.rs:fn same_path] — relisting and path spelling.
- [main.rs:fn usage], [main.rs:fn usage_text], [main.rs:fn parse_age], [main.rs:fn absolute_root], [main.rs:fn now_secs], [main.rs:struct Changed], [main.rs:impl Changed], [main.rs:fn send_diagnostics_to_a_file].

## Invariants

- [main.rs:fn main] — the daemon is a **console** application on Windows,
  and it gives the console back at startup when it is a service. The
  alternative — a GUI subsystem — stops the window too, and costs the
  interactive use: the shell does not wait for a GUI application, its
  output cannot be captured, and `searchd --help` prints nothing.
- [main.rs:fn send_diagnostics_to_a_file] — a daemon that gave its
  console back has no console to write a diagnostic to, so the
  diagnostics go to a FILE when the standard error has no READER. A
  diagnostic written to a handle that is not there is a diagnostic that
  is lost, and a lost diagnostic is how a daemon dies quietly.
- [main.rs:fn should_give_the_console_away] — the stdio front is the
  exception: there the standard output IS the protocol, and a console
  given back would take the protocol's channel with it.
## Invariants
- [main.rs:const CATCH_UP_REPLAYED] is 0 and [main.rs:const CATCH_UP_RELISTED] is 1: the status answer says whether a restart replayed a journal or relisted the tree.
- [main.rs:const FEED_NONE] is 0, [main.rs:const FEED_LIVE] is 1 and [main.rs:const FEED_GONE] is 2; [main.rs:const FEED_ARM_WAIT] is 5 s and the feed is armed before the tree is walked again.
- [main.rs:const SERVE_LIMIT] is 100; [main.rs:const REPORT_EVERY] is 500 ms; [main.rs:const FSEVENTS_LATENCY] is 0.5 on macOS.
- [main.rs:struct Ctx] holds `live` in an `RwLock`: readers take `read()`, the updater `write()`, and a searcher holds a read guard for one query.
- [main.rs:fn startup_plan] decides replay vs relist; [main.rs:fn open_index] pins the root in a sidecar and honours `--reindex`, `--max-age` and `persist::DEFAULT_MAX_AGE`.
- [main.rs:fn serve_pattern] reads an argv-array per line and [main.rs:fn serve_end] closes the rgx framing; [main.rs:fn serve_stream] uses [main.rs:const SERVE_LIMIT].
- [main.rs:fn content_answer_is_complete], [main.rs:fn unread_files] and [main.rs:fn scoped_content] keep a scoped content answer within its scope.
- [main.rs:static GLOBAL] installs `mimalloc::MiMalloc` as `#[global_allocator]`.
- [main.rs:const EXIT_ANOTHER_DAEMON] is 3: not 2, because nothing is wrong with the machine or with the arguments and a supervisor that restarts on failures would restart this one for ever; not 0, because no daemon is up. [main.rs:const PROBE_WINDOW] is 2 s, spent only where something holds the name and is slow to take a connection.
- One daemon per name. [main.rs:fn main] asks the endpoint [main.rs:fn daemon_endpoint] names before anything is indexed, so a daemon that found another has touched nothing. The other half is the platform's, and it is the one that holds when two daemons start in the same instant and both hear nothing: [main.rs:fn serve_pipe] creates the pipe's first instance with `FILE_FLAG_FIRST_PIPE_INSTANCE` (`0x0008_0000`), which fails with `ERROR_ACCESS_DENIED` (5) while any instance of the name exists, and [main.rs:fn serve_uds] removes only a socket nobody answers on. In that race both have walked the tree and saved the index by the time one is refused: a walk wasted and one whole file written twice (`Index::save` is tmp+rename), and never two daemons behind one name. A pipe and a socket are asked by their own name; `stdio` names nobody, except that `--index-once` asks the registered endpoint, because it writes the file the registered daemon reads.
- `--index-once` is the daemon's startup without the daemon: the tree is walked the way `--reindex` walks it, the index is saved, and the process leaves before the feed is armed and before anything listens. A daemon that answers owns the index: nothing is built, the file on disk is not written, and the exit is 0. [main.rs:fn open_index] says in the `saved` field of [main.rs:struct Ready] whether this start wrote the index — a daemon that could not save goes on serving from memory, and `--index-once` exits 2, because a timer would otherwise read a success over an index that stayed stale.
- The handle `CreateNamedPipeW` returns is tested against `INVALID_HANDLE_VALUE` as well as against null — in the seam, by `rgy_platform::adapters::listener::pipe_instance`, which this binary's [main.rs:fn create_pipe_instance] delegates to: the call answers a failure with minus one and never with a null, and a null test alone hands a refused name on as a handle.
- `--service` is told whose files it indexes: `--user <account>` and a pipe are required, and the exit is 2 without either. The account's profile is the root and [service.rs:fn Account]'s pipe the endpoint; `--root` and `--listen` override both. `--index-once` is refused with it, `--user` without it, and on a platform with no Service Control Manager all three flags are refused by name (exit 2): they name a Windows service and nothing else.
- The service is the one exception to one daemon per name, and it takes it: [main.rs:fn serve_pipe] calls [service.rs:fn take_over] before the first instance, which ends the process serving that pipe only when [service.rs:fn is_a_daemon] says so — another process, whose image is `searchd.exe`. Anything else on the name is left, and the first-instance flag refuses it as for any daemon. A daemon a login entry started before the service was installed would otherwise keep the service from starting for as long as that sign-in lasted.
- The service says it is running **before** its first index, and not when its pipe answers: [service.rs:fn service_main] reports start-pending once, [main.rs:fn run] calls [service.rs:fn running] once the flags, the account and the pipe are read and before [main.rs:fn open_index], and the pipe is created after the index as for any daemon. The rule is the installer's: Windows Installer waits thirty seconds for a service to start (`ServiceControl`'s `Wait` column, "a maximum of 30 seconds") and the first index is minutes on a large profile — 226 s for 24.1 million entries, measured 2026-11-27 — so a service that reported running only when its pipe answered failed the install. What the wait still catches is a start that cannot work, because every refusal is said before [service.rs:fn running]; from there to the pipe a client is told there is no daemon, which is true, and a login daemon keeps answering until [service.rs:fn take_over] runs.
- A stop is taken in every state the service reports: [service.rs:fn status_for] accepts `SERVICE_ACCEPT_STOP` and `SERVICE_ACCEPT_SHUTDOWN` in start-pending as in running, so an uninstall or an upgrade that arrives inside the first index stops the service instead of waiting the installer's thirty seconds out. Only a pending state counts its reports and carries the 60 s wait hint.
- A service's words go to a file before anything is printed: [service.rs:fn log_to] points the standard handles at it, because the library reads each handle once and `errln!` stops at a failed write. It happens in [service.rs:fn service_main], after the manager has taken the process, so a process it did not start is refused on the console of whoever ran it. `--log <file>` does the same for a daemon in a console. The default is `%ProgramData%\rgy\searchd.log`; a log past [service.rs:const LOG_LIMIT] is started again and the old one kept beside it.
- With no `RGY_INDEX_DIR` of its own, a service's index goes under the same folder: [service.rs:fn shared_dir]. A service has a profile of its own, under the system folder, and an index left there is one nobody looking for it would find.
- [service.rs:fn pipe_security] names the account by SID and nobody below SYSTEM and the administrators. A pipe created with no descriptor gets the default one, whose creator is the user who runs the daemon — for a service SYSTEM again — so the account it serves could read and not ask.
- The structs the platform reads or writes are the platform's, whole: [service.rs:struct ServiceStatus] is 28 bytes, [service.rs:struct ServiceTableEntry] 16 and [service.rs:struct SecurityAttributes] 24 on a 64-bit target, asserted at compile time.
- [main.rs:fn create_pipe_instance] takes the descriptor as its third argument and hands it to the seam, and every instance of a pipe is created with the same one.
- An empty batch from a feed is **not** a change: [main.rs:fn batch_is_a_change] says so, [main.rs:fn turn_of] reads it as `Turn::Wait`, and [main.rs:fn spawn_watch] neither takes the live write lock nor rings the content bell for one. A feed answers an empty batch for a tree that did not move, and for the events this daemon does not turn into records; applying it took the write lock to apply nothing, and the bell woke the content thread to diff the whole index against itself — measured 2026-12-06 on a tree of eight files, the watch thread at 99% of one core and the content thread at 25%. The feed that waits for a change is the platform's ([main.rs:fn open_watch]): inotify blocks in `poll`, FSEvents on its stream, the directory notifications in `ReadDirectoryChangesW`. The Windows journal does not wait — it reads whatever is pending and comes back — so the loop sleeps [main.rs:const EMPTY_BATCH_WAIT] (50 ms, the content thread's own tick) before it asks again: twenty asks a second instead of the two hundred thousand that held a core.

- `[main.rs:on_the_clock]`, `[main.rs:INCOMPLETE_RELIST_EVERY]` — a feed that cannot see the whole tree (`rgy_discovery::Watch::incomplete`) has it re-listed when the feed's own answer is "nothing" and a minute has passed; a feed that covers the tree is never re-listed here, and a change the feed brought is applied first.
- `[main.rs:spawn_watch_root]` — the Ctrl-C handler is the scan's: it is put back when the scan is over. Measured 2026-12-26: Ctrl-C at a serving `searchd` left it running before (caught-signal mask `...442`) and ends it after (`...440`).
- [main.rs:fn write_answers] — the terminator counts what was sent. A frame is cut to `rgy_proto::MAX_LINE_BYTES - 1` (one byte under, for the newline) by `Response::cut_to_fit` — whole hits or whole files, and `"complete":false` — before it is written, and what was left off comes off the `Done { count }` that ends the answer, across every frame of it. Measured on Linux on 2026-12-26 with a private daemon over 30,000 files with 255-byte names: `--limit 30000` answered nothing and exited 2 ("the daemon sent a line longer than 8388608 bytes") before the cap, answered nothing again with the cap alone ("the answer says it carries 30000 entries and 25890 arrived" — the client's `the_count_agrees` is right and stays), and answers 25,890 lines in 1.0 s with both. `--limit 25000` answers in the same 0.8–0.9 s as before the change.
## Side Effects
- [main.rs:fn run] initialises the console code page (input and output) and the adapter view, reads `USERPROFILE` / `HOME` through [main.rs:fn environment_home], pins the worker width with `rgy_par::set_workers`, canonicalises the root with `std::fs::canonicalize`, asks whether a daemon already answers on the endpoint it was given (a connection, dropped at once — a service asks nothing), then — unless `--index-once` — spawns the watch/trim/content threads and serves on stdio, a UDS or a named pipe; with `--index-once` it walks, saves and exits (0; 2 when nothing could be saved). [main.rs:fn main] does one thing before it: a `--service` process is handed to [service.rs:fn dispatch].
- [main.rs:fn open_index] and [main.rs:fn list_all] / [main.rs:fn apply_all] read and write the on-disk index and walk the tree; [main.rs:fn grep] and [main.rs:fn scoped_content] read file bytes for content search.
- [main.rs:fn run_stream] and [main.rs:fn serve_stream] read requests from stdin/line input and write responses to stdout, flushing the writer.
- [main.rs:fn serve_uds] binds a `UnixListener`, sets the socket to mode 0o600, creates the parent dir and removes a socket nobody answers on — one a daemon answers on is that daemon's, and this one leaves; [main.rs:fn bind_private_socket] does the bind.
- The platform calls are the seam's and not this binary's: [main.rs:fn create_pipe_instance] delegates to `rgy_platform::adapters::listener::pipe_instance` (which calls `CreateNamedPipeW`, with the descriptor [service.rs:fn pipe_attributes] hands it or with none, and wraps the handle in `std::fs::File::from_raw_handle`), and [main.rs:fn connect_pipe] to `rgy_platform::adapters::listener::pipe_connect` (which calls `ConnectNamedPipe` on that file). [main.rs:fn serve_pipe] creates the first instance — the one that claims the name — on the thread that starts the daemon, and [main.rs:fn serve_instance] and [main.rs:fn spawn_pipe_acceptor] start the acceptors on threads.
- [service.rs:fn dispatch] calls `StartServiceCtrlDispatcherW`, and [service.rs:fn service_main] `RegisterServiceCtrlHandlerW`; [service.rs:fn report] (behind [service.rs:fn still_starting] and [service.rs:fn running]) calls `SetServiceStatus` with what [service.rs:fn status_for] built, and [service.rs:fn control_handler] ends the process on a stop, in any state.
- [service.rs:fn log_to] changes the process's standard handles with `SetStdHandle` and creates the log's folder; [service.rs:fn data_dir] is `%ProgramData%\rgy`. [main.rs:fn run] sets `RGY_INDEX_DIR` for a service that has none of its own, before any of the daemon's threads exists.
- [service.rs:fn sid_of] asks `LookupAccountNameW` and [service.rs:fn profile_of_sid] reads `ProfileList\<SID>\ProfileImagePath` under `HKEY_LOCAL_MACHINE` — read-only, world-readable keys.
- [service.rs:fn take_over] opens the pipe as a client, asks the platform which process serves it (`GetNamedPipeServerProcessId`, `QueryFullProcessImageNameW`) and, for a `searchd.exe` that is not this one, calls `TerminateProcess` on it with the code of a daemon that found another.
- [main.rs:fn open_watch] arms the platform feed (USN journal / directory notifications / FSEvents); [main.rs:fn usn_watch] reads the Windows journal.
- [main.rs:fn spawn_watch], [main.rs:fn spawn_trim] and [main.rs:fn spawn_content] each start a `std::thread::spawn` worker.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
