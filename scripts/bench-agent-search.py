#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Time the searches a coding agent runs: rgy and rgx beside ripgrep and fd.

    python scripts/bench-agent-search.py corpus --corpus <empty dir>
    python scripts/bench-agent-search.py measure --corpus <dir> --out raw.csv
    python scripts/bench-agent-search.py render raw.csv [more.csv ...]

`benchmark/agent-search/README.md` says what is measured and what is not.

Every tool must return the same set of results before anything is timed; a
scenario where they differ exits 1. Each round runs every tool once, in a
shuffled order, so a slow minute on the host is shared by all of them.

Exit codes: 0 done, 1 the tools disagree, 2 bad usage.
"""

import argparse
import csv
import os
import platform
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPOS = [
    ("efcore", "https://github.com/dotnet/efcore", "v10.0.16"),
    ("eshop", "https://github.com/dotnet/eShop", "dotnet8"),
    ("angular", "https://github.com/angular/angular", "v22.3.4"),
    ("nest", "https://github.com/nestjs/nest", "v12.8.0"),
    ("ripgrep", "https://github.com/BurntSushi/ripgrep", "16.0.0"),
    ("rgy", "https://github.com/danalec/rgy", "rgy-v0.9.4"),
    ("rgx", "https://github.com/danalec/rgx", "rgx-v0.10.0"),
]
# A developer's checkout has ignored folders, and skipping them is part of the cost.
IGNORED_IN = "nest"
IGNORED_FILES = 20_000

RGY = ["--root", ".", "--gitignore", "--exclude", ".git", "--limit", "1000000"]
RGY_TEXT = [*RGY, "--max-count", "0", "--max-filesize", "0", "--max-columns", "0"]
RG = ["--hidden", "--color", "never", "-g", "!.git"]
FD = ["--hidden", "--exclude", ".git", "--color", "never", "--type", "f"]

# id, folder of the corpus ("." is all of it), kind, extension, pattern
# rgy folds case when a literal has no capital, so every literal here has one.
SCENARIOS = [
    ("name-one", "efcore", "name", "cs", "querycontext"),
    ("name-many", ".", "name", "ts", "controller"),
    ("ext-many", ".", "name", "csproj", ""),
    ("rare-one", "efcore", "literal", "cs", "ExecuteUpdateAsync"),
    ("common-one", "efcore", "literal", "cs", "DbContext"),
    ("absent-one", "efcore", "literal", "cs", "ZzAbsentNeedleZz"),
    ("regex-one", "efcore", "regex", "cs", r"class\s+\w+Exception"),
    ("name-rgy", "rgy", "name", "rs", "query"),
    ("rare-rgy", "rgy", "literal", "rs", "ReadDirectoryChangesW"),
    ("common-rgy", "rgy", "literal", "rs", "Vec<u8>"),
    ("rare-rgx", "rgx", "literal", "rs", "BinaryDetection"),
    ("regex-rgx", "rgx", "regex", "rs", r"impl\s+Drop\s+for"),
    ("rare-many", ".", "literal", "ts", "ChangeDetectionStrategy"),
    ("absent-many", ".", "literal", "ts", "ZzAbsentNeedleZz"),
    ("regex-many", ".", "regex", "ts", r"import\s+type\s+\{"),
    ("64mb-in-16k-files", "16k", "literal", "txt", "ZzAbsentNeedleZz"),
    ("64mb-in-1m-files", "1m", "literal", "txt", "ZzAbsentNeedleZz"),
]
SIZED_TOTAL = 64 << 20
SIZED = {"16k": 16 << 10, "1m": 1 << 20}
# Fewer runs than this and the table gives no verdict.
MIN_RUNS = 5
TOOLS = ["fd", "rg", "rg --files", "rgx", "rgx --files", "rgy, index saved", "rgy, no index"]
FIELDS = [
    "host", "medium", "session", "scenario", "cache", "tool", "round",
    "wall_ms", "cpu_ms", "lines", "bytes",
]


def fetch_corpus(args: argparse.Namespace) -> int:
    root = Path(args.corpus)
    root.mkdir(parents=True, exist_ok=True)
    if any(root.iterdir()):
        print(f"{root} is not empty", file=sys.stderr)
        return 2
    config = ["-c", "core.longpaths=true", "-c", "core.autocrlf=false", "-c", "advice.detachedHead=false"]
    for name, url, ref in REPOS:
        subprocess.run(
            ["git", *config, "clone", "-q", "--depth", "1", "--branch", ref, url, str(root / name)], check=True
        )
    modules = root / IGNORED_IN / "node_modules"
    for i in range(IGNORED_FILES):
        folder = modules / f"pkg{i // 20}" / "lib"
        folder.mkdir(parents=True, exist_ok=True)
        text = f"export class Controller{i} {{}}\n" * 40
        (folder / f"controller{i}.ts").write_text(text, encoding="utf-8", newline="\n")
    subprocess.run(["git", "check-ignore", "-q", "node_modules/pkg0"], cwd=root / IGNORED_IN, check=True)
    return 0


def commands(kind: str, ext: str, pattern: str, bins: dict) -> dict:
    """The argv of each tool for one scenario."""
    if kind == "name":
        query = f"'{pattern} ext:{ext}" if pattern else f"ext:{ext}"
        rgy = [bins["rgy"], *RGY, query]
        files = [*RG, "--files", "--iglob", f"*{pattern}*.{ext}", "."]
        return {
            "fd": [bins["fd"], *FD, "-e", ext, *([pattern] if pattern else [])],
            "rg --files": [bins["rg"], *files],
            "rgx --files": [bins["rgx"], *files],
            "rgy, index saved": rgy,
            "rgy, no index": rgy,
        }
    atom = "grep" if kind == "literal" else "regex"
    rgy = [bins["rgy"], *RGY_TEXT, f'ext:{ext} {atom}:"{pattern}"']
    fixed = ["-F"] if kind == "literal" else []
    text = [*RG, "-n", "--no-heading", *fixed, "-g", f"*.{ext}", pattern, "."]
    return {
        "rg": [bins["rg"], *text],
        "rgx": [bins["rgx"], *text],
        "rgy, index saved": rgy,
        "rgy, no index": rgy,
    }


def run(argv: list, cwd: Path, env: dict) -> tuple:
    """Run to completion through a pipe: wall ms, CPU ms, stdout."""
    start = time.perf_counter()
    child = subprocess.Popen(
        argv, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
    )
    out = child.stdout.read()
    if os.name == "nt":
        code = child.wait()
        wall = time.perf_counter() - start
        cpu = windows_cpu(child)
    else:
        _, status, usage = os.wait4(child.pid, 0)
        wall = time.perf_counter() - start
        code = child.returncode = os.waitstatus_to_exitcode(status)
        cpu = usage.ru_utime + usage.ru_stime
    child.stdout.close()
    # 1 is "no match" for all three.
    if code not in (0, 1):
        raise RuntimeError(f"exit {code}: {argv}")
    return wall * 1000, cpu * 1000, out


def windows_cpu(child: subprocess.Popen) -> float:
    import ctypes
    from ctypes import wintypes

    times = [wintypes.FILETIME() for _ in range(4)]
    ctypes.windll.kernel32.GetProcessTimes(wintypes.HANDLE(int(child._handle)), *map(ctypes.byref, times))
    return sum((t.dwHighDateTime << 32) | t.dwLowDateTime for t in times[2:]) / 1e7


def result_set(out: bytes) -> set:
    """Results as a set: no order, `/` in the path, no leading `./`."""
    rows = set()
    for line in out.decode("utf-8", "replace").splitlines():
        path, mark, rest = line.partition(":")
        rows.add(path.replace("\\", "/").removeprefix("./") + mark + rest)
    return rows


class ColdCache:
    """Drops what a search reads out of the page cache before a timed run."""

    def __init__(self):
        self.whole = self._drop_all()
        self.method = "file data only"
        if self.whole:
            self.method = "file data, folders and inodes"

    @staticmethod
    def _drop_all() -> bool:
        try:
            os.sync()
            Path("/proc/sys/vm/drop_caches").write_text("3")
            return True
        except (OSError, AttributeError):
            return False

    def drop(self, files: list) -> None:
        if self.whole:
            self._drop_all()
            return
        for path in files:
            if os.name == "nt":
                self._evict_windows(path)
            else:
                fd = os.open(path, os.O_RDONLY)
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
                os.close(fd)

    @staticmethod
    def _evict_windows(path: Path) -> None:
        # Opening a file unbuffered makes NTFS throw away its cached pages.
        import ctypes
        from ctypes import wintypes

        k = ctypes.windll.kernel32
        k.CreateFileW.restype = wintypes.HANDLE
        handle = k.CreateFileW("\\\\?\\" + str(path.resolve()), 0x80000000, 7, None, 3, 0x20000000, None)
        if handle != wintypes.HANDLE(-1).value:
            k.CloseHandle(wintypes.HANDLE(handle))


def write_sized(root: Path) -> dict:
    """The same bytes in files of 16 KiB and of 1 MiB."""
    rng = random.Random(0)
    words = ["".join(rng.choices("abcdefghijklmnopqrstuvwxyz", k=rng.randint(3, 9))) for _ in range(2000)]
    text = "".join(rng.choice(words) + (" " if i % 9 else "\n") for i in range(200_000)).encode()
    scopes = {}
    for label, size in SIZED.items():
        scopes[label] = root / label
        scopes[label].mkdir()
        block = (text * (size // len(text) + 1))[:size]
        for i in range(SIZED_TOTAL // size):
            (scopes[label] / f"{i:05d}.txt").write_bytes(block)
    return scopes


def cpu_model() -> str:
    if sys.platform == "win32":
        import winreg

        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") as key:
            return winreg.QueryValueEx(key, "ProcessorNameString")[0].strip()
    for line in Path("/proc/cpuinfo").read_text(encoding="utf-8").splitlines():
        if line.startswith("model name"):
            return line.split(":", 1)[1].strip()
    return platform.machine()


def measure(args: argparse.Namespace) -> int:
    corpus = Path(args.corpus).resolve()
    bins = {}
    for name in ("rgy", "rgx", "rg", "fd"):
        bins[name] = shutil.which(getattr(args, name))
        if not bins[name]:
            print(f"{name} not found: {getattr(args, name)}", file=sys.stderr)
            return 2
        version = subprocess.run([bins[name], "--version"], capture_output=True, text=True).stdout
        print(f"{name}: {version.splitlines()[0]}")
    scopes = {scope: corpus / scope for _, scope, *_ in SCENARIOS}
    host = f"{platform.system()} {cpu_model()}"
    rng = random.Random(args.session)
    work = Path(tempfile.mkdtemp(prefix="rgy-bench-"))
    scopes.update(write_sized(work))
    env = {**os.environ, "RGY_INDEX_DIR": str(work / "saved")}
    empty = {**os.environ, "RGY_INDEX_DIR": str(work / "none")}
    caches = [("warm", args.rounds)] + ([("cold", args.cold)] if args.cold else [])
    cold = ColdCache() if args.cold else None
    print(f"host: {host}\nmedium: {args.medium}\ncold: {cold.method if cold else 'not measured'}")
    rows = []

    def once(tool: str, argv: list, cwd: Path, cache: str, files: list) -> tuple:
        if tool.endswith("no index"):
            shutil.rmtree(work / "none", ignore_errors=True)
        (work / "none").mkdir(exist_ok=True)
        (work / "saved").mkdir(exist_ok=True)
        if cache == "cold":
            cold.drop([*files, *(p for p in (work / "saved").rglob("*") if p.is_file())])
            # The program itself stays in memory: the corpus is what is cold.
            Path(argv[0]).read_bytes()
        return run(argv, cwd, empty if tool.endswith("no index") else env)

    try:
        for name, scope, kind, ext, pattern in SCENARIOS:
            if args.only and name not in args.only:
                continue
            tools = commands(kind, ext, pattern, bins)
            answers = {t: result_set(once(t, argv, scopes[scope], "warm", [])[2]) for t, argv in tools.items()}
            reference = next(iter(answers))
            for tool, answer in answers.items():
                if answer != answers[reference]:
                    print(f"{name}: {tool} and {reference} disagree", file=sys.stderr)
                    for side, diff in ((tool, answer - answers[reference]), (reference, answers[reference] - answer)):
                        print(f"  only {side}: {len(diff)} {sorted(diff)[:3]}", file=sys.stderr)
                    return 1
            files = []
            if cold and not cold.whole and kind != "name":
                files = [scopes[scope] / row for row in result_set(run(
                    [bins["rg"], *RG, "--files", "-g", f"*.{ext}", "."], scopes[scope], env)[2])]
            for cache, rounds in caches:
                if cache == "cold" and kind == "name" and not cold.whole:
                    continue
                for number in range(rounds):
                    order = list(tools.items())
                    rng.shuffle(order)
                    for tool, argv in order:
                        wall, cpu, out = once(tool, argv, scopes[scope], cache, files)
                        rows.append([
                            host, args.medium, args.session, name, cache, tool, number,
                            f"{wall:.2f}", f"{cpu:.2f}", len(out.splitlines()), len(out),
                        ])
            print(f"{name}: {len(answers[reference])} results", flush=True)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    out = Path(args.out)
    with out.open("w", newline="", encoding="utf-8") as f:
        writer = csv.writer(f, lineterminator="\n")
        writer.writerow(FIELDS)
        writer.writerows(rows)
    return 0


def ratio_interval(ours: list, theirs: list) -> tuple:
    """95% bootstrap interval of median(ours) / median(theirs)."""
    rng = random.Random(1)
    draws = sorted(
        statistics.median(rng.choices(ours, k=len(ours))) / statistics.median(rng.choices(theirs, k=len(theirs)))
        for _ in range(1000)
    )
    return draws[24], draws[974]


def render(args: argparse.Namespace) -> int:
    groups = {}
    for path in args.csv:
        with open(path, newline="", encoding="utf-8") as f:
            for row in csv.DictReader(f):
                key = (row["host"], row["medium"], row["cache"])
                groups.setdefault(key, {}).setdefault(row["scenario"], {}).setdefault(row["tool"], []).append(row)
    for (host, medium, cache), scenarios in groups.items():
        print(f"\n### {host}, {medium}, {cache} cache\n")
        print("| scenario | tool | n | median ms | min | IQR | CPU ms | against the first |")
        print("|---|---|--:|--:|--:|--:|--:|---|")
        for scenario, tools in scenarios.items():
            base = None
            for tool, rows in sorted(tools.items(), key=lambda item: TOOLS.index(item[0])):
                wall = [float(r["wall_ms"]) for r in rows]
                cpu = statistics.median(float(r["cpu_ms"]) for r in rows)
                q = statistics.quantiles(wall, n=4) if len(wall) > 1 else [wall[0]] * 3
                verdict = ""
                if base is None:
                    base = wall
                else:
                    low, high = ratio_interval(wall, base)
                    word = "faster" if high < 1 else "slower" if low > 1 else "undecided"
                    if min(len(wall), len(base)) < MIN_RUNS:
                        word = "undecided"
                    verdict = f"{statistics.median(wall) / statistics.median(base):.2f}x [{low:.2f}, {high:.2f}] {word}"
                print(
                    f"| {scenario} | {tool} | {len(wall)} | {statistics.median(wall):.1f} | {min(wall):.1f} "
                    f"| {q[2] - q[0]:.1f} | {cpu:.0f} | {verdict} |"
                )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    c = sub.add_parser("corpus")
    c.add_argument("--corpus", required=True)
    m = sub.add_parser("measure")
    m.add_argument("--corpus", default="/corpus")
    m.add_argument("--medium", default="disk", help="a label for where the corpus is: disk, tmpfs")
    m.add_argument("--session", type=int, default=1, help="seeds the order; use another one for each launch")
    m.add_argument("--rounds", type=int, default=15)
    m.add_argument("--cold", type=int, default=0, help="cold-cache rounds")
    m.add_argument("--only", action="append")
    m.add_argument("--out", required=True)
    for name in ("rgy", "rgx", "rg", "fd"):
        m.add_argument(f"--{name}", default=name)
    r = sub.add_parser("render")
    r.add_argument("csv", nargs="+")
    args = parser.parse_args()
    return {"corpus": fetch_corpus, "measure": measure, "render": render}[args.command](args)


if __name__ == "__main__":
    sys.exit(main())
