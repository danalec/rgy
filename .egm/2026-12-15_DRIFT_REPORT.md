# EGM drift report — 2026-12-15 (the tray's face, the menu's title, the menu's words)

Direction: both. The pass began with the owner's report that the launcher's
notification-area icon had stopped appearing, found the defect live on the
Windows host, and fixed it — and found a second defect inside the first
fix's own territory: the code that was supposed to put the icon back after
an explorer restart had never been able to fire. The menu the right button
opens gained the product's title and one of its items was renamed, both at
the owner's request. The contracts that describe the touched code are
corrected here and in the tree; `MANUAL.md` is corrected where it lives.

This is a **scoped** pass: it covers the contracts of the code the change
touched — `crates/launcher-windows`, `crates/launcher` (the vocabulary),
`crates/launcher-x11` (the shared labels) — and the documents that describe
them. The full fresh-context review of every tracked contract is the
[2026-11-07 report](./2026-11-07_DRIFT_REPORT.md) and it still stands for
the contracts this pass did not touch.

`DRIFT_STATUS.md` names this report; `unresolved: 0` means no drift finding
and no verification gap is outstanding.

## 1. The icon was refused at the logon and nothing tried again

**Found, measured, and fixed.** The resident launcher creates its tray icon
once, at the window's birth (`window.rs`, `Window::new` → `tray.rs`,
`Tray::new` → `Shell_NotifyIconW(NIM_ADD)`). When the shell refuses, the
reason is kept (`tray_error`) and the launcher runs without its face — a
deliberate degradation, because the hotkey does not go through the
notification area. But there was **no way back**: no retry, and the
`TaskbarCreated` listener only existed when the tray had been created
successfully.

Measured live on the Windows host (2026-12-15, before the fix):

- UI Automation sweeps of the promoted taskbar area **and** the opened
  overflow flyout found no rgxy button, while other programs' icons were
  there (the positive control).
- The rgxy process (PID 7100) was alive since the logon of 2026-12-14
  19:30:17, its hidden `rgyxyWindow` present; `explorer.exe` started at
  19:30:19 — **two seconds after the launcher** — and had not restarted
  since (same PID), so no explorer restart had dropped the icon.
- The shell's own record
  (`HKCU\Control Panel\NotifyIconSettings\13210730453337667208`, the
  installed `rgxy.exe`) carries `IsPromoted=1` and an `IconSnapshot` — the
  icon had been shown in earlier sessions — and its last write was
  **2026-12-08 21:38:48**: the icon had not been registered in this
  session.
- The only `NIM_DELETE` in the code is `Tray::drop`, and the window was
  alive; no code path had removed the icon.

The consistent cause: the logon's autostart beat the taskbar to the screen,
`NIM_ADD` was refused while the notification area did not exist yet, and
the launcher stayed faceless for the whole session. The immediate remedy
was measured too: the old instance was stopped, the task `rgy-rgxy` started
a new one with explorer up, and the UIA sweep found
`rgxy — search files, apps or commands` in the promoted area.

Honest limit: `tray_error` cannot be read from inside a running process, so
the refusal at this session's start is an inference sustained by the
measurements above, not a read of the live state. The fix's regression test
reproduces the refusal itself (§2).

Side finding, recorded: the 0.4.0 MSI of 2026-12-15 03:52 replaced the
binaries under the running process — `QueryFullProcessImageName` showed PID
7100's image as `C:\Config.Msi\25751c2.rbf`, the rollback rename of the old
`rgxy.exe`. The running launcher was therefore the pre-0.4.0 build; the
tray defect predates the install (the icon key's last write is 08/12) and
the no-retry pattern has been in the code since 0.1.2 (`git log -S
tray_error`), so the attribution holds for either build.

## 2. The restore path was dead code: a sent message never reaches the queue

**Found while fixing §1, measured, and fixed.** The existing
`TaskbarCreated` handler sat in the pump's `dispatch` — but the shell
**sends** the broadcast (SendMessageTimeout to every top-level window), it
does not post it. A sent message is delivered inside the window procedure
and never comes out of the message queue, so the handler could never fire:
even a successful icon was never put back after an explorer restart. The
code's own `WM_TRAY` handling already knew this rule (the procedure keeps
the click in `State`, the pump answers it); the broadcast had not been
given the same shape.

The fix, one rule in the house's own pattern:

- `TaskbarCreated` is registered at the window's birth **whether or not the
  icon was taken**, and the number lives in `State`
  (`taskbar_created`), where the procedure can reach it.
- The procedure recognises it (`is_taskbar_created`, guarding zero so a
  `WM_NULL` nudge is never read as the broadcast), keeps a flag
  (`taskbar_made`) and posts `WM_NULL` to wake the pump — exactly the
  `tray_click` shape.
- The pump takes the flag and calls `Window::taskbar_was_made`: with an
  icon, `Tray::restore`; without one, `Tray::new` again **in the window's
  own language**, clearing `tray_error` when the shell takes the icon and
  keeping the new reason when it refuses again.
- The dead handler in `dispatch` is removed; `Tray` no longer carries the
  message number (it was the window's to register, not the icon's).
- The tray's creation is a free parameter of the builder
  (`Window::with_tray`), the house's seam for a platform answer: a test
  hands in the refusal the shell gives a start that beats the taskbar, and
  watches the recovery — not a state fabricated after the fact.

Regression tests (`crates/launcher-windows/src/window.rs`):

- `a_refused_icon_comes_back_when_the_taskbar_is_made` — refused start, the
  broadcast **sent** with `SendMessageW` (the shell's own way), the real
  pump run to `WM_QUIT`: the icon must exist and the refusal be cleared.
- `the_taskbar_message_is_the_shell_own` — the registered number equals
  `RegisterWindowMessageW("TaskbarCreated")`, never a hard-coded one.
- `a_taken_icon_is_put_back_when_the_taskbar_is_made` — the restore branch
  keeps the one tray the window had.

**Negative control** (the gate must be able to fail): with the fix disabled
(`is_taskbar_created` forced to `false`, the old fall-through behaviour),
`a_refused_icon_comes_back_when_the_taskbar_is_made` failed with
`the icon was made when the taskbar came: Some("the notification area
refused the icon")`, exit 101. Restored, it passes. The test drives the
sent-message path end to end — procedure, flag, pump, real `NIM_ADD` — so
a handler placed only in the dispatch would leave it red.

Limit: the retry creates the icon for real, so the test passes only where a
notification area exists to take it (the suite already requires a live
desktop for the window tests). The logon race itself was not re-enacted
(killing explorer is not a test); the refusal is handed in through the
seam and the broadcast is the platform's own message.

## 3. The menu says which program it belongs to

**Requested by the owner, implemented.** The right-button menu's first
line is now the product's name — **rgy** — grayed and disabled
(`MF_STRING | MF_GRAYED | MF_DISABLED`, id 0), the way other programs'
tray menus carry their title. A title is not a command: `TrackPopupMenu`
with `TPM_RETURNCMD` never answers a disabled item, so the title can never
come back as a choice, and the four commands keep their ids 1..4.

The menu's construction is extracted (`tray.rs`, `menu_items`) so a test
can read back the menu **the platform holds** — words and flags — without
opening it on the user's screen:
`the_menu_has_a_title_and_the_four_commands` (5 items; item 0 "rgy",
grayed and disabled; the four commands choosable) and
`the_menu_speaks_the_sessions_language` (the Portuguese column). Negative
control: with the title line removed, the count test failed (left 4, right
5), exit 101; restored, it passes.

The title is the vocabulary's (`tray_title`, the same in both columns —
the product's name does not translate).

**Both faces carry it.** The X11 menu (`crates/launcher-x11/src/tray.rs`)
gained the same title row: `MENU_LABELS` holds five labels (the title
first), the popup is 220x150 so five 30-pixel rows fit, the title is drawn
dim (`0x808080`) against the commands' white, and the click mapping is a
pure function (`command_of_row`): row 0 chooses **nothing** — a click on
the title dismisses the menu, the same answer the Windows disabled title
gives — and rows 1..4 are the four commands. `row_of` clamps to the five
rows. The mapping is tested without a display (`the_title_is_not_a_command`,
`row_of_selects_and_clamps` updated), the way `menu_event` already was.
Verified on this host with `cargo check` and `cargo clippy --all-targets
-- -D warnings` for `x86_64-unknown-linux-gnu` (both exit 0). The crate's
portable half — the key vocabulary, the geometry, the row mapping — is
compiled and tested on **every** host by the crate's own design, so the
new `command_of_row` / `row_of` tests run in the Windows suite too; only
the Xlib-calling bodies need the Linux box or the CI's ubuntu rows.

## 4. The item says what the user goes there to do

**Requested by the owner, implemented.** "Open settings.json" is now
**"Edit settings.json"** (Portuguese: "Editar settings.json") — the file
opens in the system's editor, and the item says what the user goes there
to do. The vocabulary key follows the word: `tray_open_json` →
`tray_edit_json` (`crates/launcher/src/text.rs`), with both backends'
uses updated (`launcher-windows/src/tray.rs`, `launcher-x11/src/tray.rs`,
including the X11 `MENU_LABELS` defaults). `MANUAL.md`'s menu sentence
carries the title and the new word.

Left unchanged, by name: the settings-panel row `settings_open_json`
("open settings.json") — a different surface the request did not name —
and `Command::OpenSettingsJson` / `Event::OpenSettingsJson`, which name
the action (open the file in the editor), not the label, and are referenced
across the contracts and both faces.

## 5. Documents that had drifted behind the code

Found while giving the X11 menu its title, all corrected in this pass:

- `crates/launcher-x11/src/EGM.md` said the tray's `XFillRectangles`
  "draws three menu labels once"; the menu has had four commands since
  the settings.json item existed, and now carries the title too. The
  sentence says the title and four command labels.
- `tray.rs`'s `open_menu` doc said "180x90 so three 30-pixel rows fit"
  while the code drew 220x120 with four rows; it now says 220x150 with
  the title and four command rows, which is what the code draws.
- `MENU_LABELS`' doc said "the three labels" / "the three pointers" for
  an array of four (now five); the test's doc said "the three items" for
  four commands. Both say what the code holds.
- `docs/x11-gui.md` described "a three-item menu: Search, Settings, Quit"
  — the settings.json item was missing entirely. It now describes the
  five-row menu with the dimmed title.

## 6. The perf probe hung past its own timeout

**Found while gating this pass, measured, and fixed (the probe); the
launcher-side half is handed to the QoL audit by name.**

The probe (`scripts/check-perf.py`) ran `subprocess.run(..., timeout=60)`.
On Windows, `run()` kills only the child on timeout and then drains the
captured pipes itself — and the probe's start-up path shells out to the
platform's tools (`reg query`, through `rgy_autostart::windows::machine_value`).
Measured twice on 2026-12-15: a `reg.exe` query blocked (Windows servicing
was active — TrustedInstaller/TiWorker), outlived the killed probe, and
held the gate for minutes past its own 60 s timeout. A direct query at
the same moments answered in 0.02–0.03 s: the block is intermittent and
environmental, but a gate that can hang forever is the probe's defect,
not the environment's.

The fix: `Popen` + `communicate(timeout)`; on timeout, kill the whole
process tree (`taskkill /T /F` on Windows, `killpg` on the unix hosts),
then drain with a bound of its own (10 s) so a surviving grandchild can
never hang the gate; the probe's stdin is the null device. Verified: the
fixed probe completed and measured (p50=63 ms, p99=68 ms, n=5, exit 0).
The pre-fix hang was observed twice; a stuck `reg.exe` cannot be summoned
on demand, so the tree-kill's negative control is the observed hang itself
rather than an injected one — said here rather than claimed.

The launcher-side observation, **open and handed to the QoL audit**:
`bins/rgxy/src/gui.rs:1748` calls `register_launcher::has_service()`
**synchronously on the window-up path** — an unbounded external-tool call
inside the measured start-up (and inside every real user's start-up). A
hung `reg.exe` there is a launcher that never opens. The first-run fact it
feeds does not need to block the first frame; the fix (off the critical
path, bounded, or cached) belongs to the audit pass, with its own test.

## 7. The Wayland hotkey's silence, ended (interim hardening)

**Requested by the owner after the feasibility analysis, implemented.**
The analysis of a pure Wayland backend (no_std, everything from scratch)
concluded: not worth it now — the real pains are the silent portal failure
and the tray's absence, and a native backend is a permanent third face
under the parity rule. The owner chose the interim hardening.

Before: `wayland.rs` registered the `GlobalShortcuts` portal hotkey
best-effort and **silently** — no `gdbus`, no portal, or a refused bind
left the user with a dead hotkey and no reason. Now:

- `PortalFailure` (no gdbus / no portal / bind refused) and the pure
  `failure_note` mapping: each failure has its own sentence in the
  vocabulary (`wayland_no_gdbus`, `wayland_no_portal`, `wayland_bind_refused`,
  both columns), and **every sentence names the way out** — bind
  `rgxy --toggle` in the compositor. The note arrives on the notes channel
  (the line under the field) and on stderr; success says nothing.
- The registration moved into `gui::run`, where the notes channel lives,
  guarded by `owns_claim` (only the claim's holder binds the session's
  toggle) and the hook option; the guard stops the monitor when the loop
  ends — the same lifetime the main-loop guard had.
- `--doctor` gained a `wayland` note row on Linux (`wayland_note`, pure
  and tested on every host): session, mechanism, and whether `gdbus` is
  on the PATH — a read-only look, no process spawned.
- Docs: `docs/x11-gui.md` gained a "Wayland sessions" section (portal
  hotkey, XEmbed tray limits, the doctor row); `MANUAL.md` carries the
  same facts beside the tray paragraph.

Tests: `every_portal_failure_names_the_way_out` (three failures × two
languages, each names `rgxy --toggle`, three distinct sentences),
`the_wayland_note_names_the_mechanism_and_the_way_out`. Verified:
`cargo test -p rgxy -p rgy-launcher` — 441 + 426 passed, 0 failed;
`cargo check` and `cargo clippy --all-targets -- -D warnings` for
`x86_64-unknown-linux-gnu` exit 0 (the cfg-gated bodies this host does
not compile). The full gate on this tree: fmt=0, contracts=0, clippy=0,
build=0, **test=0 — 5061 passed, 0 failed, 16 ignored, 111 suites**,
names=0 (p90=126 us). The gate's perf step hit the environmental
`reg.exe` block again (Windows servicing active) and the fixed probe
aborted the stuck sample cleanly at its bound — "the probe did not
finish in 60 s", no hang; the immediate re-measurement with the launcher
still stopped passed: **p50=78 ms, p99=109 ms, n=5, budget 250 ms,
exit 0**.

Limits, said by name: the portal path itself was not driven against a
live Wayland compositor in this pass (the Windows host has none); the
failure mapping and the wiring are what the tests hold. Compositor
support for the GlobalShortcuts portal varies and was not re-verified
here — the doctor row and the note's way out exist precisely for that.
The native backend (options B/C of the analysis) stays deferred; the
triggers are named in the analysis delivered to the owner.

## 8. The startup's unbounded registry call, and the logon's wasted round-trip (A1, A2, A3)

**The QoL audit's open findings, implemented at the owner's direction
("implement them all").**

**A1 — the window-up path no longer waits for the registry.**
`gui.rs` called `register_launcher::has_service()` synchronously while
building the first frame — a `reg.exe` round-trip with no bound, measured
twice hanging for minutes under Windows servicing (§6). The first-run
fact it feeds is now two halves: the stores' absence is read once at
start-up (cheap filesystem checks), and the service fact travels on its
own thread over a channel; `take_service_fact` completes the line when it
lands (`first_index = stores_absent && service`), called from `handle`
beside the other machine-fact takes. Until the answer lands the line says
what it would say with no service — the window opens now, and a first
run's wording corrects itself a moment later. Non-Windows hosts send
`false` on the same channel: one shape, every host.

**A2 — an entry already there ends the question.** `ensure` gathered all
three facts before deciding, paying two registry round-trips every logon
even when the entry exists and the decision is provably `Nothing`.
`ensure_asked` takes the facts as closures and returns `None` the moment
`registered()` answers true — the service is never asked. The seam is the
house's: a test hands in a service closure that panics if called, and
proves it is not.

**A3 — the perf measurement survives a busy machine.** With A1 landed the
smoke path makes no synchronous external call, and the full 20-sample
gate run completed: **p50=35 ms, p99=46 ms, n=20, budget 250 ms, perf=0**
— faster than the pre-fix measurements (p50 63–78 ms), the registry
round-trip gone from the window-up path. The whole gate: **gate=0 —
5064 passed, 0 failed, 16 ignored, 111 suites**, fmt/contracts/clippy/
build/names all 0.

Tests (3 new, `cargo test -p rgxy`: 444 passed, 0 failed):
`the_service_fact_completes_the_first_run_line` (the fact late, absent,
and the stores-present case; nothing on the channel changes nothing),
`an_entry_that_is_there_asks_nothing_further` (the service closure panics
if asked), `a_missing_entry_asks_the_service`. **Negative controls:** with
the fact-correction disabled and the short-circuit removed, both gates
failed (exit 101); restored, green. Clippy `-D warnings` host and
`x86_64-unknown-linux-gnu`: exit 0.

Limits, said by name: a first run's line can show the no-service wording
for the moment before the fact lands — the trade is a window that opens
now instead of a line that is right immediately and a window that may
never open; `ensure` still reads the registry on its own background
thread (off the window-up path), so a held `reg.exe` can still delay the
login-entry decision, not the window.

## Contracts updated

- `crates/launcher-windows/src/EGM.md` — the menu's title and words
  (`menu_items`), and the `TaskbarCreated` rule (registered unconditionally,
  sent-not-posted, procedure flag, pump answer, retry in the window's
  language).
- `crates/launcher-windows/EGM.md` — the invariant: the icon survives the
  logon race; the menu's title; the Edit word.
- `crates/launcher/src/EGM.md` — the notification-area words, including
  `tray_title` and `tray_edit_json`.
- `crates/launcher-x11/src/EGM.md` — the title and four command labels
  (§5).
- `docs/x11-gui.md` — the five-row menu with the dimmed title (§5), and
  the "Wayland sessions" section (§7).
- `bins/rgxy/src/EGM.md` — the doctor's `wayland` row and the portal
  failure rule (§7); the first-run fact off the window-up path and the
  entry short-circuit (§8).
- `crates/launcher/src/EGM.md` — the Wayland words (§7).
- `MANUAL.md` — the tray menu sentence (title, Edit, and the logon-race
  recovery). It travels inside the release archives; the next release
  carries the new sentence, and the publish digest guard is the check that
  the archives and the tree agree.

## Verification

- `cargo clippy -p rgy-launcher-windows -p rgy-launcher --all-targets -- -D warnings`: exit 0.
- `cargo test -p rgy-launcher-windows -p rgy-launcher`: 183 + 426 passed,
  0 failed (1 ignored, pre-existing), including the five new tests.
- Negative controls: §2 and §3, both red with the defect injected (exit
  101), green restored.
- The full gate (`scripts/gate.ps1`: fmt, contracts, clippy, build, test,
  names, perf), first run on the Windows host with the resident launcher
  up: fmt=0, contracts=0 (82/0), clippy=0, build=0, **test=0 — 5059
  passed, 0 failed, 16 ignored, 111 suites**, names=0 (p90=141 us at
  10000 names, budget 2.00 ms). perf=2: the startup probe (`rgxy --smoke`)
  answers 1 when another launcher holds the session claim — "the launcher
  is already running" — so the budget could not be measured beside the
  resident launcher. That is the probe's own rule, not a defect of the
  change.
- The gate was re-run on the final tree (X11 parity included) with the
  launcher stopped: fmt=0, contracts=0, clippy=0, build=0, **test=0 —
  5059 passed, 0 failed, 16 ignored, 111 suites** (the X11 portable-half
  tests among them), names=0 (p90=148 us). The perf step could not
  complete: a `reg.exe` query the probe's own start-up path spawns hung
  twice, outliving the probe (§6). With the probe fixed, the budget was
  measured: **p50=63 ms, p99=68 ms, n=5, budget 250 ms, exit 0** (single
  samples beforehand: 54 ms and 76 ms). The 20-sample gate run was not
  repeated while Windows servicing (TrustedInstaller/TiWorker) was active
  on the machine; the 5-sample run is the recorded measurement, and the
  shortfall in samples is said here rather than hidden.
- The launcher was restarted through its own task afterwards and the
  icon measured present in the promoted tray (UIA), PID 40948 at 07:29.
- Live remedy measured before the code change: the restarted launcher's
  icon present in the promoted tray (UIA), the new process's image the
  installed `C:\Program Files\rgy\rgxy.exe`.
- The fixed build was then installed locally (owner-approved, elevated):
  `rgxy.exe` replaced with a SHA-256 match against the gate's build, the
  0.4.0 image kept as `rgxy.exe.bak-0.4.0`, `MANUAL.md` updated beside it;
  the launcher restarted through its own task and the icon measured
  present again (PID 36660, image the installed path). The other binaries
  were untouched — the passes changed only what links into `rgxy`.
