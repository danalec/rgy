#!/usr/bin/env python3
"""The name-search budget: the p90 of a name query over a 10k corpus.

The instrument is `scripts/bench-names.py`, which already measures a corpus
of names and records, per row, the best, the median and the p90 of a query
in microseconds. This script runs it once at the corpus the gate rules on,
reads the row back out of the CSV that the same run writes, and compares the
p90 against a ceiling.

# Why the p90 and not the p99

The instrument records a p90 and a median; a p99 is not measured anywhere,
and a budget taken on a figure nobody measures is a budget on a guess. Five
runs of one query at ten thousand names is enough to see a p90 move, which
is what a gate is for: it must catch a regression, not describe a
distribution it does not have the samples for.

# The budget

The proposal this answers to put a name query at ten thousand entries at
about ten milliseconds. The ceiling is set well above the measured p90 --
a gate that fires on a busy machine is a gate people switch off -- and the
number is written down here, with the measurement it came from, so the two
cannot drift apart.

# Fail closed

A budget of zero fails every measurement. That is deliberate: the ceiling
is a number a person measured and wrote down, and until that has happened
this check must be red rather than quietly green.
"""

import argparse
import csv
import os
import subprocess
import sys
import tempfile

# The corpus the gate rules on: ten thousand names.
CORPUS = 10000

# How many times the query is run for the row.
RUNS = 5

# The p90 ceiling for one name query over the corpus above, in milliseconds.
#
# Measured, not guessed: on 2026-12-06 the worst of the eight query shapes at
# ten thousand names cost a p90 of **104 us** cold (the answer cache
# forgotten before every round, which is the first question of a session and
# the one a change to the scan shows in). This ceiling is twenty times that,
# so a busy machine does not turn the gate red for a reason that is not a
# defect, and a regression of an order of magnitude still fails.
#
# The warm rows are 2 us: the cache answering, not the scan. That is why the
# measurement this rules on is the cold one.
P90_BUDGET_MS = 2.0

# A measurement that has not finished in this long is stuck, not slow: the
# whole point of the corpus is that a query is milliseconds.
TIMEOUT_S = 600


def main(argv):
    parser = argparse.ArgumentParser(add_help=True)
    here = os.path.dirname(os.path.abspath(__file__))
    parser.add_argument("--bench", default=os.path.join(here, "bench-names.py"))
    parser.add_argument("--corpus", type=int, default=CORPUS)
    parser.add_argument("--runs", type=int, default=RUNS)
    parser.add_argument("--p90-budget-ms", type=float, default=P90_BUDGET_MS)
    args = parser.parse_args(argv)

    if not os.path.isfile(args.bench):
        print("NAMES: no %s -- the gate is not measuring anything" % args.bench)
        return 2
    python = sys.executable or "python3"
    with tempfile.TemporaryDirectory() as room:
        out = os.path.join(room, "rows.csv")
        try:
            done = subprocess.run(
                [
                    python,
                    args.bench,
                    "measure",
                    "--names",
                    str(args.corpus),
                    "--runs",
                    str(args.runs),
                    "--out",
                    out,
                    "--cold",
                ],
                capture_output=True,
                text=True,
                timeout=TIMEOUT_S,
            )
        except subprocess.TimeoutExpired:
            print("NAMES: the bench did not finish in %d s" % TIMEOUT_S)
            return 2
        if done.returncode != 0 or not os.path.isfile(out):
            said = (done.stdout + done.stderr).strip().splitlines()
            tail = (" / " + said[-1]) if said else ""
            print("NAMES: the bench failed (code %d)%s" % (done.returncode, tail))
            return 2
        with open(out, newline="", encoding="utf-8") as fh:
            rows = [
                row
                for row in csv.DictReader(fh)
                if int(row["corpus"]) == args.corpus and row["kind"] == "cold"
            ]
        # The bench measures several query shapes at one corpus size, because
        # they cost differently: a literal, a prefix, a regex. The gate rules
        # on the **worst** of them -- a ceiling only one shape has to meet is
        # a ceiling the other seven walk past, and the shape that regressed
        # would be the one nobody looked at.
        if not rows:
            # A run that measured nothing is not a pass: the corpus the gate
            # rules on has no row, and a ceiling compared against no number
            # is not a ceiling.
            print("NAMES: the bench wrote no row for a corpus of %d" % args.corpus)
            return 2
        worst = max(rows, key=lambda row: float(row["p90_us"]))
        p90_us = float(worst["p90_us"])
        p90_ms = p90_us / 1000.0
        # Both spellings, because a name query over ten thousand entries is
        # measured in microseconds and a figure printed only in milliseconds
        # reads as zero -- which is the one thing it is not.
        print(
            "NAMES: p90=%.0f us (%.3f ms) at %d names, worst of %d queries (`%s`), runs=%s, budget=%.2f ms"
            % (
                p90_us,
                p90_ms,
                args.corpus,
                len(rows),
                worst["query"],
                worst["runs"],
                args.p90_budget_ms,
            )
        )
    if p90_ms > args.p90_budget_ms:
        print(
            "NAMES: the p90 of %.2f ms is over the budget of %.2f ms at %d names"
            % (p90_ms, args.p90_budget_ms, args.corpus)
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
