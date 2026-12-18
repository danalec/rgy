#!/usr/bin/env python3
"""The order this repository's crates go to crates.io in.

**Why this exists.** The crates are published by hand, one `cargo publish` at
a time, and the order matters: a crate that depends on another one cannot be
published before the dependency is on the registry, because the registry
resolves the dependency when it *installs* the crate, not when it publishes
it. `rgy-name-core` depends on `rgy-par`, and `rgy-par` was not on the
registry at all: publishing `rgy-name-core` first would have shipped a crate
that no user could install, and nothing in the tree would have said so.

So the order is computed here, from the manifests themselves, and the
publish script follows it. The rule is a dependency order: a crate is
published after every crate it depends on. Ties are broken alphabetically,
so the same tree always produces the same plan -- with one exception, the
**faces go last**: the launcher is a client of the running daemon, so the
product behind it is on the registry before the window onto it is.

**What it reads.** `cargo metadata` for the workspace's packages and their
in-tree dependency edges, and crates.io for what the registry already has.
Nothing is published here: this script prints the plan, and
`scripts/publish-crates.sh` (and its `.ps1` twin) carry it out.

**What it refuses.** A crate that can never be published — one with
`publish = false`, or one that is not on the registry and is not ours to
put there — is a hole: any crate that depends on it would be published
broken. The plan says so and exits 1.

Usage:
    python3 scripts/publish-plan.py [--registry https://crates.io]
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import email.utils
import json
import math
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

# The vendored trees are the upstream's crates and they go out under this
# repository's own names -- `rgy-vendored-core`, the
# `rgy-vendored-adapters-*` family and `rgy-vendored-rar-codec` -- with this
# tree's patches inside them. That is not a fork of somebody else's crate:
# the upstream is the same owner's project, and what is published here is
# the upstream's engine with this tree's patches on top. The name is this
# repository's because the upstream's names are the upstream's to publish:
# a name and a number is one thing on the registry, and two publishers
# cannot both take it.
#
# Their version is this repository's version, the same one every other
# crate of ours carries, because they are published from here. The vendored
# manifests are upstream's files plus a patch, and the patch is what carries
# the name and the number -- `scripts/derive-vendored-patches.py` writes it,
# and `scripts/check-drift.sh` says whether the patch and the tree agree.
#
# So nothing is withheld from the plan: the vendored trees are ours to
# publish, and the plan says so.
VENDORED: tuple[str, ...] = ()

# The faces of the product: the launcher is the window the user sees, and it
# is a **client of the running daemon** -- it talks to `searchd` over the wire
# rather than linking it. So the daemon's crates have to be on the registry
# before the launcher is: a launcher published first is a window onto a
# daemon that is not there yet.
#
# Nothing in the launcher's manifest says that -- it does not depend on
# `searchd`, it speaks to it -- so the rule is here, and it is the only
# place where the order of a release is decided by anything but a
# dependency.
FACES = ("rgxy",)

USER_AGENT = "rgy-publish-plan (crates.io publish order)"

DEFAULT_MAX_ATTEMPTS = 12
RETRY_MARGIN_SECS = 5
MIN_RATE_LIMIT_WAIT_SECS = 15
MAX_RATE_LIMIT_WAIT_SECS = 900
DEFAULT_RATE_LIMIT_WAIT_SECS = 65
TRANSIENT_BACKOFF_SECS = (15, 30, 60, 60, 60)

_TRY_AGAIN_RE = re.compile(
    r"please try again after\s+([A-Za-z]{3},\s+\d{1,2}\s+[A-Za-z]{3}\s+\d{4}\s+\d{2}:\d{2}:\d{2}\s+(?:GMT|UTC|[+-]\d{4}))",
    re.IGNORECASE,
)
_RETRY_AFTER_HEADER_RE = re.compile(r"retry-after\s*:\s*([^\r\n]+)", re.IGNORECASE)
_TRANSIENT_PATTERNS = (
    "status 500",
    "status 502",
    "status 503",
    "status 504",
    "internal server error",
    "bad gateway",
    "service unavailable",
    "gateway timeout",
    "failed to select a version for the requirement",
    "timed out",
    "connection reset",
    "connection refused",
    "unexpected eof",
    "could not resolve host",
    "spurious network error",
)


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def workspace_packages(root: Path) -> list[dict]:
    """The workspace's packages, with their in-tree dependency edges."""
    out = subprocess.run(
        [
            "cargo",
            "metadata",
            "--no-deps",
            "--format-version",
            "1",
            "--manifest-path",
            str(root / "Cargo.toml"),
        ],
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    packages = json.loads(out)["packages"]
    names = {p["name"] for p in packages}
    for p in packages:
        # EVERY kind of edge constrains the order, and not only the ones an
        # installer resolves. A dev-dependency does not enter a binary, but
        # `cargo publish` packages the crate and then builds that package
        # to verify it, and the build carries the examples and the tests --
        # and the dev-dependencies they need, resolved from the registry
        # like any other.
        #
        # Measured on 2026-10-30, with the plan as it was: it put rgy-engine
        # before rgy-name-core, because the edge between them is a
        # dev-dependency (the examples' oracle), and the publish stopped
        # with "failed to select a version for the requirement
        # `rgy-name-core = "^0.1.1"` -- candidate versions found which
        # didn't match: 0.1.0". The dependency was not on the registry yet,
        # and the plan had put it after the crate that needs it.
        p["_deps"] = sorted(
            {
                d["name"]
                for d in p["dependencies"]
                # cargo metadata writes no `kind` at all for a normal
                # dependency, and "dev" or "build" for the other two.
                if d["name"] in names
            }
        )
        p["_publishable"] = p.get("publish") != []
        p["_vendored"] = p["name"] in VENDORED
    return packages


def publish_order(packages: list[dict]) -> list[dict]:
    """The packages, dependencies first, and the faces last.

    Kahn's algorithm, with the ready set kept in alphabetical order: the same
    tree always produces the same plan, and a plan that changed between two
    runs of the same tree would be a plan nobody could check.

    The **faces** go at the end: the launcher is a client of the running
    daemon, so the product behind it has to be on the registry before the
    window onto it is. Nothing in the launcher's manifest says that -- it
    does not depend on `searchd`, it speaks to it -- so the rule is here.
    A face that something else depends on cannot move: the dependency order
    wins, and the plan stays a plan a publisher can follow.
    """
    by_name = {p["name"]: p for p in packages}
    pending = {p["name"]: set(p["_deps"]) for p in packages}
    ordered: list[dict] = []
    while pending:
        ready = sorted(name for name, deps in pending.items() if not deps)
        if not ready:
            # A cycle: the workspace cannot be published in any order. Say so
            # rather than looping.
            raise SystemExit(
                "publish-plan: the dependency graph has a cycle: "
                + ", ".join(sorted(pending))
            )
        for name in ready:
            ordered.append(by_name[name])
            del pending[name]
        for deps in pending.values():
            deps.difference_update(ready)

    # Who depends on what: a face that something else needs cannot be moved
    # to the end, because the crate that needs it would then be published
    # first.
    dependents: dict[str, list[str]] = {}
    for pkg in packages:
        for dep in pkg["_deps"]:
            dependents.setdefault(dep, []).append(pkg["name"])

    movable = [
        p for p in ordered if p["name"] in FACES and not dependents.get(p["name"])
    ]
    if movable:
        ordered = [p for p in ordered if p not in movable] + movable
    return ordered


def sparse_index_url(name: str) -> str:
    """Cargo sparse index URL for a crate on crates.io."""
    lower = name.lower()
    if len(lower) == 1:
        rel = f"1/{lower}"
    elif len(lower) == 2:
        rel = f"2/{lower}"
    elif len(lower) == 3:
        rel = f"3/{lower[0]}/{lower}"
    else:
        rel = f"{lower[0:2]}/{lower[2:4]}/{lower}"
    return f"https://index.crates.io/{rel}"


def _retry_delay_from_header(header_val: str | None, attempt: int) -> float:
    """Seconds to wait after a 429/5xx response, honoring Retry-After when present."""
    if header_val:
        text = header_val.strip()
        if text.isdigit():
            return float(
                max(
                    MIN_RATE_LIMIT_WAIT_SECS,
                    min(MAX_RATE_LIMIT_WAIT_SECS, int(text) + RETRY_MARGIN_SECS),
                )
            )
        parsed = parse_retry_after(f"Retry-After: {text}")
        if parsed is not None:
            return parsed
    return float(min(60, 5 * (2**attempt)))


def sparse_index_has(name: str, version: str, retries: int = 4) -> bool:
    """Is an unyanked `version` of `name` live in the crates.io sparse index?"""
    url = sparse_index_url(name)
    for attempt in range(retries + 1):
        req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
        try:
            with urllib.request.urlopen(req, timeout=20) as r:
                body = r.read().decode("utf-8", errors="replace")
            for line in body.splitlines():
                line = line.strip()
                if not line:
                    continue
                try:
                    obj = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if obj.get("vers") == version and not obj.get("yanked", False):
                    return True
            return False
        except urllib.error.HTTPError as e:
            if e.code == 404:
                return False
            if (e.code == 429 or 500 <= e.code < 600) and attempt < retries:
                delay = _retry_delay_from_header(e.headers.get("Retry-After"), attempt)
                print(
                    f"  sparse index answered {e.code} for {name}; retrying in {int(math.ceil(delay))}s",
                    flush=True,
                )
                time.sleep(delay)
                continue
            raise SystemExit(
                f"publish-plan: the sparse index answered {e.code} for {name}"
            ) from e
        except (urllib.error.URLError, TimeoutError) as e:
            if attempt < retries:
                delay = float(min(60, 5 * (2**attempt)))
                print(
                    f"  sparse index unreachable for {name} ({e}); retrying in {int(delay)}s",
                    flush=True,
                )
                time.sleep(delay)
                continue
            raise SystemExit(
                f"publish-plan: the sparse index could not be reached: {e}"
            ) from e
    return False


def registry_has(registry: str, name: str, version: str, retries: int = 5) -> bool:
    """Is `name` `version` on the registry? Retries on 429/5xx and transient errors."""
    url = f"{registry.rstrip('/')}/api/v1/crates/{name}/{version}"
    for attempt in range(retries + 1):
        req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
        try:
            with urllib.request.urlopen(req, timeout=20) as r:
                return r.status == 200
        except urllib.error.HTTPError as e:
            if e.code == 404:
                return False
            if (e.code == 429 or 500 <= e.code < 600) and attempt < retries:
                delay = _retry_delay_from_header(e.headers.get("Retry-After"), attempt)
                print(
                    f"  registry answered {e.code} for {name}; retrying in {int(math.ceil(delay))}s",
                    flush=True,
                )
                time.sleep(delay)
                continue
            raise SystemExit(
                f"publish-plan: the registry answered {e.code} for {name}"
            ) from e
        except (urllib.error.URLError, TimeoutError) as e:
            if attempt < retries:
                delay = float(min(60, 5 * (2**attempt)))
                print(
                    f"  registry unreachable for {name} ({e}); retrying in {int(delay)}s",
                    flush=True,
                )
                time.sleep(delay)
                continue
            raise SystemExit(
                f"publish-plan: the registry could not be reached: {e}"
            ) from e
    return False


def parse_retry_after(output: str, now: datetime | None = None) -> float | None:
    """Parse a crates.io retry window from cargo output or Retry-After text."""
    ref_now = now if now is not None else datetime.now(timezone.utc)
    if ref_now.tzinfo is None:
        ref_now = ref_now.replace(tzinfo=timezone.utc)

    target: datetime | None = None
    match = _TRY_AGAIN_RE.search(output)
    if match:
        try:
            target = email.utils.parsedate_to_datetime(match.group(1))
        except (TypeError, ValueError, IndexError):
            target = None

    if target is None:
        hdr = _RETRY_AFTER_HEADER_RE.search(output)
        if hdr:
            raw = hdr.group(1).strip()
            if raw.isdigit():
                return float(
                    max(
                        MIN_RATE_LIMIT_WAIT_SECS,
                        min(MAX_RATE_LIMIT_WAIT_SECS, int(raw) + RETRY_MARGIN_SECS),
                    )
                )
            try:
                target = email.utils.parsedate_to_datetime(raw)
            except (TypeError, ValueError, IndexError):
                target = None

    if target is None:
        return None
    if target.tzinfo is None:
        target = target.replace(tzinfo=timezone.utc)
    wait = (target - ref_now).total_seconds() + RETRY_MARGIN_SECS
    return float(max(MIN_RATE_LIMIT_WAIT_SECS, min(MAX_RATE_LIMIT_WAIT_SECS, wait)))


def classify_publish_failure(output: str) -> str:
    """Classify cargo publish failure output for retry handling."""
    lower = output.lower()
    if "already uploaded" in lower:
        return "already_published"
    if (
        "429" in lower
        or "too many requests" in lower
        or "rate limit" in lower
        or "please try again after" in lower
    ):
        return "rate_limited"
    if any(pat in lower for pat in _TRANSIENT_PATTERNS):
        return "transient"
    return "fatal"


def _default_publish_runner(name: str) -> tuple[int, str]:
    """Run `cargo publish -p <name> --locked`, streaming lines as they arrive."""
    proc = subprocess.Popen(
        ["cargo", "publish", "-p", name, "--locked"],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    chunks: list[str] = []
    assert proc.stdout is not None
    for line in proc.stdout:
        sys.stdout.write(line)
        sys.stdout.flush()
        chunks.append(line)
    rc = proc.wait()
    return rc, "".join(chunks)


def publish_crate(
    registry: str,
    name: str,
    version: str,
    max_attempts: int = DEFAULT_MAX_ATTEMPTS,
    runner=None,
    sleeper=None,
) -> int:
    """Publish a single crate with rate-limit-aware and transient retries."""
    run_cmd = runner if runner is not None else _default_publish_runner
    sleep_fn = sleeper if sleeper is not None else time.sleep

    for attempt in range(1, max_attempts + 1):
        rc, output = run_cmd(name)
        if rc == 0:
            return 0
        kind = classify_publish_failure(output)
        if kind == "already_published":
            print(f"  {name} {version} is already uploaded on the registry", flush=True)
            return 0
        if kind == "rate_limited":
            if attempt >= max_attempts:
                print(
                    f"publish-plan: FAIL: {name} {version} stayed rate-limited after {max_attempts} attempts",
                    file=sys.stderr,
                )
                return 1
            parsed = parse_retry_after(output)
            wait = parsed if parsed is not None else float(DEFAULT_RATE_LIMIT_WAIT_SECS)
            wait_secs = int(math.ceil(wait))
            print(
                f"  rate-limited publishing {name} {version}; waiting {wait_secs}s before attempt {attempt + 1}/{max_attempts}",
                flush=True,
            )
            sleep_fn(wait)
            continue
        if kind == "transient":
            if runner is None and registry_has(registry, name, version):
                print(
                    f"  {name} {version} is already on the registry after transient error",
                    flush=True,
                )
                return 0
            if attempt >= max_attempts:
                print(
                    f"publish-plan: FAIL: {name} {version} failed with transient errors after {max_attempts} attempts",
                    file=sys.stderr,
                )
                return 1
            wait = float(
                TRANSIENT_BACKOFF_SECS[
                    min(attempt - 1, len(TRANSIENT_BACKOFF_SECS) - 1)
                ]
            )
            print(
                f"  transient error publishing {name} {version}; waiting {int(wait)}s before attempt {attempt + 1}/{max_attempts}",
                flush=True,
            )
            sleep_fn(wait)
            continue
        return rc or 1

    print(
        f"publish-plan: FAIL: {name} {version} could not be published after {max_attempts} attempts",
        file=sys.stderr,
    )
    return 1


def self_test() -> int:
    """Offline deterministic tests for rate-limit parsing, retries, and ordering."""
    # 1. sparse_index_url
    assert sparse_index_url("a") == "https://index.crates.io/1/a"
    assert sparse_index_url("AB") == "https://index.crates.io/2/ab"
    assert sparse_index_url("RgY") == "https://index.crates.io/3/r/rgy"
    assert sparse_index_url("rgy-core") == "https://index.crates.io/rg/y-/rgy-core"
    assert sparse_index_url("RGXY") == "https://index.crates.io/rg/xy/rgxy"

    # 2. parse_retry_after
    now = datetime(2026, 12, 18, 20, 43, 8, tzinfo=timezone.utc)
    msg_429 = (
        "the remote server responded with an error (status 429 Too Many Requests): "
        "You have published too many updates to existing crates in a short period of time. "
        "Please try again after Fri, 18 Dec 2026 20:44:05 GMT and see https://crates.io/docs/rate-limits"
    )
    # 57s + 5s margin = 62s
    assert parse_retry_after(msg_429, now=now) == 62.0
    # Past date clamps to MIN_RATE_LIMIT_WAIT_SECS (15s)
    past = "Please try again after Fri, 18 Dec 2026 20:40:00 GMT"
    assert parse_retry_after(past, now=now) == float(MIN_RATE_LIMIT_WAIT_SECS)
    # Far future clamps to MAX_RATE_LIMIT_WAIT_SECS (900s)
    far = "Please try again after Fri, 18 Dec 2026 22:40:00 GMT"
    assert parse_retry_after(far, now=now) == float(MAX_RATE_LIMIT_WAIT_SECS)
    # Missing date returns None
    assert parse_retry_after("status 429 Too Many Requests", now=now) is None
    # Numeric Retry-After header
    assert parse_retry_after("Retry-After: 40", now=now) == 45.0

    # 3. classify_publish_failure
    assert classify_publish_failure(msg_429) == "rate_limited"
    assert (
        classify_publish_failure(
            "429 Too Many Requests: You have published too many new crates"
        )
        == "rate_limited"
    )
    assert (
        classify_publish_failure("crate foo@0.5.0 is already uploaded")
        == "already_published"
    )
    assert (
        classify_publish_failure("error: status 502 Bad Gateway") == "transient"
    )
    assert (
        classify_publish_failure("error: status 503 Service Unavailable") == "transient"
    )
    assert (
        classify_publish_failure("failed to select a version for the requirement `foo`")
        == "transient"
    )
    assert (
        classify_publish_failure("curl: (28) Operation timed out") == "transient"
    )
    assert (
        classify_publish_failure("error[E0425]: cannot find value `x`") == "fatal"
    )
    assert (
        classify_publish_failure("status 403 Forbidden: invalid token") == "fatal"
    )

    # 4. publish_crate flows (fake runner + sleeper, zero network)
    sleeps: list[float] = []
    calls = 0

    def fake_429(_name: str) -> tuple[int, str]:
        nonlocal calls
        calls += 1
        if calls == 1:
            return 101, "status 429 Too Many Requests"
        return 0, "Uploaded ok"

    assert (
        publish_crate(
            "https://crates.io", "rgy-test", "0.5.0", runner=fake_429, sleeper=sleeps.append
        )
        == 0
    )
    assert calls == 2
    assert sleeps == [float(DEFAULT_RATE_LIMIT_WAIT_SECS)]

    sleeps.clear()
    calls = 0

    def fake_transient(_name: str) -> tuple[int, str]:
        nonlocal calls
        calls += 1
        if calls == 1:
            return 101, "status 503 Service Unavailable"
        return 0, "Uploaded ok"

    assert (
        publish_crate(
            "https://crates.io",
            "rgy-test",
            "0.5.0",
            runner=fake_transient,
            sleeper=sleeps.append,
        )
        == 0
    )
    assert calls == 2
    assert sleeps == [float(TRANSIENT_BACKOFF_SECS[0])]

    sleeps.clear()
    assert (
        publish_crate(
            "https://crates.io",
            "rgy-test",
            "0.5.0",
            runner=lambda _n: (101, "crate rgy-test@0.5.0 is already uploaded"),
            sleeper=sleeps.append,
        )
        == 0
    )
    assert sleeps == []

    sleeps.clear()
    calls = 0

    def fake_fatal(_name: str) -> tuple[int, str]:
        nonlocal calls
        calls += 1
        return 101, "error: status 403 Forbidden"

    assert (
        publish_crate(
            "https://crates.io",
            "rgy-test",
            "0.5.0",
            runner=fake_fatal,
            sleeper=sleeps.append,
        )
        == 101
    )
    assert calls == 1
    assert sleeps == []

    sleeps.clear()
    calls = 0

    def fake_always_429(_name: str) -> tuple[int, str]:
        nonlocal calls
        calls += 1
        return 101, "status 429 Too Many Requests"

    assert (
        publish_crate(
            "https://crates.io",
            "rgy-test",
            "0.5.0",
            max_attempts=3,
            runner=fake_always_429,
            sleeper=sleeps.append,
        )
        == 1
    )
    assert calls == 3
    assert len(sleeps) == 2

    # 5. publish_order dependency ordering + FACES last
    sample = [
        {"name": "rgxy", "_deps": []},
        {"name": "rgy-b", "_deps": ["rgy-a"]},
        {"name": "rgy-a", "_deps": []},
    ]
    names = [p["name"] for p in publish_order(sample)]
    assert names == ["rgy-a", "rgy-b", "rgxy"], f"unexpected order: {names}"

    print("publish-plan self-test: ok")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--registry", default="https://crates.io")
    ap.add_argument(
        "--wait",
        metavar="NAME:VERSION",
        help="wait until the registry carries this version, and report whether it does",
    )
    ap.add_argument(
        "--publish",
        metavar="NAME:VERSION",
        help="publish this crate with rate-limit-aware retries",
    )
    ap.add_argument(
        "--max-attempts",
        type=int,
        default=DEFAULT_MAX_ATTEMPTS,
        help="maximum publish attempts per crate (default: %(default)s)",
    )
    ap.add_argument(
        "--self-test",
        action="store_true",
        help="run offline self-tests for rate-limit parsing, retries, and ordering",
    )
    ap.add_argument("--timeout", type=int, default=300)
    args = ap.parse_args()

    if args.self_test:
        return self_test()

    if args.publish:
        name, _, version = args.publish.rpartition(":")
        if not name or not version:
            raise SystemExit("publish-plan: --publish wants NAME:VERSION")
        return publish_crate(
            args.registry, name, version, max_attempts=max(1, args.max_attempts)
        )

    if args.wait:
        name, _, version = args.wait.rpartition(":")
        if not name or not version:
            raise SystemExit("publish-plan: --wait wants NAME:VERSION")
        return wait_for(args.registry, name, version, args.timeout)

    root = repo_root()
    packages = workspace_packages(root)
    ordered = publish_order(packages)

    counts = {"publish": 0, "current": 0, "vendored": 0, "withheld": 0}
    holes: list[str] = []

    # Who depends on what, the other way round: a hole is about the crates
    # that depend on it.
    dependents: dict[str, list[str]] = {}
    for pkg in packages:
        for dep in pkg["_deps"]:
            dependents.setdefault(dep, []).append(pkg["name"])

    for pkg in ordered:
        name = pkg["name"]
        version = pkg["version"]
        if not pkg["_publishable"]:
            action = "withheld"
        elif pkg["_vendored"]:
            action = "vendored"
        else:
            action = "current" if registry_has(args.registry, name, version) else "publish"
        counts[action] += 1
        pkg["_action"] = action
        print(f"  {action:<9} {name} {version}")

        # A crate that can never be published is a hole in the plan -- but
        # only for the crates that depend on it. The end-to-end harness is
        # withheld on purpose and nothing depends on it, so it is a line in
        # the plan and not a failure.
        if action == "withheld":
            for dependent in dependents.get(name, []):
                holes.append(
                    f"{dependent} depends on {name}, which cannot be published"
                )

    print(
        f"  {counts['publish']} to publish, {counts['current']} current, "
        f"{counts['vendored']} vendored, {counts['withheld']} withheld"
    )

    if holes:
        for h in holes:
            print(f"publish-plan: FAIL: {h}", file=sys.stderr)
        return 1
    return 0


def wait_for(registry: str, name: str, version: str, timeout: int) -> int:
    """Wait until the registry and sparse index carry `name` `version`.

    The index is built asynchronously, so a crate that has just been
    published cannot be depended on for a moment. A publish script that does
    not wait for this publishes a dependent against a dependency the registry
    has not listed yet, and the registry refuses with a message that reads
    like a broken manifest.
    """
    check_sparse = registry.rstrip("/") == "https://crates.io"
    deadline = time.monotonic() + timeout
    while True:
        if registry_has(registry, name, version) and (
            not check_sparse or sparse_index_has(name, version)
        ):
            print(f"  {name} {version} is on the registry")
            return 0
        if time.monotonic() >= deadline:
            print(
                f"publish-plan: FAIL: {name} {version} did not reach the registry "
                f"within {timeout}s",
                file=sys.stderr,
            )
            return 1
        time.sleep(5)


if __name__ == "__main__":
    sys.exit(main())
