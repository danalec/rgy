"""Drive `rgxy --tui` through a pseudo-terminal and ask it the questions a
unit test cannot answer: does Shift+Tab reach the settings panel, and does
the terminal come back cooked when the interface dies.

On a unix terminal Shift+Tab is `ESC [ Z` (`kcbt=\\E[Z` in the terminfo of
xterm, VTE, kitty, foot, tmux and screen), and the decoder had no arm for
it. Measured on the real interface on a pseudo-terminal before the fix:
`Tab` made the interface write ~1.2 kB and moved the active category;
`ESC [ Z` made it write 0 bytes, twice. After the fix the panel opens on
`All`, `Tab` goes to `General`, `ESC [ Z` goes back to `All`, and
`ESC [ Z` again goes to `Advanced` (the list wraps). The panel marks the
active category by putting its name in square brackets.

The interface enters raw mode and the alternate screen, and its guard
restores both on the way out -- but a `SIGTERM` from outside runs no
destructor. Measured before the fix: a `SIGTERM` at the running interface
left it dying with status -15 and left the terminal raw and on the
alternate screen (through the pty's termios: ICANON, ECHO and ISIG all off
afterwards). The control -- leaving through the interface's own exit box --
left status 0, the alternate screen left (`ESC [ ? 1049 l` written) and the
terminal cooked again. After the fix the `SIGTERM` gives the same status
-15 (the process still dies as the signal said) and the same two facts as
the control.

By hand the interface is left with `Ctrl+C`, which opens an exit box that
answers *stay* by default; `y` leaves. A bare `Enter` on the untouched box
stays.

Each question runs in its own session: a private folder, a private home, a
private endpoint nothing listens on, and a window size set on the slave
before the child starts -- a pseudo-terminal is born 0x0 and the interface
draws no frame into a terminal with no size.

Usage: `python3 tools/tui_unix_pty.py <path-to-rgxy>`

A pass is all three questions: the four categories in the order above; the
exit box leaving status 0, the alternate screen left and the terminal
cooked again; the `SIGTERM` leaving status -15 with the same two facts.
The last line of this script says which question failed and exits non-zero
on a fail.
"""

import fcntl
import os
import pty
import re
import select
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
from typing import Optional

ROWS, COLS = 40, 132
CTRL_C = bytes([3])
TAB = bytes([9])
SETTINGS = bytes([19])  # Ctrl+S
ESCAPE = bytes([27])
BACKTAB = ESCAPE + b"[Z"
LEAVE_ALT_SCREEN = ESCAPE + b"[?1049l"
_ESC = chr(27)
ANSI = re.compile(
    _ESC + r"\[[0-9;?<>=]*[A-Za-z~]"
    r"|" + _ESC + r"\][^\x07\x1b]*(\x07|\x1b\\)"
    r"|" + _ESC + r"[()][A-Z0-9]"
    r"|" + _ESC + r"."
)


def strip(raw: bytes) -> str:
    return ANSI.sub("", raw.decode("utf-8", errors="replace"))


class Session:
    """One run of the interface on its own pseudo-terminal."""

    def __init__(self, rgxy: str):
        self.root = tempfile.mkdtemp(prefix="rgy-tui-unix-")
        home = os.path.join(self.root, "home")
        for part in (".cache", ".config", ".local/share", ".local/state"):
            os.makedirs(os.path.join(home, part), exist_ok=True)
        # Nothing listens here: the interface must not ask a daemon that is
        # not this run's.
        self.socket = os.path.join(self.root, "daemon.sock")
        self.master, slave = pty.openpty()
        # A pseudo-terminal is born 0x0 and the interface draws no frame
        # into a terminal with no size: set the size before the child starts.
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": home,
            "TERM": "xterm-256color",
            "LANG": "C.UTF-8",
            "RGY_LANG": "en",
            "XDG_CACHE_HOME": os.path.join(home, ".cache"),
            "XDG_CONFIG_HOME": os.path.join(home, ".config"),
            "XDG_DATA_HOME": os.path.join(home, ".local/share"),
            "XDG_STATE_HOME": os.path.join(home, ".local/state"),
        }
        try:
            self.child = subprocess.Popen(
                [rgxy, "--tui", "--no-hook", "--endpoint", "uds:" + self.socket],
                stdin=slave,
                stdout=slave,
                stderr=slave,
                env=env,
                cwd=self.root,
                preexec_fn=os.setsid,
            )
        except BaseException:
            # The program never started, so no question will run and no
            # `end()` will come: the session takes its own folder and its
            # master side back here. Measured on the CachyOS box on
            # 2026-12-26: a start that failed left one folder in the temp
            # dir per run, holding only the private home.
            os.close(slave)
            os.close(self.master)
            shutil.rmtree(self.root, ignore_errors=True)
            raise
        # Keep a slave handle open until `end()`: on macOS/XNU, closing the
        # last slave reference during signal death (`ptsclose` -> `ttyclose`)
        # flushes unread bytes (`GIVE_BACK`) from `t_outq` before the master
        # reads them.
        self.slave = slave
        self.raw = b""

    def modes(self) -> dict:
        # Read through the master: it is the same terminal the child sees.
        attrs = termios.tcgetattr(self.master)
        local = attrs[3]
        return {
            "icanon": bool(local & termios.ICANON),
            "echo": bool(local & termios.ECHO),
            "isig": bool(local & termios.ISIG),
        }

    def cooked(self) -> bool:
        modes = self.modes()
        return modes["icanon"] and modes["echo"] and modes["isig"]

    def pump(self, seconds: float) -> None:
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            ready, _, _ = select.select([self.master], [], [], 0.05)
            if not ready:
                continue
            try:
                chunk = os.read(self.master, 65536)
            except OSError:
                break
            if not chunk:
                break
            self.raw += chunk

    def key(self, bytes_: bytes, seconds: float = 1.2) -> None:
        os.write(self.master, bytes_)
        self.pump(seconds)

    def left_alternate_screen(self) -> bool:
        return LEAVE_ALT_SCREEN in self.raw

    def wait(self, timeout: float) -> Optional[int]:
        """The exit status, or None when the child outlives the timeout.

        Drains `self.master` while waiting, as a real terminal emulator does,
        so PTY output written right before exit is read promptly.
        """
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            code = self.child.poll()
            if code is not None:
                return code
            self.pump(0.05)
        return self.child.poll()

    def end(self) -> None:
        # Signals go only to the handle this script made, never to a process
        # found by name; SIGKILL is the last resort on that same handle.
        if self.child.poll() is None:
            self.child.send_signal(signal.SIGTERM)
        try:
            self.child.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.child.send_signal(signal.SIGKILL)
            self.child.wait()
        for fd in (self.slave, self.master):
            try:
                os.close(fd)
            except OSError:
                pass
        shutil.rmtree(self.root, ignore_errors=True)


def active_category(raw: bytes) -> str:
    """The category the panel marks as active: its name inside `[...]`."""
    text = strip(raw)
    found = re.findall(
        r"\[(General|Appearance|Vision|CAS|Search|Tabs|Shortcuts|Advanced|All)\]",
        text,
    )
    return found[-1] if found else "<none>"


def question_backtab(rgxy: str) -> bool:
    session = Session(rgxy)
    try:
        # The interface has to be up and drawn before a key means anything.
        session.pump(3.5)
        session.key(SETTINGS, 2.0)  # Ctrl+S opens the settings panel.
        opened = active_category(session.raw)
        session.key(TAB)
        after_tab = active_category(session.raw)
        session.key(BACKTAB)
        after_backtab = active_category(session.raw)
        session.key(BACKTAB)
        after_backtab_again = active_category(session.raw)
        print(
            "back-tab: opened [%s]; Tab -> [%s]; ESC [ Z -> [%s]; "
            "ESC [ Z again -> [%s]"
            % (opened, after_tab, after_backtab, after_backtab_again)
        )
        # The list wraps: back-tab past All lands on the last category.
        return (
            opened == "All"
            and after_tab == "General"
            and after_backtab == "All"
            and after_backtab_again == "Advanced"
        )
    finally:
        session.end()


def question_exit_box(rgxy: str) -> bool:
    session = Session(rgxy)
    try:
        session.pump(3.5)
        # Ctrl+C opens the exit box; it answers stay by default, and `y` leaves.
        session.key(CTRL_C, 0.8)
        session.key(b"y", 0.8)
        code = session.wait(15)
        session.pump(0.5)
        left = session.left_alternate_screen()
        cooked = session.cooked()
        print(
            "exit box: status %s; left the alternate screen: %s; "
            "terminal cooked again: %s" % (code, left, cooked)
        )
        return code == 0 and left and cooked
    finally:
        session.end()


def question_sigterm(rgxy: str) -> bool:
    session = Session(rgxy)
    try:
        session.pump(3.5)
        # Delivered through the handle, as an outside `kill` would deliver it.
        session.child.send_signal(signal.SIGTERM)
        code = session.wait(15)
        session.pump(0.5)
        left = session.left_alternate_screen()
        cooked = session.cooked()
        print(
            "SIGTERM: status %s; left the alternate screen: %s; "
            "terminal cooked again: %s" % (code, left, cooked)
        )
        if code is None:
            print("    (still running after the signal: not expected)")
        # The process still dies as the signal said; the two terminal facts
        # are what the fix added.
        return code == -signal.SIGTERM and left and cooked
    finally:
        session.end()


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__)
        return 2
    # The binary is named from the caller's folder, and each session runs
    # in a folder of its own: a relative path is resolved before the first
    # session changes directory, or the CI step's own `target/debug/rgxy`
    # is a path that exists nowhere (measured on the box on 2026-12-26:
    # FileNotFoundError from the first question).
    rgxy = os.path.abspath(sys.argv[1])
    answers = [
        ("back-tab", question_backtab(rgxy)),
        ("the exit box", question_exit_box(rgxy)),
        ("SIGTERM", question_sigterm(rgxy)),
    ]
    failed = [name for name, ok in answers if not ok]
    if failed:
        print("FAIL: " + ", ".join(failed) + " -- see the facts above")
        return 1
    print("PASS: back-tab moves the category, and both ways out leave the terminal cooked")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
