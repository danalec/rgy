#!/usr/bin/env python3
"""Drive the real installers through a round trip of their own.

The installer rules -- the record, the documents left alone, the upgrade
that takes out what a release dropped, the retry of a cut download -- were
measured by hand on 2026-12-26 with the real 0.9.0 archive on Linux and
Windows. This gate re-measures them on every runner, without a real
archive and without touching the machine: it builds a fake release in a
private temporary folder, serves it on a loopback HTTP server, and runs
the tree's own install.sh / install.ps1 against it. Every call runs in a
private home (HOME / USERPROFILE and the XDG folders point inside the
temporary tree, TMPDIR / TEMP too, proxy variables are cleared) with the
PATH left alone (--no-path / -NoPath) and the daemon registration off
(--mode cli / -Mode cli). Nothing is written outside the temporary tree,
no real autostart tool is ever run, and no desktop entry is registered.

One deviation from a minimal fake archive, forced by the installers
themselves: both refuse an archive that does not carry all four binaries
("no $exe in $asset", exit 1), so the archive carries inert stand-ins for
searchd, rgy-autostart and rgxy next to the searchctl script. The
stand-ins are not programs: on unix they are two-line sh scripts (the
rgy-autostart one exits 0 and touches nothing; the rgxy one exits 1, so
--register-file-assoc fails and no desktop entry is registered), and on
Windows they are bytes no loader will run. The uninstall's call of the
rgy-autostart stand-in therefore removes no login entry anywhere, and the
"login entries were removed" line in the output is that stand-in's exit
code talking, not a real registration.

A pass is every case answering "ok"; a failure prints "FAIL <case>: <what
was found>" and the exit code is 1. Stdlib only, Python 3.9+; run as
python3 on unix and python on Windows. The tree is found from __file__,
so any cwd works.
"""

import functools
import io
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import zipfile
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

WINDOWS = os.name == "nt"
VERSIONS = ("rgy-v0.0.0", "rgy-v0.0.1")
ROOT_DOCS = ("README.md", "MANUAL.md", "FORMATS.md", "COPYING", "NOTICE",
             "LICENSE", "LICENSE-COMMERCIAL", "PRIVACY.md")
DOC_TREE = ("docs/a.md", "docs/deep/b.md", "docs/old.md")
DROPPED_IN_001 = "docs/old.md"  # rgy-v0.0.1 carries the same release without it
RECORD = ".rgy-installed-docs"
TIMEOUT = 120

# The searchctl the task describes: two lines, prints portable for --cpu.
SEARCHCTL_SH = '#!/bin/sh\n[ "$1" = "--cpu" ] && echo portable\n'
# Inert stand-ins for the three other binaries both installers demand.
STUB_SH = "#!/bin/sh\nexit 0\n"
STUB_FAIL_SH = "#!/bin/sh\nexit 1\n"
STUB_EXE = b"rgy fake release stand-in, not a program\r\n"


class CaseFail(Exception):
    """A case found something it should not have."""


class Skip(Exception):
    """A case that does not apply on this platform."""


def check(cond, msg):
    if not cond:
        raise CaseFail(msg)


def tail(text, lines=6):
    return " | ".join(text.strip().splitlines()[-lines:])


def expect_zero(code, err, what):
    check(code == 0, f"{what} exited {code}; stderr: {tail(err)}")


def archive_files(version):
    """arcname -> (bytes, mode) for one fake release, flat like the real one."""
    files = {}
    if WINDOWS:
        for exe in ("searchctl.exe", "searchd.exe", "rgy-autostart.exe", "rgxy.exe"):
            files[exe] = (STUB_EXE, 0o644)
    else:
        files["searchctl"] = (SEARCHCTL_SH.encode(), 0o755)
        files["searchd"] = (STUB_SH.encode(), 0o755)
        files["rgy-autostart"] = (STUB_SH.encode(), 0o755)
        files["rgxy"] = (STUB_FAIL_SH.encode(), 0o755)
    for doc in ROOT_DOCS:
        files[doc] = (f"this is rgy's {doc}\n".encode(), 0o644)
    for rel in DOC_TREE:
        if version == "rgy-v0.0.1" and rel == DROPPED_IN_001:
            continue
        files[rel] = (f"this is rgy's {rel}\n".encode(), 0o644)
    return files


def asset_names(version):
    """Every asset name the installer on this OS may ask for."""
    if WINDOWS:
        return [f"{version}-x86_64-windows.zip", f"{version}-aarch64-windows.zip"]
    if sys.platform == "darwin":
        return [f"{version}-x86_64-apple-darwin.tar.gz",
                f"{version}-aarch64-apple-darwin.tar.gz"]
    if sys.platform.startswith("freebsd"):
        return [f"{version}-x86_64-freebsd.tar.gz"]
    return [f"{version}-x86_64-linux.tar.gz",
            f"{version}-aarch64-linux.tar.gz",
            f"{version}-x86_64-linux-musl.tar.gz"]


def build_release(serve_root):
    """The fake release, laid out <version>/<asset> for the server."""
    for version in VERSIONS:
        files = archive_files(version)
        for asset in asset_names(version):
            path = serve_root / version / asset
            path.parent.mkdir(parents=True, exist_ok=True)
            if asset.endswith(".zip"):
                with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as zf:
                    for arcname, (data, _mode) in files.items():
                        zf.writestr(arcname, data)
            else:
                with tarfile.open(path, "w:gz") as tf:
                    for arcname, (data, mode) in files.items():
                        info = tarfile.TarInfo(arcname)
                        info.size = len(data)
                        info.mode = mode
                        tf.addfile(info, io.BytesIO(data))


class QuietHandler(SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


def start_server(serve_root):
    handler = functools.partial(QuietHandler, directory=str(serve_root))
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, f"http://127.0.0.1:{server.server_address[1]}"


def private_env(home, tmpdir):
    env = dict(os.environ)
    env["HOME"] = str(home)
    env["USERPROFILE"] = str(home)
    env["XDG_CONFIG_HOME"] = str(home / ".config")
    env["XDG_CACHE_HOME"] = str(home / ".cache")
    env["XDG_DATA_HOME"] = str(home / ".local" / "share")
    env["XDG_STATE_HOME"] = str(home / ".local" / "state")
    env["SHELL"] = "/bin/bash"
    env["TMPDIR"] = str(tmpdir)
    env["TEMP"] = str(tmpdir)
    env["TMP"] = str(tmpdir)
    for key in ("http_proxy", "https_proxy", "all_proxy",
                "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
        env.pop(key, None)
    env["no_proxy"] = "127.0.0.1"
    env["NO_PROXY"] = "127.0.0.1"
    return env


def run(cmd, home, tmpdir):
    try:
        p = subprocess.run([str(c) for c in cmd], cwd=str(home),
                           env=private_env(home, tmpdir),
                           capture_output=True, timeout=TIMEOUT)
        return (p.returncode, p.stdout.decode("utf-8", "replace"),
                p.stderr.decode("utf-8", "replace"))
    except subprocess.TimeoutExpired as e:
        out = e.output or b""
        err = e.stderr or b""
        if isinstance(out, bytes):
            out = out.decode("utf-8", "replace")
        if isinstance(err, bytes):
            err = err.decode("utf-8", "replace")
        raise CaseFail(f"timed out after {TIMEOUT} s; last lines: {tail(out + err)}")


def installer_cmd(tree, install_dir, version, base, uninstall=False, no_path=True):
    if WINDOWS:
        cmd = ["pwsh", "-NoProfile", "-File", str(tree / "install.ps1"),
               "-InstallDir", str(install_dir), "-BaseUrl", base,
               "-Version", version, "-Build", "portable", "-Mode", "cli",
               "-SkipChecksum", "-Yes"]
        if no_path:
            cmd.append("-NoPath")
        if uninstall:
            cmd.append("-Uninstall")
    else:
        cmd = ["bash", str(tree / "install.sh"),
               "--install-dir", str(install_dir), "--base-url", base,
               "--version", version, "--build", "portable", "--mode", "cli",
               "--skip-checksum", "--yes", "--no-shortcut"]
        if no_path:
            cmd.append("--no-path")
        if uninstall:
            cmd.append("--uninstall")
    return cmd


class Ctx:
    def __init__(self, tree, base, root):
        self.tree = tree
        self.base = base
        self.root = root

    def cmd(self, install_dir, version, uninstall=False, no_path=True):
        return installer_cmd(self.tree, install_dir, version, self.base,
                             uninstall, no_path)

    def run(self, cmd, home):
        home.mkdir(parents=True, exist_ok=True)
        tmpdir = home / "tmp"
        tmpdir.mkdir(exist_ok=True)
        return run(cmd, home, tmpdir)


def case_clean_folder(ctx):
    d = ctx.root / "clean" / "install"
    home = ctx.root / "clean" / "home"
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0"), home)
    expect_zero(code, err, "the install")
    check((d / RECORD).is_file(), "the record was not written")
    check(any(d.iterdir()), "the folder is empty after the install")
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0", uninstall=True), home)
    expect_zero(code, err, "the uninstall")
    left = sorted(p.name for p in d.iterdir())
    check(not left, f"the folder is not empty after the uninstall: {left}")


def case_user_docs(ctx):
    d = ctx.root / "userdocs" / "install"
    home = ctx.root / "userdocs" / "home"
    (d / "docs" / "mine").mkdir(parents=True)
    (d / "docs" / "letter.txt").write_text("the user's letter\n")
    (d / "docs" / "mine" / "notes.txt").write_text("the user's notes\n")
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0"), home)
    expect_zero(code, err, "the install")
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0", uninstall=True), home)
    expect_zero(code, err, "the uninstall")
    check((d / "docs" / "letter.txt").read_text() == "the user's letter\n",
          "docs/letter.txt did not survive")
    check((d / "docs" / "mine" / "notes.txt").read_text() == "the user's notes\n",
          "docs/mine/notes.txt did not survive")
    under = sorted(p.relative_to(d).as_posix() for p in (d / "docs").rglob("*")
                   if p.is_file())
    check(under == ["docs/letter.txt", "docs/mine/notes.txt"],
          f"something else is under docs: {under}")
    check("still holds 2 files" in out,
          f"the uninstall did not say 'still holds 2 files'; stdout: {tail(out)}")


def case_no_record(ctx):
    d = ctx.root / "norecord" / "install"
    home = ctx.root / "norecord" / "home"
    d.mkdir(parents=True)
    prog = "searchctl.exe" if WINDOWS else "searchctl"
    (d / prog).write_bytes(b"any bytes\n")
    (d / "docs").mkdir()
    (d / "docs" / "mine.md").write_text("the user's\n")
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0", uninstall=True), home)
    expect_zero(code, err, "the uninstall")
    check((d / "docs" / "mine.md").is_file(), "docs/mine.md was taken out")
    check("left alone: this install has no record" in err,
          f"stderr did not say the docs folder was left alone: {tail(err)}")


def case_empty_dir(ctx):
    home = ctx.root / "emptydir" / "home"
    code, out, err = ctx.run(ctx.cmd("", "rgy-v0.0.0"), home)
    check(code == 2, f"the install with an empty dir exited {code}, not 2")
    check("is empty: name the folder" in err,
          f"the install did not refuse with the sentence; stderr: {tail(err)}")
    code, out, err = ctx.run(ctx.cmd("", "rgy-v0.0.0", uninstall=True), home)
    check(code == 2, f"the uninstall with an empty dir exited {code}, not 2")
    check("is empty: name the folder" in err,
          f"the uninstall did not refuse with the sentence; stderr: {tail(err)}")


def case_user_readme(ctx):
    d = ctx.root / "userreadme" / "install"
    home = ctx.root / "userreadme" / "home"
    d.mkdir(parents=True)
    user = b"the user's own readme\n"
    (d / "README.md").write_bytes(user)
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0"), home)
    expect_zero(code, err, "the install")
    check((d / "README.md").read_bytes() == user, "the user's README.md was overwritten")
    check("Left alone, because they were there before rgy" in out,
          f"the install did not say the README.md was left alone; stdout: {tail(out)}")
    check((d / "MANUAL.md").read_text() == "this is rgy's MANUAL.md\n",
          "MANUAL.md is not rgy's")
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0", uninstall=True), home)
    expect_zero(code, err, "the uninstall")
    check((d / "README.md").read_bytes() == user, "the uninstall took the user's README.md")
    left = sorted(p.name for p in d.iterdir())
    check(left == ["README.md"], f"something else remains: {left}")


def case_upgrade(ctx):
    d = ctx.root / "upgrade" / "install"
    home = ctx.root / "upgrade" / "home"
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0"), home)
    expect_zero(code, err, "the first install")
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.1"), home)
    expect_zero(code, err, "the upgrade")
    check(not (d / "docs" / "old.md").exists(), "docs/old.md is still there")
    check("Took out 1 document " in out,
          f"the upgrade did not say it took out one document; stdout: {tail(out)}")
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.1", uninstall=True), home)
    expect_zero(code, err, "the uninstall")
    left = sorted(p.name for p in d.iterdir())
    check(not left, f"the folder did not return to empty: {left}")


def case_older_than_record(ctx):
    d = ctx.root / "older" / "install"
    home = ctx.root / "older" / "home"
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0"), home)
    expect_zero(code, err, "the first install")
    (d / RECORD).unlink()
    (d / "README.md").write_bytes(b"other bytes\n")
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0"), home)
    expect_zero(code, err, "the second install")
    check("Left alone" not in out,
          f"the upgrade was not silent; stdout: {tail(out)}")
    check((d / "README.md").read_text() == "this is rgy's README.md\n",
          "README.md is not rgy's again")


def case_no_path(ctx):
    if WINDOWS:
        raise Skip("unix only")
    d = ctx.root / "nopath" / "install"
    home = ctx.root / "nopath" / "home"
    bashrc = home / ".bashrc"
    export_line = f'export PATH="{d}:$PATH"'
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0", no_path=False), home)
    expect_zero(code, err, "the install without --no-path")
    check(bashrc.is_file(), "no .bashrc was written")
    text = bashrc.read_text()
    check("# rgy" in text and export_line in text,
          f"the two-line block is not in .bashrc: {text!r}")
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0", uninstall=True, no_path=True), home)
    expect_zero(code, err, "the uninstall with --no-path")
    check("The PATH was left alone" in out,
          f"the uninstall did not say the PATH was left alone; stdout: {tail(out)}")
    check(export_line in bashrc.read_text(), "the block was removed anyway")
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0", no_path=False), home)
    expect_zero(code, err, "the second install")
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0", uninstall=True, no_path=False), home)
    expect_zero(code, err, "the uninstall without --no-path")
    text = bashrc.read_text()
    check(export_line not in text and "# rgy" not in text,
          f"the block is still in .bashrc: {text!r}")


def case_record_shape(ctx):
    d = ctx.root / "record" / "install"
    home = ctx.root / "record" / "home"
    code, out, err = ctx.run(ctx.cmd(d, "rgy-v0.0.0"), home)
    expect_zero(code, err, "the install")
    data = (d / RECORD).read_bytes()
    check(not data.startswith(b"\xef\xbb\xbf"), "the record starts with a BOM")
    check(b"\r" not in data, "the record carries a CR")
    check(data.endswith(b"\n"), "the record does not end with LF")
    lines = data.split(b"\n")[:-1]
    check(all(lines), "the record has an empty line")
    check(lines == sorted(lines), "the record is not in ordinal (byte) order")
    check(b"README.md" in lines, "the record does not name the root documents")
    check(any(line.startswith(b"docs/") for line in lines),
          "the record does not name the docs tree")


CASES = (
    ("a clean folder returns to empty", case_clean_folder),
    ("the user's documents survive", case_user_docs),
    ("no record leaves the docs folder alone", case_no_record),
    ("an empty install dir is refused", case_empty_dir),
    ("the user's README.md is not overwritten", case_user_readme),
    ("the upgrade takes out what the new release dropped", case_upgrade),
    ("an installation older than the record upgrades silently", case_older_than_record),
    ("--no-path leaves the profile alone", case_no_path),
    ("the record's shape", case_record_shape),
)


def main() -> int:
    tree = Path(__file__).resolve().parent.parent
    root = Path(tempfile.mkdtemp(prefix="rgy-installer-roundtrip-"))
    failures = 0
    try:
        serve = root / "serve"
        build_release(serve)
        server, base = start_server(serve)
        try:
            ctx = Ctx(tree, base, root)
            for name, fn in CASES:
                try:
                    fn(ctx)
                except Skip as e:
                    print(f"ok  {name} (skipped: {e})")
                except CaseFail as e:
                    print(f"FAIL {name}: {e}")
                    failures += 1
                except Exception as e:
                    print(f"FAIL {name}: unexpected {type(e).__name__}: {e}")
                    failures += 1
                else:
                    print(f"ok  {name}")
        finally:
            server.shutdown()
            server.server_close()
    finally:
        shutil.rmtree(root, ignore_errors=True)
    total = len(CASES)
    if failures:
        print(f"{failures} of {total} cases failed")
        return 1
    print(f"all {total} cases passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
