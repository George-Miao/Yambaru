"""Exercise the public GlobalShortcuts portal in the offline, single-VKMS login."""

from collections import deque
from configparser import ConfigParser
from contextlib import contextmanager, redirect_stdout
from itertools import count
import json
import os
from pathlib import Path
import resource
from select import select
import signal
from subprocess import DEVNULL, PIPE, Popen, run
import sys
import traceback

from evdev import ecodes as e

from cast import BACKEND as CAST_BACKEND, BUS, CAST, PARAMS, PATH, PORTAL, launched, locked, owner, query, shown
from desktop import KEYS, chord, desktop
from lock import inventory, native, press, wait_for
from login import CONFIG, INSTALLED, check_environment, publish_pid, request_reload
from native import devices, key
from pad import open_pad
from session import DISPLAY, RUNTIME, pilot, start, vkms_port


COMBINED = "yambaru.combined-portals=1" in PARAMS
ROOT = RUNTIME / "shortcuts-test"
PROFILE = ROOT / CONFIG
APP_ID = "org.yambaru.ShortcutTest"
BACKEND = "org.freedesktop.impl.portal.desktop.yambaru.shortcuts"
SHORTCUTS = "org.freedesktop.portal.GlobalShortcuts"
REQUEST = "org.freedesktop.portal.Request"
SESSION = "org.freedesktop.portal.Session"
DESCRIPTION = "Push to talk"
BOUND = {"shortcuts": [("talk", {"description": DESCRIPTION, "trigger_description": "Super+Y"})]}


def require_guest():
    if not (__debug__ and Path(__file__).resolve().is_relative_to("/nix/store") and
            (INSTALLED / "shortcuts-guest").samefile(__file__) and
            "yambaru.shortcuts-test=1" in Path("/proc/cmdline").read_text().split() and
            Path("/run/start-yambaru").is_fifo() and
            (RUNTIME / "tty-session").stat().st_uid == 1000 and vkms_port().is_file() and
            not any(Path("/sys/class/net").glob("*/device"))):
        raise SystemExit("requires the disposable shortcuts guest")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def login(connector):
    assert os.getuid() == os.geteuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    command = entry["Desktop Entry"]["Exec"]
    assert Path(command).is_absolute()
    settings = (RUNTIME / "output.toml").read_text()
    assert connector in settings
    # Give foot the same app ID. Its focus must not authorize a different
    # process, even one with a visible native window and a registered ID.
    settings += f'''
[scene.window]
motion.reduced = true
[desktop]
global_shortcuts = true
screencast = {str(COMBINED).lower()}
ipc_reload = true
autostart = {json.dumps([["foot", f"--app-id={APP_ID}"]])}
[[keyboard.extra_bindings]]
code = {e.KEY_I}
modifiers = ["super"]
action = "stop-global-shortcuts"
'''
    PROFILE.parent.mkdir(parents=True)
    PROFILE.with_suffix(".removed").write_text(settings)
    settings += f'''
[[keyboard.extra_bindings]]
code = {e.KEY_Y}
modifiers = ["super"]
action = "global-shortcut"
app_id = "{APP_ID}"
name = "talk"
'''
    PROFILE.write_text(settings)
    PROFILE.with_suffix(".restored").write_text(settings)
    publish_pid(os.getpid())
    os.execve(command, [command], dict(os.environ, XDG_CONFIG_HOME=str(ROOT),
                                      DBUS_SESSION_BUS_ADDRESS=BUS))


def dispatch_until(ready):
    # The controller bounds every command, including mapping and GTK focus
    # transitions. Pump Wayland and D-Bus together, even between commands.
    context = GLib.MainContext.default()
    while not ready():
        context.iteration(True)


class Portal:
    def __init__(self):
        # Keep the app's connection separate from GTK's own portal traffic.
        flags = (Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
                 Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION)
        self.bus = Gio.DBusConnection.new_for_address_sync(BUS, flags, None, None)

        self.backend = launched(self.bus, BACKEND)
        self.frontend = launched(self.bus, PORTAL)
        assert self.call("org.freedesktop.host.portal.Registry", "Register", "sa{sv}", APP_ID, {}) == ()
        assert self.call("org.freedesktop.DBus.Properties", "Get", "ss", SHORTCUTS, "version") == (1,)
        if COMBINED:
            self.capture_ready()
        else:
            assert not self.has_capture() and owner(self.bus, CAST_BACKEND) is None
        self.sender = self.bus.get_unique_name()[1:].replace(".", "_")
        self.tokens = count()
        self.events = events = deque()

        def receive(connection, sender, path, interface, member, payload, *unused):
            events.append((path, interface, member, payload))

        # Only unicast replies and signals for this connection. One ordered
        # queue catches duplicate edges and Closed overtaking Deactivated.
        for interface, name, path in ((REQUEST, "Response", None), (SESSION, "Closed", None),
                                      (SHORTCUTS, None, PATH)):
            self.bus.signal_subscribe(PORTAL, interface, name, path, None,
                                      Gio.DBusSignalFlags.NO_MATCH_RULE, receive)

    def call(self, interface, method, signature, *args):
        parameters = GLib.Variant(f"({signature})", args)
        reply = self.bus.call_sync(PORTAL, PATH, interface, method, parameters, None,
                                   Gio.DBusCallFlags.NO_AUTO_START, 8000, None)
        return reply.unpack()

    def has_capture(self):
        description, = self.call("org.freedesktop.DBus.Introspectable", "Introspect", "")
        return f'interface name="{CAST}"' in description

    def capture_ready(self):
        def ready():
            if not owner(self.bus, CAST_BACKEND) or not self.has_capture():
                return False
            properties, = self.call("org.freedesktop.DBus.Properties", "GetAll", "s", CAST)
            return (properties["version"] >= 2 and properties["AvailableSourceTypes"] == 3 and
                    properties["AvailableCursorModes"] & 3 == 3)

        wait_for(ready)
        self.capture = launched(self.bus, CAST_BACKEND)
        assert self.frontend == owner(self.bus, PORTAL)

    def lose_broker(self):
        # Constrain the crash to our installed child in the offline guest.
        assert self.backend == launched(self.bus, BACKEND)
        pid = query(self.bus, "GetConnectionUnixProcessID", self.backend)
        target = os.pidfd_open(pid)
        try:
            assert (Path("/proc") / str(pid) / "exe").readlink().name == "yambaru-portal-shortcuts"
            assert self.backend == owner(self.bus, BACKEND)
            signal.pidfd_send_signal(target, signal.SIGKILL)
        finally:
            os.close(target)
        self.edge("Deactivated")
        self.closed()
        self.backend = wait_for(lambda: (current := owner(self.bus, BACKEND)) and
                                current != self.backend and current)
        assert self.backend == launched(self.bus, BACKEND)
        assert self.frontend == owner(self.bus, PORTAL)
        assert self.capture == owner(self.bus, CAST_BACKEND)

    def expect(self, path, interface, member):
        dispatch_until(lambda: self.events)
        actual_path, actual_interface, actual_member, payload = self.events.popleft()
        assert (actual_path, actual_interface, actual_member) == (path, interface, member)
        return payload.unpack()

    def request(self, method, signature, *args, **options):
        token = f"request_{next(self.tokens)}"
        path = f"{PATH}/request/{self.sender}/{token}"
        options["handle_token"] = GLib.Variant("s", token)
        assert self.call(SHORTCUTS, method, signature + "a{sv}", *args, options) == (path,)
        return self.expect(path, REQUEST, "Response")

    def create(self):
        token = f"session_{next(self.tokens)}"
        code, result = self.request("CreateSession", "", session_handle_token=GLib.Variant("s", token))
        self.session = f"{PATH}/session/{self.sender}/{token}"
        assert code == 0 and result == {"session_handle": self.session}
        assert self.request("ListShortcuts", "o", self.session) == (0, {"shortcuts": []})

    def bind(self, *, allowed):
        choices = [
            ("mute", {"description": GLib.Variant("s", "Toggle mute")}),
            ("talk", {"description": GLib.Variant("s", DESCRIPTION),
                      "preferred_trigger": GLib.Variant("s", "CTRL+g")}),
        ]
        code, result = self.request("BindShortcuts", "oa(sa{sv})s", self.session, choices, "")
        if allowed:
            assert code == 0 and result == BOUND
            self.list_bound()
        else:
            assert code == 1 and not result.get("shortcuts")
            self.closed()

    def list_bound(self):
        assert self.request("ListShortcuts", "o", self.session) == (0, BOUND)

    def edge(self, name):
        session, action, _, options = self.expect(PATH, SHORTCUTS, name)
        assert session == self.session and action == "talk" and not options

    def closed(self):
        assert self.expect(self.session, SESSION, "Closed") == ({},)


def app():
    assert os.getuid() == os.geteuid() == 1000 and os.environ["DBUS_SESSION_BUS_ADDRESS"] == BUS
    assert os.environ["WAYLAND_DISPLAY"] == DISPLAY and os.environ["GDK_BACKEND"] == "wayland"
    assert "DISPLAY" not in os.environ and "WAYLAND_SOCKET" not in os.environ
    signal.alarm(70)
    GLib.set_prgname(APP_ID)
    portal = Portal()
    gi.require_version("Gtk", "3.0")
    from gi.repository import Gtk
    Gtk.init([])
    window = Gtk.Window()
    window.set_default_size(320, 180)
    window.show_all()
    commands = deque()

    def readable(source, condition):
        command = os.read(0, 32)
        commands.append(command)
        return bool(command)

    GLib.io_add_watch(sys.stdin, GLib.PRIORITY_DEFAULT, GLib.IO_IN | GLib.IO_HUP, readable)
    while True:
        dispatch_until(lambda: commands)
        command = commands.popleft()
        if command == b"create":
            dispatch_until(window.is_active)
            portal.create()
        elif command in (b"bind", b"blurred", b"removed"):
            dispatch_until(lambda: window.is_active() == (command != b"blurred"))
            portal.bind(allowed=command == b"bind")
        elif command == b"list":
            portal.list_bound()
        elif command == b"active":
            portal.edge("Activated")
        elif command == b"released":
            portal.edge("Deactivated")
            portal.list_bound()
        elif command in (b"revoked", b"logout"):
            portal.edge("Deactivated")
            portal.closed()
            if command == b"logout":
                assert not portal.events
                os.write(1, b"+")
                return
        elif command == b"crash":
            portal.lose_broker()
        elif command == b"capture":
            wait_for(lambda: owner(portal.bus, CAST_BACKEND) != portal.capture)
            portal.capture_ready()
            assert portal.backend == owner(portal.bus, BACKEND)
            portal.list_bound()
        elif command == b"disconnect":
            # Do not call Session.Close or destroy the Wayland owner. Loss of
            # this peer alone must free the grant for a new connection.
            portal.bus.close_sync(None)
            portal = Portal()
        elif command == b"finish":
            assert not portal.events
            return
        else:
            raise AssertionError("unexpected application command")
        os.write(1, b"+")


@contextmanager
def application():
    options = pilot()
    options["env"].update(DBUS_SESSION_BUS_ADDRESS=BUS, GDK_BACKEND="wayland",
                          PYTHONPATH=os.environ["PYTHONPATH"])
    with Popen([INSTALLED / "shortcuts-python", __file__, "--app"], stdin=PIPE, stdout=PIPE,
               stderr=DEVNULL, bufsize=0, **options) as process:
        def step(command):
            # One atomic command at a time. No portal data crosses the pipe.
            process.stdin.write(command)
            assert select([process.stdout], [], [], 10)[0] and process.stdout.read(1) == b"+"

        try:
            yield step
            if not COMBINED:
                process.stdin.write(b"finish")
            assert process.wait(timeout=5) == 0
        finally:
            if process.poll() is None:
                process.kill()


def reload_profile(suffix):
    run(["mv", "-T", PROFILE.with_suffix(suffix), PROFILE], check=True, timeout=3,
        stdin=DEVNULL, stdout=DEVNULL, stderr=DEVNULL, **pilot())
    request_reload()


def workflow(keyboard, step, terminal):
    pair, owner = wait_for(lambda: shown(2))
    assert pair == [terminal, owner] and owner != terminal
    desktop(None, focused=True)

    def focus(target):
        frame = desktop(None, focused=True)
        chord(keyboard, e.KEY_LEFT if target == terminal else e.KEY_RIGHT)
        desktop(frame, focused=True, ready=lambda: shown(2) == (pair, target))

    def bind():
        step(b"create")
        step(b"bind")

    def hold():
        key(keyboard, e.KEY_LEFTMETA, True)
        key(keyboard, e.KEY_Y, True)
        step(b"active")

    def release():
        key(keyboard, e.KEY_Y, False)
        key(keyboard, e.KEY_LEFTMETA, False)

    if COMBINED:
        bind()
        hold()
        step(b"crash")
        bind()
        release()
        desktop(None, focused=True)
        step(b"list")
        # A capture broker restart must not retire the named shortcut or
        # lose the frontend's cursor capabilities when the broker returns.
        chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_S)
        step(b"capture")
        hold()
        key(keyboard, e.KEY_LEFTSHIFT, True)
        press(keyboard, e.KEY_Q)
        step(b"logout")
        return

    # Focus is checked on BindShortcuts, not just at session creation.
    step(b"create")
    focus(terminal)
    step(b"blurred")
    focus(owner)
    bind()
    focus(terminal)

    # Fence the unbound preference on both the seat and the portal. Its
    # press cannot stand in for the subsequent configured activation.
    key(keyboard, e.KEY_LEFTCTRL, True)
    key(keyboard, e.KEY_G, True)
    wait_for(lambda: native()["seat"]["keys_down"] == 2)
    key(keyboard, e.KEY_G, False)
    key(keyboard, e.KEY_LEFTCTRL, False)
    desktop(None, focused=True)
    step(b"list")
    hold()
    release()
    step(b"released")
    assert shown(2) == (pair, terminal)

    # Rebind before lifting Y. A late release must reach neither session.
    focus(owner)
    hold()
    press(keyboard, e.KEY_I)
    step(b"revoked")
    bind()
    release()
    desktop(None, focused=True)
    step(b"list")

    hold()
    reload_profile(".removed")
    step(b"revoked")
    release()
    desktop(None, focused=True)
    step(b"create")
    step(b"removed")
    reload_profile(".restored")
    bind()

    hold()
    step(b"disconnect")
    release()
    desktop(None, focused=True)
    assert shown(2) == (pair, owner)
    bind()
    focus(terminal)
    hold()
    before = inventory()
    press(keyboard, e.KEY_L)
    step(b"revoked")
    release()
    wait_for(lambda: locked(before))


def main(keyboard):
    wait_for((RUNTIME / "bus").is_socket)
    start(export=False)
    check_environment()
    frame = desktop(None, focused=True)
    chord(keyboard, e.KEY_SPACE)
    desktop(frame, focused=True)
    _, terminal = wait_for(lambda: shown(1))
    with application() as step:
        workflow(keyboard, step, terminal)


def failure(kind, error, tb):
    # Shared helpers can attach complete snapshots to their exceptions.
    for frame, line in traceback.walk_tb(tb):
        print(frame.f_code.co_name, line, file=sys.stderr)


if __name__ == "__main__":
    sys.excepthook = failure
    require_guest()
    args = sys.argv[1:]
    if len(args) == 2 and args[0] == "--login":
        login(args[1])
    elif args == ["--app"]:
        import gi
        from gi.repository import Gio, GLib
        app()
    elif not args and os.getuid() == os.geteuid() == 0:
        with redirect_stdout(None), devices(keys=KEYS) as (keyboard, _), open_pad():
            main(keyboard)
        if COMBINED:
            print("shortcuts: broker loss, independent recovery, capabilities and logout")
        else:
            print("shortcuts: foreground consent, background pair, stop, profile removal, disconnect and lock")
    else:
        raise SystemExit("invalid shortcuts guest invocation")
