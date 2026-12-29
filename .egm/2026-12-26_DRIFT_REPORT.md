# EGM drift report — 2026-12-26 (Linux: the launcher's first frame, the daemon's feed, the autostart tool)

Direction: both. The pass was asked for as "keep analysing improvements and
errors and fixing them, mainly on Linux", and it was done where the Linux code
proves itself — the CachyOS box — with the instrument and the code measured
against each other before anything was changed. Every finding below says
whether it was **measured** (a number from before and a number from after, on
the same machine, with the same instrument), **read** (fixed from a protocol's
or a manual's own text and unit-tested, and not driven), or **left open**
(with the reason). The claims that are only read are named as such in the code
they describe as well.

This is a **scoped** pass: the Linux launcher (`crates/launcher-x11`), the
Linux discovery backend and its seam (`crates/discovery-linux`,
`crates/discovery`), the daemon's feed loop and Ctrl-C (`bins/searchd`), the
autostart tool (`crates/autostart`) and the keyring (`crates/platform`). The
full fresh-context review of every tracked contract is the
[2026-11-07 report](./2026-11-07_DRIFT_REPORT.md) and it still stands for the
contracts this pass did not touch.

`DRIFT_STATUS.md` names this report; `unresolved: 0` means no drift finding is
without a decision: each is fixed, or left open here with its reason.

## 0. What this pass did to the owner's machine, recorded first

**A script of this pass killed the owner's search daemon.** It was measuring
Ctrl-C on a private `searchd`, took the process by name (`pgrep -x searchd
| head -1`), and the lowest PID of that name was the owner's own daemon —
`/home/danalec/.local/bin/searchd`, pid 1746388, up 2 days 14 hours — not the
private one. The script's fallback then ran `kill -KILL` on it.

What the journal says, and nothing else:

- 07:48:52 — `rgy-searchd.service: Main process exited, code=killed,
  status=9/KILL`.
- 07:48:57 — systemd restarted it (the unit's `Restart=on-failure`,
  `RestartSec=5s`).
- 07:49:42 — serving again: it found its index "2d old", re-walked the home
  tree (639,355 entries, 44 s), and opened its inotify watch on 17,827
  folders.

So the owner's search was down for about 50 seconds and the daemon started
cold. The index is a cache and nothing of the owner's was lost. The unit's
restart counter was 1 afterwards, and that one was this pass. The owner's
launcher was never touched (same PID before and after).

The rule it bought, and the reason it is written here and in the working notes:
on that machine a process is identified by its **command line** (it must carry
the private `/tmp/rgy-…` path of the experiment), the command line is printed
and checked before any signal, and no script carries a `kill -KILL` fallback —
the experiment ends by its own `timeout`. The measurement was redone that way
in §7.

The same journal showed a second thing, which was not this pass's doing and is
§9: the owner's `rgy-retrieve.service` had been failing and restarting every
five seconds since 2026-12-23.

**A second thing this pass did to the owner's machine is Part II, §17, and it
is read before the rest of that part:** in the afternoon an uninstall of this
pass — the installer's, measured end to end from a private home — disarmed
the owner's two units, because the tool asked the session's manager for
entries it could not see. The daemon was not stopped; the two links were made
again by hand.

## 1. The tray's answer did not fit, and the tray was deaf

**Found, measured, fixed.** The StatusNotifierItem answers a host's `GetAll`
from a fixed 4 kB buffer, and the answer carries two icon pixmaps at three
sizes each: 17,408 bytes in English and 17,510 in Burmese, over the 126
languages the launcher speaks. An answer that does not fit was not sent, and
the refusal was taken for a dead bus — the item was listed by the watcher and
answered nothing.

`tools/tray_sni_probe.py` asks the question the way a bar does: a private
`dbus-daemon` (1.16.6), the script owning `org.kde.StatusNotifierWatcher`
through GIO, and four questions to the item. Measured 2026-12-26: the
committed tree answered **0 of 4** (every one a timeout); the tree after,
**4 of 4**, in 65 to 152 ms. The buffer is 24 kB (`dbus.rs:TX_CAP`), the
regression test reads the whole reply back through a socket pair in every
language (`sni.rs:the_getall_reply_reaches_the_host_in_every_language`), and
a refused write no longer closes the socket (`dbus.rs:mark_dead`).

## 2. The bus had no deadlines

**Found, measured, fixed.** The handshake, the `Hello`, the write and the wait
for a reply each waited for as long as the bus cared to say nothing. Measured
with the real launcher against a socket that takes every connection and
answers none: **no first frame in 40 s** before; the first frame after **2.1
s** after. Each wait has a deadline now (`dbus.rs:WAIT_MS`, 2 s; the
connect's is a retry on a non-blocking socket, because Linux answers `EAGAIN`
to a full backlog where a blocking `connect` waits for good). Five tests hold
it: a bus that never answers hello, never finishes the handshake, stops
reading, takes no connection, and one that merely has nothing to say yet.

## 3. The launcher as the X server's only client

**Found, measured, fixed.** The investigation of a "display could not be
opened" under load ended in a rule about X servers, not about the launcher's
load. `session::available` asks whether the session has a display by opening
one and closing it; **a server whose last client goes away resets itself**,
and the window's own open lands inside the reset.

Measured with a C client on a private `Xvfb`: open, close, open again — idle,
the second open waited the reset out (33 to 39 ms); with all ten cores busy,
it failed **12 times in 12**, about a millisecond in; with nothing closed
before the second open, 12 of 12 were answered under the same load. The
server's log held one re-initialisation of its screens for every client that
left. Asked on its own, the reset was over within 54 ms (the longest of
twenty rounds). It is a race, not a certainty: over ten rounds under load the
server reset for some closes and not others.

The launcher, as the only client of a private server under load: **3 starts
in 6** ended in "the X display could not be opened". With one other client on
the display, 4 in 4 answered. With the window asking again for two seconds
when the probe has closed a display (`session::closed_one`,
`window::the_display`): **8 starts in 8**. A display that is simply not there
is still refused at once, because the question then closed nothing.

A desktop always has other clients. A session script that starts the launcher
before its window manager does not — and every harness that begins a server
for a test does not. So the instrument keeps one: `tools/tray_sni_probe.py`
holds a client on its private display for the whole run (`Keeper`), and its
control — the same probe with that client released — fails 3 in 6 under load
today.

## 4. A folder that left the tree was still watched

**Found, measured, fixed.** A watch is on a folder's inode, and the kernel
keeps it through a rename: a folder moved out of the tree stayed watched where
it was, and the map named it by where it had been. Measured 2026-12-26 with
the test that is now the gate: a file written in the moved folder came back as
a create at `/tmp/…/sub/late.txt` — a path inside the tree that did not exist.
The watches under the old name are let go when the `MOVED_FROM` has no
`MOVED_TO` (`watch.rs:left_the_tree`, `drop_tree`), and the test asserts that
nothing is said about the folder afterwards.

## 5. A watch that could not cover the tree blocked for good

**Found, measured, fixed.** The `inotify` watch takes a courtesy share of the
kernel's limit, and a tree with more folders than that has folders the watch
never hears from. `limit_reached` was read by nobody outside the crate, the
two branches that answered `Rescan` for a failed walk below were dead (for a
folder that is not the root the walk answers no error), and the feed waited
for a change in `poll(-1)` — so the rest of the tree was a snapshot for the
life of the daemon, and the daemon never got control back to notice.

Measured 2026-12-26 with the test that is now the gate: once the budget was
spent, `next_batch` **blocked for good** (the test's five-second wait ended in
a timeout). Now the watch says so (`Watch::incomplete`, read through
`LinuxWatch` and the trait), comes back from a wait within a second
(`INCOMPLETE_WAIT_MS`), and the daemon re-lists the tree when the feed's own
answer is "nothing" and a minute has passed (`searchd`'s `on_the_clock`,
`INCOMPLETE_RELIST_EVERY`). A feed that covers the tree is never re-listed
this way, and a change the feed brought is applied first. The owner's own
tree is under the budget (17,827 folders watched of 65,536), so nothing
changes there; the re-list exists for the tree that is not.

A folder the kernel refused for a reason that is nobody's choice is counted
and said (`refused`), and no longer silently dropped.

## 6. The tests left their folders in `/tmp`

**Partly fixed, and the rest left open with its reason.** Four tests of the
Linux watch created a folder under the temporary directory and never took it
away. They hold a guard now (`watch.rs`'s `Temp`), which removes the folder
on every way out, including a panic; measured after the change, a run of the
crate's suite leaves the count where it found it.

The box was carrying more than those: on 2026-12-26, 248 folders named
`rgy-autostart-*`, 42 `rgy-freebsd-*`, 14 `rgy-inotify-*`, 14 `rgy-export-*`
and 8 `rgy-tui-*`. **The autostart, FreeBSD, TUI and export tests still leave
theirs, and this pass did not fix them:** the autostart tests' `machine()`
helper hands a plain `PathBuf` on by value to the backend under test, so a
guard there is a change across every test that calls it, not a line. The
key-store test that leaked `rgy-keys-no-file-<pid>` on every run removes its
folder now. What was older than two hours on the box — 120 folders, none of
which a six-minute suite could still be holding — was removed; what today's
runs made was left, because the suites were running again.

## 7. Ctrl-C at a serving daemon did nothing

**Found, measured, fixed.** `interrupt.rs` promised that "Ctrl-C that lands
outside a scan keeps its usual meaning", and nothing ever removed the handler.
The daemon installs it for its first scan and serves with it still in place.

Measured 2026-12-26 with the real binary, on a private root and socket: a
Ctrl-C at the serving daemon **left it running**; its threads' caught-signal
mask was `…0442` (the `0x2` bit is `SIGINT`). `SIGTERM` ended it with 143.
With `interrupt::restore` called when the scan is over, the mask is `…0440`
and a Ctrl-C ends it. `searchctl` had the same gap and said so in a comment
that the code did not keep ("so query-time interrupts still terminate"); its
`obtain_index` now gives the handler back on every way out. The handler is
re-armed for the next scan that asks (`armed`), and the Windows removal passes
the same function it added — the Windows half compiles on the host and was not
driven.

## 8. systemd read the daemon's arguments as its own

**Found, measured in half, fixed.** `quote_systemd` escaped the backslash and
the quote, and inside double quotes systemd still reads `%` as a specifier and
`$` as a variable. Measured with systemd 262's own loader
(`systemd-analyze --user verify`, with the word as the program):
`"/opt/%h/x"` was read as `/home/danalec/x`, and `"/opt/%%h/x"` as
`/opt/%h/x`. The `$` half is the manual's (`systemd.service(5)`, COMMAND
LINES: "to pass a literal dollar sign, use "$$", and an unknown variable "is
treated as an empty string") and was **not driven** — the loader reads no
variable in the program word, and starting a unit in the owner's session was
not worth the measurement. The path settings (`WorkingDirectory=`,
`ListenStream=`) double a `%` by the same manual and were not driven either;
both are said so in the code.

The doubling is systemd's and only systemd's: `quote_systemd` also renders the
dinit `command` line and the `# rgy-command:` comment the tool reads back, and
neither reads those escapes.

## 9. The retrieval unit restarted for ever, and was armed for nothing

**Found by accident, measured, fixed.** Reading the owner's journal for §0
showed `rgy-retrieve.service` in `activating (auto-restart)` with its restart
counter at **44,278** — one attempt every five seconds since the unit was
written on 2026-12-23. Its `searchctl serve` exits at once with status 2 ("no
index; run `rgy sync` first"), because no retrieval index was ever built on
that machine, and the unit's `Restart=on-failure` with `RestartSec=5s` stays
under systemd's default rate limit for ever.

Two things changed. The unit does not restart a daemon that exits 2
(`RestartPreventExitStatus=2`): exit 2 is what the daemon answers when it
cannot run as it was asked, and a restart is not the answer to that — the unit
fails once, stays failed, and the journal says why. And `rgy-autostart install`
arms the retrieval daemon only for a store that has its generation pointer
(`the_retrieval_index_is_built`); for any other the report says so and names
`rgy sync`. The pointer's file name is the protocol's now, in one place
(`rgy_proto::endpoint::STORE_POINTER_FILE`), for the store that writes it and
the tool that looks for it.

**Not done, and the owner's to do:** the unit file already on the box is the
old one and keeps its loop until `rgy-autostart install` is run again from
this tree (or the unit is disabled). This pass made no write to the owner's
systemd instance and did not touch that unit.

## 10. The entry's name was whatever it was given

**Found, fixed, unit-tested.** `--name` reached a file path unvalidated: a
slash left the folder the entry belongs to, and systemd cannot load most of
the rest. `check_entry_name` asks it of a name when it is written — ASCII
letters, digits, `-`, `.` and `_` — and never of a name already on the
machine, so `uninstall` and `status` still find an entry made under an older
rule.

## 11. A link whose name is not text was a panic

**Found, measured, fixed.** `runlevel_links` cut the two digits of a SysV
link's name by byte index. Measured 2026-12-26: a file named `S`, two broken
bytes and `x` is read as text with a three-byte replacement character, and the
old expression answered "byte index 2 is not a char boundary; it is inside
'�'" — in whatever command read the runlevel folders. It is `get` now, and a
`cfg(unix)` test plants that file.

The test that plants it is unix-only for a reason this pass learned on the
Windows host: `crates/autostart/src/linux.rs` is compiled — its tests too — on
every host, against a fake machine root. A Unix-only file name there broke the
Windows build until the test was gated.

## 12. The keyring: one key, a cradle that can be revoked, a key that is memory

**Found on 2026-12-25, measured, fixed; recorded here because its contract
was behind.** On Linux the user has ONE key and every sealed index names it
(`key init` of a second index used to mint a new secret over the first: index
A then answered "the sealed bytes did not verify"); the session's keyring can
be revoked under a process that outlives its login (`add_key` answered
`EKEYREVOKED`, 128, in a process a closed ssh login had left behind — the
suite's own red the first time the gate ran that way), and the kernel's
keyring is memory, so after a reboot the id names a key that is gone and the
reader is told what became of it. The three are invariants of
`crates/platform/src/adapters/EGM.md` now. `searchctl` says it in the
commands the owner runs — `key init` makes the key again over the dead
material, and a sealed index whose key is gone is refused with the reason and
the way back (`rgy key init`, `rgy sync`) instead of `Required key not
available` — and `tests/cli.rs` holds those as end-to-end tests.

## 13. Fixed by reading, unit-tested, and not driven

Each of these is a rule taken from the protocol's or the platform's own text,
with a test of the logic, and none was driven against the thing itself:

- `wayland_win.rs` — a window that got no `configure` by its 400 ms deadline
  was marked configured anyway (xdg-shell names `unconfigured_buffer` as a
  protocol error); and the selection the compositor already sent is kept for
  the paste instead of being replaced by nothing. **No compositor was
  available to drive either.**
- `actions.rs` — a selection property that comes in pieces (`INCR`) is refused
  rather than half-read. **Reading the pieces is not done.**
- `actions.rs` — the terminal is told its folder in its own words
  (`alacritty --working-directory`, `kitty --directory=`, foot
  `--working-directory=`, `wezterm start --cwd`, `konsole --workdir`); a
  program is started by `fork`, `setsid`, `chdir`, `execve` with the argv and
  the environment made before the fork; a program that is nowhere is said so.
- `icons.rs` — a theme icon is opened without waiting (measured: a FIFO under
  an icon's name held the read for ever; 0.01 s after).
- `raster.rs` — a mask cut off at the left or the top kept the wrong rows.
- `sole.rs` — a second start asks the socket who holds it and reads the answer
  for at most 250 ms (measured: 3.92 s before, 0.28 s after).
- The desktop entry's `Exec=` is read back with `strip_prefix`, not with every
  leading `Exec=` removed.
- `hotkey.rs`'s test helper opens a private display again for as long as the
  server was given to come up, and keeps the first that opens — the rule §3
  measured.
- `dbus.rs` — the non-blocking connect and its pause are Linux's and are
  marked so. The cross-target clippy on the box caught what this pass had
  written: on FreeBSD the two were dead code under `-D warnings`, because
  FreeBSD's connect is the blocking one and keeps its deadline after it
  (`never_blocking`). The Linux host never sees that, and neither does
  Windows.

## 14. The whole gate failed three tests of this pass's own

**Found by the gate; the cause read; fixed; the rate measured.** The first
run of the whole gate on what was meant to be the final tree failed three
tests of `rgy-launcher-x11`: 5,271 passed, 3 failed. All three were this
pass's own, and all three had passed alone (215 of 215, minutes before) and
in an earlier run of the whole suite (5,274 of 5,274). They were a flake, and
a flake in a gate is worse than a red gate: it says "pass" on some days.

They were one failure and two behind it.
`a_child_runs_what_it_was_given_where_it_was_told` read the activation token
it had just set as **empty** — its child wrote `token=` where `token=token-42`
was due — and, panicking while it held the mutex the token tests share, it
poisoned that mutex: the two tests waiting behind it then answered
`PoisonError` and said nothing about themselves.

The token is one for the whole process (`runtime.rs`,
`WAYLAND_ACTIVATION_TOKEN`). This pass had already put the tests that set and
take it on one mutex, and had left two other doors to the same state open.
`runtime::clear()` empties the token too, and the hotkey test called it at
its end taking no turn; and `spawn()` takes the token *before* it says the
program is nowhere, and the test of a program that is nowhere called it
taking no turn. The log of the failing run does not say which of the two it
was; the measurement below does. Both are the turn's now: the hotkey test clears through
`runtime::tests::clear_in_a_test`, the missing-program test takes the turn,
and `the_turn` hands the turn out poisoned or not — one test's panic is one
test's failure. `a_tests_clear_waits_for_the_turn` is the gate for the rule
itself: a clear on another thread waits for the turn and takes the token only
once the turn is given.

MEASURED on the box, the crate's suite run sixty times on an idle machine:
with the tree as it stands, **0 failing runs**; with only the
missing-program test's `spawn` off the turn, **12 of 60** (eleven of them the
child reading an empty token, and one the rule's own test, which sees the
token it holds taken the same way); with only the hotkey test's clear off the
turn, 0 of 60; with both as the failing gate had them, 10 of 60. So the door
that bit was `spawn`'s. Under load the race did not show in twenty runs
either way: it lives in the order the threads are given the processor in, and
a busy machine reorders it — which is also why an earlier run of the whole
suite passed and a later one failed.

A first attempt at this measurement got it wrong, and the wrong is worth
keeping: it reopened only the hotkey's door — the one the code made look
likelier — ran the crate's suite thirty times under load, and saw nothing.
The door that bites is the other one, and it was closed in that variant. A
control has to open every door the failure could have come through, or it
measures the fix and not the defect.

## 15. Left open, with the reason

- **The socket's probe-then-unlink race (`searchd`, `serve_uds`).** Between
  the connect that says the socket is stale and the `remove_file`, another
  daemon can take the path, and this one then removes a live socket. An inode
  check before the removal does not close it: the window between the second
  `stat` and the `remove` is as wide as the one between the probe and the
  `remove` is today. What closes it is mutual exclusion at startup — a lock
  beside the socket, held for the daemon's life — and that is a new on-disk
  artifact and a design decision, not a line.
- **`wayland_copy_fallback`** writes to a `wl-copy` that may never read while
  the parent waits on the window's thread.
- **A selection in pieces** (`INCR`): refused now; reading it is not done.
- **The Wayland fixes of §13** need a compositor to drive.
- **`session::available` calls `XOpenDisplay` before `X11Window::new` calls
  `XInitThreads`**, whose own comment says it must be the first Xlib call.
  Harmless today (the probe's display is closed before any thread exists);
  not changed.
- Not reached in this pass, found by reading in earlier ones: the terminal
  interface's unix half (`ESC[Z` dropped; no signal handling; `sc stop` on
  unix), the scripts' and packaging's small items (the musl pin missing from
  the publishers; `--uninstall`'s unguarded `rm -rf`; `flake.nix`'s licence
  vs the tree's AGPL), the daemon's largest answer against the client's line
  cap, relative XDG directories, and the autostart tool's own deadline and
  `HOME`-unset paths.

## 16. Contracts and verification

Ten contracts were brought to what the code does: `crates/launcher-x11/src`,
`crates/discovery/src`, `crates/discovery-linux/src`, `crates/proto/src`,
`crates/store/src`, `crates/autostart/src`, `crates/platform/src/adapters`,
`bins/searchd/src`, `bins/searchctl/src` and `tools`. The Linux discovery
contract said a watch-limit hit reports `Rescan`, which had stopped being
true; it says what happens now. `CONTRACTS.index` was regenerated
(`90829e18518cf602`, the same on Windows and on the box); the checker, its
self-test and its generated-check are green on both hosts.

The whole gate ran on the final bytes, on the box, on 2026-12-26, and every
step came back 0: `cargo fmt --all -- --check`; the contract checker, its
57-case self-test and its generated-check (86 contracts, 0 failed);
`cargo clippy --workspace --all-targets --locked -- -D warnings`;
`cargo build --workspace --locked`, and then
`cargo test --workspace --no-fail-fast --locked` — **5,275 passed, 0 failed,
16 ignored**, over 112 result lines; the clippy of the seventeen library
crates this pass touched, `--all-targets`, for `x86_64-unknown-freebsd` and
for `x86_64-apple-darwin` (the binaries are the macOS CI job's: `ring` and
`libmimalloc-sys` compile C and want the SDK); the `no_std` clippy with
`--all-targets`; and the bare-metal build and lint for
`x86_64-unknown-none`. The FreeBSD check is what caught §13's dead code, and
the third run of the suite is what caught §14.

On the Windows host: `cargo check --all-targets --locked` of `rgy-search`,
`rgy-searchd` and `rgy-platform` is clean; the daemon's unit tests are 63 of
63 and the platform crate's 56 of 56; the contract checker, its self-test
and its generated-check are green there too; and `CONTRACTS.index` has one
hash on the two machines.

What this gate did not run, and why: the twins and the vendoring check — no
script and no vendored tree changed in this pass; the perf gate — no
name-search code changed in it; and the FreeBSD and macOS **bodies** — a
cross-target clippy compiles them and runs nothing, as it always has.

Nothing was committed. The work is 45 modified files and 2 new ones
(`tools/tray_sni_probe.py` and this report) in the working tree, for the
owner to read and cut.

---

# Part II — the same day, the afternoon

The direction did not change — "keep analysing improvements and errors and
fixing them, mainly on Linux" — and the code had a second pair of hands: the
owner asked for it. The analysis, the measurement, the specification, the
transport and the verification are this pass's; the code of §18 and §27–§28
is Mistral 5's, written through a Vibe session against a copy of the tree on
the LAN. Every commit of its was read as a diff before it was imported and
compiled on this host and on the box after — its container has no compiler
and no PowerShell, so nothing it wrote was known to build until it was built
here. Three of its commits came back with errors; the compiler's own words
went back, and the correction followed them (one explanation of mine went
back with them and was the wrong one; the compiler was right).

Every finding below closes an item Part I's §15 left open, except §18 and
§27–§28, which the afternoon found.

## 17. What this pass did to the owner's machine, a second time

**An uninstall of this pass disarmed the owner's two units.** At 11:49 the
tree's `install.sh --uninstall` was being measured end to end — from a
private home, with private XDG folders, against the real 0.9.0 archive. It
ran the archive's `rgy-autostart uninstall`, and the tool printed `removed:
nothing` and `there was no systemd user unit at
/tmp/rgy-uninst/home/.config/systemd/user/rgy-searchd.service` for all three
names — and asked the manager for the six commands anyway:
`systemctl --user disable --now <name>.socket` and
`systemctl --user disable <name>.service`, for `rgy-searchd`, `rgy-rgxy`
and `rgy-retrieve`. `systemctl --user` is answered by the session's manager,
reached through `/run/user/1000`, and that manager reads the owner's real
`~/.config/systemd/user` — not the private folder the tool had been given.
So it found `rgy-searchd.service` and `rgy-retrieve.service` and took their
links out of the owner's `default.target.wants`.

What the machine says, and nothing else:

- `~/.config/systemd/user/default.target.wants` was last changed at
  **11:49:17**; the experiment's own `un.err` and `un.out` are stamped
  11:49:17 and 11:49:18. The two `rgy` links were gone from it, and
  `is-enabled` said `disabled` for both units.
- The daemon was **not stopped**. Its `ActiveEnterTimestamp` is still
  07:48:57 — the morning's restart, §0 — `NRestarts` is 1, and the journal
  has no stop today. The `--now` of a removal goes to the **socket** unit,
  which the owner does not have, and the stop half of the removal was
  already gated on the tool seeing the unit file. The disable half was not.
- The effect would have come at the owner's next login: neither unit would
  have started.

The repair, at 15:08: the two links were made again by hand, the way the
others in that folder are made on that machine (absolute targets), and
`is-enabled` says `enabled` for both; the daemon ran through all of it. For
`rgy-searchd.service` "enabled before" is read — the morning's note has it.
For `rgy-retrieve.service` it is inferred, and said so: both unit files were
written in the same minute on 2026-12-23 17:47, and an install enables.

Two rules it bought. For the machine, and it is in the working notes: **a
private home does not keep the autostart tool away from the owner's
manager.** An experiment that can reach `rgy-autostart install`,
`uninstall`, `stop` or `restart` — an installer's round trip included — puts
a stub `systemctl` first in a private PATH, and afterwards compares
`default.target.wants` and `is-enabled` with what it read before. For the
product, it is §18.

The owner's installed 0.9.0 carries the defect until the owner installs
again; theirs to do, and said so.

## 18. The manager was asked about entries the tool could not see

**Measured**, with a stub `systemctl` first in the PATH, so that the owner's
manager was not reached a second time; the stub's log is the measurement.
The tree's `rgy-autostart uninstall`, from a private home and a private
config:

| what the private config holds | before | after |
|---|---|---|
| no unit file | 6 commands — `disable --now` and `disable` for each of the three default names — while the tool said "there was no systemd user unit" for all three | **0** |
| `rgy-searchd.service` and its wants link | 8 — the two `stop`s of the entry that is there, then the same six for all three names | **4** — `stop` ×2, then `disable --now` and `disable`, for the entry that is there and for no other |

The rule: **the manager is asked about an entry only when the entry's file
is there in this tool's own view.** `Linux::remove` builds its commands
through `disarm_commands_if(present, …)` — empty for an absent entry, on
every backend — and the files the removal takes out are the tool's own (its
root, its config home) and come out as they did. The FreeBSD removal already
worked this way, and the Linux stop half was already gated; it was the
disable half that was not. On macOS `uninstall_macos` asks `launchctl` only
when the plist is in this home: `bootout gui/<uid>/<label>` is answered from
the session's real GUI domain, whatever home the tool was given.

Held by three unit tests and one CLI test. The CLI one runs the real binary
from a private home, and **before the fix that test would itself have asked
the owner's manager**: on any Linux machine with rgy's units, the crate's
own suite disarmed them. The suite is safe because the test and the fix are
one commit.

The macOS arm is compiled for `aarch64-apple-darwin` and **not run**: no host
here has launchd.

Windows is one view for the whole machine — the Task Scheduler and
`HKCU\...\Run` do not depend on a home — so there the tool sees the owner's
own entries and the rule changes nothing. It is also why the Windows half of
§27 was run with the archive's `rgy-autostart.exe` taken out of the private
folder first: this host has the owner's `rgy-rgxy` task running, a
`rgy-retrieve` task ready, and a `rgy-retrieve` Run value.

## 19. The tests left their folders in `/tmp` (§15's item, closed)

§6 gave the inotify tests a guard; three more suites needed one. **Measured**
on Linux: one run of the autostart, `rgxy` and `search-ui` suites left **60**
folders in `/tmp` (328 → 388); with a guard per crate — `Temp`, which takes
the folder away when it drops, and is declared before anything that opens a
file in it — the same three suites leave **none** (425 → 425).

On Windows three sites still left one after the guard, in three runs out of
three, and the cause was not the one I gave first (an open handle): a folder
declared after the hold that opened it, and two tests whose last save was
still queued on the pool every window shares — a job that made the folder
again after the guard had taken it. The guard is declared first there, and a
test that writes through that pool waits for it (`wait_idle`) before it
ends: three runs left nothing (494 → 494). **A cause that is explained
before it is measured is a guess with a confident voice.**

## 20. A pin the publishers never wrote (§15's item, closed)

The installers pin one digest per archive, and the publishers rewrite the
pins from the release's `SHA256SUMS`. Both publishers' lists carried seven
rows and the installers carried eight: the musl archive had no row, so its
pin stayed at the all-zero placeholder and both publishers answered 0.
**Measured** on 2026-12-26: the publishers as they were left the placeholder
where it was; with the row in both lists the pin is written from the sums,
both answer 0 on eight pins, and the installers are byte-identical after a
run against the published sums. The two lists are twins: a row goes in both
or in neither.

## 21. `flake.nix` said a licence the tree does not ship (§15's item, closed)

The flake declared `asl20` and its comment spoke of a "0.1.12"; the tree is
AGPL-3.0-only or Commercial (`COPYING`, `NOTICE`, the crates' manifests),
and `PRIVACY.md` was the one document the flake did not install. All three
are what the tree says now. **Read** against the manifests and the licence
files, and not built: no host here has Nix.

## 22. A copy that waited for a reader that never read (§15's item, closed)

The Wayland copy fallback forked `wl-copy` and wrote the whole selection
into the pipe from the launcher's own thread, so a reader that never read
held the window's thread for good. **Measured** on the box, with a stand-in
program in place of `wl-copy`:

| the selection | a reader that never reads | a reader that reads |
|---|---|---|
| 256 KiB | never returned — killed at 25 s | **0.59 ms** |
| 300 KB | — | 0.59 s → **0.02 s** |
| 4 MiB | — | **0.02 s** |

Everything is built before the first fork, the write end of the pipe is made
non-blocking with `fcntl` (`pipe2`'s flag would reach the reader's stdin),
the write is offered in pipefuls, and a reader that has not made room for
five seconds is given up on — the process dies as the signal said it would,
and the caller never waits. The patience is `WRITER_PATIENCE_MS`. Held by
five tests that put the stall into the stand-in; the first of them failed
once the writer got fast, because it assumed the old slowness — **a stall is
written into the stand-in, never into the test's expectation of the code.**
`rgy-launcher-x11` is 221 tests, and clippy is clean for the host,
`x86_64-unknown-freebsd` and `aarch64-apple-darwin`.

## 23. The daemon's largest answer was one the client would not read (§15's item, closed)

The client reads a line of at most 8 MiB, and the daemon wrote its whole
answer on one line. **Measured** on the box: `searchctl --daemon --limit
30000`, and `--limit 100000`, over a tree with 25,890 files — exit 2 and
nothing, before; exit 0 and **25,890 lines**, after, at the same speed
(0.81–1.00 s isolated; an apparent 0.8 → 2.6 s was the box under another
load, and is not a number).

`MAX_LINE_BYTES` is the protocol's own constant. `Response::cut_to_fit`
cuts an answer to whole hits or whole files and says so (`complete:false`,
and how much was left off), and `write_answers` is the one writer. The
intermediate state was measured too, and it is why the second half exists:
with the cut alone the client still refused the answer — "says it carries
30000 entries and 25890 arrived" — because `Done{count}` still counted what
the daemon had built. **The terminator counts what was sent.**

## 24. The cache folder was four rules, and three were wrong (§15's item, closed)

An `XDG_CACHE_HOME` that is empty or relative is invalid and is to be
ignored (the XDG base directory specification). **Measured** on Linux, in a
private home: with `XDG_CACHE_HOME=relcache` the name index went to
`a/relcache/rgy/…` from folder `a`, and "rebuilding — no index on disk" and
a second index from folder `b`; with the variable empty, `searchctl status`
created `a/rgy/seg` and `a/rgy/gen`; and `searchctl key init` wrote the
index key's salt to `c/rgy/key.salt` — the index the tool opened, and the
key it opened it with, depended on the folder the command ran from. After:
the home's cache from every folder.

One closure decides it, in `rgy-proto`'s `endpoint.rs`, and `rgy-name-core`,
`rgy-platform` and `searchctl` ask it — or carry the same three lines and
say where the rule lives. Held by tests on the three values (absolute, empty,
relative).

## 25. A tool with no home answered about the machine (§15's item, closed)

`home_dir()` answered `.` when `HOME` was unset. **Measured** on Linux with
no `HOME`: `rgy-autostart status` said "not registered" about a daemon whose
unit was registered, and `doctor` said `fix: rgy-autostart install` — both
with exit 0, both read from the folder the command ran in. After: exit 1 and
one sentence, `there is no home directory: HOME is not set, and the login
items live in it`, and nothing is touched; `--version` still answers.
`home_dir` is an `Option`, and on macOS — where the plist lives under the
home — every path is taken from it.

## 26. The terminal's unix half, and a refusal that named a Windows command (§15's item, closed)

**Measured** on the box with `tools/tui_unix_pty.py`, a driver of this
pass's that puts `rgxy --tui` on a pseudo-terminal:

- `Shift+Tab` on a unix terminal is `ESC [ Z`, and the decoder had no arm for
  it. Before: `Tab` made the interface write about 1.2 kB and moved the
  active category; `ESC [ Z` made it write 0 bytes, twice. After: the panel
  opens on `All`, `Tab` goes to `General`, `ESC [ Z` goes back to `All` and
  once more to `Advanced`, because the list wraps.
- A `SIGTERM` from outside runs no destructor, and the guard is what gave
  the terminal back. Before: the interface died with status -15 and left the
  terminal raw and on the alternate screen (`ICANON`, `ECHO` and `ISIG` all
  off afterwards), where an exit through the interface's own exit box left
  status 0 and the terminal cooked. After: the signal leaves the same
  status and the same two facts as the control. `GIVE_BACK` is ONE list of
  everything the interface turned on, and two writers write it — the guard
  and a signal handler that is async-signal-safe and lets the signal end the
  process as it said it would.

The driver runs as a step of the `suite` job on every unix runner, so both
answers are a gate. Its Windows half does not exist and cannot: the conhost
path exposes no pseudo-terminal to a script.

**Read**, unit-tested, not driven: the advanced row's refusal, when the
daemon was not stopped and nothing was elevated, added `sc stop rgy-searchd`
on every host — the row told a Linux user to run a Windows command. The
refusal is now what the tool said (`escalate.rs::refused`), and
`daemon_stop_refused` when it said nothing — the last field of the table,
because a field is appended and never inserted. `sc stop` is named in one
place, by the elevation that did not happen on Windows.

## 27. The installers: what the uninstall took, and what the install overwrote (§15's item, closed)

**Measured** end to end with the real 0.9.0 archive, on both hosts, the same
way: Linux from a loopback server, with the stub `systemctl` first in the
PATH (§17); Windows from a loopback server, with the archive's
`rgy-autostart.exe` taken out of the private folder before every uninstall
(§18). Every call from a private home and private XDG folders, with
`--mode cli`, `--no-shortcut` and `--no-path` (`-NoPath` on Windows).

| case | before | after |
|---|---|---|
| A. the install dir holds the user's `docs/letter.txt` and `docs/mine/notes.txt` | the uninstall took `docs/` whole: **0 of 2** left | **2 of 2** left; "Removed 22 documents"; and the folder says what it still holds |
| B. a clean folder | — | 0 → 31 entries (32 on Windows) → **0** |
| C. a folder with a `searchctl` and a `docs/` the install never put there, and no record | took `docs/` whole | left alone, and said so on stderr |
| D. an empty `--install-dir` | **read**: it was the folder the command ran in | refused on both hosts, exit 2, before anything is touched |
| E. the install dir holds the user's `README.md`, `LICENSE`, `COPYING`, `docs/tui.md` | the install **overwrote** `README.md`, `LICENSE` and `COPYING` without a word | **none** overwritten; one sentence names the four |
| F. an upgrade to a release with two documents fewer | the two stayed installed (record 14 → 12 lines) and the uninstall left them behind | "Took out 2 documents the previous install put in and this release does not carry"; the uninstall returns the folder to empty |
| G. an upgrade from an installation older than the record (no record) | — | silent: the old rgy `README.md` is rgy's again, the user's own note is not touched |
| H. (Linux) `--no-path` on the uninstall, with the PATH block in the profile | the block was always filtered out | "The PATH was left alone (--no-path)." and the block stays; without the switch it goes |

The rule, in one sentence: **the install owns the documents its record
names, and nothing else.**

- The record is `<install dir>/.rgy-installed-docs`: one path per line,
  relative to the install dir — the root documents and the `docs/` tree —
  in ordinal order, LF, no BOM. Measured: the two installers, run against
  the same archive on the two hosts, wrote the **same bytes** (sha256
  `3c1103a796bda7d5949b886a0d34b8f3cc4f63c339054fc78293b10731226839`,
  22 lines).
- A target that is there and is not rgy's is left alone, and said:
  `Left alone, because they were there before rgy and are not rgy's: …`.
- rgy's is: in the previous record, or there is no record and the folder
  held rgy's programs **before this install** — the flag is noted before the
  binaries are copied, because after them every first install would look
  like an upgrade.
- What the previous record names and this release does not carry is taken
  out on the upgrade, files first and then their folders when empty.
- The uninstall takes the documents by the record; with no record (an
  install older than it) the root documents go by name — but never
  `PRIVACY.md`, which no installer before the record copied — and `docs/`
  is left alone with a sentence. When `docs/` still holds files after the
  record's are gone, it says how many: the user's own (case A) or the
  orphans of a pre-record install (case G), which nothing can know by name.
- `PRIVACY.md` is in the installers' lists (it was in the archive and in
  neither list), `LICENSE` is listed once, and the comment that called an
  empty install dir and the home directory "the same case" is gone.

A folder that holds none of rgy's programs is refused by the uninstall
before anything is touched — the guard of Part I's §15, measured again today
by accident: a driver of mine mis-targeted one at the repository's own
`docs/tui.md`, and the guard is what kept it there.

## 28. A download that was cut off died at once (found while measuring, closed)

The Windows host's loopback resets a large transfer at random — not the
installer and not the server: the server writes the whole file and logs no
error, and the client is reset mid-stream (**measured** 2026-12-26, with the
74 MB archive: `Invoke-WebRequest` was reset in 2 of 6 downloads, "An
existing connection was forcibly closed by the remote host"; `curl` received
a truncated body in 2 of 4). The installers, as they were, failed at once:
`the download failed`, exit 1. A release download over a real network is cut
the same way.

Now a transfer that is cut off is taken again, up to four attempts, with
`The download was cut off; trying again (<n> of 4).`; an answer that the
archive is not there is not retried. **Measured**, Windows, against that
loopback: 8 of 8 installs finished, and the one download that was cut off
was taken again. **Measured**, Linux, against a loopback server written to
cut the first N transfers: with N = 2, two sentences and success; with
N = 6, the sentences for 2, 3 and 4 of 4, then `the download failed`, exit
1, nothing installed; a missing archive fails at once.

The PowerShell half of this came back from the second pair of hands with a
defect only a run could find, and the run found it: `install.ps1` runs under
`Set-StrictMode -Version Latest`, and the first version read
`$_.Exception.Response` on a network exception that has no such property —
the read threw inside the `catch`, and 1 install of 8 died that way with no
retry. The property is asked through `PSObject.Properties` now. **Code that
has not been run is a claim**: the unexercised branch of an uncompiled
commit was wrong on its first real input.

The same day, a smaller one: `The folder …/docs still holds 1 files` — the
noun follows the count now, on both hosts.

## 29. What holds it after today: two gates of the installers, and a CI step that did not run

**`tools/installer_roundtrip.py`** drives the REAL installers against a
FAKE release: two flat archives built in a private temporary tree
(`rgy-v0.0.0`, and `rgy-v0.0.1` carrying one document fewer), served by a
loopback `http.server` on a port the system picks; every call from a private
home with the PATH left alone and the daemon registration off. No real
autostart tool ever runs — the installers refuse an archive without all
four binaries, so the fake one carries stand-ins that are not programs (on
unix `rgy-autostart` is a script that exits 0 and touches nothing). Nine
cases — §27's A, B, C, D, E, F, G, H and the record's shape — and a pass is
every one answering `ok`. **Measured** on 2026-12-26: **9 of 9** on the
box, **9 of 9** on the Windows host (one skipped there, unix only), and
nothing left in `/tmp` or `%TEMP%` by either run. The `suite` job runs it
on every runner after the tests. Its first Windows run found its own
defect — it compared `docs/letter.txt` with `docs\letter.txt` — and that
is the driver's, fixed.

**`tools/check_installer_pins.py`** reads the four pin tables as text and
holds §20: every pin the installers carry is a pin each publisher writes.
**Measured**: `install.sh pins 6, install.ps1 pins 2, publish-release.sh
rows 8, publish-release.ps1 rows 8` on the tree, from any folder; on a copy
with the musl row removed, `missing from publish-release.sh:
expected_linux_x86_64_musl`, exit 1. The `generated-files` job runs it.

**A CI step of this pass did not run.** The `suite` job's new step calls
`python3 tools/tui_unix_pty.py target/debug/rgxy`, and the driver changes
directory into a folder of its own before it starts the interface — so
called, on the box, it answered `FileNotFoundError` for the step's own
path. Measured by running the CI's own line on the box instead of the
absolute path I had been typing: **a step is verified by its own command
line.** The path is resolved before the first session now, and the same
line answers PASS on the box: `ESC [ Z` moves the category back, the exit
box and a `SIGTERM` both leave the alternate screen and a cooked terminal.

## 30. Fixed by reading, found without a measurement, and one item dropped

- **The root contract and `crates/EGM.md` said a tree that is not here**:
  33 workspace members (there are 42), `license = "Apache-2.0"` under a
  `[workspace.package]` the root manifest does not have (the root is
  virtual; every crate declares `AGPL-3.0-only`), five installer pins
  (six), `rgy-v0.1.10.7` as the version (`rgy-v0.9.0`), "the twelve copied
  files and the `docs/` tree are removed by name", and 51 contracts (86).
  They say what the tree has now, with the installer rules of §27 and §28.
  **Read** against the manifests and the installers.
- The installers listed `LICENSE` twice, and their comment called an empty
  install dir and the home directory "the same case", which was false once
  the guard was there. Both gone. `PRIVACY.md` is in their lists.
- `print_diagnosis` in the autostart tool still prints `fix: rgy-autostart
  install` whenever `registered` is false. It cannot be reached with no
  home any more — the command refuses first (§25) — and it is right when
  the entry really is missing. **Read**, left as it is.
- The client's sentence for a cut answer, "the answer stops at the limit",
  is now said of a count cut and of a byte cut. It is true of both, and the
  daemon's own `complete:false` says which. **Read**, left as it is.
- A vendored test (`crates/rgx-core/src/fuzzkit.rs`) writes
  `/tmp/rgy-fuzz-hang-<name>.hex` on every run: one file, rewritten, in
  upstream's tree. Left alone — the vendored trees change only through the
  sync — and named so the gate's `/tmp` count can be read.
- **Dropped, because it had no basis:** Part I's §15 listed "the autostart
  tool's own deadline" as open. Every wait in that tool is bounded
  (`QUERY_LIMIT` 10 s, `ACTION_LIMIT` 30 s, `STOP_PATIENCE` 30 s); there
  was nothing to fix, and the item was a guess.
- **A file of mine made three vendored tests fail, and the run taught where
  they live.** A stray command of this pass left a FILE at `/tmp/x` on the
  box; the zarr tests of `crates/rgx-adapters-tabular` read their chunks
  from the manifest's folder, `/tmp/x/` — a hard-coded path in upstream's
  test — and answered `cannot read the chunk c/0/0: Not a directory (os
  error 20)`, 3 of 27, three runs out of three. The file was mine and is
  gone, and the tests pass again; the path is upstream's and is left, named
  here so that the next `/tmp/x` is recognised in a minute instead of an
  hour. The same run failed 50 e2e tests on the build-first guard, because
  it was a `cargo test` with no `cargo build` after a sync had touched
  every file — Part I's §6 rule, broken by the one who wrote it down.

## 31. The gate's own leftovers, read one by one

The count of `/tmp/rgy-*` around the suite — 468 before the run that ended
the last gate and 468 after it — says what a passing run leaves behind, and
it cannot say more: a count taken after a run does not see what the run
before it left. The list was read one entry at a time after that gate, and
four entries had been born in its last two hours.

- **`/tmp/rgy-service-log-1442677/a.md`, 16:20:55 — ours, and a defect.** It
  is the trace of the run that failed at the build-first guard (§30): the
  suite's final run of that gate began at 16:24:56, so the folder was there
  before the count was taken. The test
  `tests/service.rs::the_daemons_diagnostics_go_to_the_file` made its folder
  under the temp dir by name — `rgy-service-log-<pid>` — swept it in a line
  at its start and swept it in a line at its end, both `let _ =`. Between
  the folder and the last line it evaluates `bin("searchd")`, and that is
  where the guard panics; the folder stayed with `a.md` in it and no
  `daemon.log`. The name carries the pid, so the next run's start-sweep was
  not even looking at it. It was the one e2e test that made a folder of its
  own: the other 163 calls of `fixture_dir` in `tests/` take one from the
  harness, whose `TempDir` removes it on drop. The folder is
  `fixture_dir("service-log")`'s now. **Measured after:** the guard fired
  again the same way — the final sync had touched every file after the last
  build — and `/tmp/rgy-e2e-service-log-*` counted 0 after it; the test
  binary is 7 of 7 with the binaries built.
- **A reading holds the rule.**
  `tests/harness.rs::a_test_makes_no_folder_of_its_own_under_the_temp_dir`
  reads every `tests/*.rs` but its own and fails on a `temp_dir()` or a
  `remove_dir_all(` in any of them. **Red against the old file**, naming
  `service.rs:83`, `:84` and `:104`; **green** in the six test binaries that
  carry the harness.
- **Three `rgy-tui-unix-*` folders, 16:17:54 to 16:18:21, each holding only
  a private home — the driver's.** They are the runs of the CI step's own
  line that died at `FileNotFoundError` (§29): the session dies in its
  constructor, before any `try`/`finally`, so no `end()` came, and each run
  left its folder and its master side. **Measured:** asked for a path that
  exists nowhere, the driver left one folder per run (4 before, 5 after);
  it leaves none now (5 before, 5 after), and the PASS with the real binary
  leaves none either.
- **`rgy-fuzz-hang-hang.hex`, 16:31 — §30's file**, rewritten by upstream's
  own unit test of its hang path (`crates/rgx-core/src/fuzzkit.rs:159`; the
  test is at `:234`). The same name every run, so it is never a second
  file. Left, as §30 says.

The code of the first two is Mistral's (`30696f2`, amended to `0e2842f`),
and the route cost what it always costs: it stopped before committing,
because two things in the specification were this pass's and wrong — the
`tests` folder is a crate of its own, so `CARGO_MANIFEST_DIR` is already
it, and the driver had never been mirrored — and the clippy error was in the
text it was given (`needless_borrows_for_generic_args`, on a `&` that the
borrowed expression did not need); the machine's words went back, and the
amend followed them.

## 32. Left open, with the reason

- **`docs/release-checklist.md` says "the six SRI hashes (manual — nothing
  rewrites them)"**, and `release.yml` rewrites them (it carries the
  `sha256-` form of the digests and pins them into the flake). It is a note
  of the 0.6.1 era, in a document that describes a release act; correcting
  it is the owner's call on how the release is done, not a line.
- **An install made before the record keeps its old `docs/` on uninstall**
  — nothing can know by name what a release nobody recorded put there —
  and an upgrade from such an install keeps the documents the new release
  dropped under `docs/`. The uninstall says how many files it leaves
  (§27's case G) instead of pretending the folder is empty.
- **The macOS bodies are compiled for `aarch64-apple-darwin` and not run**;
  the `launchctl` arm of §18 among them.
- **On Windows the uninstall half of the round trip never ran the autostart
  tool** (§18), so the tool's Windows arm was not exercised end to end
  today; and `-NoPath` on the uninstall was **read** there, not driven —
  driving it means putting a folder on the owner's PATH.
- **The owner's installed 0.9.0** carries §18's defect and the pre-record
  installer until the owner installs again; and the owner's
  `rgy-retrieve.service` keeps its restart loop (Part I's §9) for the same
  reason. Both are the owner's to do, and both are said.
- **A test inside a crate that fails may keep its folder: that was not
  read.** The unit tests of `crates/` and `bins/` use the temp directory in
  about a hundred files. §31 fixed the one e2e test that made a folder by
  hand and holds the rule there with a reading, but the same reading is not
  one line for the crates: their helpers call `temp_dir()` themselves, so
  the text cannot tell a guarded folder from an unguarded one. What is
  known is what a passing suite leaves — nothing, on either host (§33).
  Whether every site takes its folder away when the test fails is a
  reading of each site, and it was not done.
- **The Windows host's loopback resets large transfers at random** (§28).
  It is the machine's, not the tree's, and it was not chased further than
  "not the server".
- From Part I, unchanged: the socket's probe-then-unlink race, and a
  selection in pieces (`INCR`).
- From 2026-11-07, unchanged: a raw-mode terminal cannot paste in a legacy
  conhost.

## 33. Contracts and verification

Fourteen contracts were brought to what the code does: `bins/rgxy/src`,
`crates/autostart/src`, `crates/proto/src`, `bins/searchd/src`,
`crates/name-core/src`, `crates/platform/src`, `crates/launcher-x11/src`,
`crates/launcher/src`, `bins/search-ui/src`, `bins/searchctl/src`, `tools`,
`scripts`, the root `EGM.md` and `crates/EGM.md`. The checker, its 57-case
self-test and its generated-check are green on both hosts (86 contracts, 0
failed), and `CONTRACTS.index` has one hash on the two machines
(`c24ec03b89377d00…`). The twins agree: 14 pairs, the same text and the
same exit code, the installers among them. The five i18n checks are green.

On the box, on the final bytes, on 2026-12-26:

- the whole gate — `cargo fmt --all -- --check`;
  `cargo clippy --workspace --all-targets --locked -- -D warnings`; the
  build; the suite; the clippy of the twenty-three library crates this
  repository owns, `--all-targets`, for `x86_64-unknown-freebsd` and for
  `x86_64-apple-darwin`; the `no_std` clippy with `--all-targets` for the
  host and for `aarch64-apple-darwin`; the bare-metal build and lint —
  54 steps, every one 0;
- the suite once more on the FINAL bytes, after the last change and build
  first: **5,313 passed, 0 failed, 16 ignored**, over 123 result lines (the
  5,307 of the run before §31, and its reading in the six test binaries that
  carry the harness), and `/tmp/rgy-*` counted 469 before and 470 after —
  the one is the run's own log; the suite leaves nothing behind, the symlink
  of §19 included. The cross-target clippy, the `no_std` clippy and the
  bare-metal build were run before §31's change, which touched `tests/` and
  one Python tool; fmt, the host's clippy with `--all-targets`, the build
  and the suite were run after it;
- `tools/installer_roundtrip.py`, 9 of 9; `tools/check_installer_pins.py`,
  ok; `tools/tui_unix_pty.py target/debug/rgxy`, PASS, called by the CI
  step's own line.

On the Windows host: `cargo fmt --all -- --check`; the six crates this part
touched in Rust — `rgy-autostart`, `rgy-proto`, `rgy-name-core`,
`rgy-platform`, `rgy-launcher`, `rgy-search-ui` — **1,357 passed, 0 failed,
4 ignored**, and `%TEMP%\rgy-*` 532 → 532;
`cargo check --workspace --all-targets --locked`; the contract checker, its
self-test and its generated-check; both installers parsed (`bash -n`, and
the PowerShell parser); the round trips with the real archive (§27); the
driver 9 of 9 (one skipped, unix only); the pins check. After §31, with
the binaries built first: the e2e crate whole, **161 passed, 0 failed**, and
`%TEMP%\rgy-*` gained one entry, this pass's own log;
`cargo clippy --workspace --all-targets -- -D warnings`.

What this gate did not run, and why: the Rust suite on Windows was not
re-run after the last test-only change — its block is `cfg(unix)`, a
symlink; the perf gate — no name-search code changed in this part; the
FreeBSD and macOS **bodies** — compiled and not run, as always; the Nix
flake — no host here has Nix; the round-trip driver on macOS — no host
here has it (the `suite` job runs it there); and the autostart tool's
Windows arm end to end (§32).

Nothing was committed. The work is 94 modified files and 5 new ones
(`tools/tui_unix_pty.py`, `tools/tray_sni_probe.py`,
`tools/installer_roundtrip.py`, `tools/check_installer_pins.py` and this
report) in the working tree, for the owner to read and cut.
