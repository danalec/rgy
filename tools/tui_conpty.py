"""Drive the terminal interface through a Windows pseudo-console.

`tools/tui_pty.py` asks the question on unix, where a pseudo-terminal is a
`pty` away: does a preview that was read on the machine's thread land on the
screen while nobody types? The Windows half of the same read loop had no
driver at all, and the record said why — "a pseudo-terminal is a Unix object
and conhost does not offer one". That is not true of this host: Windows has
`CreatePseudoConsole`, and the interface already knows it
(`PSEUDOCONSOLE_WINDOW_CLASS` in `bins/search-ui/src/term.rs` chooses the VT
byte read path when it is on one). What was missing is the driver, and this
is it: a pseudo-console of a size, the interface on it, keys written into its
input and the frame read back from its output.

Usage: `python tools/tui_conpty.py <path-to-rgxy> <path-to-searchd>`

A pass is the keys arriving, the panel saying it is reading, and the
preview's line in the frame with no key pressed between the ask and the
answer — the same pass the unix driver asks for. A resize while idle is
measured too and printed, but it is not evidence of the tick: a resize wakes
the loop by itself (`ENABLE_WINDOW_INPUT`), and with the tick at 600 s the
frame was still redrawn. The last line says which happened and the exit code
carries the answer.

Everything is declared here and nothing is imported from the tree: this is a
probe, and a probe that borrows the code it measures cannot measure it.
"""

import ctypes
import ctypes.wintypes as wt
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

k32 = ctypes.WinDLL("kernel32", use_last_error=True)

# The file the search finds and the preview reads.
NAME = "notes.txt"
LINE = "first line of the file"

# The terminal the interface is put on. A console with no size is a frame
# that is never drawn, and the size is given to the pseudo-console at its
# creation — which is the one thing a unix pty cannot do.
ROWS, COLS = 30, 100

ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07]*(\x07|\x1b\\)")


def strip(text: str) -> str:
    """The text of the frame, without the escapes the terminal reads."""
    return ANSI.sub("", text)


class COORD(ctypes.Structure):
    _fields_ = [("X", ctypes.c_short), ("Y", ctypes.c_short)]


class STARTUPINFOW(ctypes.Structure):
    _fields_ = [
        ("cb", wt.DWORD),
        ("lpReserved", wt.LPWSTR),
        ("lpDesktop", wt.LPWSTR),
        ("lpTitle", wt.LPWSTR),
        ("dwX", wt.DWORD),
        ("dwY", wt.DWORD),
        ("dwXSize", wt.DWORD),
        ("dwYSize", wt.DWORD),
        ("dwXCountChars", wt.DWORD),
        ("dwYCountChars", wt.DWORD),
        ("dwFillAttribute", wt.DWORD),
        ("dwFlags", wt.DWORD),
        ("wShowWindow", wt.WORD),
        ("cbReserved2", wt.WORD),
        ("lpReserved2", ctypes.POINTER(ctypes.c_byte)),
        ("hStdInput", wt.HANDLE),
        ("hStdOutput", wt.HANDLE),
        ("hStdError", wt.HANDLE),
    ]


class STARTUPINFOEXW(ctypes.Structure):
    _fields_ = [
        ("StartupInfo", STARTUPINFOW),
        ("lpAttributeList", ctypes.c_void_p),
    ]


class PROCESS_INFORMATION(ctypes.Structure):
    _fields_ = [
        ("hProcess", wt.HANDLE),
        ("hThread", wt.HANDLE),
        ("dwProcessId", wt.DWORD),
        ("dwThreadId", wt.DWORD),
    ]


# The attribute that hands a child its pseudo-console, and the flags that say
# the extended startup info is there.
PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE = 0x00020016
EXTENDED_STARTUPINFO_PRESENT = 0x00080000
CREATE_UNICODE_ENVIRONMENT = 0x00000400

HANDLE = wt.HANDLE
k32.CreatePipe.argtypes = [
    ctypes.POINTER(HANDLE),
    ctypes.POINTER(HANDLE),
    ctypes.c_void_p,
    wt.DWORD,
]
k32.CreatePipe.restype = wt.BOOL
k32.CreatePseudoConsole.argtypes = [
    COORD,
    HANDLE,
    HANDLE,
    wt.DWORD,
    ctypes.POINTER(HANDLE),
]
k32.CreatePseudoConsole.restype = ctypes.c_long  # HRESULT
k32.ResizePseudoConsole.argtypes = [HANDLE, COORD]
k32.ResizePseudoConsole.restype = ctypes.c_long
k32.ClosePseudoConsole.argtypes = [HANDLE]
k32.ClosePseudoConsole.restype = None
k32.InitializeProcThreadAttributeList.argtypes = [
    ctypes.c_void_p,
    wt.DWORD,
    wt.DWORD,
    ctypes.POINTER(ctypes.c_size_t),
]
k32.InitializeProcThreadAttributeList.restype = wt.BOOL
k32.UpdateProcThreadAttribute.argtypes = [
    ctypes.c_void_p,
    wt.DWORD,
    ctypes.c_size_t,
    ctypes.c_void_p,
    ctypes.c_size_t,
    ctypes.c_void_p,
    ctypes.c_void_p,
]
k32.UpdateProcThreadAttribute.restype = wt.BOOL
k32.DeleteProcThreadAttributeList.argtypes = [ctypes.c_void_p]
k32.DeleteProcThreadAttributeList.restype = None
k32.CreateProcessW.argtypes = [
    wt.LPCWSTR,
    wt.LPWSTR,
    ctypes.c_void_p,
    ctypes.c_void_p,
    wt.BOOL,
    wt.DWORD,
    ctypes.c_void_p,
    wt.LPCWSTR,
    ctypes.POINTER(STARTUPINFOEXW),
    ctypes.POINTER(PROCESS_INFORMATION),
]
k32.CreateProcessW.restype = wt.BOOL
k32.ReadFile.argtypes = [
    HANDLE,
    ctypes.c_void_p,
    wt.DWORD,
    ctypes.POINTER(wt.DWORD),
    ctypes.c_void_p,
]
k32.ReadFile.restype = wt.BOOL
k32.WriteFile.argtypes = [
    HANDLE,
    ctypes.c_void_p,
    wt.DWORD,
    ctypes.POINTER(wt.DWORD),
    ctypes.c_void_p,
]
k32.WriteFile.restype = wt.BOOL
k32.PeekNamedPipe.argtypes = [
    HANDLE,
    ctypes.c_void_p,
    wt.DWORD,
    ctypes.POINTER(wt.DWORD),
    ctypes.POINTER(wt.DWORD),
    ctypes.POINTER(wt.DWORD),
]
k32.PeekNamedPipe.restype = wt.BOOL
k32.CloseHandle.argtypes = [HANDLE]
k32.CloseHandle.restype = wt.BOOL
k32.TerminateProcess.argtypes = [HANDLE, wt.UINT]
k32.TerminateProcess.restype = wt.BOOL
k32.WaitForSingleObject.argtypes = [HANDLE, wt.DWORD]
k32.WaitForSingleObject.restype = wt.DWORD
k32.GetExitCodeProcess.argtypes = [HANDLE, ctypes.POINTER(wt.DWORD)]
k32.GetExitCodeProcess.restype = wt.BOOL
k32.CreateFileW.argtypes = [
    wt.LPCWSTR,
    wt.DWORD,
    wt.DWORD,
    ctypes.c_void_p,
    wt.DWORD,
    wt.DWORD,
    HANDLE,
]
k32.CreateFileW.restype = HANDLE
k32.SetStdHandle.argtypes = [wt.DWORD, HANDLE]
k32.SetStdHandle.restype = wt.BOOL
k32.GetStdHandle.argtypes = [wt.DWORD]
k32.GetStdHandle.restype = HANDLE
k32.SetHandleInformation.argtypes = [HANDLE, wt.DWORD, wt.DWORD]
k32.SetHandleInformation.restype = wt.BOOL

GENERIC_READ = 0x80000000
GENERIC_WRITE = 0x40000000
FILE_SHARE_READ = 0x00000001
FILE_SHARE_WRITE = 0x00000002
OPEN_EXISTING = 3
FILE_ATTRIBUTE_NORMAL = 0x00000080
HANDLE_FLAG_INHERIT = 0x00000001
INVALID_HANDLE = ctypes.c_void_p(-1).value
STD_INPUT_HANDLE = 0xFFFFFFF6
STD_OUTPUT_HANDLE = 0xFFFFFFF5
STD_ERROR_HANDLE = 0xFFFFFFF4

JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x00002000
JOB_OBJECT_EXTENDED_LIMIT_INFORMATION = 9
TH32CS_SNAPPROCESS = 0x00000002


class JOBOBJECT_BASIC_LIMIT_INFORMATION(ctypes.Structure):
    _fields_ = [
        ("PerProcessUserTimeLimit", ctypes.c_int64),
        ("PerJobUserTimeLimit", ctypes.c_int64),
        ("LimitFlags", wt.DWORD),
        ("MinimumWorkingSetSize", ctypes.c_size_t),
        ("MaximumWorkingSetSize", ctypes.c_size_t),
        ("ActiveProcessLimit", wt.DWORD),
        ("Affinity", ctypes.c_size_t),
        ("PriorityClass", wt.DWORD),
        ("SchedulingClass", wt.DWORD),
    ]


class IO_COUNTERS(ctypes.Structure):
    _fields_ = [
        ("ReadOperationCount", ctypes.c_uint64),
        ("WriteOperationCount", ctypes.c_uint64),
        ("OtherOperationCount", ctypes.c_uint64),
        ("ReadTransferCount", ctypes.c_uint64),
        ("WriteTransferCount", ctypes.c_uint64),
        ("OtherTransferCount", ctypes.c_uint64),
    ]


class JOBOBJECT_EXTENDED_LIMIT_INFORMATION(ctypes.Structure):
    _fields_ = [
        ("BasicLimitInformation", JOBOBJECT_BASIC_LIMIT_INFORMATION),
        ("IoInfo", IO_COUNTERS),
        ("ProcessMemoryLimit", ctypes.c_size_t),
        ("JobMemoryLimit", ctypes.c_size_t),
        ("PeakProcessMemoryUsed", ctypes.c_size_t),
        ("PeakJobMemoryUsed", ctypes.c_size_t),
    ]


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wt.DWORD),
        ("cntUsage", wt.DWORD),
        ("th32ProcessID", wt.DWORD),
        ("th32DefaultHeapID", ctypes.c_size_t),
        ("th32ModuleID", wt.DWORD),
        ("cntThreads", wt.DWORD),
        ("th32ParentProcessID", wt.DWORD),
        ("pcPriClassBase", ctypes.c_long),
        ("dwFlags", wt.DWORD),
        ("szExeFile", ctypes.c_wchar * 260),
    ]


k32.CreateJobObjectW.argtypes = [ctypes.c_void_p, wt.LPCWSTR]
k32.CreateJobObjectW.restype = HANDLE
k32.SetInformationJobObject.argtypes = [
    HANDLE,
    ctypes.c_int,
    ctypes.c_void_p,
    wt.DWORD,
]
k32.SetInformationJobObject.restype = wt.BOOL
k32.AssignProcessToJobObject.argtypes = [HANDLE, HANDLE]
k32.AssignProcessToJobObject.restype = wt.BOOL
k32.CreateToolhelp32Snapshot.argtypes = [wt.DWORD, wt.DWORD]
k32.CreateToolhelp32Snapshot.restype = HANDLE
k32.Process32FirstW.argtypes = [HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
k32.Process32FirstW.restype = wt.BOOL
k32.Process32NextW.argtypes = [HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
k32.Process32NextW.restype = wt.BOOL
k32.OpenProcess.argtypes = [wt.DWORD, wt.BOOL, wt.DWORD]
k32.OpenProcess.restype = HANDLE


def a_job_that_dies_with_its_owner() -> HANDLE:
    """A job object whose members are killed when its handle is closed."""
    job = k32.CreateJobObjectW(None, None)
    check(job is not None and job != 0, "CreateJobObjectW")
    limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION()
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    check(
        k32.SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            ctypes.byref(limits),
            ctypes.sizeof(limits),
        ),
        "SetInformationJobObject",
    )
    return job


def descendants(pid: int) -> list:
    """Every process below `pid`, as `(pid, name)` pairs."""
    snapshot = k32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if snapshot is None or snapshot == INVALID_HANDLE:
        return []
    children = {}
    entry = PROCESSENTRY32W()
    entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
    try:
        ok = k32.Process32FirstW(snapshot, ctypes.byref(entry))
        while ok:
            children.setdefault(entry.th32ParentProcessID, []).append(
                (entry.th32ProcessID, entry.szExeFile)
            )
            ok = k32.Process32NextW(snapshot, ctypes.byref(entry))
    finally:
        k32.CloseHandle(snapshot)
    found = []
    stack = [pid]
    while stack:
        for child_pid, name in children.get(stack.pop(), []):
            found.append((child_pid, name))
            stack.append(child_pid)
    return found


def check(ok: int, what: str) -> None:
    if not ok:
        raise OSError(f"{what} failed: {ctypes.get_last_error()}")


class Console:
    """A pseudo-console with a child on it, and the frame it wrote."""

    def __init__(
        self,
        command: list,
        env: dict,
        rows: int,
        cols: int,
        command_line: str = None,
    ) -> None:
        self.text = ""
        in_read = HANDLE()
        in_write = HANDLE()
        out_read = HANDLE()
        out_write = HANDLE()
        check(k32.CreatePipe(ctypes.byref(in_read), ctypes.byref(in_write), None, 0),
              "CreatePipe(input)")
        check(k32.CreatePipe(ctypes.byref(out_read), ctypes.byref(out_write), None, 0),
              "CreatePipe(output)")

        self.pcon = HANDLE()
        size = COORD(cols, rows)
        hresult = k32.CreatePseudoConsole(
            size, in_read, out_write, 0, ctypes.byref(self.pcon)
        )
        if hresult != 0:
            raise OSError(f"CreatePseudoConsole failed: 0x{hresult & 0xFFFFFFFF:08X}")
        # The ends the child reads and writes are the pseudo-console's now:
        # keeping them open here would hold a pipe the child must be alone on.
        k32.CloseHandle(in_read)
        k32.CloseHandle(out_write)
        self.input = in_write
        self.output = out_read

        # The attribute list is asked for its size first, and the second call
        # is the one that builds it.
        size_needed = ctypes.c_size_t(0)
        k32.InitializeProcThreadAttributeList(None, 1, 0, ctypes.byref(size_needed))
        self.attributes = ctypes.create_string_buffer(size_needed.value)
        check(
            k32.InitializeProcThreadAttributeList(
                ctypes.cast(self.attributes, ctypes.c_void_p),
                1,
                0,
                ctypes.byref(size_needed),
            ),
            "InitializeProcThreadAttributeList",
        )
        check(
            k32.UpdateProcThreadAttribute(
                ctypes.cast(self.attributes, ctypes.c_void_p),
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                ctypes.cast(self.pcon, ctypes.c_void_p),
                ctypes.sizeof(HANDLE),
                None,
                None,
            ),
            "UpdateProcThreadAttribute",
        )

        startup = STARTUPINFOEXW()
        startup.StartupInfo.cb = ctypes.sizeof(STARTUPINFOEXW)
        startup.lpAttributeList = ctypes.cast(self.attributes, ctypes.c_void_p)
        info = PROCESS_INFORMATION()
        environment = "\0".join(f"{k}={v}" for k, v in env.items()) + "\0\0"
        # A command line given whole is used as it is: a shell's own quoting
        # (`cmd /c "echo hi >CON"`) does not survive being quoted part by part.
        line = command_line if command_line is not None else " ".join(
            f'"{part}"' for part in command
        )
        check(
            k32.CreateProcessW(
                command[0],
                line,
                None,
                None,
                False,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                ctypes.create_unicode_buffer(environment),
                None,
                ctypes.byref(startup),
                ctypes.byref(info),
            ),
            "CreateProcessW",
        )
        k32.CloseHandle(info.hThread)
        self.process = info.hProcess
        self.pid = info.dwProcessId

    def write(self, data: bytes) -> None:
        written = wt.DWORD(0)
        check(
            k32.WriteFile(self.input, data, len(data), ctypes.byref(written), None),
            "WriteFile",
        )

    def resize(self, rows: int, cols: int) -> None:
        hresult = k32.ResizePseudoConsole(self.pcon, COORD(cols, rows))
        if hresult != 0:
            raise OSError(f"ResizePseudoConsole failed: 0x{hresult & 0xFFFFFFFF:08X}")

    def pump(self, seconds: float) -> str:
        """Read for a while, and return the whole frame so far."""
        deadline = time.monotonic() + seconds
        chunk = ctypes.create_string_buffer(65536)
        while time.monotonic() < deadline:
            available = wt.DWORD(0)
            if not k32.PeekNamedPipe(
                self.output, None, 0, None, ctypes.byref(available), None
            ):
                return self.text
            if available.value == 0:
                time.sleep(0.05)
                continue
            read = wt.DWORD(0)
            if not k32.ReadFile(
                self.output, chunk, min(available.value, 65536), ctypes.byref(read), None
            ):
                return self.text
            if read.value == 0:
                return self.text
            self.text += chunk.raw[: read.value].decode("utf-8", errors="replace")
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

    def exit_code(self):
        """The child's exit code, or `None` while it is still running."""
        code = wt.DWORD(0)
        if not k32.GetExitCodeProcess(self.process, ctypes.byref(code)):
            return None
        # `STILL_ACTIVE` is the platform's "running", and it is also a legal
        # exit code; the wait below is what tells the two apart.
        if code.value == 259 and k32.WaitForSingleObject(self.process, 0) == 0x00000102:
            return None
        return code.value

    def close(self) -> None:
        k32.TerminateProcess(self.process, 1)
        k32.WaitForSingleObject(self.process, 5000)
        k32.DeleteProcThreadAttributeList(ctypes.cast(self.attributes, ctypes.c_void_p))
        k32.ClosePseudoConsole(self.pcon)
        for handle in (self.input, self.output, self.process):
            k32.CloseHandle(handle)


def on_console(argv: list) -> int:
    """Run `argv` with the console's own handles as its standard handles.

    A process created on a pseudo-console inherits the standard handles of
    the process that created it, and this driver is started from a shell
    whose handles are pipes — so the interface, which asks
    `stdout().is_terminal()` before it draws anything, would find a pipe and
    leave at once. Measured: a child spawned here writes to `CON` and the
    text arrives on the pseudo-console's pipe, while its plain stdout goes to
    the driver's own. The console's handles are therefore opened by name
    (`CONIN$`, `CONOUT$` — the console this process is attached to, which is
    the pseudo-console), made the standard handles, marked inheritable, and
    the real program is started on them. This is the shim `script(1)` is on
    unix: it hands over the terminal, it does not pretend to be one.
    """
    conin = k32.CreateFileW(
        "CONIN$",
        GENERIC_READ | GENERIC_WRITE,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        None,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        None,
    )
    if conin is None or conin == INVALID_HANDLE:
        raise OSError(f"CONIN$ failed: {ctypes.get_last_error()}")
    conout = k32.CreateFileW(
        "CONOUT$",
        GENERIC_READ | GENERIC_WRITE,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        None,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        None,
    )
    if conout is None or conout == INVALID_HANDLE:
        raise OSError(f"CONOUT$ failed: {ctypes.get_last_error()}")
    for which, handle in (
        (STD_INPUT_HANDLE, conin),
        (STD_OUTPUT_HANDLE, conout),
        (STD_ERROR_HANDLE, conout),
    ):
        check(k32.SetStdHandle(which, handle), "SetStdHandle")
        check(
            k32.SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT),
            "SetHandleInformation",
        )
    child = subprocess.Popen(argv, close_fds=False)
    # The program is a grandchild of the driver, and the driver ends the
    # trampoline: a job object whose members die with its handle is what
    # makes that end the program too, instead of leaving it on a console
    # that is about to be closed.
    job = a_job_that_dies_with_its_owner()
    check(
        k32.AssignProcessToJobObject(job, HANDLE(child._handle)),
        "AssignProcessToJobObject",
    )
    return child.wait()


def drive(rgxy: str, searchd: str, raw: bool = False) -> int:
    root = tempfile.mkdtemp(prefix="rgy-tui-conpty-")
    pipe = f"rgy-tui-conpty-{os.getpid()}"
    tree = os.path.join(root, "tree")
    os.makedirs(tree)
    with open(os.path.join(tree, NAME), "w", encoding="utf-8") as handle:
        handle.write(LINE + "\n")

    daemon_log = open(os.path.join(root, "daemon.log"), "w+", encoding="utf-8")
    daemon = subprocess.Popen(
        [searchd, "--root", tree, "--listen", f"pipe:{pipe}"],
        stdout=daemon_log,
        stderr=daemon_log,
        env={**os.environ, "RGY_INDEX_DIR": os.path.join(root, "idx")},
    )
    console = None
    try:
        # The daemon binds the pipe and walks the tree before it answers.
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and not os.path.exists(rf"\\.\pipe\{pipe}"):
            time.sleep(0.05)
        daemon_up = os.path.exists(rf"\\.\pipe\{pipe}")

        console = Console(
            [
                sys.executable,
                os.path.abspath(__file__),
                "--on-console",
                rgxy,
                "--tui",
                "--endpoint",
                f"pipe:{pipe}",
            ],
            {**os.environ, "RGY_LANG": "en"},
            ROWS,
            COLS,
        )

        # The frame is up before any key is sent.
        screen = console
        screen.wait_for("rgxy", 30)
        frame_up = "rgxy" in screen.frame()
        # And nothing of the file is in it yet: the preview has not been
        # asked for, so a detector that says "landed" from here on would be
        # reading a frame that was already there.
        nothing_before = LINE not in screen.frame()
        if raw:
            # What the pipe really carried, before any stripping: a blank
            # frame is either a child that died or a driver that reads wrong,
            # and the bytes say which.
            print(f"--- raw: {len(screen.text)} bytes, child exit {screen.exit_code()} ---")
            print(repr(screen.text[:3000]))
            print("--- end raw ---")
            sys.stdout.flush()

        # The keys arrive: the field takes the query and the frame shows it.
        screen.write(b"notes")
        frame = screen.wait_for(NAME, 30)
        keys_arrived = NAME in frame

        # The preview is asked for, and the panel says it is being read.
        screen.write(b"\x10")  # Ctrl+P
        pending = screen.wait_for("reading", 10)
        said_reading = "reading" in pending

        # And the answer lands with no key pressed between the ask and the
        # answer: this is the whole point of the tick in the loop.
        frame = screen.wait_for(LINE, 20)
        landed = LINE in frame

        # A resize while nobody types, for the record and not as evidence of
        # the tick: a resize wakes the loop by itself (`ENABLE_WINDOW_INPUT`
        # delivers a `WINDOW_BUFFER_SIZE_EVENT`), and the control measured it
        # — with the tick at 600 s the frame was still redrawn. What the tick
        # is for is the line above: the preview landing while nobody types.
        #
        # The detector counts the file's name in the frame, because a redraw
        # writes the same text again; one that compared lengths would say yes
        # to two blank frames.
        before = screen.frame().count(NAME)
        screen.resize(ROWS + 8, COLS + 20)
        after = screen.wait_for(NAME, 10).count(NAME)
        redrawn = after > before

        tail = screen.frame()[-2000:]
        bytes_read = len(screen.text)
        child_exit = screen.exit_code()

        # The console goes before the verdict: what the run leaves behind is
        # part of the answer. The trampoline's job object takes the program
        # with it; the sweep below is the second net, and the count is
        # printed so a leak is measured and not assumed.
        trampoline = console.pid
        console.close()
        console = None
        left = descendants(trampoline)
        for pid, _ in left:
            handle = k32.OpenProcess(0x0001, False, pid)  # PROCESS_TERMINATE
            if handle:
                k32.TerminateProcess(handle, 1)
                k32.CloseHandle(handle)

        print("---")
        print(
            f"daemon_up={daemon_up} "
            f"frame_up={frame_up} "
            f"nothing_before_asking={nothing_before} "
            f"keys_arrived={keys_arrived} "
            f"said_reading={said_reading} "
            f"preview_landed_while_idle={landed} "
            f"redrew_after_resize={redrawn} "
            f"bytes_read={bytes_read} "
            f"child_exit={child_exit} "
            f"leftovers={len(left)}"
        )
        print("--- the frame, as the terminal read it ---")
        print(tail)
        sys.stdout.flush()
        passed = (
            daemon_up
            and frame_up
            and nothing_before
            and keys_arrived
            and said_reading
            and landed
            and not left
        )
        print(
            "PASS: the keys arrived, the panel said it was reading, and the "
            "preview landed while nobody typed"
            if passed
            else "FAIL: see the frame above"
        )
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
        if console is not None:
            try:
                console.close()
            except Exception:
                pass
        try:
            daemon.terminate()
            daemon.wait(timeout=5)
        except Exception:
            try:
                daemon.kill()
            except Exception:
                pass
        daemon_log.close()
        shutil.rmtree(root, ignore_errors=True)


def main() -> int:
    if len(sys.argv) > 2 and sys.argv[1] == "--on-console":
        # The other half of the driver: this process is on the pseudo-console
        # and hands the console's own handles to the program it starts.
        return on_console(sys.argv[2:])
    args = [arg for arg in sys.argv[1:] if not arg.startswith("--")]
    if len(args) < 2:
        print(__doc__)
        return 2
    return drive(args[0], args[1], raw="--raw" in sys.argv)


if __name__ == "__main__":
    raise SystemExit(main())
