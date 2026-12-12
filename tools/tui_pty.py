"""Drive the terminal interface through a pseudo-terminal.

The terminal interface is the launcher's other face, and the face that runs
on the machines with no desktop. Its loop was rewritten to look at the
machine's news between the keys -- a preview that was read on the
machine's thread, a resize while idle -- and nothing measured it: the unit
tests are not the loop, and the terminal probe (`vtprobe_pty.py`) drives
`term`, not the interface.

This driver puts the interface on a pseudo-terminal and asks it the
question the change is about: does a preview that was read on the machine's
thread land on the screen while nobody types?

Usage: `python3 tools/tui_pty.py <path-to-rgxy> <path-to-searchd>

A pass is the file's own line in the frame after the preview was asked
for, with no key pressed between the ask and the answer. The last line of
this script says which of the two happened and exits non-zero on a fail.
"""

import errno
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

# The file the search finds and the preview reads.
NAME = "notes.txt"
LINE = "first line of the file"

# The terminal the interface is put on. A pseudo-terminal is born 0x0, and
# the interface has a minimum width: a terminal with no size is a frame
# that is never drawn.
ROWS, COLS = 30, 100

ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07]*(\x07|\x1b\\)")


def strip(text: str) -> str:
    """The text of the frame, without the escapes the terminal reads."""
    return ANSI.sub("", text)


class Screen:
    """Everything the interface wrote, read as it comes."""

    def __init__(self, master: int) -> None:
        self.master = master
        self.text = ""

    def pump(self, seconds: float) -> str:
        """Read for a while, and return the whole frame so far."""
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            ready, _, _ = select.select([self.master], [], [], 0.05)
            if not ready:
                continue
            try:
                chunk = os.read(self.master, 65536)
            except OSError as exc:
                if exc.errno == errno.EIO:
                    return self.text
                raise
            if not chunk:
                return self.text
            self.text += chunk.decode("utf-8", errors="replace")
        return self.text

    def wait_for(self, needle: str, seconds: float) -> str:
        """Wait until the frame carries `needle`, and return the text."""
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            self.pump(0.2)
            if needle in strip(self.text):
                return strip(self.text)
        return strip(self.text)

    def frame(self) -> str:
        return strip(self.text)


def drive(rgxy: str, searchd: str, fifo: bool = False) -> int:
    root = tempfile.mkdtemp(prefix="rgy-tui-pty-")
    socket = os.path.join(root, "daemon.sock")
    tree = os.path.join(root, "tree")
    os.makedirs(tree)
    target = os.path.join(tree, NAME)
    if fifo:
        # A file whose read never returns: nobody ever writes to it, and an
        # `open` for reading waits for a writer. This is the share that is
        # not there, with no network in the way.
        os.mkfifo(target)
    else:
        with open(target, "w", encoding="utf-8") as handle:
            handle.write(LINE + "\n")

    daemon_log = open(os.path.join(root, "daemon.log"), "w+", encoding="utf-8")
    daemon = subprocess.Popen(
        [
            searchd,
            "--root",
            tree,
            "--listen",
            f"uds:{socket}",
        ],
        stdout=daemon_log,
        stderr=daemon_log,
    )
    master = slave = None
    child = None
    try:
        # The daemon answers when its index is up: wait for the socket.
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and not os.path.exists(socket):
            time.sleep(0.05)
        daemon_up = os.path.exists(socket)

        master, slave = pty.openpty()
        # A pseudo-terminal is born with no size, and the interface will not
        # draw a frame into a terminal that has none.
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
        child = subprocess.Popen(
            [rgxy, "--tui", "--endpoint", f"uds:{socket}"],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env={**os.environ, "TERM": "xterm-256color", "RGY_LANG": "en"},
            preexec_fn=os.setsid,
        )
        os.close(slave)
        slave = None
        screen = Screen(master)

        # The frame is up before any key is sent.
        screen.wait_for("rgxy", 30)

        # The keys arrive: the field takes the query and the frame shows it.
        os.write(master, b"notes")
        frame = screen.wait_for(NAME, 30)
        keys_arrived = NAME in frame

        # The preview is asked for, and the panel says it is being read.
        os.write(master, b"\x10")  # Ctrl+P
        pending = screen.wait_for("reading", 10)
        said_reading = "reading" in pending

        # And the answer lands with no key pressed between the ask and the
        # answer: this is the whole point of the tick in the loop.
        frame = screen.wait_for(LINE, 20)
        landed = LINE in frame

        # While the read is in flight — the FIFO never answers — the
        # terminal still answers the keyboard. This is the defect's own
        # measurement: a read on the thread that draws freezes the frame,
        # and the key below is never drawn.
        responsive = True
        if fifo:
            before = screen.frame()
            os.write(master, b"x")
            after = screen.wait_for("notesx", 5)
            responsive = "notesx" in after or after != before

        print("---")
        print(
            f"daemon_up={daemon_up} "
            f"keys_arrived={keys_arrived} "
            f"said_reading={said_reading} "
            f"preview_landed_while_idle={landed} "
            f"answered_the_keyboard_while_reading={responsive}"
        )
        print("--- the frame, as the terminal read it ---")
        print(screen.frame()[-2000:])
        sys.stdout.flush()
        if fifo:
            # The FIFO never answers, so the preview cannot land: what is
            # measured is that the panel says it is being read **and** that
            # the keyboard still answers while the read is blocked.
            passed = daemon_up and keys_arrived and said_reading and responsive
            verdict = (
                "PASS: the panel said it was reading, and the terminal still "
                "answered the keyboard while the read was blocked"
            )
        else:
            passed = daemon_up and keys_arrived and said_reading and landed
            verdict = (
                "PASS: the keys arrived, the panel said it was reading, and the "
                "preview landed while nobody typed"
            )
        print(verdict if passed else "FAIL: see the frame above")
        return 0 if passed else 1
    finally:
        daemon_log.flush()
        try:
            daemon_log.seek(0)
            tail = daemon_log.read()[-1200:]
            if tail:
                print("--- what the daemon said ---")
                print(tail)
        except Exception:
            pass
        for process in (child, daemon):
            if process is None:
                continue
            # The child is in a session of its own (`setsid`), and its group
            # is killed so a detached opener it started goes with it. The
            # daemon shares this driver's group: killing that group would
            # kill the driver.
            try:
                if process is child:
                    os.killpg(os.getpgid(process.pid), signal.SIGTERM)
                else:
                    process.send_signal(signal.SIGTERM)
            except Exception:
                try:
                    process.kill()
                except Exception:
                    pass
            try:
                process.wait(timeout=5)
            except Exception:
                try:
                    process.kill()
                except Exception:
                    pass
        if master is not None:
            os.close(master)
        if slave is not None:
            os.close(slave)
        daemon_log.close()
        shutil.rmtree(root, ignore_errors=True)


def main() -> int:
    args = [arg for arg in sys.argv[1:] if not arg.startswith("--")]
    if len(args) < 2:
        print(__doc__)
        return 2
    return drive(args[0], args[1], fifo="--fifo" in sys.argv)


if __name__ == "__main__":
    raise SystemExit(main())
