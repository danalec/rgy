# tools

## Overview
Fifteen standalone Python tools, counted on 2026-12-26. They are not a
library and share no package: each is a script run directly. The set covers
Windows console Ctrl-C probing (`interrupt_probe.py`), FreeBSD VM serial
console boot and command dispatch (`bootstrap_serial.py`, `console_cmd.py`),
cold-vs-warm name-index benchmarks and calibration (`phase1_bench.py`,
`calibrate_bench.py`), smoke tests of the launcher and the daemon's second
layer (`smoke_rgxy.py`, `smoke_second_layer.py`), the pseudo-terminal
driver for the terminal probe (`vtprobe_pty.py`), the two drivers of
the terminal interface's own read loop — the unix one on a pseudo-terminal
(`tui_pty.py`) and the Windows one on a pseudo-console
(`tui_conpty.py`) —, the unix half's own driver (`tui_unix_pty.py`), the
tray probe of the X11 launcher (`tray_sni_probe.py`), and the two gates of
the installers: the pin comparison against the publishers
(`check_installer_pins.py`) and the round trip that drives the real
installers against a fake release (`installer_roundtrip.py`). They spawn
binaries and VMs, open sockets and write
temporary files; nothing here is imported by the product.

## Interface
- `interrupt_probe.py`: `main()` and `CTRL_BREAK_EVENT = 1` —
  `[interrupt_probe.py:CTRL_BREAK_EVENT]`, `[interrupt_probe.py:main()]`.
- `console_cmd.py`: `main()` and `CONSOLE = ("127.0.0.1", 4444)` —
  `[console_cmd.py:CONSOLE]`, `[console_cmd.py:main()]`.
- `bootstrap_serial.py`: `Console` (with `expect()` and `sendline()`),
  `uefi_firmware()`, `start_qemu()`, `connect_console()`, `main()` —
  `[bootstrap_serial.py:Console]`, `[bootstrap_serial.py:start_qemu()]`, `[bootstrap_serial.py:connect_console()]`.
- `calibrate_bench.py`: `count()`, `BIN`, `CANDIDATES` —
  `[calibrate_bench.py:count()]`, `[calibrate_bench.py:BIN]`.
- `phase1_bench.py`: `run()`, `stat()`, `BIN`, `ENTRIES`, `REUSED`,
  `COLD_RUNS`, `WARM_RUNS` — `[phase1_bench.py:ENTRIES]`, `[phase1_bench.py:REUSED]`, `[phase1_bench.py:stat()]`.
- `smoke_rgxy.py`: `ask()`, `pipe`, `server`, `launcher` —
  `[smoke_rgxy.py:ask()]`.
- `smoke_second_layer.py`: `requests` (the `search` / `grep-scoped` JSON op
  list) and `payload` — `[smoke_second_layer.py:requests]`.
- `vtprobe_pty.py`: `drive()`, `main()`, `LOG`, `BURST`, `ESCAPE`,
  `EXPECTED_PRESSES` — `[vtprobe_pty.py:drive()]`, `[vtprobe_pty.py:BURST]`.
- `tui_pty.py`: `drive()`, `main()`, `Screen`, `NAME`, `LINE`, `ROWS`,
  `COLS` — `[tui_pty.py:drive()]`, `[tui_pty.py:Screen]`.
- `tui_conpty.py`: `drive()`, `main()`, `Console`, `on_console()`,
  `descendants()`, `a_job_that_dies_with_its_owner()`, `NAME`, `LINE`,
  `ROWS`, `COLS` — `[tui_conpty.py:drive()]`,
  `[tui_conpty.py:on_console()]`, `[tui_conpty.py:Console]`.
- `tui_unix_pty.py`: `main()`, `question_backtab()`, `question_exit_box()`,
  `question_sigterm()`, `active_category()`, `strip()`, `BACKTAB`,
  `LEAVE_ALT_SCREEN`, `ROWS`, `COLS` — `[tui_unix_pty.py:main()]`,
  `[tui_unix_pty.py:question_backtab()]`,
  `[tui_unix_pty.py:question_sigterm()]`, `[tui_unix_pty.py:BACKTAB]`.

- `tray_sni_probe.py`: `main()`, `Stage`, `Keeper`, `Host`, `Silence`, `xlib()`, `QUESTIONS` — `[tray_sni_probe.py:main()]`, `[tray_sni_probe.py:Stage]`, `[tray_sni_probe.py:Keeper]`.
- `check_installer_pins.py`: `main()` — `[check_installer_pins.py:main()]`.
- `installer_roundtrip.py`: `main()`, `build_release()`, `archive_files()`, `asset_names()`, `start_server()`, `run()`, `installer_cmd()` — `[installer_roundtrip.py:main()]`, `[installer_roundtrip.py:build_release()]`, `[installer_roundtrip.py:run()]`.
## Invariants
- `interrupt_probe.py` treats exit code `2` as the clean cancel and
  `0xC000013A` as the default handler (a failed handler) —
  `[interrupt_probe.py:proc.returncode == 2]`.
- `console_cmd.py` captures output by idle (three seconds of silence), not by
  a prompt — `[console_cmd.py:main()]`.
- `bootstrap_serial.py` exposes the serial console as a TCP socket on
  `127.0.0.1:4444` so it outlives the script, prefers WHPX and only falls
  back to TCG with a loud warning — `[bootstrap_serial.py:CONSOLE]`, `[bootstrap_serial.py:start_qemu()]`.
- `phase1_bench.py` uses `--reindex` for cold runs, requires an index-reuse
  line (`REUSED`) or exits, and compares cold/warm medians —
  `[phase1_bench.py:--reindex]`, `[phase1_bench.py:REUSED]`.
- `calibrate_bench.py` caps a tree count at `400_000` entries so a huge tree
  costs little — `[calibrate_bench.py:count()]`.
- `smoke_rgxy.py` starts its own daemon on a private named pipe so it does not
  talk to the developer's own daemon — `[smoke_rgxy.py:pipe]`.
- Each smoke test removes the temporary tree it created —
  `[smoke_second_layer.py:shutil.rmtree()]`.
- `vtprobe_pty.py` writes the bracketed-paste burst into the master side of
  a pseudo-terminal and reads the probe's log back: a pass is every
  character of the burst arriving together with the line break as
  `Char('\\r')` and no `Enter` at all, and the script's last line says
  which happened and its exit code carries the answer —
  `[vtprobe_pty.py:BURST]`, `[vtprobe_pty.py:EXPECTED_PRESSES]`. The
  `terminal-paste` job in `.github/workflows/ci.yml` runs this on
  `ubuntu-24.04` and `macos-15-intel`, so the check is a gate rather than a
  procedure; the Windows halves of the same question need a real console
  and a real paste, and stay recorded with their measurements.
- `tui_pty.py` and `tui_conpty.py` ask the terminal interface's read loop
  one question on a terminal of their own: does a preview read on the
  machine's thread land while nobody types? A pass is the keys arriving,
  the panel saying it is reading, and the file's line in the frame with no
  key pressed between the ask and the answer —
  `[tui_pty.py:drive()]`, `[tui_conpty.py:drive()]`. The frame is also
  checked before the ask (`nothing_before_asking`), so the detector can say
  no; the unix driver has a `--fifo` mode in which the read never answers,
  which is the control that measured the defect, and the Windows driver's
  control is the tick itself: at 600 s the preview does not land. A resize
  while idle is printed by both and is not evidence of the tick — a resize
  wakes the loop by itself.
- `tui_conpty.py` hands the console to the program it runs instead of
  letting it inherit the driver's pipes: a process created on a
  pseudo-console inherits the standard handles of the process that created
  it, and the interface asks `stdout().is_terminal()` before it draws
  anything — measured, the child writes to `CON` and the text arrives on the
  pseudo-console's pipe while its plain stdout goes to the driver's own.
  The console's own handles (`CONIN$`, `CONOUT$`) are therefore opened,
  made the standard handles and handed over —
  `[tui_conpty.py:on_console()]`. The program is a grandchild of the driver
  and dies with it: it is started in a job object whose members are killed
  when the handle closes
  (`[tui_conpty.py:a_job_that_dies_with_its_owner()]`), the driver sweeps
  what is left (`[tui_conpty.py:descendants()]`), and the count of leftovers
  is part of the printed answer.
- `tui_unix_pty.py` asks the terminal interface's unix half the two
  questions a unit test cannot answer, each in a session of its own (a
  private folder, a private home, a private endpoint nothing listens on,
  and a window size set on the slave before the child starts — a
  pseudo-terminal is born 0×0 and the interface draws no frame into a
  terminal with no size). Does `ESC [ Z` — `[tui_unix_pty.py:BACKTAB]`,
  Shift+Tab on every unix terminal — step the settings panel's category
  backwards (`[tui_unix_pty.py:question_backtab()]`)? And does the terminal
  come back cooked when the interface dies from outside
  (`[tui_unix_pty.py:question_sigterm()]`)? The control is the interface's
  own exit box (`[tui_unix_pty.py:question_exit_box()]`): status 0, the
  alternate screen left, the terminal cooked again; the signal must leave
  the same two facts and status -15, because the process still dies as the
  signal said it would. The terminal's state is read through the pty's own
  termios, not inferred from what was written. Measured 2026-12-26 on the
  CachyOS box: before the fix `ESC [ Z` made the interface write 0 bytes
  twice, and a `SIGTERM` left `ICANON`, `ECHO` and `ISIG` off afterwards.
  The `suite` job runs it on every unix runner after the tests, so both
  answers are a gate rather than a procedure; its exit code is the verdict.
  The binary's path is resolved from the caller's folder before the first
  session changes directory: each session runs in a folder of its own, and
  the CI step names `target/debug/rgxy` — measured on the box on
  2026-12-26, the driver as first written answered `FileNotFoundError` to
  that step's own path. A session whose program does not start takes its
  own folder and its master side back before the error goes up, because no
  question runs and no `end()` comes for it. Measured the same day: asked
  for a path that exists nowhere, the driver as first written left one
  `rgy-tui-unix-*` folder per run in the temp dir (4 before, 5 after), and
  leaves none now (5 before, 5 after); the PASS with the real binary
  leaves none either.

- `tray_sni_probe.py` keeps a client on its private `Xvfb` for the whole run: a server resets itself when its last client leaves, and the launcher opens the display twice. Measured 2026-12-26: without that client 3 starts in 6 failed under load, with it 4 in 4 answered. Its bus is a private `dbus-daemon`, and no run reaches the user's: the address starts as one nobody serves.
- `check_installer_pins.py` reads the four pin tables as text — `install.sh`, `install.ps1` and the two publishers — and holds that every pin the installers carry is a pin each publisher writes. Measured on 2026-12-26: the installers pinned eight archives and both publishers rewrote seven (the musl row was in neither list), and both answered 0. A mismatch prints each missing name once and exits 1; a publisher with no `install.ps1` row at all fails with a line that says so (both carry those rows today, and one that stopped writing them is exactly the failure the gate is for); a table that cannot be found is a failure naming the file and what was looked for, never a silent pass — `[check_installer_pins.py:main()]`. The `generated-files` job runs it.
- `installer_roundtrip.py` drives the REAL installers against a FAKE release on a loopback server, and nothing else: the release is built in the private temporary tree (two versions, the second carrying one document fewer), every call runs in a private home with the PATH left alone and the daemon registration off, and no real autostart tool ever runs — the archive's `rgy-autostart` is a stand-in that exits 0 and touches nothing, because both installers refuse an archive without all four binaries. A pass is every case answering `ok`: the clean round trip, the user's documents kept, the no-record folder left alone, the empty install dir refused, the user's `README.md` not overwritten, the upgrade taking out what the release dropped, the silent upgrade from an installation older than the record, `--no-path` on both halves (unix), and the record's shape — `[installer_roundtrip.py:main()]`, `[installer_roundtrip.py:build_release()]`. The `suite` job runs it on every runner after the tests, so a regression in the record rule fails the suite instead of waiting for somebody's afternoon.
## Side Effects
- `interrupt_probe.py` spawns the binary under `CREATE_NEW_PROCESS_GROUP`,
  sets `RGY_INDEX_DIR` to a temp dir, writes `.out` / `.err` temp files and
  calls `kernel32.GenerateConsoleCtrlEvent` —
  `[interrupt_probe.py:GenerateConsoleCtrlEvent]`.
- `console_cmd.py` opens a TCP socket to `CONSOLE` and sends the command —
  `[console_cmd.py:CONSOLE]`.
- `bootstrap_serial.py` starts `qemu-system-x86_64` detached, writes
  `/root/.ssh/authorized_keys` and runs `sysrc sshd_enable=YES && service
  sshd start` on the guest — `[bootstrap_serial.py:start_qemu()]`, `[bootstrap_serial.py:main()]`.
- `calibrate_bench.py` unlinks index files in `TEMP` and runs
  `searchctl.exe` — `[calibrate_bench.py:BIN]`.
- `phase1_bench.py` unlinks `INDEX` and runs `searchctl.exe` with
  `--reindex` — `[phase1_bench.py:INDEX]`.
- `smoke_rgxy.py` creates temp files, spawns `searchd` on `pipe:<name>`,
  terminates it and removes the tree — `[smoke_rgxy.py:server]`.
- `smoke_second_layer.py` pipes JSON request lines into `searchd` and removes
  the tree — `[smoke_second_layer.py:payload]`.
- `vtprobe_pty.py` opens a pseudo-terminal, spawns the probe on its slave
  side, writes the burst into the master and waits for the probe to end —
  `[vtprobe_pty.py:drive()]`.

## Verification
- Run: `cargo test --workspace --no-fail-fast --locked`
