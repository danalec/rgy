# EGM drift status

The gate reads this file, not the free-form drift reports. After an
`egm-drift-report` pass, update `date`, `report`, `unresolved` and
`decision` here; the dated reports in this directory are the audit trail
behind it. `decision` names the durable note where the findings were
resolved; it must exist and stay inside the repository. An
`unresolved` count above zero fails the gate, so a finding cannot be merged
without a decision about the code. Use `decision: pending` while findings
are open; a clean status may not. The status must name the newest dated
report, so clearing `unresolved` without a new report leaves the gate red.

The report named below is the newest dated pass (2026-12-26): Linux —
the launcher's first frame, the daemon's feed, the autostart tool and the
keyring, a **scoped** pass over `crates/launcher-x11`,
`crates/discovery-linux`, `crates/discovery`, `bins/searchd`,
`crates/autostart` and `crates/platform`. Every finding in it was
measured on the CachyOS box before it was changed, or read from the
platform's own manual and named as read. The tray's answer to a bar did
not fit its buffer and the tray was listed and deaf (0 of the bar's 4
questions before, 4 of 4 after); the bus had no deadlines (no first
frame in 40 s against a bus that says nothing, 2.1 s after); a second
start held the window's thread 3.92 s on a socket that answered nothing
(0.28 s after); the launcher, as the only client of an X server, failed
3 starts in 6 under load, because a server resets itself when its last
client leaves (8 in 8 after); a folder that left the tree stayed watched
and reported files at a path inside the tree; a watch that could not
cover the tree blocked for good and the rest of the tree was a snapshot
for the life of the daemon; a Ctrl-C at the serving daemon did nothing;
systemd read a `%` and a `$` in the daemon's arguments as its own; the
retrieval unit was armed for a store never built and restarted 44,278
times in two and a half days; an oddly named link in a runlevel folder
was a panic. The gate on the final bytes then failed three of the pass's
own tests — one race on an activation token that is one for the process,
and two locks poisoned behind it — and the report says which door it was
and what it measured: 12 failing runs in 60 with that door open, 0 in 60
with the tree as it stands. The report records first what the pass did to the owner's
machine — a script of it killed the owner's daemon by name, systemd
brought it back in five seconds, and the rule that bought — and it names
what it left open, with the reason for each. What it fixed by reading
and did not drive is said to be exactly that, in the report and in the
code.

The same report carries a **second part**, the afternoon of the same day,
and it records first what that part did to the owner's machine: an
uninstall of the pass — the installer's, measured from a private home —
disarmed the owner's two units, because the autostart tool asked the
session's manager to disable entries it could not see; the daemon was not
stopped, and the two links were made again by hand. The rule it bought is
in the code (the manager is asked about an entry only when the entry's file
is there in the tool's own view; measured with a stand-in `systemctl`: six
commands became none for an empty view, and eight became four for a present
entry) and in the notes. The part then closed what the first had left open:
three suites left 60 folders in `/tmp` per run and leave none; a pin the
publishers never wrote (eight pinned, seven written) has its row and its
gate; `flake.nix` says the tree's licence; a Wayland copy that never
returned now takes 0.59 ms; the daemon's answer over the client's 8 MiB
line is cut to whole hits and the terminator counts what was sent (exit 2
and nothing before, 25,890 lines after); the cache folder is one rule in
place of four; a tool with no home says so; the terminal's unix half
answers `Shift+Tab` and gives the terminal back on a `SIGTERM`, on a
pseudo-terminal, as a CI step. The installers own the documents their
record names and nothing else — the uninstall took the user's `docs/`
whole (2 of 2 kept now), the install overwrote a user's `README.md`
without a word (kept and said now), an upgrade kept the documents the
release dropped (taken out now) — the two twins write the same record
byte for byte, a cut download is taken again, and both rules are a gate
(`tools/installer_roundtrip.py`, `tools/check_installer_pins.py`). The
gate's own leftovers in `/tmp` were then read one by one: the daemon's log
test made its folder by hand and left it behind when it failed (the
guard's now, and a reading in the harness holds that no e2e test makes a
folder of its own), and the terminal's unix driver left a session folder
when the program it was told to start was not there (it leaves none now).
The
code of the second part was written through a second pair of hands and
read, compiled and run on both hosts before it was kept; where it was
wrong, the machine's own words went back.

The pass before it (2026-12-15) was a **scoped** pass over
`crates/launcher-windows`, `crates/launcher` and `crates/launcher-x11`:
the tray's face, the menu's title and the menu's words.
The icon refused at the logon had no way back, and the `TaskbarCreated`
handler sat where a sent message never arrives (the pump's dispatch), so
even the restore after an explorer restart had never fired; the broadcast
is now registered unconditionally, kept by the procedure and answered by
the pump, with the refused creation tried again. The menu carries the
product's title (grayed, disabled) on both faces — Windows and X11 — and
the settings.json item says **Edit** in both language columns. The perf
probe killed only the child on timeout and hung past its own bound; it
kills the tree now. And the Wayland portal hotkey's silence ended: each
failure is said on the line under the field with the compositor binding
that works without the portal, `--doctor` reports the session's facts,
and the docs carry both — the native Wayland backend stays deferred by
the owner's decision, with its triggers named. The pass before it (2026-12-02) was a **scoped**
pass: it covered the terminal interface and the code the change touched —
the field's rule (`crates/launcher/src/query.rs`), the terminal's seam
(`bins/search-ui`) and the machine behind it (`bins/rgxy`) — and it closed
things the code contradicted: the field took the bytes of a paste as they
were, the terminal did not answer to the history keys its own panel listed,
the terminal did not say which machine answered the content layer or that
the daemon behind it carries a pack store, the count could vanish from a
narrow terminal, the clock's question put a gone answer back on the
window's line, the counts said one thing and meant another ("1 results"), and the
documents were behind the code (the manual said the window was
Windows-only, the X11 document said the panel had twelve rows, the
manual's flag table left `--cpu` out and the tools' own help did not say
the limit's cap), the terminal's preview read the file on the thread
that draws — a frozen frame behind a read that waited for a share — and
the terminal's `>daemon` said the command instead of starting the daemon
the window starts — and, since §24, on macOS too, where the terminal is
the only launcher and the gate was historical: the tool ships a launchd
agent there, and the one face the host has was the one that could not
start a daemon — and, since §25, the walk's progress line says one
directory in its own number where it said "1 dirs", and, since §26, an
interrupted read of the daemon's socket is no longer reported as a bad
answer from a healthy daemon, with the window a retry is given measured
from what is left of it and not from where the call began. The full
fresh-context review of every tracked contract
is the
[2026-11-07 report](./2026-11-07_DRIFT_REPORT.md) and it still stands for
the contracts this pass did not touch. No drift finding is unresolved and
no verification gap is outstanding: the paste was measured through the
real decoder and the real painter, the daemon's own source was measured
against a daemon that says it has a pack store, the preview was measured
on a pseudo-terminal with a driver of its own (`tools/tui_pty.py`: the
file's line lands with no key pressed between the ask and the answer), the
macOS target was checked where the `dead_code` silence was removed, the
whole gate was run on the Linux box as well as on Windows — the box is how
§26 was found, red at `addc3ec` with "the daemon answered badly:
Interrupted system call", and green after the fix in §27 — and the one
platform limit left open — a legacy conhost in raw mode cannot paste at all
— is the console's own, measured and recorded in the 2026-11-07 report. The
Windows half of the read loop, which §27 recorded as not driven by any
driver, is driven since §28: `tools/tui_conpty.py` puts the interface on a
Windows pseudo-console and measures the preview landing while nobody types,
with the tick at 600 s as its control.

date: 2026-12-26
report: .egm/2026-12-26_DRIFT_REPORT.md
unresolved: 0
decision: .egm/2026-12-26_DRIFT_REPORT.md
