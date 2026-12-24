#!/usr/bin/env python3
"""The startup budget: how long the window takes to come up, as a p99.

The probe is `rgxy --smoke`, which opens the window, prints one line --
`window up in N ms` -- and leaves without entering the message loop. One
process is one cold start, so a p99 needs several processes: this script
spawns the probe `--samples` times and reads the number out of each line.

# The percentile

Nearest rank, the same rule `rgy_launcher::latency::LatencyMeter` uses for
its own p50 and p90: the figures of one process and the figures of a run of
processes are then the same arithmetic, and a reader who has seen one has
seen the other. At the sample counts this script runs with, the nearest-rank
p99 **is** the largest sample -- 20 samples put the 99th percentile at the
20th -- and that is the number a budget wants: no cold start may go over it.
`p50` beside it says whether the machine was quiet.

# The budget

A ceiling with room in it, not a target. The measured figures this was set
against are 72-83 ms on the two machines the repository is developed on, and
the budget is 250 ms: a check that failed at 120 ms would fail on a busy
machine, and a gate that fails for a reason that is not a defect is a gate
people turn off.

# When it cannot measure

The probe opens a real window. A machine with no display -- a Linux CI box
with neither `DISPLAY` nor `WAYLAND_DISPLAY` -- cannot run it, and the two
answers a check can give there are "skipped, and said out loud" and "red for
a reason that is not a defect". This takes the first, with the reason on the
line, the way the gate's contract step does for a tree with no `.git`. A
probe that ran and printed nothing is not that case: it is a failure, and it
is red.
"""

import argparse
import math
import os
import re
import subprocess
import sys
import tempfile
import threading
import time

# How many cold starts a run measures.
SAMPLES = 20

# The budget: the p99 of a cold start, in milliseconds.
P99_BUDGET_MS = 250

# The line the probe prints, and the only thing this script reads from it.
PROBE_LINE = re.compile(r"window up in (\d+) ms")

# A sample that has not left in this long is not slow, it is stuck.
SAMPLE_TIMEOUT_S = 60

# How long the probe's stdout is given to be read after the probe has left.
# It is already written by then, or it is being held by a tool that outlived
# the probe, and no amount of waiting tells those two apart.
PIPE_GRACE_S = 2


def binary_path(root):
    """The probe, as this platform spells it."""
    name = "rgxy.exe" if os.name == "nt" else "rgxy"
    return os.path.join(root, "target", "release", name)


def has_display():
    """Whether a window can be opened at all on this machine."""
    if os.name == "nt" or sys.platform == "darwin":
        return True
    return bool(os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY"))


def kill_tree(pid):
    """Kill the probe AND the tools it spawned.

    The probe shells out to the platform's own tools (reg, schtasks) on its
    start-up path. Killing the probe alone leaves those children holding
    the captured pipes: the read never reaches EOF, and a gate with a
    timeout hangs past its own timeout. Measured on 2026-12-15 on Windows:
    a reg.exe query blocked by servicing (TrustedInstaller) outlived the
    killed probe and held the gate for minutes.
    """
    if os.name == "nt":
        subprocess.run(
            ["taskkill", "/PID", str(pid), "/T", "/F"],
            capture_output=True,
        )
    else:
        import signal

        try:
            os.killpg(os.getpgid(pid), signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass


def read_the_line(stream, found):
    """Read the probe's stdout until its line is there, and put the match in `found`.

    It runs on a thread of its own because the read ends only when every process
    holding the pipe has gone, and a tool the probe spawned can be one of them
    after the probe itself has left.
    """
    for line in stream:
        match = PROBE_LINE.search(line)
        if match:
            found.append(match)
            return


def one_sample(binary):
    """One cold start, in milliseconds, or the reason it was not one."""
    # stderr goes to a file and not to a pipe: a pipe this script waits for the
    # end of is a wait for every process that holds it, and the probe's own
    # tools (reg, schtasks) inherit it. stdin is the null device: the probe reads
    # no keyboard, and a tool it spawns must not inherit the gate's own stdin.
    with tempfile.TemporaryFile("w+", encoding="utf-8", errors="replace") as problems:
        try:
            proc = subprocess.Popen(
                [binary, "--smoke"],
                stdout=subprocess.PIPE,
                stderr=problems,
                stdin=subprocess.DEVNULL,
                text=True,
                start_new_session=(os.name != "nt"),
            )
        except OSError as why:
            return None, "the probe could not be started: %s" % why
        # stdout is read on a thread and the probe's exit is what is waited for:
        # neither wait depends on a pipe reaching its end.
        found = []
        reader = threading.Thread(
            target=read_the_line, args=(proc.stdout, found), daemon=True
        )
        reader.start()
        try:
            proc.wait(timeout=SAMPLE_TIMEOUT_S)
        except subprocess.TimeoutExpired:
            kill_tree(proc.pid)
            if found:
                return None, (
                    "the probe opened its window and did not exit in %d s"
                    % SAMPLE_TIMEOUT_S
                )
            return None, "the probe did not exit in %d s" % SAMPLE_TIMEOUT_S
        # The probe is gone and what it wrote is in the pipe or already read. A
        # reader still going after the line is there, or past this, is reading
        # after a tool that outlived the probe, and is not waited for.
        quiet_until = time.monotonic() + PIPE_GRACE_S
        while not found and reader.is_alive() and time.monotonic() < quiet_until:
            reader.join(timeout=0.05)
        problems.seek(0)
        said = problems.read().strip().splitlines()
    if not found:
        tail = (" / " + said[-1]) if said else ""
        return None, "the probe said nothing about the window (code %d)%s" % (
            proc.returncode,
            tail,
        )
    return int(found[0].group(1)), None


def nearest_rank(ordered, per_cent):
    """The figure at `per_cent` of an ordered list, by nearest rank."""
    if not ordered:
        return None
    rank = math.ceil(per_cent / 100.0 * len(ordered))
    return ordered[min(max(rank - 1, 0), len(ordered) - 1)]


def main(argv):
    parser = argparse.ArgumentParser(add_help=True)
    parser.add_argument("--root", default=os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    parser.add_argument("--binary", default=None)
    parser.add_argument("--samples", type=int, default=SAMPLES)
    parser.add_argument("--p99-budget", type=int, default=P99_BUDGET_MS)
    args = parser.parse_args(argv)

    binary = args.binary or binary_path(args.root)
    if not os.path.isfile(binary):
        # A check with nothing to measure is not a pass: the gate builds
        # before it gets here, so a missing binary means the build step
        # lied, and this says so instead of measuring nothing.
        print("PERF: no probe at %s -- the build step did not produce one" % binary)
        return 2
    if not has_display():
        print("PERF: skipped: no display, and the probe opens a window")
        return 0
    if args.samples < 1:
        print("PERF: %d samples is not a measurement" % args.samples)
        return 2

    figures = []
    for _ in range(args.samples):
        figure, why = one_sample(binary)
        if why:
            print("PERF: %s" % why)
            return 2
        figures.append(figure)
        time.sleep(0.05)

    ordered = sorted(figures)
    p50 = nearest_rank(ordered, 50)
    p99 = nearest_rank(ordered, 99)
    print(
        "PERF: startup p50=%d ms p99=%d ms n=%d budget=%d ms"
        % (p50, p99, len(ordered), args.p99_budget)
    )
    if p99 > args.p99_budget:
        print(
            "PERF: the p99 of %d ms is over the budget of %d ms -- the worst of %d cold starts was %d ms"
            % (p99, args.p99_budget, len(ordered), ordered[-1])
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
