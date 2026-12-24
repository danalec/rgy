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

## 9. Keys that do what they say — block 1 of the 0.4.1 QoL audit (commit `ddcbec1`)

The deep recursive audit (`.egm/2026-12-15_DEEP_QOL_AUDIT.md`) opened ~50
findings; the owner said "implement it all for next 0.4.1". Block 1 is the
"a key that does nothing says nothing" sweep plus the CLI's reachable
surface, each measured against the real code before it was changed:

- **I1** — `Shift+Enter` opens the folder when `input.newline` names another
  key (the manual's promise). The newline setting is the user's word and
  wins when it names Shift+Enter; the two real features are reconciled in
  both faces (GUI + TUI) and the docs, not doc-around-bug.
- **I2** — the tab menu's close hint is read from
  `Bindings::shortcuts_of(CloseTab)`, not a literal that drifts.
- **I3/I4** — the help panel names every answered key (multi-select, quick
  tab switch, tab reorder, forward delete, paging included) and the F1
  wording matches what F1 does.
- **I7** — a digit with no tab/result says so (`notice_no_tab` /
  `notice_no_result`) instead of doing nothing in silence.
- **I12** — the help panel's exceptions are named.
- **T1** — panel paging; **T5/T6** — the legend; **T7** — the narrow-split
  notice; **T8** — `Ctrl+P` honours the split setting.
- **C1** — `rgy facts` was documented, parsed and unreachable; it is
  reachable now. **C2** — a typo hint. **C3** — rgxy usage errors exit 2.
  **C4** — one program name. **X8** — the doc pointer.

Contracts and docs reconciled in the same commit (`bins/rgxy`,
`bins/search-ui`, `crates/cli`, `MANUAL.md`, `README.md`, `docs/tui.md`).
I11 (Ctrl+Home/End to the list ends) needs Key-variant decode plumbing on
both platforms and moved to block 6; S4/S5 to block 5; V11 to block 2.

## 10. The contrast gate follows the role's job — block 2 (commit `71053a1`)

**V1, V2, V3 (surface), V11.** The gate used to ask one ratio of every
role; a mark and a word are not the same job. The gate now follows the
role's job: `text`/`dim`/`matched`/`good` are words and meet **4.5:1 on
both** the background and the selected band; `accent` is the mark and
meets **3.0:1 on both**; the band is a surface the eye must find
(**≥1.4:1** against the background); the hairline is neither the
background nor the dim words (**V11**, `dim != border`).
`Theme::wcag_legible` and the `every_template_is_legible` test are the one
rule. **103 constants were lifted across 30 templates** (hue kept,
lightness moved) via `target/lift_palettes.py`; the WARM /
`Colours::WARM` / pixel-test / TUI-midnight / custom-theme-fixture pins
were updated intentionally to the lifted values. The hover role (the
other half of V3) needs mouse-motion enablement and moved to block 6 for
parity. `Theme::wcag_report` is the gate asked as a sentence, the words a
rejected custom theme is told with (§11).

## 11. The X11 paint parity set, the OS theme's holes, and a theme that says why — block 3 (V4, V5, V7, V8, V9, V10)

The audit's "X11 paint parity" campaign: the model already owns every
number X11 recomputes, so the fix is to draw the model's numbers, not to
invent a second set.

- **V4** — the X11 preview drew at 13 units where the model reserved 18.
  `draw_preview_in` now takes the `Layout` and draws at
  `layout.preview_line_height` — the same pitch the pane's height was
  computed from and the Windows face draws with. The dead band at the
  bottom of every X11 preview is gone.
- **V5** — Windows cut preview, context and settings text by character
  count before measuring (`shorten`/`shorten_head`, caps 90/120/24/90).
  The caps are deleted; the drawer takes measured room and ellipsises.
  A settings value keeps the label's own measured width (`label_width`)
  and takes the rest — a 24-character cap killed the value in a wide
  window too.
- **V7** — Windows showed no scrollbar; X11 did. The thumb geometry is
  lifted into `layout::scrollbar_thumb` (the visible share of the track,
  at least twelve units, placed by the scrolled share; `None` when the
  answer fits) and drawn on **both** faces, after the row loop and only
  when no modal panel is open. A bar over a list that fits is drawn by
  neither.
- **V8** — the selected row was a full-bleed square on Windows and an
  inset rounded pill on X11: two products. The inset and radius are the
  model's (`layout::SELECTION_INSET` = 4, `SELECTION_RADIUS` = 8); Windows
  draws them with `fill_round_rect` (stock `DC_BRUSH`, null pen,
  `win::RoundRect` — the platform's arc is twice the model's radius), and
  the marked bar is shaped the same way.
- **V9** — OS light/dark detection had three Linux holes, all closed:
  gsettings `default` follows the GTK theme and is light unless it says
  dark; a bare GTK name (`Adwaita` with no suffix) is the light variant;
  and a cold cache is answered by `prime_system_is_light` — the platform's
  own answer probed once, the same cost the startup prime pays under
  `"auto"` — not a guess of dark. **Limit, said by name:** the macOS
  `defaults` path is cfg-gated and not compiled on this host; its
  non-success→light is the correct macOS semantics (`AppleInterfaceStyle`
  is only set to "Dark" in dark mode, so its absence is light), and it is
  kept rather than changed blind. The spawn-failure edge (a machine with
  no `defaults`) is the residual, named here.
- **V10** — a custom theme that failed the gate disappeared without a
  word. `parse_theme_json_with_reason` asks `Theme::wcag_report` (the
  gate's own sentence) and `load_all_with_problems` names each refused
  file with its reason; `gui.rs` carries the refusals as facts on the line
  under the field. **The override half is closed too:** a colour override
  is the user's word and is kept, but the resolved theme is what the gate
  reads — `gui.rs` diagnoses an override that breaks legibility
  (`colour overrides are hard to read: <reason>`) as a fact, diagnosis not
  refusal. A new test (`an_override_that_breaks_legibility_is_seen_by_the_gate`)
  pins that the gate sees overrides on the resolved theme.

Tests: rgxy 444, launcher 429 (428 + the new override test, 1 ignored),
windows 182, x11 34, search-ui 247 (+1 ignored) + term_oracle 15 — all 0
failed; clippy `-D warnings` on the five crates exit 0. **Negative
control:** with the `text` override application disabled, the new gate
test failed (exit 101); restored, green.

## 12. The Wayland portal can find its session now — block 4 (W1–W8)

The portal hotkey had never worked: the code demanded a session path from
`CreateSession`'s **immediate return**, which is a *Request* handle. The
session arrives later, in `Request.Response`. Every Wayland user was told
"your compositor has no portal" — the wrong cause, sending them to fix a
compositor that is fine.

- **W1** — the flow is the protocol's own, asynchronous. One `gdbus monitor`
  is started **before** the first call and read as a state machine:
  `CreateSession` → await its `Request.Response` (keyed on our
  `handle_token`) for the `session_handle` → `BindShortcuts` → await **its**
  `Response` (a bind's success is its response code, not the call's exit
  status) → watch `GlobalShortcuts.Activated`. `parse_request_response`,
  `extract_session_path`, `response_code` are pure and portable, tested on
  Windows against the portal's signal shape (the immediate request return
  carries no session; a non-zero code is a refusal; another request's
  response is not ours).
- **W2** — the monitor uses **no `--object-path` filter**: the `Activated`
  signal is emitted from the session path, not `/org/freedesktop/portal/
  desktop`, so the old exact-path match rule never fired. `Activated` is
  matched on **our own session path** plus `'toggle'`, so another client's
  shortcut does not fire us.
- **W3** — a Wayland shortcut-launch has no console and the portal's verdict
  arrives after the first frame: the window is raised once at startup
  (`open_at_startup`) so the note on the line under the field is seen.
- **W4** — the monitor's spawn failure is **said** (`NoGdbus`), not
  swallowed; a monitor that ends on its own is said (`PortalLost`, a new
  sentence naming the way out) and retried a bounded number of times (3),
  not left dead for the rest of the session. `stop_global_shortcuts` sets a
  stop flag so a deliberate teardown is not mistaken for a loss.
- **W5** — the session is closed on the way out (`org.freedesktop.portal.
  Session.Close`) so no stale `rgy` binding lingers in the desktop's
  shortcut list after quitting.
- **W6** — `--doctor`'s `wayland` row is worded as what was **observed**
  (gdbus present; the portal is attempted at launch; its bind outcome is on
  the field line), not a vouch for a mechanism the doctor never exercised.
- **W7** — the X11 grab is skipped on a Wayland session: the portal owns the
  hotkey there, and both mechanisms firing would toggle the window twice.
- **W8** — the single-instance claim keys on `WAYLAND_DISPLAY` first
  (`wayland:<name>`), so a launcher started without `DISPLAY` (compositor
  binding, systemd unit, XWayland off) forms the **same** name as one with
  XWayland's `DISPLAY` — one resident launcher, one binding, not a second of
  each. A test holds the same Wayland session to one name either way.

**Block-3 follow-ups (advisor review).** V10's `--doctor` half is closed: a
read-only `theme` row carries the custom themes offered and the ones the
gate refused, each with the gate's sentence. The override note's frame is
localized (`Text::theme_override_hard_to_read`, en/pt) and the decision is
the model's pure `theme::override_legibility_note` (tested: legible → `None`,
illegible → the gate sentence in the frame, hole filled) — the wiring is no
longer an untested `format!`. V9's macOS arm stays a named residual: its
non-success→light is the correct macOS semantics (`AppleInterfaceStyle`
absent = light), cfg-gated and not compiled on this host.

**Verification, said by host.** Windows: the five portable parser tests +
the failure-vocabulary test pass (`cargo test -p rgxy wayland::`), x11 34
(the W8 pin among them), launcher override tests pass; clippy `-D warnings`
on rgxy/launcher/x11 exit 0; fmt 0. **Linux cross-check on the CachyOS box**
(`192.168.0.40`, rustc 1.100.1, re-seeded by bundle — the clone was gone
again; the VM had shut off and was started from Unraid). The cross-check
**caught two real compile defects Windows could not see** (launcher-x11 and
the portal body are cfg-gated): block 3's X11 band passed `SELECTION_RADIUS`
as `i32` where `raster::fill_round_rect` takes `u32` (fixed), and block 4's
bind check called `.success()` on an `Output` instead of `.status.success()`
(fixed). After the fixes: `cargo check -p rgxy --locked` and `cargo clippy
-p rgxy -p rgy-launcher-x11 -p rgy-launcher --all-targets -- -D warnings`
clean; `cargo test` on the box: wayland 5, **x11 147** (the full cfg-gated
X11 suite runs on Linux, not just the portable 34).
**Limit, said by name:** the box's COSMIC portal exposes **no
`GlobalShortcuts` interface** (measured: `gdbus call … Properties.Get …
GlobalShortcuts version` → "No such interface"), so a live bind + activation
could not be exercised here; the parsers are tested against the protocol's
signal shape, and the platform body is compile-checked, not driven against a
live GlobalShortcuts portal. A compositor that offers the interface (e.g. a
recent GNOME/KDE) is what would close the live half.

## 13. The settings layers diagnose alike, and an import stops lying — block 5 (S1–S5)

- **S1** — `settings.json` refused eight keys `settings.tsv` writes. The JSON
  layer now takes `scroll.fast`, `list.sort`, `tabs.plus`, `tabs`, and
  `tab.<n>.label`/`filters` (the `langs`/`sort`/`pinned`/`mode`/`accent`
  subkeys were already taken), with the validators `Settings::set` uses, and
  `template()` documents them. A documented line copied from the TSV into
  the hand-edited layer is no longer refused. A test holds the six keys
  round-tripping and a bad `tabs.plus` still refused.
- **S2** — a broken `settings.json` was invisible in the terminal and green
  in `--doctor`. The window already surfaced `Loaded.problems` (main.rs);
  the terminal now says them on stderr at load (the query store's own
  place), and `--doctor` carries a read-only `json` row naming what the
  hand-edited layer refused.
- **S3** — an import could write `settings.tsv` and then report "nothing was
  written". `save_layered` now answers `io::Result<Vec<String>>`: `Ok(refused)`
  means the file **was written** (the refused list names the keys the JSON
  gained after load; a key held at load is kept silently), `Err` means the
  write failed. `export::apply` answers `Result<String, String>` — `Ok(caveat)`
  on a successful import, and the window wears the new settings and appends
  the caveat instead of claiming nothing happened. Two tests pin it: a held
  key kept silently (empty caveat) and a late JSON key named in the caveat
  with the store still written.
- **S4** — a hand-edited `settings.tsv` got no diagnostics. `Settings::
  parse_with_problems` names a key nobody knows (`overlay.widht`), the way
  the same mistake in JSON is reported; `--doctor`'s `settings` row carries
  them. A value nobody can read still keeps the default — a hand-edited file
  must not have to be perfect.
- **S5** — an empty `settings.tsv` was blamed on a future version and then
  quarantined. `parse` answers the defaults for empty/comment-only text; a
  foreign version header (`# rgy settings v99`) stays unknown, and the
  bundle's settings section still requires the real header explicitly so
  defaults never pass for the user's settings on import. Tests hold empty →
  defaults, foreign header → unknown, and the unknown-key diagnostic.

- **S6** — the bundle carried only two of the launcher's stores. It is now
  **v2** (`# rgy export v2`): `render_full`/`write` carry the usage history
  (`@@rgx usage`, frecency) and the remembered queries (`@@rgx queries`)
  beside the settings and the stars; `parse` reads a v1 or a v2 bundle (a v1
  carries neither and an import leaves the machine's own stores alone), and
  `apply` writes them beside the settings file. Two tests pin the v2
  round-trip and the v1 backward compatibility. **Named follow-up, said by
  name:** the placement `state.json` (Windows-only), the custom theme JSONs,
  `settings.json` itself, and the `.rgyignore` files are not yet bundled —
  `settings.json` is the user's hand-edited layer that wins per key (bundling
  it would fight the held-layer rule), `state.json` is Windows-only
  placement, and the themes/ignore files are many files across the tree
  rather than one store.

Verification: rgxy 450, launcher green, clippy `-D warnings` 0, fmt 0,
contracts 82/0 on the Windows host.

## 14. Keys and the wheel that do what they say — block 6 (I6, I8, I9, T3)

- **I6** — `Esc` hid the window instead of closing a **split** preview: the
  gate was `preview_layout == Overlay`. It is now the preview being open
  (`app.preview().is_some()`), so Esc closes a split preview too, as the
  manual promises.
- **I8** — a focus loss threw the multi-selection away in silence: `hide()`
  called `clear_marks()`. Marks are keyed by path and re-applied on return,
  so `hide()` keeps them; a test holds the count surviving hide/show.
- **I9** — the settings panel stepped one row per keypress with ~30 rows.
  `PageUp`/`PageDown` now page eight at a time, the way the help panel does.
- **T3** — the wheel was dead over every panel. A notch over an open panel
  now scrolls that panel: the help its offset, the settings panel and the
  action menu their highlight, each clamped to its own rows; a test holds
  the panel moving while the hidden list stays.
- **I11** — no key reached the ends of the list (Home/End are the caret's,
  Ctrl+A is taken). `Ctrl+Home`/`Ctrl+End` now select the first/last row on
  both faces: new `Key::CtrlHome`/`CtrlEnd` variants decoded on Windows
  (`VK_HOME`/`VK_END` with Control) and X11 (`XK_Home`/`XK_End` with ctrl),
  the TUI's modified Home/End, and the model's `select_row` (clamps past the
  end, keeps an empty list empty). Tests hold the TUI reaching both ends;
  the X11 half is compile- and clippy-checked on the box (147 tests).

Verification: rgxy 450, launcher green, search-ui wheel + Ctrl+Home/End
tests green, clippy `-D warnings` 0, fmt 0 on the Windows host; X11 147 on
the box. Block 6 continues (T2 split scroll, T4 preview selection, T9 wrap,
T10 browse worker, I5 mouse multi-select, I10 X11 placement, V6 font
fallback, the hover role; T11's glob escape is speculative — the daemon's
glob convention is not yet verified).

## 15. The two faces say the same thing — block 8 (X1, X2, X4)

- **X1** — the terminal claimed an answer was whole when it was cut, and
  could not name the question it found nothing for ("0 results" vs the
  window's "no results for “zebra”"; "50 resultados" vs "50 shown · there
  are more"). One helper now owns the sentence —
  `rgy_launcher::answer_count_sentence(matches, limit, partial, question,
  lang)`: a first phase is "still looking", a miss names the question, a
  whole answer is its count, a capped one says there is more. The window's
  line under the field and the terminal's footer both draw it; a test holds
  the four cases.
- **X2** — the terminal's empty-field prose ("every keystroke is a whole-disk
  search") never told a terminal user that `>` commands or the `/` palette
  exist, while the window's `empty_hint` names them. The terminal prose now
  names `> commands · / palette · F1 keys` in both columns.
- **X4** — `[cloud]` and `TV` were painted literals outside the vocabulary,
  so a Portuguese reader met unexplained English on every face. They are now
  vocabulary words (`cloud_tag` → `[cloud]`/`[nuvem]`, `pack_store_mark` →
  `TV`), drawn from the one table by the window, the X11 renderer and the
  terminal alike.

Verification: rgxy 450, launcher + search-ui green, clippy `-D warnings` 0,
fmt 0 on Windows; X11 147 + clippy on the box. The rest of block 8 (X3 one
help table, X5 terminal `+`, X6 settings-panel parity, X7 preview details)
and the larger block-6/7 findings remain in the audit backlog
(`.egm/2026-12-15_DEEP_QOL_AUDIT.md`).

## 16. The help names the whole accepted surface — block 7 (C5)

`searchctl`'s `usage()` left a large accepted surface undocumented: the
model-install flags (`--digest --dim --kind --tokenizer --pooling --pad-id
--max-tokens --query-prefix --passage-prefix --languages`), the consent
family (`--yes --allow-network --allow-share --address --peer --no-rerank`),
six MCP-hardening flags (`--mcp-max-frame-bytes --mcp-max-inline-bytes
--mcp-no-adapters --mcp-redact-secrets --mcp-no-redact-secrets
--mcp-allow-sensitive-files`), and three of the seven `tv` verbs (`compact
seal hot-tail`). All are now named, in the one help text; a test holds the
surface named, because a help that lies about a flag is worse than no help.
Text only — no behaviour changed. Verification: rgy-cli usage tests green,
clippy `-D warnings` 0, fmt 0.

## 17. Release 0.4.1

The quality-of-life audit (`.egm/2026-12-15_DEEP_QOL_AUDIT.md`) is implemented
as gated blocks and released as **0.4.1**. Blocks 1–5 are complete; blocks 6,
7 and 8 landed their clean, high-value findings (I6/I8/I9/T3/I11, C5,
X1/X2/X4). The larger platform-heavy findings that remain (V6 font fallback,
T4 preview selection, T10 browse worker, I5 mouse multi-select, I10 X11
placement, X3 one help table, X5/X6/X7, C6/C7/C8/C9) stay tracked in the audit
backlog — named, not hidden.

The version bump moved every manifest, the requirement lines, `Cargo.lock`
and the installer pins to 0.4.1 together (`scripts/bump-version.py 0.4.1`,
`--check` says "nothing to change"); `docs/release-0.4.1.md` is the changelog
page `version.sh` resolves; README/MANUAL name the new release (the `rgx`
engine stays 0.4.0, unchanged). Two stale tests the full gate caught were
reconciled to the contracts the audit changed: the e2e unknown-option exit
code (C3: usage errors are 2) and the empty-`settings.tsv` parse (S5: the
defaults, not a future version); the terminal's empty-field prose was kept
short enough to survive the footer's width budget (X2).

Gate (Windows host, resident launcher stopped): **gate=0** — fmt 0,
contracts 82/0, clippy `-D warnings` 0, build 0, **test 0 — 5080 passed,
0 failed, 16 ignored, 111 suites**, names 0 (p90=235 us at 10000 names,
budget 2.00 ms), perf 0 (**p50=60 ms, p99=95 ms, n=20, budget 250 ms**).
One vendored-archive test (`decompress_tar_gz_extract_stream_parity_and_early_halt`,
a crate this release does not touch) is flaky under parallel load and passed
on the green run and in isolation; the perf probe's earlier timeouts were the
machine's Windows servicing (`TiWorker`/`TrustedInstaller`) holding `reg.exe`,
and it measured clean once servicing quieted. The Linux box cross-check
(CachyOS, re-seeded by bundle to the release commit) is **gate=0** too —
fmt/contracts/clippy/build 0, **test 0 — 4921 passed, 0 failed, 15 ignored,
112 suites**, names 0 (p90=342 us); its perf step is skipped by the gate's own
rule (the ssh session has no display, and the probe opens a window).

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
- `crates/launcher/src/EGM.md` — the contrast gate follows the role's job
  and the lifted palettes (§10); `SELECTION_INSET`/`SELECTION_RADIUS`,
  `scrollbar_thumb` and `wcag_report` (§11).
- `crates/launcher-windows/src/EGM.md` — the inset rounded band and shaped
  marked bar (`fill_round_rect`, `NULL_PEN`, `RoundRect`), the scrollbar
  after the row loop gated on no panel, and the settings value's measured
  room (§11).
- `crates/launcher-x11/src/EGM.md` — the band's model shape, the scrollbar
  on the model's thumb rule, and `draw_preview_in` at
  `layout.preview_line_height` (§11).
- `bins/rgxy/src/EGM.md` — the OS theme's no-dark-by-default holes and the
  custom-theme refusal reason + override diagnosis (§11).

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
- Block 3 (§11), Windows host: `cargo clippy -p rgy-launcher-windows -p
  rgy-launcher-x11 -p rgy-launcher -p rgxy -p rgy-search-ui --release
  --all-targets -- -D warnings` exit 0; `cargo test` on the same five
  crates: rgxy 444, launcher 429 (1 ignored), windows 182, x11 34,
  search-ui 247 (1 ignored) + term_oracle 15 — 0 failed. Contracts
  reindexed 82/0. Negative control for the override gate: red (exit 101)
  with the `text` override disabled, green restored. The full gate
  (`scripts/gate.ps1`) and the Linux-box cross-check run at the 0.4.1
  release step, not per block.
