"""Drive the launcher's tray icon through a real bus.

The tray on Linux is a D-Bus service. The launcher registers an item with
the session's StatusNotifierWatcher, and the host -- the bar's own process
-- then asks the item for every property it has. The item writes each
answer into a fixed buffer, and an answer that does not fit is not sent:
the launcher takes the refusal for a dead bus and stops reading. A unit
test can prove the handler; whether the answer then survives a real bus
daemon and a host's own parser is a separate question, and it is the one
this script asks first.

Here the host is the script. A private `dbus-daemon` is the bus (the
user's own bus is not touched), the script owns the watcher's name the way
a real bar does, and the launcher runs on a private `Xvfb` with a home of
its own -- and with the probe for a second client, because a server resets
itself when its last client leaves and the launcher opens the display
twice. When the launcher registers its item, the script asks the item
for what a bar asks -- every property, the tooltip on its own, the menu's
layout, the introspection -- and every answer is parsed by GIO, which is
the freedesktop implementation and not the launcher's.

The second question is about a bus that is there and says nothing -- what
a wedged daemon leaves behind. `--through-silence` replaces the daemon
with a socket that takes every connection and answers none, starts the
launcher for its first frame only (`--smoke`), and times it against the
same start made with a daemon answering. A launcher that waits for the
bus on the thread that draws never shows that frame; the probe reports
how long the silence cost.

Usage:

    python3 tools/tray_sni_probe.py <path-to-rgxy> [--display N]
    python3 tools/tray_sni_probe.py <path-to-rgxy> --through-silence

Needs `dbus-daemon`, `Xvfb` and Python's GIO bindings (`python-gobject`).
The last line is the verdict; the exit code is 0 when it passed.
"""

import argparse
import ctypes
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

import gi

gi.require_version("Gio", "2.0")
gi.require_version("GLib", "2.0")
from gi.repository import Gio, GLib  # noqa: E402


WATCHER = "org.kde.StatusNotifierWatcher"
WATCHER_PATH = "/StatusNotifierWatcher"
ITEM_PATH = "/StatusNotifierItem"
ITEM_IFACE = "org.kde.StatusNotifierItem"
MENU_PATH = "/MenuBar"
MENU_IFACE = "com.canonical.dbusmenu"

# How long the launcher gives the bus before it gives the tray up
# (`WAIT_MS` in `crates/launcher-x11/src/dbus.rs`), and what the probe
# allows on top of it for a machine that is busy.
BUS_BUDGET_SECONDS = 2.0
BUS_SLACK_SECONDS = 4.0

# The watcher's half of the StatusNotifierItem specification, as a bar
# exports it: the item registers, and may read the watcher's properties.
WATCHER_XML = """
<node>
  <interface name="org.kde.StatusNotifierWatcher">
    <method name="RegisterStatusNotifierItem">
      <arg type="s" name="service" direction="in"/>
    </method>
    <method name="RegisterStatusNotifierHost">
      <arg type="s" name="service" direction="in"/>
    </method>
    <property name="RegisteredStatusNotifierItems" type="as" access="read"/>
    <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
    <property name="ProtocolVersion" type="i" access="read"/>
  </interface>
</node>
"""

# What a bar asks an item it has just been told about. Each entry is a
# label, the object, the interface, the member, the call's signature and
# values, and the signature the answer has to have -- which, for a method
# reply, is the tuple of what the method returns.
PROPERTIES = "org.freedesktop.DBus.Properties"
QUESTIONS = [
    ("every property", ITEM_PATH, PROPERTIES, "GetAll", ("(s)", (ITEM_IFACE,)), "(a{sv})"),
    ("the tooltip on its own", ITEM_PATH, PROPERTIES, "Get", ("(ss)", (ITEM_IFACE, "ToolTip")), "(v)"),
    ("the menu's layout", MENU_PATH, MENU_IFACE, "GetLayout", ("(iias)", (0, -1, [])), "(u(ia{sv}av))"),
    ("the introspection", ITEM_PATH, "org.freedesktop.DBus.Introspectable", "Introspect", None, "(s)"),
]


def icons_of(pixmaps):
    """The sizes of an `a(iiay)`: what the host will actually draw."""
    return " ".join("%dx%d" % (width, height) for width, height, _argb in pixmaps)


def describe(label, reply):
    """One line about an answer, made of the bytes that matter.

    An unpacked reply is plain Python: the dictionary, then lists."""
    if label == "every property":
        props = reply.unpack()[0]
        icon = icons_of(props["IconPixmap"]) if "IconPixmap" in props else "none"
        tip_icon = icons_of(props["ToolTip"][1]) if "ToolTip" in props else "none"
        return "%d properties; IconPixmap %s; the tooltip's icon %s" % (
            len(props),
            icon,
            tip_icon,
        )
    if label == "the tooltip on its own":
        return "the tooltip's icon %s" % icons_of(reply.unpack()[0][1])
    if label == "the menu's layout":
        revision, layout = reply.unpack()
        return "revision %d; %d rows under the root" % (revision, len(layout[2]))
    xml = reply.unpack()[0]
    return "%d bytes of XML" % len(xml.encode("utf-8"))


class Host:
    """The bar's half of the protocol: the watcher's name, and the
    questions a bar asks as soon as an item registers."""

    def __init__(self, bus, loop):
        self.bus = bus
        self.loop = loop
        self.items = []
        self.answered = 0
        self.asked = False
        self.escaped = False
        self.registration = bus.register_object(
            WATCHER_PATH,
            Gio.DBusNodeInfo.new_for_xml(WATCHER_XML).interfaces[0],
            self._method,
            None,
            self._property,
        )
        self.owner = Gio.bus_own_name_on_connection(
            bus, WATCHER, Gio.BusNameOwnerFlags.NONE, None, None
        )

    def _method(self, connection, sender, path, interface, name, args, invocation):
        if name == "RegisterStatusNotifierItem":
            self.items.append(args.unpack()[0])
            invocation.return_value(None)
            # The question is asked outside the handler: an answer to a
            # call made from inside one would wait for the loop this
            # handler is running in.
            GLib.idle_add(self.ask)
            return
        if name == "RegisterStatusNotifierHost":
            invocation.return_value(None)
            return
        invocation.return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod", name)

    def _property(self, connection, sender, path, interface, name):
        if name == "RegisteredStatusNotifierItems":
            return GLib.Variant("as", self.items)
        if name == "IsStatusNotifierHostRegistered":
            return GLib.Variant("b", True)
        if name == "ProtocolVersion":
            return GLib.Variant("i", 0)
        return None

    def ask(self):
        if self.asked:
            return False
        self.asked = True
        service = self.items[-1]
        started = time.monotonic()
        try:
            self.ask_all(service)
        except Exception as error:
            # A probe that dies in its own question would leave the loop
            # running to the budget; it says so and lets the probe end.
            print("the probe itself failed: %r" % (error,))
            self.escaped = True
        print(
            "the bar's questions took %.0f ms altogether"
            % ((time.monotonic() - started) * 1000)
        )
        self.loop.quit()
        return False

    def ask_all(self, service):
        for label, path, interface, member, call, answer in QUESTIONS:
            params = GLib.Variant(*call) if call else None
            try:
                reply = self.bus.call_sync(
                    service,
                    path,
                    interface,
                    member,
                    params,
                    GLib.VariantType(answer),
                    Gio.DBusCallFlags.NONE,
                    5000,
                    None,
                )
            except GLib.Error as error:
                print("UNANSWERED  %s: %s" % (label, error.message))
                continue
            self.answered += 1
            print("ANSWERED    %s: %s" % (label, describe(label, reply)))

    def release(self):
        Gio.bus_unown_name(self.owner)
        self.bus.unregister_object(self.registration)


class Silence:
    """A bus that is there and says nothing: every connection is taken,
    none is answered, and none is closed -- a closed connection is an
    answer too."""

    def __init__(self, root):
        self.taken = []
        self.server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.server.bind(os.path.join(root, "silent.sock"))
        self.server.listen(16)
        self.thread = threading.Thread(target=self._take, daemon=True)
        self.thread.start()

    def _take(self):
        while True:
            try:
                connection, _ = self.server.accept()
            except OSError:
                return
            self.taken.append(connection)

    @property
    def address(self):
        return "unix:path=" + self.server.getsockname()

    def release(self):
        self.server.close()
        for connection in self.taken:
            connection.close()


_ASKED = False
_X11 = None


def xlib():
    """Xlib, loaded once: the same `libX11.so.6` the launcher loads.

    `None` when this machine has none, and then the launcher cannot open
    a display here either. The probe says so and stops: it has no
    question it could ask."""
    global _ASKED, _X11
    if not _ASKED:
        _ASKED = True
        try:
            _X11 = ctypes.CDLL("libX11.so.6")
        except OSError:
            return None
        _X11.XOpenDisplay.restype = ctypes.c_void_p
        _X11.XOpenDisplay.argtypes = [ctypes.c_char_p]
        _X11.XCloseDisplay.restype = None
        _X11.XCloseDisplay.argtypes = [ctypes.c_void_p]
    return _X11


def opened_by_xlib(number):
    """The display opened by Xlib with `DISPLAY` naming it: the pointer,
    or zero when the server took no client. The variable is put back,
    and the connection is the caller's to keep or to close."""
    had = os.environ.get("DISPLAY")
    os.environ["DISPLAY"] = ":%d" % number
    try:
        return xlib().XOpenDisplay(None)
    finally:
        if had is None:
            os.environ.pop("DISPLAY", None)
        else:
            os.environ["DISPLAY"] = had


def xlib_opens(number):
    """Whether Xlib can open the display right now: opened, and closed
    at once.

    A question for a display that is somebody's. On the probe's own
    server that close is the last client leaving (`Keeper` says what it
    costs), so the stage asks it only while its kept client is there."""
    opened = opened_by_xlib(number)
    if opened:
        xlib().XCloseDisplay(opened)
    return bool(opened)


class Keeper:
    """A client that stays on the private display for as long as the
    probe does.

    A display server resets itself when its last client goes away, and
    the launcher opens the display twice: it asks whether the session has
    one by opening a display and closing it (`session::available`), and
    then the window opens its own. MEASURED on the CachyOS box on
    2026-12-26, with a C client doing the same on a private `Xvfb`: idle,
    the second open waited the reset out (33 to 39 ms); with every core
    of the machine busy, the second open failed 12 times out of 12, about
    a millisecond in. The server's log held one re-initialisation of its
    screens for every client that left, and the same client with nothing
    closed before its second open was answered 12 times out of 12 under
    the same load. The launcher, the only client its server had, said
    "the X display could not be opened" four times out of four.

    A desktop always has other clients. This one is the probe's, and
    from the moment it is taken the launcher is never the last.
    """

    def __init__(self, number):
        self.number = number
        self.display = opened_by_xlib(number)

    @classmethod
    def take(cls, number):
        """The display taken and kept, or `None` while the server takes
        no client: its socket answers a connection before the server can
        serve one, and an open that lands there is refused."""
        taken = cls(number)
        return taken if taken.display else None

    def release(self):
        """Let the display go, while the server is still there: a close
        is a message to it."""
        if self.display:
            xlib().XCloseDisplay(self.display)
            self.display = None


def a_free_display():
    """A display number nobody has: neither a lock file nor a server."""
    for number in range(170, 200):
        if os.path.exists("/tmp/.X%d-lock" % number):
            continue
        if not xlib_opens(number):
            return number
    raise SystemExit("no display number between 170 and 199 is free")


def stop(child):
    """End a child the script started, and wait for it to be gone."""
    if child is None or child.poll() is not None:
        return
    for number in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(child.pid, number)
        except ProcessLookupError:
            return
        try:
            child.wait(timeout=10)
            return
        except subprocess.TimeoutExpired:
            continue


def the_tail(path, said):
    """The last lines of a log, labelled: what a process said before it
    left the question unanswered."""
    try:
        with open(path, "rb") as written:
            lines = written.read().decode("utf-8", "replace").splitlines()
    except OSError:
        return
    for line in lines[-12:]:
        print("  %s: %s" % (said, line))


class Stage:
    """A private display, and whatever bus the mode asks for."""

    def __init__(self, number):
        self.root = tempfile.mkdtemp(prefix="rgy-tray-probe-")
        self.number = number
        self.xvfb = None
        self.keeper = None
        self.daemon = None
        self.runs = 0
        self.log = open(os.path.join(self.root, "xvfb.log"), "wb")
        self.env = dict(os.environ)
        self.env.pop("WAYLAND_DISPLAY", None)
        self.env["DISPLAY"] = ":%d" % number
        # No run reaches the user's bus: the address is one nobody
        # serves until a mode puts its own there.
        self.env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=" + os.path.join(self.root, "no-bus")

    def bring_the_display_up(self):
        self.xvfb = subprocess.Popen(
            ["Xvfb", ":%d" % self.number, "-screen", "0", "1280x800x24", "-nolisten", "tcp"],
            stdout=self.log,
            stderr=self.log,
            start_new_session=True,
        )
        deadline = time.monotonic() + 20
        while self.keeper is None:
            if self.xvfb.poll() is not None or time.monotonic() > deadline:
                self.log.flush()
                the_tail(self.log.name, "Xvfb said")
                raise SystemExit("Xvfb did not come up on :%d" % self.number)
            self.keeper = Keeper.take(self.number)
            if self.keeper is None:
                time.sleep(0.05)
        # A server that has just begun to answer is asked once more, a
        # moment later, by a second client.
        time.sleep(0.15)
        if not xlib_opens(self.number):
            self.log.flush()
            the_tail(self.log.name, "Xvfb said")
            raise SystemExit("Xvfb answered on :%d and then took no client" % self.number)

    def bring_a_daemon(self):
        self.daemon = subprocess.Popen(
            ["dbus-daemon", "--session", "--print-address"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        address = self.daemon.stdout.readline().decode("utf-8").strip()
        if not address:
            raise SystemExit("dbus-daemon printed no address")
        self.env["DBUS_SESSION_BUS_ADDRESS"] = address
        return address

    def start(self, rgxy, arguments, log_name):
        """Start the launcher with a home no run has used before.

        A home of its own keeps nothing it writes the user's; a new one
        for every run keeps one run's caches from paying another's start
        up -- a font cache built by the first run would make the second
        look faster than it is."""
        self.runs += 1
        home = os.path.join(self.root, "home-%d" % self.runs)
        places = {
            "HOME": home,
            "XDG_CONFIG_HOME": os.path.join(home, ".config"),
            "XDG_CACHE_HOME": os.path.join(home, ".cache"),
            "XDG_DATA_HOME": os.path.join(home, ".local", "share"),
            "XDG_STATE_HOME": os.path.join(home, ".local", "state"),
            "XDG_RUNTIME_DIR": os.path.join(home, "runtime"),
        }
        for place in places.values():
            os.makedirs(place, mode=0o700, exist_ok=True)
        self.env.update(places)
        log = open(os.path.join(self.root, log_name), "wb")
        child = subprocess.Popen(
            [rgxy, "--no-hook", *arguments],
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=log,
            env=self.env,
            start_new_session=True,
        )
        return child, log

    def release(self):
        # The kept client goes first, and only while its server is there
        # to be told. Then the children, each on its own: a step that
        # raises must not be the reason the display server outlives the
        # probe.
        if self.keeper is not None and self.xvfb is not None and self.xvfb.poll() is None:
            self.keeper.release()
        for child in (self.daemon, self.xvfb):
            stop(child)
        self.log.close()
        # The folder is the probe's, and the probe takes it with it.
        shutil.rmtree(self.root, ignore_errors=True)


def through_the_bus(rgxy, stage, budget):
    """The bar's questions, asked of the item on a real daemon."""
    address = stage.bring_a_daemon()
    bus = Gio.DBusConnection.new_for_address_sync(
        address,
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
        | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
        None,
        None,
    )
    loop = GLib.MainLoop()
    host = Host(bus, loop)

    def gave_up():
        loop.quit()
        return False

    timer = GLib.timeout_add(int(budget * 1000), gave_up)
    launcher, log = stage.start(rgxy, ["--show"], "rgxy.log")
    code = 2
    try:
        loop.run()
        if host.asked:
            # A timeout that fired has taken its own source away.
            GLib.source_remove(timer)
        if not host.asked:
            print(
                "the launcher registered no item within %.0f s (exit %s)"
                % (budget, launcher.poll())
            )
            log.flush()
            stage.log.flush()
            the_tail(log.name, "rgxy said")
            the_tail(stage.log.name, "Xvfb said")
        elif host.escaped:
            code = 2
        else:
            code = 0 if host.answered == len(QUESTIONS) else 1
        print(
            "tray probe: %d of %d questions answered"
            % (host.answered, len(QUESTIONS))
        )
    finally:
        stop(launcher)
        log.close()
        try:
            host.release()
        except GLib.Error:
            pass
    return code


def first_frame(rgxy, stage, log_name, budget):
    """Start the launcher for its first frame only, and time the frame.

    `--smoke` ends the launcher as soon as the frame is on the display,
    so the exit is the frame: its code and the time it took."""
    started = time.monotonic()
    launcher, log = stage.start(rgxy, ["--smoke"], log_name)
    try:
        try:
            launcher.wait(timeout=budget)
        except subprocess.TimeoutExpired:
            return None, time.monotonic() - started
        return launcher.returncode, time.monotonic() - started
    finally:
        stop(launcher)
        log.close()


def through_silence(rgxy, stage, budget):
    """The launcher's first frame against a bus that says nothing, timed
    against the same frame with a daemon answering."""
    stage.bring_a_daemon()
    answered, with_daemon = first_frame(rgxy, stage, "rgxy-daemon.log", budget)
    stop(stage.daemon)
    stage.daemon = None
    stage.env.pop("DBUS_SESSION_BUS_ADDRESS", None)
    if answered is None:
        the_tail(os.path.join(stage.root, "rgxy-daemon.log"), "rgxy said")
        print("tray probe: with a bus that answers, the first frame never came")
        return 2
    print(
        "with a bus that answers: the first frame came after %.1f s (exit %d)"
        % (with_daemon, answered)
    )

    silence = Silence(stage.root)
    stage.env["DBUS_SESSION_BUS_ADDRESS"] = silence.address
    try:
        came, with_silence = first_frame(rgxy, stage, "rgxy-silent.log", budget)
        asked = len(silence.taken)
    finally:
        silence.release()
    if came is None:
        the_tail(os.path.join(stage.root, "rgxy-silent.log"), "rgxy said")
        print(
            "tray probe: with a bus that says nothing, no first frame came in %.0f s"
            % (with_silence,)
        )
        return 1
    cost = with_silence - with_daemon
    print(
        "with a bus that says nothing: the first frame came after %.1f s (exit %d); "
        "that bus was asked %d time(s)"
        % (with_silence, came, asked)
    )
    allowed = BUS_BUDGET_SECONDS + BUS_SLACK_SECONDS
    if came != answered or asked == 0 or cost > allowed:
        print(
            "tray probe: the silence cost the window %.1f s (allowed %.1f s), "
            "exit %d against %d, the silent bus asked %d time(s)"
            % (cost, allowed, came, answered, asked)
        )
        return 1
    print(
        "tray probe: the silence cost the first frame %.1f s and the frame came"
        % (cost,)
    )
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("rgxy", help="the launcher, built for this host")
    parser.add_argument("--display", type=int, help="the Xvfb display number")
    parser.add_argument("--timeout", type=float, default=45.0, help="seconds to wait for the item")
    parser.add_argument(
        "--through-silence",
        action="store_true",
        help="time the first frame against a bus that says nothing",
    )
    args = parser.parse_args()
    if xlib() is None:
        raise SystemExit(
            "no libX11.so.6 for Python to load: the launcher cannot open a display here either"
        )
    number = args.display if args.display is not None else a_free_display()
    stage = Stage(number)
    try:
        stage.bring_the_display_up()
        if args.through_silence:
            code = through_silence(args.rgxy, stage, args.timeout)
        else:
            code = through_the_bus(args.rgxy, stage, args.timeout)
    finally:
        stage.release()
    sys.exit(code)


if __name__ == "__main__":
    main()
