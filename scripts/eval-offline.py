#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0

"""The offline verification: the build and the product work with no network.

The design's Phase 5 acceptance says it in one line: "`cargo build
--offline` plus a VM with `unshare -n` running `sync`/query/`--semantic`
with zero network" — and the reason is in the same paragraph: "A default
build that attempts DNS fails CI."

**This script is the measurement, and it needs a namespace to be honest.**
A command that succeeds on a machine with a network proves nothing about
a command that would reach out: the socket it would have opened is
there, waiting to be opened. So the script REQUIRES that it is running
inside a network namespace that has none (`unshare -n`, or `unshare -n
--map-root-user` where the kernel insists), and it refuses to report a
verdict when it is not.

What it does inside that namespace:

* it builds the workspace OFFLINE (`cargo build --offline`), so the
  dependency graph is resolved without the network -- the build must not
  need it;
* it syncs a corpus (the indexing path);
* it asks a lexical question and a semantic one (the retrieval path, with
  the model loaded from the index).

The verdict is simple and it is the point: every step must succeed with
no network. A step that fails because it tried to reach out fails the
verification, which is what the criterion asks for.

The usage:

    unshare -n --map-root-user python3 scripts/eval-offline.py \
        --bin target/release/searchctl --root eval/real-corpus \
        --index /tmp/rgy-offline-index

    # on a machine where the map-root-user is not needed:
    unshare -n python3 scripts/eval-offline.py ...
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path

# The directory the script uses for its own scratch. It is inside the
# temporary directory and not in the tree: the verification must not
# leave anything behind.
SCRATCH_PREFIX = "rgy-offline-"


def in_a_namespace_without_a_network() -> tuple[bool, str]:
    """Is there no network here?

    The question is the network's own, and it is asked of the kernel's
    per-namespace view: `/proc/net/dev` lists the interfaces of the
    namespace THIS process is in. A namespace created with `unshare -n`
    has the loopback and nothing else; a machine with a network has
    more.

    Two other ways were measured and rejected, on the CachyOS box on
    2026-11-11:

    * `/sys/class/net/lo/flags` reads `0x9` (UP) INSIDE
      `unshare -n --map-root-user`, exactly as it reads outside, while
      `ip link` said the interface was DOWN in the namespace and UP
      outside: the sysfs is the host's, and a check that reads it would
      have reported "there is a network" inside a namespace that has
      none.
    * `/proc/<ppid>/ns/net` cannot be read at all from inside a
      `--map-root-user` namespace: the kernel hides a parent's namespace
      files from a process in a child user namespace, so the comparison
      that would have been the direct answer is not available.

    The loopback is not counted as a network: it carries no traffic
    between machines, and a machine whose only interface is the loopback
    has no network either.
    """
    try:
        devices = Path("/proc/net/dev").read_text(encoding="utf-8", errors="replace")
    except OSError as e:
        return False, f"the namespace's interfaces could not be read: {e}"
    interfaces = []
    for line in devices.splitlines()[2:]:
        name = line.split(":", 1)[0].strip()
        if name:
            interfaces.append(name)
    others = [name for name in interfaces if name != "lo"]
    if others:
        return False, (
            "this namespace has interfaces other than the loopback: "
            + ", ".join(others)
            + " -- the network is reachable"
        )
    return True, "the namespace has the loopback and nothing else"


def run(command: list[str], timeout: int = 1800) -> tuple[int, str, str]:
    completed = subprocess.run(
        command,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    return completed.returncode, completed.stdout, completed.stderr


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", default="target/release/searchctl")
    parser.add_argument("--root", default="eval/real-corpus")
    parser.add_argument("--index", default="")
    parser.add_argument("--skip-build", action="store_true")
    args = parser.parse_args()

    ok, why = in_a_namespace_without_a_network()
    if not ok:
        print(f"REFUSED: {why}.", file=sys.stderr)
        print(
            "The verification needs a network namespace with no interface up, "
            "because a command that succeeds on a machine with a network "
            "proves nothing about a command that would reach out.",
            file=sys.stderr,
        )
        return 2

    import tempfile

    scratch = tempfile.mkdtemp(prefix=SCRATCH_PREFIX)
    index = args.index or os.path.join(scratch, "index")
    steps: list[tuple[str, int, str]] = []

    def step(name: str, command: list[str]) -> bool:
        began = time.monotonic()
        code, out, err = run(command)
        took = time.monotonic() - began
        steps.append((name, code, f"{took:.1f}s"))
        status = "ok" if code == 0 else f"FAILED ({code})"
        print(f"  {name}: {status}  {took:.1f}s")
        if code != 0:
            for line in (err or out).splitlines()[-12:]:
                print(f"    {line}", file=sys.stderr)
        return code == 0

    print("the offline verification (a namespace with no network):")
    if not args.skip_build:
        if not step(
            "cargo build --offline",
            ["cargo", "build", "--workspace", "--offline"],
        ):
            print("\nVERDICT: FAIL (the build needed the network).")
            return 1
    if not step("sync", [args.bin, "sync", "--root", args.root, "--index", index]):
        print("\nVERDICT: FAIL (the indexing needed the network).")
        return 1
    if not step(
        "lexical query",
        [args.bin, "--lexical", "quantum flux capacitors", "--root", args.root, "--index", index],
    ):
        print("\nVERDICT: FAIL (the lexical retrieval needed the network).")
        return 1
    if not step(
        "semantic query",
        [
            args.bin,
            "--semantic",
            "how does idmap configuration map unix accounts",
            "--root",
            args.root,
            "--index",
            index,
        ],
    ):
        print("\nVERDICT: FAIL (the semantic retrieval needed the network).")
        return 1

    print("\nVERDICT: PASS (every step succeeded with no network).")
    print(json.dumps({"steps": [{"name": n, "code": c, "took": t} for n, c, t in steps]}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
