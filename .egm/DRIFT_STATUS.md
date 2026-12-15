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

The report named below is the newest dated pass (2026-12-15): the tray's
face, the menu's title and the menu's words — a **scoped** pass over
`crates/launcher-windows`, `crates/launcher` and `crates/launcher-x11`.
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

date: 2026-12-15
report: .egm/2026-12-15_DRIFT_REPORT.md
unresolved: 0
decision: .egm/2026-12-15_DRIFT_REPORT.md
